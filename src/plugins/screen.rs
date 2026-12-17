//! What's on screen, kept by the host so any plugin can read the current
//! picture (after a hot reload, a crash or `hal restart` too):
//!
//! - every mounted plugin view: what it shows (its reference), and which view's
//!   slot mounted it. Rebuilt each frame from the views that rendered;
//! - which view has focus: the innermost one the user last pressed the mouse
//!   in, or whose input got keyboard focus. The active thread follows it;
//! - the catalog of things panes can show, as plugins publish it;
//! - what the layout keeps shown off screen (another workspace's panes),
//!   which counts as shown for keeping things alive (`set-offscreen`);
//! - what the layout says the workspace on screen is about: its project and
//!   the thread it shows (`set-workspace-context`).
//!
//! - the focusable widgets each view draws (inputs, terminals, file views),
//!   and which one had keyboard focus last in each view's subtree, so
//!   `focus-view` can hand the keyboard to any view, whoever drew it;
//! - each view's own focus handle, which has the keyboard when the view
//!   itself does rather than a widget in it (`focus-view-itself`);
//! - the popups open (overlays with a `click-outside` handler), so Esc can
//!   close the topmost one ([`close_top_popup`]);
//! - when the user last clicked or pressed a key that moves about
//!   ([`note_user_input`]), so plugins can tell what the user did from what
//!   a plugin or an agent did (`user-input-age`).
//!
//! Changes reach plugins as `views-changed`, `focus-changed` and
//! `catalog-changed`. The layout still owns the arrangement; this only indexes it.
//!
//! A restart in place hands over which view had focus, and which widget in
//! it the keyboard ([`export_focus`]); the new build puts both back once that
//! view is drawn again ([`import_focus`]).

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    sync::Mutex,
    time::{Duration, Instant},
};

use gpui::{App, FocusHandle, Global, SharedString, WeakEntity, Window};

use hal_remote_proto as proto;

use super::{
    registry::{self, PluginRegistry},
    root,
    runtime::{t, wit::hal::plugin::host as h},
    view::PluginView,
};
use crate::{
    app_state,
    computers::{
        ids,
        mirror::{Mirror, Server, ServerState},
        routing,
    },
};

/// One mounted view (see `t::ViewEntry`). Made once per view, which hands
/// it over on every frame it draws: cloning it only counts references.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewRecord {
    pub id: u64,
    pub plugin: SharedString,
    pub surface: SharedString,
    pub reference: SharedString,
    pub props: SharedString,
    pub parent: Option<u64>,
    pub slot: SharedString,
}

impl ViewRecord {
    pub fn to_wit(&self) -> t::ViewEntry {
        t::ViewEntry {
            id: self.id,
            plugin: self.plugin.to_string(),
            surface: self.surface.to_string(),
            reference: self.reference.to_string(),
            props: self.props.to_string(),
            parent: self.parent,
            slot: self.slot.to_string(),
        }
    }
}

/// A view as it was last drawn: what it is, and its size, which together
/// make the `t::ViewInfo` that events from it are delivered with.
#[derive(Clone, Debug)]
pub struct DrawnView {
    pub record: ViewRecord,
    /// In whole px (`view-info.width`/`height`).
    pub size: (f32, f32),
}

impl DrawnView {
    pub fn info(&self) -> t::ViewInfo {
        t::ViewInfo {
            id: self.record.id,
            surface: self.record.surface.to_string(),
            props: self.record.props.to_string(),
            reference: self.record.reference.to_string(),
            width: self.size.0,
            height: self.size.1,
            form_factor: t::FormFactor::Desktop,
            project: None,
            thread: None,
        }
    }
}

#[derive(Default)]
pub struct Screen {
    /// The top-level views (the layout, the modal, the hint, the toasts) the
    /// root drew in the frame being drawn. The frame's views are these and
    /// the views their slots mounted, as each last rendered: a view whose
    /// content didn't change is reused from the frame before without
    /// rendering, so it can't report itself.
    drawing_top: Vec<WeakEntity<PluginView>>,
    /// The top-level view ids from the last committed frame, so `commit_frame`
    /// can tell when a modal/toast/layout was added or removed even if no
    /// remaining `PluginView` re-rendered.
    last_top: Vec<gpui::EntityId>,
    /// Whether any `PluginView` rendered or frame state changed since the last
    /// `commit_frame`. When false and `drawing_top` matches `last_top`,
    /// `commit_frame` skips `collect_frame`.
    dirty: bool,
    /// Counts the frames the root has begun (see [`frame`]).
    frame: u64,
    /// As of the last finished frame: what `views` returns.
    pub views: Vec<ViewRecord>,
    pub focused: Option<u64>,
    /// Set by the views under a mouse press, outermost first, so the
    /// innermost one wins; committed once the press has been dispatched.
    pending_focus: Option<u64>,
    /// This device's dismissed final questions, by qualified thread id.
    dismissed_questions: HashMap<String, u64>,
    /// Entries plugins published, by plugin id.
    pub catalogs: BTreeMap<String, Vec<t::CatalogEntry>>,
    /// References each layout plugin keeps shown off screen (`set-offscreen`):
    /// only the current layout's count (see [`offscreen`]).
    offscreen: BTreeMap<String, Vec<String>>,
    /// Test override for [`current_layout_plugin`] when no wasm layout is loaded.
    #[cfg(test)]
    pub(crate) test_layout_plugin: Option<String>,
    /// What a layout says (`offscreen`, `workspaces`) changed since the last
    /// finished frame: that frame's commit tells plugins (see [`set_offscreen`]).
    layout_said_changed: bool,
    /// What each layout plugin says its workspace on screen is about
    /// (`set-workspace-context`). Only the current layout's counts (see
    /// [`current_workspace`]).
    workspaces: BTreeMap<String, WorkspaceContext>,
    /// Focusable widgets each view drew, in order, as of the last finished frame.
    focusables: HashMap<u64, Vec<FocusHandle>>,
    /// The widget that last had keyboard focus in each view or below it.
    last_focused: HashMap<u64, FocusHandle>,
    /// Each view's own focus handle and what it was drawn as, as of the last
    /// finished frame.
    own: HashMap<u64, (FocusHandle, DrawnView)>,
    /// Popups drawn in the last finished frame, in drawing order: a popup
    /// inside another, or in a view mounted inside it, comes after it.
    popups: Vec<Popup>,
    /// When the user last clicked or pressed a key that moves about.
    user_input: Option<Instant>,
    /// When the user last clicked or pressed any key, typing included.
    any_input: Option<Instant>,
}

/// An overlay drawn with `click-outside` handlers: a menu, a popover.
#[derive(Clone)]
pub struct Popup {
    /// The view that drew it.
    pub view: u64,
    pub owner: WeakEntity<PluginView>,
    /// Its `click-outside` actions, which close it.
    pub actions: Vec<String>,
}

impl Global for Screen {}

/// The window's root is about to render: start collecting the views it
/// draws, and compare them with the last frame's once this one is drawn.
pub fn begin_frame(window: &Window, cx: &mut App) {
    let screen = cx.default_global::<Screen>();
    screen.drawing_top.clear();
    screen.frame += 1;
    window.defer(cx, end_frame);
}

/// The root drew top-level view `view` (the layout, the modal…) this frame.
pub fn drew_top(view: &gpui::Entity<PluginView>, cx: &mut App) {
    cx.default_global::<Screen>().drawing_top.push(view.downgrade());
}

/// A `PluginView` rendered (or frame state changed): the next `commit_frame`
/// must rebuild its view snapshot.
pub fn mark_dirty(cx: &mut App) {
    cx.default_global::<Screen>().dirty = true;
}

/// The frame being drawn, or the last one drawn between frames: a number
/// that grows by one each frame.
pub fn frame(cx: &App) -> u64 {
    cx.try_global::<Screen>().map_or(0, |s| s.frame)
}

/// The plugin views of the frame being drawn (between frames: of the last
/// one), depth first from the top-level views the root drew, through the
/// views each one's slots mounted when it last rendered.
pub fn drawn_views(cx: &App) -> Vec<gpui::Entity<PluginView>> {
    let Some(screen) = cx.try_global::<Screen>() else {
        return Vec::new();
    };
    let mut out: Vec<gpui::Entity<PluginView>> = Vec::new();
    let mut stack: Vec<gpui::Entity<PluginView>> =
        screen.drawing_top.iter().rev().filter_map(WeakEntity::upgrade).collect();
    while let Some(view) = stack.pop() {
        // A view is drawn once a frame; a second visit would mean a slot
        // mounted its own ancestor (which GPUI wouldn't draw either).
        if out.contains(&view) {
            continue;
        }
        stack.extend(view.read(cx).child_views().into_iter().rev());
        out.push(view);
    }
    out
}

/// Esc: close the topmost popup, as a click outside it would. While a modal
/// is open only a popup inside it counts; the modal covers the rest.
/// Whether there was one.
pub fn close_top_popup(cx: &mut App) -> bool {
    let modal = root::modal_open(cx);
    let screen = cx.default_global::<Screen>();
    let in_modal = |view: u64| {
        lineage(&screen.views, view)
            .iter()
            .any(|id| screen.views.iter().any(|v| v.id == *id && v.slot == "modal"))
    };
    let Some(ix) = screen.popups.iter().rposition(|p| !modal || in_modal(p.view)) else {
        return false;
    };
    // Gone from the list now, so a second Esc before the next frame closes
    // the one under it rather than this one again.
    let popup = screen.popups.remove(ix);
    let Some(owner) = popup.owner.upgrade() else {
        return false;
    };
    owner.update(cx, |view, cx| view.fire_actions(popup.actions, cx));
    true
}

/// The view that has the keyboard itself, not a widget in it: its plugin
/// and what it rendered as.
pub fn focused_itself(window: &Window, cx: &App) -> Option<(String, t::ViewInfo)> {
    let screen = cx.try_global::<Screen>()?;
    let (_, drawn) = screen.own.values().find(|(handle, _)| handle.is_focused(window))?;
    Some((drawn.record.plugin.to_string(), drawn.info()))
}

/// Whether view `view` has the keyboard itself (not a widget in it).
#[cfg(target_os = "macos")]
pub fn view_focused_itself(view: u64, window: &Window, cx: &App) -> bool {
    cx.try_global::<Screen>()
        .and_then(|s| s.own.get(&view))
        .is_some_and(|(handle, _)| handle.is_focused(window))
}

/// `handle` got the keyboard: if it's a view's own, focus moves to that view.
pub fn focus_owner(handle: &FocusHandle, cx: &mut App) {
    let owner =
        cx.default_global::<Screen>().own.iter().find(|(_, (h, _))| h == handle).map(|(id, _)| *id);
    if owner.is_some() {
        focus(owner, cx);
    }
}

/// Whether `handle` was drawn in the last frame, by any view.
pub fn is_drawn(handle: &FocusHandle, cx: &App) -> bool {
    cx.try_global::<Screen>().is_some_and(|s| s.focusables.values().any(|hs| hs.contains(handle)))
}

/// Give the keyboard to view `view` itself (`host::focus-view-itself`).
pub fn focus_view_itself(view: u64, window: &mut Window, cx: &mut App) {
    let Some((handle, _)) = cx.default_global::<Screen>().own.get(&view).cloned() else {
        return;
    };
    window.focus(&handle, cx);
    focus(Some(view), cx);
}

fn end_frame(window: &mut Window, cx: &mut App) {
    commit_frame(window, cx);
    restore_focus(window, cx);
}

/// What the views drawn this frame registered, in drawing order.
#[derive(Default)]
struct Frame {
    views: Vec<ViewRecord>,
    focusables: HashMap<u64, Vec<FocusHandle>>,
    own: HashMap<u64, (FocusHandle, DrawnView)>,
    popups: Vec<Popup>,
}

impl Frame {
    /// A pane the host draws in a view's slot itself (`record` names it):
    /// a view of its own, whose one widget is `handle`, so `focus_view`
    /// reaches it.
    fn add_host_pane(&mut self, record: &ViewRecord, handle: &FocusHandle) {
        let drawn = DrawnView { record: record.clone(), size: (0., 0.) };
        self.views.push(record.clone());
        self.own.insert(record.id, (handle.clone(), drawn));
        self.focusables.insert(record.id, vec![handle.clone()]);
    }
}

/// What the views drawn this frame registered when each last rendered.
fn collect_frame(cx: &App) -> Frame {
    let mut frame = Frame::default();
    for view in drawn_views(cx) {
        let view = view.read(cx);
        let drawn = view.drawn();
        let id = drawn.record.id;
        frame.views.push(drawn.record.clone());
        frame.own.insert(id, (gpui::Focusable::focus_handle(view, cx), drawn));
        let focusables = view.drawn_focusables();
        if !focusables.is_empty() {
            frame.focusables.insert(id, focusables.to_vec());
        }
        for (record, handle) in view.drawn_host_panes() {
            frame.add_host_pane(record, handle);
        }
        frame.popups.extend(view.drawn_popups().iter().cloned());
    }
    frame
}

#[cfg(test)]
thread_local! {
    static COLLECT_FRAME_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn record_last_focused(
    focusables: &HashMap<u64, Vec<FocusHandle>>,
    last_focused: &mut HashMap<u64, FocusHandle>,
    views: &[ViewRecord],
    focused: Option<FocusHandle>,
) {
    // Remember the focused widget for its view and every view around it.
    let owner = focused
        .as_ref()
        .and_then(|f| focusables.iter().find(|(_, hs)| hs.contains(f)).map(|(id, _)| *id));
    if let (Some(handle), Some(owner)) = (focused, owner) {
        for id in lineage(views, owner) {
            last_focused.insert(id, handle.clone());
        }
    }
}

fn commit_frame(window: &mut Window, cx: &mut App) {
    let focused = window.focused(cx);
    let (needs_collect, layout_said_changed) = {
        let screen = cx.default_global::<Screen>();
        let same_top = screen.drawing_top.len() == screen.last_top.len()
            && screen
                .drawing_top
                .iter()
                .zip(screen.last_top.iter())
                .all(|(w, id)| w.entity_id() == *id);
        let dirty = std::mem::take(&mut screen.dirty);
        let layout_said = std::mem::take(&mut screen.layout_said_changed);
        (dirty || layout_said || !same_top, layout_said)
    };
    if !needs_collect {
        let screen = cx.default_global::<Screen>();
        record_last_focused(&screen.focusables, &mut screen.last_focused, &screen.views, focused);
        return;
    }
    #[cfg(test)]
    COLLECT_FRAME_COUNT.with(|c| c.set(c.get() + 1));
    let frame = collect_frame(cx);
    let screen = cx.default_global::<Screen>();
    screen.last_top.clear();
    screen.last_top.extend(screen.drawing_top.iter().map(|w| w.entity_id()));
    screen.focusables = frame.focusables;
    screen.own = frame.own;
    screen.popups = frame.popups;
    record_last_focused(&screen.focusables, &mut screen.last_focused, &frame.views, focused);
    screen.last_focused.retain(|id, _| frame.views.iter().any(|v| v.id == *id));
    if frame.views == screen.views && !layout_said_changed {
        return;
    }
    // Claude Settings shows its folder picker inline. Refresh its quick picks
    // when the section appears, including a return to a cached Settings view.
    let claude_settings =
        |v: &ViewRecord| v.plugin == crate::agent::CLAUDE && v.surface == "settings";
    let opened_folder_picker =
        frame.views.iter().any(claude_settings) && !screen.views.iter().any(claude_settings);
    screen.views = frame.views;
    if opened_folder_picker {
        crate::claude::config_dir::refresh_found(cx);
    }
    // The layout and the views now describe the same frame.
    crate::computers::sync_subscriptions(cx);
    registry::broadcast(t::HostEvent::ViewsChanged, cx);
}

/// A mouse press reached view `id` (capture phase: outer views first).
pub fn press(id: u64, cx: &mut App) {
    // The user picked where to be: a restart's focus doesn't come back over it.
    restoring().take();
    let screen = cx.default_global::<Screen>();
    let first = screen.pending_focus.is_none();
    screen.pending_focus = Some(id);
    if first {
        cx.defer(|cx| {
            if let Some(id) = cx.default_global::<Screen>().pending_focus.take() {
                focus(Some(id), cx);
                seen_at(id, cx);
            }
        });
    }
}

/// A click in view `id`: the thread it's part of (its conversation, the
/// header or composer naming it) has been looked at, even when the view
/// already had the focus (back from another app, say).
fn seen_at(id: u64, cx: &mut App) {
    let place = cx.try_global::<Screen>().and_then(|s| place_at(&s.views, id));
    if let Some(thread) = place.as_deref().and_then(|p| p.strip_prefix("thread:")) {
        app_state::get(cx).update(cx, |s, cx| s.mark_seen(thread, cx));
    }
}

/// Whether the user is in thread `id` now: the window has the focus, and so
/// does a view that's part of the thread (see [`place_at`]).
pub fn in_thread(id: &str, cx: &App) -> bool {
    let focused = cx.active_window().is_some() || crate::dev::assume_focused();
    focused
        && cx.try_global::<Screen>().is_some_and(|s| {
            s.focused
                .and_then(|view| place_at(&s.views, view))
                .is_some_and(|place| place.strip_prefix("thread:") == Some(id))
        })
}

/// What view `id` shows, when the last frame drew it straight in a pane
/// of the window's layout: not in a window, in another panel's slot, or
/// kept off screen.
pub fn in_layout_pane(id: u64, cx: &App) -> Option<String> {
    layout_pane_shows(&cx.try_global::<Screen>()?.views, id)
}

fn layout_pane_shows(views: &[ViewRecord], id: u64) -> Option<String> {
    let view = views.iter().find(|v| v.id == id)?;
    let parent = views.iter().find(|v| Some(v.id) == view.parent)?;
    (parent.parent.is_none() && parent.slot == "layout").then(|| view.reference.to_string())
}

/// Keys that move about rather than type, besides those held with ⌘, ⌃ or ⌥.
const MOVING_KEYS: [&str; 11] =
    ["enter", "escape", "tab", "up", "down", "left", "right", "pageup", "pagedown", "home", "end"];

/// The user clicked (`keystroke` is none) or pressed `keystroke`: note it if
/// it moves about rather than types (see `user-input-age`).
pub fn note_user_input(keystroke: Option<&gpui::Keystroke>, cx: &mut App) {
    let screen = cx.default_global::<Screen>();
    let now = Instant::now();
    screen.any_input = Some(now);
    if keystroke.is_none_or(moves_about) {
        screen.user_input = Some(now);
    }
}

fn moves_about(keystroke: &gpui::Keystroke) -> bool {
    let m = keystroke.modifiers;
    m.platform || m.control || m.alt || MOVING_KEYS.contains(&keystroke.key.as_str())
}

/// How long ago the user last clicked or pressed a key that moves about.
pub fn user_input_age(cx: &App) -> Option<Duration> {
    cx.try_global::<Screen>()?.user_input.map(|at| at.elapsed())
}

/// How long ago the user last clicked or pressed any key (see `updater`'s
/// idle restart).
pub fn any_input_age(cx: &App) -> Option<Duration> {
    cx.try_global::<Screen>()?.any_input.map(|at| at.elapsed())
}

/// How long ago the user last touched the Mac at all: a key, a click, a
/// scroll or a mouse move, in any app. Unlike [`any_input_age`] this sees
/// work in other apps beside the window, and reading that only scrolls or
/// moves the mouse.
/// One quick call into the window server; it needs no permission.
pub fn mac_input_age(cx: &App) -> Option<Duration> {
    // Tests never read the machine's own input: whether its user happens to
    // be typing mustn't change what they see (nobody is at it).
    if cfg!(test) {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        use objc2_core_graphics::{CGEventSource, CGEventSourceStateID, CGEventType};
        // `kCGAnyInputEventType` (`~0`), which the crate doesn't export.
        const ANY_INPUT: CGEventType = CGEventType(u32::MAX);
        let _ = cx;
        let secs = CGEventSource::seconds_since_last_event_type(
            CGEventSourceStateID::CombinedSessionState,
            ANY_INPUT,
        );
        Duration::try_from_secs_f64(secs).ok()
    }
    // Elsewhere, only input in this app counts: close enough off the Mac.
    #[cfg(not(target_os = "macos"))]
    any_input_age(cx)
}

/// Move focus to a view (or none). Plugins hear `focus-changed`, and the
/// active thread follows: it becomes the first `thread:` reference on the
/// focused view or its ancestors.
pub fn focus(id: Option<u64>, cx: &mut App) {
    let screen = cx.default_global::<Screen>();
    if screen.focused == id {
        return;
    }
    screen.focused = id;
    let thread = id.and_then(|id| thread_at(&screen.views, id));
    let place = id.and_then(|id| place_at(&screen.views, id));
    if let Some(thread) = thread {
        let state = app_state::get(cx);
        state.update(cx, |s, cx| s.select_thread(&thread, cx));
    }
    if let Some(place) = place {
        super::recent::visit(&place, cx);
    }
    crate::computers::panels::focus_changed(id, cx);
    registry::broadcast(t::HostEvent::FocusChanged(id), cx);
}

/// Widget `handle` got (or is getting) the keyboard: move focus to the view
/// that drew it. `drew` is the view that drew it last. An input more than one
/// view draws keeps the focused view when that's one of them, so focusing it
/// doesn't jump to the other. A no-op when focus is already there, so a
/// plugin that focuses an input on `focus-changed` doesn't loop.
pub fn focus_widget(handle: &FocusHandle, drew: Option<u64>, cx: &mut App) {
    let screen = cx.default_global::<Screen>();
    if let Some(owner) = widget_owner(&screen.focusables, screen.focused, handle, drew) {
        focus(Some(owner), cx);
    }
}

/// The view `focus_widget` moves focus to: `focused` if it drew `handle` in
/// the last frame, else `drew`.
fn widget_owner<H: PartialEq>(
    focusables: &HashMap<u64, Vec<H>>,
    focused: Option<u64>,
    handle: &H,
    drew: Option<u64>,
) -> Option<u64> {
    focused.filter(|id| focusables.get(id).is_some_and(|hs| hs.contains(handle))).or(drew)
}

/// Give the keyboard to view `view` (`host::focus-view`): to the widget that
/// last had focus in it or below it, else to the first one it or a view
/// inside it draws. A view without widgets takes the keyboard itself so
/// its shortcuts work as soon as its tab is selected.
pub fn focus_view(view: u64, window: &mut Window, cx: &mut App) {
    let screen = cx.default_global::<Screen>();
    let Some(target) =
        pick_focus(&screen.views, &screen.focusables, screen.last_focused.get(&view), view)
    else {
        return;
    };
    match target {
        Some((owner, handle)) => {
            window.focus(&handle, cx);
            focus(Some(owner), cx);
        }
        None => focus_view_itself(view, window, cx),
    }
}

/// A modal (⌘K, a window panel, an approval card) closed: give the keyboard
/// back to `handle`, the widget that had it when the modal opened, if it was
/// drawn in the last frame; else to view `view` (`focus_view`), the focused
/// view then. Not if something drawn already has the keyboard: what the
/// modal did moved it there. Either way, focus ends up on a view that's on
/// screen (or none), not on the modal's. `going`: the modal's view (its id
/// and its own handle), when it's still drawn as it fades out: what's in it
/// counts as gone.
pub fn return_keyboard(
    handle: Option<&FocusHandle>,
    view: Option<u64>,
    going: Option<(u64, &FocusHandle)>,
    window: &mut Window,
    cx: &mut App,
) {
    let there = |h: &FocusHandle, window: &Window| {
        h.is_rendered(window) && !going.is_some_and(|(_, g)| g.contains(h, window))
    };
    let handle = handle.filter(|h| there(h, window));
    let view = view.filter(|v| going.is_none_or(|(id, _)| *v != id));
    if !window.focused(cx).is_some_and(|f| there(&f, window)) {
        if let Some(handle) = handle {
            window.focus(handle, cx);
            follow(handle, view, cx);
            return;
        }
        if let Some(view) = view {
            focus_view(view, window, cx);
        }
    }
    let screen = cx.default_global::<Screen>();
    if screen.focused.is_some_and(|id| !on_screen(&screen.views, id)) {
        match window.focused(cx).filter(|f| f.is_rendered(window)) {
            Some(focused) => follow(&focused, view, cx),
            None => focus(None, cx),
        }
    }
}

/// Focus moves to the view that drew `handle` in the last frame (`prefer`
/// when it's one of them), or whose own handle it is; else to `prefer`, if
/// it's on screen.
fn follow(handle: &FocusHandle, prefer: Option<u64>, cx: &mut App) {
    let screen = cx.default_global::<Screen>();
    let drew = screen
        .focusables
        .iter()
        .find(|(_, hs)| hs.contains(handle))
        .map(|(id, _)| *id)
        .or_else(|| screen.own.iter().find(|(_, (h, _))| h == handle).map(|(id, _)| *id));
    let prefer = prefer.filter(|id| on_screen(&screen.views, *id));
    let owner = widget_owner(&screen.focusables, prefer, handle, drew).or(prefer);
    focus(owner, cx);
}

fn on_screen(views: &[ViewRecord], id: u64) -> bool {
    views.iter().any(|v| v.id == id)
}

/// What `focus_view` focuses: `None` if `view` isn't on screen, else the
/// widget (and the view that drew it), or `Some(None)` if there's none.
#[expect(clippy::option_option, reason = "the doc comment says what each level means")]
fn pick_focus(
    views: &[ViewRecord],
    focusables: &HashMap<u64, Vec<FocusHandle>>,
    last: Option<&FocusHandle>,
    view: u64,
) -> Option<Option<(u64, FocusHandle)>> {
    views.iter().find(|v| v.id == view)?;
    let all = subtree_focusables(views, focusables, view);
    let pick = last.and_then(|last| all.iter().find(|(_, h)| *h == last)).or_else(|| all.first());
    Some(pick.map(|(id, h)| (*id, (*h).clone())))
}

/// The focusable widgets `view` and the views inside it draw, in drawing
/// order (parents first), with the view that drew each.
fn subtree_focusables<'a, H>(
    views: &[ViewRecord],
    focusables: &'a HashMap<u64, Vec<H>>,
    view: u64,
) -> Vec<(u64, &'a H)> {
    views
        .iter()
        .filter(|v| lineage(views, v.id).contains(&view))
        .flat_map(|v| focusables.get(&v.id).into_iter().flatten().map(move |h| (v.id, h)))
        .collect()
}

/// `id` and its ancestors, innermost first.
fn lineage(views: &[ViewRecord], mut id: u64) -> Vec<u64> {
    let mut out = vec![id];
    // Parent chains are short; the bound only guards against a cycle.
    for _ in 0..views.len() {
        let Some(parent) = views.iter().find(|v| v.id == id).and_then(|v| v.parent) else { break };
        out.push(parent);
        id = parent;
    }
    out
}

/// The thread a view shows, or the nearest ancestor that shows one.
fn thread_at(views: &[ViewRecord], mut id: u64) -> Option<String> {
    // Parent chains are short; the bound only guards against a cycle.
    for _ in 0..views.len() {
        let view = views.iter().find(|v| v.id == id)?;
        if let Some(thread) = view.reference.strip_prefix("thread:").filter(|t| !t.is_empty()) {
            return Some(thread.to_owned());
        }
        id = view.parent?;
    }
    None
}

/// The place behind view `id`, for `recent`: the first thing it or a view
/// around it shows that isn't a panel (`thread:…`, `file:…`, `terminal:…`,
/// a plugin's own kind). A panel that names its thread in its props (a
/// conversation's header, its composer) counts as that thread. A panel the
/// layout or the modal shows itself (the sidebar, ⌘K) ends the search:
/// clicking in the sidebar isn't going anywhere. One inside another view
/// is part of it, so the search goes on up.
fn place_at(views: &[ViewRecord], mut id: u64) -> Option<String> {
    // Parent chains are short; the bound only guards against a cycle.
    for _ in 0..views.len() {
        let view = views.iter().find(|v| v.id == id)?;
        match view.reference.split_once(':') {
            Some(("panel", _)) => {
                if let Some(thread) = props_thread(&view.props) {
                    return Some(format!("thread:{thread}"));
                }
                // Shown by the layout or the modal (top-level views, with no
                // parent of their own): it's not part of anything, so nowhere.
                let parent = views.iter().find(|v| Some(v.id) == view.parent)?;
                parent.parent?;
            }
            Some((_, rest)) if !rest.is_empty() => return Some(view.reference.to_string()),
            _ => {}
        }
        id = view.parent?;
    }
    None
}

/// The `thread` a view's props name, if any (`{"thread":"<id>"}`).
fn props_thread(props: &str) -> Option<String> {
    // Most props are "{}": skip parsing those.
    if !props.contains("\"thread\"") {
        return None;
    }
    let props: serde_json::Value = serde_json::from_str(props).ok()?;
    props.get("thread")?.as_str().filter(|t| !t.is_empty()).map(str::to_owned)
}

/// A layout said what it shows in places that aren't on screen now
/// (`set-offscreen`). Plugins hear `views-changed`, since what counts as
/// shown changed, but only once the next frame is drawn: the layout says it
/// as it changes, before its views are drawn, so until then `views` is the
/// old picture. A tab brought to the front is in neither list yet, and
/// whatever it shows (a web page, a file) would look unshown and be closed.
pub fn set_offscreen(plugin: &str, mut references: Vec<String>, cx: &mut App) {
    references.sort_unstable();
    references.dedup();
    let screen = cx.default_global::<Screen>();
    // Only non-empty lists are kept.
    if references.is_empty() {
        if screen.offscreen.remove(plugin).is_none() {
            return;
        }
    } else if let Some(old) = screen.offscreen.get_mut(plugin) {
        if *old == references {
            return;
        }
        *old = references;
    } else {
        screen.offscreen.insert(plugin.to_owned(), references);
    }
    screen.layout_said_changed = true;
    cx.refresh_windows();
    // Plugins read it (`offscreen`, under `Topic::Views`); `apply_effects` leaves this to us.
    super::interests::bump(
        super::interests::Change::topic(super::runtime::wit::hal::plugin::host::Topic::Views),
        cx,
    );
}

/// What the current layout keeps shown off screen (sorted). A layout that
/// isn't the current one has nothing off screen.
pub fn offscreen(cx: &App) -> Vec<String> {
    let Some(screen) = cx.try_global::<Screen>() else { return Vec::new() };
    if screen.offscreen.is_empty() {
        return Vec::new();
    }
    let Some(plugin) = current_layout_plugin(cx) else { return Vec::new() };
    screen.offscreen.get(&plugin).cloned().unwrap_or_default()
}

/// What a workspace is about (`workspace-context`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceContext {
    /// The project folder it's tagged with.
    pub project: Option<String>,
    /// The thread it shows.
    pub thread: Option<String>,
}

/// A layout said what the workspace on screen is about
/// (`set-workspace-context`). As with [`set_offscreen`], plugins hear
/// `views-changed` once the next frame is drawn.
pub fn set_workspace_context(plugin: &str, context: Option<WorkspaceContext>, cx: &mut App) {
    let screen = cx.default_global::<Screen>();
    if screen.workspaces.get(plugin) == context.as_ref() {
        return;
    }
    match context {
        Some(context) => screen.workspaces.insert(plugin.to_owned(), context),
        None => screen.workspaces.remove(plugin),
    };
    screen.layout_said_changed = true;
    cx.refresh_windows();
}

/// What the current layout says the workspace on screen is about; none if it
/// doesn't say (or isn't the current layout).
pub fn current_workspace(cx: &App) -> Option<WorkspaceContext> {
    let screen = cx.try_global::<Screen>()?;
    if screen.workspaces.is_empty() {
        return None;
    }
    screen.workspaces.get(&current_layout_plugin(cx)?).cloned()
}

/// The plugin id of the current layout.
fn current_layout_plugin(cx: &App) -> Option<String> {
    #[cfg(test)]
    if let Some(plugin) = cx.try_global::<Screen>().and_then(|s| s.test_layout_plugin.clone()) {
        return Some(plugin);
    }
    let layout = registry::current_layout(cx)?;
    Some(
        registry::split_qualified(&layout).map_or(layout.as_str(), |(plugin, _)| plugin).to_owned(),
    )
}

/// What each view on screen shows (`view.reference`), one per view.
pub fn view_references(cx: &App) -> Vec<String> {
    cx.try_global::<Screen>()
        .map(|s| s.views.iter().map(|v| v.reference.to_string()).collect())
        .unwrap_or_default()
}

/// The threads views show, or the layout keeps off screen: the ones that
/// count as shown when keeping empty threads, auto-archiving, or picking one to reuse.
pub fn shown_threads(cx: &App) -> Vec<String> {
    let mut threads: Vec<String> = cx
        .try_global::<Screen>()
        .map(|s| {
            s.views
                .iter()
                .filter_map(|v| v.reference.strip_prefix("thread:").map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    threads
        .extend(offscreen(cx).iter().filter_map(|r| r.strip_prefix("thread:").map(str::to_owned)));
    threads.retain(|t| !t.is_empty());
    threads.sort_unstable();
    threads.dedup();
    threads
}

/// A plugin replaced its catalog entries.
pub fn publish(plugin: &str, entries: Vec<t::CatalogEntry>, cx: &mut App) {
    let screen = cx.default_global::<Screen>();
    // Only non-empty lists are kept, so an empty one always changes something.
    if entries.is_empty() {
        screen.catalogs.remove(plugin);
    } else if let Some(old) = screen.catalogs.get_mut(plugin) {
        let same = old.len() == entries.len()
            && old.iter().zip(&entries).all(|(a, b)| {
                (&a.reference, &a.title, &a.icon, &a.detail, a.busy)
                    == (&b.reference, &b.title, &b.icon, &b.detail, b.busy)
                    && a.resolves_in_place == b.resolves_in_place
                    && same_status(a.status.as_ref(), b.status.as_ref())
            });
        if same {
            return;
        }
        *old = entries;
    } else {
        screen.catalogs.insert(plugin.to_owned(), entries);
    }
    registry::broadcast(t::HostEvent::CatalogChanged, cx);
    // Paired computers' pane pickers list them too.
    crate::remote::published_changed(cx);
}

fn same_status(a: Option<&t::EntryStatus>, b: Option<&t::EntryStatus>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.kind == b.kind && a.label == b.label,
        _ => false,
    }
}

// ---- Every thread's activity: one forest ------------------------------------------------

/// Keep the sidebar's per-device dismissals with the other inputs to status.
pub fn set_dismissed_questions(questions: Vec<(String, u64)>, cx: &mut App) {
    use super::interests::{self, Change, Topics};
    let next: HashMap<_, _> = questions.into_iter().collect();
    let old = std::mem::replace(&mut cx.default_global::<Screen>().dismissed_questions, next);
    let next = &cx.global::<Screen>().dismissed_questions;
    let mut changed = old
        .keys()
        .filter(|id| old.get(*id) != next.get(*id))
        .chain(next.keys().filter(|id| !old.contains_key(*id)));
    let Some(first) = changed.next() else { return };
    // Dismissing or restoring a question affects one thread. At startup
    // the sidebar can restore many dismissals at once.
    let thread = changed.next().is_none().then(|| first.clone());
    let topics = Topics::of(h::Topic::Threads).with(h::Topic::Catalog);
    interests::bump(Change { topics, thread, ..Change::default() }, cx);
}

/// A later question in the same thread has its own item id.
pub fn question_visible(id: &str, question: Option<u64>, cx: &App) -> bool {
    question.is_some_and(|q| {
        cx.try_global::<Screen>().and_then(|s| s.dismissed_questions.get(id)) != Some(&q)
    })
}

/// A thread in the [`Forest`]: its id as plugins name it (a paired
/// computer's qualified), its parent's, and its own [`ThreadState`]. The
/// subthread fields are filled in by [`roll_up`].
struct Node<'a> {
    id: Cow<'a, str>,
    parent: Option<Cow<'a, str>>,
    state: ThreadState,
}

impl<'a> Node<'a> {
    /// One of this app's threads.
    fn local(thread: &'a crate::thread::Thread) -> Self {
        let parent = match &thread.parent {
            Some(crate::thread::ThreadParent::Thread(p)) => Some(Cow::Borrowed(p.as_str())),
            _ => None,
        };
        let state = ThreadState {
            waiting: waiting_of(thread),
            running: thread.is_running(),
            unseen: thread.finished_unseen(),
            asked: thread.asked(),
            bg_agents: thread.background_agent_count(),
            bg_commands: thread.background_command_count(),
            ..ThreadState::default()
        };
        Node { id: Cow::Borrowed(&thread.id), parent, state }
    }

    /// Server `server`'s thread, from its summary. `ours`: this Mac's
    /// device id there, so a worker reporting to one of this Mac's threads
    /// hangs under it.
    fn remote(server: &str, ours: Option<&str>, s: &'a proto::ThreadSummary) -> Self {
        let parent = match routing::parent(server, ours, s) {
            Some(t::ThreadParent::Thread(id)) => Some(Cow::Owned(id)),
            _ => None,
        };
        // As `hal_sdk::input_need` reads it: the summary doesn't say which
        // prompt waits, so a secret request shows as a permission one.
        let unconfirmed = s.outbox.iter().any(|o| o.unconfirmed);
        let waiting = match (s.needs_input, s.pending_question) {
            (false, _) => Waiting::None,
            (true, true) => Waiting::Question,
            (true, false) if unconfirmed => Waiting::Unconfirmed,
            (true, false) => Waiting::Permission,
        };
        let state = ThreadState {
            waiting,
            running: s.status == proto::ThreadStatus::Running,
            // Background threads are never marked unseen here either.
            unseen: s.unseen && !s.background,
            asked: s.asked.filter(|_| !s.background),
            bg_agents: s.bg_agents,
            bg_commands: s.bg_commands,
            ..ThreadState::default()
        };
        Node { id: Cow::Owned(ids::qualify(server, &s.id)), parent, state }
    }
}

/// [`remote_nodes_of`] every computer.
#[cfg(test)]
fn remote_nodes(mirror: &Mirror) -> impl Iterator<Item = Node<'_>> {
    remote_nodes_of(mirror, |_| true)
}

/// The mirrored threads of the paired computers `wanted` keeps, while a
/// computer's data is fresh: it's connected and sent its list on this
/// connection. Until then (offline, reconnecting) its threads add nothing,
/// not even to the threads they report to.
fn remote_nodes_of(
    mirror: &Mirror,
    wanted: impl Fn(&Server) -> bool,
) -> impl Iterator<Item = Node<'_>> {
    (mirror.servers().iter())
        .filter(|server| server.synced && server.info.state == ServerState::Connected)
        .filter(move |server| wanted(server))
        .flat_map(|server| {
            let ours = server.info.device_id.as_deref();
            (server.threads.values()).map(move |s| Node::remote(&server.info.id, ours, s))
        })
}

/// Whether one of `server`'s threads reports to one of this Mac's (a worker
/// started with `hal thread new --on`): only then can its threads change a
/// status here.
fn reports_here(server: &Server) -> bool {
    let ours = server.info.device_id.as_deref();
    (server.threads.values())
        .any(|s| (s.reports_to.as_deref()).is_some_and(|r| routing::our_thread(r, ours).is_some()))
}

/// Fill in each node's subthread fields (see [`roll_up_subthreads`]).
fn roll_up(nodes: &mut [Node<'_>]) {
    let subthreads = {
        let index: HashMap<&str, usize> =
            nodes.iter().enumerate().map(|(i, n)| (n.id.as_ref(), i)).collect();
        let links: Vec<_> = (nodes.iter())
            .map(|n| {
                let parent = n.parent.as_deref().and_then(|p| index.get(p).copied());
                (parent, n.state.waiting, n.state.running)
            })
            .collect();
        roll_up_subthreads(&links)
    };
    for (node, up) in nodes.iter_mut().zip(subthreads) {
        node.state.subthread_waiting = up.waiting;
        node.state.subthreads_working = up.working;
    }
}

/// This app's threads (newest first across projects, each with its
/// project) and the fresh mirrored ones, rolled up together: the one place
/// every thread's status comes from.
struct Forest<'a> {
    /// This app's threads, in [`Forest::nodes`]' order.
    local: Vec<(&'a SharedString, &'a crate::thread::Thread)>,
    /// The local ones first, then the mirrored ones.
    nodes: Vec<Node<'a>>,
}

impl<'a> Forest<'a> {
    /// `all`: every fresh computer's threads, else only those of computers
    /// with a worker of this Mac's ([`reports_here`]): enough for this
    /// Mac's threads' statuses (the catalog's), at less cost.
    fn of(cx: &'a App, all: bool) -> Self {
        let state = app_state::get(cx).read(cx);
        let projects = state.groups().map(|p| (&p.name, p.threads.iter().map(|t| t.read(cx))));
        let local = newest_first(projects, |t| t.updated_at);
        let mut nodes: Vec<_> = local.iter().map(|(_, t)| Node::local(t)).collect();
        if let Some(mirror) = crate::computers::mirror(cx) {
            nodes.extend(remote_nodes_of(mirror, |server| all || reports_here(server)));
        }
        for node in &mut nodes {
            if !question_visible(&node.id, node.state.asked, cx) {
                node.state.asked = None;
            }
        }
        roll_up(&mut nodes);
        Forest { local, nodes }
    }
}

/// What `thread-activity` says of a thread in this state.
fn activity(state: ThreadState) -> h::ThreadState {
    let wait = |w: Waiting| match w {
        Waiting::None => None,
        Waiting::Unconfirmed => Some(h::ThreadWait::Decision),
        Waiting::Permission => Some(h::ThreadWait::Permission),
        Waiting::Question => Some(h::ThreadWait::Question),
    };
    h::ThreadState {
        status: status_of(state),
        running: state.running,
        waiting: wait(state.waiting),
        idle_unseen: state.unseen && !state.running && state.waiting == Waiting::None,
        subthreads_working: state.subthreads_working,
        subthreads_waiting: wait(state.subthread_waiting),
    }
}

/// `thread-activity`: each of `threads` (local or qualified ids), in order.
pub fn thread_activity(threads: &[String], cx: &App) -> Vec<Option<h::ThreadState>> {
    if threads.is_empty() {
        return Vec::new();
    }
    // Only a remote thread asked for needs every computer's threads. A
    // local one's status depends on mirrored threads only through a worker
    // reporting here, whose computer `reports_here` keeps either way, so
    // it's the same (and the catalog's) without them.
    let forest = Forest::of(cx, threads.iter().any(|t| ids::is_remote(t)));
    let index: HashMap<&str, ThreadState> =
        forest.nodes.iter().map(|n| (n.id.as_ref(), n.state)).collect();
    threads.iter().map(|id| index.get(id.as_str()).copied().map(activity)).collect()
}

/// What `thread` waits on the user for itself.
fn waiting_of(thread: &crate::thread::Thread) -> Waiting {
    match thread.pending_prompts().next() {
        Some((_, tool)) if tool.name == "AskUserQuestion" => Waiting::Question,
        Some(_) => Waiting::Permission,
        None if thread.has_unconfirmed() => Waiting::Unconfirmed,
        // A secret request: shown as a permission prompt, as a paired
        // computer's summary has it.
        None if thread.secret_requests > 0 => Waiting::Permission,
        None => Waiting::None,
    }
}

/// What a thread's live descendants (subthreads, theirs, and so on) add to
/// its status.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Subthreads {
    /// The most pressing wait among them.
    waiting: Waiting,
    /// How many run a turn.
    working: u32,
}

/// Each thread's [`Subthreads`], by index into `threads`, given each one's
/// parent index, wait and whether it runs. Every busy thread adds itself to
/// each of its ancestors once; a cycle in the parent links ends the walk.
fn roll_up_subthreads(threads: &[(Option<usize>, Waiting, bool)]) -> Vec<Subthreads> {
    let mut out = vec![Subthreads::default(); threads.len()];
    // The walk (thread index + 1) that last reached each thread.
    let mut seen = vec![0; threads.len()];
    for (i, &(parent, waiting, running)) in threads.iter().enumerate() {
        if waiting == Waiting::None && !running {
            continue;
        }
        seen[i] = i + 1;
        let mut next = parent;
        while let Some(up) = next.filter(|&up| seen[up] != i + 1) {
            seen[up] = i + 1;
            let acc = &mut out[up];
            acc.waiting = acc.waiting.max(waiting);
            acc.working += u32::from(running);
            next = threads[up].0;
        }
    }
    out
}

/// Which prompt, if any, is waiting on the user, least pressing first.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Waiting {
    #[default]
    None,
    /// A queued message may have been delivered: the user sends it again or
    /// discards it (see `Thread::needs_user`).
    Unconfirmed,
    /// A tool permission approval waits for the user.
    Permission,
    /// An `AskUserQuestion` card waits for the user's answer.
    Question,
}

/// What [`status_of`] goes by.
#[derive(Clone, Copy, Default)]
struct ThreadState {
    waiting: Waiting,
    /// A turn runs.
    running: bool,
    /// A finished turn the user hasn't looked at.
    unseen: bool,
    /// The final question, if still visible on this device.
    asked: Option<u64>,
    /// The most pressing wait among its live descendants.
    subthread_waiting: Waiting,
    /// Its live descendants that run a turn.
    subthreads_working: u32,
    /// Background subagents still running.
    bg_agents: u32,
    /// Background shell commands or monitors still running.
    bg_commands: u32,
}

/// A thread's status in lists: waiting for you beats active work, which beats
/// an unanswered final question, then a subthread waiting for you, then
/// a finished turn you haven't looked at,
/// then subthreads at work, then idle background work (subagents, then
/// shell/monitor processes).
fn status_of(state: ThreadState) -> Option<t::EntryStatus> {
    let (kind, label) = match state.waiting {
        Waiting::Question => (t::StatusKind::Question, "Waiting for your answer".into()),
        Waiting::Permission => (t::StatusKind::Attention, "Waiting for permission".into()),
        Waiting::Unconfirmed => (t::StatusKind::Decision, "May have been delivered".into()),
        Waiting::None if state.running => (t::StatusKind::Working, "Working".into()),
        Waiting::None if state.asked.is_some() => (t::StatusKind::Done, "Asked you".into()),
        Waiting::None => match state.subthread_waiting {
            Waiting::Question => {
                (t::StatusKind::Question, "Subthread waiting for your answer".into())
            }
            Waiting::Permission => {
                (t::StatusKind::Attention, "Subthread waiting for permission".into())
            }
            Waiting::Unconfirmed => {
                (t::StatusKind::Decision, "Subthread may have been delivered".into())
            }
            Waiting::None => return idle_status(state),
        },
    };
    Some(t::EntryStatus { kind, label })
}

/// [`status_of`] for a thread where nothing waits on the user and no turn runs.
fn idle_status(state: ThreadState) -> Option<t::EntryStatus> {
    let count = |n: u32, one: &str, many: &str| {
        if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
    };
    let (kind, label) = if state.unseen {
        (t::StatusKind::Done, "Finished".into())
    } else if state.subthreads_working > 0 {
        let label = count(state.subthreads_working, "subthread working", "subthreads working");
        (t::StatusKind::SubthreadsWorking, label)
    } else if state.bg_agents > 0 {
        let label = format!("Waiting on {}", count(state.bg_agents, "subagent", "subagents"));
        (t::StatusKind::Waiting, label)
    } else if state.bg_commands > 0 {
        let label = count(state.bg_commands, "background process", "background processes");
        (t::StatusKind::Background, label)
    } else {
        return None;
    };
    Some(t::EntryStatus { kind, label })
}

/// Every project's threads, each with its project, in one list: most
/// recently updated first across projects, not project by project.
fn newest_first<P: Copy, T>(
    projects: impl IntoIterator<Item = (P, impl IntoIterator<Item = T>)>,
    updated_at: impl Fn(&T) -> u64,
) -> Vec<(P, T)> {
    let mut all: Vec<(P, T)> = projects
        .into_iter()
        .flat_map(|(project, threads)| threads.into_iter().map(move |t| (project, t)))
        .collect();
    all.sort_by_key(|(_, t)| std::cmp::Reverse(updated_at(t)));
    all
}

/// Everything a pane can show: the host's threads (most recently updated
/// first) and panels, then what loaded plugins published.
pub fn catalog(cx: &App) -> Vec<t::CatalogItem> {
    let host = |entry| t::CatalogItem { plugin: "hal".into(), entry };
    let forest = Forest::of(cx, false);
    let mut out: Vec<_> = (forest.local.iter().zip(&forest.nodes))
        .map(|((project, thread), node)| {
            host(t::CatalogEntry {
                reference: format!("thread:{}", thread.id),
                title: thread.title.as_ref().map_or_else(|| "New thread".into(), |s| s.to_string()),
                icon: Some("message".into()),
                detail: Some(project.to_string()),
                busy: thread.is_running(),
                status: status_of(node.state),
                keywords: Vec::new(),
                resolves_in_place: false,
            })
        })
        .collect();
    let registry = cx.global::<PluginRegistry>();
    let config = cx.global::<super::config::UiConfig>();
    // Viewers need a reference, Settings sections live in Settings, and
    // embedded panels (a Settings card, a Session summary) are drawn only
    // where another panel mounts them.
    let mut hidden = registry.viewer_panels(config);
    hidden.extend(registry.settings_panels(config));
    hidden.extend(registry.embedded_panels(config));
    // A modifier hint shows itself, while modifiers are held; the toasts
    // show themselves in the corner.
    let hint = cx.try_global::<super::hint::ModifierHint>();
    let toasts = cx.try_global::<super::notifications::Notifications>();
    for surface in registry.surfaces_with(config) {
        // Windows don't go in panes either.
        if !surface.is_layout
            && surface.window.is_none()
            && !hidden.contains(&surface.id)
            && !hint.is_some_and(|h| h.is_hint_panel(&surface.id))
            && !toasts.is_some_and(|n| n.is_toast_panel(&surface.id))
        {
            out.push(host(t::CatalogEntry {
                reference: format!("panel:{}", surface.id),
                title: surface.title,
                icon: Some("layout".into()),
                detail: None,
                busy: false,
                status: None,
                keywords: Vec::new(),
                resolves_in_place: false,
            }));
        }
    }
    out.extend(published(cx).into_iter().map(|(plugin, entry)| t::CatalogItem { plugin, entry }));
    out
}

/// What loaded plugins published for the pane picker (`publish-catalog`),
/// by plugin, in the order [`catalog`] lists them.
pub fn published(cx: &App) -> Vec<(String, t::CatalogEntry)> {
    let Some(screen) = cx.try_global::<Screen>() else { return Vec::new() };
    let loaded = cx.global::<PluginRegistry>().loaded_ids(cx.global::<super::config::UiConfig>());
    (screen.catalogs.iter())
        .filter(|(plugin, _)| loaded.contains(plugin))
        .flat_map(|(plugin, entries)| entries.iter().map(|e| (plugin.clone(), e.clone())))
        .collect()
}

/// Forget what a plugin published (it was disabled or removed).
pub fn forget_plugin(plugin: &str, cx: &mut App) {
    cx.default_global::<Screen>().catalogs.remove(plugin);
}

// ---- Across a restart in place --------------------------------------------------------

/// Where focus was when the app restarted in place. View ids don't survive a
/// restart, so the view is named by what it and the views around it are.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FocusHandoff {
    /// The focused view and its ancestors, outermost first.
    path: Vec<ViewKey>,
    /// What had the keyboard in it; `None` when nothing in it did.
    widget: Option<Widget>,
}

/// What a view is, as far as a restart can tell: its plugin view, the slot
/// it's in and what it shows (props are left out: they change as it updates).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ViewKey {
    plugin: String,
    surface: String,
    slot: String,
    reference: String,
}

impl ViewKey {
    fn of(view: &ViewRecord) -> Self {
        Self {
            plugin: view.plugin.to_string(),
            surface: view.surface.to_string(),
            slot: view.slot.to_string(),
            reference: view.reference.to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Widget {
    /// The nth focusable widget the view at `by` draws: the focused view or
    /// one inside it. Counted in the view that drew it, so views inside it
    /// drawing a frame later don't shift it.
    Drawn { by: Vec<ViewKey>, nth: usize },
    /// The view's own focus handle (`focus-view-itself`).
    Itself,
}

/// How long after the first frame with views in it the new build keeps
/// looking for the view and widget that had focus (a pane can take a few
/// frames to draw what's in it).
const RESTORE_WINDOW: Duration = Duration::from_secs(3);

struct Restoring {
    focus: FocusHandoff,
    /// Set at the first frame with views in it.
    deadline: Option<Instant>,
}

/// Focus handed over by the previous build, until it's put back (or the
/// user presses somewhere first).
static RESTORING: Mutex<Option<Restoring>> = Mutex::new(None);

fn restoring() -> std::sync::MutexGuard<'static, Option<Restoring>> {
    RESTORING.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Where focus is now, for the restart handoff.
pub fn export_focus(window: &Window, cx: &App) -> Option<FocusHandoff> {
    let screen = cx.try_global::<Screen>()?;
    let view = screen.focused?;
    let path = path_of(&screen.views, view)?;
    let widget = window.focused(cx).and_then(|handle| {
        if screen.own.get(&view).is_some_and(|(own, _)| *own == handle) {
            return Some(Widget::Itself);
        }
        let (drew, _) = subtree_focusables(&screen.views, &screen.focusables, view)
            .into_iter()
            .find(|(_, h)| **h == handle)?;
        let nth = screen.focusables.get(&drew)?.iter().position(|h| *h == handle)?;
        Some(Widget::Drawn { by: path_of(&screen.views, drew)?, nth })
    });
    Some(FocusHandoff { path, widget })
}

/// Focus from the previous build: put back once its view is drawn.
pub fn import_focus(focus: FocusHandoff) {
    *restoring() = Some(Restoring { focus, deadline: None });
}

/// `view` and its ancestors as keys, outermost first.
fn path_of(views: &[ViewRecord], view: u64) -> Option<Vec<ViewKey>> {
    lineage(views, view)
        .iter()
        .rev()
        .map(|id| views.iter().find(|v| v.id == *id).map(ViewKey::of))
        .collect()
}

/// The view at `path`, if it's on screen.
fn find_path(views: &[ViewRecord], path: &[ViewKey]) -> Option<u64> {
    let last = path.last()?;
    views
        .iter()
        .filter(|v| ViewKey::of(v) == *last)
        .find(|v| path_of(views, v.id).as_deref() == Some(path))
        .map(|v| v.id)
}

/// After a frame: put back the focus the previous build handed over, once
/// its view (and widget) is drawn. Gives up after [`RESTORE_WINDOW`], then
/// focusing the view if it found that much.
fn restore_focus(window: &mut Window, cx: &mut App) {
    let Some(mut pending) = restoring().take() else { return };
    let screen = cx.default_global::<Screen>();
    if screen.views.is_empty() {
        // Still on the restart screen or the splash.
        *restoring() = Some(pending);
        return;
    }
    let late =
        Instant::now() > *pending.deadline.get_or_insert_with(|| Instant::now() + RESTORE_WINDOW);
    let Some(view) = find_path(&screen.views, &pending.focus.path) else {
        if !late {
            *restoring() = Some(pending);
        }
        return;
    };
    let handle = match &pending.focus.widget {
        None => None,
        Some(Widget::Itself) => screen.own.get(&view).map(|(h, _)| h.clone()),
        Some(Widget::Drawn { by, nth }) => find_path(&screen.views, by)
            .and_then(|drew| screen.focusables.get(&drew))
            .and_then(|hs| hs.get(*nth))
            .cloned(),
    };
    match handle {
        Some(handle) => {
            window.focus(&handle, cx);
            focus(Some(view), cx);
        }
        // Nothing had the keyboard.
        None if pending.focus.widget.is_none() => focus(Some(view), cx),
        // Not drawn yet: wait for it.
        None if !late => *restoring() = Some(pending),
        // The widget is gone: the view's first one gets it.
        None => focus_view(view, window, cx),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn commit_frame_skips_collect_on_clean_frames(cx: &mut gpui::TestAppContext) {
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            COLLECT_FRAME_COUNT.with(|c| c.set(0));
            // First clean commit with empty drawing_top == last_top skips collect_frame.
            for _ in 0..1_000 {
                commit_frame(window, cx);
            }
            assert_eq!(
                COLLECT_FRAME_COUNT.with(|c| c.get()),
                0,
                "1,000 clean frames must trigger 0 collect_frame rebuilds"
            );

            // Marking dirty (as PluginView::render does) triggers exactly one rebuild.
            mark_dirty(cx);
            commit_frame(window, cx);
            assert_eq!(COLLECT_FRAME_COUNT.with(|c| c.get()), 1);

            // Subsequent clean frames skip again.
            for _ in 0..10 {
                commit_frame(window, cx);
            }
            assert_eq!(COLLECT_FRAME_COUNT.with(|c| c.get()), 1);
        });
    }

    #[test]
    fn thread_status_separates_turn_state_from_background_work() {
        let kind = |state| status_of(state).map(|s| (s.kind, s.label));
        assert_eq!(kind(ThreadState::default()), None);

        // Background commands alone get StatusKind::Background (not Working).
        let bg_cmd = ThreadState { bg_commands: 1, ..Default::default() };
        assert_eq!(kind(bg_cmd), Some((t::StatusKind::Background, "1 background process".into())));
        assert_eq!(
            kind(ThreadState { bg_commands: 2, ..Default::default() }),
            Some((t::StatusKind::Background, "2 background processes".into()))
        );

        // Background subagents outrank plain background commands.
        let bg_agent = ThreadState { bg_agents: 1, ..bg_cmd };
        assert_eq!(kind(bg_agent), Some((t::StatusKind::Waiting, "Waiting on 1 subagent".into())));

        // A finished unseen turn beats background work (server still up doesn't hide Done).
        let unseen = ThreadState { unseen: true, ..bg_agent };
        assert_eq!(kind(unseen), Some((t::StatusKind::Done, "Finished".into())));

        // A question survives reading. A prompt or a running turn wins.
        let asked = ThreadState { asked: Some(0), ..unseen };
        assert_eq!(kind(asked), Some((t::StatusKind::Done, "Asked you".into())));
        assert_eq!(kind(ThreadState { unseen: false, ..asked }), kind(asked));
        assert_eq!(
            kind(ThreadState { waiting: Waiting::Question, ..asked }).unwrap().0,
            t::StatusKind::Question
        );

        let running = ThreadState { running: true, ..asked };
        assert_eq!(kind(running), Some((t::StatusKind::Working, "Working".into())));

        // Permission and question prompts beat everything; question has its own kind.
        assert_eq!(
            kind(ThreadState { waiting: Waiting::Permission, ..running }),
            Some((t::StatusKind::Attention, "Waiting for permission".into()))
        );
        assert_eq!(
            kind(ThreadState { waiting: Waiting::Question, ..running }),
            Some((t::StatusKind::Question, "Waiting for your answer".into()))
        );
        // So does a message that may have been delivered (not "Finished").
        assert_eq!(
            kind(ThreadState { waiting: Waiting::Unconfirmed, ..unseen }),
            Some((t::StatusKind::Decision, "May have been delivered".into()))
        );
    }

    #[test]
    fn subthread_activity_ranks_between_own_turn_and_background_work() {
        let kind = |state| status_of(state).map(|s| (s.kind, s.label));
        let working = |n| ThreadState { subthreads_working: n, ..Default::default() };
        assert_eq!(
            kind(working(1)),
            Some((t::StatusKind::SubthreadsWorking, "1 subthread working".into()))
        );
        assert_eq!(
            kind(working(3)),
            Some((t::StatusKind::SubthreadsWorking, "3 subthreads working".into()))
        );

        // Working subthreads beat background subagents and commands.
        let busy = ThreadState { bg_agents: 1, bg_commands: 1, ..working(2) };
        assert_eq!(kind(busy).map(|s| s.0), Some(t::StatusKind::SubthreadsWorking));
        // A finished turn the user hasn't seen beats them.
        let unseen = ThreadState { unseen: true, ..busy };
        assert_eq!(kind(unseen).map(|s| s.0), Some(t::StatusKind::Done));

        // A waiting subthread beats the unseen turn, the most pressing one shown.
        for (waiting, expected) in [
            (Waiting::Unconfirmed, (t::StatusKind::Decision, "Subthread may have been delivered")),
            (Waiting::Permission, (t::StatusKind::Attention, "Subthread waiting for permission")),
            (Waiting::Question, (t::StatusKind::Question, "Subthread waiting for your answer")),
        ] {
            let state = ThreadState { subthread_waiting: waiting, ..unseen };
            assert_eq!(kind(state), Some((expected.0, expected.1.into())));
            // The thread's own turn and its own prompts beat any subthread.
            let running = ThreadState { running: true, ..state };
            assert_eq!(kind(running).map(|s| s.0), Some(t::StatusKind::Working));
            let own = ThreadState { waiting: Waiting::Permission, ..running };
            assert_eq!(
                kind(own),
                Some((t::StatusKind::Attention, "Waiting for permission".into()))
            );
        }
    }

    #[test]
    fn subthreads_roll_up_to_every_ancestor_and_survive_cycles() {
        let idle = |parent| (parent, Waiting::None, false);
        let up = |w: Waiting, n| Subthreads { waiting: w, working: n };

        // 0 <- 1 <- 2 (running) and 0 <- 3 (asks a question); 4 stands alone.
        let tree = [
            idle(None),
            (Some(0), Waiting::Permission, false),
            (Some(1), Waiting::None, true),
            (Some(0), Waiting::Question, true),
            idle(None),
        ];
        assert_eq!(
            roll_up_subthreads(&tree),
            [
                up(Waiting::Question, 2),
                up(Waiting::None, 1),
                up(Waiting::None, 0),
                up(Waiting::None, 0),
                up(Waiting::None, 0),
            ]
        );

        // 0 <-> 1 point at each other, 2 hangs off 1, and 3 is its own parent.
        let cycle = [
            (Some(1), Waiting::None, true),
            idle(Some(0)),
            (Some(1), Waiting::Unconfirmed, true),
            idle(Some(3)),
        ];
        let out = roll_up_subthreads(&cycle);
        assert_eq!(out[0], up(Waiting::Unconfirmed, 1));
        assert_eq!(out[1], up(Waiting::Unconfirmed, 2));
        assert_eq!(out[2], up(Waiting::None, 0));
        assert_eq!(out[3], up(Waiting::None, 0));

        assert!(roll_up_subthreads(&[]).is_empty());
    }

    use crate::computers::mirror::{
        ServerInfo,
        tests::{A, B, info, project, summary, synced},
    };

    /// A node with no subthreads yet: `waiting` and `running` its own.
    fn node(id: &str, parent: Option<&str>, waiting: Waiting, running: bool) -> Node<'static> {
        Node {
            id: Cow::Owned(id.to_owned()),
            parent: parent.map(|p| Cow::Owned(p.to_owned())),
            state: ThreadState { waiting, running, ..ThreadState::default() },
        }
    }

    fn kind(state: ThreadState) -> Option<t::StatusKind> {
        status_of(state).map(|s| s.kind)
    }

    #[test]
    fn one_forest_rolls_up_across_computers() {
        let remote = |id: &str| ids::qualify(A, id);
        let (w1, w2, kid, grandkid) = (remote("w1"), remote("w2"), remote("kid"), remote("gk"));
        let (rp, c1, c2) = (remote("rp"), remote("c1"), remote("c2"));
        let mut nodes = vec![
            // This Mac's coordinator, its workers on the paired computer.
            node("coord", None, Waiting::None, false),
            node(&w1, Some("coord"), Waiting::None, true),
            node(&w2, Some("coord"), Waiting::Question, false),
            // A worker's own subthread there, and its subthread.
            node(&kid, Some(&w1), Waiting::None, true),
            node(&grandkid, Some(&kid), Waiting::Permission, false),
            // A remote parent with remote children only.
            node(&rp, None, Waiting::None, false),
            node(&c1, Some(&rp), Waiting::None, true),
            node(&c2, Some(&rp), Waiting::Unconfirmed, false),
            // A cycle: neither hangs the walk.
            node("x", Some("y"), Waiting::None, true),
            node("y", Some("x"), Waiting::None, false),
            // A parent the forest doesn't have.
            node("orphan", Some("gone"), Waiting::None, true),
        ];
        roll_up(&mut nodes);
        let at = |id: &str| nodes.iter().find(|n| n.id == id).unwrap().state;
        let coord = at("coord");
        assert_eq!((coord.subthreads_working, coord.subthread_waiting), (2, Waiting::Question));
        assert_eq!(kind(coord), Some(t::StatusKind::Question));
        let w1 = at(&w1);
        assert_eq!((w1.subthreads_working, w1.subthread_waiting), (1, Waiting::Permission));
        let rp = at(&rp);
        assert_eq!((rp.subthreads_working, rp.subthread_waiting), (1, Waiting::Unconfirmed));
        assert_eq!(kind(rp), Some(t::StatusKind::Decision));
        assert_eq!(at("y").subthreads_working, 1);
        assert_eq!(at("x").subthreads_working, 0);
        assert_eq!(at("orphan").subthreads_working, 0);
        // Only working: subthreads working, and a Done turn beats it while
        // the count stays for the tab's pair of marks.
        let mut only_working = vec![
            node("p", None, Waiting::None, false),
            node(&remote("w"), Some("p"), Waiting::None, true),
        ];
        roll_up(&mut only_working);
        let mut p = only_working[0].state;
        assert_eq!(kind(p), Some(t::StatusKind::SubthreadsWorking));
        p.unseen = true;
        let shown = activity(p);
        assert_eq!(shown.status.map(|s| s.kind), Some(t::StatusKind::Done));
        assert_eq!(shown.subthreads_working, 1);
        assert!(shown.idle_unseen);
    }

    #[test]
    fn a_remote_summary_feeds_the_same_status() {
        let ours = Some("dev-1");
        let base = summary("t", "/p");
        let state = |s: &proto::ThreadSummary| Node::remote(A, ours, s).state;
        let with = |f: &dyn Fn(&mut proto::ThreadSummary)| {
            let mut s = base.clone();
            f(&mut s);
            state(&s)
        };
        // Quiet.
        let quiet = state(&base);
        assert_eq!((quiet.waiting, quiet.running, quiet.unseen), (Waiting::None, false, false));
        assert_eq!(kind(quiet), None);
        // Waits: a question, a permission (or secret), a message that may
        // have been delivered.
        let question = with(&|s| (s.needs_input, s.pending_question) = (true, true));
        assert_eq!(question.waiting, Waiting::Question);
        let permission = with(&|s| s.needs_input = true);
        assert_eq!(kind(permission), Some(t::StatusKind::Attention));
        let unconfirmed = with(&|s| {
            s.needs_input = true;
            s.outbox.push(proto::Outgoing {
                id: 1,
                text: "hi".into(),
                state: proto::OutgoingState::Queued,
                attachments: 0,
                sender: None,
                unconfirmed: true,
            });
        });
        assert_eq!(kind(unconfirmed), Some(t::StatusKind::Decision));
        // Running, and its own wait beats it.
        let running = with(&|s| s.status = proto::ThreadStatus::Running);
        assert_eq!(kind(running), Some(t::StatusKind::Working));
        let both = with(&|s| (s.status, s.needs_input) = (proto::ThreadStatus::Running, true));
        assert_eq!(kind(both), Some(t::StatusKind::Attention));
        // Unseen, but never for a background thread.
        let unseen = with(&|s| s.unseen = true);
        assert_eq!(kind(unseen), Some(t::StatusKind::Done));
        assert!(activity(unseen).idle_unseen);
        let muted = with(&|s| (s.unseen, s.background) = (true, true));
        assert_eq!(kind(muted), None);
        // Unseen under a wait: the wait shows, and it isn't "idle unseen".
        let waits = with(&|s| (s.unseen, s.needs_input) = (true, true));
        assert!(!activity(waits).idle_unseen);
        // Background work.
        let agents = with(&|s| (s.bg_agents, s.bg_commands) = (1, 2));
        assert_eq!(kind(agents), Some(t::StatusKind::Waiting));
        let commands = with(&|s| s.bg_commands = 1);
        assert_eq!(kind(commands), Some(t::StatusKind::Background));

        // Parents: its own there, qualified; else this Mac's thread it
        // reports to; another device's reply address hangs nowhere.
        let parent = |f: &dyn Fn(&mut proto::ThreadSummary)| {
            let mut s = base.clone();
            f(&mut s);
            Node::remote(A, ours, &s).parent.map(Cow::into_owned)
        };
        assert_eq!(parent(&|s| s.parent = Some("up".into())), Some(ids::qualify(A, "up")));
        let reply = format!("{}dev-1:local-id", crate::plugins::cli_thread::REPLY_PREFIX);
        assert_eq!(parent(&|s| s.reports_to = Some(reply.clone())), Some("local-id".into()));
        let theirs = format!("{}dev-2:local-id", crate::plugins::cli_thread::REPLY_PREFIX);
        assert_eq!(parent(&|s| s.reports_to = Some(theirs.clone())), None);
        assert_eq!(Node::remote(A, ours, &base).id, ids::qualify(A, "t"));
    }

    #[test]
    fn a_computer_adds_nothing_until_its_data_is_fresh() {
        let ids_of = |mirror: &Mirror| -> Vec<String> {
            let mut ids: Vec<_> = remote_nodes(mirror).map(|n| n.id.into_owned()).collect();
            ids.sort();
            ids
        };
        let mut running = summary("t1", "/p");
        running.status = proto::ThreadStatus::Running;
        let mut mirror = Mirror::default();
        mirror.set_servers(vec![info(A, ServerState::Connected), info(B, ServerState::Connected)]);
        // Fresh sync: its threads count.
        mirror.apply(A, synced(vec![project("/p", &["t1"])], vec![running]));
        mirror.apply(B, synced(vec![project("/p", &["t2"])], vec![summary("t2", "/p")]));
        assert_eq!(ids_of(&mirror), [ids::qualify(A, "t1"), ids::qualify(B, "t2")]);
        // Nothing there reports to this Mac: the catalog leaves them out.
        assert!(!mirror.servers().iter().any(reports_here));
        // Disconnect: its last list stays (titles), its statuses don't count.
        mirror.set_servers(vec![info(A, ServerState::Offline), info(B, ServerState::Connected)]);
        assert!(mirror.summary(crate::computers::ids::Remote { server: A, id: "t1" }).is_some());
        assert_eq!(ids_of(&mirror), [ids::qualify(B, "t2")]);
        // Reconnected, but its list hasn't come on this connection yet.
        mirror.set_servers(vec![info(A, ServerState::Connected), info(B, ServerState::Connected)]);
        let connected = hal_remote_client::Changes {
            connection: Some(hal_remote_client::Connection::Connected {
                host_name: "h".into(),
                host_version: "1".into(),
            }),
            ..hal_remote_client::Changes::default()
        };
        mirror.apply(A, connected);
        assert_eq!(ids_of(&mirror), [ids::qualify(B, "t2")]);
        // Its list came: it counts again.
        mirror.apply(A, synced(vec![project("/p", &["t1"])], Vec::new()));
        assert_eq!(ids_of(&mirror), [ids::qualify(A, "t1"), ids::qualify(B, "t2")]);
        // Forgotten: nothing of it is left.
        mirror.set_servers(vec![info(B, ServerState::Connected)]);
        assert_eq!(ids_of(&mirror), [ids::qualify(B, "t2")]);
    }

    #[test]
    fn a_worker_on_a_stale_computer_adds_nothing_to_its_coordinator_here() {
        let ours =
            ServerInfo { device_id: Some("dev-1".into()), ..info(A, ServerState::Connected) };
        let mut worker = summary("w", "/p");
        worker.status = proto::ThreadStatus::Running;
        worker.reports_to =
            Some(format!("{}dev-1:coord", crate::plugins::cli_thread::REPLY_PREFIX));
        let mut mirror = Mirror::default();
        mirror.set_servers(vec![ours]);
        mirror.apply(A, synced(vec![project("/p", &["w"])], vec![worker]));
        let coordinator = |mirror: &Mirror| {
            let mut forest = vec![node("coord", None, Waiting::None, false)];
            forest.extend(remote_nodes(mirror));
            roll_up(&mut forest);
            kind(forest[0].state)
        };
        assert_eq!(coordinator(&mirror), Some(t::StatusKind::SubthreadsWorking));
        // The catalog takes that computer's threads: one reports here.
        assert!(reports_here(&mirror.servers()[0]));
        // A new link: until its list comes again, the worker counts for nothing.
        mirror.relinked(A);
        assert_eq!(coordinator(&mirror), None);
    }

    #[test]
    fn a_coordinator_here_clears_once_its_remote_worker_is_removed() {
        let ours =
            ServerInfo { device_id: Some("dev-1".into()), ..info(A, ServerState::Connected) };
        let mut worker = summary("w", "/p");
        worker.status = proto::ThreadStatus::Running;
        worker.reports_to =
            Some(format!("{}dev-1:coord", crate::plugins::cli_thread::REPLY_PREFIX));
        let mut mirror = Mirror::default();
        mirror.set_servers(vec![ours]);
        mirror.apply(A, synced(vec![project("/p", &["w"])], vec![worker]));
        let coordinator = |mirror: &Mirror| {
            let mut forest = vec![node("coord", None, Waiting::None, false)];
            forest.extend(remote_nodes(mirror));
            roll_up(&mut forest);
            kind(forest[0].state)
        };
        assert_eq!(coordinator(&mirror), Some(t::StatusKind::SubthreadsWorking));
        let gone = hal_remote_client::Changes {
            removed_threads: vec!["w".into()],
            ..hal_remote_client::Changes::default()
        };
        mirror.apply(A, gone);
        assert_eq!(coordinator(&mirror), None);
    }

    #[test]
    fn threads_are_newest_first_across_projects() {
        // (id, updated_at); two projects whose threads interleave in time.
        let projects = [("a", vec![("a1", 10), ("a2", 30)]), ("b", vec![("b1", 40), ("b2", 20)])];
        let order: Vec<_> =
            newest_first(projects, |&(_, at)| at).into_iter().map(|(p, (id, _))| (p, id)).collect();
        assert_eq!(order, [("b", "b1"), ("a", "a2"), ("b", "b2"), ("a", "a1")]);
    }

    fn view(id: u64, parent: Option<u64>, reference: &str) -> ViewRecord {
        ViewRecord {
            id,
            plugin: "p".into(),
            surface: "s".into(),
            reference: reference.into(),
            props: "{}".into(),
            parent,
            slot: SharedString::default(),
        }
    }

    #[test]
    fn only_a_view_drawn_straight_in_a_layout_pane_is_in_one() {
        let shown = "remote:mac-b:hal.usage:overview#ctx={\"project\":\"/p\"}";
        let views = vec![
            ViewRecord { slot: "layout".into(), ..view(1, None, "") },
            ViewRecord { slot: "pane-3".into(), ..view(2, Some(1), shown) },
            // In a panel's slot named like a pane.
            ViewRecord { slot: "pane-3".into(), ..view(3, Some(2), "remote:mac-b:panel:p/x") },
            // A window's view, and a view in its slot.
            ViewRecord { slot: "modal".into(), ..view(4, None, "remote:mac-b:panel:p/s") },
            ViewRecord { slot: "pane-1".into(), ..view(5, Some(4), "remote:mac-b:panel:p/y") },
        ];
        assert_eq!(layout_pane_shows(&views, 2).as_deref(), Some(shown));
        for id in [1, 3, 4, 5] {
            assert_eq!(layout_pane_shows(&views, id), None, "{id}");
        }
        // Not drawn in the last frame (off screen, or gone).
        assert_eq!(layout_pane_shows(&views, 9), None);
    }

    #[test]
    fn thread_comes_from_the_view_or_an_ancestor() {
        let views = vec![
            view(1, None, ""),
            view(2, Some(1), "thread:abc"),
            view(3, Some(2), "panel:hal.composer/composer"),
            view(4, Some(1), "panel:hal.sidebar/threads"),
            view(5, Some(1), "thread:"),
        ];
        assert_eq!(thread_at(&views, 3).as_deref(), Some("abc"));
        assert_eq!(thread_at(&views, 2).as_deref(), Some("abc"));
        assert_eq!(thread_at(&views, 4), None);
        assert_eq!(thread_at(&views, 5), None);
        assert_eq!(thread_at(&views, 99), None);
    }

    /// A pane the host draws in the layout's slot (a paired computer's
    /// terminal create) is a view there: the layout's request to focus that
    /// pane finds it by its slot, and gives the keyboard to its own handle.
    #[gpui::test]
    fn a_host_drawn_pane_is_found_and_focused_like_a_view(cx: &mut gpui::TestAppContext) {
        let (layout, other, pane) =
            cx.update(|cx| (cx.focus_handle(), cx.focus_handle(), cx.focus_handle()));
        let mut frame = Frame::default();
        frame.views.push(ViewRecord { slot: "layout".into(), ..view(1, None, "") });
        frame.focusables.insert(1, vec![layout.clone(), other]);
        let record = ViewRecord { slot: "pane-3".into(), ..view(7, Some(1), "") };
        frame.add_host_pane(&record, &pane);
        // As the layout's `pane_view` looks for it.
        let found = frame.views.iter().find(|v| v.parent == Some(1) && v.slot == "pane-3");
        assert_eq!(found.map(|v| v.id), Some(7));
        assert_eq!(pick_focus(&frame.views, &frame.focusables, None, 7), Some(Some((7, pane))));
        // The layout's own widgets aren't the pane's.
        assert_eq!(pick_focus(&frame.views, &frame.focusables, None, 1), Some(Some((1, layout))));
        // Focusing it is no place to go back to: nothing for Recent.
        assert_eq!(place_at(&frame.views, 7), None);
    }

    #[test]
    fn a_focused_widget_moves_focus_to_the_view_that_drew_it() {
        // View 3 draws input "a"; views 4 and 5 both draw the shared input "b".
        let focusables = HashMap::from([(3, vec!["a"]), (4, vec!["b"]), (5, vec!["b"])]);
        // From elsewhere: the view that drew it last.
        assert_eq!(widget_owner(&focusables, Some(1), &"a", Some(3)), Some(3));
        assert_eq!(widget_owner(&focusables, None, &"a", Some(3)), Some(3));
        // Already there: stays.
        assert_eq!(widget_owner(&focusables, Some(3), &"a", Some(3)), Some(3));
        // A shared input keeps the focused view when that one drew it too.
        assert_eq!(widget_owner(&focusables, Some(4), &"b", Some(5)), Some(4));
        assert_eq!(widget_owner(&focusables, Some(3), &"b", Some(5)), Some(5));
        // Not drawn in the last frame yet (just created): the view that drew it.
        assert_eq!(widget_owner(&focusables, Some(1), &"c", Some(6)), Some(6));
        assert_eq!(widget_owner(&focusables, Some(1), &"c", None), None);
    }

    #[test]
    fn a_handed_over_view_is_found_by_its_path_not_its_id() {
        let with_slot = |mut v: ViewRecord, slot: &str| {
            v.slot = slot.into();
            v
        };
        // Before: two panes with a composer each; the second one's had focus.
        let before = vec![
            view(1, None, ""),
            with_slot(view(2, Some(1), "thread:a"), "pane-1"),
            with_slot(view(3, Some(2), "panel:c"), "composer"),
            with_slot(view(4, Some(1), "thread:b"), "pane-2"),
            with_slot(view(5, Some(4), "panel:c"), "composer"),
        ];
        let path = path_of(&before, 5).unwrap();
        // After: the same views under new ids, in another order.
        let after = vec![
            view(10, None, ""),
            with_slot(view(11, Some(10), "thread:b"), "pane-2"),
            with_slot(view(12, Some(11), "panel:c"), "composer"),
            with_slot(view(13, Some(10), "thread:a"), "pane-1"),
            with_slot(view(14, Some(13), "panel:c"), "composer"),
        ];
        assert_eq!(find_path(&after, &path), Some(12));
        // Its pane is gone: not found.
        assert_eq!(find_path(&after[..1], &path), None);
    }

    #[test]
    fn place_is_what_the_view_or_one_around_it_shows() {
        let with_props = |mut v: ViewRecord, props: &str| {
            v.props = props.into();
            v
        };
        let views = vec![
            view(1, None, "panel:hal.layouts/tiling"),
            view(2, Some(1), "thread:abc"),
            with_props(view(3, Some(2), "panel:hal.composer/composer"), r#"{"thread":"abc"}"#),
            view(4, Some(1), "panel:hal.sidebar/threads"),
            with_props(view(5, Some(1), "panel:hal.conversation/header"), r#"{"thread":"xyz"}"#),
            view(6, Some(1), "file:/a.rs"),
            // A panel inside a file view, naming nothing: part of the file.
            view(7, Some(6), "panel:me.preview/outline"),
            view(8, None, "panel:hal.palette/palette"),
            view(9, Some(1), "thread:"),
        ];
        assert_eq!(place_at(&views, 2).as_deref(), Some("thread:abc"));
        assert_eq!(place_at(&views, 3).as_deref(), Some("thread:abc"));
        assert_eq!(place_at(&views, 5).as_deref(), Some("thread:xyz"));
        assert_eq!(place_at(&views, 6).as_deref(), Some("file:/a.rs"));
        assert_eq!(place_at(&views, 7).as_deref(), Some("file:/a.rs"));
        // The sidebar, the modal, an empty thread pane, the layout: nowhere.
        assert_eq!(place_at(&views, 4), None);
        assert_eq!(place_at(&views, 8), None);
        assert_eq!(place_at(&views, 9), None);
        assert_eq!(place_at(&views, 1), None);
        assert_eq!(place_at(&views, 99), None);
    }
}
