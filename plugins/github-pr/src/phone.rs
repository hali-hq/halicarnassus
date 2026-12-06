//! Pull requests on the phone (`FormFactor::Phone | FormFactor::Tablet`).
//!
//! Two phone-only panels, drawn here rather than by the Mac's pane:
//!
//! - [`THREAD_PANEL`] (`phone-pr`), beside a conversation: the pull request
//!   linked to that thread (its branch's, one it opened, or one it mentions,
//!   as the conversation drawer finds them). One shows at once; several are
//!   listed first.
//! - [`PROJECT_PANEL`] (`prs`, "PRs"), a tab in the project's hub: Mine, To review
//!   and Open, searched in the project's repository (or all of GitHub), and a
//!   tap opens one. A link to a pull request tapped on the phone opens this
//!   panel with `props.link`, which shows that pull request at once.
//!
//! A pull request reads as on the Mac (its header, checks, Summary,
//! Timeline and Files tabs), with the touch rules of
//! `docs/design/phone-plugin-views-ui.md`: no repeated panel title, 44 px
//! targets, nothing on hover, lines that wrap rather than scroll sideways.
//! Approving, asking for changes and commenting work from the phone (when
//! the Mac lets the plugin run `gh`); merging and starting threads stay on
//! the Mac.
//!
//! Each phone view keeps its state under the slot `phone-<view id>` in the
//! plugin's [`hal_sdk::panes::Panes`], so the Mac's own panes and the
//! reading, listening and writing code are shared.

use hal_sdk::{
    interests::{self, Interest, Topic},
    *,
};

use crate::{
    Loaded, MutationKind, Overlay, Patch, PrState, PrUi, Prs, Tab,
    gh::{self, CheckState, Event, FileChange, Key, LineKind, Mergeable, Pr, ReviewKind, State},
    list::{Ask, FolderState, ListTab, ProbeRetry, ScopeMode, ScopeResolution, search_query},
    view::{self, verdict_look},
    when,
};

/// The thread panel: the conversation's pull request.
pub(crate) const THREAD_PANEL: &str = "phone-pr";
/// The project panel: the list, then a pull request.
pub(crate) const PROJECT_PANEL: &str = "prs";
/// Slot prefix of a phone view's state in `Panes`.
pub(crate) const SLOT_PREFIX: &str = "phone-";
/// List id prefix of a phone diff (its rows go through `render_item`).
pub(crate) const DIFF_LIST: &str = "pdiff:";
/// Files listed before "Show all".
const FILES_PAGE: usize = 200;
/// Timeline events drawn before "Show older".
const TIMELINE_PAGE: usize = 40;
/// Width from which a diff shows both line numbers.
const WIDE: f32 = 600.;
/// Width under which a diff's text is smaller (a Fold's cover screen).
const NARROW: f32 = 380.;
const PAD: f32 = 16.;
const RADIUS: f32 = ui::CONTROL_RADIUS;

pub(crate) fn is_phone(view: &ViewInfo) -> bool {
    matches!(view.form_factor, FormFactor::Phone | FormFactor::Tablet)
        && (view.surface == THREAD_PANEL || view.surface == PROJECT_PANEL)
}

pub(crate) fn slot_of(view: u64) -> String {
    format!("{SLOT_PREFIX}{view}")
}

/// What a phone view was asked to go back to from the pull request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Back {
    /// Nowhere: it's what the panel shows (one linked pull request, or a link).
    #[default]
    None,
    /// The project panel's list.
    List,
    /// The thread panel's linked pull requests.
    Linked,
}

/// A phone view's own state, beside its [`PrUi`] and list [`crate::list::Ask`].
#[derive(Default)]
pub(crate) struct PhoneUi {
    /// The pull request picked in the list or among the linked ones.
    pub picked: Option<String>,
    pub back: Back,
    /// The link (`props.link`) it was mounted for, once applied.
    pub link: Option<String>,
    /// The pull request drawn last, which taps and typing are about.
    pub current: Option<String>,
    /// The thread a thread panel shows.
    pub thread: Option<String>,
    /// The project folder a project panel lists for.
    pub project: Option<String>,
    /// The scope was set by hand (else it follows the project's repo).
    pub scope_set: bool,
    /// Every changed file is listed, past [`FILES_PAGE`].
    pub all_files: bool,
    /// Timeline events drawn.
    pub timeline_limit: usize,
    /// The list's repository picker is open.
    pub picking: bool,
    /// Every check is listed, past the first passed ones.
    pub all_checks: bool,
}

/// Input ids. They change after a comment or review is posted (`input_gen`),
/// which clears the phone's box: the phone keeps what was typed per id.
pub(crate) fn comment_input(pane_key: &str, ui: &PrUi) -> String {
    format!("phone-comment:{pane_key}:{}", ui.input_gen)
}

pub(crate) fn repo_input(pane_key: &str) -> String {
    format!("phone-repo:{pane_key}")
}

pub(crate) fn review_input(pane_key: &str, ui: &PrUi) -> String {
    format!("phone-review:{pane_key}:{}", ui.input_gen)
}

/// Which of a view's inputs `id` is: `Some(true)` the comment box,
/// `Some(false)` the review's.
pub(crate) fn input_kind(pane_key: &str, id: &str) -> Option<bool> {
    let (kind, rest) = id.split_once(':')?;
    let (key, _) = rest.rsplit_once(':')?;
    if key != pane_key {
        return None;
    }
    match kind {
        "phone-comment" => Some(true),
        "phone-review" => Some(false),
        _ => None,
    }
}

// ---- Shared pieces ------------------------------------------------------------------

pub(crate) fn message(title: &str, detail: Option<&str>) -> El {
    div()
        .p(20.)
        .flex_col()
        .gap(8.)
        .child(text(title.to_owned()).text_size(16.).medium().text_color("text-muted"))
        .when_some(detail, |d, detail| {
            d.child(
                sel_text(detail.to_owned())
                    .text_size(14.)
                    .text_color("text-faint")
                    .line_height(1.4),
            )
        })
}

pub(crate) fn loading(what: &str) -> El {
    div()
        .p(20.)
        .flex_row()
        .items_center()
        .gap(10.)
        .child(spinner())
        .child(text(what.to_owned()).text_size(15.).text_color("text-muted"))
}

pub(crate) fn banner(glyph: &str, color: &str, bg: &str, msg: String, dismiss: Option<&str>) -> El {
    div()
        .flex_row()
        .items_start()
        .gap(8.)
        .p(12.)
        .rounded(ui::CARD_RADIUS)
        .bg(bg)
        .child(icon(glyph).size(16.).text_color(color).flex_none().mt(1.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(sel_text(msg).text_size(14.).text_color("text").line_height(1.38)),
        )
        .when_some(dismiss, |d, action| d.child(icon_tap("x", "text-muted", action)))
}

/// A 44 px square with an icon.
pub(crate) fn icon_tap(glyph: &str, color: &str, action: &str) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .justify_center()
        .size(44.)
        .rounded(RADIUS)
        .on_click(action.to_owned())
        .child(icon(glyph).size(18.).text_color(color))
}

/// A 44 px square with a text glyph, dimmed and inert when `on` is false.
fn glyph_tap(glyph: &str, on: bool, action: &str) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .justify_center()
        .size(44.)
        .rounded(RADIUS)
        .when(on, |d| d.on_click(action.to_owned()))
        .child(text(glyph.to_owned()).text_size(24.).text_color(if on {
            "text-muted"
        } else {
            "border-strong"
        }))
}

/// The row at the top that goes back.
pub(crate) fn back_row(label: &str, action: &str, right: Option<El>) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(8.)
        .px(6.)
        .min_h(52.)
        .border_b(1.)
        .border_color("border")
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(6.)
                .min_h(44.)
                .px(8.)
                .rounded(RADIUS)
                .on_click(action.to_owned())
                .child(icon("arrow-left").size(18.).text_color("accent").flex_none())
                .child(text(label.to_owned()).text_size(15.5).medium().text_color("accent")),
        )
        .when_some(right, El::child)
}

/// Segmented control: (label, action, selected).
pub(crate) fn segments(items: &[(String, String, bool)]) -> El {
    // An 8 px track with 2 px padding holds 6 px segments.
    div().flex_none().flex_row().gap(2.).p(2.).rounded(RADIUS).bg("surface").children(
        items.iter().map(|(label, action, on)| {
            div()
                .flex_1()
                .min_w_0()
                .flex_row()
                .items_center()
                .justify_center()
                .min_h(44.)
                .rounded(ui::MENU_ITEM_RADIUS)
                .when(*on, |d| d.bg("surface-raised").border_1().border_color("border-strong"))
                .when(!*on, |d| d.on_click(action.clone()))
                .child(
                    text(label.clone())
                        .text_size(14.)
                        .medium()
                        .text_color(if *on { "text" } else { "text-muted" })
                        .truncate(),
                )
        }),
    )
}

fn button(label: &str, glyph: Option<&str>, color: &str, action: Option<String>, busy: bool) -> El {
    let on = action.is_some();
    // A neutral button's border is too faint for its icon.
    let tint = if color == "border-strong" { "text-muted" } else { color };
    div()
        .flex_1()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(7.)
        .min_h(44.)
        .px(14.)
        .rounded(RADIUS)
        .border_1()
        .border_color(if on { color } else { "border" })
        .bg(if on { "surface" } else { "app-bg" })
        .when_some(action, El::on_click)
        .when(busy, |d| d.child(spinner()))
        .when_some(glyph.filter(|_| !busy), |d, glyph| {
            d.child(icon(glyph).size(16.).text_color(if on { tint } else { "text-faint" }))
        })
        .child(text(label.to_owned()).text_size(15.).medium().nowrap().text_color(if on {
            "text"
        } else {
            "text-faint"
        }))
}

fn state_pill(state: State) -> El {
    let (label, color, glyph) = match state {
        State::Open => ("Open", "success", "git-branch"),
        State::Draft => ("Draft", "text-muted", "pencil"),
        State::Merged => ("Merged", "accent", "check"),
        State::Closed => ("Closed", "danger", "circle-x"),
    };
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(5.)
        .px(8.)
        .py(3.)
        .rounded(ui::BADGE_RADIUS)
        .bg(faded(color, 0.14))
        .child(icon(glyph).size(13.).text_color(color))
        .child(text(label).text_size(13.).medium().text_color(color))
}

fn check_glyph(state: CheckState) -> (&'static str, &'static str) {
    match state {
        CheckState::Running => ("circle-dashed", "warning"),
        CheckState::Passed => ("circle-check", "success"),
        CheckState::Failed => ("circle-x", "danger"),
        CheckState::Skipped => ("circle", "text-faint"),
    }
}

fn plural(n: usize, what: &str) -> String {
    if n == 1 { format!("1 {what}") } else { format!("{n} {what}s") }
}

pub(crate) fn chip(label: String) -> El {
    text(label)
        .text_size(13.)
        .text_color("text-muted")
        .px(8.)
        .py(3.)
        .rounded(ui::BADGE_RADIUS)
        .bg("surface")
        .border_1()
        .border_color("border")
        .flex_none()
}

// ---- The list (project panel) -------------------------------------------------------

/// What the project panel's list draws.
pub(crate) struct ListModel<'a> {
    pub tab: ListTab,
    pub scope: Option<&'a str>,
    /// The project's repository, once known.
    pub repo: Option<&'a str>,
    pub rows: Option<&'a [gh::Row]>,
    pub total: u64,
    pub reading: bool,
    pub error: Option<&'a str>,
    /// Linked threads, by pull request name.
    pub linked: &'a std::collections::HashMap<String, (String, String)>,
    /// The repository picker is open, with the repositories picked lately
    /// and its box's id.
    pub picking: bool,
    pub scopes: &'a [String],
    pub repo_input: String,
}

pub(crate) fn list_view(m: &ListModel<'_>) -> El {
    let tabs = [ListTab::Mine, ListTab::Review, ListTab::Open].map(|t| {
        let label = match t {
            ListTab::Mine => "Mine",
            ListTab::Review => "To review",
            ListTab::Open => "Open",
        };
        (label.to_owned(), format!("list-tab:{}", t.name()), t == m.tab)
    });
    let scope_line = {
        let here = m.repo.is_some() && m.scope == m.repo;
        let label = match (m.scope, here) {
            (Some(_), true) => "This repository".to_owned(),
            (Some(scope), false) => scope.to_owned(),
            (None, _) => "All of GitHub".to_owned(),
        };
        div()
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
                    .rounded(RADIUS)
                    .on_click("phone-pick")
                    .child(icon("folder").size(15.).text_color("text-faint").flex_none())
                    .child(
                        text(label).text_size(14.).medium().text_color("text").truncate().min_w_0(),
                    )
                    .child(
                        icon(if m.picking { "x" } else { "chevron-down" })
                            .size(14.)
                            .text_color(if m.picking { "accent" } else { "text-faint" })
                            .flex_none(),
                    ),
            )
            .child(if m.reading {
                div().size(44.).flex_row().items_center().justify_center().child(spinner())
            } else {
                icon_tap("refresh", "text-muted", "list-refresh")
            })
    };
    let head = div()
        .flex_none()
        .flex_col()
        .gap(4.)
        .pl(PAD)
        .pr(6.)
        .pt(10.)
        .border_b(1.)
        .border_color("border")
        .child(div().pr(10.).child(segments(&tabs)))
        .child(scope_line);
    let body = match (m.rows, m.error) {
        _ if m.picking => scope_picker(m),
        _ if search_query(m.tab, m.scope, "").is_none() => message(
            "Open pull requests need a repository.",
            Some("Pick This repository, or look at Mine or To review."),
        ),
        (None, None) => loading("Asking GitHub…"),
        (Some([]), None) | (None, Some(_)) | (Some([]), Some(_)) => {
            let empty = match m.tab {
                ListTab::Mine => "You have no open pull requests here.",
                ListTab::Review => "Nobody is waiting on your review here.",
                ListTab::Open => "No open pull requests.",
            };
            match m.error {
                Some(err) => message("Couldn't ask GitHub.", Some(err)),
                None => message(empty, None),
            }
        }
        (Some(rows), error) => {
            let mut col = div().flex_col();
            if let Some(err) = error {
                col = col.child(div().p(12.).child(banner(
                    "alert",
                    "warning",
                    "warning-soft",
                    format!("Couldn't refresh: {err}"),
                    None,
                )));
            }
            for row in rows {
                let linked = m.linked.get(&row.key.to_string()).map(|(_, t)| t.as_str());
                col = col.child(list_row(row, m.scope.is_none(), linked));
            }
            if m.total > rows.len() as u64 {
                col = col.child(
                    text(format!(
                        "Showing the {} most recently updated of {}.",
                        rows.len(),
                        m.total
                    ))
                    .text_size(13.)
                    .text_color("text-faint")
                    .p(16.),
                );
            }
            col
        }
    };
    div()
        .size_full()
        .flex_col()
        .child(head)
        .child(div().id("phone-prs").flex_1().min_h_0().scroll_y().pb(24.).child(body))
}

/// Where the list looks: this repository, ones picked lately, all of
/// GitHub, or one typed in.
fn scope_picker(m: &ListModel<'_>) -> El {
    let option = |label: &str, detail: Option<&str>, action: String, on: bool| {
        div()
            .flex_row()
            .items_center()
            .gap(12.)
            .px(PAD)
            .min_h(52.)
            .border_b(1.)
            .border_color("border")
            .on_click(action)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .gap(2.)
                    .child(text(label.to_owned()).text_size(15.).truncate())
                    .when_some(detail, |d, detail| {
                        d.child(text(detail.to_owned()).text_size(13.).text_color("text-faint"))
                    }),
            )
            .when(on, |d| d.child(icon("check").size(17.).text_color("accent").flex_none()))
    };
    let mut col = div().flex_col();
    if let Some(repo) = m.repo {
        col = col.child(option(
            "This repository",
            Some(repo),
            format!("phone-scope:{repo}"),
            m.scope == Some(repo),
        ));
    }
    for scope in m.scopes.iter().filter(|s| Some(s.as_str()) != m.repo) {
        col =
            col.child(option(scope, None, format!("phone-scope:{scope}"), m.scope == Some(scope)));
    }
    col = col.child(option("All of GitHub", None, "phone-scope:all".into(), m.scope.is_none()));
    col.child(
        div()
            .flex_col()
            .gap(6.)
            .px(PAD)
            .pt(14.)
            .child(text("Another repository").text_size(13.).medium().text_color("text-faint"))
            .child(input(m.repo_input.clone(), "owner/repo").max_lines(1)),
    )
}

fn list_row(row: &gh::Row, show_repo: bool, linked: Option<&str>) -> El {
    let mut meta = vec![if show_repo {
        format!("{}#{}", row.key.slug(), row.key.number)
    } else {
        format!("#{}", row.key.number)
    }];
    if !row.author.is_empty() {
        meta.push(row.author.clone());
    }
    let ago = when(row.updated);
    if !ago.is_empty() {
        meta.push(ago);
    }
    // Reviews as words, checks as an icon: two icons side by side read alike.
    let review = row.review.and_then(|v| match v {
        gh::Verdict::Approved => Some(("Approved", "success")),
        gh::Verdict::ChangesRequested => Some(("Changes", "danger")),
        _ => None,
    });
    let status = div()
        .flex_row()
        .items_center()
        .gap(6.)
        .flex_none()
        .when_some(review, |d, (label, color)| {
            d.child(
                text(label)
                    .text_size(11.5)
                    .medium()
                    .text_color(color)
                    .px(6.)
                    .py(2.)
                    .rounded(ui::BADGE_RADIUS)
                    .bg(faded(color, 0.14)),
            )
        })
        .when_some(row.checks, |d, state| {
            let (glyph, color) = check_glyph(state);
            d.child(icon(glyph).size(15.).text_color(color))
        });
    div()
        .flex_col()
        .gap(5.)
        .px(PAD)
        .py(12.)
        .min_h(64.)
        .border_b(1.)
        .border_color("border")
        .on_click(format!("phone-open:{}", row.key))
        .child(
            div()
                .flex_row()
                .items_start()
                .gap(8.)
                .when(row.draft, |d| d.child(chip("Draft".into())))
                .child(
                    text(row.title.clone())
                        .text_size(15.5)
                        .medium()
                        .line_height(1.3)
                        .flex_1()
                        .min_w_0(),
                ),
        )
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(
                    text(meta.join(" · "))
                        .text_size(13.)
                        .text_color("text-muted")
                        .truncate()
                        .flex_1()
                        .min_w_0(),
                )
                .child(status),
        )
        .when_some(linked, |d, title| {
            d.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .child(icon("message").size(13.).text_color("accent").flex_none())
                    .child(text(title.to_owned()).text_size(13.).text_color("accent").truncate()),
            )
        })
}

// ---- Linked pull requests (thread panel) --------------------------------------------

pub(crate) fn linked(
    keys: &[Key],
    prs: &std::collections::HashMap<String, PrState>,
    looking: bool,
) -> El {
    if keys.is_empty() {
        return div().size_full().flex_col().child(if looking {
            loading("Looking for this conversation's pull request…")
        } else {
            div()
                .flex_col()
                .gap(10.)
                .p(20.)
                .child(icon("git-branch").size(22.).text_color("text-faint"))
                .child(
                    text("No pull request for this conversation yet.")
                        .text_size(16.)
                        .medium()
                        .text_color("text-muted"),
                )
                .child(
                    text(
                        "It shows here once this conversation's branch has a pull request, or \
                         when you share a link to one.",
                    )
                    .text_size(14.)
                    .text_color("text-muted")
                    .line_height(1.4),
                )
        });
    }
    let rows = keys.iter().map(|key| {
        let pr = prs.get(&key.to_string()).and_then(|st| st.pr.as_ref());
        let title =
            pr.map_or_else(|| format!("{}#{}", key.slug(), key.number), |p| p.title.clone());
        div()
            .flex_col()
            .gap(6.)
            .px(PAD)
            .py(12.)
            .min_h(64.)
            .border_b(1.)
            .border_color("border")
            .on_click(format!("phone-open:{key}"))
            .child(text(title).text_size(15.5).medium().line_height(1.3))
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .when_some(pr, |d, pr| d.child(state_pill(pr.state)))
                    .child(
                        text(format!("{}#{}", key.slug(), key.number))
                            .text_size(13.)
                            .text_color("text-faint")
                            .truncate(),
                    ),
            )
    });
    div()
        .id("phone-linked")
        .size_full()
        .flex_col()
        .scroll_y()
        .child(
            text(format!("{} linked to this conversation", plural(keys.len(), "pull request")))
                .text_size(13.)
                .text_color("text-faint")
                .px(PAD)
                .pt(14.)
                .pb(6.),
        )
        .children(rows)
}

// ---- A pull request -----------------------------------------------------------------

/// What drawing a pull request needs besides it.
pub(crate) struct PrModel<'a> {
    pub view: &'a ViewInfo,
    pub pane_key: &'a str,
    pub key: &'a Key,
    pub st: &'a PrState,
    pub ui: &'a PrUi,
    pub phone: &'a PhoneUi,
    /// A linked thread: (id, title).
    pub thread: Option<&'a (String, String)>,
    /// Name the repository (it isn't the list's own).
    pub show_repo: bool,
}

pub(crate) fn pr(m: &PrModel<'_>) -> El {
    let back = match m.phone.back {
        Back::None => None,
        // `back`: the phone's own Back gesture sends it too.
        Back::List => Some(("PRs", "back")),
        Back::Linked => Some(("Linked pull requests", "back")),
    };
    let tools = || {
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .child(if m.st.reading.is_some() && m.st.asked {
                div().size(44.).flex_row().items_center().justify_center().child(spinner())
            } else {
                icon_tap("refresh", "text-muted", "refresh")
            })
            .child(icon_tap("external-link", "text-muted", "web"))
    };
    let Some(pr) = &m.st.pr else {
        let body = match &m.st.error {
            Some(error) => message("Couldn't read the pull request.", Some(error)),
            None => loading("Reading the pull request…"),
        };
        return div()
            .size_full()
            .flex_col()
            .when_some(back, |d, (label, action)| d.child(back_row(label, action, Some(tools()))))
            .child(
                text(format!("{}#{}", m.key.slug(), m.key.number))
                    .text_size(14.)
                    .text_color("text-muted")
                    .px(PAD)
                    .pt(14.),
            )
            .child(body);
    };
    if m.ui.tab == Tab::Code && m.ui.showing_diff {
        return diff_screen(m);
    }
    let body = match m.ui.tab {
        Tab::Summary => summary(pr),
        Tab::Timeline => timeline(m, pr),
        Tab::Code => files(m, pr),
    };
    let tabs = segments(&[
        ("Summary".to_owned(), "tab:summary".to_owned(), m.ui.tab == Tab::Summary),
        (
            if pr.timeline_total > 0 {
                format!("Timeline {}", pr.timeline_total)
            } else {
                "Timeline".to_owned()
            },
            "tab:timeline".to_owned(),
            m.ui.tab == Tab::Timeline,
        ),
        (format!("Files {}", pr.changed_files), "tab:code".to_owned(), m.ui.tab == Tab::Code),
    ]);
    let scroll = div()
        .id(format!("phone-pr:{}:{}", m.pane_key, m.key))
        .flex_1()
        .min_h_0()
        .scroll_y()
        .flex_col()
        .child(header(m, pr, back.is_none().then(tools)))
        .when_some(actions(m, pr), El::child)
        .child(div().px(PAD).pt(4.).pb(8.).child(tabs))
        .child(body);
    // The actions sit in the page, not in a bar at the bottom: the project
    // hub floats its tabs over the bottom of a panel.
    div()
        .size_full()
        .flex_col()
        .when_some(back, |d, (label, action)| d.child(back_row(label, action, Some(tools()))))
        .child(scroll)
}

fn header(m: &PrModel<'_>, pr: &Pr, tools: Option<El>) -> El {
    let st = m.st;
    // With no back row, the tools get a row of their own above the title,
    // so the title keeps the full width.
    let tools_row = tools.map(|tools| {
        div()
            .flex_row()
            .items_center()
            .gap(8.)
            .min_h(44.)
            .mr(-10.)
            .child(
                text(format!("{}#{}", m.key.slug(), m.key.number))
                    .text_size(13.5)
                    .text_color("text-muted")
                    .truncate()
                    .flex_1()
                    .min_w_0(),
            )
            .child(tools)
    });
    let title = sel_text(pr.title.clone()).text_size(19.).semibold().line_height(1.3);
    let state = div()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(8.)
        .child(state_pill(pr.state))
        .child(text(format!("#{}", m.key.number)).text_size(13.5).medium().text_color("text-muted"))
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(6.)
                .text_size(13.5)
                .child(text(format!("+{}", pr.additions)).text_color("success").mono())
                .child(text(format!("−{}", pr.deletions)).text_color("danger").mono())
                .child(
                    text(format!(
                        "· {}",
                        plural(usize::try_from(pr.changed_files).unwrap_or(usize::MAX), "file")
                    ))
                    .text_color("text-muted"),
                ),
        );
    // The repository only where it isn't the list's own.
    let mut who = Vec::new();
    if m.show_repo {
        who.push(m.key.slug());
    }
    if !pr.author.is_empty() {
        who.push(pr.author.clone());
    }
    let updated = when(pr.updated);
    if !updated.is_empty() {
        who.push(format!("updated {updated}"));
    }
    let branches = div()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(6.)
        .child(icon("git-branch").size(14.).text_color("text-faint").flex_none())
        .child(text(pr.head.clone()).mono().text_size(13.).text_color("text-muted"))
        .child(text("→").text_size(13.).text_color("text-faint"))
        .child(text(pr.base.clone()).mono().text_size(13.).text_color("text-muted"));
    div()
        .flex_none()
        .flex_col()
        .gap(8.)
        .px(PAD)
        .pt(if tools_row.is_some() { 0. } else { 10. })
        .pb(8.)
        .when_some(tools_row, El::child)
        .child(title)
        .child(state)
        .when(!who.is_empty(), |d| {
            d.child(text(who.join(" · ")).text_size(13.5).text_color("text-muted"))
        })
        .child(branches)
        .when_some(status_card(m, pr), El::child)
        .when_some(m.thread, |d, (id, title)| {
            d.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .min_h(44.)
                    .on_click(format!("open-thread:{id}"))
                    .child(icon("message").size(15.).text_color("accent").flex_none())
                    .child(
                        text(title.clone())
                            .text_size(14.)
                            .medium()
                            .text_color("accent")
                            .truncate()
                            .flex_1()
                            .min_w_0(),
                    )
                    .child(icon("chevron-right").size(15.).text_color("text-faint")),
            )
        })
        .when_some(st.action_error.as_deref(), |d, err| {
            d.child(banner("alert", "danger", "danger-soft", err.to_owned(), Some("dismiss-error")))
        })
        .when_some(st.error.as_deref(), |d, err| {
            d.child(banner(
                "alert",
                "warning",
                "warning-soft",
                format!("Couldn't refresh: {err}"),
                None,
            ))
        })
}

/// Checks, reviews and mergeability, in one card: what's holding it up.
fn status_card(m: &PrModel<'_>, pr: &Pr) -> Option<El> {
    let (running, failed, total) = pr.check_counts();
    let mut rows: Vec<El> = Vec::new();
    if total > 0 {
        let (glyph, color, label) = if running > 0 {
            ("circle-dashed", "warning", format!("{running} of {total} checks running"))
        } else if failed > 0 {
            ("circle-x", "danger", format!("{failed} of {total} checks failed"))
        } else {
            ("circle-check", "success", format!("{} passed", plural(total, "check")))
        };
        rows.push(
            div()
                .flex_row()
                .items_center()
                .gap(10.)
                .min_h(44.)
                .px(12.)
                .on_click("checks")
                .child(icon(glyph).size(17.).text_color(color).flex_none())
                .child(text(label).text_size(14.5).flex_1().min_w_0())
                .child(
                    icon(if m.ui.checks_open { "chevron-down" } else { "chevron-right" })
                        .size(15.)
                        .text_color("text-faint"),
                ),
        );
        if m.ui.checks_open {
            rows.push(checks(pr, m.phone.all_checks));
        }
    }
    if pr.state.is_open() {
        let approved = pr.reviewers.iter().any(|r| r.verdict == gh::Verdict::Approved);
        let changes = pr.reviewers.iter().any(|r| r.verdict == gh::Verdict::ChangesRequested);
        let waiting = pr.reviewers.iter().filter(|r| r.verdict == gh::Verdict::Requested).count();
        let review = if changes {
            Some(("circle-x", "danger", "Changes requested".to_owned()))
        } else if approved {
            Some(("circle-check", "success", "Approved".to_owned()))
        } else if waiting > 0 {
            Some(("circle-dashed", "warning", format!("Waiting on {}", plural(waiting, "review"))))
        } else {
            None
        };
        if let Some((glyph, color, label)) = review {
            rows.push(status_row(glyph, color, label));
        }
        let unresolved = pr.unresolved_threads();
        if unresolved > 0 {
            rows.push(
                status_row("message", "warning", plural(unresolved, "unresolved conversation"))
                    .on_click("tab:timeline")
                    .child(icon("chevron-right").size(15.).text_color("text-faint")),
            );
        }
        if pr.mergeable == Mergeable::Conflicting {
            rows.push(status_row(
                "alert",
                "danger",
                format!("Conflicts with {}: resolve them on the computer", pr.base),
            ));
        }
    }
    if rows.is_empty() {
        return None;
    }
    let count = rows.len();
    Some(
        div().flex_col().rounded(ui::CARD_RADIUS).border_1().border_color("border").children(
            rows.into_iter().enumerate().map(|(ix, row)| {
                row.when(ix + 1 < count, |d| d.border_b(1.).border_color("border"))
            }),
        ),
    )
}

fn status_row(glyph: &str, color: &str, label: String) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(10.)
        .min_h(44.)
        .px(12.)
        .child(icon(glyph).size(17.).text_color(color).flex_none())
        .child(text(label).text_size(14.5).line_height(1.3).flex_1().min_w_0())
}

/// Passed and skipped checks shown before "Show all".
const CHECKS_PAGE: usize = 10;

fn checks(pr: &Pr, all: bool) -> El {
    let mut checks: Vec<_> = pr.checks.iter().collect();
    let rank = |s: CheckState| match s {
        CheckState::Failed => 0,
        CheckState::Running => 1,
        CheckState::Passed => 2,
        CheckState::Skipped => 3,
    };
    checks.sort_by(|a, b| rank(a.state).cmp(&rank(b.state)).then_with(|| a.name.cmp(&b.name)));
    let quiet =
        checks.iter().filter(|c| matches!(c.state, CheckState::Passed | CheckState::Skipped));
    let loud = checks.len() - quiet.count();
    let total = checks.len();
    let keep = if all { total } else { (loud + CHECKS_PAGE).min(total) };
    let more = (total > keep)
        .then(|| more_check_row(format!("Show all {total} checks"), "phone-all-checks"));
    let fold =
        (all && total > loud + CHECKS_PAGE).then(|| more_check_row("Hide checks".into(), "checks"));
    div()
        .flex_col()
        .bg("surface")
        .children(checks.into_iter().take(keep).map(|check| {
            let (glyph, color) = check_glyph(check.state);
            div()
                .flex_row()
                .items_center()
                .gap(10.)
                .min_h(44.)
                .px(12.)
                .when(!check.url.is_empty(), |d| d.on_click(format!("open-url:{}", check.url)))
                .child(icon(glyph).size(15.).text_color(color).flex_none())
                .child(text(check.name.clone()).text_size(14.).line_height(1.3).flex_1().min_w_0())
                .when(!check.url.is_empty(), |d| {
                    d.child(icon("external-link").size(14.).text_color("text-faint"))
                })
        }))
        .when_some(more, El::child)
        .when_some(fold, El::child)
}

fn more_check_row(label: String, action: &str) -> El {
    div()
        .flex_row()
        .items_center()
        .min_h(44.)
        .px(12.)
        .border_t(1.)
        .border_color("border")
        .on_click(action.to_owned())
        .child(text(label).text_size(14.).medium().text_color("accent"))
}

fn summary(pr: &Pr) -> El {
    let section = |label: &str| {
        text(label.to_owned()).text_size(13.).medium().text_color("text-faint").pt(4.)
    };
    let mut col = div().flex_col().gap(10.).px(PAD).pt(6.).pb(24.);
    if !pr.reviewers.is_empty() {
        col = col.child(section("Reviewers")).child(div().flex_row().flex_wrap().gap(8.).children(
            pr.reviewers.iter().map(|r| {
                let (glyph, color, what) = verdict_look(r.verdict);
                div()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .px(10.)
                    .py(6.)
                    .rounded(RADIUS)
                    .bg("surface")
                    .child(icon(glyph).size(14.).text_color(color))
                    .child(text(r.name.clone()).text_size(14.))
                    .child(text(what).text_size(12.5).text_color("text-muted"))
            }),
        ));
    }
    if !pr.labels.is_empty() {
        col = col.child(section("Labels")).child(div().flex_row().flex_wrap().gap(8.).children(
            pr.labels.iter().map(|l| {
                div()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .px(10.)
                    .py(5.)
                    .rounded(ui::BADGE_RADIUS)
                    .border_1()
                    .border_color("border-strong")
                    .child(div().size(9.).rounded_full().bg(rgba((l.color << 8) | 0xff)))
                    .child(text(l.name.clone()).text_size(13.5))
            }),
        ));
    }
    col = col.child(section("Description"));
    col.child(if pr.body.trim().is_empty() {
        text("No description.").text_size(15.).text_color("text-faint")
    } else {
        div().text_size(15.).child(web_markdown(pr.body.clone()))
    })
}

// ---- Timeline -----------------------------------------------------------------------

fn timeline(m: &PrModel<'_>, pr: &Pr) -> El {
    let mut col = div().flex_col().pb(24.);
    col = col.child(comment_box(m));
    if pr.timeline.is_empty() {
        return col.child(message("Nothing has happened yet.", None));
    }
    let limit = m.phone.timeline_limit.max(TIMELINE_PAGE);
    for event in pr.timeline.iter().take(limit) {
        col = col.child(event_card(pr, event, &m.ui.expanded_comments));
    }
    let more_here = pr.timeline.len() > limit;
    if more_here {
        col = col.child(more_row(
            format!("Show {} older", (pr.timeline.len() - limit).min(TIMELINE_PAGE)),
            "phone-older",
        ));
    } else if pr.timeline_total > pr.timeline.len() as u64 {
        col = col.child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .min_h(44.)
                .px(PAD)
                .on_click("web")
                .child(
                    text(format!(
                        "{} older on GitHub",
                        pr.timeline_total - pr.timeline.len() as u64
                    ))
                    .text_size(14.)
                    .text_color("accent"),
                )
                .child(icon("external-link").size(14.).text_color("accent")),
        );
    }
    col
}

fn more_row(label: String, action: &str) -> El {
    div()
        .flex_row()
        .items_center()
        .justify_center()
        .min_h(44.)
        .mx(PAD)
        .my(10.)
        .rounded(RADIUS)
        .bg("surface")
        .border_1()
        .border_color("border")
        .on_click(action.to_owned())
        .child(text(label).text_size(15.).medium().text_color("accent"))
}

fn comment_box(m: &PrModel<'_>) -> El {
    let posting = m.st.mutating.as_ref().is_some_and(|x| matches!(x.kind, MutationKind::Comment));
    let can_post = m.st.mutating.is_none() && !m.ui.comment_draft.trim().is_empty();
    div()
        .flex_col()
        .gap(8.)
        .px(PAD)
        .pt(4.)
        .pb(12.)
        .border_b(1.)
        .border_color("border")
        .child(input(comment_input(m.pane_key, m.ui), "Write a comment…"))
        .when(can_post || posting, |d| {
            d.child(
                div().flex_row().child(div().flex_1()).child(
                    button(
                        if posting { "Posting…" } else { "Comment" },
                        Some("arrow-up"),
                        "accent",
                        can_post.then(|| "comment-submit".to_owned()),
                        posting,
                    )
                    .flex_none(),
                ),
            )
        })
}

fn input(id: String, placeholder: &str) -> El {
    text_input(id, placeholder)
        .max_lines(8)
        .min_h(44.)
        .px(12.)
        .py(10.)
        .rounded(RADIUS)
        .bg("surface")
        .border_1()
        .border_color("border")
        .text_size(15.)
}

fn event_card(pr: &Pr, event: &Event, expanded: &std::collections::HashSet<String>) -> El {
    let head = |glyph: &str, color: &str, who: &str, what: String, at: u64| {
        div()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(6.)
            .child(icon(glyph).size(15.).text_color(color).flex_none())
            .child(text(who.to_owned()).text_size(14.).medium())
            .child(text(what).text_size(14.).text_color("text-muted"))
            .child(text(when(at)).text_size(13.).text_color("text-faint"))
    };
    let frame = || div().flex_col().gap(8.).px(PAD).py(12.).border_b(1.).border_color("border");
    match event {
        Event::Commit { oid, headline, author, at } => {
            frame().child(head("circle", "text-faint", author, "pushed".into(), *at)).child(
                div()
                    .flex_row()
                    .items_start()
                    .gap(8.)
                    .child(
                        text(oid.chars().take(7).collect::<String>())
                            .mono()
                            .text_size(13.)
                            .text_color("text-faint")
                            .flex_none(),
                    )
                    .child(
                        text(headline.clone()).text_size(14.5).line_height(1.35).flex_1().min_w_0(),
                    ),
            )
        }
        Event::Comment { author, body, at, .. } => frame()
            .child(head("message", "text-muted", author, "commented".into(), *at))
            .child(div().text_size(15.).child(web_markdown(body.clone()))),
        Event::Review { id, author, verdict, body, at, comments, .. } => {
            let (glyph, color, what) = verdict_look(*verdict);
            let threads: Vec<_> = pr.threads_of(id).collect();
            let inline = if threads.is_empty() { comments.len() } else { threads.len() };
            let key = view::comment_key(event).map(|k| k.into_owned()).unwrap_or_default();
            let open = expanded.contains(&key);
            frame()
                .child(head(glyph, color, author, what.to_lowercase(), *at))
                .when(!body.trim().is_empty(), |d| {
                    d.child(div().text_size(15.).child(web_markdown(body.clone())))
                })
                .when(inline > 0 && !key.is_empty(), |d| {
                    d.child(
                        div()
                            .flex_row()
                            .items_center()
                            .gap(6.)
                            .min_h(44.)
                            .on_click(format!("toggle-comment:{key}"))
                            .child(
                                icon(if open { "chevron-down" } else { "chevron-right" })
                                    .size(15.)
                                    .text_color("accent"),
                            )
                            .child(
                                text(format!("{} on the code", plural(inline, "comment")))
                                    .text_size(14.)
                                    .medium()
                                    .text_color("accent"),
                            ),
                    )
                })
                .when(open, |d| {
                    if threads.is_empty() {
                        d.children(comments.iter().map(|c| {
                            let place = match c.line {
                                Some(line) => format!("{}:{line}", c.path),
                                None => c.path.clone(),
                            };
                            code_comment(&place, "", &c.body, false)
                        }))
                    } else {
                        d.children(threads.iter().flat_map(|t| {
                            let place = t.place();
                            t.comments.iter().enumerate().map(move |(ix, c)| {
                                code_comment(
                                    if ix == 0 { &place } else { "" },
                                    &c.author,
                                    &c.body,
                                    t.resolved,
                                )
                            })
                        }))
                    }
                })
        }
    }
}

fn code_comment(place: &str, author: &str, body: &str, resolved: bool) -> El {
    div()
        .flex_col()
        .gap(4.)
        .pl(12.)
        .border_l(2.)
        .border_color(if resolved { "border" } else { "border-strong" })
        .when(!place.is_empty(), |d| {
            d.child(
                div()
                    .flex_row()
                    .flex_wrap()
                    .gap(6.)
                    .child(text(place.to_owned()).mono().text_size(12.5).text_color("text-muted"))
                    .when(resolved, |d| {
                        d.child(text("resolved").text_size(12.5).text_color("success"))
                    }),
            )
        })
        .when(!author.is_empty(), |d| {
            d.child(text(author.to_owned()).text_size(13.).medium().text_color("text-muted"))
        })
        .child(div().text_size(14.5).child(web_markdown(body.to_owned())))
}

// ---- Files and diffs ----------------------------------------------------------------

fn files(m: &PrModel<'_>, pr: &Pr) -> El {
    let files = match &m.st.files {
        None | Some(Loaded::Loading) => return loading("Listing the changed files…"),
        Some(Loaded::Failed(err)) => return message("Couldn't list the changed files.", Some(err)),
        Some(Loaded::Ready(files)) => files,
    };
    if files.is_empty() {
        return message("No files changed.", None);
    }
    let shown = if m.phone.all_files { files.len() } else { files.len().min(FILES_PAGE) };
    let mut col = div().flex_col().pb(24.).border_t(1.).border_color("border");
    for (ix, file) in files.iter().enumerate().take(shown) {
        col = col.child(file_row(file, ix));
    }
    if shown < files.len() {
        col = col.child(more_row(format!("Show all {} files", files.len()), "phone-all-files"));
    }
    if pr.changed_files > files.len() as u64 {
        col = col.child(
            text(format!("GitHub lists {} of the {} files.", files.len(), pr.changed_files))
                .text_size(13.)
                .text_color("text-faint")
                .p(PAD),
        );
    }
    col
}

fn status_letter(file: &FileChange) -> (&'static str, &'static str) {
    match file.status.as_str() {
        "added" => ("A", "success"),
        "removed" => ("D", "danger"),
        "renamed" => ("R", "info"),
        "copied" => ("C", "info"),
        _ => ("M", "warning"),
    }
}

fn file_row(file: &FileChange, ix: usize) -> El {
    let (letter, color) = status_letter(file);
    let (dir, base) = file.path.rsplit_once('/').map_or(("", file.path.as_str()), |(d, b)| (d, b));
    div()
        .flex_row()
        .items_center()
        .gap(10.)
        .px(PAD)
        .py(8.)
        .min_h(52.)
        .border_b(1.)
        .border_color("border")
        .on_click(format!("file:{ix}"))
        .child(text(letter).mono().text_size(13.).semibold().text_color(color).w(14.).flex_none())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_col()
                .gap(2.)
                .child(text(base.to_owned()).text_size(14.5).medium().truncate())
                .when(!dir.is_empty(), |d| {
                    d.child(
                        text(dir.to_owned()).text_size(12.5).text_color("text-muted").truncate(),
                    )
                })
                .when_some(file.from.as_deref(), |d, from| {
                    d.child(
                        text(format!("from {from}"))
                            .text_size(12.5)
                            .text_color("text-faint")
                            .truncate(),
                    )
                }),
        )
        .child(
            div()
                .flex_none()
                .flex_row()
                .gap(6.)
                .text_size(13.)
                .mono()
                .when(file.additions > 0, |d| {
                    d.child(text(format!("+{}", file.additions)).text_color("success"))
                })
                .when(file.deletions > 0, |d| {
                    d.child(text(format!("−{}", file.deletions)).text_color("danger"))
                }),
        )
        .child(icon("chevron-right").size(15.).text_color("text-faint").flex_none())
}

/// A file's diff, in place of the pull request: Back goes to the files.
fn diff_screen(m: &PrModel<'_>) -> El {
    let files = match &m.st.files {
        Some(Loaded::Ready(files)) => files.as_slice(),
        _ => &[],
    };
    let file = files.get(m.ui.file);
    let nav = div()
        .flex_none()
        .flex_row()
        .items_center()
        .child(glyph_tap("‹", m.ui.file > 0, "step:-1"))
        .child(
            text(format!("{} / {}", m.ui.file + 1, files.len().max(1)))
                .mono()
                .text_size(13.)
                .text_color("text-muted"),
        )
        .child(glyph_tap("›", m.ui.file + 1 < files.len(), "step:1"));
    let top = back_row("Files", "back", Some(nav));
    let Some(file) = file else {
        return div().size_full().flex_col().child(top).child(message("Pick a file.", None));
    };
    let (letter, color) = status_letter(file);
    let path = div()
        .flex_none()
        .flex_col()
        .gap(4.)
        .px(PAD)
        .py(10.)
        .border_b(1.)
        .border_color("border")
        .child(
            div()
                .flex_row()
                .items_start()
                .gap(8.)
                .child(text(letter).mono().text_size(13.).semibold().text_color(color).flex_none())
                .child(
                    sel_text(file.path.clone())
                        .mono()
                        .text_size(13.5)
                        .line_height(1.35)
                        .flex_1()
                        .min_w_0(),
                ),
        )
        .child(
            div()
                .flex_row()
                .gap(8.)
                .text_size(13.)
                .mono()
                .child(text(format!("+{}", file.additions)).text_color("success"))
                .child(text(format!("−{}", file.deletions)).text_color("danger")),
        );
    let body = match m.st.patches.get(&file.path) {
        None | Some(Loaded::Loading) => loading("Reading the diff…"),
        Some(Loaded::Failed(err)) => message("No diff to show.", Some(err)),
        Some(Loaded::Ready(patch)) if patch.lines.is_empty() => {
            message("No changes to show in this file.", None)
        }
        Some(Loaded::Ready(patch)) => diff_list(m, patch),
    };
    div().size_full().flex_col().child(top).child(path).child(body)
}

/// How a diff's rows are drawn, the same for all of them, so it goes in the
/// list's id: `<wide><digits><small>` (`1 4 0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DiffLook {
    /// Both line numbers.
    pub wide: bool,
    /// Digits of the largest line number: the gutter's width.
    pub digits: u8,
    /// Smaller text, for the narrowest screens.
    pub small: bool,
}

impl DiffLook {
    fn of(width: f32, patch: &Patch) -> DiffLook {
        let max = patch.lines.iter().filter_map(|l| l.new.max(l.old)).max().unwrap_or(1);
        let digits = u8::try_from(max.to_string().len()).unwrap_or(6).clamp(1, 6);
        DiffLook { wide: width >= WIDE, digits, small: width < NARROW }
    }

    fn id(self) -> String {
        format!("{}{}{}", u8::from(self.wide), self.digits, u8::from(self.small))
    }

    pub(crate) fn parse(s: &str) -> DiffLook {
        let b = s.as_bytes();
        let at = |i: usize| b.get(i).copied().unwrap_or(b'0');
        DiffLook {
            wide: at(0) == b'1',
            digits: at(1).saturating_sub(b'0').clamp(1, 6),
            small: at(2) == b'1',
        }
    }
}

fn diff_list(m: &PrModel<'_>, patch: &Patch) -> El {
    let look = DiffLook::of(m.view.width, patch);
    let rows = (0..patch.lines.len()).map(|ix| format!("{}#{ix}", patch.rev)).collect();
    // The note goes above: a footer under the list would sit under the
    // project hub's floating tabs.
    div()
        .flex_1()
        .min_h_0()
        .flex_col()
        .when(patch.cut, |d| {
            d.child(
                text("This diff is cut short; GitHub has the rest.")
                    .text_size(13.)
                    .text_color("text-muted")
                    .px(PAD)
                    .py(8.)
                    .bg("surface")
                    .border_b(1.)
                    .border_color("border"),
            )
        })
        .child(div().flex_1().min_h_0().child(hal_sdk::list(
            format!("{DIFF_LIST}{}:{}:{}", look.id(), m.pane_key, patch.rev),
            rows,
            false,
        )))
}

/// One diff line, wrapped under its text (the numbers and sign keep their
/// column). Narrow screens show one line number: the new one, or the old
/// one for a removed line.
pub(crate) fn diff_row(line: &gh::DiffLine, look: DiffLook) -> El {
    let gutter = (f32::from(look.digits) * 8. + 8.).clamp(28., 46.);
    let number = |n: Option<u32>| {
        div()
            .flex_none()
            .w(gutter)
            .pr(4.)
            .flex_row()
            .justify_end()
            .text_color("text-faint")
            .child(n.map(|n| n.to_string()).unwrap_or_default())
    };
    let (bg, sign, sign_color, color) = match line.kind {
        LineKind::Added => (Some("diff-add-bg"), "+", "success", "text"),
        LineKind::Removed => (Some("diff-del-bg"), "−", "danger", "text"),
        LineKind::Context => (None, " ", "text-faint", "text-muted"),
        LineKind::Hunk => (Some("surface"), "", "text-faint", "text-muted"),
        LineKind::Note => (None, "", "text-faint", "text-faint"),
    };
    let row = div()
        .w_full()
        .flex_row()
        .items_start()
        .mono()
        .text_size(if look.small { 11.5 } else { 12.5 })
        .line_height(1.45)
        .when_some(bg, |d, bg| d.bg(bg));
    match line.kind {
        LineKind::Hunk => row
            .py(5.)
            .border_t(1.)
            .border_b(1.)
            .border_color("border")
            .child(div().px(12.).flex_1().min_w_0().text_color(color).child(line.text.clone())),
        LineKind::Note => row
            .py(4.)
            .child(div().px(12.).flex_1().min_w_0().text_color(color).child(line.text.clone())),
        _ => {
            let row = if look.wide {
                row.child(number(line.old)).child(number(line.new))
            } else {
                let n = if line.kind == LineKind::Removed { line.old } else { line.new };
                row.child(number(n))
            };
            row.child(div().flex_none().w(12.).text_color(sign_color).child(sign)).child(
                div().flex_1().min_w_0().pr(8.).text_color(color).child(if line.text.is_empty() {
                    " ".to_owned()
                } else {
                    line.text.clone()
                }),
            )
        }
    }
}

// ---- Review and comment -------------------------------------------------------------

/// Comment and Review under the header, or the review being written.
fn actions(m: &PrModel<'_>, pr: &Pr) -> Option<El> {
    if pr.state == State::Merged || pr.state == State::Closed {
        // Comments still work on closed ones, from the Timeline.
        return None;
    }
    let busy = m.st.mutating.is_some();
    if matches!(m.ui.overlay, Some(Overlay::Review)) && pr.can_review() {
        return Some(review_sheet(m));
    }
    let bar = div().flex_none().flex_row().gap(10.).px(PAD).pb(12.).child(button(
        "Comment",
        Some("message"),
        "border-strong",
        (!busy).then(|| "comment".to_owned()),
        false,
    ));
    Some(if pr.can_review() {
        bar.child(button(
            "Review",
            Some("circle-check"),
            "accent",
            (!busy).then(|| "review".to_owned()),
            busy,
        ))
    } else {
        bar
    })
}

fn review_sheet(m: &PrModel<'_>) -> El {
    let submitting =
        m.st.mutating.as_ref().is_some_and(|x| matches!(x.kind, MutationKind::Review(_)));
    let busy = m.st.mutating.is_some();
    let kind = m.ui.review_kind;
    let kinds: Vec<(String, String, bool)> = ReviewKind::ALL
        .into_iter()
        .map(|k| {
            let label = match k {
                ReviewKind::Approve => "Approve",
                ReviewKind::RequestChanges => "Changes",
                ReviewKind::Comment => "Comment",
            };
            (label.to_owned(), format!("review:{}", k.name()), k == kind)
        })
        .collect();
    let placeholder = match kind {
        ReviewKind::Approve => "Add a comment (optional)",
        ReviewKind::RequestChanges => "What needs to change? (required)",
        ReviewKind::Comment => "Your review (required)",
    };
    let (submit, color, glyph) = match kind {
        ReviewKind::Approve => ("Approve", "success", "circle-check"),
        ReviewKind::RequestChanges => ("Request changes", "danger", "circle-x"),
        ReviewKind::Comment => ("Submit review", "accent", "message"),
    };
    let can_send = !busy && (!kind.needs_body() || !m.ui.review_draft.trim().is_empty());
    div()
        .flex_none()
        .flex_col()
        .gap(10.)
        .mx(PAD)
        .mb(12.)
        .p(12.)
        .rounded(ui::MENU_RADIUS)
        .border_1()
        .border_color("border-strong")
        .child(segments(&kinds))
        .child(input(review_input(m.pane_key, m.ui), placeholder))
        .child(
            div()
                .flex_row()
                .gap(10.)
                .child(
                    // Text only, its own width: the verdict's button gets the rest.
                    div()
                        .flex_none()
                        .flex_row()
                        .items_center()
                        .justify_center()
                        .min_h(44.)
                        .px(16.)
                        .rounded(RADIUS)
                        .border_1()
                        .border_color("border")
                        .when(!busy, |d| d.on_click("review-cancel"))
                        .child(
                            text("Cancel").text_size(15.).medium().nowrap().text_color(if busy {
                                "text-faint"
                            } else {
                                "text"
                            }),
                        ),
                )
                .child(
                    button(
                        if submitting { "Submitting…" } else { submit },
                        Some(glyph),
                        color,
                        can_send.then(|| "review-submit".to_owned()),
                        submitting,
                    )
                    .px(12.),
                ),
        )
}

// ---- The plugin's side ----------------------------------------------------------------

impl Prs {
    /// Give a phone view its slot, so its state outlives `Panes::sync`
    /// (which forgets views the Mac's screen doesn't list).
    pub(crate) fn bind_phone(&mut self, view: u64) {
        if self.panes.slot(view).is_none() {
            self.panes.bind(view, slot_of(view));
        }
    }

    /// The pull request a phone view shows now, for its taps and typing.
    pub(crate) fn phone_current(&self, view: u64) -> Option<String> {
        self.panes.get(view)?.phone.as_ref()?.current.clone()
    }

    fn phone_mut(&mut self, view: u64) -> &mut PhoneUi {
        self.panes.get_or_default(view).phone.get_or_insert_with(PhoneUi::default)
    }

    pub(crate) fn render_phone(&mut self, view: &ViewInfo) -> El {
        interests::subscribe_view(
            view.id,
            &[
                Interest::all(Topic::Views),
                Interest::all(Topic::Threads),
                Interest::all(Topic::Plugins),
            ],
        );
        self.bind_phone(view.id);
        let thread = view.thread.clone().or_else(|| prop(view, "thread")).filter(|t| !t.is_empty());
        let project = view.project.clone();
        let link = prop(view, "link").filter(|l| !l.is_empty());
        let thread_panel = view.surface == THREAD_PANEL;
        {
            let phone = self.phone_mut(view.id);
            if thread_panel && phone.thread != thread {
                // Another conversation: start afresh.
                *phone = PhoneUi { thread: thread.clone(), ..PhoneUi::default() };
            }
            phone.project.clone_from(&project);
            if link.is_some() && phone.link != link {
                phone.link.clone_from(&link);
                phone.picked = link.as_deref().and_then(Key::parse).map(|k| k.to_string());
                phone.back = Back::None;
            }
        }
        self.phone_mounts.insert(view.id, thread.clone().filter(|_| thread_panel));
        if thread_panel {
            let Some(thread) = thread else {
                return message("No conversation.", None);
            };
            if self.drawer_threads.insert(thread.clone()) {
                self.declare();
            }
            let (keys, _, looking) = self.thread_prs(&thread);
            let picked = self.panes.get(view.id).and_then(|p| p.phone.as_ref()?.picked.clone());
            let shown = match (picked, keys.as_slice()) {
                (Some(name), _) => Key::parse(&name),
                (None, [only]) => Some(only.clone()),
                _ => None,
            };
            if let Some(key) = shown {
                // Back to the list only when there's a list to go back to.
                let back = if keys.len() > 1 { Back::Linked } else { Back::None };
                self.phone_mut(view.id).back = back;
                return self.render_phone_pr(view, &key);
            }
            self.phone_shows(view.id, None);
            return linked(&keys, &self.prs, looking);
        }
        let picked = self.panes.get(view.id).and_then(|p| p.phone.as_ref()?.picked.clone());
        if let Some(key) = picked.as_deref().and_then(Key::parse) {
            return self.render_phone_pr(view, &key);
        }
        self.phone_shows(view.id, None);
        self.render_phone_list(view)
    }

    /// What a phone view shows changed while it drew (a thread panel's
    /// linked pull request): reconcile listeners once it's drawn.
    fn phone_shows(&mut self, view: u64, current: Option<String>) {
        let phone = self.phone_mut(view);
        if phone.current == current {
            return;
        }
        let first = phone.current.is_none() && current.is_some();
        phone.current = current;
        // A first pull request starts its own reads in `prepare_pr`; one
        // replaced or gone needs its listener stopped.
        if !first && self.phone_syncing.is_none() {
            let token = timer_token("phone-sync");
            host::set_timer(0, &token);
            self.phone_syncing = Some(token);
        }
    }

    fn render_phone_pr(&mut self, view: &ViewInfo, key: &Key) -> El {
        let name = key.to_string();
        self.phone_lists.remove(&view.id);
        self.phone_shows(view.id, Some(name.clone()));
        self.prepare_pr(view.id, key, false);
        let pane_key = self.panes.key(view.id);
        let Some(st) = self.prs.get(&name) else { return div() };
        let Some(state) = self.panes.get(view.id) else { return div() };
        let (Some(ui), Some(phone)) = (state.pr.as_ref(), state.phone.as_ref()) else {
            return div();
        };
        pr(&PrModel {
            view,
            pane_key: &pane_key,
            key,
            st,
            ui,
            phone,
            // The thread panel is beside its conversation already.
            thread: self
                .pr_to_thread
                .get(&name)
                .filter(|(id, _)| phone.thread.as_ref() != Some(id)),
            show_repo: phone.back != Back::List
                || state.ask.as_ref().and_then(|a| a.scope.as_deref()) != Some(key.slug().as_str()),
        })
    }

    fn render_phone_list(&mut self, view: &ViewInfo) -> El {
        let folder = self.panes.get(view.id).and_then(|p| p.phone.as_ref()?.project.clone());
        self.phone_lists.insert(view.id);
        self.expire_repo_probes(host::now());
        let scope_set =
            self.panes.get(view.id).and_then(|p| p.phone.as_ref()).is_some_and(|p| p.scope_set);
        let need_initial_probe = {
            let ask = self.panes.get_or_default(view.id).ask.get_or_insert_with(Ask::default);
            if scope_set {
                ask.scope_mode = ScopeMode::Manual;
            }
            let next_folder = FolderState::from_option(folder.clone());
            if ask.folder.is_unchecked() || ask.folder != next_folder {
                ask.folder = next_folder;
                if ask.scope_mode == ScopeMode::Auto {
                    ask.scope = None;
                }
                true
            } else {
                false
            }
        };
        // The project's repository: what the list searches, unless picked.
        if let Some(folder) = &folder {
            let retry = if need_initial_probe { ProbeRetry::Failed } else { ProbeRetry::Never };
            self.probe_repo(folder, retry);
        }
        self.apply_resolved_scope(view.id);
        let repo = folder.as_ref().and_then(|f| self.repo_probes.get(f)?.repo().map(str::to_owned));
        // Not before the project's repository is known (or timed out / failed):
        // that search would be thrown away.
        let pending = matches!(self.scope_resolution(view.id), ScopeResolution::Pending);
        if !pending {
            self.fetch_view_list(view.id, false);
        }
        if !self.list_scanned {
            self.list_scanned = true;
            self.schedule_thread_scan(0);
        }
        let Some(ask) = self.ask(view.id) else { return div() };
        let scope = if pending { None } else { ask.scope.as_deref() };
        let list = if pending {
            None
        } else {
            search_query(ask.tab, scope, "").and_then(|q| self.lists.get(&q))
        };
        list_view(&ListModel {
            tab: ask.tab,
            scope,
            repo: repo.as_deref(),
            rows: list.filter(|l| l.fetched > 0 || !l.rows.is_empty()).map(|l| l.rows.as_slice()),
            total: list.map_or(0, |l| l.total),
            reading: pending || list.is_some_and(|l| l.reading.is_some()),
            error: list.and_then(|l| l.error.as_deref()),
            linked: &self.pr_to_thread,
            picking: self
                .panes
                .get(view.id)
                .and_then(|p| p.phone.as_ref())
                .is_some_and(|p| p.picking),
            scopes: &self.scopes,
            repo_input: repo_input(&self.panes.key(view.id)),
        })
    }

    /// A tap in a phone view. Returns false for what the pull request's
    /// own actions handle (tabs, files, review, comment…).
    pub(crate) fn phone_action(&mut self, view: u64, verb: &str, arg: &str) -> bool {
        match verb {
            "phone-open" => {
                let Some(key) = Key::parse(arg) else { return true };
                let thread_panel = self.phone_mounts.get(&view).is_some_and(Option::is_some);
                let phone = self.phone_mut(view);
                phone.picked = Some(key.to_string());
                phone.current = Some(key.to_string());
                phone.back = if thread_panel { Back::Linked } else { Back::List };
                phone.all_files = false;
                phone.all_checks = false;
                phone.timeline_limit = 0;
                // What's on screen changed with no view event: the pull
                // request left behind stops being followed.
                self.forget_closed();
            }
            // The diff's `back` (to the files) is the pull request's own.
            "back"
                if self
                    .panes
                    .get(view)
                    .and_then(|p| p.pr.as_ref())
                    .is_some_and(|u| u.tab == Tab::Code && u.showing_diff) =>
            {
                return false;
            }
            "back" => {
                let phone = self.phone_mut(view);
                phone.picked = None;
                phone.current = None;
                phone.back = Back::None;
                self.forget_closed();
            }
            "phone-pick" => {
                let phone = self.phone_mut(view);
                phone.picking = !phone.picking;
            }
            "phone-scope" => {
                let phone = self.phone_mut(view);
                phone.scope_set = true;
                phone.picking = false;
                let scope = Some(arg.to_owned()).filter(|a| gh::is_repo(a));
                // Remembered with the Mac's picks, so both offer it.
                self.set_scope(view, scope);
                return true;
            }
            "phone-all-files" => self.phone_mut(view).all_files = true,
            "phone-all-checks" => self.phone_mut(view).all_checks = true,
            "checks" => {
                // Folded: the next unfold starts short again.
                self.phone_mut(view).all_checks = false;
                return false;
            }
            "phone-older" => {
                let phone = self.phone_mut(view);
                phone.timeline_limit = phone.timeline_limit.max(TIMELINE_PAGE) + TIMELINE_PAGE;
            }
            "list-tab" => {
                if let Some(ask) = self.ask_mut(view)
                    && let Some(tab) = ListTab::parse(arg)
                {
                    ask.tab = tab;
                }
            }
            "list-refresh" => {
                self.expire_repo_probes(host::now());
                if let Some(folder) = self.retryable_auto_folder(view, ProbeRetry::Explicit) {
                    self.probe_repo(&folder, ProbeRetry::Explicit);
                } else {
                    self.fetch_view_list(view, true);
                }
            }
            "noop" => return true,
            _ => return false,
        }
        host::request_render();
        true
    }

    /// Typing in, or sending from, a phone view's box.
    pub(crate) fn phone_input(&mut self, view: u64, id: &str, text: &str, submit: bool) {
        let pane_key = self.panes.key(view);
        if id == repo_input(&pane_key) {
            let repo = text.trim().trim_start_matches("https://github.com/").trim_end_matches('/');
            if submit && gh::is_repo(repo) {
                let repo = repo.to_owned();
                self.phone_action(view, "phone-scope", &repo);
            }
            return;
        }
        let Some(comment) = input_kind(&pane_key, id) else { return };
        let Some(key) = self.phone_current(view).as_deref().and_then(Key::parse) else { return };
        let name = key.to_string();
        let ui = self.ui_mut(view, &name);
        let draft = if comment { &mut ui.comment_draft } else { &mut ui.review_draft };
        let was_empty = draft.trim().is_empty();
        text.clone_into(draft);
        if submit {
            let verb = if comment { "comment-submit" } else { "review-submit" };
            self.pr_write_action(view, &key, verb, "");
        } else if was_empty != text.trim().is_empty() {
            host::request_render();
        }
    }

    /// Phone views the phone no longer shows go, with what they kept.
    pub(crate) fn forget_phone_views(&mut self) {
        let live: std::collections::HashSet<u64> =
            host::phone_views().iter().map(|v| v.id).collect();
        let gone: Vec<u64> =
            self.phone_mounts.keys().copied().filter(|v| !live.contains(v)).collect();
        for view in gone {
            self.phone_mounts.remove(&view);
            self.phone_lists.remove(&view);
            self.bind_phone(view);
            self.panes.remove(view);
        }
        for view in live {
            if self.phone_mounts.contains_key(&view) {
                self.bind_phone(view);
            }
        }
    }

    /// Pull requests phone views show now.
    pub(crate) fn phone_shown(&self) -> std::collections::HashSet<String> {
        self.phone_mounts.keys().filter_map(|v| self.phone_current(*v)).collect()
    }

    /// Threads the phone's thread panels show now.
    pub(crate) fn phone_threads(&self) -> impl Iterator<Item = &String> {
        self.phone_mounts.values().flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_ids_name_their_view_and_kind() {
        let ui = PrUi { input_gen: 3, ..PrUi::default() };
        let comment = comment_input("phone-7", &ui);
        let review = review_input("phone-7", &ui);
        assert_eq!(input_kind("phone-7", &comment), Some(true));
        assert_eq!(input_kind("phone-7", &review), Some(false));
        assert_eq!(input_kind("phone-8", &comment), None);
        assert_eq!(input_kind("phone-7", "pr-comment-phone-7"), None);
    }

    #[test]
    fn narrow_diffs_show_one_line_number() {
        let line =
            gh::DiffLine { kind: LineKind::Removed, old: Some(4), new: None, text: "gone".into() };
        // Builds without panicking either way; the narrow one has one number column.
        let look = DiffLook { wide: false, digits: 3, small: false };
        let narrow = format!("{:?}", diff_row(&line, look));
        let wide = format!("{:?}", diff_row(&line, DiffLook { wide: true, ..look }));
        assert!(narrow.len() < wide.len());
    }

    #[test]
    fn a_diffs_look_round_trips_through_its_list_id() {
        for look in [
            DiffLook { wide: true, digits: 4, small: false },
            DiffLook { wide: false, digits: 1, small: true },
        ] {
            assert_eq!(DiffLook::parse(&look.id()), look);
        }
        assert_eq!(DiffLook::parse(""), DiffLook { wide: false, digits: 1, small: false });
    }
}
