//! The archive for a connection that asked for it
//! ([`proto::Feature::ThreadArchive`]): pages of the list, archived
//! transcripts read without restoring them, and archiving, restoring and
//! deleting from a paired device.
//!
//! Every request about an archived thread names its
//! [`proto::ThreadSummary::archive_gen`], checked against the archive when
//! it comes and again last thing before it acts (after any wait), so one
//! made from an old list never restores or deletes a later copy.
//!
//! Reads and decodes happen off the main thread, a few at a time
//! ([`MAX_READS`]): each holds a whole decoded thread.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Condvar, Mutex, PoisonError};

use gpui::{App, AsyncApp};
use hal_remote_proto::{self as proto, Mode, Response, ServerMessage};

use super::convert::{self, Images};
use super::{
    MAX_ITEMS, Remote, allowed, entry_kept_from, find, granted, loaded, on_own_thread, rich,
};
use crate::app_state::{self, ARCHIVE_MOVED, AppState};
use crate::store::ArchivedEntry;
use crate::thread::{Thread, ThreadParent};

const NOT_ASKED: &str = "This connection didn't ask for the archive.";

/// Archived transcripts read at once, at most: the rest wait their turn.
const MAX_READS: usize = 2;

static READS: Slots = Slots::new(MAX_READS);

/// The connection is still open and paired, and asked for the archive.
fn archive_ok(conn: u64, device: &str, cx: &App) -> Result<(), String> {
    allowed(conn, device, cx)?;
    if granted(conn, cx).archive { Ok(()) } else { Err(NOT_ASKED.into()) }
}

/// Archived thread `thread` is at `generation` now.
/// (One the connection may know of: [`entry_kept_from`].)
fn still_archived(conn: u64, thread: &str, generation: u64, cx: &App) -> Result<(), String> {
    let granted = granted(conn, cx);
    let there = app_state::get(cx)
        .read(cx)
        .archived_entry(thread, generation)
        .is_some_and(|entry| !entry_kept_from(granted, entry));
    if there { Ok(()) } else { Err(ARCHIVE_MOVED.into()) }
}

/// [`proto::Request::Archived`]: the archived threads matching `query`
/// that go back to `project`, from `offset`, `limit` at most (capped at
/// [`proto::MAX_ARCHIVED_PAGE`]; none: all of them).
pub(super) fn list(
    conn: u64,
    query: Option<&str>,
    project: Option<&str>,
    limit: Option<u32>,
    offset: Option<u32>,
    cx: &App,
) -> Response {
    let granted = granted(conn, cx);
    let state = app_state::get(cx);
    let hidden = hidden_parents(granted, state.read(cx), cx);
    let mut matches = state
        .read(cx)
        .archived
        .iter()
        .filter(|a| !entry_kept_from(granted, a))
        .filter(|a| query.is_none_or(|q| convert::archived_matches(a, q)))
        .filter(|a| project.is_none_or(|p| goes_back_to(a, p)))
        .skip(offset.map_or(0, |o| o as usize));
    match limit {
        None => page(matches.map(|a| shown(a, &hidden)).collect(), false),
        Some(limit) => {
            let limit = limit.min(proto::MAX_ARCHIVED_PAGE) as usize;
            let threads = matches.by_ref().take(limit).map(|a| shown(a, &hidden)).collect();
            page(threads, matches.next().is_some())
        }
    }
}

/// [`proto::Request::Archived`] by `families`: the conversations archived
/// from `project`, or `under` one of its live threads, with a thread whose
/// title or first message matches `query`.
#[expect(
    clippy::significant_drop_tightening,
    reason = "a GPUI read, no lock: what's listed borrows from it to the end"
)]
pub(super) fn families(
    conn: u64,
    project: &str,
    query: Option<&str>,
    under: Option<&str>,
    limit: Option<u32>,
    offset: Option<u32>,
    cx: &App,
) -> Response {
    let granted = granted(conn, cx);
    let state = app_state::get(cx).read(cx);
    let hidden = hidden_parents(granted, state, cx);
    let group = if project == proto::PROJECTLESS_KEY {
        Some(&state.projectless)
    } else {
        state.projects.iter().find(|p| p.path == Path::new(project))
    };
    let live = group.iter().flat_map(|p| &p.threads).map(|t| t.read(cx).id.as_str()).collect();
    let query = query.filter(|q| !q.trim().is_empty());
    let (entries, nodes): (Vec<&ArchivedEntry>, Vec<proto::ArchivedNode<'_>>) = state
        .archived
        .iter()
        .filter(|a| !entry_kept_from(granted, a) && goes_back_to(a, project))
        .map(|a| {
            let parent = match &a.parent {
                Some(ThreadParent::Thread(id)) => Some(id.as_str()),
                _ => None,
            };
            let matches = query.is_none_or(|q| convert::archived_says(a, q));
            (a, proto::ArchivedNode { id: &a.id, parent, matches })
        })
        .unzip();
    let asked = proto::FamiliesAsked { searching: query.is_some(), under, limit, offset };
    let found = proto::archived_families(&nodes, &live, asked);
    Response::Archived {
        threads: found.threads.iter().map(|ix| shown(entries[*ix], &hidden)).collect(),
        has_more: found.has_more,
        total: Some(found.total),
        under: found.under,
    }
}

/// A page of single threads, as before pages by `families`.
fn page(threads: Vec<proto::ThreadSummary>, has_more: bool) -> Response {
    Response::Archived { threads, has_more, total: None, under: Vec::new() }
}

/// Whether `entry` is restored to `project`. The "No project" group goes by
/// its key, never by a folder: an entry's `project` is empty then.
fn goes_back_to(entry: &ArchivedEntry, project: &str) -> bool {
    if project == proto::PROJECTLESS_KEY {
        entry.projectless
    } else {
        !entry.projectless && entry.project == Path::new(project)
    }
}

/// The parents a connection granted `granted` isn't told of: one that
/// doesn't know of chats with no project gets no parent that is one (see
/// `super::for_conn`). Gathered once, not looked up per entry.
fn hidden_parents<'a>(
    granted: rich::Granted,
    state: &'a AppState,
    cx: &'a App,
) -> HashSet<&'a str> {
    if granted.projectless {
        return HashSet::new();
    }
    let live = state.projectless.threads.iter().map(|t| t.read(cx).id.as_str());
    let archived = state.archived.iter().filter(|a| a.projectless).map(|a| a.id.as_str());
    live.chain(archived).collect()
}

/// `entry` as listed, without a parent that's `hidden`.
fn shown(entry: &ArchivedEntry, hidden: &HashSet<&str>) -> proto::ThreadSummary {
    let mut summary = convert::archived(entry);
    if summary.parent.as_deref().is_some_and(|p| hidden.contains(p)) {
        summary.parent = None;
    }
    summary
}

/// Which items of an archived transcript to read.
#[derive(Clone, Copy, Debug)]
pub(super) enum Slice {
    /// The last so many ([`proto::Request::OpenArchived`]).
    Last(u32),
    /// Up to `count` before item `item` ([`proto::Request::EarlierArchived`]).
    Before { item: u64, count: u32 },
}

/// [`proto::Request::OpenArchived`] and [`proto::Request::EarlierArchived`]:
/// read only. The connection isn't subscribed to the thread, and nothing is
/// marked seen.
pub(super) async fn read(
    conn: u64,
    device: &str,
    thread: String,
    generation: u64,
    slice: Slice,
    cx: &mut AsyncApp,
) -> Result<Response, String> {
    let (bytes, granted) = cx.update(|cx| {
        archive_ok(conn, device, cx)?;
        still_archived(conn, &thread, generation, cx)?;
        let bytes = app_state::get(cx).read(cx).archived_bytes(&thread);
        Ok::<_, String>((bytes, granted(conn, cx)))
    })?;
    let id = thread.clone();
    let (transcript, images) = on_own_thread(move || {
        let _slot = READS.take();
        transcript_page(&id, bytes, slice, granted)
    })
    .await?;
    cx.update(|cx| {
        archive_ok(conn, device, cx)?;
        still_archived(conn, &thread, generation, cx)?;
        cx.global_mut::<Remote>().images.adopt_archived(images);
        Ok(Response::Transcript(transcript))
    })
}

/// `slice` of archived thread `id`'s transcript (read from `bytes`, its copy
/// not yet in the database, else from the database), and the image refs it
/// hands out. Blocks: not on the main thread.
fn transcript_page(
    id: &str,
    bytes: Option<Vec<u8>>,
    slice: Slice,
    granted: rich::Granted,
) -> Result<(proto::Transcript, Images), String> {
    let mut snapshot = app_state::read_archived(id, bytes)?;
    let len = snapshot.items.len();
    let range = match slice {
        Slice::Last(last) => len.saturating_sub(last.min(MAX_ITEMS) as usize)..len,
        Slice::Before { item, count } => {
            let end = (snapshot.items.iter().position(|i| i.id == item))
                .ok_or("That item isn't in the thread.")?;
            end.saturating_sub(count.min(MAX_ITEMS) as usize)..end
        }
    };
    // Nothing in it can be answered or is still streaming: as it reads
    // once restored.
    Thread::settle_items(&mut snapshot.items[range.clone()]);
    let mut images = Images::default();
    let start = range.start;
    let items = rich::items(&snapshot.items, &[], range, &snapshot.cwd, &mut images, granted);
    Ok((proto::Transcript { thread: id.to_owned(), items, earlier: start as u64 }, images))
}

/// [`proto::Request::ArchiveThread`].
pub(super) async fn archive(
    conn: u64,
    device: &str,
    thread: String,
    force: bool,
    cx: &mut AsyncApp,
) -> Result<Response, String> {
    cx.update(|cx| archive_ok(conn, device, cx))?;
    // Its transcript read in off the main thread first: the archive keeps
    // a copy of it.
    let entity = loaded(conn, &thread, cx).await?;
    cx.update(|cx| {
        archive_ok(conn, device, cx)?;
        // Still the thread that was read (not archived and restored as a
        // new one meanwhile).
        if find(conn, &thread, cx)? != entity {
            return Err("The thread changed meanwhile. Try again.".into());
        }
        let t = entity.read(cx);
        if !force && (t.is_running() || t.has_pending_permission()) {
            return Err(proto::ARCHIVE_BUSY.into());
        }
        let generation =
            app_state::get(cx).update(cx, |state, cx| state.archive_thread(&thread, cx))?;
        Ok(Response::ArchiveResult { archived: generation.is_some(), archive_gen: generation })
    })
}

/// [`proto::Request::UnarchiveThread`]: back in its project, without
/// changing the thread the window shows.
pub(super) async fn unarchive(
    conn: u64,
    device: &str,
    thread: String,
    generation: u64,
    cx: &mut AsyncApp,
) -> Result<Response, String> {
    let bytes = cx.update(|cx| {
        archive_ok(conn, device, cx)?;
        still_archived(conn, &thread, generation, cx)?;
        Ok::<_, String>(app_state::get(cx).read(cx).archived_bytes(&thread))
    })?;
    let id = thread.clone();
    let snapshot = on_own_thread(move || {
        let _slot = READS.take();
        app_state::read_archived(&id, bytes)
    })
    .await?;
    cx.update(|cx| {
        archive_ok(conn, device, cx)?;
        // The same archiving: its copy is the one read.
        still_archived(conn, &thread, generation, cx)?;
        app_state::get(cx).update(cx, |state, cx| {
            state.restore_archived(&thread, snapshot, false, cx).map(drop)
        })?;
        Ok(Response::Done)
    })
}

/// [`proto::Request::DeleteArchivedThread`].
pub(super) fn delete(
    conn: u64,
    device: &str,
    thread: &str,
    generation: u64,
    cx: &mut App,
) -> Result<Response, String> {
    archive_ok(conn, device, cx)?;
    still_archived(conn, thread, generation, cx)?;
    app_state::get(cx).update(cx, |state, cx| state.delete_archived(thread, generation, cx))?;
    Ok(Response::Done)
}

/// Tell the connections that asked for the archive that it changed, once
/// for whatever changed since they were last told.
pub(super) fn tell_changed(cx: &mut App) {
    let rev = app_state::get(cx).read(cx).archive_rev();
    let remote = cx.global_mut::<Remote>();
    if std::mem::replace(&mut remote.sent_archive_rev, rev) == rev {
        return;
    }
    let told = remote.conns.values().filter(|c| c.mode == Mode::Full && c.granted.archive);
    for conn in told {
        conn.out.send(&ServerMessage::Event(proto::Event::ArchivedChanged));
    }
}

/// So many at once at most: [`Slots::take`] waits for one to be free.
struct Slots {
    taken: Mutex<usize>,
    freed: Condvar,
    max: usize,
}

struct Slot<'a>(&'a Slots);

impl Slots {
    const fn new(max: usize) -> Self {
        Slots { taken: Mutex::new(0), freed: Condvar::new(), max }
    }

    /// A slot, once one is free. Blocks: not on the main thread.
    fn take(&self) -> Slot<'_> {
        let mut taken = self.taken.lock().unwrap_or_else(PoisonError::into_inner);
        while *taken >= self.max {
            taken = self.freed.wait(taken).unwrap_or_else(PoisonError::into_inner);
        }
        *taken += 1;
        Slot(self)
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut taken = self.0.taken.lock().unwrap_or_else(PoisonError::into_inner);
        *taken -= 1;
        self.0.freed.notify_one();
    }
}

#[cfg(test)]
#[path = "archive_tests.rs"]
pub(super) mod tests;
