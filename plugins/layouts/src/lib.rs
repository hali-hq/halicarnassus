//! The window's layout: tiling. Panes split any way you like, each showing a
//! reference (a conversation, any panel, a terminal, a file…); drag to move
//! and resize. `open`/`close` requests from other plugins land here and the
//! tiling decides where things go (see `tiling.rs`).
//!
//! Layouts are still plugins, so someone can write another one and switch to
//! it in Settings → Layout.

mod tiling;

use hal_sdk::{
    json::{Persist, Value},
    *,
};

const ID: &str = "hal.layouts";
const LAYOUT: &str = "hal.layouts/tiling";
const TITLEBAR_H: f32 = 44.;
/// Room for the window's traffic lights when nothing else is at the top left.
const TRAFFIC_LIGHTS_W: f32 = 88.;

#[derive(Default)]
struct Layouts {
    tiling: tiling::Tiling,
    loaded: bool,
    /// The first render made sure the active thread is on screen.
    started: bool,
    /// The pane and panel last noted as a visit (`note_visit`), while that
    /// pane keeps the focus.
    noted: Option<(u32, String)>,
    /// The active thread as of the last event or render.
    active: Option<String>,
    /// The active thread was archived (or deleted) and its pane closed: the
    /// host makes another thread active next, which shouldn't take over a
    /// pane that's left.
    closed_active: bool,
}
persist!(Layouts { tiling });

impl Layouts {
    fn load(&mut self) {
        if !self.loaded {
            self.loaded = true;
            if let Some(tiling) = host::kv_get("tiling")
                .and_then(|s| Value::parse(&s))
                .and_then(|v| tiling::Tiling::from_json(&v))
            {
                self.tiling = tiling;
            }
        }
    }

    fn save(&self) {
        host::kv_set("tiling", Some(&self.tiling.to_json().to_string()));
    }

    /// Note a panel the user went to in a pane (the host notes threads,
    /// files and terminals itself), so pickers and ⌘K list it as recent.
    /// Once per arrival: staying in it doesn't count again, so it doesn't
    /// pass whatever the user does from there (a ⌘K command…).
    fn note_visit(&mut self) {
        match self.tiling.focused_panel() {
            Some((pane, panel)) => {
                if self.noted.as_ref().is_some_and(|(p, s)| *p == pane && s == panel) {
                    return;
                }
                host::visit(panel);
                self.noted = Some((pane, panel.to_owned()));
            }
            None => self.noted = None,
        }
    }

    /// Whether the window shows our layout (the user may have picked another).
    fn showing() -> bool {
        host::current_layout() == LAYOUT
    }

    /// Commands also switch back to tiling.
    fn command(&mut self, f: impl FnOnce(&mut tiling::Tiling)) {
        if !Self::showing() {
            host::set_layout(LAYOUT);
        }
        f(&mut self.tiling);
        self.save();
        self.note_visit();
    }
}

impl Plugin for Layouts {
    fn manifest(&self) -> Manifest {
        manifest(ID, "Layouts")
            .description("The tiling layout: panes split any way you like")
            .layout("tiling", "Tiling", "Panes split any way you like; drag to move and resize")
            .command("toggle-sidebar", "Toggle sidebar", Some("cmd-b"))
            .command("split-right", "Pane: Split right", Some("cmd-d"))
            .command("split-down", "Pane: Split down", Some("cmd-shift-d"))
            .command("new-pane", "Pane: New (place it with the arrow keys)", Some("cmd-p"))
            .command("move-pane", "Pane: Move (place it with the arrow keys)", Some("cmd-shift-p"))
            .command("new-thread-pane", "New thread in a new pane", Some("cmd-shift-n"))
            .command("close-pane", "Pane: Close", Some("cmd-w"))
            .command("back", "Pane: Back to what it showed before", Some("cmd-["))
            .command("forward", "Pane: Forward", Some("cmd-]"))
            .command("focus-left", "Pane: Focus the one to the left", Some("cmd-alt-left"))
            .command("focus-right", "Pane: Focus the one to the right", Some("cmd-alt-right"))
            .command("focus-up", "Pane: Focus the one above", Some("cmd-alt-up"))
            .command("focus-down", "Pane: Focus the one below", Some("cmd-alt-down"))
            .command("boundary-left", "Pane: Move boundary left", Some("cmd-ctrl-left"))
            .command("boundary-right", "Pane: Move boundary right", Some("cmd-ctrl-right"))
            .command("boundary-up", "Pane: Move boundary up", Some("cmd-ctrl-up"))
            .command("boundary-down", "Pane: Move boundary down", Some("cmd-ctrl-down"))
            .command("reset-tiling", "Layout: Reset panes", None)
            .build()
    }

    fn init(&mut self, previous: Option<String>) {
        if let Some(saved) = util::restore::<Layouts>(previous) {
            *self = saved;
            self.loaded = true;
        }
    }

    fn save_state(&self) -> Option<String> {
        util::save(self)
    }

    /// `open-choosing` (the host's, for `host::open_choosing`): ⌘P's ghost
    /// carrying the reference, so the user places its pane.
    fn call(&mut self, method: &str, args: Vec<String>, _caller: &Caller) -> Result<String, String> {
        match (method, args.as_slice()) {
            ("open-choosing", [reference]) if Self::showing() => {
                self.load();
                self.tiling.new_pane_showing(reference);
                Ok(String::new())
            }
            // Another layout is shown: the host opens it beside instead.
            ("open-choosing", [_]) => Err("The tiling layout isn't shown.".into()),
            ("open-choosing", _) => Err("open-choosing takes one reference.".into()),
            _ => Err(format!("No method \"{method}\".")),
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        if !Self::showing() {
            return;
        }
        self.load();
        let changed = match event {
            HostEvent::FocusChanged(Some(view)) => self.tiling.focus_view(view),
            // A thread became active without being opened (⌘N, Customize…):
            // show it, unless a pane already does.
            HostEvent::ActiveThreadChanged(Some(thread)) => {
                self.active = Some(thread.clone());
                if std::mem::take(&mut self.closed_active) && !self.tiling.shows_thread(&thread) {
                    // The host's pick after the archive: activate what the
                    // focused pane shows instead (if it shows a thread).
                    if let Some(shown) = self.tiling.command_thread() {
                        host::select_thread(&shown);
                    }
                    false
                } else {
                    self.tiling.thread_activated(&thread)
                }
            }
            // Archived or deleted: close its panes (the last one stays).
            HostEvent::ThreadDeleted(thread) => {
                let closed = self.tiling.close_thread(&thread);
                self.closed_active = closed && self.active.as_deref() == Some(thread.as_str());
                closed
            }
            _ => false,
        };
        if changed {
            self.save();
            self.note_visit();
        }
    }

    fn render(&mut self, _view: &ViewInfo) -> El {
        self.load();
        self.active = host::active_thread();
        let mut changed = self.tiling.fix_threads();
        // A thread made active before we loaded (launching with a folder
        // starts one) never reached `on_host_event`: show it now.
        if !std::mem::replace(&mut self.started, true)
            && let Some(thread) = host::active_thread()
        {
            changed |= self.tiling.open(&Ref::thread(thread).as_string(), Placement::Auto);
        }
        if changed {
            self.save();
        }
        self.tiling.render()
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        self.load();
        let changed = match event {
            UiEvent::OpenRequested(request) => self.tiling.open(&request.reference, request.placement),
            UiEvent::CloseRequested(reference) => self.tiling.close_reference(&reference),
            UiEvent::Command(command) => {
                match command.as_str() {
                    "toggle-sidebar" => self.command(tiling::Tiling::toggle_sidebar),
                    "split-right" => self.command(|t| t.split_focused(Axis::Horizontal)),
                    "split-down" => self.command(|t| t.split_focused(Axis::Vertical)),
                    "new-pane" => self.command(tiling::Tiling::new_pane),
                    "move-pane" => self.command(tiling::Tiling::move_pane),
                    "new-thread-pane" => self.command(tiling::Tiling::new_thread_pane),
                    "close-pane" => self.command(|t| {
                        t.close_focused();
                    }),
                    "back" => self.command(|t| {
                        t.go(false);
                    }),
                    "forward" => self.command(|t| {
                        t.go(true);
                    }),
                    "reset-tiling" => self.command(tiling::Tiling::reset),
                    "boundary-left" => self.command(|t| {
                        if t.move_boundary(tiling::Dir::Left, tiling::RESIZE_STEP)
                            && let Some((ms, token)) = t.flash_timer()
                        {
                            host::set_timer(ms, &token);
                        }
                    }),
                    "boundary-right" => self.command(|t| {
                        if t.move_boundary(tiling::Dir::Right, tiling::RESIZE_STEP)
                            && let Some((ms, token)) = t.flash_timer()
                        {
                            host::set_timer(ms, &token);
                        }
                    }),
                    "boundary-up" => self.command(|t| {
                        if t.move_boundary(tiling::Dir::Up, tiling::RESIZE_STEP)
                            && let Some((ms, token)) = t.flash_timer()
                        {
                            host::set_timer(ms, &token);
                        }
                    }),
                    "boundary-down" => self.command(|t| {
                        if t.move_boundary(tiling::Dir::Down, tiling::RESIZE_STEP)
                            && let Some((ms, token)) = t.flash_timer()
                        {
                            host::set_timer(ms, &token);
                        }
                    }),
                    "focus-left" => self.command(|t| {
                        t.focus_dir(tiling::Dir::Left);
                    }),
                    "focus-right" => self.command(|t| {
                        t.focus_dir(tiling::Dir::Right);
                    }),
                    "focus-up" => self.command(|t| {
                        t.focus_dir(tiling::Dir::Up);
                    }),
                    "focus-down" => self.command(|t| {
                        t.focus_dir(tiling::Dir::Down);
                    }),
                    _ => {}
                }
                return;
            }
            event => self.tiling.handle(&event),
        };
        if changed {
            self.save();
        }
        self.note_visit();
    }
}

export_plugin!(Layouts);
