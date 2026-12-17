//! Which pane the commands act on and which has the keyboard, and the arrow keys
//! that move between panes.

use super::*;

/// A direction the arrow keys move a pane in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

impl Dir {
    /// `left`, `right`, `up` or `down`, as keys and command names end.
    pub(crate) fn from_key(key: &str) -> Option<Dir> {
        Some(match key {
            "left" => Dir::Left,
            "right" => Dir::Right,
            "up" => Dir::Up,
            "down" => Dir::Down,
            _ => return None,
        })
    }

    /// The split axis it moves along, and whether it moves towards the start.
    pub(super) fn axis(self) -> (Axis, bool) {
        match self {
            Dir::Left => (Axis::Horizontal, true),
            Dir::Right => (Axis::Horizontal, false),
            Dir::Up => (Axis::Vertical, true),
            Dir::Down => (Axis::Vertical, false),
        }
    }

    pub(super) fn opposite(self) -> Dir {
        match self {
            Dir::Left => Dir::Right,
            Dir::Right => Dir::Left,
            Dir::Up => Dir::Down,
            Dir::Down => Dir::Up,
        }
    }
}

impl Tiling {
    /// The focused pane, or the first one if it's gone.
    pub(super) fn focused(&self) -> u32 {
        if self.root.pane(self.focused).is_some() {
            return self.focused;
        }
        let mut ids = Vec::new();
        self.root.pane_ids(&mut ids);
        ids[0]
    }

    /// Whether `pane` is the currently focused pane in this workspace.
    pub fn is_focused(&self, pane: u32) -> bool {
        self.focused() == pane
    }

    #[cfg(test)]
    pub(crate) fn focus_pane_for_test(&mut self, pane: u32) {
        self.focus(pane);
    }

    /// Make `pane` the one commands and `open` act on.
    pub(super) fn focus(&mut self, pane: u32) {
        self.focused = pane;
        self.recent.retain(|&id| id != pane);
        self.recent.insert(0, pane);
        self.recent.truncate(32);
    }

    /// The user went to `pane` (clicked its header): it becomes the focused,
    /// most recent pane, and a ghost being placed is given up on. Returns
    /// whether that changed anything.
    pub(super) fn focus_pane(&mut self, pane: u32) -> bool {
        if self.root.pane(pane).is_none() {
            return false;
        }
        let gave_up = self.drop_ghost();
        let changed = gave_up || self.focused != pane || self.recent.first() != Some(&pane);
        self.focus(pane);
        changed
    }

    /// Pane `pane`'s picker field took the keyboard: it becomes the focused,
    /// most recent pane. Unlike [`Tiling::focus_pane`], a ghost being placed
    /// stays (a field focused late, on a timer, isn't the user going
    /// somewhere). Returns whether that changed anything.
    pub(super) fn focus_picker(&mut self, pane: u32) -> bool {
        if self.root.pane(pane).is_none()
            || (self.focused == pane && self.recent.first() == Some(&pane))
        {
            return false;
        }
        self.focus(pane);
        true
    }

    /// Where `open` puts something: the pane used last that isn't a fixed
    /// panel, else the first such pane.
    pub(super) fn target_pane(&self) -> Option<u32> {
        let usable = |id: &u32| self.root.pane(*id).is_some_and(|p| !p.is_fixed());
        self.recent
            .iter()
            .copied()
            .find(usable)
            .or_else(|| self.pane_ids().into_iter().find(usable))
    }

    /// The view mounted in pane `pane`'s slot, once drawn (empty panes mount
    /// `hal.layouts/picker` there too).
    pub(super) fn pane_view(&self, pane: u32) -> Option<u64> {
        let slot = slot_of(self.root.pane(pane)?);
        let views = host::views();
        let layout = views.iter().find(|v| v.slot == "layout" && v.plugin == crate::ID)?.id;
        views.iter().find(|v| v.parent == Some(layout) && v.slot == slot).map(|v| v.id)
    }

    /// Give the keyboard to what pane `pane` shows (including a mounted
    /// empty-pane picker), falling back to focusing its filter field once
    /// drawn if the view isn't mounted yet.
    pub(super) fn give_keyboard(&self, pane: u32) {
        match self.pane_view(pane) {
            Some(view) => host::focus_view(view),
            None => focus_soon(pane),
        }
    }

    /// The user focused view `view` (`host::focused_view`): focus the pane
    /// it's in, if it's one of ours. Returns whether that changed anything.
    pub fn focus_view(&mut self, view: u64) -> bool {
        let views = host::views();
        let mut at = views.iter().find(|v| v.id == view);
        while let Some(v) = at {
            let parent = v.parent.and_then(|p| views.iter().find(|w| w.id == p));
            if let Some(layout) = parent
                && layout.slot == "layout"
                && layout.plugin == crate::ID
            {
                let pane = match v.slot.as_str() {
                    SIDEBAR_SLOT => self.showing(SIDEBAR),
                    slot => slot
                        .strip_prefix("pane-")
                        .and_then(|s| s.split('/').next())
                        .and_then(|s| s.parse().ok()),
                };
                let Some(id) = pane.filter(|id| self.root.pane(*id).is_some()) else {
                    return false;
                };
                // Going to a pane gives up on placing a ghost.
                let gave_up = self.drop_ghost();
                let changed = gave_up || self.focused != id || self.recent.first() != Some(&id);
                self.focus(id);
                // A click in a conversation's header lands outside its
                // `thread:` view, so the host can't tell; say it here. Going
                // to another pane by keys says it too, so the host knows the
                // user is looking at it (it clears a finished turn's mark).
                if let Some(thread) =
                    self.root.pane(id).and_then(|p| p.show.strip_prefix("thread:"))
                    && !thread.is_empty()
                    && (changed || host::active_thread().as_deref() != Some(thread))
                {
                    host::select_thread(thread);
                } else if self.root.pane(id).is_some_and(|p| p.show.is_empty()) {
                    // Ready for typing as soon as the user presses anywhere in
                    // an empty pane.
                    host::focus_input(&filter_id(id));
                }
                return changed;
            }
            at = parent;
        }
        false
    }

    /// The focused pane and the panel it shows, unless that's the sidebar:
    /// going to it counts as a visit (`host::visit`), which the host can't
    /// tell from clicking in the sidebar.
    pub fn focused_panel(&self) -> Option<(u32, &str)> {
        let pane = self.root.pane(self.focused())?;
        (pane.show.starts_with("panel:") && pane.show != SIDEBAR)
            .then_some((pane.id, pane.show.as_str()))
    }

    /// The pane ⌘D, ⇧⌘D and ⌘W act on, and the one the accent marks: the
    /// focused pane (a terminal or Files panel included), unless that's the
    /// sidebar, so a click there doesn't make it the target; then the pane
    /// used last, else the first, else the sidebar itself.
    pub fn command_pane(&self) -> u32 {
        let focused = self.focused();
        let usable = |id: &u32| self.root.pane(*id).is_some_and(|p| p.show != SIDEBAR);
        if usable(&focused) {
            return focused;
        }
        let ids = self.pane_ids();
        self.recent
            .iter()
            .copied()
            .find(|id| ids.contains(id) && usable(id))
            .or_else(|| ids.iter().copied().find(usable))
            .unwrap_or(focused)
    }

    /// ⌥⌘ + arrow: focus the pane next to the focused one (or, from the
    /// sidebar, the one commands act on), and give it the keyboard
    /// (`host::focus_view`: its composer, terminal, file, or mounted picker
    /// field). Every pane but the sidebar is a stop, panels such as the
    /// terminal included. Returns whether that changed anything.
    pub fn focus_dir(&mut self, dir: Dir) -> bool {
        self.drop_ghost();
        let stop = |id: u32| self.root.pane(id).is_some_and(|p| p.show != SIDEBAR);
        let from = self.command_pane();
        let rects: Vec<_> =
            self.root.rects().into_iter().filter(|(id, _)| *id == from || stop(*id)).collect();
        let Some(to) = neighbor(&rects, from, dir, &self.recent) else {
            return false;
        };
        self.focus(to);
        self.give_keyboard(to);
        true
    }

    /// The panes ⌃1…⌃9 and ⌃0 go to, in that order: every pane but the
    /// sidebar, read like a page, by where each one's top left corner is
    /// (row by row, left to right). From `A B D / A C D`, that's A, B, D,
    /// C. Ten at most.
    pub fn numbered(&self) -> Vec<u32> {
        // Fractions of the layout, rounded so that sizes adding up to a
        // hair off don't break a row apart.
        let at = |f: f32| (f * 10_000.).round() as i32;
        let mut rects: Vec<_> = self
            .root
            .rects()
            .into_iter()
            .filter(|(id, _)| self.root.pane(*id).is_some_and(|p| p.show != SIDEBAR))
            .map(|(id, r)| ((at(r[1]), at(r[0])), id))
            .collect();
        rects.sort_unstable();
        rects.into_iter().map(|(_, id)| id).take(PANE_NUMBERS).collect()
    }

    /// ⌃1…⌃9, ⌃0: focus the pane numbered `n` (from 0, as
    /// [`Tiling::numbered`] lists them) and give it the keyboard, like ⌥⌘ +
    /// arrow. Returns whether there's such a pane.
    pub fn focus_number(&mut self, n: usize) -> bool {
        let Some(to) = self.numbered().get(n).copied() else {
            return false;
        };
        self.drop_ghost();
        self.focus(to);
        self.give_keyboard(to);
        true
    }

    /// Make `pane` the focused one and give it the keyboard, as if the user
    /// went there; what it shows becomes the active thread if it's one
    /// (`hal open --focus`).
    pub fn focus_on(&mut self, pane: u32) {
        let pane = if self.root.pane(pane).is_none() {
            let Some(id) = self.restore_minimised_pane(pane, None) else { return };
            id
        } else {
            pane
        };
        let Some(show) = self.root.pane(pane).map(|p| p.show.clone()) else { return };
        self.focus(pane);
        self.after_tab_change(pane, &show);
    }

    /// The pane `open` would use: see [`Tiling::target_pane`].
    pub fn open_target(&self) -> Option<u32> {
        self.target_pane()
    }

    /// [`Tiling::command_pane`] as it was in the tree `root`.
    pub(super) fn command_pane_in(&self, root: &Tile) -> u32 {
        let usable = |id: &u32| root.pane(*id).is_some_and(|p| p.show != SIDEBAR);
        let mut ids = Vec::new();
        root.pane_ids(&mut ids);
        Some(self.focused)
            .filter(|id| ids.contains(id))
            .into_iter()
            .chain(self.recent.iter().copied())
            .chain(ids.iter().copied())
            .find(|id| ids.contains(id) && usable(id))
            .unwrap_or(ids[0])
    }

    /// The slot of the pane the accent marks ([`Tiling::command_pane`]), as
    /// the views in it are mounted.
    pub fn command_slot(&self) -> String {
        self.root.pane(self.command_pane()).map(slot_of).unwrap_or_default()
    }

    /// The thread this workspace is about: the one shown in the pane focused
    /// most recently of those showing an eligible thread (else the first in the
    /// tree that does). When the workspace is tagged with a project, only
    /// threads belonging to that project are eligible, so a foreign thread in a
    /// mixed-project split never hides the workspace's own worktree thread.
    /// Tabs behind others don't count.
    pub fn workspace_thread(&self) -> Option<String> {
        if self.project.is_none() {
            return self.workspace_thread_with(|_| None);
        }
        let projects = OnceCell::new();
        self.workspace_thread_with(|thread| {
            if hal_sdk::is_remote(thread) {
                host::remote_thread_info(thread).map(|r| r.project)
            } else {
                open::project_holding(projects.get_or_init(host::projects), thread)
            }
        })
    }

    /// Pure core of [`Tiling::workspace_thread`], parameterized on thread →
    /// owning project lookup for tests.
    pub(super) fn workspace_thread_with(
        &self,
        project_of: impl Fn(&str) -> Option<String>,
    ) -> Option<String> {
        let mut ids = Vec::new();
        self.root.pane_ids(&mut ids);
        let mut seen = Vec::with_capacity(ids.len());
        Some(self.focused)
            .into_iter()
            .chain(self.recent.iter().copied())
            .chain(ids.iter().copied())
            .find_map(|id| {
                if !ids.contains(&id) || seen.contains(&id) {
                    return None;
                }
                seen.push(id);
                let thread =
                    self.root.pane(id)?.show.strip_prefix("thread:").filter(|t| !t.is_empty())?;
                if let Some(project) = self.project.as_deref()
                    && project_of(thread).as_deref() != Some(project)
                {
                    return None;
                }
                Some(thread.to_owned())
            })
    }

    /// The thread the pane commands act on shows, if it shows one.
    pub fn command_thread(&self) -> Option<String> {
        let show = &self.root.pane(self.command_pane())?.show;
        show.strip_prefix("thread:").filter(|t| !t.is_empty()).map(str::to_owned)
    }

    /// What the pane commands act on shows: a workspace tab's title when it
    /// has no name.
    pub fn command_reference(&self) -> &str {
        self.root.pane(self.command_pane()).map_or("", |p| p.show.as_str())
    }

    /// What the pane the commands act on is called: the name the user gave
    /// its tab, else what it shows (a workspace without a name of its own
    /// goes by it).
    pub fn command_title(&self, catalog: &CatalogIndex<'_>) -> String {
        match self.root.pane(self.command_pane()).and_then(Pane::shown_name) {
            Some(name) => name.to_owned(),
            None => title_of(catalog, self.command_reference()),
        }
    }

    /// Give the keyboard back to the focused pane once it's drawn (its
    /// workspace was just switched to): what it shows, or its picker.
    pub fn refocus_soon(&mut self) {
        let pane = self.command_pane();
        self.focus(pane);
        match self.root.pane(pane) {
            Some(p) if p.show.is_empty() => self.start_picking(pane),
            Some(_) => focus_view_soon(pane),
            None => {}
        }
    }
}

/// Whether `reference` is a paired computer's "New terminal": the pane it
/// lands in takes the keyboard, which it hands on to the terminal once that
/// opens, as a local new terminal takes it.
pub(super) fn computer_terminal_launcher(reference: &str) -> bool {
    hal_sdk::remote::computer_reference(reference)
        .is_some_and(|(_, inner)| inner == hal_sdk::remote::NEW_TERMINAL)
}

/// Give the keyboard to what pane `pane` shows, once it's mounted.
pub(super) fn focus_view_soon(pane: u32) {
    host::set_timer(30, &format!("tile-focus-view:{pane}"));
    host::set_timer(250, &format!("tile-focus-view:{pane}:again"));
}

/// Focus pane `pane`'s field once it's drawn. A second try later covers a
/// slow render (the field doesn't exist until then).
pub(super) fn focus_soon(pane: u32) {
    host::set_timer(30, &format!("tile-focus:{pane}"));
    host::set_timer(250, &format!("tile-focus:{pane}:again"));
}

/// The pane in `rects` next to `from` in direction `dir`: of those wholly on
/// that side and lined up with it, the nearest, then the most overlapping.
/// A tie goes to the pane we just came from (`recent`, most recent first:
/// right then left comes back), else the top one (the left one going up or
/// down), not to whichever was used last some time ago: from the middle of
/// `A C D / B C D`, ⌥⌘← lands on A unless we came from B.
pub(super) fn neighbor(
    rects: &[(u32, [f32; 4])],
    from: u32,
    dir: Dir,
    recent: &[u32],
) -> Option<u32> {
    const EPS: f32 = 1e-3;
    let r = rects.iter().find(|(id, _)| *id == from)?.1;
    let came_from = match recent {
        [now, before, ..] if *now == from => Some(*before),
        [before, ..] if *before != from => Some(*before),
        _ => None,
    };
    rects
        .iter()
        .filter(|(id, _)| *id != from)
        .filter_map(|&(id, c)| {
            let (gap, overlap, start) = match dir {
                Dir::Left => (r[0] - c[2], c[3].min(r[3]) - c[1].max(r[1]), c[1]),
                Dir::Right => (c[0] - r[2], c[3].min(r[3]) - c[1].max(r[1]), c[1]),
                Dir::Up => (r[1] - c[3], c[2].min(r[2]) - c[0].max(r[0]), c[0]),
                Dir::Down => (c[1] - r[3], c[2].min(r[2]) - c[0].max(r[0]), c[0]),
            };
            (gap > -EPS && overlap > EPS).then_some((id, gap, overlap, start))
        })
        .min_by(|a, b| {
            let close = |x: f32, y: f32| (x - y).abs() <= EPS;
            let gap = if close(a.1, b.1) { std::cmp::Ordering::Equal } else { a.1.total_cmp(&b.1) };
            let overlap =
                if close(a.2, b.2) { std::cmp::Ordering::Equal } else { b.2.total_cmp(&a.2) };
            let back = (Some(b.0) == came_from).cmp(&(Some(a.0) == came_from));
            gap.then(overlap).then(back).then(a.3.total_cmp(&b.3))
        })
        .map(|(id, ..)| id)
}

#[cfg(test)]
mod launcher_tests {
    use super::computer_terminal_launcher;

    /// Only a paired computer's "New terminal" takes the keyboard when put
    /// in a pane: not its other panels, nor this Mac's launcher.
    #[test]
    fn only_a_computers_new_terminal_takes_the_keyboard() {
        let ctx = r##"#ctx={"project":"/Users/me/app","props":"{\"create\":\"ab12\"}"}"##;
        assert!(computer_terminal_launcher(&format!("remote:0123456789abcdef:terminal:new{ctx}")));
        assert!(computer_terminal_launcher("remote:0123456789abcdef:terminal:new"));
        assert!(!computer_terminal_launcher("remote:0123456789abcdef:terminal:term-1-2"));
        assert!(!computer_terminal_launcher("remote:0123456789abcdef:panel:hal.changes/changes"));
        assert!(!computer_terminal_launcher("terminal:new"));
    }
}
