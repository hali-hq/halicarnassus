//! Window layouts. A layout arranges *regions*; each region mounts whatever
//! panel the user assigned to it (Plugins panel), else a default.
//!
//! - **Classic**: sidebar · conversation (header, transcript, composer) · optional aside
//! - **Focus**: just the conversation, centered
//! - **Split**: sidebar · two conversations side by side (the right one pinned
//!   to a thread you pick)
//! - **Tiling**: panes split any way you like, each showing a conversation or
//!   any panel; drag to move and resize (see `tiling.rs`)

mod tiling;

use hal_sdk::{
    json::{Persist, Value},
    *,
};

const ID: &str = "hal.layouts";
const SIDEBAR_W: f32 = 264.;
const ASIDE_W: f32 = 360.;
const TITLEBAR_H: f32 = 44.;
/// Room for the window's traffic lights when nothing else is at the top left.
const TRAFFIC_LIGHTS_W: f32 = 78.;

#[derive(Default)]
struct Layouts {
    sidebar_hidden: bool,
    /// The right-hand thread in the split layout.
    split_thread: Option<String>,
    picker_open: bool,
    tiling: tiling::Tiling,
    loaded: bool,
}
persist!(Layouts { sidebar_hidden, split_thread, tiling });

impl Layouts {
    fn load(&mut self) {
        if !self.loaded {
            self.loaded = true;
            self.sidebar_hidden = host::kv_get("sidebar_hidden").as_deref() == Some("true");
            self.split_thread = host::kv_get("split_thread");
            if let Some(tiling) = host::kv_get("tiling")
                .and_then(|s| Value::parse(&s))
                .and_then(|v| tiling::Tiling::from_json(&v))
            {
                self.tiling = tiling;
            }
        }
    }

    fn save(&self) {
        host::kv_set("sidebar_hidden", Some(if self.sidebar_hidden { "true" } else { "false" }));
        host::kv_set("split_thread", self.split_thread.as_deref());
        host::kv_set("tiling", Some(&self.tiling.to_json().to_string()));
    }

    /// Tiling commands also switch to the tiling layout.
    fn tiling_command(&mut self, f: impl FnOnce(&mut tiling::Tiling)) {
        let layout = format!("{ID}/tiling");
        if host::current_layout() != layout {
            host::set_layout(&layout);
        }
        f(&mut self.tiling);
        self.save();
    }
}

impl Plugin for Layouts {
    fn manifest(&self) -> Manifest {
        manifest(ID, "Layouts")
            .description("Tiling, classic, focus and split window layouts")
            .layout("classic", "Classic", "Sidebar, conversation, and an optional side panel")
            .layout("focus", "Focus", "Just the conversation, centered")
            .layout("split", "Split", "Two conversations side by side")
            .layout("tiling", "Tiling", "Panes split any way you like; drag to move and resize")
            .command("toggle-sidebar", "Toggle sidebar", Some("cmd-b"))
            .command("use-classic", "Layout: Classic", None)
            .command("use-focus", "Layout: Focus", Some("cmd-shift-f"))
            .command("use-split", "Layout: Split", Some("cmd-\\"))
            .command("use-tiling", "Layout: Tiling", None)
            .command("split-right", "Pane: Split right", Some("cmd-d"))
            .command("split-down", "Pane: Split down", Some("cmd-shift-d"))
            .command("close-pane", "Pane: Close", None)
            .command("reset-tiling", "Layout: Reset tiling", None)
            .build()
    }

    fn init(&mut self, previous: Option<String>) {
        if let Some(saved) = util::restore::<Layouts>(previous) {
            *self = saved;
            self.loaded = true;
        }
    }

    fn save_state(&self) -> Option<String> {
        util::save(self)
    }

    fn on_host_event(&mut self, event: HostEvent) {
        if !Self::tiling_active(None) {
            return;
        }
        self.load();
        let changed = match event {
            HostEvent::FocusChanged(Some(view)) => self.tiling.focus_view(view),
            // A thread became active without being opened (⌘N, Customize…):
            // show it, unless a pane already does.
            HostEvent::ActiveThreadChanged(Some(thread)) => self.tiling.open(&Ref::thread(thread).as_string(), Placement::Auto),
            _ => false,
        };
        if changed {
            self.save();
        }
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        self.load();
        match view.surface.as_str() {
            "focus" => self.focus(),
            "split" => self.split(),
            "tiling" => {
                // Both run: each may change the tree.
                if self.tiling.sync_aside() | self.tiling.fix_threads() {
                    self.save();
                }
                self.tiling.render()
            }
            _ => self.classic(),
        }
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        self.load();
        let action = match event {
            UiEvent::OpenRequested(request) => {
                self.open(view, &request);
                return;
            }
            UiEvent::Action(a) if a.starts_with("tile-") => {
                if self.tiling.handle(&UiEvent::Action(a)) {
                    self.save();
                }
                return;
            }
            UiEvent::Dropped(_) | UiEvent::ReferenceDropped(_) | UiEvent::SplitResized(_) => {
                if self.tiling.handle(&event) {
                    self.save();
                }
                return;
            }
            UiEvent::Action(a) => a,
            UiEvent::Command(c) => c,
            _ => return,
        };
        match action.split_once(':').unwrap_or((action.as_str(), "")) {
            ("toggle-sidebar", _) => {
                self.sidebar_hidden = !self.sidebar_hidden;
                self.save();
            }
            ("use-classic", _) => host::set_layout(&format!("{ID}/classic")),
            ("use-focus", _) => host::set_layout(&format!("{ID}/focus")),
            ("use-split", _) => host::set_layout(&format!("{ID}/split")),
            ("use-tiling", _) => host::set_layout(&format!("{ID}/tiling")),
            ("split-right", _) => self.tiling_command(|t| t.split_focused(Axis::Horizontal)),
            ("split-down", _) => self.tiling_command(|t| t.split_focused(Axis::Vertical)),
            ("close-pane", _) => self.tiling_command(|t| t.close_focused()),
            ("reset-tiling", _) => self.tiling_command(|t| t.reset()),
            ("toggle-picker", _) => self.picker_open = !self.picker_open,
            ("close-picker", _) => self.picker_open = false,
            ("pin", id) => {
                self.split_thread = Some(id.to_owned());
                self.picker_open = false;
                self.save();
            }
            _ => {}
        }
    }
}

impl Layouts {
    fn tiling_active(view: Option<&ViewInfo>) -> bool {
        match view {
            Some(view) => view.surface == "tiling",
            None => host::current_layout() == format!("{ID}/tiling"),
        }
    }

    /// Someone called `host::open`.
    fn open(&mut self, view: Option<&ViewInfo>, request: &OpenRequest) {
        if Self::tiling_active(view) {
            if self.tiling.open(&request.reference, request.placement) {
                self.save();
            }
            return;
        }
        // Classic, focus and split: a thread becomes the active one, a panel
        // goes in the side region. Anything else needs tiling.
        match Ref::parse(&request.reference) {
            Some(r) if r.kind == Ref::THREAD => host::select_thread(&r.id),
            Some(r) if r.kind == Ref::PANEL => host::set_region_panel("aside", Some(&r.id)),
            _ => host::log(&format!("Only the tiling layout can show {}", request.reference)),
        }
    }

    fn classic(&self) -> El {
        let aside = host::region_panel("aside").is_some();
        div()
            .size_full()
            .flex_row()
            .when(!self.sidebar_hidden, |d| d.child(self.sidebar()))
            .child(conversation_column(None, self.sidebar_hidden))
            .when(aside, |d| {
                d.child(
                    div()
                        .w(ASIDE_W)
                        .h_full()
                        .flex_none()
                        .flex_col()
                        .border_l(1.)
                        .border_color("border")
                        .bg("sidebar-bg")
                        .child(div().h(TITLEBAR_H).flex_none().window_drag())
                        .child(div().flex_1().min_h_0().child(slot("aside", None, "{}"))),
                )
            })
    }

    fn focus(&self) -> El {
        div()
            .size_full()
            .flex_col()
            .items_center()
            .child(
                div()
                    .w_full()
                    .h(TITLEBAR_H)
                    .flex_none()
                    .pl(TRAFFIC_LIGHTS_W)
                    .pr(12.)
                    .flex_row()
                    .items_center()
                    .window_drag()
                    .child(div().flex_1().min_w_0().h_full().child(slot(
                        "header",
                        Some("hal.conversation/header"),
                        "{}",
                    ))),
            )
            .child(
                div()
                    .w_full()
                    .max_w(860.)
                    .flex_1()
                    .min_h_0()
                    .flex_col()
                    .child(div().flex_1().min_h_0().child(slot(
                        "conversation",
                        Some("hal.conversation/transcript"),
                        "{}",
                    )))
                    .child(div().flex_none().child(slot(
                        "composer",
                        Some("hal.composer/composer"),
                        "{}",
                    ))),
            )
    }

    fn split(&self) -> El {
        let active = host::active_thread();
        let threads = host::threads();
        // Default the right side to the most recent other thread.
        let pinned = self
            .split_thread
            .clone()
            .filter(|id| threads.iter().any(|t| &t.id == id))
            .or_else(|| {
                let mut others: Vec<&ThreadSummary> =
                    threads.iter().filter(|t| Some(&t.id) != active.as_ref()).collect();
                others.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
                others.first().map(|t| t.id.clone())
            });
        div()
            .size_full()
            .flex_row()
            .when(!self.sidebar_hidden, |d| d.child(self.sidebar()))
            .child(conversation_column(None, self.sidebar_hidden))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex_col()
                    .border_l(1.)
                    .border_color("border")
                    .child(self.split_header(pinned.as_deref(), &threads))
                    .child(match &pinned {
                        Some(id) => div()
                            .flex_1()
                            .min_h_0()
                            .flex_col()
                            .child(div().flex_1().min_h_0().child(slot(
                                "conversation",
                                Some("hal.conversation/transcript"),
                                props(&[("thread", id)]),
                            )))
                            .child(div().flex_none().child(slot(
                                "composer",
                                Some("hal.composer/composer"),
                                props(&[("thread", id)]),
                            ))),
                        None => div()
                            .flex_1()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .text_sm()
                            .text_color("text-faint")
                            .child("Pick a thread to show here"),
                    }),
            )
    }

    fn split_header(&self, pinned: Option<&str>, threads: &[ThreadSummary]) -> El {
        let title = pinned
            .and_then(|id| threads.iter().find(|t| t.id == id))
            .map(|t| t.title.clone().unwrap_or_else(|| "New thread".into()))
            .unwrap_or_else(|| "Choose a thread".into());
        let mut sorted: Vec<&ThreadSummary> = threads.iter().collect();
        sorted.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
        div()
            .h(TITLEBAR_H)
            .flex_none()
            .px(16.)
            .flex_row()
            .items_center()
            .gap(8.)
            .border_b(1.)
            .border_color("border")
            .window_drag()
            .child(icon("columns").size(14.).text_color("text-faint"))
            .child(
                div()
                    .relative()
                    .flex_row()
                    .items_center()
                    .gap(4.)
                    .px(8.)
                    .py(3.)
                    .rounded(6.)
                    .text_sm()
                    .medium()
                    .hover(|s| s.bg("surface-hover"))
                    .on_click("toggle-picker")
                    .child(text(title).truncate())
                    .child(icon("chevron-down").size(12.).text_color("text-faint"))
                    .when(self.picker_open, |d| {
                        d.child(
                            overlay(OverlayAnchor::BelowLeft)
                                .on_click_outside("close-picker")
                                .mt(4.)
                                .w(320.)
                                .max_h(360.)
                                .id("split-picker")
                                .scroll_y()
                                .p(4.)
                                .rounded(10.)
                                .bg("surface-raised")
                                .border_1()
                                .border_color("border-strong")
                                .shadow()
                                .flex_col()
                                .children(sorted.into_iter().map(|t| {
                                    div()
                                        .px(10.)
                                        .py(6.)
                                        .rounded(6.)
                                        .text_sm()
                                        .truncate()
                                        .when(Some(t.id.as_str()) == pinned, |d| d.bg("accent-soft"))
                                        .hover(|s| s.bg("surface-hover"))
                                        .on_click(action("pin", &t.id))
                                        .child(t.title.clone().unwrap_or_else(|| "New thread".into()))
                                })),
                        )
                    }),
            )
    }

    fn sidebar(&self) -> El {
        div()
            .w(SIDEBAR_W)
            .h_full()
            .flex_none()
            .flex_col()
            .bg("sidebar-bg")
            .border_r(1.)
            .border_color("border")
            .child(
                // Title bar strip: traffic lights on the left, toggle on the right.
                div()
                    .h(TITLEBAR_H)
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .justify_end()
                    .px(10.)
                    .window_drag()
                    .child(
                        icon_button("sidebar")
                            .tooltip("Hide sidebar (⌘B)")
                            .on_click("toggle-sidebar"),
                    ),
            )
            .child(div().flex_1().min_h_0().child(slot(
                "sidebar",
                Some("hal.sidebar/threads"),
                "{}",
            )))
    }
}

/// Header, transcript and composer for one thread (`None` = the active one).
fn conversation_column(thread: Option<&str>, sidebar_hidden: bool) -> El {
    let p = match thread {
        Some(id) => props(&[("thread", id)]),
        None => "{}".to_owned(),
    };
    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex_col()
        .child(
            div()
                .h(TITLEBAR_H)
                .flex_none()
                .flex_row()
                .items_center()
                .gap(6.)
                .pr(12.)
                .pl(if sidebar_hidden { TRAFFIC_LIGHTS_W } else { 16. })
                .border_b(1.)
                .border_color("border")
                .window_drag()
                .when(sidebar_hidden, |d| {
                    d.child(
                        icon_button("sidebar")
                            .tooltip("Show sidebar (⌘B)")
                            .on_click("toggle-sidebar"),
                    )
                })
                .child(div().flex_1().min_w_0().h_full().child(slot(
                    "header",
                    Some("hal.conversation/header"),
                    p.clone(),
                ))),
        )
        .child(div().flex_1().min_h_0().child(slot(
            "conversation",
            Some("hal.conversation/transcript"),
            p.clone(),
        )))
        .child(div().flex_none().child(slot("composer", Some("hal.composer/composer"), p)))
}

export_plugin!(Layouts);
