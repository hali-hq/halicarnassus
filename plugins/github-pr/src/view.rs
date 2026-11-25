//! Drawing a pull request: the header, the tabs and what each shows, and
//! the box that asks which pull request to show.

use hal_sdk::*;

use crate::{
    Ask, Loaded, Patch, PrState, Tab,
    gh::{
        CheckState, DiffLine, Event, FileChange, InlineComment, Key, LineKind, Mergeable, Pr,
        State, Verdict,
    },
    keys_of, when,
};

/// Panes at least this wide show the changed files beside the picked
/// file's diff; narrower ones show one or the other.
const SIDE_BY_SIDE: f32 = 900.;
const FILES_W: f32 = 320.;
const PAD: f32 = 16.;

type Keys = [(&'static str, Vec<String>)];

pub fn ask_input(view: u64) -> String {
    format!("which-{view}")
}

pub fn files_list(name: &str) -> String {
    format!("files:{name}")
}

pub fn message(title: &str, detail: Option<&str>) -> El {
    div()
        .p(PAD)
        .flex_col()
        .gap(6.)
        .child(text(title.to_owned()).text_sm().text_color("text-muted"))
        .when_some(detail, |d, detail| {
            d.child(sel_text(detail.to_owned()).text_xs().text_color("text-faint"))
        })
}

fn loading(what: &str) -> El {
    div()
        .p(PAD)
        .flex_row()
        .items_center()
        .gap(8.)
        .child(spinner())
        .child(text(what.to_owned()).text_sm().text_color("text-muted"))
}

// ---- Asking which ------------------------------------------------------------------

pub fn ask(view: u64, ask: &Ask, showing: Option<&str>) -> El {
    let hint = match &ask.folder {
        Some(folder) => format!("A URL, owner/repo#123, or a number or branch of {folder}."),
        None => "A URL or owner/repo#123.".to_owned(),
    };
    let field = div()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(10.)
        .py(6.)
        .rounded(8.)
        .bg("surface")
        .border_1()
        .border_color("border-strong")
        .child(icon("git-branch").size(14.).text_color("text-faint"))
        .child(
            div().flex_1().min_w_0().text_sm().child(
                text_input(ask_input(view), "Which pull request?")
                    .max_lines(1)
                    .intercept(&["enter", "escape"]),
            ),
        );
    div()
        .size_full()
        .flex_col()
        .gap(10.)
        .p(20.)
        .max_w(640.)
        .child(text("Open a pull request").text_base().semibold())
        .child(field)
        .child(text(hint).text_xs().text_color("text-faint"))
        .when(ask.resolving, |d| {
            d.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .child(spinner())
                    .child(text("Asking GitHub…").text_xs().text_color("text-muted")),
            )
        })
        .when_some(ask.error.as_deref(), |d, error| {
            d.child(sel_text(error.to_owned()).text_xs().text_color("danger"))
        })
        .when_some(showing, |d, pr| {
            d.child(text(format!("Esc goes back to {pr}.")).text_xs().text_color("text-faint"))
        })
}

// ---- The pull request -----------------------------------------------------------

pub fn pr(view: &ViewInfo, key: &Key, st: &PrState, keys: &Keys) -> El {
    let Some(pr) = &st.pr else {
        let head = div().px(PAD).pt(14.).child(
            text(format!("{} #{}", key.slug(), key.number)).text_sm().text_color("text-muted"),
        );
        return div().size_full().flex_col().child(head).child(match &st.error {
            Some(error) => message("Couldn't read the pull request.", Some(error)),
            None => loading("Reading the pull request…"),
        });
    };
    let body = match st.tab {
        Tab::Summary => summary(key, pr, st),
        Tab::Timeline => timeline(key, pr, st),
        Tab::Code => code(view, key, pr, st),
    };
    div()
        .size_full()
        .flex_col()
        .child(header(key, pr, st))
        .child(tabs(pr, st))
        .when(st.checks_open, |d| d.child(checks(pr)))
        .when_some(st.error.as_deref(), |d, error| {
            d.child(
                div()
                    .px(PAD)
                    .py(6.)
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .bg("warning-soft")
                    .text_xs()
                    .child(icon("alert").size(12.).text_color("warning"))
                    .child(sel_text(format!("Couldn't read it again: {error}")).text_color("text")),
            )
        })
        .child(div().flex_1().min_h_0().flex_col().child(body))
        .child(hints(st.tab, keys))
}

fn header(key: &Key, pr: &Pr, st: &PrState) -> El {
    let repo = div()
        .flex_row()
        .items_center()
        .gap(4.)
        .min_w_0()
        .text_sm()
        .text_color("text-muted")
        .hover(|s| s.text_color("text"))
        .tooltip("Open on GitHub")
        .on_click("web")
        .child(text(format!("{} #{}", key.slug(), key.number)).truncate())
        .child(icon("globe").size(12.));
    let conflicts =
        (pr.mergeable == Mergeable::Conflicting && pr.state != State::Merged).then(|| {
            div()
                .flex_row()
                .items_center()
                .gap(5.)
                .px(8.)
                .py(3.)
                .rounded(6.)
                .border_1()
                .border_color("danger")
                .text_xs()
                .text_color("danger")
                .tooltip(format!("{} conflicts with {}", pr.head, pr.base))
                .child(icon("alert").size(12.))
                .child("Conflicts")
        });
    let refresh = if st.asked {
        div().size(24.).flex_row().items_center().justify_center().child(spinner())
    } else {
        icon_button("refresh").tooltip("Ask GitHub again").on_click("refresh")
    };
    let top = div()
        .flex_row()
        .items_center()
        .gap(8.)
        .child(div().flex_1().min_w_0().flex_row().child(repo))
        .when_some(conflicts, El::child)
        .child(state_pill(pr.state))
        .child(refresh);
    let checkout = format!("gh pr checkout {}", key.number);
    let byline = div()
        .flex_row()
        .items_center()
        .gap(8.)
        .text_sm()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_row()
                .items_center()
                .gap(6.)
                .child(avatar(&pr.author))
                .child(text(pr.author.clone()).medium().truncate())
                .child(text("·").text_color("text-faint"))
                .child(
                    text(format!("updated {}", when(pr.updated))).text_color("text-muted").nowrap(),
                ),
        )
        .child(
            div()
                .flex_none()
                .mono()
                .text_xs()
                .text_color("text-muted")
                .hover(|s| s.text_color("text"))
                .tooltip("Copy")
                .on_click("copy-checkout")
                .child(checkout),
        );
    let branches = div()
        .flex_row()
        .items_center()
        .gap(8.)
        .text_xs()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .mono()
                .text_color("text-muted")
                .truncate()
                .child(format!("{} ← {}", pr.base, pr.head)),
        )
        .child(
            div()
                .flex_none()
                .flex_row()
                .items_center()
                .gap(6.)
                .on_click("tab:code")
                .child(icon("file").size(12.).text_color("text-faint"))
                .child(text(plural(pr.changed_files, "file")).text_color("text-muted"))
                .child(text(format!("+{}", group(pr.additions))).text_color("success"))
                .child(text(format!("−{}", group(pr.deletions))).text_color("danger")),
        );
    div()
        .flex_none()
        .flex_col()
        .gap(8.)
        .px(PAD)
        .pt(12.)
        .pb(12.)
        .border_b(1.)
        .border_color("border")
        .child(top)
        .child(sel_text(pr.title.clone()).text_lg().semibold())
        .child(byline)
        .child(branches)
}

fn state_pill(state: State) -> El {
    let (label, color) = match state {
        State::Open => ("Open", "success"),
        State::Draft => ("Draft", "text-muted"),
        State::Merged => ("Merged", "accent"),
        State::Closed => ("Closed", "danger"),
    };
    div()
        .flex_none()
        .px(8.)
        .py(2.)
        .rounded_full()
        .border_1()
        .border_color(color)
        .text_xs()
        .text_color(color)
        .child(label)
}

/// A round badge with a person's initial (pictures would need downloading).
fn avatar(login: &str) -> El {
    let initial = login.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
    let hue =
        login.bytes().fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize)) % 8 + 1;
    div()
        .flex_none()
        .size(18.)
        .rounded_full()
        .flex_row()
        .items_center()
        .justify_center()
        .bg(faded(&format!("series-{hue}"), 0.35))
        .text_size(10.)
        .semibold()
        .text_color("text")
        .child(initial)
}

fn tabs(pr: &Pr, st: &PrState) -> El {
    let segments = Tab::ALL.iter().map(|(tab, label)| {
        let on = *tab == st.tab;
        div()
            .px(12.)
            .py(4.)
            .rounded(6.)
            .text_sm()
            .when(on, |d| d.bg("surface-raised").text_color("text").medium())
            .when(!on, |d| d.text_color("text-muted").hover(|s| s.text_color("text")))
            .on_click(format!("tab:{}", tab.name()))
            .child(*label)
    });
    let segmented =
        div().flex_none().flex_row().gap(2.).p(2.).rounded(8.).bg("surface").children(segments);
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(PAD)
        .py(8.)
        .border_b(1.)
        .border_color("border")
        .child(segmented)
        .child(div().flex_1())
        .when_some(checks_summary(pr, st.checks_open), El::child)
}

fn checks_summary(pr: &Pr, open: bool) -> Option<El> {
    let (running, failed, total) = pr.check_counts();
    if total == 0 {
        return None;
    }
    let (glyph, color, label) = if running > 0 {
        ("circle-dashed", "warning", format!("{running} of {total} running"))
    } else if failed > 0 {
        ("circle-x", "danger", format!("{failed} of {total} failed"))
    } else {
        ("circle-check", "success", format!("{} passed", plural(total as u64, "check")))
    };
    Some(
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(6.)
            .px(6.)
            .py(3.)
            .rounded(6.)
            .text_sm()
            .text_color("text-muted")
            .when(open, |d| d.bg("surface"))
            .hover(|s| s.bg("surface-hover").text_color("text"))
            .on_click("checks")
            .child(icon(glyph).size(14.).text_color(color))
            .child(label),
    )
}

fn check_icon(state: CheckState) -> El {
    let (glyph, color) = match state {
        CheckState::Running => ("circle-dashed", "warning"),
        CheckState::Passed => ("circle-check", "success"),
        CheckState::Failed => ("circle-x", "danger"),
        CheckState::Skipped => ("circle", "text-faint"),
    };
    icon(glyph).size(13.).text_color(color).flex_none()
}

fn checks(pr: &Pr) -> El {
    // Failed first, then running, then the rest, each by name.
    let mut checks: Vec<_> = pr.checks.iter().collect();
    let rank = |s: CheckState| match s {
        CheckState::Failed => 0,
        CheckState::Running => 1,
        CheckState::Passed => 2,
        CheckState::Skipped => 3,
    };
    checks.sort_by(|a, b| rank(a.state).cmp(&rank(b.state)).then_with(|| a.name.cmp(&b.name)));
    let rows = checks.into_iter().map(|check| {
        div()
            .flex_row()
            .items_center()
            .gap(8.)
            .px(PAD)
            .py(4.)
            .text_sm()
            .hover(|s| s.bg("surface-hover"))
            .when(!check.url.is_empty(), |d| {
                d.on_click(format!("open-url:{}", check.url)).tooltip("Open its log")
            })
            .child(check_icon(check.state))
            .child(text(check.name.clone()).truncate())
    });
    div()
        .id("checks")
        .flex_none()
        .max_h(260.)
        .scroll_y()
        .py(4.)
        .flex_col()
        .border_b(1.)
        .border_color("border")
        .children(rows)
}

// ---- Summary ------------------------------------------------------------------------

fn summary(key: &Key, pr: &Pr, st: &PrState) -> El {
    let field = |label: &str, value: El| {
        div()
            .flex_row()
            .items_start()
            .gap(12.)
            .text_sm()
            .child(div().flex_none().w(96.).py(2.).text_color("text-muted").child(label.to_owned()))
            .child(div().flex_1().min_w_0().child(value))
    };
    let none = || text("None").text_color("text-muted");
    let reviewers = if pr.reviewers.is_empty() {
        none()
    } else {
        div().flex_row().flex_wrap().gap(6.).children(pr.reviewers.iter().map(|r| {
            let (glyph, color, tip) = verdict_look(r.verdict);
            div()
                .flex_row()
                .items_center()
                .gap(5.)
                .px(6.)
                .py(2.)
                .rounded(6.)
                .bg("surface")
                .tooltip(tip)
                .child(icon(glyph).size(12.).text_color(color))
                .child(r.name.clone())
        }))
    };
    let labels = if pr.labels.is_empty() {
        none()
    } else {
        div().flex_row().flex_wrap().gap(6.).children(pr.labels.iter().map(|l| {
            div()
                .flex_row()
                .items_center()
                .gap(5.)
                .px(8.)
                .py(2.)
                .rounded_full()
                .border_1()
                .border_color("border-strong")
                .text_xs()
                .child(div().size(8.).rounded_full().bg(rgba((l.color << 8) | 0xff)))
                .child(l.name.clone())
        }))
    };
    let description = div()
        .flex_row()
        .items_center()
        .gap(4.)
        .text_sm()
        .text_color("text-muted")
        .hover(|s| s.text_color("text"))
        .on_click("description")
        .child("Description")
        .child(icon(if st.body_folded { "chevron-right" } else { "chevron-down" }).size(12.));
    let body = if pr.body.trim().is_empty() {
        text("No description.").text_sm().text_color("text-faint")
    } else {
        markdown(pr.body.clone())
    };
    div()
        .id(format!("summary:{key}"))
        .flex_1()
        .min_h_0()
        .scroll_y()
        .px(PAD)
        .py(12.)
        .flex_col()
        .gap(12.)
        .child(field("Reviewers", reviewers).flex_none())
        .child(field("Labels", labels).flex_none())
        .child(description.flex_none())
        .when(!st.body_folded, |d| d.child(div().flex_none().child(body)))
}

/// (icon, color, what it means) for a reviewer's verdict.
fn verdict_look(verdict: Verdict) -> (&'static str, &'static str, &'static str) {
    match verdict {
        Verdict::Requested => ("circle-dashed", "warning", "Review requested"),
        Verdict::Approved => ("circle-check", "success", "Approved"),
        Verdict::ChangesRequested => ("circle-x", "danger", "Requested changes"),
        Verdict::Commented => ("message", "text-muted", "Commented"),
        Verdict::Dismissed => ("circle", "text-faint", "Review dismissed"),
    }
}

// ---- Timeline -----------------------------------------------------------------------

/// The timeline: a list, so rows are drawn as they scroll into view and
/// kept until the pull request read differs (`timeline_rev`).
fn timeline(key: &Key, pr: &Pr, st: &PrState) -> El {
    if pr.timeline.is_empty() {
        return message("Nothing has happened yet.", None);
    }
    let mut rows: Vec<String> =
        (0..pr.timeline.len()).map(|ix| format!("{}#{ix}", st.timeline_rev)).collect();
    if pr.timeline_total > pr.timeline.len() as u64 {
        rows.push(format!("{}#{OLDER}", st.timeline_rev));
    }
    div().flex_1().min_h_0().py(4.).child(list(format!("timeline:{key}"), rows, false))
}

/// The timeline row that says older events are on GitHub.
pub const OLDER: &str = "older";

/// That row.
pub fn older(pr: &Pr) -> El {
    div()
        .px(PAD)
        .py(10.)
        .text_xs()
        .text_color("text-faint")
        .hover(|s| s.text_color("text"))
        .on_click(format!("open-url:{}", pr.url))
        .child(format!(
            "The newest {} of {} events. The older ones are on GitHub.",
            pr.timeline.len(),
            pr.timeline_total
        ))
}

/// One row of the timeline.
pub fn event(pr: &Pr, event: &Event) -> El {
    // A list row isn't bounded in width: give it the list's, so long
    // lines wrap or truncate.
    let padded = |card: El| div().w_full().px(PAD).py(6.).child(card);
    match event {
        Event::Commit { oid, headline, author, at } => commit_row(pr, oid, headline, author, *at),
        Event::Comment { author, body, at, url } => {
            padded(card(author, "commented", None, *at, url).child(card_body(body)))
        }
        Event::Review { author, verdict, body, at, url, comments } => {
            let (glyph, color, _) = verdict_look(*verdict);
            let did = match verdict {
                Verdict::Approved => "approved",
                Verdict::ChangesRequested => "requested changes",
                Verdict::Dismissed => "reviewed (dismissed)",
                Verdict::Commented | Verdict::Requested => "reviewed",
            };
            padded(
                card(author, did, Some((glyph, color)), *at, url)
                    .when(!body.trim().is_empty(), |d| d.child(card_body(body)))
                    .when(!comments.is_empty(), |d| d.child(inline_comments(comments))),
            )
        }
    }
}

fn commit_row(pr: &Pr, oid: &str, headline: &str, author: &str, at: u64) -> El {
    div()
        .w_full()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(PAD)
        .py(5.)
        .text_sm()
        .hover(|s| s.bg("surface-hover"))
        .on_click(format!("open-url:{}/commits/{oid}", pr.url))
        .tooltip("Open the commit on GitHub")
        .child(icon("git-branch").size(13.).text_color("text-faint").flex_none())
        .child(text(oid.to_owned()).mono().text_xs().text_color("text-faint").flex_none())
        .child(div().flex_1().min_w_0().truncate().child(headline.to_owned()))
        .child(text(author.to_owned()).text_xs().text_color("text-muted").flex_none())
        .child(text(when(at)).text_xs().text_color("text-faint").flex_none().nowrap())
}

/// A comment or review: who, what they did and when, over its text.
fn card(author: &str, did: &str, mark: Option<(&str, &str)>, at: u64, url: &str) -> El {
    let head = div()
        .flex_row()
        .items_center()
        .gap(6.)
        .px(10.)
        .py(6.)
        .bg("surface")
        .text_sm()
        .when_some(mark, |d, (glyph, color)| d.child(icon(glyph).size(13.).text_color(color)))
        .child(avatar(author))
        .child(text(author.to_owned()).medium())
        .child(text(did.to_owned()).text_color("text-muted"))
        .child(div().flex_1())
        .child(text(when(at)).text_xs().text_color("text-faint").nowrap().when(
            !url.is_empty(),
            |d| {
                d.hover(|s| s.text_color("text"))
                    .on_click(format!("open-url:{url}"))
                    .tooltip("Open on GitHub")
            },
        ));
    div()
        .w_full()
        .flex_col()
        .rounded(8.)
        .border_1()
        .border_color("border")
        .overflow_hidden()
        .child(head)
}

fn card_body(body: &str) -> El {
    div().px(12.).py(8.).text_sm().child(markdown(body.to_owned()))
}

fn inline_comments(comments: &[InlineComment]) -> El {
    div().flex_col().gap(8.).px(12.).py(8.).border_t(1.).border_color("border").children(
        comments.iter().map(|c| {
            let place = match c.line {
                Some(line) => format!("{}:{line}", c.path),
                None => c.path.clone(),
            };
            div()
                .flex_col()
                .gap(4.)
                .pl(10.)
                .border_l(2.)
                .border_color("border-strong")
                .child(text(place).mono().text_xs().text_color("text-muted").truncate())
                .child(div().text_sm().child(markdown(c.body.clone())))
        }),
    )
}

// ---- Code ---------------------------------------------------------------------------

fn code(view: &ViewInfo, key: &Key, pr: &Pr, st: &PrState) -> El {
    let name = key.to_string();
    let files = match &st.files {
        None | Some(Loaded::Loading) => return loading("Listing the changed files…"),
        Some(Loaded::Failed(err)) => return message("Couldn't list the changed files.", Some(err)),
        Some(Loaded::Ready(files)) => files,
    };
    if files.is_empty() {
        return message("No files changed.", None);
    }
    let rows: Vec<String> = (0..files.len())
        .map(|ix| format!("{ix}:{}{}", st.files_rev, if ix == st.file { "*" } else { "" }))
        .collect();
    let more = (pr.changed_files as usize > files.len()).then(|| {
        text(format!("GitHub lists {} of the {} files.", files.len(), pr.changed_files))
            .text_xs()
            .text_color("text-faint")
            .px(12.)
            .py(6.)
    });
    let list_box = div()
        .flex_col()
        .min_h_0()
        .child(div().flex_1().min_h_0().child(list(files_list(&name), rows, false)))
        .when_some(more, El::child);
    let file = files.get(st.file);
    let diff = || {
        diff_pane(
            file,
            st.patches.get(file.map_or("", |f| f.path.as_str())),
            view.width < SIDE_BY_SIDE,
        )
    };
    if view.width >= SIDE_BY_SIDE {
        div()
            .flex_1()
            .min_h_0()
            .flex_row()
            .child(list_box.flex_none().w(FILES_W).border_r(1.).border_color("border"))
            .child(div().flex_1().min_w_0().flex_col().child(diff()))
    } else if st.showing_diff {
        div().flex_1().min_h_0().flex_col().child(diff())
    } else {
        list_box.flex_1()
    }
}

pub fn file_row(file: &FileChange, ix: usize, picked: bool) -> El {
    let (letter, color) = match file.status.as_str() {
        "added" => ("A", "success"),
        "removed" => ("D", "danger"),
        "renamed" => ("R", "info"),
        "copied" => ("C", "info"),
        _ => ("M", "warning"),
    };
    let (dir, base) = file.path.rsplit_once('/').map_or(("", file.path.as_str()), |(d, b)| (d, b));
    div()
        .w_full()
        .h(26.)
        .flex_row()
        .items_center()
        .gap(8.)
        .px(12.)
        .text_xs()
        .when(picked, |d| d.bg("selection"))
        .when(!picked, |d| d.hover(|s| s.bg("surface-hover")))
        .on_click(format!("file:{ix}"))
        .when_some(file.from.as_deref(), |d, from| d.tooltip(format!("Renamed from {from}")))
        .child(text(letter).mono().text_color(color).flex_none())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_row()
                .gap(6.)
                .child(text(base.to_owned()).text_color("text").flex_none())
                .child(div().min_w_0().truncate().text_color("text-faint").child(dir.to_owned())),
        )
        .when(file.additions > 0, |d| {
            d.child(text(format!("+{}", file.additions)).text_color("success").flex_none())
        })
        .when(file.deletions > 0, |d| {
            d.child(text(format!("−{}", file.deletions)).text_color("danger").flex_none())
        })
}

fn diff_pane(file: Option<&FileChange>, patch: Option<&Loaded<Patch>>, narrow: bool) -> El {
    let Some(file) = file else { return message("Pick a file.", None) };
    let head = div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(12.)
        .py(6.)
        .border_b(1.)
        .border_color("border")
        .text_xs()
        .when(narrow, |d| {
            d.child(
                div()
                    .flex_none()
                    .px(6.)
                    .py(2.)
                    .rounded(6.)
                    .text_color("text-muted")
                    .hover(|s| s.bg("surface-hover").text_color("text"))
                    .tooltip("Back to the files")
                    .on_click("back")
                    .child("← Files"),
            )
        })
        .child(sel_text(file.path.clone()).mono().min_w_0().truncate().flex_1())
        .child(text(format!("+{}", file.additions)).text_color("success").flex_none())
        .child(text(format!("−{}", file.deletions)).text_color("danger").flex_none());
    let body = match patch {
        None | Some(Loaded::Loading) => loading("Reading the diff…"),
        Some(Loaded::Failed(err)) => message("No diff to show.", Some(err)),
        Some(Loaded::Ready(patch)) if patch.lines.is_empty() => {
            message("No changes to show in this file.", None)
        }
        Some(Loaded::Ready(patch)) => {
            let rows = (0..patch.lines.len()).map(|ix| format!("{}#{ix}", patch.rev)).collect();
            div()
                .flex_1()
                .min_h_0()
                .flex_col()
                .child(div().flex_1().min_h_0().child(list(
                    format!("diff:{}", patch.rev),
                    rows,
                    false,
                )))
                .when(patch.cut, |d| {
                    d.child(
                        text("The diff is cut short here; GitHub has the rest.")
                            .text_xs()
                            .text_color("text-faint")
                            .px(12.)
                            .py(6.),
                    )
                })
        }
    };
    div().size_full().flex_col().child(head).child(body)
}

pub fn diff_row(line: &DiffLine) -> El {
    let number = |n: Option<u32>| {
        div()
            .flex_none()
            .w(44.)
            .pr(8.)
            .flex_row()
            .justify_end()
            .text_color("text-faint")
            .child(n.map(|n| n.to_string()).unwrap_or_default())
    };
    let (bg, sign, color) = match line.kind {
        LineKind::Added => (Some("diff-add-bg"), "+", "text"),
        LineKind::Removed => (Some("diff-del-bg"), "−", "text"),
        LineKind::Context => (None, " ", "text-muted"),
        LineKind::Hunk => (Some("surface"), "", "text-faint"),
        LineKind::Note => (None, "", "text-faint"),
    };
    let row =
        div().w_full().flex_row().items_start().text_xs().mono().when_some(bg, |d, bg| d.bg(bg));
    match line.kind {
        LineKind::Hunk | LineKind::Note => row
            .py(2.)
            .child(div().px(12.).min_w_0().truncate().text_color(color).child(line.text.clone())),
        _ => {
            row.child(number(line.old))
                .child(number(line.new))
                .child(div().flex_none().w(14.).text_color("text-faint").child(sign))
                .child(
                    div().flex_1().min_w_0().pr(12.).text_color(color).child(
                        if line.text.is_empty() { " ".to_owned() } else { line.text.clone() },
                    ),
                )
        }
    }
}

// ---- Hints ------------------------------------------------------------------------

fn hints(tab: Tab, keys: &Keys) -> El {
    let key = |name: &str| keys_of(keys, name).first().map(|k| key_label(k)).unwrap_or_default();
    let mut parts = vec![
        format!("{} {} {} tabs", key("summary"), key("timeline"), key("code")),
        format!("{} checks", key("checks")),
    ];
    if tab == Tab::Code {
        parts.push(format!("{} {} files", key("next-file"), key("prev-file")));
    }
    parts.extend([
        format!("{} refresh", key("refresh")),
        format!("{} GitHub", key("web")),
        format!("{} another", key("other")),
    ]);
    div()
        .flex_none()
        .px(PAD)
        .py(5.)
        .border_t(1.)
        .border_color("border")
        .text_xs()
        .text_color("text-faint")
        .truncate()
        .child(parts.join("  ·  "))
}

fn key_label(key: &str) -> String {
    match key {
        "enter" => "↩".into(),
        "backspace" => "⌫".into(),
        other => other.to_owned(),
    }
}

// ---- Numbers ------------------------------------------------------------------------

/// "1 file", "204 files".
fn plural(n: u64, what: &str) -> String {
    if n == 1 { format!("1 {what}") } else { format!("{} {what}s", group(n)) }
}

/// 89885 → "89,885".
fn group(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(group(0), "0");
        assert_eq!(group(473), "473");
        assert_eq!(group(89_885), "89,885");
        assert_eq!(group(1_234_567), "1,234,567");
        assert_eq!(plural(1, "file"), "1 file");
        assert_eq!(plural(204, "file"), "204 files");
    }
}
