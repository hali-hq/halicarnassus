//! Every queue in `src/` either captures the provenance it runs with
//! (`provenance::capture`, `defer`, `defer_local`, `Captured::…`,
//! `.within(`, a restore) within a few lines of it, or is excused here.
//! Kinds: `cx.defer`, `cx.spawn`, `window.defer`, `defer_in`,
//! `cx.observe…`, `cx.subscribe…` and `on_next_frame`. It checks the source
//! text, not what a queue's work reaches: the reasons are reviewed by hand.
//!
//! - Files whose queues reach plugins only as host events (or not at all)
//!   are excused whole ([`HOST_EVENTS_ONLY`]): what they set off is Local
//!   by construction (decision 2), so a new queue there needs nothing.
//! - Files under [`REACHES_PLUGINS`] can't be excused whole. Their
//!   uncaptured queues are counted per kind ([`COUNTED`]): a new one fails
//!   until it captures or the count goes up with a reason, and a rename or
//!   an extraction within the file changes nothing.
//!
//! An excuse or a count nothing matches any more fails too.

/// Where a queue can reach a plugin other than through a host event: no
/// file under these is excused whole.
const REACHES_PLUGINS: [&str; 9] = [
    "src/plugins/",
    "src/remote/",
    "src/computers/",
    "src/processes/",
    "src/http.rs",
    "src/textfiles",
    "src/watcher.rs",
    "src/ui/webview",
    "src/agent/plugins.rs",
];

/// Files (or folders, ending in `/`) whose queues reach plugins only as
/// host events, or not at all, with why.
const HOST_EVENTS_ONLY: &[(&str, &str)] = &[
    (
        "src/agent/accounts.rs",
        "the host's own account checks: the launch folder check, acks and their retries \
         reach the provider only by call_as_host (Local), and redraw through \
         providers_changed; Settings' add goes as the host's reserved call",
    ),
    (
        "src/agent/accounts/settings.rs",
        "Settings' account changes: the user's own gesture is checked when the provider's panel \
         asks, before the effect; the change and its outcome reach that provider only by \
         call_as_host",
    ),
    ("src/agent/utility.rs", "titling a thread: no plugin decision"),
    ("src/app_state.rs", "the app's own state: reaches plugins as host events"),
    ("src/data_folder.rs", "the profile reset prompt: the host's own"),
    ("src/dev.rs", "test hooks"),
    ("src/dev_terminals.rs", "the app's own terminal windows: no plugin decision"),
    ("src/frames.rs", "frame pacing: no plugin call"),
    ("src/handoff.rs", "restarting in place: the host's own"),
    ("src/import.rs", "importing conversations: the host's own"),
    ("src/instance.rs", "the host build check: no plugin call"),
    ("src/main.rs", "quitting on a signal"),
    ("src/pricing.rs", "model prices: no plugin call"),
    ("src/project.rs", "project probes: reach plugins as host calls and events"),
    ("src/skills.rs", "the skills index: no plugin call"),
    ("src/stall.rs", "the stall watchdog: no plugin call"),
    ("src/thread.rs", "an agent thread's own work: reaches plugins as host events"),
    (
        "src/thread/account_move.rs",
        "a thread's move to another account: its copy, retries and process exits are the \
         host's own, and its new session starts through the thread's start",
    ),
    ("src/ui/", "drawing and loading images, files and pages (webview aside): no plugin decision"),
    ("src/updater.rs", "updates: the host's own"),
];

/// (file, kind, how many, why): the uncaptured queues of each kind in a
/// file that reaches plugins. Kinds are as [`QUEUES`] names them.
const COUNTED: &[(&str, &str, usize, &str)] = &[
    ("src/agent/plugins.rs", "cx.spawn(", 1, "the provider command pump: each delivery is Local"),
    (
        "src/computers/actions.rs",
        "cx.spawn(",
        5,
        "another computer's threads: requests go to it, nothing here ends a local shell",
    ),
    ("src/computers/images.rs", "cx.defer(", 1, "another computer's images: a redraw only"),
    ("src/computers/images.rs", "cx.spawn(", 1, "another computer's images: a redraw only"),
    ("src/computers/mod.rs", "cx.spawn(", 1, "another computer's link: requests go to it"),
    ("src/computers/panels.rs", "cx.defer(", 1, "another computer's panels: requests go to it"),
    ("src/computers/panels.rs", "cx.spawn(", 3, "another computer's panels: requests go to it"),
    (
        "src/computers/terminals.rs",
        "cx.defer(",
        3,
        "another computer's terminals: requests go to it, nothing here ends a local shell",
    ),
    (
        "src/computers/terminals.rs",
        "cx.observe",
        2,
        "another computer's terminals: requests go to it, nothing here ends a local shell",
    ),
    (
        "src/computers/terminals.rs",
        "cx.spawn(",
        3,
        "another computer's terminals: requests go to it, nothing here ends a local shell",
    ),
    (
        "src/computers/term_close.rs",
        "cx.defer(",
        1,
        "a close's toast: its NotificationsChanged is the host's own; it can't mint a new \
         root-input authorization",
    ),
    (
        "src/computers/term_close.rs",
        "cx.spawn(",
        2,
        "a close's settle and retry ticks: they ask the layout and send to another \
         computer, and may finish a close (terminal-closed, Local by call_as_host); none \
         can mint a new root-input authorization, and a close they advance already has one",
    ),
    ("src/http.rs", "cx.spawn(", 1, "the pump restores each callback's own"),
    ("src/plugins/channels.rs", "cx.spawn(", 1, "the flush restores each name's own"),
    ("src/plugins/cli.rs", "cx.spawn(", 1, "the socket's loop: each request runs Local"),
    (
        "src/plugins/inputs.rs",
        "cx.subscribe",
        1,
        "a text input's events: window input (dispatch_to_input is Local unless set)",
    ),
    ("src/plugins/kv_writer.rs", "cx.spawn(", 1, "the pump restores each answer's own"),
    (
        "src/plugins/layout_close.rs",
        "cx.defer(",
        2,
        "the end-of-event check: it asks the layout what it still has and may finish a \
         close (terminal-closed, Local by call_as_host); it can't mint a new root-input \
         authorization, and a close it advances already has one",
    ),
    ("src/plugins/layout_close.rs", "cx.spawn(", 1, "resetting the scan count: no plugin call"),
    ("src/plugins/manager.rs", "cx.observe", 2, "startup: loading plugins is Local (swap_in)"),
    ("src/plugins/manager.rs", "cx.spawn(", 2, "watching plugin sources: the host's own"),
    ("src/plugins/mod.rs", "cx.observe", 1, "app state: host events (Local, decision 2)"),
    ("src/plugins/mod.rs", "cx.spawn(", 1, "log-to-disk's expiry: a redraw only"),
    (
        "src/plugins/mod.rs",
        "cx.subscribe",
        1,
        "app events: host events (Local, decision 2), deferred with defer_local",
    ),
    ("src/plugins/quit.rs", "cx.spawn(", 1, "the quit prompt's expiry"),
    ("src/plugins/recent.rs", "cx.spawn(", 1, "saving the recent list"),
    (
        "src/plugins/root.rs",
        "cx.observe",
        8,
        "the render epoch and window: redraws render this computer's state, Local unless set",
    ),
    ("src/plugins/root.rs", "cx.spawn(", 1, "the window's own"),
    ("src/plugins/root.rs", "on_next_frame(", 1, "the window's own frame"),
    ("src/plugins/root.rs", "window.defer(", 1, "the window's own"),
    ("src/plugins/screen.rs", "window.defer(", 1, "the frame's end: its host events are Local"),
    ("src/plugins/storm.rs", "cx.spawn(", 1, "`turned` restores each held event's own"),
    ("src/plugins/toolchain.rs", "cx.spawn(", 3, "the toolchain: the host's own"),
    ("src/plugins/usage_cache.rs", "cx.spawn(", 1, "a usage refresh: a redraw only"),
    ("src/plugins/view.rs", ".defer_in(", 1, "a drag ghost's release: the window's own"),
    ("src/plugins/view.rs", "cx.observe", 2, "the window's own rows"),
    ("src/plugins/view.rs", "cx.spawn(", 1, "a thread's history loading: a redraw only"),
    ("src/plugins/worker.rs", "cx.spawn(", 1, "the pump restores each delivery's own"),
    ("src/processes/mod.rs", "cx.spawn(", 1, "host events: Local in the pump"),
    (
        "src/remote/closing.rs",
        "cx.defer(",
        1,
        "resume-kills: call_terminal sets Local for the built-in",
    ),
    (
        "src/remote/mod.rs",
        "cx.defer(",
        2,
        "the remote server's plumbing: notifications and published changes",
    ),
    (
        "src/remote/mod.rs",
        "cx.spawn(",
        13,
        "the remote server's plumbing (listening, Tailscale, the inbound loop); each request's handling is Remote (`inbound`)",
    ),
    (
        "src/remote/mod.rs",
        "cx.subscribe",
        1,
        "thread changes to tell devices about: no plugin call",
    ),
    (
        "src/remote/views.rs",
        "cx.observe",
        1,
        "remote views' redraws: rendered through rendering_for_phone (Remote)",
    ),
    ("src/remote/views.rs", "cx.spawn(", 1, "paced events go through dispatch_remote"),
    ("src/ui/webview.rs", "cx.spawn(", 2, "loading pages: no plugin decision"),
    ("src/ui/webview.rs", "window.defer(", 1, "the page's own focus: no plugin decision"),
    ("src/ui/webview/downloads.rs", "cx.spawn(", 1, "a download: no plugin decision"),
    ("src/watcher.rs", "cx.spawn(", 1, "host events: Local in the pump"),
];

/// What counts as capturing near a queue.
const CAPTURES: [&str; 11] = [
    "provenance::capture",
    "provenance::defer",
    "provenance::defer_local",
    "provenance::enter_local",
    "provenance::local(",
    "provenance::Captured",
    "Captured::",
    ".within(",
    "capture_host_event()",
    "provenance.enter()",
    "provenance.run(",
];

/// The queues looked for.
const QUEUES: [&str; 8] = [
    "cx.defer(",
    "cx.spawn(",
    "window.defer(",
    ".defer_in(",
    "cx.observe",
    "cx.subscribe",
    "on_next_frame(",
    "cx.on_next_frame",
];

fn sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn every_queue_captures_or_says_why_not() {
    use std::collections::BTreeMap;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    sources(&root.join("src"), &mut files);
    files.sort();
    let mut excused = vec![false; HOST_EVENTS_ONLY.len()];
    // (file, kind) → the lines of its uncaptured queues.
    let mut found: BTreeMap<(String, &str), Vec<usize>> = BTreeMap::new();
    for path in files {
        let file = path.strip_prefix(root).unwrap().to_string_lossy().into_owned();
        if file.ends_with("_tests.rs") || file == "src/plugins/provenance.rs" {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        // Up to its unit tests.
        let code = ["#[cfg(test)]\nmod tests", "#[cfg(test)]\npub(crate) mod tests"]
            .iter()
            .filter_map(|m| text.find(m))
            .min()
            .and_then(|at| text.get(..at))
            .unwrap_or(&text);
        let lines: Vec<&str> = code.lines().collect();
        let reaches = REACHES_PLUGINS.iter().any(|r| file.starts_with(r));
        let whole = HOST_EVENTS_ONLY.iter().position(|(f, _)| {
            !reaches && (file == *f || (f.ends_with('/') && file.starts_with(f)))
        });
        for (i, line) in lines.iter().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            let Some(kind) = QUEUES.iter().find(|q| line.contains(*q)) else { continue };
            let near = &lines[i.saturating_sub(3)..(i + 2).min(lines.len())];
            let code_near = near.iter().filter(|l| !l.trim_start().starts_with("//"));
            if code_near.clone().any(|l| CAPTURES.iter().any(|c| l.contains(c))) {
                continue;
            }
            match whole {
                Some(n) => excused[n] = true,
                None => found.entry((file.clone(), kind)).or_default().push(i + 1),
            }
        }
    }
    let mut wrong = Vec::new();
    for ((file, kind), lines) in &found {
        let listed = COUNTED.iter().find(|(f, k, _, _)| f == file && k == kind);
        if listed.map(|(_, _, n, _)| *n) != Some(lines.len()) {
            let listed = listed.map_or(0, |(_, _, n, _)| *n);
            wrong.push(format!(
                "{file} {kind}: {} uncaptured, {listed} listed, at lines {lines:?}",
                lines.len()
            ));
        }
    }
    for (file, kind, n, _) in COUNTED {
        if !found.contains_key(&((*file).to_owned(), *kind)) {
            wrong.push(format!("{file} {kind}: none uncaptured, {n} listed"));
        }
    }
    assert!(wrong.is_empty(), "queues that don't capture provenance:\n{}", wrong.join("\n"));
    let stale: Vec<_> =
        HOST_EVENTS_ONLY.iter().zip(&excused).filter(|(_, u)| !**u).map(|(e, _)| e).collect();
    assert!(stale.is_empty(), "excused but nothing uncaptured there: {stale:?}");
}
