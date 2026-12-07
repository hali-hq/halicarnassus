//! The mini-agent: a small, cheap model for quick questions about Hal and
//! the threads in it, and for small chores, from a compact window on ⌘⇧K
//! over whatever you're doing.
//!
//! - **One conversation a day**, split at local midnight, in threads this
//!   plugin starts in the app's data folder, so no project's CLAUDE.md
//!   loads. It stands above every project and asks which one when something
//!   needs one. Each new day's instructions list the earlier days' threads,
//!   so it can look back.
//! - Automatic uses the focused thread’s provider and its fast model. An
//!   explicit model also applies to background jobs. A day has a
//!   thread per provider asked ([`flow`]): questions go to the one whose
//!   model is asked for, and the window shows them in the order asked.
//! - **Escalation:** the local model's `escalate` call is left to this
//!   plugin (`hal.local` does that for threads a plugin started). The
//!   question goes to the day's thread for the hand-over model (any
//!   provider's), with the reason, and its answer shows in the same window,
//!   under the exchange that escalated.
//! - **The window** opens on the input with the last exchange below it;
//!   ↑ shows earlier ones. The question carries the thread you were in, as
//!   context, not as a project to default to.
//! - **It acts with confirmation.** Threads run in ask mode with an ask
//!   rule on every `hal` command (Codex asks for each `hal` call then);
//!   [`policy`] answers the calls that only read, and the rest wait as an
//!   action card (↵ allows, esc skips). The local provider asks only for
//!   actions, shown as the same tool calls, so the same cards apply. With
//!   the window closed, the app's own "needs you" toast says one waits.
//! - **Model:** ⌥M picks another for the next question only.
//! - **Files:** dropped on the window or pasted into its input, they wait
//!   as chips under it and go with the next question as paths ([`files`]),
//!   which the model opens or puts on a GitHub issue. ⌫ in an empty input takes off
//!   the last one.
//! - **Hand-off:** ⌘↵ picks a project and starts a normal thread there with
//!   the question and the answer so far.
//! - **Sidebar:** a section of its own (`hal.sidebar/sections`) listing the
//!   days; the sidebar leaves its threads out of the project lists.

mod day;
mod files;
mod flow;
mod policy;

use std::collections::{BTreeMap, HashMap};

use files::File;
use hal_sdk::{
    interests::{self, Interest, Topic},
    models::CLAUDE,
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
/// `host::kv`: the days' threads, `{"2026-11-24": "<thread id>"}`: each
/// day's first, which the sidebar lists.
const DAYS_KEY: &str = "days";
/// `host::kv`: the model `hal.local` hands over to (its Settings, any
/// provider's), which it tells us (`hand-over-model <value>`): escalations
/// go to it. Empty when no hand-over model is available.
const HANDOVER_KEY: &str = "hand-over-model";
/// `host::kv`: each day's threads by kind and its questions in order
/// ([`flow::Day`]).
const FLOW_KEY: &str = "flow";
/// `host::kv`: the model (a `model-info.value`; "" for Claude Code's
/// default) and effort ("" for the model's default; not local models).
/// The old model choice migrates to the shared setting on first load.
const MODEL_KEY: &str = "model";
const EFFORT_KEY: &str = "effort";
const DEFAULT_EFFORT: &str = "low";
/// The effort local models run at here: `hal.local`'s thinking. Slower (about
/// 3 s an answer for Qwen3.5 4B, against 1.5 s), but more reliable: without
/// it the 4B model handed a request needing real work to Claude in 1 run of 4
/// with these instructions, with it in 3 of 3 (T-odye). Other threads on
/// local models start quick.
const LOCAL_EFFORT: &str = "thinking";
/// `session`: what's typed in the window.
const DRAFT_KEY: &str = "draft";
/// The session key of the files waiting to go with the next question.
const FILES_KEY: &str = "files";
/// Days the sidebar section lists before "Show more".
const SHOWN_DAYS: usize = 5;
/// Days whose questions the flow keeps (today's and yesterday's are shown).
const KEPT_DAYS: usize = 3;
/// Earlier days named in a new day's instructions.
const EARLIER_DAYS: usize = 7;
/// The first line of a question that carries the focused thread.
const CONTEXT_TAG: &str = "<focused-thread";
/// The window caps its height here; the body scrolls.
const MAX_H: f32 = 560.;

/// Keys the window's input takes: (name, title, defaults). Enter asks (or
/// allows a card when nothing's typed) and Esc skips a card or closes.
const KEYS: [(&str, &str, &[&str]); 5] = [
    ("model", "Mini-agent: Another model for the next question", &["alt-m"]),
    ("handoff", "Mini-agent: Hand off to a full thread", &["cmd-enter"]),
    ("earlier", "Mini-agent: Show an earlier exchange", &["up"]),
    ("later", "Mini-agent: Show fewer exchanges", &["down"]),
    ("unattach", "Mini-agent: Take off the last attached file", &["backspace"]),
];

/// The window's drop target's action.
const DROP: &str = "drop";

/// The local provider's escalation tool, as its transcript shows it.
const ESCALATE_TOOL: &str = "escalate";

/// What the mini-agent may never do. AskUserQuestion: it asks in text,
/// which the window shows; subagents: it's meant to be cheap.
const DENY: [&str; 6] = ["Edit", "Write", "NotebookEdit", "AskUserQuestion", "Agent", "Task"];

#[derive(Default)]
struct MiniAgent {
    /// Each day's thread, by day key ("2026-11-24"), oldest first.
    days: BTreeMap<String, String>,
    /// What's typed in the window.
    draft: String,
    /// Files to go with the next question, in the order they came.
    files: Vec<File>,
    /// Exchanges the window shows, counting back from the latest (≥ 1).
    shown: usize,
    /// The model for the next question only (⌥M).
    next_model: Option<String>,
    /// The thread you were in when the window opened.
    focused: Option<String>,
    /// The local project of the workspace you were in when the window opened
    /// (for hand-off preselection, including project-only workspaces and worktree threads).
    focused_project: Option<String>,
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
    /// Each day's threads and the order its questions went in, by day key.
    flow: BTreeMap<String, flow::Day>,
    /// Threads' items as the window uses them, by revision, by thread.
    parts: HashMap<String, Parts>,
}

/// One transcript item, as the window uses it: tool outputs left out, so
/// a render copies little and parses nothing it parsed before.
#[derive(Clone)]
enum Part {
    /// The question, the `<focused-thread …/>` line sent with it, and the
    /// files attached to it.
    Question(String, Option<String>, Vec<File>),
    Answer(String),
    Step {
        line: String,
        /// Waiting for the user to allow it.
        card: Option<Card>,
        /// Waiting, but only reads: the plugin allows it (its tool id).
        auto: Option<String>,
        /// What the user skipped.
        skipped: Option<String>,
        /// A local model's finished `escalate` call: (tool id, reason).
        escalate: Option<(String, String)>,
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
    by_item: HashMap<u64, (u64, Part)>,
}

struct Handoff {
    /// The project the keyboard is on.
    cursor: usize,
    /// What it would send, as the picker opened (its first line shows).
    text: String,
    /// `text` is the last exchange, not what's typed and attached.
    last: bool,
}

/// A permission prompt the user decides: its thread, its tool id, and what
/// it would do.
#[derive(Clone)]
struct Card {
    thread: String,
    tool: String,
    what: String,
    /// The file it would read, for a `Read`.
    read: Option<String>,
}

/// A question and what came of it.
#[derive(Default)]
struct Exchange {
    question: String,
    /// The `<focused-thread …/>` line sent with the question.
    context: Option<String>,
    /// The files attached to the question.
    files: Vec<File>,
    /// A local model's escalation, answered by Claude: shown without the
    /// question, under the exchange that escalated.
    escalated: bool,
    /// The local model's finished `escalate` calls: (tool id, reason).
    escalations: Vec<(String, String)>,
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
    /// Its thread is working on it now.
    busy: bool,
}

impl Exchange {
    /// It starts with something the user asked (text, files or both), not
    /// with what came before the first question.
    fn is_question(&self) -> bool {
        !self.question.is_empty() || !self.files.is_empty()
    }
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
            .setting("model", "Mini-agent model", "mini agent fast model background thread title")
            .setting("effort", "Mini-agent effort", "mini agent effort thinking reasoning")
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        if let Some(old) = host::kv_get(MODEL_KEY) {
            // Provider plugins may be loaded later. Preserve qualified values,
            // including custom plugin ids and legacy Bedrock model names.
            let old = models::saved_model_id(if old.is_empty() { "default" } else { &old });
            if host::mini_agent_model(None).0.is_some()
                || host::set_mini_agent_model(Some(&old)).is_ok()
            {
                host::kv_set(MODEL_KEY, None);
            }
        }
        self.days = util::restore(host::kv_get(DAYS_KEY)).unwrap_or_default();
        self.flow = flow::restore(host::kv_get(FLOW_KEY));
        self.draft = session::get(DRAFT_KEY).unwrap_or_default();
        self.files = session::load(FILES_KEY).unwrap_or_default();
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
        // Prompts that came while this plugin wasn't loaded to answer them,
        // and escalations it didn't see.
        self.allow_reads();
        self.forward_escalations();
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
            // Images pasted (the host stored them), and files copied in
            // Finder and pasted (images among them are stored copies too).
            UiEvent::InputAttachments((id, attachments)) if id == INPUT => {
                let files = attachments.iter().filter_map(|a| File::named(&a.path, &a.name));
                self.attach(files.collect());
            }
            UiEvent::InputPaths((id, paths)) if id == INPUT => {
                self.attach(paths.iter().filter_map(|p| File::named(p, "")).collect());
            }
            UiEvent::FilesDropped((action, paths)) if action == DROP => {
                self.attach(paths.iter().filter_map(|p| File::named(p, "")).collect());
                host::focus_input(INPUT);
            }
            UiEvent::Action(a) => self.action(&a),
            _ => {}
        }
    }

    /// `hand-over-model <value>`: from `hal.local` (a plugin, never a
    /// thread), the model its escalations go to.
    fn call(&mut self, method: &str, args: Vec<String>, caller: &Caller) -> Result<String, String> {
        match method {
            "resolve-model" => {
                Ok(setting_model(args.first().map(String::as_str)).unwrap_or_default())
            }
            "hand-over-model" if caller.thread.is_none() => {
                let model = args.first().map(String::as_str).filter(|m| !m.is_empty());
                host::kv_set(HANDOVER_KEY, model);
                Ok(String::new())
            }
            "hand-over-model" => Err("Only the local models provider says this.".into()),
            _ => Err(format!("There's no method `{method}`.")),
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
            HostEvent::ThreadItemsChanged((thread, _)) if self.is_mine(&thread) => {
                if self.day(&self.window_day()).thread(flow::LOCAL) == Some(&thread) {
                    self.forward_escalations();
                }
                // Follow the answer, unless ↑ asked for earlier exchanges.
                if self.shown == 1 && shown(&window_ref()) {
                    host::scroll_to_child(BODY, position(self.body_len.saturating_sub(1)));
                }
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

    /// A day's threads (those still there) and questions. A day from before
    /// flows has just its one thread, on Claude.
    fn day(&self, key: &str) -> flow::Day {
        let mut day = self.flow.get(key).cloned().unwrap_or_else(|| flow::Day {
            threads: self
                .days
                .get(key)
                .map(|id| (CLAUDE.to_owned(), id.clone()))
                .into_iter()
                .collect(),
            ..flow::Day::default()
        });
        day.threads.retain(|_, id| host::thread(id).is_some());
        day
    }

    /// The day the window shows and answers for: today, else an earlier
    /// day whose thread is still working or waiting on a card (a turn that
    /// runs past midnight).
    fn window_day(&self) -> String {
        let today = day::key(Self::today());
        if self.day(&today).threads().next().is_some() {
            return today;
        }
        let busy = |id: &String| {
            host::thread(id).is_some_and(|i| i.status == ThreadStatus::Running || i.needs_input)
        };
        match self.days.keys().next_back() {
            Some(last) if self.day(last).threads().any(busy) => last.clone(),
            _ => today,
        }
    }

    /// One of the days' local threads.
    fn is_local(&self, thread: &str) -> bool {
        self.flow.values().any(|d| d.thread(flow::LOCAL).is_some_and(|t| t == thread))
    }

    fn is_mine(&self, thread: &str) -> bool {
        self.days.values().any(|id| id == thread)
            || self.flow.values().any(|d| d.threads().any(|id| id == thread))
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
        // A day's threads (one per provider), and each day's first.
        let days = self
            .days
            .values()
            .chain(self.flow.values().flat_map(|d| d.threads()))
            .map(String::as_str);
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

    fn save_flow(&self) {
        host::kv_set(FLOW_KEY, util::save(&self.flow).as_deref());
    }

    /// `key`'s day, made a flow if it's from before flows (its thread's
    /// questions so far count as asked of Claude). Call it before sending
    /// anything that day.
    fn day_for_sending(&mut self, key: &str) -> flow::Day {
        let mut day = self.day(key);
        if !self.flow.contains_key(key)
            && let Some(thread) = day.thread(CLAUDE).cloned()
        {
            day.asked = self
                .exchanges(&thread, usize::MAX)
                .0
                .into_iter()
                .filter(Exchange::is_question)
                .enumerate()
                .map(|(ix, e)| flow::Asked {
                    provider: CLAUDE.to_owned(),
                    escalated: false,
                    question: e.question,
                    index: u64::try_from(ix).ok(),
                    // Read from the transcript, so not trusted as sent.
                    files: Vec::new(),
                })
                .collect();
        }
        day
    }

    /// Record `key`'s day. Days past [`KEPT_DAYS`] keep only their threads
    /// (for [`Self::is_mine`]): their questions are of no more use.
    fn put_day(&mut self, key: &str, day: flow::Day) {
        self.flow.insert(key.to_owned(), day);
        // A thread it may have added: follow what's said in it.
        self.subscribe();
        let old: Vec<String> = self.flow.keys().rev().skip(KEPT_DAYS).cloned().collect();
        for old in old {
            if let Some(day) = self.flow.get_mut(&old) {
                day.asked.clear();
                day.forwarded.clear();
            }
        }
        self.save_flow();
    }

    // ---- The window ---------------------------------------------------------

    /// Files to go with the next question, after the ones there already
    /// (each once).
    fn attach(&mut self, files: Vec<File>) {
        let before = self.files.len();
        for file in files {
            if !self.files.iter().any(|f| f.path == file.path) {
                self.files.push(file);
            }
        }
        if self.files.len() != before {
            self.save_files();
        }
    }

    fn save_files(&self) {
        if self.files.is_empty() {
            session::remove(FILES_KEY);
        } else {
            session::save(FILES_KEY, &self.files);
        }
    }

    fn toggle(&mut self) {
        if shown(&window_ref()) {
            host::close_modal();
            return;
        }
        // Where you were: the thread its question is about (unless it's ours
        // or on another computer), and the workspace's owning local project for
        // hand-off preselection.
        let here = workspace::here().or_active_thread();
        let (focused, focused_project) =
            self.capture_workspace(&here, workspace::Here::local_project);
        self.focused = focused;
        self.focused_project = focused_project;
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
            if !self.files.is_empty() {
                keys.extend(self.keys_of("unattach").iter().map(String::as_str));
            }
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
                Some(card) => host::answer_permission(&card.thread, &card.tool, false, false),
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
            "unattach" if self.draft.is_empty() => {
                self.files.pop();
                self.save_files();
            }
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
                // Any card shown: each of a day's threads can have one.
                let shown = self.window_exchanges(self.shown).0;
                if let Some(card) = shown.into_iter().filter_map(|e| e.card).find(|c| c.tool == arg)
                {
                    host::answer_permission(&card.thread, &card.tool, name == "allow", false);
                }
            }
            "set-model" => self.error = host::set_mini_agent_model(Some(arg)).err(),
            "auto-model" => self.error = host::set_mini_agent_model(None).err(),
            "set-effort" => host::kv_set(EFFORT_KEY, Some(arg)),
            "unattach" => {
                if let Ok(ix) = arg.parse::<usize>()
                    && ix < self.files.len()
                {
                    self.files.remove(ix);
                    self.save_files();
                }
                host::focus_input(INPUT);
            }
            _ => {}
        }
    }

    /// Enter: ask what's typed, or allow the card when nothing is.
    fn submit(&mut self) {
        if self.handoff.is_some() {
            return self.key("enter");
        }
        let text = self.draft.trim().to_owned();
        if text.is_empty() && self.files.is_empty() {
            if let Some(card) = self.card() {
                host::answer_permission(&card.thread, &card.tool, true, false);
            }
            return;
        }
        let (model, effort) = self.model_for_next();
        let Some(provider) =
            model.as_deref().and_then(|m| models::Providers::load().provider_id(m))
        else {
            self.error = Some("Choose an available model in Mini-agent Settings.".into());
            return;
        };
        let message = files::append(&self.compose(&text), &self.files, provider);
        let files = self.files.clone();
        let result = self.ask(&message, &text, &files, model, effort, false);
        match result {
            Ok(()) => {
                self.error = None;
                self.next_model = None;
                self.shown = 1;
                self.draft.clear();
                session::remove(DRAFT_KEY);
                self.files.clear();
                self.save_files();
                host::set_input_text(INPUT, "");
            }
            Err(why) => self.error = Some(why),
        }
    }

    /// Send `message` (`question` is what the user typed) to today's thread
    /// for `model`'s provider and the account saved with it, starting it if
    /// need be, and note the order. A question never goes to a thread on
    /// another account than the one chosen for it.
    /// `escalated`: a local model's escalation, sent to the hand-over model.
    fn ask(
        &mut self,
        message: &str,
        question: &str,
        files: &[File],
        model: Option<String>,
        effort: Option<String>,
        escalated: bool,
    ) -> Result<(), String> {
        let today = Self::today();
        let key = day::key(today);
        let provider = model
            .as_deref()
            .and_then(|m| models::Providers::load().provider_id(m))
            .ok_or("The selected model has no provider.")?
            .to_owned();
        // The account it goes to, as the host resolves it: the one saved
        // with the mini-agent's model (whatever state its provider is in:
        // a start the provider can't take is refused, never moved to
        // `main`), else `main` for a provider that keeps accounts, else
        // none.
        let account = host::mini_agent_model_account(Some(&provider));
        let keeps_accounts = account.is_some();
        let slot = flow::slot(&provider, account.as_deref());
        let mut day = self.day_for_sending(&key);
        // The day's thread for that pair, if it's still on that very
        // provider and account (it may have been handed over since).
        let existing = day.thread(&slot).cloned().filter(|thread| {
            let info = host::thread(thread);
            let bound = info.as_ref().map(|info| flow::Bound {
                provider: info
                    .model
                    .as_deref()
                    .and_then(|m| models::Providers::load().provider_id(m)),
                account: info
                    .account
                    .as_ref()
                    .map(|a| (a.provider.as_str(), a.id.as_str(), a.removed)),
            });
            flow::reusable(bound.as_ref(), &provider, keeps_accounts, account.as_deref())
        });
        // Which of its thread's exchanges this question will be: past every
        // one there, and every one asked (the newest may not be in yet).
        let index = match existing.clone() {
            Some(thread) => {
                let there = self.exchanges(&thread, usize::MAX).0;
                let there = there.iter().filter(|e| e.is_question()).count();
                there.max(day.next_index(&slot))
            }
            None => 0,
        };
        let thread = match existing {
            Some(thread) => {
                // The setting may have changed since, or ⌥M picked another
                // model for the last question only.
                if let Some(info) = host::thread(&thread) {
                    // With its own account, on its own provider: never a
                    // handover, so nothing to confirm or refuse.
                    if info.model != model {
                        host::set_model_account(&thread, model.as_deref(), account.as_deref());
                    }
                    if info.effort != effort {
                        host::set_effort(&thread, effort.as_deref());
                    }
                }
                if escalated {
                    host::send_with(
                        &thread,
                        message,
                        &[],
                        &SendOptions { as_plugin: true, ..Default::default() },
                    );
                } else {
                    host::send(&thread, message, &[]);
                }
                thread
            }
            None => {
                let id = self.start_thread(today, &provider, account, message, model, effort)?;
                day.threads.insert(slot.clone(), id.clone());
                // The sidebar lists each day's first thread.
                if !self.days.contains_key(&key) {
                    self.days.insert(key.clone(), id.clone());
                    self.save_days();
                }
                id
            }
        };
        if provider == flow::LOCAL {
            // Its escalations come here, to go to the day's thread for the
            // hand-over model, rather than to a thread of their own. (Again
            // for a thread from before this: it's idempotent.)
            host::call_plugin(flow::LOCAL, "escalate-to-parent", &[thread]);
        }
        let index = Some(u64::try_from(index).unwrap_or(u64::MAX));
        day.asked.push(flow::Asked {
            provider: slot,
            escalated,
            question: question.to_owned(),
            index,
            files: files.to_vec(),
        });
        self.put_day(&key, day);
        Ok(())
    }

    /// Start today's thread on `provider` (on `account`, if one was
    /// resolved) with its first message.
    fn start_thread(
        &self,
        today: i64,
        provider: &str,
        account: Option<String>,
        message: &str,
        model: Option<String>,
        effort: Option<String>,
    ) -> Result<String, String> {
        let local = provider == flow::LOCAL;
        let instructions = if local {
            self.local_instructions(today)
        } else {
            self.instructions(today, provider == CLAUDE)
        };
        let suffix = format!(" · {}", models::Providers::load().name(provider).unwrap_or(provider));
        let options = ThreadOptions {
            account,
            model,
            effort,
            mode: Some(PermissionMode::Ask),
            title: Some(format!("Mini-agent · {}{suffix}", day::short(today))),
            instructions: Some(instructions),
            rules: PermissionRules {
                deny: DENY.iter().map(|r| (*r).to_owned()).collect(),
                // Claude Code and Codex: every `hal` command stops at a
                // prompt, `policy` lets reads through and shows the rest as
                // cards. The local provider asks for its actions itself, and
                // honours rules, so this would make its every read ask.
                ask: if local { Vec::new() } else { vec!["hal".into()] },
                allow: Vec::new(),
            },
            parent: None,
            background: false,
        };
        host::start_thread_with(&host::app_info().data_dir, message, &options)
    }

    /// Send the local model's escalations on to the hand-over model, once
    /// each: the question, with the thread it was about and the model's
    /// reason.
    fn forward_escalations(&mut self) {
        let key = self.window_day();
        let Some(local) = self.day(&key).thread(flow::LOCAL).cloned() else { return };
        let (recent, _) = self.exchanges(&local, 2);
        let forwarded = self.day(&key).forwarded;
        // Most changes (a local answer streaming) have nothing to forward:
        // the hand-over model is looked up only when one does.
        let mut waiting = recent.iter().flat_map(|e| &e.escalations);
        if !waiting.any(|(tool, _)| !forwarded.contains(tool)) {
            return;
        }
        let (model, effort) = handover_model(context_provider(self.focused.as_deref()).as_deref());
        let Some(provider) =
            model.as_deref().and_then(|m| models::Providers::load().provider_id(m))
        else {
            self.error = Some("Enable a non-local model for hand-over.".into());
            return;
        };
        for forward in to_forward(&recent, &forwarded, provider) {
            // Noted first, so nothing sends it twice.
            let mut noted = self.day(&key);
            noted.forwarded.push(forward.tool);
            self.put_day(&key, noted);
            let (model, effort) = (model.clone(), effort.clone());
            let Forward { message, question, files, .. } = forward;
            if let Err(why) = self.ask(&message, &question, &files, model, effort, true) {
                self.error = Some(format!("Couldn't hand it over: {why}"));
            }
        }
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

    /// The system prompt a new day's thread gets (`claude_code`: on Claude
    /// Code, whose tools it names; else on another agent, Codex's).
    fn instructions(&self, today: i64, claude_code: bool) -> String {
        let info = host::app_info();
        let docs = info.source_tree.map_or_else(String::new, |tree| {
            format!(
                "\n- Hal's own docs, when the question is about Hal itself: `{tree}/CONTRIBUTOR.md` \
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
        let (hal_tool, files) = if claude_code {
            (
                "The `hal` tool (`mcp__hal__hal`; load it first with ToolSearch \
                 `select:mcp__hal__hal`)",
                "Read, Grep and Glob, on any file.",
            )
        } else {
            ("The `hal` tool (the `hal` MCP server's)", "Reading and searching any file.")
        };
        format!(
            "You are Hal's mini-agent. Halicarnassus (\"Hal\") is the desktop app the user runs \
agent threads in (Claude Code, Codex, local models). They open you with ⌘⇧K over whatever they're doing, to ask quick \
questions about Hal and the threads in it, or to have small chores done. This is today's \
conversation ({}); there's one a day.

Be brief: a few lines, no preamble. Answer, then stop.

You stand above every project: you have none of your own (your folder is Hal's data folder). \
Never assume one. When something needs a project (filing an issue, starting a thread) and the user \
didn't name it, ask which, offering the likely ones.

A message may start with a `<focused-thread …/>` line: the thread the user was in when they \
asked. \"This thread\", \"it\" and \"here\" mean that one. It's context, not a project choice.

Finding things out (these run without asking):
- {hal_tool}, with a command's words as `args`: `[\"thread\", \"list\"]` lists threads (id, status, age, project, \
title); `[\"thread\", \"show\", \"<id>\", \"--last\", \"5\"]` shows a thread's status and last \
entries (start small, read further only if you need to); also `views`, `status`, `commands`, \
`notifications`, `log`. Threads titled \"Mini-agent · …\" are you: leave them out of answers \
about the user's threads.
- {files}{docs}
- A project's GitHub issues, in the shell from its folder: `cd '<folder>' && hal call github-pr \
issue-list` (or `issue-ready`, `issue-show <n>`, `help`). `<folder>` is the project's folder as \
`thread list` shows it; you have no project of your own, so always name one.{earlier}

Anything that changes something (messaging, stopping or starting a thread, filing or editing an \
issue, opening panes, any other command) shows the user a card to allow or skip before it runs. \
So don't ask in text first: make the call, and the card asks. If they skip it, stop or offer \
something else. To file an issue: `cd '<folder>' && hal call github-pr \
issue-create '<title>' --body '…' --op <a new id>` in the shell (`help` says what the id is). To message a thread: the `hal` tool with `[\"thread\", \"send\", \"<id>\", \
\"<text>\"]`.

Don't edit files and don't start subagents. When a request needs real work (code changes, a long \
investigation), say so in one line: the user can hand it to a full thread with ⌘↵.",
            day::short(today)
        )
    }

    /// What a local model's thread adds to the provider's own prompt (which
    /// already says what the statuses mean, that it has no project, and to
    /// escalate). Short: a small model reads all of it every question.
    fn local_instructions(&self, today: i64) -> String {
        let today_key = day::key(today);
        let earlier: Vec<String> = self
            .days
            .iter()
            .rev()
            .filter(|(key, _)| **key != today_key)
            .take(3)
            .filter_map(|(key, id)| Some(format!("{}: {id}", day::short(day::parse(key)?))))
            .collect();
        let earlier = if earlier.is_empty() {
            String::new()
        } else {
            format!(
                " Earlier days' conversations (read_thread, if the user refers to them): {}.",
                earlier.join("; ")
            )
        };
        format!(
            "You are Hal's mini-agent: the user opens you with ⌘⇧K over whatever they're doing. \
This is today's conversation ({}); there's one a day. The thread the user was looking at is \
context, not a project choice. Threads titled \"Mini-agent · …\" are you: leave them out of \
answers about the user's threads.{earlier}",
            day::short(today)
        )
    }

    // ---- Models ---------------------------------------------------------------

    /// The model and effort for the next question: ⌥M's pick, else the
    /// setting.
    fn model_for_next(&self) -> (Option<String>, Option<String>) {
        let models = choices();
        let model = self
            .next_model
            .as_deref()
            .and_then(|m| offered(m, &models))
            .or_else(|| setting_model(context_provider(self.focused.as_deref()).as_deref()));
        let effort = setting_effort(model.as_deref(), &models);
        (model, effort)
    }

    /// ⌥M: the next model after the one the next question would use, then
    /// back to the setting's.
    fn cycle_model(&mut self) {
        let models = choices();
        let default = setting_model(context_provider(self.focused.as_deref()).as_deref());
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

    /// Snapshot `(focused_thread, focused_project)` from the workspace on screen.
    /// Excludes the mini-agent's own threads and remote threads/projects.
    fn capture_workspace(
        &self,
        here: &workspace::Here,
        local_project: impl FnOnce(&workspace::Here) -> Option<String>,
    ) -> (Option<String>, Option<String>) {
        if here.thread().is_some_and(|t| self.is_mine(t)) {
            return (None, None);
        }
        let focused = here.thread().filter(|t| !hal_sdk::is_remote(t)).map(str::to_owned);
        let focused_project = local_project(here).filter(|p| !hal_sdk::is_remote(p));
        (focused, focused_project)
    }

    // ---- Hand-off ---------------------------------------------------------------

    /// ⌘↵: what's typed, else the last question and its answer, to a project
    /// you pick.
    fn start_handoff(&mut self) {
        let Some(text) = self.handoff_text() else { return };
        // Start on the workspace's owning project (or the focused thread's).
        let projects = handoff_projects();
        let cursor = handoff_cursor(
            &projects,
            self.focused_project.as_deref(),
            self.focused.as_deref(),
            |id| host::thread(id).map(|t| t.cwd),
        );
        let last = self.draft.trim().is_empty() && self.files.is_empty();
        self.handoff = Some(Handoff { cursor, text, last });
    }

    /// What a hand-off sends: what's typed and attached, else the last
    /// question (with its files) and its answer. None with nothing to send.
    fn handoff_text(&mut self) -> Option<String> {
        let typed = self.draft.trim();
        Some(if typed.is_empty() && self.files.is_empty() {
            let (mut shown, _) = self.window_exchanges(2);
            let mut last = shown.pop()?;
            // Claude's answer to an escalation: the question is the one before.
            if last.escalated
                && let Some(before) = shown.pop()
            {
                last.question = before.question;
                last.files = before.files;
            }
            let question = with_files(&last.question, &last.files);
            let answer = last.answers.join("\n\n");
            if answer.is_empty() {
                question
            } else {
                format!(
                    "{question}\n\n---\nHanded over from the mini-agent, which answered:\n\n{answer}"
                )
            }
        } else {
            with_files(typed, &self.files)
        })
    }

    fn hand_off(&mut self, at: usize) {
        let Some(handoff) = self.handoff.take() else { return };
        let Some(project) = handoff_projects().into_iter().nth(at) else { return };
        // A thread of the user's own (not one this plugin starts, which the
        // sidebar would file under the mini-agent): sent once it's active.
        // Files may have come since the picker opened: they go too, after
        // the last exchange it showed, or with what's typed.
        let text = if handoff.last {
            with_files(&handoff.text, &self.files)
        } else {
            self.handoff_text().unwrap_or(handoff.text)
        };
        self.pending_send = Some(text);
        self.draft.clear();
        session::remove(DRAFT_KEY);
        self.files.clear();
        self.save_files();
        host::close_modal();
        host::new_pane_thread(Some(&project.path));
    }

    // ---- Permission prompts ---------------------------------------------------

    /// One of our threads stopped at a permission prompt: answer reads, and
    /// leave the rest for a card. (With the window closed, the app's own
    /// "needs you" toast says so, as for any thread.)
    fn prompted(&self, thread: &str, tool: &str, item: u64) {
        let Some(Item::Tool(call)) = host::thread_item(thread, item) else { return };
        if call.id != tool {
            return;
        }
        if self.is_local(thread) {
            // The provider asks before reading outside its folders, and
            // that waits for the user, unless it's a file they attached.
            if read_path(&call.name, &call.input).is_some_and(|path| self.attached(thread, &path)) {
                host::answer_permission(thread, tool, true, false);
            }
            return;
        }
        if policy::reads(&call.name, &call.input, &self.cli) {
            host::answer_permission(thread, tool, true, false);
        } else if DENY.contains(&call.name.as_str()) {
            // Claude Code honours the deny rules itself; Codex asks (an
            // edit, say), and never may.
            host::answer_permission(thread, tool, false, false);
        }
    }

    /// Whether `path` is a file the user attached to a question this
    /// plugin sent to the local thread `thread` (as recorded when sent: a
    /// block in the transcript could have come from anyone).
    fn attached(&self, thread: &str, path: &str) -> bool {
        self.flow.values().any(|day| {
            day.thread(flow::LOCAL).is_some_and(|t| t == thread)
                && day
                    .asked
                    .iter()
                    .any(|a| a.provider == flow::LOCAL && a.files.iter().any(|f| f.path == path))
        })
    }

    /// Allow every read still waiting in the window's conversation: ones
    /// whose `ThreadInput` came while this plugin was reloading, or whose
    /// answer didn't take.
    fn allow_reads(&mut self) {
        let day = self.day(&self.window_day());
        for thread in day.threads() {
            let Some(last) = self.exchanges(thread, 1).0.pop() else { continue };
            for tool in last.auto {
                host::answer_permission(thread, &tool, true, false);
            }
            // A local model's read of a file the user attached.
            if let Some(Card { tool, read: Some(path), .. }) = last.card
                && self.is_local(thread)
                && self.attached(thread, &path)
            {
                host::answer_permission(thread, &tool, true, false);
            }
        }
    }

    /// The card waiting in the window's conversation, if any (the latest).
    fn card(&mut self) -> Option<Card> {
        self.window_exchanges(3).0.into_iter().rev().find_map(|e| e.card)
    }

    /// The window's last `count` exchanges, oldest first, in the order they
    /// were asked across the day's threads, and whether there are earlier
    /// ones. A question its thread doesn't have yet shows as asked.
    fn window_exchanges(&mut self, count: usize) -> (Vec<Exchange>, bool) {
        let day = self.day(&self.window_day());
        let busy =
            |thread: &str| host::thread(thread).is_some_and(|i| i.status == ThreadStatus::Running);
        if day.asked.is_empty() {
            // A day from before flows: its one thread.
            let Some(thread) = day.threads().next().cloned() else { return Default::default() };
            let (mut exchanges, earlier) = self.exchanges(&thread, count);
            if let Some(last) = exchanges.last_mut() {
                last.busy = busy(&thread) && !last.ended;
            }
            return (exchanges, earlier);
        }
        // Each thread's exchanges from the first one shown, and which of
        // them each question is.
        let (start, first) = window_range(&day, count);
        let mut lists = BTreeMap::new();
        for (provider, from) in first {
            if let Some(thread) = day.thread(&provider).cloned() {
                let mut exchanges = self.exchanges_from(&thread, from);
                if let Some(last) = exchanges.last_mut() {
                    last.busy = busy(&thread) && !last.ended;
                }
                lists.insert(provider, (from, exchanges));
            }
        }
        (arrange(&day, start, lists), start > 0)
    }

    /// `thread`'s exchanges from its `first` question (counting from 0) on.
    /// Every item's part is looked up (cached by revision), but only those
    /// from there on are copied and grouped.
    fn exchanges_from(&mut self, thread: &str, first: usize) -> Vec<Exchange> {
        let local = self.is_local(thread);
        let cache = self.parts.entry(thread.to_owned()).or_default();
        let mut parts = Vec::new();
        let mut questions = 0;
        for key in host::thread_items(thread) {
            if !matches!(cache.by_item.get(&key.id), Some((rev, _)) if *rev == key.rev) {
                let Some(item) = host::thread_item(thread, key.id) else { continue };
                let reads = (!local).then_some(self.cli.as_str());
                cache.by_item.insert(key.id, (key.rev, to_part(item, reads, thread)));
            }
            let Some((_, part)) = cache.by_item.get(&key.id) else { continue };
            if matches!(part, Part::Question(..)) {
                questions += 1;
            }
            if questions > first {
                parts.push(part.clone());
            }
        }
        group(parts)
    }

    /// The last `count` exchanges of `thread`, oldest first, and whether
    /// there are earlier ones. Reads items from the end only as far as it
    /// needs, and only the ones that changed since it last did.
    fn exchanges(&mut self, thread: &str, count: usize) -> (Vec<Exchange>, bool) {
        let local = self.is_local(thread);
        let cache = self.parts.entry(thread.to_owned()).or_default();
        let keys = host::thread_items(thread);
        let mut parts = Vec::new();
        let mut questions = 0;
        let mut start = 0;
        for (ix, key) in keys.iter().enumerate().rev() {
            let part = match cache.by_item.get(&key.id) {
                Some((rev, part)) if *rev == key.rev => part.clone(),
                _ => {
                    let Some(item) = host::thread_item(thread, key.id) else { continue };
                    let part = to_part(item, (!local).then_some(self.cli.as_str()), thread);
                    cache.by_item.insert(key.id, (key.rev, part.clone()));
                    part
                }
            };
            let question = matches!(part, Part::Question(..));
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
        let (exchanges, earlier) = self.window_exchanges(self.shown);
        self.earlier = earlier;
        // Esc skips a card. Enter allows it, unless files wait to be sent:
        // then it asks.
        let has_card = exchanges.iter().any(|e| e.card.is_some());
        let enter_allows = has_card && self.files.is_empty();

        let models = host::models();
        let providers = models::Providers::load();
        let model = self
            .next_model
            .as_deref()
            .and_then(|m| offered(m, &models))
            .or_else(|| setting_model(context_provider(self.focused.as_deref()).as_deref()));
        let model_name = model
            .as_deref()
            .map(|m| models::selected_model_name(Some(m), &models, &providers).1)
            .unwrap_or_else(|| "No model available".into());
        let placeholder = if enter_allows {
            "↵ allow · esc skip · or type a reply"
        } else if self.files.is_empty() {
            "Ask about Hal or your threads… (drop or paste files)"
        } else {
            "Ask about these files…"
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
                for exchange in &exchanges {
                    children.push(render_exchange(exchange));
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
            .on_drop(DROP)
            .child(input_row)
            .when(!self.files.is_empty(), |d| d.child(render_files(&self.files)))
            .child(body)
            .child(self.hints(has_card, enter_allows))
    }

    fn hints(&self, has_card: bool, enter_allows: bool) -> El {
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
        row = row
            .child(hint("↵", if enter_allows { "allow" } else { "ask" }))
            .child(hint("esc", if has_card { "skip" } else { "close" }));
        if !self.files.is_empty() && self.draft.is_empty() {
            row = row.child(hint(&pretty(self.keys_of("unattach")), "remove file"));
        }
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
                let mark = if thread.needs_input {
                    Some(thread_need_mark(input_need(&thread.id, thread.pending_question)))
                } else if thread.status == ThreadStatus::Running {
                    Some(thread_working_mark())
                } else if host::thread_finished_unseen(&thread.id) {
                    Some(thread_done_mark())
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

/// Which of `day`'s questions the window shows for `count`: from `start`
/// (back to the exchange an escalation answers), and the first exchange each
/// provider's thread is needed from.
fn window_range(day: &flow::Day, count: usize) -> (usize, BTreeMap<String, usize>) {
    let mut start = day.asked.len().saturating_sub(count);
    // The answer to an escalation shows with the exchange that escalated.
    while start > 0 && day.asked.get(start).is_some_and(|a| a.escalated) {
        start -= 1;
    }
    let mut first: BTreeMap<String, usize> = BTreeMap::new();
    for ix in start..day.asked.len() {
        let nth = nth_of(day, ix);
        first
            .entry(day.asked[ix].provider.clone())
            .and_modify(|f| *f = (*f).min(nth))
            .or_insert(nth);
    }
    (start, first)
}

/// Which of its thread's exchanges question `ix` is.
fn nth_of(day: &flow::Day, ix: usize) -> usize {
    day.asked[ix].index.and_then(|i| usize::try_from(i).ok()).unwrap_or_else(|| day.nth(ix))
}

/// The window's exchanges, in the order asked, from `day`'s question
/// `start` on: each from its thread's list (by provider: the index of the
/// list's first exchange, and the list), or as asked if it isn't in yet.
fn arrange(
    day: &flow::Day,
    start: usize,
    mut lists: BTreeMap<String, (usize, Vec<Exchange>)>,
) -> Vec<Exchange> {
    let mut out = Vec::with_capacity(day.asked.len().saturating_sub(start));
    for ix in start..day.asked.len() {
        let asked = &day.asked[ix];
        let found = lists.get_mut(&asked.provider).and_then(|(from, list)| {
            nth_of(day, ix).checked_sub(*from).and_then(|at| list.get_mut(at))
        });
        let mut exchange = match found {
            Some(exchange) => std::mem::take(exchange),
            None => Exchange {
                question: asked.question.clone(),
                files: asked.files.clone(),
                busy: true,
                ..Exchange::default()
            },
        };
        exchange.escalated = asked.escalated;
        out.push(exchange);
    }
    out
}

/// A local model's escalation, to send on to the hand-over model.
struct Forward {
    /// The `escalate` call's tool id.
    tool: String,
    /// What the hand-over model gets.
    message: String,
    question: String,
    files: Vec<File>,
}

/// The local model's escalations in `exchanges` not yet `forwarded`, for
/// the hand-over model on `provider`. Files attached to the question go on
/// with it.
fn to_forward(exchanges: &[Exchange], forwarded: &[String], provider: &str) -> Vec<Forward> {
    let mut out: Vec<Forward> = Vec::new();
    for exchange in exchanges {
        for (tool, reason) in &exchange.escalations {
            if forwarded.contains(tool) || out.iter().any(|f| &f.tool == tool) {
                continue;
            }
            let message = format!(
                "{}{}\n\n(A small local model handed this question to you: {reason})",
                exchange.context.as_ref().map(|c| format!("{c}\n")).unwrap_or_default(),
                exchange.question
            );
            let message = files::append(&message, &exchange.files, provider);
            out.push(Forward {
                tool: tool.clone(),
                message,
                question: exchange.question.clone(),
                files: exchange.files.clone(),
            });
        }
    }
    out
}

// ---- Settings -------------------------------------------------------------------

/// Every model currently offered by an enabled provider.
fn choices() -> Vec<ModelInfo> {
    host::models()
}

/// Resolve old Claude choices against today's qualified provider catalog.
fn offered(value: &str, models: &[ModelInfo]) -> Option<String> {
    let qualified = models::saved_model_id(if value.is_empty() { "default" } else { value });
    models.iter().find(|m| m.value == qualified).map(|m| m.value.clone())
}

fn context_provider(thread: Option<&str>) -> Option<String> {
    let thread = thread.map(str::to_owned).or_else(host::active_thread);
    if let Some(provider) = thread.as_deref().and_then(host::thread_provider) {
        return Some(provider);
    }
    let defaults = host::new_thread_defaults();
    defaults
        .model
        .as_deref()
        .and_then(|model| models::Providers::load().provider_id(model).map(str::to_owned))
        .or_else(|| host::providers().into_iter().find(|p| p.enabled && p.available).map(|p| p.id))
}

/// A saved choice wins while available. Automatic follows the thread.
fn setting_model(provider: Option<&str>) -> Option<String> {
    host::mini_agent_model(provider).1
}

/// The effort the setting names, if `model` takes it (None: its default).
/// Local models think ([`LOCAL_EFFORT`]), whatever the setting.
fn setting_effort(model: Option<&str>, models: &[ModelInfo]) -> Option<String> {
    if flow::is_local(model) {
        return Some(LOCAL_EFFORT.to_owned());
    }
    let effort = host::kv_get(EFFORT_KEY).unwrap_or_else(|| DEFAULT_EFFORT.to_owned());
    let levels = model
        .and_then(|value| models.iter().find(|m| m.value == value))
        .map(|m| m.effort_levels.clone())
        .unwrap_or_default();
    Some(effort).filter(|e| !e.is_empty() && levels.contains(e))
}

/// A local escalation needs an available non-local model.
fn handover_model(provider: Option<&str>) -> (Option<String>, Option<String>) {
    let models = choices();
    let model = host::kv_get(HANDOVER_KEY)
        .and_then(|v| offered(&v, &models))
        .or_else(|| setting_model(provider).filter(|m| !flow::is_local(Some(m))))
        .or_else(|| {
            models.iter().find(|m| !flow::is_local(Some(&m.value))).map(|m| m.value.clone())
        });
    let effort = setting_effort(model.as_deref(), &models);
    (model, effort)
}

/// What the local provider says about itself, when it isn't ready.
fn local_note() -> Option<String> {
    host::providers()
        .into_iter()
        .find(|p| p.id == flow::LOCAL)
        .filter(|p| !p.available)
        .map(|p| if p.note.is_empty() { "No local model server answers.".into() } else { p.note })
}

fn render_settings(highlighted: Option<&str>) -> El {
    let models = choices();
    let (saved, model) = host::mini_agent_model(context_provider(None).as_deref());
    let selected = saved.as_deref().and_then(|v| offered(v, &models));
    let effort = host::kv_get(EFFORT_KEY).unwrap_or_else(|| DEFAULT_EFFORT.to_owned());
    let levels = model
        .as_deref()
        .filter(|m| !flow::is_local(Some(m)))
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
    let providers = models::Providers::load();
    let model_choice = |m: &ModelInfo| {
        choice(
            m.display_name.clone(),
            m.description.clone(),
            selected.as_ref() == Some(&m.value),
            action("set-model", &m.value),
        )
    };
    let mut model_rows = vec![choice(
        "Automatic".into(),
        "Use the fast model of the thread’s provider.".into(),
        saved.is_none(),
        "auto-model".into(),
    )];
    for group in models::by_provider(&models, &providers) {
        model_rows.push(provider_heading(&group.name));
        model_rows.extend(group.models.into_iter().map(model_choice));
    }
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
    let local = flow::is_local(model.as_deref());
    div()
        .id("mini-agent-settings")
        .size_full()
        .scroll_y()
        .p(20.)
        .flex_col()
        .gap(10.)
        .child(div().text_sm().text_color("text-muted").child(
            "The mini-agent (⌘⇧K) answers quick questions about Hal and its threads, \
                 and asks before it acts. Thread titles use this model when it can provide a title. \
                 ⌥M in its window picks another model for the next question only.",
        ))
        .when(saved.is_some(), |d| d.child(div().text_xs().text_color("text-faint").child(
            "A model that needs a completed turn can title only its own provider’s threads. New worktrees use the opening words in that case.",
        )))
        .child(settings_heading("Model", highlighted == Some("model")))
        .child(div().flex_col().gap(2.).children(model_rows))
        .when_some(local_note(), |d, note| {
            d.child(div().text_xs().text_color("text-faint").child(format!(
                "Models on this machine: {note} (Settings › Providers › Local models)"
            )))
        })
        .child(div().h(6.))
        .child(settings_heading("Effort", highlighted == Some("effort")))
        .child(if local {
            div().text_xs().text_color("text-faint").child(
                "Local models think here: a second or two slower, but they hand what needs \
                 real work on far more reliably. Effort applies to other models.",
            )
        } else if levels.is_empty() {
            div().text_xs().text_color("text-faint").child("This model has no effort levels.")
        } else {
            efforts
        })
}

// ---- Exchanges ------------------------------------------------------------------

/// What the window keeps of a transcript item. `cli`: see [`policy::reads`].
/// `reads`: the CLI path [`policy::reads`] trusts, for a thread whose read
/// prompts this plugin answers; `None` for a local one, whose provider asks
/// only when it has a reason (outside the folders, a rule), so the user does.
fn to_part(item: Item, reads: Option<&str>, thread: &str) -> Part {
    match item {
        Item::User((text, _)) => {
            let context = text
                .split_once('\n')
                .map(|(first, _)| first)
                .filter(|first| first.starts_with(CONTEXT_TAG))
                .map(str::to_owned);
            let (question, files) = files::split(&strip_context(&text));
            Part::Question(question, context, files)
        }
        Item::Assistant((text, _)) if !text.trim().is_empty() => Part::Answer(text),
        Item::Tool(call) => {
            let what = || policy::describe(&call.name, &call.input, &call.summary);
            let (mut card, mut auto, mut skipped) = (None, None, None);
            match call.permission {
                PermissionState::Pending
                    if reads.is_some_and(|cli| policy::reads(&call.name, &call.input, cli)) =>
                {
                    auto = Some(call.id.clone());
                }
                PermissionState::Pending => {
                    card = Some(Card {
                        thread: thread.to_owned(),
                        what: what(),
                        tool: call.id.clone(),
                        read: read_path(&call.name, &call.input),
                    })
                }
                PermissionState::Denied => skipped = Some(what()),
                PermissionState::None | PermissionState::Allowed => {}
            }
            // Only one the provider left to us ("Handed to …"), not one it
            // handed to a thread of its own.
            let escalate = (call.name == ESCALATE_TOOL
                && call
                    .output
                    .as_ref()
                    .is_some_and(|o| !o.is_error && o.content.starts_with("Handed to")))
            .then(|| {
                let reason = json::Value::parse(&call.input)
                    .and_then(|v| v.get("reason")?.as_str().map(str::to_owned))
                    .unwrap_or_default();
                (call.id.clone(), reason)
            });
            Part::Step { line: step_line(&call), card, auto, skipped, escalate }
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
        if let Part::Question(question, context, files) = part {
            out.push(Exchange { question, context, files, ..Default::default() });
            continue;
        }
        if out.is_empty() {
            out.push(Exchange::default());
        }
        let Some(exchange) = out.last_mut() else { continue };
        match part {
            Part::Answer(text) => exchange.answers.push(text),
            Part::Step { line, card, auto, skipped, escalate } => {
                exchange.steps.push(line);
                exchange.escalations.extend(escalate);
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
            Part::Question(..) | Part::Other => {}
        }
    }
    out
}

/// The file a `Read` call reads.
fn read_path(tool: &str, input: &str) -> Option<String> {
    (tool == "Read")
        .then(|| json::Value::parse(input)?.get("file_path")?.as_str().map(str::to_owned))
        .flatten()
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

fn render_exchange(exchange: &Exchange) -> El {
    let mut col = div().flex_col().gap(8.);
    if exchange.escalated {
        // Under the exchange that escalated: whose answer this is.
        col = col.child(
            div()
                .flex_row()
                .items_center()
                .gap(6.)
                .text_xs()
                .text_color("text-faint")
                .child(icon("sparkle").size(11.))
                .child("Handed over"),
        );
    } else if !exchange.question.is_empty() {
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
    if !exchange.escalated && !exchange.files.is_empty() {
        let names: Vec<&str> = exchange.files.iter().map(|f| f.name.as_str()).collect();
        let paths: Vec<&str> = exchange.files.iter().map(|f| f.path.as_str()).collect();
        col = col.child(
            div()
                .flex_row()
                .items_center()
                .gap(6.)
                .pl(16.)
                .text_xs()
                .text_color("text-faint")
                .tooltip(paths.join("\n"))
                .child(icon("paperclip").size(11.))
                .child(div().flex_1().min_w_0().truncate().child(names.join(", "))),
        );
    }
    let busy = exchange.busy && exchange.card.is_none();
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

/// The files waiting to go with the next question, as chips: a thumbnail
/// for an image, else an icon, the name, and × to take it off.
fn render_files(files: &[File]) -> El {
    div()
        .flex_row()
        .flex_wrap()
        .gap(6.)
        .px(16.)
        .py(8.)
        .border_b(1.)
        .border_color("border")
        .children(files.iter().enumerate().map(|(ix, file)| {
            let preview = if file.is_image() {
                div()
                    .size(20.)
                    .rounded(4.)
                    .overflow_hidden()
                    .flex_none()
                    .child(image(file.path.clone()).size_full().object_cover())
            } else {
                div().flex_none().child(icon("file").size(13.).text_color("text-faint"))
            };
            div()
                .id(format!("file-{ix}"))
                .flex_row()
                .items_center()
                .gap(6.)
                .max_w(240.)
                .pl(4.)
                .pr(2.)
                .py(2.)
                .rounded(6.)
                .border_1()
                .border_color("border-strong")
                .text_xs()
                .tooltip(file.path.clone())
                .child(preview)
                .child(div().flex_1().min_w_0().truncate().child(file.name.clone()))
                .child(
                    div()
                        .flex_none()
                        .size(16.)
                        .flex_row()
                        .items_center()
                        .justify_center()
                        .rounded(4.)
                        .text_color("text-faint")
                        .hover(|s| s.bg("surface-hover").text_color("text"))
                        .cursor_pointer()
                        .tooltip("Remove")
                        .on_click(format!("unattach:{ix}"))
                        .child(icon("x").size(10.)),
                )
        }))
}

/// A hand-off's message: `text`, then the files attached, by path (and
/// name, for a stored copy).
fn with_files(text: &str, files: &[File]) -> String {
    if files.is_empty() {
        return text.to_owned();
    }
    let list: Vec<String> = files
        .iter()
        .map(|f| {
            if f.renamed() { format!("- {} ({})", f.path, f.name) } else { format!("- {}", f.path) }
        })
        .collect();
    let files = format!("Attached files:\n{}", list.join("\n"));
    if text.is_empty() { files } else { format!("{text}\n\n{files}") }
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

/// Which project the hand-off picker starts on: `focused_project` captured from
/// the workspace at `toggle()`, falling back to the project holding
/// `focused_thread` (or its cwd), else `0`.
fn handoff_cursor(
    projects: &[Project],
    focused_project: Option<&str>,
    focused_thread: Option<&str>,
    thread_cwd: impl FnOnce(&str) -> Option<String>,
) -> usize {
    let target = focused_project.map(str::to_owned).or_else(|| {
        let id = focused_thread?;
        projects
            .iter()
            .find(|p| p.threads.iter().any(|t| t == id))
            .map(|p| p.path.clone())
            .or_else(|| thread_cwd(id))
    });
    target.as_deref().and_then(|path| projects.iter().position(|p| p.path == path)).unwrap_or(0)
}

/// A provider's name over its models in the Settings list.
fn provider_heading(name: &str) -> El {
    div().px(10.).pt(10.).pb(2.).text_xs().medium().text_color("text-faint").child(name.to_owned())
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

    fn exchange(question: &str) -> Exchange {
        Exchange { question: question.into(), ..Exchange::default() }
    }

    fn asked(provider: &str, escalated: bool, index: Option<u64>) -> flow::Asked {
        flow::Asked {
            provider: provider.to_owned(),
            escalated,
            question: "q".into(),
            index,
            files: Vec::new(),
        }
    }

    const CODEX: &str = "hal.codex";

    #[test]
    fn the_window_shows_questions_in_the_order_asked() {
        // Local q0, Codex q0, local q1 (escalated to Codex q1), local q2.
        let day = flow::Day {
            asked: vec![
                asked(flow::LOCAL, false, Some(0)),
                asked(CODEX, false, Some(0)),
                asked(flow::LOCAL, false, Some(1)),
                asked(CODEX, true, Some(1)),
                asked(flow::LOCAL, false, Some(2)),
            ],
            ..flow::Day::default()
        };
        let (start, first) = window_range(&day, 2);
        // The last two, and the exchange the escalation answers.
        let want = BTreeMap::from([(flow::LOCAL.to_owned(), 1), (CODEX.to_owned(), 1)]);
        assert_eq!((start, first), (2, want));
        let lists = BTreeMap::from([
            (flow::LOCAL.to_owned(), (1, vec![exchange("l1"), exchange("l2")])),
            (CODEX.to_owned(), (1, vec![exchange("c1")])),
        ]);
        let shown: Vec<(String, bool)> =
            arrange(&day, start, lists).into_iter().map(|e| (e.question, e.escalated)).collect();
        assert_eq!(shown, [("l1".into(), false), ("c1".into(), true), ("l2".into(), false)]);
    }

    #[test]
    fn a_question_not_in_its_thread_yet_shows_as_asked() {
        let day =
            flow::Day { asked: vec![asked(flow::LOCAL, false, Some(3))], ..flow::Day::default() };
        let shown = arrange(&day, 0, BTreeMap::from([(flow::LOCAL.to_owned(), (3, Vec::new()))]));
        assert_eq!(shown[0].question, "q");
        assert!(shown[0].busy);
    }

    #[test]
    fn escalations_are_forwarded_once() {
        let mut e = exchange("refactor it");
        e.context = Some(format!("{CONTEXT_TAG} id=\"t\" />"));
        e.escalations = vec![("e1".into(), "big".into()), ("e1".into(), "big".into())];
        let out = to_forward(std::slice::from_ref(&e), &[], CLAUDE);
        assert_eq!(out.len(), 1);
        let message = &out[0].message;
        assert!(message.starts_with("<focused-thread id=\"t\" />\nrefactor it"), "{message}");
        assert!(message.ends_with("handed this question to you: big)"));
        assert!(to_forward(&[e], &["e1".into()], CLAUDE).is_empty());
    }

    #[test]
    fn escalations_take_the_files_along() {
        let mut e = exchange("what's in this?");
        e.files = vec![File::at("/tmp/shot.png")];
        e.escalations = vec![("e1".into(), "an image".into())];
        let out = to_forward(&[e], &[], CLAUDE);
        let (question, files) = files::split(&out[0].message);
        assert!(question.ends_with("handed this question to you: an image)"), "{question}");
        assert_eq!(files, [File::at("/tmp/shot.png")]);
        assert_eq!(out[0].files, files, "recorded as asked of the hand-over model");
        assert!(out[0].message.contains("with Read"), "the hint is for the hand-over model");
    }

    #[test]
    fn questions_show_without_their_files() {
        let sent = files::append(
            &format!("{CONTEXT_TAG} id=\"a\" />\nfile this"),
            &[File::at("/tmp/shot.png")],
            flow::LOCAL,
        );
        let Part::Question(question, context, files) =
            to_part(Item::User((sent, Vec::new())), None, "t")
        else {
            panic!("not a question")
        };
        assert_eq!(question, "file this");
        assert_eq!(context.as_deref(), Some("<focused-thread id=\"a\" />"));
        assert_eq!(files, [File::at("/tmp/shot.png")]);
        // Files alone still count as a question.
        let alone = files::append("", &[File::at("/tmp/a.pdf")], CLAUDE);
        let exchanges = group(vec![to_part(Item::User((alone, Vec::new())), None, "t")]);
        assert!(exchanges[0].is_question());
        assert!(!Exchange::default().is_question());
    }

    #[test]
    fn only_files_this_plugin_sent_count_as_attached() {
        let mut day = flow::Day::default();
        day.threads.insert(flow::LOCAL.into(), "local".into());
        day.threads.insert(CLAUDE.into(), "claude".into());
        day.asked.push(flow::Asked {
            files: vec![File::at("/tmp/a.log")],
            ..asked(flow::LOCAL, false, Some(0))
        });
        day.asked.push(flow::Asked {
            files: vec![File::at("/tmp/b.png")],
            ..asked(CLAUDE, false, Some(0))
        });
        let mut agent = MiniAgent::default();
        agent.flow.insert("2026-11-25".into(), day);
        assert!(agent.attached("local", "/tmp/a.log"));
        // Asked of another thread, or never sent (a forged block in the
        // transcript isn't looked at).
        assert!(!agent.attached("local", "/tmp/b.png"));
        assert!(!agent.attached("local", "/etc/passwd"));
        assert!(!agent.attached("other", "/tmp/a.log"));
        assert_eq!(read_path("Read", r#"{"file_path":"/x"}"#).as_deref(), Some("/x"));
        assert_eq!(read_path("Grep", r#"{"file_path":"/x"}"#), None);
    }

    #[test]
    fn hand_offs_list_the_files() {
        assert_eq!(with_files("look", &[]), "look");
        assert_eq!(
            with_files("look", &[File::at("/a.png"), File::at("/b.pdf")]),
            "look\n\nAttached files:\n- /a.png\n- /b.pdf"
        );
        let copy = File::named("/d/7c06.png", "Pasted image").unwrap();
        assert_eq!(with_files("", &[copy]), "Attached files:\n- /d/7c06.png (Pasted image)");
    }

    #[test]
    fn local_models_think_here() {
        assert_eq!(setting_effort(Some("hal.local:qwen3.5:4b"), &[]).as_deref(), Some("thinking"));
    }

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

    #[test]
    fn saved_hand_over_models_must_be_available() {
        let available = [ModelInfo {
            value: "hal.codex:luna".into(),
            display_name: "Luna".into(),
            description: String::new(),
            effort_levels: Vec::new(),
        }];
        assert_eq!(offered("hal.codex:luna", &available).as_deref(), Some("hal.codex:luna"));
        assert_eq!(offered("hal.gone:x", &available), None);
    }

    fn project(path: &str, threads: &[&str]) -> Project {
        Project {
            path: path.into(),
            name: path.rsplit('/').next().unwrap_or(path).into(),
            threads: threads.iter().map(|t| (*t).to_owned()).collect(),
            pinned: Vec::new(),
            icon: None,
            icon_picked: false,
        }
    }

    #[test]
    fn toggle_workspace_capture_handles_projects_worktrees_remote_and_own_threads() {
        let mut agent = MiniAgent::default();
        agent.days.insert("2026-12-02".into(), "mine-1".into());

        // Project-tagged workspace with no focused thread captures owning project only.
        let project_only = workspace::Here::Project("/repo/b".into());
        assert_eq!(
            agent.capture_workspace(&project_only, |_| Some("/repo/b".into())),
            (None, Some("/repo/b".into()))
        );

        // Local thread in a linked worktree captures both thread and owning project.
        let worktree_thread = workspace::Here::Thread("t-wt".into());
        assert_eq!(
            agent.capture_workspace(&worktree_thread, |_| Some("/repo/b".into())),
            (Some("t-wt".into()), Some("/repo/b".into()))
        );

        // Mini-agent's own thread is excluded for both focused thread and project.
        let own_thread = workspace::Here::Thread("mine-1".into());
        assert_eq!(
            agent.capture_workspace(&own_thread, |_| unreachable!("own thread skipped")),
            (None, None)
        );

        // Remote thread and remote project capture neither.
        let remote_thread = workspace::Here::Thread("remote:srv1:r1".into());
        assert_eq!(agent.capture_workspace(&remote_thread, |_| None), (None, None));
        let remote_project = workspace::Here::Project("remote:srv1:/srv/p".into());
        assert_eq!(
            agent.capture_workspace(&remote_project, |_| Some("remote:srv1:/srv/p".into())),
            (None, None)
        );
    }

    #[test]
    fn handoff_cursor_preselects_owning_project_for_project_workspace_and_worktree_thread() {
        let projects = vec![project("/repo/a", &["a1"]), project("/repo/b", &["b-wt"])];

        // Project-only workspace preselects `/repo/b` without a focused thread.
        assert_eq!(
            handoff_cursor(&projects, Some("/repo/b"), None, |_| unreachable!("project matched")),
            1
        );

        // Worktree thread whose owning project was captured at toggle() preselects `/repo/b`.
        assert_eq!(
            handoff_cursor(&projects, Some("/repo/b"), Some("b-wt"), |_| {
                Some("/repo/b/.hal/worktrees/feat".into())
            }),
            1
        );

        // Even if focused_project was absent, falls back to project holding focused thread.
        assert_eq!(
            handoff_cursor(&projects, None, Some("b-wt"), |_| {
                Some("/repo/b/.hal/worktrees/feat".into())
            }),
            1
        );

        // Unmatched / empty / remote context falls back to 0.
        assert_eq!(handoff_cursor(&projects, None, None, |_| None), 0);
        assert_eq!(handoff_cursor(&projects, Some("/repo/missing"), None, |_| None), 0);
    }
}
