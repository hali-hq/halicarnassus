//! ⌘P's ghost: a pane of frosted glass the arrow keys move about, which Enter turns
//! into a pane (or, for Pane: Move, puts the lifted pane back as).

use super::*;

/// Where ⌘P's ghost would go: beside a pane, or along one of the window's
/// edges (taking `share` of its width or height).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Spot {
    Beside { target: u32, axis: Axis, before: bool },
    Edge { axis: Axis, before: bool, share: f32 },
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
        self.ghost_shows = reference.to_owned();
        self.resize = None;
        if self.ghost.is_none() {
            let target = self.command_pane();
            self.ghost = Some(Spot::Beside { target, axis: Axis::Horizontal, before: false });
            self.menu = None;
            self.stepped = None;
        }
        Self::show_ghost(match reference {
            "" => "New pane",
            NEW_THREAD => "New thread in a new pane",
            _ => "Open in a new pane",
        });
    }

    /// Pane: Move: lift the pane commands act on (never the sidebar, which
    /// stays docked) into ⌘P's ghost, starting over its right half. The
    /// arrow keys move the ghost about; Enter moves the pane there, with what
    /// it shows and its history; Escape leaves everything as it was.
    pub fn move_pane(&mut self) {
        if self.lift() {
            Self::show_ghost("Move pane");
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

    /// Frost the ghost's glass, titled `title`, and give it the keyboard.
    pub(super) fn show_ghost(title: &str) {
        // Frosted: the app behind it blurs, with what the keys do on top.
        host::backdrop_blur(
            GHOST_GLASS,
            Some(&BackdropSpec {
                radius: GHOST_RADIUS,
                rim: Some(faded("accent", 0.7)),
                // Drawn by the host above the blur, so it stays sharp.
                title: Some(title.into()),
                hints: [("← ↑ → ↓", "move it"), ("Enter", "put it here"), ("Esc", "cancel")]
                    .map(|(keys, what)| (keys.to_owned(), what.to_owned()))
                    .to_vec(),
                ..Default::default()
            }),
        );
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

    /// Its workspace is being left: give up on a ghost being placed and on
    /// resize mode (keeping the sizes), and close menus and pickers.
    pub fn settle(&mut self) {
        self.drop_ghost();
        self.resize = None;
        self.menu = None;
        self.query = None;
        self.confirm_close = None;
    }

    /// ⌘P's ghost: a pane of frosted glass where the new pane would go. The
    /// host blurs the app behind it and draws the key legend on top (see
    /// `new_pane`); this draws the tint, which shows through the frost as a
    /// hue, and a field nobody sees that takes the keys.
    pub(super) fn ghost() -> El {
        // Inset a little, so it floats over the panes rather than replacing them.
        div().p(6.).child(
            div()
                .id(GHOST_GLASS)
                .relative()
                .size_full()
                .rounded(GHOST_RADIUS)
                .bg(faded("accent", 0.16))
                .child(
                    div().size(0.).overflow_hidden().opacity(0.).child(
                        text_input(GHOST_INPUT, "")
                            .max_lines(1)
                            .intercept(&["up", "down", "left", "right", "enter", "escape"]),
                    ),
                ),
        )
    }
}

/// What the ghost carries for ⌘K's New thread with ⌘Enter (the palette's
/// `thread:new` launcher): Enter starts a new thread in the pane it places.
pub(super) const NEW_THREAD: &str = "thread:new";

/// The field that takes the keys while ⌘P's ghost is about.
pub(super) const GHOST_INPUT: &str = "tile-ghost";

/// The ghost's glass: the host blurs what's behind it.
pub(super) const GHOST_GLASS: &str = "tile-ghost-glass";

pub(super) const GHOST_RADIUS: f32 = 14.;
