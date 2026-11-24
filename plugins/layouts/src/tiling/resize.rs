//! Resize mode: pick a divider, or a junction where dividers meet, and move
//! it with the arrow keys.
//!
//! ⌃⌘ + arrow selects the focused pane's edge on that side, and a click on a
//! divider or junction selects that one (`host::divider_clicks`); the
//! selection is lit. Then the arrows across a divider move it (⇧: further),
//! the arrows along it go to the next junction on it that way, and a
//! junction moves all four ways, taking every divider that meets there
//! along. Tab and ⇧Tab go round the focused pane's edges and corners. Enter
//! keeps the sizes, Escape puts back the ones from before, and the keyboard
//! going elsewhere keeps them.
//!
//! The geometry here is in shares of the layout (a unit square), worked out
//! from the tree: the host finds the junctions the mouse drags in pixels
//! (`src/plugins/dividers.rs`), the same way.

use super::*;

/// A divider: between children `boundary` and `boundary + 1` of split `split`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Edge {
    pub(super) split: u32,
    pub(super) boundary: usize,
}

/// What resize mode has selected.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Selected {
    /// One divider. `near` is where along it the arrows along it start
    /// from: a y for a divider running up and down, else an x.
    Edge { edge: Edge, near: f32 },
    /// Where dividers meet: all of them, sorted.
    Junction(Vec<Edge>),
}

impl Selected {
    fn junction(mut edges: Vec<Edge>) -> Self {
        edges.sort_unstable();
        edges.dedup();
        Selected::Junction(edges)
    }

    /// The same divider or junction, wherever along a divider it starts from.
    fn same(&self, other: &Selected) -> bool {
        match (self, other) {
            (Selected::Edge { edge: a, .. }, Selected::Edge { edge: b, .. }) => a == b,
            (Selected::Junction(a), Selected::Junction(b)) => a == b,
            _ => false,
        }
    }

    fn edges(&self) -> &[Edge] {
        match self {
            Selected::Edge { edge, .. } => std::slice::from_ref(edge),
            Selected::Junction(edges) => edges,
        }
    }
}

/// Resize mode, while it lasts.
#[derive(Debug)]
pub(super) struct Resize {
    pub(super) selected: Selected,
    /// The tree's shape (every split's sizes) when it started, for Escape.
    before: Vec<Node>,
}

/// A divider as a line in the layout's unit square.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Line {
    pub(super) edge: Edge,
    /// It runs up and down (between tiles side by side): `at` is its x and
    /// `from..to` its y extent. Otherwise `at` is its y, `from..to` its x
    /// extent.
    pub(super) upright: bool,
    pub(super) at: f32,
    pub(super) from: f32,
    pub(super) to: f32,
    /// Its split's length across it (the split's width, for an upright
    /// one), as a share of the layout's.
    span: f32,
}

/// A point where dividers running both ways meet, and every divider there.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Junction {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) edges: Vec<Edge>,
}

/// Shares closer than this are the same place.
const EPS: f32 = 1e-4;

/// How far a resize key moves a divider, as a share of the layout.
pub(super) const RESIZE_STEP: f32 = 0.04;

/// ⇧ + arrow moves this many steps.
pub(super) const BIG_STEPS: f32 = 3.;

/// The smallest share of the layout the keys leave each pane beside a
/// divider (a tile with panes in a row along the split gets this per pane).
pub(super) const MIN_SHARE: f32 = 0.06;

/// The field nobody sees that takes the keys in resize mode.
pub(super) const RESIZE_INPUT: &str = "tile-resize";

/// The start of the action the host sends when a divider is clicked
/// (`host::divider_clicks`).
pub const DIVIDER_CLICK: &str = "tile-divider";

/// The keys resize mode takes from its field.
const RESIZE_KEYS: [&str; 12] = [
    "up",
    "down",
    "left",
    "right",
    "shift-up",
    "shift-down",
    "shift-left",
    "shift-right",
    "tab",
    "shift-tab",
    "enter",
    "escape",
];

impl Tile {
    /// Every divider in the tree, as lines in the unit square.
    pub(super) fn lines(&self) -> Vec<Line> {
        let mut out = Vec::new();
        self.lines_in([0., 0., 1., 1.], &mut out);
        out
    }

    /// Placed as [`Tile::rects_in`] places panes, so a nested split's
    /// dividers end exactly on the ones around it.
    fn lines_in(&self, r: [f32; 4], out: &mut Vec<Line>) {
        let Tile::Split {
            id,
            axis,
            sizes,
            children,
        } = self
        else {
            return;
        };
        let upright = *axis == Axis::Horizontal;
        let (start, span) = if upright {
            (r[0], r[2] - r[0])
        } else {
            (r[1], r[3] - r[1])
        };
        let (from, to) = if upright { (r[1], r[3]) } else { (r[0], r[2]) };
        let mut at = 0.;
        for (ix, (child, share)) in children.iter().zip(sizes).enumerate() {
            let (a, b) = (start + at * span, start + (at + share) * span);
            if ix + 1 < children.len() {
                let edge = Edge {
                    split: *id,
                    boundary: ix,
                };
                out.push(Line {
                    edge,
                    upright,
                    at: b,
                    from,
                    to,
                    span,
                });
            }
            child.lines_in(
                if upright {
                    [a, r[1], b, r[3]]
                } else {
                    [r[0], a, r[2], b]
                },
                out,
            );
            at += share;
        }
    }

    /// Split `id`'s direction, sizes and children.
    fn split(&self, split: u32) -> Option<(Axis, &[f32], &[Tile])> {
        match self {
            Tile::Pane(_) => None,
            Tile::Split {
                id,
                axis,
                sizes,
                children,
            } if *id == split => Some((*axis, sizes, children)),
            Tile::Split { children, .. } => children.iter().find_map(|c| c.split(split)),
        }
    }
}

/// Where dividers running both ways meet: one ends on (or at the end of)
/// another.
pub(super) fn junctions(lines: &[Line]) -> Vec<Junction> {
    let near = |a: f32, b: f32| (a - b).abs() <= EPS;
    let along = |v: f32, l: &Line| v >= l.from - EPS && v <= l.to + EPS;
    let ends_on = |end: &Line, line: &Line| {
        (near(end.from, line.at) || near(end.to, line.at)) && along(end.at, line)
    };
    let mut out: Vec<Junction> = Vec::new();
    for upright in lines.iter().filter(|l| l.upright) {
        for across in lines.iter().filter(|l| !l.upright) {
            if !ends_on(across, upright) && !ends_on(upright, across) {
                continue;
            }
            let (x, y) = (upright.at, across.at);
            let ix = match out.iter().position(|j| near(j.x, x) && near(j.y, y)) {
                Some(ix) => ix,
                None => {
                    out.push(Junction {
                        x,
                        y,
                        edges: Vec::new(),
                    });
                    out.len() - 1
                }
            };
            for edge in [upright.edge, across.edge] {
                if !out[ix].edges.contains(&edge) {
                    out[ix].edges.push(edge);
                }
            }
        }
    }
    for j in &mut out {
        j.edges.sort_unstable();
    }
    out
}

impl Tiling {
    /// Whether resize mode is on.
    #[cfg(test)]
    pub fn resizing(&self) -> bool {
        self.resize.is_some()
    }

    /// ⌃⌘ + arrow: select the focused pane's edge on the arrow's side (the
    /// divider drawn next to it, in the innermost split with a neighbour
    /// there) and start resize mode, or move the selection there if it's
    /// on. Nothing moves yet; the caller gives the mode the keyboard
    /// ([`focus_resize_field`]). Returns whether the pane has an edge there
    /// (not the window's).
    pub fn select_edge(&mut self, dir: Dir) -> bool {
        self.drop_ghost();
        let Some(selected) = self.side_of(self.focused(), dir) else {
            return false;
        };
        self.select(selected);
        true
    }

    /// Select `selected`, starting resize mode if it's off.
    fn select(&mut self, selected: Selected) {
        match &mut self.resize {
            Some(resize) => resize.selected = selected,
            None => {
                self.resize = Some(Resize {
                    selected,
                    before: self.shape(),
                })
            }
        }
        self.menu = None;
    }

    /// The host's `divider-clicks` action, `tile-divider:<split>:<ix>`, with
    /// `;` and another `<split>:<ix>` for each divider meeting there: select
    /// that divider (from its middle) or junction, like
    /// [`Tiling::select_edge`]. Returns whether it named one of ours.
    pub(super) fn select_clicked(&mut self, dividers: &str) -> bool {
        let edges: Option<Vec<Edge>> = dividers
            .split(';')
            .map(|d| {
                let (split, ix) = d.rsplit_once(':')?;
                let split = split.strip_prefix("tile-")?.parse().ok()?;
                Some(Edge {
                    split,
                    boundary: ix.parse().ok()?,
                })
            })
            .collect();
        let lines = self.root.lines();
        let Some(edges) =
            edges.filter(|e| !e.is_empty() && e.iter().all(|e| lines.iter().any(|l| l.edge == *e)))
        else {
            return false;
        };
        self.drop_ghost();
        let selected = match edges.as_slice() {
            [edge] => {
                let line = lines.iter().find(|l| l.edge == *edge).copied();
                Selected::Edge {
                    edge: *edge,
                    near: line.map_or(0.5, |l| (l.from + l.to) / 2.),
                }
            }
            _ => Selected::junction(edges),
        };
        self.select(selected);
        true
    }

    /// Leave resize mode. `keep`: with the sizes as they are now; else as
    /// they were when it started (if the panes are still arranged the same).
    /// Returns whether a size changed.
    pub(super) fn end_resize(&mut self, keep: bool) -> bool {
        let Some(resize) = self.resize.take() else {
            return false;
        };
        if keep {
            return false;
        }
        let now = self.shape();
        self.restore_sizes(&resize.before);
        self.shape() != now
    }

    /// The focused pane's edge on `dir`'s side, from the middle of that
    /// side: see [`Tiling::select_edge`].
    fn side_of(&self, pane: u32, dir: Dir) -> Option<Selected> {
        let (axis, backward) = dir.axis();
        let mut splits = Vec::new();
        self.root.splits_along(pane, axis, &mut splits);
        let along = splits
            .iter()
            .rev()
            .find(|a| if backward { a.ix > 0 } else { a.ix + 1 < a.len })?;
        let edge = Edge {
            split: along.split,
            boundary: if backward { along.ix - 1 } else { along.ix },
        };
        let r = self.root.rects().into_iter().find(|(id, _)| *id == pane)?.1;
        let near = match axis {
            Axis::Horizontal => (r[1] + r[3]) / 2.,
            Axis::Vertical => (r[0] + r[2]) / 2.,
        };
        Some(Selected::Edge { edge, near })
    }

    /// What Tab goes round: the focused pane's edges and the junctions at
    /// its corners, clockwise from its top edge.
    fn around(&self, pane: u32) -> Vec<Selected> {
        let Some((_, r)) = self.root.rects().into_iter().find(|(id, _)| *id == pane) else {
            return Vec::new();
        };
        let junctions = junctions(&self.root.lines());
        let corner = |x: f32, y: f32| {
            junctions
                .iter()
                .find(|j| (j.x - x).abs() <= EPS && (j.y - y).abs() <= EPS)
                .map(|j| Selected::Junction(j.edges.clone()))
        };
        [
            self.side_of(pane, Dir::Up),
            corner(r[2], r[1]),
            self.side_of(pane, Dir::Right),
            corner(r[2], r[3]),
            self.side_of(pane, Dir::Down),
            corner(r[0], r[3]),
            self.side_of(pane, Dir::Left),
            corner(r[0], r[1]),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// Tab (⇧Tab: `forward` false): the next of the focused pane's edges
    /// and corners, clockwise (anticlockwise). From a selection that isn't
    /// one of them, the first (last) of them.
    fn cycle_selection(&mut self, forward: bool) {
        let list = self.around(self.focused());
        let Some(resize) = self.resize.as_mut() else {
            return;
        };
        let n = list.len();
        if n == 0 {
            return;
        }
        let next = match list.iter().position(|s| s.same(&resize.selected)) {
            Some(i) if forward => (i + 1) % n,
            Some(i) => (i + n - 1) % n,
            None if forward => 0,
            None => n - 1,
        };
        resize.selected = list[next].clone();
    }

    /// An arrow in resize mode: move the selection `step` of the layout
    /// that way, or, for an arrow along the selected divider, select the
    /// nearest junction on it that way from where it starts (`near`). Returns whether a size changed.
    pub(super) fn resize_arrow(&mut self, dir: Dir, step: f32) -> bool {
        let Some(resize) = &self.resize else {
            return false;
        };
        let lines = self.root.lines();
        let (axis, backward) = dir.axis();
        // ← → move dividers running up and down; ↑ ↓ the others.
        let upright = axis == Axis::Horizontal;
        let by = if backward { -step } else { step };
        match resize.selected.clone() {
            Selected::Edge { edge, near } => {
                let Some(line) = lines.iter().find(|l| l.edge == edge) else {
                    return false;
                };
                if line.upright == upright {
                    return self.shift(&lines, &[edge], by);
                }
                let along = |j: &Junction| if line.upright { j.y } else { j.x };
                let next = junctions(&lines)
                    .into_iter()
                    .filter(|j| j.edges.contains(&edge))
                    // One right where it starts counts either way: the middle
                    // of a pane's side is often where another divider meets.
                    .filter(|j| {
                        if backward {
                            along(j) <= near + EPS
                        } else {
                            along(j) >= near - EPS
                        }
                    })
                    .min_by(|a, b| (along(a) - near).abs().total_cmp(&(along(b) - near).abs()));
                if let (Some(j), Some(resize)) = (next, self.resize.as_mut()) {
                    resize.selected = Selected::Junction(j.edges);
                }
                false
            }
            Selected::Junction(edges) => {
                let moving: Vec<Edge> = edges
                    .into_iter()
                    .filter(|e| lines.iter().any(|l| l.edge == *e && l.upright == upright))
                    .collect();
                self.shift(&lines, &moving, by)
            }
        }
    }

    /// Move each of `edges` by `by` of the layout (towards the end of its
    /// split if positive), all by the same amount: as far as the one with
    /// least room allows, so dividers that meet keep meeting. Returns
    /// whether anything moved.
    fn shift(&mut self, lines: &[Line], edges: &[Edge], by: f32) -> bool {
        let found: Vec<Line> = edges
            .iter()
            .filter_map(|e| lines.iter().find(|l| l.edge == *e).copied())
            .collect();
        if found.is_empty() {
            return false;
        }
        let room = found
            .iter()
            .map(|l| self.room(l, by > 0.))
            .fold(f32::INFINITY, f32::min);
        let by = by.signum() * by.abs().min(room);
        if by.abs() < 1e-6 {
            return false;
        }
        for line in &found {
            if let Some(sizes) = self.root.sizes_mut(line.edge.split) {
                let (b, d) = (line.edge.boundary, by / line.span);
                sizes[b] += d;
                sizes[b + 1] -= d;
            }
        }
        true
    }

    /// How far `line` can move (towards the end of its split if
    /// `forward`), as a share of the layout, leaving the tile it moves into
    /// [`MIN_SHARE`] per pane in a row along the split. Never below 0.
    fn room(&self, line: &Line, forward: bool) -> f32 {
        let Some((axis, sizes, children)) = self.root.split(line.edge.split) else {
            return 0.;
        };
        let ix = if forward {
            line.edge.boundary + 1
        } else {
            line.edge.boundary
        };
        let (Some(share), Some(child)) = (sizes.get(ix), children.get(ix)) else {
            return 0.;
        };
        #[allow(clippy::cast_precision_loss, reason = "a handful of panes")]
        let min = MIN_SHARE * child.across(axis) as f32;
        (share * line.span - min).max(0.)
    }

    /// A key resize mode's field took: see the module's docs. Enter and
    /// Escape end the mode; the caller gives the pane back the keyboard.
    /// Returns whether a size changed.
    pub(super) fn resize_key(&mut self, key: &str) -> bool {
        if self.resize.is_none() {
            return false;
        }
        // Gone with a change to the panes (a split closed): nothing to move.
        let lines = self.root.lines();
        if self.resize.as_ref().is_some_and(|r| {
            !r.selected
                .edges()
                .iter()
                .all(|e| lines.iter().any(|l| l.edge == *e))
        }) {
            return self.end_resize(true);
        }
        let (shift, key) = key
            .strip_prefix("shift-")
            .map_or((false, key), |k| (true, k));
        if let Some(dir) = Dir::from_key(key) {
            return self.resize_arrow(
                dir,
                if shift {
                    BIG_STEPS * RESIZE_STEP
                } else {
                    RESIZE_STEP
                },
            );
        }
        match key {
            "tab" => {
                self.cycle_selection(!shift);
                false
            }
            "enter" | "escape" => self.end_resize(key == "enter"),
            _ => false,
        }
    }

    /// What's drawn over the panes in resize mode: the selection lit, a
    /// legend of the keys, and the field that takes them. `width`: the
    /// layout's, to centre the legend (0 if unknown).
    pub(super) fn resize_overlay(&self, width: f32, islands: bool) -> Option<El> {
        let resize = self.resize.as_ref()?;
        let lines = self.root.lines();
        let lit: Vec<&Line> = lines
            .iter()
            .filter(|l| resize.selected.edges().contains(&l.edge))
            .collect();
        // Islands: the panes are inset by half a gap.
        let inset = if islands { ISLAND_GAP / 2. } else { 0. };
        let mut layer = div().absolute().inset(inset);
        for line in &lit {
            let bar = div().absolute().rounded_full().bg("accent");
            layer = layer.child(if line.upright {
                placed(
                    [line.at, line.from, line.at, line.to],
                    bar.top(0.).left(-1.5).w(3.).h_full(),
                )
            } else {
                placed(
                    [line.from, line.at, line.to, line.at],
                    bar.left(0.).top(-1.5).h(3.).w_full(),
                )
            });
        }
        let upright = lit.iter().find(|l| l.upright);
        let across = lit.iter().find(|l| !l.upright);
        if let (Selected::Junction(_), Some(u), Some(a)) = (&resize.selected, upright, across) {
            let dot = div()
                .absolute()
                .left(-6.)
                .top(-6.)
                .size(12.)
                .rounded_full()
                .bg("accent")
                .border(2.)
                .border_color("app-bg");
            layer = layer.child(placed([u.at, a.at, u.at, a.at], dot));
        }
        let hints: &[(&str, &str)] = match (&resize.selected, upright.is_some()) {
            (Selected::Junction(_), _) => &[
                ("← ↑ → ↓", "move"),
                ("⇧", "further"),
                ("Tab", "next"),
                ("Enter", "done"),
                ("Esc", "undo"),
            ],
            (_, true) => &[
                ("← →", "move"),
                ("↑ ↓", "to a corner"),
                ("⇧", "further"),
                ("Tab", "next"),
                ("Enter", "done"),
                ("Esc", "undo"),
            ],
            (_, false) => &[
                ("↑ ↓", "move"),
                ("← →", "to a corner"),
                ("⇧", "further"),
                ("Tab", "next"),
                ("Enter", "done"),
                ("Esc", "undo"),
            ],
        };
        let field = div().size(0.).overflow_hidden().opacity(0.).child(
            text_input(RESIZE_INPUT, "")
                .max_lines(1)
                .intercept(&RESIZE_KEYS),
        );
        Some(
            layer
                .child(legend(hints, (width - 2. * inset).max(0.)))
                .child(field),
        )
    }
}

/// Give resize mode's field the keyboard. The host focuses it once it's
/// drawn; the timers are in case something takes the keyboard back on the
/// way (closing ⌘K hands it back to where it was).
pub fn focus_resize_field() {
    host::focus_input(RESIZE_INPUT);
    host::set_timer(30, "tile-focus-resize");
    host::set_timer(250, "tile-focus-resize:again");
}

/// `el` in a box covering `r` ([x0, y0, x1, y1], shares of the parent):
/// plugins can't place by fractions, but they can size by them.
fn placed(r: [f32; 4], el: El) -> El {
    div()
        .absolute()
        .inset(0.)
        .flex_col()
        .child(div().w_full().h_frac(r[1]).flex_none())
        .child(
            div()
                .w_full()
                .h_frac(r[3] - r[1])
                .flex_none()
                .flex_row()
                .child(div().h_full().w_frac(r[0]).flex_none())
                .child(
                    div()
                        .h_full()
                        .w_frac(r[2] - r[0])
                        .flex_none()
                        .relative()
                        .child(el),
                ),
        )
}

/// The keys and what they do, in a pill at the bottom centre.
fn legend(hints: &[(&str, &str)], width: f32) -> El {
    // Plugins can't size to content and centre at once: estimate.
    let chars: usize = hints
        .iter()
        .map(|(k, w)| k.chars().count() + w.chars().count() + 3)
        .sum();
    #[allow(clippy::cast_precision_loss, reason = "a short label")]
    let w = (chars as f32 * 6.6 + 40.).min(width);
    let row = hints.iter().fold(
        div().w_full().flex_row().justify_center().gap(12.),
        |row, (keys, what)| {
            row.child(
                div()
                    .flex_row()
                    .gap(5.)
                    .child(text(*keys).medium().text_color("text"))
                    .child(text(*what).text_color("text-muted")),
            )
        },
    );
    div()
        .absolute()
        .bottom(16.)
        .left(((width - w) / 2.).max(0.))
        .w(w)
        .child(
            div()
                .w_full()
                .px(14.)
                .py(7.)
                .rounded_full()
                .bg("surface-raised")
                .border_1()
                .border_color("border-strong")
                .shadow()
                .text_sm()
                .nowrap()
                .child(row),
        )
}
