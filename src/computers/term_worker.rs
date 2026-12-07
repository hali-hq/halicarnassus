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
/// Where closes and their status queries are tagged from, above any attach
/// (`next_tag` never comes near) and below input.
pub const CLOSE_TAG: u64 = ATTACH_TAG + (1 << 58);
/// How many close tags there are before they wrap.
const MAX_CLOSE_TAGS: u64 = 1 << 32;
/// The most terminals of one computer this device keeps a hold for: a new
/// one past it takes the place of the oldest, preferring one neither shown
/// nor being closed ([`TermWorker::make_room`]).
pub const MAX_GRANTED: usize = 256;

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
    /// The reply to the newest attach of `process`: the hold it gave this
    /// device (none: forget any cached one), in the run the computer had
    /// said it's in when the reply came (`boot`; none if it hadn't yet).
    /// Replies to older attaches never say. A newest attach given up
    /// (its view unmounted) says none.
    Hold { process: String, hold: Option<u64>, boot: Option<String> },
    /// What the computer answered `TerminalClose` (or, `status`,
    /// `TerminalCloseStatus`) `close` with.
    CloseAnswer { close: String, status: bool, result: Box<ReplyResult> },
    /// Close `close` was refused here before it ever went: its hold isn't
    /// this device's any more ([`TermWorker::close`]). Nothing changed on
    /// the computer.
    CloseRefused { close: String },
}

/// A close request waiting for its answer.
#[derive(Debug)]
struct Closing {
    close: String,
    /// A status query, not a close.
    status: bool,
    /// Counts this worker's close requests (never wraps): the lowest of a
    /// close's is its first attempt.
    seq: u64,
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
    /// The newest attach asked for each process, by its tag: only its
    /// reply says what hold this device has ([`TermNews::Hold`]).
    newest: HashMap<String, u64>,
    /// Closes and status queries sent and not answered, by tag (from
    /// [`CLOSE_TAG`] up): for each close and kind, its first attempt and
    /// its latest, so a slow computer's answer to the first still counts.
    closing: HashMap<u64, Closing>,
    next_close_tag: u64,
    next_close_seq: u64,
    /// The hold each process's newest attach gave, as this worker last
    /// heard (across connections): a close goes only for it, whatever the
    /// main thread hasn't heard yet ([`Self::close`]).
    /// Each with its generation and when it was given (a count), oldest
    /// lowest.
    granted: HashMap<String, (u64, u64)>,
    next_grant: u64,
    /// The computer's run every [`Self::granted`] hold came in: a new run
    /// confirmed ([`Self::run_known`]) takes them all.
    granted_run: Option<String>,
    /// The closes that have gone at least once (until they're retired),
    /// with the process, generation and run each spends: a close refused
    /// here before it ever went is answered at once, and a decided answer
    /// spends its grant.
    went: HashMap<String, (String, u64, String)>,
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

    /// Tests: how many terminals this worker keeps a hold for.
    #[cfg(test)]
    pub fn granted_len(&self) -> usize {
        self.granted.len()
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
        self.newest.insert(process.to_owned(), tag);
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
    /// A newest attach given up this way never says what it holds: what
    /// an older one held isn't this device's to spend any more.
    pub fn view_gone(&mut self, view: u64) -> Vec<Request> {
        let dropped: Vec<(u64, String)> = (self.attaching.iter())
            .filter(|(_, (v, _))| *v == view)
            .map(|(tag, (_, process))| (*tag, process.clone()))
            .collect();
        for (tag, process) in dropped {
            self.attaching.remove(&tag);
            if let std::collections::hash_map::Entry::Occupied(newest) = self.newest.entry(process)
                && *newest.get() == tag
            {
                let (process, _) = newest.remove_entry();
                self.revoke(process);
            }
        }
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

    /// The computer said it's in run `boot`: holds from any other run are
    /// no one's (its shells ended with it). The same run keeps them, across
    /// connections.
    pub fn run_known(&mut self, boot: &str) {
        if self.granted_run.as_deref() != Some(boot) {
            self.granted.clear();
            self.granted_run = Some(boot.to_owned());
        }
    }

    /// Room for a hold of `process`: at [`MAX_GRANTED`], the oldest goes,
    /// preferring one no pane follows and no close spends. Its terminal
    /// then only detaches when closed.
    fn make_room(&mut self, process: &str) {
        if self.granted.len() < MAX_GRANTED || self.granted.contains_key(process) {
            return;
        }
        let busy = |p: &str| {
            self.handles.values().any(|(_, h)| h == p) || self.went.values().any(|w| w.0 == p)
        };
        let oldest =
            (self.granted.iter()).min_by_key(|(p, (_, at))| (busy(p), *at)).map(|(p, _)| p.clone());
        if let Some(oldest) = oldest {
            log!("[computers] too many terminals held on one computer: {oldest} only detaches now");
            self.revoke(oldest);
        }
    }

    /// What an older attach of `process` held is no longer this device's:
    /// here at once, and on the main thread when it takes the news.
    fn revoke(&mut self, process: String) {
        self.granted.remove(&process);
        self.news.push(TermNews::Hold { process, hold: None, boot: None });
    }

    /// Send `request`, a `TerminalClose` or `TerminalCloseStatus` for
    /// `close`: tagged so its answer comes back as
    /// [`TermNews::CloseAnswer`]. None while the connection is closing, or
    /// for a close of a hold this worker no longer has (the main thread
    /// may not have heard yet): one that never went is answered
    /// [`TermNews::CloseRefused`] at once.
    /// The tags of `close`'s attempts this one supersedes come back to be
    /// forgotten by the session too: of each kind (close, status query),
    /// only the first attempt and the latest wait.
    pub fn close(&mut self, close: &str, request: Request) -> Option<(Request, u64, Vec<u64>)> {
        if self.off {
            return None;
        }
        if let Request::TerminalClose { process, generation, boot, .. } = &request
            && (self.granted.get(process).map(|g| &g.0) != Some(generation)
                || self.granted_run.as_ref() != Some(boot))
        {
            if !self.went.contains_key(close) {
                self.news.push(TermNews::CloseRefused { close: close.to_owned() });
            }
            return None;
        }
        if let Request::TerminalClose { process, generation, boot, .. } = &request {
            self.went.insert(close.to_owned(), (process.clone(), *generation, boot.clone()));
        }
        let status = matches!(request, Request::TerminalCloseStatus { .. });
        let same = |c: &Closing| c.close == close && c.status == status;
        let first = self.closing.values().filter(|c| same(c)).map(|c| c.seq).min();
        let retired: Vec<u64> = (self.closing.iter())
            .filter(|(_, c)| same(c) && Some(c.seq) != first)
            .map(|(t, _)| *t)
            .collect();
        for tag in &retired {
            self.closing.remove(tag);
        }
        self.next_close_tag = (self.next_close_tag + 1) % MAX_CLOSE_TAGS;
        self.next_close_seq += 1;
        let tag = CLOSE_TAG + self.next_close_tag;
        let seq = self.next_close_seq;
        self.closing.insert(tag, Closing { close: close.to_owned(), status, seq });
        Some((request, tag, retired))
    }

    /// Forget the requests of closes `gone` says are over: their tags, for
    /// the session to forget too.
    pub fn retire(&mut self, gone: impl Fn(&str) -> bool) -> Vec<u64> {
        self.went.retain(|c, _| !gone(c));
        let tags: Vec<u64> =
            self.closing.iter().filter(|(_, c)| gone(&c.close)).map(|(t, _)| *t).collect();
        for tag in &tags {
            self.closing.remove(tag);
        }
        tags
    }

    /// A reply to a terminal request (`tag` at or above [`ATTACH_TAG`]),
    /// while the computer has said it's in run `boot` (none: not yet).
    /// Returns what to send next.
    pub fn reply(
        &mut self,
        tag: u64,
        result: ReplyResult,
        boot: Option<&str>,
    ) -> Vec<(Request, u64)> {
        if self.off {
            return Vec::new();
        }
        if (CLOSE_TAG..INPUT_TAG).contains(&tag) {
            if let Some(Closing { close, status, .. }) = self.closing.remove(&tag) {
                // Decided: the generation it spent is no one's any more (a
                // newer one given meanwhile stays).
                if super::term_close::outcome_of(&result, status).1
                    && let Some((process, generation, boot)) = self.went.get(&close)
                    && self.granted_run.as_ref() == Some(boot)
                    && let std::collections::hash_map::Entry::Occupied(granted) =
                        self.granted.entry(process.clone())
                    && granted.get().0 == *generation
                {
                    granted.remove();
                }
                let result = Box::new(result);
                self.news.push(TermNews::CloseAnswer { close, status, result });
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
        let newest = match self.newest.entry(process.clone()) {
            std::collections::hash_map::Entry::Occupied(e) if *e.get() == tag => {
                e.remove();
                true
            }
            _ => false,
        };
        match result {
            // Tags are made from handles: one past them can't be told
            // apart from other replies, so it's refused below.
            ReplyResult::Ok(Response::TerminalAttached { handle, hold })
                if handle <= MAX_HANDLE =>
            {
                if newest {
                    // Bound to a run known now, and within the bound, or
                    // nothing.
                    if let Some(boot) = boot {
                        self.run_known(boot);
                    }
                    let hold = hold.filter(|_| boot.is_some());
                    match hold {
                        Some(generation) => {
                            self.make_room(&process);
                            self.next_grant += 1;
                            self.granted.insert(process.clone(), (generation, self.next_grant))
                        }
                        None => self.granted.remove(&process),
                    };
                    let boot = boot.filter(|_| hold.is_some()).map(str::to_owned);
                    self.news.push(TermNews::Hold { process: process.clone(), hold, boot });
                }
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
            // The newest attach failed: what an older one held is no
            // longer this device's to spend.
            _ if newest => {
                self.revoke(process.clone());
                let reason = match result {
                    ReplyResult::Error(reason) => reason,
                    ReplyResult::Ok(_) => "The computer answered something else.".to_owned(),
                };
                self.news.push(TermNews::Failed { view, process, reason });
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
        // A hold the last connection gave that the main thread hasn't
        // taken is no authority on this one, and what it replaced isn't
        // either: it's taken as a revocation. So is a newest attach the
        // connection never answered, as when its view unmounts.
        for news in &mut self.news {
            if let TermNews::Hold { process, hold, boot } = news
                && hold.is_some()
            {
                *hold = None;
                *boot = None;
                self.granted.remove(process);
            }
        }
        for process in std::mem::take(&mut self.newest).into_keys() {
            self.revoke(process);
        }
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

    /// What the worker said, but the holds (`TermNews::Hold`), which
    /// `term_close`'s tests cover.
    fn news(w: &mut TermWorker) -> Vec<TermNews> {
        let mut news = w.take_news();
        news.retain(|n| !matches!(n, TermNews::Hold { .. }));
        news
    }

    fn attached(w: &mut TermWorker) -> u64 {
        attached_as(w, "term-1", 9)
    }

    fn attached_as(w: &mut TermWorker, process: &str, handle: u64) -> u64 {
        let (_, tag) = w.attach(5, process).unwrap();
        assert!(w.attach(5, process).is_none(), "once while under way");
        w.reply(tag, ReplyResult::Ok(Response::TerminalAttached { handle, hold: None }), None);
        assert!(matches!(news(w)[..], [TermNews::Attached { .. }]));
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
        w.reply(tag, ReplyResult::Ok(Response::TerminalAttached { handle: 9, hold: None }), None);
        let news = news(&mut w);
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
                taken.extend(news(&mut w));
            }
        }
        let handle = overflowed.expect("bounded");
        assert!(w.waiting.lock().unwrap().bytes <= MAX_WAITING_BYTES);
        assert!(w.failures.is_empty(), "not the host's failure");
        let news = news(&mut w);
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
        let taken = news(&mut w);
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
            let news = news(&mut w);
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
        news(&mut w);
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
        w.reply(
            tag,
            ReplyResult::Ok(Response::TerminalAttached { handle: u64::MAX, hold: None }),
            None,
        );
        assert!(matches!(news(&mut w)[..], [TermNews::Failed { .. }]));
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
        assert!(matches!(news(&mut w)[..], [TermNews::Gone { handle: 9, retry_in: Some(_) }]));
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
        assert!(
            w.reply(INPUT_TAG + handle, ReplyResult::Error(errors::BUSY.into()), None).is_empty()
        );
        assert!(matches!(news(&mut w)[..], [TermNews::Reset]));
        w.reset();
        assert!(w.attach(5, "term-1").is_some());
    }

    #[test]
    fn whole_frames_and_acks_go_and_a_new_connection_resets() {
        let mut w = TermWorker::default();
        let handle = attached(&mut w);
        w.frame(&wire(&part(1, 0, 1)));
        let held = news(&mut w);
        assert!(matches!(held[..], [TermNews::Frame { handle: 9, .. }]));
        let acks = w.ack(handle, 1, false);
        assert!(
            matches!(acks[..], [(Request::TerminalAck { handle: 9, rev: 1 }, tag)] if tag == INPUT_TAG + 9)
        );
        // A refusal is news; gone ends the handle.
        w.reply(INPUT_TAG + 9, ReplyResult::Error(errors::BUSY.into()), None);
        assert!(matches!(news(&mut w)[..], [TermNews::Refused { .. }]));
        w.reset();
        assert!(matches!(news(&mut w)[..], [TermNews::Reset]));
        assert!(w.frame(&wire(&part(2, 0, 1))).is_empty());
        assert!(news(&mut w).is_empty(), "frames for a handle of the last connection are dropped");
        // The same handle number on the new connection doesn't inherit the
        // last one's waiting frame.
        attached(&mut w);
        assert!(w.frame(&wire(&part(1, 0, 1))).is_empty());
        assert!(w.frame(&wire(&part(2, 0, 1))).is_empty());
        assert_eq!(news(&mut w).len(), 2, "{held:?} still held, and not counted here");
    }
}
