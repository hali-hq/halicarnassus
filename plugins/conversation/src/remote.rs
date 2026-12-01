//! Read-only remote conversation helpers: server lookup, header badge,
//! offline/pending-sync/error states, "Load earlier" row and scroll anchor.

use hal_sdk::host::{Existence, RemoteServer, RemoteServerState, RemoteTranscriptState};
use hal_sdk::*;

use crate::groups::Row;

/// Display name of `thread`'s server, or a neutral fallback.
pub fn server_name(thread: &str) -> String {
    hal_sdk::remote::server_of(thread).map_or_else(|| "another computer".to_owned(), |s| s.name)
}

/// Compact server badge shown in the pane header beside the thread's title.
pub fn header_badge(server: &RemoteServer, unknown: bool) -> El {
    let dot = hal_sdk::remote::state_dot(server, unknown);
    let state_tip = hal_sdk::remote::state_label(server, unknown);
    div()
        .flex_none()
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
        .text_color("text-muted")
        .tooltip(format!("On {} · {state_tip}", server.name))
        .child(icon("cpu").size(11.).flex_none().text_color("text-faint"))
        .child(div().max_w(140.).truncate().child(server.name.clone()))
        .child(div().flex_none().size(5.).rounded_full().bg(dot))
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
            "This computer was forgotten.".to_owned(),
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
                        .child("Settings → Computers"),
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
            "Pair this computer again in Settings → Computers to view its threads.".to_owned(),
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
            "Pair again in Settings → Computers to load this thread.".to_owned(),
            true,
        ),
        Some(BannerKind::Unpaired) => (
            false,
            "cpu",
            format!("{server_name} needs pairing"),
            "Pair again in Settings → Computers to load this thread.".to_owned(),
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
            d.child(
                div().mt(4.).child(button("Open Settings → Computers").on_click("open-computers")),
            )
        })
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

    fn srv(state: RemoteServerState, synced: bool) -> RemoteServer {
        RemoteServer { id: "0123456789abcdef".into(), name: "Build box".into(), state, synced }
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
}
