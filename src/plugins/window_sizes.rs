//! Windows the user resized (#676): a host-framed window (`window-size`
//! `compact` or `dialog`) has handles on its edges and corners, and
//! remembers the size it was given per window across restarts, in
//! `window-sizes.json`. A compact window keeps fitting its content until
//! the user gives it a height.

use std::{
    cell::Cell,
    collections::BTreeMap,
    path::Path,
    rc::Rc,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use gpui::{
    AnyElement, App, CursorStyle, EntityId, Global, IntoElement, MouseButton, Pixels, Point,
    Styled, Window, canvas, div, prelude::*, px,
};
use serde::{Deserialize, Serialize};

use crate::store;

/// A window's size as the user left it. A compact window's height is
/// `None` until the user drags it: it fits its content until then.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    pub width: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f32>,
}

/// Which frame a window gets: they sit and grow differently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Centred near the top (at [`COMPACT_TOP`] of the app window): the
    /// sides move together and the bottom grows down.
    Compact,
    /// Centred, its top at 40% of the room left over: every edge moves.
    Dialog,
}

/// Where a compact window's top sits, as a share of the app window's height.
pub const COMPACT_TOP: f32 = 0.14;
/// A compact window's width, unless the user set one.
pub const COMPACT_WIDTH: f32 = 640.;
/// Room kept between a window and the app window's edges.
const MARGIN: f32 = 16.;
/// How thick the edge handles are, and how big the corner ones.
const EDGE: f32 = 6.;
const CORNER: f32 = 14.;

impl Kind {
    /// The smallest a window gets: a little under its default size.
    const fn min(self) -> (f32, f32) {
        match self {
            Kind::Compact => (560., 240.),
            Kind::Dialog => (720., 520.),
        }
    }

    /// The largest a window gets in an app window of `viewport` (w, h).
    fn max(self, (vw, vh): (f32, f32)) -> (f32, f32) {
        let width = vw - 2. * MARGIN;
        let height = match self {
            Kind::Compact => vh * (1. - COMPACT_TOP) - MARGIN,
            Kind::Dialog => vh - 2. * MARGIN,
        };
        (width.max(0.), height.max(0.))
    }

    /// The size it has before the user changes it (a compact one's height
    /// is its content's).
    pub fn default_size(self, (vw, vh): (f32, f32)) -> Saved {
        match self {
            Kind::Compact => Saved { width: COMPACT_WIDTH, height: None },
            Kind::Dialog => {
                Saved { width: (vw * 0.9).min(860.), height: Some((vh * 0.8).min(620.)) }
            }
        }
    }

    /// Where the top of a window `height` tall sits.
    pub fn top(self, height: f32, vh: f32) -> f32 {
        match self {
            Kind::Compact => vh * COMPACT_TOP,
            Kind::Dialog => ((vh - height) * 0.4).max(0.),
        }
    }

    /// How much the height changes per pixel an edge moves down (top edge:
    /// `top`), so the edge stays under the pointer. Compact windows have no
    /// top handle.
    const fn vertical(self, top: bool) -> f32 {
        match (self, top) {
            (Kind::Compact, _) => 1.,
            (Kind::Dialog, false) => 1. / 0.6,
            (Kind::Dialog, true) => -1. / 0.4,
        }
    }
}

/// One axis kept within `min`..`max`; an app window too small for the
/// minimum wins over it.
fn fit(value: f32, min: f32, max: f32) -> f32 {
    let value = if value.is_finite() { value } else { min };
    value.max(min).min(max).max(0.)
}

/// `saved` made to fit an app window of `viewport` (w, h).
pub fn clamp(kind: Kind, saved: Saved, viewport: (f32, f32)) -> Saved {
    let (min, max) = (kind.min(), kind.max(viewport));
    Saved {
        width: fit(saved.width, min.0, max.0),
        height: saved.height.map(|h| fit(h, min.1, max.1)),
    }
}

/// An edge or corner of the frame: which way each axis moves (-1 the left
/// or top, 1 the right or bottom, 0 not at all).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edge {
    pub x: i8,
    pub y: i8,
}

impl Edge {
    fn cursor(self) -> CursorStyle {
        match (self.x, self.y) {
            (0, _) => CursorStyle::ResizeUpDown,
            (_, 0) => CursorStyle::ResizeLeftRight,
            (x, y) if x == y => CursorStyle::ResizeUpLeftDownRight,
            _ => CursorStyle::ResizeUpRightDownLeft,
        }
    }

    /// The handles a `kind` window has.
    fn all(kind: Kind) -> Vec<Edge> {
        let ys: &[i8] = match kind {
            Kind::Compact => &[0, 1],
            Kind::Dialog => &[-1, 0, 1],
        };
        let mut edges = Vec::new();
        for &y in ys {
            for x in [-1, 0, 1] {
                if (x, y) != (0, 0) {
                    edges.push(Edge { x, y });
                }
            }
        }
        edges
    }
}

/// The size after dragging `edge` by `delta` (x, y) from a frame `start`
/// (w, h) big, whose saved size was `saved`. Both sides of a centred
/// window move together, so its width changes twice as fast.
pub fn dragged(
    kind: Kind,
    edge: Edge,
    start: (f32, f32),
    saved: Saved,
    delta: (f32, f32),
    viewport: (f32, f32),
) -> Saved {
    let width = match edge.x {
        0 => saved.width,
        x => start.0 + 2. * f32::from(x) * delta.0,
    };
    let height = match edge.y {
        0 => saved.height,
        y => Some(start.1 + kind.vertical(y < 0) * delta.1),
    };
    clamp(kind, Saved { width, height }, viewport)
}

/// A drag under way.
#[derive(Clone)]
struct Drag {
    key: String,
    kind: Kind,
    edge: Edge,
    press: Point<Pixels>,
    start: (f32, f32),
    saved: Saved,
}

/// The sizes the user gave windows, by window (`root::window_key`), and
/// the drag under way.
#[derive(Default)]
pub struct WindowSizes {
    saved: BTreeMap<String, Saved>,
    drag: Option<Drag>,
    /// The open window's frame size, as last laid out.
    measured: Rc<Cell<(f32, f32)>>,
}

impl Global for WindowSizes {}

impl WindowSizes {
    pub fn load() -> Self {
        WindowSizes { saved: load_from(&path()), ..Default::default() }
    }

    /// The size the user gave window `key`, made to fit `viewport`.
    /// A dialog always has a height: its default when only its width was saved.
    pub fn get(&self, key: &str, kind: Kind, viewport: (f32, f32)) -> Option<Saved> {
        let saved = *self.saved.get(key)?;
        let height = saved.height.or_else(|| match kind {
            Kind::Compact => None,
            Kind::Dialog => kind.default_size(viewport).height,
        });
        Some(clamp(kind, Saved { height, ..saved }, viewport))
    }

    /// Whether the user gave window `key` a height.
    pub fn saved_height(&self, key: &str) -> bool {
        self.saved.get(key).is_some_and(|s| s.height.is_some())
    }
}

fn path() -> std::path::PathBuf {
    store::data_dir().join("window-sizes.json")
}

/// The saved sizes. A file that won't parse is set aside and an entry that
/// isn't a size is dropped, so one bad value costs only itself.
fn load_from(path: &Path) -> BTreeMap<String, Saved> {
    let raw: BTreeMap<String, serde_json::Value> =
        store::load_json(path, store::SetAside::Copy).unwrap_or_default();
    raw.into_iter()
        .filter_map(|(key, value)| {
            let saved: Saved = serde_json::from_value(value).ok()?;
            let ok = |v: f32| v.is_finite() && v > 0.;
            (ok(saved.width) && saved.height.is_none_or(ok)).then_some((key, saved))
        })
        .collect()
}

fn save_to(path: &Path, saved: &BTreeMap<String, Saved>) -> anyhow::Result<()> {
    store::write_atomic(path, &serde_json::to_vec_pretty(saved)?)
}

/// Save the sizes off the main thread. Saves land in the order they were
/// asked for: an older one that runs late is skipped.
#[expect(
    clippy::mutex_integer,
    clippy::significant_drop_tightening,
    reason = "the lock is held across the write on purpose: it keeps two saves from writing at once"
)]
fn save(saved: BTreeMap<String, Saved>, cx: &App) {
    static ASKED: AtomicU64 = AtomicU64::new(0);
    static WRITTEN: Mutex<u64> = Mutex::new(0);
    let this = ASKED.fetch_add(1, Ordering::Relaxed) + 1;
    cx.background_spawn(async move {
        let mut written = WRITTEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *written > this {
            return;
        }
        *written = this;
        if let Err(err) = save_to(&path(), &saved) {
            log!("[windows] couldn't save window sizes: {err:#}");
        }
    })
    .detach();
}

/// Forget a drag whose window closed or changed.
pub fn forget_drag(key: Option<&str>, cx: &mut App) {
    let stale =
        cx.global::<WindowSizes>().drag.as_ref().is_some_and(|d| Some(d.key.as_str()) != key);
    if stale {
        cx.global_mut::<WindowSizes>().drag = None;
    }
}

fn viewport_of(window: &gpui::Window) -> (f32, f32) {
    let size = window.viewport_size();
    (f32::from(size.width), f32::from(size.height))
}

/// The handles for window `key`'s frame, and what measures it: put them in
/// the frame, after its content. `root` is redrawn as the frame changes.
pub fn handles(key: &str, kind: Kind, root: EntityId, cx: &App) -> Vec<AnyElement> {
    let measured = cx.global::<WindowSizes>().measured.clone();
    let mut out = vec![
        canvas(
            move |bounds, _, _| {
                measured.set((f32::from(bounds.size.width), f32::from(bounds.size.height)));
            },
            |_, (), _, _| {},
        )
        // Over the frame's 1 px border too: its size is the frame's.
        .absolute()
        .top(px(-1.))
        .bottom(px(-1.))
        .left(px(-1.))
        .right(px(-1.))
        .into_any_element(),
    ];
    for (ix, edge) in Edge::all(kind).into_iter().enumerate() {
        let key = key.to_owned();
        let handle = div()
            .id(("window-resize", ix))
            .absolute()
            .cursor(edge.cursor())
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                cx.stop_propagation();
                let sizes = cx.global::<WindowSizes>();
                let start = sizes.measured.get();
                let saved = sizes
                    .saved
                    .get(&key)
                    .copied()
                    .unwrap_or_else(|| kind.default_size(viewport_of(window)));
                cx.global_mut::<WindowSizes>().drag = Some(Drag {
                    key: key.clone(),
                    kind,
                    edge,
                    press: event.position,
                    start,
                    saved,
                });
                cx.notify(root);
            })
            // A click with no drag lets go before the cover is drawn.
            .on_mouse_up(MouseButton::Left, move |_, _, cx| {
                if cx.global_mut::<WindowSizes>().drag.take().is_some() {
                    cx.notify(root);
                }
            });
        let size = |n: i8| {
            if n == 0 {
                None
            } else {
                Some(px(if edge.x != 0 && edge.y != 0 { CORNER } else { EDGE }))
            }
        };
        let handle = match edge.x {
            -1 => handle.left_0(),
            1 => handle.right_0(),
            _ => handle.left(px(CORNER)).right(px(CORNER)),
        };
        let handle = match edge.y {
            -1 => handle.top_0(),
            1 => handle.bottom_0(),
            _ => handle.top(px(CORNER)).bottom(px(CORNER)),
        };
        let handle = match (size(edge.x), size(edge.y)) {
            (Some(w), Some(h)) => handle.w(w).h(h),
            (Some(w), None) => handle.w(w),
            (None, Some(h)) => handle.h(h),
            (None, None) => handle,
        };
        out.push(handle.into_any_element());
    }
    out
}

/// Size the window being dragged for the pointer at `position`.
fn follow(drag: &Drag, position: Point<Pixels>, root: EntityId, window: &Window, cx: &mut App) {
    let delta = position - drag.press;
    let delta = (f32::from(delta.x), f32::from(delta.y));
    let size = dragged(drag.kind, drag.edge, drag.start, drag.saved, delta, viewport_of(window));
    let sizes = cx.global_mut::<WindowSizes>();
    if sizes.saved.get(&drag.key) != Some(&size) {
        sizes.saved.insert(drag.key.clone(), size);
        cx.notify(root);
    }
}

/// End the drag under way, if one is, and save the sizes.
fn finish(root: EntityId, cx: &mut App) {
    if cx.global_mut::<WindowSizes>().drag.take().is_some() {
        save(cx.global::<WindowSizes>().saved.clone(), cx);
        cx.notify(root);
    }
}

/// While a drag is under way: a cover over the whole layer that keeps the
/// resize cursor, follows the pointer and saves the size when it lets go.
pub fn drag_cover(root: EntityId, cx: &App) -> Option<AnyElement> {
    let drag = Rc::new(cx.global::<WindowSizes>().drag.clone()?);
    let cursor = drag.edge.cursor();
    let end = {
        let drag = drag.clone();
        move |position: Point<Pixels>, window: &mut Window, cx: &mut App| {
            if cx.global::<WindowSizes>().drag.is_none() {
                return;
            }
            follow(&drag, position, root, window, cx);
            finish(root, cx);
        }
    };
    let end = Rc::new(end);
    let end_out = end.clone();
    Some(
        div()
            .id("window-resize-cover")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .cursor(cursor)
            .on_mouse_move(move |event, window, cx| {
                // The button went up where the cover didn't hear it (a tap
                // before the cover was drawn): the drag is over.
                if event.dragging() {
                    follow(&drag, event.position, root, window, cx);
                } else {
                    finish(root, cx);
                }
            })
            .on_mouse_up(MouseButton::Left, move |event, window, cx| {
                end(event.position, window, cx)
            })
            .on_mouse_up_out(MouseButton::Left, move |event, window, cx| {
                end_out(event.position, window, cx)
            })
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: (f32, f32) = (1600., 1000.);

    #[test]
    fn sizes_stay_between_the_minimum_and_the_app_window() {
        let huge = Saved { width: 5000., height: Some(5000.) };
        assert_eq!(
            clamp(Kind::Dialog, huge, VIEW),
            Saved { width: 1600. - 32., height: Some(1000. - 32.) }
        );
        let tiny = Saved { width: 10., height: Some(10.) };
        assert_eq!(clamp(Kind::Compact, tiny, VIEW), Saved { width: 560., height: Some(240.) });
        // A compact window that fits its content still does.
        let fits = Saved { width: 700., height: None };
        assert_eq!(clamp(Kind::Compact, fits, VIEW), fits);
    }

    #[test]
    fn a_saved_size_bigger_than_a_smaller_app_window_shrinks_to_fit() {
        let saved = Saved { width: 1400., height: Some(900.) };
        let small = (600., 400.);
        // Smaller than the minimum too: the app window wins.
        assert_eq!(clamp(Kind::Dialog, saved, small), Saved { width: 568., height: Some(368.) });
    }

    #[test]
    fn centred_sides_move_together_and_edges_follow_the_pointer() {
        let saved = Saved { width: 640., height: None };
        let right = Edge { x: 1, y: 0 };
        let s = dragged(Kind::Compact, right, (640., 300.), saved, (30., 99.), VIEW);
        // Width only: the height still fits the content.
        assert_eq!(s, Saved { width: 700., height: None });
        let left = Edge { x: -1, y: 0 };
        let s = dragged(Kind::Compact, left, (640., 300.), saved, (-30., 0.), VIEW);
        assert_eq!(s.width, 700.);
        let bottom = Edge { x: 0, y: 1 };
        let s = dragged(Kind::Compact, bottom, (640., 300.), saved, (0., 50.), VIEW);
        assert_eq!(s, Saved { width: 640., height: Some(350.) });
        // Up and down only: the width is the saved one, whatever was measured.
        let s = dragged(Kind::Compact, bottom, (638., 300.), saved, (5., 50.), VIEW);
        assert_eq!(s.width, 640.);
        // A dialog's bottom edge stays under the pointer as its top moves up.
        let d = Saved { width: 860., height: Some(620.) };
        let s = dragged(Kind::Dialog, bottom, (860., 620.), d, (0., 60.), VIEW);
        let h = s.height.unwrap();
        let bottom_before = Kind::Dialog.top(620., 1000.) + 620.;
        let bottom_after = Kind::Dialog.top(h, 1000.) + h;
        assert!((bottom_after - bottom_before - 60.).abs() < 0.01);
        let top = Edge { x: 0, y: -1 };
        let s = dragged(Kind::Dialog, top, (860., 620.), d, (0., -40.), VIEW);
        let h = s.height.unwrap();
        assert!((Kind::Dialog.top(h, 1000.) - (Kind::Dialog.top(620., 1000.) - 40.)).abs() < 0.01);
    }

    #[test]
    fn a_dialog_saved_without_a_height_gets_its_default() {
        let mut sizes = WindowSizes::default();
        sizes.saved.insert("a/b".to_owned(), Saved { width: 900., height: None });
        let got = sizes.get("a/b", Kind::Dialog, VIEW).unwrap();
        assert_eq!(got, Saved { width: 900., height: Kind::Dialog.default_size(VIEW).height });
        // A compact one keeps fitting its content.
        assert_eq!(sizes.get("a/b", Kind::Compact, VIEW).unwrap().height, None);
        assert_eq!(sizes.get("gone/panel", Kind::Dialog, VIEW), None);
    }

    #[test]
    fn compact_windows_have_no_top_handles() {
        assert_eq!(Edge::all(Kind::Compact).len(), 5);
        assert!(Edge::all(Kind::Compact).iter().all(|e| e.y >= 0));
        assert_eq!(Edge::all(Kind::Dialog).len(), 8);
    }

    #[test]
    fn sizes_round_trip_and_bad_entries_are_dropped() {
        let dir = std::env::temp_dir().join(format!("hal-window-sizes-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("window-sizes.json");
        assert!(load_from(&file).is_empty(), "no file: no sizes");
        let mut sizes = BTreeMap::new();
        sizes.insert("hal.palette/palette".to_owned(), Saved { width: 700., height: None });
        sizes.insert("hal.settings/settings".to_owned(), Saved { width: 900., height: Some(640.) });
        save_to(&file, &sizes).unwrap();
        assert_eq!(load_from(&file), sizes);
        // One bad entry costs only itself; a panel that's gone is just kept.
        std::fs::write(
            &file,
            r#"{"a/b": {"width": 700}, "c/d": {"width": "wide"}, "e/f": {"width": -3}, "g/h": 4}"#,
        )
        .unwrap();
        let loaded = load_from(&file);
        assert_eq!(loaded.keys().collect::<Vec<_>>(), ["a/b"]);
        // A file that isn't JSON at all: no sizes, and nothing breaks.
        std::fs::write(&file, b"{not json").unwrap();
        assert!(load_from(&file).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
