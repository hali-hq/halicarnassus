//! The thread's drawer: what a conversation has going on or has produced
//! (background work, and later changed files, PRs, subagents…), one section
//! per plugin that `extend`s [`POINT`]. Each section is that plugin's panel,
//! mounted with the props `{"thread": "<id>"}`; its summary panel, if it has
//! one, sits in the header whether the drawer is open or not.
//!
//! The conversation adds a section too: Session (model, session id, cost,
//! folder), last. A right-click on the header opens the drawer there.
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
const DOCKED_W: f32 = 380.;
const FLOATING_W: f32 = 380.;
const FLOATING_H: f32 = 460.;
/// A tab's height: what a named one would be (11px text, its line).
const TAB_H: f32 = 26.;
/// The docked card's gap from the island's edges (the gap between panes)
/// and its corners.
const CARD_INSET: f32 = 8.;
const CARD_RADIUS: f32 = 8.;

/// The conversation's own section: the thread's session.
pub const SESSION: &str = "session";

/// Add the conversation's own drawer sections: Subthreads (with its header
/// summary pill) and Session (last).
pub fn extend() {
    host::extend(&[
        Extension {
            point: POINT.into(),
            panel: crate::subthreads::SECTION.into(),
            title: "Subthreads".into(),
            icon: "fork".into(),
            summary: crate::subthreads::SUMMARY.into(),
            order: 3,
        },
        Extension {
            point: POINT.into(),
            panel: SESSION.into(),
            title: "Session".into(),
            icon: "info".into(),
            summary: String::new(),
            order: 100,
        },
        // Settings › Layout › Conversation, beside Workspaces.
        hal_sdk::settings_subsection(
            "hal.plugins/layout",
            crate::width::SETTINGS,
            "Conversation",
            "message",
            2,
        ),
    ]);
}

/// The Session section, qualified (what a drawer's `picked` names).
pub fn session_panel() -> String {
    format!("hal.conversation/{SESSION}")
}

/// The drawer's sections for `thread`. For a thread on another computer
/// that lets this Mac use its panels: what that computer's drawer has,
/// drawn by it (its panels are remote references), with the conversation's
/// own sections, which work on any thread. Otherwise this Mac's.
fn sections(thread: &str) -> Vec<ExtensionRef> {
    sections_and_note(thread).0
}

/// [`sections`], and why a thread on another computer shows this Mac's
/// sections, not that computer's (`host.computer-panels`' error), if it
/// does.
fn sections_and_note(thread: &str) -> (Vec<ExtensionRef>, Option<String>) {
    let limits = channels::published(channels::PANEL_THREADS, None);
    let local = sections_for(host::extensions(POINT), &limits, thread);
    if !hal_sdk::remote::is_remote(thread) {
        return (local, None);
    }
    let remote = match host::computer_panels(thread, POINT) {
        Ok(remote) => remote,
        Err(why) => return (local, Some(why)),
    };
    let own = |s: &ExtensionRef| s.plugin == crate::ID;
    let mut all: Vec<ExtensionRef> =
        remote.into_iter().filter(|s| !own(s)).chain(local.into_iter().filter(own)).collect();
    all.sort_by_key(|s| s.order);
    (all, None)
}

/// This Mac's sections that are for `thread`: a plugin can limit its own to
/// some threads ([`channels::PANEL_THREADS`]).
fn sections_for(
    mut sections: Vec<ExtensionRef>,
    limits: &[channels::ChannelValue],
    thread: &str,
) -> Vec<ExtensionRef> {
    sections.retain(|s| {
        let panel = s.panel.split_once('/').map_or(s.panel.as_str(), |(_, name)| name);
        channels::panel_is_for(limits, &s.plugin, panel, thread)
    });
    sections
}

/// What mounts a section's (or summary's) panel: a local one by its
/// qualified name, another computer's by its remote reference.
fn section_ref(panel: &str) -> Ref {
    match Ref::parse(panel) {
        Some(remote) if hal_sdk::remote::is_remote(panel) => remote,
        _ => Ref::panel(panel),
    }
}

/// The section to show: the one picked, if it's still there, else the first.
fn current<'a>(sections: &'a [ExtensionRef], picked: &str) -> Option<&'a ExtensionRef> {
    sections.iter().find(|s| s.panel == picked).or_else(|| sections.first())
}

/// The section the drawer shows for `picked` ("<plugin-id>/<panel>"), if
/// any plugin adds one.
pub fn shown_panel(thread: &str, picked: &str) -> Option<String> {
    current(&sections(thread), picked).map(|s| s.panel.clone())
}

fn thread_props(thread: &str) -> String {
    props(&[("thread", thread)])
}

/// The header's part: each section's summary (a click opens the drawer at
/// it, or closes the drawer when it's showing it already; left out without
/// `summaries`, when there's little room), then quiet mode's button
/// (`quiet`: whether it's on; `None` when there's no room for it) and the
/// one that opens and closes the drawer.
pub fn header_controls(
    thread: &str,
    open: bool,
    line: f32,
    summaries: bool,
    quiet: Option<bool>,
) -> El {
    let toggle = quiet.map(|on| crate::quiet::button(thread, on));
    let sections = if summaries { sections(thread) } else { Vec::new() };
    let summaries = sections.iter().filter(|s| !s.summary.is_empty()).map(|s| {
        div()
            .h(line)
            .w_auto()
            .flex_none()
            .cursor_pointer()
            .on_click(action("drawer-summary", format!("{thread}|{}", s.panel)))
            .child(
                mount(
                    section_ref(&s.summary),
                    format!("summary:{}", s.panel),
                    thread_props(thread),
                )
                .w_auto(),
            )
    });
    let keys = host::keys_for("drawer");
    let tip = match keys.first() {
        Some(key) => format!("Drawer ({key})"),
        None => "Drawer".to_owned(),
    };
    div().flex_none().flex_row().items_center().gap(6.).children(summaries).children(toggle).child(
        icon_button("details")
            .tooltip(tip)
            .on_click(action("drawer", thread))
            .when(open, |d| d.bg("surface-hover").text_color("text")),
    )
}

/// The drawer's content: a tab per section (the picked one named, the
/// others an icon), the picked section under them.
fn body(thread: &str, picked: &str) -> El {
    let (sections, note) = sections_and_note(thread);
    let shown = current(&sections, picked);
    let tabs = sections.iter().map(|s| {
        let on = shown.is_some_and(|c| c.panel == s.panel);
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(6.)
            // A set height: a tab with only an icon would be shorter.
            .h(TAB_H)
            .px(8.)
            .rounded(6.)
            .text_xs()
            .medium()
            .text_color(if on { "text" } else { "text-muted" })
            .when(on, |d| d.bg("surface-hover"))
            .hover(|h| h.bg("surface-hover"))
            // The others' names would rarely all fit: just their icons.
            .tooltip(if on { s.plugin_name.clone() } else { s.title.clone() })
            .on_click(action("drawer-open", format!("{thread}|{}", s.panel)))
            .child(icon(&s.icon).size(13.))
            .when(on, |d| d.child(s.title.clone()))
    });
    // More tabs than fit even so scroll sideways; ✕ stays put.
    let tabs = div()
        .flex_1()
        .min_w_0()
        .flex_row()
        .items_center()
        .gap(2.)
        .scroll_x()
        .id("drawer-tabs")
        .children(tabs);
    let bar = div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(2.)
        .px(8.)
        .py(6.)
        .border_b(1.)
        .border_color("border")
        .child(tabs)
        .child(
            icon_button("x").tooltip("Close the drawer").on_click(action("drawer-close", thread)),
        );
    // This Mac's sections for a thread on another computer: say why.
    let note = note.map(|why| {
        div()
            .flex_none()
            .px(12.)
            .py(6.)
            .bg("surface")
            .border_b(1.)
            .border_color("border")
            .text_xs()
            .text_color("text-muted")
            .child(why)
    });
    let content = match shown {
        Some(section) => mount(section_ref(&section.panel), SECTION_SLOT, thread_props(thread)),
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
        .children(note)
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
    ui::menu_frame(OverlayAnchor::BelowRight, action("drawer-close", thread))
        .id("drawer")
        .p(0.)
        .w(FLOATING_W)
        .h(FLOATING_H)
        .overflow_hidden()
        .child(body(thread, picked))
}

/// Where a plugin extends the Session section with a summary of the
/// thread's cost (Token usage, `hal.usage`, does): mounted in place of the
/// Cost row, with props `{"thread": …}`.
pub const SESSION_POINT: &str = "hal.conversation/session";

/// The Session section: model, session, cost, folder.
pub fn session(info: &ThreadInfo) -> El {
    let is_remote = hal_sdk::is_remote(&info.id);
    let provider = host::thread_provider(&info.id);
    // Only this computer's providers: the parts that use them are local.
    let facts = if is_remote { models::Facts::default() } else { models::Facts::load() };
    let (id, model) = if is_remote {
        let choice = hal_sdk::remote::resolve_model(info, host::remote_models(&info.id).as_deref());
        (choice.id, choice.name)
    } else {
        models::model_name(info, &host::models(), &models::Providers::load())
    };
    let model_id = id.or_else(|| info.resolved_model.clone()).filter(|m| !m.is_empty());
    let row = |label: &str, value: El| {
        div()
            .flex_row()
            .items_start()
            .gap(12.)
            .child(div().w(56.).flex_none().text_color("text-faint").child(label.to_owned()))
            .child(div().flex_1().min_w_0().text_color("text").child(value))
    };
    let faint_mono = |s: String| sel_text(s).mono().text_color("text-muted");
    let display_folder = hal_sdk::remote::display_folder(&info.id, &info.cwd);
    div()
        .flex_col()
        .gap(10.)
        .p(16.)
        .text_xs()
        .when(is_remote, |d| {
            d.child(row(
                "Computer",
                div()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .child(icon("cpu").size(12.).text_color("text-faint"))
                    .child(sel_text(crate::remote::server_name(&info.id))),
            ))
        })
        .child(row(
            "Model",
            div()
                .flex_col()
                .gap(2.)
                .child(sel_text(model))
                .when_some(model_id, |d, id| d.child(faint_mono(id))),
        ))
        .when(!is_remote, |d| {
            d.child(row(
                "Session",
                match info.session_id.clone() {
                    Some(session) => div()
                        .flex_col()
                        .gap(2.)
                        .child(faint_mono(session).text_color("text"))
                        .when_some(resume_hint(&facts, provider.as_deref()), |d, hint| {
                            d.child(div().text_color("text-faint").child(hint.to_owned()))
                        }),
                    None => div().text_color("text-faint").child("Not started yet"),
                },
            ))
            // Cost, what the cache saved and the subagents' share: a plugin's
            // to work out and draw if one extends the point, else the plain cost.
            .child(
                match (
                    host::extensions(SESSION_POINT).first(),
                    cost_panel(&facts, provider.as_deref()),
                ) {
                    (Some(cost), _) => mount(
                        Ref::panel(cost.panel.clone()),
                        "session-cost",
                        thread_props(&info.id),
                    )
                    .h_auto(),
                    (None, Some(panel)) => row(
                        "Cost",
                        mount(Ref::panel(panel.to_owned()), "session-cost", thread_props(&info.id)),
                    ),
                    // Only reported costs add up here: none is no cost, not $0.
                    (None, None) => row(
                        "Cost",
                        sel_text(if info.total_cost > 0. {
                            format!("${:.4}", info.total_cost)
                        } else {
                            "—".to_owned()
                        }),
                    ),
                },
            )
        })
        // A thread on another computer: what that computer's plugins add
        // here (its Token usage's cost, which has the thread's usage; this
        // Mac's has none), drawn by it. Nothing when it has none, or
        // doesn't share its panels.
        .when_some(is_remote.then(|| remote_cost(&info.id)).flatten(), |d, cost| d.child(cost))
        .child(row("Folder", faint_mono(display_folder)))
}

/// The Session section's cost for a thread on another computer: the part
/// that computer's plugins add at [`SESSION_POINT`], mounted from there.
fn remote_cost(thread: &str) -> Option<El> {
    let cost = host::computer_panels(thread, SESSION_POINT).ok()?.into_iter().next()?;
    Some(mount(section_ref(&cost.panel), "session-cost", thread_props(thread)).h_auto())
}

/// How provider `provider` says its sessions resume outside the app.
fn resume_hint<'a>(facts: &'a models::Facts, provider: Option<&str>) -> Option<&'a str> {
    facts.provider(provider?).resume_hint.as_deref()
}

/// Provider `provider`'s own panel for a thread's cost, if it has one.
fn cost_panel<'a>(facts: &'a models::Facts, provider: Option<&str>) -> Option<&'a str> {
    facts.provider(provider?).cost_panel.as_deref()
}

#[cfg(test)]
mod tests {
    use hal_sdk::models::Facts;

    use hal_sdk::{ExtensionRef, channels::ChannelValue};

    use super::{cost_panel, current, resume_hint, sections_for};

    fn section(plugin: &str, panel: &str) -> ExtensionRef {
        ExtensionRef {
            plugin: plugin.into(),
            plugin_name: plugin.into(),
            panel: format!("{plugin}/{panel}"),
            title: panel.into(),
            icon: String::new(),
            summary: format!("{plugin}/{panel}-summary"),
            order: 0,
        }
    }

    /// A section limited to some threads is left out of the others, its
    /// header summary with it, and a drawer that was left at it shows the
    /// first of the rest. With the list changed it's there again.
    #[test]
    fn a_limited_section_shows_on_its_threads_only() {
        let all = || vec![section("a.tasks", "tasks"), section("a.run", "run")];
        let limit = |value: &str| {
            vec![ChannelValue { plugin: "a.run".into(), key: "run".into(), value: value.into() }]
        };
        let picked = "a.run/run";
        let shown = |limits: &[ChannelValue], thread: &str| {
            let sections = sections_for(all(), limits, thread);
            let summaries: Vec<String> = sections.iter().map(|s| s.summary.clone()).collect();
            (current(&sections, picked).map(|s| s.panel.clone()).unwrap_or_default(), summaries)
        };
        let limits = limit(r#"["lead"]"#);
        assert_eq!(shown(&limits, "lead").0, picked);
        let (panel, summaries) = shown(&limits, "plain");
        assert_eq!(panel, "a.tasks/tasks", "not an empty section");
        assert_eq!(summaries, ["a.tasks/tasks-summary"]);
        assert_eq!(shown(&limit("[]"), "lead").0, "a.tasks/tasks");
        assert_eq!(shown(&limit(r#"["lead","plain"]"#), "plain").0, picked);
        assert_eq!(shown(&[], "plain").0, picked, "no limit");
    }

    #[test]
    fn the_session_shows_what_its_provider_announces() {
        let facts = Facts::parse(
            r#"{"providers": {
                "hal.codex": {"resume_hint": "Resumes with codex resume", "cost_panel": "thread-cost"},
                "hal.local": {}
            }}"#,
        );
        let codex = Some("hal.codex");
        assert_eq!(resume_hint(&facts, codex), Some("Resumes with codex resume"));
        assert_eq!(cost_panel(&facts, codex), Some("hal.codex/thread-cost"));
        // One that announces none, one that isn't loaded, and none: nothing.
        for provider in [Some("hal.local"), Some("hal.gone"), None] {
            assert_eq!(resume_hint(&facts, provider), None);
            assert_eq!(cost_panel(&facts, provider), None);
        }
    }
}
