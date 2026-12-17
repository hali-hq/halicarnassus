//! A pane's picker: the searchable list of everything it can show, ranked by
//! what's live and what you went to lately, with tabs that narrow it to one
//! kind of thing (`hal_sdk::scopes`, as ⌘K has; Tab and Shift+Tab). All
//! lists only the files you were in lately; the Files tab searches the
//! project's. What you pick shows in that pane, even if another pane or
//! workspace shows it too.

use hal_sdk::host::{RemoteServer, RemoteShare, RemoteThread};
use hal_sdk::remote::devices::{self, ComputerOffer, Device, NewThread};
use hal_sdk::scopes::{self, Tab};

use super::*;

impl Tiling {
    /// Open pane `pane`'s picker on All with an empty query and its field
    /// focused (once it's drawn).
    pub(super) fn start_picking(&mut self, pane: u32) {
        self.query = Some((pane, String::new()));
        self.pick_scope = None;
        self.pick_device = None;
        self.picked = 0;
        host::set_input_text(&filter_id(pane), "");
        focus_soon(pane);
    }

    /// ⌘N: the pane the commands act on shows its picker instead, in place,
    /// with "New thread" ready for Enter. What it showed goes in its history,
    /// so Escape (or ⌘[, while no computer is paired) brings it back.
    pub fn pick_here(&mut self) {
        let pane = self.command_pane();
        if self.show_picker(pane) {
            self.start_picking(pane);
        }
    }

    /// [`Tiling::pick_here`]'s change to the tree: `pane`'s shown tab
    /// shows nothing (so its picker), focused. Returns whether there was
    /// such a pane.
    pub(super) fn show_picker(&mut self, pane: u32) -> bool {
        let Some(p) = self.root.pane_mut(pane) else { return false };
        p.navigate("");
        self.menu = None;
        self.focus(pane);
        true
    }

    /// Whether `pane`'s shown tab is ⌘N's picker: it shows nothing, but
    /// showed something before, which it can go back to.
    fn picking_in_place(&self, pane: u32) -> bool {
        self.root.pane(pane).is_some_and(|p| p.show.is_empty() && p.can_step(false))
    }

    /// Whether a picker is on screen: a pane showing nothing, or a pane's
    /// title menu.
    pub fn shows_picker(&self) -> bool {
        self.menu.is_some()
            || self
                .pane_ids()
                .into_iter()
                .any(|id| self.root.pane(id).is_some_and(|p| p.show.is_empty()))
    }

    /// Whether an open picker shows its Files tab (the only time
    /// `search_files` runs and `Topic::Files` updates matter).
    pub fn searches_files(&self) -> bool {
        self.query.as_ref().is_some_and(|(id, _)| {
            self.scope_for(*id) == scopes::FILES
                && (self.menu == Some(*id)
                    || self.root.pane(*id).is_some_and(|p| p.show.is_empty()))
        })
    }

    /// The tab pane `pane`'s picker shows: All unless it's the picker open.
    pub(super) fn scope_for(&self, pane: u32) -> &str {
        match (&self.query, &self.pick_scope) {
            (Some((q, _)), Some((p, scope))) if *q == pane && *p == pane => scope,
            _ => scopes::ALL,
        }
    }

    /// Pane `pane`'s picker shows the tab of `scope`, keeping what's typed,
    /// its list scrolled to the top and its field focused.
    pub(super) fn show_scope(&mut self, pane: u32, scope: &str) {
        self.set_scope(pane, scope);
        host::scroll_to_child(&picker_list_id(pane), 0);
        focus_soon(pane);
    }

    /// [`Tiling::show_scope`]'s change to the state.
    pub(super) fn set_scope(&mut self, pane: u32, scope: &str) {
        let query = self.query_for(pane).to_owned();
        self.query = Some((pane, query));
        self.pick_scope = Some((pane, scope.to_owned()));
        self.picked = 0;
    }

    /// Whether Backspace in pane `pane`'s empty picker field goes back to
    /// All: it's the picker open, on a tab typed to.
    pub(super) fn can_go_back(&self, pane: u32) -> bool {
        let shows = self.pick_scope.as_ref().is_some_and(|(p, _)| *p == pane);
        shows && self.scope_for(pane) != scopes::ALL && self.pick_typed.can_go_back()
    }

    /// Pane `pane`'s picker goes to the tab of `scope` by Tab or a click.
    pub(super) fn pick_scope(&mut self, pane: u32, scope: &str) {
        self.pick_typed.forget();
        self.show_scope(pane, scope);
    }

    /// What's typed in pane `pane`'s picker field changed to `text`: a tab's
    /// word and a colon (`f:`) goes to that tab, the field emptied.
    pub(super) fn picker_typed(&mut self, pane: u32, text: &str) {
        // Typing in a picker that wasn't open (Escape closed it, or it's
        // another pane's) starts it on All.
        if self.query.as_ref().is_none_or(|(p, _)| *p != pane) {
            self.pick_scope = None;
            self.pick_device = None;
            self.pick_typed.forget();
        }
        let mut typed = std::mem::take(&mut self.pick_typed);
        let scope = typed.input(text, || {
            let servers = host::remote_servers();
            let shares = self.remote_shares(pane, &servers);
            self.offer(pane, host::catalog(), &host::recent(), &shares, &servers).tabs
        });
        self.pick_typed = typed;
        if let Some(scope) = scope {
            self.query = Some((pane, String::new()));
            self.show_scope(pane, &scope);
            host::set_input_text(&filter_id(pane), "");
            return;
        }
        self.query = Some((pane, text.to_owned()));
        self.picked = 0;
        host::scroll_to_child(&picker_list_id(pane), 0);
    }

    /// What pane `pane`'s picker offers from `catalog` (everything a pane can
    /// show) in the tab it shows: in the Files tab, the files. `shares`:
    /// [`Tiling::remote_shares`], and `servers`, the paired computers
    /// (`host::remote_servers`), read once by the caller.
    pub(super) fn offer(
        &self,
        pane: u32,
        catalog: Vec<CatalogItem>,
        recent: &[String],
        shares: &[RemoteShareOf],
        servers: &[RemoteServer],
    ) -> Offer {
        let (catalog, note) = self.pickable(pane, catalog, shares, servers);
        let tabs = scopes::tabs(
            (catalog.iter())
                .filter(|i| usable(i))
                .map(|i| scopes::scope_of(&i.entry.reference, &i.plugin)),
        );
        if self.scope_for(pane) != scopes::FILES {
            // Whether it's offered is up to [`Tiling::offers_new_chat`].
            return Offer {
                items: catalog,
                recent_files: None,
                tabs,
                folder: None,
                no_project: true,
                note,
            };
        }
        let folder = self.workspace_folder();
        let (items, recent) = file_items(&catalog, self.query_for(pane), folder.as_deref(), recent);
        Offer { items, recent_files: Some(recent), tabs, folder, no_project: false, note }
    }

    /// Whether pane `pane`'s picker offers "New chat without a project"
    /// beside "New thread": when "New thread" goes in a project of this
    /// computer's (else it starts such a chat itself, or the workspace is
    /// another computer's). `projects`: this computer's projects.
    pub(super) fn offers_new_chat(&self, pane: u32, projects: &[Project]) -> bool {
        self.chip_new_thread(pane, || self.workspace_device(&host::remote_servers()), |_| None)
            .is_none()
            && !projects.is_empty()
            && matches!(
                self.new_thread_target_in(None, pane, || projects),
                open::NewThreadTarget::Project(p) if !hal_sdk::is_remote(&p)
            )
    }

    /// Local folder for this workspace's picker file search: its eligible
    /// thread's checkout (`host::thread_location`), else the workspace's tagged
    /// project folder, never remote paths.
    pub(super) fn workspace_folder(&self) -> Option<String> {
        let thread = self.workspace_thread();
        Self::resolve_picker_folder(thread.as_deref(), self.project.as_deref(), |t| {
            let loc = host::thread_location(t)?;
            Some(loc.checkout.unwrap_or(loc.dir))
        })
    }

    /// Pure core of [`Tiling::workspace_folder`], parameterized on thread
    /// checkout lookup for tests.
    pub(super) fn resolve_picker_folder(
        thread: Option<&str>,
        project: Option<&str>,
        thread_folder: impl FnOnce(&str) -> Option<String>,
    ) -> Option<String> {
        if let Some(t) = thread {
            if hal_sdk::is_remote(t) {
                return None;
            }
            if let Some(dir) = thread_folder(t).filter(|d| !d.is_empty() && !hal_sdk::is_remote(d))
            {
                return Some(dir);
            }
        }
        project.filter(|p| !p.is_empty() && !hal_sdk::is_remote(p)).map(str::to_owned)
    }

    pub(super) fn query_for(&self, pane: u32) -> &str {
        match &self.query {
            Some((id, q)) if *id == pane => q,
            _ => "",
        }
    }

    /// Show `reference` in `pane` (picked from its menu or picker), even if
    /// another pane shows it already: you picked it here, so it goes here.
    pub(super) fn show_in(&mut self, pane: u32, reference: &str) -> bool {
        // Picked again where it's shown: another computer's view the
        // computer refused (a project not there yet) asks again, as
        // opening it does (the host remounts it; shown here, it stays here).
        let again = hal_sdk::remote::computer_reference(reference).is_some()
            && (self.root.pane(pane))
                .is_some_and(|p| p.tab_shows().get(p.current_tab()) == Some(&reference));
        let shown = self.put_in(pane, reference);
        if shown {
            select_thread_of(reference);
        }
        if again {
            host::open(reference, Placement::Auto);
        }
        shown
    }

    /// What a picker offers: the sidebar only while this layout doesn't
    /// show it (it's one view, drawn in one pane), and what its device chip
    /// lists ([`devices::device_catalog`]): on a paired computer's, its
    /// threads (this workspace's project's first) and its panels in place of
    /// this Mac's. Also why a computer's panels aren't listed, if they
    /// aren't (`host.computer-panels`' error).
    pub(super) fn pickable(
        &self,
        pane: u32,
        mut catalog: Vec<CatalogItem>,
        shares: &[RemoteShareOf],
        servers: &[RemoteServer],
    ) -> (Vec<CatalogItem>, Option<String>) {
        if self.sidebar_here() {
            catalog.retain(|i| i.entry.reference != SIDEBAR);
        }
        let device = self.device_for(pane, servers);
        let place = self.computer_place();
        let mut note = None;
        // Every shared thread's status, in one read.
        let activity = thread_activity(
            shares
                .iter()
                .flat_map(|(_, share)| share.threads.iter().map(|t| t.summary.id.as_str())),
        );
        let offers = (shares.iter())
            .map(|(server, share)| {
                let place = devices::place_on(server, place.as_deref());
                let panels = host::computer_panels(&place, "");
                if let Err(why) = &panels {
                    note.get_or_insert_with(|| why.clone());
                }
                ComputerOffer {
                    server: server.clone(),
                    threads: remote_thread_items(share, self.project.as_deref(), &activity),
                    panels,
                    entries: host::computer_entries(&place).unwrap_or_default(),
                }
            })
            .collect();
        (devices::device_catalog(catalog, &device, offers), note)
    }

    /// What the paired computers pane `pane`'s picker lists share (each
    /// server's id and share), as last heard: none on This Mac's chip.
    pub(super) fn remote_shares(&self, pane: u32, servers: &[RemoteServer]) -> Vec<RemoteShareOf> {
        let device = self.device_for(pane, servers);
        (servers.iter())
            .filter(|s| device.lists(&s.id))
            .filter_map(|s| Some((s.id.clone(), host::remote_threads(&s.id)?)))
            .collect()
    }

    /// The device this workspace is about: its thread's or project's
    /// computer while it's paired, else This Mac.
    pub(super) fn workspace_device(&self, servers: &[RemoteServer]) -> Device {
        Device::of_place(self.computer_place().as_deref(), |id| servers.iter().any(|s| s.id == id))
    }

    /// The device chip pane `pane`'s picker shows: the one picked while it's
    /// open, else the workspace's; All while no computer is paired (there
    /// are no chips).
    pub(super) fn device_for(&self, pane: u32, servers: &[RemoteServer]) -> Device {
        let chips = devices::devices(servers);
        let selected =
            self.picked_device(pane).cloned().unwrap_or_else(|| self.workspace_device(servers));
        devices::effective(&chips, &selected)
    }

    /// The chip picked in pane `pane`'s open picker, if one was.
    pub(super) fn picked_device(&self, pane: u32) -> Option<&Device> {
        match (&self.query, &self.pick_device) {
            (Some((q, _)), Some((p, device))) if *q == pane && *p == pane => Some(device),
            _ => None,
        }
    }

    /// Pane `pane`'s picker shows chip `device`, keeping what's typed and
    /// the tab, its list scrolled to the top and its field focused.
    pub(super) fn pick_device(&mut self, pane: u32, device: Device) {
        self.set_device(pane, device);
        host::scroll_to_child(&picker_list_id(pane), 0);
        focus_soon(pane);
    }

    /// [`Tiling::pick_device`]'s change to the state.
    pub(super) fn set_device(&mut self, pane: u32, device: Device) {
        let query = self.query_for(pane).to_owned();
        self.query = Some((pane, query));
        self.pick_device = Some((pane, device));
        self.picked = 0;
    }

    /// Where "New thread" goes on the chip picked in pane `pane`'s picker
    /// ([`devices::new_thread_on`]); None when it goes where it always has
    /// ([`Tiling::new_thread_target`]). `workspace`:
    /// [`Tiling::workspace_device`], asked for only when a chip was picked.
    pub(super) fn chip_new_thread(
        &self,
        pane: u32,
        workspace: impl FnOnce() -> Device,
        project_on: impl FnOnce(&str) -> Option<String>,
    ) -> Option<open::NewThreadTarget> {
        let device = self.picked_device(pane)?;
        let target =
            devices::new_thread_on(device, workspace, self.project.as_deref(), project_on)?;
        Some(match target {
            NewThread::Project(p) => open::NewThreadTarget::Project(p),
            NewThread::Projectless => open::NewThreadTarget::Projectless,
            NewThread::Unshared => open::NewThreadTarget::None,
        })
    }

    /// Threads being worked on now (`util::live_threads`) among this
    /// device's `threads` and the paired computers' a picker lists
    /// (`shares`).
    pub(super) fn live_threads(
        threads: &[ThreadSummary],
        shares: &[RemoteShareOf],
        now: u64,
    ) -> Vec<String> {
        let theirs = shares.iter().flat_map(|(_, share)| share.threads.iter().map(|t| &t.summary));
        util::live_threads_in(threads.iter().chain(theirs), now)
    }

    /// The thread or project on another computer this workspace is about,
    /// if it's one.
    fn computer_place(&self) -> Option<String> {
        (self.workspace_thread().filter(|t| hal_sdk::is_remote(t)))
            .or_else(|| self.project.clone().filter(|p| hal_sdk::is_remote(p)))
    }

    /// [`Tiling::show_in`]'s change to the tree: `pane` shows `reference`,
    /// focused, its menu and picker closed. Returns whether there was such a pane.
    /// The sidebar, shown already, is brought up where it is instead.
    pub(super) fn put_in(&mut self, pane: u32, reference: &str) -> bool {
        self.menu = None;
        self.query = None;
        if reference == SIDEBAR && self.raise_sidebar().is_some() {
            return true;
        }
        self.focus(pane);
        let Some(p) = self.root.pane_mut(pane) else { return false };
        p.navigate(reference);
        if computer_terminal_launcher(reference) {
            focus_view_soon(pane);
        }
        true
    }

    /// What this tree's panes and tabs show, and the other workspaces'
    /// (`elsewhere`): a picker leaves these out of Active and Recent.
    pub(super) fn open_references(&self) -> Vec<String> {
        let mut out = self.elsewhere.clone();
        for id in self.pane_ids() {
            let Some(p) = self.root.pane(id) else { continue };
            for show in p.tab_shows() {
                if !show.is_empty() && show != "thread:" && !out.iter().any(|r| r == show) {
                    out.push(show.to_owned());
                }
            }
        }
        for m in &self.minimised {
            for show in m.pane.tab_shows() {
                if !show.is_empty() && show != "thread:" && !out.iter().any(|r| r == show) {
                    out.push(show.to_owned());
                }
            }
        }
        out
    }

    /// A new thread in `pane` (its picker's "New thread"), following the
    /// workspace's project precedence: tagged project first, then `pane`'s (or
    /// the workspace's) thread owning project (local or remote), then the sole
    /// open project, else a chat with no project. It arrives as the active
    /// thread (`thread_activated`).
    pub(super) fn new_thread_in(&mut self, pane: u32) -> bool {
        let target = (self.chip_new_thread(
            pane,
            || self.workspace_device(&host::remote_servers()),
            devices::computer_project,
        ))
        .unwrap_or_else(|| self.new_thread_target(None, pane));
        self.start_new_thread_in(pane, target)
    }

    /// A new chat with no project in `pane` (its picker's "New chat without
    /// a project"). It arrives as the active thread.
    pub(super) fn new_chat_in(&mut self, pane: u32) -> bool {
        self.start_new_thread_in(pane, open::NewThreadTarget::Projectless)
    }

    fn start_new_thread_in(&mut self, pane: u32, target: open::NewThreadTarget) -> bool {
        self.apply_new_thread_in(
            pane,
            target,
            |cwd| host::new_pane_thread(Some(cwd)),
            || host::new_projectless_thread(true),
            open::notify_remote_project_unknown,
        )
    }

    /// Pure core of [`Tiling::new_thread_in`], parameterized on host effects
    /// so tests can verify `awaiting_thread` and focus updates directly.
    pub(super) fn apply_new_thread_in(
        &mut self,
        pane: u32,
        target: open::NewThreadTarget,
        on_project: impl FnOnce(&str),
        on_projectless: impl FnOnce(),
        on_none: impl FnOnce(),
    ) -> bool {
        self.menu = None;
        self.query = None;
        self.split_for_thread = None;
        self.focus(pane);
        match target {
            open::NewThreadTarget::Project(cwd) => {
                self.awaiting_thread = Some(pane);
                on_project(&cwd);
            }
            open::NewThreadTarget::Projectless => {
                self.awaiting_thread = Some(pane);
                on_projectless();
            }
            open::NewThreadTarget::None => on_none(),
        }
        false
    }

    /// ↑/↓ move the highlight, Enter shows it, Escape gives up, Tab and
    /// Shift+Tab go to the next and previous tab.
    pub(super) fn picker_key(&mut self, pane: u32, key: &str) -> bool {
        let query = self.query_for(pane).to_owned();
        let servers = host::remote_servers();
        let shares = self.remote_shares(pane, &servers);
        let (recent, active, open) = (host::recent(), active_ref(), self.open_references());
        let live = Self::live_threads(&host::threads(), &shares, host::now());
        let mut offer = self.offer(pane, host::catalog(), &recent, &shares, &servers);
        offer.no_project = offer.no_project && self.offers_new_chat(pane, &host::projects());
        let ranking =
            Ranking { recent: &recent, active: active.as_deref(), live: &live, open: &open };
        let rows = offer.rows(&query, &ranking, self.scope_for(pane));
        match key {
            // Out of a tab typed to: back to All, the word back (no colon).
            "backspace" if query.is_empty() => {
                if let Some(word) = self.can_go_back(pane).then(|| self.pick_typed.back()).flatten()
                {
                    self.show_scope(pane, scopes::ALL);
                    self.query = Some((pane, word.clone()));
                    host::set_input_text(&filter_id(pane), &word);
                }
            }
            _ if let Some(back) = scopes::device_step(key) => {
                let chips = devices::devices(&servers);
                let device = devices::step(&chips, &self.device_for(pane, &servers), back);
                self.pick_device(pane, device);
            }
            _ if scopes::tab_step(key).is_some() => {
                let back = scopes::tab_step(key).unwrap_or_default();
                let scope = scopes::step(&offer.tabs, self.scope_for(pane), back);
                self.pick_scope(pane, &scope);
            }
            "up" | "down" => {
                self.picked = match key {
                    "up" => self.picked.saturating_sub(1),
                    _ => (self.picked + 1).min(rows.len().saturating_sub(1)),
                };
                let searching = !self.query_for(pane).trim().is_empty();
                // The note on top, when there is one, is the list's first child.
                let note = u32::from(offer.note.is_some());
                host::scroll_to_child(
                    &picker_list_id(pane),
                    picker_row(&rows, self.picked, searching) + note,
                );
            }
            "enter" => match rows.get(self.picked).map(|r| r.pick) {
                Some(Pick::NewThread) => return self.new_thread_in(pane),
                Some(Pick::NewChat) => return self.new_chat_in(pane),
                Some(Pick::Item(item)) => {
                    let reference = item.entry.reference.clone();
                    return self.show_in(pane, &reference);
                }
                None => {}
            },
            "escape" => {
                let closed_menu = self.menu.take() == Some(pane);
                self.query = None;
                // The title menu's field had the keyboard: give it back to
                // what the pane shows.
                if closed_menu {
                    self.give_keyboard(pane);
                } else if self.picking_in_place(pane) {
                    return self.step_pane(pane, false);
                }
            }
            _ => {}
        }
        false
    }

    /// The searchable list of everything a pane can show: a filter field,
    /// "New thread", then what you were in lately (the active thread first),
    /// panels, what plugins list and the other conversations, or the best
    /// matches for what's typed. `fill`: it's the empty pane's, as tall as
    /// the pane (else it's in a menu).
    pub(super) fn picker(&self, pane: &Pane, cx: &Ctx, fill: bool) -> El {
        let id = pane.id;
        let query = self.query_for(id);
        let scope = self.scope_for(id);
        let servers = cx.computers().servers();
        let shares = self.remote_shares(id, servers);
        let mut offer = self.offer(id, cx.catalog.items.to_vec(), cx.recent(), &shares, servers);
        offer.no_project = offer.no_project && self.offers_new_chat(id, cx.projects());
        let live = Self::live_threads(cx.threads(), &shares, cx.now());
        let ranking =
            Ranking { recent: cx.recent(), active: cx.active(), live: &live, open: &cx.open };
        let rows = offer.rows(query, &ranking, scope);
        let searching = !query.trim().is_empty();
        let now = cx.now();
        let mut list = div()
            .id(picker_list_id(id))
            .flex_col()
            .scroll_y()
            .when(fill, |d| d.flex_1().min_h_0())
            // In a pane's title menu, under the tabs and above its own
            // items: short enough that the menu fits the window.
            .when(!fill, |d| d.max_h(240.));
        // Why a workspace on another computer lists this Mac's panels.
        if let Some(note) = offer.note.clone() {
            list = list.child(note_banner(note));
        }
        // A section all from one computer: its chip once, beside the
        // heading, not on every row.
        let one_computer = |section| if searching { None } else { of_one_computer(&rows, section) };
        let mut section = None;
        for (ix, row) in rows.iter().enumerate() {
            if !searching && section != Some(row.section) {
                section = Some(row.section);
                if let Some(heading) = row.section.heading() {
                    let chip = one_computer(row.section).and_then(|r| cx.computer_mark(r));
                    list = list.child(
                        div()
                            .flex_row()
                            .items_center()
                            .gap(6.)
                            .px(10.)
                            .pt(8.)
                            .pb(2.)
                            .text_xs()
                            .medium()
                            .text_color("text-faint")
                            .child(heading)
                            .children(chip),
                    );
                }
            }
            let picked = self.query.as_ref().is_some_and(|(q, _)| *q == id) && ix == self.picked;
            let last_active = match row.pick {
                Pick::Item(item) => last_active(cx.threads(), &item.entry.reference, now),
                Pick::NewThread | Pick::NewChat => None,
            };
            let headed = row.section.heading().is_some();
            let chip = match row.pick {
                Pick::Item(_) if headed && one_computer(row.section).is_some() => None,
                Pick::Item(item) => cx.computer_mark(&item.entry.reference),
                Pick::NewThread | Pick::NewChat => None,
            };
            let (icon_name, title, detail, status, current, click) = match row.pick {
                Pick::NewThread => (
                    "plus",
                    "New thread".to_owned(),
                    String::new(),
                    None,
                    false,
                    action("tile-new-thread", id),
                ),
                Pick::NewChat => (
                    "message",
                    NEW_CHAT.to_owned(),
                    String::new(),
                    None,
                    false,
                    action("tile-new-chat", id),
                ),
                Pick::Item(item) => (
                    item.entry.icon.as_deref().unwrap_or("layout"),
                    item.entry.title.clone(),
                    item.entry.detail.clone().unwrap_or_default(),
                    item.entry.status.as_ref(),
                    pane.show == item.entry.reference,
                    format!("tile-show:{id}:{}", item.entry.reference),
                ),
            };
            list = list.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .min_h(hal_sdk::remote::COMPUTER_MARK_SIZE + 10.)
                    .pl(10.)
                    .pr(hal_sdk::SCROLLBAR_GUTTER)
                    .py(5.)
                    .rounded(6.)
                    .text_sm()
                    .when(picked, |d| d.bg("surface-hover"))
                    .hover(|s| s.bg("surface-hover"))
                    .on_click(click)
                    .child(icon(icon_name).size(13.).flex_none().text_color(if current {
                        "accent"
                    } else {
                        "text-faint"
                    }))
                    .child(div().min_w_0().truncate().text_color("text").child(title))
                    // Keep the computer mark beside the truncated title.
                    .when_some(chip, |d, chip| d.child(chip))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color("text-faint")
                            .child(detail),
                    )
                    .when_some(last_active, |d, ago| {
                        d.child(div().flex_none().text_xs().text_color("text-faint").child(ago))
                    })
                    .when_some(status, |d, status| {
                        d.child(
                            div()
                                .flex_none()
                                .flex_row()
                                .items_center()
                                .gap(5.)
                                .text_xs()
                                .text_color(status_color(status.kind))
                                .child(status_mark(status))
                                .when(fill, |d| d.child(status.label.clone())),
                        )
                    }),
            );
        }
        if rows.is_empty() {
            let empty = match (scope, &offer.folder) {
                (scopes::FILES, None) => "No project here to search",
                (scopes::FILES, Some(_)) if !searching => "No files in this project",
                (scopes::FILES, Some(_)) => "No matching files",
                _ => "No matching results",
            };
            list =
                list.child(div().px(10.).py(12.).text_sm().text_color("text-faint").child(empty));
        }
        let tab_keys = scopes::tab_keys();
        let mut keys = vec!["up", "down", "enter", "escape"];
        keys.extend(tab_keys.iter().map(String::as_str));
        // The device chips, while a computer is paired: ⌘[ and ⌘] step
        // through them here (else they're Pane back and forward).
        let device = self.device_for(id, servers);
        let chips = hal_sdk::remote::devices::chips(cx.computers(), &device, |d| {
            format!("tile-device:{id}:{}", d.key())
        });
        let device_keys = if chips.is_some() { scopes::device_keys() } else { Vec::new() };
        keys.extend(device_keys.iter().map(String::as_str));
        if query.is_empty() && self.can_go_back(id) {
            keys.push("backspace");
        }
        let label = (offer.tabs.iter().find(|t| t.scope == scope))
            .map_or_else(|| scopes::label(scope), |t| t.label.clone());
        let placeholder = match scope {
            scopes::ALL => "Search conversations, panels, terminals…".to_owned(),
            scopes::FILES => match offer.folder.as_deref().and_then(|f| f.rsplit('/').next()) {
                Some(name) if !name.is_empty() => format!("Search files in {name}…"),
                _ => "Search files…".to_owned(),
            },
            scope => scopes::placeholder(scope, &label),
        };
        div()
            .flex_col()
            .gap(4.)
            .when(fill, |d| d.flex_1().min_h_0())
            .child(
                div()
                    .px(8.)
                    .py(5.)
                    .rounded(6.)
                    .bg("surface")
                    .border_1()
                    .border_color("border")
                    .text_sm()
                    .child(text_input(filter_id(id), &placeholder).max_lines(1).intercept(&keys)),
            )
            .when_some(chips, |d, chips| d.child(div().px(2.).child(chips)))
            .child(div().pt(2.).pb(6.).border_b(1.).border_color("border").child(scopes::strip(
                &offer.tabs,
                scope,
                |s| format!("tile-scope:{id}:{s}"),
            )))
            .child(list)
    }
}

/// The reference of a row of `section` when every one there is
/// from the same other computer (so the heading names it once), if so.
fn of_one_computer<'a>(rows: &[PickRow<'a>], section: Section) -> Option<&'a str> {
    let mut panels = rows.iter().filter(|r| r.section == section).filter_map(|r| match r.pick {
        Pick::Item(item) => Some(item.entry.reference.as_str()),
        Pick::NewThread | Pick::NewChat => None,
    });
    let first = panels.next()?;
    let server = hal_sdk::remote::pane_server(first)?;
    panels.all(|r| hal_sdk::remote::pane_server(r) == Some(server)).then_some(first)
}

/// A note above a list (why it lists this Mac's panels), readable on any
/// theme.
pub(super) fn note_banner(note: String) -> El {
    div()
        .mx(4.)
        .my(4.)
        .px(10.)
        .py(6.)
        .rounded(6.)
        .border_1()
        .border_color("border")
        .bg("surface")
        .text_xs()
        .text_color("text-muted")
        .child(note)
}

pub(super) fn filter_id(pane: u32) -> String {
    format!("tile-filter-{pane}")
}

/// The id of pane `pane`'s picker list (the box that scrolls).
pub(super) fn picker_list_id(pane: u32) -> String {
    format!("tile-picker-{pane}")
}

/// Where row `ix` of `rows` sits among the picker list's children: when
/// not searching, each section with a heading starts with it. The first row
/// of a section gives its heading's place, so the heading scrolls into view
/// too.
pub(super) fn picker_row(rows: &[PickRow], ix: usize, searching: bool) -> u32 {
    if searching || rows.is_empty() {
        return ix as u32;
    }
    let ix = ix.min(rows.len() - 1);
    let mut headings = 0;
    let mut section = None;
    let mut heads_section = false;
    for row in &rows[..=ix] {
        heads_section = section != Some(row.section) && row.section.heading().is_some();
        if section != Some(row.section) {
            section = Some(row.section);
            headings += usize::from(heads_section);
        }
    }
    u32::try_from(ix + headings - usize::from(heads_section)).unwrap_or(u32::MAX)
}

/// The pane a picker field belongs to.
pub(super) fn picker_input(input: &str) -> Option<u32> {
    input.strip_prefix("tile-filter-")?.parse().ok()
}

/// The picker's row for a chat with no project.
const NEW_CHAT: &str = "New chat without a project";
/// What typing finds [`NEW_CHAT`] by.
const NEW_CHAT_KEYWORDS: &str = "New chat without a project no project projectless scratch";

/// What a picker row does.
#[derive(Clone, Copy)]
pub(super) enum Pick<'a> {
    /// Start a new thread in the pane.
    NewThread,
    /// Start a new chat with no project in the pane.
    NewChat,
    /// Show this in the pane.
    Item(&'a CatalogItem),
}

/// What a picker offers in the tab it shows ([`Tiling::offer`]).
pub(super) struct Offer {
    /// What it lists from: in the Files tab, the files in order.
    pub(super) items: Vec<CatalogItem>,
    /// In the Files tab, how many of `items` lead as recent.
    pub(super) recent_files: Option<usize>,
    /// The tabs there are.
    pub(super) tabs: Vec<Tab>,
    /// In the Files tab, the folder searched, if there's one.
    pub(super) folder: Option<String>,
    /// Whether to offer "New chat without a project" beside "New thread"
    /// (which starts one itself when there's no project to start it in).
    pub(super) no_project: bool,
    /// Why a paired computer's panels aren't listed, if they aren't: this
    /// Mac's are, in their place.
    pub(super) note: Option<String>,
}

impl Offer {
    /// The rows for `query` in the tab of `scope`.
    pub(super) fn rows<'a>(
        &'a self,
        query: &str,
        ranking: &Ranking,
        scope: &str,
    ) -> Vec<PickRow<'a>> {
        match self.recent_files {
            Some(recent) => (self.items.iter().enumerate())
                .map(|(ix, i)| PickRow {
                    pick: Pick::Item(i),
                    section: if ix < recent { Section::Recent } else { Section::Files },
                })
                .collect(),
            None => picker_items(&self.items, query, ranking, scope, self.no_project),
        }
    }
}

/// Where a row is listed when nothing's typed, in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Section {
    /// "New thread" and the plugins' launchers ("New web page"), above
    /// everything (no heading).
    Actions,
    /// Threads being worked on (`util::live_threads`) that no pane shows.
    Live,
    /// Where the user went lately, that no pane shows.
    Recent,
    Panels,
    /// What plugins list: terminals, open files…
    Open,
    Conversations,
    /// The project's files, in the Files tab.
    Files,
}

impl Section {
    pub(super) fn heading(self) -> Option<&'static str> {
        match self {
            Section::Actions => None,
            Section::Live => Some("Active"),
            Section::Recent => Some("Recent"),
            Section::Panels => Some("Panels"),
            Section::Open => Some("Open"),
            Section::Conversations => Some("Conversations"),
            Section::Files => Some("Files"),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct PickRow<'a> {
    pub(super) pick: Pick<'a>,
    pub(super) section: Section,
}

/// Conversations listed below the recent ones; typing finds the rest.
pub(super) const SHOWN_CONVERSATIONS: usize = 30;

/// A launcher: a catalog entry `<kind>:new` ("New web page", "New
/// terminal"). The plugin that shows its kind swaps a pane asked to show it
/// for the new thing (`show-instead`), so it's never a place of its own.
pub fn is_launcher(reference: &str) -> bool {
    hal_sdk::remote::is_launcher(reference)
}

/// Whether a pane's history keeps `reference` for ⌘[ / ⌘]: an empty pane
/// (its picker), one standing for the active thread, or a launcher isn't a
/// place.
pub(super) fn is_place(reference: &str) -> bool {
    !reference.is_empty() && reference != "thread:" && !is_launcher(reference)
}

/// How many of the project's files the Files tab lists.
pub(super) const SHOWN_FILES: u32 = 60;

/// A file search: (folder, query) and what it found.
type FileSearch = ((String, String), Vec<String>);

thread_local! {
    /// The last file search. The layout renders often (on every change
    /// anywhere), the query rarely changes.
    static FILE_SEARCH: std::cell::RefCell<Option<FileSearch>> =
        const { std::cell::RefCell::new(None) };
}

/// Clear the cached file search (called on `HostEvent::FilesChanged` so a
/// cold index that initially returned empty populates as soon as it finishes).
pub fn clear_file_search() {
    FILE_SEARCH.with_borrow_mut(|last| *last = None);
}

/// The Files tab's list: the files of the workspace's local folder `cwd`
/// matching `query` (all of them with nothing typed), and the open ones in
/// `catalog`, the ones you were in lately (`recent`) first. Also how many
/// lead as recent.
pub(super) fn file_items(
    catalog: &[CatalogItem],
    query: &str,
    cwd: Option<&str>,
    recent: &[String],
) -> (Vec<CatalogItem>, usize) {
    file_items_using(catalog, query, cwd, recent, host::search_files)
}

/// Pure/testable core of [`file_items`], parameterized on `search_files`.
pub(super) fn file_items_using(
    catalog: &[CatalogItem],
    query: &str,
    cwd: Option<&str>,
    recent: &[String],
    search: impl FnOnce(&str, &str, u32) -> Vec<String>,
) -> (Vec<CatalogItem>, usize) {
    let query = query.trim();
    let cwd = cwd.filter(|cwd| !cwd.is_empty() && !hal_sdk::is_remote(cwd));
    let found = cwd.map_or_else(Vec::new, |cwd| {
        let key = (cwd.to_owned(), query.to_owned());
        FILE_SEARCH.with_borrow_mut(|last| match last {
            Some((k, found)) if *k == key => found.clone(),
            _ => {
                let found = search(cwd, query, SHOWN_FILES);
                *last = Some((key, found.clone()));
                found
            }
        })
    });
    let open: Vec<String> = (catalog.iter())
        .filter_map(|i| Some(Ref::parse(&i.entry.reference)?.id_of(Ref::FILE)?.to_owned()))
        .collect();
    let files = scopes::rank_files(query, cwd, None, recent, &open, &found);
    let leading = files.iter().take_while(|f| f.recent).count();
    let items = files
        .into_iter()
        .map(|f| {
            let shown = cwd.and_then(|c| scopes::strip_cwd(&f.path, c)).unwrap_or(&f.path);
            let (dir, name) = shown.rsplit_once('/').unwrap_or(("", shown));
            CatalogItem {
                plugin: "hal".into(),
                entry: CatalogEntry {
                    reference: Ref::file(f.path.as_str()).as_string(),
                    title: name.to_owned(),
                    icon: Some("file".into()),
                    detail: Some(dir.to_owned()),
                    ..Default::default()
                },
            }
        })
        .collect();
    (items, leading)
}

/// Make the thread `reference` names the active one, if it names one and it
/// isn't already: what showing it in a pane means.
pub(super) fn select_thread_of(reference: &str) {
    // Tests have no host: what `open` does to the tree runs all the same.
    if cfg!(test) {
        return;
    }
    if let Some(thread) = reference.strip_prefix("thread:").filter(|t| !t.is_empty())
        && host::active_thread().as_deref() != Some(thread)
    {
        host::select_thread(thread);
    }
}

pub(super) fn active_ref() -> Option<String> {
    host::active_thread().map(|t| Ref::thread(t).as_string())
}

/// When the thread `reference` names was last active, as "5 min ago" (see
/// [`util::ago`]); `None` if it names no thread, or one working now (its
/// status says so).
pub(super) fn last_active(threads: &[ThreadSummary], reference: &str, now: u64) -> Option<String> {
    let id = reference.strip_prefix("thread:").filter(|t| !t.is_empty())?;
    let thread = threads.iter().find(|t| t.id == id)?;
    (thread.status != ThreadStatus::Running).then(|| util::ago(thread.updated_at, now))
}

/// A paired computer's server id and what it shares
/// ([`Tiling::remote_shares`]).
pub(super) type RemoteShareOf = (String, RemoteShare);

/// The threads a paired computer shares (`share`) as catalog entries, which
/// the host's catalog (this device's threads) doesn't list: those of
/// `project` (the workspace's, when it's that computer's) first, since the
/// workspace is about them, then the rest, each most recently updated
/// first. Each one's status is the host's (`activity`, by id): none until
/// that computer has sent its list on this connection.
pub(super) fn remote_thread_items(
    share: &RemoteShare,
    project: Option<&str>,
    activity: &HashMap<String, host::ThreadState>,
) -> Vec<CatalogItem> {
    let mut threads: Vec<&RemoteThread> = share.threads.iter().collect();
    threads.sort_by_key(|t| {
        (Some(t.project.as_str()) != project, std::cmp::Reverse(t.summary.updated_at))
    });
    (threads.into_iter())
        .map(|t| {
            let name = (share.projects.iter())
                .find(|p| p.id == t.project)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| hal_sdk::remote::project_name(&t.project).to_owned());
            remote_thread_item(&t.summary, &name, activity.get(&t.summary.id))
        })
        .collect()
}

/// A catalog entry for a paired computer's thread, as the host lists its
/// own, with what the host says it's doing (`activity`).
fn remote_thread_item(
    thread: &ThreadSummary,
    project_name: &str,
    activity: Option<&host::ThreadState>,
) -> CatalogItem {
    CatalogItem {
        plugin: "hal".into(),
        entry: CatalogEntry {
            reference: Ref::thread(thread.id.as_str()).as_string(),
            title: thread.title.clone().unwrap_or_else(|| "New thread".into()),
            icon: Some("message".into()),
            detail: Some(project_name.to_owned()),
            busy: activity.is_some_and(|a| a.running),
            status: activity.and_then(|a| a.status.clone()),
            keywords: Vec::new(),
            resolves_in_place: false,
        },
    }
}

/// What a picker ranks its catalog by.
pub(super) struct Ranking<'a> {
    /// Where the user went lately (`host::recent`), most recent first.
    pub(super) recent: &'a [String],
    /// The active thread's reference, which counts as the most recent.
    pub(super) active: Option<&'a str>,
    /// Threads being worked on (`util::live_threads`), most recently updated
    /// first.
    pub(super) live: &'a [String],
    /// What the layout shows already, in a pane or tab of any workspace:
    /// never suggested (picking it goes there).
    pub(super) open: &'a [String],
}

impl Ranking<'_> {
    /// How recently the user was at `reference` ([`util::recency`]); a live
    /// thread counts as visited at its place in `live`, so search ranks it
    /// among the recent ones.
    pub(super) fn rank(&self, reference: &str) -> Option<usize> {
        let visited = util::recency(reference, self.active, self.recent);
        let live = self.live.iter().position(|r| r == reference).map(|ix| ix + 1);
        visited.into_iter().chain(live).min()
    }

    pub(super) fn is_open(&self, reference: &str) -> bool {
        self.open.iter().any(|r| r == reference)
    }
}

/// Whether a picker lists `item`: parts of a conversation pane aren't.
fn usable(item: &CatalogItem) -> bool {
    !CONVERSATION_PARTS.iter().any(|p| item.entry.reference.strip_prefix("panel:") == Some(*p))
}

/// What a picker lists in the tab of `scope` (not Files), the way ⌘K does.
/// With nothing typed: "New thread" (and, with `no_project`, "New chat
/// without a project"), then the threads being worked on
/// (Active) and the places you were in lately (Recent, the active thread
/// first), neither of them already open in a pane, then panels, what
/// plugins list and the other conversations (most recently updated first).
/// Else the best matches, recently used ones ahead of close calls. Files
/// are only listed when you were in them lately: the Files tab searches
/// them.
pub(super) fn picker_items<'a>(
    catalog: &'a [CatalogItem],
    query: &str,
    ranking: &Ranking,
    scope: &str,
    no_project: bool,
) -> Vec<PickRow<'a>> {
    let usable = catalog.iter().filter(|i| {
        let reference = &i.entry.reference;
        let kind = scopes::scope_of(reference, &i.plugin);
        usable(i)
            && (scope == scopes::ALL || kind == scope)
            && (kind != scopes::FILES || ranking.rank(reference).is_some())
    });
    let new_thread = scope == scopes::ALL || scope == scopes::THREADS;
    let query = query.trim();
    if query.is_empty() {
        let mut out = Vec::new();
        if new_thread {
            out.push(PickRow { pick: Pick::NewThread, section: Section::Actions });
            if no_project {
                out.push(PickRow { pick: Pick::NewChat, section: Section::Actions });
            }
        }
        out.extend(
            usable
                .clone()
                .filter(|i| is_launcher(&i.entry.reference))
                .map(|i| PickRow { pick: Pick::Item(i), section: Section::Actions }),
        );
        let usable = usable.filter(|i| !is_launcher(&i.entry.reference));
        let live: Vec<&CatalogItem> = ranking
            .live
            .iter()
            .filter(|r| !ranking.is_open(r))
            .filter_map(|r| usable.clone().find(|i| i.entry.reference == *r))
            .take(util::SHOWN_LIVE)
            .collect();
        let is_live = |i: &CatalogItem| live.iter().any(|l| l.entry.reference == i.entry.reference);
        // The same ranking as ⌘K's, the active thread first.
        let mut ranked: Vec<(usize, &CatalogItem)> = usable
            .clone()
            .filter(|i| !ranking.is_open(&i.entry.reference) && !is_live(i))
            .filter_map(|i| {
                Some((util::recency(&i.entry.reference, ranking.active, ranking.recent)?, i))
            })
            .collect();
        ranked.sort_by_key(|(r, _)| *r);
        let shown = util::SHOWN_RECENT + usize::from(ranked.first().is_some_and(|(r, _)| *r == 0));
        ranked.truncate(shown);
        let is_recent =
            |i: &CatalogItem| ranked.iter().any(|(_, r)| r.entry.reference == i.entry.reference);
        out.extend(live.iter().map(|i| PickRow { pick: Pick::Item(i), section: Section::Live }));
        out.extend(
            ranked.iter().map(|(_, i)| PickRow { pick: Pick::Item(i), section: Section::Recent }),
        );
        let rest: Vec<&CatalogItem> = usable.filter(|i| !is_live(i) && !is_recent(i)).collect();
        for (section, limit) in [
            (Section::Panels, usize::MAX),
            (Section::Open, usize::MAX),
            (Section::Conversations, SHOWN_CONVERSATIONS),
        ] {
            out.extend(
                rest.iter()
                    .filter(|i| section_of(i) == section)
                    .take(limit)
                    .map(|i| PickRow { pick: Pick::Item(i), section }),
            );
        }
        return out;
    }
    let mut haystack = String::new();
    let mut scored: Vec<(i32, PickRow)> = usable
        .filter_map(|i| {
            haystack.clear();
            haystack.push_str(&i.entry.title);
            haystack.push(' ');
            haystack.push_str(i.entry.detail.as_deref().unwrap_or(""));
            for keyword in &i.entry.keywords {
                haystack.push(' ');
                haystack.push_str(keyword);
            }
            let score = util::fuzzy_score(query, &haystack)?;
            let bonus = util::recency_bonus(ranking.rank(&i.entry.reference));
            Some((score + bonus, PickRow { pick: Pick::Item(i), section: section_of(i) }))
        })
        .collect();
    if let Some(score) = util::fuzzy_score(query, "New thread").filter(|_| new_thread) {
        scored.push((score, PickRow { pick: Pick::NewThread, section: Section::Actions }));
    }
    if let Some(score) =
        util::fuzzy_score(query, NEW_CHAT_KEYWORDS).filter(|_| new_thread && no_project)
    {
        scored.push((score, PickRow { pick: Pick::NewChat, section: Section::Actions }));
    }
    // Stable: equal scores keep the catalog's order.
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.into_iter().take(30).map(|(_, row)| row).collect()
}

/// Whether `reference` is another computer's panel (`remote:<server>:panel:…`).
fn is_computer_panel(reference: &str) -> bool {
    hal_sdk::remote::computer_reference(reference)
        .is_some_and(|(_, inner)| inner.starts_with("panel:"))
}

/// Which section an item goes in when it isn't recent.
pub(super) fn section_of(item: &CatalogItem) -> Section {
    if is_launcher(&item.entry.reference) {
        return Section::Actions;
    }
    if is_computer_panel(&item.entry.reference) {
        return Section::Panels;
    }
    match Ref::parse(&item.entry.reference).map(|r| r.kind).as_deref() {
        Some(Ref::THREAD) => Section::Conversations,
        Some(Ref::PANEL) => Section::Panels,
        _ => Section::Open,
    }
}
