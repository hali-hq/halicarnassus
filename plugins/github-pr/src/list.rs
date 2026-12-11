//! The list of pull requests: what a pane shows when it isn't showing one
//! (the launcher, or `/` in a pull request). Three tabs: yours, those
//! waiting on your review, and every open one of a repository, searched
//! across all of GitHub or in the repository picked (the scope, kept in
//! `kv`). A box on top opens one by URL, `owner/repo#123`, or a number or
//! branch; with the picker open, an `owner/repo` there picks it.
//!
//! A list shows its stored copy at once (`kv`), and is read again in the
//! background when it's drawn or its pane gets the keyboard and it's
//! [`STALE_SECS`] old, and on `r`. No timer: a list isn't watched. Each
//! pane has its own list: tab, highlight, repository.

use super::*;

/// A list on screen is read again when its pane gets the keyboard and it's
/// older than this.
pub(crate) const STALE_SECS: u64 = 20;
/// How long a `gh repo view` workspace discovery probe may run before we kill
/// it and mark the folder transiently failed (so neither desktop nor phone can
/// hang indefinitely).
pub(crate) const REPO_PROBE_TIMEOUT_SECS: u64 = 15;
/// Lists stored (`kv`, `cache:list:<search>`), the newest.
const STORED_LISTS: usize = 12;
/// Lists kept in memory at most.
const MEMORY_LISTS: usize = 24;
/// `kv` (`cache:` sibling file): prefix for stored lists.
pub(crate) const LIST_PREFIX: &str = "cache:list:";
/// `kv` (`cache:` sibling file): the stored lists' searches, newest first, a line each.
pub(crate) const LIST_INDEX: &str = "cache:list-index";
pub(crate) const LEGACY_LIST_PREFIX: &str = "list:";
pub(crate) const LEGACY_LIST_INDEX: &str = "list-index";
/// Repositories remembered for the picker.
const MAX_SCOPES: usize = 8;
const SCOPES_KEY: &str = "scopes";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ListTab {
    #[default]
    Mine,
    Review,
    Open,
}

impl ListTab {
    const ALL: [ListTab; 3] = [ListTab::Mine, ListTab::Review, ListTab::Open];

    pub(crate) fn name(self) -> &'static str {
        match self {
            ListTab::Mine => "mine",
            ListTab::Review => "review",
            ListTab::Open => "open",
        }
    }

    fn label(self) -> &'static str {
        match self {
            ListTab::Mine => "Mine",
            ListTab::Review => "Review requested",
            ListTab::Open => "Open",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<ListTab> {
        ListTab::ALL.into_iter().find(|t| t.name() == s)
    }

    /// The tab `by` along from this one, round the end.
    fn step(self, by: isize) -> ListTab {
        let at = ListTab::ALL.iter().position(|t| *t == self).unwrap_or(0);
        ListTab::ALL[at.saturating_add_signed(by + 3) % 3]
    }
}

/// How long typing in the search box settles before it searches (ms).
const SEARCH_SETTLE_MS: u32 = 350;
/// Timer token for a list view's search: this, then the view id.
pub(crate) const SEARCH_TIMER: &str = "search:";

/// What a tab searches for in a scope (`None`: all of GitHub), with the
/// words typed in the search box. `None` when there's nothing to search:
/// every open pull request on GitHub isn't a list.
pub(crate) fn search_query(tab: ListTab, scope: Option<&str>, words: &str) -> Option<String> {
    let who = match tab {
        ListTab::Mine => Some("author:@me"),
        ListTab::Review => Some("review-requested:@me"),
        ListTab::Open => None,
    };
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    if who.is_none() && scope.is_none() && words.is_empty() {
        return None;
    }
    let repo = scope.map(|s| format!("repo:{s}"));
    let parts = ["is:pr is:open archived:false"].into_iter().map(str::to_owned);
    let parts = parts.chain(who.map(str::to_owned)).chain(repo);
    let parts = parts.chain((!words.is_empty()).then_some(words));
    Some(parts.chain(["sort:updated-desc".to_owned()]).collect::<Vec<_>>().join(" "))
}

/// One search's results.
#[derive(Default)]
pub(crate) struct List {
    pub(crate) rows: Vec<gh::Row>,
    /// How many matched in all (more than `rows` holds when it's long).
    pub(crate) total: u64,
    /// The read under way: its process, and when it started.
    pub(crate) reading: Option<(String, u64)>,
    pub(crate) error: Option<String>,
    /// When it was last read (Unix seconds; 0: never).
    pub(crate) fetched: u64,
    /// Words typed in the search box: kept in memory only, not in `kv`.
    typed: bool,
}

/// Whether a list pane's repository scope follows its workspace automatically
/// or was explicitly chosen by the user.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ScopeMode {
    #[default]
    Auto,
    Manual,
}

impl ScopeMode {
    pub(crate) fn name(self) -> &'static str {
        match self {
            ScopeMode::Auto => "auto",
            ScopeMode::Manual => "manual",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<ScopeMode> {
        match s {
            "auto" => Some(ScopeMode::Auto),
            "manual" => Some(ScopeMode::Manual),
            _ => None,
        }
    }
}

/// Per-folder `gh repo view` discovery state, shared across desktop lists,
/// phone lists, and background project scans.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RepoProbe {
    InFlight { job_id: String, started: u64 },
    Found(String),
    NoRemote,
    Failed(String),
}

impl RepoProbe {
    pub(crate) fn repo(&self) -> Option<&str> {
        match self {
            RepoProbe::Found(repo) => Some(repo.as_str()),
            _ => None,
        }
    }
}

/// Whether a list view's scope is ready to fetch/display or still waiting on
/// slot binding / in-flight workspace repository discovery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ScopeResolution<'a> {
    Pending,
    Ready { scope: Option<&'a str>, probe_error: Option<&'a str> },
}

/// Whether this pane has captured its workspace folder yet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum FolderState {
    /// Not yet captured (waiting for slot binding or first check).
    #[default]
    Unchecked,
    /// Checked and the workspace has no local folder.
    None,
    /// Bound to this local workspace folder.
    Some(String),
}

impl FolderState {
    pub(crate) fn from_option(folder: Option<String>) -> Self {
        match folder.filter(|f| !f.is_empty()) {
            Some(dir) => Self::Some(dir),
            None => Self::None,
        }
    }

    pub(crate) fn is_unchecked(&self) -> bool {
        matches!(self, Self::Unchecked)
    }

    pub(crate) fn as_deref(&self) -> Option<&str> {
        match self {
            Self::Some(dir) => Some(dir.as_str()),
            Self::Unchecked | Self::None => None,
        }
    }

    pub(crate) fn to_option(&self) -> Option<String> {
        self.as_deref().map(str::to_owned)
    }
}

/// Which cached probe outcomes [`Prs::probe_repo`] should retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProbeRetry {
    /// Passive render or background scan: never retry `Failed` or `NoRemote`.
    Never,
    /// Fresh pane or focus: retry transient `Failed`, keep confirmed `NoRemote`.
    Failed,
    /// Explicit user refresh (`r` / Refresh button): retry `Failed` and `NoRemote`.
    Explicit,
}

/// Lifecycle of a launcher pane's one-shot `gh pr view` branch lookup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LaunchState {
    /// Has not tried looking up the workspace branch's PR yet.
    #[default]
    Idle,
    /// `gh pr view` is in flight for this pane's branch.
    Looking,
    /// Lookup finished (or was skipped/cancelled); don't re-run on redraw.
    Done,
}

/// A pane showing the list.
#[derive(Default)]
pub(crate) struct Ask {
    /// What the search box holds now.
    pub typed: String,
    /// The words searched for: `typed` once typing settles.
    pub search: String,
    /// Counts the box's changes: only the last one's timer searches.
    pub typing: u32,
    /// State of the launcher's branch PR lookup.
    pub launch: LaunchState,
    /// Monotonic token incremented whenever a branch lookup starts or is
    /// cancelled by a manual user action, so late answers never hijack it.
    pub launch_gen: u64,
    /// Why the box's last lookup failed.
    pub error: Option<String>,
    /// What the branch lookup found instead (no pull request for it).
    pub note: Option<String>,
    /// The workspace folder this pane probes and looks up branches in.
    pub folder: FolderState,
    pub tab: ListTab,
    /// Whether `scope` follows this pane's workspace automatically or was
    /// chosen manually by the user.
    pub scope_mode: ScopeMode,
    /// The repository this pane's list searches (`None`: all of GitHub).
    pub scope: Option<String>,
    /// The pull request `/` left for this list, which Esc goes back to.
    pub back: Option<String>,
    /// `/` just swapped it in: it takes the keyboard when drawn.
    pub focus_pending: bool,
    pub selected: usize,
    /// The repository picker is open.
    pub picking: bool,
    /// Pull request waiting on the user to pick a local project for "Review in new thread".
    pub review_target: Option<Key>,
}

impl Ask {
    /// Invalidate any in-flight `gh pr view` branch lookup for this pane.
    pub(crate) fn cancel_branch_lookup(&mut self) {
        if self.launch == LaunchState::Looking {
            self.launch = LaunchState::Done;
        }
        self.launch_gen = self.launch_gen.wrapping_add(1);
    }

    /// Reset launch state so the launcher tries looking up the branch again.
    pub(crate) fn reset_launch(&mut self) {
        self.launch = LaunchState::Idle;
        self.launch_gen = self.launch_gen.wrapping_add(1);
    }
}

pub(crate) fn input_id(pane_key: &str) -> String {
    format!("which-{pane_key}")
}

fn rows_id(pane_key: &str) -> String {
    format!("rows-{pane_key}")
}

impl Prs {
    /// The repositories offered in the scope picker, from `kv`.
    pub(crate) fn load_scope(&mut self) {
        self.scopes = host::kv_get(SCOPES_KEY)
            .map(|s| s.lines().filter(|l| gh::is_repo(l)).map(str::to_owned).collect())
            .unwrap_or_default();
    }

    /// Apply an explicit manual scope choice in memory (marks the pane
    /// [`ScopeMode::Manual`] and invalidates any in-flight branch lookup).
    pub(crate) fn apply_manual_scope(&mut self, view: u64, scope: Option<String>) {
        if let Some(repo) = &scope {
            self.scopes.retain(|s| s != repo);
            self.scopes.insert(0, repo.clone());
            self.scopes.truncate(MAX_SCOPES);
        }
        if let Some(ask) = self.ask_mut(view) {
            ask.scope_mode = ScopeMode::Manual;
            ask.scope = scope;
            ask.selected = 0;
            ask.picking = false;
            ask.cancel_branch_lookup();
        }
    }

    /// Search `scope` (`None`: all of GitHub) in view `view`'s pane (marking it
    /// [`ScopeMode::Manual`]), and remember a chosen repository in the picker
    /// history (`SCOPES_KEY` in `kv`).
    pub(crate) fn set_scope(&mut self, view: u64, scope: Option<String>) {
        let remember_repo = scope.is_some();
        self.apply_manual_scope(view, scope);
        if remember_repo {
            host::kv_set(SCOPES_KEY, Some(&self.scopes.join("\n")));
        }
        host::request_render();
    }

    /// Resolve whether view `view`'s pane is ready to query and display a list,
    /// or is still waiting on slot binding or workspace repo discovery.
    pub(crate) fn scope_resolution(&self, view: u64) -> ScopeResolution<'_> {
        if !self.bound(view) {
            return ScopeResolution::Pending;
        }
        let Some(ask) = self.ask(view) else {
            return ScopeResolution::Pending;
        };
        if ask.scope_mode == ScopeMode::Manual {
            return ScopeResolution::Ready { scope: ask.scope.as_deref(), probe_error: None };
        }
        if let Some(scope) = ask.scope.as_deref() {
            return ScopeResolution::Ready { scope: Some(scope), probe_error: None };
        }
        let Some(folder) = ask.folder.as_deref() else {
            return ScopeResolution::Ready { scope: None, probe_error: None };
        };
        match self.repo_probes.get(folder) {
            Some(RepoProbe::Found(repo)) => {
                ScopeResolution::Ready { scope: Some(repo.as_str()), probe_error: None }
            }
            Some(RepoProbe::NoRemote) => ScopeResolution::Ready { scope: None, probe_error: None },
            Some(RepoProbe::Failed(err)) => {
                ScopeResolution::Ready { scope: None, probe_error: Some(err.as_str()) }
            }
            Some(RepoProbe::InFlight { .. }) | None => ScopeResolution::Pending,
        }
    }

    /// Copy an already-discovered folder repository onto an unresolved `Auto`
    /// pane without touching global `kv`.
    pub(crate) fn apply_resolved_scope(&mut self, view: u64) {
        let found = self
            .ask(view)
            .filter(|a| a.scope_mode == ScopeMode::Auto && a.scope.is_none())
            .and_then(|a| a.folder.as_deref())
            .and_then(|f| self.repo_probes.get(f)?.repo())
            .map(str::to_owned);
        if let Some(repo) = found
            && let Some(ask) = self.ask_mut(view)
        {
            ask.scope = Some(repo);
        }
    }

    /// The search a list view shows now (`None` while scope resolution is
    /// pending or when the tab + scope has no query).
    pub(crate) fn query_of(&self, view: u64) -> Option<String> {
        let ScopeResolution::Ready { scope, .. } = self.scope_resolution(view) else {
            return None;
        };
        let ask = self.ask(view)?;
        search_query(ask.tab, scope, &ask.search)
    }

    /// Read the list view `view` shows: never read, or `force`d. Gated on slot
    /// binding and scope resolution so unresolved `Auto` panes never fetch a
    /// stale/global repository.
    pub(crate) fn fetch_view_list(&mut self, view: u64, force: bool) {
        let Some(query) = self.query_of(view) else { return };
        let typed = self.ask(view).is_some_and(|a| !a.search.is_empty());
        self.fetch_list(&query, typed, force);
    }

    /// Read a list: never read, or `force`d. A `typed` search isn't stored.
    #[cfg_attr(
        dylint_lib = "hal_lints",
        expect(
            non_local_effect_before_unhandled_error,
            reason = "while waiting for the process grant the pane says so; a list closed meanwhile has nowhere to show the error"
        )
    )]
    fn fetch_list(&mut self, query: &str, typed: bool, force: bool) {
        let now = host::now();
        let list = self.lists.entry(query.to_owned()).or_insert_with(|| {
            if typed { List { typed, ..List::default() } } else { stored_list(query) }
        });
        if let Some((id, started)) = list.reading.clone() {
            if now < started + GIVE_UP_SECS {
                self.tick_at(started + GIVE_UP_SECS);
                return;
            }
            process::kill(&id);
            process::forget(&id);
            self.jobs.remove(&id);
            list.reading = None;
            list.fetched = now;
            list.error = Some("GitHub didn't answer within a minute.".into());
        }
        // Stale: read again (`render_list` asks, so switching to an old tab
        // or repository reads it; `fetched` bounds it).
        let stale = list.fetched > 0 && now >= list.fetched + STALE_SECS;
        if (list.fetched > 0 && !force && !stale) || self.waiting {
            return;
        }
        let result = self.spawn(gh::search_args(query), "", Job::List(query.to_owned()));
        let Some(list) = self.lists.get_mut(query) else { return };
        match result {
            Ok(id) => {
                list.reading = Some((id, now));
                self.tick_at(now + GIVE_UP_SECS);
            }
            Err(_) if self.waiting => {}
            Err(err) => {
                list.error = Some(err);
                list.fetched = host::now();
            }
        }
    }

    /// `gh` answered a list's search.
    pub(crate) fn listed(&mut self, id: &str, query: &str, out: &str, ok: bool) {
        let Some(list) = self.lists.get_mut(query) else { return };
        if list.reading.as_ref().is_none_or(|(reading, _)| reading != id) {
            return;
        }
        list.reading = None;
        list.fetched = host::now();
        match gh::parse_search(out) {
            Ok((rows, total)) if ok => {
                let changed = list.rows != rows || list.total != total;
                if !list.typed {
                    remember(LIST_PREFIX, LIST_INDEX, STORED_LISTS, query, changed.then_some(out));
                }
                list.rows = rows;
                list.total = total;
                list.error = None;
            }
            Ok(_) => list.error = Some(gh::failure(out)),
            Err(err) => list.error = Some(err),
        }
        // Remember the repositories seen, for the picker (not a search's:
        // it may be anyone's).
        let seen: Vec<String> =
            if list.typed { Vec::new() } else { list.rows.iter().map(|r| r.key.slug()).collect() };
        for repo in seen {
            if !self.scopes.contains(&repo) && self.scopes.len() < MAX_SCOPES {
                self.scopes.push(repo);
            }
        }
        let last = list.rows.len().saturating_sub(1);
        for ask in self.panes.values_mut().filter_map(|p| p.ask.as_mut()) {
            if search_query(ask.tab, ask.scope.as_deref(), &ask.search).as_deref() == Some(query) {
                ask.selected = ask.selected.min(last);
            }
        }
        if self.lists.len() > MEMORY_LISTS {
            let mut ages: Vec<(u64, String)> = self
                .lists
                .iter()
                .filter(|(q, l)| q.as_str() != query && l.reading.is_none())
                .map(|(q, l)| (l.fetched, q.clone()))
                .collect();
            ages.sort();
            let extra = self.lists.len() - MEMORY_LISTS;
            for (_, q) in ages.into_iter().take(extra) {
                self.lists.remove(&q);
            }
        }
        self.rebuild_pr_thread_map();
    }

    /// Mark cached lists stale (after merging a PR, so going back refreshes).
    pub(crate) fn mark_lists_stale(&mut self) {
        for list in self.lists.values_mut() {
            if list.fetched > 0 {
                list.fetched = 1;
            }
        }
    }

    /// `gh` answered which repository a checkout is.
    pub(crate) fn repo_found(&mut self, id: &str, folder: &str, out: &str, ok: bool) {
        if self.finish_repo_probe(id, folder, out, ok) {
            self.rebuild_pr_thread_map();
        }
    }

    /// Pure state transition for a completed `gh repo view` job. Updates only
    /// originating [`ScopeMode::Auto`] panes for `folder` without writing
    /// global `kv` `"scope"`. Returns whether a repository slug was found.
    pub(crate) fn finish_repo_probe(
        &mut self,
        id: &str,
        folder: &str,
        out: &str,
        ok: bool,
    ) -> bool {
        if let Some(RepoProbe::InFlight { job_id, .. }) = self.repo_probes.get(folder)
            && job_id != id
        {
            return false;
        }
        if !matches!(self.repo_probes.get(folder), Some(RepoProbe::InFlight { .. }) | None) {
            return false;
        }
        let repo = out.lines().map(str::trim).find(|l| gh::is_repo(l)).filter(|_| ok);
        if let Some(repo) = repo {
            let repo = repo.to_owned();
            self.repo_probes.insert(folder.to_owned(), RepoProbe::Found(repo.clone()));
            if !self.scopes.iter().any(|s| s == &repo) {
                self.scopes.insert(0, repo.clone());
                self.scopes.truncate(MAX_SCOPES);
            }
            for ask in self.panes.values_mut().filter_map(|p| p.ask.as_mut()) {
                if ask.scope_mode == ScopeMode::Auto
                    && ask.scope.is_none()
                    && ask.folder.as_deref() == Some(folder)
                {
                    ask.scope = Some(repo.clone());
                }
            }
            return true;
        }
        let state = if gh::is_no_remote_error(out) {
            RepoProbe::NoRemote
        } else {
            RepoProbe::Failed(gh::failure(out))
        };
        self.repo_probes.insert(folder.to_owned(), state);
        false
    }

    /// Expire a timed-out `gh repo view` probe for `folder`, calling `on_kill`
    /// with the hung job id. Returns whether one expired.
    pub(crate) fn expire_repo_probe_with(
        &mut self,
        folder: &str,
        now: u64,
        mut on_kill: impl FnMut(&str),
    ) -> bool {
        let expired = match self.repo_probes.get(folder) {
            Some(RepoProbe::InFlight { job_id, started })
                if now >= started + REPO_PROBE_TIMEOUT_SECS =>
            {
                Some(job_id.clone())
            }
            _ => None,
        };
        let Some(job_id) = expired else { return false };
        on_kill(&job_id);
        self.jobs.remove(&job_id);
        self.repo_probes.insert(
            folder.to_owned(),
            RepoProbe::Failed("Timed out finding this workspace's repository.".into()),
        );
        true
    }

    /// Expire all timed-out `gh repo view` probes.
    pub(crate) fn expire_repo_probes_with(
        &mut self,
        now: u64,
        mut on_kill: impl FnMut(&str),
    ) -> bool {
        let folders: Vec<String> = self
            .repo_probes
            .iter()
            .filter(|(_, state)| {
                matches!(state, RepoProbe::InFlight { started, .. } if now >= started + REPO_PROBE_TIMEOUT_SECS)
            })
            .map(|(folder, _)| folder.clone())
            .collect();
        let mut changed = false;
        for folder in folders {
            changed |= self.expire_repo_probe_with(&folder, now, &mut on_kill);
        }
        changed
    }

    /// Expire any timed-out `gh repo view` probes and kill their host processes.
    pub(crate) fn expire_repo_probes(&mut self, now: u64) -> bool {
        self.expire_repo_probes_with(now, |id| {
            process::kill(id);
            process::forget(id);
        })
    }

    /// Whether `folder` needs a new `gh repo view` probe now, returning the
    /// deadline to wait on if one is already in flight.
    pub(crate) fn probe_action(&self, folder: &str, retry: ProbeRetry) -> ProbeAction {
        if folder.is_empty() || self.waiting {
            return ProbeAction::Skip;
        }
        match self.repo_probes.get(folder) {
            Some(RepoProbe::Found(_)) => ProbeAction::Skip,
            Some(RepoProbe::InFlight { started, .. }) => {
                ProbeAction::WaitUntil(*started + REPO_PROBE_TIMEOUT_SECS)
            }
            Some(RepoProbe::NoRemote) => {
                if retry == ProbeRetry::Explicit {
                    ProbeAction::Start
                } else {
                    ProbeAction::Skip
                }
            }
            Some(RepoProbe::Failed(_)) => {
                if retry == ProbeRetry::Never {
                    ProbeAction::Skip
                } else {
                    ProbeAction::Start
                }
            }
            None => ProbeAction::Start,
        }
    }

    /// Whether a refresh or focus action on `view` should retry repo discovery
    /// for its folder rather than fetching with an unresolved scope.
    pub(crate) fn retryable_auto_folder(&self, view: u64, retry: ProbeRetry) -> Option<String> {
        if retry == ProbeRetry::Never {
            return None;
        }
        if !self.bound(view) {
            return None;
        }
        let folder = self
            .ask(view)
            .filter(|a| a.scope_mode == ScopeMode::Auto && a.scope.is_none())
            .and_then(|a| a.folder.as_deref())?;
        let should_retry = matches!(
            (retry, self.repo_probes.get(folder)),
            (ProbeRetry::Failed, Some(RepoProbe::Failed(_)))
                | (ProbeRetry::Explicit, Some(RepoProbe::Failed(_) | RepoProbe::NoRemote) | None)
        );
        should_retry.then(|| folder.to_owned())
    }

    /// A list view's pane got the keyboard: retry a failed auto-discovery probe
    /// or read its list if it's old. Never bypasses the pending-scope gate.
    pub(crate) fn list_focused(&mut self, view: u64) {
        self.expire_repo_probes(host::now());
        if let Some(folder) = self.retryable_auto_folder(view, ProbeRetry::Failed) {
            self.probe_repo(&folder, ProbeRetry::Failed);
            host::request_render();
            return;
        }
        let Some(query) = self.query_of(view) else { return };
        let stale = self
            .lists
            .get(&query)
            .is_some_and(|l| l.fetched > 0 && host::now() >= l.fetched + STALE_SECS);
        if stale {
            self.fetch_view_list(view, true);
        }
    }

    /// Compute `(pending, scope, probe_error, cached_list)` for drawing `view`,
    /// guaranteeing cached rows from another repo are never exposed while
    /// scope resolution is pending.
    pub(crate) fn list_draw_state(
        &self,
        view: u64,
    ) -> (bool, Option<&str>, Option<&str>, Option<&List>) {
        let Some(ask) = self.ask(view) else {
            return (true, None, None, None);
        };
        match self.scope_resolution(view) {
            ScopeResolution::Pending => (true, None, None, None),
            ScopeResolution::Ready { scope, probe_error } => {
                let list =
                    search_query(ask.tab, scope, &ask.search).and_then(|q| self.lists.get(&q));
                (false, scope, probe_error, list)
            }
        }
    }

    /// Draw a pane showing the list. `showing`: the pull request it showed
    /// before `/`, if any.
    pub(crate) fn render_list(&mut self, view: &ViewInfo, showing: Option<&str>) -> El {
        self.expire_repo_probes(host::now());
        if self.bound(view.id) {
            if let Some(folder) = self.ask(view.id).and_then(|a| a.folder.to_option()) {
                self.probe_repo(&folder, ProbeRetry::Never);
            }
            self.apply_resolved_scope(view.id);
            self.fetch_view_list(view.id, false);
        }
        let pane_key = self.panes.key(view.id);
        // Schedule an initial background thread scan once so linked-thread badges populate.
        if !self.list_scanned {
            self.list_scanned = true;
            self.schedule_thread_scan(0);
        }
        let review_projects = self
            .ask(view.id)
            .and_then(|a| a.review_target.as_ref())
            .map(|k| self.candidate_projects(&k.slug()))
            .unwrap_or_default();
        let Some(ask) = self.ask(view.id) else { return div() };
        let (pending, scope, probe_error, list) = self.list_draw_state(view.id);
        let keys = self.keys.as_deref().unwrap_or_default();
        let place = Place {
            scope,
            scopes: &self.scopes,
            waiting: self.waiting,
            pending,
            probe_error,
            linked_threads: &self.pr_to_thread,
            review_projects: &review_projects,
        };
        draw(&pane_key, ask, list, &place, showing, keys)
    }

    /// Ask `gh` which repository the checkout `folder` is, with a bounded
    /// timeout ([`REPO_PROBE_TIMEOUT_SECS`]). Passive renders skip `NoRemote`
    /// and `Failed`; focus/new-pane retries `Failed`; explicit refresh (`r`)
    /// retries both `Failed` and `NoRemote`.
    #[cfg_attr(
        dylint_lib = "hal_lints",
        expect(
            non_local_effect_before_unhandled_error,
            reason = "while waiting for the process grant the pane says so"
        )
    )]
    pub(crate) fn probe_repo(&mut self, folder: &str, retry: ProbeRetry) {
        let now = host::now();
        self.expire_repo_probe_with(folder, now, |id| {
            process::kill(id);
            process::forget(id);
        });
        match self.probe_action(folder, retry) {
            ProbeAction::Skip => return,
            ProbeAction::WaitUntil(deadline) => {
                self.tick_at(deadline);
                return;
            }
            ProbeAction::Start => {}
        }
        match self.spawn(gh::repo_args(), folder, Job::Repo(folder.to_owned())) {
            Ok(job_id) => {
                self.repo_probes
                    .insert(folder.to_owned(), RepoProbe::InFlight { job_id, started: now });
                self.tick_at(now + REPO_PROBE_TIMEOUT_SECS);
            }
            Err(_) if self.waiting => {}
            Err(err) => {
                host::log(&format!("can't tell {folder}'s repository: {err}"));
                self.repo_probes.insert(folder.to_owned(), RepoProbe::Failed(err));
            }
        }
    }

    /// An action from a list view.
    pub(crate) fn list_action(&mut self, view: u64, verb: &str, arg: &str) {
        match verb {
            "list-tab" => {
                if let Some(ask) = self.ask_mut(view)
                    && let Some(tab) = ListTab::parse(arg)
                {
                    ask.tab = tab;
                    ask.selected = 0;
                    ask.cancel_branch_lookup();
                }
            }
            "list-pick" => {
                if let Some(ask) = self.ask_mut(view) {
                    ask.selected = arg.parse().unwrap_or(0);
                }
                self.open_selected(view, false);
                return;
            }
            "scope" => {
                if let Some(ask) = self.ask_mut(view) {
                    ask.picking = !ask.picking;
                }
            }
            "scope-set" => {
                self.set_scope(view, Some(arg.to_owned()).filter(|a| gh::is_repo(a)));
                return;
            }
            "list-refresh" => {
                self.expire_repo_probes(host::now());
                if let Some(folder) = self.retryable_auto_folder(view, ProbeRetry::Explicit) {
                    self.probe_repo(&folder, ProbeRetry::Explicit);
                } else {
                    self.fetch_view_list(view, true);
                }
            }
            _ => return,
        }
        host::request_render();
    }

    /// A key, in a list view that has the keyboard itself.
    pub(crate) fn list_key(&mut self, view: u64, name: &str) {
        match name {
            "summary" => self.list_action(view, "list-tab", ListTab::Mine.name()),
            "timeline" => self.list_action(view, "list-tab", ListTab::Review.name()),
            "code" => self.list_action(view, "list-tab", ListTab::Open.name()),
            "next-tab" | "prev-tab" => {
                let by = if name == "next-tab" { 1 } else { -1 };
                if let Some(tab) = self.ask(view).map(|a| a.tab.step(by)) {
                    self.list_action(view, "list-tab", tab.name());
                }
            }
            "next-file" | "list-down" => self.step(view, 1),
            "prev-file" | "list-up" => self.step(view, -1),
            "show-file" => self.open_selected(view, false),
            "web" => self.open_selected(view, true),
            "review-thread" => self.review_selected_in_thread(view),
            "refresh" => self.list_action(view, "list-refresh", ""),
            "scope" => self.list_action(view, "scope", ""),
            "other" => host::focus_input(&input_id(&self.panes.key(view))),
            "list-back" => {
                if self.ask(view).is_some_and(|a| a.review_target.is_some()) {
                    if let Some(ask) = self.ask_mut(view) {
                        ask.review_target = None;
                    }
                    self.sync_list_keys();
                    host::request_render();
                } else {
                    self.list_back(view);
                }
            }
            _ => {}
        }
    }

    /// Move the highlight.
    fn step(&mut self, view: u64, by: isize) {
        let len = self.query_of(view).and_then(|q| self.lists.get(&q)).map_or(0, |l| l.rows.len());
        let pane_key = self.panes.key(view);
        let Some(ask) = self.ask_mut(view) else { return };
        if len == 0 {
            return;
        }
        ask.selected = ask.selected.saturating_add_signed(by).min(len - 1);
        host::scroll_to_child(&rows_id(&pane_key), ask.selected as u32);
        host::request_render();
    }

    /// Open the highlighted pull request here, or (`web`) on GitHub.
    fn open_selected(&mut self, view: u64, web: bool) {
        let Some(ask) = self.ask(view) else { return };
        let selected = ask.selected;
        let row = self.query_of(view).and_then(|q| self.lists.get(&q)?.rows.get(selected).cloned());
        let Some(row) = row else { return };
        if web {
            host::open_url(&row.key.url());
            return;
        }
        let shown = reference_of(view);
        if self.elsewhere.contains(&view) {
            // Another computer's list: that computer's layout places the
            // pull request.
            self.open(&row.key, true);
            return;
        }
        self.leave_list(view);
        self.show_instead(view, &shown, &row.key, true);
    }

    /// Open the highlighted PR's linked thread, or start a review worktree thread.
    fn review_selected_in_thread(&mut self, view: u64) {
        let Some(ask) = self.ask(view) else { return };
        let selected = ask.selected;
        let row = self.query_of(view).and_then(|q| self.lists.get(&q)?.rows.get(selected).cloned());
        let Some(row) = row else { return };
        let name = row.key.to_string();
        if let Some((thread_id, _)) = self.pr_to_thread.get(&name).cloned() {
            host::open(&Ref::thread(thread_id).as_string(), Placement::Auto);
            return;
        }
        self.start_review_in_thread(view, &row.key, true);
    }

    /// A key typed in a list view's box (it takes ↑↓, ↩ and Esc).
    pub(crate) fn list_input_key(&mut self, view: &ViewInfo, key: &str, text: &str) {
        let text = text.trim();
        let keys = self.keys.as_deref().unwrap_or_default();
        for name in ["next-tab", "prev-tab"] {
            if keys_of(keys, name).iter().any(|k| k == key) {
                self.list_key(view.id, name);
                return;
            }
        }
        let picking = self.ask(view.id).is_some_and(|a| a.picking);
        match key {
            "down" => self.step(view.id, 1),
            "up" => self.step(view.id, -1),
            "enter" if picking && gh::is_repo(text) => {
                host::set_input_text(&input_id(&self.panes.key(view.id)), "");
                self.searched(view.id, "");
                self.set_scope(view.id, Some(text.to_owned()));
            }
            "enter" if picking => {}
            // Typed but not searched yet: search now; else open the pick.
            "enter" if self.ask(view.id).is_some_and(|a| a.search != text) => {
                self.searched(view.id, text);
            }
            "enter" => self.open_selected(view.id, false),
            "escape" if !text.is_empty() => {
                host::set_input_text(&input_id(&self.panes.key(view.id)), "");
                self.searched(view.id, "");
            }
            "escape" if self.ask(view.id).is_some_and(|a| a.picking) => {
                self.list_action(view.id, "scope", "");
            }
            // Out of the box: the list's keys (j/k, 1 2 3, s, Esc) work.
            "escape" => host::focus_view_itself(view.id),
            _ => {}
        }
    }

    /// Whether `input` is the search box of view `view`'s list.
    pub(crate) fn is_list_input(&self, view: u64, input: &str) -> bool {
        let pane_key = self.panes.key(view);
        input.strip_prefix("which-").is_some_and(|raw| self.panes.resolve_key(raw) == pane_key)
    }

    /// The search box's text changed: search once typing settles (not
    /// while it holds a repository for the picker).
    pub(crate) fn list_input_changed(&mut self, view: u64, text: &str) {
        let Some(ask) = self.ask_mut(view) else { return };
        text.trim().clone_into(&mut ask.typed);
        if !ask.typed.is_empty() {
            ask.cancel_branch_lookup();
        }
        ask.typing = ask.typing.wrapping_add(1);
        if !ask.picking && ask.typed != ask.search {
            host::set_timer(SEARCH_SETTLE_MS, &format!("{SEARCH_TIMER}{view}:{}", ask.typing));
        }
    }

    /// A search timer fired (`<view>:<change>`): if nothing was typed in
    /// that view since, search what's typed.
    pub(crate) fn search_settled(&mut self, token: &str) {
        let Some((view, typing)) = token.split_once(':') else { return };
        let (Ok(view), Ok(typing)) = (view.parse::<u64>(), typing.parse::<u32>()) else { return };
        let Some(ask) = self.ask(view) else { return };
        if !ask.picking && ask.typing == typing {
            let typed = ask.typed.clone();
            self.searched(view, &typed);
        }
    }

    /// Show the list `words` find in `view` (none: the tab's own list).
    fn searched(&mut self, view: u64, words: &str) {
        let Some(ask) = self.ask_mut(view) else { return };
        words.clone_into(&mut ask.typed);
        if !words.is_empty() {
            ask.cancel_branch_lookup();
        }
        if ask.search == words {
            return;
        }
        words.clone_into(&mut ask.search);
        ask.selected = 0;
        let pane_key = self.panes.key(view);
        host::scroll_to_child(&rows_id(&pane_key), 0);
        host::request_render();
    }
}

/// Decision for whether [`Prs::probe_repo`] should start a probe, wait on an
/// in-flight probe's deadline, or skip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProbeAction {
    Skip,
    WaitUntil(u64),
    Start,
}

/// A list as stored the last time GitHub's answer changed (`kv`,
/// `cache:list:<search>`: when, a line break, the answer), or an empty one.
fn stored_list(query: &str) -> List {
    let stored = host::kv_get(&format!("{LIST_PREFIX}{query}"));
    let parsed = stored.as_deref().and_then(|s| s.split_once('\n')).and_then(|(when, out)| {
        let (rows, total) = gh::parse_search(out).ok()?;
        Some(List { rows, total, fetched: when.parse().unwrap_or(0), ..List::default() })
    });
    parsed.unwrap_or_default()
}

// ---- Drawing ------------------------------------------------------------------------

/// Where the lists stand, for drawing one.
pub(crate) struct Place<'a> {
    pub(crate) scope: Option<&'a str>,
    pub(crate) scopes: &'a [String],
    /// The user hasn't yet let the plugin run `gh`.
    pub(crate) waiting: bool,
    /// Waiting on slot binding or workspace repo discovery (must not show rows
    /// from another repo while pending).
    pub(crate) pending: bool,
    /// Auto-discovery failed transiently and fell back to All of GitHub.
    pub(crate) probe_error: Option<&'a str>,
    /// `owner/repo#n` → `(thread_id, title)`.
    pub(crate) linked_threads: &'a HashMap<String, (String, String)>,
    /// Candidate projects when picking where to start "Review in new thread".
    pub(crate) review_projects: &'a [(String, String)],
}

fn key_label(keys: &[(&'static str, Vec<String>)], name: &str) -> String {
    match keys_of(keys, name).first().map(String::as_str) {
        Some("tab") => hal_sdk::util::pretty_keys("tab"),
        Some(k) => k.to_owned(),
        None => String::new(),
    }
}

fn draw_header(
    ask: &Ask,
    list: Option<&List>,
    place: &Place<'_>,
    showing: Option<&str>,
    keys: &[(&'static str, Vec<String>)],
) -> El {
    let scope_label = if place.pending {
        "Finding repository…".to_owned()
    } else {
        place.scope.unwrap_or("All of GitHub").to_owned()
    };
    let scope_button = div()
        .min_w_0()
        .flex_row()
        .items_center()
        .gap(6.)
        .px(8.)
        .py(4.)
        .rounded(6.)
        .text_sm()
        .text_color("text-muted")
        .when(ask.picking, |d| d.bg("surface"))
        .hover(|s| s.bg("surface-hover").text_color("text"))
        .tooltip(format!("Which repositories ({})", key_label(keys, "scope")))
        .on_click("scope")
        .child(icon("folder").size(13.).flex_none())
        .child(div().min_w_0().truncate().child(scope_label))
        .child(
            icon(if ask.picking { "chevron-down" } else { "chevron-right" }).size(11.).flex_none(),
        );
    let refreshing = place.pending || list.is_some_and(|l| l.reading.is_some());
    let back = showing.map(|pr| {
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(4.)
            .px(6.)
            .py(3.)
            .rounded(6.)
            .text_sm()
            .text_color("text-muted")
            .hover(|s| s.bg("surface-hover").text_color("text"))
            .tooltip(format!("Back to {pr} (Esc)"))
            .on_click("list-back")
            .child(format!("← #{}", pr.rsplit_once('#').map_or(pr, |(_, n)| n)))
    });
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(8.)
        .when_some(back, El::child)
        .child(crate::issues::view::switch(false))
        .child(div().flex_1().min_w(0.))
        .child(scope_button)
        .child(if refreshing {
            div().flex_none().size(24.).flex_row().items_center().justify_center().child(spinner())
        } else {
            icon_button("refresh")
                .flex_none()
                .tooltip(format!("Refresh ({})", key_label(keys, "refresh")))
                .on_click("list-refresh")
        })
}

fn draw_status(ask: &Ask, place: &Place<'_>) -> Option<El> {
    let (line, color, busy) = if place.waiting {
        ("Waiting for you to let Pull requests run gh.".to_owned(), "warning", false)
    } else if ask.launch == LaunchState::Looking {
        ("Looking for this branch's pull request…".to_owned(), "text-muted", true)
    } else if let Some(error) = &ask.error {
        (error.clone(), "danger", false)
    } else if let Some(err) = place.probe_error {
        (
            format!("Couldn't find this workspace's repository: {err} Showing all of GitHub."),
            "warning",
            false,
        )
    } else {
        (ask.note.clone()?, "text-faint", false)
    };
    Some(
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(8.)
            .when(busy, |d| d.child(div().flex_none().child(spinner())))
            .child(div().flex_1().min_w_0().child(sel_text(line).text_xs().text_color(color))),
    )
}

fn draw_body(
    pane_key: &str,
    ask: &Ask,
    list: Option<&List>,
    place: &Place<'_>,
    keys: &[(&'static str, Vec<String>)],
) -> El {
    if place.pending {
        let msg = if place.waiting {
            "Waiting for permission to run gh…"
        } else {
            "Finding this workspace's repository…"
        };
        return view::message(msg, None);
    }
    match (search_query(ask.tab, place.scope, &ask.search), list) {
        (None, _) => view::message(
            "Pick a repository to list its open pull requests, or search.",
            Some(&format!(
                "{} picks one; Mine and Review requested search all of GitHub.",
                key_label(keys, "scope")
            )),
        ),
        (Some(_), None) => view::message("Reading the list…", None),
        (Some(_), Some(list)) => rows(pane_key, ask, list, place.linked_threads),
    }
}

fn draw_search_field(
    pane_key: &str,
    ask: &Ask,
    scope: Option<&str>,
    keys: &[(&'static str, Vec<String>)],
) -> El {
    let placeholder = if ask.picking {
        "owner/repo to list"
    } else {
        match ask.tab {
            ListTab::Mine => "Search your pull requests",
            ListTab::Review => "Search pull requests waiting on your review",
            ListTab::Open if scope.is_some() => "Search this repository's pull requests",
            ListTab::Open => "Search open pull requests on GitHub",
        }
    };
    // The box takes ↑↓ ↩ Esc, and the tab keys, so Tab switches tabs there too.
    let tab_keys = [keys_of(keys, "next-tab"), keys_of(keys, "prev-tab")].concat();
    let intercepted: Vec<&str> = ["enter", "escape", "up", "down"]
        .into_iter()
        .chain(tab_keys.iter().map(String::as_str))
        .collect();
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(10.)
        .py(6.)
        .rounded(8.)
        .bg("surface")
        .border_1()
        .border_color("border-strong")
        .child(icon("search").size(14.).text_color("text-faint"))
        .child(div().flex_1().min_w_0().text_sm().child(
            text_input(input_id(pane_key), placeholder).max_lines(1).intercept(&intercepted),
        ))
}

fn draw_tabs(active: ListTab) -> El {
    div()
        .flex_none()
        .self_start()
        .with(Style::MaxW(Length::Fraction(1.)))
        .flex_row()
        .flex_wrap()
        .gap(2.)
        .p(2.)
        .rounded(8.)
        .bg("surface")
        .children(ListTab::ALL.iter().map(|tab| {
            let on = *tab == active;
            div()
                .px(10.)
                .py(4.)
                .rounded(6.)
                .text_sm()
                .nowrap()
                .when(on, |d| d.bg("surface-raised").text_color("text").medium())
                .when(!on, |d| d.text_color("text-muted").hover(|s| s.text_color("text")))
                .on_click(format!("list-tab:{}", tab.name()))
                .child(tab.label())
        }))
}

pub(crate) fn draw(
    pane_key: &str,
    ask: &Ask,
    list: Option<&List>,
    place: &Place<'_>,
    showing: Option<&str>,
    keys: &[(&'static str, Vec<String>)],
) -> El {
    let (scope, scopes) = (place.scope, place.scopes);
    let key = |name: &str| key_label(keys, name);
    let head = draw_header(ask, list, place, showing, keys);
    let field = draw_search_field(pane_key, ask, scope, keys);
    let status = draw_status(ask, place);
    let picker = ask.picking.then(|| picker(scope, scopes, place.pending));
    let review_picker = ask
        .review_target
        .as_ref()
        .map(|target| review_project_picker(target, place.review_projects));
    let tabs = draw_tabs(ask.tab);
    let body = draw_body(pane_key, ask, list, place, keys);
    let hints = format!(
        "↑↓ {} {}  ·  {} open  ·  {} thread  ·  {} search  ·  {} or {} {} {} tabs  ·  {} repository  ·  {} GitHub  ·  {} refresh{}",
        key("next-file"),
        key("prev-file"),
        hal_sdk::util::pretty_keys("enter"),
        key("review-thread"),
        key("other"),
        key("next-tab"),
        key("summary"),
        key("timeline"),
        key("code"),
        key("scope"),
        key("web"),
        key("refresh"),
        showing.map(|pr| format!("  ·  Esc back to {pr}")).unwrap_or_default(),
    );
    div()
        .size_full()
        .flex_col()
        .child(
            div()
                .flex_none()
                .flex_col()
                .gap(10.)
                .px(16.)
                .pt(14.)
                .pb(10.)
                .child(head)
                .child(field)
                .when_some(status, El::child)
                .when_some(picker, El::child)
                .when_some(review_picker, El::child)
                .child(tabs),
        )
        .child(div().flex_1().min_h_0().flex_col().border_t(1.).border_color("border").child(body))
        .child(
            div()
                .flex_none()
                .px(16.)
                .py(5.)
                .border_t(1.)
                .border_color("border")
                .text_xs()
                .text_color("text-faint")
                .truncate()
                .child(hints),
        )
}

fn picker(scope: Option<&str>, scopes: &[String], pending: bool) -> El {
    let option = |label: &str, action: String, on: bool| {
        div()
            .flex_row()
            .items_center()
            .gap(8.)
            .px(8.)
            .py(4.)
            .rounded(6.)
            .text_sm()
            .when(on, |d| d.bg("selection"))
            .when(!on, |d| d.hover(|s| s.bg("surface-hover")))
            .on_click(action)
            .child(
                icon(if on { "check" } else { "circle" })
                    .size(12.)
                    .flex_none()
                    .text_color("text-faint"),
            )
            .child(div().flex_1().min_w_0().truncate().child(label.to_owned()))
    };
    div()
        .flex_none()
        .flex_col()
        .gap(2.)
        .p(6.)
        .rounded(8.)
        .border_1()
        .border_color("border")
        .child(option("All of GitHub", "scope-set:".into(), !pending && scope.is_none()))
        .children(scopes.iter().map(|repo| {
            option(repo, format!("scope-set:{repo}"), !pending && scope == Some(repo.as_str()))
        }))
        .child(
            text(format!(
                "Or type owner/repo in the box and press {}.",
                hal_sdk::util::pretty_keys("enter")
            ))
            .text_xs()
            .text_color("text-faint")
            .px(8.)
            .py(4.),
        )
}

fn review_project_picker(target: &Key, projects: &[(String, String)]) -> El {
    view::project_picker_card(
        format!("Review {target} in a new worktree thread"),
        format!("Pick a project folder to run `gh pr checkout {}` in:", target.number),
        "Open this repository as a project first to start a review thread.",
        projects,
        "review-thread-start",
        "review-thread-cancel",
        true,
    )
}

fn rows(
    pane_key: &str,
    ask: &Ask,
    list: &List,
    linked_threads: &HashMap<String, (String, String)>,
) -> El {
    if let Some(error) = &list.error
        && list.rows.is_empty()
    {
        return view::message("Couldn't read the list.", Some(error));
    }
    // A refresh that failed over rows read before: say so above them.
    let failed = list.error.as_ref().map(|error| {
        sel_text(format!("Couldn't read it again: {error}"))
            .text_xs()
            .text_color("danger")
            .px(16.)
            .py(6.)
    });
    if list.rows.is_empty() {
        return if list.fetched == 0 {
            view::message("Reading the list…", None)
        } else if ask.search.is_empty() {
            view::message("No open pull requests here.", None)
        } else {
            view::message(&format!("No open pull requests match “{}”.", ask.search), None)
        };
    }
    let more = (list.total > list.rows.len() as u64).then(|| {
        text(format!("The newest {} of {}.", list.rows.len(), list.total))
            .text_xs()
            .text_color("text-faint")
            .px(16.)
            .py(8.)
    });
    div()
        .id(rows_id(pane_key))
        .flex_1()
        .min_h_0()
        .scroll_y()
        .py(4.)
        .flex_col()
        .when_some(failed, El::child)
        .children(list.rows.iter().enumerate().map(|(ix, row)| {
            let linked =
                linked_threads.get(&row.key.to_string()).map(|(id, t)| (id.as_str(), t.as_str()));
            row_el(ix, row, ix == ask.selected, linked)
        }))
        .when_some(more, El::child)
}

fn row_el(ix: usize, row: &gh::Row, picked: bool, linked: Option<(&str, &str)>) -> El {
    let (glyph, color) = match (row.draft, row.checks) {
        (true, _) => ("circle-dashed", "text-faint"),
        (_, Some(gh::CheckState::Failed)) => ("circle-x", "danger"),
        (_, Some(gh::CheckState::Running)) => ("circle-half", "warning"),
        (_, Some(gh::CheckState::Passed)) => ("circle-check", "success"),
        _ => ("git-branch", "text-faint"),
    };
    let review = row.review.map(|v| match v {
        gh::Verdict::Approved => ("Approved", "success"),
        gh::Verdict::ChangesRequested => ("Changes requested", "danger"),
        _ => ("Review required", "text-muted"),
    });
    let meta = format!(
        "{} #{}  ·  {}  ·  {}{}",
        row.key.slug(),
        row.key.number,
        row.author,
        when(row.updated),
        if row.draft { "  ·  draft" } else { "" }
    );
    let thread_col = match linked {
        Some((thread_id, title)) => div()
            .flex_none()
            .max_w(180.)
            .flex_row()
            .items_center()
            .gap(4.)
            .pl(7.)
            .pr(4.)
            .py(3.)
            .rounded(6.)
            .bg("surface")
            .border_1()
            .border_color("border")
            .text_xs()
            .text_color("text-muted")
            .hover(|s| s.bg("surface-hover").text_color("text"))
            .tooltip(format!("Open linked thread: {title}"))
            .on_click(format!("open-thread:{thread_id}"))
            .child(icon("message").size(11.).text_color("accent").flex_none())
            .child(text(title.to_owned()).truncate())
            .child(
                div()
                    .flex_none()
                    .p(2.)
                    .rounded(4.)
                    .text_color("text-faint")
                    .hover(|s| s.bg("surface-raised").text_color("text"))
                    .tooltip("Unlink thread")
                    .on_click(format!("unlink-thread:{thread_id}|{}", row.key))
                    .child(icon("x").size(10.)),
            ),
        None => div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(4.)
            .px(7.)
            .py(3.)
            .rounded(6.)
            .border_1()
            .border_color("border")
            .text_xs()
            .text_color("text-muted")
            .hover(|s| s.bg("surface-hover").text_color("text"))
            .tooltip(format!("Review in new thread (gh pr checkout {})", row.key.number))
            .on_click(format!("review-thread:{}", row.key))
            .child(icon("plus").size(11.).flex_none())
            .child("Review"),
    };
    div()
        .flex_none()
        .w_full()
        .flex_row()
        .items_center()
        .gap(10.)
        .px(16.)
        .py(7.)
        .when(picked, |d| d.bg("selection"))
        .when(!picked, |d| d.hover(|s| s.bg("surface-hover")))
        .on_click(format!("list-pick:{ix}"))
        .child(icon(glyph).size(14.).text_color(color).flex_none())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_col()
                .gap(2.)
                .child(text(row.title.clone()).text_sm().truncate())
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(8.)
                        .text_xs()
                        .child(div().min_w_0().truncate().text_color("text-muted").child(meta))
                        .when_some(review, |d, (label, color)| {
                            d.child(text(label).text_color(color).flex_none())
                        }),
                ),
        )
        .child(thread_col)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searches() {
        assert_eq!(
            search_query(ListTab::Mine, None, "").as_deref(),
            Some("is:pr is:open archived:false author:@me sort:updated-desc")
        );
        assert_eq!(
            search_query(ListTab::Review, Some("o/r"), "").as_deref(),
            Some("is:pr is:open archived:false review-requested:@me repo:o/r sort:updated-desc")
        );
        assert_eq!(
            search_query(ListTab::Open, Some("o/r"), "").as_deref(),
            Some("is:pr is:open archived:false repo:o/r sort:updated-desc")
        );
        assert_eq!(search_query(ListTab::Open, None, "  "), None);
    }

    #[test]
    fn searches_typed_words() {
        assert_eq!(
            search_query(ListTab::Mine, None, "  fix   drafts ").as_deref(),
            Some("is:pr is:open archived:false author:@me fix drafts sort:updated-desc")
        );
        // Words alone search all of GitHub's open pull requests.
        assert_eq!(
            search_query(ListTab::Open, None, "keep message").as_deref(),
            Some("is:pr is:open archived:false keep message sort:updated-desc")
        );
    }

    fn dummy_row(slug: &str, number: u64, title: &str) -> gh::Row {
        gh::Row {
            key: Key::parse(&format!("{slug}#{number}")).unwrap(),
            title: title.into(),
            author: "alice".into(),
            head: "feat".into(),
            updated: 0,
            draft: false,
            checks: None,
            review: None,
        }
    }

    fn seeded_list(row: gh::Row) -> List {
        List { rows: vec![row], total: 1, reading: None, error: None, fetched: 100, typed: false }
    }

    #[test]
    fn pr_first_open_gates_cached_repo_a_until_repo_b_probe_resolves() {
        let mut plugin = Prs { scopes: vec!["acme/repo-a".into()], ..Default::default() };
        let query_a = search_query(ListTab::Mine, Some("acme/repo-a"), "").unwrap();
        plugin.lists.insert(query_a, seeded_list(dummy_row("acme/repo-a", 11, "Repo A Secret PR")));
        let query_b = search_query(ListTab::Mine, Some("acme/repo-b"), "").unwrap();
        plugin
            .lists
            .insert(query_b.clone(), seeded_list(dummy_row("acme/repo-b", 22, "Repo B PR")));

        // Frame 1: fresh launcher pane in repo B before slot is bound.
        let view = 10;
        plugin.panes.get_or_default(view).ask = Some(Ask::default());
        assert_eq!(plugin.scope_resolution(view), ScopeResolution::Pending);
        assert_eq!(plugin.query_of(view), None);
        // Drawn output while pending shows loading message and never leaks repo A rows,
        // while keeping the scope picker interactive.
        plugin.ask_mut(view).unwrap().picking = true;
        let (pending, scope, probe_err, list) = plugin.list_draw_state(view);
        assert!(pending && scope.is_none() && probe_err.is_none() && list.is_none());
        let rendered = format!(
            "{:?}",
            draw(
                "view-10",
                plugin.ask(view).unwrap(),
                list,
                &Place {
                    scope,
                    scopes: &plugin.scopes,
                    waiting: false,
                    pending,
                    probe_error: probe_err,
                    linked_threads: &plugin.pr_to_thread,
                    review_projects: &[],
                },
                None,
                &[],
            )
        );
        assert!(rendered.contains("Finding this workspace's repository"));
        assert!(rendered.contains("All of GitHub"));
        assert!(rendered.contains("scope-set:"));
        assert!(!rendered.contains("Repo A Secret PR"));

        // Frame 2: slot binds, workspace folder is repo B, repo B probe is in flight,
        // and branch PR lookup returns no PR. Still must NOT query or show repo A!
        plugin.panes.bind(view, "pane-2".into());
        {
            let ask = plugin.ask_mut(view).unwrap();
            ask.folder = FolderState::Some("/src/repo-b".into());
            ask.launch = LaunchState::Looking;
            ask.launch_gen = 1;
        }
        // Saving mid-lookup (`LaunchState::Looking`) must NOT persist `launched: true`.
        let mid_save = plugin.save_panes_json();
        let mut mid_reloaded = Prs::default();
        mid_reloaded.restore_panes_json(&mid_save);
        assert_eq!(
            mid_reloaded.panes.by_slot("pane-2").unwrap().ask.as_ref().unwrap().launch,
            LaunchState::Idle
        );

        plugin.repo_probes.insert(
            "/src/repo-b".into(),
            RepoProbe::InFlight { job_id: "gh-1".into(), started: 200 },
        );
        // Branch has no PR.
        let no_pr = "No pull request is open for the branch “main” here.";
        assert_eq!(
            plugin.finish_branch_resolve(
                crate::LaunchTarget {
                    slot: "pane-2".into(),
                    shown: "hal.github-pr:new".into(),
                    generation: 1,
                },
                None,
                no_pr,
                no_pr,
                |_| true,
            ),
            None
        );
        assert_eq!(plugin.ask(view).unwrap().note.as_deref(), Some(no_pr));
        assert_eq!(plugin.scope_resolution(view), ScopeResolution::Pending);
        assert_eq!(plugin.query_of(view), None);
        assert!(plugin.retryable_auto_folder(view, ProbeRetry::Explicit).is_none());
        let (pending, scope, _, list) = plugin.list_draw_state(view);
        assert!(pending && scope.is_none() && list.is_none());

        // Repo B probe finishes -> scopes only this Auto pane to repo B!
        assert!(plugin.finish_repo_probe("gh-1", "/src/repo-b", "acme/repo-b\n", true));
        assert_eq!(plugin.ask(view).unwrap().scope_mode, ScopeMode::Auto);
        assert_eq!(plugin.ask(view).unwrap().scope.as_deref(), Some("acme/repo-b"));
        assert_eq!(plugin.query_of(view).as_deref(), Some(query_b.as_str()));
        let (pending, scope, _, list) = plugin.list_draw_state(view);
        assert!(!pending);
        assert_eq!(scope, Some("acme/repo-b"));
        assert_eq!(list.unwrap().rows[0].title, "Repo B PR");
    }

    #[test]
    fn manual_override_during_probe_wins_and_survives_reload() {
        let mut plugin = Prs::default();
        let view = 11;
        plugin.panes.bind(view, "pane-5".into());
        plugin.panes.get_or_default(view).ask = Some(Ask {
            folder: FolderState::Some("/src/repo-b".into()),
            launch: LaunchState::Looking,
            launch_gen: 1,
            ..Ask::default()
        });
        plugin.repo_probes.insert(
            "/src/repo-b".into(),
            RepoProbe::InFlight { job_id: "gh-2".into(), started: 300 },
        );

        // User picks "All of GitHub" while probe is still in flight.
        plugin.apply_manual_scope(view, None);
        assert_eq!(plugin.ask(view).unwrap().scope_mode, ScopeMode::Manual);
        assert_eq!(plugin.ask(view).unwrap().scope, None);
        assert_eq!(plugin.ask(view).unwrap().launch, LaunchState::Done);
        assert_eq!(
            plugin.scope_resolution(view),
            ScopeResolution::Ready { scope: None, probe_error: None }
        );

        // Probe completes later -> must NOT overwrite the Manual pane!
        assert!(plugin.finish_repo_probe("gh-2", "/src/repo-b", "acme/repo-b\n", true));
        assert_eq!(plugin.ask(view).unwrap().scope_mode, ScopeMode::Manual);
        assert_eq!(plugin.ask(view).unwrap().scope, None);

        // Survives save_state -> init reload.
        let saved = plugin.save_panes_json();
        let mut reloaded = Prs::default();
        reloaded.restore_panes_json(&saved);
        let ask = reloaded.panes.by_slot("pane-5").unwrap().ask.as_ref().unwrap();
        assert_eq!(ask.scope_mode, ScopeMode::Manual);
        assert_eq!(ask.scope, None);
        assert_eq!(ask.folder.as_deref(), Some("/src/repo-b"));
        assert_eq!(ask.launch, LaunchState::Done);
    }

    #[test]
    fn legacy_saved_lists_restore_as_manual() {
        let legacy = r#"{"panes":{
            "pane-3":{"list":"review","scope":"acme/old"},
            "pane-4":{"list":"mine"}
        }}"#;
        let mut plugin = Prs::default();
        plugin.restore_panes_json(legacy);

        let p3 = plugin.panes.by_slot("pane-3").unwrap().ask.as_ref().unwrap();
        assert_eq!(p3.tab, ListTab::Review);
        assert_eq!(p3.scope_mode, ScopeMode::Manual);
        assert_eq!(p3.scope.as_deref(), Some("acme/old"));

        let p4 = plugin.panes.by_slot("pane-4").unwrap().ask.as_ref().unwrap();
        assert_eq!(p4.tab, ListTab::Mine);
        assert_eq!(p4.scope_mode, ScopeMode::Manual);
        assert_eq!(p4.scope, None);
    }

    #[test]
    fn slash_from_pr_scopes_fresh_list_to_pr_repo_and_preserves_existing_manual_scope() {
        let mut plugin = Prs::default();
        let view = 20;
        plugin.panes.bind(view, "pane-7".into());

        // Fresh pane with no Ask yet -> scopes straight to repo C in Auto mode.
        plugin.prepare_other_list(view, "acme/repo-c#42".into(), || Some("/src/repo-b".into()));
        let ask = plugin.ask(view).unwrap();
        assert_eq!(ask.scope_mode, ScopeMode::Auto);
        assert_eq!(ask.scope.as_deref(), Some("acme/repo-c"));
        assert_eq!(ask.back.as_deref(), Some("acme/repo-c#42"));
        assert!(ask.focus_pending);

        // User manually chooses "All of GitHub", opens a PR in repo D, and hits `/` again -> keeps Manual scope!
        plugin.apply_manual_scope(view, None);
        plugin.prepare_other_list(view, "acme/repo-d#9".into(), || Some("/src/repo-b".into()));
        let ask = plugin.ask(view).unwrap();
        assert_eq!(ask.scope_mode, ScopeMode::Manual);
        assert_eq!(ask.scope, None);
        assert_eq!(ask.back.as_deref(), Some("acme/repo-d#9"));
    }

    #[test]
    fn a_pane_another_computer_mounted_resolves_without_a_slot() {
        let mut plugin = Prs::default();
        let (local, remote) = (40, 41);
        for view in [local, remote] {
            plugin.panes.get_or_default(view).ask =
                Some(Ask { folder: FolderState::Some("/src/app".into()), ..Ask::default() });
        }
        plugin.repo_probes.insert("/src/app".into(), RepoProbe::Found("o/app".into()));
        // A local pane waits for its slot; a paired computer's never gets one.
        plugin.elsewhere.insert(remote);
        assert_eq!(plugin.scope_resolution(local), ScopeResolution::Pending);
        assert_eq!(
            plugin.scope_resolution(remote),
            ScopeResolution::Ready { scope: Some("o/app"), probe_error: None }
        );
        assert!(!plugin.bound(local));
        assert!(plugin.bound(remote));
    }

    #[test]
    fn repo_probe_timeout_transient_retry_and_confirmed_no_remote() {
        let mut plugin = Prs::default();
        let view = 30;
        plugin.panes.bind(view, "pane-8".into());
        plugin.panes.get_or_default(view).ask =
            Some(Ask { folder: FolderState::Some("/src/slow".into()), ..Ask::default() });
        plugin.jobs.insert("gh-9".into(), Job::Repo("/src/slow".into()));
        plugin.repo_probes.insert(
            "/src/slow".into(),
            RepoProbe::InFlight { job_id: "gh-9".into(), started: 100 },
        );

        // Before deadline: still pending.
        let mut killed = Vec::new();
        assert!(!plugin.expire_repo_probes_with(114, |id| killed.push(id.to_owned())));
        assert!(killed.is_empty());
        assert_eq!(plugin.scope_resolution(view), ScopeResolution::Pending);

        // At deadline (100 + 15): kills hung job and unblocks list with fallback + error.
        assert!(plugin.expire_repo_probes_with(115, |id| killed.push(id.to_owned())));
        assert_eq!(killed, vec!["gh-9"]);
        assert!(!plugin.jobs.contains_key("gh-9"));
        assert!(matches!(
            plugin.scope_resolution(view),
            ScopeResolution::Ready { scope: None, probe_error: Some(_) }
        ));
        // Passive render does NOT spin, while focus and explicit refresh retry!
        assert_eq!(plugin.probe_action("/src/slow", ProbeRetry::Never), ProbeAction::Skip);
        assert_eq!(plugin.probe_action("/src/slow", ProbeRetry::Failed), ProbeAction::Start);
        assert_eq!(plugin.probe_action("/src/slow", ProbeRetry::Explicit), ProbeAction::Start);
        assert_eq!(
            plugin.retryable_auto_folder(view, ProbeRetry::Explicit).as_deref(),
            Some("/src/slow")
        );
        assert_eq!(
            plugin.retryable_auto_folder(view, ProbeRetry::Failed).as_deref(),
            Some("/src/slow")
        );

        // Stale exit of timed-out job after retry started is ignored.
        plugin.repo_probes.insert(
            "/src/slow".into(),
            RepoProbe::InFlight { job_id: "gh-10".into(), started: 120 },
        );
        assert!(!plugin.finish_repo_probe("gh-9", "/src/slow", "acme/stale\n", true));
        assert!(matches!(
            plugin.repo_probes.get("/src/slow"),
            Some(RepoProbe::InFlight { job_id, .. }) if job_id == "gh-10"
        ));

        // Transient network failure -> retryable on focus/refresh, not spinning passively.
        assert!(!plugin.finish_repo_probe(
            "gh-10",
            "/src/slow",
            "dial tcp: lookup api.github.com: no such host",
            false
        ));
        assert!(matches!(plugin.repo_probes.get("/src/slow"), Some(RepoProbe::Failed(_))));
        assert_eq!(plugin.probe_action("/src/slow", ProbeRetry::Never), ProbeAction::Skip);
        assert_eq!(plugin.probe_action("/src/slow", ProbeRetry::Failed), ProbeAction::Start);
        assert_eq!(
            plugin.retryable_auto_folder(view, ProbeRetry::Explicit).as_deref(),
            Some("/src/slow")
        );

        // Confirmed no-remote -> unblocks cleanly to All of GitHub, never spins on render/focus,
        // but explicit refresh (`r`) can re-probe in case the user added a remote.
        plugin.repo_probes.insert(
            "/src/local-only".into(),
            RepoProbe::InFlight { job_id: "gh-11".into(), started: 130 },
        );
        assert!(!plugin.finish_repo_probe(
            "gh-11",
            "/src/local-only",
            "none of the git remotes configured for this repository point to a known GitHub host",
            false
        ));
        assert_eq!(plugin.repo_probes.get("/src/local-only"), Some(&RepoProbe::NoRemote));
        plugin.ask_mut(view).unwrap().folder = FolderState::Some("/src/local-only".into());
        assert_eq!(
            plugin.scope_resolution(view),
            ScopeResolution::Ready { scope: None, probe_error: None }
        );
        assert_eq!(plugin.probe_action("/src/local-only", ProbeRetry::Never), ProbeAction::Skip);
        assert_eq!(plugin.probe_action("/src/local-only", ProbeRetry::Failed), ProbeAction::Skip);
        assert_eq!(
            plugin.probe_action("/src/local-only", ProbeRetry::Explicit),
            ProbeAction::Start
        );
        assert_eq!(plugin.retryable_auto_folder(view, ProbeRetry::Failed), None);
        assert_eq!(
            plugin.retryable_auto_folder(view, ProbeRetry::Explicit).as_deref(),
            Some("/src/local-only")
        );
    }

    #[test]
    fn branch_resolve_targets_offscreen_pane_quietly_and_discards_after_manual_action() {
        let mut plugin = Prs::default();
        let view = 40;
        plugin.panes.bind(view, "pane-10".into());
        plugin.list_views.insert(view);
        plugin.panes.get_or_default(view).ask = Some(Ask {
            folder: FolderState::Some("/src/repo-b".into()),
            launch: LaunchState::Looking,
            launch_gen: 1,
            ..Ask::default()
        });
        let target = crate::LaunchTarget {
            slot: "pane-10".into(),
            shown: "hal.github-pr:new".into(),
            generation: 1,
        };
        let pr_key = Key::parse("acme/repo-b#7").unwrap();

        // 1. Offscreen workspace switch: view unmounted (`sync_views(&[], ...)`), slot survives -> quiet replacement!
        plugin.panes.sync_views(&[], crate::ID);
        assert_eq!(plugin.panes.view_for_slot("pane-10"), None);
        assert_eq!(
            plugin.finish_branch_resolve(target, Some(pr_key.clone()), "", "", |_| true),
            Some((
                "pane-10".into(),
                "hal.github-pr:new".into(),
                "hal.github-pr:acme/repo-b#7".into(),
                false,
            ))
        );

        // 2. Active focused pane -> replacement keeps focus (`true`).
        let view2 = 41;
        plugin.panes.bind(view2, "pane-10".into());
        plugin.list_views.insert(view2);
        {
            let ask = plugin.ask_mut(view2).unwrap();
            ask.launch = LaunchState::Looking;
            ask.launch_gen = 2;
        }
        let target2 = crate::LaunchTarget {
            slot: "pane-10".into(),
            shown: "hal.github-pr:new".into(),
            generation: 2,
        };
        assert_eq!(
            plugin.finish_branch_resolve(target2, Some(pr_key.clone()), "", "", |v| v == view2),
            Some((
                "pane-10".into(),
                "hal.github-pr:new".into(),
                "hal.github-pr:acme/repo-b#7".into(),
                true,
            ))
        );

        // 3. Manual action during lookup (scope override) cancels late branch resolution.
        {
            let ask = plugin.ask_mut(view2).unwrap();
            ask.launch = LaunchState::Looking;
            ask.launch_gen = 3;
        }
        let stale_target = crate::LaunchTarget {
            slot: "pane-10".into(),
            shown: "hal.github-pr:new".into(),
            generation: 3,
        };
        plugin.apply_manual_scope(view2, Some("acme/other".into()));
        assert_eq!(
            plugin.finish_branch_resolve(stale_target, Some(pr_key), "", "", |_| true),
            None
        );

        // 4. Non-git workspace error suppresses raw git stderr in `ask.note`.
        {
            let ask = plugin.ask_mut(view2).unwrap();
            ask.launch = LaunchState::Looking;
            ask.note = None;
            ask.launch_gen = 4;
        }
        let non_git_target = crate::LaunchTarget {
            slot: "pane-10".into(),
            shown: "hal.github-pr:new".into(),
            generation: 4,
        };
        let git_err = "failed to run git: fatal: not a git repository (or any of the parent directories): .git";
        assert_eq!(
            plugin.finish_branch_resolve(non_git_target, None, git_err, git_err, |_| true),
            None
        );
        assert_eq!(plugin.ask(view2).unwrap().note, None);
    }
}
