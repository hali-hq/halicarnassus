//! Conversation drawer section (`hal.conversation/drawer`) and header summary
//! for linked pull requests.
//!
//! Each conversation links to pull requests in two ways:
//! - the pull request for the branch checked out in its working tree (resolved
//!   with `gh pr view --json url` on non-default branches), and
//! - pull request URLs or `gh pr checkout` commands found incrementally in its
//!   transcript.
//!
//! Transcript scanning and branch lookups never run inside `render`: a
//! debounced timer runs them once a thread settles, and rebuilds the plugin's
//! `pr_to_thread` lookup table so list rows and PR panes read linked threads
//! in O(1).

use std::collections::{HashMap, HashSet};

use hal_sdk::{
    interests::{self, Interest, Topic},
    *,
};

use crate::{
    GIVE_UP_SECS, Job, PrState, Prs,
    gh::{self, Key, Pr, State, Verdict},
    stored_pr, threads,
    view::verdict_look,
};

/// Where the conversation mounts its drawer's sections.
pub(crate) const POINT: &str = "hal.conversation/drawer";
pub(crate) const SECTION: &str = "section";
pub(crate) const SUMMARY: &str = "summary";
/// Debounce before scanning transcripts after items stream or a turn ends.
pub(crate) const THREAD_SETTLE_MS: u32 = 1200;
/// Maximum non-drawer threads whose transcripts are scanned per timer tick, so
/// opening the PR list with many threads never stalls the main thread.
const NON_DRAWER_SCAN_BUDGET: usize = 4;
/// How recent a thread's activity must be for the PR list to scan its
/// transcript for links (seconds). Older threads' histories stay on disk:
/// scanning all of them loaded every transcript into memory.
pub(crate) const LIST_SCAN_RECENT_SECS: u64 = 7 * 24 * 60 * 60;
/// Transcript items fetched per thread per tick: a thread with thousands of
/// shell commands took ~0.4 s in one call (their output comes with them).
const SCAN_ITEMS_PER_TICK: usize = 100;
/// Re-arm delay when more non-drawer threads still need an initial scan.
const SCAN_BATCH_MS: u32 = 50;

/// Tracked pull-request link state for one thread.
#[derive(Default)]
pub(crate) struct ThreadLinks {
    pub transcript: threads::TranscriptLinks,
    /// Pull request for the thread's checked-out branch, if any.
    pub branch_pr: Option<Key>,
    /// Pull request this plugin started the thread for (review / conflict
    /// resolution), kept even while the worktree is still being created.
    pub pinned_pr: Option<Key>,
    /// The `(dir, branch)` last resolved (even if no PR existed), so we don't
    /// re-run `gh pr view` until the branch moves or the user refreshes.
    pub checked_branch: Option<(String, String)>,
    /// In-flight `gh pr view` lookup: `(job_id, started, dir, branch)`.
    pub resolving: Option<(String, u64, String, String)>,
    /// Transcript or branch needs scanning on the next settle pass.
    pub dirty: bool,
    /// Initial transcript scan has run at least once.
    pub scanned: bool,
}

/// Whether the user explicitly dismissed `(thread, pr_name)` (case-insensitive
/// on the repository/PR name so URL casing differences never bypass unlink).
pub(crate) fn is_dismissed(dismissed: &[(String, String)], thread: &str, pr_name: &str) -> bool {
    dismissed.iter().any(|(t, p)| t == thread && p.eq_ignore_ascii_case(pr_name))
}

impl ThreadLinks {
    /// High-confidence pull requests linked to this thread: its branch's PR,
    /// any pinned PR created by this plugin, and `gh pr create` / `gh pr checkout`
    /// calls in the same repo (newest first, deduplicated).
    pub(crate) fn strong_keys(&self, repo: Option<&str>) -> Vec<Key> {
        let mut out = Vec::new();
        if let Some(key) = &self.branch_pr {
            out.push(key.clone());
        }
        if let Some(key) = &self.pinned_pr
            && !out.contains(key)
        {
            out.push(key.clone());
        }
        for key in self.transcript.strong_resolved(repo).into_iter().rev() {
            if !out.contains(&key) {
                out.push(key);
            }
        }
        out
    }

    /// Pull requests linked to this thread (strong links first, then same-repo
    /// user prose mentions newest first), excluding any link the user dismissed.
    pub(crate) fn linked_keys(
        &self,
        repo: Option<&str>,
        thread: &str,
        dismissed: &[(String, String)],
    ) -> Vec<Key> {
        let mut out: Vec<Key> = self
            .strong_keys(repo)
            .into_iter()
            .filter(|k| !is_dismissed(dismissed, thread, &k.to_string()))
            .collect();
        for key in self.transcript.mentioned_resolved(repo).into_iter().rev() {
            if !out.contains(&key) && !is_dismissed(dismissed, thread, &key.to_string()) {
                out.push(key);
            }
        }
        out
    }
}

/// Branches where we skip automatic `gh pr view` lookups on mount (users rarely
/// open a PR from a repo's default branch, and Refresh still checks explicitly).
fn is_default_branch(branch: &str) -> bool {
    matches!(branch, "main" | "master")
}

impl Prs {
    /// Render the conversation drawer's section or header summary view.
    pub(crate) fn render_drawer_view(&mut self, view: &ViewInfo) -> El {
        let thread = prop(view, "thread").filter(|t| !t.is_empty());
        if let Some(thread) = &thread {
            // Only subscribe this view to what it reads; `Topic::ThreadItems`
            // stays plugin-wide (via `declare`) so `on_host_event` debounces it
            // rather than redrawing every conversation header at 60 Hz.
            interests::subscribe_view(
                view.id,
                &[
                    Interest::all(Topic::Plugins),
                    Interest::threads(Topic::Threads, [thread.as_str()]),
                ],
            );
            if self.drawer_threads.insert(thread.clone()) {
                self.declare();
            }
        }
        let Some(thread) = thread else {
            return div();
        };
        let (keys, branch_pr, looking) = self.thread_prs(&thread);
        match view.surface.as_str() {
            SUMMARY => draw_summary(&keys, &self.prs),
            _ => draw_section(&thread, &keys, &self.prs, branch_pr.as_ref(), looking),
        }
    }

    /// The pull requests linked to `thread` (see [`ThreadLinks::linked_keys`]),
    /// its branch's, and whether its branch's is being looked up. Schedules
    /// the scans that find them, and reads those never read.
    pub(crate) fn thread_prs(&mut self, thread: &str) -> (Vec<Key>, Option<Key>, bool) {
        let thread = thread.to_owned();
        let now = host::now();
        self.expire_branch_lookup(&thread, now);
        let loc = host::thread_location(&thread);
        let needs_scan = {
            let entry = self.thread_links.entry(thread.clone()).or_default();
            let branch_changed = match loc
                .as_ref()
                .and_then(|l| l.branch.as_ref().map(|b| (l.dir.as_str(), b.as_str())))
            {
                Some((_, branch)) if is_default_branch(branch) => entry.branch_pr.is_some(),
                Some((dir, branch)) => {
                    entry.checked_branch.as_deref_pair() != Some((dir, branch))
                        && entry
                            .resolving
                            .as_ref()
                            .is_none_or(|(_, _, d, b)| d.as_str() != dir || b.as_str() != branch)
                }
                None => entry.branch_pr.is_some(),
            };
            if (!entry.scanned || branch_changed) && !entry.dirty {
                entry.dirty = true;
                true
            } else {
                false
            }
        };
        if needs_scan {
            self.schedule_thread_scan(0);
        }
        let repo = self.repo_for_thread(&thread);
        let keys = self.thread_links.get(&thread).map_or_else(Vec::new, |links| {
            links.linked_keys(repo.as_deref(), &thread, &self.dismissed_links)
        });
        let branch_pr = self
            .thread_links
            .get(&thread)
            .and_then(|l| l.branch_pr.clone())
            .filter(|k| !is_dismissed(&self.dismissed_links, &thread, &k.to_string()));
        let looking = self.thread_links.get(&thread).is_some_and(|l| l.resolving.is_some());
        // Hydrate linked PRs from kv (instant), expire hung reads, and fetch
        // any never-fetched ones.
        let mut to_fetch = Vec::new();
        for key in &keys {
            let name = key.to_string();
            if !self.prs.contains_key(&name) {
                self.prs.insert(name.clone(), stored_pr(&name));
            }
            self.expire_pr_read(&name, now);
            if let Some(st) = self.prs.get_mut(&name) {
                st.last_shown = now;
                if st.fetched == 0 && st.reading.is_none() && !self.waiting {
                    to_fetch.push(key.clone());
                }
            }
        }
        for key in to_fetch {
            self.fetch(&key);
            if !self.waiting {
                self.tick_at(now + GIVE_UP_SECS);
            }
        }
        (keys, branch_pr, looking)
    }

    /// Expire any timed-out branch lookup on `thread`, recording its branch as
    /// checked so it stops retrying until Refresh or a branch change.
    pub(crate) fn expire_branch_lookup(&mut self, thread: &str, now: u64) -> bool {
        let Some(entry) = self.thread_links.get_mut(thread) else { return false };
        let Some(started) = entry.resolving.as_ref().map(|(_, s, _, _)| *s) else {
            return false;
        };
        if now < started + GIVE_UP_SECS {
            return false;
        }
        if let Some((id, _, dir, branch)) = entry.resolving.take() {
            process::kill(&id);
            process::forget(&id);
            self.jobs.remove(&id);
            entry.checked_branch = Some((dir, branch));
            return true;
        }
        false
    }

    /// Expire any hung branch lookups or drawer-only PR fetches (called on the
    /// `tick` timer so timeouts fire even without an unrelated redraw).
    pub(crate) fn expire_drawer_timeouts(&mut self) -> bool {
        let now = host::now();
        let mut changed = false;
        let ids: Vec<String> = self
            .thread_links
            .iter()
            .filter(|(_, l)| l.resolving.is_some())
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            changed |= self.expire_branch_lookup(&id, now);
        }
        let reading_prs: Vec<String> = self
            .prs
            .iter()
            .filter(|(_, st)| st.reading.is_some())
            .map(|(name, _)| name.clone())
            .collect();
        for name in reading_prs {
            changed |= self.expire_pr_read(&name, now);
        }
        changed
    }

    /// Names of pull requests currently referenced by on-screen drawer views
    /// (kept out of `forget_closed`'s memory eviction).
    pub(crate) fn drawer_pr_names(&self) -> std::collections::HashSet<String> {
        let mut names = std::collections::HashSet::new();
        for thread in &self.drawer_threads {
            let repo = self.repo_for_thread(thread);
            if let Some(links) = self.thread_links.get(thread) {
                for key in links.linked_keys(repo.as_deref(), thread, &self.dismissed_links) {
                    names.insert(key.to_string());
                }
            }
        }
        names
    }

    /// Arm a single debounced timer for scanning dirty threads.
    pub(crate) fn schedule_thread_scan(&mut self, ms: u32) {
        if self.thread_settling.is_none() {
            let token = timer_token("threads");
            host::set_timer(ms, &token);
            self.thread_settling = Some(token);
        }
    }

    /// Mark a thread dirty (its items changed or a turn ended) if we track it.
    pub(crate) fn mark_thread_dirty(&mut self, thread: &str) {
        if let Some(entry) = self.thread_links.get_mut(thread) {
            entry.dirty = true;
            self.schedule_thread_scan(THREAD_SETTLE_MS);
        } else if self.any_list() {
            self.schedule_thread_scan(THREAD_SETTLE_MS);
        }
    }

    /// Run pending transcript scans and branch PR lookups, then refresh the
    /// `pr_to_thread` lookup table. Drawer threads are always processed first;
    /// non-drawer transcript scans are budgeted per tick so opening the list
    /// with many threads never stalls the main thread.
    pub(crate) fn run_thread_scans(&mut self) {
        let now = host::now();
        self.probe_project_repos();
        // When a list view is open, queue an initial incremental scan for the
        // threads active lately, so transcript PR links appear in rows.
        if self.any_list() {
            let since = now.saturating_sub(LIST_SCAN_RECENT_SECS);
            let recent: HashSet<String> = host::threads()
                .into_iter()
                .filter(|t| t.updated_at >= since)
                .map(|t| t.id)
                .collect();
            for id in &recent {
                let entry = self.thread_links.entry(id.clone()).or_default();
                if !entry.scanned {
                    entry.dirty = true;
                }
            }
            if recent != self.list_threads {
                self.list_threads = recent;
                self.declare();
            }
        } else if !self.list_threads.is_empty() {
            self.list_threads.clear();
            self.declare();
        }
        // Drawer threads first (all of them), then at most NON_DRAWER_SCAN_BUDGET
        // non-drawer threads this tick.
        let mut batch: Vec<String> = self
            .drawer_threads
            .iter()
            .filter(|id| {
                self.thread_links
                    .get(*id)
                    .is_some_and(|l| l.dirty || !l.scanned || l.resolving.is_some())
            })
            .cloned()
            .collect();
        let mut extra_remaining = false;
        let mut non_drawer_added = 0;
        for (id, l) in &self.thread_links {
            if self.drawer_threads.contains(id) {
                continue;
            }
            if l.dirty || !l.scanned {
                if non_drawer_added < NON_DRAWER_SCAN_BUDGET {
                    batch.push(id.clone());
                    non_drawer_added += 1;
                } else {
                    extra_remaining = true;
                    break;
                }
            }
        }
        let mut changed = false;
        for thread_id in batch {
            changed |= self.expire_branch_lookup(&thread_id, now);
            let is_drawer = self.drawer_threads.contains(&thread_id);
            let loc = host::thread_location(&thread_id);
            let repo = self.repo_for_thread(&thread_id);
            let before = self
                .thread_links
                .get(&thread_id)
                .map(|l| l.linked_keys(repo.as_deref(), &thread_id, &self.dismissed_links));
            let lookup = {
                let Some(entry) = self.thread_links.get_mut(&thread_id) else { continue };
                let need_scan = entry.dirty || !entry.scanned;
                entry.dirty = false;
                if need_scan {
                    match entry.transcript.scan(&thread_id, SCAN_ITEMS_PER_TICK) {
                        threads::Scan::Done => entry.scanned = true,
                        // The rest in the next tick.
                        threads::Scan::More => {
                            entry.dirty = true;
                            extra_remaining = true;
                        }
                        // Scanned again once it's in.
                        threads::Scan::Loading => entry.scanned = false,
                    }
                }
                // Only drawer threads run `gh pr view` for unknown branch PRs;
                // non-drawer threads match loaded lists/PRs in memory via `branch_matches`.
                if !is_drawer {
                    None
                } else {
                    let current_branch = loc
                        .as_ref()
                        .and_then(|l| l.branch.as_ref().map(|b| (l.dir.clone(), b.clone())));
                    match current_branch {
                        Some((dir, branch)) if is_default_branch(&branch) => {
                            if entry.branch_pr.take().is_some() {
                                changed = true;
                            }
                            entry.checked_branch = Some((dir, branch));
                            None
                        }
                        Some((dir, branch)) => {
                            let already = entry.checked_branch.as_deref_pair()
                                == Some((dir.as_str(), branch.as_str()))
                                || entry
                                    .resolving
                                    .as_ref()
                                    .is_some_and(|(_, _, d, b)| d == &dir && b == &branch);
                            if already { None } else { Some((dir, branch)) }
                        }
                        None => {
                            if entry.branch_pr.take().is_some() {
                                changed = true;
                            }
                            entry.checked_branch = None;
                            None
                        }
                    }
                }
            };
            let after = self
                .thread_links
                .get(&thread_id)
                .map(|l| l.linked_keys(repo.as_deref(), &thread_id, &self.dismissed_links));
            if before != after {
                changed = true;
            }
            if let Some((dir, branch)) = lookup
                && !self.waiting
            {
                self.resolve_thread_branch(&thread_id, dir, branch);
            }
        }
        if extra_remaining {
            self.schedule_thread_scan(SCAN_BATCH_MS);
        }
        if self.rebuild_pr_thread_map() || changed {
            host::request_render();
        }
    }

    /// Explicitly refresh a thread's linked PRs from the drawer's refresh button.
    pub(crate) fn refresh_drawer_thread(&mut self, thread: &str) {
        let loc = host::thread_location(thread);
        let repo = self.repo_for_thread(thread);
        let keys = {
            let entry = self.thread_links.entry(thread.to_owned()).or_default();
            entry.dirty = true;
            entry.checked_branch = None;
            entry.linked_keys(repo.as_deref(), thread, &self.dismissed_links)
        };
        // Force a branch lookup even if on a default branch or already checked.
        if let Some(loc) = loc
            && let Some(branch) = loc.branch
            && !self.waiting
        {
            self.resolve_thread_branch(thread, loc.dir, branch);
        }
        for key in keys {
            let name = key.to_string();
            let pr = self.prs.entry(name).or_insert_with(|| stored_pr(&key.to_string()));
            if pr.reading.is_none() {
                self.fetch(&key);
            }
        }
        self.schedule_thread_scan(0);
        host::request_render();
    }

    #[cfg_attr(
        dylint_lib = "hal_lints",
        expect(
            non_local_effect_before_unhandled_error,
            reason = "while waiting for the process grant the pane says so; any other failure marks the branch as checked"
        )
    )]
    fn resolve_thread_branch(&mut self, thread: &str, dir: String, branch: String) {
        let now = host::now();
        let job = Job::ThreadBranch(thread.to_owned(), dir.clone(), branch.clone());
        match self.spawn(gh::resolve_args(None), &dir, job) {
            Ok(id) => {
                if let Some(entry) = self.thread_links.get_mut(thread)
                    && let Some((old, _, _, _)) = entry.resolving.replace((id, now, dir, branch))
                {
                    process::kill(&old);
                    process::forget(&old);
                    self.jobs.remove(&old);
                }
                self.tick_at(now + GIVE_UP_SECS);
            }
            Err(_) if self.waiting => {}
            Err(_) => {
                if let Some(entry) = self.thread_links.get_mut(thread) {
                    entry.checked_branch = Some((dir, branch));
                }
            }
        }
    }

    /// `gh pr view --json url` answered for a thread's checked-out branch.
    pub(crate) fn thread_branch_resolved(
        &mut self,
        id: &str,
        thread: &str,
        dir: &str,
        branch: &str,
        out: &str,
        ok: bool,
    ) {
        let Some(entry) = self.thread_links.get_mut(thread) else { return };
        if entry
            .resolving
            .as_ref()
            .is_none_or(|(rid, _, rdir, rbranch)| rid != id || rdir != dir || rbranch != branch)
        {
            return;
        }
        entry.resolving = None;
        // Drop stale answer if the thread moved branches while gh ran.
        let still_there = host::thread_location(thread)
            .is_some_and(|loc| loc.dir == dir && loc.branch.as_deref() == Some(branch));
        if !still_there {
            return;
        }
        let key = ok.then(|| out.lines().rev().find_map(Key::parse)).flatten();
        entry.checked_branch = Some((dir.to_owned(), branch.to_owned()));
        entry.branch_pr.clone_from(&key);
        if let Some(key) = key {
            let name = key.to_string();
            if !self.prs.contains_key(&name) {
                self.prs.insert(name.clone(), stored_pr(&name));
            }
            if self.prs.get(&name).is_some_and(|st| st.fetched == 0 && st.reading.is_none())
                && !self.waiting
            {
                self.fetch(&key);
            }
        }
        self.rebuild_pr_thread_map();
    }

    /// Rebuild `pr_to_thread` (`"owner/repo#n" -> (thread_id, title)`) from
    /// live threads' checked-out branches and scanned transcript links.
    /// Returns whether the map changed.
    pub(crate) fn rebuild_pr_thread_map(&mut self) -> bool {
        let mut all = host::threads();
        all.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
        let mut map: HashMap<String, (String, String)> = HashMap::new();
        // Collect unique `(name, slug, head_branch)` entries from loaded PRs and
        // lists so branch-checked-out threads match immediately once repo is known.
        let mut known_heads: HashMap<String, (String, String)> = HashMap::new();
        for (name, st) in &self.prs {
            if let Some(pr) = &st.pr
                && !pr.head.is_empty()
                && let Some(key) = Key::parse(name)
            {
                known_heads.entry(name.clone()).or_insert_with(|| (key.slug(), pr.head.clone()));
            }
        }
        for list in self.lists.values() {
            for row in &list.rows {
                if !row.head.is_empty() {
                    known_heads
                        .entry(row.key.to_string())
                        .or_insert_with(|| (row.key.slug(), row.head.clone()));
                }
            }
        }
        // Pass 1: high-confidence links (checked-out branch, pinned PR,
        // `gh pr create` / `gh pr checkout` in the same repo). Threads that
        // already own a PR via a strong link don't hijack other PRs in Pass 2.
        let mut strongly_linked_threads: HashSet<String> = HashSet::new();
        let mut thread_meta: Vec<(&ThreadSummary, String, Option<String>)> =
            Vec::with_capacity(all.len());
        for t in &all {
            let label = threads::thread_label(t);
            let loc = host::thread_location(&t.id);
            let repo =
                threads::repo_of_thread(&t.cwd, loc.as_ref(), &self.repo_probes).map(str::to_owned);
            let mut has_strong = false;
            if let Some(links) = self.thread_links.get(&t.id) {
                for key in links.strong_keys(repo.as_deref()) {
                    let pr_name = key.to_string();
                    if is_dismissed(&self.dismissed_links, &t.id, &pr_name) {
                        continue;
                    }
                    has_strong = true;
                    map.entry(pr_name).or_insert_with(|| (t.id.clone(), label.clone()));
                }
            }
            if let Some(loc) = loc.as_ref() {
                for (name, (slug, head)) in &known_heads {
                    if threads::branch_matches(&t.cwd, loc, &self.repo_probes, slug, head)
                        && !is_dismissed(&self.dismissed_links, &t.id, name)
                    {
                        has_strong = true;
                        map.entry(name.clone()).or_insert_with(|| (t.id.clone(), label.clone()));
                    }
                }
            }
            if has_strong {
                strongly_linked_threads.insert(t.id.clone());
            }
            thread_meta.push((t, label, repo));
        }
        // Pass 2: lower-confidence same-repo user URL mentions, only for PRs
        // with no strong thread and only from threads not working on another PR.
        for (t, label, repo) in thread_meta {
            if strongly_linked_threads.contains(&t.id) {
                continue;
            }
            if let Some(links) = self.thread_links.get(&t.id) {
                for key in links.transcript.mentioned_resolved(repo.as_deref()).into_iter().rev() {
                    let pr_name = key.to_string();
                    if is_dismissed(&self.dismissed_links, &t.id, &pr_name) {
                        continue;
                    }
                    map.entry(pr_name).or_insert_with(|| (t.id.clone(), label.clone()));
                }
            }
        }
        if self.pr_to_thread == map {
            false
        } else {
            self.pr_to_thread = map;
            true
        }
    }

    fn repo_for_thread(&self, thread: &str) -> Option<String> {
        let loc = host::thread_location(thread);
        let cwd = host::thread(thread).map(|t| t.cwd).unwrap_or_default();
        threads::repo_of_thread(&cwd, loc.as_ref(), &self.repo_probes).map(str::to_owned)
    }
}

trait PairRef {
    fn as_deref_pair(&self) -> Option<(&str, &str)>;
}

impl PairRef for Option<(String, String)> {
    fn as_deref_pair(&self) -> Option<(&str, &str)> {
        self.as_ref().map(|(a, b)| (a.as_str(), b.as_str()))
    }
}

// ---- Drawing ------------------------------------------------------------------------

/// Conversation header summary pill: `#4321 · 3/9 checks · conflicts`.
/// Renders nothing when no PR is linked.
fn draw_summary(keys: &[Key], prs: &HashMap<String, PrState>) -> El {
    let Some(first) = keys.first() else {
        return div();
    };
    let name = first.to_string();
    let pr = prs.get(&name).and_then(|st| st.pr.as_ref());
    let state_color = match pr.map(|p| p.state) {
        Some(State::Open) => "success",
        Some(State::Merged) => "accent",
        Some(State::Closed) => "danger",
        Some(State::Draft) | None => "text-muted",
    };
    let checks_part = pr.and_then(compact_checks);
    let conflicts = pr.is_some_and(Pr::has_conflicts);
    let extra = keys.len().saturating_sub(1);
    let tip = keys
        .iter()
        .map(|k| {
            let n = k.to_string();
            match prs.get(&n).and_then(|st| st.pr.as_ref()) {
                Some(p) => format!("#{} {} ({})", k.number, p.title, k.slug()),
                None => n,
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut pill = div()
        .flex_row()
        .items_center()
        .gap(5.)
        .px(8.)
        .py(2.)
        .rounded_full()
        .bg("surface-hover")
        .text_xs()
        .text_color("text-muted")
        .nowrap()
        .tooltip(tip)
        .child(icon("git-branch").size(12.).text_color(state_color))
        .child(text(format!("#{}", first.number)).text_color("text"));
    if let Some((label, color)) = checks_part {
        pill = pill.child(text("·").text_color("text-faint")).child(text(label).text_color(color));
    }
    if conflicts {
        pill = pill
            .child(text("·").text_color("text-faint"))
            .child(text("conflicts").text_color("danger"));
    }
    if extra > 0 {
        pill = pill.child(text(format!("+{extra}")).text_color("text-faint"));
    }
    div().h_full().flex_row().items_center().child(pill)
}

fn compact_checks(pr: &Pr) -> Option<(String, &'static str)> {
    let (running, failed, total) = pr.check_counts();
    if total == 0 {
        return None;
    }
    if failed > 0 {
        Some((format!("{failed}/{total} failed"), "danger"))
    } else if running > 0 {
        Some((format!("{running}/{total} checks"), "warning"))
    } else {
        Some((format!("{total}/{total} checks"), "success"))
    }
}

/// Conversation drawer section listing every PR linked to `thread`.
fn draw_section(
    thread: &str,
    keys: &[Key],
    prs: &HashMap<String, PrState>,
    branch_pr: Option<&Key>,
    looking: bool,
) -> El {
    let head = div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(6.)
        .px(12.)
        .py(8.)
        .border_b(1.)
        .border_color("border")
        .child(text("Pull requests").text_xs().medium().text_color("text-muted"))
        .when(!keys.is_empty(), |d| {
            d.child(text(keys.len().to_string()).text_xs().text_color("text-faint"))
        })
        .child(div().flex_1())
        .child(if looking {
            div().size(24.).flex_row().items_center().justify_center().child(spinner())
        } else {
            icon_button("refresh")
                .tooltip("Refresh pull requests")
                .on_click(format!("drawer-refresh:{thread}"))
        });
    let body = if keys.is_empty() {
        if looking {
            div().p(16.).flex_row().items_center().gap(8.).child(spinner()).child(
                text("Looking for this branch's pull request…").text_xs().text_color("text-muted"),
            )
        } else {
            div()
                .p(16.)
                .flex_col()
                .gap(6.)
                .child(text("No pull request linked to this thread.").text_xs().text_color("text-muted"))
                .child(
                    text("Push a branch with a PR, mention a GitHub PR URL, or run `gh pr checkout`.")
                        .text_xs()
                        .text_color("text-faint"),
                )
        }
    } else {
        div()
            .id(format!("drawer-prs-{thread}"))
            .flex_1()
            .min_h_0()
            .scroll_y()
            .p(8.)
            .flex_col()
            .gap(8.)
            .children(keys.iter().map(|key| {
                let name = key.to_string();
                let is_branch = branch_pr == Some(key);
                pr_card(thread, key, prs.get(&name), is_branch)
            }))
    };
    div().size_full().flex_col().child(head).child(div().flex_1().min_h_0().flex_col().child(body))
}

fn pr_card(thread: &str, key: &Key, state: Option<&PrState>, is_branch: bool) -> El {
    let name = key.to_string();
    let pr = state.and_then(|st| st.pr.as_ref());
    let loading = state.is_some_and(|st| st.reading.is_some());
    let error = state.and_then(|st| st.error.as_deref());
    let mut card = div()
        .w_full()
        .flex_col()
        .gap(6.)
        .p(10.)
        .rounded(8.)
        .bg("surface")
        .border_1()
        .border_color("border")
        .hover(|s| s.bg("surface-hover"))
        .on_click(format!("drawer-open:{thread}|{name}"));
    let (state_label, state_color) = match pr.map(|p| p.state) {
        Some(State::Open) => ("Open", "success"),
        Some(State::Draft) => ("Draft", "text-muted"),
        Some(State::Merged) => ("Merged", "accent"),
        Some(State::Closed) => ("Closed", "danger"),
        None => ("", "text-faint"),
    };
    let top = div()
        .flex_row()
        .items_center()
        .gap(6.)
        .text_xs()
        .child(icon("git-branch").size(12.).text_color(state_color).flex_none())
        .child(text(format!("#{}", key.number)).medium().text_color("text").flex_none())
        .child(div().flex_1().min_w_0().truncate().text_color("text-faint").child(key.slug()))
        .when(is_branch, |d| {
            d.child(
                div()
                    .px(5.)
                    .py(1.)
                    .rounded(4.)
                    .bg("surface-raised")
                    .text_color("text-muted")
                    .child("branch"),
            )
        })
        .when(!state_label.is_empty(), |d| {
            d.child(text(state_label).text_color(state_color).flex_none())
        })
        .when(loading, |d| d.child(spinner()))
        .child(
            div()
                .flex_none()
                .text_color("text-faint")
                .hover(|s| s.text_color("text"))
                .tooltip("Open on GitHub")
                .on_click(format!("open-url:{}", key.url()))
                .child(icon("globe").size(12.)),
        )
        .child(
            div()
                .flex_none()
                .p(2.)
                .rounded(4.)
                .text_color("text-faint")
                .hover(|s| s.bg("surface-raised").text_color("text"))
                .tooltip("Unlink pull request from this thread")
                .on_click(format!("unlink-thread:{thread}|{name}"))
                .child(icon("x").size(12.)),
        );
    card = card.child(top);
    if let Some(pr) = pr {
        card = card.child(text(pr.title.clone()).text_sm().medium().truncate());
        let mut details = div().flex_row().flex_wrap().items_center().gap(6.).text_xs();
        if let Some((label, color)) = compact_checks(pr) {
            let glyph = match pr.check_counts() {
                (_, f, _) if f > 0 => "circle-x",
                (r, _, _) if r > 0 => "circle-dashed",
                _ => "circle-check",
            };
            details = details.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(4.)
                    .text_color(color)
                    .child(icon(glyph).size(11.))
                    .child(label),
            );
        }
        if pr.has_conflicts() {
            details = details.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(3.)
                    .text_color("danger")
                    .child(icon("alert").size(11.))
                    .child("conflicts"),
            );
        }
        if let Some(verdict) = overall_verdict(pr) {
            let (glyph, color, tip) = verdict_look(verdict);
            details = details.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(3.)
                    .text_color(color)
                    .child(icon(glyph).size(11.))
                    .child(tip),
            );
        }
        details = details
            .child(div().flex_1())
            .child(text(format!("+{}", pr.additions)).text_color("success"))
            .child(text(format!("−{}", pr.deletions)).text_color("danger"));
        card = card.child(details);
    } else if let Some(err) = error {
        card = card.child(text(err.to_owned()).text_xs().text_color("danger"));
    } else {
        card = card.child(text("Reading pull request…").text_xs().text_color("text-faint"));
    }
    card
}

fn overall_verdict(pr: &Pr) -> Option<Verdict> {
    if pr.reviewers.iter().any(|r| r.verdict == Verdict::ChangesRequested) {
        Some(Verdict::ChangesRequested)
    } else if pr.reviewers.iter().any(|r| r.verdict == Verdict::Approved) {
        Some(Verdict::Approved)
    } else if pr.reviewers.iter().any(|r| r.verdict == Verdict::Requested) {
        Some(Verdict::Requested)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linked_keys_orders_branch_then_newest_transcript_deduped() {
        let mut links = ThreadLinks { branch_pr: Key::parse("o/r#10"), ..ThreadLinks::default() };
        links
            .transcript
            .scan_user_text_for_test("https://github.com/o/r/pull/1 https://github.com/o/r/pull/2");
        links.transcript.scan_user_text_for_test("https://github.com/o/r/pull/10");
        links.transcript.scan_user_text_for_test("https://github.com/other/repo/pull/99");
        let got: Vec<String> =
            links.linked_keys(Some("o/r"), "t1", &[]).into_iter().map(|k| k.to_string()).collect();
        assert_eq!(got, ["o/r#10", "o/r#2", "o/r#1"]);

        // Dismissed links are filtered out case-insensitively.
        let dismissed = vec![("t1".into(), "O/R#2".into())];
        let after: Vec<String> = links
            .linked_keys(Some("o/r"), "t1", &dismissed)
            .into_iter()
            .map(|k| k.to_string())
            .collect();
        assert_eq!(after, ["o/r#10", "o/r#1"]);
    }
}
