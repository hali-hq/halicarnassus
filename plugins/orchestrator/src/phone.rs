//! The run pane on phones and tablets: the desktop's groups and rows,
//! read-only, in a touch layout. A row opens its thread (`open:` and
//! `unarchive:`, which the plugin handles for every form factor). No
//! Roles… button, no hover or tooltips; long text is cut by length, as
//! `line_clamp` doesn't reach the phones.

use hal_sdk::*;

use crate::{
    pane,
    run::{Row, Run, Stage, State},
};

/// Characters shown of a row's title, of why it got its model, and of
/// what its worker said.
const TITLE_CHARS: usize = 120;
const LINE_CHARS: usize = 160;
/// What the section says without a run: the desktop's words, but a phone
/// has no composer toggle, so it says where the toggle is.
const NO_RUN_LINE: &str = "A coordinator's workers show here by role. Turn on Orchestrate in a new \
     thread's composer on your computer to start one as the coordinator.";

pub fn is_touch(ff: FormFactor) -> bool {
    matches!(ff, FormFactor::Phone | FormFactor::Tablet)
}

/// The section for a phone: how many of the project's notes wait (the
/// phone opens them from its project panels), then `run` or that there's
/// none.
pub fn section(run: Option<&Run>, waiting: usize) -> El {
    let mut body = div().id(pane::ROWS).size_full().scroll_y().flex_col().p(12.).gap(10.);
    if let Some(line) = pane::notes_waiting(waiting) {
        let line = format!("{line}: Notes, in this project's panels.");
        body = body.child(
            text(line).text_size(13.).text_color("warning").when(run.is_none(), |t| t.mb(6.)),
        );
    }
    let Some(run) = run else {
        return body
            .gap(6.)
            .p(20.)
            .child(text(pane::NO_RUN.0).text_size(14.).medium().text_color("text-muted"))
            .child(text(NO_RUN_LINE).text_size(13.).text_color("text-faint"));
    };
    if !run.waiting.is_empty() {
        body = body
            .child(heading("Needs you", run.waiting.len().to_string()))
            .children(run.waiting.iter().map(|r| row(r, true)));
    }
    let n = run.workers;
    body.child(heading("Stages", format!("{n} worker{}", if n == 1 { "" } else { "s" })))
        .children(run.stages.iter().map(stage))
}

fn heading(label: &str, count: String) -> El {
    div()
        .flex_row()
        .items_center()
        .justify_between()
        .mt(4.)
        .child(ui::section_heading(label.to_uppercase()))
        .child(text(count).text_size(12.).text_color("text-faint"))
}

/// The desktop's mark, without the tooltip the working one carries.
fn mark(state: Option<State>) -> El {
    match state {
        Some(State::Working) => icon("circle-dashed").size(15.).text_color("info"),
        _ => pane::mark(state).size(15.),
    }
}

fn stage(s: &Stage) -> El {
    let head = div()
        .flex_row()
        .items_center()
        .gap(8.)
        .child(div().w(16.).flex_none().flex_row().items_center().child(mark(s.mark)))
        .child(
            text(clip(&s.title, TITLE_CHARS))
                .text_size(15.)
                .semibold()
                .text_color(if s.mark.is_some() { "text" } else { "text-muted" })
                .flex_1()
                .min_w_0(),
        )
        .child(text(pane::stage_meta(s)).text_size(12.5).text_color("text-faint").nowrap());
    let rows = div()
        .ml(7.)
        .pl(14.)
        .border_l(1.)
        .border_color("border")
        .flex_col()
        .gap(8.)
        .children(s.rows.iter().map(|r| row(r, false)));
    div().flex_col().gap(8.).child(head).when(!s.rows.is_empty(), |d| d.child(rows))
}

fn row(r: &Row, needs_you: bool) -> El {
    let state = if r.archived { "archived" } else { r.state.label() };
    let mut col = div()
        .flex_1()
        .min_w_0()
        .flex_col()
        .gap(3.)
        .child(
            text(clip(&r.title, TITLE_CHARS))
                .text_size(15.)
                .medium()
                .line_height(1.3)
                .text_color("text"),
        )
        .child(text(state).text_size(12.5).text_color(pane::state_color(r)))
        .child(
            text(clip(&pane::model_line(r, needs_you), LINE_CHARS))
                .text_size(12.5)
                .text_color("text-muted"),
        );
    if let Some(under) = &r.under {
        let under = format!("Under {}", clip(under, TITLE_CHARS));
        col = col.child(text(under).text_size(12.5).text_color("text-faint"));
    }
    if let Some((reason, color)) = pane::reason_line(r) {
        col = col.child(text(clip(reason, LINE_CHARS)).text_size(12.5).text_color(color));
    }
    if let Some(status) = &r.status {
        col = col.child(text(clip(status, LINE_CHARS)).text_size(12.5).text_color("text"));
    }
    div()
        .min_h(44.)
        .flex_row()
        .items_center()
        .gap(10.)
        .px(12.)
        .py(10.)
        .rounded(10.)
        .border(1.)
        .border_color(if needs_you { "warning" } else { "border" })
        .bg(if needs_you { "warning-soft" } else { "surface" })
        .on_click(action(if r.archived { "unarchive" } else { "open" }, &r.id))
        .child(col)
        .child(icon("chevron-right").size(15.).text_color("text-faint").flex_none())
}

/// `s` cut to `max` characters, with an ellipsis when cut.
pub fn clip(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…", s.get(..cut).unwrap_or(s).trim_end()),
        None => s.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ID, Orchestrator};

    fn row(id: &str, state: State) -> Row {
        Row {
            id: id.into(),
            title: format!("{id} title"),
            under: None,
            role_title: Some("Builder".into()),
            model: "Sonnet 5.5 on Work".into(),
            reason: None,
            state,
            status: None,
            archived: false,
        }
    }

    fn nodes(el: El) -> Vec<Node> {
        el.into_nodes()
    }

    fn texts(el: El) -> Vec<String> {
        nodes(el)
            .into_iter()
            .filter_map(|n| match n.kind {
                NodeKind::Text(t) => Some(t.content),
                _ => None,
            })
            .collect()
    }

    fn actions(el: El) -> Vec<String> {
        nodes(el).into_iter().flat_map(|n| n.on).map(|h| h.action).collect()
    }

    /// No hover, no tooltips, and every tap target at least 44 px high.
    fn assert_touch(el: El) {
        for node in nodes(el) {
            assert!(node.tooltip.is_none(), "no tooltips on a phone");
            assert!(node.hover.is_empty(), "no hover on a phone");
            for handler in &node.on {
                assert!(!handler.action.starts_with("roles:"), "roles are edited on the desktop");
                let min_h = node.style.iter().find_map(|s| match s {
                    Style::MinH(Length::Px(px)) | Style::H(Length::Px(px)) => Some(*px),
                    _ => None,
                });
                assert!(min_h.is_some_and(|h| h >= 44.), "{} is too small", handler.action);
            }
        }
    }

    fn sample() -> Run {
        let mut waits = row("w", State::Waits);
        waits.status = Some("Which name do you want?".into());
        let mut archived = row("a", State::Done);
        archived.archived = true;
        let mut nested = row("n", State::Working);
        nested.under = Some("w title".into());
        nested.reason = Some("2nd choice: the 1st is low: hal.claude".into());
        Run {
            waiting: vec![waits.clone()],
            stages: vec![
                Stage {
                    title: "Builder".into(),
                    mark: Some(State::Waits),
                    rows: vec![waits, archived],
                },
                Stage {
                    title: "Visual reviewer".into(),
                    mark: Some(State::Working),
                    rows: vec![nested],
                },
                Stage { title: "Code reviewer".into(), mark: None, rows: vec![] },
            ],
            workers: 3,
            busy: 2,
        }
    }

    #[test]
    fn the_run_section_is_offered_to_phones_and_its_summary_is_not() {
        let manifest = Orchestrator::default().manifest();
        let section = manifest.panels.iter().find(|p| p.name == pane::SECTION).expect("section");
        assert!(section.form_factors.contains(&FormFactor::Phone));
        assert_eq!(section.phone_scope, PanelScope::Thread);
        assert_eq!(section.icon.as_deref(), Some(crate::ICON));
        let summary = manifest.panels.iter().find(|p| p.name == pane::SUMMARY).expect("summary");
        assert!(summary.form_factors.is_empty(), "the header summary stays on the desktop");
        assert_eq!(manifest.id, ID);
    }

    #[test]
    fn touch_is_phones_and_tablets() {
        assert!(is_touch(FormFactor::Phone));
        assert!(is_touch(FormFactor::Tablet));
        assert!(!is_touch(FormFactor::Desktop));
    }

    #[test]
    fn no_run_says_so_and_where_to_start_one_with_nothing_to_tap() {
        let el = section(None, 0);
        assert_eq!(
            texts(el.clone()),
            [
                "No run",
                "A coordinator's workers show here by role. Turn on Orchestrate in a new thread's \
                 composer on your computer to start one as the coordinator."
            ]
        );
        assert!(pane::NO_RUN.1.ends_with("composer to start one as the coordinator."));
        assert!(actions(el.clone()).is_empty());
        assert_touch(el);
    }

    #[test]
    fn what_waits_comes_first_then_the_stages_and_each_row_opens_its_thread() {
        let el = section(Some(&sample()), 0);
        assert_touch(el.clone());
        let texts = texts(el.clone());
        let at = |s: &str| texts.iter().position(|t| t == s).unwrap_or_else(|| panic!("{s}"));
        assert!(at("NEEDS YOU") < at("STAGES"));
        assert!(at("Which name do you want?") < at("STAGES"), "the waiting row is first");
        assert!(texts.contains(&"Builder · Sonnet 5.5 on Work".to_owned()), "role under Needs you");
        assert!(texts.contains(&"3 workers".to_owned()));
        assert!(texts.contains(&"not started".to_owned()), "a stage with no worker");
        assert!(texts.contains(&"archived".to_owned()));
        assert!(texts.contains(&"Under w title".to_owned()), "a nested worker names its parent");
        assert!(texts.contains(&"2nd choice: the 1st is low".to_owned()), "not the model id again");
        // Twice for the waiting worker: under Needs you and in its stage.
        assert_eq!(
            actions(el),
            ["open:w", "open:w", "unarchive:a", "open:n"],
            "an archived worker comes back first"
        );
    }

    /// The Run tab only counts the notes that wait: the phone opens them
    /// from the project's panels.
    #[test]
    fn waiting_notes_are_counted_with_nothing_to_tap() {
        let el = section(None, 2);
        assert_eq!(texts(el.clone())[0], "2 notes wait for you: Notes, in this project's panels.");
        assert!(actions(el.clone()).is_empty());
        assert_touch(el);
        assert!(!texts(section(Some(&sample()), 0)).iter().any(|t| t.contains("wait for you")));
    }

    #[test]
    fn long_text_is_cut_by_length() {
        let mut long = row("l", State::Idle);
        long.title = "t".repeat(500);
        long.status = Some("s ".repeat(500));
        long.reason = Some("r".repeat(500));
        let run = Run {
            stages: vec![Stage {
                title: "x".repeat(500),
                mark: Some(State::Idle),
                rows: vec![long],
            }],
            workers: 1,
            ..Run::default()
        };
        for t in texts(section(Some(&run), 0)) {
            assert!(t.chars().count() <= TITLE_CHARS.max(LINE_CHARS) + 1, "{} chars", t.len());
        }
        assert_eq!(clip("short", 10), "short");
        assert_eq!(clip("abcdef", 3), "abc…");
        assert_eq!(clip("a界b", 2), "a界…", "cut by characters, not bytes");
        assert_eq!(clip("ab  cdef", 4), "ab…", "no space before the ellipsis");
    }
}
