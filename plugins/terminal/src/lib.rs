//! Terminals, each in a pane of its own (a `terminal:<id>` reference).
//! Each is a login shell on a PTY, owned by the host (so it keeps running
//! across hot reloads and crashes) and drawn by the native `terminal` node.
//! Pane tabs, the catalog and ⌘K list and switch between them; this plugin
//! has no tab bar of its own.
//!
//! The terminal list and titles are written to session state as they change,
//! and carried over hot reloads with `save_state`. After a reload or crash
//! the plugin picks its processes back up with `host::processes()`.
//!
//! Closing the last pane that shows a terminal ends its shell (once the
//! panes have settled, see [`REAP`]). What a pane's Back can bring back
//! still counts as shown (`panes::KEPT_CHANNEL`). "Toggle terminal" hides terminals
//! without ending them: it parks them until it brings them back.

use std::collections::{BTreeMap, BTreeSet};

use hal_sdk::{
    interests::{self, Interest, Topic},
    panes::KEPT_CHANNEL,
    workspace, *,
};

mod closing;
use closing::{Kill, Pin};

const ID: &str = "hal.terminal";
/// "New terminal" in a new pane's picker and ⌘K: a pane asked to show it
/// starts a shell and shows that instead. While that can't happen yet
/// (waiting for permission, or an error), it says why.
const LAUNCHER: &str = "terminal:new";
const SETTINGS_PANEL: &str = "panel:hal.terminal/settings";
/// Timer token, then a view id: give that view the keyboard, now that the
/// terminal it draws is mounted.
const FOCUS: &str = "focus:";
/// Timer token, then a round: end the shells whose panes closed then and
/// are still gone. A short wait first, so panes that vanish only for a
/// moment (a layout reloading, the app restarting in place, a workspace
/// switch's frame) don't take their shells with them.
const REAP: &str = "reap:";
const REAP_AFTER_MS: u32 = 1500;

/// The layout, whose panes keep terminals.
const LAYOUT_PLUGIN: &str = "hal.layouts";
/// The layout's ask to park what a thread's removal let go of.
const PARK_RELEASED: &str = "park-released";
/// Its answer, once they're parked and saved.
const PARKED_RELEASED: &str = "parked-released";
/// Session-state key for the terminal list.
const STATE_KEY: &str = "tabs";
/// Settings, saved with `host::kv_*`: the shell command (empty: the login
/// shell) and the font size in px.
const SHELL_KEY: &str = "shell";
const FONT_KEY: &str = "font-size";
const SHELL_INPUT: &str = "shell";
/// What a remote view's events may not do: start or end processes, or
/// change what new terminals start.
const REMOTE_REFUSED: [&str; 8] =
    ["new-terminal", "toggle", "close-hidden", "new-here", "close", "restart", "retry", "shell"];
/// A paired computer's view of an ended terminal: that computer opens its
/// own "New terminal on <this one>" in place of it (`host::open` from a
/// computer's view opens there, in the view's context), which asks its user
/// before anything is sent back here. Nothing starts here.
const NEW_ON_COMPUTER: &str = "new-on-computer";
/// Font sizes offered in Settings; the host's default is 12.5.
const FONT_SIZES: [f32; 6] = [11., 12., 12.5, 13., 14., 16.];
const DEFAULT_FONT_SIZE: f32 = 12.5;

#[derive(Default, Clone)]
pub(crate) struct Term {
    /// The process id.
    id: String,
    /// Set by the program (OSC 0/2).
    title: Option<String>,
    cwd: String,
    /// Once the process exited: its code (`None` if killed by a signal).
    /// Not persisted; re-read from the host.
    exited: Option<Option<i32>>,
    /// The paired computer that opened it (`computer-create`), if one did.
    created_by: Option<Created>,
}
persist!(Term { id, title, cwd, created_by });

/// Who asked for a terminal from another computer, and for what: the
/// device (from its authenticated connection, never its say-so), its own
/// random id for the request (the same on every retry), and the project and
/// folder it opens in.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Created {
    device: String,
    create: String,
    project: String,
    cwd: String,
}
persist!(Created { device, create, project, cwd });

/// A computer's create about to spawn `id`, saved first: after a crash or
/// reload, the process existing says whether the spawn happened.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
struct PendingCreate {
    created: Created,
    id: String,
}
persist!(PendingCreate { created, id });

/// A computer-created terminal that ended, so a retry of its create gets
/// `ended` rather than a second shell.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Tombstone {
    device: String,
    create: String,
    /// Unix seconds.
    ended_at: u64,
}
persist!(Tombstone { device, create, ended_at });

/// The most terminals one paired computer may have created and not closed.
const CREATED_PER_DEVICE: usize = 32;
/// How many ended creates are remembered, and for how long: a computer
/// retries for 10 minutes at most, and opens at most 10 a minute.
const TOMBSTONES: usize = 1024;
/// And per device, so one device's creates never push another's out within
/// its retry window (10 a minute for 10 minutes is 100).
const TOMBSTONES_PER_DEVICE: usize = 128;
const TOMBSTONE_SECS: u64 = 60 * 60;
/// How long a computer retries a create: a tombstone younger than this is
/// never dropped, or a retry could open a second shell.
const RETRY_SECS: u64 = 10 * 60;

/// `computer-create`'s refusals, as the remote protocol words them.
const CREATE_ENDED: &str = "ended";
const CREATE_MISMATCH: &str = "mismatch";
const CREATE_FULL: &str = "full";
const CREATE_NOT_ALLOWED: &str = "not allowed";
/// No room to remember another create's outcome for its retry window.
const CREATE_BUSY: &str = "busy";

/// What a create does, decided before any spawn.
#[derive(Debug, PartialEq, Eq)]
enum CreateStep {
    /// Answer with this id: it was made already.
    Have(String),
    /// Refused with this word.
    Refuse(&'static str),
    /// Spawn this id (written ahead in `pending_creates`).
    Spawn(String),
}

/// A terminal as the catalog lists it: id, title, exit state and whether no
/// view shows it.
type Published = (String, String, Option<Option<i32>>, bool);

/// How the catalog marks a running terminal no view shows.
const NOT_OPEN: &str = "Not open anywhere";

/// A launcher view (`terminal:new`) waiting for the user to allow running
/// processes, with the checkout folder captured when it opened and its layout
/// slot once learned from `host::views()`.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
struct PendingLaunch {
    /// Live view id while the launcher is on screen (`None` while its
    /// workspace or tab is off screen).
    view: Option<u64>,
    /// Pane slot (e.g. `"pane-3"`) once learned from `host::views()`.
    slot: Option<String>,
    /// Captured working directory when this launcher opened.
    cwd: String,
}
persist!(PendingLaunch { view, slot, cwd });

/// Why spawning a process failed.
#[derive(Debug, PartialEq, Eq)]
enum SpawnError {
    /// Waiting for or declined the `"process"` capability.
    Permission,
    /// Real spawn error (already recorded in `self.error`).
    Failed,
}

/// How a resolved launcher replaces `terminal:new` with `terminal:<id>`.
#[derive(Debug, PartialEq, Eq)]
enum LaunchPlacement {
    /// Targeted replacement in a known layout slot.
    ReplaceInPane { slot: String, focus: bool },
    /// Fallback when no slot was learned yet (e.g. immediate synchronous launch).
    ShowInstead,
}

#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags (attached, declined, a pending error, settings shown), not states"
)]
struct Terminal {
    /// The terminals, oldest first (saved as `tabs`, their name from when
    /// this plugin drew them as tabs).
    tabs: Vec<Term>,
    /// The terminal interacted with or focused last (never mutated from
    /// `render` draw order).
    active: Option<String>,
    /// Most-recently-focused/created terminal ids, oldest first (last = newest).
    recent: Vec<String>,
    /// Next process number (ids are "term-<run>-<n>", see `next_id`).
    next: u64,
    /// The last spawn error, shown until dismissed.
    error: Option<String>,
    /// Per-launcher pending permission requests (each retains the cwd captured
    /// in its originating workspace and its layout slot once learned).
    pending_launches: Vec<PendingLaunch>,
    /// A pending cwd from a command (`new-terminal`, `toggle`, `call("run")`)
    /// that just opened `terminal:new` and is waiting for that launcher view
    /// to mount and claim it.
    pending_opening: Option<String>,
    /// A command (`new-terminal`, `toggle`) just opened `terminal:new` only to
    /// show `self.error`: the next mounting launcher view should display the
    /// error rather than attempting to spawn again.
    pending_error_opening: bool,
    /// The user declined to let this plugin run processes.
    declined: bool,
    /// Processes closed while still running, forgotten once they exit.
    closing: Vec<String>,
    /// Terminals some pane has shown, on screen or off (another workspace,
    /// a tab behind another, another device). One no pane shows any more
    /// is ended, unless it's parked.
    seen: Vec<String>,
    /// Terminals "Toggle terminal" hid, kept running until this Mac shows
    /// them again. (Terminals a paired computer showed park by their pins
    /// instead, [`Terminal::protected`].)
    parked: Vec<String>,
    /// This host run's id part (see [`Self::next_id`]): kept in the session,
    /// which a hot reload and a restart in place keep and a cold start
    /// doesn't.
    boot: String,
    /// Computer creates written ahead of their spawn.
    pending_creates: Vec<PendingCreate>,
    /// Computer-created terminals that ended (see [`Tombstone`]).
    tombstones: Vec<Tombstone>,
    /// Stage 1's terminals a paired computer's desktop view drew: read
    /// from an older session once, and turned into migrated pins
    /// ([`closing::MIGRATED`]).
    computer_seen: Vec<String>,
    /// Computers that showed a terminal ([`closing::Pin`]): it parks rather
    /// than ends when nothing shows it.
    pins: Vec<Pin>,
    /// Terminals a close kept running: parked whenever nothing shows them,
    /// until they end.
    retained: Vec<String>,
    /// Kills a close decided, until their process is seen to end.
    kills: Vec<Kill>,
    /// Seen terminals no pane shows now, with the [`REAP`] round that ends
    /// them if they're still gone when it fires. Not saved.
    missing: BTreeMap<String, u64>,
    /// What this computer's window showed at the last look (on screen or
    /// off), and the terminals that left it since, with the [`REAP`] round
    /// that settles them. Not saved.
    here_before: Vec<String>,
    left_here: BTreeMap<String, u64>,
    /// Running terminals no view shows (here or on another device), as the
    /// catalog marks them. Not saved.
    unshown: Vec<String>,
    /// The last [`REAP`] round.
    reap_round: u64,
    attached: bool,
    /// What we last put in the catalog (exit state as in `Term::exited`). `None` until
    /// the first publish, which must happen even with no terminals: the catalog always
    /// has the launcher.
    published: Option<Vec<Published>>,
    /// Views showing the launcher, and the terminal each started ("" when it
    /// failed with a non-permission error).
    launched: BTreeMap<u64, String>,
    /// Settings (see [`SHELL_KEY`]).
    shell: String,
    font_size: f32,
    /// Whether Settings → Terminal was on screen at the last `views-changed`.
    settings_open: bool,
    /// A terminal the user just started, to get the keyboard once a pane
    /// draws it.
    focus_next: Option<String>,
    /// Views another device mounted (`mounted_elsewhere`), cached per view id
    /// and pruned on `ViewsChanged`/`PhoneViewsChanged` so desktop renders
    /// don't call `host::phone_views()` on every frame.
    elsewhere: BTreeMap<u64, bool>,
    /// Live non-launcher terminal views whose per-view subscription has been
    /// narrowed (dropping `Topic::Threads` and `Topic::Views`).
    narrowed_views: BTreeSet<u64>,
}
persist!(Terminal {
    tabs,
    active,
    recent,
    next,
    closing,
    seen,
    parked,
    computer_seen,
    pins,
    retained,
    kills,
    boot,
    pending_creates,
    tombstones,
    pending_launches,
    pending_opening
});

/// `command` without a leading `/usr/bin/env`: the providers start their
/// CLIs by name (Windows has no `env`), and older builds went through it.
fn without_env(command: &[String]) -> &[String] {
    match command.split_first() {
        Some((env, rest)) if env == "/usr/bin/env" => rest,
        _ => command,
    }
}

fn codex_login_args(args: &[String]) -> bool {
    let Some((title, command)) = args.split_first() else { return false };
    title == "Codex login"
        && match without_env(command) {
            [codex, login] => codex == "codex" && login == "login",
            [codex, login, device] => {
                codex == "codex" && login == "login" && device == "--device-auth"
            }
            _ => false,
        }
}

/// `hal.claude`'s Reset: Claude Code's own `/limit-reset` screen, which asks
/// before it spends a grant, in the default config folder or an absolute one
/// (set through `/usr/bin/env`).
fn claude_limit_reset_args(args: &[String]) -> bool {
    let Some((title, command)) = args.split_first() else { return false };
    let folder = |assign: &str| {
        assign
            .strip_prefix("CLAUDE_CONFIG_DIR=")
            .is_some_and(|dir| dir.starts_with('/') && !dir.chars().any(char::is_control))
    };
    let reset = |claude: &str, reset: &str| claude == "claude" && reset == "/limit-reset";
    title == "Claude limit reset"
        && match command {
            [claude, r] => reset(claude, r),
            [env, rest @ ..] if env == "/usr/bin/env" => match rest {
                [claude, r] => reset(claude, r),
                [unset, var, claude, r] => {
                    unset == "-u" && var == "CLAUDE_CONFIG_DIR" && reset(claude, r)
                }
                [assign, claude, r] => folder(assign) && reset(claude, r),
                _ => false,
            },
            _ => false,
        }
}

impl Plugin for Terminal {
    fn manifest(&self) -> Manifest {
        let mut manifest = manifest(ID, "Terminal")
            .description("Terminals in panes, in the folder of the thread you're in")
            .panel("single", "Terminal")
            .settings("settings", "Terminal", "terminal")
            .setting("shell", "Shell", "zsh bash fish login command program")
            .setting("font-size", "Terminal font size", "text size")
            .viewer(Ref::TERMINAL, "single")
            .command("new-terminal", "New terminal", Some("ctrl-~"))
            .command("toggle", "Toggle terminal", Some("ctrl-`"))
            .command("close-hidden", "Close hidden terminals", None)
            .build();
        manifest.capabilities = vec!["process".into()];
        manifest
    }

    fn init(&mut self, previous: Option<String>) {
        // Remote views going (`PhoneViewsChanged`) prune their launchers.
        hal_sdk::panes::hear_remote_views();
        if let Some(saved) = util::restore::<Terminal>(previous) {
            *self = saved;
        }
        self.shell = host::kv_get(SHELL_KEY).unwrap_or_default();
        self.font_size =
            host::kv_get(FONT_KEY).and_then(|s| s.parse().ok()).unwrap_or(DEFAULT_FONT_SIZE);
        // Our processes' output, titles and exits come whatever we list.
        interests::subscribe(&[
            // Panes opened and closed (`ViewsChanged`): launchers gone,
            // Settings → Terminal shown.
            Interest::all(Topic::Views),
            // The user letting us run programs (`PluginsChanged`).
            Interest::all(Topic::Plugins),
            // The active thread's folder, which a shell started from render
            // opens in. Only taken then, but listed so a debug build's check
            // of what render reads stays quiet; threads change rarely.
            Interest::all(Topic::Threads),
            // What pane history keeps (Back): those shells stay.
            Interest::channels([KEPT_CHANNEL]),
        ]);
    }

    fn save_state(&self) -> Option<String> {
        Some(self.session())
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        self.attach();
        if view.surface == "settings" {
            return self.settings(highlighted_setting(view).as_deref());
        }
        let id = Ref::of(view)
            .and_then(|r| r.id_of(Ref::TERMINAL).map(str::to_owned))
            .unwrap_or_default();
        let remote = *self
            .elsewhere
            .entry(view.id)
            .or_insert_with(|| hal_sdk::remote::mounted_elsewhere(view));
        let launcher = id == "new";
        // A phone's view of the launcher: no shell here that it can't type
        // into (a paired computer never mounts it: it opens a terminal with
        // `computer-create`).
        if launcher && remote {
            return div()
                .size_full()
                .flex_col()
                .items_center()
                .justify_center()
                .p(16.)
                .text_sm()
                .text_color("text-muted")
                .child(
                    "Open a terminal on that computer: here its terminals can only be watched.",
                );
        }
        let id = if launcher { self.launch(view.id) } else { id };
        // A live non-launcher view reads no `Threads` or `Views` topics once
        // `elsewhere` is cached, so narrow its render subscription.
        if !launcher && self.narrowed_views.insert(view.id) {
            interests::subscribe_view(view.id, &terminal_view_interests());
        }
        self.take_focus(view.id, &id);
        // The pane picker and ⌘K are a computer's, not a phone's.
        let hint = remote && view.form_factor == FormFactor::Desktop;
        self.single(view.id, &id, remote, hint)
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        self.handle_event(view, event);
        self.publish();
    }

    fn on_host_event(&mut self, event: HostEvent) {
        self.host_event(event);
        self.publish();
    }

    fn call(&mut self, method: &str, args: Vec<String>, caller: &Caller) -> Result<String, String> {
        if method == "computer-create" {
            let [device, create, cwd, project] = args.as_slice() else {
                return Err("Expected device, create id, folder and project.".into());
            };
            self.attach();
            let created = Created {
                device: device.clone(),
                create: create.clone(),
                project: project.clone(),
                cwd: cwd.clone(),
            };
            return self.computer_create(created);
        }
        if method == PARK_RELEASED {
            // The layout's alone: another plugin's or a thread's would let
            // it keep any shell from its reaper.
            if caller.plugin.as_deref() != Some(LAYOUT_PLUGIN) || caller.thread.is_some() {
                return Err("park-released is the layout's own method.".into());
            }
            self.attach();
            let acknowledged = self.park_released(&args, &Shown::read().here);
            self.save_session();
            // Once the layout hears this, its kept list lets go of them.
            // The rest stays released, and the layout asks again.
            if !acknowledged.is_empty() {
                host::call_plugin(LAYOUT_PLUGIN, PARKED_RELEASED, &acknowledged);
            }
            return Ok(acknowledged.join(" "));
        }
        if [closing::PIN, closing::CLOSE, closing::DEVICES, closing::LOCAL_CLOSED].contains(&method)
        {
            return self.call_closing(method, &args);
        }
        if method != "run" {
            return Err(format!("Unknown method {method}"));
        }
        // Only built-in login flows may launch a specific command; threads and
        // `hal`-driven UI actions cannot bypass Bash permission rules via Terminal.
        if caller.thread.is_some()
            || !(caller.plugin.as_deref() == Some("hal.antigravity")
                || (caller.plugin.as_deref() == Some("hal.codex") && codex_login_args(&args))
                || (caller.plugin.as_deref() == Some("hal.claude")
                    && claude_limit_reset_args(&args)))
            || host::refuse_hal_input("run a command in a terminal")
        {
            return Err(
                "Only interactive provider sign-in and Claude's limit reset may run commands in \
                 Terminal."
                    .into(),
            );
        }
        let Some((title, cmd)) = args.split_first() else {
            return Err("Expected title and command.".into());
        };
        if cmd.is_empty() {
            return Err("Expected a command to run.".into());
        }
        self.attach();
        let cwd = default_cwd();
        let id = match self.spawn_command(&cwd, cmd.to_vec()) {
            Ok(id) => id,
            Err(SpawnError::Permission) => {
                self.pending_opening = Some(cwd);
                self.save_session();
                // A pane that asks for permission, then starts a shell.
                host::open(LAUNCHER, Placement::Beside);
                return Err(self
                    .error
                    .clone()
                    .unwrap_or_else(|| "Couldn't open a terminal.".into()));
            }
            Err(SpawnError::Failed) => {
                return Err(self
                    .error
                    .clone()
                    .unwrap_or_else(|| "Couldn't open a terminal.".into()));
            }
        };
        let title = (!title.trim().is_empty()).then(|| title.clone());
        self.tabs.push(Term { id: id.clone(), title, cwd, exited: None, created_by: None });
        self.note_active(&id);
        self.focus_next = Some(id.clone());
        self.save_session();
        self.publish();
        host::open(&Ref::terminal(id.clone()).as_string(), Placement::Beside);
        Ok(id)
    }
}

impl Terminal {
    /// Record `id` as the most recently focused/used terminal (never called
    /// from `render` draw order).
    fn note_active(&mut self, id: &str) {
        if !self.tabs.iter().any(|t| t.id == id) {
            return;
        }
        self.active = Some(id.to_owned());
        self.recent.retain(|r| r != id);
        self.recent.push(id.to_owned());
    }

    /// Pick a live (`exited.is_none()`) terminal whose launch `cwd` matches
    /// `target_cwd` exactly (never reusing a sibling worktree or an exited
    /// terminal), preferring `self.active`, then most recently focused/created.
    fn pick_toggle_target(&self, target_cwd: &str) -> Option<String> {
        let matches_live = |id: &str| {
            self.tabs
                .iter()
                .find(|t| t.id == id)
                .is_some_and(|t| t.exited.is_none() && same_cwd(&t.cwd, target_cwd))
        };
        if let Some(active) = self.active.as_deref()
            && matches_live(active)
        {
            return Some(active.to_owned());
        }
        if let Some(recent) = self.recent.iter().rev().find(|id| matches_live(id)) {
            return Some(recent.clone());
        }
        self.tabs
            .iter()
            .rev()
            .find(|t| t.exited.is_none() && same_cwd(&t.cwd, target_cwd))
            .map(|t| t.id.clone())
    }

    /// Whether `view` currently has a pending permission request.
    fn is_pending_view(&self, view: u64) -> bool {
        self.pending_launches.iter().any(|p| p.view == Some(view))
    }

    /// Reconcile per-launcher pending state against the live `views` and
    /// `offscreen` references: learn layout slots for mounted launchers,
    /// rebind returning slots to their new view ids (keeping the earlier
    /// slot's captured `cwd` if an interim view entry raced with it), and drop
    /// dead entries.
    fn sync_pending_views(&mut self, views: &[ViewEntry], offscreen: &[String]) {
        let launchers: Vec<&ViewEntry> = views
            .iter()
            .filter(|v| v.plugin == ID && v.surface == "single" && v.reference == LAUNCHER)
            .collect();
        // First pass: clear dead view ids and note which slots already exist
        // so a newly learned slot never duplicates an existing offscreen slot.
        let mut known_slots: Vec<String> =
            self.pending_launches.iter().filter_map(|e| e.slot.clone()).collect();
        let mut drop_indices = Vec::new();
        for (ix, entry) in self.pending_launches.iter_mut().enumerate() {
            if let Some(vid) = entry.view {
                if let Some(v) = launchers.iter().find(|v| v.id == vid) {
                    if !v.slot.is_empty() && entry.slot.is_none() {
                        if known_slots.iter().any(|s| s == &v.slot) {
                            // An earlier offscreen entry already owns this slot
                            // with its original captured cwd; drop the interim.
                            drop_indices.push(ix);
                            continue;
                        }
                        entry.slot = Some(v.slot.clone());
                        known_slots.push(v.slot.clone());
                    }
                } else {
                    entry.view = None;
                }
            }
        }
        for ix in drop_indices.into_iter().rev() {
            self.pending_launches.remove(ix);
        }
        // Second pass: rebind offscreen slots whose panes returned on screen.
        for entry in &mut self.pending_launches {
            if entry.view.is_none()
                && let Some(slot) = entry.slot.as_deref()
                && let Some(v) = launchers.iter().find(|v| v.slot == slot)
            {
                entry.view = Some(v.id);
            }
        }
        let has_offscreen_launcher = offscreen.iter().any(|r| r == LAUNCHER);
        self.pending_launches.retain(|entry| {
            entry.view.is_some() || (entry.slot.is_some() && has_offscreen_launcher)
        });
    }

    fn handle_event(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        self.attach();
        if let Some(v) = view
            && v.surface == "single"
            && let Some(id) = Ref::of(v).and_then(|r| r.id_of(Ref::TERMINAL).map(str::to_owned))
            && id != "new"
        {
            self.note_active(&id);
        }
        // A paired computer's (or a phone's) view never starts or ends
        // processes here: the host opens terminals for computers itself
        // (`computer-create`), counted and deduplicated. The host refuses
        // these too; this holds for any action id a view kept from before.
        let remote = view.is_some_and(hal_sdk::remote::mounted_elsewhere);
        if remote {
            let name = match &event {
                UiEvent::Action(a) | UiEvent::Command(a) => {
                    Some(a.split_once(':').map_or(a.as_str(), |(n, _)| n))
                }
                UiEvent::InputChanged(state) | UiEvent::InputSubmit(state)
                    if state.id == SHELL_INPUT =>
                {
                    Some("shell")
                }
                _ => None,
            };
            if name.is_some_and(|n| REMOTE_REFUSED.contains(&n)) {
                return;
            }
        }
        let action = match event {
            UiEvent::Action(a) | UiEvent::Command(a) => a,
            UiEvent::InputChanged(state) if state.id == SHELL_INPUT => {
                let shell = state.text.trim();
                // Putting the field back below changes it again.
                if shell == self.shell {
                    return;
                }
                // What new terminals start runs as the user, whatever a
                // thread's Bash rules say: a thread can't pick it by
                // driving this field.
                if host::refuse_hal_input("change the shell new terminals start") {
                    host::set_input_text(SHELL_INPUT, &self.shell);
                    return;
                }
                shell.clone_into(&mut self.shell);
                host::kv_set(
                    SHELL_KEY,
                    Some(&self.shell).filter(|s| !s.is_empty()).map(String::as_str),
                );
                return;
            }
            UiEvent::Timer(token) if token.starts_with(REAP) => {
                if let Some(round) = token.strip_prefix(REAP).and_then(|r| r.parse().ok()) {
                    self.reap(round);
                }
                return;
            }
            // A new terminal is drawn now: give it the keyboard.
            UiEvent::Timer(token) => {
                if let Some(view) = token.strip_prefix(FOCUS).and_then(|v| v.parse().ok()) {
                    host::focus_view(view);
                }
                return;
            }
            _ => return,
        };
        let (name, arg) = action.split_once(':').unwrap_or((action.as_str(), ""));
        match name {
            "font-size" => {
                if let Ok(size) = arg.parse::<f32>() {
                    self.font_size = size;
                    host::kv_set(FONT_KEY, Some(&size.to_string()));
                }
            }
            // A new shell in a pane of its own: in a workspace tagged with a
            // paired computer's project, that computer's launcher, which asks
            // the user before opening one there.
            "new-terminal" => match remote_tag() {
                Some(tag) => {
                    let entries = host::computer_entries(&tag).unwrap_or_default();
                    // Beside, with the keyboard, as a local new terminal
                    // takes it: its pane hands it on to the terminal once
                    // that opens. A plain `host::open` leaves it where it is.
                    if let Some(launcher) = hal_sdk::remote::terminal_launcher(&tag, &entries) {
                        let args = [launcher, "--beside".into(), "--focus".into()];
                        host::call_plugin("hal.layouts", "open-at", &args);
                    }
                }
                // About another computer, but not one this workspace is
                // tagged with (an untagged workspace on its thread, or a
                // forgotten computer's tag): no key opens one here. This
                // Mac's "Terminal", picked, still does.
                None if about_another_computer() => {}
                None => self.new_terminal(),
            },
            // Hide the terminal panes on screen, or bring back a live terminal
            // for this exact checkout (starting a new one if none matches).
            "toggle" => match remote_tag() {
                // In a workspace tagged with a paired computer's project, the
                // layout toggles the shell that workspace created there, in the
                // workspace holding the view the key went to (none: nothing).
                Some(tag) => {
                    if let Some(slot) = layout_slot(host::focused_view(), &host::views()) {
                        host::call_plugin("hal.layouts", "toggle-workspace-shell", &[slot, tag]);
                    }
                }
                None => self.toggle_here(),
            },
            // Shown on a paired computer: its own launcher, there.
            NEW_ON_COMPUTER => {
                if view.is_some_and(|v| {
                    hal_sdk::remote::mounted_elsewhere(v) && v.form_factor == FormFactor::Desktop
                }) {
                    host::open("terminal:new", Placement::Replace);
                }
            }
            // A pane whose terminal was closed (or never started): a new
            // one, in that pane.
            "new-here" => {
                let cwd = default_cwd();
                match self.open_term(cwd.clone(), true) {
                    Ok(id) => {
                        self.focus_next = Some(id.clone());
                        host::open(&Ref::terminal(id).as_string(), Placement::Replace);
                    }
                    Err(SpawnError::Permission) => {
                        if let Some(v) = view.filter(|v| v.reference == LAUNCHER) {
                            let slot = slot_of_view(v.id, &host::views());
                            self.launched.remove(&v.id);
                            self.pending_launches.retain(|p| {
                                p.view != Some(v.id) && (slot.is_none() || p.slot != slot)
                            });
                            self.pending_launches.push(PendingLaunch {
                                view: Some(v.id),
                                slot,
                                cwd,
                            });
                            self.save_session();
                        } else {
                            self.pending_opening = Some(cwd);
                            self.save_session();
                            host::open(LAUNCHER, Placement::Replace);
                        }
                    }
                    Err(SpawnError::Failed) => {}
                }
            }
            "close" => self.close(arg),
            "close-hidden" => {
                for id in self.hidden(&Shown::read()) {
                    self.close(&id);
                }
            }
            "restart" => self.restart(arg),
            "dismiss-error" => self.error = None,
            "retry" => self.start_pending(),
            "cancel-pending" => {
                if let Some(v) = view {
                    let slot = slot_of_view(v.id, &host::views());
                    self.pending_launches
                        .retain(|p| p.view != Some(v.id) && (slot.is_none() || p.slot != slot));
                    // Keep this launcher from immediately re-attempting on the next render.
                    self.launched.insert(v.id, String::new());
                } else {
                    self.pending_launches.clear();
                }
                if self.pending_launches.is_empty() {
                    self.pending_opening = None;
                    self.declined = false;
                }
                self.save_session();
            }
            _ => {}
        }
    }

    fn host_event(&mut self, event: HostEvent) {
        self.attach();
        match event {
            HostEvent::FocusChanged(Some(view_id)) => {
                if !self.tabs.is_empty() {
                    let views = host::views();
                    if let Some(id) = terminal_id_of_view(view_id, &views) {
                        self.note_active(&id);
                    }
                }
            }
            HostEvent::ChannelChanged(name) if name == KEPT_CHANNEL => self.track_shown(),
            HostEvent::PhoneViewsChanged => {
                let views = host::views();
                let phone_views = host::phone_views();
                self.prune_view_caches(&views, &phone_views);
                self.forget_launched_with(&views, &phone_views);
                self.track_shown_with(&views, &phone_views);
            }
            HostEvent::ViewsChanged => {
                let views = host::views();
                let phone_views = host::phone_views();
                self.prune_view_caches(&views, &phone_views);
                self.track_shown_with(&views, &phone_views);
                // If a command opened LAUNCHER only to display an error and
                // revealed an existing launcher instead of mounting a new one,
                // don't leave this flag stuck for the next brand-new launcher.
                self.pending_error_opening = false;
                self.forget_launched_with(&views, &phone_views);
                if !self.pending_launches.is_empty() {
                    let offscreen = host::offscreen();
                    self.sync_pending_views(&views, &offscreen);
                    // An offscreen launcher whose permission was granted while
                    // hidden just returned on screen: resolve it now in its
                    // captured cwd.
                    if self.pending_launches.iter().any(|p| p.view.is_some())
                        && host::capability("process") == CapabilityState::Allowed
                    {
                        self.start_pending();
                    }
                }
                // Settings → Terminal just appeared: its shell field starts
                // with what's saved (inputs have no initial text).
                let settings_open = views.iter().any(|v| v.reference == SETTINGS_PANEL);
                if settings_open && !self.settings_open {
                    host::set_input_text(SHELL_INPUT, &self.shell);
                }
                self.settings_open = settings_open;
            }
            HostEvent::ProcessExited((id, code)) => {
                if self.tabs.iter().any(|t| t.id == id) {
                    if self.exited(&id, code, &Shown::read()) {
                        self.close(&id);
                    } else {
                        // No longer protected: gone from every view, it
                        // goes as an exited terminal does.
                        self.track_shown();
                    }
                } else {
                    // A closed terminal's process finally exited: a kill a
                    // close decided is done.
                    host::process_forget(&id);
                    self.closing.retain(|c| c != &id);
                    self.end_kill(&id, host::now());
                    self.save_session();
                }
            }
            // Sent (among other times) when the user answers the permission
            // question or runs `hal grant`.
            HostEvent::PluginsChanged => {
                if !self.pending_launches.is_empty() || self.pending_opening.is_some() {
                    match host::capability("process") {
                        CapabilityState::Allowed => self.start_pending(),
                        CapabilityState::Declined => self.declined = true,
                        CapabilityState::Waiting | CapabilityState::Unasked => {}
                        CapabilityState::Unavailable => {
                            self.pending_launches.clear();
                            self.pending_opening = None;
                            self.declined = false;
                            self.error = Some("Terminal isn't allowed to run programs.".into());
                            self.save_session();
                        }
                    }
                }
            }
            HostEvent::ProcessTitle((id, title)) => {
                if self.set_process_title(&id, title) {
                    self.save_session();
                }
            }
            _ => {}
        }
    }

    /// Put each terminal in the catalog, so a pane can show it. Only when
    /// they changed (never from `render`: publishing re-renders).
    fn publish(&mut self) {
        let now: Vec<Published> = self
            .tabs
            .iter()
            .map(|t| {
                let title = match self.number(t) {
                    Some(n) => format!("{} {n}", term_title(t)),
                    None => term_title(t),
                };
                (t.id.clone(), title, t.exited, self.unshown.contains(&t.id))
            })
            .collect();
        if self.published.as_ref() == Some(&now) {
            return;
        }
        let launcher = CatalogEntry {
            reference: LAUNCHER.into(),
            title: "New terminal".into(),
            icon: Some("terminal".into()),
            detail: Some("Terminal".into()),
            ..Default::default()
        };
        let entries: Vec<CatalogEntry> = std::iter::once(launcher)
            .chain(now.iter().zip(&self.tabs).map(|((id, title, exited, unshown), term)| {
                // Running and shown nowhere: parked.
                let parked = exited.is_none() && *unshown;
                CatalogEntry {
                    reference: Ref::terminal(id.clone()).as_string(),
                    title: title.clone(),
                    icon: Some("terminal".into()),
                    detail: Some(term.cwd.clone()),
                    busy: exited.is_none(),
                    status: match exited {
                        Some(code) => Some(exit_status(*code)),
                        None if parked => {
                            Some(EntryStatus { kind: StatusKind::Info, label: NOT_OPEN.into() })
                        }
                        None => None,
                    },
                    keywords: if parked { vec!["parked".into()] } else { Vec::new() },
                    resolves_in_place: false,
                }
            }))
            .collect();
        host::publish_catalog(&entries);
        self.published = Some(now);
    }

    /// ctrl-` here: hide the terminal panes on screen, or bring back a live
    /// terminal for this exact checkout (starting a new one if none
    /// matches).
    fn toggle_here(&mut self) {
        let shown: Vec<String> = host::views()
            .into_iter()
            .filter(|v| v.plugin == ID && v.surface == "single")
            .map(|v| v.reference)
            .collect();
        if !shown.is_empty() {
            for reference in shown {
                if let Some(id) =
                    Ref::parse(&reference).and_then(|r| r.id_of(Ref::TERMINAL).map(str::to_owned))
                    && id != "new"
                    && !self.parked.contains(&id)
                {
                    self.parked.push(id);
                }
                host::close(&reference);
            }
            self.save_session();
        } else if !about_another_computer() {
            let cwd = default_cwd();
            if let Some(id) = self.pick_toggle_target(&cwd) {
                self.note_active(&id);
                self.focus_next = Some(id.clone());
                host::open(&Ref::terminal(id).as_string(), Placement::Beside);
            } else {
                self.new_terminal_in(cwd);
            }
        }
    }

    /// "New terminal" (ctrl-~): a shell in a new pane beside. If it can't
    /// start yet, the launcher opens there instead and says why.
    fn new_terminal(&mut self) {
        self.new_terminal_in(default_cwd());
    }

    /// Start a new shell in `cwd`, opening it beside or falling back to the
    /// launcher pane if permission or spawn failed.
    fn new_terminal_in(&mut self, cwd: String) {
        match self.open_term(cwd.clone(), true) {
            Ok(id) => {
                self.focus_next = Some(id.clone());
                host::open(&Ref::terminal(id).as_string(), Placement::Beside);
            }
            Err(SpawnError::Permission) => {
                self.pending_opening = Some(cwd);
                self.save_session();
                host::open(LAUNCHER, Placement::Beside);
            }
            Err(SpawnError::Failed) => {
                self.pending_error_opening = true;
                host::open(LAUNCHER, Placement::Beside);
            }
        }
    }

    /// The launcher (`terminal:new`, "New terminal") in view `view`: a new
    /// shell, which the pane then shows instead (once per view). Returns its
    /// id; "" if it couldn't start, and the pane says why. While a launcher
    /// waits for permission or shows an error, it doesn't try again.
    /// Update a terminal's window title if it changed; returns `true` when
    /// `save_session()` is needed.
    fn set_process_title(&mut self, id: &str, title: String) -> bool {
        let Some(term) = self.tabs.iter_mut().find(|t| t.id == id) else {
            return false;
        };
        let next = (!title.trim().is_empty()).then_some(title);
        if term.title == next {
            return false;
        }
        term.title = next;
        true
    }

    /// Prune per-view caches (`elsewhere`, `narrowed_views`) against the
    /// already-fetched desktop and remote view snapshots.
    fn prune_view_caches(&mut self, views: &[ViewEntry], phone_views: &[ViewEntry]) {
        if self.elsewhere.is_empty() && self.narrowed_views.is_empty() {
            return;
        }
        let alive =
            |id: &u64| views.iter().any(|v| v.id == *id) || phone_views.iter().any(|v| v.id == *id);
        self.elsewhere.retain(|id, _| alive(id));
        self.narrowed_views.retain(alive);
    }

    /// Forget the launchers no view shows any more, using already-fetched
    /// desktop and remote view snapshots.
    fn forget_launched_with(&mut self, views: &[ViewEntry], phone_views: &[ViewEntry]) {
        if !self.launched.is_empty() {
            self.launched.retain(|view, _| {
                views.iter().any(|v| v.id == *view) || phone_views.iter().any(|v| v.id == *view)
            });
        }
    }

    fn launch(&mut self, view: u64) -> String {
        if let Some(id) = self.launched.get(&view) {
            return id.clone();
        }
        if self.is_pending_view(view) {
            return String::new();
        }
        let views = host::views();
        let focused = host::focused_view();
        let (id, save) = self.launch_with(
            view,
            &views,
            focused,
            default_cwd,
            || host::capability("process"),
            Self::spawn,
            apply_launch_placement,
        );
        if save {
            self.save_session();
        }
        id
    }

    /// Core of [`Self::launch`], parameterized on host queries for unit tests.
    /// Returns `(terminal_id_or_empty, should_save_session)`.
    #[expect(
        clippy::too_many_arguments,
        reason = "host queries passed in, so tests can stand them in"
    )]
    fn launch_with(
        &mut self,
        view: u64,
        views: &[ViewEntry],
        focused_view: Option<u64>,
        cwd_fn: impl FnOnce() -> String,
        mut cap_fn: impl FnMut() -> CapabilityState,
        mut spawn_fn: impl FnMut(&mut Self, &str) -> Result<String, SpawnError>,
        mut on_placed: impl FnMut(LaunchPlacement, &str),
    ) -> (String, bool) {
        if let Some(id) = self.launched.get(&view) {
            return (id.clone(), false);
        }
        if self.is_pending_view(view) {
            return (String::new(), false);
        }
        let slot = slot_of_view(view, views);
        // Returning launcher whose slot already holds a pending captured cwd:
        // keep waiting if permission is still Waiting/Declined, or spawn in its
        // captured cwd now if permission was granted while offscreen.
        if let Some(s) = slot.as_deref()
            && let Some(ix) =
                self.pending_launches.iter().position(|p| p.slot.as_deref() == Some(s))
        {
            if matches!(cap_fn(), CapabilityState::Waiting | CapabilityState::Declined) {
                self.pending_launches[ix].view = Some(view);
                return (String::new(), false);
            }
            let entry = self.pending_launches.remove(ix);
            return match spawn_fn(self, &entry.cwd) {
                Ok(id) => {
                    let is_focused = focused_view == Some(view);
                    self.tabs.push(Term {
                        id: id.clone(),
                        title: None,
                        cwd: entry.cwd,
                        exited: None,
                        created_by: None,
                    });
                    if is_focused {
                        self.note_active(&id);
                        self.focus_next = Some(id.clone());
                    }
                    self.launched.insert(view, id.clone());
                    on_placed(plan_launch_placement(Some(s), is_focused), &id);
                    (id, true)
                }
                Err(SpawnError::Permission) => {
                    self.pending_launches.push(PendingLaunch {
                        view: Some(view),
                        slot: entry.slot,
                        cwd: entry.cwd,
                    });
                    (String::new(), true)
                }
                Err(SpawnError::Failed) => {
                    self.launched.insert(view, String::new());
                    (String::new(), true)
                }
            };
        }
        if let Some(cwd) = self.pending_opening.take() {
            self.pending_launches.push(PendingLaunch { view: Some(view), slot, cwd });
            return (String::new(), true);
        }
        if std::mem::take(&mut self.pending_error_opening) {
            self.launched.insert(view, String::new());
            return (String::new(), false);
        }
        // If an offscreen slot is waiting to rebind and this brand-new view
        // isn't in `views` yet, wait one frame for `ViewsChanged` to reveal its
        // slot so a returning launcher keeps its captured cwd.
        if slot.is_none()
            && !views.iter().any(|v| v.id == view)
            && self.pending_launches.iter().any(|p| p.view.is_none() && p.slot.is_some())
        {
            return (String::new(), false);
        }
        let cwd = cwd_fn();
        if !self.pending_launches.is_empty()
            && matches!(cap_fn(), CapabilityState::Waiting | CapabilityState::Declined)
        {
            self.pending_launches.push(PendingLaunch { view: Some(view), slot, cwd });
            return (String::new(), true);
        }
        match spawn_fn(self, &cwd) {
            Ok(id) => {
                self.tabs.push(Term {
                    id: id.clone(),
                    title: None,
                    cwd,
                    exited: None,
                    created_by: None,
                });
                self.note_active(&id);
                self.launched.insert(view, id.clone());
                self.focus_next = Some(id.clone());
                on_placed(plan_launch_placement(slot.as_deref(), true), &id);
                (id, true)
            }
            Err(SpawnError::Permission) => {
                self.pending_launches.push(PendingLaunch { view: Some(view), slot, cwd });
                (String::new(), true)
            }
            Err(SpawnError::Failed) => {
                self.launched.insert(view, String::new());
                (String::new(), false)
            }
        }
    }

    /// Start currently mounted launchers that waited for permission, each in
    /// its own captured checkout and targeted pane slot, without stealing
    /// focus. Offscreen entries stay pending and spawn lazily when their
    /// workspace returns (avoiding orphan shells for closed panes).
    fn start_pending(&mut self) {
        let views = host::views();
        let offscreen = host::offscreen();
        let focused = host::focused_view();
        self.resolve_pending_with(
            &views,
            &offscreen,
            focused,
            Self::spawn,
            apply_launch_placement,
            |id| host::open(&Ref::terminal(id).as_string(), Placement::Beside),
        );
        self.save_session();
    }

    /// Core of [`Self::start_pending`], parameterized on host interactions for
    /// unit tests.
    fn resolve_pending_with(
        &mut self,
        views: &[ViewEntry],
        offscreen: &[String],
        focused_view: Option<u64>,
        mut spawn_fn: impl FnMut(&mut Self, &str) -> Result<String, SpawnError>,
        mut on_placed: impl FnMut(LaunchPlacement, &str),
        mut on_open_beside: impl FnMut(&str),
    ) {
        self.sync_pending_views(views, offscreen);
        let entries = std::mem::take(&mut self.pending_launches);
        let mut remaining = Vec::new();
        for entry in entries {
            // Only spawn launchers currently mounted on screen: offscreen
            // entries stay pending and spawn when their pane mounts again (so
            // a closed pane can never leak an orphan shell when another
            // workspace still has an offscreen launcher).
            let Some(vid) = entry.view else {
                remaining.push(entry);
                continue;
            };
            let is_focused = Some(vid) == focused_view;
            let placement = plan_launch_placement(entry.slot.as_deref(), is_focused);
            match spawn_fn(self, &entry.cwd) {
                Ok(id) => {
                    self.tabs.push(Term {
                        id: id.clone(),
                        title: None,
                        cwd: entry.cwd,
                        exited: None,
                        created_by: None,
                    });
                    if is_focused {
                        self.note_active(&id);
                        self.focus_next = Some(id.clone());
                    }
                    self.launched.insert(vid, id.clone());
                    on_placed(placement, &id);
                }
                Err(SpawnError::Permission) => remaining.push(entry),
                Err(SpawnError::Failed) => {
                    self.launched.insert(vid, String::new());
                }
            }
        }
        self.pending_launches = remaining;

        if let Some(cwd) = self.pending_opening.take() {
            match spawn_fn(self, &cwd) {
                Ok(id) => {
                    self.tabs.push(Term {
                        id: id.clone(),
                        title: None,
                        cwd,
                        exited: None,
                        created_by: None,
                    });
                    self.note_active(&id);
                    self.focus_next = Some(id.clone());
                    on_open_beside(&id);
                }
                Err(SpawnError::Permission) => {
                    self.pending_opening = Some(cwd);
                }
                Err(SpawnError::Failed) => {}
            }
        }
    }

    /// One terminal (a `terminal:` reference), in a pane of its own. `id` is
    /// "" for a launcher that couldn't start one.
    /// `remote`: another computer's view, which starts and ends nothing
    /// here: no New terminal or Restart buttons.
    fn single(&self, view: u64, id: &str, remote: bool, hint: bool) -> El {
        let waiting =
            id.is_empty() && (self.is_pending_view(view) || self.pending_opening.is_some());
        let body = match self.tabs.iter().find(|t| t.id == id) {
            Some(term) => self.terminal_body(term, remote, hint),
            // The permission bar says what's happening.
            None if id.is_empty() && waiting => div().flex_1(),
            None => div()
                .flex_1()
                .min_h_0()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(10.)
                .px(16.)
                .text_center()
                .text_sm()
                .text_color("text-faint")
                .child(if id.is_empty() { "No terminal" } else { "This terminal was closed" })
                .when(!remote, |d| {
                    d.child(primary_button("New terminal").on_click("new-here"))
                        .child(text(hal_sdk::util::pretty_keys("ctrl-~")).text_xs())
                })
                // Shown on another computer: its New terminal and ctrl-~
                // would open one here, or nowhere. This asks that computer
                // to open its own launcher, which asks its user first.
                .when(hint, |d| {
                    d.child(primary_button("Open a new terminal").on_click(NEW_ON_COMPUTER)).child(
                        text(format!(
                            "Or open one from the pane picker or {}.",
                            hal_sdk::util::pretty_keys("cmd-k")
                        ))
                        .text_xs()
                        .text_color("text-faint"),
                    )
                }),
        };
        div()
            .size_full()
            .flex_col()
            .bg("code-bg")
            .when_some(self.error.clone(), |d, err| d.child(error_bar(&err)))
            .when(waiting && id.is_empty(), |d| d.child(self.permission_bar()))
            .child(body)
    }

    /// The terminals no pane shows, here or on another computer (kept for
    /// Back counts as hidden here): what "close hidden terminals" ends.
    fn hidden(&self, shown: &Shown) -> Vec<String> {
        self.tabs
            .iter()
            .filter(|t| !shown.here.contains(&t.id) && !shown.elsewhere.contains(&t.id))
            .map(|t| t.id.clone())
            .collect()
    }

    /// Pick up our processes (after a load, reload or crash). Runs once, on
    /// the first call after `init`.
    fn attach(&mut self) {
        if self.attached {
            return;
        }
        self.attached = true;
        // Saved by `save_state` before a hot reload, else from session state
        // (which also survives crashes); else nothing, and processes come in
        // the host's order.
        if self.tabs.is_empty()
            && let Some(saved) = util::restore::<Terminal>(host::state_get(STATE_KEY))
        {
            self.take_saved(saved);
        }
        self.migrate_seen();
        let processes: Vec<ProcessInfo> = host::processes().into_iter().filter(|p| p.pty).collect();
        let ids: Vec<String> = processes.iter().map(|p| p.id.clone()).collect();
        let running: Vec<String> =
            processes.iter().filter(|p| p.running).map(|p| p.id.clone()).collect();
        // Exited meanwhile: done, as when its exit is heard.
        for kill in &self.kills {
            if ids.contains(&kill.process) && !running.contains(&kill.process) {
                host::process_forget(&kill.process);
                self.closing.retain(|c| c != &kill.process);
            }
        }
        // Kills a close decided before a reload or restart: hidden, and
        // sent again.
        for id in self.park_kills(&running, host::now()) {
            host::process_kill(&id, None);
        }
        self.reconcile_created(&ids, host::now());
        self.tabs.retain(|t| processes.iter().any(|p| p.id == t.id));
        let mut others: Vec<&ProcessInfo> = processes
            .iter()
            .filter(|p| !self.tabs.iter().any(|t| t.id == p.id) && !self.closing.contains(&p.id))
            .collect();
        others.sort_by(|a, b| (a.started_at, &a.id).cmp(&(b.started_at, &b.id)));
        for p in others {
            self.tabs.push(Term {
                id: p.id.clone(),
                title: None,
                cwd: p.cwd.clone(),
                exited: None,
                created_by: None,
            });
        }
        for term in &mut self.tabs {
            if let Some(p) = processes.iter().find(|p| p.id == term.id) {
                term.exited = (!p.running).then_some(p.exit_code);
            }
        }
        // Closed terminals whose processes already exited.
        for id in std::mem::take(&mut self.closing) {
            match processes.iter().find(|p| p.id == id) {
                Some(p) if p.running => self.closing.push(id),
                Some(_) => host::process_forget(&id),
                None => {}
            }
        }
        // This run's ids: one made before the host last started cold may
        // be in an old layout, and must never name a new shell.
        if self.boot.is_empty() {
            self.boot = fresh_boot();
        }
        let prefix = format!("term-{}-", self.boot);
        let highest =
            processes.iter().filter_map(|p| p.id.strip_prefix(&prefix)?.parse::<u64>().ok()).max();
        if let Some(n) = highest {
            self.next = self.next.max(n + 1);
        }
        let tabs = &self.tabs;
        let live = |id: &String| tabs.iter().any(|t| &t.id == id);
        self.recent.retain(live);
        self.seen.retain(live);
        self.parked.retain(live);
        self.retained.retain(live);
        self.pins.retain(|p| live(&p.process));
        if !self.active.as_ref().is_some_and(|a| self.tabs.iter().any(|t| &t.id == a)) {
            self.active =
                self.recent.last().cloned().or_else(|| self.tabs.last().map(|t| t.id.clone()));
        }
        self.save_session();
        // A terminal whose pane closed while the plugin was away (reloading).
        self.track_shown();
    }

    fn save_session(&mut self) {
        host::state_set(STATE_KEY, Some(&self.session()));
    }

    /// The session as it's saved. Stage 1's `computer_seen` is written as
    /// the pinned and retained terminals, so an older build reading it (a downgrade, a
    /// restart in place onto an older bundle) parks the same shells rather
    /// than reaping them; this build reads it only through
    /// [`Self::migrate_seen`].
    fn session(&self) -> String {
        let mut json = hal_sdk::json::Persist::to_json(self);
        if let hal_sdk::json::Value::Object(map) = &mut json {
            // Pinned or retained: what a computer showed and a close kept.
            let mut pinned: Vec<String> = Vec::new();
            for process in self.pins.iter().map(|p| &p.process).chain(&self.retained) {
                if !pinned.contains(process) {
                    pinned.push(process.clone());
                }
            }
            map.insert("computer_seen".into(), hal_sdk::json::Persist::to_json(&pinned));
        }
        json.to_string()
    }

    /// What a session saved before holds: its terminals and records. After
    /// a crash, what's parked stays parked.
    fn take_saved(&mut self, saved: Terminal) {
        self.tabs = saved.tabs;
        self.active = saved.active;
        self.recent = saved.recent;
        self.next = saved.next;
        self.closing = saved.closing;
        self.seen = saved.seen;
        self.parked = saved.parked;
        self.computer_seen = saved.computer_seen;
        self.pins = saved.pins;
        self.retained = saved.retained;
        self.kills = saved.kills;
        self.pending_creates = saved.pending_creates;
        self.tombstones = saved.tombstones;
        self.boot = saved.boot;
    }

    fn spawn(&mut self, cwd: &str) -> Result<String, SpawnError> {
        let command = self.shell.split_whitespace().map(str::to_owned).collect();
        self.spawn_command(cwd, command)
    }

    fn spawn_command(&mut self, cwd: &str, command: Vec<String>) -> Result<String, SpawnError> {
        let id = self.next_id();
        self.next += 1;
        let custom = !command.is_empty();
        let opts = SpawnOptions {
            // The shell from Settings, else the user's login shell (empty).
            command,
            cwd: cwd.to_owned(),
            env: vec![
                ("TERM".into(), "xterm-256color".into()),
                ("COLORTERM".into(), "truecolor".into()),
                ("TERM_PROGRAM".into(), "Halicarnassus".into()),
            ],
            // The terminal node resizes it to fit as soon as it's drawn.
            pty: Some((24, 80)),
        };
        match host::process_spawn(&id, &opts) {
            Ok(()) => {
                self.error = None;
                self.declined = false;
                Ok(id)
            }
            Err(err) => {
                // Permission problems get their own friendly state (the
                // host's messages are written for developers).
                match host::capability("process") {
                    CapabilityState::Waiting | CapabilityState::Unasked => {
                        self.declined = false;
                        Err(SpawnError::Permission)
                    }
                    CapabilityState::Declined => {
                        self.declined = true;
                        Err(SpawnError::Permission)
                    }
                    CapabilityState::Allowed | CapabilityState::Unavailable => {
                        let what = if custom { "command" } else { "a shell" };
                        self.error = Some(format!("Couldn't start {what}: {err}"));
                        Err(SpawnError::Failed)
                    }
                }
            }
        }
    }

    /// View `view` draws terminal `id`: if that's the one waiting for the
    /// keyboard (`focus_next`), give it the keyboard once it's mounted
    /// (`FOCUS`).
    fn take_focus(&mut self, view: u64, id: &str) {
        if self.focus_next.as_deref() == Some(id) {
            self.focus_next = None;
            self.note_active(id);
            host::set_timer(30, &format!("{FOCUS}{view}"));
        }
    }

    fn open_term(&mut self, cwd: String, activate: bool) -> Result<String, SpawnError> {
        let id = self.spawn(&cwd)?;
        self.tabs.push(Term { id: id.clone(), title: None, cwd, exited: None, created_by: None });
        if activate {
            self.note_active(&id);
        }
        self.save_session();
        Ok(id)
    }

    /// Note which terminals panes show now, and if one that was shown isn't
    /// any more, check again in a moment ([`REAP`]) and end it then.
    fn track_shown(&mut self) {
        if self.tabs.is_empty() {
            return;
        }
        let shown = Shown::read();
        self.track_shown_from(&shown);
    }

    /// [`Self::track_shown`] reusing already-fetched desktop and remote view
    /// snapshots.
    fn track_shown_with(&mut self, views: &[ViewEntry], phone_views: &[ViewEntry]) {
        if self.tabs.is_empty() {
            return;
        }
        let shown = Shown::from_views(views, phone_views);
        self.track_shown_from(&shown);
    }

    fn track_shown_from(&mut self, shown: &Shown) {
        let (changed, arm) = self.note_shown(shown);
        self.unshown = self.hidden(shown);
        if let Some(round) = arm {
            host::set_timer(REAP_AFTER_MS, &format!("{REAP}{round}"));
        }
        if changed {
            self.save_session();
        }
        // A computer's that ended while shown there: its pane there went.
        for id in self.ended_unshown(shown) {
            self.close(&id);
        }
    }

    /// Parked terminals a computer created that ended and that no pane
    /// shows now (nothing when the layout isn't known: every pane may be
    /// gone only for the moment).
    fn ended_unshown(&self, shown: &Shown) -> Vec<String> {
        if shown.kept.is_none() {
            return Vec::new();
        }
        let tabs = self.tabs.iter().map(|t| &t.id);
        tabs.filter(|id| self.ended_created(id) && !shown.has(id))
            .filter(|id| self.seen.contains(id) || self.pins.iter().any(|p| &&p.process == id))
            .cloned()
            .collect()
    }

    /// [`Self::track_shown`] without the host: bring `seen`, `parked` and
    /// `missing` up to date with `shown`. Returns whether `seen` or
    /// `parked` changed (to save), and the [`REAP`] round to arm if a
    /// terminal just went missing.
    fn note_shown(&mut self, shown: &Shown) -> (bool, Option<u64>) {
        let before = (self.seen.clone(), self.parked.clone());
        let tabs = &self.tabs;
        let live = |id: &String| tabs.iter().any(|t| &t.id == id);
        self.seen.retain(live);
        // Back on this Mac: no longer parked. Another device looking at it
        // doesn't count; it would end when they look away.
        self.parked.retain(|id| live(id) && !shown.here.contains(id));
        for id in shown.here.iter().chain(&shown.elsewhere) {
            if live(id) && !self.seen.contains(id) {
                self.seen.push(id.clone());
            }
        }
        let changed = before != (self.seen.clone(), self.parked.clone());
        let mut arm = None;
        // What left this computer's window, for a close deciding now.
        let left: Vec<String> = (self.here_before.iter())
            .filter(|id| !shown.here.contains(id) && self.tabs.iter().any(|t| &t.id == *id))
            .cloned()
            .collect();
        self.left_here.retain(|id, _| !shown.here.contains(id));
        for id in left {
            if !self.left_here.contains_key(&id) {
                let round = *arm.get_or_insert_with(|| {
                    self.reap_round += 1;
                    self.reap_round
                });
                self.left_here.insert(id, round);
            }
        }
        self.here_before.clone_from(&shown.here);
        let gone = |id: &String| {
            self.seen.contains(id)
                && !shown.has(id)
                && !self.parked.contains(id)
                && !self.protected(id)
        };
        let gone: Vec<String> = self.seen.iter().filter(|id| gone(id)).cloned().collect();
        self.missing.retain(|id, _| gone.contains(id));
        // Until the layout says what it keeps, nothing counts as gone.
        if shown.kept.is_none() {
            return (changed, arm);
        }
        for id in &gone {
            if !self.missing.contains_key(id) {
                let round = *arm.get_or_insert_with(|| {
                    self.reap_round += 1;
                    self.reap_round
                });
                self.missing.insert(id.clone(), round);
            }
        }
        (changed, arm)
    }

    /// The terminals [`REAP`] round `round` ends: gone since then, and
    /// still gone.
    fn due(&self, round: u64, shown: &Shown) -> Vec<String> {
        if shown.kept.is_none() {
            return Vec::new();
        }
        self.missing
            .iter()
            .filter(|(id, r)| {
                **r == round && !shown.has(id) && !self.parked.contains(id) && !self.protected(id)
            })
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// End the shells of terminals whose last pane closed (see
    /// [`Self::track_shown`]). Not while no layout is mounted: then every
    /// pane is gone only for the moment, and the next change looks again.
    fn reap(&mut self, round: u64) {
        if host::views().iter().any(|v| v.slot == "layout") {
            let (close, parked) = self.settle(round, &Shown::read());
            for id in close {
                self.close(&id);
            }
            if parked {
                self.save_session();
            }
        }
        self.missing.retain(|_, r| *r != round);
        self.left_here.retain(|_, r| *r != round);
    }

    /// [`Self::reap`] without the host: what round `round` ends, after
    /// parking the terminals a paired computer showed (and whether it
    /// parked any).
    /// A terminal a computer created that ended and that no pane shows
    /// goes (its outcome stays as a tombstone): nobody there can close it.
    /// Protected terminals ([`Self::protected`]) never come due: they
    /// park. So it never parks any itself now (the second value stays for
    /// its callers).
    fn settle(&mut self, round: u64, shown: &Shown) -> (Vec<String>, bool) {
        (self.due(round, shown), false)
    }

    /// `id`'s process ended with `code`. Whether it goes now: a computer's
    /// that no pane shows, here or there (one that's shown keeps its final
    /// screen; it goes when its last pane does, see [`Self::settle`]).
    fn exited(&mut self, id: &str, code: Option<i32>, shown: &Shown) -> bool {
        let Some(term) = self.tabs.iter_mut().find(|t| t.id == id) else { return false };
        term.exited = Some(code);
        let id = id.to_owned();
        let kept = self.parked.contains(&id) || self.pins.iter().any(|p| p.process == id);
        self.ended_created(&id) && kept && !shown.has(&id)
    }

    /// Whether `id` is a terminal a computer created that has ended.
    fn ended_created(&self, id: &str) -> bool {
        self.tabs.iter().any(|t| t.id == id && t.created_by.is_some() && t.exited.is_some())
    }

    /// The id the next terminal gets: `term-<run>-<n>`, where the run
    /// changes when the host starts cold (the session goes then), so an id
    /// is never reused for another shell.
    fn next_id(&self) -> String {
        format!("term-{}-{}", self.boot, self.next)
    }

    /// `computer-create`: a terminal for a paired computer, at most once
    /// per create id, whatever retries and reloads happen in between.
    fn computer_create(&mut self, created: Created) -> Result<String, String> {
        self.computer_create_with(created, host::now(), |t, cwd| t.spawn(cwd), Self::save_session)
    }

    /// [`Self::computer_create`] with the clock, the spawn and the save
    /// given (tests).
    fn computer_create_with(
        &mut self,
        created: Created,
        now: u64,
        spawn: impl FnOnce(&mut Self, &str) -> Result<String, SpawnError>,
        save: impl Fn(&mut Self),
    ) -> Result<String, String> {
        let id = match self.create_step(&created, now) {
            CreateStep::Have(id) => return Ok(id),
            CreateStep::Refuse(word) => return Err(word.into()),
            CreateStep::Spawn(id) => id,
        };
        save(self);
        // The spawn's error and permission state are the computer's to
        // hear, not this computer's panes': theirs stay as they were.
        let (error, declined) = (self.error.take(), self.declined);
        let result = spawn(self, &created.cwd);
        let why = std::mem::replace(&mut self.error, error);
        self.declined = declined;
        let outcome = self.finish_create(&id, created, result, why);
        save(self);
        outcome
    }

    /// The decision for a create: the terminal it made already (a lost
    /// reply), a refusal, or the id to spawn, written ahead.
    fn create_step(&mut self, created: &Created, now: u64) -> CreateStep {
        let same = |c: &Created| c.device == created.device && c.create == created.create;
        // Closed, its shell not seen to exit yet: as good as ended.
        if self.kills.iter().filter_map(|k| k.created.as_ref()).any(same) {
            return CreateStep::Refuse(CREATE_ENDED);
        }
        if let Some(term) = self.tabs.iter().find(|t| t.created_by.as_ref().is_some_and(same)) {
            let made = term.created_by.as_ref().map(|c| (&c.project, &c.cwd));
            if made != Some((&created.project, &created.cwd)) {
                return CreateStep::Refuse(CREATE_MISMATCH);
            }
            return CreateStep::Have(term.id.clone());
        }
        self.prune_tombstones(now);
        if self.tombstones.iter().any(|t| t.device == created.device && t.create == created.create)
        {
            return CreateStep::Refuse(CREATE_ENDED);
        }
        // Every outcome a retry may still ask about must stay: with no room
        // for another, refuse rather than forget one.
        // Every created terminal still here, running or ended, shown or
        // not, counts as an outcome to come: each takes a tombstone when it
        // goes, which then stays through the window.
        let recent = |t: &&Tombstone| now.saturating_sub(t.ended_at) < RETRY_SECS;
        let ending: Vec<&Created> = self.kills.iter().filter_map(|k| k.created.as_ref()).collect();
        let live: Vec<&Created> = self
            .tabs
            .iter()
            .filter_map(|t| t.created_by.as_ref())
            .chain(self.pending_creates.iter().map(|p| &p.created))
            .chain(ending.iter().copied())
            .collect();
        let in_window = self.tombstones.iter().filter(recent).count() + live.len();
        let mine =
            self.tombstones.iter().filter(recent).filter(|t| t.device == created.device).count()
                + live.iter().filter(|c| c.device == created.device).count();
        if in_window >= TOMBSTONES || mine >= TOMBSTONES_PER_DEVICE {
            return CreateStep::Refuse(CREATE_BUSY);
        }
        // Only running shells hold a slot: ended ones go (as tombstones)
        // once nothing shows them.
        let live = self
            .tabs
            .iter()
            .filter(|t| t.exited.is_none())
            .filter(|t| t.created_by.as_ref().is_some_and(|c| c.device == created.device))
            .count()
            + ending.iter().filter(|c| c.device == created.device).count();
        if live >= CREATED_PER_DEVICE {
            return CreateStep::Refuse(CREATE_FULL);
        }
        let id = self.next_id();
        self.pending_creates.retain(|p| !same(&p.created));
        self.pending_creates.push(PendingCreate { created: created.clone(), id: id.clone() });
        CreateStep::Spawn(id)
    }

    /// After the spawn of a create's `id`: the terminal, parked from birth
    /// (a computer shows it), or the refusal; the pending record goes
    /// either way.
    /// `why`: what the spawn said, when it failed.
    fn finish_create(
        &mut self,
        id: &str,
        created: Created,
        spawned: Result<String, SpawnError>,
        why: Option<String>,
    ) -> Result<String, String> {
        self.pending_creates.retain(|p| p.id != id);
        match spawned {
            Ok(spawned) => {
                debug_assert_eq!(spawned, id, "the id written ahead is the one spawned");
                let cwd = created.cwd.clone();
                let device = created.device.clone();
                self.tabs.push(Term {
                    id: spawned.clone(),
                    title: None,
                    cwd,
                    exited: None,
                    created_by: Some(created),
                });
                // Shown on that computer from the start: leaving it without
                // closing it parks it.
                self.pin(&spawned, &device);
                Ok(spawned)
            }
            Err(SpawnError::Permission) => Err(CREATE_NOT_ALLOWED.into()),
            Err(SpawnError::Failed) => {
                Err(why.unwrap_or_else(|| "Couldn't open a terminal.".into()))
            }
        }
    }

    /// After a reload or crash, with the processes there are (`ids`): a
    /// create written ahead whose process exists happened (its terminal is
    /// adopted); one whose process doesn't didn't (dropped, so a retry
    /// spawns). Created terminals whose process is gone (the host started
    /// cold) are buried, so a retry gets `ended`.
    fn reconcile_created(&mut self, ids: &[String], now: u64) {
        for pending in std::mem::take(&mut self.pending_creates) {
            if !ids.contains(&pending.id) {
                continue;
            }
            match self.tabs.iter_mut().find(|t| t.id == pending.id) {
                Some(term) => term.created_by = Some(pending.created),
                None => self.tabs.push(Term {
                    id: pending.id.clone(),
                    title: None,
                    cwd: pending.created.cwd.clone(),
                    exited: None,
                    created_by: Some(pending.created),
                }),
            }
            let device = self
                .tabs
                .iter()
                .find(|t| t.id == pending.id)
                .and_then(|t| t.created_by.as_ref().map(|c| c.device.clone()));
            if let Some(device) = device {
                self.pin(&pending.id, &device);
            }
        }
        let gone: Vec<Created> = self
            .tabs
            .iter()
            .filter(|t| !ids.contains(&t.id))
            .filter_map(|t| t.created_by.clone())
            .collect();
        for created in gone {
            self.bury(&created, now);
        }
    }

    fn bury(&mut self, created: &Created, now: u64) {
        self.tombstones.push(Tombstone {
            device: created.device.clone(),
            create: created.create.clone(),
            ended_at: now,
        });
        self.prune_tombstones(now);
    }

    fn prune_tombstones(&mut self, now: u64) {
        self.tombstones.retain(|t| now.saturating_sub(t.ended_at) < TOMBSTONE_SECS);
        // Past the bounds, the oldest go, but never one inside its retry
        // window (they're oldest first).
        let old = |t: &Tombstone| now.saturating_sub(t.ended_at) >= RETRY_SECS;
        let mut per_device: BTreeMap<String, usize> = BTreeMap::new();
        for t in &self.tombstones {
            *per_device.entry(t.device.clone()).or_default() += 1;
        }
        let mut total = self.tombstones.len();
        self.tombstones.retain(|t| {
            let count = per_device.entry(t.device.clone()).or_default();
            let over = *count > TOMBSTONES_PER_DEVICE || total > TOMBSTONES;
            if over && old(t) {
                *count -= 1;
                total -= 1;
                return false;
            }
            true
        });
    }

    fn close(&mut self, id: &str) {
        let Some(exited) = self.remove_terminal(id, host::now()) else { return };
        if exited {
            host::process_forget(id);
        } else {
            host::process_kill(id, None);
        }
        self.save_session();
    }

    /// Terminal `id` goes, with its records: what [`Self::close`] does
    /// before ending its process. Whether it had exited (`None`: there was
    /// no such terminal). A running one is forgotten when it exits
    /// (`closing`, see `on_host_event`). A computer's that's still running
    /// keeps its create, counted, in a pending kill until then.
    fn remove_terminal(&mut self, id: &str, now: u64) -> Option<bool> {
        let ix = self.tabs.iter().position(|t| t.id == id)?;
        let term = self.tabs.remove(ix);
        match (term.created_by, term.exited) {
            (Some(created), Some(_)) => self.bury(&created, now),
            (Some(created), None) => self.reserve_kill(id, created),
            (None, _) => {}
        }
        self.seen.retain(|s| s != id);
        self.parked.retain(|p| p != id);
        self.forget_records(id);
        self.missing.remove(id);
        self.left_here.remove(id);
        self.unshown.retain(|u| u != id);
        if term.exited.is_none() && !self.closing.iter().any(|c| c == id) {
            self.closing.push(id.to_owned());
        }
        self.recent.retain(|r| r != id);
        if self.active.as_deref() == Some(id) {
            self.active =
                self.recent.last().cloned().or_else(|| self.tabs.last().map(|t| t.id.clone()));
        }
        Some(term.exited.is_some())
    }

    /// A fresh shell in place of an exited one (under a new id, so the
    /// terminal starts from a clean screen), in the same pane.
    fn restart(&mut self, id: &str) {
        let Some(ix) = self.tabs.iter().position(|t| t.id == id) else { return };
        let cwd = self.tabs[ix].cwd.clone();
        let Ok(new_id) = self.spawn(&cwd) else { return };
        host::process_forget(id);
        // A computer's create now names the new shell.
        let created_by = self.tabs[ix].created_by.take();
        self.tabs[ix] = Term { id: new_id.clone(), title: None, cwd, exited: None, created_by };
        // The pane switches to the new one: the old id going isn't a close.
        self.seen.retain(|s| s != id);
        self.parked.retain(|p| p != id);
        self.missing.remove(id);
        self.move_records(id, &new_id);
        self.recent.retain(|r| r != id);
        self.note_active(&new_id);
        self.save_session();
        self.focus_next = Some(new_id.clone());
        host::call_plugin(
            "hal.layouts",
            "show-instead",
            &[Ref::terminal(id).as_string(), Ref::terminal(new_id).as_string()],
        );
    }

    // ---- Rendering ----------------------------------------------------------------

    /// A number to tell apart terminals with the same title ("src 1", "src 2").
    fn number(&self, term: &Term) -> Option<usize> {
        let title = term_title(term);
        let same: Vec<&Term> = self.tabs.iter().filter(|t| term_title(t) == title).collect();
        (same.len() > 1).then(|| same.iter().position(|t| t.id == term.id).unwrap_or(0) + 1)
    }

    fn permission_bar(&self) -> El {
        let (message, detail) = if self.declined {
            (
                "Terminal isn't allowed to run programs",
                "Permission was declined. Allow it with `hal grant hal.terminal process`, then retry.",
            )
        } else {
            (
                "Waiting for permission to run programs…",
                "Allow Terminal in the dialog to open a shell.",
            )
        };
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(10.)
            .m(8.)
            .px(12.)
            .py(8.)
            .rounded(8.)
            .bg(if self.declined { "warning-soft" } else { "surface-raised" })
            .border_1()
            .border_color("border")
            .text_xs()
            .child(if self.declined {
                icon("shield").size(14.).text_color("warning")
            } else {
                spinner()
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .gap(2.)
                    .child(text(message).text_color("text").medium())
                    .child(text(detail).text_color("text-muted")),
            )
            .when(self.declined, |d| d.child(button("Retry").on_click("retry")))
            .child(ghost_button("Cancel").on_click("cancel-pending"))
    }

    /// Settings → Terminal.
    fn settings(&self, hl: Option<&str>) -> El {
        let sizes = FONT_SIZES.iter().map(|&size| {
            let on = (size - self.font_size).abs() < 0.01;
            div()
                .px(10.)
                .py(4.)
                .rounded(6.)
                .text_sm()
                .when(on, |d| d.bg("surface-hover").text_color("text").medium())
                .when(!on, |d| d.text_color("text-muted"))
                .hover(|d| d.text_color("text"))
                .on_click(action("font-size", size))
                .child(format!("{size}"))
        });
        div()
            .size_full()
            .scroll_y()
            .p(18.)
            .flex_col()
            .gap(10.)
            .child(settings_heading("Shell", hl == Some("shell")))
            .child(
                text(
                    "The program new terminals run, with its arguments. Leave it empty for your \
                     login shell. Terminals already open keep theirs.",
                )
                .text_xs()
                .text_color("text-muted"),
            )
            .child(
                div()
                    .px(10.)
                    .py(8.)
                    .rounded(8.)
                    .bg("surface")
                    .border_1()
                    .border_color("border-strong")
                    .text_sm()
                    .mono()
                    .child(
                        text_input(
                            SHELL_INPUT,
                            "Your login shell, or e.g. /opt/homebrew/bin/fish -l",
                        )
                        .max_lines(1),
                    ),
            )
            .child(div().h(6.))
            .child(settings_heading("Font size", hl == Some("font-size")))
            .child(
                div()
                    .flex_row()
                    .p(2.)
                    .gap(2.)
                    .rounded(8.)
                    .border_1()
                    .border_color("border")
                    .self_start()
                    .children(sizes),
            )
    }

    fn terminal_body(&self, term: &Term, remote: bool, hint: bool) -> El {
        div()
            .flex_1()
            .min_h_0()
            .flex_col()
            .child(
                // Keyed by process, so a pane that switches terminals swaps them.
                terminal(&term.id)
                    .terminal_font_size(self.font_size)
                    .id(format!("terminal-{}", term.id))
                    .flex_1()
                    .min_h_0()
                    .pl(8.)
                    .pr(8.)
                    .pt(6.),
            )
            .when_some(term.exited, |d, code| d.child(exited_bar(&term.id, code, remote, hint)))
    }
}

/// A random id for this run of the host (64 bits from the platform's
/// random source, through std's hasher keys), never the clock: two runs
/// started in the same second differ.
fn fresh_boot() -> String {
    use std::hash::BuildHasher as _;
    let nonce = std::hash::RandomState::new().hash_one(0u8);
    format!("{nonce:016x}")
}

fn term_title(term: &Term) -> String {
    if let Some(title) = &term.title {
        return short_title(title);
    }
    let name = term.cwd.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("");
    if name.is_empty() { "Terminal".into() } else { name.to_owned() }
}

/// A title that's a Windows program's path, as a pseudoconsole sets it
/// first (`Administrator: ` before it when elevated), as the program's
/// name. Anything else as it is.
fn short_title(title: &str) -> String {
    let path = title.strip_prefix("Administrator: ").unwrap_or(title);
    let b = path.as_bytes();
    let absolute =
        b.len() > 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let stem = file.len().checked_sub(4).and_then(|n| {
        let (stem, ext) = (file.get(..n)?, file.get(n..)?);
        ext.eq_ignore_ascii_case(".exe").then_some(stem)
    });
    match stem {
        Some(stem) if absolute => match stem.to_ascii_lowercase().as_str() {
            "powershell" => "Windows PowerShell".into(),
            "pwsh" => "PowerShell".into(),
            _ => stem.to_owned(),
        },
        _ => title.to_owned(),
    }
}

/// `hint`: shown on another computer, which may open a new terminal of its
/// own here ([`NEW_ON_COMPUTER`]).
fn exited_bar(id: &str, code: Option<i32>, remote: bool, hint: bool) -> El {
    let message = match code {
        Some(0) => "Process exited".to_owned(),
        Some(code) => format!("Process exited with code {code}"),
        None => "Process was killed".to_owned(),
    };
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(10.)
        .py(6.)
        .border_t(1.)
        .border_color("border")
        .bg("surface")
        .text_xs()
        .text_color("text-muted")
        .child(icon("alert").size(13.).text_color(if code == Some(0) {
            "text-faint"
        } else {
            "warning"
        }))
        .child(div().flex_1().min_w_0().truncate().child(message))
        .when(!remote, |d| {
            d.child(button("Restart").on_click(action("restart", id)))
                .child(ghost_button("Close").on_click(action("close", id)))
        })
        .when(hint, |d| d.child(button("Open a new terminal").on_click(NEW_ON_COMPUTER)))
}

fn error_bar(err: &str) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(8.)
        .m(8.)
        .px(10.)
        .py(6.)
        .rounded(8.)
        .bg("danger-soft")
        .text_xs()
        .text_color("danger")
        .child(div().flex_1().min_w_0().child(sel_text(err)))
        .child(icon_button("x").tooltip("Dismiss").on_click("dismiss-error"))
}

/// Normalize trailing slashes for exact checkout matching (`/` stays `/`).
fn normalize_cwd(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() && path.starts_with('/') { "/" } else { trimmed }
}

fn same_cwd(a: &str, b: &str) -> bool {
    normalize_cwd(a) == normalize_cwd(b)
}

/// Where terminals are shown now, by id.
#[derive(Default)]
struct Shown {
    /// In this Mac's window, on screen or off (another workspace, a tab
    /// behind another).
    here: Vec<String>,
    /// Mounted by another device (a phone, a paired computer).
    elsewhere: Vec<String>,
    /// What pane history (Back) can bring back; `None` until the layout
    /// says.
    kept: Option<Vec<String>>,
}

impl Shown {
    fn read() -> Self {
        let views = host::views();
        let phone_views = host::phone_views();
        Shown::from_views(&views, &phone_views)
    }

    fn from_views(views: &[ViewEntry], phone_views: &[ViewEntry]) -> Self {
        let mine = |list: &[ViewEntry]| -> Vec<String> {
            list.iter().filter(|v| v.plugin == ID).map(|v| v.reference.clone()).collect()
        };
        let mut here = mine(views);
        here.extend(host::offscreen());
        Shown {
            here: terminal_ids(&here),
            elsewhere: terminal_ids(&mine(phone_views)),
            kept: hal_sdk::panes::kept().as_deref().map(terminal_ids),
        }
    }

    fn has(&self, id: &String) -> bool {
        self.here.contains(id)
            || self.elsewhere.contains(id)
            || self.kept.as_ref().is_some_and(|k| k.contains(id))
    }
}

/// Per-view render interests for a live non-launcher terminal view once
/// `elsewhere` is cached: drops `Topic::Threads` and `Topic::Views`.
fn terminal_view_interests() -> [Interest; 1] {
    [Interest::all(Topic::Plugins)]
}

/// The terminal ids among `references` (not the launcher's `new`).
fn terminal_ids(references: &[String]) -> Vec<String> {
    let mut ids: Vec<String> = references
        .iter()
        .filter_map(|r| Ref::parse(r)?.id_of(Ref::TERMINAL).map(str::to_owned))
        .filter(|id| id != "new" && !id.is_empty())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// The layout pane (`pane-3`) the key went to, as `views` (the window as
/// drawn when the key was handled) has it: the one holding view `view`,
/// itself or one it's nested in. With the keyboard on the sidebar or on the
/// layout itself (none of its panes, as after closing the focused one),
/// a pane of the workspace drawn then: pane ids are unique across
/// workspaces, so the layout acts in that one even if another is in front
/// by the time it hears. None without focus, or outside the layout.
fn layout_slot(view: Option<u64>, views: &[ViewEntry]) -> Option<String> {
    let find = |id: u64| views.iter().find(|v| v.id == id);
    let is_layout = |v: &ViewEntry| v.slot == "layout" && v.plugin == "hal.layouts";
    let is_pane = |slot: &str| slot.starts_with("pane-");
    let mut at = find(view?);
    let mut drawn = false;
    if at.is_some_and(|v| is_layout(v) && v.parent.is_none()) {
        drawn = true;
        at = None;
    }
    while let Some(v) = at {
        let parent = v.parent.and_then(find);
        if parent.is_some_and(is_layout) {
            if is_pane(&v.slot) {
                return Some(v.slot.clone());
            }
            drawn = true;
            break;
        }
        at = parent;
    }
    // The sidebar or the layout: a pane of the tree drawn.
    drawn.then(|| {
        views
            .iter()
            .find(|v| is_pane(&v.slot) && v.parent.and_then(find).is_some_and(is_layout))
            .map(|v| v.slot.clone())
    })?
}

/// The tag of the workspace on screen when it's a project of a computer
/// still paired: its terminals open there, never on this device.
fn remote_tag() -> Option<String> {
    workspace::tagged_computer()?;
    host::current_workspace()?.project
}

/// Whether the workspace on screen is about another computer's thread or
/// project: ctrl-` and ctrl-~ open nothing on this device then (ctrl-`
/// still hides terminals on screen).
fn about_another_computer() -> bool {
    workspace::here().or_active_thread().remote()
}

/// The non-empty layout slot of `view`, if `views` lists it.
fn slot_of_view(view: u64, views: &[ViewEntry]) -> Option<String> {
    views.iter().find(|v| v.id == view && !v.slot.is_empty()).map(|v| v.slot.clone())
}

/// The concrete terminal id shown in `view` (excluding `"new"`), if any.
fn terminal_id_of_view(view: u64, views: &[ViewEntry]) -> Option<String> {
    let entry = views.iter().find(|v| v.id == view && v.plugin == ID && v.surface == "single")?;
    let id = Ref::parse(&entry.reference)?.id_of(Ref::TERMINAL)?.to_owned();
    (id != "new" && !id.is_empty()).then_some(id)
}

fn plan_launch_placement(slot: Option<&str>, is_focused: bool) -> LaunchPlacement {
    if let Some(slot) = slot.filter(|s| !s.is_empty()) {
        LaunchPlacement::ReplaceInPane { slot: slot.to_owned(), focus: is_focused }
    } else {
        LaunchPlacement::ShowInstead
    }
}

fn apply_launch_placement(placement: LaunchPlacement, id: &str) {
    let term_ref = Ref::terminal(id).as_string();
    match placement {
        LaunchPlacement::ReplaceInPane { slot, focus } => {
            let mut args = vec![slot, LAUNCHER.to_owned(), term_ref];
            if focus {
                args.push("focus".to_owned());
            }
            host::call_plugin("hal.layouts", "replace-in-pane", &args);
        }
        LaunchPlacement::ShowInstead => {
            host::call_plugin("hal.layouts", "show-instead", &[LAUNCHER.to_owned(), term_ref]);
        }
    }
}

/// Where a terminal on this Mac starts from workspace context `here`: its
/// checkout folder, else `fallback_home`. A thread or project on another
/// computer has no folder here, so a terminal opened on this Mac in its
/// workspace starts at home.
fn resolve_cwd(
    here: &workspace::Here,
    folder: impl FnOnce(&workspace::Here) -> Option<String>,
    fallback_home: impl FnOnce() -> String,
) -> String {
    folder(here).filter(|d| !d.is_empty()).unwrap_or_else(fallback_home)
}

/// The current workspace's checkout folder, else the home folder.
fn default_cwd() -> String {
    let here = workspace::here().or_active_thread();
    resolve_cwd(&here, workspace::Here::folder, home_dir)
}

/// The user's home folder (`host::home_dir`), falling back to `$HOME`, a
/// project path under `/Users/<name>`, or `/`.
fn home_dir() -> String {
    let home = host::home_dir();
    if !home.is_empty() {
        return home;
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return home;
    }
    host::projects()
        .iter()
        .find_map(|p| {
            let rest = p.path.strip_prefix("/Users/")?;
            let user = rest.split('/').next().filter(|u| !u.is_empty())?;
            Some(format!("/Users/{user}"))
        })
        .unwrap_or_else(|| "/".into())
}

/// How an exited terminal reads in lists: red unless it exited cleanly.
fn exit_status(code: Option<i32>) -> EntryStatus {
    match code {
        Some(0) => EntryStatus { kind: StatusKind::Info, label: "Exited".into() },
        Some(code) => EntryStatus { kind: StatusKind::Failed, label: format!("Exited {code}") },
        None => EntryStatus { kind: StatusKind::Failed, label: "Killed".into() },
    }
}

export_plugin!(Terminal);

#[cfg(test)]
mod login_tests {
    use super::{claude_limit_reset_args, codex_login_args};
    #[test]
    fn codex_may_launch_only_the_login_commands() {
        let mut args = ["Codex login", "codex", "login"].map(str::to_string).to_vec();
        assert!(codex_login_args(&args));
        args.push("--device-auth".into());
        assert!(codex_login_args(&args));
        args.insert(1, "/usr/bin/env".into());
        assert!(codex_login_args(&args));
        args[2] = "sh".into();
        assert!(!codex_login_args(&args));
    }

    #[test]
    fn claude_may_launch_only_its_limit_reset() {
        let ok = |cmd: &[&str]| {
            let mut args = vec!["Claude limit reset".to_owned()];
            args.extend(cmd.iter().map(|a| (*a).to_owned()));
            claude_limit_reset_args(&args)
        };
        assert!(ok(&["claude", "/limit-reset"]));
        assert!(ok(&["/usr/bin/env", "claude", "/limit-reset"]));
        assert!(!ok(&["claude", "/limit-reset", "--dangerously-skip-permissions"]));
        assert!(ok(&["/usr/bin/env", "-u", "CLAUDE_CONFIG_DIR", "claude", "/limit-reset"]));
        assert!(ok(&[
            "/usr/bin/env",
            "CLAUDE_CONFIG_DIR=/Users/me/.claude work",
            "claude",
            "/limit-reset"
        ]));
        assert!(!ok(&["/usr/bin/env", "CLAUDE_CONFIG_DIR=relative", "claude", "/limit-reset"]));
        assert!(!ok(&["/usr/bin/env", "PATH=/tmp", "claude", "/limit-reset"]));
        assert!(!ok(&["/usr/bin/env", "claude", "/limit-reset", "--dangerously-skip-permissions"]));
        assert!(!ok(&["/usr/bin/env", "claude", "-p", "/limit-reset"]));
        assert!(!ok(&["/bin/sh", "-c", "claude /limit-reset"]));
        let mut retitled = vec!["Codex login".to_owned()];
        retitled.extend(["/usr/bin/env", "claude", "/limit-reset"].map(str::to_owned));
        assert!(!claude_limit_reset_args(&retitled));
    }
}

#[cfg(test)]
mod workspace_tests {
    use super::*;

    fn term(id: &str, cwd: &str, exited: Option<Option<i32>>) -> Term {
        Term { id: id.into(), title: None, cwd: cwd.into(), exited, created_by: None }
    }

    #[test]
    fn titles_name_a_windows_program_and_folders_by_either_slash() {
        let title = |t: &str| {
            let mut term = term("t", "", None);
            term.title = Some(t.into());
            term_title(&term)
        };
        let ps = r"C:\WINDOWS\System32\WindowsPowerShell\v1.0\powershell.exe";
        assert_eq!(title(ps), "Windows PowerShell");
        assert_eq!(title(&format!("Administrator: {ps}")), "Windows PowerShell");
        assert_eq!(title(r"C:\Program Files\PowerShell\7\pwsh.exe"), "PowerShell");
        assert_eq!(title("C:/tools/nu.EXE"), "nu");
        assert_eq!(title("vim notes.exe"), "vim notes.exe", "not a path");
        assert_eq!(title("~/code"), "~/code");
        assert_eq!(term_title(&term("t", r"C:\Users\me\code\", None)), "code");
        assert_eq!(term_title(&term("t", "/Users/me/app/", None)), "app");
    }

    fn view_entry(id: u64, slot: &str, reference: &str) -> ViewEntry {
        ViewEntry {
            id,
            plugin: ID.into(),
            surface: "single".into(),
            reference: reference.into(),
            props: String::new(),
            parent: None,
            slot: slot.into(),
        }
    }

    /// ctrl-`'s slot: the layout's pane holding the focused view, through
    /// the views it's nested in; from the sidebar or the layout itself, a
    /// pane of the workspace drawn then.
    #[test]
    fn the_toggle_names_the_slot_the_key_went_to() {
        let layout = ViewEntry {
            plugin: "hal.layouts".into(),
            ..view_entry(1, "layout", "panel:hal.layouts/tiling")
        };
        let pane = ViewEntry { parent: Some(1), ..view_entry(2, "pane-1048579", "thread:") };
        let nested = ViewEntry { parent: Some(2), ..view_entry(3, "section:x", "panel:x/y") };
        let sidebar = ViewEntry { parent: Some(1), ..view_entry(4, "sidebar", "panel:s/t") };
        let loose = view_entry(5, "toasts", "panel:t/u");
        let views = [layout, pane, nested, sidebar, loose];
        let slot = |v| layout_slot(v, &views);
        assert_eq!(slot(Some(2)).as_deref(), Some("pane-1048579"));
        assert_eq!(slot(Some(3)).as_deref(), Some("pane-1048579"));
        // The sidebar or the layout itself: a pane of the tree drawn when
        // the key was handled, never the sidebar or the layout's own slot.
        assert_eq!(slot(Some(4)).as_deref(), Some("pane-1048579"));
        assert_eq!(slot(Some(1)).as_deref(), Some("pane-1048579"));
        assert_eq!(layout_slot(Some(4), &views[..1]), None);
        assert_eq!(layout_slot(Some(1), &[views[0].clone(), views[3].clone()]), None, "no pane");
        assert_eq!(slot(Some(5)), None, "not the layout's");
        assert_eq!(slot(Some(9)), None);
        assert_eq!(slot(None), None, "no focus: nothing");
    }

    #[test]
    fn a_terminal_here_starts_in_the_local_checkout_else_home() {
        let home = || "/Users/me".to_owned();
        // `Here::folder` has none for another computer's thread or project.
        let no_folder = |_: &workspace::Here| None;
        // Another computer's thread or project: home on this Mac.
        let remote_thread = workspace::Here::Thread("remote:srv1:t1".into());
        assert_eq!(resolve_cwd(&remote_thread, no_folder, home), "/Users/me");
        let remote_project = workspace::Here::Project("remote:srv1:/srv/app".into());
        assert_eq!(resolve_cwd(&remote_project, no_folder, home), "/Users/me");

        let local_wt = workspace::Here::Thread("t-wt".into());
        let worktree = |_: &workspace::Here| Some("/repo/.hal/worktrees/feat".into());
        assert_eq!(resolve_cwd(&local_wt, worktree, home), "/repo/.hal/worktrees/feat");

        let local_project = workspace::Here::Project("/repo".into());
        assert_eq!(resolve_cwd(&local_project, |_| Some("/repo".into()), home), "/repo");

        let empty = workspace::Here::Nothing;
        assert_eq!(resolve_cwd(&empty, |_| None, home), "/Users/me");
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    fn shown(here: &[&str], elsewhere: &[&str], kept: Option<&[&str]>) -> Shown {
        Shown { here: ids(here), elsewhere: ids(elsewhere), kept: kept.map(ids) }
    }

    fn with_terms(names: &[&str]) -> Terminal {
        Terminal {
            tabs: names.iter().map(|n| term(n, "/repo", None)).collect(),
            ..Terminal::default()
        }
    }

    fn created(create: &str, project: &str) -> Created {
        Created {
            device: "dev-1".into(),
            create: create.into(),
            project: project.into(),
            cwd: format!("/p/{project}"),
        }
    }

    /// A create as `computer_create` runs it, with a spawn that succeeds
    /// (counted in `spawns`) or fails as `fail` says.
    fn create(
        t: &mut Terminal,
        c: &Created,
        spawns: &mut u32,
        fail: Option<SpawnError>,
    ) -> Result<String, String> {
        match t.create_step(c, 1000) {
            CreateStep::Have(id) => Ok(id),
            CreateStep::Refuse(word) => Err(word.into()),
            CreateStep::Spawn(id) => {
                let result = match fail {
                    Some(err) => Err(err),
                    None => {
                        *spawns += 1;
                        t.next += 1;
                        Ok(id.clone())
                    }
                };
                t.finish_create(&id, c.clone(), result, None)
            }
        }
    }

    fn reload(t: &Terminal) -> Terminal {
        util::restore::<Terminal>(util::save(t)).unwrap()
    }

    #[test]
    fn a_retried_create_gets_the_same_terminal_and_one_shell() {
        let mut t = Terminal::default();
        let mut spawns = 0;
        let a = created("c1", "/p");
        // A lost resolution: asked again at once.
        let id = create(&mut t, &a, &mut spawns, None).unwrap();
        assert_eq!(create(&mut t, &a, &mut spawns, None), Ok(id.clone()));
        assert_eq!(spawns, 1);
        // Pinned from birth by its computer, which shows it: it parks.
        assert!(t.pins.contains(&closing::Pin { process: id.clone(), device: "dev-1".into() }));
        assert!(t.protected(&id) && !t.parked.contains(&id));
        // A lost reply, with the plugin reloaded in between.
        let mut back = reload(&t);
        back.reconcile_created(std::slice::from_ref(&id), 1000);
        assert_eq!(create(&mut back, &a, &mut spawns, None), Ok(id.clone()));
        assert_eq!(spawns, 1);
        // The same id for another project or folder: refused.
        let moved = created("c1", "/q");
        assert_eq!(create(&mut back, &moved, &mut spawns, None), Err(CREATE_MISMATCH.into()));
    }

    #[test]
    fn a_crash_around_the_spawn_neither_loses_nor_doubles_a_shell() {
        let mut spawns = 0;
        // Crashed before the spawn: the record was saved, no process.
        let mut t = Terminal::default();
        let a = created("c1", "/p");
        let CreateStep::Spawn(id) = t.create_step(&a, 1000) else { panic!() };
        let mut back = reload(&t);
        assert_eq!(back.pending_creates.len(), 1);
        back.reconcile_created(&[], 1000);
        assert!(back.pending_creates.is_empty() && back.tombstones.is_empty());
        assert_eq!(create(&mut back, &a, &mut spawns, None), Ok(id), "the retry spawns");
        assert_eq!(spawns, 1);
        // Crashed after the spawn: the process is there, so it's adopted.
        let mut t = Terminal::default();
        let CreateStep::Spawn(id) = t.create_step(&a, 1000) else { panic!() };
        let mut back = reload(&t);
        back.reconcile_created(std::slice::from_ref(&id), 1000);
        assert_eq!(back.tabs.len(), 1);
        assert_eq!(back.tabs[0].created_by.as_ref(), Some(&a));
        assert!(back.protected(&id));
        let before = spawns;
        assert_eq!(create(&mut back, &a, &mut spawns, None), Ok(id));
        assert_eq!(spawns, before);
    }

    #[test]
    fn after_a_cold_start_a_retry_is_told_the_terminal_ended() {
        let mut t = Terminal::default();
        let mut spawns = 0;
        let a = created("c1", "/p");
        create(&mut t, &a, &mut spawns, None).unwrap();
        // The host started cold: no processes at all.
        let mut back = reload(&t);
        back.reconcile_created(&[], 2000);
        back.tabs.clear();
        assert_eq!(create(&mut back, &a, &mut spawns, None), Err(CREATE_ENDED.into()));
        assert_eq!(spawns, 1);
        // An hour on, it's forgotten.
        back.prune_tombstones(2000 + TOMBSTONE_SECS);
        assert!(back.tombstones.is_empty());
    }

    #[test]
    fn an_ended_create_is_remembered_past_65_others() {
        let mut t = Terminal::default();
        let mut spawns = 0;
        let first = created("first", "/p");
        let id = create(&mut t, &first, &mut spawns, None).unwrap();
        // It ends (closed: what `close` records).
        t.tabs.retain(|term| term.id != id);
        t.bury(&first, 1000);
        for n in 0..65 {
            let c = created(&format!("c{n}"), "/p");
            let id = create(&mut t, &c, &mut spawns, None).unwrap();
            t.tabs.retain(|term| term.id != id);
            t.bury(&c, 1000);
        }
        assert_eq!(create(&mut t, &first, &mut spawns, None), Err(CREATE_ENDED.into()));
    }

    #[test]
    fn another_devices_creates_never_push_out_a_recent_tombstone() {
        let mut t = Terminal::default();
        // Old outcomes of other devices (past their retry window by `now`)...
        for n in 0..2000 {
            let mut theirs = created(&format!("c{n}"), "/p");
            theirs.device = format!("dev-{}", 2 + n % 7);
            t.bury(&theirs, 0);
        }
        // ...and a recent one of this device.
        let now = RETRY_SECS + 500;
        let mine = created("mine", "/p");
        t.bury(&mine, now - 100);
        let mut spawns = 0;
        assert_eq!(t.create_step(&mine, now), CreateStep::Refuse(CREATE_ENDED));
        assert_eq!(spawns, 0);
        assert!(t.tombstones.len() <= TOMBSTONES, "the old ones made room");
        assert!(create(&mut t, &created("other", "/p"), &mut spawns, None).is_ok());
    }

    #[test]
    fn several_devices_filling_the_total_cant_evict_a_recent_outcome() {
        let mut t = Terminal::default();
        let mine = created("mine", "/p");
        t.bury(&mine, 1000);
        // Recent outcomes of other devices, up to the total.
        for n in 0..TOMBSTONES {
            let mut theirs = created(&format!("c{n}"), "/p");
            theirs.device = format!("dev-{}", 2 + n % 9);
            t.bury(&theirs, 1000);
        }
        let mut spawns = 0;
        assert_eq!(create(&mut t, &mine, &mut spawns, None), Err(CREATE_ENDED.into()));
        // No room for another outcome: the next create is refused, nothing
        // is forgotten.
        let mut new = created("new", "/p");
        new.device = "dev-5".into();
        let before = t.tombstones.len();
        assert_eq!(t.create_step(&new, 1000), CreateStep::Refuse(CREATE_BUSY));
        assert_eq!(t.tombstones.len(), before);
        // Once the window has passed, room comes back.
        assert!(matches!(t.create_step(&new, 1000 + RETRY_SECS), CreateStep::Spawn(_)));
    }

    /// A computer's create, failed or not, leaves this computer's own
    /// error and permission state as they were; its failure goes back to
    /// the computer.
    #[test]
    fn a_computers_create_leaves_this_computers_error_alone() {
        let mut t = Terminal { error: Some("mine".into()), declined: true, ..Terminal::default() };
        let failed = t.computer_create_with(
            created("a", "/p"),
            1000,
            |t, _| {
                t.error = Some("Couldn't start a shell".into());
                t.declined = false;
                Err(SpawnError::Failed)
            },
            |_| {},
        );
        assert_eq!(failed, Err("Couldn't start a shell".into()));
        assert_eq!((t.error.as_deref(), t.declined), (Some("mine"), true));
        let made = t.computer_create_with(
            created("b", "/p"),
            1000,
            |t, _| {
                t.error = None;
                t.declined = false;
                let id = t.next_id();
                t.next += 1;
                Ok(id)
            },
            |_| {},
        );
        assert!(made.is_ok());
        assert_eq!((t.error.as_deref(), t.declined), (Some("mine"), true));
    }

    /// Terminals a computer created that ended hold none of its slots: a
    /// headless host whose terminals are opened and exited over and over
    /// keeps taking new ones.
    #[test]
    fn ended_terminals_hold_no_slots() {
        let mut t = Terminal::default();
        let mut spawns = 0;
        for n in 0..=CREATED_PER_DEVICE {
            let id = create(&mut t, &created(&format!("c{n}"), "/p"), &mut spawns, None)
                .unwrap_or_else(|e| panic!("create {n}: {e}"));
            t.tabs.iter_mut().find(|term| term.id == id).unwrap().exited = Some(Some(0));
        }
        assert_eq!(spawns as usize, CREATED_PER_DEVICE + 1);
        // Ended, its computer's view gone: it goes when the round settles,
        // not parked.
        let id = t.tabs[0].id.clone();
        t.parked.retain(|p| *p != id);
        t.note_shown(&shown(&[], &[id.as_str()], Some(&[])));
        let (_, round) = t.note_shown(&shown(&[], &[], Some(&[])));
        let (close, _) = t.settle(round.unwrap(), &shown(&[], &[], Some(&[])));
        assert!(close.contains(&id), "{close:?}");
        assert!(!t.parked.contains(&id));
    }

    /// A computer's terminal that ends while its pane there shows it stays
    /// (with its final screen); once that pane goes, it goes.
    #[test]
    fn an_ended_terminal_shown_elsewhere_stays_until_its_pane_goes() {
        let mut t = Terminal::default();
        let mut spawns = 0;
        let id = create(&mut t, &created("c", "/p"), &mut spawns, None).unwrap();
        let there = shown(&[], &[id.as_str()], Some(&[]));
        t.note_shown(&there);
        assert!(!t.exited(&id, Some(0), &there), "shown: stays");
        assert!(t.tabs.iter().any(|term| term.id == id && term.exited.is_some()));
        // Its pane goes: it goes.
        let gone = shown(&[], &[], Some(&[]));
        t.note_shown(&gone);
        assert_eq!(t.ended_unshown(&gone), [id.clone()]);
        // Not while the layout isn't known.
        assert!(t.ended_unshown(&shown(&[], &[], None)).is_empty());
        // One that ends with no pane showing it goes at once.
        let other = create(&mut t, &created("d", "/p"), &mut spawns, None).unwrap();
        assert!(t.exited(&other, Some(0), &shown(&[], &[], Some(&[]))));
    }

    /// Live creates reserve their outcome: with the total full of recent
    /// tombstones and live terminals together, a new create is refused, so
    /// the caps hold when those terminals end.
    #[test]
    fn live_creates_count_toward_the_tombstone_caps() {
        let mut t = Terminal::default();
        for n in 0..TOMBSTONES - 1 {
            let mut theirs = created(&format!("c{n}"), "/p");
            theirs.device = format!("dev-{}", n % 9);
            t.bury(&theirs, 1000);
        }
        let mut spawns = 0;
        let mut live = created("live", "/p");
        live.device = "dev-live".into();
        assert!(create(&mut t, &live, &mut spawns, None).is_ok());
        let mut new = created("new", "/p");
        new.device = "dev-new".into();
        assert_eq!(t.create_step(&new, 1000), CreateStep::Refuse(CREATE_BUSY));
        // Per device too.
        let mut t = Terminal::default();
        for n in 0..TOMBSTONES_PER_DEVICE - 1 {
            t.bury(&created(&format!("c{n}"), "/p"), 1000);
        }
        assert!(create(&mut t, &created("live", "/p"), &mut spawns, None).is_ok());
        assert_eq!(t.create_step(&created("next", "/p"), 1000), CreateStep::Refuse(CREATE_BUSY));
    }

    /// Ended terminals still shown keep their outcome reserved: closing
    /// many of them, long after they ended, near the caps, stays within
    /// the caps.
    #[test]
    fn closing_long_shown_ended_terminals_stays_within_the_caps() {
        let mut t = Terminal::default();
        let shells = 10;
        for n in 0..TOMBSTONES_PER_DEVICE - shells {
            t.bury(&created(&format!("old{n}"), "/p"), 1000);
        }
        let mut spawns = 0;
        for n in 0..shells {
            let id = create(&mut t, &created(&format!("c{n}"), "/p"), &mut spawns, None).unwrap();
            t.tabs.iter_mut().find(|term| term.id == id).unwrap().exited = Some(Some(0));
        }
        // Ended but shown: still reserved, so no room for another.
        assert_eq!(t.create_step(&created("more", "/p"), 1000), CreateStep::Refuse(CREATE_BUSY));
        // Their panes close much later, all inside the old ones' window.
        let later = 1000 + RETRY_SECS - 1;
        // As `close` does: the tab goes, its outcome is buried.
        for created in std::mem::take(&mut t.tabs).into_iter().filter_map(|term| term.created_by) {
            t.bury(&created, later);
        }
        let recent = t.tombstones.iter().filter(|s| later - s.ended_at < RETRY_SECS).count();
        assert_eq!(recent, TOMBSTONES_PER_DEVICE);
        // The same for the total.
        let mut t = Terminal::default();
        for n in 0..TOMBSTONES - shells {
            let mut theirs = created(&format!("old{n}"), "/p");
            theirs.device = format!("dev-{}", 2 + n % 9);
            t.bury(&theirs, 1000);
        }
        for n in 0..shells {
            let id = create(&mut t, &created(&format!("c{n}"), "/p"), &mut spawns, None).unwrap();
            t.tabs.iter_mut().find(|term| term.id == id).unwrap().exited = Some(Some(0));
        }
        let mut other = created("more", "/p");
        other.device = "dev-new".into();
        assert_eq!(t.create_step(&other, 1000), CreateStep::Refuse(CREATE_BUSY));
        // Running shells alone count toward the 32: these ended ones don't.
        assert!(t.tabs.iter().all(|term| term.exited.is_some()));
    }

    #[test]
    fn two_fresh_runs_never_share_an_id() {
        // Whatever the clock says, two runs' ids differ.
        assert_ne!(fresh_boot(), fresh_boot());
        let (a, b) = (
            Terminal { boot: fresh_boot(), ..Terminal::default() },
            Terminal { boot: fresh_boot(), ..Terminal::default() },
        );
        assert_ne!(a.next_id(), b.next_id());
    }

    #[test]
    fn ids_name_the_hosts_run() {
        let mut t = Terminal { boot: "abc".into(), next: 4, ..Terminal::default() };
        assert_eq!(t.next_id(), "term-abc-4");
        // After a cold start the run differs, so an old layout's term-abc-4
        // never names a new shell.
        t.boot = "abd".into();
        assert_ne!(t.next_id(), "term-abc-4");
    }

    #[test]
    fn a_device_gets_32_terminals_and_a_refused_capability_leaves_no_record() {
        let mut t = Terminal::default();
        let mut spawns = 0;
        for n in 0..CREATED_PER_DEVICE {
            create(&mut t, &created(&format!("c{n}"), "/p"), &mut spawns, None).unwrap();
        }
        assert_eq!(
            create(&mut t, &created("c33", "/p"), &mut spawns, None),
            Err(CREATE_FULL.into())
        );
        let mut other = created("x", "/p");
        other.device = "dev-2".into();
        assert!(create(&mut t, &other, &mut spawns, None).is_ok(), "per device");
        let mut t = Terminal::default();
        let refused =
            create(&mut t, &created("c1", "/p"), &mut spawns, Some(SpawnError::Permission));
        assert_eq!(refused, Err(CREATE_NOT_ALLOWED.into()));
        assert!(t.tabs.is_empty() && t.pending_creates.is_empty() && t.tombstones.is_empty());
    }

    #[test]
    fn a_terminal_a_computer_showed_is_parked_when_its_view_goes() {
        let mut t = with_terms(&["term-1", "term-2"]);
        // A paired computer's desktop view shows term-1 (the host pins it);
        // a phone shows term-2 (phones don't pin: they only watch).
        assert!(t.pin("term-1", "dev-1"));
        assert!(!t.pin("term-1", "dev-1"), "once");
        assert!(!t.pin("term-9", "dev-1"), "not ours");
        t.note_shown(&shown(&[], &["term-1", "term-2"], Some(&[])));
        // Both views go.
        let (_, round) = t.note_shown(&shown(&[], &[], Some(&[])));
        let round = round.unwrap();
        let (close, _) = t.settle(round, &shown(&[], &[], Some(&[])));
        assert_eq!(close, ids(&["term-2"]), "a phone's goes as before");
        // Pinned: parked, never due while no one shows it.
        let (_, round) = t.note_shown(&shown(&[], &[], Some(&[])));
        assert_eq!(round, None);
        // A reload (the session saved and read back) keeps it pinned.
        let saved = util::save(&t).unwrap();
        let mut back = util::restore::<Terminal>(Some(saved)).unwrap();
        // term-2 was closed meanwhile.
        back.tabs = t.tabs.iter().filter(|t| t.id == "term-1").cloned().collect();
        assert!(back.protected("term-1"));
        assert_eq!(back.note_shown(&shown(&[], &[], Some(&[]))).1, None);
        // Shown here then closed here: parked again, not ended.
        back.note_shown(&shown(&["term-1"], &[], Some(&[])));
        let (_, round) = back.note_shown(&shown(&[], &[], Some(&[])));
        let (close, _) = back.settle(round.unwrap(), &shown(&[], &[], Some(&[])));
        assert!(close.is_empty());
        assert!(back.tabs.iter().any(|t| t.id == "term-1"));
    }

    /// A stage-1 session's `computer_seen` becomes migrated pins, which
    /// only this computer's user ends.
    #[test]
    fn stage_one_computer_seen_migrates_to_pins() {
        let mut t = with_terms(&["term-1"]);
        t.computer_seen = ids(&["term-1"]);
        let mut back = reload(&t);
        back.migrate_seen();
        assert!(back.computer_seen.is_empty());
        assert_eq!(
            back.pins,
            [closing::Pin { process: "term-1".into(), device: closing::MIGRATED.into() }]
        );
        // Unpairing every device leaves it.
        back.keep_devices(&[]);
        assert!(back.protected("term-1"));
        // Saved again, it comes back as the same pin, not another.
        let mut again = util::restore::<Terminal>(Some(back.session())).unwrap();
        again.migrate_seen();
        assert_eq!(again.pins, back.pins);
    }

    #[test]
    fn closing_hidden_terminals_ends_parked_ones_too() {
        let mut t = with_terms(&["term-1"]);
        t.pin("term-1", "dev-1");
        t.parked.push("term-1".into());
        // Parked ones are hidden, and close.
        assert_eq!(t.hidden(&shown(&[], &[], Some(&[]))), ids(&["term-1"]));
        // Shown on another computer: kept.
        assert!(t.hidden(&shown(&[], &["term-1"], Some(&[]))).is_empty());
    }

    #[test]
    fn a_closed_pane_ends_its_terminal_unless_kept_or_parked() {
        let mut t = with_terms(&["term-1", "term-2", "term-3", "term-4"]);
        // Never shown yet (a pane still mounting): not gone.
        assert_eq!(t.note_shown(&shown(&[], &[], Some(&[]))), (false, None));
        let all = ["term-1", "term-2", "term-3", "term-4"];
        assert_eq!(t.note_shown(&shown(&all, &[], Some(&[]))), (true, None));
        assert_eq!(t.seen, ids(&all));
        // term-1's pane closed; term-2 is only in a pane's Back history;
        // term-3 is on a phone; term-4 was hidden by "Toggle terminal".
        t.parked.push("term-4".into());
        let now = shown(&[], &["term-3"], Some(&["term-2"]));
        let (_, round) = t.note_shown(&now);
        let round = round.expect("term-1 went missing");
        assert_eq!(t.due(round, &now), ids(&["term-1"]));
        // Until the layout says what it keeps, nothing is due.
        assert!(t.due(round, &shown(&[], &["term-3"], None)).is_empty());
    }

    #[test]
    fn a_terminal_back_for_a_moment_starts_a_new_wait() {
        let mut t = with_terms(&["term-1"]);
        t.note_shown(&shown(&["term-1"], &[], Some(&[])));
        let gone = shown(&[], &[], Some(&[]));
        let first = t.note_shown(&gone).1.unwrap();
        // Back (a workspace switch), then gone again in a later frame: the
        // first round's timer mustn't end it.
        t.note_shown(&shown(&["term-1"], &[], Some(&[])));
        let second = t.note_shown(&gone).1.unwrap();
        assert_ne!(first, second);
        assert!(t.due(first, &gone).is_empty());
        assert_eq!(t.due(second, &gone), ids(&["term-1"]));
        // Still missing: no new round.
        assert_eq!(t.note_shown(&gone).1, None);
    }

    #[test]
    fn only_this_mac_unparks_a_terminal() {
        let mut t = with_terms(&["term-1"]);
        t.note_shown(&shown(&["term-1"], &[], Some(&[])));
        t.parked.push("term-1".into());
        // A phone opens it and goes back: still parked, never due.
        t.note_shown(&shown(&[], &["term-1"], Some(&[])));
        assert_eq!(t.parked, ids(&["term-1"]));
        assert_eq!(t.note_shown(&shown(&[], &[], Some(&[]))).1, None);
        // Shown here: unparked, and its pane closing ends it.
        t.note_shown(&shown(&["term-1"], &[], Some(&[])));
        assert!(t.parked.is_empty());
        assert!(t.note_shown(&shown(&[], &[], Some(&[]))).1.is_some());
    }

    #[test]
    fn forgotten_terminals_leave_seen_and_parked() {
        let mut t = with_terms(&["term-1"]);
        t.seen = ids(&["term-1", "term-9"]);
        t.parked = ids(&["term-9"]);
        assert_eq!(t.note_shown(&shown(&["term-1"], &[], Some(&[]))), (true, None));
        assert_eq!(t.seen, ids(&["term-1"]));
        assert!(t.parked.is_empty());
    }

    #[test]
    fn toggle_reuses_exact_checkout_live_terminal_only() {
        let mut t = Terminal {
            tabs: vec![
                term("term-0", "/repo", None),
                term("term-1", "/repo/.hal/worktrees/wt1", None),
                term("term-2", "/repo", Some(Some(0))),
                term("term-3", "/repo/", None),
            ],
            ..Terminal::default()
        };
        // Active is a sibling worktree: toggling in `/repo` must NOT reuse it
        // and must NOT reuse exited `term-2`; picks most recent live `/repo` (`term-3`).
        t.note_active("term-1");
        assert_eq!(t.pick_toggle_target("/repo").as_deref(), Some("term-3"));

        // Focusing `term-0` makes it preferred over newer `term-3` for `/repo`.
        t.note_active("term-0");
        assert_eq!(t.pick_toggle_target("/repo").as_deref(), Some("term-0"));

        // Switching active to sibling worktree `term-1` still remembers `term-0`
        // as the most recently focused live terminal for `/repo`.
        t.note_active("term-1");
        assert_eq!(t.pick_toggle_target("/repo").as_deref(), Some("term-0"));

        // A second sibling worktree has no matching live terminal -> None (start new).
        assert_eq!(t.pick_toggle_target("/repo/.hal/worktrees/wt2"), None);

        // If the only matching terminal has exited -> None (start new).
        t.tabs = vec![term("term-2", "/repo", Some(Some(0)))];
        t.active = Some("term-2".into());
        assert_eq!(t.pick_toggle_target("/repo"), None);
    }

    #[test]
    fn pending_launch_keeps_captured_cwd_and_avoids_focus_steal_in_background() {
        let mut t = Terminal::default();
        t.tabs.push(term("term-ws2", "/ws2/app", None));
        t.note_active("term-ws2");

        // Launcher A opened in Workspace 1 (`view = 10`, `cwd = "/ws1/repo"`),
        // then learned its slot `"pane-3"` from `ViewsChanged`.
        t.pending_launches.push(PendingLaunch {
            view: Some(10),
            slot: None,
            cwd: "/ws1/repo".into(),
        });
        t.sync_pending_views(&[view_entry(10, "pane-3", LAUNCHER)], &[]);
        assert_eq!(t.pending_launches[0].slot.as_deref(), Some("pane-3"));

        // User switches to Workspace 2: view 10 unmounts, `"terminal:new"` is now
        // offscreen, and Workspace 2 has an unfocused launcher B (`view = 22`,
        // `slot = "pane-7"`, `cwd = "/ws2/app"`).
        t.pending_launches.push(PendingLaunch {
            view: Some(22),
            slot: Some("pane-7".into()),
            cwd: "/ws2/app".into(),
        });
        let ws2_views =
            vec![view_entry(20, "pane-6", "terminal:term-ws2"), view_entry(22, "pane-7", LAUNCHER)];
        let offscreen = vec![LAUNCHER.to_owned()];

        // Permission granted while focused on `view = 20` (NOT launcher B).
        // Offscreen launcher A stays pending (spawns lazily on return); mounted
        // launcher B spawns without stealing focus or overwriting `active`.
        let mut spawned_cwds = Vec::new();
        let mut placements = Vec::new();
        let mut beside = Vec::new();
        let mut next_id = 100u64;
        t.resolve_pending_with(
            &ws2_views,
            &offscreen,
            Some(20),
            |_, cwd| {
                spawned_cwds.push(cwd.to_owned());
                let id = format!("term-{next_id}");
                next_id += 1;
                Ok(id)
            },
            |placement, id| placements.push((placement, id.to_owned())),
            |id| beside.push(id.to_owned()),
        );

        assert_eq!(spawned_cwds, vec!["/ws2/app"]);
        assert_eq!(
            placements,
            vec![(
                LaunchPlacement::ReplaceInPane { slot: "pane-7".into(), focus: false },
                "term-100".into()
            )]
        );
        assert!(beside.is_empty());
        assert_eq!(t.focus_next, None);
        assert_eq!(t.active.as_deref(), Some("term-ws2"));
        assert_eq!(t.pending_launches.len(), 1);
        assert_eq!(t.pending_launches[0].slot.as_deref(), Some("pane-3"));
        assert_eq!(t.pending_launches[0].cwd, "/ws1/repo");

        // When user switches back to Workspace 1 (`view = 42` in `"pane-3"`),
        // `launch_with` spawns launcher A in its captured `"/ws1/repo"` (even
        // if `default_cwd` would return another folder) and places it in `"pane-3"`.
        spawned_cwds.clear();
        placements.clear();
        let ws1_return = vec![view_entry(42, "pane-3", LAUNCHER)];
        let (launched_id, save) = t.launch_with(
            42,
            &ws1_return,
            Some(42),
            || "/should-not-be-used".into(),
            || CapabilityState::Allowed,
            |_, cwd| {
                spawned_cwds.push(cwd.to_owned());
                let id = format!("term-{next_id}");
                next_id += 1;
                Ok(id)
            },
            |placement, id| placements.push((placement, id.to_owned())),
        );
        assert!(save);
        assert_eq!(launched_id, "term-101");
        assert_eq!(spawned_cwds, vec!["/ws1/repo"]);
        assert_eq!(
            placements,
            vec![(
                LaunchPlacement::ReplaceInPane { slot: "pane-3".into(), focus: true },
                "term-101".into()
            )]
        );
        assert_eq!(t.focus_next.as_deref(), Some("term-101"));
        assert_eq!(t.active.as_deref(), Some("term-101"));
        assert!(t.pending_launches.is_empty());

        // Focused launcher in Workspace 2 gets `"focus"` and `focus_next`.
        t.pending_launches.push(PendingLaunch {
            view: Some(30),
            slot: Some("pane-8".into()),
            cwd: "/ws2/app".into(),
        });
        let ws2_views_focused = vec![view_entry(30, "pane-8", LAUNCHER)];
        placements.clear();
        spawned_cwds.clear();
        t.resolve_pending_with(
            &ws2_views_focused,
            &[],
            Some(30),
            |_, cwd| {
                spawned_cwds.push(cwd.to_owned());
                let id = format!("term-{next_id}");
                next_id += 1;
                Ok(id)
            },
            |placement, id| placements.push((placement, id.to_owned())),
            |id| beside.push(id.to_owned()),
        );
        assert_eq!(spawned_cwds, vec!["/ws2/app"]);
        assert_eq!(
            placements,
            vec![(
                LaunchPlacement::ReplaceInPane { slot: "pane-8".into(), focus: true },
                "term-102".into()
            )]
        );
        assert_eq!(t.focus_next.as_deref(), Some("term-102"));
        assert_eq!(t.active.as_deref(), Some("term-102"));
    }

    #[test]
    fn closed_pane_while_another_launcher_is_offscreen_never_spawns_orphan_shell() {
        let mut t = Terminal::default();
        // Launcher A (`pane-3`, `/ws1`) and Launcher B (`pane-7`, `/ws2`) both wait.
        t.pending_launches.push(PendingLaunch {
            view: None,
            slot: Some("pane-3".into()),
            cwd: "/ws1".into(),
        });
        t.pending_launches.push(PendingLaunch {
            view: None,
            slot: Some("pane-7".into()),
            cwd: "/ws2".into(),
        });

        // User closed pane-3, while pane-7 is still offscreen so `offscreen`
        // still contains `"terminal:new"`. Permission is granted in Workspace 3.
        let mut spawned = Vec::new();
        let mut placements = Vec::new();
        t.resolve_pending_with(
            &[],
            &[LAUNCHER.to_owned()],
            None,
            |_, cwd| {
                spawned.push(cwd.to_owned());
                Ok("term-orphan".into())
            },
            |p, id| placements.push((p, id.to_owned())),
            |_| unreachable!("no pending_opening"),
        );
        // Neither offscreen entry spawns prematurely -> zero orphan shells!
        assert!(spawned.is_empty());
        assert!(placements.is_empty());
        assert!(t.tabs.is_empty());

        // User switches back to Workspace 2: only B (`pane-7`) mounts and spawns.
        let ws2_views = vec![view_entry(55, "pane-7", LAUNCHER)];
        let (id, save) = t.launch_with(
            55,
            &ws2_views,
            Some(55),
            || unreachable!("uses captured cwd"),
            || CapabilityState::Allowed,
            |_, cwd| {
                spawned.push(cwd.to_owned());
                Ok("term-b".into())
            },
            |p, id| placements.push((p, id.to_owned())),
        );
        assert!(save);
        assert_eq!(id, "term-b");
        assert_eq!(spawned, vec!["/ws2"]);
        assert_eq!(
            placements,
            vec![(
                LaunchPlacement::ReplaceInPane { slot: "pane-7".into(), focus: true },
                "term-b".into()
            )]
        );

        // Now no launcher remains offscreen; ViewsChanged prunes dead pane-3.
        t.sync_pending_views(&[], &[]);
        assert!(t.pending_launches.is_empty());
        assert_eq!(t.tabs.len(), 1);
        assert_eq!(t.tabs[0].cwd, "/ws2");
    }

    #[test]
    fn launch_with_rebinds_slot_and_respects_waiting_or_declined_capability() {
        for cap in [CapabilityState::Waiting, CapabilityState::Declined] {
            let mut t = Terminal::default();
            t.pending_launches.push(PendingLaunch {
                view: None,
                slot: Some("pane-3".into()),
                cwd: "/ws1".into(),
            });

            // Returning launcher in `"pane-3"` rebinds view id without spawning.
            let ws1_views = vec![view_entry(42, "pane-3", LAUNCHER)];
            let (id, save) = t.launch_with(
                42,
                &ws1_views,
                Some(42),
                || unreachable!("rebinds existing slot"),
                || cap,
                |_, _| unreachable!("must not spawn while Waiting/Declined"),
                |_, _| unreachable!(),
            );
            assert!(id.is_empty());
            assert!(!save);
            assert_eq!(t.pending_launches.len(), 1);
            assert_eq!(t.pending_launches[0].view, Some(42));
            assert_eq!(t.pending_launches[0].cwd, "/ws1");

            // A brand-new launcher in `"pane-9"` records its own captured cwd
            // without re-invoking spawn while Waiting/Declined.
            let ws2_views = vec![view_entry(50, "pane-9", LAUNCHER)];
            let (id, save) = t.launch_with(
                50,
                &ws2_views,
                Some(50),
                || "/ws2".into(),
                || cap,
                |_, _| unreachable!("must not spawn while Waiting/Declined"),
                |_, _| unreachable!(),
            );
            assert!(id.is_empty());
            assert!(save);
            assert_eq!(t.pending_launches.len(), 2);
            assert_eq!(t.pending_launches[1].slot.as_deref(), Some("pane-9"));
            assert_eq!(t.pending_launches[1].cwd, "/ws2");
        }

        // Duplicate interim entry racing with an existing offscreen slot:
        // `sync_pending_views` preserves the original slot's captured cwd.
        let mut t = Terminal::default();
        t.pending_launches.push(PendingLaunch {
            view: None,
            slot: Some("pane-3".into()),
            cwd: "/ws1-original".into(),
        });
        t.pending_launches.push(PendingLaunch {
            view: Some(42),
            slot: None,
            cwd: "/ws1-interim".into(),
        });
        t.sync_pending_views(&[view_entry(42, "pane-3", LAUNCHER)], &[]);
        assert_eq!(t.pending_launches.len(), 1);
        assert_eq!(t.pending_launches[0].view, Some(42));
        assert_eq!(t.pending_launches[0].cwd, "/ws1-original");

        // `pending_error_opening` prevents an immediate retry on the error view.
        let mut t = Terminal { pending_error_opening: true, ..Terminal::default() };
        let (id, save) = t.launch_with(
            60,
            &[view_entry(60, "pane-5", LAUNCHER)],
            Some(60),
            || unreachable!("error opening must not resolve cwd"),
            || CapabilityState::Allowed,
            |_, _| unreachable!("error opening must not spawn"),
            |_, _| unreachable!(),
        );
        assert!(id.is_empty());
        assert!(!save);
        assert!(!t.pending_error_opening);
        assert_eq!(t.launched.get(&60).map(String::as_str), Some(""));
    }

    #[test]
    fn resolve_pending_with_handles_permission_failed_and_pending_opening() {
        // Permission still denied/waiting -> keeps both launcher and pending_opening.
        let mut t = Terminal::default();
        t.pending_launches.push(PendingLaunch {
            view: Some(10),
            slot: Some("pane-3".into()),
            cwd: "/ws1".into(),
        });
        t.pending_opening = Some("/ws2".into());
        let views = vec![view_entry(10, "pane-3", LAUNCHER)];
        t.resolve_pending_with(
            &views,
            &[],
            Some(10),
            |_, _| Err(SpawnError::Permission),
            |_, _| unreachable!(),
            |_| unreachable!(),
        );
        assert_eq!(t.pending_launches.len(), 1);
        assert_eq!(t.pending_opening.as_deref(), Some("/ws2"));

        // Non-permission spawn failure -> drops both and records empty launched for view.
        t.resolve_pending_with(
            &views,
            &[],
            Some(10),
            |_, _| Err(SpawnError::Failed),
            |_, _| unreachable!(),
            |_| unreachable!(),
        );
        assert!(t.pending_launches.is_empty());
        assert_eq!(t.pending_opening, None);
        assert_eq!(t.launched.get(&10).map(String::as_str), Some(""));

        // `pending_opening` succeeds -> opens beside and focuses.
        t.pending_opening = Some("/ws3".into());
        let mut beside = Vec::new();
        t.resolve_pending_with(
            &[],
            &[],
            None,
            |_, cwd| {
                assert_eq!(cwd, "/ws3");
                Ok("term-open".into())
            },
            |_, _| unreachable!(),
            |id| beside.push(id.to_owned()),
        );
        assert_eq!(t.pending_opening, None);
        assert_eq!(beside, vec!["term-open"]);
        assert_eq!(t.active.as_deref(), Some("term-open"));
        assert_eq!(t.focus_next.as_deref(), Some("term-open"));
    }

    #[test]
    fn sync_pending_views_rebinds_returning_slot_and_drops_closed_launchers() {
        let mut t = Terminal::default();
        t.pending_launches.push(PendingLaunch {
            view: Some(10),
            slot: Some("pane-3".into()),
            cwd: "/ws1/repo".into(),
        });
        // Switch away to Workspace 2 (launcher stays offscreen).
        t.sync_pending_views(&[], &[LAUNCHER.to_owned()]);
        assert_eq!(t.pending_launches.len(), 1);
        assert_eq!(t.pending_launches[0].view, None);
        assert_eq!(t.pending_launches[0].slot.as_deref(), Some("pane-3"));

        // Switch back to Workspace 1: fresh view id 42 binds to `"pane-3"`.
        t.sync_pending_views(&[view_entry(42, "pane-3", LAUNCHER)], &[]);
        assert_eq!(t.pending_launches[0].view, Some(42));

        // Close the launcher pane (neither on screen nor offscreen): pruned.
        t.sync_pending_views(&[], &[]);
        assert!(t.pending_launches.is_empty());
    }

    #[test]
    fn identical_process_titles_do_not_trigger_save_session() {
        let mut t = Terminal::default();
        t.tabs.push(Term {
            id: "term-1".into(),
            title: Some("zsh".into()),
            cwd: "/repo".into(),
            exited: None,
            created_by: None,
        });
        let mut saves = 0usize;
        for _ in 0..100 {
            if t.set_process_title("term-1", "zsh".into()) {
                saves += 1;
            }
        }
        assert_eq!(saves, 0);
        // A changed title triggers a save, then repeats do not.
        assert!(t.set_process_title("term-1", "cargo test".into()));
        assert!(!t.set_process_title("term-1", "cargo test".into()));
        // Blank title clears it once, then repeats do not.
        assert!(t.set_process_title("term-1", "   ".into()));
        assert!(!t.set_process_title("term-1", String::new()));
    }

    #[test]
    fn prune_view_caches_drops_closed_views() {
        let mut t = Terminal::default();
        t.elsewhere.insert(10, false);
        t.elsewhere.insert(20, true);
        t.narrowed_views.insert(10);
        t.narrowed_views.insert(20);
        t.prune_view_caches(&[view_entry(10, "pane-1", "terminal:term-1")], &[]);
        assert_eq!(t.elsewhere.get(&10), Some(&false));
        assert!(!t.elsewhere.contains_key(&20));
        assert!(t.narrowed_views.contains(&10));
        assert!(!t.narrowed_views.contains(&20));
    }
}
