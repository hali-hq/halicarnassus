//! What a connection gets beyond the base protocol, by what its hello asked
//! for and this Mac granted (`hal_remote_proto`'s "Features"): items with
//! their meta, details on demand, and opening a thread apart from marking it
//! seen. Everything here takes the connection's [`Granted`], for an open,
//! earlier items and live deltas alike, so an older phone on the same Mac
//! gets exactly what it got before.

use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use hal_remote_proto::{self as proto, Feature};

use super::convert::{self, Images};
use crate::thread::Item;

/// What a connection was granted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per protocol feature, each granted on its own"
)]
pub(super) struct Granted {
    /// [`proto::Item::meta`] on every item it's sent.
    pub rich: bool,
    /// [`proto::Request::ItemDetail`].
    pub detail: bool,
    /// [`proto::Request::OpenThread`] doesn't mark seen: the client sends
    /// [`proto::Request::MarkSeen`].
    pub seen_apart: bool,
    /// Every [`proto::Event::Notify`], whether or not this Mac's user is at
    /// it ([`Feature::AllAlerts`]): the client has its own audience policy.
    pub all_alerts: bool,
    /// The client is another computer running Halicarnassus, not a phone
    /// ([`Feature::Computer`]).
    pub computer: bool,
    /// The client may use this Mac's panels ([`Feature::DesktopViews`],
    /// granted to a device paired as a computer).
    pub desktop: bool,
    /// Interactive terminals ([`Feature::TerminalInput`], only with
    /// `desktop`).
    pub terminals: bool,
    /// Opening terminals ([`Feature::TerminalCreate`], only with
    /// `terminals`).
    pub create: bool,
    /// Desktop views' payload events ([`Feature::DesktopEvents`]).
    pub desktop_events: bool,
    /// The archive's requests and [`proto::Event::ArchivedChanged`]
    /// ([`Feature::ThreadArchive`]).
    pub archive: bool,
    /// Conversations with no project ([`Feature::Projectless`]): the "No
    /// project" group, its threads, their archive entries and alerts, and
    /// starting one.
    pub projectless: bool,
    /// Forwarded `hal` commands and replies back ([`Feature::HalCommands`],
    /// only with `desktop`).
    pub hal: bool,
    /// The desktop can place panes for agent turns it started.
    pub panes: bool,
    /// Secret requests shown as a password box
    /// ([`Feature::SecretRequests`]).
    pub secrets: bool,
    /// The composer's lists ([`Feature::Completion`]).
    pub completion: bool,
    /// Thread actions ([`Feature::ThreadOps`]): [`proto::Request::ThreadOp`]
    /// and [`proto::ItemMeta::forkable`].
    pub thread_ops: bool,
    /// Approval cards and the app's own notifications
    /// ([`Feature::Approvals`]).
    pub approvals: bool,
    /// Adding and removing project folders ([`Feature::Projects`]).
    pub projects: bool,
    /// PDFs served whole ([`Feature::Documents`]).
    pub documents: bool,
    /// [`proto::Event::ThreadsListed`] after the start's threads
    /// ([`Feature::ThreadsListed`]).
    pub threads_listed: bool,
    pub mentions: bool,
    /// A new thread's role ([`Feature::Roles`]).
    pub roles: bool,
}

impl Granted {
    pub(super) fn of(features: &[Feature]) -> Self {
        Granted {
            rich: features.contains(&Feature::RichItems),
            detail: features.contains(&Feature::ItemDetail),
            seen_apart: features.contains(&Feature::SeenApart),
            all_alerts: features.contains(&Feature::AllAlerts),
            computer: features.contains(&Feature::Computer),
            desktop: features.contains(&Feature::DesktopViews),
            terminals: features.contains(&Feature::TerminalInput),
            create: features.contains(&Feature::TerminalCreate),
            desktop_events: features.contains(&Feature::DesktopEvents),
            archive: features.contains(&Feature::ThreadArchive),
            projectless: features.contains(&Feature::Projectless),
            panes: features.contains(&Feature::AgentPanes),
            hal: features.contains(&Feature::HalCommands),
            secrets: features.contains(&Feature::SecretRequests),
            completion: features.contains(&Feature::Completion),
            thread_ops: features.contains(&Feature::ThreadOps),
            approvals: features.contains(&Feature::Approvals),
            projects: features.contains(&Feature::Projects),
            documents: features.contains(&Feature::Documents),
            threads_listed: features.contains(&Feature::ThreadsListed),
            mentions: features.contains(&Feature::Mentions),
            roles: features.contains(&Feature::Roles),
        }
    }

    /// Whether opening a thread marks it seen: looking at it on the phone is
    /// looking at it, unless the client said it says so itself.
    pub(super) fn open_marks_seen(self) -> bool {
        !self.seen_apart
    }
}

/// Items `range` of a thread's `history` (with revisions `revs`), as a
/// connection granted `granted` gets them.
pub(super) fn items(
    history: &[Item],
    revs: &[u64],
    range: Range<usize>,
    cwd: &Path,
    images: &mut Images,
    granted: Granted,
) -> Vec<proto::Item> {
    let start = range.start;
    history[range]
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let ix = start + i;
            if granted.rich {
                let rev = revs.get(ix).copied().unwrap_or_default();
                let (mut out, meta) = convert::item_with_meta(item, ix, rev, cwd, images);
                out.meta = Some(meta);
                out
            } else {
                convert::item(item, ix, cwd, images)
            }
        })
        .collect()
}

/// An item that changed, converted once for every connection: its meta
/// only when a rich connection has its thread open.
pub(super) struct Changed {
    pub item: proto::Item,
    pub meta: Option<Box<proto::ItemMeta>>,
}

/// The delta for one connection that was last sent revisions `sent` of
/// `thread`, now at `revs`: the changed items it lacks, with their meta if
/// it's `rich`. `None` when it lacks nothing. Brings `sent` up to date.
pub(super) fn delta(
    thread: &str,
    sent: &mut Vec<u64>,
    revs: &[u64],
    changed: &[Changed],
    rich: bool,
) -> Option<proto::Event> {
    let items: Vec<proto::Item> = changed
        .iter()
        .filter(|c| {
            let ix = usize::try_from(c.item.ix).unwrap_or(usize::MAX);
            sent.get(ix) != revs.get(ix)
        })
        .map(|c| {
            let mut item = c.item.clone();
            if rich {
                item.meta.clone_from(&c.meta);
            }
            item
        })
        .collect();
    if items.is_empty() && sent.len() == revs.len() {
        return None;
    }
    sent.clear();
    sent.extend_from_slice(revs);
    Some(proto::Event::Items { thread: thread.to_owned(), items, len: revs.len() as u64 })
}

/// A detail's whole text, written out once ([`DetailStep::Write`]) and held
/// for the chunks after the first, so a big input isn't written out again
/// for each of them. Only the latest: it goes once its last chunk is sent,
/// the next fetch's replaces it, or its connection closes. Cut just past
/// [`proto::MAX_DETAIL`] ([`held_text`]), so it never holds much more.
pub(super) struct HeldDetail {
    pub conn: u64,
    pub thread: String,
    pub item: u64,
    pub rev: u64,
    pub part: proto::DetailPart,
    pub text: Arc<str>,
}

impl HeldDetail {
    pub fn is_for(&self, conn: u64, request: &proto::DetailRequest) -> bool {
        self.conn == conn
            && self.thread == request.thread
            && self.item == request.item
            && self.rev == request.rev
            && self.part == request.part
    }
}

/// What answers a detail request.
pub(super) enum DetailStep {
    Chunk(proto::DetailChunk),
    /// Write this out as JSON (off the main thread), then cut the chunk
    /// from it ([`chunk_of`]) and hold it for the next.
    Write(serde_json::Value),
}

/// A chunk of an item's detail ([`proto::Request::ItemDetail`]), from the
/// thread's `history` with revisions `revs`. `held`: the detail's text
/// already written out, for this request's item, revision and part.
pub(super) fn detail_chunk(
    history: &[Item],
    revs: &[u64],
    request: &proto::DetailRequest,
    held: Option<&str>,
) -> Result<DetailStep, String> {
    let ix = history
        .iter()
        .position(|item| item.id == request.item)
        .ok_or("That item isn't in the thread.")?;
    let rev = revs.get(ix).copied().unwrap_or_default();
    if rev != request.rev {
        return Err("The item changed since: ask again for it as it is now.".into());
    }
    if let Some(text) = held {
        return chunk_of(text, request).map(DetailStep::Chunk);
    }
    match convert::item_detail(&history[ix], request.part)? {
        convert::Detail::Text(text) => chunk_of(text, request).map(DetailStep::Chunk),
        convert::Detail::Json(value) => Ok(DetailStep::Write(value)),
    }
}

/// The chunk of a detail's whole `text` that `request` asks for. The
/// caller checked its revision.
pub(super) fn chunk_of(
    text: &str,
    request: &proto::DetailRequest,
) -> Result<proto::DetailChunk, String> {
    let truncated = text.len() > proto::MAX_DETAIL;
    let total = floor_boundary(text, proto::MAX_DETAIL);
    let offset = usize::try_from(request.offset).unwrap_or(usize::MAX);
    if offset > total || !text.is_char_boundary(offset) {
        return Err("That's not where a chunk of it starts.".into());
    }
    let end = floor_boundary(text, (offset + proto::DETAIL_CHUNK).min(total));
    Ok(proto::DetailChunk {
        item: request.item,
        rev: request.rev,
        part: request.part,
        offset: request.offset,
        text: text.get(offset..end).ok_or("That's not where a chunk of it starts.")?.to_owned(),
        total: total as u64,
        truncated,
    })
}

/// A detail's text written out, to hold: cut at the first character
/// boundary past [`proto::MAX_DETAIL`], which still says it was cut short.
pub(super) fn held_text(mut text: String) -> Arc<str> {
    if text.len() > proto::MAX_DETAIL + 1 {
        let mut end = proto::MAX_DETAIL + 1;
        while !text.is_char_boundary(end) {
            end += 1;
        }
        text.truncate(end);
    }
    text.into()
}

/// The last character boundary of `text` at or before `at`.
fn floor_boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thread::{ItemKind, ToolCall, ToolOutput};

    fn tool(id: u64, output: &str) -> Item {
        Item {
            id,
            kind: ItemKind::Tool(Box::new(ToolCall {
                id: format!("toolu_{id}"),
                name: "Bash".into(),
                partial_input: String::new(),
                input: serde_json::json!({"command": "cargo test"}),
                output: Some(ToolOutput { content: output.into(), is_error: false }),
                permission: None,
                subagent: Vec::new(),
                answers: None,
                expanded: false,
            })),
            at: Some(1),
            fork_from: None,
            message: None,
            git: None,
            turn_id: Some("turn-1".into()),
        }
    }

    fn request(rev: u64, offset: u64) -> proto::DetailRequest {
        proto::DetailRequest {
            thread: "t".into(),
            item: 7,
            rev,
            part: proto::DetailPart::ToolOutput,
            offset,
        }
    }

    /// The chunk `request` asks for, of an output (written out at once).
    fn chunk(
        history: &[Item],
        revs: &[u64],
        request: &proto::DetailRequest,
    ) -> Result<proto::DetailChunk, String> {
        match detail_chunk(history, revs, request, None)? {
            DetailStep::Chunk(chunk) => Ok(chunk),
            DetailStep::Write(_) => panic!("an output is never written out"),
        }
    }

    #[test]
    fn only_a_rich_connection_gets_meta() {
        let history = [tool(7, "ok")];
        let mut images = Images::default();
        let cwd = Path::new("/repo");
        let plain = items(&history, &[3], 0..1, cwd, &mut images, Granted::default());
        assert!(plain[0].meta.is_none());
        let rich = Granted::of(&[Feature::RichItems]);
        let items = items(&history, &[3], 0..1, cwd, &mut images, rich);
        let meta = items[0].meta.as_ref().unwrap();
        assert_eq!((meta.rev, meta.label.as_str()), (3, "cargo test"));
        assert_eq!(meta.tool.as_ref().unwrap().output_bytes, Some(2));
        assert_eq!(meta.turn.as_deref(), Some("turn-1"));
        // Besides `meta`, both are the same.
        assert_eq!(proto::Item { meta: None, ..items[0].clone() }, plain[0]);
    }

    #[test]
    fn details_come_in_chunks_of_the_revision_asked_for() {
        let big = "é".repeat(proto::DETAIL_CHUNK); // two bytes each
        let history = [tool(7, &big)];
        let first = chunk(&history, &[4], &request(4, 0)).unwrap();
        assert_eq!(first.total, big.len() as u64);
        assert_eq!(first.text.len(), proto::DETAIL_CHUNK);
        assert!(!first.done() && !first.truncated);
        let second = chunk(&history, &[4], &request(4, first.text.len() as u64)).unwrap();
        assert!(second.done());
        assert_eq!(first.text + &second.text, big);
        // Another revision, or not a boundary: refused.
        assert!(chunk(&history, &[5], &request(4, 0)).is_err());
        assert!(chunk(&history, &[4], &request(4, 1)).is_err());
    }

    #[test]
    fn details_stop_at_the_cap() {
        let huge = "x".repeat(proto::MAX_DETAIL + 10);
        let history = [tool(7, &huge)];
        let chunk = chunk(&history, &[1], &request(1, 0)).unwrap();
        assert!(chunk.truncated);
        assert_eq!(chunk.total, proto::MAX_DETAIL as u64);
        // What's held for the next chunks keeps no more than that.
        let held = held_text(huge);
        assert_eq!(held.len(), proto::MAX_DETAIL + 1);
        assert_eq!(chunk_of(&held, &request(1, 0)).unwrap(), chunk);
    }

    #[test]
    fn an_input_is_written_out_once_then_cut_from_what_is_held() {
        let history = [tool(7, "ok")];
        let input = proto::DetailRequest { part: proto::DetailPart::ToolInput, ..request(4, 0) };
        let Ok(DetailStep::Write(value)) = detail_chunk(&history, &[4], &input, None) else {
            panic!("an input is written out off the main thread")
        };
        let text = value.to_string();
        let first = chunk_of(&text, &input).unwrap();
        assert!(first.done() && first.text == r#"{"command":"cargo test"}"#);
        // What's held answers without writing it out again; a new revision doesn't.
        let Ok(DetailStep::Chunk(again)) = detail_chunk(&history, &[4], &input, Some(&text)) else {
            panic!()
        };
        assert_eq!(again, first);
        assert!(detail_chunk(&history, &[5], &input, Some(&text)).is_err());
    }
}
