//! A process's input: two lanes into one writer thread.
//!
//! - The **reply lane** carries the terminal core's answers to the
//!   program's queries (cursor position, device attributes, colours). It's
//!   bounded ([`REPLY_LANE`]) and drained first, so a full user lane never
//!   holds an answer back behind what the user typed.
//! - The **user lane** carries what the user typed, pasted or clicked (and
//!   what plugins write). A paired computer's input on it is bounded
//!   ([`USER_LANE`], [`USER_ENTRIES`]), counting everything queued until the
//!   writer has written it: past the bound its write is refused ([`BUSY`])
//!   whole, so a paste is admitted only if all of it fits. This computer's
//!   own input is never refused for size, as before there were paired
//!   computers: a big local paste queues.

use std::{
    collections::VecDeque,
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};

/// The most queued query replies, in bytes. More are dropped (and logged):
/// a program that asks that much without reading has stopped reading.
pub const REPLY_LANE: usize = 64 * 1024;
/// The most user input a PTY queues before refusing more of a paired
/// computer's, in bytes.
pub const USER_LANE: usize = 512 * 1024;

/// A write the user lane refused: it's full.
pub const BUSY: &str = "busy";

/// The most writes queued on the user lane before a paired computer's is
/// refused, whatever their size.
pub const USER_ENTRIES: usize = 4096;

#[derive(Default)]
struct Lanes {
    replies: VecDeque<Vec<u8>>,
    reply_bytes: usize,
    /// Each with who queued it: a paired computer's handle, or `None`.
    user: VecDeque<(Option<u64>, Vec<u8>)>,
    /// Queued or being written.
    user_bytes: usize,
    /// No more input: the writer ends once both lanes are empty.
    closed: bool,
    /// Remote input is refused (a restart in place is draining the lane).
    frozen: bool,
}

pub struct Stdin {
    lanes: Mutex<Lanes>,
    changed: Condvar,
    /// The user lane's bound for paired computers' input; `None`: none
    /// (piped processes).
    limit: Option<usize>,
}

impl Stdin {
    pub fn new(limit: Option<usize>) -> Self {
        Stdin { lanes: Mutex::default(), changed: Condvar::new(), limit }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Lanes> {
        super::lock(&self.lanes)
    }

    /// Queue user input, whole or not at all.
    pub fn user(&self, data: &[u8]) -> Result<(), &'static str> {
        self.user_from(None, data)
    }

    /// Queue input from `owner` (a paired computer's handle), which
    /// [`Self::purge`] can take back until the writer has it.
    pub fn user_from(&self, owner: Option<u64>, data: &[u8]) -> Result<(), &'static str> {
        if data.is_empty() {
            return Ok(());
        }
        let mut lanes = self.lock();
        if lanes.closed {
            return Err("closed");
        }
        // Only a paired computer's input is bounded: the user's own here
        // queues, as it always did.
        let remote = owner.is_some();
        if remote
            && (self.limit.is_some_and(|limit| lanes.user_bytes + data.len() > limit)
                || lanes.user.len() >= USER_ENTRIES)
        {
            return Err(BUSY);
        }
        lanes.user_bytes += data.len();
        lanes.user.push_back((owner, data.to_vec()));
        drop(lanes);
        self.changed.notify_all();
        Ok(())
    }

    /// Drop what `owner` queued that the writer hasn't taken yet (its
    /// handle ended). Returns the bytes dropped.
    pub fn purge(&self, owner: u64) -> usize {
        let mut lanes = self.lock();
        let mut dropped = 0;
        lanes.user.retain(|(who, data)| {
            let mine = *who == Some(owner);
            if mine {
                dropped += data.len();
            }
            !mine
        });
        lanes.user_bytes -= dropped;
        drop(lanes);
        self.changed.notify_all();
        dropped
    }

    /// Queue a reply to the program's query. False: dropped, the lane is
    /// full or closed.
    pub fn reply(&self, data: &[u8]) -> bool {
        let mut lanes = self.lock();
        if lanes.closed
            || lanes.reply_bytes + data.len() > REPLY_LANE
            || lanes.replies.len() >= USER_ENTRIES
        {
            return false;
        }
        lanes.reply_bytes += data.len();
        lanes.replies.push_back(data.to_vec());
        drop(lanes);
        self.changed.notify_all();
        true
    }

    /// Bytes of user input queued or being written.
    #[cfg(test)]
    pub fn user_bytes(&self) -> usize {
        self.lock().user_bytes
    }

    /// No more input. What's queued is still written.
    pub fn close(&self) {
        self.lock().closed = true;
        self.changed.notify_all();
    }

    /// Waits up to `wait` for the user lane to be written, then drops what's
    /// left of it. Returns the bytes dropped.
    pub fn drain_user(&self, wait: Duration) -> usize {
        let deadline = Instant::now() + wait;
        let mut lanes = self.lock();
        while lanes.user_bytes > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            lanes = self.changed.wait_timeout(lanes, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        let dropped: usize = lanes.user.drain(..).map(|(_, d)| d.len()).sum();
        lanes.user_bytes -= dropped;
        dropped
    }

    /// The next thing to write, replies first: `(is user input, bytes)`.
    /// `None` once closed and empty.
    fn next(&self) -> Option<(bool, Vec<u8>)> {
        let mut lanes = self.lock();
        loop {
            if let Some(reply) = lanes.replies.pop_front() {
                return Some((false, reply));
            }
            if let Some((_, user)) = lanes.user.pop_front() {
                return Some((true, user));
            }
            if lanes.closed {
                return None;
            }
            lanes = self.changed.wait(lanes).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn written(&self, user: bool, len: usize) {
        let mut lanes = self.lock();
        if user {
            lanes.user_bytes -= len;
        } else {
            lanes.reply_bytes -= len;
        }
        drop(lanes);
        self.changed.notify_all();
    }

    /// The writer thread's loop: writes until closed, skipping writes once
    /// one failed (`broken` says so).
    pub fn write_loop(
        &self,
        mut output: impl std::io::Write,
        broken: &std::sync::atomic::AtomicBool,
    ) {
        use std::sync::atomic::Ordering;
        while let Some((user, data)) = self.next() {
            if !broken.load(Ordering::Acquire)
                && output.write_all(&data).and_then(|()| output.flush()).is_err()
            {
                broken.store(true, Ordering::Release);
            }
            self.written(user, data.len());
        }
    }

    /// Whether remote input is refused for now (a restart in place).
    pub fn frozen(&self) -> bool {
        self.lock().frozen
    }

    pub fn freeze(&self) {
        self.lock().frozen = true;
    }

    pub fn thaw(&self) {
        self.lock().frozen = false;
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::Read as _,
        sync::{Arc, atomic::AtomicBool},
    };

    use super::*;
    use crate::processes::eventually;

    /// A writer on a pipe whose other end the test reads (or doesn't).
    fn writer(limit: Option<usize>) -> (Arc<Stdin>, std::io::PipeReader) {
        let stdin = Arc::new(Stdin::new(limit));
        let reader = start(&stdin);
        (stdin, reader)
    }

    /// Starts `stdin`'s writer on a pipe and returns its other end. A test
    /// that fills the user lane first starts it after: a running writer may
    /// have written some already (the pipe takes up to 64 KiB), making room.
    fn start(stdin: &Arc<Stdin>) -> std::io::PipeReader {
        let (reader, pipe) = std::io::pipe().unwrap();
        let lanes = stdin.clone();
        std::thread::spawn(move || lanes.write_loop(pipe, &AtomicBool::new(false)));
        reader
    }

    #[test]
    fn replies_jump_the_queue_and_are_taken_when_the_user_lane_is_full() {
        let stdin = Arc::new(Stdin::new(Some(256 * 1024)));
        for _ in 0..4 {
            stdin.user_from(Some(1), &[b'u'; 64 * 1024]).unwrap();
        }
        assert_eq!(stdin.user_from(Some(1), &[b'u'; 1]), Err(BUSY), "full");
        // Nobody reads: the writer takes the first chunk and blocks on it (or
        // on the second, once the pipe took the first), the rest queue.
        let mut reader = start(&stdin);
        eventually("the writer to take a chunk", || stdin.lock().user.len() < 4);
        assert!(stdin.reply(b"R"), "a reply is still taken");
        let mut got = Vec::new();
        reader.read_to_end_until(&mut got, 4 * 64 * 1024 + 1);
        let at = got.iter().position(|b| *b == b'R').unwrap();
        // It went out right after the chunk being written when it came.
        assert!(at <= 2 * 64 * 1024, "the reply waited behind queued input: {at}");
        assert_eq!(got.len(), 4 * 64 * 1024 + 1);
    }

    #[test]
    fn the_user_lane_counts_until_written() {
        // Bigger than any pipe's buffer: with nobody reading, the writer
        // stays in the middle of it.
        const BIG: usize = 1 << 20;
        let stdin = Arc::new(Stdin::new(Some(BIG)));
        stdin.user_from(Some(1), &vec![0; BIG]).unwrap();
        assert_eq!(stdin.user_from(Some(1), b"x"), Err(BUSY), "counted while queued");
        let mut reader = start(&stdin);
        eventually("the writer to take it", || stdin.lock().user.is_empty());
        assert_eq!(stdin.user_from(Some(1), b"x"), Err(BUSY), "counted while written");
        let mut got = Vec::new();
        reader.read_to_end_until(&mut got, BIG);
        eventually("the count to drop", || stdin.user_bytes() == 0);
        stdin.user_from(Some(1), b"x").unwrap();
        // Unbounded without a limit.
        let (piped, _reader) = writer(None);
        piped.user_from(Some(1), &vec![0; USER_LANE * 2]).unwrap();
    }

    /// This computer's own input is never refused for size or count: a big
    /// local paste queues, as before paired computers.
    #[test]
    fn local_input_is_never_refused_for_size() {
        let (stdin, _reader) = writer(Some(USER_LANE));
        stdin.user(&vec![b'x'; USER_LANE * 2]).unwrap();
        for _ in 0..USER_ENTRIES + 1 {
            stdin.user(b"k").unwrap();
        }
        // A paired computer's waits for room.
        assert_eq!(stdin.user_from(Some(1), b"r"), Err(BUSY));
    }

    #[test]
    fn a_handles_queued_input_is_purged_and_entries_are_bounded() {
        let (stdin, _reader) = writer(None);
        // The writer blocks on the first; the rest wait.
        stdin.user_from(Some(1), &vec![0; 1 << 20]).unwrap();
        // Until the writer has taken it.
        eventually("the writer to take it", || stdin.lock().user.is_empty());
        stdin.user_from(Some(1), b"one").unwrap();
        stdin.user_from(Some(2), b"two").unwrap();
        stdin.user_from(None, b"local").unwrap();
        assert_eq!(stdin.purge(1), 3, "not what the writer took");
        // Empty writes are no entries.
        stdin.user(b"").unwrap();
        let mut refused = false;
        for _ in 0..USER_ENTRIES + 1 {
            if stdin.user_from(Some(3), b"x") == Err(BUSY) {
                refused = true;
                break;
            }
        }
        assert!(refused, "entries are bounded too");
    }

    #[test]
    fn draining_waits_then_drops_whats_left() {
        let (stdin, _reader) = writer(None);
        // Bigger than a pipe's buffer, with nobody reading.
        stdin.user(&vec![0; 1 << 20]).unwrap();
        // Not before the writer has the big one: else both are left.
        eventually("the writer to take it", || stdin.lock().user.is_empty());
        stdin.user(b"left").unwrap();
        let started = Instant::now();
        assert_eq!(stdin.drain_user(Duration::from_millis(100)), 4);
        assert!(started.elapsed() >= Duration::from_millis(100));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    trait ReadUntil {
        fn read_to_end_until(&mut self, out: &mut Vec<u8>, len: usize);
    }

    impl ReadUntil for std::io::PipeReader {
        fn read_to_end_until(&mut self, out: &mut Vec<u8>, len: usize) {
            let mut buf = [0u8; 8192];
            while out.len() < len {
                let n = self.read(&mut buf).unwrap();
                assert!(n > 0);
                out.extend_from_slice(&buf[..n]);
            }
        }
    }
}
