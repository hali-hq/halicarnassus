//! The app's own state in the remote API's shapes (`hal_remote_proto`), all
//! in one place, so how threads are stored can change without breaking a
//! phone app built earlier.

use std::{
    collections::{HashMap, VecDeque},
    path::{Component, Path, PathBuf},
};

use gpui::App;
use hal_remote_proto as proto;
use serde_json::Value;

use crate::{
    agent::{ContextKind, ContextUsage, ModelInfo, PermissionMode},
    app_state,
    attachments::{self, Attachment},
    plugins::paths::PluginPath as _,
    status_line::one_line,
    store::ArchivedEntry,
    thread::{Item, ItemKind, PermissionState, Sender, Thread, ThreadParent, ThreadStatus},
};

/// The images handed out to phones, by ref: only these are served
/// ([`proto::Request::Image`]). Refs are stable (an attachment's file name, a
/// hash of an icon's path), so a phone's cache stays good across reconnects.
#[derive(Default)]
pub struct Images {
    paths: HashMap<String, PathBuf>,
    /// The [`Images::file`] refs, oldest first: only the last
    /// [`MAX_FILE_IMAGES`] are kept, so a Mac that runs for weeks doesn't
    /// pile them up. Attachments and icons are few and stay.
    files: VecDeque<String>,
    /// [`Images::stage_web_markdown`]'s last reads (the URLs), by a hash
    /// of the text, and those hashes, oldest first.
    read: HashMap<u64, Vec<String>>,
    read_order: VecDeque<u64>,
    /// Pictures a desktop view's action copied ([`Images::copied`]): the
    /// ref, the connection it's for, and the PNG. The last
    /// [`MAX_COPIED`] only.
    copied: VecDeque<(String, u64, std::sync::Arc<[u8]>)>,
    /// What archived transcripts read for a device hand out
    /// ([`Images::adopt_archived`]), apart from the live threads' refs so
    /// dropping them never drops one of those. The last
    /// [`MAX_ARCHIVED_IMAGES`] only, oldest first in `archived_order`.
    archived: HashMap<String, PathBuf>,
    archived_order: VecDeque<String>,
}

/// A picture a view's tree names, and what serving it reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Staged {
    File(PathBuf),
    Web(String),
}

/// How many refs archived transcripts hand out are kept: browsing many
/// archived threads mustn't pile them up.
const MAX_ARCHIVED_IMAGES: usize = 1024;

/// How many copied pictures are kept for computers to fetch.
const MAX_COPIED: usize = 4;

/// How many texts [`Images::stage_web_markdown`] remembers: a pull request's
/// comments, and some.
const MAX_READ: usize = 256;

/// How many [`Images::file`] refs are kept. A phone that taps one dropped
/// since gets "No such image" (it's usually in its cache); the item that
/// shows it hands it out again when it's sent again.
const MAX_FILE_IMAGES: usize = 4096;

impl Images {
    /// A picture (PNG) a desktop view's action copied, for connection
    /// `conn` alone to fetch: in memory, the last [`MAX_COPIED`] kept.
    pub fn copied(&mut self, conn: u64, png: &[u8]) -> proto::ImageRef {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let key = format!("c:{n}");
        self.copied.push_back((key.clone(), conn, std::sync::Arc::from(png)));
        while self.copied.len() > MAX_COPIED {
            self.copied.pop_front();
        }
        proto::ImageRef(key)
    }

    /// A copied picture [`Images::copied`] handed connection `conn`.
    pub fn copied_for(&self, image: &proto::ImageRef, conn: u64) -> Option<std::sync::Arc<[u8]>> {
        (self.copied.iter())
            .find(|(key, c, _)| *key == image.0 && *c == conn)
            .map(|(_, _, png)| png.clone())
    }

    pub fn attachment(&mut self, attachment: &Attachment) -> proto::ImageRef {
        let name = attachment.path.file_name().map(|n| n.to_string_lossy().into_owned());
        let key = format!("a:{}", name.unwrap_or_default());
        self.paths.insert(key.clone(), attachment.path.clone());
        proto::ImageRef(key)
    }

    /// A project's icon, if it's a picture a phone can show.
    pub fn icon(&mut self, path: &Path) -> Option<proto::ImageRef> {
        attachments::media_type_for(path)?;
        let key = format!("i:{:016x}", fnv(path.as_os_str().as_encoded_bytes()));
        self.paths.insert(key.clone(), path.to_path_buf());
        Some(proto::ImageRef(key))
    }

    /// A picture on the Mac a transcript shows: one a tool read or showed,
    /// or one a reply links to. Only an absolute path, without `..`, to a
    /// kind of picture a phone can show, written out plainly (`/a/./b.png`
    /// and `/a//b.png` are `/a/b.png`, one ref). Nothing is read here (this
    /// runs on the main thread): serving it checks it's a regular file and
    /// not one of the app's secrets.
    pub fn file(&mut self, path: &Path) -> Option<proto::ImageRef> {
        let (proto::ImageRef(key), Staged::File(path)) = Self::stage_file(path)? else {
            return None;
        };
        Some(self.hand_out(key, path))
    }

    /// A PDF on this computer a transcript shows (`hal call preview show`),
    /// for [`proto::Request::Document`]: as [`Images::file`], for PDFs.
    pub fn document(&mut self, path: &Path) -> Option<proto::ImageRef> {
        let (proto::ImageRef(key), path) = Self::stage_document(path)?;
        Some(self.hand_out(key, path))
    }

    /// [`Images::document`]'s ref for `path`, handing nothing out.
    pub fn stage_document(path: &Path) -> Option<(proto::ImageRef, PathBuf)> {
        let pdf = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
        let path = plain_absolute(path).filter(|_| pdf)?;
        let key = format!("d:{:016x}", fnv(path.as_os_str().as_encoded_bytes()));
        Some((proto::ImageRef(key), path))
    }

    /// Whether `document` is a ref [`Images::document`] makes.
    pub fn is_document(document: &proto::ImageRef) -> bool {
        document.0.starts_with("d:")
    }

    /// Hand out file ref `key` for `path`, within [`MAX_FILE_IMAGES`].
    fn hand_out(&mut self, key: String, path: PathBuf) -> proto::ImageRef {
        if self.paths.insert(key.clone(), path).is_none() {
            self.files.push_back(key.clone());
            while self.files.len() > MAX_FILE_IMAGES {
                if let Some(old) = self.files.pop_front() {
                    self.paths.remove(&old);
                }
            }
        }
        proto::ImageRef(key)
    }

    /// The web pictures' URLs in `text`, remembered for the last
    /// [`MAX_READ`] texts.
    fn web_pictures(&mut self, text: &str) -> Vec<String> {
        let hash = fnv(text.as_bytes());
        match self.read.entry(hash) {
            std::collections::hash_map::Entry::Occupied(e) => e.get().clone(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let urls = crate::ui::markdown::web_pictures(text);
                e.insert(urls.clone());
                self.read_order.push_back(hash);
                while self.read_order.len() > MAX_READ {
                    if let Some(old) = self.read_order.pop_front() {
                        self.read.remove(&old);
                    }
                }
                urls
            }
        }
    }

    /// [`Images::file`]'s ref for `path`, handing nothing out: for a view's
    /// tree, which offers it only once it's sent (`views::offer_images`).
    pub fn stage_file(path: &Path) -> Option<(proto::ImageRef, Staged)> {
        attachments::media_type_for(path)?;
        let path = plain_absolute(path)?;
        let key = format!("f:{:016x}", fnv(path.as_os_str().as_encoded_bytes()));
        Some((proto::ImageRef(key), Staged::File(path)))
    }

    /// The web pictures (`http(s)` only) web markdown `text` shows, with
    /// refs named by a hash of the URL, so the ref is the same each time it's
    /// shown and a phone's cache stays good. Nothing is fetched or handed
    /// out here: offered to a connection once sent (`views::offer_images`),
    /// the Mac downloads it when a phone asks (`remote_image::for_phone`).
    pub fn stage_web_markdown(&mut self, text: &str) -> Vec<(proto::LinkedImage, Staged)> {
        self.web_pictures(text)
            .into_iter()
            .filter_map(|url| {
                if !crate::ui::markdown::is_web(&url) {
                    return None;
                }
                let key = format!("w:{:016x}", fnv(url.as_bytes()));
                let image = proto::ImageRef(key);
                Some((proto::LinkedImage { image, target: url.clone() }, Staged::Web(url)))
            })
            .collect()
    }

    /// Where a ref handed out points.
    pub fn get(&self, image: &proto::ImageRef) -> Option<&Path> {
        self.paths.get(&image.0).or_else(|| self.archived.get(&image.0)).map(PathBuf::as_path)
    }

    /// Hand out the refs `read` made converting an archived transcript (in
    /// a fresh [`Images`], off the main thread), within
    /// [`MAX_ARCHIVED_IMAGES`]: the first handed out go first. Only file and
    /// attachment refs (all an item's conversion makes).
    pub fn adopt_archived(&mut self, read: Images) {
        for (key, path) in read.paths {
            if self.paths.contains_key(&key) {
                continue;
            }
            if let std::collections::hash_map::Entry::Vacant(e) = self.archived.entry(key) {
                self.archived_order.push_back(e.key().clone());
                e.insert(path);
            }
        }
        while self.archived_order.len() > MAX_ARCHIVED_IMAGES {
            if let Some(old) = self.archived_order.pop_front() {
                self.archived.remove(&old);
            }
        }
    }
}

/// `path` written out plainly (`/a/./b` and `/a//b` are `/a/b`), if it's
/// absolute and has no `..`: one ref per file.
///
/// A path that starts with `/` is read the same way everywhere, so a
/// Windows desktop names a Mac's or a Linux server's files as that computer
/// does ([`crate::computers::links::preview_pictures`]); on Windows it's
/// also this drive's.
fn plain_absolute(path: &Path) -> Option<PathBuf> {
    if let Some(rooted) = path.to_str().filter(|p| p.starts_with('/')) {
        let separators: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
        let mut plain = String::with_capacity(rooted.len());
        for part in rooted.split(separators).filter(|p| !p.is_empty() && *p != ".") {
            if part == ".." {
                return None;
            }
            plain.push('/');
            plain.push_str(part);
        }
        if plain.is_empty() {
            plain.push('/');
        }
        return Some(PathBuf::from(plain));
    }
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return None;
    }
    Some(path.components().collect())
}

/// FNV-1a: stable across builds and runs.
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Every project, in the user's order, then the "No project" group
/// ([`proto::Project::projectless`]), always: a connection that wasn't
/// granted it gets the list without it ([`super::for_conn`]).
pub fn projects(cx: &App, images: &mut Images) -> Vec<proto::Project> {
    let state = app_state::get(cx);
    let state = state.read(cx);
    let ids = |p: &app_state::Project| p.threads.iter().map(|t| t.read(cx).id.clone()).collect();
    let orchestrate = crate::plugins::cli_thread::orchestrate_new(cx);
    let mut projects: Vec<proto::Project> = state
        .projects
        .iter()
        .map(|p| proto::Project {
            path: p.path.display().to_string(),
            name: p.name.to_string(),
            icon: p.icon().and_then(|icon| images.icon(icon)),
            threads: ids(p),
            git: p.is_git,
            projectless: false,
            orchestrate: orchestrate.as_ref().map(|on| on.contains(&p.path.plugin_path())),
        })
        .collect();
    projects.push(proto::Project {
        path: proto::PROJECTLESS_KEY.into(),
        name: state.projectless.name.to_string(),
        icon: None,
        threads: ids(&state.projectless),
        git: Some(false),
        projectless: true,
        orchestrate: orchestrate.map(|_| false),
    });
    projects
}

/// What a thread of `project` names as its [`proto::ThreadSummary::project`]:
/// its folder, or [`proto::PROJECTLESS_KEY`] for the "No project" group.
fn project_key(project: &app_state::Project, state: &app_state::AppState) -> String {
    if std::ptr::eq(project, &state.projectless) {
        proto::PROJECTLESS_KEY.into()
    } else {
        project.path.display().to_string()
    }
}

/// Every live thread's summary, by id, the "No project" group's too.
pub fn summaries(cx: &App) -> HashMap<String, proto::ThreadSummary> {
    let state = app_state::get(cx);
    let state = state.read(cx);
    let catalog = crate::agent::plugins::catalog();
    let mut all = HashMap::new();
    for project in state.projects.iter().chain([&state.projectless]) {
        let key = project_key(project, state);
        for thread in &project.threads {
            let summary = summary(thread.read(cx), &key, &catalog, cx);
            all.insert(summary.id.clone(), summary);
        }
    }
    all
}

/// One thread's summary, if it's live (not archived or deleted).
/// `catalog`: [`crate::agent::plugins::catalog`], read once per batch.
pub fn thread_summary(
    id: &str,
    catalog: &[(String, ModelInfo)],
    cx: &App,
) -> Option<proto::ThreadSummary> {
    let state = app_state::get(cx);
    let state = state.read(cx);
    state.projects.iter().chain([&state.projectless]).find_map(|project| {
        let thread = project.threads.iter().find(|t| t.read(cx).id == id)?;
        Some(summary(thread.read(cx), &project_key(project, state), catalog, cx))
    })
}

fn summary(
    t: &Thread,
    project: &str,
    catalog: &[(String, ModelInfo)],
    cx: &App,
) -> proto::ThreadSummary {
    let branch = t.checkout.as_ref().filter(|c| c.is_linked()).and_then(|c| c.branch.clone());
    let model = t.effective_model(cx);
    let view = thread_model(model.as_deref(), t.resolved_model.as_deref(), catalog);
    let (model_id, model_name, effort_levels) = match view {
        Some(v) => (v.id, Some(v.name), v.effort_levels),
        None => (None, None, Vec::new()),
    };
    // As `effective_provider`, from the model already looked up.
    let provider = t
        .provider
        .clone()
        .or_else(|| model.as_deref().and_then(crate::agent::plugins::provider_of))
        .map(|id| crate::agent::plugins::name(Some(&id)));
    proto::ThreadSummary {
        id: t.id.clone(),
        title: t.title.as_ref().map(ToString::to_string),
        project: project.to_owned(),
        cwd: t.cwd.display().to_string(),
        worktree_status: branch
            .as_ref()
            .and_then(|_| crate::worktree_status::of(t, cx))
            .map(crate::worktree_status::WorktreeStatus::to_proto),
        branch,
        status: match t.status {
            ThreadStatus::Idle => proto::ThreadStatus::Idle,
            ThreadStatus::Running => proto::ThreadStatus::Running,
        },
        turn_started_at: t.turn_started_at.filter(|_| t.is_running()),
        needs_input: t.needs_user(),
        pending_question: t.pending_question(),
        bg_agents: t.background_agent_count(),
        bg_commands: t.background_command_count(),
        unseen: t.finished_unseen(),
        asked: t.asked(),
        status_line: crate::status_line::line(t, cx),
        background: t.background(),
        updated_at: t.updated_at,
        parent: thread_parent(t.parent.as_ref()),
        reports_to: t.reports_to.clone(),
        model,
        model_id,
        model_name,
        effort: t.effort.clone(),
        effort_levels,
        provider,
        started: t.has_started(),
        // Shipped clients take `account` as Claude's.
        account: (t.effective_provider(cx).as_deref() == Some(crate::agent::CLAUDE))
            .then(|| t.remote_account(cx))
            .flatten(),
        provider_account: t.remote_account(cx),
        mode: Some(mode(t.mode)),
        context: t.context.as_ref().map(context),
        outbox: t.outbox.iter().map(outgoing).collect(),
        secret_requests: crate::secrets::requests_for(&t.id, cx)
            .into_iter()
            .map(|r| proto::SecretRequest { id: r.id, name: r.name, why: r.why })
            .collect(),
        archived_at: None,
        archive_gen: None,
        cache_expires_at: t.cache.map(|c| c.expires_at()),
        cache_ttl: t.cache.map(|c| c.ttl_secs),
        env: t.env.clone(),
    }
}

/// The thread that started a thread, for the phone. A plugin parent isn't
/// a thread it could open, so it's left out.
fn thread_parent(parent: Option<&ThreadParent>) -> Option<String> {
    match parent {
        Some(ThreadParent::Thread(id)) => Some(id.clone()),
        Some(ThreadParent::Plugin(_)) | None => None,
    }
}

/// One waiting outbox message on the wire.
fn outgoing(o: &crate::thread::Outgoing) -> proto::Outgoing {
    proto::Outgoing {
        id: o.id,
        text: o.text.clone(),
        state: match o.state {
            crate::thread::OutgoingState::Steering => proto::OutgoingState::Steering,
            crate::thread::OutgoingState::Queued => proto::OutgoingState::Queued,
        },
        attachments: u32::try_from(o.attachments.len()).unwrap_or(u32::MAX),
        sender: o.envelope.sender.as_ref().map(phone_label),
        unconfirmed: o.unconfirmed,
    }
}

/// A thread's permission mode on the wire.
pub fn mode(mode: PermissionMode) -> proto::PermissionMode {
    match mode {
        PermissionMode::Auto => proto::PermissionMode::Auto,
        PermissionMode::Ask => proto::PermissionMode::Ask,
        PermissionMode::AcceptEdits => proto::PermissionMode::AcceptEdits,
        PermissionMode::Plan => proto::PermissionMode::Plan,
        PermissionMode::FullAccess => proto::PermissionMode::FullAccess,
    }
}

/// A thread's context window, as the desktop's meter and breakdown read it.
fn context(c: &ContextUsage) -> proto::ContextUsage {
    proto::ContextUsage {
        total_tokens: c.total_tokens,
        max_tokens: c.max_tokens,
        auto_compact_at: c.auto_compact_at,
        slices: c
            .categories
            .iter()
            .map(|s| proto::ContextSlice {
                id: s.id.clone(),
                name: s.name.clone(),
                tokens: s.tokens,
                kind: match s.kind {
                    ContextKind::Used => proto::ContextKind::Used,
                    ContextKind::Buffer => proto::ContextKind::Buffer,
                    ContextKind::Free => proto::ContextKind::Free,
                },
            })
            .collect(),
        message_parts: c
            .message_parts
            .iter()
            .map(|(name, tokens)| proto::ContextPart { name: name.clone(), tokens: *tokens })
            .collect(),
    }
}

/// The model a thread runs (`model`, its effective one), as the desktop's
/// composer names it: one on its provider's default shows the model that
/// default resolved to (`resolved`).
pub fn thread_model(
    model: Option<&str>,
    resolved: Option<&str>,
    catalog: &[(String, ModelInfo)],
) -> Option<ModelView> {
    let selected =
        model.filter(|m| *m != "default" && !m.ends_with(":default")).or(resolved).or(model)?;
    model_view(selected, catalog)
}

/// A model as the desktop's composer shows it.
#[derive(Debug, PartialEq, Eq)]
pub struct ModelView {
    /// The [`proto::Model::value`] it's listed under, when known.
    pub id: Option<String>,
    pub name: String,
    pub effort_levels: Vec<String>,
}

/// The model `selected` (a thread's model, or the one its default resolved
/// to) names in `catalog` (qualified value, entry), named as the desktop's
/// composer names it (`hal_sdk::models::selected_model_name`). `None` for
/// an empty one.
pub fn model_view(selected: &str, catalog: &[(String, ModelInfo)]) -> Option<ModelView> {
    if selected.is_empty() {
        return None;
    }
    fn claude_id(v: &str) -> &str {
        v.strip_prefix("hal.claude:").unwrap_or(v)
    }
    if selected == "default" || selected.ends_with(":default") {
        let entry = catalog.iter().find(|(raw, _)| raw == selected);
        let name = entry
            .and_then(|(_, m)| {
                let d = m.description.trim();
                if claude_id(selected) == "default" {
                    match d.split_once("currently ") {
                        Some((_, rest)) => rest.split([')', '·']).next(),
                        None => d.split(" · ").next(),
                    }
                } else {
                    Some(m.display_name.as_str())
                }
            })
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or("Default");
        return Some(ModelView {
            id: Some(selected.to_owned()),
            name: name.to_owned(),
            effort_levels: entry.map(|(_, m)| m.effort_levels.clone()).unwrap_or_default(),
        });
    }
    let bare = selected.split('[').next().unwrap_or(selected);
    let found = catalog.iter().find_map(|(raw, m)| {
        if claude_id(raw) == "default" {
            return None;
        }
        let id = model_id(raw, &m.display_name, &m.description);
        let same = raw == selected
            || id == bare
            || (raw.starts_with("hal.claude:") && claude_id(&id) == bare);
        same.then_some((id, m))
    });
    Some(match found {
        Some((id, m)) => ModelView {
            id: Some(id),
            name: m.display_name.clone(),
            effort_levels: m.effort_levels.clone(),
        },
        // A provider plugin's model it no longer lists: its own name for it.
        None if crate::agent::plugins::provider_of(bare).is_some() => ModelView {
            id: Some(bare.to_owned()),
            name: bare.split_once(':').map_or(bare, |(_, model)| model).to_owned(),
            effort_levels: Vec::new(),
        },
        None => ModelView { id: None, name: pretty_model_id(bare), effort_levels: Vec::new() },
    })
}

/// "claude-opus-5-5" → "Opus 5.5", date suffixes and `[1m]` dropped
/// (`hal_sdk::models::pretty_model_id`).
fn pretty_model_id(id: &str) -> String {
    let id = id.split('[').next().unwrap_or(id);
    let parts: Vec<&str> =
        id.trim_start_matches("claude-").split('-').filter(|p| p.len() < 8).collect();
    let (words, nums): (Vec<&str>, Vec<&str>) =
        parts.iter().partition(|p| !p.chars().all(|c| c.is_ascii_digit()));
    let mut name: Vec<String> = words
        .iter()
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
        })
        .collect();
    if !nums.is_empty() {
        name.push(nums.join("."));
    }
    if name.is_empty() { id.to_owned() } else { name.join(" ") }
}

/// The effort a thread on a model taking `levels` runs at when it hasn't
/// chosen one the model takes, as the desktop's composer pins it: high,
/// else the model's top level; none for a model without levels.
pub fn pinned_effort(current: Option<&str>, levels: &[String]) -> Option<String> {
    if let Some(effort) = current.filter(|e| levels.iter().any(|l| l == e)) {
        return Some(effort.to_owned());
    }
    if levels.iter().any(|l| l == "high") {
        return Some("high".to_owned());
    }
    levels.last().cloned()
}

pub fn archived(entry: &ArchivedEntry) -> proto::ThreadSummary {
    // Its scratch folder isn't recorded, and isn't a place to go anyway.
    let (project, cwd) = if entry.projectless {
        (proto::PROJECTLESS_KEY.to_owned(), String::new())
    } else {
        let project = entry.project.display().to_string();
        (project.clone(), project)
    };
    proto::ThreadSummary {
        id: entry.id.clone(),
        title: entry.title.clone(),
        cwd,
        project,
        branch: None,
        worktree_status: None,
        status: proto::ThreadStatus::Idle,
        turn_started_at: None,
        needs_input: false,
        pending_question: false,
        bg_agents: 0,
        bg_commands: 0,
        unseen: false,
        asked: None,
        status_line: None,
        background: false,
        updated_at: entry.updated_at,
        parent: thread_parent(entry.parent.as_ref()),
        reports_to: None,
        model: None,
        model_id: None,
        model_name: None,
        effort: None,
        effort_levels: Vec::new(),
        provider: None,
        started: false,
        account: None,
        provider_account: None,
        mode: None,
        context: None,
        outbox: Vec::new(),
        secret_requests: Vec::new(),
        archived_at: Some(entry.archived_at),
        archive_gen: Some(entry.archive_gen),
        cache_expires_at: None,
        cache_ttl: None,
        env: Default::default(),
    }
}

/// Whether an archived thread matches every word of `query` (its title,
/// first message or project).
pub fn archived_matches(entry: &ArchivedEntry, query: &str) -> bool {
    let title = entry.title.as_deref().unwrap_or_default();
    has_words(&format!("{title} {} {}", entry.preview, entry.project.display()), query)
}

/// Whether an archived thread's title or first message has every word of
/// `query`: a search within its project, whose folder would match them all.
pub fn archived_says(entry: &ArchivedEntry, query: &str) -> bool {
    let title = entry.title.as_deref().unwrap_or_default();
    has_words(&format!("{title} {}", entry.preview), query)
}

fn has_words(text: &str, query: &str) -> bool {
    let text = text.to_lowercase();
    query.split_whitespace().all(|word| text.contains(&word.to_lowercase()))
}

/// A transcript item, at `ix`.
pub fn item(item: &Item, ix: usize, cwd: &Path, images: &mut Images) -> proto::Item {
    converted(item, ix, cwd, images).0
}

/// A transcript item at `ix`, and its meta at revision `rev`
/// ([`proto::Feature::RichItems`]), made from the same conversion: a tool's
/// input is parsed and serialized once for both.
pub fn item_with_meta(
    item: &Item,
    ix: usize,
    rev: u64,
    cwd: &Path,
    images: &mut Images,
) -> (proto::Item, Box<proto::ItemMeta>) {
    let (out, input_bytes) = converted(item, ix, cwd, images);
    let meta = item_meta(item, &out, input_bytes, rev);
    (out, Box::new(meta))
}

/// [`item`], and a tool's whole input size as JSON before it was cut short.
fn converted(item: &Item, ix: usize, cwd: &Path, images: &mut Images) -> (proto::Item, usize) {
    let mut input_bytes = 0;
    let kind = match &item.kind {
        ItemKind::User { text, attachments, sender, .. } => proto::ItemKind::User {
            // A phone's message is stored as typed: anything that looks like a
            // header in it was typed too.
            text: match sender {
                Some(Sender::Mobile { .. }) | None => text.clone(),
                Some(_) => Sender::strip_header(text).to_owned(),
            },
            images: attachments.iter().map(|a| images.attachment(a)).collect(),
            sender: sender.as_ref().map(phone_label),
            from_other: sender.as_ref().map(|s| !matches!(s, Sender::Mobile { .. })),
        },
        ItemKind::Assistant { text, streaming } => proto::ItemKind::Assistant {
            text: text.clone(),
            streaming: *streaming,
            images: linked_images(text)
                .into_iter()
                .filter_map(|(target, path)| {
                    Some(proto::LinkedImage { image: images.file(&path)?, target })
                })
                .collect(),
        },
        ItemKind::Thinking { text, streaming, .. } => {
            proto::ItemKind::Thinking { text: text.clone(), streaming: *streaming }
        }
        ItemKind::Tool(tool) => {
            let input = tool_input(tool);
            let mut input_text = if input.is_null() { String::new() } else { input.to_string() };
            input_bytes = input_text.len();
            proto::truncate(&mut input_text);
            let output = tool.output.as_ref().map(|output| {
                let mut text = output.content.clone();
                let truncated = proto::truncate(&mut text);
                proto::ToolOutput { text, error: output.is_error, truncated }
            });
            let permission = tool.permission.as_ref().map(|p| match p {
                PermissionState::Pending(request) => proto::Permission::Pending {
                    description: request.description.clone(),
                    can_remember: !request.suggestions.is_empty(),
                },
                PermissionState::Allowed => proto::Permission::Allowed,
                PermissionState::Denied => proto::Permission::Denied,
            });
            let questions = if tool.name == QUESTION_TOOL { questions(&input) } else { Vec::new() };
            // Captions stay with their pictures: only those a phone may have.
            let files = tool_images(&tool.name, &input, tool.output.as_ref(), cwd);
            let shown: Vec<(proto::ImageRef, Option<String>)> = (files.iter())
                .filter_map(|(path, caption)| Some((images.file(path)?, caption.clone())))
                .collect();
            // The PDFs a preview call showed, for a client to open.
            let documents = if tool.name == hal_call::TOOL {
                files.iter().filter_map(|(path, _)| images.document(path)).collect()
            } else {
                Vec::new()
            };
            let image_captions = if shown.iter().any(|(_, caption)| caption.is_some()) {
                shown.iter().map(|(_, caption)| caption.clone().unwrap_or_default()).collect()
            } else {
                Vec::new()
            };
            proto::ItemKind::Tool(proto::Tool {
                summary: crate::ui::tool_summary(&tool.name, &input, cwd),
                name: tool.name.clone(),
                input: input_text,
                output,
                permission,
                questions,
                answers: tool
                    .answers
                    .iter()
                    .flatten()
                    .map(|(question, answer)| proto::Answer {
                        question: question.clone(),
                        answer: answer.clone(),
                    })
                    .collect(),
                images: shown.iter().map(|(image, _)| image.clone()).collect(),
                image_captions,
                documents,
            })
        }
        ItemKind::TurnEnd { result, turn_cost } => {
            let (error, subtype) = turn_outcome(result.is_error, &result.subtype);
            proto::ItemKind::TurnEnd {
                error,
                subtype,
                duration_ms: result.duration_ms,
                cost_usd: *turn_cost,
            }
        }
        // What a folder-gone notice offers is the thread's: [`folder_gone`].
        ItemKind::Notice { text, error, divider } => proto::ItemKind::Notice {
            text: text.clone(),
            error: *error,
            divider: *divider,
            folder_gone: None,
        },
    };
    (proto::Item { id: item.id, ix: ix as u64, at: item.at, kind, meta: None }, input_bytes)
}

/// Fill in what `thread`'s notice among `items` saying its folder is gone
/// offers, while it waits for a choice ([`Thread::folder_gone_offer`]).
pub fn folder_gone(items: &mut [proto::Item], thread: &Thread) {
    for item in items {
        folder_gone_of(item, thread);
    }
}

/// [`folder_gone`] for one item.
pub fn folder_gone_of(item: &mut proto::Item, thread: &Thread) {
    if let proto::ItemKind::Notice { folder_gone, .. } = &mut item.kind
        && let Some(options) = thread.folder_gone_offer(item.id)
    {
        *folder_gone = Some(proto::FolderGone {
            recreate: options.recreate.as_ref().map(|(_, name)| name.clone()),
            continue_in: options.elsewhere.as_ref().map(|to| to.display().to_string()),
        });
    }
}

/// A tool call's input. While it streams in, it's still partial JSON.
fn tool_input(tool: &crate::thread::ToolCall) -> Value {
    if tool.input.is_null() && !tool.partial_input.is_empty() {
        serde_json::from_str(&tool.partial_input).unwrap_or(Value::Null)
    } else {
        tool.input.clone()
    }
}

/// What a [`proto::Feature::RichItems`] connection gets with `item`, at
/// revision `rev` (`AppState::item_revs`): `out` is its conversion, and
/// `input_bytes` a tool's whole input size.
fn item_meta(item: &Item, out: &proto::Item, input_bytes: usize, rev: u64) -> proto::ItemMeta {
    use proto::ItemStatus as S;
    let mut meta = proto::ItemMeta {
        rev,
        turn: item.turn_id.clone(),
        forkable: item.fork_from.is_some(),
        ..proto::ItemMeta::default()
    };
    let first_line =
        |text: &str| proto::preview(text.lines().find(|l| !l.trim().is_empty()).unwrap_or(""));
    match &item.kind {
        ItemKind::User { text, sender, meta: tags, .. } => {
            let text = match sender {
                Some(Sender::Mobile { .. }) | None => text.as_str(),
                Some(_) => Sender::strip_header(text),
            };
            meta.tags.clone_from(tags);
            meta.label = first_line(text);
            meta.preview = proto::preview(text);
            meta.sender = sender.as_ref().map(|sender| proto::SenderInfo {
                name: phone_label(sender),
                reference: sender.reference(),
            });
        }
        ItemKind::Assistant { text, streaming } | ItemKind::Thinking { text, streaming, .. } => {
            meta.label = first_line(text);
            meta.preview = proto::preview(text);
            meta.streaming = *streaming;
            meta.status = if *streaming { S::Running } else { S::Done };
        }
        ItemKind::Tool(tool) => {
            if let proto::ItemKind::Tool(converted) = &out.kind {
                meta.label.clone_from(&converted.summary);
            }
            meta.preview =
                tool.output.as_ref().map(|o| proto::preview(&o.content)).unwrap_or_default();
            meta.streaming = tool.input.is_null() && !tool.partial_input.is_empty();
            let asking =
                tool.name == QUESTION_TOOL && tool.answers.is_none() && tool.output.is_none();
            meta.status = match (&tool.permission, &tool.output) {
                (Some(PermissionState::Pending(_)), _) => S::Waiting,
                _ if asking => S::Waiting,
                (Some(PermissionState::Denied), _) => S::Failed,
                (_, Some(output)) if output.is_error => S::Failed,
                (_, Some(_)) => S::Done,
                (_, None) => S::Running,
            };
            meta.tool = Some(proto::ToolMeta {
                id: tool.id.clone(),
                input_bytes: input_bytes as u64,
                output_bytes: tool.output.as_ref().map(|o| o.content.len() as u64),
                sub_steps: u32::try_from(tool.subagent.len()).unwrap_or(u32::MAX),
                last_step: tool.subagent.last().map(|step| match step {
                    crate::thread::SubStep::Text(text) => proto::preview(text),
                    crate::thread::SubStep::Tool { name, summary, .. } => {
                        proto::preview(&format!("{name} {summary}"))
                    }
                }),
            });
        }
        ItemKind::TurnEnd { result, .. } => {
            let (error, subtype) = turn_outcome(result.is_error, &result.subtype);
            meta.label = subtype;
            meta.status = if error { S::Failed } else { S::Done };
            meta.turn_end = Some(proto::TurnEndMeta {
                message: result.result.clone(),
                output_tokens: result.output_tokens,
            });
        }
        ItemKind::Notice { text, error, .. } => {
            meta.label = first_line(text);
            meta.preview = proto::preview(text);
            meta.status = if *error { S::Failed } else { S::Done };
        }
    }
    meta
}

/// The whole of `part` of an item ([`item_detail`]), before it's cut into
/// chunks.
pub enum Detail<'a> {
    /// Its text, borrowed: each chunk copies only its own slice of a long
    /// output.
    Text(&'a str),
    /// A value to write out as JSON first (a tool's input, a subagent's
    /// steps). Slow for a big one (8 ms for 8 MB), so it's written off the
    /// main thread, once for all its chunks.
    Json(Value),
}

/// The whole of `part` of `item` ([`proto::Request::ItemDetail`]).
pub fn item_detail(item: &Item, part: proto::DetailPart) -> Result<Detail<'_>, String> {
    let ItemKind::Tool(tool) = &item.kind else {
        return Err("Only tool calls have details.".into());
    };
    match part {
        proto::DetailPart::ToolInput => {
            let input = tool_input(tool);
            Ok(if input.is_null() { Detail::Text("") } else { Detail::Json(input) })
        }
        proto::DetailPart::ToolOutput => {
            Ok(Detail::Text(tool.output.as_ref().map_or("", |o| o.content.as_str())))
        }
        proto::DetailPart::SubSteps => {
            let steps: Vec<proto::SubStep> = tool
                .subagent
                .iter()
                .map(|step| match step {
                    crate::thread::SubStep::Text(text) => {
                        proto::SubStep::Text { text: text.clone() }
                    }
                    crate::thread::SubStep::Tool { id, name, summary, status } => {
                        proto::SubStep::Tool {
                            id: id.clone(),
                            name: name.clone(),
                            summary: summary.clone(),
                            status: match status {
                                crate::thread::SubStatus::Running => proto::SubStepStatus::Running,
                                crate::thread::SubStatus::Done => proto::SubStepStatus::Done,
                                crate::thread::SubStatus::Failed => proto::SubStepStatus::Failed,
                            },
                        }
                    }
                })
                .collect();
            serde_json::to_value(&steps).map(Detail::Json).map_err(|e| e.to_string())
        }
        proto::DetailPart::Unknown => {
            Err("The remote computer doesn't know that detail: update it.".into())
        }
    }
}

/// The pictures a tool call read or showed, as the desktop's transcript
/// shows them, each with the caption the agent gave it: a `Read` (Claude
/// Code's, or Antigravity's `read_file` as the app names it) of a picture,
/// or `hal call preview show`/`show-at` (read by the shared parser,
/// [`hal_call::preview_show`]). Only once it succeeded. Relative paths are
/// taken from `cwd`, as the preview takes them; [`Images::file`] decides
/// which a phone may have.
fn tool_images(
    name: &str,
    input: &Value,
    output: Option<&crate::thread::ToolOutput>,
    cwd: &Path,
) -> Vec<(PathBuf, Option<String>)> {
    if output.is_none_or(|o| o.is_error) {
        return Vec::new();
    }
    let at = |path: &str| {
        let path = path.trim();
        (!path.is_empty()).then(|| cwd.join(path))
    };
    let field = |keys: &[&str]| keys.iter().find_map(|k| input.get(*k).and_then(Value::as_str));
    let uncaptioned = |path: Option<PathBuf>| path.map(|p| (p, None)).into_iter().collect();
    match name {
        "Read" => uncaptioned(field(&["file_path"]).and_then(at)),
        "read_file" | "view_file" => {
            uncaptioned(field(&["file_path", "Path", "AbsolutePath", "path"]).and_then(at))
        }
        hal_call::TOOL => {
            let Some(args) = input.get("args").and_then(Value::as_array) else {
                return Vec::new();
            };
            // `show-at`'s index may come as a JSON number: its word.
            let words: Vec<String> = args
                .iter()
                .map(|a| a.as_str().map_or_else(|| a.to_string(), str::to_owned))
                .collect();
            let show = match words.as_slice() {
                [call, plugin, method, rest @ ..]
                    if call == "call" && hal_call::is_preview(plugin) =>
                {
                    hal_call::preview_show(method, rest)
                }
                _ => return Vec::new(),
            };
            show.map(|show| show.files)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|file| Some((at(&file.path)?, file.caption)))
                .collect()
        }
        _ => Vec::new(),
    }
}

/// The pictures on the Mac a reply links to, in order, each with its link's
/// destination as markdown reads it: `[a](/abs/a.png)`, `![b](file:///b.jpg)`
/// and reference-style links. Web links, relative paths and other files are
/// left out. As the desktop's transcript finds them (`images.rs`), plus
/// image syntax. Repeats are kept once.
fn linked_images(text: &str) -> Vec<(String, PathBuf)> {
    use pulldown_cmark::{Event, Options, Parser, Tag};
    // Cheap test first: replies stream in and are converted on every change.
    if !text.contains('/') || !(text.contains("](") || text.contains("]:") || text.contains('<')) {
        return Vec::new();
    }
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for event in Parser::new_ext(text, options) {
        let (Event::Start(Tag::Link { dest_url, .. }) | Event::Start(Tag::Image { dest_url, .. })) =
            event
        else {
            continue;
        };
        let Some(path) = local_path(&dest_url) else { continue };
        let seen = out.iter().any(|(target, _)| target.as_str() == &*dest_url);
        if !seen && attachments::media_type_for(&path).is_some() {
            out.push((dest_url.into_string(), path));
        }
    }
    out
}

/// The file a link points to, if it's an absolute path or a `file://` URL.
fn local_path(dest: &str) -> Option<PathBuf> {
    if dest.starts_with('/') && !dest.starts_with("//") {
        return Some(PathBuf::from(dest));
    }
    if !dest.get(..7)?.eq_ignore_ascii_case("file://") {
        return None;
    }
    crate::ui::markdown::file_url_path(&url::Url::parse(dest).ok()?).map(PathBuf::from)
}

/// How a turn ended, as the phone shows it: stopped (by the user, here or
/// on the phone) is `interrupted` and not an error, as the desktop shows it
/// ("Interrupted", not in red; [`crate::tokens::TurnStatus::from_turn_end`]).
pub(crate) fn turn_outcome(is_error: bool, subtype: &str) -> (bool, String) {
    use crate::tokens::TurnStatus;
    match TurnStatus::from_turn_end(is_error, subtype) {
        TurnStatus::Interrupted => (false, "interrupted".to_owned()),
        _ => (is_error, subtype.to_owned()),
    }
}

/// A model's exact id, as the desktop's picker has it (`hal_sdk::models::
/// model_id`): a Claude alias (`hal.claude:opus`) becomes its versioned id
/// (`hal.claude:claude-opus-5-5`) when its name or description says the
/// version; anything else stays as it is.
pub fn model_id(value: &str, display_name: &str, description: &str) -> String {
    let Some(bare) = value.strip_prefix("hal.claude:") else { return value.to_owned() };
    if bare.starts_with("claude-") {
        return value.to_owned();
    }
    match family_version(value, display_name, description) {
        Some((family, version)) => {
            let version: Vec<String> = version.iter().map(u32::to_string).collect();
            format!("hal.claude:claude-{}-{}", family.to_lowercase(), version.join("-"))
        }
        None => value.to_owned(),
    }
}

/// A Claude model's family and version from its name ("Opus 5.5"), else
/// its description's start when that names the same family
/// (`hal_sdk::models::family_version`). `None` for other providers' models.
fn family_version<'m>(
    value: &str,
    display_name: &'m str,
    description: &'m str,
) -> Option<(&'m str, Vec<u32>)> {
    if !value.starts_with("hal.claude:") {
        return None;
    }
    fn parse(name: &str) -> Option<(&str, Vec<u32>)> {
        let (family, version) = name.trim().split_once(' ')?;
        let version: Option<Vec<u32>> = version.trim().split('.').map(|n| n.parse().ok()).collect();
        Some((family, version?))
    }
    parse(display_name).or_else(|| {
        let (family, version) = parse(description.split(" · ").next()?)?;
        // Only the same family: a description could start with anything.
        family.eq_ignore_ascii_case(display_name.trim()).then_some((family, version))
    })
}

/// A model as a provider lists it: its qualified value (`<provider>:<value>`)
/// and what the phone gets for it.
pub struct Listed {
    pub raw: String,
    pub model: proto::Model,
}

/// What turns a provider's account's bare model id (`opus`) into the
/// [`proto::Model::value`] the phone lists it under
/// (`hal.claude:claude-opus-5-5`); one not in `listed` stays
/// `<provider>:<id>`.
pub fn account_model_value(listed: &[Listed]) -> impl Fn(&str, &str) -> String + use<> {
    let values: HashMap<String, String> =
        listed.iter().map(|l| (l.raw.clone(), l.model.value.clone())).collect();
    move |provider, bare| {
        let raw = format!("{provider}:{bare}");
        values.get(&raw).cloned().unwrap_or(raw)
    }
}

/// The models the desktop's picker shows (`hal_sdk::models::latest` less the
/// models unticked in Settings), in order: one per exact id, the newest of each
/// Claude family, without the CLI's "default" entry; dropping every model in
/// `hidden` unless it is the `default` (or hiding all of them would leave the
/// picker empty). `default` is always kept and marked (once).
pub fn picker_models(
    listed: Vec<Listed>,
    default: Option<&str>,
    hidden: &[String],
) -> Vec<proto::Model> {
    let is_default = |l: &Listed| default.is_some_and(|d| d == l.model.value || d == l.raw);
    let versions: Vec<(String, Vec<u32>)> = listed
        .iter()
        .filter_map(|l| family_version(&l.raw, &l.model.display_name, &l.model.description))
        .map(|(family, version)| (family.to_ascii_lowercase(), version))
        .collect();
    let mut seen: Vec<String> = Vec::new();
    let mut marked = false;
    let mut out = Vec::new();
    // The default's entry first wins its value, so a duplicate can't hide it.
    let order: Vec<usize> = (0..listed.len())
        .filter(|&i| is_default(&listed[i]))
        .chain((0..listed.len()).filter(|&i| !is_default(&listed[i])))
        .collect();
    let mut keep = vec![false; listed.len()];
    for i in order {
        let l = &listed[i];
        if seen.contains(&l.model.value) {
            continue;
        }
        let chosen = is_default(l);
        let named = !l.raw.ends_with(":default") || !l.raw.starts_with("hal.claude:");
        let newest = match family_version(&l.raw, &l.model.display_name, &l.model.description) {
            Some((family, version)) => {
                !versions.iter().any(|(f, v)| f.eq_ignore_ascii_case(family) && *v > version)
            }
            None => true,
        };
        if chosen || (named && newest) {
            seen.push(l.model.value.clone());
            keep[i] = true;
        }
    }
    for (i, mut l) in listed.into_iter().enumerate() {
        if !keep[i] {
            continue;
        }
        l.model.default = !marked && is_default(&l);
        marked |= l.model.default;
        out.push(l.model);
    }
    let has_visible = out.iter().any(|m| m.default || !hidden.contains(&m.value));
    if has_visible {
        out.retain(|m| m.default || !hidden.contains(&m.value));
    }
    out
}

/// What the phone shows a message's sender as: the device's name for a
/// message from a phone ("Pixel 9"), else whom it names.
fn phone_label(sender: &Sender) -> String {
    match sender {
        Sender::Mobile { name, .. } => name.clone(),
        other => other.name(),
    }
}

/// The tool that asks the user questions (answered with
/// [`proto::Request::AnswerQuestion`], not a permission answer).
pub const QUESTION_TOOL: &str = "AskUserQuestion";

/// What an AskUserQuestion call asks.
pub fn questions(input: &Value) -> Vec<proto::Question> {
    let Some(questions) = input["questions"].as_array() else { return Vec::new() };
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    questions
        .iter()
        .map(|q| proto::Question {
            question: text(&q["question"]),
            header: text(&q["header"]),
            options: q["options"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|o| proto::QuestionOption {
                    label: text(&o["label"]),
                    description: text(&o["description"]),
                })
                .collect(),
            multi_select: q["multiSelect"].as_bool().unwrap_or(false),
        })
        .filter(|q| !q.question.is_empty())
        .collect()
}

/// Where the user typed a turn's message, for whether phones hear of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnFrom {
    /// On this Mac (or not by the user's hand on a paired device).
    Here,
    /// On a paired phone.
    Phone,
    /// On another computer running Halicarnassus, paired with this one.
    Computer,
}

/// Where the latest human user message in the current/latest turn was
/// typed.
pub fn last_turn_from(thread: &Thread) -> TurnFrom {
    let Ok(items) = thread.history() else { return TurnFrom::Here };
    last_user_from(latest_turn_items(thread, items))
}

fn last_user_from(items: &[Item]) -> TurnFrom {
    items
        .iter()
        .rev()
        .find_map(|item| match &item.kind {
            ItemKind::User { sender, .. } if sender.as_ref().is_none_or(Sender::is_user) => {
                Some(match sender {
                    Some(Sender::Mobile { computer: true, .. }) => TurnFrom::Computer,
                    Some(Sender::Mobile { .. }) => TurnFrom::Phone,
                    _ => TurnFrom::Here,
                })
            }
            _ => None,
        })
        .unwrap_or(TurnFrom::Here)
}

/// Items belonging to the current or most recently completed turn: from the
/// latest turn record's `user_item` when available, else after the previous
/// `TurnEnd`.
fn latest_turn_items<'a>(thread: &Thread, items: &'a [Item]) -> &'a [Item] {
    if let Some(user_item) = thread.turns.last().and_then(|t| t.user_item)
        && let Some(start) = items.iter().rposition(|i| i.id == user_item)
    {
        return &items[start..];
    }
    let before_trailing_end =
        match items.iter().rposition(|i| !matches!(i.kind, ItemKind::TurnEnd { .. })) {
            Some(ix) => ix + 1,
            None => 0,
        };
    let start = items[..before_trailing_end]
        .iter()
        .rposition(|i| matches!(i.kind, ItemKind::TurnEnd { .. }))
        .map_or(0, |ix| ix + 1);
    &items[start..]
}

/// Whether the user is waiting on `turn` (at least one human-typed user
/// message in the turn, or no user messages at all in a parentless thread).
fn turn_for_user(turn: &[Item], has_parent: bool) -> bool {
    let mut saw_user = false;
    for item in turn {
        if let ItemKind::User { sender, .. } = &item.kind {
            saw_user = true;
            if sender.as_ref().is_none_or(Sender::is_user) {
                return true;
            }
        }
    }
    !saw_user && !has_parent
}

/// What to tell a phone about a thread's turn that just ended, or `None`
/// for one not worth a notification (background, non-user turn,
/// housekeeping, or stopped).
pub fn turn_finished(thread: &Thread, project: &str) -> Option<proto::Notification> {
    // Background threads report to their caller rather than to the user
    // (matching desktop toasts).
    if thread.background() {
        return None;
    }
    // Housekeeping, or stopped by the user (here or on the phone).
    let stopped = thread
        .turns
        .last()
        .is_some_and(|turn| turn.status == crate::tokens::TurnStatus::Interrupted);
    if thread.last_turn_quiet() || stopped {
        return None;
    }
    let items = thread.history().ok()?;
    let turn = latest_turn_items(thread, items);
    if !turn_for_user(turn, thread.parent.is_some()) {
        return None;
    }
    let failed = crate::status_line::failure(turn);
    let reply = turn.iter().rev().find_map(|i| match &i.kind {
        ItemKind::Assistant { text, .. } if !text.trim().is_empty() => Some(text.as_str()),
        _ => None,
    });
    // The turn ended on a question (`Thread::asked` is set by the result
    // that ends the turn, before this runs): tell it as one, in its words.
    let question = thread.asked().and_then(|id| crate::status_line::question(thread.item(id)?));
    let (kind, body) = match (failed, question) {
        (Some(err), _) => (proto::NotificationKind::Failed, err),
        (None, Some(question)) => (proto::NotificationKind::Asked, question),
        (None, None) => (proto::NotificationKind::Finished, reply.unwrap_or("Done.").to_owned()),
    };
    Some(proto::Notification {
        thread: thread.id.clone(),
        kind,
        title: title(thread, project),
        body: one_line(&body),
    })
}

/// What to tell a phone about a prompt or question waiting on `item`.
pub fn needs_input(thread: &Thread, item: u64, project: &str) -> Option<proto::Notification> {
    let ItemKind::Tool(tool) = &thread.item(item)?.kind else { return None };
    Some(proto::Notification {
        thread: thread.id.clone(),
        kind: proto::NotificationKind::NeedsInput,
        title: title(thread, project),
        body: crate::status_line::prompt(tool, &thread.cwd),
    })
}

pub(super) fn title(thread: &Thread, project: &str) -> String {
    thread.title.as_ref().map_or_else(|| project.to_owned(), ToString::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ask_user_questions() {
        let input = serde_json::json!({"questions": [
            {"question": "Which auth?", "header": "Auth", "multiSelect": true,
             "options": [{"label": "OAuth", "description": "Sign in"}, {"label": "Token"}]},
            {"header": "No question"}
        ]});
        let questions = questions(&input);
        assert_eq!(questions.len(), 1);
        let q = &questions[0];
        assert_eq!(
            (q.question.as_str(), q.header.as_str(), q.multi_select),
            ("Which auth?", "Auth", true)
        );
        assert_eq!(q.options[1].label, "Token");
        assert_eq!(q.options[1].description, "");
        assert!(super::questions(&Value::Null).is_empty());
    }

    #[test]
    fn model_ids_match_the_desktop_pickers() {
        assert_eq!(model_id("hal.claude:opus", "Opus 5.5", ""), "hal.claude:claude-opus-5-5");
        assert_eq!(
            model_id("hal.claude:haiku", "Haiku", "Haiku 5.5 · fastest"),
            "hal.claude:claude-haiku-5-5"
        );
        // The CLI's default, exact ids and other providers stay as they are.
        assert_eq!(
            model_id("hal.claude:default", "Default (recommended)", "Opus 5.5 · …"),
            "hal.claude:default"
        );
        assert_eq!(model_id("hal.claude:claude-opus-5-5", "x", ""), "hal.claude:claude-opus-5-5");
        assert_eq!(
            model_id("hal.antigravity:gemini-4-neon", "Gemini 4 Neon", ""),
            "hal.antigravity:gemini-4-neon"
        );
    }

    fn listed(raw: &str, name: &str) -> Listed {
        Listed {
            raw: raw.into(),
            model: proto::Model {
                value: model_id(raw, name, ""),
                display_name: name.into(),
                description: String::new(),
                provider: "p".into(),
                effort_levels: Vec::new(),
                default: false,
                icon: None,
                group: None,
                modes: Vec::new(),
            },
        }
    }

    #[test]
    fn an_accounts_models_go_by_the_phones_ids() {
        let listed =
            [listed("hal.claude:opus", "Opus 5.5"), listed("hal.claude:qwen3:8b", "qwen3:8b")];
        let value = account_model_value(&listed);
        assert_eq!(value("hal.claude", "opus"), "hal.claude:claude-opus-5-5");
        assert_eq!(value("hal.claude", "qwen3:8b"), "hal.claude:qwen3:8b");
        assert_eq!(value("hal.claude", "sonnet"), "hal.claude:sonnet");
        assert_eq!(value("hal.codex", "gpt-6"), "hal.codex:gpt-6");
    }

    #[test]
    fn the_phone_gets_the_pickers_models_once_each() {
        let all = || {
            vec![
                listed("hal.claude:default", "Default (recommended)"),
                listed("hal.claude:opus", "Opus 5.5"),
                listed("hal.claude:claude-opus-5-5", "Opus 5.5"),
                listed("hal.claude:claude-opus-5-1", "Opus 5.1"),
                listed("hal.claude:haiku", "Haiku 5.5"),
                listed("hal.antigravity:gemini-4-neon", "Gemini 4 Neon"),
            ]
        };
        let values = |models: &[proto::Model]| {
            models.iter().map(|m| (m.value.clone(), m.default)).collect::<Vec<_>>()
        };
        let models = picker_models(all(), Some("hal.claude:claude-haiku-5-5"), &[]);
        assert_eq!(
            values(&models),
            [
                ("hal.claude:claude-opus-5-5".to_owned(), false),
                ("hal.claude:claude-haiku-5-5".to_owned(), true),
                ("hal.antigravity:gemini-4-neon".to_owned(), false),
            ]
        );
        // An older version kept because it's the default, by its alias too.
        let models = picker_models(all(), Some("hal.claude:claude-opus-5-1"), &[]);
        assert!(values(&models).contains(&("hal.claude:claude-opus-5-1".to_owned(), true)));
        let models = picker_models(all(), Some("hal.claude:default"), &[]);
        assert_eq!(values(&models)[0], ("hal.claude:default".to_owned(), true));
        assert_eq!(models.iter().filter(|m| m.default).count(), 1);
    }

    #[test]
    fn hidden_models_leave_the_phone_picker_but_keep_default_and_never_empty_it() {
        let all = || {
            vec![
                listed("hal.claude:opus", "Opus 5.5"),
                listed("hal.claude:haiku", "Haiku 5.5"),
                listed("hal.antigravity:gemini-4-neon", "Gemini 4 Neon"),
            ]
        };
        fn ids(models: &[proto::Model]) -> Vec<&str> {
            models.iter().map(|m| m.value.as_str()).collect()
        }

        // Unticked models are omitted.
        let hidden = vec!["hal.claude:claude-haiku-5-5".to_owned()];
        let models = picker_models(all(), Some("hal.claude:claude-opus-5-5"), &hidden);
        assert_eq!(ids(&models), ["hal.claude:claude-opus-5-5", "hal.antigravity:gemini-4-neon"]);

        // The default stays even if it's in hidden.
        let hidden =
            vec!["hal.claude:claude-opus-5-5".to_owned(), "hal.claude:claude-haiku-5-5".to_owned()];
        let models = picker_models(all(), Some("hal.claude:claude-opus-5-5"), &hidden);
        assert_eq!(ids(&models), ["hal.claude:claude-opus-5-5", "hal.antigravity:gemini-4-neon"]);

        // Hiding every model never empties the picker.
        let hidden = vec![
            "hal.claude:claude-opus-5-5".to_owned(),
            "hal.claude:claude-haiku-5-5".to_owned(),
            "hal.antigravity:gemini-4-neon".to_owned(),
        ];
        let models = picker_models(all(), None, &hidden);
        assert_eq!(
            ids(&models),
            [
                "hal.claude:claude-opus-5-5",
                "hal.claude:claude-haiku-5-5",
                "hal.antigravity:gemini-4-neon",
            ]
        );
    }

    #[test]
    fn the_phone_sees_who_sent_a_message() {
        let convert = |sender: Option<Sender>, text: &str, images: &mut Images| {
            let stored = Item {
                id: 1,
                kind: ItemKind::User {
                    text: text.into(),
                    attachments: Vec::new(),
                    sender,
                    meta: Default::default(),
                },
                at: None,
                fork_from: None,
                message: None,
                git: None,
                turn_id: None,
            };
            item(&stored, 0, Path::new("/repo"), images)
        };
        let user = |item: proto::Item| match item.kind {
            proto::ItemKind::User { text, sender, from_other, .. } => (text, sender, from_other),
            other => panic!("a user item, not {other:?}"),
        };
        let mut images = Images::default();
        let phone = Sender::Mobile { device: "d1".into(), name: "Pixel 9".into(), computer: false };
        let (text, sender, from_other) = user(convert(Some(phone), "Run the tests", &mut images));
        assert_eq!(text, "Run the tests");
        assert_eq!(sender.as_deref(), Some("Pixel 9"));
        assert_eq!(from_other, Some(false));
        // Another thread: marked from_other so the phone aligns and folds it.
        let other_thread = Sender::Thread { id: "t1".into(), title: Some("Coordinator".into()) };
        let (text, sender, from_other) =
            user(convert(Some(other_thread), "Please check the diff", &mut images));
        assert_eq!(text, "Please check the diff");
        assert_eq!(sender.as_deref(), Some("“Coordinator”"));
        assert_eq!(from_other, Some(true));
        // Typed at the Mac: unchanged.
        let (text, sender, from_other) = user(convert(None, "hello", &mut images));
        assert_eq!((text.as_str(), sender, from_other), ("hello", None, None));
    }

    /// A message's tags (an automatic `/compact`'s mark, its context
    /// sizes) go with its meta, as the local `item-meta` has them; other
    /// items carry none.
    #[test]
    fn a_messages_tags_go_with_its_meta() {
        let tags: crate::thread::Meta = [
            ("auto-compact".to_owned(), "cache-expiring".to_owned()),
            ("hal.compact.pre-tokens".to_owned(), "180000".to_owned()),
        ]
        .into();
        let message = Item {
            id: 1,
            kind: ItemKind::User {
                text: "/compact".into(),
                attachments: Vec::new(),
                sender: Some(Sender::Plugin { id: "x.compact".into(), name: "Compact".into() }),
                meta: tags.clone(),
            },
            at: None,
            fork_from: None,
            message: None,
            git: None,
            turn_id: None,
        };
        let meta =
            |item: &Item| item_with_meta(item, 0, 1, Path::new("/"), &mut Images::default()).1;
        assert_eq!(meta(&message).tags, tags);
        let reply = Item {
            kind: ItemKind::Assistant { text: "Done.".into(), streaming: false },
            ..message
        };
        assert!(meta(&reply).tags.is_empty());
    }

    #[test]
    fn a_stopped_turn_is_interrupted_not_an_error() {
        assert_eq!(turn_outcome(true, "error_during_execution"), (false, "interrupted".into()));
        assert_eq!(turn_outcome(false, "interrupted"), (false, "interrupted".into()));
        assert_eq!(turn_outcome(true, "error_max_turns"), (true, "error_max_turns".into()));
        assert_eq!(turn_outcome(false, "success"), (false, "success".into()));
    }

    #[test]
    fn notification_lines_fold_and_cut() {
        assert_eq!(one_line("  Done.\n\nAll   tests pass. "), "Done. All tests pass.");
        let long = "word ".repeat(100);
        let line = one_line(&long);
        assert_eq!(line.chars().count(), 240);
        assert!(line.ends_with('…'));
    }

    #[test]
    fn last_user_from_checks_only_the_latest_user_turn() {
        let user_item = |id: u64, sender: Option<Sender>| Item {
            id,
            kind: ItemKind::User {
                text: "hi".into(),
                attachments: Vec::new(),
                sender,
                meta: Default::default(),
            },
            at: None,
            fork_from: None,
            message: None,
            git: None,
            turn_id: None,
        };
        let phone = Sender::Mobile { device: "d1".into(), name: "Fold".into(), computer: false };
        let computer =
            Sender::Mobile { device: "d2".into(), name: "Studio".into(), computer: true };
        assert_eq!(last_user_from(&[]), TurnFrom::Here);
        assert_eq!(last_user_from(&[user_item(1, Some(phone.clone()))]), TurnFrom::Phone);
        assert_eq!(
            last_user_from(&[user_item(1, Some(phone.clone())), user_item(2, None)]),
            TurnFrom::Here
        );
        assert_eq!(
            last_user_from(&[user_item(1, None), user_item(2, Some(phone.clone()))]),
            TurnFrom::Phone
        );
        // Typed at another computer: never counted as the phone's.
        assert_eq!(last_user_from(&[user_item(1, Some(computer.clone()))]), TurnFrom::Computer);
        assert_eq!(
            last_user_from(&[user_item(1, Some(phone)), user_item(2, Some(computer))]),
            TurnFrom::Computer
        );
    }

    #[test]
    fn image_refs_are_stable_and_only_for_pictures() {
        let mut images = Images::default();
        let attachment = Attachment {
            path: PathBuf::from("/data/attachments/1234.png"),
            media_type: "image/png".into(),
            name: "shot.png".into(),
        };
        let image = images.attachment(&attachment);
        assert_eq!(image.0, "a:1234.png");
        assert_eq!(images.get(&image), Some(Path::new("/data/attachments/1234.png")));
        let icon = images.icon(Path::new("/p/logo.png")).unwrap();
        assert_eq!(Some(icon), images.icon(Path::new("/p/logo.png")));
        assert_eq!(images.icon(Path::new("/p/logo.svg")), None);
        assert_eq!(images.get(&proto::ImageRef("a:other.png".into())), None);
    }

    #[test]
    fn a_picture_has_one_ref_however_its_path_is_written() {
        let mut images = Images::default();
        let plain = images.file(Path::new("/repo/shots/a.png")).unwrap();
        assert_eq!(images.file(&Path::new("/repo").join("./shots/a.png")), Some(plain.clone()));
        assert_eq!(images.file(Path::new("/repo//shots/a.png")), Some(plain.clone()));
        assert_eq!(images.get(&plain), Some(Path::new("/repo/shots/a.png")));
        assert_eq!(images.file(Path::new("shots/a.png")), None);
        assert_eq!(images.file(Path::new("/repo/../a.png")), None);
        assert_eq!(images.file(Path::new("/repo/a.pdf")), None);
    }

    #[test]
    fn view_pictures_are_staged_not_handed_out() {
        let mut images = Images::default();
        let text = "<img src=\"https://x.y/badge.svg?v=1\"> ![](https://x.y/b.png) \
                    ![](file:///etc/passwd)";
        let staged = images.stage_web_markdown(text);
        assert_eq!(staged.len(), 2, "{staged:?}");
        let badge = staged[0].0.image.clone();
        assert!(badge.0.starts_with("w:"));
        assert_eq!(staged[0].1, Staged::Web("https://x.y/badge.svg?v=1".into()));
        assert_eq!(images.get(&badge), None, "not anyone's");
        assert_eq!(images.read.len(), 1);
        assert_eq!(images.stage_web_markdown(text), staged, "the same refs");
        assert_eq!(images.read.len(), 1, "read once");
        let (file, source) = Images::stage_file(Path::new("/tmp/a.png")).unwrap();
        assert_eq!(source, Staged::File("/tmp/a.png".into()));
        assert_eq!(images.get(&file), None, "nor is a file");
    }

    #[test]
    fn only_the_latest_file_refs_are_kept() {
        let mut images = Images::default();
        let icon = images.icon(Path::new("/p/logo.png")).unwrap();
        let first = images.file(Path::new("/shots/0.png")).unwrap();
        for n in 1..=MAX_FILE_IMAGES {
            images.file(Path::new(&format!("/shots/{n}.png"))).unwrap();
        }
        assert_eq!(images.get(&first), None, "the oldest went");
        let last = images.file(Path::new(&format!("/shots/{MAX_FILE_IMAGES}.png"))).unwrap();
        assert!(images.get(&last).is_some());
        assert!(images.get(&icon).is_some(), "icons stay");
        assert_eq!(images.files.len(), MAX_FILE_IMAGES);
    }

    fn tool(name: &str, input: &Value, output: Option<(&str, bool)>) -> Item {
        let output = output.map(|(content, is_error)| crate::thread::ToolOutput {
            content: content.into(),
            is_error,
        });
        let call = serde_json::json!({
            "id": "c1", "name": name, "input": input, "output": output, "permission": null,
        });
        Item {
            id: 1,
            kind: ItemKind::Tool(serde_json::from_value(call).unwrap()),
            at: None,
            fork_from: None,
            message: None,
            git: None,
            turn_id: None,
        }
    }

    /// The files a converted tool item's images point to.
    fn tool_images_of(stored: &Item) -> Vec<PathBuf> {
        let mut images = Images::default();
        let proto::ItemKind::Tool(tool) = item(stored, 0, Path::new("/repo"), &mut images).kind
        else {
            panic!("a tool item")
        };
        tool.images.iter().map(|i| images.get(i).unwrap().to_path_buf()).collect()
    }

    #[test]
    fn a_preview_call_carries_the_pdfs_it_showed() {
        let documents = |stored: Item| {
            let mut images = Images::default();
            let proto::ItemKind::Tool(tool) =
                item(&stored, 0, Path::new("/repo"), &mut images).kind
            else {
                panic!("a tool item")
            };
            let paths: Vec<PathBuf> =
                tool.documents.iter().map(|d| images.get(d).unwrap().to_path_buf()).collect();
            (paths, tool.images.len())
        };
        let show = |args: serde_json::Value, output| {
            tool("mcp__hal__hal", &serde_json::json!({"args": args}), output)
        };
        let args = serde_json::json!(["call", "preview", "show", "a.png", "r.PDF", "/x/../y.pdf"]);
        let (pdfs, pictures) = documents(show(args.clone(), Some(("Showing", false))));
        assert_eq!(pdfs, [PathBuf::from("/repo/r.PDF")]);
        assert_eq!(pictures, 1, "the PDF isn't a picture");
        // Failed, still running, or a Read of a PDF: none.
        assert!(documents(show(args.clone(), Some(("No such file", true)))).0.is_empty());
        assert!(documents(show(args, None)).0.is_empty());
        let read = tool("Read", &serde_json::json!({"file_path": "/a/r.pdf"}), Some(("ok", false)));
        assert!(documents(read).0.is_empty());
    }

    #[test]
    fn tools_that_read_or_show_pictures_carry_them() {
        let paths = |item: Item| tool_images_of(&item);
        let read =
            |path: &str, output| tool("Read", &serde_json::json!({"file_path": path}), output);
        assert_eq!(
            paths(read("/tmp/shot.png", Some(("[image]", false)))),
            [PathBuf::from("/tmp/shot.png")]
        );
        // Not yet done, failed, or not a picture a phone can show.
        assert!(paths(read("/tmp/shot.png", None)).is_empty());
        assert!(paths(read("/tmp/shot.png", Some(("No such file", true)))).is_empty());
        assert!(paths(read("/repo/src/main.rs", Some(("fn main", false)))).is_empty());
        assert!(paths(read("/tmp/scan.tiff", Some(("[image]", false)))).is_empty());
        assert!(paths(read("/tmp/../etc/x.png", Some(("[image]", false)))).is_empty());
        // Antigravity's, as read by its own name and keys.
        let ag = tool("read_file", &serde_json::json!({"Path": "/p/ui.JPG"}), Some(("ok", false)));
        assert_eq!(paths(ag), [PathBuf::from("/p/ui.JPG")]);
        // The preview, relative paths from the thread's folder.
        let hal = |args: serde_json::Value| {
            tool("mcp__hal__hal", &serde_json::json!({"args": args}), Some(("Showing", false)))
        };
        assert_eq!(
            paths(hal(serde_json::json!(["call", "preview", "show", "a.png", "/b.gif"]))),
            [PathBuf::from("/repo/a.png"), PathBuf::from("/b.gif")]
        );
        assert_eq!(
            paths(hal(serde_json::json!([
                "call",
                "hal.preview",
                "show-at",
                "1",
                "/a.webp",
                "/c.pdf"
            ]))),
            [PathBuf::from("/a.webp")]
        );
        // The index as a JSON number still takes its place.
        assert_eq!(
            paths(hal(serde_json::json!(["call", "preview", "show-at", 0, "/a.png"]))),
            [PathBuf::from("/a.png")]
        );
        assert!(paths(hal(serde_json::json!(["call", "preview", "show-at"]))).is_empty());
        assert!(paths(hal(serde_json::json!(["call", "tasks", "show", "/a.png"]))).is_empty());
        // Captions stay with their pictures, past the ones a phone can't have.
        let captioned = hal(serde_json::json!([
            "call",
            "preview",
            "show",
            "--title",
            "Tabs",
            "--caption",
            "a PDF",
            "/x.pdf",
            "--caption",
            "dark",
            "/a.png",
            "/b.png",
            "--caption",
            "light",
            "c.png"
        ]));
        let mut images = Images::default();
        let proto::ItemKind::Tool(tool) = item(&captioned, 0, Path::new("/repo"), &mut images).kind
        else {
            panic!("a tool item")
        };
        let shown: Vec<_> =
            tool.images.iter().map(|i| images.get(i).unwrap().to_path_buf()).collect();
        assert_eq!(shown, ["/a.png", "/b.png", "/repo/c.png"].map(PathBuf::from));
        assert_eq!(tool.image_captions, ["dark", "", "light"]);
        // None captioned: no captions at all, as from an older Mac.
        let plain = hal(serde_json::json!(["call", "preview", "show", "/a.png"]));
        let proto::ItemKind::Tool(tool) = item(&plain, 0, Path::new("/repo"), &mut images).kind
        else {
            panic!("a tool item")
        };
        assert_eq!((tool.images.len(), tool.image_captions.len()), (1, 0));
        // Words the preview wouldn't take show nothing.
        assert!(
            paths(hal(serde_json::json!(["call", "preview", "show", "--x", "/a.png"]))).is_empty()
        );
    }

    #[test]
    fn replies_carry_the_pictures_they_link_to() {
        let text = "See [the shot](/tmp/a.png), ![inline](file:///tmp/b%20c.jpg) and \
            [again](/tmp/a.png). Not `[code](/tmp/x.png)`, [web](https://x.y/z.png), \
            [src](/repo/main.rs), [rel](shots/d.png) or [net](//host/e.png).\n\n\
            [ref]: /tmp/f.webp\n\nAnd [one by reference][ref].";
        let found: Vec<_> = linked_images(text)
            .into_iter()
            .map(|(target, path)| (target, path.display().to_string()))
            .collect();
        assert_eq!(
            found,
            [
                ("/tmp/a.png".to_owned(), "/tmp/a.png".to_owned()),
                ("file:///tmp/b%20c.jpg".to_owned(), "/tmp/b c.jpg".to_owned()),
                ("/tmp/f.webp".to_owned(), "/tmp/f.webp".to_owned()),
            ]
        );
        assert!(linked_images("No links at all / here").is_empty());

        let stored = Item {
            id: 1,
            kind: ItemKind::Assistant { text: "[a](/tmp/a.png)".into(), streaming: false },
            at: None,
            fork_from: None,
            message: None,
            git: None,
            turn_id: None,
        };
        let mut images = Images::default();
        let proto::ItemKind::Assistant { images: linked, .. } =
            item(&stored, 0, Path::new("/repo"), &mut images).kind
        else {
            panic!("an assistant item")
        };
        assert_eq!(linked.len(), 1);
        assert_eq!(linked[0].target, "/tmp/a.png");
        assert_eq!(images.get(&linked[0].image), Some(Path::new("/tmp/a.png")));
    }

    #[test]
    fn archived_transcripts_hand_out_a_bounded_set_of_pictures() {
        let mut images = Images::default();
        let live = images.file(Path::new("/shots/live.png")).unwrap();
        let read = |n: usize| {
            let mut read = Images::default();
            let image = read.file(Path::new(&format!("/old/{n}.png"))).unwrap();
            // A live thread's picture an archived one shows too.
            read.file(Path::new("/shots/live.png")).unwrap();
            (read, image)
        };
        let (first_read, first) = read(0);
        images.adopt_archived(first_read);
        assert_eq!(images.get(&first), Some(Path::new("/old/0.png")));
        for n in 1..=MAX_ARCHIVED_IMAGES {
            images.adopt_archived(read(n).0);
        }
        assert_eq!(images.get(&first), None, "the first handed out went");
        assert_eq!(images.archived.len(), MAX_ARCHIVED_IMAGES);
        assert!(images.get(&live).is_some(), "never a live thread's");
        assert_eq!(images.files.len(), 1, "the live ones' count untouched");
    }

    #[test]
    fn archived_search_matches_every_word() {
        let entry = ArchivedEntry {
            id: "t1".into(),
            title: Some("Fix the build".into()),
            project: PathBuf::from("/code/halicarnassus"),
            preview: "cargo fails on".into(),
            parent: None,
            updated_at: 1,
            archived_at: 2,
            archive_gen: 3,

            scratch: None,
            projectless: false,
        };
        assert!(archived_matches(&entry, "build HALI"));
        assert!(archived_matches(&entry, ""));
        assert!(!archived_matches(&entry, "build android"));
        assert_eq!(archived(&entry).project, "/code/halicarnassus");
        assert_eq!(archived(&entry).parent, None);
        let child = ArchivedEntry { parent: Some(ThreadParent::Thread("p-1".into())), ..entry };
        assert_eq!(archived(&child).parent.as_deref(), Some("p-1"));
    }

    fn entry(raw: &str, name: &str, description: &str, levels: &[&str]) -> (String, ModelInfo) {
        (
            raw.to_owned(),
            ModelInfo {
                value: raw.split_once(':').map_or(raw, |(_, v)| v).to_owned(),
                display_name: name.to_owned(),
                description: description.to_owned(),
                effort_levels: levels.iter().map(|l| (*l).to_owned()).collect(),
                group: None,
            },
        )
    }

    fn catalog() -> Vec<(String, ModelInfo)> {
        vec![
            entry(
                "hal.claude:default",
                "Default (recommended)",
                "Opus 5.5 · Most capable",
                &["low", "medium", "high"],
            ),
            entry(
                "hal.claude:opus",
                "Opus",
                "Opus 5.5 · Most capable",
                &["low", "medium", "high", "xhigh", "max"],
            ),
            entry("hal.claude:haiku", "Haiku 5.5", "Fastest", &[]),
            entry("hal.codex:gpt-5.5", "GPT-5.5", "", &["low", "medium", "high"]),
        ]
    }

    #[test]
    fn threads_name_their_model_as_the_desktop_does() {
        let view = |model: Option<&str>, resolved: Option<&str>| {
            thread_model(model, resolved, &catalog()).map(|v| (v.id, v.name, v.effort_levels.len()))
        };
        // An alias, or the exact id the phone's picker sends: the same model.
        let opus = Some((Some("hal.claude:claude-opus-5-5".to_owned()), "Opus".to_owned(), 5));
        assert_eq!(view(Some("hal.claude:opus"), None), opus);
        assert_eq!(view(Some("hal.claude:claude-opus-5-5"), None), opus);
        // On the default, the model it resolved to once known, else the
        // one the default's description names.
        assert_eq!(view(Some("hal.claude:default"), Some("claude-opus-5-5")), opus);
        assert_eq!(
            view(Some("hal.claude:default"), None),
            Some((Some("hal.claude:default".to_owned()), "Opus 5.5".to_owned(), 3))
        );
        assert_eq!(
            view(Some("hal.codex:gpt-5.5"), None),
            Some((Some("hal.codex:gpt-5.5".to_owned()), "GPT-5.5".to_owned(), 3))
        );
        // One the catalog doesn't list (any more).
        assert_eq!(
            view(Some("hal.codex:gpt-4"), None),
            Some((Some("hal.codex:gpt-4".to_owned()), "gpt-4".to_owned(), 0))
        );
        assert_eq!(view(Some("claude-sonnet-4-5-20250929[1m]"), None).unwrap().1, "Sonnet 4.5");
        assert_eq!(view(None, None), None);
    }

    #[test]
    fn efforts_are_pinned_as_the_desktop_pins_them() {
        let levels = |l: &[&str]| l.iter().map(|l| (*l).to_owned()).collect::<Vec<_>>();
        let all = levels(&["low", "medium", "high", "max"]);
        assert_eq!(pinned_effort(Some("medium"), &all).as_deref(), Some("medium"));
        assert_eq!(pinned_effort(Some("xhigh"), &all).as_deref(), Some("high"));
        assert_eq!(pinned_effort(None, &all).as_deref(), Some("high"));
        assert_eq!(pinned_effort(None, &levels(&["low", "medium"])).as_deref(), Some("medium"));
        assert_eq!(pinned_effort(Some("high"), &[]), None);
    }

    #[test]
    fn context_usage_keeps_the_breakdown() {
        let usage = ContextUsage {
            categories: vec![
                crate::agent::protocol::ContextCategory {
                    id: "messages".into(),
                    name: "Messages".into(),
                    tokens: 12_000,
                    kind: ContextKind::Used,
                },
                crate::agent::protocol::ContextCategory {
                    id: "autocompact_buffer".into(),
                    name: "Autocompact buffer".into(),
                    tokens: 33_000,
                    kind: ContextKind::Buffer,
                },
                crate::agent::protocol::ContextCategory {
                    id: "free_space".into(),
                    name: "Free space".into(),
                    tokens: 155_000,
                    kind: ContextKind::Free,
                },
            ],
            message_parts: vec![("Tool results".into(), 9_000)],
            total_tokens: 12_000,
            max_tokens: 200_000,
            auto_compact_at: Some(167_000),
        };
        let wire = context(&usage);
        assert_eq!(
            (wire.total_tokens, wire.max_tokens, wire.auto_compact_at),
            (12_000, 200_000, Some(167_000))
        );
        let kinds: Vec<_> = wire.slices.iter().map(|s| (s.id.as_str(), s.kind)).collect();
        assert_eq!(
            kinds,
            [
                ("messages", proto::ContextKind::Used),
                ("autocompact_buffer", proto::ContextKind::Buffer),
                ("free_space", proto::ContextKind::Free),
            ]
        );
        assert_eq!(
            wire.message_parts,
            [proto::ContextPart { name: "Tool results".into(), tokens: 9_000 }]
        );
    }

    #[test]
    fn modes_go_over_as_they_are() {
        assert_eq!(mode(PermissionMode::AcceptEdits), proto::PermissionMode::AcceptEdits);
        assert_eq!(mode(PermissionMode::FullAccess), proto::PermissionMode::FullAccess);
        assert_eq!(mode(PermissionMode::Plan), proto::PermissionMode::Plan);
    }

    #[test]
    fn outbox_messages_carry_state_attachments_and_sender() {
        let steered = crate::thread::Outgoing {
            id: 4,
            text: "check tests too".into(),
            attachments: Vec::new(),
            state: crate::thread::OutgoingState::Steering,
            submitted_at_ms: None,
            delivery: String::new(),
            unconfirmed: false,
            release_on_answer: false,
            envelope: Default::default(),
        };
        assert_eq!(
            outgoing(&steered),
            proto::Outgoing {
                id: 4,
                text: "check tests too".into(),
                state: proto::OutgoingState::Steering,
                attachments: 0,
                sender: None,
                unconfirmed: false,
            }
        );

        let queued = crate::thread::Outgoing {
            id: 5,
            text: "then push".into(),
            attachments: vec![crate::attachments::Attachment {
                path: PathBuf::from("shot.png"),
                media_type: "image/png".into(),
                name: "shot.png".into(),
            }],
            state: crate::thread::OutgoingState::Queued,
            submitted_at_ms: None,
            delivery: String::new(),
            unconfirmed: false,
            release_on_answer: false,
            envelope: Some(Sender::Mobile {
                device: "d1".into(),
                name: "Pixel 9".into(),
                computer: false,
            })
            .into(),
        };
        assert_eq!(
            outgoing(&queued),
            proto::Outgoing {
                id: 5,
                text: "then push".into(),
                state: proto::OutgoingState::Queued,
                attachments: 1,
                sender: Some("Pixel 9".into()),
                unconfirmed: false,
            }
        );
    }

    #[test]
    fn turn_finished_skips_background_parented_and_non_user_turns_while_needs_input_still_fires() {
        let mut thread = Thread::new("/repo".into(), None, None, PermissionMode::Auto);
        let mk_item = |id, kind| Item {
            id,
            kind,
            at: None,
            fork_from: None,
            message: None,
            git: None,
            turn_id: None,
        };
        let user_item = |id, sender| {
            mk_item(
                id,
                ItemKind::User {
                    text: "go".into(),
                    attachments: Vec::new(),
                    sender,
                    meta: Default::default(),
                },
            )
        };
        let reply_item =
            |id| mk_item(id, ItemKind::Assistant { text: "All done.".into(), streaming: false });
        let pending_tool = || {
            mk_item(
                3,
                ItemKind::Tool(Box::new(crate::thread::ToolCall {
                    id: "tool-1".into(),
                    name: "Bash".into(),
                    partial_input: String::new(),
                    input: serde_json::json!({"command": "rm -rf /tmp/x"}),
                    output: None,
                    permission: None,
                    subagent: Vec::new(),
                    answers: None,
                    expanded: false,
                })),
            )
        };

        // Normal foreground parentless thread notifies on finished.
        let mut snap = serde_json::from_slice::<crate::store::ThreadSnapshot>(
            &crate::store::encode_thread(&thread.snapshot().unwrap()).unwrap(),
        )
        .unwrap();
        snap.items = vec![user_item(1, None), reply_item(2), pending_tool()];
        thread = Thread::from_snapshot(snap);
        assert!(turn_finished(&thread, "repo").is_some());
        assert!(needs_input(&thread, 3, "repo").is_some());

        // A turn that ended on a question is told as one, in its words; a
        // flag left on a message that doesn't ask falls back to finished.
        let encoded = crate::store::encode_thread(&thread.snapshot().unwrap()).unwrap();
        // What a thread whose turn ended on a question tells the phone.
        let told = |asked: Option<u64>| {
            let mut snap =
                serde_json::from_slice::<crate::store::ThreadSnapshot>(&encoded).unwrap();
            let question = "Tests pass.\n\nShould I merge it?";
            snap.items = vec![
                user_item(1, None),
                mk_item(2, ItemKind::Assistant { text: question.into(), streaming: false }),
            ];
            let mut t = Thread::from_snapshot(snap);
            t.set_asked_for_test(asked);
            let told = turn_finished(&t, "repo").unwrap();
            drop(t);
            told
        };
        assert_eq!(told(None).kind, proto::NotificationKind::Finished);
        let n = told(Some(2));
        assert_eq!(
            (n.kind, n.body.as_str()),
            (proto::NotificationKind::Asked, "Should I merge it?")
        );
        assert_eq!(told(Some(1)).kind, proto::NotificationKind::Finished);

        // Background thread suppresses `turn_finished`, but still alerts on `needs_input`.
        thread.init_background(true);
        assert!(turn_finished(&thread, "repo").is_none());
        assert!(needs_input(&thread, 3, "repo").is_some());
        thread.init_background(false);

        // Foreground parented thread (e.g. a fork or promoted subthread) notifies
        // on turns the user typed, but not on turns with no user message.
        thread.parent = Some(ThreadParent::Thread("parent-1".into()));
        assert!(turn_finished(&thread, "repo").is_some());
        assert!(needs_input(&thread, 3, "repo").is_some());

        // Turn initiated by another thread or plugin suppresses `turn_finished`.
        let mut snap = serde_json::from_slice::<crate::store::ThreadSnapshot>(
            &crate::store::encode_thread(&thread.snapshot().unwrap()).unwrap(),
        )
        .unwrap();
        snap.items = vec![
            user_item(1, Some(Sender::Thread { id: "other".into(), title: None })),
            reply_item(2),
        ];
        thread = Thread::from_snapshot(snap);
        assert!(turn_finished(&thread, "repo").is_none());

        let mut snap = serde_json::from_slice::<crate::store::ThreadSnapshot>(
            &crate::store::encode_thread(&thread.snapshot().unwrap()).unwrap(),
        )
        .unwrap();
        snap.items = vec![
            user_item(1, Some(Sender::Plugin { id: "hal.tasks".into(), name: "Tasks".into() })),
            reply_item(2),
        ];
        thread = Thread::from_snapshot(snap);
        assert!(turn_finished(&thread, "repo").is_none());

        // Parented thread with no user message suppresses `turn_finished`.
        let mut snap = serde_json::from_slice::<crate::store::ThreadSnapshot>(
            &crate::store::encode_thread(&thread.snapshot().unwrap()).unwrap(),
        )
        .unwrap();
        snap.items = vec![reply_item(2)];
        thread = Thread::from_snapshot(snap);
        assert!(turn_finished(&thread, "repo").is_none());

        // Turn initiated from the user's phone notifies even on a parented thread
        // (such as a fork or a Tasks-started thread the user replied to).
        let mut snap = serde_json::from_slice::<crate::store::ThreadSnapshot>(
            &crate::store::encode_thread(&thread.snapshot().unwrap()).unwrap(),
        )
        .unwrap();
        snap.items = vec![
            user_item(
                1,
                Some(Sender::Mobile { device: "d1".into(), name: "Phone".into(), computer: false }),
            ),
            reply_item(2),
        ];
        thread = Thread::from_snapshot(snap);
        assert!(turn_finished(&thread, "repo").is_some());

        // A mid-turn peer message (`Sender::Thread`) does not cancel completion
        // alerts for a turn the user started from their phone (nor hide phone provenance).
        let mut snap = serde_json::from_slice::<crate::store::ThreadSnapshot>(
            &crate::store::encode_thread(&thread.snapshot().unwrap()).unwrap(),
        )
        .unwrap();
        snap.turns = vec![crate::tokens::TurnRecord {
            id: "turn-1".into(),
            user_item: Some(1),
            ..Default::default()
        }];
        snap.items = vec![
            user_item(
                1,
                Some(Sender::Mobile { device: "d1".into(), name: "Phone".into(), computer: false }),
            ),
            user_item(2, Some(Sender::Thread { id: "peer".into(), title: None })),
            reply_item(3),
        ];
        thread = Thread::from_snapshot(snap);
        assert_eq!(last_turn_from(&thread), TurnFrom::Phone);
        assert!(turn_finished(&thread, "repo").is_some());

        // A user steering mid-turn on an agent-started turn makes the user eligible
        // for that turn's completion notification.
        let mut snap = serde_json::from_slice::<crate::store::ThreadSnapshot>(
            &crate::store::encode_thread(&thread.snapshot().unwrap()).unwrap(),
        )
        .unwrap();
        snap.turns = vec![crate::tokens::TurnRecord {
            id: "turn-2".into(),
            user_item: Some(1),
            ..Default::default()
        }];
        snap.items = vec![
            user_item(1, Some(Sender::Thread { id: "coord".into(), title: None })),
            user_item(2, None),
            reply_item(3),
        ];
        thread = Thread::from_snapshot(snap);
        assert!(turn_finished(&thread, "repo").is_some());

        // `last_turn_from` stays within the latest turn: a phone Turn 1
        // followed by an agent-initiated Turn 2 must not report phone provenance
        // (with or without TurnRecords).
        let turn_end_item = |id| {
            mk_item(
                id,
                ItemKind::TurnEnd {
                    result: crate::agent::TurnResult {
                        subtype: "success".into(),
                        ..Default::default()
                    },
                    turn_cost: None,
                },
            )
        };
        let mut snap = serde_json::from_slice::<crate::store::ThreadSnapshot>(
            &crate::store::encode_thread(&thread.snapshot().unwrap()).unwrap(),
        )
        .unwrap();
        snap.turns = Vec::new();
        snap.items = vec![
            user_item(
                1,
                Some(Sender::Mobile { device: "d1".into(), name: "Phone".into(), computer: false }),
            ),
            turn_end_item(2),
            user_item(3, Some(Sender::Thread { id: "peer".into(), title: None })),
        ];
        let without_turns = Thread::from_snapshot(snap);
        assert_eq!(last_turn_from(&without_turns), TurnFrom::Here);

        let mut snap = serde_json::from_slice::<crate::store::ThreadSnapshot>(
            &crate::store::encode_thread(&without_turns.snapshot().unwrap()).unwrap(),
        )
        .unwrap();
        snap.turns = vec![
            crate::tokens::TurnRecord { id: "t1".into(), user_item: Some(1), ..Default::default() },
            crate::tokens::TurnRecord { id: "t2".into(), user_item: Some(3), ..Default::default() },
        ];
        let with_turns = Thread::from_snapshot(snap);
        assert_eq!(last_turn_from(&with_turns), TurnFrom::Here);
    }
}
