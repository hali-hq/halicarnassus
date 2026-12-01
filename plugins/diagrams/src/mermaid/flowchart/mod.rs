//! `flowchart` / `graph`: boxes and arrows, in layers.
//!
//! - [`parse`] reads the source into a [`Graph`]: node shapes, edges with
//!   labels, ends and lengths, chains and `&`, nested subgraphs with their
//!   own `direction`, `classDef` / `class` / `:::` / `style` / `linkStyle`
//!   colors, and `click` links.
//! - [`layout`] places it, layered (Sugiyama): ranks by longest path, a
//!   dummy node wherever an edge crosses a rank (so long edges route around
//!   the nodes between, and labels get a place of their own), order by
//!   barycentre sweeps with each subgraph kept together, then cross
//!   positions solved with separation constraints ([`solve`]), so every
//!   subgraph is a box nothing else enters. A subgraph that no edge crosses
//!   is laid out on its own, in its own direction, and placed as one box.
//! - [`paint`] draws it into a scene.

mod layout;
mod paint;
mod parse;
mod solve;
#[cfg(test)]
mod svg;
/// A style's `key:value` parts, split at `,` and `;` outside parentheses, so
/// `fill:rgb(255,200,200)` stays whole.
fn style_parts(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0usize, 0);
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' | ';' if depth == 0 => {
                parts.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

#[cfg(test)]
mod tests;

use hal_sdk::Color;

use crate::diagram::{Diagram, Drawn, Measure, css_color};

/// More than these is too much to lay out on the main thread, or to read.
/// A model can write a lot of edges in one line (`a & b & … --> c & d & …`
/// makes one for every pair), so they're counted as they're made.
const MAX_NODES: usize = 400;
const MAX_EDGES: usize = 1000;
const MAX_GROUPS: usize = 100;

pub fn draw(source: &str, m: &mut dyn Measure) -> Drawn {
    let graph = parse::parse(source)?;
    if graph.nodes.is_empty() && graph.groups.is_empty() {
        return Err("There are no nodes to draw.".into());
    }
    let placed = layout::layout(&graph, m)?;
    Ok(Diagram {
        kind: "flowchart".into(),
        scene: paint::scene(&graph, &placed),
        titled: false,
        is_chart: false,
    })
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
    DoubleCircle,
    Rhombus,
    Hexagon,
    /// `[/text/]`: leaning right.
    Parallelogram,
    /// `[\text\]`: leaning left.
    ParallelogramAlt,
    /// `[/text\]`: wider at the bottom.
    Trapezoid,
    /// `[\text/]`: wider at the top.
    TrapezoidAlt,
    /// `>text]`.
    Flag,
    Document,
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
        for part in style_parts(text.trim_end_matches(';')) {
            let Some((key, value)) = part.split_once(':') else { continue };
            let value = value.trim().trim_end_matches("!important").trim();
            match key.trim() {
                "fill" | "background" | "background-color" => {
                    self.fill = css_color(value).or_else(|| self.fill.take())
                }
                "stroke" => self.stroke = css_color(value).or_else(|| self.stroke.take()),
                "color" => self.color = css_color(value).or_else(|| self.color.take()),
                "stroke-width" => {
                    self.stroke_width = value
                        .trim_end_matches("px")
                        .trim()
                        .parse::<f32>()
                        .ok()
                        .filter(|w| w.is_finite())
                        .map(|w| w.clamp(0., 8.))
                        .or(self.stroke_width)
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
    id: String,
    label: String,
    shape: Shape,
    classes: Vec<String>,
    style: Style,
    /// From `click`: (action, tooltip).
    link: Option<(String, String)>,
    /// The subgraph it belongs to: the innermost one it's written in, and
    /// of two apart, the one that ended first (as Mermaid does).
    group: Option<usize>,
}

/// Either end of an edge: a node, or a subgraph by its id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Node(usize),
    Group(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Line {
    Solid,
    Dotted,
    Thick,
    Invisible,
}

/// What an edge has at an end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tip {
    None,
    Arrow,
    Circle,
    Cross,
}

#[derive(Debug)]
struct Edge {
    from: End,
    to: End,
    label: String,
    line: Line,
    /// At `to`.
    head: Tip,
    /// At `from`.
    tail: Tip,
    /// How many ranks it spans at least: `-->` 1, `--->` 2…
    minlen: usize,
    style: Style,
}

#[derive(Debug)]
struct Group {
    title: String,
    parent: Option<usize>,
    /// Its own `direction`, used when it's laid out on its own (no edge
    /// crosses it).
    dir: Option<Dir>,
    classes: Vec<String>,
    style: Style,
}

#[derive(Debug)]
struct Graph {
    dir: Dir,
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    groups: Vec<Group>,
}
