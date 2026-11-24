//! The mini-agent: a small, cheap model (Haiku by default) for quick
//! questions about Hal and the threads in it, and for small chores, from a
//! compact window on ⌘⇧K over whatever you're doing.
//!
//! - **One conversation a day**, split at local midnight: a Claude Code
//!   thread this plugin starts in the app's data folder, so no project's
//!   CLAUDE.md loads. It stands above every project and asks which one when
//!   something needs one. Each new day's instructions list the earlier days'
//!   threads, so it can look back.
//! - **The window** opens on the input with the last exchange below it;
//!   ↑ shows earlier ones. The question carries the thread you were in, as
//!   context, not as a project to default to.
//! - **It acts with confirmation.** The thread runs in ask mode with an ask
//!   rule on every `hal` command; [`policy`] answers the calls that only
//!   read, and the rest wait as an action card (↵ allows, esc skips). With
//!   the window closed, the app's own "needs you" toast says one waits.
//! - **Model:** Settings › Mini-agent (Haiku at low effort unless changed);
//!   ⌥M picks another for the next question only.
//! - **Hand-off:** ⌘↵ picks a project and starts a normal thread there with
//!   the question and the answer so far.
//! - **Sidebar:** a section of its own (`hal.sidebar/sections`) listing the
//!   days; the sidebar leaves its threads out of the project lists.

mod day;
mod policy;

use std::collections::{BTreeMap, HashMap};

use hal_sdk::{
    interests::{self, Interest, Topic},
    *,
};

const ID: &str = "hal.mini-agent";
/// The compact window.
const WINDOW: &str = "ask";
/// The sidebar section listing the days.
const SECTION: &str = "days";
const SETTINGS_PANEL: &str = "settings";
/// Where the sidebar mounts sections above the projects.
const SIDEBAR_SECTIONS: &str = "hal.sidebar/sections";
const INPUT: &str = "mini-agent";
/// The window's scrolling box of exchanges.
const BODY: &str = "mini-agent-body";
/// `host::kv`: the days' threads, `{"2026-11-24": "<thread id>"}`.
const DAYS_KEY: &str = "days";
/// `host::kv`: the model (a `model-info.value`; "" for Claude Code's
/// default) and effort ("" for the model's default). Unset: Haiku, low.
const MODEL_KEY: &str = "model";
const EFFORT_KEY: &str = "effort";
const DEFAULT_EFFORT: &str = "low";
/// `session`: what's typed in the window.
const DRAFT_KEY: &str = "draft";
/// Days the sidebar section lists before "Show more".
const SHOWN_DAYS: usize = 5;
/// Earlier days named in a new day's instructions.
const EARLIER_DAYS: usize = 7;
/// The first line of a question that carries the focused thread.
const CONTEXT_TAG: &str = "<focused-thread";
/// The window caps its height here; the body scrolls.
const MAX_H: f32 = 560.;

/// Keys the window's input takes: (name, title, defaults). Enter asks (or
/// allows a card when nothing's typed) and Esc skips a card or closes.
const KEYS: [(&str, &str, &[&str]); 4] = [
    ("model", "Mini-agent: Another model for the next question", &["alt-m"]),
    ("handoff", "Mini-agent: Hand off to a full thread", &["cmd-enter"]),
    ("earlier", "Mini-agent: Show an earlier exchange", &["up"]),
    ("later", "Mini-agent: Show fewer exchanges", &["down"]),
];

/// What the mini-agent may never do. AskUserQuestion: it asks in text,
/// which the window shows; subagents: it's meant to be cheap.
const DENY: [&str; 6] = ["Edit", "Write", "NotebookEdit", "AskUserQuestion", "Agent", "Task"];

#[derive(Default)]
struct MiniAgent {
    /// Each day's thread, by day key ("2026-11-24"), oldest first.
    days: BTreeMap<String, String>,
    /// What's typed in the window.
    draft: String,
    /// Exchanges the window shows, counting back from the latest (≥ 1).
    shown: usize,
    /// The model for the next question only (⌥M).
    next_model: Option<String>,
    /// The thread you were in when the window opened.
    focused: Option<String>,
    /// Choosing a project to hand off to.
    handoff: Option<Handoff>,
    /// A hand-off's message, waiting for its new thread to be the active one.
    pending_send: Option<String>,
    /// Why the last question couldn't be asked.
    error: Option<String>,
    /// The sidebar section lists every day, not just the latest.
    all_days: bool,
    /// How many children the body had when last drawn (to scroll to the end).
    body_len: usize,
    /// There were exchanges before the ones last drawn (↑ shows one more).
    earlier: bool,
    /// What `KEYS` are bound to (read on first render, again once rebound).
    keys: Option<Vec<(&'static str, Vec<String>)>>,
    /// The `hal` CLI's path, which [`policy`] trusts in the shell.
    cli: String,
    /// The current thread's items as the window uses them, by revision.
    parts: Parts,
}

/// One transcript item, as the window uses it: tool outputs left out, so
/// a render copies little and parses nothing it parsed before.
#[derive(Clone)]
enum Part {
    Question(String),
    Answer(String),
    Step {
        line: String,
        /// Waiting for the user to allow it.
        card: Option<Card>,
        /// Waiting, but only reads: the plugin allows it (its tool id).
        auto: Option<String>,
        /// What the user skipped.
        skipped: Option<String>,
    },
    /// A turn's end, with its error if it failed.
    End(Option<String>),
    /// (text, is an error).
    Note(String, bool),
    Other,
}

/// [`Part`]s of one thread's items, by item id, with the revision each
/// was made from.
#[derive(Default)]
struct Parts {
    thread: String,
    by_item: HashMap<u64, (u64, Part)>,
}

struct Handoff {
    /// The project the keyboard is on.
    cursor: usize,
    /// What to send: the typed text, else the last question and its answer.
    text: String,
}

/// A permission prompt the user decides: (tool id, what it would do).
#[derive(Clone)]
struct Card {
    tool: String,
    what: String,
}

/// A question and what came of it.
#[derive(Default)]
struct Exchange {
    question: String,
    /// One line per tool call.
    steps: Vec<String>,
    /// Actions the user skipped, shown before the answer.
    skipped: Vec<String>,
    answers: Vec<String>,
    /// (text, is an error).
    notes: Vec<(String, bool)>,
    card: Option<Card>,
    /// Prompts waiting that only read (tool ids): the plugin allows them.
    auto: Vec<String>,
    /// Its turn has ended.
    ended: bool,
}

impl Plugin for MiniAgent {
    fn manifest(&self) -> Manifest {
        let built = manifest(ID, "Mini-agent")
            .description("A small, cheap agent above every project: ask about Hal and its threads")
            .window(WINDOW, "Mini-agent", WindowSize::Compact)
            .panel(SECTION, "Mini-agent days")
            .command("open", "Mini-agent", Some("cmd-shift-k"))
            .capability("threads");
        KEYS.iter()
            .fold(built, |m, (name, title, defaults)| m.key(name, title, defaults))
            .settings(SETTINGS_PANEL, "Mini-agent", "sparkle")
            .setting("model", "Mini-agent model", "mini agent model haiku cheap small quick ask")
            .setting("effort", "Mini-agent effort", "mini agent effort thinking reasoning")
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        self.days = util::restore(host::kv_get(DAYS_KEY)).unwrap_or_default();
        self.draft = session::get(DRAFT_KEY).unwrap_or_default();
        self.shown = 1;
        self.cli = hal_cli(&host::app_info().app_path);
        host::extend(&[Extension {
            point: SIDEBAR_SECTIONS.into(),
            panel: SECTION.into(),
            title: "Mini-agent".into(),
            icon: "sparkle".into(),
            summary: String::new(),
            order: 0,
        }]);
        self.subscribe();
        // Prompts that came while this plugin wasn't loaded to answer them.
        self.allow_reads();
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        // A day added since (cheap when nothing changed).
        self.subscribe();
        match view.surface.as_str() {
            SECTION => self.render_days(),
            SETTINGS_PANEL => render_settings(highlighted_setting(view).as_deref()),
            _ => self.render_window(),
        }
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Command(c) if c == "open" => self.toggle(),
            UiEvent::Timer(t) if t == "focus" => {
                host::set_input_text(INPUT, &self.draft);
                host::focus_input(INPUT);
            }
            UiEvent::InputChanged(state) if state.id == INPUT => {
                self.draft = state.text;
                session::set(DRAFT_KEY, &self.draft);
            }
            UiEvent::InputSubmit(state) if state.id == INPUT => {
                self.draft = state.text;
                self.submit();
            }
            UiEvent::InputKey((state, key)) if state.id == INPUT => self.key(&key),
            UiEvent::Action(a) => self.action(&a),
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ThreadInput(input)
                if input.pending && !input.question && self.is_mine(&input.thread) =>
            {
                self.prompted(&input.thread, &input.tool_id, input.item);
            }
            // A backstop for a prompt `ThreadInput` didn't settle.
            HostEvent::ThreadStatusChanged(status)
                if status.needs_input && self.is_mine(&status.thread) =>
            {
                self.allow_reads();
            }
            // Follow the answer, unless ↑ asked for earlier exchanges.
            HostEvent::ThreadItemsChanged((thread, _))
                if self.shown == 1
                    && self.current_thread().as_deref() == Some(thread.as_str())
                    && shown(&window_ref()) =>
            {
                host::scroll_to_child(BODY, position(self.body_len.saturating_sub(1)));
            }
            HostEvent::ActiveThreadChanged(Some(thread)) => {
                // A hand-off's new thread: fresh, so not one you switched to.
                if self.pending_send.is_some() && host::thread_items(&thread).is_empty() {
                    let text = self.pending_send.take().unwrap_or_default();
                    host::send(&thread, &text, &[]);
                }
            }
            HostEvent::KeybindingsChanged => self.keys = None,
            _ => {}
        }
    }
}

impl MiniAgent {
    // ---- Days ---------------------------------------------------------------

    fn today() -> i64 {
        day::local_day(host::now(), host::utc_offset())
    }

    /// Today's thread, if it has started and is still there.
    fn today_thread(&self) -> Option<String> {
        self.days.get(&day::key(Self::today())).filter(|id| host::thread(id).is_some()).cloned()
    }

    /// The conversation the window shows and answers for: today's, else
    /// one from an earlier day still working or waiting on a card (a turn
    /// that runs past midnight).
    fn current_thread(&self) -> Option<String> {
        self.today_thread().or_else(|| {
            let id = self.days.values().next_back()?;
            let info = host::thread(id)?;
            (info.status == ThreadStatus::Running || info.needs_input).then(|| id.clone())
        })
    }

    fn is_mine(&self, thread: &str) -> bool {
        self.days.values().any(|id| id == thread)
    }

    /// Say what this plugin cares about.
    fn subscribe(&self) {
        // The days in the sidebar, the projects to hand off to, and the
        // prompts and turns it answers (`threads`, every thread: it reads
        // the list and the active thread). The window shows what's said
        // only in its own days' threads (`thread-items`, just those). The
        // model chip and Settings list the models (`models`); hints show
        // keys (`keybindings`); the hand-off reads the data folder
        // (`settings`, as `app-info`).
        let days = self.days.values().map(String::as_str);
        interests::subscribe(&[
            Interest::all(Topic::Threads),
            Interest::threads(Topic::ThreadItems, days),
            Interest::all(Topic::Models),
            Interest::all(Topic::Keybindings),
            Interest::all(Topic::Settings),
        ]);
    }

    fn save_days(&self) {
        host::kv_set(DAYS_KEY, util::save(&self.days).as_deref());
    }

    // ---- The window ---------------------------------------------------------

    fn toggle(&mut self) {
        if shown(&window_ref()) {
            host::close_modal();
            return;
        }
        // Where you were: the thread its question is about, unless it's ours.
        self.focused = host::active_thread().filter(|t| !self.is_mine(t));
        self.shown = 1;
        self.handoff = None;
        self.error = None;
        self.allow_reads();
        host::open_modal(&format!("{ID}/{WINDOW}"), "{}");
        // The input exists once the window has drawn.
        host::set_timer(30, "focus");
    }

    fn sync_keys(&mut self) {
        if self.keys.is_none() {
            self.keys = Some(KEYS.iter().map(|(name, ..)| (*name, host::keys_for(name))).collect());
        }
    }

    fn keys_of(&self, name: &str) -> &[String] {
        self.keys
            .as_ref()
            .and_then(|keys| keys.iter().find(|(n, _)| *n == name))
            .map_or(&[], |(_, keys)| keys.as_slice())
    }

    /// The keys the input hands to us now: ↑/↓ only while nothing's typed
    /// (or a project is being picked), so they still move in a long question.
    fn intercepted(&self) -> Vec<&str> {
        let mut keys = vec!["escape"];
        keys.extend(self.keys_of("model").iter().map(String::as_str));
        keys.extend(self.keys_of("handoff").iter().map(String::as_str));
        if self.handoff.is_some() {
            keys.extend(["up", "down", "enter"]);
        } else if self.draft.is_empty() {
            keys.extend(self.keys_of("earlier").iter().map(String::as_str));
            keys.extend(self.keys_of("later").iter().map(String::as_str));
        }
        keys
    }

    fn key(&mut self, key: &str) {
        if let Some(handoff) = &mut self.handoff {
            let count = handoff_projects().len();
            match key {
                "up" => handoff.cursor = handoff.cursor.saturating_sub(1),
                "down" => handoff.cursor = (handoff.cursor + 1).min(count.saturating_sub(1)),
                "enter" => {
                    let at = handoff.cursor;
                    self.hand_off(at);
                }
                "escape" => self.handoff = None,
                _ => {}
            }
            return;
        }
        if key == "escape" {
            match self.card() {
                Some((thread, card)) => host::answer_permission(&thread, &card.tool, false, false),
                None => host::close_modal(),
            }
            return;
        }
        let Some(name) = KEYS
            .iter()
            .map(|(name, ..)| *name)
            .find(|name| self.keys_of(name).iter().any(|k| k == key))
        else {
            return;
        };
        match name {
            "model" => self.cycle_model(),
            "handoff" => self.start_handoff(),
            "earlier" if self.earlier => {
                self.shown += 1;
                host::scroll_to_child(BODY, 0);
            }
            "later" => self.shown = self.shown.saturating_sub(1).max(1),
            _ => {}
        }
    }

    fn action(&mut self, action: &str) {
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        match name {
            "open" => self.toggle(),
            "day" => host::open(&Ref::thread(arg).as_string(), Placement::Auto),
            "all-days" => self.all_days = !self.all_days,
            "cycle-model" => self.cycle_model(),
            "handoff" => self.start_handoff(),
            "handoff-to" => {
                if let Ok(at) = arg.parse() {
                    self.hand_off(at);
                }
            }
            "allow" | "skip" => {
                if let Some(thread) = self.current_thread() {
                    host::answer_permission(&thread, arg, name == "allow", false);
                }
            }
            "set-model" => host::kv_set(MODEL_KEY, Some(arg)),
            "set-effort" => host::kv_set(EFFORT_KEY, Some(arg)),
            _ => {}
        }
    }

    /// Enter: ask what's typed, or allow the card when nothing is.
    fn submit(&mut self) {
        if self.handoff.is_some() {
            return self.key("enter");
        }
        let text = self.draft.trim().to_owned();
        if text.is_empty() {
            if let Some((thread, card)) = self.card() {
                host::answer_permission(&thread, &card.tool, true, false);
            }
            return;
        }
        let message = self.compose(&text);
        let (model, effort) = self.model_for_next();
        let result = match self.today_thread() {
            Some(thread) => {
                // The setting may have changed since, or ⌥M picked another
                // model for the last question only.
                if let Some(info) = host::thread(&thread) {
                    if info.model != model {
                        host::set_model(&thread, model.as_deref());
                    }
                    if info.effort != effort {
                        host::set_effort(&thread, effort.as_deref());
                    }
                }
                host::send(&thread, &message, &[]);
                Ok(())
            }
            None => self.start_day(&message, model, effort),
        };
        match result {
            Ok(()) => {
                self.error = None;
                self.next_model = None;
                self.shown = 1;
                self.draft.clear();
                session::remove(DRAFT_KEY);
                host::set_input_text(INPUT, "");
            }
            Err(why) => self.error = Some(why),
        }
    }

    /// Start today's conversation with its first message.
    fn start_day(
        &mut self,
        message: &str,
        model: Option<String>,
        effort: Option<String>,
    ) -> Result<(), String> {
        let today = Self::today();
        let options = ThreadOptions {
            model,
            effort,
            mode: Some(PermissionMode::Ask),
            title: Some(format!("Mini-agent · {}", day::short(today))),
            instructions: Some(self.instructions(today)),
            rules: PermissionRules {
                deny: DENY.iter().map(|r| (*r).to_owned()).collect(),
                // Every `hal` command stops at a prompt: `policy` lets reads
                // through and shows the rest as cards.
                ask: vec!["hal".into()],
                allow: Vec::new(),
            },
            parent: None,
        };
        let id = host::start_thread_with(&host::app_info().data_dir, message, &options)?;
        self.days.insert(day::key(today), id);
        self.save_days();
        self.subscribe();
        Ok(())
    }

    /// The question as sent: the thread you were in first, as context.
    fn compose(&self, text: &str) -> String {
        let Some(info) = self.focused.as_deref().and_then(host::thread) else {
            return text.to_owned();
        };
        let status = if info.needs_input {
            "waiting for the user"
        } else if info.status == ThreadStatus::Running {
            "working"
        } else {
            "idle"
        };
        let title = info.title.unwrap_or_default().replace('"', "'");
        format!(
            "{CONTEXT_TAG} id=\"{}\" title=\"{title}\" project=\"{}\" status=\"{status}\" />\n{text}",
            info.id, info.cwd
        )
    }

    /// The system prompt a new day's thread gets.
    fn instructions(&self, today: i64) -> String {
        let info = host::app_info();
        let hal = hal_cli(&info.app_path);
        let docs = info.source_tree.map_or_else(String::new, |tree| {
            format!(
                "\n- Hal's own docs, when the question is about Hal itself: `{tree}/README.md` \
                 (how it fits together), `{tree}/docs/history/README.md` (what changed when)."
            )
        });
        let today_key = day::key(today);
        let earlier: Vec<String> = self
            .days
            .iter()
            .rev()
            .filter(|(key, _)| **key != today_key)
            .take(EARLIER_DAYS)
            .filter_map(|(key, id)| {
                Some(format!("  - {}: thread {id}", day::short(day::parse(key)?)))
            })
            .collect();
        let earlier = if earlier.is_empty() {
            String::new()
        } else {
            format!(
                "\n- Earlier days of this conversation (one thread a day), to look back when \
                 the user refers to them: `hal thread show <id> --last 20`.\n{}",
                earlier.join("\n")
            )
        };
        format!(
            "You are Hal's mini-agent. Halicarnassus (\"Hal\") is the desktop app the user runs \
Claude Code threads in. They open you with ⌘⇧K over whatever they're doing, to ask quick \
questions about Hal and the threads in it, or to have small chores done. This is today's \
conversation ({}); there's one a day.

Be brief: a few lines, no preamble. Answer, then stop.

You stand above every project: you have none of your own (your folder is Hal's data folder). \
Never assume one. When something needs a project (filing a task, starting a thread) and the user \
didn't name it, ask which, offering the likely ones.

A message may start with a `<focused-thread …/>` line: the thread the user was in when they \
asked. \"This thread\", \"it\" and \"here\" mean that one. It's context, not a project choice.

Finding things out (these run without asking):
- The `hal` tool (`mcp__hal__hal`; load it first with ToolSearch `select:mcp__hal__hal`), with a \
command's words as `args`: `[\"thread\", \"list\"]` lists threads (id, status, age, project, \
title); `[\"thread\", \"show\", \"<id>\", \"--last\", \"5\"]` shows a thread's status and last \
entries (start small, read further only if you need to); also `views`, `status`, `commands`, \
`notifications`, `log`. Threads titled \"Mini-agent · …\" are you: leave them out of answers \
about the user's threads.
- Read, Grep and Glob, on any file.{docs}
- A project's tasks, with Bash: `cd <project folder> && {hal} call tasks list` (or `show <id>`, \
`help`).{earlier}

Anything that changes something (messaging, stopping or starting a thread, filing or editing a \
task, opening panes, any other command) shows the user a card to allow or skip before it runs. \
So don't ask in text first: make the call, and the card asks. If they skip it, stop or offer \
something else. To file a task: `cd <project folder> && {hal} call tasks create \"<title>\" \
--description \"…\"`. To message a thread: the `hal` tool with `[\"thread\", \"send\", \"<id>\", \
\"<text>\"]`.

Don't edit files and don't start subagents. When a request needs real work (code changes, a long \
investigation), say so in one line: the user can hand it to a full thread with ⌘↵.",
            day::short(today)
        )
    }

    // ---- Models ---------------------------------------------------------------

    /// The model and effort for the next question: ⌥M's pick, else the
    /// setting.
    fn model_for_next(&self) -> (Option<String>, Option<String>) {
        let models = claude_models();
        let model = self.next_model.clone().or_else(|| setting_model(&models));
        let effort = setting_effort(model.as_deref(), &models);
        (model, effort)
    }

    /// ⌥M: the next model after the one the next question would use, then
    /// back to the setting's.
    fn cycle_model(&mut self) {
        let models = claude_models();
        let default = setting_model(&models);
        let choices: Vec<String> = models
            .into_iter()
            .map(|m| m.value)
            .filter(|value| Some(value) != default.as_ref())
            .collect();
        let at = self.next_model.as_ref().and_then(|m| choices.iter().position(|c| c == m));
        self.next_model = match at {
            None => choices.first().cloned(),
            Some(ix) => choices.get(ix + 1).cloned(),
        };
    }

    // ---- Hand-off ---------------------------------------------------------------

    /// ⌘↵: what's typed, else the last question and its answer, to a project
    /// you pick.
    fn start_handoff(&mut self) {
        let typed = self.draft.trim();
        let text = if typed.is_empty() {
            let Some(thread) = self.current_thread() else { return };
            let Some(last) = self.exchanges(&thread, 1).0.pop() else { return };
            let answer = last.answers.join("\n\n");
            if answer.is_empty() {
                last.question
            } else {
                format!(
                    "{}\n\n---\nHanded over from the mini-agent, which answered:\n\n{answer}",
                    last.question
                )
            }
        } else {
            typed.to_owned()
        };
        // Start on the project of the thread you were in.
        let here = self.focused.as_deref().and_then(host::thread).map(|t| t.cwd);
        let cursor = handoff_projects().iter().position(|p| Some(&p.path) == here.as_ref());
        self.handoff = Some(Handoff { cursor: cursor.unwrap_or(0), text });
    }

    fn hand_off(&mut self, at: usize) {
        let Some(handoff) = self.handoff.take() else { return };
        let Some(project) = handoff_projects().into_iter().nth(at) else { return };
        // A thread of the user's own (not one this plugin starts, which the
        // sidebar would file under the mini-agent): sent once it's active.
        self.pending_send = Some(handoff.text);
        self.draft.clear();
        session::remove(DRAFT_KEY);
        host::close_modal();
        host::new_pane_thread(Some(&project.path));
    }

    // ---- Permission prompts ---------------------------------------------------

    /// One of our threads stopped at a permission prompt: answer reads, and
    /// leave the rest for a card. (With the window closed, the app's own
    /// "needs you" toast says so, as for any thread.)
    fn prompted(&self, thread: &str, tool: &str, item: u64) {
        let Some(Item::Tool(call)) = host::thread_item(thread, item) else { return };
        if call.id == tool && policy::reads(&call.name, &call.input, &self.cli) {
            host::answer_permission(thread, tool, true, false);
        }
    }

    /// Allow every read still waiting in the current conversation: ones
    /// whose `ThreadInput` came while this plugin was reloading, or whose
    /// answer didn't take.
    fn allow_reads(&mut self) {
        let Some(thread) = self.current_thread() else { return };
        let Some(last) = self.exchanges(&thread, 1).0.pop() else { return };
        for tool in last.auto {
            host::answer_permission(&thread, &tool, true, false);
        }
    }

    /// The card waiting in the current conversation, if any.
    fn card(&mut self) -> Option<(String, Card)> {
        let thread = self.current_thread()?;
        let card = self.exchanges(&thread, 1).0.pop()?.card?;
        Some((thread, card))
    }

    /// The last `count` exchanges of `thread`, oldest first, and whether
    /// there are earlier ones. Reads items from the end only as far as it
    /// needs, and only the ones that changed since it last did.
    fn exchanges(&mut self, thread: &str, count: usize) -> (Vec<Exchange>, bool) {
        if self.parts.thread != thread {
            self.parts = Parts { thread: thread.to_owned(), by_item: HashMap::new() };
        }
        let keys = host::thread_items(thread);
        let mut parts = Vec::new();
        let mut questions = 0;
        let mut start = 0;
        for (ix, key) in keys.iter().enumerate().rev() {
            let part = match self.parts.by_item.get(&key.id) {
                Some((rev, part)) if *rev == key.rev => part.clone(),
                _ => {
                    let Some(item) = host::thread_item(thread, key.id) else { continue };
                    let part = to_part(item, &self.cli);
                    self.parts.by_item.insert(key.id, (key.rev, part.clone()));
                    part
                }
            };
            let question = matches!(part, Part::Question(_));
            parts.push(part);
            if question {
                questions += 1;
                if questions == count.max(1) {
                    start = ix;
                    break;
                }
            }
        }
        parts.reverse();
        (group(parts), start > 0)
    }

    // ---- Drawing --------------------------------------------------------------

    fn render_window(&mut self) -> El {
        self.sync_keys();
        let thread = self.current_thread();
        let info = thread.as_deref().and_then(host::thread);
        let shown = self.shown;
        let (exchanges, earlier) =
            thread.as_deref().map(|t| self.exchanges(t, shown)).unwrap_or_default();
        self.earlier = earlier;
        let running = info.as_ref().is_some_and(|i| i.status == ThreadStatus::Running);
        let has_card = exchanges.last().is_some_and(|e| e.card.is_some());

        let models = host::models();
        let providers = models::Providers::load();
        let model =
            self.next_model.clone().or_else(|| setting_model(&claude_of(&models, &providers)));
        let (_, model_name) = models::selected_model_name(model.as_deref(), &models, &providers);
        let placeholder = if has_card {
            "↵ allow · esc skip · or type a reply"
        } else {
            "Ask about Hal or your threads…"
        };
        let input_row =
            div()
                .flex_row()
                .items_center()
                .gap(10.)
                .px(16.)
                .py(12.)
                .border_b(1.)
                .border_color("border")
                .child(icon("sparkle").size(16.).text_color("accent"))
                .child(div().flex_1().min_w_0().text_base().child(
                    text_input(INPUT, placeholder).intercept(&self.intercepted()).max_lines(6),
                ))
                .child(model_chip(&model_name, self.next_model.is_some(), self.keys_of("model")));

        let body = match &self.handoff {
            Some(handoff) => {
                self.body_len = 0;
                render_handoff(handoff)
            }
            None => {
                let mut children = Vec::new();
                if earlier {
                    children.push(
                        div()
                            .text_xs()
                            .text_color("text-faint")
                            .child(format!("{} for earlier", pretty(self.keys_of("earlier")))),
                    );
                }
                let last = exchanges.len().saturating_sub(1);
                for (ix, exchange) in exchanges.iter().enumerate() {
                    children.push(render_exchange(exchange, ix == last && running));
                }
                if let Some(why) = &self.error {
                    children.push(div().text_sm().text_color("danger").child(why.clone()));
                }
                if children.is_empty() {
                    children.push(div().text_sm().text_color("text-faint").child(
                        "Ask about Hal, the threads in it, or have it do something small. \
                             It asks before it acts.",
                    ));
                }
                self.body_len = children.len();
                div()
                    .id(BODY)
                    .flex_1()
                    .min_h_0()
                    .scroll_y()
                    .px(16.)
                    .py(12.)
                    .flex_col()
                    .gap(14.)
                    .children(children)
            }
        };

        div()
            .w_full()
            .max_h(MAX_H)
            .flex_col()
            .child(input_row)
            .child(body)
            .child(self.hints(has_card))
    }

    fn hints(&self, has_card: bool) -> El {
        let hint = |keys: &str, what: &str| {
            div()
                .flex_row()
                .gap(4.)
                .child(div().text_color("text-muted").child(keys.to_owned()))
                .child(what.to_owned())
        };
        let mut row = div()
            .flex_row()
            .flex_wrap()
            .gap(12.)
            .px(16.)
            .py(8.)
            .border_t(1.)
            .border_color("border")
            .text_xs()
            .text_color("text-faint");
        if self.handoff.is_some() {
            return row
                .child(hint("↑↓", "project"))
                .child(hint("↵", "start"))
                .child(hint("esc", "back"));
        }
        row = if has_card {
            row.child(hint("↵", "allow")).child(hint("esc", "skip"))
        } else {
            row.child(hint("↵", "ask")).child(hint("esc", "close"))
        };
        row.child(hint(&pretty(self.keys_of("model")), "model, once"))
            .child(hint(&pretty(self.keys_of("handoff")), "hand off"))
            .child(hint(&pretty(self.keys_of("earlier")), "earlier"))
    }

    /// The sidebar section: the days, latest first.
    fn render_days(&self) -> El {
        let today = Self::today();
        let threads = host::threads();
        let by_id: HashMap<&str, &ThreadSummary> =
            threads.iter().map(|t| (t.id.as_str(), t)).collect();
        let active = host::active_thread();
        let days: Vec<(i64, &ThreadSummary)> = self
            .days
            .iter()
            .rev()
            .filter_map(|(key, id)| Some((day::parse(key)?, *by_id.get(id.as_str())?)))
            .collect();
        let more = days.len() > SHOWN_DAYS;
        let rows = days.iter().take(if self.all_days { usize::MAX } else { SHOWN_DAYS }).map(
            |(day, thread)| {
                let on = active.as_deref() == Some(thread.id.as_str());
                let mark = if thread.status == ThreadStatus::Running {
                    Some(spinner())
                } else if thread.needs_input {
                    Some(div().size(7.).rounded_full().bg("warning"))
                } else {
                    None
                };
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .pl(27.)
                    .pr(8.)
                    .py(5.)
                    .rounded(6.)
                    .text_sm()
                    .text_color(if on { "text" } else { "text-muted" })
                    .when(on, |d| d.bg("selection"))
                    .hover(|s| s.bg("surface-hover").text_color("text"))
                    .on_click(action("day", &thread.id))
                    .draggable_reference(Ref::thread(&thread.id).as_string())
                    .tooltip(thread.title.clone().unwrap_or_default())
                    .child(div().flex_1().min_w_0().truncate().child(day::label(*day, today)))
                    .when_some(mark, |d, mark| d.child(mark))
            },
        );
        div()
            .flex_col()
            .gap(1.)
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .px(8.)
                    .py(4.)
                    .rounded(6.)
                    .text_xs()
                    .medium()
                    .text_color("text-faint")
                    .hover(|s| s.text_color("text-muted"))
                    .on_click("open")
                    .tooltip("Ask the mini-agent (⌘⇧K)")
                    .child(icon("sparkle").size(13.))
                    .child(div().flex_1().min_w_0().truncate().child("Mini-agent"))
                    .child(icon_button("plus").size(18.).tooltip("Ask (⌘⇧K)").on_click("open")),
            )
            .children(rows)
            .when(more, |d| {
                d.child(
                    div()
                        .pl(27.)
                        .py(3.)
                        .text_xs()
                        .text_color("text-faint")
                        .hover(|s| s.text_color("text-muted"))
                        .on_click("all-days")
                        .child(if self.all_days { "Show fewer" } else { "Show more" }),
                )
            })
    }
}

// ---- Settings -------------------------------------------------------------------

/// Claude Code's models, without "default". Not other providers': the
/// mini-agent's rules and [`policy`] are written for Claude Code's tools,
/// and a thread can't change provider once it has started.
fn claude_models() -> Vec<ModelInfo> {
    claude_of(&host::models(), &models::Providers::load())
}

/// [`claude_models`], from lists already fetched.
fn claude_of(all: &[ModelInfo], providers: &models::Providers) -> Vec<ModelInfo> {
    all.iter()
        .filter(|m| m.value != "default" && providers.plugin_of(&m.value).is_none())
        .cloned()
        .collect()
}

/// The model the setting names (None: Claude Code's default), from
/// [`claude_models`]. Unset: the newest Haiku the CLI offers.
fn setting_model(models: &[ModelInfo]) -> Option<String> {
    match host::kv_get(MODEL_KEY) {
        // One no longer offered (or the list isn't in yet) still counts.
        Some(value) => Some(value).filter(|v| !v.is_empty()),
        None => models
            .iter()
            .find(|m| m.display_name.to_lowercase().contains("haiku"))
            .map(|m| m.value.clone()),
    }
}

/// The effort the setting names, if `model` takes it (None: its default).
fn setting_effort(model: Option<&str>, models: &[ModelInfo]) -> Option<String> {
    let effort = host::kv_get(EFFORT_KEY).unwrap_or_else(|| DEFAULT_EFFORT.to_owned());
    let levels = model
        .and_then(|value| models.iter().find(|m| m.value == value))
        .map(|m| m.effort_levels.clone())
        .unwrap_or_default();
    Some(effort).filter(|e| !e.is_empty() && levels.contains(e))
}

fn render_settings(highlighted: Option<&str>) -> El {
    let models = claude_models();
    let model = setting_model(&models);
    let effort = host::kv_get(EFFORT_KEY).unwrap_or_else(|| DEFAULT_EFFORT.to_owned());
    let levels = model
        .as_deref()
        .and_then(|value| models.iter().find(|m| m.value == value))
        .map(|m| m.effort_levels.clone())
        .unwrap_or_default();
    let choice = |label: String, detail: String, on: bool, act: String| {
        div()
            .flex_row()
            .items_center()
            .gap(10.)
            .px(10.)
            .py(6.)
            .rounded(8.)
            .text_sm()
            .when(on, |d| d.bg("accent-soft"))
            .hover(|s| s.bg("surface-hover"))
            .on_click(act)
            .child(icon(if on { "circle-check" } else { "circle" }).size(14.).text_color(if on {
                "accent"
            } else {
                "text-faint"
            }))
            .child(div().flex_none().text_color("text").child(label))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color("text-faint")
                    .child(detail),
            )
    };
    let mut model_rows = vec![choice(
        "Claude Code's default".into(),
        String::new(),
        model.is_none(),
        action("set-model", ""),
    )];
    model_rows.extend(models.iter().map(|m| {
        choice(
            m.display_name.clone(),
            m.description.clone(),
            model.as_ref() == Some(&m.value),
            action("set-model", &m.value),
        )
    }));
    let chip = |label: &str, value: &str| {
        let on = effort == value;
        div()
            .px(10.)
            .py(4.)
            .rounded(8.)
            .text_sm()
            .border_1()
            .border_color(if on { "accent" } else { "border" })
            .text_color(if on { "accent" } else { "text-muted" })
            .when(on, |d| d.bg("accent-soft"))
            .hover(|s| s.bg("surface-hover"))
            .on_click(action("set-effort", value))
            .child(label.to_owned())
    };
    let efforts = div()
        .flex_row()
        .flex_wrap()
        .gap(6.)
        .child(chip("Model's default", ""))
        .children(levels.iter().map(|level| chip(level, level)));
    div()
        .id("mini-agent-settings")
        .size_full()
        .scroll_y()
        .p(20.)
        .flex_col()
        .gap(10.)
        .child(div().text_sm().text_color("text-muted").child(
            "The mini-agent (⌘⇧K) answers quick questions about Hal and its threads, \
                 and asks before it acts. A small model keeps it quick and cheap. ⌥M in its \
                 window picks another model for the next question only.",
        ))
        .child(settings_heading("Model", highlighted == Some("model")))
        .child(div().flex_col().gap(2.).children(model_rows))
        .child(div().h(6.))
        .child(settings_heading("Effort", highlighted == Some("effort")))
        .child(if levels.is_empty() {
            div().text_xs().text_color("text-faint").child("This model has no effort levels.")
        } else {
            efforts
        })
}

// ---- Exchanges ------------------------------------------------------------------

/// What the window keeps of a transcript item. `cli`: see [`policy::reads`].
fn to_part(item: Item, cli: &str) -> Part {
    match item {
        Item::User((text, _)) => Part::Question(strip_context(&text)),
        Item::Assistant((text, _)) if !text.trim().is_empty() => Part::Answer(text),
        Item::Tool(call) => {
            let what = || policy::describe(&call.name, &call.input, &call.summary);
            let (mut card, mut auto, mut skipped) = (None, None, None);
            match call.permission {
                PermissionState::Pending if policy::reads(&call.name, &call.input, cli) => {
                    auto = Some(call.id.clone());
                }
                PermissionState::Pending => {
                    card = Some(Card { what: what(), tool: call.id.clone() })
                }
                PermissionState::Denied => skipped = Some(what()),
                PermissionState::None | PermissionState::Allowed => {}
            }
            Part::Step { line: step_line(&call), card, auto, skipped }
        }
        Item::TurnEnd(end) => Part::End(end.message.filter(|_| end.is_error)),
        Item::Notice((text, error)) => Part::Note(text, error),
        Item::Assistant(_) | Item::Thinking(_) => Part::Other,
    }
}

/// Parts, oldest first, as exchanges: each question and what followed it.
fn group(parts: Vec<Part>) -> Vec<Exchange> {
    let mut out: Vec<Exchange> = Vec::new();
    for part in parts {
        if let Part::Question(question) = part {
            out.push(Exchange { question, ..Default::default() });
            continue;
        }
        if out.is_empty() {
            out.push(Exchange::default());
        }
        let Some(exchange) = out.last_mut() else { continue };
        match part {
            Part::Answer(text) => exchange.answers.push(text),
            Part::Step { line, card, auto, skipped } => {
                exchange.steps.push(line);
                if card.is_some() {
                    exchange.card = card;
                }
                exchange.auto.extend(auto);
                exchange.skipped.extend(skipped);
            }
            Part::End(error) => {
                exchange.ended = true;
                exchange.notes.extend(error.map(|e| (e, true)));
            }
            Part::Note(text, error) => exchange.notes.push((text, error)),
            Part::Question(_) | Part::Other => {}
        }
    }
    out
}

/// A tool call in one line.
fn step_line(call: &ToolItem) -> String {
    if call.name == policy::HAL_TOOL || call.name == "Bash" {
        policy::describe(&call.name, &call.input, &call.summary)
    } else if call.summary.is_empty() {
        call.name.clone()
    } else {
        format!("{} {}", call.name, call.summary)
    }
}

/// A question without the focused-thread line [`MiniAgent::compose`] put
/// in front of it.
fn strip_context(text: &str) -> String {
    match text.split_once('\n') {
        Some((first, rest)) if first.starts_with(CONTEXT_TAG) => rest.to_owned(),
        _ => text.to_owned(),
    }
}

fn render_exchange(exchange: &Exchange, running: bool) -> El {
    let mut col = div().flex_col().gap(8.);
    if !exchange.question.is_empty() {
        col = col.child(
            div()
                .flex_row()
                .gap(8.)
                .text_sm()
                .text_color("text-muted")
                .child(div().flex_none().text_color("text-faint").child("›"))
                .child(div().flex_1().min_w_0().child(sel_text(exchange.question.clone()))),
        );
    }
    let busy = running && !exchange.ended && exchange.card.is_none();
    if !exchange.steps.is_empty() || busy {
        let label = match (busy, exchange.steps.last()) {
            (true, Some(step)) => step.clone(),
            (true, None) => "Thinking…".into(),
            (false, _) if exchange.steps.len() == 1 => "1 step".into(),
            (false, _) => format!("{} steps", exchange.steps.len()),
        };
        col = col.child(
            div()
                .flex_row()
                .items_center()
                .gap(6.)
                .text_xs()
                .text_color("text-faint")
                .tooltip(exchange.steps.join("\n"))
                .child(if busy { spinner() } else { icon("tool").size(11.) })
                .child(div().flex_1().min_w_0().truncate().child(label)),
        );
    }
    for skipped in &exchange.skipped {
        col = col.child(
            div()
                .flex_row()
                .gap(6.)
                .text_xs()
                .text_color("text-faint")
                .child(icon("x").size(11.))
                .child(div().flex_1().min_w_0().truncate().child(format!("Skipped: {skipped}"))),
        );
    }
    for answer in &exchange.answers {
        col = col.child(div().text_sm().child(markdown(answer.clone())));
    }
    for (note, error) in &exchange.notes {
        col = col.child(
            div()
                .text_xs()
                .text_color(if *error { "danger" } else { "text-faint" })
                .child(note.clone()),
        );
    }
    if let Some(card) = &exchange.card {
        col = col.child(render_card(card));
    }
    col
}

fn render_card(card: &Card) -> El {
    div()
        .flex_col()
        .gap(8.)
        .p(10.)
        .rounded(8.)
        .border_1()
        .border_color(faded("warning", 0.6))
        .bg(faded("warning", 0.08))
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(6.)
                .text_sm()
                .medium()
                .child(icon("shield").size(14.).text_color("warning"))
                .child("Allow this?"),
        )
        .child(
            div()
                .px(8.)
                .py(6.)
                .rounded(6.)
                .bg("code-bg")
                .mono()
                .text_xs()
                .child(sel_text(card.what.clone())),
        )
        .child(
            div()
                .flex_row()
                .gap(6.)
                .child(primary_button("Allow  ↵").on_click(action("allow", &card.tool)))
                .child(button("Skip  esc").on_click(action("skip", &card.tool))),
        )
}

fn render_handoff(handoff: &Handoff) -> El {
    let rows = handoff_projects().into_iter().enumerate().map(|(ix, project)| {
        let on = ix == handoff.cursor;
        div()
            .flex_row()
            .items_center()
            .gap(10.)
            .px(12.)
            .py(7.)
            .rounded(8.)
            .text_sm()
            .when(on, |d| d.bg("accent-soft"))
            .hover(|s| s.bg("surface-hover"))
            .on_click(action("handoff-to", ix))
            .child(icon("folder").size(14.).text_color(if on { "accent" } else { "text-faint" }))
            .child(div().flex_none().text_color("text").child(project.name))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color("text-faint")
                    .child(project.path),
            )
    });
    div()
        .id(BODY)
        .flex_1()
        .min_h_0()
        .scroll_y()
        .p(6.)
        .flex_col()
        .child(
            div()
                .px(12.)
                .pt(6.)
                .pb(4.)
                .text_xs()
                .medium()
                .text_color("text-faint")
                .child("Hand off to a new thread in…"),
        )
        .child(
            div()
                .mx(12.)
                .mb(6.)
                .text_xs()
                .text_color("text-muted")
                .truncate()
                .child(handoff.text.lines().next().unwrap_or_default().to_owned()),
        )
        .children(rows)
}

/// Projects a hand-off can go to: every one but the mini-agent's own folder.
fn handoff_projects() -> Vec<Project> {
    let own = host::app_info().data_dir;
    host::projects().into_iter().filter(|p| p.path != own).collect()
}

fn model_chip(name: &str, once: bool, keys: &[String]) -> El {
    div()
        .flex_none()
        .px(8.)
        .py(2.)
        .rounded(6.)
        .text_xs()
        .border_1()
        .border_color(if once { "accent" } else { "border" })
        .text_color(if once { "accent" } else { "text-muted" })
        .when(once, |d| d.bg("accent-soft"))
        .hover(|s| s.bg("surface-hover"))
        .on_click("cycle-model")
        .tooltip(if once {
            format!("For the next question only ({})", pretty(keys))
        } else {
            format!("Another model for the next question ({})", pretty(keys))
        })
        .child(if once { format!("{name} · once") } else { name.to_owned() })
}

// ---- Small helpers --------------------------------------------------------------

fn window_ref() -> String {
    Ref::panel(format!("{ID}/{WINDOW}")).as_string()
}

/// The `hal` CLI next to the app's binary.
fn hal_cli(app_path: &str) -> String {
    if app_path.ends_with(".app") {
        format!("{app_path}/Contents/MacOS/hal")
    } else {
        match app_path.rsplit_once('/') {
            Some((dir, _)) => format!("{dir}/hal"),
            None => "hal".into(),
        }
    }
}

/// A key list as the window's hints show it: the first binding.
fn pretty(keys: &[String]) -> String {
    keys.first().map_or_else(String::new, |k| util::pretty_keys(k))
}

fn position(ix: usize) -> u32 {
    u32::try_from(ix).unwrap_or(u32::MAX)
}

export_plugin!(MiniAgent);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_lose_their_context_line() {
        let sent = format!("{CONTEXT_TAG} id=\"a\" />\nwhat's it doing?");
        assert_eq!(strip_context(&sent), "what's it doing?");
        assert_eq!(strip_context("plain\nquestion"), "plain\nquestion");
    }

    #[test]
    fn the_cli_sits_next_to_the_binary() {
        assert_eq!(
            hal_cli("/Applications/Halicarnassus.app"),
            "/Applications/Halicarnassus.app/Contents/MacOS/hal"
        );
        assert_eq!(hal_cli("/src/target/debug/halicarnassus"), "/src/target/debug/hal");
    }
}
