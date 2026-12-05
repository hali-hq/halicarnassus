//! What a PTY's reader thread (which owns its [`TermCore`]) shares with
//! the rest of the app: the latest published screen and who follows it,
//! the input modes, requests for the reader (resize, palette), and the
//! clipboard writes it found.

use std::{
    collections::VecDeque,
    os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use super::{
    size::{Side, SizeArbiter},
    term_core::{Screen, Size, TermCore},
};
use crate::ui::terminal::colors::Palette;

/// The most often a followed terminal publishes a screen.
pub const PUBLISH_EVERY: Duration = Duration::from_millis(8);
/// The most clipboard writes one PTY delivers per second to a paired
/// computer; the newest of the rest wins. This computer's own aren't
/// limited.
pub const CLIPBOARD_PER_SECOND: usize = 4;

/// Called (on the reader thread) when a new screen is published.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// A program's clipboard write (OSC 52), for the main thread to deliver to
/// `owner` only, and only if it's still the owner at `generation`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardWrite {
    /// Who was active on the terminal (`None`: no one yet).
    pub owner: Option<Side>,
    pub generation: u64,
    pub text: String,
}

/// What the main thread asks of the reader, applied before its next read.
#[derive(Default)]
pub struct Inbox {
    pub resize: Option<Size>,
    pub palette: Option<Palette>,
    pub cell_px: Option<(u16, u16)>,
    /// Publish now (a new subscriber wants a screen).
    pub publish: bool,
}

pub struct TermShared {
    /// [`hal_remote_proto::term::mode`] bits, as of the last slice.
    modes: AtomicU64,
    uncertain: AtomicBool,
    subscribers: Mutex<Vec<(u64, Waker)>>,
    next_subscriber: AtomicU64,
    latest: Mutex<Option<Arc<Screen>>>,
    inbox: Mutex<Inbox>,
    clipboard: Mutex<Option<ClipboardWrite>>,
    /// Who decides the size, and so gets the clipboard.
    arbiter: Mutex<SizeArbiter>,
    /// Written to wake the reader; it polls the other end with the PTY.
    wake_write: OwnedFd,
    wake_read: OwnedFd,
}

impl TermShared {
    pub fn new() -> std::io::Result<Self> {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: `pipe` writes two descriptors into a valid array.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: just opened, and ours alone.
        let read = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        // SAFETY: as above.
        let write = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        for fd in [&read, &write] {
            super::set_cloexec(fd.as_raw_fd(), true);
            // SAFETY: plain fcntl on a descriptor we own.
            let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
            // SAFETY: as above, with the flags it had plus non-blocking.
            unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) };
        }
        Ok(TermShared {
            modes: AtomicU64::new(0),
            uncertain: AtomicBool::new(false),
            subscribers: Mutex::default(),
            next_subscriber: AtomicU64::new(1),
            latest: Mutex::default(),
            inbox: Mutex::default(),
            clipboard: Mutex::default(),
            arbiter: Mutex::default(),
            wake_write: write,
            wake_read: read,
        })
    }

    pub fn wake_fd(&self) -> RawFd {
        self.wake_read.as_raw_fd()
    }

    /// Wake the reader (it drains the pipe and reads its inbox).
    pub fn wake(&self) {
        let byte = 1u8;
        // SAFETY: writes one byte from a valid buffer; a full pipe (EAGAIN)
        // means a wake is pending already.
        unsafe { libc::write(self.wake_write.as_raw_fd(), (&raw const byte).cast(), 1) };
    }

    /// Empty the wake pipe (the reader, after it woke).
    pub fn drain_wake(&self) {
        let mut buf = [0u8; 64];
        // SAFETY: reads into a valid buffer from a non-blocking descriptor.
        while unsafe { libc::read(self.wake_read.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) }
            > 0
        {}
    }

    pub fn ask(&self, f: impl FnOnce(&mut Inbox)) {
        f(&mut self.inbox.lock().unwrap_or_else(|e| e.into_inner()));
        self.wake();
    }

    pub fn take_inbox(&self) -> Inbox {
        std::mem::take(&mut *self.inbox.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn modes(&self) -> u64 {
        self.modes.load(Ordering::Acquire)
    }

    pub fn set_modes(&self, modes: u64) {
        self.modes.store(modes, Ordering::Release);
    }

    /// Whether the core is unsure which buffer the program is in (see
    /// `TermCore::uncertain`): what a restart in place passes on.
    pub fn uncertain(&self) -> bool {
        self.uncertain.load(Ordering::Acquire)
    }

    pub fn set_uncertain(&self, uncertain: bool) {
        self.uncertain.store(uncertain, Ordering::Release);
    }

    pub fn followed(&self) -> bool {
        !self.subscribers.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    pub fn latest(&self) -> Option<Arc<Screen>> {
        self.latest.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The reader published `screen`: keep it and wake every follower.
    pub fn published(&self, screen: Arc<Screen>) {
        *self.latest.lock().unwrap_or_else(|e| e.into_inner()) = Some(screen);
        let wakers: Vec<Waker> = self
            .subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(_, w)| w.clone())
            .collect();
        for waker in wakers {
            waker();
        }
    }

    /// No one follows any more: drop the last screen.
    pub fn unpublish(&self) {
        *self.latest.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// The active side and its generation: who a clipboard write goes to.
    pub fn owner(&self) -> (Option<Side>, u64) {
        self.arbiter.lock().unwrap_or_else(|e| e.into_inner()).owner()
    }

    /// Runs `f` on the size arbiter. What it says to apply is passed on to
    /// the reader (whose core follows the size); the caller sets the PTY's
    /// own size, outside the lock.
    pub fn arbitrate<R>(
        &self,
        f: impl FnOnce(&mut SizeArbiter) -> R,
    ) -> (R, Option<super::size::Apply>) {
        let mut arbiter = self.arbiter.lock().unwrap_or_else(|e| e.into_inner());
        let before = arbiter.applied();
        let result = f(&mut arbiter);
        let after = arbiter.applied();
        drop(arbiter);
        let changed = (after != before).then_some(after).flatten();
        if let Some(apply) = changed {
            self.ask(|inbox| {
                inbox.resize = Some(apply.size);
                inbox.cell_px = Some(apply.cell_px);
            });
        }
        (result, changed)
    }

    /// The size the arbiter applied last.
    pub fn applied_size(&self) -> Option<Size> {
        self.arbiter.lock().unwrap_or_else(|e| e.into_inner()).applied().map(|a| a.size)
    }

    /// The cell size the arbiter applied last (pixels).
    pub fn applied_cell_px(&self) -> Option<(u16, u16)> {
        self.arbiter.lock().unwrap_or_else(|e| e.into_inner()).applied().map(|a| a.cell_px)
    }

    pub fn offer_clipboard(&self, write: ClipboardWrite) {
        *self.clipboard.lock().unwrap_or_else(|e| e.into_inner()) = Some(write);
    }

    pub fn take_clipboard(&self) -> Option<ClipboardWrite> {
        self.clipboard.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

/// Follows a PTY's screen while held: the reader publishes only while
/// someone does.
pub struct Subscription {
    shared: Arc<TermShared>,
    id: u64,
}

impl Subscription {
    pub fn new(shared: Arc<TermShared>, waker: Waker) -> Self {
        let id = shared.next_subscriber.fetch_add(1, Ordering::Relaxed);
        shared.subscribers.lock().unwrap_or_else(|e| e.into_inner()).push((id, waker));
        shared.ask(|inbox| inbox.publish = true);
        Subscription { shared, id }
    }

    /// The newest published screen.
    pub fn latest(&self) -> Option<Arc<Screen>> {
        self.shared.latest()
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.shared
            .subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(id, _)| *id != self.id);
    }
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription").field("id", &self.id).finish()
    }
}

/// The reader's side: its core, publishing pace and clipboard rate.
pub struct ReaderTerm {
    pub core: TermCore,
    pub shared: Arc<TermShared>,
    /// Fed since the last publish.
    dirty: bool,
    last_publish: Option<Instant>,
    /// Followed at the last look (to drop the published screen once not).
    was_followed: bool,
    sent: VecDeque<Instant>,
    held: Option<ClipboardWrite>,
}

impl ReaderTerm {
    pub fn new(core: TermCore, shared: Arc<TermShared>) -> Self {
        ReaderTerm {
            core,
            shared,
            dirty: false,
            last_publish: None,
            was_followed: false,
            sent: VecDeque::new(),
            held: None,
        }
    }

    /// Apply what the main thread asked for.
    pub fn apply_inbox(&mut self) {
        self.shared.drain_wake();
        let inbox = self.shared.take_inbox();
        if let Some(size) = inbox.resize
            && self.core.resize(size)
        {
            self.dirty = true;
        }
        if let Some(palette) = inbox.palette {
            self.core.set_palette(&palette);
        }
        if let Some((w, h)) = inbox.cell_px {
            self.core.set_cell_px(w, h);
        }
        if inbox.publish {
            self.dirty = true;
            self.last_publish = None;
        }
    }

    /// Feed output the process just wrote. Returns the replies to send.
    pub fn feed(&mut self, data: &[u8]) -> Vec<u8> {
        let fed = self.core.feed(data, true);
        self.shared.set_modes(self.core.modes());
        self.shared.set_uncertain(self.core.uncertain());
        if let Some(text) = fed.clipboard {
            let (owner, generation) = self.shared.owner();
            self.held = Some(ClipboardWrite { owner, generation, text });
        }
        self.dirty |= fed.changed;
        fed.replies
    }

    /// Pass on a held clipboard write if the rate allows. True: one is
    /// ready for the main thread.
    pub fn flush_clipboard(&mut self, now: Instant) -> bool {
        if self.held.is_none() {
            return false;
        }
        while self.sent.front().is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(1)) {
            self.sent.pop_front();
        }
        let remote = self.held.as_ref().is_some_and(|w| matches!(w.owner, Some(Side::Handle(_))));
        if remote && self.sent.len() >= CLIPBOARD_PER_SECOND {
            return false;
        }
        let Some(write) = self.held.take() else { return false };
        if remote {
            self.sent.push_back(now);
        }
        self.shared.offer_clipboard(write);
        true
    }

    /// When a held clipboard write may go.
    fn clipboard_due(&self) -> Option<Instant> {
        let held = self.held.as_ref()?;
        if !matches!(held.owner, Some(Side::Handle(_))) || self.sent.len() < CLIPBOARD_PER_SECOND {
            return Some(Instant::now());
        }
        self.sent.front().map(|t| *t + Duration::from_secs(1))
    }

    /// Publish if someone follows, something changed and the pace allows
    /// (at most every [`PUBLISH_EVERY`]). Returns how long until it should
    /// look again, if it held one back: the reader polls no longer than
    /// that, so the end of a burst is always published.
    pub fn maybe_publish(&mut self, now: Instant) -> Option<Duration> {
        let followed = self.shared.followed();
        if !followed {
            if self.was_followed {
                self.was_followed = false;
                self.shared.unpublish();
                self.core.forget_published();
            }
            self.dirty = false;
            return None;
        }
        self.was_followed = true;
        if !self.dirty {
            return None;
        }
        let since = self.last_publish.map(|t| now.duration_since(t));
        if let Some(since) = since
            && since < PUBLISH_EVERY
        {
            // Come back when the interval is up (sooner if more output
            // comes: the reader reads it first).
            return Some(PUBLISH_EVERY - since);
        }
        self.dirty = false;
        self.last_publish = Some(now);
        let screen = self.core.publish();
        self.shared.published(screen);
        None
    }

    /// The output ended: its last screen, kept whether or not anyone
    /// follows now, since nothing could make one later (attaching to an
    /// exited terminal gets it).
    pub fn publish_final(&mut self) {
        self.dirty = false;
        self.was_followed = true;
        let screen = self.core.publish();
        self.shared.published(screen);
    }

    /// How long the reader may wait for output before it has to look again.
    pub fn timeout(&self, publish_in: Option<Duration>) -> Duration {
        let mut wait = Duration::from_millis(50);
        if let Some(publish_in) = publish_in {
            wait = wait.min(publish_in);
        }
        if let Some(due) = self.clipboard_due() {
            wait = wait.min(due.saturating_duration_since(Instant::now()));
        }
        wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_writes_are_capped_at_four_a_second_and_the_newest_waits() {
        let shared = Arc::new(TermShared::new().unwrap());
        shared.arbitrate(|a| a.claim(Side::Handle(1)));
        let core = TermCore::new(Size { rows: 4, cols: 20 }, &Palette::current());
        let mut reader = ReaderTerm::new(core, shared.clone());
        let t0 = Instant::now();
        let osc = |text: &str| {
            let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, text);
            format!("\x1b]52;c;{b64}\x07")
        };
        let mut delivered = Vec::new();
        for (i, text) in ["1", "2", "3", "4", "5", "6"].iter().enumerate() {
            reader.feed(osc(text).as_bytes());
            if reader.flush_clipboard(t0 + Duration::from_millis(i as u64 * 10)) {
                delivered.push(shared.take_clipboard().unwrap().text);
            }
        }
        assert_eq!(delivered, ["1", "2", "3", "4"]);
        // 5 was replaced by 6, which goes once the second is up.
        assert!(!reader.flush_clipboard(t0 + Duration::from_millis(900)));
        assert!(reader.flush_clipboard(t0 + Duration::from_millis(1001)));
        assert_eq!(shared.take_clipboard().unwrap().text, "6");
        // This computer's own window: every write goes, as before.
        shared.arbitrate(|a| a.claim(Side::Local));
        for text in ["a", "b", "c", "d", "e", "f"] {
            reader.feed(osc(text).as_bytes());
            assert!(reader.flush_clipboard(t0 + Duration::from_millis(1002)));
            assert_eq!(shared.take_clipboard().unwrap().text, text);
        }
    }
}
