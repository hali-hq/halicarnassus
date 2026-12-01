//! Terminals, each in a pane of its own (a `terminal:<id>` reference).
//! Each is a login shell on a PTY, owned by the host (so it keeps running
//! across hot reloads and crashes) and drawn by the native `terminal` node.
//! Pane tabs, the catalog and ⌘K list and switch between them; this plugin
//! has no tab bar of its own.
//!
//! The terminal list and titles are written to session state as they change,
//! and carried over hot reloads with `save_state`. After a reload or crash
//! the plugin picks its processes back up with `host::processes()`.

use std::collections::BTreeMap;

use hal_sdk::{
    interests::{self, Interest, Topic},
    *,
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
/// Session-state key for the terminal list.
const STATE_KEY: &str = "tabs";
/// Settings, saved with `host::kv_*`: the shell command (empty: the login
/// shell) and the font size in px.
const SHELL_KEY: &str = "shell";
const FONT_KEY: &str = "font-size";
const SHELL_INPUT: &str = "shell";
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

#[derive(Default)]
struct Terminal {
    /// The terminals, oldest first (saved as `tabs`, their name from when
    /// this plugin drew them as tabs).
    tabs: Vec<Term>,
    /// The terminal started or shown last: what "Toggle terminal" brings back.
    active: Option<String>,
    /// Next process number (ids are "term-<n>").
    next: u64,
    /// The last spawn error, shown until dismissed.
    error: Option<String>,
    /// A new terminal waiting for the user to allow running processes: its
    /// folder. Retried on `plugins-changed`.
    pending: Option<String>,
    /// The user declined to let this plugin run processes.
    declined: bool,
    /// Processes closed while still running, forgotten once they exit.
    closing: Vec<String>,
    attached: bool,
    /// What we last put in the catalog (exit state as in `Term::exited`). `None` until
    /// the first publish, which must happen even with no terminals: the catalog always
    /// has the launcher.
    published: Option<Vec<Published>>,
    /// Views showing the launcher, and the terminal each started ("" while
    /// it couldn't start one).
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
persist!(Terminal { tabs, active, next, closing, pending });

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
            .command("new-terminal", "New terminal", Some("ctrl-`"))
            .command("toggle", "Toggle terminal", None)
            .build();
        manifest.capabilities = vec!["process".into()];
        manifest
    }

    fn init(&mut self, previous: Option<String>) {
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
        let id = if id == "new" { self.launch(view.id) } else { id };
        if self.tabs.iter().any(|t| t.id == id) {
            // In memory only: saved with the next change.
            self.active = Some(id.clone());
        }
        self.take_focus(view.id, &id);
        self.single(&id)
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
        let cwd = default_cwd()?;
        let Some(id) = self.spawn_command(&cwd, cmd.to_vec()) else {
            if self.pending.is_some() || self.declined {
                // A pane that asks for permission, then starts a shell.
                host::open(LAUNCHER, Placement::Beside);
            }
            return Err(self.error.clone().unwrap_or_else(|| "Couldn't open a terminal.".into()));
        };
        let title = (!title.trim().is_empty()).then(|| title.clone());
        self.tabs.push(Term { id: id.clone(), title, cwd, exited: None });
        self.active = Some(id.clone());
        self.focus_next = Some(id.clone());
        self.save_session();
        self.publish();
        host::open(&Ref::terminal(id.clone()).as_string(), Placement::Beside);
        Ok(id)
    }
}

impl Terminal {
    fn handle_event(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        self.attach();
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
            // Hide the terminal panes on screen, or bring back the last
            // terminal (a new one if there's none).
            "toggle" => {
                let shown: Vec<String> = host::views()
                    .into_iter()
                    .filter(|v| v.plugin == ID && v.surface == "single")
                    .map(|v| v.reference)
                    .collect();
                if !shown.is_empty() {
                    for reference in shown {
                        host::close(&reference);
                    }
                } else if let Some(id) =
                    self.active.clone().filter(|a| self.tabs.iter().any(|t| &t.id == a))
                {
                    self.focus_next = Some(id.clone());
                    host::open(&Ref::terminal(id).as_string(), Placement::Beside);
                } else {
                    self.new_terminal();
                }
            }
            // A pane whose terminal was closed (or never started): a new
            // one, in that pane.
            "new-here" => {
                if let Some(id) = self.start() {
                    self.focus_next = Some(id.clone());
                    host::open(&Ref::terminal(id).as_string(), Placement::Replace);
                }
            }
            "close" => self.close(arg),
            "restart" => self.restart(arg),
            "dismiss-error" => self.error = None,
            "retry" => self.start_pending(),
            "cancel-pending" => {
                self.pending = None;
                self.declined = false;
                self.save_session();
            }
            _ => {}
        }
    }

    fn host_event(&mut self, event: HostEvent) {
        self.attach();
        match event {
            HostEvent::ViewsChanged => {
                if !self.launched.is_empty() {
                    let live: Vec<u64> = host::views().iter().map(|v| v.id).collect();
                    self.launched.retain(|view, _| live.contains(view));
                }
                // Settings → Terminal just appeared: its shell field starts
                // with what's saved (inputs have no initial text).
                let settings_open = shown(SETTINGS_PANEL);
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
                if self.pending.is_some() {
                    self.start_pending();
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
            }))
            .collect();
        host::publish_catalog(&entries);
        self.published = Some(now);
    }

    /// "New terminal" (ctrl-`): a shell in a new pane beside. If it can't
    /// start yet, the launcher opens there instead and says why.
    fn new_terminal(&mut self) {
        match self.start() {
            Some(id) => {
                self.focus_next = Some(id.clone());
                host::open(&Ref::terminal(id).as_string(), Placement::Beside);
            }
            None => host::open(LAUNCHER, Placement::Beside),
        }
    }

    /// The launcher (`terminal:new`, "New terminal") in view `view`: a new
    /// shell, which the pane then shows instead (once per view). Returns its
    /// id; "" if it couldn't start, and the pane says why. While a terminal
    /// waits for permission or an error shows, it doesn't try again.
    fn launch(&mut self, view: u64) -> String {
        if let Some(id) = self.launched.get(&view) {
            return id.clone();
        }
        let id = if self.pending.is_some() || self.error.is_some() { None } else { self.start() };
        let id = id.unwrap_or_default();
        self.launched.insert(view, id.clone());
        if !id.is_empty() {
            self.show_launched(&id);
        }
        id
    }

    /// Terminal `id` was started for a launcher: show it in that pane.
    fn show_launched(&mut self, id: &str) {
        self.focus_next = Some(id.to_owned());
        host::call_plugin(
            "hal.layouts",
            "show-instead",
            &[LAUNCHER.to_owned(), Ref::terminal(id).as_string()],
        );
    }

    /// Start the terminal that waited for permission, in a launcher still
    /// waiting for one if there is (else in a pane beside).
    fn start_pending(&mut self) {
        let cwd = match self.pending.clone().map_or_else(default_cwd, Ok) {
            Ok(cwd) => cwd,
            Err(err) => {
                self.error = Some(err);
                return;
            }
        };
        let Some(id) = self.open_term(cwd) else { return };
        match self.launched.iter_mut().find(|(_, launched)| launched.is_empty()) {
            Some((_, launched)) => {
                launched.clone_from(&id);
                self.show_launched(&id);
            }
            None => {
                self.focus_next = Some(id.clone());
                host::open(&Ref::terminal(id).as_string(), Placement::Beside);
            }
        }
    }

    /// One terminal (a `terminal:` reference), in a pane of its own. `id` is
    /// "" for a launcher that couldn't start one.
    fn single(&self, id: &str) -> El {
        let waiting = self.pending.is_some() || self.declined;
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
                .child(text("ctrl-`").text_xs()),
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
        if !self.active.as_ref().is_some_and(|a| self.tabs.iter().any(|t| &t.id == a)) {
            self.active = self.tabs.last().map(|t| t.id.clone());
        }
        self.save_session();
    }

    fn save_session(&mut self) {
        host::state_set(STATE_KEY, util::save(self).as_deref());
    }

    fn spawn(&mut self, cwd: &str) -> Option<String> {
        let command = self.shell.split_whitespace().map(str::to_owned).collect();
        self.spawn_command(cwd, command)
    }

    fn spawn_command(&mut self, cwd: &str, command: Vec<String>) -> Option<String> {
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
                self.pending = None;
                self.declined = false;
                Some(id)
            }
            Err(err) => {
                // Permission problems get their own friendly state (the
                // host's messages are written for developers).
                match host::capability("process") {
                    CapabilityState::Waiting | CapabilityState::Unasked => {
                        self.pending = Some(cwd.to_owned());
                        self.declined = false;
                    }
                    CapabilityState::Declined => {
                        self.pending = Some(cwd.to_owned());
                        self.declined = true;
                    }
                    CapabilityState::Allowed | CapabilityState::Unavailable => {
                        let what = if custom { "command" } else { "a shell" };
                        self.error = Some(format!("Couldn't start {what}: {err}"));
                    }
                }
                None
            }
        }
    }

    /// A new shell in the active thread's folder; its id, or `None` if it
    /// couldn't start (see `error` and `pending`).
    fn start(&mut self) -> Option<String> {
        match default_cwd() {
            Ok(cwd) => self.open_term(cwd),
            Err(err) => {
                self.error = Some(err);
                None
            }
        }
    }

    /// View `view` draws terminal `id`: if that's the one waiting for the
    /// keyboard (`focus_next`), give it the keyboard once it's mounted
    /// (`FOCUS`).
    fn take_focus(&mut self, view: u64, id: &str) {
        if self.focus_next.as_deref() == Some(id) {
            self.focus_next = None;
            host::set_timer(30, &format!("{FOCUS}{view}"));
        }
    }

    fn open_term(&mut self, cwd: String) -> Option<String> {
        let id = self.spawn(&cwd)?;
        self.tabs.push(Term { id: id.clone(), title: None, cwd, exited: None });
        self.active = Some(id.clone());
        self.save_session();
        Some(id)
    }

    fn close(&mut self, id: &str) {
        let Some(ix) = self.tabs.iter().position(|t| t.id == id) else { return };
        let term = self.tabs.remove(ix);
        if term.exited.is_some() {
            host::process_forget(id);
        } else {
            host::process_kill(id, None);
            // Forgotten when it exits (see `on_host_event`).
            self.closing.push(id.to_owned());
        }
        if self.active.as_deref() == Some(id) {
            self.active = self.tabs.last().map(|t| t.id.clone());
        }
        self.save_session();
    }

    /// A fresh shell in place of an exited one (under a new id, so the
    /// terminal starts from a clean screen), in the same pane.
    fn restart(&mut self, id: &str) {
        let Some(ix) = self.tabs.iter().position(|t| t.id == id) else { return };
        let cwd = self.tabs[ix].cwd.clone();
        let Some(new_id) = self.spawn(&cwd) else { return };
        host::process_forget(id);
        self.tabs[ix] = Term { id: new_id.clone(), title: None, cwd, exited: None };
        if self.active.as_deref() == Some(id) {
            self.active = Some(new_id.clone());
        }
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

/// The active thread's folder, else the home folder. A thread on another
/// computer has no folder here, and a terminal for it isn't one in this
/// computer's home folder either: `Err` says so.
fn default_cwd() -> Result<String, String> {
    let thread = host::active_thread();
    if thread.as_deref().is_some_and(hal_sdk::is_remote) {
        return Err("The thread you're in is on another computer: a terminal there isn't \
                    available."
            .into());
    }
    Ok(thread
        .and_then(|id| host::thread(&id))
        .map(|t| t.cwd)
        .filter(|cwd| !cwd.is_empty())
        .unwrap_or_else(home_dir))
}

/// The sandbox has no environment, so $HOME is usually unset: infer it from
/// a project path under /Users/<name>, else the filesystem root.
fn home_dir() -> String {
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
