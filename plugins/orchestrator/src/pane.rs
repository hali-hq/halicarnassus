//! The run pane: a section of the conversation's drawer for a coordinator
//! thread. What waits for the user first, then a line of stages, one per
//! role in the order of the role list, each with its workers. A row opens
//! its thread.

use hal_sdk::{
    interests::{self, Interest, Topic},
    *,
};

use hal_sdk::{accounts::Accounts, models::Providers};

use crate::{
    Orchestrator, notes,
    resolve::World,
    run::{self, Member, Row, Run, Stage, State},
    store,
};

/// The drawer section's panel, and its summary in the conversation header.
pub const SECTION: &str = "run";
pub const SUMMARY: &str = "run-summary";
pub const ROWS: &str = "run-rows";
/// What the section says without a run.
pub const NO_RUN: (&str, &str) = (
    "No run",
    "A coordinator's workers show here by role. Turn on Orchestrate in a new thread's composer \
     to start one as the coordinator.",
);

/// The thread a view shows the run of.
pub fn thread_of(view: &ViewInfo) -> Option<String> {
    view.thread
        .clone()
        .filter(|t| !t.is_empty())
        .or_else(|| prop(view, "thread").filter(|t| !t.is_empty()))
}

/// `root`'s threads, root first (id, title, parent in the run, archived),
/// from the app's live and archived ones in the app's order.
fn family_of(root: &str) -> Vec<(String, String, Option<String>, bool)> {
    let live: Vec<_> = host::threads()
        .into_iter()
        .map(|t| (t.id, t.title.unwrap_or_else(|| "New thread".to_owned()), t.parent))
        .collect();
    let archived: Vec<_> = host::archived_threads()
        .into_iter()
        .map(|t| (t.id, t.title.unwrap_or(t.preview), t.parent))
        .collect();
    run::family(root, &live, &archived)
}

/// It waits on the user: a prompt, or a question its turn ended on that
/// is still there.
fn waits(s: &host::ThreadState) -> bool {
    s.waiting.is_some() || s.asked()
}

/// Its view draws only from `ids`' threads, the catalog and the accounts.
fn subscribe(view: &ViewInfo, ids: &[String]) {
    interests::subscribe_view(
        view.id,
        &[
            Interest::threads(Topic::Threads, ids.iter()),
            Interest::all(Topic::Models),
            Interest::channels([hal_sdk::accounts::CHANNEL]),
        ],
    );
}

/// `root`'s run as it is now, its stages from `project`'s roles.
pub fn run_of(p: &mut Orchestrator, root: &str, project: Option<&str>, view: &ViewInfo) -> Run {
    let family = family_of(root);
    let ids: Vec<String> = family.iter().map(|(id, ..)| id.clone()).collect();
    subscribe(view, &ids);
    let activity = thread_activity(ids.iter().map(String::as_str));
    let members: Vec<Member> = family
        .into_iter()
        .map(|(id, title, parent, archived)| {
            let state = activity.get(&id);
            let (running, waits) = state.map_or((false, false), |s| (s.running, waits(s)));
            let record = store::record(&id);
            let model = if record.is_none() {
                host::thread(&id).map(|t| t.model_label).unwrap_or_default()
            } else {
                String::new()
            };
            Member {
                status: store::status(&id),
                running,
                waits,
                record,
                model,
                parent,
                archived,
                title,
                id,
            }
        })
        .collect();
    // Names only: no allowance readings.
    let world = World {
        models: host::models(),
        providers: Providers::load(),
        accounts: Accounts::load_all(),
        ..World::default()
    };
    run::build(root, p.list(project), &members, |r| match &r.model {
        Some(model) => {
            let name = world.model_name(model, false);
            match world.account_name(model, r.account.as_deref()) {
                Some(account) => format!("{name} on {account}"),
                None => name,
            }
        }
        None => "its provider's default".to_owned(),
    })
}

/// The conversation header's part: how many workers are busy.
pub fn summary(view: &ViewInfo) -> El {
    let Some(thread) = thread_of(view) else { return div() };
    let family = family_of(&thread);
    let ids: Vec<String> = family.iter().map(|(id, ..)| id.clone()).collect();
    subscribe(view, &ids);
    let workers = ids.len().saturating_sub(1);
    if workers == 0 {
        return div();
    }
    let activity = thread_activity(ids[1..].iter().map(String::as_str));
    let busy = activity.values().filter(|s| s.running || waits(s)).count();
    div().h_full().flex_row().items_center().child(
        div()
            .flex_row()
            .items_center()
            .gap(6.)
            .px(8.)
            .py(2.)
            .rounded_full()
            .bg("surface-hover")
            .text_xs()
            .text_color("text-muted")
            .nowrap()
            .tooltip("The run: this thread's workers")
            .child(icon(crate::ICON).size(12.))
            .child(format!("{busy} of {workers} busy")),
    )
}

/// A view with no thread (another computer's new thread, not started)
/// has no run either.
pub fn section(p: &mut Orchestrator, view: &ViewInfo) -> El {
    let thread = thread_of(view);
    // The project as `host::projects` keys it, which the roles and notes use.
    let project = thread.as_deref().and_then(notes::project_of).or_else(|| view.project.clone());
    let run = thread.as_deref().map(|thread| run_of(p, thread, project.as_deref(), view));
    let run = run.filter(|run| {
        !run.stages.is_empty()
            && (run.workers > 0 || thread.as_deref().and_then(store::record).is_some())
    });
    let waiting = project.as_deref().map_or(0, |project| p.notes.pending(project));
    if crate::phone::is_touch(view.form_factor) {
        return crate::phone::section(run.as_ref(), waiting);
    }
    let Some(run) = run else {
        return roles_and(vec![no_run()], project.as_deref(), waiting);
    };
    let mut body: Vec<El> = Vec::new();
    if !run.waiting.is_empty() {
        body.push(heading("Needs you", run.waiting.len().to_string()));
        body.extend(run.waiting.iter().map(|r| card(r, true)));
    }
    let n = run.workers;
    body.push(heading("Stages", format!("{n} worker{}", if n == 1 { "" } else { "s" })));
    body.extend(run.stages.iter().map(stage));
    roles_and(body, project.as_deref(), waiting)
}

fn no_run() -> El {
    let (title, line) = NO_RUN;
    div()
        .flex_col()
        .gap(6.)
        .p(6.)
        .child(text(title).text_sm().text_color("text-muted"))
        .child(text(line).text_xs().text_color("text-faint"))
}

/// The section: how many notes wait, and the Notes… and Roles… buttons,
/// over `body`.
fn roles_and(body: Vec<El>, project: Option<&str>, waiting: usize) -> El {
    let bar = div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(4.)
        .px(10.)
        .pt(8.)
        .child(
            text(notes_waiting(waiting).unwrap_or_default())
                .text_xs()
                .text_color("warning")
                .flex_1()
                .min_w_0()
                .truncate(),
        )
        .child(
            ghost_button("Notes…")
                .tooltip("The project's notes")
                .on_click(action("notes", project.unwrap_or_default())),
        )
        .child(
            ghost_button("Roles…")
                .tooltip("Settings → Roles, for this project")
                .on_click(action("roles", project.unwrap_or_default())),
        );
    div().size_full().flex_col().child(bar).child(
        div().id(ROWS).flex_1().min_h_0().scroll_y().flex_col().p(10.).gap(8.).children(body),
    )
}

/// How many of the project's notes wait for the user, if any.
pub fn notes_waiting(n: usize) -> Option<String> {
    match n {
        0 => None,
        1 => Some("1 note waits for you".to_owned()),
        n => Some(format!("{n} notes wait for you")),
    }
}

fn heading(label: &str, count: String) -> El {
    div()
        .flex_row()
        .items_center()
        .justify_between()
        .mt(4.)
        .child(ui::section_heading(label.to_uppercase()))
        .child(text(count).text_xs().text_color("text-faint"))
}

pub fn mark(state: Option<State>) -> El {
    let (name, color) = match state {
        Some(State::Waits) => ("alert", "warning"),
        Some(State::Working) => return thread_working_mark(),
        Some(State::Done) => ("circle-check", "success"),
        Some(State::Idle) => ("circle", "text-faint"),
        None => ("circle-dashed", "text-faint"),
    };
    icon(name).size(14.).text_color(color)
}

fn stage(s: &Stage) -> El {
    let meta = stage_meta(s);
    let head = div()
        .flex_row()
        .items_center()
        .gap(8.)
        .child(div().w(16.).flex_none().flex_row().items_center().child(mark(s.mark)))
        .child(
            text(s.title.clone())
                .text_sm()
                .semibold()
                .text_color(if s.mark.is_some() { "text" } else { "text-muted" })
                .flex_1()
                .min_w_0()
                .truncate(),
        )
        .child(text(meta).text_xs().text_color("text-faint").nowrap());
    let rows = div()
        .ml(7.)
        .pl(16.)
        .border_l(1.)
        .border_color("border")
        .flex_col()
        .gap(6.)
        .children(s.rows.iter().map(|r| card(r, false)));
    div().flex_col().gap(6.).child(head).when(!s.rows.is_empty(), |d| d.child(rows))
}

fn card(r: &Row, needs_you: bool) -> El {
    let title = text(r.title.clone()).text_sm().semibold().text_color("text").flex_1().min_w_0();
    let model = model_line(r, needs_you);
    let state = if r.archived { "archived".to_owned() } else { r.state.label().to_owned() };
    let mut card = div()
        .flex_col()
        .gap(2.)
        .px(10.)
        .py(8.)
        .rounded(8.)
        .border(1.)
        .border_color(if needs_you { "warning" } else { "border" })
        .bg(if needs_you { "warning-soft" } else { "surface" })
        .hover(|d| if needs_you { d.border_color("warning") } else { d.bg("surface-hover") })
        .cursor_pointer()
        .tooltip(if r.archived { "Unarchive and open this thread" } else { "Open this thread" })
        .on_click(action(if r.archived { "unarchive" } else { "open" }, &r.id))
        .child(
            div()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(8.)
                .child(title.truncate())
                .child(text(state).text_xs().text_color(state_color(r)).nowrap()),
        )
        .child(text(model).text_xs().text_color("text-muted").truncate());
    if let Some(under) = &r.under {
        card = card
            .child(text(format!("Under {under}")).text_xs().text_color("text-faint").truncate());
    }
    if let Some((reason, color)) = reason_line(r) {
        card = card.child(text(reason.to_owned()).text_xs().text_color(color).line_clamp(2));
    }
    if let Some(status) = &r.status {
        card = card.child(text(status.clone()).text_xs().text_color("text").line_clamp(2));
    }
    card
}

/// A stage's line beside its title: not started, its one worker's state,
/// or how many it has.
pub fn stage_meta(s: &Stage) -> String {
    match (s.rows.len(), s.mark) {
        (0, _) => "not started".to_owned(),
        (1, Some(state)) => state.label().to_owned(),
        (n, _) => format!("{n} workers"),
    }
}

/// A row's model line. Under Needs you, the role goes with the model: the
/// title keeps its room.
pub fn model_line(r: &Row, needs_you: bool) -> String {
    match (&r.role_title, needs_you) {
        (Some(role), true) => format!("{role} · {}", r.model),
        _ => r.model.clone(),
    }
}

/// Why a row got its model, and its color. A later choice is a warning; a
/// given or inherited model isn't, and the model line names it already: not
/// its id again.
pub fn reason_line(r: &Row) -> Option<(&str, &'static str)> {
    let reason = r.reason.as_deref()?;
    let color = if reason.contains(" choice") { "warning" } else { "text-muted" };
    Some((reason.split(": hal.").next().unwrap_or(reason), color))
}

pub fn state_color(r: &Row) -> &'static str {
    match r.state {
        _ if r.archived => "text-faint",
        State::Waits => "warning",
        State::Working => "accent",
        State::Done => "success",
        State::Idle => "text-faint",
    }
}
