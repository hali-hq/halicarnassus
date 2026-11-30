//! Reading a flowchart's source into a [`Graph`].
//!
//! Lenient: a statement it doesn't follow is skipped, or read as far as it
//! goes, rather than failing the whole diagram. Only a diagram too big to
//! lay out is an error.

use std::collections::{HashMap, HashSet};

use super::{
    Dir, Edge, End, Graph, Group, Line, MAX_EDGES, MAX_GROUPS, MAX_NODES, Node, Shape, Style, Tip,
};
use crate::mermaid::statements;

/// A label longer than this is cut: it would be unreadable anyway.
const MAX_LABEL_CHARS: usize = 400;

pub(super) fn parse(source: &str) -> Result<Graph, String> {
    let mut lines = statements(source);
    let header = lines.next().unwrap_or_default();
    let dir = header.split_whitespace().nth(1).and_then(Dir::parse).unwrap_or(Dir::Down);
    let mut p = Parser {
        graph: Graph { dir, nodes: Vec::new(), edges: Vec::new(), groups: Vec::new() },
        ids: HashMap::new(),
        group_ids: HashMap::new(),
        stack: Vec::new(),
        class_defs: HashMap::new(),
        styles: Vec::new(),
        classes: Vec::new(),
        clicks: Vec::new(),
        link_styles: Vec::new(),
        edge_ids: Default::default(),
        in_block_comment: false,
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
    Ok(p.finish())
}

struct Parser {
    graph: Graph,
    ids: HashMap<String, usize>,
    group_ids: HashMap<String, usize>,
    /// The subgraphs we're in, innermost last.
    stack: Vec<usize>,
    class_defs: HashMap<String, Style>,
    /// `style id …`, `class ids name` and `click id …`, kept for the end:
    /// the id may be a subgraph's, or a node written later.
    styles: Vec<(String, String)>,
    classes: Vec<(String, String)>,
    clicks: Vec<(String, String, String)>,
    /// `linkStyle 0,2 …` (None: `default`).
    link_styles: Vec<(Option<Vec<usize>>, String)>,
    /// Edges' ids (`A e1@--> B`), whose `e1@{ … }` configures an edge, not
    /// a node.
    edge_ids: HashSet<String>,
    /// Inside `accDescr { … }`.
    in_block_comment: bool,
    /// Past `MAX_EDGES` or `MAX_GROUPS`: stop.
    too_big: bool,
}

impl Parser {
    fn statement(&mut self, line: &str) {
        if self.in_block_comment {
            self.in_block_comment = !line.contains('}');
            return;
        }
        let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim();
        match word {
            "subgraph" => self.subgraph(rest),
            "end" if rest.is_empty() => {
                self.stack.pop();
            }
            "direction" => {
                if let Some(dir) = Dir::parse(rest) {
                    match self.stack.last() {
                        Some(&gi) => self.graph.groups[gi].dir = Some(dir),
                        None => self.graph.dir = dir,
                    }
                }
            }
            "classDef" => {
                let (names, style) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                for name in names.split(',') {
                    self.class_defs.entry(name.trim().to_owned()).or_default().apply(style);
                }
            }
            "class" => {
                let (ids, class) = rest.rsplit_once(char::is_whitespace).unwrap_or((rest, ""));
                for id in ids.split(',') {
                    self.classes.push((id.trim().to_owned(), class.trim().to_owned()));
                }
            }
            "style" => {
                let (id, style) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                self.styles.push((id.to_owned(), style.to_owned()));
            }
            "linkStyle" => {
                let (which, style) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                let which = if which == "default" {
                    None
                } else {
                    Some(which.split(',').filter_map(|n| n.trim().parse().ok()).collect())
                };
                self.link_styles.push((which, style.to_owned()));
            }
            "click" => self.click(rest),
            _ if line.split_once("@{").is_some_and(|(id, _)| self.edge_ids.contains(id.trim())) => {
            }
            _ if word.starts_with("accTitle") || word.starts_with("accDescr") => {
                self.in_block_comment = line.ends_with('{');
            }
            // Not flowchart syntax, but models write it.
            "title" if !rest.starts_with(['-', '=', '.', '[', '(', '{', '&', '>']) => {}
            _ => self.chain(line),
        }
    }

    /// `subgraph id [Title]`, `subgraph id["Title"]` or `subgraph Some title`.
    fn subgraph(&mut self, rest: &str) {
        let (id, title) = match rest.find('[') {
            Some(open) => {
                let title = rest[open + 1..].trim_end();
                let title = title.strip_suffix(']').unwrap_or(title);
                (rest[..open].trim().to_owned(), clean_label(title))
            }
            None => {
                let title = clean_label(rest);
                (unquote(rest), title)
            }
        };
        if self.graph.groups.len() >= MAX_GROUPS {
            self.too_big = true;
            return;
        }
        let gi = self.graph.groups.len();
        let id = if id.is_empty() { format!("subgraph-{gi}") } else { id };
        self.group_ids.entry(id).or_insert(gi);
        self.graph.groups.push(Group {
            title,
            parent: self.stack.last().copied(),
            dir: None,
            classes: Vec::new(),
            style: Style::default(),
        });
        self.stack.push(gi);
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
        self.clicks.push((id.to_owned(), action, tooltip));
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
            let Some(op) = s.edge() else { break };
            if let Some(id) = &op.id {
                self.edge_ids.insert(id.clone());
            }
            let right = self.nodes(&mut s);
            if right.is_empty() {
                break;
            }
            if self.graph.edges.len().saturating_add(left.len().saturating_mul(right.len()))
                > MAX_EDGES
            {
                self.too_big = true;
                return;
            }
            for &from in &left {
                for &to in &right {
                    self.graph.edges.push(Edge {
                        from: End::Node(from),
                        to: End::Node(to),
                        label: op.label.clone(),
                        line: op.line,
                        head: op.head,
                        tail: op.tail,
                        minlen: op.minlen,
                        style: Style::default(),
                    });
                }
            }
            left = right;
        }
    }

    /// `A`, `A[text] & B(text):::cls`, `A@{ shape: cyl, label: "DB" }`.
    fn nodes(&mut self, s: &mut Scan) -> Vec<usize> {
        let mut out = Vec::new();
        loop {
            s.skip_space();
            let Some(id) = s.id() else { break };
            let shaped = s.shape();
            let class = s.class();
            let ix = self.node(&id);
            // `a & b & …` can name many nodes in one statement: stop at the cap.
            if self.graph.nodes.len() > MAX_NODES {
                self.too_big = true;
                break;
            }
            self.mention(ix);
            let node = &mut self.graph.nodes[ix];
            if let Some((shape, label)) = shaped {
                if let Some(shape) = shape {
                    node.shape = shape;
                }
                if let Some(label) = label {
                    node.label = label;
                }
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
            id: id.to_owned(),
            label: clean_label(id),
            shape: Shape::Rect,
            classes: Vec::new(),
            style: Style::default(),
            link: None,
            group: None,
        });
        self.ids.insert(id.to_owned(), self.graph.nodes.len() - 1);
        self.graph.nodes.len() - 1
    }

    /// A node written inside the subgraph we're in belongs to it, unless it
    /// already belongs to one that ended first (an inner one, or an earlier
    /// sibling).
    fn mention(&mut self, ix: usize) {
        let Some(&top) = self.stack.last() else { return };
        let node = &mut self.graph.nodes[ix];
        match node.group {
            None => node.group = Some(top),
            Some(g) if g != top && inside(&self.graph.groups, top, g) => node.group = Some(top),
            _ => {}
        }
    }

    /// Resolve what waited for the whole source: ids that name subgraphs,
    /// styles, classes, clicks and link styles.
    fn finish(self) -> Graph {
        let Parser {
            mut graph, group_ids, class_defs, styles, classes, clicks, link_styles, ..
        } = self;
        // A node whose id is a subgraph's is that subgraph: edges to it
        // link to the group. Mentioned inside another subgraph, it nests
        // there.
        let mut remap: Vec<End> = Vec::with_capacity(graph.nodes.len());
        let mut kept = Vec::with_capacity(graph.nodes.len());
        for (ix, node) in std::mem::take(&mut graph.nodes).into_iter().enumerate() {
            match group_ids.get(&node.id) {
                Some(&gi) => {
                    if let Some(p) = node.group
                        && graph.groups[gi].parent.is_none()
                        && p != gi
                        && !inside(&graph.groups, p, gi)
                    {
                        graph.groups[gi].parent = Some(p);
                    }
                    remap.push(End::Group(gi));
                }
                None => {
                    remap.push(End::Node(kept.len()));
                    kept.push(node);
                }
            }
            debug_assert_eq!(remap.len(), ix + 1);
        }
        graph.nodes = kept;
        let ends = |e: End| match e {
            End::Node(ix) => remap.get(ix).copied().unwrap_or(e),
            End::Group(_) => e,
        };
        for edge in &mut graph.edges {
            edge.from = ends(edge.from);
            edge.to = ends(edge.to);
        }
        let node_ids: HashMap<String, usize> =
            graph.nodes.iter().enumerate().map(|(ix, n)| (n.id.clone(), ix)).collect();
        let target = |id: &str| match group_ids.get(id) {
            Some(&gi) => Some(End::Group(gi)),
            None => node_ids.get(id).map(|&ix| End::Node(ix)),
        };

        let mut own_styles: Vec<(End, &str)> = Vec::new();
        for (id, style) in &styles {
            if let Some(end) = target(id) {
                own_styles.push((end, style));
            }
        }
        for (id, class) in classes {
            match target(&id) {
                Some(End::Node(ix)) => graph.nodes[ix].classes.push(class),
                Some(End::Group(gi)) => graph.groups[gi].classes.push(class),
                None => {}
            }
        }
        for (id, action, tooltip) in clicks {
            if let Some(End::Node(ix)) = target(&id) {
                graph.nodes[ix].link = Some((action, tooltip));
            }
        }
        // Class styles go under each one's own `style`.
        let classed = |classes: &[String]| {
            let mut style = class_defs.get("default").cloned().unwrap_or_default();
            for class in classes {
                if let Some(def) = class_defs.get(class) {
                    style = style.and(def);
                }
            }
            style
        };
        for node in &mut graph.nodes {
            node.style = classed(&node.classes);
        }
        for group in &mut graph.groups {
            // `classDef default` is for nodes, not groups.
            let mut style = Style::default();
            for class in &group.classes {
                if let Some(def) = class_defs.get(class) {
                    style = style.and(def);
                }
            }
            group.style = style;
        }
        for (end, style) in own_styles {
            match end {
                End::Node(ix) => graph.nodes[ix].style.apply(style),
                End::Group(gi) => graph.groups[gi].style.apply(style),
            }
        }
        for (which, style) in &link_styles {
            match which {
                None => graph.edges.iter_mut().for_each(|e| e.style.apply(style)),
                Some(ixs) => {
                    for &ix in ixs {
                        if let Some(edge) = graph.edges.get_mut(ix) {
                            edge.style.apply(style);
                        }
                    }
                }
            }
        }
        graph
    }
}

/// Whether group `a` is inside group `b` (at any depth, not `b` itself).
fn inside(groups: &[Group], a: usize, b: usize) -> bool {
    let mut at = groups.get(a).and_then(|g| g.parent);
    // Parents are made in order, so this ends; the bound is for safety.
    for _ in 0..groups.len() {
        match at {
            Some(p) if p == b => return true,
            Some(p) => at = groups.get(p).and_then(|g| g.parent),
            None => return false,
        }
    }
    false
}

/// An edge as written between two nodes.
struct EdgeOp {
    /// `e1` in `A e1@--> B`.
    id: Option<String>,
    line: Line,
    head: Tip,
    tail: Tip,
    label: String,
    minlen: usize,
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

    /// A node's shape and label: `[text]`, `(text)`, `{text}` and the rest,
    /// or `@{ shape: …, label: … }` (either may be missing there).
    fn shape(&mut self) -> Option<(Option<Shape>, Option<String>)> {
        if self.rest().starts_with("@{") {
            return self.at_shape();
        }
        type Closes = &'static [(&'static str, Shape)];
        const SHAPES: [(&str, Closes); 12] = [
            ("(((", &[(")))", Shape::DoubleCircle)]),
            ("((", &[("))", Shape::Circle)]),
            ("([", &[("])", Shape::Stadium)]),
            ("[[", &[("]]", Shape::Subroutine)]),
            ("[(", &[(")]", Shape::Cylinder)]),
            ("{{", &[("}}", Shape::Hexagon)]),
            ("[/", &[("/]", Shape::Parallelogram), ("\\]", Shape::Trapezoid)]),
            ("[\\", &[("\\]", Shape::ParallelogramAlt), ("/]", Shape::TrapezoidAlt)]),
            (">", &[("]", Shape::Flag)]),
            ("[", &[("]", Shape::Rect)]),
            ("(", &[(")", Shape::Round)]),
            ("{", &[("}", Shape::Rhombus)]),
        ];
        let (open, closes) = SHAPES.iter().find(|(open, _)| self.rest().starts_with(open))?;
        let body_start = self.at + open.len();
        let body = &self.text[body_start..];
        // A quoted label may hold the closing characters.
        let (label, shape, after) = if let Some(quoted) = body.trim_start().strip_prefix('"') {
            let end = quoted.find('"')?;
            let consumed = body.len() - quoted.len() + end + 1;
            let after = &body[consumed..];
            let (close, shape) = closes.iter().find(|(c, _)| after.trim_start().starts_with(*c))?;
            let skip = after.len() - after.trim_start().len() + close.len();
            (&quoted[..end], *shape, body_start + consumed + skip)
        } else if open.len() == 1 && closes.len() == 1 && closes[0].0.len() == 1 {
            // `[a [b] c]`: brackets inside pair up.
            let (o, c) = (open.chars().next()?, closes[0].0.chars().next()?);
            let end = matching(body, o, c)?;
            (&body[..end], closes[0].1, body_start + end + 1)
        } else {
            let (end, close, shape) = closes
                .iter()
                .filter_map(|(c, shape)| body.find(c).map(|at| (at, *c, *shape)))
                .min_by_key(|(at, ..)| *at)?;
            (&body[..end], shape, body_start + end + close.len())
        };
        self.at = after;
        Some((Some(shape), Some(clean_label(label))))
    }

    /// `@{ shape: rounded, label: "Text" }` (Mermaid 11).
    fn at_shape(&mut self) -> Option<(Option<Shape>, Option<String>)> {
        let body_start = self.at + 2;
        let body = &self.text[body_start..];
        let mut quoted = false;
        let end = body.char_indices().find_map(|(i, c)| {
            match c {
                '"' => quoted = !quoted,
                '}' if !quoted => return Some(i),
                _ => {}
            }
            None
        })?;
        self.at = body_start + end + 1;
        let (mut shape, mut label) = (None, None);
        for field in split_outside_quotes(&body[..end], ',') {
            let Some((key, value)) = field.split_once(':') else { continue };
            match key.trim() {
                "shape" => shape = Some(named_shape(value.trim())),
                "label" => label = Some(clean_label(value)),
                _ => {}
            }
        }
        Some((shape, label))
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

    /// An edge: `-->`, `---`, `-.->`, `==>`, `~~~`, `<-->`, `--o`, `x--x`,
    /// longer for more ranks (`--->`), with a `|label|` after it, or written
    /// in it (`-- text -->`).
    fn edge(&mut self) -> Option<EdgeOp> {
        // An edge's id: `e1@-->`.
        let named: usize = self
            .rest()
            .chars()
            .take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
            .map(char::len_utf8)
            .sum();
        let after_id = &self.rest()[named..];
        let id = (named > 0
            && ["@-", "@=", "@.", "@~", "@<"].iter().any(|p| after_id.starts_with(p)))
        .then(|| self.rest()[..named].to_owned());
        if let Some(id) = &id {
            self.at += id.len() + 1;
        }
        let rest = self.rest();
        let marker = |c: char| match c {
            'o' => Some(Tip::Circle),
            'x' => Some(Tip::Cross),
            _ => None,
        };
        // A start marker: `<-->`, `o--o`, `x--x`.
        let mut chars = rest.chars();
        let (tail, skip) = match (chars.next(), chars.next()) {
            (Some('<'), _) => (Tip::Arrow, 1),
            (Some(c), Some('-' | '=' | '.')) if marker(c).is_some() => {
                (marker(c).unwrap_or(Tip::None), 1)
            }
            _ => (Tip::None, 0),
        };
        let body = &rest[skip..];
        let op_len: usize = body
            .chars()
            .enumerate()
            .take_while(|&(i, c)| matches!(c, '-' | '=' | '.' | '~') || (i > 0 && c == '>'))
            .map(|(_, c)| c.len_utf8())
            .sum();
        if op_len < 2 {
            return None;
        }
        let mut op = body[..op_len].to_owned();
        // An end marker: `--o`, `--x` (as Mermaid reads it, `A--xB` too).
        let after = &body[op_len..];
        let mut head = if op.ends_with('>') { Tip::Arrow } else { Tip::None };
        let mut used = skip + op_len;
        // But `--other text-->` is a label that starts with an o.
        let label_ahead = after.chars().nth(1).is_some_and(char::is_alphanumeric)
            && ["-->", "---", "==>", "===", ".->"].iter().any(|e| after.contains(e));
        if head == Tip::None
            && !label_ahead
            && let Some(m) = after.chars().next().and_then(marker)
        {
            head = m;
            used += 1;
        }
        self.at += used;
        let mut label = String::new();
        // `-- text -->`: the text runs to the rest of the arrow.
        if matches!(op.as_str(), "--" | "==" | "-.") && head == Tip::None {
            let rest = self.rest();
            let ends = ["-->", "---", "==>", "===", ".->", ".-", "--x", "--o"];
            if let Some((at, end)) = ends
                .iter()
                .filter_map(|e| rest.find(e).map(|at| (at, *e)))
                .min_by_key(|(at, _)| *at)
            {
                rest[..at].trim().clone_into(&mut label);
                // The arrow may run on: `-- text --->`.
                let tail_len: usize = rest[at + end.len()..]
                    .chars()
                    .take_while(|c| matches!(c, '-' | '=' | '.' | '>'))
                    .map(char::len_utf8)
                    .sum();
                rest[at..at + end.len() + tail_len].clone_into(&mut op);
                self.at += at + end.len() + tail_len;
                head = match op.chars().last() {
                    Some('>') => Tip::Arrow,
                    Some('x') => Tip::Cross,
                    Some('o') => Tip::Circle,
                    _ => Tip::None,
                };
            }
        }
        self.skip_space();
        if self.eat("|") {
            let rest = self.rest();
            let end = rest.find('|').unwrap_or(rest.len());
            rest[..end].clone_into(&mut label);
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
        // Longer arrows span more ranks: `-->` 1, `--->` 2; `---` 1, `----` 2;
        // `-.->` 1, `-..->` 2.
        let count = |c: char| op.chars().filter(|&o| o == c).count();
        let minlen = match line {
            Line::Dotted => count('.'),
            Line::Thick => count('=').saturating_sub(if head == Tip::None { 2 } else { 1 }),
            Line::Solid => count('-').saturating_sub(if head == Tip::None { 2 } else { 1 }),
            Line::Invisible => count('~').saturating_sub(2),
        };
        Some(EdgeOp {
            id,
            line,
            head,
            tail,
            label: clean_label(&label),
            minlen: minlen.clamp(1, 8),
        })
    }
}

/// Where the bracket that closes one already open (before `text`) is.
fn matching(text: &str, open: char, close: char) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in text.char_indices() {
        if c == open {
            depth += 1;
        } else if c == close {
            if depth == 0 {
                return Some(i);
            }
            depth -= 1;
        }
    }
    None
}

fn split_outside_quotes(text: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut quoted, mut start) = (false, 0);
    for (i, c) in text.char_indices() {
        if c == '"' {
            quoted = !quoted;
        } else if c == sep && !quoted {
            out.push(&text[start..i]);
            start = i + c.len_utf8();
        }
    }
    out.push(&text[start..]);
    out
}

/// Mermaid 11's shape names (`A@{ shape: cyl }`), the common ones.
fn named_shape(name: &str) -> Shape {
    match unquote(name).as_str() {
        "rounded" | "event" => Shape::Round,
        "stadium" | "pill" | "terminal" => Shape::Stadium,
        "subproc" | "subprocess" | "subroutine" | "fr-rect" | "framed-rectangle" => {
            Shape::Subroutine
        }
        "cyl" | "cylinder" | "database" | "db" | "das" | "h-cyl" | "lin-cyl" => Shape::Cylinder,
        "circle" | "circ" | "sm-circ" | "small-circle" | "start" => Shape::Circle,
        "dbl-circ" | "double-circle" | "fr-circ" | "stop" => Shape::DoubleCircle,
        "diam" | "diamond" | "decision" | "question" => Shape::Rhombus,
        "hex" | "hexagon" | "prepare" => Shape::Hexagon,
        "lean-r" | "lean-right" | "in-out" => Shape::Parallelogram,
        "lean-l" | "lean-left" | "out-in" => Shape::ParallelogramAlt,
        "trap-b" | "trapezoid" | "trapezoid-bottom" | "priority" => Shape::Trapezoid,
        "trap-t" | "inv-trapezoid" | "trapezoid-top" | "manual" => Shape::TrapezoidAlt,
        "doc" | "document" | "docs" | "documents" | "st-doc" | "lin-doc" | "tag-doc" => {
            Shape::Document
        }
        "flag" | "paper-tape" | "odd" => Shape::Flag,
        _ => Shape::Rect,
    }
}

fn unquote(text: &str) -> String {
    let t = text.trim();
    t.strip_prefix('"').and_then(|t| t.strip_suffix('"')).unwrap_or(t).to_owned()
}

/// A label as it reads: `<br>` breaks the line; HTML formatting tags,
/// markdown marks, Font Awesome icons and entities go.
pub(super) fn clean_label(text: &str) -> String {
    let mut out = unquote(text);
    if out.chars().count() > MAX_LABEL_CHARS {
        out = out.chars().take(MAX_LABEL_CHARS).chain(['…']).collect();
    }
    out = strip_tags(&out);
    for mark in ["**", "`"] {
        out = out.replace(mark, "");
    }
    out = out
        .split(' ')
        .filter(|word| !(word.starts_with("fa:fa-") || word.starts_with("fab:fa-")))
        .collect::<Vec<_>>()
        .join(" ");
    out = entities(&out);
    out.lines().map(str::trim).collect::<Vec<_>>().join("\n")
}

/// `<br>` (any spelling) and `\n` to line breaks; formatting tags out.
/// Anything else in angle brackets (`Vec<T>`, `a < b`) stays.
fn strip_tags(text: &str) -> String {
    const TAGS: [&str; 18] = [
        "b", "i", "u", "s", "em", "strong", "code", "small", "big", "sub", "sup", "span", "font",
        "del", "mark", "p", "div", "a",
    ];
    let text = text.replace("\\n", "\n");
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let tail = &rest[open + 1..];
        let close = tail.find('>').filter(|&c| c <= 200);
        let name: String = tail
            .trim_start_matches('/')
            .chars()
            .take_while(char::is_ascii_alphabetic)
            .collect::<String>()
            .to_ascii_lowercase();
        match close {
            Some(c) if name == "br" => {
                out.push('\n');
                rest = &tail[c + 1..];
            }
            Some(c) if TAGS.contains(&name.as_str()) => rest = &tail[c + 1..],
            _ => {
                out.push('<');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `&amp;`, `&#39;`, Mermaid's `#quot;` and `#9829;`.
fn entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['&', '#']) {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let semi = tail.find(';').filter(|&s| s <= 10);
        let decoded = semi.and_then(|s| {
            let name = tail[1..s].trim_start_matches('#');
            let ch = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => ' ',
                _ => char::from_u32(name.parse().ok()?).filter(|c| !c.is_control())?,
            };
            Some((ch, s + 1))
        });
        match decoded {
            Some((ch, len)) => {
                out.push(ch);
                rest = &tail[len..];
            }
            None => {
                let first = tail.chars().next().map_or(1, char::len_utf8);
                out.push_str(&tail[..first]);
                rest = &tail[first..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use hal_sdk::Color;

    use super::*;

    fn graph(src: &str) -> Graph {
        parse(src).unwrap()
    }

    fn labels(g: &Graph) -> Vec<&str> {
        g.nodes.iter().map(|n| n.label.as_str()).collect()
    }

    fn node_edges(g: &Graph) -> Vec<(usize, usize, &str)> {
        g.edges
            .iter()
            .map(|e| match (e.from, e.to) {
                (End::Node(a), End::Node(b)) => (a, b, e.label.as_str()),
                _ => panic!("an edge to a group"),
            })
            .collect()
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
        assert_eq!(node_edges(&g), [(0, 1, ""), (1, 2, ""), (2, 3, "yes"), (2, 4, "no")]);
    }

    #[test]
    fn parses_every_bracket_shape() {
        let g = graph(
            "graph TD\na(((dbl))) --> b[/lean/] --> c[\\back\\] --> d[/trap\\] --> e[\\inv/]\n\
             e --> f>flag] --> g{{hex}} --> h[[sub]] --> i((circ))",
        );
        let shapes: Vec<Shape> = g.nodes.iter().map(|n| n.shape).collect();
        assert_eq!(
            shapes,
            [
                Shape::DoubleCircle,
                Shape::Parallelogram,
                Shape::ParallelogramAlt,
                Shape::Trapezoid,
                Shape::TrapezoidAlt,
                Shape::Flag,
                Shape::Hexagon,
                Shape::Subroutine,
                Shape::Circle,
            ]
        );
        assert_eq!(
            labels(&g),
            ["dbl", "lean", "back", "trap", "inv", "flag", "hex", "sub", "circ"]
        );
    }

    #[test]
    fn parses_at_shapes() {
        let g = graph(
            "flowchart TD\nA@{ shape: cyl, label: \"Orders, DB\" } --> B@{ shape: diamond }\nC@{label: \"Just text\"}",
        );
        assert_eq!(labels(&g), ["Orders, DB", "B", "Just text"]);
        assert_eq!(g.nodes[0].shape, Shape::Cylinder);
        assert_eq!(g.nodes[1].shape, Shape::Rhombus);
        assert_eq!(g.nodes[2].shape, Shape::Rect);
        assert_eq!(g.edges.len(), 1);
    }

    #[test]
    fn parses_edge_kinds_without_spaces() {
        let g = graph("graph TD\nA-->B\nB-.->C\nC==>D\nD---E\nE~~~F\nF<-->G\nG--xH");
        let kinds: Vec<(Line, Tip, Tip)> =
            g.edges.iter().map(|e| (e.line, e.tail, e.head)).collect();
        assert_eq!(
            kinds,
            [
                (Line::Solid, Tip::None, Tip::Arrow),
                (Line::Dotted, Tip::None, Tip::Arrow),
                (Line::Thick, Tip::None, Tip::Arrow),
                (Line::Solid, Tip::None, Tip::None),
                (Line::Invisible, Tip::None, Tip::None),
                (Line::Solid, Tip::Arrow, Tip::Arrow),
                (Line::Solid, Tip::None, Tip::Cross),
            ]
        );
        assert_eq!(labels(&g), ["A", "B", "C", "D", "E", "F", "G", "H"]);
    }

    #[test]
    fn parses_ends_and_lengths() {
        let g = graph(
            "graph TD\nA o--o B\nB x--x C\nC --o D\nD ---> E\nE ----> F\nF -..-> G\nG -- long text ---> H\nH ===> I",
        );
        let ends: Vec<(Tip, Tip, usize)> =
            g.edges.iter().map(|e| (e.tail, e.head, e.minlen)).collect();
        assert_eq!(
            ends,
            [
                (Tip::Circle, Tip::Circle, 1),
                (Tip::Cross, Tip::Cross, 1),
                (Tip::None, Tip::Circle, 1),
                (Tip::None, Tip::Arrow, 2),
                (Tip::None, Tip::Arrow, 3),
                (Tip::None, Tip::Arrow, 2),
                (Tip::None, Tip::Arrow, 2),
                (Tip::None, Tip::Arrow, 2),
            ]
        );
        assert_eq!(g.edges[6].label, "long text");
        assert_eq!(labels(&g), ["A", "B", "C", "D", "E", "F", "G", "H", "I"]);
    }

    #[test]
    fn labels_written_in_the_arrow() {
        let g = graph(
            "graph LR\nA -- re-run --> B\nB -. maybe .-> C\nC == sure ==> D\nD --text--> E\nE --orders--> F",
        );
        let labels: Vec<&str> = g.edges.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, ["re-run", "maybe", "sure", "text", "orders"]);
        assert_eq!(g.edges[1].line, Line::Dotted);
        assert_eq!(g.edges[2].line, Line::Thick);
    }

    #[test]
    fn edge_ids_name_edges_not_nodes() {
        let g = graph("graph LR\nA e1@--> B\ne1@{ animate: true }\nB e2@==> C");
        assert_eq!(labels(&g), ["A", "B", "C"]);
        assert_eq!(g.edges.len(), 2);
        assert_eq!(g.edges[1].line, Line::Thick);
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
        let g = graph("graph TD\nA[outer [inner] text] --> B(call (async))");
        assert_eq!(labels(&g), ["outer [inner] text", "call (async)",]);
    }

    #[test]
    fn labels_lose_markup_but_keep_generics() {
        assert_eq!(clean_label("<b>Bold</b> and <i>it</i><BR/>next"), "Bold and it\nnext");
        assert_eq!(clean_label("Vec<T> & a < b"), "Vec<T> & a < b");
        assert_eq!(clean_label("fa:fa-car Car #quot;x#quot; &amp; #9829;"), "Car \"x\" & ♥");
        assert_eq!(clean_label("\"`**Markdown** string`\""), "Markdown string");
        assert_eq!(clean_label("__init__.py"), "__init__.py");
        assert_eq!(clean_label("#1 & #2; & #notanumber;"), "#1 & #2; & #notanumber;");
        let long = "x".repeat(1000);
        assert!(clean_label(&long).chars().count() <= MAX_LABEL_CHARS + 1);
    }

    #[test]
    fn subgraphs_classes_styles_and_clicks() {
        let g = graph(
            "flowchart TB\n\
             subgraph run [Run side]\n  direction LR\n  A --> B\n  subgraph inner\n    C\n  end\nend\n\
             B --> D:::hot\n\
             classDef hot fill:#f96,stroke:#333\n\
             style A color:#fff\n\
             style run fill:#eef\n\
             click A href \"file:/tmp/run.ts\" \"Open run.ts\"\n\
             click D call go()",
        );
        assert_eq!(g.groups.len(), 2);
        assert_eq!(g.groups[0].title, "Run side");
        assert_eq!(g.groups[0].dir, Some(Dir::Right));
        assert_eq!(g.groups[1].parent, Some(0));
        assert_eq!(g.nodes[0].group, Some(0));
        assert_eq!(g.nodes[2].group, Some(1));
        assert_eq!(g.nodes[3].group, None);
        assert!(matches!(g.nodes[3].style.fill, Some(Color::Rgba(0xff9966ff))));
        assert!(matches!(g.nodes[0].style.color, Some(Color::Rgba(0xffffffff))));
        assert!(matches!(g.groups[0].style.fill, Some(Color::Rgba(0xeeeeffff))));
        assert_eq!(g.nodes[0].link, Some(("file:/tmp/run.ts".into(), "Open run.ts".into())));
        // What the app doesn't open comes back to us as the node, never as
        // one of the plugin's own actions.
        let other = graph("graph TD\nA\nclick A \"expand:00ff\"");
        assert_eq!(other.nodes[0].link, Some(("node:A".into(), String::new())));
        assert_eq!(g.nodes[3].link, Some(("node:D".into(), String::new())));
    }

    #[test]
    fn nodes_join_the_subgraph_they_are_listed_in() {
        // Defined at the top, then listed in a group: they're its members.
        let g = graph("graph LR\nA --> B\nB --> C\nsubgraph S\nA\nB\nend");
        assert_eq!(g.nodes[0].group, Some(0));
        assert_eq!(g.nodes[1].group, Some(0));
        assert_eq!(g.nodes[2].group, None);
        // An inner group wins over the outer one, whichever came first.
        let g = graph("graph LR\nsubgraph O\nA\nsubgraph I\nA\nend\nend");
        assert_eq!(g.nodes[0].group, Some(1));
    }

    #[test]
    fn edges_to_subgraph_ids_link_to_the_group() {
        let g = graph(
            "flowchart TD\nU --> api\nsubgraph api [API]\n  H --> S\nend\napi --> db[(DB)]\nlinkStyle 0 stroke:#f00\nlinkStyle default stroke-width:2px",
        );
        assert_eq!(labels(&g), ["U", "H", "S", "DB"]);
        assert_eq!(g.edges[0].to, End::Group(0));
        assert_eq!(g.edges[2].from, End::Group(0));
        assert!(matches!(g.edges[0].style.stroke, Some(Color::Rgba(0xff0000ff))));
        assert_eq!(g.edges[1].style.stroke_width, Some(2.));
        // A group named inside another nests there.
        let g = graph("graph TD\nsubgraph A\nx\nend\nsubgraph B\nA\ny\nend");
        assert_eq!(g.groups[0].parent, Some(1));
        assert_eq!(labels(&g), ["x", "y"]);
    }

    #[test]
    fn multibyte_text_next_to_operators_and_brackets() {
        let g =
            graph("graph LR\nÄ-->B\nB[Ünïcödé 🚀]-.->|ラベル|Ç{«ok»}\nÇ -- é -->Ж((Ж))\nЖ---|ü|Ä");
        assert_eq!(labels(&g), ["Ä", "Ünïcödé 🚀", "«ok»", "Ж"]);
        let edges: Vec<&str> = g.edges.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(edges, ["", "ラベル", "é", "ü"]);
        // Markers next to multibyte text.
        let g = graph("graph LR\nA --oé\nB o-é\nC --x|ü| D");
        assert!(g.edges.len() >= 2);
    }

    #[test]
    fn rgb_colors_in_styles_stay_whole() {
        let g = graph(
            "graph TD\nA\nB\nstyle A fill:rgb(255,200,200),stroke:#333\n\
             classDef c fill:rgba(0, 0, 0, 0.5),color:#fff\nclass B c",
        );
        assert!(matches!(g.nodes[0].style.fill, Some(Color::Rgba(0xffc8c8ff))));
        assert!(matches!(g.nodes[0].style.stroke, Some(Color::Rgba(0x333333ff))));
        assert!(matches!(g.nodes[1].style.color, Some(Color::Rgba(0xffffffff))));
    }
}
