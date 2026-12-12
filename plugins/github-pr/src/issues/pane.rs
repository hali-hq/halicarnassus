//! The Issues views' glue: which repository a view shows (its workspace's
//! on the Mac, its project's on the phone, found by the same `gh repo view`
//! probe the pull requests list uses), reading what it needs, and its taps,
//! clicks and keys.

use hal_sdk::{
    interests::{self, Interest, Topic},
    *,
};

use super::view::{self, Filter};
use super::{PANEL, PHONE_PANEL, Repo, mentions};
use crate::list::ProbeRetry;
use crate::{ID, Prs};

/// Show issue `n` in a view's detail, keeping what it showed to go back to.
fn open_in(ui: &mut view::Ui, n: u64) {
    if ui.open == Some(n) {
        return;
    }
    if let Some(prev) = ui.open.replace(n) {
        ui.trail.push(prev);
    }
}

/// A desktop link can name a different repository from the active pane.
/// Back from that issue returns to the workspace list.
fn open_link(ui: &mut view::Ui, n: u64, repo: Option<Repo>) {
    if ui.linked_repo != repo {
        ui.trail.clear();
        ui.open = None;
        ui.linked_repo = repo;
    }
    open_in(ui, n);
}

/// Whether `view` is one of the Issues views.
pub(crate) fn is_issues(view: &ViewInfo) -> bool {
    view.surface == PANEL || view.surface == PHONE_PANEL
}

/// The pane's reference, as a panel shown in a pane.
pub(crate) fn reference() -> String {
    format!("panel:{ID}/{PANEL}")
}

/// A selected issue opens in the repository it was read from, even if
/// the project has since changed its origin.
fn linked_issue(props: &str) -> Option<(Repo, u64)> {
    use hal_sdk::json::Persist as _;
    let props = json::Value::parse(props)?;
    let repo = Repo::parse(props.get("repo")?.as_str()?)?;
    let n = u64::from_json(props.get("issue")?)?;
    (n > 0).then_some((repo, n))
}

impl Prs {
    /// The folder a view's repository comes from.
    fn issues_folder(view: &ViewInfo) -> Option<String> {
        if view.surface == PHONE_PANEL {
            return view.project.clone();
        }
        workspace::here().or_active_thread().folder()
    }

    /// The repository of `folder`, or why there's none (yet).
    fn issues_repo(&mut self, folder: Option<&str>, first: bool) -> Result<Repo, &'static str> {
        let Some(folder) = folder else { return Err("No project here.") };
        self.expire_repo_probes(host::now());
        self.probe_repo(folder, if first { ProbeRetry::Failed } else { ProbeRetry::Never });
        match self.repo_probes.get(folder) {
            Some(probe) => match probe.repo().and_then(Repo::parse) {
                Some(repo) => Ok(repo),
                None if matches!(probe, crate::list::RepoProbe::InFlight { .. }) => {
                    Err("Finding the repository…")
                }
                None => Err("Not a GitHub checkout."),
            },
            None if self.waiting => Err("Waiting for permission to run gh…"),
            None => Err("Finding the repository…"),
        }
    }

    #[cfg_attr(
        dylint_lib = "hal_lints",
        expect(
            non_local_effect_before_unhandled_error,
            reason = "the pane shows the error held in `repo` below"
        )
    )]
    pub(crate) fn render_issues(&mut self, view: &ViewInfo) -> El {
        interests::subscribe_view(
            view.id,
            &[
                Interest::all(Topic::Views),
                Interest::all(Topic::Threads),
                Interest::all(Topic::Plugins),
                Interest::all(Topic::Keybindings),
            ],
        );
        let phone = view.surface == PHONE_PANEL;
        if !phone {
            self.sync_keys();
        }
        let folder = Self::issues_folder(view);
        let pending = if phone { None } else { self.issues.pending_open.take() };
        // Asked for a while ago and no pane drew it then: not now either.
        let pending = pending.filter(|(_, at, _)| host::now() <= at + 5);
        let (first, ui) = {
            let slot = self.issues.views.entry(view.id);
            let first = matches!(slot, std::collections::hash_map::Entry::Vacant(_));
            let ui = slot.or_default();
            ui.folder.clone_from(&folder);
            if first
                && phone
                && let Some((repo, n)) = linked_issue(&view.props)
            {
                ui.linked_repo = Some(repo);
                open_in(ui, n);
            }
            if let Some((n, _, repo)) = pending {
                open_link(ui, n, repo);
            }
            (first, ui.clone())
        };
        let repo = match &ui.linked_repo {
            Some(repo) => Ok(repo.clone()),
            None => self.issues_repo(folder.as_deref(), first),
        };
        if let Ok(repo) = &repo {
            self.issues.want_list(repo, ui.filter.state(), false);
            if let Some(n) = ui.open {
                self.issues.want_issue(repo, n, false);
            }
        }
        // Claimed threads are named by their titles, read one at a time.
        let title = |id: &str| -> Option<String> {
            host::thread(id).and_then(|t| t.title).filter(|t| !t.is_empty())
        };
        let issues = &self.issues;
        let claims = &issues.claims;
        let listing = repo
            .as_ref()
            .ok()
            .and_then(|r| issues.lists.get(&(r.clone(), ui.filter.state().to_owned())));
        let shown = match (&repo, ui.open) {
            (Ok(r), Some(n)) => issues.shown.get(&r.issue_key(n)),
            _ => None,
        };
        // The rows and the counts, once per render.
        let (rows, counts) = match &repo {
            Ok(r) => {
                let rows = view::visible(listing, &ui, r, claims);
                let counts = view::counts(listing, &ui, r, claims, rows.len());
                (rows, counts)
            }
            Err(_) => (Vec::new(), [None, None, None]),
        };
        let repo_ref = repo.as_ref().map_err(|e| *e);
        if phone {
            return super::phone::draw(&super::phone::Model {
                view: view.id,
                ui: &ui,
                repo: repo_ref,
                listing,
                shown,
                claims,
                rows: &rows,
                thread_title: &title,
            });
        }
        let hints = if ui.open.is_some() {
            "Esc back  ·  o GitHub  ·  r refresh".to_owned()
        } else {
            format!(
                "↑↓ j k move  ·  {} open  ·  {} or 1 2 3 Open, Ready, Closed  ·  o GitHub  ·  r refresh",
                hal_sdk::util::pretty_keys("enter"),
                hal_sdk::util::pretty_keys("tab")
            )
        };
        view::draw(&view::Model {
            view: view.id,
            ui: &ui,
            repo: repo_ref,
            listing,
            shown,
            claims,
            rows: &rows,
            counts: &counts,
            thread_title: &title,
            hints,
        })
    }

    /// Offer the workspace repository's open issues to `@`-mention, reading
    /// its list when it's due: only for a clone configured for issues
    /// ([`super::Issues::configured_repo`]). Cheap when nothing changed: run on thread
    /// switches and when a `gh` run ends (a list read).
    pub(crate) fn sync_issue_mentions(&mut self) {
        let folder = workspace::here().or_active_thread().folder();
        let repo = folder.as_deref().and_then(|f| self.issues.configured_repo(f));
        let offer = match (folder, repo) {
            (Some(folder), Some(repo)) => {
                self.issues.want_list(&repo, "OPEN", false);
                let key = (repo, "OPEN".to_owned());
                let read_at = self.issues.lists.get(&key).map_or(0, |l| l.read_at);
                Some((folder, key.0, read_at))
            }
            _ => None,
        };
        if offer == self.issues.offered {
            return;
        }
        let source = match &offer {
            Some((folder, repo, _)) => mentions::source(
                repo,
                folder,
                self.issues.lists.get(&(repo.clone(), "OPEN".to_owned())),
                &self.issues.claims,
            ),
            None => mentions::none(),
        };
        host::set_mentionables(&source);
        self.issues.offered = offer;
    }

    /// `open-issue <n>`: show issue `n` in the Issues pane (a mention's chip
    /// was clicked). `n` may be an old tracker id (`T-k3f9`) of the
    /// repository those became issues in.
    pub(crate) fn open_issue_call(&mut self, args: &[String]) -> Result<String, String> {
        let (token, linked) = match args {
            [token] => (token, None),
            [token, repo] => (token, Some(Repo::parse(repo).ok_or("Invalid repository.")?)),
            _ => return Err("Usage: open-issue <number> [owner/repo]".into()),
        };
        let repo = self.issues.offered.as_ref().map(|(_, r, _)| r.clone());
        let n = mentions::token_issue(token, repo.as_ref())
            .ok_or_else(|| format!("“{token}” isn't an issue of this repository."))?;
        let reference = reference();
        let shown: Vec<u64> =
            host::views().into_iter().filter(|v| v.reference == reference).map(|v| v.id).collect();
        host::open(&reference, Placement::Auto);
        if shown.is_empty() {
            self.issues.pending_open = Some((n, host::now(), linked.clone()));
        }
        for id in shown {
            open_link(self.issues.views.entry(id).or_default(), n, linked.clone());
        }
        host::request_render();
        Ok(format!("Showing #{n} in the Issues pane."))
    }

    /// The repository a view showed when it last drew, if it's known.
    fn issues_repo_of(&self, view: u64) -> Option<Repo> {
        let ui = self.issues.views.get(&view)?;
        if let Some(repo) = &ui.linked_repo {
            return Some(repo.clone());
        }
        let folder = ui.folder.as_ref()?;
        self.repo_probes.get(folder)?.repo().and_then(Repo::parse)
    }

    /// An action from an Issues view (or the switch in the pull requests
    /// list). Returns false if it isn't one.
    pub(crate) fn issues_action(&mut self, view: u64, verb: &str, arg: &str) -> bool {
        match verb {
            "show-issues" => {
                self.swap(view, &crate::reference_of(view), &reference());
                return true;
            }
            "show-prs" => {
                self.swap(view, &reference(), &Ref::new(ID, crate::LIST).as_string());
                return true;
            }
            _ if !verb.starts_with("iss-") => return false,
            _ => {}
        }
        let repo = self.issues_repo_of(view);
        let ui = self.issues.views.entry(view).or_default();
        match verb {
            "iss-filter" => {
                if let Some(f) = Filter::parse(arg) {
                    ui.filter = f;
                    ui.selected = 0;
                }
            }
            "iss-labels" => ui.picking_label = !ui.picking_label,
            "iss-labels-close" => ui.picking_label = false,
            "iss-label" => {
                ui.label = (!arg.is_empty()).then(|| arg.to_owned());
                ui.picking_label = false;
                ui.selected = 0;
            }
            "iss-pick" => {
                if let Ok(ix) = arg.parse::<usize>() {
                    ui.selected = ix;
                    self.issues_open_selected(view);
                }
            }
            "iss-open" => {
                if let Ok(n) = arg.parse::<u64>() {
                    if let Some(prev) = ui.open.replace(n) {
                        ui.trail.push(prev);
                    }
                    host::scroll_to_child(&format!("issue-detail-{view}"), 0);
                }
            }
            "iss-back" => {
                if ui.open.is_some() {
                    ui.open = ui.trail.pop();
                    if ui.open.is_none() {
                        ui.linked_repo = None;
                    }
                }
            }
            "iss-refresh" => {
                let (filter, open) = (ui.filter, ui.open);
                if let Some(repo) = &repo {
                    self.issues.want_list(repo, filter.state(), true);
                    if let Some(n) = open {
                        self.issues.want_issue(repo, n, true);
                    }
                }
            }
            "iss-web" => {
                if let Some(repo) = &repo {
                    let url = match ui.open {
                        Some(n) => format!("https://github.com/{repo}/issues/{n}"),
                        None => format!("https://github.com/{repo}/issues"),
                    };
                    host::open_url(&url);
                }
            }
            _ => {}
        }
        self.sync_list_keys();
        host::request_render();
        true
    }

    /// Open the issue highlighted in a view's list.
    fn issues_open_selected(&mut self, view: u64) {
        let Some(repo) = self.issues_repo_of(view) else { return };
        let issues = &self.issues;
        let Some(ui) = issues.views.get(&view) else { return };
        let listing = issues.lists.get(&(repo.clone(), ui.filter.state().to_owned()));
        let list = view::visible(listing, ui, &repo, &issues.claims);
        let picked = list.get(ui.selected.min(list.len().saturating_sub(1)));
        let Some(n) = picked.map(|(_, i)| i.number) else { return };
        if let Some(ui) = self.issues.views.get_mut(&view) {
            ui.open = Some(n);
            ui.trail.clear();
        }
    }

    /// Move a view's highlight by `by`, keeping it in view.
    fn issues_step(&mut self, view: u64, by: isize) {
        let Some(repo) = self.issues_repo_of(view) else { return };
        let issues = &self.issues;
        let Some(ui) = issues.views.get(&view) else { return };
        let listing = issues.lists.get(&(repo.clone(), ui.filter.state().to_owned()));
        let len = view::visible(listing, ui, &repo, &issues.claims).len();
        if len == 0 {
            return;
        }
        if let Some(ui) = self.issues.views.get_mut(&view) {
            ui.selected = ui.selected.min(len - 1).saturating_add_signed(by).min(len - 1);
            host::scroll_to_child(
                &view::rows_id(view),
                u32::try_from(ui.selected).unwrap_or(u32::MAX),
            );
        }
        host::request_render();
    }

    /// A key (by its name in [`crate::KEYS`]) while an Issues view has the keyboard.
    pub(crate) fn issues_key(&mut self, view: u64, name: &str) {
        let open = self.issues.views.get(&view).and_then(|u| u.open).is_some();
        match name {
            "list-down" | "next-file" if !open => self.issues_step(view, 1),
            "list-up" | "prev-file" if !open => self.issues_step(view, -1),
            "show-file" if !open => {
                self.issues_open_selected(view);
                host::request_render();
            }
            "list-back" | "back" => {
                self.issues_action(view, "iss-back", "");
            }
            "refresh" => {
                self.issues_action(view, "iss-refresh", "");
            }
            "web" => {
                self.issues_action(view, "iss-web", "");
            }
            "next-tab" | "prev-tab" if !open => {
                let by = if name == "next-tab" { 1 } else { -1 };
                let f = self.issues.views.get(&view).map(|u| u.filter).unwrap_or_default().step(by);
                self.issues_action(view, "iss-filter", f.name());
            }
            "summary" | "timeline" | "code" if !open => {
                let f = match name {
                    "summary" => Filter::Open,
                    "timeline" => Filter::Ready,
                    _ => Filter::Closed,
                };
                self.issues_action(view, "iss-filter", f.name());
            }
            "other" => {
                self.issues_action(view, "show-prs", "");
            }
            _ => {}
        }
    }

    /// Whether `view` is an Issues view with an issue open (Esc goes back).
    pub(crate) fn issues_back(&self, view: u64) -> bool {
        self.issues.views.get(&view).is_some_and(|u| u.open.is_some())
    }
}

impl Prs {
    /// A row of an Issues view's list (`render_item`), or `None` if `list`
    /// isn't one of theirs.
    pub(crate) fn render_issue_row(&mut self, list: &str, key: &str) -> Option<El> {
        let (view, phone) = if let Some(v) = list.strip_prefix(view::ROWS) {
            (v, false)
        } else {
            (list.strip_prefix(view::PHONE_ROWS)?, true)
        };
        let view: u64 = view.parse().ok()?;
        let (ix, li, n, picked) = view::parse_row_key(key)?;
        let repo = self.issues_repo_of(view)?;
        let issues = &self.issues;
        let ui = issues.views.get(&view)?;
        let listing = issues.lists.get(&(repo.clone(), ui.filter.state().to_owned()))?;
        let issue = listing.issues.get(li).filter(|i| i.number == n)?;
        let claims = &issues.claims;
        let claim = claims.get(&repo.issue_key(n));
        // A claimed row names its thread by title, read on its own.
        let title = |id: &str| -> Option<String> {
            host::thread(id).and_then(|t| t.title).filter(|t| !t.is_empty())
        };
        Some(if phone {
            super::phone::row(&repo, issue, claims, &title)
        } else {
            let ready = super::ready::is_ready(issue, &repo, claims);
            view::row(ix, issue, picked, claim, ready, &title)
        })
    }
}

#[test]
fn phone_links_name_the_repository_and_issue() {
    let (repo, n) = linked_issue(r#"{"repo":"example-org/example-app","issue":7}"#).unwrap();
    assert_eq!(repo.to_string(), "example-org/example-app");
    assert_eq!(n, 7);
    assert!(linked_issue(r#"{"issue":7}"#).is_none());
}
