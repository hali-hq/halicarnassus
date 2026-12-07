//! A computer's interactive terminals on its session's worker thread
//! (`Desktop`): attaching, frames put back together from their parts,
//! input sent in order and paced. What the main thread needs (whole frames,
//! handles attached and gone) it takes with the rest of a drain.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use hal_remote_client::terminals::{
    Assembler, Input, InputQueue, MAX_FRAME_MEMORY, check_part, part_bytes,
};
use hal_remote_proto::{
    ReplyResult, Request, Response,
    term::{self as wire, TermFrame, TermFramePart, errors},
};

/// Where the tags of terminal requests start: attaches count up from here,
/// and input replies are tagged with their handle above [`INPUT_TAG`].
/// Mounts are tagged by their handles, which never get this high; paced
/// events (`1 << 62`) and `ListRows` (`1 << 63`) start higher.
pub const ATTACH_TAG: u64 = 1 << 59;
pub const INPUT_TAG: u64 = 1 << 60;
/// Where closes are tagged from, above any attach (`next_tag` never comes
/// near) and below input.
pub const CLOSE_TAG: u64 = ATTACH_TAG + (1 << 58);
/// How many close tags there are before they wrap.
const MAX_CLOSE_TAGS: u64 = 1 << 32;

/// What the main thread hears of a computer's terminals.
#[derive(Debug)]
pub enum TermNews {
    /// `process` in view `view` was attached as `handle`.
    Attached { view: u64, process: String, handle: u64 },
    /// Attaching failed, as the computer said.
    Failed { view: u64, process: String, reason: String },
    /// A whole frame for `handle`. Its memory stays counted until the
    /// main thread has applied or dropped it (with the [`Reservation`]).
    Frame { handle: u64, parts: Vec<TermFrame>, reservation: Reservation },
    /// `handle` ended (gone, or its frames broke): attach again if shown,
    /// after `retry_in` when it says (the worker refuses sooner).
    Gone { handle: u64, retry_in: Option<Duration> },
    /// The connection was replaced: every handle of this computer is gone.
    Reset,
    /// A request of `handle`'s was refused (`busy`, `stale`, …).
    Refused { handle: u64, reason: String },
    /// A `TerminalClose` for `process` went to the computer.
    CloseSent { process: String },
    /// What the computer answered `TerminalClose` for `process` with.
    CloseAnswer { process: String, result: Box<ReplyResult> },
}

/// Whole frames handed to the main thread and not applied yet: their bytes,
/// and how many per handle of each connection (its generation).
#[derive(Debug, Default)]
struct Waiting {
    bytes: usize,
    frames: HashMap<(u64, u64), u64>,
}

/// One whole frame's share of [`Waiting`], given back when it's dropped:
/// once the main thread has applied the frame, or dropped it unapplied.
#[derive(Debug)]
pub struct Reservation {
    /// The connection's generation and the handle.
    key: (u64, u64),
    bytes: usize,
    waiting: Arc<Mutex<Waiting>>,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.bytes -= self.bytes;
        if let Some(frames) = waiting.frames.get_mut(&self.key) {
            *frames -= 1;
            if *frames == 0 {
                waiting.frames.remove(&self.key);
            }
        }
    }
}

/// The terminals of one computer's session.
#[derive(Debug, Default)]
pub struct TermWorker {
    assembler: Assembler,
    input: InputQueue,
    /// Attached handles: the view and process each follows.
    handles: HashMap<u64, (u64, String)>,
    /// Attaches waiting for replies, by tag.
    attaching: HashMap<u64, (u64, String)>,
    next_tag: u64,
    news: Vec<TermNews>,
    /// Parts for handles not heard of yet: the host may send a frame
    /// before its attach reply. Replayed when the reply names the handle.
    early: Vec<TermFrame>,
    early_bytes: usize,
    /// Whole frames the main thread hasn't applied yet.
    waiting: Arc<Mutex<Waiting>>,
    /// The connection is closing (its host contradicted itself): nothing
    /// goes or comes until [`Self::reset`] (the next connection).
    off: bool,
    /// Counts connections: a handle number of an earlier one is another
    /// handle.
    generation: u64,
    /// Frames that broke in a row, by the view and process they were for,
    /// with no delta applied in between: past [`MAX_FAILURES`] it stops
    /// attaching.
    failures: HashMap<(u64, String), u32>,
    /// No attach before then, by view and process: the wait after a frame
    /// broke.
    not_before: HashMap<(u64, String), Instant>,
    /// Closes sent and not answered, by tag (from [`CLOSE_TAG`] up): the
    /// process each asks to end.
    closing: HashMap<u64, String>,
    next_close_tag: u64,
}

/// The wait before attaching again after the `n`th failure in a row, or
/// after frames the window couldn't take in time (`n` 0).
fn retry_delay(n: u32) -> Duration {
    Duration::from_millis(250 << n.min(4))
}

/// The most parts held for handles not heard of yet, and their bytes: a
/// whole frame's worth (the host may send one before its attach reply).
const MAX_EARLY: usize = wire::MAX_FRAME_PARTS as usize;
const MAX_EARLY_BYTES: usize = MAX_FRAME_MEMORY;
/// The most of whole frames waiting for the main thread, in bytes: past it
/// the frame is dropped and its terminal attached again. A host keeps to
/// [`wire::MAX_UNACKED`] frames a handle, so only a stalled window comes
/// near it.
const MAX_WAITING_BYTES: usize = 2 * MAX_FRAME_MEMORY;
/// How many times in a row a terminal's frames may break (refused, past
/// the host's credit) with no delta applied before it stops attaching and
/// says so.
pub const MAX_FAILURES: u32 = 3;
/// What a pane says once it stopped.
pub const GAVE_UP: &str = "This terminal's screen couldn't be shown: the other computer kept \
     sending frames this app can't take. Close the pane and open it again to retry.";
/// Handles a host may give: at most this, so tags made from them stay
/// terminal tags ([`is_terminal_tag`]).
const MAX_HANDLE: u64 = (1 << 60) - 1;

impl TermWorker {
    pub fn take_news(&mut self) -> Vec<TermNews> {
        std::mem::take(&mut self.news)
    }

    pub fn has_news(&self) -> bool {
        !self.news.is_empty()
    }

    /// Ask to follow `process` in view `view`, unless that's under way, or
    /// its frames broke a moment ago.
    pub fn attach(&mut self, view: u64, process: &str) -> Option<(Request, u64)> {
        let key = (view, process.to_owned());
        if self.off
            || self.handles.values().any(|v| *v == key)
            || self.attaching.values().any(|v| *v == key)
        {
            return None;
        }
        // Past its wait (or none): the wait goes.
        if let Some(at) = self.not_before.remove(&key)
            && Instant::now() < at
        {
            self.not_before.insert(key, at);
            return None;
        }
        self.next_tag += 1;
        let tag = ATTACH_TAG + self.next_tag;
        self.attaching.insert(tag, key);
        Some((Request::TerminalAttach { view, process: process.to_owned() }, tag))
    }

    /// Stop following `handle` (its pane went).
    pub fn detach(&mut self, handle: u64) -> Option<Request> {
        self.handles.remove(&handle)?;
        self.input.forget(handle);
        self.assembler.drop_handle(handle);
        Some(Request::TerminalDetach { handle })
    }

    /// `handle`'s pane went: stop following it, and forget its failures and
    /// wait (a pane showing it again starts afresh).
    pub fn release(&mut self, handle: u64) -> Option<Request> {
        if let Some(key) = self.handles.get(&handle) {
            self.failures.remove(key);
            self.not_before.remove(key);
        }
        self.detach(handle)
    }

    /// Stop following every terminal of view `view` (it was unmounted).
    pub fn view_gone(&mut self, view: u64) -> Vec<Request> {
        self.attaching.retain(|_, (v, _)| *v != view);
        self.failures.retain(|(v, _), _| *v != view);
        self.not_before.retain(|(v, _), _| *v != view);
        let mut out = Vec::new();
        while let Some(h) = self.handles.iter().find(|(_, (v, _))| *v == view).map(|(h, _)| *h) {
            out.extend(self.detach(h));
        }
        out
    }

    /// Queue input for `handle` and say what to send now.
    pub fn input(&mut self, handle: u64, input: Input) -> Vec<(Request, u64)> {
        if self.off || !self.handles.contains_key(&handle) {
            return Vec::new();
        }
        self.input.push(handle, input);
        self.next()
    }

    /// `handle` applied frame `rev`, a delta (or a full frame).
    pub fn ack(&mut self, handle: u64, rev: u64, delta: bool) -> Vec<(Request, u64)> {
        if self.off {
            return Vec::new();
        }
        let Some(key) = self.handles.get(&handle) else { return Vec::new() };
        // Following works again: earlier failures are forgiven. Not for a
        // full frame alone: one every reattach brings.
        if delta {
            self.failures.remove(key);
        }
        self.input.ack(handle, rev);
        self.next()
    }

    /// What to send now, tagged.
    pub fn next(&mut self) -> Vec<(Request, u64)> {
        self.input.next().into_iter().map(|(handle, r)| (r, INPUT_TAG + handle)).collect()
    }

    /// A frame part came off the connection: decoded only if its size is
    /// one a host may send. Returns requests to send (a detach when the
    /// frame broke).
    pub fn frame(&mut self, wire: &TermFramePart) -> Vec<(Request, u64)> {
        if self.off {
            return Vec::new();
        }
        let handle = wire.handle;
        let Some(part) = wire.decode() else {
            // Too big, or not a part: for a handle followed, its frames
            // broke; for any other, it goes.
            return self.reattach(handle);
        };
        self.part(part)
    }

    fn part(&mut self, part: TermFrame) -> Vec<(Request, u64)> {
        let handle = part.handle;
        if !self.handles.contains_key(&handle) {
            // Held for an attach under way: checked as it would be then.
            let size = part_bytes(&part);
            if !self.attaching.is_empty()
                && check_part(&part).is_ok()
                && self.early.len() < MAX_EARLY
                && self.early_bytes + size <= MAX_EARLY_BYTES
            {
                self.early_bytes += size;
                self.early.push(part);
            }
            return Vec::new();
        }
        match self.assembler.part(part) {
            Ok(Some(parts)) => {
                let bytes: usize = parts.iter().map(part_bytes).sum();
                let key = (self.generation, handle);
                let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
                let frames = waiting.frames.get(&key).copied().unwrap_or(0);
                // More than the host may send unacknowledged: it ignores
                // credit.
                if frames >= wire::MAX_UNACKED {
                    drop(waiting);
                    return self.reattach(handle);
                }
                // More than the window can have waiting: this app's own
                // stall (a Mac waking), not the host's doing. Dropped and
                // asked for again in a moment, not counted against it.
                if waiting.bytes + bytes > MAX_WAITING_BYTES {
                    drop(waiting);
                    return self.reattach_later(handle, retry_delay(0));
                }
                waiting.bytes += bytes;
                *waiting.frames.entry(key).or_default() += 1;
                drop(waiting);
                let reservation = Reservation { key, bytes, waiting: self.waiting.clone() };
                self.news.push(TermNews::Frame { handle, parts, reservation });
                Vec::new()
            }
            Ok(None) => Vec::new(),
            Err(_) => self.reattach(handle),
        }
    }

    /// `handle`'s frames can't go on (a broken frame, as the main thread or
    /// the assembler found, or past the host's credit): detach, and attach
    /// again after a wait that grows, which brings a full frame; after
    /// [`MAX_FAILURES`] in a row with no delta applied, stop and say so.
    pub fn reattach(&mut self, handle: u64) -> Vec<(Request, u64)> {
        let Some(key) = self.handles.get(&handle).cloned() else { return Vec::new() };
        let failures = self.failures.entry(key.clone()).or_default();
        *failures += 1;
        let failures = *failures;
        if failures > MAX_FAILURES {
            let out = self.detach_tagged(handle);
            self.news.push(TermNews::Gone { handle, retry_in: None });
            self.failures.remove(&key);
            let (view, process) = key;
            self.news.push(TermNews::Failed { view, process, reason: GAVE_UP.to_owned() });
            return out;
        }
        self.reattach_later(handle, retry_delay(failures))
    }

    /// Detach `handle`; its pane attaches again once `wait` is up.
    fn reattach_later(&mut self, handle: u64, wait: Duration) -> Vec<(Request, u64)> {
        let Some(key) = self.handles.get(&handle).cloned() else { return Vec::new() };
        let out = self.detach_tagged(handle);
        self.not_before.insert(key, Instant::now() + wait);
        self.news.push(TermNews::Gone { handle, retry_in: Some(wait) });
        out
    }

    fn detach_tagged(&mut self, handle: u64) -> Vec<(Request, u64)> {
        self.detach(handle).into_iter().map(|r| (r, INPUT_TAG + handle)).collect()
    }

    /// `Event::TerminalGone`.
    pub fn gone(&mut self, handle: u64) {
        if self.detach(handle).is_some() {
            self.news.push(TermNews::Gone { handle, retry_in: None });
        }
    }

    /// Ask the computer to end `process`'s shell (a close settled): the
    /// request and its tag. Earlier attempts keep waiting, so a computer
    /// slower than a retry still has its answer heard; they're forgotten
    /// when the close is over ([`Self::retire`]). None while the connection
    /// is closing.
    pub fn close(&mut self, process: &str) -> Option<(Request, u64)> {
        if self.off {
            return None;
        }
        self.news.push(TermNews::CloseSent { process: process.to_owned() });
        self.next_close_tag = (self.next_close_tag + 1) % MAX_CLOSE_TAGS;
        let tag = CLOSE_TAG + self.next_close_tag;
        self.closing.insert(tag, process.to_owned());
        Some((Request::TerminalClose { process: process.to_owned() }, tag))
    }

    /// Forget the closes of processes `over` says are done: their tags,
    /// for the session to forget too.
    pub fn retire(&mut self, over: impl Fn(&str) -> bool) -> Vec<u64> {
        let tags: Vec<u64> =
            self.closing.iter().filter(|(_, p)| over(p)).map(|(t, _)| *t).collect();
        for tag in &tags {
            self.closing.remove(tag);
        }
        tags
    }

    /// A reply to a terminal request (`tag` at or above [`ATTACH_TAG`]).
    /// Returns what to send next.
    pub fn reply(&mut self, tag: u64, result: ReplyResult) -> Vec<(Request, u64)> {
        if self.off {
            return Vec::new();
        }
        if (CLOSE_TAG..INPUT_TAG).contains(&tag) {
            if let Some(process) = self.closing.remove(&tag) {
                let result = Box::new(result);
                self.news.push(TermNews::CloseAnswer { process, result });
            }
            return Vec::new();
        }
        if tag >= INPUT_TAG {
            let handle = tag - INPUT_TAG;
            self.input.replied(handle);
            if let ReplyResult::Error(reason) = result {
                if reason == errors::GONE {
                    self.gone(handle);
                } else {
                    self.news.push(TermNews::Refused { handle, reason });
                }
            }
            return self.next();
        }
        let Some((view, process)) = self.attaching.remove(&tag) else { return Vec::new() };
        match result {
            // Tags are made from handles: one past them can't be told
            // apart from other replies, so it's refused below.
            ReplyResult::Ok(Response::TerminalAttached { handle }) if handle <= MAX_HANDLE => {
                self.handles.insert(handle, (view, process.clone()));
                self.news.push(TermNews::Attached { view, process, handle });
                let (mine, others): (Vec<_>, Vec<_>) =
                    std::mem::take(&mut self.early).into_iter().partition(|p| p.handle == handle);
                self.early = if self.attaching.is_empty() { Vec::new() } else { others };
                self.early_bytes = self.early.iter().map(part_bytes).sum();
                let mut out = Vec::new();
                for part in mine {
                    out.extend(self.part(part));
                }
                return out;
            }
            ReplyResult::Ok(_) => {
                let reason = "The computer answered something else.".to_owned();
                self.news.push(TermNews::Failed { view, process, reason });
            }
            ReplyResult::Error(reason) => {
                self.news.push(TermNews::Failed { view, process, reason });
            }
        }
        Vec::new()
    }

    /// A new connection (or none): every handle is gone.
    pub fn reset(&mut self) {
        self.handles.clear();
        self.attaching.clear();
        self.input.clear();
        self.assembler.clear();
        self.early.clear();
        self.early_bytes = 0;
        self.failures.clear();
        self.not_before.clear();
        self.closing.clear();
        self.off = false;
        self.generation += 1;
        self.news.push(TermNews::Reset);
    }

    /// The connection is closing: everything goes, and nothing goes or
    /// comes (attach, input, acks, frames) until the next one's
    /// [`Self::reset`].
    pub fn shut(&mut self) {
        self.reset();
        self.off = true;
    }
}

/// Whether a reply's tag is a terminal request's.
pub fn is_terminal_tag(tag: u64) -> bool {
    (ATTACH_TAG..=LAST_TAG).contains(&tag)
}

/// The last tag a terminal request may have.
pub const LAST_TAG: u64 = INPUT_TAG + MAX_HANDLE;

const _: () = assert!(ATTACH_TAG < INPUT_TAG);

#[cfg(test)]
mod tests {
    use hal_remote_proto::term::FrameMeta;

    use super::*;

    fn attached(w: &mut TermWorker) -> u64 {
        attached_as(w, "term-1", 9)
    }

    fn attached_as(w: &mut TermWorker, process: &str, handle: u64) -> u64 {
        let (_, tag) = w.attach(5, process).unwrap();
        assert!(w.attach(5, process).is_none(), "once while under way");
        w.reply(tag, ReplyResult::Ok(Response::TerminalAttached { handle }));
        assert!(matches!(w.take_news()[..], [TermNews::Attached { .. }]));
        handle
    }

    fn part(rev: u64, part: u32, parts: u32) -> TermFrame {
        let meta = (part == 0).then(|| FrameMeta { rows: 1, cols: 2, ..FrameMeta::default() });
        TermFrame { handle: 9, rev, part, parts, meta, ..TermFrame::default() }
    }

    /// As it comes off the connection.
    fn wire(frame: &TermFrame) -> TermFramePart {
        TermFramePart::encode(frame)
    }

    /// A whole frame holding about a megabyte (decoded, as a part's
    /// memory counts).
    fn big(rev: u64, handle: u64) -> TermFrame {
        TermFrame {
            handle,
            rev,
            parts: 1,
            meta: Some(FrameMeta { rows: 1, cols: 2, ..FrameMeta::default() }),
            links: vec!["x".repeat(1 << 20)],
            ..TermFrame::default()
        }
    }

    #[test]
    fn a_frame_before_the_attach_reply_is_kept_for_it() {
        let mut w = TermWorker::default();
        let (_, tag) = w.attach(5, "term-1").unwrap();
        assert!(w.frame(&wire(&part(1, 0, 1))).is_empty());
        // One that breaks the rules on its own isn't kept.
        let mut bad = part(1, 1, 2);
        bad.meta = Some(FrameMeta { rows: 1, cols: 2, ..FrameMeta::default() });
        assert!(w.frame(&wire(&bad)).is_empty());
        assert_eq!(w.early.len(), 1);
        w.reply(tag, ReplyResult::Ok(Response::TerminalAttached { handle: 9 }));
        let news = w.take_news();
        assert!(matches!(news[..], [TermNews::Attached { .. }, TermNews::Frame { handle: 9, .. }]));
    }

    #[test]
    fn a_part_past_the_wire_limit_is_never_decoded_and_breaks_its_frame() {
        let mut w = TermWorker::default();
        let handle = attached(&mut w);
        let sent = w.frame(&wire(&big(1, handle)));
        assert!(matches!(sent[..], [(Request::TerminalDetach { handle: 9 }, _)]), "{sent:?}");
        assert_eq!(w.failures.values().copied().collect::<Vec<_>>(), [1]);
        // For a handle nobody follows: dropped, nothing held.
        let mut w = TermWorker::default();
        w.attach(5, "term-1").unwrap();
        assert!(w.frame(&wire(&big(1, 9))).is_empty());
        assert!(w.early.is_empty());
    }

    #[test]
    fn early_parts_are_bounded_in_bytes() {
        let mut w = TermWorker::default();
        w.attach(5, "term-1").unwrap();
        for rev in 0..64 {
            w.part(big(rev, 9));
        }
        assert!(w.early_bytes <= MAX_EARLY_BYTES);
        assert!(w.early.len() < 64);
    }

    /// Whole frames the window hasn't applied are bounded in bytes across
    /// handles: past it the frame is dropped and asked for again in a
    /// moment, not held against the host (it's this app that stalled).
    #[test]
    fn waiting_frames_are_bounded_in_bytes_without_blaming_the_host() {
        let mut w = TermWorker::default();
        let mut taken = Vec::new();
        let mut overflowed = None;
        'fill: for n in 0..200u64 {
            let handle = attached_as(&mut w, &format!("term-{n}"), 100 + n);
            for rev in 1..=wire::MAX_UNACKED {
                let sent = w.part(big(rev, handle));
                if !sent.is_empty() {
                    overflowed = Some(handle);
                    break 'fill;
                }
                taken.extend(w.take_news());
            }
        }
        let handle = overflowed.expect("bounded");
        assert!(w.waiting.lock().unwrap().bytes <= MAX_WAITING_BYTES);
        assert!(w.failures.is_empty(), "not the host's failure");
        let news = w.take_news();
        assert!(
            news.iter().any(
                |n| matches!(n, TermNews::Gone { handle: h, retry_in: Some(_) } if *h == handle)
            ),
            "{news:?}"
        );
        drop(taken);
        assert_eq!(w.waiting.lock().unwrap().bytes, 0);
    }

    /// Frames the window took but hasn't applied still count: a host that
    /// ignores credit gets its handle dropped (a failure), and the count
    /// goes down only once the window is done with them.
    #[test]
    fn waiting_frames_count_until_the_window_is_done_with_them() {
        let mut w = TermWorker::default();
        attached(&mut w);
        assert!(w.frame(&wire(&part(1, 0, 1))).is_empty());
        assert!(w.frame(&wire(&part(2, 0, 1))).is_empty());
        // Taken by a drain, not applied yet.
        let taken = w.take_news();
        assert_eq!(taken.len(), 2);
        // A third before the acks: past the host's credit.
        let sent = w.frame(&wire(&part(3, 0, 1)));
        assert!(matches!(sent[0].0, Request::TerminalDetach { handle: 9 }), "{sent:?}");
        assert_eq!(w.failures.len(), 1);
        // Applied (dropped): nothing counts any more.
        drop(taken);
        let waiting = w.waiting.lock().unwrap();
        assert_eq!((waiting.bytes, waiting.frames.len()), (0, 0));
    }

    /// A terminal whose frames keep breaking waits longer each time, and
    /// stops after a few tries in a row; only a delta applied forgives
    /// them (every attach brings a full frame).
    #[test]
    fn a_terminal_that_keeps_breaking_waits_then_stops() {
        let mut w = TermWorker::default();
        let mut handle = attached(&mut w);
        let key = (5, "term-1".to_owned());
        let mut waits = Vec::new();
        for round in 1..=MAX_FAILURES + 1 {
            let sent = w.reattach(handle);
            assert!(matches!(sent[..], [(Request::TerminalDetach { .. }, _)]), "{sent:?}");
            let news = w.take_news();
            if round == MAX_FAILURES + 1 {
                assert!(
                    news.iter()
                        .any(|n| matches!(n, TermNews::Failed { reason, .. } if reason == GAVE_UP)),
                    "{news:?}"
                );
                break;
            }
            let Some(TermNews::Gone { retry_in: Some(wait), .. }) = news.first() else {
                panic!("{news:?}");
            };
            waits.push(*wait);
            // Not before the wait is up.
            assert!(w.attach(5, "term-1").is_none());
            w.not_before.clear();
            handle += 1;
            attached_as(&mut w, "term-1", handle);
            // A full frame applied doesn't forgive.
            w.ack(handle, 1, false);
            assert_eq!(w.failures.get(&key), Some(&round));
        }
        assert!(waits.windows(2).all(|p| p[0] < p[1]), "{waits:?}");
        // A delta applied does.
        let mut w = TermWorker::default();
        let handle = attached(&mut w);
        w.reattach(handle);
        w.take_news();
        w.not_before.clear();
        let handle = attached_as(&mut w, "term-1", 10);
        w.ack(handle, 2, true);
        assert!(w.failures.is_empty());
    }

    /// A handle no tag can carry is refused when it's given.
    #[test]
    fn a_handle_past_the_tags_is_refused() {
        let mut w = TermWorker::default();
        let (_, tag) = w.attach(5, "term-1").unwrap();
        w.reply(tag, ReplyResult::Ok(Response::TerminalAttached { handle: u64::MAX }));
        assert!(matches!(w.take_news()[..], [TermNews::Failed { .. }]));
        assert!(w.handles.is_empty());
    }

    #[test]
    fn a_broken_frame_detaches_and_waits() {
        let mut w = TermWorker::default();
        let handle = attached(&mut w);
        assert!(w.frame(&wire(&part(1, 0, 2))).is_empty());
        // Part 1 never came; another frame's did.
        let sent = w.frame(&wire(&part(2, 1, 2)));
        assert!(matches!(sent[..], [(Request::TerminalDetach { handle: 9 }, _)]), "{sent:?}");
        assert!(matches!(w.take_news()[..], [TermNews::Gone { handle: 9, retry_in: Some(_) }]));
        // Its input is gone with it.
        assert!(w.input(handle, Input::Text("x".into())).is_empty());
    }

    /// After the host contradicted itself the connection closes: nothing
    /// of its terminals goes or comes until the next one.
    #[test]
    fn a_shut_worker_does_nothing_until_the_next_connection() {
        let mut w = TermWorker::default();
        let handle = attached(&mut w);
        w.shut();
        assert!(w.attach(5, "term-1").is_none());
        assert!(w.input(handle, Input::Text("x".into())).is_empty());
        assert!(w.frame(&wire(&part(1, 0, 1))).is_empty());
        assert!(w.ack(handle, 1, true).is_empty());
        assert!(w.reply(INPUT_TAG + handle, ReplyResult::Error(errors::BUSY.into())).is_empty());
        assert!(matches!(w.take_news()[..], [TermNews::Reset]));
        w.reset();
        assert!(w.attach(5, "term-1").is_some());
    }

    #[test]
    fn whole_frames_and_acks_go_and_a_new_connection_resets() {
        let mut w = TermWorker::default();
        let handle = attached(&mut w);
        w.frame(&wire(&part(1, 0, 1)));
        let held = w.take_news();
        assert!(matches!(held[..], [TermNews::Frame { handle: 9, .. }]));
        let acks = w.ack(handle, 1, false);
        assert!(
            matches!(acks[..], [(Request::TerminalAck { handle: 9, rev: 1 }, tag)] if tag == INPUT_TAG + 9)
        );
        // A refusal is news; gone ends the handle.
        w.reply(INPUT_TAG + 9, ReplyResult::Error(errors::BUSY.into()));
        assert!(matches!(w.take_news()[..], [TermNews::Refused { .. }]));
        w.reset();
        assert!(matches!(w.take_news()[..], [TermNews::Reset]));
        assert!(w.frame(&wire(&part(2, 0, 1))).is_empty());
        assert!(w.take_news().is_empty(), "frames for a handle of the last connection are dropped");
        // The same handle number on the new connection doesn't inherit the
        // last one's waiting frame.
        attached(&mut w);
        assert!(w.frame(&wire(&part(1, 0, 1))).is_empty());
        assert!(w.frame(&wire(&part(2, 0, 1))).is_empty());
        assert_eq!(w.take_news().len(), 2, "{held:?} still held, and not counted here");
    }

    /// A computer slower than a retry: the first attempt's answer, coming
    /// after the second went, is still heard; once the close is retired,
    /// the second's is no one's.
    #[test]
    fn an_answer_after_a_retry_is_still_heard() {
        let mut w = TermWorker::default();
        let (_, first) = w.close("term-1").unwrap();
        let (_, second) = w.close("term-1").unwrap();
        assert_ne!(first, second);
        let sent = w.take_news();
        assert!(matches!(&sent[..], [TermNews::CloseSent { .. }, TermNews::CloseSent { .. }]));
        let closed =
            Response::TerminalClosed { outcome: hal_remote_proto::term::CloseOutcome::Closed };
        w.reply(first, ReplyResult::Ok(closed.clone()));
        let news = w.take_news();
        assert!(
            matches!(&news[..], [TermNews::CloseAnswer { process, .. }] if process == "term-1"),
            "the first attempt's answer"
        );
        assert_eq!(w.retire(|p| p == "term-1"), [second]);
        w.reply(second, ReplyResult::Ok(closed));
        assert!(w.take_news().is_empty(), "retired");
    }
}
