//! Drawing a pull request: the header, the tabs and what each shows, and
//! the box that asks which pull request to show.

use std::collections::HashSet;

use hal_sdk::*;

use crate::{
    Loaded, MutationKind, Overlay, Patch, PrState, PrUi, Tab,
    gh::{
        CheckState, DiffLine, Event, FileChange, InlineComment, Key, LineKind, MergeMethod,
        Mergeable, Pr, ReviewKind, ReviewThread, State, Verdict,
    },
    keys_of, when,
};

/// Extra app context for drawing a pull request (keys, linked thread, candidate projects).
pub struct PrContext<'a> {
    pub keys: &'a [(&'static str, Vec<String>)],
    /// Linked thread from the cached map: `(id, display title)`.
    pub linked_thread: Option<&'a (String, String)>,
    /// Candidate local project folders for starting a worktree thread:
    /// `(path, name)`, with the repository's own checkout first.
    pub projects: Vec<(String, String)>,
    /// Whether this PR is watched for submitted-review notifications (`None`
    /// for merged/closed PRs where the toggle isn't shown).
    pub watching: Option<bool>,
}

/// Input id for the Timeline's comment box in `pane_key`.
pub fn comment_input_id(pane_key: &str) -> String {
    format!("pr-comment-{pane_key}")
}

/// Input id for the review composer in `pane_key`.
pub fn review_input_id(pane_key: &str) -> String {
    format!("pr-review-{pane_key}")
}

/// Panes at least this wide show the changed files beside the picked
/// file's diff; narrower ones show one or the other.
const SIDE_BY_SIDE: f32 = 900.;
const FILES_W: f32 = 320.;
const PAD: f32 = 16.;

pub fn files_list(pane_key: &str, name: &str) -> String {
    format!("files:{pane_key}:{name}")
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

// ---- The pull request -----------------------------------------------------------

pub fn pr(
    view: &ViewInfo,
    pane_key: &str,
    key: &Key,
    st: &PrState,
    ui: &PrUi,
    ctx: &PrContext<'_>,
) -> El {
    let Some(pr) = &st.pr else {
        let head = div().px(PAD).pt(14.).child(
            text(format!("{} #{}", key.slug(), key.number)).text_sm().text_color("text-muted"),
        );
        return div().size_full().flex_col().child(head).child(match &st.error {
            Some(error) => message("Couldn't read the pull request.", Some(error)),
            None => loading("Reading the pull request…"),
        });
    };
    let body = match ui.tab {
        Tab::Summary => summary(pane_key, key, pr, ui),
        Tab::Timeline => timeline(pane_key, key, pr, st, ui),
        Tab::Code => code(view, pane_key, key, pr, st, ui),
    };
    let bar = action_bar(key, pr, st, ui, ctx);
    let overlay_panel = match &ui.overlay {
        Some(Overlay::Review) if pr.can_review() => Some(review_card(pane_key, st, ui)),
        Some(Overlay::Merge { head_oid }) if pr.can_merge() => {
            Some(merge_card(key, pr, st, ui, head_oid))
        }
        Some(Overlay::Resolve) if pr.has_conflicts() => Some(resolve_card(key, pr, ctx)),
        Some(Overlay::ReviewThread) if pr.state.is_open() => Some(review_thread_card(key, ctx)),
        _ => None,
    };
    let action_err = st.action_error.as_deref().map(|err| {
        div()
            .flex_none()
            .px(PAD)
            .py(6.)
            .flex_row()
            .items_center()
            .gap(6.)
            .bg("danger-soft")
            .border_b(1.)
            .border_color("border")
            .text_xs()
            .child(icon("alert").size(12.).text_color("danger").flex_none())
            .child(div().flex_1().min_w_0().child(sel_text(err.to_owned()).text_color("text")))
            .child(icon_button("x").tooltip("Dismiss").on_click("dismiss-error"))
    });
    div()
        .size_full()
        .flex_col()
        .child(header(key, pr, st, ctx))
        .when_some(bar, El::child)
        .when_some(overlay_panel, El::child)
        .when_some(action_err, El::child)
        .child(tabs(pr, ui))
        .when(ui.checks_open, |d| d.child(checks(pane_key, pr)))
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
        .child(hints(pr, ui.tab, ctx))
}

fn header(key: &Key, pr: &Pr, st: &PrState, ctx: &PrContext<'_>) -> El {
    // The pane's title names it (owner/repo#n): the header doesn't repeat it.
    let web = icon_button("external-link").tooltip("Open on GitHub (o)").on_click("web");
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
    let notify = ctx.watching.map(|on| {
        let tip = if on {
            "Review notifications on — click to mute"
        } else {
            "Review notifications off — click to watch"
        };
        icon_button(if on { "bell" } else { "bell-off" })
            .tooltip(tip)
            .when(on, |d| d.text_color("accent"))
            .on_click("toggle-notify")
    });
    // Labeled: an arrow alone didn't say where it goes.
    let to_list = div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(6.)
        .pl(6.)
        .pr(10.)
        .py(4.)
        .rounded(6.)
        .text_sm()
        .text_color("text-muted")
        .hover(|s| s.bg("surface-hover").text_color("text"))
        .tooltip("Back to the list of pull requests (/)")
        .on_click("other")
        .child(icon("arrow-left").size(14.))
        .child("All pull requests");
    let refresh = if st.asked {
        div().size(24.).flex_row().items_center().justify_center().child(spinner())
    } else {
        icon_button("refresh").tooltip("Refresh (r)").on_click("refresh")
    };
    let top = div()
        .flex_row()
        .items_center()
        .gap(6.)
        .child(to_list)
        .child(div().flex_1())
        .when_some(conflicts, El::child)
        .child(state_pill(pr.state))
        .when_some(notify, El::child)
        .child(refresh)
        .child(web);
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

// ---- Review, merge and conflict actions ---------------------------------------------

fn action_bar(key: &Key, pr: &Pr, st: &PrState, ui: &PrUi, ctx: &PrContext<'_>) -> Option<El> {
    let can_review = pr.can_review();
    let can_merge = pr.can_merge();
    let conflicts = pr.has_conflicts();
    let thread_action = ctx.linked_thread.is_some() || pr.state.is_open();
    if !can_review && !can_merge && !conflicts && !thread_action {
        return None;
    }
    let busy = st.mutating.is_some();
    let review_open = matches!(ui.overlay, Some(Overlay::Review));
    let merge_open = matches!(ui.overlay, Some(Overlay::Merge { .. }));
    let resolve_open = matches!(ui.overlay, Some(Overlay::Resolve));
    let review_thread_open = matches!(ui.overlay, Some(Overlay::ReviewThread));
    let submitting_review =
        st.mutating.as_ref().is_some_and(|m| matches!(m.kind, MutationKind::Review(_)));
    let review_btn = |kind: ReviewKind, glyph: &str, color: &str| {
        let on = review_open && ui.review_kind == kind;
        let spinning = submitting_review && ui.review_kind == kind;
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(5.)
            .px(8.)
            .py(4.)
            .rounded(6.)
            .text_xs()
            .medium()
            .border_1()
            .border_color(if on { color } else { "border" })
            .when(on, |d| d.bg("surface-raised").text_color("text"))
            .when(!on, |d| {
                d.bg("surface")
                    .text_color("text-muted")
                    .hover(|s| s.bg("surface-hover").text_color("text"))
            })
            .when(!busy, |d| d.on_click(format!("review:{}", kind.name())))
            .when(spinning, |d| d.child(spinner()))
            .when(!spinning, |d| d.child(icon(glyph).size(12.).text_color(color)))
            .child(if spinning { "Submitting…" } else { kind.label() })
    };
    let thread_btn = match ctx.linked_thread {
        Some((thread_id, title)) => Some(
            div()
                .flex_none()
                .max_w(210.)
                .flex_row()
                .items_center()
                .gap(5.)
                .pl(8.)
                .pr(4.)
                .py(4.)
                .rounded(6.)
                .text_xs()
                .bg("surface")
                .border_1()
                .border_color("border")
                .text_color("text-muted")
                .hover(|s| s.bg("surface-hover").text_color("text"))
                .tooltip(format!("Open linked thread: {title} (t)"))
                .on_click("open-linked-thread")
                .child(icon("message").size(12.).text_color("accent").flex_none())
                .child(text(title.clone()).truncate())
                .child(
                    div()
                        .flex_none()
                        .p(2.)
                        .rounded(4.)
                        .text_color("text-faint")
                        .hover(|s| s.bg("surface-raised").text_color("text"))
                        .tooltip("Unlink thread from this pull request")
                        .on_click(format!("unlink-thread:{thread_id}|{key}"))
                        .child(icon("x").size(10.)),
                ),
        ),
        None if pr.state.is_open() => Some(
            div()
                .flex_none()
                .flex_row()
                .items_center()
                .gap(5.)
                .px(8.)
                .py(4.)
                .rounded(6.)
                .text_xs()
                .border_1()
                .border_color(if review_thread_open { "accent" } else { "border" })
                .when(review_thread_open, |d| d.bg("surface-raised").text_color("text"))
                .when(!review_thread_open, |d| {
                    d.bg("surface")
                        .text_color("text-muted")
                        .hover(|s| s.bg("surface-hover").text_color("text"))
                })
                .tooltip("Start a worktree thread that runs `gh pr checkout` (t)")
                .on_click("review-in-thread")
                .child(icon("plus").size(12.).text_color("accent").flex_none())
                .child("Review in thread"),
        ),
        None => None,
    };
    let resolve_btn = conflicts.then(|| {
        let tip = match ctx.linked_thread {
            Some((_, title)) => format!("Send conflict resolution to “{title}”"),
            None => "Send conflict resolution to a linked thread, or start one".to_owned(),
        };
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(5.)
            .px(8.)
            .py(4.)
            .rounded(6.)
            .text_xs()
            .medium()
            .border_1()
            .border_color("danger")
            .when(resolve_open, |d| d.bg("danger-soft"))
            .when(!resolve_open, |d| d.hover(|s| s.bg("danger-soft")))
            .text_color("danger")
            .tooltip(tip)
            .on_click("resolve-conflicts")
            .child(icon("alert").size(12.))
            .child("Resolve conflicts")
    });
    let merge_btn = can_merge.then(|| {
        let merging =
            st.mutating.as_ref().is_some_and(|m| matches!(m.kind, MutationKind::Merge(_)));
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(5.)
            .px(10.)
            .py(4.)
            .rounded(6.)
            .text_xs()
            .medium()
            .border_1()
            .border_color(if merge_open { "accent" } else { "success" })
            .when(merge_open, |d| d.bg("surface-raised").text_color("text"))
            .when(!merge_open, |d| {
                d.bg("surface").text_color("success").hover(|s| s.bg("surface-hover"))
            })
            .tooltip("Merge pull request (asks to confirm)")
            .when(!busy, |d| d.on_click("merge"))
            .when(merging, |d| d.child(spinner()))
            .when(!merging, |d| d.child(icon("git-branch").size(12.)))
            .child(if merging { "Merging…" } else { "Merge…" })
    });
    Some(
        div()
            .flex_none()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(6.)
            .px(PAD)
            .py(8.)
            .border_b(1.)
            .border_color("border")
            .when(can_review, |d| {
                d.child(review_btn(ReviewKind::Approve, "circle-check", "success"))
                    .child(review_btn(ReviewKind::RequestChanges, "circle-x", "danger"))
                    .child(review_btn(ReviewKind::Comment, "message", "text-muted"))
            })
            .child(div().flex_1())
            .when_some(thread_btn, El::child)
            .when_some(resolve_btn, El::child)
            .when_some(merge_btn, El::child),
    )
}

fn review_card(pane_key: &str, st: &PrState, ui: &PrUi) -> El {
    let submitting =
        st.mutating.as_ref().is_some_and(|m| matches!(m.kind, MutationKind::Review(_)));
    let busy = st.mutating.is_some();
    let placeholder = match ui.review_kind {
        ReviewKind::Approve => "Optional review comment…",
        ReviewKind::RequestChanges => "Explain the changes requested…",
        ReviewKind::Comment => "Write a review comment…",
    };
    let placeholder = format!(
        "{placeholder} ({} to submit, {} newline)",
        hal_sdk::util::pretty_keys("cmd-enter"),
        hal_sdk::util::pretty_keys("shift-enter"),
    );
    let submit_color = match ui.review_kind {
        ReviewKind::Approve => "success",
        ReviewKind::RequestChanges => "danger",
        ReviewKind::Comment => "accent",
    };
    let submit_label = if submitting {
        "Submitting…"
    } else {
        match ui.review_kind {
            ReviewKind::Approve => "Submit approval",
            ReviewKind::RequestChanges => "Request changes",
            ReviewKind::Comment => "Submit review",
        }
    };
    let can_send = !busy && (!ui.review_kind.needs_body() || !ui.review_draft.trim().is_empty());
    div()
        .flex_none()
        .flex_col()
        .gap(8.)
        .px(PAD)
        .py(10.)
        .bg("surface")
        .border_b(1.)
        .border_color("border")
        .child(
            div()
                .px(10.)
                .py(6.)
                .rounded(8.)
                .bg("app-bg")
                .border_1()
                .border_color("border-strong")
                .text_sm()
                .child(
                    text_input(review_input_id(pane_key), placeholder).max_lines(6).intercept(&[
                        "cmd-enter",
                        "ctrl-enter",
                        "escape",
                    ]),
                ),
        )
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(
                    text(format!(
                        "{} submit  ·  Esc cancel",
                        hal_sdk::util::pretty_keys("cmd-enter")
                    ))
                    .text_xs()
                    .text_color("text-faint"),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .px(10.)
                        .py(4.)
                        .rounded(6.)
                        .text_xs()
                        .text_color(if busy { "text-faint" } else { "text-muted" })
                        .when(!busy, |d| {
                            d.hover(|s| s.bg("surface-hover").text_color("text"))
                                .on_click("review-cancel")
                        })
                        .child("Cancel"),
                )
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(6.)
                        .px(10.)
                        .py(4.)
                        .rounded(6.)
                        .text_xs()
                        .medium()
                        .border_1()
                        .border_color(if can_send { submit_color } else { "border" })
                        .text_color(if can_send { submit_color } else { "text-faint" })
                        .when(can_send, |d| {
                            d.hover(|s| s.bg("surface-hover")).on_click("review-submit")
                        })
                        .when(submitting, |d| d.child(spinner()))
                        .child(submit_label),
                ),
        )
}

fn merge_card(key: &Key, pr: &Pr, st: &PrState, ui: &PrUi, head_oid: &str) -> El {
    let merging = st.mutating.as_ref().is_some_and(|m| matches!(m.kind, MutationKind::Merge(_)));
    let busy = st.mutating.is_some();
    let chosen = ui
        .merge_method
        .filter(|m| pr.merge_methods.allows(*m))
        .or_else(|| pr.merge_methods.first())
        .unwrap_or(MergeMethod::Merge);
    let head_moved = !head_oid.is_empty() && !pr.head_oid.is_empty() && pr.head_oid != head_oid;
    let (running, failed, _) = pr.check_counts();
    let check_note = if head_moved {
        Some((
            "New commits were pushed while confirming. Cancel and review before merging."
                .to_owned(),
            "danger",
        ))
    } else if failed > 0 {
        Some((format!("{} failed.", plural(failed as u64, "check")), "danger"))
    } else if running > 0 {
        Some((format!("{} still running.", plural(running as u64, "check")), "warning"))
    } else {
        None
    };
    let methods = MergeMethod::ALL.into_iter().filter(|m| pr.merge_methods.allows(*m)).map(|m| {
        let on = m == chosen;
        div()
            .flex_none()
            .px(8.)
            .py(4.)
            .rounded(6.)
            .text_xs()
            .border_1()
            .border_color(if on { "accent" } else { "border" })
            .when(on, |d| d.bg("surface-raised").text_color("text").medium())
            .when(!on, |d| {
                d.text_color("text-muted").hover(|s| s.bg("surface-hover").text_color("text"))
            })
            .on_click(format!("merge-method:{}", m.name()))
            .child(m.label())
    });
    let short_oid: String = head_oid.chars().take(7).collect();
    div()
        .flex_none()
        .flex_col()
        .gap(8.)
        .px(PAD)
        .py(10.)
        .bg("surface")
        .border_b(1.)
        .border_color("border")
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(text(format!("Merge #{} into {}?", key.number, pr.base)).text_sm().medium())
                .when(!short_oid.is_empty(), |d| {
                    d.child(text(short_oid).mono().text_xs().text_color("text-faint"))
                }),
        )
        .when_some(check_note, |d, (note, color)| {
            d.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .text_xs()
                    .text_color(color)
                    .child(icon("alert").size(12.))
                    .child(note),
            )
        })
        .child(div().flex_row().flex_wrap().gap(6.).children(methods))
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(text("Merging can't be undone.").text_xs().text_color("text-faint"))
                .child(div().flex_1())
                .child(
                    div()
                        .px(10.)
                        .py(4.)
                        .rounded(6.)
                        .text_xs()
                        .text_color(if busy { "text-faint" } else { "text-muted" })
                        .when(!busy, |d| {
                            d.hover(|s| s.bg("surface-hover").text_color("text"))
                                .on_click("merge-cancel")
                        })
                        .child("Cancel"),
                )
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(6.)
                        .px(10.)
                        .py(4.)
                        .rounded(6.)
                        .text_xs()
                        .medium()
                        .border_1()
                        .border_color(if head_moved { "border" } else { "success" })
                        .bg("surface-raised")
                        .text_color(if head_moved { "text-faint" } else { "success" })
                        .when(!busy && !head_moved, |d| {
                            d.hover(|s| s.bg("surface-hover")).on_click("merge-confirm")
                        })
                        .when(merging, |d| d.child(spinner()))
                        .child(if merging {
                            "Merging…".to_owned()
                        } else {
                            format!("Confirm {}", chosen.label().to_lowercase())
                        }),
                ),
        )
}

fn resolve_card(key: &Key, pr: &Pr, ctx: &PrContext<'_>) -> El {
    project_picker_card(
        format!("No thread is linked to #{} ({}).", key.number, pr.head),
        format!(
            "Start a worktree thread to check out #{}, merge {} and resolve conflicts:",
            key.number, pr.base
        ),
        "Open this repository as a project first, then start a thread to resolve conflicts.",
        &ctx.projects,
        "resolve-start",
        "resolve-cancel",
        false,
    )
}

fn review_thread_card(key: &Key, ctx: &PrContext<'_>) -> El {
    project_picker_card(
        format!("Review #{} in a new worktree thread", key.number),
        format!("Pick a project folder to run `gh pr checkout {}` in:", key.number),
        "Open this repository as a project first, then start a review thread.",
        &ctx.projects,
        "review-thread-start",
        "review-thread-cancel",
        false,
    )
}

/// Shared inline project-picker card for starting a worktree thread (used by
/// Resolve conflicts, PR-pane Review in thread, and the list's Review button).
pub(crate) fn project_picker_card(
    title: String,
    prompt: String,
    empty_msg: &str,
    projects: &[(String, String)],
    start_verb: &str,
    cancel_action: &str,
    boxed: bool,
) -> El {
    let mut card = div().flex_none().flex_col().gap(8.).bg("surface");
    card = if boxed {
        card.p(10.).rounded(8.).border_1().border_color("border")
    } else {
        card.px(PAD).py(10.).border_b(1.).border_color("border")
    };
    card = card.child(text(title).text_sm().medium());
    if projects.is_empty() {
        card = card.child(text(empty_msg.to_owned()).text_xs().text_color("text-muted"));
    } else {
        card = card.child(text(prompt).text_xs().text_color("text-muted")).child(
            div().flex_row().flex_wrap().gap(6.).children(projects.iter().map(|(path, name)| {
                div()
                    .flex_row()
                    .items_center()
                    .gap(5.)
                    .px(10.)
                    .py(4.)
                    .rounded(6.)
                    .text_xs()
                    .medium()
                    .border_1()
                    .border_color("accent")
                    .bg("surface-raised")
                    .text_color("text")
                    .hover(|s| s.bg("surface-hover"))
                    .tooltip(path.clone())
                    .on_click(format!("{start_verb}:{path}"))
                    .child(icon("plus").size(12.).text_color("accent"))
                    .child(format!("Start in {name}"))
            })),
        );
    }
    card.child(
        div().flex_row().justify_end().child(
            div()
                .px(10.)
                .py(4.)
                .rounded(6.)
                .text_xs()
                .text_color("text-muted")
                .hover(|s| s.bg("surface-hover").text_color("text"))
                .on_click(cancel_action.to_owned())
                .child("Cancel"),
        ),
    )
}

fn tabs(pr: &Pr, ui: &PrUi) -> El {
    let unresolved = pr.unresolved_threads();
    let segments = Tab::ALL.iter().map(|(tab, label)| {
        let on = *tab == ui.tab;
        div()
            .px(12.)
            .py(4.)
            .rounded(6.)
            .text_sm()
            .when(on, |d| d.bg("surface-raised").text_color("text").medium())
            .when(!on, |d| d.text_color("text-muted").hover(|s| s.text_color("text")))
            .on_click(format!("tab:{}", tab.name()))
            .flex_row()
            .items_center()
            .gap(5.)
            .child(*label)
            .when(*tab == Tab::Timeline && unresolved > 0, |d| {
                // Counted among the threads fetched: more may be unresolved.
                let partial = pr.threads_total > pr.threads.len() as u64;
                d.child(
                    text(format!("{unresolved}{}", if partial { "+" } else { "" }))
                        .px(5.)
                        .rounded_full()
                        .bg(faded("warning", 0.25))
                        .text_xs()
                        .text_color("text")
                        .tooltip(format!("{} unresolved", plural(unresolved as u64, "thread"))),
                )
            })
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
        .when_some(checks_summary(pr, ui.checks_open), El::child)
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

fn checks(pane_key: &str, pr: &Pr) -> El {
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
        .id(format!("checks:{pane_key}"))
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

fn summary(pane_key: &str, key: &Key, pr: &Pr, ui: &PrUi) -> El {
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
        .child(icon(if ui.body_folded { "chevron-right" } else { "chevron-down" }).size(12.));
    let body = if pr.body.trim().is_empty() {
        text("No description.").text_sm().text_color("text-faint")
    } else {
        web_markdown(pr.body.clone())
    };
    div()
        .id(format!("summary:{pane_key}:{key}"))
        .flex_1()
        .min_h_0()
        .scroll_y()
        .px(PAD)
        .py(12.)
        .flex_col()
        .gap(12.)
        .child(field("Reviewers", reviewers).flex_none())
        .child(field("Labels", labels).flex_none())
        .when_some(threads_summary(pr), |d, threads| d.child(field("Threads", threads).flex_none()))
        .child(description.flex_none())
        .when(!ui.body_folded, |d| d.child(div().flex_none().child(body)))
}

/// "2 unresolved · 32 resolved" for the Summary; `None` without threads.
fn threads_summary(pr: &Pr) -> Option<El> {
    if pr.threads.is_empty() {
        return None;
    }
    let unresolved = pr.unresolved_threads();
    let resolved = pr.threads.len() - unresolved;
    let part = |glyph: &str, color: &str, label: String| {
        div()
            .flex_row()
            .items_center()
            .gap(5.)
            .child(icon(glyph).size(12.).text_color(color))
            .child(label)
    };
    Some(
        div()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(12.)
            .py(2.)
            .hover(|s| s.text_color("text"))
            .on_click("tab:timeline")
            .tooltip("Show them in the Timeline")
            .when(unresolved > 0, |d| {
                d.child(part("message", "warning", format!("{unresolved} unresolved")))
            })
            .when(resolved > 0, |d| {
                d.child(part("circle-check", "success", format!("{resolved} resolved")))
            })
            .when(pr.threads_total > pr.threads.len() as u64, |d| {
                d.child(
                    text(format!(
                        "of the first {}; GitHub has {}",
                        pr.threads.len(),
                        pr.threads_total
                    ))
                    .text_xs()
                    .text_color("text-faint"),
                )
            }),
    )
}

/// (icon, color, what it means) for a reviewer's verdict.
pub(crate) fn verdict_look(verdict: Verdict) -> (&'static str, &'static str, &'static str) {
    match verdict {
        Verdict::Requested => ("circle-dashed", "warning", "Review requested"),
        Verdict::Approved => ("circle-check", "success", "Approved"),
        Verdict::ChangesRequested => ("circle-x", "danger", "Requested changes"),
        Verdict::Commented => ("message", "text-muted", "Commented"),
        Verdict::Dismissed => ("circle", "text-faint", "Review dismissed"),
    }
}

// ---- Timeline -----------------------------------------------------------------------

/// The timeline: a comment box on top (on every PR), then a list whose rows
/// are drawn as they scroll into view and kept until the pull request read
/// differs (`timeline_rev`).
fn timeline(pane_key: &str, key: &Key, pr: &Pr, st: &PrState, ui: &PrUi) -> El {
    let posting = st.mutating.as_ref().is_some_and(|m| matches!(m.kind, MutationKind::Comment));
    let can_post = st.mutating.is_none() && !ui.comment_draft.trim().is_empty();
    let comment_box = div()
        .flex_none()
        .flex_col()
        .gap(6.)
        .px(PAD)
        .py(10.)
        .border_b(1.)
        .border_color("border")
        .child(
            div()
                .px(10.)
                .py(6.)
                .rounded(8.)
                .bg("surface")
                .border_1()
                .border_color("border-strong")
                .text_sm()
                .child(
                    text_input(
                        comment_input_id(pane_key),
                        format!(
                            "Write a comment… ({} to post, {} newline)",
                            hal_sdk::util::pretty_keys("enter"),
                            hal_sdk::util::pretty_keys("shift-enter")
                        ),
                    )
                    .max_lines(6)
                    .intercept(&["cmd-enter", "ctrl-enter", "escape"]),
                ),
        )
        .child(
            div().flex_row().items_center().gap(8.).child(div().flex_1()).child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .px(10.)
                    .py(4.)
                    .rounded(6.)
                    .text_xs()
                    .medium()
                    .border_1()
                    .border_color(if can_post { "accent" } else { "border" })
                    .text_color(if can_post { "text" } else { "text-faint" })
                    .when(can_post, |d| {
                        d.bg("surface").hover(|s| s.bg("surface-hover")).on_click("comment-submit")
                    })
                    .when(posting, |d| d.child(spinner()))
                    .child(if posting { "Posting…" } else { "Comment" }),
            ),
        );
    let body = if pr.timeline.is_empty() {
        message("Nothing has happened yet.", None)
    } else {
        let any_expanded = !ui.expanded_comments.is_empty();
        let mut rows: Vec<String> = pr
            .timeline
            .iter()
            .enumerate()
            .map(|(ix, ev)| {
                let open = any_expanded
                    && comment_key(ev).is_some_and(|k| ui.expanded_comments.contains(k.as_ref()));
                // Each thread folded or unfolded in an open card changes this
                // count by one, so its row is drawn again.
                let flips = match ev {
                    Event::Review { id, .. } if open => pr
                        .threads_of(id)
                        .filter(|t| ui.expanded_comments.contains(&thread_key(t)))
                        .count(),
                    _ => 0,
                };
                timeline_row_key(st.timeline_rev, ix, open, flips)
            })
            .collect();
        if pr.timeline_total > pr.timeline.len() as u64 {
            rows.push(format!("{}#{OLDER}", st.timeline_rev));
        }
        div().flex_1().min_h_0().py(4.).child(list(
            format!("timeline:{pane_key}:{key}"),
            rows,
            false,
        ))
    };
    div().flex_1().min_h_0().flex_col().child(comment_box).child(body)
}

/// `flips`: how many of an open card's threads are folded or unfolded
/// against their default.
fn timeline_row_key(rev: u64, ix: usize, expanded: bool, flips: usize) -> String {
    match (expanded, flips) {
        (false, _) => format!("{rev}#{ix}"),
        (true, 0) => format!("{rev}#{ix}:open"),
        (true, n) => format!("{rev}#{ix}:open:{n}"),
    }
}

/// Parse a row key produced by [`timeline_row_key`] into `(index, expanded)`.
pub fn parse_timeline_row_key(key: &str) -> Option<(usize, bool)> {
    let row = key.rsplit('#').next()?;
    let (ix_str, expanded) = match row.split_once(":open") {
        Some((ix, _)) => (ix, true),
        None => (row, false),
    };
    Some((ix_str.parse().ok()?, expanded))
}

/// Kept with the expanded comments, this key folds or unfolds `thread`
/// against its default: resolved threads start folded, the rest open. It
/// names the state it was set in, so a thread resolved or reopened since
/// goes back to its new default rather than to the opposite of it.
pub fn thread_key(thread: &ReviewThread) -> String {
    let state = if thread.resolved { "resolved" } else { "open" };
    format!("thread:{}:{state}", thread.id)
}

/// Stable, position-independent key for a collapsible timeline card (`Comment`
/// or `Review` with a body or inline comments). `None` for commits and bodyless
/// reviews.
pub fn comment_key(event: &Event) -> Option<std::borrow::Cow<'_, str>> {
    use std::borrow::Cow;
    match event {
        Event::Commit { .. } => None,
        Event::Comment { author, body, at, url } => {
            if body.trim().is_empty() {
                return None;
            }
            Some(if !url.is_empty() {
                Cow::Borrowed(url.as_str())
            } else {
                Cow::Owned(format!("c:{author}@{at}:{}", body.len()))
            })
        }
        Event::Review { author, body, at, url, comments, .. } => {
            if body.trim().is_empty() && comments.is_empty() {
                return None;
            }
            Some(if !url.is_empty() {
                Cow::Borrowed(url.as_str())
            } else {
                Cow::Owned(format!("r:{author}@{at}:{}:{}", body.len(), comments.len()))
            })
        }
    }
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

/// One row of the timeline. Comments and reviews with a body or inline
/// comments start collapsed (header only) and expand on click.
/// `flipped` holds the [`thread_key`]s folded or unfolded against their
/// default.
pub fn event(pr: &Pr, event: &Event, expanded: bool, flipped: &HashSet<String>) -> El {
    // A list row isn't bounded in width: give it the list's, so long
    // lines wrap or truncate.
    let padded = |card: El| div().w_full().px(PAD).py(6.).child(card);
    let key = comment_key(event);
    let open = expanded && key.is_some();
    match event {
        Event::Commit { oid, headline, author, at } => commit_row(pr, oid, headline, author, *at),
        Event::Comment { author, body, at, url } => padded(
            card(CardHead {
                author,
                did: "commented",
                mark: None,
                extra: None,
                at: *at,
                url,
                toggle: key.as_deref().map(|k| (k, open)),
            })
            .when(open, |d| d.child(card_body(body))),
        ),
        Event::Review { id, author, verdict, body, at, url, comments } => {
            let (glyph, color, _) = verdict_look(*verdict);
            let threads: Vec<&ReviewThread> = pr.threads_of(id).collect();
            let started = threads.iter().filter(|t| t.review() == id).count();
            let replies = threads.len() - started;
            let did = match verdict {
                Verdict::Approved => "approved",
                Verdict::ChangesRequested => "requested changes",
                Verdict::Dismissed => "reviewed (dismissed)",
                Verdict::Commented if started == 0 && replies > 0 && body.trim().is_empty() => {
                    "replied"
                }
                Verdict::Commented | Verdict::Requested => "reviewed",
            };
            // Comments no thread holds (GitHub listed only the first threads).
            let in_threads: HashSet<&str> =
                threads.iter().flat_map(|t| &t.comments).map(|c| c.id.as_str()).collect();
            let loose: Vec<&InlineComment> =
                comments.iter().filter(|c| !in_threads.contains(c.id.as_str())).collect();
            let extra = review_extra(&threads[..started], replies, loose.len());
            padded(
                card(CardHead {
                    author,
                    did,
                    mark: Some((glyph, color)),
                    extra,
                    at: *at,
                    url,
                    toggle: key.as_deref().map(|k| (k, open)),
                })
                .when(open && !body.trim().is_empty(), |d| d.child(card_body(body)))
                .when(open && !threads.is_empty(), |d| {
                    d.child(div().flex_col().border_t(1.).border_color("border").children(
                        threads.iter().map(|t| {
                            let folded = t.resolved != flipped.contains(&thread_key(t));
                            review_thread(t, folded)
                        }),
                    ))
                })
                .when(open && !loose.is_empty(), |d| d.child(inline_comments(&loose))),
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

struct CardHead<'a> {
    author: &'a str,
    did: &'a str,
    mark: Option<(&'static str, &'static str)>,
    extra: Option<String>,
    at: u64,
    url: &'a str,
    toggle: Option<(&'a str, bool)>,
}

/// A comment or review: who, what they did and when, over its text.
fn card(h: CardHead<'_>) -> El {
    let head = div()
        .flex_row()
        .items_center()
        .gap(6.)
        .px(10.)
        .py(6.)
        .bg("surface")
        .text_sm()
        .when_some(h.toggle, |d, (key, open)| {
            d.hover(|s| s.bg("surface-hover"))
                .on_click(format!("toggle-comment:{key}"))
                .tooltip(if open { "Collapse" } else { "Expand" })
                .child(
                    icon(if open { "chevron-down" } else { "chevron-right" })
                        .size(12.)
                        .text_color("text-faint")
                        .flex_none(),
                )
        })
        .when_some(h.mark, |d, (glyph, color)| d.child(icon(glyph).size(13.).text_color(color)))
        .child(avatar(h.author))
        .child(text(h.author.to_owned()).medium())
        .child(text(h.did.to_owned()).text_color("text-muted"))
        .when_some(h.extra, |d, note| {
            d.child(text(note).text_xs().text_color("text-faint").nowrap())
        })
        .child(div().flex_1())
        .child(text(when(h.at)).text_xs().text_color("text-faint").nowrap().when(
            !h.url.is_empty(),
            |d| {
                d.hover(|s| s.text_color("text"))
                    .on_click(format!("open-url:{}", h.url))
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
    div().px(12.).py(8.).text_sm().child(web_markdown(body.to_owned()))
}

/// What a review card's header says about its threads: "· 3 threads, 1
/// unresolved", "· 2 replies", or the inline comments no thread holds.
fn review_extra(started: &[&ReviewThread], replies: usize, loose: usize) -> Option<String> {
    let mut parts = Vec::new();
    if !started.is_empty() {
        let unresolved = started.iter().filter(|t| !t.resolved).count();
        parts.push(match unresolved {
            0 if started.len() == 1 => "1 thread, resolved".to_owned(),
            0 => format!("{}, all resolved", plural(started.len() as u64, "thread")),
            n => format!("{}, {n} unresolved", plural(started.len() as u64, "thread")),
        });
    }
    if replies > 0 {
        parts.push(if replies == 1 { "1 reply".to_owned() } else { format!("{replies} replies") });
    }
    if loose > 0 {
        parts.push(plural(loose as u64, "inline comment"));
    }
    (!parts.is_empty()).then(|| format!("· {}", parts.join(" · ")))
}

/// One conversation on the diff: where it is and whether it's settled, then
/// its comments, oldest first. Folded, just the first line.
fn review_thread(t: &ReviewThread, folded: bool) -> El {
    let (glyph, color, tip) = if t.resolved {
        let tip = if t.resolved_by.is_empty() {
            "Resolved".to_owned()
        } else {
            format!("Resolved by {}", t.resolved_by)
        };
        ("circle-check", "success", tip)
    } else {
        ("message", "warning", "Unresolved".to_owned())
    };
    let more = t.comments_total.max(t.comments.len() as u64).saturating_sub(1);
    let head = div()
        .flex_row()
        .items_center()
        .gap(6.)
        .text_xs()
        .hover(|s| s.bg("surface-hover"))
        .on_click(format!("toggle-comment:{}", thread_key(t)))
        .tooltip(if folded { "Show the conversation" } else { "Fold the conversation" })
        .px(12.)
        .py(5.)
        .child(
            icon(if folded { "chevron-right" } else { "chevron-down" })
                .size(11.)
                .text_color("text-faint")
                .flex_none(),
        )
        .child(icon(glyph).size(12.).text_color(color).flex_none().tooltip(tip.clone()))
        .child(text(t.place()).mono().text_color("text-muted").truncate().min_w_0())
        .when(t.outdated, |d| {
            d.child(
                text("Outdated")
                    .px(5.)
                    .rounded(4.)
                    .border_1()
                    .border_color("border-strong")
                    .text_color("text-faint")
                    .flex_none()
                    .tooltip("The code it's on has changed since"),
            )
        })
        .child(div().flex_1())
        .when(folded && more > 0, |d| {
            let replies = if more == 1 { "1 reply".to_owned() } else { format!("{more} replies") };
            d.child(text(replies).text_color("text-faint").flex_none().nowrap())
        })
        .when(t.resolved, |d| d.child(text(tip).text_color("text-faint").flex_none().nowrap()));
    let thread = div().flex_col().child(head);
    if folded {
        return thread;
    }
    let shown = t.comments.len() as u64;
    thread
        .child(div().flex_col().gap(8.).pl(30.).pr(12.).pb(8.).children(
            t.comments.iter().enumerate().map(|(ix, c)| {
                let who = div()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .text_xs()
                    .child(avatar(&c.author))
                    .child(text(c.author.clone()).medium())
                    .when(ix > 0, |d| d.child(text("replied").text_color("text-muted")))
                    .child(div().flex_1())
                    .child(text(when(c.at)).text_color("text-faint").nowrap().when(
                        !c.url.is_empty(),
                        |d| {
                            d.hover(|s| s.text_color("text"))
                                .on_click(format!("open-url:{}", c.url))
                                .tooltip("Open on GitHub")
                        },
                    ));
                div()
                    .flex_col()
                    .gap(4.)
                    .pl(10.)
                    .border_l(2.)
                    .border_color(if ix == 0 { "border-strong" } else { "border" })
                    .child(who)
                    .child(div().text_sm().child(web_markdown(c.body.clone())))
            }),
        ))
        .when(t.comments_total > shown, |d| {
            let url = t.comments.last().map(|c| c.url.clone()).unwrap_or_default();
            d.child(
                text(format!("{} more on GitHub", t.comments_total - shown))
                    .pl(30.)
                    .pb(8.)
                    .text_xs()
                    .text_color("text-faint")
                    .when(!url.is_empty(), |d| {
                        d.hover(|s| s.text_color("text")).on_click(format!("open-url:{url}"))
                    }),
            )
        })
}

fn inline_comments(comments: &[&InlineComment]) -> El {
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
                .child(div().text_sm().child(web_markdown(c.body.clone())))
        }),
    )
}

// ---- Code ---------------------------------------------------------------------------

fn code(view: &ViewInfo, pane_key: &str, key: &Key, pr: &Pr, st: &PrState, ui: &PrUi) -> El {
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
        .map(|ix| format!("{ix}:{}{}", st.files_rev, if ix == ui.file { "*" } else { "" }))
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
        .child(div().flex_1().min_h_0().child(list(files_list(pane_key, &name), rows, false)))
        .when_some(more, El::child);
    let file = files.get(ui.file);
    let diff = || {
        diff_pane(
            pane_key,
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
    } else if ui.showing_diff {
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

fn diff_pane(
    pane_key: &str,
    file: Option<&FileChange>,
    patch: Option<&Loaded<Patch>>,
    narrow: bool,
) -> El {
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
                    format!("diff:{pane_key}:{}", patch.rev),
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

fn hints(pr: &Pr, tab: Tab, ctx: &PrContext<'_>) -> El {
    let keys = ctx.keys;
    let key = |name: &str| keys_of(keys, name).first().map(|k| key_label(k)).unwrap_or_default();
    let mut parts = vec![
        format!(
            "{} or {} {} {} tabs",
            key("next-tab"),
            key("summary"),
            key("timeline"),
            key("code")
        ),
        format!("{} checks", key("checks")),
    ];
    if tab == Tab::Code {
        parts.push(format!("{} {} files", key("next-file"), key("prev-file")));
    }
    if pr.can_review() {
        parts.push(format!("{} review", key("review")));
    }
    if pr.can_merge() {
        parts.push(format!("{} merge", key("merge")));
    }
    if ctx.linked_thread.is_some() || pr.state.is_open() {
        parts.push(format!("{} thread", key("review-thread")));
    }
    parts.extend([
        format!("{} comment", key("comment")),
        format!("{} refresh", key("refresh")),
        format!("{} GitHub", key("web")),
        format!("{} list", key("other")),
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
        "enter" | "tab" | "backspace" | "shift-c" => hal_sdk::util::pretty_keys(key),
        other => other.to_owned(),
    }
}

/// Settings › Pull requests.
pub fn settings(notify_reviews: bool, hl: Option<&str>) -> El {
    let option = |label: &str, on: bool, value: &str| {
        div()
            .flex_1()
            .flex_row()
            .items_center()
            .gap(10.)
            .px(10.)
            .py(8.)
            .rounded(8.)
            .border_1()
            .border_color(if on { "accent" } else { "border" })
            .when(on, |d| d.bg("accent-soft"))
            .hover(|s| s.bg("surface-hover"))
            .on_click(action("settings-notify", value))
            .child(icon("check").size(14.).text_color("accent").when(!on, |d| d.opacity(0.)))
            .child(text(label.to_owned()).text_sm())
    };
    div()
        .size_full()
        .scroll_y()
        .p(18.)
        .flex_col()
        .gap(10.)
        .child(settings_heading("Review notifications", hl == Some("review-notifications")))
        .child(
            text(
                "Notify when someone submits a review on one of your open pull requests \
                 while it's open in a pane or tab. Uses GitHub's live `gh event` stream; \
                 you can also mute or watch any pull request with the bell icon in its header.",
            )
            .text_xs()
            .text_color("text-muted"),
        )
        .child(div().flex_row().gap(6.).child(option("On", notify_reviews, "on")).child(option(
            "Off",
            !notify_reviews,
            "off",
        )))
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

    #[test]
    fn collapsible_comment_keys_and_row_keys() {
        let commit = Event::Commit {
            oid: "abc1234".into(),
            headline: "fix".into(),
            author: "ada".into(),
            at: 100,
        };
        assert_eq!(comment_key(&commit), None);

        let empty_comment = Event::Comment {
            author: "ada".into(),
            body: "   ".into(),
            at: 100,
            url: "https://github.com/o/r/pull/1#issuecomment-1".into(),
        };
        assert_eq!(comment_key(&empty_comment), None);

        let comment = Event::Comment {
            author: "ada".into(),
            body: "Looks good!".into(),
            at: 100,
            url: "https://github.com/o/r/pull/1#issuecomment-2".into(),
        };
        assert_eq!(
            comment_key(&comment).as_deref(),
            Some("https://github.com/o/r/pull/1#issuecomment-2")
        );

        let bare_approval = Event::Review {
            id: String::new(),
            author: "ada".into(),
            verdict: Verdict::Approved,
            body: String::new(),
            at: 200,
            url: "https://github.com/o/r/pull/1#pullrequestreview-1".into(),
            comments: vec![],
        };
        assert_eq!(comment_key(&bare_approval), None);

        let inline_review = Event::Review {
            id: String::new(),
            author: "ada".into(),
            verdict: Verdict::Commented,
            body: String::new(),
            at: 200,
            url: String::new(),
            comments: vec![InlineComment {
                id: String::new(),
                path: "src/lib.rs".into(),
                line: Some(10),
                body: "nit".into(),
            }],
        };
        assert_eq!(comment_key(&inline_review).as_deref(), Some("r:ada@200:0:1"));

        let closed = timeline_row_key(3, 5, false, 2);
        let open = timeline_row_key(3, 5, true, 0);
        let flipped = timeline_row_key(3, 5, true, 2);
        assert_eq!(closed, "3#5");
        assert_eq!(open, "3#5:open");
        assert_eq!(flipped, "3#5:open:2");
        assert_eq!(parse_timeline_row_key(&closed), Some((5, false)));
        assert_eq!(parse_timeline_row_key(&open), Some((5, true)));
        assert_eq!(parse_timeline_row_key(&flipped), Some((5, true)));
        assert_eq!(parse_timeline_row_key("3#older"), None);
    }
}
