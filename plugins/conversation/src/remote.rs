//! Remote conversation helpers: server lookup, header badge, draft greeting,
//! offline/pending-sync/error states, lazy tool detail indicators,
//! "Load earlier" row and scroll anchor.

use hal_sdk::host::{
    Existence, RemoteDetail, RemoteNewThread, RemoteServer, RemoteServerState,
    RemoteTranscriptState,
};
use hal_sdk::*;

use crate::groups::Row;

/// Display name of `thread`'s server, told apart from a look-alike
/// ([`hal_sdk::remote::display_name`]), or a neutral fallback.
pub fn server_name(thread: &str) -> String {
    (hal_sdk::remote::server_id(thread).and_then(hal_sdk::remote::display_name))
        .unwrap_or_else(|| "another computer".to_owned())
}

/// Banner to display above a remote transcript when it is offline, not
/// recognised, unpaired, syncing, errored, removed or forgotten.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BannerKind {
    Offline,
    NotRecognised,
    Unpaired,
    PendingSync,
    Removed,
    Forgotten,
    Error(String),
}

/// Decide which status banner (if any) a remote transcript should show.
pub fn classify_banner(
    presence: Existence,
    server: Option<&RemoteServer>,
    unknown: bool,
    transcript: Option<&RemoteTranscriptState>,
) -> Option<BannerKind> {
    match presence {
        Existence::Forgotten => return Some(BannerKind::Forgotten),
        Existence::Removed => return Some(BannerKind::Removed),
        _ => {}
    }
    if let Some(err) = transcript.and_then(|t| t.error.as_ref()).filter(|e| !e.is_empty()) {
        return Some(BannerKind::Error(err.clone()));
    }
    match presence {
        Existence::Offline => match server.map(|s| s.state) {
            Some(RemoteServerState::Unpaired) => Some(BannerKind::Unpaired),
            Some(RemoteServerState::Offline) if unknown => Some(BannerKind::NotRecognised),
            _ => Some(BannerKind::Offline),
        },
        Existence::PendingSync => Some(BannerKind::PendingSync),
        Existence::Present | Existence::Removed | Existence::Forgotten => None,
    }
}

/// Compact banner rendered above a remote transcript that already has cached
/// items to read.
pub fn status_banner(server_name: &str, kind: &BannerKind) -> El {
    let (icon_name, fg, bg, border, message, show_settings) = match kind {
        BannerKind::Offline => (
            "alert",
            "text-muted",
            "surface",
            Color::from("border"),
            format!("{server_name} is offline — showing cached messages."),
            false,
        ),
        BannerKind::NotRecognised => (
            "alert",
            "warning",
            "warning-soft",
            faded("warning", 0.35),
            format!("{server_name} isn't recognised — showing cached messages."),
            true,
        ),
        BannerKind::Unpaired => (
            "alert",
            "danger",
            "danger-soft",
            faded("danger", 0.35),
            format!("{server_name} needs pairing again — showing cached messages."),
            true,
        ),
        BannerKind::PendingSync => (
            "refresh",
            "info",
            "surface",
            Color::from("border"),
            format!("Syncing with {server_name}…"),
            false,
        ),
        BannerKind::Removed => (
            "alert",
            "warning",
            "warning-soft",
            faded("warning", 0.35),
            format!("This thread is no longer on {server_name}."),
            false,
        ),
        BannerKind::Forgotten => (
            "alert",
            "warning",
            "warning-soft",
            faded("warning", 0.35),
            "That computer was forgotten: pair it again to see this thread.".to_owned(),
            true,
        ),
        BannerKind::Error(err) => (
            "alert",
            "danger",
            "danger-soft",
            faded("danger", 0.35),
            format!("Couldn't load transcript: {err}"),
            false,
        ),
    };
    div().flex_none().w_full().flex_row().justify_center().px(24.).pt(10.).pb(4.).child(
        div()
            .w_full()
            .max_w(crate::CONTENT_MAX_W)
            .flex_row()
            .items_center()
            .gap(8.)
            .px(12.)
            .py(7.)
            .rounded(8.)
            .border_1()
            .border_color(border)
            .bg(bg)
            .text_xs()
            .child(if matches!(kind, BannerKind::PendingSync) {
                spinner()
            } else {
                icon(icon_name).size(13.).flex_none().text_color(fg)
            })
            .child(div().flex_1().min_w_0().text_color("text").child(message))
            .when(show_settings, |d| {
                d.child(
                    div()
                        .flex_none()
                        .px(8.)
                        .py(3.)
                        .rounded(6.)
                        .text_xs()
                        .medium()
                        .text_color("accent")
                        .hover(|s| s.bg("surface-hover"))
                        .cursor_pointer()
                        .on_click("open-computers")
                        .child("Settings → Remote"),
                )
            }),
    )
}

/// Centered state when a remote thread has no items to show yet.
pub fn empty_state(
    server_name: &str,
    presence: Existence,
    server: Option<&RemoteServer>,
    unknown: bool,
    transcript: Option<&RemoteTranscriptState>,
) -> El {
    let banner = classify_banner(presence, server, unknown, transcript);
    let (loading, glyph, title, detail, show_settings) = match banner {
        Some(BannerKind::Error(err)) => {
            (false, "alert", "Couldn't load transcript".to_owned(), err, false)
        }
        Some(BannerKind::Forgotten) => (
            false,
            "cpu",
            "Computer forgotten".to_owned(),
            "Pair that computer again in Settings → Remote to see its threads.".to_owned(),
            true,
        ),
        Some(BannerKind::Removed) => (
            false,
            "alert",
            "Thread removed".to_owned(),
            format!("This thread is no longer on {server_name}."),
            false,
        ),
        Some(BannerKind::NotRecognised) => (
            false,
            "cpu",
            format!("{server_name} isn't recognised"),
            "Pair again in Settings → Remote to load this thread.".to_owned(),
            true,
        ),
        Some(BannerKind::Unpaired) => (
            false,
            "cpu",
            format!("{server_name} needs pairing"),
            "Pair again in Settings → Remote to load this thread.".to_owned(),
            true,
        ),
        Some(BannerKind::Offline) => (
            false,
            "cpu",
            format!("{server_name} is offline"),
            format!(
                "This transcript isn't cached here. It will load when {server_name} reconnects."
            ),
            false,
        ),
        Some(BannerKind::PendingSync) => (
            true,
            "cpu",
            format!("Connecting to {server_name}…"),
            "Waiting for the project list and transcript.".to_owned(),
            false,
        ),
        None if transcript.is_none_or(|t| !t.loaded) => {
            (true, "cpu", format!("Loading transcript from {server_name}…"), String::new(), false)
        }
        None => {
            (false, "message", "No messages yet".to_owned(), format!("On {server_name}"), false)
        }
    };
    div()
        .size_full()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(8.)
        .px(24.)
        .child(if loading { spinner() } else { icon(glyph).size(24.).text_color("text-faint") })
        .child(div().text_sm().medium().text_color("text").child(title))
        .when(!detail.is_empty(), |d| {
            d.child(
                div().max_w(380.).text_center().text_xs().text_color("text-muted").child(detail),
            )
        })
        .when(show_settings, |d| {
            d.child(div().mt(4.).child(button("Open Settings → Remote").on_click("open-computers")))
        })
}

/// Optional status note shown under a new remote thread's greeting when its
/// computer is offline, connecting, not recognised, or unpaired.
pub fn draft_notice(
    server_name: &str,
    server: Option<&RemoteServer>,
    unknown: bool,
) -> Option<(String, &'static str, &'static str, bool)> {
    let srv = server?;
    match srv.state {
        RemoteServerState::Connected => None,
        RemoteServerState::Connecting => Some((
            format!(
                "Connecting to {server_name} — your first message will wait and send once connected."
            ),
            "info",
            "surface",
            false,
        )),
        RemoteServerState::Offline if unknown => Some((
            format!("{server_name} isn't recognised — pair again in Settings → Remote."),
            "warning",
            "warning-soft",
            true,
        )),
        RemoteServerState::Offline => Some((
            format!(
                "{server_name} is offline — your first message will wait and send on reconnect."
            ),
            "text-muted",
            "surface",
            false,
        )),
        RemoteServerState::Unpaired => Some((
            format!("{server_name} needs pairing again in Settings → Remote."),
            "danger",
            "danger-soft",
            true,
        )),
    }
}

/// A computer name that can truncate while its disambiguating suffix stays visible.
pub fn computer_name_label(display: &str, raw: Option<&str>) -> El {
    // The SDK appends the suffix to the trimmed name only for look-alikes.
    // Using the raw name keeps a suffix the user typed as part of the label.
    let suffix = raw
        .filter(|raw| *raw != display)
        .and_then(|raw| display.strip_prefix(raw.trim()))
        .filter(|suffix| !suffix.is_empty());
    let name = suffix.and_then(|suffix| display.strip_suffix(suffix)).unwrap_or(display);
    div()
        .min_w_0()
        .flex_row()
        .items_baseline()
        .gap(4.)
        .child(div().min_w_0().truncate().child(name.to_owned()))
        .when_some(suffix, |d, suffix| {
            d.child(div().flex_none().nowrap().child(suffix.trim_start().to_owned()))
        })
}

/// The draft greeting's project name: before the first message, it opens
/// the composer's menu of that computer's projects.
fn draft_project(draft: &RemoteNewThread, name: &str, movable: bool) -> El {
    div()
        .min_w_0()
        .flex_row()
        .items_center()
        .gap(4.)
        .px(4.)
        .py(2.)
        .rounded(6.)
        .medium()
        .text_color("text")
        .tooltip({
            // The "No project" group isn't a folder: no path to show.
            let place = if hal_sdk::remote::is_no_project(&draft.path) {
                "A chat with no project, in a folder of its own"
            } else {
                draft.path.as_str()
            };
            if movable {
                format!("{place}\nStart this thread in another project")
            } else {
                place.to_owned()
            }
        })
        .child(div().min_w_0().truncate().child(name.to_owned()))
        .when(movable, |d| {
            d.hover(|s| s.bg("surface-hover"))
                .on_click(format!("project-menu:{}", draft.id))
                .child(icon("chevron-down").size(12.).text_color("text-faint"))
        })
}

/// Centered greeting for a new remote thread draft, showing which computer and
/// project it will start on. Before its first message the project opens the
/// composer's menu of that computer's projects, and `worktree` (a git
/// project's chip) its worktree menu.
pub fn draft_greeting(
    draft: &RemoteNewThread,
    server: Option<&RemoteServer>,
    unknown: bool,
    project_name: &str,
    worktree: Option<El>,
) -> El {
    // As the composer's menus: until its first message goes.
    let movable = draft.thread.is_none() && host::remote_sends(&draft.id).is_empty();
    let srv_name = (server.and_then(|s| hal_sdk::remote::display_name(&s.id)))
        .unwrap_or_else(|| "another computer".to_owned());
    let dot = server.map_or("text-faint", |s| hal_sdk::remote::state_dot(s, unknown));
    let state_tip = server.map_or("Offline", |s| hal_sdk::remote::state_label(s, unknown));
    let notice = draft_notice(&srv_name, server, unknown);
    let no_project = hal_sdk::remote::is_no_project(&draft.path);
    div()
        .w_full()
        .min_w_0()
        .relative()
        .flex_col()
        .items_center()
        .gap(8.)
        .child(crate::aura())
        .child(icon("halicarnassus").size(88.))
        .child(div().text_xl().semibold().text_color("text").child("Let's build"))
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap(5.)
                .text_sm()
                .text_color("text-muted")
                // As a local chat's greeting: "No project", not "Working in".
                .when(!no_project, |d| d.child("Working in"))
                .child(draft_project(draft, project_name, movable))
                .child("on")
                .child(
                    div()
                        .min_w_0()
                        .flex_row()
                        .items_center()
                        .gap(5.)
                        .px(7.)
                        .py(2.)
                        .rounded(6.)
                        .bg("surface")
                        .border_1()
                        .border_color("border")
                        .text_xs()
                        .text_color("text")
                        .tooltip(format!("{srv_name} · {state_tip}"))
                        .child(icon("cpu").size(12.).flex_none().text_color("text-faint"))
                        .child(computer_name_label(&srv_name, server.map(|s| s.name.as_str())))
                        .child(div().flex_none().size(6.).rounded_full().bg(dot)),
                )
                // The dot wraps with the chip, never alone.
                .when_some(worktree.filter(|_| movable), |d, chip| {
                    d.child(
                        div()
                            .flex_row()
                            .items_center()
                            .child(div().px(2.).text_color("text-faint").child("·"))
                            .child(chip),
                    )
                }),
        )
        .when(!draft.path.is_empty() && !no_project, |d| {
            d.child(
                div()
                    .w_full()
                    .max_w(460.)
                    .text_center()
                    .truncate()
                    .mono()
                    .text_xs()
                    .text_color("text-faint")
                    .child(draft.path.clone()),
            )
        })
        .when_some(notice, |d, (msg, fg, bg, show_settings)| {
            let border = match fg {
                "danger" => faded("danger", 0.35),
                "warning" => faded("warning", 0.35),
                _ => Color::from("border"),
            };
            d.child(
                div()
                    .mt(4.)
                    .w_full()
                    .min_w_0()
                    .max_w(460.)
                    .flex_col()
                    .gap(8.)
                    .px(10.)
                    .py(6.)
                    .rounded(8.)
                    .border_1()
                    .border_color(border)
                    .bg(bg)
                    .text_xs()
                    .child(
                        div()
                            .flex_row()
                            .items_center()
                            .gap(8.)
                            .child(icon("alert").size(12.).flex_none().text_color(fg))
                            .child(div().flex_1().min_w_0().text_color("text-muted").child(msg)),
                    )
                    .when(show_settings, |d| {
                        d.child(
                            div()
                                .self_end()
                                .px(6.)
                                .py(2.)
                                .rounded(5.)
                                .medium()
                                .text_color("accent")
                                .hover(|s| s.bg("surface-hover"))
                                .cursor_pointer()
                                .on_click("open-computers")
                                .child("Settings → Remote"),
                        )
                    }),
            )
        })
}

/// Loading or error indicator inside an expanded remote tool item while its
/// full input/output/substeps are fetched on demand.
pub fn detail_status(slot: &str, detail: &RemoteDetail) -> Option<El> {
    if detail.loading {
        return Some(
            div()
                .id(format!("detail-loading-{slot}"))
                .flex_row()
                .items_center()
                .gap(8.)
                .px(10.)
                .py(6.)
                .rounded(6.)
                .bg("surface")
                .border_1()
                .border_color("border")
                .text_xs()
                .text_color("text-muted")
                .child(spinner())
                .child("Loading full details…"),
        );
    }
    let err = detail.error.as_deref().map(str::trim).filter(|e| !e.is_empty())?;
    Some(
        div()
            .id(format!("detail-error-{slot}"))
            .flex_row()
            .items_center()
            .gap(8.)
            .px(10.)
            .py(6.)
            .rounded(6.)
            .bg("danger-soft")
            .border_1()
            .border_color(faded("danger", 0.35))
            .text_xs()
            .child(icon("alert").size(12.).flex_none().text_color("danger"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color("text")
                    .child(format!("Couldn't load full details: {err}")),
            )
            .child(
                div()
                    .flex_none()
                    .px(6.)
                    .py(2.)
                    .rounded(5.)
                    .medium()
                    .text_color("text-muted")
                    .hover(|s| s.bg("surface-hover").text_color("text"))
                    .cursor_pointer()
                    .on_click(action("retry-detail", slot))
                    .child("Retry"),
            ),
    )
}

/// Note shown at the bottom of an expanded remote tool item when the server
/// capped the transferred detail at its size limit (8 MiB).
pub fn detail_truncated_note(detail: &RemoteDetail) -> Option<El> {
    if detail.loading || !detail.truncated {
        return None;
    }
    Some(
        div()
            .flex_row()
            .items_center()
            .gap(6.)
            .px(10.)
            .py(5.)
            .rounded(6.)
            .bg("surface")
            .border_1()
            .border_color("border")
            .text_xs()
            .text_color("text-faint")
            .child(icon("info").size(12.).flex_none())
            .child("Truncated — output exceeds the remote transfer limit."),
    )
}

/// Whether `thread`'s transcript list currently includes a leading
/// "Load earlier messages" row at index 0. Single source of truth shared by
/// `transcript`, `restore_earlier_anchor`, and `reveal`.
pub fn has_earlier_row(thread: &str, ts: Option<&RemoteTranscriptState>) -> bool {
    hal_sdk::is_remote(thread)
        && hal_sdk::remote::supports(thread, "load-earlier")
        && ts.is_some_and(|t| t.earlier > 0 || t.loading_earlier)
}

/// Pending scroll anchor recorded when the user clicks "Load earlier messages".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EarlierAnchor {
    pub item_id: u64,
    pub saw_loading: bool,
}

/// Outcome of advancing a pending [`EarlierAnchor`] on `ThreadItemsChanged`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnchorStep {
    /// Still waiting for earlier items (keep the updated anchor).
    Keep(EarlierAnchor),
    /// Earlier items arrived: scroll the list to this row and clear the anchor.
    ScrollTo(usize),
    /// Request finished without prepending, failed, or the thread is no longer
    /// present/live: drop the anchor so nothing stays behind.
    Clear,
}

/// Advance `anchor` against the latest transcript items and remote state.
pub fn step_anchor(
    mut anchor: EarlierAnchor,
    items: &[ItemKey],
    rows: &[Row],
    ts: Option<&RemoteTranscriptState>,
    presence: Existence,
    has_earlier: bool,
) -> AnchorStep {
    if let Some(target_row) = anchor_row(items, rows, anchor.item_id, has_earlier) {
        return AnchorStep::ScrollTo(target_row);
    }
    if presence != Existence::Present || !items.iter().any(|k| k.id == anchor.item_id) {
        return AnchorStep::Clear;
    }
    let Some(ts) = ts else { return AnchorStep::Clear };
    if !ts.live {
        return AnchorStep::Clear;
    }
    if ts.loading_earlier {
        anchor.saw_loading = true;
        return AnchorStep::Keep(anchor);
    }
    if !anchor.saw_loading && ts.error.is_none() && ts.earlier > 0 {
        // Asked, but a live stream update arrived before the loading patch.
        return AnchorStep::Keep(anchor);
    }
    // Loading finished without prepending, errored, or no earlier items left.
    AnchorStep::Clear
}

/// Key for the virtual list's top "Load earlier messages" row when a remote
/// transcript has earlier items or is currently loading them.
pub fn earlier_row_key(
    thread: &str,
    ts: &RemoteTranscriptState,
    presence: Existence,
) -> Option<String> {
    if ts.earlier == 0 && !ts.loading_earlier {
        return None;
    }
    let can_load = ts.live && presence == Existence::Present && !ts.loading_earlier;
    Some(format!(
        "{thread}|earlier:{}:{}:{}",
        ts.earlier,
        u8::from(ts.loading_earlier),
        u8::from(can_load)
    ))
}

/// Parse the suffix after `<thread>|` produced by [`earlier_row_key`].
pub fn parse_earlier_key(rest: &str) -> Option<(u64, bool, bool)> {
    let mut parts = rest.strip_prefix("earlier:")?.split(':');
    let earlier: u64 = parts.next()?.parse().ok()?;
    let loading = parts.next()? == "1";
    let can_load = parts.next()? == "1";
    Some((earlier, loading, can_load))
}

/// Render the top "Load earlier messages" row inside the transcript list.
pub fn earlier_row(thread: &str, earlier: u64, loading: bool, can_load: bool) -> El {
    let inner = if loading {
        div()
            .flex_row()
            .items_center()
            .gap(8.)
            .px(12.)
            .py(6.)
            .rounded(8.)
            .bg("surface")
            .border_1()
            .border_color("border")
            .text_xs()
            .text_color("text-muted")
            .child(spinner())
            .child("Loading earlier messages…")
    } else if can_load {
        div()
            .id(format!("load-earlier-{thread}"))
            .flex_row()
            .items_center()
            .gap(6.)
            .px(12.)
            .py(6.)
            .rounded(8.)
            .bg("surface")
            .border_1()
            .border_color("border")
            .text_xs()
            .medium()
            .text_color("text-muted")
            .hover(|s| s.bg("surface-hover").text_color("text").border_color("border-strong"))
            .cursor_pointer()
            .on_click(action("load-earlier", thread))
            .child(icon("arrow-up").size(12.).text_color("text-faint"))
            .child(format!("Load earlier messages ({earlier} more)"))
    } else {
        let s = if earlier == 1 { "" } else { "s" };
        div()
            .px(12.)
            .py(6.)
            .text_xs()
            .text_color("text-faint")
            .child(format!("{earlier} earlier message{s} (available when connected)"))
    };
    div().w_full().flex_row().justify_center().px(24.).pt(12.).pb(8.).child(inner)
}

/// Find the row index to scroll to after `load_earlier` prepended items before
/// `anchor_id`. Returns `None` if nothing was prepended before `anchor_id` yet.
pub fn anchor_row(
    items: &[ItemKey],
    rows: &[Row],
    anchor_id: u64,
    has_earlier_row: bool,
) -> Option<usize> {
    if items.first().is_none_or(|first| first.id == anchor_id) {
        return None;
    }
    let at = items.iter().position(|k| k.id == anchor_id)?;
    let row = rows.iter().position(|row| match row {
        Row::Item(ix) => *ix == at,
        Row::Header { group, .. } => group.items.contains(&at),
    })?;
    Some(row + usize::from(has_earlier_row))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_generated_computer_suffix_gets_its_own_label() {
        let labels = |display, raw| {
            computer_name_label(display, Some(raw))
                .into_nodes()
                .into_iter()
                .filter_map(|node| match node.kind {
                    NodeKind::Text(text) => Some(text.content),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(labels("Build box (…123abc)", " Build box "), ["Build box", "(…123abc)"]);
        assert_eq!(labels("Build box (…123abc)", "Build box (…123abc)"), ["Build box (…123abc)"]);
    }

    fn srv(state: RemoteServerState, synced: bool) -> RemoteServer {
        RemoteServer {
            id: "0123456789abcdef".into(),
            name: "Build box".into(),
            initials: None,
            state,
            synced,
        }
    }

    fn ts(earlier: u64, loading_earlier: bool, error: Option<&str>) -> RemoteTranscriptState {
        RemoteTranscriptState {
            live: true,
            loaded: true,
            earlier,
            loading_earlier,
            error: error.map(str::to_owned),
        }
    }

    #[test]
    fn classifies_remote_banners() {
        let online = srv(RemoteServerState::Connected, true);
        let offline = srv(RemoteServerState::Offline, false);
        let unpaired = srv(RemoteServerState::Unpaired, false);

        assert_eq!(
            classify_banner(Existence::Present, Some(&online), false, Some(&ts(0, false, None))),
            None
        );
        assert_eq!(
            classify_banner(
                Existence::Present,
                Some(&online),
                false,
                Some(&ts(0, false, Some("timed out")))
            ),
            Some(BannerKind::Error("timed out".into()))
        );
        assert_eq!(
            classify_banner(Existence::Offline, Some(&offline), false, None),
            Some(BannerKind::Offline)
        );
        assert_eq!(
            classify_banner(Existence::Offline, Some(&offline), true, None),
            Some(BannerKind::NotRecognised)
        );
        assert_eq!(
            classify_banner(Existence::Offline, Some(&unpaired), false, None),
            Some(BannerKind::Unpaired)
        );
        assert_eq!(
            classify_banner(Existence::PendingSync, Some(&online), false, None),
            Some(BannerKind::PendingSync)
        );
        assert_eq!(
            classify_banner(Existence::Removed, Some(&online), false, None),
            Some(BannerKind::Removed)
        );
        assert_eq!(
            classify_banner(Existence::Forgotten, None, false, None),
            Some(BannerKind::Forgotten)
        );
    }

    #[test]
    fn earlier_key_roundtrips_and_reflects_connectivity() {
        let t = "remote:0123456789abcdef:t1";
        let key = earlier_row_key(t, &ts(42, false, None), Existence::Present).unwrap();
        let (_, rest) = key.split_once('|').unwrap();
        assert_eq!(parse_earlier_key(rest), Some((42, false, true)));

        let offline_key = earlier_row_key(t, &ts(42, false, None), Existence::Offline).unwrap();
        let (_, rest) = offline_key.split_once('|').unwrap();
        assert_eq!(parse_earlier_key(rest), Some((42, false, false)));

        assert_eq!(earlier_row_key(t, &ts(0, false, None), Existence::Present), None);
    }

    #[test]
    fn anchor_row_tracks_prepended_items_with_and_without_earlier_row() {
        let items: Vec<ItemKey> = (10..15).map(|id| ItemKey { id, rev: 1 }).collect();
        let rows: Vec<Row> = (0..5).map(Row::Item).collect();
        // Anchor is still first: nothing prepended yet.
        assert_eq!(anchor_row(&items, &rows, 10, true), None);
        // Anchor moved to index 3 (items 10, 11, 12 prepended before 13).
        assert_eq!(anchor_row(&items, &rows, 13, true), Some(4));
        assert_eq!(anchor_row(&items, &rows, 13, false), Some(3));
    }

    #[test]
    fn step_anchor_handles_streaming_before_loading_and_clears_on_finish_or_failure() {
        let initial: Vec<ItemKey> = (10..13).map(|id| ItemKey { id, rev: 1 }).collect();
        let initial_rows: Vec<Row> = (0..3).map(Row::Item).collect();
        let anchor = EarlierAnchor { item_id: 10, saw_loading: false };

        // Live stream update arrives before loading starts: keep waiting.
        let idle = ts(20, false, None);
        assert_eq!(
            step_anchor(anchor, &initial, &initial_rows, Some(&idle), Existence::Present, true),
            AnchorStep::Keep(anchor)
        );

        // Loading starts: keep anchor and mark saw_loading.
        let loading = ts(20, true, None);
        let kept =
            step_anchor(anchor, &initial, &initial_rows, Some(&loading), Existence::Present, true);
        let loaded_anchor = EarlierAnchor { item_id: 10, saw_loading: true };
        assert_eq!(kept, AnchorStep::Keep(loaded_anchor));

        // Loading finished without prepending (saw_loading == true, loading_earlier == false): clears!
        assert_eq!(
            step_anchor(
                loaded_anchor,
                &initial,
                &initial_rows,
                Some(&idle),
                Existence::Present,
                true,
            ),
            AnchorStep::Clear
        );

        // Not live (unsubscribed) or errored or offline: clears!
        let not_live = RemoteTranscriptState { live: false, ..idle };
        assert_eq!(
            step_anchor(anchor, &initial, &initial_rows, Some(&not_live), Existence::Present, true),
            AnchorStep::Clear
        );
        assert_eq!(
            step_anchor(
                anchor,
                &initial,
                &initial_rows,
                Some(&ts(20, false, Some("failed"))),
                Existence::Present,
                true,
            ),
            AnchorStep::Clear
        );
        assert_eq!(
            step_anchor(
                loaded_anchor,
                &initial,
                &initial_rows,
                Some(&loading),
                Existence::Offline,
                true,
            ),
            AnchorStep::Clear
        );

        // Earlier items prepended: scrolls to anchor row.
        let prepended: Vec<ItemKey> = (7..13).map(|id| ItemKey { id, rev: 1 }).collect();
        let prepended_rows: Vec<Row> = (0..6).map(Row::Item).collect();
        assert_eq!(
            step_anchor(
                loaded_anchor,
                &prepended,
                &prepended_rows,
                Some(&ts(17, false, None)),
                Existence::Present,
                true,
            ),
            AnchorStep::ScrollTo(4)
        );
    }

    #[test]
    fn draft_notice_covers_connected_offline_unknown_and_unpaired() {
        let online = srv(RemoteServerState::Connected, true);
        let offline = srv(RemoteServerState::Offline, false);
        let unpaired = srv(RemoteServerState::Unpaired, false);

        assert!(draft_notice("Build box", Some(&online), false).is_none());
        let (msg, _, _, settings) = draft_notice("Build box", Some(&offline), false).unwrap();
        assert!(msg.contains("offline"));
        assert!(!settings);
        let (msg, fg, _, settings) = draft_notice("Build box", Some(&offline), true).unwrap();
        assert!(msg.contains("recognised"));
        assert_eq!(fg, "warning");
        assert!(settings);
        let (_, fg, _, settings) = draft_notice("Build box", Some(&unpaired), false).unwrap();
        assert_eq!(fg, "danger");
        assert!(settings);
    }

    #[test]
    fn detail_indicators_cover_loading_error_and_truncated() {
        let slot = "remote:s:t|5";
        let loading = RemoteDetail { loading: true, error: None, truncated: false };
        assert!(detail_status(slot, &loading).is_some());
        assert!(detail_truncated_note(&loading).is_none());

        let failed =
            RemoteDetail { loading: false, error: Some("timed out".into()), truncated: false };
        assert!(detail_status(slot, &failed).is_some());
        assert!(detail_truncated_note(&failed).is_none());

        let truncated = RemoteDetail { loading: false, error: None, truncated: true };
        assert!(detail_status(slot, &truncated).is_none());
        assert!(detail_truncated_note(&truncated).is_some());

        let clean = RemoteDetail { loading: false, error: None, truncated: false };
        assert!(detail_status(slot, &clean).is_none());
        assert!(detail_truncated_note(&clean).is_none());
    }
}
