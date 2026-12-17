use hal_remote_proto::view::{
    Color, EventKind, Gradient, Handler, Length, NodeKind, Other, Style, VectorFit, VectorPaint,
    VectorScene, VectorShape, VectorText, ViewNode, Weight,
};

use super::*;
use crate::markdown::MdSpan;

const TEXT: u32 = 0xeeee_eeff;
const ACCENT: u32 = 0xd8bc_8cff;
const MUTED: u32 = 0x8888_88ff;

fn theme() -> Theme {
    Theme::new(
        [
            ("text".to_owned(), TEXT),
            ("accent".to_owned(), ACCENT),
            ("text_muted".to_owned(), MUTED),
        ]
        .into(),
        true,
    )
}

fn build(nodes: &[ViewNode]) -> UiTree {
    build_with(nodes, &HashMap::new())
}

/// With the core's text for some inputs.
fn build_with(nodes: &[ViewNode], inputs: &HashMap<String, String>) -> UiTree {
    let theme = theme();
    let version = |name: &str| (name == "d").then_some(7);
    let cx = TreeContext { plugin: "me.p", scene_version: &version, theme: &theme, inputs };
    ui_tree(1, 1, nodes, &cx)
}

fn node(kind: NodeKind, style: Vec<Style>, children: Vec<u32>) -> ViewNode {
    ViewNode { style, children, ..ViewNode::new(kind) }
}

fn text(content: &str) -> NodeKind {
    NodeKind::Text { content: content.into(), selectable: false }
}

/// The node under the root at `path`.
fn at<'t>(tree: &'t UiTree, path: &[usize]) -> &'t UiNode {
    let mut n = &tree.nodes[tree.root as usize];
    for &i in path {
        n = &tree.nodes[n.children[i] as usize];
    }
    n
}

#[test]
fn styles_fold_in_order_later_winning() {
    let tree = build(&[node(
        NodeKind::Container,
        vec![
            Style::FlexRow,
            Style::P(4.0),
            Style::Pl(8.0),
            Style::FlexCol,
            Style::W(Length::Px(10.0)),
            Style::W(Length::Unknown(Other)),
            Style::Gap(2.0),
            Style::Unknown(Other),
            Style::Bg(Color::Token("accent".into())),
            Style::BgGradient(Gradient {
                angle: 90.0,
                start: Color::Token("accent".into()),
                start_at: 0.0,
                end: Color::Faded("accent".into(), 0.0),
                end_at: 1.0,
            }),
            Style::Inset(3.0),
            Style::Absolute,
        ],
        vec![],
    )]);
    let s = &at(&tree, &[]).style;
    assert_eq!(s.direction, UiDirection::Column);
    assert_eq!(s.padding, UiSides { top: 4.0, right: 4.0, bottom: 4.0, left: 8.0 });
    // An unknown length leaves the one before.
    assert_eq!(s.width, Some(UiLength::Points { value: 10.0 }));
    assert_eq!(s.gap, 2.0);
    assert_eq!(
        s.background,
        Some(UiBackground::Gradient {
            angle: 90.0,
            start: ACCENT,
            start_at: 0.0,
            end: ACCENT & 0xffff_ff00,
            end_at: 1.0
        })
    );
    assert_eq!((s.position, s.top, s.left), (UiPosition::Absolute, Some(3.0), Some(3.0)));
}

#[test]
fn a_cursor_style_changes_nothing_on_a_phone() {
    use hal_remote_proto::view::CursorStyle;
    let plain = build(&[node(NodeKind::Container, vec![Style::Gap(2.0)], vec![])]);
    let pointed = build(&[node(
        NodeKind::Container,
        vec![
            Style::Cursor(CursorStyle::Pointer),
            Style::Gap(2.0),
            Style::Cursor(CursorStyle::Unknown),
        ],
        vec![],
    )]);
    assert_eq!(at(&pointed, &[]).style, at(&plain, &[]).style);
}

#[test]
fn text_styles_are_inherited_and_colors_resolved() {
    let leaf = node(text("hi"), vec![Style::FontWeight(Weight::Bold)], vec![]);
    let inner = node(
        NodeKind::Container,
        vec![
            Style::TextColor(Color::Faded("text-muted".into(), 0.5)),
            Style::BorderColor(Color::Token("current".into())),
        ],
        vec![0],
    );
    let root = node(
        NodeKind::Container,
        vec![Style::Mono, Style::TextSize(12.0), Style::TextCenter, Style::P(1.0)],
        vec![1],
    );
    let tree = build(&[leaf, inner, root]);
    assert_eq!(at(&tree, &[]).style.text.color, TEXT, "the theme's text color at the top");
    let inner = &at(&tree, &[0]).style;
    let muted = (MUTED & 0xffff_ff00) | 0x80;
    assert_eq!(inner.text.color, muted);
    assert_eq!(inner.border_color, Some(muted), "`current` is this node's text color");
    assert_eq!(inner.padding, UiSides::default(), "padding isn't inherited");
    let leaf = &at(&tree, &[0, 0]).style.text;
    assert_eq!(leaf.color, muted);
    assert!(leaf.mono);
    assert_eq!(leaf.size, Some(12.0));
    assert_eq!(leaf.align, UiTextAlign::Center);
    assert_eq!(leaf.weight, UiWeight::Bold);
}

#[test]
fn unknown_tokens_fall_back_to_the_text_color_or_nothing() {
    let tree = build(&[node(
        text("x"),
        vec![
            Style::TextColor(Color::Token("nope".into())),
            Style::Bg(Color::Token("nope".into())),
            Style::BorderColor(Color::Unknown(Other)),
        ],
        vec![],
    )]);
    let s = &at(&tree, &[]).style;
    assert_eq!(s.text.color, TEXT);
    assert_eq!(s.background, Some(UiBackground::Color { rgba: 0 }));
    assert_eq!(s.border_color, Some(TEXT));
}

#[test]
fn unknown_and_unsupported_kinds_drop_their_children() {
    let tree = build(&[
        node(text("inside"), vec![], vec![]),
        node(NodeKind::Unknown(Other), vec![], vec![0]),
        // An older Mac's list: it sends no rows.
        node(
            NodeKind::List { id: "l".into(), items: vec![], follow_tail: false, rows: false },
            vec![],
            vec![0],
        ),
        node(NodeKind::WebMarkdown("**b**".into()), vec![], vec![]),
        node(NodeKind::Container, vec![], vec![1, 2, 3]),
    ]);
    assert_eq!(at(&tree, &[0]).kind, UiKind::Unsupported { what: "unknown".into() });
    assert!(at(&tree, &[0]).children.is_empty());
    assert_eq!(at(&tree, &[1]).kind, UiKind::Unsupported { what: "list".into() });
    assert!(matches!(at(&tree, &[2]).kind, UiKind::Markdown { .. }));
    // The text under them isn't anywhere.
    assert_eq!(tree.nodes.len(), 4);
}

#[test]
fn bad_indices_cycles_and_shared_nodes_are_placed_once() {
    // 0 names itself and the root; 1 is named twice; 9 doesn't exist.
    let tree = build(&[
        node(NodeKind::Container, vec![], vec![0, 2, 1]),
        node(text("shared"), vec![], vec![]),
        node(NodeKind::Container, vec![], vec![0, 1, 1, 9]),
    ]);
    assert_eq!(tree.nodes.len(), 3);
    let root = at(&tree, &[]);
    // Depth first: 0 names 1 before the root's second child does.
    assert_eq!(root.children.len(), 1);
    assert_eq!(
        at(&tree, &[0, 0]).kind,
        UiKind::Text { content: "shared".into(), selectable: false }
    );
    // Every child index is in range.
    for n in &tree.nodes {
        assert!(n.children.iter().all(|&c| (c as usize) < tree.nodes.len()));
    }
    // An empty tree is an empty box.
    assert_eq!(build(&[]).nodes.len(), 1);
}

#[test]
fn deep_trees_are_cut_short() {
    let mut nodes = vec![node(text("bottom"), vec![], vec![])];
    for i in 0..200u32 {
        nodes.push(node(NodeKind::Container, vec![], vec![i]));
    }
    let tree = build(&nodes);
    assert!(tree.nodes.len() <= MAX_DEPTH + 1);
}

#[test]
fn keys_are_ids_else_places_and_handlers_map_to_taps() {
    let mut button = node(NodeKind::Icon("copy".into()), vec![], vec![]);
    button.id = Some("copy".into());
    button.on = vec![
        Handler { event: EventKind::Hover, action: "h".into() },
        Handler { event: EventKind::Click, action: "copy".into() },
        Handler { event: EventKind::RightClick, action: "menu".into() },
    ];
    button.tooltip = Some("Copy".into());
    let tree = build(&[
        node(text("a"), vec![], vec![]),
        button,
        node(NodeKind::Vector("d".into()), vec![], vec![]),
        node(NodeKind::Vector("missing".into()), vec![], vec![]),
        node(NodeKind::Container, vec![], vec![0, 1, 2, 3]),
    ]);
    assert_eq!(at(&tree, &[]).key, "at:0");
    assert_eq!(at(&tree, &[0]).key, "at:0.0");
    let b = at(&tree, &[1]);
    assert_eq!(b.key, "id:copy");
    assert_eq!(b.on_tap.as_deref(), Some("copy"));
    assert_eq!(b.on_long_press.as_deref(), Some("menu"));
    assert_eq!(b.tooltip.as_deref(), Some("Copy"));
    assert_eq!(at(&tree, &[2]).kind, UiKind::Vector { scene: "me.p/d@7".into() });
    assert_eq!(at(&tree, &[3]).kind, UiKind::Vector { scene: "me.p/missing@0".into() });
}

#[test]
fn markdown_links_a_plugin_handles_carry_their_action() {
    let mut md = node(
        NodeKind::Markdown(
            "[web](https://x.dev) [task](mention:task:T-1) [t](thread:abc) ![i](icon:check)".into(),
        ),
        vec![],
        vec![],
    );
    md.on = vec![Handler { event: EventKind::Link, action: "link:".into() }];
    let tree = build(&[md]);
    let UiKind::Markdown { blocks } = &at(&tree, &[]).kind else { panic!() };
    let MdBlock::Paragraph { spans } = &blocks[0] else { panic!() };
    let find = |t: &str| spans.iter().find(|s| s.text == t).unwrap_or_else(|| panic!("{spans:#?}"));
    let web: &MdSpan = find("web");
    assert_eq!((web.link.as_deref(), web.action.as_deref()), (Some("https://x.dev"), None));
    assert_eq!(find("task").action.as_deref(), Some("link:mention:task:T-1"));
    // The app's own references aren't the plugin's, and pictures aren't
    // links: plain text, merged into one run.
    assert_eq!(find(" t i").action, None);
    // Without a handler, nothing fires.
    let tree = build(&[node(NodeKind::Markdown("[task](mention:x)".into()), vec![], vec![])]);
    let UiKind::Markdown { blocks } = &at(&tree, &[]).kind else { panic!() };
    let MdBlock::Paragraph { spans } = &blocks[0] else { panic!() };
    assert!(spans.iter().all(|s| s.action.is_none()));
}

#[test]
fn web_markdown_draws_its_html_and_pictures_with_the_macs_refs() {
    let badge = "https://x.y/p1.svg";
    let text =
        format!("<img alt=P1 src=\"{badge}\"> <b>Bug</b>\n\n<img src=https://x.y/other.png>");
    let mut web = node(NodeKind::WebMarkdown(text.clone()), vec![], vec![]);
    web.images = vec![hal_remote_proto::LinkedImage {
        target: badge.into(),
        image: hal_remote_proto::ImageRef("w:1".into()),
    }];
    let tree = build(&[web]);
    let UiKind::Markdown { blocks } = &at(&tree, &[]).kind else { panic!() };
    let [MdBlock::Paragraph { spans }, MdBlock::Paragraph { spans: other }] = &blocks[..] else {
        panic!("{blocks:#?}")
    };
    assert_eq!(spans[0].picture.as_ref().and_then(|p| p.image.as_deref()), Some("w:1"));
    assert_eq!(spans[0].text, "P1");
    assert!(spans[2].bold);
    // One the Mac didn't name: its alt text (none here) for now.
    assert_eq!(other[0].picture.as_ref().map(|p| p.image.clone()), Some(None));
    // The same text as plain markdown is text.
    let tree = build(&[node(NodeKind::Markdown(text), vec![], vec![])]);
    let UiKind::Markdown { blocks } = &at(&tree, &[]).kind else { panic!() };
    let MdBlock::Paragraph { spans } = &blocks[0] else { panic!() };
    assert!(spans[0].text.starts_with("<img"), "{spans:?}");
}

#[test]
fn scenes_keep_current_for_the_app_to_tint() {
    let paint = |fill: Color| VectorPaint {
        fill: Some(fill),
        stroke: None,
        stroke_width: 1.0,
        dash: Some((2.0, 1.0)),
    };
    let scene = VectorScene {
        width: 24.0,
        height: 24.0,
        fit: VectorFit::Unknown,
        shapes: vec![
            VectorShape::Rect(hal_remote_proto::view::VectorRect {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
                radius: 0.0,
                paint: paint(Color::Token("current".into())),
            }),
            VectorShape::Rect(hal_remote_proto::view::VectorRect {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
                radius: 0.0,
                paint: paint(Color::Faded("current".into(), 0.5)),
            }),
            VectorShape::Text(VectorText {
                x: 0.0,
                y: 0.0,
                content: "A".into(),
                size: 10.0,
                color: Color::Token("accent".into()),
                weight: Weight::Bold,
                mono: false,
                align: hal_remote_proto::view::VectorAlign::Center,
            }),
            VectorShape::Unknown(Other),
        ],
    };
    let ui = ui_scene("k".into(), &scene, &theme());
    assert_eq!(ui.fit, UiFit::Contain);
    assert_eq!(ui.shapes.len(), 3, "unknown shapes are dropped");
    let UiShape::Rect { paint, .. } = &ui.shapes[0] else { panic!() };
    assert_eq!(paint.fill, Some(UiColor::Current { alpha: 1.0 }));
    assert_eq!(paint.dash, Some(UiDash { on: 2.0, off: 1.0 }));
    let UiShape::Rect { paint, .. } = &ui.shapes[1] else { panic!() };
    assert_eq!(paint.fill, Some(UiColor::Current { alpha: 0.5 }));
    let UiShape::Text { color, align, weight, .. } = &ui.shapes[2] else { panic!() };
    assert_eq!(*color, UiColor::Rgba { rgba: ACCENT });
    assert_eq!((*align, *weight), (UiTextAlign::Center, UiWeight::Bold));
}

fn input(value: Option<&str>, max_lines: u32) -> NodeKind {
    NodeKind::TextInput {
        id: "q".into(),
        placeholder: "Search".into(),
        max_lines,
        value: value.map(str::to_owned),
        edit: 0,
        reset: 0,
        intercept: vec![],
    }
}

#[test]
fn inputs_show_the_cores_text_and_an_older_macs_are_placeholders() {
    let nodes = [
        node(input(Some("mac"), 1), vec![], vec![]),
        node(input(None, 1), vec![], vec![]),
        node(NodeKind::Container, vec![], vec![0, 1]),
    ];
    let tree = build(&nodes);
    assert_eq!(
        at(&tree, &[0]).kind,
        UiKind::TextInput {
            id: "q".into(),
            value: "mac".into(),
            placeholder: "Search".into(),
            max_lines: 1,
            multiline: false,
        }
    );
    assert_eq!(at(&tree, &[1]).kind, UiKind::Unsupported { what: "text-input".into() });
    let mine = [("q".to_owned(), "phone".to_owned())].into();
    let tree = build_with(&nodes, &mine);
    assert!(matches!(&at(&tree, &[0]).kind, UiKind::TextInput { value, .. } if value == "phone"));
    let multi = build(&[node(input(Some(""), 5), vec![], vec![])]);
    assert!(matches!(
        at(&multi, &[]).kind,
        UiKind::TextInput { multiline: true, max_lines: 5, .. }
    ));
}

#[test]
fn overlays_know_their_anchor_and_how_to_close() {
    let mut menu = node(NodeKind::Container, vec![], vec![0]);
    menu.on = vec![Handler { event: EventKind::ClickOutside, action: "close".into() }];
    let tree = build(&[
        node(text("Done"), vec![], vec![]),
        menu,
        node(NodeKind::Overlay(hal_remote_proto::view::OverlayAnchor::BelowRight), vec![], vec![1]),
        node(text("Status"), vec![], vec![]),
        node(NodeKind::Container, vec![], vec![3, 2]),
    ]);
    let overlay = at(&tree, &[1]);
    assert_eq!(
        overlay.kind,
        UiKind::Overlay {
            anchor: UiOverlayAnchor::BelowRight,
            anchor_node: Some(tree.root),
            dismiss: Some("close".into()),
        }
    );
    assert_eq!(
        at(&tree, &[1, 0, 0]).kind,
        UiKind::Text { content: "Done".into(), selectable: false }
    );
}

#[test]
fn lists_splits_terminals_and_files_from_a_newer_mac() {
    let tree = build(&[
        node(text("a"), vec![], vec![]),
        node(text("b"), vec![], vec![]),
        node(text("c"), vec![], vec![]),
        node(
            NodeKind::Split {
                id: "s".into(),
                horizontal: true,
                sizes: vec![1., 2.],
                titles: vec!["Issues".into()],
                min_size: 0.,
            },
            vec![],
            vec![0, 1, 2],
        ),
        node(
            NodeKind::List {
                id: "l".into(),
                items: vec!["k".into()],
                follow_tail: true,
                rows: true,
            },
            vec![],
            vec![],
        ),
        node(NodeKind::TerminalText { process: "sh".into() }, vec![], vec![]),
        node(NodeKind::FileText { file: 2, line_numbers: false }, vec![], vec![]),
        node(NodeKind::Container, vec![], vec![3, 4, 5, 6]),
    ]);
    assert_eq!(
        at(&tree, &[0]).kind,
        UiKind::Split {
            id: "s".into(),
            horizontal: true,
            sizes: vec![1., 2.],
            titles: vec!["Issues".into(), "2".into(), "3".into()],
        },
        "a title per pane"
    );
    assert_eq!(at(&tree, &[0]).children.len(), 3);
    assert_eq!(
        at(&tree, &[1]).kind,
        UiKind::LazyList { id: "l".into(), items: vec!["k".into()], follow_tail: true }
    );
    assert_eq!(at(&tree, &[2]).kind, UiKind::Terminal { process: "sh".into() });
    assert_eq!(at(&tree, &[3]).kind, UiKind::FileView { file: 2, line_numbers: false });
}

#[test]
fn slots_carry_what_to_mount_and_whether_they_fit_their_content() {
    let slot = |props: Option<&str>| NodeKind::Slot {
        show: "panel:hal.usage/card".into(),
        id: "usage".into(),
        props: props.map(Into::into),
    };
    let tree = build(&[
        node(text("inside"), vec![], vec![]),
        node(slot(Some("{}")), vec![Style::H(Length::Auto)], vec![0]),
        node(slot(Some("")), vec![Style::H(Length::Px(120.0))], vec![]),
        // An older Mac's: it takes no mounts into slots.
        node(slot(None), vec![], vec![]),
        node(NodeKind::Container, vec![], vec![1, 2, 3]),
    ]);
    assert_eq!(
        at(&tree, &[0]).kind,
        UiKind::Slot {
            id: "usage".into(),
            show: "panel:hal.usage/card".into(),
            props: "{}".into(),
            fit: true,
        }
    );
    assert!(at(&tree, &[0]).children.is_empty(), "the panel draws what's in it");
    assert!(matches!(at(&tree, &[1]).kind, UiKind::Slot { fit: false, .. }));
    assert_eq!(at(&tree, &[2]).kind, UiKind::Unsupported { what: "slot".into() });
}

#[test]
fn normalize_zero_alloc_fast_path_and_theme_resolve_equivalence() {
    // Already-normalized tokens borrow without heap allocation (even when trimmed).
    assert!(matches!(normalize("text"), Cow::Borrowed("text")));
    assert!(matches!(normalize("text-muted"), Cow::Borrowed("text-muted")));
    assert!(matches!(normalize(" accent "), Cow::Borrowed("accent")));
    // Uppercase or underscores normalize identically via owned String.
    assert_eq!(normalize("TEXT_MUTED"), "text-muted");
    assert_eq!(normalize(" Text_Muted "), "text-muted");
    assert_eq!(normalize("ACCENT"), "accent");

    let t = theme();
    assert_eq!(t.resolve(&Color::Token("text-muted".into()), TEXT), Some(MUTED));
    assert_eq!(t.resolve(&Color::Token("text_muted".into()), TEXT), Some(MUTED));
    assert_eq!(t.resolve(&Color::Token(" TEXT_MUTED ".into()), TEXT), Some(MUTED));
    assert_eq!(t.resolve(&Color::Token("current".into()), ACCENT), Some(ACCENT));
    assert_eq!(t.resolve(&Color::Token(" CURRENT ".into()), ACCENT), Some(ACCENT));
    assert_eq!(t.resolve(&Color::Rgba(0x1122_3344), TEXT), Some(0x1122_3344));
    assert_eq!(t.resolve(&Color::Faded("ACCENT".into(), 0.5), TEXT), Some(fade(ACCENT, 0.5)));
    assert_eq!(t.resolve(&Color::Token("missing-token".into()), TEXT), None);
    assert_eq!(t.resolve(&Color::Unknown(Other), TEXT), None);
}
