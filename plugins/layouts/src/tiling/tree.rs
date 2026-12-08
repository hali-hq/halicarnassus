//! The tree itself: finding, inserting, taking and measuring tiles.

use super::*;

impl Tile {
    pub(super) fn pane(&self, id: u32) -> Option<&Pane> {
        match self {
            Tile::Pane(p) => (p.id == id).then_some(p),
            Tile::Split { children, .. } => children.iter().find_map(|c| c.pane(id)),
        }
    }

    /// Hand `visit` every pane's references in reading order (see
    /// [`Tiling::visit_references`]). Returns `false` if it was stopped.
    pub(super) fn visit_references(&self, visit: &mut impl FnMut(&str) -> bool) -> bool {
        match self {
            Tile::Pane(p) => p.visit_references(visit),
            Tile::Split { children, .. } => children.iter().all(|c| c.visit_references(visit)),
        }
    }

    pub(super) fn pane_mut(&mut self, id: u32) -> Option<&mut Pane> {
        match self {
            Tile::Pane(p) => (p.id == id).then_some(p),
            Tile::Split { children, .. } => children.iter_mut().find_map(|c| c.pane_mut(id)),
        }
    }

    pub(super) fn pane_ids(&self, out: &mut Vec<u32>) {
        match self {
            Tile::Pane(p) => out.push(p.id),
            Tile::Split { children, .. } => children.iter().for_each(|c| c.pane_ids(out)),
        }
    }

    /// Every id in the tree, panes and splits.
    pub(super) fn all_ids(&self, out: &mut Vec<u32>) {
        match self {
            Tile::Pane(p) => out.push(p.id),
            Tile::Split { id, children, .. } => {
                out.push(*id);
                children.iter().for_each(|c| c.all_ids(out));
            }
        }
    }

    pub(super) fn renumber(&mut self, new: &impl Fn(u32) -> u32) {
        match self {
            Tile::Pane(p) => p.id = new(p.id),
            Tile::Split { id, children, .. } => {
                *id = new(*id);
                children.iter_mut().for_each(|c| c.renumber(new));
            }
        }
    }

    pub(super) fn max_id(&self) -> u32 {
        match self {
            Tile::Pane(p) => p.id,
            Tile::Split { id, children, .. } => {
                children.iter().map(Tile::max_id).fold(*id, u32::max)
            }
        }
    }

    pub(super) fn shape(&self, out: &mut Vec<Node>) {
        match self {
            Tile::Pane(p) => out.push(Node::Pane(p.id)),
            Tile::Split { id, sizes, children, .. } => {
                out.push(Node::Split(*id, sizes.clone()));
                children.iter().for_each(|c| c.shape(out));
            }
        }
    }

    /// How the panes are arranged, sizes and split ids aside: see
    /// [`Arrangement`].
    pub(super) fn arrangement(&self) -> Arrangement {
        match self {
            Tile::Pane(p) => Arrangement::Pane(p.id),
            Tile::Split { axis, children, .. } => {
                Arrangement::Split(*axis, children.iter().map(Tile::arrangement).collect())
            }
        }
    }

    /// The share of this tile's width and height that `pane` takes.
    pub(super) fn extent(&self, pane: u32) -> Option<(f32, f32)> {
        match self {
            Tile::Pane(p) => (p.id == pane).then_some((1., 1.)),
            Tile::Split { axis, sizes, children, .. } => {
                children.iter().zip(sizes).find_map(|(child, share)| {
                    let (w, h) = child.extent(pane)?;
                    Some(match axis {
                        Axis::Horizontal => (w * share, h),
                        Axis::Vertical => (w, h * share),
                    })
                })
            }
        }
    }

    pub(super) fn set_sizes(&mut self, split: u32, new: &[f32]) -> bool {
        match self {
            Tile::Pane(_) => false,
            Tile::Split { id, sizes, children, .. } => {
                if *id == split {
                    if new.len() == children.len() {
                        *sizes = normalized(new);
                    }
                    return true;
                }
                children.iter_mut().any(|c| c.set_sizes(split, new))
            }
        }
    }

    /// The splits along `axis` that hold `pane`, outermost first: each
    /// split's id, the index of the child holding the pane, and how many
    /// children it has.
    pub(super) fn splits_along(&self, pane: u32, axis: Axis, out: &mut Vec<Along>) -> bool {
        match self {
            Tile::Pane(p) => p.id == pane,
            Tile::Split { id, axis: a, children, .. } => {
                let along = *a == axis;
                children.iter().enumerate().any(|(ix, child)| {
                    let at = out.len();
                    if along {
                        out.push(Along { split: *id, ix, len: children.len() });
                    }
                    let found = child.splits_along(pane, axis, out);
                    if !found {
                        out.truncate(at);
                    }
                    found
                })
            }
        }
    }

    pub(super) fn sizes_mut(&mut self, split: u32) -> Option<&mut Vec<f32>> {
        match self {
            Tile::Pane(_) => None,
            Tile::Split { id, sizes, .. } if *id == split => Some(sizes),
            Tile::Split { children, .. } => children.iter_mut().find_map(|c| c.sizes_mut(split)),
        }
    }

    /// Remove a pane (never the last one), letting its neighbours take the room.
    pub(super) fn take(&mut self, pane: u32) -> Option<Pane> {
        let Tile::Split { sizes, children, .. } = self else {
            return None;
        };
        let taken = match children.iter().position(|c| matches!(c, Tile::Pane(p) if p.id == pane)) {
            Some(ix) => {
                sizes.remove(ix);
                *sizes = normalized(sizes);
                match children.remove(ix) {
                    Tile::Pane(p) => Some(p),
                    Tile::Split { .. } => unreachable!(),
                }
            }
            None => children.iter_mut().find_map(|c| c.take(pane)),
        };
        if taken.is_some() {
            self.simplify();
        }
        taken
    }

    /// Collapse single-child splits and merge splits along the same axis.
    pub(super) fn simplify(&mut self) {
        let Tile::Split { axis, sizes, children, .. } = self else {
            return;
        };
        children.iter_mut().for_each(Tile::simplify);
        let mut flat_sizes = Vec::new();
        let mut flat = Vec::new();
        for (child, share) in std::mem::take(children).into_iter().zip(sizes.iter()) {
            match child {
                Tile::Split { axis: a, sizes: inner, children: grand, .. } if a == *axis => {
                    flat_sizes.extend(inner.iter().map(|s| s * share));
                    flat.extend(grand);
                }
                other => {
                    flat_sizes.push(*share);
                    flat.push(other);
                }
            }
        }
        *sizes = normalized(&flat_sizes);
        *children = flat;
        if children.len() == 1
            && let Some(only) = children.pop()
        {
            *self = only;
        }
    }

    /// Where each pane sits, as (id, [x0, y0, x1, y1]) in a unit square.
    pub(super) fn rects(&self) -> Vec<(u32, [f32; 4])> {
        let mut out = Vec::new();
        self.rects_in([0., 0., 1., 1.], &mut out);
        out
    }

    pub(super) fn rects_in(&self, r: [f32; 4], out: &mut Vec<(u32, [f32; 4])>) {
        match self {
            Tile::Pane(p) => out.push((p.id, r)),
            Tile::Split { axis, sizes, children, .. } => {
                let mut at = 0.;
                for (child, share) in children.iter().zip(sizes) {
                    let part = match axis {
                        Axis::Horizontal => {
                            let w = r[2] - r[0];
                            [r[0] + at * w, r[1], r[0] + (at + share) * w, r[3]]
                        }
                        Axis::Vertical => {
                            let h = r[3] - r[1];
                            [r[0], r[1] + at * h, r[2], r[1] + (at + share) * h]
                        }
                    };
                    child.rects_in(part, out);
                    at += share;
                }
            }
        }
    }

    /// Put `pane` beside `target`, along `axis`, before or after it.
    pub(super) fn insert(
        &mut self,
        target: u32,
        pane: Pane,
        axis: Axis,
        before: bool,
        next_id: &mut u32,
    ) -> bool {
        match self {
            Tile::Pane(p) if p.id == target => {
                let old = std::mem::replace(self, Tile::Pane(Pane::new(0, "")));
                *self = beside(old, pane, axis, before, next_id);
                true
            }
            Tile::Pane(_) => false,
            Tile::Split { axis: a, sizes, children, .. } => {
                let Some(ix) =
                    children.iter().position(|c| matches!(c, Tile::Pane(p) if p.id == target))
                else {
                    return children
                        .iter_mut()
                        .any(|c| c.insert(target, pane.clone(), axis, before, next_id));
                };
                if *a == axis {
                    // Same direction: become a sibling, halving the target.
                    let half = sizes[ix] / 2.;
                    sizes[ix] = half;
                    let at = if before { ix } else { ix + 1 };
                    sizes.insert(at, half);
                    children.insert(at, Tile::Pane(pane));
                } else {
                    let old = children.remove(ix);
                    children.insert(ix, beside(old, pane, axis, before, next_id));
                }
                true
            }
        }
    }
}

impl Tile {
    /// How many panes the tile has in a row along `axis`, where it has most:
    /// side by side for `Horizontal`, stacked for `Vertical`.
    pub(super) fn across(&self, along: Axis) -> usize {
        match self {
            Tile::Pane(_) => 1,
            Tile::Split { axis, children, .. } if *axis == along => {
                children.iter().map(|c| c.across(along)).sum()
            }
            Tile::Split { children, .. } => {
                children.iter().map(|c| c.across(along)).max().unwrap_or(1)
            }
        }
    }

    /// See [`Tiling::equalize`]: each child of a split gets room in
    /// proportion to how many panes it has in a row along the split, but
    /// the sidebar keeps its share. Returns whether a size changed.
    pub(super) fn equalize(&mut self) -> bool {
        let Tile::Split { axis, sizes, children, .. } = self else {
            return false;
        };
        let fixed = |c: &Tile| matches!(c, Tile::Pane(p) if p.show == SIDEBAR);
        let kept: f32 =
            children.iter().zip(sizes.iter()).filter(|(c, _)| fixed(c)).map(|(_, s)| s).sum();
        let weight: usize = children.iter().filter(|c| !fixed(c)).map(|c| c.across(*axis)).sum();
        let mut changed = false;
        if weight > 0 {
            let room = (1. - kept).max(0.);
            for (child, share) in children.iter().zip(sizes.iter_mut()) {
                if !fixed(child) {
                    let new = room * child.across(*axis) as f32 / weight as f32;
                    changed |= (new - *share).abs() > 1e-4;
                    *share = new;
                }
            }
        }
        children.iter_mut().fold(changed, |changed, c| c.equalize() | changed)
    }

    /// See [`Tiling::flip_split`]: turn the split that holds `pane` the
    /// other way. In a split with the sidebar, the panes other than the
    /// sidebar are grouped in a split of the other direction instead, so the
    /// sidebar stays put. Returns whether anything turned.
    pub(super) fn flip_around(&mut self, pane: u32, next_id: &mut u32) -> bool {
        let Tile::Split { axis, sizes, children, .. } = self else {
            return false;
        };
        if !children.iter().any(|c| matches!(c, Tile::Pane(p) if p.id == pane)) {
            return children.iter_mut().any(|c| c.flip_around(pane, next_id));
        }
        let other = match axis {
            Axis::Horizontal => Axis::Vertical,
            Axis::Vertical => Axis::Horizontal,
        };
        let Some(sidebar) =
            children.iter().position(|c| matches!(c, Tile::Pane(p) if p.show == SIDEBAR))
        else {
            *axis = other;
            return true;
        };
        if children.len() < 3 {
            // The sidebar and the pane: nothing to turn.
            return false;
        }
        let bar = children.remove(sidebar);
        let bar_share = sizes.remove(sidebar);
        let id = *next_id;
        *next_id += 1;
        let group = Tile::Split {
            id,
            axis: other,
            sizes: normalized(sizes),
            children: std::mem::take(children),
        };
        let (s, c) = if sidebar == 0 {
            (vec![bar_share, 1. - bar_share], vec![bar, group])
        } else {
            (vec![1. - bar_share, bar_share], vec![group, bar])
        };
        *sizes = s;
        *children = c;
        true
    }
}

pub(super) fn beside(old: Tile, pane: Pane, axis: Axis, before: bool, next_id: &mut u32) -> Tile {
    let id = *next_id;
    *next_id += 1;
    let new = Tile::Pane(pane);
    Tile::Split {
        id,
        axis,
        sizes: vec![0.5, 0.5],
        children: if before { vec![new, old] } else { vec![old, new] },
    }
}

/// A split along an axis that holds a pane (see [`Tile::splits_along`]).
pub(super) struct Along {
    pub(super) split: u32,
    /// The child holding the pane.
    pub(super) ix: usize,
    pub(super) len: usize,
}

/// Add a pane along one of the window's edges: the left or right one
/// (`Horizontal`), or the top or bottom one (`Vertical`), taking `share`
/// of the window's width or height.
pub(super) fn dock(
    root: &mut Tile,
    pane: Pane,
    along: Axis,
    left: bool,
    share: f32,
    next_id: &mut u32,
) {
    match root {
        Tile::Split { axis, sizes, children, .. } if *axis == along => {
            for s in sizes.iter_mut() {
                *s *= 1. - share;
            }
            if left {
                sizes.insert(0, share);
                children.insert(0, Tile::Pane(pane));
            } else {
                sizes.push(share);
                children.push(Tile::Pane(pane));
            }
        }
        root => {
            let old = std::mem::replace(root, Tile::Pane(Pane::new(0, "")));
            let id = *next_id;
            *next_id += 1;
            let (sizes, children) = if left {
                (vec![share, 1. - share], vec![Tile::Pane(pane), old])
            } else {
                (vec![1. - share, share], vec![old, Tile::Pane(pane)])
            };
            *root = Tile::Split { id, axis: along, sizes, children };
        }
    }
}

pub(super) fn normalized(sizes: &[f32]) -> Vec<f32> {
    let clean: Vec<f32> =
        sizes.iter().map(|s| if s.is_finite() && *s > 0. { *s } else { 0.01 }).collect();
    let total: f32 = clean.iter().sum();
    if total <= 0. {
        return clean;
    }
    clean.iter().map(|s| s / total).collect()
}
