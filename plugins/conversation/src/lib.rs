//! The conversation: the thread header and the transcript.
//!
//! The transcript is a virtual list whose rows are cached by key, so each
//! row's key carries everything that changes how it looks: the host's item
//! revision, whether the thread is running (for tool calls still in flight)
//! and the revision of any local UI state (question drafts).
//!
//! Back-to-back tool calls fold into one row as they arrive (`groups`):
//! a folded group is one row in the list, keyed by its first item and last call.

use std::collections::{BTreeSet, HashMap, HashSet, hash_map::Entry};
use std::fmt::Write as _;

use groups::{Call, Kind, Row};
use hal_sdk::interests::{self, Interest, Topic};
use hal_sdk::json::Value;
use hal_sdk::{
    mention::{self, MentionKind, SentMention, slug},
    *,
};

mod drawer;
mod groups;
mod hal_call;
mod images;
mod landmarks;
mod preview_card;
mod quiet;
mod remote;
mod secret;
mod subthreads;
mod time;
mod unread;
mod width;

const ID: &str = "hal.conversation";
/// The composer's width at most (`CONTENT_MAX_W` in `plugins/composer`).
const COMPOSER_MAX_W: f32 = 780.;
/// Subagent steps shown under a collapsed, still-running Agent call.
const LIVE_SUBAGENT_STEPS: usize = 4;
const OUTPUT_PREVIEW_LINES: usize = 40;
/// The newest items a long transcript draws first, after a launch, a
/// restart or a hot-swap, before its older items are worked out.
const FIRST_ITEMS: usize = 80;
/// Older items worked out a frame after that, until the transcript is whole.
const ITEMS_PER_FRAME: usize = 1000;
/// Expanded content longer than this gets a "Collapse" at its end too.
const COLLAPSE_FOOTER_LINES: usize = 12;
/// A message from another thread, session or plugin longer than this many
/// lines (or `FOLDED_MESSAGE_CHARS`, as paragraphs wrap) starts folded.
const FOLDED_MESSAGE_LINES: usize = 6;
const FOLDED_MESSAGE_CHARS: usize = 600;
/// How much of a folded message shows (px): about `FOLDED_MESSAGE_LINES`.
const FOLDED_MESSAGE_H: f32 = 132.;
/// How much of a folded message's bottom fades out (px): about two lines.
const FOLDED_FADE_H: f32 = 44.;

/// Maximum number of off-screen threads whose per-item caches are retained
/// before evicting the least-recently-used off-screen caches.
const MAX_OFFSCREEN_CACHES: usize = 16;

/// What the transcript works out from an item, kept until it changes.
#[derive(Clone, Copy, Debug)]
struct Info {
    /// What else its row depends on.
    follows: Follows,
    /// What it is to `groups`.
    kind: Kind,
    /// Whether the unread pill counts it.
    counts: bool,
    /// What it is to quiet mode's turns.
    part: quiet::Part,
    /// A reply that ends on a question.
    asks: bool,
    /// What the agent says in it, for folding short updates.
    said: quiet::Said,
    /// A question card with the user's answers: their say in the turn, as a
    /// message of theirs is.
    answered: bool,
}

impl Info {
    /// Whether it ends a group of calls wherever it stands: not a call or a
    /// thought, and not a short update, which is in a group where those fold.
    fn ends_group(self) -> bool {
        self.kind == Kind::Other && self.said != quiet::Said::Briefly
    }
}

/// Per-thread rebuildable item caches, keyed by `u64` item id. Dropped on
/// `ThreadDeleted` and bounded for off-screen threads by
/// [`MAX_OFFSCREEN_CACHES`]. User UI choices (`thread_ui`, `drawers`,
/// `docked`, `drafts`) live outside this struct so eviction never loses them.
#[derive(Default)]
struct ThreadCache {
    /// Monotonic counter when this thread's cache was last touched, for LRU
    /// eviction of off-screen threads.
    last_used: u64,
    /// Per item id: its revision, and what's worked out from it. Saves
    /// refetching unchanged items on every render.
    live: HashMap<u64, (u64, Info)>,
    /// Local transcript still growing upward on its first draws: the id of
    /// the oldest item drawn so far (`shown_from`).
    growing: Option<u64>,
    /// Local transcript whose every item has been worked out since the
    /// plugin started: drawn whole.
    whole: bool,
    /// Per item id: its landmark on the scrollbar, if it is one; kept with
    /// `live`.
    landmarks: HashMap<u64, landmarks::Landmark>,
    /// Pictures shown by this thread's transcript, by item id.
    images: images::ThreadGallery,
    /// What agents showed with `hal call preview show`, drawn as cards.
    cards: preview_card::ThreadCards,
}

/// Per-thread user UI state keyed by `u64` item id: fold toggles and folder
/// notice errors. Cleared on `ThreadDeleted`, never evicted by the off-screen
/// cache cap.
#[derive(Default)]
struct ThreadUi {
    /// Long messages from other threads, sessions or plugins the user
    /// unfolded (not persisted: they start folded).
    unfolded: HashSet<u64>,
    /// Why the last button of a "folder is gone" notice didn't work, by item
    /// id: shown under its buttons.
    folder_errors: HashMap<u64, String>,
    /// Groups of tool calls the user folded (true) or unfolded (false), by
    /// first item id. Others fold as `groups` says.
    folded_groups: HashMap<u64, bool>,
    /// Earlier turns the user opened in quiet mode, by first item id.
    open_turns: HashSet<u64>,
}

#[derive(Default)]
struct Conversation {
    /// In-progress answers to AskUserQuestion cards, keyed by "<thread>|<item>".
    drafts: HashMap<String, Draft>,
    /// Source of fresh draft revisions (so row keys never repeat).
    counter: u64,
    /// Per-thread rebuildable item caches, keyed by thread id.
    thread_caches: HashMap<String, ThreadCache>,
    /// Per-thread user fold choices and folder-notice errors, keyed by thread id.
    thread_ui: HashMap<String, ThreadUi>,
    /// Monotonic counter for [`ThreadCache::last_used`] LRU eviction.
    cache_clock: u64,
    /// The marks each view's transcript put on its scrollbar.
    list_marks: hal_sdk::list_marks::ListMarks,
    /// Threads whose drawer is open → the section picked there (a
    /// qualified panel; empty: the first).
    drawers: HashMap<String, String>,
    /// Per [`dock_key`]: whether the conversation view was wide enough to
    /// dock the drawer, when it last drew (the header hangs it otherwise).
    docked: HashMap<String, bool>,
    /// Bumped whenever plugins offer different things to `@`-mention, so
    /// the chips for them in sent messages draw again.
    mentions_rev: u64,
    /// A thread whose drawer was just opened (or switched to another
    /// section): its section gets the keyboard once it's on screen, so its
    /// keys work without a click in it.
    focus_drawer: Option<String>,
    /// What `QUESTION_KEYS` are bound to now (read on first use: `keys_for`
    /// is empty during `init`), and what we last asked the host for.
    keys: Option<Vec<(&'static str, Vec<String>)>>,
    view_keys: Vec<String>,
    /// This plugin's views on screen → the thread each shows.
    views: HashMap<u64, String>,
    /// The threads our views on screen show, as `host::views` lists them.
    /// Read again only when that can change (`note_views`), not on every
    /// render: a streaming thread renders each view every frame.
    on_screen: BTreeSet<String>,
    /// The thread whose conversation has the keyboard while it asks a
    /// question: its card shows the highlight and takes `QUESTION_KEYS`.
    keyboard: Option<String>,
    /// Bumped when keys are rebound, so question cards draw their keys again.
    keys_rev: u64,
    /// Whether new threads default to a new git worktree (`true`) or the main
    /// checkout (`false`), pushed by `hal.composer`. `None` before syncing
    /// (defaults to `true`).
    worktree_default: Option<bool>,
    /// Whether we have asked `hal.composer` for its worktree default once.
    worktree_synced: bool,
    /// The lowest row on screen in each remote transcript (its key after
    /// `<thread>|`), to look at again once a page of earlier items is in.
    lowest_seen: HashMap<String, String>,
    /// Remote threads with a page of earlier items asked for.
    loading_earlier: HashSet<String>,
    /// Subthreads drawer section state (filter, archived toggle, keyboard nav).
    subthreads: subthreads::State,
    /// Each transcript view's visit: its "New messages" divider and hold.
    visits: unread::Visits,
    /// Views whose visit ended as they left the screen (another workspace):
    /// back on screen, they render again to start a new one.
    left: HashSet<u64>,
    /// How wide the column is: kept in the plugin's store, not its state.
    width: width::Width,
    /// Which threads show only their last turn: in the plugin's store too.
    quiet: quiet::Quiet,
}
persist!(Conversation { drafts, counter, drawers, mentions_rev, worktree_default });

/// Keys a question card takes while its conversation has the keyboard
/// (`set_view_keys`): (name, title, default keys). Rebindable in Settings.
const QUESTION_KEYS: &[(&str, &str, &[&str])] = &[
    ("q-submit", "Question: submit the answers", &["cmd-enter"]),
    ("q-down", "Question: highlight the next option", &["down"]),
    ("q-up", "Question: highlight the previous option", &["up"]),
    ("q-next", "Question: go to the next question", &["tab"]),
    ("q-prev", "Question: go to the previous question", &["shift-tab"]),
    ("q-pick", "Question: choose the highlighted option", &["space", "enter"]),
    ("q-1", "Question: choose option 1", &["1"]),
    ("q-2", "Question: choose option 2", &["2"]),
    ("q-3", "Question: choose option 3", &["3"]),
    ("q-4", "Question: choose option 4", &["4"]),
    ("q-5", "Question: choose option 5", &["5"]),
    ("q-6", "Question: choose option 6", &["6"]),
    ("q-7", "Question: choose option 7", &["7"]),
    ("q-8", "Question: choose option 8", &["8"]),
    ("q-9", "Question: choose option 9", &["9"]),
];

/// What a transcript row shows besides its own item, so its key has to
/// change with it too.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Follows {
    #[default]
    Nothing,
    /// Whether the thread is running (a tool call waiting for its output).
    Running,
    /// The item after it (an automatic compact shows how its turn ended).
    Next,
    /// What plugins offer to mention (a message mentions some).
    Mentions,
    /// Whether its conversation has the keyboard (a question waiting for
    /// an answer shows the highlight then), and the keys it shows.
    Keyboard,
}

/// `send-options.meta` key the "Compact when idle" plugin tags its
/// `/compact` with.
const AUTO_COMPACT: &str = "auto-compact";

/// A plugin sent this `/compact` on its own, to compact the thread before
/// its prompt cache expired: drawn as a divider, not a message.
fn is_auto_compact(thread: &str, item: u64) -> bool {
    compacts_on_its_own(thread, item, host::item_sender(thread, item).as_ref())
}

/// [`is_auto_compact`], for a message whose sender is known.
fn compacts_on_its_own(thread: &str, item: u64, sender: Option<&MessageSender>) -> bool {
    sender.is_some_and(|s| s.reference.starts_with("plugin:"))
        && host::item_meta(thread, item).iter().any(|(key, _)| key == AUTO_COMPACT)
}

/// Answers being put together for one AskUserQuestion card.
#[derive(Default, Clone)]
struct Draft {
    /// Per question: chosen option indices (`options.len()` = "Other").
    selected: Vec<BTreeSet<usize>>,
    /// Per question: the "Other" free text.
    other: Vec<String>,
    rev: u64,
    /// The highlighted option (question, option), moved with the keys.
    at_q: usize,
    at_o: usize,
}
persist!(Draft { selected, other, rev, at_q, at_o });

impl Plugin for Conversation {
    fn manifest(&self) -> Manifest {
        let built = manifest(ID, "Conversation")
            .description("Thread header and transcript")
            .panel("header", "Thread header")
            .panel("transcript", "Transcript")
            .panel("thread", "Conversation")
            .panel(drawer::SESSION, "Session")
            .panel(subthreads::SECTION, "Subthreads")
            // Beside a conversation on the phone, as a Panels tab.
            .on_phone_in(subthreads::SECTION, PanelScope::Thread)
            .panel_icon(subthreads::SECTION, "fork")
            .panel(subthreads::SUMMARY, "Subthreads: summary")
            // The conversation itself is the Mac's own, through the thread
            // API: another computer shows its own transcript and composer.
            .not_on_computers("header")
            .not_on_computers("transcript")
            .not_on_computers("thread")
            // Parts of the conversation pane and its drawer, not panes.
            .embedded("header")
            .embedded("transcript")
            .embedded(drawer::SESSION)
            .embedded(subthreads::SECTION)
            .viewer(Ref::THREAD, "thread")
            .command("interrupt", "Interrupt the agent", Some("escape"))
            .command("fork", "Fork thread", None)
            .command("fork-last-turn", "Fork thread from its last finished turn", None)
            .command("drawer", "Open or close the thread's drawer", Some("cmd-alt-b"))
            .command(width::WIDER, "Conversation width: Wider", None)
            .command(width::NARROWER, "Conversation width: Narrower", None)
            .command(quiet::THREAD, "Quiet mode: turn on or off in this thread", None)
            .settings(width::SETTINGS, "Conversation", "message")
            .setting(width::SETTING, "Conversation width", "wide narrow full column messages")
            .setting(
                quiet::SETTING,
                "Quiet mode",
                "calm focus last turn hide earlier turns history",
            )
            .setting(
                quiet::UPDATES_SETTING,
                "Fold short updates with their calls",
                "quiet progress narration chatter talkative steps tool calls group",
            )
            // Each computer's own: Settings there shows its sections.
            .not_on_computers(width::SETTINGS);
        let built = QUESTION_KEYS
            .iter()
            .fold(built, |m, (name, title, defaults)| m.key(name, title, defaults));
        subthreads::KEYS
            .iter()
            .fold(built, |m, (name, title, defaults)| m.key(name, title, defaults))
            // Answers permission prompts and questions. Built-ins have it
            // without asking; declared so the manifest says what it does.
            .capability("threads")
            .build()
    }

    fn init(&mut self, previous: Option<String>) {
        if let Some(saved) = util::restore::<Conversation>(previous) {
            *self = saved;
        }
        // Answered, skipped or deleted while this wasn't running. Another
        // computer's card may not be here yet (its transcript comes once
        // shown): kept until it says the question is settled.
        self.drafts.retain(|slot, _| keep_on_load(slot));
        self.width = width::Width::load();
        self.width.publish();
        self.quiet = quiet::Quiet::load();
        // A file or terminal tab can have focus while the last conversation
        // is still the active thread. Its shortcuts belong to its views.
        host::scope_commands(
            &["interrupt", "drawer", "fork", "fork-last-turn", quiet::THREAD].map(str::to_owned),
        );
        drawer::extend();
        self.note_views(&host::views());
        self.subscribe(None);
    }

    fn save_state(&self) -> Option<String> {
        Some(saved(self))
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        if view.surface == width::SETTINGS {
            let picked = highlighted_setting(view);
            let highlighted = |setting| picked.as_deref() == Some(setting);
            return div()
                .size_full()
                .scroll_y()
                .p(18.)
                .flex_col()
                .gap(24.)
                .child(width::settings(self.width, highlighted(width::SETTING)))
                .child(quiet::settings(
                    &self.quiet,
                    highlighted(quiet::SETTING),
                    highlighted(quiet::UPDATES_SETTING),
                ));
        }
        self.list_marks.start(view.id);
        // A phone's Subthreads tab: its own thread (never the Mac's active
        // one) and its own touch layout, and no keyboard to claim.
        if view.surface == subthreads::SECTION && subthreads::is_touch(view.form_factor) {
            let el = match subthreads::phone_thread(view) {
                Some(t) => self.subthreads.render_phone(view, &t),
                None => {
                    interests::subscribe_view(view.id, &[]);
                    div()
                }
            };
            self.subscribe(None);
            return el;
        }
        let thread = view_thread(view);
        // The drawer's Session section. Before the bookkeeping below: it
        // isn't a conversation, so it mustn't take a question's keys when
        // it has the keyboard.
        if view.surface == drawer::SESSION {
            self.subscribe(thread.as_deref());
            subscribe_session_view(view, thread.as_deref());
            return thread
                .as_deref()
                .and_then(host::thread)
                .map_or_else(div, |info| drawer::session(&info));
        }
        if view.surface == subthreads::SUMMARY {
            let el = match thread.as_deref() {
                Some(t) => self.subthreads.render_summary(view, t),
                None => {
                    subscribe_view(view, None);
                    div()
                }
            };
            self.subscribe(thread.as_deref());
            return el;
        }
        if view.surface == subthreads::SECTION {
            if self.subthreads.note_view(view.id) {
                self.sync_keyboard();
            }
            let el = match thread.as_deref() {
                Some(t) => self.subthreads.render_section(view, t),
                None => {
                    subscribe_view(view, None);
                    div()
                }
            };
            self.subscribe(thread.as_deref());
            return el;
        }
        self.load_keys();
        if let Some(thread) = &thread {
            match self.views.entry(view.id) {
                Entry::Occupied(shown) if shown.get() == thread => {}
                slot => {
                    slot.insert_entry(thread.clone());
                    self.sync_keyboard();
                }
            }
        }
        match view.surface.as_str() {
            "header" => {
                // The height of the pane header's first line (the layout says).
                let line = prop(view, "line").and_then(|l| l.parse().ok()).unwrap_or(34.);
                // `untitled`: the layout draws the title itself (so the
                // pane can be dragged by it).
                let titled = prop(view, "untitled").is_none();
                let docked = thread.as_deref().and_then(|t| self.docked.get(&dock_key(view, t)));
                let el =
                    self.header(view, thread.as_deref(), view.width, line, titled, docked.copied());
                self.subscribe(thread.as_deref());
                el
            }
            // A whole conversation (what `thread:` references show): the
            // transcript, with the composer under it.
            "thread" => {
                self.subscribe(thread.as_deref());
                subscribe_view(view, thread.as_deref());
                let composer_props =
                    thread.as_deref().map_or_else(|| "{}".to_owned(), |t| props(&[("thread", t)]));
                let composer =
                    mount(Ref::panel("hal.composer/composer"), "composer", composer_props);
                // A thread that hasn't started: the composer in the middle,
                // under the greeting. It moves down once there's a message.
                // Remote threads never have a local session_id, so never treat
                // them as a fresh local draft.
                let fresh = thread
                    .as_deref()
                    .filter(|t| !hal_sdk::is_remote(t))
                    .and_then(host::thread)
                    .filter(|info| {
                        info.session_id.is_none()
                            && info.outbox.is_empty()
                            && host::thread_item_count(&info.id) == 0
                    });
                if let Some(info) = fresh {
                    // Nothing unread: its first rows are read as they come.
                    self.visits.visit(view.id, &info.id, u64::MAX, 0, false);
                    self.ensure_worktree_synced();
                    let greeting = div()
                        .size_full()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(20.)
                        .pb(48.)
                        // The composer pads its own sides.
                        .child(div().px(24.).child(greeting(Some(&info), self.worktree_new())))
                        .child(div().w_full().max_w(760.).child(composer));
                    // A new thread's drawer docks beside its greeting too.
                    return self.with_drawer(view, &info.id, greeting);
                }
                // A new remote thread before its first message starts the
                // thread on the remote machine: centered greeting naming the
                // computer and project, with the composer underneath.
                if let Some(t) = thread.as_deref().filter(|t| hal_sdk::remote::is_draft(t))
                    && let Some(draft) = host::remote_draft(t)
                {
                    let server = hal_sdk::remote::server_of(t);
                    let unknown =
                        server.as_ref().is_some_and(|s| hal_sdk::remote::is_unknown(&s.id));
                    let project = hal_sdk::remote::project_name(&draft.path);
                    // In a git project there: start in a new worktree or not.
                    let worktree = host::thread_location(t)
                        .filter(|l| l.checkout.is_some())
                        .map(|l| worktree_chip(t, &l, self.worktree_new()));
                    return div()
                        .id("remote-draft-scroll")
                        .size_full()
                        .overflow_hidden()
                        .scroll_y()
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .with(Style::MinH(Length::Fraction(1.)))
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap(20.)
                                .pt(8.)
                                .pb(48.)
                                .child(div().w_full().px(24.).child(remote::draft_greeting(
                                    &draft,
                                    server.as_ref(),
                                    unknown,
                                    project,
                                    worktree,
                                )))
                                .child(div().w_full().max_w(760.).child(composer)),
                        );
                }
                let body = match &thread {
                    Some(thread) => self.transcript(view.id, thread),
                    None => empty_state(None, self.worktree_new()),
                };
                let conversation = div()
                    .size_full()
                    .flex_col()
                    .child(div().flex_1().min_h_0().child(body))
                    .children(thread.as_deref().and_then(|t| secret::cards(t, view.width)))
                    .child(div().flex_none().child(composer))
                    .when_some(thread.as_deref(), |d, thread| {
                        d.child(place_line(thread, view.width))
                    });
                let Some(thread) = thread else { return conversation };
                self.with_drawer(view, &thread, conversation)
            }
            _ => {
                self.subscribe(thread.as_deref());
                subscribe_view(view, thread.as_deref());
                match thread {
                    Some(thread) => self.transcript(view.id, &thread),
                    None => empty_state(None, self.worktree_new()),
                }
            }
        }
    }

    fn render_item(&mut self, view: &ViewInfo, _list: &str, key: &str) -> El {
        let Some((thread, rest)) = key.split_once('|') else {
            return div();
        };
        if rest.starts_with(unread::END) {
            return div().h(24.);
        }
        if rest.starts_with(unread::DIVIDER) {
            return div().w_full().flex_row().justify_center().px(24.).child(
                div().w_full().max_w(self.width.max_w()).min_w_0().py(4.).child(unread_divider()),
            );
        }
        if let Some(earlier) = remote::parse_earlier_key(rest) {
            return remote::earlier_row(earlier);
        }
        if let Some(row) = quiet::row(view.id, thread, rest) {
            return div()
                .w_full()
                .flex_row()
                .justify_center()
                .px(24.)
                .child(div().w_full().max_w(self.width.max_w()).min_w_0().child(row));
        }
        if let Some(header) = GroupHeader::parse(rest) {
            return div().w_full().flex_row().justify_center().px(24.).child(
                div()
                    .w_full()
                    .max_w(self.width.max_w())
                    .min_w_0()
                    .py(4.)
                    .child(tool_group(thread, header)),
            );
        }
        let Some(id) = rest.split(['@', '~', '#']).next().and_then(|s| s.parse::<u64>().ok())
        else {
            return div();
        };
        let Some(item) = host::thread_item(thread, id) else {
            return div();
        };
        let content = match item {
            Item::User(_) if is_auto_compact(thread, id) => auto_compact(thread, id),
            Item::User((text, attachments)) => {
                let unfolded = self.thread_ui.get(thread).is_some_and(|u| u.unfolded.contains(&id));
                user_message(
                    thread,
                    id,
                    text,
                    &attachments,
                    host::item_sender(thread, id).as_ref(),
                    unfolded,
                )
            }
            Item::Assistant((text, _)) => reply(thread, id, text),
            // Thinking that finished without any visible text is just noise.
            Item::Thinking((text, streaming, _)) if !streaming && text.trim().is_empty() => {
                return div();
            }
            Item::Thinking((text, streaming, expanded)) => {
                thinking(thread, id, text, streaming, expanded)
            }
            Item::Tool(tool) if tool.name == "AskUserQuestion" => self.question(thread, id, &tool),
            Item::Tool(_)
                if let Some(card) =
                    self.thread_caches.get(thread).and_then(|c| c.cards.get(id)) =>
            {
                preview_card::card(&format!("{thread}|{id}"), card)
            }
            Item::Tool(tool) => {
                let running =
                    host::thread(thread).is_some_and(|t| t.status == ThreadStatus::Running);
                tool_call(thread, id, &tool, running)
            }
            // An automatic compact's divider says how its turn went.
            Item::TurnEnd(_)
                if previous_item(thread, id).is_some_and(|prev| is_auto_compact(thread, prev)) =>
            {
                return div();
            }
            Item::TurnEnd(end) => turn_end(
                thread,
                id,
                &end,
                host::item_time(thread, id),
                host::item_forkable(thread, id),
            ),
            Item::Notice((text, false)) if is_divider(thread, id) => divider(&text),
            Item::Notice((text, error)) => {
                let failed = self.thread_ui.get(thread).and_then(|u| u.folder_errors.get(&id));
                notice(text, error, folder_gone_actions(thread, id, failed.map(String::as_str)))
            }
        };
        div()
            .w_full()
            .flex_row()
            .justify_center()
            .px(24.)
            .child(div().w_full().max_w(self.width.max_w()).min_w_0().py(4.).child(content))
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        if let Some(v) = view
            && v.surface == subthreads::SECTION
            && subthreads::is_touch(v.form_factor)
        {
            if let UiEvent::Action(a) = event
                && let Some(thread) = subthreads::phone_thread(v)
            {
                self.subthreads.handle_phone_action(v.id, &thread, &a);
            }
            return;
        }
        match event {
            UiEvent::Command(c) if c == "fork" => {
                if let Some(thread) = command_thread(view)
                    && hal_sdk::remote::supports(&thread, "fork")
                {
                    host::fork_thread(&thread);
                }
            }
            // Works while Claude is still at it: the turn under way stays
            // with the original.
            UiEvent::Command(c) if c == "fork-last-turn" => {
                let Some(thread) = command_thread(view) else { return };
                if !hal_sdk::remote::supports(&thread, "fork") {
                    return;
                }
                let last = host::thread_items(&thread).into_iter().rev().find(|k| {
                    // The cheap check first: it rules out all but messages
                    // and turns' ends without copying them.
                    host::item_forkable(&thread, k.id)
                        && matches!(host::thread_item(&thread, k.id), Some(Item::TurnEnd(_)))
                });
                match last {
                    Some(k) => fork_at(&thread, k.id),
                    None => host::log("fork-last-turn: no finished turn to fork from"),
                }
            }
            UiEvent::Command(c) if c == width::WIDER || c == width::NARROWER => {
                if let Some(next) = self.width.step(c == width::WIDER) {
                    self.set_width(next);
                }
            }
            UiEvent::Command(c) if c == quiet::THREAD => {
                if let Some(thread) = command_thread(view) {
                    self.toggle_quiet(&thread);
                }
            }
            UiEvent::Command(c) if c == "drawer" => {
                if let Some(thread) = command_thread(view) {
                    self.toggle_drawer(&thread);
                }
            }
            UiEvent::Command(c) if c == "interrupt" => {
                if let Some(thread) = command_thread(view)
                    && hal_sdk::remote::supports(&thread, "interrupt")
                    && host::thread(&thread).is_some_and(|t| t.status == ThreadStatus::Running)
                {
                    host::interrupt(&thread);
                }
            }
            UiEvent::Action(a) => {
                // A click on a question's option gives the card the keyboard
                // (the option takes the press, so the view wouldn't).
                if a.starts_with("opt:")
                    && let Some(view) = view
                {
                    host::focus_view_itself(view.id);
                }
                self.action(&a);
            }
            UiEvent::Timer(t) => {
                if let Some(input) = t.strip_prefix("focus:") {
                    host::focus_input(input);
                } else if self.subthreads.on_timer(&t) {
                    host::request_render();
                }
            }
            UiEvent::InputKey((input, key)) if input.id.is_empty() => {
                if let Some(v) = view
                    && let Some(thread) = view_thread(v)
                    && self.subthreads.handle_key(v, &thread, &input, &key)
                {
                    return;
                }
                self.question_key(view, &key);
            }
            // An "Other…" answer: Esc hands the keyboard back to the card.
            UiEvent::InputKey((input, key)) => {
                let Some((slot, _)) = parse_other_input(&input.id) else { return };
                if key == "escape" {
                    if let Some(view) = view {
                        host::focus_view_itself(view.id);
                    }
                } else {
                    self.other_changed(&input.id, &input.text);
                    self.submit_question(&slot);
                }
            }
            UiEvent::InputChanged(state) => self.other_changed(&state.id, &state.text),
            UiEvent::InputSubmit(state) => {
                if let Some((slot, _)) = parse_other_input(&state.id) {
                    self.other_changed(&state.id, &state.text);
                    self.submit_question(&slot);
                }
            }
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::MentionablesChanged => {
                self.mentions_rev += 1;
                host::request_render();
            }
            HostEvent::ViewsChanged => {
                self.focus_drawer_section();
                let views = host::views();
                let on_screen: BTreeSet<u64> = views.iter().map(|v| v.id).collect();
                self.views.retain(|id, _| on_screen.contains(id));
                // A visit ends as its view leaves the screen; back, it
                // renders again to start a new one.
                let back = self.left.iter().any(|id| on_screen.contains(id));
                self.left.retain(|id| !on_screen.contains(id));
                self.left.extend(self.visits.ended(|id| on_screen.contains(&id)));
                if back {
                    host::request_render();
                }
                self.list_marks.retain(&on_screen);
                self.subthreads.on_views_changed(&on_screen);
                self.note_views(&views);
                self.sync_keyboard();
                if self.thread_caches.len() > MAX_OFFSCREEN_CACHES {
                    self.evict_offscreen_caches_now(None);
                }
            }
            // A phone closed a Subthreads tab: stop watching its family.
            HostEvent::PhoneViewsChanged => {
                if self.subthreads.on_phone_views_changed() {
                    self.subscribe(None);
                }
                if self.thread_caches.len() > MAX_OFFSCREEN_CACHES {
                    self.evict_offscreen_caches_now(None);
                }
            }
            // Views with no thread of their own follow the active one.
            HostEvent::ActiveThreadChanged(_) => self.note_views(&host::views()),
            HostEvent::FocusChanged(_) | HostEvent::ThreadStatusChanged(_) => self.sync_keyboard(),
            HostEvent::ThreadInput(input) if input.question => {
                if input.pending {
                    self.take_keyboard(&input.thread, input.item);
                } else {
                    // Settled, here or elsewhere (`hal`, another window). The host
                    // also reports a question as not pending once it's more than 50
                    // items back, so check the item itself before dropping the draft.
                    let slot = format!("{}|{}", input.thread, input.item);
                    if !question_pending(&slot) {
                        self.drafts.remove(&slot);
                    }
                }
                self.sync_keyboard();
            }
            HostEvent::ThreadCreated(_) => {
                self.subthreads.on_thread_list_changed();
            }
            HostEvent::ThreadDeleted(thread) => {
                self.on_thread_deleted(&thread);
            }
            HostEvent::ThreadItemsChanged((thread, _)) => {
                self.earlier_page_came(&thread);
            }
            HostEvent::ListSeen(seen) => self.list_seen(&seen),
            // The window went to the background: what arrives now goes
            // unseen, and starts a new visit (its own divider).
            HostEvent::ChannelChanged(ch) if ch == WINDOW_CHANNEL => {
                let away = channels::published(WINDOW_CHANNEL, None)
                    .iter()
                    .any(|v| v.key == "active" && v.value == "0");
                if away {
                    for view in host::views() {
                        let Some(thread) = self.visits.get_mut(view.id).map(|v| v.thread.clone())
                        else {
                            continue;
                        };
                        let next =
                            host::thread_items_tail(&thread, 1).last().map_or(0, |k| k.id + 1);
                        self.visits.unseen(view.id, next);
                    }
                } else if self.visits.back() {
                    host::request_render();
                }
            }
            HostEvent::KeybindingsChanged => {
                self.keys = None;
                self.subthreads.on_keybindings_changed();
                self.load_keys();
                self.sync_keyboard();
                // The cards show their keys.
                self.keys_rev += 1;
                host::request_render();
            }
            _ => {}
        }
    }

    fn call(
        &mut self,
        method: &str,
        args: Vec<String>,
        _caller: &Caller,
    ) -> Result<String, String> {
        match method {
            "reveal" => self.reveal(&args),
            "preview-linked-image" => {
                let [source, offset, path] = args.as_slice() else {
                    return Err("Expected source and path.".into());
                };
                let Some((thread, item)) =
                    source.split_once('|').and_then(|(t, i)| Some((t, i.parse().ok()?)))
                else {
                    return Ok(String::new());
                };
                if images::is_image(path)
                    && let Ok(offset) = offset.parse()
                    && self.preview_images(thread, item, images::Target::Link(offset, path))
                {
                    Ok("shown".into())
                } else {
                    Ok(String::new())
                }
            }
            // `follow <thread>`: back to the transcript's end, following it
            // again (the composer calls it once it has sent a message). In
            // quiet mode, a view where the user reads further up stays there.
            "follow" => {
                let [thread] = args.as_slice() else {
                    return Err("Usage: follow <thread>".into());
                };
                let next = loaded_keys(thread).last().map_or(0, |k| k.id + 1);
                if self.sent(thread, next) {
                    host::scroll_to_child(&transcript_list(thread), u32::MAX);
                } else {
                    // For the pill that stands for the message.
                    host::request_render();
                }
                Ok(String::new())
            }
            // `worktree-default <new|main>`: whether a new thread starts in a
            // new git worktree or the main checkout (`hal.composer` pushes this
            // on first render and whenever the user changes it).
            "worktree-default" => {
                let [mode] = args.as_slice() else {
                    return Err("Usage: worktree-default <new|main>".into());
                };
                let next = match mode.as_str() {
                    "new" => true,
                    "main" => false,
                    _ => return Err(format!("Expected \"new\" or \"main\", got \"{mode}\".")),
                };
                let was = self.worktree_new();
                self.worktree_default = Some(next);
                if was != next {
                    host::request_render();
                }
                Ok(String::new())
            }
            // `drawer-open <thread> <section panel>`: open the thread's drawer at
            // a plugin's section (its "Show …" command).
            "drawer-open" => {
                let [thread, section] = args.as_slice() else {
                    return Err("Usage: drawer-open <thread> <section panel>".into());
                };
                self.drawers.insert(thread.clone(), section.clone());
                self.want_drawer_focus(thread);
                host::request_render();
                Ok(String::new())
            }
            _ => Err(format!("The conversation has no method \"{method}\".")),
        }
    }
}

impl Conversation {
    /// `conversation` with `thread`'s drawer docked beside it, when it's
    /// open and the view is wide enough; else the header hangs it from its
    /// button. The header of the same pane asks which, so it draws again
    /// when that changes.
    fn with_drawer(&mut self, view: &ViewInfo, thread: &str, conversation: El) -> El {
        let docked = view.width >= drawer::DOCK_MIN_W;
        if view.width > 0.
            && self.docked.insert(dock_key(view, thread), docked) != Some(docked)
            && self.drawers.contains_key(thread)
        {
            host::request_render();
        }
        // The tiling layout mounts island panes with
        // `{"chrome":"islands"}`: no line under their header to meet.
        let island = prop(view, "chrome").as_deref() == Some("islands");
        match self.drawers.get(thread) {
            Some(picked) if docked => div()
                .size_full()
                .flex_row()
                .child(div().flex_1().min_w_0().h_full().child(conversation))
                .child(drawer::docked(thread, picked, island)),
            _ => conversation,
        }
    }

    fn worktree_new(&self) -> bool {
        self.worktree_default.unwrap_or(true)
    }

    fn ensure_worktree_synced(&mut self) {
        if !self.worktree_synced {
            self.worktree_synced = true;
            if self.worktree_default.is_none() {
                host::call_plugin("hal.composer", "sync-worktree", &[]);
            }
        }
    }

    /// Note the threads our views on screen show (`on_screen`). Called when
    /// that can change: views come and go, or the active thread changes (a
    /// view with no thread of its own shows it, `view_thread`).
    fn note_views(&mut self, views: &[ViewEntry]) {
        self.on_screen =
            views.iter().filter(|v| v.plugin == ID).cloned().filter_map(entry_thread).collect();
    }

    /// Say what our views draw from (`interests`), so a conversation doesn't
    /// render again when another thread streams. On every render: it costs
    /// nothing when it's the same, and a view that now shows another thread
    /// says so as it renders. `shown` is the thread of the view rendering.
    fn subscribe(&self, shown: Option<&str>) {
        // The threads our views show: this one (a view that just mounted
        // isn't in `on_screen` yet), the others on screen, and those that
        // drew since the last frame.
        let shows: BTreeSet<String> = self
            .on_screen
            .iter()
            .chain(self.views.values())
            .cloned()
            .chain(shown.map(str::to_owned))
            .collect();
        // Threads with half-answered questions plus each mounted header,
        // summary, or Subthreads drawer view's own family (self + parent +
        // descendants/siblings). Thread-list changes (create, archive, delete)
        // arrive with `thread = None`, which `Interest::threads` still covers,
        // so unrelated working threads never wake this plugin.
        let thread_scope: BTreeSet<String> = shows
            .iter()
            .cloned()
            .chain(self.drafts.keys().filter_map(|slot| slot_thread(slot)).map(str::to_owned))
            .chain(self.subthreads.tracked_threads().cloned())
            .collect();
        let has_remote = shows.iter().any(|t| hal_sdk::is_remote(t));
        let mut list = vec![
            // Their title, status, place and family (header, subthreads pill &
            // drawer, place line, Session section), plus questions.
            Interest::threads(Topic::Threads, thread_scope),
            // Their transcripts.
            Interest::threads(Topic::ThreadItems, shows),
            // Which view has the keyboard (questions), and the drawer's section.
            Interest::all(Topic::Views),
            // The keys question cards and the drawer's button show.
            Interest::all(Topic::Keybindings),
            // The drawer's sections, and plugins' names in `hal call` rows.
            Interest::all(Topic::Plugins),
            // What plugins offer to mention, for the chips in sent messages.
            Interest::all(Topic::Mentionables),
            // The Session section's model.
            Interest::all(Topic::Models),
            // Paired computers' state and names (header badge, offline/sync
            // banners), secrets agents asked for (cards above the composer),
            // and the window going to the background (unread visits).
            // Also the threads plugins limit their drawer sections to.
            Interest::channels([
                hal_sdk::remote::SERVERS_CHANNEL,
                secret::CHANNEL,
                WINDOW_CHANNEL,
                channels::PANEL_THREADS,
            ]),
        ];
        if has_remote {
            // `remote_computers()` (for the `unknown` / "Not recognised" flag),
            // and the drawer's sections from that computer's catalog
            // (`computer-panels`).
            list.push(Interest::all(Topic::Settings));
            list.push(Interest::all(Topic::Catalog));
        }
        interests::subscribe(&list);
    }
}

/// What a header view draws from: its own thread, its parent (if live), and
/// (when narrow) its live subthreads, without watching `Topic::ThreadItems` or
/// unrelated threads.
fn subscribe_header_view(view: &ViewInfo, thread: Option<&str>, ids: &BTreeSet<String>) {
    let is_remote = thread.is_some_and(hal_sdk::is_remote);
    let mut list = vec![
        Interest::threads(Topic::Threads, ids.iter()),
        Interest::all(Topic::Views),
        Interest::all(Topic::Keybindings),
        Interest::all(Topic::Plugins),
        Interest::channels([hal_sdk::remote::SERVERS_CHANNEL, channels::PANEL_THREADS]),
    ];
    if is_remote {
        // The computer's state, and its drawer sections (`computer-panels`).
        list.push(Interest::all(Topic::Settings));
        list.push(Interest::all(Topic::Catalog));
    }
    interests::subscribe_view(view.id, &list);
}

/// What the drawer's Session section draws from: its own thread, models,
/// plugins (for the cost extension point), paired computer state, and (for
/// remote threads) that computer's catalog. It does not read transcripts,
/// views, keybindings, or mentionables.
fn subscribe_session_view(view: &ViewInfo, thread: Option<&str>) {
    let is_remote = thread.is_some_and(hal_sdk::is_remote);
    let own: Vec<&str> = thread.into_iter().collect();
    let mut list = vec![
        Interest::threads(Topic::Threads, own),
        Interest::all(Topic::Models),
        Interest::all(Topic::Plugins),
        Interest::channels([hal_sdk::remote::SERVERS_CHANNEL]),
    ];
    if is_remote {
        list.push(Interest::all(Topic::Catalog));
    }
    interests::subscribe_view(view.id, &list);
}

/// What one conversation or transcript view draws from: its own thread, not
/// every one on screen, so it doesn't render again while another conversation
/// streams. Does not read `Topic::Models`.
fn subscribe_view(view: &ViewInfo, thread: Option<&str>) {
    let is_remote = thread.is_some_and(hal_sdk::is_remote);
    let own: Vec<&str> = thread.into_iter().collect();
    let mut list = vec![
        Interest::threads(Topic::Threads, own.iter().copied()),
        Interest::threads(Topic::ThreadItems, own),
        Interest::all(Topic::Views),
        Interest::all(Topic::Keybindings),
        Interest::all(Topic::Plugins),
        Interest::all(Topic::Mentionables),
        Interest::channels([hal_sdk::remote::SERVERS_CHANNEL, channels::PANEL_THREADS]),
    ];
    if is_remote {
        // The computer's state, and its drawer sections (`computer-panels`).
        list.push(Interest::all(Topic::Settings));
        list.push(Interest::all(Topic::Catalog));
    }
    interests::subscribe_view(view.id, &list);
}

/// The thread a view of ours on screen shows (as `view_thread`).
fn entry_thread(v: ViewEntry) -> Option<String> {
    let info = ViewInfo {
        id: v.id,
        surface: v.surface,
        props: v.props,
        reference: v.reference,
        width: 0.,
        height: 0.,
        form_factor: FormFactor::Desktop,
        project: None,
        thread: None,
    };
    view_thread(&info)
}

/// What an item is to `groups`: thinking sits inside a group, a tool call
/// is in one (a question card is a card, not a call), and the rest ends one.
fn item_kind(item: &Item) -> Kind {
    match item {
        Item::Tool(t) if t.name == "AskUserQuestion" => Kind::Other,
        Item::Tool(t) => Kind::Call(match (&t.output, t.permission) {
            (_, PermissionState::Pending) => groups::Call::Pending,
            (_, PermissionState::Denied) => groups::Call::Failed,
            (Some(output), _) if output.is_error => groups::Call::Failed,
            (Some(_), _) => groups::Call::Ok,
            (None, _) => groups::Call::Running,
        }),
        Item::Thinking(_) => Kind::Quiet,
        Item::Assistant((text, _)) if text.trim().is_empty() => Kind::Quiet,
        _ => Kind::Other,
    }
}

/// What `item` (`id` in `thread`) is as a landmark on the transcript's
/// scrollbar, if anything: your prompts, failures, what waits on you and
/// dividers. Another thread's or a plugin's message is none. A message's
/// `sender` and whether it's an `auto_compact` come from the caller, which
/// read them already.
fn landmark_of(
    thread: &str,
    id: u64,
    item: &Item,
    sender: Option<&MessageSender>,
    auto_compact: bool,
) -> Option<landmarks::Landmark> {
    use landmarks::{Landmark, What, snippet};
    let mark = |what, title: &str, detail: &str, at| Landmark {
        what,
        title: title.to_owned(),
        detail: snippet(detail),
        at,
    };
    Some(match item {
        Item::User(_) if auto_compact => mark(What::Divider, "Compacted", "", None),
        Item::User((text, _)) => {
            if sender.is_some_and(|s| !s.is_user()) {
                return None;
            }
            mark(What::Prompt, "You", text, host::item_time(thread, id))
        }
        Item::Tool(t) if t.permission == PermissionState::Pending => {
            let title = if t.name == "AskUserQuestion" {
                "Question for you".to_owned()
            } else {
                format!("Waiting on you · {}", t.name)
            };
            mark(What::Waiting, &title, &t.summary, None)
        }
        Item::Tool(t) if t.permission == PermissionState::Denied => {
            mark(What::Failed, &format!("Denied · {}", t.name), &t.summary, None)
        }
        Item::Tool(t) if t.output.as_ref().is_some_and(|o| o.is_error) => {
            mark(What::Failed, &format!("Failed · {}", t.name), &t.summary, None)
        }
        // An automatic compact's turn shows as its divider.
        Item::TurnEnd(end)
            if end.is_error
                && end.subtype != "error_during_execution"
                && !previous_item(thread, id).is_some_and(|prev| is_auto_compact(thread, prev)) =>
        {
            let detail = end.message.as_deref().unwrap_or(&end.subtype);
            mark(What::Failed, "Turn failed", detail, host::item_time(thread, id))
        }
        Item::Notice((text, true)) => mark(What::Failed, "Error", text, None),
        Item::Notice((text, false)) if is_divider(thread, id) => {
            mark(What::Divider, &snippet(text), "", None)
        }
        _ => return None,
    })
}

/// The visible summary travels in the row key. Drawing a live group needs
/// only the last call's label, even when earlier calls had large outputs.
#[derive(Clone, Copy)]
struct GroupHeader<'a> {
    first: u64,
    last: u64,
    count: usize,
    updates: usize,
    status: &'a str,
    folded: bool,
}

impl<'a> GroupHeader<'a> {
    fn parse(key: &'a str) -> Option<Self> {
        let mut fields = key.strip_prefix("g:")?.split(':');
        Some(Self {
            first: fields.next()?.parse().ok()?,
            last: fields.next()?.parse().ok()?,
            count: fields.next()?.parse().ok()?,
            updates: fields.next()?.parse().ok()?,
            status: fields.next()?,
            folded: fields.next()? == "f",
        })
    }
}

fn group_key(
    thread: &str,
    items: &[ItemKey],
    group: &groups::Group,
    folded: bool,
    running: bool,
    width: width::Width,
) -> String {
    let first = items[group.items.start].id;
    let last = &items[group.last_call];
    let (count, updates) = (group.count, group.updates);
    let status = match group.status {
        Call::Ok => "ok",
        Call::Failed => "failed",
        Call::Pending => "pending",
        Call::Running if running => "running",
        Call::Running => "incomplete",
    };
    let state = if folded { "f" } else { "o" };
    let mut key =
        format!("{thread}|g:{first}:{}:{count}:{updates}:{status}:{state}:{}", last.id, last.rev);
    // A field `GroupHeader::parse` doesn't read: a new width draws it again.
    let tag = width.key_tag();
    if !tag.is_empty() {
        write!(key, ":{tag}").ok();
    }
    key
}

/// What's kept of the conversation's state (over a reload, and in the
/// session store): half-written answers included, another computer's too.
fn saved(conversation: &Conversation) -> String {
    hal_sdk::json::Persist::to_json(conversation).to_string()
}

/// The thread of a "<thread>|<item>" slot.
fn slot_thread(slot: &str) -> Option<&str> {
    slot.rsplit_once('|').map(|(thread, _)| thread)
}

/// Whether a half-written answer in `slot` is kept at load: its question
/// still waits, or it's another computer's and its item isn't known yet.
fn keep_on_load(slot: &str) -> bool {
    match slot.rsplit_once('|') {
        Some((thread, item)) if hal_sdk::is_remote(thread) => {
            let known = item.parse().ok().and_then(|item| host::thread_item(thread, item));
            known.is_none() || question_pending(slot)
        }
        _ => question_pending(slot),
    }
}

/// Whether the question card at "<thread>|<item>" still waits for an answer:
/// its draft is worth keeping.
fn question_pending(slot: &str) -> bool {
    let Some((thread, item)) = slot.rsplit_once('|') else { return false };
    let Ok(item) = item.parse() else { return false };
    matches!(
        host::thread_item(thread, item),
        Some(Item::Tool(tool)) if tool.permission == PermissionState::Pending
    )
}

// ---- Transcript ------------------------------------------------------------------

impl ThreadCache {
    /// What else an item's row depends on, what it is to `groups`, and
    /// whether the unread pill counts it (a reply, or a message from
    /// another thread or session).
    #[cfg_attr(
        dylint_lib = "hal_lints",
        expect(
            hash_twice,
            reason = "fast-path get avoids entry overhead on warm cache hits; insert only runs on miss"
        )
    )]
    fn item_info(&mut self, thread: &str, key: &ItemKey) -> Info {
        if let Some(&(rev, info)) = self.live.get(&key.id)
            && rev == key.rev
        {
            return info;
        }
        let item = host::thread_item(thread, key.id);
        // A message's sender, and whether it's an automatic compact: read
        // once, for its row and its landmark.
        let (sender, auto_compact) = match &item {
            Some(Item::User(_)) => {
                let sender = host::item_sender(thread, key.id);
                let auto = compacts_on_its_own(thread, key.id, sender.as_ref());
                (sender, auto)
            }
            _ => (None, false),
        };
        let follows = match &item {
            Some(Item::Tool(t))
                if t.name == "AskUserQuestion" && t.permission == PermissionState::Pending =>
            {
                Follows::Keyboard
            }
            // A tool call without output spins while the thread runs and
            // goes quiet when it stops, without its own revision changing.
            Some(Item::Tool(t))
                if t.output.is_none() && t.permission != PermissionState::Denied =>
            {
                Follows::Running
            }
            Some(Item::User(_)) if auto_compact => Follows::Next,
            Some(Item::User((text, _))) if mentions_plugins(text) => Follows::Mentions,
            _ => Follows::Nothing,
        };
        // A preview card stands on its own, out of any group of calls.
        let kind = if self.cards.note(thread, key.id, item.as_ref()) {
            Kind::Other
        } else {
            item.as_ref().map_or(Kind::Other, item_kind)
        };
        self.images.note(thread, key.id, item.as_ref());
        let landmark = item
            .as_ref()
            .and_then(|item| landmark_of(thread, key.id, item, sender.as_ref(), auto_compact));
        match landmark {
            Some(landmark) => self.landmarks.insert(key.id, landmark),
            None => self.landmarks.remove(&key.id),
        };
        let counts = match &item {
            Some(Item::Assistant(_)) => true,
            Some(Item::User(_)) => !auto_compact && sender.as_ref().is_some_and(incoming),
            _ => false,
        };
        let part = match &item {
            Some(Item::User(_)) if !auto_compact => {
                // Only another thread's message needs the thread's parent.
                let parent = || host::thread(thread).and_then(|t| t.parent);
                match sender.as_ref().filter(|s| s.reference.starts_with("thread:")) {
                    Some(sender) if reports(parent().as_ref(), sender) => quiet::Part::Incoming,
                    _ => quiet::Part::Message,
                }
            }
            Some(Item::TurnEnd(_)) => quiet::Part::End,
            Some(Item::Notice((_, true))) => quiet::Part::Error,
            Some(Item::Assistant(_) | Item::Thinking(_) | Item::Tool(_)) => quiet::Part::Work,
            _ => quiet::Part::Other,
        };
        let asks = matches!(&item, Some(Item::Assistant((text, _))) if quiet::asks(text));
        let said = match &item {
            Some(Item::Assistant((text, _))) if text.trim().is_empty() => quiet::Said::Nothing,
            Some(Item::Assistant((text, _))) if quiet::short_update(text) => quiet::Said::Briefly,
            Some(Item::Assistant(_)) => quiet::Said::More,
            _ => quiet::Said::Nothing,
        };
        let answered = matches!(
            &item,
            Some(Item::Tool(t)) if t.name == "AskUserQuestion" && t.answers.is_some()
        );
        let info = Info { follows, kind, counts, part, asks, said, answered };
        self.live.insert(key.id, (key.rev, info));
        info
    }

    /// The transcript's rows and per-item info, computed in one pass over
    /// `items` without allocating string keys. `fold_updates`: short updates
    /// fold with the calls after them (`quiet::fold_updates`).
    fn rows_with_info(
        &mut self,
        thread: &str,
        items: &[ItemKey],
        folded_groups: Option<&HashMap<u64, bool>>,
        fold_updates: bool,
    ) -> (Vec<Row>, Vec<Info>) {
        let mut infos = Vec::with_capacity(items.len());
        let mut kinds = Vec::with_capacity(items.len());
        for key in items {
            let info = self.item_info(thread, key);
            kinds.push(info.kind);
            infos.push(info);
        }
        if fold_updates {
            let turns = quiet::turns(infos.iter().map(|i| i.part));
            quiet::fold_updates(&mut kinds, |ix| infos[ix].said, &turns);
        }
        let groups = groups::find(&kinds);
        // The user's choice is kept under the group's first item. A group
        // that grew at its start since (a short update joined it, or the group
        // before it) keeps the choice made for what it was.
        let chosen = folded_groups.filter(|map| !map.is_empty());
        let rows = groups::rows(items.len(), &groups, &|group, foldable| {
            let choice =
                chosen.and_then(|map| group.items.clone().find_map(|ix| map.get(&items[ix].id)));
            choice.copied().unwrap_or(foldable)
        });
        (rows, infos)
    }

    /// The thread's turns, for quiet mode.
    fn turns(&self, items: &[ItemKey], infos: &[Info]) -> Vec<quiet::Turn> {
        let turn = |range: std::ops::Range<usize>| {
            let infos = &infos[range.clone()];
            let item = |at: Option<usize>| at.map(|at| range.start + at);
            let last = |part| item(infos.iter().rposition(|i| i.part == part));
            // An error after a turn's end says nothing about the turn.
            let end = last(quiet::Part::End).or_else(|| last(quiet::Part::Error));
            // It's over at its end, or at an error the agent didn't work on after.
            let done = last(quiet::Part::End).is_some()
                || last(quiet::Part::Error) > last(quiet::Part::Work);
            let reply = |i: &Info| i.counts && i.part == quiet::Part::Work;
            let message =
                |i: &&Info| matches!(i.part, quiet::Part::Message | quiet::Part::Incoming);
            quiet::Turn {
                prompt: item(infos.iter().position(|i| message(&i))),
                // A message the user sends while a report is worked on makes
                // the turn theirs, and so do their answers to a question in
                // it: what the agent does next is its reply to them.
                own: infos.iter().any(|i| i.part == quiet::Part::Message || i.answered)
                    || !infos.iter().any(|i| i.part == quiet::Part::Incoming),
                running: !done,
                calls: infos.iter().filter(|i| matches!(i.kind, Kind::Call(_))).count(),
                failed: end
                    .and_then(|ix| self.landmarks.get(&items[ix].id))
                    .is_some_and(|l| l.what == landmarks::What::Failed),
                waiting: infos
                    .iter()
                    .any(|i| i.follows == Follows::Keyboard || i.kind == Kind::Call(Call::Pending)),
                // Not while it's written.
                reply: item(infos.iter().rposition(reply)).filter(|_| done),
                new: false,
                items: range,
            }
        };
        quiet::turns(infos.iter().map(|i| i.part)).into_iter().map(turn).collect()
    }
}

impl Conversation {
    fn cache_mut(&mut self, thread: &str) -> &mut ThreadCache {
        self.cache_clock += 1;
        let clock = self.cache_clock;
        let cache = self.thread_caches.entry(thread.to_owned()).or_default();
        cache.last_used = clock;
        cache
    }

    /// Evict oldest off-screen caches only when a brand-new thread is about to
    /// be cached and the cache is at or above [`MAX_OFFSCREEN_CACHES`], so
    /// already-cached streaming threads never call `host::views()`/`offscreen()`.
    fn ensure_cache_budget(&mut self, thread: &str) {
        if !self.thread_caches.contains_key(thread)
            && self.thread_caches.len() >= MAX_OFFSCREEN_CACHES
        {
            self.evict_offscreen_caches_now(Some(thread));
        }
    }

    fn on_thread_deleted(&mut self, thread: &str) {
        self.thread_caches.remove(thread);
        self.thread_ui.remove(thread);
        self.docked.retain(|k, _| k.rsplit_once('|').is_none_or(|(_, t)| t != thread));
        self.drafts.retain(|slot, _| slot_thread(slot) != Some(thread));
        self.lowest_seen.remove(thread);
        self.loading_earlier.remove(thread);
        self.subthreads.on_thread_deleted(thread);
        self.quiet.forget(thread);
    }

    fn active_cache_threads(&self, current: Option<&str>) -> HashSet<String> {
        let mut active: HashSet<String> = self
            .on_screen
            .iter()
            .chain(self.views.values())
            .cloned()
            .chain(current.map(str::to_owned))
            .collect();
        for v in host::views().into_iter().chain(host::phone_views()) {
            if let Some(t) = explicit_thread(&v.reference, &v.props) {
                active.insert(t);
            }
        }
        for reference in host::offscreen() {
            if let Some(t) =
                Ref::parse(&reference).and_then(|r| r.id_of(Ref::THREAD).map(str::to_owned))
            {
                active.insert(t);
            }
        }
        active
    }

    fn evict_offscreen_caches_now(&mut self, current: Option<&str>) {
        if self.thread_caches.len() <= MAX_OFFSCREEN_CACHES {
            return;
        }
        let protected = self.active_cache_threads(current);
        self.evict_offscreen_caches(&protected);
    }

    /// Cap off-screen [`ThreadCache`]s at [`MAX_OFFSCREEN_CACHES`], keeping
    /// every thread in `protected` plus the most recently used off-screen
    /// threads. Persisted UI state (`drawers`, `docked`, `drafts`) is untouched.
    fn evict_offscreen_caches(&mut self, protected: &HashSet<String>) {
        let offscreen_count =
            self.thread_caches.keys().filter(|t| !protected.contains(t.as_str())).count();
        if offscreen_count <= MAX_OFFSCREEN_CACHES {
            return;
        }
        let mut candidates: Vec<(u64, String)> = self
            .thread_caches
            .iter()
            .filter(|(t, _)| !protected.contains(t.as_str()))
            .map(|(t, c)| (c.last_used, t.clone()))
            .collect();
        candidates.sort_by_key(|(used, _)| *used);
        let drop_count = candidates.len() - MAX_OFFSCREEN_CACHES;
        for (_, thread) in candidates.into_iter().take(drop_count) {
            self.thread_caches.remove(&thread);
        }
    }

    /// Ask for a page of earlier items of remote `thread` when the lowest
    /// row on screen (`key`, after `<thread>|`) is near the top of what's
    /// held, more can load, and no page is on its way.
    fn load_earlier_if_near_top(&mut self, thread: &str, key: &str) {
        let ready = hal_sdk::remote::supports(thread, "load-earlier")
            && host::remote_transcript(thread)
                .is_some_and(|ts| remote::can_load_earlier(&ts, host::thread_presence(thread)));
        if !ready {
            return;
        }
        let items = host::thread_items(thread);
        let (rows, infos) = self.rows_with_info(thread, &items);
        // As they show: in quiet mode a few lines stand for many rows.
        let rows = self.quiet_rows(None, thread, &items, rows, &infos, None);
        if remote::near_top(key, &rows, &items) {
            self.loading_earlier.insert(thread.to_owned());
            host::load_earlier(thread);
        }
    }

    /// A remote transcript changed. Once a page of earlier items asked for
    /// is in, look again: pages keep coming while the lowest row on screen
    /// is still near the top (a short transcript, or a quick scroll).
    fn earlier_page_came(&mut self, thread: &str) {
        let Some(asked) = self.loading_earlier.take(thread) else { return };
        if host::remote_transcript(thread).is_some_and(|ts| ts.loading_earlier) {
            self.loading_earlier.insert(asked);
            return;
        }
        if let Some(key) = self.lowest_seen.get(thread).cloned() {
            self.load_earlier_if_near_top(thread, &key);
        }
    }

    /// In a remote transcript, remember the lowest row on screen and load
    /// earlier items if it's near the top. Whether it was one.
    fn note_lowest_seen(&mut self, seen: &ListSeenEvent) -> bool {
        let Some(thread) = self.visits.get_mut(seen.view).map(|v| v.thread.clone()) else {
            return false;
        };
        if !hal_sdk::is_remote(&thread) {
            return false;
        }
        if seen.list != transcript_list(&thread) {
            return true;
        }
        let Some(key) = seen.key.strip_prefix(thread.as_str()).and_then(|s| s.strip_prefix('|'))
        else {
            return true;
        };
        self.lowest_seen.insert(thread.clone(), key.to_owned());
        if let Some(visit) = self.visits.get_mut(seen.view) {
            visit.note_end(key.split('@').next() == Some(unread::END));
            if visit.reached_end() {
                host::request_render();
            }
        }
        // Only once the user scrolls: opening a long thread to read its end
        // doesn't fetch what's above.
        if seen.scrolled {
            self.load_earlier_if_near_top(&thread, key);
        }
        true
    }

    /// The host says which row is the lowest on screen in a transcript:
    /// mark what's above it read, unless the visit still holds.
    fn list_seen(&mut self, seen: &ListSeenEvent) {
        // A paired computer's thread is read as it comes (see
        // `transcript`): what's on screen only says when to load earlier.
        if self.note_lowest_seen(seen) {
            return;
        }
        let pill_went = self.list_seen_with(
            seen,
            host::thread_items,
            |thread| host::thread_items_tail(thread, 1),
            |thread| host::thread(thread).map_or(u64::MAX, |t| t.unread_from),
            |thread, id| {
                matches!(host::thread_item(thread, id), Some(Item::User(_)))
                    && typed_by_user(host::item_sender(thread, id).as_ref())
            },
            host::mark_read,
        );
        if pill_went {
            host::request_render();
        }
    }

    /// The user sent a message in `thread`, whose next item id was `next`.
    /// Whether its views go to the end, to the message: in quiet mode, one
    /// where the user reads further up stays as it is. Neither folds what
    /// the user answered.
    fn sent(&mut self, thread: &str, next: u64) -> bool {
        let quiet = self.quiet.is_on(thread);
        let mut to_end = true;
        for visit in self.visits.of(thread) {
            if quiet && visit.stay_if_reading(next) {
                to_end = false;
            } else {
                visit.sent(next);
            }
        }
        to_end
    }

    /// Core of [`Self::list_seen`] with injectable host reads/writes for unit
    /// testing. Fast-paths `end@{id}` and `DIVIDER` keys, and an item read
    /// already on a visit that doesn't hold, so they skip fetching full
    /// `thread_items` and rebuilding `rows`. Whether the pill of a
    /// message sent from further up went ([`unread::Visit::reached_end`]),
    /// for a render.
    fn list_seen_with(
        &mut self,
        seen: &ListSeenEvent,
        mut fetch_items: impl FnMut(&str) -> Vec<ItemKey>,
        mut fetch_tail: impl FnMut(&str) -> Vec<ItemKey>,
        mut fetch_unread_from: impl FnMut(&str) -> u64,
        mut is_user_reply: impl FnMut(&str, u64) -> bool,
        mut mark_read: impl FnMut(&str, u64),
    ) -> bool {
        let Some((thread, divider, held, since)) =
            self.visits.get_mut(seen.view).map(|v| (v.thread.clone(), v.divider, v.held, v.since))
        else {
            return false;
        };
        let Some(key) = seen.key.strip_prefix(thread.as_str()).and_then(|s| s.strip_prefix('|'))
        else {
            return false;
        };
        // Still growing: what's on screen says nothing about older items.
        if seen.list != transcript_list(&thread)
            || self.thread_caches.get(&thread).is_some_and(|c| c.growing.is_some())
        {
            return false;
        }
        let mut loaded_items: Option<Vec<ItemKey>> = None;
        let unread_from = fetch_unread_from(&thread);
        // An item read already has nothing to mark. A reply being written
        // is the lowest row in view for someone reading further up in it,
        // and its key changes with every batch of text.
        let read = unread::item_row(key).filter(|&id| !held && id < unread_from);
        let through = match unread::read_through_fast(key, divider) {
            unread::FastReadThrough::Resolved(fast) => fast,
            unread::FastReadThrough::NeedsRows if read.is_some() => read,
            unread::FastReadThrough::NeedsRows => {
                let items = fetch_items(&thread);
                let rows = self.rows(&thread, &items);
                let through = unread::read_through(key, &rows, &items, divider);
                loaded_items = Some(items);
                through
            }
        };
        let at_end = key.split('@').next() == Some(unread::END);
        // A message of the user's own sent during the visit (here or on
        // their phone): only looked for while it holds.
        let replied = held && {
            let has_since = match &loaded_items {
                Some(items) => items.last().is_some_and(|k| k.id >= since),
                None => fetch_tail(&thread).last().is_some_and(|k| k.id >= since),
            };
            if has_since {
                let items = loaded_items.get_or_insert_with(|| fetch_items(&thread));
                let first = items.partition_point(|k| k.id < since);
                items[first..].iter().rev().any(|k| is_user_reply(&thread, k.id))
            } else {
                false
            }
        };
        let Some(visit) = self.visits.get_mut(seen.view) else { return false };
        if let Some(item) = visit.seen(through, seen.scrolled, at_end, replied)
            && item.checked_add(1).is_some_and(|next| next > unread_from)
        {
            mark_read(&thread, item);
        }
        visit.reached_end()
    }

    fn transcript(&mut self, view: u64, thread: &str) -> El {
        self.ensure_cache_budget(thread);
        let is_remote = hal_sdk::is_remote(thread);
        let items = if is_remote {
            host::thread_items(thread)
        } else {
            match host::thread_items_of(thread, &ALL_KINDS, &[]) {
                Some(items) => items,
                // Its history is still loading: the newest items held.
                None => return self.loading_transcript(thread),
            }
        };
        // A view showing a paired computer's thread, or one with no items
        // yet, has nothing unread: rows that come while it shows them are
        // read as they come (the user's first message among them).
        if is_remote || items.is_empty() {
            self.visits.visit(view, thread, u64::MAX, 0, false);
        }
        if is_remote {
            let presence = host::thread_presence(thread);
            let server = hal_sdk::remote::server_of(thread);
            let unknown = server.as_ref().is_some_and(|s| hal_sdk::remote::is_unknown(&s.id));
            let ts = host::remote_transcript(thread);
            let server_name = remote::server_name(thread);
            if items.is_empty() {
                return remote::empty_state(
                    &server_name,
                    presence,
                    server.as_ref(),
                    unknown,
                    ts.as_ref(),
                );
            }
            let banner = remote::classify_banner(presence, server.as_ref(), unknown, ts.as_ref());
            let running = host::thread(thread).is_some_and(|t| t.status == ThreadStatus::Running);
            let (rows, infos) = self.rows_with_info(thread, &items);
            let mut keys: Vec<String> = Vec::with_capacity(rows.len() + 2);
            keys.extend(remote::earlier_row_key(thread, ts.as_ref(), presence));
            // Turns count from the thread's start, which may not be here yet.
            let from_start = ts.as_ref().is_none_or(|ts| ts.earlier == 0);
            let loading_earlier = ts.as_ref().is_some_and(|ts| ts.loading_earlier);
            let mut rows = self.quiet_rows(Some(view), thread, &items, rows, &infos, None);
            for row in &mut rows {
                if let Row::Earlier { turns, .. } = row
                    && !from_start
                {
                    // There are more than the ones held.
                    *turns = None;
                }
            }
            let first_row = keys.len();
            let sent = self.visits.get_mut(view).and_then(|visit| visit.stayed());
            let sent = sent.map(|next| sent_pill(view, &items, next, running));
            self.set_marks(view, thread, &items, &rows, first_row, from_start, None);
            self.fill_and_scroll(view, thread, &items, &rows, first_row, None);
            keys.extend(self.row_keys_with_info(thread, &items, &rows, &infos, running));
            keys.push(format!("{thread}|end"));
            let max_w = self.width.max_w();
            return div()
                .size_full()
                .flex_col()
                .when_some(banner, |d, kind| {
                    d.child(remote::status_banner(&server_name, &kind, max_w))
                })
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .relative()
                        // Says what's on screen, for loading earlier items.
                        .child(list(transcript_list(thread), keys, true).report_seen())
                        .when(loading_earlier, |d| d.child(remote::loading_earlier()))
                        .when_some(sent, El::child),
                );
        }
        if items.is_empty() {
            let info = host::thread(thread);
            // Its first message waits for the thread's worktree (and the
            // title that names it): show it as sent; it joins the transcript
            // once the turn starts. The composer leaves it out of its queue.
            // (As the composer's `is_starting`.)
            let starting = info
                .as_ref()
                .filter(|i| i.session_id.is_none() && i.status != ThreadStatus::Running);
            // One that may have been delivered waits on the user, in the
            // composer's queue instead.
            if let Some(first) = starting
                .and_then(|i| i.outbox.first())
                .filter(|o| !host::outgoing_unconfirmed(thread, o.id))
            {
                let sender = host::outgoing_sender(thread, first.id);
                // Not an item yet: no id for its links to look up, nor to fold it by.
                let message =
                    user_message(thread, u64::MAX, first.text.clone(), &[], sender.as_ref(), true);
                return div().size_full().flex_row().justify_center().px(24.).child(
                    div().w_full().max_w(self.width.max_w()).min_w_0().py(4.).child(message),
                );
            }
            // Its first message may have been delivered: no greeting with
            // project and worktree menus that no longer apply, but where
            // the message waits.
            if info
                .as_ref()
                .is_some_and(|i| i.outbox.iter().any(|o| host::outgoing_unconfirmed(thread, o.id)))
            {
                return first_message_unconfirmed();
            }
            return empty_state(info.as_ref(), self.worktree_new());
        }
        let start = self.shown_from(thread, &items);
        if start > 0 {
            return self.growing_transcript(thread, &items[start..]);
        }
        let info = host::thread(thread);
        let running = info.as_ref().is_some_and(|t| t.status == ThreadStatus::Running);
        let unread_from = info.as_ref().map_or(u64::MAX, |t| t.unread_from);
        let (rows, infos) = self.rows_with_info(thread, &items);
        // Only the unread items are looked at: usually a few.
        let new = unread::count(&items, |ix| infos[ix].counts, unread_from);
        // Messages that came while the window was in the background start a
        // new visit; the rows the user had in view stay put otherwise.
        let came_away = self.visits.away(view).is_some_and(|since| {
            let since = since.max(unread_from);
            unread::count(&items, |ix| infos[ix].counts, since) > 0
        });
        // A new visit's divider skips the turn's end of a reply already read.
        let from = if new > 0 && self.visits.starts(view, thread, came_away) {
            let turn_end = |ix: usize| {
                matches!(host::thread_item(thread, items[ix].id), Some(Item::TurnEnd(_)))
            };
            unread::divider_from(&items, turn_end, unread_from)
        } else {
            unread_from
        };
        self.visits.visit(view, thread, from, new, came_away);
        let first_unread = items.partition_point(|k| k.id < unread_from);
        let unread = (first_unread..items.len()).find(|&ix| infos[ix].counts);
        let unread = unread.map(|ix| items[ix].id);
        let rows = self.quiet_rows(Some(view), thread, &items, rows, &infos, unread);
        let visit = self.visits.visit(view, thread, from, new, false);
        // Their message's pill stands for what came under it too.
        let pill = match visit.stayed() {
            Some(next) => Some(sent_pill(view, &items, next, running)),
            None => (new > 0).then(|| unread_pill(view, new)),
        };
        let divider = visit.shown_divider().and_then(|d| unread::divider_row(&rows, &items, d));
        // Open at the divider, not the end.
        if std::mem::take(&mut visit.fresh) {
            visit.since = items.last().map_or(0, |k| k.id + 1);
            visit.scroll = divider.and_then(|row| u32::try_from(row).ok());
            if visit.only_last_turn() {
                visit.open_page();
            }
        }
        self.fill_and_scroll(view, thread, &items, &rows, 0, divider);
        let mut keys = self.row_keys_with_info(thread, &items, &rows, &infos, running);
        if let Some(row) = divider {
            let tag = self.width.key_tag();
            keys.insert(row, format!("{thread}|{}{tag}", unread::DIVIDER));
        }
        self.set_marks(view, thread, &items, &rows, 0, true, divider);
        // Breathing room under the last row. Its key names the last item,
        // so the host reports it again as rows arrive at the bottom.
        let last = items.last().map_or(0, |k| k.id);
        keys.push(format!("{thread}|{}@{last}", unread::END));
        div()
            .size_full()
            .relative()
            .child(list(transcript_list(thread), keys, true).report_seen())
            .when_some(pill, El::child)
    }

    /// `rows` as `view` shows them: in quiet mode, a line for each turn
    /// before the last one the user started, or before the first of the
    /// turns `view`'s visit keeps whole (`unread`: the first unread
    /// message), those that came since the user last read marked. Turns
    /// another thread started after that one are lines under it, open if
    /// their reply ends on a question. Without a view, as one that starts
    /// to show the thread would with nothing unread.
    fn quiet_rows(
        &mut self,
        view: Option<u64>,
        thread: &str,
        items: &[ItemKey],
        rows: Vec<Row>,
        infos: &[Info],
        unread: Option<u64>,
    ) -> Vec<Row> {
        if !self.quiet.is_on(thread) {
            return rows;
        }
        let Some(cache) = self.thread_caches.get(thread) else { return rows };
        let mut turns = cache.turns(items, infos);
        let first = |turn: &quiet::Turn| items[turn.items.start].id;
        let Some(last) = quiet::page(&turns).map(first) else { return rows };
        let turn_of = |item| turns.iter().rev().map(first).find(|&first| first <= item);
        let mut visit = view.and_then(|view| self.visits.get_mut(view));
        let whole = match &mut visit {
            Some(visit) => visit.whole_from(last, unread, turn_of),
            None => last,
        };
        let at = |id: u64| items.partition_point(|k| k.id < id);
        let (page, new) = (at(whole), visit.as_ref().and_then(|visit| visit.new).map(at));
        for turn in &mut turns {
            let under = turn.items.start > page && !turn.own;
            // A question to the user shows, as one in a card does.
            turn.waiting |= under && turn.reply.is_some_and(|reply| infos[reply].asks);
            let came = if under {
                let last = items[turn.items.end - 1].id;
                visit.as_ref().is_some_and(|v| v.came_since(last))
            } else {
                new.is_some_and(|new| turn.items.start >= new)
            };
            turn.new = came && visit.as_ref().is_some_and(|v| !v.looked.contains(&first(turn)));
            turn.reply = turn.reply.filter(|_| came);
        }
        let opened = self.thread_ui.get(thread).map(|ui| &ui.open_turns);
        quiet::rows(rows, turns, page, new, |turn| {
            opened.is_some_and(|opened| opened.contains(&items[turn.items.start].id))
        })
    }

    /// In quiet mode, have the list's rows from the last turn on (and the
    /// lines of those that came with it) fill it, so the lines above are out
    /// of view until the user scrolls up. `rows` start `first_row` rows down
    /// the list, with the unread divider going in at row `divider` of
    /// `rows`. The row of the list it fills from.
    fn fill_with_last_turn(
        &self,
        thread: &str,
        rows: &[Row],
        first_row: usize,
        divider: Option<usize>,
    ) -> Option<u32> {
        if !self.quiet.is_on(thread) {
            return None;
        }
        let at = rows.iter().position(|row| matches!(row, Row::Earlier { .. })).unwrap_or(0);
        let at = first_row + at + usize::from(divider.is_some_and(|d| d < at));
        let at = u32::try_from(at).ok()?;
        host::set_list_fill(&transcript_list(thread), at);
        Some(at)
    }

    /// Fill `view`'s list with its last turn ([`Self::fill_with_last_turn`]),
    /// and scroll it where its visit asks, from its render, so it's this
    /// view's list that scrolls.
    fn fill_and_scroll(
        &mut self,
        view: u64,
        thread: &str,
        items: &[ItemKey],
        rows: &[Row],
        first_row: usize,
        divider: Option<usize>,
    ) {
        let page = self.fill_with_last_turn(thread, rows, first_row, divider);
        let Some(visit) = self.visits.get_mut(view) else { return };
        let list = transcript_list(thread);
        if let Some(first) = visit.opened_line.take()
            && let Some(at) = rows.iter().position(
                |row| matches!(row, Row::Turn { turn, .. } if items[turn.items.start].id == first),
            )
            && let Ok(row) = u32::try_from(first_row + at)
        {
            host::scroll_to_child(&list, row);
        }
        let first_row = u32::try_from(first_row).unwrap_or(0);
        if let Some(above) = visit.above_page.take()
            && let Some(page) = page
        {
            host::scroll_to_child(&list, page.saturating_sub(above));
        }
        // The divider goes at the bottom, under what was read, as the user
        // left it; the pill goes to the end.
        match visit.scroll.take() {
            Some(u32::MAX) => host::scroll_to_child(&list, u32::MAX),
            Some(row) => host::scroll_child_to_bottom(&list, row + first_row),
            None => {}
        }
    }

    /// Turn quiet mode on or off in `thread`.
    fn toggle_quiet(&mut self, thread: &str) {
        self.quiet.toggle(thread);
        self.requiet(|_, t| t == thread);
    }

    /// Quiet mode changed in the threads `concerned`: they go to their end,
    /// with no earlier turn open.
    fn requiet(&mut self, concerned: impl Fn(&quiet::Quiet, &str) -> bool) {
        for (thread, ui) in &mut self.thread_ui {
            if concerned(&self.quiet, thread) {
                ui.open_turns.clear();
            }
        }
        for visit in self.visits.all() {
            if concerned(&self.quiet, &visit.thread) {
                visit.requiet();
            }
        }
        host::request_render();
    }

    /// Scroll `view` up to the lines of the turns right above its last one.
    fn show_earlier_turns(&mut self, view: u64) {
        if let Some(visit) = self.visits.get_mut(view) {
            visit.above_page = Some(quiet::LINES_SHOWN);
            host::request_render();
        }
    }

    /// Put the landmarks of `rows` (`first_row` rows down the list) on the
    /// transcript's scrollbar in `view` (sent only when they change), with
    /// the unread divider's at row `divider` of `rows`, if it has one.
    #[expect(
        clippy::too_many_arguments,
        reason = "the rows and where they sit in the list, each a plain value"
    )]
    fn set_marks(
        &mut self,
        view: u64,
        thread: &str,
        items: &[ItemKey],
        rows: &[Row],
        first_row: usize,
        numbered: bool,
        divider: Option<usize>,
    ) {
        let found = self.thread_caches.get(thread).map(|c| &c.landmarks);
        let mut marks = landmarks::marks(rows, first_row, numbered, |ix| {
            found.and_then(|map| map.get(&items[ix].id))
        });
        if let Some(row) = divider {
            landmarks::with_divider(&mut marks, first_row + row);
        }
        self.list_marks.set(view, &transcript_list(thread), marks);
    }

    /// Where a local transcript's drawn rows start in `items`. A long one
    /// that nothing has been worked out for yet draws its last
    /// `FIRST_ITEMS` first and grows by `ITEMS_PER_FRAME` a frame, so no
    /// frame copies every item into the plugin. Each step starts on an item
    /// that ends a group of calls (within a frame's batch), so growing doesn't
    /// change the group the top row shows. 0 once it's whole.
    fn shown_from(&mut self, thread: &str, items: &[ItemKey]) -> usize {
        if self.thread_caches.get(thread).is_some_and(|c| c.whole) {
            return 0;
        }
        let cache = self.cache_mut(thread);
        let drawn_from = cache.growing.map(|oldest| items.partition_point(|k| k.id < oldest));
        let start = grow_from(items.len(), drawn_from, |ix| {
            cache.item_info(thread, &items[ix]).ends_group()
        });
        if start == 0 {
            cache.growing = None;
            cache.whole = true;
        } else {
            cache.growing = Some(items[start].id);
            host::request_render();
        }
        start
    }

    /// A local transcript whose history is still loading: its newest items,
    /// which the host reads first. Once the rest is in (`thread-items-changed`),
    /// it grows from there, as `shown_from` does.
    fn loading_transcript(&mut self, thread: &str) -> El {
        self.ensure_cache_budget(thread);
        let held = host::thread_items_tail(thread, u32::MAX);
        // Where a group of calls ends, as `shown_from` starts; and never on
        // the first item held unless it's the thread's first, so every row
        // drawn has the item before it (a turn's end looks at it).
        let whole = usize::try_from(host::thread_item_count(thread)).unwrap_or(usize::MAX);
        let cache = self.cache_mut(thread);
        let mut start =
            grow_from(held.len(), None, |ix| cache.item_info(thread, &held[ix]).ends_group());
        if held.len() < whole {
            start = start.max(1);
        }
        let shown = held.get(start..).unwrap_or_default();
        if let Some(first) = shown.first() {
            cache.whole = false;
            cache.growing = Some(first.id);
        }
        self.growing_transcript(thread, shown)
    }

    /// A long transcript's first draws, while its older items are worked out:
    /// the rows of `shown`, its newest items. Nothing is marked read and
    /// there's no unread divider, pill or landmark until it's whole, so an
    /// older unread reply isn't passed over.
    fn growing_transcript(&mut self, thread: &str, shown: &[ItemKey]) -> El {
        let running = host::thread(thread).is_some_and(|t| t.status == ThreadStatus::Running);
        let (mut rows, infos) = self.rows_with_info(thread, shown);
        if self.quiet.is_on(thread) {
            // Only the last turn, if it's all here: the lines above it come
            // with the rest.
            rows = self.quiet_rows(None, thread, shown, rows, &infos, None);
            if let Some(at) = rows.iter().position(|row| matches!(row, Row::Earlier { .. })) {
                rows.drain(..at);
                if let Some(Row::Earlier { turns, .. }) = rows.first_mut() {
                    *turns = None;
                }
            }
            self.fill_with_last_turn(thread, &rows, 0, None);
        }
        let mut keys = self.row_keys_with_info(thread, shown, &rows, &infos, running);
        let last = shown.last().map_or(0, |k| k.id);
        keys.push(format!("{thread}|{}@{last}", unread::END));
        // The host reads `report_seen` only when it first makes the list, so
        // ask for it from the first draw; `list_seen` ignores the reports
        // while the thread grows.
        div().size_full().relative().child(list(transcript_list(thread), keys, true).report_seen())
    }

    /// Save `next` and draw every conversation at it.
    fn set_width(&mut self, next: width::Width) {
        if self.width != next {
            self.width = next;
            next.save();
            next.publish();
            host::request_render();
        }
    }

    /// The list keys of `rows` of `items`, reusing `infos` computed by
    /// [`Self::rows_with_info`] so `item_info` is never looked up twice and
    /// `thread_caches` is looked up once outside the loop.
    fn row_keys_with_info(
        &self,
        thread: &str,
        items: &[ItemKey],
        rows: &[Row],
        infos: &[Info],
        running: bool,
    ) -> Vec<String> {
        let ui = self.thread_ui.get(thread);
        let width = self.width;
        let width_tag = width.key_tag();
        let mentions_rev = self.mentions_rev;
        let keys_rev = self.keys_rev;
        let has_keyboard = self.keyboard.as_deref() == Some(thread);
        let drafts = (!self.drafts.is_empty()).then_some(&self.drafts);
        let unfolded = ui.filter(|u| !u.unfolded.is_empty()).map(|u| &u.unfolded);
        let folder_errors = ui.filter(|u| !u.folder_errors.is_empty()).map(|u| &u.folder_errors);
        let mut draft_slot = String::new();
        let tagged = |tag: &str| if tag.is_empty() { String::new() } else { format!("#{tag}") };
        rows.iter()
            .map(|row| match row {
                &Row::Item(ix) => {
                    let key = &items[ix];
                    let follows = infos[ix].follows;
                    let mut out = String::with_capacity(thread.len() + 24);
                    write!(out, "{thread}|{}@{}", key.id, key.rev).ok();
                    match follows {
                        Follows::Nothing => {}
                        Follows::Mentions => {
                            write!(out, "~m{mentions_rev}").ok();
                        }
                        Follows::Keyboard => {
                            let lit = if has_keyboard { "*" } else { "" };
                            write!(out, "~k{keys_rev}{lit}").ok();
                        }
                        Follows::Running => out.push_str(if running { "~r" } else { "~i" }),
                        // "Compacting…" until its turn ends, then how it went.
                        Follows::Next => match items.get(ix + 1) {
                            Some(next) => {
                                write!(out, "~n{}.{}", next.id, next.rev).ok();
                            }
                            None => out.push_str(if running { "~r" } else { "~i" }),
                        },
                    }
                    if let Some(drafts) = drafts {
                        draft_slot.clear();
                        write!(draft_slot, "{thread}|{}", key.id).ok();
                        if let Some(draft) = drafts.get(&draft_slot) {
                            write!(out, "#q{}", draft.rev).ok();
                        }
                    }
                    if unfolded.is_some_and(|set| set.contains(&key.id)) {
                        out.push_str("#u");
                    }
                    if let Some(err) = folder_errors.and_then(|map| map.get(&key.id)) {
                        write!(out, "#f{}", err.len()).ok();
                    }
                    // Rows are cached by key: a new width draws them again.
                    if !width_tag.is_empty() {
                        write!(out, "#{width_tag}").ok();
                    }
                    out
                }
                Row::Header { group, folded } => {
                    group_key(thread, items, group, *folded, running, width)
                }
                Row::Turn { turn, folded } => {
                    let line = quiet::TurnLine::new(turn, *folded, items);
                    format!("{thread}|{}{}", line.key(), tagged(width_tag))
                }
                &Row::Earlier { turns, new, below } => {
                    let key = quiet::earlier_key(items[below].id, turns, new);
                    format!("{thread}|{key}{}", tagged(width_tag))
                }
            })
            .collect()
    }

    /// The transcript's rows and per-item info: its items, with groups of tool
    /// calls folded.
    fn rows_with_info(&mut self, thread: &str, items: &[ItemKey]) -> (Vec<Row>, Vec<Info>) {
        self.cache_clock += 1;
        let clock = self.cache_clock;
        let cache = self.thread_caches.entry(thread.to_owned()).or_default();
        cache.last_used = clock;
        let folded_groups = self.thread_ui.get(thread).map(|u| &u.folded_groups);
        cache.rows_with_info(thread, items, folded_groups, self.quiet.folds_updates(thread))
    }

    /// The transcript's rows: its items, with groups of tool calls folded.
    fn rows(&mut self, thread: &str, items: &[ItemKey]) -> Vec<Row> {
        self.rows_with_info(thread, items).0
    }

    fn action(&mut self, action: &str) {
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        if name == width::ACTION {
            if let Some(next) = width::Width::parse(arg) {
                self.set_width(next);
            }
            return;
        }
        if self.subthreads.handle_action(name, arg) {
            return;
        }
        match name {
            quiet::THREAD => return self.toggle_quiet(arg),
            quiet::ALL => {
                self.quiet.toggle_all();
                self.requiet(quiet::Quiet::follows_setting);
                return;
            }
            quiet::UPDATES => {
                self.quiet.toggle_updates();
                host::request_render();
                return;
            }
            quiet::EARLIER => {
                if let Ok(view) = arg.parse() {
                    self.show_earlier_turns(view);
                }
                return;
            }
            // The greeting's project name: the composer's menu picks another.
            "project-menu" => {
                host::call_plugin("hal.composer", "project-menu", &[arg.to_owned()]);
                return;
            }
            // The greeting's worktree chip: the composer's menu picks another.
            "worktree-menu" => {
                host::call_plugin("hal.composer", "worktree-menu", &[arg.to_owned()]);
                return;
            }
            "open-computers" => {
                open_settings(Some(hal_sdk::remote::REMOTE_SETTINGS));
                return;
            }
            // The host's password box takes it from here.
            "secret-open" => {
                host::open(&format!("secret:{arg}"), host::Placement::Auto);
                return;
            }
            // A pill over the transcript's end: to the end, everything read.
            "unread-jump" => {
                let Some(visit) = arg.parse().ok().and_then(|view| self.visits.get_mut(view))
                else {
                    return;
                };
                visit.jump();
                // A paired computer's thread is read as it comes.
                if !hal_sdk::is_remote(&visit.thread)
                    && let Some(last) = host::thread_items_tail(&visit.thread, 1).last()
                {
                    host::mark_read(&visit.thread, last.id);
                }
                host::request_render();
                return;
            }
            "drawer" => return self.toggle_drawer(arg),
            "drawer-close" => {
                self.drawers.remove(arg);
                return;
            }
            // "drawer-open:<thread>|<section panel>"
            "drawer-open" => {
                if let Some((thread, section)) = arg.split_once('|') {
                    self.drawers.insert(thread.to_owned(), section.to_owned());
                    self.want_drawer_focus(thread);
                }
                return;
            }
            // A section's summary in the header, "drawer-summary:<thread>|<section
            // panel>": opens the drawer at it, or closes the drawer if it shows it.
            "drawer-summary" => {
                if let Some((thread, section)) = arg.split_once('|') {
                    let showing = self.drawers.remove(thread).is_some_and(|picked| {
                        drawer::shown_panel(thread, &picked).as_deref() == Some(section)
                    });
                    if !showing {
                        self.drawers.insert(thread.to_owned(), section.to_owned());
                        self.want_drawer_focus(thread);
                    }
                }
                return;
            }
            // A mention in a sent message: "open:<reference>".
            "open" => {
                open_mention(arg);
                return;
            }
            // "link:<thread>|<item>|<url>": see `user_message`.
            "link" => {
                open_message_link(arg);
                return;
            }
            _ => {}
        }
        let mut parts = arg.split('|');
        let (Some(thread), Some(item)) = (parts.next(), parts.next()) else {
            return;
        };
        let Ok(id) = item.parse::<u64>() else { return };
        let slot = format!("{thread}|{id}");
        match name {
            "toggle" => host::toggle_expanded(thread, id),
            // Collapse and immediately re-expand so the host re-requests a failed
            // lazy detail fetch without adding a separate WIT call.
            "retry-detail" => {
                host::toggle_expanded(thread, id);
                host::toggle_expanded(thread, id);
            }
            // "group:<thread>|<first item>|<1 if folded now>"
            "group" => {
                self.thread_ui
                    .entry(thread.to_owned())
                    .or_default()
                    .folded_groups
                    .insert(id, parts.next() != Some("1"));
            }
            quiet::TURN => {
                let open = &mut self.thread_ui.entry(thread.to_owned()).or_default().open_turns;
                let opened = !open.remove(&id);
                if opened {
                    open.insert(id);
                }
                self.visits.looked_at(thread, id);
                let view = parts.next().and_then(|view| view.parse().ok());
                if opened && let Some(visit) = view.and_then(|view| self.visits.get_mut(view)) {
                    visit.open_line(id);
                }
            }
            "fold" => {
                let unfolded = &mut self.thread_ui.entry(thread.to_owned()).or_default().unfolded;
                if !unfolded.remove(&id) {
                    unfolded.insert(id);
                }
            }
            // The notice that the thread's folder is gone: make the
            // worktree again (a move to the same folder), or carry on in
            // the folder it offers.
            "folder-recreate" | "folder-continue" => {
                let meta = host::item_meta(thread, id);
                let key = if name == "folder-recreate" { RECREATE_META } else { CONTINUE_META };
                if !meta.iter().any(|(k, _)| k == key) {
                    return;
                }
                let to = match name {
                    "folder-recreate" => host::thread(thread).map(|t| t.cwd),
                    _ => meta.into_iter().find(|(k, _)| k == key).map(|(_, v)| v),
                };
                let Some(to) = to else { return };
                match host::move_thread_to_folder(thread, &to) {
                    Ok(()) => {
                        if let Some(ui) = self.thread_ui.get_mut(thread) {
                            ui.folder_errors.remove(&id);
                        }
                    }
                    Err(err) => {
                        host::log(&format!("couldn't move thread {thread} to {to}: {err}"));
                        self.thread_ui
                            .entry(thread.to_owned())
                            .or_default()
                            .folder_errors
                            .insert(id, err);
                    }
                }
            }
            "allow" | "always" | "deny" => {
                if !hal_sdk::remote::supports(thread, "answer") {
                    return;
                }
                if let Some(Item::Tool(tool)) = host::thread_item(thread, id) {
                    host::answer_permission(thread, &tool.id, name != "deny", name == "always");
                }
            }
            "opt" => {
                if !hal_sdk::remote::supports(thread, "answer") {
                    return;
                }
                let mut nums = parts.filter_map(|p| p.parse::<usize>().ok());
                if let (Some(qi), Some(oi)) = (nums.next(), nums.next()) {
                    self.toggle_option(thread, id, qi, oi);
                }
            }
            "q-submit" => {
                if hal_sdk::remote::supports(thread, "answer") {
                    self.submit_question(&slot);
                }
            }
            "q-skip" => {
                if !hal_sdk::remote::supports(thread, "answer") {
                    return;
                }
                self.drafts.remove(&slot);
                if let Some(Item::Tool(tool)) = host::thread_item(thread, id) {
                    host::answer_permission(thread, &tool.id, false, false);
                    self.return_keyboard(thread);
                }
            }
            "fork-at" => fork_at(thread, id),
            // "preview-card:<thread>|<item>[|<n>]": a preview card's set again.
            "preview-card" => {
                if let Some(cache) = self.thread_caches.get(thread) {
                    cache.cards.open(id, parts.next().and_then(|n| n.parse().ok()));
                }
            }
            // "preview:<thread>|<item>|<n>": the item's n-th image, full size.
            "preview" => {
                self.preview_images(
                    thread,
                    id,
                    images::Target::Thumbnail(
                        parts.next().and_then(|n| n.parse().ok()).unwrap_or(0),
                    ),
                );
            }
            _ => {}
        }
    }

    fn toggle_drawer(&mut self, thread: &str) {
        if self.drawers.remove(thread).is_none() {
            self.drawers.insert(thread.to_owned(), String::new());
            self.want_drawer_focus(thread);
        }
    }

    /// Give the keyboard to the thread's drawer section: now if it's on
    /// screen already (a click on the tab that's showing), else when it is.
    fn want_drawer_focus(&mut self, thread: &str) {
        self.focus_drawer = Some(thread.to_owned());
        self.focus_drawer_section();
    }

    fn focus_drawer_section(&mut self) {
        let Some(thread) = self.focus_drawer.as_deref() else { return };
        // Closed, or nothing to show: nothing to focus.
        let Some(panel) =
            self.drawers.get(thread).and_then(|picked| drawer::shown_panel(thread, picked))
        else {
            self.focus_drawer = None;
            return;
        };
        let section = host::views().into_iter().find(|v| {
            v.slot == drawer::SECTION_SLOT
                && (panel == format!("{}/{}", v.plugin, v.surface) || panel == v.reference)
                && Value::parse(&v.props)
                    .is_some_and(|p| p.get("thread").and_then(Value::as_str) == Some(thread))
        });
        if let Some(view) = section {
            host::focus_view_itself(view.id);
            self.focus_drawer = None;
        }
    }

    fn bump(&mut self, slot: &str) {
        self.counter += 1;
        if let Some(draft) = self.drafts.get_mut(slot) {
            draft.rev = self.counter;
        }
    }

    // ---- AskUserQuestion ---------------------------------------------------------

    fn toggle_option(&mut self, thread: &str, id: u64, qi: usize, oi: usize) {
        let Some(Item::Tool(tool)) = host::thread_item(thread, id) else { return };
        let questions = questions_of(&parse_input(&tool.input));
        let Some(q) = questions.get(qi) else { return };
        let other_ix = q.options.len();
        let slot = format!("{thread}|{id}");
        let draft = self.draft_mut(&slot, questions.len());
        // A click moves the highlight there too.
        (draft.at_q, draft.at_o) = (qi, oi);
        let set = &mut draft.selected[qi];
        if q.multi {
            if !set.remove(&oi) {
                set.insert(oi);
            }
        } else {
            set.clear();
            set.insert(oi);
        }
        // "Other" gets a text field, focused once it exists.
        if oi == other_ix && set.contains(&oi) {
            host::set_timer(60, &format!("focus:{}", other_input_id(&slot, qi)));
        }
        self.bump(&slot);
    }

    fn other_changed(&mut self, input: &str, text: &str) {
        let Some((slot, qi)) = parse_other_input(input) else { return };
        let Some(draft) = self.drafts.get_mut(&slot) else { return };
        let Some(other) = draft.other.get_mut(qi) else { return };
        let was_empty = other.trim().is_empty();
        text.clone_into(other);
        // Only readiness (the Submit button) depends on the text.
        if was_empty != text.trim().is_empty() {
            self.bump(&slot);
        }
    }

    /// The answers, if every question has one.
    fn answers(&self, slot: &str, questions: &[Question]) -> Option<Vec<(String, String)>> {
        let draft = self.drafts.get(slot)?;
        let mut answers = Vec::new();
        for (qi, q) in questions.iter().enumerate() {
            let chosen = draft.selected.get(qi)?;
            let mut parts: Vec<String> =
                chosen.iter().filter_map(|&oi| q.options.get(oi).map(|o| o.0.clone())).collect();
            if chosen.contains(&q.options.len()) {
                let text = draft.other.get(qi).map(|t| t.trim()).unwrap_or("");
                if !text.is_empty() {
                    parts.push(text.to_owned());
                }
            }
            if parts.is_empty() {
                return None;
            }
            answers.push((q.question.clone(), parts.join(", ")));
        }
        Some(answers)
    }

    fn submit_question(&mut self, slot: &str) {
        let Some((thread, id)) = slot.split_once('|') else { return };
        let Ok(id) = id.parse::<u64>() else { return };
        let Some(Item::Tool(tool)) = host::thread_item(thread, id) else { return };
        if tool.permission != PermissionState::Pending {
            return;
        }
        let questions = questions_of(&parse_input(&tool.input));
        let Some(answers) = self.answers(slot, &questions) else { return };
        self.drafts.remove(slot);
        host::answer_question(thread, &tool.id, &answers);
        self.return_keyboard(thread);
    }

    /// The draft for card `slot` of `questions` questions, made if need be.
    fn draft_mut(&mut self, slot: &str, questions: usize) -> &mut Draft {
        let draft = self.drafts.entry(slot.to_owned()).or_default();
        if draft.selected.len() < questions {
            draft.selected.resize_with(questions, BTreeSet::new);
            draft.other.resize_with(questions, String::new);
        }
        draft
    }

    // ---- Answering from the keyboard ------------------------------------------------

    fn load_keys(&mut self) {
        if self.keys.is_none() {
            self.keys = Some(
                QUESTION_KEYS.iter().map(|(name, ..)| (*name, host::keys_for(name))).collect(),
            );
        }
    }

    fn keys_of(&self, name: &str) -> &[String] {
        self.keys
            .as_ref()
            .and_then(|keys| keys.iter().find(|(n, _)| *n == name))
            .map_or(&[], |(_, k)| k.as_slice())
    }

    /// The first key bound to `name`, as macOS shows it ("⌘↩").
    fn key_hint(&self, name: &str) -> Option<String> {
        self.keys_of(name).first().map(|k| util::pretty_keys(k))
    }

    /// Note which thread's conversation has the keyboard while it asks a
    /// question, and take the question keys only then: elsewhere the arrows
    /// scroll the transcript as usual.
    fn sync_keyboard(&mut self) {
        let focused = host::focused_view();
        if focused.is_some_and(|v| self.subthreads.has_view(v)) {
            if self.keyboard.take().is_some() {
                host::request_render();
            }
            let want = self.subthreads.bound_keys();
            if want != self.view_keys {
                host::set_view_keys(&want);
                self.view_keys = want;
            }
            return;
        }
        let keyboard = focused
            .and_then(|view| self.views.get(&view))
            .filter(|thread| {
                hal_sdk::remote::supports(thread, "answer") && pending_question(thread).is_some()
            })
            .cloned();
        if keyboard != self.keyboard {
            self.keyboard = keyboard;
            host::request_render();
        }
        let want: Vec<String> = match (&self.keyboard, &self.keys) {
            (Some(_), Some(keys)) => keys.iter().flat_map(|(_, k)| k.iter().cloned()).collect(),
            _ => Vec::new(),
        };
        if want != self.view_keys {
            host::set_view_keys(&want);
            self.view_keys = want;
        }
    }

    /// The conversation of `thread` that holds the keyboard, or a view
    /// inside it (its composer): ours, or none.
    fn view_with_keyboard(&self, thread: &str) -> Option<u64> {
        let views = host::views();
        let mut at = host::focused_view();
        while let Some(id) = at {
            if self.views.get(&id).is_some_and(|t| t == thread) {
                return Some(id);
            }
            at = views.iter().find(|v| v.id == id).and_then(|v| v.parent);
        }
        None
    }

    /// Claude asked question `item` in `thread`: if the user is in its
    /// conversation (typing in the composer, say), the card takes the
    /// keyboard so it can be answered without the mouse, and shows where
    /// its highlight is (a tall card's first question may be out of view).
    fn take_keyboard(&self, thread: &str, item: u64) {
        if let Some(view) = self.view_with_keyboard(thread) {
            host::focus_view_itself(view);
            let slot = format!("{thread}|{item}");
            reveal_option(&slot, self.drafts.get(&slot).map_or((0, 0), |d| (d.at_q, d.at_o)));
        }
    }

    /// The question in `thread` was answered: the keyboard goes back to its
    /// composer, if the card had it.
    fn return_keyboard(&self, thread: &str) {
        let Some(view) = self.view_with_keyboard(thread) else { return };
        let composer =
            host::views().into_iter().find(|v| v.parent == Some(view) && v.slot == "composer");
        if let Some(composer) = composer {
            host::focus_view(composer.id);
        }
    }

    /// A key the conversation took while asking a question (`QUESTION_KEYS`).
    fn question_key(&mut self, view: Option<&ViewInfo>, key: &str) {
        let Some(name) = QUESTION_KEYS
            .iter()
            .map(|(name, ..)| *name)
            .find(|n| self.keys_of(n).iter().any(|k| k == key))
        else {
            return;
        };
        let Some(thread) = view.and_then(view_thread).or_else(|| self.keyboard.clone()) else {
            return;
        };
        let Some(id) = pending_question(&thread) else { return };
        let Some(Item::Tool(tool)) = host::thread_item(&thread, id) else { return };
        let questions = questions_of(&parse_input(&tool.input));
        if questions.is_empty() {
            return;
        }
        let slot = format!("{thread}|{id}");
        let (at_q, at_o) = self.drafts.get(&slot).map_or((0, 0), |d| (d.at_q, d.at_o));
        let at_q = at_q.min(questions.len() - 1);
        // Each question's options, "Other…" included.
        let count = |qi: usize| questions[qi].options.len() + 1;
        let at_o = at_o.min(count(at_q) - 1);
        let to = match name {
            "q-submit" => return self.submit_question(&slot),
            "q-pick" => return self.pick(&thread, id, &questions, at_q, at_o),
            "q-down" if at_o + 1 < count(at_q) => (at_q, at_o + 1),
            "q-down" | "q-next" if at_q + 1 < questions.len() => (at_q + 1, 0),
            "q-up" if at_o > 0 => (at_q, at_o - 1),
            "q-up" if at_q > 0 => (at_q - 1, count(at_q - 1) - 1),
            "q-prev" if at_q > 0 => (at_q - 1, 0),
            _ => match name.strip_prefix("q-").and_then(|n| n.parse::<usize>().ok()) {
                Some(n) if (1..=count(at_q)).contains(&n) => {
                    return self.pick(&thread, id, &questions, at_q, n - 1);
                }
                _ => return,
            },
        };
        let draft = self.draft_mut(&slot, questions.len());
        (draft.at_q, draft.at_o) = to;
        self.bump(&slot);
        // The last option brings Submit into view too.
        if to == (questions.len() - 1, count(questions.len() - 1) - 1) {
            host::scroll_to_node(&buttons_node_id(&slot));
        } else {
            reveal_option(&slot, to);
        }
    }

    /// Choose option `oi` of question `qi` (toggle it, if it takes several).
    /// Choosing the one answer to a question moves on to the next question.
    fn pick(&mut self, thread: &str, id: u64, questions: &[Question], qi: usize, oi: usize) {
        self.toggle_option(thread, id, qi, oi);
        let other = oi == questions[qi].options.len();
        if !questions[qi].multi && !other && qi + 1 < questions.len() {
            let slot = format!("{thread}|{id}");
            if let Some(draft) = self.drafts.get_mut(&slot) {
                (draft.at_q, draft.at_o) = (qi + 1, 0);
            }
            self.bump(&slot);
            reveal_option(&slot, (qi + 1, 0));
        }
    }

    fn question(&self, thread: &str, id: u64, tool: &ToolItem) -> El {
        let questions = questions_of(&parse_input(&tool.input));
        let pending = tool.permission == PermissionState::Pending;

        // Answered (or skipped): a compact Q → A summary.
        if !pending {
            let label = match (&tool.answers, tool.permission) {
                (Some(_), _) => "You answered",
                (None, PermissionState::Denied) => "Question skipped",
                _ => "Waiting for your answer…",
            };
            return div()
                .flex_col()
                .gap(4.)
                .px(8.)
                .py(4.)
                .text_sm()
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(8.)
                        .text_color("text-muted")
                        .child(icon("help").size(14.).text_color("text-faint"))
                        .child(label),
                )
                .children(tool.answers.iter().flatten().map(|(q, a)| {
                    div()
                        .ml(22.)
                        .flex_row()
                        .gap(8.)
                        .child(
                            div()
                                .flex_none()
                                .with(Style::MaxW(Length::Fraction(0.5)))
                                .text_color("text-faint")
                                .child(sel_text(q)),
                        )
                        .child(div().flex_1().min_w_0().text_color("text").child(sel_text(a)))
                }));
        }

        let can_answer = hal_sdk::remote::supports(thread, "answer");
        let slot = format!("{thread}|{id}");
        let draft = can_answer.then(|| self.drafts.get(&slot)).flatten();
        // With the keyboard, the card shows where it is and the keys to pick.
        let keyboard = can_answer && self.keyboard.as_deref() == Some(thread);
        let at = draft.map_or((0, 0), |d| (d.at_q, d.at_o));
        let mut card = div()
            .flex_col()
            .gap(12.)
            .p(12.)
            .rounded(12.)
            .border_1()
            .border_color(faded("accent", 0.4))
            .bg("accent-soft")
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .text_sm()
                    .text_color("text")
                    .child(icon("help").size(16.).text_color("accent"))
                    .child(if questions.len() == 1 {
                        "The agent has a question"
                    } else {
                        "The agent has some questions"
                    }),
            );

        // In an "Other…" answer: Esc goes back to the options; ↩ (as the
        // input does anyway) and the submit keys submit.
        let other_keys: Vec<String> = std::iter::once("escape".to_owned())
            .chain(self.keys_of("q-submit").iter().cloned())
            .collect();
        let other_keys: Vec<&str> = other_keys.iter().map(String::as_str).collect();
        for (qi, q) in questions.iter().enumerate() {
            let chosen = draft.and_then(|d| d.selected.get(qi)).cloned().unwrap_or_default();
            let other_ix = q.options.len();
            // The question gets the card's full width so long ones wrap
            // (in a wrapping row, text keeps its one-line width and overflows).
            let mut block = div()
                .id(question_node_id(&slot, qi))
                .flex_col()
                .gap(6.)
                .when(!q.header.is_empty() || q.multi, |d| {
                    d.child(
                        div()
                            .flex_row()
                            .items_center()
                            .gap(8.)
                            .when(!q.header.is_empty(), |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .px(6.)
                                        .rounded(4.)
                                        .bg("surface-hover")
                                        .text_xs()
                                        .text_color("text-muted")
                                        .child(q.header.clone()),
                                )
                            })
                            .when(q.multi, |d| {
                                d.child(text("choose any").text_xs().text_color("text-faint"))
                            }),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .text_sm()
                        .medium()
                        .text_color("text")
                        .child(sel_text(&q.question)),
                );
            let options: Vec<(String, String)> = if can_answer {
                q.options
                    .iter()
                    .cloned()
                    .chain(std::iter::once(("Other…".to_owned(), String::new())))
                    .collect()
            } else {
                q.options.clone()
            };
            for (oi, (label, desc)) in options.into_iter().enumerate() {
                let on = chosen.contains(&oi);
                let lit = keyboard && at == (qi, oi);
                let digit = keyboard.then(|| self.key_hint(&format!("q-{}", oi + 1))).flatten();
                block = block.child(
                    div()
                        .id(option_node_id(&slot, qi, oi))
                        .flex_row()
                        .items_start()
                        .gap(8.)
                        .px(10.)
                        .py(6.)
                        .rounded(8.)
                        .border_1()
                        .when(on, |d| d.border_color("accent").bg("surface"))
                        .when(!on, |d| {
                            d.border_color("border")
                                .bg("app-bg")
                                .when(can_answer, |d| d.hover(|s| s.bg("surface")))
                        })
                        .when(lit, |d| {
                            d.bg("surface-hover").border_color(if on {
                                "accent"
                            } else {
                                "border-strong"
                            })
                        })
                        .when(can_answer, |d| {
                            d.on_click(action("opt", format!("{slot}|{qi}|{oi}")))
                        })
                        .child(choice_mark(on, q.multi))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex_col()
                                .child(div().text_sm().text_color("text").child(label))
                                .when(!desc.is_empty(), |d| {
                                    d.child(div().text_xs().text_color("text-faint").child(desc))
                                }),
                        )
                        .when_some(digit, |d, digit| {
                            d.child(
                                div()
                                    .flex_none()
                                    .mt(2.)
                                    .text_xs()
                                    .mono()
                                    .text_color("text-faint")
                                    .child(digit),
                            )
                        }),
                );
            }
            if chosen.contains(&other_ix) {
                block = block.child(
                    div()
                        .px(10.)
                        .py(6.)
                        .rounded(8.)
                        .border_1()
                        .border_color("border-strong")
                        .bg("app-bg")
                        .text_sm()
                        .text_color("text")
                        .child(
                            text_input(other_input_id(&slot, qi), "Type your answer…")
                                .intercept(&other_keys)
                                .max_lines(6),
                        ),
                );
            }
            card = card.child(block);
        }

        if !can_answer {
            return card.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .px(4.)
                    .text_xs()
                    .text_color("text-muted")
                    .child(icon("info").size(12.).text_color("text-faint"))
                    .child("Can't answer: that computer isn't paired any more."),
            );
        }
        let ready = self.answers(&slot, &questions).is_some();
        card.child(
            div()
                .id(buttons_node_id(&slot))
                .flex_row()
                .justify_end()
                .gap(8.)
                .child(ghost_button("Skip").on_click(action("q-skip", &slot)))
                .child({
                    let submit = if ready {
                        primary_button("Submit").on_click(action("q-submit", &slot))
                    } else {
                        button("Submit").opacity(0.5).tooltip("Answer every question first")
                    };
                    submit
                        .flex_row()
                        .items_center()
                        .gap(6.)
                        .when_some(self.key_hint("q-submit"), |d, keys| {
                            d.child(text(keys).opacity(0.7))
                        })
                }),
        )
    }
}

// ---- Rows ---------------------------------------------------------------------------

use hal_sdk::hal_call::sent::{SentThread, split_thread_contexts};

/// The report in a subagent's hand-back, without the frame Claude Code
/// wraps it in for Claude (one line, "[Subagent hand-back] … The report
/// follows:") and the indent it gives every line of it. A first line much
/// longer than Claude Code's frame isn't taken for one, so a message can't
/// hide much from the user by posing as a hand-back.
fn handback_report(text: &str) -> Option<String> {
    const MAX_FRAME: usize = 700;
    let (frame, report) = text.split_once('\n')?;
    if !frame.starts_with("[Subagent hand-back]")
        || !frame.ends_with("The report follows:")
        || frame.len() > MAX_FRAME
    {
        return None;
    }
    let lines: Vec<&str> = report.lines().map(|l| l.strip_prefix("  ").unwrap_or(l)).collect();
    Some(lines.join("\n"))
}

/// Whether a message from someone else is long enough to start folded.
fn foldable(body: &str) -> bool {
    body.lines().count() > FOLDED_MESSAGE_LINES || body.chars().count() > FOLDED_MESSAGE_CHARS
}

/// A user message: right-aligned in a bubble when the user wrote it. One
/// from another thread, a plugin or another Claude session sits on the left
/// in a bubble of its own, under a label naming who sent it. A long one of
/// those shows its first few lines until it's `unfolded`.
fn user_message(
    thread: &str,
    item: u64,
    message: String,
    attachments: &[Attachment],
    sender: Option<&MessageSender>,
    unfolded: bool,
) -> El {
    // Typed by the user on their phone: theirs, only labelled.
    let phone = sender.is_some_and(MessageSender::is_user);
    let message = match sender {
        Some(_) if !phone => handback_report(&message).unwrap_or(message),
        _ => message,
    };
    let sent = mention::sent_mentions(&message);
    let (body, threads) = split_thread_contexts(&message);
    let cwd = host::thread(thread).map(|t| t.cwd).unwrap_or_default();
    // What plugins offer now, read once the message turns out to mention any.
    let mut live: Option<Vec<MentionSource>> = None;
    let resolved = selected_links(&body, &message, &threads, &cwd, |m| match m {
        MentionKind::File(path) if let Some((kind, token)) = mention::tagged(path) => {
            let live = live.get_or_insert_with(|| host::mentionables(&cwd));
            resolve_plugin_mention(kind, token, &sent, live)
        }
        m => resolve_mention(m, &cwd, &threads),
    });
    let body_el = match resolved {
        // Clicks on plugins' mentions come back as "link:…".
        Some(source) => markdown(source).on_link(format!("link:{thread}|{item}|")),
        None => sel_text(body.clone()),
    };
    // Someone else's: on the other side, folded when long.
    let from = sender.is_some() && !phone;
    let at = host::item_time(thread, item);
    let forkable = host::item_forkable(thread, item);
    let folds = from && foldable(&body);
    let folded = folds && !unfolded;
    // Folded, its last lines fade into the bubble, so it reads as text that
    // runs on rather than a message that ends there.
    let body_el =
        if folded {
            div().max_h(FOLDED_MESSAGE_H).overflow_hidden().relative().child(body_el).child(
                bottom_fade("surface", FOLDED_FADE_H).absolute().bottom(0.).left(0.).right(0.),
            )
        } else {
            body_el
        };
    // Everything sits on the sender's side: the user's right, others' left.
    let side = if from { Justify::Start } else { Justify::End };
    div()
        .flex_col()
        .with(Style::Items(if from { Align::Start } else { Align::End }))
        .gap(8.)
        .pt(16.)
        .when_some(sender, |d, sender| d.child(sender_label(thread, item, sender)))
        .when(!attachments.is_empty(), |d| {
            d.child(div().flex_row().flex_wrap().with(Style::Justify(side)).gap(8.).children(
                attachments.iter().enumerate().map(|(ix, att)| {
                    image(&att.path)
                        .id(format!("attachment-{thread}-{item}-{ix}"))
                        .object_cover()
                        .w(240.)
                        .h(180.)
                        .rounded(8.)
                        .overflow_hidden()
                        .border_1()
                        .border_color("border")
                        .bg("code-bg")
                        .cursor_pointer()
                        .tooltip(att.name.clone())
                        .on_click(format!("preview:{thread}|{item}|{ix}"))
                }),
            ))
        })
        .when(!threads.is_empty(), |d| {
            d.child(div().flex_row().flex_wrap().with(Style::Justify(side)).gap(6.).children(
                threads.into_iter().map(|sent| {
                    let chip = div()
                        .flex_row()
                        .items_center()
                        .gap(6.)
                        .px(10.)
                        .py(4.)
                        .rounded(8.)
                        .border_1()
                        .border_color("border")
                        .bg("surface-raised")
                        .text_xs()
                        .text_color("text-muted")
                        .tooltip("This thread's conversation was sent with the message")
                        .child(icon("message").size(12.).text_color("text-faint"))
                        .child(text(sent.title).nowrap());
                    // Clicking opens the thread, when it's known and still around.
                    match sent.id.filter(|id| host::thread(id).is_some()) {
                        Some(id) => chip
                            .id(format!("sent-thread-{thread}-{item}-{id}"))
                            .cursor(CursorStyle::Pointer)
                            .hover(|s| s.bg("surface-hover").text_color("text"))
                            .on_click(action("open", Ref::thread(id).as_string())),
                        None => chip,
                    }
                }),
            ))
        })
        .when(!body.is_empty(), |d| {
            d.child(
                div()
                    .with(Style::MaxW(Length::Fraction(0.85)))
                    .px(16.)
                    .py(10.)
                    .rounded(16.)
                    .bg(if from { "surface" } else { "user-bubble" })
                    .border_1()
                    .border_color(if from { "accent-soft" } else { "border" })
                    .text_color("text")
                    .child(body_el),
            )
        })
        .when(folds, |d| d.child(fold_button(thread, item, folded)))
        // When Claude got it, and forking from before it, under the message
        // while it's hovered: the message's text color is see-through until
        // then, and these are the only things here that don't set their own.
        .when(at.is_some() || forkable, |d| {
            let footer = div()
                .flex_row()
                .items_center()
                .gap(2.)
                .mt(-4.)
                .text_xs()
                .when_some(at, |d, at| {
                    d.child(div().px(4.).tooltip(time::full(at)).child(time::when(at, host::now())))
                })
                .when(forkable, |d| {
                    d.child(fork_button(
                        thread,
                        item,
                        "Fork from before this message, to edit and send it again",
                    ))
                });
            d.text_color(faded("text-faint", 0.))
                .hover(|s| s.text_color("text-faint"))
                .child(footer)
        })
}

/// One of Claude's replies. Once it can be forked from, a fork button shows
/// beside it while it's hovered, in the margin so the text doesn't move.
fn reply(thread: &str, item: u64, text: String) -> El {
    let body = div()
        .py(4.)
        .text_color("text")
        .child(markdown(text).id(format!("transcript-images:{thread}|{item}")));
    if !host::item_forkable(thread, item) {
        return body;
    }
    // See-through until the reply is hovered; the text sets its own color.
    div()
        .relative()
        .text_color(faded("text-faint", 0.))
        .hover(|s| s.text_color("text-faint"))
        .child(body)
        .child(div().absolute().top(4.).right(-24.).child(fork_button(
            thread,
            item,
            "Fork from here: a new thread up to this reply",
        )))
}

/// The small fork icon under a message or at a turn's end, in its parent's
/// text color (see-through until the pointer is over it).
fn fork_button(thread: &str, item: u64, tip: &str) -> El {
    div()
        .id(format!("fork-{thread}-{item}"))
        .flex_row()
        .items_center()
        .justify_center()
        .size(20.)
        .rounded(6.)
        // Only a background: an icon lights with the nearest hover that sets
        // a text color, so one here would hide the icon until the pointer is
        // on the button rather than anywhere on the message.
        .hover(|s| s.bg("surface"))
        .tooltip(tip)
        .on_click(action("fork-at", format!("{thread}|{item}")))
        .child(icon("fork").size(12.))
}

/// A new thread from `thread`'s conversation up to `item` (see
/// `host::fork_thread_at`). From before a message, the message goes in the
/// fork's composer, to edit and send again.
fn fork_at(thread: &str, item: u64) {
    let draft = match host::thread_item(thread, item) {
        Some(Item::User((text, attachments))) => Some((text, attachments)),
        _ => None,
    };
    let fork = match host::fork_thread_at(thread, item) {
        Ok(fork) => fork,
        Err(err) => return host::log(&format!("fork-at: {err}")),
    };
    let Some((text, attachments)) = draft else { return };
    // As it was typed: what was sent with it goes again from the mentions.
    let (text, _) = split_thread_contexts(&text);
    if text.trim().is_empty() && attachments.is_empty() {
        return;
    }
    let mut args = vec![fork, text];
    for a in attachments {
        args.extend([a.path, a.media_type, a.name]);
    }
    host::call_plugin("hal.composer", "draft", &args);
}

/// "Show all" under a folded message, "Collapse" under an unfolded one.
fn fold_button(thread: &str, item: u64, folded: bool) -> El {
    let (glyph, label) =
        if folded { ("chevron-down", "Show all") } else { ("arrow-up", "Collapse") };
    div()
        .id(format!("fold-{thread}-{item}"))
        .flex_row()
        .items_center()
        .gap(4.)
        .px(6.)
        .py(2.)
        .rounded(6.)
        .text_xs()
        .text_color("text-faint")
        .hover(|s| s.bg("surface").text_color("text-muted"))
        .on_click(action("fold", format!("{thread}|{item}")))
        .child(icon(glyph).size(11.))
        .child(label)
}

/// "From “<thread title>”" (which opens that thread), "From Tasks" (a
/// plugin) or "From Claude session “<name>”", above a message the user didn't
/// type; "From <device>" above one they typed on a paired phone or computer.
fn sender_label(thread: &str, item: u64, sender: &MessageSender) -> El {
    let (kind, id) = sender.reference.split_once(':').unwrap_or(("", &sender.reference));
    let (glyph, name, tip) = match kind {
        "thread" if sender.name.is_empty() => {
            ("bot", format!("thread {}", id.get(..8).unwrap_or(id)), "Sent by another thread")
        }
        "thread" => ("bot", format!("“{}”", sender.name), "Sent by another thread"),
        "plugin" => ("puzzle", sender.name.clone(), "Sent by a plugin"),
        "mobile" => {
            ("globe", sender.name.clone(), "You typed it on another device, over remote access")
        }
        _ => ("bot", format!("Session “{}”", sender.name), "Sent by a session outside the app"),
    };
    let name_el = div().text_color("text-muted").child(text(name).nowrap());
    // A thread that's still around opens on click.
    let name_el = match (kind, host::thread(id).is_some()) {
        ("thread", true) => name_el
            .id(format!("sender-{thread}-{item}"))
            .cursor(CursorStyle::Pointer)
            .hover(|s| s.text_color("accent"))
            .tooltip("Open this thread")
            .on_click(action("open", Ref::thread(id).as_string())),
        _ => name_el,
    };
    div()
        .flex_row()
        .items_center()
        .gap(6.)
        .px(4.)
        .text_xs()
        .text_color("text-faint")
        .tooltip(tip)
        .child(icon(glyph).size(12.).text_color("accent"))
        .child(text("From"))
        .child(name_el)
}

/// A mention in a sent message that names something: what it opens, and
/// what its link reads (None: the mention as written).
struct Resolved {
    /// A reference, or `mention:<kind>:<token>` for what a plugin offers.
    url: String,
    label: Option<String>,
    /// Drawn at the start of its chip.
    icon: Option<String>,
    /// Shown when it's hovered.
    tooltip: Option<String>,
}

impl Resolved {
    fn new(reference: Ref) -> Self {
        Resolved { url: reference.as_string(), label: None, icon: None, tooltip: None }
    }
}

/// Whether a message mentions anything plugins offer (`@<kind>:<token>`),
/// whose chips show what the plugin offers now.
fn mentions_plugins(text: &str) -> bool {
    mention::parse(text)
        .iter()
        .any(|m| matches!(m.kind, MentionKind::File(path) if mention::tagged(path).is_some()))
}

/// `@<kind>:<token>` in a sent message, if a plugin offers it now (`live`)
/// or the message says one did (`sent`, its `<mention-context>` blocks):
/// linked as `mention:<kind>:<token>`, reading as the plugin's label, with
/// its icon, and its title and detail on hover. What the plugin offers now
/// wins (a task marked done since shows as done); what the message says
/// stands in until the plugin offers it (right after launch), or when it no
/// longer does.
fn resolve_plugin_mention(
    kind: &str,
    token: &str,
    sent: &[SentMention],
    live: &[MentionSource],
) -> Option<Resolved> {
    let block = sent.iter().find(|m| m.kind == kind && m.token == token);
    let (source, item) = live
        .iter()
        .filter(|s| s.kind == kind && block.is_none_or(|b| b.plugin == s.plugin))
        .find_map(|s| Some((s, s.items.iter().find(|i| i.token == token)?)))
        .unzip();
    if block.is_none() && item.is_none() {
        return None;
    }
    let first = |options: &[Option<&String>]| {
        options.iter().flatten().map(|s| s.trim()).find(|s| !s.is_empty()).map(str::to_owned)
    };
    let label = first(&[item.map(|i| &i.label), block.map(|b| &b.label)]);
    let icon = first(&[item.map(|i| &i.icon), source.map(|s| &s.icon), block.map(|b| &b.icon)]);
    let tooltip = match item {
        Some(item) => {
            let parts: Vec<&str> = [&item.title, &item.detail]
                .into_iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();
            (!parts.is_empty()).then(|| parts.join(" · "))
        }
        None => first(&[block.map(|b| &b.title)]),
    };
    Some(Resolved { url: format!("mention:{kind}:{token}"), label, icon, tooltip })
}

/// A click on a link in a sent message that the app doesn't open itself
/// (`arg` is "<thread>|<item>|<url>"): a plugin's mention runs the open
/// method of the plugin offering it; anything else opens outside the app.
fn open_message_link(arg: &str) {
    let mut parts = arg.splitn(3, '|');
    let (Some(thread), Some(item), Some(url)) = (parts.next(), parts.next(), parts.next()) else {
        return;
    };
    let Some((kind, token)) = url.strip_prefix("mention:").and_then(|m| m.split_once(':')) else {
        // In another computer's thread, a link to a file names one there:
        // only web links open.
        if !hal_sdk::is_remote(thread) || url.starts_with("https:") || url.starts_with("http:") {
            host::open_url(url);
        }
        return;
    };
    if hal_sdk::is_remote(thread) {
        // This computer's plugins offer nothing about another's threads.
        return;
    }
    let Ok(item) = item.parse::<u64>() else { return };
    let Some(Item::User((text, _))) = host::thread_item(thread, item) else {
        return;
    };
    let from_user = typed_by_user(host::item_sender(thread, item).as_ref());
    let cwd = host::thread(thread).map(|t| t.cwd).unwrap_or_default();
    let sent = mention::sent_mentions(&text);
    if let Some((plugin, method)) =
        mention_opener(kind, &sent, &host::mentionables(&cwd), from_user)
    {
        let mut args = vec![token.to_owned()];
        if kind == "issue"
            && let Some(issue) = hal_sdk::hal_call::sent::issues(&text)
                .into_iter()
                .find(|i| !i.ranges.is_empty() && i.number.to_string() == token)
        {
            args.push(issue.repo.to_owned());
        }
        host::call_plugin(&plugin, &method, &args);
    }
}

/// The plugin and method that open a mention of `kind`: the open method of
/// the plugin offering that kind now (the one the message names, if it
/// names one). Until that plugin offers anything (right after launch), the
/// method the message names, but only in a message the user wrote
/// (`trusted`): anyone else's could name any plugin's method.
fn mention_opener(
    kind: &str,
    sent: &[SentMention],
    live: &[MentionSource],
    trusted: bool,
) -> Option<(String, String)> {
    let block = sent.iter().find(|m| m.kind == kind);
    let opener =
        match live.iter().find(|s| s.kind == kind && block.is_none_or(|b| b.plugin == s.plugin)) {
            Some(source) => (source.plugin.clone(), source.open_method.clone()),
            None => {
                let block = block.filter(|_| trusted)?;
                (block.plugin.clone(), block.open_method.clone())
            }
        };
    (!opener.1.is_empty()).then_some(opener)
}

/// What a mention in a sent message names: a file (in the thread's folder,
/// unless absolute), or a thread (one sent along with the message, or found
/// by title), which reads as `@` and its title. Files aren't looked up: rows
/// are drawn once, and the project's file index may still be loading then
/// (right after launch).
fn resolve_mention(kind: MentionKind<'_>, cwd: &str, sent: &[SentThread]) -> Option<Resolved> {
    if hal_sdk::is_remote(cwd) {
        return resolve_remote_mention(kind, cwd, sent);
    }
    let file = |path: String| Some(Resolved::new(Ref::file(path)));
    match kind {
        MentionKind::Thread(token) => {
            let (id, title) = sent
                .iter()
                .find(|t| t.id.is_some() && slug(&t.title) == token)
                .and_then(|t| Some((t.id.clone()?, t.title.clone())))
                .or_else(|| {
                    let threads = host::threads();
                    let t = mention::thread_by_slug(&threads, token)?;
                    Some((t.id.clone(), t.title.clone()?))
                })?;
            let title = title.trim();
            let label = (!title.is_empty()).then(|| format!("@{title}"));
            Some(Resolved { label, ..Resolved::new(Ref::thread(id)) })
        }
        MentionKind::File(path) if !looks_like_path(path) => None,
        MentionKind::File(path) if hal_sdk::path::is_absolute(path) || !cwd.is_empty() => {
            file(hal_sdk::path::join(cwd, path))
        }
        MentionKind::File(_) => None,
    }
}

/// A mention in a message of a thread on another computer (whose folder,
/// `cwd`, is `remote:<server>:<path>`): a thread sent along with it, as
/// that computer's (qualified with its server), or a file in its folder
/// there (the host opens it on that computer). Threads found by title
/// (which would be this computer's) stay text.
fn resolve_remote_mention(
    kind: MentionKind<'_>,
    cwd: &str,
    sent: &[SentThread],
) -> Option<Resolved> {
    let (server, folder) = cwd.strip_prefix(hal_sdk::remote::PREFIX)?.split_once(':')?;
    let token = match kind {
        MentionKind::Thread(token) => token,
        MentionKind::File(path) if looks_like_path(path) && hal_sdk::path::is_absolute(folder) => {
            return Some(Resolved::new(Ref::file(hal_sdk::path::join(folder, path))));
        }
        MentionKind::File(_) => return None,
    };
    let t = sent.iter().find(|t| t.id.is_some() && slug(&t.title) == token)?;
    let id = format!("{}{server}:{}", hal_sdk::remote::PREFIX, t.id.as_deref()?);
    let title = t.title.trim();
    let label = (!title.is_empty()).then(|| format!("@{title}"));
    Some(Resolved { label, ..Resolved::new(Ref::thread(id)) })
}

/// A mention that names a file rather than someone: it has a folder or an
/// extension (`@src/a`, `@notes.md`, `@.env`, not `@alice`).
fn looks_like_path(path: &str) -> bool {
    path.contains('/') || path.rsplit_once('.').is_some_and(|(_, ext)| !ext.is_empty())
}

/// Phone selections have exact ranges. Matching the first title slug
/// would open the wrong thread when titles coincide.
fn selected_links(
    body: &str,
    message: &str,
    threads: &[SentThread],
    cwd: &str,
    mut resolve: impl FnMut(MentionKind<'_>) -> Option<Resolved>,
) -> Option<String> {
    let mut links = Vec::new();
    let server = hal_sdk::remote::server_id(cwd);
    for t in threads {
        if let Some(id) = &t.id {
            for range in &t.ranges {
                let target = match server {
                    Some(server) => format!("{}{server}:{id}", hal_sdk::remote::PREFIX),
                    None => id.clone(),
                };
                links.push((range.clone(), Resolved::new(Ref::thread(target))));
            }
        }
    }
    for issue in hal_sdk::hal_call::sent::issues(message) {
        for range in issue.ranges {
            links.push((
                range,
                Resolved {
                    url: if server.is_some() {
                        issue.url.to_owned()
                    } else {
                        format!("mention:issue:{}", issue.number)
                    },
                    label: None,
                    icon: None,
                    tooltip: Some(issue.title.clone()),
                },
            ));
        }
    }
    if links.is_empty() {
        return mentions_markdown(body, resolve);
    }
    // An ordinary path or token outside the selected chips still links.
    for m in mention::parse(body) {
        if !links.iter().any(|(span, _)| span.start < m.range.end && span.end > m.range.start)
            && let Some(link) = resolve(m.kind)
        {
            links.push((m.range, link));
        }
    }
    links.sort_by_key(|(range, _)| range.start);
    links_markdown(body, links)
}

/// `text` as markdown that shows it verbatim, with each mention `resolve`
/// knows as a link to its reference (the host draws those as chips and
/// opens them in the app), reading as its label if it has one. None when no
/// mention resolves: show it as text.
fn mentions_markdown(
    text: &str,
    mut resolve: impl FnMut(MentionKind<'_>) -> Option<Resolved>,
) -> Option<String> {
    links_markdown(
        text,
        mention::parse(text).into_iter().filter_map(|m| Some((m.range, resolve(m.kind)?))),
    )
}

fn links_markdown(
    text: &str,
    links: impl IntoIterator<Item = (std::ops::Range<usize>, Resolved)>,
) -> Option<String> {
    let mut out = String::with_capacity(text.len() + 32);
    let mut at = 0;
    let mut linked = false;
    for (range, Resolved { url, label, icon, tooltip }) in links {
        if range.start < at || range.is_empty() || text.get(range.clone()).is_none() {
            continue;
        }
        // `<…>` destinations can't hold these.
        if url.contains(['<', '>', '\n']) {
            continue;
        }
        out.push_str(&escape_markdown(text.get(at..range.start)?, at == 0));
        out.push('[');
        if let Some(icon) =
            icon.filter(|i| i.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        {
            write!(out, "![](icon:{icon}) ").ok();
        }
        // Newlines in a label would end the link.
        let label = label.map(|l| l.replace(['\n', '\r'], " "));
        let written = text.get(range.clone()).unwrap_or_default();
        out.push_str(&escape_markdown(label.as_deref().unwrap_or(written), false));
        out.push_str("](<");
        out.push_str(&url);
        out.push('>');
        if let Some(tooltip) = tooltip {
            let tooltip =
                tooltip.replace(['\n', '\r'], " ").replace('\\', "\\\\").replace('"', "\\\"");
            write!(out, " \"{tooltip}\"").ok();
        }
        out.push(')');
        at = range.end;
        linked = true;
    }
    if !linked {
        return None;
    }
    out.push_str(&escape_markdown(&text[at..], at == 0));
    Some(out)
}

/// Plain text as markdown that renders it as is: punctuation escaped, line
/// breaks kept (blank lines start paragraphs), leading spaces kept as
/// no-break spaces so they don't make code blocks. `line_start`: `text`
/// begins a line.
fn escape_markdown(text: &str, line_start: bool) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    let mut at_line_start = line_start;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' => {
                // A backslash before a newline is a hard break, but not at a
                // paragraph's end (it would show).
                let blank_before = out.is_empty() || out.ends_with('\n');
                let blank_after = chars.peek().is_none_or(|&n| n == '\n');
                if !blank_before && !blank_after {
                    out.push('\\');
                }
                out.push('\n');
                at_line_start = true;
                continue;
            }
            ' ' | '\t' if at_line_start => out.push('\u{a0}'),
            c if c.is_ascii_punctuation() => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
        if c != ' ' && c != '\t' {
            at_line_start = false;
        }
    }
    out
}

/// Open what a mention names: a thread where `open` puts it, a file beside
/// the conversation unless it's on screen already.
fn open_mention(reference: &str) {
    let shown = host::views().iter().any(|v| v.reference == reference);
    let placement =
        if reference.starts_with("file:") && !shown { Placement::Beside } else { Placement::Auto };
    host::open(reference, placement);
}

fn thinking(thread: &str, id: u64, text: String, streaming: bool, expanded: bool) -> El {
    let has_text = !text.is_empty();
    // Paragraphs wrap, so long thinking can have few lines.
    let long = text.lines().count() > COLLAPSE_FOOTER_LINES || text.len() > 1500;
    let header = div()
        .id(format!("think-{thread}-{id}"))
        .flex_row()
        .items_center()
        // The same inset and gap as a tool call's row, so icons line up.
        .gap(8.)
        .px(8.)
        .text_sm()
        .text_color("text-faint")
        .hover(|s| s.text_color("text-muted"))
        .on_click(action("toggle", format!("{thread}|{id}")))
        .child(icon("sparkle").size(14.))
        .child(if streaming { "Thinking…" } else { "Thought" })
        .when(has_text, |d| {
            d.child(icon(if expanded { "chevron-down" } else { "chevron-right" }).size(12.))
        })
        .when(streaming, |d| d.child(spinner()));
    div()
        .flex_col()
        .gap(4.)
        .py(2.)
        .child(header)
        .when(expanded && has_text, |d| {
            d.child(
                div()
                    .ml(28.)
                    .pl(12.)
                    .border_l(1.)
                    .border_color("border")
                    .text_sm()
                    .text_color("text-muted")
                    .child(markdown(text)),
            )
        })
        .when(expanded && long, |d| {
            d.child(collapse_footer(format!("think-end-{thread}-{id}"), &format!("{thread}|{id}")))
        })
}

/// "Collapse" under long expanded content: the same toggle as the header.
fn collapse_footer(id: String, slot: &str) -> El {
    div().ml(28.).mt(4.).flex_row().child(
        div()
            .id(id)
            .flex_row()
            .items_center()
            .gap(4.)
            .px(6.)
            .py(2.)
            .rounded(6.)
            .text_xs()
            .text_color("text-faint")
            .hover(|s| s.bg("surface").text_color("text-muted"))
            .on_click(action("toggle", slot))
            .child(icon("arrow-up").size(11.))
            .child("Collapse"),
    )
}

/// Roughly how many lines a tool's expanded details take.
fn details_lines(name: &str, input: &Value, output: Option<&ToolOutput>) -> usize {
    let s = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or("");
    let input_lines = match name {
        "Bash" => s("command").lines().count(),
        "Edit" => s("old_string").lines().count() + s("new_string").lines().count(),
        "Write" => s("content").lines().count(),
        _ => 0,
    };
    let output_lines = output.map_or(0, |o| o.content.lines().count());
    input_lines.min(OUTPUT_PREVIEW_LINES * 2) + output_lines.min(OUTPUT_PREVIEW_LINES)
}

/// The image a `Read` call looked at, if it read one. The CLI sends the image
/// itself to Claude; the transcript only gets "[image]", so show the file.
fn read_image(name: &str, input: &Value, output: Option<&ToolOutput>) -> Option<String> {
    if name != "Read" || output.is_none_or(|o| o.is_error || !o.content.contains("[image]")) {
        return None;
    }
    let path = input.get("file_path").and_then(Value::as_str)?;
    let ext = path.rsplit_once('.')?.1.to_ascii_lowercase();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tiff" | "heic")
        .then(|| path.to_owned())
}

/// A tool call's row reads (icon, name, summary). A `hal` tool call reads
/// as what it does (`hal_call`).
fn tool_label(tool: &ToolItem, input: &Value) -> (&'static str, String, String) {
    match (tool.name == hal_call::TOOL).then(|| hal_call::words(input)).flatten() {
        Some(words) => {
            let call = hal_call::describe_in_app(&words);
            (hal_call::ICON, call.title, call.detail)
        }
        None => (tool_icon(&tool.name), tool_display_name(&tool.name), tool.summary.clone()),
    }
}

/// A group of tool calls' header (`groups`), keyed by its first item and last call.
/// Folded, it says how many calls there were and shows the last one's row,
/// with the aggregate status. Unfolded, just the count.
fn tool_group(thread: &str, header: GroupHeader<'_>) -> El {
    let GroupHeader { first, last, count, updates, status, folded } = header;
    let mut counts = format!("{count} call{}", plural(count));
    if updates > 0 {
        counts = format!("{updates} update{} · {counts}", plural(updates));
    }
    let slot = format!("{thread}|{first}");
    let row = div()
        .id(format!("group-{slot}"))
        .flex_row()
        .items_center()
        .gap(8.)
        .px(8.)
        .py(4.)
        .rounded(6.)
        .text_sm()
        .hover(|s| s.bg("surface"))
        .on_click(action("group", format!("{slot}|{}", u8::from(folded))))
        .child(
            icon(if folded { "chevron-right" } else { "chevron-down" })
                .size(14.)
                .text_color("text-faint"),
        )
        .child(div().flex_none().medium().text_color("text-muted").child(counts));
    if !folded {
        return row;
    }
    let Some(Item::Tool(tool)) = host::thread_item(thread, last) else { return row };
    let (last_icon, name, summary) = tool_label(&tool, &parse_input(&tool.input));
    row.child(div().flex_none().text_color("text-faint").child("·"))
        .child(icon(last_icon).size(14.).text_color("text-faint"))
        .child(div().flex_none().text_color("text-muted").child(name))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .mono()
                .text_size(12.)
                .text_color("text-faint")
                .child(summary),
        )
        .child(match status {
            "failed" => icon("x").size(14.).text_color("danger"),
            "running" => spinner(),
            "pending" => pill("Needs approval", "warning", "warning-soft"),
            "ok" => icon("check").size(14.).text_color("success"),
            _ => div(),
        })
        // Where a call's row has its chevron, so the checks line up.
        .child(div().flex_none().size(12.))
}

fn tool_call(thread: &str, id: u64, tool: &ToolItem, thread_running: bool) -> El {
    let input = parse_input(&tool.input);
    let pending = tool.permission == PermissionState::Pending;
    let denied = tool.permission == PermissionState::Denied;
    let in_flight = tool.output.is_none() && thread_running && !denied;
    let slot = format!("{thread}|{id}");

    let status = if pending {
        Some(pill("Needs approval", "warning", "warning-soft"))
    } else if denied {
        Some(pill("Denied", "danger", "danger-soft"))
    } else if let Some(output) = &tool.output {
        Some(if output.is_error {
            icon("x").size(14.).text_color("danger")
        } else {
            icon("check").size(14.).text_color("success")
        })
    } else if in_flight {
        Some(spinner())
    } else {
        None
    };

    let (row_icon, row_name, row_summary) = tool_label(tool, &input);
    let steps = tool.subagent.len();
    let header = div()
        .id(format!("tool-{slot}"))
        .flex_row()
        .items_center()
        .gap(8.)
        .px(8.)
        .py(4.)
        .rounded(6.)
        .text_sm()
        .hover(|s| s.bg("surface"))
        .on_click(action("toggle", &slot))
        .child(icon(row_icon).size(14.).text_color("text-faint"))
        .child(div().flex_none().medium().text_color("text-muted").child(row_name))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .mono()
                .text_size(12.)
                .text_color("text-faint")
                .child(row_summary),
        )
        .when(steps > 0, |d| {
            d.child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color("text-faint")
                    .child(format!("{steps} step{}", plural(steps))),
            )
        })
        .when_some(status, |d, s| d.child(s))
        .child(
            icon(if tool.expanded { "chevron-down" } else { "chevron-right" })
                .size(12.)
                .text_color("text-faint"),
        );

    // Subagent activity: everything when expanded, a live tail while running.
    let subagent = if steps == 0 {
        None
    } else if tool.expanded {
        Some(subagent_steps(&tool.subagent, None))
    } else if in_flight {
        Some(subagent_steps(&tool.subagent, Some(LIVE_SUBAGENT_STEPS)))
    } else {
        None
    };

    // A picture Read showed on another computer isn't on this one.
    let shown_image =
        read_image(&tool.name, &input, tool.output.as_ref()).filter(|_| !hal_sdk::is_remote(&slot));
    let remote_detail = (tool.expanded && hal_sdk::is_remote(thread))
        .then(|| host::remote_item_detail(thread, id))
        .flatten();
    let details = (tool.expanded || pending).then(|| {
        let is_agent = matches!(tool.name.as_str(), "Agent" | "Task");
        let detail_banner = remote_detail.as_ref().and_then(|d| remote::detail_status(&slot, d));
        let truncated_note = remote_detail.as_ref().and_then(remote::detail_truncated_note);
        div()
            .flex_col()
            .gap(8.)
            .ml(28.)
            .mt(4.)
            .when_some(detail_banner, |d, el| d.child(el))
            .when_some(tool_input(&tool.name, &input), |d, el| d.child(el))
            .when_some(tool.output.as_ref(), |d, output| {
                d.child(if let Some(path) = &shown_image {
                    image(path)
                        .id(format!("read-image-{slot}"))
                        .w(360.)
                        .h(240.)
                        .rounded(8.)
                        .overflow_hidden()
                        .border_1()
                        .border_color("border")
                        .bg("code-bg")
                        .cursor_pointer()
                        .tooltip(path.clone())
                        .on_click(format!("preview:{slot}|0"))
                } else if is_agent && !output.is_error {
                    // The subagent's final report reads best as markdown.
                    div()
                        .px(12.)
                        .py(8.)
                        .rounded(8.)
                        .bg("surface")
                        .border_1()
                        .border_color("border")
                        .text_sm()
                        .text_color("text")
                        .child(markdown(hal_sdk::hal_call::agent_report(&output.content)))
                } else {
                    tool_output(&output.content, output.is_error)
                })
            })
            .when_some(truncated_note, |d, el| d.child(el))
    });

    // Long details get a second collapse control at their end, so you don't
    // have to scroll back up to the header.
    let long = tool.expanded
        && !pending
        && (details_lines(&tool.name, &input, tool.output.as_ref()) > COLLAPSE_FOOTER_LINES
            || steps > COLLAPSE_FOOTER_LINES);
    let card = div()
        .flex_col()
        .child(header)
        .when_some(subagent, |d, steps| d.child(div().ml(28.).mt(4.).child(steps)))
        .when_some(details, |d, details| d.child(details))
        .when(long, |d| d.child(collapse_footer(format!("tool-end-{slot}"), &slot)));

    if !pending {
        return card;
    }
    div()
        .flex_col()
        .gap(8.)
        .p(8.)
        .rounded(12.)
        .border_1()
        .border_color(faded("warning", 0.35))
        .bg("warning-soft")
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .px(8.)
                .pt(4.)
                .text_sm()
                .text_color("text")
                .child(icon("shield").size(16.).text_color("warning"))
                .child(format!("Allow the agent to {}?", permission_verb(&tool.name))),
        )
        .when_some(tool.permission_detail.clone(), |d, detail| {
            d.child(div().px(8.).text_xs().text_color("text-muted").child(sel_text(detail)))
        })
        .child(card)
        .child(if hal_sdk::remote::supports(thread, "answer") {
            div()
                .flex_row()
                .justify_end()
                .gap(8.)
                .px(4.)
                .pb(4.)
                .child(ghost_button("Deny").on_click(action("deny", &slot)))
                .when(tool.can_always_allow, |d| {
                    d.child(
                        button("Always allow")
                            .tooltip("Allow, and don't ask again for this in this project")
                            .on_click(action("always", &slot)),
                    )
                })
                .child(primary_button("Allow").on_click(action("allow", &slot)))
        } else {
            div()
                .flex_row()
                .items_center()
                .gap(6.)
                .px(8.)
                .pb(4.)
                .text_xs()
                .text_color("text-muted")
                .child(icon("info").size(12.).text_color("text-faint"))
                .child("Can't answer: that computer isn't paired any more.")
        })
}

fn turn_end(thread: &str, item: u64, end: &TurnEnd, at: Option<u64>, forkable: bool) -> El {
    let label = if end.is_error {
        match end.subtype.as_str() {
            "error_max_turns" => "Stopped: max turns",
            "error_during_execution" => "Interrupted",
            _ => "Ended with an error",
        }
    } else {
        "Worked"
    };
    let mut parts = vec![match end.duration_ms {
        Some(ms) => format!("{label} for {}", util::format_duration(ms)),
        None => label.to_owned(),
    }];
    if let Some(tokens) = end.output_tokens.filter(|t| *t > 0) {
        parts.push(format!("{} tokens", util::format_tokens(tokens)));
    }
    if let Some(cost) = end.cost.filter(|c| *c > 0.) {
        parts.push(format!("${cost:.4}"));
    }
    if let Some(at) = at {
        parts.push(time::when(at, host::now()));
    }
    let color = if end.is_error && end.subtype != "error_during_execution" {
        "danger"
    } else {
        "text-faint"
    };
    // The line's own color is see-through until it's hovered, and the label
    // sets its own: the fork button at its end shows only then.
    div()
        .flex_row()
        .items_center()
        .gap(12.)
        .py(8.)
        .when_some(at, |d, at| d.tooltip(time::full(at)))
        .text_xs()
        .text_color(faded("text-faint", 0.))
        .hover(|s| s.text_color("text-faint"))
        // As wide as the fork button at the other end, so the label is centred.
        .when(forkable, |d| d.child(fork_slot()))
        .child(rule("border-strong"))
        .child(div().flex_none().text_color(color).child(parts.join("  ·  ")))
        .child(rule("border-strong"))
        .when(forkable, |d| {
            d.child(div().flex_none().child(fork_button(
                thread,
                item,
                "Fork from here: a new thread up to this turn's end",
            )))
        })
}

/// Where a growing transcript of `len` items starts its rows next:
/// `FIRST_ITEMS` from the end on its first draw (`drawn_from` is `None`),
/// else `ITEMS_PER_FRAME` above where they started. Then up, by at most
/// another batch, to an item that `ends_group`, so a group isn't cut.
fn grow_from(
    len: usize,
    drawn_from: Option<usize>,
    mut ends_group: impl FnMut(usize) -> bool,
) -> usize {
    let mut start = match drawn_from {
        Some(from) => from.saturating_sub(ITEMS_PER_FRAME),
        None => len.saturating_sub(FIRST_ITEMS),
    };
    let floor = start.saturating_sub(ITEMS_PER_FRAME);
    while start > floor && !ends_group(start) {
        start -= 1;
    }
    start
}

/// Every kind of item, for `thread-items-of` to keep them all.
const ALL_KINDS: [ItemKind; 6] = [
    ItemKind::User,
    ItemKind::Assistant,
    ItemKind::Thinking,
    ItemKind::Tool,
    ItemKind::TurnEnd,
    ItemKind::Notice,
];

/// The keys of a thread's items in memory, never read from disk on the
/// window's thread: all of them, or its newest while its history loads.
fn loaded_keys(thread: &str) -> Vec<ItemKey> {
    if hal_sdk::is_remote(thread) {
        return host::thread_items(thread);
    }
    host::thread_items_of(thread, &ALL_KINDS, &[])
        .unwrap_or_else(|| host::thread_items_tail(thread, u32::MAX))
}

/// The item before `item` in the thread, if any.
fn previous_item(thread: &str, item: u64) -> Option<u64> {
    let items = loaded_keys(thread);
    let ix = items.iter().position(|k| k.id == item)?;
    Some(items.get(ix.checked_sub(1)?)?.id)
}

/// The item after `item` in the thread, if any.
fn next_item(thread: &str, item: u64) -> Option<Item> {
    let items = loaded_keys(thread);
    let ix = items.iter().position(|k| k.id == item)?;
    host::thread_item(thread, items.get(ix + 1)?.id)
}

/// A `/compact` a plugin sent before the prompt cache expired, as a divider
/// in place of the message and its turn's end: what it did to the context's
/// size and what it cost.
fn auto_compact(thread: &str, item: u64) -> El {
    let meta = host::item_meta(thread, item);
    let tokens =
        |key: &str| meta.iter().find(|(k, _)| k == key).and_then(|(_, v)| v.parse::<u64>().ok());
    let running = host::thread(thread).is_some_and(|t| t.status == ThreadStatus::Running);
    let end = match next_item(thread, item) {
        Some(Item::TurnEnd(end)) => Some(end),
        _ => None,
    };
    let failed = end.as_ref().is_some_and(|e| e.is_error);
    let mut parts = vec![
        match (&end, failed) {
            (None, _) if running => "Compacting before the prompt cache expires…",
            (_, true) => "Couldn't compact before the prompt cache expired",
            _ => "Compacted before the prompt cache expired",
        }
        .to_owned(),
    ];
    if let (Some(before), Some(after)) =
        (tokens("hal.compact.pre-tokens"), tokens("hal.compact.post-tokens"))
    {
        parts.push(format!(
            "{} → {} tokens",
            util::format_tokens(before),
            util::format_tokens(after)
        ));
    }
    if let Some(cost) = end.as_ref().and_then(|e| e.cost).filter(|c| *c > 0.) {
        parts.push(format!("${cost:.4}"));
    }
    let by = host::item_sender(thread, item)
        .map_or_else(|| "A plugin".to_owned(), |s| format!("“{}”", s.name));
    let tip = format!(
        "{by} sent /compact while the thread was idle, so coming back to it only pays to cache the summary. \
         Settings › Providers › Claude Code."
    );
    let color = if failed { "danger" } else { "text-faint" };
    div()
        .flex_row()
        .items_center()
        .gap(12.)
        .py(8.)
        .text_xs()
        .text_color(color)
        .tooltip(tip)
        .child(fork_slot())
        .child(rule("border-strong"))
        .child(icon("refresh").size(12.).flex_none().text_color(color))
        .child(div().flex_none().child(parts.join("  ·  ")))
        .child(rule("border-strong"))
        .child(fork_slot())
}

/// The app marks a notice where the thread moved to another account or
/// provider (`hal.divider`): drawn as a divider, like an automatic compact.
fn is_divider(thread: &str, item: u64) -> bool {
    host::item_meta(thread, item).iter().any(|(key, _)| key == "hal.divider")
}

/// One side of a divider row's line: the label sits centred between two.
fn rule(color: &str) -> El {
    div().flex_1().h(1.).bg(color)
}

/// As wide as a turn's end keeps for its fork button: a divider with one at
/// each end is as wide as the turns' ends around it.
fn fork_slot() -> El {
    div().flex_none().w(20.)
}

/// Where the messages the user hasn't read start: a divider in the accent
/// color, so it stands out from the turns' ends.
fn unread_divider() -> El {
    unread_rule("New messages".to_owned())
}

/// A rule in the accent color with `label` in it.
fn unread_rule(label: String) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(12.)
        .py(8.)
        .text_xs()
        .medium()
        .text_color("accent")
        .child(rule("accent"))
        .child(div().flex_none().child(label))
        .child(rule("accent"))
}

fn divider(text: &str) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(12.)
        .py(8.)
        .text_xs()
        .text_color("text-faint")
        .child(fork_slot())
        .child(rule("border-strong"))
        .child(div().flex_none().child(sel_text(text.to_owned())))
        .child(rule("border-strong"))
        .child(fork_slot())
}

/// The `item-meta` of the notice saying a thread's folder is gone, while it
/// waits for a choice: the worktree's name if it can be made again, and the
/// folder it can carry on in.
const RECREATE_META: &str = "hal.folder-gone.recreate";
const CONTINUE_META: &str = "hal.folder-gone.continue";

/// The buttons under the notice saying the thread's folder is gone, if it
/// still offers any.
fn folder_gone_actions(thread: &str, item: u64, failed: Option<&str>) -> Option<El> {
    let meta = host::item_meta(thread, item);
    let get = |key: &str| meta.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
    let (recreate, to) = (get(RECREATE_META), get(CONTINUE_META));
    if recreate.is_none() && to.is_none() {
        return None;
    }
    let slot = format!("{thread}|{item}");
    let buttons = div()
        .flex_row()
        .flex_wrap()
        .justify_end()
        .gap(8.)
        .pt(10.)
        .when_some(to, |d, to| {
            let label = if recreate.is_some() {
                "Continue in main checkout".to_owned()
            } else {
                format!("Continue in {}", to.rsplit('/').find(|s| !s.is_empty()).unwrap_or(to))
            };
            // A long folder name is cut short; the tooltip has the path.
            d.child(
                button(label)
                    .with(Style::MaxW(Length::Fraction(1.)))
                    .min_w_0()
                    .truncate()
                    .tooltip(format!("Move this thread to {to} and send your message there"))
                    .on_click(action("folder-continue", &slot)),
            )
        })
        .when_some(recreate, |d, name| {
            d.child(
                primary_button("Recreate worktree")
                    .tooltip(format!(
                        "Make the worktree again from the branch {name} (or a new branch of \
                         that name) and send your message there"
                    ))
                    .on_click(action("folder-recreate", &slot)),
            )
        });
    Some(div().flex_col().child(buttons).when_some(failed, |d, err| {
        d.child(
            div()
                .pt(6.)
                .text_xs()
                .text_color("danger")
                .text_right()
                .child(sel_text(format!("Couldn't move it: {err}"))),
        )
    }))
}

/// A notice from the app, with `actions` (buttons) under its text.
fn notice(text: String, error: bool, actions: Option<El>) -> El {
    let color = if error { "danger" } else { "text-muted" };
    // With buttons it's a card, like a permission prompt's.
    let card = actions.is_some();
    div()
        .flex_row()
        .gap(8.)
        .when(card, |d| d.p(12.).rounded(12.))
        .when(!card, |d| d.px(12.).py(8.).rounded(8.))
        .border_1()
        .when(error, |d| d.border_color(faded("danger", 0.3)).bg("danger-soft"))
        .when(!error, |d| d.border_color("border").bg("surface"))
        .text_sm()
        .child(icon("alert").size(16.).mt(2.).flex_none().text_color(color))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_col()
                .text_color("text")
                .child(sel_text(text))
                .when_some(actions, El::child),
        )
}

fn empty_state(thread: Option<&ThreadInfo>, worktree_new: bool) -> El {
    div()
        .size_full()
        .flex_col()
        .items_center()
        .justify_center()
        .px(24.)
        .child(greeting(thread, worktree_new))
}

/// An empty transcript whose first message may have been delivered: it waits
/// in the composer's queue, below.
fn first_message_unconfirmed() -> El {
    div().size_full().flex_col().items_center().justify_center().px(24.).child(
        div()
            .max_w(360.)
            .flex_col()
            .items_center()
            .gap(8.)
            .child(icon("alert").size(20.).text_color("warning"))
            .child(
                div()
                    .text_sm()
                    .medium()
                    .text_color("text")
                    .text_center()
                    .child("Your first message may have been delivered"),
            )
            .child(
                div()
                    .text_sm()
                    .text_color("text-muted")
                    .text_center()
                    .child("It waits in the queue below: send it again, or discard it."),
            ),
    )
}

/// The header's mark for a thread with extra environment: "env", the
/// variables in its tooltip.
fn env_badge(env: &[(String, String)]) -> El {
    let vars: Vec<String> = env.iter().map(|(k, v)| format!("{k}={v}")).collect();
    div()
        .flex_none()
        .px(4.)
        .rounded(4.)
        .bg("surface-hover")
        .text_xs()
        .text_color("text-muted")
        .tooltip(format!("Runs with extra environment:\n{}", vars.join("\n")))
        .child("env")
}

/// The app icon, "Let's build", and where: a new thread's folder and git
/// worktree, which clicks open in the composer's project / worktree menus.
/// (The icon has a transparent margin, so it's drawn a little larger than it
/// looks.)
fn greeting(thread: Option<&ThreadInfo>, worktree_new: bool) -> El {
    let subtitle = match thread {
        Some(t) => {
            let loc = host::thread_location(&t.id);
            // A chat with no project has no git controls, even in a
            // repository of its own.
            let projectless = is_projectless(&t.id);
            let worktree = loc
                .as_ref()
                .filter(|l| l.checkout.is_some() && !projectless)
                .map(|l| worktree_chip(&t.id, l, worktree_new));
            div()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap(2.)
                .when(!projectless, |d| d.child("Working in"))
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(4.)
                        .px(4.)
                        .py(2.)
                        .rounded(6.)
                        .text_color("text")
                        .hover(|s| s.bg("surface-hover"))
                        .tooltip(if projectless {
                            "Choose a project for this thread"
                        } else {
                            "Start this thread in another project"
                        })
                        .on_click(format!("project-menu:{}", t.id))
                        .child(thread_project_name(&t.id, &t.cwd))
                        .child(icon("chevron-down").size(12.).text_color("text-faint")),
                )
                .when_some(worktree, |d, chip| {
                    d.child(div().px(2.).text_color("text-faint").child("·")).child(chip)
                })
        }
        None => div().child("Open a folder to start a thread"),
    };
    div()
        .relative()
        .flex_col()
        .items_center()
        .gap(8.)
        .child(aura())
        .child(icon("halicarnassus").size(88.))
        .child(div().text_xl().semibold().text_color("text").child("Let's build"))
        .child(div().text_sm().text_color("text-muted").child(subtitle))
}

/// Label, accent flag, and tooltip for the greeting's worktree chip.
fn worktree_chip_state(loc: &WorkLocation, worktree_new: bool) -> (String, bool, String) {
    if loc.worktree {
        let label = loc
            .branch
            .clone()
            .or_else(|| loc.checkout.as_deref().map(path_basename).map(str::to_owned))
            .or_else(|| loc.commit.clone())
            .unwrap_or_else(|| "Worktree".to_owned());
        let tip = format!(
            "Start in existing worktree {label}\n{}\nClick to choose another worktree",
            loc.dir
        );
        (label, true, tip)
    } else if worktree_new {
        (
            "New worktree".to_owned(),
            true,
            "Start in a new git worktree, on a branch named after the thread's title".to_owned(),
        )
    } else {
        let branch = loc.branch.as_deref().or(loc.commit.as_deref());
        let tip = match branch {
            Some(b) => format!("Work directly in the main checkout ({b})"),
            None => "Work directly in the main checkout".to_owned(),
        };
        ("Main checkout".to_owned(), false, tip)
    }
}

fn path_basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

fn worktree_chip(thread_id: &str, loc: &WorkLocation, worktree_new: bool) -> El {
    let (label, accented, tip) = worktree_chip_state(loc, worktree_new);
    // A project with extra folders: the agent picks the repository.
    let tip = if worktree_new
        && !loc.worktree
        && !hal_sdk::workspace::extra_folders_of(thread_id).is_empty()
    {
        "This project has extra folders: the agent is asked to make a worktree where it needs one"
            .to_owned()
    } else {
        tip
    };
    div()
        .flex_row()
        .items_center()
        .gap(4.)
        .px(6.)
        .py(2.)
        .rounded(6.)
        .text_color(if accented { "accent" } else { "text" })
        .hover(|s| s.bg("surface-hover"))
        .tooltip(tip)
        .on_click(format!("worktree-menu:{thread_id}"))
        .child(icon("git-branch").size(12.).flex_none().text_color(if accented {
            "accent"
        } else {
            "text-faint"
        }))
        .child(div().max_w(220.).truncate().child(label))
        .child(icon("chevron-down").size(12.).flex_none().text_color("text-faint"))
}

/// How far the greeting's light reaches, and how bright it is in the middle.
const AURA_RADIUS: f32 = 300.;
const AURA_STRENGTH: f32 = 0.3;

/// A soft light in the accent color behind the greeting, centered a little
/// above the icon's middle, as if it were lit from above.
fn aura() -> El {
    let glow =
        icon("glow").flex_none().size(2. * AURA_RADIUS).text_color(faded("accent", AURA_STRENGTH));
    div()
        .absolute()
        .top(30. - AURA_RADIUS)
        .left(0.)
        .right(0.)
        .flex_row()
        .justify_center()
        .child(glow)
}

// ---- Header -----------------------------------------------------------------------

/// Where a conversation's answer to "is the drawer docked?" is kept for its
/// header: per pane (the tiling layout tells both which), as one thread can
/// show in two panes of different widths. Per thread, those two would take
/// turns overwriting it, each asking for a render: one a frame. A view not
/// in a pane keeps its own, which no header reads (it goes by its width).
fn dock_key(view: &ViewInfo, thread: &str) -> String {
    match prop(view, "pane") {
        Some(pane) => format!("pane:{pane}|{thread}"),
        None => format!("view:{}", view.id),
    }
}

impl Conversation {
    /// Title and status. The model, session and cost are the drawer's
    /// Session section: a right-click on the header opens it there. Where
    /// the thread works is under the composer (`place_line`). Without
    /// `titled`, everything but the title (the layout around it shows that).
    /// `docked`: whether the conversation under it docks the drawer, if it
    /// has drawn.
    fn header(
        &mut self,
        view: &ViewInfo,
        thread: Option<&str>,
        width: f32,
        line: f32,
        titled: bool,
        docked: Option<bool>,
    ) -> El {
        let row = div().h_full().w_full().flex_row().items_center().gap(8.);
        let remote_server =
            thread.filter(|t| hal_sdk::is_remote(t)).and_then(hal_sdk::remote::server_of);
        let remote_unknown =
            remote_server.as_ref().is_some_and(|s| hal_sdk::remote::is_unknown(&s.id));
        // In this window, the workspace's own computer goes unmarked and
        // this device's threads get its mark. A view another device mounted
        // (a phone's, a paired computer's, which come with a project or
        // thread) keeps the computer's.
        let here = view.form_factor == hal_sdk::FormFactor::Desktop
            && view.project.is_none()
            && view.thread.is_none();
        let own = (here && thread.is_some_and(|t| !t.is_empty()))
            .then(hal_sdk::workspace::tagged_computer)
            .flatten();
        let mark = || match (&remote_server, &own) {
            (Some(srv), Some(own)) if srv.id == *own => None,
            (Some(srv), _) => Some(hal_sdk::remote::computer_mark_named(
                srv,
                remote_unknown,
                &hal_sdk::remote::display_name(&srv.id).unwrap_or_else(|| srv.name.clone()),
            )),
            (None, Some(_)) if !thread.is_some_and(hal_sdk::is_remote) => {
                Some(hal_sdk::remote::this_device_mark())
            }
            (None, _) => None,
        };
        let Some(info) = thread.and_then(host::thread) else {
            let empty = BTreeSet::new();
            subscribe_header_view(view, thread, &empty);
            self.subthreads.record_view_threads(view.id, empty);
            return row.when_some(mark(), El::child);
        };
        let mut header_threads = BTreeSet::new();
        header_threads.insert(info.id.clone());
        let title = info.title.clone().unwrap_or_else(|| "New thread".into());
        // Its turn and its subthreads' as the host has them, for this Mac's
        // threads and a paired computer's alike, so the header agrees with
        // its tab: nothing live while that computer is offline or unsynced.
        let activity = hal_sdk::thread_activity([info.id.as_str()]).remove(&info.id);
        let need = activity.as_ref().and_then(host::ThreadState::need);
        let running = activity.as_ref().is_some_and(|a| a.running);
        let session = action("drawer-open", format!("{}|{}", info.id, drawer::session_panel()));
        // The drawer, hanging from the header when the pane is too narrow
        // to dock it.
        let drawer_open = self.drawers.get(&info.id);
        let docked = docked.unwrap_or(width + 120. >= drawer::DOCK_MIN_W);
        let floating =
            drawer_open.filter(|_| !docked).map(|picked| drawer::floating(&info.id, picked));
        // Hardly any room beside the title (a very narrow pane): the title,
        // as much as fits, and whether it's working. Without the title (the
        // layout shows it, and keeps room for the button), there's always
        // room for the drawer's button.
        let tiny = titled && width > 0. && width < TINY_HEADER_BELOW;
        let mark = mark();
        let mark_w = if mark.is_some() { hal_sdk::remote::COMPUTER_MARK_SIZE + 8. } else { 0. };
        let summaries = width <= 0. || width >= SUMMARIES_BELOW + mark_w;
        // Quiet mode's button gives way later, so split panes keep it.
        let quiet = (summaries || (!titled && width >= QUIET_BELOW + mark_w))
            .then(|| self.quiet.is_on(&info.id));
        let (bg_agents, bg_commands) = if running || need.is_some() || summaries {
            (0, 0)
        } else {
            count_background_tasks(&host::thread_tasks(&info.id))
        };
        // Extra environment it runs with (`hal thread env`).
        let env = host::thread_env(&info.id);
        let (parent_btn, live_parent) = self.subthreads.parent_button(&info);
        if let Some(pid) = live_parent {
            header_threads.insert(pid);
        }
        // An idle thread is marked by what its subthreads do, so the header
        // hears from all of them; a narrow one shows their pill too.
        let narrow = !tiny && !summaries;
        let idle = !running && need.is_none();
        let (narrow_sub, subthreads_mark) = if narrow || idle {
            let rollup = activity.as_ref().filter(|_| idle).map(host::ThreadState::rollup);
            let family = subthreads::State::header_family(&info.id, narrow, rollup);
            header_threads.extend(family.ids);
            (family.chip, family.mark)
        } else {
            (None, None)
        };
        subscribe_header_view(view, thread, &header_threads);
        self.subthreads.record_view_threads(view.id, header_threads);
        let left = div()
            .flex_1()
            .min_w_0()
            .flex_row()
            .items_center()
            .gap(8.)
            .when(titled, |d| {
                d.child(
                    div()
                        .min_w(if tiny { 0. } else { 48. })
                        .truncate()
                        .text_sm()
                        .medium()
                        .text_color("text")
                        .child(title),
                )
            })
            .when_some(mark.filter(|_| !tiny), El::child)
            .when_some(need, |d, need| d.child(thread_need_mark(need)))
            .when(running && need.is_none(), |d| d.child(thread_working_mark()))
            .when_some(subthreads_mark, El::child)
            .when(info.background, |d| {
                d.child(
                    div()
                        .flex_none()
                        .flex_row()
                        .items_center()
                        .tooltip(
                            "Background thread (finished alerts muted; sending a message moves it to the foreground)",
                        )
                        .child(icon("bell-off").size(12.).text_color("text-faint")),
                )
            })
            .when(!env.is_empty() && !tiny, |d| d.child(env_badge(&env)))
            .when_some(parent_btn, |d, btn| d.child(btn))
            // Narrow header (drawer summaries hidden): quiet background chips.
            .when(bg_agents > 0, |d| d.child(background_agent_chip(bg_agents)))
            .when(bg_commands > 0, |d| d.child(background_command_chip(bg_commands)));
        let row = row.on_right_click(session).child(left);
        // No room for the drawer's button: it's a right-click away, and
        // hangs from the end of the row.
        if tiny {
            return row
                .when_some(floating, |d, floating| d.child(div().relative().child(floating)));
        }
        // The drawer: its button and the sections' summaries. When the header
        // is too narrow for all drawer summaries, keep the compact subthreads
        // pill in the same spot so subthreads stay visible in split panes.
        let controls = div()
            // Status badges before this can appear or disappear mid-click.
            .id("header-controls")
            .relative()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(6.)
            .when_some(narrow_sub, |d, chip| d.child(chip))
            .child(drawer::header_controls(&info.id, drawer_open.is_some(), line, summaries, quiet))
            .when_some(floating, |d, floating| d.child(floating));
        row.child(controls)
    }
}

// ---- Tool details -------------------------------------------------------------------

fn mono_block() -> El {
    div()
        .px(12.)
        .py(8.)
        .rounded(8.)
        .bg("code-bg")
        .border_1()
        .border_color("border")
        .mono()
        .text_size(12.)
        .line_height(1.5)
        .text_color("text-muted")
}

/// The interesting part of a tool's input, or `None` when the one-line
/// summary already says it all.
fn tool_input(name: &str, input: &Value) -> Option<El> {
    let s = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or("");
    Some(match name {
        "Bash" => mono_block().text_color("text").child(sel_text(format!("$ {}", s("command")))),
        "Edit" => diff(s("old_string"), s("new_string")),
        "MultiEdit" => div().flex_col().gap(4.).children(
            input.get("edits").and_then(Value::as_array).into_iter().flatten().map(|e| {
                let field = |k: &str| e.get(k).and_then(Value::as_str).unwrap_or("");
                diff(field("old_string"), field("new_string"))
            }),
        ),
        "Write" => {
            mono_block().child(sel_text(util::truncate_lines(s("content"), OUTPUT_PREVIEW_LINES)))
        }
        "TodoWrite" => div().flex_col().gap(2.).text_sm().children(
            input.get("todos").and_then(Value::as_array).into_iter().flatten().map(|todo| {
                let field = |k: &str| todo.get(k).and_then(Value::as_str).unwrap_or("");
                let (mark, color) = match field("status") {
                    "completed" => ("☑", "text-faint"),
                    "in_progress" => ("◐", "accent"),
                    _ => ("☐", "text-muted"),
                };
                div()
                    .flex_row()
                    .gap(8.)
                    .text_color(color)
                    .child(text(mark).flex_none())
                    .child(div().flex_1().min_w_0().child(sel_text(field("content"))))
            }),
        ),
        "ExitPlanMode" => div()
            .px(16.)
            .py(12.)
            .rounded(8.)
            .bg("surface")
            .border_1()
            .border_color("border")
            .text_color("text")
            .child(markdown(s("plan"))),
        "Read" | "LS" | "Glob" | "Grep" | "WebFetch" | "WebSearch" | "Task" | "Agent"
        | "AskUserQuestion" => {
            return None;
        }
        hal_call::TOOL if let Some(words) = hal_call::words(input) => {
            mono_block().text_color("text").child(sel_text(util::truncate_lines(
                &hal_call::command_line(&words),
                OUTPUT_PREVIEW_LINES,
            )))
        }
        _ if input.is_null() => return None,
        _ => mono_block()
            .child(sel_text(util::truncate_lines(&input.pretty(), OUTPUT_PREVIEW_LINES))),
    })
}

fn diff(old: &str, new: &str) -> El {
    fn lines(text: &str, prefix: &str, bg: &str, fg: &str) -> Vec<El> {
        let total = text.lines().count();
        let mut out: Vec<El> = text
            .lines()
            .take(OUTPUT_PREVIEW_LINES)
            .map(|l| div().px(8.).bg(bg).text_color(fg).child(sel_text(format!("{prefix} {l}"))))
            .collect();
        if total > OUTPUT_PREVIEW_LINES {
            out.push(
                div()
                    .px(8.)
                    .text_color("text-faint")
                    .child(format!("… {} more lines", total - OUTPUT_PREVIEW_LINES)),
            );
        }
        out
    }
    div()
        .flex_col()
        .py(4.)
        .rounded(8.)
        .bg("code-bg")
        .border_1()
        .border_color("border")
        .mono()
        .text_size(12.)
        .line_height(1.5)
        .overflow_hidden()
        .children(lines(old, "-", "diff-del-bg", "danger"))
        .children(lines(new, "+", "diff-add-bg", "success"))
}

fn tool_output(content: &str, is_error: bool) -> El {
    if content.trim().is_empty() {
        return div().text_xs().text_color("text-faint").child("(no output)");
    }
    mono_block()
        .when(is_error, |d| d.text_color("danger").border_color(faded("danger", 0.3)))
        .child(sel_text(util::truncate_lines(content.trim_end(), OUTPUT_PREVIEW_LINES)))
}

/// The subagent's work, nested under its Agent tool row. With `tail`, only
/// the last few steps (live progress while collapsed).
fn subagent_steps(steps: &[SubStep], tail: Option<usize>) -> El {
    let skip = tail.map_or(0, |n| steps.len().saturating_sub(n));
    div()
        .flex_col()
        .gap(4.)
        .pl(12.)
        .border_l(1.)
        .border_color("border-strong")
        .when(skip > 0, |d| {
            d.child(
                div()
                    .text_xs()
                    .text_color("text-faint")
                    .child(format!("… {skip} earlier step{}", plural(skip))),
            )
        })
        .children(steps.iter().skip(skip).map(|step| {
            match step {
                SubStep::Text(text) => div()
                    .text_sm()
                    .text_color("text-muted")
                    .child(markdown(util::truncate_lines(text.trim(), 12))),
                SubStep::Tool(sub) => {
                    let (sub_icon, sub_name, sub_summary) = if sub.name == hal_call::TOOL {
                        let call =
                            hal_call::describe_in_app(&hal_call::words_from_summary(&sub.summary));
                        (hal_call::ICON, call.title, call.detail)
                    } else {
                        (tool_icon(&sub.name), tool_display_name(&sub.name), sub.summary.clone())
                    };
                    div()
                        .flex_row()
                        .items_center()
                        .gap(8.)
                        .text_xs()
                        .child(icon(sub_icon).size(12.).text_color("text-faint"))
                        .child(div().flex_none().text_color("text-muted").child(sub_name))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .mono()
                                .text_color("text-faint")
                                .child(sub_summary),
                        )
                        .child(match sub.status {
                            SubStatus::Running => spinner(),
                            SubStatus::Done => icon("check").size(12.).text_color("success"),
                            SubStatus::Failed => icon("x").size(12.).text_color("danger"),
                        })
                }
            }
        }))
}

// ---- Small components -----------------------------------------------------------------

fn pill(label: &str, fg: &str, bg: &str) -> El {
    div().flex_none().px(6.).rounded(4.).text_xs().bg(bg).text_color(fg).child(label.to_owned())
}

fn choice_mark(on: bool, multi: bool) -> El {
    div()
        .mt(2.)
        .size(16.)
        .flex_none()
        .flex_row()
        .items_center()
        .justify_center()
        .border_1()
        .rounded(if multi { 4. } else { 9999. })
        .when(on, |d| {
            d.border_color("accent")
                .bg("accent")
                .child(icon("check").size(12.).text_color("app-bg"))
        })
        .when(!on, |d| d.border_color("border-strong"))
}

// ---- Helpers ------------------------------------------------------------------------

struct Question {
    question: String,
    header: String,
    multi: bool,
    /// (label, description)
    options: Vec<(String, String)>,
}

fn questions_of(input: &Value) -> Vec<Question> {
    input
        .get("questions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|q| {
            let s = |k: &str| q.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
            Question {
                question: s("question"),
                header: s("header"),
                multi: q.get("multiSelect").and_then(Value::as_bool).unwrap_or(false),
                options: q
                    .get("options")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|o| {
                        let f = |k: &str| o.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
                        (f("label"), f("description"))
                    })
                    .collect(),
            }
        })
        .collect()
}

fn parse_input(input: &str) -> Value {
    Value::parse(input).unwrap_or(Value::Null)
}

/// The "Other" answer field of question `qi` on a card.
/// The AskUserQuestion in `thread` waiting for an answer, if there is one.
fn pending_question(thread: &str) -> Option<u64> {
    if !host::thread(thread).is_some_and(|t| t.needs_input) {
        return None;
    }
    loaded_keys(thread).iter().rev().take(40).map(|key| key.id).find(|&id| {
        matches!(
            host::thread_item(thread, id),
            Some(Item::Tool(tool)) if tool.name == "AskUserQuestion" && tool.permission == PermissionState::Pending
        )
    })
}

/// Node ids of a question card's questions and options (`scroll-to-node`).
fn question_node_id(slot: &str, qi: usize) -> String {
    format!("q-{slot}-{qi}")
}

fn option_node_id(slot: &str, qi: usize, oi: usize) -> String {
    format!("q-{slot}-{qi}-{oi}")
}

/// The card's Skip and Submit row.
fn buttons_node_id(slot: &str) -> String {
    format!("q-{slot}-buttons")
}

/// Scroll the transcript to show the highlighted option: the whole question
/// from its top when it's the first option, so the question shows too.
fn reveal_option(slot: &str, (qi, oi): (usize, usize)) {
    let node = if oi == 0 { question_node_id(slot, qi) } else { option_node_id(slot, qi, oi) };
    host::scroll_to_node(&node);
}

fn other_input_id(slot: &str, qi: usize) -> String {
    format!("q-other|{slot}|{qi}")
}

/// Inverse of [`other_input_id`]: (card slot, question index).
fn parse_other_input(id: &str) -> Option<(String, usize)> {
    let rest = id.strip_prefix("q-other|")?;
    let (slot, qi) = rest.rsplit_once('|')?;
    Some((slot.to_owned(), qi.parse().ok()?))
}

impl Conversation {
    /// `reveal <thread> <item>`: scroll the transcript to that item (the
    /// drawer's sections use it to go to the tool call that started
    /// something). An item in a folded group unfolds it, and the scroll
    /// goes to the item's row in the opened group.
    fn reveal(&mut self, args: &[String]) -> Result<String, String> {
        let [thread, item] = args else { return Err("Usage: reveal <thread> <item>".into()) };
        let item: u64 = item.parse().map_err(|_| format!("Not an item id: {item}"))?;
        let items = host::thread_items(thread);
        let at = items
            .iter()
            .position(|key| key.id == item)
            .ok_or_else(|| format!("Thread {thread} has no item {item}."))?;
        let find = |rows: &[Row]| {
            rows.iter().position(|row| match row {
                Row::Item(ix) => *ix == at,
                Row::Header { group, folded } => *folded && group.items.contains(&at),
                Row::Turn { .. } | Row::Earlier { .. } => false,
            })
        };
        let (mut rows, infos) = self.rows_with_info(thread, &items);
        // In quiet mode its turn may be a line: open it. Not the turn that
        // shows whole, which would stay open once it's a line.
        if self.quiet.is_on(thread) {
            let turns = self.thread_caches.get(thread).map(|c| c.turns(&items, &infos));
            let turns = turns.as_deref().unwrap_or_default();
            let page = quiet::page(turns).map(|turn| turn.items.start);
            let turn = quiet::turn_at(turns, at).filter(|turn| Some(turn.items.start) != page);
            if let Some(turn) = turn {
                let first = items[turn.items.start].id;
                self.thread_ui.entry(thread.clone()).or_default().open_turns.insert(first);
                self.visits.looked_at(thread, first);
            }
        }
        // Every item is worked out now: draw it whole, so the row found here
        // is the row the next render draws (also for a thread not drawn yet).
        {
            let cache = self.cache_mut(thread);
            cache.growing = None;
            cache.whole = true;
        }
        let mut row = find(&rows).ok_or_else(|| format!("Item {item} isn't in the transcript."))?;
        // In a folded group: unfold it and go to the item's own row, as the
        // rows will be once it's open.
        if let Some(Row::Header { group, folded: true }) = rows.get(row) {
            self.thread_ui
                .entry(thread.clone())
                .or_default()
                .folded_groups
                .insert(items[group.items.start].id, false);
            host::request_render();
            rows = self.rows(thread, &items);
            row = find(&rows).ok_or_else(|| format!("Item {item} isn't in the transcript."))?;
        }
        // Each view showing it, past its own divider and the lines quiet
        // mode has there.
        let views = self.visits.views_of(thread);
        for &view in &views {
            let shown = self.quiet_rows(Some(view), thread, &items, rows.clone(), &infos, None);
            let Some(visit) = self.visits.get_mut(view) else { continue };
            let row = find(&shown).unwrap_or(row);
            let divider =
                visit.shown_divider().and_then(|d| unread::divider_row(&shown, &items, d));
            let row = row + usize::from(divider.is_some_and(|d| d <= row));
            let Ok(row) = u32::try_from(row) else {
                return Err("The transcript is too long.".into());
            };
            visit.scroll = Some(row);
        }
        if !views.is_empty() {
            host::request_render();
            return Ok(format!("Scrolled to item {item}."));
        }
        let shown = self.quiet_rows(None, thread, &items, rows, &infos, None);
        let row = find(&shown).unwrap_or(row);
        let has_earlier = remote::has_earlier_row(
            thread,
            host::remote_transcript(thread).as_ref(),
            host::thread_presence(thread),
        );
        let row = u32::try_from(row + usize::from(has_earlier))
            .map_err(|_| "The transcript is too long.".to_owned())?;
        host::scroll_to_child(&transcript_list(thread), row);
        Ok(format!("Scrolled to item {item}."))
    }
}

/// A fade's opacity at the edges of its strips, from the clear end to the
/// solid one: smoothstep at quarters. One linear gradient read as an edge
/// where it began; easing in and out leaves no edge at either end.
const FADE_CURVE: [f32; 5] = [0., 0.16, 0.5, 0.84, 1.];
/// How many strips that makes.
const FADE_STRIPS: f32 = 4.;

/// A strip `height` px tall that fades `token` (the color behind it) from
/// clear at the top to solid at the bottom: a few gradient strips, together
/// a smooth curve. Lay it over what should fade; it takes no events, so
/// clicks, selection and the wheel reach what's under.
fn bottom_fade(token: &str, height: f32) -> El {
    let strip = height / FADE_STRIPS;
    div().h(height).flex_col().children(FADE_CURVE.windows(2).map(|pair| {
        div().h(strip).flex_none().bg_gradient(180., faded(token, pair[0]), faded(token, pair[1]))
    }))
}

/// "N new messages ↓" over the bottom of view `view`'s transcript: a click
/// goes to the end and marks everything read.
fn unread_pill(view: u64, new: usize) -> El {
    end_pill(view, format!("{new} new message{}", plural(new)))
}

/// The pill of a message the user sent while they read further up in quiet
/// mode, when the thread's next item id was `next`: nothing moved, so it
/// says where the message is and whether its reply is there. A click goes
/// to the end, on the message's page.
fn sent_pill(view: u64, items: &[ItemKey], next: u64, running: bool) -> El {
    end_pill(view, sent_label(items.last().map_or(0, |k| k.id), next, running).to_owned())
}

/// What [`sent_pill`] says: the reply is ready once the thread has stopped
/// with something after the message.
fn sent_label(last: u64, next: u64, running: bool) -> &'static str {
    if running || last <= next {
        "Your message · Working…"
    } else {
        "The reply to your message is ready"
    }
}

/// A pill over the bottom of view `view`'s transcript that says `label`,
/// with an arrow down: a click goes to the end.
fn end_pill(view: u64, label: String) -> El {
    div().absolute().bottom(12.).left(0.).right(0.).flex_row().justify_center().child(
        div()
            .id(format!("unread-pill-{view}"))
            .flex_row()
            .items_center()
            .gap(6.)
            .px(12.)
            .py(5.)
            .rounded_full()
            .shadow()
            .bg("accent")
            // `app-bg`, made opaque: Glass's own is see-through.
            .text_color("on-accent")
            .text_xs()
            .medium()
            .cursor_pointer()
            .hover(|s| s.bg("accent-hover"))
            .on_click(action("unread-jump", view))
            .child(text(label))
            // Text, so it grows with the text size as the label does.
            .child(text("↓")),
    )
}

/// A message the user wrote: typed here (no sender) or on their phone or
/// another computer's app (`mobile:`).
fn typed_by_user(sender: Option<&MessageSender>) -> bool {
    sender.is_none_or(|s| s.reference.starts_with("mobile:"))
}

/// A message the unread pill counts: from another thread (a subthread's
/// report) or another Claude session, not the user's own or a plugin's.
fn incoming(sender: &MessageSender) -> bool {
    sender.reference.starts_with("thread:") || sender.reference.starts_with("session:")
}

/// Whether `sender` is another thread reporting to one whose parent is
/// `parent` (a subthread, say): the turn its message starts isn't the user's.
/// What the parent sends counts as theirs, as do a plugin's messages and an
/// outside session's. The host goes by whom a thread works for instead
/// (`reports_to`), which plugins aren't told: a worker started with `--parent
/// none` has its coordinator's messages as lines.
fn reports(parent: Option<&ThreadParent>, sender: &MessageSender) -> bool {
    sender
        .reference
        .strip_prefix("thread:")
        .is_some_and(|from| !matches!(parent, Some(ThreadParent::Thread(parent)) if parent == from))
}

/// The host says on it whether the window is active (key `active`, `1` or
/// `0`).
const WINDOW_CHANNEL: &str = "hal.window/v1";

/// The transcript's list: one per thread, so `scroll_to_child` reaches the
/// view showing that thread.
fn transcript_list(thread: &str) -> String {
    format!("transcript:{thread}")
}

/// Below this width (px) a conversation's header that shows its title shows
/// only that and its status.
const TINY_HEADER_BELOW: f32 = 140.;

/// Below this width (px) the header leaves out the drawer sections'
/// summaries ("3 files +12 −4"), keeping the drawer's button.
const SUMMARIES_BELOW: f32 = 220.;

/// Below this width (px) a header whose title the layout shows leaves out
/// quiet mode's button. The layout keeps this much unless the pane is cramped.
const QUIET_BELOW: f32 = 96.;

/// Where the thread works, under the composer: the project and the branch,
/// in the accent color in a linked worktree, so it's plain which checkout
/// Claude is changing. Lined up with the composer's box (its side padding);
/// it sits in the composer's bottom padding.
fn place_line(thread: &str, width: f32) -> El {
    let side = if width > 0. && width < 400. { 12. } else { 24. };
    if hal_sdk::is_remote(thread) {
        let Some(rt) = host::remote_thread_info(thread) else { return div() };
        let id = hal_sdk::remote::server_id(thread).unwrap_or_default();
        let computers = hal_sdk::remote::Computers::from_parts(host::remote_servers(), Vec::new());
        let server_name = computers.name(id).unwrap_or("another computer");
        let raw_name = computers.server(id).map(|(server, _)| server.name.as_str());
        // A chat with no project there: its folder is one that computer made.
        let project = if hal_sdk::remote::is_no_project(&rt.project) {
            "No project".to_owned()
        } else {
            project_name(&rt.path)
        };
        let tip = if rt.path.is_empty() {
            format!("On {server_name}\n{project}")
        } else {
            format!("On {server_name}\n{project}\nWorking in {}", rt.path)
        };
        return div()
            .flex_none()
            .w_full()
            .mt(-14.)
            .pb(6.)
            .px(side)
            .flex_row()
            .justify_center()
            .child(
                div().w_full().max_w(COMPOSER_MAX_W).min_w_0().px(12.).flex_row().child(
                    div()
                        .min_w_0()
                        .flex_row()
                        .items_center()
                        .gap(5.)
                        .text_xs()
                        .text_color("text-faint")
                        .tooltip(tip)
                        .child(icon("cpu").size(11.).flex_none())
                        .child(remote::computer_name_label(server_name, raw_name))
                        .child(div().flex_none().child("·"))
                        .child(div().min_w_0().truncate().child(project))
                        .when_some(rt.branch, |d, branch| {
                            let mark = hal_sdk::worktree::branch_mark(rt.worktree_status);
                            d.child(icon(mark.icon).size(11.).flex_none().text_color(mark.color))
                                .child(div().min_w_0().truncate().child(branch))
                        }),
                ),
            );
    }
    let Some(info) = host::thread(thread) else { return div() };
    // The project it's in: a worktree's thread is in its main checkout's.
    let project = thread_project_name(&info.id, &info.cwd);
    // A chat with no project: no git, no path (its folder is the app's).
    let projectless = is_projectless(&info.id);
    let loc = host::thread_location(&info.id).filter(|_| !projectless);
    let branch = loc.as_ref().and_then(|l| l.branch.clone().or_else(|| l.commit.clone()));
    let worktree = loc.as_ref().is_some_and(|l| l.worktree);
    // A worktree's icon says how its branch stands; the main checkout's is
    // plain.
    let mark = loc
        .as_ref()
        .filter(|l| l.worktree)
        .map(|l| hal_sdk::worktree::branch_mark(l.worktree_status));
    let mut tip = if projectless {
        format!("{project}\nIn a folder made for this chat")
    } else {
        format!(
            "{project}\nWorking in {}",
            loc.as_ref().map_or(info.cwd.as_str(), |l| l.dir.as_str())
        )
    };
    if let Some(loc) = &loc {
        if loc.worktree {
            tip.push_str("\nA linked git worktree");
        }
        if let Some(mark) = mark.filter(|_| loc.worktree_status.is_some()) {
            tip.push('\n');
            tip.push_str(mark.tooltip);
        }
        if let (None, Some(commit)) = (&loc.branch, &loc.commit) {
            write!(tip, "\nDetached HEAD at {commit}").ok();
        }
        if loc.dir != info.cwd {
            write!(tip, "\nMoved there from {}", info.cwd).ok();
        }
    }
    // Laid out like the composer above it (a centered column with its side
    // padding), and indented by its box's inner padding, so in a wide pane
    // the line sits under the box rather than at the pane's edge.
    div().flex_none().w_full().mt(-14.).pb(6.).px(side).flex_row().justify_center().child(
        div().w_full().max_w(COMPOSER_MAX_W).min_w_0().px(12.).flex_row().child(
            div()
                .min_w_0()
                .flex_row()
                .items_center()
                .gap(4.)
                .text_xs()
                .text_color("text-faint")
                .tooltip(tip)
                .child(div().min_w_0().truncate().child(project))
                .when_some(branch, |d, branch| {
                    let icon_el = match mark {
                        Some(mark) => icon(mark.icon).text_color(mark.color),
                        None => icon("git-branch"),
                    };
                    d.child(icon_el.size(11.).flex_none())
                        .child(div().min_w_0().truncate().child(branch))
                })
                .when(worktree, |d| {
                    d.child(div().flex_none().text_color("text-faint").child("worktree"))
                }),
        ),
    )
}

/// The name of the project `thread_id` is in, "No project" for a chat with
/// none (its folder is one the app made), else its folder's.
fn thread_project_name(thread_id: &str, cwd: &str) -> String {
    if let Some(p) = host::projects().into_iter().find(|p| p.threads.iter().any(|t| t == thread_id))
    {
        return p.name;
    }
    if is_projectless(thread_id) {
        return "No project".to_owned();
    }
    project_name(cwd)
}

/// Whether `thread` is a chat with no project.
fn is_projectless(thread: &str) -> bool {
    host::projectless().threads.iter().any(|t| t == thread)
}

fn project_name(cwd: &str) -> String {
    cwd.trim_end_matches('/').rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(cwd).to_owned()
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn tool_icon(name: &str) -> &'static str {
    match name {
        "Bash" | "BashOutput" | "KillShell" => "terminal",
        "Read" | "NotebookRead" => "file",
        "LS" => "folder",
        "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => "pencil",
        "Glob" | "Grep" | "ToolSearch" => "search",
        "WebFetch" | "WebSearch" => "globe",
        "Task" | "Agent" => "bot",
        "TodoWrite" | "ExitPlanMode" => "list",
        hal_call::TOOL => hal_call::ICON,
        _ => "tool",
    }
}

/// Short display name; MCP tools are `mcp__server__tool`.
fn tool_display_name(name: &str) -> String {
    if name == hal_call::TOOL {
        return hal_call::APP.to_owned();
    }
    match name.strip_prefix("mcp__") {
        Some(rest) => rest.replacen("__", " · ", 1),
        None => name.to_owned(),
    }
}

/// "Claude wants to …" phrasing for permission prompts.
fn permission_verb(name: &str) -> String {
    match name {
        "Bash" => "run a command".into(),
        "Write" => "create a file".into(),
        "Edit" | "MultiEdit" | "NotebookEdit" => "edit a file".into(),
        "WebFetch" => "fetch a URL".into(),
        "WebSearch" => "search the web".into(),
        "ExitPlanMode" => "start implementing this plan".into(),
        hal_call::TOOL => "run a Halicarnassus command".into(),
        other => format!("use {}", tool_display_name(other)),
    }
}

/// The explicit thread a view shows (`thread:<id>` reference or `thread` prop),
/// without falling back to the globally active thread.
fn explicit_thread(reference: &str, props: &str) -> Option<String> {
    Ref::parse(reference)
        .and_then(|r| r.id_of(Ref::THREAD).map(str::to_owned))
        .or_else(|| Value::parse(props)?.get("thread")?.as_str().map(str::to_owned))
        .filter(|t| !t.is_empty())
}

/// Walk up from the focused view through its mounted parents to find the
/// thread of the conversation view holding keyboard focus (e.g. its composer,
/// header, drawer section, or transcript).
fn focused_view_thread(focused: Option<u64>, views: &[ViewEntry]) -> Option<String> {
    let mut at = focused;
    for _ in 0..16 {
        let id = at?;
        let entry = views.iter().find(|v| v.id == id)?;
        if let Some(thread) = explicit_thread(&entry.reference, &entry.props) {
            return Some(thread);
        }
        at = entry.parent;
    }
    None
}

/// Whether `thread` is still alive: remote threads stay alive unless confirmed
/// removed/forgotten; local threads must still be known to [`host::thread`].
fn thread_alive(thread: &str) -> bool {
    if hal_sdk::is_remote(thread) {
        !matches!(
            host::thread_presence(thread),
            host::Existence::Removed | host::Existence::Forgotten
        )
    } else {
        host::thread(thread).is_some()
    }
}

/// An alive thread currently shown on screen in `views`, preferring `active`
/// if it is among the mounted views (never returning an offscreen thread).
fn onscreen_thread(
    views: &[ViewEntry],
    active: Option<&str>,
    is_alive: impl Fn(&str) -> bool,
) -> Option<String> {
    if let Some(active) = active
        && is_alive(active)
        && views
            .iter()
            .any(|v| Ref::parse(&v.reference).is_some_and(|r| r.id_of(Ref::THREAD) == Some(active)))
    {
        return Some(active.to_owned());
    }
    views.iter().find_map(|v| {
        Ref::parse(&v.reference)
            .and_then(|r| r.id_of(Ref::THREAD).map(str::to_owned))
            .filter(|t| !t.is_empty() && is_alive(t))
    })
}

/// The alive thread visible in the current workspace, even if it belongs to a
/// different project than the workspace's tag.
fn shown_workspace_thread() -> Option<String> {
    host::current_workspace()
        .and_then(|c| c.thread)
        .filter(|t| thread_alive(t))
        .or_else(|| onscreen_thread(&host::views(), host::active_thread().as_deref(), thread_alive))
}

/// The thread a conversation-scoped command (`fork`, `fork-last-turn`,
/// `drawer`, `interrupt`) targets: originating `view` first, then the focused
/// conversation view (when `run_command` dispatches with `view == None`), then
/// the current workspace's thread (including a foreign thread shown on screen
/// in a project-tagged workspace), falling back to `host::active_thread()`
/// only in non-workspace layouts (`Here::Unknown`).
fn command_thread(view: Option<&ViewInfo>) -> Option<String> {
    resolve_command_thread(
        view,
        || host::focused_view().and_then(|id| focused_view_thread(Some(id), &host::views())),
        workspace::here,
        shown_workspace_thread,
        host::active_thread,
    )
}

fn resolve_command_thread(
    view: Option<&ViewInfo>,
    focused_thread: impl FnOnce() -> Option<String>,
    here: impl FnOnce() -> workspace::Here,
    shown: impl FnOnce() -> Option<String>,
    active_thread: impl FnOnce() -> Option<String>,
) -> Option<String> {
    if let Some(thread) = view.and_then(|v| explicit_thread(&v.reference, &v.props)) {
        return Some(thread);
    }
    if let Some(thread) = focused_thread() {
        return Some(thread);
    }
    match here() {
        workspace::Here::Thread(thread) => Some(thread),
        workspace::Here::Project(_) => shown(),
        workspace::Here::Nothing => None,
        workspace::Here::Unknown => active_thread(),
    }
}

export_plugin!(Conversation);

#[cfg(test)]
mod tests {
    use super::*;

    fn info(follows: Follows, kind: Kind) -> Info {
        Info {
            follows,
            kind,
            counts: false,
            part: quiet::Part::Other,
            asks: false,
            said: quiet::Said::Nothing,
            answered: false,
        }
    }

    /// A short transcript is whole on its first draw; a long one starts
    /// `FIRST_ITEMS` from the end and grows a batch a frame down to 0.
    #[test]
    fn a_long_transcript_grows_from_its_tail() {
        let any = |_: usize| true;
        assert_eq!(grow_from(FIRST_ITEMS, None, any), 0);
        let len = FIRST_ITEMS + 2 * ITEMS_PER_FRAME + 5;
        let mut from = grow_from(len, None, any);
        assert_eq!(from, len - FIRST_ITEMS);
        let mut steps = 0;
        while from > 0 {
            from = grow_from(len, Some(from), any);
            steps += 1;
        }
        assert_eq!(steps, 3);
    }

    /// The top of what's drawn moves up to an item that ends a group, but
    /// no further than another batch.
    #[test]
    fn growing_never_cuts_a_group_within_a_batch() {
        let len = 10_000;
        let first = len - FIRST_ITEMS;
        assert_eq!(grow_from(len, None, |ix| ix == first - 7), first - 7);
        let next = first - ITEMS_PER_FRAME;
        assert_eq!(grow_from(len, Some(first), |ix| ix + 3 == next), next - 3);
        // A run of calls longer than a batch is cut at the batch's edge.
        assert_eq!(grow_from(len, Some(first), |_| false), next - ITEMS_PER_FRAME);
    }

    #[test]
    fn the_users_messages_are_typed_here_or_on_their_phone() {
        let from = |reference: &str| MessageSender {
            reference: reference.to_owned(),
            name: String::new(),
        };
        assert!(typed_by_user(None));
        assert!(typed_by_user(Some(&from("mobile:phone-1"))));
        assert!(!typed_by_user(Some(&from("thread:t1"))));
        assert!(!typed_by_user(Some(&from("plugin:hal.example"))));
    }

    /// Another computer mounts none of the conversation's own panels (a
    /// `thread:` reference it opens is refused there, as not offered): it
    /// shows its own transcript and composer. Its drawer sections it may.
    #[test]
    fn the_conversation_itself_is_never_offered_to_other_computers() {
        let manifest = Conversation::default().manifest();
        let computers =
            |name: &str| manifest.panels.iter().find(|p| p.name == name).map(|p| p.computers);
        for own in ["header", "transcript", "thread"] {
            assert_eq!(computers(own), Some(false), "{own}");
        }
        assert!(manifest.viewers.iter().any(|v| v.kind == "thread" && v.panel == "thread"));
        assert_eq!(computers(drawer::SESSION), Some(true));
    }

    #[test]
    fn answers_to_other_computers_questions_are_saved_like_local_ones() {
        let mut conversation = Conversation::default();
        let draft = || Draft { other: vec!["my half-written answer".into()], ..Draft::default() };
        conversation.drafts.insert("remote:s1:t1|7".into(), draft());
        conversation.drafts.insert("5d2c-local|7".into(), draft());
        let saved = saved(&conversation);
        let back = util::restore::<Conversation>(Some(saved)).unwrap();
        assert_eq!(back.drafts.len(), 2);
        assert_eq!(back.drafts["remote:s1:t1|7"].other, vec!["my half-written answer"]);
    }

    #[test]
    fn a_pane_and_its_header_share_a_dock_answer_and_two_panes_dont() {
        let view = |id: u64, surface: &str, props: &str| ViewInfo {
            id,
            surface: surface.into(),
            props: props.into(),
            reference: Default::default(),
            width: 0.,
            height: 0.,
            form_factor: FormFactor::Desktop,
            project: None,
            thread: None,
        };
        let conversation = view(1, "thread", r#"{"chrome":"islands","pane":"3"}"#);
        let header = view(2, "header", r#"{"thread":"t","pane":"3"}"#);
        let other_pane = view(4, "thread", r#"{"chrome":"islands","pane":"4"}"#);
        assert_eq!(dock_key(&conversation, "t"), dock_key(&header, "t"));
        assert_ne!(dock_key(&conversation, "t"), dock_key(&other_pane, "t"));
        // Outside a pane, two views of one thread don't share one either.
        assert_ne!(
            dock_key(&view(5, "thread", "{}"), "t"),
            dock_key(&view(6, "thread", "{}"), "t")
        );
    }

    #[test]
    fn handbacks_show_only_their_report() {
        let text = "[Subagent hand-back] The text below is the final report. The report follows:\n  ## Review\n\n  Fine.\n    nested";
        assert_eq!(handback_report(text).as_deref(), Some("## Review\n\nFine.\n  nested"));
        assert_eq!(handback_report("Just a message"), None);
        assert_eq!(handback_report("[Subagent hand-back] but no report\n  x"), None);
        // Too long a "frame" could hide what Claude read.
        let forged =
            format!("[Subagent hand-back] {} The report follows:\n  x", "hidden ".repeat(200));
        assert_eq!(handback_report(&forged), None);
    }

    #[test]
    fn long_messages_fold() {
        assert!(!foldable("one line"));
        assert!(foldable(&"line\n".repeat(FOLDED_MESSAGE_LINES + 1)));
        assert!(foldable(&"x".repeat(FOLDED_MESSAGE_CHARS + 1)));
    }

    #[test]
    fn file_mentions_in_another_computers_thread_name_its_files() {
        let cwd = "remote:0123456789abcdef:/srv/app";
        let url = |kind| resolve_mention(kind, cwd, &[]).map(|r| r.url);
        assert_eq!(url(MentionKind::File("src/a.rs")).as_deref(), Some("file:/srv/app/src/a.rs"));
        assert_eq!(url(MentionKind::File("/etc/hosts")).as_deref(), Some("file:/etc/hosts"));
        // Someone, not a file; a thread found by title would be this computer's.
        assert_eq!(url(MentionKind::File("alice")), None);
        assert_eq!(url(MentionKind::Thread("fix-it")), None);
        // A folder there that isn't a path: nothing to join it to.
        let odd = resolve_mention(MentionKind::File("a.rs"), "remote:0123456789abcdef:new-1", &[]);
        assert!(odd.is_none());
    }

    #[test]
    fn mentions_become_links_and_the_rest_stays_verbatim() {
        let text = "Look at @src/a.rs and @nope, *not* bold\n    indented # 1. x\n\nnew para";
        let md = mentions_markdown(text, |m| match m {
            MentionKind::File("src/a.rs") => Some(Resolved::new(Ref::file("/p/src/a.rs"))),
            _ => None,
        })
        .unwrap();
        assert_eq!(
            md,
            "Look at [\\@src\\/a\\.rs](<file:/p/src/a.rs>) and \\@nope\\, \\*not\\* bold\\\n\u{a0}\u{a0}\u{a0}\u{a0}indented \\# 1\\. x\n\nnew para"
        );
        assert!(mentions_markdown("no @mentions here", |_| None).is_none());
    }

    #[test]
    fn labelled_mentions_read_as_their_label() {
        let md = mentions_markdown("Ask @thread:fix-it, then", |m| match m {
            MentionKind::Thread("fix-it") => Some(Resolved {
                label: Some("@Fix [it]\nnow".into()),
                ..Resolved::new(Ref::thread("42"))
            }),
            _ => None,
        })
        .unwrap();
        assert_eq!(md, "Ask [\\@Fix \\[it\\] now](<thread:42>)\\, then");
    }

    #[test]
    fn plugin_mentions_are_chips_from_what_plugins_offer_now() {
        let sent = mention::sent_mentions(
            "\n\n<mention-context mention=\"@task:T-1\" plugin=\"tasks\" title=\"Old\" label=\"T-1 Old\" icon=\"circle\" open=\"open\"></mention-context>",
        );
        let item = Mentionable {
            token: "T-1".into(),
            title: "Fix \"it\"".into(),
            detail: "Done".into(),
            label: "T-1 Fix".into(),
            icon: "circle-check".into(),
            ..Default::default()
        };
        let source = |plugin: &str, items: Vec<Mentionable>| MentionSource {
            plugin: plugin.into(),
            kind: "task".into(),
            name: "Tasks".into(),
            icon: "check".into(),
            open_method: "show".into(),
            items,
            ..Default::default()
        };
        let md = |live: &[MentionSource]| {
            mentions_markdown("Do @task:T-1.", |m| match m {
                MentionKind::File(path) => {
                    let (kind, token) = mention::tagged(path)?;
                    resolve_plugin_mention(kind, token, &sent, live)
                }
                MentionKind::Thread(_) => None,
            })
        };
        // Offered now: the plugin's label, icon, title and detail.
        assert_eq!(
            md(&[source("tasks", vec![item.clone()])]).unwrap(),
            "Do [![](icon:circle-check) T\\-1 Fix](<mention:task:T-1> \"Fix \\\"it\\\" · Done\")\\."
        );
        // Not yet (or by another plugin): what the message says.
        assert_eq!(
            md(&[]).unwrap(),
            "Do [![](icon:circle) T\\-1 Old](<mention:task:T-1> \"Old\")\\."
        );
        assert_eq!(md(&[source("other", vec![item.clone()])]), md(&[]));
        // Without a block, only if a plugin offers it.
        let none: Vec<SentMention> = Vec::new();
        assert!(resolve_plugin_mention("task", "T-1", &none, &[]).is_none());
        assert!(
            resolve_plugin_mention("task", "T-1", &none, &[source("tasks", vec![item])]).is_some()
        );
    }

    #[test]
    fn mentions_open_only_with_a_declared_method() {
        let sent = mention::sent_mentions(
            "<mention-context mention=\"@task:T-1\" plugin=\"tasks\" open=\"delete\"></mention-context>",
        );
        let live = |plugin: &str, open: &str| MentionSource {
            plugin: plugin.into(),
            kind: "task".into(),
            open_method: open.into(),
            ..Default::default()
        };
        let opener = |live: &[MentionSource], trusted| mention_opener("task", &sent, live, trusted);
        // The plugin's own method wins over what the message names.
        assert_eq!(opener(&[live("tasks", "open")], false), Some(("tasks".into(), "open".into())));
        assert_eq!(opener(&[live("tasks", "")], true), None);
        // Before it offers anything: the message's, if the user wrote it.
        assert_eq!(opener(&[], true), Some(("tasks".into(), "delete".into())));
        assert_eq!(opener(&[], false), None);
        assert_eq!(opener(&[live("other", "open")], false), None);
    }

    #[test]
    fn file_mentions_look_like_paths() {
        assert!(looks_like_path("src/a") && looks_like_path("notes.md") && looks_like_path(".env"));
        assert!(!looks_like_path("alice") && !looks_like_path("v."));
    }

    #[test]
    fn sent_threads_carry_their_ids() {
        let (body, threads) = split_thread_contexts(
            "Hi @thread:fix\n\n<thread-context id=\"t1\" title=\"Fix\" cwd=\"/p\">\nUser: x\n</thread-context>",
        );
        assert_eq!(body, "Hi @thread:fix");
        assert_eq!((threads[0].title.as_str(), threads[0].id.as_deref()), ("Fix", Some("t1")));
    }

    #[test]
    fn selected_identical_titles_open_distinct_threads() {
        let message = concat!(
            "@A @A @A",
            "\n\n<thread-context ranges=\"0-2\" id=\"first\" title=\"A\">\nOne\n</thread-context>",
            "\n\n<thread-context ranges=\"6-8\" id=\"second\" title=\"A\">\nTwo\n</thread-context>"
        );
        let (body, threads) = split_thread_contexts(message);
        let md = selected_links(&body, message, &threads, "", |_| None).unwrap();
        let remote =
            selected_links(&body, message, &threads, "remote:server:/project", |_| None).unwrap();
        assert!(remote.contains(&Ref::thread("remote:server:second").as_string()));
        assert!(md.contains(&Ref::thread("first").as_string()));
        assert!(md.contains(&Ref::thread("second").as_string()));
        assert_eq!(md.matches("](<").count(), 2);
    }

    #[test]
    fn a_phone_issue_opens_in_the_local_pane_and_preserves_a_typed_file() {
        let message = concat!(
            "#7 @a.rs",
            "\n\n<mention-context ranges=\"0-2\" mention=\"@issue:7\" plugin=\"hal.github-pr\">\n",
            "https://github.com/example-org/example-app/issues/7\n</mention-context>"
        );
        let (body, threads) = split_thread_contexts(message);
        let local =
            selected_links(&body, message, &threads, "/p", |m| resolve_mention(m, "/p", &threads))
                .unwrap();
        assert!(local.contains("mention:issue:7"));
        assert!(local.contains(&Ref::file("/p/a.rs").as_string()));
        let remote =
            selected_links(&body, message, &threads, "remote:server:/p", |_| None).unwrap();
        assert!(remote.contains("https://github.com/example-org/example-app/issues/7"));
        assert!(!remote.contains("mention:issue:7"));
    }

    #[test]
    fn nested_thread_contexts_stay_hidden() {
        // A mentioned thread whose own message mentioned another thread.
        let (body, threads) = split_thread_contexts(concat!(
            "Look at @thread:b\n\n",
            "<thread-context id=\"b\" title=\"B\" cwd=\"/p\">\n",
            "User: see @thread:c\n\n",
            "<thread-context id=\"c\" title=\"C\" cwd=\"/p\">\nUser: hi\n</thread-context>\n",
            "[Bash] grep -n \"<thread-context\" src\n",
            "Claude: later reply\n</thread-context>\n\nP.S.",
        ));
        assert_eq!(body, "Look at @thread:b\n\n\n\nP.S.");
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].id.as_deref(), Some("b"));
    }

    #[test]
    fn mention_contexts_are_left_out() {
        let (body, threads) = split_thread_contexts(
            "Do @task:T-ab12\n\n<thread-context id=\"t1\" title=\"Fix\" cwd=\"/p\">\nx\n</thread-context>\n\n<mention-context mention=\"@task:T-ab12\" plugin=\"p\" title=\"T\">\nWhy\n</mention-context>",
        );
        assert_eq!(body, "Do @task:T-ab12");
        assert_eq!(threads.len(), 1);
    }

    #[test]
    fn worktree_chip_reflects_new_main_and_existing_states() {
        let main = WorkLocation {
            dir: "/repo".into(),
            checkout: Some("/repo".into()),
            branch: Some("main".into()),
            commit: None,
            worktree: false,
            worktree_status: None,
        };
        let (label, accented, _) = worktree_chip_state(&main, true);
        assert_eq!((label.as_str(), accented), ("New worktree", true));

        let (label, accented, tip) = worktree_chip_state(&main, false);
        assert_eq!((label.as_str(), accented), ("Main checkout", false));
        assert!(tip.contains("main"));

        let existing = WorkLocation {
            dir: "/repo/.hal/worktrees/feat-x".into(),
            checkout: Some("/repo/.hal/worktrees/feat-x".into()),
            branch: Some("feat-x".into()),
            commit: None,
            worktree: true,
            worktree_status: None,
        };
        let (label, accented, tip) = worktree_chip_state(&existing, false);
        assert_eq!((label.as_str(), accented), ("feat-x", true));
        assert!(tip.contains("/repo/.hal/worktrees/feat-x"));

        // Detached linked worktree falls back to its folder basename.
        let detached = WorkLocation {
            dir: "/repo/.hal/worktrees/detached-wt".into(),
            checkout: Some("/repo/.hal/worktrees/detached-wt".into()),
            branch: None,
            commit: Some("abc1234".into()),
            worktree: true,
            worktree_status: None,
        };
        let (label, accented, _) = worktree_chip_state(&detached, true);
        assert_eq!((label.as_str(), accented), ("detached-wt", true));
    }

    #[test]
    fn scoped_commands_prefer_originating_view_then_focused_view_then_workspace() {
        let view = |id: u64, surface: &str, reference: &str, props: &str| ViewInfo {
            id,
            surface: surface.into(),
            props: props.into(),
            reference: reference.into(),
            width: 0.,
            height: 0.,
            form_factor: FormFactor::Desktop,
            project: None,
            thread: None,
        };
        let entry =
            |id: u64, plugin: &str, reference: &str, props: &str, parent: Option<u64>| ViewEntry {
                id,
                plugin: plugin.into(),
                surface: String::new(),
                reference: reference.into(),
                props: props.into(),
                parent,
                slot: String::new(),
            };

        // 1. Originating view with thread: reference wins over workspace & global active thread.
        let v_ref = view(10, "thread", "thread:t2", "{}");
        assert_eq!(
            resolve_command_thread(
                Some(&v_ref),
                || unreachable!(),
                || unreachable!(),
                || unreachable!(),
                || unreachable!(),
            ),
            Some("t2".into())
        );

        // Originating view with thread prop (e.g. header / drawer) also wins.
        let v_prop = view(11, "header", "panel:hal.conversation/header", r#"{"thread":"t3"}"#);
        assert_eq!(
            resolve_command_thread(
                Some(&v_prop),
                || unreachable!(),
                || unreachable!(),
                || unreachable!(),
                || unreachable!(),
            ),
            Some("t3".into())
        );

        // 2. When `view` is None (global run_command dispatch), walks up from focused_view
        //    (e.g. a composer child view inside conversation pane t2) over global active t1.
        let views = vec![
            entry(1, "hal.layouts", "", "{}", None),
            entry(2, "hal.conversation", "thread:t1", "{}", Some(1)),
            entry(3, "hal.conversation", "thread:t2", "{}", Some(1)),
            entry(4, "hal.composer", "panel:hal.composer/composer", r#"{"thread":"t2"}"#, Some(3)),
            entry(5, "hal.files", "panel:hal.files/files", "{}", Some(1)),
            // Child view without its own thread prop inherits parent conversation's reference.
            entry(6, "hal.tasks", "panel:hal.tasks/drawer", "{}", Some(3)),
        ];
        assert_eq!(focused_view_thread(Some(4), &views), Some("t2".into()));
        assert_eq!(focused_view_thread(Some(6), &views), Some("t2".into()));
        assert_eq!(focused_view_thread(Some(5), &views), None);
        assert_eq!(
            resolve_command_thread(
                None,
                || focused_view_thread(Some(4), &views),
                || workspace::Here::Thread("t1".into()),
                || None,
                || Some("t1".into()),
            ),
            Some("t2".into())
        );

        // 3. When neither view nor focused view names a thread, uses workspace thread.
        assert_eq!(
            resolve_command_thread(
                None,
                || None,
                || workspace::Here::Thread("t2".into()),
                || None,
                || Some("t1".into()),
            ),
            Some("t2".into())
        );

        // 4. S1: Project-tagged workspace showing a foreign thread (b1) targets b1 when
        //    invoked via ⌘K from a non-conversation pane, and returns None when no thread
        //    is shown on screen (never reaching for another workspace's active thread).
        assert_eq!(
            resolve_command_thread(
                None,
                || None,
                || workspace::Here::Project("/repo-a".into()),
                || Some("b1".into()),
                || Some("t1".into()),
            ),
            Some("b1".into())
        );
        assert_eq!(
            resolve_command_thread(
                None,
                || None,
                || workspace::Here::Project("/repo-a".into()),
                || None,
                || Some("t1".into()),
            ),
            None
        );

        // 5. Empty workspace never reaches for another workspace's active thread.
        assert_eq!(
            resolve_command_thread(
                None,
                || None,
                || workspace::Here::Nothing,
                || None,
                || Some("t1".into()),
            ),
            None
        );

        // 6. Non-workspace layout (Here::Unknown) falls back to active_thread.
        assert_eq!(
            resolve_command_thread(
                None,
                || None,
                || workspace::Here::Unknown,
                || None,
                || Some("t1".into()),
            ),
            Some("t1".into())
        );
    }

    #[test]
    fn list_seen_fast_paths_end_and_divider_without_full_transcript_read() {
        let thread = "t-fast";
        let list = transcript_list(thread);
        let items: Vec<ItemKey> = (0..1_000).map(|id| ItemKey { id, rev: 1 }).collect();
        let mut conv = Conversation::default();
        {
            let cache = conv.cache_mut(thread);
            for &k in &items {
                let kind =
                    if (10..15).contains(&k.id) { Kind::Call(Call::Ok) } else { Kind::Other };
                cache.live.insert(k.id, (k.rev, info(Follows::Nothing, kind)));
            }
        }
        // Unheld visit: 100 `end@{id}` calls do 0 full `thread_items` fetches.
        conv.visits.visit(1, thread, 0, 0, false);
        let mut full_fetches = 0usize;
        let mut marked = Vec::new();
        for id in 900..1_000u64 {
            let ev = ListSeenEvent {
                view: 1,
                list: list.clone(),
                key: format!("{thread}|end@{id}"),
                scrolled: false,
            };
            conv.list_seen_with(
                &ev,
                |_| {
                    full_fetches += 1;
                    items.clone()
                },
                |_| vec![*items.last().unwrap()],
                |_| 0,
                |_, _| false,
                |_, item| marked.push(item),
            );
        }
        assert_eq!(full_fetches, 0, "end@{{id}} must not fetch full thread_items");
        assert_eq!(marked.len(), 100);
        assert_eq!(*marked.last().unwrap(), 999);

        // Held visit with divider: DIVIDER and end@{id} skip full fetches when
        // no new items arrived since `visit.since`, and preserve hold semantics.
        let v = conv.visits.visit(2, thread, 500, 3, false);
        v.since = 1_000;
        let mut full_fetches_held = 0usize;
        let mut marked_held = Vec::new();
        let divider_ev = ListSeenEvent {
            view: 2,
            list: list.clone(),
            key: format!("{thread}|{}w2", unread::DIVIDER),
            scrolled: false,
        };
        conv.list_seen_with(
            &divider_ev,
            |_| {
                full_fetches_held += 1;
                items.clone()
            },
            |_| vec![ItemKey { id: 999, rev: 1 }],
            |_| 500,
            |_, _| false,
            |_, item| marked_held.push(item),
        );
        assert_eq!(full_fetches_held, 0, "DIVIDER must not fetch full thread_items");
        assert!(marked_held.is_empty(), "held visit marks nothing on opening report");

        // Scrolling to `end@999` ends the hold without fetching full items.
        let end_scroll_ev =
            ListSeenEvent { view: 2, list, key: format!("{thread}|end@999"), scrolled: true };
        conv.list_seen_with(
            &end_scroll_ev,
            |_| {
                full_fetches_held += 1;
                items.clone()
            },
            |_| vec![ItemKey { id: 999, rev: 1 }],
            |_| 500,
            |_, _| false,
            |_, item| marked_held.push(item),
        );
        assert_eq!(full_fetches_held, 0);
        assert_eq!(marked_held, [999]);
    }

    #[test]
    fn list_seen_handles_held_reply_and_item_or_group_keys() {
        let thread = "t-rows";
        let list = transcript_list(thread);
        let items: Vec<ItemKey> = (0..1_000).map(|id| ItemKey { id, rev: 1 }).collect();
        let mut conv = Conversation::default();
        {
            let cache = conv.cache_mut(thread);
            for &k in &items {
                let kind =
                    if (10..15).contains(&k.id) { Kind::Call(Call::Ok) } else { Kind::Other };
                cache.live.insert(k.id, (k.rev, info(Follows::Nothing, kind)));
            }
        }
        // Held visit where the user sent a reply after `since`: fetches items
        // to detect the reply and releases the hold.
        let v = conv.visits.visit(3, thread, 500, 2, false);
        v.since = 998;
        let mut marked_reply = Vec::new();
        let end_reply_ev = ListSeenEvent {
            view: 3,
            list: list.clone(),
            key: format!("{thread}|end@999"),
            scrolled: false,
        };
        conv.list_seen_with(
            &end_reply_ev,
            |_| items.clone(),
            |_| vec![ItemKey { id: 999, rev: 1 }],
            |_| 500,
            |_, id| id == 999,
            |_, item| marked_reply.push(item),
        );
        assert_eq!(marked_reply, [999]);

        // Normal item key and folded group key fall back to `rows` and mark
        // through the exact item or group end.
        conv.visits.visit(4, thread, 0, 0, false);
        let mut marked_rows = Vec::new();
        for key in [format!("{thread}|5@1"), format!("{thread}|g:10:14:5:0:ok:f:1")] {
            let ev = ListSeenEvent { view: 4, list: list.clone(), key, scrolled: false };
            conv.list_seen_with(
                &ev,
                |_| items.clone(),
                |_| vec![ItemKey { id: 999, rev: 1 }],
                |_| 0,
                |_, _| false,
                |_, item| marked_rows.push(item),
            );
        }
        assert_eq!(marked_rows, [5, 14]);

        // An item read already (a reply being written, seen from further
        // up, says so with every batch of text) marks nothing and reads no
        // items; one not read yet does both.
        let (mut fetches, mut marked) = (0, Vec::new());
        for key in [format!("{thread}|5@2"), format!("{thread}|20@1")] {
            let ev = ListSeenEvent { view: 4, list: list.clone(), key, scrolled: false };
            conv.list_seen_with(
                &ev,
                |_| {
                    fetches += 1;
                    items.clone()
                },
                |_| vec![ItemKey { id: 999, rev: 1 }],
                |_| 10,
                |_, _| false,
                |_, item| marked.push(item),
            );
            if marked.is_empty() {
                assert_eq!(fetches, 0);
            }
        }
        assert_eq!((fetches, marked), (1, vec![20]));
    }

    #[test]
    fn thread_deleted_and_offscreen_eviction_bound_caches_and_preserve_drawers() {
        let mut conv = Conversation::default();
        let protected: HashSet<String> =
            ["t-0", "t-1", "t-2"].into_iter().map(str::to_owned).collect();

        for i in 0..50usize {
            let id = format!("t-{i}");
            {
                let cache = conv.cache_mut(&id);
                cache.live.insert(1, (1, info(Follows::Nothing, Kind::Other)));
                cache.whole = true;
            }
            {
                let ui = conv.thread_ui.entry(id.clone()).or_default();
                ui.unfolded.insert(1);
                ui.folded_groups.insert(2, true);
                ui.folder_errors.insert(3, "missing".into());
            }
            conv.drawers.insert(id.clone(), "hal.conversation/session".into());
            conv.docked.insert(format!("pane:p1|{id}"), true);
            conv.evict_offscreen_caches(&protected);
        }

        // Bounded: 3 protected + at most MAX_OFFSCREEN_CACHES (16) off-screen.
        assert_eq!(conv.thread_caches.len(), protected.len() + MAX_OFFSCREEN_CACHES);
        // Protected (mounted / offscreen / phone) threads are preserved.
        for p in &protected {
            assert!(conv.thread_caches.contains_key(p), "protected {p} must remain cached");
        }
        // Most recent 16 off-screen threads (t-34..t-50) are kept; oldest (t-3..t-34) evicted.
        assert!(!conv.thread_caches.contains_key("t-3"));
        assert!(!conv.thread_caches.contains_key("t-33"));
        assert!(conv.thread_caches.contains_key("t-34"));
        assert!(conv.thread_caches.contains_key("t-49"));
        // User fold choices, folder errors, `drawers`, and `docked` survive off-screen eviction.
        assert_eq!(conv.thread_ui.len(), 50);
        assert!(conv.thread_ui["t-3"].unfolded.contains(&1));
        assert_eq!(conv.thread_ui["t-3"].folded_groups.get(&2), Some(&true));
        assert_eq!(
            conv.thread_ui["t-3"].folder_errors.get(&3).map(String::as_str),
            Some("missing")
        );
        assert_eq!(conv.drawers.len(), 50);
        assert_eq!(conv.docked.len(), 50);

        // `ThreadDeleted` removes caches, fold choices, docked, drafts, and anchors,
        // while leaving `drawers` untouched so archive + unarchive keeps the drawer open.
        conv.drafts.insert("t-49|1".into(), Draft::default());
        conv.drafts.insert("t-0|1".into(), Draft::default());
        conv.lowest_seen.insert("t-49".into(), "end".into());
        conv.loading_earlier.insert("t-49".into());
        conv.on_thread_deleted("t-49");
        assert!(!conv.thread_caches.contains_key("t-49"));
        assert!(!conv.thread_ui.contains_key("t-49"));
        assert!(conv.drawers.contains_key("t-49"));
        assert!(!conv.docked.contains_key("pane:p1|t-49"));
        assert!(!conv.drafts.contains_key("t-49|1"));
        assert!(!conv.lowest_seen.contains_key("t-49"));
        assert!(!conv.loading_earlier.contains("t-49"));
        // Unrelated thread state stays intact.
        assert!(conv.thread_caches.contains_key("t-0"));
        assert!(conv.thread_ui.contains_key("t-0"));
        assert!(conv.drawers.contains_key("t-0"));
        assert!(conv.docked.contains_key("pane:p1|t-0"));
        assert!(conv.drafts.contains_key("t-0|1"));
    }

    #[test]
    fn short_updates_fold_with_their_calls_in_a_quiet_thread() {
        let thread = "t-updates";
        let items: Vec<ItemKey> = (1..=6).map(|id| ItemKey { id, rev: 1 }).collect();
        let mut conv = Conversation::default();
        let work =
            |kind, said| Info { part: quiet::Part::Work, said, ..info(Follows::Nothing, kind) };
        let message = Info { part: quiet::Part::Message, ..info(Follows::Nothing, Kind::Other) };
        let update = work(Kind::Other, quiet::Said::Briefly);
        let call = work(Kind::Call(Call::Ok), quiet::Said::Nothing);
        let reply = work(Kind::Other, quiet::Said::More);
        for (id, info) in [(1, message), (2, update), (3, call), (4, update), (5, call), (6, reply)]
        {
            conv.cache_mut(thread).live.insert(id, (1, info));
        }
        // Quiet mode off, or its switch for updates off: every item is a row.
        assert_eq!(conv.rows(thread, &items).len(), 6);
        conv.quiet = quiet::Quiet::everywhere();
        assert_eq!(conv.rows(thread, &items).len(), 6);
        // On: the updates and their calls are one group, the reply stays.
        conv.quiet = quiet::Quiet::folding();
        let group =
            groups::Group { items: 1..5, last_call: 4, count: 2, updates: 2, status: Call::Ok };
        let (rows, infos) = conv.rows_with_info(thread, &items);
        assert_eq!(rows, [Row::Item(0), Row::Header { group, folded: true }, Row::Item(5)]);
        let keys = conv.row_keys_with_info(thread, &items, &rows, &infos, false);
        assert!(keys[1].starts_with("t-updates|g:2:5:2:2:ok:f:"), "{keys:?}");
        let header = GroupHeader::parse(keys[1].split_once('|').unwrap().1).unwrap();
        assert_eq!((header.count, header.updates, header.folded), (2, 2, true));
    }

    /// A group the user opened while its calls ran stays open when a short
    /// update joins it at its start, and when the group before it does.
    #[test]
    fn an_opened_group_stays_open_as_updates_join_it() {
        let thread = "t-open";
        let mut conv = Conversation { quiet: quiet::Quiet::folding(), ..Conversation::default() };
        let work =
            |kind, said| Info { part: quiet::Part::Work, said, ..info(Follows::Nothing, kind) };
        let message = Info { part: quiet::Part::Message, ..info(Follows::Nothing, Kind::Other) };
        let update = work(Kind::Other, quiet::Said::Briefly);
        let call = work(Kind::Call(Call::Ok), quiet::Said::Nothing);
        // A message, two calls, an update and two calls: the turn runs.
        let infos = [message, call, call, update, call, call, update];
        for (id, info) in (1..).zip(infos) {
            conv.cache_mut(thread).live.insert(id, (1, info));
        }
        let items: Vec<ItemKey> = (1..=7).map(|id| ItemKey { id, rev: 1 }).collect();
        let headers = |conv: &mut Conversation, items: &[ItemKey]| -> Vec<(usize, bool)> {
            let rows = conv.rows(thread, items);
            let header = |row: &Row| match row {
                Row::Header { group, folded } => Some((group.items.start, *folded)),
                _ => None,
            };
            rows.iter().filter_map(header).collect()
        };
        // The update is what the agent wrote last: two groups, both folded.
        assert_eq!(headers(&mut conv, &items[..6]), [(1, true), (4, true)]);
        // The user opens the second one (its first item is 5).
        conv.thread_ui.entry(thread.to_owned()).or_default().folded_groups.insert(5, false);
        assert_eq!(headers(&mut conv, &items[..6]), [(1, true), (4, false)]);
        // The agent writes again: the update joins the calls, and both groups
        // are one, which stays open.
        assert_eq!(headers(&mut conv, &items), [(1, false)]);
        // A click on its header (its first item is 2) folds it.
        conv.thread_ui.entry(thread.to_owned()).or_default().folded_groups.insert(2, true);
        assert_eq!(headers(&mut conv, &items), [(1, true)]);
    }

    #[test]
    fn row_keys_with_info_preserves_unfolded_errors_drafts_and_width_tags() {
        let thread = "t-keys";
        let items =
            vec![ItemKey { id: 1, rev: 2 }, ItemKey { id: 2, rev: 5 }, ItemKey { id: 3, rev: 1 }];
        let mut conv = Conversation {
            width: width::Width::Wide,
            keyboard: Some(thread.into()),
            keys_rev: 7,
            ..Conversation::default()
        };
        conv.drafts.insert(format!("{thread}|2"), Draft { rev: 9, ..Draft::default() });
        {
            let cache = conv.cache_mut(thread);
            cache.live.insert(1, (2, info(Follows::Nothing, Kind::Other)));
            cache.live.insert(2, (5, info(Follows::Keyboard, Kind::Other)));
            cache.live.insert(3, (1, info(Follows::Running, Kind::Other)));
        }
        {
            let ui = conv.thread_ui.entry(thread.to_owned()).or_default();
            ui.unfolded.insert(1);
            ui.folder_errors.insert(3, "gone".into());
        }
        let (rows, infos) = conv.rows_with_info(thread, &items);
        let keys = conv.row_keys_with_info(thread, &items, &rows, &infos, true);
        let tag = conv.width.key_tag();
        assert_eq!(
            keys,
            vec![
                format!("{thread}|1@2#u#{tag}"),
                format!("{thread}|2@5~k7*#q9#{tag}"),
                format!("{thread}|3@1~r#f4#{tag}"),
            ]
        );
    }

    /// A thread of three turns, two items and an end each.
    fn three_turns(thread: &str) -> (Conversation, Vec<ItemKey>) {
        use quiet::Part;
        let items: Vec<ItemKey> = (0..9).map(|id| ItemKey { id, rev: 1 }).collect();
        let mut conv = Conversation::default();
        let cache = conv.cache_mut(thread);
        for key in &items {
            let part = [Part::Message, Part::Other, Part::End][(key.id % 3) as usize];
            let info = Info { part, ..info(Follows::Nothing, Kind::Other) };
            cache.live.insert(key.id, (key.rev, info));
        }
        (conv, items)
    }

    #[test]
    fn quiet_mode_shows_lines_and_the_last_turn() {
        let thread = "t-quiet";
        let (mut conv, items) = three_turns(thread);
        let shown = |conv: &mut Conversation| {
            let (rows, infos) = conv.rows_with_info(thread, &items);
            let rows = conv.quiet_rows(None, thread, &items, rows, &infos, None);
            conv.row_keys_with_info(thread, &items, &rows, &infos, false)
        };
        // Off: every row.
        assert_eq!(shown(&mut conv).len(), 9);
        conv.quiet = quiet::Quiet::everywhere();
        let key = |rest: &str| format!("{thread}|{rest}");
        assert_eq!(
            shown(&mut conv),
            ["t:0:2:0:0:0:1::0:0", "t:3:5:3:0:0:1::0:0", "q:6:2:0", "6@1", "7@1", "8@1"].map(key)
        );
        // An opened turn has its rows under its line.
        conv.thread_ui.entry(thread.to_owned()).or_default().open_turns.insert(3);
        assert_eq!(
            shown(&mut conv)[1..6],
            ["t:3:5:3:0:0:0::0:0", "3@1", "4@1", "5@1", "q:6:2:0"].map(key)
        );
        // A thread with nothing worked out yet.
        assert_eq!(conv.quiet_rows(None, "other", &[], Vec::new(), &[], None), []);
    }

    #[test]
    fn turns_that_came_have_marked_lines_with_their_reply() {
        let thread = "t-came";
        let (mut conv, items) = three_turns(thread);
        conv.quiet = quiet::Quiet::everywhere();
        for id in [4, 7] {
            let part = quiet::Part::Work;
            let reply = Info { counts: true, part, ..info(Follows::Nothing, Kind::Other) };
            conv.cache_mut(thread).live.insert(id, (1, reply));
        }
        conv.visits.visit(1, thread, 4, 2, false);
        let shown = |conv: &mut Conversation, unread| {
            let (rows, infos) = conv.rows_with_info(thread, &items);
            let rows = conv.quiet_rows(Some(1), thread, &items, rows, &infos, unread);
            conv.row_keys_with_info(thread, &items, &rows, &infos, false)
        };
        let key = |rest: &str| format!("{thread}|{rest}");
        assert_eq!(
            shown(&mut conv, Some(4))[..4],
            ["t:0:2:0:0:0:1::0:0", "q:3:1:2", "t:3:5:3:0:0:1:4:1:0", "6@1"].map(key)
        );
        // Read by now, and opened: the line stays there, without its mark.
        conv.visits.get_mut(1).unwrap().looked.insert(3);
        conv.thread_ui.entry(thread.to_owned()).or_default().open_turns.insert(3);
        assert_eq!(shown(&mut conv, None)[1..4], ["q:3:1:2", "t:3:5:3:0:0:0::0:0", "3@1"].map(key));
    }

    /// [`three_turns`], the last one a subthread's report (item 6) with the
    /// agent's reply to it (item 7).
    fn a_report(thread: &str) -> (Conversation, Vec<ItemKey>) {
        let (mut conv, items) = three_turns(thread);
        conv.quiet = quiet::Quiet::everywhere();
        let part = quiet::Part::Incoming;
        let report = Info { counts: true, part, ..info(Follows::Nothing, Kind::Other) };
        conv.cache_mut(thread).live.insert(6, (1, report));
        let part = quiet::Part::Work;
        let reply = Info { counts: true, part, ..info(Follows::Nothing, Kind::Other) };
        conv.cache_mut(thread).live.insert(7, (1, reply));
        (conv, items)
    }

    /// What `view` shows of `items` in quiet mode, as row keys.
    fn quiet_keys(
        conv: &mut Conversation,
        view: u64,
        thread: &str,
        items: &[ItemKey],
    ) -> Vec<String> {
        let (rows, infos) = conv.rows_with_info(thread, items);
        let rows = conv.quiet_rows(Some(view), thread, items, rows, &infos, None);
        conv.row_keys_with_info(thread, items, &rows, &infos, false)
    }

    #[test]
    fn a_turn_another_thread_starts_is_a_line_under_the_one_that_shows() {
        let thread = "t-report";
        let (mut conv, items) = a_report(thread);
        let key = |rest: &str| format!("{thread}|{rest}");
        // The user reads the second turn, at the list's end.
        conv.visits.visit(1, thread, u64::MAX, 0, false);
        assert_eq!(
            quiet_keys(&mut conv, 1, thread, &items[..6])[1..],
            ["q:3:1:0", "3@1", "4@1", "5@1"].map(key)
        );
        let visit = conv.visits.get_mut(1).unwrap();
        (visit.fresh, visit.since) = (false, 6);
        visit.seen(Some(5), false, true, false);
        // The report comes, and the agent works on it: nothing above moves.
        let page = ["t:0:2:0:0:0:1::0:0", "q:3:1:0", "3@1", "4@1", "5@1"].map(key);
        let now = quiet_keys(&mut conv, 1, thread, &items[..8]);
        assert_eq!((&now[..5], &now[5..]), (&page[..], &[key("t:6:7:6:0:0:1::1:1")][..]));
        // Done: its line has how the reply starts.
        let now = quiet_keys(&mut conv, 1, thread, &items);
        assert_eq!((&now[..5], &now[5..]), (&page[..], &[key("t:6:8:6:0:0:1:7:1:0")][..]));
        // Opened, its rows are under it, and it isn't marked.
        conv.thread_ui.entry(thread.to_owned()).or_default().open_turns.insert(6);
        conv.visits.looked_at(thread, 6);
        assert_eq!(
            quiet_keys(&mut conv, 1, thread, &items)[5..],
            ["t:6:8:6:0:0:0::0:0", "6@1", "7@1", "8@1"].map(key)
        );
    }

    #[test]
    fn a_thread_opens_on_the_last_turn_the_user_started() {
        let thread = "t-report-later";
        let (mut conv, items) = a_report(thread);
        let key = |rest: &str| format!("{thread}|{rest}");
        let page = ["t:0:2:0:0:0:1::0:0", "q:3:1:0", "3@1", "4@1", "5@1"].map(key);
        // Read before: a plain line under the user's turn.
        conv.visits.visit(1, thread, u64::MAX, 0, false);
        let now = quiet_keys(&mut conv, 1, thread, &items);
        assert_eq!((&now[..5], &now[5..]), (&page[..], &[key("t:6:8:6:0:0:1::0:0")][..]));
        // Its reply unread: marked, with how the reply starts.
        conv.visits.visit(2, thread, 7, 1, false);
        let now = quiet_keys(&mut conv, 2, thread, &items);
        assert_eq!((&now[..5], &now[5..]), (&page[..], &[key("t:6:8:6:0:0:1:7:1:0")][..]));
        // A reply that ends on a question for the user shows.
        conv.cache_mut(thread).live.get_mut(&7).unwrap().1.asks = true;
        assert_eq!(
            quiet_keys(&mut conv, 1, thread, &items)[5..],
            ["t:6:8:6:0:0:0::0:0", "6@1", "7@1", "8@1"].map(key)
        );
        // In a turn of the user's own above, a question changes nothing.
        conv.cache_mut(thread).live.get_mut(&7).unwrap().1.asks = false;
        let asks = Info {
            asks: true,
            counts: true,
            part: quiet::Part::Work,
            ..info(Follows::Nothing, Kind::Other)
        };
        conv.cache_mut(thread).live.insert(1, (1, asks));
        assert_eq!(quiet_keys(&mut conv, 1, thread, &items)[0], key("t:0:2:0:0:0:1::0:0"));
    }

    #[test]
    fn only_another_threads_message_is_a_report() {
        let from =
            |reference: &str| MessageSender { reference: reference.into(), name: "x".into() };
        let parent = ThreadParent::Thread("coordinator".into());
        assert!(reports(Some(&parent), &from("thread:worker")));
        assert!(reports(None, &from("thread:worker")));
        assert!(reports(Some(&ThreadParent::Plugin("x.tasks".into())), &from("thread:worker")));
        // The thread it works for, a plugin, a session and the user's phone.
        for theirs in ["thread:coordinator", "plugin:x.tasks", "session:outside", "mobile:d1"] {
            assert!(!reports(Some(&parent), &from(theirs)), "{theirs}");
        }
    }

    #[test]
    fn a_message_the_user_sends_into_a_report_makes_the_turn_theirs() {
        let thread = "t-report-steered";
        let (mut conv, items) = a_report(thread);
        let key = |rest: &str| format!("{thread}|{rest}");
        conv.visits.visit(1, thread, u64::MAX, 0, false);
        // The report alone is a line under the user's last turn.
        assert_eq!(quiet_keys(&mut conv, 1, thread, &items)[1], key("q:3:1:0"));
        // They write while the agent works on it: that turn shows whole,
        // under the one that did.
        let theirs = Info { part: quiet::Part::Message, ..info(Follows::Nothing, Kind::Other) };
        conv.cache_mut(thread).live.insert(7, (1, theirs));
        conv.visits.get_mut(1).unwrap().sent(7);
        assert_eq!(
            quiet_keys(&mut conv, 1, thread, &items)[1..],
            ["q:3:1:0", "3@1", "4@1", "5@1", "6@1", "7@1", "8@1"].map(key)
        );
        // Their next message folds the first of the two.
        let mut more = items.clone();
        more.push(ItemKey { id: 9, rev: 1 });
        conv.cache_mut(thread).live.insert(9, (1, theirs));
        conv.visits.get_mut(1).unwrap().sent(9);
        assert_eq!(
            quiet_keys(&mut conv, 1, thread, &more)[1..],
            ["t:3:5:3:0:0:1::0:0", "q:6:2:0", "6@1", "7@1", "8@1", "9@1"].map(key)
        );
    }

    #[test]
    fn a_message_sent_from_further_up_leaves_a_quiet_page_as_it_is() {
        let thread = "t-sent-further-up";
        let (mut conv, items) = three_turns(thread);
        conv.quiet = quiet::Quiet::everywhere();
        let key = |rest: &str| format!("{thread}|{rest}");
        let list = transcript_list(thread);
        let seen = |conv: &mut Conversation, view, row: &str, items: &[ItemKey]| {
            let seen = ListSeenEvent { view, list: list.clone(), key: key(row), scrolled: true };
            let tail = |_: &str| vec![*items.last().unwrap()];
            conv.list_seen_with(
                &seen,
                |_| items.to_vec(),
                tail,
                |_| u64::MAX,
                |_, _| false,
                |_, _| {},
            )
        };
        // Two views on the first two turns: one at the end, one further up.
        for view in [1, 2] {
            conv.visits.visit(view, thread, u64::MAX, 0, false);
            quiet_keys(&mut conv, view, thread, &items[..6]);
        }
        assert!(!seen(&mut conv, 1, "end@5", &items[..6]));
        assert!(!seen(&mut conv, 2, "4@1", &items[..6]));
        let page = ["q:3:1:0", "3@1", "4@1", "5@1"].map(key);
        // The user sends the third turn's message: both keep the page, with
        // the message's turn under it, and only the view at the end goes
        // there (the other has a pill).
        assert!(!conv.sent(thread, 6));
        let now = quiet_keys(&mut conv, 2, thread, &items);
        assert_eq!((&now[1..5], &now[5..]), (&page[..], &["6@1", "7@1", "8@1"].map(key)[..]));
        assert_eq!(quiet_keys(&mut conv, 1, thread, &items), now);
        assert_eq!(conv.visits.get_mut(1).unwrap().stayed(), None);
        assert_eq!(conv.visits.get_mut(2).unwrap().stayed(), Some(6));
        // Its end shows: the pill goes, and the page stays.
        assert!(seen(&mut conv, 2, "end@8", &items));
        assert_eq!(quiet_keys(&mut conv, 2, thread, &items), now);
        assert_eq!(conv.visits.get_mut(2).unwrap().stayed(), None);
        // With quiet mode off, every view goes to the end.
        assert!(!seen(&mut conv, 2, "7@1", &items));
        conv.quiet = quiet::Quiet::default();
        assert!(conv.sent(thread, 9));
    }

    #[test]
    fn the_pill_of_a_sent_message_says_when_its_reply_is_ready() {
        // Not an item yet, alone, and with the agent at work on it.
        assert_eq!(sent_label(5, 6, false), "Your message · Working…");
        assert_eq!(sent_label(6, 6, false), "Your message · Working…");
        assert_eq!(sent_label(8, 6, true), "Your message · Working…");
        assert_eq!(sent_label(8, 6, false), "The reply to your message is ready");
    }

    #[test]
    fn the_users_answers_to_a_question_in_a_report_make_the_turn_theirs() {
        let thread = "t-report-asked";
        let (mut conv, items) = a_report(thread);
        let key = |rest: &str| format!("{thread}|{rest}");
        conv.visits.visit(1, thread, u64::MAX, 0, false);
        let visit = conv.visits.get_mut(1).unwrap();
        (visit.fresh, visit.since) = (false, 6);
        visit.seen(Some(8), false, true, false);
        // The agent asks while it works on the report: the turn is still a
        // line under the user's last one, open while the card waits.
        let work = Info { part: quiet::Part::Work, ..info(Follows::Keyboard, Kind::Other) };
        conv.cache_mut(thread).live.insert(7, (1, work));
        let asked = ["q:3:1:0", "3@1", "4@1", "5@1", "t:6:8:6:0:0:0::1:0", "6@1", "7@1~k0", "8@1"];
        assert_eq!(quiet_keys(&mut conv, 1, thread, &items)[1..], asked.map(key));
        // Skipped, the card waits no more and the line folds.
        let skipped = Info { follows: Follows::Nothing, ..work };
        conv.cache_mut(thread).live.insert(7, (1, skipped));
        assert_eq!(quiet_keys(&mut conv, 1, thread, &items)[5..], [key("t:6:8:6:0:0:1::1:0")]);
        // Answered, the page is that turn, with the answers and what the
        // agent did with them.
        let answered = Info { answered: true, ..skipped };
        conv.cache_mut(thread).live.insert(7, (1, answered));
        assert_eq!(
            quiet_keys(&mut conv, 1, thread, &items)[1..],
            ["t:3:5:3:0:0:1::0:0", "q:6:2:0", "6@1", "7@1", "8@1"].map(key)
        );
        // Further up, their last turn stays whole over it.
        conv.visits.visit(2, thread, u64::MAX, 0, false);
        conv.cache_mut(thread).live.insert(7, (1, skipped));
        quiet_keys(&mut conv, 2, thread, &items);
        conv.visits.get_mut(2).unwrap().seen(Some(4), true, false, false);
        conv.cache_mut(thread).live.insert(7, (1, answered));
        assert_eq!(
            quiet_keys(&mut conv, 2, thread, &items)[1..],
            ["q:3:1:0", "3@1", "4@1", "5@1", "6@1", "7@1", "8@1"].map(key)
        );
    }

    #[test]
    fn a_report_that_fails_has_a_failed_line_not_a_running_one() {
        let thread = "t-report-failed";
        let (mut conv, items) = a_report(thread);
        let key = |rest: &str| format!("{thread}|{rest}");
        // An error where its end would be, such as a provider that is down.
        let error = Info { part: quiet::Part::Error, ..info(Follows::Nothing, Kind::Other) };
        let cache = conv.cache_mut(thread);
        cache.live.insert(8, (1, error));
        let mark = landmarks::Landmark {
            what: landmarks::What::Failed,
            title: "Error".into(),
            detail: String::new(),
            at: None,
        };
        cache.landmarks.insert(8, mark);
        conv.visits.visit(1, thread, 7, 1, false);
        assert_eq!(quiet_keys(&mut conv, 1, thread, &items)[5], key("t:6:8:6:0:1:1:7:1:0"));
        // An error the agent works on after: it runs.
        let work = Info { part: quiet::Part::Work, ..info(Follows::Nothing, Kind::Other) };
        conv.cache_mut(thread).live.insert(7, (1, error));
        conv.cache_mut(thread).live.insert(8, (1, work));
        assert_eq!(quiet_keys(&mut conv, 1, thread, &items)[5], key("t:6:8:6:0:0:1::1:1"));
    }

    #[test]
    fn a_thread_with_no_turn_of_the_users_shows_its_last_turn() {
        let thread = "t-worker";
        let (mut conv, items) = three_turns(thread);
        conv.quiet = quiet::Quiet::everywhere();
        for id in [0, 3, 6] {
            conv.cache_mut(thread).live.get_mut(&id).unwrap().1.part = quiet::Part::Incoming;
        }
        conv.visits.visit(1, thread, u64::MAX, 0, false);
        let key = |rest: &str| format!("{thread}|{rest}");
        assert_eq!(
            quiet_keys(&mut conv, 1, thread, &items),
            ["t:0:2:0:0:0:1::0:0", "t:3:5:3:0:0:1::0:0", "q:6:2:0", "6@1", "7@1", "8@1"].map(key)
        );
    }

    #[test]
    fn a_question_in_an_earlier_turn_keeps_it_open() {
        let thread = "t-waits";
        let (mut conv, items) = three_turns(thread);
        conv.quiet = quiet::Quiet::everywhere();
        let waits = Info { part: quiet::Part::Other, ..info(Follows::Keyboard, Kind::Other) };
        conv.cache_mut(thread).live.insert(1, (1, waits));
        let (rows, infos) = conv.rows_with_info(thread, &items);
        let rows = conv.quiet_rows(None, thread, &items, rows, &infos, None);
        assert!(rows.contains(&Row::Item(1)) && !rows.contains(&Row::Item(4)));
    }
}
