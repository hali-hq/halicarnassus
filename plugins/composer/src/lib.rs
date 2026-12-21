//! The message composer: the input card under the transcript, with `@file`
//! and `/command` completion, image attachments, and the toolbar (model and
//! effort, permission mode, context-window meter, send/stop). `@` also offers
//! threads and what plugins offer to mention (`host::mentionables`, e.g.
//! `@issue:12`), whose context goes to Claude with the message.
//!
//! Several composers can be mounted at once (one per conversation pane); everything that
//! isn't the draft text itself (which lives in the host's input) is kept per
//! thread. The input id is `composer:<thread-id>` — other plugins rely on it.
//!
//! The persisted part (attachments, and the mirror of the draft) is also
//! written to session state as it changes, so it survives a crash and Reload,
//! not just a clean hot reload.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use hal_sdk::interests::{self, Interest, Topic};
use hal_sdk::{
    mention::{self, MentionKind, SentMention, slug},
    ui::{self, FilterMenu},
    *,
};

mod accounts;
mod model_menu;
mod project;
mod remote;
mod worktree;

const ID: &str = "hal.composer";
/// The composer itself (the other panels are its settings).
const COMPOSER_PANEL: &str = "composer";
/// Legacy session-state key holding the whole persisted [`Composer`]. Kept
/// for crash recovery from an earlier session; writes go to per-thread
/// [`DRAFT_KEY_PREFIX`] keys and [`NEXT_IMPORT_KEY`] instead.
const SESSION_KEY: &str = "composer";
/// Per-thread session-state key prefix (`draft:<thread-id>`).
const DRAFT_KEY_PREFIX: &str = "draft:";
/// Session-state key holding `Composer::next_import`.
const NEXT_IMPORT_KEY: &str = "next-import";
/// What the host names a picture held in memory for another computer
/// (`src/computers/outgoing.rs`).
const REMOTE_ATTACHMENT: &str = "remote:~:attachment/";
/// `host::kv_*`: the models left out of the picker, a JSON array of their
/// exact ids (`claude-haiku-5-5`, `hal.codex:gpt-6.2-sol`). A model that's
/// new isn't in it, so it shows (and [`KNOWN_MODELS_KEY`] announces it).
const HIDDEN_MODELS_KEY: &str = "hidden-models";
/// `host::kv_*`: the sources a bare `@` leaves out, a JSON array of
/// [`THREADS_SOURCE`], [`FILES_SOURCE`] and plugins' mention kinds. A
/// source that's new isn't in it, so it shows. Their prefix (`@thread:`,
/// `@file:`, `@issue:`) still lists them, and files show for a path.
const MENU_HIDDEN_KEY: &str = "at-menu-hidden";
/// The `@` menu's thread source, also its prefix (`@thread:`).
const THREADS_SOURCE: &str = "thread";
/// The `@` menu's file source, also its prefix (`@file:`).
const FILES_SOURCE: &str = "file";
/// `host::kv_*`: every model seen so far, by provider: a JSON object of
/// arrays of exact ids. A model that isn't in it is new.
const KNOWN_MODELS_KEY: &str = "known-models";
/// The key of a "new model" notification, before the model's exact id.
const NEW_MODEL: &str = "new-model:";
/// The panel listing a provider's models to tick or untick (prop
/// `provider`), which the providers' Settings tabs mount.
const MODELS_PANEL: &str = "models";
const CONTENT_MAX_W: f32 = 780.;
/// Below this card width the toolbar's cache timer folds into the context chip.
const COMPACT_BELOW: f32 = 480.;
/// Below this card width the mode shows only its icon and the context chip
/// only its percentage.
const TIGHT_BELOW: f32 = 340.;
/// Below this card width the model shows only its icon.
const ICONS_ONLY_BELOW: f32 = 270.;
/// The Orchestrate chip's width with its name, and with its icon only.
const CHIP_W: f32 = 120.;
const CHIP_ICON_W: f32 = 32.;

/// Padding either side of the card: less in narrow panes.
fn side_padding(width: f32) -> f32 {
    if width > 0. && width < 400. { 12. } else { 24. }
}
const PLACEHOLDER: &str = "@ for files, / for commands, $ for skills";
/// Completion candidates fetched per query.
const MAX_ITEMS: usize = 50;
/// Completion rows shown at once (the window follows the selection).
const VISIBLE_ITEMS: usize = 9;
/// Keys the input hands to us while the completion popup is open.
const COMPLETION_KEYS: &[&str] = &["up", "down", "enter", "tab", "escape", "ctrl-n", "ctrl-p"];
/// Retries while a project's file index / command list is still loading.
const MAX_RETRIES: u32 = 12;
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp"];
/// Threads offered in the `@` popup (ahead of files).
const MAX_THREAD_ITEMS: usize = 4;
/// Items of each plugin's mention kind offered in the `@` popup (after
/// threads, ahead of files); `@<kind>:` lists all of them.
const MAX_PLUGIN_ITEMS: usize = 3;
/// Prefix of a thread mention: `@thread:<slug>`.
const THREAD_MENTION: &str = mention::THREAD_PREFIX;
/// Files whose existence is remembered for chips (see `Composer::file_exists`).
const MAX_KNOWN_FILES: usize = 512;
/// Cap on one mentioned thread's transcript; the most recent part is kept.
const MAX_TRANSCRIPT_CHARS: usize = 40_000;

const MODES: [(PermissionMode, &str, &str); 5] = [
    (PermissionMode::Auto, "Auto", "Routine actions run; a safety check blocks risky ones"),
    (PermissionMode::Ask, "Ask first", "Approve each edit and command"),
    (PermissionMode::AcceptEdits, "Accept edits", "Edits run automatically; commands still ask"),
    (PermissionMode::Plan, "Plan", "Read-only research, then propose a plan"),
    (PermissionMode::FullAccess, "Full access", "Run tools without asking"),
];

// ---- State ---------------------------------------------------------------------

/// Cached model catalog (`host::models` + `models::Providers`) so renders
/// triggered by typing, focus, ticks, or unrelated events don't re-fetch every
/// provider and model across the host boundary.
///
/// The WIT has no `ModelsChanged` host event: `Effect::ProvidersChanged` bumps
/// `Topic::Models`, which re-renders views without invoking `handle`, `call`,
/// or `on_host_event`. `seen_views` detects that external wake: own/non-model
/// events clear `seen_views`, so the next render pass across our views reuses
/// the cache, whereas the same view rendering again without an intervening
/// event reloads once (and an empty catalog is never frozen, avoiding the
/// startup race before any provider reports models). Narrow edge case: if a
/// second provider finishes probing in the exact same frame as an own event,
/// the refresh waits until the next external wake or `PluginsChanged`.
#[derive(Default)]
struct ModelCache {
    models: Option<Vec<ModelInfo>>,
    /// Views that have already rendered since the last event that cannot change
    /// models (`handle`, `call`, or a non-model `on_host_event`).
    seen_views: HashSet<u64>,
}

impl ModelCache {
    /// Ensure models are loaded for `view_id`, refreshing only on cold start,
    /// while the cached catalog is empty, after invalidation, or when the same
    /// view renders again without an intervening own/non-model event.
    fn ensure_for_view(
        &mut self,
        view_id: u64,
        load: impl FnOnce() -> Vec<ModelInfo>,
    ) -> &[ModelInfo] {
        let needs_load =
            self.models.as_ref().is_none_or(Vec::is_empty) || !self.seen_views.insert(view_id);
        if needs_load {
            self.models = Some(load());
            self.seen_views.clear();
            self.seen_views.insert(view_id);
        }
        self.models.as_deref().unwrap_or(&[])
    }

    /// Ensure models are loaded for an event handler (never reloads if already
    /// cached).
    fn ensure(&mut self, load: impl FnOnce() -> Vec<ModelInfo>) -> &[ModelInfo] {
        self.models.get_or_insert_with(load)
    }

    fn get(&self) -> &[ModelInfo] {
        self.models.as_deref().unwrap_or(&[])
    }

    /// An event that cannot change the model catalog ran; the next render pass
    /// across our views can reuse the cached catalog.
    fn note_own_wake(&mut self) {
        self.seen_views.clear();
    }

    /// Drop the cached catalog so the next consumer reloads from the host.
    fn invalidate(&mut self) {
        self.models = None;
        self.seen_views.clear();
    }
}

/// Tracks which per-thread drafts need saving to session state and which
/// threads currently have a `draft:<thread>` key stored.
#[derive(Default)]
struct DraftPersistence {
    dirty: HashSet<String>,
    persisted: HashSet<String>,
    next_import_dirty: bool,
}

#[derive(Default)]
struct Composer {
    /// Each provider's accounts as last published (read again when they
    /// change).
    accounts: Vec<accounts::Accounts>,
    /// Cached `host::models()` + `PROVIDERS`, refreshed on demand.
    models: ModelCache,
    threads: HashMap<String, ThreadState>,
    /// Dirty-tracking state for per-thread session saves.
    persistence: DraftPersistence,
    /// The open toolbar menu, and the thread whose composer it belongs to.
    menu: Option<(String, Menu)>,
    /// Delay (ms) of the currently armed `"tick"` timer, if any. A render that
    /// needs a shorter delay (e.g. a turn starts or a compact pane widens)
    /// arms immediately instead of waiting for a longer one-shot timer.
    tick_delay: Option<u32>,
    /// Generation tag of the latest armed `"tick:<gen>"` timer, so an older
    /// overridden one-shot firing later doesn't clear a newer active timer.
    tick_gen: u64,
    /// What send, queue and newline are bound to (Settings → Keybindings).
    keys: Keys,
    /// The pane holding the last focused view that was in a pane, by its
    /// layout slot (see [`pane_of`]); its composer's card is outlined in the
    /// accent. Focus moving outside the panes (a modal, the palette) leaves
    /// it as it was. The tiling layout also tells us (`focused-pane`), for
    /// the panes whose focus lands in its own view (an empty pane's picker).
    focused_pane: Option<String>,
    /// `focused_pane` has been read from the host once.
    focus_loaded: bool,
    /// The threads our composers on screen show, and the pane each of our
    /// views is in ([`pane_of`]), as `host::views` lists them. Read again
    /// only when that can change (`note_views`), not on every render: a
    /// running thread renders every composer each second.
    on_screen: BTreeSet<String>,
    panes: HashMap<u64, String>,
    /// `on_screen` and `panes` have been read once.
    views_loaded: bool,
    /// Absolute paths of files known to exist (picked, dropped or found in
    /// the project's index), for drawing their mentions as chips.
    known_files: HashSet<String>,
    /// Worktree menu and remembered New-worktree vs Main-checkout default.
    worktree: worktree::State,
    /// Open project menu filter state (see `project`).
    project_menu: FilterMenu,
    /// Open model menu filter state (see `model_menu`).
    model_menu: FilterMenu,
    /// The model menu is asking whether to hand a thread over to another
    /// provider's model: the thread and the model (see `model_menu`).
    handover: Option<(String, String)>,
    /// The model menu is editing this new thread's environment (see
    /// `model_menu`).
    env_edit: Option<String>,
    /// The id of the next `import-attachments` call (see [`Imports`]).
    next_import: u64,
    /// Setup threads start in the background and may first be opened on a later launch.
    setup_drafts: BTreeMap<String, String>,
    /// In-memory attachments remembered for outgoing remote sends so a failed
    /// send can restore both text and images into the composer. Never persisted.
    sent_images: remote::SentImageCache,
    /// New threads whose first message starts them as the coordinator (the
    /// Orchestrate toggle), and what each sent that way: the host puts it
    /// back (`restore-draft`) when it can't apply the role.
    /// The user's own choice for each one (a click or the key); a thread
    /// with none follows its project's setting ([`Self::orchestrating`]).
    orchestrate: HashMap<String, bool>,
    orchestrated: HashMap<String, Orchestrated>,
    /// The projects whose new threads start with Orchestrate on, as the
    /// Orchestrator plugin publishes them ([`ORCHESTRATE_NEW`]).
    orchestrate_new: HashSet<String>,
}

/// A first message sent with Orchestrate, until its turn starts: what to
/// put back if the host can't apply the role.
#[derive(Clone, Debug, Default)]
struct Orchestrated {
    text: String,
    mentions: HashMap<String, String>,
    attachments: Vec<Att>,
}

/// The plugin that owns roles: the Orchestrate toggle needs it.
const ORCHESTRATOR: &str = "hal.orchestrator";
/// A first message's role (`meta`): the host applies it before the message
/// goes out, as `hal thread new --role` does.
const ROLE_META: &str = "hal.role";
/// With it: the thread starts in a new worktree once the role is applied.
const ROLE_WORKTREE_META: &str = "hal.role-worktree";
/// The Orchestrator plugin's list of projects whose new threads start with
/// Orchestrate on: key `projects`, a JSON array of folders.
const ORCHESTRATE_NEW: &str = "hal.orchestrator.orchestrate-new/v1";
/// The command that switches Orchestrate for the focused new thread.
const ORCHESTRATE_COMMAND: &str = "orchestrate";
persist!(Composer { threads, next_import });

/// The composer's own keys, as bound now (`host::keys_for`). Read on first
/// use, not in `init`: the host only knows our manifest (so our keys) once
/// `init` has returned. Read again when plugins or keybindings change.
#[derive(Default)]
struct Keys {
    loaded: bool,
    send: Vec<String>,
    queue: Vec<String>,
    newline: Vec<String>,
    /// Switch the permission mode, open the model and project menus, and
    /// the new-thread worktree tick: `Switch` names them.
    switches: Vec<(Switch, Vec<String>)>,
    /// What [`ORCHESTRATE_COMMAND`] is bound to now, as macOS shows it.
    orchestrate: Option<String>,
}

/// What the composer's switching keys change (see [`Keys::switches`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Switch {
    /// Opens the model menu (model and effort), filter focused.
    Model,
    Mode,
    /// Opens the project menu rather than switching: there are too many
    /// projects to step through.
    Project,
    Worktree,
}

impl Switch {
    const ALL: [Switch; 4] = [Switch::Mode, Switch::Model, Switch::Project, Switch::Worktree];

    /// Its key's id in the manifest.
    fn key(self) -> &'static str {
        match self {
            Switch::Model => "model-menu",
            Switch::Mode => "next-mode",
            Switch::Project => "project",
            Switch::Worktree => "worktree",
        }
    }

    /// What the hint line under a new thread's composer calls it.
    fn hint(self) -> &'static str {
        match self {
            Switch::Model => "model",
            Switch::Mode => "mode",
            Switch::Project => "project",
            Switch::Worktree => "worktree",
        }
    }
}

impl Keys {
    fn load() -> Self {
        Keys {
            loaded: true,
            send: host::keys_for("send"),
            queue: host::keys_for("queue"),
            newline: host::keys_for("newline"),
            switches: Switch::ALL.iter().map(|s| (*s, host::keys_for(s.key()))).collect(),
            orchestrate: key_label(&host::keys_for(ORCHESTRATE_COMMAND)),
        }
    }

    fn ensure(&mut self) {
        if !self.loaded {
            *self = Keys::load();
        }
    }

    /// What the input should hand over instead of handling: all three, and
    /// Enter, which inserts a newline when it isn't bound to anything.
    fn intercepted(&self) -> Vec<String> {
        let mut keys: Vec<String> = self
            .send
            .iter()
            .chain(&self.queue)
            .chain(&self.newline)
            .chain(self.switches.iter().flat_map(|(_, keys)| keys))
            .cloned()
            .collect();
        if !keys.iter().any(|k| k == "enter") {
            keys.push("enter".into());
        }
        keys
    }

    /// The switch `key` is bound to, if any.
    fn switch(&self, key: &str) -> Option<Switch> {
        self.switches.iter().find(|(_, keys)| keys.iter().any(|k| k == key)).map(|(s, _)| *s)
    }

    /// The first key bound to `switch`, as macOS shows it.
    fn label(&self, switch: Switch) -> Option<String> {
        let keys = &self.switches.iter().find(|(s, _)| *s == switch)?.1;
        keys.first().map(|k| util::pretty_keys(k))
    }
}

#[derive(Default)]
struct ThreadState {
    /// Images waiting to be sent with the next message.
    attachments: Vec<Att>,
    /// Images the host is still importing for it.
    imports: Imports,
    /// Sent (queued: `true`) before they were all in: it goes once they
    /// are, unless the draft is edited first.
    send_when_imported: Option<bool>,
    /// Mirror of the host input (from `input-changed`).
    text: String,
    cursor: usize,
    completion: Option<Completion>,
    /// Start of a trigger the user dismissed with Escape (don't reopen it).
    dismissed: Option<usize>,
    retries: u32,
    retry_pending: bool,
    /// Attachment chip under the pointer (shows its remove button).
    hovered_attachment: Option<usize>,
    /// The input has keyboard focus (the card border lights up).
    focused: bool,
    /// A new thread: focus its input once it has been rendered.
    focus_pending: bool,
    /// This instance has drawn the thread's input: until then the host has
    /// no input to write into, and `insert` waits ([`Self::queued`]).
    drawn: bool,
    /// Text `insert` was given before the input was drawn, added once it is
    /// (with the focus [`Self::focus_pending`] gives).
    queued: Vec<String>,
    /// Thread mentions picked from the popup: slug -> thread id. Hand-typed
    /// (or forgotten after a reload) slugs are resolved by title on send.
    mentions: HashMap<String, String>,
    /// The chips last given to the input (`set-input-chips`).
    spans: Vec<InputChip>,
    /// Retries of file mentions not found yet: the project's file index may
    /// still be loading (it starts on the first search).
    span_retries: u32,
    span_retry_pending: bool,
    /// The composer reads the thread's transcript ([`reads_items`]), as of
    /// its last render.
    reads_items: bool,
}
persist!(ThreadState { attachments, text, cursor, imports, send_when_imported });

impl ThreadState {
    /// Whether any persisted field holds non-default data worth saving.
    fn has_persisted_data(&self) -> bool {
        !self.text.is_empty()
            || self.cursor != 0
            || self.attachments.iter().any(|a| !a.path.starts_with(REMOTE_ATTACHMENT))
            || !self.imports.is_empty()
            || self.send_when_imported.is_some()
    }
}

/// The `import-attachments` calls made for a draft and not yet attached,
/// oldest first: each call's id and, once it's back, what it brought.
/// Calls can finish in any order; their images join the draft in the order
/// they were dropped.
#[derive(Default)]
struct Imports(Vec<ImportCall>);

/// One `import-attachments` call (see [`Imports`]).
#[derive(Default)]
struct ImportCall {
    id: u64,
    /// What it brought, once it's back.
    back: Option<Vec<Att>>,
}
persist!(ImportCall { id, back });

impl json::Persist for Imports {
    fn to_json(&self) -> json::Value {
        json::Persist::to_json(&self.0)
    }
    fn from_json(value: &json::Value) -> Option<Self> {
        <Vec<ImportCall> as json::Persist>::from_json(value).map(Imports)
    }
}

impl Imports {
    fn start(&mut self, id: u64) {
        self.0.push(ImportCall { id, back: None });
    }

    /// Call `id` is back with `atts`: what can join the draft now (none
    /// while an earlier call is still out). One we don't know of: all of
    /// it, at once.
    fn finish(&mut self, id: u64, atts: Vec<Att>) -> Vec<Att> {
        let Some(call) = self.0.iter_mut().find(|c| c.id == id) else { return atts };
        call.back = Some(atts);
        let done = self.0.iter().take_while(|c| c.back.is_some()).count();
        self.0.drain(..done).filter_map(|c| c.back).flatten().collect()
    }

    /// Calls still out.
    fn pending(&self) -> usize {
        self.0.len()
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[derive(Clone, Debug, Default)]
struct Att {
    path: String,
    media_type: String,
    name: String,
}
persist!(Att { path, media_type, name });

impl From<Attachment> for Att {
    fn from(a: Attachment) -> Self {
        Att { path: a.path, media_type: a.media_type, name: a.name }
    }
}

impl From<&Att> for Attachment {
    fn from(a: &Att) -> Self {
        Attachment { path: a.path.clone(), media_type: a.media_type.clone(), name: a.name.clone() }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Menu {
    Model,
    Mode,
    Context,
    /// A new thread's project (see `project`).
    Project,
    /// A new thread's git worktree (see `worktree`).
    Worktree,
}

impl Menu {
    fn parse(s: &str) -> Option<Menu> {
        match s {
            "model" => Some(Menu::Model),
            "mode" => Some(Menu::Mode),
            "context" => Some(Menu::Context),
            "project" => Some(Menu::Project),
            "worktree" => Some(Menu::Worktree),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CompletionKind {
    File,
    Command,
    /// `$name`: a skill, inserted as `/name` (how Claude Code runs one).
    Skill,
}

#[derive(Clone)]
struct CompletionItem {
    icon: String,
    /// What it is, for the popup's title: "Threads", "Files", a plugin's
    /// mention source's name…
    group: String,
    /// A thread mention's thread id.
    thread: Option<String>,
    label: String,
    detail: String,
    /// Replaces the trigger + query.
    insert: String,
}

struct Completion {
    kind: CompletionKind,
    /// Byte range of trigger + query in the input text.
    start: usize,
    end: usize,
    query: String,
    items: Vec<CompletionItem>,
    selected: usize,
    /// First visible row.
    top: usize,
}

impl Completion {
    /// Whether it has something to pick, so it takes Enter, Tab and the
    /// arrows. A notice alone (another computer offline) leaves Enter to
    /// send and Tab to the input.
    fn takes_keys(&self) -> bool {
        self.items.iter().any(|i| !i.insert.is_empty())
    }

    fn select(&mut self, ix: usize) {
        self.selected = ix.min(self.items.len().saturating_sub(1));
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + VISIBLE_ITEMS {
            self.top = self.selected + 1 - VISIBLE_ITEMS;
        }
    }
}

fn input_id(thread: &str) -> String {
    format!("composer:{thread}")
}

// ---- Plugin ----------------------------------------------------------------------

impl Plugin for Composer {
    fn manifest(&self) -> Manifest {
        manifest(ID, "Composer")
            .description(
                "Write messages to a thread: @files, /commands, $skills, images, model and mode",
            )
            .panel(COMPOSER_PANEL, "Composer")
            .settings("settings", "Composer", "message")
            .setting("model", "Model for new threads", "default opus sonnet haiku")
            .setting(
                "effort",
                "Effort for new threads",
                "default thinking reasoning low medium high max",
            )
            .setting(
                "mode",
                "Permission mode for new threads",
                "default ask auto accept edits full access",
            )
            .setting("at-menu", "What @ lists", "mention threads files issues completion menu")
            // Mounted in each provider's tab in Settings › Providers.
            .panel(MODELS_PANEL, "Models in the picker")
            // A part of the conversation: another computer draws its own,
            // sending through the thread API. The models panel is a part of
            // Settings, which a paired computer shows too.
            .not_on_computers(COMPOSER_PANEL)
            .embedded(COMPOSER_PANEL)
            .embedded(MODELS_PANEL)
            .command("focus", "Focus composer", Some("cmd-l"))
            .command(
                ORCHESTRATE_COMMAND,
                "Orchestrate: switch on or off for this new thread",
                Some("cmd-shift-o"),
            )
            .command_keywords(
                ORCHESTRATE_COMMAND,
                &["orchestrate", "orchestrator", "coordinator", "role", "toggle", "new thread"],
            )
            .key("send", "Send (steers during a turn)", &["enter"])
            .key("queue", "Queue for the next turn", &["cmd-enter"])
            .key("newline", "New line", &["shift-enter", "alt-enter"])
            .key("next-mode", "Next permission mode", &["shift-tab"])
            .key("model-menu", "Choose model and effort…", &["alt-p"])
            .key("project", "New thread: start in another project…", &["alt-o"])
            .key("worktree", "New thread: choose a git worktree…", &["alt-w"])
            // Sends, queues and switches modes; lists git worktrees. Built-ins
            // have these without asking; declared so the manifest says what it does.
            .capability("threads")
            .capability("process")
            .build()
    }

    fn init(&mut self, previous: Option<String>) {
        // A clean hot reload hands over `previous`; after a crash only the
        // session copy is left.
        self.restore_from_storage(previous, session::get, session::keys, |k, v| match v {
            Some(v) => session::set(k, v),
            None => session::remove(k),
        });
        self.accounts = accounts::Accounts::load_all();
        self.worktree.default_new = worktree::load_default();
        self.setup_drafts = util::restore(host::kv_get("setup-drafts")).unwrap_or_default();
        self.orchestrate_new = orchestrate_new(&channels::published(ORCHESTRATE_NEW, None));
        // ⇧⌘O works only while a composer has the keyboard: elsewhere it
        // must not switch a draft the user isn't looking at.
        host::scope_commands(&[ORCHESTRATE_COMMAND.to_owned()]);
        worktree::cleanup_old_jobs();
    }

    fn save_state(&self) -> Option<String> {
        Some(self.saved())
    }

    /// For other plugins (`call-plugin`) and `hal call composer …`; both
    /// write into the active thread's composer and focus it:
    /// - `insert <text>…`: the text at the cursor, spaced from the word before.
    /// - `mention <path>…`: an `@mention` per file, relative to the thread's
    ///   folder when it's inside it (absolute paths are best).
    fn call(&mut self, method: &str, args: Vec<String>, caller: &Caller) -> Result<String, String> {
        if method == "thread-context" {
            let [id] = args.as_slice() else { return Err("Expected one thread.".into()) };
            return thread_context(id)
                .ok_or_else(|| "The mentioned thread is no longer available.".into());
        }
        self.models.note_own_wake();
        // The layout's accent moved to pane `slot` (`call-plugin` from the
        // tiling layout). It knows when that's an empty pane's picker or a
        // header it draws itself, which focus alone can't tell us.
        if method == "focused-pane" {
            let [slot] = args.as_slice() else { return Err("Usage: focused-pane <slot>".into()) };
            self.focused_pane = Some(slot.clone()).filter(|s| !s.is_empty());
            self.focus_loaded = true;
            return Ok(String::new());
        }
        // Show or hide a model in the picker, as Settings' checklist does
        // (`hal.onboarding`): `show-model <id>`, `hide-model <id>`.
        if method == "show-model" || method == "hide-model" {
            let [id] = args.as_slice() else { return Err(format!("Usage: {method} <model id>")) };
            set_model_shown(id, method == "show-model");
            return Ok(String::new());
        }
        // The host couldn't apply the Orchestrate role to a new thread's
        // first message, which didn't go out: put it back in the composer.
        if method == "restore-draft" {
            let [thread] = args.as_slice() else {
                return Err("Usage: restore-draft <thread>".into());
            };
            if let Some(text) = self.restore_orchestrated(thread) {
                host::set_input_text(&input_id(thread), &text);
            }
            host::focus_input(&input_id(thread));
            return Ok(String::new());
        }
        // The greeting's project name was clicked (`conversation`).
        if method == "project-menu" {
            let [thread] = args.as_slice() else {
                return Err("Usage: project-menu <thread>".into());
            };
            self.toggle_project_menu(thread);
            return Ok(String::new());
        }
        // The greeting's worktree chip was clicked (`conversation`).
        if method == "worktree-menu" {
            let [thread] = args.as_slice() else {
                return Err("Usage: worktree-menu <thread>".into());
            };
            self.toggle_worktree_menu(thread);
            return Ok(String::new());
        }
        // `conversation` asks for the current New-worktree vs Main-checkout
        // default once after loading.
        if method == "sync-worktree" {
            self.sync_worktree_to_conversation();
            return Ok(String::new());
        }
        // A message to edit and send again, in a thread that may not be
        // drawn yet (a fork from before it, `conversation`):
        // `draft <thread> <text> [<path> <media type> <name>]…`.
        if method == "setup-draft" {
            let [thread, text] = args.as_slice() else {
                return Err("Expected a thread and setup instructions.".into());
            };
            if caller.plugin.as_deref() != Some("hal.onboarding") {
                return Err("Setup drafts are prepared by Welcome.".into());
            }
            // Additional plugins join the same unsent draft, preserving edits already made.
            let draft = self.setup_drafts.entry(thread.clone()).or_default();
            if !draft.is_empty() {
                draft.push_str("\n\n");
            }
            draft.push_str(text);
            self.save_setup_drafts();
            if self.threads.get(thread).is_some_and(|s| s.drawn) {
                host::set_input_text(&input_id(thread), &self.setup_drafts[thread]);
            }
            return Ok("Prepared the setup draft.".into());
        }
        if method == "draft" {
            let [thread, text, attachments @ ..] = args.as_slice() else {
                return Err("Usage: draft <thread> <text> [<path> <media type> <name>]…".into());
            };
            if !hal_sdk::remote::supports(thread, "send") {
                return Err("This thread can't take messages.".into());
            }
            let st = self.threads.entry(thread.clone()).or_default();
            let (attachments, _) = attachments.as_chunks::<3>();
            if !attachments.is_empty() {
                st.attachments.extend(attachments.iter().map(|[path, media_type, name]| Att {
                    path: path.clone(),
                    media_type: media_type.clone(),
                    name: name.clone(),
                }));
                self.mark_dirty(thread);
            }
            if !text.is_empty() {
                let drawn = self.threads.get(thread).is_some_and(|st| st.drawn);
                if drawn {
                    self.insert_at_cursor(thread, text);
                } else {
                    // Added once its input is there.
                    self.threads.entry(thread.clone()).or_default().queued.push(text.clone());
                }
            }
            let st = self.threads.entry(thread.clone()).or_default();
            if st.drawn {
                host::focus_input(&input_id(thread));
            } else {
                st.focus_pending = true;
            }
            self.flush_dirty();
            host::request_render();
            return Ok(format!("Put the message in the composer of thread {thread}."));
        }
        let thread = host::active_thread().ok_or("There's no active thread to write in.")?;
        if matches!(method, "insert" | "mention") && !hal_sdk::remote::supports(&thread, "send") {
            return Err("This thread can't take messages.".into());
        }
        match method {
            "insert" => {
                let text = args.join(" ");
                if text.is_empty() {
                    return Err("Usage: insert <text>".into());
                }
                let st = self.threads.entry(thread.clone()).or_default();
                if !st.drawn {
                    // A thread just opened (`new-thread`, then this): its
                    // input isn't there yet. Added once it's drawn.
                    st.queued.push(text);
                    st.focus_pending = true;
                    return Ok(format!("Added to the composer of thread {thread}."));
                }
                self.insert_at_cursor(&thread, &text);
            }
            "mention" => {
                if args.is_empty() {
                    return Err("Usage: mention <path>…".into());
                }
                // This computer's files mean nothing to another's thread.
                if hal_sdk::is_remote(&thread) && !hal_sdk::remote::supports(&thread, "files") {
                    return Err(
                        "Files on this computer can't be mentioned in another computer's thread."
                            .into(),
                    );
                }
                self.mention_paths(&thread, &args);
            }
            _ => {
                return Err(format!(
                    "The composer has no method \"{method}\"; it has insert, mention, draft, project-menu, worktree-menu, sync-worktree and focused-pane."
                ));
            }
        }
        host::focus_input(&input_id(&thread));
        Ok(format!("Added to the composer of thread {thread}."))
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        if !self.views_loaded {
            self.note_views();
        }
        if view.surface == "settings" {
            let active = host::active_thread();
            self.subscribe(None);
            subscribe_view_settings(view.id, active.as_deref());
            self.ensure_models_for_view(view.id);
            return settings_section(
                self.models.get(),
                active.as_deref(),
                highlighted_setting(view).as_deref(),
            );
        }
        if view.surface == MODELS_PANEL {
            self.subscribe(None);
            subscribe_view_models(view.id);
            self.ensure_models_for_view(view.id);
            let provider = prop(view, "provider").unwrap_or_default();
            return models_section(
                self.models.get(),
                &provider,
                highlighted_setting(view).as_deref() == Some("models"),
            );
        }
        self.keys.ensure();
        if !self.worktree.synced {
            self.worktree.synced = true;
            self.sync_worktree_to_conversation();
        }
        self.migrate_started_drafts();
        let thread = view_thread(view);
        let prev_reads =
            thread.as_deref().and_then(|t| self.threads.get(t)).is_some_and(|st| st.reads_items);
        // Declare before `host::thread` so the debug read-checker covers a view
        // that switched threads, then update once `reads_items` is known
        // (`hal_sdk` deduplicates unchanged calls).
        subscribe_view_composer(view.id, thread.as_deref(), prev_reads);
        let can_send = thread.as_deref().is_some_and(|t| hal_sdk::remote::supports(t, "send"));
        let info = thread.as_deref().and_then(host::thread).map(quiet_if_stale);
        let reads = if can_send && let (Some(thread), Some(info)) = (&thread, &info) {
            let reads = reads_items(info);
            if let Some(st) = self.threads.get_mut(thread) {
                st.reads_items = reads;
            } else if reads {
                self.threads.entry(thread.clone()).or_default().reads_items = true;
            }
            reads
        } else {
            false
        };
        subscribe_view_composer(view.id, thread.as_deref(), reads);
        self.subscribe(thread.as_deref().filter(|_| view.surface == COMPOSER_PANEL));
        let Some(thread) = thread else { return div() };
        if !can_send {
            // A remote thread whose computer was forgotten, or which its
            // computer removed: the conversation says so already, once.
            if hal_sdk::is_remote(&thread)
                && matches!(
                    host::thread_presence(&thread),
                    host::Existence::Forgotten | host::Existence::Removed
                )
            {
                return div();
            }
            // Driven by `thread-support("send")`: show plainly that this
            // thread can't take messages rather than an input that drops them.
            if info.is_some() || hal_sdk::is_remote(&thread) {
                return div()
                    .w_full()
                    .flex_row()
                    .justify_center()
                    .px(side_padding(view.width))
                    .pb(20.)
                    .pt(4.)
                    .child(readonly_composer(&thread, info.as_ref(), view.width));
            }
            return div();
        }
        let Some(info) = info else { return div() };
        if !hal_sdk::is_remote(&thread) {
            self.ensure_models_for_view(view.id);
        }
        if !self.focus_loaded {
            self.focus_loaded = true;
            self.focused_pane = host::focused_view().and_then(|v| self.pane_of(v));
        }
        let pane_focused =
            self.focused_pane.is_some() && self.panes.get(&view.id) == self.focused_pane.as_ref();
        let st = self.threads.entry(thread.clone()).or_default();
        if !st.drawn && self.setup_drafts.contains_key(&thread) {
            host::set_timer(0, &format!("setup-draft:{thread}"));
        }
        st.drawn = true;
        if st.focus_pending {
            // The input only exists once this render is mounted; focus it
            // (and add what `insert` queued) after.
            st.focus_pending = false;
            host::set_timer(50, &format!("focus:{thread}"));
        }
        let running = info.status == ThreadStatus::Running;
        let open = self.menu.as_ref().filter(|(t, _)| t == &thread).map(|(_, m)| *m);
        if let Some(delay) = tick_delay_ms(running, info.cache_expires_at, host::now())
            && let Some((delay, token)) = self.arm_tick(delay)
        {
            host::set_timer(delay, &token);
        }
        let remote_sends = if hal_sdk::is_remote(&thread) {
            let sends = host::remote_sends(&thread);
            self.sent_images.sync(&thread, &sends);
            sends
        } else {
            Vec::new()
        };
        let fresh = is_fresh_with(&info, Some(&remote_sends));
        let project_ok = fresh;
        let location = (fresh && hal_sdk::remote::supports(&info.id, "files"))
            .then(|| host::thread_location(&info.id))
            .flatten();
        let worktree_ok = can_pick_worktree_with(&info, fresh, location.as_ref());
        if let Some(which) = open {
            match which {
                Menu::Model => self.model_menu.take_focus(),
                Menu::Project if project_ok => self.project_menu.take_focus(),
                Menu::Worktree if worktree_ok => {
                    self.worktree.menu.take_focus();
                }
                _ => {}
            }
        }
        div()
            .w_full()
            .flex_row()
            .justify_center()
            .px(side_padding(view.width))
            .pb(20.)
            .pt(4.)
            .child(self.composer(
                &thread,
                &info,
                &remote_sends,
                &ComposerRender {
                    width: view.width,
                    pane_focused,
                    fresh,
                    worktree_ok,
                    location: location.as_ref(),
                },
            ))
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        self.models.note_own_wake();
        // Our input got the keyboard: its pane has focus, even when that came
        // from `focus_input` rather than a click (no `focus-changed` then).
        if let (UiEvent::InputFocus((_, true)), Some(view)) = (&event, view)
            && let Some(pane) = self.pane_of(view.id)
        {
            self.focused_pane = Some(pane);
            self.focus_loaded = true;
        }
        self.on_event(view, event);
        self.flush_dirty();
    }

    fn on_host_event(&mut self, event: HostEvent) {
        self.models.note_own_wake();
        match event {
            HostEvent::ChannelChanged(name) if name == accounts::CHANNEL => {
                self.accounts = accounts::Accounts::load_all();
                self.models.invalidate();
            }
            HostEvent::ChannelChanged(name) if name == ORCHESTRATE_NEW => {
                self.orchestrate_new = orchestrate_new(&channels::published(ORCHESTRATE_NEW, None));
            }
            HostEvent::PluginsChanged => {
                self.keys.loaded = false;
                self.models.invalidate();
            }
            HostEvent::KeybindingsChanged => self.keys.loaded = false,
            HostEvent::FocusChanged(Some(view)) => {
                if let Some(pane) = self.pane_of(view) {
                    self.focused_pane = Some(pane);
                    self.focus_loaded = true;
                }
            }
            // A thread the user made (it's the active one by now): take the
            // keyboard once it's drawn. Not one started in the background
            // (`hal thread new`, a plugin's `start-thread`): shown in a pane
            // with `--pane`, it mustn't pull the keyboard from where the
            // user is (`--focus` goes there through the layout instead).
            HostEvent::ThreadCreated(id) => {
                self.on_thread_created(id, host::active_thread().as_deref());
            }
            HostEvent::ViewsChanged => self.note_views(),
            // Another computer's files for an `@` being typed came (a
            // local index announces itself the same way).
            HostEvent::FilesChanged(folder) if hal_sdk::is_remote(&folder) => {
                let open: Vec<String> = (self.threads.keys())
                    .filter(|id| hal_sdk::is_remote(id))
                    .filter(|id| host::thread(id).is_some_and(|t| t.cwd == folder))
                    .cloned()
                    .collect();
                for thread in open {
                    self.update_completion(&thread);
                }
            }
            HostEvent::ActiveThreadChanged(id) => {
                // Composers with no thread of their own follow the active one.
                self.note_views();
                self.migrate_started_drafts();
                // "New thread" reuses an empty thread instead of creating one:
                // focus it too (never for a thread that doesn't support send).
                if let Some(id) = id
                    && hal_sdk::remote::supports(&id, "send")
                    && host::thread_item_count(&id) == 0
                {
                    self.threads.entry(id).or_default().focus_pending = true;
                }
            }
            HostEvent::ThreadDeleted(id) => {
                self.delete_thread_state(&id);
                self.flush_dirty();
            }
            HostEvent::TurnStarted(id) => self.orchestrated_started(&id),
            HostEvent::ProcessExited((id, _)) if id.starts_with(worktree::JOB_PREFIX) => {
                self.worktree_job_exited(&id);
            }
            _ => {}
        }
    }
}

impl Composer {
    fn ensure_models_for_view(&mut self, view_id: u64) -> &[ModelInfo] {
        self.models.ensure_for_view(view_id, load_all_models)
    }

    pub(crate) fn ensure_models(&mut self) -> &[ModelInfo] {
        self.models.ensure(load_all_models)
    }

    /// Cached pane lookup for our own views before falling back to `host::views`.
    fn pane_of(&self, view: u64) -> Option<String> {
        self.panes.get(&view).cloned().or_else(|| pane_of(view))
    }

    fn mark_dirty(&mut self, thread: &str) {
        self.persistence.dirty.insert(thread.to_owned());
    }

    /// Put back the first message the host refused to send with Orchestrate:
    /// its attachments and mentions, and the text to set when the input is
    /// empty (else what's typed now stays).
    fn restore_orchestrated(&mut self, thread: &str) -> Option<String> {
        let sent = self.orchestrated.remove(thread)?;
        let st = self.threads.entry(thread.to_owned()).or_default();
        st.attachments.extend(sent.attachments);
        st.mentions.extend(sent.mentions);
        let empty = st.text.trim().is_empty();
        self.mark_dirty(thread);
        empty.then_some(sent.text)
    }

    /// Its first message went out: the toggle and what it kept are done.
    fn orchestrated_started(&mut self, thread: &str) {
        // The user's choice goes with it: the thread isn't new any more.
        self.orchestrate.remove(thread);
        self.orchestrated.remove(thread);
    }

    /// The Orchestrate chip of `thread` (`fresh`: not started): whether
    /// it's on, so the first message goes with the coordinator role, and
    /// whether it shows, so a click or the key can switch it. On: the
    /// user's choice, else, for a local thread with the Orchestrator plugin
    /// on, its project's setting. It shows when on (so it can be turned
    /// off) or where roles can be given.
    fn orchestrate_state(
        &self,
        thread: &str,
        fresh: bool,
        host: &impl OrchestrateHost,
    ) -> OrchestrateState {
        if !fresh {
            return OrchestrateState::default();
        }
        let remote = hal_sdk::is_remote(thread);
        let loaded = !remote && host.loaded();
        let on = match self.orchestrate.get(thread) {
            Some(on) => *on,
            None => {
                loaded
                    && !self.orchestrate_new.is_empty()
                    && host.project_of(thread).is_some_and(|p| self.orchestrate_new.contains(&p))
            }
        };
        let shown = on || if remote { host.takes_roles(thread) } else { loaded };
        OrchestrateState { on, shown }
    }

    /// The chip (or its key) switches it: the user's choice from now on.
    fn switch_orchestrate(&mut self, thread: &str) {
        self.switch_orchestrate_with(thread, &HostOrchestrate);
    }

    fn switch_orchestrate_with(&mut self, thread: &str, host: &impl OrchestrateHost) {
        let on = !self.orchestrate_state(thread, true, host).on;
        self.orchestrate.insert(thread.to_owned(), on);
        self.mark_dirty(thread);
    }

    fn delete_thread_state(&mut self, id: &str) {
        self.orchestrated_started(id);
        self.threads.remove(id);
        self.sent_images.remove_thread(id);
        if self.setup_drafts.remove(id).is_some() {
            self.save_setup_drafts();
        }
        if self.menu.as_ref().is_some_and(|(t, _)| t == id) {
            self.close_menus();
        }
        if self.persistence.persisted.contains(id) {
            self.persistence.dirty.insert(id.to_owned());
        }
    }

    /// Record a new or shorter `"tick"` timer, returning `(delay, token)` when
    /// the host should schedule it.
    fn arm_tick(&mut self, delay: u32) -> Option<(u32, String)> {
        if !self.tick_delay.is_none_or(|armed| delay < armed) {
            return None;
        }
        self.tick_delay = Some(delay);
        self.tick_gen = self.tick_gen.wrapping_add(1);
        Some((delay, format!("tick:{}", self.tick_gen)))
    }

    fn on_thread_created(&mut self, id: String, active: Option<&str>) {
        if active == Some(id.as_str()) {
            self.threads.entry(id).or_default().focus_pending = true;
        }
    }

    /// Restore persisted drafts from clean hot-reload `previous` or session
    /// storage (migrating and removing any legacy `SESSION_KEY` blob so a
    /// future crash cannot resurrect sent or deleted drafts).
    fn restore_from_storage(
        &mut self,
        previous: Option<String>,
        mut get: impl FnMut(&str) -> Option<String>,
        mut keys: impl FnMut() -> Vec<String>,
        mut write: impl FnMut(&str, Option<&str>),
    ) {
        use hal_sdk::json::Persist as _;
        let legacy = get(SESSION_KEY);
        if let Some(saved) = util::restore::<Composer>(previous) {
            *self = saved;
            self.persistence.persisted = self
                .threads
                .iter()
                .filter(|(_, st)| st.has_persisted_data())
                .map(|(id, _)| id.clone())
                .collect();
            if legacy.is_some() {
                self.persistence.dirty = self.persistence.persisted.clone();
                self.persistence.next_import_dirty = self.next_import != 0;
                self.flush_dirty_with(&mut write);
                write(SESSION_KEY, None);
            }
            return;
        }
        if let Some(raw) = &legacy
            && let Some(saved) = util::restore::<Composer>(Some(raw.clone()))
        {
            *self = saved;
            for (id, st) in &self.threads {
                if st.has_persisted_data() {
                    self.persistence.dirty.insert(id.clone());
                }
            }
            if self.next_import != 0 {
                self.persistence.next_import_dirty = true;
            }
        }
        if let Some(next) = get(NEXT_IMPORT_KEY).and_then(|s| s.parse::<u64>().ok()) {
            self.next_import = next;
            self.persistence.next_import_dirty = false;
        }
        for key in keys() {
            if let Some(thread) = key.strip_prefix(DRAFT_KEY_PREFIX)
                && let Some(raw) = get(&key)
                && let Some(val) = json::Value::parse(&raw)
                && let Some(st) = ThreadState::from_json(&val)
                && st.has_persisted_data()
            {
                self.threads.insert(thread.to_owned(), st);
                self.persistence.persisted.insert(thread.to_owned());
                self.persistence.dirty.remove(thread);
            }
        }
        self.flush_dirty_with(&mut write);
        if legacy.is_some() {
            write(SESSION_KEY, None);
        }
    }

    fn flush_dirty(&mut self) {
        self.flush_dirty_with(|k, v| match v {
            Some(v) => session::set(k, v),
            None => session::remove(k),
        });
    }

    fn flush_dirty_with(&mut self, mut write: impl FnMut(&str, Option<&str>)) {
        if self.persistence.next_import_dirty {
            self.persistence.next_import_dirty = false;
            write(NEXT_IMPORT_KEY, Some(&self.next_import.to_string()));
        }
        if self.persistence.dirty.is_empty() {
            return;
        }
        let dirty = std::mem::take(&mut self.persistence.dirty);
        for thread in dirty {
            let key = draft_key(&thread);
            if let Some(st) = self.threads.get(&thread)
                && st.has_persisted_data()
            {
                write(&key, Some(&saved_thread_state(st)));
                self.persistence.persisted.insert(thread);
            } else if self.persistence.persisted.remove(&thread) {
                write(&key, None);
            }
        }
    }

    /// Move any text or attachments typed into a remote draft while its first
    /// message was starting over to the real thread once the draft resolves, so
    /// nothing the user typed is lost on hand-off.
    fn migrate_started_drafts(&mut self) {
        let started: Vec<(String, String)> = self
            .threads
            .keys()
            .filter(|id| hal_sdk::remote::is_draft(id))
            .filter_map(|draft| {
                hal_sdk::remote::draft_thread(draft).map(|real| (draft.clone(), real))
            })
            .collect();
        let mut migrated = false;
        for (draft, real) in started {
            let Some(old) = self.threads.remove(&draft) else { continue };
            self.sent_images.remove_thread(&draft);
            if self.persistence.persisted.contains(&draft) {
                self.persistence.dirty.insert(draft.clone());
                migrated = true;
            }
            if self.menu.as_ref().is_some_and(|(t, _)| *t == draft) {
                self.close_menus();
            }
            let has_text = !old.text.is_empty();
            if !has_text && old.attachments.is_empty() && !old.focus_pending {
                continue;
            }
            let drawn = self.threads.get(&real).is_some_and(|s| s.drawn);
            let dst = self.threads.entry(real.clone()).or_default();
            if !old.attachments.is_empty() {
                dst.attachments.extend(old.attachments);
                self.persistence.dirty.insert(real.clone());
                migrated = true;
            }
            if has_text {
                if drawn {
                    self.insert_at_cursor(&real, &old.text);
                } else {
                    dst.queued.push(old.text);
                    dst.focus_pending = true;
                }
            } else if old.focus_pending {
                dst.focus_pending = true;
            }
        }
        if migrated {
            self.flush_dirty();
        }
    }

    /// Note the threads our composers on screen show (`on_screen`) and the
    /// panes our views are in (`panes`). Called when that can change: views
    /// come and go, or the active thread changes (a composer with no thread
    /// of its own shows it, `view_thread`).
    fn note_views(&mut self) {
        self.views_loaded = true;
        let views = host::views();
        if self.apply_views(&views) {
            // What we subscribe to, and which card has the outline.
            host::request_render();
        }
    }

    fn apply_views(&mut self, views: &[ViewEntry]) -> bool {
        let ours = || views.iter().filter(|v| v.plugin == ID);
        let on_screen: BTreeSet<String> = ours()
            .filter(|v| v.surface == COMPOSER_PANEL)
            .cloned()
            .filter_map(entry_thread)
            .collect();
        let panes: HashMap<u64, String> =
            ours().filter_map(|v| Some((v.id, pane_in(views, v.id)?))).collect();
        if on_screen == self.on_screen && panes == self.panes {
            return false;
        }
        self.on_screen = on_screen;
        self.panes = panes;
        // Drop empty off-screen thread entries so `self.threads` and
        // `subscribe` don't grow with every thread ever visited.
        // Keep threads with unsent attachments (including in-memory
        // `remote:~:attachment/…` pictures excluded from disk persistence).
        self.threads.retain(|id, st| {
            self.on_screen.contains(id)
                || st.has_persisted_data()
                || !st.attachments.is_empty()
                || st.focus_pending
                || !st.queued.is_empty()
        });
        true
    }

    /// Plugin-level interests for host-event delivery (`on_host_event`).
    ///
    /// Keeps `Interest::all(Topic::Threads)` so `ThreadCreated` (for newly
    /// forked/restored threads), `ThreadDeleted`, and `ActiveThreadChanged`
    /// always reach `on_host_event`. Per-view `subscribe_view_*` overrides this
    /// declaration for rendering, so each composer view still re-renders only
    /// for its own thread.
    fn subscribe(&self, rendering: Option<&str>) {
        // The threads our composers show: this one (a view that just mounted
        // isn't in `on_screen` yet) and the others on screen. Of those, the
        // ones whose transcript the composer reads ([`reads_items`], as of
        // each one's last render).
        let shows: BTreeSet<&str> =
            self.on_screen.iter().map(String::as_str).chain(rendering).collect();
        let reads_items =
            shows.into_iter().filter(|t| self.threads.get(*t).is_some_and(|st| st.reads_items));
        interests::subscribe(&[
            // Every thread for `on_host_event` (`ThreadCreated` / `ThreadDeleted`
            // / `ActiveThreadChanged`); individual composer views narrow their
            // own rendering via `subscribe_view_composer`.
            Interest::all(Topic::Threads),
            Interest::threads(Topic::ThreadItems, reads_items),
            // Which pane has the focus (the card's outline).
            Interest::all(Topic::Views),
            // The composer's keys, as bound (reloaded on `plugins-changed` too).
            Interest::all(Topic::Keybindings),
            Interest::all(Topic::Plugins),
            // The model picker, and the models in Settings.
            Interest::all(Topic::Models),
            // What new threads start with (Settings).
            Interest::all(Topic::Settings),
            // Paired computers' names/states for the read-only remote composer;
            // the projects whose new threads start with Orchestrate on.
            Interest::channels([
                hal_sdk::remote::SERVERS_CHANNEL,
                accounts::CHANNEL,
                ORCHESTRATE_NEW,
            ]),
        ]);
    }

    /// The thread ⌘L (`focus`) targets: the originating `view`, else the
    /// focused conversation/composer view, else the focused pane's composer,
    /// else the current workspace's thread (including a foreign thread shown
    /// on screen in a project-tagged workspace) — falling back to
    /// `host::active_thread()` only in non-workspace layouts (`Here::Unknown`).
    fn focus_command_thread(&self, view: Option<&ViewInfo>) -> Option<String> {
        resolve_focus_thread(
            view,
            self.focused_pane.as_deref(),
            || (host::focused_view(), host::views()),
            workspace::here,
            shown_workspace_thread,
            host::active_thread,
        )
    }
}

/// What one composer view draws from: its own thread (unless it is a remote
/// draft, whose placeholder and project menu read `remote-threads` across the
/// server's share), so another conversation changing never re-renders this one.
fn subscribe_view_composer(view_id: u64, thread: Option<&str>, reads_items: bool) {
    let mut list = vec![
        if thread.is_some_and(hal_sdk::remote::is_draft) {
            Interest::all(Topic::Threads)
        } else {
            Interest::threads(Topic::Threads, thread)
        },
        Interest::all(Topic::Views),
        Interest::all(Topic::Keybindings),
        Interest::all(Topic::Plugins),
        Interest::all(Topic::Models),
        Interest::channels([hal_sdk::remote::SERVERS_CHANNEL, accounts::CHANNEL, ORCHESTRATE_NEW]),
    ];
    if reads_items && let Some(thread) = thread {
        list.push(Interest::threads(Topic::ThreadItems, [thread]));
    }
    // A remote draft's Orchestrate toggle goes by that computer's catalog.
    if thread.is_some_and(hal_sdk::remote::is_draft) {
        list.push(Interest::all(Topic::Catalog));
    }
    interests::subscribe_view(view_id, &list);
}

/// What the Settings → Composer panel draws from.
fn subscribe_view_settings(view_id: u64, active_thread: Option<&str>) {
    interests::subscribe_view(
        view_id,
        &[
            Interest::threads(Topic::Threads, active_thread),
            Interest::all(Topic::Views),
            Interest::all(Topic::Models),
            Interest::all(Topic::Settings),
            Interest::all(Topic::Mentionables),
        ],
    );
}

/// What Settings › Providers › Models draws from.
fn subscribe_view_models(view_id: u64) {
    interests::subscribe_view(
        view_id,
        &[Interest::all(Topic::Views), Interest::all(Topic::Models)],
    );
}

/// Next delay (in ms) for the `"tick"` timer, or `None` when idle:
/// - `Some(1000)` while a turn is running (for `"Working for Ns"`) or while the
///   prompt cache is live (`expires_at > now`) so both the toolbar countdown
///   and the compact context-chip `"Cache m:ss"` hover tooltip stay accurate.
/// - `None` once expired or when no countdown is active.
fn tick_delay_ms(running: bool, cache_expires_at: Option<u64>, now: u64) -> Option<u32> {
    if running || cache_expires_at.is_some_and(|expires_at| expires_at > now) {
        Some(1000)
    } else {
        None
    }
}

fn draft_key(thread: &str) -> String {
    format!("{DRAFT_KEY_PREFIX}{thread}")
}

/// Serialize one thread's persisted state, omitting in-memory remote image
/// handles (`REMOTE_ATTACHMENT`) that cannot survive a restart.
fn thread_state_json(st: &ThreadState) -> json::Value {
    let mut val = json::Persist::to_json(st);
    if let json::Value::Object(obj) = &mut val
        && let Some(json::Value::Array(atts)) = obj.get_mut("attachments")
    {
        atts.retain(|a| {
            !a.get("path")
                .and_then(json::Value::as_str)
                .is_some_and(|p| p.starts_with(REMOTE_ATTACHMENT))
        });
    }
    val
}

fn saved_thread_state(st: &ThreadState) -> String {
    thread_state_json(st).to_string()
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

/// The alive thread visible in the current workspace, even if it belongs to a
/// different project than the workspace's tag.
fn shown_workspace_thread(views: &[ViewEntry]) -> Option<String> {
    if let Some(thread) =
        host::current_workspace().and_then(|c| c.thread).filter(|t| thread_alive(t))
    {
        return Some(thread);
    }
    if let Some(active) = host::active_thread().filter(|t| thread_alive(t))
        && views.iter().any(|v| {
            Ref::parse(&v.reference).is_some_and(|r| r.id_of(Ref::THREAD) == Some(active.as_str()))
        })
    {
        return Some(active);
    }
    views.iter().find_map(|v| {
        Ref::parse(&v.reference)
            .and_then(|r| r.id_of(Ref::THREAD).map(str::to_owned))
            .filter(|t| !t.is_empty() && thread_alive(t))
    })
}

/// The explicit thread a view shows (`thread:<id>` reference or `thread` prop),
/// without falling back to the globally active thread.
fn explicit_thread(reference: &str, props: &str) -> Option<String> {
    Ref::parse(reference)
        .and_then(|r| r.id_of(Ref::THREAD).map(str::to_owned))
        .or_else(|| json::Value::parse(props)?.get("thread")?.as_str().map(str::to_owned))
        .filter(|t| !t.is_empty())
}

/// Pure core of [`Composer::focus_command_thread`], parameterized for tests.
fn resolve_focus_thread(
    view: Option<&ViewInfo>,
    focused_pane: Option<&str>,
    screen: impl FnOnce() -> (Option<u64>, Vec<ViewEntry>),
    here: impl FnOnce() -> workspace::Here,
    shown: impl FnOnce(&[ViewEntry]) -> Option<String>,
    active_thread: impl FnOnce() -> Option<String>,
) -> Option<String> {
    if let Some(thread) = view.and_then(|v| explicit_thread(&v.reference, &v.props)) {
        return Some(thread);
    }
    let (focused, views) = screen();
    // Walk up from the focused view (transcript, header, drawer, composer…).
    let mut at = focused;
    for _ in 0..16 {
        let Some(id) = at else { break };
        let Some(entry) = views.iter().find(|v| v.id == id) else { break };
        if let Some(thread) = explicit_thread(&entry.reference, &entry.props) {
            return Some(thread);
        }
        at = entry.parent;
    }
    // Focused pane from the tiling layout (e.g. after clicking its header).
    if let Some(pane) = focused_pane
        && let Some(thread) = views.iter().find_map(|v| {
            (v.plugin == ID
                && v.surface == COMPOSER_PANEL
                && pane_in(&views, v.id).as_deref() == Some(pane))
            .then(|| explicit_thread(&v.reference, &v.props))
            .flatten()
        })
    {
        return Some(thread);
    }
    match here() {
        workspace::Here::Thread(thread) => Some(thread),
        workspace::Here::Project(_) => shown(&views),
        workspace::Here::Nothing => None,
        workspace::Here::Unknown => active_thread(),
    }
}

/// Whether a composer reads its thread's transcript: when a local thread hasn't
/// started (`is_fresh`, `is_starting`) or waits for the user
/// (`waiting_on_question`). Not while a thread (local or remote) streams a reply.
fn reads_items(info: &ThreadInfo) -> bool {
    (!hal_sdk::is_remote(&info.id) && info.session_id.is_none()) || info.needs_input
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

// ---- Events ------------------------------------------------------------------------

impl Composer {
    /// Close any open toolbar or greeting menu and reset filter states.
    pub(crate) fn close_menus(&mut self) {
        self.menu = None;
        self.handover = None;
        self.env_edit = None;
        self.model_menu.close();
        self.project_menu.close();
        self.worktree.menu.close();
    }

    fn on_event(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::InputChanged(state)
                if self.project_menu.on_input_changed(&state)
                    || self.worktree.menu.on_input_changed(&state)
                    || self.model_menu.on_input_changed(&state) => {}
            // A "new model" notification was clicked: show its provider's models.
            UiEvent::NotificationActivated(n) if n.key.starts_with(NEW_MODEL) => {
                let id = n.key.strip_prefix(NEW_MODEL).unwrap_or_default();
                let props = props(&[
                    ("section", &settings_section_of(&provider_of(id))),
                    ("setting", "models"),
                ]);
                host::open_modal(SETTINGS, &props);
            }
            UiEvent::InputKey((state, key)) if state.id.starts_with("composer-model:") => {
                if let Some(thread) = state.id.strip_prefix("composer-model:").map(str::to_owned) {
                    self.model_key(&state, &thread, &key);
                }
            }
            UiEvent::InputKey((state, key)) if state.id.starts_with("composer-project:") => {
                if let Some(thread) = state.id.strip_prefix("composer-project:").map(str::to_owned)
                {
                    self.project_key(&state, &thread, &key);
                }
            }
            UiEvent::InputKey((state, key)) if state.id.starts_with("composer-worktree:") => {
                if let Some(thread) = state.id.strip_prefix("composer-worktree:").map(str::to_owned)
                {
                    self.worktree_key(&state, &thread, &key);
                }
            }
            UiEvent::InputChanged(state) => {
                let Some(thread) = state.id.strip_prefix("composer:") else { return };
                let st = self.threads.entry(thread.to_owned()).or_default();
                let cursor = state.cursor as usize;
                let text_changed = st.text != state.text;
                let persisted_changed = text_changed || st.cursor != cursor;
                // An edit takes back a send waiting for images: it would
                // send something else than what Enter was pressed on.
                if text_changed {
                    st.send_when_imported = None;
                }
                st.text = state.text;
                st.cursor = cursor;
                st.span_retries = 0;
                if persisted_changed {
                    self.mark_dirty(thread);
                }
                if let Some(draft) = self.setup_drafts.get_mut(thread)
                    && let Some(st) = self.threads.get(thread)
                    && *draft != st.text
                {
                    draft.clone_from(&st.text);
                    self.save_setup_drafts();
                }
                self.update_completion(thread);
                self.update_spans(thread);
            }
            UiEvent::InputSubmit(state) => {
                if let Some(thread) = state.id.strip_prefix("composer:") {
                    let st = self.threads.entry(thread.to_owned()).or_default();
                    let cursor = state.cursor as usize;
                    if st.text != state.text || st.cursor != cursor {
                        st.text = state.text;
                        st.cursor = cursor;
                        self.mark_dirty(thread);
                    }
                    self.submit(thread, false);
                }
            }
            UiEvent::InputKey((state, key)) => {
                if let Some(thread) = state.id.strip_prefix("composer:") {
                    self.keys.ensure();
                    // A completion popup takes its keys (Enter accepts) first.
                    let popup = self.threads.get(thread).is_some_and(|st| {
                        st.completion.as_ref().is_some_and(Completion::takes_keys)
                    });
                    if let Some(switch) = self.keys.switch(&key).filter(|_| !popup) {
                        self.switch(thread, switch);
                        return;
                    }
                    let action = if popup && COMPLETION_KEYS.contains(&key.as_str()) {
                        None
                    } else if self.keys.queue.contains(&key) {
                        Some("queue")
                    } else if self.keys.send.contains(&key) {
                        Some("send")
                    } else if self.keys.newline.contains(&key) || key == "enter" {
                        Some("newline")
                    } else {
                        None
                    };
                    match action {
                        Some("newline") => {
                            // Insert it ourselves: the input hands these keys over.
                            let at = state
                                .cursor
                                .min(u32::try_from(state.text.len()).unwrap_or(u32::MAX));
                            host::replace_input_range(&state.id, at, at, "\n");
                        }
                        Some(how) => {
                            let st = self.threads.entry(thread.to_owned()).or_default();
                            let cursor = state.cursor as usize;
                            if st.text != state.text || st.cursor != cursor {
                                st.text = state.text;
                                st.cursor = cursor;
                                self.mark_dirty(thread);
                            }
                            self.submit(thread, how == "queue");
                        }
                        // Up in an empty input: bring back the last message.
                        None if key == "up"
                            && state.text.is_empty()
                            && self
                                .threads
                                .get(thread)
                                .is_none_or(|st| st.completion.is_none()) =>
                        {
                            if let Some(text) = last_sent(thread) {
                                host::set_input_text(&state.id, &text);
                            }
                        }
                        None => self.on_key(thread, &key),
                    }
                }
            }
            UiEvent::InputAttachments((id, attachments)) => {
                // Ours: "import:<n>:<thread>" (see `attach_paths`).
                if let Some((n, thread)) =
                    id.strip_prefix("import:").and_then(|r| r.split_once(':'))
                    && let Ok(n) = n.parse::<u64>()
                {
                    let st = self.threads.entry(thread.to_owned()).or_default();
                    let ready =
                        st.imports.finish(n, attachments.into_iter().map(Att::from).collect());
                    st.attachments.extend(ready);
                    let send =
                        if st.imports.is_empty() { st.send_when_imported.take() } else { None };
                    self.mark_dirty(thread);
                    if let Some(queue) = send {
                        self.submit(thread, queue);
                    }
                } else if let Some(thread) = id.strip_prefix("composer:")
                    && (!hal_sdk::is_remote(thread) || hal_sdk::remote::supports(thread, "attach"))
                    && !attachments.is_empty()
                {
                    let st = self.threads.entry(thread.to_owned()).or_default();
                    st.attachments.extend(attachments.into_iter().map(Att::from));
                    self.mark_dirty(thread);
                }
            }
            UiEvent::InputPaths((id, paths)) => {
                // Files copied in Finder and pasted: non-images become @mentions.
                if let Some(thread) = id.strip_prefix("composer:") {
                    self.attach_paths(thread, paths);
                }
            }
            UiEvent::InputFocus((id, focused)) => {
                if let Some(thread) = id.strip_prefix("composer:") {
                    if focused {
                        self.threads.entry(thread.to_owned()).or_default().focused = true;
                    } else if let Some(st) = self.threads.get_mut(thread) {
                        st.focused = false;
                    }
                }
            }
            UiEvent::FilesPicked((token, paths)) => {
                if let Some(thread) = token.strip_prefix("attach:") {
                    self.attach_paths(thread, paths);
                    host::focus_input(&input_id(thread));
                } else {
                    project::folder_picked(&token, &paths);
                }
            }
            UiEvent::ReferenceDropped(drop) => {
                if let Some(thread) = drop.action.strip_prefix("insert:")
                    && let Some(tag) = drop.payload.strip_prefix("mention:")
                    && let Some((kind, token)) = mention::tagged(tag)
                    && let Some(target) = host::thread(thread)
                    && offered_chip(&host::mentionables(&target.cwd), kind, token).is_some()
                {
                    self.insert_at_cursor(thread, &format!("@{tag} "));
                    host::focus_input(&input_id(thread));
                }
            }
            UiEvent::FilesDropped((action, paths)) => {
                if let Some(thread) = action.strip_prefix("drop:") {
                    self.attach_paths(thread, paths);
                }
            }
            UiEvent::Command(c) if c == ORCHESTRATE_COMMAND => {
                let thread = match orchestrate_target(view) {
                    Target::Composer(thread) => Some(thread),
                    Target::Palette => self.focus_command_thread(None),
                    Target::None => None,
                };
                if let Some(thread) = thread
                    && let Some(info) = host::thread(&thread)
                    && self.orchestrate_state(&thread, is_fresh(&info), &HostOrchestrate).shown
                {
                    self.switch_orchestrate(&thread);
                }
            }
            UiEvent::Command(c) if c == "focus" => {
                if let Some(thread) = self.focus_command_thread(view)
                    && hal_sdk::remote::supports(&thread, "send")
                {
                    host::focus_input(&input_id(&thread));
                }
            }
            UiEvent::Timer(token) => {
                if let Some(id) = token.strip_prefix("tick:") {
                    if id.parse::<u64>().ok() == Some(self.tick_gen) {
                        self.tick_delay = None;
                    }
                } else if let Some(thread) = token.strip_prefix("setup-draft:") {
                    if let Some(text) = self.setup_drafts.get(thread) {
                        host::set_input_text(&input_id(thread), text);
                    }
                } else if let Some(thread) = token.strip_prefix("focus:") {
                    let queued =
                        self.threads.get_mut(thread).map(|st| std::mem::take(&mut st.queued));
                    for text in queued.unwrap_or_default() {
                        self.insert_at_cursor(thread, &text);
                    }
                    host::focus_input(&input_id(thread));
                } else if let Some(thread) = token.strip_prefix("spans:") {
                    if let Some(st) = self.threads.get_mut(thread) {
                        st.span_retry_pending = false;
                    }
                    self.update_spans(thread);
                } else if let Some(thread) = token.strip_prefix("complete:") {
                    if let Some(st) = self.threads.get_mut(thread) {
                        st.retry_pending = false;
                    }
                    self.update_completion(thread);
                }
            }
            UiEvent::Action(a) => self.on_action(&a),
            _ => {}
        }
    }

    fn on_action(&mut self, action: &str) {
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        match name {
            // Settings → Composer: "default-model:<id>" etc.; empty carries over.
            "default-model" | "default-effort" | "default-mode" => {
                let mut d = host::new_thread_defaults();
                let value = Some(arg.to_owned()).filter(|v| !v.is_empty());
                match name {
                    "default-model" => d.model = value,
                    "default-effort" => d.effort = value,
                    _ => {
                        d.mode = value.and_then(|v| {
                            MODES.iter().find(|(_, label, _)| *label == v).map(|(m, _, _)| *m)
                        })
                    }
                }
                if let Err(err) = host::set_new_thread_defaults(&d) {
                    host::log(&format!("couldn't save new thread defaults: {err}"));
                }
            }
            // Settings → Composer: "at-menu:<source>" shows or hides it.
            "at-menu" => {
                let mut hidden = menu_hidden();
                if !hidden.iter().any(|h| h == arg) {
                    hidden.push(arg.to_owned());
                } else {
                    hidden.retain(|h| h != arg);
                }
                set_menu_hidden(&hidden);
                host::request_render();
            }
            "open-project-settings" => open_settings(Some("hal.settings/projects")),
            // Settings › Providers: "show-model:<value>", "hide-model:<value>".
            "show-model" | "hide-model" => set_model_shown(arg, name == "show-model"),
            // A mention chip was clicked: "open:<reference>".
            "open" => open_mention(arg),
            // A plugin's mention chip: "call:<plugin>:<method>:<token>".
            "call" => {
                let mut parts = arg.splitn(3, ':');
                if let (Some(plugin), Some(method), Some(token)) =
                    (parts.next(), parts.next(), parts.next())
                {
                    host::call_plugin(plugin, method, &[token.to_owned()]);
                }
            }
            "send" => self.submit(arg, false),
            "queue" => self.submit(arg, true),
            "orchestrate" => self.switch_orchestrate(arg),
            // "unqueue:<thread>:<id>[:edit|:send]": drop a queued message, put
            // it back in the input to edit, or send it now (steering).
            "unqueue" => {
                let mut parts = arg.splitn(3, ':');
                let (Some(thread), Some(id)) =
                    (parts.next(), parts.next().and_then(|i| i.parse::<u64>().ok()))
                else {
                    return;
                };
                let then = parts.next().unwrap_or("");
                // Sent as is, still from whoever wrote it.
                if then == "send" {
                    if !hal_sdk::remote::supports(thread, "send-queued") {
                        return;
                    }
                    host::send_queued(thread, id);
                    host::call_plugin("hal.conversation", "follow", &[thread.to_owned()]);
                    return;
                }
                let Some((text, attachments)) = host::unqueue_message(thread, id) else { return };
                if then == "edit" {
                    let st = self.threads.entry(thread.to_owned()).or_default();
                    let joined = if st.text.trim().is_empty() {
                        text
                    } else {
                        format!("{text}\n\n{}", st.text)
                    };
                    if !attachments.is_empty() {
                        st.attachments.extend(attachments.into_iter().map(Into::into));
                        self.mark_dirty(thread);
                    }
                    host::set_input_text(&input_id(thread), &joined);
                    host::focus_input(&input_id(thread));
                }
            }
            // "remote-send:cancel:<id>" | "remote-send:retry:<id>" |
            // "remote-send:dismiss:<id>" | "remote-send:edit:<id>:<thread>"
            "remote-send" => {
                let Some((verb, rest)) = arg.split_once(':') else { return };
                match verb {
                    "cancel" => {
                        if let Err(err) =
                            host::remote_send_act(rest, host::RemoteSendAction::Cancel)
                        {
                            host::log(&format!("couldn't cancel remote send {rest}: {err}"));
                        }
                    }
                    "retry" => {
                        if let Err(err) = host::remote_send_act(rest, host::RemoteSendAction::Retry)
                        {
                            host::log(&format!("couldn't retry remote send {rest}: {err}"));
                        }
                    }
                    "dismiss" => {
                        if let Err(err) =
                            host::remote_send_act(rest, host::RemoteSendAction::Dismiss)
                        {
                            host::log(&format!("couldn't dismiss remote send {rest}: {err}"));
                        }
                    }
                    "edit" => {
                        let Some((id, thread)) = rest.split_once(':') else { return };
                        let sends = host::remote_sends(thread);
                        self.sent_images.sync(thread, &sends);
                        let Some(send) = sends
                            .into_iter()
                            .find(|s| s.id == id && s.state == host::RemoteSendState::Failed)
                        else {
                            return;
                        };
                        if let Err(err) = host::remote_send_act(id, host::RemoteSendAction::Dismiss)
                        {
                            host::log(&format!("couldn't dismiss failed send {id}: {err}"));
                            return;
                        }
                        let restored = self.sent_images.take_for(thread, &send);
                        let st = self.threads.entry(thread.to_owned()).or_default();
                        if !send.text.is_empty() {
                            let joined = if st.text.trim().is_empty() {
                                send.text
                            } else {
                                format!("{}\n\n{}", send.text, st.text)
                            };
                            host::set_input_text(&input_id(thread), &joined);
                        }
                        if !restored.is_empty() {
                            st.attachments.extend(restored);
                            self.mark_dirty(thread);
                        }
                        host::focus_input(&input_id(thread));
                    }
                    _ => {}
                }
            }
            "stop" => {
                if hal_sdk::remote::supports(arg, "interrupt") {
                    host::interrupt(arg);
                }
            }
            "focus" => host::focus_input(&input_id(arg)),
            "attach" => {
                if hal_sdk::remote::supports(arg, "attach") {
                    host::pick_files(&format!("attach:{arg}"), true);
                }
            }
            "menu" => {
                // "menu:<which>:<thread>"
                let Some((which, thread)) = arg.split_once(':') else { return };
                let Some(menu) = Menu::parse(which) else { return };
                match menu {
                    Menu::Project => return self.toggle_project_menu(thread),
                    Menu::Worktree => return self.toggle_worktree_menu(thread),
                    Menu::Model => return self.toggle_model_menu(thread),
                    Menu::Mode
                        if !hal_sdk::remote::supports(thread, "settings")
                            || model_menu::draft_locked(thread) =>
                    {
                        return;
                    }
                    _ => {}
                }
                let same = self.menu.as_ref().is_some_and(|(t, m)| t == thread && *m == menu);
                self.close_menus();
                if !same {
                    self.menu = Some((thread.to_owned(), menu));
                }
            }
            "close-menu" => self.close_menus(),
            "project" => self.project_clicked(arg),
            "worktree-pick" => self.worktree_clicked(arg),
            "model" => {
                if let Some((thread, _)) = self.menu.clone()
                    && let Some(info) = host::thread(&thread)
                    && !arg.is_empty()
                {
                    self.pick_model(&thread, &info, arg);
                }
            }
            "env-edit" => {
                if let Some((thread, _)) = self.menu.clone() {
                    self.edit_env(&thread);
                }
            }
            "env-save" => {
                if let Some((thread, _)) = self.menu.clone() {
                    self.save_env(&thread);
                }
            }
            // Back from the handover question to the models.
            "handover-cancel" => {
                if let Some((thread, _)) = self.menu.clone() {
                    self.back_to_models(&thread);
                }
            }
            // The menu stays open: the model may be picked next.
            "effort" => {
                if let Some((thread, _)) = &self.menu {
                    host::set_effort(thread, (!arg.is_empty()).then_some(arg));
                    self.model_menu.focus();
                }
            }
            "mode" => {
                if let Some((thread, _)) = self.menu.take()
                    && let Some((mode, _, _)) = arg.parse::<usize>().ok().and_then(|i| MODES.get(i))
                {
                    host::set_mode(&thread, *mode);
                    if let Some(info) = host::thread(&thread) {
                        notify_mode(&info, *mode);
                    }
                }
            }
            "pick" => {
                // "pick:<ix>:<thread>"
                if let Some((ix, thread)) = arg.split_once(':')
                    && let Ok(ix) = ix.parse()
                {
                    self.accept_completion(thread, ix);
                }
            }
            "remove-attachment" => {
                if let Some((ix, thread)) = arg.split_once(':')
                    && let Ok(ix) = ix.parse::<usize>()
                    && let Some(st) = self.threads.get_mut(thread)
                    && ix < st.attachments.len()
                {
                    st.attachments.remove(ix);
                    st.hovered_attachment = None;
                    self.mark_dirty(thread);
                }
            }
            // "preview-attachment:<ix>:<thread>": the draft's images full
            // size, from that one, in the preview plugin.
            "preview-attachment" => {
                if let Some((ix, thread)) = arg.split_once(':')
                    && let Some(st) = self.threads.get(thread)
                    && !st.attachments.is_empty()
                {
                    let args: Vec<String> = std::iter::once(ix.to_owned())
                        .chain(st.attachments.iter().map(|a| a.path.clone()))
                        .collect();
                    host::call_plugin("hal.preview", "show-at", &args);
                }
            }
            "hover-attachment" => {
                // "hover-attachment:<ix>:<thread>:in|out"
                let Some((rest, edge)) = arg.rsplit_once(':') else { return };
                let Some((ix, thread)) = rest.split_once(':') else { return };
                let Ok(ix) = ix.parse::<usize>() else { return };
                if let Some(st) = self.threads.get_mut(thread) {
                    if edge == "in" {
                        st.hovered_attachment = Some(ix);
                    } else if st.hovered_attachment == Some(ix) {
                        st.hovered_attachment = None;
                    }
                }
            }
            _ => {}
        }
    }

    /// A switching key: the next permission mode, the model or project
    /// menu, or the worktree tick (only where it shows).
    ///
    /// The model key opens a menu rather than stepping through models: on
    /// a running thread a stray ⌥P once moved a long thread to a costlier
    /// model unnoticed.
    fn switch(&mut self, thread: &str, switch: Switch) {
        let Some(info) = host::thread(thread) else { return };
        match switch {
            Switch::Model => self.toggle_model_menu(thread),
            // Full access isn't in the cycle (as in Claude Code): it's picked
            // from the menu on purpose, never landed on by pressing again.
            Switch::Mode => {
                if !hal_sdk::remote::supports(thread, "settings") {
                    return;
                }
                let allowed = thread_modes(&info);
                let cycle: Vec<PermissionMode> = MODES
                    .iter()
                    .map(|(m, _, _)| *m)
                    .filter(|m| *m != PermissionMode::FullAccess && allowed.contains(m))
                    .collect();
                // A provider that runs in Full access alone has nothing to cycle.
                if cycle.is_empty() {
                    return;
                }
                let at = cycle.iter().position(|m| *m == info.mode);
                let next = cycle[at.map_or(0, |i| (i + 1) % cycle.len())];
                host::set_mode(thread, next);
                notify_mode(&info, next);
            }
            Switch::Project => self.toggle_project_menu(thread),
            Switch::Worktree => self.toggle_worktree_menu(thread),
        }
    }

    fn on_key(&mut self, thread: &str, key: &str) {
        let Some(st) = self.threads.get_mut(thread) else {
            if key == "escape" {
                self.close_menus();
            }
            return;
        };
        let Some(c) = st.completion.as_mut() else {
            // Escape with a menu open (and no popup): close the menu.
            if key == "escape" {
                self.close_menus();
            }
            return;
        };
        let len = c.items.len();
        match key {
            "up" | "ctrl-p" => c.select((c.selected + len - 1) % len),
            "down" | "ctrl-n" => c.select((c.selected + 1) % len),
            "enter" | "tab" => {
                let ix = c.selected;
                self.accept_completion(thread, ix);
            }
            "escape" => {
                st.dismissed = Some(c.start);
                st.completion = None;
            }
            _ => {}
        }
    }

    /// Saved: Welcome's setup drafts, which are only ever local threads'
    /// (another computer's threads' drafts are kept in [`Self::saved`]).
    fn save_setup_drafts(&self) {
        let mut kept = self.setup_drafts.clone();
        kept.retain(|thread, _| !hal_sdk::is_remote(thread));
        host::kv_set("setup-drafts", util::save(&kept).as_deref());
    }

    /// What's kept of it (over a reload): every thread with a non-empty draft,
    /// another computer's (by qualified id) too. Empty/default threads and
    /// pictures held in memory for another computer (`remote:~:attachment/…`)
    /// are omitted.
    fn saved(&self) -> String {
        use hal_sdk::json::Value;
        let threads: BTreeMap<String, Value> = self
            .threads
            .iter()
            .filter(|(_, st)| st.has_persisted_data())
            .map(|(id, st)| (id.clone(), thread_state_json(st)))
            .collect();
        let mut map = BTreeMap::new();
        map.insert("threads".to_owned(), Value::Object(threads));
        map.insert("next_import".to_owned(), json::Persist::to_json(&self.next_import));
        Value::Object(map).to_string()
    }

    /// Send the input, steer a running turn, or queue for the next turn.
    fn submit(&mut self, thread: &str, queue: bool) {
        // Not while it may not send (as for `hal` input, which the app doesn't
        // let send as the user): keep the draft, and don't start a worktree
        // or hold it for images still coming in.
        if !matches!(host::capability("threads"), CapabilityState::Allowed) {
            host::log("not sending: this plugin may not drive threads right now");
            return;
        }
        // A thread on another computer that can't take messages (yet): keep
        // the draft rather than send it nowhere.
        let remote = hal_sdk::is_remote(thread);
        if remote && !hal_sdk::remote::supports(thread, "send") {
            host::log("not sending: this thread on another computer can't take messages");
            return;
        }
        // A new remote thread takes one message to start: the next waits
        // until it has, or (unconfirmed) until the first is retried or
        // dismissed, which can't start it twice.
        if remote && host::remote_sends(thread).iter().any(|s| s.new_thread && starting(s)) {
            host::log("not sending: the new thread on the other computer is still starting");
            return;
        }
        // Asked of the host only when it could be on: most sends can't.
        let could = match self.orchestrate.get(thread) {
            Some(on) => *on,
            None => !remote && !self.orchestrate_new.is_empty(),
        };
        let orchestrating = could
            && host::thread(thread).is_some_and(|info| {
                self.orchestrate_state(thread, is_fresh(&info), &HostOrchestrate).on
            });
        let st = self.threads.entry(thread.to_owned()).or_default();
        // Images still coming in: send once they're all in (an edit first
        // takes it back; see `InputChanged`).
        if !st.imports.is_empty() {
            st.send_when_imported = Some(queue);
            self.mark_dirty(thread);
            return;
        }
        if st.text.trim().is_empty() && st.attachments.is_empty() {
            return;
        }
        let mut text = std::mem::take(&mut st.text);
        let mentions = std::mem::take(&mut st.mentions);
        // Orchestrate: what was typed, before contexts are added to it.
        let typed = (!remote && orchestrating).then(|| (text.clone(), mentions.clone()));
        // Nothing of this computer goes to another one's thread with it:
        // no mentioned thread's context, no file's.
        let mut contexts: Vec<String> = if remote {
            Vec::new()
        } else {
            mentioned_threads(&text, &mentions, thread)
                .iter()
                .filter_map(|id| thread_context(id))
                .collect()
        };
        let cwd = host::thread(thread).map(|t| t.cwd).unwrap_or_default();
        if !remote {
            contexts.extend(mention_contexts(&text, &cwd));
        }
        for context in contexts {
            text.push_str("\n\n");
            text.push_str(&context);
        }
        // New worktree selected (in the main checkout): move into a new worktree
        // named after the thread's title first (the message waits until the
        // title is in and git is done). A thread moved to an existing worktree
        // sends directly there without creating another one. A new thread on
        // another computer asks that computer to make it.
        let new_worktree = self.worktree.default_new
            && host::thread(thread).is_some_and(|info| can_start_new_worktree(&info));
        // A project with extra folders: the agent decides where, told so
        // with the message.
        let worktree_note =
            new_worktree && !hal_sdk::workspace::extra_folders_of(thread).is_empty();
        // Orchestrate: the host applies the role first, then starts the
        // worktree, so a role it can't apply leaves the draft as it was.
        let orchestrate = typed.is_some();
        // On another computer: that computer gives the role, and refuses the
        // first message, which comes back as a failed send, when it can't.
        let remote_role = remote && orchestrating;
        if new_worktree
            && !worktree_note
            && !orchestrate
            && let Err(err) = host::move_to_new_worktree(thread, &text)
        {
            host::log(&format!("couldn't start in a worktree: {err}"));
        }
        let sent_atts: Vec<Att> = std::mem::take(&mut st.attachments);
        let attachments: Vec<Attachment> = sent_atts.iter().map(Attachment::from).collect();
        st.cursor = 0;
        st.completion = None;
        st.dismissed = None;
        st.hovered_attachment = None;
        self.mark_dirty(thread);
        let sent_atts = if remote {
            self.sent_images.record(thread, text.clone(), queue, sent_atts);
            Vec::new()
        } else {
            self.pin_effort(thread);
            sent_atts
        };
        // The note goes with the message, queued or not: a fresh thread is
        // idle, so it's sent at once either way.
        if orchestrate {
            let mut meta = vec![(ROLE_META.to_owned(), "coordinator".to_owned())];
            if worktree_note {
                meta.push((hal_sdk::workspace::WORKTREE_NOTE_META.to_owned(), String::new()));
            } else if new_worktree {
                meta.push((ROLE_WORKTREE_META.to_owned(), String::new()));
            }
            if let Some((text, mentions)) = typed {
                let sent = Orchestrated { text, mentions, attachments: sent_atts };
                self.orchestrated.insert(thread.to_owned(), sent);
            }
            host::send_with(
                thread,
                &text,
                &attachments,
                &SendOptions { meta, ..Default::default() },
            );
        } else if remote_role {
            let meta = vec![(ROLE_META.to_owned(), "coordinator".to_owned())];
            host::send_with(
                thread,
                &text,
                &attachments,
                &SendOptions { meta, ..Default::default() },
            );
        } else if worktree_note {
            let meta = vec![(hal_sdk::workspace::WORKTREE_NOTE_META.to_owned(), String::new())];
            host::send_with(
                thread,
                &text,
                &attachments,
                &SendOptions { meta, ..Default::default() },
            );
        } else if queue {
            host::queue_message(thread, &text, &attachments);
        } else {
            host::send(thread, &text, &attachments);
        }
        if !queue || worktree_note || orchestrate || remote_role {
            // Scrolled up, the transcript would stay put: bring it down to
            // what was just sent, and follow the reply. (In quiet mode it
            // does stay, with a pill for the message.)
            host::call_plugin("hal.conversation", "follow", &[thread.to_owned()]);
        }
        if self.setup_drafts.remove(thread).is_some() {
            self.save_setup_drafts();
        }
        host::set_input_text(&input_id(thread), "");
    }

    /// Dropped files: images become attachments, anything else an `@mention`.
    /// The host imports the images in the background (large ones are
    /// downscaled); they arrive as `input-attachments` for
    /// "import:<n>:<thread>", and show as pending until then.
    fn attach_paths(&mut self, thread: &str, paths: Vec<String>) {
        // This computer's files mean nothing to another computer's thread:
        // only pictures go there, imported here and uploaded with the
        // message (`attach`), never mentions of local files.
        let remote = hal_sdk::is_remote(thread) && !hal_sdk::remote::supports(thread, "files");
        if remote && !hal_sdk::remote::supports(thread, "attach") {
            return;
        }
        let (images, mut others): (Vec<String>, Vec<String>) =
            paths.into_iter().partition(|path| is_image(path));
        if remote {
            others.clear();
        }
        if !images.is_empty() {
            let n = self.next_import;
            self.next_import += 1;
            self.persistence.next_import_dirty = true;
            self.threads.entry(thread.to_owned()).or_default().imports.start(n);
            self.mark_dirty(thread);
            // For another computer's thread, held in memory only.
            host::import_attachments_for(thread, &format!("import:{n}:{thread}"), &images);
        }
        self.mention_paths(thread, &others);
        host::focus_input(&input_id(thread));
    }

    /// Insert an `@mention` of each path at the cursor, relative to the
    /// thread's folder where it's inside it.
    fn mention_paths(&mut self, thread: &str, paths: &[String]) {
        let cwd = host::thread(thread).map(|t| t.cwd).unwrap_or_default();
        let mentions: String = paths.iter().map(|path| mention(relative_to(path, &cwd))).collect();
        if mentions.is_empty() {
            return;
        }
        for m in mention::parse(&mentions) {
            if let MentionKind::File(path) = m.kind {
                self.remember_file(absolute(&cwd, path));
            }
        }
        self.insert_at_cursor(thread, &mentions);
    }

    /// Insert `text` at the input's cursor, after a space if it would run
    /// into the word before.
    fn insert_at_cursor(&mut self, thread: &str, text: &str) {
        let st = self.threads.entry(thread.to_owned()).or_default();
        let mut at = st.cursor.min(st.text.len());
        while !st.text.is_char_boundary(at) {
            at -= 1;
        }
        let glued = st.text[..at].chars().next_back().is_some_and(|c| !c.is_whitespace());
        let text = if glued && !text.starts_with(char::is_whitespace) {
            format!(" {text}")
        } else {
            text.to_owned()
        };
        host::replace_input_range(&input_id(thread), at as u32, at as u32, &text);
    }

    // ---- Completion ------------------------------------------------------------------

    /// Recompute the popup from the input's text and cursor.
    fn update_completion(&mut self, thread: &str) {
        let st = self.threads.entry(thread.to_owned()).or_default();
        let Some((kind, start, end, query)) = detect(&st.text, st.cursor) else {
            st.dismissed = None;
            st.completion = None;
            st.retries = 0;
            return;
        };
        let allowed = match kind {
            CompletionKind::File => hal_sdk::remote::supports(thread, "files"),
            CompletionKind::Command | CompletionKind::Skill => {
                hal_sdk::remote::supports(thread, "commands")
            }
        };
        if !allowed {
            st.completion = None;
            st.retries = 0;
            return;
        }
        if st.dismissed == Some(start) {
            return;
        }
        // The cursor is at the end of a chip: it's finished, not being typed.
        if st.spans.iter().any(|c| (c.start as usize, c.end as usize) == (start, end)) {
            st.completion = None;
            return;
        }
        // A query with spaces only carries on a popup that's open for this
        // trigger: typing on after a finished mention doesn't search again.
        let several_words = query.contains(char::is_whitespace);
        if several_words && st.completion.as_ref().is_none_or(|c| c.start != start) {
            st.completion = None;
            return;
        }
        let Some(cwd) = host::thread(thread).map(|t| t.cwd) else { return };
        // Another computer's lists wait for it: say so, keeping the text.
        if hal_sdk::is_remote(thread) && !remote::server_connected(thread) {
            let notice = offline_notice(&remote::server_name(thread));
            st.completion = Some(Completion {
                kind,
                start,
                end,
                query,
                items: vec![notice],
                selected: 0,
                top: 0,
            });
            return;
        }
        let items = completion_items(kind, &query, &cwd, thread);
        if items.is_empty() {
            st.completion = None;
            // Nothing has all the words: the user has moved on to prose.
            if several_words {
                return;
            }
            // The project's file index or command list may still be loading.
            if st.retries < MAX_RETRIES && !st.retry_pending {
                st.retries += 1;
                st.retry_pending = true;
                host::set_timer(250, &action("complete", thread));
            }
            return;
        }
        st.retries = 0;
        let selected = match &st.completion {
            Some(c) if c.kind == kind && c.query == query => c.selected,
            _ => 0,
        };
        let mut completion = Completion { kind, start, end, query, items, selected: 0, top: 0 };
        completion.select(selected);
        st.completion = Some(completion);
    }

    /// Draw the input's mentions as chips that open what they name: what
    /// plugins offer (shown by their label), files that exist, and threads
    /// picked or found by title (shown by their title). The mention being
    /// typed (its popup is open) waits until it's finished.
    fn update_spans(&mut self, thread: &str) {
        if !hal_sdk::remote::supports(thread, "files") {
            return;
        }
        let Some(st) = self.threads.get(thread) else { return };
        let typing = st.completion.as_ref().map(|c| c.start);
        let found: Vec<(usize, usize, Result<String, String>)> = mention::parse(&st.text)
            .into_iter()
            .filter(|m| Some(m.range.start) != typing)
            .map(|m| {
                let kind = match m.kind {
                    MentionKind::File(path) => Ok(path.to_owned()),
                    MentionKind::Thread(slug) => Err(slug.to_owned()),
                };
                (m.range.start, m.range.end, kind)
            })
            .collect();
        let cwd = host::thread(thread).map(|t| t.cwd).unwrap_or_default();
        // Another computer's files: nothing here opens them, and checking
        // each would ask that computer once per mention.
        let remote = hal_sdk::is_remote(thread);
        let mut all_threads: Option<Vec<ThreadSummary>> = None;
        let mut sources: Option<Vec<MentionSource>> = None;
        let mut spans = Vec::new();
        let mut missing_files = false;
        for (start, end, kind) in found {
            // What a click does, and the label it's drawn as (empty: its text).
            let offered = kind.as_ref().ok().and_then(|path| mention::tagged(path)).and_then(
                |(kind, token)| {
                    let sources = sources.get_or_insert_with(|| host::mentionables(&cwd));
                    offered_chip(sources, kind, token)
                },
            );
            let resolved = match kind {
                _ if offered.is_some() => offered,
                Ok(_) if remote => None,
                Ok(path) => {
                    let abs = absolute(&cwd, &path);
                    let exists = self.file_exists(&cwd, &path, &abs);
                    missing_files |= !exists;
                    exists.then(|| (format!("open:{}", Ref::file(abs)), String::new()))
                }
                Err(token) => {
                    let picked =
                        self.threads.get(thread).and_then(|st| st.mentions.get(&token).cloned());
                    let named = match picked {
                        Some(id) => {
                            let title = host::thread(&id).and_then(|t| t.title);
                            Some((id, title))
                        }
                        None => {
                            let threads = all_threads.get_or_insert_with(thread_summaries);
                            mention::thread_by_slug(threads, &token)
                                .map(|t| (t.id.clone(), t.title.clone()))
                        }
                    };
                    named.map(|(id, title)| {
                        (
                            format!("open:{}", Ref::thread(id)),
                            title.map(|t| thread_label(&t)).unwrap_or_default(),
                        )
                    })
                }
            };
            if let (Some((action, label)), Ok(start), Ok(end)) =
                (resolved, u32::try_from(start), u32::try_from(end))
            {
                spans.push(InputChip { start, end, action, label });
            }
        }
        let Some(st) = self.threads.get_mut(thread) else { return };
        if missing_files && st.span_retries < MAX_RETRIES && !st.span_retry_pending {
            st.span_retries += 1;
            st.span_retry_pending = true;
            host::set_timer(250, &action("spans", thread));
        }
        // Sent while there are any: the input moves them as text changes, but
        // forgets them when its text is replaced.
        if spans.is_empty() && st.spans.is_empty() {
            return;
        }
        host::set_input_chips(&input_id(thread), &spans);
        st.spans = spans;
    }

    /// Whether the mentioned file `path` (as written; `abs` resolved against
    /// `cwd`) exists: picked or dropped before, or in the project's index.
    fn file_exists(&mut self, cwd: &str, path: &str, abs: &str) -> bool {
        if self.known_files.contains(abs) {
            return true;
        }
        if hal_sdk::path::is_absolute(path) || cwd.is_empty() {
            return false;
        }
        let found = host::search_files(cwd, path, 20).iter().any(|p| p == path);
        if found {
            self.remember_file(abs.to_owned());
        }
        found
    }

    fn remember_file(&mut self, abs: String) {
        if self.known_files.len() >= MAX_KNOWN_FILES {
            self.known_files.clear();
        }
        self.known_files.insert(abs);
    }

    fn accept_completion(&mut self, thread: &str, ix: usize) {
        let Some(st) = self.threads.get_mut(thread) else { return };
        // A notice, not a choice: the menu stays.
        if st.completion.as_ref().and_then(|c| c.items.get(ix)).is_some_and(|i| i.insert.is_empty())
        {
            return;
        }
        let Some(c) = st.completion.take() else { return };
        let Some(item) = c.items.get(ix) else { return };
        if let Some((token, mentioned)) =
            item.insert.trim_end().strip_prefix(THREAD_MENTION).zip(item.thread.clone())
        {
            st.mentions.insert(token.to_owned(), mentioned);
        }
        if c.kind == CompletionKind::File
            && !hal_sdk::is_remote(thread)
            && let Some(MentionKind::File(path)) =
                mention::parse(&item.insert).first().map(|m| m.kind)
            && mention::tagged(path).is_none()
            && let Some(cwd) = host::thread(thread).map(|t| t.cwd)
        {
            self.remember_file(absolute(&cwd, path));
        }
        let id = input_id(thread);
        host::replace_input_range(&id, c.start as u32, c.end as u32, &item.insert);
        host::focus_input(&id);
    }
}

/// The `/` or `@` menu's one row while another computer is offline: a
/// notice, not a choice ([`Completion::takes_keys`]).
fn offline_notice(server: &str) -> CompletionItem {
    CompletionItem {
        icon: "alert".into(),
        group: "Offline".into(),
        thread: None,
        label: format!("{server} is offline"),
        detail: "Its commands and files show once it's back".into(),
        insert: String::new(),
    }
}

/// Find an active `/command` (at the very start), `$skill` or `@mention`
/// ending at the cursor: (kind, start, end, query).
fn detect(text: &str, cursor: usize) -> Option<(CompletionKind, usize, usize, String)> {
    if cursor > text.len() || !text.is_char_boundary(cursor) {
        return None;
    }
    let before = &text[..cursor];
    if let Some(rest) = before.strip_prefix('/')
        && !rest.contains(char::is_whitespace)
    {
        return Some((CompletionKind::Command, 0, cursor, rest.to_owned()));
    }
    // `$` starting the word being typed, and not a price like `$5`.
    let word_start = before
        .char_indices()
        .rfind(|(_, c)| c.is_whitespace())
        .map_or(0, |(i, c)| i + c.len_utf8());
    if let Some(query) = before[word_start..].strip_prefix('$')
        && !query.starts_with(|c: char| c.is_ascii_digit())
    {
        return Some((CompletionKind::Skill, word_start, cursor, query.to_owned()));
    }
    // The query may run on past spaces (`@fix the bu`), to name a thread or
    // task by several words; `update_completion` only follows it there while
    // the popup stays open. A new line ends it.
    let at = before.rfind('@')?;
    let query = &before[at + 1..];
    if query.starts_with(char::is_whitespace) || query.contains('\n') {
        return None;
    }
    // `@` must start a word (so emails like a@b.com don't trigger).
    let starts_word = before[..at].chars().next_back().is_none_or(char::is_whitespace);
    starts_word.then(|| (CompletionKind::File, at, cursor, query.to_owned()))
}

fn completion_items(
    kind: CompletionKind,
    query: &str,
    cwd: &str,
    thread: &str,
) -> Vec<CompletionItem> {
    match kind {
        CompletionKind::File => {
            let sources = host::mentionables(cwd);
            // `@<kind>:…` narrows to what plugins offer of that kind.
            if let Some((kind, rest)) = query.split_once(':')
                && sources.iter().any(|s| s.kind == kind)
            {
                return sources
                    .iter()
                    .filter(|s| s.kind == kind)
                    .flat_map(|s| mentionable_items(s, rest, MAX_ITEMS))
                    .take(MAX_ITEMS)
                    .collect();
            }
            // `@thread:…` and `@file:…` narrow to threads or files.
            if let Some(rest) = query.strip_prefix(THREADS_SOURCE).and_then(|q| q.strip_prefix(':'))
            {
                return thread_items(rest, thread, MAX_ITEMS);
            }
            if let Some(rest) = query.strip_prefix(FILES_SOURCE).and_then(|q| q.strip_prefix(':')) {
                return file_items(cwd, rest, MAX_ITEMS);
            }
            // Otherwise threads come first, then what plugins offer, then
            // files: those the user hasn't hidden (Settings → Composer).
            let hidden = menu_hidden();
            let shown = |source: &str| !hidden.iter().any(|h| h == source);
            let mut items = if shown(THREADS_SOURCE) {
                thread_items(query, thread, MAX_THREAD_ITEMS)
            } else {
                Vec::new()
            };
            items.extend(sources.iter().filter(|s| shown(&s.kind)).flat_map(|s| {
                // `@tas` brings up tasks, matched or not.
                let by_kind = !query.is_empty() && s.kind.starts_with(query);
                mentionable_items(s, if by_kind { "" } else { query }, MAX_PLUGIN_ITEMS)
            }));
            // Paths have no spaces: several words are a thread or task.
            if !query.contains(char::is_whitespace)
                && (shown(FILES_SOURCE) || looks_like_path(query))
            {
                let room = MAX_ITEMS.saturating_sub(items.len());
                items.extend(file_items(cwd, query, room));
            }
            items
        }
        CompletionKind::Command => {
            command_items(&host::thread_commands(thread, false), query, "slash", "Commands")
        }
        CompletionKind::Skill => {
            command_items(&host::thread_commands(thread, true), query, "sparkle", "Skills")
        }
    }
}

/// Up to `limit` of the project's files matching `query`, each inserted as
/// a mention of its path.
fn file_items(cwd: &str, query: &str, limit: usize) -> Vec<CompletionItem> {
    let limit = u32::try_from(limit).unwrap_or(u32::MAX);
    host::search_files(cwd, query, limit)
        .into_iter()
        .map(|path| {
            let (dir, name) = match path.rsplit_once('/') {
                Some((dir, name)) => (dir.to_owned(), name.to_owned()),
                None => (String::new(), path.clone()),
            };
            CompletionItem {
                icon: "file".into(),
                group: "Files".into(),
                thread: None,
                label: name,
                detail: dir,
                insert: mention(&path),
            }
        })
        .collect()
}

/// Whether an `@` query reads as a path (`src/`, `main.rs`): it lists
/// files even when they're hidden from a bare `@`.
fn looks_like_path(query: &str) -> bool {
    query.contains(['/', '.'])
}

/// The sources a bare `@` leaves out ([`MENU_HIDDEN_KEY`]).
fn menu_hidden() -> Vec<String> {
    let Some(saved) = host::kv_get(MENU_HIDDEN_KEY) else { return Vec::new() };
    json::Value::parse(&saved)
        .as_ref()
        .and_then(json::Value::as_array)
        .map(|values| values.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
        .unwrap_or_default()
}

fn set_menu_hidden(hidden: &[String]) {
    let values = hidden.iter().map(|v| json::Value::String(v.clone())).collect();
    let saved = (!hidden.is_empty()).then(|| json::Value::Array(values).to_string());
    host::kv_set(MENU_HIDDEN_KEY, saved.as_deref());
}

/// Up to `limit` of what `source` offers that match `query` (best first,
/// else in the plugin's order), each inserted as `@<kind>:<token> `.
fn mentionable_items(source: &MentionSource, query: &str, limit: usize) -> Vec<CompletionItem> {
    let mut scored: Vec<(u8, &Mentionable)> =
        source.items.iter().filter_map(|m| mentionable_score(query, m).map(|s| (s, m))).collect();
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    let icon = if source.icon.is_empty() { "puzzle" } else { source.icon.as_str() };
    scored
        .into_iter()
        .take(limit)
        .map(|(_, m)| CompletionItem {
            icon: if m.icon.is_empty() { icon } else { m.icon.as_str() }.to_owned(),
            group: source.name.clone(),
            thread: None,
            label: if m.title.is_empty() { m.token.clone() } else { m.title.clone() },
            detail: if m.detail.is_empty() { source.name.clone() } else { m.detail.clone() },
            insert: format!("@{}:{} ", source.kind, m.token),
        })
        .collect()
}

/// How well `query` matches a mentionable (higher is better): every word of
/// it has to match, and the worst match counts. None: no match.
fn mentionable_score(query: &str, m: &Mentionable) -> Option<u8> {
    // `None` sorts before `Some`, so one word not matching makes it `None`;
    // no words at all matches everything.
    query.split_whitespace().map(|word| word_score(word, m)).min().unwrap_or(Some(0))
}

/// How well one word matches a mentionable: its token starting with it, then
/// a word of its title starting with it, then either containing it.
fn word_score(word: &str, m: &Mentionable) -> Option<u8> {
    let query = word.to_lowercase();
    let token = m.token.to_lowercase();
    let title = m.title.to_lowercase();
    if token.starts_with(&query) {
        return Some(3);
    }
    let word_start = title
        .match_indices(&query)
        .any(|(at, _)| !title[..at].chars().next_back().is_some_and(char::is_alphanumeric));
    if word_start {
        return Some(2);
    }
    (token.contains(&query) || title.contains(&query)).then_some(1)
}

/// Commands (or skills) matching `query`, each inserted as `/name `.
fn command_items(
    commands: &[SlashCommand],
    query: &str,
    icon: &str,
    group: &str,
) -> Vec<CompletionItem> {
    let mut scored: Vec<(i32, &SlashCommand)> =
        commands.iter().filter_map(|c| util::fuzzy_score(query, &c.name).map(|s| (s, c))).collect();
    // Prefix matches first, then by score.
    scored.sort_by(|a, b| {
        let pa = a.1.name.starts_with(query);
        let pb = b.1.name.starts_with(query);
        pb.cmp(&pa).then(b.0.cmp(&a.0)).then_with(|| a.1.name.cmp(&b.1.name))
    });
    scored
        .into_iter()
        .take(MAX_ITEMS)
        .map(|(_, c)| {
            let detail = if c.argument_hint.is_empty() {
                c.description.clone()
            } else {
                format!("{}  {}", c.argument_hint, c.description)
            };
            CompletionItem {
                icon: icon.to_owned(),
                group: group.to_owned(),
                thread: None,
                label: format!("/{}", c.name),
                detail,
                insert: format!("/{} ", c.name),
            }
        })
        .collect()
}

/// A thread `@thread:` can name: this computer's or a paired computer's.
struct ThreadTarget {
    summary: ThreadSummary,
    /// Its project: the folder here, the qualified project id on another
    /// computer.
    project: String,
    /// Where the menu says it is: its project's folder name, then the
    /// computer's name for another computer's thread.
    place: String,
}

/// Every thread `@thread:` can name: this computer's, then each paired
/// computer's, as last heard.
fn thread_targets() -> Vec<ThreadTarget> {
    let servers = host::remote_servers();
    let names = hal_sdk::remote::display_names(&servers);
    let shares = servers
        .iter()
        .zip(names)
        .filter_map(|(server, name)| Some((name, host::remote_threads(&server.id)?)))
        .collect();
    targets_from(host::threads(), &host::projects(), shares)
}

/// [`thread_targets`] from what the host lists: `local` threads (each in its
/// project among `projects`, else its folder), then the threads of each
/// paired computer's share, by that computer's name.
fn targets_from(
    local: Vec<ThreadSummary>,
    projects: &[Project],
    shares: Vec<(String, host::RemoteShare)>,
) -> Vec<ThreadTarget> {
    let mut targets: Vec<ThreadTarget> = local
        .into_iter()
        .map(|t| {
            let (project, place) = match projects.iter().find(|p| p.threads.contains(&t.id)) {
                Some(p) => (p.path.clone(), p.name.clone()),
                None => (t.cwd.clone(), hal_sdk::remote::project_name(&t.cwd).to_owned()),
            };
            ThreadTarget { summary: t, project, place }
        })
        .collect();
    for (computer, share) in shares {
        let names: HashMap<&str, &str> =
            share.projects.iter().map(|p| (p.id.as_str(), p.name.as_str())).collect();
        targets.extend(share.threads.into_iter().map(|t| {
            let name = names
                .get(t.project.as_str())
                .copied()
                .unwrap_or_else(|| hal_sdk::remote::project_name(&t.path));
            ThreadTarget {
                place: format!("{name} · {computer}"),
                project: t.project,
                summary: t.summary,
            }
        }));
    }
    targets
}

/// Every thread `@thread:` can name, for [`mention::thread_by_slug`].
fn thread_summaries() -> Vec<ThreadSummary> {
    thread_targets().into_iter().map(|t| t.summary).collect()
}

/// Up to `limit` other threads whose title matches `query`: those in the composer's
/// project first, then the rest, each most recently updated first.
fn thread_items(query: &str, current: &str, limit: usize) -> Vec<CompletionItem> {
    let targets = thread_targets();
    // A remote draft isn't listed yet: ask for its project.
    let project = targets
        .iter()
        .find(|t| t.summary.id == current)
        .map(|t| t.project.clone())
        .or_else(|| host::remote_thread_info(current).map(|t| t.project));
    // A remote thread's count is only what's held here: don't ask.
    let has_items = |id: &str| hal_sdk::is_remote(id) || host::thread_item_count(id) > 0;
    menu_threads(targets, current, project.as_deref(), query, has_items)
        .into_iter()
        .take(limit)
        .map(|t| {
            let title = t.summary.title.unwrap_or_default();
            CompletionItem {
                icon: "message".into(),
                group: "Threads".into(),
                thread: Some(t.summary.id),
                insert: format!("{THREAD_MENTION}{} ", slug(&title)),
                label: title,
                detail: format!("Thread · {}", t.place),
            }
        })
        .collect()
}

/// What the `@` menu offers in thread `current`'s composer (in `project`)
/// for `query`, in order: [`offered_thread`]s that `has_items`, sorted by
/// [`sort_threads`]. Another computer's thread gets no context from here
/// (see `submit`), so its composer offers only that computer's threads,
/// which it can read itself.
fn menu_threads(
    targets: Vec<ThreadTarget>,
    current: &str,
    project: Option<&str>,
    query: &str,
    has_items: impl Fn(&str) -> bool,
) -> Vec<ThreadTarget> {
    let server = hal_sdk::remote::server_id(current);
    let mut offered: Vec<ThreadTarget> = targets
        .into_iter()
        .filter(|t| t.summary.id != current && offered_thread(&t.summary, query))
        .filter(|t| server.is_none() || hal_sdk::remote::server_id(&t.summary.id) == server)
        .filter(|t| has_items(&t.summary.id))
        .collect();
    sort_threads(&mut offered, project);
    offered
}

/// Whether the `@` menu offers `thread` for `query`: it has a title with
/// every word of `query`, and no thread started it. Subthreads (workers,
/// reviewers) would crowd out the threads people talk about.
fn offered_thread(thread: &ThreadSummary, query: &str) -> bool {
    if matches!(thread.parent, Some(ThreadParent::Thread(_))) {
        return false;
    }
    let Some(title) = thread.title.as_deref() else { return false };
    let (lower, slugged) = (title.to_lowercase(), slug(title));
    query
        .to_lowercase()
        .split_whitespace()
        .all(|word| lower.contains(word) || slugged.contains(word))
}

/// `targets` in `project` first, then the rest, each newest first.
fn sort_threads(targets: &mut [ThreadTarget], project: Option<&str>) {
    targets.sort_by_key(|t| {
        (Some(t.project.as_str()) != project, std::cmp::Reverse(t.summary.updated_at))
    });
}

/// Thread ids mentioned in `text` as `@thread:<slug>`, in order, deduplicated.
fn mentioned_threads(text: &str, picked: &HashMap<String, String>, current: &str) -> Vec<String> {
    let mut threads: Option<Vec<ThreadSummary>> = None;
    let mut ids: Vec<String> = Vec::new();
    for m in mention::parse(text) {
        let MentionKind::Thread(token) = m.kind else { continue };
        let id = picked.get(token).cloned().or_else(|| {
            let threads = threads.get_or_insert_with(thread_summaries);
            mention::thread_by_slug(threads, token).map(|t| t.id.clone())
        });
        if let Some(id) = id.filter(|id| id != current && !ids.contains(id)) {
            ids.push(id);
        }
    }
    ids
}

/// The text of the last message sent in `thread`, without the mentioned
/// threads' context `submit` added to it.
fn last_sent(thread: &str) -> Option<String> {
    host::thread_items(thread).iter().rev().find_map(|key| {
        match host::thread_item(thread, key.id) {
            Some(Item::User((text, _))) => Some(without_thread_context(&text).to_owned()),
            _ => None,
        }
    })
}

/// `text` up to the first `<thread-context …>` or `<mention-context …>`
/// block `submit` appended.
fn without_thread_context(text: &str) -> &str {
    let at =
        ["\n\n<thread-context ", "\n\n<mention-context "].iter().filter_map(|m| text.find(m)).min();
    at.map_or(text, |at| &text[..at]).trim_end()
}

/// The chip for `@<kind>:<token>` if a plugin offers it: (its click action,
/// its label).
fn offered_chip(sources: &[MentionSource], kind: &str, token: &str) -> Option<(String, String)> {
    sources.iter().filter(|s| s.kind == kind).find_map(|s| {
        let item = s.items.iter().find(|i| i.token == token)?;
        let action = if s.open_method.is_empty() {
            String::new()
        } else {
            format!("call:{}:{}:{token}", s.plugin, s.open_method)
        };
        Some((action, item.label.clone()))
    })
}

/// A `<mention-context …>` block for each thing plugins offer that `text`
/// mentions (once each): whose it is and how it looks, so the conversation
/// can draw it as a chip, and its context for Claude (a task's description),
/// if it has any.
fn mention_contexts(text: &str, cwd: &str) -> Vec<String> {
    let mut tagged: Vec<(&str, &str)> = Vec::new();
    for m in mention::parse(text) {
        if let MentionKind::File(path) = m.kind
            && let Some(found) = mention::tagged(path)
            && !tagged.contains(&found)
        {
            tagged.push(found);
        }
    }
    if tagged.is_empty() {
        return Vec::new();
    }
    let sources = host::mentionables(cwd);
    tagged
        .into_iter()
        .filter_map(|(kind, token)| {
            let (source, item) = sources
                .iter()
                .filter(|s| s.kind == kind)
                .find_map(|s| Some((s, s.items.iter().find(|i| i.token == token)?)))?;
            let context = host::mention_context(&source.plugin, kind, token).unwrap_or_default();
            let sent = SentMention {
                kind: kind.to_owned(),
                token: token.to_owned(),
                plugin: source.plugin.clone(),
                open_method: source.open_method.clone(),
                title: item.title.clone(),
                label: item.label.clone(),
                icon: if item.icon.is_empty() { source.icon.clone() } else { item.icon.clone() },
            };
            Some(sent.block(&context))
        })
        .collect()
}

/// The newest of `lines` (given newest first) that fit in `budget` bytes
/// with a newline after each, oldest first, and whether older ones were left
/// out. Always at least one, however long; `lines` isn't read past the one
/// that doesn't fit.
fn newest_within(lines: impl Iterator<Item = String>, budget: usize) -> (Vec<String>, bool) {
    let mut kept: Vec<String> = Vec::new();
    let mut len = 0;
    let mut cut = false;
    for line in lines {
        if len + line.len() > budget && !kept.is_empty() {
            cut = true;
            break;
        }
        len += line.len() + 1;
        kept.push(line);
    }
    kept.reverse();
    (kept, cut)
}

/// A mentioned thread's conversation, condensed for Claude: messages and
/// one line per tool call; thinking and notices are left out.
fn thread_context(id: &str) -> Option<String> {
    let info = host::thread(id)?;
    // Newest first, read only as far as the budget reaches.
    let lines = host::thread_items(id).into_iter().rev().filter_map(|key| {
        match host::thread_item(id, key.id)? {
            Item::User((text, attachments)) => {
                // Not the context its own mentions carried: that nests and
                // grows with every hop, and Claude can open those threads.
                let mut line = format!("User: {}", without_thread_context(&text));
                if !attachments.is_empty() {
                    write!(line, " [{} image(s)]", attachments.len()).ok();
                }
                Some(line)
            }
            Item::Assistant((text, _)) if !text.trim().is_empty() => {
                Some(format!("Assistant: {}", text.trim()))
            }
            Item::Tool(tool) => {
                let summary = tool.summary.lines().next().unwrap_or_default();
                Some(format!("[{}] {summary}", tool.name))
            }
            _ => None,
        }
    });
    let (kept, cut) = newest_within(lines, MAX_TRANSCRIPT_CHARS);
    let mut body = String::new();
    if hal_sdk::is_remote(id) {
        // Only what was loaded here: the reader can fetch the rest.
        writeln!(
            body,
            "(on another computer: only what this one holds of it; \
                        `hal thread show {id}` reads it all)"
        )
        .ok();
    }
    if cut {
        body.push_str("(earlier entries omitted)\n");
    }
    body.push_str(&kept.join("\n"));
    let title = info.title.unwrap_or_else(|| "Untitled".into()).replace('"', "'");
    let session = info.session_id.map(|s| format!(" session=\"{s}\"")).unwrap_or_default();
    // The id is what `hal thread show|wait|send` take, so the reader can act on it.
    Some(format!(
        "<thread-context id=\"{id}\" title=\"{title}\" cwd=\"{}\"{session}>\n{body}\n</thread-context>",
        info.cwd
    ))
}

/// The pane `view` is in, by the slot its ancestor (or itself) has in the
/// layout: `pane-3` for both `pane-3` and its header, `pane-3/header`. A slot
/// outlives the views in it, which are mounted afresh when the pane shows
/// something else. None for views outside the layout (modals), not on
/// screen, or in the sidebar: like the tiling layout's accent, a click there
/// doesn't move the focused pane.
fn pane_of(view: u64) -> Option<String> {
    pane_in(&host::views(), view)
}

/// [`pane_of`], in `views` as `host::views` lists them.
fn pane_in(views: &[ViewEntry], view: u64) -> Option<String> {
    let mut at = views.iter().find(|v| v.id == view)?;
    loop {
        let parent = views.iter().find(|w| Some(w.id) == at.parent)?;
        if parent.slot == "layout" && parent.parent.is_none() {
            let pane = at.slot.split('/').next().unwrap_or_default();
            return (at.plugin != "hal.sidebar").then(|| pane.to_owned());
        }
        at = parent;
    }
}

/// How a thread mention's chip reads: `@` and the thread's title (trimmed, so
/// an untitled-looking one still shows its text).
fn thread_label(title: &str) -> String {
    let title = title.trim();
    if title.is_empty() { String::new() } else { format!("@{title}") }
}

/// Open what a mention chip names: a thread where `open` puts it (with the
/// keyboard), a file beside the conversation unless it's on screen already.
fn open_mention(reference: &str) {
    let shown = host::views().iter().any(|v| v.reference == reference);
    let placement =
        if reference.starts_with("file:") && !shown { Placement::Beside } else { Placement::Auto };
    host::open(reference, placement);
    // Typing goes on in the thread switched to, once its composer is drawn.
    if let Some(thread) = Ref::parse(reference).as_ref().and_then(|r| r.id_of(Ref::THREAD)) {
        host::set_timer(30, &action("focus", thread));
    }
}

/// `path` as written in a mention, made absolute against `cwd`.
fn absolute(cwd: &str, path: &str) -> String {
    hal_sdk::path::join(cwd, path)
}

fn mention(path: &str) -> String {
    if path.contains(' ') { format!("@\"{path}\" ") } else { format!("@{path} ") }
}

fn relative_to<'a>(path: &'a str, cwd: &str) -> &'a str {
    let cwd = cwd.trim_end_matches('/');
    if cwd.is_empty() {
        return path;
    }
    path.strip_prefix(cwd).and_then(|p| p.strip_prefix('/')).unwrap_or(path)
}

fn is_image(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, ext)| IMAGE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

// ---- Rendering ---------------------------------------------------------------------------

/// Precomputed per-render composer layout and fresh-thread state.
struct ComposerRender<'a> {
    width: f32,
    pane_focused: bool,
    fresh: bool,
    worktree_ok: bool,
    location: Option<&'a WorkLocation>,
}

impl Composer {
    /// `ctx.width`: the view's width (0 before the first layout). `ctx.pane_focused`:
    /// the pane it's in has focus (the card is outlined in the accent).
    #[expect(
        clippy::too_many_lines,
        reason = "single UI builder assembling the composer card, toolbar, and overlays"
    )]
    fn composer(
        &self,
        thread: &str,
        info: &ThreadInfo,
        remote_sends: &[host::RemoteSend],
        ctx: &ComposerRender<'_>,
    ) -> El {
        let &ComposerRender { width, pane_focused, fresh, worktree_ok, location } = ctx;
        let project_ok = fresh;
        let empty = ThreadState::default();
        let st = self.threads.get(thread).unwrap_or(&empty);
        let open = self.menu.as_ref().filter(|(t, _)| t == thread).map(|(_, m)| *m);
        let running = info.status == ThreadStatus::Running;
        let is_remote = hal_sdk::is_remote(thread);
        let is_remote_draft = hal_sdk::remote::is_draft(thread);
        let can_attach = hal_sdk::remote::supports(thread, "attach");
        let can_settings = hal_sdk::remote::supports(thread, "settings");
        let can_interrupt = hal_sdk::remote::supports(thread, "interrupt");
        let can_files = hal_sdk::remote::supports(thread, "files");
        let can_commands = hal_sdk::remote::supports(thread, "commands");
        let draft_starting = is_remote && remote_sends.iter().any(|s| s.new_thread && starting(s));
        let has_content =
            !st.text.trim().is_empty() || !st.attachments.is_empty() || !st.imports.is_empty();
        let can_submit = has_content && !draft_starting;
        let show_hints = fresh || is_remote_draft;
        // The first message of a thread waiting for its worktree shows in the
        // transcript already (the conversation draws it), not as queued.
        let starting = is_starting(thread, info);
        let waiting = if starting { &info.outbox[1..] } else { &info.outbox[..] };

        // The composer's own keys (send, queue, newline, as bound), plus the
        // popup's or the menu's while one is open.
        let mut intercept = self.keys.intercepted();
        if st.completion.as_ref().is_some_and(Completion::takes_keys) {
            intercept.extend(COMPLETION_KEYS.iter().map(|k| (*k).to_owned()));
        } else if st.completion.is_some() || open.is_some() {
            intercept.push("escape".into());
        }
        // Up in an empty input recalls the last message (`last_sent`);
        // otherwise it moves the cursor.
        if st.text.is_empty() && st.completion.is_none() {
            intercept.push("up".into());
        }
        let intercept: Vec<&str> = intercept.iter().map(String::as_str).collect();

        let (selected_model, model_label, effort) = if is_remote {
            let fetched = host::remote_models(thread);
            let choice = hal_sdk::remote::resolve_model(info, fetched.as_deref());
            let eff =
                hal_sdk::remote::effort(info, &choice.effort_levels).map(|e| effort_label(&e));
            (choice.id, choice.name, eff)
        } else {
            let models = self.models.get();
            let (id, label) = model_name(info, models);
            let eff = pinned_effort(info, models).map(|e| effort_label(&e));
            (id, label, eff)
        };
        let model = match &effort {
            Some(effort) => format!("{model_label} · {effort}"),
            None => model_label.clone(),
        };
        // The account it runs on, once its provider has more than one (on
        // another computer, that computer's, as its list says).
        let account = {
            let all = self.accounts_of(thread);
            let model = selected_model.as_deref();
            model_menu::accounts_for(info, &all, model).filter(|a| a.several()).and_then(|a| {
                let id = model_menu::current_account(info, &all, model)?;
                let a = a.list.iter().find(|a| a.id == id)?;
                Some((a.initials.clone(), a.name.clone()))
            })
        };
        let model_glyph = if is_remote {
            // The server's model, by the provider its id names; nothing of
            // this computer's providers.
            remote::model_glyph(&remote_facts(&info.id), selected_model.as_deref())
        } else {
            selected_model
                .as_deref()
                .and_then(|id| PROVIDERS.with(|p| p.borrow().provider_id(id).map(provider_icon)))
                .unwrap_or_else(|| model_icon(info))
        };
        let (_, mode_label, _) =
            MODES.iter().find(|(m, _, _)| *m == info.mode).unwrap_or(&MODES[0]);
        let mode_color = match info.mode {
            PermissionMode::FullAccess => "warning",
            PermissionMode::Plan => "info",
            _ => "text-muted",
        };

        let stop = (running && can_interrupt).then(|| {
            div()
                .size(32.)
                .flex_none()
                .flex_row()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg("surface-hover")
                .border_1()
                .border_color("border-strong")
                .hover(|s| s.bg("border-strong"))
                .tooltip("Stop (esc)")
                .on_click(action("stop", thread))
                .child(icon("stop").size(14.).text_color("text"))
        });
        let send = (!running || has_content).then(|| {
            let tip = if draft_starting {
                Some("Waiting for the first message to start this thread".to_owned())
            } else if running {
                Some(format!(
                    "Send now: the agent reads it at its next step ({}). {} queues it for after this turn.",
                    hal_sdk::util::mac_or("⏎", "enter"),
                    hal_sdk::util::mac_or("⌘⏎", "cmd-enter"),
                ))
            } else {
                None
            };
            div()
                .size(32.)
                .flex_none()
                .flex_row()
                .items_center()
                .justify_center()
                .rounded_full()
                .when(can_submit, |d| {
                    d.bg_gradient(180., "accent-hover", "accent")
                        .hover(|s| s.bg("accent-hover"))
                        .on_click(action("send", thread))
                })
                .when(!can_submit, |d| d.bg("surface-hover"))
                .when_some(tip, |d, tip| d.tooltip(tip))
                .child(icon("arrow-up").size(16.).text_color(if can_submit {
                    "app-bg"
                } else {
                    "text-faint"
                }))
        });

        // The card's inner width: the view, less its padding, the card's (12)
        // and its border (1). Below COMPACT_BELOW the cache timer folds into
        // the context chip (a dot, the time in its popover); below TIGHT_BELOW
        // the mode shows only its icon and the chip drops its bar; below
        // ICONS_ONLY_BELOW the model does too. In between, the model label
        // truncates.
        // The Orchestrate chip shows its name only when the card isn't
        // compact; what it takes counts against the others.
        let inner = (width - 2. * side_padding(width)).min(CONTENT_MAX_W) - 26.;
        let compact = width > 0. && inner < COMPACT_BELOW;
        let OrchestrateState { on, shown: chip } =
            self.orchestrate_state(thread, fresh, &HostOrchestrate);
        let room = inner
            - if !chip {
                0.
            } else if compact {
                CHIP_ICON_W
            } else {
                CHIP_W
            };
        let tight = width > 0. && room < TIGHT_BELOW;
        // Too little room for even "Opus…": the model shows only its icon.
        let icons_only = width > 0. && room < ICONS_ONLY_BELOW;
        let cache =
            info.cache_expires_at.map(|at| CacheStatus::new(at, info.cache_ttl.unwrap_or(300)));
        let toolbar = div()
            .flex_row()
            .items_center()
            .gap(4.)
            .min_w_0()
            // Too narrow for everything: images still come by paste or drop.
            .when(can_attach && !icons_only, |d| {
                d.child(
                    div()
                        .flex_none()
                        .p(4.)
                        .rounded(6.)
                        .text_color("text-faint")
                        .hover(|s| s.bg("surface-hover").text_color("text"))
                        .tooltip("Attach images (or paste / drop them)")
                        .on_click(action("attach", thread))
                        .child(icon("paperclip").size(16.)),
                )
            })
            // Shrinks down to about "Opus…".
            .when(can_settings, |d| {
                d.child(
                    ui::menu_trigger(if icons_only { String::new() } else { model_label })
                        .icon(model_glyph)
                        // Only the icon when that's all that fits (with an
                        // account badge, the effort pushed Send out): the
                        // tooltip still names both.
                        .suffix(
                            effort
                                .filter(|_| !icons_only)
                                .map(|e| format!("· {e}"))
                                .unwrap_or_default(),
                        )
                        .on_click(format!("menu:model:{thread}"))
                        .tooltip(match self.keys.label(Switch::Model) {
                            Some(key) => format!("{model} ({key})"),
                            None => model,
                        })
                        .menu_opt((open == Some(Menu::Model)).then(|| self.model_menu(info)))
                        .into_el()
                        .when(icons_only, |d| d.flex_none())
                        .when(!icons_only, |d| d.min_w(84.)),
                )
                .when_some(account, |d, (initials, name)| {
                    d.child(
                        ui::account_badge(initials)
                            .tooltip(format!("Account: {name}"))
                            .on_click(format!("menu:model:{thread}")),
                    )
                })
                .child(
                    ui::menu_trigger(if tight { String::new() } else { (*mode_label).to_owned() })
                        .icon("shield")
                        .color(mode_color)
                        .on_click(format!("menu:mode:{thread}"))
                        .menu_opt((open == Some(Menu::Mode)).then(|| mode_menu(info)))
                        .into_el()
                        .when(tight, |d| d.tooltip(format!("Permissions: {mode_label}")))
                        // Short and worth reading whole (Full access is a warning).
                        .flex_none(),
                )
            })
            // Also when the plugin went off with it on: it can be turned off.
            // On another computer, when that one takes roles and its own
            // Orchestrator plugin is on, whatever this one's is.
            .when(chip, |d| {
                d.child(orchestrate_chip(thread, on, compact, self.keys.orchestrate.as_deref()))
            })
            .child(div().flex_1().min_w(4.))
            .when_some(cache.as_ref().filter(|_| !compact || info.context.is_none()), |d, c| {
                d.child(cache_indicator(c))
            })
            .when_some(info.context.as_ref(), |d, usage| {
                d.child(context_meter(
                    thread,
                    usage,
                    open,
                    cache.as_ref().filter(|_| compact),
                    tight,
                ))
            })
            .when_some(send, |d, send| d.child(send))
            .when_some(stop, |d, stop| d.child(stop));

        let room = if width > 0. { inner } else { f32::MAX };
        let menu_w = if width > 0. { (width - 2. * side_padding(width)).min(360.) } else { 360. };
        let placeholder = remote::placeholder(thread, can_files, can_commands, room);
        let card_id = format!("composer-card-{thread}");
        let card = div()
            .id(card_id.clone())
            .flex_col()
            .gap(8.)
            .p(12.)
            .rounded(16.)
            .bg("surface")
            .border_1()
            .border_color(if !pane_focused && st.focused { "border-strong" } else { "border" })
            .when(!pane_focused, |d| d.hover(|s| s.border_color("border-strong")))
            .shadow()
            .when(can_attach || can_files, |d| d.on_drop(action("drop", thread)))
            .when(can_files, |d| d.mention_drop_target(action("insert", thread)))
            .on_click(action("focus", thread))
            .cursor_text()
            .when(!st.attachments.is_empty() || !st.imports.is_empty(), |d| {
                d.child(attachments(thread, st))
            })
            .child(div().px(4.).text_color("text").line_height(1.5).child(
                text_input(input_id(thread), placeholder).intercept(&intercept).max_lines(12),
            ))
            .child(toolbar);

        div()
            .w_full()
            .max_w(CONTENT_MAX_W)
            .relative()
            .flex_col()
            .when(running, |d| d.child(status_line(thread, info)))
            .when(starting, |d| d.child(starting_line()))
            .when(!waiting.is_empty(), |d| d.child(outbox(thread, waiting, running)))
            .when(!remote_sends.is_empty(), |d| {
                d.child(remote::sends_view(
                    thread,
                    remote_sends,
                    &remote::server_name(thread),
                    remote::server_connected(thread),
                ))
            })
            .child(
                // Zero-height strip at the card's top edge: the completion
                // popup hangs above it at the card's full width, and a new
                // thread's project menu centers above it.
                div()
                    .w_full()
                    .h(0.)
                    .relative()
                    .when_some(st.completion.as_ref(), |d, c| {
                        d.child(completion_popup(thread, c, tight))
                    })
                    // The project and worktree menus stay inside a narrow pane.
                    .when(project_ok && open == Some(Menu::Project), |d| {
                        d.child(
                            div().w_full().h(0.).flex_row().justify_center().child(
                                div()
                                    .w_full()
                                    .max_w(360.)
                                    .h(0.)
                                    .relative()
                                    .child(self.project_menu(thread, menu_w)),
                            ),
                        )
                    })
                    .when(worktree_ok && open == Some(Menu::Worktree), |d| {
                        let Some(loc) = location else { return d };
                        d.child(
                            div().w_full().h(0.).flex_row().justify_center().child(
                                div()
                                    .w_full()
                                    .max_w(360.)
                                    .h(0.)
                                    .relative()
                                    .child(self.worktree_menu(thread, loc, menu_w)),
                            ),
                        )
                    }),
            )
            .child(card)
            .when(pane_focused, |d| {
                d.child(div().halo(Halo {
                    target: card_id,
                    color: faded("accent", 0.65),
                    reach: 0.,
                    radius: 16.,
                    clip: None,
                }))
            })
            // A new thread: what the keys do, so nothing needs the mouse.
            .when(show_hints, |d| d.child(self.key_hints(can_settings, project_ok, worktree_ok)))
    }

    /// "↩ send · ⇧⇥ mode · ⌥P model · ⌥O project · ⌥W worktree", as bound.
    fn key_hints(&self, settings: bool, project: bool, worktree: bool) -> El {
        let mut hints: Vec<String> = Vec::new();
        if let Some(send) = self.keys.send.first() {
            hints.push(format!("{} send", util::pretty_keys(send)));
        }
        for switch in Switch::ALL {
            match switch {
                Switch::Model | Switch::Mode if !settings => continue,
                Switch::Project if !project => continue,
                Switch::Worktree if !worktree => continue,
                _ => {}
            }
            if let Some(key) = self.keys.label(switch) {
                hints.push(format!("{key} {}", switch.hint()));
            }
        }
        // One chip per key, wrapping onto more lines in a narrow pane.
        div()
            .pt(8.)
            .px(8.)
            .flex_row()
            .flex_wrap()
            .justify_center()
            // Words ("Shift+Tab mode") need more room between them than glyphs.
            .gap(if util::mac_keys() { 6. } else { 12. })
            .text_xs()
            .text_color("text-faint")
            .children(hints.into_iter().map(|h| div().flex_none().child(h)))
    }
}

fn mode_menu(info: &ThreadInfo) -> El {
    let allowed = thread_modes(info);
    ui::menu_frame(OverlayAnchor::AboveLeft, "close-menu")
        .id("mode-menu")
        .w(360.)
        .max_h(420.)
        .scroll_y()
        .children(MODES.iter().enumerate().filter(|(_, (m, _, _))| allowed.contains(m)).map(
            |(i, (mode, label, desc))| {
                ui::menu_item(*label)
                    .icon("shield")
                    .description(*desc)
                    .selected(info.mode == *mode)
                    .on_click(action("mode", i))
            },
        ))
}

/// The permission modes thread `info` may use: those its model's provider
/// declares, else every mode.
fn thread_modes(info: &ThreadInfo) -> Vec<PermissionMode> {
    let value =
        info.model.clone().or_else(|| host::thread_provider(&info.id).map(|p| format!("{p}:")));
    value.map_or_else(|| models::ALL_MODES.to_vec(), |v| modes_for(&info.id, &v))
}

/// The permission modes a thread on qualified model `value` may use.
fn modes_for(thread: &str, value: &str) -> Vec<PermissionMode> {
    if hal_sdk::is_remote(thread) {
        remote_facts(thread).modes(value)
    } else {
        FACTS.with(|f| f.borrow().modes(value))
    }
}

/// Plain text shown in the read-only composer card when `send` isn't supported.
/// For a remote thread that's when its computer was forgotten (no name to
/// show any more), or a new thread's draft that's gone.
fn readonly_message(is_remote: bool, server_name: Option<&str>) -> String {
    match (is_remote, server_name) {
        (true, Some(name)) => {
            format!("Read-only — this thread can't take messages on {name} any more.")
        }
        (true, None) => "Read-only — that computer isn't paired any more. \
                         Pair it again in Settings → Remote to send."
            .to_owned(),
        (false, _) => "Read-only — sending messages isn't available for this thread.".to_owned(),
    }
}

/// `info`, with no turn running or waiting while it's a paired computer's
/// thread and that computer is offline or hasn't sent its list on this
/// connection (the host knows no activity for it): its tab shows nothing
/// live then, so no "Working for Ns" or stop button either.
fn quiet_if_stale(mut info: ThreadInfo) -> ThreadInfo {
    if hal_sdk::is_remote(&info.id) && hal_sdk::thread_activity([info.id.as_str()]).is_empty() {
        info.status = ThreadStatus::Idle;
        info.needs_input = false;
        info.pending_question = false;
        info.turn_elapsed_ms = None;
    }
    info
}

/// Shown in place of the editable composer when `thread-support(thread, "send")`
/// isn't `Supported`. No text input, no send button, no fake dropdowns.
fn readonly_composer(thread: &str, info: Option<&ThreadInfo>, width: f32) -> El {
    let is_remote = hal_sdk::is_remote(thread);
    let server = (is_remote && hal_sdk::remote::server_of(thread).is_some())
        .then(|| remote::server_name(thread));
    let message = readonly_message(is_remote, server.as_deref());
    let running = info.is_some_and(|i| i.status == ThreadStatus::Running);
    let needs_input = info.is_some_and(|i| i.needs_input);
    let pending_question = info.is_some_and(|i| i.pending_question);
    let inner = (width - 2. * side_padding(width)).min(CONTENT_MAX_W) - 26.;
    let show_meta = width <= 0. || inner >= TIGHT_BELOW;
    let model = info
        .filter(|_| show_meta)
        .map(|i| i.model_label.trim())
        .filter(|m| !m.is_empty())
        .map(str::to_owned);
    let status = running.then(|| {
        let label = if needs_input {
            if pending_question { "Waiting for an answer" } else { "Waiting for approval" }
        } else {
            "Working"
        };
        div()
            .flex_row()
            .items_center()
            .gap(8.)
            .px(8.)
            .pb(8.)
            .text_xs()
            .text_color("text-muted")
            .child(spinner())
            .child(label)
    });
    let card = div()
        .id(format!("composer-readonly-{thread}"))
        .flex_row()
        .items_center()
        .gap(10.)
        .px(14.)
        .py(11.)
        .rounded(16.)
        .bg("surface")
        .border_1()
        .border_color("border")
        .child(
            icon(if is_remote { "cpu" } else { "info" })
                .size(14.)
                .flex_none()
                .text_color("text-faint"),
        )
        .child(div().flex_1().min_w_0().text_sm().text_color("text-muted").child(message))
        .when_some(model, |d, label| {
            d.child(
                div()
                    .flex_none()
                    .max_w(160.)
                    .truncate()
                    .px(8.)
                    .py(3.)
                    .rounded(6.)
                    .bg("app-bg")
                    .border_1()
                    .border_color("border")
                    .text_xs()
                    .text_color("text-faint")
                    .child(label),
            )
        });
    div().w_full().max_w(CONTENT_MAX_W).flex_col().when_some(status, |d, s| d.child(s)).child(card)
}

fn status_line(thread: &str, info: &ThreadInfo) -> El {
    let label = if info.needs_input {
        if waiting_on_question(thread) {
            "Waiting for your answer".to_owned()
        } else {
            "Waiting for your approval".to_owned()
        }
    } else {
        format!("Working for {}s", info.turn_elapsed_ms.unwrap_or_default() / 1000)
    };
    div()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(8.)
        .pb(8.)
        .text_xs()
        .text_color("text-muted")
        .child(spinner())
        .child(label)
        .when(hal_sdk::remote::supports(thread, "interrupt"), |d| {
            d.child(text("esc to interrupt").text_color("text-faint"))
        })
}

/// Under a thread waiting for its worktree before its first turn.
fn starting_line() -> El {
    div()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(8.)
        .pb(8.)
        .text_xs()
        .text_color("text-muted")
        .child(spinner())
        .child("Starting in a new worktree")
}

/// Is the pending prompt an AskUserQuestion (vs. a tool permission)?
fn waiting_on_question(thread: &str) -> bool {
    host::thread_items(thread).iter().rev().take(40).any(|key| {
        matches!(
            host::thread_item(thread, key.id),
            Some(Item::Tool(tool)) if tool.permission == PermissionState::Pending && tool.name == "AskUserQuestion"
        )
    })
}

fn attachments(thread: &str, st: &ThreadState) -> El {
    div()
        .flex_row()
        .flex_wrap()
        .gap(8.)
        .px(4.)
        .children(st.attachments.iter().enumerate().map(|(i, att)| {
            let hovered = st.hovered_attachment == Some(i);
            div()
                .id(format!("attachment-{thread}-{i}"))
                .relative()
                .size(56.)
                .rounded(8.)
                .overflow_hidden()
                .border_1()
                .border_color("border-strong")
                .tooltip(att.name.clone())
                .cursor_pointer()
                .on_click(format!("preview-attachment:{i}:{thread}"))
                .on_hover(format!("hover-attachment:{i}:{thread}"))
                .child(image(att.path.clone()).size_full().object_cover())
                .when(hovered, |d| {
                    d.child(
                        div()
                            .absolute()
                            .top(2.)
                            .right(2.)
                            .size(16.)
                            .flex_row()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(rgba(0x0000_00d9))
                            .tooltip("Remove")
                            .on_click(format!("remove-attachment:{i}:{thread}"))
                            .child(icon("x").size(10.).text_color("text")),
                    )
                })
        }))
        .children((0..st.imports.pending()).map(|i| {
            // Still being imported.
            div()
                .id(format!("importing-{thread}-{i}"))
                .size(56.)
                .rounded(8.)
                .border_1()
                .border_color("border-strong")
                .flex_row()
                .items_center()
                .justify_center()
                .tooltip("Attaching…")
                .child(spinner())
        }))
        .when(st.send_when_imported.is_some() && !st.imports.is_empty(), |d| {
            d.child(
                div()
                    .self_center()
                    .text_xs()
                    .text_color("text-muted")
                    .child("Sends once attached · edit to cancel"),
            )
        })
}

fn completion_popup(thread: &str, c: &Completion, tight: bool) -> El {
    let title = popup_title(&c.items);
    // A notice alone takes no keys but Escape; a narrow card has room for
    // the title only.
    let keys = if !c.takes_keys() {
        "esc close"
    } else if tight {
        ""
    } else {
        "↑↓ navigate · ↵ insert · esc close"
    };
    // A command's or skill's name matters more than its description; a
    // file's or thread's label is the long part.
    let names_first = c.kind != CompletionKind::File || !c.takes_keys();
    let end = (c.top + VISIBLE_ITEMS).min(c.items.len());
    let above = c.top;
    let below = c.items.len() - end;
    div()
        .absolute()
        .left(0.)
        .right(0.)
        .bottom(8.)
        .flex_col()
        .p(4.)
        .rounded(12.)
        .bg("surface-raised")
        .border_1()
        .border_color("border-strong")
        .shadow()
        .child(
            div()
                .flex_row()
                .justify_between()
                .gap(8.)
                .overflow_hidden()
                .px(8.)
                .py(4.)
                .text_xs()
                .text_color("text-faint")
                .child(text(title).min_w_0().truncate())
                .when(!keys.is_empty(), |d| d.child(text(keys).flex_none())),
        )
        .when(above > 0, |d| d.child(more_row(above, "↑")))
        .children(c.items[c.top..end].iter().enumerate().map(|(row, item)| {
            let i = c.top + row;
            // A notice (another computer offline) is read, not picked.
            let notice = item.insert.is_empty();
            let selected = i == c.selected && !notice;
            let label = text(item.label.clone()).min_w_0().truncate().text_sm().text_color("text");
            // A file's or thread's label (a long title) shrinks much sooner
            // than its detail (`#12 · high`, a folder); a command's name
            // stays whole (up to a point) and its description shrinks.
            let label = if names_first { label.flex_none().max_w(240.) } else { label.shrink(4.) };
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .px(8.)
                .py(4.)
                .rounded(8.)
                .when(selected, |d| d.bg("surface-hover"))
                .when(!notice, |d| {
                    d.hover(|s| s.bg("surface-hover")).on_click(format!("pick:{i}:{thread}"))
                })
                .overflow_hidden()
                .child(icon(&item.icon).size(14.).flex_none().text_color(if selected {
                    "accent"
                } else if notice {
                    "text-muted"
                } else {
                    "text-faint"
                }))
                .child(label)
                .child(
                    text(item.detail.clone())
                        .when(names_first, |d| d.flex_1())
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color("text-faint"),
                )
        }))
        .when(below > 0, |d| d.child(more_row(below, "↓")))
}

/// What the popup lists, by its items' groups in order: "Threads, Tasks & Files".
fn popup_title(items: &[CompletionItem]) -> String {
    let mut groups: Vec<&str> = Vec::new();
    for item in items {
        if !groups.contains(&item.group.as_str()) {
            groups.push(&item.group);
        }
    }
    match groups.split_last() {
        None => String::new(),
        Some((last, [])) => (*last).to_owned(),
        Some((last, rest)) => format!("{} & {last}", rest.join(", ")),
    }
}

fn more_row(n: usize, arrow: &str) -> El {
    div().px(8.).py(2.).text_xs().text_color("text-faint").child(format!("{arrow} {n} more"))
}

// ---- Context meter --------------------------------------------------------------------

fn context_fraction(usage: &ContextUsage) -> f32 {
    (usage.total_tokens as f32 / usage.max_tokens.max(1) as f32).clamp(0., 1.)
}

/// Calm until auto-compaction (or the hard limit) gets close.
fn context_level_color(usage: &ContextUsage) -> &'static str {
    let limit = usage.auto_compact_at.unwrap_or(usage.max_tokens).max(1);
    let level = usage.total_tokens as f32 / limit as f32;
    if level >= 0.9 {
        "danger"
    } else if level >= 0.75 {
        "warning"
    } else {
        "text-muted"
    }
}

/// Stable color per category; unknown ids fall back to the palette by position.
fn context_category_color(id: &str, ix: usize) -> &'static str {
    match id {
        "messages" => "series-1",
        "system_tools" => "series-2",
        "mcp_tools" => "series-7",
        "custom_agents" => "series-3",
        "memory_files" => "series-4",
        "skills" => "series-6",
        "system_prompt" => "series-8",
        _ => ["series-5", "series-3", "series-4", "series-7"][ix % 4],
    }
}

/// Compact token count: 980, 21.1k, 967k, 1M, 1.5M.
fn format_tokens(tokens: u64) -> String {
    let one_decimal = |n: f64| format!("{n:.1}").trim_end_matches(".0").to_owned();
    match tokens {
        0..1_000 => tokens.to_string(),
        1_000..100_000 => format!("{}k", one_decimal(tokens as f64 / 1e3)),
        100_000..1_000_000 => format!("{}k", tokens / 1_000),
        _ => format!("{}M", one_decimal(tokens as f64 / 1e6)),
    }
}

/// What happens next to a message nothing holds back: a queued one waits
/// for the running turn to end, or, in an idle thread (its provider still
/// starting, say), just to be sent; a steered one is read at the next step.
fn pending_status(queued: bool, running: bool) -> &'static str {
    match (queued, running) {
        (true, true) => "Queued for after this turn",
        (true, false) => "Waiting to send",
        (false, _) => "The agent reads this at its next step",
    }
}

/// Messages on their way: steered ones Claude hasn't read yet, and queued ones
/// waiting to be sent (after the turn, if one runs), which can be edited, sent
/// now or dropped.
/// One that may have been delivered already (its agent stopped before saying
/// it had it) is the user's to send again or discard; the queue waits on it.
///
/// `running` says whether a turn is going: a queued message in an idle
/// thread waits to be sent (while the provider starts, say), not for a turn.
fn outbox(thread: &str, outgoing: &[Outgoing], running: bool) -> El {
    let can_send_queued = hal_sdk::remote::supports(thread, "send-queued");
    // While a message may have been delivered, the queue waits for the
    // user's decision on it, not for a turn. That holds a message queued
    // ahead of it too: sending that one now would only put it behind.
    let unconfirmed: Vec<bool> = outgoing
        .iter()
        .map(|o| o.state == OutgoingState::Queued && host::outgoing_unconfirmed(thread, o.id))
        .collect();
    let total_unconfirmed = unconfirmed.iter().filter(|&&u| u).count();
    let mut unconfirmed_above = 0;
    let rows: Vec<El> = outgoing
        .iter()
        .zip(unconfirmed)
        .map(|(o, unconfirmed)| {
            let queued = o.state == OutgoingState::Queued;
            let waits = queued && !unconfirmed && total_unconfirmed > 0;
            let waits_label = match (unconfirmed_above, total_unconfirmed - unconfirmed_above) {
                (1, _) => "Waits for the message above",
                (0, 1) => "Waits for the message below",
                (0, _) => "Waits for the messages below",
                _ => "Waits for the messages above",
            };
            unconfirmed_above += usize::from(unconfirmed);
            let preview = o.text.lines().next().unwrap_or("").to_owned();
            // A message from another thread or a plugin says so.
            let preview = match host::outgoing_sender(thread, o.id) {
                Some(sender) if sender.name.is_empty() => format!("From another thread: {preview}"),
                Some(sender) if sender.is_user() || sender.reference.starts_with("plugin:") => {
                    format!("From {}: {preview}", sender.name)
                }
                Some(sender) => format!("From “{}”: {preview}", sender.name),
                None => preview,
            };
            let preview = if o.attachments > 0 {
                format!(
                    "{preview}  (+{} image{})",
                    o.attachments,
                    if o.attachments == 1 { "" } else { "s" }
                )
            } else {
                preview
            };
            // `primary` stands out a little: what the row asks for.
            let small = |label: &str, act: String, tip: &str, primary: bool| {
                div()
                    .flex_none()
                    .nowrap()
                    .px(6.)
                    .py(2.)
                    .rounded(5.)
                    .text_xs()
                    .medium()
                    .when(primary, |d| {
                        d.bg("surface-raised").border_1().border_color("border").text_color("text")
                    })
                    .when(!primary, |d| d.text_color("text-muted"))
                    .hover(|s| s.bg("surface-hover").text_color("text"))
                    .cursor_pointer()
                    .tooltip(tip)
                    .on_click(act)
                    .child(label.to_owned())
            };
            let id = format!("{thread}:{}", o.id);
            let actions: Vec<El> = if unconfirmed {
                let mut actions = Vec::new();
                if can_send_queued {
                    actions.push(small(
                        "Send again",
                        action("unqueue", format!("{id}:send")),
                        "The agent may have it already. Send it again anyway",
                        true,
                    ));
                }
                actions.push(small(
                    "Discard",
                    action("unqueue", id),
                    "Drop it: the agent may have had it. What's queued behind it goes on",
                    false,
                ));
                actions
            } else if queued {
                let mut actions = Vec::new();
                // It couldn't go before the message that may have been
                // delivered is settled.
                if can_send_queued && !waits {
                    actions.push(small(
                        "Send now",
                        action("unqueue", format!("{id}:send")),
                        "Send now for the agent to read at its next step",
                        false,
                    ));
                }
                actions.push(small(
                    "Edit",
                    action("unqueue", format!("{id}:edit")),
                    "Back into the input",
                    false,
                ));
                actions.push(
                    icon_button("x").flex_none().tooltip("Remove").on_click(action("unqueue", id)),
                );
                actions
            } else {
                Vec::new()
            };
            let (bg, border, status_color) = if unconfirmed {
                ("warning-soft", faded("warning", 0.35), "warning")
            } else {
                ("surface", Color::from("border"), "text-faint")
            };
            let status = if unconfirmed {
                "May have been delivered"
            } else if waits {
                waits_label
            } else {
                pending_status(queued, running)
            };
            // The message on one line, what happens to it on the next. When
            // the pane is too narrow (or the text too large) for both the
            // message and its actions, the actions wrap onto their own line
            // rather than squeezing the message out or clipping.
            div()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(8.)
                .px(10.)
                .py(6.)
                .rounded(10.)
                .bg(bg)
                .border_1()
                .border_color(border)
                .child(
                    div()
                        .flex_1()
                        .min_w(140.)
                        .flex_row()
                        .items_center()
                        .gap(8.)
                        .child(if unconfirmed {
                            icon("alert").size(13.).flex_none().text_color("warning")
                        } else {
                            icon(if queued { "list" } else { "arrow-up" })
                                .size(13.)
                                .flex_none()
                                .text_color("text-faint")
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex_col()
                                .gap(2.)
                                .child(div().text_sm().text_color("text").truncate().child(preview))
                                .child(
                                    div()
                                        .text_xs()
                                        .truncate()
                                        .text_color(status_color)
                                        .when(unconfirmed, |d| d.medium())
                                        .child(status),
                                ),
                        ),
                )
                .when(!actions.is_empty(), |d| {
                    d.child(
                        div()
                            .flex_none()
                            .flex_row()
                            .items_center()
                            .justify_end()
                            .gap(4.)
                            .children(actions),
                    )
                })
        })
        .collect();
    div().flex_col().gap(4.).px(4.).pb(8.).children(rows)
}

/// Time left on Claude's prompt cache for this conversation. After it expires
/// the next message re-sends the whole context at full price.
struct CacheStatus {
    /// "Cache 4:31" or "Cache expired".
    label: String,
    color: &'static str,
    /// What the cache is, for a tooltip or the context popover.
    about: String,
    expired: bool,
}

impl CacheStatus {
    fn new(expires_at: u64, ttl: u32) -> Self {
        let left = expires_at.saturating_sub(host::now());
        let lifetime = if ttl >= 3600 { "1 hour" } else { "5 minutes" };
        let (label, color) = if left == 0 {
            ("Cache expired".to_owned(), "text-faint")
        } else {
            let color = if left <= 60 { "warning" } else { "text-faint" };
            (format!("Cache {}:{:02}", left / 60, left % 60), color)
        };
        let about = format!(
            "This conversation stays cached for {lifetime} after each request. Sending before it \
             expires is cheaper and faster; after, the whole context is sent again at full price."
        );
        CacheStatus { label, color, about, expired: left == 0 }
    }
}

fn cache_indicator(cache: &CacheStatus) -> El {
    div()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(4.)
        .px(6.)
        .py(4.)
        .rounded(6.)
        .text_xs()
        .nowrap()
        .text_color(cache.color)
        .tooltip(cache.about.clone())
        .child(cache.label.clone())
}

/// Compact context-window gauge for the toolbar; click for the breakdown.
/// With `cache` (narrow panes) it also carries the prompt cache: a dot that
/// dims once it expires (amber in the last minute), and the timer in the popover.
/// `tight`: no bar, just the percentage.
fn context_meter(
    thread: &str,
    usage: &ContextUsage,
    open: Option<Menu>,
    cache: Option<&CacheStatus>,
    tight: bool,
) -> El {
    let is_open = open == Some(Menu::Context);
    let percent = (context_fraction(usage) * 100.).round() as u32;
    div()
        .flex_row()
        .items_center()
        .flex_none()
        .gap(6.)
        .px(8.)
        .py(4.)
        .mr(4.)
        .rounded(6.)
        .text_xs()
        .text_color("text-muted")
        .when(is_open, |d| d.bg("surface-hover"))
        .hover(|s| s.bg("surface-hover"))
        .tooltip(match cache {
            Some(c) => format!("Context window · {}", c.label),
            None => "Context window".to_owned(),
        })
        .on_click(format!("menu:context:{thread}"))
        .when_some(cache, |d, c| {
            let dot = match (c.expired, c.color) {
                (true, _) => "border-strong",
                (false, "warning") => "warning",
                _ => "text-muted",
            };
            d.child(div().size(6.).flex_none().rounded_full().bg(dot))
        })
        .when(!tight, |d| {
            d.child(div().w(28.).h(4.).rounded_full().overflow_hidden().bg("border-strong").child(
                div().h_full().w_frac(context_fraction(usage)).bg(context_level_color(usage)),
            ))
        })
        .child(text(format!("{percent}%")).nowrap())
        .when(is_open, |d| d.child(context_popover(usage, cache)))
}

/// The `/context` breakdown: a stacked bar plus one row per category.
/// With `cache`, the prompt cache's timer heads it.
fn context_popover(usage: &ContextUsage, cache: Option<&CacheStatus>) -> El {
    let max = usage.max_tokens.max(1) as f32;
    let share = |tokens: u64| (tokens as f32 / max).clamp(0., 1.);
    let percent = |tokens: u64| {
        let p = tokens as f32 / max * 100.;
        if tokens > 0 && p < 1. { "<1%".to_owned() } else { format!("{p:.0}%") }
    };
    let used: Vec<(&ContextSlice, &str)> = usage
        .slices
        .iter()
        .filter(|c| c.kind == "used" && c.tokens > 0)
        .enumerate()
        .map(|(ix, c)| (c, context_category_color(&c.id, ix)))
        .collect();
    let buffer = usage.slices.iter().find(|c| c.kind == "buffer");
    let free = usage.slices.iter().find(|c| c.kind == "free");

    let row = |swatch: &str, name: &str, tokens: u64| {
        div()
            .flex_row()
            .items_center()
            .gap(8.)
            .py(2.)
            .text_xs()
            .child(div().size(8.).flex_none().rounded(2.).bg(swatch))
            .child(text(name.to_owned()).flex_1().min_w_0().truncate().text_color("text-muted"))
            .child(text(format_tokens(tokens)).text_color("text"))
            .child(text(percent(tokens)).w(34.).flex_none().text_right().text_color("text-faint"))
    };

    let mut rows: Vec<El> = Vec::new();
    for (c, color) in &used {
        rows.push(row(color, &c.name, c.tokens));
        // What the conversation itself is made of, nested under "Messages".
        if c.id == "messages" {
            for (name, tokens) in &usage.message_parts {
                rows.push(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(8.)
                        .pl(16.)
                        .py(1.)
                        .text_xs()
                        .child(
                            text(name.clone())
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color("text-faint"),
                        )
                        .child(text(format_tokens(*tokens)).text_color("text-muted"))
                        .child(
                            text(percent(*tokens))
                                .w(34.)
                                .flex_none()
                                .text_right()
                                .text_color("text-faint"),
                        ),
                );
            }
        }
    }
    if let Some(b) = buffer.filter(|b| b.tokens > 0) {
        rows.push(row("border-strong", &b.name, b.tokens));
    }
    if let Some(f) = free {
        rows.push(row("surface-hover", &f.name, f.tokens));
    }

    let subtitle = match usage.auto_compact_at {
        Some(at) => {
            format!("{} used · auto-compacts at {}", percent(usage.total_tokens), format_tokens(at))
        }
        None => format!("{} used · auto-compact off", percent(usage.total_tokens)),
    };

    ui::menu_frame(OverlayAnchor::AboveRight, "close-menu")
        .id("context-popover")
        .w(300.)
        .gap(8.)
        .p(12.)
        .when_some(cache, |d, c| {
            d.child(
                div()
                    .flex_col()
                    .gap(4.)
                    .pb(8.)
                    .border_b(1.)
                    .border_color("border")
                    .child(text(c.label.clone()).text_sm().medium().text_color(
                        match (c.expired, c.color) {
                            (true, _) => "text-muted",
                            (false, "warning") => "warning",
                            _ => "text",
                        },
                    ))
                    .child(text(c.about.clone()).text_xs().text_color("text-faint")),
            )
        })
        .child(
            div()
                .flex_row()
                .items_baseline()
                .justify_between()
                .child(text("Context window").text_sm().medium().text_color("text"))
                .child(
                    text(format!(
                        "{} / {}",
                        format_tokens(usage.total_tokens),
                        format_tokens(usage.max_tokens)
                    ))
                    .text_xs()
                    .text_color("text-muted"),
                ),
        )
        .child(
            div()
                .flex_row()
                .w_full()
                .h(8.)
                .rounded_full()
                .overflow_hidden()
                .bg("surface-hover")
                .children(
                    used.iter().map(|(c, color)| div().h_full().w_frac(share(c.tokens)).bg(*color)),
                )
                .child(div().flex_1())
                .when_some(buffer, |d, b| {
                    d.child(div().h_full().w_frac(share(b.tokens)).bg("border-strong"))
                }),
        )
        .child(text(subtitle).text_xs().text_color("text-faint"))
        .child(div().flex_col().pt(4.).border_t(1.).border_color("border").children(rows))
}

/// Effort a thread uses when none is chosen. Effort is always pinned
/// explicitly rather than left to the CLI ("Auto").
const DEFAULT_EFFORT: &str = "high";

/// Effort levels the thread's model accepts (empty = no effort support).
fn effort_levels(info: &ThreadInfo, models: &[ModelInfo]) -> Vec<String> {
    // Used when the catalog doesn't know the model.
    const FALLBACK: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
    let (current, _) = model_name(info, models);
    models
        .iter()
        .find(|m| m.value != "default" && current.as_deref() == Some(model_id(m).as_str()))
        .map(|m| m.effort_levels.clone())
        .unwrap_or_else(|| {
            if info.effort_levels.is_empty() {
                FALLBACK.iter().map(|l| (*l).to_owned()).collect()
            } else {
                info.effort_levels.clone()
            }
        })
}

/// The effort the thread runs at: its chosen level if the model accepts it,
/// else `DEFAULT_EFFORT` (or the model's top level below it). `None` only for
/// models without effort support.
fn pinned_effort(info: &ThreadInfo, models: &[ModelInfo]) -> Option<String> {
    let levels = effort_levels(info, models);
    if let Some(effort) = info.effort.as_ref().filter(|e| levels.contains(e)) {
        return Some(effort.clone());
    }
    if levels.iter().any(|l| l == DEFAULT_EFFORT) {
        return Some(DEFAULT_EFFORT.to_owned());
    }
    levels.last().cloned()
}

/// The Orchestrate toggle: the new thread starts as the coordinator.
fn orchestrate_chip(thread: &str, on: bool, icon_only: bool, key: Option<&str>) -> El {
    let tip = if on {
        "Orchestrate is on: this thread starts as the coordinator. Click to turn it off."
    } else {
        "Orchestrate: start this thread as the coordinator, with the role's model and prompt \
         (Settings → Roles)."
    };
    let tip = match key {
        Some(key) => format!("{tip} ({key})"),
        None => tip.to_owned(),
    };
    // On is the open look (a filled background), not `bordered`: that one has
    // a border, more padding and larger text, so the chip grew when clicked.
    ui::menu_trigger(if icon_only { String::new() } else { "Orchestrate".to_owned() })
        .icon("orchestra")
        .color(if on { "accent" } else { "text-muted" })
        .chevron(false)
        .open(on)
        .tooltip(tip)
        .on_click(action("orchestrate", thread))
        .into_el()
        .flex_none()
}

/// The Orchestrate chip of a thread (see [`Composer::orchestrate_state`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct OrchestrateState {
    on: bool,
    shown: bool,
}

/// What [`Composer::orchestrate_state`] asks the host, only when it needs it.
trait OrchestrateHost {
    /// The Orchestrator plugin is loaded here.
    fn loaded(&self) -> bool;
    /// The project folder a local thread is in, if any.
    fn project_of(&self, thread: &str) -> Option<String>;
    /// Another computer's thread takes roles (its Orchestrator plugin is on).
    fn takes_roles(&self, thread: &str) -> bool;
}

struct HostOrchestrate;

impl OrchestrateHost for HostOrchestrate {
    fn loaded(&self) -> bool {
        hal_sdk::plugin_loaded(ORCHESTRATOR)
    }

    fn project_of(&self, thread: &str) -> Option<String> {
        project::current(&host::projects(), thread).map(|p| p.path.clone())
    }

    fn takes_roles(&self, thread: &str) -> bool {
        hal_sdk::remote::supports(thread, "orchestrate")
    }
}

/// Where the Orchestrate command came from.
#[derive(Debug, PartialEq, Eq)]
enum Target {
    /// Its key, in the composer of this thread (it's scoped to our views).
    Composer(String),
    /// ⌘K: no view comes with it.
    Palette,
    /// Its key in another of our views (Settings' models panel): nothing.
    None,
}

/// Where the Orchestrate command goes, by the view that had the keyboard.
fn orchestrate_target(view: Option<&ViewInfo>) -> Target {
    match view {
        None => Target::Palette,
        Some(v) if v.surface == COMPOSER_PANEL => {
            explicit_thread(&v.reference, &v.props).map_or(Target::None, Target::Composer)
        }
        Some(_) => Target::None,
    }
}

/// The first key of `keys`, as macOS shows it; none when it's unbound.
fn key_label(keys: &[String]) -> Option<String> {
    keys.first().map(|k| util::pretty_keys(k))
}

/// The projects whose new threads start with Orchestrate on, from what
/// is published on [`ORCHESTRATE_NEW`]: the Orchestrator plugin's
/// `projects` list. Anything else, or a value that doesn't read: none.
fn orchestrate_new(published: &[hal_sdk::channels::ChannelValue]) -> HashSet<String> {
    let mut on = HashSet::new();
    for v in published.iter().filter(|v| v.plugin == ORCHESTRATOR && v.key == "projects") {
        let Some(list) = hal_sdk::json::Value::parse(&v.value) else { continue };
        let folders = list.as_array().into_iter().flatten().filter_map(|f| f.as_str());
        on.extend(folders.map(str::to_owned));
    }
    on
}

/// A thread that hasn't started: nothing sent, nothing waiting. On another
/// computer, a new thread's draft whose first message hasn't gone.
fn is_fresh(info: &ThreadInfo) -> bool {
    is_fresh_with(info, None)
}

/// [`is_fresh`], optionally reusing already-fetched `remote_sends`.
fn is_fresh_with(info: &ThreadInfo, remote_sends: Option<&[host::RemoteSend]>) -> bool {
    if hal_sdk::is_remote(&info.id) {
        return hal_sdk::remote::is_draft(&info.id)
            && host::remote_draft(&info.id).is_some_and(|d| d.thread.is_none())
            && remote_sends
                .map_or_else(|| host::remote_sends(&info.id).is_empty(), |s| s.is_empty());
    }
    info.session_id.is_none() && info.outbox.is_empty() && host::thread_item_count(&info.id) == 0
}

/// Whether `info`'s thread can be moved to another local project before its
/// first message.
fn can_change_project(info: &ThreadInfo) -> bool {
    is_fresh(info)
}

/// The thread hasn't started, but its first message is on its way: it waits
/// for the thread's worktree (and the title it's named after). Nothing else
/// leaves a message in the outbox of a thread with an empty transcript.
fn is_starting(thread: &str, info: &ThreadInfo) -> bool {
    !hal_sdk::is_remote(thread)
        && info.session_id.is_none()
        && info.status != ThreadStatus::Running
        && info.outbox.first().is_some_and(|o| !host::outgoing_unconfirmed(thread, o.id))
        && host::thread_item_count(thread) == 0
}

/// The thread can open the worktree selector: it hasn't started and it's in
/// a local git repository (main checkout or an existing linked worktree).
/// Never a chat with no project, even if its folder became a repository.
fn can_pick_worktree_with(info: &ThreadInfo, fresh: bool, loc: Option<&WorkLocation>) -> bool {
    fresh
        && hal_sdk::remote::supports(&info.id, "files")
        && loc.is_some_and(|l| l.checkout.is_some())
        && !project::is_projectless(&info.id)
}

/// The thread should create a new worktree on send: it hasn't started and it's
/// in the repository's main checkout (not already in an existing worktree).
fn can_start_new_worktree(info: &ThreadInfo) -> bool {
    is_fresh(info)
        && host::thread_location(&info.id).is_some_and(|l| l.checkout.is_some() && !l.worktree)
        && !project::is_projectless(&info.id)
}

impl Composer {
    /// Store the pinned effort on the thread, so the CLI never picks its own.
    pub(crate) fn pin_effort(&mut self, thread: &str) {
        let Some(info) = host::thread(thread) else { return };
        let models = self.ensure_models();
        let effort = pinned_effort(&info, models);
        if effort != info.effort {
            host::set_effort(thread, effort.as_deref());
        }
    }
}

/// Settings → Composer: what new threads start with.
fn settings_section(models: &[ModelInfo], active_thread: Option<&str>, hl: Option<&str>) -> El {
    let defaults = host::new_thread_defaults();
    let model_options: Vec<(String, String)> =
        std::iter::once((String::new(), "Same as the current thread".to_owned()))
            .chain(latest_models(models, defaults.model.as_deref()).into_iter().map(|m| {
                let id = model_id(m);
                let label = models::pretty_model_id(&id);
                (id, label)
            }))
            .collect();
    // Every level some model offers, in the usual order.
    const LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
    let offered: Vec<&str> = LEVELS
        .into_iter()
        .filter(|l| models.iter().any(|m| m.effort_levels.iter().any(|e| e == l)))
        .collect();
    let levels = if offered.is_empty() { LEVELS.to_vec() } else { offered };
    let effort_options: Vec<(String, String)> =
        std::iter::once((String::new(), "Same as the current thread".to_owned()))
            .chain(levels.into_iter().map(|l| (l.to_owned(), effort_label(l))))
            .collect();
    // Plan isn't a starting mode: it's something you switch into.
    let mode_options: Vec<(String, String)> =
        std::iter::once((String::new(), "The last one you picked".to_owned()))
            .chain(
                MODES
                    .iter()
                    .filter(|(m, _, _)| *m != PermissionMode::Plan)
                    .map(|(_, label, _)| ((*label).to_owned(), (*label).to_owned())),
            )
            .collect();
    let mode_value = defaults
        .mode
        .and_then(|mode| {
            MODES.iter().find(|(m, _, _)| *m == mode).map(|(_, label, _)| (*label).to_owned())
        })
        .unwrap_or_default();
    let group = |title: &str, act: &str, options: Vec<(String, String)>, current: &str| {
        let id = act.trim_start_matches("default-");
        div()
            .flex_col()
            .gap(6.)
            .child(ui::section_heading_highlighted(title, hl == Some(id)))
            .child(div().flex_row().flex_wrap().gap(6.).children(options.into_iter().map(
                |(value, label)| {
                    ui::chip(label).selected(value == current).on_click(action(act, &value))
                },
            )))
    };
    div()
        .size_full()
        .scroll_y()
        .p(18.)
        .flex_col()
        .gap(16.)
        .child(
            text("What a new thread starts with. Each thread can still change its own in the composer.")
                .text_xs()
                .text_color("text-muted"),
        )
        .child(group("Model", "default-model", model_options, defaults.model.as_deref().unwrap_or_default()))
        .when(models.is_empty(), |d| {
            d.child(text("No enabled provider has listed any models yet.").text_xs().text_color("text-faint"))
        })
        .child(group("Effort", "default-effort", effort_options, defaults.effort.as_deref().unwrap_or_default()))
        .child(group("Permission mode", "default-mode", mode_options, &mode_value))
        .child(div().h(1.).bg("border"))
        .child(menu_sources_section(active_thread, hl == Some("at-menu")))
        .child(div().h(1.).bg("border"))
        .child(
            div()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(8.)
                .child(
                    text("Override provider, model, or effort for a specific repository in Projects.")
                        .text_xs()
                        .text_color("text-muted"),
                )
                .child(
                    div()
                        .px(10.)
                        .py(5.)
                        .rounded(6.)
                        .border_1()
                        .border_color("border")
                        .text_xs()
                        .text_color("text-muted")
                        .hover(|s| s.bg("surface-hover").text_color("text"))
                        .on_click("open-project-settings")
                        .child("Project settings…"),
                ),
        )
}

/// Settings → Composer: what a bare `@` lists, each source a chip to show
/// or hide it. Plugins' sources are those offered in the active thread's
/// project.
fn menu_sources_section(active_thread: Option<&str>, highlighted: bool) -> El {
    let cwd = active_thread.and_then(host::thread).map(|t| t.cwd);
    let mut sources = vec![
        (THREADS_SOURCE.to_owned(), "Threads".to_owned()),
        (FILES_SOURCE.to_owned(), "Files".to_owned()),
    ];
    for s in cwd.map(|cwd| host::mentionables(&cwd)).unwrap_or_default() {
        if !sources.iter().any(|(kind, _)| *kind == s.kind) {
            sources.push((s.kind, s.name));
        }
    }
    let hidden = menu_hidden();
    let prefixes: Vec<String> = sources.iter().map(|(kind, _)| format!("@{kind}:")).collect();
    div()
        .flex_col()
        .gap(6.)
        .child(ui::section_heading_highlighted("What @ lists", highlighted))
        .child(div().flex_row().flex_wrap().gap(6.).children(sources.into_iter().map(
            |(kind, name)| {
                let shown = !hidden.contains(&kind);
                ui::chip(name).selected(shown).on_click(action("at-menu", &kind))
            },
        )))
        .child(
            text(format!(
                "A hidden source still lists for its prefix ({}), and files for a path (with / or .).",
                prefixes.join(", ")
            ))
            .text_xs()
            .text_color("text-muted"),
        )
}

fn effort_label(effort: &str) -> String {
    match effort {
        "xhigh" => "Extra high".into(),
        "max" => "Max".into(),
        other => {
            let mut chars = other.chars();
            chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
        }
    }
}

export_plugin!(Composer);

#[cfg(test)]
mod tests {
    #[test]
    fn mentioned_paths_are_made_absolute() {
        assert_eq!(absolute("/p", "src/a.rs"), "/p/src/a.rs");
        assert_eq!(absolute("C:/p", r"src\a.rs"), "C:/p/src/a.rs");
        assert_eq!(absolute("C:/p", "D:/x"), "D:/x");
    }

    #[test]
    fn the_orchestrate_chip_keeps_its_size_when_on() {
        // Everything but the colors, node by node: padding, gap, text and icon size.
        let layout = |on: bool, icon_only: bool| -> Vec<String> {
            orchestrate_chip("t1", on, icon_only, None)
                .into_nodes()
                .into_iter()
                .map(|node| {
                    let kept = node.style.iter().map(|s| format!("{s:?}"));
                    let kept = kept.filter(|s| {
                        !s.starts_with("Style::Bg(") && !s.starts_with("Style::TextColor(")
                    });
                    format!("{:?} {:?}", node.kind, kept.collect::<Vec<_>>())
                })
                .collect()
        };
        for icon_only in [false, true] {
            assert_eq!(layout(true, icon_only), layout(false, icon_only), "icon only: {icon_only}");
        }
        // The root is the last node; its hover style has a background either way.
        let root =
            |on: bool| orchestrate_chip("t1", on, false, None).into_nodes().pop().expect("root");
        let has_bg = |on: bool| root(on).style.iter().any(|s| matches!(s, Style::Bg(_)));
        assert!(has_bg(true), "on has a background");
        assert!(!has_bg(false), "off has none");
        let on = format!("{:?}", root(true).style);
        assert!(on.contains("accent"), "on is in the accent color: {on}");
        assert!(!on.contains("Border"), "no border: it would add a pixel each side");
    }

    use super::*;

    fn summary(id: &str, title: Option<&str>, updated_at: u64) -> ThreadSummary {
        ThreadSummary {
            id: id.into(),
            title: title.map(Into::into),
            cwd: "/p".into(),
            status: ThreadStatus::Idle,
            updated_at,
            needs_input: false,
            pending_question: false,
            plugin_source: None,
            parent: None,
            background: false,
        }
    }

    /// The `@` menu matches every word of the query against the title, and
    /// leaves out threads another thread started (workers, reviewers).
    #[test]
    fn the_at_menu_skips_subthreads_and_untitled_threads() {
        let fix = summary("a", Some("Fix the build"), 1);
        assert!(offered_thread(&fix, ""));
        assert!(offered_thread(&fix, "BUILD fix"));
        assert!(offered_thread(&fix, "the-build"));
        assert!(!offered_thread(&fix, "fix tests"));
        assert!(!offered_thread(&summary("b", None, 1), ""));
        let worker =
            ThreadSummary { parent: Some(ThreadParent::Thread("a".into())), ..fix.clone() };
        assert!(!offered_thread(&worker, "fix"));
        // A plugin's thread isn't a subthread.
        let plugin = ThreadSummary { parent: Some(ThreadParent::Plugin("p".into())), ..fix };
        assert!(offered_thread(&plugin, "fix"));
    }

    /// The composer's project comes first, then every other project's
    /// (another computer's included), each newest first.
    #[test]
    fn the_at_menu_lists_this_projects_threads_first() {
        let target = |id: &str, project: &str, updated_at| ThreadTarget {
            summary: summary(id, Some(id), updated_at),
            project: project.into(),
            place: String::new(),
        };
        let mut targets = vec![
            target("other-new", "/q", 9),
            target("remote-newest", "remote:s1:/p", 10),
            target("here-old", "/p", 1),
            target("here-new", "/p", 5),
        ];
        sort_threads(&mut targets, Some("/p"));
        let order: Vec<&str> = targets.iter().map(|t| t.summary.id.as_str()).collect();
        assert_eq!(order, ["here-new", "here-old", "remote-newest", "other-new"]);
        // No project known: newest first.
        sort_threads(&mut targets, None);
        assert_eq!(targets[0].summary.id, "remote-newest");
    }

    /// Local threads belong to the project that lists them (a worktree
    /// thread's folder is elsewhere), and read as its name; remote ones
    /// read as their project's name there and their computer's.
    #[test]
    fn thread_targets_take_projects_not_folders() {
        let worktree = ThreadSummary {
            cwd: "/me/app/.hal/worktrees/fix".into(),
            ..summary("w", Some("Fix"), 1)
        };
        let loose = ThreadSummary { cwd: "/me/notes".into(), ..summary("n", Some("Notes"), 1) };
        let projects = [Project {
            path: "/me/app".into(),
            name: "Example App".into(),
            threads: vec!["w".into()],
            pinned: Vec::new(),
            icon: None,
            icon_picked: false,
        }];
        let remote = |id: &str, project: &str| host::RemoteThread {
            summary: summary(&format!("remote:s1:{id}"), Some(id), 1),
            server: "s1".into(),
            project: project.into(),
            path: "/srv/api".into(),
            branch: None,
            worktree_status: None,
            unseen: false,
        };
        let share = host::RemoteShare {
            synced: true,
            projects: vec![host::RemoteProject {
                id: "remote:s1:/srv/api".into(),
                path: "/srv/api".into(),
                name: "API".into(),
                threads: vec!["remote:s1:a".into()],
                git: None,
            }],
            threads: vec![remote("a", "remote:s1:/srv/api"), remote("b", "remote:s1:/srv/gone")],
        };
        let targets =
            targets_from(vec![worktree, loose], &projects, vec![("Ada's Mac mini".into(), share)]);
        let got: Vec<(&str, &str, &str)> = targets
            .iter()
            .map(|t| (t.summary.id.as_str(), t.project.as_str(), t.place.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("w", "/me/app", "Example App"),
                ("n", "/me/notes", "notes"),
                ("remote:s1:a", "remote:s1:/srv/api", "API · Ada's Mac mini"),
                ("remote:s1:b", "remote:s1:/srv/gone", "api · Ada's Mac mini"),
            ]
        );
    }

    /// A query with a slash or a dot reads as a path: it lists files even
    /// when a bare `@` hides them.
    #[test]
    fn paths_list_files_even_when_hidden() {
        assert!(looks_like_path("src/"));
        assert!(looks_like_path("main.rs"));
        assert!(!looks_like_path("build"));
        assert!(!looks_like_path(""));
    }

    /// A local composer offers every computer's threads; another
    /// computer's offers only that computer's. Threads with nothing in
    /// them, and the composer's own, are left out.
    #[test]
    fn a_remote_composer_offers_only_its_computers_threads() {
        let targets = || {
            ["here", "empty", "remote:s1:a", "remote:s1:b", "remote:s2:c"]
                .map(|id| ThreadTarget {
                    summary: summary(id, Some("Fix"), 1),
                    project: String::new(),
                    place: String::new(),
                })
                .into()
        };
        let ids = |offered: Vec<ThreadTarget>| -> Vec<String> {
            offered.into_iter().map(|t| t.summary.id).collect()
        };
        let has_items = |id: &str| id != "empty";
        let local = menu_threads(targets(), "here", None, "fix", has_items);
        assert_eq!(ids(local), ["remote:s1:a", "remote:s1:b", "remote:s2:c"]);
        let remote = menu_threads(targets(), "remote:s1:a", None, "", has_items);
        assert_eq!(ids(remote), ["remote:s1:b"]);
        assert!(menu_threads(targets(), "here", None, "nothing", has_items).is_empty());
    }

    /// A remote thread's hint only joins its "Message … on …" when both fit
    /// on one line.
    #[test]
    fn the_remote_hint_needs_room_for_one_line() {
        let both = format!("Message demo-app on Build server… · {PLACEHOLDER}");
        assert!(remote::fits(&both, 700.));
        assert!(!remote::fits(&both, 400.));
    }

    /// An offline computer's notice leaves Enter to send what was typed;
    /// a real choice takes it.
    #[test]
    fn only_a_menu_with_a_choice_takes_enter() {
        let menu = |items| Completion {
            kind: CompletionKind::Command,
            start: 0,
            end: 8,
            query: "compact".into(),
            items,
            selected: 0,
            top: 0,
        };
        let notice = offline_notice("Ada's MacBook Pro");
        assert_eq!(notice.label, "Ada's MacBook Pro is offline");
        assert!(!menu(vec![notice.clone()]).takes_keys());
        let choice = CompletionItem { insert: "/compact ".into(), ..notice.clone() };
        assert!(menu(vec![notice, choice]).takes_keys());
    }

    #[test]
    fn queued_status_says_turn_only_while_running() {
        assert_eq!(pending_status(true, true), "Queued for after this turn");
        assert_eq!(pending_status(true, false), "Waiting to send");
        assert_eq!(pending_status(false, true), "The agent reads this at its next step");
    }

    fn att(name: &str) -> Att {
        Att { path: format!("/a/{name}"), media_type: "image/png".into(), name: name.into() }
    }

    fn names(atts: &[Att]) -> Vec<&str> {
        atts.iter().map(|a| a.name.as_str()).collect()
    }

    #[test]
    fn readonly_message_names_server_when_known() {
        assert_eq!(
            readonly_message(true, Some("Linux box")),
            "Read-only — this thread can't take messages on Linux box any more."
        );
        assert_eq!(
            readonly_message(true, None),
            "Read-only — that computer isn't paired any more. \
             Pair it again in Settings → Remote to send."
        );
        assert_eq!(
            readonly_message(false, None),
            "Read-only — sending messages isn't available for this thread."
        );
    }

    /// A refused Orchestrate send comes back whole: text, mentions and
    /// attachments; once its turn starts nothing is kept.
    #[test]
    fn a_refused_orchestrate_send_is_put_back() {
        let mut composer = Composer::default();
        composer.orchestrate.insert("t".into(), true);
        let sent = Orchestrated {
            text: "Add a CSV export, see @thread:plan".into(),
            mentions: HashMap::from([("plan".to_owned(), "thread-1".to_owned())]),
            attachments: vec![att("mock.png")],
        };
        composer.orchestrated.insert("t".into(), sent.clone());
        assert_eq!(composer.restore_orchestrated("t").as_deref(), Some(sent.text.as_str()));
        let st = &composer.threads["t"];
        assert_eq!(names(&st.attachments), ["mock.png"]);
        assert_eq!(st.mentions.get("plan").map(String::as_str), Some("thread-1"));
        assert_eq!(composer.orchestrate.get("t"), Some(&true), "the toggle stays on");
        assert_eq!(composer.restore_orchestrated("t"), None, "once");
        // Typed meanwhile: the text stays, the attachment comes back.
        composer.orchestrated.insert("t".into(), sent);
        composer.threads.get_mut("t").unwrap().text = "new words".into();
        assert_eq!(composer.restore_orchestrated("t"), None);
        assert_eq!(composer.threads["t"].attachments.len(), 2);
        // Sent and started: the toggle and the copy go.
        composer.orchestrated.insert("t".into(), Orchestrated::default());
        composer.orchestrated_started("t");
        assert!(composer.orchestrated.is_empty() && composer.orchestrate.is_empty());
    }

    /// A fake host for the Orchestrate chip: the plugin on or off, the
    /// thread's project (none: no project, or its folder is gone), and
    /// whether another computer's thread takes roles.
    struct FakeHost {
        loaded: bool,
        project: Option<&'static str>,
        remote_roles: bool,
    }

    impl OrchestrateHost for FakeHost {
        fn loaded(&self) -> bool {
            self.loaded
        }

        fn project_of(&self, _: &str) -> Option<String> {
            self.project.map(str::to_owned)
        }

        fn takes_roles(&self, _: &str) -> bool {
            self.remote_roles
        }
    }

    const IN_A: FakeHost = FakeHost { loaded: true, project: Some("/work/a"), remote_roles: false };

    fn state(on: bool, shown: bool) -> OrchestrateState {
        OrchestrateState { on, shown }
    }

    /// A new thread follows its project's setting until the user switches
    /// it (the chip or the key); then it keeps the user's choice, whatever
    /// the setting does.
    #[test]
    fn a_new_thread_follows_its_projects_setting_until_switched() {
        let mut composer = Composer::default();
        assert_eq!(composer.orchestrate_state("t", true, &IN_A), state(false, true), "Off");
        composer.orchestrate_new = HashSet::from(["/work/a".to_owned()]);
        assert_eq!(composer.orchestrate_state("t", true, &IN_A), state(true, true), "On");
        // Switched off: the first message goes with no role.
        composer.switch_orchestrate_with("t", &IN_A);
        assert_eq!(composer.orchestrate_state("t", true, &IN_A), state(false, true));
        // The setting goes Off: the switched thread keeps the user's
        // choice, an untouched one follows.
        composer.switch_orchestrate_with("t", &IN_A);
        composer.orchestrate_new.clear();
        assert_eq!(composer.orchestrate_state("t", true, &IN_A), state(true, true), "kept");
        assert_eq!(composer.orchestrate_state("u", true, &IN_A), state(false, true), "follows");
        // Started: the choice goes with the thread.
        composer.orchestrated_started("t");
        assert_eq!(composer.orchestrate_state("t", true, &IN_A), state(false, true));
    }

    /// The setting On, but the plugin off, no project, a project whose
    /// folder is gone, another project, or a started thread: no role.
    #[test]
    fn the_setting_gives_no_role_where_it_cannot() {
        let mut composer = Composer {
            orchestrate_new: HashSet::from(["/work/a".to_owned()]),
            ..Composer::default()
        };
        let off = FakeHost { loaded: false, ..IN_A };
        assert_eq!(composer.orchestrate_state("t", true, &off), state(false, false), "no chip");
        let nowhere = FakeHost { project: None, ..IN_A };
        assert_eq!(composer.orchestrate_state("t", true, &nowhere), state(false, true));
        let other = FakeHost { project: Some("/work/b"), ..IN_A };
        assert_eq!(composer.orchestrate_state("t", true, &other), state(false, true));
        // Started: no chip, and the key does nothing, even switched on.
        assert_eq!(composer.orchestrate_state("t", false, &IN_A), state(false, false));
        composer.orchestrate.insert("t".into(), true);
        assert_eq!(composer.orchestrate_state("t", false, &IN_A), state(false, false));
        // Switched on, then the plugin went off: it shows, to turn it off.
        assert_eq!(composer.orchestrate_state("t", true, &off), state(true, true));
    }

    /// Another computer's new thread keeps today's behavior: off until
    /// clicked, the chip where that computer takes roles.
    #[test]
    fn a_remote_draft_ignores_the_setting() {
        let mut composer = Composer {
            orchestrate_new: HashSet::from(["/work/a".to_owned()]),
            ..Composer::default()
        };
        let remote = "remote:0123456789abcdef:draft-1";
        let there = FakeHost { remote_roles: true, ..IN_A };
        assert_eq!(composer.orchestrate_state(remote, true, &there), state(false, true));
        assert_eq!(composer.orchestrate_state(remote, true, &IN_A), state(false, false));
        composer.switch_orchestrate_with(remote, &there);
        assert_eq!(composer.orchestrate_state(remote, true, &there), state(true, true));
    }

    /// ⇧⌘O goes to the composer that has the keyboard, from ⌘K to the
    /// thread ⌘L would focus, and from another of our views nowhere.
    #[test]
    fn the_orchestrate_key_goes_to_the_focused_composer_only() {
        let view = |surface: &str, reference: &str| ViewInfo {
            id: 1,
            surface: surface.into(),
            props: String::new(),
            reference: reference.into(),
            width: 0.,
            height: 0.,
            form_factor: FormFactor::Desktop,
            project: None,
            thread: None,
        };
        let composer = view(COMPOSER_PANEL, "thread:t1");
        assert_eq!(orchestrate_target(Some(&composer)), Target::Composer("t1".into()));
        assert_eq!(orchestrate_target(None), Target::Palette);
        assert_eq!(orchestrate_target(Some(&view(MODELS_PANEL, "thread:t1"))), Target::None);
        assert_eq!(orchestrate_target(Some(&view(COMPOSER_PANEL, ""))), Target::None);
    }

    /// The tooltip names the key bound now: another after a rebind, none
    /// when it's unbound.
    #[test]
    fn the_orchestrate_chip_names_the_key_bound_now() {
        let tip = |keys: &[&str]| {
            let keys: Vec<String> = keys.iter().map(|k| (*k).to_owned()).collect();
            let chip = orchestrate_chip("t1", false, false, key_label(&keys).as_deref());
            format!("{:?}", chip.into_nodes())
        };
        let default = util::pretty_keys("cmd-shift-o");
        assert!(tip(&["cmd-shift-o"]).contains(&format!("({default})")));
        let rebound = tip(&["ctrl-alt-o"]);
        assert!(rebound.contains(&format!("({})", util::pretty_keys("ctrl-alt-o"))), "{rebound}");
        assert!(!rebound.contains(&default));
        assert!(!tip(&[]).contains(&default), "unbound");
    }

    /// Only the Orchestrator plugin's `projects` list counts; a value
    /// that doesn't read is none.
    #[test]
    fn the_orchestrate_default_reads_only_the_orchestrators_list() {
        let value = |plugin: &str, key: &str, value: &str| hal_sdk::channels::ChannelValue {
            plugin: plugin.into(),
            key: key.into(),
            value: value.into(),
        };
        let read = |values: &[hal_sdk::channels::ChannelValue]| {
            let mut on: Vec<String> = orchestrate_new(values).into_iter().collect();
            on.sort();
            on
        };
        let good = value(ORCHESTRATOR, "projects", r#"["/work/a","/work/b",7]"#);
        assert_eq!(read(&[good]), ["/work/a", "/work/b"]);
        for bad in ["{not json", r#"{"projects":["/work/a"]}"#, r#""/work/a""#] {
            assert!(read(&[value(ORCHESTRATOR, "projects", bad)]).is_empty(), "{bad}");
        }
        assert!(read(&[value("hal.other", "projects", r#"["/work/a"]"#)]).is_empty());
        assert!(read(&[value(ORCHESTRATOR, "other", r#"["/work/a"]"#)]).is_empty());
        assert!(read(&[]).is_empty());
    }

    #[test]
    fn imports_join_the_draft_in_the_order_they_were_dropped() {
        let mut imports = Imports::default();
        imports.start(1);
        imports.start(2);
        // The second drop is back first: it waits for the first.
        assert!(imports.finish(2, vec![att("b")]).is_empty());
        assert_eq!(imports.pending(), 2);
        assert_eq!(names(&imports.finish(1, vec![att("a")])), ["a", "b"]);
        assert!(imports.is_empty());
        // None made it: done all the same.
        imports.start(3);
        assert!(imports.finish(3, Vec::new()).is_empty());
        assert!(imports.is_empty());
        // One we don't know of: attached as it comes.
        assert_eq!(names(&imports.finish(9, vec![att("c")])), ["c"]);
    }

    #[test]
    fn imports_and_a_held_send_outlive_a_reload() {
        use json::Persist as _;
        let mut st = ThreadState::default();
        st.imports.start(4);
        st.imports.start(5);
        assert!(st.imports.finish(5, vec![att("b")]).is_empty());
        st.send_when_imported = Some(true);
        let mut back = ThreadState::from_json(&st.to_json()).expect("a thread state");
        assert_eq!(back.send_when_imported, Some(true));
        assert_eq!(back.imports.pending(), 2);
        assert_eq!(names(&back.imports.finish(4, vec![att("a")])), ["a", "b"]);
        let composer = Composer { next_import: 6, ..Composer::default() };
        let back = Composer::from_json(&composer.to_json()).expect("a composer");
        assert_eq!(back.next_import, 6);
    }

    /// Another computer's drafts (a started thread's and a new thread's) are
    /// kept like a local one's, by qualified id.
    #[test]
    fn remote_drafts_are_saved_like_local_ones() {
        let mut composer = Composer::default();
        for (id, text) in [
            ("5d2c-local", "local text"),
            ("remote:0123456789abcdef:t1", "half a message"),
            ("remote:0123456789abcdef:new-7", "a new thread's first message"),
        ] {
            composer.threads.entry(id.into()).or_default().text = text.into();
        }
        let back = util::restore::<Composer>(Some(composer.saved())).expect("a composer");
        assert_eq!(back.threads["remote:0123456789abcdef:t1"].text, "half a message");
        assert_eq!(
            back.threads["remote:0123456789abcdef:new-7"].text,
            "a new thread's first message"
        );
        assert_eq!(back.threads["5d2c-local"].text, "local text");
    }

    /// A picture held in the host's memory for another computer isn't kept:
    /// after a restart its handle would refuse to send. A file is.
    #[test]
    fn pictures_held_for_another_computer_arent_saved() {
        let mut composer = Composer::default();
        let st = composer.threads.entry("remote:0123456789abcdef:new-7".into()).or_default();
        st.text = "look".into();
        let att = |path: &str| Att {
            path: path.into(),
            media_type: "image/png".into(),
            name: "a".into(),
        };
        st.attachments = vec![att("remote:~:attachment/9.png"), att("/Users/me/a.png")];
        let back = util::restore::<Composer>(Some(composer.saved())).expect("a composer");
        let st = &back.threads["remote:0123456789abcdef:new-7"];
        assert_eq!(st.text, "look");
        let paths: Vec<&str> = st.attachments.iter().map(|a| a.path.as_str()).collect();
        assert_eq!(paths, ["/Users/me/a.png"]);
    }

    #[test]
    fn mentionables_match_token_then_title_words() {
        let m = |token: &str, title: &str| Mentionable {
            token: token.into(),
            title: title.into(),
            ..Default::default()
        };
        let task = m("T-ab12", "Fix the popup title");
        assert_eq!(mentionable_score("", &task), Some(0));
        assert_eq!(mentionable_score("t-a", &task), Some(3));
        assert_eq!(mentionable_score("pop", &task), Some(2));
        assert_eq!(mentionable_score("opup", &task), Some(1));
        assert_eq!(mentionable_score("zzz", &task), None);
        // Every word has to match; the worst match counts.
        assert_eq!(mentionable_score("t-a pop", &task), Some(2));
        assert_eq!(mentionable_score("pop zzz", &task), None);
        assert_eq!(mentionable_score("pop ", &task), Some(2));
    }

    #[test]
    fn popup_titles_name_the_groups() {
        let item = |group: &str| CompletionItem {
            icon: String::new(),
            group: group.into(),
            thread: None,
            label: String::new(),
            detail: String::new(),
            insert: String::new(),
        };
        assert_eq!(popup_title(&[item("Files")]), "Files");
        assert_eq!(
            popup_title(&[item("Threads"), item("Tasks"), item("Tasks"), item("Files")]),
            "Threads, Tasks & Files"
        );
    }

    #[test]
    fn last_sent_leaves_out_appended_context() {
        assert_eq!(
            without_thread_context(
                "Do @task:x\n\n<mention-context mention=\"@task:x\">\nWhy\n</mention-context>"
            ),
            "Do @task:x"
        );
        assert_eq!(
            without_thread_context(
                "Hi\n\n<thread-context id=\"t\">\n</thread-context>\n\n<mention-context a>"
            ),
            "Hi"
        );
    }

    #[test]
    fn detects_triggers() {
        let d = |t: &str, c| detect(t, c).map(|(k, s, e, q)| (k == CompletionKind::File, s, e, q));
        assert_eq!(d("/comp", 5), Some((false, 0, 5, "comp".into())));
        assert_eq!(d("/compact now", 12), None);
        assert_eq!(d("look at @src/ma", 15), Some((true, 8, 15, "src/ma".into())));
        assert_eq!(d("mail a@b.com", 12), None);
        assert_eq!(d("@", 1), Some((true, 0, 1, String::new())));
        // Several words carry on (the popup decides whether to follow);
        // a space right after `@` or a new line ends it.
        assert_eq!(d("@fix the bu", 11), Some((true, 0, 11, "fix the bu".into())));
        assert_eq!(d("@ then", 6), None);
        assert_eq!(d("@done\nthen", 10), None);
        let skill = |t: &str, c| {
            detect(t, c).filter(|(k, ..)| *k == CompletionKind::Skill).map(|(_, s, e, q)| (s, e, q))
        };
        assert_eq!(skill("$", 1), Some((0, 1, String::new())));
        assert_eq!(skill("use $data", 9), Some((4, 9, "data".into())));
        assert_eq!(skill("costs $5", 8), None);
        assert_eq!(skill("a$b", 3), None);
        assert_eq!(skill("$run now", 8), None);
    }

    #[test]
    fn thread_mentions_stop_at_punctuation() {
        let picked: HashMap<String, String> =
            [("fix-the-build".to_owned(), "t1".to_owned()), ("other".to_owned(), "t2".to_owned())]
                .into();
        // Picked ones need no lookup: the slug is what's before the period.
        let ids =
            mentioned_threads("see @thread:fix-the-build. and (@thread:other)", &picked, "t9");
        assert_eq!(ids, ["t1"]);
        let ids =
            mentioned_threads("@thread:other, @thread:fix-the-build @thread:other", &picked, "t1");
        assert_eq!(ids, ["t2"]);
    }

    #[test]
    fn transcripts_keep_the_newest_lines_that_fit() {
        let lines = |n: usize| (0..n).rev().map(|i| format!("line {i}"));
        let (kept, cut) = newest_within(lines(3), 100);
        assert_eq!((kept, cut), (vec!["line 0".into(), "line 1".into(), "line 2".into()], false));
        // "line N" is 6 bytes and a newline: two fit in 14.
        let (kept, cut) = newest_within(lines(5), 14);
        assert_eq!((kept, cut), (vec!["line 3".into(), "line 4".into()], true));
        // The newest is kept however long it is.
        let (kept, cut) = newest_within(["x".repeat(50)].into_iter(), 10);
        assert_eq!((kept.len(), cut), (1, false));
        // Nothing past the first line that doesn't fit is read.
        let mut read = 0;
        let counted = (0..1000).map(|i| {
            read += 1;
            format!("line {i}")
        });
        newest_within(counted, 14);
        assert_eq!(read, 3);
    }

    #[test]
    fn hidden_models_leave_the_picker_but_never_empty_it() {
        let m = |name: &str| ModelInfo {
            value: name.to_lowercase(),
            display_name: name.into(),
            description: format!("{name} 5.5 · …"),
            effort_levels: Vec::new(),
        };
        let (opus, haiku) = (m("Opus"), m("Haiku"));
        let names =
            |list: Vec<&ModelInfo>| list.iter().map(|m| m.value.clone()).collect::<Vec<_>>();
        let hidden = vec!["claude-haiku-5-5".to_owned()];
        assert_eq!(names(filter_hidden(vec![&opus, &haiku], &hidden, None)), ["opus"]);
        // A thread on a hidden model still sees it.
        assert_eq!(
            names(filter_hidden(vec![&opus, &haiku], &hidden, Some("claude-haiku-5-5"))),
            ["opus", "haiku"]
        );
        // All hidden: all shown, rather than an empty picker.
        let all = vec!["claude-opus-5-5".to_owned(), "claude-haiku-5-5".to_owned()];
        assert_eq!(names(filter_hidden(vec![&opus, &haiku], &all, None)), ["opus", "haiku"]);
    }

    #[test]
    fn only_a_known_providers_new_models_are_news() {
        let found = |pairs: &[(&str, &[&str])]| -> Known {
            pairs
                .iter()
                .map(|(p, ids)| ((*p).to_owned(), ids.iter().map(|i| (*i).to_owned()).collect()))
                .collect()
        };
        let mut known = Known::new();
        let none: Vec<(String, String)> = Vec::new();
        // First sight of each provider: noted (so saved), no news.
        assert_eq!(
            new_models(&mut known, found(&[("hal.claude", &["claude-opus-5-5"])])),
            (true, none.clone())
        );
        assert_eq!(
            new_models(&mut known, found(&[("hal.codex", &["hal.codex:a", "hal.codex:b"])])),
            (true, none.clone())
        );
        // Then a new version is news, once.
        let next = found(&[
            ("hal.claude", &["claude-opus-5-5", "claude-opus-5-6"]),
            ("hal.codex", &["hal.codex:a"]),
        ]);
        let news = vec![("hal.claude".to_owned(), "claude-opus-5-6".to_owned())];
        assert_eq!(new_models(&mut known, next.clone()), (true, news));
        assert_eq!(new_models(&mut known, next), (false, none.clone()));
        // One that went away and came back isn't.
        assert_eq!(
            new_models(&mut known, found(&[("hal.codex", &["hal.codex:b"])])),
            (false, none)
        );
    }

    #[test]
    fn recalled_messages_drop_thread_context() {
        assert_eq!(without_thread_context("fix it"), "fix it");
        assert_eq!(
            without_thread_context(
                "see @thread:x\n\n<thread-context id=\"1\">\nUser: hi\n</thread-context>"
            ),
            "see @thread:x"
        );
    }

    #[test]
    fn formats_token_counts_compactly() {
        assert_eq!(format_tokens(980), "980");
        assert_eq!(format_tokens(21_118), "21.1k");
        assert_eq!(format_tokens(967_000), "967k");
        assert_eq!(format_tokens(1_500_000), "1.5M");
    }

    #[test]
    fn focus_shortcut_targets_originating_view_focused_pane_or_workspace_not_offscreen_active() {
        let view = |id: u64, reference: &str, props: &str| ViewInfo {
            id,
            surface: COMPOSER_PANEL.into(),
            props: props.into(),
            reference: reference.into(),
            width: 0.,
            height: 0.,
            form_factor: FormFactor::Desktop,
            project: None,
            thread: None,
        };
        let entry = |id: u64,
                     plugin: &str,
                     surface: &str,
                     reference: &str,
                     props: &str,
                     parent: Option<u64>,
                     slot: &str| ViewEntry {
            id,
            plugin: plugin.into(),
            surface: surface.into(),
            reference: reference.into(),
            props: props.into(),
            parent,
            slot: slot.into(),
        };

        let views = vec![
            entry(1, "hal.layouts", "tiling", "", "{}", None, "layout"),
            entry(2, "hal.conversation", "thread", "thread:t2", "{}", Some(1), "pane-10"),
            entry(3, ID, COMPOSER_PANEL, "", r#"{"thread":"t2"}"#, Some(2), "composer"),
            entry(4, "hal.files", "files", "panel:hal.files/files", "{}", Some(1), "pane-11"),
        ];

        // 1. Originating view wins immediately.
        let v = view(3, "", r#"{"thread":"t2"}"#);
        assert_eq!(
            resolve_focus_thread(
                Some(&v),
                None,
                || unreachable!(),
                || unreachable!(),
                |_| unreachable!(),
                || unreachable!(),
            ),
            Some("t2".into())
        );

        // 2. Focused view inside pane 10's conversation resolves t2 over global active t1.
        assert_eq!(
            resolve_focus_thread(
                None,
                None,
                || (Some(2), views.clone()),
                || workspace::Here::Thread("t1".into()),
                |_| None,
                || Some("t1".into()),
            ),
            Some("t2".into())
        );

        // 3. Focused pane from the tiling layout resolves its composer's thread even when
        //    focused_view is None (e.g. a layout-drawn header has focus).
        assert_eq!(
            resolve_focus_thread(
                None,
                Some("pane-10"),
                || (None, views.clone()),
                || workspace::Here::Project("/repo-a".into()),
                |_| None,
                || Some("t1".into()),
            ),
            Some("t2".into())
        );

        // 4. Focus in a non-conversation pane (Files) uses the workspace's thread (t2),
        //    not an offscreen workspace's global active thread (t1).
        assert_eq!(
            resolve_focus_thread(
                None,
                Some("pane-11"),
                || (Some(4), views.clone()),
                || workspace::Here::Thread("t2".into()),
                |_| None,
                || Some("t1".into()),
            ),
            Some("t2".into())
        );

        // 5. S1: In a project-tagged workspace showing a foreign thread (b1), pressing ⌘L
        //    from Files/Terminal focuses b1's composer; with no thread shown, returns None.
        assert_eq!(
            resolve_focus_thread(
                None,
                Some("pane-11"),
                || (Some(4), views.clone()),
                || workspace::Here::Project("/repo-a".into()),
                |_| Some("b1".into()),
                || Some("t1".into()),
            ),
            Some("b1".into())
        );
        assert_eq!(
            resolve_focus_thread(
                None,
                Some("pane-11"),
                || (Some(4), views.clone()),
                || workspace::Here::Project("/repo-a".into()),
                |_| None,
                || Some("t1".into()),
            ),
            None
        );

        // 6. Empty workspace never jumps to another workspace's active thread.
        assert_eq!(
            resolve_focus_thread(
                None,
                Some("pane-11"),
                || (Some(4), views.clone()),
                || workspace::Here::Nothing,
                |_| None,
                || Some("t1".into()),
            ),
            None
        );

        // 7. Non-workspace layout (Here::Unknown) falls back to active_thread.
        assert_eq!(
            resolve_focus_thread(
                None,
                None,
                || (None, Vec::new()),
                || workspace::Here::Unknown,
                |_| None,
                || Some("t1".into()),
            ),
            Some("t1".into())
        );
    }

    #[test]
    fn model_cache_reuses_across_own_events_and_refreshes_on_invalidation_or_external_wake() {
        let mut cache = ModelCache::default();
        let mut loads = 0usize;
        let sample = |tag: &str| ModelInfo {
            value: format!("hal.claude:{tag}"),
            display_name: tag.to_owned(),
            description: String::new(),
            effort_levels: Vec::new(),
        };

        // Cold start returning empty catalog is never frozen (startup race before providers load).
        assert!(
            cache
                .ensure_for_view(1, || {
                    loads += 1;
                    Vec::new()
                })
                .is_empty()
        );
        assert_eq!(loads, 1);
        cache.note_own_wake();
        assert_eq!(
            cache.ensure_for_view(1, || {
                loads += 1;
                vec![sample("v1")]
            })[0]
                .display_name,
            "v1"
        );
        assert_eq!(loads, 2);

        // 99 renders driven by own events (keystrokes / ticks / focus) across 2 views: 0 reloads.
        for _ in 0..99 {
            cache.note_own_wake();
            let _ = cache.ensure_for_view(1, || {
                loads += 1;
                vec![sample("unexpected")]
            });
            let _ = cache.ensure_for_view(2, || {
                loads += 1;
                vec![sample("unexpected")]
            });
        }
        assert_eq!(loads, 2);

        // External wake (e.g. Topic::Models from ProvidersChanged) renders view 1 again
        // without an intervening own event: reloads once, and view 2 reuses the fresh result.
        assert_eq!(
            cache.ensure_for_view(1, || {
                loads += 1;
                vec![sample("v2")]
            })[0]
                .display_name,
            "v2"
        );
        assert_eq!(loads, 3);
        assert_eq!(
            cache.ensure_for_view(2, || {
                loads += 1;
                vec![sample("unexpected")]
            })[0]
                .display_name,
            "v2"
        );
        assert_eq!(loads, 3);

        // Explicit invalidation (PluginsChanged / accounts channel) reloads on next render.
        cache.invalidate();
        assert_eq!(
            cache.ensure_for_view(1, || {
                loads += 1;
                vec![sample("v3")]
            })[0]
                .display_name,
            "v3"
        );
        assert_eq!(loads, 4);
    }

    #[test]
    fn tick_timer_runs_at_one_hz_while_live_and_stops_when_expired() {
        let now = 1_000;
        let active_5m = Some(now + 300);
        let active_45s = Some(now + 45);
        let expired = Some(now);

        // Live prompt cache ticks at 1 Hz (including narrow/compact panes so
        // the context chip hover tooltip "Cache m:ss" stays accurate).
        assert_eq!(tick_delay_ms(false, active_5m, now), Some(1000));
        assert_eq!(tick_delay_ms(false, active_45s, now), Some(1000));
        // Expired cache: no timer.
        assert_eq!(tick_delay_ms(false, expired, now), None);
        assert_eq!(tick_delay_ms(false, Some(now - 5), now), None);
        // Running turn always ticks at 1 Hz (for "Working for Ns").
        assert_eq!(tick_delay_ms(true, None, now), Some(1000));
        assert_eq!(tick_delay_ms(true, expired, now), Some(1000));
        // Idle with no cache expiry: no timer.
        assert_eq!(tick_delay_ms(false, None, now), None);
    }

    #[test]
    fn note_views_retains_offscreen_remote_picture_only_draft() {
        let mut composer = Composer::default();
        let remote_id = "remote:srv:thread-1".to_string();
        composer.on_screen.insert(remote_id.clone());
        composer.threads.entry(remote_id.clone()).or_default().attachments.push(Att {
            path: format!("{REMOTE_ATTACHMENT}1.png"),
            media_type: "image/png".into(),
            name: "1.png".into(),
        });
        // An empty off-screen thread should still be evicted.
        composer.threads.entry("empty-offscreen".into()).or_default().drawn = true;

        // Switching away leaves `remote_id` off-screen.
        assert!(composer.apply_views(&[]));

        assert!(!composer.on_screen.contains(&remote_id));
        assert!(composer.threads.contains_key(&remote_id));
        assert_eq!(composer.threads[&remote_id].attachments.len(), 1);
        assert!(!composer.threads.contains_key("empty-offscreen"));
    }

    #[test]
    fn stale_tick_timer_does_not_clear_newer_shorter_timer() {
        let mut composer = Composer::default();
        assert_eq!(composer.arm_tick(240_000), Some((240_000, "tick:1".into())));
        // Same or longer delay while armed: no duplicate timer.
        assert_eq!(composer.arm_tick(240_000), None);
        // Shorter delay overrides with a new generation.
        assert_eq!(composer.arm_tick(1_000), Some((1_000, "tick:2".into())));
        assert_eq!(composer.tick_delay, Some(1_000));
        // Stale gen-1 timer firing must not clear the active gen-2 timer.
        composer.on_event(None, UiEvent::Timer("tick:1".into()));
        assert_eq!(composer.tick_delay, Some(1_000));
        // Current gen-2 timer firing clears `tick_delay`.
        composer.on_event(None, UiEvent::Timer("tick:2".into()));
        assert_eq!(composer.tick_delay, None);
    }

    #[test]
    fn thread_created_sets_focus_pending_only_for_active_thread() {
        let mut composer = Composer::default();
        // Background thread creation does not steal keyboard focus.
        composer.on_thread_created("bg-worker".into(), Some("active-thread"));
        assert!(!composer.threads.contains_key("bg-worker"));
        // Forked or restored thread that becomes active gets `focus_pending`.
        composer.on_thread_created("forked-1".into(), Some("forked-1"));
        assert!(composer.threads.get("forked-1").is_some_and(|st| st.focus_pending));
    }

    #[test]
    fn restore_from_storage_recovers_drafts_migrates_and_removes_legacy_blob() {
        let mut store: BTreeMap<String, String> = BTreeMap::new();
        let mut legacy = Composer { next_import: 4, ..Composer::default() };
        legacy.threads.entry("legacy-only".into()).or_default().text = "from legacy".into();
        legacy.threads.entry("overridden".into()).or_default().text = "stale legacy".into();
        store.insert(SESSION_KEY.into(), legacy.saved());

        let newer =
            ThreadState { text: "fresh per-thread".into(), cursor: 16, ..ThreadState::default() };
        store.insert(draft_key("overridden"), saved_thread_state(&newer));
        store.insert(NEXT_IMPORT_KEY.into(), "9".into());

        // 1. Crash recovery (`previous = None`): `draft:*` and `next-import` win over legacy,
        //    legacy-only drafts migrate to `draft:*`, and `SESSION_KEY` is removed.
        let mut recovered = Composer::default();
        let snapshot = store.clone();
        recovered.restore_from_storage(
            None,
            |k| snapshot.get(k).cloned(),
            || snapshot.keys().cloned().collect(),
            |k, v| match v {
                Some(v) => {
                    store.insert(k.to_owned(), v.to_owned());
                }
                None => {
                    store.remove(k);
                }
            },
        );
        assert_eq!(recovered.next_import, 9);
        assert_eq!(recovered.threads["legacy-only"].text, "from legacy");
        assert_eq!(recovered.threads["overridden"].text, "fresh per-thread");
        assert!(store.contains_key("draft:legacy-only"));
        assert!(store.contains_key("draft:overridden"));
        assert!(!store.contains_key(SESSION_KEY), "legacy blob must be removed after migration");

        // 2. Clean hot reload (`previous = Some(...)`) also removes any leftover `SESSION_KEY`
        //    so a later crash cannot resurrect sent/deleted drafts.
        let mut clean_store: BTreeMap<String, String> = BTreeMap::new();
        clean_store.insert(SESSION_KEY.into(), legacy.saved());
        let mut live = Composer { next_import: 12, ..Composer::default() };
        live.threads.entry("live-1".into()).or_default().text = "still typing".into();
        let handoff = live.saved();

        let mut reloaded = Composer::default();
        let clean_snapshot = clean_store.clone();
        reloaded.restore_from_storage(
            Some(handoff),
            |k| clean_snapshot.get(k).cloned(),
            || clean_snapshot.keys().cloned().collect(),
            |k, v| match v {
                Some(v) => {
                    clean_store.insert(k.to_owned(), v.to_owned());
                }
                None => {
                    clean_store.remove(k);
                }
            },
        );
        assert_eq!(reloaded.next_import, 12);
        assert_eq!(reloaded.threads.len(), 1);
        assert_eq!(reloaded.threads["live-1"].text, "still typing");
        assert!(clean_store.contains_key("draft:live-1"));
        assert_eq!(clean_store.get(NEXT_IMPORT_KEY).map(String::as_str), Some("12"));
        assert!(!clean_store.contains_key(SESSION_KEY));
    }

    #[test]
    fn saved_omits_empty_threads_and_preserves_drafts_across_reload() {
        let mut composer = Composer::default();
        // Empty/default entries (e.g. from drawn/focused/reads_items) should not bloat saved state.
        composer.threads.entry("empty-1".into()).or_default().drawn = true;
        composer.threads.entry("empty-2".into()).or_default().focused = true;
        composer.threads.entry("remote-only-att".into()).or_default().attachments.push(Att {
            path: format!("{REMOTE_ATTACHMENT}1.png"),
            media_type: "image/png".into(),
            name: "1.png".into(),
        });
        // Non-empty draft with attachment survives save_state -> restore.
        let draft = composer.threads.entry("t-draft".into()).or_default();
        draft.text = "hello world".into();
        draft.cursor = 11;
        draft.attachments.push(att("shot.png"));
        composer.next_import = 7;

        let saved = composer.saved();
        let restored = util::restore::<Composer>(Some(saved)).expect("restores saved composer");
        assert_eq!(restored.next_import, 7);
        assert_eq!(restored.threads.len(), 1);
        assert!(restored.threads.contains_key("t-draft"));
        assert_eq!(restored.threads["t-draft"].text, "hello world");
        assert_eq!(restored.threads["t-draft"].cursor, 11);
        assert_eq!(restored.threads["t-draft"].attachments.len(), 1);
    }

    #[test]
    fn focus_arrows_and_menus_produce_zero_session_saves_and_delete_cleans_draft_key() {
        let mut composer = Composer::default();
        let mut store: BTreeMap<String, String> = BTreeMap::new();
        let mut set_calls = 0usize;
        let mut remove_calls = 0usize;

        fn apply(
            composer: &mut Composer,
            store: &mut BTreeMap<String, String>,
            set_calls: &mut usize,
            remove_calls: &mut usize,
        ) {
            composer.flush_dirty_with(|k, v| match v {
                Some(v) => {
                    *set_calls += 1;
                    store.insert(k.to_owned(), v.to_owned());
                }
                None => {
                    *remove_calls += 1;
                    store.remove(k);
                }
            });
        }

        // Populate a draft and flush it.
        {
            let st = composer.threads.entry("t1".into()).or_default();
            st.text = "draft text".into();
            st.cursor = 10;
            composer.mark_dirty("t1");
        }
        apply(&mut composer, &mut store, &mut set_calls, &mut remove_calls);
        assert_eq!(set_calls, 1);
        assert_eq!(remove_calls, 0);
        assert!(store.contains_key("draft:t1"));

        // Non-mutating events: focus, blur, menu close, hover, escape key, untouched thread delete.
        composer.on_event(None, UiEvent::InputFocus(("composer:t1".into(), true)));
        composer.on_event(None, UiEvent::InputFocus(("composer:t1".into(), false)));
        composer.on_event(None, UiEvent::InputFocus(("composer:t-new".into(), false)));
        composer.on_event(None, UiEvent::Action("close-menu".into()));
        composer.on_event(None, UiEvent::Action("hover-attachment:0:t1:in".into()));
        composer.on_event(None, UiEvent::Action("hover-attachment:0:t1:out".into()));
        composer.on_key("t1", "escape");
        composer.delete_thread_state("never-persisted");
        apply(&mut composer, &mut store, &mut set_calls, &mut remove_calls);
        assert_eq!(set_calls, 1, "non-mutating events must not trigger session::set");
        assert_eq!(remove_calls, 0);
        assert!(!composer.threads.contains_key("t-new"), "blur must not insert empty thread");

        // Deleting a thread with a persisted draft removes its thread state and draft key.
        composer.delete_thread_state("t1");
        apply(&mut composer, &mut store, &mut set_calls, &mut remove_calls);
        assert!(!composer.threads.contains_key("t1"));
        assert!(!store.contains_key("draft:t1"));
        assert_eq!(set_calls, 1);
        assert_eq!(remove_calls, 1);
    }

    /// Deterministic regression test for #641:
    /// - 50 threads in `self.threads`, 500 mixed keystroke/focus/menu events
    /// - 100 renders with model caching
    #[test]
    fn perf_641_before_vs_after_hotpath() {
        let make_composer = || {
            let mut c = Composer::default();
            for i in 0..50 {
                let st = c.threads.entry(format!("thread-{i:02}")).or_default();
                if i < 20 {
                    st.text = format!("Working draft for thread {i} with some context text");
                    st.cursor = st.text.len();
                    c.persistence.persisted.insert(format!("thread-{i:02}"));
                } else {
                    st.drawn = true;
                }
            }
            c
        };

        // Baseline: full `to_json` on every one of 500 events (250 keystrokes + 250 focus/menu).
        let mut before = make_composer();
        let mut before_sets = 0usize;
        let mut before_bytes = 0usize;
        for step in 0..500usize {
            if step % 2 == 0 {
                let st = before.threads.entry("thread-00".into()).or_default();
                st.text.push('a');
                st.cursor = st.text.len();
            } else if step % 4 == 1 {
                before.on_event(None, UiEvent::InputFocus(("composer:thread-00".into(), true)));
            } else {
                before.on_event(None, UiEvent::Action("close-menu".into()));
            }
            let payload = json::Persist::to_json(&before).to_string();
            before_sets += 1;
            before_bytes += payload.len();
        }

        // Optimized: dirty-tracked per-thread `flush_dirty_with`.
        let mut after = make_composer();
        let mut after_sets = 0usize;
        let mut after_bytes = 0usize;
        for step in 0..500usize {
            if step % 2 == 0 {
                let st = after.threads.entry("thread-00".into()).or_default();
                st.text.push('a');
                st.cursor = st.text.len();
                after.mark_dirty("thread-00");
            } else if step % 4 == 1 {
                after.on_event(None, UiEvent::InputFocus(("composer:thread-00".into(), true)));
            } else {
                after.on_event(None, UiEvent::Action("close-menu".into()));
            }
            after.flush_dirty_with(|_k, v| {
                if let Some(v) = v {
                    after_sets += 1;
                    after_bytes += v.len();
                }
            });
        }

        // 100 renders: model catalog rebuilds drop from 100 to 1.
        let mut model_cache = ModelCache::default();
        let mut after_model_loads = 0usize;
        for _ in 0..100 {
            model_cache.note_own_wake();
            let _ = model_cache.ensure_for_view(1, || {
                after_model_loads += 1;
                vec![ModelInfo {
                    value: "hal.claude:claude-opus-5-5".into(),
                    display_name: "Opus 5.5".into(),
                    description: String::new(),
                    effort_levels: vec!["high".into()],
                }]
            });
        }

        assert_eq!(before_sets, 500);
        assert_eq!(after_sets, 250);
        assert!(after_bytes * 10 < before_bytes, "expected >10x reduction in serialized bytes");
        assert_eq!(after_model_loads, 1);
    }
}

thread_local! {
    /// The provider ids and display names at the last catalog refresh.
    static PROVIDERS: std::cell::RefCell<models::Providers> = std::cell::RefCell::new(models::Providers::default());
    /// What the providers announced at the last catalog refresh (icons, groups).
    static FACTS: std::cell::RefCell<models::Facts> = std::cell::RefCell::new(models::Facts::default());
    /// What other computers announce for their models, by remote thread: read
    /// once, and again after the next catalog refresh (a remote catalog that
    /// arrives wakes `Topic::Models`, as a local one does).
    static REMOTE_FACTS: std::cell::RefCell<HashMap<String, models::Facts>> =
        std::cell::RefCell::new(HashMap::new());
    /// [`KNOWN_MODELS_KEY`], read on first use.
    static KNOWN: std::cell::RefCell<Option<Known>> = const { std::cell::RefCell::new(None) };
}

/// Whether a send to another computer may yet start what it's for: on its
/// way, or unconfirmed (it may have).
fn starting(send: &hal_sdk::host::RemoteSend) -> bool {
    !matches!(send.state, hal_sdk::host::RemoteSendState::Failed)
}

/// Every provider's models (see `host::models`), noting who provides what.
/// Models seen for the first time are announced.
fn load_all_models() -> Vec<ModelInfo> {
    PROVIDERS.with(|p| *p.borrow_mut() = models::Providers::load());
    FACTS.with(|f| *f.borrow_mut() = models::Facts::load());
    REMOTE_FACTS.with(|f| f.borrow_mut().clear());
    let models = host::models();
    announce_new_models(&models);
    models
}

/// The models seen so far: provider → exact ids.
type Known = BTreeMap<String, BTreeSet<String>>;

/// Tell the user about models they haven't seen, with a notification that
/// stays until dismissed. A provider seen for the first time (a fresh
/// install, Codex just turned on) brings no news: its models are noted. Nor
/// does a model the user ticked themselves (`picks_models`: Pi).
fn announce_new_models(models: &[ModelInfo]) {
    let mut found: Known = BTreeMap::new();
    for m in latest_models(models, None) {
        found.entry(provider_of(&m.value)).or_default().insert(model_id(m));
    }
    let new = KNOWN.with(|known| {
        let mut known = known.borrow_mut();
        let known = known.get_or_insert_with(load_known);
        let (added, news) = new_models(known, found);
        if added {
            save_known(known);
        }
        news
    });
    let picked = |provider: &str| FACTS.with(|f| f.borrow().provider(provider).picks_models);
    for (provider, id) in new {
        if picked(&provider) {
            continue;
        }
        if let Some(m) = models.iter().find(|m| model_id(m) == id) {
            notify_new_model(&provider, m, &id);
        }
    }
}

/// Add `found` to `known`. Returns whether that added anything, and the
/// (provider, id) of the models that are news: new ones of a provider
/// already known.
fn new_models(known: &mut Known, found: Known) -> (bool, Vec<(String, String)>) {
    let mut added = false;
    let mut news = Vec::new();
    for (provider, ids) in found {
        let first = !known.contains_key(&provider);
        let seen = known.entry(provider.clone()).or_default();
        for id in ids {
            if seen.insert(id.clone()) {
                added = true;
                if !first {
                    news.push((provider.clone(), id));
                }
            }
        }
    }
    (added, news)
}

fn load_known() -> Known {
    let saved = host::kv_get(KNOWN_MODELS_KEY).and_then(|s| json::Value::parse(&s));
    let Some(providers) = saved.as_ref().and_then(json::Value::as_object) else {
        return BTreeMap::new();
    };
    providers
        .iter()
        .map(|(provider, ids)| {
            let ids = ids
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(models::saved_model_id))
                .collect();
            (provider.clone(), ids)
        })
        .collect()
}

fn save_known(known: &Known) {
    let ids = |ids: &BTreeSet<String>| {
        json::Value::Array(ids.iter().cloned().map(json::Value::String).collect())
    };
    let saved = json::Value::Object(known.iter().map(|(p, i)| (p.clone(), ids(i))).collect());
    host::kv_set(KNOWN_MODELS_KEY, Some(&saved.to_string()));
}

/// A running thread's model changed: say so, since a stray change can go
/// unnoticed for a long time. A new thread shows its choice by the prompt.
fn notify_model(info: &ThreadInfo, model: Option<&str>, models: &[ModelInfo]) {
    if info.model.as_deref() == model {
        return;
    }
    let name = if hal_sdk::is_remote(&info.id) {
        let mut updated = info.clone();
        updated.model = model.map(str::to_owned);
        hal_sdk::remote::resolve_model(&updated, host::remote_models(&info.id).as_deref()).name
    } else {
        PROVIDERS.with(|p| models::selected_model_name(model, models, &p.borrow()).1)
    };
    notify_switch(info, format!("Model: {name}"));
}

/// A running thread's permission mode changed (see [`notify_model`]).
fn notify_mode(info: &ThreadInfo, mode: PermissionMode) {
    if info.mode == mode {
        return;
    }
    let Some((_, label, _)) = MODES.iter().find(|(m, _, _)| *m == mode) else { return };
    notify_switch(info, format!("Mode: {label}"));
}

/// One notice per thread, each change replacing the last.
fn notify_switch(info: &ThreadInfo, title: String) {
    if is_fresh(info) || hal_sdk::remote::is_draft(&info.id) {
        return;
    }
    let spec = NotificationSpec {
        key: format!("composer.switch:{}", info.id),
        kind: "composer.switch".into(),
        title,
        body: info.title.clone(),
        open: Some(format!("thread:{}", info.id)),
        ..Default::default()
    };
    if let Err(err) = host::notify(&spec) {
        host::log(&format!("couldn't announce a switch: {err}"));
    }
}

fn notify_new_model(provider: &str, m: &ModelInfo, id: &str) {
    let tab = PROVIDERS
        .with(|p| p.borrow().name(provider).map(str::to_owned))
        .unwrap_or_else(|| provider.to_owned());
    let about = m.description.trim();
    let about = if about.is_empty() { String::new() } else { format!("{about}\n") };
    let spec = NotificationSpec {
        key: format!("{NEW_MODEL}{id}"),
        kind: "models.new".into(),
        title: format!("New model: {}", m.display_name),
        body: Some(format!(
            "{about}It's in the model picker. Click to see the models in Settings › Providers › {tab}."
        )),
        sticky: true,
        ..Default::default()
    };
    if let Err(err) = host::notify(&spec) {
        host::log(&format!("couldn't announce {id}: {err}"));
    }
}

/// Legacy unqualified model ids belong to Claude.
fn provider_of(value: &str) -> String {
    PROVIDERS.with(|p| p.borrow().provider_id(value).unwrap_or(CLAUDE).to_owned())
}

/// The Settings section contributed by a provider.
fn settings_section_of(provider: &str) -> String {
    format!("{provider}/settings")
}

const CLAUDE: &str = models::CLAUDE;

/// The provider plugin a model value is qualified with, if any.
fn plugin_provider(value: &str) -> Option<(String, String)> {
    PROVIDERS
        .with(|p| p.borrow().plugin_of(value).map(|(id, name)| (id.to_owned(), name.to_owned())))
}

/// The values of the models the user left out of the picker.
fn hidden_models() -> Vec<String> {
    let Some(saved) = host::kv_get(HIDDEN_MODELS_KEY) else { return Vec::new() };
    json::Value::parse(&saved)
        .as_ref()
        .and_then(json::Value::as_array)
        .map(|values| {
            values.iter().filter_map(|v| v.as_str().map(models::saved_model_id)).collect()
        })
        .unwrap_or_default()
}

fn set_hidden_models(hidden: &[String]) {
    let values = hidden.iter().map(|v| json::Value::String(v.clone())).collect();
    let saved = (!hidden.is_empty()).then(|| json::Value::Array(values).to_string());
    host::kv_set(HIDDEN_MODELS_KEY, saved.as_deref());
}

fn set_model_shown(id: &str, shown: bool) {
    let mut hidden = hidden_models();
    hidden.retain(|v| v != id);
    if !shown {
        hidden.push(id.to_owned());
    }
    set_hidden_models(&hidden);
}

/// The models the picker lists: all but the hidden ones, keeping the
/// thread's own model (`current`). If that leaves none, all of them, so a
/// thread always has something to pick.
fn shown_models<'a>(models: Vec<&'a ModelInfo>, current: Option<&str>) -> Vec<&'a ModelInfo> {
    filter_hidden(models, &hidden_models(), current)
}

fn filter_hidden<'a>(
    models: Vec<&'a ModelInfo>,
    hidden: &[String],
    current: Option<&str>,
) -> Vec<&'a ModelInfo> {
    let shown: Vec<&ModelInfo> = models
        .iter()
        .copied()
        .filter(|m| {
            let id = model_id(m);
            !hidden.contains(&id) || current == Some(id.as_str())
        })
        .collect();
    if shown.is_empty() { models } else { shown }
}

/// Settings › Providers › `provider`: its models, each ticked if the picker
/// lists it. The last one ticked can't be unticked.
fn models_section(models: &[ModelInfo], provider: &str, highlighted: bool) -> El {
    let mine: Vec<&ModelInfo> =
        PROVIDERS.with(|p| models::picker_models(models, provider, &p.borrow()));
    if mine.is_empty() {
        return div();
    }
    let hidden = hidden_models();
    let shown = mine.iter().filter(|m| !hidden.contains(&model_id(m))).count();
    let rows = mine.iter().map(|m| {
        let id = model_id(m);
        let on = !hidden.contains(&id);
        let locked = on && shown == 1;
        div()
            .flex_row()
            .items_center()
            .gap(10.)
            .px(10.)
            .py(6.)
            .rounded(8.)
            .when(!locked, |d| {
                d.hover(|s| s.bg("surface-hover"))
                    .on_click(action(if on { "hide-model" } else { "show-model" }, &id))
            })
            .when(locked, |d| d.opacity(0.6))
            .child(
                div()
                    .size(16.)
                    .flex_none()
                    .rounded(4.)
                    .border_1()
                    .border_color(if on { "accent" } else { "border-strong" })
                    .when(on, |d| d.bg("accent-soft"))
                    .items_center()
                    .justify_center()
                    .child(
                        icon("check").size(12.).text_color("accent").when(!on, |d| d.opacity(0.)),
                    ),
            )
            .child(text(m.display_name.clone()).text_sm().flex_none())
            .child(
                text(m.description.clone())
                    .text_xs()
                    .text_color("text-faint")
                    .flex_1()
                    .min_w_0()
                    .truncate(),
            )
    });
    div()
        .flex_col()
        .gap(6.)
        .child(settings_heading("Models in the picker", highlighted))
        .child(
            text(
                "Untick a model to leave it out of the model picker and Alt-P. A new model shows up by \
                 itself, with a notification. A thread already on a model you untick keeps it.",
            )
            .text_xs()
            .text_color("text-muted"),
        )
        .child(div().flex_col().gap(2.).children(rows))
}

/// A newly created thread can have a qualified model before its provider is set.
fn model_icon(info: &ThreadInfo) -> String {
    if let Some(icon) =
        PROVIDERS.with(|p| p.borrow().provider_id(info.model.as_deref()?).map(provider_icon))
    {
        return icon;
    }
    provider_icon(host::thread_provider(&info.id).as_deref().unwrap_or_default())
}

/// What remote thread `thread`'s computer announces for its models
/// (`models::Facts::remote`), cached until the next catalog refresh.
fn remote_facts(thread: &str) -> models::Facts {
    REMOTE_FACTS.with(|f| {
        f.borrow_mut()
            .entry(thread.to_owned())
            .or_insert_with(|| models::Facts::remote(thread))
            .clone()
    })
}

/// The icon provider `id` announces (see [`models::Facts::icon`]).
fn provider_icon(id: &str) -> String {
    FACTS.with(|f| f.borrow().icon(id).to_owned())
}

/// The sub-heading qualified model `value` is listed under, if any.
fn model_group(value: &str) -> Option<String> {
    FACTS.with(|f| f.borrow().group(value).map(str::to_owned))
}

/// The model a thread runs (see [`models::model_name`]).
fn model_name(info: &ThreadInfo, list: &[ModelInfo]) -> (Option<String>, String) {
    PROVIDERS.with(|p| models::model_name(info, list, &p.borrow()))
}

/// A catalog entry's exact model id (see [`models::model_id`]).
fn model_id(m: &ModelInfo) -> String {
    PROVIDERS.with(|p| models::model_id(m, &p.borrow()))
}

/// The newest model of each family, in catalog order, plus `current` if it's
/// an older one.
fn latest_models<'a>(models: &'a [ModelInfo], current: Option<&str>) -> Vec<&'a ModelInfo> {
    PROVIDERS.with(|p| models::latest(models, current, &p.borrow()))
}
