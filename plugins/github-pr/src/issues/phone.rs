//! The Issues panel on the phone (`phone-issues`, a tab in a project's hub):
//! the project's repository's issues, Open, Ready or Closed, narrowed to a
//! label, and a tap shows one (its claim, blockers, description and
//! history). Touch rules as the pull requests panel's: 44 px targets,
//! nothing on hover, text that wraps. Read-only: writes go through agents.

use hal_sdk::{ui, util::ago, *};

use super::claims::Claims;
use super::model::{self, Issue, Link, Repo};
use super::view::{Filter, PHONE_ROWS, Ui, claim_text, fields, labels_of, row_key, state_look};
use super::{Listing, Shown, ready};
use crate::phone::{back_row, banner, chip, icon_tap, loading, message, segments};

const PAD: f32 = 16.;
/// Labels offered as filters at most.
const LABELS: usize = 8;

pub(crate) struct Model<'a> {
    pub(crate) view: u64,
    pub(crate) ui: &'a Ui,
    pub(crate) repo: Result<&'a Repo, &'a str>,
    pub(crate) listing: Option<&'a Listing>,
    pub(crate) shown: Option<&'a Shown>,
    pub(crate) claims: &'a Claims,
    /// What [`visible`] gives for the view.
    pub(crate) rows: &'a [(usize, &'a Issue)],
    pub(crate) thread_title: &'a dyn Fn(&str) -> Option<String>,
}

fn stale(error: &str, fetched: u64) -> El {
    let when =
        if fetched > 0 { format!(" (read {})", ago(fetched, host::now())) } else { String::new() };
    div().px(12.).pt(12.).child(banner(
        "alert",
        "warning",
        "warning-soft",
        format!("Showing what was read before{when}. {error}"),
        None,
    ))
}

pub(crate) fn draw(m: &Model<'_>) -> El {
    let repo = match m.repo {
        Ok(r) => r,
        Err(why) => return message("No GitHub repository here.", Some(why)),
    };
    match m.ui.open {
        Some(n) => detail(m, repo, n),
        None => list(m, repo),
    }
}

fn list(m: &Model<'_>, repo: &Repo) -> El {
    let tabs: Vec<(String, String, bool)> = Filter::ALL
        .iter()
        .map(|f| (f.label().to_owned(), format!("iss-filter:{}", f.name()), *f == m.ui.filter))
        .collect();
    let reading = m.listing.is_some_and(|l| l.reading);
    // Plain labels only: priority, size and backlog show on each row already.
    let labels: Vec<String> = labels_of(m.listing)
        .into_iter()
        .map(|(name, _)| name)
        .filter(|l| model::label_field(l).is_none())
        .filter(|l| {
            !l.eq_ignore_ascii_case(model::BACKLOG) && !l.eq_ignore_ascii_case(model::IN_PROGRESS)
        })
        .take(LABELS)
        .collect();
    // One row that scrolls sideways, so the header never grows.
    let label_row = (!labels.is_empty()).then(|| {
        div().flex_row().gap(8.).scroll_x().pr(PAD).children(labels.into_iter().map(|name| {
            let on = m.ui.label.as_deref() == Some(name.as_str());
            let action = if on { "iss-label:".to_owned() } else { format!("iss-label:{name}") };
            div()
                .flex_none()
                .min_h(44.)
                .flex_row()
                .items_center()
                .justify_center()
                .px(14.)
                .rounded(ui::CONTROL_RADIUS)
                .border_1()
                .border_color(if on { "accent" } else { "border" })
                .bg(if on { "accent-soft" } else { "surface" })
                .on_click(action)
                .child(text(name).text_size(14.).nowrap().text_color(if on {
                    "text"
                } else {
                    "text-muted"
                }))
        }))
    });
    // As the PRs tab: the filters across, then the repository and refresh.
    let repo_row = div()
        .flex_row()
        .items_center()
        .gap(8.)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_row()
                .items_center()
                .gap(8.)
                .min_h(44.)
                .child(icon("folder").size(15.).text_color("text-faint").flex_none())
                .child(text(repo.to_string()).text_size(14.).medium().truncate().min_w_0()),
        )
        .child(if reading {
            div().size(44.).flex_row().items_center().justify_center().child(spinner())
        } else {
            icon_tap("refresh", "text-muted", "iss-refresh")
        });
    let head = div()
        .flex_none()
        .flex_col()
        .gap(4.)
        .pl(PAD)
        .pr(6.)
        .pt(10.)
        .pb(8.)
        .border_b(1.)
        .border_color("border")
        .child(div().pr(10.).child(segments(&tabs)))
        .child(repo_row)
        .when_some(label_row, El::child);
    let body = match m.listing.filter(|l| l.fetched > 0 || !l.issues.is_empty()) {
        None => loading("Asking GitHub…"),
        Some(l) if l.issues.is_empty() && l.error.is_some() => {
            message("Couldn't read the issues.", l.error.as_deref())
        }
        Some(l) => {
            let issues = m.rows;
            let stale = l.error.as_deref().map(|err| stale(err, l.read_at));
            if issues.is_empty() {
                let what = match (m.ui.filter, &m.ui.label) {
                    (Filter::Ready, Some(l)) => format!("Nothing labelled “{l}” is ready."),
                    (Filter::Ready, None) => {
                        "Nothing is ready: every open issue is claimed, blocked or in the backlog."
                            .to_owned()
                    }
                    (f, Some(l)) => {
                        format!("No {} issues labelled “{l}”.", f.label().to_lowercase())
                    }
                    (f, None) => format!("No {} issues.", f.label().to_lowercase()),
                };
                div().flex_col().when_some(stale, El::child).child(message(&what, None))
            } else {
                // Rows are drawn by `render_item` ([`row`]), only those in sight.
                let keys = issues
                    .iter()
                    .enumerate()
                    .map(|(ix, (li, i))| {
                        let claim = m.claims.get(&repo.issue_key(i.number));
                        row_key(ix, *li, i, false, claim, l.fetched)
                    })
                    .collect();
                let cap = (!l.complete && l.total > l.issues.len() as u64).then(|| {
                    text(format!(
                        "Showing the {} most recently updated of {}.",
                        l.issues.len(),
                        l.total
                    ))
                    .text_size(13.)
                    .text_color("text-faint")
                    .px(PAD)
                    .pt(8.)
                    .pb(4.)
                });
                div()
                    .flex_1()
                    .min_h_0()
                    .flex_col()
                    .when_some(stale, El::child)
                    // Above the rows: below them, the hub's floating tab bar covers it.
                    .when_some(cap, El::child)
                    .child(div().flex_1().min_h_0().child(hal_sdk::list(
                        rows_id(m.view),
                        keys,
                        false,
                    )))
            }
        }
    };
    div().size_full().flex_col().child(head).child(div().flex_1().min_h_0().flex_col().child(body))
}

/// The phone list's id (see [`super::view::PHONE_ROWS`]).
pub(crate) fn rows_id(view: u64) -> String {
    format!("{PHONE_ROWS}{view}")
}

/// One issue in the phone's list.
pub(crate) fn row(
    repo: &Repo,
    issue: &Issue,
    claims: &Claims,
    thread_title: &dyn Fn(&str) -> Option<String>,
) -> El {
    let ready = ready::is_ready(issue, repo, claims);
    let (glyph, color) = state_look(issue, ready);
    let mut meta = vec![format!("#{}", issue.number)];
    meta.extend(fields(issue));
    meta.push(ago(issue.updated, host::now()));
    let claim = claim_text(claims.get(&repo.issue_key(issue.number)), issue, thread_title);
    let blocked = issue.open && issue.open_blockers() > 0;
    div()
        .flex_row()
        .items_start()
        .gap(12.)
        .px(PAD)
        .py(12.)
        .min_h(56.)
        .border_b(1.)
        .border_color("border")
        .on_click(format!("iss-open:{}", issue.number))
        .child(icon(glyph).size(18.).text_color(color).flex_none().mt(1.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_col()
                .gap(4.)
                .child(text(issue.title.clone()).text_size(15.5).medium().line_height(1.3))
                .child(text(meta.join(" · ")).text_size(13.).text_color("text-muted"))
                .when(blocked, |d| {
                    d.child(
                        text(format!("Blocked by {}", issue.open_blockers()))
                            .text_size(13.)
                            .text_color("danger"),
                    )
                })
                .when_some(claim, |d, c| d.child(text(c).text_size(13.).text_color("warning"))),
        )
}

fn link_row(l: &Link, repo: &Repo) -> El {
    let (glyph, color) =
        if l.open { ("circle-dashed", "text-muted") } else { ("circle-check", "series-5") };
    let other = !l.repo.is_empty() && l.repo != repo.to_string();
    let (label, action) = if other {
        // Another repository's issue: on GitHub.
        (
            format!("{}#{} {}", l.repo, l.number, l.title),
            format!("open-url:https://github.com/{}/issues/{}", l.repo, l.number),
        )
    } else {
        (format!("#{} {}", l.number, l.title), format!("iss-open:{}", l.number))
    };
    div()
        .flex_row()
        .items_center()
        .gap(10.)
        .min_h(44.)
        .on_click(action)
        .child(icon(glyph).size(16.).text_color(color).flex_none())
        .child(text(label).text_size(14.5).flex_1().min_w_0().line_height(1.3))
        .child(
            text(if l.open { "open" } else { "closed" })
                .text_size(13.)
                .text_color("text-faint")
                .flex_none(),
        )
}

fn heading(title: &str) -> El {
    text(title.to_owned()).text_size(13.).semibold().text_color("text-faint").mt(18.).mb(6.)
}

fn detail(m: &Model<'_>, repo: &Repo, n: u64) -> El {
    let back_label = match m.ui.trail.last() {
        Some(prev) => format!("#{prev}"),
        None => "Issues".to_owned(),
    };
    let reading = m.shown.is_some_and(|s| s.reading);
    let tools = div()
        .flex_row()
        .items_center()
        .child(if reading {
            div().size(44.).flex_row().items_center().justify_center().child(spinner())
        } else {
            icon_tap("refresh", "text-muted", "iss-refresh")
        })
        .child(icon_tap(
            "external-link",
            "text-muted",
            &format!("open-url:https://github.com/{repo}/issues/{n}"),
        ));
    let back = back_row(&back_label, "iss-back", Some(tools));
    let Some(shown) = m.shown.filter(|s| s.issue.is_some() || s.fetched > 0) else {
        return div().size_full().flex_col().child(back).child(loading("Asking GitHub…"));
    };
    let Some(issue) = &shown.issue else {
        return div()
            .size_full()
            .flex_col()
            .child(back)
            .child(message("Couldn't read the issue.", shown.error.as_deref()));
    };
    let ready = ready::is_ready(issue, repo, m.claims);
    let (glyph, color) = state_look(issue, ready);
    let state = match (issue.open, issue.reason.as_str()) {
        (false, "NOT_PLANNED") => "Closed as not planned",
        (false, _) => "Closed",
        (true, _) if ready => "Open, ready",
        (true, _) => "Open",
    };
    let mut meta = vec![format!("#{n}"), state.to_owned()];
    meta.extend(fields(issue));
    let claim = claim_text(m.claims.get(&repo.issue_key(n)), issue, m.thread_title);
    let mut body = div()
        .flex_col()
        .px(PAD)
        .pt(14.)
        .child(sel_text(issue.title.clone()).text_size(19.).semibold().line_height(1.3))
        .child(
            div()
                .mt(8.)
                .flex_row()
                .items_start()
                .gap(6.)
                .child(icon(glyph).size(15.).text_color(color).flex_none().mt(2.))
                .child(
                    text(meta.join(" · "))
                        .text_size(14.)
                        .text_color("text-muted")
                        .flex_1()
                        .min_w_0(),
                ),
        )
        .child(
            text(format!("Opened by {} {}", issue.author, ago(issue.created, host::now())))
                .text_size(13.)
                .text_color("text-faint")
                .mt(4.),
        );
    let plain: Vec<&str> = issue.plain_labels().collect();
    if !plain.is_empty() {
        body = body.child(
            div()
                .mt(10.)
                .flex_row()
                .flex_wrap()
                .gap(6.)
                .children(plain.into_iter().map(|l| chip(l.to_owned()))),
        );
    }
    if let Some(c) = claim {
        body = body.child(
            div()
                .mt(10.)
                .flex_row()
                .items_center()
                .gap(6.)
                .child(icon("pin").size(14.).text_color("warning").flex_none())
                .child(text(c).text_size(14.).text_color("warning").flex_1().min_w_0()),
        );
    }
    if !issue.blocked_by.is_empty() || issue.unread_blockers > 0 {
        body = body
            .child(heading("Blocked by"))
            .children(issue.blocked_by.iter().map(|l| link_row(l, repo)));
        if issue.unread_blockers > 0 {
            body = body.child(
                text(format!(
                    "{} more that can't be read (they count as open)",
                    issue.unread_blockers
                ))
                .text_size(13.)
                .text_color("text-faint"),
            );
        }
    }
    if !issue.blocking.is_empty() {
        body = body
            .child(heading("Blocks"))
            .children(issue.blocking.iter().map(|l| link_row(l, repo)));
    }
    let description = model::strip_markers(issue.body.as_deref().unwrap_or_default());
    body = body.child(heading("Description")).child(if description.trim().is_empty() {
        text("No description.").text_size(14.).text_color("text-faint")
    } else {
        div().text_size(15.).child(web_markdown(description))
    });
    if !issue.comments.is_empty() {
        body = body.child(heading("History"));
        if issue.earlier_comments > 0 {
            body = body.child(
                text(format!("{} earlier comments are on GitHub.", issue.earlier_comments))
                    .text_size(13.)
                    .text_color("text-faint"),
            );
        }
        body = body.children(issue.comments.iter().map(|c| {
            div()
                .w_full()
                .mt(10.)
                .p(12.)
                .rounded(ui::CARD_RADIUS)
                .bg("surface")
                .flex_col()
                .gap(6.)
                .child(
                    text(format!("{} · {}", c.author, ago(c.at, host::now())))
                        .text_size(13.)
                        .text_color("text-muted"),
                )
                .child(div().text_size(15.).child(web_markdown(model::strip_markers(&c.body))))
        }));
    }
    let stale = shown.error.as_deref().map(|e| stale(e, shown.read_at));
    div().size_full().flex_col().child(back).child(
        div()
            .id(format!("phone-issue-{}", m.view))
            .flex_1()
            .min_h_0()
            .flex_col()
            .scroll_y()
            .pb(28.)
            .when_some(stale, El::child)
            .child(body),
    )
}
