//! Where each session works now: Claude Code records the session's `cwd` in
//! every transcript entry, and it follows a `cd` or a move into a worktree.
//! After a batch of tool results and at the end of a turn the plugin asks a
//! worker to read the end of the session's transcript (found once, then
//! kept with its size, so later reads go on from the last tail without
//! listing its folder), and tells the host the folder with `work_dir` when
//! it changed.
//! One read per session is in flight at a time; asks meanwhile become one
//! more read after it.

use hal_sdk::{
    host,
    json::{Persist, Value},
    worker::{self, Worker},
};

/// The worker's name.
pub const WORKER: &str = "transcripts";

/// How much of the transcript's end is read.
const TAIL: u32 = 128 * 1024;

/// What the plugin asks the worker.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ask {
    /// The host's session id (the plugin's), echoed in the answer.
    pub session: String,
    /// The config folder the session runs in (absolute).
    pub config_dir: String,
    /// Claude Code's own session id: the transcript is `<it>.jsonl`.
    pub claude_session: String,
    /// The folder the session started in: its transcript is in that
    /// folder's project, usually.
    pub cwd: String,
    /// The transcript, once found, and its size at the last read.
    pub path: Option<String>,
    pub size: u64,
}
hal_sdk::persist!(Ask { session, config_dir, claude_session, cwd, path, size });

/// What the worker answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    pub session: String,
    /// The Claude session asked about (an answer about an earlier one is
    /// stale).
    pub claude_session: String,
    /// The transcript, if it was found, and its size now.
    pub path: Option<String>,
    pub size: u64,
    /// The last folder it records, if any.
    pub cwd: Option<String>,
}
hal_sdk::persist!(Found { session, claude_session, path, size, cwd });

/// Ask the worker about `ask`.
pub fn post(ask: &Ask) -> Result<(), String> {
    worker::post(WORKER, &ask.to_json().to_string())
}

/// Read a worker answer.
pub fn parse(message: &str) -> Option<Found> {
    Found::from_json(&Value::parse(message)?)
}

#[derive(Default)]
pub struct Reader;

impl Worker for Reader {
    fn message(&mut self, _name: &str, message: String) {
        let Some(ask) = Value::parse(&message).and_then(|v| Ask::from_json(&v)) else { return };
        let found = read(&ask);
        worker::emit(&found.to_json().to_string());
    }
}

/// Read the folder the end of `ask`'s transcript records. A transcript
/// read before is read on from where its last tail began, without listing
/// its folder; one not found yet, or that read failing or not reaching the
/// end, is looked for (its project's folder, else a file check in every
/// project's) and its folder listed for its size.
fn read(ask: &Ask) -> Found {
    let answer = |path: Option<String>, size: u64, tail: &[u8]| Found {
        session: ask.session.clone(),
        claude_session: ask.claude_session.clone(),
        path,
        size,
        cwd: last_cwd(tail),
    };
    if let Some(path) = &ask.path {
        let from = ask.size.saturating_sub(u64::from(TAIL));
        if let Ok(bytes) = host::read_file_range(path, from, 4 * TAIL)
            && let Some((size, keep)) = window(from, bytes.len())
        {
            return answer(Some(path.clone()), size, &bytes[keep..]);
        }
    }
    let Some((path, size)) = find(ask) else { return answer(None, 0, &[]) };
    let bytes = host::read_file_range(&path, size.saturating_sub(u64::from(TAIL)), TAIL)
        .unwrap_or_default();
    answer(Some(path), size, &bytes)
}

/// A read on from `from` that got `len` bytes (of at most 4 × [`TAIL`]):
/// the file's size now, and where in what was read the last [`TAIL`] bytes
/// start. `None` when it may not have reached the end (it filled the
/// window) or the file shrank below `from` (nothing came back): the
/// transcript is looked for again then.
fn window(from: u64, len: usize) -> Option<(u64, usize)> {
    let full = 4 * TAIL as usize;
    if len >= full || (len == 0 && from > 0) {
        return None;
    }
    Some((from + len as u64, len.saturating_sub(TAIL as usize)))
}

/// Where `ask`'s transcript is (where it was, else its project's folder,
/// else any project's), and its size.
fn find(ask: &Ask) -> Option<(String, u64)> {
    let file = format!("{}.jsonl", ask.claude_session);
    let size_in = |dir: &str| {
        host::read_folder(dir)
            .ok()?
            .into_iter()
            .find(|e| !e.is_dir && e.name == file)
            .map(|e| e.size)
    };
    if let Some((dir, _)) = ask.path.as_deref().and_then(|p| p.rsplit_once('/'))
        && let Some(size) = size_in(dir)
    {
        return Some((format!("{dir}/{file}"), size));
    }
    let projects = format!("{}/projects", ask.config_dir);
    let own = format!("{projects}/{}", project_name(&ask.cwd));
    let exists = |dir: &String| host::read_file_range(&format!("{dir}/{file}"), 0, 0).is_ok();
    let dir = if exists(&own) {
        own
    } else {
        let others = host::read_folder(&projects).unwrap_or_default();
        others
            .into_iter()
            .filter(|e| e.is_dir)
            .map(|e| format!("{projects}/{}", e.name))
            .find(exists)?
    };
    Some((format!("{dir}/{file}"), size_in(&dir)?))
}

/// The project folder Claude Code keeps a folder's sessions in: its path
/// with everything but letters and digits as `-`.
fn project_name(cwd: &str) -> String {
    cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// The `cwd` of the last entry in `tail` that has one at its top level.
/// The first line may be cut off; it just doesn't parse.
pub fn last_cwd(tail: &[u8]) -> Option<String> {
    tail.split(|b| *b == b'\n').rev().find_map(|line| {
        let line = std::str::from_utf8(line).ok()?;
        if !line.contains("\"cwd\"") {
            return None;
        }
        Value::parse(line)?.get("cwd")?.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_top_level_cwd_wins() {
        let big = "x".repeat(1000);
        let tail = format!(
            "t\":\"/cut\"}}\n{{\"cwd\":\"/a\"}}\n{{\"type\":\"user\",\"cwd\":\"/b\",\"text\":\"{big}\"}}\n\
             {{\"type\":\"last-prompt\"}}\n{{\"message\":{{\"cwd\":\"/nested\"}}}}\n"
        );
        assert_eq!(last_cwd(tail.as_bytes()).as_deref(), Some("/b"));
        assert_eq!(last_cwd(b"{\"type\":\"x\"}\n"), None);
        assert_eq!(last_cwd(b""), None);
    }

    #[test]
    fn a_read_on_keeps_the_last_tail_or_falls_back() {
        let tail = TAIL as usize;
        // Grew a little since the last read (which began at 1000).
        assert_eq!(window(1000, tail + 50), Some((1000 + tail as u64 + 50, 50)));
        // Grew by 3 × TAIL or more: the window is full, maybe not the end.
        assert_eq!(window(1000, 4 * tail), None);
        // Shrank below where the last tail began.
        assert_eq!(window(1000, 0), None);
        // An empty file, read from its start.
        assert_eq!(window(0, 0), Some((0, 0)));
        // A small file, read whole.
        assert_eq!(window(0, 10), Some((10, 0)));
    }

    #[test]
    fn project_folders_are_named_after_the_path() {
        assert_eq!(project_name("/Users/me/my.app"), "-Users-me-my-app");
    }

    #[test]
    fn asks_and_answers_round_trip() {
        let ask = Ask {
            session: "s".into(),
            config_dir: "/c".into(),
            claude_session: "abc".into(),
            cwd: "/p".into(),
            path: Some("/c/projects/-p/abc.jsonl".into()),
            size: 4096,
        };
        assert_eq!(Ask::from_json(&ask.to_json()), Some(ask));
        let found = Found {
            session: "s".into(),
            claude_session: "abc".into(),
            path: None,
            size: 0,
            cwd: Some("/p/sub".into()),
        };
        assert_eq!(parse(&found.to_json().to_string()), Some(found));
    }
}
