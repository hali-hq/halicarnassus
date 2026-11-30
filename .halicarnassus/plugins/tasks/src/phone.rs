//! Read-only touch layout for the Tasks panel on phones and tablets
//! (`FormFactor::Phone | FormFactor::Tablet`).
//!
//! Editing (inputs, menus, creating/commenting/mutating issues) is left to
//! T-egkd. Every interactive control here uses plain click actions
//! (`open:<id>`, `back`, `sort:<key>`, `toggle-closed`, `more-closed`,
//! `more-open`) with ≥ 44 px touch targets and no `text_input`, `overlay`,
//! hover states, desktop tooltips, or keyboard hints.

use hal_sdk::*;

use crate::store::{Comment, Issue, Sort, Status};
use crate::{PaneUi, RepoData, cli, cycle, deps, status_dot, store, who};

/// Closed issues rendered per page on the phone, keeping trees well below
/// `proto::MAX_TREE_BYTES` (1 MiB) even in repos with hundreds of done tasks.
pub(crate) const CLOSED_PAGE: usize = 40;
/// Open issues rendered per page on the phone as a safety cap for huge repos.
pub(crate) const OPEN_PAGE: usize = 120;

/// Short sort pill label that fits comfortably on a 308 dp Fold cover screen.
pub(crate) fn sort_label(sort: Sort) -> &'static str {
    match sort {
        Sort::Priority => "Priority",
        Sort::Size => "Size",
        Sort::Created => "Newest",
        Sort::Updated => "Updated",
    }
}

/// Centered spinner shown while the project's first `.tasks/` scan is in flight.
pub(crate) fn loading_view() -> El {
    div().size_full().flex_col().items_center().justify_center().child(spinner())
}

/// Read-only empty or permission-blocked state for a phone/tablet view.
pub(crate) fn empty_view(has_place: bool, repo: Option<&RepoData>) -> El {
    let out = div().size_full().flex_col().gap(8.).p(20.);
    if let Some(blocked) = repo.and_then(|r| r.blocked.as_ref()) {
        return out
            .child(
                text("Tasks needs file access on your Mac to show issues.")
                    .text_size(16.)
                    .medium()
                    .text_color("text-muted"),
            )
            .child(text(blocked.clone()).text_size(14.).text_color("text-faint"));
    }
    if !has_place {
        return out.child(
            text("No project selected for this view.")
                .text_size(16.)
                .medium()
                .text_color("text-muted"),
        );
    }
    out.child(
        text("This project doesn't have a .tasks/ tracker yet.")
            .text_size(16.)
            .medium()
            .text_color("text-muted"),
    )
    .child(
        text("Issues live in .tasks/, one JSON file each.")
            .text_size(14.5)
            .text_color("text-faint"),
    )
}

/// Read-only grouped issue list for phone and tablet screens.
pub(crate) fn list_view(
    view_id: u64,
    pane: &PaneUi,
    repo: &RepoData,
    open_limit: usize,
    closed_limit: usize,
) -> El {
    let all_rows = pane.visible(repo);
    let open_count = repo.issues.iter().filter(|i| !repo.status_of(i).closed()).count();
    let closed_count = repo.issues.len().saturating_sub(open_count);
    let summary = if pane.show_closed && closed_count > 0 {
        format!("{open_count} open · {closed_count} closed")
    } else {
        format!("{open_count} open")
    };

    let next_sort = cycle(&Sort::ALL, pane.sort, true);
    let sort_pill =
        touch_pill("sliders", sort_label(pane.sort), false, format!("sort:{}", next_sort.key()));
    let done_pill = touch_pill(
        if pane.show_closed { "check" } else { "archive" },
        "Done",
        pane.show_closed,
        "toggle-closed".to_owned(),
    );

    let bar = div()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(8.)
        .px(16.)
        .py(6.)
        .border_b(1.)
        .border_color("border")
        .child(text(summary).text_size(15.).text_color("text-muted").truncate().flex_1().min_w_0())
        .child(
            div().flex_row().items_center().gap(8.).flex_none().child(sort_pill).child(done_pill),
        );

    let (open_rows, closed_rows): (Vec<&Issue>, Vec<&Issue>) =
        all_rows.into_iter().partition(|i| !repo.status_of(i).closed());
    let open_hidden = open_rows.len().saturating_sub(open_limit);
    let closed_hidden = closed_rows.len().saturating_sub(closed_limit);

    let mut body =
        div().id(format!("phone-rows:{view_id}")).flex_col().scroll_y().flex_1().min_h_0().pb(20.);

    body = append_grouped_rows(body, repo, &open_rows, open_limit);
    if open_hidden > 0 {
        body =
            body.child(load_more_row(format!("Show more open ({open_hidden} more)"), "more-open"));
    }
    body = append_grouped_rows(body, repo, &closed_rows, closed_limit);
    if closed_hidden > 0 {
        body = body.child(load_more_row(
            format!("Show more closed ({closed_hidden} more)"),
            "more-closed",
        ));
    }

    if open_rows.is_empty() && closed_rows.is_empty() {
        let mut empty = div().flex_col().gap(6.).p(24.);
        if repo.issues.is_empty() {
            empty = empty.child(
                text("No issues tracked in this project yet.")
                    .text_size(16.)
                    .text_color("text-muted"),
            );
        } else {
            empty =
                empty.child(text("No open issues.").text_size(16.).text_color("text-muted")).child(
                    text("Tap Done above to show completed issues.")
                        .text_size(14.5)
                        .text_color("text-faint"),
                );
        }
        body = body.child(empty);
    }

    for err in &repo.errors {
        body = body.child(text(err.clone()).text_size(13.5).text_color("warning").px(16.).py(6.));
    }

    div().flex_col().size_full().child(bar).child(body)
}

fn append_grouped_rows(mut body: El, repo: &RepoData, rows: &[&Issue], limit: usize) -> El {
    let mut last: Option<Status> = None;
    for issue in rows.iter().take(limit) {
        let status = repo.status_of(issue);
        if last != Some(status) {
            let count = rows.iter().filter(|i| repo.status_of(i) == status).count();
            body = body.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .px(16.)
                    .pt(16.)
                    .pb(6.)
                    .child(status_dot(status))
                    .child(text(status.title()).text_size(14.).semibold().text_color("text-muted"))
                    .child(text(count.to_string()).text_size(13.5).text_color("text-faint")),
            );
            last = Some(status);
        }
        body = body.child(issue_row(repo, issue, status));
    }
    body
}

fn load_more_row(label: String, action: &str) -> El {
    div()
        .flex_row()
        .items_center()
        .justify_center()
        .min_h(48.)
        .mx(16.)
        .my(10.)
        .px(12.)
        .rounded(8.)
        .bg("surface")
        .border_1()
        .border_color("border")
        .on_click(action)
        .child(text(label).text_size(15.).medium().text_color("accent"))
}

/// A compact visual pill centered inside a ≥ 44 px touch target.
fn touch_pill(icon_name: &str, label: &str, active: bool, action: String) -> El {
    let fg = if active { "accent" } else { "text-muted" };
    let bg = if active { "accent-soft" } else { "surface" };
    let border = if active { "accent" } else { "border" };
    div().flex_row().items_center().justify_center().min_h(44.).rounded(8.).on_click(action).child(
        div()
            .flex_row()
            .items_center()
            .gap(6.)
            .px(12.)
            .py(7.)
            .rounded(10.)
            .bg(bg)
            .border_1()
            .border_color(border)
            .child(icon(icon_name).size(15.).text_color(fg).flex_none())
            .child(text(label).text_size(14.5).medium().text_color(fg).flex_none()),
    )
}

/// Phone-local priority glyph without desktop hover tooltips (keeps wire trees slim).
fn phone_priority_icon(p: u8) -> El {
    let (label, color) = match p {
        1 => ("!!", "danger"),
        2 => ("▲", "warning"),
        3 => ("■", "text-muted"),
        4 => ("▼", "text-faint"),
        _ => ("·", "text-faint"),
    };
    text(label).text_size(14.).bold().text_color(color).w(16.).flex_none()
}

/// Phone-local size badge scaled to match the mobile thread list typography.
fn phone_size_badge(size: u8) -> El {
    text(store::size_title(size))
        .text_size(13.)
        .mono()
        .text_color("text-muted")
        .px(6.)
        .py(1.)
        .rounded(5.)
        .border_1()
        .border_color("border-strong")
        .flex_none()
}

/// Phone-local label chip scaled to match the mobile thread list typography.
fn phone_chip(label: &str) -> El {
    text(label.to_owned())
        .text_size(13.)
        .text_color("text-muted")
        .px(7.)
        .py(2.)
        .rounded(6.)
        .bg("surface")
        .border_1()
        .border_color("border")
        .flex_none()
}

/// One two-line issue row: wrapped title above, monospace ID and metadata below.
fn issue_row(repo: &RepoData, issue: &Issue, status: Status) -> El {
    let closed = status.closed();
    let title_el = text(issue.title.clone())
        .text_size(17.)
        .medium()
        .line_height(1.38)
        .flex_1()
        .min_w_0()
        .when(closed, |t| t.text_color("text-muted").strikethrough());

    let line1 = div()
        .flex_row()
        .items_start()
        .gap(10.)
        .child(div().pt(2.).flex_none().child(phone_priority_icon(issue.priority)))
        .child(title_el)
        .child(icon("chevron-right").size(17.).text_color("text-faint").pt(3.).flex_none());

    let mut meta =
        div().flex_row().flex_wrap().items_center().gap(6.).pl(26.).child(
            text(issue.id.clone()).text_size(14.).mono().text_color("text-faint").flex_none(),
        );

    if issue.size != 0 {
        meta = meta.child(phone_size_badge(issue.size));
    }
    for label in issue.labels.iter().take(3) {
        meta = meta.child(phone_chip(label));
    }
    if !closed
        && !issue.blocked_by.is_empty()
        && !deps::open_blockers(issue, &repo.issues).is_empty()
    {
        meta =
            meta.child(text("blocked").text_size(13.5).medium().text_color("warning").flex_none());
    }
    if let Some(claim) = repo.claims.get(&issue.id).filter(|_| !closed) {
        let color = if claim.finished { "success" } else { "accent" };
        meta = meta.child(icon("bot").size(15.).text_color(color).flex_none());
    }
    if !issue.comments.is_empty() {
        meta = meta.child(
            div()
                .flex_row()
                .items_center()
                .gap(4.)
                .flex_none()
                .child(icon("message").size(14.).text_color("text-faint"))
                .child(
                    text(issue.comments.len().to_string()).text_size(14.).text_color("text-faint"),
                ),
        );
    }

    div()
        .flex_col()
        .gap(6.)
        .px(16.)
        .py(12.)
        .min_h(64.)
        .border_b(1.)
        .border_color("border")
        .on_click(format!("open:{}", issue.id))
        .child(line1)
        .child(meta)
}

/// Read-only issue detail view with back navigation, metadata pills, tappable
/// dependency links, markdown description, and activity comments.
pub(crate) fn detail_view(view_id: u64, pane: &PaneUi, repo: &RepoData, id: &str) -> El {
    detail_view_with(view_id, pane, repo, id, cli::date, cli::date_time)
}

pub(crate) fn detail_view_with(
    view_id: u64,
    pane: &PaneUi,
    repo: &RepoData,
    id: &str,
    fmt_date: fn(u64) -> String,
    fmt_date_time: fn(u64) -> String,
) -> El {
    let header = detail_header(id);
    let Some(issue) = repo.issue(id) else {
        return div().flex_col().size_full().child(header).child(
            div().p(20.).child(
                text(format!("{id} is gone (deleted, or not on this branch)."))
                    .text_size(16.)
                    .text_color("text-muted"),
            ),
        );
    };

    let status = repo.status_of(issue);
    let tasks_dir = pane.shown().tasks();

    let mut body = div()
        .id(format!("phone-detail:{view_id}:{id}"))
        .flex_col()
        .gap(14.)
        .p(16.)
        .pb(28.)
        .scroll_y()
        .flex_1()
        .min_h_0()
        .child(sel_text(issue.title.clone()).text_size(20.).semibold().line_height(1.3))
        .child(phone_badges(issue, status))
        .child(
            text(format!(
                "Created {} · Updated {}",
                fmt_date(issue.created),
                fmt_date(issue.updated)
            ))
            .text_size(14.)
            .text_color("text-faint"),
        );

    if let Some(claim) = repo.claims.get(&issue.id).filter(|_| !status.closed()) {
        body = body.child(phone_claim_banner(claim));
    }

    body = phone_dependencies(repo, body, issue);

    if !issue.description.trim().is_empty() {
        body = body.child(div().pt(2.).child(markdown(issue.description.clone())));
    }

    if !issue.comments.is_empty() {
        body = body.child(
            text(format!("Activity ({})", issue.comments.len()))
                .text_size(14.)
                .semibold()
                .text_color("text-muted")
                .pt(6.),
        );
        for c in &issue.comments {
            body = body.child(phone_comment(c, &tasks_dir, fmt_date_time));
        }
    }

    div().flex_col().size_full().child(header).child(body)
}

fn detail_header(id: &str) -> El {
    let back_btn = div()
        .flex_row()
        .items_center()
        .gap(6.)
        .min_h(44.)
        .px(8.)
        .rounded(8.)
        .on_click("back")
        .child(icon("arrow-left").size(18.).text_color("accent").flex_none())
        .child(text("All issues").text_size(15.5).medium().text_color("accent").flex_none());

    div()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(8.)
        .px(10.)
        .min_h(52.)
        .border_b(1.)
        .border_color("border")
        .child(back_btn)
        .child(
            text(id.to_owned()).text_size(14.).mono().text_color("text-faint").pr(8.).flex_none(),
        )
}

fn phone_badges(issue: &Issue, status: Status) -> El {
    let mut badges = div()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(6.)
        .child(meta_pill(status_dot(status), status.title(), "text"))
        .child(meta_pill(
            phone_priority_icon(issue.priority),
            store::priority_title(issue.priority),
            "text-muted",
        ));
    if issue.size != 0 {
        badges = badges.child(
            text(format!("Size {}", store::size_title(issue.size)))
                .text_size(14.)
                .mono()
                .text_color("text-muted")
                .px(10.)
                .py(4.)
                .rounded_full()
                .bg("surface")
                .border_1()
                .border_color("border")
                .flex_none(),
        );
    }
    for label in &issue.labels {
        badges = badges.child(phone_chip(label));
    }
    badges
}

fn phone_claim_banner(claim: &store::Claim) -> El {
    let (summary, _) = crate::claim_summary(claim);
    let color = if claim.finished { "success" } else { "accent" };
    div()
        .flex_row()
        .items_center()
        .gap(8.)
        .p(12.)
        .rounded(8.)
        .bg("surface")
        .border_1()
        .border_color("border")
        .child(icon("bot").size(18.).text_color(color).flex_none())
        .child(text(summary).text_size(15.).line_height(1.38).flex_1().min_w_0())
}

fn meta_pill(leading: El, label: &str, text_color: &str) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(6.)
        .px(10.)
        .py(4.)
        .rounded_full()
        .bg("surface")
        .border_1()
        .border_color("border")
        .flex_none()
        .child(leading)
        .child(text(label).text_size(14.).medium().text_color(text_color).flex_none())
}

fn phone_dependencies(repo: &RepoData, mut body: El, issue: &Issue) -> El {
    let blocks = deps::blocks(&repo.issues, &issue.id);
    if !issue.blocked_by.is_empty() {
        let waiting = deps::open_blockers(issue, &repo.issues).len();
        let heading = if waiting == 0 || issue.status.closed() {
            "Blocked by".to_owned()
        } else {
            format!("Blocked by · {waiting} still open")
        };
        body = body.child(text(heading).text_size(14.).semibold().text_color("text-muted").pt(4.));
        for dep_id in &issue.blocked_by {
            body = body.child(phone_link_row(repo, dep_id));
        }
    }
    if !blocks.is_empty() {
        body = body.child(text("Blocks").text_size(14.).semibold().text_color("text-muted").pt(4.));
        for other in blocks {
            body = body.child(phone_link_row(repo, &other.id));
        }
    }
    body
}

fn phone_link_row(repo: &RepoData, id: &str) -> El {
    match repo.issue(id) {
        Some(other) => {
            let status = repo.status_of(other);
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .px(12.)
                .py(10.)
                .min_h(48.)
                .rounded(8.)
                .bg("surface")
                .border_1()
                .border_color("border")
                .on_click(format!("open:{id}"))
                .child(status_dot(status).flex_none())
                .child(
                    div()
                        .flex_col()
                        .gap(2.)
                        .flex_1()
                        .min_w_0()
                        .child(text(other.title.clone()).text_size(15.5).medium().line_height(1.35))
                        .child(
                            text(format!("{id} · {}", status.title()))
                                .text_size(13.5)
                                .mono()
                                .text_color("text-faint"),
                        ),
                )
                .child(icon("chevron-right").size(16.).text_color("text-faint").flex_none())
        }
        None => div()
            .flex_col()
            .gap(2.)
            .px(12.)
            .py(10.)
            .rounded(8.)
            .bg("surface")
            .border_1()
            .border_color("border")
            .child(text(id.to_owned()).text_size(13.5).mono().text_color("text-faint"))
            .child(
                text("Not in .tasks/ (deleted, or on another branch)")
                    .text_size(14.)
                    .text_color("warning"),
            ),
    }
}

fn phone_comment(c: &Comment, tasks_dir: &str, fmt_date_time: fn(u64) -> String) -> El {
    let (who, via) = who::label(c);
    let mut header = div()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(6.)
        .child(text(who).text_size(14.5).semibold());
    if let Some(via) = via {
        header = header.child(text(via).text_size(13.5).text_color("text-muted"));
    }
    header = header.child(text(fmt_date_time(c.at)).text_size(13.5).text_color("text-faint"));

    let mut out = div()
        .flex_col()
        .gap(8.)
        .p(12.)
        .rounded(8.)
        .bg("surface")
        .border_1()
        .border_color("border")
        .child(header);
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
                .child(image(path)),
        );
    }
    out
}
