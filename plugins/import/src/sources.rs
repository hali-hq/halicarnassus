//! Finding conversations: every Claude Code session in the config folders
//! (`~/.claude*/projects/<folder>/<session>.jsonl`), and what Claude Desktop
//! and T3 Code know about the ones they ran.
//!
//! Claude Desktop's Code tab and T3 Code both run Claude Code, so their
//! conversations are Claude Code sessions too: one reader serves all three,
//! and each session is offered once, labeled with the app that wrote it
//! (the transcript says: `entrypoint`). The apps' own records add what the
//! transcript lacks: the title they show, and the project a worktree was of.
//!
//! Reading a transcript whole can mean tens of MB, so a listing reads only
//! the start and end of each (see [`summarize`]), a few files per timer tick.

use std::collections::{BTreeMap, HashMap, hash_map::Entry};

use hal_sdk::{host, import::Offer, json::Value};

use crate::{
    time,
    transcript::{self, quick_field as field},
};

/// How much of a transcript's start and end a listing reads.
const PEEK: u32 = 64 * 1024;
/// How much of a Claude Desktop session record is read: what's wanted is
/// near the top, and the rest can be a megabyte.
const DESKTOP_PEEK: u32 = 16 * 1024;

/// One Claude Code session, as listed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    pub id: String,
    pub path: String,
    pub config_dir: String,
    pub size: u64,
    pub modified: u64,
    /// The folder it started in (where its transcript's folder is named for).
    pub cwd: String,
    /// What started it: `cli`, `claude-desktop`, `t3-code`, `sdk-ts`, ….
    pub entrypoint: String,
    /// The title it was given in the CLI (`/rename`) or by Claude Code.
    pub title: Option<String>,
    pub first_prompt: String,
    /// Unix seconds.
    pub created: u64,
    pub updated: u64,
}

/// What another app knows about a session it ran.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppRecord {
    pub app: &'static str,
    pub title: Option<String>,
    /// Where to carry on if the session's folder is gone.
    pub project: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub created: u64,
    pub updated: u64,
    /// Archived or deleted there.
    pub hidden: bool,
}

/// A transcript to look at.
#[derive(Clone, Debug)]
struct File {
    path: String,
    config_dir: String,
    size: u64,
    modified: u64,
}

#[derive(Default)]
pub struct Scanner {
    /// Files still to summarize.
    pending: Vec<File>,
    /// Desktop records still to read.
    desktop_pending: Vec<String>,
    /// Sessions summarized, by path (kept across scans: a file that hasn't
    /// changed isn't read again).
    pub sessions: BTreeMap<String, Session>,
    /// Other apps' records, by session id.
    pub records: HashMap<String, AppRecord>,
    /// The T3 Code query is running.
    pub t3_running: bool,
    pub running: bool,
    /// Why the last scan couldn't go on (say, reading files isn't allowed yet).
    pub blocked: Option<String>,
}

/// Where things are: the home folder and the Claude config folders.
pub struct Places {
    pub home: String,
    pub config_dirs: Vec<String>,
}

impl Places {
    pub fn find() -> Places {
        let home = host::home_dir();
        // Shown to people, so `~/` stands for the home folder.
        let full = |dir: String| match dir.strip_prefix("~/") {
            Some(rest) => format!("{home}/{rest}"),
            None => dir,
        };
        let config = host::claude_config();
        let mut dirs = Vec::new();
        for dir in config.found.into_iter().chain([config.current, config.default_dir]) {
            let dir = full(dir);
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
        Places { home, config_dirs: dirs }
    }

    /// For the worker (see `background`): the home folder, then one
    /// config folder per line.
    pub fn to_message(&self) -> String {
        std::iter::once(self.home.as_str())
            .chain(self.config_dirs.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn from_message(text: &str) -> Places {
        let mut lines = text.lines().map(str::to_owned);
        let home = lines.next().unwrap_or_default();
        Places { home, config_dirs: lines.collect() }
    }

    /// Find additional Claude profiles even if nobody has opened Claude
    /// Settings to fill its cache.
    fn discover_home(
        &mut self,
        read_folder: impl Fn(&str) -> Result<Vec<hal_sdk::FolderEntry>, String>,
    ) {
        if self.home.is_empty() {
            return;
        }
        for entry in read_folder(&self.home).unwrap_or_default() {
            if !entry.is_dir || !entry.name.starts_with(".claude") {
                continue;
            }
            let path = format!("{}/{}", self.home, entry.name);
            if self.config_dirs.contains(&path) {
                continue;
            }
            let is_profile = read_folder(&path).is_ok_and(|entries| {
                entries.iter().any(|entry| {
                    matches!(
                        entry.name.as_str(),
                        "projects" | "settings.json" | ".claude.json" | "history.jsonl"
                    )
                })
            });
            if is_profile {
                self.config_dirs.push(path);
            }
        }
    }

    pub fn desktop_sessions(&self) -> String {
        format!("{}/Library/Application Support/Claude/claude-code-sessions", self.home)
    }

    pub fn t3_db(&self) -> String {
        format!("{}/.t3/userdata/statev2.sqlite", self.home)
    }
}

/// `read-folder`, keeping only what's asked for: (path, entry).
fn entries(dir: &str, dirs: bool) -> Result<Vec<(String, hal_sdk::FolderEntry)>, String> {
    folder_entries(dir, dirs, &host::read_folder)
}

fn folder_entries(
    dir: &str,
    dirs: bool,
    read_folder: &impl Fn(&str) -> Result<Vec<hal_sdk::FolderEntry>, String>,
) -> Result<Vec<(String, hal_sdk::FolderEntry)>, String> {
    Ok(read_folder(dir)?
        .into_iter()
        .filter(|e| e.is_dir == dirs)
        .map(|e| (format!("{dir}/{}", e.name), e))
        .collect())
}

impl Scanner {
    /// Start looking again. Lists the folders now; the files are read on
    /// [`Scanner::step`]s.
    pub fn start(&mut self, places: &mut Places) -> Result<(), String> {
        self.scan_transcripts(places, host::read_folder, || {
            host::capability("read-files") == hal_sdk::CapabilityState::Allowed
        })?;
        self.desktop_pending = desktop_records(places);
        self.running = true;
        Ok(())
    }

    fn scan_transcripts(
        &mut self,
        places: &mut Places,
        read_folder: impl Fn(&str) -> Result<Vec<hal_sdk::FolderEntry>, String>,
        can_read: impl Fn() -> bool,
    ) -> Result<(), String> {
        self.blocked = None;
        self.pending.clear();
        // Both the worker and the inline fallback start with the same discovery.
        places.discover_home(&read_folder);
        let mut seen = Vec::new();
        for config_dir in &places.config_dirs {
            let projects = format!("{config_dir}/projects");
            let folders = match folder_entries(&projects, true, &read_folder) {
                Ok(folders) => folders,
                // Not a folder Claude Code has used; but a refusal stops us.
                Err(_) if can_read() => continue,
                Err(err) => return Err(err),
            };
            for (folder, _) in folders {
                for (path, entry) in
                    folder_entries(&folder, false, &read_folder).unwrap_or_default()
                {
                    if !entry.name.ends_with(".jsonl") || entry.size == 0 {
                        continue;
                    }
                    seen.push(path.clone());
                    let current = self
                        .sessions
                        .get(&path)
                        .is_some_and(|s| s.size == entry.size && s.modified == entry.modified);
                    if !current {
                        self.pending.push(File {
                            path,
                            config_dir: config_dir.clone(),
                            size: entry.size,
                            modified: entry.modified,
                        });
                    }
                }
            }
        }
        self.sessions.retain(|path, _| seen.contains(path));
        // Popped newest first, so the top of the list fills in first.
        self.pending.sort_by_key(|f| f.modified);
        Ok(())
    }

    /// Read up to `files` transcripts' ends and Desktop records. Returns
    /// whether there's more to do.
    pub fn step(&mut self, files: usize) -> bool {
        for _ in 0..files {
            if let Some(path) = self.desktop_pending.pop() {
                if let Some((id, record)) = read_desktop(&path) {
                    // Where the session came from: its record wins over T3's.
                    self.records.insert(id, record);
                }
                continue;
            }
            let Some(file) = self.pending.pop() else {
                break;
            };
            if let Some(session) = summarize(&file) {
                self.sessions.insert(file.path.clone(), session);
            }
        }
        let more = !self.pending.is_empty() || !self.desktop_pending.is_empty();
        self.running = more || self.t3_running;
        more
    }

    /// Fold in T3 Code's threads (`sqlite3 -json` output).
    pub fn t3_rows(&mut self, json: &str) {
        self.t3_running = false;
        let Some(Value::Array(rows)) = Value::parse(json.trim()) else {
            return;
        };
        for row in rows {
            let s = |key: &str| row.get(key).and_then(Value::as_str).map(str::to_owned);
            let Some(session) = s("native") else { continue };
            let secs = |key: &str| {
                s(key).as_deref().and_then(time::parse_iso_ms).map_or(0, |ms| ms / 1000)
            };
            // T3 imports sessions too ("import:…" threads): those are
            // another app's, and only T3's title is worth keeping.
            let imported = s("thread_id").is_some_and(|id| id.starts_with("import:"));
            let record = AppRecord {
                app: if imported { "" } else { "T3 Code" },
                title: s("title").filter(|t| !t.trim().is_empty()),
                project: s("workspace_root"),
                created: secs("created_at"),
                updated: secs("updated_at"),
                hidden: s("archived_at").is_some() || s("deleted_at").is_some(),
                ..AppRecord::default()
            };
            // Claude Desktop's record wins: it's where the session came from.
            let slot = self.records.entry(session);
            if !matches!(&slot, Entry::Occupied(r) if r.get().app == "Claude Desktop") {
                slot.insert_entry(record);
            }
        }
    }

    /// Everything found so far, as offers, newest first.
    pub fn offers(&self) -> Vec<Offer> {
        let mut offers: Vec<Offer> =
            self.latest().into_values().filter_map(|s| offer(s, self.records.get(&s.id))).collect();
        offers.sort_by_key(|o| std::cmp::Reverse(o.updated));
        offers
    }

    /// Each session once. Resuming one under another config folder copies
    /// it there (the app does, when its folder isn't the session's), so the
    /// copy written to last stands for it.
    fn latest(&self) -> HashMap<&str, &Session> {
        let mut latest: HashMap<&str, &Session> = HashMap::new();
        for session in self.sessions.values() {
            latest
                .entry(&session.id)
                .and_modify(|s| {
                    if (session.modified, session.size) > (s.modified, s.size) {
                        *s = session;
                    }
                })
                .or_insert(session);
        }
        latest
    }

    /// Transcripts still to read.
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// The session with this id (its newest copy).
    pub fn session(&self, id: &str) -> Option<&Session> {
        self.latest().get(id).copied()
    }
}

/// What a session is offered as. Sessions with nothing said in them aren't.
fn offer(session: &Session, record: Option<&AppRecord>) -> Option<Offer> {
    let title =
        record.and_then(|r| r.title.clone()).or_else(|| session.title.clone()).or_else(|| {
            (!session.first_prompt.is_empty()).then(|| one_line(&session.first_prompt, 80))
        })?;
    let source = match record.map(|r| r.app).filter(|app| !app.is_empty()) {
        Some(app) => app,
        None => source_of(&session.entrypoint),
    };
    let mut detail = vec![size(session.size), tidy(&session.config_dir)];
    if record.is_some_and(|r| r.hidden) {
        detail.push(format!("archived in {source}"));
    }
    Some(Offer {
        id: session.id.clone(),
        source: source.to_owned(),
        title,
        preview: one_line(&session.first_prompt, 200),
        cwd: session.cwd.clone(),
        created: session.created,
        updated: session.updated.max(record.map_or(0, |r| r.updated)),
        session: Some(session.id.clone()),
        detail: detail.join(" · "),
    })
}

/// The app a session's `entrypoint` names.
pub fn source_of(entrypoint: &str) -> &'static str {
    match entrypoint {
        "claude-desktop" => "Claude Desktop",
        "t3-code" => "T3 Code",
        e if e.starts_with("sdk") => "Claude Code SDK",
        _ => "Claude Code",
    }
}

/// What the start and end of a transcript say about it.
fn summarize(file: &File) -> Option<Session> {
    let id = file.path.rsplit('/').next()?.strip_suffix(".jsonl")?.to_owned();
    let head = host::read_file_range(&file.path, 0, PEEK).ok()?;
    let tail_from = file.size.saturating_sub(u64::from(PEEK));
    let tail = if tail_from == 0 {
        Vec::new()
    } else {
        host::read_file_range(&file.path, tail_from, PEEK).ok()?
    };
    let mut session = Session {
        id,
        path: file.path.clone(),
        config_dir: file.config_dir.clone(),
        size: file.size,
        modified: file.modified,
        ..Session::default()
    };
    let mut custom_title = None;
    let mut ai_title = None;
    let mut last_prompt = None;
    let mut first_at = None;
    let mut last_at = None;
    let head_text = String::from_utf8_lossy(&head);
    let tail_text = String::from_utf8_lossy(&tail);
    // The head's last line may be cut off, and the tail's first.
    let head_lines = whole_lines(&head_text, false, file.size > u64::from(PEEK));
    let tail_lines = whole_lines(&tail_text, true, false);
    for line in head_lines.iter().chain(tail_lines.iter()) {
        if session.cwd.is_empty()
            && let Some(cwd) = field(line, "cwd")
        {
            session.cwd = cwd;
        }
        if session.entrypoint.is_empty()
            && let Some(entrypoint) = field(line, "entrypoint")
        {
            session.entrypoint = entrypoint;
        }
        if let Some(at) = field(line, "timestamp").as_deref().and_then(time::parse_iso_ms) {
            first_at.get_or_insert(at);
            last_at = Some(at);
        }
        if session.first_prompt.is_empty()
            && let Some(prompt) = transcript::first_prompt(line)
        {
            session.first_prompt = prompt;
        }
        if line.contains("\"type\":\"custom-title\"") {
            custom_title = field(line, "customTitle");
        } else if line.contains("\"type\":\"ai-title\"") {
            ai_title = field(line, "aiTitle");
        } else if line.contains("\"type\":\"last-prompt\"") {
            last_prompt = field(line, "lastPrompt");
        }
    }
    if session.first_prompt.is_empty() {
        session.first_prompt = last_prompt.unwrap_or_default();
    }
    session.title = custom_title.or(ai_title).filter(|t| !t.trim().is_empty());
    session.created = first_at.map_or(file.modified, |ms| ms / 1000);
    session.updated = last_at.map_or(file.modified, |ms| ms / 1000).max(session.created);
    Some(session)
}

/// The lines of a piece of a file, leaving out a first or last one that
/// may be cut off.
fn whole_lines(text: &str, skip_first: bool, skip_last: bool) -> Vec<&str> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    if skip_first && !lines.is_empty() {
        lines.remove(0);
    }
    if (skip_last || !text.ends_with('\n')) && !lines.is_empty() {
        lines.pop();
    }
    lines.retain(|l| !l.is_empty());
    lines
}

/// A number field by key, without parsing the line.
fn number(line: &str, key: &str) -> Option<f64> {
    let needle = format!("\"{key}\":");
    let start = line.find(&needle)? + needle.len();
    let digits: String =
        line[start..].chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    digits.parse().ok()
}

/// Claude Desktop's session records:
/// `claude-code-sessions/<account>/<org>/local_<id>.json`.
fn desktop_records(places: &Places) -> Vec<String> {
    let mut out = Vec::new();
    for (account, _) in entries(&places.desktop_sessions(), true).unwrap_or_default() {
        for (org, _) in entries(&account, true).unwrap_or_default() {
            for (path, entry) in entries(&org, false).unwrap_or_default() {
                if entry.name.starts_with("local_") && entry.name.ends_with(".json") {
                    out.push(path);
                }
            }
        }
    }
    out
}

/// A Claude Desktop session record: the Claude Code session it ran, and
/// what the app showed for it.
fn read_desktop(path: &str) -> Option<(String, AppRecord)> {
    let head = host::read_file_range(path, 0, DESKTOP_PEEK).ok()?;
    let text = String::from_utf8_lossy(&head);
    let session = field(&text, "cliSessionId")?;
    let secs = |key: &str| number(&text, key).map_or(0, |ms| (ms / 1000.) as u64);
    Some((
        session,
        AppRecord {
            app: "Claude Desktop",
            title: field(&text, "title").filter(|t| !t.trim().is_empty()),
            project: field(&text, "originCwd"),
            model: field(&text, "model"),
            effort: field(&text, "effort"),
            created: secs("createdAt"),
            updated: secs("lastActivityAt"),
            hidden: text.contains("\"isArchived\":true"),
        },
    ))
}

/// The query T3 Code's database answers: each thread with the Claude Code
/// session it ran, its project and where it stands.
pub const T3_QUERY: &str = "select t.thread_id, t.title, t.created_at, t.updated_at, t.archived_at, t.deleted_at, \
    p.workspace_root, json_extract(pt.payload_json, '$.nativeThreadRef.nativeId') as native \
    from orchestration_v2_projection_threads t \
    join orchestration_v2_projection_provider_threads pt on pt.thread_id = t.thread_id \
    left join projection_projects p on p.project_id = t.project_id \
    where pt.provider like 'claude%'";

pub fn one_line(text: &str, max: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        let cut: String = flat.chars().take(max.saturating_sub(1)).collect();
        format!("{}…", cut.trim_end())
    }
}

fn size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / f64::from(1 << 20)),
        b => format!("{} KB", (b / 1024).max(1)),
    }
}

/// A path with the home folder as `~`.
pub fn tidy(path: &str) -> String {
    match path.split_once("/Users/") {
        Some(("", rest)) => match rest.split_once('/') {
            Some((_, below)) => format!("~/{below}"),
            None => "~".into(),
        },
        _ => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_scan_finds_extra_profiles_without_a_worker_or_settings_cache() {
        let mut places = Places::from_message("/example/home\n/example/home/.claude");
        let entry = |name: &str, is_dir| hal_sdk::FolderEntry {
            name: name.into(),
            is_dir,
            size: u64::from(!is_dir),
            modified: 0,
            ignored: false,
        };
        let read_folder = |path: &str| {
            Ok(match path {
                "/example/home" => vec![
                    entry(".claude", true),
                    entry(".claude-work", true),
                    entry(".claude-bare", true),
                    entry(".claude.json", false),
                    entry("unrelated", true),
                ],
                "/example/home/.claude-work" => vec![entry("projects", true)],
                "/example/home/.claude-bare" => vec![],
                "/example/home/.claude/projects" => vec![],
                "/example/home/.claude-work/projects" => vec![entry("project", true)],
                "/example/home/.claude-work/projects/project" => {
                    vec![entry("session.jsonl", false)]
                }
                _ => panic!("unexpected read of {path}"),
            })
        };
        let mut scanner = Scanner::default();
        scanner.scan_transcripts(&mut places, read_folder, || true).unwrap();
        assert_eq!(places.config_dirs, ["/example/home/.claude", "/example/home/.claude-work"]);
        assert_eq!(scanner.pending_len(), 1);
        assert_eq!(
            scanner.pending[0].path,
            "/example/home/.claude-work/projects/project/session.jsonl"
        );
    }

    #[test]
    fn fields_without_parsing() {
        let line = r#"{"title":"Say \"hi\"","createdAt":1795016050859,"cwd":"/p"}"#;
        assert_eq!(field(line, "title").as_deref(), Some("Say \"hi\""));
        assert_eq!(field(line, "cwd").as_deref(), Some("/p"));
        assert_eq!(number(line, "createdAt"), Some(1_795_016_050_859.));
        assert_eq!(field(line, "missing"), None);
    }

    #[test]
    fn lines_cut_off_are_left_out() {
        assert_eq!(whole_lines("a\nb\nc", false, false), vec!["a", "b"]);
        assert_eq!(whole_lines("a\nb\n", false, false), vec!["a", "b"]);
        assert_eq!(whole_lines("a\nb\n", true, false), vec!["b"]);
    }

    #[test]
    fn offers_take_the_apps_title_and_label() {
        let session = Session {
            id: "s".into(),
            entrypoint: "cli".into(),
            title: Some("From the CLI".into()),
            first_prompt: "Fix   the\nbug".into(),
            size: 3 << 20,
            config_dir: "/Users/me/.claude".into(),
            ..Session::default()
        };
        let plain = offer(&session, None).unwrap();
        assert_eq!((plain.source.as_str(), plain.title.as_str()), ("Claude Code", "From the CLI"));
        assert_eq!(plain.preview, "Fix the bug");
        assert_eq!(plain.detail, "3.0 MB · ~/.claude");
        let desktop = AppRecord {
            app: "Claude Desktop",
            title: Some("Named in Desktop".into()),
            hidden: true,
            ..AppRecord::default()
        };
        let offered = offer(&session, Some(&desktop)).unwrap();
        assert_eq!(
            (offered.source.as_str(), offered.title.as_str()),
            ("Claude Desktop", "Named in Desktop")
        );
        assert!(offered.detail.ends_with("archived in Claude Desktop"));
        // T3's record of another app's session keeps that app's label.
        let t3_import = AppRecord { title: Some("T3 title".into()), ..AppRecord::default() };
        assert_eq!(offer(&session, Some(&t3_import)).unwrap().source, "Claude Code");
        // Nothing said: nothing to offer.
        assert_eq!(offer(&Session::default(), None), None);
    }

    #[test]
    fn t3_rows() {
        let mut scanner = Scanner { t3_running: true, ..Scanner::default() };
        scanner.t3_rows(
            r#"[{"thread_id":"abc","title":"Mine","created_at":"2026-11-02T16:54:41.449Z","updated_at":"2026-11-05T20:16:20.298Z","archived_at":null,"deleted_at":null,"workspace_root":"/p","native":"s1"},
                {"thread_id":"import:claudeAgent:s2","title":"Theirs","native":"s2"}]"#,
        );
        assert!(!scanner.t3_running);
        assert_eq!(scanner.records["s1"].app, "T3 Code");
        assert_eq!(scanner.records["s1"].project.as_deref(), Some("/p"));
        assert_eq!(scanner.records["s1"].created, 1_793_638_481);
        assert_eq!(scanner.records["s2"].app, "");
    }
}
