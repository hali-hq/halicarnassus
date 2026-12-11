//! The Schedules pane: the list (the selected schedule opens up with its
//! settings and recent runs) and the form that makes or edits one.
//! Keyboard-first: every button has a key (see [`KEYS`]), rebindable in
//! Settings › Keybindings.

use crate::{
    Schedules, cli, cron,
    store::{self, Schedule},
};
use hal_sdk::*;

/// Keys the pane takes: (name, title, defaults).
pub const KEYS: [(&str, &str, &[&str]); 10] = [
    ("next", "Schedules: Next", &["down", "j"]),
    ("prev", "Schedules: Previous", &["up", "k"]),
    ("open", "Schedules: Open the latest run", &["enter"]),
    ("new", "Schedules: New schedule", &["n"]),
    ("edit", "Schedules: Edit", &["e"]),
    ("run", "Schedules: Run now", &["r"]),
    ("toggle", "Schedules: Pause or resume", &["p"]),
    ("delete", "Schedules: Delete", &["d"]),
    ("save", "Schedules: Save the schedule", &["cmd-enter"]),
    ("cancel", "Schedules: Cancel", &["escape"]),
];

/// The list's scrolling box, for `scroll_to_child`.
const ROWS: &str = "rows";
/// Form inputs: (id, placeholder).
const NAME: &str = "f-name";
const WHEN: &str = "f-when";
const CWD: &str = "f-cwd";
const PROMPT: &str = "f-prompt";
const MODEL: &str = "f-model";
const EFFORT: &str = "f-effort";
const ALLOW: &str = "f-allow";
const DENY: &str = "f-deny";
const ASK: &str = "f-ask";
const KEEP: &str = "f-keep";
const COUNT: &str = "f-count";
const UNTIL: &str = "f-until";
/// Timing short forms offered as chips in the form.
const PRESETS: [&str; 7] =
    ["every 30m", "hourly", "daily 9:00", "weekdays 9:00", "mon 9:00", "0 */4 * * *", "in 1h"];
/// Where providers list their accounts (`hal_sdk::accounts`).
pub const ACCOUNTS: &str = hal_sdk::accounts::CHANNEL;
/// How often "next run in…" is brought up to date while the pane is drawn.
const CLOCK_MS: u32 = 30_000;

#[derive(Default)]
pub struct Ui {
    /// The selected schedule's id.
    selected: Option<String>,
    /// The form, while it's open.
    draft: Option<Draft>,
    /// Asked to delete this schedule: the next delete confirms.
    confirm_delete: Option<String>,
    /// View keys (`KEYS`) for the pane.
    pub keys: keys::ViewKeys,
    /// The pane's view, to focus it.
    view: Option<u64>,
    /// The pending clock tick's token.
    clock: Option<String>,
    /// The token of the timer that fills the form's inputs once drawn.
    fill: Option<String>,
}

/// The form's contents, as typed.
#[derive(Clone, Default)]
#[expect(clippy::struct_excessive_bools, reason = "independent form fields, not one state")]
struct Draft {
    /// The schedule being edited; None: a new one.
    id: Option<String>,
    name: String,
    when: String,
    cwd: String,
    /// It runs as chats with no project while `cwd` is left empty.
    projectless: bool,
    prompt: String,
    model: String,
    effort: String,
    /// An account id of the model's provider; empty: the default.
    account: String,
    worktree: bool,
    skip_late: bool,
    enabled: bool,
    /// Rules one per line (or comma-separated).
    allow: String,
    deny: String,
    ask: String,
    keep: String,
    count: String,
    until: String,
    error: Option<String>,
}

impl Draft {
    fn of(s: &Schedule) -> Draft {
        let offset = host::utc_offset();
        Draft {
            id: Some(s.id.clone()),
            name: s.name.clone(),
            when: s.when.clone(),
            cwd: s.cwd.clone(),
            projectless: s.projectless,
            prompt: s.prompt.clone(),
            model: s.model.clone().unwrap_or_default(),
            effort: s.effort.clone().unwrap_or_default(),
            account: s.account.clone().unwrap_or_default(),
            worktree: s.worktree,
            skip_late: s.skip_late,
            enabled: s.enabled,
            allow: s.allow.join("\n"),
            deny: s.deny.join("\n"),
            ask: s.ask.join("\n"),
            keep: s.keep.to_string(),
            count: s.remaining.map(|n| n.to_string()).unwrap_or_default(),
            until: s.until.map(|u| cron::date(u, offset)).unwrap_or_default(),
            error: None,
        }
    }

    fn new_here() -> Draft {
        let here = workspace::here().or_active_thread();
        let chats = if here.thread().is_some() { host::projectless().threads } else { Vec::new() };
        Self::new_from_here(&here, workspace::Here::folder, &chats)
    }

    /// A new schedule's draft, in `here`'s folder; from a chat with no
    /// project (one of `chats`), runs that are such chats too.
    fn new_from_here(
        here: &workspace::Here,
        folder: impl FnOnce(&workspace::Here) -> Option<String>,
        chats: &[String],
    ) -> Draft {
        let projectless = here.thread().is_some_and(|t| chats.iter().any(|c| c == t));
        let cwd = if here.remote() || projectless {
            String::new()
        } else {
            folder(here).filter(|p| !hal_sdk::is_remote(p)).unwrap_or_default()
        };
        Draft {
            cwd,
            projectless,
            when: "weekdays 9:00".into(),
            deny: cli::DEFAULT_DENY.into(),
            keep: store::DEFAULT_KEEP.to_string(),
            enabled: true,
            ..Default::default()
        }
    }

    fn set(&mut self, input: &str, text: String) {
        match input {
            NAME => self.name = text,
            WHEN => self.when = text,
            CWD => self.cwd = text,
            PROMPT => self.prompt = text,
            MODEL => self.model = text,
            EFFORT => self.effort = text,
            ALLOW => self.allow = text,
            DENY => self.deny = text,
            ASK => self.ask = text,
            KEEP => self.keep = text,
            COUNT => self.count = text,
            UNTIL => self.until = text,
            _ => return,
        }
        self.error = None;
    }

    fn fields(&self) -> [(&'static str, &str); 12] {
        [
            (NAME, &self.name),
            (WHEN, &self.when),
            (CWD, &self.cwd),
            (PROMPT, &self.prompt),
            (MODEL, &self.model),
            (EFFORT, &self.effort),
            (ALLOW, &self.allow),
            (DENY, &self.deny),
            (ASK, &self.ask),
            (KEEP, &self.keep),
            (COUNT, &self.count),
            (UNTIL, &self.until),
        ]
    }

    /// The schedule it describes, on top of `base` (the one edited).
    fn build(&self, base: Option<&Schedule>) -> Result<Schedule, String> {
        let rules = |text: &str| -> Vec<String> {
            text.split(['\n', ','])
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .map(str::to_owned)
                .collect()
        };
        let keep = match self.keep.trim() {
            "" => store::DEFAULT_KEEP,
            k => k.parse().map_err(|_| "Keep takes a number of run threads.".to_owned())?,
        };
        let remaining = match self.count.trim() {
            "" => None,
            c => Some(
                c.parse::<u32>()
                    .map_err(|_| "Runs takes a number, or nothing for no limit.".to_owned())?
                    .max(1),
            ),
        };
        let until = match self.until.trim() {
            "" => None,
            u => Some(cron::parse_date_end(u, host::utc_offset())?),
        };
        let mut s = base.cloned().unwrap_or_default();
        self.name.trim().clone_into(&mut s.name);
        self.when.trim().clone_into(&mut s.when);
        self.cwd.trim().clone_into(&mut s.cwd);
        // A folder typed in makes it run there.
        s.projectless = self.projectless && s.cwd.is_empty();
        self.prompt.trim().clone_into(&mut s.prompt);
        s.model = Some(self.model.trim().to_owned()).filter(|m| !m.is_empty());
        s.effort = Some(self.effort.trim().to_owned()).filter(|e| !e.is_empty());
        s.account = Some(self.account.clone()).filter(|a| !a.is_empty());
        s.worktree = self.worktree;
        s.skip_late = self.skip_late;
        s.allow = rules(&self.allow);
        s.deny = rules(&self.deny);
        s.ask = rules(&self.ask);
        s.keep = keep;
        s.remaining = remaining;
        s.until = until;
        s.enabled = self.enabled;
        Ok(s)
    }
}

// ---- Events -------------------------------------------------------------------

pub fn start_new(p: &mut Schedules) {
    open_draft(p, Draft::new_here());
}

fn open_draft(p: &mut Schedules, draft: Draft) {
    p.ui.draft = Some(draft);
    p.ui.confirm_delete = None;
    // The inputs exist once drawn: fill them then.
    let token = timer_token("fill");
    host::set_timer(30, &token);
    p.ui.fill = Some(token);
}

fn close_draft(p: &mut Schedules) {
    p.ui.draft = None;
    if let Some(view) = p.ui.view {
        host::focus_view_itself(view);
    }
}

pub fn handle(p: &mut Schedules, view: Option<&ViewInfo>, event: UiEvent) {
    if let Some(view) = view {
        p.ui.view = Some(view.id);
    }
    match event {
        UiEvent::Timer(token) if p.ui.clock.as_deref() == Some(token.as_str()) => {
            p.ui.clock = None;
            host::request_render();
        }
        UiEvent::Timer(token) if p.ui.fill.as_deref() == Some(token.as_str()) => {
            p.ui.fill = None;
            if let Some(draft) = &p.ui.draft {
                for (id, text) in draft.fields() {
                    host::set_input_text(id, text);
                }
                host::focus_input(if draft.id.is_some() { PROMPT } else { NAME });
            }
        }
        UiEvent::Action(action) => act(p, &action),
        UiEvent::InputChanged(state) => {
            if let Some(draft) = &mut p.ui.draft {
                draft.set(&state.id, state.text);
            }
        }
        UiEvent::InputKey((input, key)) => key_pressed(p, &input, &key),
        _ => {}
    }
}

/// A key the pane took (input empty) or an input intercepted.
fn key_pressed(p: &mut Schedules, input: &InputState, key: &str) {
    let Some(name) = p.ui.keys.resolve(&KEYS, input, key) else {
        return;
    };
    if p.ui.draft.is_some() {
        match name {
            "save" => act(p, "save"),
            "cancel" => close_draft(p),
            _ => {}
        }
        return;
    }
    // Not typing into the form: list keys only.
    if !input.id.is_empty() {
        return;
    }
    match name {
        "next" => step(p, 1),
        "prev" => step(p, -1),
        "new" => start_new(p),
        "cancel" => p.ui.confirm_delete = None,
        "save" => {}
        other => {
            if let Some(id) = selected_id(p) {
                act(p, &action(other, id));
            }
        }
    }
}

fn selected_id(p: &Schedules) -> Option<String> {
    p.ui.selected
        .clone()
        .filter(|id| p.index(id).is_some())
        .or_else(|| p.list.first().map(|s| s.id.clone()))
}

fn step(p: &mut Schedules, by: isize) {
    let here = selected_id(p).and_then(|id| p.index(&id)).unwrap_or(0);
    let Some(next) = here.checked_add_signed(by).filter(|ix| *ix < p.list.len()) else { return };
    p.ui.selected = Some(p.list[next].id.clone());
    p.ui.confirm_delete = None;
    host::scroll_to_child(ROWS, u32::try_from(next).unwrap_or(u32::MAX));
}

fn act(p: &mut Schedules, action: &str) {
    let (name, arg) = action.split_once(':').unwrap_or((action, ""));
    match name {
        "focus" => {
            if let Some(view) = p.ui.view {
                host::focus_view_itself(view);
            }
            return;
        }
        "new" => return start_new(p),
        "pause-all" => return p.toggle_pause_all(),
        "save" => return save(p),
        "cancel" => return close_draft(p),
        "skip-late" => {
            if let Some(d) = &mut p.ui.draft {
                d.skip_late = !d.skip_late;
            }
            return;
        }
        "worktree" => {
            if let Some(d) = &mut p.ui.draft {
                d.worktree = !d.worktree;
            }
            return;
        }
        "enabled" => {
            if let Some(d) = &mut p.ui.draft {
                d.enabled = !d.enabled;
            }
            return;
        }
        "preset" => {
            if let Some(d) = &mut p.ui.draft {
                arg.clone_into(&mut d.when);
                d.error = None;
                host::set_input_text(WHEN, arg);
            }
            return;
        }
        "model" => {
            if let Some(d) = &mut p.ui.draft {
                arg.clone_into(&mut d.model);
                host::set_input_text(MODEL, arg);
            }
            return;
        }
        "account" => {
            if let Some(d) = &mut p.ui.draft {
                arg.clone_into(&mut d.account);
            }
            return;
        }
        "thread" => {
            host::open(&Ref::thread(arg).to_string(), Placement::Auto);
            return;
        }
        _ => {}
    }
    let Some(ix) = p.index(arg) else { return };
    p.ui.selected = Some(arg.to_owned());
    if name != "delete" {
        p.ui.confirm_delete = None;
    }
    match name {
        "edit" => {
            let draft = Draft::of(&p.list[ix]);
            open_draft(p, draft);
        }
        "run" => {
            if !host::refuse_hal_input("run a schedule") {
                p.run_now(ix);
            }
        }
        "toggle" => {
            let on = p.list[ix].enabled;
            // Pausing is always fine; resuming starts unattended runs.
            if on || !host::refuse_hal_input("resume a schedule") {
                p.set_enabled(ix, !on);
            }
        }
        "delete" => {
            if p.ui.confirm_delete.as_deref() == Some(arg) {
                p.ui.confirm_delete = None;
                p.remove(ix);
            } else {
                p.ui.confirm_delete = Some(arg.to_owned());
            }
        }
        "open" => {
            let thread =
                p.runs.iter().rev().filter(|r| r.schedule == arg).find_map(|r| r.thread.clone());
            if let Some(thread) = thread.or_else(|| p.list[ix].header.clone()) {
                host::open(&Ref::thread(thread).to_string(), Placement::Auto);
            }
        }
        // "select": selected above.
        _ => {}
    }
}

fn save(p: &mut Schedules) {
    let Some(draft) = p.ui.draft.clone() else { return };
    // A thread driving the pane with `hal` mustn't get round its own rules:
    // from a thread, schedules go through `hal call`, which checks.
    if host::refuse_hal_input("save a schedule") {
        return;
    }
    let base = draft.id.as_deref().and_then(|id| p.index(id)).map(|ix| p.list[ix].clone());
    let result = draft.build(base.as_ref()).and_then(|s| p.put(s));
    match result {
        Ok(id) => {
            p.ui.selected = Some(id);
            close_draft(p);
        }
        Err(err) => {
            if let Some(d) = &mut p.ui.draft {
                d.error = Some(err);
            }
        }
    }
}

// ---- Drawing --------------------------------------------------------------------

pub fn render(p: &mut Schedules, view: &ViewInfo) -> El {
    p.ui.view = Some(view.id);
    p.ui.keys.sync(&KEYS);
    // "Next run in…" and run ages move with the clock.
    if p.ui.clock.is_none() && !p.list.is_empty() {
        let token = timer_token("clock");
        host::set_timer(CLOCK_MS, &token);
        p.ui.clock = Some(token);
    }
    let body = match &p.ui.draft {
        Some(draft) => form(p, draft),
        None => list(p, view.id),
    };
    div().size_full().flex_col().on_click("focus").child(body)
}

fn key_hint(_p: &Schedules, name: &str) -> String {
    keys::first(name).as_deref().map(key_label).unwrap_or_default()
}

fn key_label(key: &str) -> String {
    match key {
        "down" => "↓".into(),
        "up" => "↑".into(),
        "enter" => hal_sdk::util::pretty_keys("enter"),
        "escape" => hal_sdk::util::mac_or("esc", "escape"),
        other => util::pretty_keys(other),
    }
}

fn header(p: &Schedules) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(14.)
        .py(10.)
        .border_b(1.)
        .border_color("border")
        .child(icon("refresh").size(14.).text_color("text-muted"))
        .child(text("Schedules").text_sm().semibold())
        .child(div().flex_1())
        .when(p.paused, |d| d.child(text("All paused").text_xs().text_color("warning")))
        .child(
            ghost_button(if p.paused { "Resume all" } else { "Pause all" })
                .text_xs()
                .on_click("pause-all"),
        )
        .child(
            button(format!("New  {}", key_hint(p, "new")))
                .text_xs()
                .tooltip("New schedule".to_owned())
                .on_click("new"),
        )
}

fn list(p: &Schedules, view_id: u64) -> El {
    let selected = selected_id(p);
    let (now, offset) = (host::now(), host::utc_offset());
    let rows =
        p.list.iter().map(|s| row(p, s, selected.as_deref() == Some(s.id.as_str()), now, offset));
    let empty = p.list.is_empty().then(|| {
        div()
            .p(20.)
            .flex_col()
            .gap(8.)
            .child(text("No schedules yet").text_sm().text_color("text-muted"))
            .child(
                text(
                    "A schedule runs a prompt on a timer (every 30 minutes, weekdays at 9, any cron \
                     expression), each time in a new background thread nested under the schedule in \
                     the sidebar. You hear about a run only when it fails, needs you, or flags something.",
                )
                .text_xs()
                .text_color("text-faint"),
            )
            .child(div().pt(4.).child(primary_button("New schedule").on_click("new")))
    });
    div()
        .size_full()
        .flex_col()
        .child(header(p))
        .child(
            div()
                .id(ROWS)
                .flex_1()
                .min_h_0()
                .scroll_y()
                .flex_col()
                .p(6.)
                .gap(2.)
                .children(rows)
                .when_some(empty, |d, e| d.child(e)),
        )
        .when(!p.list.is_empty(), |d| d.child(hints(p, host::focused_view() == Some(view_id))))
}

fn hints(p: &Schedules, focused: bool) -> El {
    keys::hint_bar(focused, || {
        let k = |name: &str| key_hint(p, name);
        [
            (format!("{}{}", k("prev"), k("next")), "select"),
            (k("open"), "latest run"),
            (k("run"), "run now"),
            (k("toggle"), "pause"),
            (k("edit"), "edit"),
            (k("delete"), "delete"),
        ]
    })
}

fn row(p: &Schedules, s: &Schedule, selected: bool, now: u64, offset: i32) -> El {
    let last = p.runs.iter().rev().find(|r| r.schedule == s.id);
    let running = last.is_some_and(|r| r.status.active());
    let state = if !s.enabled {
        s.ended.clone().unwrap_or_else(|| "Paused".into())
    } else if p.paused {
        "Paused (all)".into()
    } else {
        match p.next_run(s) {
            Some(next) => format!("Next {}", cron::label(next, now, offset)),
            None => "Never comes up".into(),
        }
    };
    let dot = match last {
        Some(r) => r.status.color(),
        None => "text-faint",
    };
    // A one-off's date is in its state ("Next Wed 20 Jan 09:00"): say "Once".
    let once = cron::parse_when(&s.when, now, offset).is_ok_and(|w| w.is_once());
    let mut meta = vec![if once { "Once".to_owned() } else { s.when.clone() }, state];
    if let Some(r) = last {
        meta.push(format!("{} {}", r.status.title(), util::ago(r.at, now)));
    }
    let id = s.id.as_str();
    div()
        .flex_col()
        .rounded(8.)
        .when(selected, |d| d.bg("surface-hover"))
        .child(
            div()
                .flex_row()
                .items_start()
                .gap(8.)
                .px(8.)
                .py(6.)
                .rounded(8.)
                .hover(|st| st.bg("surface-hover"))
                .cursor_pointer()
                .on_click(action("select", id))
                .child(div().flex_none().pt(5.).child(if running {
                    spinner()
                } else {
                    div().size(7.).rounded_full().bg(dot)
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex_col()
                        .gap(2.)
                        .child(
                            text(s.name.clone())
                                .text_sm()
                                .text_color(if s.enabled { "text" } else { "text-muted" })
                                .truncate(),
                        )
                        .child(
                            text(meta.join(" · ")).text_xs().text_color("text-faint").truncate(),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .flex_row()
                        .gap(2.)
                        .child(
                            icon_button("arrow-up")
                                .tooltip("Run now".to_owned())
                                .on_click(action("run", id)),
                        )
                        .child(
                            icon_button(if s.enabled { "stop" } else { "refresh" })
                                .tooltip(if s.enabled { "Pause" } else { "Resume" }.to_owned())
                                .on_click(action("toggle", id)),
                        ),
                ),
        )
        .when(selected, |d| d.child(details(p, s, now, offset)))
}

/// The selected schedule, opened up: how it runs, its actions, its runs.
fn details(p: &Schedules, s: &Schedule, now: u64, offset: i32) -> El {
    let mut facts = vec![s.model.clone().unwrap_or_else(|| "Default model".into())];
    if let Some(e) = &s.effort {
        facts.insert(1, format!("{e} effort"));
    }
    if s.worktree {
        facts.push("New worktree per run".into());
    }
    if s.skip_late {
        facts.push("Skips runs over a day late".into());
    }
    if let Some(n) = s.remaining {
        facts.push(format!("{n} run{} left", if n == 1 { "" } else { "s" }));
    }
    if let Some(u) = s.until {
        facts.push(format!("until {}", cron::date(u, offset)));
    }
    let confirming = p.ui.confirm_delete.as_deref() == Some(s.id.as_str());
    let id = s.id.as_str();
    let runs: Vec<_> = p.runs.iter().rev().filter(|r| r.schedule == s.id).take(8).collect();
    div()
        .flex_col()
        .gap(8.)
        .px(23.)
        .pb(10.)
        .child(text(util::truncate_lines(&s.prompt, 4)).text_xs().text_color("text-muted"))
        .child(text(s.folder().to_owned()).text_xs().mono().text_color("text-faint").truncate())
        .child(text(facts.join(" · ")).text_xs().text_color("text-faint"))
        .when(!s.deny.is_empty(), |d| {
            d.child(
                text(format!("Denied: {}", s.deny.join(", ")))
                    .text_xs()
                    .text_color("text-faint")
                    .truncate(),
            )
        })
        .child(
            div()
                .flex_row()
                .flex_wrap()
                .gap(6.)
                .child(
                    button(format!("Run now  {}", key_hint(p, "run")))
                        .text_xs()
                        .on_click(action("run", id)),
                )
                .child(
                    button(format!(
                        "{}  {}",
                        if s.enabled { "Pause" } else { "Resume" },
                        key_hint(p, "toggle")
                    ))
                    .text_xs()
                    .on_click(action("toggle", id)),
                )
                .child(
                    button(format!("Edit  {}", key_hint(p, "edit")))
                        .text_xs()
                        .on_click(action("edit", id)),
                )
                .child(
                    if confirming {
                        primary_button(format!("Delete? {} again", key_hint(p, "delete")))
                            .bg("danger")
                    } else {
                        ghost_button(format!("Delete  {}", key_hint(p, "delete")))
                    }
                    .text_xs()
                    .on_click(action("delete", id)),
                ),
        )
        .child(
            div()
                .flex_col()
                .gap(1.)
                .child(text("Recent runs").text_xs().semibold().text_color("text-faint"))
                .when(runs.is_empty(), |d| {
                    d.child(text("None yet").text_xs().text_color("text-faint"))
                })
                .children(runs.into_iter().map(|r| {
                    let mut line =
                        format!("{} · {}", cron::label(r.at, now, offset), r.status.title());
                    if r.by_hand {
                        line.push_str(" (by hand)");
                    }
                    div()
                        .flex_row()
                        .items_center()
                        .gap(6.)
                        .px(4.)
                        .py(2.)
                        .rounded(4.)
                        .when_some(r.thread.clone(), |d, t| {
                            d.cursor_pointer()
                                .hover(|st| st.bg("surface"))
                                .on_click(action("thread", t))
                        })
                        .child(div().flex_none().size(6.).rounded_full().bg(r.status.color()))
                        .child(text(line).text_xs().text_color("text-muted").flex_none())
                        .child(text(r.note.clone()).text_xs().text_color("text-faint").truncate())
                })),
        )
}

fn label(title: &str) -> El {
    text(title).text_xs().semibold().text_color("text-muted")
}

fn field(id: &str, placeholder: &str, lines: u32, keys: &[&str]) -> El {
    div()
        .px(10.)
        .py(6.)
        .rounded(8.)
        .bg("surface")
        .border_1()
        .border_color("border-strong")
        .text_sm()
        .child(text_input(id, placeholder).max_lines(lines).intercept(keys))
}

/// The accounts a run on `model` can use, as (id, name): its provider's,
/// as it lists them. With no model, those of `project_model` (the
/// project's default) or Settings' default; with neither, every provider's.
pub fn accounts(model: Option<&str>, project_model: Option<String>) -> Vec<(String, String)> {
    let model = model.filter(|m| !m.is_empty()).map(str::to_owned);
    let model = model.or(project_model).or_else(|| host::new_thread_defaults().model);
    // Qualified: a bare id is Claude's.
    let model = model.map(|m| hal_sdk::models::saved_model_id(&m));
    choices(&hal_sdk::accounts::Accounts::load_all(), model.as_deref(), |p| {
        hal_sdk::models::Providers::load().name(p).map(str::to_owned)
    })
}

/// The default model of the project at `cwd` (a saved schedule's folder).
pub fn project_model(cwd: &str) -> Option<String> {
    Some(cwd).filter(|c| !c.is_empty()).and_then(|c| host::get_project_settings(c).model)
}

/// [`project_model`] for a folder as typed in the form, from the saved
/// project settings only (their paths as `host::projects()` reports them): nothing is resolved
/// on the disk while the user types. The deepest project holding it wins.
fn typed_project_model(
    cwd: &str,
    settings: Vec<(String, host::ProjectSettings)>,
) -> Option<String> {
    let cwd = cwd.trim().trim_end_matches('/');
    let holds = |path: &str| {
        let path = path.trim_end_matches('/');
        cwd == path || cwd.strip_prefix(path).is_some_and(|rest| rest.starts_with('/'))
    };
    let found = settings.into_iter().filter(|(path, _)| !cwd.is_empty() && holds(path));
    found.max_by_key(|(path, _)| path.len()).and_then(|(_, s)| s.model)
}

/// [`accounts`] from `all`; `name` is a provider's name, which tells
/// accounts apart once several providers list some.
fn choices(
    all: &[hal_sdk::accounts::Accounts],
    model: Option<&str>,
    name: impl Fn(&str) -> Option<String>,
) -> Vec<(String, String)> {
    let provider = model.and_then(|m| m.split_once(':')).map(|(p, _)| p);
    let lists: Vec<_> = all.iter().filter(|a| provider.is_none_or(|p| a.provider == p)).collect();
    let several = lists.len() > 1;
    let mut out: Vec<(String, String)> = Vec::new();
    for list in lists {
        let provider = if several { name(&list.provider) } else { None };
        for a in &list.list {
            if out.iter().any(|(id, _)| *id == a.id) {
                continue;
            }
            let label = match &provider {
                Some(p) => format!("{} · {p}", a.name),
                None => a.name.clone(),
            };
            out.push((a.id.clone(), label));
        }
    }
    out
}

fn chip(title: &str, act: String, on: bool) -> El {
    div()
        .px(8.)
        .py(2.)
        .rounded_full()
        .text_xs()
        .border_1()
        .border_color(if on { "accent" } else { "border" })
        .text_color(if on { "text" } else { "text-muted" })
        .cursor_pointer()
        .hover(|s| s.bg("surface-hover"))
        .on_click(act)
        .child(title.to_owned())
}

fn toggle(title: &str, on: bool, act: &str) -> El {
    hal_sdk::ui::toggle(title, on, act)
}

fn form(p: &Schedules, d: &Draft) -> El {
    let keys: Vec<String> = ["save", "cancel"].iter().flat_map(|n| host::keys_for(n)).collect();
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    let (now, offset) = (host::now(), host::utc_offset());
    let timing = match cron::parse_when(&d.when, now, offset) {
        Ok(when) => {
            let times = cron::upcoming(&when, now, offset, 3);
            match (times.as_slice(), when.is_once()) {
                ([], true) => text("That time has passed").text_xs().text_color("danger"),
                ([], false) => text("Never comes up").text_xs().text_color("danger"),
                ([once], true) => text(format!("Once: {once}, then it turns itself off"))
                    .text_xs()
                    .text_color("text-faint"),
                _ => text(format!("Next: {}", times.join(", "))).text_xs().text_color("text-faint"),
            }
        }
        Err(err) => text(err).text_xs().text_color("danger"),
    };
    let models = host::models();
    let accounts =
        accounts(Some(d.model.as_str()), typed_project_model(&d.cwd, host::all_project_settings()));
    let section = |title: &str, body: El| div().flex_col().gap(4.).child(label(title)).child(body);
    div()
        .size_full()
        .flex_col()
        .child(
            div()
                .flex_none()
                .flex_row()
                .items_center()
                .gap(8.)
                .px(14.)
                .py(10.)
                .border_b(1.)
                .border_color("border")
                .child(text(if d.id.is_some() { "Edit schedule" } else { "New schedule" }).text_sm().semibold())
                .child(div().flex_1())
                .child(ghost_button(format!("Cancel  {}", key_hint(p, "cancel"))).text_xs().on_click("cancel"))
                .child(primary_button(format!("Save  {}", key_hint(p, "save"))).text_xs().on_click("save")),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .scroll_y()
                .flex_col()
                .gap(14.)
                .p(14.)
                .when_some(d.error.clone(), |el, err| el.child(text(err).text_sm().text_color("danger")))
                .child(section("Name", field(NAME, "Morning CI check", 1, &keys)))
                .child(section(
                    "Prompt",
                    div()
                        .flex_col()
                        .gap(4.)
                        .child(field(PROMPT, "What should each run do? It starts fresh every time.", 12, &keys))
                        .child(
                            text("Runs are unattended. A reply starting with ALERT: notifies you.")
                                .text_xs()
                                .text_color("text-faint"),
                        ),
                ))
                .child(section(
                    "When",
                    div()
                        .flex_col()
                        .gap(6.)
                        .child(field(WHEN, "weekdays 9:00, every 30m, once: jan 20 9:00 or in 2h, or cron: 30 8 * * 1-5", 1, &keys))
                        .child(
                            div()
                                .flex_row()
                                .flex_wrap()
                                .gap(4.)
                                .children(PRESETS.iter().map(|w| chip(w, action("preset", w), d.when.trim() == *w)))
                                .child({
                                    // A one-off: tomorrow at 9, as the date it's kept as.
                                    let tomorrow = format!("on {} 09:00", cron::date(now + 86_400, offset));
                                    let on = d.when.trim() == tomorrow;
                                    chip("once: tomorrow 9:00", action("preset", &tomorrow), on)
                                }),
                        )
                        .child(timing),
                ))
                .child(section("Folder", field(CWD, if d.projectless { store::NO_PROJECT } else { "/path/to/project" }, 1, &keys)))
                .child(section(
                    "Model",
                    div()
                        .flex_col()
                        .gap(6.)
                        .child(field(MODEL, "Default (as for a new thread)", 1, &keys))
                        .when(!models.is_empty(), |el| {
                            el.child(div().flex_row().flex_wrap().gap(4.).children(
                                models.iter().map(|m| chip(&m.display_name, action("model", &m.value), d.model == m.value)),
                            ))
                        })
                        .child(field(EFFORT, "Effort: default, or low / medium / high…", 1, &keys)),
                ))
                // Also while it names one, so one that was removed can go back to Default.
                .when(accounts.len() > 1 || !d.account.is_empty(), |el| {
                    el.child(section(
                        "Account",
                        div()
                            .flex_row()
                            .flex_wrap()
                            .gap(4.)
                            .child(chip("Default", action("account", ""), d.account.is_empty()))
                            .children(accounts.iter().map(|(id, name)| chip(name, action("account", id), d.account == *id))),
                    ))
                })
                .child(section(
                    "Permissions",
                    div()
                        .flex_col()
                        .gap(6.)
                        .child(
                            text("Runs start in auto mode; these rules limit them.")
                                .text_xs()
                                .text_color("text-faint"),
                        )
                        .child(text("Deny (one rule per line)").text_xs().text_color("text-faint"))
                        .child(field(DENY, "Bash(git push:*)", 4, &keys))
                        .child(text("Allow").text_xs().text_color("text-faint"))
                        .child(field(ALLOW, "Bash(npm test:*)", 4, &keys))
                        .child(text("Always ask").text_xs().text_color("text-faint"))
                        .child(field(ASK, "", 4, &keys))
                        .child(
                            text("Nobody is there to answer a prompt: a run that asks waits, and you're notified.")
                                .text_xs()
                                .text_color("text-faint"),
                        ),
                ))
                .child(section(
                    "Runs",
                    div()
                        .flex_col()
                        .gap(8.)
                        .child(toggle("Each run in a new git worktree", d.worktree, "worktree"))
                        .child(toggle(
                            "Skip runs missed by more than a day (the app was closed or this device was asleep)",
                            d.skip_late,
                            "skip-late",
                        ))
                        .child(toggle("On", d.enabled, "enabled"))
                        .child(
                            div()
                                .flex_row()
                                .gap(8.)
                                .child(div().flex_1().flex_col().gap(2.).child(text("Keep in sidebar").text_xs().text_color("text-faint")).child(field(KEEP, "10", 1, &keys)))
                                .child(div().flex_1().flex_col().gap(2.).child(text("Stop after runs").text_xs().text_color("text-faint")).child(field(COUNT, "no limit", 1, &keys)))
                                .child(div().flex_1().flex_col().gap(2.).child(text("Stop after date").text_xs().text_color("text-faint")).child(field(UNTIL, "YYYY-MM-DD", 1, &keys))),
                        ),
                )),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The form finds a typed folder's project default from the saved
    /// settings alone: the deepest project holding it.
    #[test]
    fn a_typed_folder_finds_its_projects_model_in_memory() {
        let saved = |path: &str, model: Option<&str>| {
            (
                path.to_owned(),
                host::ProjectSettings {
                    name: None,
                    initials: None,
                    provider: None,
                    model: model.map(str::to_owned),
                    effort: None,
                    auto_archive_hours: None,
                },
            )
        };
        let settings = || {
            vec![
                saved("/w/app", Some("hal.codex:gpt-6")),
                saved("/w/app/sub", Some("hal.claude:opus")),
                saved("/w/other", None),
            ]
        };
        let model = |cwd: &str| typed_project_model(cwd, settings());
        assert_eq!(model("/w/app").as_deref(), Some("hal.codex:gpt-6"));
        assert_eq!(model(" /w/app/src/ ").as_deref(), Some("hal.codex:gpt-6"));
        assert_eq!(model("/w/app/sub/x").as_deref(), Some("hal.claude:opus"), "the deepest");
        assert_eq!(model("/w/apple"), None, "not a prefix of a name");
        assert_eq!(model("/w/other"), None);
        assert_eq!(model(""), None);
    }

    /// A run's account choices are its model's provider's; with the default
    /// model, every provider's, told apart by provider once several list
    /// some (an id both use is offered once).
    #[test]
    fn the_account_choices_are_the_models_providers() {
        use hal_sdk::accounts::Accounts;
        let all = [
            Accounts::parse(
                "hal.claude",
                r#"{"list":[{"id":"main","name":"Main"},{"id":"work","name":"Work"}]}"#,
            )
            .unwrap(),
            Accounts::parse(
                "hal.codex",
                r#"{"list":[{"id":"work","name":"Lab"},{"id":"team","name":"Team"}]}"#,
            )
            .unwrap(),
        ];
        let name =
            |p: &str| Some(if p == "hal.codex" { "Codex" } else { "Claude Code" }.to_owned());
        let ids = |model| choices(&all, model, name);
        let pair = |id: &str, label: &str| (id.to_owned(), label.to_owned());
        assert_eq!(ids(Some("hal.claude:opus")), [pair("main", "Main"), pair("work", "Work")]);
        assert_eq!(ids(Some("hal.codex:gpt-6")), [pair("work", "Lab"), pair("team", "Team")]);
        assert!(ids(Some("hal.antigravity:g")).is_empty(), "lists none");
        assert_eq!(
            ids(None),
            [
                pair("main", "Main · Claude Code"),
                pair("work", "Work · Claude Code"),
                pair("team", "Team · Codex"),
            ]
        );
    }

    #[test]
    fn new_draft_uses_local_workspace_folder_and_leaves_remote_or_empty_blank() {
        // Local thread in a linked worktree gets its checkout folder.
        let wt = Draft::new_from_here(
            &workspace::Here::Thread("t-wt".into()),
            |_| Some("/repo/.hal/worktrees/feat".into()),
            &[],
        );
        assert_eq!(wt.cwd, "/repo/.hal/worktrees/feat");

        // Local project-tagged workspace gets the project folder.
        let proj = Draft::new_from_here(
            &workspace::Here::Project("/repo".into()),
            |_| Some("/repo".into()),
            &[],
        );
        assert_eq!(proj.cwd, "/repo");

        // Remote thread and remote project leave cwd blank without calling folder lookup.
        let remote_t = Draft::new_from_here(
            &workspace::Here::Thread("remote:srv1:r1".into()),
            |_| unreachable!("remote workspace must not look up local folder"),
            &[],
        );
        assert_eq!(remote_t.cwd, "");

        let remote_p = Draft::new_from_here(
            &workspace::Here::Project("remote:srv1:/srv/p".into()),
            |_| unreachable!("remote workspace must not look up local folder"),
            &[],
        );
        assert_eq!(remote_p.cwd, "");

        // Empty workspace leaves cwd blank.
        let nothing = Draft::new_from_here(&workspace::Here::Nothing, |_| None, &[]);
        assert_eq!(nothing.cwd, "");
        assert!(!nothing.projectless);
    }

    #[test]
    fn a_draft_from_a_chat_with_no_project_runs_as_such_chats() {
        let chats = vec!["chat".to_owned()];
        let d = Draft::new_from_here(
            &workspace::Here::Thread("chat".into()),
            |_| unreachable!("a chat's own folder is never offered"),
            &chats,
        );
        assert!(d.projectless);
        assert_eq!(d.cwd, "");
        let s = Draft { name: "n".into(), prompt: "p".into(), ..d.clone() }.build(None).unwrap();
        assert!(s.projectless);
        assert_eq!(s.cwd, "");
        // A folder typed in makes it an ordinary schedule.
        let s = Draft { cwd: " /repo ".into(), ..d }.build(None).unwrap();
        assert!(!s.projectless);
        assert_eq!(s.cwd, "/repo");
    }
}
