//! The window's root: the active layout plugin, a modal layer, and native
//! fallbacks (a build splash, and a rescue screen when no layout runs) so
//! the window is never blank, whatever state the plugins are in. Also the
//! capability approval card (see src/processes/grants.rs).

use std::{
    collections::HashSet,
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
};

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, AppContext as _, Context, Entity, FontWeight,
    Global, IntoElement, ParentElement, Render, Styled, Subscription, Window, deferred, div,
    prelude::*, px,
};

use super::{
    hint,
    keys::MAC,
    manager,
    notifications::Notifications,
    quit,
    registry::{self, PluginRegistry, RenderEpoch},
    runtime::t,
    view::{Mount, PluginView},
    window_sizes::{Kind, WindowSizes},
};
use hal_remote_proto as proto;

use crate::{
    processes::grants::{PendingApprovals, Question},
    ui::{fonts, motion, scrollbar, spinner, theme},
};

/// A panel shown over everything (`open-modal`, `open-fullscreen`).
#[derive(Default)]
struct Modal(Option<Opened>);

impl Global for Modal {}

/// Give the keyboard back to what had it when a modal opened (see
/// `screen::return_keyboard`; `going`: the modal's view, fading out). Not
/// mid-draw: plugins hear about the focus change.
fn give_back(
    back: ReturnFocus,
    going: Option<(u64, gpui::FocusHandle)>,
    window: &Window,
    cx: &mut App,
) {
    let handle = window.window_handle();
    cx.defer(move |cx| {
        handle
            .update(cx, |_, window, cx| {
                super::screen::return_keyboard(
                    back.handle.as_ref(),
                    back.view,
                    going.as_ref().map(|(id, h)| (*id, h)),
                    window,
                    cx,
                );
            })
            .ok();
    });
}

/// What the modal layer shows.
#[derive(Clone, PartialEq)]
struct Opened {
    /// "<plugin-id>/<panel>".
    panel: String,
    props: String,
    /// The whole window, with no frame (`open-fullscreen`).
    fullscreen: bool,
    /// Only its own plugin closes it (`open-blocking`): not Esc, a click or
    /// another modal.
    blocking: bool,
}

pub fn open_modal(panel: String, props: String, cx: &mut App) {
    open(Opened { panel, props, fullscreen: false, blocking: false }, cx);
}

/// `open_modal`, filling the window with no frame: the panel draws it all.
pub fn open_fullscreen(panel: String, props: String, cx: &mut App) {
    open(Opened { panel, props, fullscreen: true, blocking: false }, cx);
}

/// `open_fullscreen` for something the user must finish (onboarding): only
/// `close_modal_from` its own plugin closes it.
pub fn open_blocking(panel: String, props: String, cx: &mut App) {
    open(Opened { panel, props, fullscreen: true, blocking: true }, cx);
}

/// Show `opened`, unless a blocking modal of another panel is up.
fn open(opened: Opened, cx: &mut App) {
    if registry::phone_only(&opened.panel, cx) {
        let plugin = registry::split_qualified(&opened.panel).map_or("", |(plugin, _)| plugin);
        plugin_log!(plugin, "[modal] not opening {}: it's for the phone only", opened.panel);
        return;
    }
    if let Some(panel) = blocking_panel(cx)
        && panel != opened.panel
    {
        log!("[modal] {} waits: {panel} is open and must be finished first", opened.panel);
        return;
    }
    cx.set_global(Modal(Some(opened)));
}

/// The blocking modal's panel, while one is up and its plugin can still
/// close it (loaded and not crashed: a broken one mustn't trap the window).
fn blocking_panel(cx: &App) -> Option<String> {
    let opened = cx.try_global::<Modal>()?.0.as_ref().filter(|o| o.blocking)?;
    let (plugin, _) = registry::split_qualified(&opened.panel)?;
    let working = registry::has_surface(&opened.panel, cx)
        && registry::instance(plugin, cx)
            .is_some_and(|i| i.try_borrow().map_or(true, |i| i.poisoned().is_none()));
    working.then(|| opened.panel.clone())
}

/// Close the modal, as Esc or a click outside it does: not a blocking one.
pub fn close_modal(cx: &mut App) {
    if blocking_panel(cx).is_none() {
        force_close(cx);
    }
}

/// `close-modal` from `plugin`: a blocking modal only if it's that plugin's.
pub fn close_modal_from(plugin: &str, cx: &mut App) {
    let theirs = blocking_panel(cx).is_none_or(|panel| {
        registry::split_qualified(&panel).is_some_and(|(owner, _)| owner == plugin)
    });
    if theirs {
        force_close(cx);
    }
}

fn force_close(cx: &mut App) {
    // A shortcut being recorded in it is abandoned.
    super::keys::end_capture(cx);
    cx.set_global(Modal(None));
}

/// The panel of the blocking modal (`open-blocking`), while one is up: what
/// the user must finish before anything else.
pub fn blocking_modal(cx: &App) -> Option<String> {
    blocking_panel(cx)
}

/// The panel open in the modal layer, if any.
pub fn modal_panel(cx: &App) -> Option<String> {
    cx.try_global::<Modal>()?.0.as_ref().map(|opened| opened.panel.clone())
}

/// Whether an approval card is up: this app's own, or a paired computer's.
pub fn approval_up(cx: &App) -> bool {
    cx.try_global::<PendingApprovals>().is_some_and(|p| !p.0.is_empty())
        || crate::computers::approvals::first(cx).is_some()
}

/// Whether the modal layer can show `panel`: a plugin's panel here, or a
/// paired computer's Settings (`registry::computer_settings`), which that
/// computer draws, or says why it can't.
fn can_show(panel: &str, cx: &App) -> bool {
    registry::has_surface(panel, cx) || registry::computer_settings(panel).is_some()
}

/// Which window `panel` is, for telling one window from another: a paired
/// computer's Settings at another section is the same window.
fn window_key(panel: &str) -> String {
    registry::computer_settings(panel)
        .map_or_else(|| panel.to_owned(), |r| format!("{}:{}", r.server, r.reference))
}

pub fn modal_open(cx: &App) -> bool {
    cx.try_global::<Modal>().is_some_and(|m| m.0.is_some())
}

/// Mouse 4 (Back) and Mouse 5 (Forward): run the focused view's scoped
/// `back`/`forward` command when it has one (e.g. a browser pane), else the
/// active layout's pane history command.
pub fn navigate_history(forward: bool, cx: &mut App) {
    if modal_open(cx) || approval_up(cx) {
        return;
    }
    let cmd = if forward { "forward" } else { "back" };
    let focused_plugin = cx.try_global::<super::screen::Screen>().and_then(|s| {
        let id = s.focused?;
        s.views.iter().find(|v| v.id == id).map(|v| v.plugin.to_string())
    });
    if let Some(plugin) = focused_plugin {
        let scoped_id = format!("{plugin}/{cmd}");
        if cx.global::<PluginRegistry>().scoped_commands().contains(&scoped_id) {
            registry::run_command(&scoped_id, cx);
            return;
        }
    }
    let layout_plugin = registry::current_layout(cx)
        .and_then(|l| registry::split_qualified(&l).map(|(p, _)| p.to_owned()))
        .unwrap_or_else(|| "hal.layouts".into());
    registry::run_command(&format!("{layout_plugin}/{cmd}"), cx);
}

pub struct Root {
    layout: Option<(String, Entity<PluginView>)>,
    modal: Option<(Opened, Entity<PluginView>)>,
    /// Counts windows opened and closed, so each one's motion starts over
    /// (see [`Motion`]).
    shown: u64,
    /// How the open window came in: decided as it opened, so turning
    /// motion on in Settings (a window) doesn't bring Settings in again.
    modal_motion: Motion,
    /// The window just closed, fading out (`motion::windows`): drawn as it
    /// last was, taking no clicks, until [`motion::WINDOW_CLOSE`] is up.
    closing: Option<(Opened, Entity<PluginView>, u64)>,
    /// The modifier hint showing (`set-modifier-hint`): panel, props, view.
    hint: Option<(String, String, Entity<PluginView>)>,
    /// The panel drawing notifications' toasts (`set-toast-panel`), and its view.
    toasts: Option<(String, Entity<PluginView>)>,
    /// Where the toasts scroll when they're taller than the window, and the
    /// newest notification's id as of the last render: a newer one scrolls
    /// to the bottom, where it is.
    toasts_scroll: (gpui::ScrollHandle, std::cell::Cell<u64>),
    /// Holds the keyboard when nothing else does, so key events (modifier
    /// changes included) still travel through the root's listeners: GPUI
    /// sends them along the focused element's path, which is otherwise
    /// empty.
    focus: gpui::FocusHandle,
    /// The last render found the keyboard with nothing on screen.
    focus_lost: bool,
    /// Where the keyboard goes back to once the modal closes.
    return_focus: Option<ReturnFocus>,
    /// Plugin errors the user closed: (plugin key, error).
    dismissed: HashSet<(String, String)>,
    /// The window's see-through state: whether it is (while the theme's
    /// `app-bg` is translucent) and the blur behind it, as last applied.
    glass: (bool, f32),
    /// What the root itself drew from the plugin registry, as of its last
    /// render (see [`RootKey`]).
    drawn_key: Option<RootKey>,
    /// A check for what changed is waiting for the next frame (see
    /// [`Root::epoch_moved`]).
    check_pending: bool,
    /// Draws once more a second after the window's size changed in full
    /// screen (see [`FULLSCREEN`]).
    settle: Option<gpui::Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// What the root draws from the plugin registry, besides the views it
/// mounts: whether plugins are ready, the layout, whether the modal's and
/// the toasts' panels exist, and plugins' problems. When a render epoch
/// changes none of it, the root needn't draw again.
#[derive(Clone, PartialEq)]
struct RootKey {
    ready: bool,
    layout: Option<String>,
    modal: Option<bool>,
    toasts: Option<bool>,
    problems: Vec<(String, String)>,
}

impl RootKey {
    fn now(cx: &App) -> Self {
        let registry = cx.global::<PluginRegistry>();
        RootKey {
            ready: registry.ready,
            layout: registry::current_layout(cx),
            modal: cx.global::<Modal>().0.as_ref().map(|o| can_show(&o.panel, cx)),
            toasts: cx
                .global::<Notifications>()
                .toast_panel()
                .map(|panel| registry::has_surface(panel, cx)),
            problems: registry
                .entries
                .iter()
                .filter_map(|e| Some((e.key.clone(), e.problem()?)))
                .collect(),
        }
    }
}

impl Root {
    /// The layout's view, the open modal's, the modifier hint's and the
    /// toasts', for `hal ui` / `hal click`.
    pub fn top_views(&self) -> Vec<Entity<PluginView>> {
        self.layout
            .iter()
            .map(|(_, v)| v.clone())
            .chain(self.modal.iter().map(|(_, v)| v.clone()))
            .chain(self.hint.iter().map(|(_, _, v)| v.clone()))
            .chain(self.toasts.iter().map(|(_, v)| v.clone()))
            .collect()
    }

    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.default_global::<Modal>();
        cx.default_global::<PendingApprovals>();
        cx.default_global::<crate::secrets::editor::Open>();
        cx.default_global::<hint::ModifierHint>();
        cx.default_global::<quit::QuitPrompt>();
        cx.default_global::<Notifications>();
        // The focused widget stopped being drawn (an input a plugin took
        // away): the view around it takes the keyboard, so its keys and
        // scrolling still work.
        let focus_lost = cx.on_focus_lost(window, |_, window, cx| {
            if let Some(handle) = window.focus_lost_restore_target(cx) {
                window.focus(&handle, cx);
                // Not mid-draw: plugins hear about it.
                cx.defer(move |cx| super::screen::focus_owner(&handle, cx));
            }
        });
        motion::follow_system(cx);
        cx.set_global(super::window_sizes::WindowSizes::load());
        Root {
            layout: None,
            modal: None,
            shown: 0,
            modal_motion: Motion::Still,
            closing: None,
            hint: None,
            toasts: None,
            toasts_scroll: Default::default(),
            focus: cx.focus_handle(),
            focus_lost: false,
            return_focus: None,
            dismissed: HashSet::new(),
            glass: (false, 0.),
            drawn_key: None,
            check_pending: false,
            settle: None,
            _subscriptions: vec![
                // Leaving full screen, AppKit still says full screen while the
                // window shrinks, and nothing draws once it's done: look again
                // then, so plugins hear it. Nothing out of full screen.
                cx.observe_window_bounds(window, |this, _, cx| {
                    if fullscreen() {
                        this.settle = Some(cx.spawn(async |root, cx| {
                            cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                            root.update(cx, |_, cx| cx.notify()).ok();
                        }));
                    }
                }),
                cx.observe_global_in::<RenderEpoch>(window, Self::epoch_moved),
                cx.observe_global::<Modal>(|_, cx| cx.notify()),
                cx.observe_global::<super::config::UiConfig>(|_, cx| cx.notify()),
                cx.observe_global::<PendingApprovals>(|_, cx| cx.notify()),
                cx.observe_global::<crate::computers::approvals::Cards>(|_, cx| cx.notify()),
                cx.observe_global::<crate::secrets::editor::Open>(|_, cx| cx.notify()),
                cx.observe_global::<hint::ModifierHint>(|_, cx| cx.notify()),
                cx.observe_global::<quit::QuitPrompt>(|_, cx| cx.notify()),
                cx.observe_global::<Notifications>(|_, cx| cx.notify()),
                cx.observe_window_activation(window, |_, window, cx| {
                    if window.is_window_active() {
                        motion::follow_system(cx);
                        super::view::window_activated(cx);
                        super::view::window_active(true, cx);
                    } else {
                        hint::deactivated(cx);
                        super::view::window_active(false, cx);
                    }
                }),
                focus_lost,
            ],
        }
    }

    /// Plugins may draw something else now. Just before the next frame (once
    /// however many times it moves until then), redraw the views whose nodes
    /// changed, and the root if what it draws from the registry did. When
    /// nothing changed, no frame is drawn.
    fn epoch_moved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.check_pending, true) {
            return;
        }
        let root = cx.entity().downgrade();
        window.on_next_frame(move |_, cx| {
            let Some(root) = root.upgrade() else { return };
            root.update(cx, |root, cx| {
                root.check_pending = false;
                root.catch_up(cx);
            });
            super::view::redraw_changed(cx);
        });
    }

    /// Redraw the root if what it draws from the registry changed since it
    /// last rendered. Before plugins are ready, it draws their builds'
    /// progress, so it always redraws.
    fn catch_up(&mut self, cx: &mut Context<Self>) {
        let key = RootKey::now(cx);
        if !key.ready || self.drawn_key.as_ref() != Some(&key) {
            cx.notify();
        }
    }

    /// Mount what the window shows now. Returns whether the window that
    /// was open began fading out.
    fn sync_views(&mut self, cx: &mut Context<Self>) -> bool {
        let mut faded = false;
        let wanted = registry::current_layout(cx);
        if self.layout.as_ref().map(|(name, _)| name) != wanted.as_ref() {
            self.layout = wanted.and_then(|name| {
                let (plugin, surface) = registry::split_qualified(&name)?;
                let (plugin, surface) = (plugin.to_owned(), surface.to_owned());
                let view = cx.new(|cx| {
                    let mut view =
                        PluginView::new(plugin, surface, Mount::top("layout", "{}".into()), cx);
                    // It fills the window.
                    view.sized = true;
                    view
                });
                Some((name, view))
            });
        }
        let modal = cx.global::<Modal>().0.clone().filter(|opened| can_show(&opened.panel, cx));
        if self.modal.as_ref().map(|(opened, _)| opened) != modal.as_ref() {
            self.shown += 1;
            // One window replacing another doesn't fade the first out.
            self.closing = None;
            let before = self.modal.take();
            // The same panel again (Settings opened at another section)
            // doesn't come in again.
            let same = before.as_ref().map(|(o, _)| window_key(&o.panel))
                == modal.as_ref().map(|o| window_key(&o.panel));
            if modal.is_none()
                && let Some((opened, view)) = before
                && motion::windows(cx)
            {
                self.fade_out(opened, view, cx);
                faded = true;
            }
            self.modal_motion =
                if motion::windows(cx) && !same { Motion::In(self.shown) } else { Motion::Still };
            self.modal = modal.and_then(|opened| {
                // A paired computer's Settings: a view it draws.
                if let Some(remote) = registry::computer_settings(&opened.panel) {
                    let view = cx.new(|cx| {
                        let mut mount = Mount::top("modal", String::new());
                        mount.reference.clone_from(&opened.panel);
                        PluginView::new_remote(&remote, None, mount, cx)
                    });
                    // It has the keyboard, as a window here does: its
                    // computer hears so, and what it focuses (its search)
                    // gets it.
                    let id = view.read(cx).id();
                    cx.defer(move |cx| super::screen::focus(Some(id), cx));
                    return Some((opened, view));
                }
                let (plugin, surface) = registry::split_qualified(&opened.panel)?;
                let (plugin, surface, view_props) =
                    (plugin.to_owned(), surface.to_owned(), opened.props.clone());
                let fit = fits_content(&opened, cx);
                let view = cx.new(|cx| {
                    let mut view =
                        PluginView::new(plugin, surface, Mount::top("modal", view_props), cx);
                    view.fit_height = fit;
                    view
                });
                Some((opened, view))
            });
        }
        let hint = cx.global::<hint::ModifierHint>().shown().cloned();
        let current = self.hint.as_ref().map(|(p, props, _)| (p.clone(), props.clone()));
        if current != hint {
            self.hint = hint.and_then(|(panel, props)| {
                let (plugin, surface) = registry::split_qualified(&panel)?;
                let (plugin, surface, view_props) =
                    (plugin.to_owned(), surface.to_owned(), props.clone());
                let view = cx.new(|cx| {
                    let mut view =
                        PluginView::new(plugin, surface, Mount::top("hint", view_props), cx);
                    view.fit_height = true;
                    view.passive = true;
                    view
                });
                Some((panel, props, view))
            });
        }
        let toasts = cx
            .global::<Notifications>()
            .toast_panel()
            .filter(|panel| registry::has_surface(panel, cx))
            .map(str::to_owned);
        if self.toasts.as_ref().map(|(p, _)| p) != toasts.as_ref() {
            self.toasts = toasts.and_then(|panel| {
                let (plugin, surface) = registry::split_qualified(&panel)?;
                let (plugin, surface) = (plugin.to_owned(), surface.to_owned());
                let view = cx.new(|cx| {
                    let mut view =
                        PluginView::new(plugin, surface, Mount::top("toasts", "{}".into()), cx);
                    view.fit_height = true;
                    // Clicking a toast leaves the keyboard where it was.
                    view.passive = true;
                    view
                });
                Some((panel, view))
            });
        }
        faded
    }

    /// Keep the window that just closed on screen while it fades out, as it
    /// last drew (its plugin may have moved on: a palette clears its query).
    fn fade_out(&mut self, opened: Opened, view: Entity<PluginView>, cx: &mut Context<Self>) {
        view.update(cx, |view, _| view.frozen = true);
        let shown = self.shown;
        self.closing = Some((opened, view, shown));
        cx.spawn(async move |root, cx| {
            cx.background_executor().timer(motion::WINDOW_CLOSE).await;
            root.update(cx, |root, cx| {
                if root.closing.as_ref().is_some_and(|(.., at)| *at == shown) {
                    root.closing = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// When nothing on screen has the keyboard (nothing was focused, or
    /// what was is gone, like a closed modal's input), the root takes it.
    /// Only on the second render in a row that finds it so (one more is
    /// asked for): what's focused is checked against the last frame drawn,
    /// so something focused just before it first paints keeps it.
    fn keep_keyboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.focused(cx).is_some_and(|f| f.is_rendered(window)) {
            self.focus_lost = false;
        } else if std::mem::replace(&mut self.focus_lost, true) {
            self.focus_lost = false;
            window.focus(&self.focus, cx);
        } else {
            refresh_later(window, cx);
        }
    }

    /// While a modal is up (the modal layer or an approval card), remember
    /// what had the keyboard when it opened; once it's closed, give it back
    /// (see `screen::return_keyboard`). On the render after the one that
    /// closed it (one more is asked for), so what's drawn is checked against
    /// a frame without the modal, and before `keep_keyboard` would take it.
    fn return_keyboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let up = modal_open(cx) || approval_up(cx);
        self.return_focus = match (self.return_focus.take(), up) {
            (None, true) => {
                let view = cx.try_global::<super::screen::Screen>().and_then(|s| s.focused);
                let handle = window.focused(cx);
                // A page would see the modal's keys first: its view takes
                // the keyboard until the page gets it back with the rest.
                // After this render.
                #[cfg(target_os = "macos")]
                window.defer(cx, crate::ui::webview::lend_keyboard);
                Some(ReturnFocus { handle, view, closed: false })
            }
            (Some(back), true) => Some(ReturnFocus { closed: false, ..back }),
            (Some(back), false) if !back.closed => {
                refresh_later(window, cx);
                Some(ReturnFocus { closed: true, ..back })
            }
            (Some(back), false) => {
                give_back(back, None, window, cx);
                None
            }
            (None, false) => None,
        };
    }

    /// A window began fading out (see [`Root::fade_out`]). It keeps
    /// drawing, its focused input included, so the keyboard would seem to
    /// be somewhere still on screen and stay there, typing into a closed
    /// window: give it back now, counting what that window drew as gone.
    fn faded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let going = self.closing.as_ref().map(|(_, view, _)| {
            let view = view.read(cx);
            (view.id(), gpui::Focusable::focus_handle(view, cx))
        });
        if let Some(back) = self.return_focus.take() {
            give_back(back, going, window, cx);
        }
    }

    /// Keep the open window's view in step with its size: a drag that
    /// gives a compact window a height stops it fitting its content, and a
    /// window that closed ends its drag.
    fn follow_resize(&self, cx: &mut Context<Self>) {
        let opened = self.modal.as_ref();
        let key = opened.map(|(o, _)| window_key(&o.panel));
        super::window_sizes::forget_drag(key.as_deref(), cx);
        if let Some((opened, view)) = opened {
            let fit = fits_content(opened, cx);
            if view.read(cx).fit_height != fit {
                view.update(cx, |view, cx| {
                    view.fit_height = fit;
                    cx.notify();
                });
            }
        }
    }

    fn render_splash(&self, cx: &mut Context<Self>) -> AnyElement {
        let registry = cx.global::<PluginRegistry>();
        let building: Vec<String> =
            registry.entries.iter().filter(|e| e.building).map(|e| e.key.clone()).collect();
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .child(spinner())
            .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("Building plugins…"))
            .child(
                div()
                    .max_w(px(520.))
                    .text_center()
                    .text_sm()
                    .text_color(theme::text_muted())
                    .child(
                        "Everything in this window is a plugin. The first build compiles \
                         them all and takes a minute; after that they load instantly and \
                         rebuild in seconds when their source changes.",
                    ),
            )
            .when(!building.is_empty(), |d| {
                d.child(
                    div()
                        .max_w(px(520.))
                        .flex()
                        .flex_wrap()
                        .justify_center()
                        .gap_x_3()
                        .text_xs()
                        .font_family(fonts::mono())
                        .text_color(theme::text_faint())
                        .children(building.into_iter().map(|key| div().child(key))),
                )
            })
            .into_any_element()
    }

    /// No layout is running: say why, and offer the way out.
    fn render_rescue(&self, cx: &mut Context<Self>) -> AnyElement {
        let statuses = cx.global::<PluginRegistry>().statuses(cx);
        let fatal = cx.global::<PluginRegistry>().fatal.clone();
        let mut list = div().flex().flex_col().gap_2().w(px(640.));
        for status in statuses {
            let ok = status.state == super::runtime::t::PluginState::Loaded;
            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_3()
                    .rounded_lg()
                    .bg(theme::surface())
                    .border_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .text_sm()
                            .child(div().font_weight(FontWeight::MEDIUM).child(status.name.clone()))
                            .child(
                                div()
                                    .text_color(if ok { theme::success() } else { theme::danger() })
                                    .child(format!("{:?}", status.state).to_lowercase()),
                            ),
                    )
                    .children(status.error.map(|e| {
                        div()
                            .text_xs()
                            .font_family(fonts::mono())
                            .text_color(theme::text_muted())
                            .child(truncate(&e, 1200))
                    })),
            );
        }
        let rescue = div()
            .id("rescue")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_center()
            .gap_4()
            .pt(px(72.))
            .pb_8()
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("No layout plugin is running"),
            )
            .child(
                div()
                    .max_w(px(560.))
                    .text_center()
                    .text_sm()
                    .text_color(theme::text_muted())
                    .child(
                        "The window is drawn by plugins, and none of them provides a working \
                         layout right now. Fix the errors below, then reload the plugins \
                         to load the fixes.",
                    ),
            )
            .children(fatal.map(|f| {
                div().max_w(px(640.)).p_3().rounded_lg().bg(theme::danger_soft()).text_sm().child(f)
            }))
            .child(native_button("reload-all", "Reload all plugins", manager::reload_all))
            .child(list);
        scrollbar::scroll_box(rescue, None, true, false).into_any_element()
    }

    /// The bottom-right corner: notifications' toasts (not while a modal
    /// is up), then plugin problems.
    fn render_corner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let toasts = self.toasts.as_ref().filter(|_| !modal_open(cx)).map(|(_, view)| {
            super::screen::drew_top(view, cx);
            let newest = cx
                .try_global::<super::notifications::Notifications>()
                .and_then(|n| n.items().last().map(|n| n.id))
                .unwrap_or_default();
            let (scroll, seen) = &self.toasts_scroll;
            if seen.replace(newest) < newest {
                scroll.scroll_to_bottom();
            }
            // Takes the clicks over what it covers (as tall as the toasts
            // drawn, so nothing when there are none). Taller than the
            // window (large text, a small window): it scrolls, so the top
            // toast's buttons stay in reach.
            div()
                .id("toasts")
                .occlude()
                .relative()
                .w_full()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.toasts_scroll.0)
                // As tall as the view (a flex column sizes it to its content).
                .flex()
                .flex_col()
                .child(div().flex_none().w_full().child(view.clone()))
        });
        let problems = self.render_problems(cx);
        if toasts.is_none() && problems.is_none() {
            return None;
        }
        Some(
            div()
                .absolute()
                .top_4()
                .bottom_4()
                .right_4()
                .flex()
                .flex_col()
                .justify_end()
                .gap_2()
                .w(px(380.))
                .children(toasts)
                .children(problems.map(|p| div().flex_none().child(p)))
                .into_any_element(),
        )
    }

    /// Build failures and crashes, so a broken plugin can't fail silently.
    /// Not the errors `hal build` returned to whoever ran it: they're for
    /// the editor to fix, not the user (see `PluginEntry::problem`).
    fn render_problems(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let problems: Vec<(String, registry::Origin, String, String)> = cx
            .global::<PluginRegistry>()
            .entries
            .iter()
            .filter_map(|e| {
                let err = e.problem()?;
                let name = e.manifest.as_ref().map_or_else(|| e.key.clone(), |m| m.name.clone());
                (!self.dismissed.contains(&(e.key.clone(), err.clone())))
                    .then(|| (e.key.clone(), e.origin, name, err))
            })
            .take(3)
            .collect();
        if problems.is_empty() {
            return None;
        }
        let mut stack = div().flex().flex_col().gap_2().w_full();
        for (key, origin, name, err) in problems {
            let dismiss = (key.clone(), err.clone());
            stack = stack.child(
                div()
                    .id(gpui::SharedString::from(format!("problem-{key}")))
                    .occlude()
                    .p_3()
                    .rounded_lg()
                    .bg(theme::surface_raised())
                    .border_1()
                    .border_color(theme::danger().opacity(0.5))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(
                                div().text_color(theme::danger()).child(format!("{name}: problem")),
                            )
                            .child(
                                div()
                                    .id("dismiss")
                                    .cursor_pointer()
                                    .text_color(theme::text_faint())
                                    .hover(|s| s.text_color(theme::text()))
                                    .child("✕")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.dismissed.insert(dismiss.clone());
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(scrollbar::scroll_box(
                        div()
                            .id("problem-body")
                            .max_h(px(180.))
                            .overflow_y_scroll()
                            .text_xs()
                            .font_family(fonts::mono())
                            .text_color(theme::text_muted())
                            .child(truncate(&err, 4000)),
                        None,
                        true,
                        false,
                    ))
                    .child(native_button("problem-reload", "Reload", move |cx| {
                        manager::reload_entry(&key, origin, cx)
                    })),
            );
        }
        Some(stack.into_any_element())
    }
}

/// What had the keyboard when a modal opened (see `Root::return_keyboard`).
struct ReturnFocus {
    /// The focused widget.
    handle: Option<gpui::FocusHandle>,
    /// The focused view (`Screen::focused`).
    view: Option<u64>,
    /// The modal has closed; the keyboard goes back on the next render.
    closed: bool,
}

/// Ask for another render once this one is done.
fn refresh_later(window: &Window, cx: &mut App) {
    let handle = window.window_handle();
    // Not while drawing, when a refresh would be dropped.
    cx.defer(move |cx| {
        handle.update(cx, |_, window, _| window.refresh()).ok();
    });
}

/// What a capability lets a plugin do: a phrase to finish "Allow it to …",
/// and a sentence saying what that means.
fn capability_words(capability: &str) -> (String, &'static str) {
    let (what, detail) = match capability {
        crate::processes::CAPABILITY => (
            "run programs",
            "Start processes and terminals on this device, as you. They can read and change your \
             files like anything you run in a terminal.",
        ),
        crate::textfiles::CAPABILITY => {
            ("read files", "Read files on this device that you can read, to show them.")
        }
        super::fs::WRITE => {
            ("write files", "Create, change and delete files on this device that you can change.")
        }
        crate::processes::grants::THREADS => (
            "drive Claude threads",
            "Start Claude threads, send them messages, answer their permission prompts, switch \
             them to full access and delete them. Those threads can then do whatever Claude may do.",
        ),
        crate::processes::grants::WEB => {
            ("open web pages", "Show web pages, which can reach the network.")
        }
        crate::processes::grants::LOCAL_NETWORK => (
            "reach local servers",
            "Talk to servers on this device and your local network (Ollama, a dev server). \
             Those servers may reach further.",
        ),
        other => return (format!("use “{other}”"), "A capability this app doesn't know."),
    };
    (what.to_owned(), detail)
}

/// `text` with its first letter in upper case.
fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

/// "a, b and c".
fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// "May this plugin run programs?" over everything, until answered (here or
/// with `hal grant`/`hal revoke`). In-app rather than a native sheet, so the
/// app can always quit and screenshots show it. One card asks about all a
/// plugin wants, or about a project's plugins and all they want.
/// What the approval card says about `question` (pending as `id`): the
/// same words in this window and on a paired computer that answers it
/// ([`hal_remote_proto::Event::Approvals`]).
pub fn approval_card(id: u64, question: &Question) -> proto::Approval {
    let item = |name: String, detail: String| proto::ApprovalItem { name, detail };
    let (title, intro, items, outro) = match question {
        Question::Plugin { id, name, from, capabilities, .. } => {
            let words: Vec<(String, &str)> =
                capabilities.iter().map(|c| capability_words(c)).collect();
            let whats: Vec<String> = words.iter().map(|(what, _)| what.clone()).collect();
            (
                format!("Allow “{name}” to {}?", and_list(&whats)),
                // Where it comes from: any plugin can declare a built-in's id.
                format!("The plugin {id}, {from}, wants to:"),
                words
                    .into_iter()
                    .map(|(what, detail)| item(capitalize(&what), detail.to_owned()))
                    .collect::<Vec<_>>(),
                "Only allow plugins you trust.",
            )
        }
        Question::Project { folder, plugins } => {
            let short = std::path::Path::new(folder)
                .file_name()
                .map_or_else(|| folder.clone(), |n| n.to_string_lossy().into_owned());
            let asks = plugins.iter().any(|(_, capabilities)| !capabilities.is_empty());
            (
                format!("Load plugins from “{short}”?"),
                format!(
                    "{folder} has plugins in .halicarnassus/plugins. They're built from the project's code and \
                     run inside the app.{}",
                    if asks { " Allowing also lets them:" } else { "" }
                ),
                plugins
                    .iter()
                    .filter(|(_, capabilities)| !capabilities.is_empty())
                    .map(|(key, capabilities)| {
                        let whats: Vec<String> =
                            capabilities.iter().map(|c| capability_words(c).0).collect();
                        item(key.clone(), capitalize(&and_list(&whats)))
                    })
                    .collect(),
                "Only load plugins from projects you trust.",
            )
        }
        Question::DiskLog { minutes } => (
            "Write the app's log to disk?".to_owned(),
            format!(
                "`hal log --disk` asks to save what the app and its plugins log to {} for the next {}. It \
                 stops by itself after that, and keeps the file under about 40 MB. The file stays \
                 there, readable only by you, until you delete it.",
                crate::log::disk_path().display(),
                duration_words(*minutes)
            ),
            Vec::new(),
            "The log stays in memory either way (`hal log`, Settings › Plugins).",
        ),
    };
    let note = match question {
        Question::DiskLog { .. } => "`hal log --disk off` or Settings › Plugins stops it sooner.",
        _ => "You can change this later in Settings › Plugins.",
    };
    proto::Approval { id, title, intro, items, outro: outro.to_owned(), note: note.to_owned() }
}

/// The card on top: this app's own question first, else the first a paired
/// computer waits on (named by `computer`), with what answers it.
pub(crate) fn top_approval(cx: &App) -> Option<(proto::Approval, Option<String>, Answer)> {
    if let Some(pending) = cx.try_global::<PendingApprovals>().and_then(|p| p.0.first()) {
        let question = pending.question.clone();
        let answer: Answer = Rc::new(move |allow, cx: &mut App| {
            crate::processes::grants::answer(&question, allow, cx);
        });
        return Some((approval_card(pending.id, &pending.question), None, answer));
    }
    let (server, card) = crate::computers::approvals::first(cx)?;
    let name = crate::computers::panels::server_name(&server, cx);
    let id = card.id;
    let answer: Answer = Rc::new(move |allow, cx: &mut App| {
        crate::computers::approvals::answer(&server, id, allow, cx);
    });
    Some((card, Some(name), answer))
}

/// Another computer's chip, as the sidebar shows it: a cpu and its name.
fn computer_chip(name: String) -> gpui::Div {
    div()
        .flex()
        .min_w_0()
        .items_center()
        .gap_1()
        .text_xs()
        .text_color(theme::text_faint())
        .child(
            gpui::svg()
                .path(crate::ui::icons::Icon::Cpu.path())
                .size(px(11.))
                .flex_none()
                .text_color(theme::text_faint()),
        )
        .child(div().min_w_0().truncate().child(name))
}

/// What answers an approval card: Allow (`true`) or Don't Allow.
pub(crate) type Answer = Rc<dyn Fn(bool, &mut App)>;

fn render_approval(
    card: &proto::Approval,
    computer: Option<String>,
    answer: &Answer,
    viewport: gpui::Size<gpui::Pixels>,
) -> AnyElement {
    let answer = |allow: bool| {
        let answer = answer.clone();
        // Only the user answers: a click `hal` sends does nothing.
        move |cx: &mut App| {
            if !super::drive::synthetic() {
                answer(allow, cx);
            }
        }
    };
    // A line in the card's list: a name in the text color, then what it means.
    let item = |line: &proto::ApprovalItem| {
        div()
            .flex()
            .flex_col()
            .text_sm()
            .child(div().font_weight(FontWeight::MEDIUM).child(line.name.clone()))
            .child(div().text_color(theme::text_muted()).child(line.detail.clone()))
    };
    let muted = |text: String| div().text_sm().text_color(theme::text_muted()).child(text);
    let body = div()
        .flex()
        .flex_col()
        .gap_2()
        .child(muted(card.intro.clone()))
        .children(card.items.iter().map(item))
        .child(muted(card.outro.clone()));
    // Another computer's: its mark, as the sidebar shows it.
    let chip = computer.map(computer_chip);
    // The chip heads the title, closer to it than the card's parts are.
    let header = div()
        .flex()
        .flex_col()
        .gap_1()
        .children(chip)
        .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(card.title.clone()));
    div()
        .id("approval-layer")
        .absolute()
        .top_0()
        .left_0()
        .w(viewport.width)
        .h(viewport.height)
        .occlude()
        .bg(gpui::rgba(0x00000066))
        .flex()
        .justify_center()
        .pt(viewport.height * 0.2)
        .child(
            div()
                .id("approval")
                .w((viewport.width - px(32.)).min(px(460.)))
                .h_auto()
                .self_start()
                .p_5()
                .rounded_xl()
                .bg(theme::surface_raised())
                .border_1()
                .border_color(theme::border_strong())
                .shadow_lg()
                .flex()
                .flex_col()
                .gap_3()
                .child(header)
                .child(body)
                .when(!card.note.is_empty(), |d| {
                    d.child(
                        div().text_xs().text_color(theme::text_faint()).child(card.note.clone()),
                    )
                })
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(keyed_button(
                            "approval-deny",
                            "Don't Allow",
                            DENY_KEY.1,
                            answer(false),
                        ))
                        .child(keyed_button("approval-allow", "Allow", ALLOW_KEY.1, answer(true))),
                ),
        )
        .into_any_element()
}

/// "30 minutes", "1 hour", "1 hour 30 minutes".
fn duration_words(minutes: u32) -> String {
    let plural = |n: u32, unit: &str| format!("{n} {unit}{}", if n == 1 { "" } else { "s" });
    match (minutes / 60, minutes % 60) {
        (0, m) => plural(m, "minute"),
        (h, 0) => plural(h, "hour"),
        (h, m) => format!("{} {}", plural(h, "hour"), plural(m, "minute")),
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// The approval card's keys, as (keystroke, how its button shows it). Fixed
/// rather than rebindable: the card is the app's own and sits over
/// everything, so nothing else can be waiting for these keys while it's up.
const ALLOW_KEY: (&str, &str) = ("cmd-enter", if MAC { "⌘⏎" } else { "Ctrl+Enter" });
const DENY_KEY: (&str, &str) = ("cmd-backspace", if MAC { "⌘⌫" } else { "Ctrl+Backspace" });

/// A key pressed while an approval card is up: ⌘⏎ answers Allow and ⌘⌫
/// Don't Allow, before any binding or input sees the key. Returns whether it
/// took the key. Keys `hal keys` sends are taken but answer nothing: only
/// the user answers (see `drive`).
pub(super) fn approval_key(keys: &str, cx: &mut App) -> bool {
    let allow = if keys == ALLOW_KEY.0 {
        true
    } else if keys == DENY_KEY.0 {
        false
    } else {
        return false;
    };
    let Some((_, _, answer)) = top_approval(cx) else {
        return false;
    };
    if !super::drive::synthetic() {
        answer(allow, cx);
    }
    true
}

/// A [`native_button`] that names its key after the label, faintly.
fn keyed_button(
    id: &'static str,
    label: &'static str,
    key: &'static str,
    on_click: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    native_button(id, label, on_click)
        .flex()
        .gap_2()
        .child(div().text_color(theme::text_faint()).child(key))
}

fn native_button(
    id: &'static str,
    label: &'static str,
    on_click: impl Fn(&mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .self_start()
        .px_3()
        .py_1()
        .rounded_lg()
        .bg(theme::surface_raised())
        .border_1()
        .border_color(theme::border_strong())
        .text_sm()
        .cursor_pointer()
        .hover(|s| s.bg(theme::surface_hover()))
        .child(label)
        .on_click(move |_, _, cx| on_click(cx))
}

/// Shown while the app restarts in place: just before the switch, and in the
/// new build until it's ready. Same look on both sides, so the switch is calm.
fn restart_screen() -> AnyElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2()
        .child(
            div()
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_muted())
                .child("Restarting…"),
        )
        .child(
            div()
                .text_sm()
                .text_color(theme::text_faint())
                .child("Conversations and terminals keep running."),
        )
        .into_any_element()
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        super::screen::begin_frame(window, cx);
        // A translucent `app-bg` (see-through themes) reveals the native wallpaper layer
        // beneath GPUI on macOS. Windows has no such layer: it would show the desktop.
        let see_through = !cfg!(windows) && theme::app_bg().a < 0.999;
        #[cfg(target_os = "macos")]
        let blur = if see_through { crate::ui::backdrop::blur() } else { 0. };
        #[cfg(not(target_os = "macos"))]
        let blur = 0.;
        if (see_through, blur) != self.glass {
            if see_through != self.glass.0 {
                window.set_background_appearance(if see_through {
                    gpui::WindowBackgroundAppearance::Transparent
                } else {
                    gpui::WindowBackgroundAppearance::Opaque
                });
            }
            #[cfg(target_os = "macos")]
            crate::ui::backdrop::set_wallpaper(window, see_through.then_some(blur));
            self.glass = (see_through, blur);
        }
        // The system hides the window's controls in full screen, and plugins
        // leave no room for them then (`window-fullscreen`). A views change
        // says so: a new event would break plugins built before it.
        let fullscreen = window.is_fullscreen();
        if FULLSCREEN.swap(fullscreen, Ordering::Relaxed) != fullscreen {
            cx.defer(|cx| registry::broadcast(t::HostEvent::ViewsChanged, cx));
        }
        self.return_keyboard(window, cx);
        self.keep_keyboard(window, cx);
        hint::check(window, cx);
        if self.sync_views(cx) {
            self.faded(window, cx);
        }
        self.drawn_key = Some(RootKey::now(cx));
        let ready = cx.global::<PluginRegistry>().ready;
        let restarting = crate::handoff::restart_screen(ready);
        if !restarting {
            crate::handoff::drew_window();
        }
        let native = restarting || !ready || self.layout.is_none();
        let body = if restarting {
            restart_screen()
        } else if !ready {
            self.render_splash(cx)
        } else if let Some((_, view)) = &self.layout {
            super::screen::drew_top(view, cx);
            // Not cached itself: GPUI renders everything inside a cached view
            // again whenever it renders it, so the panes inside are reused
            // only if the layout isn't. It's cheap to build; its panes aren't.
            view.clone().into_any_element()
        } else {
            self.render_rescue(cx)
        };
        // The app owns title bar dragging (see main.rs); layouts draw their own
        // drag areas, the native screens get this strip.
        let drag_strip = native.then(|| {
            window_drag(
                div().id("native-titlebar").absolute().top_0().left_0().right_0().h(px(38.)),
            )
        });
        let viewport = window.viewport_size();
        self.follow_resize(cx);
        div()
            .key_context(super::keys::ROOT_CONTEXT)
            .relative()
            .size_full()
            .bg(theme::app_bg())
            .text_color(theme::text())
            .text_size(fonts::scaled(14.))
            .font_family(fonts::ui())
            // Watching only, for the modifier hint: modifiers and presses go
            // on to do what they always do.
            .on_modifiers_changed(|event, window, cx| {
                hint::modifiers_changed(event.modifiers, window, cx)
            })
            .capture_any_mouse_down(|event, window, cx| {
                hint::interrupted(event.modifiers, cx);
                super::screen::note_user_input(None, cx);
                #[cfg(target_os = "macos")]
                crate::ui::webview::window_pressed(window, cx);
                let _ = window;
            })
            .on_mouse_down(
                gpui::MouseButton::Navigate(gpui::NavigationDirection::Back),
                |_, _, cx| cx.defer(|cx| navigate_history(false, cx)),
            )
            .on_mouse_down(
                gpui::MouseButton::Navigate(gpui::NavigationDirection::Forward),
                |_, _, cx| cx.defer(|cx| navigate_history(true, cx)),
            )
            // The keyboard's fallback holder (see `keep_keyboard`): inside the
            // root, so key events reach its listeners, and without size, so
            // a click is never taken as a request to focus it.
            .child(div().absolute().size_0().track_focus(&self.focus))
            .child(body)
            .children(drag_strip)
            .children(self.hint.as_ref().map(|(_, _, view)| {
                super::screen::drew_top(view, cx);
                hint_layer(view, viewport)
            }))
            .children(quit::notice(cx).map(quit_notice))
            .children(self.closing.as_ref().map(|(opened, view, shown)| {
                modal_layer(opened, view, viewport, Motion::Out(*shown), None, cx)
            }))
            .children(self.modal.as_ref().map(|(opened, view)| {
                super::screen::drew_top(view, cx);
                modal_layer(opened, view, viewport, self.modal_motion, Some(cx.entity_id()), cx)
            }))
            // Above the modal too: a broken plugin may be the reason it's open.
            .children(self.render_corner(cx).map(|p| deferred(p).priority(4)))
            .children(top_approval(cx).map(|(card, computer, answer)| {
                deferred(render_approval(&card, computer, &answer, viewport)).priority(5)
            }))
            .children(crate::secrets::editor::shown(cx).map(|editor| {
                deferred(
                    div()
                        .id("secret-layer")
                        .absolute()
                        .top_0()
                        .left_0()
                        .w(viewport.width)
                        .h(viewport.height)
                        .occlude()
                        .bg(gpui::rgba(0x00000066))
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                            cx.defer(crate::secrets::editor::close);
                        })
                        .flex()
                        .justify_center()
                        .pt(viewport.height * 0.14)
                        .child(
                            div()
                                .h_auto()
                                .self_start()
                                .w((viewport.width - px(32.)).min(px(460.)))
                                .max_h(viewport.height * 0.7)
                                .flex()
                                .child(editor),
                        ),
                )
                .priority(5)
            }))
            .children(window_controls(window, fullscreen))
    }
}

/// Whether the window was in full screen when the root last drew: what
/// `window-fullscreen` answers. The root draws whenever the window's size
/// changes, entering or leaving full screen included. One for the app: it
/// assumes the app's one window.
static FULLSCREEN: AtomicBool = AtomicBool::new(false);

pub(super) fn fullscreen() -> bool {
    FULLSCREEN.load(Ordering::Relaxed)
}

/// Makes `el` move the window when dragged, and maximise it (or whatever the
/// system does) when double-clicked: a title bar, since the app draws its own
/// (see `main.rs`). Things inside it that stop the press keep it.
pub(super) fn window_drag<E: InteractiveElement>(el: E) -> E {
    // Windows asks the app what's under the pointer and does the rest itself
    // (dragging, snapping, double-click), but only for a press nothing in the
    // app handled. GPUI's `start_window_move` does nothing there.
    if cfg!(windows) {
        return el.window_control_area(gpui::WindowControlArea::Drag);
    }
    el.on_mouse_down(gpui::MouseButton::Left, |event, window, _| {
        if event.click_count == 2 {
            window.titlebar_double_click();
        } else {
            window.start_window_move();
        }
    })
}

/// Minimise, maximise (restore when maximised) and close, at the top right of
/// the window, in Windows' style: off the Mac the app draws them, since it
/// owns the title bar. Above modals, as the system's would be, so a window
/// can always be closed.
fn window_controls(window: &Window, fullscreen: bool) -> Option<AnyElement> {
    use crate::ui::icons::{WINDOW_CLOSE, WINDOW_MAXIMIZE, WINDOW_MINIMIZE, WINDOW_RESTORE};
    use gpui::WindowControlArea as Area;

    // In full screen there are none, as the system's own would be hidden.
    if cfg!(target_os = "macos") || fullscreen {
        return None;
    }
    let maximized = window.is_maximized();
    // Dimmed while another window is active, as Windows dims its own.
    let glyph = if window.is_window_active() { theme::text() } else { theme::text_muted() };
    let max_glyph = if maximized { WINDOW_RESTORE } else { WINDOW_MAXIMIZE };
    let row = div()
        .absolute()
        .top_0()
        .right_0()
        // The layouts' title row (`TITLEBAR_H` in `hal.layouts`).
        .h(px(44.))
        .flex()
        .child(caption_button("window-minimize", WINDOW_MINIMIZE, Area::Min, glyph))
        .child(caption_button("window-maximize", max_glyph, Area::Max, glyph))
        .child(caption_button("window-close", WINDOW_CLOSE, Area::Close, glyph));
    // The modal's priority, laid out after it on purpose: ties draw in layout order.
    Some(deferred(row).priority(MODAL_PRIORITY).into_any_element())
}

/// One of [`window_controls`]: flat, full height, close turning red on hover.
/// On Windows the system presses it (snap layouts show over maximise); GPUI
/// does nothing with control areas elsewhere, so there a click does it.
fn caption_button(
    id: &'static str,
    glyph: &'static str,
    area: gpui::WindowControlArea,
    color: gpui::Hsla,
) -> impl IntoElement {
    use gpui::WindowControlArea as Area;

    let close = area == Area::Close;
    // Windows 11's caption red.
    let red = gpui::Hsla::from(gpui::rgb(0xc42b1c));
    div()
        .id(id)
        .group(id)
        .occlude()
        .w(px(46.))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .window_control_area(area)
        .map(|d| {
            if close {
                d.hover(|s| s.bg(red)).active(|s| s.bg(red.opacity(0.9)))
            } else {
                // A tint over whatever is beneath, as Windows 11's subtle fill.
                d.hover(|s| s.bg(theme::text().opacity(0.08)))
                    .active(|s| s.bg(theme::text().opacity(0.12)))
            }
        })
        .when(!cfg!(windows), |d| {
            d.on_click(move |_, window, _| match area {
                Area::Min => window.minimize_window(),
                Area::Max => window.zoom_window(),
                Area::Close => window.remove_window(),
                Area::Drag => {}
            })
        })
        .child(
            gpui::svg()
                .path(glyph)
                .size(px(10.))
                .text_color(color)
                .when(close, |s| s.group_hover(id, |s| s.text_color(gpui::white()))),
        )
}

/// The modal layer's draw priority. Plugins' popups (`overlay`) share it:
/// GPUI draws ties in the order they were laid out, so a pane's popup draws
/// under a modal opened over it, and a popup inside the modal (laid out
/// after it, as a nested deferred draw) over it. Under it, a menu in Settings
/// was hidden behind the very window it opened in.
pub const MODAL_PRIORITY: usize = 3;

/// The modifier hint: a plugin's panel at the bottom of the window, in a
/// column at most 720 px wide, over the app but under any modal. It takes no
/// clicks (nothing in it occludes) and never takes focus.
fn hint_layer(view: &Entity<PluginView>, viewport: gpui::Size<gpui::Pixels>) -> AnyElement {
    deferred(
        div()
            .absolute()
            .left_0()
            .bottom_0()
            .w(viewport.width)
            .pb(px(16.))
            .flex()
            .justify_center()
            .child(
                div().w((viewport.width - px(32.)).min(px(720.)).max(px(0.))).child(view.clone()),
            ),
    )
    .priority(2)
    .into_any_element()
}

/// "Press ⌘Q again to quit": a pill at the top centre, over everything but
/// approval cards, while the first press of the quit key waits for a second.
fn quit_notice(text: String) -> AnyElement {
    deferred(
        div().absolute().top(px(48.)).left_0().right_0().flex().justify_center().child(
            div()
                .px_4()
                .py_2()
                .rounded_full()
                .bg(theme::surface_raised())
                .border_1()
                .border_color(theme::border_strong())
                .shadow_lg()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .child(text),
        ),
    )
    .priority(4)
    .into_any_element()
}

/// The frame the host draws around `opened`: none for a fullscreen panel
/// or one that draws its own card.
fn frame_kind(opened: &Opened, cx: &App) -> Option<Kind> {
    if opened.fullscreen {
        return None;
    }
    if registry::computer_settings(&opened.panel).is_some() {
        return Some(Kind::Dialog);
    }
    match registry::window_of(&opened.panel, cx)? {
        t::WindowSize::Compact => Some(Kind::Compact),
        t::WindowSize::Dialog => Some(Kind::Dialog),
    }
}

/// Whether `opened` is as tall as its content: a compact window the user
/// hasn't given a height.
fn fits_content(opened: &Opened, cx: &App) -> bool {
    frame_kind(opened, cx) == Some(Kind::Compact)
        && !cx.global::<WindowSizes>().saved_height(&window_key(&opened.panel))
}

/// A dialog window's title bar: its title, a paired computer's chip, and ✕.
fn title_bar(title: String, chip: Option<impl IntoElement>) -> impl IntoElement {
    div()
        .flex_none()
        .flex()
        .items_center()
        .h(px(40.))
        .pl_4()
        .pr_2()
        .border_b_1()
        .border_color(theme::border())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_none().text_sm().font_weight(FontWeight::SEMIBOLD).child(title))
                .children(chip),
        )
        .child(
            div()
                .id("modal-close")
                .size(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|s| s.bg(theme::surface_hover()))
                .child(
                    crate::ui::icons::Icon::X.svg().size(px(14.)).text_color(theme::text_faint()),
                )
                .on_click(|_, _, cx| close_modal(cx)),
        )
}

/// How the modal layer moves (`motion::windows`). Each carries the count
/// of windows shown when it started ([`Root::shown`]), which names its
/// animation, so the next window's starts over.
#[derive(Clone, Copy)]
enum Motion {
    /// Not at all: motion is off.
    Still,
    /// Coming in: the dimming deepens, the window fades in and rises a
    /// little into place.
    In(u64),
    /// Going: the dimming lifts and the window fades out, taking no clicks.
    Out(u64),
}

/// The modal layer: the app dimmed, and the open panel over it. A panel
/// declared as a window gets a frame for its size; any other draws its own
/// card in a 640 px column. A click outside closes it. Opened fullscreen, the
/// panel fills the window over the app dimmed nearly to black, with no frame
/// (so there's no outside: the panel handles clicks on its background).
///
/// Its motion is an element animation: it builds the root again on each
/// frame, but only while it runs (a sixth of a second), and the panes,
/// cached, are reused.
fn modal_layer(
    opened: &Opened,
    view: &Entity<PluginView>,
    viewport: gpui::Size<gpui::Pixels>,
    motion: Motion,
    root: Option<gpui::EntityId>,
    cx: &App,
) -> AnyElement {
    let surface = cx
        .global::<PluginRegistry>()
        .find_mac_surface(cx.global::<super::config::UiConfig>(), &opened.panel);
    let card = |d: gpui::Stateful<gpui::Div>| {
        d.rounded(px(14.))
            .bg(theme::surface_raised())
            .border_1()
            .border_color(theme::border_strong())
            .shadow_lg()
            .overflow_hidden()
    };
    let frame = div()
        .id("modal")
        .flex()
        .flex_col()
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation());
    // A paired computer's Settings: framed as this Mac's, with its chip.
    let computer = registry::computer_settings(&opened.panel);
    let kind = frame_kind(opened, cx);
    // The size the user gave it (`window_sizes`), or its own.
    let key = window_key(&opened.panel);
    let room = (f32::from(viewport.width), f32::from(viewport.height));
    let size = |kind: Kind| {
        cx.global::<WindowSizes>().get(&key, kind, room).unwrap_or_else(|| kind.default_size(room))
    };
    let compact_top = viewport.height * super::window_sizes::COMPACT_TOP;
    let (frame, top) = match kind {
        _ if opened.fullscreen => {
            (frame.w(viewport.width).h(viewport.height).child(view.clone()), px(0.))
        }
        None => (frame.w(px(640.)).max_h(viewport.height * 0.7).child(view.clone()), compact_top),
        Some(Kind::Compact) => {
            let size = size(Kind::Compact);
            let frame = card(frame.w(px(size.width)));
            let frame = match size.height {
                Some(height) => frame.h(px(height)),
                None => frame.max_h(viewport.height * 0.7),
            };
            (frame.child(view.clone()), compact_top)
        }
        Some(Kind::Dialog) => {
            let size = size(Kind::Dialog);
            // `get` and `default_size` always give a dialog a height.
            let height = px(size.height.unwrap_or_default());
            let (title, chip) = match &computer {
                Some(remote) => {
                    let panels = crate::computers::panels::computer_title(&opened.panel, cx);
                    let name = crate::computers::panels::server_name(&remote.server, cx);
                    (panels.unwrap_or_else(|| "Settings".to_owned()), Some(computer_chip(name)))
                }
                None => (surface.map(|(_, s)| s.title.clone()).unwrap_or_default(), None),
            };
            let frame = card(frame.w(px(size.width)).h(height))
                .child(title_bar(title, chip))
                .child(div().flex_1().min_h_0().child(view.clone()));
            (frame, px(Kind::Dialog.top(f32::from(height), room.1)))
        }
    };
    // Its resize handles, unless it's going or fills the window.
    let (frame, cover) = match (kind, root) {
        (Some(kind), Some(root)) => (
            frame.relative().children(super::window_sizes::handles(&key, kind, root, cx)),
            super::window_sizes::drag_cover(root, cx),
        ),
        _ => (frame, None),
    };
    let dim = gpui::black().opacity(if opened.fullscreen { 0.88 } else { 0.4 });
    let layer = div()
        .id("modal-layer")
        .absolute()
        .top_0()
        .left_0()
        .w(viewport.width)
        .h(viewport.height)
        .flex()
        .justify_center()
        // Not stretched to the layer's height: a compact window fits its content.
        .items_start()
        .pt(top);
    // A fullscreen panel fades without moving: it has no frame to move.
    let rise = if opened.fullscreen { 0. } else { motion::WINDOW_RISE };
    let layer = moving(layer, frame, cover, motion, dim, rise);
    deferred(layer).priority(MODAL_PRIORITY).into_any_element()
}

/// The modal layer (`layer`, dimmed `dim`) with its window (`frame`), as
/// `motion` moves them: the window rising `rise` px as it comes in. A
/// resize under way puts `cover` over them both.
#[expect(
    clippy::disallowed_methods,
    reason = "one-shot transitions, `motion::WINDOW_OPEN`/`WINDOW_CLOSE` long, as a modal opens \
              or closes: a finished one asks for no more frames"
)]
fn moving(
    layer: gpui::Stateful<gpui::Div>,
    frame: gpui::Stateful<gpui::Div>,
    cover: Option<AnyElement>,
    motion: Motion,
    dim: gpui::Hsla,
    rise: f32,
) -> AnyElement {
    match motion {
        Motion::Still => layer
            .occlude()
            .bg(dim)
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| close_modal(cx))
            .child(frame)
            .children(cover)
            .into_any_element(),
        Motion::In(shown) => layer
            .occlude()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| close_modal(cx))
            .child(frame.with_animation(
                ("window-in", shown),
                Animation::new(motion::WINDOW_OPEN).with_easing(motion::ease_out),
                move |frame, t| frame.opacity(t).mt(px(rise * (1. - t))),
            ))
            .with_animation(
                ("dim-in", shown),
                Animation::new(motion::WINDOW_OPEN).with_easing(motion::ease_out),
                move |layer, t| layer.bg(dim.opacity(t)),
            )
            .children(cover)
            .into_any_element(),
        // Clicks go through to the app, but not into the window going:
        // a cover over it takes them.
        Motion::Out(shown) => layer
            .child(frame.relative().child(div().absolute().inset_0().occlude()).with_animation(
                ("window-out", shown),
                Animation::new(motion::WINDOW_CLOSE).with_easing(motion::ease_in),
                move |frame, t| frame.opacity(1. - t).mt(px(-rise * 0.4 * t)),
            ))
            .with_animation(
                ("dim-out", shown),
                Animation::new(motion::WINDOW_CLOSE).with_easing(motion::ease_in),
                move |layer, t| layer.bg(dim.opacity(1. - t)),
            )
            .into_any_element(),
    }
}

/// Bring the window up to date with what plugins draw now, rather than at
/// the next frame: before drawing a frame outside the frame loop (a
/// screenshot of a window that's covered, which gets no frames).
pub fn catch_up(window: gpui::AnyWindowHandle, cx: &mut App) {
    if let Some(root) = window.downcast::<Root>().and_then(|w| w.entity(cx).ok()) {
        root.update(cx, |root, cx| root.catch_up(cx));
    }
    super::view::redraw_changed(cx);
}
