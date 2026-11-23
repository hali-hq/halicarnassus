//! Layout presets: starting arrangements of the panes (Layout: … in ⌘K).

use super::*;

/// A starting arrangement of the panes (Layout: … in ⌘K and the pane menu):
/// see [`Tiling::arrange`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    One,
    SideBySide,
    TerminalBelow,
    FilesBeside,
}

impl Preset {
    /// Each preset with its command name and its title in the pane menu
    /// (⌘K's is "Layout: " and the title).
    pub const ALL: [(Preset, &'static str, &'static str); 4] = [
        (Preset::One, "preset-one", "One conversation"),
        (Preset::SideBySide, "preset-side-by-side", "Two conversations side by side"),
        (Preset::TerminalBelow, "preset-terminal-below", "Conversation with a terminal below"),
        (Preset::FilesBeside, "preset-files-beside", "Conversation with Files beside"),
    ];

    pub fn from_command(name: &str) -> Option<Preset> {
        Self::ALL.iter().find(|(_, n, _)| *n == name).map(|(p, ..)| *p)
    }
}

impl Tiling {
    pub fn reset(&mut self) {
        let project = self.project.take();
        *self = Tiling::with_base(self.base);
        self.project = project;
    }

    /// Layout: <preset>: arrange the panes as `preset` says, with the
    /// threads and the active thread from the host (see [`Tiling::arrange`]),
    /// and give the conversation the keyboard.
    pub fn apply_preset(&mut self, preset: Preset) {
        let mut threads = host::threads();
        threads.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
        let threads: Vec<String> = threads.into_iter().map(|t| t.id).collect();
        self.arrange(preset, host::active_thread().as_deref(), &threads);
        if self.awaiting_terminal.is_some() {
            host::run_command("hal.terminal/new-terminal");
        }
        focus_view_soon(self.focused);
    }

    /// Replace the panes with `preset`'s arrangement. The sidebar stays as
    /// it is (shown at its width, or hidden). The conversation is the one
    /// the pane commands act on shows, else one another pane shows, else
    /// `active`, else the newest of `threads` (newest first); a second
    /// conversation is the next of those, else an empty pane with its
    /// picker. Panes that already show what the preset wants are kept, with
    /// their history; the rest close (what they showed goes on running).
    pub(super) fn arrange(&mut self, preset: Preset, active: Option<&str>, threads: &[String]) {
        self.drop_ghost();
        self.menu = None;
        self.query = None;
        self.confirm_close = None;
        self.awaiting_thread = None;
        self.awaiting_terminal = None;
        self.added = None;
        self.flash = None;

        let old = std::mem::replace(&mut self.root, Tile::Pane(Pane::new(0, "")));
        let mut order = Vec::new();
        old.pane_ids(&mut order);
        // Panes in the order they were last used, then reading order.
        let ids: Vec<u32> = self.recent.iter().copied().filter(|id| order.contains(id)).chain(order.iter().copied()).collect();
        let first = self.command_pane_in(&old);
        let shown_threads = std::iter::once(first).chain(ids.iter().copied()).filter_map(|id| {
            old.pane(id)?.show.strip_prefix("thread:").filter(|t| !t.is_empty()).map(str::to_owned)
        });
        let mut conversations: Vec<String> = Vec::new();
        for t in shown_threads.chain(active.map(str::to_owned)).chain(threads.iter().cloned()) {
            if !conversations.contains(&t) {
                conversations.push(t);
            }
        }

        let mut taken: Vec<u32> = Vec::new();
        let mut pane_for = |reference: &str, next_id: &mut u32| -> Pane {
            let existing = ids.iter().find(|id| !taken.contains(id) && old.pane(**id).is_some_and(|p| p.show == reference));
            match existing.and_then(|id| old.pane(*id)) {
                Some(p) => {
                    taken.push(p.id);
                    p.clone()
                }
                None => {
                    let pane = Pane::new(*next_id, reference);
                    *next_id += 1;
                    pane
                }
            }
        };
        let thread_ref = |ix: usize| conversations.get(ix).map(|t| Ref::thread(t).as_string());
        let main = pane_for(&thread_ref(0).unwrap_or_else(|| "thread:".into()), &mut self.next_id);
        let main_id = main.id;
        let pair = |axis: Axis, sizes: Vec<f32>, a: Pane, b: Pane, next_id: &mut u32| {
            let id = *next_id;
            *next_id += 1;
            Tile::Split { id, axis, sizes, children: vec![Tile::Pane(a), Tile::Pane(b)] }
        };
        let content = match preset {
            Preset::One => Tile::Pane(main),
            Preset::SideBySide => {
                let second = match thread_ref(1) {
                    Some(r) => pane_for(&r, &mut self.next_id),
                    None => pane_for("", &mut self.next_id),
                };
                pair(Axis::Horizontal, vec![0.5, 0.5], main, second, &mut self.next_id)
            }
            Preset::TerminalBelow => {
                // A terminal (or the tabbed panel) some pane shows already,
                // else a new one, which arrives in this pane (see
                // `awaiting_terminal`); the tabbed panel holds the place till then.
                let shown = ids
                    .iter()
                    .filter_map(|id| old.pane(*id))
                    .find(|p| p.show.starts_with("terminal:") || p.show == TERMINAL);
                let terminal = pane_for(shown.map_or(TERMINAL, |p| p.show.as_str()), &mut self.next_id);
                if shown.is_none() {
                    self.awaiting_terminal = Some(terminal.id);
                }
                pair(Axis::Vertical, vec![0.7, 0.3], main, terminal, &mut self.next_id)
            }
            Preset::FilesBeside => {
                let files = pane_for(FILES, &mut self.next_id);
                pair(Axis::Horizontal, vec![0.72, 0.28], main, files, &mut self.next_id)
            }
        };
        let sidebar = ids.iter().find_map(|id| old.pane(*id).filter(|p| p.show == SIDEBAR));
        self.root = match sidebar {
            Some(sidebar) => {
                let share = old.extent(sidebar.id).map_or(SIDEBAR_SHARE, |(w, _)| w);
                let id = self.next_id;
                self.next_id += 1;
                let mut root = Tile::Split {
                    id,
                    axis: Axis::Horizontal,
                    sizes: vec![share, 1. - share],
                    children: vec![Tile::Pane(sidebar.clone()), content],
                };
                root.simplify();
                root
            }
            None => content,
        };
        self.recent.clear();
        self.focus(main_id);
    }
}
