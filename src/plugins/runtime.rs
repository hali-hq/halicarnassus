//! The WebAssembly runtime: compiling plugin components, instantiating them
//! with the host API linked in, and calling their exports with a time limit.

use std::{
    collections::BTreeMap,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::{Condvar, Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use gpui::App;
use wasmtime::{
    Config, Engine, ResourceLimiter, Store,
    component::{Component, HasSelf, Linker, ResourceTable},
};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

use super::{compile_cache, output::Output};

pub mod wit {
    wasmtime::component::bindgen!({
        path: "plugins/sdk/wit",
        world: "plugin",
        // A view compares the nodes a render returns with the last ones, and
        // redraws only if they differ.
        additional_derives: [PartialEq],
    });
}

pub use wit::hal::plugin::types as t;

/// How long one call into a plugin may run before it's stopped, in ticks of
/// [`TICK`]; `manifest` and `init` get longer.
const CALL_BUDGET_TICKS: u64 = 150;
const INIT_BUDGET_TICKS: u64 = 500;
/// How often the epoch ticks.
const TICK: Duration = Duration::from_millis(10);

/// WebAssembly runs with a deadline now, on any thread: how many. The epoch
/// only ticks while there are some, so an idle app doesn't wake every tick.
#[expect(
    clippy::mutex_atomic,
    reason = "the ticker parks on `RUNNING_CHANGED`, which needs the lock"
)]
static RUNNING: Mutex<usize> = Mutex::new(0);
static RUNNING_CHANGED: Condvar = Condvar::new();

/// Held while WebAssembly runs with an epoch deadline, so the epoch ticks.
/// Deadlines count from when they're set, so a ticker that was parked
/// doesn't shorten them.
pub(super) struct Running(());

impl Running {
    #[must_use = "the epoch ticks only while it's held"]
    pub(super) fn start() -> Self {
        let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
        *running += 1;
        let first = *running == 1;
        drop(running);
        if first {
            // Every engine's ticker (tests start several runtimes).
            RUNNING_CHANGED.notify_all();
        }
        Running(())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
    }
}

/// Tick the epoch while anything runs ([`Running`]); park otherwise. Ends
/// with the engine.
fn tick(engine: &wasmtime::EngineWeak) {
    loop {
        let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
        while *running == 0 {
            running = RUNNING_CHANGED.wait(running).unwrap_or_else(PoisonError::into_inner);
        }
        drop(running);
        std::thread::sleep(TICK);
        let Some(engine) = engine.upgrade() else { return };
        engine.increment_epoch();
    }
}

/// The most WebAssembly memory one plugin instance may have. Built-ins use a
/// few MB; this only stops a runaway one from taking the machine's memory.
const MAX_MEMORY: u64 = 1 << 30;

/// Something a plugin asked the host to do. Collected during the call and
/// applied right after it returns, when the app isn't borrowed.
#[derive(Debug)]
pub enum Effect {
    EnsureProject(PathBuf),
    ProbeCommands(PathBuf, String),
    ProjectCommands(PathBuf, u64, Vec<crate::agent::CommandInfo>, Vec<String>),
    SelectThread(String),
    /// `mark-seen`: the user saw how this thread's turn ended.
    MarkSeen(String),
    /// `set-dismissed-questions`: this device's dismissed final questions.
    SetDismissedQuestions(Vec<(String, u64)>),
    NewThread(Option<String>),
    /// A new thread for a pane of its own (never one already on screen).
    NewPaneThread(Option<String>),
    /// A new conversation with no project; `true`: for a pane of its own.
    NewProjectlessThread(bool),
    DeleteThread(String),
    ArchiveThread(String),
    UnarchiveThread(String),
    /// `move-project`: path, position.
    MoveProject(PathBuf, usize),
    /// `remove-project`: path.
    RemoveProject(PathBuf),
    /// `add-project`: path.
    AddProject(PathBuf),
    /// `set-project-icon`: path, the image to copy (none: back to the default).
    SetProjectIcon(PathBuf, Option<PathBuf>),
    /// `set-project-settings`: refresh project display name and icon initials.
    SyncProjectName(PathBuf),
    /// `move-thread`: id, position.
    MoveThread(String, usize),
    /// `pin-thread`: id, position (none: last).
    PinThread(String, Option<usize>),
    /// `unpin-thread`: id.
    UnpinThread(String),
    /// `move-thread-to-folder`: id, folder.
    MoveThreadToFolder(String, PathBuf),
    OpenFolder,
    /// `envelope.sender`: `None` when a built-in sends for the user.
    Send {
        thread: String,
        text: String,
        attachments: Vec<t::Attachment>,
        envelope: crate::thread::Envelope,
    },
    Interrupt(String),
    /// `stop-task`: thread, task.
    StopTask(String, String),
    QueueMessage {
        thread: String,
        text: String,
        attachments: Vec<t::Attachment>,
        envelope: crate::thread::Envelope,
    },
    Unqueue(String, u64),
    /// Send a queued message now: (thread, outbox id).
    SendQueued(String, u64),
    ForkThread(String),
    /// A fork from item `item` of `thread`, given the id `fork`.
    ForkThreadAt {
        thread: String,
        item: u64,
        fork: String,
    },
    SetModel(String, Option<String>),
    SetEffort(String, Option<String>),
    SetAccount(String, Option<String>),
    /// A thread's model and an account of the model's provider as one
    /// choice (`set-model-and-account`): a remote thread's goes to its
    /// computer, a local one's is [`crate::thread::Thread::set_model_and_account`].
    SetModelAndAccount {
        thread: String,
        model: String,
        account: Option<String>,
    },
    SetThreadEnv(String, std::collections::BTreeMap<String, String>),
    RenameThread(String, String),
    SetThreadBackground(String, bool),
    SetMode(String, t::PermissionMode),
    AnswerPermission {
        thread: String,
        tool: String,
        allow: bool,
        always: bool,
    },
    AnswerQuestion {
        thread: String,
        tool: String,
        answers: Vec<(String, String)>,
    },
    ToggleExpanded(String, u64),
    PickFiles(String, bool),
    /// `import-attachments`: input id, paths, the plugin's name (for
    /// telling the user about images that couldn't be attached), and
    /// whether they're for another computer's thread (held in memory only,
    /// `import-attachments-for`).
    ImportAttachments(String, Vec<String>, String, bool),
    /// `pick-folder`: token, prompt.
    PickFolder(String, String),
    InstallToolchain,
    RemoveToolchain,
    FocusInput(String),
    FocusView(u64),
    FocusViewItself(u64),
    SetViewKeys(Vec<String>),
    /// `list-drops`: action prefixes and their list's axis.
    ListDrops(Vec<(String, t::Axis)>),
    /// `watch-drags`: the drags a plugin follows.
    WatchDrags(super::registry::DragWatch),
    /// `watch-reference-drops`: targets showing a dragged reference themselves.
    WatchReferences(super::registry::ReferenceWatch),
    /// `drag-cards`: drags drawn as small windows.
    DragCards(Vec<t::DragCard>),
    /// `glide-nodes`: id prefixes of nodes that glide when a drag moves them.
    GlideNodes(Vec<String>),
    /// `divider-clicks`: the action a click on a divider sends ("" for none).
    DividerClicks(String),
    /// `sliders`: click-action prefixes and their number of stops.
    Sliders(Vec<(String, u32)>),
    /// Bind these of the plugin's commands only in its views.
    ScopeCommands(Vec<String>),
    /// What one of the plugin's commands says now (`set-command-state`).
    SetCommandState(String, t::CommandState),
    SetMenus(Vec<wit::hal::plugin::host::Menu>),
    /// Ask git again for `app-info`'s `host-changes`.
    RefreshHostChanges,
    /// Aggregate cross-thread usage off the main thread for `usage-overview`.
    RefreshUsageOverview(Option<u64>, crate::store::usage::Query),
    /// `check-for-updates`, `install-update`, `set-update-channel`.
    Update(crate::updater::Request),
    /// `set-app-icon`. Views draw the app icon again (a new epoch).
    SetAppIcon(crate::settings::AppIcon),
    /// `set-data-folder`, once the choice is saved: quit and open again.
    Relaunch,
    ConfirmProfileReset,
    SetInputText(String, String),
    ReplaceInputRange(String, u32, u32, String),
    /// `set-input-spans` (with empty labels) and `set-input-chips`.
    SetInputChips(String, Vec<t::InputChip>),
    SetMentionables(t::MentionSource),
    /// `publish`, checked already: the publishing instance's
    /// [`HostState::serial`], so a replaced instance's go nowhere, the
    /// round of changes it answers (see `channels`), and the channel, key and
    /// value (empty: withdraw it).
    Publish {
        serial: u64,
        round: u32,
        channel: String,
        key: String,
        value: String,
    },
    Extend(Vec<t::Extension>),
    Copy(String),
    CopyImage(Vec<u8>),
    OpenUrl(String),
    RequestRender,
    /// `set-vector-scene` or `clear-vector-scene` changed this scene (the
    /// plugin's state has it already): redraw the views showing it.
    VectorScene(String),
    /// `vector-zoom`: move about this scene where it's shown with `pan-zoom`.
    VectorZoom(String, t::VectorZoomOp),
    SetTimer(u32, String),
    OpenModal(String, String),
    /// `open-fullscreen`: (panel, props).
    OpenFullscreen(String, String),
    /// `open-blocking`: (panel, props).
    OpenBlocking(String, String),
    CloseModal,
    /// `set-modifier-hint`: (panel, delay in ms).
    SetModifierHint(Option<String>, u32),
    /// `watch-modifiers`: (token, delay in ms).
    WatchModifiers(Option<String>, u32),
    /// `notify`: the id it was given, the sender's name, and what to show.
    Notify(u64, String, t::NotificationSpec),
    /// `withdraw-notification`: the key.
    WithdrawNotification(String),
    DismissNotification(u64),
    /// `activate-notification`: (id, action).
    ActivateNotification(u64, Option<String>),
    SetToastPanel(Option<String>),
    SetLayout(String),
    RunCommand(String),
    /// `call-plugin`: (plugin, method, args).
    CallPlugin(String, String, Vec<String>),
    ReloadPlugin(String),
    /// Replace the calling plugin's runtime theme overrides.
    SetTheme(Vec<(String, u32)>),
    SetPluginEnabled(String, bool),
    RecheckRequirements,
    SetPluginLiveReload(String, bool),
    /// A provider plugin said what it offers: models may have changed.
    ProvidersChanged {
        readiness_changed: bool,
    },
    /// An importer offered something new: redraw whoever lists it.
    ImportsChanged,
    /// `import-refresh`: ask every importer what it can import.
    ImportRefresh,
    /// `import-conversation`: (importer, offer id).
    ImportLoad(String, String),
    /// `import-deliver`, read: make it a thread (offer id, conversation).
    ImportCreate(String, Box<crate::import::Conversation>),
    CustomizePlugin(String),
    CreatePlugin(String, String),
    MergePluginUpdate(String),
    ResetPlugin(String),
    /// Ask the user to allow a capability for the calling plugin (which is
    /// the grantee: where it was loaded from).
    RequestCapability(crate::processes::grants::Grantee, String),
    /// `set-capability` (already checked): the user's answer for a grantee.
    SetCapability(crate::processes::grants::Grantee, String, bool),
    /// `set-project-trust` (already checked): (folder, trusted).
    SetProjectTrust(String, bool),
    /// Follow a file the plugin just opened on the file watcher
    /// (`crate::textfiles::follow`).
    FollowFile(u32),
    /// Scroll the plugin's `file-view`s of a file to a line.
    FileViewScroll(u32, u64),
    /// Put the cursor of the plugin's `file-view`s of a file on a line,
    /// scrolling only as far as it takes to show it.
    FileViewReveal(u32, u64),
    /// What keys do in the plugin's `file-view`s: (keystroke, action).
    FileViewKeys(Vec<(String, String)>),
    /// Highlight the plugin's view of a file as a language (`None`: guess).
    FileViewLanguage(u32, Option<String>),
    /// Soft-wrap the plugin's view of a file, or not.
    FileViewWrap(u32, bool),
    /// `file-save`: save the draft of a file.
    FileSave(u32),
    /// `file-edit-resolve`: keep the draft over a change on disk, or drop it.
    FileEditResolve(u32, bool),
    /// `scroll-to-child` / `scroll-child-to-bottom`: (id, child, the view
    /// whose render asked, whether the row goes at the bottom).
    ScrollToChild(String, u32, Option<u64>, bool),
    /// `scroll-to-node`: the node id.
    ScrollToNode(String),
    /// `backdrop-blur`: (node id, the glass, or none to stop).
    BackdropBlur(String, Option<t::BackdropSpec>),
    /// `set-blur`: the blur radius.
    SetBlur(f32),
    /// `set-motion`: whether windows and panes move.
    SetMotion {
        windows: bool,
        panes: bool,
    },
    /// `set-fonts`: the interface's and code's font families.
    SetFonts {
        ui: String,
        mono: String,
    },
    /// `set-text-size`: interface and code text sizes in px.
    SetTextSize {
        ui: f32,
        mono: f32,
    },
    /// `webview-show`: (node id, the page, or none to stop).
    WebviewShow(String, Option<u32>),
    /// `webview-open` of another computer's PDF: (the page, opened blank;
    /// the handle to fetch into it). `computers::documents`.
    #[cfg_attr(
        not(target_os = "macos"),
        allow(dead_code, reason = "remote PDFs open in WebKit pages, which only macOS has")
    )]
    OpenDocument(u32, String),
    /// `select-input`: focus an input with its text selected.
    SelectInput(String),
    /// `webview-focus`: give the page the keyboard.
    WebviewFocus(u32),
    /// `set-keybinding` (already checked).
    SetKeybinding(String, Option<Vec<String>>),
    /// `capture-keys`.
    CaptureKeys(bool),
    /// Show a reference; the layout decides where.
    Open(String, t::Placement),
    /// `open-choosing`: a new pane the user places, if the layout can.
    OpenChoosing(String),
    OpenInTab(String),
    OpenNavigate(String),
    /// Stop showing a reference.
    Close(String),
    /// Replace the plugin's catalog entries.
    PublishCatalog(Vec<t::CatalogEntry>),
    SetOffscreen(Vec<String>),
    /// `set-workspace-context`.
    SetWorkspaceContext(Option<super::screen::WorkspaceContext>),
    /// Save the window as a PNG: (path, max width, 0 for full size).
    Screenshot(PathBuf, u32),
    /// `watch`: start (true) or stop following changes at a path.
    Watch(PathBuf, bool),
    /// `load-earlier`: read further back in a remote thread.
    LoadEarlier(String),
    /// A plugin read a local thread whose history is still on disk: load it
    /// in the background, then say its items changed.
    LoadHistory(String),
    /// `mark-read`: (thread, item) the user saw.
    MarkRead(String, u64),
    /// `remote-send-act`: cancel, retry or forget a send to another
    /// computer, by its id.
    RemoteSend(String, wit::hal::plugin::host::RemoteSendAction),
    /// `move-to-new-worktree`: move an untouched thread into a new worktree
    /// named after its title, the one `text` (its first message) gets.
    MoveToWorktree {
        thread: String,
        text: String,
    },
    /// `new-worktree-thread`: a thread with this id in the new worktree
    /// (checked already), made active, and its first message.
    WorktreeThread {
        id: String,
        worktree: crate::git::NewWorktree,
        prompt: String,
        sender: Option<crate::thread::Sender>,
    },
    /// `start-thread(-with)`: a background thread with this id, set up as
    /// asked, and its first message.
    StartThread {
        id: String,
        /// `None`: a new conversation with no project.
        cwd: Option<PathBuf>,
        prompt: String,
        sender: Option<crate::thread::Sender>,
        /// The Claude account to run on, set before the first message.
        account: Option<String>,
        setup: Box<crate::app_state::NewThread>,
    },
    /// The user went somewhere (`host::visit`).
    Visit(String),
    /// `subscribe`: what the plugin cares about from now on.
    Subscribe(Vec<wit::hal::plugin::host::Interest>),
    /// `subscribe-view`: what one of its views cares about from now on.
    SubscribeView(u64, Vec<wit::hal::plugin::host::Interest>),
    /// A host call changed these (a setting, say) for every plugin.
    Changed(super::interests::Topics),
    /// `set-log-to-disk` did.
    LogToDiskChanged,
    /// `remote` (Settings → Remote's server actions), or `remote-status` finding
    /// what Tailscale said stale.
    Remote(crate::remote::Action),
    /// `remote-computers-act` (Settings → Remote's client actions).
    Computers(crate::computers::Action),
    /// Change a new thread on another computer before its first message.
    RemoteDraft(String, crate::computers::actions::DraftChange),
    /// Ask another computer for the composer's lists.
    RemoteComplete(crate::computers::complete::Want),
}

/// `*mut App`, valid only while the host is inside a call into the plugin.
pub struct AppPtr(*mut App);

// SAFETY: it's only ever set (non-null) on the main thread, for a call into
// a plugin there. Workers' stores move to threads of their own, but theirs
// is always null, and they can't reach `HostState::app` (see `worker`).
// Wasmtime merely requires store data to be `Send`.
unsafe impl Send for AppPtr {}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags of one instance (storage, rendering, init), not one state"
)]
pub struct HostState {
    pub plugin_id: String,
    /// This instance, unlike any other made since launch: what it publishes
    /// on channels counts only while it's the one serving its
    /// plugin (see `channels`).
    pub serial: u64,
    /// Its manifest's name, for saying who sent a message.
    pub plugin_name: String,
    wasi: WasiCtx,
    table: ResourceTable,
    /// Its stdout and stderr, on their way to its log.
    pub(super) output: Output,
    app: AppPtr,
    pub effects: Vec<Effect>,
    pub kv: super::config::KvMap,
    /// `kv` changed since it was last saved (see [`HostState::save_kv`]).
    /// Kept true whenever either partition in `kv_dirty_parts` is dirty;
    /// setting it directly (e.g. hot-swap carry-over) marks both.
    pub kv_dirty: bool,
    /// Per-partition dirty flags (`main` `<safe>.json` vs `cache` `<safe>.cache.json`).
    pub kv_dirty_parts: super::config::KvDirty,
    /// It loaded and runs as its plugin (`manager::swap_in` set it up), so
    /// `kv` is its storage to save. Until then, `kv` may be half-written by
    /// a build whose `init` failed, over the storage the next build reads.
    pub kv_adopted: bool,
    /// `kv-commit` actions to answer once `kv` as it is now is on disk
    /// (see [`HostState::save_kv`]).
    pub kv_commits: Vec<String>,
    /// From the manifest (e.g. "process"); the user must also allow them.
    pub capabilities: Vec<String>,
    /// Where this instance was loaded from: its origin and crate key. Set
    /// right after it's instantiated. Trust decisions use this rather than
    /// the manifest id, which any plugin can copy.
    pub source: Option<(super::registry::Origin, String)>,
    /// What this instance has cost so far (the task manager shows it).
    pub usage: Usage,
    /// When it last sent notifications (`notify`).
    pub notify_limit: super::notifications::RateLimit,
    /// While it renders, in debug builds: what it declared (`subscribe`),
    /// to check what the render reads against.
    pub render_check: Option<std::sync::Arc<super::interests::Declared>>,
    /// What it declared last (debug builds): the registry has it only once
    /// the call that declared it returns, and a list's rows render before.
    pub last_declared: Option<std::sync::Arc<super::interests::Declared>>,
    /// The same for each view that declared for itself (`subscribe-view`).
    pub last_declared_views:
        std::collections::HashMap<u64, std::sync::Arc<super::interests::Declared>>,
    /// The view rendering now (`with_read_check` sets it in both debug and
    /// release builds).
    pub render_view: Option<u64>,
    /// `set-list-marks` calls of the render under way: (list id, marks).
    /// The view takes them with the nodes they go with.
    pub list_marks: Vec<(String, Vec<t::ListMark>)>,
    /// `set-list-fill` calls of the render under way: list id → first row.
    pub list_fills: std::collections::HashMap<String, usize>,
    /// `render_check` is that view's own declaration, not its plugin's.
    pub render_own: bool,
    /// The reads it was told about already (see `HostState::reads`).
    pub warned_reads: std::collections::HashSet<&'static str>,
    /// Its vector scenes (`set-vector-scene`), drawn by `image("vector:…")`.
    pub vector_scenes: super::vector::Scenes,
    /// Its own icons (`register-icon`), by their short name: SVG documents
    /// checked when they came, drawn as `<plugin id>/<name>`.
    pub icons: std::collections::HashMap<String, std::sync::Arc<[u8]>>,
    /// `init` is running: the only time `register-icon` is taken.
    pub in_init: bool,
    /// What it was instantiated from, to start its workers from.
    pub component: Option<Component>,
    /// Its workers (`worker-post`); dropping them stops them.
    pub workers: super::worker::Workers,
    /// Set when this is a worker's instance, not a plugin's.
    pub worker: Option<super::worker::WorkerSide>,
}

/// What one plugin instance has cost: its WebAssembly memory and the time
/// spent in calls into it. Kept in the store, which tells it about every
/// memory as it's made and grown.
#[derive(Clone, Copy, Debug, Default)]
pub struct Usage {
    /// Bytes of linear memory, summed over the instance's memories. Memory
    /// never shrinks, so this is also its peak.
    pub memory: u64,
    /// Time spent in calls into it (host functions it called included).
    pub cpu: Duration,
    pub calls: u64,
}

impl ResourceLimiter for Usage {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        // Both are multiples of the 64 KiB page size and fit in `usize`.
        let growth = desired.saturating_sub(current) as u64;
        if self.memory.saturating_add(growth) > MAX_MEMORY {
            // `memory.grow` returns -1, which the plugin's allocator reports
            // as out of memory (a Rust plugin aborts, so it traps).
            return Ok(false);
        }
        self.memory += growth;
        Ok(true)
    }

    fn memory_grow_failed(&mut self, _error: wasmtime::Error) -> wasmtime::Result<()> {
        // Counted in `memory_growing` already (unless it said no); growth
        // failing after that is rare enough (out of address space) not to
        // undo it.
        Ok(())
    }

    fn table_growing(
        &mut self,
        _current: usize,
        _desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        Ok(true)
    }
}

impl WasiView for HostState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView { ctx: &mut self.wasi, table: &mut self.table }
    }
}

impl HostState {
    /// A fresh instance's state: no id yet (its manifest says), its storage
    /// `kv`, and the app as `app` (null outside a call).
    pub(crate) fn new(
        kv: BTreeMap<String, String>,
        app: *mut App,
        component: Option<Component>,
    ) -> Self {
        let output = Output::default();
        let wasi = WasiCtxBuilder::new().stdout(output.clone()).stderr(output.clone()).build();
        static SERIALS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        HostState {
            plugin_id: String::new(),
            serial: SERIALS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            plugin_name: String::new(),
            wasi,
            table: ResourceTable::new(),
            output,
            app: AppPtr(app),
            effects: Vec::new(),
            kv: super::config::KvMap::new(kv),
            kv_dirty: false,
            kv_dirty_parts: super::config::KvDirty::NONE,
            kv_adopted: false,
            kv_commits: Vec::new(),
            capabilities: Vec::new(),
            source: None,
            usage: Usage::default(),
            notify_limit: Default::default(),
            render_check: None,
            last_declared: None,
            last_declared_views: Default::default(),
            render_view: None,
            list_marks: Vec::new(),
            list_fills: std::collections::HashMap::new(),
            render_own: false,
            warned_reads: Default::default(),
            vector_scenes: Default::default(),
            icons: Default::default(),
            in_init: false,
            component,
            workers: Default::default(),
            worker: None,
        }
    }

    /// What it has cost, with its workers.
    pub fn total_usage(&self) -> Usage {
        let workers = self.workers.usage();
        Usage {
            memory: self.usage.memory + workers.memory,
            cpu: self.usage.cpu + workers.cpu,
            calls: self.usage.calls + workers.calls,
        }
    }

    /// The app, for reading state from host functions.
    pub fn app(&self) -> &App {
        assert!(!self.app.0.is_null(), "host function called outside a plugin call");
        // SAFETY: set from a live `&mut App` for the duration of the call, and
        // the caller doesn't touch the app until the call returns.
        unsafe { &*self.app.0 }
    }

    /// Which partitions of `kv` have unsaved changes.
    pub fn effective_kv_dirty(&self) -> super::config::KvDirty {
        if !self.kv_dirty {
            return super::config::KvDirty::NONE;
        }
        if self.kv_dirty_parts.any() { self.kv_dirty_parts } else { super::config::KvDirty::ALL }
    }

    fn set_kv_dirty(&mut self, dirty: super::config::KvDirty) {
        self.kv_dirty_parts = dirty;
        self.kv_dirty = dirty.any();
    }

    /// Save its storage if `kv-set` changed it or `kv-commit` asked: a copy
    /// goes to the storage writer ([`super::kv_writer`]), off the main
    /// thread, unless `now`: the instance is about to go (unloaded,
    /// replaced, quitting), so it's written here and then, and `kv_dirty`
    /// stays set if that fails. Nothing is saved for an instance that never
    /// ran as its plugin (`kv_adopted`): its commits wait for that, and are
    /// refused if it goes first.
    pub fn save_kv(&mut self, now: bool) {
        if !self.kv_adopted {
            if now {
                let commits = std::mem::take(&mut self.kv_commits);
                let why = "The plugin stopped before its storage could be saved.";
                super::kv_writer::refuse(&self.plugin_id, commits, why);
            }
            return;
        }
        if !self.kv_dirty && self.kv_commits.is_empty() {
            return;
        }
        let dirty = self.effective_kv_dirty();
        let commits = std::mem::take(&mut self.kv_commits);
        if !now {
            super::kv_writer::queue_committing(&self.plugin_id, self.kv.clone(), dirty, commits);
            self.set_kv_dirty(super::config::KvDirty::NONE);
            return;
        }
        match super::kv_writer::flush_committing(&self.plugin_id, &self.kv, dirty, commits) {
            Ok(()) => self.set_kv_dirty(super::config::KvDirty::NONE),
            Err((remaining, err)) => {
                self.set_kv_dirty(remaining);
                plugin_log!(self.plugin_id, "[plugins] couldn't save its storage: {err:#}");
            }
        }
    }
}

impl Drop for HostState {
    /// The last chance to save what `kv-set` changed: the plugin was unloaded
    /// or replaced and may not be called again.
    fn drop(&mut self) {
        self.save_kv(true);
    }
}

pub struct Runtime {
    engine: Engine,
    linker: Linker<HostState>,
}

static RUNTIME: OnceLock<std::result::Result<Runtime, String>> = OnceLock::new();

pub fn runtime() -> Result<&'static Runtime> {
    RUNTIME
        .get_or_init(|| Runtime::new().map_err(|e| format!("{e:#}")))
        .as_ref()
        .map_err(|e| anyhow::anyhow!("plugin runtime failed to start: {e}"))
}

/// Precompiled native bytes ready to be written to the compile cache off the
/// critical path ([`compile_cache::write`]). The cache path is already
/// [`compile_cache::claim`]ed before this is returned, so concurrent pruning
/// leaves it alone.
pub(super) struct PendingCacheWrite {
    wasm: PathBuf,
    cached: PathBuf,
    native: Vec<u8>,
}

impl PendingCacheWrite {
    pub(super) fn persist(self) {
        if let Err(err) = compile_cache::write(&self.cached, &self.native) {
            log!("[plugins] couldn't cache the build of {}: {err}", self.wasm.display());
        }
    }
}

impl Runtime {
    fn new() -> Result<Self> {
        let mut config = Config::new();
        config.wasm_component_model(true);
        config.epoch_interruption(true);
        let engine = Engine::new(&config)?;
        let mut linker = Linker::new(&engine);
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker)?;
        wit::Plugin::add_to_linker::<_, HasSelf<_>>(&mut linker, |state| state)?;

        // Drives call time limits.
        let ticker = engine.weak();
        std::thread::Builder::new()
            .name("plugin-epoch".into())
            .spawn(move || tick(&ticker))
            .context("couldn't start the plugin-epoch thread")?;
        Ok(Runtime { engine, linker })
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// Compile a component, reusing a cached native build from the host-owned
    /// `plugin-cache` directory when the bytes haven't changed; the flag says
    /// whether it did. On a miss, returns a [`PendingCacheWrite`] so the caller
    /// can persist the `.cwasm` entry (`F_FULLFSYNC`) asynchronously without
    /// blocking plugin instantiation. Slow on a miss: call off the main thread.
    pub(super) fn compile_deferred(
        &self,
        wasm: &Path,
    ) -> Result<(Component, bool, Option<PendingCacheWrite>)> {
        self.compile_in_deferred(wasm, &compile_cache::dir())
    }

    #[cfg(test)]
    fn compile_in(&self, wasm: &Path, cache_dir: &Path) -> Result<(Component, bool)> {
        let (component, cached, pending) = self.compile_in_deferred(wasm, cache_dir)?;
        if let Some(pending) = pending {
            pending.persist();
        }
        Ok((component, cached))
    }

    fn compile_in_deferred(
        &self,
        wasm: &Path,
        cache_dir: &Path,
    ) -> Result<(Component, bool, Option<PendingCacheWrite>)> {
        let bytes = std::fs::read(wasm).with_context(|| format!("reading {}", wasm.display()))?;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut hasher);
        self.engine.precompile_compatibility_hash().hash(&mut hasher);
        let cached = compile_cache::entry(cache_dir, hasher.finish());
        // Before anything reads or writes it: pruning leaves it alone now.
        compile_cache::claim(&cached);
        if let Ok(native) = std::fs::read(&cached) {
            // Read into memory rather than `deserialize_file`: under macOS's
            // Hardened Runtime, mmap-ing a cached file executable requires
            // `disable-library-validation`, whereas `deserialize` only needs
            // `allow-unsigned-executable-memory` (T-a0wk).
            // SAFETY: `compile_deferred` always passes the host-owned
            // `compile_cache::dir()` (`<data_dir>/plugin-cache`), which is mode
            // 0700 and refused by `crate::remote::is_secret` across all plugin
            // file APIs (`plugins::fs::absolute`, `host_api`, `textfiles`,
            // `remote`); entries are written atomically via temp-file +
            // `sync_all` + rename (`compile_cache::write` ->
            // `plugins::fs::write_atomic`) solely from
            // `Engine::precompile_component`; and the filename hashes both the
            // wasm bytes and `self.engine.precompile_compatibility_hash()`.
            if let Ok(component) = unsafe { Component::deserialize(&self.engine, &native) } {
                return Ok((component, true, None));
            }
        }
        let native = self
            .engine
            .precompile_component(&bytes)
            .map_err(|e| anyhow::anyhow!("compiling {}: {e:#}", wasm.display()))?;
        // SAFETY: produced by this engine just now.
        let component = unsafe { Component::deserialize(&self.engine, &native) }
            .map_err(|e| anyhow::anyhow!("{e:#}"))?;
        let pending = PendingCacheWrite { wasm: wasm.to_path_buf(), cached, native };
        Ok((component, false, Some(pending)))
    }

    pub fn instantiate(
        &self,
        component: &Component,
        kv: BTreeMap<String, String>,
        cx: &mut App,
    ) -> Result<(Instance, t::Manifest)> {
        // Instantiating runs the component's start code, which may call host
        // functions (`HostState::app`): give it the app as a call would.
        let mut store =
            Store::new(&self.engine, HostState::new(kv, cx as *mut App, Some(component.clone())));
        store.limiter(|state| &mut state.usage);
        store.epoch_deadline_trap();
        store.set_epoch_deadline(INIT_BUDGET_TICKS);
        let running = Running::start();
        let bindings = wit::Plugin::instantiate(&mut store, component, &self.linker);
        drop(running);
        store.data_mut().app = AppPtr(std::ptr::null_mut());
        let bindings =
            bindings.map_err(|err| anyhow::anyhow!(describe_trap(&err, INIT_BUDGET_TICKS)))?;
        let mut instance = Instance { store, bindings, poisoned: None };
        let manifest = instance
            .call_with_budget(cx, INIT_BUDGET_TICKS, |p, s| p.call_manifest(s))
            .map_err(anyhow::Error::msg)?;
        instance.store.data_mut().plugin_id.clone_from(&manifest.id);
        instance.store.data_mut().plugin_name.clone_from(&manifest.name);
        instance.store.data_mut().capabilities.clone_from(&manifest.capabilities);
        // What it printed before it said who it is.
        instance.flush_output(false);
        Ok((instance, manifest))
    }
}

pub struct Instance {
    store: Store<HostState>,
    bindings: wit::Plugin,
    /// Set after a trap: a trapped instance can't be entered again.
    poisoned: Option<String>,
}

impl Instance {
    pub fn state(&mut self) -> &mut HostState {
        self.store.data_mut()
    }

    /// Its icon `name` (the short name it registered), if it has one.
    pub fn icon(&self, name: &str) -> Option<std::sync::Arc<[u8]>> {
        self.store.data().icons.get(name).cloned()
    }

    /// Its vector scene `name`, if it set one.
    pub fn vector_scene(&self, name: &str) -> Option<std::sync::Arc<super::vector::Stored>> {
        self.store.data().vector_scenes.get(name)
    }

    pub fn poisoned(&self) -> Option<&str> {
        self.poisoned.as_deref()
    }

    /// What it has cost, with its workers.
    pub fn usage(&self) -> Usage {
        self.store.data().total_usage()
    }

    /// Whether one of its workers has this id (see `worker`).
    pub fn runs_worker(&self, id: u64) -> bool {
        self.store.data().workers.runs(id)
    }

    /// Scripted tests (`HAL_CRASH`): act as if the plugin had trapped.
    pub fn dev_poison(&mut self) {
        self.poisoned = Some("Simulated crash (HAL_CRASH)".into());
    }

    /// Call into the plugin. Effects it requested are left in `state().effects`.
    pub fn call<R>(
        &mut self,
        cx: &mut App,
        f: impl FnOnce(&wit::Plugin, &mut Store<HostState>) -> wasmtime::Result<R>,
    ) -> std::result::Result<R, String> {
        self.call_with_budget(cx, CALL_BUDGET_TICKS, f)
    }

    pub fn call_init(
        &mut self,
        cx: &mut App,
        previous: Option<String>,
    ) -> std::result::Result<(), String> {
        // Its icons are the ones this `init` registers.
        let state = self.store.data_mut();
        state.icons.clear();
        state.in_init = true;
        let result = self
            .call_with_budget(cx, INIT_BUDGET_TICKS, |p, s| p.call_init(s, previous.as_deref()));
        self.store.data_mut().in_init = false;
        result
    }

    fn call_with_budget<R>(
        &mut self,
        cx: &mut App,
        ticks: u64,
        f: impl FnOnce(&wit::Plugin, &mut Store<HostState>) -> wasmtime::Result<R>,
    ) -> std::result::Result<R, String> {
        if let Some(err) = &self.poisoned {
            return Err(err.clone());
        }
        self.store.data_mut().app = AppPtr(cx as *mut App);
        self.store.set_epoch_deadline(ticks);
        let started = Instant::now();
        let running = Running::start();
        let result = f(&self.bindings, &mut self.store);
        drop(running);
        let state = self.store.data_mut();
        state.app = AppPtr(std::ptr::null_mut());
        state.usage.cpu += started.elapsed();
        state.usage.calls += 1;
        // Whatever called it: what it set or committed goes to the writer
        // (nothing until it's adopted as its plugin, see `save_kv`).
        state.save_kv(false);
        match result {
            Ok(value) => {
                self.flush_output(false);
                Ok(value)
            }
            Err(err) => {
                let trap = describe_trap(&err, ticks);
                let printed = self.store.data().output.crash_tail();
                self.flush_output(true);
                let id = &self.store.data().plugin_id;
                if !id.is_empty() {
                    plugin_log!(id, "[plugins] {id} crashed: {trap}");
                }
                let message = match printed.trim() {
                    "" => format!("The plugin crashed: {trap}"),
                    printed => format!("The plugin crashed: {trap}\n{printed}"),
                };
                self.poisoned = Some(message.clone());
                Err(message)
            }
        }
    }

    /// Move what the plugin printed to its log: the finished lines, or
    /// everything (`all`). Kept until it has said its id (in `manifest`).
    fn flush_output(&mut self, all: bool) {
        let state = self.store.data();
        if state.plugin_id.is_empty() {
            return;
        }
        let lines = state.output.take_lines(all);
        if !lines.is_empty() {
            crate::log::printed(&state.plugin_id, lines);
        }
    }
}

/// Why a call with a budget of `ticks` failed, readably.
fn describe_trap(err: &wasmtime::Error, ticks: u64) -> String {
    match err.downcast_ref::<wasmtime::Trap>() {
        Some(wasmtime::Trap::Interrupt) => {
            format!("it took too long (over {}) and was stopped", budget_text(ticks))
        }
        Some(trap) => format!("{trap}"),
        None => format!("{err:#}"),
    }
}

/// A budget of `ticks` as people say it: "1.5s", "5s".
fn budget_text(ticks: u64) -> String {
    let budget = TICK.saturating_mul(u32::try_from(ticks).unwrap_or(u32::MAX));
    format!("{}s", budget.as_secs_f64())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A core module exporting `f`, which loops forever: `(loop (br 0))`.
    const RUNAWAY: &[u8] = &[
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // magic, version
        0x01, 0x04, 0x01, 0x60, 0x00, 0x00, // type: () -> ()
        0x03, 0x02, 0x01, 0x00, // function 0 has type 0
        0x07, 0x05, 0x01, 0x01, b'f', 0x00, 0x00, // export "f"
        0x0a, 0x09, 0x01, 0x07, 0x00, 0x03, 0x40, 0x0c, 0x00, 0x0b, 0x0b, // code
    ];

    #[test]
    fn a_runaway_call_is_stopped_though_the_ticker_was_parked() {
        let rt = Runtime::new().expect("the runtime starts");
        let module = wasmtime::Module::new(&rt.engine, RUNAWAY).expect("the module compiles");
        // Nothing runs: the ticker parks.
        std::thread::sleep(TICK * 3);
        let mut store = Store::new(&rt.engine, ());
        store.epoch_deadline_trap();
        store.set_epoch_deadline(5);
        let instance =
            wasmtime::Instance::new(&mut store, &module, &[]).expect("the module instantiates");
        let f = instance.get_typed_func::<(), ()>(&mut store, "f").expect("it exports f");
        // On a thread, so a ticker that never ticks fails the test rather
        // than hanging it.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _running = Running::start();
            let _gone = tx.send(f.call(&mut store, ()));
        });
        let result = rx.recv_timeout(Duration::from_secs(10)).expect("the loop was stopped");
        let err = result.expect_err("the loop never ends on its own");
        assert_eq!(err.downcast_ref::<wasmtime::Trap>(), Some(&wasmtime::Trap::Interrupt));
    }

    #[test]
    fn timeouts_say_their_own_budget() {
        assert_eq!(budget_text(CALL_BUDGET_TICKS), "1.5s");
        assert_eq!(budget_text(INIT_BUDGET_TICKS), "5s");
        let err = wasmtime::Error::new(wasmtime::Trap::Interrupt);
        assert_eq!(
            describe_trap(&err, INIT_BUDGET_TICKS),
            "it took too long (over 5s) and was stopped"
        );
    }

    #[test]
    fn memory_stops_growing_at_the_cap() {
        let mut usage = Usage::default();
        let page = 64 << 10;
        assert!(usage.memory_growing(0, 16 * page, None).unwrap());
        assert_eq!(usage.memory, 16 * page as u64);
        let cap = usize::try_from(MAX_MEMORY).unwrap();
        assert!(!usage.memory_growing(16 * page, cap + page, None).unwrap(), "over the cap");
        assert_eq!(usage.memory, 16 * page as u64, "a refused growth isn't counted");
        assert!(usage.memory_growing(16 * page, cap, None).unwrap(), "up to it");
        assert_eq!(usage.memory, MAX_MEMORY);
        assert!(!usage.memory_growing(cap, cap + page, None).unwrap(), "not a page more");
    }

    /// A plugin built against the WIT of 2026-12-01, before remote threads
    /// (rebuilt 2026-12-02 when `surface-info` gained `computers`, T-tekg,
    /// and again when `style` gained `line-clamp`, T-xob0, and on 2026-12-04
    /// when `surface-info` gained `listed`, and on 2026-12-08 when
    /// `thread-info` gained `unread-from`; on 2026-12-14 before
    /// `provider-facts`, with a `providers` method)
    /// (`fixtures/compat_probe/`, kept compiled): the host must still link
    /// it, hand it events and take its calls, and it still reads providers
    /// and models that announce facts it doesn't know. Additions to the WIT
    /// that change an existing record, variant or function break this.
    #[test]
    fn loads_a_plugin_built_against_an_older_wit() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let rt = Runtime::new().expect("the runtime starts");
            let wasm = include_bytes!("fixtures/compat_probe.wasm");
            let component = Component::new(rt.engine(), wasm).expect("it compiles");
            let (mut instance, manifest) =
                rt.instantiate(&component, BTreeMap::new(), cx).expect("it links");
            assert_eq!(manifest.id, "test.compat-probe");
            instance.call_init(cx, None).expect("init");
            let event =
                t::HostEvent::ActiveThreadChanged(Some("remote:0123456789abcdef:t1".into()));
            instance.call(cx, |p, s| p.call_on_host_event(s, &event)).expect("an event");
            let caller = t::Caller { plugin: None, thread: None, cwd: String::new() };
            let events =
                instance.call(cx, |p, s| p.call_call(s, "events", &[], &caller)).expect("a call");
            assert_eq!(events, Ok("1".to_owned()));
            // A provider announcing every new fact, read through the old records.
            let id = "test.compat-provider";
            crate::agent::plugins::provide(
                id,
                r#"{"name": "P", "available": true, "icon": "bot", "blurb": "b",
                    "recap_bytes": 1, "sign_in": [["p", "login"]],
                    "models": [{"value": "m", "display_name": "M", "group": "G"}]}"#,
            )
            .unwrap();
            crate::agent::plugins::load_for_test(id);
            let read = instance.call(cx, |p, s| p.call_call(s, "providers", &[], &caller));
            crate::agent::plugins::unload_for_test(id);
            crate::agent::plugins::forget(id);
            assert_eq!(read.expect("a call"), Ok("1 1".to_owned()));
        });
    }

    #[test]
    fn compile_reuses_disk_cache_via_memory_deserialize() {
        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                std::fs::remove_dir_all(&self.0).ok();
            }
        }

        let rt = Runtime::new().expect("the runtime starts");
        let dir = TempDir(
            std::env::temp_dir().join(format!("hal-runtime-cache-{}", uuid::Uuid::new_v4())),
        );
        std::fs::create_dir_all(&dir.0).expect("temp dir");
        let wasm_path = dir.0.join("compat_probe.wasm");
        std::fs::write(&wasm_path, include_bytes!("fixtures/compat_probe.wasm"))
            .expect("write fixture");
        let cache_dir = dir.0.join("cache");

        // Cold compile populates the cache.
        let (_, cached) = rt.compile_in(&wasm_path, &cache_dir).expect("cold compile");
        assert!(!cached, "first compile should miss cache");

        // Warm compile reads cached bytes into memory, deserializes, and runs guest code.
        let (component, cached) = rt.compile_in(&wasm_path, &cache_dir).expect("warm compile");
        assert!(cached, "second compile should hit cache");

        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let (mut instance, manifest) =
                rt.instantiate(&component, BTreeMap::new(), cx).expect("cached component links");
            assert_eq!(manifest.id, "test.compat-probe");
            instance.call_init(cx, None).expect("cached component init runs");
        });
    }

    /// The answer to `action` of `plugin`'s commit, once the storage writer
    /// gives one (60 s at most: see `kv_writer`'s own `answered`).
    fn answered(plugin: &str, action: &str) -> Option<super::super::kv_writer::Answer> {
        let deadline = Instant::now() + std::time::Duration::from_secs(60);
        loop {
            match super::super::kv_writer::answer(plugin, action) {
                Some(answer) => return Some(answer),
                None if Instant::now() > deadline => return None,
                None => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        }
    }

    #[test]
    fn commits_wait_for_adoption_and_are_refused_if_it_never_comes() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            // Adopted after `init` (as `manager::swap_in` does): what `init`
            // committed goes to the writer then, not before.
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "test.runtime.adopted".into();
            host.kv.insert("attempt".into(), "a1".into());
            host.kv_dirty = true;
            host.kv_commits.push("saved:a1".into());
            host.save_kv(false);
            assert_eq!(host.kv_commits.len(), 1, "kept until it's adopted");
            host.kv_adopted = true;
            host.save_kv(false);
            assert!(host.kv_commits.is_empty());
            assert_eq!(answered("test.runtime.adopted", "saved:a1"), Some(Ok(())));

            // Never adopted (its `init` failed): dropping it refuses them.
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "test.runtime.turned-away".into();
            host.kv_commits.push("saved".into());
            drop(host);
            let answer = super::super::kv_writer::answer("test.runtime.turned-away", "saved");
            assert!(matches!(answer, Some(Err(_))), "{answer:?}");
        });
    }

    #[test]
    fn hot_swap_carry_over_preserves_both_main_and_cache_maps() {
        use wit::hal::plugin::host::Host as _;

        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let id = "test.runtime.hot-swap-carry";
            let mut old = HostState::new(Default::default(), cx as *mut App, None);
            old.plugin_id = id.into();
            old.kv.insert("issue-ops".into(), "{\"ops\":[\"a\"]}".into());
            old.kv.insert("cache:pr:example-org/example-app#7".into(), "7\n{}".into());
            old.kv_dirty = true;

            // Tests `save_kv`'s carry fallback (simulating `manager::swap_in`
            // carrying over unsaved KV by setting `kv` and `kv_dirty = true`
            // with `kv_dirty_parts = NONE`, and clearing `old.kv_dirty = false`).
            let mut carried = HostState::new(Default::default(), cx as *mut App, None);
            carried.plugin_id = id.into();
            carried.kv = old.kv.clone();
            carried.kv_dirty = true;
            carried.kv_adopted = true;
            old.kv_dirty = false;
            assert_eq!(carried.effective_kv_dirty(), super::super::config::KvDirty::ALL);

            // A `kv_set` on one partition during `init` must preserve the other
            // carried partition in `kv_dirty_parts`.
            carried.kv_set("scopes".into(), Some("example-org/example-app".into()));
            assert_eq!(carried.effective_kv_dirty(), super::super::config::KvDirty::ALL);

            carried.save_kv(true);
            assert!(!carried.kv_dirty);
            assert_eq!(carried.kv_dirty_parts, super::super::config::KvDirty::NONE);

            let reloaded = super::super::config::load_kv(id);
            assert_eq!(reloaded.get("issue-ops").map(String::as_str), Some("{\"ops\":[\"a\"]}"));
            assert_eq!(reloaded.get("scopes").map(String::as_str), Some("example-org/example-app"));
            assert_eq!(
                reloaded.get("cache:pr:example-org/example-app#7").map(String::as_str),
                Some("7\n{}")
            );
        });
    }

    #[test]
    fn deferred_cache_write_populates_cache_when_persisted() {
        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                std::fs::remove_dir_all(&self.0).ok();
            }
        }

        let rt = Runtime::new().expect("the runtime starts");
        let dir = TempDir(
            std::env::temp_dir().join(format!("hal-runtime-deferred-{}", uuid::Uuid::new_v4())),
        );
        std::fs::create_dir_all(&dir.0).expect("temp dir");
        let wasm_path = dir.0.join("compat_probe.wasm");
        std::fs::write(&wasm_path, include_bytes!("fixtures/compat_probe.wasm"))
            .expect("write fixture");
        let cache_dir = dir.0.join("cache");

        // Cold compile returns a runnable component and defers the disk write.
        let (component, cached, pending) =
            rt.compile_in_deferred(&wasm_path, &cache_dir).expect("cold deferred compile");
        assert!(!cached);
        let pending = pending.expect("cold compile should return pending cache write");
        assert!(!cache_dir.exists(), "cache file is not written until persist() runs");

        // Component is immediately instantiable before persist() runs.
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let (mut instance, manifest) =
                rt.instantiate(&component, BTreeMap::new(), cx).expect("component links");
            assert_eq!(manifest.id, "test.compat-probe");
            instance.call_init(cx, None).expect("component init runs");
        });

        pending.persist();

        // Next compile hits the persisted cache and returns no pending write.
        let (_, cached, pending) =
            rt.compile_in_deferred(&wasm_path, &cache_dir).expect("warm deferred compile");
        assert!(cached);
        assert!(pending.is_none());
    }
}
