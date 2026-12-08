//! A pipe one thread writes to wake another that is blocked on it.
//!
//! A process's reader waits on its output, which stays quiet for as long as
//! the program does. So it waits with no timeout, and everything else that
//! needs its attention — a terminal's resize or a new follower, a handoff's
//! pause — writes a byte here. The reader polls this beside the output and
//! empties it when it wakes.

#[cfg(unix)]
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};

/// A process's wake pipe, shared by its reader and its terminal.
#[cfg(unix)]
pub struct Wake {
    /// Written to, from any thread.
    write: OwnedFd,
    /// Polled and drained by the reader.
    read: OwnedFd,
}

#[cfg(unix)]
impl Wake {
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
        Ok(Wake { write, read })
    }

    /// The reader's end: what it polls.
    pub fn fd(&self) -> RawFd {
        self.read.as_raw_fd()
    }

    /// Wake the reader. One byte is all it takes, and a full pipe (`EAGAIN`)
    /// means a wake is pending already.
    pub fn wake(&self) {
        let byte = 1u8;
        // SAFETY: writes one byte from a valid buffer.
        unsafe { libc::write(self.write.as_raw_fd(), (&raw const byte).cast(), 1) };
    }

    /// Wait until it's woken (or the wait is interrupted: look again).
    pub fn wait(&self) {
        let mut fd = libc::pollfd { fd: self.fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        unsafe { libc::poll(&raw mut fd, 1, -1) };
    }

    /// Empty the pipe (the reader, after it woke).
    pub fn drain(&self) {
        let mut buf = [0u8; 64];
        // SAFETY: reads into a valid buffer from a non-blocking descriptor.
        while unsafe { libc::read(self.read.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) } > 0 {
        }
    }
}

/// On Windows a flag and a condition variable, which also carry the
/// process's output: a pipe can't be polled there, so a thread of its own
/// (`pump`) reads it into a queue, and the reader waits on this for either.
#[cfg(windows)]
#[derive(Default)]
pub struct Wake {
    state: std::sync::Mutex<State>,
    cond: std::sync::Condvar,
}

/// How much output the pump reads ahead of the reader, at most (a
/// flooding program waits, as on a full pipe).
#[cfg(windows)]
const QUEUE_BYTES: usize = 4 * 1024 * 1024;

#[cfg(windows)]
#[derive(Default)]
struct State {
    woken: bool,
    /// Output read and not yet taken; the reader takes it in order.
    output: std::collections::VecDeque<Vec<u8>>,
    /// Bytes in `output`: the pump waits while it's over [`QUEUE_BYTES`].
    queued: usize,
    /// The output ended (EOF or an error).
    ended: bool,
}

#[cfg(windows)]
impl Wake {
    pub fn new() -> std::io::Result<Self> {
        Ok(Wake::default())
    }

    pub fn wake(&self) {
        super::lock(&self.state).woken = true;
        self.cond.notify_all();
    }

    pub fn wait(&self) {
        let state = super::lock(&self.state);
        drop(self.cond.wait_while(state, |s| !s.woken));
    }

    pub fn drain(&self) {
        super::lock(&self.state).woken = false;
    }

    /// Read `output` on a thread of its own into this one's queue, which the
    /// returned reader takes from.
    pub fn pump(self: &std::sync::Arc<Self>, mut output: std::fs::File) -> std::io::Result<Pumped> {
        use std::io::Read as _;
        let wake = self.clone();
        std::thread::Builder::new().name("process-pump".into()).spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = match output.read(&mut buf) {
                    Ok(n) => n,
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => 0,
                };
                let state = super::lock(&wake.state);
                let mut state = wake
                    .cond
                    .wait_while(state, |s| s.queued >= QUEUE_BYTES)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if n == 0 {
                    state.ended = true;
                } else {
                    state.output.push_back(buf[..n].to_vec());
                    state.queued += n;
                }
                drop(state);
                wake.cond.notify_all();
                if n == 0 {
                    return;
                }
            }
        })?;
        Ok(Pumped(self.clone()))
    }

    /// Wait up to `timeout` (`None`: for as long as it takes) for output (or
    /// its end) or a wake: which there are.
    pub fn poll(&self, timeout: Option<std::time::Duration>) -> (bool, bool) {
        let state = super::lock(&self.state);
        let quiet = |s: &mut State| !s.woken && s.output.is_empty() && !s.ended;
        let state = match timeout {
            Some(timeout) => self
                .cond
                .wait_timeout_while(state, timeout, quiet)
                .map_or_else(|e| e.into_inner().0, |(s, _)| s),
            None => self
                .cond
                .wait_while(state, quiet)
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        };
        (!state.output.is_empty() || state.ended, state.woken)
    }
}

/// The reader's end of [`Wake::pump`]: the output, in order, then EOF.
#[cfg(windows)]
pub struct Pumped(std::sync::Arc<Wake>);

#[cfg(windows)]
impl std::io::Read for Pumped {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut state = super::lock(&self.0.state);
        // Empty means ended only because the reader reads once `poll` said
        // there's output or its end, and nothing else takes it.
        let Some(chunk) = state.output.front_mut() else {
            debug_assert!(state.ended, "read before poll said there's output");
            return Ok(0);
        };
        let n = chunk.len().min(buf.len());
        buf[..n].copy_from_slice(&chunk[..n]);
        chunk.drain(..n);
        if chunk.is_empty() {
            state.output.pop_front();
        }
        state.queued -= n;
        drop(state);
        // Room for the pump.
        self.0.cond.notify_all();
        Ok(n)
    }
}
