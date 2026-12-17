//! ⌘P's ghost: an architectural preview the arrow keys move about, which Enter
//! turns into a pane (or, for Pane: Move, puts the lifted pane back as; for
//! Pane: Move to another workspace…, puts the pane carried in from there).

use super::*;

/// Where ⌘P's ghost would go: beside a pane, or along one of the window's
/// edges (taking `share` of its width or height).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Spot {
    Beside { target: u32, axis: Axis, before: bool },
    Edge { axis: Axis, before: bool, share: f32 },
}

/// A pane carried in from another workspace: a copy, for the one there
/// stays until this lands.
pub(super) struct Incoming {
    pub(super) pane: Pane,
    /// The id of the workspace it comes from.
    pub(super) from: u32,
}

/// A carried pane put down in this tree: see [`Tiling::place_incoming`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Landed {
    /// Its id here.
    pub pane: u32,
    /// The workspace it came from, and its id there.
    pub from: u32,
    pub from_pane: u32,
}

/// The tree as Enter would leave it, with the ghost where it is: see
/// [`Tiling::chosen`].
pub(super) struct Chosen {
    pub(super) tree: Tile,
    pub(super) next_id: u32,
    /// The new pane, or the one being moved.
    pub(super) pane: u32,
    /// Whether it differs from `root` (a move beside itself doesn't).
    pub(super) changed: bool,
}

impl Spot {
    /// Put `pane` there in `root`. Returns whether it went in.
    pub(super) fn apply(self, root: &mut Tile, pane: Pane, next_id: &mut u32) -> bool {
        match self {
            Spot::Beside { target, axis, before } => {
                root.insert(target, pane, axis, before, next_id)
            }
            Spot::Edge { axis, before, share } => {
                dock(root, pane, axis, before, share, next_id);
                true
            }
        }
    }
}

impl Tiling {
    /// ⌘P: a ghost right of the pane used last, for the arrow keys to move
    /// about. Nothing changes until Enter puts a pane there (and opens its
    /// picker); Escape forgets it.
    pub fn new_pane(&mut self) {
        self.new_pane_showing("");
    }

    /// ⌘P's ghost, for `reference` (⌘Enter in ⌘K): Enter puts a pane
    /// showing it where the ghost is. "" is ⌘P's empty pane; [`NEW_THREAD`]
    /// a pane that starts a new thread.
    pub fn new_pane_showing(&mut self, reference: &str) {
        if self.moving.take().is_some() {
            self.ghost = None;
        }
        reference.clone_into(&mut self.ghost_shows);
        self.resize = None;
        if self.ghost.is_none() {
            let target = self.command_pane();
            self.ghost = Some(Spot::Beside { target, axis: Axis::Horizontal, before: false });
            self.menu = None;
            self.stepped = None;
        }
        Self::show_ghost();
    }

    /// Pane: Move: lift the pane commands act on (never the sidebar, which
    /// stays docked) into ⌘P's ghost, starting over its right half. The
    /// arrow keys move the ghost about; Enter moves the pane there, with what
    /// it shows and its history; Escape leaves everything as it was.
    pub fn move_pane(&mut self) {
        if self.lift() {
            Self::show_ghost();
        }
    }

    /// Pane: Move's state: the pane commands act on, in the ghost. Returns
    /// whether there was one to move (not the sidebar, not the only pane).
    pub(super) fn lift(&mut self) -> bool {
        let pane = self.command_pane();
        if self.pane_count() <= 1 || self.root.pane(pane).is_none_or(|p| p.show == SIDEBAR) {
            return false;
        }
        self.ghost = Some(Spot::Beside { target: pane, axis: Axis::Horizontal, before: false });
        self.ghost_shows.clear();
        self.resize = None;
        self.moving = Some(pane);
        self.stepped = None;
        self.menu = None;
        self.focus(pane);
        true
    }

    pub(super) fn ghost_title(&self) -> &'static str {
        if self.incoming.is_some() {
            "Move pane here"
        } else if self.moving.is_some() {
            "Move pane"
        } else if self.ghost_shows == NEW_THREAD {
            "New thread in a new pane"
        } else if self.ghost_shows.is_empty() {
            "New pane"
        } else {
            "Open in a new pane"
        }
    }

    /// Give the ghost's hidden field the keyboard.
    pub fn show_ghost() {
        host::set_input_text(GHOST_INPUT, "");
        // Now, not only on the timers: closing ⌘K (its ⌘Enter) hands the
        // keyboard back to where it was a frame or two later, unless
        // something on screen has it. Back in a pane, it would give the
        // ghost up. The host focuses the field once it's drawn.
        host::focus_input(GHOST_INPUT);
        host::set_timer(30, "tile-focus-ghost");
        host::set_timer(250, "tile-focus-ghost:again");
    }

    /// What Enter would do with the ghost where it is, worked out afresh
    /// from the untouched `root` each time, so going round in circles can't
    /// drift: the tree with the new pane in the ghost's spot (or the moving
    /// pane moved there). It's what's drawn while choosing, and what Enter
    /// commits. `None` without a ghost, or when its spot is gone.
    pub(super) fn chosen(&self) -> Option<Chosen> {
        self.chosen_at(self.ghost?)
    }

    /// [`Tiling::chosen`], with the ghost at `spot`.
    pub(super) fn chosen_at(&self, spot: Spot) -> Option<Chosen> {
        let mut tree = self.root.clone();
        let mut next_id = self.next_id;
        if let Some(pane) = self.moving {
            // Beside itself is where it is already: nothing moves.
            let moved = !matches!(spot, Spot::Beside { target, .. } if target == pane || self.root.pane(target).is_none())
                && tree.take(pane).is_some_and(|p| spot.apply(&mut tree, p, &mut next_id));
            if !moved {
                (tree, next_id) = (self.root.clone(), self.next_id);
            }
            return Some(Chosen { tree, next_id, pane, changed: moved });
        }
        if let Some(incoming) = &self.incoming {
            // A new id from this tree's range; its tabs and history come along.
            let pane = Pane { id: next_id, ..incoming.pane.clone() };
            next_id += 1;
            let id = pane.id;
            return spot.apply(&mut tree, pane, &mut next_id).then_some(Chosen {
                tree,
                next_id,
                pane: id,
                changed: true,
            });
        }
        let pane = next_id;
        next_id += 1;
        // A new thread's pane is empty until the thread arrives.
        let shows = if self.ghost_shows == NEW_THREAD { "" } else { &self.ghost_shows };
        spot.apply(&mut tree, Pane::new(pane, shows), &mut next_id).then_some(Chosen {
            tree,
            next_id,
            pane,
            changed: true,
        })
    }

    /// Give up on the ghost and everything that goes with it (the pane it
    /// moves, its last step, what it shows). Returns whether there was one.
    pub(super) fn drop_ghost(&mut self) -> bool {
        self.moving = None;
        self.incoming = None;
        self.stepped = None;
        self.ghost_shows.clear();
        self.ghost.take().is_some()
    }

    /// Whether `spot` is the moving pane's own place, where Enter changes
    /// nothing: beside itself.
    pub(super) fn is_home(&self, spot: Spot) -> bool {
        matches!(spot, Spot::Beside { target, .. } if self.moving == Some(target))
    }

    /// Whether moving the pane to `spot` would leave the panes arranged as
    /// they are (the same splits, the same way, in the same order, only
    /// sized differently), like the half of a neighbour right next to it.
    /// The arrows skip those: the pane's own place stands for them.
    pub(super) fn leaves_it_as_it_was(&self, spot: Spot) -> bool {
        self.moving.is_some()
            && !self.is_home(spot)
            && self.chosen_at(spot).is_some_and(|c| c.tree.arrangement() == self.root.arrangement())
    }

    /// Where `spot` would put a pane, as [x0, y0, x1, y1] in a unit square,
    /// given where the panes are (`rects`): half of the pane it's beside, or
    /// a strip along the window's edge.
    pub(super) fn spot_rect(rects: &[(u32, [f32; 4])], spot: Spot) -> Option<[f32; 4]> {
        Some(match spot {
            Spot::Beside { target, axis, before } => {
                let r = rects.iter().find(|(id, _)| *id == target)?.1;
                match (axis, before) {
                    (Axis::Horizontal, true) => [r[0], r[1], (r[0] + r[2]) / 2., r[3]],
                    (Axis::Horizontal, false) => [(r[0] + r[2]) / 2., r[1], r[2], r[3]],
                    (Axis::Vertical, true) => [r[0], r[1], r[2], (r[1] + r[3]) / 2.],
                    (Axis::Vertical, false) => [r[0], (r[1] + r[3]) / 2., r[2], r[3]],
                }
            }
            Spot::Edge { axis, before, share } => match (axis, before) {
                (Axis::Horizontal, true) => [0., 0., share, 1.],
                (Axis::Horizontal, false) => [1. - share, 0., 1., 1.],
                (Axis::Vertical, true) => [0., 0., 1., share],
                (Axis::Vertical, false) => [0., 1. - share, 1., 1.],
            },
        })
    }

    /// Move the ghost one step in `dir`. It can go to either half of any
    /// pane (where splitting it would put the new one) or out along the
    /// window's edges; it goes to the nearest of those in `dir`, preferring
    /// ones in line with it. ← → go to left and right halves, ↑ ↓ to top and
    /// bottom ones: so from right of a pane, ↓ goes to its bottom half, and
    /// ↓ again out to span the bottom. At an edge with nothing further, it
    /// spans that edge. The real panes never change on the way. Returns whether
    /// it moved.
    pub(super) fn move_ghost(&mut self, dir: Dir) -> bool {
        let Some(spot) = self.ghost else { return false };
        // Straight back the way it came: geometry alone can't promise
        // that (out from an edge, say), and it's how to get back to where
        // a moving pane started.
        let next = match self.stepped {
            Some((went, from, to)) if went == dir.opposite() && to == spot => Some(from),
            _ => self.next_spot(spot, dir),
        };
        let Some(next) = next else { return false };
        self.ghost = Some(next);
        self.stepped = Some((dir, spot, next));
        true
    }

    /// Where the ghost goes from `spot` by geometry: see
    /// [`Tiling::move_ghost`].
    pub(super) fn next_spot(&self, spot: Spot, dir: Dir) -> Option<Spot> {
        const EPS: f32 = 1e-3;
        let rects = self.root.rects();
        let (axis, before) = dir.axis();
        // Either half of a moving pane is its own place; going from there,
        // start from the half facing the way it goes.
        let home = self.is_home(spot);
        let from = match spot {
            Spot::Beside { target, .. } if home => Spot::Beside { target, axis, before },
            _ => spot,
        };
        let r = Self::spot_rect(&rects, from)?;
        // Along an edge already: nowhere further to go that way.
        if let Spot::Edge { axis: a, before: b, .. } = spot
            && (a, b) == (axis, before)
        {
            return None;
        }
        let centre = |r: [f32; 4]| ((r[0] + r[2]) / 2., (r[1] + r[3]) / 2.);
        let (mut cx, mut cy) = centre(r);
        // Coming back in from an edge, start from the edge itself, so the
        // halves next to it count as ahead.
        if let Spot::Edge { axis: a, before: b, .. } = spot
            && a == axis
            && b != before
        {
            match dir {
                Dir::Left => cx = 1.,
                Dir::Right => cx = 0.,
                Dir::Up => cy = 1.,
                Dir::Down => cy = 0.,
            }
        }
        let mut best: Option<(f32, Spot)> = None;
        for &(id, _) in &rects {
            for side in [true, false] {
                let candidate = Spot::Beside { target: id, axis, before: side };
                // A moving pane's halves are both where it is: no step
                // from one to the other. Nor to a spot that would put it
                // back as it was by another way: its own place stands for those.
                if (home && self.is_home(candidate)) || self.leaves_it_as_it_was(candidate) {
                    continue;
                }
                let Some(c) = Self::spot_rect(&rects, candidate) else { continue };
                let (x, y) = centre(c);
                let (ahead, aside) = match dir {
                    Dir::Left => (cx - x, (y - cy).abs()),
                    Dir::Right => (x - cx, (y - cy).abs()),
                    Dir::Up => (cy - y, (x - cx).abs()),
                    Dir::Down => (y - cy, (x - cx).abs()),
                };
                let score = ahead + 2. * aside;
                // Ties go to the first (topmost or leftmost) pane.
                if candidate != spot && ahead > EPS && best.is_none_or(|(b, _)| score < b - EPS) {
                    best = Some((score, candidate));
                }
            }
        }
        let next = match best {
            Some((_, next)) => next,
            None => {
                // Nothing further: out to span the window's edge, if it
                // touches it and doesn't span it already.
                let touches = match dir {
                    Dir::Left => r[0] < EPS,
                    Dir::Right => r[2] > 1. - EPS,
                    Dir::Up => r[1] < EPS,
                    Dir::Down => r[3] > 1. - EPS,
                };
                let extent = match axis {
                    Axis::Horizontal => r[2] - r[0],
                    Axis::Vertical => r[3] - r[1],
                };
                let edge = Spot::Edge { axis, before, share: extent.clamp(0.2, 0.5) };
                let same = Self::spot_rect(&rects, edge)
                    .is_some_and(|e| e.iter().zip(r).all(|(a, b)| (a - b).abs() < EPS));
                if !touches || same || edge == spot || self.leaves_it_as_it_was(edge) {
                    return None;
                }
                edge
            }
        };
        Some(next)
    }

    /// Enter: a new pane where the ghost is, showing what the ghost was for
    /// (empty for ⌘P). Returns the pane, if there was a ghost.
    /// For a move, the pane keeps its id, what it shows and its history: its
    /// old place closes as if it had been closed; beside itself, nothing
    /// moves (and this returns `None`). Exactly what was drawn while
    /// choosing ([`Tiling::chosen`]).
    pub(super) fn place_ghost(&mut self) -> Option<u32> {
        let chosen = self.chosen();
        let moving = self.moving;
        self.drop_ghost();
        let Chosen { tree, next_id, pane, changed } = chosen?;
        if !changed {
            return None;
        }
        let before = self.shape();
        (self.root, self.next_id) = (tree, next_id);
        if moving.is_none() {
            // A new pane: closing it straight away puts the sizes back.
            self.added = Some(Added { pane, before, after: self.shape() });
        }
        self.focus(pane);
        Some(pane)
    }

    /// The ghost's keys: arrows move it, Enter puts it there, Escape forgets
    /// it. Returns whether the tree changed.
    pub(super) fn ghost_key(&mut self, key: &str) -> bool {
        if let Some(dir) = Dir::from_key(key) {
            self.move_ghost(dir);
            return false;
        }
        match key {
            "enter" => {
                let shows = self.ghost_shows.clone();
                if self.moving.is_some() {
                    // Moved or not, the keyboard goes back to the pane.
                    let pane = self.moving;
                    let moved = self.place_ghost().is_some();
                    match pane {
                        Some(pane) if self.root.pane(pane).is_some_and(|p| p.show.is_empty()) => {
                            focus_soon(pane)
                        }
                        Some(pane) => focus_view_soon(pane),
                        None => {}
                    }
                    return moved;
                }
                match self.place_ghost() {
                    Some(id) if shows.is_empty() => self.start_picking(id),
                    Some(id) if shows == NEW_THREAD => {
                        self.new_thread_in(id);
                    }
                    Some(id) => {
                        // Shown like any `open`: a thread becomes the active one.
                        select_thread_of(&shows);
                        focus_view_soon(id);
                    }
                    None => return false,
                }
                true
            }
            "escape" => {
                // The keyboard goes back to the pane it came from: the one
                // being moved, else the one ⌘P was pressed in. Left on the
                // ghost's field, gone once the ghost is, the next Escape
                // would reach the app's own binding and interrupt Claude.
                let pane = self.moving.unwrap_or_else(|| self.command_pane());
                self.drop_ghost();
                self.give_keyboard(pane);
                false
            }
            _ => false,
        }
    }

    // ---- Pane: Move to another workspace… --------------------------------------

    /// A copy of pane `pane`, to carry to another workspace, which becomes
    /// the pane commands act on here (so Escape comes back to it). `None` for
    /// the sidebar, which stays docked, or a pane that isn't here.
    pub fn lift_out(&mut self, pane: u32) -> Option<Pane> {
        let p = self.root.pane(pane).filter(|p| p.show != SIDEBAR)?.clone();
        self.settle();
        self.focus(pane);
        Some(p)
    }

    /// Whether pane `pane` is the only one here besides the sidebar: moving
    /// it away leaves nothing.
    pub fn is_last_pane(&self, pane: u32) -> bool {
        self.minimised.is_empty() && self.panes().iter().all(|p| p.id == pane || p.show == SIDEBAR)
    }

    /// The one pane here besides the sidebar, if it shows nothing yet (a new
    /// workspace's): a pane carried here takes its place rather than going
    /// beside it, as there's nowhere else to choose.
    pub fn lone_empty_pane(&self) -> Option<u32> {
        let mut others = self.panes().into_iter().filter(|p| p.show != SIDEBAR);
        let only = others.next()?;
        (others.next().is_none() && only.show.is_empty() && only.tab_count() == 1)
            .then_some(only.id)
    }

    /// Pane `pane` (carried from another workspace) instead of pane
    /// `target`, under `target`'s id. Returns whether `target` was there.
    pub fn take_in(&mut self, target: u32, pane: Pane) -> bool {
        let Some(p) = self.root.pane_mut(target) else { return false };
        *p = Pane { id: target, ..pane };
        self.focus(target);
        true
    }

    /// Pane `pane` (carried from workspace `from`) in the ghost, right of
    /// the pane commands act on, for the arrow keys to place (focus mode is
    /// left first, so you see where). Call [`Tiling::show_ghost`] to show
    /// it.
    pub fn carry_in(&mut self, pane: Pane, from: u32) {
        self.leave_focus_mode();
        self.settle();
        let target = self.command_pane();
        self.ghost = Some(Spot::Beside { target, axis: Axis::Horizontal, before: false });
        self.ghost_shows.clear();
        self.stepped = None;
        self.incoming = Some(Incoming { pane, from });
    }

    /// The workspace the ghost carries a pane in from, while it does.
    pub fn carried_from(&self) -> Option<u32> {
        self.incoming.as_ref().map(|i| i.from)
    }

    /// Enter, for a carried pane: put it where the ghost is, with a new id
    /// from this tree's range. Its old place is the caller's to close.
    pub fn place_incoming(&mut self) -> Option<Landed> {
        let incoming = self.incoming.as_ref()?;
        let (from, from_pane) = (incoming.from, incoming.pane.id);
        let pane = self.place_ghost()?;
        Some(Landed { pane, from, from_pane })
    }

    /// Pane `pane` went to another workspace: it goes from here, as if
    /// closed (nothing for ⌘Z to reopen: it's still open, there).
    pub fn remove_moved(&mut self, pane: u32) {
        if self.panes().iter().all(|p| p.id == pane || p.show == SIDEBAR)
            && let Some(last) = self.minimised.last().map(|m| m.pane.id)
        {
            self.restore_minimised_pane(last, None);
        }
        self.close(pane);
    }

    /// Pane `pane` just arrived from another workspace: what it shows
    /// becomes the active thread, and it gets the keyboard.
    pub fn arrived(&mut self, pane: u32) {
        let Some(show) = self.root.pane(pane).map(|p| p.show.clone()) else { return };
        self.focus(pane);
        self.after_tab_change(pane, &show);
    }

    /// Its workspace is being left: give up on a ghost being placed, on
    /// resize mode (keeping the sizes) and on a drag (a pane dropped on
    /// another workspace's tab: the drag's end goes to the workspace on
    /// screen then), and close menus and pickers.
    pub fn settle(&mut self) {
        self.drop_ghost();
        self.drag = None;
        self.resize = None;
        self.menu = None;
        self.tab_menu = None;
        self.tab_list = None;
        self.query = None;
        self.confirm_close = None;
    }

    fn ghost_input() -> El {
        div().size(0.).overflow_hidden().opacity(0.).child(
            text_input(GHOST_INPUT, "")
                .max_lines(1)
                .intercept(&["up", "down", "left", "right", "enter", "escape"]),
        )
    }

    /// Bottom-center floating HUD pill shared by New pane, Move pane, and Resize mode.
    pub(super) fn hud_pill(glyph: &str, title: &str, hints: &[(&str, &str)]) -> El {
        const PILL_ID: &str = "tile-hud-pill";
        const PILL_RADIUS: f32 = 14.;
        let wash = div().absolute().inset(0.).rounded(PILL_RADIUS).bg_gradient(
            180.,
            faded("accent", 0.09),
            faded("accent", 0.),
        );
        let mut pill = div()
            .id(PILL_ID)
            .relative()
            .flex_row()
            .items_center()
            .gap(18.)
            .px(22.)
            .py(12.)
            .rounded(PILL_RADIUS)
            .bg("surface-raised")
            .border_1()
            .border_color("border")
            .shadow()
            .child(wash)
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .child(icon(glyph).size(18.).text_color("accent"))
                    .child(
                        text(title.to_owned())
                            .text_size(15.)
                            .semibold()
                            .text_color("text")
                            .nowrap(),
                    ),
            )
            .child(div().w(1.).h(20.).bg("border-strong"));
        for (keys, what) in hints {
            let cap = div()
                .flex_none()
                .px(9.)
                .py(4.)
                .rounded(6.)
                .bg("surface-hover")
                .border_1()
                .border_color("border-strong")
                .text_size(14.)
                .medium()
                .text_color("text")
                .nowrap()
                .child((*keys).to_owned());
            pill =
                pill.child(div().flex_row().items_center().gap(8.).child(cap).child(
                    text((*what).to_owned()).text_size(14.).text_color("text-muted").nowrap(),
                ));
        }
        div().absolute().bottom(24.).left(0.).right(0.).flex_row().justify_center().child(
            div().relative().child(pill).child(div().halo(Halo {
                target: PILL_ID.to_owned(),
                color: faded("accent", 0.65),
                reach: 0.,
                radius: PILL_RADIUS,
                clip: None,
            })),
        )
    }

    /// Steady bottom-center HUD pill for New pane and Move pane.
    pub(super) fn ghost_hud_pill(title: &str, moving: bool) -> El {
        let glyph = if moving { "layout" } else { "plus" };
        Self::hud_pill(glyph, title, &[("← ↑ → ↓", "move"), ("↵", "place"), ("Esc", "cancel")])
    }

    /// ⌘P's ghost: a recessed illuminated cavity where the new pane would go,
    /// matching the island geometry, plus a hidden field that takes the keys.
    pub(super) fn ghost_new(title: &str) -> El {
        let wash = div().absolute().inset(0.).rounded(ISLAND_RADIUS).bg_gradient(
            180.,
            faded("accent", 0.11),
            faded("accent", 0.01),
        );
        let badge = div()
            .size(34.)
            .rounded(10.)
            .bg(faded("accent", 0.12))
            .border_1()
            .border_color(faded("accent", 0.24))
            .flex_row()
            .items_center()
            .justify_center()
            .child(icon("plus").size(16.).text_color("accent"));
        div().size_full().p(ISLAND_GAP / 2.).child(
            div()
                .id(GHOST_GLASS)
                .relative()
                .size_full()
                .rounded(ISLAND_RADIUS)
                .bg(faded("app-bg", 0.45))
                .border_1()
                .border_color("border")
                .flex_col()
                .items_center()
                .justify_center()
                .gap(8.)
                .child(wash)
                .child(badge)
                .child(text(title.to_owned()).text_sm().semibold().text_color("text"))
                .child(text("Use arrow keys to position").text_xs().text_color("text-faint"))
                .child(Self::ghost_input()),
        )
    }

    /// Subtle top-down highlight over a lifted moving pane, plus the hidden key field.
    pub(super) fn ghost_move_overlay() -> El {
        div()
            .absolute()
            .inset(0.)
            .rounded(ISLAND_RADIUS)
            .bg_gradient(180., faded("accent", 0.14), faded("accent", 0.))
            .child(Self::ghost_input())
    }
}

/// What the ghost carries for ⌘K's New thread with ⌘Enter (the palette's
/// `thread:new` launcher): Enter starts a new thread in the pane it places.
pub(super) const NEW_THREAD: &str = "thread:new";

/// The field that takes the keys while ⌘P's ghost is about.
pub const GHOST_INPUT: &str = "tile-ghost";

/// The ghost's slot id: targeted by the directional focus rim.
pub(super) const GHOST_GLASS: &str = "tile-ghost-glass";
