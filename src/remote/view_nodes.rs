//! A plugin's tree (WIT `node`s) and vector scenes in the remote protocol's
//! own schema (`hal_remote_proto::view`), so the plugin contract can grow
//! without breaking phones built earlier. Pure: what the tree names that
//! needs the Mac (pictures, scenes) comes back for the caller to deal with.

use std::path::Path;

use hal_remote_proto::view as wire;

use super::convert::Images;
use crate::plugins::runtime::t;
use crate::plugins::vector;

/// A tree in the protocol's schema, and what it needs from the Mac.
pub struct Converted {
    pub nodes: Vec<wire::ViewNode>,
    /// The vector scenes it shows, by name, each once.
    pub scenes: Vec<String>,
}

/// `nodes` (a checked tree) as the protocol has them. Pictures become refs
/// the connection may fetch (`images`); `thumbnail:` and `scoped-image:`
/// pictures are their files. A picture the phone can't have (not an
/// absolute path to an image) becomes an empty box. `hover`: keep the
/// nodes' hover styles, for a desktop view (a computer granted
/// `DesktopViews` paints them); a phone's trees never have them.
pub fn tree(nodes: &[t::Node], images: &mut Images, hover: bool) -> Converted {
    let mut scenes: Vec<String> = Vec::new();
    let nodes = nodes
        .iter()
        .map(|node| {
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
                        match images.file(Path::new(file)) {
                            Some(image) => wire::NodeKind::Image(image),
                            None => wire::NodeKind::Container,
                        }
                    }
                }
                kind => node_kind(kind),
            };
            // A halo draws nothing else and takes no room (see the WIT).
            let halo = node.style.iter().any(|s| matches!(s, t::Style::Halo(_)));
            wire::ViewNode {
                kind: if halo { wire::NodeKind::Container } else { kind },
                id: node.id.clone(),
                style: if halo {
                    Vec::new()
                } else {
                    node.style.iter().filter_map(style).collect()
                },
                hover: if hover && !halo {
                    node.hover.iter().filter_map(style).collect()
                } else {
                    Vec::new()
                },
                children: if halo { Vec::new() } else { node.children.clone() },
                on: node
                    .on
                    .iter()
                    .filter_map(|h| {
                        Some(wire::Handler { event: event(h.event)?, action: h.action.clone() })
                    })
                    .collect(),
                tooltip: node.tooltip.clone(),
                images: match &node.kind {
                    t::NodeKind::WebMarkdown(text) if !halo => images.web_markdown(text),
                    _ => Vec::new(),
                },
            }
        })
        .collect();
    Converted { nodes, scenes }
}

fn node_kind(kind: &t::NodeKind) -> wire::NodeKind {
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
        },
    }
}

fn event(event: t::EventKind) -> Option<wire::EventKind> {
    use wire::EventKind as E;
    Some(match event {
        t::EventKind::Click => E::Click,
        t::EventKind::ClickOutside => E::ClickOutside,
        t::EventKind::RightClick => E::RightClick,
        t::EventKind::Link => E::Link,
        t::EventKind::CmdClick => E::CmdClick,
        t::EventKind::MiddleClick => E::MiddleClick,
        // Nothing a phone does: left out, so their actions can't be fired.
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

/// The actions a phone may fire in a tree: its handlers' (each node's,
/// exactly), its scenes' hotspots', and for a markdown node's `link`
/// handler, that action followed by a link the markdown has.
#[derive(Debug, Default)]
pub struct Actions {
    exact: std::collections::HashSet<String>,
    /// A `link` handler's action and the markdown it's on.
    links: Vec<(String, String)>,
}

impl Actions {
    /// `hotspots`: the actions of the hotspots in the scenes it shows.
    pub fn of<'a>(
        nodes: &[wire::ViewNode],
        hotspots: impl IntoIterator<Item = &'a String>,
    ) -> Self {
        let mut actions = Actions::default();
        for node in nodes {
            for h in &node.on {
                if h.event == wire::EventKind::Link {
                    if let wire::NodeKind::Markdown(md) | wire::NodeKind::WebMarkdown(md) =
                        &node.kind
                    {
                        actions.links.push((h.action.clone(), md.clone()));
                    }
                } else {
                    actions.exact.insert(h.action.clone());
                }
            }
        }
        actions.exact.extend(hotspots.into_iter().cloned());
        actions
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

/// What a converted tree names that the phone may ask about: its text
/// inputs, its lists' keys, the processes its terminals show, the files
/// it shows and the panels its slots mount.
#[derive(Debug, Default)]
pub struct Named {
    pub inputs: std::collections::HashSet<String>,
    pub lists: std::collections::HashMap<String, std::collections::HashSet<String>>,
    pub processes: std::collections::HashSet<String>,
    pub files: std::collections::HashSet<u32>,
    /// Its slots: id, what each shows and with what props.
    pub slots: Vec<(String, String, String)>,
}

impl Named {
    pub fn of(nodes: &[wire::ViewNode]) -> Self {
        let mut named = Named::default();
        for node in nodes {
            match &node.kind {
                wire::NodeKind::TextInput { id, .. } => {
                    named.inputs.insert(id.clone());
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
        let out = tree(&nodes, &mut images, false);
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
        assert_eq!(images.get(image), Some(Path::new("/Users/me/a.png")));
        assert_eq!(out.nodes[3].kind, wire::NodeKind::Container, "not a path the phone may have");
        let [web] = &out.nodes[5].images[..] else { panic!("{:?}", out.nodes[5]) };
        assert_eq!(web.target, "https://x.y/p1.svg");
        assert_eq!(images.web_url(&web.image), Some("https://x.y/p1.svg"));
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
        let hotspots = ["node:A".to_owned()];
        let actions = Actions::of(&[md, button], &hotspots);
        assert!(actions.allows("copy:1"));
        assert!(actions.allows("node:A"));
        assert!(actions.allows("link:mention:task:T-1"));
        assert!(!actions.allows("copy:2"));
        assert!(!actions.allows("copy:1 "));
        assert!(!actions.allows("link:mention:task:T-2"), "a link the markdown doesn't have");
        assert!(!actions.allows("link:"));
        assert!(!actions.allows("link"));
    }
}
