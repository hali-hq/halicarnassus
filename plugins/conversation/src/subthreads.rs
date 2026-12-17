//! Subthreads in the conversation header and drawer.
//!
//! Shows a compact summary pill in the header whenever a thread has live
//! subthreads (any descendant via `ThreadParent::Thread`), a compact "go to
//! parent" button on child threads, and a full **Subthreads** section inside
//! the conversation drawer (`hal.conversation/drawer`) with attention-first
//! ordering, status filters, an opt-in archived toggle, and keyboard actions.

use std::collections::{BTreeSet, HashMap, HashSet};

use hal_sdk::{
    interests::{self, Interest, Topic},
    *,
};

mod phone;

pub(crate) use phone::{is_touch, phone_thread};

/// Drawer section panel name (`hal.conversation/subthreads`).
pub const SECTION: &str = "subthreads";
/// Header summary panel name (`hal.conversation/subthreads-summary`).
pub const SUMMARY: &str = "subthreads-summary";
/// Scroll container id inside the drawer section, for `scroll_to_child`.
const ROWS: &str = "subthreads-rows";
/// Refresh relative timestamps while the drawer section is open.
const AGES_MS: u32 = 60_000;
/// Maximum visual indentation depth for nested descendants.
const MAX_INDENT_DEPTH: usize = 3;

/// Keys taken while the Subthreads drawer section has the keyboard.
pub const KEYS: [(&str, &str, &[&str]); 6] = [
    ("sub-next", "Subthreads: Next subthread", &["down", "j"]),
    ("sub-prev", "Subthreads: Previous subthread", &["up", "k"]),
    ("sub-open", "Subthreads: Open or focus selected", &["enter"]),
    ("sub-beside", "Subthreads: Open selected beside", &["b"]),
    ("sub-stop", "Subthreads: Interrupt running subthread", &["x"]),
    ("sub-archived", "Subthreads: Show or hide archived", &["a"]),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Active,
    NeedsInput,
}

impl Filter {
    fn from_index(ix: usize) -> Self {
        match ix {
            1 => Self::Active,
            2 => Self::NeedsInput,
            _ => Self::All,
        }
    }
}

#[derive(Default)]
struct SectionState {
    selected: Option<String>,
    filter: Filter,
    show_archived: bool,
}

#[derive(Default)]
pub struct State {
    /// Per thread shown in the drawer: selection, filter, and archived toggle.
    sections: HashMap<String, SectionState>,
    /// Cached archived/deleted parent lookups (`parent_id -> Some(title)` if
    /// found in `host::archived_threads()`, `None` if deleted), invalidated on
    /// thread list changes (`ThreadCreated` / `ThreadDeleted`) or unarchive.
    archived_parents: HashMap<String, Option<String>>,
    /// Per mounted header/summary/section view: the thread ids in that view's
    /// family, so `Conversation::subscribe` scopes `Topic::Threads` tightly.
    family_threads: HashMap<u64, BTreeSet<String>>,
    /// Pending minute timer token for refreshing relative ages.
    ticking: Option<String>,
    /// Cached keybindings for `KEYS`, refreshed when keybindings change.
    keys: Option<Vec<(&'static str, Vec<String>)>>,
    /// Mounted `SECTION` view ids, so `Conversation::sync_keyboard` knows when
    /// one holds focus and claims `KEYS` via `set_view_keys`.
    views: HashSet<u64>,
    /// Phone and tablet views of the section: each one's filter and archived
    /// toggle, apart from the Mac drawer's (`sections`).
    phone: HashMap<u64, phone::PhoneSection>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    NeedsInput { need: InputNeed },
    Asked,
    Working,
    UnseenDone,
    Idle,
    Archived,
}

impl Status {
    fn rank(self) -> u8 {
        match self {
            Self::NeedsInput { .. } => 0,
            Self::Asked => 1,
            Self::Working => 2,
            Self::UnseenDone => 3,
            Self::Idle => 4,
            Self::Archived => 5,
        }
    }

    fn is_active(self) -> bool {
        matches!(self, Self::NeedsInput { .. } | Self::Working)
    }

    fn is_needs_input(self) -> bool {
        matches!(self, Self::NeedsInput { .. })
    }

    fn label(self) -> &'static str {
        match self {
            Self::NeedsInput { need: InputNeed::Question } => "Needs answer",
            Self::NeedsInput { need: InputNeed::Permission } => "Needs permission",
            Self::NeedsInput { need: InputNeed::Decision } => "Needs a decision",
            Self::Asked => "Asked you",
            Self::Working => "Working",
            Self::UnseenDone => "Finished",
            Self::Idle => "Idle",
            Self::Archived => "Archived",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParentInfo {
    pub id: String,
    pub title: String,
    pub archived: bool,
}

/// See [`State::header_family`].
pub struct HeaderFamily {
    /// The narrow header's pill.
    pub chip: Option<El>,
    /// The idle thread's mark for what its subthreads do (the host's
    /// rollup, as its tab has it).
    pub mark: Option<El>,
    /// The live family, for the header to subscribe to.
    pub ids: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub live: usize,
    pub needs_input: usize,
    pub has_question: bool,
    /// One waits for a tool permission.
    pub has_permission: bool,
    pub working: usize,
    pub asked: usize,
    pub unseen: usize,
    pub archived: usize,
}

impl Counts {
    pub fn active(&self) -> usize {
        self.needs_input + self.working
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub title: String,
    pub status: Status,
    pub background: bool,
    pub updated_at: u64,
    pub depth: usize,
    pub current: bool,
    pub remote_branch: Option<String>,
    /// How a remote thread's worktree branch stands (see
    /// `WorkLocation::worktree_status`); a local one's is read when drawn.
    pub remote_worktree_status: Option<WorktreeStatus>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Family {
    pub parent: Option<ParentInfo>,
    pub descendants: Vec<Entry>,
    pub siblings: Vec<Entry>,
    pub counts: Counts,
}

/// Minimal live thread snapshot used by [`build_family`] (pure, unit-testable).
#[derive(Clone, Debug)]
struct LiveNode {
    id: String,
    title: String,
    parent_thread: Option<String>,
    status: Status,
    background: bool,
    updated_at: u64,
    remote_branch: Option<String>,
    remote_worktree_status: Option<WorktreeStatus>,
}

/// Minimal archived thread snapshot used by [`build_family`].
#[derive(Clone, Debug)]
struct ArchivedNode {
    id: String,
    title: String,
    parent_thread: Option<String>,
    updated_at: u64,
}

fn parent_thread_id(parent: &Option<ThreadParent>) -> Option<String> {
    match parent {
        Some(ThreadParent::Thread(id)) if !id.is_empty() => Some(id.clone()),
        _ => None,
    }
}

fn display_title(title: Option<&str>) -> String {
    title.filter(|t| !t.trim().is_empty()).unwrap_or("New thread").to_owned()
}

/// An idle family member can have a question even after the user visited it.
fn family_status(s: &ThreadSummary, unseen: bool, fresh: bool) -> Status {
    let status = live_status(s, unseen, true, fresh);
    if fresh
        && !s.background
        && matches!(status, Status::Idle | Status::UnseenDone)
        && host::thread_question_visible(&s.id)
    {
        Status::Asked
    } else {
        status
    }
}

/// `in_family`: whether `s` is in the family the view shows. Only those are
/// asked what they wait on, a read of their own (the view subscribes to
/// them, not to every thread).
/// `fresh`: its computer is connected and sent its list on this connection
/// (always, for this Mac's threads); until then a paired computer's thread
/// shows no live status, as its tab and sidebar row.
fn live_status(s: &ThreadSummary, unseen: bool, in_family: bool, fresh: bool) -> Status {
    if !fresh {
        Status::Idle
    } else if s.needs_input {
        let need = if in_family {
            input_need(&s.id, s.pending_question)
        } else if s.pending_question {
            InputNeed::Question
        } else {
            InputNeed::Permission
        };
        Status::NeedsInput { need }
    } else if s.status == ThreadStatus::Running {
        Status::Working
    } else if unseen && !s.background {
        Status::UnseenDone
    } else {
        Status::Idle
    }
}

/// Reference to either a live or archived child thread while building the tree.
enum AnyChild<'a> {
    Live(&'a LiveNode),
    Archived(&'a ArchivedNode),
}

impl<'a> AnyChild<'a> {
    fn id(&self) -> &'a str {
        match self {
            Self::Live(n) => &n.id,
            Self::Archived(n) => &n.id,
        }
    }

    fn status(&self) -> Status {
        match self {
            Self::Live(n) => n.status,
            Self::Archived(_) => Status::Archived,
        }
    }

    fn updated_at(&self) -> u64 {
        match self {
            Self::Live(n) => n.updated_at,
            Self::Archived(n) => n.updated_at,
        }
    }

    fn to_entry(&self, depth: usize, current: bool) -> Entry {
        match self {
            Self::Live(n) => Entry {
                id: n.id.clone(),
                title: n.title.clone(),
                status: n.status,
                background: n.background,
                updated_at: n.updated_at,
                depth,
                current,
                remote_branch: n.remote_branch.clone(),
                remote_worktree_status: n.remote_worktree_status,
            },
            Self::Archived(n) => Entry {
                id: n.id.clone(),
                title: n.title.clone(),
                status: Status::Archived,
                background: false,
                updated_at: n.updated_at,
                depth,
                current,
                remote_branch: None,
                remote_worktree_status: None,
            },
        }
    }
}

fn index_children<'a>(
    live: &'a [LiveNode],
    archived: &'a [ArchivedNode],
    live_by_id: &HashMap<&'a str, &'a LiveNode>,
) -> HashMap<&'a str, Vec<AnyChild<'a>>> {
    let mut children: HashMap<&'a str, Vec<AnyChild<'a>>> = HashMap::new();
    for node in live {
        if let Some(pid) = node.parent_thread.as_deref()
            && pid != node.id
        {
            children.entry(pid).or_default().push(AnyChild::Live(node));
        }
    }
    for node in archived {
        if live_by_id.contains_key(node.id.as_str()) {
            continue;
        }
        if let Some(pid) = node.parent_thread.as_deref()
            && pid != node.id
        {
            children.entry(pid).or_default().push(AnyChild::Archived(node));
        }
    }
    for list in children.values_mut() {
        list.sort_by(|a, b| {
            a.status()
                .rank()
                .cmp(&b.status().rank())
                .then_with(|| b.updated_at().cmp(&a.updated_at()))
                .then_with(|| a.id().cmp(b.id()))
        });
    }
    children
}

/// Pure family construction: resolves `thread_id`'s parent, nested descendant
/// tree, summary counts, and (for leaf child threads) siblings.
fn build_family(
    thread_id: &str,
    live: &[LiveNode],
    archived: &[ArchivedNode],
    include_archived: bool,
) -> Family {
    let live_by_id: HashMap<&str, &LiveNode> = live.iter().map(|n| (n.id.as_str(), n)).collect();
    let archived_by_id: HashMap<&str, &ArchivedNode> =
        archived.iter().map(|n| (n.id.as_str(), n)).collect();

    let self_parent = live_by_id
        .get(thread_id)
        .and_then(|n| n.parent_thread.as_deref())
        .or_else(|| archived_by_id.get(thread_id).and_then(|n| n.parent_thread.as_deref()));

    let parent = self_parent.filter(|&pid| pid != thread_id).and_then(|pid| {
        if let Some(node) = live_by_id.get(pid) {
            Some(ParentInfo { id: node.id.clone(), title: node.title.clone(), archived: false })
        } else {
            archived_by_id.get(pid).map(|node| ParentInfo {
                id: node.id.clone(),
                title: node.title.clone(),
                archived: true,
            })
        }
    });

    let children = index_children(live, archived, &live_by_id);
    let mut counts = Counts::default();
    let mut descendants = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    seen.insert(thread_id);

    let mut stack: Vec<(&AnyChild<'_>, usize)> = Vec::new();
    if let Some(direct) = children.get(thread_id) {
        stack.extend(direct.iter().rev().map(|c| (c, 0)));
    }
    while let Some((child, depth)) = stack.pop() {
        if !seen.insert(child.id()) {
            continue;
        }
        match child.status() {
            Status::Archived => counts.archived += 1,
            Status::NeedsInput { need } => {
                counts.live += 1;
                counts.needs_input += 1;
                counts.has_question |= need == InputNeed::Question;
                counts.has_permission |= need == InputNeed::Permission;
            }
            Status::Working => {
                counts.live += 1;
                counts.working += 1;
            }
            Status::Asked => {
                counts.live += 1;
                counts.asked += 1;
            }
            Status::UnseenDone => {
                counts.live += 1;
                counts.unseen += 1;
            }
            Status::Idle => counts.live += 1,
        }
        let is_archived = child.status() == Status::Archived;
        if include_archived || !is_archived {
            descendants.push(child.to_entry(depth, false));
        }
        if let Some(grandkids) = children.get(child.id()) {
            let next_depth = if is_archived && !include_archived { depth } else { depth + 1 };
            stack.extend(grandkids.iter().rev().map(|c| (c, next_depth)));
        }
    }

    let mut siblings = Vec::new();
    if counts.live == 0
        && counts.archived == 0
        && let Some(p) = &parent
        && let Some(sibs) = children.get(p.id.as_str())
    {
        for sib in sibs {
            if sib.status() == Status::Archived && !include_archived {
                continue;
            }
            siblings.push(sib.to_entry(0, sib.id() == thread_id));
        }
    }

    Family { parent, descendants, siblings, counts }
}

/// Every live thread `thread_id`'s family can show: itself, its parent, its
/// descendants and its siblings (see [`family_scope_ids`]), walking through
/// `archived` parent edges too when `archived` is non-empty.
fn family_ids_with_archived<'a>(
    threads: &'a [ThreadSummary],
    archived: &'a [ArchivedNode],
    thread_id: &str,
) -> HashSet<&'a str> {
    let mut children: HashMap<&'a str, Vec<&'a str>> = HashMap::new();
    let mut self_parent: Option<&'a str> = None;
    let mut ids: HashSet<&'a str> = HashSet::new();
    for t in threads {
        if t.id == thread_id {
            ids.insert(t.id.as_str());
        }
        if let Some(ThreadParent::Thread(pid)) = &t.parent
            && !pid.is_empty()
            && pid != &t.id
        {
            if t.id == thread_id {
                self_parent = Some(pid.as_str());
                ids.insert(pid.as_str());
            }
            children.entry(pid.as_str()).or_default().push(t.id.as_str());
        }
    }
    for a in archived {
        if let Some(pid) = a.parent_thread.as_deref()
            && !pid.is_empty()
            && pid != a.id
        {
            if a.id == thread_id && self_parent.is_none() {
                self_parent = Some(pid);
            }
            children.entry(pid).or_default().push(a.id.as_str());
        }
    }
    let mut visited: HashSet<&'a str> = HashSet::new();
    let mut stack: Vec<&'a str> = children.get(thread_id).cloned().unwrap_or_default();
    let mut has_descendants = false;
    while let Some(id) = stack.pop() {
        if id == thread_id || !visited.insert(id) {
            continue;
        }
        has_descendants = true;
        ids.insert(id);
        if let Some(kids) = children.get(id) {
            stack.extend(kids.iter().copied());
        }
    }
    if !has_descendants
        && let Some(pid) = self_parent
        && let Some(sibs) = children.get(pid)
    {
        ids.extend(sibs.iter().copied());
    }
    ids
}

/// Every live thread `thread_id`'s family can show: itself, its parent, its
/// descendants and its siblings (see [`family_scope_ids`]).
fn family_ids<'a>(threads: &'a [ThreadSummary], thread_id: &str) -> HashSet<&'a str> {
    family_ids_with_archived(threads, &[], thread_id)
}

/// Ids of live threads reachable from `thread_id` (descendants, or siblings if
/// `thread_id` is a leaf child and `include_siblings` is true). Used so we only
/// query `host::thread_finished_unseen` for this thread's own family.
fn reachable_family_ids<'a>(
    threads: &'a [ThreadSummary],
    thread_id: &str,
    include_siblings: bool,
) -> HashSet<&'a str> {
    let mut children: HashMap<&'a str, Vec<&'a str>> = HashMap::new();
    let mut self_parent: Option<&'a str> = None;
    for t in threads {
        if let Some(ThreadParent::Thread(pid)) = &t.parent
            && !pid.is_empty()
            && pid != &t.id
        {
            if t.id == thread_id {
                self_parent = Some(pid.as_str());
            }
            children.entry(pid.as_str()).or_default().push(t.id.as_str());
        }
    }
    let mut reachable: HashSet<&'a str> = HashSet::new();
    let mut stack: Vec<&'a str> = children.get(thread_id).cloned().unwrap_or_default();
    while let Some(id) = stack.pop() {
        if id == thread_id || !reachable.insert(id) {
            continue;
        }
        if let Some(kids) = children.get(id) {
            stack.extend(kids.iter().copied());
        }
    }
    if include_siblings
        && reachable.is_empty()
        && let Some(pid) = self_parent
        && let Some(sibs) = children.get(pid)
    {
        reachable.extend(sibs.iter().copied().filter(|&id| id != thread_id));
    }
    reachable
}

/// Thread ids whose status/title changes affect `thread_id`'s family view.
fn family_scope_ids(thread_id: &str, family: &Family) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    ids.insert(thread_id.to_owned());
    if let Some(p) = &family.parent
        && !p.archived
    {
        ids.insert(p.id.clone());
    }
    for e in family.descendants.iter().chain(&family.siblings) {
        if e.status != Status::Archived {
            ids.insert(e.id.clone());
        }
    }
    ids
}

/// Pure core of [`live_descendant_ids`]: `thread_id` and its live descendants
/// (without parent or siblings), plus any paired-computer workers whose parent
/// is a local member of that set.
fn collect_live_descendant_ids(
    live: &[ThreadSummary],
    remote_threads: &[host::RemoteThread],
    thread_id: &str,
) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    ids.insert(thread_id.to_owned());
    for id in reachable_family_ids(live, thread_id, false) {
        ids.insert(id.to_owned());
    }
    for rt in remote_threads {
        if let Some(ThreadParent::Thread(parent)) = &rt.summary.parent
            && !hal_sdk::is_remote(parent)
            && ids.contains(parent.as_str())
        {
            ids.insert(rt.summary.id.clone());
        }
    }
    ids
}

/// `thread_id` and its live descendants (including paired-computer workers of
/// local descendants), without fetching `thread_finished_unseen`, allocating
/// `LiveNode`s, or running `build_family`.
fn live_descendant_ids(thread_id: &str) -> BTreeSet<String> {
    if hal_sdk::is_remote(thread_id) {
        let mut ids = BTreeSet::new();
        ids.insert(thread_id.to_owned());
        let Some(server) = hal_sdk::remote::server_id(thread_id) else {
            return ids;
        };
        let Some(share) = host::remote_threads(server) else {
            return ids;
        };
        let summaries: Vec<ThreadSummary> =
            share.threads.iter().map(|rt| rt.summary.clone()).collect();
        for id in reachable_family_ids(&summaries, thread_id, false) {
            ids.insert(id.to_owned());
        }
        return ids;
    }
    let raw_live = host::threads();
    let mut remote_threads = Vec::new();
    for server in host::remote_servers() {
        if let Some(share) = host::remote_threads(&server.id) {
            remote_threads.extend(share.threads);
        }
    }
    collect_live_descendant_ids(&raw_live, &remote_threads, thread_id)
}

/// Collect live and (optionally) archived thread snapshots from the host for
/// `thread_id` (supporting both local and paired-computer remote threads).
///
/// Note: reads `host::threads()` inside family-scoped views; thread-list
/// changes (create, archive, delete) bump `Topic::Threads` with `thread = None`,
/// which `Interest::threads` still receives so new children appear immediately.
fn load_family(thread_id: &str, include_archived: bool, need_archived_data: bool) -> Family {
    if hal_sdk::is_remote(thread_id) {
        let Some(server) = hal_sdk::remote::server_id(thread_id) else {
            return Family::default();
        };
        let Some(share) = host::remote_threads(server) else {
            return Family::default();
        };
        let fresh = is_fresh(server, &share);
        let summaries: Vec<ThreadSummary> =
            share.threads.iter().map(|rt| rt.summary.clone()).collect();
        let family = family_ids(&summaries, thread_id);
        let live: Vec<LiveNode> = share
            .threads
            .iter()
            .filter(|rt| family.contains(rt.summary.id.as_str()))
            .map(|rt| LiveNode {
                id: rt.summary.id.clone(),
                title: display_title(rt.summary.title.as_deref()),
                parent_thread: parent_thread_id(&rt.summary.parent),
                status: family_status(&rt.summary, rt.unseen, fresh),
                background: rt.summary.background,
                updated_at: rt.summary.updated_at,
                remote_branch: rt.branch.clone(),
                remote_worktree_status: rt.worktree_status,
            })
            .collect();
        return build_family(thread_id, &live, &[], false);
    }

    let archived: Vec<ArchivedNode> = if need_archived_data {
        host::archived_threads()
            .into_iter()
            .map(|a| ArchivedNode {
                id: a.id,
                title: display_title(a.title.as_deref()),
                parent_thread: parent_thread_id(&a.parent),
                updated_at: a.updated_at,
            })
            .collect()
    } else {
        Vec::new()
    };

    let raw_live = host::threads();
    let reachable = reachable_family_ids(&raw_live, thread_id, need_archived_data);
    let family = family_ids_with_archived(&raw_live, &archived, thread_id);
    let mut live: Vec<LiveNode> = raw_live
        .iter()
        .filter(|t| family.contains(t.id.as_str()))
        .map(|t| {
            let unseen = t.status == ThreadStatus::Idle
                && !t.needs_input
                && !t.background
                && reachable.contains(t.id.as_str())
                && host::thread_finished_unseen(&t.id);
            LiveNode {
                id: t.id.clone(),
                title: display_title(t.title.as_deref()),
                parent_thread: parent_thread_id(&t.parent),
                status: if reachable.contains(t.id.as_str()) {
                    family_status(t, unseen, true)
                } else {
                    live_status(t, unseen, true, true)
                },
                background: t.background,
                updated_at: t.updated_at,
                remote_branch: None,
                remote_worktree_status: None,
            }
        })
        .collect();
    live.extend(remote_workers(&family));

    build_family(thread_id, &live, &archived, include_archived)
}

/// Threads on paired computers that this Mac's threads started there (`hal
/// thread new --on`): the host makes the local thread their parent. Named
/// with their computer. `family`: the local family, whose members' children
/// are asked what they wait on.
fn remote_workers(family: &HashSet<&str>) -> Vec<LiveNode> {
    let mut workers = Vec::new();
    for server in host::remote_servers() {
        if let Some(share) = host::remote_threads(&server.id) {
            let fresh = server.state == host::RemoteServerState::Connected && share.synced;
            workers.extend(workers_on(&server.name, share.threads, family, fresh));
        }
    }
    workers
}

/// Whether computer `server`'s `share` is fresh: it's connected and sent its
/// list on this connection (the host's rule for statuses).
fn is_fresh(server: &str, share: &host::RemoteShare) -> bool {
    share.synced
        && host::remote_servers()
            .iter()
            .any(|s| s.id == server && s.state == host::RemoteServerState::Connected)
}

/// [`remote_workers`] of computer `name`, from its `threads`. `fresh`: see
/// [`is_fresh`].
fn workers_on<'a>(
    name: &'a str,
    threads: Vec<host::RemoteThread>,
    family: &'a HashSet<&str>,
    fresh: bool,
) -> impl Iterator<Item = LiveNode> + 'a {
    threads.into_iter().filter_map(move |rt| {
        let parent = parent_thread_id(&rt.summary.parent).filter(|p| !hal_sdk::is_remote(p))?;
        let s = &rt.summary;
        Some(LiveNode {
            status: live_status(s, rt.unseen, family.contains(parent.as_str()), fresh),
            id: s.id.clone(),
            title: format!("{} on {name}", display_title(s.title.as_deref())),
            parent_thread: Some(parent),
            background: s.background,
            updated_at: s.updated_at,
            remote_branch: rt.branch,
            remote_worktree_status: rt.worktree_status,
        })
    })
}

fn summary_pill_el(family: &Family) -> El {
    let c = &family.counts;
    let tip = summary_tooltip(family);
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(6.)
        .px(8.)
        .py(2.)
        .rounded_full()
        .bg(if c.needs_input > 0 { faded("warning", 0.12) } else { Color::from("surface-hover") })
        .when(c.needs_input > 0, |d| d.border_1().border_color(faded("warning", 0.35)))
        .text_xs()
        .text_color("text-muted")
        .nowrap()
        .tooltip(tip)
        .child(icon("fork").size(11.5).text_color("text-muted"))
        .child(text(c.live.to_string()).text_color("text"))
        .when(c.needs_input > 0, |d| {
            d.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(3.)
                    .text_color("warning")
                    .medium()
                    .child(thread_need_mark(if c.has_question {
                        InputNeed::Question
                    } else if c.has_permission {
                        InputNeed::Permission
                    } else {
                        InputNeed::Decision
                    }))
                    .child(c.needs_input.to_string()),
            )
        })
        .when(c.asked > 0, |d| {
            d.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(3.)
                    .text_color("series-6")
                    .child(thread_asked_mark())
                    .child(c.asked.to_string()),
            )
        })
        .when(c.working > 0, |d| {
            d.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(3.)
                    .text_color("accent")
                    .child(spinner())
                    .child(c.working.to_string()),
            )
        })
        .when(c.needs_input == 0 && c.working == 0 && c.unseen > 0, |d| {
            d.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(3.)
                    .text_color("success")
                    .child(thread_done_mark())
                    .child(c.unseen.to_string()),
            )
        })
}

fn summary_tooltip(family: &Family) -> String {
    let mut lines = vec![format!("Subthreads ({})", family.counts.live)];
    for entry in family.descendants.iter().take(12) {
        let indent = "  ".repeat(entry.depth.min(MAX_INDENT_DEPTH));
        lines.push(format!("{indent}• {} ({})", entry.title, entry.status.label()));
    }
    if family.descendants.len() > 12 {
        lines.push(format!("… and {} more", family.descendants.len() - 12));
    }
    lines.join("\n")
}

fn status_mark_el(status: Status) -> El {
    match status {
        Status::NeedsInput { need } => thread_need_mark(need),
        Status::Working => thread_working_mark(),
        Status::Asked => thread_asked_mark(),
        Status::UnseenDone => thread_done_mark(),
        Status::Idle => div()
            .flex_none()
            .w(12.)
            .h(12.)
            .flex_row()
            .items_center()
            .justify_center()
            .child(div().w(5.).h(5.).rounded_full().bg("text-faint").opacity(0.6)),
        Status::Archived => icon("archive").size(11.5).text_color("text-faint").flex_none(),
    }
}

/// Set of thread ids currently visible in any pane/tab on screen.
fn open_thread_ids() -> HashSet<String> {
    host::views()
        .into_iter()
        .filter_map(|v| v.reference.strip_prefix("thread:").map(str::to_owned))
        .collect()
}

/// Resolve the active filter for both rendering and keyboard navigation,
/// falling back to `All` whenever the selected bucket is empty or in siblings mode.
fn effective_filter(stored: Filter, counts: &Counts, showing_siblings: bool) -> Filter {
    if showing_siblings {
        return Filter::All;
    }
    match stored {
        Filter::NeedsInput if counts.needs_input == 0 => Filter::All,
        Filter::Active if counts.active() == 0 => Filter::All,
        other => other,
    }
}

/// Next highlighted row index when stepping with `down`/`j` or `up`/`k`.
/// Starting from `None`, `down` selects the first row (`0`) rather than skipping it.
fn step_selection(current: Option<usize>, len: usize, down: bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(match (current, down) {
        (None, true) => 0,
        (None, false) => len - 1,
        (Some(i), true) => (i + 1).min(len - 1),
        (Some(i), false) => i.saturating_sub(1),
    })
}

fn visible_entries(family: &Family, filter: Filter) -> (bool, Vec<&Entry>) {
    let showing_siblings = family.descendants.is_empty() && !family.siblings.is_empty();
    let eff = effective_filter(filter, &family.counts, showing_siblings);
    let source = if showing_siblings { &family.siblings } else { &family.descendants };
    let filtered = source
        .iter()
        .filter(|e| match eff {
            Filter::All => true,
            Filter::Active => e.status.is_active(),
            Filter::NeedsInput => e.status.is_needs_input(),
        })
        .collect();
    (showing_siblings, filtered)
}

fn open_entry(id: &str, archived: bool, placement: Placement) {
    if archived {
        host::unarchive_thread(id);
    }
    host::open(&Ref::thread(id.to_owned()).as_string(), placement);
}

impl State {
    pub fn on_keybindings_changed(&mut self) {
        self.keys = None;
    }

    pub fn on_views_changed(&mut self, live_views: &BTreeSet<u64>) {
        self.views.retain(|id| live_views.contains(id));
        // Phone views come and go with `PhoneViewsChanged` instead.
        let phone = &self.phone;
        self.family_threads.retain(|id, _| live_views.contains(id) || phone.contains_key(id));
    }

    pub fn on_thread_list_changed(&mut self) {
        self.archived_parents.clear();
    }

    pub fn on_thread_deleted(&mut self, thread: &str) {
        self.sections.remove(thread);
        self.archived_parents.clear();
    }

    pub fn on_timer(&mut self, token: &str) -> bool {
        if self.ticking.as_deref() == Some(token) {
            self.ticking = None;
            return true;
        }
        false
    }

    pub fn has_view(&self, view_id: u64) -> bool {
        self.views.contains(&view_id)
    }

    pub fn note_view(&mut self, view_id: u64) -> bool {
        self.views.insert(view_id)
    }

    /// All family thread ids tracked by mounted header/summary/section views.
    pub fn tracked_threads(&self) -> impl Iterator<Item = &String> {
        self.family_threads.values().flat_map(|set| set.iter())
    }

    /// Record the thread ids a header view depends on so plugin-level
    /// `Topic::Threads` stays scoped to families on screen.
    pub fn record_view_threads(&mut self, view_id: u64, ids: BTreeSet<String>) {
        self.family_threads.insert(view_id, ids);
    }

    pub fn bound_keys(&mut self) -> Vec<String> {
        self.load_keys();
        self.keys.iter().flatten().flat_map(|(_, ks)| ks.iter().cloned()).collect()
    }

    fn load_keys(&mut self) {
        if self.keys.is_some() {
            return;
        }
        self.keys = Some(KEYS.iter().map(|(name, _, _)| (*name, host::keys_for(name))).collect());
    }

    /// Armed from `render_section` so the timer stops automatically when no
    /// Subthreads drawer section is open. (`Timer` re-renders `hal.conversation`
    /// once per minute while a section shows relative timestamps.)
    fn arm_age_timer(&mut self, has_entries: bool) {
        if has_entries && self.ticking.is_none() {
            let token = format!("sub-age-{}", host::now());
            host::set_timer(AGES_MS, &token);
            self.ticking = Some(token);
        }
    }

    /// Resolve `info`'s parent without refetching `info` or scanning the full
    /// archive repeatedly when the parent is archived or deleted.
    fn lookup_parent(&mut self, info: &ThreadInfo) -> Option<ParentInfo> {
        let pid = parent_thread_id(&info.parent)?;
        if pid == info.id {
            return None;
        }
        if let Some(parent) = host::thread(&pid) {
            self.archived_parents.remove(&pid);
            return Some(ParentInfo {
                id: parent.id,
                title: display_title(parent.title.as_deref()),
                archived: false,
            });
        }
        if hal_sdk::is_remote(&info.id) {
            return None;
        }
        let cached = self.archived_parents.entry(pid.clone()).or_insert_with(|| {
            host::archived_threads()
                .into_iter()
                .find(|a| a.id == pid)
                .map(|a| display_title(a.title.as_deref()))
        });
        cached.as_ref().map(|title| ParentInfo { id: pid, title: title.clone(), archived: true })
    }

    /// Compact "go to parent" icon button for a child thread's header.
    /// Returns the button and (if live) the parent's id for scoped header interests.
    pub fn parent_button(&mut self, info: &ThreadInfo) -> (Option<El>, Option<String>) {
        let Some(parent) = self.lookup_parent(info) else {
            return (None, None);
        };
        let live_parent_id = (!parent.archived).then(|| parent.id.clone());
        let tip = if parent.archived {
            format!("Parent (archived): {}\nClick to restore & open", parent.title)
        } else {
            format!(
                "Go to parent: {}\nClick to open · {} to split",
                parent.title,
                hal_sdk::util::with_modifiers("cmd", "click")
            )
        };
        let click = if parent.archived {
            action("sub-unarchive", &parent.id)
        } else {
            action("sub-open", &parent.id)
        };
        let cmd_click = if parent.archived {
            action("sub-unarchive-beside", &parent.id)
        } else {
            action("sub-beside", &parent.id)
        };
        let btn = div()
            .flex_none()
            .w(22.)
            .h(22.)
            .rounded(6.)
            .flex_row()
            .items_center()
            .justify_center()
            .text_color("text-muted")
            .hover(|h| h.bg("surface-hover").text_color("text"))
            .cursor_pointer()
            .tooltip(tip)
            .on_click(click)
            .on_cmd_click(cmd_click)
            .child(icon("arrow-up").size(12.));
        (Some(btn), live_parent_id)
    }

    /// What a conversation header shows of its thread's live subthreads.
    /// `narrow`: the pane is too narrow for the drawer's summaries, so a
    /// compact pill stands in for them. `rollup`: what the host says its
    /// subthreads do, while the thread neither runs nor waits (its mark).
    pub fn header_family(
        thread_id: &str,
        narrow: bool,
        rollup: Option<SubthreadRollup>,
    ) -> HeaderFamily {
        let mark = rollup.and_then(|r| r.mark());
        if !narrow {
            // Only the live descendant ids are needed to scope `Topic::Threads`
            // for the rollup mark; skip `thread_finished_unseen`, `LiveNode`
            // allocation, and `build_family`.
            return HeaderFamily { chip: None, mark, ids: live_descendant_ids(thread_id) };
        }
        let family = load_family(thread_id, false, false);
        let chip = (family.counts.live > 0).then(|| {
            let open = action("drawer-summary", format!("{thread_id}|hal.conversation/{SECTION}"));
            summary_pill_el(&family).cursor_pointer().on_click(open)
        });
        let ids = family_scope_ids(thread_id, &family);
        HeaderFamily { chip, mark, ids }
    }

    /// Header summary pill mounted via `drawer::header_controls`. Scopes this
    /// summary view's `Topic::Threads` subscription to the thread's own family.
    pub fn render_summary(&mut self, view: &ViewInfo, thread_id: &str) -> El {
        let family = load_family(thread_id, false, false);
        let ids = family_scope_ids(thread_id, &family);
        interests::subscribe_view(view.id, &[Interest::threads(Topic::Threads, ids.iter())]);
        self.family_threads.insert(view.id, ids);
        if family.counts.live == 0 {
            return div();
        }
        div().h_full().flex_row().items_center().child(summary_pill_el(&family))
    }

    /// Handle `sub-*` UI actions. Returns `true` if handled.
    pub fn handle_action(&mut self, name: &str, arg: &str) -> bool {
        match name {
            "sub-open" => {
                open_entry(arg, false, Placement::Auto);
                true
            }
            "sub-beside" => {
                open_entry(arg, false, Placement::Beside);
                true
            }
            "sub-unarchive" => {
                self.archived_parents.remove(arg);
                open_entry(arg, true, Placement::Auto);
                true
            }
            "sub-unarchive-beside" => {
                self.archived_parents.remove(arg);
                open_entry(arg, true, Placement::Beside);
                true
            }
            "sub-stop" => {
                host::interrupt(arg);
                true
            }
            "sub-filter" => {
                if let Some((thread, ix)) = arg.split_once('|')
                    && let Ok(ix) = ix.parse::<usize>()
                {
                    self.sections.entry(thread.to_owned()).or_default().filter =
                        Filter::from_index(ix);
                }
                true
            }
            "sub-toggle-archived" => {
                let sec = self.sections.entry(arg.to_owned()).or_default();
                sec.show_archived = !sec.show_archived;
                true
            }
            _ => false,
        }
    }

    /// Handle keyboard navigation when the Subthreads drawer section has focus.
    pub fn handle_key(
        &mut self,
        view: &ViewInfo,
        thread: &str,
        input: &InputState,
        key: &str,
    ) -> bool {
        if view.surface != SECTION {
            return false;
        }
        let command = if !input.text.is_empty() {
            KEYS.iter().map(|(n, ..)| *n).find(|n| *n == input.text)
        } else {
            self.load_keys();
            self.keys
                .as_deref()
                .into_iter()
                .flatten()
                .find(|(_, keys)| keys.iter().any(|k| k == key))
                .map(|(name, _)| *name)
        };
        let Some(command) = command else {
            return false;
        };
        if command == "sub-archived" {
            let sec = self.sections.entry(thread.to_owned()).or_default();
            sec.show_archived = !sec.show_archived;
            return true;
        }
        let (show_archived, stored_filter, selected_id) = self
            .sections
            .get(thread)
            .map(|s| (s.show_archived, s.filter, s.selected.clone()))
            .unwrap_or((false, Filter::All, None));
        let family = load_family(thread, show_archived, true);
        let showing_siblings = family.descendants.is_empty() && !family.siblings.is_empty();
        let eff_filter = effective_filter(stored_filter, &family.counts, showing_siblings);
        if eff_filter != stored_filter {
            self.sections.entry(thread.to_owned()).or_default().filter = eff_filter;
        }
        let (_, rows) = visible_entries(&family, eff_filter);
        if rows.is_empty() {
            return true;
        }
        let cur = selected_id.as_deref().and_then(|id| rows.iter().position(|e| e.id == id));
        match command {
            "sub-next" | "sub-prev" => {
                if let Some(ix) = step_selection(cur, rows.len(), command == "sub-next") {
                    self.sections.entry(thread.to_owned()).or_default().selected =
                        Some(rows[ix].id.clone());
                    host::scroll_to_child(ROWS, u32::try_from(ix).unwrap_or(u32::MAX));
                }
            }
            "sub-open" | "sub-beside" => {
                let entry = rows[cur.unwrap_or(0)];
                let archived = entry.status == Status::Archived;
                if archived {
                    self.archived_parents.remove(&entry.id);
                }
                let placement =
                    if command == "sub-beside" { Placement::Beside } else { Placement::Auto };
                open_entry(&entry.id, archived, placement);
            }
            "sub-stop" => {
                let entry = rows[cur.unwrap_or(0)];
                if entry.status == Status::Working {
                    host::interrupt(&entry.id);
                }
            }
            _ => {}
        }
        true
    }

    /// Render the Subthreads drawer section for `thread`, scoping its
    /// `Topic::Threads` subscription to this thread's own family.
    pub fn render_section(&mut self, view: &ViewInfo, thread: &str) -> El {
        let (show_archived, stored_filter, selected_id) = self
            .sections
            .get(thread)
            .map(|s| (s.show_archived, s.filter, s.selected.clone()))
            .unwrap_or((false, Filter::All, None));
        let family = load_family(thread, show_archived, true);
        let ids = family_scope_ids(thread, &family);
        interests::subscribe_view(
            view.id,
            &[
                Interest::threads(Topic::Threads, ids.iter()),
                Interest::all(Topic::Views),
                Interest::all(Topic::Keybindings),
                Interest::all(Topic::Models),
            ],
        );
        self.family_threads.insert(view.id, ids);

        let c = &family.counts;
        let showing_siblings = family.descendants.is_empty() && !family.siblings.is_empty();
        let filter = effective_filter(stored_filter, c, showing_siblings);
        if filter != stored_filter {
            self.sections.entry(thread.to_owned()).or_default().filter = filter;
        }

        let (_, rows) = visible_entries(&family, filter);
        self.arm_age_timer(!rows.is_empty());

        let now = host::now();
        let open_ids = open_thread_ids();

        let filter_bar = (!showing_siblings && (c.live > 0 || c.archived > 0))
            .then(|| render_filter_bar(thread, c, filter, show_archived));
        let parent_banner = family.parent.as_ref().map(render_parent_banner);

        let body = if rows.is_empty() {
            render_empty(thread, c.archived, show_archived)
        } else {
            let known_models = host::models();
            let providers = models::Providers::load();
            let cards = rows.into_iter().map(|entry| {
                render_entry_card(
                    entry,
                    selected_id.as_deref() == Some(entry.id.as_str()),
                    &open_ids,
                    now,
                    &known_models,
                    &providers,
                )
            });
            // Keep the Siblings heading outside `ROWS` so `scroll_to_child`
            // child indices match `rows` 1-to-1.
            let list = div()
                .id(ROWS)
                .flex_1()
                .min_h_0()
                .scroll_y()
                .p(10.)
                .flex_col()
                .gap(7.)
                .children(cards);
            if showing_siblings {
                div()
                    .flex_1()
                    .min_h_0()
                    .flex_col()
                    .child(div().flex_none().px(12.).pt(10.).child(ui::section_heading("Siblings")))
                    .child(list)
            } else {
                list
            }
        };

        div()
            .size_full()
            .flex_col()
            .when_some(filter_bar, |d, bar| d.child(bar))
            .when_some(parent_banner, |d, b| d.child(b))
            .child(body)
    }
}

fn render_filter_bar(thread: &str, c: &Counts, filter: Filter, show_archived: bool) -> El {
    let active_count = c.active();
    let total_shown = if show_archived { c.live + c.archived } else { c.live };
    let chip = |ix: usize, label: String, on: bool| {
        div()
            .flex_none()
            .h(24.)
            .px(8.)
            .rounded(6.)
            .flex_row()
            .items_center()
            .text_xs()
            .medium()
            .cursor_pointer()
            .text_color(if on { "text" } else { "text-muted" })
            .when(on, |d| d.bg("surface-hover"))
            .hover(|h| h.bg("surface-hover").text_color("text"))
            .on_click(action("sub-filter", format!("{thread}|{ix}")))
            .child(label)
    };
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(4.)
        .px(12.)
        .py(7.)
        .border_b(1.)
        .border_color("border")
        .child(chip(0, format!("All {total_shown}"), filter == Filter::All))
        .when(active_count > 0, |d| {
            d.child(chip(1, format!("Active {active_count}"), filter == Filter::Active))
        })
        .when(c.needs_input > 0, |d| {
            d.child(chip(2, format!("Needs input {}", c.needs_input), filter == Filter::NeedsInput))
        })
        .child(div().flex_1())
        .when(c.archived > 0 || show_archived, |d| {
            d.child(
                div()
                    .flex_none()
                    .h(24.)
                    .px(7.)
                    .rounded(6.)
                    .flex_row()
                    .items_center()
                    .gap(4.)
                    .border_1()
                    .border_color(if show_archived {
                        Color::from("border-strong")
                    } else {
                        rgba(0)
                    })
                    .text_xs()
                    .medium()
                    .cursor_pointer()
                    .text_color(if show_archived { "text" } else { "text-faint" })
                    .when(show_archived, |el| el.bg("surface-hover"))
                    .hover(|h| h.bg("surface-hover").text_color("text"))
                    .tooltip(if show_archived {
                        "Hide archived subthreads (a)"
                    } else {
                        "Show archived subthreads (a)"
                    })
                    .on_click(action("sub-toggle-archived", thread))
                    .child(icon("archive").size(11.))
                    .child(if c.archived > 0 {
                        format!("{}", c.archived)
                    } else {
                        "Archived".to_owned()
                    }),
            )
        })
}

fn render_parent_banner(parent: &ParentInfo) -> El {
    let click = if parent.archived {
        action("sub-unarchive", &parent.id)
    } else {
        action("sub-open", &parent.id)
    };
    let cmd_click = if parent.archived {
        action("sub-unarchive-beside", &parent.id)
    } else {
        action("sub-beside", &parent.id)
    };
    div()
        .flex_none()
        .mx(10.)
        .mt(10.)
        .mb(2.)
        .px(10.)
        .py(7.)
        .rounded(8.)
        .bg("surface-hover")
        .border_1()
        .border_color("border")
        .flex_row()
        .items_center()
        .gap(8.)
        .cursor_pointer()
        .hover(|h| h.border_color("border-strong"))
        .tooltip(if parent.archived {
            format!(
                "Parent thread is archived (click to restore & open · {} to split)",
                hal_sdk::util::with_modifiers("cmd", "click")
            )
        } else {
            format!(
                "Click to open · {} to split beside",
                hal_sdk::util::with_modifiers("cmd", "click")
            )
        })
        .on_click(click)
        .on_cmd_click(cmd_click)
        .child(icon("arrow-up").size(12.).text_color("text-muted").flex_none())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_col()
                .gap(1.)
                .child(
                    text(if parent.archived {
                        "Parent thread (archived)"
                    } else {
                        "Parent thread"
                    })
                    .text_xs()
                    .text_color("text-faint"),
                )
                .child(
                    div()
                        .text_xs()
                        .medium()
                        .text_color("text")
                        .truncate()
                        .child(parent.title.clone()),
                ),
        )
        .child(
            text(if parent.archived { "Restore" } else { "Jump" })
                .text_xs()
                .text_color("accent")
                .flex_none(),
        )
}

fn render_empty(thread: &str, archived_count: usize, show_archived: bool) -> El {
    if archived_count > 0 && !show_archived {
        div()
            .flex_1()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(10.)
            .p(20.)
            .child(ui::empty_state("No active subthreads").description(format!(
                "{archived_count} archived subthread{} hidden.",
                if archived_count == 1 { "" } else { "s" }
            )))
            .child(
                ghost_button(format!("Show archived ({archived_count})"))
                    .on_click(action("sub-toggle-archived", thread)),
            )
    } else {
        div().flex_1().flex_col().items_center().justify_center().p(20.).child(
            ui::empty_state("No subthreads yet")
                .description("Subthreads started from this conversation appear here."),
        )
    }
}

fn resolved_model_name(
    info: &ThreadInfo,
    known_models: &[ModelInfo],
    providers: &models::Providers,
) -> Option<String> {
    let name = if hal_sdk::is_remote(&info.id) {
        hal_sdk::remote::resolve_model(info, host::remote_models(&info.id).as_deref()).name
    } else {
        models::model_name(info, known_models, providers).1
    };
    (!name.trim().is_empty()).then_some(name)
}

/// A worktree branch's name, and how it stands against the default branch.
pub(super) type Branch = (String, Option<WorktreeStatus>);

/// A row's model name and worktree branch (none for archived threads).
fn entry_details(
    entry: &Entry,
    known_models: &[ModelInfo],
    providers: &models::Providers,
) -> (Option<String>, Option<Branch>) {
    let archived = entry.status == Status::Archived;
    let info = if archived { None } else { host::thread(&entry.id) };
    let model = info.as_ref().and_then(|i| resolved_model_name(i, known_models, providers));
    let remote = entry.remote_branch.clone().map(|b| (b, entry.remote_worktree_status));
    let branch = remote.or_else(|| {
        if archived || hal_sdk::is_remote(&entry.id) {
            None
        } else {
            host::thread_location(&entry.id)
                .filter(|l| l.worktree)
                .and_then(|l| Some((l.branch.or(l.commit)?, l.worktree_status)))
        }
    });
    (model, branch)
}

fn render_entry_card(
    entry: &Entry,
    selected: bool,
    open_ids: &HashSet<String>,
    now: u64,
    known_models: &[ModelInfo],
    providers: &models::Providers,
) -> El {
    let is_open = open_ids.contains(&entry.id);
    let archived = entry.status == Status::Archived;
    let (model, branch) = entry_details(entry, known_models, providers);
    let click =
        if archived { action("sub-unarchive", &entry.id) } else { action("sub-open", &entry.id) };
    let cmd_click = if archived {
        action("sub-unarchive-beside", &entry.id)
    } else {
        action("sub-beside", &entry.id)
    };
    let age = if entry.current {
        "Current".to_owned()
    } else if archived {
        "Archived".to_owned()
    } else {
        util::short_age(now.saturating_sub(entry.updated_at))
    };
    let has_meta = model.is_some()
        || branch.is_some()
        || (is_open && !entry.current)
        || entry.status.is_needs_input();

    let border_color = if entry.current {
        faded("accent", 0.45)
    } else if selected {
        Color::from("border-strong")
    } else if entry.status.is_needs_input() {
        faded("warning", 0.35)
    } else {
        Color::from("border")
    };
    let bg_color = if entry.current {
        faded("accent", 0.10)
    } else if selected {
        Color::from("surface-hover")
    } else if entry.status.is_needs_input() {
        faded("warning", 0.06)
    } else {
        Color::from("surface")
    };

    let card = div()
        .flex_none()
        .flex_col()
        .gap(4.)
        .px(10.)
        .py(8.)
        .rounded(8.)
        .border_1()
        .border_color(border_color)
        .bg(bg_color)
        .when(archived, |d| d.opacity(0.75))
        .when(!entry.current, |d| {
            d.cursor_pointer()
                .hover(|h| h.bg("surface-hover"))
                .tooltip(if archived {
                    format!(
                        "Click to restore & open · {} to restore beside",
                        hal_sdk::util::with_modifiers("cmd", "click")
                    )
                } else {
                    format!(
                        "Click to focus or open · {} to split beside",
                        hal_sdk::util::with_modifiers("cmd", "click")
                    )
                })
                .on_click(click)
                .on_cmd_click(cmd_click)
        })
        .child(render_entry_title_row(entry, archived, age))
        .when(has_meta || !entry.current, |d| {
            d.child(render_entry_meta(entry, model, branch, is_open, archived))
        });

    let indent = entry.depth.min(MAX_INDENT_DEPTH);
    if indent > 0 {
        div()
            .flex_none()
            .pl(indent as f32 * 14.)
            .flex_row()
            .items_stretch()
            .gap(8.)
            .child(div().w(1.5).my(4.).rounded_full().bg("border-strong"))
            .child(div().flex_1().min_w_0().child(card))
    } else {
        card
    }
}

fn render_entry_title_row(entry: &Entry, archived: bool, age: String) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(7.)
        .child(status_mark_el(entry.status))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .when(entry.status.is_active() || entry.current, |d| d.medium())
                .text_color(if archived { "text-muted" } else { "text" })
                .truncate()
                .child(entry.title.clone()),
        )
        .when(entry.background, |d| {
            d.child(
                icon("bell-off")
                    .size(11.)
                    .text_color("text-faint")
                    .tooltip("Background thread")
                    .flex_none(),
            )
        })
        .child(
            text(age)
                .text_xs()
                .text_color(if entry.current { "accent" } else { "text-faint" })
                .flex_none(),
        )
}

fn render_entry_meta(
    entry: &Entry,
    model: Option<String>,
    branch: Option<Branch>,
    is_open: bool,
    archived: bool,
) -> El {
    div()
        .pl(19.)
        .flex_row()
        .items_center()
        .gap(8.)
        .text_xs()
        .text_color("text-faint")
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_row()
                .items_center()
                .gap(8.)
                .overflow_hidden()
                .when(entry.status.is_needs_input(), |m| {
                    m.child(text(entry.status.label()).text_color("warning").medium().nowrap())
                })
                .when_some(model, |m, label| m.child(div().truncate().child(label)))
                .when_some(branch, |m, (br, status)| {
                    let mark = hal_sdk::worktree::branch_mark(status);
                    m.child(
                        div()
                            .min_w_0()
                            .flex_row()
                            .items_center()
                            .gap(3.)
                            .tooltip(mark.tooltip)
                            .child(icon(mark.icon).size(10.).flex_none().text_color(mark.color))
                            .child(div().min_w_0().truncate().child(br)),
                    )
                })
                .when(is_open && !entry.current, |m| {
                    m.child(
                        div()
                            .flex_none()
                            .px(5.)
                            .py(1.)
                            .rounded(ui::BADGE_RADIUS)
                            .bg("surface-raised")
                            .text_color("text-muted")
                            .child("Open"),
                    )
                }),
        )
        .when(!entry.current, |a| {
            a.child(
                div()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(2.)
                    .when(entry.status == Status::Working, |btns| {
                        btns.child(
                            icon_button("stop")
                                .size(20.)
                                .tooltip("Interrupt (x)")
                                .on_click(action("sub-stop", &entry.id)),
                        )
                    })
                    .when(archived, |btns| {
                        btns.child(
                            icon_button("unarchive")
                                .size(20.)
                                .tooltip("Restore & open")
                                .on_click(action("sub-unarchive", &entry.id)),
                        )
                    })
                    .when(!archived, |btns| {
                        btns.child(
                            icon_button("columns")
                                .size(20.)
                                .tooltip(format!(
                                    "Open beside (b / {})",
                                    hal_sdk::util::with_modifiers("cmd", "click")
                                ))
                                .on_click(action("sub-beside", &entry.id)),
                        )
                    }),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(id: &str, parent: Option<&str>, status: Status, updated_at: u64) -> LiveNode {
        LiveNode {
            id: id.into(),
            title: format!("Thread {id}"),
            parent_thread: parent.map(str::to_owned),
            status,
            background: false,
            updated_at,
            remote_branch: None,
            remote_worktree_status: None,
        }
    }

    fn arch(id: &str, parent: Option<&str>, updated_at: u64) -> ArchivedNode {
        ArchivedNode {
            id: id.into(),
            title: format!("Archived {id}"),
            parent_thread: parent.map(str::to_owned),
            updated_at,
        }
    }

    fn summary(id: &str, parent: Option<&str>) -> ThreadSummary {
        ThreadSummary {
            id: id.into(),
            title: Some(format!("Thread {id}")),
            cwd: "/p".into(),
            status: ThreadStatus::Idle,
            updated_at: 100,
            needs_input: false,
            pending_question: false,
            plugin_source: None,
            parent: parent.map(|p| ThreadParent::Thread(p.into())),
            background: false,
        }
    }

    #[test]
    fn an_idle_header_rolls_up_its_subthreads_and_watches_all_of_them() {
        let lives = vec![
            live("root", None, Status::Idle, 100),
            live("mid", Some("root"), Status::Idle, 100),
            live("deep", Some("mid"), Status::Working, 100),
            live("other", None, Status::Working, 100),
        ];
        let family = build_family("root", &lives, &[], false);
        assert_eq!((family.counts.working, family.counts.needs_input), (1, 0));
        // The header hears from the grandchild, not from unrelated threads.
        let ids = family_scope_ids("root", &family);
        assert_eq!(ids.iter().map(String::as_str).collect::<Vec<_>>(), ["deep", "mid", "root"]);
        // An idle subthread's own header hears from below it only, not
        // from its parent or a streaming sibling.
        let lives = [lives, vec![live("sib", Some("root"), Status::Working, 100)]].concat();
        let mid = build_family("mid", &lives, &[], false);
        let summaries = vec![
            summary("root", None),
            summary("mid", Some("root")),
            summary("deep", Some("mid")),
            summary("sib", Some("root")),
            summary("other", None),
        ];
        let ids = collect_live_descendant_ids(&summaries, &[], "mid");
        assert_eq!(ids.iter().map(String::as_str).collect::<Vec<_>>(), ["deep", "mid"]);
        assert!(family_scope_ids("mid", &mid).contains("root"));
    }

    #[test]
    fn a_local_threads_workers_on_a_paired_computer_are_its_subthreads() {
        const SERVER: &str = "remote:0123456789abcdef";
        let remote = |id: &str, parent: Option<&str>| host::RemoteThread {
            summary: ThreadSummary {
                status: ThreadStatus::Running,
                ..summary(&format!("{SERVER}:{id}"), parent)
            },
            server: "0123456789abcdef".into(),
            project: format!("{SERVER}:/p"),
            path: "/p".into(),
            branch: None,
            worktree_status: None,
            unseen: false,
        };
        let threads = vec![
            remote("w-1", Some("root")),
            remote("w-2", Some(&format!("{SERVER}:w-1"))),
            remote("other", None),
        ];
        let family = HashSet::new();
        let mut lives = vec![live("root", None, Status::Idle, 100)];
        lives.extend(workers_on("Ada's Mac Studio", threads.clone(), &family, true));
        let family = build_family("root", &lives, &[], false);
        assert_eq!(family.counts.live, 1, "only the one this Mac's thread started");
        assert_eq!(family.counts.working, 1);
        // Its computer offline or not synced yet: listed, but not working.
        let mut stale = vec![live("root", None, Status::Idle, 100)];
        stale.extend(workers_on("Ada's Mac Studio", threads, &HashSet::new(), false));
        let stale = build_family("root", &stale, &[], false);
        assert_eq!((stale.counts.live, stale.counts.working), (1, 0));
        assert_eq!(stale.descendants[0].status, Status::Idle);
        let worker = &family.descendants[0];
        assert_eq!(worker.id, format!("{SERVER}:w-1"));
        assert_eq!(worker.title, "Thread remote:0123456789abcdef:w-1 on Ada's Mac Studio");
    }

    #[test]
    fn a_stale_computers_thread_shows_no_live_status() {
        let busy = |f: &dyn Fn(&mut ThreadSummary)| {
            let mut s = summary("remote:0123456789abcdef:t", None);
            f(&mut s);
            s
        };
        let running = busy(&|s| s.status = ThreadStatus::Running);
        let asks = busy(&|s| (s.needs_input, s.pending_question) = (true, true));
        let idle = busy(&|_| {});
        // Fresh: as its computer says (`in_family` false: no host read).
        assert_eq!(live_status(&running, false, false, true), Status::Working);
        assert_eq!(
            live_status(&asks, false, false, true),
            Status::NeedsInput { need: InputNeed::Question }
        );
        assert_eq!(live_status(&idle, true, false, true), Status::UnseenDone);
        // Stale: no working, waiting or unseen mark.
        for (s, unseen) in [(&running, false), (&asks, false), (&idle, true)] {
            assert_eq!(live_status(s, unseen, false, false), Status::Idle);
        }
    }

    #[test]
    fn sorts_by_attention_then_recency_and_walks_grandchildren() {
        let lives = vec![
            live("root", None, Status::Idle, 100),
            live("idle", Some("root"), Status::Idle, 500),
            live("done", Some("root"), Status::UnseenDone, 200),
            live("work", Some("root"), Status::Working, 300),
            live("ask", Some("root"), Status::NeedsInput { need: InputNeed::Question }, 100),
            live("grand", Some("idle"), Status::Working, 400),
        ];
        let family = build_family("root", &lives, &[], false);
        assert_eq!(family.parent, None);
        assert_eq!(family.counts.live, 5);
        assert_eq!(family.counts.needs_input, 1);
        assert!(family.counts.has_question);
        assert_eq!(family.counts.working, 2);
        assert_eq!(family.counts.unseen, 1);
        assert_eq!(family.counts.archived, 0);

        let ids: Vec<(&str, usize)> =
            family.descendants.iter().map(|e| (e.id.as_str(), e.depth)).collect();
        assert_eq!(ids, vec![("ask", 0), ("work", 0), ("done", 0), ("idle", 0), ("grand", 1)]);
    }

    #[test]
    fn archived_hidden_by_default_and_shown_when_toggled() {
        let lives = vec![
            live("root", None, Status::Idle, 100),
            live("live-1", Some("root"), Status::Idle, 200),
        ];
        let archived =
            vec![arch("arch-1", Some("root"), 300), arch("arch-grand", Some("live-1"), 400)];

        let hidden = build_family("root", &lives, &archived, false);
        assert_eq!(hidden.counts.live, 1);
        assert_eq!(hidden.counts.archived, 2);
        assert_eq!(hidden.descendants.len(), 1);
        assert_eq!(hidden.descendants[0].id, "live-1");

        let shown = build_family("root", &lives, &archived, true);
        assert_eq!(shown.counts.live, 1);
        assert_eq!(shown.counts.archived, 2);
        let ids: Vec<(&str, usize)> =
            shown.descendants.iter().map(|e| (e.id.as_str(), e.depth)).collect();
        assert_eq!(ids, vec![("live-1", 0), ("arch-grand", 1), ("arch-1", 0)]);
    }

    #[test]
    fn leaf_child_resolves_parent_and_siblings() {
        let lives = vec![
            live("root", None, Status::Idle, 100),
            live("c1", Some("root"), Status::Working, 300),
            live("c2", Some("root"), Status::Idle, 200),
        ];
        let family = build_family("c2", &lives, &[], false);
        assert_eq!(
            family.parent,
            Some(ParentInfo { id: "root".into(), title: "Thread root".into(), archived: false })
        );
        assert!(family.descendants.is_empty());
        assert_eq!(family.siblings.len(), 2);
        assert_eq!(family.siblings[0].id, "c1");
        assert!(!family.siblings[0].current);
        assert_eq!(family.siblings[1].id, "c2");
        assert!(family.siblings[1].current);
    }

    #[test]
    fn child_resolves_archived_parent() {
        let lives = vec![live("c1", Some("old-parent"), Status::Idle, 200)];
        let archived = vec![arch("old-parent", None, 100)];
        let family = build_family("c1", &lives, &archived, false);
        assert_eq!(
            family.parent,
            Some(ParentInfo {
                id: "old-parent".into(),
                title: "Archived old-parent".into(),
                archived: true,
            })
        );
    }

    #[test]
    fn cycle_does_not_loop() {
        let lives = vec![
            live("a", Some("b"), Status::Idle, 100),
            live("b", Some("a"), Status::Working, 200),
        ];
        let family = build_family("a", &lives, &[], false);
        assert_eq!(family.descendants.len(), 1);
        assert_eq!(family.descendants[0].id, "b");
    }

    #[test]
    fn reachable_family_excludes_unrelated_subthreads() {
        let threads = vec![
            summary("root-a", None),
            summary("child-a", Some("root-a")),
            summary("grand-a", Some("child-a")),
            summary("root-b", None),
            summary("child-b", Some("root-b")),
        ];
        let from_root = reachable_family_ids(&threads, "root-a", false);
        assert!(from_root.contains("child-a"));
        assert!(from_root.contains("grand-a"));
        assert!(!from_root.contains("child-b"));

        let from_leaf = reachable_family_ids(&threads, "grand-a", true);
        assert!(from_leaf.is_empty());

        let threads_with_sib = vec![
            summary("root-a", None),
            summary("c1", Some("root-a")),
            summary("c2", Some("root-a")),
            summary("other", Some("root-b")),
        ];
        let from_c1 = reachable_family_ids(&threads_with_sib, "c1", true);
        assert!(from_c1.contains("c2"));
        assert!(!from_c1.contains("c1"));
        assert!(!from_c1.contains("other"));
    }

    #[test]
    fn effective_filter_resets_empty_buckets_and_siblings_mode() {
        let empty = Counts::default();
        assert_eq!(effective_filter(Filter::NeedsInput, &empty, false), Filter::All);
        assert_eq!(effective_filter(Filter::Active, &empty, false), Filter::All);

        let working = Counts { live: 2, working: 1, ..Counts::default() };
        assert_eq!(effective_filter(Filter::Active, &working, false), Filter::Active);
        assert_eq!(effective_filter(Filter::NeedsInput, &working, false), Filter::All);
        assert_eq!(effective_filter(Filter::Active, &working, true), Filter::All);
    }

    #[test]
    fn step_selection_starts_at_first_row_and_clamps() {
        assert_eq!(step_selection(None, 0, true), None);
        assert_eq!(step_selection(None, 3, true), Some(0));
        assert_eq!(step_selection(Some(0), 3, true), Some(1));
        assert_eq!(step_selection(Some(2), 3, true), Some(2));
        assert_eq!(step_selection(None, 3, false), Some(2));
        assert_eq!(step_selection(Some(0), 3, false), Some(0));
    }

    #[test]
    fn family_ids_with_archived_filters_unrelated_and_keeps_live_under_archived() {
        let live = vec![
            summary("root", None),
            summary("live-grandchild", Some("arch-child")),
            summary("unrelated-root", None),
            summary("unrelated-child", Some("unrelated-root")),
        ];
        let archived = vec![arch("arch-child", Some("root"), 100)];
        let ids = family_ids_with_archived(&live, &archived, "root");
        assert!(ids.contains("root"));
        assert!(ids.contains("live-grandchild"));
        assert!(!ids.contains("unrelated-root"));
        assert!(!ids.contains("unrelated-child"));
    }

    #[test]
    fn workers_on_skips_remote_parents_and_respects_fresh() {
        let mk = |id: &str, parent: Option<&str>| {
            let mut s = summary(id, parent);
            s.status = ThreadStatus::Running;
            host::RemoteThread {
                summary: s,
                server: "srv".into(),
                project: "proj".into(),
                path: "/p".into(),
                unseen: false,
                branch: None,
                worktree_status: None,
            }
        };
        let family: HashSet<&str> = ["root"].into_iter().collect();
        let threads = vec![
            mk("w-in", Some("root")),
            mk("w-remote-parent", Some("remote:0123456789abcdef:p")),
        ];
        let fresh_nodes: Vec<LiveNode> =
            workers_on("Mini", threads.clone(), &family, true).collect();
        assert_eq!(fresh_nodes.len(), 1);
        assert_eq!(fresh_nodes[0].id, "w-in");
        assert_eq!(fresh_nodes[0].status, Status::Working);

        let stale_nodes: Vec<LiveNode> = workers_on("Mini", threads, &family, false).collect();
        assert_eq!(stale_nodes.len(), 1);
        assert_eq!(stale_nodes[0].status, Status::Idle);
    }

    #[test]
    fn leaf_child_siblings_are_included_when_archive_is_empty() {
        let live = vec![
            summary("root", None),
            summary("leaf-a", Some("root")),
            summary("leaf-b", Some("root")),
            summary("other", None),
        ];
        // Even with an empty archive (`need_archived_data = true`, `archived = &[]`),
        // `reachable_family_ids` and `family_ids_with_archived` include the leaf's sibling
        // so `thread_finished_unseen` still marks sibling `UnseenDone`.
        let reachable = reachable_family_ids(&live, "leaf-a", true);
        assert!(reachable.contains("leaf-b"));
        assert!(!reachable.contains("other"));

        let family = family_ids_with_archived(&live, &[], "leaf-a");
        assert!(family.contains("root"));
        assert!(family.contains("leaf-a"));
        assert!(family.contains("leaf-b"));
        assert!(!family.contains("other"));
    }
}
