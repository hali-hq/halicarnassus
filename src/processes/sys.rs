//! What processes need from the OS: the descriptor types and signal numbers
//! they're tracked with, signalling and waiting. Unix has them in `std` and
//! `libc`. On Windows descriptors are handles, numbered the same way so the
//! code that keeps and hands them over compiles, and signalling and waiting
//! are stubs: nothing starts a process there yet (#502).

#[cfg(unix)]
pub use libc::{SIGHUP, SIGINT, SIGKILL, SIGTERM};
#[cfg(unix)]
pub use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
#[cfg(windows)]
pub use windows::*;

/// Send `signal` to process `pid`, or to its whole group.
#[cfg(unix)]
pub fn kill(pid: i32, signal: i32, group: bool) -> std::io::Result<()> {
    let rc = if group {
        // SAFETY: plain syscall, no memory involved.
        unsafe { libc::killpg(pid, signal) }
    } else {
        // SAFETY: as above.
        unsafe { libc::kill(pid, signal) }
    };
    if rc == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

/// Wait for child `pid` to exit and reap it: its exit code, `None` if a
/// signal ended it or it isn't ours to wait for.
#[cfg(unix)]
pub fn wait(pid: i32) -> Option<i32> {
    let mut status = 0;
    loop {
        // SAFETY: plain syscall; `status` is a valid out-pointer.
        if unsafe { libc::waitpid(pid, &mut status, 0) } != -1 {
            return libc::WIFEXITED(status).then(|| libc::WEXITSTATUS(status));
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return None;
        }
    }
}

/// Reap child `pid` if it has exited, without blocking: `Some(true)` if it
/// had, `Some(false)` if it's still running, `None` if it isn't our child.
#[cfg(unix)]
pub fn try_wait(pid: i32) -> Option<bool> {
    let mut status = 0;
    // SAFETY: plain syscall; `status` is a valid out-pointer.
    match unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } {
        0 => Some(false),
        -1 => None,
        _ => Some(true),
    }
}

#[cfg(windows)]
mod windows {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};

    pub use std::os::windows::io::OwnedHandle as OwnedFd;

    pub fn unsupported() -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::Unsupported, "not supported on Windows yet")
    }

    pub fn kill(_pid: i32, _signal: i32, _group: bool) -> std::io::Result<()> {
        Err(unsupported())
    }

    pub fn wait(_pid: i32) -> Option<i32> {
        None
    }

    pub fn try_wait(_pid: i32) -> Option<bool> {
        None
    }

    /// A handle's value: Windows keeps them within 32 bits.
    pub type RawFd = i32;

    /// The POSIX numbers the WIT uses for signals.
    pub const SIGHUP: i32 = 1;
    pub const SIGINT: i32 = 2;
    pub const SIGKILL: i32 = 9;
    pub const SIGTERM: i32 = 15;

    pub trait AsRawFd {
        fn as_raw_fd(&self) -> RawFd;
    }

    impl<T: AsRawHandle> AsRawFd for T {
        #[expect(clippy::cast_possible_truncation, reason = "handles fit in 32 bits")]
        fn as_raw_fd(&self) -> RawFd {
            self.as_raw_handle() as isize as RawFd
        }
    }

    pub trait FromRawFd {
        /// # Safety
        /// As `FromRawHandle::from_raw_handle`: `fd` is an open handle nothing else owns.
        unsafe fn from_raw_fd(fd: RawFd) -> Self;
    }

    impl<T: FromRawHandle> FromRawFd for T {
        unsafe fn from_raw_fd(fd: RawFd) -> Self {
            // SAFETY: the caller's promise, passed on.
            unsafe { T::from_raw_handle(fd as isize as RawHandle) }
        }
    }
}
