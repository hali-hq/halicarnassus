//! The thread's drawer: what a conversation has going on or has produced
//! (background work, and later changed files, PRs, subagents…), one section
//! per plugin that `extend`s [`POINT`]. Each section is that plugin's panel,
//! mounted with the props `{"thread": "<id>"}`; its summary panel, if it has
//! one, sits in the header whether the drawer is open or not.
//!
//! In a wide pane the drawer docks beside the transcript; in a narrow one it
//! hangs from the header's button instead. It never opens by itself.

use hal_sdk::*;

/// Where plugins add sections.
pub const POINT: &str = "hal.conversation/drawer";
/// The slot the picked section is mounted in.
pub const SECTION_SLOT: &str = "drawer-section";
/// The conversation view docks the drawer from this width (px) up.
pub const DOCK_MIN_W: f32 = 880.;
const DOCKED_W: f32 = 340.;
const FLOATING_W: f32 = 380.;
const FLOATING_H: f32 = 460.;
/// The docked card's gap from the island's edges (the gap between panes)
/// and its corners.
const CARD_INSET: f32 = 8.;
const CARD_RADIUS: f32 = 8.;

/// The section to show: the one picked, if it's still there, else the first.
fn current<'a>(sections: &'a [ExtensionRef], picked: &str) -> Option<&'a ExtensionRef> {
    sections.iter().find(|s| s.panel == picked).or_else(|| sections.first())
}

/// The section the drawer shows for `picked` ("<plugin-id>/<panel>"), if
/// any plugin adds one.
pub fn shown_panel(picked: &str) -> Option<String> {
    current(&host::extensions(POINT), picked).map(|s| s.panel.clone())
}

fn thread_props(thread: &str) -> String {
    props(&[("thread", thread)])
}

/// The header's part: each section's summary (a click opens the drawer at
/// it), then the button that opens and closes the drawer.
pub fn header_controls(thread: &str, open: bool, line: f32) -> El {
    let sections = host::extensions(POINT);
    let summaries = sections.iter().filter(|s| !s.summary.is_empty()).map(|s| {
        div()
            .h(line)
            .w_auto()
            .flex_none()
            .cursor_pointer()
            .on_click(action("drawer-open", format!("{thread}|{}", s.panel)))
            .child(mount(Ref::panel(s.summary.clone()), format!("summary:{}", s.panel), thread_props(thread)).w_auto())
    });
    let keys = host::keys_for("drawer");
    let tip = match keys.first() {
        Some(key) => format!("Drawer ({key})"),
        None => "Drawer".to_owned(),
    };
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(6.)
        .children(summaries)
        .child(
            icon_button("panel-right")
                .tooltip(tip)
                .on_click(action("drawer", thread))
                .when(open, |d| d.bg("surface-hover").text_color("text")),
        )
}

/// The drawer's content: a tab per section, the picked section under them.
fn body(thread: &str, picked: &str) -> El {
    let sections = host::extensions(POINT);
    let shown = current(&sections, picked);
    let tabs = sections.iter().map(|s| {
        let on = shown.is_some_and(|c| c.panel == s.panel);
        div()
            .flex_row()
            .items_center()
            .gap(6.)
            .px(8.)
            .py(4.)
            .rounded(6.)
            .text_xs()
            .medium()
            .text_color(if on { "text" } else { "text-muted" })
            .when(on, |d| d.bg("surface-hover"))
            .hover(|h| h.bg("surface-hover"))
            .tooltip(s.plugin_name.clone())
            .on_click(action("drawer-open", format!("{thread}|{}", s.panel)))
            .child(icon(&s.icon).size(13.))
            .child(s.title.clone())
    });
    let bar = div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(2.)
        .px(8.)
        .py(6.)
        .border_b(1.)
        .border_color("border")
        .children(tabs)
        .child(div().flex_1())
        .child(icon_button("x").tooltip("Close the drawer").on_click(action("drawer-close", thread)));
    let content = match shown {
        Some(section) => mount(Ref::panel(section.panel.clone()), SECTION_SLOT, thread_props(thread)),
        None => div()
            .p(16.)
            .text_sm()
            .text_color("text-faint")
            .child("No plugin adds anything to the drawer."),
    };
    div()
        .size_full()
        .flex_col()
        .child(bar)
        .child(div().flex_1().min_h_0().child(content))
}

/// Beside the transcript, in a wide pane: split off by a line that meets
/// the one under the pane's header, or, in an island pane (which has no such
/// line), a card inset in it.
pub fn docked(thread: &str, picked: &str, island: bool) -> El {
    let drawer = div().flex_none().w(DOCKED_W).h_full();
    if !island {
        return drawer.border_l(1.).border_color("border").child(body(thread, picked));
    }
    drawer.pr(CARD_INSET).pb(CARD_INSET).child(
        div()
            .size_full()
            .rounded(CARD_RADIUS)
            .bg("surface")
            .border_1()
            .border_color("border")
            .overflow_hidden()
            .child(body(thread, picked)),
    )
}

/// Hanging from the header's button, in a narrow pane.
pub fn floating(thread: &str, picked: &str) -> El {
    overlay(OverlayAnchor::BelowRight)
        .id("drawer")
        .on_click_outside(action("drawer-close", thread))
        .mt(4.)
        .w(FLOATING_W)
        .h(FLOATING_H)
        .rounded(12.)
        .bg("surface-raised")
        .border_1()
        .border_color("border-strong")
        .shadow()
        .child(body(thread, picked))
}
