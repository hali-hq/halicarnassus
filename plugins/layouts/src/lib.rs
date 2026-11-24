//! The window's layout: tiling. Panes split any way you like, each showing a
//! reference (a conversation, any panel, a terminal, a file…); drag to move
//! and resize. `open`/`close` requests from other plugins land here and the
//! tiling decides where things go (see `tiling.rs`).
//!
//! Several workspaces, each with its own tiling, show as tabs in the title
//! bar (see `workspaces.rs`).
//!
//! Layouts are still plugins, so someone can write another one and switch to
//! it in Settings → Layout.

mod tiling;
mod workspaces;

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
    ws: workspaces::Workspaces,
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
    /// ⌘W on the last pane, with other workspaces open: a notice saying
    /// ⇧⌘W closes the workspace, while it lasts.
    last_pane_notice: bool,
    /// Bumped on each showing, so an earlier timer doesn't take down a
    /// later notice.
    notice_generation: u32,
    /// A picker is on screen and a [`PICKER_TICK`] timer is set, to draw it
    /// again so its "5 min ago"s stay current.
    picker_ticking: bool,
    /// How panes are drawn, edge to edge or as islands (saved as
    /// `pane-style`; Settings › Layout and ⌘K change it).
    chrome: tiling::Chrome,
    /// The pane slot last told to the composer (`publish_accent`).
    published_accent: Option<String>,
    /// What the on/off commands were last said to be (`publish_command_states`).
    published_states: Option<CommandStates>,
    /// ⌃ alone has been held a moment: each pane shows the digit that goes
    /// to it (`host::watch_modifiers`).
    numbered: bool,
}

/// Where the commands ⌘K ticks stand: focus mode, the sidebar, the pane style.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CommandStates {
    focus_mode: bool,
    sidebar: bool,
    chrome: tiling::Chrome,
}
persist!(Layouts { ws });

/// How long the last-pane notice stays, as long as ⌘Q's.
const NOTICE_MS: u32 = 1500;
const NOTICE_TIMER: &str = "last-pane-notice:";
/// What `host::watch_modifiers` tells us with.
const MODIFIERS_TIMER: &str = "modifiers";
/// How long ⌃ is held before the panes show their numbers: long enough
/// that ⌃C in a terminal or ⌃Tab doesn't flash them, short enough to look
/// before pressing a digit (the shortcut card comes later).
const NUMBERS_DELAY_MS: u32 = 300;

/// How often a picker on screen draws again, so the time since each thread
/// was last active is never more than this out of date.
const PICKER_TICK_MS: u32 = 60_000;
const PICKER_TICK: &str = "picker-tick";
const PANE_STYLE_KEY: &str = "pane-style";
/// The focus mode command's title (Settings › Keybindings); ⌘K says which
/// way it goes now (`publish_command_states`).
const FOCUS_MODE_TITLE: &str = "Pane: Enter or exit focus mode (only this pane, centred)";
/// The panel Settings › Layout mounts: how panes are drawn.
const SETTINGS: &str = "settings";

impl Layouts {
    fn load(&mut self) {
        if !self.loaded {
            self.loaded = true;
            let saved = |key: &str| host::kv_get(key).and_then(|s| Value::parse(&s));
            if let Some(ws) =
                saved("workspaces").and_then(|v| workspaces::Workspaces::from_json(&v))
            {
                self.ws = ws;
            } else if let Some(tiling) = saved("tiling").and_then(|v| tiling::Tiling::from_json(&v))
            {
                // Saved before workspaces: it's the first one.
                self.ws = workspaces::Workspaces::from_tiling(tiling);
            }
            self.ws.publish();
        }
    }

    fn save(&mut self) {
        host::kv_set("workspaces", Some(&self.ws.to_json().to_string()));
        // What a build from before workspaces reads: the one on screen.
        host::kv_set("tiling", Some(&self.ws.tiling().to_json().to_string()));
        self.ws.publish();
    }

    /// Draw panes as `chrome` from now on, and remember it.
    fn set_chrome(&mut self, chrome: tiling::Chrome) {
        if chrome != self.chrome {
            self.chrome = chrome;
            host::kv_set(PANE_STYLE_KEY, Some(chrome.name()));
            self.apply_chrome();
        }
    }

    /// The host draws the lines between a split's panes (the `divider`
    /// token). Islands have gaps there instead, so they hide the lines; the
    /// host then draws the handles as rounded pills in the gaps.
    fn apply_chrome(&self) {
        match self.chrome {
            tiling::Chrome::Flat => host::set_theme(&[]),
            tiling::Chrome::Islands => host::set_theme(&[("divider".to_owned(), 0x0000_0000)]),
        }
    }

    /// Settings › Layout mounts this under the layout picker.
    fn settings(&self, hl: Option<&str>) -> El {
        let option = |chrome: tiling::Chrome, title: &str, detail: &str| {
            let on = self.chrome == chrome;
            div()
                .flex_1()
                .flex_row()
                .items_center()
                .gap(12.)
                .p(8.)
                .rounded(8.)
                .border_1()
                .border_color(if on { "accent" } else { "border" })
                .when(on, |d| d.bg("accent-soft"))
                .when(!on, |d| d.hover(|s| s.bg("surface-hover")))
                .cursor_pointer()
                .on_click(action("pane-style", chrome.name()))
                .child(chrome_preview(chrome))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .gap(2.)
                        .child(text(title.to_owned()).text_sm().medium().text_color("text"))
                        .child(text(detail.to_owned()).text_xs().text_color("text-muted")),
                )
        };
        div().flex_col().gap(10.).child(settings_heading("Panes", hl == Some("panes"))).child(
            div()
                .flex_row()
                .gap(8.)
                .child(option(
                    tiling::Chrome::Flat,
                    "Edge to edge",
                    "Lines between panes; the most room",
                ))
                .child(option(
                    tiling::Chrome::Islands,
                    "Islands",
                    "Rounded panes with gaps between them",
                )),
        )
    }

    fn tiling(&mut self) -> &mut tiling::Tiling {
        self.ws.tiling_mut()
    }

    /// Show `reference` (an `open` request). Something another workspace
    /// shows is revealed there (unless it's a panel, which opens here, or
    /// the request says to replace: ⌥-click in the sidebar).
    fn open(&mut self, reference: &str, placement: Placement) -> bool {
        if placement == Placement::Auto
            && !reference.starts_with("panel:")
            && !self.ws.tiling().shows(reference)
            && let Some(ix) = self.ws.elsewhere(reference)
        {
            return self.ws.reveal_in(ix, reference);
        }
        self.tiling().open(reference, placement)
    }

    /// Note a panel the user went to in a pane (the host notes threads,
    /// files and terminals itself), so pickers and ⌘K list it as recent.
    /// Once per arrival: staying in it doesn't count again, so it doesn't
    /// pass whatever the user does from there (a ⌘K command…).
    fn note_visit(&mut self) {
        match self.ws.tiling().focused_panel() {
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

    /// Tell the composer which pane the accent marks when that changes, so
    /// it outlines only that pane's card. It can't tell from focus alone
    /// when the keyboard goes to something we draw ourselves: an empty
    /// pane's picker, a panel pane's header.
    fn publish_accent(&mut self) {
        if !Self::showing() {
            return;
        }
        let slot = self.ws.tiling().command_slot();
        if self.published_accent.as_ref() != Some(&slot) {
            host::call_plugin("hal.composer", "focused-pane", std::slice::from_ref(&slot));
            self.published_accent = Some(slot);
        }
    }

    /// Tell ⌘K which way the on/off commands stand, when that changes: focus
    /// mode says Enter or Exit, and those that are on get a tick.
    fn publish_command_states(&mut self) {
        let now = CommandStates {
            focus_mode: self.ws.tiling().in_focus_mode(),
            sidebar: self.ws.tiling().shows_sidebar(),
            chrome: self.chrome,
        };
        if self.published_states == Some(now) {
            return;
        }
        self.published_states = Some(now);
        let state = |title: Option<&str>, on: bool| CommandState {
            title: title.map(str::to_owned),
            on: Some(on),
        };
        let focus_title = if now.focus_mode {
            "Pane: Exit focus mode"
        } else {
            "Pane: Enter focus mode (only this pane, centred)"
        };
        host::set_command_state("focus-mode", &state(Some(focus_title), now.focus_mode));
        host::set_command_state("toggle-sidebar", &state(None, now.sidebar));
        host::set_command_state(
            "panes-islands",
            &state(None, now.chrome == tiling::Chrome::Islands),
        );
        host::set_command_state("panes-flat", &state(None, now.chrome == tiling::Chrome::Flat));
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
        f(self.tiling());
        self.save();
        self.note_visit();
        self.publish_accent();
    }

    /// A command that rearranges the panes: it leaves focus mode first, so
    /// the user sees what they arrange.
    fn arrange(&mut self, f: impl FnOnce(&mut tiling::Tiling)) {
        self.command(|t| {
            t.leave_focus_mode();
            f(t);
        });
    }

    /// ⌘W on the last pane does nothing: with other workspaces to fall back
    /// on, say that ⇧⌘W closes this one (unless that's unbound).
    fn close_pane(&mut self) {
        let last = Self::showing() && self.ws.tiling().closing_last();
        self.command(|t| {
            t.close_focused();
        });
        if last && self.ws.has_tabs() && close_workspace_keys().is_some() {
            self.notice_generation = self.notice_generation.wrapping_add(1);
            self.last_pane_notice = true;
            host::set_timer(NOTICE_MS, &format!("{NOTICE_TIMER}{}", self.notice_generation));
        }
    }

    /// "Press ⇧⌘W to close this workspace": a pill at the top centre, like
    /// the one ⌘Q shows.
    fn notice(&self, width: f32) -> Option<El> {
        if !self.last_pane_notice {
            return None;
        }
        let label = format!("Last pane: press {} to close this workspace", close_workspace_keys()?);
        // Plugins can't size to content and centre at once: estimate.
        #[allow(clippy::cast_precision_loss, reason = "a label's length is tiny")]
        let w = (label.chars().count() as f32 * 7.4 + 34.).min(width);
        Some(
            div().absolute().top(48.).left(((width - w) / 2.).max(0.)).w(w).child(
                div()
                    .w_full()
                    .flex_row()
                    .justify_center()
                    .px(16.)
                    .py(8.)
                    .rounded_full()
                    .bg("surface-raised")
                    .border_1()
                    .border_color("border-strong")
                    .shadow()
                    .text_sm()
                    .medium()
                    .text_color("text")
                    .nowrap()
                    .child(text(label)),
            ),
        )
    }

    /// A workspace command; it also switches back to tiling.
    fn ws_command(&mut self, f: impl FnOnce(&mut workspaces::Workspaces)) {
        if !Self::showing() {
            host::set_layout(LAYOUT);
        }
        f(&mut self.ws);
        self.save();
        self.note_visit();
    }
}

/// What closes a workspace now, as macOS writes it ("⇧⌘W"); none if unbound.
fn close_workspace_keys() -> Option<String> {
    let id = format!("{ID}/close-workspace");
    let binding = host::keybindings().into_iter().find(|k| k.id == id)?;
    binding.keys.first().map(|k| util::pretty_keys(k))
}

/// The options of `open-at <reference> [options]`, as `hal open` takes
/// them: `--beside`, `--replace` or `--tab` (else reveal or show it in the
/// pane), `--workspace <n|name|new>`, `--pane <pane>` (`pane-<id>`, as
/// `hal views` lists them, or just the id) and `--focus` (go there).
/// `--check` only says whether that workspace and pane are there, changing
/// nothing (the reference is ignored).
#[derive(Debug, PartialEq)]
struct OpenAt<'a> {
    how: tiling::How,
    workspace: Option<&'a str>,
    pane: Option<u32>,
    focus: bool,
    check: bool,
}

impl<'a> OpenAt<'a> {
    fn parse(options: &'a [String]) -> Result<Self, String> {
        let mut target = OpenAt {
            how: tiling::How::Auto,
            workspace: None,
            pane: None,
            focus: false,
            check: false,
        };
        let mut how = None;
        let mut it = options.iter();
        while let Some(option) = it.next() {
            let mut value =
                || it.next().map(String::as_str).ok_or_else(|| format!("{option} needs a value."));
            match option.as_str() {
                "--beside" | "--replace" | "--tab" if how.is_some_and(|h| h != option.as_str()) => {
                    return Err("Give one of --beside, --replace and --tab.".into());
                }
                "--beside" | "--replace" | "--tab" => how = Some(option.as_str()),
                "--workspace" => target.workspace = Some(value()?),
                "--pane" => {
                    let pane = value()?;
                    let id = pane.strip_prefix("pane-").unwrap_or(pane);
                    target.pane = Some(id.parse().map_err(|_| {
                        format!("“{pane}” isn't a pane: `hal views` names them pane-<id>.")
                    })?);
                }
                "--focus" => target.focus = true,
                "--check" => target.check = true,
                other => return Err(format!("open-at has no option “{other}”.")),
            }
        }
        target.how = match how {
            Some("--beside") => tiling::How::Beside,
            Some("--replace") => tiling::How::Replace,
            Some("--tab") => tiling::How::Tab,
            _ => tiling::How::Auto,
        };
        Ok(target)
    }
}

impl Plugin for Layouts {
    fn manifest(&self) -> Manifest {
        let manifest = manifest(ID, "Layouts")
            .description("The tiling layout: panes split any way you like")
            .layout("tiling", "Tiling", "Panes split any way you like; drag to move and resize")
            // Settings › Layout mounts it (and lists it for search).
            .panel(SETTINGS, "Panes")
            .command("panes-islands", "Layout: Islands (rounded panes, gaps between them)", None)
            .command("panes-flat", "Layout: Edge to edge panes", None)
            .command("toggle-sidebar", "Toggle sidebar", Some("cmd-b"))
            .command("focus-mode", FOCUS_MODE_TITLE, Some("cmd-shift-f"))
            .command("split-right", "Pane: Split right", Some("cmd-d"))
            .command("split-down", "Pane: Split down", Some("cmd-shift-d"))
            .command("pick-here", "Pane: New, in place (choose what it shows)", Some("cmd-n"))
            .command("new-pane", "Pane: New (place it with the arrow keys)", Some("cmd-p"))
            .command("move-pane", "Pane: Move (place it with the arrow keys)", Some("cmd-shift-p"))
            .command("move-pane-to-workspace", "Pane: Move to another workspace…", None)
            .command("new-thread-pane", "New thread in a new pane", Some("cmd-shift-n"))
            .command("close-pane", "Pane: Close (its tab, if it has several)", Some("cmd-w"))
            .command("undo-close", "Pane: Reopen the pane or tab just closed (undo)", Some("cmd-z"))
            .command(
                "redo-close",
                "Pane: Close again what was reopened (redo)",
                Some("cmd-shift-z"),
            )
            .command("new-tab", "Pane: New tab", Some("cmd-t"))
            .command("next-tab", "Pane: Next tab", Some("ctrl-tab"))
            .command("previous-tab", "Pane: Previous tab", Some("ctrl-shift-tab"))
            .command("rename-tab", "Pane: Rename tab…", None)
            .command("back", "Pane: Back to what it showed before", Some("cmd-["))
            .command("forward", "Pane: Forward", Some("cmd-]"))
            .command("focus-left", "Pane: Focus the one to the left", Some("cmd-alt-left"))
            .command("focus-right", "Pane: Focus the one to the right", Some("cmd-alt-right"))
            .command("focus-up", "Pane: Focus the one above", Some("cmd-alt-up"))
            .command("focus-down", "Pane: Focus the one below", Some("cmd-alt-down"))
            // Resize mode (see `tiling::resize`): the ids are older than it.
            .command(
                "boundary-left",
                "Pane: Resize from its left edge (then arrows move it)",
                Some("cmd-ctrl-left"),
            )
            .command(
                "boundary-right",
                "Pane: Resize from its right edge (then arrows move it)",
                Some("cmd-ctrl-right"),
            )
            .command(
                "boundary-up",
                "Pane: Resize from its top edge (then arrows move it)",
                Some("cmd-ctrl-up"),
            )
            .command(
                "boundary-down",
                "Pane: Resize from its bottom edge (then arrows move it)",
                Some("cmd-ctrl-down"),
            )
            .command("reset-tiling", "Layout: Reset panes", None)
            .command("equalize", "Layout: Equalize pane sizes", Some("cmd-ctrl-="))
            .command("flip-split", "Pane: Flip split (side by side ↔ stacked)", None)
            .command("new-workspace", "Workspace: New", Some("cmd-shift-t"))
            .command("close-workspace", "Workspace: Close", Some("cmd-shift-w"))
            .command("next-workspace", "Workspace: Next", Some("cmd-shift-]"))
            .command("previous-workspace", "Workspace: Previous", Some("cmd-shift-["))
            .command("workspace-menu", "Workspace: Rename or set project…", None);
        let manifest = (1..=9).fold(manifest, |m, n| {
            m.command(
                &format!("workspace-{n}"),
                &format!("Workspace: Go to {n}"),
                Some(&format!("cmd-{n}")),
            )
        });
        // ⌃1…⌃9, then ⌃0 for the tenth: panes row by row, left to right.
        let manifest = (1..=tiling::PANE_NUMBERS).fold(manifest, |m, n| {
            let key = n % tiling::PANE_NUMBERS;
            m.command(
                &format!("focus-pane-{n}"),
                &format!("Pane: Focus pane {n}"),
                Some(&format!("ctrl-{key}")),
            )
        });
        tiling::Preset::ALL
            .iter()
            .fold(manifest, |m, (_, name, title)| {
                m.command(name, &format!("Layout: {title}"), None)
            })
            .build()
    }

    fn init(&mut self, previous: Option<String>) {
        // Tabs and workspaces reorder along their strips: a line shows where.
        host::list_drops(&[
            ("tab-drop".into(), Axis::Horizontal),
            ("ws-drop".into(), Axis::Horizontal),
        ]);
        // A click on a divider selects it for the resize keys.
        host::divider_clicks(tiling::DIVIDER_CLICK);
        // State from a build before workspaces has none: load what's saved instead.
        let has_workspaces =
            previous.as_deref().and_then(Value::parse).is_some_and(|v| v.get("ws").is_some());
        if has_workspaces && let Some(saved) = util::restore::<Layouts>(previous) {
            *self = saved;
            self.loaded = true;
            self.ws.publish();
        }
        self.chrome = host::kv_get(PANE_STYLE_KEY)
            .and_then(|s| tiling::Chrome::parse(&s))
            .unwrap_or_default();
        self.apply_chrome();
        host::watch_modifiers(Some(MODIFIERS_TIMER), NUMBERS_DELAY_MS);
        // Before anything draws: ⌘K may be what the user opens first.
        self.load();
        self.publish_command_states();
    }

    fn save_state(&self) -> Option<String> {
        util::save(self)
    }

    /// `open-choosing` (the host's, for `host::open_choosing`): ⌘P's ghost
    /// carrying the reference, so the user places its pane. `open-in-tab`
    /// (`host::open_in_tab`): a new tab in the pane last used.
    /// `show-instead <old> <new>` (the Files panel's click): `new` in the
    /// pane showing `old`, else beside. `open-at <reference> [options]`
    /// (`hal open --workspace/--pane`, see [`OpenAt`]) and `workspaces`
    /// (`hal views`). `pane-style <flat|islands>`: how panes are drawn, as
    /// in Settings › Layout.
    fn call(
        &mut self,
        method: &str,
        args: Vec<String>,
        _caller: &Caller,
    ) -> Result<String, String> {
        match (method, args.as_slice()) {
            ("pane-style", [style]) => {
                let chrome = tiling::Chrome::parse(style).ok_or_else(|| format!("No pane style “{style}”: flat or islands."))?;
                self.set_chrome(chrome);
                self.publish_command_states();
                Ok(String::new())
            }
            ("pane-style", _) => Err("pane-style takes one style: flat or islands.".into()),
            ("open-choosing", [reference]) if Self::showing() => {
                self.load();
                self.tiling().new_pane_showing(reference);
                Ok(String::new())
            }
            // A new tab in the pane last used (the host's, for `host::open_in_tab`).
            ("open-in-tab", [reference]) if Self::showing() => {
                self.load();
                self.tiling().open_in_tab(reference);
                self.save();
                Ok(String::new())
            }
            // The Files panel: `new` in the pane showing `old` (a preview).
            ("show-instead", [old, new]) if Self::showing() => {
                self.load();
                self.tiling().show_instead(old, new);
                self.save();
                Ok(String::new())
            }
            // `hal open --workspace/--pane`: where it's told, quietly.
            ("open-at", [reference, options @ ..]) if Self::showing() => {
                self.load();
                let target = OpenAt::parse(options)?;
                let projects = host::projects();
                if target.check {
                    self.ws.locate(target.workspace, target.pane, &projects)?;
                    return Ok(String::new());
                }
                let landed = self.ws.open_at(reference, target.how, target.workspace, target.pane, target.focus, &projects)?;
                self.save();
                if target.focus {
                    self.note_visit();
                }
                Ok(landed)
            }
            // `hal views`: every workspace's panes and tabs.
            ("workspaces", []) if Self::showing() => {
                self.load();
                Ok(self.ws.describe())
            }
            // Another layout is shown: the host opens it beside instead.
            ("open-choosing" | "open-in-tab", [_]) | ("show-instead", [_, _]) | ("open-at", [_, ..]) | ("workspaces", []) => {
                Err("The tiling layout isn't shown.".into())
            }
            ("open-at", []) => Err(
                "open-at takes a reference, then [--beside|--replace|--tab] [--workspace <n|name|new>] [--pane <pane>] [--focus] [--check]."
                    .into(),
            ),
            ("workspaces", _) => Err("workspaces takes nothing.".into()),
            ("open-choosing" | "open-in-tab", _) => Err(format!("{method} takes one reference.")),
            ("show-instead", _) => Err("show-instead takes two references: the one shown, and the one to show instead.".into()),
            _ => Err(format!("No method \"{method}\".")),
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        if !Self::showing() {
            return;
        }
        self.load();
        let changed = match event {
            HostEvent::FocusChanged(Some(view)) => self.tiling().focus_view(view),
            // A thread became active without being opened (New thread, Customize…):
            // show it, unless a pane already does (in another workspace too).
            HostEvent::ActiveThreadChanged(Some(thread)) => {
                self.active = Some(thread.clone());
                let reference = Ref::thread(&thread).as_string();
                if std::mem::take(&mut self.closed_active)
                    && !self.ws.tiling().shows_thread(&thread)
                {
                    // The host's pick after the archive: activate what the
                    // focused pane shows instead (if it shows a thread).
                    if let Some(shown) = self.ws.tiling().command_thread() {
                        host::select_thread(&shown);
                    }
                    false
                } else if !self.ws.tiling().awaits_thread()
                    && !self.ws.tiling().shows(&reference)
                    && let Some(ix) = self.ws.elsewhere(&reference)
                {
                    self.ws.reveal_in(ix, &reference)
                } else {
                    self.tiling().thread_activated(&thread)
                }
            }
            // Archived or deleted: close its panes, in every workspace (the
            // last one stays).
            HostEvent::ThreadDeleted(thread) => {
                let mut closed = false;
                for tiling in self.ws.all_mut() {
                    closed |= tiling.close_thread(&thread);
                }
                self.closed_active = closed && self.active.as_deref() == Some(thread.as_str());
                // A workspace off screen whose last pane showed it: nothing
                // points that pane elsewhere until it's drawn, and until then
                // the host was told the thread is still shown.
                let blanked = self.ws.blank_offscreen(&thread);
                closed || blanked
            }
            _ => false,
        };
        if changed {
            self.save();
            self.note_visit();
        }
        self.publish_accent();
        self.publish_command_states();
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        if view.surface == SETTINGS {
            return self.settings(highlighted_setting(view).as_deref());
        }
        self.load();
        self.active = host::active_thread();
        let mut changed = self.tiling().fix_threads();
        // A thread made active before we loaded (launching with a folder
        // starts one) never reached `on_host_event`: show it now, unless a
        // workspace does.
        if !std::mem::replace(&mut self.started, true)
            && let Some(thread) = host::active_thread()
        {
            let reference = Ref::thread(thread).as_string();
            if self.ws.elsewhere(&reference).is_none() {
                changed |= self.tiling().open(&reference, Placement::Auto);
            }
        }
        if changed {
            self.save();
        }
        self.ws.note_elsewhere();
        // Changes mostly come with a save, which says them; this catches the rest.
        self.ws.publish_context();
        self.publish_accent();
        self.publish_command_states();
        // With several workspaces, their tabs take the title bar (not in
        // focus mode: the pane's own tabs do).
        let layout = if self.ws.shows_bar() && !self.ws.tiling().in_focus_mode() {
            div().size_full().flex_col().child(self.ws.render_bar(self.chrome)).child(
                div().flex_1().min_h_0().child(self.ws.tiling().render(
                    view.width,
                    false,
                    self.chrome,
                    self.numbered,
                )),
            )
        } else {
            self.ws.tiling().render(view.width, true, self.chrome, self.numbered)
        };
        if !self.picker_ticking && self.ws.tiling().shows_picker() {
            self.picker_ticking = true;
            host::set_timer(PICKER_TICK_MS, PICKER_TICK);
        }
        match self.notice(view.width) {
            Some(notice) => div().relative().size_full().child(layout).child(notice),
            None => layout,
        }
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        self.load();
        let changed = match event {
            UiEvent::OpenRequested(request) => self.open(&request.reference, request.placement),
            // Closed wherever it's shown, in every workspace.
            UiEvent::CloseRequested(reference) => {
                let mut closed = false;
                for tiling in self.ws.all_mut() {
                    closed |= tiling.close_reference(&reference);
                }
                closed
            }
            UiEvent::Command(command) => {
                match command.as_str() {
                    "panes-islands" => self.set_chrome(tiling::Chrome::Islands),
                    "panes-flat" => self.set_chrome(tiling::Chrome::Flat),
                    "toggle-sidebar" => self.command(tiling::Tiling::toggle_sidebar),
                    "focus-mode" => self.command(tiling::Tiling::toggle_focus_mode),
                    "split-right" => self.arrange(|t| t.split_focused(Axis::Horizontal)),
                    "split-down" => self.arrange(|t| t.split_focused(Axis::Vertical)),
                    "pick-here" => self.command(tiling::Tiling::pick_here),
                    "new-pane" => self.arrange(tiling::Tiling::new_pane),
                    "move-pane" => self.arrange(tiling::Tiling::move_pane),
                    "new-thread-pane" => self.command(tiling::Tiling::new_thread_pane),
                    "new-tab" => self.command(tiling::Tiling::new_tab),
                    "rename-tab" => self.command(tiling::Tiling::rename_tab),
                    "next-tab" => self.command(|t| {
                        t.cycle_tab(true);
                    }),
                    "previous-tab" => self.command(|t| {
                        t.cycle_tab(false);
                    }),
                    "close-pane" => self.close_pane(),
                    "undo-close" => self.command(|t| {
                        t.undo_close();
                    }),
                    "redo-close" => self.command(|t| {
                        t.redo_close();
                    }),
                    "back" => self.command(|t| {
                        t.go(false);
                    }),
                    "forward" => self.command(|t| {
                        t.go(true);
                    }),
                    "reset-tiling" => self.arrange(tiling::Tiling::reset),
                    "equalize" => self.arrange(|t| {
                        t.equalize();
                    }),
                    "flip-split" => self.arrange(|t| {
                        t.flip_split();
                    }),
                    "new-workspace" => self.ws_command(workspaces::Workspaces::add),
                    "move-pane-to-workspace" => {
                        self.ws_command(workspaces::Workspaces::open_mover_for_focused);
                    }
                    "close-workspace" => {
                        self.last_pane_notice = false;
                        self.ws_command(|w| {
                            w.close(w.active);
                        });
                    }
                    "next-workspace" => self.ws_command(|w| {
                        w.step(true);
                    }),
                    "previous-workspace" => self.ws_command(|w| {
                        w.step(false);
                    }),
                    // Its menu hangs from the workspaces' bar, which focus mode hides.
                    "workspace-menu" => self.ws_command(|w| {
                        w.tiling_mut().leave_focus_mode();
                        w.menu_for_active();
                    }),
                    c if let Some(n) = c
                        .strip_prefix("workspace-")
                        .and_then(|n| n.parse::<usize>().ok()?.checked_sub(1)) =>
                    {
                        self.ws_command(|w| {
                            w.switch(n);
                        });
                    }
                    c if let Some(preset) = tiling::Preset::from_command(c) => {
                        self.arrange(|t| t.apply_preset(preset));
                    }
                    // ⌃⌘ + arrow: select that edge for the arrows to move.
                    c if let Some(dir) =
                        c.strip_prefix("boundary-").and_then(tiling::Dir::from_key) =>
                    {
                        self.arrange(|t| {
                            if t.select_edge(dir) {
                                tiling::focus_resize_field();
                            }
                        });
                    }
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
                    c if let Some(n) = c
                        .strip_prefix("focus-pane-")
                        .and_then(|n| n.parse::<usize>().ok()?.checked_sub(1)) =>
                    {
                        self.command(|t| {
                            t.focus_number(n);
                        });
                    }
                    _ => {}
                }
                self.publish_command_states();
                return;
            }
            UiEvent::Action(a)
                if let Some(chrome) =
                    a.strip_prefix("pane-style:").and_then(tiling::Chrome::parse) =>
            {
                self.set_chrome(chrome);
                self.publish_command_states();
                return;
            }
            UiEvent::Timer(token) if token == MODIFIERS_TIMER => {
                self.numbered = host::held_modifiers() == ["ctrl"];
                return;
            }
            // Draw again; that sets the next tick if a picker is still up.
            UiEvent::Timer(token) if token == PICKER_TICK => {
                self.picker_ticking = false;
                host::request_render();
                return;
            }
            UiEvent::Timer(token) if token.starts_with(NOTICE_TIMER) => {
                if token.strip_prefix(NOTICE_TIMER).and_then(|g| g.parse().ok())
                    == Some(self.notice_generation)
                {
                    self.last_pane_notice = false;
                }
                false
            }
            event => match self.ws.handle(&event) {
                Some(changed) => changed,
                None => {
                    self.ws.note_elsewhere();
                    self.tiling().handle(&event)
                }
            },
        };
        if changed {
            self.save();
        }
        self.note_visit();
        self.publish_accent();
        self.publish_command_states();
    }
}

/// A thumbnail of two panes drawn as `chrome`, for its settings card.
fn chrome_preview(chrome: tiling::Chrome) -> El {
    let islands = chrome == tiling::Chrome::Islands;
    let pane = |w: f32| {
        div()
            .w(w)
            .h_full()
            .flex_none()
            .p(4.)
            .gap(3.)
            .when(islands, |d| d.rounded(4.).border_1().border_color("border-strong"))
            .child(div().w(14.).h(3.).rounded(2.).bg("text-muted"))
            .child(div().w(10.).h(3.).rounded(2.).bg("text-faint"))
    };
    div()
        .flex_row()
        .w(64.)
        .h(40.)
        .flex_none()
        .rounded(5.)
        .overflow_hidden()
        .border_1()
        .border_color("border-strong")
        .bg("app-bg")
        .when(islands, |d| d.p(3.).gap(3.).child(pane(22.)).child(pane(30.)))
        .when(!islands, |d| {
            d.child(pane(24.)).child(div().w(1.).h_full().bg("border-strong")).child(pane(37.))
        })
}

export_plugin!(Layouts);

#[cfg(test)]
mod tests {
    use super::*;

    fn args(options: &[&str]) -> Vec<String> {
        options.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn open_at_reads_hal_opens_options() {
        let all = args(&["--tab", "--workspace", "Workers", "--pane", "pane-1048577", "--focus"]);
        assert_eq!(
            OpenAt::parse(&all),
            Ok(OpenAt {
                how: tiling::How::Tab,
                workspace: Some("Workers"),
                pane: Some(1_048_577),
                focus: true,
                check: false
            })
        );
        assert!(OpenAt::parse(&args(&["--check"])).unwrap().check);
        assert_eq!(OpenAt::parse(&args(&["--pane", "7"])).unwrap().pane, Some(7));
        assert_eq!(OpenAt::parse(&[]).unwrap().how, tiling::How::Auto);
        assert_eq!(
            OpenAt::parse(&args(&["--beside", "--beside"])).unwrap().how,
            tiling::How::Beside
        );
        for bad in
            [&["--beside", "--tab"][..], &["--pane", "sidebar"], &["--workspace"], &["--wat"]]
        {
            assert!(OpenAt::parse(&args(bad)).is_err(), "{bad:?}");
        }
    }
}
