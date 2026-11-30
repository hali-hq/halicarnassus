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
/// Lists stored (`kv`, `list:<search>`), the newest.
const STORED_LISTS: usize = 12;
/// Lists kept in memory at most.
const MEMORY_LISTS: usize = 24;
/// `kv`: the stored lists' searches, newest first, a line each.
const LIST_INDEX: &str = "list-index";
/// Repositories remembered for the picker.
const MAX_SCOPES: usize = 8;
const SCOPE_KEY: &str = "scope";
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

/// A pane showing the list.
#[derive(Default)]
pub(crate) struct Ask {
    /// What the search box holds now.
    pub typed: String,
    /// The words searched for: `typed` once typing settles.
    pub search: String,
    /// Counts the box's changes: only the last one's timer searches.
    pub typing: u32,
    /// `gh` is looking for the branch's pull request (the launcher).
    pub looking: bool,
    /// Why the box's last lookup failed.
    pub error: Option<String>,
    /// What the branch lookup found instead (no pull request for it).
    pub note: Option<String>,
    /// The folder numbers and branches are looked up in.
    pub folder: Option<String>,
    pub tab: ListTab,
    /// The repository this pane's list searches (`None`: all of GitHub).
    pub scope: Option<String>,
    /// The pull request `/` left for this list, which Esc goes back to.
    pub back: Option<String>,
    /// `/` just swapped it in: it takes the keyboard when drawn.
    pub focus_pending: bool,
    /// A launcher here looked for its branch's pull request already.
    pub launched: bool,
    pub selected: usize,
    /// The repository picker is open.
    pub picking: bool,
    /// Pull request waiting on the user to pick a local project for "Review in new thread".
    pub review_target: Option<Key>,
}

pub(crate) fn input_id(pane_key: &str) -> String {
    format!("which-{pane_key}")
}

fn rows_id(pane_key: &str) -> String {
    format!("rows-{pane_key}")
}

impl Prs {
    /// The scope and the repositories offered for it, from `kv`.
    pub(crate) fn load_scope(&mut self) {
        self.scope = host::kv_get(SCOPE_KEY).filter(|s| gh::is_repo(s));
        self.scopes = host::kv_get(SCOPES_KEY)
            .map(|s| s.lines().filter(|l| gh::is_repo(l)).map(str::to_owned).collect())
            .unwrap_or_default();
    }

    /// Search `scope` (`None`: all of GitHub) in view `view`'s pane, and in
    /// panes that open a list from now on.
    pub(crate) fn set_scope(&mut self, view: u64, scope: Option<String>) {
        match &scope {
            Some(repo) => {
                host::kv_set(SCOPE_KEY, Some(repo));
                self.scopes.retain(|s| s != repo);
                self.scopes.insert(0, repo.clone());
                self.scopes.truncate(MAX_SCOPES);
                host::kv_set(SCOPES_KEY, Some(&self.scopes.join("\n")));
            }
            None => host::kv_set(SCOPE_KEY, None),
        }
        self.scope.clone_from(&scope);
        if let Some(ask) = self.ask_mut(view) {
            ask.scope = scope;
            ask.selected = 0;
            ask.picking = false;
        }
        host::request_render();
    }

    /// The search a list view shows now.
    fn query_of(&self, view: u64) -> Option<String> {
        let ask = self.ask(view)?;
        search_query(ask.tab, ask.scope.as_deref(), &ask.search)
    }

    /// Read the list view `view` shows: never read, or `force`d.
    pub(crate) fn fetch_view_list(&mut self, view: u64, force: bool) {
        let typed = self.ask(view).is_some_and(|a| !a.search.is_empty());
        if let Some(query) = self.query_of(view) {
            self.fetch_list(&query, typed, force);
        }
    }

    /// Read a list: never read, or `force`d. A `typed` search isn't stored.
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
                    remember("list:", LIST_INDEX, STORED_LISTS, query, changed.then_some(out));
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

    /// `gh` said which repository a checkout is.
    pub(crate) fn repo_found(&mut self, folder: &str, out: &str, ok: bool) {
        let repo = out.lines().map(str::trim).find(|l| gh::is_repo(l)).filter(|_| ok);
        if let Some(repo) = repo {
            self.repo_by_folder.insert(folder.to_owned(), repo.to_owned());
            if !self.scopes.iter().any(|s| s == repo) {
                self.scopes.insert(0, repo.to_owned());
                self.scopes.truncate(MAX_SCOPES);
            }
            self.rebuild_pr_thread_map();
        }
    }

    /// A list view's pane got the keyboard: read its list if it's old.
    pub(crate) fn list_focused(&mut self, view: u64) {
        let Some(query) = self.query_of(view) else { return };
        let stale = self
            .lists
            .get(&query)
            .is_some_and(|l| l.fetched > 0 && host::now() >= l.fetched + STALE_SECS);
        if stale {
            self.fetch_view_list(view, true);
        }
    }

    /// Draw a pane showing the list. `showing`: the pull request it showed
    /// before `/`, if any.
    pub(crate) fn render_list(&mut self, view: &ViewInfo, showing: Option<&str>) -> El {
        self.fetch_view_list(view.id, false);
        // The workspace's repository, offered first in the picker.
        if let Some(folder) = self.ask(view.id).and_then(|a| a.folder.clone()) {
            self.probe_repo(&folder);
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
        let query = search_query(ask.tab, ask.scope.as_deref(), &ask.search);
        let list = query.as_ref().and_then(|q| self.lists.get(q));
        let keys = self.keys.as_deref().unwrap_or_default();
        let place = Place {
            scope: ask.scope.as_deref(),
            scopes: &self.scopes,
            waiting: self.waiting,
            linked_threads: &self.pr_to_thread,
            review_projects: &review_projects,
        };
        draw(&pane_key, ask, list, &place, showing, keys)
    }

    /// Ask `gh` which repository the checkout `folder` is, once.
    pub(crate) fn probe_repo(&mut self, folder: &str) {
        if self.waiting || self.repo_folders.contains(folder) {
            return;
        }
        match self.spawn(gh::repo_args(), folder, Job::Repo(folder.to_owned())) {
            Ok(_) => {
                self.repo_folders.insert(folder.to_owned());
            }
            Err(_) if self.waiting => {}
            Err(err) => {
                host::log(&format!("can't tell {folder}'s repository: {err}"));
                self.repo_folders.insert(folder.to_owned());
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
            "list-refresh" => self.fetch_view_list(view, true),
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
        self.leave_list(view);
        self.show_instead(&shown, &row.key, true);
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

/// A list as stored the last time GitHub's answer changed (`kv`,
/// `list:<search>`: when, a line break, the answer), or an empty one.
fn stored_list(query: &str) -> List {
    let stored = host::kv_get(&format!("list:{query}"));
    let parsed = stored.as_deref().and_then(|s| s.split_once('\n')).and_then(|(when, out)| {
        let (rows, total) = gh::parse_search(out).ok()?;
        Some(List { rows, total, fetched: when.parse().unwrap_or(0), ..List::default() })
    });
    parsed.unwrap_or_default()
}

// ---- Drawing ------------------------------------------------------------------------

/// Where the lists stand, for drawing one.
struct Place<'a> {
    scope: Option<&'a str>,
    scopes: &'a [String],
    /// The user hasn't yet let the plugin run `gh`.
    waiting: bool,
    /// `owner/repo#n` → `(thread_id, title)`.
    linked_threads: &'a HashMap<String, (String, String)>,
    /// Candidate projects when picking where to start "Review in new thread".
    review_projects: &'a [(String, String)],
}

fn draw(
    pane_key: &str,
    ask: &Ask,
    list: Option<&List>,
    place: &Place<'_>,
    showing: Option<&str>,
    keys: &[(&'static str, Vec<String>)],
) -> El {
    let (scope, scopes) = (place.scope, place.scopes);
    let key = |name: &str| match keys_of(keys, name).first().map(String::as_str) {
        Some("tab") => "⇥".to_owned(),
        Some(k) => k.to_owned(),
        None => String::new(),
    };
    let scope_button = div()
        .flex_none()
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
        .tooltip(format!("Which repositories ({})", key("scope")))
        .on_click("scope")
        .child(icon("folder").size(13.))
        .child(scope.unwrap_or("All of GitHub").to_owned())
        .child(icon(if ask.picking { "chevron-down" } else { "chevron-right" }).size(11.));
    let refreshing = list.is_some_and(|l| l.reading.is_some());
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
    let head = div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(8.)
        .when_some(back, El::child)
        .child(text("Pull requests").text_base().semibold())
        .child(div().flex_1())
        .child(scope_button)
        .child(if refreshing {
            div().size(24.).flex_row().items_center().justify_center().child(spinner())
        } else {
            icon_button("refresh")
                .tooltip(format!("Refresh ({})", key("refresh")))
                .on_click("list-refresh")
        });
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
    let field = div()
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
        ));
    let status = if place.waiting {
        Some(("Waiting for you to let Pull requests run gh.".to_owned(), "warning", false))
    } else if ask.looking {
        Some(("Looking for this branch's pull request…".to_owned(), "text-muted", true))
    } else if let Some(error) = &ask.error {
        Some((error.clone(), "danger", false))
    } else {
        ask.note.clone().map(|n| (n, "text-faint", false))
    };
    let status = status.map(|(line, color, busy)| {
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(8.)
            .when(busy, |d| d.child(spinner()))
            .child(sel_text(line).text_xs().text_color(color))
    });
    let picker = ask.picking.then(|| picker(scope, scopes));
    let review_picker = ask
        .review_target
        .as_ref()
        .map(|target| review_project_picker(target, place.review_projects));
    let tabs =
        div().flex_none().self_start().flex_row().gap(2.).p(2.).rounded(8.).bg("surface").children(
            ListTab::ALL.iter().map(|tab| {
                let on = *tab == ask.tab;
                div()
                    .px(12.)
                    .py(4.)
                    .rounded(6.)
                    .text_sm()
                    .when(on, |d| d.bg("surface-raised").text_color("text").medium())
                    .when(!on, |d| d.text_color("text-muted").hover(|s| s.text_color("text")))
                    .on_click(format!("list-tab:{}", tab.name()))
                    .child(tab.label())
            }),
        );
    let body = match (search_query(ask.tab, scope, &ask.search), list) {
        (None, _) => view::message(
            "Pick a repository to list its open pull requests, or search.",
            Some(&format!(
                "{} picks one; Mine and Review requested search all of GitHub.",
                key("scope")
            )),
        ),
        (Some(_), None) => view::message("Reading the list…", None),
        (Some(_), Some(list)) => rows(pane_key, ask, list, place.linked_threads),
    };
    let hints = format!(
        "↑↓ {} {}  ·  ↩ open  ·  {} thread  ·  {} search  ·  {} or {} {} {} tabs  ·  {} repository  ·  {} GitHub  ·  {} refresh{}",
        key("next-file"),
        key("prev-file"),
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

fn picker(scope: Option<&str>, scopes: &[String]) -> El {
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
            .child(icon(if on { "check" } else { "circle" }).size(12.).text_color("text-faint"))
            .child(label.to_owned())
    };
    div()
        .flex_none()
        .flex_col()
        .gap(2.)
        .p(6.)
        .rounded(8.)
        .border_1()
        .border_color("border")
        .child(option("All of GitHub", "scope-set:".into(), scope.is_none()))
        .children(
            scopes.iter().map(|repo| {
                option(repo, format!("scope-set:{repo}"), scope == Some(repo.as_str()))
            }),
        )
        .child(
            text("Or type owner/repo in the box and press ↩.")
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
}
