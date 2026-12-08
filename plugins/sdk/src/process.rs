//! Running programs: processes and terminals the host owns for you.
//!
//! Needs the `"process"` capability: add `.capability("process")` to your
//! manifest. The user is asked once whether your plugin may run programs;
//! until they answer, spawning fails with a message saying so, and every
//! plugin gets [`HostEvent::PluginsChanged`](crate::HostEvent::PluginsChanged) once they do (try again then).
//!
//! Processes belong to your plugin id, not to the running build: they keep
//! running across hot reloads and crashes. After `init`, call [`list`] to
//! pick them back up. They're stopped when your plugin is disabled or reset,
//! and when the app quits.
//!
//! ```ignore
//! use hal_sdk::{*, process::{Spawn, Output}};
//!
//! // A command whose output you show:
//! Spawn::new(["git", "status"]).cwd(&dir).start("status")?;
//! let mut out = Output::new("status");
//!
//! // In on_host_event:
//! match event {
//!     HostEvent::ProcessOutput((id, _)) if id == "status" => self.text.push_str(&out.read_string()),
//!     HostEvent::ProcessExited((id, code)) if id == "status" => { /* code: Option<i32> */ }
//!     _ => {}
//! }
//!
//! // A terminal: spawn the login shell on a PTY and render it.
//! Spawn::shell().cwd(&dir).pty(24, 80).start("term")?;
//! // In render, a `terminal` node on "term": the host draws it, types into
//! // it and resizes the PTY to fit.
//! ```

use crate::{ProcessInfo, SpawnOptions, host};

/// A folder to run a process in when it needs none of its own: `/tmp`, or
/// the user's temp folder on Windows (which has no `/tmp`): its default
/// `%TEMP%`, `<home>/AppData/Local/Temp`. A `%TEMP%` moved elsewhere isn't
/// followed; any folder that exists does here.
pub fn temp_dir() -> String {
    let home = host::home_dir();
    if crate::path::is_windows(&home) {
        format!("{}/AppData/Local/Temp", home.trim_end_matches('/'))
    } else {
        "/tmp".to_owned()
    }
}

/// Options for a new process. Start it with [`Spawn::start`].
#[derive(Clone, Debug)]
pub struct Spawn(SpawnOptions);

impl Spawn {
    /// Run a program with arguments, e.g. `Spawn::new(["git", "status"])`.
    /// The program is looked up on the user's login-shell PATH.
    pub fn new<I, S>(command: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Spawn(SpawnOptions {
            command: command.into_iter().map(Into::into).collect(),
            ..Default::default()
        })
    }

    /// The user's login shell (`$SHELL -l`). Usually with [`Spawn::pty`].
    pub fn shell() -> Self {
        Spawn::new(Vec::<String>::new())
    }

    /// A shell command line, run with `sh -c`.
    pub fn sh(script: &str) -> Self {
        Spawn::new(["/bin/sh", "-c", script])
    }

    /// Working directory (default: the user's home folder).
    pub fn cwd(mut self, dir: &str) -> Self {
        self.0.cwd = dir.into();
        self
    }

    /// Set an environment variable (on top of the app's environment).
    pub fn env(mut self, key: &str, value: &str) -> Self {
        self.0.env.push((key.into(), value.into()));
        self
    }

    /// Run on a pseudo-terminal of this size, for interactive programs and
    /// `terminal` nodes. TERM is xterm-256color. Without it, stdin/stdout are
    /// pipes and stderr is merged into the output.
    pub fn pty(mut self, rows: u16, cols: u16) -> Self {
        self.0.pty = Some((rows, cols));
        self
    }

    /// What it will run, as the host gets it.
    pub fn options(&self) -> &SpawnOptions {
        &self.0
    }

    /// Start it under `id` (unique among your processes until you
    /// [`forget`] it).
    pub fn start(&self, id: &str) -> Result<(), String> {
        host::process_spawn(id, &self.0)
    }
}

/// Your processes, running or exited (and not yet forgotten).
pub fn list() -> Vec<ProcessInfo> {
    host::processes()
}

/// One of your processes, running or exited, if you haven't forgotten it.
pub fn info(id: &str) -> Option<ProcessInfo> {
    host::process(id)
}

/// Whether `id` exists and is still running.
pub fn is_running(id: &str) -> bool {
    info(id).is_some_and(|p| p.running)
}

/// Send text to the process's input (a PTY gets it as typed keys).
pub fn write(id: &str, text: &str) -> Result<(), String> {
    host::process_write(id, text.as_bytes())
}

/// Send raw bytes to the process's input.
pub fn write_bytes(id: &str, data: &[u8]) -> Result<(), String> {
    host::process_write(id, data)
}

/// End of input: closes a pipe; sends ^D to a PTY.
pub fn close_stdin(id: &str) {
    host::process_close_stdin(id)
}

/// SIGTERM, then SIGKILL if it hasn't exited after a grace period.
pub fn kill(id: &str) {
    host::process_kill(id, None)
}

/// Send a specific signal (e.g. 2 for SIGINT).
pub fn signal(id: &str, signal: i32) {
    host::process_kill(id, Some(signal))
}

/// Drop an exited process and its output, freeing the id.
pub fn forget(id: &str) {
    host::process_forget(id)
}

/// Reads a process's output incrementally, remembering where it got to.
/// Keep one per process in your plugin state (or just its [`Output::offset`]
/// across reloads) and call [`Output::read`] on `ProcessOutput`.
#[derive(Clone, Debug, Default)]
pub struct Output {
    /// The process it reads, by your id for it.
    pub id: String,
    /// The next byte to read (absolute; see `process-info.output-len`).
    pub offset: u64,
    /// Bytes the host dropped before we read them (it keeps the last few MB).
    pub missed: u64,
    /// An incomplete UTF-8 sequence carried over by [`Output::read_string`].
    partial: Vec<u8>,
}

/// The most to pull per host call.
const CHUNK: u32 = 1 << 20;

impl Output {
    /// Read `id` from the beginning of what's still buffered.
    pub fn new(id: &str) -> Self {
        Output::from_offset(id, 0)
    }

    /// Continue from `offset` (e.g. one saved before a hot reload).
    pub fn from_offset(id: &str, offset: u64) -> Self {
        Output { id: id.into(), offset, ..Default::default() }
    }

    /// Every new byte since the last read.
    pub fn read(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        while let Some(chunk) = host::process_read(&self.id, self.offset, CHUNK) {
            self.missed += chunk.start.saturating_sub(self.offset);
            self.offset = chunk.end;
            if chunk.data.is_empty() {
                break;
            }
            out.extend_from_slice(&chunk.data);
        }
        out
    }

    /// New output as text. A multi-byte character split across reads is held
    /// back until the rest arrives; invalid bytes become U+FFFD.
    pub fn read_string(&mut self) -> String {
        let mut bytes = std::mem::take(&mut self.partial);
        bytes.extend(self.read());
        let keep = incomplete_tail(&bytes);
        self.partial = bytes.split_off(bytes.len() - keep);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// Whole lines of a process's output, for programs that write one message
/// per line (JSON-RPC, stream-json). [`Lines::start`] is where the line not
/// finished yet begins: keep it (in [`session`](crate::session) storage, say)
/// and a fresh instance carries on with [`Lines::from_offset`], reading that
/// line again rather than losing it.
#[derive(Clone, Debug, Default)]
pub struct Lines {
    out: Output,
    /// The unfinished line so far.
    partial: Vec<u8>,
}

/// Most bytes of an unfinished line kept between reads; past this it's
/// dropped (the host keeps only the last few MB of output anyway).
const MAX_LINE: usize = 64 << 20;

impl Lines {
    /// Continue from `offset`, the start of a line.
    pub fn from_offset(id: &str, offset: u64) -> Self {
        Lines { out: Output::from_offset(id, offset), partial: Vec::new() }
    }

    /// Where the unfinished line starts (everything before it has been read).
    pub fn start(&self) -> u64 {
        self.out.offset - self.partial.len() as u64
    }

    /// The lines finished since the last call, without their newlines.
    /// Invalid UTF-8 becomes U+FFFD. Output the host dropped before we read
    /// it takes the unfinished line with it.
    pub fn read(&mut self) -> Vec<String> {
        let missed = self.out.missed;
        let bytes = self.out.read();
        if self.out.missed > missed {
            self.partial.clear();
        }
        self.partial.extend_from_slice(&bytes);
        let Some(end) = self.partial.iter().rposition(|&b| b == b'\n') else {
            if self.partial.len() > MAX_LINE {
                self.partial.clear();
            }
            return Vec::new();
        };
        let rest = self.partial.split_off(end + 1);
        let done = std::mem::replace(&mut self.partial, rest);
        String::from_utf8_lossy(&done).lines().map(str::to_owned).collect()
    }
}

/// How many bytes at the end of `bytes` start a UTF-8 character that isn't
/// complete yet.
pub(crate) fn incomplete_tail(bytes: &[u8]) -> usize {
    match std::str::from_utf8(bytes) {
        Ok(_) => 0,
        Err(err) if err.error_len().is_none() => bytes.len() - err.valid_up_to(),
        // Invalid in the middle: check only the last few bytes.
        Err(_) => {
            let start = bytes.len().saturating_sub(3);
            (start..bytes.len())
                .find(|&i| {
                    matches!(std::str::from_utf8(&bytes[i..]), Err(e) if e.error_len().is_none() && e.valid_up_to() == 0)
                })
                .map_or(0, |i| bytes.len() - i)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::incomplete_tail;

    #[test]
    fn holds_back_split_characters() {
        assert_eq!(incomplete_tail(b"abc"), 0);
        assert_eq!(incomplete_tail("é".as_bytes()), 0);
        assert_eq!(incomplete_tail(b"ab\xc3"), 1);
        assert_eq!(incomplete_tail(b"ab\xe2\x82"), 2);
        assert_eq!(incomplete_tail(b"\xffab\xe2\x82"), 2);
        assert_eq!(incomplete_tail(b"\xffab"), 0);
    }
}
