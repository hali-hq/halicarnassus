//! A plugin's stdout and stderr. What it prints waits here until the call
//! that printed it returns; then the host moves the finished lines to the
//! plugin's log ([`crate::log`]). Nothing a plugin prints can fill this up
//! and fail its writes: past [`PENDING_MAX`] in one call, the rest is
//! dropped and the log says how much.

use std::{
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll},
};

use wasmtime_wasi::{
    cli::{IsTerminal, StdoutStream},
    p2::{OutputStream, Pollable, StreamResult},
};

/// How much one call's output may hold before the rest is dropped.
const PENDING_MAX: usize = 256 * 1024;
/// How many of the last lines a crash report shows.
const CRASH_LINES: usize = 12;

#[derive(Clone, Default)]
pub struct Output(Arc<Mutex<Pending>>);

#[derive(Default)]
struct Pending {
    bytes: Vec<u8>,
    /// Bytes dropped since the last [`Output::take_lines`].
    dropped: usize,
}

impl Output {
    fn pending(&self) -> MutexGuard<'_, Pending> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `host::log`: a line, as if printed.
    pub fn print(&self, line: &str) {
        self.push(line.as_bytes());
        if !line.ends_with('\n') {
            self.push(b"\n");
        }
    }

    fn push(&self, bytes: &[u8]) {
        let mut pending = self.pending();
        let room = PENDING_MAX.saturating_sub(pending.bytes.len());
        let kept = bytes.len().min(room);
        pending.bytes.extend_from_slice(&bytes[..kept]);
        pending.dropped += bytes.len() - kept;
    }

    /// The lines printed since last time. A line not finished yet stays for
    /// next time, unless `all` (the plugin crashed, or won't be called again)
    /// or it fills what's kept.
    pub fn take_lines(&self, all: bool) -> Vec<String> {
        let mut pending = self.pending();
        let finished = pending.bytes.iter().rposition(|&b| b == b'\n').map_or(0, |ix| ix + 1);
        let end = if all || pending.dropped > 0 || pending.bytes.len() >= PENDING_MAX {
            pending.bytes.len()
        } else {
            finished
        };
        let chunk: Vec<u8> = pending.bytes.drain(..end).collect();
        let mut lines: Vec<String> =
            String::from_utf8_lossy(&chunk).lines().map(str::to_owned).collect();
        if pending.dropped > 0 {
            lines.push(format!(
                "[{} more bytes printed in one call weren't kept: over {} KB]",
                pending.dropped,
                PENDING_MAX / 1024
            ));
            pending.dropped = 0;
        }
        lines
    }

    /// The last lines printed in the current call (the panic message, if it
    /// panicked), for a crash report.
    pub fn crash_tail(&self) -> String {
        let pending = self.pending();
        let text = String::from_utf8_lossy(&pending.bytes);
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(CRASH_LINES)..].join("\n")
    }
}

#[wasmtime_wasi::async_trait]
impl OutputStream for Output {
    fn write(&mut self, bytes: bytes::Bytes) -> StreamResult<()> {
        self.push(&bytes);
        Ok(())
    }

    fn flush(&mut self) -> StreamResult<()> {
        Ok(())
    }

    fn check_write(&mut self) -> StreamResult<usize> {
        // Always room: what doesn't fit is dropped, not refused.
        Ok(PENDING_MAX)
    }
}

#[wasmtime_wasi::async_trait]
impl Pollable for Output {
    async fn ready(&mut self) {}
}

impl tokio::io::AsyncWrite for Output {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        self.push(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl IsTerminal for Output {
    fn is_terminal(&self) -> bool {
        false
    }
}

impl StdoutStream for Output {
    fn p2_stream(&self) -> Box<dyn OutputStream> {
        Box::new(self.clone())
    }

    fn async_stream(&self) -> Box<dyn tokio::io::AsyncWrite + Send + Sync> {
        Box::new(self.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unfinished_line_waits_for_the_rest() {
        let out = Output::default();
        out.push(b"one\ntw");
        assert_eq!(out.take_lines(false), ["one"]);
        out.push(b"o\n");
        assert_eq!(out.take_lines(false), ["two"]);
        out.push(b"three");
        assert!(out.take_lines(false).is_empty());
        assert_eq!(out.take_lines(true), ["three"]);
    }

    #[test]
    fn too_much_is_dropped_and_said() {
        let out = Output::default();
        out.push(&vec![b'x'; PENDING_MAX + 10]);
        let lines = out.take_lines(false);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].len(), PENDING_MAX);
        assert!(lines[1].starts_with("[10 more bytes"));
        assert!(out.take_lines(true).is_empty());
    }

    #[test]
    fn crash_tail_is_the_last_lines() {
        let out = Output::default();
        for n in 0..20 {
            out.push(format!("{n}\n").as_bytes());
        }
        assert_eq!(out.crash_tail().lines().next(), Some("8"));
    }
}
