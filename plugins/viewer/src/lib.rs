//! Viewer: shows `file:` references, whatever their size, and edits text
//! files up to 500 MB.
//!
//! It's the app's viewer for files: whatever opens a `file:` reference (the
//! Files panel, a file mentioned or linked in a conversation, ⌘P, `hal open`)
//! gets a pane drawn here. The text itself is a host `file-view` node, which
//! reads and draws only the lines on screen, so a multi-GB log opens
//! instantly and scrolls smoothly; this plugin adds the header, Go to line
//! and the commands around it.
//!
//! Each file is opened once (`host::file_open`, which needs the "read-files"
//! capability) and closed once no pane shows it, in this workspace or
//! another. Handles belong to the plugin id and the map of them is kept in
//! session state, so they survive reloads and crashes.
//!
//! Go to line and Find are per pane: their input ids carry the pane key, so
//! two panes never share them. Go to line shows on ⌘L and hides again
//! on Enter or Escape; Find (⌘F) stays until Escape, and Enter / ⇧Enter (or
//! ⌘G / ⌘⇧G anywhere) go to the next and previous matching line. Either way
//! Escape hands the keyboard back to the file. The search itself runs on the
//! host (`file-find`), which highlights the matches.
//!
//! The keys inside the file (cursor, selection, copy…) are the host's
//! `file-view` actions; they're declared here as keys, so the user can
//! rebind them in Settings, and handed to the host with `file-view-keys`.
//!
//! Editing is the host's too: a text file it can edit (`file-edit`) gets
//! a draft once its view has the keyboard, and ⌘S saves it (`file-save`).
//! The header shows the unsaved dot, a save running or failing, and the
//! bar for a change on disk. Files with unsaved changes stay open with no
//! pane showing them, and go on `hal_sdk::unsaved::CHANNEL`, so the
//! layout can ask before closing their last tab.

mod preview;

use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};

use hal_sdk::util::file_url;
use hal_sdk::{
    interests::{self, Interest, Topic},
    panes::Panes,
    ui::{self, FilterAction, FilterMenu},
    unsaved, *,
};

const ID: &str = "hal.viewer";
/// Session-state key for the open files: absolute path → handle.
const FILES_KEY: &str = "files";
/// Where the paths with unsaved changes are kept (`session`), so they're
/// opened again after a restart in place.
const UNSAVED_KEY: &str = "unsaved";
/// Below this width (px) the header drops the size and the language menu.
const NARROW_PANE: f32 = 360.;
/// The unsaved-changes toast's key: this, then the path.
const UNSAVED_TOAST: &str = "unsaved:";
/// A pane's Go to line input is `goto:<pane key>`.
const GOTO: &str = "goto:";
/// Timer token to give pane `<view id>`'s keyboard back to its file once the
/// Go to line box is gone: `refocus:<view id>`.
const REFOCUS: &str = "refocus:";
/// Long enough for a frame without the box to be drawn, so the host picks
/// the file view as the pane's focusable rather than the gone input.
const REFOCUS_MS: u32 = 50;
/// A pane's Find input is `find:<pane key>`.
const FIND: &str = "find:";
/// A pane's language menu filter is `lang:<pane key>`.
const LANG: &str = "lang:";
/// The language menu's first two entries.
const AUTO: &str = "Detect automatically";
const PLAIN: &str = "Plain Text";
/// Timer token while a search runs: the count is redrawn, and a pane that
/// asked for the first match goes there once there is one.
const FIND_POLL: &str = "find-poll";
const FIND_POLL_MS: u32 = 150;

/// Setting (`host::kv_*`): soft wrap, in every file pane.
const WRAP_KEY: &str = "wrap";

/// Every command; all belong to file panes (`scope-commands`).
const COMMANDS: [&str; 10] = [
    "save",
    "go-to-line",
    "find",
    "language",
    "find-next",
    "find-previous",
    "mention",
    "copy-path",
    "open-default",
    "toggle-wrap",
];

/// The keys inside a file, as (`file-view-keys` action, title, defaults):
/// reading it, then editing it (`edit-`, once it has the keyboard).
const VIEW_KEYS: [(&str, &str, &[&str]); 53] = [
    ("cursor-up", "Viewer: Cursor up a line", &["up"]),
    ("cursor-down", "Viewer: Cursor down a line", &["down"]),
    ("page-up", "Viewer: Page up", &["pageup"]),
    ("page-down", "Viewer: Page down", &["pagedown", "space"]),
    ("top", "Viewer: First line", &["cmd-up", "home"]),
    ("bottom", "Viewer: Last line", &["cmd-down", "end"]),
    ("select-up", "Viewer: Select up a line", &["shift-up"]),
    ("select-down", "Viewer: Select down a line", &["shift-down"]),
    ("select-page-up", "Viewer: Select a page up", &["shift-pageup"]),
    ("select-page-down", "Viewer: Select a page down", &["shift-pagedown"]),
    ("select-top", "Viewer: Select to the first line", &["cmd-shift-up", "shift-home"]),
    ("select-bottom", "Viewer: Select to the last line", &["cmd-shift-down", "shift-end"]),
    ("select-all", "Viewer: Select all lines", &["cmd-a"]),
    ("copy", "Viewer: Copy the selected lines", &["cmd-c"]),
    ("clear-selection", "Viewer: Clear the selection", &["escape"]),
    ("scroll-left", "Viewer: Scroll left", &["left"]),
    ("scroll-right", "Viewer: Scroll right", &["right"]),
    ("edit-left", "Viewer: Move left (editing)", &["left"]),
    ("edit-right", "Viewer: Move right (editing)", &["right"]),
    ("edit-up", "Viewer: Move up a row (editing)", &["up"]),
    ("edit-down", "Viewer: Move down a row (editing)", &["down"]),
    ("edit-select-left", "Viewer: Select left (editing)", &["shift-left"]),
    ("edit-select-right", "Viewer: Select right (editing)", &["shift-right"]),
    ("edit-select-up", "Viewer: Select up a row (editing)", &["shift-up"]),
    ("edit-select-down", "Viewer: Select down a row (editing)", &["shift-down"]),
    ("edit-word-left", "Viewer: Move a word left (editing)", &["alt-left"]),
    ("edit-word-right", "Viewer: Move a word right (editing)", &["alt-right"]),
    ("edit-select-word-left", "Viewer: Select a word left (editing)", &["alt-shift-left"]),
    ("edit-select-word-right", "Viewer: Select a word right (editing)", &["alt-shift-right"]),
    ("edit-line-start", "Viewer: Move to the line's start (editing)", &["cmd-left", "home"]),
    ("edit-line-end", "Viewer: Move to the line's end (editing)", &["cmd-right", "end"]),
    (
        "edit-select-line-start",
        "Viewer: Select to the line's start (editing)",
        &["cmd-shift-left", "shift-home"],
    ),
    (
        "edit-select-line-end",
        "Viewer: Select to the line's end (editing)",
        &["cmd-shift-right", "shift-end"],
    ),
    ("edit-top", "Viewer: Move to the start (editing)", &["cmd-up"]),
    ("edit-bottom", "Viewer: Move to the end (editing)", &["cmd-down"]),
    ("edit-select-top", "Viewer: Select to the start (editing)", &["cmd-shift-up"]),
    ("edit-select-bottom", "Viewer: Select to the end (editing)", &["cmd-shift-down"]),
    ("edit-page-up", "Viewer: Move a page up (editing)", &["pageup"]),
    ("edit-page-down", "Viewer: Move a page down (editing)", &["pagedown"]),
    ("edit-select-page-up", "Viewer: Select a page up (editing)", &["shift-pageup"]),
    ("edit-select-page-down", "Viewer: Select a page down (editing)", &["shift-pagedown"]),
    ("edit-delete-back", "Viewer: Delete back (editing)", &["backspace", "shift-backspace"]),
    ("edit-delete-forward", "Viewer: Delete forward (editing)", &["delete"]),
    ("edit-delete-word-back", "Viewer: Delete a word back (editing)", &["alt-backspace"]),
    ("edit-delete-word-forward", "Viewer: Delete a word forward (editing)", &["alt-delete"]),
    ("edit-delete-line-start", "Viewer: Delete to the line's start (editing)", &["cmd-backspace"]),
    ("edit-newline", "Viewer: New line (editing)", &["enter", "shift-enter"]),
    ("edit-tab", "Viewer: Indent (editing)", &["tab"]),
    ("edit-select-all", "Viewer: Select all (editing)", &["cmd-a"]),
    ("edit-undo", "Viewer: Undo (editing)", &["cmd-z"]),
    ("edit-redo", "Viewer: Redo (editing)", &["cmd-shift-z"]),
    ("edit-cut", "Viewer: Cut (editing)", &["cmd-x"]),
    ("edit-paste", "Viewer: Paste (editing)", &["cmd-v"]),
];

/// Per-pane UI state (keyed by layout slot via [`Panes`]), so two file panes
/// never share their Find/Go-to-line/Match-case state and switching workspaces
/// doesn't reset them.
#[derive(Default)]
struct PaneUi {
    /// The file path this pane showed last; switching to a different file
    /// resets its bars.
    path: String,
    source: bool,
    pending_line: Option<u64>,
    goto_open: bool,
    goto_focus: bool,
    find_open: bool,
    find_focus: bool,
    find_jump: bool,
    find_query: String,
    case_sensitive: bool,
    /// Filterable language menu state.
    lang_menu: FilterMenu,
}

#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent plugin flags (waiting, declined, polling, keys_sent, wrap)"
)]
struct Viewer {
    /// Views another device mounted (`mounted_elsewhere`), as first asked.
    elsewhere: BTreeMap<u64, bool>,
    /// Views whose per-view subscription has already been narrowed (dropping
    /// `Topic::Views` once their pane slot and `elsewhere` flag are learned).
    narrowed_views: BTreeSet<u64>,
    previews: preview::Previews,
    /// Open files: absolute path → handle.
    files: BTreeMap<String, u32>,
    /// Opening a file failed (not a permission problem), by path.
    errors: BTreeMap<String, String>,
    /// Waiting for the user to allow reading files; retried on `plugins-changed`.
    waiting: bool,
    /// The user declined to let this plugin read files.
    declined: bool,
    /// What each live view shows, as of its last render: view id → path.
    views: BTreeMap<u64, String>,
    /// Per-pane UI state, keyed by layout slot.
    panes: Panes<PaneUi>,
    /// A `find-poll` timer is armed.
    polling: bool,
    /// The file view's keys went to the host since this build loaded.
    keys_sent: bool,
    /// Every language the host highlights (fetched when first needed).
    languages: Vec<String>,
    /// Soft wrap (a setting, for every file pane).
    wrap: bool,
    /// What we last put in the catalog.
    published: Vec<String>,
    /// Files with unsaved changes, as last published (`unsaved::CHANNEL`).
    unsaved: BTreeMap<String, unsaved::Draft>,
    /// Saves asked for by `call-plugin`, by path (`Draft::tries`).
    tries: BTreeMap<String, u64>,
    /// Why the host wouldn't start a save, by path, until the next one.
    refusals: BTreeMap<String, String>,
    /// The paths panes showed when they last changed: a file with unsaved
    /// changes gone from them gets a toast.
    shown: BTreeSet<String>,
}

impl Plugin for Viewer {
    fn manifest(&self) -> Manifest {
        let manifest = manifest(ID, "Viewer")
            .description(
                "Shows text files of any size, and edits them up to 500 MB: sources, logs, data",
            )
            .panel("file", "File")
            .viewer(Ref::FILE, "file")
            .command("save", "Viewer: Save", Some("cmd-s"))
            .command("go-to-line", "Viewer: Go to line…", Some("cmd-l"))
            .command("find", "Viewer: Find…", Some("cmd-f"))
            .command("language", "Viewer: Set the language…", None)
            .command("toggle-wrap", "Viewer: Toggle soft wrap", Some("alt-z"))
            .command("find-next", "Viewer: Next match", Some("cmd-g"))
            .command("find-previous", "Viewer: Previous match", Some("cmd-shift-g"))
            .command("mention", "Viewer: Mention the file in the composer", None)
            .command("copy-path", "Viewer: Copy the file's path", None)
            .command("open-default", "Viewer: Open the file with its default app", None)
            .capability("read-files")
            .capability("write-files");
        VIEW_KEYS
            .iter()
            .fold(manifest, |m, (name, title, defaults)| m.key(name, title, defaults))
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        // Remote views going (`PhoneViewsChanged`) prune their state.
        hal_sdk::panes::hear_remote_views();
        self.files = session::load(FILES_KEY).unwrap_or_default();
        self.wrap = host::kv_get(WRAP_KEY).is_some();
        // The commands are about the file in front of you: their keys work
        // in file panes, and there win over the same keys elsewhere (⌘L
        // focuses the composer anywhere else).
        host::scope_commands(&COMMANDS.map(str::to_owned));
        interests::subscribe(&[
            // Panes closed (`ViewsChanged`): their files are closed too.
            Interest::all(Topic::Views),
            // The user answering the "read files" question (`PluginsChanged`).
            Interest::all(Topic::Plugins),
            // Rebound keys (`KeybindingsChanged`), sent on to the file views.
            Interest::all(Topic::Keybindings),
        ]);
        // After a restart in place the host still has the unsaved text:
        // open those files again, so they're published and can be saved.
        let paths: Vec<String> = session::load(UNSAVED_KEY).unwrap_or_default();
        for path in paths {
            self.handle(&path);
        }
        self.sync_drafts(None);
        // Paths whose changes are gone by now (recovered, dropped) aren't
        // opened again next time.
        session::save(UNSAVED_KEY, &self.unsaved.keys().cloned().collect::<Vec<String>>());
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        let Some(reference) = Ref::of(view).and_then(|r| r.id_of(Ref::FILE).map(str::to_owned))
        else {
            return notice("No file to show.", None);
        };
        let (path, line) = Ref::file_location(&reference);
        // A literal filename such as "notes.txt:2" still opens from Files.
        let (path, line) = if line.is_some() && self.handle(&reference).is_some() {
            (reference.as_str(), None)
        } else {
            (path, line)
        };
        let path = path.to_owned();
        let learned = self.panes.learn(view.id).is_some();
        self.views.insert(view.id, path.clone());
        if !self.keys_sent {
            self.send_keys();
        }
        let handle = self.handle(&path);
        // Cheap: the host redraws only when it changes.
        if let Some(handle) = handle {
            host::set_file_view_wrap(handle, self.wrap);
        }
        let info = handle.and_then(host::file);
        let text_file = info.as_ref().is_some_and(|i| !i.binary);
        // Asked each time: a long line or a bad byte can turn up as it's indexed.
        let refused = handle.filter(|_| text_file).and_then(|h| host::file_edit(h).err());
        let mut draft = handle.and_then(host::file_edit_state);
        if let Some(d) = draft.as_mut().filter(|d| d.error.is_none()) {
            d.error = self.refusals.get(&path).cloned();
        }
        let key = self.panes.key(view.id);
        let (goto, find, case_sensitive) = {
            let pane = self.panes.get_or_default(view.id);
            if pane.path != reference {
                let cs = pane.case_sensitive;
                *pane = PaneUi {
                    path: reference.clone(),
                    source: line.is_some(),
                    pending_line: line,
                    case_sensitive: cs,
                    ..PaneUi::default()
                };
                host::set_input_text(&input_id(FIND, &key), "");
                host::set_input_text(&input_id(GOTO, &key), "");
            }
            if let (Some(line), Some(handle), Some(info)) = (pane.pending_line, handle, &info)
                && (info.done || info.lines >= line)
            {
                host::file_view_scroll(handle, line - 1);
                pane.pending_line = None;
            }
            let goto = pane.goto_open && text_file;
            if goto && std::mem::take(&mut pane.goto_focus) {
                host::focus_input(&input_id(GOTO, &key));
            }
            let find = pane.find_open && text_file;
            if find && std::mem::take(&mut pane.find_focus) {
                host::focus_input(&input_id(FIND, &key));
            }
            (goto, find, pane.case_sensitive)
        };
        let found = handle.filter(|_| find).and_then(host::file_find_state);
        let jumping = self.views.keys().any(|&id| self.panes.get(id).is_some_and(|p| p.find_jump));
        if found.as_ref().is_some_and(|f| !f.done) || jumping {
            self.arm_poll();
        }
        let available = preview::is_markdown(&path)
            && info.as_ref().is_some_and(|i| !i.binary && i.size <= u64::from(preview::MAX_BYTES));
        let preview = available && self.panes.get(view.id).is_some_and(|p| !p.source);
        let body = match handle {
            Some(h) if preview => self.previews.render(view.id, h, &path),
            _ => {
                self.body(&path, handle, info.as_ref(), self.errors.get(&path).map(String::as_str))
            }
        };
        let current_lang = handle.and_then(host::file_view_language);
        let lang_menu = if text_file && !preview {
            self.language_menu(view.id, current_lang.as_deref())
        } else {
            None
        };
        let remote = *self
            .elsewhere
            .entry(view.id)
            .or_insert_with(|| hal_sdk::remote::mounted_elsewhere(view));
        // Once the view's pane slot and `elsewhere` flag are cached, drop
        // `Topic::Views` from this view's render subscription so focus changes
        // elsewhere don't re-render file / Markdown previews.
        if learned && self.narrowed_views.insert(view.id) {
            interests::subscribe_view(view.id, &viewer_view_interests());
        }
        // Another device's view shows the saved file, read-only: no dot,
        // save, refusal or disk-change bar there.
        let (refused, draft) = if remote { (None, None) } else { (refused, draft) };
        // Why it didn't save, or why it can't be edited: under the header,
        // where it has room.
        let note = match (draft.as_ref().and_then(|d| d.error.clone()), refused) {
            (Some(error), _) => Some((format!("Couldn't save: {error}"), true)),
            (None, Some(why)) if text_file => Some((format!("Read-only: {why}"), false)),
            _ => None,
        };
        div()
            .size_full()
            .flex_col()
            .text_sm()
            .child(header(
                view.id,
                &path,
                info.as_ref(),
                current_lang,
                lang_menu,
                Shown {
                    wrap: self.wrap,
                    narrow: view.width > 0. && view.width < NARROW_PANE,
                    preview: available.then_some(preview),
                    remote,
                },
                draft.as_ref(),
            ))
            .when_some(note, |d, (note, error)| d.child(note_bar(note, error)))
            .when_some(
                draft.and_then(|d| Some((d.changed_on_disk?, d.saving))),
                |d, (change, saving)| d.child(disk_bar(view.id, change, saving)),
            )
            .when(goto, |d| d.child(goto_bar(&key)))
            .when(find, |d| d.child(find_bar(view.id, &key, found.as_ref(), case_sensitive)))
            .child(body)
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        self.handle_event(view, event);
        self.publish();
        if self.sync_drafts(None) {
            self.close_unshown();
        }
    }

    /// `save` and `discard` a file's unsaved changes, by path (the layout's
    /// card when its last tab closes).
    fn call(&mut self, method: &str, args: Vec<String>, _: &Caller) -> Result<String, String> {
        let path = args.first().ok_or("Give the file's path.")?.clone();
        match method {
            "save" => {
                *self.tries.entry(path.clone()).or_default() += 1;
                let saved = self.save(&path);
                self.sync_drafts(saved.is_ok().then_some(path.as_str()));
                saved.map(|()| String::new())
            }
            "discard" => {
                let &handle = self.files.get(&path).ok_or_else(|| format!("{path} isn't open."))?;
                host::file_edit_resolve(handle, false);
                Ok(String::new())
            }
            _ => Err(format!("No method \"{method}\".")),
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ViewsChanged | HostEvent::PhoneViewsChanged => self.close_unshown(),
            // Maybe the user answered the "read files" question: try again.
            HostEvent::PluginsChanged => self.waiting = false,
            HostEvent::KeybindingsChanged => self.send_keys(),
            // Invalidate rendered Markdown even when an in-place edit kept its size.
            HostEvent::PathChanged(path) => {
                if let Some(handle) = self.files.get(&path) {
                    self.previews.forget(*handle);
                }
            }
            HostEvent::WorkerMessage((name, message)) if name == "markdown" => {
                self.previews.received(&message)
            }
            HostEvent::WorkerError((name, error)) if name == "markdown" => {
                self.previews.failed(&error)
            }
            _ => {}
        }
        self.publish();
        // Saved or dropped while no pane shows it: close it now.
        if self.sync_drafts(None) {
            self.close_unshown();
        }
    }
}

impl Viewer {
    fn handle_event(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        if let Some(view) = view {
            self.panes.learn(view.id);
        }
        let action = match event {
            UiEvent::Action(a) | UiEvent::Command(a) => a,
            // The unsaved-changes toast's Open.
            UiEvent::NotificationActivated(n) => {
                if let Some(path) = n.key.strip_prefix(UNSAVED_TOAST)
                    && n.action.as_deref() == Some("open")
                {
                    host::open(&Ref::file(path.to_owned()).as_string(), Placement::Auto);
                }
                return;
            }
            UiEvent::InputKey((state, key)) => {
                if let Some(pane_key) = parse_key(&state.id, GOTO) {
                    if let Some(id) =
                        view.map(|v| v.id).or_else(|| self.panes.view_for_key(pane_key))
                    {
                        match key.as_str() {
                            "enter" => {
                                self.go_to(id, &state.text);
                                self.close_goto(id);
                            }
                            "escape" => self.close_goto(id),
                            _ => {}
                        }
                    }
                } else if let Some(pane_key) = parse_key(&state.id, LANG) {
                    if let Some(id) =
                        view.map(|v| v.id).or_else(|| self.panes.view_for_key(pane_key))
                    {
                        self.language_key(id, &state, &key);
                    }
                } else if let Some(pane_key) = parse_key(&state.id, FIND)
                    && let Some(id) =
                        view.map(|v| v.id).or_else(|| self.panes.view_for_key(pane_key))
                {
                    match key.as_str() {
                        "enter" => self.find_next(id, true),
                        "shift-enter" => self.find_next(id, false),
                        "escape" => self.close_find(id),
                        _ => {}
                    }
                }
                return;
            }
            UiEvent::InputChanged(state) => {
                if let Some(pane_key) = parse_key(&state.id, FIND) {
                    if let Some(id) =
                        view.map(|v| v.id).or_else(|| self.panes.view_for_key(pane_key))
                    {
                        self.search(id, &state.text);
                    }
                } else if let Some(pane_key) = parse_key(&state.id, LANG)
                    && let Some(pane) = self.panes.by_key_mut(pane_key)
                {
                    pane.lang_menu.on_input_changed(&state);
                }
                return;
            }
            // Clicking away (into the file, say) puts the box away.
            UiEvent::InputFocus((input, false)) => {
                if let Some(pane_key) = parse_key(&input, GOTO)
                    && let Some(pane) = self.panes.by_key_mut(pane_key)
                {
                    pane.goto_open = false;
                }
                return;
            }
            UiEvent::Timer(token) => {
                if token == FIND_POLL {
                    self.polling = false;
                    self.jump_to_first_matches();
                } else if let Some(id) = parse_view(&token, REFOCUS)
                    && self.views.contains_key(&id)
                {
                    host::focus_view(id);
                }
                return;
            }
            _ => return,
        };
        // Header buttons carry their view ("go-to-line:<id>"); commands act
        // on the viewer with the keyboard, else the only one on screen.
        let (name, arg) = action.split_once(':').unwrap_or((action.as_str(), ""));
        let ours = view.filter(|v| v.surface == "file").map(|v| v.id);
        let target = arg.parse().ok().or(ours).or_else(|| self.command_target());
        if let Some(id) = target {
            self.panes.learn(id);
        }
        let path = target.and_then(|id| self.path_of(id));
        match (name, target, path) {
            ("toggle-markdown", Some(id), Some(_)) => {
                let pane = self.panes.get_or_default(id);
                pane.source = !pane.source;
                pane.goto_open = false;
                pane.lang_menu.close();
                if pane.find_open {
                    self.close_find(id);
                }
            }
            ("go-to-line", Some(id), Some(_)) => {
                let key = self.panes.key(id);
                let pane = self.panes.get_or_default(id);
                pane.source = true;
                if pane.goto_open {
                    host::focus_input(&input_id(GOTO, &key));
                } else {
                    pane.goto_open = true;
                    pane.goto_focus = true;
                    host::set_input_text(&input_id(GOTO, &key), "");
                }
            }
            ("find", Some(id), Some(_)) => {
                let key = self.panes.key(id);
                let pane = self.panes.get_or_default(id);
                pane.source = true;
                if pane.find_open {
                    host::focus_input(&input_id(FIND, &key));
                } else {
                    pane.find_open = true;
                    pane.find_focus = true;
                }
            }
            ("language", Some(id), Some(_)) => {
                if self.handle_of(id).and_then(host::file).is_some_and(|i| i.binary) {
                    return;
                }
                let key = self.panes.key(id);
                let is_open = self.panes.get(id).is_some_and(|p| p.lang_menu.is_open());
                if is_open {
                    if let Some(pane) = self.panes.get_mut(id) {
                        pane.lang_menu.close();
                    }
                } else {
                    let current = self.handle_of(id).and_then(host::file_view_language);
                    let entries = self.language_entries("");
                    let initial = current
                        .as_deref()
                        .and_then(|name| entries.iter().position(|e| e == name))
                        .unwrap_or(0);
                    let pane = self.panes.get_or_default(id);
                    pane.source = true;
                    pane.lang_menu.open(input_id(LANG, &key), initial);
                }
            }
            ("close-language", Some(id), _) => {
                if let Some(pane) = self.panes.get_mut(id) {
                    pane.lang_menu.close();
                }
            }
            ("close-language", None, _) => {
                for pane in self.panes.values_mut() {
                    pane.lang_menu.close();
                }
            }
            ("toggle-wrap", _, _) => {
                self.wrap = !self.wrap;
                host::kv_set(WRAP_KEY, self.wrap.then_some("on"));
            }
            ("set-language", Some(id), Some(_)) => {
                let name = action.splitn(3, ':').nth(2).unwrap_or_default().to_owned();
                self.set_language(id, &name);
            }
            ("find-next", Some(id), Some(_)) => self.find_next(id, true),
            ("find-previous", Some(id), Some(_)) => self.find_next(id, false),
            ("close-find", Some(id), Some(_)) => self.close_find(id),
            ("match-case", Some(id), Some(_)) => {
                let (case_sensitive, query) = {
                    let pane = self.panes.get_or_default(id);
                    pane.case_sensitive = !pane.case_sensitive;
                    (pane.case_sensitive, pane.find_query.clone())
                };
                if let Some(handle) = self.handle_of(id) {
                    let q = host::file_find_state(handle)
                        .map(|f| f.query)
                        .filter(|q| !q.is_empty())
                        .unwrap_or(query);
                    host::file_find(handle, &q, case_sensitive);
                }
            }
            ("save", _, Some(path)) => {
                let dirty = self.files.get(&path).and_then(|h| host::file_edit_state(*h));
                if dirty.is_some_and(|d| d.dirty) {
                    // Why it won't start shows in the header too.
                    if let Err(err) = self.save(&path) {
                        host::log(&format!("couldn't save {path}: {err}"));
                    }
                }
            }
            ("disk-reload", Some(id), _) => {
                if let Some(handle) = self.handle_of(id) {
                    host::file_edit_resolve(handle, false);
                }
            }
            ("disk-keep", Some(id), _) => {
                if let Some(handle) = self.handle_of(id) {
                    host::file_edit_resolve(handle, true);
                }
            }
            ("mention", _, Some(path)) => host::call_plugin("hal.composer", "mention", &[path]),
            ("copy-path", _, Some(path)) => host::copy_to_clipboard(&path),
            ("open-default", _, Some(path)) => host::open_url(&file_url(&path)),
            ("retry", _, _) => {
                self.errors.clear();
                self.declined = false;
            }
            _ => {}
        }
    }

    /// The viewer a command acts on: the focused view if it's one of ours,
    /// else the only one of ours on screen.
    fn command_target(&self) -> Option<u64> {
        let ours: Vec<u64> =
            host::views().into_iter().filter(|v| v.plugin == ID).map(|v| v.id).collect();
        if let Some(id) = host::focused_view().filter(|id| ours.contains(id)) {
            return Some(id);
        }
        match ours.as_slice() {
            [only] => Some(*only),
            _ => None,
        }
    }

    /// "Go to line" in view `id`: `123`, `1,234` or `123:4` (the column is
    /// ignored for now), 1-based as shown.
    fn go_to(&self, id: u64, text: &str) {
        let Some(handle) = self.views.get(&id).and_then(|path| self.files.get(path)) else {
            return;
        };
        if let Some(line) = parse_line(text) {
            host::file_view_scroll(*handle, line.saturating_sub(1));
        }
    }

    /// The file view `id` shows: as of its last render, else as the host
    /// lists it (just after a reload, before it has drawn).
    fn path_of(&mut self, id: u64) -> Option<String> {
        let slot = match self.views.entry(id) {
            Entry::Occupied(path) => return Some(path.get().clone()),
            Entry::Vacant(slot) => slot,
        };
        let view =
            hal_sdk::panes::all_views().into_iter().find(|v| v.id == id && v.plugin == ID)?;
        let r = Ref::parse(&view.reference)?;
        let path = Ref::file_location(r.id_of(Ref::FILE)?).0.to_owned();
        Some(slot.insert(path).clone())
    }

    fn handle_of(&self, view: u64) -> Option<u32> {
        self.views.get(&view).and_then(|path| self.files.get(path)).copied()
    }

    /// Hand the file view's keys, as the user has them bound, to the host.
    fn send_keys(&mut self) {
        let mut keys = Vec::new();
        for (name, _, _) in VIEW_KEYS {
            keys.extend(host::keys_for(name).into_iter().map(|key| (key, name.to_owned())));
        }
        // Before the first render `keys-for` has nothing: try again then.
        self.keys_sent = !keys.is_empty();
        if self.keys_sent {
            host::file_view_keys(&keys);
        }
    }

    /// The language menu's entries for its filter: "Detect automatically"
    /// and "Plain Text" first, then the languages (fuzzy-ranked when typing).
    fn language_entries(&mut self, filter: &str) -> Vec<String> {
        if self.languages.is_empty() {
            self.languages = host::languages();
        }
        let all: Vec<String> = [AUTO, PLAIN]
            .into_iter()
            .map(str::to_owned)
            .chain(self.languages.iter().cloned())
            .collect();
        let query = filter.trim();
        if query.is_empty() {
            return all;
        }
        let mut scored: Vec<(i32, String)> = all
            .into_iter()
            .filter_map(|name| util::fuzzy_score(query, &name).map(|s| (s, name)))
            .collect();
        scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        scored.into_iter().map(|(_, name)| name).collect()
    }

    /// View `id`'s language menu, if it's open there.
    fn language_menu(&mut self, id: u64, current: Option<&str>) -> Option<El> {
        let query =
            self.panes.get(id).filter(|p| p.lang_menu.is_open())?.lang_menu.query().to_owned();
        let entries = self.language_entries(&query);
        let pane = self.panes.get_mut(id)?;
        let picked = pane.lang_menu.picked();
        let items = entries.iter().enumerate().map(|(ix, name)| {
            let selected = match current {
                Some(active) => active == name,
                None => name == PLAIN,
            };
            let glyph = if name == AUTO { "sparkle" } else { "code" };
            ui::menu_item(name.clone())
                .icon(glyph)
                .selected(selected)
                .highlighted(ix == picked)
                .on_click(format!("set-language:{id}:{name}"))
        });
        Some(
            pane.lang_menu
                .view(OverlayAnchor::BelowRight, format!("close-language:{id}"), "Filter languages")
                .width(240.)
                .max_height(320.)
                .empty("No such language")
                .rows(items)
                .into_el(),
        )
    }

    /// Up / down / Enter / Escape in the language menu's filter.
    fn language_key(&mut self, id: u64, state: &InputState, key: &str) {
        let Some(query) = self
            .panes
            .get(id)
            .filter(|p| p.lang_menu.is_open())
            .map(|p| p.lang_menu.query().to_owned())
        else {
            return;
        };
        let entries = self.language_entries(&query);
        let Some(pane) = self.panes.get_mut(id) else { return };
        match pane.lang_menu.on_key(state, key, entries.len()) {
            FilterAction::Submit(ix) => {
                if let Some(name) = entries.get(ix) {
                    self.set_language(id, &name.clone());
                }
            }
            FilterAction::Close => {
                if let Some(pane) = self.panes.get_mut(id) {
                    pane.lang_menu.close();
                }
                host::set_timer(REFOCUS_MS, &format!("{REFOCUS}{id}"));
            }
            FilterAction::Moved(_)
            | FilterAction::SubmitEmpty
            | FilterAction::Extra
            | FilterAction::Ignored => {}
        }
    }

    /// Highlight view `id`'s file as `name` (or guess, or plain), close the
    /// menu and give the keyboard back to the file.
    fn set_language(&mut self, id: u64, name: &str) {
        if let Some(pane) = self.panes.get_mut(id) {
            pane.lang_menu.close();
        }
        if let Some(handle) = self.handle_of(id) {
            host::set_file_view_language(handle, (name != AUTO).then_some(name));
        }
        host::set_timer(REFOCUS_MS, &format!("{REFOCUS}{id}"));
    }

    /// Search view `id`'s file for `query` as it's typed, and go to the
    /// first match after the cursor once there is one.
    fn search(&mut self, id: u64, query: &str) {
        let case_sensitive = {
            let pane = self.panes.get_or_default(id);
            query.clone_into(&mut pane.find_query);
            pane.find_jump = !query.is_empty();
            pane.case_sensitive
        };
        let Some(handle) = self.handle_of(id) else {
            return;
        };
        host::file_find(handle, query, case_sensitive);
        if !query.is_empty() {
            self.arm_poll();
        }
    }

    fn find_next(&mut self, id: u64, forward: bool) {
        if let Some(pane) = self.panes.get_mut(id) {
            pane.find_jump = false;
        }
        if let Some(handle) = self.handle_of(id) {
            host::file_find_next(handle, forward);
        }
    }

    /// Put view `id`'s Find bar away, stop its search (and the highlights),
    /// and give the keyboard back to the file.
    fn close_find(&mut self, id: u64) {
        let key = self.panes.key(id);
        if let Some(pane) = self.panes.get_mut(id) {
            pane.find_open = false;
            pane.find_focus = false;
            pane.find_jump = false;
            pane.find_query.clear();
        }
        if let Some(handle) = self.handle_of(id) {
            host::file_find(handle, "", false);
        }
        host::set_input_text(&input_id(FIND, &key), "");
        host::set_timer(REFOCUS_MS, &format!("{REFOCUS}{id}"));
    }

    /// Take the views waiting for a first match to it, once their search
    /// has one (or give up once it's done without).
    fn jump_to_first_matches(&mut self) {
        let waiting: Vec<u64> = self
            .views
            .keys()
            .copied()
            .filter(|&id| self.panes.get(id).is_some_and(|p| p.find_jump))
            .collect();
        for id in waiting {
            let found = self.handle_of(id).and_then(|h| Some((h, host::file_find_state(h)?)));
            match found {
                Some((handle, found)) if found.matches > 0 => {
                    host::file_find_next(handle, true);
                    if let Some(pane) = self.panes.get_mut(id) {
                        pane.find_jump = false;
                    }
                }
                Some((_, found)) if !found.done => {}
                _ => {
                    if let Some(pane) = self.panes.get_mut(id) {
                        pane.find_jump = false;
                    }
                }
            }
        }
    }

    fn arm_poll(&mut self) {
        if !self.polling {
            self.polling = true;
            host::set_timer(FIND_POLL_MS, FIND_POLL);
        }
    }

    /// Put view `id`'s Go to line box away and give the keyboard back to
    /// its file once a frame without the box is drawn.
    fn close_goto(&mut self, id: u64) {
        let key = self.panes.key(id);
        if let Some(pane) = self.panes.get_mut(id) {
            pane.goto_open = false;
            pane.goto_focus = false;
        }
        host::set_input_text(&input_id(GOTO, &key), "");
        host::set_timer(REFOCUS_MS, &format!("{REFOCUS}{id}"));
    }

    /// The handle `path` is shown with, opening it the first time.
    #[cfg_attr(
        dylint_lib = "hal_lints",
        expect(hash_twice, reason = "a hit keeps the handle; only a lost one is removed")
    )]
    fn handle(&mut self, path: &str) -> Option<u32> {
        if let Some(&handle) = self.files.get(path) {
            if host::file(handle).is_some_and(|i| i.path == path) {
                return Some(handle);
            }
            // Lost (a crash) or reused: open it again.
            self.files.remove(path);
        }
        if self.waiting || self.declined || self.errors.contains_key(path) {
            return None;
        }
        match host::file_open(path) {
            Ok(handle) => {
                self.files.insert(path.to_owned(), handle);
                session::save(FILES_KEY, &self.files);
                Some(handle)
            }
            Err(err) => {
                match host::capability("read-files") {
                    CapabilityState::Waiting | CapabilityState::Unasked => self.waiting = true,
                    CapabilityState::Declined => self.declined = true,
                    CapabilityState::Allowed | CapabilityState::Unavailable => {
                        self.errors.insert(path.to_owned(), err);
                    }
                }
                None
            }
        }
    }

    /// What a pane shows under its header: the file, or why it can't.
    fn body(
        &self,
        path: &str,
        handle: Option<u32>,
        info: Option<&FileInfo>,
        error: Option<&str>,
    ) -> El {
        match (info, error) {
            (_, Some(err)) => notice(err, Some(("Try again", "retry"))),
            (None, None) if self.declined => notice(
                "The viewer isn't allowed to read files. Allow it with `hal grant hal.viewer read-files`, then try again.",
                Some(("Try again", "retry")),
            ),
            (None, None) if self.waiting => notice("Waiting for you to allow reading files…", None),
            (None, None) => notice("Opening…", None),
            (Some(info), None) if info.binary => notice(
                &format!(
                    "{} looks like a binary file ({}), so it isn't shown.",
                    file_name(path),
                    format_bytes(info.size)
                ),
                Some(("Open with default app", "open-default")),
            ),
            (Some(info), None) => {
                let view = div().flex_1().min_h_0().child(file_view(handle.unwrap_or_default()));
                match &info.error {
                    Some(err) => div()
                        .flex_1()
                        .min_h_0()
                        .flex_col()
                        .child(
                            div().px(10.).py(4.).text_xs().text_color("warning").child(err.clone()),
                        )
                        .child(view),
                    None => view,
                }
            }
        }
    }

    /// Forget views that are gone, and close the files no view shows any
    /// more (another workspace's panes count: their views come back).
    fn close_unshown(&mut self) {
        // A paired computer's (or phone's) view of a file counts as shown.
        let views = hal_sdk::panes::all_views();
        self.panes.sync_views(&views, ID);
        let on_screen: BTreeSet<&str> = views
            .iter()
            .filter(|v| v.plugin == ID && !v.slot.is_empty())
            .map(|v| v.slot.as_str())
            .collect();
        for (slot, pane) in self.panes.iter_slots_mut() {
            if !on_screen.contains(slot) {
                pane.find_jump = false;
                pane.goto_focus = false;
                pane.find_focus = false;
                pane.lang_menu.close();
            }
        }
        let ours: BTreeSet<u64> = views.iter().filter(|v| v.plugin == ID).map(|v| v.id).collect();
        self.views.retain(|id, _| ours.contains(id));
        self.elsewhere.retain(|id, _| ours.contains(id));
        self.narrowed_views.retain(|id| ours.contains(id));
        let shown: BTreeSet<String> = views
            .into_iter()
            .filter(|v| v.plugin == ID)
            .map(|v| v.reference)
            .chain(host::offscreen())
            .filter_map(|r| Some(Ref::parse(&r)?.id_of(Ref::FILE)?.to_owned()))
            .flat_map(|path| {
                let (base, line) = Ref::file_location(&path);
                let base = line.map(|_| base.to_owned());
                std::iter::once(path).chain(base)
            })
            .collect();
        // The last pane of a file with unsaved changes closed without the
        // layout asking (a workspace closed, say): they're kept, and said.
        for path in self.unsaved.keys() {
            if self.shown.contains(path) && !shown.contains(path) {
                unsaved_toast(path);
            }
        }
        self.shown.clone_from(&shown);
        let before = self.files.len();
        self.files.retain(|path, handle| {
            // Unsaved changes stay open, to be saved or dropped later.
            let keep = shown.contains(path) || self.unsaved.contains_key(path);
            if !keep {
                self.previews.forget(*handle);
                if preview::is_markdown(path)
                    && let Err(error) = host::watch(path, false)
                {
                    host::log(&error);
                }
                host::file_close(*handle);
            }
            keep
        });
        self.errors.retain(|path, _| shown.contains(path));
        if self.files.len() != before {
            session::save(FILES_KEY, &self.files);
        }
    }

    /// Start saving `path`'s unsaved changes. Why the host won't shows in
    /// the header until the next try.
    fn save(&mut self, path: &str) -> Result<(), String> {
        let &handle = self.files.get(path).ok_or_else(|| format!("{path} isn't open."))?;
        self.refusals.remove(path);
        host::file_save(handle).inspect_err(|err| {
            self.refusals.insert(path.to_owned(), err.clone());
        })
    }

    /// Publish the files with unsaved changes (`unsaved::CHANNEL`), as
    /// they are now; `asked` was just asked to save (the host starts once
    /// this call returns). Returns whether one went (saved or dropped).
    fn sync_drafts(&mut self, asked: Option<&str>) -> bool {
        let mut now = BTreeMap::new();
        for (path, &handle) in &self.files {
            let Some(state) = host::file_edit_state(handle).filter(|s| s.dirty) else { continue };
            let draft = unsaved::Draft {
                saving: state.saving || asked == Some(path.as_str()),
                error: state.error.or_else(|| self.refusals.get(path).cloned()),
                changed: state.changed_on_disk,
                tries: self.tries.get(path).copied().unwrap_or_default(),
            };
            now.insert(path.clone(), draft);
        }
        if now == self.unsaved {
            return false;
        }
        for (path, draft) in &now {
            if self.unsaved.get(path) != Some(draft)
                && let Err(err) = channels::publish(unsaved::CHANNEL, path, &draft.encode())
            {
                host::log(&format!("couldn't publish unsaved changes of {path}: {err}"));
            }
        }
        let gone: Vec<String> =
            self.unsaved.keys().filter(|p| !now.contains_key(*p)).cloned().collect();
        for path in &gone {
            self.refusals.remove(path);
            if let Err(err) = channels::withdraw(unsaved::CHANNEL, path) {
                host::log(&format!("couldn't withdraw {path}'s unsaved changes: {err}"));
            }
        }
        if !self.unsaved.keys().eq(now.keys()) {
            session::save(UNSAVED_KEY, &now.keys().cloned().collect::<Vec<String>>());
        }
        self.unsaved = now;
        !gone.is_empty()
    }

    /// Put the open files in the catalog, so a pane's picker and ⌘P offer
    /// them. Only when they changed (never from `render`: publishing
    /// re-renders).
    fn publish(&mut self) {
        let paths: Vec<String> = self.files.keys().cloned().collect();
        if paths == self.published {
            return;
        }
        let entries: Vec<CatalogEntry> = paths
            .iter()
            .map(|path| {
                let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
                CatalogEntry {
                    reference: Ref::file(path.clone()).as_string(),
                    title: name.to_owned(),
                    icon: Some("file".into()),
                    detail: Some(dir.to_owned()),
                    ..Default::default()
                }
            })
            .collect();
        host::publish_catalog(&entries);
        self.published = paths;
    }
}

// ---- Pieces ---------------------------------------------------------------------

/// The file's name and folder, its size and line count, and buttons.
/// The path, size and lines, the language (a menu), and buttons.
/// How the header's file is shown: soft wrap, the markdown preview (none
/// when there's none), and in another device's view.
struct Shown {
    wrap: bool,
    /// A narrow pane: no size or language menu, so the path and buttons fit.
    narrow: bool,
    preview: Option<bool>,
    remote: bool,
}

fn header(
    view: u64,
    path: &str,
    info: Option<&FileInfo>,
    language: Option<String>,
    menu: Option<El>,
    Shown { wrap, narrow, preview, remote }: Shown,
    draft: Option<&FileEditInfo>,
) -> El {
    let status = status_of(info);
    let saving = draft.is_some_and(|d| d.saving);
    let text_file = info.is_some_and(|i| !i.binary);
    let dirty = draft.as_ref().is_some_and(|d| d.dirty);
    let editing = draft.is_some();
    let status = if saving { "Saving…".to_owned() } else { status };
    // In a narrow pane only "Saving…" shows here.
    let status = if narrow && !saving { String::new() } else { status };
    // The pane's title has the name already: the full path, here.
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(4.)
        .px(10.)
        .py(3.)
        .border_b(1.)
        .border_color("border")
        .text_xs()
        .text_color("text-faint")
        .when(dirty, |d| {
            d.child(div().flex_none().size(6.).rounded(3.).bg("accent").tooltip("Unsaved changes"))
        })
        // Some of the path stays before the size gives way.
        .child(
            div()
                .flex_1()
                .min_w(40.)
                .truncate()
                .child(sel_text(path.to_owned()))
                .tooltip(path.to_owned()),
        )
        // Gives way before the buttons do, in a narrow pane.
        .child(div().min_w_0().truncate().child(status))
        .when_some(preview, |d, active| {
            d.child(
                div()
                    .flex_none()
                    .px(6.)
                    .py(2.)
                    .rounded(4.)
                    .hover(|s| s.bg("surface-hover").text_color("text"))
                    .on_click(format!("toggle-markdown:{view}"))
                    .child(if active { "Source" } else { "Preview" }),
            )
        })
        // An open menu hangs from its trigger: it shows while the menu does.
        .when(text_file && preview != Some(true) && (!narrow || menu.is_some()), |d| {
            d.child(
                ui::menu_trigger(language.unwrap_or_else(|| "Plain text".into()))
                    .compact()
                    .color("text-faint")
                    .tooltip("Language")
                    .on_click(format!("language:{view}"))
                    .menu_opt(menu)
                    .into_el()
                    .flex_none(),
            )
        })
        .when(text_file && preview != Some(true), |d| d.child(wrap_button(view, wrap, editing)))
        .when(text_file, |d| {
            d.child(
                icon_button("search").size(20.).tooltip("Find").on_click(format!("find:{view}")),
            )
            .child(
                icon_button("list")
                    .size(20.)
                    .tooltip("Go to line")
                    .on_click(format!("go-to-line:{view}")),
            )
        })
        // Another device's view: this Mac's composer isn't where it is.
        .when(!remote, |d| {
            d.child(
                icon_button("message")
                    .size(20.)
                    .tooltip("Mention in composer")
                    .on_click(format!("mention:{view}")),
            )
        })
        .child(
            icon_button("copy")
                .size(20.)
                .tooltip("Copy path")
                .on_click(format!("copy-path:{view}")),
        )
}

/// Soft wrap on or off. While editing, ⌥Z types: this is the way to wrap.
fn wrap_button(view: u64, wrap: bool, editing: bool) -> El {
    let tip = if editing {
        "Soft wrap".to_owned()
    } else {
        format!("Soft wrap ({})", hal_sdk::util::pretty_keys("alt-z"))
    };
    div()
        .flex_none()
        .px(5.)
        .py(1.)
        .rounded(4.)
        .when(wrap, |d| d.bg("accent-soft").text_color("accent"))
        .hover(|s| s.bg("surface-hover").text_color("text"))
        .tooltip(tip)
        .on_click(format!("toggle-wrap:{view}"))
        .child("Wrap")
}

/// The file's size and lines, and how far indexing got.
fn status_of(info: Option<&FileInfo>) -> String {
    match info {
        Some(info) if !info.done => {
            let pct = (info.indexed * 100).checked_div(info.size).unwrap_or(100);
            format!(
                "{} · indexing {pct}% · {} lines so far",
                format_bytes(info.size),
                group(info.lines)
            )
        }
        Some(info) => format!("{} · {} lines", format_bytes(info.size), group(info.lines)),
        None => String::new(),
    }
}

/// Why the file didn't save (`error`), or why it can't be edited, under
/// the header: it wraps in a narrow pane.
fn note_bar(note: String, error: bool) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(6.)
        .px(10.)
        .py(4.)
        .border_b(1.)
        .border_color("border")
        .text_xs()
        .bg(if error { "warning-soft" } else { "surface" })
        .when(error, |d| d.child(icon("alert").size(12.).text_color("warning").flex_none()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(if error { "text" } else { "text-muted" })
                .child(note),
        )
}

/// "Changed on disk" (or deleted) under the header, while the file has
/// unsaved changes: drop them and load the file, or keep them. Not
/// Reload while a save runs. The buttons go under the text in a narrow pane.
fn disk_bar(view: u64, change: DiskChange, saving: bool) -> El {
    let what = match change {
        DiskChange::Changed => "Changed",
        DiskChange::Deleted => "Deleted",
    };
    let reload = bar_button("Reload");
    let reload = if saving {
        reload.text_color("text-faint").tooltip("Saving…")
    } else {
        reload
            .tooltip("Drop your changes and show the file as it is now")
            .on_click(format!("disk-reload:{view}"))
    };
    div()
        .flex_none()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(6.)
        .px(10.)
        .py(4.)
        .border_b(1.)
        .border_color("border")
        .bg("warning-soft")
        .text_xs()
        .child(icon("alert").size(12.).text_color("warning").flex_none())
        .child(
            div()
                .flex_1()
                .min_w(120.)
                .text_color("text")
                .child(format!("{what} on disk. Your changes aren't saved.")),
        )
        .child(
            div().flex_none().flex_row().gap(6.).child(reload).child(
                bar_button("Keep mine")
                    .tooltip("Keep your text; saving writes it over the file")
                    .on_click(format!("disk-keep:{view}")),
            ),
        )
}

/// A small button for the bars under the header.
fn bar_button(label: &str) -> El {
    div()
        .flex_none()
        .nowrap()
        .px(8.)
        .py(2.)
        .rounded(6.)
        .text_xs()
        .medium()
        .bg("surface-raised")
        .border_1()
        .border_color("border-strong")
        .text_color("text")
        .hover(|s| s.bg("surface-hover"))
        .child(label.to_owned())
}

/// "config.toml has unsaved changes", with Open.
fn unsaved_toast(path: &str) {
    let spec = NotificationSpec {
        key: format!("{UNSAVED_TOAST}{path}"),
        kind: "viewer.unsaved".into(),
        level: NotificationLevel::Warning,
        title: format!("{} has unsaved changes", file_name(path)),
        body: Some("Open it to save them, or to drop them.".into()),
        open: Some(Ref::file(path.to_owned()).as_string()),
        actions: vec![NotificationAction { id: "open".into(), label: "Open".into() }],
        ..Default::default()
    };
    if let Err(err) = host::notify(&spec) {
        host::log(&format!("couldn't say {path} has unsaved changes: {err}"));
    }
}

/// The Go to line box, under the header.
fn goto_bar(key: &str) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(10.)
        .py(4.)
        .border_b(1.)
        .border_color("border")
        .bg("surface")
        .text_xs()
        .child(text("Go to line").text_color("text-faint"))
        .child(
            div()
                .w(140.)
                .px(6.)
                .py(2.)
                .rounded(5.)
                .bg("app-bg")
                .border_1()
                .border_color("border")
                .child(
                    text_input(input_id(GOTO, key), "Line number")
                        .max_lines(1)
                        .intercept(&["enter", "escape"]),
                ),
        )
        .child(text("Enter to go, Esc to cancel").text_color("text-faint"))
}

fn notice(message: &str, button_action: Option<(&str, &str)>) -> El {
    let mut state = ui::empty_state(message).selectable();
    if let Some((label, act)) = button_action {
        state = state.action(button(label).on_click(act));
    }
    state.into_el()
}

/// The Find bar, under the header: the query, how many lines match and
/// which one the cursor is on, Match case, previous / next and close.
fn find_bar(view: u64, key: &str, found: Option<&FileFindInfo>, case_sensitive: bool) -> El {
    let status = match found {
        None => String::new(),
        Some(f) if f.matches == 0 && !f.done => "Searching…".into(),
        Some(f) if f.matches == 0 => "No matches".into(),
        Some(f) => {
            let more = if f.done { "" } else { "+" };
            let capped = if f.capped { " (stopped there)" } else { "" };
            match f.current {
                Some(ix) => format!("{} of {}{more}{capped}", group(ix + 1), group(f.matches)),
                None => format!("{}{more} matching lines{capped}", group(f.matches)),
            }
        }
    };
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(6.)
        .px(10.)
        .py(4.)
        .border_b(1.)
        .border_color("border")
        .bg("surface")
        .text_xs()
        .child(icon("search").size(12.).text_color("text-faint"))
        .child(
            div()
                .w(220.)
                .px(6.)
                .py(2.)
                .rounded(5.)
                .bg("app-bg")
                .border_1()
                .border_color("border")
                .child(text_input(input_id(FIND, key), "Find").max_lines(1).intercept(&[
                    "enter",
                    "shift-enter",
                    "escape",
                ])),
        )
        .child(
            div()
                .px(5.)
                .py(1.)
                .rounded(4.)
                .medium()
                .when(case_sensitive, |d| d.bg("accent-soft").text_color("accent"))
                .when(!case_sensitive, |d| d.text_color("text-faint"))
                .hover(|s| s.bg("surface-hover"))
                .tooltip("Match case")
                .on_click(format!("match-case:{view}"))
                .child("Aa"),
        )
        .child(div().flex_1().min_w_0().truncate().text_color("text-faint").child(status))
        .child(
            icon_button("arrow-up")
                .size(20.)
                .tooltip(format!(
                    "Previous match ({})",
                    hal_sdk::util::mac_or("⇧Enter", "shift-enter")
                ))
                .on_click(format!("find-previous:{view}")),
        )
        .child(
            icon_button("chevron-down")
                .size(20.)
                .tooltip("Next match (Enter)")
                .on_click(format!("find-next:{view}")),
        )
        .child(
            icon_button("x")
                .size(20.)
                .tooltip("Close (Esc)")
                .on_click(format!("close-find:{view}")),
        )
}

/// A pane's input: `<prefix><pane key>`.
fn input_id(prefix: &str, key: &str) -> String {
    format!("{prefix}{key}")
}

/// The pane key in `<prefix><key>`.
fn parse_key<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    s.strip_prefix(prefix).filter(|rest| !rest.is_empty())
}

/// The view id in `<prefix><id>`.
fn parse_view(s: &str, prefix: &str) -> Option<u64> {
    s.strip_prefix(prefix)?.parse().ok()
}

/// A 1-based line number as typed: `1234`, `1,234`, `1_234`, `1234:5`.
fn parse_line(text: &str) -> Option<u64> {
    let line = text.trim().split(':').next()?;
    line.replace([',', '_'], "").parse().ok()
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// "1.4 MB", in powers of 1000 like Finder.
fn format_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1000. && unit + 1 < UNITS.len() {
        value /= 1000.;
        unit += 1;
    }
    if unit == 0 { format!("{n} bytes") } else { format!("{value:.1} {}", UNITS[unit]) }
}

/// "12,345,678".
fn group(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

export_plugin!(Viewer, worker: preview::Reader);

/// Per-view render interests once a viewer pane has learned its slot and
/// `elsewhere` flag: covers `capability("read-files")` (`Plugins`) and
/// `keys_for` (`Keybindings`) without waking on unrelated `Views`/focus changes.
fn viewer_view_interests() -> [Interest; 2] {
    [Interest::all(Topic::Plugins), Interest::all(Topic::Keybindings)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_line_numbers() {
        assert_eq!(parse_line(" 1,234 "), Some(1234));
        assert_eq!(parse_line("1_000:7"), Some(1000));
        assert_eq!(parse_line("12"), Some(12));
        assert_eq!(parse_line("x"), None);
        assert_eq!(parse_line(""), None);
    }

    #[test]
    fn parses_view_ids() {
        assert_eq!(parse_view("goto:42", GOTO), Some(42));
        assert_eq!(parse_view("refocus:7", REFOCUS), Some(7));
        assert_eq!(parse_view("goto:", GOTO), None);
        assert_eq!(parse_view("filter", GOTO), None);
    }

    #[test]
    fn formats_sizes_and_counts() {
        assert_eq!(format_bytes(512), "512 bytes");
        assert_eq!(format_bytes(1_929_090_000), "1.9 GB");
        assert_eq!(group(12345678), "12,345,678");
    }
}
