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

/// On Windows a flag and a condition variable: the reader of a piped
/// process blocks in its read rather than polling beside it, so nothing
/// polls this. It wakes a paused reader, as on Unix.
#[cfg(windows)]
#[derive(Default)]
pub struct Wake {
    woken: std::sync::Mutex<bool>,
    cond: std::sync::Condvar,
}

#[cfg(windows)]
impl Wake {
    pub fn new() -> std::io::Result<Self> {
        Ok(Wake::default())
    }

    /// Nothing to poll (see above).
    pub fn fd(&self) -> super::sys::RawFd {
        -1
    }

    pub fn wake(&self) {
        *super::lock(&self.woken) = true;
        self.cond.notify_all();
    }

    pub fn wait(&self) {
        let woken = super::lock(&self.woken);
        drop(self.cond.wait_while(woken, |woken| !*woken));
    }

    pub fn drain(&self) {
        *super::lock(&self.woken) = false;
    }
}
