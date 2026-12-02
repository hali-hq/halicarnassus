//! Tasks: a lightweight issue tracker kept in the repo, for you and Claude.
//!
//! Each Tasks pane keeps its own UI state (pinned project, filter, selection,
//! open issue, sort, menus, edit/comment drafts) keyed by its layout slot so
//! multiple panes don't collide and switching workspaces restores each pane.
//! Loaded issues and claims are shared per repository (`place.main`).
//!
//! Claude works through `hal call tasks …` (see `cli.rs`), taught by a skill
//! this plugin declares. Data layout: `store.rs`. The composer offers the
//! active repository's issues as `@task:<id>` mentions (`offer_mentions`);
//! a mention sends Claude the issue.

mod cli;
mod deps;
mod phone;
mod scan;
mod store;
mod who;

use std::collections::{BTreeMap, BTreeSet};

use hal_sdk::{json::Value, panes::Panes, *};

use crate::store::{Claim, Comment, Issue, Place, Sort, Status};

const ID: &str = "halicarnassus.tasks";
const FILTER: &str = "filter";
const COMMENT: &str = "comment";
const EDIT_TITLE: &str = "edit-title";
const EDIT_DESC: &str = "edit-desc";
const ROWS: &str = "rows";
const DETAIL: &str = "detail";
/// How the composer writes a mention of an issue: `@task:T-k3f9`.
const MENTION_KIND: &str = "task";
/// Title characters kept on a mention's chip.
const CHIP_TITLE_CHARS: usize = 28;

/// Keys the issue view takes while it has the keyboard (not an input in it):
/// (name, title, default keys, hint). Rebindable in Settings → Keybindings.
const DETAIL_KEYS: [(&str, &str, &[&str], &str); 11] = [
    ("back", "Tasks: Back to all issues", &["escape", "backspace"], "back"),
    ("next-issue", "Tasks: Next issue", &["j"], "next"),
    ("prev-issue", "Tasks: Previous issue", &["k"], "previous"),
    ("status-next", "Tasks: Next status", &["s"], "status"),
    ("status-prev", "Tasks: Previous status", &["shift-s"], ""),
    ("priority-next", "Tasks: Next priority", &["p"], "priority"),
    ("priority-prev", "Tasks: Previous priority", &["shift-p"], ""),
    ("size-next", "Tasks: Next size", &["z"], "size"),
    ("size-prev", "Tasks: Previous size", &["shift-z"], ""),
    ("edit", "Tasks: Edit the issue", &["e"], "edit"),
    ("comment", "Tasks: Write a comment", &["c"], "comment"),
];

/// Keys the list takes while it has the keyboard (not the filter): (name,
/// title, default keys, hint). The filter moves the selection with ↑↓ and
/// page keys too, and Esc in an empty filter hands the keyboard to the list.
const LIST_KEYS: [(&str, &str, &[&str], &str); 12] = [
    ("select-next", "Tasks: Select the next issue in the list", &["down", "j"], ""),
    ("select-prev", "Tasks: Select the previous issue in the list", &["up", "k"], ""),
    ("select-page-down", "Tasks: Select a page down the list", &["pagedown"], ""),
    ("select-page-up", "Tasks: Select a page up the list", &["pageup"], ""),
    ("select-first", "Tasks: Select the first issue in the list", &["home", "cmd-up"], ""),
    ("select-last", "Tasks: Select the last issue in the list", &["end", "cmd-down"], ""),
    ("open-selected", "Tasks: Open the selected issue", &["enter", "o"], "open"),
    ("filter", "Tasks: Filter, or type a new issue's title", &["/", "n"], "filter"),
    ("toggle-closed", "Tasks: Show or hide done and canceled", &["a"], "show done"),
    ("sort-next", "Tasks: Sort by the next order", &["s"], "sort"),
    ("project-menu", "Tasks: Pick the project shown", &["p"], "project"),
    ("clear-filter", "Tasks: Clear the filter", &["escape"], ""),
];
/// Keys a project list takes (the menu, or the one in the empty view):
/// move, pick, close. Fixed, like the filter's arrows.
const MENU_KEYS: [&str; 6] = ["up", "down", "k", "j", "enter", "escape"];
/// Rows a page key moves at least.
const MIN_PAGE_ROWS: usize = 3;
/// About how tall a row of the list is, for page keys.
const ROW_HEIGHT: f32 = 30.;

/// A scan not back after this many seconds is taken as lost (its worker
/// was stopped, say) and posted again.
const SCAN_LOST_SECS: u64 = 10;
/// Cap on remote phone/tablet view states kept in memory (matches the host's
/// 64-view connection cap).
const MAX_REMOTE_PANES: usize = 64;

fn is_touch_form_factor(ff: FormFactor) -> bool {
    matches!(ff, FormFactor::Phone | FormFactor::Tablet)
}

/// Shared data for one repository's `.tasks/` directory (keyed by `place.main`).
#[derive(Default)]
struct RepoData {
    issues: Vec<Issue>,
    claims: BTreeMap<String, Claim>,
    errors: Vec<String>,
    /// Why nothing can be shown (e.g. waiting for file access).
    blocked: Option<String>,
    /// The checkout has a `.tasks/` folder (checked on reload).
    has_tracker: bool,
    /// A scan of `.tasks/` is with the worker (see `scan`): when it was
    /// posted, and `reloads` then.
    scanning: Option<(u64, u64)>,
    /// Something changed while it was: scan again when it's back.
    rescan: bool,
    /// Reloads done here (`reload_repo_now`): a scan posted before the last one
    /// is older than what's shown.
    reloads: u64,
}

impl RepoData {
    fn status_of(&self, issue: &Issue) -> Status {
        cli::shown_status(issue, self.claims.get(&issue.id))
    }

    fn issue(&self, id: &str) -> Option<&Issue> {
        self.issues.iter().find(|i| i.id == id)
    }
}

/// UI state owned by one Tasks pane (keyed by layout slot).
#[derive(Default)]
struct PaneUi {
    /// The repository shown: the picked project's, else the workspace's.
    place: Option<Place>,
    /// Whether `place` has been resolved at least once for this pane (so a
    /// workspace with no project doesn't re-run sync on every frame).
    place_synced: bool,
    /// The project picked in the project menu (its path): shown whatever
    /// the workspace is, until another pick or "Follow workspace".
    pinned: Option<String>,
    /// The project the view is shown for (`view.project`: the phone app
    /// mounted it from that project's panels). Wins over `pinned` and the
    /// workspace. None in the Mac's window.
    project: Option<String>,
    /// The project menu is open.
    project_menu: bool,
    /// The highlighted row of a project list (`choices`).
    menu_ix: usize,
    filter: String,
    /// Last `(pane_key, text)` synced to the filter text input so returning
    /// from another workspace restores a non-empty filter into its input.
    filter_synced: Option<(String, String)>,
    selected: usize,
    /// The issue open in the detail view.
    open: Option<String>,
    editing: bool,
    edit_title: String,
    edit_desc: String,
    comment: String,
    show_closed: bool,
    /// How issues are ordered within each status group.
    sort: Sort,
    /// The sort menu is open.
    sort_menu: bool,
    /// Something to say at the bottom (last action's error).
    notice: Option<String>,
    /// Rows a page key moves (from the view's height).
    page_rows: usize,
}

impl PaneUi {
    fn shown(&self) -> Place {
        let main = self.place.as_ref().map(|p| p.main.clone()).unwrap_or_default();
        Place { checkout: main.clone(), main }
    }

    /// Issues in the list, in display order (grouped by status, then `sort`).
    fn visible<'a>(&self, repo: &'a RepoData) -> Vec<&'a Issue> {
        let q = self.filter.trim().to_lowercase();
        let mut rows: Vec<&'a Issue> = repo
            .issues
            .iter()
            .filter(|i| self.show_closed || !repo.status_of(i).closed())
            .filter(|i| {
                q.is_empty()
                    || i.title.to_lowercase().contains(&q)
                    || i.id.to_lowercase().contains(&q)
                    || i.labels.iter().any(|l| l.to_lowercase().contains(&q))
            })
            .collect();
        rows.sort_by(|a, b| {
            repo.status_of(a).cmp(&repo.status_of(b)).then_with(|| self.sort.compare(a, b))
        });
        rows
    }

    /// The rows of a project list: "Follow workspace" (unless there's
    /// nothing to follow and nothing picked), then the projects.
    fn choices(&self) -> Vec<Choice> {
        let follow = (self.pinned.is_some() || self.place.is_some()).then_some(Choice::Follow);
        follow
            .into_iter()
            .chain(host::projects().into_iter().map(|p| Choice::Project(p.path, p.name)))
            .collect()
    }

    /// The row of `choices` in effect now, if any.
    fn current_choice(&self, choices: &[Choice]) -> Option<usize> {
        choices.iter().position(|c| match c {
            Choice::Follow => self.pinned.is_none(),
            Choice::Project(path, _) => self.pinned.as_ref() == Some(path),
        })
    }

    /// Highlight the project list's row in effect now (else the first).
    fn reset_menu_ix(&mut self) {
        let choices = self.choices();
        self.menu_ix = self.current_choice(&choices).unwrap_or(0);
    }

    /// A project list is up and takes the keys: the menu, or the empty view's.
    fn picking(&self, repo: Option<&RepoData>) -> bool {
        let blocked = repo.is_some_and(|r| r.blocked.is_some());
        let has_tracker = repo.is_some_and(|r| r.has_tracker);
        !blocked && !self.editing && (self.project_menu || !has_tracker)
    }

    /// True if this pane has any persisted settings worth saving.
    fn has_saved_state(&self) -> bool {
        self.open.is_some()
            || self.sort != Sort::default()
            || self.pinned.is_some()
            || self.show_closed
    }
}

struct RemotePane {
    ui: PaneUi,
    last_used: u64,
    open_limit: usize,
    closed_limit: usize,
    creating: bool,
    new_title: String,
    new_desc: String,
    picker: Option<phone::PhonePicker>,
}

impl RemotePane {
    fn new(touch: u64) -> Self {
        Self {
            ui: PaneUi::default(),
            last_used: touch,
            open_limit: phone::OPEN_PAGE,
            closed_limit: phone::CLOSED_PAGE,
            creating: false,
            new_title: String::new(),
            new_desc: String::new(),
            picker: None,
        }
    }

    fn reset_for_place_change(&mut self) {
        self.ui.open = None;
        self.ui.editing = false;
        self.ui.notice = None;
        self.ui.selected = 0;
        self.creating = false;
        self.picker = None;
        self.open_limit = phone::OPEN_PAGE;
        self.closed_limit = phone::CLOSED_PAGE;
    }
}

#[derive(Default)]
struct Tasks {
    /// Per-pane UI state keyed by layout slot (desktop views).
    panes: Panes<PaneUi>,
    /// Per-view UI state for remote phone/tablet views, isolated from desktop
    /// `host::views()` / `ViewsChanged` pruning and `save_state`.
    remote_panes: BTreeMap<u64, RemotePane>,
    /// Monotonic touch counter for LRU eviction of `remote_panes`.
    remote_touch: u64,
    /// Shared per-repository data keyed by `place.main`.
    repos: BTreeMap<String, RepoData>,
    /// The active workspace's repository (for mentions even when no pane is open).
    workspace_place: Option<Place>,
    /// `.tasks` folders currently watched for changes.
    watched: BTreeSet<String>,
    /// Known panes (`slot_or_key -> reference`): those on screen and those kept
    /// offscreen in another workspace, so coming back to a workspace doesn't
    /// count as a new pane appearing. `None` until the first look, so views
    /// there at launch don't take focus.
    known_views: Option<BTreeMap<String, String>>,
    /// An action that failed while the user was being asked for access:
    /// `(pane_key, action)`, run again once they answer (`plugins-changed`).
    retry: Option<(String, String)>,
    /// What `DETAIL_KEYS` and `LIST_KEYS` are bound to now (read on first
    /// render: `keys_for` is empty during `init`), and what we last asked for.
    keys: Option<Vec<(&'static str, Vec<String>)>>,
    view_keys: Vec<String>,
    /// The view that last handled an event or rendered, used as fallback when
    /// `host::focused_view()` isn't one of ours.
    active_view: Option<u64>,
    /// An issue id requested by `hal call tasks open <id>` when no pane was on
    /// screen yet, consumed by the newly opened pane.
    pending_open: Option<String>,
    /// Legacy 3-line saved state (pre-slot), applied to the first pane created
    /// if no per-slot state existed.
    legacy_state: Option<PaneUi>,
}

fn filter_id(key: &str) -> String {
    format!("{FILTER}:{key}")
}

fn comment_id(key: &str) -> String {
    format!("{COMMENT}:{key}")
}

fn edit_title_id(key: &str) -> String {
    format!("{EDIT_TITLE}:{key}")
}

fn edit_desc_id(key: &str) -> String {
    format!("{EDIT_DESC}:{key}")
}

fn rows_id(key: &str) -> String {
    format!("{ROWS}:{key}")
}

fn detail_id(key: &str) -> String {
    format!("{DETAIL}:{key}")
}

fn sort_menu_id(key: &str) -> String {
    format!("sort-menu:{key}")
}

fn project_menu_id(key: &str) -> String {
    format!("project-menu:{key}")
}

/// Set an input's text on the host (no-op under native `cargo test` where WIT imports abort).
fn set_phone_input_text(id: &str, text: &str) {
    #[cfg(not(test))]
    host::set_input_text(id, text);
    #[cfg(test)]
    let _ = (id, text);
}

/// Shared prompt and options when starting a thread to work on an issue.
fn issue_thread_request(issue: &Issue) -> (String, ThreadOptions) {
    let prompt = format!(
        "Work on task {}: {}. Start with `hal call tasks show {}` (the halicarnassus:tasks skill \
         explains the tracker), and finish with `hal call tasks done`.",
        issue.id, issue.title, issue.id
    );
    let options = ThreadOptions {
        title: Some(format!("{}: {}", issue.id, issue.title)),
        ..Default::default()
    };
    (prompt, options)
}

fn main_place(main: &str) -> Place {
    Place { checkout: main.to_owned(), main: main.to_owned() }
}

impl Tasks {
    /// Ensure a `PaneUi` exists for `key`, seeding from legacy state if any.
    fn ensure_pane(&mut self, view_id: u64) -> String {
        self.panes.learn(view_id);
        let key = self.panes.key(view_id);
        if self.panes.by_key(&key).is_none() {
            let legacy = self.legacy_state.take().unwrap_or_default();
            self.panes.get_or_insert_with(view_id, || legacy);
        }
        key
    }

    /// Resolve a pane key from a timer/input suffix (migrating `view-<id>` if
    /// that view has since learned its slot).
    fn resolve_key(&self, raw: &str) -> String {
        self.panes.resolve_key(raw)
    }

    /// Best on-screen pane key: focused view if ours, else `active_view` if
    /// live, else the first live pane.
    fn active_pane_key(&self) -> Option<String> {
        let live = self.panes.live_keys();
        if let Some(focused) = host::focused_view() {
            let key = self.panes.key(focused);
            if live.contains(&key) {
                return Some(key);
            }
        }
        if let Some(view) = self.active_view {
            let key = self.panes.key(view);
            if live.contains(&key) {
                return Some(key);
            }
        }
        live.into_iter().next()
    }

    /// Pane key to use for `sync_keys`: focused view if ours, else `active_view`,
    /// else any live pane.
    fn focused_pane_key(&self) -> Option<String> {
        if let Some(focused) = host::focused_view()
            && self.panes.get(focused).is_some()
        {
            return Some(self.panes.key(focused));
        }
        if let Some(view) = self.active_view
            && self.panes.get(view).is_some()
        {
            return Some(self.panes.key(view));
        }
        self.panes.live_keys().into_iter().next()
    }

    fn pane_repo(&self, key: &str) -> Option<&RepoData> {
        let main = self.panes.by_key(key)?.place.as_ref()?.main.as_str();
        self.repos.get(main)
    }

    /// Sync the workspace's repo (for `@task:` mentions) and every currently
    /// on-screen pane's `place` (off-screen panes keep their own workspace's
    /// place and open issue untouched).
    fn sync_places(&mut self) {
        self.sync_workspace_place();
        let live: Vec<String> = self.panes.live_keys();
        for key in live {
            self.sync_pane_place(&key);
        }
        self.prune_repos();
        self.sync_watches();
        self.offer_mentions();
    }

    /// Sync only `workspace_place` (for `@task:` mentions) without touching
    /// panes — used on `ActiveThreadChanged` in workspace layouts, where
    /// `workspace_folder()` switches before `ViewsChanged` unmounts the old
    /// workspace's panes.
    fn sync_workspace_place(&mut self) {
        let ws = workspace_folder().map(|cwd| store::locate(&cwd));
        let ws_changed = ws != self.workspace_place;
        self.workspace_place = ws.clone();
        if let Some(place) = &ws
            && (ws_changed || !self.repos.contains_key(&place.main))
        {
            let main = place.main.clone();
            self.repos.entry(main.clone()).or_default();
            self.reload_repo(&main);
        }
    }

    /// Update one pane's `place` from its `pinned` project or the workspace's
    /// folder, loading its repo if needed. Returns `true` if the pane's place
    /// changed or a repository was freshly registered.
    fn sync_pane_place(&mut self, key: &str) -> bool {
        let Some(pane) = self.panes.by_key_mut(key) else { return false };
        pane.place_synced = true;
        let cwd = pane_folder(pane.project.as_deref(), pane.pinned.as_deref(), workspace_folder);
        let place = cwd.map(|cwd| store::locate(&cwd));
        let mut changed = false;
        if place != pane.place {
            // The first time (after loading) keeps the issue a reload restored.
            if pane.place.is_some() {
                pane.open = None;
            }
            pane.place = place.clone();
            pane.editing = false;
            pane.selected = 0;
            changed = true;
        }
        if let Some(place) = place {
            let main = place.main;
            let fresh = !self.repos.contains_key(&main);
            self.repos.entry(main.clone()).or_default();
            if fresh {
                self.reload_repo(&main);
                changed = true;
            }
        }
        changed
    }

    /// Drop cached repos no longer referenced by the workspace or any kept pane.
    fn prune_repos(&mut self) {
        let mut keep: BTreeSet<String> = BTreeSet::new();
        if let Some(place) = &self.workspace_place {
            keep.insert(place.main.clone());
        }
        for pane in self.panes.values().chain(self.remote_panes.values().map(|rp| &rp.ui)) {
            if let Some(place) = &pane.place {
                keep.insert(place.main.clone());
            }
        }
        self.repos.retain(|main, _| keep.contains(main));
    }

    /// Watch `.tasks/` for the workspace and every kept pane's repo.
    fn sync_watches(&mut self) {
        let mut want: BTreeSet<String> = BTreeSet::new();
        if let Some(place) = &self.workspace_place {
            want.insert(main_place(&place.main).tasks());
        }
        for pane in self.panes.values().chain(self.remote_panes.values().map(|rp| &rp.ui)) {
            if let Some(place) = &pane.place {
                want.insert(main_place(&place.main).tasks());
            }
        }
        if want != self.watched {
            for path in self.watched.difference(&want) {
                let _ = host::watch(path, false);
            }
            // Watch the checkout's .tasks even before it exists: `init` makes it.
            for path in want.difference(&self.watched) {
                let _ = host::watch(path, true);
            }
            self.watched = want;
        }
    }

    /// Read one repository's issues again, in the worker when we may read files
    /// (it lists `.tasks/` and reads what changed, off the main thread; see
    /// `scan`), else here.
    fn reload_repo(&mut self, main: &str) {
        if main.is_empty() {
            return;
        }
        let tasks_dir = main_place(main).tasks();
        if host::capability("read-files") == CapabilityState::Allowed {
            let now = host::now();
            let repo = self.repos.entry(main.to_owned()).or_default();
            if let Some((posted, _)) = repo.scanning
                && now.saturating_sub(posted) < SCAN_LOST_SECS
            {
                repo.rescan = true;
                return;
            }
            if worker::post(scan::WORKER, &scan::request(&tasks_dir)).is_ok() {
                repo.scanning = Some((now, repo.reloads));
                // Its worker may be stopped (the plugin turned off) with no
                // answer: then this posts again.
                host::set_timer(
                    u32::try_from(SCAN_LOST_SECS * 1000).unwrap_or(u32::MAX),
                    "scan-lost",
                );
                return;
            }
        }
        self.reload_repo_now(main);
    }

    /// Reload all currently tracked repositories (via worker when allowed).
    fn reload_all_repos(&mut self) {
        let mains: Vec<String> = self.repos.keys().cloned().collect();
        for main in mains {
            self.reload_repo(&main);
        }
    }

    /// The worker's scan is back: show what it found in its repository.
    fn scanned(&mut self, message: &str) {
        let Some(scan) = scan::Scan::parse(message) else {
            host::log("[tasks] the scan worker's answer made no sense");
            let mains: Vec<String> = self
                .repos
                .iter()
                .filter(|(_, r)| r.scanning.is_some())
                .map(|(m, _)| m.clone())
                .collect();
            for main in mains {
                if let Some(repo) = self.repos.get_mut(&main) {
                    repo.scanning = None;
                    repo.rescan = false;
                }
                self.reload_repo_now(&main);
            }
            return;
        };
        let Some(main) =
            self.repos.keys().find(|main| main_place(main).tasks() == scan.dir).cloned()
        else {
            return;
        };
        let Some(repo) = self.repos.get_mut(&main) else { return };
        let Some((_, reloads)) = repo.scanning.take() else { return };
        let rescan = std::mem::take(&mut repo.rescan);
        if reloads == repo.reloads {
            repo.blocked = None;
            repo.has_tracker = scan.error.is_none();
            let (issues, errors) = scan.load();
            self.loaded(&main, issues, errors);
        }
        if rescan {
            self.reload_repo(&main);
        }
    }

    /// Read one repository's issues again, here and now.
    fn reload_repo_now(&mut self, main: &str) {
        if main.is_empty() {
            return;
        }
        let shown = main_place(main);
        let repo = self.repos.entry(main.to_owned()).or_default();
        repo.reloads += 1;
        // Also how we learn that file access isn't allowed (yet).
        match host::read_folder(&shown.tasks()) {
            Err(err) if host::capability("read-files") != CapabilityState::Allowed => {
                repo.blocked = Some(err);
                repo.issues.clear();
                self.offer_mentions();
                return;
            }
            result => {
                repo.blocked = None;
                repo.has_tracker = result.is_ok();
            }
        }
        let (issues, errors) = store::load_all(&shown.tasks());
        self.loaded(main, issues, errors);
    }

    /// Store the issues read from `main` and keep each pane's selection on the
    /// same issue, wherever it moved to.
    fn loaded(&mut self, main: &str, issues: Vec<Issue>, errors: Vec<String>) {
        // Remember which issue each pane viewing `main` had selected.
        let selected_ids: Vec<(String, String)> = {
            let Some(repo) = self.repos.get(main) else { return };
            self.panes
                .iter_slots()
                .filter(|(_, p)| p.place.as_ref().is_some_and(|pl| pl.main == main))
                .filter_map(|(slot, p)| {
                    let id = p.visible(repo).get(p.selected)?.id.clone();
                    Some((slot.to_owned(), id))
                })
                .collect()
        };
        let shown = main_place(main);
        let claims = store::load_claims(&shown);
        if let Some(repo) = self.repos.get_mut(main) {
            repo.issues = issues;
            repo.errors = errors;
            repo.claims = claims;
        }
        if let Some(repo) = self.repos.get(main) {
            for (slot, id) in selected_ids {
                if let Some(pane) = self.panes.by_slot_mut(&slot)
                    && let Some(ix) = pane.visible(repo).iter().position(|i| i.id == id)
                {
                    pane.selected = ix;
                }
            }
        }
        self.sync_watches();
        self.offer_mentions();
    }

    /// Offer the active repository's issues to `@`-mention in the composer:
    /// open ones first (by priority), then closed ones, most recently updated
    /// first. A mention sends Claude the issue.
    fn offer_mentions(&self) {
        let onscreen_place =
            self.active_pane_key().and_then(|k| self.panes.by_key(&k)?.place.as_ref());
        let place = self
            .workspace_place
            .as_ref()
            .filter(|p| self.repos.get(&p.main).is_some_and(|r| r.has_tracker))
            .or(onscreen_place)
            .or(self.workspace_place.as_ref());
        let items = place
            .and_then(|p| self.repos.get(&p.main))
            .map(|repo| {
                let mut issues: Vec<(&Issue, Status)> =
                    repo.issues.iter().map(|i| (i, repo.status_of(i))).collect();
                issues.sort_by_key(|(i, status)| {
                    (
                        status.closed(),
                        store::priority_rank(i.priority),
                        std::cmp::Reverse(i.updated),
                    )
                });
                issues
                    .into_iter()
                    .map(|(issue, status)| Mentionable {
                        token: issue.id.clone(),
                        title: issue.title.clone(),
                        detail: format!(
                            "{} · {} · {}",
                            issue.id,
                            status.title(),
                            store::priority_title(issue.priority)
                        ),
                        label: chip_label(issue),
                        icon: status_icon(status).into(),
                        context: mention_context(issue, status),
                    })
                    .collect()
            })
            .unwrap_or_default();
        // The checkout shown, and the one the active thread is in.
        let mut folders: Vec<String> =
            place.iter().flat_map(|p| [p.main.clone(), p.checkout.clone()]).collect();
        folders.dedup();
        host::set_mentionables(&MentionSource {
            plugin: String::new(),
            kind: MENTION_KIND.into(),
            name: "Tasks".into(),
            icon: "check".into(),
            folders,
            open_method: "open".into(),
            items,
        });
    }

    /// Sync mounted views with `Panes`, clear transient UI on panes that went
    /// off-screen, and focus the filter when a brand-new Tasks pane appears
    /// (not when it came with launch or returned with its workspace).
    fn views_changed(&mut self) {
        let views = host::views();
        let _ = self.panes.sync_views(&views, ID);
        let live: BTreeSet<String> = self.panes.live_keys().into_iter().collect();
        // Close transient menus on off-screen slots without disturbing LRU
        // order or clearing `filter_synced` (host Inputs preserves `"filter:pane-N"`).
        for (slot, pane) in self.panes.iter_slots_mut() {
            if !live.contains(slot) {
                pane.project_menu = false;
                pane.sort_menu = false;
            }
        }
        let now: BTreeMap<String, String> = views
            .iter()
            .filter(|v| v.plugin == ID)
            .map(|v| (self.panes.key(v.id), v.reference.clone()))
            .collect();
        let appeared: Vec<String> = match &self.known_views {
            Some(before) => now.keys().filter(|k| !before.contains_key(*k)).cloned().collect(),
            None => Vec::new(),
        };
        let mut known = self.known_views.take().unwrap_or_default();
        let offscreen = host::offscreen();
        known.retain(|_, reference| offscreen.contains(reference));
        known.extend(now.clone());
        self.known_views = Some(known);

        // Apply any queued `open <id>` to a newly appeared or revealed pane.
        let open_target = appeared.first().or_else(|| now.keys().next()).cloned();
        if let Some(target) = open_target
            && let Some(id) = self.pending_open.take()
        {
            if let Some(view) = self.panes.view_for_key(&target) {
                self.ensure_pane(view);
            }
            self.sync_pane_place(&target);
            self.open_issue(&target, id);
        } else {
            for key in &appeared {
                let open_is_none = self.panes.by_key(key).is_none_or(|p| p.open.is_none());
                if open_is_none {
                    focus_filter_soon(key);
                }
            }
        }

        self.sync_places();
        self.sync_keys();
    }

    /// Ensure a `RemotePane` exists for `view_id`, marking it most-recently-used
    /// and evicting the least-recently-used entry if past `MAX_REMOTE_PANES`.
    /// Returns `true` if an old entry was evicted (callers should prune repos & watches).
    fn touch_remote_pane(&mut self, view_id: u64) -> bool {
        self.remote_touch = self.remote_touch.saturating_add(1);
        let touch = self.remote_touch;
        if let Some(rp) = self.remote_panes.get_mut(&view_id) {
            rp.last_used = touch;
            return false;
        }
        let mut evicted = false;
        while self.remote_panes.len() >= MAX_REMOTE_PANES {
            let Some(lru_id) =
                self.remote_panes.iter().min_by_key(|(_, rp)| rp.last_used).map(|(&id, _)| id)
            else {
                break;
            };
            self.remote_panes.remove(&lru_id);
            evicted = true;
        }
        self.remote_panes.insert(view_id, RemotePane::new(touch));
        evicted
    }

    /// Sync a remote phone/tablet view's repository from its explicit
    /// `project` or `pinned` selection (never falling back to the desktop's
    /// `workspace_folder`), loading its repo if needed.
    fn sync_remote_place(&mut self, view_id: u64) -> bool {
        let cwd = {
            let Some(rp) = self.remote_panes.get_mut(&view_id) else { return false };
            rp.ui.place_synced = true;
            remote_pane_folder(rp.ui.project.as_deref(), rp.ui.pinned.as_deref())
        };
        let place = cwd.map(|cwd| store::locate(&cwd));
        let mut changed = false;
        if let Some(rp) = self.remote_panes.get_mut(&view_id)
            && place != rp.ui.place
        {
            if rp.ui.place.is_some() {
                rp.reset_for_place_change();
            } else {
                rp.ui.editing = false;
                rp.ui.selected = 0;
            }
            rp.ui.place = place.clone();
            changed = true;
        }
        if let Some(place) = place {
            let main = place.main;
            let fresh = !self.repos.contains_key(&main);
            self.repos.entry(main.clone()).or_default();
            if fresh {
                self.reload_repo(&main);
                changed = true;
            }
        }
        changed
    }

    /// Render a remote phone or tablet view (`FormFactor::Phone | FormFactor::Tablet`).
    fn render_phone(&mut self, view: &ViewInfo) -> El {
        let evicted = self.touch_remote_pane(view.id);
        let needs_sync = {
            let Some(rp) = self.remote_panes.get_mut(&view.id) else { return div() };
            if rp.ui.project != view.project {
                // Only clear `open` when switching away from an already-synced project
                // (never on initial hydration after a hot-reload or eviction).
                if rp.ui.place_synced {
                    rp.reset_for_place_change();
                }
                rp.ui.project.clone_from(&view.project);
                rp.ui.place_synced = false;
            }
            !rp.ui.place_synced
        };
        let place_changed = needs_sync && self.sync_remote_place(view.id);
        if evicted || place_changed {
            self.prune_repos();
            self.sync_watches();
        }
        let Some(rp) = self.remote_panes.get(&view.id) else { return div() };
        let has_place = rp.ui.place.is_some();
        let repo = rp.ui.place.as_ref().and_then(|p| self.repos.get(&p.main));
        if repo.is_some_and(|r| r.blocked.is_none() && !r.has_tracker && r.scanning.is_some()) {
            return phone::loading_view();
        }
        let Some(repo) = repo.filter(|r| r.blocked.is_none() && r.has_tracker) else {
            return phone::empty_view(has_place, repo, rp.ui.notice.as_deref());
        };
        if rp.creating {
            return phone::new_issue_view(view.id, &rp.new_title, rp.ui.notice.as_deref());
        }
        match rp.ui.open.as_deref() {
            Some(id) => {
                phone::detail_view(view.id, &rp.ui, repo, id, rp.picker, view.thread.is_some())
            }
            None => {
                phone::list_view(view.id, &rp.ui, repo, rp.open_limit, rp.closed_limit, rp.picker)
            }
        }
    }

    /// Ensure a remote pane exists for `view_id`, seeding its project if not set yet.
    fn prepare_phone_pane(&mut self, view_id: u64, project: Option<&str>) {
        let evicted = self.touch_remote_pane(view_id);
        if let Some(rp) = self.remote_panes.get_mut(&view_id)
            && rp.ui.project.is_none()
            && project.is_some()
        {
            rp.ui.project = project.map(str::to_owned);
            rp.ui.place_synced = false;
        }
        if evicted {
            self.prune_repos();
            self.sync_watches();
        }
    }

    /// Ensure `view_id`'s repository is synced and return its resolved `Place`.
    /// Returns `None` if no project folder is available (never an empty path).
    fn ensure_remote_place(&mut self, view_id: u64) -> Option<Place> {
        let needs_sync = self.remote_panes.get(&view_id).is_some_and(|rp| !rp.ui.place_synced);
        if needs_sync && self.sync_remote_place(view_id) {
            self.prune_repos();
            self.sync_watches();
        }
        self.remote_panes
            .get(&view_id)
            .and_then(|rp| rp.ui.place.as_ref())
            .filter(|p| !p.main.is_empty())
            .map(|p| main_place(&p.main))
    }

    fn phone_load_issue(&self, place: &Place, id: &str) -> Option<Issue> {
        self.repos
            .get(&place.main)
            .and_then(|r| r.issue(id))
            .cloned()
            .or_else(|| store::load(&place.tasks(), id).ok())
    }

    /// Record the result of a phone write and reload its repo immediately.
    /// Capability refusals from phone origins already emit a native banner on the phone
    /// (`src/processes/grants.rs`), so we omit duplicating that long text in `pane.notice`.
    fn phone_act(&mut self, view_id: u64, result: Result<(), String>) {
        let main = self
            .remote_panes
            .get(&view_id)
            .and_then(|rp| rp.ui.place.as_ref().map(|pl| pl.main.clone()));
        if let Some(rp) = self.remote_panes.get_mut(&view_id) {
            rp.ui.notice = match result {
                Ok(()) => None,
                Err(err) if err.contains("allowed on the Mac first") => None,
                Err(err) => Some(err),
            };
        }
        if let Some(main) = main {
            self.reload_repo_now(&main);
        }
    }

    fn phone_update(&mut self, view_id: u64, id: &str, f: impl FnOnce(&mut Issue)) -> bool {
        self.phone_update_with_unclaim(view_id, id, false, f)
    }

    fn phone_update_with_unclaim(
        &mut self,
        view_id: u64,
        id: &str,
        unclaim_after: bool,
        f: impl FnOnce(&mut Issue),
    ) -> bool {
        let Some(shown) = self.ensure_remote_place(view_id) else { return false };
        let dir = shown.tasks();
        let result = store::load(&dir, id).and_then(|mut issue| {
            f(&mut issue);
            issue.updated = host::now();
            store::save(&dir, &issue)?;
            if unclaim_after || issue.status.closed() {
                cli::unclaim(&shown, id)?;
            }
            Ok(())
        });
        let ok = result.is_ok();
        self.phone_act(view_id, result);
        ok
    }

    fn phone_create(&mut self, view_id: u64) {
        let Some((title, desc)) = self
            .remote_panes
            .get(&view_id)
            .map(|rp| (rp.new_title.trim().to_owned(), rp.new_desc.trim().to_owned()))
        else {
            return;
        };
        if title.is_empty() {
            if let Some(rp) = self.remote_panes.get_mut(&view_id) {
                rp.ui.notice = Some("Enter a title before creating the issue.".into());
            }
            return;
        }
        let Some(shown) = self.ensure_remote_place(view_id) else {
            if let Some(rp) = self.remote_panes.get_mut(&view_id) {
                rp.ui.notice = Some("No project selected for this view.".into());
            }
            return;
        };
        let dir = shown.tasks();
        let mut issue = Issue::new(store::new_id(&dir), title);
        issue.description = desc;
        let id = issue.id.clone();
        let result = store::save(&dir, &issue);
        if result.is_ok() {
            if let Some(rp) = self.remote_panes.get_mut(&view_id) {
                rp.creating = false;
                rp.new_title.clear();
                rp.new_desc.clear();
                rp.picker = None;
                rp.ui.editing = false;
                rp.ui.open = Some(id);
            }
            set_phone_input_text(&phone::phone_new_title_id(view_id), "");
            set_phone_input_text(&phone::phone_new_desc_id(view_id), "");
        }
        self.phone_act(view_id, result);
    }

    fn phone_post_comment(&mut self, view_id: u64, id: &str) {
        let Some(text) = self.remote_panes.get(&view_id).map(|rp| rp.ui.comment.trim().to_owned())
        else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let Some(place) = self.ensure_remote_place(view_id) else { return };
        let (by, thread) = who::sign(&place, None);
        if self.phone_update(view_id, id, |issue| {
            issue.comments.push(Comment { at: host::now(), by, thread, text, files: Vec::new() })
        }) {
            if let Some(rp) = self.remote_panes.get_mut(&view_id) {
                rp.ui.comment.clear();
            }
            set_phone_input_text(&phone::phone_comment_id(view_id), "");
        }
    }

    fn phone_start_thread(&mut self, view_id: u64, id: &str) {
        let Some(place) = self.ensure_remote_place(view_id) else { return };
        let Some(issue) = self.phone_load_issue(&place, id) else { return };
        let (prompt, options) = issue_thread_request(&issue);
        let thread = match host::start_thread_with(&place.main, &prompt, &options) {
            Ok(thread) => thread,
            Err(err) => return self.phone_act(view_id, Err(err)),
        };
        let mut issue = issue;
        let result = cli::claim(&place, &mut issue, &thread);
        host::open(&Ref::thread(thread).to_string(), Placement::Auto);
        self.phone_act(view_id, result);
    }

    fn phone_begin_edit(&mut self, view_id: u64, open: &str) {
        if open.is_empty() {
            return;
        }
        let Some(place) = self.ensure_remote_place(view_id) else { return };
        let Some(issue) = self.phone_load_issue(&place, open) else { return };
        let title = issue.title;
        let desc = issue.description;
        if let Some(rp) = self.remote_panes.get_mut(&view_id) {
            rp.ui.edit_title.clone_from(&title);
            rp.ui.edit_desc.clone_from(&desc);
            rp.ui.editing = true;
            rp.picker = None;
            rp.ui.notice = None;
        }
        set_phone_input_text(&phone::phone_edit_title_id(view_id), &title);
        set_phone_input_text(&phone::phone_edit_desc_id(view_id), &desc);
    }

    fn phone_save_edit(&mut self, view_id: u64, open: &str) {
        let Some((title, desc)) = self
            .remote_panes
            .get(&view_id)
            .map(|rp| (rp.ui.edit_title.trim().to_owned(), rp.ui.edit_desc.trim().to_owned()))
        else {
            return;
        };
        if open.is_empty() {
            return;
        }
        let saved = self.phone_update(view_id, open, |i| {
            if !title.is_empty() {
                i.title = title;
            }
            i.description = desc;
        });
        if saved && let Some(rp) = self.remote_panes.get_mut(&view_id) {
            rp.ui.editing = false;
        }
    }

    fn phone_set_status(&mut self, view_id: u64, open: &str, arg: &str) {
        if let Some(rp) = self.remote_panes.get_mut(&view_id) {
            rp.picker = None;
        }
        if let Some(status) = Status::parse(arg)
            && !open.is_empty()
        {
            self.phone_update_with_unclaim(view_id, open, status != Status::InProgress, |i| {
                i.status = status;
            });
        }
    }

    fn phone_claim(&mut self, view_id: u64, target: &str, thread: Option<&str>) {
        let Some(tid) = thread else { return };
        if target.is_empty() {
            return;
        }
        let Some(shown) = self.ensure_remote_place(view_id) else { return };
        let Some(mut issue) = self.phone_load_issue(&shown, target) else { return };
        let result = cli::claim(&shown, &mut issue, tid);
        self.phone_act(view_id, result);
    }

    fn phone_unclaim(&mut self, view_id: u64, target: &str) {
        if target.is_empty() {
            return;
        }
        let Some(shown) = self.ensure_remote_place(view_id) else { return };
        let result = cli::unclaim(&shown, target);
        self.phone_act(view_id, result);
    }

    /// Handle pure local UI state actions on a phone/tablet pane. Returns `true`
    /// if handled.
    fn handle_phone_ui_action(&mut self, view_id: u64, verb: &str, arg: &str) -> bool {
        let Some(rp) = self.remote_panes.get_mut(&view_id) else { return false };
        match verb {
            "new-open" => {
                rp.creating = true;
                rp.picker = None;
                rp.ui.notice = None;
            }
            "new-cancel" => {
                rp.creating = false;
                rp.ui.notice = None;
            }
            "clear-filter" => {
                rp.ui.filter.clear();
                set_phone_input_text(&phone::phone_filter_id(view_id), "");
            }
            "open" if !arg.is_empty() => {
                rp.ui.open = Some(arg.to_owned());
                rp.ui.editing = false;
                rp.ui.notice = None;
                rp.ui.comment.clear();
                rp.creating = false;
                rp.picker = None;
                set_phone_input_text(&phone::phone_comment_id(view_id), "");
            }
            "back" => {
                rp.ui.open = None;
                rp.ui.editing = false;
                rp.ui.notice = None;
                rp.picker = None;
            }
            "toggle-closed" => {
                rp.ui.show_closed = !rp.ui.show_closed;
                rp.picker = None;
                if !rp.ui.show_closed {
                    rp.closed_limit = phone::CLOSED_PAGE;
                }
            }
            "more-open" => rp.open_limit = rp.open_limit.saturating_add(phone::OPEN_PAGE),
            "more-closed" => rp.closed_limit = rp.closed_limit.saturating_add(phone::CLOSED_PAGE),
            "picker" => {
                let target = match arg {
                    "sort" => Some(phone::PhonePicker::Sort),
                    "status" => Some(phone::PhonePicker::Status),
                    "priority" => Some(phone::PhonePicker::Priority),
                    "size" => Some(phone::PhonePicker::Size),
                    _ => None,
                };
                rp.picker = if rp.picker == target { None } else { target };
            }
            "picker-close" => rp.picker = None,
            "sort" => {
                if let Some(sort) = Sort::parse(arg) {
                    rp.ui.sort = sort;
                }
                rp.picker = None;
            }
            "cancel-edit" => {
                rp.ui.editing = false;
                rp.ui.notice = None;
            }
            _ => return false,
        }
        true
    }

    /// Handle actions from a phone or tablet view without touching desktop focus,
    /// timers, or keybindings.
    fn handle_phone_action(
        &mut self,
        view_id: u64,
        project: Option<&str>,
        thread: Option<&str>,
        action: &str,
    ) {
        self.prepare_phone_pane(view_id, project);
        let (verb, arg) = action.split_once(':').unwrap_or((action, ""));
        if self.handle_phone_ui_action(view_id, verb, arg) {
            return;
        }
        let open =
            self.remote_panes.get(&view_id).and_then(|rp| rp.ui.open.clone()).unwrap_or_default();
        let target = if arg.is_empty() { open.as_str() } else { arg };
        match verb {
            "init" => {
                if let Some(shown) = self.ensure_remote_place(view_id) {
                    let result = store::init(&shown);
                    self.phone_act(view_id, result);
                }
            }
            "new-create" => self.phone_create(view_id),
            "edit" => self.phone_begin_edit(view_id, &open),
            "save" => self.phone_save_edit(view_id, &open),
            "status" => self.phone_set_status(view_id, &open, arg),
            "priority" => {
                if let Some(rp) = self.remote_panes.get_mut(&view_id) {
                    rp.picker = None;
                }
                if let Ok(p) = arg.parse::<u8>()
                    && !open.is_empty()
                {
                    self.phone_update(view_id, &open, |i| i.priority = p.min(4));
                }
            }
            "size" => {
                if let Some(rp) = self.remote_panes.get_mut(&view_id) {
                    rp.picker = None;
                }
                if let Ok(z) = arg.parse::<u8>()
                    && !open.is_empty()
                {
                    self.phone_update(view_id, &open, |i| i.size = z.min(5));
                }
            }
            "done" => {
                if let Some(rp) = self.remote_panes.get_mut(&view_id) {
                    rp.picker = None;
                }
                if !target.is_empty() {
                    self.phone_update(view_id, target, |i| i.status = Status::Done);
                }
            }
            "comment" if !target.is_empty() => self.phone_post_comment(view_id, target),
            "start" if !target.is_empty() => self.phone_start_thread(view_id, target),
            "claim" => self.phone_claim(view_id, target, thread),
            "unclaim" => self.phone_unclaim(view_id, target),
            "thread" if !arg.is_empty() => {
                host::open(&Ref::thread(arg).to_string(), Placement::Auto);
            }
            "restore-thread" if !arg.is_empty() => {
                host::unarchive_thread(arg);
                host::open(&Ref::thread(arg).to_string(), Placement::Auto);
            }
            _ => {}
        }
    }

    fn handle_phone_command(&mut self, view: &ViewInfo, cmd: &str) {
        self.prepare_phone_pane(view.id, view.project.as_deref());
        match cmd {
            "new" => {
                if let Some(rp) = self.remote_panes.get_mut(&view.id) {
                    rp.creating = true;
                    rp.picker = None;
                    rp.ui.notice = None;
                }
            }
            "refresh" => {
                if let Some(place) = self.ensure_remote_place(view.id) {
                    self.reload_repo(&place.main);
                }
            }
            "toggle-closed" => {
                self.handle_phone_action(
                    view.id,
                    view.project.as_deref(),
                    view.thread.as_deref(),
                    "toggle-closed",
                );
            }
            _ => {}
        }
    }

    fn handle_phone_input_changed(&mut self, view: &ViewInfo, state: &InputState) {
        self.prepare_phone_pane(view.id, view.project.as_deref());
        let Some(rp) = self.remote_panes.get_mut(&view.id) else { return };
        if state.id == phone::phone_filter_id(view.id) {
            rp.ui.filter.clone_from(&state.text);
        } else if state.id == phone::phone_new_title_id(view.id) {
            rp.new_title.clone_from(&state.text);
            rp.ui.notice = None;
        } else if state.id == phone::phone_new_desc_id(view.id) {
            rp.new_desc.clone_from(&state.text);
        } else if state.id == phone::phone_comment_id(view.id) {
            rp.ui.comment.clone_from(&state.text);
        } else if state.id == phone::phone_edit_title_id(view.id) {
            rp.ui.edit_title.clone_from(&state.text);
        } else if state.id == phone::phone_edit_desc_id(view.id) {
            rp.ui.edit_desc.clone_from(&state.text);
        }
    }

    fn handle_phone_input_submit(&mut self, view: &ViewInfo, state: &InputState) {
        self.handle_phone_input_changed(view, state);
        if state.id == phone::phone_new_title_id(view.id) {
            self.phone_create(view.id);
        } else if state.id == phone::phone_comment_id(view.id) {
            let open = self.remote_panes.get(&view.id).and_then(|rp| rp.ui.open.clone());
            if let Some(id) = open {
                self.phone_post_comment(view.id, &id);
            }
        }
    }

    /// After the user changed an issue: read its repo again now, so what they
    /// did shows at once (a new issue opens, say).
    fn act(&mut self, key: &str, result: Result<(), String>) {
        let main = self.panes.by_key(key).and_then(|p| p.place.as_ref().map(|pl| pl.main.clone()));
        if let Some(pane) = self.panes.by_key_mut(key) {
            pane.notice = result.err();
        }
        if let Some(main) = main {
            self.reload_repo_now(&main);
        }
    }

    fn create(&mut self, key: &str) {
        let Some(pane) = self.panes.by_key_mut(key) else { return };
        let title = pane.filter.trim().to_owned();
        if title.is_empty() {
            pane.notice = Some("Type a title in the box, then ⌘⏎ to create it.".into());
            host::focus_input(&filter_id(key));
            return;
        }
        let dir = pane.shown().tasks();
        let issue = Issue::new(store::new_id(&dir), title);
        let id = issue.id.clone();
        let result = store::save(&dir, &issue);
        if result.is_ok() {
            pane.filter.clear();
            pane.filter_synced = Some((key.to_owned(), String::new()));
            host::set_input_text(&filter_id(key), "");
            pane.open = Some(id);
        }
        self.act(key, result);
    }

    fn update(&mut self, key: &str, id: &str, f: impl FnOnce(&mut Issue)) {
        let Some(shown) = self.panes.by_key(key).map(PaneUi::shown) else { return };
        let dir = shown.tasks();
        let result = store::load(&dir, id).and_then(|mut issue| {
            f(&mut issue);
            issue.updated = host::now();
            store::save(&dir, &issue)?;
            if issue.status.closed() {
                cli::unclaim(&shown, id)?;
            }
            Ok(())
        });
        self.act(key, result);
    }

    fn post_comment(&mut self, key: &str, id: &str, screenshot: bool) {
        let Some(pane) = self.panes.by_key_mut(key) else { return };
        let text = pane.comment.trim().to_owned();
        if text.is_empty() && !screenshot {
            return;
        }
        let place = pane.shown();
        let (by, thread) = who::sign(&place, None);
        let files = match cli::attach(&place, &place.checkout, id, screenshot, &[]) {
            Ok(files) => files,
            Err(err) => {
                pane.notice = Some(err);
                return;
            }
        };
        pane.comment.clear();
        host::set_input_text(&comment_id(key), "");
        self.update(key, id, |issue| {
            issue.comments.push(Comment { at: host::now(), by, thread, text, files })
        });
    }

    /// Start a thread on the issue, claimed for it, and show it.
    fn start(&mut self, key: &str, id: &str) {
        let Some(issue) = self.pane_repo(key).and_then(|r| r.issue(id)).cloned() else { return };
        let Some(place) = self.panes.by_key(key).map(PaneUi::shown) else { return };
        let (prompt, options) = issue_thread_request(&issue);
        let thread = match host::start_thread_with(&place.main, &prompt, &options) {
            Ok(thread) => thread,
            Err(err) => return self.act(key, Err(err)),
        };
        let mut issue = issue;
        let result = cli::claim(&place, &mut issue, &thread);
        host::open(&Ref::thread(thread).to_string(), Placement::Auto);
        self.act(key, result);
    }

    // ---- Rendering --------------------------------------------------------------------

    fn list_view(&mut self, key: &str) -> El {
        let main = self
            .panes
            .by_key(key)
            .and_then(|p| p.place.as_ref().map(|pl| pl.main.clone()))
            .unwrap_or_default();
        let count = self
            .panes
            .by_key(key)
            .zip(self.repos.get(&main))
            .map_or(0, |(pane, repo)| pane.visible(repo).len());
        if let Some(pane) = self.panes.by_key_mut(key) {
            pane.selected = pane.selected.min(count.saturating_sub(1));
        }
        let Some(pane) = self.panes.by_key(key) else { return div() };
        let Some(repo) = self.repos.get(&main) else { return div() };
        let rows = pane.visible(repo);
        let mut body = div().id(rows_id(key)).flex_col().scroll_y().flex_1().min_h_0().pb(8.);
        let mut last: Option<Status> = None;
        for (ix, issue) in rows.iter().enumerate() {
            let status = repo.status_of(issue);
            if last != Some(status) {
                let count = rows.iter().filter(|i| repo.status_of(i) == status).count();
                body = body.child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(6.)
                        .px(12.)
                        .pt(10.)
                        .pb(4.)
                        .child(status_dot(status))
                        .child(text(status.title()).text_xs().semibold().text_color("text-muted"))
                        .child(text(count.to_string()).text_xs().text_color("text-faint")),
                );
                last = Some(status);
            }
            body = body.child(row_el(repo, issue, ix == pane.selected));
        }
        if rows.is_empty() {
            let hint = if repo.issues.is_empty() {
                "No issues yet. Type a title above and press ⌘⏎."
            } else {
                "Nothing matches."
            };
            body = body.child(text(hint).text_sm().text_color("text-faint").p(16.));
        }
        div()
            .flex_col()
            .size_full()
            .child(self.toolbar(key, pane))
            .child(body)
            .child(self.footer(pane, repo))
    }

    fn toolbar(&self, key: &str, pane: &PaneUi) -> El {
        div()
            .flex_row()
            .items_center()
            .gap(6.)
            .p(8.)
            .border_b(1.)
            .border_color("border")
            .child(
                div().flex_1().min_w_0().child(
                    text_input(filter_id(key), "Filter, or type a title and ⌘⏎ to create")
                        .intercept(&[
                            "up",
                            "down",
                            "pageup",
                            "pagedown",
                            "enter",
                            "cmd-enter",
                            "escape",
                        ])
                        .max_lines(1),
                ),
            )
            .child(self.project_control(key, pane))
            .child(self.sort_control(key, pane))
            .child(icon_button("plus").tooltip("New issue (⌘⏎)").on_click("create"))
            .child(
                icon_button(if pane.show_closed { "archive" } else { "unarchive" })
                    .tooltip(if pane.show_closed {
                        "Hide done and canceled"
                    } else {
                        "Show done and canceled"
                    })
                    .on_click("toggle-closed"),
            )
    }

    /// "Priority ▾": what the list is sorted by, opening a menu to change it.
    fn sort_control(&self, key: &str, pane: &PaneUi) -> El {
        let trigger = div()
            .flex_row()
            .items_center()
            .gap(4.)
            .px(8.)
            .py(3.)
            .rounded(6.)
            .text_xs()
            .text_color("text-muted")
            .cursor_pointer()
            .hover(|h| h.bg("surface-hover").text_color("text"))
            .when(pane.sort_menu, |d| d.bg("surface-hover"))
            .tooltip("Sort within each status")
            .on_click("sort-menu")
            .child(text(pane.sort.title()).text_xs().flex_none())
            .child(text("▾").text_xs().text_color("text-faint"));
        let mut out = div().relative().flex_none().child(trigger);
        if pane.sort_menu {
            let mut menu = overlay(OverlayAnchor::BelowRight)
                .on_click_outside("sort-close")
                .id(sort_menu_id(key))
                .mt(4.)
                .w(180.)
                .flex_col()
                .p(4.)
                .rounded(10.)
                .bg("surface-raised")
                .border_1()
                .border_color("border-strong")
                .shadow()
                .child(text("Sort by").text_xs().text_color("text-faint").px(8.).py(4.));
            for sort in Sort::ALL {
                let on = sort == pane.sort;
                menu = menu.child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(6.)
                        .px(8.)
                        .py(5.)
                        .rounded(6.)
                        .cursor_pointer()
                        .hover(|h| h.bg("surface-hover"))
                        .on_click(format!("sort:{}", sort.key()))
                        .child(
                            text(if on { "✓" } else { "" })
                                .text_xs()
                                .text_color("accent")
                                .w(12.)
                                .flex_none(),
                        )
                        .child(text(sort.title()).text_sm().text_color(if on {
                            "text"
                        } else {
                            "text-muted"
                        })),
                );
            }
            out = out.child(menu);
        }
        out
    }

    /// "📁 halicarnassus ▾": the project shown, opening a menu to pick another.
    fn project_control(&self, key: &str, pane: &PaneUi) -> El {
        let name =
            pane.place.as_ref().map_or_else(|| "No project".to_owned(), |p| project_name(&p.main));
        // An accent folder says it's pinned: it won't follow the workspace.
        let (tooltip, folder_color) = if pane.pinned.is_some() {
            ("The project picked (it stays when you switch workspaces)", "accent")
        } else {
            ("The workspace's project", "text-faint")
        };
        let trigger = div()
            .flex_row()
            .items_center()
            .gap(4.)
            .px(8.)
            .py(3.)
            .rounded(6.)
            .min_w_0()
            .max_w(160.)
            .text_xs()
            .text_color("text-muted")
            .cursor_pointer()
            .hover(|h| h.bg("surface-hover").text_color("text"))
            .when(pane.project_menu, |d| d.bg("surface-hover"))
            .tooltip(tooltip)
            .on_click("project-menu")
            .child(icon("folder").size(12.).flex_none().text_color(folder_color))
            .child(text(name).text_xs().truncate())
            .child(text("▾").text_xs().text_color("text-faint").flex_none());
        let mut out = div().relative().flex_none().min_w_0().child(trigger);
        if pane.project_menu {
            let menu = overlay(OverlayAnchor::BelowRight)
                .on_click_outside("project-close")
                .id(project_menu_id(key))
                .mt(4.)
                .w(240.)
                .flex_col()
                .p(4.)
                .rounded(10.)
                .bg("surface-raised")
                .border_1()
                .border_color("border-strong")
                .shadow()
                .child(text("Show the tasks of").text_xs().text_color("text-faint").px(8.).py(4.));
            out = out.child(choice_rows(pane).into_iter().fold(menu, El::child));
        }
        out
    }

    /// One of `MENU_KEYS`, in a project list.
    fn menu_key(&mut self, key: &str, stroke: &str) {
        let Some(pane) = self.panes.by_key_mut(key) else { return };
        let choices = pane.choices();
        let last = choices.len().saturating_sub(1);
        match stroke {
            "up" | "k" => pane.menu_ix = pane.menu_ix.min(last).saturating_sub(1),
            "down" | "j" => pane.menu_ix = (pane.menu_ix + 1).min(last),
            "enter" => {
                if let Some(action) = choices.get(pane.menu_ix).map(Choice::action) {
                    self.action(key, &action);
                }
            }
            "escape" if pane.project_menu => pane.project_menu = false,
            _ => {}
        }
    }

    /// Show project `path`'s tasks in this pane, or (`None`) the workspace's.
    fn pin(&mut self, key: &str, path: Option<String>) {
        if let Some(pane) = self.panes.by_key_mut(key) {
            pane.pinned = path;
            pane.project_menu = false;
            pane.notice = None;
        }
        if self.sync_pane_place(key) {
            self.prune_repos();
            self.sync_watches();
            self.offer_mentions();
        }
        if let Some(pane) = self.panes.by_key_mut(key) {
            pane.reset_menu_ix();
        }
    }

    fn footer(&self, pane: &PaneUi, repo: &RepoData) -> El {
        let place = pane.place.as_ref();
        let mut out = div().flex_col().gap(4.).px(12.).py(6.).border_t(1.).border_color("border");
        if let Some(notice) = &pane.notice {
            out = out.child(text(notice.clone()).text_xs().text_color("danger"));
        }
        for e in &repo.errors {
            out = out.child(text(e.clone()).text_xs().text_color("warning"));
        }
        let mut line = div().flex_row().items_center().gap(6.);
        if let Some(place) = place {
            line = line.child(
                text(format!("{}/.tasks", place.main.rsplit('/').next().unwrap_or(&place.main)))
                    .text_xs()
                    .text_color("text-faint")
                    .tooltip(place.main.clone()),
            );
            if place.is_worktree() {
                line = line.child(
                    text("· this thread's worktree shows here once merged")
                        .text_xs()
                        .text_color("text-faint"),
                );
            }
        }
        out.child(line).child(self.list_hints())
    }

    /// The list's keys, as bound now, in a faint line.
    fn list_hints(&self) -> El {
        let first =
            |name: &str| self.keys_of(name).first().map_or_else(String::new, |k| key_label(k));
        let mut hints = vec![format!("{}{} select", first("select-prev"), first("select-next"))];
        hints.extend(
            LIST_KEYS
                .iter()
                .filter(|(name, _, _, hint)| !hint.is_empty() && !self.keys_of(name).is_empty())
                .map(|(name, _, _, hint)| format!("{} {hint}", first(name))),
        );
        text(hints.join(" · ")).text_xs().text_color("text-faint").truncate()
    }

    fn detail_view(&self, key: &str, id: &str) -> El {
        let Some(pane) = self.panes.by_key(key) else { return div() };
        let Some(repo) = self.pane_repo(key) else { return div() };
        let Some(issue) = repo.issue(id) else {
            return div()
                .p(16.)
                .flex_col()
                .gap(8.)
                .child(text(format!("{id} is gone (deleted, or not on this branch).")).text_sm())
                .child(button("Back").on_click("back"));
        };
        let status = repo.status_of(issue);
        let tasks_dir = pane.shown().tasks();
        let header = div()
            .flex_row()
            .items_center()
            .gap(8.)
            .p(8.)
            .border_b(1.)
            .border_color("border")
            .child(ghost_button("‹ All issues").on_click("back"))
            .child(text(issue.id.clone()).text_xs().mono().text_color("text-faint"))
            .child(div().flex_1())
            .child(
                ghost_button("Start in a new thread")
                    .tooltip("Opens a thread that works on this issue, claimed for it")
                    .on_click(format!("start:{}", issue.id)),
            )
            .child(icon_button("pencil").tooltip("Edit").on_click("edit"));

        // Everything above the comment box, which is `DETAIL`'s second child
        // (the `comment` key scrolls to it).
        let mut body = div().flex_col().gap(12.);
        if pane.editing {
            body = body
                .child(
                    text_input(edit_title_id(key), "Title")
                        .max_lines(2)
                        .intercept(&["escape", "cmd-enter"]),
                )
                .child(
                    text_input(edit_desc_id(key), "Description (markdown)")
                        .max_lines(16)
                        .intercept(&["escape", "cmd-enter"]),
                )
                .child(
                    div()
                        .flex_row()
                        .gap(6.)
                        .child(primary_button("Save").on_click("save"))
                        .child(button("Cancel").on_click("cancel-edit")),
                );
        } else {
            body = body.child(sel_text(issue.title.clone()).text_lg().semibold());
        }

        // Status, priority and size pickers.
        let statuses =
            Status::ALL.map(|s| pick(s.title(), s == status, format!("status:{}", s.key())));
        let priorities = [1u8, 2, 3, 4, 0]
            .map(|p| pick(store::priority_title(p), p == issue.priority, format!("priority:{p}")));
        let sizes = store::SIZES.into_iter().chain([0]).map(|z| {
            pick(store::size_title(z), z == issue.size, format!("size:{z}"))
                .tooltip(store::size_name(z))
        });
        body = body
            .child(field_row("Status", statuses))
            .child(field_row("Priority", priorities))
            .child(field_row("Size", sizes));

        let mut meta = div().flex_row().flex_wrap().items_center().gap(6.);
        for label in &issue.labels {
            meta = meta.child(chip(label));
        }
        meta = meta.child(
            text(format!(
                "Created {} · updated {}",
                cli::date(issue.created),
                cli::date(issue.updated)
            ))
            .text_xs()
            .text_color("text-faint"),
        );
        body = body.child(meta);
        if let Some(claim) = repo.claims.get(&issue.id).filter(|_| !issue.status.closed()) {
            let (summary, is_archived) = claim_summary(claim);
            let (open, action) = if is_archived {
                ("Restore", format!("restore-thread:{}", claim.thread))
            } else {
                ("Open", format!("thread:{}", claim.thread))
            };
            body = body.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .child(icon("bot").text_color("accent"))
                    .child(text(summary).text_sm())
                    .child(ghost_button(open).on_click(action))
                    .child(ghost_button("Unclaim").on_click(format!("unclaim:{}", issue.id))),
            );
        }
        body = dependencies_el(repo, body, issue);
        if !pane.editing && !issue.description.trim().is_empty() {
            body = body.child(markdown(issue.description.clone()));
        }

        body = body.child(text("Activity").text_xs().semibold().text_color("text-muted").pt(6.));
        for c in &issue.comments {
            body = body.child(comment_view(c, &tasks_dir));
        }
        let comment_box = div()
            .flex_col()
            .gap(6.)
            .child(
                text_input(comment_id(key), "Leave a comment… (⏎ to post, esc to leave)")
                    .intercept(&["escape"]),
            )
            .child(
                div()
                    .flex_row()
                    .gap(6.)
                    .child(button("Comment").on_click(format!("comment:{}", issue.id)))
                    .child(
                        ghost_button("Comment with a screenshot")
                            .tooltip("Attaches a picture of the app window as it is now")
                            .on_click(format!("screenshot:{}", issue.id)),
                    ),
            );
        let scroller = div()
            .id(detail_id(key))
            .flex_col()
            .gap(12.)
            .p(14.)
            .scroll_y()
            .flex_1()
            .min_h_0()
            .child(body)
            .child(comment_box);
        div()
            .flex_col()
            .size_full()
            .child(header)
            .child(scroller)
            .when_some(pane.notice.clone(), |el, n| {
                el.child(text(n).text_xs().text_color("danger").px(12.).py(6.))
            })
            .when(!pane.editing, |el| el.child(self.key_hints()))
    }

    /// The issue view's keys, as bound now, in a faint line at the bottom.
    fn key_hints(&self) -> El {
        let first = |name: &str| self.keys_of(name).first().map(|k| key_label(k));
        let hints: Vec<String> = DETAIL_KEYS
            .iter()
            .filter(|(_, _, _, hint)| !hint.is_empty())
            .filter_map(|(name, _, _, hint)| {
                let key = first(name)?;
                // "s/⇧S status": the -next key with its -prev partner.
                let back =
                    name.strip_suffix("-next").and_then(|stem| first(&format!("{stem}-prev")));
                Some(match back {
                    Some(back) => format!("{key}/{back} {hint}"),
                    None => format!("{key} {hint}"),
                })
            })
            .collect();
        text(format!("{} · ↑↓ scroll", hints.join(" · ")))
            .text_xs()
            .text_color("text-faint")
            .truncate()
            .px(12.)
            .py(5.)
            .border_t(1.)
            .border_color("border")
    }

    /// What one of `DETAIL_KEYS` or `LIST_KEYS` is bound to now.
    fn keys_of(&self, name: &str) -> &[String] {
        self.keys
            .as_ref()
            .and_then(|keys| keys.iter().find(|(n, _)| *n == name))
            .map_or(&[], |(_, k)| k.as_slice())
    }

    /// Read the keys (the first render after loading, or after they were
    /// rebound), and tell the host which ones the focused Tasks pane takes:
    /// the issue view's while it shows an issue (not while editing), the
    /// list's while it shows the list, `MENU_KEYS` while a project list is up.
    fn sync_keys(&mut self) {
        if self.keys.is_none() {
            let names = DETAIL_KEYS.iter().chain(&LIST_KEYS).map(|(name, ..)| *name);
            self.keys = Some(names.map(|name| (name, host::keys_for(name))).collect());
        }
        let named = |keys: &[(&'static str, &str, &[&str], &str)]| -> Vec<String> {
            keys.iter().flat_map(|(name, ..)| self.keys_of(name).iter().cloned()).collect()
        };
        let want: Vec<String> = match self.focused_pane_key() {
            Some(key) => {
                let pane = self.panes.by_key(&key);
                let repo = self.pane_repo(&key);
                match pane {
                    Some(pane) if pane.picking(repo) => {
                        MENU_KEYS.iter().map(|&k| k.to_owned()).collect()
                    }
                    Some(pane) if repo.is_some_and(|r| r.blocked.is_some()) || pane.editing => {
                        Vec::new()
                    }
                    Some(pane) if pane.open.is_some() => named(&DETAIL_KEYS),
                    Some(_) => named(&LIST_KEYS),
                    None => Vec::new(),
                }
            }
            None => Vec::new(),
        };
        if want != self.view_keys {
            host::set_view_keys(&want);
            self.view_keys = want;
        }
    }

    /// Put the issue's title and description in the edit inputs, and focus
    /// the title.
    fn fill_edit(&self, key: &str) {
        let Some(pane) = self.panes.by_key(key) else { return };
        host::set_input_text(&edit_title_id(key), &pane.edit_title);
        host::set_input_text(&edit_desc_id(key), &pane.edit_desc);
        host::focus_input(&edit_title_id(key));
    }

    /// Give the keyboard to the view itself (not an input in it), so the
    /// issue view's keys and the arrows work.
    fn focus_view_itself(&self, key: &str) {
        if let Some(view) = self.panes.view_for_key(key).or(self.active_view) {
            host::focus_view_itself(view);
        }
    }

    /// Show issue `id` in pane `key`, from the top, with the keyboard on the view.
    fn open_issue(&mut self, key: &str, id: String) {
        let ix = self
            .panes
            .by_key(key)
            .zip(self.pane_repo(key))
            .and_then(|(pane, repo)| pane.visible(repo).iter().position(|i| i.id == id));
        if let Some(pane) = self.panes.by_key_mut(key) {
            if let Some(ix) = ix {
                pane.selected = ix;
            }
            pane.open = Some(id);
            pane.editing = false;
            pane.notice = None;
        }
        host::scroll_to_child(&detail_id(key), 0);
        self.focus_view_itself(key);
        self.sync_keys();
    }

    /// `open <id>`: show the issue in a Tasks pane (opening one if none is on
    /// screen), from the active pane's or workspace's repository.
    fn show_issue(&mut self, args: &[String]) -> Result<String, String> {
        let [raw] = args else { return Err("Usage: open <id>".into()) };
        self.sync_places();
        let id = store::normalize_id(raw);
        let target = self.active_pane_key();
        let (place, pinned) = match target.as_deref().and_then(|k| self.panes.by_key(k)) {
            Some(pane) => (pane.place.clone(), pane.pinned.clone()),
            None => (self.workspace_place.clone(), None),
        };
        if let Some(place) = &place {
            let needs_load =
                self.repos.get(&place.main).is_none_or(|r| !r.has_tracker && r.issues.is_empty());
            if needs_load {
                self.reload_repo_now(&place.main);
            }
        }
        let exists = place
            .as_ref()
            .and_then(|p| self.repos.get(&p.main))
            .is_some_and(|r| r.issues.iter().any(|i| i.id == id));
        if !exists {
            let picked = match (&pinned, &place) {
                (Some(_), Some(place)) => {
                    format!(
                        " (Tasks shows {}, picked in its project menu)",
                        project_name(&place.main)
                    )
                }
                _ => String::new(),
            };
            return Err(format!("There's no issue {id} here{picked}."));
        }
        host::open(&Ref::panel(format!("{ID}/tasks")).to_string(), Placement::Auto);
        if let Some(key) = target {
            self.open_issue(&key, id.clone());
        } else {
            self.pending_open = Some(id.clone());
        }
        Ok(format!("Opened {id} in Tasks."))
    }

    /// The issue `delta` rows away in the pane's list (as filtered and sorted).
    fn step_issue(&mut self, key: &str, delta: isize) {
        let next_id = {
            let Some(pane) = self.panes.by_key(key) else { return };
            let Some(repo) = self.pane_repo(key) else { return };
            let rows = pane.visible(repo);
            let here = pane
                .open
                .as_ref()
                .and_then(|id| rows.iter().position(|i| &i.id == id))
                .unwrap_or(pane.selected);
            here.checked_add_signed(delta).and_then(|ix| rows.get(ix)).map(|i| i.id.clone())
        };
        if let Some(id) = next_id {
            self.open_issue(key, id);
        }
    }

    /// Select row `ix` of pane `key`'s list (clamped to it), scrolled into view.
    fn select(&mut self, key: &str, ix: usize) {
        let result = {
            let Some(pane) = self.panes.by_key(key) else { return };
            let Some(repo) = self.pane_repo(key) else { return };
            let rows = pane.visible(repo);
            let Some(last) = rows.len().checked_sub(1) else { return };
            let ix = ix.min(last);
            // The scroller's children are the rows, with a heading before each
            // status group: count the headings up to this row's.
            let statuses: Vec<Status> = rows[..=ix].iter().map(|i| repo.status_of(i)).collect();
            let headings = 1 + statuses.windows(2).filter(|w| w[0] != w[1]).count();
            // A group's first row brings its heading into view with it.
            let first_in_group = ix == 0 || statuses[ix - 1] != statuses[ix];
            let child = ix + headings - usize::from(first_in_group);
            (ix, child)
        };
        if let Some(pane) = self.panes.by_key_mut(key) {
            pane.selected = result.0;
        }
        host::scroll_to_child(&rows_id(key), u32::try_from(result.1).unwrap_or(u32::MAX));
    }

    /// One of `LIST_KEYS` (by name), from the list or the filter.
    fn list_key(&mut self, key: &str, name: &str) {
        let (page, selected, sort_menu, sort) = match self.panes.by_key(key) {
            Some(p) => (p.page_rows.max(MIN_PAGE_ROWS), p.selected, p.sort_menu, p.sort),
            None => return,
        };
        match name {
            "select-next" => self.select(key, selected + 1),
            "select-prev" => self.select(key, selected.saturating_sub(1)),
            "select-page-down" => self.select(key, selected + page),
            "select-page-up" => self.select(key, selected.saturating_sub(page)),
            "select-first" => self.select(key, 0),
            "select-last" => self.select(key, usize::MAX),
            "open-selected" => {
                let id = self
                    .panes
                    .by_key(key)
                    .zip(self.pane_repo(key))
                    .and_then(|(p, r)| p.visible(r).get(p.selected).map(|i| i.id.clone()));
                if let Some(id) = id {
                    self.open_issue(key, id);
                }
            }
            "filter" => host::focus_input(&filter_id(key)),
            // View keys come before Esc closing a popup: close ours first.
            "clear-filter" if sort_menu => {
                if let Some(pane) = self.panes.by_key_mut(key) {
                    pane.sort_menu = false;
                }
            }
            "clear-filter" => {
                if let Some(pane) = self.panes.by_key_mut(key) {
                    pane.filter.clear();
                    pane.filter_synced = Some((key.to_owned(), String::new()));
                    pane.selected = 0;
                }
                host::set_input_text(&filter_id(key), "");
            }
            "toggle-closed" => self.action(key, "toggle-closed"),
            "project-menu" => self.action(key, "project-menu"),
            "sort-next" => {
                let next = cycle(&Sort::ALL, sort, true);
                self.action(key, &format!("sort:{}", next.key()));
            }
            _ => {}
        }
    }

    /// A key the view took (`set_view_keys`): the list's or the issue view's.
    fn view_key(&mut self, key: &str, stroke: &str) {
        let Some(pane) = self.panes.by_key(key) else { return };
        let repo = self.pane_repo(key);
        if pane.picking(repo) {
            return self.menu_key(key, stroke);
        }
        let open = pane.open.clone();
        let bound = |keys: &[(&'static str, &str, &[&str], &str)]| {
            keys.iter()
                .map(|(name, ..)| *name)
                .find(|name| self.keys_of(name).iter().any(|k| k == stroke))
        };
        if open.is_none() {
            if let Some(name) = bound(&LIST_KEYS) {
                self.list_key(key, name);
            }
            return;
        }
        let Some(name) = bound(&DETAIL_KEYS) else { return };
        // Back works on an issue that's gone too.
        if name == "back" {
            return self.action(key, "back");
        }
        let (status, priority, size) = {
            let Some(repo) = self.pane_repo(key) else { return };
            let Some(issue) = open.as_deref().and_then(|id| repo.issue(id)) else { return };
            (repo.status_of(issue), issue.priority, issue.size)
        };
        let forward = name.ends_with("-next");
        let action = match name.split_once('-').map_or(name, |(stem, _)| stem) {
            "next" => return self.step_issue(key, 1),
            "prev" => return self.step_issue(key, -1),
            "status" => format!("status:{}", cycle(&Status::ALL, status, forward).key()),
            "priority" => format!("priority:{}", cycle(&[1, 2, 3, 4, 0], priority, forward)),
            "size" => {
                let sizes: Vec<u8> = store::SIZES.into_iter().chain([0]).collect();
                format!("size:{}", cycle(&sizes, size, forward))
            }
            "edit" => "edit".to_owned(),
            "comment" => {
                host::scroll_to_child(&detail_id(key), 1);
                host::focus_input(&comment_id(key));
                return;
            }
            _ => return,
        };
        self.action(key, &action);
    }

    fn empty_view(&self, key: &str) -> El {
        let Some(pane) = self.panes.by_key(key) else { return div() };
        let repo = self.pane_repo(key);
        let mut out = div().flex_col().gap(10.).p(16.);
        if let Some(blocked) = repo.and_then(|r| r.blocked.as_ref()) {
            return out
                .child(text("Tasks needs to read and write files in your projects.").text_sm())
                .child(text(blocked.clone()).text_xs().text_color("text-faint"));
        }
        // Pick a project here too (↑↓ and ⏎ work): nothing else is on screen.
        let rows = choice_rows(pane);
        let no_projects = rows.is_empty();
        let list = |heading: &str| {
            let list = div()
                .flex_col()
                .max_w(360.)
                .child(text(heading).text_xs().text_color("text-faint").py(4.));
            rows.into_iter().fold(list, El::child)
        };
        let Some(place) = &pane.place else {
            if no_projects {
                let hint =
                    "Open a thread here, or tag this workspace with a project, to see its tasks.";
                return out.child(text(hint).text_sm());
            }
            return out.child(list("No project here. Show the tasks of:"));
        };
        out = out
            .child(text(format!("{} has no task tracker yet.", place.main)).text_sm())
            .child(
                text("Issues are kept in .tasks/, one JSON file each, committed with the code.")
                    .text_xs()
                    .text_color("text-faint"),
            )
            .child(primary_button("Start tracking tasks here").on_click("init"))
            .when_some(pane.notice.clone(), |el, n| {
                el.child(text(n).text_xs().text_color("danger"))
            });
        out.child(list("Or show another project's tasks:").mt(8.))
    }
}

/// A project list's rows, ✓ on the one in effect, the highlighted one
/// (`menu_ix`) shaded.
fn choice_rows(pane: &PaneUi) -> Vec<El> {
    let choices = pane.choices();
    let current = pane.current_choice(&choices);
    let highlighted = pane.menu_ix.min(choices.len().saturating_sub(1));
    choices
        .iter()
        .enumerate()
        .map(|(ix, choice)| {
            let on = current == Some(ix);
            let (label, detail) = match choice {
                Choice::Follow => (
                    "Follow workspace".to_owned(),
                    workspace_folder()
                        .map_or_else(|| "nothing here".to_owned(), |f| project_name(&f)),
                ),
                Choice::Project(path, name) => (name.clone(), path.clone()),
            };
            let follow = matches!(choice, Choice::Follow);
            div()
                .flex_row()
                .items_center()
                .gap(6.)
                .px(8.)
                .py(5.)
                .rounded(6.)
                .cursor_pointer()
                .hover(|h| h.bg("surface-hover"))
                .when(ix == highlighted, |d| d.bg("selection"))
                .tooltip(detail.clone())
                .on_click(choice.action())
                .child(
                    text(if on { "✓" } else { "" })
                        .text_xs()
                        .text_color("accent")
                        .w(12.)
                        .flex_none(),
                )
                .child(text(label).text_sm().flex_none().text_color(if on {
                    "text"
                } else {
                    "text-muted"
                }))
                .when(follow, |d| {
                    d.child(text(detail).text_xs().text_color("text-faint").truncate())
                })
        })
        .collect()
}

fn row_el(repo: &RepoData, issue: &Issue, selected: bool) -> El {
    let mut row = div()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(12.)
        .py(5.)
        .mx(4.)
        .rounded(6.)
        .cursor_pointer()
        .on_click(format!("open:{}", issue.id))
        .draggable_mention(MENTION_KIND, &issue.id)
        .tooltip(format!("{} {}", issue.id, issue.title))
        .hover(|h| h.bg("surface-hover"))
        .child(priority_icon(issue.priority))
        .child(text(issue.id.clone()).text_xs().mono().text_color("text-faint").flex_none())
        .child(text(issue.title.clone()).text_sm().truncate().flex_1().min_w_0());
    if issue.size != 0 {
        row = row.child(size_badge(issue.size));
    }
    for label in issue.labels.iter().take(2) {
        row = row.child(chip(label));
    }
    let waiting = deps::open_blockers(issue, &repo.issues);
    if !waiting.is_empty() && !issue.status.closed() {
        row = row.child(
            text("blocked")
                .text_xs()
                .text_color("warning")
                .flex_none()
                .tooltip(format!("Blocked by {}", waiting.join(", "))),
        );
    }
    if let Some(claim) = repo.claims.get(&issue.id).filter(|_| !issue.status.closed()) {
        let (color, tip) = if claim.finished {
            ("success", "Done on its branch: shows as done once merged")
        } else {
            ("accent", "Claimed by a thread")
        };
        row = row.child(icon("bot").text_color(color).tooltip(tip));
    }
    if !issue.comments.is_empty() {
        row = row.child(
            div()
                .flex_row()
                .items_center()
                .gap(2.)
                .child(icon("message").text_color("text-faint"))
                .child(text(issue.comments.len().to_string()).text_xs().text_color("text-faint")),
        );
    }
    row.when(selected, |r| r.bg("selection"))
}

/// "Blocked by" and "Blocks" lists, each issue a link to it.
fn dependencies_el(repo: &RepoData, mut body: El, issue: &Issue) -> El {
    let blocks = deps::blocks(&repo.issues, &issue.id);
    if !issue.blocked_by.is_empty() {
        let waiting = deps::open_blockers(issue, &repo.issues).len();
        let heading = if waiting == 0 || issue.status.closed() {
            "Blocked by".to_owned()
        } else {
            format!("Blocked by · {waiting} still open")
        };
        body = body.child(section_heading(heading));
        for id in &issue.blocked_by {
            body = body.child(link_row(repo, id));
        }
    }
    if !blocks.is_empty() {
        body = body.child(section_heading("Blocks".to_owned()));
        for other in blocks {
            body = body.child(link_row(repo, &other.id));
        }
    }
    body
}

/// One linked issue: its status, id and title; missing ones say so.
fn link_row(repo: &RepoData, id: &str) -> El {
    let row = div()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(8.)
        .py(3.)
        .rounded(6.)
        .child(text(id.to_owned()).text_xs().mono().text_color("text-faint").flex_none());
    match repo.issue(id) {
        Some(other) => {
            let status = repo.status_of(other);
            row.cursor_pointer()
                .hover(|h| h.bg("surface-hover"))
                .on_click(format!("open:{id}"))
                .child(status_dot(status).flex_none())
                .child(text(other.title.clone()).text_sm().truncate().flex_1().min_w_0())
                .child(text(status.title()).text_xs().text_color("text-faint").flex_none())
        }
        None => row.child(
            text("Not in .tasks/ (deleted, or on another branch): blocks until it's back")
                .text_xs()
                .text_color("warning"),
        ),
    }
}

/// Human-readable summary of a claim and whether the claiming thread is archived.
pub(crate) fn claim_summary(claim: &Claim) -> (String, bool) {
    let live = host::thread(&claim.thread);
    let archived = live
        .is_none()
        .then(|| host::archived_threads().into_iter().find(|t| t.id == claim.thread))
        .flatten();
    let title = live.and_then(|t| t.title).or_else(|| archived.as_ref()?.title.clone());
    let mut who = title.map_or_else(|| "a thread".to_owned(), |t| format!("“{t}”"));
    let is_archived = archived.is_some();
    if is_archived {
        who.push_str(" (archived)");
    }
    let summary = if claim.finished {
        format!("Done on its branch by {who}: shows as done once merged")
    } else {
        format!("Claimed by {who}")
    };
    (summary, is_archived)
}

/// The folder a pane shows the tracker of: the project it's shown for
/// (on the phone), else the one picked, else the workspace's.
/// Remote paths are never returned because `.tasks/` is read from local disk.
fn pane_folder(
    project: Option<&str>,
    pinned: Option<&str>,
    workspace: impl FnOnce() -> Option<String>,
) -> Option<String> {
    project.or(pinned).map(str::to_owned).or_else(workspace).filter(|p| !hal_sdk::is_remote(p))
}

/// The local folder a remote phone/tablet view shows: its explicit `view.project`
/// (or `pinned` if ever set; phones do not currently expose a pin picker), never
/// falling back to the desktop's `workspace_folder()`, and never a `remote:` path.
fn remote_pane_folder(project: Option<&str>, pinned: Option<&str>) -> Option<String> {
    pane_folder(project, pinned, || None)
}

/// The local folder of the workspace you're in: the thread's checkout
/// (following linked worktrees), else the local project it's tagged with,
/// never another workspace's and never a `remote:` path (`workspace::here`).
fn workspace_folder() -> Option<String> {
    workspace_folder_with(workspace::here(), host::active_thread, workspace::Here::folder, || {
        host::projects().into_iter().map(|p| p.path).find(|p| !hal_sdk::is_remote(p))
    })
}

/// Pure core of [`workspace_folder`]: uses `here.folder()` for workspace
/// layouts, and for [`workspace::Here::Unknown`] resolves the active thread's
/// local checkout or falls back to `first_local_project` only when there is no
/// active thread (never for [`workspace::Here::Nothing`] or remote contexts).
fn workspace_folder_with(
    here: workspace::Here,
    active_thread: impl FnOnce() -> Option<String>,
    folder: impl FnOnce(&workspace::Here) -> Option<String>,
    first_local_project: impl FnOnce() -> Option<String>,
) -> Option<String> {
    match here {
        workspace::Here::Unknown => match active_thread() {
            Some(id) => {
                let active = workspace::Here::Thread(id);
                if active.remote() {
                    None
                } else {
                    folder(&active).filter(|p| !hal_sdk::is_remote(p))
                }
            }
            None => first_local_project().filter(|p| !hal_sdk::is_remote(p)),
        },
        other if other.remote() => None,
        other => folder(&other).filter(|p| !hal_sdk::is_remote(p)),
    }
}

/// What to call the folder `path`: the name of the project it's in, else
/// its last segment.
fn project_name(path: &str) -> String {
    host::projects()
        .into_iter()
        .find(|p| {
            path == p.path
                || path.strip_prefix(p.path.as_str()).is_some_and(|rest| rest.starts_with('/'))
        })
        .map_or_else(|| path.rsplit('/').next().unwrap_or(path).to_owned(), |p| p.name)
}

/// A row of a project list.
enum Choice {
    /// Show the workspace's repository (`PaneUi::pinned` cleared).
    Follow,
    /// Show this project's, whatever the workspace (its path and name).
    Project(String, String),
}

impl Choice {
    fn action(&self) -> String {
        match self {
            Self::Follow => "follow".into(),
            Self::Project(path, _) => format!("pin:{path}"),
        }
    }
}

/// Focus a pane's filter once it's drawn: the field doesn't exist until the
/// panel's first render, and the layout focuses a new pane's view itself a
/// moment after opening it, so a later try wins that.
fn focus_filter_soon(key: &str) {
    host::focus_input(&filter_id(key));
    let timer = format!("focus-filter:{key}");
    host::set_timer(30, &timer);
    host::set_timer(300, &timer);
}

fn status_dot(status: Status) -> El {
    let color = match status {
        Status::InProgress => "warning",
        Status::Todo => "text-muted",
        Status::Backlog => "text-faint",
        Status::Done => "success",
        Status::Canceled => "text-faint",
    };
    div().size(8.).rounded_full().bg(color)
}

fn section_heading(label: String) -> El {
    text(label).text_xs().semibold().text_color("text-muted").pt(6.)
}

fn priority_icon(p: u8) -> El {
    let (label, color) = match p {
        1 => ("!!", "danger"),
        2 => ("▲", "warning"),
        3 => ("■", "text-muted"),
        4 => ("▼", "text-faint"),
        _ => ("·", "text-faint"),
    };
    text(label)
        .text_xs()
        .bold()
        .text_color(color)
        .w(14.)
        .flex_none()
        .tooltip(store::priority_title(p))
}

/// "M" in a small outlined box: how big an issue is.
fn size_badge(size: u8) -> El {
    text(store::size_title(size))
        .text_xs()
        .mono()
        .text_color("text-muted")
        .px(5.)
        .rounded(4.)
        .border_1()
        .border_color("border-strong")
        .flex_none()
        .tooltip(format!("Size: {}", store::size_name(size)))
}

/// A faint label, then a row of picks.
fn field_row(label: &str, picks: impl IntoIterator<Item = El>) -> El {
    let mut row = div().flex_row().flex_wrap().gap(4.).flex_1().min_w_0();
    for p in picks {
        row = row.child(p);
    }
    div()
        .flex_row()
        .items_start()
        .gap(8.)
        .child(text(label.to_owned()).text_xs().text_color("text-faint").w(52.).pt(4.).flex_none())
        .child(row)
}

fn chip(label: &str) -> El {
    text(label.to_owned())
        .text_xs()
        .px(6.)
        .py(1.)
        .rounded_full()
        .bg("surface-raised")
        .text_color("text-muted")
        .flex_none()
}

/// The item after (or before) `current` in `all`, wrapping around; the first
/// one if `current` isn't there.
fn cycle<T: Copy + PartialEq>(all: &[T], current: T, forward: bool) -> T {
    let n = all.len();
    let next = match all.iter().position(|x| *x == current) {
        Some(ix) if forward => (ix + 1) % n,
        Some(ix) => (ix + n - 1) % n,
        None => 0,
    };
    all[next]
}

/// A keystroke as the hint line shows it: "esc", "⇧S", "e".
fn key_label(key: &str) -> String {
    let (shift, base) = match key.strip_prefix("shift-") {
        Some(base) => ("⇧", base),
        None => ("", key),
    };
    let base = match base {
        "escape" => "esc".to_owned(),
        "backspace" => "⌫".to_owned(),
        "enter" => "⏎".to_owned(),
        "up" => "↑".to_owned(),
        "down" => "↓".to_owned(),
        b if shift.is_empty() => b.to_owned(),
        b => b.to_uppercase(),
    };
    format!("{shift}{base}")
}

fn pick(label: &str, on: bool, action: String) -> El {
    text(label.to_owned())
        .text_xs()
        .px(8.)
        .py(3.)
        .rounded_full()
        .border_1()
        .border_color(if on { "accent" } else { "border" })
        .when(on, |el| el.bg("accent-soft"))
        .cursor_pointer()
        .hover(|h| h.bg("surface-hover"))
        .on_click(action)
}

fn comment_view(c: &Comment, tasks_dir: &str) -> El {
    let (who, via) = who::label(c);
    let mut out = div()
        .flex_col()
        .gap(6.)
        .p(10.)
        .rounded(8.)
        .bg("surface")
        .border_1()
        .border_color("border")
        .child(
            div()
                .flex_row()
                .gap(6.)
                .child(text(who).text_xs().semibold())
                .when_some(via, |d, via| d.child(text(via).text_xs().text_color("text-muted")))
                .child(text(cli::date_time(c.at)).text_xs().text_color("text-faint")),
        );
    if !c.text.is_empty() {
        out = out.child(markdown(c.text.clone()));
    }
    for f in &c.files {
        let path = format!("{tasks_dir}/{f}");
        out = out.child(
            div()
                .rounded(6.)
                .overflow_hidden()
                .border_1()
                .border_color("border")
                .max_w(640.)
                .cursor_pointer()
                .on_click(format!("file:{path}"))
                .tooltip("Open")
                .child(image(path)),
        );
    }
    out
}

/// The icon for a status, on chips for the issue in sent messages and its
/// row in the composer's `@` popup.
fn status_icon(status: Status) -> &'static str {
    match status {
        Status::Backlog => "circle-dashed",
        Status::Todo => "circle",
        Status::InProgress => "circle-half",
        Status::Done => "circle-check",
        Status::Canceled => "circle-x",
    }
}

/// A mention's chip: the id and the start of the title.
fn chip_label(issue: &Issue) -> String {
    let title = issue.title.trim();
    let mut short: String = title.chars().take(CHIP_TITLE_CHARS).collect();
    if short.len() < title.len() {
        short = format!("{}…", short.trim_end());
    }
    format!("{} {short}", issue.id)
}

/// What Claude gets with a message that mentions `issue`: its fields and
/// description; comments are left to `hal call tasks show`.
fn mention_context(issue: &Issue, status: Status) -> String {
    let mut fields = vec![
        format!("Status: {}", status.title()),
        format!("Priority: {}", store::priority_title(issue.priority)),
    ];
    if issue.size != 0 {
        fields.push(format!("Size: {}", store::size_title(issue.size)));
    }
    if !issue.labels.is_empty() {
        fields.push(format!("Labels: {}", issue.labels.join(", ")));
    }
    if !issue.blocked_by.is_empty() {
        fields.push(format!("Blocked by: {}", issue.blocked_by.join(", ")));
    }
    let mut out = format!("{}: {}\n{}", issue.id, issue.title.trim(), fields.join(" · "));
    let description = issue.description.trim();
    if !description.is_empty() {
        out.push_str("\n\n");
        out.push_str(description);
    }
    if !issue.comments.is_empty() {
        let n = issue.comments.len();
        out.push_str(&format!(
            "\n\n({n} comment{}: `hal call tasks show {}`)",
            if n == 1 { "" } else { "s" },
            issue.id
        ));
    }
    out
}

impl Plugin for Tasks {
    fn manifest(&self) -> Manifest {
        let built = manifest(ID, "Tasks")
            .description("Issues kept in the repo (.tasks/), for you and Claude")
            .panel("tasks", "Tasks")
            .panel_icon("tasks", "circle-check")
            .on_phone("tasks")
            .command("open", "Tasks: Open", Some("cmd-shift-i"))
            .command("new", "Tasks: New issue", None)
            .command_on_phone("new")
            .command("refresh", "Tasks: Refresh", None)
            .command_on_phone("refresh")
            .command("toggle-closed", "Tasks: Toggle done issues", None)
            .command_on_phone("toggle-closed");
        let mut out = DETAIL_KEYS
            .iter()
            .chain(&LIST_KEYS)
            .fold(built, |m, (name, title, defaults, _)| m.key(name, title, defaults))
            .capability("read-files")
            .capability("write-files")
            .capability("threads")
            .skill("tasks", cli::SKILL_DESCRIPTION, cli::SKILL)
            .app_wide()
            .build();
        if let Some(panel) = out.panels.iter_mut().find(|p| p.name == "tasks")
            && !panel.form_factors.contains(&FormFactor::Tablet)
        {
            panel.form_factors.push(FormFactor::Tablet);
        }
        out
    }

    /// Saved state: JSON `{"panes": { "<slot>": { "open", "sort", "pinned", "show_closed" } }}`,
    /// falling back to the legacy 3-line format (`open\nsort\npinned`).
    fn init(&mut self, previous: Option<String>) {
        if let Some(previous) = previous.filter(|s| !s.trim().is_empty()) {
            if let Some(panes) = previous
                .trim_start()
                .starts_with('{')
                .then(|| Value::parse(&previous))
                .flatten()
                .and_then(|v| v.get("panes")?.as_object().cloned())
            {
                for (slot, val) in panes {
                    let mut pane = PaneUi::default();
                    if let Some(open) = val.get("open").and_then(Value::as_str)
                        && !open.is_empty()
                    {
                        pane.open = Some(open.to_owned());
                    }
                    if let Some(sort) =
                        val.get("sort").and_then(Value::as_str).and_then(Sort::parse)
                    {
                        pane.sort = sort;
                    }
                    if let Some(pinned) = val.get("pinned").and_then(Value::as_str)
                        && !pinned.is_empty()
                    {
                        pane.pinned = Some(pinned.to_owned());
                    }
                    if let Some(show_closed) = val.get("show_closed").and_then(Value::as_bool) {
                        pane.show_closed = show_closed;
                    }
                    self.panes.insert_slot(slot, pane);
                }
            } else {
                let mut pane = PaneUi::default();
                let mut lines = previous.lines();
                if let Some(open) = lines.next().map(str::trim).filter(|o| !o.is_empty()) {
                    pane.open = Some(open.to_owned());
                }
                if let Some(sort) = lines.next().and_then(Sort::parse) {
                    pane.sort = sort;
                }
                pane.pinned = lines.next().filter(|p| !p.is_empty()).map(str::to_owned);
                if pane.has_saved_state() {
                    self.legacy_state = Some(pane);
                }
            }
        }
        // Load the issues (and offer them as mentions) right after loading,
        // without waiting for a pane or a thread switch.
        host::set_timer(0, "sync");
    }

    fn save_state(&self) -> Option<String> {
        let mut panes = BTreeMap::new();
        for (slot, pane) in self.panes.iter_slots() {
            if !pane.has_saved_state() {
                continue;
            }
            let mut fields = BTreeMap::new();
            if let Some(open) = &pane.open {
                fields.insert("open".to_owned(), Value::String(open.clone()));
            }
            if pane.sort != Sort::default() {
                fields.insert("sort".to_owned(), Value::String(pane.sort.key().to_owned()));
            }
            if let Some(pinned) = &pane.pinned {
                fields.insert("pinned".to_owned(), Value::String(pinned.clone()));
            }
            if pane.show_closed {
                fields.insert("show_closed".to_owned(), Value::Bool(true));
            }
            panes.insert(slot.to_owned(), Value::Object(fields));
        }
        if panes.is_empty() {
            return None;
        }
        let mut root = BTreeMap::new();
        root.insert("panes".to_owned(), Value::Object(panes));
        Some(Value::Object(root).to_string())
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        if is_touch_form_factor(view.form_factor) {
            return self.render_phone(view);
        }
        let key = self.ensure_pane(view.id);
        if self.active_view.is_none() {
            self.active_view = Some(view.id);
        }
        // The list's rows: the view less its toolbar and footer.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a row count, floored at 0 and far below usize::MAX"
        )]
        let page_rows = ((view.height - 4. * ROW_HEIGHT) / ROW_HEIGHT).max(0.) as usize;
        let has_slot = self.panes.slot(view.id).is_some();
        if let Some(pane) = self.panes.by_key_mut(&key) {
            pane.page_rows = page_rows;
            if has_slot && let Some(id) = self.pending_open.take() {
                pane.open = Some(id);
            }
        }
        // A view the phone mounted says which project it's for.
        if let Some(pane) = self.panes.by_key_mut(&key)
            && pane.project != view.project
        {
            pane.project.clone_from(&view.project);
            pane.place_synced = false;
        }
        if self.panes.by_key(&key).is_some_and(|p| !p.place_synced) && self.sync_pane_place(&key) {
            self.sync_watches();
            self.offer_mentions();
        }
        // If a non-empty filter was typed while interim (`view-<id>`) and the
        // pane just migrated to its real slot, schedule a short timer to push
        // it into the newly mounted `filter:<slot>` input once it exists.
        if let Some(pane) = self.panes.by_key_mut(&key) {
            let want = (key.clone(), pane.filter.clone());
            if pane.filter_synced.as_ref() != Some(&want) {
                let migrated_nonempty = !pane.filter.is_empty()
                    && pane.filter_synced.as_ref().is_some_and(|(k, _)| k != &key);
                pane.filter_synced = Some(want);
                if migrated_nonempty {
                    host::set_input_text(&filter_id(&key), &pane.filter);
                    host::set_timer(30, &format!("sync-filter:{key}"));
                }
            }
        }
        self.sync_keys();
        let repo = self.pane_repo(&key);
        // Not "no tracker here" while the first scan of this project is out.
        if repo.is_some_and(|r| r.blocked.is_none() && !r.has_tracker && r.scanning.is_some()) {
            return div();
        }
        if repo.is_none_or(|r| r.blocked.is_some() || !r.has_tracker) {
            return self.empty_view(&key);
        }
        let open = self.panes.by_key(&key).and_then(|p| p.open.clone());
        match open {
            Some(id) => self.detail_view(&key, &id),
            None => self.list_view(&key),
        }
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        if let Some(v) = view
            && is_touch_form_factor(v.form_factor)
        {
            match event {
                UiEvent::Action(a) => {
                    self.handle_phone_action(v.id, v.project.as_deref(), v.thread.as_deref(), &a);
                }
                UiEvent::Command(c) => self.handle_phone_command(v, &c),
                UiEvent::InputChanged(s) => self.handle_phone_input_changed(v, &s),
                UiEvent::InputSubmit(s) => self.handle_phone_input_submit(v, &s),
                _ => {}
            }
            return;
        }
        let view_key = view.map(|v| {
            self.active_view = Some(v.id);
            self.ensure_pane(v.id)
        });
        match event {
            UiEvent::Command(c) if c == "open" || c == "new" => {
                host::open(&Ref::panel(format!("{ID}/tasks")).to_string(), Placement::Auto);
                if let Some(key) = self.active_pane_key() {
                    if c == "new"
                        && let Some(pane) = self.panes.by_key_mut(&key)
                    {
                        pane.open = None;
                        pane.editing = false;
                    }
                    if self.panes.by_key(&key).is_some_and(|p| p.open.is_none()) {
                        focus_filter_soon(&key);
                    }
                }
            }
            UiEvent::Command(c) if c == "refresh" => {
                self.reload_all_repos();
            }
            UiEvent::Command(c) if c == "toggle-closed" => {
                if let Some(key) = view_key.or_else(|| self.active_pane_key()) {
                    self.action(&key, "toggle-closed");
                }
            }
            UiEvent::InputChanged(s) => {
                let Some((field, raw_key)) = s.id.split_once(':') else { return };
                let key = view_key.unwrap_or_else(|| self.resolve_key(raw_key));
                let Some(pane) = self.panes.by_key_mut(&key) else { return };
                match field {
                    FILTER => {
                        if pane.filter != s.text {
                            pane.selected = 0;
                        }
                        pane.filter = s.text.clone();
                        pane.filter_synced = Some((key, s.text));
                    }
                    COMMENT => pane.comment = s.text,
                    EDIT_TITLE => pane.edit_title = s.text,
                    EDIT_DESC => pane.edit_desc = s.text,
                    _ => {}
                }
            }
            UiEvent::InputSubmit(s) => {
                let Some((field, raw_key)) = s.id.split_once(':') else { return };
                if field != COMMENT {
                    return;
                }
                let key = view_key.unwrap_or_else(|| self.resolve_key(raw_key));
                let open = match self.panes.by_key_mut(&key) {
                    Some(pane) => {
                        pane.comment = s.text;
                        pane.open.clone()
                    }
                    None => None,
                };
                if let Some(id) = open {
                    self.post_comment(&key, &id, false);
                }
            }
            // The view's own keys (it has the keyboard, not an input).
            UiEvent::InputKey((input, stroke)) if input.id.is_empty() => {
                if let Some(key) = view_key.or_else(|| self.focused_pane_key()) {
                    self.view_key(&key, &stroke);
                }
            }
            UiEvent::InputKey((input, stroke)) => {
                let Some((field, raw_key)) = input.id.split_once(':') else { return };
                let key = view_key.unwrap_or_else(|| self.resolve_key(raw_key));
                match field {
                    COMMENT if stroke == "escape" => self.focus_view_itself(&key),
                    EDIT_TITLE | EDIT_DESC => {
                        self.action(
                            &key,
                            if stroke == "cmd-enter" { "save" } else { "cancel-edit" },
                        );
                        self.focus_view_itself(&key);
                    }
                    // The menu opened by a click while the filter had the keyboard.
                    FILTER if self.panes.by_key(&key).is_some_and(|p| p.project_menu) => {
                        self.menu_key(&key, &stroke);
                    }
                    FILTER => match stroke.as_str() {
                        "up" => self.list_key(&key, "select-prev"),
                        "down" => self.list_key(&key, "select-next"),
                        "pageup" => self.list_key(&key, "select-page-up"),
                        "pagedown" => self.list_key(&key, "select-page-down"),
                        "enter" => {
                            let id = self.panes.by_key(&key).zip(self.pane_repo(&key)).and_then(
                                |(p, r)| p.visible(r).get(p.selected).map(|i| i.id.clone()),
                            );
                            match id {
                                Some(id) => self.open_issue(&key, id),
                                None => self.create(&key),
                            }
                        }
                        "cmd-enter" => self.create(&key),
                        // Esc clears the filter, then hands the keyboard to the list.
                        "escape"
                            if self.panes.by_key(&key).is_some_and(|p| p.filter.is_empty()) =>
                        {
                            self.focus_view_itself(&key);
                        }
                        "escape" => {
                            if let Some(pane) = self.panes.by_key_mut(&key) {
                                pane.filter.clear();
                                pane.filter_synced = Some((key.clone(), String::new()));
                                pane.selected = 0;
                            }
                            host::set_input_text(&filter_id(&key), "");
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            UiEvent::Action(a) => {
                if let Some(key) = view_key.or_else(|| self.active_pane_key()) {
                    self.action(&key, &a);
                }
            }
            UiEvent::Timer(t) if t == "sync" => self.sync_places(),
            UiEvent::Timer(t) if t == "scan-lost" => {
                let now = host::now();
                let lost: Vec<String> = self
                    .repos
                    .iter()
                    .filter(|(_, r)| {
                        r.scanning
                            .is_some_and(|(posted, _)| now.saturating_sub(posted) >= SCAN_LOST_SECS)
                    })
                    .map(|(m, _)| m.clone())
                    .collect();
                for main in lost {
                    self.reload_repo(&main);
                }
            }
            UiEvent::Timer(t) => {
                if let Some(raw) = t.strip_prefix("focus-filter:") {
                    let key = self.resolve_key(raw);
                    if self.panes.by_key(&key).is_some_and(|p| p.open.is_none()) {
                        host::focus_input(&filter_id(&key));
                    }
                } else if let Some(raw) = t.strip_prefix("fill-edit:") {
                    let key = self.resolve_key(raw);
                    if self.panes.by_key(&key).is_some_and(|p| p.editing) {
                        self.fill_edit(&key);
                    }
                } else if let Some(raw) = t.strip_prefix("sync-filter:") {
                    let key = self.resolve_key(raw);
                    if let Some(filter) = self
                        .panes
                        .by_key(&key)
                        .filter(|p| !p.filter.is_empty())
                        .map(|p| p.filter.clone())
                    {
                        host::set_input_text(&filter_id(&key), &filter);
                    }
                }
            }
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ActiveThreadChanged(_) => {
                // In workspace layouts, `ActiveThreadChanged` fires before
                // `ViewsChanged` unmounts the previous workspace's panes: only
                // refresh mentions here and let `ViewsChanged` sync the new
                // workspace's live panes so off-screen panes keep their place.
                if matches!(workspace::here(), workspace::Here::Unknown) {
                    self.sync_places();
                } else {
                    self.sync_workspace_place();
                    self.sync_watches();
                    self.offer_mentions();
                }
            }
            HostEvent::PluginsChanged => {
                // Perhaps the user just answered an access prompt.
                if let Some((raw_key, action)) = self.retry.take() {
                    let key = self.resolve_key(&raw_key);
                    if let Some(pane) = self.panes.by_key_mut(&key) {
                        pane.notice = None;
                    }
                    self.action(&key, &action);
                }
                self.reload_all_repos();
            }
            HostEvent::PathChanged(path) => {
                let matched: Vec<String> = self
                    .repos
                    .keys()
                    .filter(|main| {
                        let tasks_dir = main_place(main).tasks();
                        path == tasks_dir
                            || path.starts_with(&format!("{tasks_dir}/"))
                            || tasks_dir.starts_with(&format!("{path}/"))
                    })
                    .cloned()
                    .collect();
                if matched.is_empty() {
                    self.reload_all_repos();
                } else {
                    for main in matched {
                        self.reload_repo(&main);
                    }
                }
            }
            HostEvent::WorkerMessage((name, message)) if name == scan::WORKER => {
                self.scanned(&message);
            }
            HostEvent::WorkerError((name, error)) if name == scan::WORKER => {
                host::log(&format!("[tasks] scanning in the worker failed: {error}"));
                let mains: Vec<String> = self
                    .repos
                    .iter()
                    .filter(|(_, r)| r.scanning.is_some())
                    .map(|(m, _)| m.clone())
                    .collect();
                for main in mains {
                    if let Some(repo) = self.repos.get_mut(&main) {
                        repo.scanning = None;
                        repo.rescan = false;
                    }
                    self.reload_repo_now(&main);
                }
            }
            // Perhaps another workspace, or this one got a project.
            HostEvent::ViewsChanged => self.views_changed(),
            HostEvent::FocusChanged(id) => {
                if let Some(id) = id
                    && self.panes.get(id).is_some()
                {
                    self.active_view = Some(id);
                }
                self.sync_keys();
            }
            // Read them again on the next render.
            HostEvent::KeybindingsChanged => self.keys = None,
            _ => {}
        }
    }

    fn call(&mut self, method: &str, args: Vec<String>, caller: &Caller) -> Result<String, String> {
        // `open <id>`: show the issue in the Tasks pane (a mention's chip
        // was clicked, say).
        if method == "open" {
            return self.show_issue(&args);
        }
        let result = cli::run(method, args, caller);
        self.reload_all_repos();
        result
    }
}

impl Tasks {
    fn action(&mut self, key: &str, a: &str) {
        self.run_action(key, a);
        // Asked for access mid-action: say so plainly, and retry when answered.
        let waiting = || {
            ["read-files", "write-files", "threads"]
                .into_iter()
                .any(|c| host::capability(c) == CapabilityState::Waiting)
        };
        if self.panes.by_key(key).is_some_and(|p| p.notice.is_some()) && waiting() {
            if let Some(pane) = self.panes.by_key_mut(key) {
                pane.notice =
                    Some("Allow Tasks access in the prompt; it carries on by itself.".into());
            }
            self.retry = Some((key.to_owned(), a.to_owned()));
        }
        self.sync_keys();
    }

    fn run_action(&mut self, key: &str, a: &str) {
        let (verb, arg) = a.split_once(':').unwrap_or((a, ""));
        let open = self.panes.by_key(key).and_then(|p| p.open.clone()).unwrap_or_default();
        match verb {
            "init" => {
                let Some(shown) = self.panes.by_key(key).map(PaneUi::shown) else { return };
                let result = store::init(&shown);
                self.act(key, result);
            }
            "create" => self.create(key),
            "toggle-closed" => {
                // Keep the selected issue selected if it's still shown.
                let selected_id = self
                    .panes
                    .by_key(key)
                    .zip(self.pane_repo(key))
                    .and_then(|(p, r)| p.visible(r).get(p.selected).map(|i| i.id.clone()));
                if let Some(pane) = self.panes.by_key_mut(key) {
                    pane.show_closed = !pane.show_closed;
                }
                let next_ix = selected_id
                    .and_then(|id| {
                        let pane = self.panes.by_key(key)?;
                        let repo = self.pane_repo(key)?;
                        pane.visible(repo).iter().position(|i| i.id == id)
                    })
                    .unwrap_or(0);
                if let Some(pane) = self.panes.by_key_mut(key) {
                    pane.selected = next_ix;
                }
            }
            "sort-menu" => {
                if let Some(pane) = self.panes.by_key_mut(key) {
                    pane.sort_menu = !pane.sort_menu;
                    pane.project_menu = false;
                }
            }
            "project-menu" => {
                let opened = match self.panes.by_key_mut(key) {
                    Some(pane) => {
                        pane.project_menu = !pane.project_menu;
                        pane.sort_menu = false;
                        pane.reset_menu_ix();
                        pane.project_menu
                    }
                    None => false,
                };
                // Clicked open from anywhere: its keys work at once.
                if opened {
                    self.focus_view_itself(key);
                }
            }
            "project-close" => {
                if let Some(pane) = self.panes.by_key_mut(key) {
                    pane.project_menu = false;
                }
            }
            "follow" => self.pin(key, None),
            "pin" if !arg.is_empty() => self.pin(key, Some(arg.to_owned())),
            "sort-close" => {
                if let Some(pane) = self.panes.by_key_mut(key) {
                    pane.sort_menu = false;
                }
            }
            "sort" => {
                if let Some(pane) = self.panes.by_key_mut(key) {
                    if let Some(sort) = Sort::parse(arg) {
                        pane.sort = sort;
                        pane.selected = 0;
                    }
                    pane.sort_menu = false;
                }
            }
            "open" => self.open_issue(key, arg.to_owned()),
            "back" => {
                let selected = match self.panes.by_key_mut(key) {
                    Some(pane) => {
                        pane.open = None;
                        pane.editing = false;
                        pane.notice = None;
                        pane.selected
                    }
                    None => 0,
                };
                self.select(key, selected);
                focus_filter_soon(key);
            }
            "edit" => {
                let fields = self
                    .pane_repo(key)
                    .and_then(|r| r.issue(&open))
                    .map(|i| (i.title.clone(), i.description.clone()));
                if let Some((title, desc)) = fields {
                    if let Some(pane) = self.panes.by_key_mut(key) {
                        pane.edit_title = title;
                        pane.edit_desc = desc;
                        pane.editing = true;
                    }
                    // The inputs exist once drawn (the first edit draws them).
                    self.fill_edit(key);
                    host::set_timer(30, &format!("fill-edit:{key}"));
                }
            }
            "cancel-edit" => {
                if let Some(pane) = self.panes.by_key_mut(key) {
                    pane.editing = false;
                }
            }
            "save" => {
                let Some((title, desc)) = self.panes.by_key_mut(key).map(|pane| {
                    pane.editing = false;
                    (pane.edit_title.trim().to_owned(), pane.edit_desc.trim().to_owned())
                }) else {
                    return;
                };
                self.update(key, &open, |i| {
                    if !title.is_empty() {
                        i.title = title;
                    }
                    i.description = desc;
                });
            }
            "status" => {
                if let Some(status) = Status::parse(arg) {
                    // Picking "In progress" doesn't claim; leaving it clears a claim.
                    if status != Status::InProgress
                        && let Some(shown) = self.panes.by_key(key).map(PaneUi::shown)
                    {
                        let _ = cli::unclaim(&shown, &open);
                    }
                    self.update(key, &open, |i| i.status = status);
                }
            }
            "priority" => {
                if let Ok(p) = arg.parse::<u8>() {
                    self.update(key, &open, |i| i.priority = p.min(4));
                }
            }
            "size" => {
                if let Ok(z) = arg.parse::<u8>() {
                    self.update(key, &open, |i| i.size = z.min(5));
                }
            }
            "comment" => self.post_comment(key, arg, false),
            "screenshot" => self.post_comment(key, arg, true),
            "start" => self.start(key, arg),
            "unclaim" => {
                let Some(shown) = self.panes.by_key(key).map(PaneUi::shown) else { return };
                let result = cli::unclaim(&shown, arg);
                self.act(key, result);
            }
            "thread" => host::open(&Ref::thread(arg).to_string(), Placement::Auto),
            // An archived thread that claimed an issue: back in its project,
            // and shown.
            "restore-thread" => {
                host::unarchive_thread(arg);
                host::open(&Ref::thread(arg).to_string(), Placement::Auto);
            }
            "file" => host::open(&Ref::file(arg).to_string(), Placement::Beside),
            _ => {}
        }
    }
}

export_plugin!(Tasks, worker: scan::Scanner);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_state_round_trips_per_slot() {
        let mut tasks = Tasks::default();
        tasks.panes.insert_slot(
            "pane-1".into(),
            PaneUi {
                open: Some("T-1p2j".into()),
                sort: Sort::Updated,
                pinned: Some("/repo/a".into()),
                show_closed: true,
                ..PaneUi::default()
            },
        );
        tasks
            .panes
            .insert_slot("pane-2".into(), PaneUi { sort: Sort::Created, ..PaneUi::default() });
        // A pane with all defaults isn't serialized.
        tasks.panes.insert_slot("pane-3".into(), PaneUi::default());

        let saved = tasks.save_state().expect("should serialize");
        let parsed = Value::parse(&saved).expect("valid JSON");
        let panes = parsed.get("panes").and_then(Value::as_object).expect("panes object");
        assert_eq!(panes.len(), 2);
        assert_eq!(panes["pane-1"].get("open").and_then(Value::as_str), Some("T-1p2j"));
        assert_eq!(panes["pane-1"].get("sort").and_then(Value::as_str), Some("updated"));
        assert_eq!(panes["pane-1"].get("pinned").and_then(Value::as_str), Some("/repo/a"));
        assert_eq!(panes["pane-1"].get("show_closed").and_then(Value::as_bool), Some(true));
        assert_eq!(panes["pane-2"].get("sort").and_then(Value::as_str), Some("created"));
        assert!(!panes.contains_key("pane-3"));
    }

    #[test]
    fn the_phones_project_wins_over_the_pick_and_the_workspace() {
        let ws = || Some("/ws".to_owned());
        assert_eq!(pane_folder(Some("/site"), Some("/picked"), ws).as_deref(), Some("/site"));
        assert_eq!(pane_folder(None, Some("/picked"), ws).as_deref(), Some("/picked"));
        assert_eq!(pane_folder(None, None, ws).as_deref(), Some("/ws"));
        assert_eq!(pane_folder(None, None, || None), None);
        // Remote paths never pass through and never leak fallback folders.
        assert_eq!(pane_folder(Some("remote:srv:/site"), Some("/picked"), ws), None);
        assert_eq!(pane_folder(None, Some("remote:srv:/picked"), ws), None);
        assert_eq!(pane_folder(None, None, || Some("remote:srv:/ws".into())), None);
    }

    #[test]
    fn workspace_folder_guards_remote_and_handles_worktrees_and_unknown_fallback() {
        // Local thread uses its checkout folder (following worktrees).
        assert_eq!(
            workspace_folder_with(
                workspace::Here::Thread("t-wt".into()),
                || unreachable!(),
                |_| Some("/repo/.hal/worktrees/feat".into()),
                || unreachable!(),
            )
            .as_deref(),
            Some("/repo/.hal/worktrees/feat")
        );

        // Local tagged project uses its folder.
        assert_eq!(
            workspace_folder_with(
                workspace::Here::Project("/repo".into()),
                || unreachable!(),
                |_| Some("/repo".into()),
                || unreachable!(),
            )
            .as_deref(),
            Some("/repo")
        );

        // Remote project and remote thread never return a path.
        assert_eq!(
            workspace_folder_with(
                workspace::Here::Project("remote:srv:/srv/p".into()),
                || unreachable!(),
                |_| unreachable!("remote project must not resolve folder"),
                || unreachable!("remote project must not fall back"),
            ),
            None
        );
        assert_eq!(
            workspace_folder_with(
                workspace::Here::Thread("remote:srv:r1".into()),
                || unreachable!(),
                |_| unreachable!("remote thread must not resolve folder"),
                || unreachable!("remote thread must not fall back"),
            ),
            None
        );

        // Empty untagged workspace returns None (never falls back to first project).
        assert_eq!(
            workspace_folder_with(
                workspace::Here::Nothing,
                || unreachable!(),
                |_| None,
                || unreachable!("Here::Nothing must not fall back"),
            ),
            None
        );

        // Non-workspace layout (Unknown) with local active thread uses its checkout.
        assert_eq!(
            workspace_folder_with(
                workspace::Here::Unknown,
                || Some("t-wt".into()),
                |h| {
                    assert_eq!(h, &workspace::Here::Thread("t-wt".into()));
                    Some("/repo/.hal/worktrees/feat".into())
                },
                || unreachable!(),
            )
            .as_deref(),
            Some("/repo/.hal/worktrees/feat")
        );

        // Non-workspace layout (Unknown) with remote active thread returns None (never falls back).
        assert_eq!(
            workspace_folder_with(
                workspace::Here::Unknown,
                || Some("remote:srv:r1".into()),
                |_| unreachable!("remote active thread must not resolve folder"),
                || unreachable!("remote active thread must not fall back"),
            ),
            None
        );

        // Non-workspace layout (Unknown) with no active thread falls back to first local project.
        assert_eq!(
            workspace_folder_with(
                workspace::Here::Unknown,
                || None,
                |_| unreachable!(),
                || Some("/repo/first".into()),
            )
            .as_deref(),
            Some("/repo/first")
        );
        // Even first_local_project is guarded against remote paths.
        assert_eq!(
            workspace_folder_with(
                workspace::Here::Unknown,
                || None,
                |_| unreachable!(),
                || Some("remote:srv:/repo".into()),
            ),
            None
        );
    }

    #[test]
    fn remote_phone_pane_never_leaks_desktop_workspace() {
        // Explicit project or pin resolves on the phone; unscoped returns None.
        assert_eq!(remote_pane_folder(Some("/repo/hali"), None).as_deref(), Some("/repo/hali"));
        assert_eq!(remote_pane_folder(None, Some("/repo/pinned")).as_deref(), Some("/repo/pinned"));
        assert_eq!(remote_pane_folder(None, None), None);
        assert_eq!(remote_pane_folder(Some("remote:srv:/repo"), Some("/repo/pinned")), None);
        assert_eq!(remote_pane_folder(None, Some("remote:srv:/repo")), None);

        // Unscoped remote pane syncing leaves place = None without calling desktop workspace_folder().
        let mut tasks = Tasks::default();
        tasks.touch_remote_pane(77);
        assert!(!tasks.sync_remote_place(77));
        assert!(tasks.remote_panes[&77].ui.place_synced);
        assert_eq!(tasks.remote_panes[&77].ui.place, None);
    }

    #[test]
    fn manifest_opts_tasks_panel_and_phone_commands_in() {
        let tasks = Tasks::default();
        let m = tasks.manifest();
        let panel = m.panels.iter().find(|p| p.name == "tasks").expect("tasks panel");
        assert!(panel.form_factors.contains(&FormFactor::Phone));
        assert!(panel.form_factors.contains(&FormFactor::Tablet));
        // The phone lists it with this built-in icon (`src/ui/icons.rs`).
        assert_eq!(panel.icon.as_deref(), Some("circle-check"));
        // Mac-only "open" stays off the phone; phone-worthy commands opt in.
        let open_cmd = m.commands.iter().find(|c| c.name == "open").expect("open command");
        assert!(!open_cmd.form_factors.contains(&FormFactor::Phone));
        for name in ["new", "refresh", "toggle-closed"] {
            let cmd = m.commands.iter().find(|c| c.name == name).expect(name);
            assert!(cmd.form_factors.contains(&FormFactor::Phone), "{name} should opt in");
        }
    }

    #[test]
    fn phone_state_handles_pickers_new_form_and_stays_isolated_from_saved_state() {
        let mut tasks = Tasks::default();
        tasks.handle_phone_action(42, Some("/repo/hali"), None, "open:T-ex6p");
        assert_eq!(tasks.remote_panes[&42].ui.open.as_deref(), Some("T-ex6p"));
        assert_eq!(tasks.remote_panes[&42].ui.project.as_deref(), Some("/repo/hali"));

        // Overlay pickers open, toggle, and close cleanly.
        tasks.handle_phone_action(42, Some("/repo/hali"), None, "picker:status");
        assert_eq!(tasks.remote_panes[&42].picker, Some(phone::PhonePicker::Status));
        tasks.handle_phone_action(42, Some("/repo/hali"), None, "picker:priority");
        assert_eq!(tasks.remote_panes[&42].picker, Some(phone::PhonePicker::Priority));
        tasks.handle_phone_action(42, Some("/repo/hali"), None, "picker-close");
        assert_eq!(tasks.remote_panes[&42].picker, None);

        tasks.handle_phone_action(42, Some("/repo/hali"), None, "toggle-closed");
        assert!(tasks.remote_panes[&42].ui.show_closed);
        tasks.handle_phone_action(42, Some("/repo/hali"), None, "more-closed");
        assert_eq!(tasks.remote_panes[&42].closed_limit, phone::CLOSED_PAGE * 2);
        // Toggling closed off resets closed pagination back to one page.
        tasks.handle_phone_action(42, Some("/repo/hali"), None, "toggle-closed");
        assert!(!tasks.remote_panes[&42].ui.show_closed);
        assert_eq!(tasks.remote_panes[&42].closed_limit, phone::CLOSED_PAGE);
        tasks.handle_phone_action(42, Some("/repo/hali"), None, "sort:updated");
        assert_eq!(tasks.remote_panes[&42].ui.sort, Sort::Updated);

        // New issue form opens, rejects empty title with notice, and cancels cleanly.
        tasks.handle_phone_action(42, Some("/repo/hali"), None, "new-open");
        assert!(tasks.remote_panes[&42].creating);
        tasks.handle_phone_action(42, Some("/repo/hali"), None, "new-create");
        assert!(tasks.remote_panes[&42].ui.notice.is_some());
        tasks.handle_phone_action(42, Some("/repo/hali"), None, "new-cancel");
        assert!(!tasks.remote_panes[&42].creating);
        assert!(tasks.remote_panes[&42].ui.notice.is_none());

        tasks.handle_phone_action(42, Some("/repo/hali"), None, "back");
        assert_eq!(tasks.remote_panes[&42].ui.open, None);
        // Remote panes are ephemeral and never serialized into desktop slot state.
        assert_eq!(tasks.save_state(), None);
    }

    #[test]
    fn remote_pane_evicts_lru_not_lowest_id() {
        let mut tasks = Tasks::default();
        for id in 1..=MAX_REMOTE_PANES as u64 {
            assert!(!tasks.touch_remote_pane(id));
        }
        // Touch view 1 again so view 2 becomes the least-recently-used.
        assert!(!tasks.touch_remote_pane(1));
        assert!(tasks.touch_remote_pane(MAX_REMOTE_PANES as u64 + 1));
        assert!(tasks.remote_panes.contains_key(&1));
        assert!(!tasks.remote_panes.contains_key(&2));
        assert!(tasks.remote_panes.contains_key(&(MAX_REMOTE_PANES as u64 + 1)));
    }

    #[test]
    fn phone_action_before_initial_sync_keeps_open_issue() {
        let mut tasks = Tasks::default();
        // Action arrives right after a hot-reload before `render_phone` has synced `place`.
        tasks.handle_phone_action(99, None, None, "open:T-ex6p");
        let rp = tasks.remote_panes.get_mut(&99).expect("remote pane");
        assert!(!rp.ui.place_synced);
        assert_eq!(rp.ui.open.as_deref(), Some("T-ex6p"));
        // Initial hydration sets `project` without clearing `open`.
        if rp.ui.project != Some("/repo/hali".to_owned()) {
            if rp.ui.place_synced {
                rp.reset_for_place_change();
            }
            rp.ui.project = Some("/repo/hali".to_owned());
        }
        assert_eq!(rp.ui.open.as_deref(), Some("T-ex6p"));
    }

    #[test]
    fn phone_act_suppresses_capability_refusal_notice_and_keeps_other_errors() {
        let mut tasks = Tasks::default();
        tasks.touch_remote_pane(12);
        // Real host refusal wording from `src/processes/grants.rs`.
        tasks.phone_act(
            12,
            Err("The user declined to let this plugin write files from the phone: it must be \
                 allowed on the Mac first (`hal grant ...`)."
                .into()),
        );
        assert_eq!(tasks.remote_panes[&12].ui.notice, None);

        tasks.phone_act(12, Err("disk full".into()));
        assert_eq!(tasks.remote_panes[&12].ui.notice.as_deref(), Some("disk full"));

        tasks.phone_act(12, Ok(()));
        assert_eq!(tasks.remote_panes[&12].ui.notice, None);
    }

    #[test]
    fn phone_inputs_commands_and_failed_write_preserve_drafts() {
        let mut tasks = Tasks::default();
        let view = ViewInfo {
            id: 55,
            surface: "panel:tasks".into(),
            reference: format!("panel:{ID}/tasks"),
            props: String::new(),
            width: 390.,
            height: 800.,
            form_factor: FormFactor::Phone,
            project: None,
            thread: None,
        };
        let input = |id: String, text: &str| InputState {
            id,
            text: text.to_owned(),
            cursor: text.len() as u32,
        };

        tasks.handle_phone_input_changed(&view, &input(phone::phone_filter_id(55), "mobile"));
        tasks.handle_phone_input_changed(&view, &input(phone::phone_new_title_id(55), "New bug"));
        tasks.handle_phone_input_changed(&view, &input(phone::phone_new_desc_id(55), "Details"));
        tasks.handle_phone_input_changed(&view, &input(phone::phone_comment_id(55), "My draft"));
        tasks.handle_phone_input_changed(&view, &input(phone::phone_edit_title_id(55), "Edited"));
        tasks.handle_phone_input_changed(&view, &input(phone::phone_edit_desc_id(55), "New body"));

        let rp = &tasks.remote_panes[&55];
        assert_eq!(rp.ui.filter, "mobile");
        assert_eq!(rp.new_title, "New bug");
        assert_eq!(rp.new_desc, "Details");
        assert_eq!(rp.ui.comment, "My draft");
        assert_eq!(rp.ui.edit_title, "Edited");
        assert_eq!(rp.ui.edit_desc, "New body");

        // Mark `place_synced = true` with `place = None` so `ensure_remote_place` returns `None`
        // without calling host imports: saves/comments must keep drafts & editing mode intact.
        let rp = tasks.remote_panes.get_mut(&55).expect("remote pane");
        rp.ui.place_synced = true;
        rp.ui.open = Some("T-ex6p".into());
        rp.ui.editing = true;

        tasks.phone_save_edit(55, "T-ex6p");
        assert!(tasks.remote_panes[&55].ui.editing, "failed save must keep edit form open");

        tasks.phone_post_comment(55, "T-ex6p");
        assert_eq!(
            tasks.remote_panes[&55].ui.comment, "My draft",
            "failed comment post must preserve draft"
        );

        tasks.handle_phone_command(&view, "new");
        assert!(tasks.remote_panes[&55].creating);
        tasks.handle_phone_command(&view, "toggle-closed");
        assert!(tasks.remote_panes[&55].ui.show_closed);
    }

    #[test]
    fn phone_views_emit_interactive_inputs_overlays_and_paginate_closed() {
        let issue = Issue {
            id: "T-ex6p".into(),
            title: "Phone: plugin panel catalog".into(),
            status: Status::InProgress,
            priority: 2,
            size: 4,
            labels: vec!["mobile".into(), "plugins".into()],
            blocked_by: vec!["T-7ig1".into()],
            created: 1_700_000_000,
            updated: 1_700_003_600,
            description: "Interactive Tasks on the phone.".into(),
            comments: vec![Comment {
                at: 1_700_001_800,
                by: "Alice".into(),
                thread: Some("Design pass".into()),
                text: "Looks crisp.".into(),
                files: Vec::new(),
            }],
        };
        let mut issues = vec![issue];
        for i in 0..60 {
            issues.push(Issue {
                id: format!("T-d{i:03}"),
                title: format!("Closed issue {i}"),
                status: Status::Done,
                priority: 3,
                size: 0,
                labels: Vec::new(),
                blocked_by: Vec::new(),
                created: 1_699_900_000 + i,
                updated: 1_699_950_000 + i,
                description: String::new(),
                comments: Vec::new(),
            });
        }
        issues.push(Issue {
            id: "T-7ig1".into(),
            title: "Plumbing".into(),
            status: Status::Done,
            priority: 2,
            size: 3,
            labels: Vec::new(),
            blocked_by: Vec::new(),
            created: 1_699_900_000,
            updated: 1_699_950_000,
            description: String::new(),
            comments: Vec::new(),
        });
        let repo = RepoData { issues, has_tracker: true, ..RepoData::default() };
        let pane = PaneUi {
            place: Some(main_place("/repo/hali")),
            show_closed: true,
            ..PaneUi::default()
        };

        let list_nodes = phone::list_view(
            7,
            &pane,
            &repo,
            phone::OPEN_PAGE,
            phone::CLOSED_PAGE,
            Some(phone::PhonePicker::Sort),
        )
        .into_nodes();
        assert!(!list_nodes.is_empty());
        assert!(list_nodes.iter().any(|n| matches!(n.kind, NodeKind::TextInput(_))));
        assert!(list_nodes.iter().any(|n| matches!(n.kind, NodeKind::Overlay(_))));
        assert!(list_nodes.iter().any(|n| n.on.iter().any(|h| h.action == "new-open")));
        // Pagination button appears when closed issues exceed CLOSED_PAGE (61 > 40).
        assert!(
            list_nodes.iter().any(|n| n.on.iter().any(|h| h.action == "more-closed")),
            "expected more-closed pagination action"
        );
        // No desktop tooltips emitted on list rows.
        assert!(list_nodes.iter().all(|n| n.tooltip.is_none()));

        let detail_nodes = phone::detail_view_with(
            7,
            &pane,
            &repo,
            "T-ex6p",
            Some(phone::PhonePicker::Status),
            false,
            phone::DetailDates {
                date: |_| "2026-11-28".to_owned(),
                date_time: |_| "2026-11-28 19:00".to_owned(),
            },
        )
        .into_nodes();
        assert!(!detail_nodes.is_empty());
        assert!(detail_nodes.iter().any(|n| matches!(n.kind, NodeKind::TextInput(_))));
        assert!(detail_nodes.iter().any(|n| matches!(n.kind, NodeKind::Overlay(_))));
        assert!(detail_nodes.iter().any(|n| n.on.iter().any(|h| h.action == "start:T-ex6p")));
        assert!(detail_nodes.iter().any(|n| n.on.iter().any(|h| h.action == "done:T-ex6p")));
        assert!(detail_nodes.iter().any(|n| n.on.iter().any(|h| h.action == "comment:T-ex6p")));

        let new_nodes = phone::new_issue_view(7, "Fix layout", None).into_nodes();
        assert!(new_nodes.iter().any(|n| n.on.iter().any(|h| h.action == "new-create")));
        assert!(new_nodes.iter().any(|n| n.on.iter().any(|h| h.action == "new-cancel")));

        // Missing issue, blocked, no-place, and loading views all render cleanly.
        let missing = phone::detail_view_with(
            7,
            &pane,
            &repo,
            "T-nope",
            None,
            false,
            phone::DetailDates { date: |_| String::new(), date_time: |_| String::new() },
        )
        .into_nodes();
        assert!(!missing.is_empty());

        let blocked_repo =
            RepoData { blocked: Some("Access denied".into()), ..RepoData::default() };
        assert!(!phone::empty_view(true, Some(&blocked_repo), None).into_nodes().is_empty());
        assert!(!phone::empty_view(true, None, None).into_nodes().is_empty());
        assert!(!phone::empty_view(false, None, None).into_nodes().is_empty());
        assert!(!phone::loading_view().into_nodes().is_empty());
    }
}
