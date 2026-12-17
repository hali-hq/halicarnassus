//! A paired computer's view trees and vector scenes (the protocol's schema,
//! `hal_remote_proto::view`) as this app's renderer takes them (WIT
//! `node`s): the other way from `src/remote/view_nodes.rs`. Pure.
//!
//! Nothing converted names anything on this Mac:
//! - a picture becomes the handle of the server's image ref
//!   ([`super::images::view_handle`]), drawn from memory, never a file;
//! - a vector scene keeps its name: the view looks it up among its own
//!   server's and plugin's scenes, not this app's;
//! - terminals and files keep the server's process name and file number:
//!   the view draws them through read-only adapters that ask that server,
//!   never this app's PTYs or open files.
//!
//! Hover and drag and drop handlers are used with `DesktopEvents`. Finder
//! drops stay local, even if a server includes one in a tree.

use hal_remote_proto::view as wire;

use crate::plugins::runtime::t;

/// `nodes` from server `server` as WIT nodes. Unknown kinds become empty
/// boxes (without children, as the protocol says); unknown styles go.
pub fn tree(server: &str, nodes: &[wire::ViewNode], events: bool) -> Vec<t::Node> {
    nodes.iter().map(|node| self::node(server, node, events)).collect()
}

fn node(server: &str, node: &wire::ViewNode, events: bool) -> t::Node {
    use wire::NodeKind as K;
    let mut children = node.children.clone();
    let kind = match &node.kind {
        // An older server's terminal and file view have nothing to ask for.
        K::Container | K::Terminal | K::FileView => t::NodeKind::Container,
        K::Text { content, selectable } => {
            t::NodeKind::Text(t::TextSpec { content: content.clone(), selectable: *selectable })
        }
        K::Markdown(text) => t::NodeKind::Markdown(text.clone()),
        K::WebMarkdown(text) => t::NodeKind::WebMarkdown(text.clone()),
        K::Icon(name) => t::NodeKind::Icon(name.clone()),
        K::Image(image) => t::NodeKind::Image(super::images::view_handle(server, image)),
        K::Vector(name) => t::NodeKind::Image(format!("{}{name}", crate::plugins::vector::PREFIX)),
        K::Spinner => t::NodeKind::Spinner,
        K::TextInput { id, placeholder, max_lines, intercept, .. } => {
            t::NodeKind::TextInput(t::InputSpec {
                id: id.clone(),
                placeholder: placeholder.clone(),
                // Keys a plugin intercepts cross only with `DesktopEvents`.
                intercept: if events { intercept.clone() } else { Vec::new() },
                max_lines: *max_lines,
            })
        }
        // A list without rows the server sends draws nothing it could ask for.
        K::List { id, items, follow_tail, rows } => t::NodeKind::List(t::ListSpec {
            id: id.clone(),
            items: if *rows { items.clone() } else { Vec::new() },
            follow_tail: *follow_tail,
            report_seen: false,
        }),
        K::Slot { show, id, props } => t::NodeKind::Slot(t::SlotSpec {
            show: show.clone(),
            id: id.clone(),
            props: props.clone().unwrap_or_default(),
        }),
        K::Overlay(anchor) => t::NodeKind::Overlay(match anchor {
            wire::OverlayAnchor::BelowLeft | wire::OverlayAnchor::Unknown => {
                t::OverlayAnchor::BelowLeft
            }
            wire::OverlayAnchor::BelowRight => t::OverlayAnchor::BelowRight,
            wire::OverlayAnchor::AboveLeft => t::OverlayAnchor::AboveLeft,
            wire::OverlayAnchor::AboveRight => t::OverlayAnchor::AboveRight,
        }),
        K::TerminalText { process } => {
            t::NodeKind::Terminal(t::TerminalSpec { process: process.clone(), font_size: None })
        }
        K::FileText { file, line_numbers } => t::NodeKind::FileView(t::FileViewSpec {
            file: *file,
            line_numbers: *line_numbers,
            font_size: None,
        }),
        K::Split { id, horizontal, sizes, titles, min_size } => t::NodeKind::Split(t::SplitSpec {
            id: id.clone(),
            axis: if *horizontal { t::Axis::Horizontal } else { t::Axis::Vertical },
            sizes: sizes.clone(),
            min_size: if events { min_size.max(0.) } else { 0. },
            titles: titles.clone(),
        }),
        K::Unknown(_) => {
            children.clear();
            t::NodeKind::Container
        }
    };
    t::Node {
        kind,
        id: node.id.clone(),
        style: node.style.iter().filter_map(style).collect(),
        hover: node.hover.iter().filter_map(style).collect(),
        children,
        on: node
            .on
            .iter()
            .filter_map(|h| {
                Some(t::Handler { event: event(h.event, events)?, action: h.action.clone() })
            })
            .collect(),
        tooltip: node.tooltip.clone(),
    }
}

/// Events a remote view can send back on this connection.
fn event(event: wire::EventKind, events: bool) -> Option<t::EventKind> {
    use wire::EventKind as E;
    Some(match event {
        E::Click => t::EventKind::Click,
        E::ClickOutside => t::EventKind::ClickOutside,
        E::RightClick => t::EventKind::RightClick,
        E::Link => t::EventKind::Link,
        E::CmdClick => t::EventKind::CmdClick,
        E::MiddleClick => t::EventKind::MiddleClick,
        E::Hover if events => t::EventKind::Hover,
        E::Drag if events => t::EventKind::Drag,
        E::Drop if events => t::EventKind::Drop,
        E::DragReference if events => t::EventKind::DragReference,
        E::DropReference if events => t::EventKind::DropReference,
        E::DropFiles
        | E::Hover
        | E::Drag
        | E::Drop
        | E::DragReference
        | E::DropReference
        | E::Unknown => return None,
    })
}

pub fn color(color: &wire::Color) -> t::Color {
    match color {
        wire::Color::Token(name) => t::Color::Token(name.clone()),
        wire::Color::Rgba(rgba) => t::Color::Rgba(*rgba),
        wire::Color::Faded(name, alpha) => t::Color::Faded((name.clone(), *alpha)),
        wire::Color::Unknown(_) => t::Color::Token("text".into()),
    }
}

fn length(length: &wire::Length) -> t::Length {
    match *length {
        wire::Length::Px(v) => t::Length::Px(v),
        wire::Length::Fraction(v) => t::Length::Fraction(v),
        _ => t::Length::Auto,
    }
}

fn align(align: wire::Align) -> t::Align {
    match align {
        wire::Align::Start => t::Align::Start,
        wire::Align::Center => t::Align::Center,
        wire::Align::End => t::Align::End,
        wire::Align::Baseline => t::Align::Baseline,
        _ => t::Align::Stretch,
    }
}

fn weight(weight: wire::Weight) -> t::Weight {
    match weight {
        wire::Weight::Light => t::Weight::Light,
        wire::Weight::Medium => t::Weight::Medium,
        wire::Weight::Semibold => t::Weight::Semibold,
        wire::Weight::Bold => t::Weight::Bold,
        _ => t::Weight::Normal,
    }
}

fn style(style: &wire::Style) -> Option<t::Style> {
    use t::Style as S;
    use wire::Style as W;
    Some(match style {
        W::FlexRow => S::FlexRow,
        W::FlexCol => S::FlexCol,
        W::FlexWrap => S::FlexWrap,
        W::Grow(v) => S::Grow(*v),
        W::Shrink(v) => S::Shrink(*v),
        W::Gap(v) => S::Gap(*v),
        W::Items(a) => S::Items(align(*a)),
        W::Justify(j) => S::Justify(match j {
            wire::Justify::Start | wire::Justify::Unknown => t::Justify::Start,
            wire::Justify::Center => t::Justify::Center,
            wire::Justify::End => t::Justify::End,
            wire::Justify::Between => t::Justify::Between,
            wire::Justify::Around => t::Justify::Around,
        }),
        W::SelfAlign(a) => S::SelfAlign(align(*a)),
        W::W(l) => S::W(length(l)),
        W::H(l) => S::H(length(l)),
        W::MinW(l) => S::MinW(length(l)),
        W::MinH(l) => S::MinH(length(l)),
        W::MaxW(l) => S::MaxW(length(l)),
        W::MaxH(l) => S::MaxH(length(l)),
        W::AspectRatio(v) => S::AspectRatio(*v),
        W::P(v) => S::P(*v),
        W::Px(v) => S::Px(*v),
        W::Py(v) => S::Py(*v),
        W::Pt(v) => S::Pt(*v),
        W::Pr(v) => S::Pr(*v),
        W::Pb(v) => S::Pb(*v),
        W::Pl(v) => S::Pl(*v),
        W::M(v) => S::M(*v),
        W::Mx(v) => S::Mx(*v),
        W::My(v) => S::My(*v),
        W::Mt(v) => S::Mt(*v),
        W::Mr(v) => S::Mr(*v),
        W::Mb(v) => S::Mb(*v),
        W::Ml(v) => S::Ml(*v),
        W::Absolute => S::Absolute,
        W::Relative => S::Relative,
        W::Top(v) => S::Top(*v),
        W::Right(v) => S::Right(*v),
        W::Bottom(v) => S::Bottom(*v),
        W::Left(v) => S::Left(*v),
        W::Inset(v) => S::Inset(*v),
        W::OverflowHidden => S::OverflowHidden,
        W::ScrollY => S::ScrollY,
        W::ScrollX => S::ScrollX,
        W::ScrollXOnly => S::ScrollXOnly,
        W::Bg(c) => S::Bg(color(c)),
        W::BgGradient(g) => S::BgGradient(t::LinearGradient {
            angle: g.angle,
            start: color(&g.start),
            start_at: g.start_at,
            end: color(&g.end),
            end_at: g.end_at,
        }),
        W::Border(v) => S::Border(*v),
        W::BorderT(v) => S::BorderT(*v),
        W::BorderR(v) => S::BorderR(*v),
        W::BorderB(v) => S::BorderB(*v),
        W::BorderL(v) => S::BorderL(*v),
        W::BorderColor(c) => S::BorderColor(color(c)),
        W::Rounded(v) => S::Rounded(*v),
        W::Shadow => S::Shadow,
        W::Opacity(v) => S::Opacity(*v),
        W::ObjectCover => S::ObjectCover,
        W::PanZoom => S::PanZoom,
        W::TextColor(c) => S::TextColor(color(c)),
        W::TextSize(v) => S::TextSize(*v),
        W::FontWeight(w) => S::FontWeight(weight(*w)),
        W::Mono => S::Mono,
        W::Italic => S::Italic,
        W::LineHeight(v) => S::LineHeight(*v),
        W::Truncate => S::Truncate,
        W::TextCenter => S::TextCenter,
        W::TextRight => S::TextRight,
        W::Nowrap => S::Nowrap,
        W::Underline => S::Underline,
        W::Strikethrough => S::Strikethrough,
        W::Cursor(c) => S::Cursor(match c {
            wire::CursorStyle::Arrow => t::CursorStyle::Arrow,
            wire::CursorStyle::Pointer => t::CursorStyle::Pointer,
            wire::CursorStyle::Text => t::CursorStyle::Text,
            wire::CursorStyle::ResizeCol => t::CursorStyle::ResizeCol,
            wire::CursorStyle::ResizeRow => t::CursorStyle::ResizeRow,
            wire::CursorStyle::Unknown => return None,
        }),
        W::Unknown(_) => return None,
    })
}

/// A server's vector scene as this app draws one.
pub fn scene(scene: &wire::VectorScene) -> t::VectorScene {
    let paint = |p: &wire::VectorPaint| t::VectorPaint {
        fill: p.fill.as_ref().map(color),
        stroke: p.stroke.as_ref().map(color),
        stroke_width: p.stroke_width,
        dash: p.dash,
    };
    let shapes = (scene.shapes.iter())
        .filter_map(|shape| {
            Some(match shape {
                wire::VectorShape::Path(p) => t::VectorShape::Path(t::VectorPath {
                    start: p.start,
                    segments: (p.segments.iter())
                        .filter_map(|s| match s {
                            wire::VectorSegment::LineTo(to) => Some(t::VectorSegment::LineTo(*to)),
                            wire::VectorSegment::CubicTo(c) => Some(t::VectorSegment::CubicTo(*c)),
                            wire::VectorSegment::Unknown(_) => None,
                        })
                        .collect(),
                    closed: p.closed,
                    arrow: p.arrow,
                    paint: paint(&p.paint),
                }),
                wire::VectorShape::Rect(r) => t::VectorShape::Rect(t::VectorRect {
                    x: r.x,
                    y: r.y,
                    w: r.w,
                    h: r.h,
                    radius: r.radius,
                    paint: paint(&r.paint),
                }),
                wire::VectorShape::Circle(c) => t::VectorShape::Circle(t::VectorCircle {
                    x: c.x,
                    y: c.y,
                    radius: c.radius,
                    paint: paint(&c.paint),
                }),
                wire::VectorShape::Text(text) => t::VectorShape::Text(t::VectorText {
                    x: text.x,
                    y: text.y,
                    content: text.content.clone(),
                    size: text.size,
                    color: color(&text.color),
                    weight: weight(text.weight),
                    mono: text.mono,
                    align: match text.align {
                        wire::VectorAlign::Center => t::VectorAlign::Center,
                        wire::VectorAlign::End => t::VectorAlign::End,
                        _ => t::VectorAlign::Start,
                    },
                }),
                wire::VectorShape::Hotspot(h) => t::VectorShape::Hotspot(t::VectorHotspot {
                    x: h.x,
                    y: h.y,
                    w: h.w,
                    h: h.h,
                    radius: h.radius,
                    action: h.action.clone(),
                    tooltip: h.tooltip.clone(),
                }),
                wire::VectorShape::Unknown(_) => return None,
            })
        })
        .collect();
    t::VectorScene {
        width: scene.width,
        height: scene.height,
        shapes,
        fit: match scene.fit {
            wire::VectorFit::Contain => t::VectorFit::Contain,
            _ => t::VectorFit::Stretch,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: &str = "0123456789abcdef";

    #[test]
    fn nothing_converted_names_this_macs_files_or_processes() {
        let image =
            wire::ViewNode::new(wire::NodeKind::Image(hal_remote_proto::ImageRef("a.png".into())));
        let nodes = tree(S, &[image], false);
        let t::NodeKind::Image(path) = &nodes[0].kind else { panic!("{:?}", nodes[0].kind) };
        assert!(crate::computers::ids::is_remote(path), "{path}");
        assert!(crate::computers::ids::refuse_path(path).is_err());
        // An older server's terminal and file view have nothing to read.
        let old = tree(S, &[wire::ViewNode::new(wire::NodeKind::Terminal)], false);
        assert!(matches!(old[0].kind, t::NodeKind::Container));
    }

    #[test]
    fn payload_handlers_intercepts_and_minimums_require_the_grant() {
        use wire::EventKind as E;
        let input = wire::ViewNode::new(wire::NodeKind::TextInput {
            id: "filter".into(),
            placeholder: String::new(),
            max_lines: 1,
            value: Some(String::new()),
            edit: 0,
            reset: 0,
            intercept: vec!["down".into()],
        });
        let mut row = wire::ViewNode::new(wire::NodeKind::Container);
        row.on = [
            E::Click,
            E::DropFiles,
            E::Hover,
            E::Drag,
            E::Drop,
            E::DragReference,
            E::DropReference,
        ]
        .into_iter()
        .map(|event| wire::Handler { event, action: "go".into() })
        .collect();
        let mut split = wire::ViewNode::new(wire::NodeKind::Split {
            id: "s".into(),
            horizontal: true,
            sizes: vec![1., 1.],
            titles: vec![],
            min_size: 60.,
        });
        split.children = vec![0, 1];
        let nodes = [input, row, split];
        let old = tree(S, &nodes, false);
        let new = tree(S, &nodes, true);
        assert!(matches!(&old[0].kind, t::NodeKind::TextInput(spec) if spec.intercept.is_empty()));
        assert!(matches!(&new[0].kind, t::NodeKind::TextInput(spec) if spec.intercept == ["down"]));
        assert!(matches!(&old[2].kind, t::NodeKind::Split(spec) if spec.min_size == 0.));
        assert!(matches!(&new[2].kind, t::NodeKind::Split(spec) if spec.min_size == 60.));
        use t::EventKind as T;
        let kinds = |node: &t::Node| node.on.iter().map(|h| h.event).collect::<Vec<_>>();
        assert_eq!(kinds(&old[1]), [T::Click]);
        assert_eq!(
            kinds(&new[1]),
            [T::Click, T::Hover, T::Drag, T::Drop, T::DragReference, T::DropReference]
        );
    }

    #[test]
    fn cursors_come_back_in_style_and_hover_and_unknown_ones_are_skipped() {
        use t::CursorStyle as T;
        use wire::CursorStyle as W;
        let all = [
            (W::Arrow, T::Arrow),
            (W::Pointer, T::Pointer),
            (W::Text, T::Text),
            (W::ResizeCol, T::ResizeCol),
            (W::ResizeRow, T::ResizeRow),
        ];
        for (wire_cursor, plugin) in all {
            let mut tab = wire::ViewNode::new(wire::NodeKind::Container);
            tab.style = vec![wire::Style::Cursor(wire_cursor), wire::Style::Gap(2.)];
            tab.hover = vec![wire::Style::Cursor(wire_cursor)];
            let nodes = tree(S, &[tab], false);
            assert!(
                matches!(&nodes[0].style[..], [t::Style::Cursor(c), t::Style::Gap(_)] if *c == plugin),
                "{:?}",
                nodes[0].style
            );
            assert!(
                matches!(&nodes[0].hover[..], [t::Style::Cursor(c)] if *c == plugin),
                "{:?}",
                nodes[0].hover
            );
        }
        // A newer computer's cursor, or style, is skipped; the rest stays.
        let node: wire::ViewNode = serde_json::from_value(serde_json::json!({
            "kind": {"t": "container"},
            "style": [{"t": "cursor", "v": "grab"}, {"t": "blur", "v": 4}, {"t": "gap", "v": 2}],
            "hover": [{"t": "cursor", "v": "grab"}],
        }))
        .unwrap();
        let nodes = tree(S, &[node], false);
        assert!(matches!(&nodes[0].style[..], [t::Style::Gap(_)]), "{:?}", nodes[0].style);
        assert!(nodes[0].hover.is_empty());
        // An older computer's tree has no cursor: none, as before.
        let old: wire::ViewNode =
            serde_json::from_value(serde_json::json!({"kind": {"t": "container"}})).unwrap();
        let nodes = tree(S, &[old], false);
        assert!(nodes[0].style.is_empty() && nodes[0].hover.is_empty());
    }

    #[test]
    fn an_unknown_kind_is_an_empty_box() {
        let mut node: wire::ViewNode =
            serde_json::from_str(r#"{"kind":{"t":"hologram","v":1},"children":[0]}"#).unwrap();
        node.children = vec![0];
        let nodes = tree(S, &[node], false);
        assert!(matches!(nodes[0].kind, t::NodeKind::Container));
        assert!(nodes[0].children.is_empty());
    }
}
