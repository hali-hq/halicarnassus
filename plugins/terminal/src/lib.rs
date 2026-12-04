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

use std::collections::BTreeMap;

use hal_sdk::{
    interests::{self, Interest, Topic},
    panes::KEPT_CHANNEL,
    workspace, *,
};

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
/// Session-state key for the terminal list.
const STATE_KEY: &str = "tabs";
/// Settings, saved with `host::kv_*`: the shell command (empty: the login
/// shell) and the font size in px.
const SHELL_KEY: &str = "shell";
const FONT_KEY: &str = "font-size";
const SHELL_INPUT: &str = "shell";
/// Shown when the user tries to open an interactive terminal in a remote
/// workspace (thread or project on another computer).
const REMOTE_UNAVAILABLE: &str =
    "This workspace is on another computer: a terminal there isn't available.";
/// Font sizes offered in Settings; the host's default is 12.5.
const FONT_SIZES: [f32; 6] = [11., 12., 12.5, 13., 14., 16.];
const DEFAULT_FONT_SIZE: f32 = 12.5;

#[derive(Default, Clone)]
struct Term {
    /// The process id.
    id: String,
    /// Set by the program (OSC 0/2).
    title: Option<String>,
    cwd: String,
    /// Once the process exited: its code (`None` if killed by a signal).
    /// Not persisted; re-read from the host.
    exited: Option<Option<i32>>,
}
persist!(Term { id, title, cwd });

/// A terminal as the catalog lists it: id, title and exit state.
type Published = (String, String, Option<Option<i32>>);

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
struct Terminal {
    /// The terminals, oldest first (saved as `tabs`, their name from when
    /// this plugin drew them as tabs).
    tabs: Vec<Term>,
    /// The terminal interacted with or focused last (never mutated from
    /// `render` draw order).
    active: Option<String>,
    /// Most-recently-focused/created terminal ids, oldest first (last = newest).
    recent: Vec<String>,
    /// Next process number (ids are "term-<n>").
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
    /// them again.
    parked: Vec<String>,
    /// Seen terminals no pane shows now, with the [`REAP`] round that ends
    /// them if they're still gone when it fires. Not saved.
    missing: BTreeMap<String, u64>,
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
}
persist!(Terminal {
    tabs,
    active,
    recent,
    next,
    closing,
    seen,
    parked,
    pending_launches,
    pending_opening
});

fn codex_login_args(args: &[String]) -> bool {
    let Some((title, command)) = args.split_first() else { return false };
    title == "Codex login"
        && match command {
            [env, codex, login] => env == "/usr/bin/env" && codex == "codex" && login == "login",
            [env, codex, login, device] => {
                env == "/usr/bin/env"
                    && codex == "codex"
                    && login == "login"
                    && device == "--device-auth"
            }
            _ => false,
        }
}

/// `hal.claude`'s Reset: Claude Code's own `/limit-reset` screen, which asks
/// before it spends a grant, in the default config folder or an absolute one.
fn claude_limit_reset_args(args: &[String]) -> bool {
    let Some((title, command)) = args.split_first() else { return false };
    let folder = |assign: &str| {
        assign
            .strip_prefix("CLAUDE_CONFIG_DIR=")
            .is_some_and(|dir| dir.starts_with('/') && !dir.chars().any(char::is_control))
    };
    title == "Claude limit reset"
        && match command {
            [env, rest @ ..] if env == "/usr/bin/env" => match rest {
                [claude, reset] => claude == "claude" && reset == "/limit-reset",
                [unset, var, claude, reset] => {
                    unset == "-u"
                        && var == "CLAUDE_CONFIG_DIR"
                        && claude == "claude"
                        && reset == "/limit-reset"
                }
                [assign, claude, reset] => {
                    folder(assign) && claude == "claude" && reset == "/limit-reset"
                }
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
        util::save(self)
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        self.attach();
        if view.surface == "settings" {
            return self.settings(highlighted_setting(view).as_deref());
        }
        let id = Ref::of(view)
            .and_then(|r| r.id_of(Ref::TERMINAL).map(str::to_owned))
            .unwrap_or_default();
        // Another device's view of the launcher: no shell here that it
        // can't type into (its terminals are read-only until T-w0ki).
        if id == "new" && hal_sdk::remote::mounted_elsewhere(view) {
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
        let id = if id == "new" { self.launch(view.id) } else { id };
        self.take_focus(view.id, &id);
        self.single(view.id, &id)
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
        // Provider sign-in and Claude's limit reset run locally on this Mac
        // (they don't operate on a remote project's files), so fall back to
        // home_dir() when invoked while viewing a remote workspace.
        let cwd = run_command_cwd(default_cwd(), home_dir);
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
        self.tabs.push(Term { id: id.clone(), title, cwd, exited: None });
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
            // A new shell in a pane of its own.
            "new-terminal" => self.new_terminal(),
            // Hide the terminal panes on screen, or bring back a live terminal
            // for this exact checkout (starting a new one if none matches).
            "toggle" => {
                let shown: Vec<String> = host::views()
                    .into_iter()
                    .filter(|v| v.plugin == ID && v.surface == "single")
                    .map(|v| v.reference)
                    .collect();
                if !shown.is_empty() {
                    for reference in shown {
                        if let Some(id) = Ref::parse(&reference)
                            .and_then(|r| r.id_of(Ref::TERMINAL).map(str::to_owned))
                            && id != "new"
                            && !self.parked.contains(&id)
                        {
                            self.parked.push(id);
                        }
                        host::close(&reference);
                    }
                    self.save_session();
                } else {
                    match default_cwd() {
                        Ok(cwd) => {
                            if let Some(id) = self.pick_toggle_target(&cwd) {
                                self.note_active(&id);
                                self.focus_next = Some(id.clone());
                                host::open(&Ref::terminal(id).as_string(), Placement::Beside);
                            } else {
                                self.new_terminal_in(cwd);
                            }
                        }
                        Err(err) => {
                            self.error = Some(err);
                            self.pending_error_opening = true;
                            host::open(LAUNCHER, Placement::Beside);
                        }
                    }
                }
            }
            // A pane whose terminal was closed (or never started): a new
            // one, in that pane.
            "new-here" => match default_cwd() {
                Ok(cwd) => match self.open_term(cwd.clone(), true) {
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
                },
                Err(err) => self.error = Some(err),
            },
            "close" => self.close(arg),
            "close-hidden" => {
                // Kept for Back counts as hidden here.
                let shown = Shown::read();
                let hidden: Vec<String> = self
                    .tabs
                    .iter()
                    .filter(|t| !shown.here.contains(&t.id) && !shown.elsewhere.contains(&t.id))
                    .map(|t| t.id.clone())
                    .collect();
                for id in hidden {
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
                self.forget_launched();
                self.track_shown();
            }
            HostEvent::ViewsChanged => {
                self.track_shown();
                // If a command opened LAUNCHER only to display an error and
                // revealed an existing launcher instead of mounting a new one,
                // don't leave this flag stuck for the next brand-new launcher.
                self.pending_error_opening = false;
                let views = host::views();
                self.forget_launched();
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
                if let Some(term) = self.tabs.iter_mut().find(|t| t.id == id) {
                    term.exited = Some(code);
                } else {
                    // A closed terminal's process finally exited.
                    host::process_forget(&id);
                    self.closing.retain(|c| c != &id);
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
                if let Some(term) = self.tabs.iter_mut().find(|t| t.id == id) {
                    term.title = (!title.trim().is_empty()).then_some(title);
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
                (t.id.clone(), title, t.exited)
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
            .chain(now.iter().zip(&self.tabs).map(|((id, title, exited), term)| CatalogEntry {
                reference: Ref::terminal(id.clone()).as_string(),
                title: title.clone(),
                icon: Some("terminal".into()),
                detail: Some(term.cwd.clone()),
                busy: exited.is_none(),
                status: exited.map(exit_status),
                keywords: Vec::new(),
                resolves_in_place: false,
            }))
            .collect();
        host::publish_catalog(&entries);
        self.published = Some(now);
    }

    /// "New terminal" (ctrl-~): a shell in a new pane beside. If it can't
    /// start yet, the launcher opens there instead and says why.
    fn new_terminal(&mut self) {
        match default_cwd() {
            Ok(cwd) => self.new_terminal_in(cwd),
            Err(err) => {
                self.error = Some(err);
                self.pending_error_opening = true;
                host::open(LAUNCHER, Placement::Beside);
            }
        }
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
    /// Forget the launchers no view shows any more: this window's, and
    /// those other devices mounted (`all_views`).
    fn forget_launched(&mut self) {
        if !self.launched.is_empty() {
            let views = hal_sdk::panes::all_views();
            self.launched.retain(|view, _| views.iter().any(|v| v.id == *view));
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
    #[allow(clippy::too_many_arguments)]
    fn launch_with(
        &mut self,
        view: u64,
        views: &[ViewEntry],
        focused_view: Option<u64>,
        cwd_fn: impl FnOnce() -> Result<String, String>,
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
        let cwd = match cwd_fn() {
            Ok(cwd) => cwd,
            Err(err) => {
                self.error = Some(err);
                self.launched.insert(view, String::new());
                return (String::new(), false);
            }
        };
        if !self.pending_launches.is_empty()
            && matches!(cap_fn(), CapabilityState::Waiting | CapabilityState::Declined)
        {
            self.pending_launches.push(PendingLaunch { view: Some(view), slot, cwd });
            return (String::new(), true);
        }
        match spawn_fn(self, &cwd) {
            Ok(id) => {
                self.tabs.push(Term { id: id.clone(), title: None, cwd, exited: None });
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
                    self.tabs.push(Term { id: id.clone(), title: None, cwd, exited: None });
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
    fn single(&self, view: u64, id: &str) -> El {
        let waiting =
            id.is_empty() && (self.is_pending_view(view) || self.pending_opening.is_some());
        let body = match self.tabs.iter().find(|t| t.id == id) {
            Some(term) => self.terminal_body(term),
            // The permission bar says what's happening.
            None if id.is_empty() && waiting => div().flex_1(),
            None => div()
                .flex_1()
                .min_h_0()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(10.)
                .text_sm()
                .text_color("text-faint")
                .child(if id.is_empty() { "No terminal" } else { "This terminal was closed" })
                .child(primary_button("New terminal").on_click("new-here"))
                .child(text("ctrl-~").text_xs()),
        };
        div()
            .size_full()
            .flex_col()
            .bg("code-bg")
            .when_some(self.error.clone(), |d, err| d.child(error_bar(&err)))
            .when(waiting && id.is_empty(), |d| d.child(self.permission_bar()))
            .child(body)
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
            self.tabs = saved.tabs;
            self.active = saved.active;
            self.recent = saved.recent;
            self.next = saved.next;
            self.closing = saved.closing;
        }
        let processes: Vec<ProcessInfo> = host::processes().into_iter().filter(|p| p.pty).collect();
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
        let highest =
            processes.iter().filter_map(|p| p.id.strip_prefix("term-")?.parse::<u64>().ok()).max();
        if let Some(n) = highest {
            self.next = self.next.max(n + 1);
        }
        let tabs = &self.tabs;
        let live = |id: &String| tabs.iter().any(|t| &t.id == id);
        self.recent.retain(live);
        self.seen.retain(live);
        self.parked.retain(live);
        if !self.active.as_ref().is_some_and(|a| self.tabs.iter().any(|t| &t.id == a)) {
            self.active =
                self.recent.last().cloned().or_else(|| self.tabs.last().map(|t| t.id.clone()));
        }
        self.save_session();
        // A terminal whose pane closed while the plugin was away (reloading).
        self.track_shown();
    }

    fn save_session(&mut self) {
        host::state_set(STATE_KEY, util::save(self).as_deref());
    }

    fn spawn(&mut self, cwd: &str) -> Result<String, SpawnError> {
        let command = self.shell.split_whitespace().map(str::to_owned).collect();
        self.spawn_command(cwd, command)
    }

    fn spawn_command(&mut self, cwd: &str, command: Vec<String>) -> Result<String, SpawnError> {
        let id = format!("term-{}", self.next);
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
        self.tabs.push(Term { id: id.clone(), title: None, cwd, exited: None });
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
        let (changed, arm) = self.note_shown(&Shown::read());
        if let Some(round) = arm {
            host::set_timer(REAP_AFTER_MS, &format!("{REAP}{round}"));
        }
        if changed {
            self.save_session();
        }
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
        let (seen, parked) = (&self.seen, &self.parked);
        let gone = |id: &String| seen.contains(id) && !shown.has(id) && !parked.contains(id);
        self.missing.retain(|id, _| gone(id));
        // Until the layout says what it keeps, nothing counts as gone.
        if shown.kept.is_none() {
            return (changed, None);
        }
        let mut arm = None;
        for id in seen.iter().filter(|id| gone(id)) {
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
            .filter(|(id, r)| **r == round && !shown.has(id) && !self.parked.contains(id))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// End the shells of terminals whose last pane closed (see
    /// [`Self::track_shown`]). Not while no layout is mounted: then every
    /// pane is gone only for the moment, and the next change looks again.
    fn reap(&mut self, round: u64) {
        if host::views().iter().any(|v| v.slot == "layout") {
            for id in self.due(round, &Shown::read()) {
                self.close(&id);
            }
        }
        self.missing.retain(|_, r| *r != round);
    }

    fn close(&mut self, id: &str) {
        let Some(ix) = self.tabs.iter().position(|t| t.id == id) else { return };
        let term = self.tabs.remove(ix);
        self.seen.retain(|s| s != id);
        self.parked.retain(|p| p != id);
        self.missing.remove(id);
        if term.exited.is_some() {
            host::process_forget(id);
        } else {
            host::process_kill(id, None);
            // Forgotten when it exits (see `on_host_event`).
            self.closing.push(id.to_owned());
        }
        self.recent.retain(|r| r != id);
        if self.active.as_deref() == Some(id) {
            self.active =
                self.recent.last().cloned().or_else(|| self.tabs.last().map(|t| t.id.clone()));
        }
        self.save_session();
    }

    /// A fresh shell in place of an exited one (under a new id, so the
    /// terminal starts from a clean screen), in the same pane.
    fn restart(&mut self, id: &str) {
        let Some(ix) = self.tabs.iter().position(|t| t.id == id) else { return };
        let cwd = self.tabs[ix].cwd.clone();
        let Ok(new_id) = self.spawn(&cwd) else { return };
        host::process_forget(id);
        self.tabs[ix] = Term { id: new_id.clone(), title: None, cwd, exited: None };
        // The pane switches to the new one: the old id going isn't a close.
        self.seen.retain(|s| s != id);
        self.parked.retain(|p| p != id);
        self.missing.remove(id);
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

    fn terminal_body(&self, term: &Term) -> El {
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
            .when_some(term.exited, |d, code| d.child(exited_bar(&term.id, code)))
    }
}

fn term_title(term: &Term) -> String {
    if let Some(title) = &term.title {
        return title.clone();
    }
    let name = term.cwd.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    if name.is_empty() { "Terminal".into() } else { name.to_owned() }
}

fn exited_bar(id: &str, code: Option<i32>) -> El {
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
        .child(button("Restart").on_click(action("restart", id)))
        .child(ghost_button("Close").on_click(action("close", id)))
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
        let mine = |views: Vec<ViewEntry>| -> Vec<String> {
            views.into_iter().filter(|v| v.plugin == ID).map(|v| v.reference).collect()
        };
        let mut here = mine(host::views());
        here.extend(host::offscreen());
        Shown {
            here: terminal_ids(&here),
            elsewhere: terminal_ids(&mine(host::phone_views())),
            kept: hal_sdk::panes::kept().as_deref().map(terminal_ids),
        }
    }

    fn has(&self, id: &String) -> bool {
        self.here.contains(id)
            || self.elsewhere.contains(id)
            || self.kept.as_ref().is_some_and(|k| k.contains(id))
    }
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

/// Resolve the default working directory for an interactive terminal from
/// workspace context `here`: remote workspaces are rejected rather than
/// falling back to local `$HOME`.
fn resolve_cwd(
    here: &workspace::Here,
    folder: impl FnOnce(&workspace::Here) -> Option<String>,
    fallback_home: impl FnOnce() -> String,
) -> Result<String, String> {
    if here.remote() {
        return Err(REMOTE_UNAVAILABLE.into());
    }
    Ok(folder(here).filter(|d| !d.is_empty()).unwrap_or_else(fallback_home))
}

/// Provider sign-in and Claude's limit reset run locally on this Mac, so fall
/// back to `fallback_home` when invoked from a remote workspace.
fn run_command_cwd(
    default: Result<String, String>,
    fallback_home: impl FnOnce() -> String,
) -> String {
    default.unwrap_or_else(|_| fallback_home())
}

/// The current workspace's checkout folder, else the home folder. A remote
/// thread or project has no folder here, and a terminal for it isn't one in
/// this computer's home folder either: `Err` says so.
fn default_cwd() -> Result<String, String> {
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
        let mut args =
            ["Codex login", "/usr/bin/env", "codex", "login"].map(str::to_string).to_vec();
        assert!(codex_login_args(&args));
        args.push("--device-auth".into());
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
        assert!(ok(&["/usr/bin/env", "claude", "/limit-reset"]));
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
        Term { id: id.into(), title: None, cwd: cwd.into(), exited }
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

    #[test]
    fn default_cwd_rejects_remote_workspaces_and_uses_local_or_home() {
        let remote_thread = workspace::Here::Thread("remote:srv1:t1".into());
        assert_eq!(
            resolve_cwd(
                &remote_thread,
                |_| unreachable!("remote never queries folder"),
                || { "/Users/me".into() }
            ),
            Err(REMOTE_UNAVAILABLE.into())
        );

        let remote_project = workspace::Here::Project("remote:srv1:/srv/app".into());
        assert_eq!(
            resolve_cwd(
                &remote_project,
                |_| unreachable!("remote never queries folder"),
                || { "/Users/me".into() }
            ),
            Err(REMOTE_UNAVAILABLE.into())
        );

        let local_wt = workspace::Here::Thread("t-wt".into());
        assert_eq!(
            resolve_cwd(
                &local_wt,
                |_| Some("/repo/.hal/worktrees/feat".into()),
                || "/Users/me".into(),
            ),
            Ok("/repo/.hal/worktrees/feat".into())
        );

        let local_project = workspace::Here::Project("/repo".into());
        assert_eq!(
            resolve_cwd(&local_project, |_| Some("/repo".into()), || "/Users/me".into()),
            Ok("/repo".into())
        );

        let empty = workspace::Here::Nothing;
        assert_eq!(resolve_cwd(&empty, |_| None, || "/Users/me".into()), Ok("/Users/me".into()));
    }

    #[test]
    fn provider_run_command_falls_back_to_home_from_remote_workspace() {
        assert_eq!(
            run_command_cwd(Err(REMOTE_UNAVAILABLE.into()), || "/Users/me".into()),
            "/Users/me"
        );
        assert_eq!(run_command_cwd(Ok("/repo".into()), || "/Users/me".into()), "/repo");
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
            || Ok("/should-not-be-used".into()),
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
                || Ok("/ws2".into()),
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
}
