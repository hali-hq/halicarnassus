//! Terminals in tabs. Each tab is a login shell on a PTY, owned by the host
//! (so it keeps running across hot reloads and crashes) and drawn by the
//! native `terminal` node.
//!
//! Tab order and titles are written to session state as they change, and
//! carried over hot reloads with `save_state`. After a reload or crash the
//! plugin picks its processes back up with `host::processes()`.

use std::collections::BTreeMap;

use hal_sdk::{
    interests::{self, Interest, Topic},
    panes::Panes,
    *,
};

const ID: &str = "hal.terminal";
/// The tabbed panel, as a reference.
const PANEL: &str = "panel:hal.terminal/terminal";
/// "New terminal" in a new pane's picker and ⌘K: a pane asked to show it
/// starts a shell and shows that instead.
const LAUNCHER: &str = "terminal:new";
const SETTINGS_PANEL: &str = "panel:hal.terminal/settings";
/// Timer token, then a view id: give that view the keyboard, now that the
/// terminal it draws is mounted.
const FOCUS: &str = "focus:";
/// Session-state key for the tab list.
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
struct Tab {
    /// The process id.
    id: String,
    /// Set by the program (OSC 0/2).
    title: Option<String>,
    cwd: String,
    /// Once the process exited: its code (`None` if killed by a signal).
    /// Not persisted; re-read from the host.
    exited: Option<Option<i32>>,
}
persist!(Tab { id, title, cwd });

/// Per-pane state for the tabbed Terminal panel, keyed by layout slot.
#[derive(Default)]
struct PaneUi {
    /// The tab selected in this pane (falls back to `Terminal::active`).
    active: Option<String>,
    /// This pane has been mounted once already (so returning from another
    /// workspace with all tabs closed doesn't auto-spawn a fresh shell).
    seen: bool,
}

#[derive(Default)]
struct Terminal {
    tabs: Vec<Tab>,
    /// Fallback / most recently selected tab across panes.
    active: Option<String>,
    /// Persisted active tab per layout slot (carried across reloads/restarts).
    pane_active: BTreeMap<String, String>,
    /// Next process number (ids are "term-<n>").
    next: u64,
    /// The last spawn error, shown until dismissed.
    error: Option<String>,
    /// A new tab waiting for the user to allow running processes: its
    /// folder. Retried on `plugins-changed`.
    pending: Option<String>,
    /// The user declined to let this plugin run processes.
    declined: bool,
    /// Processes closed while still running, forgotten once they exit.
    closing: Vec<String>,
    attached: bool,
    /// A tab just moved into its own pane: shown as such here until the
    /// next `views-changed` confirms it, so it's never drawn twice meanwhile.
    moving_out: Option<String>,
    /// Per-pane state for the tabbed panel, keyed by layout slot.
    panes: Panes<PaneUi>,
    /// What we last put in the catalog: (id, title, exit state as in
    /// `Tab::exited`). `None` until the first publish, which must happen even
    /// with no terminals: the catalog always has the launcher.
    published: Option<Vec<(String, String, Option<Option<i32>>)>>,
    /// Views showing the launcher, and the terminal each started.
    launched: std::collections::BTreeMap<u64, String>,
    /// Settings (see [`SHELL_KEY`]).
    shell: String,
    font_size: f32,
    /// Whether Settings → Terminal was on screen at the last `views-changed`.
    settings_open: bool,
    /// A terminal the user just started, to get the keyboard once a view
    /// draws it: its id, and whether that's a pane of its own (`single`)
    /// rather than the tabbed panel (which may draw it first, for a frame).
    focus_next: Option<(String, bool)>,
}
persist!(Terminal { tabs, active, pane_active, next, closing, pending });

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

impl Plugin for Terminal {
    fn manifest(&self) -> Manifest {
        let mut manifest = manifest(ID, "Terminal")
            .description("Terminals in tabs, in the folder of the thread you're in")
            .panel("terminal", "Terminal")
            .panel("single", "Terminal (one)")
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
            self.restore_panes();
            // A reload: the panels on screen were seen before it, with or
            // without a shell; drawing them again doesn't start one.
            let views = host::views();
            self.panes.sync_views(&views, ID);
            for v in views.iter().filter(|v| v.reference == PANEL) {
                self.panes.get_or_default(v.id).seen = true;
            }
        }
        self.shell = host::kv_get(SHELL_KEY).unwrap_or_default();
        self.font_size =
            host::kv_get(FONT_KEY).and_then(|s| s.parse().ok()).unwrap_or(DEFAULT_FONT_SIZE);
        // Our processes' output, titles and exits come whatever we list.
        interests::subscribe(&[
            // Panels and panes opened and closed (`ViewsChanged`), and
            // whether a terminal has a pane of its own.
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
        match view.surface.as_str() {
            "single" => {
                let id = Ref::of(view)
                    .and_then(|r| r.id_of(Ref::TERMINAL).map(str::to_owned))
                    .unwrap_or_default();
                let id = if id == "new" { self.launch(view.id) } else { id };
                self.take_focus(view.id, &id, true);
                return self.single(&id);
            }
            "settings" => return self.settings(highlighted_setting(view).as_deref()),
            _ => {}
        }
        // Only run `panel_mounted` once the slot is known: on Frame 1 after
        // switching workspaces back to a panel whose tabs were all closed,
        // `learn` is `None` until `ViewsChanged` binds the restored slot
        // (with `seen == true`), avoiding an unwanted shell spawn.
        if self.panes.learn(view.id).is_some() {
            self.panel_mounted(view.id);
        }
        let active = self.active_for(view.id);
        if let Some(id) = active.clone()
            && self.moving_out.as_deref() != Some(id.as_str())
            && !Self::in_own_pane(&id)
        {
            self.take_focus(view.id, &id, false);
        }
        let key = self.panes.key(view.id);
        div()
            .size_full()
            .flex_col()
            .bg("code-bg")
            .child(self.tab_bar(&key, active.as_deref()))
            .when_some(self.error.clone(), |d, err| d.child(error_bar(&err)))
            .when(self.pending.is_some() || self.declined, |d| d.child(self.permission_bar()))
            .child(self.body(active.as_deref()))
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
                || (caller.plugin.as_deref() == Some("hal.codex") && codex_login_args(&args)))
            || host::refuse_hal_input("run a command in a terminal")
        {
            return Err("Only interactive provider sign-in may run commands in Terminal.".into());
        }
        let Some((title, cmd)) = args.split_first() else {
            return Err("Expected title and command.".into());
        };
        if cmd.is_empty() {
            return Err("Expected a command to run.".into());
        }
        self.attach();
        let cwd = default_cwd();
        let Some(id) = self.spawn_command(&cwd, cmd.to_vec()) else {
            if self.pending.is_some() || self.declined {
                host::open(PANEL, Placement::Beside);
            }
            return Err(self.error.clone().unwrap_or_else(|| "Couldn't open a terminal.".into()));
        };
        let title = (!title.trim().is_empty()).then(|| title.clone());
        self.tabs.push(Tab { id: id.clone(), title, cwd, exited: None });
        self.active = Some(id.clone());
        self.focus_next = Some((id.clone(), true));
        self.save_session();
        self.publish();
        host::open(&Ref::terminal(id.clone()).as_string(), Placement::Beside);
        Ok(id)
    }
}

impl Terminal {
    fn handle_event(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        self.attach();
        let pane_view = view.filter(|v| v.surface == "terminal").map(|v| v.id);
        if let Some(id) = pane_view {
            self.panes.learn(id);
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
                self.shell = shell.to_owned();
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
            "new" => self.new_tab_focused(pane_view),
            // A new shell in a pane of its own.
            "new-terminal" => {
                let before = self.tabs.len();
                self.new_tab(None);
                match self.active.clone() {
                    Some(id) if self.tabs.len() > before => {
                        self.focus_next = Some((id.clone(), true));
                        host::open(&Ref::terminal(id).as_string(), Placement::Beside)
                    }
                    // Waiting for permission, or it failed: the tabbed panel says so.
                    _ => host::open(PANEL, Placement::Beside),
                }
            }
            // The tabbed panel.
            "toggle" => {
                if shown(PANEL) {
                    host::close(PANEL);
                } else {
                    host::open(PANEL, Placement::Beside);
                    if self.tabs.is_empty() {
                        self.new_tab_focused(None);
                    }
                }
            }
            "select" => {
                self.active = Some(arg.to_owned());
                if let Some(view_id) = pane_view {
                    self.panes.get_or_default(view_id).active = Some(arg.to_owned());
                }
                self.save_session();
            }
            // Show the tab in a pane of its own.
            "pop-out" => {
                let active =
                    pane_view.and_then(|v| self.active_for(v)).or_else(|| self.active.clone());
                if let Some(id) = active {
                    host::open(&Ref::terminal(&id).as_string(), Placement::Beside);
                    self.moving_out = Some(id);
                }
            }
            // A pane whose terminal was closed: a new one, in that pane.
            "new-here" => {
                let before = self.tabs.len();
                self.new_tab(None);
                if let Some(id) = self.active.clone().filter(|_| self.tabs.len() > before) {
                    self.focus_next = Some((id.clone(), true));
                    host::open(&Ref::terminal(id).as_string(), Placement::Replace);
                }
            }
            "close" => self.close(arg),
            "restart" => self.restart(arg),
            "dismiss-error" => self.error = None,
            "retry" => {
                let cwd = self.pending.clone().unwrap_or_else(default_cwd);
                self.open_tab(cwd, pane_view);
            }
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
            // The view index now says where the moved tab is.
            HostEvent::ViewsChanged => {
                self.moving_out = None;
                let views = host::views();
                self.panes.sync_views_matching(&views, |v| v.plugin == ID && v.reference == PANEL);
                let next_active: BTreeMap<String, String> = self
                    .panes
                    .iter_slots()
                    .filter_map(|(slot, p)| Some((slot.to_owned(), p.active.clone()?)))
                    .collect();
                if next_active != self.pane_active {
                    self.pane_active = next_active;
                    host::state_set(STATE_KEY, util::save(self).as_deref());
                }
                if !self.launched.is_empty() {
                    let live: Vec<u64> = views.iter().map(|v| v.id).collect();
                    self.launched.retain(|view, _| live.contains(view));
                }
                // Settings → Terminal just appeared: its shell field starts
                // with what's saved (inputs have no initial text).
                let settings_open = shown(SETTINGS_PANEL);
                if settings_open && !self.settings_open {
                    host::set_input_text(SHELL_INPUT, &self.shell);
                }
                self.settings_open = settings_open;
                let panels: Vec<u64> =
                    views.iter().filter(|v| v.reference == PANEL).map(|v| v.id).collect();
                for view in panels {
                    self.panel_mounted(view);
                }
            }
            HostEvent::ProcessExited((id, code)) => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
                    tab.exited = Some(code);
                } else {
                    // A closed tab's process finally exited.
                    host::process_forget(&id);
                    self.closing.retain(|c| c != &id);
                    self.save_session();
                }
            }
            // Sent (among other times) when the user answers the permission
            // question or runs `hal grant`.
            HostEvent::PluginsChanged => {
                if let Some(cwd) = self.pending.clone() {
                    self.open_tab(cwd, None);
                }
            }
            HostEvent::ProcessTitle((id, title)) => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
                    tab.title = (!title.trim().is_empty()).then_some(title);
                    self.save_session();
                }
            }
            _ => {}
        }
    }

    /// Put each terminal in the catalog, so a pane can show it. Only when
    /// they changed (never from `render`: publishing re-renders).
    fn publish(&mut self) {
        let now: Vec<(String, String, Option<Option<i32>>)> = self
            .tabs
            .iter()
            .map(|t| {
                let title = match self.tab_number(t) {
                    Some(n) => format!("{} {n}", tab_title(t)),
                    None => tab_title(t),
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
            .chain(now.iter().zip(&self.tabs).map(|((id, title, exited), tab)| CatalogEntry {
                reference: Ref::terminal(id.clone()).as_string(),
                title: title.clone(),
                icon: Some("terminal".into()),
                detail: Some(tab.cwd.clone()),
                busy: exited.is_none(),
                status: exited.map(exit_status),
                keywords: Vec::new(),
            }))
            .collect();
        host::publish_catalog(&entries);
        self.published = Some(now);
    }

    /// Whether a pane of its own shows this terminal (in another workspace
    /// too, so it's never drawn twice).
    fn in_own_pane(id: &str) -> bool {
        let reference = Ref::terminal(id).as_string();
        host::views()
            .iter()
            .any(|v| v.plugin == ID && v.surface == "single" && v.reference == reference)
            || host::offscreen().contains(&reference)
    }

    /// View `view` shows the tabbed panel. The first time its slot is seen,
    /// with nothing in it, start a shell rather than show an empty panel. Not
    /// after closing the last tab (the panel stays as it is), nor while
    /// waiting on permission or with an error showing.
    fn panel_mounted(&mut self, view: u64) {
        let seen = std::mem::replace(&mut self.panes.get_or_default(view).seen, true);
        if !seen && self.tabs.is_empty() && self.pending.is_none() && self.error.is_none() {
            self.new_tab(Some(view));
        }
    }

    /// The tab active in tabbed panel `view`, falling back to the global active tab.
    fn active_for(&self, view: u64) -> Option<String> {
        self.panes
            .get(view)
            .and_then(|p| p.active.as_ref())
            .filter(|id| self.tabs.iter().any(|t| &t.id == *id))
            .cloned()
            .or_else(|| self.active.clone())
    }

    fn restore_panes(&mut self) {
        for (slot, id) in &self.pane_active {
            self.panes.insert_slot(slot.clone(), PaneUi { active: Some(id.clone()), seen: true });
        }
    }

    /// The launcher (`terminal:new`, "New terminal") in view `view`: a new
    /// shell, which the pane then shows instead (once per view). Returns its
    /// id ("" if it couldn't start: the tabbed panel says why).
    fn launch(&mut self, view: u64) -> String {
        if let Some(id) = self.launched.get(&view) {
            return id.clone();
        }
        let before = self.tabs.len();
        self.new_tab(None);
        let id = match self.active.clone() {
            Some(id) if self.tabs.len() > before => id,
            _ => {
                host::call_plugin(
                    "hal.layouts",
                    "show-instead",
                    &[LAUNCHER.to_owned(), PANEL.to_owned()],
                );
                self.launched.insert(view, String::new());
                return String::new();
            }
        };
        self.focus_next = Some((id.clone(), true));
        host::call_plugin(
            "hal.layouts",
            "show-instead",
            &[LAUNCHER.to_owned(), Ref::terminal(id.clone()).as_string()],
        );
        self.launched.insert(view, id.clone());
        id
    }

    /// One terminal (a `terminal:` reference), in a pane of its own.
    fn single(&self, id: &str) -> El {
        let body = match self.tabs.iter().find(|t| t.id == id) {
            Some(tab) => self.terminal_body(tab),
            None => div()
                .flex_1()
                .min_h_0()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(10.)
                .text_sm()
                .text_color("text-faint")
                .child("This terminal was closed")
                .child(primary_button("New terminal").on_click("new-here")),
        };
        div()
            .size_full()
            .flex_col()
            .bg("code-bg")
            .when_some(self.error.clone(), |d, err| d.child(error_bar(&err)))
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
            self.pane_active = saved.pane_active;
            self.next = saved.next;
            self.closing = saved.closing;
            self.restore_panes();
        }
        let processes: Vec<ProcessInfo> = host::processes().into_iter().filter(|p| p.pty).collect();
        self.tabs.retain(|t| processes.iter().any(|p| p.id == t.id));
        let mut others: Vec<&ProcessInfo> = processes
            .iter()
            .filter(|p| !self.tabs.iter().any(|t| t.id == p.id) && !self.closing.contains(&p.id))
            .collect();
        others.sort_by(|a, b| (a.started_at, &a.id).cmp(&(b.started_at, &b.id)));
        for p in others {
            self.tabs.push(Tab { id: p.id.clone(), title: None, cwd: p.cwd.clone(), exited: None });
        }
        for tab in &mut self.tabs {
            if let Some(p) = processes.iter().find(|p| p.id == tab.id) {
                tab.exited = (!p.running).then_some(p.exit_code);
            }
        }
        // Closed tabs whose processes already exited.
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
        self.pane_active = self
            .panes
            .iter_slots()
            .filter_map(|(slot, p)| Some((slot.to_owned(), p.active.clone()?)))
            .collect();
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

    fn new_tab(&mut self, pane_view: Option<u64>) {
        self.open_tab(default_cwd(), pane_view);
    }

    /// A new terminal in the tabbed panel, which gets the keyboard once drawn.
    fn new_tab_focused(&mut self, pane_view: Option<u64>) {
        let before = self.tabs.len();
        self.new_tab(pane_view);
        if self.tabs.len() > before {
            self.focus_next = self.active.clone().map(|id| (id, false));
        }
    }

    /// View `view` draws terminal `id` (`single`: in a pane of its own): if
    /// that's the one waiting for the keyboard (`focus_next`), give it the
    /// keyboard once it's mounted (`FOCUS`).
    fn take_focus(&mut self, view: u64, id: &str, single: bool) {
        if self.focus_next.as_ref().is_some_and(|(next, s)| next == id && *s == single) {
            self.focus_next = None;
            host::set_timer(30, &format!("{FOCUS}{view}"));
        }
    }

    fn open_tab(&mut self, cwd: String, pane_view: Option<u64>) {
        if let Some(id) = self.spawn(&cwd) {
            self.tabs.push(Tab { id: id.clone(), title: None, cwd, exited: None });
            self.active = Some(id.clone());
            if let Some(view) = pane_view {
                self.panes.get_or_default(view).active = Some(id);
            }
            self.save_session();
        }
    }

    fn close(&mut self, id: &str) {
        let Some(ix) = self.tabs.iter().position(|t| t.id == id) else { return };
        let tab = self.tabs.remove(ix);
        if tab.exited.is_some() {
            host::process_forget(id);
        } else {
            host::process_kill(id, None);
            // Forgotten when it exits (see `on_host_event`).
            self.closing.push(id.to_owned());
        }
        let next_tab =
            self.tabs.get(ix.min(self.tabs.len().saturating_sub(1))).map(|t| t.id.clone());
        if self.active.as_deref() == Some(id) {
            self.active = next_tab.clone();
        }
        for pane in self.panes.values_mut() {
            if pane.active.as_deref() == Some(id) {
                pane.active = next_tab.clone();
            }
        }
        self.save_session();
    }

    /// A fresh shell in place of an exited one (under a new id, so the
    /// terminal starts from a clean screen).
    fn restart(&mut self, id: &str) {
        let Some(ix) = self.tabs.iter().position(|t| t.id == id) else { return };
        let cwd = self.tabs[ix].cwd.clone();
        let Some(new_id) = self.spawn(&cwd) else { return };
        host::process_forget(id);
        self.tabs[ix] = Tab { id: new_id.clone(), title: None, cwd, exited: None };
        if self.active.as_deref() == Some(id) {
            self.active = Some(new_id.clone());
        }
        for pane in self.panes.values_mut() {
            if pane.active.as_deref() == Some(id) {
                pane.active = Some(new_id.clone());
            }
        }
        self.save_session();
    }

    // ---- Rendering ----------------------------------------------------------------

    fn tab_bar(&self, pane_key: &str, active: Option<&str>) -> El {
        let mut bar = div()
            .id(format!("terminal-tabs:{pane_key}"))
            .flex_none()
            .h(34.)
            .px(6.)
            .flex_row()
            .items_center()
            .gap(2.)
            .border_b(1.)
            .border_color("border")
            .bg("sidebar-bg")
            .scroll_x();
        for tab in &self.tabs {
            bar = bar.child(self.tab(tab, active == Some(tab.id.as_str())));
        }
        bar.child(icon_button("plus").flex_none().tooltip("New terminal (ctrl-`)").on_click("new"))
            .child(div().flex_1())
            .when(active.is_some(), |d| {
                d.child(
                    icon_button("columns")
                        .flex_none()
                        .tooltip("Open this terminal in its own pane")
                        .on_click("pop-out"),
                )
            })
    }

    fn tab(&self, tab: &Tab, active: bool) -> El {
        div()
            .id(format!("tab-{}", tab.id))
            .flex_none()
            .flex_row()
            .items_center()
            .gap(6.)
            .pl(8.)
            .pr(3.)
            .py(3.)
            .max_w(160.)
            .rounded(6.)
            .text_xs()
            .when(active, |d| d.bg("surface-raised").text_color("text"))
            .when(!active, |d| d.text_color("text-muted"))
            .hover(|s| s.bg("surface-hover").text_color("text"))
            .on_click(action("select", &tab.id))
            .on_middle_click(action("close", &tab.id))
            .tooltip(tab.cwd.clone())
            // Drag a tab onto a pane to show it there.
            .draggable_reference(Ref::terminal(tab.id.clone()))
            .child(icon("terminal").size(12.).flex_none().text_color(if tab.exited.is_some() {
                "text-faint"
            } else {
                "accent"
            }))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(tab.exited.is_some(), |d| d.text_color("text-faint"))
                    .child(tab_title(tab)),
            )
            // Kept out of the truncated title so it always shows.
            .when_some(self.tab_number(tab), |d, n| {
                d.child(text(n.to_string()).flex_none().text_color("text-faint"))
            })
            .child(
                icon_button("x")
                    .size(16.)
                    .flex_none()
                    .tooltip("Close")
                    .on_click(action("close", &tab.id)),
            )
    }

    /// A number to tell apart tabs with the same title ("src 1", "src 2").
    fn tab_number(&self, tab: &Tab) -> Option<usize> {
        let title = tab_title(tab);
        let same: Vec<&Tab> = self.tabs.iter().filter(|t| tab_title(t) == title).collect();
        (same.len() > 1).then(|| same.iter().position(|t| t.id == tab.id).unwrap_or(0) + 1)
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

    fn body(&self, active: Option<&str>) -> El {
        let Some(tab) = active.and_then(|a| self.tabs.iter().find(|t| t.id == a)) else {
            return div()
                .flex_1()
                .min_h_0()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(10.)
                .text_sm()
                .text_color("text-faint")
                .child("No terminals open")
                .child(primary_button("New terminal").on_click("new"))
                .child(text("ctrl-`").text_xs());
        };
        if self.moving_out.as_deref() == Some(tab.id.as_str()) || Self::in_own_pane(&tab.id) {
            // Drawing it twice would fight over one screen.
            return div()
                .flex_1()
                .min_h_0()
                .flex_col()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color("text-faint")
                .child("Showing in its own pane");
        }
        self.terminal_body(tab)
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

    fn terminal_body(&self, tab: &Tab) -> El {
        div()
            .flex_1()
            .min_h_0()
            .flex_col()
            .child(
                // Keyed by process, so switching tabs swaps terminals.
                terminal(&tab.id)
                    .terminal_font_size(self.font_size)
                    .id(format!("terminal-{}", tab.id))
                    .flex_1()
                    .min_h_0()
                    .pl(8.)
                    .pr(8.)
                    .pt(6.),
            )
            .when_some(tab.exited, |d, code| d.child(exited_bar(&tab.id, code)))
    }
}

fn tab_title(tab: &Tab) -> String {
    if let Some(title) = &tab.title {
        return title.clone();
    }
    let name = tab.cwd.trim_end_matches('/').rsplit('/').next().unwrap_or("");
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

/// The active thread's folder, else the home folder.
fn default_cwd() -> String {
    host::active_thread()
        .and_then(|id| host::thread(&id))
        .map(|t| t.cwd)
        .filter(|cwd| !cwd.is_empty())
        .unwrap_or_else(home_dir)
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
    use super::codex_login_args;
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
}
