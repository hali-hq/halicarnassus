//! The window's root: the active layout plugin, a modal layer, and native
//! fallbacks (a build splash, and a rescue screen when no layout runs) so
//! the window is never blank, whatever state the plugins are in. Also the
//! capability approval card (see src/processes/grants.rs).

use std::collections::HashSet;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, Global, IntoElement,
    ParentElement, Render, Styled, Subscription, Window, deferred, div, prelude::*, px,
};

use super::{
    manager,
    registry::{self, PluginRegistry, RenderEpoch},
    view::{Mount, PluginView},
};
use crate::{
    processes::grants::{PendingApprovals, Question},
    ui::{spinner, theme},
};

/// A panel shown over everything (`open-modal`).
#[derive(Default)]
struct Modal(Option<(String, String)>);

impl Global for Modal {}

pub fn open_modal(panel: String, props: String, cx: &mut App) {
    cx.set_global(Modal(Some((panel, props))));
}

pub fn close_modal(cx: &mut App) {
    cx.set_global(Modal(None));
}

pub fn modal_open(cx: &App) -> bool {
    cx.try_global::<Modal>().is_some_and(|m| m.0.is_some())
}

pub struct Root {
    layout: Option<(String, Entity<PluginView>)>,
    modal: Option<(String, String, Entity<PluginView>)>,
    /// Plugin errors the user closed: (plugin key, error).
    dismissed: HashSet<(String, String)>,
    /// The window's see-through state: whether it is (while the theme's
    /// `app-bg` is translucent) and the blur behind it, as last applied.
    glass: (bool, f32),
    _subscriptions: Vec<Subscription>,
}

impl Root {
    /// The layout's view and the open modal's, for `hal ui` / `hal click`.
    pub fn top_views(&self) -> Vec<Entity<PluginView>> {
        self.layout.iter().map(|(_, v)| v.clone()).chain(self.modal.iter().map(|(_, _, v)| v.clone())).collect()
    }

    pub fn new(cx: &mut Context<Self>) -> Self {
        cx.default_global::<Modal>();
        cx.default_global::<PendingApprovals>();
        Root {
            layout: None,
            modal: None,
            dismissed: HashSet::new(),
            glass: (false, 0.),
            _subscriptions: vec![
                cx.observe_global::<RenderEpoch>(|_, cx| cx.notify()),
                cx.observe_global::<Modal>(|_, cx| cx.notify()),
                cx.observe_global::<super::config::UiConfig>(|_, cx| cx.notify()),
                cx.observe_global::<PendingApprovals>(|_, cx| cx.notify()),
            ],
        }
    }

    fn sync_views(&mut self, cx: &mut Context<Self>) {
        let wanted = registry::current_layout(cx);
        if self.layout.as_ref().map(|(name, _)| name) != wanted.as_ref() {
            self.layout = wanted.and_then(|name| {
                let (plugin, surface) = registry::split_qualified(&name)?;
                let (plugin, surface) = (plugin.to_owned(), surface.to_owned());
                let view = cx.new(|cx| PluginView::new(plugin, surface, Mount::top("layout", "{}".into()), cx));
                Some((name, view))
            });
        }
        let modal = cx
            .global::<Modal>()
            .0
            .clone()
            .filter(|(panel, _)| registry::has_surface(panel, cx));
        let current = self.modal.as_ref().map(|(p, props, _)| (p.clone(), props.clone()));
        if current != modal {
            self.modal = modal.and_then(|(panel, props)| {
                let (plugin, surface) = registry::split_qualified(&panel)?;
                let (plugin, surface, view_props) =
                    (plugin.to_owned(), surface.to_owned(), props.clone());
                let view = cx.new(|cx| PluginView::new(plugin, surface, Mount::top("modal", view_props), cx));
                Some((panel, props, view))
            });
        }
    }

    fn render_splash(&self, cx: &mut Context<Self>) -> AnyElement {
        let registry = cx.global::<PluginRegistry>();
        let building: Vec<String> = registry
            .entries
            .iter()
            .filter(|e| e.building)
            .map(|e| e.key.clone())
            .collect();
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .child(spinner("splash"))
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Building plugins…"),
            )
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
                        .text_xs()
                        .font_family(theme::MONO_FONT)
                        .text_color(theme::text_faint())
                        .child(building.join("  ")),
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
                            .font_family(theme::MONO_FONT)
                            .text_color(theme::text_muted())
                            .child(truncate(&e, 1200))
                    })),
            );
        }
        div()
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
                         layout right now. Fix the errors below (plugins rebuild as soon as \
                         their source changes), or reload them.",
                    ),
            )
            .children(fatal.map(|f| {
                div()
                    .max_w(px(640.))
                    .p_3()
                    .rounded_lg()
                    .bg(theme::danger_soft())
                    .text_sm()
                    .child(f)
            }))
            .child(native_button("reload-all", "Reload all plugins", |cx| {
                manager::reload_all(cx)
            }))
            .child(list)
            .into_any_element()
    }

    /// Build failures and crashes, so a broken plugin can't fail silently.
    fn render_problems(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let problems: Vec<(String, String, String)> = cx
            .global::<PluginRegistry>()
            .entries
            .iter()
            .filter_map(|e| {
                let err = e.error.clone().or_else(|| {
                    e.instance
                        .as_ref()
                        .and_then(|i| i.try_borrow().ok()?.poisoned().map(str::to_owned))
                })?;
                let name = e.manifest.as_ref().map_or(e.key.clone(), |m| m.name.clone());
                (!self.dismissed.contains(&(e.key.clone(), err.clone()))).then(|| (e.key.clone(), name, err))
            })
            .take(3)
            .collect();
        if problems.is_empty() {
            return None;
        }
        let mut stack = div().absolute().bottom_4().right_4().flex().flex_col().gap_2().w(px(420.));
        for (key, name, err) in problems {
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
                            .child(div().text_color(theme::danger()).child(format!("{name}: problem")))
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
                    .child(
                        div()
                            .id("problem-body")
                            .max_h(px(180.))
                            .overflow_y_scroll()
                            .text_xs()
                            .font_family(theme::MONO_FONT)
                            .text_color(theme::text_muted())
                            .child(truncate(&err, 4000)),
                    )
                    .child(native_button("problem-reload", "Reload", move |cx| {
                        manager::reload_key(&key, cx)
                    })),
            );
        }
        Some(stack.into_any_element())
    }
}

/// "May this plugin run programs?" over everything, until answered (here or
/// with `hal grant`/`hal revoke`). In-app rather than a native sheet, so the
/// app can always quit and screenshots show it.
fn render_approval(question: &Question, viewport: gpui::Size<gpui::Pixels>) -> AnyElement {
    let answer = |allow: bool| {
        let (plugin, capability) = (question.plugin.clone(), question.capability.clone());
        move |cx: &mut App| crate::processes::grant(&plugin, &capability, allow, cx)
    };
    let (what, detail) = if question.capability == crate::processes::CAPABILITY {
        (
            "run programs".to_owned(),
            "wants to start processes and terminals on this Mac, as you. \
             They can read and change your files like anything you run in a terminal.",
        )
    } else if question.capability == crate::textfiles::CAPABILITY {
        (
            "read files".to_owned(),
            "wants to read files on this Mac that you can read, to show them.",
        )
    } else {
        (format!("use “{}”", question.capability), "is asking for a capability this app doesn't know.")
    };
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
                .w(px(460.))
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
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("Allow “{}” to {what}?", question.name)),
                )
                .child(div().text_sm().text_color(theme::text_muted()).child(format!(
                    "The plugin {} {detail} Only allow plugins you trust.",
                    question.plugin
                )))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::text_faint())
                        .child("You can change this later with `hal grant` or `hal revoke`."),
                )
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(native_button("approval-deny", "Don't Allow", answer(false)))
                        .child(native_button("approval-allow", "Allow", answer(true))),
                ),
        )
        .into_any_element()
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

fn native_button(
    id: &'static str,
    label: &'static str,
    on_click: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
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
        .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).text_color(theme::text_muted()).child("Restarting…"))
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
        // A translucent `app-bg` (see-through themes) shows the desktop through
        // the window, blurred as strongly as the blur setting says; an opaque
        // one doesn't. (GPUI's own `Blurred` has a fixed strength.)
        let see_through = theme::app_bg().a < 0.999;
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
            crate::ui::backdrop::set_window_blur(window, blur);
            self.glass = (see_through, blur);
        }
        self.sync_views(cx);
        let ready = cx.global::<PluginRegistry>().ready;
        let curtain = crate::handoff::curtain(ready);
        let native = curtain || !ready || self.layout.is_none();
        let body = if curtain {
            restart_screen()
        } else if !ready {
            self.render_splash(cx)
        } else if let Some((_, view)) = &self.layout {
            view.clone().into_any_element()
        } else {
            self.render_rescue(cx)
        };
        // The app owns title bar dragging (see main.rs); layouts draw their own
        // drag areas, the native screens get this strip.
        let drag_strip = native.then(|| {
            div()
                .id("native-titlebar")
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(38.))
                .on_mouse_down(gpui::MouseButton::Left, |event, window, _| {
                    if event.click_count == 2 {
                        window.titlebar_double_click();
                    } else {
                        window.start_window_move();
                    }
                })
        });
        let viewport = window.viewport_size();
        div()
            .relative()
            .size_full()
            .bg(theme::app_bg())
            .text_color(theme::text())
            .text_size(px(14.))
            .font_family(theme::UI_FONT)
            .child(body)
            .children(drag_strip)
            .children(self.modal.as_ref().map(|(_, _, view)| {
                deferred(
                    div()
                        .id("modal-layer")
                        .absolute()
                        .top_0()
                        .left_0()
                        .w(viewport.width)
                        .h(viewport.height)
                        .occlude()
                        .bg(gpui::rgba(0x00000066))
                        .flex()
                        .justify_center()
                        .pt(viewport.height * 0.14)
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| close_modal(cx))
                        .child(
                            div()
                                .id("modal")
                                .w(px(640.))
                                .max_h(viewport.height * 0.7)
                                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation()
                                })
                                .child(view.clone()),
                        ),
                )
                .priority(3)
            }))
            // Above the modal too: a broken plugin may be the reason it's open.
            .children(self.render_problems(cx).map(|p| deferred(p).priority(4)))
            .children(
                cx.global::<PendingApprovals>()
                    .0
                    .first()
                    .map(|q| deferred(render_approval(q, viewport)).priority(5)),
            )
    }
}
