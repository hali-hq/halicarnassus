//! Placing a flowchart, layered (Sugiyama), in px at actual size.
//!
//! The work is done per *level*: the whole chart, and each subgraph that no
//! edge crosses (a *block*), laid out on its own in its own `direction` and
//! then placed in its parent's level as one box. Subgraphs that edges do
//! cross (*clusters*) are laid out with their level, kept together.
//!
//! In a level, in a frame where ranks run along `main` and `cross` runs
//! across them (the chart's direction picks how that maps to x and y):
//!
//! 1. Ranks: the longest path to each item, with the edges that close a
//!    cycle turned round, then items pulled towards what they point to when
//!    that shortens more edges than it stretches. Ranks are doubled, so
//!    every edge crosses at least one rank in between.
//! 2. A dummy item wherever an edge crosses a rank, so long edges get a
//!    lane between the nodes rather than running through them. A label is
//!    a dummy with its size, so it gets a place of its own.
//! 3. Order in each rank by barycentre sweeps, each cluster kept together,
//!    and the order with the fewest crossings kept; then clusters ordered
//!    the same way in every rank.
//! 4. Cross positions: sweeps that pull each item towards its neighbours
//!    (long edges pulled hardest, so they run straight), each rank solved
//!    exactly with its gaps; then once more for all ranks at once with each
//!    cluster's sides shared between ranks, so clusters are boxes that
//!    nothing else enters ([`solve`](super::solve)).
//! 5. Edges leave and enter at ports spread along a side, ordered by where
//!    they go; run straight through ranks and bend in the gaps between, out
//!    of the bands where clusters' sides and titles are. When edges come
//!    into a cluster across its title's side, the title gets room of its
//!    own beside them.

use std::collections::HashMap;

use hal_sdk::{TextMeasure, Weight};

use super::solve::{Con, solve};
use super::{Dir, End, Graph, Line, MAX_GROUPS, Shape};
use crate::diagram::{Measure, look, wrap};

/// Around a group's members, and above them for its title.
pub(super) const PAD: f32 = 16.;
pub(super) const TITLE: f32 = 24.;
/// Where a group's title starts, from its left side.
pub(super) const TITLE_X: f32 = 12.;
/// Between neighbours in a rank: nodes, lanes of edges, a node and a lane.
const NODE_GAP: f32 = 32.;
const LANE_GAP: f32 = 10.;
const MIXED_GAP: f32 = 18.;
/// Half the gap between ranks (they're doubled), along the ranks.
const HALF_GAP: f32 = 28.;
const HALF_GAP_ACROSS: f32 = 26.;
/// Around a label in a node, and its least height.
const NODE_PAD: (f32, f32) = (20., 12.);
const MIN_H: f32 = 42.;
/// Vertical gap between a node's title line and its `<br>` subtitle lines.
pub(super) const SUBTITLE_GAP: f32 = 3.;
/// Labels wider than these wrap.
const MAX_LABEL_W: f32 = 220.;
const MAX_EDGE_LABEL_W: f32 = 160.;
/// Around a label on an edge (its background).
const LABEL_PAD: (f32, f32) = (9., 4.);
/// How far a node's loop to itself reaches out.
const LOOP: f32 = 24.;
/// Ports on one side are at most this far apart.
const PORT_STEP: f32 = 16.;
/// Lanes for long edges, in all; more is too much work for the main thread.
const MAX_DUMMIES: usize = 4000;

/// A box, x/y its top left.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn cx(&self) -> f32 {
        self.x + self.w / 2.
    }
    pub fn cy(&self) -> f32 {
        self.y + self.h / 2.
    }
    fn right(&self) -> f32 {
        self.x + self.w
    }
    fn bottom(&self) -> f32 {
        self.y + self.h
    }
    fn moved(self, dx: f32, dy: f32) -> Rect {
        Rect { x: self.x + dx, y: self.y + dy, ..self }
    }
    fn around(a: (f32, f32), b: (f32, f32)) -> Rect {
        let (x, y) = (a.0.min(b.0), a.1.min(b.1));
        Rect { x, y, w: (a.0 - b.0).abs(), h: (a.1 - b.1).abs() }
    }
    fn centred((x, y): (f32, f32), (w, h): (f32, f32)) -> Rect {
        Rect { x: x - w / 2., y: y - h / 2., w, h }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Seg {
    Line((f32, f32)),
    Cubic((f32, f32), (f32, f32), (f32, f32)),
}

impl Seg {
    pub fn end(&self) -> (f32, f32) {
        match *self {
            Seg::Line(p) | Seg::Cubic(_, _, p) => p,
        }
    }

    fn map(self, f: impl Fn((f32, f32)) -> (f32, f32)) -> Seg {
        match self {
            Seg::Line(p) => Seg::Line(f(p)),
            Seg::Cubic(a, b, p) => Seg::Cubic(f(a), f(b), f(p)),
        }
    }
}

/// An edge's line, from its `from` end to its `to` end, and where its label
/// sits.
#[derive(Clone, Debug)]
pub(super) struct Route {
    pub start: (f32, f32),
    pub segs: Vec<Seg>,
    pub label: Option<Rect>,
}

impl Route {
    fn moved(self, dx: f32, dy: f32) -> Route {
        let at = |(x, y): (f32, f32)| (x + dx, y + dy);
        Route {
            start: at(self.start),
            segs: self.segs.into_iter().map(|s| s.map(at)).collect(),
            label: self.label.map(|l| l.moved(dx, dy)),
        }
    }

    /// The same line, the other way.
    fn reversed(self) -> Route {
        let mut ends = vec![self.start];
        ends.extend(self.segs.iter().map(Seg::end));
        let start = ends.last().copied().unwrap_or(self.start);
        let segs = self
            .segs
            .iter()
            .enumerate()
            .rev()
            .map(|(i, seg)| match *seg {
                Seg::Line(_) => Seg::Line(ends[i]),
                Seg::Cubic(a, b, _) => Seg::Cubic(b, a, ends[i]),
            })
            .collect();
        Route { start, segs, label: self.label }
    }

    /// Every point it's drawn through (control points too): what it covers.
    fn points(&self) -> impl Iterator<Item = (f32, f32)> + '_ {
        std::iter::once(self.start).chain(self.segs.iter().flat_map(|s| match *s {
            Seg::Line(p) => vec![p],
            Seg::Cubic(a, b, p) => vec![a, b, p],
        }))
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct GroupBox {
    pub rect: Rect,
    /// Where its title starts, and the middle of its line.
    pub title: (f32, f32),
}

/// A node's label as drawn: either a single block or a bold title over a muted
/// `<br>` subtitle.
#[derive(Clone, Debug)]
pub(super) struct NodeLabel {
    pub title: String,
    pub subtitle: Option<String>,
    pub title_h: f32,
    pub sub_h: f32,
}

/// A flowchart placed, everything in px with the margin included.
pub(super) struct Placed {
    pub width: f32,
    pub height: f32,
    pub nodes: Vec<Rect>,
    /// Labels as drawn: long ones wrapped, `<br>` split into title + subtitle.
    pub node_labels: Vec<NodeLabel>,
    pub groups: Vec<Option<GroupBox>>,
    pub edges: Vec<Option<Route>>,
    pub edge_labels: Vec<String>,
}

pub(super) fn layout(g: &Graph, m: &mut dyn Measure) -> Result<Placed, String> {
    let sizes = Sizes::measure(g, m);
    let tree = Tree::new(g);
    let mut budget = MAX_DUMMIES;
    let local = level(g, &sizes, &tree, None, g.dir, &mut budget)?;
    let (w, h) = (local.w, local.h);
    let local = local.moved(look::MARGIN, look::MARGIN);
    let mut placed = Placed {
        width: w + look::MARGIN * 2.,
        height: h + look::MARGIN * 2.,
        nodes: vec![Rect::default(); g.nodes.len()],
        node_labels: sizes.node_labels,
        groups: vec![None; g.groups.len()],
        edges: vec![None; g.edges.len()],
        edge_labels: sizes.edge_labels,
    };
    for (n, rect) in local.nodes {
        placed.nodes[n] = rect;
    }
    for (gi, b) in local.groups {
        placed.groups[gi] = Some(b);
    }
    for (e, route) in local.edges {
        placed.edges[e] = Some(route);
    }
    Ok(placed)
}

// ---- Sizes ----------------------------------------------------------------------------

/// Everything's size, measured once (and once more for what wraps).
struct Sizes {
    node: Vec<(f32, f32)>,
    node_labels: Vec<NodeLabel>,
    /// A label's box on its edge; (0, 0) when there's none to draw.
    edge_label: Vec<(f32, f32)>,
    edge_labels: Vec<String>,
    /// Group titles' widths.
    title: Vec<f32>,
}

/// Split an explicit `<br>` multi-line node label into `(title, subtitle)`.
fn split_node_label(label: &str) -> (&str, Option<&str>) {
    let Some((head, tail)) = label.split_once('\n') else {
        return (label, None);
    };
    let head = head.trim();
    let tail = tail.trim();
    if head.is_empty() || tail.is_empty() { (label, None) } else { (head, Some(tail)) }
}

impl Sizes {
    fn measure(g: &Graph, m: &mut dyn Measure) -> Sizes {
        let (nn, ne) = (g.nodes.len(), g.edges.len());
        let mut texts: Vec<TextMeasure> = Vec::with_capacity(nn * 2 + ne + g.groups.len());
        // Track (title_idx, Option<sub_idx>) for each node.
        let mut node_slots: Vec<(usize, Option<usize>)> = Vec::with_capacity(nn);
        for n in &g.nodes {
            let (title, sub) = split_node_label(&n.label);
            let ti = texts.len();
            texts.push(TextMeasure::new(title, look::TEXT_SIZE).weight(Weight::Semibold));
            let si = sub.map(|s| {
                let idx = texts.len();
                texts.push(TextMeasure::new(s, look::SMALL_SIZE));
                idx
            });
            node_slots.push((ti, si));
        }
        let edge_start = texts.len();
        texts.extend(g.edges.iter().map(|e| TextMeasure::new(e.label.clone(), look::SMALL_SIZE)));
        let group_start = texts.len();
        texts.extend(
            g.groups.iter().map(|gr| {
                TextMeasure::new(gr.title.clone(), look::SMALL_SIZE).weight(Weight::Medium)
            }),
        );

        let mut sizes = m.measure(&texts);
        sizes.resize(texts.len(), (0., 0.));
        // Wrap what's too wide, and measure that again.
        let mut again = Vec::new();
        for (i, text) in texts.iter_mut().enumerate().take(group_start) {
            let max = if i < edge_start { MAX_LABEL_W } else { MAX_EDGE_LABEL_W };
            if sizes[i].0 > max {
                let wrapped = wrap(&text.content, sizes[i].0, max);
                if wrapped != text.content {
                    text.content = wrapped;
                    again.push(i);
                }
            }
        }
        if !again.is_empty() {
            let wrapped: Vec<TextMeasure> = again.iter().map(|&i| texts[i].clone()).collect();
            for (k, size) in m.measure(&wrapped).into_iter().enumerate().take(again.len()) {
                sizes[again[k]] = size;
            }
        }
        let sane = |(w, h): (f32, f32)| {
            let ok = |v: f32| if v.is_finite() { v.clamp(0., 4000.) } else { 0. };
            (ok(w), ok(h))
        };
        let mut node_boxes = Vec::with_capacity(nn);
        let mut node_labels = Vec::with_capacity(nn);
        for (node, &(ti, si)) in g.nodes.iter().zip(&node_slots) {
            let (tw, th) = sane(sizes[ti]);
            let (sw, sh) = si.map_or((0., 0.), |i| sane(sizes[i]));
            let content =
                if si.is_some() { (tw.max(sw), th + SUBTITLE_GAP + sh) } else { (tw, th) };
            node_boxes.push(node_size(node.shape, content));
            node_labels.push(NodeLabel {
                title: texts[ti].content.clone(),
                subtitle: si.map(|i| texts[i].content.clone()),
                title_h: th,
                sub_h: sh,
            });
        }
        let edge_labels: Vec<String> =
            texts[edge_start..group_start].iter().map(|t| t.content.clone()).collect();
        Sizes {
            node: node_boxes,
            edge_label: g
                .edges
                .iter()
                .zip(&sizes[edge_start..group_start])
                .map(|(e, &size)| {
                    let (w, h) = sane(size);
                    if e.label.is_empty() || e.line == Line::Invisible {
                        (0., 0.)
                    } else {
                        (w + LABEL_PAD.0, h + LABEL_PAD.1)
                    }
                })
                .collect(),
            node_labels,
            edge_labels,
            title: sizes[group_start..].iter().map(|&s| sane(s).0).collect(),
        }
    }
}

/// A node's box for its label's size.
fn node_size(shape: Shape, (tw, th): (f32, f32)) -> (f32, f32) {
    let (w, h) = (tw + NODE_PAD.0 * 2., (th + NODE_PAD.1 * 2.).max(MIN_H));
    match shape {
        Shape::Circle => (w.max(h), w.max(h)),
        Shape::DoubleCircle => (w.max(h) + 8., w.max(h) + 8.),
        Shape::Rhombus => (tw * 1.25 + 44., (th * 1.25 + 30.).max(w * 0.45)),
        Shape::Hexagon
        | Shape::Parallelogram
        | Shape::ParallelogramAlt
        | Shape::Trapezoid
        | Shape::TrapezoidAlt
        | Shape::Flag => (w + 24., h),
        Shape::Cylinder => (w, h + 10.),
        Shape::Document => (w, h + 8.),
        Shape::Rect | Shape::Round | Shape::Stadium | Shape::Subroutine => (w, h),
    }
}

// ---- Which subgraphs are laid out on their own ----------------------------------------

struct Tree {
    /// No edge crosses it: laid out on its own, as a block.
    block: Vec<bool>,
    /// Each group's ancestors, innermost first.
    up: Vec<Vec<usize>>,
    /// The first node in each group, in source order: where it starts out.
    first: Vec<usize>,
}

impl Tree {
    fn new(g: &Graph) -> Tree {
        let ng = g.groups.len();
        let up = (0..ng)
            .map(|h| {
                let mut out = Vec::new();
                let mut at = g.groups[h].parent;
                while let Some(p) = at {
                    if p >= ng || p == h || out.contains(&p) || out.len() > MAX_GROUPS {
                        break;
                    }
                    out.push(p);
                    at = g.groups[p].parent;
                }
                out
            })
            .collect();
        let mut tree = Tree { block: vec![true; ng], up, first: vec![usize::MAX; ng] };
        for n in 0..g.nodes.len() {
            for h in tree.node_chain(g, n) {
                tree.first[h] = tree.first[h].min(n);
            }
        }
        for e in &g.edges {
            let (a, b) = (tree.end_chain(g, e.from), tree.end_chain(g, e.to));
            for &h in a.iter().filter(|h| !b.contains(h)).chain(b.iter().filter(|h| !a.contains(h)))
            {
                tree.block[h] = false;
            }
        }
        tree
    }

    /// The groups a node is in, innermost first.
    fn node_chain(&self, g: &Graph, n: usize) -> Vec<usize> {
        match g.nodes[n].group {
            Some(h) if h < self.up.len() => {
                std::iter::once(h).chain(self.up[h].iter().copied()).collect()
            }
            _ => Vec::new(),
        }
    }

    /// The groups an edge's end is inside of, innermost first. A subgraph's
    /// own id isn't inside it.
    fn end_chain(&self, g: &Graph, end: End) -> Vec<usize> {
        match end {
            End::Node(n) => self.node_chain(g, n),
            End::Group(h) => self.up.get(h).cloned().unwrap_or_default(),
        }
    }

    /// The block whose level lays a node out (None: the chart's).
    fn node_home(&self, g: &Graph, n: usize) -> Option<usize> {
        self.node_chain(g, n).into_iter().find(|&h| self.block[h])
    }

    /// The block whose level lays a group's box out.
    fn group_home(&self, h: usize) -> Option<usize> {
        self.up[h].iter().copied().find(|&p| self.block[p])
    }
}

// ---- A level --------------------------------------------------------------------------

/// What a level placed, in its own px, its top left at 0, 0.
#[derive(Default)]
struct Local {
    w: f32,
    h: f32,
    nodes: Vec<(usize, Rect)>,
    groups: Vec<(usize, GroupBox)>,
    edges: Vec<(usize, Route)>,
}

impl Local {
    fn moved(self, dx: f32, dy: f32) -> Local {
        Local {
            w: self.w,
            h: self.h,
            nodes: self.nodes.into_iter().map(|(i, r)| (i, r.moved(dx, dy))).collect(),
            groups: self
                .groups
                .into_iter()
                .map(|(i, b)| {
                    (
                        i,
                        GroupBox {
                            rect: b.rect.moved(dx, dy),
                            title: (b.title.0 + dx, b.title.1 + dy),
                        },
                    )
                })
                .collect(),
            edges: self.edges.into_iter().map(|(i, r)| (i, r.moved(dx, dy))).collect(),
        }
    }

    fn absorb(&mut self, other: Local) {
        self.nodes.extend(other.nodes);
        self.groups.extend(other.groups);
        self.edges.extend(other.edges);
    }

    /// Moved so everything starts at 0, 0, and sized to fit.
    fn fitted(self) -> Local {
        let mut lo = (f32::MAX, f32::MAX);
        let mut hi = (f32::MIN, f32::MIN);
        let mut add = |r: Rect| {
            lo = (lo.0.min(r.x), lo.1.min(r.y));
            hi = (hi.0.max(r.right()), hi.1.max(r.bottom()));
        };
        self.nodes.iter().for_each(|(_, r)| add(*r));
        self.groups.iter().for_each(|(_, b)| add(b.rect));
        for (_, route) in &self.edges {
            route.points().for_each(|p| add(Rect { x: p.0, y: p.1, w: 0., h: 0. }));
            route.label.into_iter().for_each(&mut add);
        }
        if lo.0 > hi.0 {
            return Local::default();
        }
        let mut out = self.moved(-lo.0, -lo.1);
        out.w = hi.0 - lo.0;
        out.h = hi.1 - lo.1;
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    Node(usize),
    Block(usize),
    /// Where an edge crosses a rank.
    Lane,
    /// Where an edge's label sits (the edge's index).
    Label(usize),
}

/// An edge of a level, between two of its items.
struct LevelEdge {
    edge: usize,
    from: usize,
    to: usize,
    /// When an end is a cluster's id: the cluster, whose side the edge stops at.
    cut_from: Option<usize>,
    cut_to: Option<usize>,
}

/// An edge's items, rank by rank, lowest rank first.
struct Path {
    edge: usize,
    items: Vec<usize>,
    /// Drawn from the last item to the first.
    reversed: bool,
    /// The clusters it stops at the sides of: at its first item, its last.
    cut: (Option<usize>, Option<usize>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tok {
    Item(usize),
    Open(usize),
    Close(usize),
}

/// Lay out the level of block `at` (None: the chart) in `dir`.
fn level(
    g: &Graph,
    s: &Sizes,
    t: &Tree,
    at: Option<usize>,
    dir: Dir,
    budget: &mut usize,
) -> Result<Local, String> {
    // Items: this level's nodes, and its blocks, laid out first.
    let mut kinds: Vec<(usize, Kind)> = Vec::new();
    for n in 0..g.nodes.len() {
        if t.node_home(g, n) == at {
            kinds.push((n, Kind::Node(n)));
        }
    }
    for h in 0..g.groups.len() {
        if t.block[h] && t.group_home(h) == at {
            kinds.push((t.first[h], Kind::Block(h)));
        }
    }
    kinds.sort_by_key(|(first, _)| *first);
    let mut inner: HashMap<usize, Local> = HashMap::new();
    let mut items: Vec<(Kind, (f32, f32))> = Vec::new();
    for &(_, kind) in &kinds {
        let size = match kind {
            Kind::Node(n) => s.node[n],
            Kind::Block(h) => {
                let content = level(g, s, t, Some(h), g.groups[h].dir.unwrap_or(dir), budget)?;
                let w = (content.w + PAD * 2.).max(s.title[h] + TITLE_X * 2.);
                let height = content.h + PAD * 2. + TITLE;
                let content_w = content.w;
                let mut boxed = content.moved((w - content_w) / 2., PAD + TITLE);
                boxed.groups.push((
                    h,
                    GroupBox {
                        rect: Rect { x: 0., y: 0., w, h: height },
                        title: (TITLE_X, TITLE / 2. + 4.),
                    },
                ));
                inner.insert(h, boxed);
                (w, height)
            }
            Kind::Lane | Kind::Label(_) => (0., 0.),
        };
        items.push((kind, size));
    }

    // Parts nothing links (edges, or a cluster around both) are laid out
    // apart, side by side: a tall one doesn't stretch the others' ranks.
    let mut part: Vec<usize> = (0..items.len()).collect();
    fn root(part: &mut [usize], mut i: usize) -> usize {
        while part[i] != i {
            part[i] = part[part[i]];
            i = part[i];
        }
        i
    }
    let index: HashMap<Kind, usize> = items.iter().enumerate().map(|(i, (k, _))| (*k, i)).collect();
    // Each item with the clusters (subgraphs of this level edges cross)
    // around it; a cluster's id links to its first item.
    let mut first_in: HashMap<usize, usize> = HashMap::new();
    for (i, (kind, _)) in items.iter().enumerate() {
        let around = match *kind {
            Kind::Node(n) => t.node_chain(g, n),
            Kind::Block(h) => t.up[h].clone(),
            Kind::Lane | Kind::Label(_) => Vec::new(),
        };
        for h in around.into_iter().take_while(|&h| Some(h) != at) {
            let first = *first_in.entry(h).or_insert(i);
            let (a, b) = (root(&mut part, first), root(&mut part, i));
            part[a] = b;
        }
    }
    let item_of = |end: End| match end {
        End::Node(n) => index.get(&Kind::Node(n)).copied(),
        End::Group(h) => index.get(&Kind::Block(h)).or_else(|| first_in.get(&h)).copied(),
    };
    for e in &g.edges {
        if let (Some(a), Some(b)) = (item_of(e.from), item_of(e.to)) {
            let (a, b) = (root(&mut part, a), root(&mut part, b));
            part[a] = b;
        }
    }
    let mut parts: Vec<Vec<(Kind, (f32, f32))>> = Vec::new();
    let mut part_of: HashMap<usize, usize> = HashMap::new();
    for (i, item) in items.iter().enumerate() {
        let r = root(&mut part, i);
        let k = *part_of.entry(r).or_insert_with(|| {
            parts.push(Vec::new());
            parts.len() - 1
        });
        parts[k].push(*item);
    }
    let mut out = Local::default();
    let mut along = 0.;
    for items in parts {
        let placed = place(g, s, t, at, dir, items, &mut inner, budget)?;
        // Side by side across the ranks, lined up where the ranks start.
        let (w, h) = (placed.w, placed.h);
        let (dx, dy) = match dir {
            Dir::Down => (along, 0.),
            Dir::Up => (along, -h),
            Dir::Right => (0., along),
            Dir::Left => (-w, along),
        };
        along += if dir.across() { h } else { w } + NODE_GAP;
        out.absorb(placed.moved(dx, dy));
    }
    Ok(out.fitted())
}

/// Lay out one part of a level: `items` that edges or clusters link.
#[expect(clippy::too_many_arguments, reason = "the level's context, then this part's own")]
fn place(
    g: &Graph,
    s: &Sizes,
    t: &Tree,
    at: Option<usize>,
    dir: Dir,
    items: Vec<(Kind, (f32, f32))>,
    inner: &mut HashMap<usize, Local>,
    budget: &mut usize,
) -> Result<Local, String> {
    let mut lay = Lay::new(g, s, Frame(dir));
    for (kind, size) in items {
        lay.push(kind, size, 0, Vec::new());
    }

    // Clusters: the subgraphs edges cross, laid out with this level.
    let clusters: Vec<usize> =
        (0..g.groups.len()).filter(|&h| !t.block[h] && t.group_home(h) == at).collect();
    let cluster_of: HashMap<usize, usize> =
        clusters.iter().enumerate().map(|(c, &h)| (h, c)).collect();
    let local_chain = |groups: Vec<usize>| -> Vec<usize> {
        let mut chain: Vec<usize> = groups
            .into_iter()
            .take_while(|&h| Some(h) != at)
            .filter_map(|h| cluster_of.get(&h).copied())
            .collect();
        chain.reverse();
        chain
    };
    lay.group.clone_from(&clusters);
    lay.cchain = clusters.iter().map(|&h| local_chain(t.up[h].clone())).collect();
    for (c, chain) in lay.cchain.iter_mut().enumerate() {
        chain.push(c);
    }
    for i in 0..lay.kind.len() {
        lay.chain[i] = match lay.kind[i] {
            Kind::Node(n) => local_chain(t.node_chain(g, n)),
            Kind::Block(h) => local_chain(t.up[h].clone()),
            Kind::Lane | Kind::Label(_) => Vec::new(),
        };
    }
    let real = lay.kind.len();

    // Its edges, between its items. A cluster's id stands for its first
    // item, and the edge stops at the cluster's side.
    let item_of: HashMap<Kind, usize> = lay.kind.iter().enumerate().map(|(i, &k)| (k, i)).collect();
    let rep: Vec<Option<usize>> =
        (0..clusters.len()).map(|c| (0..real).find(|&i| lay.chain[i].contains(&c))).collect();
    let end_item = |end: End| -> Option<(usize, Option<usize>)> {
        match end {
            End::Node(n) if t.node_home(g, n) == at => {
                item_of.get(&Kind::Node(n)).map(|&i| (i, None))
            }
            End::Group(h) if h < t.block.len() && t.block[h] && t.group_home(h) == at => {
                item_of.get(&Kind::Block(h)).map(|&i| (i, None))
            }
            End::Group(h) => cluster_of.get(&h).and_then(|&c| rep[c].map(|i| (i, Some(c)))),
            End::Node(_) => None,
        }
    };
    let mut edges = Vec::new();
    for (ei, e) in g.edges.iter().enumerate() {
        let (Some((from, cut_from)), Some((to, cut_to))) = (end_item(e.from), end_item(e.to))
        else {
            continue;
        };
        // A cut only when the other end is outside that cluster.
        let cut_from = cut_from.filter(|c| !lay.chain[to].contains(c));
        let cut_to = cut_to.filter(|c| !lay.chain[from].contains(c));
        edges.push(LevelEdge { edge: ei, from, to, cut_from, cut_to });
    }

    // 1. Ranks, doubled.
    let ranked: Vec<(usize, usize, usize)> = edges
        .iter()
        .filter(|e| e.from != e.to)
        .map(|e| (e.from, e.to, g.edges[e.edge].minlen))
        .collect();
    let base = ranks(real, &ranked);
    for (i, r) in base.into_iter().enumerate() {
        lay.rank[i] = r * 2;
    }
    lay.spans();

    // 2. Lanes and labels where edges cross ranks.
    let mut paths = Vec::new();
    let mut loops: Vec<&LevelEdge> = Vec::new();
    let mut flat: Vec<&LevelEdge> = Vec::new();
    for e in &edges {
        let (ra, rb) = (lay.rank[e.from], lay.rank[e.to]);
        if e.from == e.to {
            loops.push(e);
            continue;
        }
        if ra == rb {
            flat.push(e);
            continue;
        }
        let reversed = ra > rb;
        let (lo, hi) = if reversed { (e.to, e.from) } else { (e.from, e.to) };
        let (rl, rh) = (lay.rank[lo], lay.rank[hi]);
        let label_rank =
            (s.edge_label[e.edge] != (0., 0.)).then_some((rl + rh) / 2).filter(|&r| r > rl);
        let mut items = vec![lo];
        for r in rl + 1..rh {
            if *budget == 0 {
                return Err("It's too big to draw: its links cross too many ranks.".into());
            }
            *budget -= 1;
            let (kind, size) = if Some(r) == label_rank {
                (Kind::Label(e.edge), s.edge_label[e.edge])
            } else {
                (Kind::Lane, (0., 0.))
            };
            let chain = lay.lane_chain(lo, hi, r);
            items.push(lay.push(kind, size, r, chain));
        }
        items.push(hi);
        let cut = if reversed { (e.cut_to, e.cut_from) } else { (e.cut_from, e.cut_to) };
        paths.push(Path { edge: e.edge, items, reversed, cut });
    }
    // Room for loops beside their node.
    let mut loop_count: HashMap<usize, usize> = HashMap::new();
    for e in &loops {
        let k = loop_count.entry(e.from).or_default();
        let label = lay.f.size(s.edge_label[e.edge]).1;
        let reach = (LOOP + 8. * *k as f32) * 0.75 + if label > 0. { label + 8. } else { 4. };
        lay.hi[e.from] = lay.hi[e.from].max(lay.half[e.from] + reach);
        *k += 1;
    }
    lay.links(&paths);
    lay.reserve_titles(&paths);

    // 3. Order.
    let ranks_n = lay.rank.iter().max().map_or(0, |r| r + 1);
    lay.layers = vec![Vec::new(); ranks_n];
    for i in 0..lay.kind.len() {
        lay.layers[lay.rank[i]].push(i);
    }
    lay.order();
    let tokens = lay.consistent();

    // 4. Positions.
    let bands = lay.bands();
    let (mut x, sides) = lay.cross(&tokens);

    // 5. Edges, and everything into x, y.
    let mut out = Local::default();
    let rects: Vec<Rect> = (0..lay.kind.len())
        .map(|i| lay.f.rect(bands.mid(lay.rank[i]), x[i], lay.main_len[i], lay.half[i] * 2.))
        .collect();
    let boxes = lay.cluster_boxes(&bands, &sides);
    for (i, kind) in lay.kind.iter().enumerate() {
        match *kind {
            Kind::Node(n) => out.nodes.push((n, rects[i])),
            Kind::Block(h) => {
                if let Some(content) = inner.remove(&h) {
                    out.absorb(content.moved(rects[i].x, rects[i].y));
                }
            }
            Kind::Lane | Kind::Label(_) => {}
        }
    }
    for (c, b) in boxes.iter().enumerate() {
        if let Some(b) = b {
            out.groups.push((lay.group[c], *b));
        }
    }
    let ports = lay.ports(&paths, &x, &rects);
    lay.straighten(&paths, &ports, &tokens, &sides, &mut x);
    for (p, path) in paths.iter().enumerate() {
        let route = lay.route(path, ports[p], &x, &bands, &boxes);
        out.edges.push((path.edge, if path.reversed { route.reversed() } else { route }));
    }
    let mut loop_index: HashMap<usize, usize> = HashMap::new();
    for e in loops {
        let k = loop_index.entry(e.from).or_default();
        out.edges.push((e.edge, lay.self_loop(e.from, e.edge, *k, rects[e.from], &bands, &x)));
        *k += 1;
    }
    for e in flat {
        out.edges.push((e.edge, flat_route(&lay, e, &rects)));
    }
    Ok(out.fitted())
}

/// Each item's rank: the longest path to it from an item nothing points
/// to, over `(from, to, minlen)` edges, those closing a cycle turned
/// round; then each item that points to more than points to it pulled down
/// as far as it goes.
fn ranks(n: usize, edges: &[(usize, usize, usize)]) -> Vec<usize> {
    let mut out_edges: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
    for &(a, b, len) in edges {
        if a != b && a < n && b < n {
            out_edges[a].push((b, len));
        }
    }
    // Depth-first, in the order items come: an edge to an item on the
    // stack is a back edge, and is turned round.
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        New,
        Open,
        Done,
    }
    let mut mark = vec![Mark::New; n];
    let mut forward: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
    for start in 0..n {
        if mark[start] != Mark::New {
            continue;
        }
        let mut stack = vec![(start, 0usize)];
        mark[start] = Mark::Open;
        while let Some(&mut (v, ref mut next)) = stack.last_mut() {
            if let Some(&(w, len)) = out_edges[v].get(*next) {
                *next += 1;
                match mark[w] {
                    Mark::New => {
                        forward[v].push((w, len));
                        mark[w] = Mark::Open;
                        stack.push((w, 0));
                    }
                    Mark::Done => forward[v].push((w, len)),
                    Mark::Open => forward[w].push((v, len)),
                }
            } else {
                mark[v] = Mark::Done;
                stack.pop();
            }
        }
    }
    // With every back edge turned round this is acyclic: each edge goes from
    // an item that finished later in the search to one that finished
    // earlier. (Kahn's order below would leave anything in a cycle at rank
    // 0, as a guard.)
    let mut indegree = vec![0usize; n];
    for ws in &forward {
        for &(w, _) in ws {
            indegree[w] += 1;
        }
    }
    let ins = indegree.clone();
    let mut rank = vec![0usize; n];
    let mut ready: Vec<usize> = (0..n).filter(|&v| indegree[v] == 0).rev().collect();
    let mut topo = Vec::with_capacity(n);
    while let Some(v) = ready.pop() {
        topo.push(v);
        for &(w, len) in &forward[v] {
            rank[w] = rank[w].max(rank[v] + len);
            indegree[w] -= 1;
            if indegree[w] == 0 {
                ready.push(w);
            }
        }
    }
    for &v in topo.iter().rev() {
        if !forward[v].is_empty()
            && forward[v].len() > ins[v]
            && let Some(lowest) =
                forward[v].iter().map(|&(w, len)| rank[w].saturating_sub(len)).min()
        {
            rank[v] = rank[v].max(lowest);
        }
    }
    let least = rank.iter().copied().min().unwrap_or(0);
    rank.iter().map(|r| r - least).collect()
}

/// A level's direction: ranks along `main`, `cross` across them.
#[derive(Clone, Copy)]
struct Frame(Dir);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Top,
    Bottom,
    Left,
    Right,
}

impl Frame {
    fn xy(self, m: f32, c: f32) -> (f32, f32) {
        match self.0 {
            Dir::Down => (c, m),
            Dir::Up => (c, -m),
            Dir::Right => (m, c),
            Dir::Left => (-m, c),
        }
    }

    fn mc(self, (x, y): (f32, f32)) -> (f32, f32) {
        match self.0 {
            Dir::Down => (y, x),
            Dir::Up => (-y, x),
            Dir::Right => (x, y),
            Dir::Left => (-x, y),
        }
    }

    /// A size in x, y as (main, cross).
    fn size(self, (w, h): (f32, f32)) -> (f32, f32) {
        if self.0.across() { (w, h) } else { (h, w) }
    }

    fn rect(self, m: f32, c: f32, main: f32, cross: f32) -> Rect {
        let size = if self.0.across() { (main, cross) } else { (cross, main) };
        Rect::centred(self.xy(m, c), size)
    }

    /// The side facing higher ranks (`hi`) or lower ones.
    fn side(self, hi: bool) -> Side {
        match (self.0, hi) {
            (Dir::Down, true) | (Dir::Up, false) => Side::Bottom,
            (Dir::Down, false) | (Dir::Up, true) => Side::Top,
            (Dir::Right, true) | (Dir::Left, false) => Side::Right,
            (Dir::Right, false) | (Dir::Left, true) => Side::Left,
        }
    }

    /// The side a loop goes out of.
    fn loop_side(self) -> Side {
        if self.0.across() { Side::Bottom } else { Side::Right }
    }
}

/// Where each rank's band is along `main`, and the zones between them
/// where edges bend.
struct Bands {
    top: Vec<f32>,
    bottom: Vec<f32>,
    /// After rank r, clear of the groups' sides: from `zone_lo[r]` to
    /// `zone_hi[r]`.
    zone_lo: Vec<f32>,
    zone_hi: Vec<f32>,
    /// How far each cluster's side is out from its first and last rank's.
    start: Vec<f32>,
    end: Vec<f32>,
}

impl Bands {
    fn mid(&self, r: usize) -> f32 {
        (self.top[r] + self.bottom[r]) / 2.
    }
}

/// A level being laid out: its items (nodes, blocks, lanes and labels) and
/// clusters.
struct Lay<'a> {
    g: &'a Graph,
    s: &'a Sizes,
    f: Frame,
    kind: Vec<Kind>,
    rank: Vec<usize>,
    main_len: Vec<f32>,
    /// Half its size across, and how far it reaches either way (a loop
    /// reaches further).
    half: Vec<f32>,
    lo: Vec<f32>,
    hi: Vec<f32>,
    /// The clusters it's in, outermost first.
    chain: Vec<Vec<usize>>,
    /// Each cluster's group, chain (itself last) and ranks.
    group: Vec<usize>,
    cchain: Vec<Vec<usize>>,
    span: Vec<Option<(usize, usize)>>,
    /// Edges come into it across its title's side: the title gets room.
    reserve: Vec<bool>,
    layers: Vec<Vec<usize>>,
    /// Neighbours a rank before and after, with how hard they pull.
    up: Vec<Vec<(usize, f32)>>,
    down: Vec<Vec<(usize, f32)>>,
}

impl<'a> Lay<'a> {
    fn new(g: &'a Graph, s: &'a Sizes, f: Frame) -> Self {
        Lay {
            g,
            s,
            f,
            kind: Vec::new(),
            rank: Vec::new(),
            main_len: Vec::new(),
            half: Vec::new(),
            lo: Vec::new(),
            hi: Vec::new(),
            chain: Vec::new(),
            group: Vec::new(),
            cchain: Vec::new(),
            span: Vec::new(),
            reserve: Vec::new(),
            layers: Vec::new(),
            up: Vec::new(),
            down: Vec::new(),
        }
    }

    fn push(&mut self, kind: Kind, size: (f32, f32), rank: usize, chain: Vec<usize>) -> usize {
        let (main, cross) = self.f.size(size);
        self.kind.push(kind);
        self.rank.push(rank);
        self.main_len.push(main);
        self.half.push(cross / 2.);
        self.lo.push(cross / 2.);
        self.hi.push(cross / 2.);
        self.chain.push(chain);
        self.kind.len() - 1
    }

    fn lane(&self, i: usize) -> bool {
        matches!(self.kind[i], Kind::Lane | Kind::Label(_))
    }

    /// Each cluster's ranks, from its nodes and blocks.
    fn spans(&mut self) {
        self.span = vec![None; self.group.len()];
        self.reserve = vec![false; self.group.len()];
        for i in 0..self.kind.len() {
            let r = self.rank[i];
            for &c in &self.chain[i] {
                let s = self.span[c].get_or_insert((r, r));
                *s = (s.0.min(r), s.1.max(r));
            }
        }
    }

    fn spans_rank(&self, c: usize, r: usize) -> bool {
        self.span[c].is_some_and(|(a, b)| a <= r && r <= b)
    }

    /// The clusters a lane at rank `r` of an edge from `lo` to `hi` is in:
    /// inside its ends' clusters while they reach that rank, the nearer
    /// end's when both do.
    fn lane_chain(&self, lo: usize, hi: usize, r: usize) -> Vec<usize> {
        let spanning =
            |i: usize| self.chain[i].iter().rev().copied().find(|&c| self.spans_rank(c, r));
        let (a, b) = (spanning(lo), spanning(hi));
        let pick = match (a, b) {
            (None, x) | (x, None) => x,
            (Some(p), Some(q)) => Some(if self.cchain[q].contains(&p) {
                q
            } else if self.cchain[p].contains(&q) || r - self.rank[lo] <= self.rank[hi] - r {
                p
            } else {
                q
            }),
        };
        pick.map(|c| self.cchain[c].clone()).unwrap_or_default()
    }

    /// Who pulls whom: neighbours along each path. Lanes pull hardest, so
    /// long edges run straight.
    fn links(&mut self, paths: &[Path]) {
        let n = self.kind.len();
        self.up = vec![Vec::new(); n];
        self.down = vec![Vec::new(); n];
        for path in paths {
            for pair in path.items.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                let w = match (self.lane(a), self.lane(b)) {
                    (true, true) => 8.,
                    (false, false) => 1.,
                    _ => 2.,
                };
                self.down[a].push((b, w));
                self.up[b].push((a, w));
            }
        }
    }

    /// The rank a cluster's title is over, when that's along the ranks.
    fn title_rank(&self, c: usize) -> Option<usize> {
        let (a, b) = self.span[c]?;
        match self.f.0 {
            Dir::Down => Some(a),
            Dir::Up => Some(b),
            Dir::Right | Dir::Left => None,
        }
    }

    /// Clusters that edges enter across their title's side.
    fn reserve_titles(&mut self, paths: &[Path]) {
        for path in paths {
            for pair in path.items.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                let (ca, cb) = (&self.chain[a], &self.chain[b]);
                let crossed: Vec<usize> = ca
                    .iter()
                    .filter(|c| !cb.contains(c))
                    .chain(cb.iter().filter(|c| !ca.contains(c)))
                    .copied()
                    .collect();
                for c in crossed {
                    let t = self.title_rank(c);
                    if t == Some(self.rank[a]) || t == Some(self.rank[b]) {
                        self.reserve[c] = true;
                    }
                }
            }
        }
    }

    // ---- 3. Order ----

    /// Sort a rank's items, clusters kept together: items by `key`, a
    /// cluster by `ckey` (given its items' mean key, if it has any here).
    /// `empty` are clusters to show even with no items here.
    fn arrange(
        &self,
        depth: usize,
        items: &[usize],
        empty: &[usize],
        key: &impl Fn(usize) -> f32,
        ckey: &impl Fn(usize, Option<f32>) -> f32,
        out: &mut Vec<Tok>,
    ) {
        enum Entry {
            Item(usize),
            Group(usize),
        }
        let mut groups: Vec<(usize, Vec<usize>, Vec<usize>)> = Vec::new();
        let mut entries: Vec<(f32, usize, Entry)> = Vec::new();
        let slot = |groups: &mut Vec<(usize, Vec<usize>, Vec<usize>)>, c: usize| match groups
            .iter()
            .position(|g| g.0 == c)
        {
            Some(k) => k,
            None => {
                groups.push((c, Vec::new(), Vec::new()));
                groups.len() - 1
            }
        };
        for &i in items {
            match self.chain[i].get(depth) {
                None => entries.push((key(i), i, Entry::Item(i))),
                Some(&c) => {
                    let k = slot(&mut groups, c);
                    groups[k].1.push(i);
                }
            }
        }
        for &e in empty {
            if let Some(&c) = self.cchain[e].get(depth) {
                let k = slot(&mut groups, c);
                if self.cchain[e].len() > depth + 1 {
                    groups[k].2.push(e);
                }
            }
        }
        for (k, (c, its, _)) in groups.iter().enumerate() {
            let mean = (!its.is_empty())
                .then(|| its.iter().map(|&i| key(i)).sum::<f32>() / its.len() as f32);
            // Ties go by cluster, the same way in every rank.
            entries.push((ckey(*c, mean), usize::MAX / 2 + *c, Entry::Group(k)));
        }
        entries.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        for (_, _, entry) in entries {
            match entry {
                Entry::Item(i) => out.push(Tok::Item(i)),
                Entry::Group(k) => {
                    let (c, its, ems) = &groups[k];
                    out.push(Tok::Open(*c));
                    self.arrange(depth + 1, its, ems, key, ckey, out);
                    out.push(Tok::Close(*c));
                }
            }
        }
    }

    fn positions(&self) -> Vec<usize> {
        let mut pos = vec![0; self.kind.len()];
        for layer in &self.layers {
            for (k, &i) in layer.iter().enumerate() {
                pos[i] = k;
            }
        }
        pos
    }

    /// Edge crossings between neighbouring ranks.
    fn crossings(&self, pos: &[usize]) -> usize {
        let mut total = 0;
        for r in 0..self.layers.len().saturating_sub(1) {
            let mut pairs: Vec<(usize, usize)> = self.layers[r]
                .iter()
                .flat_map(|&i| self.down[i].iter().map(move |&(j, _)| (pos[i], pos[j])))
                .collect();
            pairs.sort_unstable();
            // Count pairs out of order below, with a Fenwick tree.
            let m = self.layers[r + 1].len();
            let mut tree = vec![0usize; m + 1];
            for (seen, &(_, b)) in pairs.iter().enumerate() {
                let mut not_after = 0;
                let mut k = b + 1;
                while k > 0 {
                    not_after += tree[k];
                    k -= k.isolate_lowest_one();
                }
                total += seen - not_after;
                let mut k = b + 1;
                while k <= m {
                    tree[k] += 1;
                    k += k.isolate_lowest_one();
                }
            }
        }
        total
    }

    /// Barycentre sweeps, down and up, keeping the order that crosses least.
    fn order(&mut self) {
        let mut pos = self.positions();
        let mut best = self.layers.clone();
        let mut fewest = self.crossings(&pos);
        let n = self.layers.len();
        // Keys by item, written for one rank at a time and read only there.
        let mut keys = vec![0f32; self.kind.len()];
        for sweep in 0..12 {
            if fewest == 0 {
                break;
            }
            let down = sweep % 2 == 0;
            let order: Vec<usize> =
                if down { (1..n).collect() } else { (0..n.saturating_sub(1)).rev().collect() };
            for r in order {
                for (i, key) in self.layers[r].iter().map(|&i| {
                    let near = if down { &self.up[i] } else { &self.down[i] };
                    let key = if near.is_empty() {
                        pos[i] as f32
                    } else {
                        near.iter().map(|&(j, _)| pos[j] as f32).sum::<f32>() / near.len() as f32
                    };
                    (i, key)
                }) {
                    keys[i] = key;
                }
                let mut toks = Vec::new();
                let items = self.layers[r].clone();
                self.arrange(
                    0,
                    &items,
                    &[],
                    &|i| keys[i],
                    &|_, mean| mean.unwrap_or(0.),
                    &mut toks,
                );
                self.layers[r] = toks
                    .into_iter()
                    .filter_map(|t| match t {
                        Tok::Item(i) => Some(i),
                        _ => None,
                    })
                    .collect();
                for (k, &i) in self.layers[r].iter().enumerate() {
                    pos[i] = k;
                }
            }
            let crossings = self.crossings(&pos);
            if crossings < fewest {
                fewest = crossings;
                best.clone_from(&self.layers);
            }
        }
        self.layers = best;
    }

    /// Order sibling clusters the same way in every rank (else their boxes
    /// would overlap), and list each rank with its clusters' sides.
    fn consistent(&mut self) -> Vec<Vec<Tok>> {
        let pos = self.positions();
        let lens: Vec<usize> = self.layers.iter().map(Vec::len).collect();
        let rank = self.rank.clone();
        let at = |i: usize| (pos[i] as f32 + 0.5) / lens[rank[i]].max(1) as f32;
        let nc = self.group.len();
        let mut sum = vec![(0f32, 0usize); nc];
        for (i, chain) in self.chain.iter().enumerate() {
            for &c in chain {
                sum[c].0 += at(i);
                sum[c].1 += 1;
            }
        }
        let global: Vec<f32> = sum.iter().map(|&(s, k)| s / k.max(1) as f32).collect();
        let mut tokens = Vec::with_capacity(self.layers.len());
        for r in 0..self.layers.len() {
            let empty: Vec<usize> = (0..nc).filter(|&c| self.spans_rank(c, r)).collect();
            let mut toks = Vec::new();
            let items = self.layers[r].clone();
            self.arrange(0, &items, &empty, &|i| at(i), &|c, _| global[c], &mut toks);
            self.layers[r] = toks
                .iter()
                .filter_map(|t| match *t {
                    Tok::Item(i) => Some(i),
                    _ => None,
                })
                .collect();
            tokens.push(toks);
        }
        tokens
    }

    // ---- 4. Positions ----

    fn bands(&self) -> Bands {
        let n = self.layers.len();
        let nc = self.group.len();
        let (lo_pad, hi_pad) = match self.f.0 {
            Dir::Down => (PAD + TITLE, PAD),
            Dir::Up => (PAD, PAD + TITLE),
            Dir::Right | Dir::Left => (PAD, PAD),
        };
        // Nested clusters that start (or end) at the same rank stack their
        // sides: innermost first.
        let mut by_depth: Vec<usize> = (0..nc).filter(|&c| self.span[c].is_some()).collect();
        by_depth.sort_by_key(|&c| std::cmp::Reverse(self.cchain[c].len()));
        let (mut start, mut end) = (vec![0f32; nc], vec![0f32; nc]);
        let (mut inner_start, mut inner_end) = (vec![0f32; nc], vec![0f32; nc]);
        for &c in &by_depth {
            start[c] = lo_pad + inner_start[c];
            end[c] = hi_pad + inner_end[c];
            let chain = &self.cchain[c];
            if chain.len() >= 2 {
                let p = chain[chain.len() - 2];
                if let (Some(sp), Some(sc)) = (self.span[p], self.span[c]) {
                    if sp.0 == sc.0 {
                        inner_start[p] = inner_start[p].max(start[c]);
                    }
                    if sp.1 == sc.1 {
                        inner_end[p] = inner_end[p].max(end[c]);
                    }
                }
            }
        }
        let (mut start_stack, mut end_stack) = (vec![0f32; n], vec![0f32; n]);
        for c in 0..nc {
            if let Some((a, b)) = self.span[c] {
                start_stack[a] = start_stack[a].max(start[c]);
                end_stack[b] = end_stack[b].max(end[c]);
            }
        }
        let half_gap = if self.f.0.across() { HALF_GAP_ACROSS } else { HALF_GAP };
        let mut bands = Bands {
            top: vec![0.; n],
            bottom: vec![0.; n],
            zone_lo: vec![0.; n],
            zone_hi: vec![0.; n],
            start,
            end,
        };
        let mut at = 0.;
        for (r, layer) in self.layers.iter().enumerate() {
            at += start_stack[r];
            bands.top[r] = at;
            at += layer.iter().map(|&i| self.main_len[i]).fold(0., f32::max);
            bands.bottom[r] = at;
            at += end_stack[r];
            bands.zone_lo[r] = at;
            at += half_gap;
            bands.zone_hi[r] = at;
        }
        bands
    }

    fn gap(&self, a: usize, b: usize) -> f32 {
        match (self.lane(a), self.lane(b)) {
            (true, true) => LANE_GAP,
            (false, false) => NODE_GAP,
            _ => MIXED_GAP,
        }
    }

    /// From a cluster's side to what's first inside it, in rank `r`.
    /// `next` is the item right after the side, if it is one: its ports
    /// are already that far in, so the title needs that much less room.
    fn open_pad(&self, c: usize, r: usize, next: Option<usize>) -> f32 {
        let title = if self.f.0.across() {
            TITLE
        } else if self.reserve[c] && self.title_rank(c) == Some(r) {
            let inset = next.map_or(0., |i| self.port_inset(i));
            (self.s.title[self.group[c]] + TITLE_X + 6. - PAD - inset).max(0.)
        } else {
            0.
        };
        PAD + title
    }

    /// How far in from its side an item's nearest port can be.
    fn port_inset(&self, i: usize) -> f32 {
        match self.kind[i] {
            Kind::Node(n) => self.half[i] * (1. - port_share(self.g.nodes[n].shape)),
            Kind::Block(_) => 10.,
            Kind::Lane | Kind::Label(_) => 0.,
        }
    }

    /// Centre to centre, `a` then `b` in rank `r`, with the cluster sides
    /// between them.
    fn sep(&self, a: usize, b: usize, r: usize) -> f32 {
        let (ca, cb) = (&self.chain[a], &self.chain[b]);
        let shared = ca.iter().zip(cb).take_while(|(x, y)| x == y).count();
        let closes = (ca.len() - shared) as f32 * PAD;
        let opened = &cb[shared..];
        let opens: f32 = opened
            .iter()
            .enumerate()
            .map(|(k, &c)| self.open_pad(c, r, (k + 1 == opened.len()).then_some(b)))
            .sum();
        self.hi[a] + closes + self.gap(a, b) + opens + self.lo[b]
    }

    fn tok_gap(&self, p: Tok, q: Tok, r: usize) -> f32 {
        let outside = |i: usize| if self.lane(i) { MIXED_GAP } else { NODE_GAP };
        match (p, q) {
            (Tok::Item(a), Tok::Item(b)) => self.hi[a] + self.gap(a, b) + self.lo[b],
            (Tok::Item(a), Tok::Close(_)) => self.hi[a] + PAD,
            (Tok::Item(a), Tok::Open(_)) => self.hi[a] + outside(a),
            (Tok::Open(c), Tok::Item(b)) => self.open_pad(c, r, Some(b)) + self.lo[b],
            (Tok::Open(c), Tok::Open(_)) => self.open_pad(c, r, None),
            (Tok::Open(c), Tok::Close(_)) => self.open_pad(c, r, None) + PAD,
            (Tok::Close(_), Tok::Close(_)) => PAD,
            (Tok::Close(_), Tok::Item(b)) => outside(b) + self.lo[b],
            (Tok::Close(_), Tok::Open(_)) => NODE_GAP,
        }
    }

    /// Cross positions of the items, and each cluster's two sides.
    fn cross(&self, tokens: &[Vec<Tok>]) -> (Vec<f32>, Vec<(f32, f32)>) {
        let n = self.kind.len();
        let mut x = vec![0f32; n];
        for (r, layer) in self.layers.iter().enumerate() {
            let mut at = 0.;
            for (k, &i) in layer.iter().enumerate() {
                if k > 0 {
                    at += self.sep(layer[k - 1], i, r);
                }
                x[i] = at;
            }
            for &i in layer {
                x[i] -= at / 2.;
            }
        }
        // Sweeps: down, up, …, then both ways.
        let ranks = self.layers.len();
        for sweep in 0..10 {
            let (from_up, from_down) = match sweep {
                8.. => (true, true),
                s if s % 2 == 0 => (true, false),
                _ => (false, true),
            };
            let order: Vec<usize> = if from_down && !from_up {
                (0..ranks).rev().collect()
            } else {
                (0..ranks).collect()
            };
            for r in order {
                let layer = &self.layers[r];
                if layer.is_empty() {
                    continue;
                }
                let (mut want, mut weight) = (Vec::new(), Vec::new());
                for &i in layer {
                    let (mut sum, mut total) = (0., 0.);
                    let near = from_up
                        .then_some(&self.up[i])
                        .into_iter()
                        .chain(from_down.then_some(&self.down[i]))
                        .flatten();
                    for &(j, w) in near {
                        sum += w * x[j];
                        total += w;
                    }
                    if total > 0. {
                        want.push(sum / total);
                        weight.push(total);
                    } else {
                        want.push(x[i]);
                        weight.push(0.2);
                    }
                }
                let cons: Vec<Con> = (1..layer.len())
                    .map(|k| Con {
                        left: k - 1,
                        right: k,
                        gap: self.sep(layer[k - 1], layer[k], r),
                    })
                    .collect();
                for (k, v) in solve(&want, &weight, &cons).0.into_iter().enumerate() {
                    x[layer[k]] = v;
                }
            }
        }
        // Once more for all ranks at once, each cluster's sides shared.
        let nc = self.group.len();
        let var = |t: Tok| match t {
            Tok::Item(i) => i,
            Tok::Open(c) => n + 2 * c,
            Tok::Close(c) => n + 2 * c + 1,
        };
        let mut want = x.clone();
        let mut weight = vec![1f32; n];
        for c in 0..nc {
            let inside: Vec<f32> =
                (0..n).filter(|&i| self.chain[i].contains(&c)).map(|i| x[i]).collect();
            let mid = inside.iter().sum::<f32>() / inside.len().max(1) as f32;
            want.extend([mid, mid]);
            weight.extend([1e-4, 1e-4]);
        }
        let mut cons = Vec::new();
        for (r, toks) in tokens.iter().enumerate() {
            for pair in toks.windows(2) {
                cons.push(Con {
                    left: var(pair[0]),
                    right: var(pair[1]),
                    gap: self.tok_gap(pair[0], pair[1], r),
                });
            }
        }
        for c in 0..nc {
            if self.span[c].is_none() {
                continue;
            }
            let least = if self.f.0.across() {
                PAD * 2. + TITLE
            } else {
                self.s.title[self.group[c]] + TITLE_X * 2.
            };
            cons.push(Con { left: n + 2 * c, right: n + 2 * c + 1, gap: least });
        }
        let (solved, acyclic) = solve(&want, &weight, &cons);
        // Ranks order sibling clusters alike (`consistent`), so the sides'
        // constraints can't form a cycle; if they did, boxes would overlap.
        debug_assert!(acyclic, "cluster sides' constraints form a cycle");
        let sides = (0..nc).map(|c| (solved[n + 2 * c], solved[n + 2 * c + 1])).collect();
        (solved[..n].to_vec(), sides)
    }

    /// Each cluster's box and title, in x, y.
    fn cluster_boxes(&self, bands: &Bands, sides: &[(f32, f32)]) -> Vec<Option<GroupBox>> {
        (0..self.group.len())
            .map(|c| {
                self.span[c]?;
                // Around its members, not their ranks' whole bands: a tall
                // neighbour shouldn't stretch it.
                let (mut lo, mut hi) = (f32::MAX, f32::MIN);
                for i in (0..self.kind.len()).filter(|&i| self.chain[i].contains(&c)) {
                    let mid = bands.mid(self.rank[i]);
                    lo = lo.min(mid - self.main_len[i] / 2.);
                    hi = hi.max(mid + self.main_len[i] / 2.);
                }
                let (mut lo, mut hi) = (lo - bands.start[c], hi + bands.end[c]);
                if self.f.0.across() {
                    // The title runs along the ranks: room for it.
                    let need = self.s.title[self.group[c]] + TITLE_X * 2. - (hi - lo);
                    if need > 0. {
                        lo -= need / 2.;
                        hi += need / 2.;
                    }
                }
                let (l, r) = sides[c];
                let rect = Rect::around(self.f.xy(lo, l), self.f.xy(hi, r));
                Some(GroupBox { rect, title: (rect.x + TITLE_X, rect.y + TITLE / 2. + 4.) })
            })
            .collect()
    }

    // ---- 5. Edges ----

    /// Where each path leaves its first item and enters its last, in
    /// (main, cross): spread along the side, in the order they go.
    fn ports(&self, paths: &[Path], x: &[f32], rects: &[Rect]) -> Vec<[(f32, f32); 2]> {
        let mut sides: HashMap<(usize, bool), Vec<(usize, f32)>> = HashMap::new();
        for (p, path) in paths.iter().enumerate() {
            let it = &path.items;
            let (first, last) = (it[0], it[it.len() - 1]);
            sides.entry((first, true)).or_default().push((p, x[it[1]]));
            sides.entry((last, false)).or_default().push((p, x[it[it.len() - 2]]));
        }
        let mut ports = vec![[(0., 0.); 2]; paths.len()];
        for ((item, hi), mut ends) in sides {
            ends.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
            let rect = rects[item];
            let side = self.f.side(hi);
            let (a, b) = self.port_range(item, rect, side);
            let count = ends.len();
            for (k, &(p, _)) in ends.iter().enumerate() {
                let along = if count == 1 {
                    0f32.clamp(a, b)
                } else {
                    let step = ((b - a) / (count - 1) as f32).min(PORT_STEP);
                    (a + b) / 2. + (k as f32 - (count - 1) as f32 / 2.) * step
                };
                let shape = match self.kind[item] {
                    Kind::Node(n) => Some(self.g.nodes[n].shape),
                    _ => None,
                };
                ports[p][usize::from(!hi)] = self.f.mc(boundary(shape, rect, side, along));
            }
        }
        ports
    }

    /// Line each long edge's lanes up with one of its ends where there's
    /// room (the end it goes into first), so it bends once rather than at
    /// every rank.
    fn straighten(
        &self,
        paths: &[Path],
        ports: &[[(f32, f32); 2]],
        tokens: &[Vec<Tok>],
        sides: &[(f32, f32)],
        x: &mut [f32],
    ) {
        let mut slot = vec![(0, 0); self.kind.len()];
        for (r, toks) in tokens.iter().enumerate() {
            for (k, t) in toks.iter().enumerate() {
                if let Tok::Item(i) = *t {
                    slot[i] = (r, k);
                }
            }
        }
        let at = |t: Tok, x: &[f32]| match t {
            Tok::Item(i) => x[i],
            Tok::Open(c) => sides[c].0,
            Tok::Close(c) => sides[c].1,
        };
        let fits = |i: usize, to: f32, x: &[f32]| {
            let (r, k) = slot[i];
            let toks = &tokens[r];
            let me = Tok::Item(i);
            let before = k.checked_sub(1).map(|j| toks[j]);
            before.is_none_or(|p| to - at(p, x) >= self.tok_gap(p, me, r) - 0.01)
                && toks.get(k + 1).is_none_or(|&q| at(q, x) - to >= self.tok_gap(me, q, r) - 0.01)
        };
        for (p, path) in paths.iter().enumerate() {
            let lanes = &path.items[1..path.items.len() - 1];
            if lanes.is_empty() {
                continue;
            }
            let (into, from) = (ports[p][1].1, ports[p][0].1);
            if let Some(to) =
                [into, from].into_iter().find(|&to| lanes.iter().all(|&i| fits(i, to, x)))
            {
                for &i in lanes {
                    x[i] = to;
                }
                continue;
            }
            // Else line up what does, from the end it goes into: straight
            // runs, bending where something's in the way.
            let mut to = into;
            for &i in lanes.iter().rev() {
                if fits(i, to, x) {
                    x[i] = to;
                } else {
                    to = x[i];
                }
            }
        }
    }

    /// Where along a side (from its middle) ports may go.
    fn port_range(&self, item: usize, rect: Rect, side: Side) -> (f32, f32) {
        let (a, b) = match self.kind[item] {
            Kind::Block(h) => match side {
                // Clear of the title.
                Side::Top => {
                    (rect.x + TITLE_X + self.s.title[h] + 10. - rect.cx(), rect.w / 2. - 10.)
                }
                Side::Bottom => (-(rect.w / 2. - 10.), rect.w / 2. - 10.),
                Side::Left | Side::Right => (rect.y + TITLE + 6. - rect.cy(), rect.h / 2. - 6.),
            },
            Kind::Node(n) => {
                let along =
                    if matches!(side, Side::Top | Side::Bottom) { rect.w } else { rect.h } / 2.;
                let share = port_share(self.g.nodes[n].shape);
                (-along * share, along * share)
            }
            Kind::Lane | Kind::Label(_) => (0., 0.),
        };
        if a <= b { (a, b) } else { ((a + b) / 2., (a + b) / 2.) }
    }

    /// A path's line: straight through each rank's band, bending in the
    /// zones between; stopped at a cluster's side when an end is its id.
    fn route(
        &self,
        path: &Path,
        ports: [(f32, f32); 2],
        x: &[f32],
        bands: &Bands,
        boxes: &[Option<GroupBox>],
    ) -> Route {
        /// Straight along `main` from `a` to `b`, at `c`.
        #[derive(Clone, Copy)]
        struct Way {
            c: f32,
            a: f32,
            b: f32,
        }
        let it = &path.items;
        let last = it.len() - 1;
        let mut ways: Vec<Way> = it
            .iter()
            .enumerate()
            .map(|(j, &i)| {
                let r = self.rank[i];
                let (c, a, b) = if j == 0 {
                    (ports[0].1, ports[0].0, bands.zone_lo[r])
                } else if j == last {
                    (ports[1].1, bands.zone_hi[r - 1], ports[1].0)
                } else {
                    (x[i], bands.zone_hi[r - 1], bands.zone_lo[r])
                };
                Way { c, a, b: b.max(a) }
            })
            .collect();
        // Stop at a cluster's side, along `main`.
        let side_of = |c: usize, hi: bool| {
            boxes[c].map(|b| {
                let corners =
                    [self.f.mc((b.rect.x, b.rect.y)), self.f.mc((b.rect.right(), b.rect.bottom()))];
                let (m0, m1) = (corners[0].0.min(corners[1].0), corners[0].0.max(corners[1].0));
                if hi { m1 } else { m0 }
            })
        };
        let enter = path
            .cut
            .1
            .and_then(|c| Some((it.iter().position(|&i| self.chain[i].contains(&c))?, c)));
        let leave = path
            .cut
            .0
            .and_then(|c| Some((it.iter().rposition(|&i| self.chain[i].contains(&c))?, c)));
        let (enter, leave) = match (enter, leave) {
            (Some(e), Some(l)) if l.0 >= e.0 => (None, None),
            other => other,
        };
        if let Some((j, c)) = enter
            && let Some(m) = side_of(c, false)
        {
            ways[j].b = m.clamp(ways[j].a, ways[j].b);
            ways.truncate(j + 1);
        }
        if let Some((j, c)) = leave
            && let Some(m) = side_of(c, true)
        {
            ways[j].a = m.clamp(ways[j].a, ways[j].b);
            ways.drain(..j);
        }

        // A lane through a rank with nothing in it (no node, no label)
        // doesn't need to be passed through: the bend spans it.
        let last = ways.len() - 1;
        let ways: Vec<Way> = ways
            .iter()
            .enumerate()
            .filter(|&(j, w)| j == 0 || j == last || w.b - w.a > 0.5)
            .map(|(_, w)| *w)
            .collect();
        let f = self.f;
        let pt = |m: f32, c: f32| f.xy(m, c);
        let mut segs = Vec::new();
        for (j, w) in ways.iter().enumerate() {
            if w.b - w.a > 0.01 {
                segs.push(Seg::Line(pt(w.b, w.c)));
            }
            let Some(&next) = ways.get(j + 1) else { break };
            let half = (next.a - w.b) / 2.;
            if (next.c - w.c).abs() < 0.01 || half <= 0. {
                segs.push(Seg::Line(pt(next.a, next.c)));
            } else {
                segs.push(Seg::Cubic(
                    pt(w.b + half, w.c),
                    pt(next.a - half, next.c),
                    pt(next.a, next.c),
                ));
            }
        }
        let label = it.iter().find_map(|&i| match self.kind[i] {
            Kind::Label(e) => {
                Some(Rect::centred(f.xy(bands.mid(self.rank[i]), x[i]), self.s.edge_label[e]))
            }
            _ => None,
        });
        Route { start: pt(ways[0].a, ways[0].c), segs, label }
    }

    /// The `k`th loop from an item to itself, out of its side.
    fn self_loop(
        &self,
        item: usize,
        edge: usize,
        k: usize,
        rect: Rect,
        bands: &Bands,
        x: &[f32],
    ) -> Route {
        let f = self.f;
        let side = f.loop_side();
        let shape = match self.kind[item] {
            Kind::Node(n) => Some(self.g.nodes[n].shape),
            _ => None,
        };
        let mid = bands.mid(self.rank[item]);
        let q = (self.main_len[item] * 0.25).clamp(4., 12.);
        let (m0, c0) = f.mc(boundary(shape, rect, side, -q));
        let (m3, c3) = f.mc(boundary(shape, rect, side, q));
        let reach = LOOP + 8. * k as f32;
        let c1 = f.xy(m0 + (m0 - mid), c0 + reach);
        let c2 = f.xy(m3 + (m3 - mid), c3 + reach);
        let label_size = self.s.edge_label[edge];
        let label = (label_size != (0., 0.)).then(|| {
            let across = f.size(label_size).1;
            Rect::centred(
                f.xy(mid, x[item] + self.half[item] + reach * 0.75 + 4. + across / 2.),
                label_size,
            )
        });
        Route { start: f.xy(m0, c0), segs: vec![Seg::Cubic(c1, c2, f.xy(m3, c3))], label }
    }
}

/// An edge between two items in one rank (rare: ranks keep edges apart):
/// from the facing sides.
fn flat_route(lay: &Lay, e: &LevelEdge, rects: &[Rect]) -> Route {
    let (a, b) = (rects[e.from], rects[e.to]);
    let f = lay.f;
    let (ma, ca) = f.mc((a.cx(), a.cy()));
    let (mb, cb) = f.mc((b.cx(), b.cy()));
    let dir = if cb >= ca { 1. } else { -1. };
    let (sa, sb) = (ca + dir * lay.half[e.from], cb - dir * lay.half[e.to]);
    let mid = (sa + sb) / 2.;
    Route {
        start: f.xy(ma, sa),
        segs: vec![Seg::Cubic(f.xy(ma, mid), f.xy(mb, mid), f.xy(mb, sb))],
        label: None,
    }
}

/// How much of a node's side (either way from its middle) ports spread over.
fn port_share(shape: Shape) -> f32 {
    match shape {
        Shape::Rhombus => 0.4,
        Shape::Circle | Shape::DoubleCircle => 0.55,
        _ => 0.7,
    }
}

/// The point on a node's outline (a block's: its box) on `side`, `along`
/// from the side's middle.
fn boundary(shape: Option<Shape>, b: Rect, side: Side, along: f32) -> (f32, f32) {
    let vertical = matches!(side, Side::Top | Side::Bottom);
    let (half_along, half_out) = if vertical { (b.w / 2., b.h / 2.) } else { (b.h / 2., b.w / 2.) };
    let t = (along.abs() / half_along.max(1.)).min(1.);
    let out = match shape {
        Some(Shape::Rhombus) => half_out * (1. - t),
        Some(Shape::Circle | Shape::DoubleCircle) => half_out * (1. - t * t).max(0.).sqrt(),
        Some(Shape::Hexagon) if !vertical => half_out - 12. * t,
        Some(Shape::Stadium) if !vertical => {
            let r = half_along;
            (half_out - r) + (r * r - along * along).max(0.).sqrt()
        }
        _ => half_out,
    };
    let (cx, cy) = (b.cx(), b.cy());
    match side {
        Side::Top => (cx + along, cy - out),
        Side::Bottom => (cx + along, cy + out),
        Side::Left => (cx - out, cy + along),
        Side::Right => (cx + out, cy + along),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_follow_the_longest_path_and_survive_cycles() {
        assert_eq!(ranks(3, &[(0, 1, 1), (1, 2, 1), (0, 2, 1), (2, 0, 1)]), [0, 1, 2]);
        // Longer edges take more ranks.
        assert_eq!(ranks(2, &[(0, 1, 3)]), [0, 3]);
        // A source pointing far down comes down next to what it points to.
        assert_eq!(ranks(4, &[(0, 1, 1), (1, 2, 1), (3, 2, 1)]), [0, 1, 2, 1]);
    }

    #[test]
    fn wraps_long_labels_at_spaces() {
        let text = "one two three four five six seven eight nine ten";
        let wrapped = wrap(text, 500., 200.);
        assert!(wrapped.lines().count() >= 2);
        assert_eq!(wrapped.replace('\n', " "), text);
        assert_eq!(wrap("short", 50., 200.), "short");
    }

    #[test]
    fn routes_reverse_exactly() {
        let route = Route {
            start: (0., 0.),
            segs: vec![Seg::Line((0., 10.)), Seg::Cubic((0., 20.), (5., 20.), (5., 30.))],
            label: None,
        };
        let back = route.reversed();
        assert_eq!(back.start, (5., 30.));
        assert_eq!(back.segs.last().map(Seg::end), Some((0., 0.)));
        assert!(matches!(back.segs[0], Seg::Cubic((5., 20.), (0., 20.), (0., 10.))));
    }
}
