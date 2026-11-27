//! A new thread's worktree menu: start in a new git worktree (created on send,
//! named after the thread's title), work directly in the repository's main
//! checkout, or join an existing linked worktree (`move-thread-to-folder`).
//! ⌥W or a click on the greeting's worktree chip (`worktree-menu`) opens it;
//! typing filters, ↑/↓ and Enter pick, Escape closes.

use hal_sdk::process::{self, Output, Spawn};

use super::*;

/// Persistent key for the remembered Main checkout vs New worktree default.
/// Values: `"new"` or `"main"`. Unset defaults to New worktree (`true`).
const WORKTREE_DEFAULT_KEY: &str = "worktree-default";

/// Process id prefix for background `git worktree list --porcelain` calls.
pub(crate) const JOB_PREFIX: &str = "wt-list-";

/// The scrolling box holding the worktree rows (for `scroll_to_child`).
const LIST_ID: &str = "worktree-menu-list";

/// Worktree selector state owned by [`Composer`].
#[derive(Default)]
pub(crate) struct State {
    /// Remembered default for new threads in a git repository: start in a new
    /// git worktree (`true`) or directly in the main checkout (`false`). Saved
    /// in plugin KV (`worktree-default`), defaulting to `true` when unset.
    pub default_new: bool,
    /// Whether `default_new` has been sent to `hal.conversation` once.
    pub synced: bool,
    /// What's typed in the open worktree menu's filter.
    pub query: String,
    /// The highlighted row of the worktree menu.
    pub picked: usize,
    /// Whether the user moved or typed in the open worktree menu (keeps async
    /// `git worktree list` updates from jumping the highlight).
    pub moved: bool,
    /// Cached `git worktree list` output: `(repo key, worktrees)`.
    pub cached: Option<(String, Vec<Worktree>)>,
    /// In-flight `git worktree list` job: `(process id, thread id, repo key)`.
    pub job: Option<(String, String, String)>,
    pub job_seq: u64,
}

/// One checkout reported by `git worktree list --porcelain`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Worktree {
    /// Absolute path to the checkout.
    pub path: String,
    /// Branch name (`None` when detached).
    pub branch: Option<String>,
    /// Whether this is the repository's main checkout (the first block in
    /// `git worktree list --porcelain`, unless it was `bare`).
    pub main: bool,
}

impl Worktree {
    /// What the menu calls it: the folder's name.
    pub fn name(&self) -> &str {
        let path = self.path.trim_end_matches('/');
        path.rsplit('/').next().unwrap_or(path)
    }
}

/// One row of the worktree menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Row {
    /// Create a new git worktree on send, named after the thread's title.
    NewWorktree,
    /// Work directly in the repository's main checkout.
    MainCheckout { path: String, branch: Option<String> },
    /// Work in an existing linked worktree.
    Existing(Worktree),
}

/// The menu's filter field for `thread`.
pub(crate) fn filter_id(thread: &str) -> String {
    format!("composer-worktree:{thread}")
}

/// Load the remembered Main vs New worktree preference (defaults to `true` = New worktree).
pub(crate) fn load_default() -> bool {
    !matches!(host::kv_get(WORKTREE_DEFAULT_KEY).as_deref(), Some("main"))
}

/// Persist the Main vs New worktree preference.
pub(crate) fn save_default(new_worktree: bool) {
    host::kv_set(WORKTREE_DEFAULT_KEY, Some(if new_worktree { "new" } else { "main" }));
}

/// Clean up any exited worktree-listing processes left over from a prior reload.
pub(crate) fn cleanup_old_jobs() {
    for proc in process::list() {
        if proc.id.starts_with(JOB_PREFIX) && !proc.running {
            process::forget(&proc.id);
        }
    }
}

/// Parse `git worktree list --porcelain`. Bare repositories and prunable
/// (deleted on disk) worktrees are left out. The first real worktree block is
/// the main checkout unless it is `bare` (leading non-worktree lines such as
/// git stderr warnings are ignored).
pub(crate) fn parse_worktrees(out: &str) -> Vec<Worktree> {
    let mut list = Vec::new();
    let mut first = true;
    for block in out.split("\n\n") {
        let mut path = None;
        let mut branch = None;
        let mut skip = false;
        for raw in block.lines() {
            let line = raw.trim_end_matches('\r');
            if let Some(p) = line.strip_prefix("worktree ") {
                path = Some(p.to_owned());
            } else if let Some(b) = line.strip_prefix("branch ") {
                branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_owned());
            } else if line == "bare" || line.starts_with("prunable") {
                skip = true;
            }
        }
        let Some(path) = path else {
            continue;
        };
        let is_main = first && !skip;
        first = false;
        if !skip {
            list.push(Worktree { path, branch, main: is_main });
        }
    }
    list
}

/// Build the menu's rows from the known worktrees and filter query.
///
/// When `query` is empty: New worktree, Main checkout (when the repo has a
/// main checkout), then every existing linked worktree in git's order.
/// When `query` is non-empty: every matching row, best fuzzy match first.
pub(crate) fn rows(worktrees: &[Worktree], query: &str) -> Vec<Row> {
    let main = worktrees.iter().find(|w| w.main);
    let mut all = Vec::with_capacity(worktrees.len() + 1);
    if let Some(m) = main {
        all.push(Row::NewWorktree);
        all.push(Row::MainCheckout { path: m.path.clone(), branch: m.branch.clone() });
    }
    for wt in worktrees.iter().filter(|w| !w.main) {
        all.push(Row::Existing(wt.clone()));
    }

    let query = query.trim();
    if query.is_empty() {
        return all;
    }

    let mut scored: Vec<(i32, Row)> =
        all.into_iter().filter_map(|row| Some((row_score(query, &row)?, row))).collect();
    // Stable: equal scores keep the default menu order.
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.into_iter().map(|(_, row)| row).collect()
}

fn row_score(query: &str, row: &Row) -> Option<i32> {
    match row {
        Row::NewWorktree => util::fuzzy_score(query, "New worktree")
            .map(|s| s + 1000)
            .or_else(|| util::fuzzy_score(query, "create on send")),
        Row::MainCheckout { path, branch } => util::fuzzy_score(query, "Main checkout")
            .map(|s| s + 1000)
            .or_else(|| {
                branch.as_deref().and_then(|b| util::fuzzy_score(query, b)).map(|s| s + 500)
            })
            .or_else(|| util::fuzzy_score(query, path)),
        Row::Existing(wt) => util::fuzzy_score(query, wt.name())
            .map(|s| s + 1000)
            .or_else(|| {
                wt.branch.as_deref().and_then(|b| util::fuzzy_score(query, b)).map(|s| s + 500)
            })
            .or_else(|| util::fuzzy_score(query, &wt.path)),
    }
}

/// Compare two checkout paths, ignoring trailing slashes and macOS's `/private`
/// alias (`/tmp` vs `/private/tmp`).
pub(crate) fn same_checkout(a: &str, b: &str) -> bool {
    fn norm(p: &str) -> &str {
        let p = p.trim_end_matches('/');
        p.strip_prefix("/private").unwrap_or(p)
    }
    norm(a) == norm(b)
}

/// Detail text shown beside a linked worktree's folder name: its branch when
/// that differs from the folder name, `"detached"` on a detached HEAD, or its
/// path relative to the main checkout (otherwise `~`-shortened).
fn existing_detail(wt: &Worktree, main_path: Option<&str>) -> String {
    match wt.branch.as_deref() {
        Some(branch) if branch != wt.name() => branch.to_owned(),
        None => "detached".to_owned(),
        Some(_) => {
            if let Some(main) = main_path {
                let prefix = format!("{}/", main.trim_end_matches('/'));
                if let Some(rel) = wt.path.strip_prefix(&prefix) {
                    return rel.to_owned();
                }
            }
            project::tilde(&wt.path)
        }
    }
}

/// Fallback worktrees before `git worktree list --porcelain` has returned:
/// enough to show New worktree, Main checkout, and the thread's current linked
/// worktree (if any) without waiting for the subprocess.
fn fallback_worktrees(thread: &str, loc: &WorkLocation) -> Vec<Worktree> {
    let mut out = Vec::new();
    let project_path = project::current(&host::projects(), thread).map(|p| p.path.clone());
    if !loc.worktree {
        if let Some(root) = loc.checkout.clone() {
            out.push(Worktree { path: root, branch: loc.branch.clone(), main: true });
        }
    } else {
        if let Some(main_path) = project_path {
            out.push(Worktree { path: main_path, branch: None, main: true });
        }
        if let Some(root) = loc.checkout.clone() {
            out.push(Worktree { path: root, branch: loc.branch.clone(), main: false });
        }
    }
    out
}

/// Stable cache key for a thread's repository: the project's main path when
/// known, otherwise the checkout root.
fn repo_key(thread: &str, loc: &WorkLocation) -> Option<String> {
    if !loc.worktree {
        return loc.checkout.clone();
    }
    project::current(&host::projects(), thread)
        .map(|p| p.path.clone())
        .or_else(|| loc.checkout.clone())
}

impl Composer {
    /// Tell `hal.conversation` whether new threads default to a new worktree
    /// or the main checkout, so its greeting chip stays in sync.
    pub(crate) fn sync_worktree_to_conversation(&self) {
        let mode = if self.worktree.default_new { "new" } else { "main" };
        host::call_plugin("hal.conversation", "worktree-default", &[mode.to_owned()]);
    }

    /// Update the remembered Main checkout vs New worktree default and notify
    /// `hal.conversation`.
    fn set_worktree_default(&mut self, new_worktree: bool) {
        self.worktree.default_new = new_worktree;
        save_default(new_worktree);
        self.sync_worktree_to_conversation();
    }

    /// Worktrees currently known for `thread` (cached `git` result when it
    /// matches this repository, otherwise the immediate fallback).
    fn worktrees_for(&self, thread: &str, loc: &WorkLocation) -> Vec<Worktree> {
        if let Some(key) = repo_key(thread, loc)
            && let Some((cached_key, list)) = &self.worktree.cached
            && same_checkout(cached_key, &key)
        {
            return list.clone();
        }
        fallback_worktrees(thread, loc)
    }

    /// Index of the row matching `thread`'s current worktree selection.
    fn current_worktree_row(&self, rows: &[Row], loc: &WorkLocation) -> Option<usize> {
        rows.iter().position(|r| self.is_worktree_row_selected(r, loc))
    }

    fn is_worktree_row_selected(&self, row: &Row, loc: &WorkLocation) -> bool {
        match row {
            Row::NewWorktree => !loc.worktree && self.worktree.default_new,
            Row::MainCheckout { .. } => !loc.worktree && !self.worktree.default_new,
            Row::Existing(wt) => {
                loc.worktree && loc.checkout.as_deref().is_some_and(|c| same_checkout(c, &wt.path))
            }
        }
    }

    /// Open (or, if open, close) `thread`'s worktree menu, refreshing the
    /// repository's worktrees in the background. Only before the first message,
    /// inside a git repository.
    pub(crate) fn toggle_worktree_menu(&mut self, thread: &str) {
        if self.menu.as_ref().is_some_and(|(t, m)| t == thread && *m == Menu::Worktree) {
            self.close_worktree_menu(thread);
            return;
        }
        let Some(info) = host::thread(thread) else { return };
        if !can_pick_worktree(&info) {
            return;
        }
        let Some(loc) = host::thread_location(thread) else { return };
        let list = self.worktrees_for(thread, &loc);
        let initial_rows = rows(&list, "");
        self.worktree.query.clear();
        self.worktree.moved = false;
        self.worktree.picked = self.current_worktree_row(&initial_rows, &loc).unwrap_or(0);
        self.menu = Some((thread.to_owned(), Menu::Worktree));
        host::set_input_text(&filter_id(thread), "");
        host::scroll_to_child(LIST_ID, u32::try_from(self.worktree.picked).unwrap_or(0));
        host::set_timer(50, &format!("worktree-focus:{thread}"));
        self.refresh_worktrees(thread, &info.cwd, &loc);
    }

    /// Spawn `git worktree list --porcelain` in the background to refresh the
    /// repository's worktree list.
    fn refresh_worktrees(&mut self, thread: &str, cwd: &str, loc: &WorkLocation) {
        self.worktree.job = None;
        let Some(key) = repo_key(thread, loc) else { return };
        self.worktree.job_seq += 1;
        let id = format!("{JOB_PREFIX}{}", self.worktree.job_seq);
        let dir = loc.checkout.as_deref().unwrap_or(cwd);
        if Spawn::new(["git", "-c", "core.quotePath=false", "worktree", "list", "--porcelain"])
            .cwd(dir)
            .start(&id)
            .is_ok()
        {
            self.worktree.job = Some((id, thread.to_owned(), key));
        }
    }

    /// Handle exit of a `git worktree list` process.
    pub(crate) fn worktree_job_exited(&mut self, id: &str) {
        let out = Output::new(id).read_string();
        process::forget(id);
        let Some((job_id, thread, key)) = self.worktree.job.as_ref() else { return };
        if job_id != id {
            return;
        }
        let thread = thread.clone();
        let key = key.clone();
        self.worktree.job = None;
        let list = parse_worktrees(&out);
        if list.is_empty() {
            host::request_render();
            return;
        }
        self.worktree.cached = Some((key, list));
        if self.menu.as_ref().is_some_and(|(t, m)| t == &thread && *m == Menu::Worktree)
            && let Some(loc) = host::thread_location(&thread)
        {
            let list = self.worktrees_for(&thread, &loc);
            let current_rows = rows(&list, &self.worktree.query);
            if self.worktree.query.is_empty() && !self.worktree.moved {
                if let Some(ix) = self.current_worktree_row(&current_rows, &loc) {
                    self.worktree.picked = ix;
                }
            } else {
                self.worktree.picked =
                    self.worktree.picked.min(current_rows.len().saturating_sub(1));
            }
            host::scroll_to_child(LIST_ID, u32::try_from(self.worktree.picked).unwrap_or(0));
        }
        host::request_render();
    }

    /// Close the menu; the keyboard goes back to the message.
    fn close_worktree_menu(&mut self, thread: &str) {
        self.menu = None;
        self.worktree.query.clear();
        self.worktree.moved = false;
        host::focus_input(&input_id(thread));
    }

    /// A key in the menu's filter: ↑/↓ move, Enter picks, Escape closes.
    pub(crate) fn worktree_key(&mut self, thread: &str, key: &str) {
        let Some(loc) = host::thread_location(thread) else {
            self.close_worktree_menu(thread);
            return;
        };
        let list = self.worktrees_for(thread, &loc);
        let current_rows = rows(&list, &self.worktree.query);
        match key {
            "up" => {
                self.worktree.moved = true;
                self.worktree.picked = self.worktree.picked.saturating_sub(1);
            }
            "down" => {
                self.worktree.moved = true;
                self.worktree.picked =
                    (self.worktree.picked + 1).min(current_rows.len().saturating_sub(1));
            }
            "enter" => {
                if let Some(row) = current_rows.get(self.worktree.picked).cloned() {
                    self.pick_worktree(thread, row, &list, &loc);
                }
            }
            "escape" => self.close_worktree_menu(thread),
            _ => {}
        }
        if matches!(key, "up" | "down") {
            host::scroll_to_child(LIST_ID, u32::try_from(self.worktree.picked).unwrap_or(0));
        }
    }

    /// The filter's text changed: the best match is highlighted.
    pub(crate) fn worktree_filter(&mut self, text: String) {
        if text != self.worktree.query {
            self.worktree.query = text;
            self.worktree.picked = 0;
            self.worktree.moved = true;
            host::scroll_to_child(LIST_ID, 0);
        }
    }

    /// A row was clicked: `worktree-pick:<ix>:<thread>`, `ix` into [`rows`].
    pub(crate) fn worktree_clicked(&mut self, arg: &str) {
        let Some((ix, thread)) = arg.split_once(':') else { return };
        let Ok(ix) = ix.parse::<usize>() else { return };
        let Some(loc) = host::thread_location(thread) else { return };
        let list = self.worktrees_for(thread, &loc);
        if let Some(row) = rows(&list, &self.worktree.query).get(ix).cloned() {
            self.pick_worktree(thread, row, &list, &loc);
        }
    }

    fn pick_worktree(&mut self, thread: &str, row: Row, list: &[Worktree], loc: &WorkLocation) {
        let main_path = list
            .iter()
            .find(|w| w.main)
            .map(|w| w.path.as_str())
            .or_else(|| (!loc.worktree).then_some(loc.checkout.as_deref()).flatten());
        match row {
            Row::NewWorktree => {
                self.set_worktree_default(true);
                if loc.worktree
                    && let Some(main) = main_path
                {
                    project::move_to(thread, main);
                }
            }
            Row::MainCheckout { path, .. } => {
                self.set_worktree_default(false);
                if loc.worktree || loc.checkout.as_deref().is_none_or(|c| !same_checkout(c, &path))
                {
                    project::move_to(thread, &path);
                }
            }
            Row::Existing(wt) => {
                // Picking an existing worktree only applies to this thread:
                // keep the remembered Main vs New worktree default unchanged.
                if !loc.worktree
                    || loc.checkout.as_deref().is_none_or(|c| !same_checkout(c, &wt.path))
                {
                    project::move_to(thread, &wt.path);
                }
            }
        }
        self.close_worktree_menu(thread);
    }

    /// The menu itself, anchored above the composer card when open.
    pub(crate) fn worktree_menu(&self, thread: &str) -> El {
        let Some(loc) = host::thread_location(thread) else { return div() };
        let worktrees = self.worktrees_for(thread, &loc);
        let main_path = worktrees.iter().find(|w| w.main).map(|w| w.path.as_str());
        let current_rows = rows(&worktrees, &self.worktree.query);
        let loading = self.worktree.job.as_ref().is_some_and(|(_, t, _)| t == thread)
            && !worktrees.iter().any(|w| !w.main);

        let mut list = div().id(LIST_ID).flex_col().max_h(360.).scroll_y();
        for (ix, row) in current_rows.iter().enumerate() {
            let picked = ix == self.worktree.picked;
            let selected = self.is_worktree_row_selected(row, &loc);
            let (glyph, label, detail, tip) = match row {
                Row::NewWorktree => (
                    "plus",
                    "New worktree".to_owned(),
                    "Create on send".to_owned(),
                    "Create a new git worktree on send, named after the thread's title".to_owned(),
                ),
                Row::MainCheckout { path, branch } => {
                    let b = branch.as_deref().unwrap_or("detached");
                    ("folder", "Main checkout".to_owned(), b.to_owned(), format!("{b}\n{path}"))
                }
                Row::Existing(wt) => {
                    let b = wt.branch.as_deref().unwrap_or("detached");
                    (
                        "git-branch",
                        wt.name().to_owned(),
                        existing_detail(wt, main_path),
                        format!("{b}\n{}", wt.path),
                    )
                }
            };
            list = list.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .px(8.)
                    .py(6.)
                    .rounded(8.)
                    .when(picked, |d| d.bg("surface-hover"))
                    .hover(|s| s.bg("surface-hover"))
                    .tooltip(tip)
                    .on_click(format!("worktree-pick:{ix}:{thread}"))
                    .child(icon(glyph).size(14.).flex_none().text_color(if selected {
                        "accent"
                    } else {
                        "text-faint"
                    }))
                    .child(text(label).text_sm().text_color("text").nowrap().flex_none())
                    .child(
                        text(detail)
                            .text_xs()
                            .text_color("text-faint")
                            .truncate()
                            .min_w_0()
                            .flex_1(),
                    )
                    .when(selected, |d| {
                        d.child(icon("check").size(14.).text_color("accent").flex_none())
                    }),
            );
        }
        menu_frame("worktree-menu")
            .w(360.)
            .child(
                div().px(8.).py(6.).text_sm().child(
                    text_input(filter_id(thread), "Find a worktree…")
                        .max_lines(1)
                        .intercept(&["up", "down", "enter", "escape"]),
                ),
            )
            .when(current_rows.is_empty(), |d| {
                d.child(
                    div()
                        .px(8.)
                        .py(6.)
                        .text_xs()
                        .text_color("text-muted")
                        .child("No matching worktrees"),
                )
            })
            .child(list)
            .when(loading, |d| {
                d.child(
                    div()
                        .px(8.)
                        .py(4.)
                        .text_xs()
                        .text_color("text-faint")
                        .child("Checking existing worktrees…"),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_main_linked_detached_prunable_and_bare() {
        let out = "worktree /r/main\nHEAD 1111\nbranch refs/heads/main\n\n\
                   worktree /r/.hal/worktrees/feat-a\nHEAD 2222\nbranch refs/heads/feat-a\n\n\
                   worktree /r/.claude/worktrees/text-blocks\nHEAD 3333\nbranch refs/heads/worktree-text-blocks\nlocked\n\n\
                   worktree /r/wt/detached\nHEAD 4444\ndetached\n\n\
                   worktree /r/wt/gone\nHEAD 5555\nbranch refs/heads/gone\nprunable gitdir file points to non-existent location\n\n";
        let list = parse_worktrees(out);
        assert_eq!(
            list,
            [
                Worktree { path: "/r/main".into(), branch: Some("main".into()), main: true },
                Worktree {
                    path: "/r/.hal/worktrees/feat-a".into(),
                    branch: Some("feat-a".into()),
                    main: false,
                },
                Worktree {
                    path: "/r/.claude/worktrees/text-blocks".into(),
                    branch: Some("worktree-text-blocks".into()),
                    main: false,
                },
                Worktree { path: "/r/wt/detached".into(), branch: None, main: false },
            ]
        );
        assert_eq!(list[1].name(), "feat-a");

        // Bare repo: bare block skipped, linked worktrees stay non-main.
        let bare = "worktree /r/bare.git\nbare\n\n\
                    worktree /r/wt1\nHEAD 1111\nbranch refs/heads/main\n\n";
        assert_eq!(
            parse_worktrees(bare),
            [Worktree { path: "/r/wt1".into(), branch: Some("main".into()), main: false }]
        );
        assert!(parse_worktrees("fatal: not a git repository\n").is_empty());

        // Leading stderr warning before the first worktree block must not clear `main`.
        let warned = "warning: some git config notice\n\n\
                      worktree /r/main\nHEAD 1111\nbranch refs/heads/main\n\n\
                      worktree /r/.hal/worktrees/wt\nHEAD 2222\nbranch refs/heads/wt\n\n";
        let list = parse_worktrees(warned);
        assert_eq!(list.len(), 2);
        assert!(list[0].main);
        assert!(!list[1].main);
    }

    #[test]
    fn rows_order_and_filtering() {
        let list = vec![
            Worktree { path: "/r/app".into(), branch: Some("main".into()), main: true },
            Worktree {
                path: "/r/app/.hal/worktrees/auth-fix".into(),
                branch: Some("auth-fix".into()),
                main: false,
            },
            Worktree {
                path: "/r/app/.hal/worktrees/ui-polish".into(),
                branch: Some("feat/ui-polish".into()),
                main: false,
            },
        ];
        let all = rows(&list, "");
        assert_eq!(all.len(), 4);
        assert_eq!(all[0], Row::NewWorktree);
        assert_eq!(
            all[1],
            Row::MainCheckout { path: "/r/app".into(), branch: Some("main".into()) }
        );
        assert!(matches!(&all[2], Row::Existing(w) if w.name() == "auth-fix"));
        assert!(matches!(&all[3], Row::Existing(w) if w.name() == "ui-polish"));

        // Fuzzy filtering finds by worktree name, branch, or special row label.
        let auth = rows(&list, "auth");
        assert_eq!(auth.len(), 1);
        assert!(matches!(&auth[0], Row::Existing(w) if w.name() == "auth-fix"));

        let main = rows(&list, "main");
        assert_eq!(main.len(), 1);
        assert!(matches!(&main[0], Row::MainCheckout { .. }));

        let new = rows(&list, "new");
        assert_eq!(new, [Row::NewWorktree]);

        assert!(rows(&list, "zzz").is_empty());
    }

    #[test]
    fn bare_repo_omits_new_and_main_rows() {
        let list =
            vec![Worktree { path: "/r/wt1".into(), branch: Some("main".into()), main: false }];
        let all = rows(&list, "");
        assert_eq!(all.len(), 1);
        assert!(matches!(&all[0], Row::Existing(w) if w.name() == "wt1"));
    }

    #[test]
    fn compares_checkout_paths_across_slashes_and_private_alias() {
        assert!(same_checkout("/tmp/repo", "/private/tmp/repo/"));
        assert!(same_checkout("/Users/pi/repo/", "/Users/pi/repo"));
        assert!(!same_checkout("/Users/pi/repo", "/Users/pi/repo-2"));
    }

    #[test]
    fn existing_detail_prefers_distinct_branch_then_relative_path() {
        let same = Worktree {
            path: "/r/app/.hal/worktrees/auth-fix".into(),
            branch: Some("auth-fix".into()),
            main: false,
        };
        assert_eq!(existing_detail(&same, Some("/r/app")), ".hal/worktrees/auth-fix");

        let diff = Worktree {
            path: "/r/app/.claude/worktrees/auth-fix".into(),
            branch: Some("worktree-auth-fix".into()),
            main: false,
        };
        assert_eq!(existing_detail(&diff, Some("/r/app")), "worktree-auth-fix");

        let detached = Worktree { path: "/r/app/wt".into(), branch: None, main: false };
        assert_eq!(existing_detail(&detached, Some("/r/app")), "detached");
    }
}
