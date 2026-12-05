//! A plugin's tree (WIT `node`s) and vector scenes in the remote protocol's
//! own schema (`hal_remote_proto::view`), so the plugin contract can grow
//! without breaking phones built earlier. Pure: what the tree names that
//! needs the Mac (pictures, scenes) comes back for the caller to deal with.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use hal_remote_proto::view as wire;

use super::convert::{Images, Staged};
use crate::plugins::runtime::t;
use crate::plugins::vector;

/// A tree in the protocol's schema, and what it needs from the Mac.
pub struct Converted {
    pub nodes: Vec<wire::ViewNode>,
    /// The vector scenes it shows, by name, each once.
    pub scenes: Vec<String>,
    /// The pictures it names, by ref: offered to its connection once it's
    /// sent (`views::offer_images`).
    pub images: Vec<(String, Staged)>,
}

/// What a tree keeps past what a phone gets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Detail {
    /// A desktop view (a paired computer's): hover styles, and only what
    /// this Mac's renderer draws ([`drawn`]).
    pub desktop: bool,
    /// Payload handlers, input intercepts and split minimums (`DesktopEvents`).
    pub events: bool,
}

/// `nodes` (a checked tree) as the protocol has them. Pictures become refs
/// (`Converted::images`), which the connection may fetch once the tree that
/// names them is sent (`images` only remembers web markdown it read);
/// `thumbnail:` and `scoped-image:` pictures are their files. A picture the phone can't have (not an
/// absolute path to an image) becomes an empty box.
///
/// Only what a client draws goes ([`drawn`], by the plugin's `sliders` as
/// sent to it): any other node is an empty box, so nothing it names (an
/// action, a picture, a scene, an input) is offered or fetched.
pub fn tree(
    nodes: &[t::Node],
    images: &mut Images,
    detail: Detail,
    sliders: &[(String, u32)],
) -> Converted {
    let mut scenes: Vec<String> = Vec::new();
    let mut staged: Vec<(String, Staged)> = Vec::new();
    let shown = drawn(nodes, sliders, detail.desktop);
    let nodes = nodes
        .iter()
        .zip(shown)
        .map(|(node, shown)| {
            if !shown {
                return wire::ViewNode::new(wire::NodeKind::Container);
            }
            // A halo draws nothing else, takes no room and no events (see
            // the WIT): an empty box, whatever it is otherwise, naming no
            // picture or scene.
            if node.style.iter().any(|s| matches!(s, t::Style::Halo(_))) {
                let mut halo = wire::ViewNode::new(wire::NodeKind::Container);
                halo.id.clone_from(&node.id);
                return halo;
            }
            let kind = match &node.kind {
                t::NodeKind::Image(path) => {
                    if let Some(name) = path.strip_prefix(vector::PREFIX) {
                        if !scenes.iter().any(|s| s == name) {
                            scenes.push(name.to_owned());
                        }
                        wire::NodeKind::Vector(name.to_owned())
                    } else {
                        let file = path
                            .strip_prefix("thumbnail:")
                            .or_else(|| path.strip_prefix("scoped-image:"))
                            .unwrap_or(path);
                        match Images::stage_file(Path::new(file)) {
                            Some((image, source)) => {
                                staged.push((image.0.clone(), source));
                                wire::NodeKind::Image(image)
                            }
                            None => wire::NodeKind::Container,
                        }
                    }
                }
                kind => node_kind(kind, detail.events),
            };
            wire::ViewNode {
                kind,
                id: node.id.clone(),
                style: node.style.iter().filter_map(style).collect(),
                hover: if detail.desktop {
                    node.hover.iter().filter_map(style).collect()
                } else {
                    Vec::new()
                },
                children: node.children.clone(),
                on: (node.on.iter())
                    .filter_map(|h| {
                        Some(wire::Handler {
                            event: event(h.event, detail.events)?,
                            action: h.action.clone(),
                        })
                    })
                    .collect(),
                tooltip: node.tooltip.clone(),
                images: match &node.kind {
                    t::NodeKind::WebMarkdown(text) => images
                        .stage_web_markdown(text)
                        .into_iter()
                        .map(|(linked, source)| {
                            staged.push((linked.image.0.clone(), source));
                            linked
                        })
                        .collect(),
                    _ => Vec::new(),
                },
            }
        })
        .collect();
    Converted { nodes, scenes, images: staged }
}

fn node_kind(kind: &t::NodeKind, events: bool) -> wire::NodeKind {
    use wire::NodeKind as K;
    match kind {
        // An image is the caller's (it has the images); this is its fallback.
        t::NodeKind::Container | t::NodeKind::Image(_) => K::Container,
        t::NodeKind::Text(spec) => {
            K::Text { content: spec.content.clone(), selectable: spec.selectable }
        }
        t::NodeKind::Markdown(text) => K::Markdown(text.clone()),
        t::NodeKind::WebMarkdown(text) => K::WebMarkdown(text.clone()),
        t::NodeKind::Icon(name) => K::Icon(name.clone()),
        t::NodeKind::Spinner => K::Spinner,
        // The view's own text goes in as it's sent (`views::stamp_inputs`).
        t::NodeKind::TextInput(spec) => K::TextInput {
            id: spec.id.clone(),
            placeholder: spec.placeholder.clone(),
            max_lines: spec.max_lines,
            value: Some(String::new()),
            edit: 0,
            reset: 0,
            intercept: if events { spec.intercept.clone() } else { Vec::new() },
        },
        t::NodeKind::List(spec) => K::List {
            id: spec.id.clone(),
            items: spec.items.clone(),
            follow_tail: spec.follow_tail,
            rows: true,
        },
        t::NodeKind::Slot(spec) => K::Slot {
            show: spec.show.clone(),
            id: spec.id.clone(),
            props: Some(spec.props.clone()),
        },
        t::NodeKind::Overlay(anchor) => K::Overlay(match anchor {
            t::OverlayAnchor::BelowLeft => wire::OverlayAnchor::BelowLeft,
            t::OverlayAnchor::BelowRight => wire::OverlayAnchor::BelowRight,
            t::OverlayAnchor::AboveLeft => wire::OverlayAnchor::AboveLeft,
            t::OverlayAnchor::AboveRight => wire::OverlayAnchor::AboveRight,
        }),
        t::NodeKind::Terminal(spec) => K::TerminalText { process: spec.process.clone() },
        t::NodeKind::FileView(spec) => {
            K::FileText { file: spec.file, line_numbers: spec.line_numbers }
        }
        t::NodeKind::Split(spec) => K::Split {
            id: spec.id.clone(),
            horizontal: matches!(spec.axis, t::Axis::Horizontal),
            sizes: spec.sizes.clone(),
            titles: spec.titles.clone(),
            min_size: if events { spec.min_size.max(0.) } else { 0. },
        },
    }
}

fn event(event: t::EventKind, events: bool) -> Option<wire::EventKind> {
    use wire::EventKind as E;
    Some(match event {
        t::EventKind::Click => E::Click,
        t::EventKind::ClickOutside => E::ClickOutside,
        t::EventKind::RightClick => E::RightClick,
        t::EventKind::Link => E::Link,
        t::EventKind::CmdClick => E::CmdClick,
        t::EventKind::MiddleClick => E::MiddleClick,
        t::EventKind::Hover if events => E::Hover,
        t::EventKind::Drag if events => E::Drag,
        t::EventKind::Drop if events => E::Drop,
        t::EventKind::DragReference if events => E::DragReference,
        t::EventKind::DropReference if events => E::DropReference,
        t::EventKind::DropFiles
        | t::EventKind::Hover
        | t::EventKind::Drag
        | t::EventKind::Drop
        | t::EventKind::DragReference
        | t::EventKind::DropReference => return None,
    })
}

pub fn color(color: &t::Color) -> wire::Color {
    match color {
        t::Color::Token(name) => wire::Color::Token(name.clone()),
        t::Color::Rgba(rgba) => wire::Color::Rgba(*rgba),
        t::Color::Faded((name, alpha)) => wire::Color::Faded(name.clone(), *alpha),
    }
}

fn length(length: t::Length) -> wire::Length {
    match length {
        t::Length::Px(v) => wire::Length::Px(v),
        t::Length::Fraction(v) => wire::Length::Fraction(v),
        t::Length::Auto => wire::Length::Auto,
    }
}

fn align(align: t::Align) -> wire::Align {
    match align {
        t::Align::Start => wire::Align::Start,
        t::Align::Center => wire::Align::Center,
        t::Align::End => wire::Align::End,
        t::Align::Stretch => wire::Align::Stretch,
        t::Align::Baseline => wire::Align::Baseline,
    }
}

pub fn weight(weight: t::Weight) -> wire::Weight {
    match weight {
        t::Weight::Light => wire::Weight::Light,
        t::Weight::Normal => wire::Weight::Normal,
        t::Weight::Medium => wire::Weight::Medium,
        t::Weight::Semibold => wire::Weight::Semibold,
        t::Weight::Bold => wire::Weight::Bold,
    }
}

/// `None` for what a phone has no use for (cursors, window dragging, font
/// families, halos).
fn style(style: &t::Style) -> Option<wire::Style> {
    use t::Style as S;
    use wire::Style as W;
    Some(match style {
        S::FlexRow => W::FlexRow,
        S::FlexCol => W::FlexCol,
        S::FlexWrap => W::FlexWrap,
        S::Grow(v) => W::Grow(*v),
        S::Shrink(v) => W::Shrink(*v),
        S::Gap(v) => W::Gap(*v),
        S::Items(a) => W::Items(align(*a)),
        S::Justify(j) => W::Justify(match j {
            t::Justify::Start => wire::Justify::Start,
            t::Justify::Center => wire::Justify::Center,
            t::Justify::End => wire::Justify::End,
            t::Justify::Between => wire::Justify::Between,
            t::Justify::Around => wire::Justify::Around,
        }),
        S::SelfAlign(a) => W::SelfAlign(align(*a)),
        S::W(l) => W::W(length(*l)),
        S::H(l) => W::H(length(*l)),
        S::MinW(l) => W::MinW(length(*l)),
        S::MinH(l) => W::MinH(length(*l)),
        S::MaxW(l) => W::MaxW(length(*l)),
        S::MaxH(l) => W::MaxH(length(*l)),
        S::AspectRatio(v) => W::AspectRatio(*v),
        S::P(v) => W::P(*v),
        S::Px(v) => W::Px(*v),
        S::Py(v) => W::Py(*v),
        S::Pt(v) => W::Pt(*v),
        S::Pr(v) => W::Pr(*v),
        S::Pb(v) => W::Pb(*v),
        S::Pl(v) => W::Pl(*v),
        S::M(v) => W::M(*v),
        S::Mx(v) => W::Mx(*v),
        S::My(v) => W::My(*v),
        S::Mt(v) => W::Mt(*v),
        S::Mr(v) => W::Mr(*v),
        S::Mb(v) => W::Mb(*v),
        S::Ml(v) => W::Ml(*v),
        S::Absolute => W::Absolute,
        S::Relative => W::Relative,
        S::Top(v) => W::Top(*v),
        S::Right(v) => W::Right(*v),
        S::Bottom(v) => W::Bottom(*v),
        S::Left(v) => W::Left(*v),
        S::Inset(v) => W::Inset(*v),
        S::OverflowHidden => W::OverflowHidden,
        S::ScrollY => W::ScrollY,
        S::ScrollX => W::ScrollX,
        S::ScrollXOnly => W::ScrollXOnly,
        S::Bg(c) => W::Bg(color(c)),
        S::BgGradient(g) => W::BgGradient(wire::Gradient {
            angle: g.angle,
            start: color(&g.start),
            start_at: g.start_at,
            end: color(&g.end),
            end_at: g.end_at,
        }),
        S::Border(v) => W::Border(*v),
        S::BorderT(v) => W::BorderT(*v),
        S::BorderR(v) => W::BorderR(*v),
        S::BorderB(v) => W::BorderB(*v),
        S::BorderL(v) => W::BorderL(*v),
        S::BorderColor(c) => W::BorderColor(color(c)),
        S::Rounded(v) => W::Rounded(*v),
        S::Shadow => W::Shadow,
        S::Opacity(v) => W::Opacity(*v),
        S::ObjectCover => W::ObjectCover,
        S::PanZoom => W::PanZoom,
        S::TextColor(c) => W::TextColor(color(c)),
        S::TextSize(v) => W::TextSize(*v),
        S::FontWeight(w) => W::FontWeight(weight(*w)),
        S::Mono => W::Mono,
        S::Italic => W::Italic,
        S::LineHeight(v) => W::LineHeight(*v),
        S::Truncate => W::Truncate,
        S::TextCenter => W::TextCenter,
        S::TextRight => W::TextRight,
        S::Nowrap => W::Nowrap,
        S::Underline => W::Underline,
        S::Strikethrough => W::Strikethrough,
        // Not on the wire yet: a phone, or a paired computer showing this
        // computer's desktop views, wraps the text in full.
        S::Cursor(_) | S::WindowDrag | S::Halo(_) | S::FontFamily(_) | S::LineClamp(_) => {
            return None;
        }
    })
}

/// A plugin's vector scene as the protocol has it.
pub fn scene(scene: &t::VectorScene) -> wire::VectorScene {
    let paint = |p: &t::VectorPaint| wire::VectorPaint {
        fill: p.fill.as_ref().map(color),
        stroke: p.stroke.as_ref().map(color),
        stroke_width: p.stroke_width,
        dash: p.dash,
    };
    let shapes = scene
        .shapes
        .iter()
        .map(|shape| match shape {
            t::VectorShape::Path(p) => wire::VectorShape::Path(wire::VectorPath {
                start: p.start,
                segments: p
                    .segments
                    .iter()
                    .map(|s| match s {
                        t::VectorSegment::LineTo(to) => wire::VectorSegment::LineTo(*to),
                        t::VectorSegment::CubicTo(c) => wire::VectorSegment::CubicTo(*c),
                    })
                    .collect(),
                closed: p.closed,
                arrow: p.arrow,
                paint: paint(&p.paint),
            }),
            t::VectorShape::Rect(r) => wire::VectorShape::Rect(wire::VectorRect {
                x: r.x,
                y: r.y,
                w: r.w,
                h: r.h,
                radius: r.radius,
                paint: paint(&r.paint),
            }),
            t::VectorShape::Circle(c) => wire::VectorShape::Circle(wire::VectorCircle {
                x: c.x,
                y: c.y,
                radius: c.radius,
                paint: paint(&c.paint),
            }),
            t::VectorShape::Text(text) => wire::VectorShape::Text(wire::VectorText {
                x: text.x,
                y: text.y,
                content: text.content.clone(),
                size: text.size,
                color: color(&text.color),
                weight: weight(text.weight),
                mono: text.mono,
                align: match text.align {
                    t::VectorAlign::Start => wire::VectorAlign::Start,
                    t::VectorAlign::Center => wire::VectorAlign::Center,
                    t::VectorAlign::End => wire::VectorAlign::End,
                },
            }),
            t::VectorShape::Hotspot(h) => wire::VectorShape::Hotspot(wire::VectorHotspot {
                x: h.x,
                y: h.y,
                w: h.w,
                h: h.h,
                radius: h.radius,
                action: h.action.clone(),
                tooltip: h.tooltip.clone(),
            }),
        })
        .collect();
    // serde writes a NaN or infinity as `null`, which a plain field can't
    // read: the phone would drop the connection over it, again on every
    // reconnect. (Floats in shapes and styles only make that one `Unknown`.)
    wire::VectorScene {
        width: finite(scene.width),
        height: finite(scene.height),
        fit: match scene.fit {
            t::VectorFit::Stretch => wire::VectorFit::Stretch,
            t::VectorFit::Contain => wire::VectorFit::Contain,
        },
        shapes,
    }
}

/// `v`, or 0 if it's NaN or infinite.
fn finite(v: f32) -> f32 {
    if v.is_finite() { v } else { 0. }
}

/// Which of `nodes` (a plugin's tree, its root last) a client draws, from
/// the root: never a halo's children. For a `desktop` view (a paired
/// computer's, drawn as this Mac's renderer does, `PluginView::build`):
/// the children of containers, overlays and splits only, and not a
/// slider's (a container whose first `click` action is one of `sliders`,
/// which draws its own insides). A phone draws every child (Android lifts
/// overlays nested under text and pictures).
pub fn drawn(nodes: &[t::Node], sliders: &[(String, u32)], desktop: bool) -> Vec<bool> {
    walk(nodes.len(), |ix| {
        let node = &nodes[ix];
        let halo = node.style.iter().any(|s| matches!(s, t::Style::Halo(_)));
        let slider = matches!(node.kind, t::NodeKind::Container)
            && (node.on.iter().find(|h| h.event == t::EventKind::Click))
                .is_some_and(|h| crate::plugins::registry::slider_in(sliders, &h.action).is_some());
        let parent = matches!(
            node.kind,
            t::NodeKind::Container | t::NodeKind::Overlay(_) | t::NodeKind::Split(_)
        );
        if !halo && (!desktop || (parent && !slider)) { &node.children[..] } else { &[] }
    })
}

/// Which nodes of `len` are reached from the root (the last), by
/// `children` of each: each once, children out of range skipped.
fn walk<'a>(len: usize, children: impl Fn(usize) -> &'a [u32]) -> Vec<bool> {
    let mut seen = vec![false; len];
    let mut stack: Vec<usize> = len.checked_sub(1).into_iter().collect();
    while let Some(ix) = stack.pop() {
        if std::mem::replace(&mut seen[ix], true) {
            continue;
        }
        let next = children(ix).iter().map(|&child| child as usize);
        stack.extend(next.filter(|&child| child < len && !seen[child]));
    }
    seen
}

/// The nodes of `nodes` (a converted tree, its root last) reachable from
/// its root, in order: all a client may act on. [`tree`] sent what a
/// client doesn't draw ([`drawn`]) as empty boxes, without children, so
/// following every child here reaches nothing more.
pub fn reachable(nodes: &[wire::ViewNode]) -> impl Iterator<Item = &wire::ViewNode> {
    let seen = walk(nodes.len(), |ix| &nodes[ix].children[..]);
    nodes.iter().zip(seen).filter_map(|(node, seen)| seen.then_some(node))
}

/// The actions a phone may fire in a tree: its handlers' (each node's,
/// exactly), its scenes' hotspots', and for a markdown node's `link`
/// handler, that action followed by a link the markdown has. Only nodes
/// reachable from the root count ([`reachable`]).
#[derive(Debug, Default)]
pub struct Actions {
    exact: HashSet<String>,
    /// A `link` handler's action and the markdown it's on.
    links: Vec<(String, String)>,
    /// Payload handlers' actions by kind, which are never fired as plain
    /// actions.
    payloads: HashMap<wire::EventKind, HashSet<String>>,
    /// Each node's first `click` action: what a slider is drawn by.
    clicks: HashSet<String>,
}

impl Actions {
    /// `hotspots`: the actions of the hotspots in the scenes it shows.
    pub fn of<'a>(
        nodes: &[wire::ViewNode],
        hotspots: impl IntoIterator<Item = &'a String>,
    ) -> Self {
        use wire::EventKind as E;
        let mut actions = Actions::default();
        for node in reachable(nodes) {
            if let Some(click) = node.on.iter().find(|h| h.event == E::Click) {
                actions.clicks.insert(click.action.clone());
            }
            for h in &node.on {
                match h.event {
                    E::Click | E::ClickOutside | E::RightClick | E::CmdClick | E::MiddleClick => {
                        actions.exact.insert(h.action.clone());
                    }
                    E::Link => {
                        if let wire::NodeKind::Markdown(md) | wire::NodeKind::WebMarkdown(md) =
                            &node.kind
                        {
                            actions.links.push((h.action.clone(), md.clone()));
                        }
                    }
                    E::Hover | E::Drag | E::Drop | E::DragReference | E::DropReference => {
                        actions.payloads.entry(h.event).or_default().insert(h.action.clone());
                    }
                    E::DropFiles | E::Unknown => {}
                }
            }
        }
        actions.exact.extend(hotspots.into_iter().cloned());
        actions
    }

    /// Whether a handler of `kind` with `action` is in the tree.
    pub fn has(&self, kind: wire::EventKind, action: &str) -> bool {
        self.payloads.get(&kind).is_some_and(|actions| actions.contains(action))
    }

    /// Whether a node draws slider `prefix`, as this Mac's renderer picks
    /// one: its first `click` action is one of `sliders`' (the plugin's, in
    /// order), and the first that matches is `prefix`.
    pub fn draws_slider(&self, sliders: &[(String, u32)], prefix: &str) -> bool {
        self.clicks.iter().any(|action| {
            crate::plugins::registry::slider_in(sliders, action).is_some_and(|s| s.prefix == prefix)
        })
    }

    /// Whether the tree offered `action`.
    pub fn allows(&self, action: &str) -> bool {
        self.exact.contains(action)
            || self.links.iter().any(|(prefix, md)| {
                action.strip_prefix(prefix.as_str()).is_some_and(|url| {
                    !url.is_empty() && links_in(md).iter().any(|link| link == url)
                })
            })
    }
}

/// A split a converted tree has: what its sizes must fit.
#[derive(Clone, Debug, PartialEq)]
pub struct SplitShape {
    /// Its children's shares as drawn before a drag (normalized, one each).
    pub declared: Vec<f32>,
    /// No child smaller than this (px).
    pub min_size: f32,
    pub horizontal: bool,
}

/// What a converted tree names that the phone may ask about: its text
/// inputs, its lists' keys, the processes its terminals show, the files
/// it shows and the panels its slots mount. Only nodes reachable from the
/// root count ([`reachable`]).
#[derive(Debug, Default)]
pub struct Named {
    pub inputs: HashSet<String>,
    pub intercepts: HashMap<String, HashSet<String>>,
    pub splits: HashMap<String, SplitShape>,
    pub lists: HashMap<String, HashSet<String>>,
    pub processes: HashSet<String>,
    pub files: HashSet<u32>,
    /// Its slots: id, what each shows and with what props.
    pub slots: Vec<(String, String, String)>,
}

impl Named {
    pub fn of(nodes: &[wire::ViewNode]) -> Self {
        let mut named = Named::default();
        for node in reachable(nodes) {
            match &node.kind {
                wire::NodeKind::TextInput { id, intercept, .. } => {
                    named.inputs.insert(id.clone());
                    if !intercept.is_empty() {
                        named
                            .intercepts
                            .entry(id.clone())
                            .or_default()
                            .extend(intercept.iter().cloned());
                    }
                }
                wire::NodeKind::Split { id, horizontal, min_size, sizes, .. } => {
                    let declared =
                        crate::plugins::view::normalize_sizes(sizes, node.children.len());
                    let shape =
                        SplitShape { declared, min_size: *min_size, horizontal: *horizontal };
                    named.splits.insert(id.clone(), shape);
                }
                wire::NodeKind::List { id, items, .. } => {
                    named.lists.entry(id.clone()).or_default().extend(items.iter().cloned());
                }
                wire::NodeKind::TerminalText { process } => {
                    named.processes.insert(process.clone());
                }
                wire::NodeKind::FileText { file, .. } => {
                    named.files.insert(*file);
                }
                wire::NodeKind::Slot { show, id, props } => {
                    let props = props.clone().unwrap_or_default();
                    named.slots.push((id.clone(), show.clone(), props));
                }
                _ => {}
            }
        }
        named
    }

    /// Whether it has slot `id` showing `show` with `props`.
    pub fn shows_slot(&self, id: &str, show: &str, props: &str) -> bool {
        self.slots.iter().any(|(i, s, p)| i == id && s == show && p == props)
    }
}

/// The link destinations in `markdown`, as a markdown reader sees them.
fn links_in(markdown: &str) -> Vec<String> {
    use pulldown_cmark::{Event, Options, Parser, Tag};
    // As the phone reads it (`mobile/core/src/markdown.rs`).
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    Parser::new_ext(markdown, options)
        .filter_map(|event| match event {
            Event::Start(Tag::Link { dest_url, .. }) => Some(dest_url.into_string()),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(kind: t::NodeKind) -> t::Node {
        t::Node {
            kind,
            id: None,
            style: vec![],
            hover: vec![],
            children: vec![],
            on: vec![],
            tooltip: None,
        }
    }

    #[test]
    fn payload_handlers_intercepts_and_minimums_go_only_with_events() {
        use t::{Axis, EventKind as E, InputSpec, SplitSpec};

        let mut split = node(t::NodeKind::Split(SplitSpec {
            id: "split".into(),
            axis: Axis::Horizontal,
            sizes: vec![1., 2.],
            min_size: 40.,
            titles: vec![],
        }));
        split.children = vec![0, 1];
        let input = node(t::NodeKind::TextInput(InputSpec {
            id: "filter".into(),
            placeholder: String::new(),
            intercept: vec!["down".into()],
            max_lines: 1,
        }));
        let mut button = node(t::NodeKind::Container);
        button.on = [
            E::Click,
            E::Hover,
            E::Drag,
            E::Drop,
            E::DragReference,
            E::DropReference,
            E::DropFiles,
        ]
        .into_iter()
        .map(|event| t::Handler { event, action: "a".into() })
        .collect();
        let nodes = [input, button, split];
        let mut images = Images::default();
        let old = tree(&nodes, &mut images, Detail { desktop: true, events: false }, &[]).nodes;
        let new = tree(&nodes, &mut images, Detail { desktop: true, events: true }, &[]).nodes;
        assert!(
            matches!(&old[0].kind, wire::NodeKind::TextInput { intercept, .. } if intercept.is_empty())
        );
        assert!(
            matches!(&new[0].kind, wire::NodeKind::TextInput { intercept, .. } if intercept == &["down"])
        );
        assert!(matches!(&old[2].kind, wire::NodeKind::Split { min_size: 0., .. }));
        assert!(matches!(&new[2].kind, wire::NodeKind::Split { min_size: 40., .. }));
        use wire::EventKind as W;
        let kinds = |node: &wire::ViewNode| node.on.iter().map(|h| h.event).collect::<Vec<_>>();
        assert_eq!(kinds(&old[1]), [W::Click]);
        assert_eq!(
            kinds(&new[1]),
            [W::Click, W::Hover, W::Drag, W::Drop, W::DragReference, W::DropReference]
        );
    }

    #[test]
    fn payload_handlers_are_never_plain_actions() {
        use wire::EventKind as E;
        let mut node = wire::ViewNode::new(wire::NodeKind::Container);
        node.on = vec![
            wire::Handler { event: E::Drop, action: "row-drop:a".into() },
            wire::Handler { event: E::Hover, action: "h".into() },
        ];
        let actions = Actions::of(&[node], []);
        assert!(!actions.allows("row-drop:a"));
        assert!(!actions.allows("h:in"));
        assert!(!actions.draws_slider(&[("row-drop".into(), 4)], "row-drop"));
        assert!(actions.has(E::Drop, "row-drop:a"));
        assert!(actions.has(E::Hover, "h"));
    }

    #[test]
    fn trees_convert_with_pictures_as_refs_and_scenes_named() {
        let mut images = Images::default();
        let mut text =
            node(t::NodeKind::Text(t::TextSpec { content: "hi".into(), selectable: true }));
        text.style = vec![
            t::Style::Gap(4.),
            t::Style::Cursor(t::CursorStyle::Pointer),
            t::Style::TextColor(t::Color::Faded(("accent".into(), 0.5))),
        ];
        text.on = vec![
            t::Handler { event: t::EventKind::Click, action: "go".into() },
            t::Handler { event: t::EventKind::Hover, action: "h".into() },
        ];
        text.hover = vec![t::Style::Underline];
        let mut root = node(t::NodeKind::Container);
        root.children = vec![0, 1, 2, 3, 4, 5];
        let nodes = vec![
            text,
            node(t::NodeKind::Image("vector:chart".into())),
            node(t::NodeKind::Image("thumbnail:/Users/me/a.png".into())),
            node(t::NodeKind::Image("relative.png".into())),
            node(t::NodeKind::Image("vector:chart".into())),
            node(t::NodeKind::WebMarkdown(
                "<img alt=P1 src=\"https://x.y/p1.svg\"> ![](/tmp/a.png)".into(),
            )),
            root,
        ];
        let out = tree(&nodes, &mut images, Detail::default(), &[]);
        assert_eq!(out.scenes, vec!["chart".to_owned()]);
        assert_eq!(
            out.nodes[0].style,
            vec![
                wire::Style::Gap(4.),
                wire::Style::TextColor(wire::Color::Faded("accent".into(), 0.5))
            ]
        );
        assert_eq!(out.nodes[0].on.len(), 1, "hover isn't something a phone fires");
        assert_eq!(out.nodes[1].kind, wire::NodeKind::Vector("chart".into()));
        let wire::NodeKind::Image(image) = &out.nodes[2].kind else { panic!() };
        assert_eq!(images.get(image), None, "staged, not handed out");
        assert_eq!(out.nodes[3].kind, wire::NodeKind::Container, "not a path the phone may have");
        let [web] = &out.nodes[5].images[..] else { panic!("{:?}", out.nodes[5]) };
        assert_eq!(web.target, "https://x.y/p1.svg");
        let staged: Vec<(&str, &Staged)> =
            out.images.iter().map(|(k, s)| (k.as_str(), s)).collect();
        assert_eq!(
            staged,
            [
                (image.0.as_str(), &Staged::File("/Users/me/a.png".into())),
                (web.image.0.as_str(), &Staged::Web("https://x.y/p1.svg".into())),
            ]
        );
        assert!(out.nodes[0].images.is_empty());
        assert_eq!(out.nodes[6].children, vec![0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn a_scene_with_a_nan_size_still_reads_on_the_phone() {
        let nan = t::VectorScene {
            width: f32::NAN,
            height: f32::INFINITY,
            fit: t::VectorFit::Contain,
            shapes: vec![t::VectorShape::Circle(t::VectorCircle {
                x: f32::NAN,
                y: 0.,
                radius: 1.,
                paint: t::VectorPaint { fill: None, stroke: None, stroke_width: 1., dash: None },
            })],
        };
        let event = hal_remote_proto::ServerMessage::Event(hal_remote_proto::Event::Scene {
            plugin: "p".into(),
            name: "s".into(),
            version: 1,
            scene: scene(&nan),
        });
        let json = serde_json::to_string(&event).unwrap();
        let read: hal_remote_proto::ServerMessage = serde_json::from_str(&json).unwrap();
        let hal_remote_proto::ServerMessage::Event(hal_remote_proto::Event::Scene {
            scene, ..
        }) = read
        else {
            panic!("{json}")
        };
        assert_eq!((scene.width, scene.height), (0., 0.));
        assert!(matches!(scene.shapes[0], wire::VectorShape::Unknown(_)), "that shape alone");
    }

    #[test]
    fn only_actions_the_tree_offered_are_allowed() {
        let mut md = wire::ViewNode::new(wire::NodeKind::Markdown(
            "See [the task](mention:task:T-1) and [x](https://x.dev)".into(),
        ));
        md.on = vec![wire::Handler { event: wire::EventKind::Link, action: "link:".into() }];
        let mut button = wire::ViewNode::new(wire::NodeKind::Container);
        button.on = vec![wire::Handler { event: wire::EventKind::Click, action: "copy:1".into() }];
        let mut root = wire::ViewNode::new(wire::NodeKind::Container);
        root.children = vec![0, 1];
        let hotspots = ["node:A".to_owned()];
        let actions = Actions::of(&[md, button, root], &hotspots);
        assert!(actions.allows("copy:1"));
        assert!(actions.allows("node:A"));
        assert!(actions.allows("link:mention:task:T-1"));
        assert!(!actions.allows("copy:2"));
        assert!(!actions.allows("copy:1 "));
        assert!(!actions.allows("link:mention:task:T-2"), "a link the markdown doesn't have");
        assert!(!actions.allows("link:"));
        assert!(!actions.allows("link"));
    }

    #[test]
    fn only_nodes_drawn_from_the_root_count() {
        use wire::{EventKind as E, Handler, NodeKind as K, ViewNode};
        let with = |kind, on: &[(E, &str)], children: Vec<u32>| {
            let mut node = ViewNode::new(kind);
            node.on = on.iter().map(|&(event, a)| Handler { event, action: a.into() }).collect();
            node.children = children;
            node
        };
        let input = |id: &str| K::TextInput {
            id: id.into(),
            placeholder: String::new(),
            max_lines: 1,
            value: None,
            edit: 0,
            reset: 0,
            intercept: vec!["enter".into()],
        };
        let nodes = [
            with(input("orphan"), &[(E::Drop, "orphan")], vec![]),
            with(input("drawn"), &[(E::Drop, "drawn"), (E::Click, "go")], vec![]),
            // A child out of range or met twice is skipped, not followed.
            with(K::Container, &[], vec![1, 1, 99]),
        ];
        let actions = Actions::of(&nodes, []);
        assert!(actions.has(E::Drop, "drawn") && actions.allows("go"));
        assert!(!actions.has(E::Drop, "orphan"));
        let named = Named::of(&nodes);
        assert!(named.inputs.contains("drawn") && !named.inputs.contains("orphan"));
        assert!(!named.intercepts.contains_key("orphan"));
        assert!(Actions::of(&[], []).exact.is_empty());
    }

    #[test]
    fn a_halo_takes_no_events() {
        let mut halo = node(t::NodeKind::Container);
        halo.style = vec![t::Style::Halo(t::Halo {
            target: "x".into(),
            color: t::Color::Token("accent".into()),
            reach: 8.,
            radius: 0.,
            clip: None,
        })];
        halo.on = vec![t::Handler { event: t::EventKind::Click, action: "halo".into() }];
        halo.tooltip = Some("tip".into());
        halo.children = vec![0];
        let child = node(t::NodeKind::Container);
        let converted = tree(&[child, halo], &mut Images::default(), Detail::default(), &[]);
        let halo = &converted.nodes[1];
        assert!(halo.on.is_empty() && halo.children.is_empty() && halo.tooltip.is_none());
    }

    #[test]
    fn drawn_follows_the_renderer() {
        use t::EventKind as E;
        let with = |kind, children: Vec<u32>, on: &[(E, &str)]| {
            let mut n = node(kind);
            n.children = children;
            n.on = on.iter().map(|&(event, a)| t::Handler { event, action: a.into() }).collect();
            n
        };
        let split = t::NodeKind::Split(t::SplitSpec {
            id: "s".into(),
            axis: t::Axis::Horizontal,
            sizes: vec![],
            min_size: 0.,
            titles: vec![],
        });
        let nodes = [
            with(t::NodeKind::Container, vec![], &[]), // 0: in the overlay
            with(t::NodeKind::Overlay(t::OverlayAnchor::BelowLeft), vec![0], &[]),
            with(t::NodeKind::Container, vec![], &[]), // 2: in the split
            with(split, vec![2], &[]),
            with(t::NodeKind::Container, vec![], &[]), // 4: in the slider
            with(t::NodeKind::Container, vec![4], &[(E::Click, "idle:1")]),
            with(t::NodeKind::Container, vec![], &[]), // 6: in a markdown node
            with(t::NodeKind::Markdown("m".into()), vec![6], &[]),
            with(t::NodeKind::Container, vec![1, 3, 5, 7], &[]),
        ];
        let sliders = [("idle".to_owned(), 4)];
        assert_eq!(
            drawn(&nodes, &sliders, true),
            [true, true, true, true, false, true, false, true, true]
        );
        assert!(drawn(&nodes, &[], true)[4], "not a slider without the plugin's sliders");
        assert!(drawn(&nodes, &sliders, false).iter().all(|d| *d), "a phone draws every child");
    }

    #[test]
    fn a_halo_names_no_picture_or_scene() {
        let halo = |kind| {
            let mut n = node(kind);
            n.style = vec![t::Style::Halo(t::Halo {
                target: "x".into(),
                color: t::Color::Token("accent".into()),
                reach: 8.,
                radius: 0.,
                clip: None,
            })];
            n.children = vec![];
            n
        };
        let mut root = node(t::NodeKind::Container);
        root.children = vec![0, 1];
        let nodes = [
            halo(t::NodeKind::Image(format!("{}chart", vector::PREFIX))),
            halo(t::NodeKind::Image("/Users/me/a.png".into())),
            root,
        ];
        let out = tree(&nodes, &mut Images::default(), Detail { desktop: true, events: true }, &[]);
        assert!(out.scenes.is_empty() && out.images.is_empty());
        assert_eq!(out.nodes[0].kind, wire::NodeKind::Container);
        assert_eq!(out.nodes[1].kind, wire::NodeKind::Container);
    }

    #[test]
    fn a_phone_gets_overlays_under_text_and_a_desktop_view_never() {
        let mut overlay = node(t::NodeKind::Overlay(t::OverlayAnchor::BelowLeft));
        overlay.on = vec![t::Handler { event: t::EventKind::Click, action: "pick".into() }];
        let picture = node(t::NodeKind::Image("/Users/me/a.png".into()));
        let mut text =
            node(t::NodeKind::Text(t::TextSpec { content: "t".into(), selectable: false }));
        text.children = vec![0, 1];
        let mut root = node(t::NodeKind::Container);
        root.children = vec![2];
        let nodes = [overlay, picture, text, root];
        let phone = tree(&nodes, &mut Images::default(), Detail::default(), &[]);
        assert!(matches!(phone.nodes[0].kind, wire::NodeKind::Overlay(_)));
        assert!(Actions::of(&phone.nodes, []).allows("pick"));
        assert_eq!(phone.images.len(), 1);
        // A desktop view draws as this Mac does, with payload events or
        // without (`DesktopViews` alone).
        for events in [true, false] {
            let detail = Detail { desktop: true, events };
            let desktop = tree(&nodes, &mut Images::default(), detail, &[]);
            assert_eq!(desktop.nodes[0].kind, wire::NodeKind::Container, "this Mac draws none");
            assert_eq!(desktop.nodes[1].kind, wire::NodeKind::Container);
            assert!(!Actions::of(&desktop.nodes, []).allows("pick"), "events: {events}");
            assert!(desktop.images.is_empty(), "events: {events}");
        }
    }
}
