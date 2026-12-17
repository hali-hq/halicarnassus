//! Plugin views as the apps draw them: the wire's tree ([`proto::ViewNode`])
//! folded into a model Compose and SwiftUI take as it is. Styles are folded
//! (later wins), text styles inherited down the tree, colors resolved through
//! the app's theme ([`Theme`]), unknown kinds turned into
//! [`UiKind::Unsupported`], and the tree checked (indices in range, no node
//! twice, bounded depth), so the apps never track cascade, tokens or the
//! protocol.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use hal_remote_proto::view as wire;

use crate::markdown::{self, MdBlock};

/// How deep a tree may nest before deeper nodes are dropped: deep trees would
/// overflow the stack in the apps' recursive drawing.
const MAX_DEPTH: usize = 64;

/// The text color's token, and what an unknown token falls back to.
const TEXT_TOKEN: &str = "text";
/// The token for the color text is drawn in where a color is used.
const CURRENT_TOKEN: &str = "current";

/// The app's colors for theme tokens, 0xRRGGBBAA, set with
/// [`crate::HalClient::set_theme`].
#[derive(Debug, Default)]
pub(crate) struct Theme {
    tokens: HashMap<String, u32>,
    pub(crate) dark: bool,
    /// Tokens the theme lacks that were reported already.
    warned: Mutex<HashSet<String>>,
}

impl Theme {
    pub(crate) fn new(tokens: HashMap<String, u32>, dark: bool) -> Self {
        let tokens =
            tokens.into_iter().map(|(name, rgba)| (normalize(&name).into_owned(), rgba)).collect();
        Theme { tokens, dark, warned: Mutex::default() }
    }

    /// The text color: the theme's, else opaque white or black.
    fn text(&self) -> u32 {
        self.tokens.get(TEXT_TOKEN).copied().unwrap_or(if self.dark {
            0xffff_ffff
        } else {
            0x0000_00ff
        })
    }

    /// `color` resolved, `current` being `text`. `None` for an unknown
    /// token (reported once) or color.
    fn resolve(&self, color: &wire::Color, current: u32) -> Option<u32> {
        let lookup = |name: &str| {
            let key = normalize(name);
            if key.as_ref() == CURRENT_TOKEN {
                return Some(current);
            }
            let found = self.tokens.get(key.as_ref()).copied();
            if found.is_none() {
                self.warn(name);
            }
            found
        };
        match color {
            wire::Color::Rgba(rgba) => Some(*rgba),
            wire::Color::Token(name) => lookup(name),
            wire::Color::Faded(name, alpha) => lookup(name).map(|rgba| fade(rgba, *alpha)),
            wire::Color::Unknown(_) => None,
        }
    }

    fn warn(&self, name: &str) {
        let mut warned = self.warned.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if warned.len() < 256 && warned.insert(name.to_owned()) {
            eprintln!("hal-mobile-core: the theme has no color for token “{name}”");
        }
    }
}

/// Tokens are written with dashes (`text-muted`) or underscores alike.
fn normalize(name: &str) -> Cow<'_, str> {
    let trimmed = name.trim();
    if trimmed.bytes().all(|b| !b.is_ascii_uppercase() && b != b'_') {
        return Cow::Borrowed(trimmed);
    }
    Cow::Owned(trimmed.replace('_', "-").to_ascii_lowercase())
}

/// `rgba` with its alpha multiplied by `alpha` (0 to 1).
fn fade(rgba: u32, alpha: f32) -> u32 {
    let a = (rgba & 0xff) as f32 * alpha.clamp(0.0, 1.0);
    (rgba & 0xffff_ff00) | (a.round() as u32).min(0xff)
}

// ---------------------------------------------------------------------------
// The model

/// What changed about a mounted view ([`crate::Changes::views`]).
#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum ViewUpdate {
    /// Its whole tree now: draw this instead.
    Tree { tree: UiTree },
    /// It can't be shown (the Mac refused it, its plugin stopped, it grew
    /// too big, or an older Mac): fall back (a code block draws as code).
    ///
    /// `waiting`: the Mac doesn't offer it now (after a restart its plugins
    /// load after the phone is back). Keep the handle: the core mounts it
    /// again when the Mac offers it, and its trees come as usual. Else the
    /// core has forgotten it.
    Gone { view: u64, reason: String, waiting: bool },
}

/// A view's tree: `nodes[root]` is the top, and nodes name their children by
/// index. Each node appears once.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct UiTree {
    pub view: u64,
    /// The Mac's revision of it; goes up with each new tree.
    pub rev: u64,
    pub root: u32,
    pub nodes: Vec<UiNode>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct UiNode {
    pub kind: UiKind,
    /// Its identity for Compose and SwiftUI: `id:` and the plugin's id for
    /// it, else `at:` and its place from the root (`at:0.2`).
    pub key: String,
    pub style: UiStyle,
    pub children: Vec<u32>,
    /// What a tap fires: pass it to [`crate::HalClient::view_action`].
    pub on_tap: Option<String>,
    /// What a long press fires (a right-click on the Mac).
    pub on_long_press: Option<String>,
    /// Shown on a long press when there's no `on_long_press`.
    pub tooltip: Option<String>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum UiKind {
    /// A box; its style lays out its children.
    Container,
    /// `selectable`: takes part in selection even in a tappable node.
    Text { content: String, selectable: bool },
    /// Its links that aren't web pages carry the action to fire on their
    /// spans ([`markdown::MdSpan::action`]) when the plugin handles them.
    Markdown { blocks: Vec<MdBlock> },
    /// A built-in icon: draw [`crate::HalClient::icon`]'s scene for `name`
    /// in the text color.
    Icon { name: String },
    /// A picture on the Mac: an image ref for [`crate::HalClient::image`].
    Image { image: String },
    /// A vector scene, by [`UiScene::key`]: it comes in
    /// [`crate::Changes::scenes`] (before or with the first tree naming it).
    Vector { scene: String },
    /// The pulsing activity dot.
    Spinner,
    /// A text field. `value` is what to show while it isn't focused (the
    /// core has merged the Mac's and the phone's: keep your own text while
    /// it's focused, unless the core's changes because the plugin set it).
    /// Report edits with [`crate::HalClient::view_input`]: `Changed`
    /// debounced (about 300 ms after typing stops), `Submit` on the
    /// keyboard's send key (and Enter in a single-line field), `Focus` and
    /// `Blur`. `multiline`: Enter inserts a newline, grow to `max_lines`.
    TextInput { id: String, value: String, placeholder: String, max_lines: u32, multiline: bool },
    /// A menu or popover: its children float above the view, anchored to
    /// node `anchor_node` (its parent) by `anchor`. Draw a bottom sheet on a
    /// phone or the Fold's cover screen, an anchored popover at 660 dp and
    /// wider. Fire `dismiss` (when there is one) when it's swiped away or a
    /// tap lands outside it; the plugin then draws it no more.
    Overlay { anchor: UiOverlayAnchor, anchor_node: Option<u32>, dismiss: Option<String> },
    /// A lazily drawn list: one row per key of `items`, in order. Ask for
    /// the rows on screen with [`crate::HalClient::list_rows`]; they come in
    /// [`crate::Changes::rows`], each kept by its key (a row's content never
    /// changes under its key). `follow_tail`: stick to the bottom as rows
    /// are added.
    /// (Not `List`: Kotlin's generated code would clash with its list type.)
    LazyList { id: String, items: Vec<String>, follow_tail: bool },
    /// Its children as panes, a title for each: tabs on compact widths,
    /// side by side (`horizontal`) or stacked at 660 dp and wider, by
    /// `sizes` (shares, one per child; equal when missing).
    Split { id: String, horizontal: bool, sizes: Vec<f32>, titles: Vec<String> },
    /// A terminal, read only: its screen comes from
    /// [`crate::HalClient::terminal_screen`], again when
    /// [`crate::Changes::terminals`] says it has new output.
    Terminal { process: String },
    /// A file, read only: its lines come from
    /// [`crate::HalClient::file_lines`].
    FileView { file: u32, line_numbers: bool },
    /// Another panel shown here, as a view of its own: mount it with
    /// [`crate::HalClient::mount_slot`] (this tree's view, `id`, `show`,
    /// `props`) at this node's width, and draw its trees in this node's box.
    /// `fit` (the plugin's `h_auto`): as tall as it draws itself (mount it
    /// with height 0); else it fills the box, sized to it. Mount it again
    /// when `show` or `props` change under the same key.
    Slot { id: String, show: String, props: String, fit: bool },
    /// Something the phone doesn't draw yet, or that an
    /// older Mac sends without what the phone needs (an input, a list):
    /// a small placeholder. Its children are left out.
    Unsupported { what: String },
}

/// Where a popover sits against its anchor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum UiOverlayAnchor {
    BelowLeft,
    BelowRight,
    AboveLeft,
    AboveRight,
}

/// A row of a lazy list ([`UiKind::LazyList`]): a tree of its own,
/// `nodes[root]` its top.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct UiRow {
    pub key: String,
    pub root: u32,
    pub nodes: Vec<UiNode>,
}

/// Rows of one list that arrived ([`crate::Changes::rows`]): keep each by
/// key, replacing one held.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct UiRows {
    pub view: u64,
    pub list: String,
    pub rows: Vec<UiRow>,
}

/// A node's style, folded and resolved.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct UiStyle {
    pub direction: UiDirection,
    pub wrap: bool,
    pub grow: f32,
    pub shrink: f32,
    pub gap: f32,
    pub align_items: Option<UiAlign>,
    pub justify: Option<UiJustify>,
    pub align_self: Option<UiAlign>,
    pub width: Option<UiLength>,
    pub height: Option<UiLength>,
    pub min_width: Option<UiLength>,
    pub min_height: Option<UiLength>,
    pub max_width: Option<UiLength>,
    pub max_height: Option<UiLength>,
    /// Width over height.
    pub aspect_ratio: Option<f32>,
    pub padding: UiSides,
    pub margin: UiSides,
    pub position: UiPosition,
    /// For `absolute` (and nudging a `relative` one): `None` sides are free.
    pub top: Option<f32>,
    pub right: Option<f32>,
    pub bottom: Option<f32>,
    pub left: Option<f32>,
    pub overflow_hidden: bool,
    pub scroll: UiScroll,
    pub background: Option<UiBackground>,
    pub border: UiSides,
    pub border_color: Option<u32>,
    pub radius: f32,
    pub shadow: bool,
    /// 0 to 1.
    pub opacity: f32,
    /// Images: fill the box, cropping.
    pub object_cover: bool,
    /// A vector scene the user can pan and zoom.
    pub pan_zoom: bool,
    /// Inherited, resolved.
    pub text: UiText,
}

impl Default for UiStyle {
    fn default() -> Self {
        UiStyle {
            direction: UiDirection::None,
            wrap: false,
            grow: 0.0,
            shrink: 1.0,
            gap: 0.0,
            align_items: None,
            justify: None,
            align_self: None,
            width: None,
            height: None,
            min_width: None,
            min_height: None,
            max_width: None,
            max_height: None,
            aspect_ratio: None,
            padding: UiSides::default(),
            margin: UiSides::default(),
            position: UiPosition::Relative,
            top: None,
            right: None,
            bottom: None,
            left: None,
            overflow_hidden: false,
            scroll: UiScroll::None,
            background: None,
            border: UiSides::default(),
            border_color: None,
            radius: 0.0,
            shadow: false,
            opacity: 1.0,
            object_cover: false,
            pan_zoom: false,
            text: UiText::default(),
        }
    }
}

/// How a box lays out its children.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum UiDirection {
    Row,
    Column,
    /// Not a flex box: children stack top to bottom, each as wide as it is.
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum UiAlign {
    Start,
    Center,
    End,
    Stretch,
    Baseline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum UiJustify {
    Start,
    Center,
    End,
    Between,
    Around,
}

#[derive(Clone, Copy, Debug, PartialEq, uniffi::Enum)]
pub enum UiLength {
    /// In points (dp).
    Points {
        value: f32,
    },
    /// Of the parent: 1 is all of it.
    Fraction {
        value: f32,
    },
    Auto,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, uniffi::Record)]
pub struct UiSides {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum UiPosition {
    Relative,
    Absolute,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum UiScroll {
    None,
    /// Vertically.
    Y,
    /// Sideways; a vertical drag over it scrolls it sideways too.
    X,
    /// Sideways only: a vertical drag scrolls what's around it.
    XOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, uniffi::Enum)]
pub enum UiBackground {
    Color {
        rgba: u32,
    },
    /// `angle` in degrees as in CSS (0 runs bottom to top, 90 left to right);
    /// the blend runs from `start_at` to `end_at` (0 to 1) along it.
    Gradient {
        angle: f32,
        start: u32,
        start_at: f32,
        end: u32,
        end_at: f32,
    },
}

/// Text style, inherited down the tree and resolved.
#[derive(Clone, Copy, Debug, PartialEq, uniffi::Record)]
pub struct UiText {
    /// 0xRRGGBBAA.
    pub color: u32,
    /// In points; `None`: the app's body size.
    pub size: Option<f32>,
    pub weight: UiWeight,
    pub mono: bool,
    pub italic: bool,
    /// A multiple of the size; `None`: the app's.
    pub line_height: Option<f32>,
    /// One line, cut with an ellipsis.
    pub truncate: bool,
    pub align: UiTextAlign,
    pub nowrap: bool,
    pub underline: bool,
    pub strikethrough: bool,
}

impl Default for UiText {
    fn default() -> Self {
        UiText {
            color: 0xffff_ffff,
            size: None,
            weight: UiWeight::Normal,
            mono: false,
            italic: false,
            line_height: None,
            truncate: false,
            align: UiTextAlign::Start,
            nowrap: false,
            underline: false,
            strikethrough: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum UiWeight {
    Light,
    Normal,
    Medium,
    Semibold,
    Bold,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum UiTextAlign {
    Start,
    Center,
    End,
}

// ---------------------------------------------------------------------------
// Vector scenes

/// A vector scene: shapes in a `width` × `height` space (y down), drawn into
/// the node showing it as `fit` says. Draw paths, rects and circles in
/// order, then texts, then hotspots (which draw nothing until pressed).
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct UiScene {
    /// `<plugin>/<name>@<version>`, as [`UiKind::Vector`] names it; a new
    /// version is a new key. Drop scenes no tree names any more.
    pub key: String,
    pub width: f32,
    pub height: f32,
    pub fit: UiFit,
    pub shapes: Vec<UiShape>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum UiFit {
    /// x and y scale on their own to fill the box; stroke widths, radii and
    /// text sizes stay in points.
    Stretch,
    /// Scaled evenly to fit, centred; everything scales together.
    Contain,
}

/// A scene's color: resolved, or the text color where it's drawn (icons).
#[derive(Clone, Copy, Debug, PartialEq, uniffi::Enum)]
pub enum UiColor {
    Rgba {
        rgba: u32,
    },
    /// The text color of the node showing it, at this opacity (0 to 1).
    Current {
        alpha: f32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, uniffi::Record)]
pub struct UiPaint {
    pub fill: Option<UiColor>,
    pub stroke: Option<UiColor>,
    pub stroke_width: f32,
    /// Dash and gap lengths; `None` for a solid stroke.
    pub dash: Option<UiDash>,
}

#[derive(Clone, Copy, Debug, PartialEq, uniffi::Record)]
pub struct UiDash {
    pub on: f32,
    pub off: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, uniffi::Enum)]
pub enum UiSegment {
    LineTo { x: f32, y: f32 },
    CubicTo { x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32 },
}

#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum UiShape {
    /// `closed`: back to the start, and filled. `arrow`: an arrowhead at the
    /// end, along the last segment.
    Path {
        x: f32,
        y: f32,
        segments: Vec<UiSegment>,
        closed: bool,
        arrow: bool,
        paint: UiPaint,
    },
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        paint: UiPaint,
    },
    /// `radius` in points, so dots stay round in a stretched scene.
    Circle {
        x: f32,
        y: f32,
        radius: f32,
        paint: UiPaint,
    },
    /// Lines break at `\n`, `1.25 × size` apart; `x` is where they start,
    /// centre or end (`align`), `y` the middle of the block.
    Text {
        x: f32,
        y: f32,
        content: String,
        size: f32,
        color: UiColor,
        weight: UiWeight,
        mono: bool,
        align: UiTextAlign,
    },
    /// A place that fires `action` ([`crate::HalClient::view_action`]) when
    /// tapped; highlight it while pressed.
    Hotspot {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        action: String,
        tooltip: String,
    },
}

/// The key [`UiScene::key`] and [`UiKind::Vector`] use.
pub(crate) fn scene_key(plugin: &str, name: &str, version: u64) -> String {
    format!("{plugin}/{name}@{version}")
}

/// `scene` with its colors resolved (`current` left for the app to tint).
pub(crate) fn ui_scene(key: String, scene: &wire::VectorScene, theme: &Theme) -> UiScene {
    let ink = |color: &wire::Color| -> Option<UiColor> {
        let alpha = match color {
            wire::Color::Token(name) => (normalize(name) == CURRENT_TOKEN).then_some(1.0),
            wire::Color::Faded(name, alpha) => {
                (normalize(name) == CURRENT_TOKEN).then_some(alpha.clamp(0.0, 1.0))
            }
            _ => None,
        };
        match alpha {
            Some(alpha) => Some(UiColor::Current { alpha }),
            None => theme.resolve(color, theme.text()).map(|rgba| UiColor::Rgba { rgba }),
        }
    };
    let paint = |p: &wire::VectorPaint| UiPaint {
        fill: p.fill.as_ref().and_then(ink),
        stroke: p.stroke.as_ref().and_then(ink),
        stroke_width: p.stroke_width,
        dash: p.dash.map(|(on, off)| UiDash { on, off }),
    };
    let shapes = scene
        .shapes
        .iter()
        .filter_map(|shape| {
            Some(match shape {
                wire::VectorShape::Path(p) => UiShape::Path {
                    x: p.start.0,
                    y: p.start.1,
                    segments: p
                        .segments
                        .iter()
                        .filter_map(|s| match s {
                            wire::VectorSegment::LineTo((x, y)) => {
                                Some(UiSegment::LineTo { x: *x, y: *y })
                            }
                            wire::VectorSegment::CubicTo(((x1, y1), (x2, y2), (x, y))) => {
                                Some(UiSegment::CubicTo {
                                    x1: *x1,
                                    y1: *y1,
                                    x2: *x2,
                                    y2: *y2,
                                    x: *x,
                                    y: *y,
                                })
                            }
                            wire::VectorSegment::Unknown(_) => None,
                        })
                        .collect(),
                    closed: p.closed,
                    arrow: p.arrow,
                    paint: paint(&p.paint),
                },
                wire::VectorShape::Rect(r) => UiShape::Rect {
                    x: r.x,
                    y: r.y,
                    w: r.w,
                    h: r.h,
                    radius: r.radius,
                    paint: paint(&r.paint),
                },
                wire::VectorShape::Circle(c) => {
                    UiShape::Circle { x: c.x, y: c.y, radius: c.radius, paint: paint(&c.paint) }
                }
                wire::VectorShape::Text(t) => UiShape::Text {
                    x: t.x,
                    y: t.y,
                    content: t.content.clone(),
                    size: t.size,
                    color: ink(&t.color).unwrap_or(UiColor::Current { alpha: 1.0 }),
                    weight: weight(t.weight),
                    mono: t.mono,
                    align: match t.align {
                        wire::VectorAlign::Center => UiTextAlign::Center,
                        wire::VectorAlign::End => UiTextAlign::End,
                        wire::VectorAlign::Start | wire::VectorAlign::Unknown => UiTextAlign::Start,
                    },
                },
                wire::VectorShape::Hotspot(h) => UiShape::Hotspot {
                    x: h.x,
                    y: h.y,
                    w: h.w,
                    h: h.h,
                    radius: h.radius,
                    action: h.action.clone(),
                    tooltip: h.tooltip.clone(),
                },
                wire::VectorShape::Unknown(_) => return None,
            })
        })
        .collect();
    UiScene {
        key,
        width: scene.width,
        height: scene.height,
        fit: match scene.fit {
            wire::VectorFit::Stretch => UiFit::Stretch,
            wire::VectorFit::Contain | wire::VectorFit::Unknown => UiFit::Contain,
        },
        shapes,
    }
}

// ---------------------------------------------------------------------------
// Building a tree

/// What a tree needs besides its nodes: whose it is, and the versions of the
/// scenes the core holds for that plugin.
pub(crate) struct TreeContext<'a> {
    pub(crate) plugin: &'a str,
    pub(crate) scene_version: &'a dyn Fn(&str) -> Option<u64>,
    pub(crate) theme: &'a Theme,
    /// The text to show in each input, by id, as the core merged it; an
    /// input it doesn't hold shows the tree's.
    pub(crate) inputs: &'a HashMap<String, String>,
}

/// Fold the wire's tree into the apps' model. The wire's root is its last
/// node; the model's is its first, and nodes come in depth-first order.
pub(crate) fn ui_tree(view: u64, rev: u64, nodes: &[wire::ViewNode], cx: &TreeContext) -> UiTree {
    let (root, nodes) = fold_tree(nodes, cx);
    UiTree { view, rev, root, nodes }
}

/// A list row's tree folded as a view's is.
pub(crate) fn ui_row(key: String, nodes: &[wire::ViewNode], cx: &TreeContext) -> UiRow {
    let (root, nodes) = fold_tree(nodes, cx);
    UiRow { key, root, nodes }
}

fn fold_tree(nodes: &[wire::ViewNode], cx: &TreeContext) -> (u32, Vec<UiNode>) {
    let mut builder =
        Builder { nodes: Vec::new(), seen: vec![false; nodes.len()], wire: nodes, cx };
    let text = UiText { color: cx.theme.text(), ..UiText::default() };
    match nodes.len().checked_sub(1) {
        Some(root) => {
            builder.node(root, &text, "at:0".to_owned(), 0, None);
        }
        None => builder.nodes.push(UiNode {
            kind: UiKind::Container,
            key: "at:0".to_owned(),
            style: UiStyle { text, ..UiStyle::default() },
            children: Vec::new(),
            on_tap: None,
            on_long_press: None,
            tooltip: None,
        }),
    }
    (0, builder.nodes)
}

struct Builder<'a, 'c> {
    nodes: Vec<UiNode>,
    /// Wire nodes already placed: a node named twice (or in a cycle) is
    /// placed once.
    seen: Vec<bool>,
    wire: &'a [wire::ViewNode],
    cx: &'a TreeContext<'c>,
}

impl Builder<'_, '_> {
    /// Place wire node `ix` and what's under it; returns its index.
    fn node(
        &mut self,
        ix: usize,
        inherited: &UiText,
        position: String,
        depth: usize,
        parent: Option<u32>,
    ) -> u32 {
        self.seen[ix] = true;
        let node = &self.wire[ix];
        let style = fold(&node.style, inherited, self.cx.theme);
        let key = match &node.id {
            Some(id) => format!("id:{id}"),
            None => position.clone(),
        };
        let action = |event: wire::EventKind| {
            node.on.iter().find(|h| h.event == event).map(|h| h.action.clone())
        };
        let (mut kind, leaf) = self.kind(node, action(wire::EventKind::Link));
        if let UiKind::Slot { fit, .. } = &mut kind {
            *fit = style.height == Some(UiLength::Auto);
        }
        if let UiKind::Overlay { anchor_node, dismiss, .. } = &mut kind {
            *anchor_node = parent;
            // On it, or (as the SDK's docs put it) on the box it floats.
            *dismiss = action(wire::EventKind::ClickOutside).or_else(|| {
                let first = node.children.first().and_then(|&c| self.wire.get(c as usize))?;
                let h = first.on.iter().find(|h| h.event == wire::EventKind::ClickOutside)?;
                Some(h.action.clone())
            });
        }
        let at = self.nodes.len();
        let me = u32::try_from(at).unwrap_or(u32::MAX);
        self.nodes.push(UiNode {
            kind,
            key,
            style: style.clone(),
            children: Vec::new(),
            on_tap: action(wire::EventKind::Click),
            on_long_press: action(wire::EventKind::RightClick),
            tooltip: node.tooltip.clone(),
        });
        if !leaf && depth < MAX_DEPTH {
            let mut children = Vec::new();
            for (n, &child) in node.children.iter().enumerate() {
                let child = child as usize;
                if child >= self.wire.len() || self.seen[child] {
                    continue;
                }
                let place = format!("{position}.{n}");
                children.push(self.node(child, &style.text, place, depth + 1, Some(me)));
            }
            if let UiKind::Split { titles, .. } = &mut self.nodes[at].kind {
                titles.truncate(children.len());
                for n in titles.len()..children.len() {
                    titles.push((n + 1).to_string());
                }
            }
            self.nodes[at].children = children;
        }
        me
    }

    /// The model's kind, and whether it drops its children.
    fn kind(&self, node: &wire::ViewNode, link: Option<String>) -> (UiKind, bool) {
        let unsupported = |what: &str| (UiKind::Unsupported { what: what.to_owned() }, true);
        match &node.kind {
            wire::NodeKind::Container => (UiKind::Container, false),
            wire::NodeKind::Text { content, selectable } => {
                (UiKind::Text { content: content.clone(), selectable: *selectable }, false)
            }
            wire::NodeKind::Markdown(text) => {
                let blocks = markdown::parse_for_view(text, link.as_deref());
                (UiKind::Markdown { blocks }, false)
            }
            wire::NodeKind::WebMarkdown(text) => {
                let pictures: Vec<(String, String)> =
                    node.images.iter().map(|i| (i.target.clone(), i.image.0.clone())).collect();
                let blocks = markdown::parse_web(text, link.as_deref(), &pictures);
                (UiKind::Markdown { blocks }, false)
            }
            wire::NodeKind::Icon(name) => (UiKind::Icon { name: name.clone() }, false),
            wire::NodeKind::Image(image) => (UiKind::Image { image: image.0.clone() }, false),
            wire::NodeKind::Vector(name) => {
                let version = (self.cx.scene_version)(name).unwrap_or(0);
                (UiKind::Vector { scene: scene_key(self.cx.plugin, name, version) }, false)
            }
            wire::NodeKind::Spinner => (UiKind::Spinner, false),
            // An older Mac's input takes no edits.
            wire::NodeKind::TextInput { value: None, .. } => unsupported("text-input"),
            wire::NodeKind::TextInput {
                id, placeholder, max_lines, value: Some(value), ..
            } => {
                let value = self.cx.inputs.get(id).unwrap_or(value).clone();
                let input = UiKind::TextInput {
                    id: id.clone(),
                    value,
                    placeholder: placeholder.clone(),
                    max_lines: (*max_lines).max(1),
                    multiline: *max_lines > 1,
                };
                (input, true)
            }
            // An older Mac's list sends no rows.
            wire::NodeKind::List { rows: false, .. } => unsupported("list"),
            wire::NodeKind::List { id, items, follow_tail, rows: true } => {
                let list = UiKind::LazyList {
                    id: id.clone(),
                    items: items.clone(),
                    follow_tail: *follow_tail,
                };
                (list, true)
            }
            // An older Mac takes no mounts into slots.
            wire::NodeKind::Slot { props: None, .. } => unsupported("slot"),
            wire::NodeKind::Slot { show, id, props: Some(props) } => {
                let slot = UiKind::Slot {
                    id: id.clone(),
                    show: show.clone(),
                    props: props.clone(),
                    fit: false,
                };
                (slot, true)
            }
            wire::NodeKind::Overlay(anchor) => {
                let anchor = match anchor {
                    wire::OverlayAnchor::BelowRight => UiOverlayAnchor::BelowRight,
                    wire::OverlayAnchor::AboveLeft => UiOverlayAnchor::AboveLeft,
                    wire::OverlayAnchor::AboveRight => UiOverlayAnchor::AboveRight,
                    wire::OverlayAnchor::BelowLeft | wire::OverlayAnchor::Unknown => {
                        UiOverlayAnchor::BelowLeft
                    }
                };
                (UiKind::Overlay { anchor, anchor_node: None, dismiss: None }, false)
            }
            wire::NodeKind::Split { id, horizontal, sizes, titles, .. } => {
                let split = UiKind::Split {
                    id: id.clone(),
                    horizontal: *horizontal,
                    sizes: sizes.clone(),
                    // Filled in to one per child below.
                    titles: titles.clone(),
                };
                (split, false)
            }
            wire::NodeKind::TerminalText { process } => {
                (UiKind::Terminal { process: process.clone() }, true)
            }
            wire::NodeKind::FileText { file, line_numbers } => {
                (UiKind::FileView { file: *file, line_numbers: *line_numbers }, true)
            }
            wire::NodeKind::Terminal => unsupported("terminal"),
            wire::NodeKind::FileView => unsupported("file-view"),
            wire::NodeKind::Unknown(_) => unsupported("unknown"),
        }
    }
}

fn length(length: &wire::Length) -> Option<UiLength> {
    match length {
        wire::Length::Px(value) => Some(UiLength::Points { value: *value }),
        wire::Length::Fraction(value) => Some(UiLength::Fraction { value: *value }),
        wire::Length::Auto => Some(UiLength::Auto),
        wire::Length::Unknown(_) => None,
    }
}

fn align(align: wire::Align) -> Option<UiAlign> {
    Some(match align {
        wire::Align::Start => UiAlign::Start,
        wire::Align::Center => UiAlign::Center,
        wire::Align::End => UiAlign::End,
        wire::Align::Stretch => UiAlign::Stretch,
        wire::Align::Baseline => UiAlign::Baseline,
        wire::Align::Unknown => return None,
    })
}

fn weight(weight: wire::Weight) -> UiWeight {
    match weight {
        wire::Weight::Light => UiWeight::Light,
        wire::Weight::Medium => UiWeight::Medium,
        wire::Weight::Semibold => UiWeight::Semibold,
        wire::Weight::Bold => UiWeight::Bold,
        wire::Weight::Normal | wire::Weight::Unknown => UiWeight::Normal,
    }
}

/// A node's styles folded in order (later wins) over what it inherits.
fn fold(styles: &[wire::Style], inherited: &UiText, theme: &Theme) -> UiStyle {
    use wire::Style as S;
    let mut s = UiStyle { text: *inherited, ..UiStyle::default() };
    // Text color first: `current` in this node's other colors is it.
    for style in styles {
        if let S::TextColor(color) = style
            && let Some(rgba) = theme.resolve(color, inherited.color)
        {
            s.text.color = rgba;
        }
    }
    let text = s.text.color;
    let color = |c: &wire::Color| theme.resolve(c, text);
    for style in styles {
        match style {
            S::FlexRow => s.direction = UiDirection::Row,
            S::FlexCol => s.direction = UiDirection::Column,
            S::FlexWrap => s.wrap = true,
            S::Grow(v) => s.grow = *v,
            S::Shrink(v) => s.shrink = *v,
            S::Gap(v) => s.gap = *v,
            S::Items(a) => s.align_items = align(*a).or(s.align_items),
            S::Justify(j) => {
                s.justify = match j {
                    wire::Justify::Start => Some(UiJustify::Start),
                    wire::Justify::Center => Some(UiJustify::Center),
                    wire::Justify::End => Some(UiJustify::End),
                    wire::Justify::Between => Some(UiJustify::Between),
                    wire::Justify::Around => Some(UiJustify::Around),
                    wire::Justify::Unknown => s.justify,
                }
            }
            S::SelfAlign(a) => s.align_self = align(*a).or(s.align_self),
            S::W(l) => s.width = length(l).or(s.width),
            S::H(l) => s.height = length(l).or(s.height),
            S::MinW(l) => s.min_width = length(l).or(s.min_width),
            S::MinH(l) => s.min_height = length(l).or(s.min_height),
            S::MaxW(l) => s.max_width = length(l).or(s.max_width),
            S::MaxH(l) => s.max_height = length(l).or(s.max_height),
            S::AspectRatio(v) => s.aspect_ratio = Some(*v),
            S::P(v) => s.padding = UiSides { top: *v, right: *v, bottom: *v, left: *v },
            S::Px(v) => (s.padding.left, s.padding.right) = (*v, *v),
            S::Py(v) => (s.padding.top, s.padding.bottom) = (*v, *v),
            S::Pt(v) => s.padding.top = *v,
            S::Pr(v) => s.padding.right = *v,
            S::Pb(v) => s.padding.bottom = *v,
            S::Pl(v) => s.padding.left = *v,
            S::M(v) => s.margin = UiSides { top: *v, right: *v, bottom: *v, left: *v },
            S::Mx(v) => (s.margin.left, s.margin.right) = (*v, *v),
            S::My(v) => (s.margin.top, s.margin.bottom) = (*v, *v),
            S::Mt(v) => s.margin.top = *v,
            S::Mr(v) => s.margin.right = *v,
            S::Mb(v) => s.margin.bottom = *v,
            S::Ml(v) => s.margin.left = *v,
            S::Absolute => s.position = UiPosition::Absolute,
            S::Relative => s.position = UiPosition::Relative,
            S::Top(v) => s.top = Some(*v),
            S::Right(v) => s.right = Some(*v),
            S::Bottom(v) => s.bottom = Some(*v),
            S::Left(v) => s.left = Some(*v),
            S::Inset(v) => {
                (s.top, s.right, s.bottom, s.left) = (Some(*v), Some(*v), Some(*v), Some(*v))
            }
            S::OverflowHidden => s.overflow_hidden = true,
            S::ScrollY => s.scroll = UiScroll::Y,
            S::ScrollX => s.scroll = UiScroll::X,
            S::ScrollXOnly => s.scroll = UiScroll::XOnly,
            // An unknown token draws no background rather than the text color.
            S::Bg(c) => {
                s.background =
                    Some(color(c).map_or(UiBackground::Color { rgba: 0 }, |rgba| {
                        UiBackground::Color { rgba }
                    }))
            }
            S::BgGradient(g) => {
                s.background = Some(UiBackground::Gradient {
                    angle: g.angle,
                    start: color(&g.start).unwrap_or(0),
                    start_at: g.start_at,
                    end: color(&g.end).unwrap_or(0),
                    end_at: g.end_at,
                });
            }
            S::Border(v) => s.border = UiSides { top: *v, right: *v, bottom: *v, left: *v },
            S::BorderT(v) => s.border.top = *v,
            S::BorderR(v) => s.border.right = *v,
            S::BorderB(v) => s.border.bottom = *v,
            S::BorderL(v) => s.border.left = *v,
            S::BorderColor(c) => s.border_color = Some(color(c).unwrap_or(text)),
            S::Rounded(v) => s.radius = *v,
            S::Shadow => s.shadow = true,
            S::Opacity(v) => s.opacity = v.clamp(0.0, 1.0),
            S::ObjectCover => s.object_cover = true,
            S::PanZoom => s.pan_zoom = true,
            S::TextColor(_) => {}
            S::TextSize(v) => s.text.size = Some(*v),
            S::FontWeight(w) => s.text.weight = weight(*w),
            S::Mono => s.text.mono = true,
            S::Italic => s.text.italic = true,
            S::LineHeight(v) => s.text.line_height = Some(*v),
            S::Truncate => s.text.truncate = true,
            S::TextCenter => s.text.align = UiTextAlign::Center,
            S::TextRight => s.text.align = UiTextAlign::End,
            S::Nowrap => s.text.nowrap = true,
            S::Underline => s.text.underline = true,
            S::Strikethrough => s.text.strikethrough = true,
            // A desktop view's alone: a phone has no pointer.
            S::Cursor(_) | S::Unknown(_) => {}
        }
    }
    s
}

#[cfg(test)]
#[path = "ui_tree_tests.rs"]
mod tests;
