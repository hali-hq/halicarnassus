//! Tasks: a lightweight issue tracker kept in the repo, for you and Claude.
//!
//! The panel shows the repository of the workspace you're in (its main
//! checkout, plus who has claimed what), or the project picked in its
//! project menu (`p`), which sticks until another pick or "Follow
//! workspace". Claude works through `hal call tasks …` (see `cli.rs`),
//! taught by a skill this plugin declares. Data layout: `store.rs`.
//! The composer offers the shown repository's issues as `@task:<id>`
//! mentions (`offer_mentions`); a mention sends Claude the issue.

mod cli;
mod deps;
mod scan;
mod store;
mod who;

use std::collections::BTreeMap;

use hal_sdk::*;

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

#[derive(Default)]
struct Tasks {
    /// The repository shown: the picked project's, else the workspace's.
    place: Option<Place>,
    /// The project picked in the project menu (its path): shown whatever
    /// the workspace is, until another pick or "Follow workspace".
    pinned: Option<String>,
    /// The project menu is open.
    project_menu: bool,
    /// The highlighted row of a project list (`choices`).
    menu_ix: usize,
    /// Paths being watched for changes.
    watched: Vec<String>,
    issues: Vec<Issue>,
    claims: BTreeMap<String, Claim>,
    errors: Vec<String>,
    /// Why nothing can be shown (e.g. waiting for file access).
    blocked: Option<String>,
    /// The shown checkout has a `.tasks/` folder (checked on reload).
    has_tracker: bool,
    filter: String,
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
    /// This plugin's views, and what each shows: those on screen, and those
    /// kept for a pane in another workspace (`host::offscreen`), so coming
    /// back to it doesn't count as it appearing. `None` until the first
    /// look, so views there at launch don't take the focus.
    views: Option<BTreeMap<u64, String>>,
    /// An action that failed while the user was being asked for access:
    /// run again once they answer (`plugins-changed`).
    retry: Option<String>,
    /// What `DETAIL_KEYS` are bound to now (read on first render: `keys_for`
    /// is empty during `init`), and what we last asked the host for.
    keys: Option<Vec<(&'static str, Vec<String>)>>,
    view_keys: Vec<String>,
    /// Rows a page key moves (from the view's height).
    page_rows: usize,
    /// The view that last handled an event, to give the keyboard back to.
    view: Option<u64>,
    /// A scan of `.tasks/` is with the worker (see `scan`): when it was
    /// posted, and `reloads` then.
    scanning: Option<(u64, u64)>,
    /// Something changed while it was: scan again when it's back.
    rescan: bool,
    /// Reloads done here (`reload_now`): a scan posted before the last one
    /// is older than what's shown.
    reloads: u64,
}

/// A scan not back after this many seconds is taken as lost (its worker
/// was stopped, say) and posted again.
const SCAN_LOST_SECS: u64 = 10;

impl Tasks {
    /// Show the picked project, else follow the workspace you're in
    /// (`workspace_folder`). Reload if it changed.
    fn sync_place(&mut self) {
        let cwd = self.pinned.clone().or_else(workspace_folder);
        let place = cwd.map(|cwd| store::locate(&cwd));
        if place != self.place {
            // The first time (after loading) keeps the issue a reload restored.
            if self.place.is_some() {
                self.open = None;
            }
            self.place = place;
            self.editing = false;
            self.selected = 0;
            // Not the last project's issues while this one's are read.
            self.issues.clear();
            self.claims.clear();
            self.errors.clear();
            self.reload();
        }
    }

    /// Read the issues again, in the worker when we may read files (it
    /// lists `.tasks/` and reads what changed, off the main thread; see
    /// `scan`), else here.
    fn reload(&mut self) {
        if self.place.is_some() && host::capability("read-files") == CapabilityState::Allowed {
            let now = host::now();
            if let Some((posted, _)) = self.scanning
                && now.saturating_sub(posted) < SCAN_LOST_SECS
            {
                self.rescan = true;
                return;
            }
            if worker::post(scan::WORKER, &scan::request(&self.shown().tasks())).is_ok() {
                self.scanning = Some((now, self.reloads));
                // Its worker may be stopped (the plugin turned off) with no
                // answer: then this posts again.
                host::set_timer(
                    u32::try_from(SCAN_LOST_SECS * 1000).unwrap_or(u32::MAX),
                    "scan-lost",
                );
                return;
            }
        }
        self.reload_now();
    }

    /// The worker's scan is back: show what it found.
    fn scanned(&mut self, message: &str) {
        let Some((_, reloads)) = self.scanning.take() else { return };
        let shown = self.shown();
        match scan::Scan::parse(message) {
            // Another project is shown now (the next scan is for it).
            Some(scan) if scan.dir != shown.tasks() => self.rescan = true,
            // Read here since it was posted (the user changed an issue):
            // what's shown is newer.
            Some(_) if reloads != self.reloads => {}
            Some(scan) => {
                self.blocked = None;
                self.has_tracker = scan.error.is_none();
                let (issues, errors) = scan.load();
                self.loaded(shown, issues, errors);
            }
            None => {
                host::log("[tasks] the scan worker's answer made no sense");
                self.reload_now();
            }
        }
        if std::mem::take(&mut self.rescan) {
            self.reload();
        }
    }

    /// Read the issues again, here and now.
    fn reload_now(&mut self) {
        self.reloads += 1;
        let Some(place) = self.place.clone() else {
            self.issues.clear();
            self.has_tracker = false;
            self.offer_mentions();
            return;
        };
        // The main checkout: worktrees' changes show once merged.
        let shown = Place { checkout: place.main.clone(), main: place.main.clone() };
        // Also how we learn that file access isn't allowed (yet).
        match host::read_folder(&shown.tasks()) {
            Err(err) if host::capability("read-files") != CapabilityState::Allowed => {
                self.blocked = Some(err);
                self.issues.clear();
                self.offer_mentions();
                return;
            }
            result => {
                self.blocked = None;
                self.has_tracker = result.is_ok();
            }
        }
        let (issues, errors) = store::load_all(&shown.tasks());
        self.loaded(shown, issues, errors);
    }

    /// Show the issues read from `shown`.
    fn loaded(&mut self, shown: Place, issues: Vec<Issue>, errors: Vec<String>) {
        // Keep the same issue selected, wherever it moved to.
        let selected = self.visible().get(self.selected).map(|i| i.id.clone());
        self.issues = issues;
        if let Some(ix) = selected.and_then(|id| self.visible().iter().position(|i| i.id == id)) {
            self.selected = ix;
        }
        self.errors = errors;
        self.claims = store::load_claims(&shown);
        let want = vec![shown.tasks()];
        if want != self.watched {
            for path in &self.watched {
                let _ = host::watch(path, false);
            }
            // Watch the checkout's .tasks even before it exists: `init` makes it.
            for path in &want {
                let _ = host::watch(path, true);
            }
            self.watched = want;
        }
        self.offer_mentions();
    }

    /// Offer the issues to `@`-mention in the composer, in threads working in
    /// the shown repository: open ones first (by priority), then closed ones,
    /// most recently updated first. A mention sends Claude the issue.
    fn offer_mentions(&self) {
        let mut issues: Vec<(&Issue, Status)> =
            self.issues.iter().map(|i| (i, self.status_of(i))).collect();
        issues.sort_by_key(|(i, status)| {
            (status.closed(), store::priority_rank(i.priority), std::cmp::Reverse(i.updated))
        });
        let items = issues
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
            .collect();
        // The checkout shown, and the one the active thread is in.
        let mut folders: Vec<String> =
            self.place.iter().flat_map(|p| [p.main.clone(), p.checkout.clone()]).collect();
        folders.dedup();
        host::set_mentionables(&MentionSource {
            plugin: String::new(),
            kind: MENTION_KIND.into(),
            name: "Tasks".into(),
            icon: "check".into(),
            folders,
            open_method: "open".into(),
            items: if self.place.is_some() { items } else { Vec::new() },
        });
    }

    /// Focus the filter when a new Tasks panel appears (opened, or a layout
    /// preset made one), not when it was already there, came with the
    /// launch, or comes back on screen with its workspace: switching
    /// workspaces, the layout gives the keyboard back to the pane that had
    /// it, and that may not be this one.
    fn note_views(&mut self) {
        let now: BTreeMap<u64, String> = host::views()
            .into_iter()
            .filter(|v| v.plugin == ID)
            .map(|v| (v.id, v.reference))
            .collect();
        let appeared =
            self.views.as_ref().is_some_and(|before| now.keys().any(|v| !before.contains_key(v)));
        let mut known = self.views.take().unwrap_or_default();
        let offscreen = host::offscreen();
        known.retain(|_, reference| offscreen.contains(reference));
        known.extend(now);
        self.views = Some(known);
        if appeared && self.open.is_none() {
            focus_filter_soon();
        }
    }

    fn shown(&self) -> Place {
        let main = self.place.as_ref().map(|p| p.main.clone()).unwrap_or_default();
        Place { checkout: main.clone(), main }
    }

    fn status_of(&self, issue: &Issue) -> Status {
        cli::shown_status(issue, self.claims.get(&issue.id))
    }

    /// Issues in the list, in display order (grouped by status, then `sort`).
    fn visible(&self) -> Vec<&Issue> {
        let q = self.filter.trim().to_lowercase();
        let mut rows: Vec<&Issue> = self
            .issues
            .iter()
            .filter(|i| self.show_closed || !self.status_of(i).closed())
            .filter(|i| {
                q.is_empty()
                    || i.title.to_lowercase().contains(&q)
                    || i.id.to_lowercase().contains(&q)
                    || i.labels.iter().any(|l| l.to_lowercase().contains(&q))
            })
            .collect();
        rows.sort_by(|a, b| {
            self.status_of(a).cmp(&self.status_of(b)).then_with(|| self.sort.compare(a, b))
        });
        rows
    }

    fn issue(&self, id: &str) -> Option<&Issue> {
        self.issues.iter().find(|i| i.id == id)
    }

    /// After the user changed an issue: read them again now, so what they
    /// did shows at once (a new issue opens, say).
    fn act(&mut self, result: Result<(), String>) {
        self.notice = result.err();
        self.reload_now();
    }

    fn create(&mut self) {
        let title = self.filter.trim().to_owned();
        if title.is_empty() {
            self.notice = Some("Type a title in the box, then ⌘⏎ to create it.".into());
            host::focus_input(FILTER);
            return;
        }
        let dir = self.shown().tasks();
        let issue = Issue::new(store::new_id(&dir), title);
        let id = issue.id.clone();
        let result = store::save(&dir, &issue);
        if result.is_ok() {
            self.filter.clear();
            host::set_input_text(FILTER, "");
            self.open = Some(id);
        }
        self.act(result);
    }

    fn update(&mut self, id: &str, f: impl FnOnce(&mut Issue)) {
        let dir = self.shown().tasks();
        let result = store::load(&dir, id).and_then(|mut issue| {
            f(&mut issue);
            issue.updated = host::now();
            store::save(&dir, &issue)?;
            if issue.status.closed() {
                cli::unclaim(&self.shown(), id)?;
            }
            Ok(())
        });
        self.act(result);
    }

    fn post_comment(&mut self, id: &str, screenshot: bool) {
        let text = self.comment.trim().to_owned();
        if text.is_empty() && !screenshot {
            return;
        }
        let place = self.shown();
        let (by, thread) = who::sign(&place, None);
        let files = match cli::attach(&place, &place.checkout, id, screenshot, &[]) {
            Ok(files) => files,
            Err(err) => {
                self.notice = Some(err);
                return;
            }
        };
        self.comment.clear();
        host::set_input_text(COMMENT, "");
        self.update(id, |issue| {
            issue.comments.push(Comment { at: host::now(), by, thread, text, files })
        });
    }

    /// Start a thread on the issue, claimed for it, and show it.
    fn start(&mut self, id: &str) {
        let Some(issue) = self.issue(id).cloned() else { return };
        let place = self.shown();
        let prompt = format!(
            "Work on task {}: {}. Start with `hal call tasks show {}` (the halicarnassus:tasks skill \
             explains the tracker), and finish with `hal call tasks done`.",
            issue.id, issue.title, issue.id
        );
        let options = ThreadOptions {
            title: Some(format!("{}: {}", issue.id, issue.title)),
            ..Default::default()
        };
        let thread = match host::start_thread_with(&place.main, &prompt, &options) {
            Ok(thread) => thread,
            Err(err) => return self.act(Err(err)),
        };
        let mut issue = issue;
        let result = cli::claim(&place, &mut issue, &thread);
        host::open(&Ref::thread(thread).to_string(), Placement::Auto);
        self.act(result);
    }

    // ---- Rendering --------------------------------------------------------------------

    fn list_view(&mut self) -> El {
        let count = self.visible().len();
        self.selected = self.selected.min(count.saturating_sub(1));
        let rows = self.visible();
        let mut body = div().id(ROWS).flex_col().scroll_y().flex_1().min_h_0().pb(8.);
        let mut last: Option<Status> = None;
        for (ix, issue) in rows.iter().enumerate() {
            let status = self.status_of(issue);
            if last != Some(status) {
                let count = rows.iter().filter(|i| self.status_of(i) == status).count();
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
            body = body.child(self.row(issue, ix == self.selected));
        }
        if rows.is_empty() {
            let hint = if self.issues.is_empty() {
                "No issues yet. Type a title above and press ⌘⏎."
            } else {
                "Nothing matches."
            };
            body = body.child(text(hint).text_sm().text_color("text-faint").p(16.));
        }
        div().flex_col().size_full().child(self.toolbar()).child(body).child(self.footer())
    }

    fn toolbar(&self) -> El {
        div()
            .flex_row()
            .items_center()
            .gap(6.)
            .p(8.)
            .border_b(1.)
            .border_color("border")
            .child(
                div().flex_1().min_w_0().child(
                    text_input(FILTER, "Filter, or type a title and ⌘⏎ to create")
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
            .child(self.project_control())
            .child(self.sort_control())
            .child(icon_button("plus").tooltip("New issue (⌘⏎)").on_click("create"))
            .child(
                icon_button(if self.show_closed { "archive" } else { "unarchive" })
                    .tooltip(if self.show_closed {
                        "Hide done and canceled"
                    } else {
                        "Show done and canceled"
                    })
                    .on_click("toggle-closed"),
            )
    }

    /// "Priority ▾": what the list is sorted by, opening a menu to change it.
    fn sort_control(&self) -> El {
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
            .when(self.sort_menu, |d| d.bg("surface-hover"))
            .tooltip("Sort within each status")
            .on_click("sort-menu")
            .child(text(self.sort.title()).text_xs().flex_none())
            .child(text("▾").text_xs().text_color("text-faint"));
        let mut out = div().relative().flex_none().child(trigger);
        if self.sort_menu {
            let mut menu = overlay(OverlayAnchor::BelowRight)
                .on_click_outside("sort-close")
                .id("sort-menu")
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
                let on = sort == self.sort;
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
    fn project_control(&self) -> El {
        let name =
            self.place.as_ref().map_or_else(|| "No project".to_owned(), |p| project_name(&p.main));
        // An accent folder says it's pinned: it won't follow the workspace.
        let (tooltip, folder_color) = if self.pinned.is_some() {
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
            .when(self.project_menu, |d| d.bg("surface-hover"))
            .tooltip(tooltip)
            .on_click("project-menu")
            .child(icon("folder").size(12.).flex_none().text_color(folder_color))
            .child(text(name).text_xs().truncate())
            .child(text("▾").text_xs().text_color("text-faint").flex_none());
        let mut out = div().relative().flex_none().min_w_0().child(trigger);
        if self.project_menu {
            let menu = overlay(OverlayAnchor::BelowRight)
                .on_click_outside("project-close")
                .id("project-menu")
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
            out = out.child(self.choice_rows().into_iter().fold(menu, El::child));
        }
        out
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

    /// A project list's rows, ✓ on the one in effect, the highlighted one
    /// (`menu_ix`) shaded.
    fn choice_rows(&self) -> Vec<El> {
        let choices = self.choices();
        let current = self.current_choice(&choices);
        let highlighted = self.menu_ix.min(choices.len().saturating_sub(1));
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

    /// A project list is up and takes the keys: the menu, or the empty view's.
    fn picking(&self) -> bool {
        self.blocked.is_none() && !self.editing && (self.project_menu || !self.has_tracker)
    }

    /// One of `MENU_KEYS`, in a project list.
    fn menu_key(&mut self, key: &str) {
        let choices = self.choices();
        let last = choices.len().saturating_sub(1);
        match key {
            "up" | "k" => self.menu_ix = self.menu_ix.min(last).saturating_sub(1),
            "down" | "j" => self.menu_ix = (self.menu_ix + 1).min(last),
            "enter" => {
                if let Some(choice) = choices.get(self.menu_ix) {
                    self.action(&choice.action());
                }
            }
            "escape" if self.project_menu => self.project_menu = false,
            _ => {}
        }
    }

    /// Highlight the project list's row in effect now (else the first).
    fn reset_menu_ix(&mut self) {
        let choices = self.choices();
        self.menu_ix = self.current_choice(&choices).unwrap_or(0);
    }

    /// Show project `path`'s tasks from now on, or (`None`) the workspace's.
    fn pin(&mut self, path: Option<String>) {
        self.pinned = path;
        self.project_menu = false;
        self.notice = None;
        self.sync_place();
        self.reset_menu_ix();
    }

    fn row(&self, issue: &Issue, selected: bool) -> El {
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
        let waiting = deps::open_blockers(issue, &self.issues);
        if !waiting.is_empty() && !issue.status.closed() {
            row = row.child(
                text("blocked")
                    .text_xs()
                    .text_color("warning")
                    .flex_none()
                    .tooltip(format!("Blocked by {}", waiting.join(", "))),
            );
        }
        if let Some(claim) = self.claims.get(&issue.id).filter(|_| !issue.status.closed()) {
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
                    .child(
                        text(issue.comments.len().to_string()).text_xs().text_color("text-faint"),
                    ),
            );
        }
        row.when(selected, |r| r.bg("selection"))
    }

    fn footer(&self) -> El {
        let place = self.place.as_ref();
        let mut out = div().flex_col().gap(4.).px(12.).py(6.).border_t(1.).border_color("border");
        if let Some(notice) = &self.notice {
            out = out.child(text(notice.clone()).text_xs().text_color("danger"));
        }
        for e in &self.errors {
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

    fn detail_view(&self, id: &str) -> El {
        let Some(issue) = self.issue(id) else {
            return div()
                .p(16.)
                .flex_col()
                .gap(8.)
                .child(text(format!("{id} is gone (deleted, or not on this branch).")).text_sm())
                .child(button("Back").on_click("back"));
        };
        let status = self.status_of(issue);
        let tasks_dir = self.shown().tasks();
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
        if self.editing {
            body = body
                .child(
                    text_input(EDIT_TITLE, "Title")
                        .max_lines(2)
                        .intercept(&["escape", "cmd-enter"]),
                )
                .child(
                    text_input(EDIT_DESC, "Description (markdown)")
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
        if let Some(claim) = self.claims.get(&issue.id).filter(|_| !issue.status.closed()) {
            // A thread archived since (it finished and was put away): name
            // it, and bring it back rather than open it.
            let live = host::thread(&claim.thread);
            let archived = live
                .is_none()
                .then(|| host::archived_threads().into_iter().find(|t| t.id == claim.thread))
                .flatten();
            let title = live.and_then(|t| t.title).or_else(|| archived.as_ref()?.title.clone());
            let mut who = title.map_or_else(|| "a thread".to_owned(), |t| format!("“{t}”"));
            if archived.is_some() {
                who.push_str(" (archived)");
            }
            let (open, action) = if archived.is_some() {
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
                    .child(
                        text(if claim.finished {
                            format!("Done on its branch by {who}: shows as done once merged")
                        } else {
                            format!("Claimed by {who}")
                        })
                        .text_sm(),
                    )
                    .child(ghost_button(open).on_click(action))
                    .child(ghost_button("Unclaim").on_click(format!("unclaim:{}", issue.id))),
            );
        }
        body = self.dependencies(body, issue);
        if !self.editing && !issue.description.trim().is_empty() {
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
                text_input(COMMENT, "Leave a comment… (⏎ to post, esc to leave)")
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
            .id(DETAIL)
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
            .when_some(self.notice.clone(), |el, n| {
                el.child(text(n).text_xs().text_color("danger").px(12.).py(6.))
            })
            .when(!self.editing, |el| el.child(self.key_hints()))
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

    /// What one of `DETAIL_KEYS` is bound to now.
    fn keys_of(&self, name: &str) -> &[String] {
        self.keys
            .as_ref()
            .and_then(|keys| keys.iter().find(|(n, _)| *n == name))
            .map_or(&[], |(_, k)| k.as_slice())
    }

    /// Read the keys (the first render after loading, or after they were
    /// rebound), and tell the host which ones the view takes: the issue
    /// view's while it shows an issue (not while editing), the list's while
    /// it shows the list, `MENU_KEYS` while a project list is up.
    fn sync_keys(&mut self) {
        if self.keys.is_none() {
            let names = DETAIL_KEYS.iter().chain(&LIST_KEYS).map(|(name, ..)| *name);
            self.keys = Some(names.map(|name| (name, host::keys_for(name))).collect());
        }
        let named = |keys: &[(&'static str, &str, &[&str], &str)]| -> Vec<String> {
            keys.iter().flat_map(|(name, ..)| self.keys_of(name).iter().cloned()).collect()
        };
        let want: Vec<String> = if self.picking() {
            MENU_KEYS.iter().map(|&k| k.to_owned()).collect()
        } else if self.blocked.is_some() || self.editing {
            Vec::new()
        } else if self.open.is_some() {
            named(&DETAIL_KEYS)
        } else {
            named(&LIST_KEYS)
        };
        if want != self.view_keys {
            host::set_view_keys(&want);
            self.view_keys = want;
        }
    }

    /// Put the issue's title and description in the edit inputs, and focus
    /// the title.
    fn fill_edit(&self) {
        host::set_input_text(EDIT_TITLE, &self.edit_title);
        host::set_input_text(EDIT_DESC, &self.edit_desc);
        host::focus_input(EDIT_TITLE);
    }

    /// Give the keyboard to the view itself (not an input in it), so the
    /// issue view's keys and the arrows work.
    fn focus_view_itself(&self) {
        if let Some(view) = self.view {
            host::focus_view_itself(view);
        }
    }

    /// Show issue `id`, from the top, with the keyboard on the view.
    fn open_issue(&mut self, id: String) {
        if let Some(ix) = self.visible().iter().position(|i| i.id == id) {
            self.selected = ix;
        }
        self.open = Some(id);
        self.editing = false;
        self.notice = None;
        host::scroll_to_child(DETAIL, 0);
        self.focus_view_itself();
    }

    /// `open <id>`: show the issue in a Tasks pane (opening one if none is on
    /// screen), from the workspace's repository.
    fn show_issue(&mut self, args: &[String]) -> Result<String, String> {
        let [raw] = args else { return Err("Usage: open <id>".into()) };
        self.sync_place();
        let id = store::normalize_id(raw);
        if !self.issues.iter().any(|i| i.id == id) {
            let picked = match (&self.pinned, &self.place) {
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
        self.open_issue(id.clone());
        Ok(format!("Opened {id} in Tasks."))
    }

    /// The issue `delta` rows away in the list (as filtered and sorted).
    fn step_issue(&mut self, delta: isize) {
        let rows = self.visible();
        let here = self
            .open
            .as_ref()
            .and_then(|id| rows.iter().position(|i| &i.id == id))
            .unwrap_or(self.selected);
        let Some(next) = here.checked_add_signed(delta).and_then(|ix| rows.get(ix)) else {
            return;
        };
        let id = next.id.clone();
        self.open_issue(id);
    }

    /// Select row `ix` of the list (clamped to it), scrolled into view.
    fn select(&mut self, ix: usize) {
        let rows = self.visible();
        let Some(last) = rows.len().checked_sub(1) else { return };
        let ix = ix.min(last);
        // The scroller's children are the rows, with a heading before each
        // status group: count the headings up to this row's.
        let statuses: Vec<Status> = rows[..=ix].iter().map(|i| self.status_of(i)).collect();
        let headings = 1 + statuses.windows(2).filter(|w| w[0] != w[1]).count();
        // A group's first row brings its heading into view with it.
        let first_in_group = ix == 0 || statuses[ix - 1] != statuses[ix];
        let child = ix + headings - usize::from(first_in_group);
        self.selected = ix;
        host::scroll_to_child(ROWS, u32::try_from(child).unwrap_or(u32::MAX));
    }

    /// One of `LIST_KEYS` (by name), from the list or the filter.
    fn list_key(&mut self, name: &str) {
        let page = self.page_rows.max(MIN_PAGE_ROWS);
        match name {
            "select-next" => self.select(self.selected + 1),
            "select-prev" => self.select(self.selected.saturating_sub(1)),
            "select-page-down" => self.select(self.selected + page),
            "select-page-up" => self.select(self.selected.saturating_sub(page)),
            "select-first" => self.select(0),
            "select-last" => self.select(usize::MAX),
            "open-selected" => {
                if let Some(id) = self.visible().get(self.selected).map(|i| i.id.clone()) {
                    self.open_issue(id);
                }
            }
            "filter" => host::focus_input(FILTER),
            // View keys come before Esc closing a popup: close ours first.
            "clear-filter" if self.sort_menu => self.sort_menu = false,
            "clear-filter" => {
                self.filter.clear();
                self.selected = 0;
                host::set_input_text(FILTER, "");
            }
            "toggle-closed" => self.action("toggle-closed"),
            "project-menu" => self.action("project-menu"),
            "sort-next" => {
                let sort = cycle(&Sort::ALL, self.sort, true);
                self.action(&format!("sort:{}", sort.key()));
            }
            _ => {}
        }
    }

    /// A key the view took (`set_view_keys`): the list's or the issue view's.
    fn view_key(&mut self, key: &str) {
        if self.picking() {
            return self.menu_key(key);
        }
        let bound = |keys: &[(&'static str, &str, &[&str], &str)]| {
            keys.iter()
                .map(|(name, ..)| *name)
                .find(|name| self.keys_of(name).iter().any(|k| k == key))
        };
        if self.open.is_none() {
            if let Some(name) = bound(&LIST_KEYS) {
                self.list_key(name);
            }
            return;
        }
        let Some(name) = bound(&DETAIL_KEYS) else { return };
        // Back works on an issue that's gone too.
        if name == "back" {
            return self.action("back");
        }
        let Some(issue) = self.open.as_deref().and_then(|id| self.issue(id)) else {
            return;
        };
        let forward = name.ends_with("-next");
        let action = match name.split_once('-').map_or(name, |(stem, _)| stem) {
            "next" => return self.step_issue(1),
            "prev" => return self.step_issue(-1),
            "status" => {
                format!("status:{}", cycle(&Status::ALL, self.status_of(issue), forward).key())
            }
            "priority" => format!("priority:{}", cycle(&[1, 2, 3, 4, 0], issue.priority, forward)),
            "size" => {
                let sizes: Vec<u8> = store::SIZES.into_iter().chain([0]).collect();
                format!("size:{}", cycle(&sizes, issue.size, forward))
            }
            "edit" => "edit".to_owned(),
            "comment" => {
                host::scroll_to_child(DETAIL, 1);
                host::focus_input(COMMENT);
                return;
            }
            _ => return,
        };
        self.action(&action);
    }

    /// "Blocked by" and "Blocks" lists, each issue a link to it.
    fn dependencies(&self, mut body: El, issue: &Issue) -> El {
        let blocks = deps::blocks(&self.issues, &issue.id);
        if !issue.blocked_by.is_empty() {
            let waiting = deps::open_blockers(issue, &self.issues).len();
            let heading = if waiting == 0 || issue.status.closed() {
                "Blocked by".to_owned()
            } else {
                format!("Blocked by · {waiting} still open")
            };
            body = body.child(section_heading(heading));
            for id in &issue.blocked_by {
                body = body.child(self.link_row(id));
            }
        }
        if !blocks.is_empty() {
            body = body.child(section_heading("Blocks".to_owned()));
            for other in blocks {
                body = body.child(self.link_row(&other.id));
            }
        }
        body
    }

    /// One linked issue: its status, id and title; missing ones say so.
    fn link_row(&self, id: &str) -> El {
        let row = div()
            .flex_row()
            .items_center()
            .gap(8.)
            .px(8.)
            .py(3.)
            .rounded(6.)
            .child(text(id.to_owned()).text_xs().mono().text_color("text-faint").flex_none());
        match self.issue(id) {
            Some(other) => {
                let status = self.status_of(other);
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

    fn empty_view(&self) -> El {
        let mut out = div().flex_col().gap(10.).p(16.);
        if let Some(blocked) = &self.blocked {
            return out
                .child(text("Tasks needs to read and write files in your projects.").text_sm())
                .child(text(blocked.clone()).text_xs().text_color("text-faint"));
        }
        // Pick a project here too (↑↓ and ⏎ work): nothing else is on screen.
        let rows = self.choice_rows();
        let no_projects = rows.is_empty();
        let list = |heading: &str| {
            let list = div()
                .flex_col()
                .max_w(360.)
                .child(text(heading).text_xs().text_color("text-faint").py(4.));
            rows.into_iter().fold(list, El::child)
        };
        let Some(place) = &self.place else {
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
            .when_some(self.notice.clone(), |el, n| {
                el.child(text(n).text_xs().text_color("danger"))
            });
        out.child(list("Or show another project's tasks:").mt(8.))
    }
}

/// The folder of the workspace you're in: the thread it shows, else the
/// project it's tagged with, never another workspace's (`workspace::here`).
fn workspace_folder() -> Option<String> {
    match workspace::here() {
        workspace::Here::Thread(id) => host::thread(&id).map(|t| t.cwd),
        workspace::Here::Project(path) => Some(path),
        workspace::Here::Nothing => None,
        // A layout without workspaces: the active thread's.
        workspace::Here::Unknown => host::active_thread()
            .and_then(|id| host::thread(&id))
            .map(|t| t.cwd)
            .or_else(|| host::projects().into_iter().next().map(|p| p.path)),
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
    /// Show the workspace's repository (`Tasks::pinned` cleared).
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

/// Focus the filter once it's drawn: the field doesn't exist until the
/// panel's first render, and the layout focuses a new pane's view itself a
/// moment after opening it, so a later try wins that.
fn focus_filter_soon() {
    host::focus_input(FILTER);
    host::set_timer(30, "focus-filter");
    host::set_timer(300, "focus-filter");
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
            .command("open", "Tasks: Open", Some("cmd-shift-i"));
        DETAIL_KEYS
            .iter()
            .chain(&LIST_KEYS)
            .fold(built, |m, (name, title, defaults, _)| m.key(name, title, defaults))
            .capability("read-files")
            .capability("write-files")
            .capability("threads")
            .skill("tasks", cli::SKILL_DESCRIPTION, cli::SKILL)
            .app_wide()
            .build()
    }

    /// The saved state: the open issue's id (or nothing), then on a second
    /// line the sort, on a third the picked project's path (or nothing).
    /// Older saves have fewer lines.
    fn init(&mut self, previous: Option<String>) {
        let previous = previous.unwrap_or_default();
        let mut lines = previous.lines();
        if let Some(open) = lines.next().map(str::trim).filter(|o| !o.is_empty()) {
            self.open = Some(open.to_owned());
        }
        if let Some(sort) = lines.next().and_then(Sort::parse) {
            self.sort = sort;
        }
        self.pinned = lines.next().filter(|p| !p.is_empty()).map(str::to_owned);
        // Load the issues (and offer them as mentions) right after loading,
        // without waiting for a pane or a thread switch.
        host::set_timer(0, "sync");
    }

    fn save_state(&self) -> Option<String> {
        Some(format!(
            "{}\n{}\n{}",
            self.open.as_deref().unwrap_or_default(),
            self.sort.key(),
            self.pinned.as_deref().unwrap_or_default()
        ))
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        // The list's rows: the view less its toolbar and footer.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a row count, floored at 0 and far below usize::MAX"
        )]
        let page_rows = ((view.height - 4. * ROW_HEIGHT) / ROW_HEIGHT).max(0.) as usize;
        self.page_rows = page_rows;
        if self.place.is_none() {
            self.sync_place();
        }
        self.sync_keys();
        // Not "no tracker here" while the first scan of this project is out.
        if self.blocked.is_none() && !self.has_tracker && self.scanning.is_some() {
            return div();
        }
        if self.blocked.is_some() || !self.has_tracker {
            return self.empty_view();
        }
        match self.open.clone() {
            Some(id) => self.detail_view(&id),
            None => self.list_view(),
        }
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        if let Some(view) = view {
            self.view = Some(view.id);
        }
        match event {
            UiEvent::Command(c) if c == "open" => {
                host::open(&Ref::panel(format!("{ID}/tasks")).to_string(), Placement::Auto);
                if self.open.is_none() {
                    focus_filter_soon();
                }
            }
            UiEvent::InputChanged(s) => match s.id.as_str() {
                FILTER => {
                    self.filter = s.text;
                    self.selected = 0;
                }
                COMMENT => self.comment = s.text,
                EDIT_TITLE => self.edit_title = s.text,
                EDIT_DESC => self.edit_desc = s.text,
                _ => {}
            },
            UiEvent::InputSubmit(s) if s.id == COMMENT => {
                self.comment = s.text;
                if let Some(id) = self.open.clone() {
                    self.post_comment(&id, false);
                }
            }
            // The view's own keys (it has the keyboard, not an input).
            UiEvent::InputKey((input, key)) if input.id.is_empty() => self.view_key(&key),
            UiEvent::InputKey((input, key)) if input.id == COMMENT && key == "escape" => {
                self.focus_view_itself()
            }
            UiEvent::InputKey((input, key)) if input.id == EDIT_TITLE || input.id == EDIT_DESC => {
                self.action(if key == "cmd-enter" { "save" } else { "cancel-edit" });
                self.focus_view_itself();
            }
            // The menu opened by a click while the filter had the keyboard.
            UiEvent::InputKey((input, key)) if input.id == FILTER && self.project_menu => {
                self.menu_key(&key)
            }
            UiEvent::InputKey((input, key)) if input.id == FILTER => match key.as_str() {
                "up" => self.list_key("select-prev"),
                "down" => self.list_key("select-next"),
                "pageup" => self.list_key("select-page-up"),
                "pagedown" => self.list_key("select-page-down"),
                "enter" => match self.visible().get(self.selected).map(|i| i.id.clone()) {
                    Some(id) => self.open_issue(id),
                    None => self.create(),
                },
                "cmd-enter" => self.create(),
                // Esc clears the filter, then hands the keyboard to the list.
                "escape" if self.filter.is_empty() => self.focus_view_itself(),
                "escape" => {
                    self.filter.clear();
                    self.selected = 0;
                    host::set_input_text(FILTER, "");
                }
                _ => {}
            },
            UiEvent::Action(a) => self.action(&a),
            UiEvent::Timer(t) if t == "sync" => self.sync_place(),
            UiEvent::Timer(t) if t == "scan-lost" => {
                if self
                    .scanning
                    .is_some_and(|(posted, _)| host::now().saturating_sub(posted) >= SCAN_LOST_SECS)
                {
                    self.reload();
                }
            }
            UiEvent::Timer(t) if t == "focus-filter" && self.open.is_none() => {
                host::focus_input(FILTER)
            }
            UiEvent::Timer(t) if t == "fill-edit" && self.editing => self.fill_edit(),
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ActiveThreadChanged(_) => self.sync_place(),
            HostEvent::PluginsChanged => {
                // Perhaps the user just answered an access prompt.
                if let Some(action) = self.retry.take() {
                    self.notice = None;
                    self.action(&action);
                }
                self.reload();
            }
            HostEvent::PathChanged(_) => self.reload(),
            HostEvent::WorkerMessage((name, message)) if name == scan::WORKER => {
                self.scanned(&message);
            }
            HostEvent::WorkerError((name, error)) if name == scan::WORKER => {
                host::log(&format!("[tasks] scanning in the worker failed: {error}"));
                self.scanning = None;
                self.rescan = false;
                self.reload_now();
            }
            // Perhaps another workspace, or this one got a project.
            HostEvent::ViewsChanged => {
                self.sync_place();
                self.note_views();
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
        self.reload();
        result
    }
}

impl Tasks {
    fn action(&mut self, a: &str) {
        self.run_action(a);
        // Asked for access mid-action: say so plainly, and retry when answered.
        let waiting = || {
            ["read-files", "write-files", "threads"]
                .into_iter()
                .any(|c| host::capability(c) == CapabilityState::Waiting)
        };
        if self.notice.is_some() && waiting() {
            self.notice = Some("Allow Tasks access in the prompt; it carries on by itself.".into());
            self.retry = Some(a.to_owned());
        }
    }

    fn run_action(&mut self, a: &str) {
        let (verb, arg) = a.split_once(':').unwrap_or((a, ""));
        let open = self.open.clone().unwrap_or_default();
        match verb {
            "init" => {
                let result = store::init(&self.shown());
                self.act(result);
            }
            "create" => self.create(),
            "toggle-closed" => {
                // Keep the selected issue selected if it's still shown.
                let selected = self.visible().get(self.selected).map(|i| i.id.clone());
                self.show_closed = !self.show_closed;
                self.selected = selected
                    .and_then(|id| self.visible().iter().position(|i| i.id == id))
                    .unwrap_or(0);
            }
            "sort-menu" => {
                self.sort_menu = !self.sort_menu;
                self.project_menu = false;
            }
            "project-menu" => {
                self.project_menu = !self.project_menu;
                self.sort_menu = false;
                self.reset_menu_ix();
                // Clicked open from anywhere: its keys work at once.
                if self.project_menu {
                    self.focus_view_itself();
                }
            }
            "project-close" => self.project_menu = false,
            "follow" => self.pin(None),
            "pin" if !arg.is_empty() => self.pin(Some(arg.to_owned())),
            "sort-close" => self.sort_menu = false,
            "sort" => {
                if let Some(sort) = Sort::parse(arg) {
                    self.sort = sort;
                    self.selected = 0;
                }
                self.sort_menu = false;
            }
            "open" => self.open_issue(arg.to_owned()),
            "back" => {
                self.open = None;
                self.editing = false;
                self.notice = None;
                self.select(self.selected);
                focus_filter_soon();
            }
            "edit" => {
                if let Some((title, desc)) =
                    self.issue(&open).map(|i| (i.title.clone(), i.description.clone()))
                {
                    self.edit_title = title;
                    self.edit_desc = desc;
                    self.editing = true;
                    // The inputs exist once drawn (the first edit draws them).
                    self.fill_edit();
                    host::set_timer(30, "fill-edit");
                }
            }
            "cancel-edit" => self.editing = false,
            "save" => {
                let (title, desc) =
                    (self.edit_title.trim().to_owned(), self.edit_desc.trim().to_owned());
                self.editing = false;
                self.update(&open, |i| {
                    if !title.is_empty() {
                        i.title = title;
                    }
                    i.description = desc;
                });
            }
            "status" => {
                if let Some(status) = Status::parse(arg) {
                    // Picking "In progress" doesn't claim; leaving it clears a claim.
                    if status != Status::InProgress {
                        let _ = cli::unclaim(&self.shown(), &open);
                    }
                    self.update(&open, |i| i.status = status);
                }
            }
            "priority" => {
                if let Ok(p) = arg.parse::<u8>() {
                    self.update(&open, |i| i.priority = p.min(4));
                }
            }
            "size" => {
                if let Ok(z) = arg.parse::<u8>() {
                    self.update(&open, |i| i.size = z.min(5));
                }
            }
            "comment" => self.post_comment(arg, false),
            "screenshot" => self.post_comment(arg, true),
            "start" => self.start(arg),
            "unclaim" => {
                let result = cli::unclaim(&self.shown(), arg);
                self.act(result);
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
