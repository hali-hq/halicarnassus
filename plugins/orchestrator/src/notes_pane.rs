//! The Notes panel of a project: the notes that wait for the user, then the
//! approved ones, each with who proposed it; approve, edit, reject and
//! delete, one at a time; the total size of the approved notes. On phones and
//! tablets a touch form: 44 px targets, nothing on hover, long text cut by
//! length.

use std::collections::HashMap;

use hal_sdk::{
    interests::{Interest, Topic},
    models::Providers,
    workspace, *,
};

use crate::{
    Orchestrator,
    notes::{self, Change, Note},
    phone::{clip, is_touch},
};

pub const PANEL: &str = "notes";
/// The same panel bound to one project ([`KIND`]): a viewer, which pane
/// pickers don't list, so the plain panel stays listed.
pub const BOUND: &str = "notes-of";
pub const COMMAND: &str = "open-notes";
/// The editor's input, one per view: `note-text:<view id>`.
pub const INPUT: &str = "note-text:";
const ROWS: &str = "note-rows";
/// Characters of a note a phone shows; Edit shows it whole.
const NOTE_CHARS: usize = 600;
const BY_CHARS: usize = 120;

#[derive(Default)]
pub struct Ui {
    /// The view and the note being edited there, and its text as typed.
    editing: Option<(u64, u64)>,
    draft: String,
    /// Why the last change, or the publish at start, failed, by project.
    pub errors: HashMap<String, String>,
}

/// References `hal.orchestrator.Notes:<project folder>`: the panel bound to
/// that project, as the Run section opens it. The plain panel (the command,
/// a pane picker) follows the workspace.
/// Its last part is the pane's title.
pub const KIND: &str = "hal.orchestrator.Notes";

/// The Notes panel's reference.
pub fn reference() -> String {
    Ref::panel(format!("{}/{PANEL}", crate::ID)).as_string()
}

fn input(view: u64) -> String {
    format!("{INPUT}{view}")
}

/// The project a view shows: the phone's, else the one its reference names,
/// else the workspace's.
fn project_of(
    project: Option<&str>,
    reference: &str,
    workspace: impl FnOnce() -> Option<String>,
) -> Option<String> {
    let named = Ref::parse(reference).and_then(|r| r.id_of(KIND).map(str::to_owned));
    project.filter(|p| !p.is_empty()).map(str::to_owned).or(named).or_else(workspace)
}

/// Where Notes… opens `reference`: Auto focuses the view that shows it
/// already; Beside, as Auto would take the conversation's pane.
fn placement(reference: &str, mut shown: impl Iterator<Item = String>) -> Placement {
    if shown.any(|r| r == reference) { Placement::Auto } else { Placement::Beside }
}

/// Handle `action` from `view` if it's the panel's. Whether it was.
pub fn act(p: &mut Orchestrator, view: u64, action: &str) -> bool {
    let Some((name, arg)) = action.split_once(':') else { return false };
    let id = arg.parse::<u64>().ok();
    let editing_here = id.is_some_and(|id| p.notes_ui.editing == Some((view, id)));
    let change = match (name, id) {
        ("notes", _) => {
            let reference =
                if arg.is_empty() { reference() } else { Ref::new(KIND, arg).as_string() };
            let shown = host::views().into_iter().map(|v| v.reference);
            host::open(&reference, placement(&reference, shown));
            return true;
        }
        ("note-cancel", Some(id)) => {
            if editing_here {
                p.notes_ui.editing = None;
                // A failed save's reason goes with the edit.
                let project = p.notes.notes.iter().find(|n| n.id == id).map(|n| n.project.clone());
                p.notes_ui.errors.remove(&project.unwrap_or_default());
            }
            return true;
        }
        ("note-edit", Some(id)) => {
            let Some(note) = p.notes.notes.iter().find(|n| n.id == id) else { return true };
            host::set_input_text(&input(view), &note.text);
            host::focus_input(&input(view));
            p.notes_ui.draft.clone_from(&note.text);
            p.notes_ui.editing = Some((view, id));
            return true;
        }
        ("note-approve", Some(_)) => Change::Approve,
        // Only the view that edits this note saves it, with its own text.
        ("note-save", Some(_)) if editing_here => Change::Edit(p.notes_ui.draft.clone()),
        ("note-save", Some(_)) => return true,
        ("note-reject" | "note-delete", Some(_)) => Change::Remove,
        _ => return false,
    };
    let id = id.unwrap_or_default();
    let Some(project) = p.notes.notes.iter().find(|n| n.id == id).map(|n| n.project.clone()) else {
        return true;
    };
    match p.notes.change(id, change, &notes::publish) {
        Ok(()) => {
            notes::save(&p.notes);
            notes::answered(&p.notes, &project);
            p.notes_ui.errors.remove(&project);
            if p.notes_ui.editing.is_some_and(|(_, note)| note == id) {
                p.notes_ui.editing = None;
            }
        }
        Err(why) => {
            p.notes_ui.errors.insert(project, why);
        }
    }
    true
}

/// Text typed into input `id`: kept if it's the editor of the view that
/// edits.
pub fn typed(p: &mut Orchestrator, id: &str, text: &str) {
    let view = id.strip_prefix(INPUT).and_then(|v| v.parse::<u64>().ok());
    if view.is_some_and(|v| p.notes_ui.editing.is_some_and(|(at, _)| at == v)) {
        text.clone_into(&mut p.notes_ui.draft);
    }
}

pub fn render(p: &Orchestrator, view: &ViewInfo) -> El {
    // Which project the workspace shows (its views and its active thread),
    // and the providers' names.
    interests::subscribe_view(
        view.id,
        &[
            Interest::all(Topic::Views),
            Interest::threads(Topic::Threads, Vec::<String>::new()),
            Interest::all(Topic::Models),
        ],
    );
    let touch = is_touch(view.form_factor);
    let here = || workspace::here().or_active_thread().local_project();
    let Some(project) = project_of(view.project.as_deref(), &view.reference, here) else {
        let line = "Open a thread of a project to see its notes.";
        return div().p(if touch { 20. } else { 10. }).child(empty(touch, "No project here", line));
    };
    panel(p, view.id, &project, touch, &Providers::load())
}

/// The panel for `project` in view `view`: what's fixed at its top (the
/// total and why the last change failed), over the notes, which scroll.
fn panel(p: &Orchestrator, view: u64, project: &str, touch: bool, providers: &Providers) -> El {
    let mut pending: Vec<El> = Vec::new();
    let mut approved: Vec<El> = Vec::new();
    for n in p.notes.of(project) {
        let editing = p.notes_ui.editing == Some((view, n.id));
        let card = card(n, editing.then_some(view), touch, providers);
        if n.approved { approved.push(card) } else { pending.push(card) }
    }
    let mut total = notes::total(&p.notes, project);
    // A phone's pane names the project already.
    if !touch {
        total = format!("{} · {total}", project.rsplit('/').next().unwrap_or(project));
    }
    let total = text(total).text_color("text-faint");
    let mut top = div()
        .flex_none()
        .flex_col()
        .gap(8.)
        .px(if touch { 12. } else { 10. })
        .py(8.)
        .border_b(1.)
        .border_color("border");
    top = top.child(if touch { total.text_size(12.5) } else { total.text_xs().truncate() });
    if let Some(why) = p.notes_ui.errors.get(project) {
        top = top.child(error(why, touch));
    }
    let mut body = div().id(ROWS).flex_1().min_h_0().scroll_y().flex_col();
    body = if touch { body.p(12.).gap(10.) } else { body.p(10.).gap(8.) };
    if pending.is_empty() && approved.is_empty() {
        let (title, line) = EMPTY;
        body = body.child(empty(touch, title, line));
    }
    if !pending.is_empty() {
        body = body.child(heading("Waiting for you", pending.len(), touch)).children(pending);
    }
    if !approved.is_empty() {
        body = body.child(heading("Approved", approved.len(), touch)).children(approved);
    }
    div().size_full().flex_col().child(top).child(body)
}

const EMPTY: (&str, &str) = (
    "No notes yet",
    "A thread proposes a note for its project with hal call orchestrator note-propose <text>. \
     Notes you approve go into every new session in this project.",
);

fn empty(touch: bool, title: &str, line: &str) -> El {
    let (big, small) = if touch { (14., 13.) } else { (13., 12.) };
    div()
        .flex_col()
        .gap(6.)
        .child(text(title.to_owned()).text_size(big).text_color("text-muted"))
        .child(text(line.to_owned()).text_size(small).text_color("text-faint"))
}

fn error(why: &str, touch: bool) -> El {
    let line = text(format!("Not changed: {why}")).text_color("danger");
    div().px(10.).py(8.).rounded(8.).border(1.).border_color("danger").child(if touch {
        line.text_size(13.)
    } else {
        line.text_xs()
    })
}

fn heading(label: &str, n: usize, touch: bool) -> El {
    let count = text(n.to_string()).text_color("text-faint");
    let count = if touch { count.text_size(12.) } else { count.text_xs() };
    div()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(6.)
        .mt(4.)
        .child(ui::section_heading(label.to_uppercase()).min_w_0().truncate())
        .child(count.flex_none().nowrap())
}

/// Who proposed `n`: the thread's title then, and its provider.
fn by_line(n: &Note, providers: &Providers) -> String {
    match providers.name(&n.provider).filter(|_| !n.provider.is_empty()) {
        Some(provider) => format!("Proposed by {} · {provider}", n.by),
        None if n.provider.is_empty() => format!("Proposed by {}", n.by),
        None => format!("Proposed by {} · {}", n.by, n.provider),
    }
}

/// `n`'s card; `editing`: the view whose editor it shows.
fn card(n: &Note, editing: Option<u64>, touch: bool, providers: &Providers) -> El {
    let by = by_line(n, providers);
    let body = if let Some(view) = editing.filter(|_| touch) {
        // The phone draws its own box around a text input with none.
        text_input(input(view), "The note")
            .max_lines(8)
            .min_h(44.)
            .px(12.)
            .py(10.)
            .rounded(10.)
            .bg("surface")
            .border_1()
            .border_color("border-strong")
            .text_size(15.)
    } else if let Some(view) = editing {
        div()
            .px(10.)
            .py(6.)
            .rounded(ui::CONTROL_RADIUS)
            .bg("surface")
            .border_1()
            .border_color("border-strong")
            .text_sm()
            .child(text_input(input(view), "The note").max_lines(16))
    } else if touch {
        text(clip(&n.text, NOTE_CHARS)).text_size(15.).line_height(1.35).text_color("text")
    } else {
        text(n.text.clone()).text_sm().text_color("text")
    };
    let by = if touch {
        text(clip(&by, BY_CHARS)).text_size(12.5).text_color("text-faint")
    } else {
        text(by).text_xs().text_color("text-faint").truncate()
    };
    let id = n.id.to_string();
    let buttons: Vec<(&str, &str, bool)> = match (editing.is_some(), n.approved) {
        (true, _) => vec![("Save", "note-save", true), ("Cancel", "note-cancel", false)],
        (false, false) => vec![
            ("Approve", "note-approve", true),
            ("Edit", "note-edit", false),
            ("Reject", "note-reject", false),
        ],
        (false, true) => vec![("Edit", "note-edit", false), ("Delete", "note-delete", false)],
    };
    let row =
        div().flex_row().flex_wrap().items_center().gap(if touch { 8. } else { 6. }).children(
            buttons.into_iter().map(|(label, name, primary)| {
                let b = if touch {
                    touch_button(label, primary)
                } else if primary {
                    primary_button(label)
                } else {
                    button(label)
                };
                b.on_click(action(name, &id))
            }),
        );
    let card = div()
        .flex_col()
        .gap(if touch { 8. } else { 6. })
        .rounded(if touch { 10. } else { 8. })
        .border(1.)
        .border_color(if n.approved { "border" } else { "warning" })
        .bg("surface");
    let card = if touch { card.px(12.).py(10.) } else { card.px(10.).py(8.) };
    card.child(body).child(by).child(row)
}

/// A phone's button: 44 px high, nothing on hover.
fn touch_button(label: &str, primary: bool) -> El {
    div()
        .min_h(44.)
        .min_w(72.)
        .px(14.)
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(10.)
        .border(1.)
        .border_color(if primary { "accent" } else { "border-strong" })
        .bg(if primary { "accent" } else { "surface" })
        .text_size(14.)
        .medium()
        .text_color(if primary { "app-bg" } else { "text" })
        .child(text(label.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(id: u64, approved: bool, text: &str) -> Note {
        Note {
            id,
            project: "/me/app".into(),
            text: text.into(),
            approved,
            thread: "t1".into(),
            by: "Builder of the parser".into(),
            provider: "hal.claude".into(),
        }
    }

    fn providers() -> Providers {
        Providers::new([("hal.claude".to_owned(), "Claude Code".to_owned())])
    }

    fn texts(el: El) -> Vec<String> {
        el.into_nodes()
            .into_iter()
            .filter_map(|n| match n.kind {
                NodeKind::Text(t) => Some(t.content),
                _ => None,
            })
            .collect()
    }

    fn actions(el: El) -> Vec<String> {
        el.into_nodes().into_iter().flat_map(|n| n.on).map(|h| h.action).collect()
    }

    /// No hover, no tooltips, every tap target at least 44 px high.
    fn assert_touch(el: El) {
        for node in el.into_nodes() {
            assert!(node.tooltip.is_none() && node.hover.is_empty());
            for handler in &node.on {
                let min_h = node.style.iter().find_map(|s| match s {
                    Style::MinH(Length::Px(px)) => Some(*px),
                    _ => None,
                });
                assert!(min_h.is_some_and(|h| h >= 44.), "{} is too small", handler.action);
            }
        }
    }

    /// A pending note is approved, edited or rejected; an approved one
    /// edited or deleted; an edited one saved or left. Each row says who
    /// proposed it, with the provider's name.
    #[test]
    fn each_note_has_its_own_actions_and_who_proposed_it() {
        let p = providers();
        let pending = card(&note(3, false, "Plain first."), None, false, &p);
        assert_eq!(actions(pending.clone()), ["note-approve:3", "note-edit:3", "note-reject:3"]);
        assert!(texts(pending).contains(&"Proposed by Builder of the parser · Claude Code".into()));
        let approved = card(&note(4, true, "x"), None, false, &p);
        assert_eq!(actions(approved), ["note-edit:4", "note-delete:4"]);
        let editing = card(&note(4, true, "x"), Some(7), false, &p);
        assert_eq!(actions(editing.clone()), ["note-save:4", "note-cancel:4"]);
        assert!(!texts(editing).contains(&"x".to_owned()), "the input holds the text");
        // A provider that's gone since: its id; none recorded: no provider.
        let mut gone = note(5, false, "x");
        gone.provider = "hal.gone".into();
        assert_eq!(by_line(&gone, &p), "Proposed by Builder of the parser · hal.gone");
        gone.provider.clear();
        assert_eq!(by_line(&gone, &p), "Proposed by Builder of the parser");
    }

    #[test]
    fn the_touch_form_has_big_targets_and_cuts_long_notes() {
        let p = providers();
        let long = note(1, false, &"word ".repeat(400));
        for editing in [None, Some(7)] {
            assert_touch(card(&long, editing, true, &p));
        }
        let shown = texts(card(&long, None, true, &p));
        assert!(shown[0].chars().count() <= NOTE_CHARS + 1 && shown[0].ends_with('…'));
        // The desktop shows it whole: the pane scrolls.
        assert_eq!(texts(card(&long, None, false, &p))[0], long.text);
        assert_touch(empty(true, EMPTY.0, EMPTY.1));
    }

    /// The nodes under the one with element id `id`.
    fn under(el: El, id: &str) -> Vec<Node> {
        let nodes = el.into_nodes();
        let at = nodes.iter().position(|n| n.id.as_deref() == Some(id)).expect(id);
        let mut out = Vec::new();
        let mut stack = nodes[at].children.clone();
        while let Some(i) = stack.pop() {
            let n = &nodes[i as usize];
            stack.extend(n.children.iter().copied());
            out.push(n.clone());
        }
        out
    }

    fn inputs(el: El) -> Vec<String> {
        el.into_nodes()
            .into_iter()
            .filter_map(|n| match n.kind {
                NodeKind::TextInput(spec) => Some(spec.id),
                _ => None,
            })
            .collect()
    }

    fn with_notes() -> Orchestrator {
        let mut p = Orchestrator::default();
        p.notes.notes = vec![note(1, false, "A"), note(2, true, "B")];
        p
    }

    /// The editor belongs to the view that pressed Edit and to its note:
    /// another view draws no editor, and its text, Save and Cancel change
    /// nothing there.
    #[test]
    fn an_edit_belongs_to_one_view_and_one_note() {
        let mut p = with_notes();
        p.notes_ui.editing = Some((1, 1));
        p.notes_ui.draft = "A, edited".into();
        let p_ = providers();
        assert_eq!(inputs(panel(&p, 1, "/me/app", false, &p_)), ["note-text:1"]);
        assert!(inputs(panel(&p, 2, "/me/app", true, &p_)).is_empty(), "not on the phone");
        typed(&mut p, "note-text:2", "typed on the phone");
        typed(&mut p, "other", "x");
        assert_eq!(p.notes_ui.draft, "A, edited");
        assert!(act(&mut p, 2, "note-save:1"), "the phone's Save");
        assert!(act(&mut p, 1, "note-save:2"), "a late Save for another note");
        assert!(act(&mut p, 2, "note-cancel:1"));
        assert_eq!(p.notes_ui.editing, Some((1, 1)));
        assert_eq!(p.notes.notes[0].text, "A");
        assert_eq!(p.notes.notes[1].text, "B");
        typed(&mut p, "note-text:1", "A, typed");
        assert_eq!(p.notes_ui.draft, "A, typed");
        // A failed save's reason goes with the edit, not with another view's Cancel.
        p.notes_ui.errors.insert("/me/app".into(), "too much".into());
        assert!(act(&mut p, 2, "note-cancel:1"));
        assert_eq!(p.notes_ui.errors.len(), 1);
        assert!(act(&mut p, 1, "note-cancel:1"));
        assert_eq!(p.notes_ui.editing, None);
        assert!(p.notes_ui.errors.is_empty());
    }

    /// Why a change failed stays above the notes, outside what scrolls, so
    /// it's in view whichever note was approved; it shows for its project only.
    #[test]
    fn a_failure_shows_above_the_scrolling_notes() {
        let mut p = with_notes();
        p.notes_ui.errors.insert("/me/app".into(), "too much in all".into());
        let says = "Not changed: too much in all".to_owned();
        for touch in [false, true] {
            let el = panel(&p, 1, "/me/app", touch, &providers());
            assert!(texts(el.clone()).contains(&says));
            let scrolled: Vec<String> = under(el, ROWS)
                .into_iter()
                .filter_map(|n| match n.kind {
                    NodeKind::Text(t) => Some(t.content),
                    _ => None,
                })
                .collect();
            assert!(!scrolled.contains(&says) && scrolled.contains(&"A".to_owned()));
        }
        assert!(!texts(panel(&p, 1, "/me/other", false, &providers())).contains(&says));
        // The total, and on the desktop the project's name.
        let top = texts(panel(&p, 1, "/me/app", false, &providers()))[0].clone();
        assert_eq!(top, "app · 1 approved note · 1 character");
    }

    /// A panel the Run section opened shows the project it was opened for,
    /// beside a plain panel that follows another workspace; a phone's
    /// project comes first.
    #[test]
    fn a_run_opened_panel_keeps_its_project() {
        let b = || Some("/me/b".to_owned());
        assert_eq!(project_of(None, "hal.orchestrator.Notes:/me/a", b).as_deref(), Some("/me/a"));
        assert_eq!(project_of(None, "panel:hal.orchestrator/notes", b).as_deref(), Some("/me/b"));
        assert_eq!(project_of(None, "", || None), None);
        assert_eq!(
            project_of(Some("/me/c"), "hal.orchestrator.Notes:/me/a", b).as_deref(),
            Some("/me/c")
        );
        assert_eq!(project_of(Some(""), "", b).as_deref(), Some("/me/b"));
    }

    /// The notification of a note answered meanwhile still opens its
    /// project's panel, which has nothing to say but that.
    #[test]
    fn a_late_click_opens_a_panel_without_an_error() {
        let mut p = with_notes();
        p.notes.notes.clear();
        let project = project_of(None, "hal.orchestrator.Notes:/me/app", || None).unwrap();
        let shown = texts(panel(&p, 1, &project, false, &providers()));
        assert!(shown.contains(&EMPTY.0.to_owned()), "{shown:?}");
        assert!(!shown.iter().any(|t| t.contains("Not changed")), "{shown:?}");
    }

    #[test]
    fn notes_open_beside_once_then_get_focus() {
        let notes = Ref::new(KIND, "/me/app").as_string();
        let others = || ["thread:1".to_owned(), Ref::new(KIND, "/me/other").as_string()];
        assert!(matches!(placement(&notes, others().into_iter()), Placement::Beside));
        let shown = others().into_iter().chain([notes.clone()]);
        assert!(matches!(placement(&notes, shown), Placement::Auto));
    }

    #[test]
    fn unknown_actions_are_not_the_panels() {
        let mut p = Orchestrator::default();
        assert!(!act(&mut p, 1, "open:t1"));
        assert!(!act(&mut p, 1, "roles:"));
        assert!(!act(&mut p, 1, "note-approve:x"), "no id");
        // A note gone meanwhile (another view removed it): handled, nothing happens.
        assert!(act(&mut p, 1, "note-approve:9"));
        assert!(p.notes.notes.is_empty() && p.notes_ui.errors.is_empty());
    }
}
