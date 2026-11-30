//! Interactive touch layout for the Tasks panel on phones and tablets
//! (`FormFactor::Phone | FormFactor::Tablet`).
//!
//! Supports filtering, creating issues, editing title/description, posting
//! comments, changing status/priority/size via overlay menus, marking done,
//! claiming/unclaiming, and starting a thread (which opens on the phone).
//! Every interactive control keeps ≥ 44 px touch targets, uses phone theme
//! tokens, and omits repeated panel/project headers and desktop-only hints.

use hal_sdk::*;

use crate::store::{Comment, Issue, Sort, Status};
use crate::{PaneUi, RepoData, cli, deps, status_dot, store, who};

/// Closed issues rendered per page on the phone, keeping trees well below
/// `proto::MAX_TREE_BYTES` (1 MiB) even in repos with hundreds of done tasks.
pub(crate) const CLOSED_PAGE: usize = 40;
/// Open issues rendered per page on the phone as a safety cap for huge repos.
pub(crate) const OPEN_PAGE: usize = 120;

/// Which overlay menu (bottom sheet on phones, anchored popover on wide screens) is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PhonePicker {
    Sort,
    Status,
    Priority,
    Size,
}

pub(crate) fn phone_filter_id(view_id: u64) -> String {
    format!("phone-filter:{view_id}")
}

pub(crate) fn phone_new_title_id(view_id: u64) -> String {
    format!("phone-new-title:{view_id}")
}

pub(crate) fn phone_new_desc_id(view_id: u64) -> String {
    format!("phone-new-desc:{view_id}")
}

pub(crate) fn phone_comment_id(view_id: u64) -> String {
    format!("phone-comment:{view_id}")
}

pub(crate) fn phone_edit_title_id(view_id: u64) -> String {
    format!("phone-edit-title:{view_id}")
}

pub(crate) fn phone_edit_desc_id(view_id: u64) -> String {
    format!("phone-edit-desc:{view_id}")
}

/// Short sort pill label that fits comfortably on a 308–344 dp Fold cover screen.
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

/// Empty or permission-blocked state for a phone/tablet view.
pub(crate) fn empty_view(has_place: bool, repo: Option<&RepoData>, notice: Option<&str>) -> El {
    let mut out = div().size_full().flex_col().gap(10.).p(20.);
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
    out = out
        .child(
            text("This project doesn't have a .tasks/ tracker yet.")
                .text_size(16.)
                .medium()
                .text_color("text-muted"),
        )
        .child(
            text("Issues live in .tasks/, one JSON file each, committed with the code.")
                .text_size(14.5)
                .text_color("text-faint"),
        )
        .child(div().pt(6.).child(accent_button(
            "plus",
            "Start tracking tasks here",
            "init".to_owned(),
            true,
        )));
    if let Some(msg) = notice {
        out = out.child(notice_row(msg));
    }
    out
}

/// Dedicated one-handed "New issue" form view.
pub(crate) fn new_issue_view(view_id: u64, title_draft: &str, notice: Option<&str>) -> El {
    let back_btn = div()
        .flex_row()
        .items_center()
        .gap(6.)
        .min_h(44.)
        .px(8.)
        .rounded(ui::CONTROL_RADIUS)
        .on_click("new-cancel")
        .child(icon("arrow-left").size(18.).text_color("accent").flex_none())
        .child(text("Cancel").text_size(15.5).medium().text_color("accent").flex_none());

    let header = div()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(8.)
        .px(10.)
        .min_h(52.)
        .border_b(1.)
        .border_color("border")
        .child(back_btn)
        .child(text("New issue").text_size(15.5).semibold().text_color("text").pr(8.).flex_none());

    let can_submit = !title_draft.trim().is_empty();
    let mut body = div()
        .id(format!("phone-new:{view_id}"))
        .flex_col()
        .gap(14.)
        .p(16.)
        .pb(28.)
        .scroll_y()
        .flex_1()
        .min_h_0()
        .child(
            div()
                .flex_col()
                .gap(6.)
                .child(text("Title").text_size(13.5).semibold().text_color("text-muted"))
                .child(phone_input(phone_new_title_id(view_id), "Short, specific issue title", 1)),
        )
        .child(
            div()
                .flex_col()
                .gap(6.)
                .child(
                    text("Description (optional)")
                        .text_size(13.5)
                        .semibold()
                        .text_color("text-muted"),
                )
                .child(phone_input(
                    phone_new_desc_id(view_id),
                    "What, why, anything decided (markdown)…",
                    8,
                )),
        );
    if let Some(msg) = notice {
        body = body.child(notice_row(msg));
    }
    body = body.child(
        div()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(8.)
            .min_h(48.)
            .px(16.)
            .rounded(ui::CONTROL_RADIUS)
            .bg(if can_submit { "accent-soft" } else { "surface" })
            .border_1()
            .border_color(if can_submit { "accent" } else { "border" })
            .on_click("new-create")
            .child(
                icon("plus")
                    .size(16.)
                    .text_color(if can_submit { "accent" } else { "text-faint" })
                    .flex_none(),
            )
            .child(text("Create issue").text_size(15.5).semibold().text_color(if can_submit {
                "accent"
            } else {
                "text-faint"
            })),
    );

    div().flex_col().size_full().child(header).child(body)
}

/// Interactive grouped issue list for phone and tablet screens.
pub(crate) fn list_view(
    view_id: u64,
    pane: &PaneUi,
    repo: &RepoData,
    open_limit: usize,
    closed_limit: usize,
    picker: Option<PhonePicker>,
) -> El {
    let all_rows = pane.visible(repo);
    let (open_rows, closed_rows): (Vec<&Issue>, Vec<&Issue>) =
        all_rows.into_iter().partition(|i| !repo.status_of(i).closed());
    let open_hidden = open_rows.len().saturating_sub(open_limit);
    let closed_hidden = closed_rows.len().saturating_sub(closed_limit);

    let mut body =
        div().id(format!("phone-rows:{view_id}")).flex_col().scroll_y().flex_1().min_h_0().pb(20.);

    if let Some(msg) = pane.notice.as_deref() {
        body = body.child(div().px(14.).pt(10.).child(notice_row(msg)));
    }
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
        body = body.child(list_empty_state(pane, repo));
    }
    for err in &repo.errors {
        body = body.child(text(err.clone()).text_size(13.5).text_color("warning").px(16.).py(6.));
    }

    div()
        .flex_col()
        .size_full()
        .child(list_search_row(view_id, pane))
        .child(list_summary_bar(pane, repo, picker))
        .child(body)
}

fn list_search_row(view_id: u64, pane: &PaneUi) -> El {
    let mut row = div()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(14.)
        .pt(10.)
        .pb(4.)
        .child(phone_input(phone_filter_id(view_id), "Filter issues…", 1).flex_1().min_w_0());
    if !pane.filter.is_empty() {
        row = row.child(
            div()
                .flex_row()
                .items_center()
                .justify_center()
                .size(44.)
                .rounded(ui::CONTROL_RADIUS)
                .bg("surface")
                .border_1()
                .border_color("border")
                .flex_none()
                .on_click("clear-filter")
                .child(icon("x").size(16.).text_color("text-muted")),
        );
    }
    row.child(
        div()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(5.)
            .min_h(44.)
            .px(12.)
            .rounded(ui::CONTROL_RADIUS)
            .bg("accent-soft")
            .border_1()
            .border_color("accent")
            .flex_none()
            .on_click("new-open")
            .child(icon("plus").size(16.).text_color("accent").flex_none())
            .child(text("New").text_size(14.5).semibold().text_color("accent").flex_none()),
    )
}

fn list_summary_bar(pane: &PaneUi, repo: &RepoData, picker: Option<PhonePicker>) -> El {
    let open_count = repo.issues.iter().filter(|i| !repo.status_of(i).closed()).count();
    let closed_count = repo.issues.len().saturating_sub(open_count);
    let summary = if pane.show_closed && closed_count > 0 {
        format!("{open_count} open · {closed_count} closed")
    } else {
        format!("{open_count} open")
    };

    let sort_trigger = touch_chip(
        "sliders",
        &format!("{} ▾", sort_label(pane.sort)),
        picker == Some(PhonePicker::Sort),
        "picker:sort".to_owned(),
    );
    let mut sort_box = div().relative().flex_none().child(sort_trigger);
    if picker == Some(PhonePicker::Sort) {
        sort_box = sort_box.child(sort_overlay(pane.sort));
    }

    let done_pill = touch_chip(
        if pane.show_closed { "check" } else { "archive" },
        "Done",
        pane.show_closed,
        "toggle-closed".to_owned(),
    );

    div()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(8.)
        .px(14.)
        .pb(6.)
        .border_b(1.)
        .border_color("border")
        .child(text(summary).text_size(14.5).text_color("text-muted").truncate().flex_1().min_w_0())
        .child(div().flex_row().items_center().gap(8.).flex_none().child(sort_box).child(done_pill))
}

fn list_empty_state(pane: &PaneUi, repo: &RepoData) -> El {
    let empty = div().flex_col().gap(6.).p(24.);
    if !pane.filter.trim().is_empty() {
        empty.child(text("No matching issues.").text_size(16.).text_color("text-muted")).child(
            text("Try another search or tap × to clear the filter.")
                .text_size(14.5)
                .text_color("text-faint"),
        )
    } else if repo.issues.is_empty() {
        empty
            .child(
                text("No issues tracked in this project yet.")
                    .text_size(16.)
                    .text_color("text-muted"),
            )
            .child(
                text("Tap + New above to file the first issue.")
                    .text_size(14.5)
                    .text_color("text-faint"),
            )
    } else {
        empty.child(text("No open issues.").text_size(16.).text_color("text-muted")).child(
            text("Tap Done above to show completed issues.")
                .text_size(14.5)
                .text_color("text-faint"),
        )
    }
}

fn sort_overlay(current: Sort) -> El {
    let mut menu = overlay(OverlayAnchor::BelowRight)
        .on_click_outside("picker-close")
        .flex_col()
        .child(picker_heading("Sort by"));
    for sort in Sort::ALL {
        let active = sort == current;
        menu = menu.child(picker_row(
            None,
            sort.title(),
            None,
            active,
            format!("sort:{}", sort.key()),
        ));
    }
    menu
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
        .rounded(ui::CONTROL_RADIUS)
        .bg("surface")
        .border_1()
        .border_color("border")
        .on_click(action)
        .child(text(label).text_size(15.).medium().text_color("accent"))
}

fn phone_input(id: String, placeholder: &str, max_lines: u32) -> El {
    text_input(id, placeholder)
        .max_lines(max_lines)
        .min_h(44.)
        .px(12.)
        .py(10.)
        .rounded(ui::CONTROL_RADIUS)
        .bg("surface")
        .border_1()
        .border_color("border")
        .text_size(15.)
}

fn notice_row(msg: &str) -> El {
    div()
        .p(12.)
        .rounded(ui::CARD_RADIUS)
        .bg("danger-soft")
        .border_1()
        .border_color("danger")
        .child(text(msg.to_owned()).text_size(14.).text_color("danger").line_height(1.38))
}

/// A compact visual chip centered inside a ≥ 44 px touch target.
fn touch_chip(icon_name: &str, label: &str, active: bool, action: String) -> El {
    let fg = if active { "accent" } else { "text-muted" };
    let bg = if active { "accent-soft" } else { "surface" };
    let border = if active { "accent" } else { "border" };
    div()
        .flex_row()
        .items_center()
        .justify_center()
        .min_h(44.)
        .rounded(ui::CONTROL_RADIUS)
        .on_click(action)
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(6.)
                .px(11.)
                .py(7.)
                .rounded(ui::CONTROL_RADIUS)
                .bg(bg)
                .border_1()
                .border_color(border)
                .child(icon(icon_name).size(15.).text_color(fg).flex_none())
                .child(text(label).text_size(14.).medium().text_color(fg).flex_none()),
        )
}

fn accent_button(icon_name: &str, label: &str, action: String, primary: bool) -> El {
    let fg = if primary { "accent" } else { "text" };
    let bg = if primary { "accent-soft" } else { "surface" };
    let border = if primary { "accent" } else { "border" };
    div()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(7.)
        .min_h(44.)
        .px(14.)
        .rounded(ui::CONTROL_RADIUS)
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex_none()
        .on_click(action)
        .child(icon(icon_name).size(16.).text_color(fg).flex_none())
        .child(text(label).text_size(14.5).medium().text_color(fg).flex_none())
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
        .rounded(ui::BADGE_RADIUS)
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
        .rounded(ui::BADGE_RADIUS)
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

/// Date formatters injected into [`detail_view_with`] so unit tests avoid host clock/timezone calls.
pub(crate) struct DetailDates {
    pub(crate) date: fn(u64) -> String,
    pub(crate) date_time: fn(u64) -> String,
}

/// Interactive issue detail view with overlay pickers, edit mode, claim/done/start-thread
/// actions, tappable dependency links, markdown description, and comment composer.
pub(crate) fn detail_view(
    view_id: u64,
    pane: &PaneUi,
    repo: &RepoData,
    id: &str,
    picker: Option<PhonePicker>,
    can_claim_thread: bool,
) -> El {
    detail_view_with(
        view_id,
        pane,
        repo,
        id,
        picker,
        can_claim_thread,
        DetailDates { date: cli::date, date_time: cli::date_time },
    )
}

pub(crate) fn detail_view_with(
    view_id: u64,
    pane: &PaneUi,
    repo: &RepoData,
    id: &str,
    picker: Option<PhonePicker>,
    can_claim_thread: bool,
    dates: DetailDates,
) -> El {
    let exists = repo.issue(id).is_some();
    let header = detail_header(id, exists && !pane.editing);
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
        .min_h_0();

    body = if pane.editing {
        detail_edit_form(body, view_id)
    } else {
        body.child(sel_text(issue.title.clone()).text_size(20.).semibold().line_height(1.3))
    };
    body = body.child(phone_pickers(issue, status, picker));
    if !issue.labels.is_empty() {
        let mut labels = div().flex_row().flex_wrap().items_center().gap(6.);
        for label in &issue.labels {
            labels = labels.child(phone_chip(label));
        }
        body = body.child(labels);
    }
    body = body.child(
        text(format!(
            "Created {} · Updated {}",
            (dates.date)(issue.created),
            (dates.date)(issue.updated)
        ))
        .text_size(14.)
        .text_color("text-faint"),
    );
    if let Some(msg) = pane.notice.as_deref() {
        body = body.child(notice_row(msg));
    }
    body = body.child(detail_primary_actions(issue, status, repo, can_claim_thread));
    if let Some(claim) = repo.claims.get(&issue.id).filter(|_| !status.closed()) {
        body = body.child(phone_claim_banner(claim, &issue.id));
    }
    body = phone_dependencies(repo, body, issue);
    if !pane.editing && !issue.description.trim().is_empty() {
        body = body.child(div().pt(2.).child(markdown(issue.description.clone())));
    }
    body = detail_activity(body, view_id, pane, issue, &tasks_dir, dates.date_time);

    div().flex_col().size_full().child(header).child(body)
}

fn detail_edit_form(body: El, view_id: u64) -> El {
    body.child(
        div()
            .flex_col()
            .gap(6.)
            .child(text("Title").text_size(13.5).semibold().text_color("text-muted"))
            .child(phone_input(phone_edit_title_id(view_id), "Title", 2)),
    )
    .child(
        div()
            .flex_col()
            .gap(6.)
            .child(text("Description").text_size(13.5).semibold().text_color("text-muted"))
            .child(phone_input(phone_edit_desc_id(view_id), "Description (markdown)", 12)),
    )
    .child(
        div()
            .flex_row()
            .items_center()
            .gap(10.)
            .child(accent_button("check", "Save", "save".to_owned(), true))
            .child(accent_button("x", "Cancel", "cancel-edit".to_owned(), false)),
    )
}

fn detail_primary_actions(
    issue: &Issue,
    status: Status,
    repo: &RepoData,
    can_claim_thread: bool,
) -> El {
    let mut actions = div().flex_row().flex_wrap().items_center().gap(8.);
    if !status.closed() {
        actions = actions
            .child(accent_button("bot", "Start a thread", format!("start:{}", issue.id), true))
            .child(accent_button("check", "Mark done", format!("done:{}", issue.id), false));
        if can_claim_thread && !repo.claims.contains_key(&issue.id) {
            actions =
                actions.child(accent_button("user", "Claim", format!("claim:{}", issue.id), false));
        }
    } else {
        actions =
            actions.child(accent_button("rotate-ccw", "Reopen", "status:todo".to_owned(), false));
    }
    actions
}

fn detail_activity(
    mut body: El,
    view_id: u64,
    pane: &PaneUi,
    issue: &Issue,
    tasks_dir: &str,
    fmt_date_time: fn(u64) -> String,
) -> El {
    let activity_title = if issue.comments.is_empty() {
        "Activity".to_owned()
    } else {
        format!("Activity ({})", issue.comments.len())
    };
    body =
        body.child(text(activity_title).text_size(14.).semibold().text_color("text-muted").pt(6.));
    for c in &issue.comments {
        body = body.child(phone_comment(c, tasks_dir, fmt_date_time));
    }
    let can_post = !pane.comment.trim().is_empty();
    let comment_box = div()
        .flex_col()
        .gap(8.)
        .pt(4.)
        .child(phone_input(phone_comment_id(view_id), "Add a comment…", 6))
        .child(
            div().flex_row().justify_end().child(
                div()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .gap(6.)
                    .min_h(44.)
                    .px(16.)
                    .rounded(ui::CONTROL_RADIUS)
                    .bg(if can_post { "accent-soft" } else { "surface" })
                    .border_1()
                    .border_color(if can_post { "accent" } else { "border" })
                    .on_click(format!("comment:{}", issue.id))
                    .child(text("Comment").text_size(14.5).semibold().text_color(if can_post {
                        "accent"
                    } else {
                        "text-muted"
                    })),
            ),
        );
    body.child(comment_box)
}

fn detail_header(id: &str, show_edit: bool) -> El {
    let back_btn = div()
        .flex_row()
        .items_center()
        .gap(6.)
        .min_h(44.)
        .px(8.)
        .rounded(ui::CONTROL_RADIUS)
        .on_click("back")
        .child(icon("arrow-left").size(18.).text_color("accent").flex_none())
        .child(text("All issues").text_size(15.5).medium().text_color("accent").flex_none());

    let mut right = div()
        .flex_row()
        .items_center()
        .gap(6.)
        .flex_none()
        .child(text(id.to_owned()).text_size(14.).mono().text_color("text-faint").pr(4.));
    if show_edit {
        right = right.child(
            div()
                .flex_row()
                .items_center()
                .justify_center()
                .size(44.)
                .rounded(ui::CONTROL_RADIUS)
                .on_click("edit")
                .child(icon("pencil").size(18.).text_color("text-muted")),
        );
    }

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
        .child(right)
}

fn phone_pickers(issue: &Issue, status: Status, picker: Option<PhonePicker>) -> El {
    let mut status_box = div().relative().flex_none().child(picker_chip(
        status_dot(status),
        status.title(),
        "text",
        picker == Some(PhonePicker::Status),
        "picker:status",
    ));
    if picker == Some(PhonePicker::Status) {
        status_box = status_box.child(status_overlay(status));
    }

    let mut priority_box = div().relative().flex_none().child(picker_chip(
        phone_priority_icon(issue.priority),
        store::priority_title(issue.priority),
        "text-muted",
        picker == Some(PhonePicker::Priority),
        "picker:priority",
    ));
    if picker == Some(PhonePicker::Priority) {
        priority_box = priority_box.child(priority_overlay(issue.priority));
    }

    let size_label = if issue.size == 0 {
        "Size —".to_owned()
    } else {
        format!("Size {}", store::size_title(issue.size))
    };
    let mut size_box = div().relative().flex_none().child(picker_chip(
        icon("sliders").size(14.).text_color("text-muted").flex_none(),
        &size_label,
        "text-muted",
        picker == Some(PhonePicker::Size),
        "picker:size",
    ));
    if picker == Some(PhonePicker::Size) {
        size_box = size_box.child(size_overlay(issue.size));
    }

    div()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(8.)
        .child(status_box)
        .child(priority_box)
        .child(size_box)
}

fn picker_chip(leading: El, label: &str, text_color: &str, active: bool, action: &str) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(6.)
        .min_h(44.)
        .px(12.)
        .rounded(ui::CONTROL_RADIUS)
        .bg(if active { "accent-soft" } else { "surface" })
        .border_1()
        .border_color(if active { "accent" } else { "border" })
        .flex_none()
        .on_click(action)
        .child(leading)
        .child(
            text(label)
                .text_size(14.)
                .medium()
                .text_color(if active { "accent" } else { text_color })
                .flex_none(),
        )
        .child(text("▾").text_size(12.).text_color("text-faint").flex_none())
}

fn picker_heading(title: &str) -> El {
    text(title.to_owned()).text_size(13.).semibold().text_color("text-faint").px(12.).pt(6.).pb(4.)
}

fn picker_row(
    leading: Option<El>,
    title: &str,
    subtitle: Option<&str>,
    selected: bool,
    action: String,
) -> El {
    let mut row = div()
        .flex_row()
        .items_center()
        .gap(10.)
        .min_h(48.)
        .px(12.)
        .py(8.)
        .rounded(ui::MENU_ITEM_RADIUS)
        .when(selected, |d| d.bg("selection"))
        .on_click(action);
    if let Some(el) = leading {
        row = row.child(el);
    }
    let mut labels = div().flex_col().gap(1.).flex_1().min_w_0().child(
        text(title.to_owned()).text_size(15.5).when(selected, El::semibold).text_color("text"),
    );
    if let Some(sub) = subtitle {
        labels = labels.child(text(sub.to_owned()).text_size(13.).text_color("text-faint"));
    }
    row = row.child(labels);
    if selected {
        row = row.child(icon("check").size(18.).text_color("accent").flex_none());
    }
    row
}

fn status_overlay(current: Status) -> El {
    let mut menu = overlay(OverlayAnchor::BelowLeft)
        .on_click_outside("picker-close")
        .flex_col()
        .child(picker_heading("Status"));
    for s in Status::ALL {
        menu = menu.child(picker_row(
            Some(status_dot(s).flex_none()),
            s.title(),
            None,
            s == current,
            format!("status:{}", s.key()),
        ));
    }
    menu
}

fn priority_overlay(current: u8) -> El {
    let mut menu = overlay(OverlayAnchor::BelowLeft)
        .on_click_outside("picker-close")
        .flex_col()
        .child(picker_heading("Priority"));
    for p in [1u8, 2, 3, 4, 0] {
        menu = menu.child(picker_row(
            Some(phone_priority_icon(p)),
            store::priority_title(p),
            None,
            p == current,
            format!("priority:{p}"),
        ));
    }
    menu
}

fn size_overlay(current: u8) -> El {
    let mut menu = overlay(OverlayAnchor::BelowLeft)
        .on_click_outside("picker-close")
        .flex_col()
        .child(picker_heading("Size"));
    for z in store::SIZES.into_iter().chain([0]) {
        let title = if z == 0 { "None".to_owned() } else { store::size_title(z).to_owned() };
        let sub = if z == 0 { None } else { Some(store::size_name(z)) };
        menu = menu.child(picker_row(None, &title, sub, z == current, format!("size:{z}")));
    }
    menu
}

fn phone_claim_banner(claim: &store::Claim, issue_id: &str) -> El {
    let (summary, is_archived) = crate::claim_summary(claim);
    let color = if claim.finished { "success" } else { "accent" };
    let (open_label, open_action) = if is_archived {
        ("Restore & open", format!("restore-thread:{}", claim.thread))
    } else {
        ("Open thread", format!("thread:{}", claim.thread))
    };
    div()
        .flex_col()
        .gap(10.)
        .p(12.)
        .rounded(ui::MENU_RADIUS)
        .bg("surface")
        .border_1()
        .border_color("border")
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(icon("bot").size(18.).text_color(color).flex_none())
                .child(text(summary).text_size(14.5).line_height(1.38).flex_1().min_w_0()),
        )
        .child(
            div()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(8.)
                .child(accent_button("arrow-right", open_label, open_action, true))
                .child(accent_button("x", "Unclaim", format!("unclaim:{issue_id}"), false)),
        )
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
                .rounded(ui::CARD_RADIUS)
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
            .rounded(ui::CARD_RADIUS)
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
        .rounded(ui::CARD_RADIUS)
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
                .rounded(ui::MENU_ITEM_RADIUS)
                .overflow_hidden()
                .border_1()
                .border_color("border")
                .child(image(path)),
        );
    }
    out
}
