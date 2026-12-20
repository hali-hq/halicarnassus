//! Remote thread and draft helpers for the composer: pending/failed/unconfirmed
//! sends UI, in-memory image recovery for failed sends (never persisted to
//! disk), remote model resolution, and remote placeholders.

use std::collections::HashMap;

use hal_sdk::host::{RemoteSend, RemoteSendState, RemoteServerState};
use hal_sdk::*;

use crate::Att;

/// In-memory record of images attached to a remote send, kept only while that
/// send is live so clicking "Edit" on a failed send puts both its text and its
/// images back into the composer. Never persisted.
#[derive(Clone, Debug)]
struct SentImages {
    text: String,
    queue: bool,
    images: Vec<Att>,
    /// Matched to a [`RemoteSend::id`] once observed in `host::remote_sends`:
    /// it stays through retries, whatever op the send goes under.
    send_id: Option<String>,
}

impl SentImages {
    /// Whether `send` carries this payload. A new thread's first message is
    /// never queued, whatever key sent it.
    fn matches(&self, send: &RemoteSend) -> bool {
        u32::try_from(self.images.len()).unwrap_or(u32::MAX) == send.images
            && self.text == send.text
            && (self.queue == send.queue || send.new_thread)
    }
}

/// Per-thread in-memory tracker of images attached to outgoing remote sends.
#[derive(Default)]
pub(crate) struct SentImageCache {
    by_thread: HashMap<String, Vec<SentImages>>,
}

impl SentImageCache {
    /// Remember `images` for a message just submitted to remote `thread`.
    pub(crate) fn record(&mut self, thread: &str, text: String, queue: bool, images: Vec<Att>) {
        if images.is_empty() {
            return;
        }
        self.by_thread.entry(thread.to_owned()).or_default().push(SentImages {
            text,
            queue,
            images,
            send_id: None,
        });
    }

    /// Reconcile recorded sends against the host's current `sends` for `thread`:
    /// bind unmatched entries in FIFO order and drop entries whose send finished
    /// or was cancelled/dismissed.
    pub(crate) fn sync(&mut self, thread: &str, sends: &[RemoteSend]) {
        let Some(entries) = self.by_thread.get_mut(thread) else { return };
        // An entry bound to a send that's gone: it finished or was
        // dismissed, and the entry goes.
        entries.retain(|e| e.send_id.as_ref().is_none_or(|id| sends.iter().any(|s| s.id == *id)));
        // Bind unmatched entries to unbound sends with matching payload in FIFO order.
        let mut bound_ids: Vec<String> = entries.iter().filter_map(|e| e.send_id.clone()).collect();
        for entry in entries.iter_mut() {
            if entry.send_id.is_some() {
                continue;
            }
            if let Some(found) =
                sends.iter().find(|s| entry.matches(s) && !bound_ids.contains(&s.id))
            {
                entry.send_id = Some(found.id.clone());
                bound_ids.push(found.id.clone());
            }
        }
        if sends.is_empty() {
            // If all sends already completed before a render saw them, drop stale
            // unbound entries too.
            entries.clear();
        }
        if entries.is_empty() {
            self.by_thread.remove(thread);
        }
    }

    /// Remove and return the images remembered for `send` (by `send.id`, or
    /// first matching unbound entry).
    pub(crate) fn take_for(&mut self, thread: &str, send: &RemoteSend) -> Vec<Att> {
        let Some(entries) = self.by_thread.get_mut(thread) else { return Vec::new() };
        let ix = entries
            .iter()
            .position(|e| e.send_id.as_deref() == Some(send.id.as_str()))
            .or_else(|| entries.iter().position(|e| e.send_id.is_none() && e.matches(send)));
        let images = ix.map(|i| entries.remove(i).images).unwrap_or_default();
        if entries.is_empty() {
            self.by_thread.remove(thread);
        }
        images
    }

    pub(crate) fn remove_thread(&mut self, thread: &str) {
        self.by_thread.remove(thread);
    }
}

/// Display name of `thread`'s server (told apart from a look-alike by the
/// end of its id), or a neutral fallback.
pub(crate) fn server_name(thread: &str) -> String {
    (hal_sdk::remote::server_id(thread).and_then(hal_sdk::remote::display_name))
        .unwrap_or_else(|| "another computer".to_owned())
}

/// Whether `thread`'s server is connected; for a new thread's draft, also
/// synced on this connection, since its first message waits for the
/// computer's project list.
pub(crate) fn server_connected(thread: &str) -> bool {
    hal_sdk::remote::server_of(thread).is_some_and(|s| {
        s.state == RemoteServerState::Connected && (s.synced || !hal_sdk::remote::is_draft(thread))
    })
}

/// Placeholder text for the composer input. Another computer's thread
/// names it, and the `@`, `/` and `$` hint follows when that computer is
/// connected and offers them, and the line has `room` (px) for both: it
/// never wraps the empty card.
pub(crate) fn placeholder(
    thread: &str,
    supports_files: bool,
    supports_commands: bool,
    room: f32,
) -> String {
    let lists = supports_files && supports_commands;
    if !hal_sdk::is_remote(thread) && lists {
        return crate::PLACEHOLDER.to_owned();
    }
    match remote_place(thread) {
        Some(place) if lists && server_connected(thread) => {
            let both = format!("{place} · {}", crate::PLACEHOLDER);
            if fits(&both, room) { both } else { place }
        }
        Some(place) => place,
        None => "Write a message…".to_owned(),
    }
}

/// Whether `line` fits on one line `room` px wide, at the input's text
/// size (an average letter, with some to spare).
pub(crate) fn fits(line: &str, room: f32) -> bool {
    line.chars().count() as f32 * 7.5 <= room
}

/// "Message app on Ada's MacBook Pro…" for another computer's thread.
fn remote_place(thread: &str) -> Option<String> {
    if hal_sdk::remote::is_draft(thread)
        && let Some(draft) = host::remote_draft(thread)
    {
        // B's name for it, with its path when another of B's reads the same.
        let projects = (hal_sdk::remote::server_id(thread).and_then(host::remote_threads))
            .map(|s| s.projects)
            .unwrap_or_default();
        let project = hal_sdk::remote::project_label(&projects, &draft.path);
        let mut server = server_name(thread);
        // Its first message waits until the computer is back.
        if hal_sdk::remote::server_of(thread)
            .is_some_and(|s| s.state != RemoteServerState::Connected)
        {
            server.push_str(" (offline)");
        }
        // A chat with no project there has no project to name.
        if !project.is_empty() && !hal_sdk::remote::is_no_project(&draft.path) {
            return Some(format!("Message {project} on {server}…"));
        }
        return Some(format!("Message {server}…"));
    }
    hal_sdk::is_remote(thread).then(|| format!("Message {}…", server_name(thread)))
}

/// Plain text preview of a [`RemoteSend`].
pub(crate) fn send_preview(send: &RemoteSend) -> String {
    let first_line = send.text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    let base = if !first_line.is_empty() {
        if send.images > 0 {
            format!(
                "{first_line}  (+{} image{})",
                send.images,
                if send.images == 1 { "" } else { "s" }
            )
        } else {
            first_line.to_owned()
        }
    } else if send.images > 0 {
        if send.images == 1 { "1 image".to_owned() } else { format!("{} images", send.images) }
    } else {
        "Message".to_owned()
    };
    if send.queue { format!("Queued · {base}") } else { base }
}

/// Status description for a [`RemoteSend`].
pub(crate) fn send_status_text(
    send: &RemoteSend,
    server_name: &str,
    connected: bool,
) -> (String, Option<String>) {
    match send.state {
        RemoteSendState::Waiting => {
            let label = if !connected && send.new_thread {
                // Offline, or not synced yet on this connection.
                format!("Waiting for {server_name}…")
            } else if !connected {
                format!("Waiting for {server_name} to reconnect")
            } else if send.new_thread {
                format!("Waiting to start thread on {server_name}")
            } else {
                "Waiting to send".to_owned()
            };
            (label, Some("Held while waiting — can be cancelled until it sends.".into()))
        }
        RemoteSendState::Uploading => {
            let label = if send.images == 1 {
                "Uploading image…".to_owned()
            } else {
                format!("Uploading {} images…", send.images)
            };
            (label, Some("Uploading attachments — can still be cancelled.".into()))
        }
        RemoteSendState::Sent => {
            let label = if send.new_thread {
                format!("Starting thread on {server_name}…")
            } else {
                format!("Sending to {server_name}…")
            };
            (
                label,
                Some(format!(
                    "Already sent to {server_name} — can't be cancelled. If disconnected, it \
                     retries safely without duplicating."
                )),
            )
        }
        RemoteSendState::Failed => {
            let detail = send
                .error
                .as_deref()
                .map(str::trim)
                .filter(|e| !e.is_empty())
                .unwrap_or("Couldn't send");
            (detail.to_owned(), None)
        }
        RemoteSendState::Unconfirmed => {
            let label = "Sent, unconfirmed — check the thread before retrying".to_owned();
            let tip =
                send.error.as_deref().map(str::trim).filter(|e| !e.is_empty()).map(str::to_owned);
            (label, tip)
        }
    }
}

/// Whether `send` can still be cancelled (only before first transmission).
pub(crate) fn can_cancel(send: &RemoteSend) -> bool {
    matches!(send.state, RemoteSendState::Waiting | RemoteSendState::Uploading)
}

/// Strip rendered above the composer card showing outgoing, held, unconfirmed
/// and failed sends to a remote thread or draft.
pub(crate) fn sends_view(
    thread: &str,
    sends: &[RemoteSend],
    server_name: &str,
    connected: bool,
) -> El {
    let small = |label: &str, act: String, tip: &str| {
        div()
            .flex_none()
            .px(7.)
            .py(2.)
            .rounded(5.)
            .text_xs()
            .medium()
            .text_color("text-muted")
            .hover(|s| s.bg("surface-hover").text_color("text"))
            .cursor_pointer()
            .tooltip(tip)
            .on_click(act)
            .child(label.to_owned())
    };
    div().flex_col().gap(4.).px(4.).pb(8.).children(sends.iter().map(|s| {
        let preview = send_preview(s);
        let (status, tip) = send_status_text(s, server_name, connected);
        let (bg, border, status_color) = match s.state {
            RemoteSendState::Failed => ("danger-soft", faded("danger", 0.35), "danger"),
            RemoteSendState::Unconfirmed => ("warning-soft", faded("warning", 0.35), "warning"),
            RemoteSendState::Waiting | RemoteSendState::Uploading | RemoteSendState::Sent => {
                ("surface", Color::from("border"), "text-faint")
            }
        };
        let leading = match s.state {
            RemoteSendState::Uploading | RemoteSendState::Sent => spinner(),
            RemoteSendState::Waiting => icon("circle-dashed")
                .size(13.)
                .flex_none()
                .text_color(if connected { "text-faint" } else { "warning" }),
            RemoteSendState::Failed => icon("alert").size(13.).flex_none().text_color("danger"),
            RemoteSendState::Unconfirmed => {
                icon("alert").size(13.).flex_none().text_color("warning")
            }
        };
        let row = div()
            .id(format!("remote-send-{}", s.id))
            .flex_row()
            .items_center()
            .gap(8.)
            .px(10.)
            .py(7.)
            .rounded(10.)
            .bg(bg)
            .border_1()
            .border_color(border)
            .when_some(tip, |d, tip| d.tooltip(tip))
            .child(leading)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .gap(2.)
                    .child(div().text_sm().text_color("text").truncate().child(preview))
                    .child(div().text_xs().text_color(status_color).child(status)),
            );
        match s.state {
            _ if can_cancel(s) => row.child(small(
                "Cancel",
                format!("remote-send:cancel:{}", s.id),
                "Cancel before this message is sent",
            )),
            RemoteSendState::Waiting | RemoteSendState::Uploading | RemoteSendState::Sent => row,
            RemoteSendState::Failed => row
                .child(small(
                    "Edit",
                    format!("remote-send:edit:{}:{thread}", s.id),
                    "Put text and images back in the composer",
                ))
                .child(small("Retry", format!("remote-send:retry:{}", s.id), "Try sending again"))
                .child(
                    icon_button("x")
                        .flex_none()
                        .tooltip("Dismiss")
                        .on_click(format!("remote-send:dismiss:{}", s.id)),
                ),
            RemoteSendState::Unconfirmed => row
                .child(small(
                    "Retry",
                    format!("remote-send:retry:{}", s.id),
                    "Send again (check the thread first)",
                ))
                .child(
                    icon_button("x")
                        .flex_none()
                        .tooltip("Dismiss")
                        .on_click(format!("remote-send:dismiss:{}", s.id)),
                ),
        }
    }))
}

/// The icon of a remote thread's model (`resolve_model`'s id), as its
/// computer announces it (`facts`: `Facts::remote`). An id without a
/// provider is Claude's, as `resolve_model` matches it (a Claude thread's
/// own model, `claude-opus-5-5`); none, or an older computer that sends no
/// icons, the neutral one.
pub(crate) fn model_glyph(facts: &hal_sdk::models::Facts, id: Option<&str>) -> String {
    id.map_or(hal_sdk::models::DEFAULT_ICON, |id| facts.model_icon(id)).to_owned()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn send(id: &str, text: &str, images: u32, state: RemoteSendState) -> RemoteSend {
        RemoteSend {
            id: id.into(),
            thread: "remote:0123456789abcdef:t1".into(),
            new_thread: false,
            queue: false,
            text: text.into(),
            images,
            state,
            error: None,
            at: 1000,
        }
    }

    /// A new thread's first message with a picture, sent with Cmd-Enter
    /// (queue): refused, retried (the host keeps its id, whatever op it
    /// goes under), refused again, then put back to edit. Its picture
    /// comes back each time.
    #[test]
    fn a_first_messages_picture_survives_a_retry_and_cmd_enter() {
        let mut cache = SentImageCache::default();
        let thread = "remote:0123456789abcdef:new-1";
        let first = |id: &str| RemoteSend {
            new_thread: true,
            ..send(id, "plan", 1, RemoteSendState::Failed)
        };
        cache.record(thread, "plan".into(), true, vec![att("mock.png")]);
        cache.sync(thread, &[first("op-1")]);
        cache.sync(thread, &[RemoteSend { state: RemoteSendState::Waiting, ..first("op-1") }]);
        cache.sync(thread, &[first("op-1")]);
        let back = cache.take_for(thread, &first("op-1"));
        assert_eq!(back.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["mock.png"]);
        // Sent again and gone (it started): nothing is kept.
        cache.record(thread, "plan".into(), false, back);
        cache.sync(thread, &[first("op-3")]);
        cache.sync(thread, &[]);
        assert!(cache.by_thread.is_empty());
    }

    /// A send retried, then finished between two renders, isn't taken
    /// for a new one that looks the same: Edit on the new one gets its own
    /// picture back, never the finished one's.
    #[test]
    fn a_finished_sends_picture_never_goes_to_a_look_alike() {
        let mut cache = SentImageCache::default();
        let thread = "remote:0123456789abcdef:t1";
        cache.record(thread, String::new(), false, vec![att("a.png")]);
        cache.sync(thread, &[send("op-1", "", 1, RemoteSendState::Failed)]);
        // Retried: the same id goes again.
        cache.sync(thread, &[send("op-1", "", 1, RemoteSendState::Waiting)]);
        cache.record(thread, String::new(), false, vec![att("b.png")]);
        // op-1 finished before this render: only op-2 is left, and it failed.
        let second = send("op-2", "", 1, RemoteSendState::Failed);
        cache.sync(thread, std::slice::from_ref(&second));
        let back = cache.take_for(thread, &second);
        assert_eq!(back.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["b.png"]);
        assert!(cache.by_thread.is_empty(), "a.png went with its send");
    }

    fn att(name: &str) -> Att {
        Att { path: format!("/att/{name}"), media_type: "image/png".into(), name: name.into() }
    }

    pub(crate) fn info(model: Option<&str>, effort: Option<&str>, levels: &[&str]) -> ThreadInfo {
        ThreadInfo {
            id: "remote:0123456789abcdef:new-1".into(),
            title: None,
            cwd: "remote:0123456789abcdef:/srv/app".into(),
            status: ThreadStatus::Idle,
            model: model.map(str::to_owned),
            model_label: String::new(),
            resolved_model: None,
            effort: effort.map(str::to_owned),
            effort_levels: levels.iter().map(|s| (*s).to_owned()).collect(),
            mode: PermissionMode::Auto,
            total_cost: 0.0,
            turn_elapsed_ms: None,
            context: None,
            needs_input: false,
            pending_question: false,
            plugin_source: None,
            session_id: None,
            outbox: Vec::new(),
            cache_expires_at: None,
            cache_ttl: None,
            parent: None,
            instructions: None,
            rules: PermissionRules { allow: Vec::new(), deny: Vec::new(), ask: Vec::new() },
            background: false,
            unread_from: u64::MAX,
        }
    }

    #[test]
    fn cancel_is_only_allowed_before_first_transmission() {
        assert!(can_cancel(&send("1", "hi", 0, RemoteSendState::Waiting)));
        assert!(can_cancel(&send("2", "hi", 1, RemoteSendState::Uploading)));
        assert!(!can_cancel(&send("3", "hi", 0, RemoteSendState::Sent)));
        assert!(!can_cancel(&send("4", "hi", 0, RemoteSendState::Failed)));
        assert!(!can_cancel(&send("5", "hi", 0, RemoteSendState::Unconfirmed)));
    }

    #[test]
    fn sent_image_cache_binds_fifo_and_restores_on_edit() {
        let mut cache = SentImageCache::default();
        let thread = "remote:0123456789abcdef:t1";
        cache.record(thread, "look".into(), false, vec![att("a.png")]);
        cache.record(thread, "look".into(), false, vec![att("b.png")]);

        let s1 = send("op-1", "look", 1, RemoteSendState::Waiting);
        let s2 = send("op-2", "look", 1, RemoteSendState::Failed);
        cache.sync(thread, &[s1.clone(), s2.clone()]);

        // Taking for op-2 returns b.png, leaving a.png for op-1.
        let restored = cache.take_for(thread, &s2);
        assert_eq!(restored.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["b.png"]);
        let remaining = cache.take_for(thread, &s1);
        assert_eq!(remaining.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["a.png"]);
        assert!(cache.by_thread.is_empty());
    }

    #[test]
    fn remote_model_resolution_uses_server_default_and_falls_back_to_the_pinned_effort() {
        let catalog = vec![
            hal_sdk::host::RemoteModel {
                value: "hal.local:fake".into(),
                display_name: "Fake Local".into(),
                description: String::new(),
                provider: "Local models".into(),
                effort_levels: Vec::new(),
                default: true,
            },
            hal_sdk::host::RemoteModel {
                value: "hal.claude:claude-opus-5-5".into(),
                display_name: "Opus 5.5".into(),
                description: String::new(),
                provider: "Claude Code".into(),
                effort_levels: vec!["low".into(), "medium".into(), "high".into()],
                default: false,
            },
        ];

        // Draft with no model picked: resolves to server default ("Fake Local"), no efforts.
        let draft = info(None, None, &[]);
        let choice = hal_sdk::remote::resolve_model(&draft, Some(&catalog));
        assert_eq!(choice.id.as_deref(), Some("hal.local:fake"));
        assert_eq!(choice.name, "Fake Local");
        assert!(choice.effort_levels.is_empty());
        assert_eq!(hal_sdk::remote::effort(&draft, &choice.effort_levels), None);

        // Draft with Claude picked and effort "medium".
        let picked = info(Some("hal.claude:claude-opus-5-5"), Some("medium"), &[]);
        let choice = hal_sdk::remote::resolve_model(&picked, Some(&catalog));
        assert_eq!(choice.id.as_deref(), Some("hal.claude:claude-opus-5-5"));
        assert_eq!(choice.name, "Opus 5.5");
        assert_eq!(choice.effort_levels, ["low", "medium", "high"]);
        assert_eq!(
            hal_sdk::remote::effort(&picked, &choice.effort_levels).as_deref(),
            Some("medium")
        );
        // Nothing chosen (or a level the model doesn't take): what its
        // computer pins, high, else the model's top level.
        let unset = info(Some("hal.claude:claude-opus-5-5"), None, &[]);
        assert_eq!(hal_sdk::remote::effort(&unset, &choice.effort_levels).as_deref(), Some("high"));
        let other = info(Some("hal.claude:claude-opus-5-5"), Some("max"), &[]);
        assert_eq!(hal_sdk::remote::effort(&other, &choice.effort_levels).as_deref(), Some("high"));
        let low_medium = ["low".to_owned(), "medium".to_owned()];
        assert_eq!(hal_sdk::remote::effort(&unset, &low_medium).as_deref(), Some("medium"));
    }

    #[test]
    fn a_draft_shows_only_what_its_server_says() {
        // Before the server's catalog comes: "Default", the neutral icon,
        // whatever this computer's own default is.
        let draft = info(None, None, &[]);
        let choice = hal_sdk::remote::resolve_model(&draft, None);
        assert_eq!((choice.id.as_deref(), choice.name.as_str()), (None, "Default"));
        let facts = hal_sdk::models::Facts::parse(
            r#"{"providers": {}, "models": {
                "hal.local:qwen3-coder-32b": {"icon": "cpu"},
                "hal.claude:default": {"icon": "claude"}
            }}"#,
        );
        assert_eq!(model_glyph(&facts, choice.id.as_deref()), "bot");
        // A server without Claude: its default, drawn as its provider.
        let local_only = vec![hal_sdk::host::RemoteModel {
            value: "hal.local:qwen3-coder-32b".into(),
            display_name: "Qwen3-coder-32b".into(),
            description: String::new(),
            provider: "Local models".into(),
            effort_levels: Vec::new(),
            default: true,
        }];
        let choice = hal_sdk::remote::resolve_model(&draft, Some(&local_only));
        assert_eq!(choice.name, "Qwen3-coder-32b");
        assert_eq!(model_glyph(&facts, choice.id.as_deref()), "cpu");
        // Claude only where the server's default is Claude's.
        assert_eq!(model_glyph(&facts, Some("hal.claude:default")), "claude");
        // A Claude thread's own model, before the catalog: bare.
        assert_eq!(model_glyph(&facts, Some("claude-opus-5-5")), "claude");
        // An older computer sends no icons: the neutral one.
        let old = hal_sdk::models::Facts::default();
        assert_eq!(model_glyph(&old, Some("hal.local:qwen3-coder-32b")), "bot");
    }

    #[test]
    fn send_status_and_preview_cover_all_states() {
        let mut s = send("1", "Build it\nsecond line", 2, RemoteSendState::Waiting);
        assert_eq!(send_preview(&s), "Build it  (+2 images)");
        assert_eq!(
            send_status_text(&s, "Linux Build Box", false).0,
            "Waiting for Linux Build Box to reconnect"
        );
        s.queue = true;
        assert_eq!(send_preview(&s), "Queued · Build it  (+2 images)");
        s.new_thread = true;
        assert_eq!(
            send_status_text(&s, "Linux Build Box", false).0,
            "Waiting for Linux Build Box…"
        );
        s.new_thread = false;

        s.state = RemoteSendState::Uploading;
        assert_eq!(send_status_text(&s, "Linux Build Box", true).0, "Uploading 2 images…");

        s.state = RemoteSendState::Sent;
        assert_eq!(send_status_text(&s, "Linux Build Box", true).0, "Sending to Linux Build Box…");

        s.state = RemoteSendState::Failed;
        s.error = Some("Timed out".into());
        assert_eq!(send_status_text(&s, "Linux Build Box", false).0, "Timed out");

        s.state = RemoteSendState::Unconfirmed;
        assert!(send_status_text(&s, "Linux Build Box", false).0.contains("unconfirmed"));
    }
}
