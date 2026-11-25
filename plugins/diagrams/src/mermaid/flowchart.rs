//! `flowchart` / `graph`: boxes and arrows, in layers.
//!
//! A first version, enough to draw the common case well: node shapes,
//! edges with labels (solid, dotted, thick), chains and `&`, subgraphs as
//! tinted groups, `classDef` / `class` / `:::` / `style` colors, and `click`
//! links. The layout is layered: ranks by longest path, order by
//! barycentres (a group's members kept together), then each node pulled
//! towards its neighbours. Edges that skip ranks don't yet route around
//! the nodes between (T-3vg4 takes this further).

use std::collections::HashMap;

use hal_sdk::{
    Color, VectorCircle, VectorHotspot, VectorPath, VectorRect, VectorScene, VectorShape,
    VectorText, Weight,
};

use super::statements;
use crate::diagram::{Diagram, Drawn, Measure, css_color, faded, look, token};

/// More than these is too much to lay out on the main thread, or to read.
/// A model can write a lot of edges in one line (`a & b & … --> c & d & …`
/// makes one for every pair), so they're counted as they're made.
const MAX_NODES: usize = 400;
const MAX_EDGES: usize = 1000;
const MAX_GROUPS: usize = 100;

pub fn draw(source: &str, m: &mut dyn Measure) -> Drawn {
    let graph = parse(source)?;
    if graph.nodes.is_empty() {
        return Err("There are no nodes to draw.".into());
    }
    Ok(Diagram { kind: "flowchart".into(), scene: layout(&graph, m) })
}

// ---- The graph ------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dir {
    Down,
    Up,
    Right,
    Left,
}

impl Dir {
    fn parse(word: &str) -> Option<Dir> {
        match word.to_ascii_uppercase().as_str() {
            "TD" | "TB" => Some(Dir::Down),
            "BT" => Some(Dir::Up),
            "LR" => Some(Dir::Right),
            "RL" => Some(Dir::Left),
            _ => None,
        }
    }

    /// Ranks run across the page (left to right or back).
    fn across(self) -> bool {
        matches!(self, Dir::Right | Dir::Left)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    Rect,
    Round,
    Stadium,
    Subroutine,
    Cylinder,
    Circle,
    Rhombus,
    Hexagon,
    Parallelogram,
    Flag,
}

#[derive(Clone, Debug, Default)]
struct Style {
    fill: Option<Color>,
    stroke: Option<Color>,
    color: Option<Color>,
    stroke_width: Option<f32>,
    dashed: bool,
}

impl Style {
    /// Add `fill:#f9f,stroke:#333,stroke-width:2px,color:#fff,stroke-dasharray:5 5`.
    fn apply(&mut self, text: &str) {
        for part in text.split(',') {
            let Some((key, value)) = part.split_once(':') else { continue };
            let value = value.trim();
            match key.trim() {
                "fill" => self.fill = css_color(value).or(self.fill.take()),
                "stroke" => self.stroke = css_color(value).or(self.stroke.take()),
                "color" => self.color = css_color(value).or(self.color.take()),
                "stroke-width" => {
                    self.stroke_width =
                        value.trim_end_matches("px").trim().parse().ok().or(self.stroke_width)
                }
                "stroke-dasharray" => self.dashed = !value.is_empty() && value != "0",
                _ => {}
            }
        }
    }

    /// `other` over this.
    fn and(&self, other: &Style) -> Style {
        Style {
            fill: other.fill.clone().or_else(|| self.fill.clone()),
            stroke: other.stroke.clone().or_else(|| self.stroke.clone()),
            color: other.color.clone().or_else(|| self.color.clone()),
            stroke_width: other.stroke_width.or(self.stroke_width),
            dashed: other.dashed || self.dashed,
        }
    }
}

#[derive(Debug)]
struct Node {
    label: String,
    shape: Shape,
    classes: Vec<String>,
    style: Style,
    /// From `click`: (action, tooltip).
    link: Option<(String, String)>,
    /// The innermost subgraph it was first seen in.
    group: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Line {
    Solid,
    Dotted,
    Thick,
    Invisible,
}

#[derive(Debug)]
struct Edge {
    from: usize,
    to: usize,
    label: String,
    line: Line,
    /// An arrowhead at the end.
    head: bool,
}

#[derive(Debug)]
struct Group {
    title: String,
    parent: Option<usize>,
}

#[derive(Debug)]
struct Graph {
    dir: Dir,
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    groups: Vec<Group>,
}

// ---- Parsing --------------------------------------------------------------------------

fn parse(source: &str) -> Result<Graph, String> {
    let mut lines = statements(source);
    let header = lines.next().unwrap_or_default();
    let dir = header.split_whitespace().nth(1).and_then(Dir::parse).unwrap_or(Dir::Down);
    let mut p = Parser {
        graph: Graph { dir, nodes: Vec::new(), edges: Vec::new(), groups: Vec::new() },
        ids: HashMap::new(),
        stack: Vec::new(),
        class_defs: HashMap::new(),
        too_big: false,
    };
    for line in lines {
        p.statement(line);
        if p.too_big || p.graph.nodes.len() > MAX_NODES {
            return Err(format!(
                "It's too big to draw: at most {MAX_NODES} nodes, {MAX_EDGES} links and \
                 {MAX_GROUPS} subgraphs."
            ));
        }
    }
    // Class styles go under each node's own `style`.
    let Parser { mut graph, class_defs, .. } = p;
    for node in &mut graph.nodes {
        let mut style = class_defs.get("default").cloned().unwrap_or_default();
        for class in &node.classes {
            if let Some(def) = class_defs.get(class) {
                style = style.and(def);
            }
        }
        node.style = style.and(&node.style);
    }
    Ok(graph)
}

struct Parser {
    graph: Graph,
    ids: HashMap<String, usize>,
    /// The subgraphs we're in, innermost last.
    stack: Vec<usize>,
    class_defs: HashMap<String, Style>,
    /// Past `MAX_EDGES` or `MAX_GROUPS`: stop.
    too_big: bool,
}

impl Parser {
    fn statement(&mut self, line: &str) {
        let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim();
        match word {
            "subgraph" => self.subgraph(rest),
            "end" if rest.is_empty() => {
                self.stack.pop();
            }
            "direction" | "linkStyle" | "accTitle" | "accDescr" => {}
            "classDef" => {
                let (names, style) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                for name in names.split(',') {
                    self.class_defs.entry(name.trim().to_owned()).or_default().apply(style);
                }
            }
            "class" => {
                let (ids, class) = rest.rsplit_once(char::is_whitespace).unwrap_or((rest, ""));
                for id in ids.split(',') {
                    let ix = self.node(id.trim());
                    self.graph.nodes[ix].classes.push(class.trim().to_owned());
                }
            }
            "style" => {
                let (id, style) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                let ix = self.node(id);
                self.graph.nodes[ix].style.apply(style);
            }
            "click" => self.click(rest),
            _ => self.chain(line),
        }
    }

    /// `subgraph id [Title]`, `subgraph id["Title"]` or `subgraph Some title`.
    fn subgraph(&mut self, rest: &str) {
        let title = match rest.find('[') {
            Some(open) => unquote(rest[open + 1..].trim_end().trim_end_matches(']')),
            None => unquote(rest),
        };
        if self.graph.groups.len() >= MAX_GROUPS {
            self.too_big = true;
            return;
        }
        self.graph.groups.push(Group { title, parent: self.stack.last().copied() });
        self.stack.push(self.graph.groups.len() - 1);
    }

    /// `click id href "url" "tooltip"`, `click id "url"`, `click id call f()`.
    fn click(&mut self, rest: &str) {
        let (id, rest) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let rest = rest.trim();
        let rest = rest.strip_prefix("href").map(str::trim).unwrap_or(rest);
        let quoted: Vec<&str> = rest.split('"').skip(1).step_by(2).collect();
        let (target, tooltip) = match quoted.as_slice() {
            [url, tip, ..] => (*url, tip.to_string()),
            [url] => (*url, String::new()),
            [] => ("", String::new()),
        };
        // Only what the app opens itself (its references, web pages) goes as
        // it was written. Anything else, a callback included, comes back to
        // us as "node:<id>", so a diagram can't reach the plugin's own actions.
        let opens =
            ["http://", "https://", "thread:", "file:/"].iter().any(|p| target.starts_with(p))
                && !target.starts_with("file://");
        let action = if opens { target.to_owned() } else { format!("node:{id}") };
        let ix = self.node(id);
        self.graph.nodes[ix].link = Some((action, tooltip));
    }

    /// `A --> B & C -- text --> D`.
    fn chain(&mut self, line: &str) {
        let mut s = Scan { text: line, at: 0 };
        let mut left = self.nodes(&mut s);
        if left.is_empty() {
            return;
        }
        loop {
            s.skip_space();
            let Some((line_kind, head, label)) = s.edge() else { break };
            let right = self.nodes(&mut s);
            if right.is_empty() {
                break;
            }
            if self.graph.edges.len() + left.len() * right.len() > MAX_EDGES {
                self.too_big = true;
                return;
            }
            for &from in &left {
                for &to in &right {
                    self.graph.edges.push(Edge {
                        from,
                        to,
                        label: label.clone(),
                        line: line_kind,
                        head,
                    });
                }
            }
            left = right;
        }
    }

    /// `A`, `A[text] & B(text):::cls`.
    fn nodes(&mut self, s: &mut Scan) -> Vec<usize> {
        let mut out = Vec::new();
        loop {
            s.skip_space();
            let Some(id) = s.id() else { break };
            let shaped = s.shape();
            let class = s.class();
            let ix = self.node(&id);
            let node = &mut self.graph.nodes[ix];
            if let Some((shape, label)) = shaped {
                node.shape = shape;
                node.label = label;
            }
            node.classes.extend(class);
            out.push(ix);
            s.skip_space();
            if !s.eat("&") {
                break;
            }
        }
        out
    }

    /// The node `id`, made if it's new.
    fn node(&mut self, id: &str) -> usize {
        if let Some(&ix) = self.ids.get(id) {
            return ix;
        }
        self.graph.nodes.push(Node {
            label: id.to_owned(),
            shape: Shape::Rect,
            classes: Vec::new(),
            style: Style::default(),
            link: None,
            group: self.stack.last().copied(),
        });
        self.ids.insert(id.to_owned(), self.graph.nodes.len() - 1);
        self.graph.nodes.len() - 1
    }
}

/// A cursor over a statement.
struct Scan<'a> {
    text: &'a str,
    at: usize,
}

impl Scan<'_> {
    fn rest(&self) -> &str {
        &self.text[self.at..]
    }

    fn skip_space(&mut self) {
        let rest = self.rest();
        self.at += rest.len() - rest.trim_start().len();
    }

    fn eat(&mut self, s: &str) -> bool {
        let ok = self.rest().starts_with(s);
        if ok {
            self.at += s.len();
        }
        ok
    }

    fn id(&mut self) -> Option<String> {
        let len: usize = self
            .rest()
            .chars()
            .take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '$'))
            .map(char::len_utf8)
            .sum();
        // An id doesn't run into an edge (`A-->B`, `A---B`, `A-.->B`).
        let id = &self.rest()[..len];
        let cut = ["--", "-.", "=="].iter().filter_map(|op| id.find(op)).min().unwrap_or(len);
        let id = id[..cut].trim_end_matches(['-', '.']).to_owned();
        if id.is_empty() {
            return None;
        }
        self.at += id.len();
        Some(id)
    }

    /// A node's shape and label: `[text]`, `(text)`, `{text}` and the rest.
    fn shape(&mut self) -> Option<(Shape, String)> {
        const SHAPES: [(&str, &[&str], Shape); 13] = [
            ("([", &["])"], Shape::Stadium),
            ("[[", &["]]"], Shape::Subroutine),
            ("[(", &[")]"], Shape::Cylinder),
            ("(((", &[")))"], Shape::Circle),
            ("((", &["))"], Shape::Circle),
            ("{{", &["}}"], Shape::Hexagon),
            ("[/", &["/]", "\\]"], Shape::Parallelogram),
            ("[\\", &["\\]", "/]"], Shape::Parallelogram),
            (">", &["]"], Shape::Flag),
            ("[", &["]"], Shape::Rect),
            ("(", &[")"], Shape::Round),
            ("{", &["}"], Shape::Rhombus),
            ("@{", &["}"], Shape::Rect),
        ];
        let (open, closes, shape) =
            SHAPES.iter().find(|(open, ..)| self.rest().starts_with(open))?;
        let body_start = self.at + open.len();
        let body = &self.text[body_start..];
        // A quoted label may hold the closing characters.
        let (label, after) = if let Some(quoted) = body.trim_start().strip_prefix('"') {
            let end = quoted.find('"')?;
            let consumed = body.len() - quoted.len() + end + 1;
            let after = &body[consumed..];
            let close = closes.iter().find(|c| after.trim_start().starts_with(*c))?;
            let skip = after.len() - after.trim_start().len() + close.len();
            (quoted[..end].to_owned(), body_start + consumed + skip)
        } else {
            let (end, close) = closes
                .iter()
                .filter_map(|c| body.find(c).map(|at| (at, *c)))
                .min_by_key(|(at, _)| *at)?;
            (body[..end].to_owned(), body_start + end + close.len())
        };
        self.at = after;
        Some((*shape, clean_label(&label)))
    }

    fn class(&mut self) -> Option<String> {
        if !self.eat(":::") {
            return None;
        }
        let len: usize = self
            .rest()
            .chars()
            .take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
            .map(char::len_utf8)
            .sum();
        let class = self.rest()[..len].to_owned();
        self.at += len;
        Some(class)
    }

    /// An edge: `-->`, `---`, `-.->`, `==>`, `~~~`, `<-->`, `--o`, `--x`,
    /// with a `|label|` after it, or written in it (`-- text -->`).
    fn edge(&mut self) -> Option<(Line, bool, String)> {
        let rest = self.rest();
        let op_len: usize = rest
            .chars()
            .enumerate()
            .take_while(|&(i, c)| {
                matches!(c, '-' | '=' | '.' | '~') || (i == 0 && c == '<') || (i > 0 && c == '>')
            })
            .map(|(_, c)| c.len_utf8())
            .sum();
        let mut op = rest[..op_len].to_owned();
        // An end marker: `--o`, `--x` (drawn as an arrow).
        let after = &rest[op_len..];
        let tip = op_len >= 2 && !op.ends_with('>') && after.starts_with(['o', 'x']);
        if op.trim_start_matches('<').len() < 2 {
            return None;
        }
        self.at += op_len + usize::from(tip);
        let mut label = String::new();
        // `-- text -->`: the text runs to the rest of the arrow.
        if matches!(op.as_str(), "--" | "==" | "-.") && self.rest().starts_with(' ') {
            let rest = self.rest();
            let ends = ["-->", "---", "==>", "===", ".->", ".-", "--x", "--o"];
            if let Some((at, end)) = ends
                .iter()
                .filter_map(|e| rest.find(e).map(|at| (at, *e)))
                .min_by_key(|(at, _)| *at)
            {
                label = rest[..at].trim().to_owned();
                op = end.to_owned();
                self.at += at + end.len();
            }
        }
        self.skip_space();
        if self.eat("|") {
            let rest = self.rest();
            let end = rest.find('|').unwrap_or(rest.len());
            label = rest[..end].to_owned();
            self.at += (end + 1).min(rest.len());
        }
        let line = if op.contains('~') {
            Line::Invisible
        } else if op.contains('.') {
            Line::Dotted
        } else if op.contains('=') {
            Line::Thick
        } else {
            Line::Solid
        };
        let head = tip || op.ends_with('>');
        Some((line, head, clean_label(&unquote(&label))))
    }
}

fn unquote(text: &str) -> String {
    let t = text.trim();
    t.strip_prefix('"').and_then(|t| t.strip_suffix('"')).unwrap_or(t).to_owned()
}

/// A label as it reads: `<br>` breaks the line, markdown marks and a few
/// HTML entities go.
fn clean_label(text: &str) -> String {
    let mut out = unquote(text);
    for br in ["<br/>", "<br />", "<br>", "\\n"] {
        out = out.replace(br, "\n");
    }
    for mark in ["**", "__", "`"] {
        out = out.replace(mark, "");
    }
    out =
        out.replace("#quot;", "\"").replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">");
    out.lines().map(str::trim).collect::<Vec<_>>().join("\n")
}

// ---- Layout ---------------------------------------------------------------------------

/// Space between ranks, and between nodes in a rank.
const RANK_GAP: f32 = 56.;
const NODE_GAP: f32 = 28.;
/// Around a group's members, and above them for its title.
const GROUP_PAD: f32 = 14.;
const GROUP_TITLE: f32 = 22.;
const PAD: (f32, f32) = (16., 9.);
const MIN_H: f32 = 36.;

/// A box, x/y its top left.
#[derive(Clone, Copy, Debug, Default)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Rect {
    fn cx(&self) -> f32 {
        self.x + self.w / 2.
    }
    fn cy(&self) -> f32 {
        self.y + self.h / 2.
    }
    fn union(self, o: Rect) -> Rect {
        let (x0, y0) = (self.x.min(o.x), self.y.min(o.y));
        let (x1, y1) = ((self.x + self.w).max(o.x + o.w), (self.y + self.h).max(o.y + o.h));
        Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
    }
}

fn layout(g: &Graph, m: &mut dyn Measure) -> VectorScene {
    let n = g.nodes.len();
    // Sizes: the label plus padding, by shape.
    let labels = m.measure(
        &g.nodes
            .iter()
            .map(|n| hal_sdk::TextMeasure::new(n.label.clone(), look::TEXT_SIZE))
            .collect::<Vec<_>>(),
    );
    let size: Vec<(f32, f32)> = g
        .nodes
        .iter()
        .zip(&labels)
        .map(|(node, &(tw, th))| {
            let (w, h) = (tw + PAD.0 * 2., (th + PAD.1 * 2.).max(MIN_H));
            match node.shape {
                Shape::Circle => (w.max(h), w.max(h)),
                Shape::Rhombus => (tw * 1.25 + 44., (th * 1.25 + 30.).max(w * 0.45)),
                Shape::Hexagon | Shape::Parallelogram | Shape::Flag => (w + 24., h),
                Shape::Cylinder => (w, h + 10.),
                _ => (w, h),
            }
        })
        .collect();
    let across = g.dir.across();
    // Along the ranks (main) and across them (cross).
    let main_len = |i: usize| if across { size[i].0 } else { size[i].1 };
    let cross_len = |i: usize| if across { size[i].1 } else { size[i].0 };

    let rank = ranks(g);
    let ranks_n = rank.iter().max().map_or(0, |r| r + 1);
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); ranks_n];
    for i in 0..n {
        layers[rank[i]].push(i);
    }
    // Each node's neighbours, built once: the sweeps below ask often.
    let mut adjacent: Vec<Vec<usize>> = vec![Vec::new(); n];
    for e in g.edges.iter().filter(|e| e.from != e.to) {
        adjacent[e.from].push(e.to);
        adjacent[e.to].push(e.from);
    }
    order(g, &mut layers, &rank, &adjacent);

    // Cross positions (centres).
    let gap_between = |a: usize, b: usize| {
        if g.nodes[a].group == g.nodes[b].group { NODE_GAP } else { NODE_GAP + GROUP_PAD * 2. }
    };
    let mut cross = vec![0f32; n];
    for layer in &layers {
        let mut at = 0.;
        for (k, &i) in layer.iter().enumerate() {
            if k > 0 {
                at += gap_between(layer[k - 1], i);
            }
            cross[i] = at + cross_len(i) / 2.;
            at += cross_len(i);
        }
        let shift = at / 2.;
        for &i in layer {
            cross[i] -= shift;
        }
    }
    // Pull each node towards its neighbours, keeping order and gaps.
    let neighbours = &adjacent;
    for _ in 0..6 {
        for layer in &layers {
            let want: Vec<f32> = layer
                .iter()
                .map(|&i| {
                    let ns = &neighbours[i];
                    if ns.is_empty() {
                        cross[i]
                    } else {
                        ns.iter().map(|&j| cross[j]).sum::<f32>() / ns.len() as f32
                    }
                })
                .collect();
            let mut placed = want.clone();
            for k in 1..layer.len() {
                let min = placed[k - 1]
                    + (cross_len(layer[k - 1]) + cross_len(layer[k])) / 2.
                    + gap_between(layer[k - 1], layer[k]);
                placed[k] = placed[k].max(min);
            }
            // Pushing right moved the rank off where it wants to be: centre it.
            let drift = placed.iter().zip(&want).map(|(p, w)| p - w).sum::<f32>()
                / layer.len().max(1) as f32;
            for (k, &i) in layer.iter().enumerate() {
                cross[i] = placed[k] - drift;
            }
        }
    }

    // Main positions: each rank as deep as its deepest node, with room for
    // the labels on the edges leaving it.
    let mut gaps = vec![RANK_GAP; ranks_n];
    let edge_labels = m.measure(
        &g.edges
            .iter()
            .map(|e| hal_sdk::TextMeasure::new(e.label.clone(), look::SMALL_SIZE))
            .collect::<Vec<_>>(),
    );
    for (e, &(lw, lh)) in g.edges.iter().zip(&edge_labels) {
        if e.label.is_empty() || rank[e.to] != rank[e.from] + 1 {
            continue;
        }
        let need = if across { lw } else { lh } + 28.;
        gaps[rank[e.from]] = gaps[rank[e.from]].max(need);
    }
    let mut main = vec![0f32; n];
    let mut at = 0.;
    for (r, layer) in layers.iter().enumerate() {
        let depth = layer.iter().map(|&i| main_len(i)).fold(0., f32::max);
        for &i in layer {
            main[i] = at + depth / 2.;
        }
        at += depth + gaps[r];
    }

    // Into x, y.
    let flip = matches!(g.dir, Dir::Up | Dir::Left);
    let mut boxes: Vec<Rect> = (0..n)
        .map(|i| {
            let mn = if flip { -main[i] } else { main[i] };
            let (cx, cy) = if across { (mn, cross[i]) } else { (cross[i], mn) };
            Rect { x: cx - size[i].0 / 2., y: cy - size[i].1 / 2., w: size[i].0, h: size[i].1 }
        })
        .collect();

    // Groups: around their members and their subgroups, innermost first.
    let mut group_box: Vec<Option<Rect>> = vec![None; g.groups.len()];
    let depth_of = |mut gi: usize| {
        let mut d = 0;
        while let Some(p) = g.groups[gi].parent {
            d += 1;
            gi = p;
        }
        d
    };
    let mut by_depth: Vec<usize> = (0..g.groups.len()).collect();
    by_depth.sort_by_key(|&gi| std::cmp::Reverse(depth_of(gi)));
    for &gi in &by_depth {
        let mut bound: Option<Rect> = None;
        for (i, node) in g.nodes.iter().enumerate() {
            if node.group == Some(gi) {
                bound = Some(bound.map_or(boxes[i], |b| b.union(boxes[i])));
            }
        }
        for (ci, child) in g.groups.iter().enumerate() {
            if child.parent == Some(gi)
                && let Some(cb) = group_box[ci]
            {
                bound = Some(bound.map_or(cb, |b| b.union(cb)));
            }
        }
        group_box[gi] = bound.map(|b| Rect {
            x: b.x - GROUP_PAD,
            y: b.y - GROUP_PAD - GROUP_TITLE,
            w: b.w + GROUP_PAD * 2.,
            h: b.h + GROUP_PAD * 2. + GROUP_TITLE,
        });
    }

    // Edges, in px before the shift.
    let routes: Vec<Option<[(f32, f32); 4]>> =
        g.edges.iter().map(|e| route(e, &boxes, &rank, across, flip)).collect();

    // Everything's extent, then shift it to the margin.
    let mut extent = boxes.iter().copied().reduce(Rect::union).unwrap_or_default();
    for b in group_box.iter().flatten() {
        extent = extent.union(*b);
    }
    let mut label_boxes = Vec::new();
    for ((e, route), &(lw, lh)) in g.edges.iter().zip(&routes).zip(&edge_labels) {
        let Some(r) = route else {
            label_boxes.push(None);
            continue;
        };
        if e.label.is_empty() || e.line == Line::Invisible {
            label_boxes.push(None);
            continue;
        }
        let mid = cubic_mid(r);
        let b = Rect { x: mid.0 - lw / 2. - 4., y: mid.1 - lh / 2. - 1., w: lw + 8., h: lh + 2. };
        extent = extent.union(b);
        label_boxes.push(Some(b));
    }
    let (dx, dy) = (look::MARGIN - extent.x, look::MARGIN - extent.y);
    let at = |(x, y): (f32, f32)| (x + dx, y + dy);
    let moved = |b: Rect| Rect { x: b.x + dx, y: b.y + dy, ..b };
    for b in &mut boxes {
        *b = moved(*b);
    }

    let mut scene =
        VectorScene::new(extent.w + look::MARGIN * 2., extent.h + look::MARGIN * 2.).contain();
    // Groups, outermost first, under everything.
    for &gi in by_depth.iter().rev() {
        let Some(b) = group_box[gi].map(moved) else { continue };
        scene = scene
            .shape(
                VectorRect::new(b.x, b.y, b.w, b.h)
                    .radius(look::RADIUS + 2.)
                    .fill(faded("text", 0.035))
                    .stroke(look::GROUP_STROKE, look::STROKE),
            )
            .shape(
                VectorText::new(
                    b.x + 10.,
                    b.y + GROUP_TITLE / 2. + 4.,
                    g.groups[gi].title.clone(),
                    look::SMALL_SIZE,
                )
                .color(look::TEXT_MUTED)
                .weight(Weight::Semibold),
            );
    }
    // Edges under the nodes, so they stop at their edges.
    for (e, route) in g.edges.iter().zip(&routes) {
        let Some([p0, c1, c2, p3]) = route.map(|r| r.map(at)) else { continue };
        if e.line == Line::Invisible {
            continue;
        }
        let width = if e.line == Line::Thick { 2.5 } else { look::EDGE_WIDTH };
        let mut path = VectorPath::new(p0).cubic_to(c1, c2, p3).stroke(look::EDGE, width);
        if e.line == Line::Dotted {
            path = path.dashed(4., 3.);
        }
        if e.head {
            path = path.arrow();
        }
        scene = scene.shape(path);
    }
    for (e, b) in g.edges.iter().zip(&label_boxes) {
        let Some(b) = b.map(moved) else { continue };
        scene =
            scene.shape(VectorRect::new(b.x, b.y, b.w, b.h).radius(4.).fill(look::LABEL_BG)).shape(
                VectorText::new(b.cx(), b.cy(), e.label.clone(), look::SMALL_SIZE)
                    .color(look::TEXT_MUTED)
                    .center(),
            );
    }
    for (node, b) in g.nodes.iter().zip(&boxes) {
        for shape in node_shapes(node, *b) {
            scene = scene.shape(shape);
        }
    }
    // Hotspots last: on top.
    for (node, b) in g.nodes.iter().zip(&boxes) {
        if let Some((action, tooltip)) = &node.link {
            let tip = if tooltip.is_empty() && !action.starts_with("node:") {
                action.clone()
            } else {
                tooltip.clone()
            };
            scene = scene.shape(
                VectorHotspot::new(b.x, b.y, b.w, b.h, action.clone())
                    .radius(look::RADIUS)
                    .tooltip(tip),
            );
        }
    }
    scene
}

/// Each node's rank: the longest path to it from a node nothing points to,
/// with the edges that close a cycle left out.
fn ranks(g: &Graph) -> Vec<usize> {
    let n = g.nodes.len();
    let mut out_edges: Vec<Vec<usize>> = vec![Vec::new(); n];
    for e in &g.edges {
        if e.from != e.to {
            out_edges[e.from].push(e.to);
        }
    }
    // Depth-first, in the order nodes were written: an edge to a node on
    // the stack is a back edge.
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        New,
        Open,
        Done,
    }
    let mut mark = vec![Mark::New; n];
    let mut forward: Vec<Vec<usize>> = vec![Vec::new(); n];
    for start in 0..n {
        if mark[start] != Mark::New {
            continue;
        }
        let mut stack = vec![(start, 0usize)];
        mark[start] = Mark::Open;
        while let Some(&mut (v, ref mut next)) = stack.last_mut() {
            if let Some(&w) = out_edges[v].get(*next) {
                *next += 1;
                match mark[w] {
                    Mark::New => {
                        forward[v].push(w);
                        mark[w] = Mark::Open;
                        stack.push((w, 0));
                    }
                    Mark::Done => forward[v].push(w),
                    Mark::Open => {}
                }
            } else {
                mark[v] = Mark::Done;
                stack.pop();
            }
        }
    }
    // Longest path over the forward edges, in topological order.
    let mut indegree = vec![0usize; n];
    for ws in &forward {
        for &w in ws {
            indegree[w] += 1;
        }
    }
    let mut rank = vec![0usize; n];
    let mut ready: Vec<usize> = (0..n).filter(|&v| indegree[v] == 0).rev().collect();
    while let Some(v) = ready.pop() {
        for &w in &forward[v] {
            rank[w] = rank[w].max(rank[v] + 1);
            indegree[w] -= 1;
            if indegree[w] == 0 {
                ready.push(w);
            }
        }
    }
    rank
}

/// Order each rank to cross fewer edges: sweeps down and up by barycentre,
/// each group's members kept together.
fn order(g: &Graph, layers: &mut [Vec<usize>], rank: &[usize], adjacent: &[Vec<usize>]) {
    let n = g.nodes.len();
    let mut pos = vec![0f32; n];
    let set_pos = |layers: &[Vec<usize>], pos: &mut Vec<f32>| {
        for layer in layers {
            for (k, &i) in layer.iter().enumerate() {
                pos[i] = k as f32;
            }
        }
    };
    set_pos(layers, &mut pos);
    for sweep in 0..8 {
        let down = sweep % 2 == 0;
        let indices: Vec<usize> = if down {
            (1..layers.len()).collect()
        } else {
            (0..layers.len().saturating_sub(1)).rev().collect()
        };
        for r in indices {
            let bary = |i: usize| {
                let (sum, count) = adjacent[i]
                    .iter()
                    .filter(|&&other| if down { rank[other] < r } else { rank[other] > r })
                    .fold((0f32, 0usize), |(sum, count), &other| (sum + pos[other], count + 1));
                if count == 0 { pos[i] } else { sum / count as f32 }
            };
            let own: HashMap<usize, f32> = layers[r].iter().map(|&i| (i, bary(i))).collect();
            // A group sorts by its members' average, so they stay together.
            let mut group_sum: HashMap<usize, (f32, usize)> = HashMap::new();
            for &i in &layers[r] {
                if let Some(gi) = g.nodes[i].group {
                    let e = group_sum.entry(gi).or_default();
                    e.0 += own[&i];
                    e.1 += 1;
                }
            }
            let key = |i: usize| {
                let group =
                    g.nodes[i].group.and_then(|gi| group_sum.get(&gi)).map(|(s, c)| s / *c as f32);
                (group.unwrap_or(own[&i]), g.nodes[i].group.map_or(-1, |gi| gi as i64), own[&i])
            };
            layers[r].sort_by(|&a, &b| {
                let (ka, kb) = (key(a), key(b));
                ka.0.total_cmp(&kb.0).then(ka.1.cmp(&kb.1)).then(ka.2.total_cmp(&kb.2))
            });
            set_pos(layers, &mut pos);
        }
    }
}

/// An edge's curve: from the side of `from` facing `to`, to the side of `to`
/// facing back. None for a node's edge to itself.
fn route(
    e: &Edge,
    boxes: &[Rect],
    rank: &[usize],
    across: bool,
    flip: bool,
) -> Option<[(f32, f32); 4]> {
    if e.from == e.to {
        return None;
    }
    let (a, b) = (boxes[e.from], boxes[e.to]);
    if rank[e.from] == rank[e.to] {
        // Side by side: from the facing sides, across.
        return Some(if across {
            let (sy, ty) = if b.cy() > a.cy() { (a.y + a.h, b.y) } else { (a.y, b.y + b.h) };
            let d = (ty - sy) / 2.;
            [(a.cx(), sy), (a.cx(), sy + d), (b.cx(), ty - d), (b.cx(), ty)]
        } else {
            let (sx, tx) = if b.cx() > a.cx() { (a.x + a.w, b.x) } else { (a.x, b.x + b.w) };
            let d = (tx - sx) / 2.;
            [(sx, a.cy()), (sx + d, a.cy()), (tx - d, b.cy()), (tx, b.cy())]
        });
    }
    // Down the ranks (or back up them, for an edge closing a cycle).
    let forward = (rank[e.to] > rank[e.from]) != flip;
    Some(if across {
        let (sx, tx) = if forward { (a.x + a.w, b.x) } else { (a.x, b.x + b.w) };
        let d = (tx - sx) / 2.;
        [(sx, a.cy()), (sx + d, a.cy()), (tx - d, b.cy()), (tx, b.cy())]
    } else {
        let (sy, ty) = if forward { (a.y + a.h, b.y) } else { (a.y, b.y + b.h) };
        let d = (ty - sy) / 2.;
        [(a.cx(), sy), (a.cx(), sy + d), (b.cx(), ty - d), (b.cx(), ty)]
    })
}

fn cubic_mid([p0, c1, c2, p3]: &[(f32, f32); 4]) -> (f32, f32) {
    ((p0.0 + 3. * c1.0 + 3. * c2.0 + p3.0) / 8., (p0.1 + 3. * c1.1 + 3. * c2.1 + p3.1) / 8.)
}

/// A node's outline and label.
fn node_shapes(node: &Node, b: Rect) -> Vec<VectorShape> {
    let fill = node.style.fill.clone().unwrap_or_else(|| token(look::NODE_FILL));
    let stroke = node.style.stroke.clone().unwrap_or_else(|| token(look::NODE_STROKE));
    let width = node.style.stroke_width.unwrap_or(look::STROKE);
    let paint = |p: VectorPath| {
        let p = p.close().fill(fill.clone()).stroke(stroke.clone(), width);
        if node.style.dashed { p.dashed(5., 4.) } else { p }
    };
    let rect = |radius: f32| {
        let r = VectorRect::new(b.x, b.y, b.w, b.h)
            .radius(radius)
            .fill(fill.clone())
            .stroke(stroke.clone(), width);
        if node.style.dashed { r.dashed(5., 4.) } else { r }
    };
    let (x0, y0, x1, y1) = (b.x, b.y, b.x + b.w, b.y + b.h);
    let mut out: Vec<VectorShape> = match node.shape {
        Shape::Rect => vec![rect(4.).into()],
        Shape::Round => vec![rect(12.).into()],
        Shape::Stadium => vec![rect(b.h / 2.).into()],
        Shape::Subroutine => vec![
            rect(3.).into(),
            VectorPath::new((x0 + 7., y0))
                .line_to((x0 + 7., y1))
                .stroke(stroke.clone(), width)
                .into(),
            VectorPath::new((x1 - 7., y0))
                .line_to((x1 - 7., y1))
                .stroke(stroke.clone(), width)
                .into(),
        ],
        Shape::Cylinder => {
            let lip = 7.;
            vec![
                rect(6.).into(),
                VectorPath::new((x0, y0 + lip))
                    .cubic_to((x0, y0 + lip * 2.), (x1, y0 + lip * 2.), (x1, y0 + lip))
                    .stroke(stroke.clone(), width)
                    .into(),
            ]
        }
        Shape::Circle => {
            let mut c = VectorCircle::new(b.cx(), b.cy(), b.w / 2.)
                .fill(fill.clone())
                .stroke(stroke.clone(), width);
            if node.style.dashed {
                c = c.dashed(5., 4.);
            }
            vec![c.into()]
        }
        Shape::Rhombus => {
            vec![
                paint(VectorPath::polyline([
                    (b.cx(), y0),
                    (x1, b.cy()),
                    (b.cx(), y1),
                    (x0, b.cy()),
                ]))
                .into(),
            ]
        }
        Shape::Hexagon => {
            let i = 12.;
            vec![
                paint(VectorPath::polyline([
                    (x0 + i, y0),
                    (x1 - i, y0),
                    (x1, b.cy()),
                    (x1 - i, y1),
                    (x0 + i, y1),
                    (x0, b.cy()),
                ]))
                .into(),
            ]
        }
        Shape::Parallelogram => {
            let k = 12.;
            vec![
                paint(VectorPath::polyline([(x0 + k, y0), (x1, y0), (x1 - k, y1), (x0, y1)]))
                    .into(),
            ]
        }
        Shape::Flag => {
            vec![
                paint(VectorPath::polyline([
                    (x0, y0),
                    (x1, y0),
                    (x1, y1),
                    (x0, y1),
                    (x0 + 12., b.cy()),
                ]))
                .into(),
            ]
        }
    };
    let color = node.style.color.clone().unwrap_or_else(|| token(look::TEXT));
    let y = if node.shape == Shape::Cylinder { b.cy() + 4. } else { b.cy() };
    out.push(
        VectorText::new(b.cx(), y, node.label.clone(), look::TEXT_SIZE)
            .color(color)
            .center()
            .into(),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagram::Estimate;

    fn graph(src: &str) -> Graph {
        parse(src).unwrap()
    }

    fn labels(g: &Graph) -> Vec<&str> {
        g.nodes.iter().map(|n| n.label.as_str()).collect()
    }

    #[test]
    fn parses_nodes_shapes_and_chains() {
        let g = graph(
            "flowchart LR\n  A[Start] --> B(Round) --> C{Choice?}\n  C -->|yes| D([Done])\n  C -- no --> E[(DB)]",
        );
        assert_eq!(g.dir, Dir::Right);
        assert_eq!(labels(&g), ["Start", "Round", "Choice?", "Done", "DB"]);
        let shapes: Vec<Shape> = g.nodes.iter().map(|n| n.shape).collect();
        assert_eq!(
            shapes,
            [Shape::Rect, Shape::Round, Shape::Rhombus, Shape::Stadium, Shape::Cylinder]
        );
        let edges: Vec<(usize, usize, &str)> =
            g.edges.iter().map(|e| (e.from, e.to, e.label.as_str())).collect();
        assert_eq!(edges, [(0, 1, ""), (1, 2, ""), (2, 3, "yes"), (2, 4, "no")]);
    }

    #[test]
    fn parses_edge_kinds_without_spaces() {
        let g = graph("graph TD\nA-->B\nB-.->C\nC==>D\nD---E\nE~~~F\nF<-->G\nG--xH");
        let kinds: Vec<(Line, bool)> = g.edges.iter().map(|e| (e.line, e.head)).collect();
        assert_eq!(
            kinds,
            [
                (Line::Solid, true),
                (Line::Dotted, true),
                (Line::Thick, true),
                (Line::Solid, false),
                (Line::Invisible, false),
                (Line::Solid, true),
                (Line::Solid, true),
            ]
        );
        assert_eq!(labels(&g), ["A", "B", "C", "D", "E", "F", "G", "H"]);
    }

    #[test]
    fn ampersands_join_every_pair() {
        let g = graph("graph TD\nA & B --> C & D");
        assert_eq!(g.edges.len(), 4);
    }

    #[test]
    fn quoted_labels_keep_brackets_and_break_lines() {
        let g = graph("graph TD\nA[\"upload.ts [chunked]<br>acceptUpload\"] --> B");
        assert_eq!(g.nodes[0].label, "upload.ts [chunked]\nacceptUpload");
    }

    #[test]
    fn subgraphs_classes_styles_and_clicks() {
        let g = graph(
            "flowchart TB\n\
             subgraph run [Run side]\n  A --> B\n  subgraph inner\n    C\n  end\nend\n\
             B --> D:::hot\n\
             classDef hot fill:#f96,stroke:#333\n\
             style A color:#fff\n\
             click A href \"file:/tmp/run.ts\" \"Open run.ts\"\n\
             click D call go()",
        );
        assert_eq!(g.groups.len(), 2);
        assert_eq!(g.groups[0].title, "Run side");
        assert_eq!(g.groups[1].parent, Some(0));
        assert_eq!(g.nodes[0].group, Some(0));
        assert_eq!(g.nodes[2].group, Some(1));
        assert_eq!(g.nodes[3].group, None);
        assert!(matches!(g.nodes[3].style.fill, Some(Color::Rgba(0xff9966ff))));
        assert!(matches!(g.nodes[0].style.color, Some(Color::Rgba(0xffffffff))));
        assert_eq!(g.nodes[0].link, Some(("file:/tmp/run.ts".into(), "Open run.ts".into())));
        // What the app doesn't open comes back to us as the node, never as
        // one of the plugin's own actions.
        let other = graph("graph TD\nA\nclick A \"expand:00ff\"");
        assert_eq!(other.nodes[0].link, Some(("node:A".into(), String::new())));
        assert_eq!(g.nodes[3].link, Some(("node:D".into(), String::new())));
    }

    #[test]
    fn ranks_follow_the_longest_path_and_survive_cycles() {
        let g = graph("graph TD\nA --> B --> C\nA --> C\nC --> A");
        assert_eq!(ranks(&g), [0, 1, 2]);
    }

    #[test]
    fn lays_out_down_the_page_without_overlaps() {
        let src = "flowchart TD\nA[One] --> B[Two] & C[Three] & D[Four]\nB --> E\nC --> E\nD --> E";
        let scene = draw(src, &mut Estimate).unwrap().scene;
        assert!(scene.width > 0. && scene.height > 0.);
        let g = graph(src);
        let rects: Vec<&VectorRect> = scene
            .shapes
            .iter()
            .filter_map(|s| match s {
                VectorShape::Rect(r) => Some(r),
                _ => None,
            })
            .collect();
        assert_eq!(rects.len(), g.nodes.len());
        // A over B, C, D over E; and B, C, D side by side, apart.
        let (a, b, c, d, e) = (rects[0], rects[1], rects[2], rects[3], rects[4]);
        assert!(a.y + a.h < b.y && b.y + b.h < e.y);
        let mut row = [b, c, d];
        row.sort_by(|p, q| p.x.total_cmp(&q.x));
        assert!(row[0].x + row[0].w < row[1].x && row[1].x + row[1].w < row[2].x);
        // Everything is inside the scene.
        for r in rects {
            assert!(
                r.x >= 0. && r.y >= 0. && r.x + r.w <= scene.width && r.y + r.h <= scene.height
            );
        }
    }

    #[test]
    fn clicks_become_hotspots_on_top() {
        let scene = draw("graph LR\nA --> B\nclick B \"https://example.com\"", &mut Estimate)
            .unwrap()
            .scene;
        let last = scene.shapes.last().unwrap();
        assert!(matches!(last, VectorShape::Hotspot(h) if h.action == "https://example.com"));
    }

    #[test]
    fn nothing_to_draw_says_so() {
        assert!(draw("graph TD", &mut Estimate).is_err());
    }

    #[test]
    fn too_big_says_so_instead_of_laying_out() {
        // 200 × 200 links from one line.
        let side = |p: &str| (0..200).map(|i| format!("{p}{i}")).collect::<Vec<_>>().join(" & ");
        let bomb = format!("graph TD\n{} --> {}", side("a"), side("b"));
        let err = draw(&bomb, &mut Estimate).err().unwrap();
        assert!(err.contains("too big"), "{err}");
        let groups =
            (0..150).map(|i| format!("subgraph g{i}\nn{i}\nend")).collect::<Vec<_>>().join("\n");
        assert!(draw(&format!("graph TD\n{groups}"), &mut Estimate).is_err());
        let nodes = (0..500).map(|i| format!("n{i}")).collect::<Vec<_>>().join("\n");
        assert!(draw(&format!("graph TD\n{nodes}"), &mut Estimate).is_err());
    }

    #[test]
    fn multibyte_text_next_to_operators_and_brackets() {
        let g =
            graph("graph LR\nÄ-->B\nB[Ünïcödé 🚀]-.->|ラベル|Ç{«ok»}\nÇ -- é -->Ж((Ж))\nЖ---|ü|Ä");
        assert_eq!(labels(&g), ["Ä", "Ünïcödé 🚀", "«ok»", "Ж"]);
        let edges: Vec<&str> = g.edges.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(edges, ["", "ラベル", "é", "ü"]);
        assert!(draw("graph TD\nA[\"→\"]-—>B", &mut Estimate).is_ok());
    }
}
