//! A paired computer's thread actions beyond sending (#570): rename, move
//! to the background, fork, stop a background task, send a queued message
//! now ([`proto::Request::ThreadOp`]), archive and move to a folder, and
//! that computer's archived threads in the sidebar's list. Each runs there,
//! through the code its own sidebar runs; this only asks and says what
//! went wrong.

use std::{
    collections::{HashMap, hash_map::Entry},
    time::{Duration, Instant},
};

use gpui::App;
use hal_remote_client::Error;
use hal_remote_proto::{self as proto, Request, Response, ThreadOp};

use super::{
    Presence,
    actions::{acting_of, ask, server_name, tell, toast},
    ids::{self, Remote, qualify},
};
use crate::{
    app_state,
    plugins::{
        channels,
        interests::{self, Change, Topics},
        runtime::{t, wit::hal::plugin::host::Topic},
    },
};

/// What [`Acting`](super::actions::Acting) keeps for these.
#[derive(Default)]
pub struct Ops {
    /// Each computer's archived threads, as last listed, and the number
    /// of the list asked for last: only its answer is kept.
    archives: HashMap<String, Vec<proto::ThreadSummary>>,
    asked: HashMap<String, u64>,
    next_ask: u64,
    /// A fork made there, to go to once its computer lists it, and when
    /// it was made: past [`GO_TO_WAIT`] it's dropped rather than moving the
    /// window long after.
    go_to: Option<(String, Instant)>,
}

/// `op` on remote thread `thread`, telling the user if it fails.
pub fn thread_op(thread: Remote, op: ThreadOp, cx: &mut App) {
    let what = match &op {
        ThreadOp::Rename { .. } => "rename the thread",
        ThreadOp::Background { .. } => "move the thread",
        ThreadOp::Fork { .. } => "fork the thread",
        ThreadOp::StopTask { .. } => "stop the task",
        ThreadOp::SendQueued { .. } => "send the message",
        ThreadOp::Unknown => return,
    };
    let fork = matches!(op, ThreadOp::Fork { .. });
    let request = Request::ThreadOp { thread: thread.id.to_owned(), op };
    if !fork {
        return tell(thread.server, request, what, cx);
    }
    // A fork: go to it, as forking a thread here does.
    let server = thread.server.to_owned();
    ask(
        thread.server,
        request,
        None,
        move |result, cx| match result {
            Ok(Response::ThreadStarted { thread }) => go_to(qualify(&server, &thread), cx),
            Ok(_) => {}
            Err(error) => {
                let name = server_name(&server, cx);
                // The fork may have been made with the answer lost: the
                // list it comes back with shows it.
                let body = match error {
                    Error::Disconnected => format!(
                        "The connection dropped. If it was forked, the fork shows in the \
                         list once {name} is back."
                    ),
                    error => error.to_string(),
                };
                toast(&server, format!("Couldn't fork the thread on {name}"), Some(body), cx);
            }
        },
        cx,
    );
}

/// Go to remote thread `thread`, now if its computer lists it, else once
/// it does.
fn go_to(thread: String, cx: &mut App) {
    let listed =
        ids::remote(&thread).is_some_and(|r| super::routing::presence(r, cx) == Presence::Present);
    if listed {
        select(&thread, cx);
    } else if let Some(acting) = acting_of(cx) {
        acting.ops.go_to = Some((thread, Instant::now()));
    }
}

/// How long a fork's answer may come before its listing and still be gone
/// to.
const GO_TO_WAIT: Duration = Duration::from_secs(10);

fn select(thread: &str, cx: &mut App) {
    app_state::get(cx).update(cx, |s, cx| s.select_remote(thread.to_owned(), cx));
    super::actions::mark_seen(thread, cx);
}

/// Threads were listed: go to the fork that waited for it.
pub(super) fn listed(threads: &[String], cx: &mut App) {
    let Some(acting) = acting_of(cx) else { return };
    acting.ops.go_to.take_if(|(_, at)| at.elapsed() > GO_TO_WAIT);
    let Some((waiting, _)) = acting.ops.go_to.take_if(|(t, _)| threads.contains(t)) else {
        return;
    };
    select(&waiting, cx);
}

/// Archive remote thread `thread`. A running one stops, as archiving one
/// here does, and once it's archived its panes close as a local one's do.
pub fn archive(thread: Remote, cx: &mut App) {
    let request = Request::ArchiveThread { thread: thread.id.to_owned(), force: true };
    let (server, qualified) = (thread.server.to_owned(), thread.qualified());
    ask(
        thread.server,
        request,
        None,
        move |result, cx| match result {
            Ok(_) => archived_here(qualified, cx),
            Err(error) => {
                let name = server_name(&server, cx);
                let title = format!("Couldn't archive the thread on {name}");
                toast(&server, title, Some(error.to_string()), cx);
            }
        },
        cx,
    );
}

/// Remote thread `thread` was archived from here: what shows it closes, as
/// for a local thread (`thread-deleted`), and the user leaves it.
pub(super) fn archived_here(thread: String, cx: &mut App) {
    // In the order a local archive says it: gone first, then where to.
    let state = app_state::get(cx);
    let active = state.read(cx).remote_active() == Some(thread.as_str());
    state.update(cx, |_, cx| cx.emit(app_state::AppEvent::ThreadDeleted(thread)));
    if active {
        state.update(cx, |s, cx| s.leave_remote(cx));
    }
}

/// Move remote thread `thread` to folder `folder` on its computer
/// (qualified). Refused for a folder of another computer.
pub fn move_to_folder(thread: Remote, folder: &str, cx: &mut App) {
    let Some(to) = ids::remote(folder).filter(|f| f.server == thread.server) else {
        let name = server_name(thread.server, cx);
        let body = Some("A thread can move only to a folder on its own computer.".to_owned());
        return toast(thread.server, format!("Couldn't move the thread on {name}"), body, cx);
    };
    let request =
        Request::MoveThreadToFolder { thread: thread.id.to_owned(), folder: to.id.to_owned() };
    tell(thread.server, request, "move the thread", cx);
}

// ---- The archive ----------------------------------------------------------------------------

/// Ask server `server` for its archived threads (the latest
/// [`proto::MAX_ARCHIVED_PAGE`]), if it has an archive to ask about. What came before stays until the answer does.
pub(super) fn fetch_archive(server: &str, cx: &mut App) {
    let ready = super::mirror(cx)
        .and_then(|m| m.server(server))
        .is_some_and(|s| s.grants(proto::Feature::ThreadArchive));
    let Some(acting) = acting_of(cx).filter(|_| ready) else { return };
    acting.ops.next_ask += 1;
    let asked = acting.ops.next_ask;
    acting.ops.asked.insert(server.to_owned(), asked);
    let request = Request::Archived {
        query: None,
        project: None,
        limit: Some(proto::MAX_ARCHIVED_PAGE),
        offset: None,
        families: false,
        under: None,
    };
    let key = server.to_owned();
    ask(
        server,
        request,
        None,
        move |result, cx| {
            let Ok(Response::Archived { threads, .. }) = result else { return };
            archive_listed(key, asked, threads, cx);
        },
        cx,
    );
}

/// Server `server` answered ask `asked` with its archived `threads`.
fn archive_listed(server: String, asked: u64, threads: Vec<proto::ThreadSummary>, cx: &mut App) {
    let Some(ops) = acting_of(cx).map(|a| &mut a.ops) else { return };
    // Only the answer to the last ask: a later one wins.
    let Entry::Occupied(e) = ops.asked.entry(server) else { return };
    if *e.get() != asked {
        return;
    }
    let server = e.remove_entry().0;
    // The same list again (after a reconnect) is no news.
    match ops.archives.entry(server) {
        Entry::Occupied(e) if *e.get() == threads => {}
        entry => {
            entry.insert_entry(threads);
            archives_changed(cx);
        }
    }
}

/// What `archived-threads` says of paired computers changed.
fn archives_changed(cx: &mut App) {
    interests::bump(Change::topics(Topics::of(Topic::Threads)), cx);
    channels::host_changed(channels::ARCHIVE_CHANNEL, cx);
}

/// Server `server` was forgotten: its archive goes from the list.
pub(super) fn forget_server(server: &str, cx: &mut App) {
    let Some(acting) = acting_of(cx) else { return };
    acting.ops.asked.remove(server);
    if acting.ops.archives.remove(server).is_some() {
        archives_changed(cx);
    }
}

/// Every paired computer's archived threads, as the sidebar lists
/// them: ids and folders qualified (the id names its computer).
pub fn archived(cx: &App) -> Vec<t::ArchivedThread> {
    let (Some(remotes), Some(mirror)) = (cx.try_global::<super::Remotes>(), super::mirror(cx))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (server, threads) in &remotes.acting.ops.archives {
        let Some(paired) = mirror.server(server) else { continue };
        for s in threads {
            out.push(archived_thread(server, paired, s));
        }
    }
    out
}

/// Server `server`'s archived thread `s`, named for the sidebar's list.
fn archived_thread(
    server: &str,
    paired: &super::mirror::Server,
    s: &proto::ThreadSummary,
) -> t::ArchivedThread {
    let projectless = s.project == proto::PROJECTLESS_KEY;
    let name = if projectless {
        app_state::PROJECTLESS_NAME.to_owned()
    } else {
        paired.projects.iter().find(|p| p.path == s.project).map_or_else(
            || s.project.rsplit('/').find(|p| !p.is_empty()).unwrap_or(&s.project).to_owned(),
            |p| p.name.clone(),
        )
    };
    let ours = paired.info.device_id.as_deref();
    t::ArchivedThread {
        id: qualify(server, &s.id),
        title: s.title.clone(),
        project: if projectless { String::new() } else { qualify(server, &s.project) },
        project_name: name,
        preview: String::new(),
        parent: super::routing::parent(server, ours, s),
        updated_at: s.updated_at,
        archived_at: s.archived_at.unwrap_or(s.updated_at),
    }
}

/// Restore (or, `delete`, delete for good) remote archived thread
/// `thread`, at the generation it was listed with: a list gone stale since
/// is refused there rather than acting on a later archiving.
pub fn unarchive_or_delete(thread: Remote, delete: bool, cx: &mut App) {
    let generation = cx.try_global::<super::Remotes>().and_then(|r| {
        let listed = r.acting.ops.archives.get(thread.server)?;
        listed.iter().find(|s| s.id == thread.id)?.archive_gen
    });
    let Some(archive_gen) = generation else {
        let name = server_name(thread.server, cx);
        let body = Some("It isn't in that computer's archive any more.".to_owned());
        let what = if delete { "delete" } else { "restore" };
        return toast(thread.server, format!("Couldn't {what} the thread on {name}"), body, cx);
    };
    let id = thread.id.to_owned();
    let (request, what) = if delete {
        (Request::DeleteArchivedThread { thread: id, archive_gen }, "delete the thread")
    } else {
        (Request::UnarchiveThread { thread: id, archive_gen }, "restore the thread")
    };
    tell(thread.server, request, what, cx);
}

#[cfg(test)]
#[path = "thread_ops_tests.rs"]
mod tests;
