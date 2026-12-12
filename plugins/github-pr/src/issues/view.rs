//! The Issues pane on the Mac (`panel:hal.github-pr/issues`): the
//! workspace's repository's issues, filtered to open, ready or closed and
//! to a label, and one issue's detail (its labels, claim, blockers, what it
//! blocks, description and comments). A switch in its header, and in the
//! pull requests list's, swaps the pane between the two.
//!
//! What was read last stays on screen when a read fails, marked stale with
//! `gh`'s error (signed out, offline, rate-limited).

use hal_sdk::{ui, util::ago, *};

use super::claims::{Claim, Claims};
use super::model::{self, IN_PROGRESS, Issue, Link, Repo};
use super::{Listing, Shown, ready};

/// Which issues the list shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Filter {
    #[default]
    Open,
    Ready,
    Closed,
}

impl Filter {
    pub(crate) const ALL: [Filter; 3] = [Filter::Open, Filter::Ready, Filter::Closed];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Filter::Open => "open",
            Filter::Ready => "ready",
            Filter::Closed => "closed",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Filter::Open => "Open",
            Filter::Ready => "Ready",
            Filter::Closed => "Closed",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Filter> {
        Filter::ALL.into_iter().find(|f| f.name() == s)
    }

    /// The GitHub state its list reads.
    pub(crate) fn state(self) -> &'static str {
        if self == Filter::Closed { "CLOSED" } else { "OPEN" }
    }

    pub(crate) fn step(self, by: isize) -> Filter {
        let at = Filter::ALL.iter().position(|f| *f == self).unwrap_or(0);
        Filter::ALL[at.saturating_add_signed(by + 3) % 3]
    }
}

/// A view's state.
#[derive(Clone, Debug, Default)]
pub(crate) struct Ui {
    pub(crate) filter: Filter,
    pub(crate) label: Option<String>,
    pub(crate) selected: usize,
    /// The issue shown in full, if one is.
    pub(crate) open: Option<u64>,
    /// Issues opened before this one (from its blockers), to go back to.
    pub(crate) trail: Vec<u64>,
    pub(crate) picking_label: bool,
    /// The folder its repository came from when it last drew.
    pub(crate) folder: Option<String>,
    pub(crate) linked_repo: Option<Repo>,
}

/// The issues a view lists, in order.
/// The issues a view lists, in order, each with its index in the listing.
pub(crate) fn visible<'a>(
    listing: Option<&'a Listing>,
    ui: &Ui,
    repo: &Repo,
    claims: &Claims,
) -> Vec<(usize, &'a Issue)> {
    let Some(listing) = listing else { return Vec::new() };
    let keep = |i: &Issue| ui.label.as_deref().is_none_or(|l| i.has_label(l));
    let mut rows: Vec<(usize, &Issue)> =
        listing.issues.iter().enumerate().filter(|(_, i)| keep(i)).collect();
    if ui.filter == Filter::Ready {
        rows.retain(|(_, i)| ready::is_ready(i, repo, claims));
        rows.sort_by_key(|(_, i)| ready::order(i));
    }
    rows
}

/// The counts the filters show: Open's and Ready's from the open list (one
/// of them is `shown`, the rows on screen), nothing for Closed. A list cut
/// at its cap says `+`.
pub(crate) fn counts(
    listing: Option<&Listing>,
    ui: &Ui,
    repo: &Repo,
    claims: &Claims,
    shown: usize,
) -> [Option<String>; 3] {
    let Some(listing) = listing.filter(|l| l.fetched > 0) else { return [None, None, None] };
    let put = |n: usize| Some(if listing.complete { n.to_string() } else { format!("{n}+") });
    if ui.filter == Filter::Closed {
        return [None, None, put(shown)];
    }
    let other = listing
        .issues
        .iter()
        .filter(|i| ui.label.as_deref().is_none_or(|l| i.has_label(l)))
        .filter(|i| ui.filter == Filter::Ready || ready::is_ready(i, repo, claims))
        .count();
    let (open, ready) = if ui.filter == Filter::Ready { (other, shown) } else { (shown, other) };
    [put(open), put(ready), None]
}

/// The labels of a list, for the label filter, most used first.
pub(crate) fn labels_of(listing: Option<&Listing>) -> Vec<(String, usize)> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for l in listing.iter().flat_map(|l| &l.issues).flat_map(|i| &i.labels) {
        match counts.iter_mut().find(|(n, _)| n == l) {
            Some((_, c)) => *c += 1,
            None => counts.push((l.clone(), 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    counts
}

/// The list of a Mac view's rows (and of a phone view's, with
/// [`PHONE_ROWS`]): `render_item` finds the view's issues by it.
pub(crate) const ROWS: &str = "issue-rows:";
pub(crate) const PHONE_ROWS: &str = "issue-phone-rows:";

pub(crate) fn rows_id(view: u64) -> String {
    format!("{ROWS}{view}")
}

/// The switch between a pane's pull requests and its issues, in both headers.
pub(crate) fn switch(issues: bool) -> El {
    let seg = |label: &str, on: bool, action: &str| {
        div()
            .px(10.)
            .py(3.)
            .rounded(6.)
            .text_sm()
            .nowrap()
            .border_1()
            .border_color("surface")
            .when(on, |d| {
                d.bg("surface-raised").border_color("border").text_color("text").semibold()
            })
            .when(!on, |d| {
                d.text_color("text-muted").hover(|s| s.text_color("text")).on_click(action)
            })
            .child(label.to_owned())
    };
    div()
        .flex_none()
        .flex_row()
        .gap(2.)
        .p(2.)
        .rounded(8.)
        .bg("surface")
        .child(seg("Pull requests", !issues, "show-prs"))
        .child(seg("Issues", issues, "show-issues"))
}

/// What the pane draws from.
pub(crate) struct Model<'a> {
    pub(crate) view: u64,
    pub(crate) ui: &'a Ui,
    /// The repository, or why there's none yet.
    pub(crate) repo: Result<&'a Repo, &'a str>,
    pub(crate) listing: Option<&'a Listing>,
    pub(crate) shown: Option<&'a Shown>,
    pub(crate) claims: &'a Claims,
    /// What [`visible`] gives for the view, and the filters' [`counts`].
    pub(crate) rows: &'a [(usize, &'a Issue)],
    pub(crate) counts: &'a [Option<String>; 3],
    pub(crate) thread_title: &'a dyn Fn(&str) -> Option<String>,
    pub(crate) hints: String,
}

pub(crate) fn draw(m: &Model<'_>) -> El {
    let reading = m.listing.is_some_and(|l| l.reading) || m.shown.is_some_and(|s| s.reading);
    let repo_label = match m.repo {
        Ok(r) => r.to_string(),
        Err(why) => why.to_owned(),
    };
    let head = div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(8.)
        .child(switch(true))
        .child(div().flex_1().min_w(0.))
        .child(
            div()
                .min_w_0()
                .flex_row()
                .items_center()
                .gap(6.)
                .text_sm()
                .text_color("text-muted")
                .child(icon("folder").size(13.).flex_none())
                .child(div().min_w_0().truncate().child(repo_label)),
        )
        .child(if reading {
            div().flex_none().size(24.).flex_row().items_center().justify_center().child(spinner())
        } else {
            icon_button("refresh").flex_none().tooltip("Refresh (r)").on_click("iss-refresh")
        });
    let Ok(repo) = m.repo else {
        return frame(
            head,
            None,
            super::super::view::message(
                "No GitHub repository here.",
                Some(
                    "The Issues pane shows the issues of the workspace's repository: open a thread or project in a GitHub checkout.",
                ),
            ),
            &m.hints,
        );
    };
    let body = match m.ui.open {
        Some(n) => detail(m, repo, n),
        None => list(m, repo),
    };
    let filters = m.ui.open.is_none().then(|| filters(m));
    frame(head, filters, body, &m.hints)
}

fn frame(head: El, filters: Option<El>, body: El, hints: &str) -> El {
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
                .when_some(filters, El::child),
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
                .child(hints.to_owned()),
        )
}

fn filters(m: &Model<'_>) -> El {
    let count = |f: Filter| -> Option<&String> {
        m.counts[Filter::ALL.iter().position(|x| *x == f).unwrap_or(2)].as_ref()
    };
    let tabs = div().flex_none().flex_row().gap(2.).p(2.).rounded(8.).bg("surface").children(
        Filter::ALL.iter().map(|f| {
            let on = *f == m.ui.filter;
            let label = match count(*f) {
                Some(n) => format!("{} {n}", f.label()),
                None => f.label().to_owned(),
            };
            div()
                .px(10.)
                .py(4.)
                .rounded(6.)
                .text_sm()
                .nowrap()
                .border_1()
                .border_color("surface")
                .when(on, |d| {
                    d.bg("surface-raised").border_color("border").text_color("text").medium()
                })
                .when(!on, |d| d.text_color("text-muted").hover(|s| s.text_color("text")))
                .on_click(format!("iss-filter:{}", f.name()))
                .child(label)
        }),
    );
    let label = m.ui.label.as_deref().unwrap_or("Any label");
    let trigger = ui::menu_trigger(label.to_owned())
        .open(m.ui.picking_label)
        .tooltip("Show only issues with a label")
        .on_click("iss-labels");
    let trigger = if m.ui.label.is_some() { trigger.color("accent") } else { trigger };
    let mut picker = div().flex_none().min_w_0().max_w(180.).child(trigger.into_el());
    if m.ui.picking_label {
        let labels = labels_of(m.listing);
        let mut menu = ui::menu_frame(OverlayAnchor::BelowRight, "iss-labels-close")
            .id(format!("issue-labels-{}", m.view))
            .w(240.)
            .max_h(240.)
            .scroll_y()
            .child(
                ui::menu_item("Any label")
                    .selected(m.ui.label.is_none())
                    .on_click("iss-label:")
                    .into_el(),
            );
        if !labels.is_empty() {
            menu = menu.child(ui::menu_separator());
        }
        menu = menu.children(labels.into_iter().map(|(name, n)| {
            ui::menu_item(name.clone())
                .hint(n.to_string())
                .selected(m.ui.label.as_deref() == Some(name.as_str()))
                .on_click(format!("iss-label:{name}"))
                .into_el()
        }));
        picker = picker.child(menu);
    }
    div()
        .flex_none()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(8.)
        .child(tabs)
        .child(div().flex_1())
        .child(picker)
}

/// A banner over data read before a read that failed.
fn stale(error: &str, fetched: u64) -> El {
    let when =
        if fetched > 0 { format!(" (from {})", ago(fetched, host::now())) } else { String::new() };
    div()
        .flex_none()
        .flex_row()
        .items_start()
        .gap(8.)
        .mx(16.)
        .my(8.)
        .px(10.)
        .py(7.)
        .rounded(8.)
        .bg("warning-soft")
        .child(icon("alert").size(13.).text_color("warning").flex_none().mt(1.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_col()
                .gap(2.)
                .child(text(format!("Showing what was read before{when}.")).text_xs().semibold())
                .child(sel_text(error.to_owned()).text_xs().text_color("text-muted")),
        )
}

fn list(m: &Model<'_>, repo: &Repo) -> El {
    let Some(listing) = m.listing.filter(|l| l.fetched > 0 || !l.issues.is_empty()) else {
        return super::super::view::message("Reading the issues…", None);
    };
    if listing.issues.is_empty()
        && let Some(error) = &listing.error
    {
        return super::super::view::message("Couldn't read the issues.", Some(error));
    }
    let issues = m.rows;
    let banner = listing.error.as_deref().map(|e| stale(e, listing.read_at));
    if issues.is_empty() {
        let what = match (m.ui.filter, &m.ui.label) {
            (Filter::Ready, Some(l)) => format!("Nothing labelled “{l}” is ready."),
            (Filter::Ready, None) => {
                "Nothing is ready: every open issue is claimed, blocked or in the backlog."
                    .to_owned()
            }
            (f, Some(l)) => format!("No {} issues labelled “{l}”.", f.label().to_lowercase()),
            (f, None) => format!("No {} issues in {repo}.", f.label().to_lowercase()),
        };
        return div()
            .flex_col()
            .when_some(banner, El::child)
            .child(super::super::view::message(&what, None));
    }
    let more = (!listing.complete && listing.total > listing.issues.len() as u64).then(|| {
        text(format!("The {} most recently updated of {}.", listing.issues.len(), listing.total))
            .text_xs()
            .text_color("text-faint")
            .px(16.)
            .py(8.)
    });
    let selected = m.ui.selected.min(issues.len() - 1);
    let keys = issues
        .iter()
        .enumerate()
        .map(|(ix, (li, i))| {
            let claim = m.claims.get(&repo.issue_key(i.number));
            row_key(ix, *li, i, ix == selected, claim, listing.fetched)
        })
        .collect();
    div()
        .flex_1()
        .min_h_0()
        .flex_col()
        .when_some(banner, El::child)
        .child(div().flex_1().min_h_0().py(4.).child(hal_sdk::list(rows_id(m.view), keys, false)))
        .when_some(more, El::child)
}

/// A list row's key: everything it draws from, so a row draws again only
/// when one of them changed (`ago` times move on each read), and where its
/// issue is in the listing (`li`), so drawing it needs no search.
pub(crate) fn row_key(
    ix: usize,
    li: usize,
    issue: &Issue,
    picked: bool,
    claim: Option<&Claim>,
    fetched: u64,
) -> String {
    let claim = claim.map_or_else(String::new, |c| {
        format!("{}{}", c.thread, if c.finished.is_some() { "+" } else { "" })
    });
    let n = issue.number;
    format!("{ix}|{li}|{n}|{}|{}|{fetched}|{claim}", u8::from(picked), issue.updated)
}

/// A row's place in the list, its issue's index in the listing, the issue's
/// number and whether it's picked, from [`row_key`].
pub(crate) fn parse_row_key(key: &str) -> Option<(usize, usize, u64, bool)> {
    let mut parts = key.split('|');
    let ix = parts.next()?.parse().ok()?;
    let li = parts.next()?.parse().ok()?;
    let n = parts.next()?.parse().ok()?;
    let picked = parts.next()? == "1";
    Some((ix, li, n, picked))
}

/// Glyph and color for an issue's state.
pub(crate) fn state_look(issue: &Issue, ready: bool) -> (&'static str, &'static str) {
    match (issue.open, issue.reason.as_str()) {
        (false, "NOT_PLANNED") => ("circle-x", "text-faint"),
        (false, _) => ("circle-check", "series-5"),
        (true, _) if issue.has_label(IN_PROGRESS) => ("circle-half", "warning"),
        (true, _) if ready => ("circle", "success"),
        (true, _) => ("circle-dashed", "text-muted"),
    }
}

/// Words for a claim.
pub(crate) fn claim_text(
    claim: Option<&Claim>,
    issue: &Issue,
    title: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    match claim {
        Some(c) => {
            let who = title(&c.thread).unwrap_or_else(|| {
                format!("thread {}", c.thread.chars().take(8).collect::<String>())
            });
            Some(match &c.finished {
                Some(f) => format!("Finished on {} by {who}", f.branch),
                None => format!("Claimed by {who}"),
            })
        }
        None if issue.has_label(IN_PROGRESS) => {
            Some("In progress (not claimed on this device)".into())
        }
        None => None,
    }
}

/// Priority, size and backlog, as words.
pub(crate) fn fields(issue: &Issue) -> Vec<String> {
    let mut out = Vec::new();
    if issue.priority() > 0 {
        out.push(model::priority_name(issue.priority()).to_owned());
    }
    if let Some(s) = issue.size() {
        out.push(format!("size {s}"));
    }
    if issue.backlog() {
        out.push("backlog".into());
    }
    out
}

fn label_chip(name: &str) -> El {
    ui::badge(name.to_owned()).into_el()
}

pub(crate) fn row(
    ix: usize,
    issue: &Issue,
    picked: bool,
    claim: Option<&Claim>,
    ready: bool,
    title: &dyn Fn(&str) -> Option<String>,
) -> El {
    let (glyph, color) = state_look(issue, ready);
    let mut meta = vec![format!("#{}", issue.number)];
    meta.extend(fields(issue));
    meta.push(format!("updated {}", ago(issue.updated, host::now())));
    let blocked = issue.open && issue.open_blockers() > 0;
    let claim = claim_text(claim, issue, title);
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
        .on_click(format!("iss-pick:{ix}"))
        .child(icon(glyph).size(14.).text_color(color).flex_none())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_col()
                .gap(2.)
                .child(text(issue.title.clone()).text_sm().truncate())
                .child(
                    // Blockers first, so a narrow pane never hides them; labels wrap.
                    div()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(6.)
                        .min_w_0()
                        .text_xs()
                        .child(div().flex_none().text_color("text-muted").child(meta.join("  ·  ")))
                        .when(blocked, |d| {
                            d.child(
                                ui::badge(format!("blocked by {}", issue.open_blockers()))
                                    .icon("stop")
                                    .color("danger")
                                    .into_el(),
                            )
                        })
                        .children(issue.plain_labels().take(4).map(label_chip)),
                ),
        )
        .when_some(claim, |d, c| {
            d.child(
                div()
                    .flex_none()
                    .max_w(160.)
                    .truncate()
                    .text_xs()
                    .text_color("warning")
                    .tooltip(c.clone())
                    .child(c),
            )
        })
}

fn link_row(l: &Link, repo: &Repo) -> El {
    let other = !l.repo.is_empty() && l.repo != repo.to_string();
    let label = if other {
        format!("{}#{} {}", l.repo, l.number, l.title)
    } else {
        format!("#{} {}", l.number, l.title)
    };
    let (glyph, color) =
        if l.open { ("circle-dashed", "text-muted") } else { ("circle-check", "series-5") };
    div()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(8.)
        .py(4.)
        .rounded(6.)
        .text_sm()
        .hover(|s| s.bg("surface-hover"))
        .on_click(if other {
            // Another repository's issue: on GitHub.
            format!("open-url:https://github.com/{}/issues/{}", l.repo, l.number)
        } else {
            format!("iss-open:{}", l.number)
        })
        .child(icon(glyph).size(13.).text_color(color).flex_none())
        .child(div().flex_1().min_w_0().truncate().child(label))
        .child(
            text(if l.open { "open" } else { "closed" })
                .text_xs()
                .text_color("text-faint")
                .flex_none(),
        )
}

fn section(title: &str) -> El {
    text(title.to_owned()).text_xs().semibold().text_color("text-faint").mt(14.).mb(4.)
}

fn detail(m: &Model<'_>, repo: &Repo, n: u64) -> El {
    let back = div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(6.)
        .px(16.)
        .py(8.)
        .border_b(1.)
        .border_color("border")
        .text_sm()
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(4.)
                .px(6.)
                .py(3.)
                .rounded(6.)
                .text_color("text-muted")
                .hover(|s| s.bg("surface-hover").text_color("text"))
                .ml(-6.)
                .tooltip("Back (Esc)")
                .on_click("iss-back")
                .child(icon("arrow-left").size(13.))
                .child(if m.ui.trail.is_empty() {
                    "Issues".to_owned()
                } else {
                    format!("#{}", m.ui.trail[m.ui.trail.len() - 1])
                }),
        )
        .child(div().flex_1())
        .child(
            icon_button("external-link")
                .tooltip("Open on GitHub (o)")
                .on_click(format!("open-url:https://github.com/{repo}/issues/{n}")),
        );
    let Some(shown) = m.shown.filter(|s| s.issue.is_some() || s.error.is_some() || s.fetched > 0)
    else {
        return div()
            .flex_1()
            .flex_col()
            .child(back)
            .child(super::super::view::message("Reading the issue…", None));
    };
    let Some(issue) = &shown.issue else {
        let err = shown.error.as_deref().unwrap_or("GitHub didn't answer.");
        return div()
            .flex_1()
            .flex_col()
            .child(back)
            .child(super::super::view::message("Couldn't read the issue.", Some(err)));
    };
    let banner = shown.error.as_deref().map(|e| stale(e, shown.read_at));
    let ready = ready::is_ready(issue, repo, m.claims);
    let (glyph, color) = state_look(issue, ready);
    let state = match (issue.open, issue.reason.as_str()) {
        (false, "NOT_PLANNED") => "Closed as not planned",
        (false, _) => "Closed",
        (true, _) if ready => "Open, ready",
        (true, _) => "Open",
    };
    let claim = claim_text(m.claims.get(&repo.issue_key(n)), issue, m.thread_title);
    let mut meta = vec![format!("#{n}"), state.to_owned()];
    meta.extend(fields(issue));
    meta.push(format!("by {} {}", issue.author, ago(issue.created, host::now())));
    let mut body = div()
        .id(format!("issue-detail-{}", m.view))
        .flex_1()
        .min_h_0()
        .scroll_y()
        .px(16.)
        .py(12.)
        .flex_col()
        .child(sel_text(issue.title.clone()).text_lg().semibold())
        .child(
            div()
                .mt(6.)
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(6.)
                .text_xs()
                .child(icon(glyph).size(13.).text_color(color))
                .child(text(meta.join("  ·  ")).text_color("text-muted"))
                .children(issue.plain_labels().map(label_chip)),
        )
        .when_some(claim, |d, c| {
            d.child(
                div()
                    .mt(8.)
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .text_sm()
                    .text_color("warning")
                    .child(icon("pin").size(13.))
                    .child(c),
            )
        });
    if !issue.blocked_by.is_empty() || issue.unread_blockers > 0 {
        body = body
            .child(section("BLOCKED BY"))
            .children(issue.blocked_by.iter().map(|l| link_row(l, repo)));
        if issue.unread_blockers > 0 {
            body = body.child(
                text(format!(
                    "{} more that can't be read (they count as open)",
                    issue.unread_blockers
                ))
                .text_xs()
                .text_color("text-faint")
                .px(8.),
            );
        }
    }
    if !issue.blocking.is_empty() {
        body = body
            .child(section("BLOCKS"))
            .children(issue.blocking.iter().map(|l| link_row(l, repo)));
    }
    let description = model::strip_markers(issue.body.as_deref().unwrap_or_default());
    let description = description.trim();
    body = body.child(section("DESCRIPTION")).child(if description.is_empty() {
        text("No description.").text_sm().text_color("text-faint")
    } else {
        web_markdown(description.to_owned())
    });
    if !issue.comments.is_empty() {
        body = body.child(section("HISTORY"));
        if issue.earlier_comments > 0 {
            body = body.child(
                text(format!("{} earlier comments are on GitHub.", issue.earlier_comments))
                    .text_xs()
                    .text_color("text-faint"),
            );
        }
        body = body.children(issue.comments.iter().map(|c| {
            div()
                .mt(8.)
                .p(10.)
                .rounded(8.)
                .bg("surface")
                .flex_col()
                .gap(4.)
                .child(
                    text(format!("{} · {}", c.author, ago(c.at, host::now())))
                        .text_xs()
                        .text_color("text-muted"),
                )
                .child(web_markdown(model::strip_markers(&c.body)))
        }));
    }
    div().flex_1().min_h_0().flex_col().child(back).when_some(banner, El::child).child(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_keys_round_trip_and_change_with_what_rows_draw() {
        let issue = Issue { number: 12, updated: 5, ..Issue::default() };
        let key = row_key(3, 7, &issue, true, None, 9);
        assert_eq!(parse_row_key(&key), Some((3, 7, 12, true)));
        let claim = Claim { thread: "t".into(), at: 1, finished: None };
        assert_ne!(row_key(3, 7, &issue, true, Some(&claim), 9), key);
        assert_ne!(row_key(3, 7, &issue, true, None, 10), key);
    }

    #[test]
    fn filters_step_round_the_end() {
        assert_eq!(Filter::Open.step(1), Filter::Ready);
        assert_eq!(Filter::Open.step(-1), Filter::Closed);
        assert_eq!(Filter::parse("ready"), Some(Filter::Ready));
    }

    #[test]
    fn labels_are_counted_most_used_first() {
        let issue = |labels: &[&str]| Issue {
            labels: labels.iter().map(|l| (*l).to_owned()).collect(),
            ..Issue::default()
        };
        let listing =
            Listing { issues: vec![issue(&["b", "a"]), issue(&["a"])], ..Listing::default() };
        assert_eq!(labels_of(Some(&listing)), [("a".to_owned(), 2), ("b".to_owned(), 1)]);
    }
}
