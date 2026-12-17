//! Showing references in panes: `open` and `put` requests, new threads, splitting,
//! going back and forward, and closing panes.

use super::*;

impl Tiling {
    /// Add `pane` to the tree with `put`, remembering the sizes from before
    /// so closing it straight away puts them back. Returns whether it went in.
    pub(super) fn add(
        &mut self,
        pane: Pane,
        put: impl FnOnce(&mut Tile, Pane, &mut u32) -> bool,
    ) -> bool {
        let id = pane.id;
        let before = self.shape();
        if !put(&mut self.root, pane, &mut self.next_id) {
            return false;
        }
        self.added = Some(Added { pane: id, before, after: self.shape() });
        self.scroll_all_current_tabs_into_view();
        true
    }

    /// Put `pane` beside pane `beside` along `axis` (before or after it),
    /// remembering the sizes for an undo: see [`Tiling::add`].
    pub(super) fn add_beside(&mut self, beside: u32, pane: Pane, axis: Axis, before: bool) -> bool {
        self.add(pane, |root, pane, next_id| root.insert(beside, pane, axis, before, next_id))
    }

    /// The pane showing `reference`, the one used most recently if several do.
    pub(super) fn showing(&self, reference: &str) -> Option<u32> {
        let ids = self.pane_ids();
        let shows = |id: &u32| self.root.pane(*id).is_some_and(|p| p.show == reference);
        self.recent
            .iter()
            .copied()
            .find(|id| ids.contains(id) && shows(id))
            .or_else(|| ids.into_iter().find(shows))
    }

    /// Show `reference` (an `open` request). Returns whether the tree changed.
    /// An opened thread becomes the active one.
    pub fn open(&mut self, reference: &str, placement: Placement) -> bool {
        let changed = self.place(reference, placement);
        select_thread_of(reference);
        if computer_terminal_launcher(reference)
            && let Some(pane) = self.showing(reference)
        {
            focus_view_soon(pane);
        }
        changed
    }

    /// The sidebar is one view, drawn in one pane (its slot is `sidebar`
    /// wherever it is): this layout shows it, in front or in a tab behind.
    pub(super) fn sidebar_here(&self) -> bool {
        self.showing(SIDEBAR).is_some() || self.hidden_tab_showing(SIDEBAR).is_some()
    }

    /// Bring up the sidebar where it's shown (focused, its tab in front)
    /// rather than show it a second time. Returns its pane and whether
    /// anything changed; `None` if this layout doesn't show it.
    pub(super) fn raise_sidebar(&mut self) -> Option<(u32, bool)> {
        if let Some(id) = self.showing(SIDEBAR) {
            let changed = self.focused != id;
            self.focus(id);
            return Some((id, changed));
        }
        self.reveal_hidden_tab(SIDEBAR).map(|id| {
            self.scroll_current_tab_into_view(id);
            (id, true)
        })
    }

    pub(super) fn place(&mut self, reference: &str, placement: Placement) -> bool {
        // Never two sidebars, however it's asked for (beside included).
        if reference == SIDEBAR
            && let Some((_, changed)) = self.raise_sidebar()
        {
            return changed;
        }
        // Fixed panels (the sidebar, Files…) never take a content pane's place:
        // shown already, they're focused; the sidebar docks back on the left;
        // anything else gets a pane of its own beside. Picking one from a
        // pane's menu or dropping it on a pane still puts it right there.
        if reference.starts_with("panel:") && placement != Placement::Beside {
            if let Some(id) = self.showing(reference) {
                let changed = self.focused != id;
                self.focus(id);
                return changed;
            }
            if let Some(id) = self.reveal_hidden_tab(reference) {
                self.scroll_current_tab_into_view(id);
                return true;
            }
            if let Some(id) = self.reveal_minimised(reference) {
                self.scroll_current_tab_into_view(id);
                return true;
            }
            if reference == SIDEBAR {
                self.dock_sidebar();
                return true;
            }
            return self.place(reference, Placement::Beside);
        }
        if placement == Placement::Auto
            && let Some(id) = self.showing(reference)
        {
            let changed = self.focused != id;
            self.focus(id);
            return changed;
        }
        // A tab behind another in its pane, or in a minimised pane: brought to the front.
        if placement == Placement::Auto
            && let Some(id) =
                self.reveal_hidden_tab(reference).or_else(|| self.reveal_minimised(reference))
        {
            self.scroll_current_tab_into_view(id);
            return true;
        }
        match (placement, self.target_pane()) {
            (Placement::Auto | Placement::Replace, Some(id)) => {
                if let Some(pane) = self.root.pane_mut(id) {
                    pane.navigate(reference);
                }
                self.focus(id);
            }
            // Beside the pane used last, or beside the focused one (the
            // sidebar, say) when every pane is a fixed panel.
            (_, target) => {
                let beside = target.unwrap_or_else(|| self.focused());
                let pane = Pane::new(self.next_id, reference);
                self.next_id += 1;
                let id = pane.id;
                if self.add_beside(beside, pane, self.longer_side(beside), false) {
                    self.focus(id);
                }
            }
        }
        true
    }

    /// Which way to split a pane so both halves stay usable: across its
    /// longer side, taking the window as a typical 16:10.
    pub(super) fn longer_side(&self, pane: u32) -> Axis {
        const WINDOW_ASPECT: f32 = 1.6;
        match self.root.extent(pane) {
            Some((w, h)) if w * WINDOW_ASPECT < h => Axis::Vertical,
            _ => Axis::Horizontal,
        }
    }

    /// Point conversation panes that have no thread at one: those that stood
    /// for the active thread (`thread:` without an id, from before panes held
    /// references) and those whose thread is gone. Gone is what
    /// `thread-presence` confirms (`removed`, `forgotten`): a remote thread
    /// whose computer is offline or hasn't sent its list yet (at launch) stays
    /// in its pane, as do hidden tabs of one. They get the active thread
    /// unless another pane shows it, else the most recent local thread no
    /// pane shows. Returns whether any changed. Every reference the hidden
    /// tabs it closes held goes in `dropped`: the only history it discards.
    pub fn fix_threads(&mut self, active: Option<String>, dropped: &mut Vec<String>) -> bool {
        // A new remote thread's draft that started its thread: show that.
        let started = self.move_started_drafts(hal_sdk::remote::draft_thread);
        self.repair_threads_lazy(
            |id| host::thread(id).is_some(),
            host::threads,
            active,
            host::thread_presence,
            dropped,
        ) || started
    }

    /// Check shown panes and hidden tabs with `local_exists` first, and only
    /// call `load_threads` (`host::threads()`) if at least one pane or hidden
    /// tab actually needs repair.
    pub(super) fn repair_threads_lazy(
        &mut self,
        local_exists: impl Fn(&str) -> bool,
        load_threads: impl FnOnce() -> Vec<ThreadSummary>,
        active: Option<String>,
        presence: impl Fn(&str) -> host::Existence,
        dropped: &mut Vec<String>,
    ) -> bool {
        let pane_broken = |p: &Pane| {
            let ref_broken = |show: &str, allow_empty: bool| {
                if hal_sdk::is_remote(show) && matches!(presence(show), host::Existence::Forgotten)
                {
                    return true;
                }
                let Some(tid) = show.strip_prefix("thread:") else {
                    return false;
                };
                if tid.is_empty() {
                    return !allow_empty;
                }
                if hal_sdk::is_remote(tid) {
                    matches!(presence(tid), host::Existence::Removed | host::Existence::Forgotten)
                } else {
                    !local_exists(tid)
                }
            };
            ref_broken(&p.show, false) || p.tabs.iter().any(|tab| ref_broken(&tab.show, true))
        };
        let needs_repair =
            self.pane_ids().into_iter().any(|id| self.root.pane(id).is_some_and(&pane_broken))
                || self.minimised.iter().any(|m| pane_broken(&m.pane));
        if !needs_repair {
            return false;
        }
        let threads = load_threads();
        self.repair_threads(threads, active, presence, dropped)
    }

    /// Panes and tabs showing a new remote thread's draft whose first
    /// message started its thread (`started`) show that thread instead.
    pub fn move_started_drafts(&mut self, started: impl Fn(&str) -> Option<String>) -> bool {
        let moved = |show: &str| {
            let draft = show.strip_prefix("thread:")?;
            Some(format!("thread:{}", started(draft)?))
        };
        let mut changed = false;
        for id in self.pane_ids() {
            if let Some(p) = self.root.pane_mut(id) {
                changed |= p.move_references(moved);
            }
        }
        for m in &mut self.minimised {
            changed |= m.pane.move_references(moved);
        }
        changed
    }

    /// [`Tiling::fix_threads`] with what the host says: this computer's
    /// `threads`, the `active` thread, and whether a remote thread is there
    /// (`presence`, asked only of remote ids).
    pub(super) fn repair_threads(
        &mut self,
        mut threads: Vec<ThreadSummary>,
        active: Option<String>,
        presence: impl Fn(&str) -> host::Existence,
        dropped: &mut Vec<String>,
    ) -> bool {
        // No local threads yet (still loading, or none at all): nothing
        // local is known gone.
        let local_known = !threads.is_empty();
        let gone = |id: &str| {
            if hal_sdk::is_remote(id) {
                matches!(presence(id), host::Existence::Removed | host::Existence::Forgotten)
            } else {
                local_known && (id.is_empty() || !threads.iter().any(|t| t.id == id))
            }
        };
        // Another computer's panel (`remote:<server>:panel:…`), once that
        // computer is forgotten.
        let forgotten_panel = |show: &str| {
            hal_sdk::is_remote(show) && matches!(presence(show), host::Existence::Forgotten)
        };
        let mut changed = false;
        // Tabs behind others whose thread is gone just close.
        for id in self.pane_ids() {
            if let Some(p) = self.root.pane_mut(id) {
                changed |= p.drop_hidden_tabs(
                    |show| {
                        show.strip_prefix("thread:").is_none_or(|t| t.is_empty() || !gone(t))
                            && !forgotten_panel(show)
                    },
                    dropped,
                );
            }
        }
        // Minimised panes: drop gone hidden tabs; if the shown tab is gone,
        // close it or drop the minimised pane if it was the last tab.
        let mut kept_minimised = Vec::with_capacity(self.minimised.len());
        for mut m in std::mem::take(&mut self.minimised) {
            changed |= m.pane.drop_hidden_tabs(
                |show| {
                    show.strip_prefix("thread:").is_none_or(|t| t.is_empty() || !gone(t))
                        && !forgotten_panel(show)
                },
                dropped,
            );
            let shown_gone = m.pane.show.strip_prefix("thread:").is_some_and(gone)
                || forgotten_panel(&m.pane.show);
            if shown_gone {
                changed = true;
                dropped.push(m.pane.show.clone());
                dropped.extend(m.pane.back.iter().chain(&m.pane.forward).cloned());
                if m.pane.tab_count() > 1 {
                    let at = m.pane.current_tab();
                    m.pane.close_tab(at);
                    kept_minimised.push(m);
                }
            } else {
                kept_minimised.push(m);
            }
        }
        self.minimised = kept_minimised;
        // A pane showing one shows its picker instead.
        for id in self.pane_ids() {
            if let Some(p) = self.root.pane_mut(id)
                && forgotten_panel(&p.show)
            {
                p.show.clear();
                changed = true;
            }
        }
        let broken: Vec<u32> = self
            .pane_ids()
            .into_iter()
            .filter(|id| {
                self.root.pane(*id).and_then(|p| p.show.strip_prefix("thread:")).is_some_and(gone)
            })
            .collect();
        // A workspace about a paired computer's project never falls back to
        // a local thread: its pane shows the picker, which lists that
        // computer's threads.
        if self.project.as_deref().is_some_and(hal_sdk::is_remote) {
            for id in broken {
                if let Some(pane) = self.root.pane_mut(id) {
                    pane.show.clear();
                    changed = true;
                }
            }
            return changed;
        }
        // Replacements are local threads: remote ones come and go with their
        // computers.
        if broken.is_empty() || threads.is_empty() {
            return changed;
        }
        threads.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
        let active = active.filter(|id| threads.iter().any(|t| t.id == *id));
        for id in broken {
            let shown: Vec<String> = self
                .pane_ids()
                .iter()
                .filter_map(|id| Some(self.root.pane(*id)?.show.clone()))
                .collect();
            let free = |t: &String| !shown.contains(&format!("thread:{t}"));
            let pick = active
                .clone()
                .filter(free)
                .or_else(|| threads.iter().map(|t| t.id.clone()).find(free))
                .or_else(|| active.clone());
            if let (Some(pick), Some(pane)) = (pick, self.root.pane_mut(id)) {
                pane.show = format!("thread:{pick}");
                changed = true;
            }
        }
        changed
    }

    /// Start a thread beside the pane last used. Precedence: an explicit
    /// `project` argument (e.g. clicking `+` on a project in the sidebar),
    /// then this workspace's tagged project, then `beside`'s (or the
    /// workspace's) thread owning project (local or remote), then the sole
    /// open project — else a chat with no project (beside a chat with no
    /// project, too) rather than reaching for another workspace's active
    /// thread. The thread arrives through `thread_activated`.
    pub fn new_thread_pane(&mut self, project: Option<String>) {
        let beside = self.command_pane();
        let target = self.new_thread_target(project.as_deref(), beside);
        if target == NewThreadTarget::None {
            return notify_remote_project_unknown();
        }
        if target == NewThreadTarget::Projectless {
            // Its pane comes with it (`thread_activated`): asked for twice
            // before it's there, the host makes one chat, so one pane.
            self.awaiting_thread = None;
            self.split_for_thread = Some(beside);
            return host::new_projectless_thread(true);
        }
        // A chat asked for earlier that never came isn't waited for now.
        self.split_for_thread = None;
        let pane = Pane::new(self.next_id, "");
        self.next_id += 1;
        let id = pane.id;
        if !self.add_beside(beside, pane, self.longer_side(beside), false) {
            return;
        }
        self.focus(id);
        self.awaiting_thread = Some(id);
        if let NewThreadTarget::Project(cwd) = target {
            host::new_pane_thread(Some(&cwd));
        }
    }

    /// Resolve where an interactive "New thread" (`new_thread_pane`,
    /// `new_thread_in`) should start its thread.
    pub(super) fn new_thread_target(
        &self,
        explicit: Option<&str>,
        preferred_pane: u32,
    ) -> NewThreadTarget {
        let projects = OnceCell::new();
        self.new_thread_target_in(explicit, preferred_pane, || {
            projects.get_or_init(host::projects).as_slice()
        })
    }

    /// [`Tiling::new_thread_target`] with the projects from `projects`
    /// (asked for only when needed).
    pub(super) fn new_thread_target_in<'p>(
        &self,
        explicit: Option<&str>,
        preferred_pane: u32,
        projects: impl Fn() -> &'p [Project],
    ) -> NewThreadTarget {
        // The chats with no project, asked for once if a thread is shown.
        let chats = OnceCell::new();
        self.resolve_new_thread_target(
            explicit,
            preferred_pane,
            |t| {
                if hal_sdk::is_remote(t) {
                    host::remote_thread_info(t).map(|rt| rt.project)
                } else {
                    project_holding(projects(), t)
                }
            },
            |t| {
                !hal_sdk::is_remote(t)
                    && chats
                        .get_or_init(|| host::projectless().threads)
                        .iter()
                        .any(|c: &String| c == t)
            },
            || sole_project_in(projects(), &hal_sdk::remote::usable_remote_projects()),
        )
    }

    /// Pure core of [`Tiling::new_thread_target`], parameterized on thread →
    /// owning project lookup, whether a thread has no project, and
    /// sole-open-project lookup for tests.
    pub(super) fn resolve_new_thread_target(
        &self,
        explicit: Option<&str>,
        preferred_pane: u32,
        project_of: impl Fn(&str) -> Option<String>,
        projectless: impl Fn(&str) -> bool,
        sole_project: impl FnOnce() -> Option<String>,
    ) -> NewThreadTarget {
        if let Some(project) = explicit.filter(|p| !p.is_empty()) {
            return NewThreadTarget::Project(project.to_owned());
        }
        if let Some(project) = self.project.as_deref().filter(|p| !p.is_empty()) {
            return NewThreadTarget::Project(project.to_owned());
        }
        let mut saw_remote = false;
        let pane_thread = self.root.pane(preferred_pane).and_then(|p| {
            let reference = if p.show.is_empty() {
                // ⌘N (`pick_here`) navigates a pane to "" and pushes what it
                // showed onto `back`; keep that thread's project when Enter
                // picks "New thread" right after.
                p.back.last().map(String::as_str).unwrap_or("")
            } else {
                p.show.as_str()
            };
            reference.strip_prefix("thread:").filter(|t| !t.is_empty())
        });
        if let Some(thread) = pane_thread {
            if let Some(project) = project_of(thread) {
                return NewThreadTarget::Project(project);
            }
            if projectless(thread) {
                return NewThreadTarget::Projectless;
            }
            saw_remote |= hal_sdk::is_remote(thread);
        }
        if let Some(thread) = self.workspace_thread_with(&project_of)
            && Some(thread.as_str()) != pane_thread
        {
            if let Some(project) = project_of(&thread) {
                return NewThreadTarget::Project(project);
            }
            if projectless(&thread) {
                return NewThreadTarget::Projectless;
            }
            saw_remote |= hal_sdk::is_remote(&thread);
        }
        if saw_remote {
            return NewThreadTarget::None;
        }
        sole_project().map_or(NewThreadTarget::Projectless, NewThreadTarget::Project)
    }

    /// A thread became active: it fills the pane ⌘⇧N made for it, else the
    /// focused panel (see `fill_focused_panel`), else it's revealed or opened
    /// like any `open`. Returns whether the tree changed.
    pub fn thread_activated(&mut self, thread: &str) -> bool {
        self.thread_activated_with(thread, |t| host::projectless().threads.iter().any(|c| c == t))
    }

    /// [`Tiling::thread_activated`], with whether a thread has no project
    /// (for tests).
    pub(super) fn thread_activated_with(
        &mut self,
        thread: &str,
        projectless: impl FnOnce(&str) -> bool,
    ) -> bool {
        let reference = Ref::thread(thread).as_string();
        // Only for a chat with no project shown nowhere yet: if its folder
        // couldn't be made, the next thread activated (any other) opens as
        // it would have.
        if let Some(beside) = self.split_for_thread.take()
            && self.showing(&reference).is_none()
            && projectless(thread)
        {
            let pane = Pane::new(self.next_id, &reference);
            self.next_id += 1;
            let id = pane.id;
            if self.add_beside(beside, pane, self.longer_side(beside), false) {
                self.focus(id);
                return true;
            }
        }
        if let Some(pane) = self.awaiting_thread.take()
            && let Some(p) = self.root.pane_mut(pane)
        {
            p.navigate(&reference);
            self.focus(pane);
            return true;
        }
        if self.fill_focused_panel(&reference) {
            return true;
        }
        self.open(&reference, Placement::Auto)
    }

    /// New thread and the like go where you are: a new thread (`reference`, shown
    /// nowhere yet) replaces a focused panel such as Tasks, which ⌘[ brings
    /// back. `open` never replaces a panel, which suits things opened from
    /// elsewhere, not this. Returns whether it did; a focused conversation
    /// pane or sidebar leaves it to `open`, as before.
    pub(super) fn fill_focused_panel(&mut self, reference: &str) -> bool {
        let here = self.focused();
        if self.root.pane(here).is_none_or(|p| !p.is_fixed() || p.show == SIDEBAR)
            || self.showing(reference).is_some()
            || self.hidden_tab_showing(reference).is_some()
            || self.minimised_tab_showing(reference).is_some()
        {
            return false;
        }
        let Some(p) = self.root.pane_mut(here) else { return false };
        p.navigate(reference);
        self.focus(here);
        true
    }

    pub fn split_focused(&mut self, axis: Axis) {
        self.split(self.command_pane(), axis);
    }

    /// ⌘[ / ⌘]: show what the pane showed before (or what it went back
    /// from). Acts on the focused pane if it has somewhere to go, else on the
    /// pane commands act on. Places that are gone (a deleted thread, a closed
    /// terminal) are skipped. Returns whether anything changed.
    pub fn go(&mut self, forward: bool) -> bool {
        let focused = self.focused();
        let pane = if self.root.pane(focused).is_some_and(|p| p.can_step(forward)) {
            focused
        } else {
            self.command_pane()
        };
        self.step_pane(pane, forward)
    }

    /// [`Tiling::go`] in `pane`: step it back or forward, skipping places
    /// that are gone, focus it and give the keyboard to what it shows now.
    /// Returns whether it moved.
    pub(super) fn step_pane(&mut self, pane: u32, forward: bool) -> bool {
        if !self.step_shown(pane, forward) {
            return false;
        }
        let show = self.root.pane(pane).map(|p| p.show.clone()).unwrap_or_default();
        self.menu = None;
        self.query = None;
        self.focus(pane);
        select_thread_of(&show);
        // Give the keyboard to what it shows now, once it's mounted.
        focus_view_soon(pane);
        true
    }

    /// Step `pane` back or forward, skipping places that are gone, and
    /// nothing else. Returns whether it moved.
    pub(super) fn step_shown(&mut self, pane: u32, forward: bool) -> bool {
        let catalog = host::catalog();
        let alive = |reference: &str| match Ref::parse(reference) {
            Some(r) if r.kind == Ref::THREAD => host::thread(&r.id).is_some(),
            // Files and web pages can always be shown again.
            Some(r)
                if r.kind == Ref::PANEL
                    || r.kind == Ref::FILE
                    || matches!(r.kind.as_str(), "http" | "https") =>
            {
                true
            }
            Some(_) => catalog.iter().any(|i| i.entry.reference == reference),
            None => false,
        };
        self.root.pane_mut(pane).is_some_and(|p| p.step(forward, alive))
    }

    /// ⌘W. Returns whether the tree changed.
    pub fn close_focused(&mut self) -> bool {
        self.request_close(self.command_pane())
    }

    /// ⌘W would do nothing: the pane it acts on is the last, with one tab.
    pub fn closing_last(&self) -> bool {
        self.is_last(self.command_pane())
    }

    /// `pane` has one tab and is the only pane, so it stays.
    fn is_last(&self, pane: u32) -> bool {
        !self.root.pane(pane).is_some_and(|p| p.tab_count() > 1) && self.pane_count() <= 1
    }

    /// Close a pane, unless something runs in what it shows (a turn, a
    /// process): then ask first, and close when asked again. The last pane
    /// stays. ⌘Z reopens it. Returns whether the tree changed.
    pub(super) fn request_close(&mut self, pane: u32) -> bool {
        self.request_close_with(pane, true)
    }

    /// [`Self::request_close`]; `ask`: ask first when it shows the last tab
    /// of a file with unsaved changes.
    pub(super) fn request_close_with(&mut self, pane: u32, ask: bool) -> bool {
        self.menu = None;
        if self.tab_list.as_ref().is_some_and(|(id, _)| *id == pane) {
            self.tab_list = None;
        }
        // A pane with tabs loses its shown tab; the last one closes the pane.
        if self.is_last(pane) {
            return false;
        }
        let tabs = self.root.pane(pane).is_some_and(|p| p.tab_count() > 1);
        // With tabs, `close_tab` asks.
        if !tabs && ask && self.asks_unsaved(pane, 0) {
            return false;
        }
        let busy = self.root.pane(pane).is_some_and(|p| {
            host::catalog().iter().any(|i| i.entry.reference == p.show && i.entry.busy)
        });
        if busy && self.confirm_close != Some(pane) {
            self.confirm_close = Some(pane);
            return false;
        }
        self.confirm_close = None;
        if tabs {
            let at = self.root.pane(pane).map_or(0, Pane::current_tab);
            return self.close_tab_with(pane, at, ask);
        }
        self.forget_redo();
        self.close_undoably(pane)
    }

    /// `hal open --workspace/--pane`: show `reference` in pane `pane`, else
    /// where `open` (or, for [`How::Tab`], `open-in-tab`) would. Quietly:
    /// the focus, the pane `open` uses next and the active thread stay as
    /// they were, so it can land in a workspace that isn't on screen, or
    /// beside the user's work in this one. Returns the pane it's in.
    pub fn put(&mut self, reference: &str, how: How, pane: Option<u32>) -> Result<u32, String> {
        let (focused, recent) = (self.focused, self.recent.clone());
        let landed = self.put_focusing(reference, how, pane);
        self.focused = focused;
        self.recent = recent;
        landed
    }

    /// Where [`Tiling::put`] puts `reference` for a thread's request (`near`
    /// is the thread's reference), left to the layout: how, and in which
    /// pane (`None`: where `put` would). Shown already: revealed there. A web
    /// page: in a pane showing one, like a clicked link. Else beside `near`'s
    /// pane, or the pane used last if it isn't shown here. Never in place of
    /// what a pane shows, so the user's work and the thread stay in view.
    pub fn spot_near(&self, reference: &str, near: &str) -> (How, Option<u32>) {
        if self.shows(reference) {
            return (How::Auto, None);
        }
        let web = |r: &str| r.starts_with("https:") || r.starts_with("http:");
        if web(reference)
            && let Some(page) = self
                .pane_ids()
                .into_iter()
                .find(|id| self.root.pane(*id).is_some_and(|p| web(&p.show)))
        {
            return (How::Replace, Some(page));
        }
        (How::Beside, self.pane_of_tab(near))
    }

    /// [`Tiling::put`], leaving the pane it lands in focused.
    pub(super) fn put_focusing(
        &mut self,
        reference: &str,
        how: How,
        pane: Option<u32>,
    ) -> Result<u32, String> {
        let gone = || format!("“{reference}” didn't land in a pane.");
        if reference == SIDEBAR
            && let Some((id, _)) = self.raise_sidebar()
        {
            return Ok(id);
        }
        let Some(target) = pane else {
            if how == How::Auto
                && self.showing(reference).is_none()
                && self.hidden_tab_showing(reference).is_none()
                && let Some((id, _)) = self.minimised_tab_showing(reference)
            {
                return self.put_in_minimised(id, reference, How::Auto).ok_or_else(gone);
            }
            let placement = match how {
                How::Tab => match self.target_pane() {
                    Some(id) => {
                        let res = self.put_in_tab(id, reference);
                        if let Ok(p) = res {
                            self.scroll_current_tab_into_view(p);
                        }
                        return res;
                    }
                    None => Placement::Beside,
                },
                How::Auto => Placement::Auto,
                How::Replace => Placement::Replace,
                How::Beside => Placement::Beside,
            };
            self.place(reference, placement);
            // `place` focused the pane it used, so it's the most recent of
            // those that show it.
            return self.showing(reference).ok_or_else(gone);
        };
        if self.root.pane(target).is_none() {
            if !self.has_pane(target) {
                return Err(format!("There's no pane-{target} here."));
            }
            if how == How::Beside {
                let beside = self
                    .minimised_anchor_neighbour(target)
                    .or_else(|| self.target_pane())
                    .unwrap_or_else(|| self.focused());
                let pane = Pane::new(self.next_id, reference);
                self.next_id += 1;
                let id = pane.id;
                if !self.add_beside(beside, pane, self.longer_side(beside), false) {
                    return Err(gone());
                }
                return Ok(id);
            }
            return self.put_in_minimised(target, reference, how).ok_or_else(gone);
        }
        let Some(p) = self.root.pane(target) else {
            return Err(format!("There's no pane-{target} here."));
        };
        if p.show == SIDEBAR && how != How::Beside {
            return Err(format!(
                "pane-{target} is the sidebar, which shows nothing else: use --beside."
            ));
        }
        match how {
            How::Beside => {
                let pane = Pane::new(self.next_id, reference);
                self.next_id += 1;
                let id = pane.id;
                if !self.add_beside(target, pane, self.longer_side(target), false) {
                    return Err(gone());
                }
                Ok(id)
            }
            How::Tab => {
                let res = self.put_in_tab(target, reference);
                if let Ok(p) = res {
                    self.scroll_current_tab_into_view(p);
                }
                res
            }
            How::Auto | How::Replace => {
                let Some(p) = self.root.pane_mut(target) else { return Err(gone()) };
                let switched = match p.tab_showing(reference) {
                    Some(ix) if how == How::Auto => p.switch_tab(ix),
                    _ => {
                        p.navigate(reference);
                        false
                    }
                };
                if switched {
                    self.scroll_current_tab_into_view(target);
                }
                Ok(target)
            }
        }
    }

    /// `show-instead` (launchers, preview panes…): show `new` in the pane
    /// that shows `old`, so one pane follows what's picked, like a preview;
    /// ⌘[ goes back to `old`. If `new` is shown already it's revealed, and
    /// if nothing shows `old` it opens beside. Returns whether the tree
    /// changed.
    pub fn show_instead(&mut self, old: &str, new: &str) -> bool {
        if self.showing(new).is_some()
            || self.hidden_tab_showing(new).is_some()
            || self.minimised_tab_showing(new).is_some()
        {
            return self.open(new, Placement::Auto);
        }
        let Some(id) = self.showing(old) else { return self.open(new, Placement::Beside) };
        let Some(pane) = self.root.pane_mut(id) else { return false };
        pane.navigate(new);
        self.focus(id);
        true
    }

    /// Replace `old` with `new` inside `pane` (active tab or hidden tab,
    /// visible or minimised) without switching tabs or stealing focus. Returns
    /// `Some(true)` if the active tab was replaced, `Some(false)` if a hidden
    /// tab was replaced, or `None` if `pane` doesn't exist or doesn't show
    /// `old`.
    pub fn replace_in_pane_tree(&mut self, pane: u32, old: &str, new: &str) -> Option<bool> {
        if let Some(p) = self.root.pane_mut(pane) {
            return p.replace_tab_reference(old, new);
        }
        self.minimised.iter_mut().find(|m| m.pane.id == pane)?.pane.replace_tab_reference(old, new)
    }

    /// `preview-in-tab` (the Files panel's click): show `new` in the tab
    /// showing `old` (in front or behind another tab) so one tab follows the
    /// clicks like a preview (⌘[ goes back to `old`). If `new` is shown
    /// already it's revealed; if nothing shows `old`, `new` opens as a new
    /// tab in `pane`. A tab whose file has unsaved changes is kept: `new`
    /// opens in a tab of its own. Returns whether the tree changed.
    pub fn preview_in_tab(&mut self, pane: u32, new: &str, old: Option<&str>) -> bool {
        let Some((id, changed)) = self.preview_in_tab_tree(pane, new, old) else {
            return self.open_in_tab(new);
        };
        self.after_tab_change(id, new);
        changed
    }

    /// [`Tiling::preview_in_tab`]'s change to the tree, without the host
    /// calls. Returns `(focused pane, changed)`, or `None` if `pane` isn't
    /// usable (missing or holds the sidebar) and nothing showed `old`/`new`.
    pub(super) fn preview_in_tab_tree(
        &mut self,
        pane: u32,
        new: &str,
        old: Option<&str>,
    ) -> Option<(u32, bool)> {
        if let Some(id) = self.showing(new) {
            let changed = self.focused != id;
            self.focus(id);
            return Some((id, changed));
        }
        if let Some(id) = self.reveal_hidden_tab(new) {
            return Some((id, true));
        }
        // A new preview: not edited yet, whatever a closed tab of it was.
        self.kept.remove(new);
        // Edited in the preview tab: that tab stays, as a normal one, and
        // `new` gets the next clicks.
        if let Some(old) = old.filter(|old| !self.kept.remove(*old) && !unsaved::has_draft(old)) {
            if let Some(id) = self.showing(old)
                && let Some(p) = self.root.pane_mut(id)
            {
                p.navigate(new);
                self.focus(id);
                return Some((id, true));
            }
            if let Some((id, ix)) = self.hidden_tab_showing(old)
                && let Some(p) = self.root.pane_mut(id)
            {
                p.switch_tab(ix);
                p.navigate(new);
                self.focus(id);
                return Some((id, true));
            }
        }
        if self.root.pane(pane).is_some_and(|p| !p.holds_sidebar())
            && self.put_in_tab(pane, new).is_ok()
        {
            self.focus(pane);
            return Some((pane, true));
        }
        None
    }

    /// A new, empty pane beside `target`: it shows the picker until you choose
    /// (or `open` something, which lands there since it was used last).
    pub(super) fn split(&mut self, target: u32, axis: Axis) {
        let pane = Pane::new(self.next_id, "");
        self.next_id += 1;
        let new_id = pane.id;
        if self.add_beside(target, pane, axis, false) {
            self.focus(new_id);
            self.start_picking(new_id);
        }
    }

    pub(super) fn close(&mut self, pane: u32) {
        let order = self.pane_ids();
        let undo = self.added.take().filter(|a| a.pane == pane && a.after == self.shape());
        if self.root.take(pane).is_some() {
            // A ghost moving this pane, or placed beside it, has nothing left
            // to stand on: give it up rather than leave it unseen but set.
            if self.moving == Some(pane)
                || matches!(self.ghost, Some(Spot::Beside { target, .. }) if target == pane)
            {
                self.drop_ghost();
            }
            if let Some(undo) = undo {
                self.restore_sizes(&undo.before);
            }
            self.recent.retain(|&id| id != pane);
            if self.tab_menu.as_ref().is_some_and(|m| m.pane == pane) {
                self.tab_menu = None;
            }
            if self.tab_list.as_ref().is_some_and(|(id, _)| *id == pane) {
                self.tab_list = None;
            }
            if self.focused == pane {
                // Focus the pane used before it, else the one before it in reading order.
                let ix = order.iter().position(|&id| id == pane).unwrap_or(0);
                let before =
                    if ix > 0 { order[ix - 1] } else { order.get(1).copied().unwrap_or(0) };
                self.focused = self.recent.first().copied().unwrap_or(before);
            }
            self.scroll_all_current_tabs_into_view();
        }
    }

    /// Stop showing `reference` (a `close` request): close the panes that
    /// show it, but never the last one. Returns whether any closed.
    pub fn close_reference(&mut self, reference: &str) -> bool {
        let mut closed = self.close_minimised_reference(reference);
        for id in self.pane_ids() {
            closed |= self.close_tabs_showing(id, reference);
            if self.root.pane(id).is_some_and(|p| p.show == reference) && self.pane_count() > 1 {
                self.close(id);
                closed = true;
            }
        }
        closed
    }

    /// Thread `thread` was archived or deleted: close the panes showing it,
    /// as long as a pane other than the sidebar is left (the last one stays,
    /// and `fix_threads` points it at another thread). Returns whether any
    /// closed.
    pub fn close_thread(&mut self, thread: &str) -> bool {
        let reference = Ref::thread(thread).as_string();
        let mut closed = self.close_minimised_reference(&reference);
        for id in self.pane_ids() {
            closed |= self.close_tabs_showing(id, &reference);
            let others = self
                .pane_ids()
                .into_iter()
                .filter(|&o| o != id && self.root.pane(o).is_some_and(|p| p.show != SIDEBAR))
                .count();
            if others > 0 && self.root.pane(id).is_some_and(|p| p.show == reference) {
                self.close(id);
                closed = true;
            }
        }
        closed
    }

    /// Panes still showing `thread`, which is gone, show their picker.
    /// Returns whether any did.
    pub fn blank_thread(&mut self, thread: &str) -> bool {
        let reference = Ref::thread(thread).as_string();
        let mut changed = self.close_minimised_reference(&reference);
        for id in self.pane_ids() {
            if let Some(p) = self.root.pane_mut(id)
                && p.show == reference
            {
                p.show.clear();
                changed = true;
            }
        }
        changed
    }

    /// Focus the pane showing `reference`, bringing its tab to the front
    /// (restoring a minimised pane if needed). Returns its pane and whether
    /// the selected pane or tab changed.
    pub(crate) fn bring_forward(&mut self, reference: &str) -> Option<(u32, bool)> {
        if let Some(id) = self.showing(reference) {
            let changed = self.focused != id;
            self.focus(id);
            return Some((id, changed));
        }
        self.reveal_hidden_tab(reference).or_else(|| self.reveal_minimised(reference)).map(|id| {
            self.scroll_current_tab_into_view(id);
            (id, true)
        })
    }

    /// Show `reference` in this tree without host side effects apart from
    /// scrolling the tab strip (see [`Tiling::open`]).
    pub(crate) fn place_auto(&mut self, reference: &str) -> Option<u32> {
        self.place(reference, Placement::Auto);
        self.bring_forward(reference).map(|(id, _)| id)
    }

    /// Place an unshown thread, filling an empty picker before adding a pane
    /// or tab. Leaves the landed pane focused without calling the host apart
    /// from scrolling the tab strip.
    pub(crate) fn place_thread(&mut self, reference: &str, how: How) -> Option<u32> {
        let how = if self
            .target_pane()
            .and_then(|id| self.root.pane(id))
            .is_some_and(|pane| pane.show.is_empty())
        {
            How::Replace
        } else {
            how
        };
        let pane = self.put_focusing(reference, how, None).ok()?;
        self.focus(pane);
        Some(pane)
    }

    /// The workspace was tagged with a project: if the pane commands act on
    /// shows nothing yet, start a thread there.
    pub fn new_thread_if_empty(&mut self) {
        let pane = self.command_pane();
        if self.root.pane(pane).is_some_and(|p| p.show.is_empty()) {
            self.new_thread_in(pane);
        }
    }

    /// A pane is waiting for the next thread to become active (⌘⇧N, a
    /// picker's New thread).
    pub fn awaits_thread(&self) -> bool {
        self.awaiting_thread.is_some() || self.split_for_thread.is_some()
    }
}

/// Keep keyboard focus on `pane` after replacing its active tab while it was
/// already focused in the active workspace, or after revealing `reference` in
/// `pane`.
pub fn after_replace_in_pane(pane: u32, new: &str) {
    select_thread_of(new);
    focus_view_soon(pane);
}

/// Where an interactive "New thread" action (`new_thread_pane`,
/// `new_thread_in`) should start its thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum NewThreadTarget {
    /// Start a new thread in this project (local folder path or qualified
    /// `remote:` project id).
    Project(String),
    /// A new chat with no project (`host::new_projectless_thread`): the
    /// workspace is untagged and shows a chat with no project, or shows no
    /// thread and zero or multiple projects exist (rather than reaching for
    /// another workspace's active thread).
    Projectless,
    /// The workspace shows a remote thread whose owning project isn't cached
    /// yet: notify the user rather than opening an unrelated local project.
    None,
}

pub(super) fn notify_remote_project_unknown() {
    hal_sdk::remote::devices::notify_unshared();
}

/// If there is exactly one usable project across local projects and paired
/// computers, return its path or qualified `remote:` id. Otherwise return
/// `None` so an untagged empty workspace asks instead of guessing.
pub(super) fn sole_project_in(projects: &[Project], remote_projects: &[String]) -> Option<String> {
    let mut iter =
        projects.iter().map(|p| p.path.as_str()).chain(remote_projects.iter().map(String::as_str));
    let only = iter.next()?;
    iter.next().is_none().then(|| only.to_owned())
}
/// The folder of the project that holds `thread`: where a thread started
/// from beside it goes. Not the thread's own folder, which may be a git
/// worktree made for that thread's work alone.
pub(crate) fn project_holding(projects: &[Project], thread: &str) -> Option<String> {
    projects.iter().find(|p| p.threads.iter().any(|t| t == thread)).map(|p| p.path.clone())
}
