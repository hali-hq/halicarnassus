//! Remote conversation helpers: server lookup, header badge, draft greeting,
//! offline/pending-sync/error states, lazy tool detail indicators, and
//! loading earlier items as the user scrolls back.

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
pub fn status_banner(server_name: &str, kind: &BannerKind, max_w: f32) -> El {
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
            .max_w(max_w)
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

/// The transcript's top row while earlier items can't load (its computer is
/// offline, or the thread isn't followed): how many there are. While they
/// can load, there's no row: they load as the user nears the top
/// ([`near_top`]), with [`loading_earlier`] over the list meanwhile, so
/// rows only ever go in above the first one and the view stays put.
const EARLIER: &str = "earlier:";

/// Whether the transcript is followed and its computer is here, so earlier
/// items can be asked for.
fn connected(ts: &RemoteTranscriptState, presence: Existence) -> bool {
    ts.live && presence == Existence::Present
}

/// Whether a page of earlier items can be asked for now: connected, more to
/// read, none on its way, and no error since it (re)opened (a failing
/// request isn't asked again on every scroll).
pub fn can_load_earlier(ts: &RemoteTranscriptState, presence: Existence) -> bool {
    connected(ts, presence) && ts.earlier > 0 && !ts.loading_earlier && ts.error.is_none()
}

/// Whether the earlier row shows: there are earlier items, and they can't
/// be asked for now.
fn shows_earlier_row(ts: &RemoteTranscriptState, presence: Existence) -> bool {
    ts.earlier > 0 && !connected(ts, presence)
}

/// Whether `thread`'s transcript list starts with the earlier row: the
/// single source of truth for `transcript` and `reveal`.
pub fn has_earlier_row(
    thread: &str,
    ts: Option<&RemoteTranscriptState>,
    presence: Existence,
) -> bool {
    hal_sdk::is_remote(thread)
        && hal_sdk::remote::supports(thread, "load-earlier")
        && ts.is_some_and(|ts| shows_earlier_row(ts, presence))
}

/// Key for the earlier row, if the transcript shows one (see [`EARLIER`]).
pub fn earlier_row_key(
    thread: &str,
    ts: Option<&RemoteTranscriptState>,
    presence: Existence,
) -> Option<String> {
    let ts = ts.filter(|_| has_earlier_row(thread, ts, presence))?;
    Some(format!("{thread}|{EARLIER}{}", ts.earlier))
}

/// How many earlier items the row keyed `rest` (after `<thread>|`) says
/// there are, if it's the earlier row.
pub fn parse_earlier_key(rest: &str) -> Option<u64> {
    rest.strip_prefix(EARLIER)?.parse().ok()
}

/// The earlier row: how many earlier messages wait for the connection.
pub fn earlier_row(earlier: u64) -> El {
    let s = if earlier == 1 { "" } else { "s" };
    div().w_full().flex_row().justify_center().px(24.).pt(12.).pb(8.).child(
        div()
            .px(12.)
            .py(6.)
            .text_xs()
            .text_color("text-faint")
            .child(format!("{earlier} earlier message{s} (available when connected)")),
    )
}

/// Laid over the top of a remote transcript while earlier items load. It
/// takes no events, so the wheel reaches the list under it.
pub fn loading_earlier() -> El {
    div().absolute().top(8.).left(0.).right(0.).flex_row().justify_center().child(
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
            .child("Loading earlier messages…"),
    )
}

/// How near the first row held the lowest row on screen comes before
/// earlier items load: about two screens of rows, so they're there before
/// the user scrolls to them.
pub const PRELOAD_ROWS: usize = 60;

/// Whether the lowest row on screen, keyed `key` (after `<thread>|`), is
/// within [`PRELOAD_ROWS`] of the first row: time to load earlier items.
/// A row it can't place (the rows changed since) says no.
pub fn near_top(key: &str, rows: &[Row], items: &[ItemKey]) -> bool {
    if key.starts_with(EARLIER) {
        return true;
    }
    let Some(through) = crate::unread::read_through(key, rows, items, None) else {
        return false;
    };
    let Some(at) = items.iter().position(|k| k.id == through) else { return false };
    rows.iter()
        .position(|row| match row {
            Row::Item(ix) => *ix == at,
            Row::Header { group, .. } => group.items.contains(&at),
            Row::Turn { turn, folded } => *folded && turn.items.contains(&at),
            Row::Earlier { .. } => false,
        })
        .is_some_and(|row| row < PRELOAD_ROWS)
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
    fn earlier_items_load_only_while_connected_with_more_and_no_error() {
        assert!(can_load_earlier(&ts(42, false, None), Existence::Present));
        // Offline, or not followed: the earlier row says how many wait.
        assert!(!can_load_earlier(&ts(42, false, None), Existence::Offline));
        let not_live = RemoteTranscriptState { live: false, ..ts(42, false, None) };
        assert!(!can_load_earlier(&not_live, Existence::Present));
        // A page on its way, nothing more, or a failed request.
        assert!(!can_load_earlier(&ts(42, true, None), Existence::Present));
        assert!(!can_load_earlier(&ts(0, false, None), Existence::Present));
        assert!(!can_load_earlier(&ts(42, false, Some("gap")), Existence::Present));
    }

    #[test]
    fn the_earlier_row_shows_only_while_earlier_items_cant_load() {
        // Connected: no row, they load as the user scrolls.
        assert!(!shows_earlier_row(&ts(42, false, None), Existence::Present));
        assert!(!shows_earlier_row(&ts(42, true, None), Existence::Present));
        // Offline, or not followed: the row says how many wait.
        assert!(shows_earlier_row(&ts(42, false, None), Existence::Offline));
        let not_live = RemoteTranscriptState { live: false, ..ts(7, false, None) };
        assert!(shows_earlier_row(&not_live, Existence::Present));
        // Nothing earlier: no row.
        assert!(!shows_earlier_row(&ts(0, false, None), Existence::Offline));
        // Its key says how many.
        assert_eq!(parse_earlier_key(&format!("{EARLIER}42")), Some(42));
        assert_eq!(parse_earlier_key("15@1"), None);
    }

    /// Thirteen turns of eight items are 21 rows in quiet mode: whatever
    /// the lowest one on screen is, the top is near.
    #[test]
    fn earlier_items_load_past_a_page_of_quiet_mode_lines() {
        use crate::quiet;
        let items: Vec<ItemKey> = (100..204).map(|id| ItemKey { id, rev: 1 }).collect();
        let all: Vec<Row> = (0..items.len()).map(Row::Item).collect();
        assert!(!near_top(crate::unread::END, &all, &items));
        let turns = (0..13).map(|turn| quiet::Turn {
            items: turn * 8..(turn + 1) * 8,
            prompt: Some(turn * 8),
            calls: 0,
            failed: false,
            waiting: false,
        });
        let line =
            quiet::TurnLine::new(&turns.clone().nth(3).expect("thirteen turns"), true, &items)
                .key();
        let rows = quiet::rows(all, turns, 96, |_| false);
        assert_eq!(rows.len(), 12 + 1 + 8);
        let earlier = quiet::earlier_key(items[95].id, 12);
        for key in [crate::unread::END, "200@1", &line, &earlier] {
            assert!(near_top(key, &rows, &items), "{key}");
        }
    }

    #[test]
    fn earlier_items_load_once_the_lowest_row_on_screen_nears_the_top() {
        let items: Vec<ItemKey> = (100..300).map(|id| ItemKey { id, rev: 1 }).collect();
        let rows: Vec<Row> = (0..items.len()).map(Row::Item).collect();
        // At the end of a long transcript: not yet.
        assert!(!near_top(crate::unread::END, &rows, &items));
        assert!(!near_top("200@1", &rows, &items));
        // Within PRELOAD_ROWS of the first row: now.
        assert!(near_top(&format!("{}@1", 100 + PRELOAD_ROWS - 1), &rows, &items));
        assert!(!near_top(&format!("{}@1", 100 + PRELOAD_ROWS), &rows, &items));
        // The earlier row itself on screen.
        assert!(near_top("earlier:5", &rows, &items));
        // A short transcript: its end is near the top already.
        assert!(near_top(crate::unread::END, &rows[..20], &items[..20]));
        // A row that's gone (the rows changed): no.
        assert!(!near_top("999@1", &rows, &items));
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
