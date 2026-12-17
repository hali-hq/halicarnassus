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

mod closing;
mod membership;
mod settings;
mod tiling;
mod update_button;
mod workspaces;

use hal_sdk::{
    interests::{Interest, Topic},
    json::{Persist, Value},
    *,
};
use settings::{OPEN_THREAD_PLACEMENT, OpenThreadPlacement};

const ID: &str = "hal.layouts";
const LAYOUT: &str = "hal.layouts/tiling";
const TITLEBAR_H: f32 = 44.;
/// Where a row along the window's top starts: past the Mac's traffic
/// lights, else `inset` in.
fn title_row_left(inset: f32) -> f32 {
    match hal_sdk::util::window_controls_room() {
        (0., _) => inset,
        (lights, _) => lights,
    }
}

/// How far in a row along the window's top ends: `inset`, plus room for the
/// window buttons off the Mac.
fn title_row_right(inset: f32) -> f32 {
    inset + hal_sdk::util::window_controls_room().1
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenOrigin {
    General,
    Navigate,
}

#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags (a menu, a notice, load and start state, pane numbers), not one state"
)]
struct Layouts {
    ws: workspaces::Workspaces,
    open_thread_placement: OpenThreadPlacement,
    open_thread_placement_menu: bool,
    loaded: bool,
    /// The first render made sure the active thread is on screen.
    started: bool,
    /// The pane and panel last noted as a visit (`note_visit`), while that
    /// pane keeps the focus.
    noted: Option<(u32, String)>,
    /// The active thread as of the last event or render.
    active: Option<String>,
    /// The active thread was archived (or deleted): the host makes another
    /// thread active next. That pick is part of the archive, so what its
    /// navigation drops of a terminal is released, as the archive's own
    /// closes are (`workspaces::released`); a user's own navigation isn't.
    /// `true`: its pane closed too, and the pick shouldn't take over a pane
    /// that's left.
    archived_active: Option<bool>,
    /// ⌘W on the last pane, with other workspaces open: a notice saying
    /// ⇧⌘W closes the workspace, while it lasts.
    last_pane_notice: bool,
    /// Bumped on each showing, so an earlier timer doesn't take down a
    /// later notice.
    notice_generation: u32,
    /// A picker is on screen and a [`PICKER_TICK`] timer is set, to draw it
    /// again so its "5 min ago"s stay current: its token and how long it
    /// waits.
    picker_tick: Option<(String, u32)>,
    /// The pane slot last told to the composer (`publish_accent`).
    published_accent: Option<String>,
    /// What the on/off commands were last said to be (`publish_command_states`).
    published_states: Option<CommandStates>,
    /// The panes' drag cards as last sent (`publish_drag_cards`): payload,
    /// icon, title and size in whole px.
    published_cards: Vec<(String, Option<String>, String, i32, i32)>,
    /// ⌃ alone has been held a moment: each pane shows the digit that goes
    /// to it (`host::watch_modifiers`).
    numbered: bool,
    /// The update button's card, while it's open (`update_button`).
    update_card: Option<update_button::Card>,
}

/// Where the commands ⌘K ticks stand: focus mode, the sidebar.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CommandStates {
    focus_mode: bool,
    sidebar: bool,
}
persist!(Layouts { ws, open_thread_placement });

/// How long the last-pane notice stays, as long as ⌘Q's.
const NOTICE_MS: u32 = 1500;
const NOTICE_TIMER: &str = "last-pane-notice:";
/// The modifier that numbers panes while held, and focuses one with a digit:
/// ⌃ on the Mac, Alt elsewhere (where Ctrl is `cmd`, the tabs').
fn pane_numbers_modifier() -> &'static str {
    if hal_sdk::util::mac_keys() { "ctrl" } else { "alt" }
}

/// What `host::watch_modifiers` tells us with.
const MODIFIERS_TIMER: &str = "modifiers";
/// How long ⌃ is held before the panes show their numbers: long enough
/// that ⌃C in a terminal or ⌃Tab doesn't flash them, short enough to look
/// before pressing a digit (the shortcut card comes later).
const NUMBERS_DELAY_MS: u32 = 300;

/// How often a picker on screen draws again, so the time since each thread
/// was last active is never more than this out of date: often while a
/// thread's says seconds ("12 s ago"), else once a minute.
const PICKER_TICK_MS: u32 = 60_000;
const PICKER_TICK_FAST_MS: u32 = 10_000;
const PICKER_TICK: &str = "picker-tick";
/// The focus mode command's title (Settings › Keybindings); ⌘K says which
/// way it goes now (`publish_command_states`).
const FOCUS_MODE_TITLE: &str = "Pane: Enter or exit focus mode (only this pane, centred)";

impl Layouts {
    /// `thread` became active (`ActiveThreadChanged`). After the active
    /// thread's archive, this is the host's pick of the next: what its
    /// navigation drops of a terminal is released.
    fn active_thread_changed(&mut self, thread: &str) -> bool {
        let archived = self.archived_active.take();
        let held = if archived.is_some() { self.ws.held_terminals() } else { Vec::new() };
        let changed = self.activated(thread, archived == Some(true));
        if archived.is_some() && changed {
            self.ws.release_dropped(&held);
        }
        changed
    }

    /// Thread `thread` was archived or deleted (`ThreadDeleted`): close its
    /// panes, in every workspace (the last one stays).
    fn thread_deleted(&mut self, thread: &str) -> bool {
        // What closing its panes drops of a terminal is parked, not
        // ended (`workspaces::released`).
        let held = self.ws.held_terminals();
        let mut closed = false;
        for tiling in self.ws.all_mut() {
            closed |= tiling.close_thread(thread);
        }
        // Kept across other deletions until the replacement arrives: the
        // host may make it first (a new chat's folder), and an unrelated
        // archive meanwhile mustn't clear it.
        if self.active.as_deref() == Some(thread) {
            self.archived_active = Some(closed);
        }
        // A workspace off screen whose last pane showed it: nothing
        // points that pane elsewhere until it's drawn, and until then
        // the host was told the thread is still shown.
        let blanked = self.ws.blank_offscreen(thread);
        if closed || blanked {
            self.ws.release_dropped(&held);
        }
        closed || blanked
    }

    /// `thread` became active without being opened (New thread,
    /// Customize…, the host's pick after an archive): show it, unless a
    /// pane already does (in another workspace too). Returns whether the
    /// layout changed. `closed_active`: the archived active thread's pane
    /// closed, so the host's pick doesn't take over one that's left.
    fn activated(&mut self, thread: &str, closed_active: bool) -> bool {
        self.active = Some(thread.to_owned());
        let mut draft_moved = false;
        if hal_sdk::is_remote(thread) {
            for tiling in self.ws.all_mut() {
                draft_moved |= tiling.move_started_drafts(hal_sdk::remote::draft_thread);
            }
        }
        let reference = Ref::thread(thread).as_string();
        let activated = if closed_active && !self.ws.tiling().shows_thread(thread) {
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
            self.tiling().thread_activated(thread)
        };
        draft_moved || activated
    }

    /// Set the picker's next tick, unless one is set that's soon enough.
    /// A sooner one replaces a slower one; the slower one then lapses.
    /// Reuses `fetched_threads` when the picker render already loaded them,
    /// and skips `host::threads()` while a tick is already armed.
    fn tick_picker(&mut self, fetched_threads: Option<&[ThreadSummary]>) {
        if self.picker_tick.as_ref().is_some_and(|(_, set)| *set == PICKER_TICK_FAST_MS) {
            return;
        }
        if self.picker_tick.is_some() && fetched_threads.is_none() {
            return;
        }
        let now = host::now();
        // Threads last active under a minute ago say so in seconds.
        let owned;
        let threads = match fetched_threads {
            Some(t) => t,
            None => {
                owned = host::threads();
                &owned
            }
        };
        let seconds = threads
            .iter()
            .any(|t| t.status != ThreadStatus::Running && now.saturating_sub(t.updated_at) < 60);
        let ms = if seconds { PICKER_TICK_FAST_MS } else { PICKER_TICK_MS };
        if self.picker_tick.as_ref().is_some_and(|(_, set)| *set <= ms) {
            return;
        }
        let token = timer_token(PICKER_TICK);
        host::set_timer(ms, &token);
        self.picker_tick = Some((token, ms));
    }

    fn load(&mut self) {
        if !self.loaded {
            self.loaded = true;
            self.open_thread_placement = host::kv_get(OPEN_THREAD_PLACEMENT)
                .as_deref()
                .and_then(OpenThreadPlacement::parse)
                .unwrap_or_default();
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
            self.ws.tiling().scroll_all_current_tabs_into_view();
        }
    }

    fn save(&mut self) {
        host::kv_set("workspaces", Some(&self.ws.to_json().to_string()));
        // What a build from before workspaces reads: the one on screen.
        host::kv_set("tiling", Some(&self.ws.tiling().to_json().to_string()));
        self.ws.publish();
    }

    fn tiling(&mut self) -> &mut tiling::Tiling {
        self.ws.tiling_mut()
    }

    /// Which other workspace an `open` request should jump to, if any.
    fn open_target_workspace(&self, reference: &str, placement: Placement) -> Option<usize> {
        if placement == Placement::Auto
            && !opens_in_current_workspace(reference)
            && !self.ws.tiling().shows(reference)
        {
            self.ws.elsewhere(reference)
        } else {
            None
        }
    }

    /// Show `reference` from an open request. Only automatic thread opens
    /// consider ancestors, project tags, and the opening preference.
    fn open(&mut self, reference: &str, placement: Placement, origin: OpenOrigin) -> bool {
        if placement == Placement::Auto
            && let Some(thread) = reference.strip_prefix("thread:").filter(|id| !id.is_empty())
        {
            let Some(landed) = self.ws.place_thread(
                thread,
                reference,
                origin,
                self.open_thread_placement,
                |id| {
                    if hal_sdk::is_remote(id) {
                        host::remote_thread_info(id).and_then(|remote| remote.summary.parent)
                    } else {
                        host::thread(id).and_then(|local| local.parent)
                    }
                },
                |id| {
                    thread_project(id, host::projects, |id| {
                        host::remote_thread_info(id).map(|remote| remote.project)
                    })
                },
            ) else {
                return false;
            };
            tiling::after_replace_in_pane(landed.pane, reference);
            return landed.changed;
        }
        if let Some(ix) = self.open_target_workspace(reference, placement) {
            return self.ws.reveal_in(ix, reference);
        }
        self.tiling().open(reference, placement)
    }

    fn finish_event(&mut self, changed: bool) {
        if changed {
            self.save();
        }
        self.sync_interests();
        self.note_visit();
        self.publish_accent();
        self.publish_command_states();
    }

    /// Subscribe to the topics this layout reads. `Topic::Files` is only
    /// included while a picker shows its Files tab, so file-system activity
    /// never wakes `Layouts` when no picker is searching files.
    fn sync_interests(&self) {
        let mut wanted = vec![
            // Every thread: pane titles and status marks (the catalog's
            // threads come from them), pickers, the active thread, the
            // projects workspaces belong to, threads deleted.
            Interest::all(Topic::Threads),
            // Pane and tab titles, pickers, recent places.
            Interest::all(Topic::Catalog),
            // Focus moving to a view in a pane focuses that pane.
            Interest::all(Topic::Views),
            // Whether our layout is the one shown; panels in the catalog.
            Interest::all(Topic::Plugins),
            // The last-pane notice names the keys that close a workspace.
            Interest::all(Topic::Keybindings),
            // Project custom initials on project-tagged workspace tabs, and
            // the update button (`update-status` reads under Settings).
            Interest::all(Topic::Settings),
            // Remote server state and names (remote pane/tab titles and repair).
            Interest::channels([hal_sdk::remote::SERVERS_CHANNEL]),
            // How wide focus mode's pane gets.
            Interest::channels([tiling::CONVERSATION_WIDTH]),
            // Files with unsaved changes: their tabs' dots, and the close card.
            Interest::channels([hal_sdk::unsaved::CHANNEL]),
        ];
        if self.ws.tiling().searches_files() {
            // The picker's Files tab (`search_files`).
            wanted.push(Interest::all(Topic::Files));
        } else {
            // Unsubscribing from `Topic::Files` means we won't hear `FilesChanged`
            // while closed, so drop any cached search (e.g. an empty cold-index result).
            tiling::clear_file_search();
        }
        interests::subscribe(&wanted);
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
    /// when the keyboard goes to something we draw ourselves (a panel pane's
    /// header, a title menu's picker).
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

    /// Tell the host how dragging each pane and tab looks (a small window
    /// with its name, the pane's shape), when that changes.
    fn publish_drag_cards(&mut self, cards: &[DragCard]) {
        let now: Vec<_> = cards
            .iter()
            .map(|c| {
                let px = |v: f32| v.round() as i32;
                (c.payload.clone(), c.icon.clone(), c.title.clone(), px(c.width), px(c.height))
            })
            .collect();
        if self.published_cards != now {
            self.published_cards = now;
            host::drag_cards(cards);
        }
    }

    /// Tell ⌘K which way the on/off commands stand, when that changes: focus
    /// mode says Enter or Exit, and those that are on get a tick.
    fn publish_command_states(&mut self) {
        let now = CommandStates {
            focus_mode: self.ws.tiling().in_focus_mode(),
            sidebar: self.ws.tiling().shows_sidebar(),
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

    /// Targeted async replacement (`replace-in-pane` method).
    fn replace_in_pane_call(
        &mut self,
        slot: &str,
        old: &str,
        new: &str,
        flag: Option<&str>,
    ) -> Result<String, String> {
        let focus = match flag {
            None => false,
            Some("focus" | "--focus") => true,
            Some(other) => {
                return Err(format!(
                    "replace-in-pane only accepts “focus” as a fourth argument, not “{other}”."
                ));
            }
        };
        self.load();
        let pane = parse_pane_slot(slot)?;
        let (changed, refocused) = self.ws.replace_in_pane(pane, old, new, focus);
        if changed {
            self.save();
            if refocused {
                self.note_visit();
            }
        }
        Ok(String::new())
    }

    /// A workspace's shell on a paired computer:
    /// - `shell-pending [slot, create]`, the host's, right after
    ///   `create` started in pane `slot`;
    /// - `terminal-created [slot, create, terminal]`, the host's, once the
    ///   computer opened that terminal;
    /// - `toggle-workspace-shell [slot, tag]`, ctrl-` in a workspace tagged
    ///   with the computer's project: only hal.terminal's, since the slot
    ///   vouches for where the key went.
    fn shell_method(
        &mut self,
        method: &str,
        args: &[String],
        caller: &Caller,
    ) -> Result<String, String> {
        if !Self::showing() {
            return Err("The tiling layout isn't shown.".into());
        }
        match (method, args) {
            ("terminal-created", [slot, create, terminal]) => {
                self.terminal_created_call(slot, create, terminal)
            }
            ("shell-pending", [slot, create]) => {
                self.load();
                self.shell_pending(slot, create).map(|()| String::new())
            }
            ("shell-pending", _) => {
                Err("shell-pending takes a pane slot and the create's reference.".into())
            }
            ("toggle-workspace-shell", [slot, tag]) => {
                if !from_terminal(caller) {
                    return Err("toggle-workspace-shell is Terminal's own method.".into());
                }
                self.toggle_workspace_shell(slot, tag);
                Ok(String::new())
            }
            ("terminal-created", _) => Err(
                "terminal-created takes a pane slot, the create's reference and the terminal's."
                    .into(),
            ),
            ("toggle-workspace-shell", _) => {
                Err("toggle-workspace-shell takes a pane slot and the workspace's tag.".into())
            }
            _ => Err(format!("No method {method}.")),
        }
    }

    /// `terminal-created [slot, create, terminal]`, which the host calls.
    fn terminal_created_call(
        &mut self,
        slot: &str,
        create: &str,
        terminal: &str,
    ) -> Result<String, String> {
        self.load();
        self.place_created(slot, create, terminal)?;
        self.save();
        Ok(String::new())
    }

    /// [`Layouts::terminal_created_call`] without loading or saving: an
    /// error when nothing was placed (the slot is gone or moved on), so the
    /// host's answer says whether it was.
    fn place_created(&mut self, slot: &str, create: &str, terminal: &str) -> Result<(), String> {
        let pane = parse_pane_slot(slot)?;
        if !self.ws.terminal_created(pane, create, terminal) {
            return Err(format!("{slot} doesn't show that create any more."));
        }
        Ok(())
    }

    /// `shell-pending [slot, create]`, which the host calls. Never saved: a create waits only in the
    /// workspace it was confirmed in, while that one lasts.
    fn shell_pending(&mut self, slot: &str, create: &str) -> Result<(), String> {
        let pane = parse_pane_slot(slot)?;
        if !self.ws.shell_pending(pane, create) {
            return Err(format!("{slot} doesn't show that create in a tagged workspace."));
        }
        Ok(())
    }

    /// `toggle-workspace-shell [slot, tag]` (see
    /// [`workspaces::Workspaces::toggle_shell`]): the keyboard goes to what
    /// it shows only in the workspace on screen.
    fn toggle_workspace_shell(&mut self, slot: &str, tag: &str) {
        self.load();
        let entries = |tag: &str| host::computer_entries(tag).unwrap_or_default();
        let changed = match self.ws.toggle_shell(slot, tag, entries) {
            workspaces::Toggled::Nothing => false,
            workspaces::Toggled::Hidden => true,
            workspaces::Toggled::Shown(pane, ix) => {
                if ix == self.ws.active {
                    self.ws.tiling_mut().focus_on(pane);
                }
                true
            }
        };
        self.finish_event(changed);
    }

    /// `hand-over [slot, reference, view]`: the paired computer's equivalent of
    /// `reference` in pane `slot`, if its workspace is tagged with that
    /// computer's project (see [`workspaces::Workspaces::hand_over`]). Only
    /// a plugin may ask, for its own references; the focus never moves.
    fn hand_over_call(
        &mut self,
        slot: &str,
        reference: &str,
        view: &str,
        caller: &Caller,
    ) -> Result<String, String> {
        let plugin = caller.plugin.as_deref().filter(|p| !p.is_empty()).ok_or_else(|| {
            "hand-over is for the plugin whose pane it is (`hal_sdk::remote::hand_over`)."
                .to_owned()
        })?;
        let pane = parse_pane_slot(slot)?;
        let view: u64 = view.parse().map_err(|e| format!("“{view}” isn't a view id: {e}."))?;
        // The caller must be what draws `reference` there now: another
        // plugin can't turn a pane it doesn't own into the other computer's.
        if !workspaces::shown_by(&host::views(), view, pane, reference, plugin) {
            host::log(&format!(
                "hand-over of {reference} in pane {pane}: {plugin} isn't the view showing it now"
            ));
            return Ok(String::new());
        }
        self.load();
        let servers = host::remote_servers();
        let paired = |id: &str| servers.iter().any(|s| s.id == id);
        let offers = |tag: &str| {
            let panels = host::computer_panels(tag, "");
            let entries = if panels.is_ok() {
                host::computer_entries(tag).unwrap_or_default()
            } else {
                Vec::new()
            };
            (panels, entries)
        };
        match self.ws.hand_over(pane, reference, plugin, paired, offers) {
            Ok(()) => self.save(),
            Err(refused) => {
                host::log(&format!("hand-over of {reference} in pane {pane}: {}", refused.why()));
            }
        }
        Ok(String::new())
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

/// References that belong to the workspace on screen rather than jumping to
/// another workspace showing the same reference: panels, `:new` launchers, and
/// explicit workspace-local views.
fn opens_in_current_workspace(reference: &str) -> bool {
    reference.starts_with("panel:")
        || tiling::is_launcher(reference)
        || matches!(reference, "hal.github-pr:list" | "hal.usage:overview")
}

fn thread_project(
    id: &str,
    local_projects: impl FnOnce() -> Vec<Project>,
    remote_project: impl FnOnce(&str) -> Option<String>,
) -> Option<String> {
    if hal_sdk::is_remote(id) {
        remote_project(id)
    } else {
        tiling::project_holding(&local_projects(), id)
    }
}

/// Parse a pane argument (`pane-<id>` as `hal views` names them, or `<id>`).
fn parse_pane_id(pane: &str) -> Result<u32, String> {
    let id = pane.strip_prefix("pane-").unwrap_or(pane);
    id.parse().map_err(|_| format!("“{pane}” isn't a pane: `hal views` names them pane-<id>."))
}

/// The terminal plugin, whose shells the layout's panes show.
pub const TERMINAL_PLUGIN: &str = "hal.terminal";

/// Whether `caller` is hal.terminal itself (its `call-plugin`), not `hal
/// call`, a thread or another plugin.
fn from_terminal(caller: &Caller) -> bool {
    caller.plugin.as_deref() == Some(TERMINAL_PLUGIN) && caller.thread.is_none()
}

/// Parse a pane slot (`pane-<id>`, `hal.layouts/pane-<id>`, or `<id>`).
fn parse_pane_slot(slot: &str) -> Result<u32, String> {
    let stripped = slot.strip_prefix("hal.layouts/").unwrap_or(slot);
    parse_pane_id(stripped)
}

/// The options of `open-at <reference> [options]`, as `hal open` takes
/// them: `--beside`, `--replace` or `--tab` (else reveal or show it in the
/// pane), `--workspace <n|name|new>`, `--pane <pane>` (`pane-<id>`, as
/// `hal views` lists them, or just the id) and `--focus` (go there).
/// `--near <reference>` (instead of a workspace or pane): for a thread's
/// request, the workspace showing that reference (see
/// [`workspaces::Workspaces::open_near`]). `--check` only says whether that
/// workspace and pane are there, changing nothing (the reference is ignored).
#[derive(Debug, PartialEq)]
struct OpenAt<'a> {
    how: tiling::How,
    workspace: Option<&'a str>,
    pane: Option<u32>,
    near: Option<&'a str>,
    focus: bool,
    check: bool,
}

impl<'a> OpenAt<'a> {
    fn parse(options: &'a [String]) -> Result<Self, String> {
        let mut target = OpenAt {
            how: tiling::How::Auto,
            workspace: None,
            pane: None,
            near: None,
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
                    target.pane = Some(parse_pane_id(value()?)?);
                }
                "--near" => target.near = Some(value()?),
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
        if target.near.is_some() && (target.workspace.is_some() || target.pane.is_some()) {
            return Err("Give --near, or --workspace and --pane, not both.".into());
        }
        Ok(target)
    }
}

impl Plugin for Layouts {
    fn manifest(&self) -> Manifest {
        // Off the Mac, `cmd` is Ctrl: keys that would collide move.
        let mac = hal_sdk::util::mac_keys();
        let manifest = manifest(ID, "Layouts")
            .description("The tiling layout: panes split any way you like")
            .layout("tiling", "Tiling", "Panes split any way you like; drag to move and resize")
            .settings(settings::SURFACE, "Workspaces", "columns")
            .setting(
                OPEN_THREAD_PLACEMENT,
                "Opening threads",
                "workspace notification pane tab replace auto jump parent child",
            )
            .panel(tiling::PICKER_PANEL, "New pane")
            // A pane's picker is the window's own.
            .not_on_computers(tiling::PICKER_PANEL)
            .viewer(tiling::PICKER_KIND, tiling::PICKER_PANEL)
            .command("toggle-sidebar", "Toggle sidebar", Some("cmd-b"))
            .command("focus-mode", FOCUS_MODE_TITLE, Some("cmd-shift-f"))
            .command("minimise-pane", "Pane: Minimise", Some("cmd-shift-m"))
            .command_keywords(
                "minimise-pane",
                &["minimize", "minimise", "hide", "dock", "collapse", "pane"],
            )
            .command("restore-minimised-pane", "Pane: Restore minimised pane", None)
            .command_keywords(
                "restore-minimised-pane",
                &["restore", "unminimise", "unminimize", "minimised", "minimized", "dock"],
            )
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
            .command("list-tabs", "Pane: List tabs…", Some("cmd-alt-t"))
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
                mac.then_some("cmd-ctrl-left"),
            )
            .command(
                "boundary-right",
                "Pane: Resize from its right edge (then arrows move it)",
                mac.then_some("cmd-ctrl-right"),
            )
            .command(
                "boundary-up",
                "Pane: Resize from its top edge (then arrows move it)",
                mac.then_some("cmd-ctrl-up"),
            )
            .command(
                "boundary-down",
                "Pane: Resize from its bottom edge (then arrows move it)",
                mac.then_some("cmd-ctrl-down"),
            )
            .command("reset-tiling", "Layout: Reset panes", None)
            .command(
                "equalize",
                "Layout: Equalize pane sizes",
                Some(if mac { "cmd-ctrl-=" } else { "cmd-alt-=" }),
            )
            .command("flip-split", "Pane: Flip split (side by side ↔ stacked)", None)
            .command("new-workspace", "Workspace: New", Some("cmd-shift-t"))
            .command("close-workspace", "Workspace: Close", Some("cmd-shift-w"))
            .command("next-workspace", "Workspace: Next", Some("cmd-shift-]"))
            .command("previous-workspace", "Workspace: Previous", Some("cmd-shift-["))
            .command("workspace-menu", "Workspace: Rename or set project…", None)
            // Tagging it with a project, here or on a paired computer.
            .command_keywords(
                "workspace-menu",
                &["tag", "project", "computer", "remote", "paired", "rename"],
            );
        // ⌘1…⌘9, then ⌘0 for the tenth: tabs of the focused pane.
        let manifest = (1..=tiling::TAB_NUMBERS).fold(manifest, |m, n| {
            let key = n % tiling::TAB_NUMBERS;
            m.command(
                &format!("tab-{n}"),
                &format!("Pane: Go to tab {n}"),
                Some(&format!("cmd-{key}")),
            )
        });
        // ⇧⌘1…⇧⌘9, then ⇧⌘0 for the tenth: workspaces.
        let manifest = (1..=workspaces::WORKSPACE_NUMBERS).fold(manifest, |m, n| {
            let key = n % workspaces::WORKSPACE_NUMBERS;
            m.command(
                &format!("workspace-{n}"),
                &format!("Workspace: Go to {n}"),
                Some(&format!("cmd-shift-{key}")),
            )
        });
        // ⌃1…⌃9, then ⌃0 for the tenth: panes row by row, left to right
        // (Alt off the Mac, where Ctrl is `cmd`, the tabs').
        let manifest = (1..=tiling::PANE_NUMBERS).fold(manifest, |m, n| {
            let key = n % tiling::PANE_NUMBERS;
            m.command(
                &format!("focus-pane-{n}"),
                &format!("Pane: Focus pane {n}"),
                Some(&format!("{}-{key}", pane_numbers_modifier())),
            )
        });
        let manifest = tiling::Preset::ALL.iter().fold(manifest, |m, (_, name, title)| {
            m.command(name, &format!("Layout: {title}"), None)
        });
        // Tab and Shift+Tab in a pane's picker, rebindable.
        hal_sdk::scopes::declare_tab_keys(manifest).build()
    }

    fn init(&mut self, previous: Option<String>) {
        if let Err(err) = register_icon("minus", tiling::MINIMISE_ICON_SVG) {
            host::log(&format!("[layouts] minus icon: {err}"));
        }
        host::extend(&[settings_subsection(
            "hal.plugins/layout",
            settings::SURFACE,
            "Workspaces",
            "columns",
            1,
        )]);
        // Tabs and workspaces reorder along their strips: a line shows where.
        host::list_drops(&[
            ("tab-drop".into(), Axis::Horizontal),
            ("ws-drop".into(), Axis::Horizontal),
        ]);
        // A pane dragged by its header: the panes make room where it would land.
        host::watch_drags(
            &tiling::DRAG_PREFIXES.map(str::to_owned),
            &tiling::DRAG_DRAWN.map(str::to_owned),
            tiling::DRAG_WATCH,
        );
        // A thread dragged over a tab strip or header: the tab it would become.
        host::watch_reference_drops(&tiling::REF_DRAWN.map(str::to_owned), tiling::REF_HOVER);
        // …gliding there, while pane motion is on.
        host::glide_nodes(&[tiling::GLIDE_PREFIX.to_owned()]);
        // State from a build before workspaces has none: load what's saved instead.
        let has_workspaces =
            previous.as_deref().and_then(Value::parse).is_some_and(|v| v.get("ws").is_some());
        if has_workspaces && let Some(saved) = util::restore::<Layouts>(previous) {
            *self = saved;
            self.loaded = true;
            self.ws.publish();
            self.ws.tiling().scroll_all_current_tabs_into_view();
        }
        // Panes are islands: gaps between them rather than the lines the
        // host draws (the `divider` token), so those go; the host then draws
        // the handles as rounded pills in the gaps.
        host::set_theme(&[("divider".to_owned(), 0x0000_0000)]);
        // What chose flat or islands before they were the only style.
        host::kv_set("pane-style", None);
        host::watch_modifiers(Some(MODIFIERS_TIMER), NUMBERS_DELAY_MS);
        // Before anything draws: ⌘K may be what the user opens first.
        self.load();
        tiling::refresh_unsaved();
        self.sync_interests();
        self.publish_command_states();
    }

    fn save_state(&self) -> Option<String> {
        util::save(self)
    }

    /// `open-choosing` (the host's, for `host::open_choosing`): ⌘P's ghost
    /// carrying the reference, so the user places its pane. `open-in-tab`
    /// (`host::open_in_tab`): a new tab in the pane last used. `open-navigate`
    /// (`host::open_navigate`): reveal or open as from the sidebar.
    /// `show-instead <old> <new>` (the Files panel's click): `new` in the
    /// pane showing `old`, else beside. `open-at <reference> [options]`
    /// (`hal open --workspace/--pane`, see [`OpenAt`]) and `workspaces`
    /// (`hal views`). `parked-released <reference>…`: hal.terminal's answer
    /// to `park-released` (`workspaces::released`).
    fn call(&mut self, method: &str, args: Vec<String>, caller: &Caller) -> Result<String, String> {
        match (method, args.as_slice()) {
            // hal.terminal parked these (`workspaces::released`): they
            // leave the kept list. Its own call alone.
            (workspaces::PARKED_RELEASED, references) => {
                if !from_terminal(caller) {
                    return Err("parked-released is hal.terminal's own method.".into());
                }
                if self.ws.parked_released(references) {
                    self.save();
                }
                Ok(String::new())
            }
            // Whether the layout still has these terminals (`membership`):
            // read-only, and answered whatever is shown.
            ("has-terminals", _) => {
                let asked = membership::parse_args(&args)?;
                let answers = membership::has_terminals(&self.ws, &asked);
                Ok(answers.iter().map(|m| m.word()).collect::<Vec<_>>().join(" "))
            }
            // A paired computer closed this terminal for good: no workspace
            // keeps it as its shell any more.
            ("terminal-closed", [server, process]) => {
                self.load();
                if self.ws.forget_shell(server, process) {
                    self.save();
                }
                Ok(String::new())
            }
            ("terminal-closed", _) => {
                Err("terminal-closed takes the computer's id and the terminal's process.".into())
            }
            // A workspace's shell on a paired computer (`workspaces::shell`).
            ("terminal-created" | "shell-pending" | "toggle-workspace-shell", _) => {
                self.shell_method(method, &args, caller)
            }
            // The sidebar's project-specific New thread action.
            ("new-thread-pane", [project]) if Self::showing() => {
                self.load();
                self.command(|t| t.new_thread_pane(Some(project.clone())));
                Ok(String::new())
            }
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
            ("open-navigate", [reference]) if Self::showing() => {
                self.load();
                let changed = self.open(reference, Placement::Auto, OpenOrigin::Navigate);
                self.finish_event(changed);
                Ok(String::new())
            }
            // Show `new` in the pane showing `old` (launchers, preview panes).
            ("show-instead", [old, new]) if Self::showing() => {
                self.load();
                self.tiling().show_instead(old, new);
                self.save();
                Ok(String::new())
            }
            // Targeted async replacement: replace `old` with `new` inside the
            // exact pane `slot` (active or hidden tab, active or offscreen
            // workspace); discard cleanly if gone or navigated away.
            ("replace-in-pane", [slot, old, new, rest @ ..])
                if rest.len() <= 1 && Self::showing() =>
            {
                self.replace_in_pane_call(slot, old, new, rest.first().map(String::as_str))
            }
            // A context-following panel in a workspace tagged with a paired
            // computer's project: that computer's equivalent, in place.
            (hal_sdk::remote::HAND_OVER, [slot, reference, view]) if Self::showing() => {
                self.hand_over_call(slot, reference, view, caller)
            }
            // The Files panel: `new` in the tab showing `old` (in front or
            // hidden), else a new tab in `pane`.
            ("preview-in-tab", [pane, new]) if Self::showing() => {
                self.load();
                let pane = parse_pane_id(pane)?;
                self.tiling().preview_in_tab(pane, new, None);
                self.save();
                Ok(String::new())
            }
            ("preview-in-tab", [pane, new, old]) if Self::showing() => {
                self.load();
                let pane = parse_pane_id(pane)?;
                self.tiling().preview_in_tab(pane, new, Some(old.as_str()));
                self.save();
                Ok(String::new())
            }
            // `hal open --workspace/--pane`: where it's told, quietly.
            ("open-at", [reference, options @ ..]) if Self::showing() => {
                self.load();
                let target = OpenAt::parse(options)?;
                let places = workspaces::Places::read();
                if target.check {
                    self.ws.locate(target.workspace, target.pane, &places)?;
                    return Ok(String::new());
                }
                let landed = match target.near {
                    Some(near) => self.ws.open_near(reference, target.how, near, target.focus, &places)?,
                    None => self.ws.open_at(reference, target.how, target.workspace, target.pane, target.focus, &places)?,
                };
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
            ("agent-workspaces", [server]) if Self::showing() => {
                self.load();
                Ok(self.ws.for_agent(server))
            }
            // Another layout is shown: the host uses the fallback placement.
            ("open-choosing" | "open-in-tab" | "open-navigate", [_])
            | ("show-instead", [_, _])
            | ("replace-in-pane", [_, _, _] | [_, _, _, _])
            | (hal_sdk::remote::HAND_OVER, [_, _, _])
            | ("preview-in-tab", [_, _] | [_, _, _])
            | ("open-at", [_, ..])
            | ("workspaces", []) => {
                Err("The tiling layout isn't shown.".into())
            }
            ("open-at", []) => Err(
                "open-at takes a reference, then [--beside|--replace|--tab] [--workspace <n|name|new>] [--pane <pane>] [--near <reference>] [--focus] [--check]."
                    .into(),
            ),
            ("workspaces", _) => Err("workspaces takes nothing.".into()),
            ("open-choosing" | "open-in-tab" | "open-navigate", _) => Err(format!("{method} takes one reference.")),
            ("show-instead", _) => Err("show-instead takes two references: the one shown, and the one to show instead.".into()),
            ("replace-in-pane", _) => Err("replace-in-pane takes a pane slot, the expected old reference, the new reference, and optionally “focus”.".into()),
            (hal_sdk::remote::HAND_OVER, _) => Err("hand-over takes a pane slot, the reference it shows and the asking view's id.".into()),
            ("preview-in-tab", _) => Err("preview-in-tab takes a pane, the new reference, and optionally the previous one.".into()),
            _ => Err(format!("No method \"{method}\".")),
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        if !Self::showing() {
            return;
        }
        self.load();
        let unsaved =
            matches!(&event, HostEvent::ChannelChanged(c) if c == hal_sdk::unsaved::CHANNEL);
        if unsaved {
            tiling::refresh_unsaved();
            // A card waiting for its Save or Discard closes its tab.
            if self.ws.all_mut().fold(false, |closed, t| t.unsaved_changed() | closed) {
                self.save();
            }
        }
        let again = match &event {
            HostEvent::PluginsChanged => workspaces::Again::Reload,
            HostEvent::FocusChanged(_) => workspaces::Again::Local,
            _ => workspaces::Again::No,
        };
        let changed = match event {
            HostEvent::FocusChanged(Some(view)) => self.tiling().focus_view(view),
            // A thread became active without being opened (New thread, Customize…):
            // show it, unless a pane already does (in another workspace too).
            HostEvent::ActiveThreadChanged(Some(thread)) => self.active_thread_changed(&thread),
            // Archived or deleted: close its panes, in every workspace (the
            // last one stays).
            HostEvent::ThreadDeleted(thread) => self.thread_deleted(&thread),
            // File index updated (including a cold index finishing): drop cached
            // picker search results so the next render fetches fresh matches.
            HostEvent::FilesChanged(_) => {
                tiling::clear_file_search();
                false
            }
            HostEvent::KeybindingsChanged => {
                hal_sdk::scopes::forget_tab_keys();
                false
            }
            _ => false,
        };
        if changed {
            self.save();
            self.note_visit();
        }
        self.sync_interests();
        self.publish_accent();
        self.publish_command_states();
        // Here, not in `save`: a render's save never calls a plugin.
        self.ws.ask_to_park(again);
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        self.load();
        if view.surface == settings::SURFACE {
            return settings::render(
                self.open_thread_placement,
                self.open_thread_placement_menu,
                highlighted_setting(view).as_deref() == Some(OPEN_THREAD_PLACEMENT),
            );
        }
        self.sync_interests();
        if view.surface == tiling::PICKER_PANEL {
            let pane = Value::parse(&view.props)
                .and_then(|v| v.get("pane")?.as_str()?.parse::<u32>().ok());
            return pane
                .and_then(|id| self.ws.tiling().render_empty_pane(id, view.width))
                .unwrap_or_else(div);
        }
        let active = host::active_thread();
        self.active.clone_from(&active);
        let mut dropped = Vec::new();
        let mut changed = self.tiling().fix_threads(active, &mut dropped);
        self.ws.release(&dropped);
        // A thread made active before we loaded (launching with a folder
        // starts one) never reached `on_host_event`: show it now, unless a
        // workspace does.
        if !std::mem::replace(&mut self.started, true)
            && let Some(thread) = self.active.clone()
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
        self.ws.tiling_mut().take_tab_list_focus();
        // Fetch the catalog once and share the O(1) index across tiling and
        // the workspace bar.
        let catalog = host::catalog();
        let catalog_index = tiling::CatalogIndex::new(&catalog);
        // The workspaces' tabs take the title bar (not in focus mode: the
        // pane's own tabs do). That takes a little of the height, which a
        // drag card, scaled down, doesn't show.
        let size = (view.width, view.height);
        let (layout, cards, fetched_threads) = if !self.ws.tiling().in_focus_mode() {
            // Fetch `thread_activity` once for all workspaces + any dragged-in
            // reference, and share it between `Tiling::render` and `render_bar`.
            let references: Vec<String> =
                self.ws.list.iter().flat_map(|ws| ws.tiling.references()).collect();
            let ids: std::collections::BTreeSet<&str> = references
                .iter()
                .map(String::as_str)
                .chain(self.ws.tiling().incoming_reference())
                .filter_map(|r| r.strip_prefix("thread:"))
                .collect();
            let activity = thread_activity(ids);
            let (panes, cards, fetched_threads) = self.ws.tiling().render(
                size,
                false,
                self.numbered,
                self.ws.active_id(),
                &catalog_index,
                Some(&activity),
            );
            let layout = div()
                .size_full()
                .flex_col()
                .child(self.ws.render_bar(
                    &catalog_index,
                    &activity,
                    update_button::render(&host::update_status(), self.update_card.as_ref()),
                ))
                .child(div().flex_1().min_h_0().child(panes));
            (layout, cards, fetched_threads)
        } else {
            tiling::read_conversation_width();
            self.ws.tiling().render(
                size,
                true,
                self.numbered,
                self.ws.active_id(),
                &catalog_index,
                None,
            )
        };
        self.publish_drag_cards(&cards);
        if self.ws.tiling().shows_picker() {
            self.tick_picker(fetched_threads.as_deref());
        }
        match self.notice(view.width) {
            Some(notice) => div().relative().size_full().child(layout).child(notice),
            None => layout,
        }
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        self.handle_event(view, event);
        // What the user's closes removed, once for the whole event.
        closing::publish();
    }
}

impl Layouts {
    #[expect(
        clippy::too_many_lines,
        reason = "the plugin's event dispatch, moved out of `handle` unchanged"
    )]
    fn handle_event(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        self.load();
        let changed = match event {
            UiEvent::OpenRequested(request) => {
                self.open(&request.reference, request.placement, OpenOrigin::General)
            }
            UiEvent::Action(action) if action == update_button::TOGGLE => {
                self.update_card = self.update_card.is_none().then(update_button::Card::default);
                return;
            }
            UiEvent::Action(action) if action == update_button::CLOSE => {
                self.update_card = None;
                return;
            }
            // The card stays open: it shows the download, or why it failed.
            UiEvent::Action(action) if action == update_button::INSTALL => {
                let refusal = host::install_update().err();
                if let Some(card) = &mut self.update_card {
                    card.refusal = refusal;
                }
                return;
            }
            UiEvent::Action(action) if action == update_button::NOTES => {
                self.update_card = None;
                if let Some(release) = host::update_status().newer {
                    host::open_url(&release.notes_url);
                }
                return;
            }
            UiEvent::Action(action) if action == settings::TOGGLE_PLACEMENT_MENU => {
                self.open_thread_placement_menu = !self.open_thread_placement_menu;
                return;
            }
            UiEvent::Action(action) if action == settings::CLOSE_PLACEMENT_MENU => {
                self.open_thread_placement_menu = false;
                return;
            }
            UiEvent::Action(action)
                if let Some((OPEN_THREAD_PLACEMENT, value)) = action.split_once(':')
                    && let Some(mode) = OpenThreadPlacement::parse(value) =>
            {
                self.open_thread_placement_menu = false;
                if self.open_thread_placement != mode {
                    self.open_thread_placement = mode;
                    host::kv_set(OPEN_THREAD_PLACEMENT, Some(mode.as_str()));
                }
                return;
            }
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
                    "toggle-sidebar" => self.command(tiling::Tiling::toggle_sidebar),
                    "focus-mode" => self.command(tiling::Tiling::toggle_focus_mode),
                    "minimise-pane" => self.arrange(|t| {
                        t.minimise_focused();
                    }),
                    "restore-minimised-pane" => self.arrange(|t| {
                        t.restore_last_minimised();
                    }),
                    "split-right" => self.arrange(|t| t.split_focused(Axis::Horizontal)),
                    "split-down" => self.arrange(|t| t.split_focused(Axis::Vertical)),
                    "pick-here" => self.command(tiling::Tiling::pick_here),
                    "new-pane" => self.arrange(tiling::Tiling::new_pane),
                    "move-pane" => self.arrange(tiling::Tiling::move_pane),
                    "new-thread-pane" => self.command(|t| t.new_thread_pane(None)),
                    "new-tab" => self.command(tiling::Tiling::new_tab),
                    "rename-tab" => self.command(tiling::Tiling::rename_tab),
                    "list-tabs" => self.command(tiling::Tiling::open_tab_list),
                    "next-tab" => self.command(|t| {
                        t.cycle_tab(true);
                    }),
                    "previous-tab" => self.command(|t| {
                        t.cycle_tab(false);
                    }),
                    c if let Some(n) = c
                        .strip_prefix("tab-")
                        .and_then(|n| n.parse::<usize>().ok()?.checked_sub(1)) =>
                    {
                        self.command(|t| {
                            t.switch_tab(n);
                        });
                    }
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
                self.sync_interests();
                self.publish_command_states();
                return;
            }
            UiEvent::Timer(token) if token == MODIFIERS_TIMER => {
                self.numbered = host::held_modifiers() == [pane_numbers_modifier()];
                return;
            }
            // Draw again; that sets the next tick if a picker is still up.
            UiEvent::Timer(token) if token.starts_with(PICKER_TICK) => {
                if self.picker_tick.as_ref().is_some_and(|(t, _)| *t == token) {
                    self.picker_tick = None;
                    host::request_render();
                }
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
        self.finish_event(changed);
    }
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
                near: None,
                focus: true,
                check: false
            })
        );
        assert_eq!(OpenAt::parse(&args(&["--near", "thread:a"])).unwrap().near, Some("thread:a"));
        assert!(OpenAt::parse(&args(&["--check"])).unwrap().check);
        assert_eq!(OpenAt::parse(&args(&["--pane", "7"])).unwrap().pane, Some(7));
        assert_eq!(OpenAt::parse(&[]).unwrap().how, tiling::How::Auto);
        assert_eq!(
            OpenAt::parse(&args(&["--beside", "--beside"])).unwrap().how,
            tiling::How::Beside
        );
        for bad in [
            &["--beside", "--tab"][..],
            &["--pane", "sidebar"],
            &["--workspace"],
            &["--wat"],
            &["--near", "thread:a", "--pane", "7"],
        ] {
            assert!(OpenAt::parse(&args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn digit_shortcuts_map_cmd_to_tabs_and_cmd_shift_to_workspaces() {
        let manifest = Layouts::default().manifest();
        let keys_of = |name: &str| {
            manifest
                .commands
                .iter()
                .find(|c| c.name == name)
                .map(|c| c.keys.clone())
                .unwrap_or_else(|| panic!("missing command {name}"))
        };
        for n in 1..=10 {
            let key = n % 10;
            assert_eq!(keys_of(&format!("tab-{n}")), Some(format!("cmd-{key}")));
            assert_eq!(keys_of(&format!("workspace-{n}")), Some(format!("cmd-shift-{key}")));
            assert_eq!(keys_of(&format!("focus-pane-{n}")), Some(format!("ctrl-{key}")));
        }
    }

    #[test]
    fn hand_over_is_only_for_a_plugin() {
        // `hal call` and the host have no plugin id: the pane's owner can't
        // be told, so nothing is handed over (and nothing asks the host).
        let mut layouts = Layouts::default();
        for plugin in [None, Some(String::new())] {
            let caller = Caller { plugin, thread: None, cwd: String::new() };
            let refused = layouts.hand_over_call("pane-3", "panel:hal.files/files", "9", &caller);
            assert!(refused.is_err_and(|e| e.contains("hand-over is for the plugin")));
        }
    }

    #[test]
    fn parse_pane_slot_accepts_plain_and_qualified_slots() {
        assert_eq!(parse_pane_slot("pane-3"), Ok(3));
        assert_eq!(parse_pane_slot("hal.layouts/pane-1048577"), Ok(1_048_577));
        assert_eq!(parse_pane_slot("7"), Ok(7));
        assert!(parse_pane_slot("sidebar").is_err());
        assert!(parse_pane_slot("hal.layouts/sidebar").is_err());
    }

    /// `shell-pending` waits for a create, `terminal-created` places and
    /// records it; again, nothing to place is an error the host sees.
    #[test]
    fn terminal_created_places_and_records_the_shell() {
        const TAG: &str = "remote:0123456789abcdef:/Users/me/app";
        const CREATE: &str = r#"remote:0123456789abcdef:terminal:new#ctx={"project":"/Users/me/app","props":"{\"create\":\"c1\"}"}"#;
        const TERMINAL: &str = "remote:0123456789abcdef:terminal:t1";
        let mut layouts = Layouts { loaded: true, ..Layouts::default() };
        layouts.ws.list[0].project = Some(TAG.into());
        let pane = layouts.ws.list[0].tiling.put(CREATE, tiling::How::Beside, None).unwrap();
        let slot = format!("pane-{pane}");
        assert_eq!(layouts.shell_pending(&slot, CREATE), Ok(()));
        assert_eq!(layouts.place_created(&slot, CREATE, TERMINAL), Ok(()));
        assert!(layouts.ws.list[0].tiling.shows(TERMINAL));
        assert_eq!(layouts.ws.list[0].shell.as_ref().map(|s| s.reference.as_str()), Some(TERMINAL));
        assert!(layouts.place_created(&slot, CREATE, TERMINAL).is_err());
    }

    /// `toggle-workspace-shell` takes only hal.terminal's own call.
    #[test]
    fn only_terminal_may_toggle_a_workspace_shell() {
        let terminal =
            Caller { plugin: Some("hal.terminal".into()), thread: None, cwd: String::new() };
        assert!(from_terminal(&terminal));
        assert!(!from_terminal(&Caller { plugin: None, ..terminal.clone() }), "hal call");
        assert!(!from_terminal(&Caller { plugin: Some("hal.files".into()), ..terminal.clone() }));
        assert!(!from_terminal(&Caller { thread: Some("t".into()), ..terminal }));
    }

    #[test]
    fn open_routing_exempts_workspace_local_refs_and_preserves_concrete_cross_workspace_reveal() {
        let mut layouts = Layouts::default();
        layouts.ws.list.push(workspaces::Workspace {
            id: 1,
            name: None,
            project: None,
            shell: None,
            pending: Vec::new(),
            tiling: tiling::Tiling::for_workspace(workspaces::SPAN, None),
        });
        let ws0_pane = 3;
        // Workspace 0 holds workspace-local views + concrete resources (including hidden tabs).
        layouts.ws.list[0]
            .tiling
            .put("terminal:new", tiling::How::Replace, Some(ws0_pane))
            .unwrap();
        layouts.ws.list[0]
            .tiling
            .put("hal.github-pr:new", tiling::How::Tab, Some(ws0_pane))
            .unwrap();
        layouts.ws.list[0]
            .tiling
            .put("hal.github-pr:list", tiling::How::Tab, Some(ws0_pane))
            .unwrap();
        layouts.ws.list[0]
            .tiling
            .put("hal.usage:overview", tiling::How::Tab, Some(ws0_pane))
            .unwrap();
        layouts.ws.list[0]
            .tiling
            .put("hal.github-pr:acme/app#42", tiling::How::Tab, Some(ws0_pane))
            .unwrap();
        layouts.ws.list[0]
            .tiling
            .put("hal.git-history:/repo-a", tiling::How::Tab, Some(ws0_pane))
            .unwrap();
        layouts.ws.list[0].tiling.put("terminal:term-1", tiling::How::Tab, Some(ws0_pane)).unwrap();
        layouts.ws.list[0]
            .tiling
            .put("custom.plugin:follow", tiling::How::Tab, Some(ws0_pane))
            .unwrap();
        // Switch back to a different active tab so the concrete PR/history/terminal are hidden tabs!
        layouts.ws.list[0].tiling.put("thread:t1", tiling::How::Tab, Some(ws0_pane)).unwrap();

        // Now user is on Workspace 1.
        layouts.ws.active = 1;

        // Workspace-local refs stay in Workspace 1 (must NOT jump to Workspace 0).
        for local in [
            "panel:hal.files/files",
            "terminal:new",
            "hal.github-pr:new",
            "about:new",
            "hal.github-pr:list",
            "hal.usage:overview",
        ] {
            assert!(opens_in_current_workspace(local), "{local}");
            assert_eq!(layouts.open_target_workspace(local, Placement::Auto), None, "{local}");
        }

        // Concrete resources (including hidden tabs and non-whitelisted `:follow`) jump to Workspace 0 on Auto.
        for concrete in [
            "hal.github-pr:acme/app#42",
            "hal.git-history:/repo-a",
            "terminal:term-1",
            "thread:t1",
            "custom.plugin:follow",
        ] {
            assert!(!opens_in_current_workspace(concrete), "{concrete}");
            assert_eq!(
                layouts.open_target_workspace(concrete, Placement::Auto),
                Some(0),
                "{concrete}"
            );
            // Explicit Replace / Beside never jump cross-workspace.
            assert_eq!(
                layouts.open_target_workspace(concrete, Placement::Replace),
                None,
                "{concrete}"
            );
            assert_eq!(
                layouts.open_target_workspace(concrete, Placement::Beside),
                None,
                "{concrete}"
            );
        }

        // Revealing a hidden tab in Workspace 0 via the shipped `reveal_in_with`
        // switches to Workspace 0, brings that tab forward, and targets its pane.
        let mut revealed = None;
        assert!(layouts.ws.reveal_in_with(0, "hal.github-pr:acme/app#42", |pane, r| {
            revealed = Some((pane, r.to_owned()));
        }));
        assert_eq!(layouts.ws.active, 0);
        assert_eq!(revealed, Some((ws0_pane, "hal.github-pr:acme/app#42".to_owned())));
        assert_eq!(
            layouts.ws.tiling().panes().into_iter().find(|p| p.id == ws0_pane).unwrap().show,
            "hal.github-pr:acme/app#42"
        );
    }
}
