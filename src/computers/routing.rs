//! The host's two seams for qualified ids (stage 3 of
//! `docs/design/desktop-remote-client.md`), not a thread trait:
//!
//! - **Reads:** `host_api` asks here for what a remote id names ([`info`],
//!   [`item_keys`], [`item`], …), from the [`Mirror`](super::mirror::Mirror).
//!   A local id never reaches this; a remote one never reaches the app's
//!   own threads, which are looked up by exact id and are all UUIDs.
//! - **Effects:** the dispatcher asks [`route`] before applying one. An
//!   effect naming a remote thread is carried out here ([`apply`]) or
//!   dropped, and one naming a remote folder or path is dropped: neither
//!   ever falls through to a local thread or the local disk. The checks a
//!   host call makes before it queues an effect (capabilities, who may
//!   drive threads, `hal` input) happen before routing, so they hold for
//!   remote ids too.
//!
//! Stage 3 made reading, selecting, expanding rows and loading earlier
//! items work; stage 4 acts on them (`actions.rs`): sending, new threads
//! (drafts), answers, interrupts, settings, pins, details and seen.

use gpui::App;
use hal_remote_proto::{self as proto, ThreadOp};

use super::{
    Presence, Remotes, SERVERS_CHANNEL, ServerState,
    ids::{self, Remote, Target, qualify},
    mirror::{Applied, Server},
    outgoing, thread_ops as ops,
};
use crate::{
    app_state,
    plugins::{
        interests::{self, Change, Topics},
        runtime::{
            Effect, t,
            wit::hal::plugin::host::{self as h, Topic},
        },
    },
};

// ---- Telling plugins ----------------------------------------------------------------

/// A link's changes reached the mirror: tell the plugins they concern.
pub fn tell(applied: Applied, cx: &mut App) {
    if cx.has_global::<super::Remotes>() {
        let remotes = cx.global_mut::<super::Remotes>();
        let mirror = &remotes.mirror;
        remotes
            .acting
            .sends
            .note_listed(|server, id| mirror.presence(Remote { server, id }) == Presence::Present);
    }
    if applied.list {
        servers_changed(cx);
    }
    let topics = Topics::of(Topic::Threads).with(Topic::Catalog);
    if applied.threads.len() > MANY_THREADS {
        // A sync: one change for all, rather than one walk of every plugin
        // and view per thread.
        interests::bump(Change::topics(topics), cx);
    } else {
        // A worker this Mac's thread started there, or one that went: that
        // thread's views (its subthreads, its status) may not watch the
        // worker's id.
        let gone = (applied.removed.iter())
            .filter_map(|(id, s)| local_parent_of(ids::remote(id)?.server, s, cx));
        let started = applied.threads.iter().filter_map(|t| local_parent(t, cx));
        let mut locals: Vec<String> = started.chain(gone).collect();
        locals.sort_unstable();
        locals.dedup();
        for local in locals {
            interests::bump(Change { topics, thread: Some(local), ..Change::default() }, cx);
        }
        // Removed threads are among them too: what shows one drops its mark.
        for thread in applied.threads {
            interests::bump(Change { topics, thread: Some(thread), ..Change::default() }, cx);
        }
    }
    for (thread, count) in applied.items {
        items_changed(thread, count, cx);
    }
    leave_if_gone(cx);
}

/// The local thread remote thread `thread` is a child of here (see
/// [`parent`]), if it is one.
fn local_parent(thread: &str, cx: &App) -> Option<String> {
    let remote = ids::remote(thread)?;
    local_parent_of(remote.server, mirror(cx)?.summary(remote)?, cx)
}

/// [`local_parent`] of server `server`'s thread `s`.
fn local_parent_of(server: &str, s: &proto::ThreadSummary, cx: &App) -> Option<String> {
    let ours = mirror(cx)?.server(server)?.info.device_id.as_deref();
    match parent(server, ours, s)? {
        t::ThreadParent::Thread(id) if !ids::is_remote(&id) => Some(id),
        _ => None,
    }
}

/// Past this many summaries changed at once, plugins are told the list
/// changed rather than each thread.
const MANY_THREADS: usize = 16;

/// A remote thread's items changed: as for a local one, its views draw
/// again and `thread-items-changed` goes out (once a frame at most).
pub(super) fn items_changed(thread: String, count: u64, cx: &mut App) {
    interests::bump(Change::thread(Topic::ThreadItems, thread.clone()), cx);
    crate::plugins::items_changed(thread, count, cx);
}

/// Servers came or went, or their state, names or project lists changed:
/// what lists them draws again, and `channel-changed` says so. The user
/// can't stay in a thread of a computer that was forgotten.
pub fn servers_changed(cx: &mut App) {
    interests::bump(Change::topics(Topics::of(Topic::Threads).with(Topic::Catalog)), cx);
    crate::plugins::channels::host_changed(SERVERS_CHANNEL, cx);
    leave_if_gone(cx);
}

/// The user can't stay in a remote thread that's confirmed gone, or whose
/// computer was forgotten: back to the last local thread.
fn leave_if_gone(cx: &mut App) {
    let state = app_state::get(cx);
    let gone = state.read(cx).remote_active().and_then(ids::remote).is_some_and(|remote| {
        matches!(presence(remote, cx), Presence::Forgotten | Presence::Removed)
    });
    if gone {
        state.update(cx, |s, cx| s.leave_remote(cx));
    }
}

// ---- Reads ------------------------------------------------------------------------------

fn mirror(cx: &App) -> Option<&super::mirror::Mirror> {
    super::mirror(cx)
}

/// Whether remote thread `thread` (or a draft) is there. A draft is
/// there while it's kept and its server paired.
pub fn presence(thread: Remote, cx: &App) -> Presence {
    if super::sends::is_draft(thread.id) {
        let paired = mirror(cx).and_then(|m| m.server(thread.server)).is_some();
        return if paired && super::actions::is_draft(&thread.qualified(), cx) {
            Presence::Present
        } else {
            Presence::Forgotten
        };
    }
    let state = mirror(cx).map_or(Presence::PendingSync, |m| m.presence(thread));
    if state == Presence::Removed && super::actions::is_unlisted_started_draft(thread, cx) {
        return Presence::PendingSync;
    }
    state
}

/// Whether thread `id` (local or remote) is there.
pub fn existence(id: &str, cx: &App) -> h::Existence {
    // Another computer's panel: there while that computer is paired.
    if let Some(remote) = super::panels::parse(id) {
        let paired = mirror(cx).and_then(|m| m.server(&remote.server)).is_some();
        return if paired { h::Existence::Present } else { h::Existence::Forgotten };
    }
    match ids::target(id) {
        Ok(Target::Local(id)) => {
            if app_state::get(cx).read(cx).thread(id, cx).is_some() {
                h::Existence::Present
            } else {
                h::Existence::Removed
            }
        }
        Ok(Target::Remote(remote)) => match presence(remote, cx) {
            Presence::Present => h::Existence::Present,
            Presence::Removed => h::Existence::Removed,
            Presence::Offline => h::Existence::Offline,
            Presence::PendingSync => h::Existence::PendingSync,
            Presence::Forgotten => h::Existence::Forgotten,
        },
        Err(_) => h::Existence::Forgotten,
    }
}

/// The plugin whose roles a new thread there can start as.
const ORCHESTRATOR: &str = "hal.orchestrator";

/// The operations [`support`] knows, for local threads all supported.
const OPERATIONS: &[&str] = &[
    "read",
    "projects",
    "select",
    "expand",
    "load-earlier",
    "send",
    "send-queued",
    "attach",
    "interrupt",
    "answer",
    "settings",
    "reset-settings",
    "rename",
    "background",
    "organize",
    "archive",
    "fork",
    "stop-task",
    "move",
    "mark-seen",
    "commands",
    "files",
    "orchestrate",
];

/// Whether `operation` works on thread `id` (see the WIT's `thread-support`).
pub fn support(id: &str, operation: &str, cx: &App) -> h::OperationSupport {
    use h::OperationSupport as S;
    if !OPERATIONS.contains(&operation) {
        return S::Unavailable;
    }
    match ids::target(id) {
        Ok(Target::Local(id)) => {
            if app_state::get(cx).read(cx).thread(id, cx).is_some() {
                S::Supported
            } else {
                S::Unavailable
            }
        }
        Ok(Target::Remote(remote)) => remote_support(remote, operation, cx),
        Err(_) => S::Unavailable,
    }
}

fn remote_support(remote: Remote, operation: &str, cx: &App) -> h::OperationSupport {
    use h::OperationSupport as S;
    let Some(server) = mirror(cx).and_then(|m| m.server(remote.server)) else {
        return S::Unavailable;
    };
    // Opening and closing project folders there (`remote`: any folder).
    if operation == "projects" {
        return if server.grants(proto::Feature::Projects) { S::Supported } else { S::Unavailable };
    }
    // The composer's lists, from that computer (a draft's from its folder).
    if matches!(operation, "commands" | "files") {
        return if server.grants(proto::Feature::Completion) {
            S::Supported
        } else {
            S::Unavailable
        };
    }
    if super::sends::is_draft(remote.id) {
        if !super::actions::is_draft(&remote.qualified(), cx) {
            return S::Unavailable;
        }
        return match operation {
            "read" | "select" | "send" | "attach" | "settings" => S::Supported,
            // Its first message can start it as the coordinator: that
            // computer takes roles, and its Orchestrator plugin is on.
            "orchestrate"
                if server.grants(proto::Feature::Roles)
                    && super::panels::offers_plugin(remote.server, ORCHESTRATOR, cx) =>
            {
                S::Supported
            }
            _ => S::Unavailable,
        };
    }
    match operation {
        "read" | "select" | "load-earlier" | "send" | "attach" | "interrupt" | "answer"
        | "settings" | "mark-seen" => S::Supported,
        "expand" | "organize" => S::PresentationOnly,
        // What that computer runs itself, once it says it can (#570).
        "archive" if server.grants(proto::Feature::ThreadArchive) => S::Supported,
        "rename" | "background" | "fork" | "stop-task" | "send-queued" | "move"
            if server.grants(proto::Feature::ThreadOps) =>
        {
            S::Supported
        }
        _ => S::Unavailable,
    }
}

pub fn servers(cx: &App) -> Vec<h::RemoteServer> {
    let Some(mirror) = mirror(cx) else { return Vec::new() };
    mirror
        .servers()
        .iter()
        .map(|s| h::RemoteServer {
            id: s.info.id.clone(),
            name: s.info.name.clone(),
            initials: s.info.initials.clone().or_else(|| name_initials(&s.info.name)),
            state: match s.info.state {
                ServerState::Connected => h::RemoteServerState::Connected,
                ServerState::Connecting => h::RemoteServerState::Connecting,
                ServerState::Offline => h::RemoteServerState::Offline,
                ServerState::Unpaired => h::RemoteServerState::Unpaired,
            },
            synced: s.synced,
        })
        .collect()
}

#[path = "../../plugins/sdk/src/remote/initials.rs"]
mod initials;
use initials::name_initials;

/// What server `server` shares.
pub fn share(server: &str, cx: &App) -> Option<h::RemoteShare> {
    let server = mirror(cx)?.server(server)?;
    let id = &server.info.id;
    let projects = server
        .projects
        .iter()
        .map(|p| h::RemoteProject {
            id: qualify(id, &p.path),
            path: p.path.clone(),
            name: p.name.clone(),
            threads: p.threads.iter().map(|t| qualify(id, t)).collect(),
            git: p.git,
        })
        .collect();
    let threads = server.threads.values().map(|s| remote_thread(server, s)).collect();
    Some(h::RemoteShare { synced: server.synced, projects, threads })
}

/// Remote thread `id`, as last heard. A draft is a thread with no title
/// yet, in its project.
pub fn thread(id: &str, cx: &App) -> Option<h::RemoteThread> {
    let remote = ids::remote(id)?;
    let server = mirror(cx)?.server(remote.server)?;
    if let Some(draft) = super::actions::draft(id, cx) {
        let info = super::actions::draft_info(id, cx)?;
        return Some(h::RemoteThread {
            summary: t::ThreadSummary {
                id: info.id,
                title: None,
                cwd: info.cwd,
                status: t::ThreadStatus::Idle,
                updated_at: 0,
                needs_input: false,
                pending_question: false,
                plugin_source: None,
                parent: None,
                background: false,
            },
            server: server.info.id.clone(),
            project: draft.project,
            path: draft.path,
            branch: None,
            worktree_status: None,
            unseen: false,
        });
    }
    Some(remote_thread(server, server.threads.get(remote.id)?))
}

fn remote_thread(server: &Server, s: &proto::ThreadSummary) -> h::RemoteThread {
    let id = &server.info.id;
    h::RemoteThread {
        summary: summary(id, server.info.device_id.as_deref(), s),
        server: id.clone(),
        project: qualify(id, &s.project),
        path: s.cwd.clone(),
        branch: s.branch.clone(),
        worktree_status: s
            .worktree_status
            .and_then(crate::worktree_status::WorktreeStatus::from_proto)
            .map(crate::worktree_status::WorktreeStatus::to_wit),
        unseen: s.unseen,
    }
}

/// How long `s`'s running turn has run at `now_ms`, counted on this
/// computer's clock from the host's: skew between the two shows as an
/// offset, and a start "in the future" as 0. `None` while idle, and from a
/// host too old to say when the turn started.
pub(super) fn turn_elapsed_ms(s: &proto::ThreadSummary, now_ms: u64) -> Option<u64> {
    s.turn_started_at
        .filter(|_| s.status == proto::ThreadStatus::Running)
        .map(|at| now_ms.saturating_sub(at))
}

fn status(status: proto::ThreadStatus) -> t::ThreadStatus {
    match status {
        proto::ThreadStatus::Running => t::ThreadStatus::Running,
        proto::ThreadStatus::Idle | proto::ThreadStatus::Unknown => t::ThreadStatus::Idle,
    }
}

/// `server`'s thread as a local one's summary: ids and folders qualified.
/// `ours`: this Mac's device id there.
pub fn summary(server: &str, ours: Option<&str>, s: &proto::ThreadSummary) -> t::ThreadSummary {
    t::ThreadSummary {
        id: qualify(server, &s.id),
        title: s.title.clone(),
        cwd: qualify(server, &s.cwd),
        status: status(s.status),
        updated_at: s.updated_at,
        needs_input: s.needs_input,
        pending_question: s.pending_question,
        plugin_source: None,
        parent: parent(server, ours, s),
        background: s.background,
    }
}

/// `server`'s thread's parent here: its own there, qualified, else the
/// thread of this Mac's it reports to (a worker this Mac's thread started
/// there with `hal thread new --on`). `ours`: this Mac's device id there.
pub(crate) fn parent(
    server: &str,
    ours: Option<&str>,
    s: &proto::ThreadSummary,
) -> Option<t::ThreadParent> {
    if let Some(parent) = &s.parent {
        return Some(t::ThreadParent::Thread(qualify(server, parent)));
    }
    let local = our_thread(s.reports_to.as_deref()?, ours)?;
    Some(t::ThreadParent::Thread(local.to_owned()))
}

/// This Mac's thread a reply address (`reply:<device>:<id>`) names, if
/// `<device>` is this Mac (`ours`, its device id on that server).
pub(crate) fn our_thread<'a>(address: &'a str, ours: Option<&str>) -> Option<&'a str> {
    let (device, id) =
        address.strip_prefix(crate::plugins::cli_thread::REPLY_PREFIX)?.split_once(':')?;
    (ours == Some(device)).then_some(id)
}

/// What `thread-info` says of remote thread `thread`: what its summary
/// has. What only this computer's own sessions know (cost, the session,
/// rules) is empty.
pub fn info(thread: Remote, cx: &App) -> Option<t::ThreadInfo> {
    if super::sends::is_draft(thread.id) {
        return super::actions::draft_info(&thread.qualified(), cx);
    }
    let mirror = mirror(cx)?;
    let s = mirror.summary(thread)?;
    let server = thread.server;
    let ours = mirror.server(server).and_then(|s| s.info.device_id.as_deref());
    Some(t::ThreadInfo {
        id: qualify(server, &s.id),
        title: s.title.clone(),
        cwd: qualify(server, &s.cwd),
        status: status(s.status),
        // The catalog's value first, so it matches `remote-models` (an
        // alias, `hal.claude:opus`, may not), as the phones do.
        model: s.model_id.clone().or_else(|| s.model.clone()),
        model_label: s.model_name.clone().or_else(|| s.model.clone()).unwrap_or_default(),
        resolved_model: None,
        effort: s.effort.clone(),
        effort_levels: s.effort_levels.clone(),
        mode: match s.mode {
            Some(proto::PermissionMode::Ask) => t::PermissionMode::Ask,
            Some(proto::PermissionMode::AcceptEdits) => t::PermissionMode::AcceptEdits,
            Some(proto::PermissionMode::Plan) => t::PermissionMode::Plan,
            Some(proto::PermissionMode::FullAccess) => t::PermissionMode::FullAccess,
            Some(proto::PermissionMode::Auto | proto::PermissionMode::Unknown) | None => {
                t::PermissionMode::Auto
            }
        },
        total_cost: 0.0,
        turn_elapsed_ms: turn_elapsed_ms(s, crate::log::now_ms()),
        context: s.context.as_ref().map(|c| t::ContextUsage {
            slices: c
                .slices
                .iter()
                .filter_map(|slice| {
                    let kind = match slice.kind {
                        proto::ContextKind::Used => "used",
                        proto::ContextKind::Buffer => "buffer",
                        proto::ContextKind::Free => "free",
                        proto::ContextKind::Unknown => return None,
                    };
                    Some(t::ContextSlice {
                        id: slice.id.clone(),
                        name: slice.name.clone(),
                        tokens: slice.tokens,
                        kind: kind.into(),
                    })
                })
                .collect(),
            total_tokens: c.total_tokens,
            max_tokens: c.max_tokens,
            auto_compact_at: c.auto_compact_at,
            message_parts: c.message_parts.iter().map(|p| (p.name.clone(), p.tokens)).collect(),
        }),
        needs_input: s.needs_input,
        pending_question: s.pending_question,
        plugin_source: None,
        // Its session lives on that computer, which doesn't name it. An
        // empty one says it has one: the composer then asks before handing
        // it over to another provider.
        session_id: s.started.then(String::new),
        outbox: s
            .outbox
            .iter()
            .map(|o| t::Outgoing {
                id: o.id,
                text: o.text.clone(),
                attachments: o.attachments,
                state: match o.state {
                    proto::OutgoingState::Steering => t::OutgoingState::Steering,
                    proto::OutgoingState::Queued | proto::OutgoingState::Unknown => {
                        t::OutgoingState::Queued
                    }
                },
            })
            .collect(),
        cache_expires_at: s.cache_expires_at,
        cache_ttl: s.cache_ttl,
        parent: parent(server, ours, s),
        instructions: None,
        rules: t::PermissionRules { allow: Vec::new(), deny: Vec::new(), ask: Vec::new() },
        background: s.background,
        // No cursor for a paired computer's threads yet: nothing unread.
        unread_from: u64::MAX,
    })
}

/// Its finished turn is unseen (its server's mark).
pub fn unseen(thread: Remote, cx: &App) -> bool {
    mirror(cx).and_then(|m| m.summary(thread)).is_some_and(|s| s.unseen)
}

/// The question its last turn ended on (its server's mark), while its
/// server is connected and has sent its list: none while that's unknown.
pub fn asked(thread: Remote, cx: &App) -> Option<u64> {
    let mirror = mirror(cx)?;
    (mirror.presence(thread) == Presence::Present).then(|| mirror.summary(thread)?.asked).flatten()
}

/// Its status line (its server's, `ThreadSummary::status_line`), while its
/// server is connected and has sent its list: none while that's unknown,
/// and from an older Mac.
pub fn status_line(thread: Remote, cx: &App) -> Option<String> {
    let mirror = mirror(cx)?;
    (mirror.presence(thread) == Presence::Present)
        .then(|| mirror.summary(thread)?.status_line.clone())
        .flatten()
}

/// The extra environment remote thread `thread` runs with, as its summary
/// says: empty while that's unknown, and from an older host.
pub fn env(thread: Remote, cx: &App) -> Vec<(String, String)> {
    let summary = mirror(cx).and_then(|m| m.summary(thread));
    summary.map(|s| s.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default()
}

/// The items held of remote thread `thread`, with their revisions. Kinds
/// this app doesn't know are left out.
pub fn item_keys(thread: Remote, cx: &App) -> Vec<t::ItemKey> {
    item_keys_where(thread, |_, _| true, cx)
}

/// How many items of remote thread `thread` are held (kinds this app
/// doesn't know left out), without listing them.
pub fn item_count(thread: Remote, cx: &App) -> usize {
    let Some(held) = mirror(cx).and_then(|m| m.transcript(thread)) else { return 0 };
    held.entries().filter(|(item, _)| !matches!(item.kind, proto::ItemKind::Unknown)).count()
}

/// [`item_keys`], only those `keep` takes, by kind and (for a tool call)
/// tool name.
pub fn item_keys_where(
    thread: Remote,
    keep: impl Fn(t::ItemKind, Option<&str>) -> bool,
    cx: &App,
) -> Vec<t::ItemKey> {
    use proto::ItemKind as K;
    let Some(held) = mirror(cx).and_then(|m| m.transcript(thread)) else { return Vec::new() };
    held.entries()
        .filter(|(item, _)| match &item.kind {
            K::User { .. } => keep(t::ItemKind::User, None),
            K::Assistant { .. } => keep(t::ItemKind::Assistant, None),
            K::Thinking { .. } => keep(t::ItemKind::Thinking, None),
            K::Tool(tool) => keep(t::ItemKind::Tool, Some(&tool.name)),
            K::TurnEnd { .. } => keep(t::ItemKind::TurnEnd, None),
            K::Notice { .. } => keep(t::ItemKind::Notice, None),
            K::Unknown => false,
        })
        .map(|(item, rev)| t::ItemKey { id: item.id, rev })
        .collect()
}

/// Item `item` of remote thread `thread`, as a local one's: with the rest
/// of it once expanding it fetched that.
pub fn item(thread: Remote, item: u64, cx: &App) -> Option<t::Item> {
    let held = mirror(cx)?.transcript(thread)?;
    convert(thread, held.item(item)?, held)
}

/// How fetching the rest of item `item` stands, once expanding it asked.
pub fn item_detail(thread: Remote, item: u64, cx: &App) -> Option<h::RemoteDetail> {
    let (loading, error, truncated) = mirror(cx)?.transcript(thread)?.detail_state(item)?;
    Some(h::RemoteDetail { loading, error, truncated })
}

/// Who sent message `item` of remote thread `thread`, when the user didn't
/// type it here or directly on the remote computer. Messages this machine
/// itself sent (`mobile:<our device id>`) return `None`, as locally typed
/// messages do; messages from phones or other computers keep theirs.
/// A thread it names is qualified with the same server.
pub fn sender(thread: Remote, item: u64, cx: &App) -> Option<t::MessageSender> {
    let mirror = mirror(cx)?;
    let held = mirror.transcript(thread)?;
    let item = held.item(item)?;
    let sender = item.meta.as_ref()?.sender.as_ref()?;
    let ours = mirror.server(thread.server).and_then(|s| s.info.device_id.as_deref());
    shown_sender(sender, thread.server, ours)
}

/// [`sender`] for the server's `sender`, for this device (`ours`, its id
/// there). The server names threads and sessions as its phones show them,
/// quoted (“Title”); the conversation view quotes them itself, so the
/// quotes come off here. A
/// thread of this Mac (`reply:<our device>:<id>`) is named as the local one.
fn shown_sender(
    sender: &proto::SenderInfo,
    server: &str,
    ours: Option<&str>,
) -> Option<t::MessageSender> {
    let (kind, id) = sender.reference.split_once(':').unwrap_or(("", ""));
    if kind == "mobile" && ours == Some(id) {
        return None;
    }
    let name = &sender.name;
    let unquoted = name.strip_prefix('“').and_then(|n| n.strip_suffix('”'));
    let name = match (kind, unquoted) {
        ("thread" | "session", Some(unquoted)) => unquoted.to_owned(),
        _ => name.clone(),
    };
    let reference = match (kind, our_thread(id, ours)) {
        ("thread", Some(local)) => format!("thread:{local}"),
        ("thread", None) => format!("thread:{}", qualify(server, id)),
        _ => sender.reference.clone(),
    };
    Some(t::MessageSender { reference, name })
}

/// What the app keeps with item `item` of remote thread `thread` for
/// whoever draws it (see the local `item-meta`): a message's tags, a
/// divider notice's mark.
pub fn meta(thread: Remote, item: u64, cx: &App) -> Vec<(String, String)> {
    let held = mirror(cx).and_then(|m| m.transcript(thread));
    let item = held.and_then(|h| h.item(item));
    match item.map(|i| &i.kind) {
        // As its computer sent them (an automatic `/compact`'s mark, its
        // context sizes).
        Some(proto::ItemKind::User { .. }) => {
            let tags = item.and_then(|i| i.meta.as_ref()).map(|m| &m.tags);
            tags.into_iter().flatten().map(|(k, v)| (k.clone(), v.clone())).collect()
        }
        Some(proto::ItemKind::Notice { divider: true, .. }) => {
            vec![(crate::thread::DIVIDER_META.to_owned(), String::new())]
        }
        // Its folder is gone there: what that computer offers, for the
        // notice's buttons (a move it runs, `thread_ops::move_to_folder`).
        Some(proto::ItemKind::Notice { folder_gone: Some(gone), .. })
            if support(&thread.qualified(), "move", cx) == h::OperationSupport::Supported =>
        {
            use crate::folder_gone::{CONTINUE_META, RECREATE_META};
            let recreate =
                gone.recreate.as_ref().map(|name| (RECREATE_META.to_owned(), name.clone()));
            let elsewhere = (gone.continue_in.as_ref())
                .map(|to| (CONTINUE_META.to_owned(), qualify(thread.server, to)));
            recreate.into_iter().chain(elsewhere).collect()
        }
        // A `hal call preview show`'s pictures and PDFs, for its card.
        Some(proto::ItemKind::Tool(tool))
            if !tool.images.is_empty() || !tool.documents.is_empty() =>
        {
            let cwd = mirror(cx).and_then(|m| m.summary(thread)).map(|s| s.cwd.as_str());
            super::links::preview_pictures(thread, tool, cwd.unwrap_or_default())
                .into_iter()
                .map(|(ix, handle)| (format!("{}{ix}", super::links::PICTURE_META), handle))
                .collect()
        }
        _ => Vec::new(),
    }
}

/// When item `item` of remote thread `thread` entered its transcript, in
/// Unix seconds on its computer's clock, as its server sent it.
pub fn time(thread: Remote, item: u64, cx: &App) -> Option<u64> {
    mirror(cx)?.transcript(thread)?.item(item)?.at
}

/// Whether remote thread `thread` can fork from item `item`, as its
/// computer says.
pub fn forkable(thread: Remote, item: u64, cx: &App) -> bool {
    let held = mirror(cx).and_then(|m| m.transcript(thread));
    let item = held.and_then(|h| h.item(item));
    item.and_then(|i| i.meta.as_ref()).is_some_and(|m| m.forkable)
}

pub fn transcript_state(thread: Remote, cx: &App) -> Option<h::RemoteTranscriptState> {
    let held = mirror(cx)?.transcript(thread)?;
    Some(h::RemoteTranscriptState {
        live: held.live(),
        loaded: held.loaded,
        earlier: held.earlier,
        loading_earlier: held.loading_earlier,
        error: held.error.clone(),
    })
}

/// A remote item as plugins read a local one. What would be a local path
/// isn't one: a message's pictures are memory-backed handles
/// (`images.rs`); links in texts stay text, and the conversation doesn't
/// open them on this computer.
fn convert(thread: Remote, item: &proto::Item, held: &super::mirror::Held) -> Option<t::Item> {
    use proto::ItemKind as K;
    let meta = item.meta.as_deref();
    let expanded = held.expanded(item.id);
    let detail = |part| held.detail(item, part).filter(|_| expanded);
    Some(match &item.kind {
        K::User { text, images, .. } => {
            // Its pictures are its computer's: handles drawn from memory
            // (`images.rs`), never a path here.
            let pictures = images
                .iter()
                .map(|image| t::Attachment {
                    path: super::images::handle(thread.server, thread.id, image),
                    media_type: String::new(),
                    name: "image".into(),
                })
                .collect();
            t::Item::User((text.clone(), pictures))
        }
        K::Assistant { text, streaming, .. } => t::Item::Assistant((text.clone(), *streaming)),
        K::Thinking { text, streaming } => t::Item::Thinking((text.clone(), *streaming, expanded)),
        K::Tool(tool) => {
            let (permission, prompt, always) = match &tool.permission {
                None => (t::PermissionState::None, None, false),
                Some(proto::Permission::Pending { description, can_remember }) => {
                    (t::PermissionState::Pending, description.clone(), *can_remember)
                }
                Some(proto::Permission::Allowed) => (t::PermissionState::Allowed, None, false),
                Some(proto::Permission::Denied) => (t::PermissionState::Denied, None, false),
                Some(proto::Permission::Unknown) => (t::PermissionState::None, None, false),
            };
            let answers = (!tool.answers.is_empty()).then(|| {
                tool.answers.iter().map(|a| (a.question.clone(), a.answer.clone())).collect()
            });
            t::Item::Tool(t::ToolItem {
                id: meta
                    .and_then(|m| m.tool.as_ref())
                    .map_or_else(|| format!("remote-{}", item.id), |tool| tool.id.clone()),
                name: tool.name.clone(),
                input: detail(proto::DetailPart::ToolInput)
                    .map_or_else(|| tool.input.clone(), str::to_owned),
                summary: tool.summary.clone(),
                output: tool.output.as_ref().map(|o| t::ToolOutput {
                    content: detail(proto::DetailPart::ToolOutput)
                        .map_or_else(|| o.text.clone(), str::to_owned),
                    is_error: o.error,
                }),
                permission,
                permission_detail: prompt,
                can_always_allow: always,
                subagent: held
                    .sub_steps(item)
                    .filter(|_| expanded)
                    .map(sub_steps)
                    .unwrap_or_default(),
                answers,
                expanded,
            })
        }
        K::TurnEnd { error, subtype, duration_ms, cost_usd } => {
            let end = meta.and_then(|m| m.turn_end.as_ref());
            t::Item::TurnEnd(t::TurnEnd {
                is_error: *error,
                subtype: subtype.clone(),
                message: end.and_then(|e| e.message.clone()),
                duration_ms: *duration_ms,
                cost: *cost_usd,
                output_tokens: end.and_then(|e| e.output_tokens),
            })
        }
        K::Notice { text, error, .. } => t::Item::Notice((text.clone(), *error)),
        K::Unknown => return None,
    })
}

/// A subagent's steps, as parsed when they came: what this app
/// knows of them.
fn sub_steps(steps: &[proto::SubStep]) -> Vec<t::SubStep> {
    steps
        .iter()
        .filter_map(|step| match step {
            proto::SubStep::Text { text } => Some(t::SubStep::Text(text.clone())),
            proto::SubStep::Tool { id, name, summary, status } => {
                Some(t::SubStep::Tool(t::SubTool {
                    id: id.clone(),
                    name: name.clone(),
                    summary: summary.clone(),
                    status: match status {
                        proto::SubStepStatus::Running => t::SubStatus::Running,
                        proto::SubStepStatus::Failed => t::SubStatus::Failed,
                        proto::SubStepStatus::Done | proto::SubStepStatus::Unknown => {
                            t::SubStatus::Done
                        }
                    },
                }))
            }
            proto::SubStep::Unknown => None,
        })
        .collect()
}

// ---- Effects ------------------------------------------------------------------------------

/// Where an effect goes.
#[derive(Debug, PartialEq, Eq)]
pub enum Route {
    /// This app's own: applied as always.
    Local,
    /// About a remote thread: [`apply`].
    Remote,
    /// Names something on another computer this can't do there (a folder,
    /// a malformed id): dropped, saying why.
    Refused(String),
}

/// The thread an effect acts on, if it acts on one.
fn effect_thread(effect: &Effect) -> Option<&str> {
    Some(match effect {
        Effect::SelectThread(id)
        | Effect::DeleteThread(id)
        | Effect::ArchiveThread(id)
        | Effect::UnarchiveThread(id)
        | Effect::MoveThread(id, _)
        | Effect::PinThread(id, _)
        | Effect::UnpinThread(id)
        | Effect::MoveThreadToFolder(id, _)
        | Effect::Interrupt(id)
        | Effect::StopTask(id, _)
        | Effect::Unqueue(id, _)
        | Effect::SendQueued(id, _)
        | Effect::ForkThread(id)
        | Effect::SetModel(id, _)
        | Effect::SetEffort(id, _)
        | Effect::RenameThread(id, _)
        | Effect::SetThreadBackground(id, _)
        | Effect::SetMode(id, _)
        | Effect::ToggleExpanded(id, _) => id,
        Effect::Send { thread, .. }
        | Effect::QueueMessage { thread, .. }
        | Effect::ForkThreadAt { thread, .. }
        | Effect::AnswerPermission { thread, .. }
        | Effect::AnswerQuestion { thread, .. }
        | Effect::MoveToWorktree { thread, .. }
        | Effect::SetModelAndAccount { thread, .. } => thread,
        _ => return None,
    })
}

/// What a thread's effect is called, for the log (never its contents: a
/// message's text).
fn effect_name(effect: &Effect) -> &'static str {
    match effect {
        Effect::SelectThread(_) => "select-thread",
        Effect::DeleteThread(_) => "delete-thread",
        Effect::ArchiveThread(_) => "archive-thread",
        Effect::UnarchiveThread(_) => "unarchive-thread",
        Effect::MoveThread(..) => "move-thread",
        Effect::PinThread(..) => "pin-thread",
        Effect::UnpinThread(_) => "unpin-thread",
        Effect::MoveThreadToFolder(..) => "move-thread-to-folder",
        Effect::AddProject(_) => "add-project",
        Effect::RemoveProject(_) => "remove-project",
        Effect::Interrupt(_) => "interrupt",
        Effect::StopTask(..) => "stop-task",
        Effect::Unqueue(..) => "unqueue-message",
        Effect::SendQueued(..) => "send-queued",
        Effect::ForkThread(_) | Effect::ForkThreadAt { .. } => "fork-thread",
        Effect::SetModel(..) => "set-model",
        Effect::SetModelAndAccount { .. } => "set-model-and-account",
        Effect::SetEffort(..) => "set-effort",
        Effect::RenameThread(..) => "rename-thread",
        Effect::SetThreadBackground(..) => "set-thread-background",
        Effect::SetMode(..) => "set-mode",
        Effect::ToggleExpanded(..) => "toggle-expanded",
        Effect::Send { .. } => "send",
        Effect::QueueMessage { .. } => "queue-message",
        Effect::AnswerPermission { .. } => "answer-permission",
        Effect::AnswerQuestion { .. } => "answer-question",
        Effect::MoveToWorktree { .. } => "move-to-new-worktree",
        _ => "this",
    }
}

/// The folders or paths on this computer an effect reads, watches or
/// works in.
fn effect_paths(effect: &Effect) -> Vec<&str> {
    fn path(p: &std::path::Path) -> &str {
        p.to_str().unwrap_or_default()
    }
    match effect {
        Effect::EnsureProject(p)
        | Effect::ProbeCommands(p, _)
        | Effect::ProjectCommands(p, ..)
        | Effect::MoveProject(p, _)
        | Effect::RemoveProject(p)
        | Effect::SyncProjectName(p)
        | Effect::Watch(p, _)
        | Effect::Screenshot(p, _)
        | Effect::MoveThreadToFolder(_, p) => vec![path(p)],
        Effect::SetProjectIcon(p, image) => {
            let mut paths = vec![path(p)];
            paths.extend(image.as_deref().map(path));
            paths
        }
        Effect::NewThread(Some(cwd)) | Effect::NewPaneThread(Some(cwd)) => vec![cwd],
        Effect::ImportAttachments(_, paths, ..) => paths.iter().map(String::as_str).collect(),
        Effect::StartThread { cwd, .. } => cwd.as_deref().map(path).into_iter().collect(),
        Effect::Send { attachments, .. } | Effect::QueueMessage { attachments, .. } => {
            attachments.iter().map(|a| a.path.as_str()).collect()
        }
        _ => Vec::new(),
    }
}

/// Where `effect` goes. A remote thread's effect goes to [`apply`]; one
/// with a remote folder or path, or a malformed remote id, nowhere.
pub fn route(effect: &Effect) -> Route {
    // A project folder opened or closed on another computer: that computer
    // does it.
    if let Effect::AddProject(path) | Effect::RemoveProject(path) = effect
        && let Some(path) = path.to_str().filter(|p| ids::is_remote(p))
    {
        return match ids::target(path) {
            Ok(_) => Route::Remote,
            Err(err) => Route::Refused(err),
        };
    }
    // A new thread in a remote project: a draft there.
    if let Effect::NewThread(Some(cwd)) | Effect::NewPaneThread(Some(cwd)) = effect
        && ids::is_remote(cwd)
    {
        return match ids::target(cwd) {
            Ok(Target::Remote(_)) => Route::Remote,
            Ok(Target::Local(_)) => Route::Local,
            Err(err) => Route::Refused(err),
        };
    }
    // A remote thread moved to a folder: that computer checks it's its own.
    if let Effect::MoveThreadToFolder(id, _) = effect
        && ids::is_remote(id)
    {
        return match ids::target(id) {
            Ok(_) => Route::Remote,
            Err(err) => Route::Refused(err),
        };
    }
    let target = effect_thread(effect).map(ids::target);
    // Pictures held in memory for sending go only to another computer.
    let to_remote = matches!(target, Some(Ok(Target::Remote(_))));
    let held = |p: &str| outgoing::is_handle(p) || super::images::is_picture(p);
    let refused = |p: &&str| ids::is_remote(p) && !(to_remote && held(p));
    if let Some(path) = effect_paths(effect).into_iter().find(refused) {
        return Route::Refused(ids::refuse_path(path).err().unwrap_or_default());
    }
    match target {
        None | Some(Ok(Target::Local(_))) => Route::Local,
        Some(Ok(Target::Remote(_))) => Route::Remote,
        Some(Err(err)) => Route::Refused(err),
    }
}

/// Carry out `plugin`'s effect on a remote thread ([`route`] said so), or
/// drop what isn't available for one, saying so in the plugin's log.
pub fn apply(plugin: &str, effect: &Effect, cx: &mut App) {
    use super::actions::{self, Answer, Setting};
    if let Effect::AddProject(path) | Effect::RemoveProject(path) = effect {
        let Some(folder) = path.to_str().and_then(ids::remote) else { return };
        if support(&folder.qualified(), "projects", cx) == h::OperationSupport::Supported {
            let add = matches!(effect, Effect::AddProject(_));
            super::projects::change(folder, add, cx);
        } else {
            unavailable(plugin, effect, folder, cx);
        }
        return;
    }
    if let Effect::NewThread(Some(cwd)) | Effect::NewPaneThread(Some(cwd)) = effect {
        if let Some(folder) = ids::remote(cwd) {
            actions::new_draft(plugin, folder, cx);
        }
        return;
    }
    let Some(remote) = effect_thread(effect).and_then(ids::remote) else { return };
    let qualified = remote.qualified();
    match effect {
        Effect::SelectThread(_) => {
            if mirror(cx).and_then(|m| m.server(remote.server)).is_none() {
                plugin_log!(plugin, "[remote] select-thread: no paired computer has {qualified}");
                return;
            }
            app_state::get(cx).update(cx, |s, cx| s.select_remote(qualified.clone(), cx));
            // Going to it is looking at it, as for a local thread.
            actions::mark_seen(&qualified, cx);
        }
        Effect::ToggleExpanded(_, item) => {
            let toggled = cx.has_global::<Remotes>()
                && cx.global_mut::<Remotes>().mirror.toggle_expanded(remote, *item);
            if toggled {
                let held = mirror(cx).and_then(|m| m.transcript(remote));
                let count = held.map_or(0, |h| h.len());
                let open = held.is_some_and(|h| h.expanded(*item));
                if open {
                    actions::expanded(remote, *item, cx);
                }
                items_changed(qualified, count as u64, cx);
            }
        }
        Effect::Send { text, attachments, envelope, .. }
        | Effect::QueueMessage { text, attachments, envelope, .. } => {
            let queue = matches!(effect, Effect::QueueMessage { .. });
            actions::send(plugin, remote, text.clone(), attachments, queue, envelope, cx);
        }
        Effect::AnswerPermission { tool, allow, always, .. } => {
            let answer = Answer::Permission { allow: *allow, always: *always };
            actions::answer(remote, tool, answer, cx);
        }
        Effect::AnswerQuestion { tool, answers, .. } => {
            actions::answer(remote, tool, Answer::Question(answers.clone()), cx);
        }
        Effect::Interrupt(_) => actions::interrupt(remote, cx),
        Effect::Unqueue(_, message) => actions::unqueue(remote, *message, cx),
        Effect::SetModel(_, model) => {
            actions::set(plugin, remote, Setting::Model(model.clone()), cx)
        }
        Effect::SetModelAndAccount { model, account, .. } => {
            let setting =
                Setting::ModelAndAccount { model: model.clone(), account: account.clone() };
            actions::set(plugin, remote, setting, cx);
        }
        Effect::SetEffort(_, effort) => {
            actions::set(plugin, remote, Setting::Effort(effort.clone()), cx);
        }
        Effect::SetMode(_, mode) => actions::set(plugin, remote, Setting::Mode(*mode), cx),
        Effect::PinThread(_, to) => actions::pin(remote, *to, false, cx),
        Effect::UnpinThread(_) => actions::pin(remote, None, true, cx),
        // That computer's own actions (#570), where it has them.
        _ if support(&qualified, operation(effect), cx) != h::OperationSupport::Supported => {
            unavailable(plugin, effect, remote, cx);
        }
        Effect::RenameThread(_, title) => {
            ops::thread_op(remote, ThreadOp::Rename { title: title.clone() }, cx);
        }
        Effect::SetThreadBackground(_, on) => {
            ops::thread_op(remote, ThreadOp::Background { on: *on }, cx);
        }
        Effect::StopTask(_, task) => {
            ops::thread_op(remote, ThreadOp::StopTask { task: task.clone() }, cx);
        }
        Effect::SendQueued(_, message) => {
            ops::thread_op(remote, ThreadOp::SendQueued { message: *message }, cx);
        }
        Effect::ForkThread(_) => ops::thread_op(remote, ThreadOp::Fork { at: None, id: None }, cx),
        Effect::ForkThreadAt { item, fork, .. } => {
            let op = ThreadOp::Fork { at: Some(*item), id: Some(fork.clone()) };
            ops::thread_op(remote, op, cx);
        }
        Effect::ArchiveThread(_) => ops::archive(remote, cx),
        Effect::MoveThreadToFolder(_, folder) => {
            ops::move_to_folder(remote, folder.to_str().unwrap_or_default(), cx);
        }
        Effect::UnarchiveThread(_) => ops::unarchive_or_delete(remote, false, cx),
        Effect::DeleteThread(_) => ops::unarchive_or_delete(remote, true, cx),
        other => unavailable(plugin, other, remote, cx),
    }
}

/// The [`support`] operation that `effect` needs on a remote thread
/// (archived ones: their computer's archive).
fn operation(effect: &Effect) -> &'static str {
    match effect {
        Effect::RenameThread(..) => "rename",
        Effect::SetThreadBackground(..) => "background",
        Effect::StopTask(..) => "stop-task",
        Effect::SendQueued(..) => "send-queued",
        Effect::ForkThread(_) | Effect::ForkThreadAt { .. } => "fork",
        Effect::MoveThreadToFolder(..) => "move",
        Effect::ArchiveThread(_) | Effect::UnarchiveThread(_) | Effect::DeleteThread(_) => {
            "archive"
        }
        _ => "",
    }
}

/// `effect` can't be done on remote thread `remote`: say so, in a toast
/// and the plugin's log.
fn unavailable(plugin: &str, effect: &Effect, remote: Remote, cx: &mut App) {
    let what = effect_name(effect);
    let qualified = remote.qualified();
    plugin_log!(
        plugin,
        "[remote] {what} isn't available for threads on other computers: dropped ({qualified})"
    );
    let name = super::actions::server_name(remote.server, cx);
    let body = Some(format!(
        "{name} doesn't do that for this computer. Updating the app on {name} may help."
    ));
    super::actions::toast(remote.server, format!("That isn't available on {name}"), body, cx);
}

/// Read further back in remote thread `id`.
pub fn load_earlier(id: &str, cx: &mut App) {
    if let Some(remote) = ids::remote(id) {
        super::load_earlier(remote, cx);
    }
}

#[cfg(test)]
#[path = "routing_tests.rs"]
mod tests;
