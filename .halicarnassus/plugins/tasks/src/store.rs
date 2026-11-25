//! Issues on disk: one JSON file per issue in `<checkout>/.tasks/`, plus
//! claims in `<main checkout>/.tasks/.claims.json` (gitignored).
//!
//! Issue files are committed with the work, so a branch's "done" lands when
//! it merges. Claims aren't: they say which thread is on an issue right now,
//! for every thread on this machine, and would only conflict in git.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, hash_map::RandomState};
use std::hash::{BuildHasher, Hasher};

use hal_sdk::{FolderEntry, host, json::Value};

pub const DIR: &str = ".tasks";
const CLAIMS: &str = ".claims.json";
const GITIGNORE: &str = "# Who's working on what right now: local, not shared.\n/.claims.json\n";

/// `t-K3F9` → `T-k3f9`: ids are typed by hand, on the command line and in
/// hand-edited files.
pub fn normalize_id(raw: &str) -> String {
    let raw = raw.trim();
    match raw.get(..2) {
        Some(prefix) if prefix.eq_ignore_ascii_case("t-") => {
            format!("T-{}", raw[2..].to_ascii_lowercase())
        }
        _ => raw.to_owned(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    InProgress,
    Todo,
    Backlog,
    Done,
    Canceled,
}

impl Status {
    pub const ALL: [Status; 5] =
        [Status::InProgress, Status::Todo, Status::Backlog, Status::Done, Status::Canceled];

    pub fn key(self) -> &'static str {
        match self {
            Status::Backlog => "backlog",
            Status::Todo => "todo",
            Status::InProgress => "in-progress",
            Status::Done => "done",
            Status::Canceled => "canceled",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Status::Backlog => "Backlog",
            Status::Todo => "Todo",
            Status::InProgress => "In progress",
            Status::Done => "Done",
            Status::Canceled => "Canceled",
        }
    }

    pub fn parse(s: &str) -> Option<Status> {
        match s.to_ascii_lowercase().replace([' ', '_'], "-").as_str() {
            "in-progress" | "inprogress" | "doing" | "started" => Some(Status::InProgress),
            "cancelled" => Some(Status::Canceled),
            other => Status::ALL.into_iter().find(|st| st.key() == other),
        }
    }

    pub fn closed(self) -> bool {
        matches!(self, Status::Done | Status::Canceled)
    }
}

/// Linear's scale: 0 none, 1 urgent, 2 high, 3 medium, 4 low.
pub fn priority_title(p: u8) -> &'static str {
    match p {
        1 => "Urgent",
        2 => "High",
        3 => "Medium",
        4 => "Low",
        _ => "No priority",
    }
}

pub fn parse_priority(s: &str) -> Option<u8> {
    match s.to_ascii_lowercase().as_str() {
        "0" | "none" | "no" => Some(0),
        "1" | "urgent" => Some(1),
        "2" | "high" => Some(2),
        "3" | "medium" | "med" => Some(3),
        "4" | "low" => Some(4),
        _ => None,
    }
}

/// Priority as a sort key: urgent first, no priority last.
pub fn priority_rank(p: u8) -> u8 {
    if p == 0 { 5 } else { p }
}

/// T-shirt sizes, how much work an issue is: 0 none, 1 XS … 5 XL.
pub const SIZES: [u8; 5] = [1, 2, 3, 4, 5];

/// How a size is written in issue files and on the command line.
pub fn size_key(s: u8) -> &'static str {
    match s {
        1 => "xs",
        2 => "s",
        3 => "m",
        4 => "l",
        5 => "xl",
        _ => "none",
    }
}

/// "M", or "No size".
pub fn size_title(s: u8) -> &'static str {
    match s {
        1 => "XS",
        2 => "S",
        3 => "M",
        4 => "L",
        5 => "XL",
        _ => "No size",
    }
}

/// "Medium": for tooltips.
pub fn size_name(s: u8) -> &'static str {
    match s {
        1 => "Extra small",
        2 => "Small",
        3 => "Medium",
        4 => "Large",
        5 => "Extra large",
        _ => "No size",
    }
}

pub fn parse_size(s: &str) -> Option<u8> {
    match s.trim().to_ascii_lowercase().replace([' ', '_'], "-").as_str() {
        "" | "0" | "none" | "no" | "-" => Some(0),
        "xs" | "extra-small" => Some(1),
        "s" | "small" => Some(2),
        "m" | "medium" | "med" => Some(3),
        "l" | "large" => Some(4),
        "xl" | "extra-large" => Some(5),
        _ => None,
    }
}

/// Size as a sort key: smallest first, unsized last.
pub fn size_rank(s: u8) -> u8 {
    if s == 0 { 6 } else { s }
}

/// How issues are ordered within each status group (the panel and `list`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    /// Most urgent first, then newest.
    #[default]
    Priority,
    /// Smallest first (quick wins), then most urgent.
    Size,
    /// Newest first.
    Created,
    /// Most recently updated first.
    Updated,
}

impl Sort {
    pub const ALL: [Sort; 4] = [Sort::Priority, Sort::Size, Sort::Created, Sort::Updated];

    pub fn key(self) -> &'static str {
        match self {
            Sort::Priority => "priority",
            Sort::Size => "size",
            Sort::Created => "created",
            Sort::Updated => "updated",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Sort::Priority => "Priority",
            Sort::Size => "Size",
            Sort::Created => "Newest",
            Sort::Updated => "Recently updated",
        }
    }

    pub fn parse(s: &str) -> Option<Sort> {
        match s.trim().to_ascii_lowercase().as_str() {
            "newest" | "new" => Some(Sort::Created),
            "recent" => Some(Sort::Updated),
            other => Sort::ALL.into_iter().find(|s| s.key() == other),
        }
    }

    /// Compare two issues in the same status group. Ties go to the newest.
    pub fn compare(self, a: &Issue, b: &Issue) -> std::cmp::Ordering {
        let newest = b.created.cmp(&a.created).then_with(|| a.id.cmp(&b.id));
        match self {
            Sort::Priority => {
                priority_rank(a.priority).cmp(&priority_rank(b.priority)).then(newest)
            }
            Sort::Size => size_rank(a.size)
                .cmp(&size_rank(b.size))
                .then_with(|| priority_rank(a.priority).cmp(&priority_rank(b.priority)))
                .then(newest),
            Sort::Created => newest,
            Sort::Updated => b.updated.cmp(&a.updated).then(newest),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Comment {
    /// Unix seconds.
    pub at: u64,
    /// The person: git's `user.name`, else `you` (in the app) or `Claude`.
    /// Older comments say `you` or `thread:<id>`.
    pub by: String,
    /// When Claude wrote it in a thread: that thread's title at the time.
    pub thread: Option<String>,
    pub text: String,
    /// Paths relative to `.tasks/`.
    pub files: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Issue {
    pub id: String,
    pub title: String,
    pub status: Status,
    pub priority: u8,
    /// How much work it is (`SIZES`; 0 when nobody has said).
    pub size: u8,
    pub labels: Vec<String>,
    /// Ids of the issues this one waits for (`blocked-by`; see `deps.rs`).
    pub blocked_by: Vec<String>,
    pub created: u64,
    pub updated: u64,
    pub description: String,
    pub comments: Vec<Comment>,
}

impl Issue {
    pub fn new(id: String, title: String) -> Self {
        let now = host::now();
        Issue {
            id,
            title,
            status: Status::Todo,
            priority: 0,
            size: 0,
            labels: Vec::new(),
            blocked_by: Vec::new(),
            created: now,
            updated: now,
            description: String::new(),
            comments: Vec::new(),
        }
    }

    fn to_json(&self) -> Value {
        let s = |v: &str| Value::String(v.to_owned());
        let n = |v: u64| Value::Number(v as f64);
        let mut map = BTreeMap::new();
        map.insert("id".into(), s(&self.id));
        map.insert("title".into(), s(&self.title));
        map.insert("status".into(), s(self.status.key()));
        map.insert("priority".into(), n(u64::from(self.priority)));
        map.insert("labels".into(), Value::Array(self.labels.iter().map(|l| s(l)).collect()));
        // Left out when unset, like `blocked-by`.
        if self.size != 0 {
            map.insert("size".into(), s(size_key(self.size)));
        }
        // Left out when empty, so files from before it existed don't change.
        if !self.blocked_by.is_empty() {
            map.insert(
                "blocked-by".into(),
                Value::Array(self.blocked_by.iter().map(|b| s(b)).collect()),
            );
        }
        map.insert("created".into(), n(self.created));
        map.insert("updated".into(), n(self.updated));
        map.insert("description".into(), s(&self.description));
        let comments = self
            .comments
            .iter()
            .map(|c| {
                let mut m = BTreeMap::new();
                m.insert("at".into(), n(c.at));
                m.insert("by".into(), s(&c.by));
                m.insert("text".into(), s(&c.text));
                if let Some(thread) = &c.thread {
                    m.insert("thread".into(), s(thread));
                }
                if !c.files.is_empty() {
                    m.insert("files".into(), Value::Array(c.files.iter().map(|f| s(f)).collect()));
                }
                Value::Object(m)
            })
            .collect();
        map.insert("comments".into(), Value::Array(comments));
        Value::Object(map)
    }

    fn from_json(v: &Value) -> Option<Issue> {
        let str_of =
            |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
        let num = |v: &Value, k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(0.) as u64;
        let strings = |v: &Value, k: &str| -> Vec<String> {
            v.get(k)
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect())
                .unwrap_or_default()
        };
        let id = str_of(v, "id");
        if id.is_empty() {
            return None;
        }
        Some(Issue {
            id,
            title: str_of(v, "title"),
            status: v
                .get("status")
                .and_then(Value::as_str)
                .and_then(Status::parse)
                .unwrap_or(Status::Todo),
            priority: u8::try_from(num(v, "priority").min(4)).unwrap_or(0),
            size: v.get("size").and_then(Value::as_str).and_then(parse_size).unwrap_or(0),
            labels: strings(v, "labels"),
            blocked_by: strings(v, "blocked-by").iter().map(|b| normalize_id(b)).collect(),
            created: num(v, "created"),
            updated: num(v, "updated"),
            description: str_of(v, "description"),
            comments: v
                .get("comments")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .map(|c| Comment {
                            at: num(c, "at"),
                            by: str_of(c, "by"),
                            thread: c.get("thread").and_then(Value::as_str).map(str::to_owned),
                            text: str_of(c, "text"),
                            files: strings(c, "files"),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        })
    }
}

/// Who claimed an issue, and when.
#[derive(Clone, Debug, PartialEq)]
pub struct Claim {
    pub thread: String,
    pub at: u64,
    /// Finished on a branch: still in progress here until the branch merges.
    pub finished: bool,
}

/// Where a folder's issues live.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    /// The checkout the folder is in (a worktree, or the main one).
    pub checkout: String,
    /// The repository's main checkout (where claims are kept).
    pub main: String,
}

impl Place {
    pub fn tasks(&self) -> String {
        format!("{}/{DIR}", self.checkout)
    }
    pub fn main_tasks(&self) -> String {
        format!("{}/{DIR}", self.main)
    }
    pub fn is_worktree(&self) -> bool {
        self.checkout != self.main
    }
}

fn parent(path: &str) -> Option<&str> {
    let trimmed = path.trim_end_matches('/');
    let ix = trimmed.rfind('/')?;
    Some(if ix == 0 { "/" } else { &trimmed[..ix] })
}

/// The checkout holding `cwd`, and its repository's main checkout: found by
/// walking up to `.git`. A worktree's `.git` is a file pointing into the
/// main checkout's `.git/worktrees/<name>`. Not in git: the folder itself.
pub fn locate(cwd: &str) -> Place {
    let mut dir = cwd.trim_end_matches('/').to_owned();
    if dir.is_empty() {
        dir = "/".into();
    }
    loop {
        let git = format!("{dir}/.git");
        // A `.git` folder (it has a HEAD): this is a main checkout.
        match host::read_file(&format!("{git}/HEAD")) {
            Ok(_) => return Place { checkout: dir.clone(), main: dir },
            Err(_) => {
                if let Ok(bytes) = host::read_file(&git) {
                    let text = String::from_utf8_lossy(&bytes);
                    let main = text
                        .lines()
                        .find_map(|l| l.strip_prefix("gitdir:"))
                        .map(str::trim)
                        .and_then(|gitdir| {
                            gitdir.split_once("/.git/worktrees/").map(|(main, _)| main.to_owned())
                        })
                        .unwrap_or_else(|| dir.clone());
                    return Place { checkout: dir, main };
                }
            }
        }
        match parent(&dir) {
            Some(up) if up != dir => dir = up.to_owned(),
            _ => return Place { checkout: cwd.to_owned(), main: cwd.to_owned() },
        }
    }
}

/// Whether the folder has a tracker.
pub fn exists(place: &Place) -> bool {
    host::read_folder(&place.tasks()).is_ok()
}

/// Start a tracker in the checkout.
pub fn init(place: &Place) -> Result<(), String> {
    host::write_file(&format!("{}/.gitignore", place.tasks()), GITIGNORE.as_bytes())
}

fn issue_path(dir: &str, id: &str) -> String {
    format!("{dir}/{id}.json")
}

/// An issue file as last read: its size and modified time then, and what it
/// held (or that it isn't a valid issue). Files that couldn't be read
/// aren't kept: they're tried again on the next call.
struct Read {
    size: u64,
    modified: u64,
    issue: Option<Issue>,
}

thread_local! {
    /// Issue files already read, by path, so a reload reads only those that
    /// changed. A reload reads them all on every active-thread change into
    /// another checkout and every change in the folder, and each read is a
    /// call into the host on its main thread (T-y0yc: 200 of them, while the
    /// Mac's file checks were slow after waking, kept the window frozen).
    static READ: RefCell<HashMap<String, Read>> = RefCell::default();
}

/// A file modified this recently is read again even if its size and time
/// match: times are whole seconds, so a second edit within the same one
/// could leave both the same.
const SETTLED_SECS: u64 = 2;

/// Every issue in a `.tasks` folder, newest first. Unreadable files are
/// reported in the second list. Files unchanged since the last call aren't
/// read again.
pub fn load_all(dir: &str) -> (Vec<Issue>, Vec<String>) {
    let Ok(entries) = host::read_folder(dir) else { return (Vec::new(), Vec::new()) };
    let entries: Vec<Entry> = entries.into_iter().map(Entry::from).collect();
    load_listed(dir, &entries, |path| host::read_file(path))
}

/// A folder entry, as `read-folder` gives it (or the scan worker sent it).
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: u64,
}

impl From<FolderEntry> for Entry {
    fn from(e: FolderEntry) -> Self {
        Entry { name: e.name, is_dir: e.is_dir, size: e.size, modified: e.modified }
    }
}

impl Entry {
    /// An issue file (not a folder, a hidden file or something else).
    pub fn is_issue(&self) -> bool {
        !self.is_dir && self.name.ends_with(".json") && !self.name.starts_with('.')
    }

    /// Whether a file last read at `size` and `modified` is still as it
    /// was, `now`.
    pub fn unchanged(&self, size: u64, modified: u64, now: u64) -> bool {
        size == self.size
            && modified == self.modified
            && self.modified != 0
            && now.saturating_sub(self.modified) >= SETTLED_SECS
    }
}

/// The issue files of `dir` already read, as (name, size, modified): what a
/// scan of it needn't read again if they haven't changed.
pub fn known(dir: &str) -> Vec<(String, u64, u64)> {
    let prefix = format!("{dir}/");
    READ.with_borrow(|read| {
        read.iter()
            .filter_map(|(path, r)| {
                Some((path.strip_prefix(&prefix)?.to_owned(), r.size, r.modified))
            })
            .collect()
    })
}

/// [`load_all`] with the folder listed already: `read_file` reads the
/// files that changed since they were last read.
pub fn load_listed(
    dir: &str,
    entries: &[Entry],
    mut read_file: impl FnMut(&str) -> Result<Vec<u8>, String>,
) -> (Vec<Issue>, Vec<String>) {
    let mut issues = Vec::new();
    let mut errors = Vec::new();
    let now = host::now();
    READ.with_borrow_mut(|read| {
        // Files gone from this folder; other folders' are kept.
        let prefix = format!("{dir}/");
        let names: HashSet<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        read.retain(|path, _| path.strip_prefix(&prefix).is_none_or(|name| names.contains(name)));
        for entry in entries {
            if !entry.is_issue() {
                continue;
            }
            let path = format!("{prefix}{}", entry.name);
            let unchanged =
                read.get(&path).is_some_and(|r| entry.unchanged(r.size, r.modified, now));
            if !unchanged {
                match read_file(&path) {
                    Ok(bytes) => {
                        let issue = parse_issue(&bytes);
                        read.insert(
                            path.clone(),
                            Read { size: entry.size, modified: entry.modified, issue },
                        );
                    }
                    Err(err) => {
                        read.remove(&path);
                        errors.push(err);
                        continue;
                    }
                }
            }
            match read.get(&path).map(|r| &r.issue) {
                Some(Some(issue)) => issues.push(issue.clone()),
                Some(None) => errors.push(format!(
                    "{}: not a valid issue (bad JSON, or a merge conflict?)",
                    entry.name
                )),
                None => {}
            }
        }
    });
    issues.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| a.id.cmp(&b.id)));
    (issues, errors)
}

/// The issue an issue file's bytes hold, if they're a valid one.
fn parse_issue(bytes: &[u8]) -> Option<Issue> {
    Value::parse(&String::from_utf8_lossy(bytes)).as_ref().and_then(Issue::from_json)
}

pub fn load(dir: &str, id: &str) -> Result<Issue, String> {
    let bytes = host::read_file(&issue_path(dir, id))
        .map_err(|_| format!("There's no issue {id} in {dir}."))?;
    Value::parse(&String::from_utf8_lossy(&bytes))
        .as_ref()
        .and_then(Issue::from_json)
        .ok_or_else(|| format!("{id}.json isn't a valid issue (bad JSON, or a merge conflict?)."))
}

pub fn save(dir: &str, issue: &Issue) -> Result<(), String> {
    let mut text = issue.to_json().pretty();
    text.push('\n');
    host::write_file(&issue_path(dir, &issue.id), text.as_bytes())
}

/// A new id no issue in `dir` has: `T-` and four base-36 characters.
pub fn new_id(dir: &str) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    loop {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(host::now());
        let mut n = hasher.finish();
        let mut id = String::from("T-");
        for _ in 0..4 {
            id.push(DIGITS[(n % 36) as usize] as char);
            n /= 36;
        }
        if host::read_file(&issue_path(dir, &id)).is_err() {
            return id;
        }
    }
}

/// A short random name for an attached file.
pub fn file_stamp() -> String {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(host::now());
    format!("{}-{:04x}", host::now(), hasher.finish() & 0xffff)
}

// ---- Claims ---------------------------------------------------------------------------

/// The claims, less those on issues closed in the main checkout since they
/// were claimed (dropped from the file too). A claim finished on a branch
/// stays until the branch merges and closes the issue there; one left
/// behind (closed by hand, or before claims were released) would otherwise
/// keep a reopened issue in progress, not ready, and refuse anyone else's
/// claim. A claim newer than the closing is kept: the issue was reopened
/// on a branch, and main hasn't seen that yet.
pub fn load_claims(place: &Place) -> BTreeMap<String, Claim> {
    let mut claims = read_claims(place);
    let main = place.main_tasks();
    let stale = drop_closed(&mut claims, |id| {
        load(&main, id).ok().filter(|i| i.status.closed()).map(|i| i.updated)
    });
    if stale && let Err(err) = save_claims(place, &claims) {
        host::log(&format!("[tasks] dropping old claims: {err}"));
    }
    claims
}

/// Drop the claims on issues closed (`closed_at`: when, if they are) no
/// earlier than they were claimed; whether any were.
fn drop_closed(
    claims: &mut BTreeMap<String, Claim>,
    closed_at: impl Fn(&str) -> Option<u64>,
) -> bool {
    let before = claims.len();
    claims.retain(|id, claim| closed_at(id).is_none_or(|at| at < claim.at));
    claims.len() != before
}

fn read_claims(place: &Place) -> BTreeMap<String, Claim> {
    let Ok(bytes) = host::read_file(&format!("{}/{CLAIMS}", place.main_tasks())) else {
        return BTreeMap::new();
    };
    let Some(Value::Object(map)) = Value::parse(&String::from_utf8_lossy(&bytes)) else {
        return BTreeMap::new();
    };
    map.into_iter()
        .filter_map(|(id, v)| {
            Some((
                id,
                Claim {
                    thread: v.get("thread")?.as_str()?.to_owned(),
                    at: v.get("at").and_then(Value::as_f64).unwrap_or(0.) as u64,
                    finished: v.get("finished").and_then(Value::as_bool).unwrap_or(false),
                },
            ))
        })
        .collect()
}

pub fn save_claims(place: &Place, claims: &BTreeMap<String, Claim>) -> Result<(), String> {
    let map = claims
        .iter()
        .map(|(id, c)| {
            let mut m = BTreeMap::new();
            m.insert("thread".to_owned(), Value::String(c.thread.clone()));
            m.insert("at".to_owned(), Value::Number(c.at as f64));
            if c.finished {
                m.insert("finished".to_owned(), Value::Bool(true));
            }
            (id.clone(), Value::Object(m))
        })
        .collect();
    let dir = place.main_tasks();
    if host::read_file(&format!("{dir}/.gitignore")).is_err() {
        host::write_file(&format!("{dir}/.gitignore"), GITIGNORE.as_bytes())?;
    }
    let mut text = Value::Object(map).pretty();
    text.push('\n');
    host::write_file(&format!("{dir}/{CLAIMS}"), text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_on_closed_issues_are_dropped() {
        let claim = |finished| Claim { thread: "t".into(), at: 1, finished };
        let mut claims = BTreeMap::from([
            ("T-open".to_owned(), claim(false)),
            ("T-done".to_owned(), claim(true)),
            ("T-gone".to_owned(), claim(false)),
        ]);
        assert!(drop_closed(&mut claims, |id| (id == "T-done").then_some(1)));
        assert_eq!(claims.keys().collect::<Vec<_>>(), ["T-gone", "T-open"]);
        assert!(!drop_closed(&mut claims, |_| None));
        // Claimed after main's copy was closed: reopened on a branch.
        assert!(!drop_closed(&mut claims, |id| (id == "T-open").then_some(0)));
        assert!(claims.contains_key("T-open"));
    }

    #[test]
    fn hand_typed_blocker_ids_are_normalized() {
        let v =
            Value::parse(r#"{"id": "T-aaaa", "title": "A", "blocked-by": ["t-BBBB", " T-cccc "]}"#)
                .unwrap();
        let issue = Issue::from_json(&v).unwrap();
        assert_eq!(issue.blocked_by, ["T-bbbb", "T-cccc"]);
        // Left out of the file when empty, so older files round-trip unchanged.
        let plain =
            Issue::from_json(&Value::parse(r#"{"id": "T-dddd", "title": "D"}"#).unwrap()).unwrap();
        assert!(plain.blocked_by.is_empty());
        assert!(!plain.to_json().to_string().contains("blocked-by"));
    }

    #[test]
    fn comment_threads_round_trip_and_old_comments_stay_as_they_were() {
        let text = r#"{"id": "T-aaaa", "comments": [
            {"at": 1, "by": "thread:abc", "text": "old"},
            {"at": 2, "by": "Ada", "text": "new", "thread": "Fix it"}]}"#;
        let issue = Issue::from_json(&Value::parse(text).unwrap()).unwrap();
        assert_eq!(issue.comments[0].thread, None);
        assert_eq!(issue.comments[1].thread.as_deref(), Some("Fix it"));
        let json = issue.to_json().to_string();
        assert!(json.contains(r#"{"at":1,"by":"thread:abc","text":"old"}"#), "{json}");
        assert!(json.contains(r#"{"at":2,"by":"Ada","text":"new","thread":"Fix it"}"#), "{json}");
    }

    #[test]
    fn size_round_trips_and_is_left_out_when_unset() {
        let v = Value::parse(r#"{"id": "T-aaaa", "title": "A", "size": "XL"}"#).unwrap();
        let issue = Issue::from_json(&v).unwrap();
        assert_eq!(issue.size, 5);
        assert!(issue.to_json().to_string().contains(r#""size":"xl""#));
        let plain =
            Issue::from_json(&Value::parse(r#"{"id": "T-bbbb", "title": "B"}"#).unwrap()).unwrap();
        assert_eq!(plain.size, 0);
        assert!(!plain.to_json().to_string().contains("size"));
        // Unknown sizes read as none rather than failing the whole file.
        let odd = Issue::from_json(&Value::parse(r#"{"id": "T-cccc", "size": "huge"}"#).unwrap())
            .unwrap();
        assert_eq!(odd.size, 0);
    }

    fn issue(id: &str, priority: u8, size: u8, created: u64) -> Issue {
        let v = Value::parse(&format!(
            r#"{{"id": "{id}", "priority": {priority}, "created": {created}}}"#
        ))
        .unwrap();
        Issue { size, ..Issue::from_json(&v).unwrap() }
    }

    #[test]
    fn sorts_put_unset_values_last() {
        let issues = [
            issue("T-a", 0, 3, 1),
            issue("T-b", 2, 0, 2),
            issue("T-c", 1, 5, 3),
            issue("T-d", 2, 1, 4),
        ];
        let order = |sort: Sort| {
            let mut v: Vec<&Issue> = issues.iter().collect();
            v.sort_by(|a, b| sort.compare(a, b));
            v.iter().map(|i| i.id.as_str()).collect::<Vec<_>>()
        };
        assert_eq!(order(Sort::Priority), ["T-c", "T-d", "T-b", "T-a"]);
        assert_eq!(order(Sort::Size), ["T-d", "T-a", "T-c", "T-b"]);
        assert_eq!(order(Sort::Created), ["T-d", "T-c", "T-b", "T-a"]);
    }
}
