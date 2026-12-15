//! Browser: web pages in panes, drawn by the system's WebKit.
//!
//! It shows `http:`, `https:` and `about:` references, so whatever opens one
//! gets a page here: a link clicked in a conversation, `hal open https://…`,
//! ⌘K's "New web page" (`about:new`). The page itself is the host's
//! (`webview-open`), which the host draws at this plugin's page node
//! (`webview-show`); this plugin draws the toolbar, address bar autocomplete,
//! themed start page, find bar, settings and keys around it.
//!
//! Blank pages (`about:blank#<n>`) stay on a native, themed Start Page showing
//! recently visited websites (no white WebKit surface) until navigated, unless
//! a custom default page is set in Settings → Browser.
//!
//! Commands are scoped to Browser panes (`scope-commands`), so they work while
//! the page, address bar, find bar or start page has focus, win over global
//! pane shortcuts (`⌘[`, `⌘]`, `⌘L`), and appear in Settings → Keybindings and
//! ⌘K. `⌘[` / `⌘]` (and Mouse 4 / Mouse 5) navigate in the page first, return
//! to the Start Page when opened from one, and fall back to pane history.
//!
//! A page's JavaScript dialogs (`alert()`, `confirm()`, `prompt()`) show as a
//! bar under the toolbar, since nothing can draw over the page: Enter answers
//! OK, Escape Cancel, and a prompt's field gets the keyboard.
//!
//! Downloads (saved by the host to the Downloads folder) are listed under the
//! toolbar of the page that started them, or every pane's once that page is
//! gone, until dismissed: progress, then Show in Finder.

mod history;
mod permissions;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use hal_sdk::{
    host::{WebviewDialogInfo, WebviewDownload, WebviewInfo},
    interests::{self, Interest, Topic},
    panes::Panes,
    ui, *,
};

use history::{History, HistoryEntry, display_url, recordable};
use permissions::Permissions;

const ID: &str = "hal.browser";
const SETTINGS: &str = "settings";
/// Session-state key for the pages: reference → [`Page`].
const PAGES_KEY: &str = "pages";
/// Session-state key for the next blank page's number.
const NEXT_KEY: &str = "next-blank";
/// Persistent KV keys (`host::kv_*`).
const HISTORY_KEY: &str = "history";
const DEFAULT_PAGE_KEY: &str = "default-page";
const SEARCH_ENGINE_KEY: &str = "search-engine";
/// Where web links from conversations open: "external" (the default browser)
/// or missing (here). The host asks with the `link-target` method.
const LINKS_KEY: &str = "links";
/// What sites may do, as the user answered (see [`Permissions`]).
const PERMISSIONS_KEY: &str = "permissions";
/// Settings input id for the custom default page URL.
const SETTINGS_DEFAULT_PAGE_INPUT: &str = "settings:default-page";
/// `webview-open`'s change action, for every page.
const CHANGED: &str = "changed";
/// A pane's address input is `addr:<pane key>`, its find input `find:<pane key>`.
const ADDR: &str = "addr:";
const FIND: &str = "find:";
/// A pane's dialog input (a prompt's answer) is `dialog:<pane key>`.
const DIALOG: &str = "dialog:";
/// Blank pages' references: `about:blank#<n>`.
const BLANK: &str = "about:blank";
/// Custom default pages' references: `about:page#<n>` (unique per pane so two
/// new pages on the same default URL never collide).
const CUSTOM_PAGE: &str = "about:page";
/// The launcher in a new pane's picker and ⌘K ("New web page"): a pane asked to
/// show it shows the configured default page or a new start page instead.
const NEW: &str = "about:new";
const ZOOMS: [f32; 11] = [0.5, 0.67, 0.75, 0.8, 0.9, 1., 1.1, 1.25, 1.5, 1.75, 2.];

/// Downloads listed in a pane, at most (the newest).
const MAX_DOWNLOADS: usize = 4;
/// Suggestions shown in the address bar autocomplete dropdown.
const MAX_SUGGESTIONS: usize = 8;
/// Recent sites shown on the Start Page.
const MAX_START_RECENT: usize = 25;

/// Built-in search engines: (id, display name, search URL prefix).
const SEARCH_ENGINES: [(&str, &str, &str); 5] = [
    ("duckduckgo", "DuckDuckGo", "https://duckduckgo.com/?q="),
    ("google", "Google", "https://www.google.com/search?q="),
    ("kagi", "Kagi", "https://kagi.com/search?q="),
    ("perplexity", "Perplexity", "https://www.perplexity.ai/search?q="),
    ("ecosia", "Ecosia", "https://www.ecosia.org/search?q="),
];

/// Pane-scoped commands, as (name, title, default key).
const SCOPED_COMMANDS: [(&str, &str, Option<&str>); 16] = [
    ("address", "Browser: Edit the address", Some("cmd-l")),
    ("reload", "Browser: Reload", Some("cmd-r")),
    ("stop", "Browser: Stop loading", Some("cmd-.")),
    ("back", "Browser: Back", Some("cmd-[")),
    ("forward", "Browser: Forward", Some("cmd-]")),
    ("find", "Browser: Find in the page", Some("cmd-f")),
    ("find-next", "Browser: Next match", Some("cmd-g")),
    ("find-previous", "Browser: Previous match", Some("cmd-shift-g")),
    ("zoom-in", "Browser: Zoom in", Some("cmd-=")),
    ("zoom-out", "Browser: Zoom out", Some("cmd--")),
    ("zoom-reset", "Browser: Actual size", Some("cmd-0")),
    ("show-download", "Browser: Show the latest download in Finder", Some("cmd-alt-l")),
    (
        "dismiss-downloads",
        "Browser: Dismiss downloads (cancelling running ones)",
        Some("cmd-alt-k"),
    ),
    ("open-external", "Browser: Open the page in the default browser", None),
    ("copy-address", "Browser: Copy the page's address", None),
    ("focus-page", "Browser: Give the page the keyboard", None),
];

const SKILL: &str = r#"The app has a browser: web pages open in panes, next to conversations, using the
system's WebKit (one profile per app data folder, shared by every page).

- Open a page: `hal open <url>` (e.g. `hal open http://localhost:3000`). It loads in a pane
  that shows a page already, else in a new pane beside, so the conversation stays in view.
  `--tab` opens it in a new tab instead.
- `hal browser list`: the open pages, numbered; `*` has the keyboard, `+` is on screen.
- `hal browser read [--page <n>]`: a page's title, address and visible text. Without
  `--page`: the page with the keyboard, else one on screen, else the newest.
- `hal browser screenshot [--page <n>] <file.png>`: a picture of the page (what's in its pane).
  Then read the PNG to look at it. (`hal screenshot` captures the window, pages included.)
- `hal browser eval [--page <n>] <js>`: run JavaScript in the page and print the result
  (text as it is, other values as JSON). It runs in the user's browsing profile, so treat
  it like acting as them on that site.

To check a change to a web app: open the dev server's address, then `hal browser read` or
`screenshot` after each change; reload with `hal browser eval --page <n> 'location.reload()'`."#;

#[derive(Default, Clone)]
struct Page {
    /// The host's handle; 0 when on the Start Page, stale after a restart.
    handle: u32,
    /// Where it is now (empty when on the Start Page).
    url: String,
    zoom: f32,
    /// URL to return to on Forward after backing out to the Start Page.
    forward_from_start: Option<String>,
    /// Last URL recorded as a visit in history (avoids double-counting when
    /// title updates arrive after navigation).
    last_recorded: String,
}
persist!(Page { handle, url, zoom, forward_from_start, last_recorded });

/// Address-bar autocomplete state and memoized fuzzy matches for one pane.
#[derive(Default)]
struct Autocomplete {
    /// Whether the dropdown is open (opened by typing or pressing ↓).
    open: bool,
    /// Whether the user has edited the address text since focusing it.
    dirty: bool,
    /// Highlighted row (`None` = submit typed text).
    selected: Option<usize>,
    /// Cached matches for `cache_key`.
    entries: Vec<HistoryEntry>,
    /// `(dirty, query, current_url, history_rev)` that produced `entries`.
    cache_key: Option<(bool, String, String, u64)>,
}

impl Autocomplete {
    fn reset(&mut self) {
        self.open = false;
        self.dirty = false;
        self.selected = None;
    }

    fn urls(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|e| e.url.as_str())
    }
}

/// Per-pane UI state (keyed by layout slot via [`Panes`]), so two browser panes
/// keep independent address/find/dialog/autocomplete bars and workspace
/// switches don't reset an open find bar.
#[derive(Default)]
struct PaneUi {
    /// Reference shown last; switching a pane to a different page resets its
    /// find and dialog state.
    reference: String,
    /// Address input has the keyboard (the user is typing).
    editing: bool,
    /// Latest text in the address input while editing.
    addr_text: String,
    /// Address bar autocomplete state.
    ac: Autocomplete,
    /// The input id and URL last pushed to this pane's address bar.
    addr_synced: Option<(String, String)>,
    /// Address input should get the keyboard once drawn.
    addr_focus: bool,
    /// Open find bar and its query (`None` when closed).
    find_open: Option<String>,
    /// Find bar should get the keyboard once drawn.
    find_focus: bool,
    /// Dialog bar should get the keyboard once drawn.
    dialog_focus: bool,
    /// What's typed in this pane's prompt.
    dialog_text: String,
}

#[derive(Default)]
struct Browser {
    /// Open pages by reference.
    pages: BTreeMap<String, Page>,
    /// Persistent browsing history.
    history: History,
    /// Bumped whenever `history` changes, for autocomplete caching.
    history_rev: u64,
    /// Custom default page URL for new pages (empty = themed Start Page).
    default_page: String,
    /// Selected search engine id (see [`SEARCH_ENGINES`]).
    search_engine: String,
    /// Web links clicked in conversations open in the default browser
    /// (⌘- or ⌥-click: here) instead of here.
    links_external: bool,
    /// What sites may do: start downloads, use the camera or microphone.
    permissions: Permissions,
    /// Whether the Settings → Browser default-page input has been synced.
    settings_synced: bool,
    /// Freshly created start-page references that should focus the address bar
    /// once on their first render (never re-triggered on blur or pane switch).
    auto_focus_refs: BTreeSet<String>,
    /// What each live view shows, as of its last render.
    views: BTreeMap<u64, String>,
    /// The view rendered last, for commands when none of ours has focus.
    last_view: Option<u64>,
    /// Which page each page node shows, as last told to the host.
    shown: BTreeMap<String, u32>,
    /// Views showing the launcher (`about:new`): the reference each became.
    launched: BTreeMap<u64, String>,
    /// Per-pane UI state, keyed by layout slot.
    panes: Panes<PaneUi>,
    /// Pages waiting on a JavaScript dialog, by handle.
    dialogs: BTreeMap<u32, WebviewDialogInfo>,
    /// Our pages' downloads, oldest first (as of the last `changed`).
    downloads: Vec<WebviewDownload>,
    /// Waiting for the user to allow web pages; retried on `plugins-changed`.
    waiting: bool,
    /// Why no page can be opened (web pages declined); retried on
    /// `plugins-changed`, like `waiting`.
    error: Option<String>,
    /// Why one reference's page couldn't be opened: that pane says so, the
    /// others still open theirs. Retried on `plugins-changed` too.
    failed: BTreeMap<String, String>,
    /// Cached keybindings for hints, invalidated on `KeybindingsChanged`.
    keys: Option<Vec<(&'static str, Vec<String>)>>,
    /// What we last put in the catalog.
    /// `None` until the first publish, which must happen even with no pages:
    /// the catalog always has the "New web page" launcher.
    published: Option<Vec<(String, String, bool)>>,
    /// A view of ours has rendered since this instance started. Until then
    /// the pages saved before a restart are kept, even though no view shows
    /// them yet: the layout mounts its views after the first `views-changed`.
    rendered: bool,
}

impl Plugin for Browser {
    fn manifest(&self) -> Manifest {
        let manifest = manifest(ID, "Browser")
            .description("Web pages in panes: docs, dev servers, previews, links from conversations")
            .panel("page", "Web page")
            .viewer("https", "page")
            .viewer("http", "page")
            .viewer("about", "page")
            // Web views aren't drawn in another computer's view (a page's
            // link opens in that computer's own browser instead).
            .not_on_computers("page")
            .settings(SETTINGS, "Browser", "globe")
            .setting("default-page", "Default page", "homepage home new page start page browser")
            .setting("search-engine", "Search engine", "search duckduckgo google kagi perplexity browser")
            .setting("permissions", "Site permissions", "permissions camera microphone downloads allow block site")
            .setting("links", "Open links in", "links open conversation default browser safari chrome external")
            .command("new-page", "New web page", None)
            .capability("web")
            .skill(
                "browser",
                "Use to open a web page in the app's browser pane (docs, a dev server on localhost, a \
                 preview of what you're building) and to read its text, run JavaScript in it or take a \
                 screenshot of it with `hal browser`.",
                SKILL,
            );
        SCOPED_COMMANDS
            .iter()
            // "Finder" is the Mac's word; off it, the system's file manager.
            .fold(manifest, |m, (name, title, default)| {
                m.command(name, &title.replace("Finder", util::file_manager()), *default)
            })
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        // Remote views going (`PhoneViewsChanged`) prune their state.
        hal_sdk::panes::hear_remote_views();
        self.pages = session::load(PAGES_KEY).unwrap_or_default();
        self.history = util::restore(host::kv_get(HISTORY_KEY)).unwrap_or_default();
        self.default_page = host::kv_get(DEFAULT_PAGE_KEY).unwrap_or_default();
        self.search_engine = host::kv_get(SEARCH_ENGINE_KEY)
            .filter(|id| SEARCH_ENGINES.iter().any(|(k, ..)| k == id))
            .unwrap_or_else(|| SEARCH_ENGINES[0].0.to_owned());
        self.links_external = host::kv_get(LINKS_KEY).as_deref() == Some("external");
        self.permissions = Permissions::restore(host::kv_get(PERMISSIONS_KEY));
        host::scope_commands(
            &SCOPED_COMMANDS.iter().map(|(name, ..)| (*name).to_owned()).collect::<Vec<_>>(),
        );
        // What a page does comes to us as its `changed` action, whatever we list.
        interests::subscribe(&[
            // Panes closed (`ViewsChanged`): their pages are closed too.
            Interest::all(Topic::Views),
            // The user answering the "web" question (`PluginsChanged`).
            Interest::all(Topic::Plugins),
            // Rebound keys (`KeybindingsChanged`): the footer hints.
            Interest::all(Topic::Keybindings),
        ]);
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        if view.surface == SETTINGS {
            return self.render_settings(highlighted_setting(view).as_deref());
        }
        self.sync_keys();
        self.panes.learn(view.id);
        self.rendered = true;
        let mut reference = view.reference.clone();
        if reference == NEW {
            // The pane gets a page of its own instead (configured default page,
            // else a fresh start page).
            reference = match self.launched.get(&view.id) {
                Some(target) => target.clone(),
                None => {
                    let target = self.new_page_reference();
                    host::call_plugin(
                        "hal.layouts",
                        "show-instead",
                        &[NEW.to_owned(), target.clone()],
                    );
                    self.launched.insert(view.id, target.clone());
                    target
                }
            };
        }
        self.views.insert(view.id, reference.clone());
        self.last_view = Some(view.id);
        let key = self.panes.key(view.id);
        let has_slot = self.panes.slot(view.id).is_some();
        {
            let pane = self.panes.get_or_default(view.id);
            if pane.reference != reference {
                *pane = PaneUi { reference: reference.clone(), ..PaneUi::default() };
                host::set_input_text(&input_id(FIND, &key), "");
            }
            // Only auto-focus a freshly created blank start page once, and only
            // when no other pane currently holds focus.
            if has_slot && self.auto_focus_refs.remove(&reference) {
                let focused = host::focused_view();
                if focused.is_none() || focused == Some(view.id) {
                    pane.addr_focus = true;
                }
            }
        }
        let on_start = self.is_on_start_page(&reference);
        let handle = if on_start { None } else { self.page(&reference) };
        let info = handle.and_then(host::webview_state);
        let node = page_node(view.id);
        if self.shown.get(&node) != handle.as_ref() {
            match handle {
                Some(h) => self.shown.insert(node.clone(), h),
                None => self.shown.remove(&node),
            };
            host::webview_show(&node, handle);
        }
        self.sync_address(view.id, &key, info.as_ref(), &reference, on_start);
        let dialog = handle.and_then(|h| self.dialogs.get(&h)).cloned();
        let current_url = info
            .as_ref()
            .map(|i| i.url.as_str())
            .filter(|u| !u.is_empty() && !u.starts_with(BLANK))
            .unwrap_or("");
        let (editing, suggestions, ac_selected, find) = {
            let pane = self.panes.get_or_default(view.id);
            if std::mem::take(&mut pane.addr_focus) {
                host::select_input(&input_id(ADDR, &key));
            }
            let find = pane.find_open.clone();
            if find.is_some() && std::mem::take(&mut pane.find_focus) {
                host::focus_input(&input_id(FIND, &key));
            }
            if let Some(dialog) = &dialog
                && std::mem::take(&mut pane.dialog_focus)
            {
                if dialog.kind == "prompt" {
                    let input = input_id(DIALOG, &key);
                    host::set_input_text(&input, &dialog.default_text);
                    pane.dialog_text.clone_from(&dialog.default_text);
                    host::select_input(&input);
                } else {
                    // For Enter and Escape (see `claim_dialog_keys`).
                    host::focus_view_itself(view.id);
                }
            }
            let suggestions = if pane.editing && pane.ac.open {
                let cache_key = (
                    pane.ac.dirty,
                    pane.addr_text.clone(),
                    current_url.to_owned(),
                    self.history_rev,
                );
                if pane.ac.cache_key.as_ref() != Some(&cache_key) {
                    pane.ac.entries = autocomplete_matches(
                        &self.history,
                        pane.ac.dirty,
                        &pane.addr_text,
                        current_url,
                    );
                    pane.ac.cache_key = Some(cache_key);
                }
                if let Some(sel) = pane.ac.selected
                    && sel >= pane.ac.entries.len()
                {
                    pane.ac.selected = None;
                }
                pane.ac.entries.clone()
            } else {
                Vec::new()
            };
            (pane.editing, suggestions, pane.ac.selected, find)
        };
        let nav = NavState {
            back: info.as_ref().is_some_and(|i| i.can_go_back)
                || (!on_start && reference.starts_with(BLANK)),
            forward: info.as_ref().is_some_and(|i| i.can_go_forward)
                || (on_start
                    && self.pages.get(&reference).is_some_and(|p| p.forward_from_start.is_some())),
        };
        let dropdown_width = (view.width - 130.).clamp(260., 620.);
        let now = if on_start || !suggestions.is_empty() { host::now() } else { 0 };
        let hints = self.hints();
        let addr_key_hint = self.keys_of("address");
        div()
            .size_full()
            .flex_col()
            .bg("app-bg")
            .child(toolbar(&ToolbarProps {
                view: view.id,
                key: &key,
                info: info.as_ref(),
                nav,
                on_start,
                editing,
                suggestions: &suggestions,
                ac_selected,
                dropdown_width,
                now,
            }))
            .child(progress(info.as_ref()))
            .when_some(dialog, |d, dialog| d.child(dialog_bar(view.id, &key, &dialog)))
            .when_some(self.downloads_bar(view.id), |d, bar| d.child(bar))
            .when(find.is_some(), |d| d.child(find_bar(view.id, &key)))
            .when_some(info.as_ref().and_then(|i| i.error.clone()), |d, err| {
                d.child(error_bar(view.id, &err))
            })
            .child(if on_start {
                start_page(view.id, &self.history, now, &addr_key_hint)
            } else {
                match (handle, self.error.as_ref().or_else(|| self.failed.get(&reference))) {
                    (Some(_), _) => div().id(node).flex_1().min_h_0().w_full().bg("app-bg"),
                    (None, Some(err)) => ui::empty_state(err).icon("alert").selectable().into_el(),
                    (None, None) if self.waiting => {
                        ui::empty_state("Waiting for you to allow web pages…")
                            .icon("globe")
                            .into_el()
                    }
                    (None, None) => ui::empty_state("No page to show.").icon("globe").into_el(),
                }
            })
            .child(hints)
    }

    /// `link-target`: where a plain click on a web link in a conversation
    /// should open it, "app" or "external" (Settings → Browser).
    fn call(&mut self, method: &str, _args: Vec<String>, _: &Caller) -> Result<String, String> {
        match method {
            "link-target" => Ok(if self.links_external { "external" } else { "app" }.to_owned()),
            _ => Err(format!("Unknown method {method}")),
        }
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        self.handle_event(view, event);
        self.publish();
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ViewsChanged | HostEvent::PhoneViewsChanged => self.close_unshown(),
            HostEvent::PluginsChanged => {
                // Maybe the user answered the "web" question: try again.
                self.waiting = false;
                self.error = None;
                self.failed.clear();
                host::request_render();
            }
            HostEvent::KeybindingsChanged => self.keys = None,
            _ => {}
        }
        self.publish();
    }
}

impl Browser {
    fn handle_event(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        if let Some(view) = view {
            self.panes.learn(view.id);
        }
        match event {
            UiEvent::Action(action) if action == CHANGED => self.changed(),
            UiEvent::Action(action) => self.handle_action(&action),
            UiEvent::Command(name) => {
                if name == "new-page" {
                    self.new_page();
                } else if let Some(id) = view
                    .map(|v| v.id)
                    .filter(|id| self.views.contains_key(id))
                    .or_else(|| self.target_view())
                {
                    self.run(&name, id);
                }
            }
            UiEvent::InputKey((state, key)) => {
                if state.id == SETTINGS_DEFAULT_PAGE_INPUT {
                    if key == "enter" {
                        self.set_default_page(&state.text);
                    }
                    return;
                }
                if let Some(pane_key) = parse_key(&state.id, ADDR) {
                    if let Some(id) =
                        view.map(|v| v.id).or_else(|| self.panes.view_for_key(pane_key))
                    {
                        self.handle_addr_key(id, pane_key, &state.text, &key);
                    }
                } else if let Some(pane_key) = parse_key(&state.id, DIALOG) {
                    if let Some(id) =
                        view.map(|v| v.id).or_else(|| self.panes.view_for_key(pane_key))
                    {
                        match key.as_str() {
                            "enter" => self.answer(id, true, &state.text),
                            "escape" => self.answer(id, false, ""),
                            _ => {}
                        }
                    }
                } else if let Some(pane_key) = parse_key(&state.id, FIND) {
                    if let Some(id) =
                        view.map(|v| v.id).or_else(|| self.panes.view_for_key(pane_key))
                    {
                        match key.as_str() {
                            "enter" => self.run("find-next", id),
                            "shift-enter" => self.run("find-previous", id),
                            "escape" => self.close_find(id),
                            _ => {}
                        }
                    }
                } else if state.id.is_empty() {
                    // Enter / Escape while a JS dialog is active.
                    let id = view.map(|v| v.id).or_else(|| self.target_view());
                    if let Some(id) = id.filter(|id| self.dialog_of(*id).is_some()) {
                        match key.as_str() {
                            "enter" => self.run("dialog-ok", id),
                            "escape" => self.run("dialog-cancel", id),
                            _ => {}
                        }
                    }
                }
            }
            UiEvent::InputChanged(state) => {
                if state.id == SETTINGS_DEFAULT_PAGE_INPUT {
                    self.set_default_page(&state.text);
                    return;
                }
                if let Some(pane_key) = parse_key(&state.id, ADDR) {
                    if let Some(pane) = self.panes.by_key_mut(pane_key)
                        && pane.editing
                        && state.text != pane.addr_text
                    {
                        pane.addr_text = state.text;
                        pane.ac.dirty = true;
                        pane.ac.open = !pane.addr_text.trim().is_empty();
                        pane.ac.selected = None;
                    }
                } else if let Some(pane_key) = parse_key(&state.id, DIALOG) {
                    if let Some(pane) = self.panes.by_key_mut(pane_key) {
                        pane.dialog_text = state.text;
                    }
                } else if let Some(pane_key) = parse_key(&state.id, FIND) {
                    let id = view.map(|v| v.id).or_else(|| self.panes.view_for_key(pane_key));
                    if let Some(pane) = self.panes.by_key_mut(pane_key) {
                        pane.find_open = Some(state.text.clone());
                    }
                    if let Some(handle) = id.and_then(|id| self.handle_of(id)) {
                        host::webview_find(handle, &state.text, true);
                    }
                }
            }
            UiEvent::InputFocus((input, focused)) => {
                if let Some(pane_key) = parse_key(&input, ADDR)
                    && let Some(pane) = self.panes.by_key_mut(pane_key)
                {
                    pane.editing = focused;
                    if focused {
                        pane.ac.reset();
                        pane.addr_text = pane
                            .addr_synced
                            .as_ref()
                            .map(|(_, text)| text.clone())
                            .unwrap_or_default();
                    } else {
                        pane.ac.reset();
                        pane.addr_text.clear();
                        // Restore the displayed URL if the user typed partial text and left.
                        pane.addr_synced = None;
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_action(&mut self, action: &str) {
        if action == "history-clear" {
            if self.history.clear() {
                self.save_history();
            }
            return;
        }
        if action == "settings-clear-default" {
            self.set_default_page("");
            host::set_input_text(SETTINGS_DEFAULT_PAGE_INPUT, "");
            return;
        }
        if let Some(engine) = action.strip_prefix("settings-engine:") {
            if SEARCH_ENGINES.iter().any(|(id, ..)| *id == engine) {
                engine.clone_into(&mut self.search_engine);
                host::kv_set(SEARCH_ENGINE_KEY, Some(engine));
            }
            return;
        }
        if let Some(target) = action.strip_prefix("settings-links:") {
            self.links_external = target == "external";
            host::kv_set(LINKS_KEY, self.links_external.then_some("external"));
            return;
        }
        if let Some(site) = action.strip_prefix("permission-forget:") {
            if self.permissions.forget(site) {
                self.save_permissions();
            }
            return;
        }
        if let Some(url) = action.strip_prefix("history-remove:") {
            if self.history.remove(url) {
                self.save_history();
            }
            return;
        }
        if let Some(rest) = action.strip_prefix("start-open:") {
            if let Some((view_str, url)) = rest.split_once(':')
                && let Ok(view_id) = view_str.parse::<u64>()
                && !url.is_empty()
            {
                self.navigate_pane(view_id, url);
            }
            return;
        }
        if let Some(rest) = action.strip_prefix("ac-pick:") {
            if let Some((view_str, idx_str)) = rest.split_once(':')
                && let (Ok(view_id), Ok(idx)) = (view_str.parse::<u64>(), idx_str.parse::<usize>())
                && let Some(url) = self
                    .panes
                    .get(view_id)
                    .and_then(|p| p.ac.entries.get(idx))
                    .map(|e| e.url.clone())
            {
                self.navigate_pane(view_id, &url);
            }
            return;
        }
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        if let Some(op) = name.strip_prefix("download-") {
            if let Ok(id) = arg.parse::<u32>() {
                self.download_op(op, id);
            }
        } else if let Ok(id) = arg.parse::<u64>() {
            self.run(name, id);
        }
    }

    fn handle_addr_key(&mut self, id: u64, pane_key: &str, text: &str, key: &str) {
        match key {
            "down" => {
                let was_open = self.panes.get(id).is_some_and(|p| p.ac.open);
                if !was_open {
                    let current = self
                        .handle_of(id)
                        .and_then(host::webview_state)
                        .map(|i| i.url)
                        .filter(|u| !u.is_empty() && !u.starts_with(BLANK))
                        .unwrap_or_default();
                    let (dirty, addr_text) = self
                        .panes
                        .get(id)
                        .map(|p| (p.ac.dirty, p.addr_text.clone()))
                        .unwrap_or_default();
                    let entries = autocomplete_matches(&self.history, dirty, &addr_text, &current);
                    if let Some(pane) = self.panes.get_mut(id)
                        && !entries.is_empty()
                    {
                        pane.ac.open = true;
                        pane.ac.entries = entries;
                        pane.ac.cache_key = Some((dirty, addr_text, current, self.history_rev));
                        pane.ac.selected = Some(0);
                    }
                    return;
                }
                if let Some(pane) = self.panes.get_mut(id)
                    && !pane.ac.entries.is_empty()
                {
                    let len = pane.ac.entries.len();
                    pane.ac.selected = match pane.ac.selected {
                        None => Some(0),
                        Some(i) if i + 1 < len => Some(i + 1),
                        Some(_) => None,
                    };
                }
            }
            "up" => {
                if let Some(pane) = self.panes.get_mut(id)
                    && pane.ac.open
                    && !pane.ac.entries.is_empty()
                {
                    let len = pane.ac.entries.len();
                    pane.ac.selected = match pane.ac.selected {
                        None => Some(len - 1),
                        Some(0) => None,
                        Some(i) => Some(i - 1),
                    };
                }
            }
            "tab" => {
                let picked = self.panes.get(id).filter(|p| p.ac.open).and_then(|p| {
                    let idx = p.ac.selected.unwrap_or(0);
                    p.ac.urls().nth(idx).map(str::to_owned)
                });
                if let Some(url) = picked {
                    if let Some(pane) = self.panes.get_mut(id) {
                        pane.addr_text.clone_from(&url);
                        pane.ac.dirty = true;
                        pane.ac.selected = None;
                    }
                    host::set_input_text(&input_id(ADDR, pane_key), &url);
                }
            }
            "enter" => {
                let picked = self.panes.get(id).filter(|p| p.ac.open).and_then(|p| {
                    p.ac.selected.and_then(|i| p.ac.urls().nth(i)).map(str::to_owned)
                });
                if let Some(url) = picked {
                    self.navigate_pane(id, &url);
                } else {
                    self.go(id, text);
                }
            }
            "escape" => {
                if let Some(pane) = self.panes.get_mut(id) {
                    pane.editing = false;
                    pane.ac.reset();
                    pane.addr_text.clear();
                    pane.addr_synced = None;
                }
                // Blur the address input immediately, then hand focus back to the
                // page.
                host::focus_view_itself(id);
                if self.handle_of(id).is_some() {
                    self.run("focus-page", id);
                }
            }
            _ => {}
        }
    }

    /// Do `name` (a key, a command or a toolbar button) in view `id`.
    fn run(&mut self, name: &str, id: u64) {
        let handle = self.handle_of(id);
        let info = handle.and_then(host::webview_state);
        match (name, handle) {
            ("address", _) => {
                let pane = self.panes.get_or_default(id);
                pane.addr_synced = None;
                pane.addr_focus = true;
            }
            ("back", Some(h)) if info.as_ref().is_some_and(|i| i.can_go_back) => {
                host::webview_back(h)
            }
            ("back", Some(h)) => {
                let reference = self.views.get(&id).cloned().unwrap_or_default();
                if reference.starts_with(BLANK) {
                    let current = info
                        .as_ref()
                        .map(|i| i.url.clone())
                        .filter(|u| !u.is_empty() && !u.starts_with(BLANK))
                        .or_else(|| self.pages.get(&reference).map(|p| p.url.clone()))
                        .filter(|u| !u.is_empty() && !u.starts_with(BLANK));
                    self.return_to_start_page(id, &reference, h, current);
                } else {
                    host::run_command("hal.layouts/back");
                }
            }
            ("back", None) => host::run_command("hal.layouts/back"),
            ("forward", Some(h)) if info.as_ref().is_some_and(|i| i.can_go_forward) => {
                host::webview_forward(h)
            }
            ("forward", None) => {
                let forward_url = self
                    .views
                    .get(&id)
                    .and_then(|r| self.pages.get_mut(r))
                    .and_then(|p| p.forward_from_start.take());
                if let Some(url) = forward_url {
                    self.navigate_pane(id, &url);
                } else {
                    host::run_command("hal.layouts/forward");
                }
            }
            ("forward", _) => host::run_command("hal.layouts/forward"),
            ("reload", Some(h)) => host::webview_reload(h),
            ("stop", Some(h)) => host::webview_stop(h),
            ("reload-or-stop", Some(h)) if info.as_ref().is_some_and(|i| i.loading) => {
                host::webview_stop(h)
            }
            ("reload-or-stop", Some(h)) => host::webview_reload(h),
            ("find", Some(_)) => {
                let pane = self.panes.get_or_default(id);
                if pane.find_open.is_none() {
                    pane.find_open = Some(String::new());
                }
                pane.find_focus = true;
            }
            ("find-next" | "find-previous", Some(h)) => {
                let query =
                    self.panes.get(id).and_then(|p| p.find_open.clone()).unwrap_or_default();
                if query.is_empty() {
                    let pane = self.panes.get_or_default(id);
                    if pane.find_open.is_none() {
                        pane.find_open = Some(String::new());
                    }
                    pane.find_focus = true;
                } else {
                    host::webview_find(h, &query, name == "find-next");
                }
            }
            ("close-find", _) => self.close_find(id),
            ("dialog-ok", _) => {
                let text = self.panes.get(id).map(|p| p.dialog_text.clone()).unwrap_or_default();
                self.answer(id, true, &text);
            }
            ("dialog-cancel", _) => self.answer(id, false, ""),
            ("show-download", _) => {
                let latest = self
                    .downloads_of(id)
                    .into_iter()
                    .rev()
                    .find(|d| d.state == "done")
                    .map(|d| d.id);
                if let Some(download) = latest {
                    host::webview_download_reveal(download);
                }
            }
            ("dismiss-downloads", _) => {
                let ids: Vec<u32> = self.downloads_of(id).iter().map(|d| d.id).collect();
                for download in ids {
                    self.download_op("forget", download);
                }
            }
            ("zoom-in" | "zoom-out" | "zoom-reset", Some(h)) => {
                let now = info.as_ref().map_or(1., |i| i.zoom);
                let zoom = match name {
                    "zoom-in" => ZOOMS.iter().copied().find(|z| *z > now + 0.01).unwrap_or(now),
                    "zoom-out" => {
                        ZOOMS.iter().rev().copied().find(|z| *z < now - 0.01).unwrap_or(now)
                    }
                    _ => 1.,
                };
                host::webview_set_zoom(h, zoom);
                if let Some(page) = self.views.get(&id).and_then(|r| self.pages.get_mut(r)) {
                    page.zoom = zoom;
                    session::save(PAGES_KEY, &self.pages);
                }
            }
            ("focus-page", Some(h)) => host::webview_focus(h),
            ("open-external", _) => {
                if let Some(url) =
                    info.map(|i| i.url).filter(|u| !u.is_empty() && !u.starts_with(BLANK))
                {
                    host::open_url(&url);
                }
            }
            ("copy-address", _) => {
                if let Some(url) = info.map(|i| i.url).filter(|u| !u.is_empty()) {
                    host::copy_to_clipboard(&url);
                }
            }
            _ => {}
        }
    }

    /// Close the webview on a pane that started from a Start Page and show the
    /// Start Page again, remembering `forward_url` so Forward returns to it.
    fn return_to_start_page(
        &mut self,
        view_id: u64,
        reference: &str,
        handle: u32,
        forward_url: Option<String>,
    ) {
        let node = page_node(view_id);
        if self.shown.remove(&node).is_some() {
            host::webview_show(&node, None);
        }
        host::webview_close(handle);
        self.dialogs.remove(&handle);
        self.claim_dialog_keys();
        if let Some(page) = self.pages.get_mut(reference) {
            page.handle = 0;
            page.url.clear();
            page.forward_from_start = forward_url;
            page.last_recorded.clear();
            session::save(PAGES_KEY, &self.pages);
        }
        if let Some(pane) = self.panes.get_mut(view_id) {
            pane.addr_synced = None;
            pane.find_open = None;
        }
        host::focus_view_itself(view_id);
    }

    /// Navigate view `id` to `url` (opening a WebView if it was on the Start Page).
    fn navigate_pane(&mut self, id: u64, url: &str) {
        if let Some(pane) = self.panes.get_mut(id) {
            pane.editing = false;
            pane.ac.reset();
            pane.addr_text.clear();
            pane.addr_synced = None;
        }
        // Always move GPUI focus off the address bar so a covered or newly
        // created WebView can take the keyboard cleanly on the next frame.
        host::focus_view_itself(id);
        let Some(reference) = self.views.get(&id).cloned() else {
            return;
        };
        if let Some(handle) = self.handle_of(id) {
            if let Some(page) = self.pages.get_mut(&reference) {
                url.clone_into(&mut page.url);
                page.forward_from_start = None;
                session::save(PAGES_KEY, &self.pages);
            }
            host::webview_navigate(handle, url);
            host::webview_focus(handle);
            return;
        }
        // Transitioning from Start Page → real WebView.
        let zoom = self.pages.get(&reference).map_or(1., |p| if p.zoom > 0. { p.zoom } else { 1. });
        self.pages.insert(
            reference.clone(),
            Page {
                handle: 0,
                url: url.to_owned(),
                zoom,
                forward_from_start: None,
                last_recorded: String::new(),
            },
        );
        self.failed.remove(&reference);
        session::save(PAGES_KEY, &self.pages);
        if let Some(handle) = self.page(&reference) {
            host::webview_focus(handle);
        }
    }

    /// The address bar's Enter: go to what's typed, an address or a search.
    fn go(&mut self, id: u64, typed: &str) {
        let Some(url) = to_url(typed, self.search_prefix()) else { return };
        self.navigate_pane(id, &url);
    }

    /// Answer the dialog view `id`'s page is waiting on; the page gets the
    /// keyboard back.
    fn answer(&mut self, id: u64, ok: bool, text: &str) {
        let Some(handle) = self.handle_of(id) else {
            return;
        };
        let Some(dialog) = self.dialogs.remove(&handle) else {
            return;
        };
        if permissions::is_question(&dialog.kind)
            && self.permissions.remember(&dialog.origin, &dialog.kind, ok)
        {
            self.save_permissions();
        }
        host::webview_answer_dialog(handle, ok, text);
        if let Some(pane) = self.panes.get_mut(id) {
            pane.dialog_text.clear();
        }
        self.claim_dialog_keys();
        host::webview_focus(handle);
    }

    /// A download's button: "reveal", "cancel" or "forget".
    fn download_op(&mut self, op: &str, id: u32) {
        match op {
            "reveal" => host::webview_download_reveal(id),
            "cancel" => host::webview_download_cancel(id),
            "forget" => host::webview_download_forget(id),
            _ => return,
        }
        self.downloads = host::webview_downloads();
    }

    /// The downloads view `view` lists: its page's, and those whose page is
    /// gone.
    fn downloads_of(&self, view: u64) -> Vec<&WebviewDownload> {
        let handle = self.handle_of(view);
        let open: BTreeSet<u32> =
            self.pages.values().filter(|p| p.handle != 0).map(|p| p.handle).collect();
        self.downloads
            .iter()
            .filter(|d| Some(d.page) == handle || !open.contains(&d.page))
            .collect()
    }

    /// The newest of view `view`'s downloads, if it has any.
    fn downloads_bar(&self, view: u64) -> Option<El> {
        let downloads = self.downloads_of(view);
        if downloads.is_empty() {
            return None;
        }
        let hint = [("show-download", "show"), ("dismiss-downloads", "dismiss")]
            .iter()
            .map(|(name, what)| (self.keys_of(name), what))
            .filter(|(k, _)| !k.is_empty())
            .map(|(k, what)| format!("{k} {what}"))
            .collect::<Vec<_>>()
            .join("  ·  ");
        let rows = downloads
            .iter()
            .rev()
            .take(MAX_DOWNLOADS)
            .fold(div().flex_col().gap(4.), |list, d| list.child(download_row(d)));
        Some(
            div()
                .flex_none()
                .flex_col()
                .gap(4.)
                .px(10.)
                .py(6.)
                .border_b(1.)
                .border_color("border")
                .bg("surface")
                .text_sm()
                .child(rows)
                .when(!hint.is_empty(), |d| {
                    d.child(div().text_xs().text_color("text-faint").child(text(hint)))
                }),
        )
    }

    fn dialog_of(&self, view: u64) -> Option<&WebviewDialogInfo> {
        self.handle_of(view).and_then(|h| self.dialogs.get(&h))
    }

    fn close_find(&mut self, id: u64) {
        let key = self.panes.key(id);
        if let Some(pane) = self.panes.get_mut(id) {
            pane.find_open = None;
            pane.find_focus = false;
        }
        host::set_input_text(&input_id(FIND, &key), "");
        if let Some(handle) = self.handle_of(id) {
            host::webview_find(handle, "", true);
            host::webview_focus(handle);
        }
    }

    /// A page's address, title or loading changed, a dialog came or went, or
    /// a download moved on.
    fn changed(&mut self) {
        self.downloads = host::webview_downloads();
        let mut dirty = false;
        let mut history_dirty = false;
        let now = host::now();
        let mut dialogs = BTreeMap::new();
        for page in self.pages.values_mut() {
            if page.handle == 0 {
                continue;
            }
            if let Some(info) = host::webview_state(page.handle) {
                if !info.url.is_empty() && info.url != page.url {
                    page.url.clone_from(&info.url);
                    dirty = true;
                }
                if recordable(&info.url) {
                    let is_new_visit = info.url != page.last_recorded;
                    if self.history.record(&info.url, &info.title, now, is_new_visit) {
                        history_dirty = true;
                    }
                    if is_new_visit {
                        page.last_recorded = info.url;
                        dirty = true;
                    }
                }
            }
            // Questions the user answered before are answered for them (a
            // script may have started several downloads); the first one left
            // is shown.
            while let Some(dialog) = host::webview_dialog(page.handle) {
                let saved = permissions::is_question(&dialog.kind)
                    .then(|| self.permissions.saved(&dialog.origin, &dialog.kind))
                    .flatten();
                match saved {
                    Some(allowed) => host::webview_answer_dialog(page.handle, allowed, ""),
                    None => {
                        dialogs.insert(page.handle, dialog);
                        break;
                    }
                }
            }
        }
        if dirty {
            session::save(PAGES_KEY, &self.pages);
        }
        if history_dirty {
            self.save_history();
        }
        let is_new = |h: &u32, d: &WebviewDialogInfo| {
            self.dialogs.get(h).is_none_or(|old| !same_dialog(old, d))
        };
        let new: BTreeSet<u32> =
            dialogs.iter().filter(|(h, d)| is_new(h, d)).map(|(h, _)| *h).collect();
        if !new.is_empty() || dialogs.len() != self.dialogs.len() {
            // A new dialog gets the keyboard in the views showing its page.
            let target_views: Vec<u64> = self
                .views
                .iter()
                .filter(|(_, reference)| {
                    self.pages.get(*reference).is_some_and(|p| new.contains(&p.handle))
                })
                .map(|(&v, _)| v)
                .collect();
            for view in target_views {
                let pane = self.panes.get_or_default(view);
                pane.dialog_focus = true;
                pane.dialog_text.clear();
            }
            self.dialogs = dialogs;
            self.claim_dialog_keys();
        }
    }

    /// Whether `reference` is currently showing the themed Start Page (no WebView).
    fn is_on_start_page(&self, reference: &str) -> bool {
        match self.pages.get(reference) {
            Some(page) => page.url.is_empty() || page.url.starts_with(BLANK),
            None => reference.starts_with(BLANK),
        }
    }

    /// The page for `reference`: the open one, or a new one (where it was
    /// last, if it was open before a restart).
    fn page(&mut self, reference: &str) -> Option<u32> {
        if let Some(page) = self.pages.get(reference)
            && page.handle != 0
            && host::webview_state(page.handle).is_some()
        {
            return Some(page.handle);
        }
        if self.waiting || self.error.is_some() || self.failed.contains_key(reference) {
            return None;
        }
        let saved = self.pages.get(reference).cloned();
        let url = saved
            .as_ref()
            .map(|p| p.url.clone())
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| start_url(reference));
        if url.is_empty() || url.starts_with(BLANK) {
            return None;
        }
        match host::webview_open(&url, CHANGED) {
            Ok(handle) => {
                let zoom = saved.as_ref().map_or(1., |p| if p.zoom > 0. { p.zoom } else { 1. });
                if (zoom - 1.).abs() > 0.01 {
                    host::webview_set_zoom(handle, zoom);
                }
                let last_recorded =
                    saved.as_ref().map(|p| p.last_recorded.clone()).unwrap_or_default();
                self.pages.insert(
                    reference.to_owned(),
                    Page { handle, url, zoom, forward_from_start: None, last_recorded },
                );
                session::save(PAGES_KEY, &self.pages);
                Some(handle)
            }
            Err(err) => {
                match host::capability("web") {
                    CapabilityState::Waiting | CapabilityState::Unasked => self.waiting = true,
                    // Allowed: something about this page (its URL), not all of them.
                    CapabilityState::Allowed => {
                        self.failed.insert(reference.to_owned(), err);
                    }
                    _ => self.error = Some(err),
                }
                None
            }
        }
    }

    fn handle_of(&self, view: u64) -> Option<u32> {
        self.views.get(&view).and_then(|r| self.pages.get(r)).map(|p| p.handle).filter(|&h| h != 0)
    }

    /// The view a command is for: ours with the keyboard, else the one drawn last.
    fn target_view(&self) -> Option<u64> {
        host::focused_view().filter(|v| self.views.contains_key(v)).or(self.last_view)
    }

    /// Reference for a brand-new page: a unique `about:page#<n>` pre-seeded
    /// with the custom default page URL if configured, else a fresh
    /// `about:blank#<n>` queued for one-time address focus.
    fn new_page_reference(&mut self) -> String {
        let custom = self.default_page.trim();
        if !custom.is_empty()
            && let Some(url) = to_url(custom, self.search_prefix())
            && !url.starts_with(BLANK)
        {
            let reference = self.take_unique_ref(CUSTOM_PAGE);
            self.pages.insert(
                reference.clone(),
                Page {
                    handle: 0,
                    url,
                    zoom: 1.,
                    forward_from_start: None,
                    last_recorded: String::new(),
                },
            );
            session::save(PAGES_KEY, &self.pages);
            return reference;
        }
        let blank = self.take_unique_ref(BLANK);
        self.auto_focus_refs.insert(blank.clone());
        blank
    }

    fn new_page(&mut self) {
        let target = self.new_page_reference();
        host::open(&target, Placement::Beside);
    }

    /// A reference (`<prefix>#<n>`) no page has had yet.
    fn take_unique_ref(&mut self, prefix: &str) -> String {
        let mut n: u64 = session::load(NEXT_KEY).unwrap_or(1);
        while self.pages.contains_key(&format!("{prefix}#{n}")) {
            n += 1;
        }
        session::save(NEXT_KEY, &(n + 1));
        format!("{prefix}#{n}")
    }

    /// Keep the address input showing where the page is, unless the user is
    /// typing in it. Never steals focus on blur or pane switch.
    fn sync_address(
        &mut self,
        view: u64,
        key: &str,
        info: Option<&WebviewInfo>,
        reference: &str,
        on_start: bool,
    ) {
        let pane = self.panes.get_or_default(view);
        if pane.editing && (pane.ac.dirty || pane.addr_synced.is_some()) {
            return;
        }
        let shown = if on_start {
            String::new()
        } else {
            let url = info
                .map(|i| i.url.clone())
                .filter(|u| !u.is_empty())
                .or_else(|| {
                    self.pages.get(reference).map(|p| p.url.clone()).filter(|u| !u.is_empty())
                })
                .unwrap_or_else(|| start_url(reference));
            if url.starts_with(BLANK) { String::new() } else { url }
        };
        let input = input_id(ADDR, key);
        if pane.addr_synced.as_ref().is_none_or(|(id, text)| id != &input || text != &shown) {
            if pane.editing {
                pane.addr_text.clone_from(&shown);
            }
            host::set_input_text(&input, &shown);
            pane.addr_synced = Some((input, shown));
        }
    }

    /// Cache our commands' bound keys once for footer hints.
    fn sync_keys(&mut self) {
        if self.keys.is_some() {
            return;
        }
        let keys: Vec<_> =
            SCOPED_COMMANDS.iter().map(|(name, ..)| (*name, host::keys_for(name))).collect();
        if keys.iter().all(|(_, k)| k.is_empty()) {
            return;
        }
        self.keys = Some(keys);
    }

    /// Claim Enter and Escape on our views only while a page waits on a JS dialog.
    fn claim_dialog_keys(&self) {
        if self.dialogs.is_empty() {
            host::set_view_keys(&[]);
        } else {
            host::set_view_keys(&["enter".to_owned(), "escape".to_owned()]);
        }
    }

    fn keys_of(&self, name: &str) -> String {
        self.keys
            .as_ref()
            .and_then(|keys| keys.iter().find(|(n, _)| *n == name))
            .and_then(|(_, k)| k.first())
            .map(|k| util::pretty_keys(k))
            .unwrap_or_default()
    }

    fn search_prefix(&self) -> &'static str {
        SEARCH_ENGINES
            .iter()
            .find(|(id, ..)| *id == self.search_engine)
            .map_or(SEARCH_ENGINES[0].2, |(.., url)| *url)
    }

    fn set_default_page(&mut self, value: &str) {
        let trimmed = value.trim();
        if self.default_page == trimmed {
            return;
        }
        trimmed.clone_into(&mut self.default_page);
        if trimmed.is_empty() {
            host::kv_set(DEFAULT_PAGE_KEY, None);
        } else {
            host::kv_set(DEFAULT_PAGE_KEY, Some(trimmed));
        }
    }

    fn save_permissions(&self) {
        host::kv_set(PERMISSIONS_KEY, self.permissions.save().as_deref());
    }

    fn save_history(&mut self) {
        self.history_rev = self.history_rev.wrapping_add(1);
        if let Some(raw) = util::save(&self.history) {
            host::kv_set(HISTORY_KEY, Some(&raw));
        }
    }

    /// Settings → Browser.
    fn render_settings(&mut self, hl: Option<&str>) -> El {
        if !self.settings_synced {
            host::set_input_text(SETTINGS_DEFAULT_PAGE_INPUT, &self.default_page);
            self.settings_synced = true;
        }
        let engines = SEARCH_ENGINES.iter().map(|&(id, name, _)| {
            ui::chip(name)
                .selected(self.search_engine == id)
                .on_click(format!("settings-engine:{id}"))
        });
        let history_count = self.history.entries.len();
        let history_label = match history_count {
            0 => "No visited pages saved yet.".to_owned(),
            1 => "1 visited page saved.".to_owned(),
            n => format!("{n} visited pages saved."),
        };
        div()
            .size_full()
            .scroll_y()
            .p(18.)
            .flex_col()
            .gap(10.)
            .child(ui::section_heading_highlighted("Default page", hl == Some("default-page")))
            .child(
                text(
                    "Opened when you create a new browser page. Leave empty to show the themed \
                     start page with recently visited websites.",
                )
                .text_xs()
                .text_color("text-muted"),
            )
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px(10.)
                            .py(8.)
                            .rounded(8.)
                            .bg("surface")
                            .border_1()
                            .border_color("border-strong")
                            .text_sm()
                            .child(
                                text_input(
                                    SETTINGS_DEFAULT_PAGE_INPUT,
                                    "Start page (recently visited), or e.g. https://docs.rs",
                                )
                                .max_lines(1)
                                .intercept(&["enter"]),
                            ),
                    )
                    .when(!self.default_page.is_empty(), |d| {
                        d.child(ghost_button("Use start page").on_click("settings-clear-default"))
                    }),
            )
            .child(div().h(6.))
            .child(ui::section_heading_highlighted("Search engine", hl == Some("search-engine")))
            .child(
                text("Used when you type a search query instead of an address in the URL bar.")
                    .text_xs()
                    .text_color("text-muted"),
            )
            .child(div().flex_row().flex_wrap().gap(6.).children(engines))
            .child(div().h(6.))
            .child(ui::section_heading_highlighted("Open links in", hl == Some("links")))
            .child(
                text(format!(
                    "Where a web link you click in a conversation opens. {} opens it in the \
                     other one.",
                    if hal_sdk::util::mac_keys() {
                        "⌘- or ⌥-click".to_owned()
                    } else {
                        format!(
                            "{} or {}",
                            hal_sdk::util::with_modifiers("cmd", "click"),
                            hal_sdk::util::with_modifiers("alt", "click")
                        )
                    }
                ))
                .text_xs()
                .text_color("text-muted"),
            )
            .child(
                div()
                    .flex_row()
                    .flex_wrap()
                    .gap(6.)
                    .child(
                        ui::chip("Halicarnassus")
                            .selected(!self.links_external)
                            .on_click("settings-links:app"),
                    )
                    .child(
                        ui::chip("Default browser")
                            .selected(self.links_external)
                            .on_click("settings-links:external"),
                    ),
            )
            .child(div().h(6.))
            .child(ui::section_heading_highlighted("Site permissions", hl == Some("permissions")))
            .child(
                text(if self.permissions.is_empty() {
                    "Sites ask before a download they start without a click, and before \
                     using the camera or microphone. Your answers show here."
                } else {
                    "What you've allowed or blocked. Forget a site to be asked again."
                })
                .text_xs()
                .text_color("text-muted"),
            )
            .children(self.permissions.listed().map(|(site, line)| {
                div()
                    .flex_row()
                    .items_center()
                    .gap(10.)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex_col()
                            .child(text(site.to_owned()).text_sm().nowrap().truncate())
                            .child(text(line).text_xs().text_color("text-faint")),
                    )
                    .child(ghost_button("Forget").on_click(format!("permission-forget:{site}")))
            }))
            .child(div().h(6.))
            .child(ui::section_heading("Browsing history"))
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(10.)
                    .child(text(history_label).text_xs().text_color("text-muted"))
                    .when(history_count > 0, |d| {
                        d.child(ghost_button("Clear history").on_click("history-clear"))
                    }),
            )
    }

    /// A faint line of the main keys.
    fn hints(&self) -> El {
        let pairs =
            [("address", "address"), ("back", "back"), ("reload", "reload"), ("find", "find")];
        let line = pairs
            .iter()
            .map(|(name, what)| (self.keys_of(name), what))
            .filter(|(k, _)| !k.is_empty())
            .map(|(k, what)| format!("{k} {what}"))
            .collect::<Vec<_>>()
            .join("  ·  ");
        div()
            .flex_none()
            .px(10.)
            .py(2.)
            .text_xs()
            .text_color("text-faint")
            .border_t(1.)
            .border_color("border")
            .child(text(line))
    }

    /// Close the pages nothing shows any more (here or in another workspace),
    /// and forget views that are gone.
    fn close_unshown(&mut self) {
        let views = hal_sdk::panes::all_views();
        let settings_open = views.iter().any(|v| v.plugin == ID && v.surface == SETTINGS);
        if !settings_open {
            self.settings_synced = false;
        }
        let is_page = |v: &ViewEntry| v.plugin == ID && v.surface != SETTINGS;
        self.panes.sync_views_matching(&views, is_page);
        let on_screen: BTreeSet<&str> = views
            .iter()
            .filter(|v| is_page(v) && !v.slot.is_empty())
            .map(|v| v.slot.as_str())
            .collect();
        for (slot, pane) in self.panes.iter_slots_mut() {
            if pane.editing && !on_screen.contains(slot) {
                pane.editing = false;
                pane.ac.reset();
                pane.addr_text.clear();
                pane.addr_synced = None;
            }
        }
        let ours: BTreeSet<u64> = views.iter().filter(|v| is_page(v)).map(|v| v.id).collect();
        self.views.retain(|id, _| ours.contains(id));
        self.launched.retain(|id, _| ours.contains(id));
        if self.last_view.is_some_and(|v| !ours.contains(&v)) {
            self.last_view = None;
        }
        let gone: Vec<String> = self
            .shown
            .keys()
            .filter(|node| parse_view(node, "page-").is_none_or(|id| !ours.contains(&id)))
            .cloned()
            .collect();
        for node in gone {
            self.shown.remove(&node);
            host::webview_show(&node, None);
        }
        let shown: BTreeSet<String> = views
            .into_iter()
            .filter(is_page)
            .map(|v| v.reference)
            .chain(host::offscreen())
            .collect();
        let before = self.pages.len();
        let rendered = self.rendered;
        self.pages.retain(|reference, page| {
            let live = page.handle != 0 && host::webview_state(page.handle).is_some();
            let keep = shown.contains(reference) || (!rendered && !live);
            if !keep && live {
                host::webview_close(page.handle);
            }
            keep
        });
        if self.pages.len() != before {
            session::save(PAGES_KEY, &self.pages);
        }
    }

    /// Every open page in the catalog (⌘K, a new pane's picker, pane headers), by title.
    fn publish(&mut self) {
        let mut refs: BTreeSet<String> = self.pages.keys().cloned().collect();
        refs.extend(self.views.values().cloned());
        let now: Vec<(String, String, bool)> = refs
            .into_iter()
            .filter(|r| r != NEW)
            .map(|reference| {
                let page = self.pages.get(&reference);
                let info =
                    page.filter(|p| p.handle != 0).and_then(|p| host::webview_state(p.handle));
                let title = info.as_ref().map(|i| i.title.clone()).filter(|t| !t.is_empty());
                let url = info
                    .as_ref()
                    .map(|i| i.url.clone())
                    .or_else(|| page.map(|p| p.url.clone()))
                    .unwrap_or_default();
                let title =
                    title.unwrap_or_else(|| host_of(&url).unwrap_or_else(|| "Start page".into()));
                (reference, title, info.is_some_and(|i| i.loading))
            })
            .collect();
        if self.published.as_ref() == Some(&now) {
            return;
        }
        let launcher = CatalogEntry {
            reference: NEW.into(),
            title: "New web page".into(),
            icon: Some("globe".into()),
            detail: Some("Browser".into()),
            ..Default::default()
        };
        let entries: Vec<CatalogEntry> = std::iter::once(launcher)
            .chain(now.iter().map(|(reference, title, loading)| {
                CatalogEntry {
                    reference: reference.clone(),
                    title: title.clone(),
                    icon: Some("globe".into()),
                    detail: self
                        .pages
                        .get(reference)
                        .map(|p| p.url.clone())
                        .filter(|u| !u.is_empty() && !u.starts_with(BLANK)),
                    status: loading.then(|| EntryStatus {
                        kind: StatusKind::Working,
                        label: "Loading".into(),
                    }),
                    ..Default::default()
                }
            }))
            .collect();
        host::publish_catalog(&entries);
        self.published = Some(now);
    }
}

// ---- Pieces ---------------------------------------------------------------------

fn page_node(view: u64) -> String {
    format!("page-{view}")
}

fn input_id(prefix: &str, key: &str) -> String {
    format!("{prefix}{key}")
}

fn parse_key<'a>(id: &'a str, prefix: &str) -> Option<&'a str> {
    id.strip_prefix(prefix).filter(|rest| !rest.is_empty())
}

fn parse_view(id: &str, prefix: &str) -> Option<u64> {
    id.strip_prefix(prefix)?.parse().ok()
}

/// Fuzzy-match history entries for the address bar dropdown.
/// Used by both `render` and `handle_addr_key("down")` so their lists stay identical.
fn autocomplete_matches(
    history: &History,
    dirty: bool,
    addr_text: &str,
    current_url: &str,
) -> Vec<HistoryEntry> {
    let query = if dirty { addr_text } else { "" };
    history
        .search(query, MAX_SUGGESTIONS + 1)
        .into_iter()
        .filter(|e| dirty || e.url != current_url)
        .take(MAX_SUGGESTIONS)
        .cloned()
        .collect()
}

struct NavState {
    back: bool,
    forward: bool,
}

struct ToolbarProps<'a> {
    view: u64,
    key: &'a str,
    info: Option<&'a WebviewInfo>,
    nav: NavState,
    on_start: bool,
    editing: bool,
    suggestions: &'a [HistoryEntry],
    ac_selected: Option<usize>,
    dropdown_width: f32,
    now: u64,
}

/// Back, forward, reload, address bar with autocomplete, zoom and open-external.
fn toolbar(p: &ToolbarProps<'_>) -> El {
    let view = p.view;
    let loading = p.info.is_some_and(|i| i.loading);
    let zoom = p.info.map_or(1., |i| i.zoom);
    let nav = |name: &str, glyph: &str, enabled: bool, tip: &str| {
        div()
            .flex_row()
            .items_center()
            .justify_center()
            .size(24.)
            .rounded(6.)
            .text_sm()
            .text_color(if enabled { "text-muted" } else { "text-faint" })
            .hover(|s| s.bg("surface-hover").text_color("text"))
            .child(text(glyph.to_owned()))
            .tooltip(tip)
            .on_click(format!("{name}:{view}"))
    };
    let show_dropdown = p.editing && !p.suggestions.is_empty();
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(4.)
        .px(8.)
        .py(4.)
        .border_b(1.)
        .border_color("border")
        .child(nav("back", "‹", p.nav.back, "Back"))
        .child(nav("forward", "›", p.nav.forward, "Forward"))
        .child(
            icon_button(if loading { "x" } else { "refresh" })
                .tooltip(if loading { "Stop" } else { "Reload" })
                .on_click(format!("reload-or-stop:{view}")),
        )
        .child(
            div()
                .flex_1()
                .min_w(0.)
                .relative()
                .flex_row()
                .items_center()
                .gap(6.)
                .px(8.)
                .py(3.)
                .rounded(6.)
                .bg("app-bg")
                .border_1()
                .border_color(if p.editing { "accent" } else { "border" })
                .child(icon("globe").size(12.).flex_none().text_color(if p.editing {
                    "accent"
                } else {
                    "text-faint"
                }))
                .child(
                    div().flex_1().min_w(0.).child(
                        text_input(input_id(ADDR, p.key), "Search or type an address")
                            .max_lines(1)
                            .intercept(&["enter", "escape", "up", "down", "tab"]),
                    ),
                )
                .when(show_dropdown, |d| {
                    d.child(autocomplete_dropdown(
                        view,
                        p.suggestions,
                        p.ac_selected,
                        p.dropdown_width,
                        p.now,
                    ))
                }),
        )
        .when((zoom - 1.).abs() > 0.01, |d| {
            d.child(
                ui::badge(format!("{}%", (zoom * 100.).round()))
                    .tooltip("Actual size")
                    .on_click(format!("zoom-reset:{view}")),
            )
        })
        .when(!p.on_start, |d| {
            d.child(
                icon_button("external-link")
                    .tooltip("Open in the default browser")
                    .on_click(format!("open-external:{view}")),
            )
        })
}

/// Floating fuzzy-match history dropdown anchored below the address bar.
/// Uses `overlay(BelowLeft)` without a click-outside backdrop so clicks inside
/// the address bar keep working while typing; blur (`InputFocus(false)`) and
/// `Escape` close it cleanly.
fn autocomplete_dropdown(
    view: u64,
    suggestions: &[HistoryEntry],
    selected: Option<usize>,
    width: f32,
    now: u64,
) -> El {
    let rows = suggestions.iter().enumerate().map(|(idx, entry)| {
        let display = display_url(&entry.url);
        let label = if entry.title.is_empty() { display.to_owned() } else { entry.title.clone() };
        let detail = if entry.title.is_empty() { String::new() } else { display.to_owned() };
        let age = if entry.last_visited > 0 && now >= entry.last_visited {
            util::ago(entry.last_visited, now)
        } else {
            String::new()
        };
        ui::menu_item(label)
            .icon("globe")
            .detail(detail)
            .hint(age)
            .highlighted(selected == Some(idx))
            .on_click(format!("ac-pick:{view}:{idx}"))
    });
    overlay(OverlayAnchor::BelowLeft)
        .mt(4.)
        .w(width)
        .max_h(320.)
        .scroll_y()
        .flex_col()
        .p(4.)
        .rounded(ui::MENU_RADIUS)
        .bg("surface-raised")
        .border_1()
        .border_color("border-strong")
        .shadow()
        .text_sm()
        .child(ui::menu_heading_with_hint(
            "History",
            format!("↑↓ select  ·  {} open", hal_sdk::util::mac_or("⏎", "enter")),
        ))
        .children(rows)
}

/// Themed Start Page shown for blank pages when no custom default page is set.
fn start_page(view: u64, history: &History, now: u64, addr_key: &str) -> El {
    let recent = history.recent(MAX_START_RECENT);
    if recent.is_empty() {
        let desc = if addr_key.is_empty() {
            "Type an address or search in the bar above. Pages you visit will show up here."
                .to_owned()
        } else {
            format!(
                "Press {addr_key} to type an address or search. Pages you visit will show up here."
            )
        };
        return div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex_col()
            .bg("app-bg")
            .child(ui::empty_state("New page").icon("globe").description(desc));
    }
    let rows = recent.into_iter().map(|entry| {
        let display = display_url(&entry.url);
        let title = if entry.title.is_empty() { display.to_owned() } else { entry.title.clone() };
        let subtitle = if entry.title.is_empty() { String::new() } else { display.to_owned() };
        let age = if entry.last_visited > 0 && now >= entry.last_visited {
            util::ago(entry.last_visited, now)
        } else {
            String::new()
        };
        let url = &entry.url;
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(10.)
            .px(10.)
            .py(8.)
            .rounded(ui::MENU_ITEM_RADIUS)
            .hover(|s| s.bg("surface-hover"))
            .on_click(format!("start-open:{view}:{url}"))
            .child(icon("globe").size(14.).flex_none().text_color("text-faint"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .gap(1.)
                    .child(text(title).text_sm().text_color("text").nowrap().truncate())
                    .when(!subtitle.is_empty(), |d| {
                        d.child(
                            text(subtitle).text_xs().text_color("text-faint").nowrap().truncate(),
                        )
                    }),
            )
            .when(!age.is_empty(), |d| {
                d.child(text(age).text_xs().text_color("text-faint").nowrap().flex_none())
            })
            .child(
                icon_button("x")
                    .tooltip("Remove from history")
                    .on_click(format!("history-remove:{url}")),
            )
    });
    div()
        .id(format!("start-{view}"))
        .flex_1()
        .min_h_0()
        .w_full()
        .scroll_y()
        .bg("app-bg")
        .px(24.)
        .py(28.)
        .flex_col()
        .items_center()
        .child(
            div()
                .w_full()
                .max_w(640.)
                .flex_col()
                .gap(10.)
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px(4.)
                        .child(ui::section_heading("Recently visited"))
                        .child(ghost_button("Clear history").on_click("history-clear")),
                )
                .child(
                    div()
                        .flex_col()
                        .p(4.)
                        .gap(2.)
                        .rounded(10.)
                        .bg("surface")
                        .border_1()
                        .border_color("border")
                        .children(rows),
                ),
        )
}

/// A thin bar while the page loads.
fn progress(info: Option<&WebviewInfo>) -> El {
    let Some(info) = info.filter(|i| i.loading) else {
        return div().flex_none().h(2.);
    };
    div()
        .flex_none()
        .h(2.)
        .w_full()
        .child(div().h(2.).w_frac(info.progress.clamp(0.05, 1.)).bg("accent"))
}

fn find_bar(view: u64, key: &str) -> El {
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
                .child(
                    text_input(input_id(FIND, key), "Find in the page").max_lines(1).intercept(&[
                        "enter",
                        "shift-enter",
                        "escape",
                    ]),
                ),
        )
        .child(ghost_button("Previous").on_click(format!("find-previous:{view}")))
        .child(ghost_button("Next").on_click(format!("find-next:{view}")))
        .child(div().flex_1())
        .child(icon_button("x").tooltip("Close").on_click(format!("close-find:{view}")))
}

/// One download: its name, how far it's got, and what can be done with it.
fn download_row(d: &WebviewDownload) -> El {
    let name = if d.name.is_empty() {
        host_of(&d.url).unwrap_or_else(|| "Download".into())
    } else {
        d.name.clone()
    };
    let (glyph, color, status) = match d.state.as_str() {
        "downloading" if d.total > 0 => {
            ("circle-dashed", "text-muted", format!("{} of {}", size(d.received), size(d.total)))
        }
        "downloading" => ("circle-dashed", "text-muted", size(d.received)),
        "done" => ("circle-check", "success", size(d.received.max(d.total))),
        "failed" => ("circle-x", "danger", d.error.clone().unwrap_or_else(|| "Failed".into())),
        _ => ("circle-x", "text-faint", "Cancelled".to_owned()),
    };
    let running = d.state == "downloading";
    let id = d.id;
    let row = div()
        .flex_row()
        .items_center()
        .gap(8.)
        .child(icon(glyph).size(14.).text_color(color))
        .child(
            div()
                .flex_1()
                .min_w(0.)
                .flex_row()
                .items_center()
                .gap(8.)
                .child(div().min_w(0.).truncate().child(text(name)))
                .child(div().flex_none().text_xs().text_color("text-muted").child(text(status))),
        )
        .when(d.state == "done", |r| {
            r.child(
                ghost_button(format!("Show in {}", util::file_manager()))
                    .on_click(format!("download-reveal:{id}")),
            )
        })
        .when(running, |r| {
            r.child(ghost_button("Cancel").on_click(format!("download-cancel:{id}")))
        })
        .when(!running, |r| {
            r.child(icon_button("x").tooltip("Dismiss").on_click(format!("download-forget:{id}")))
        });
    let fraction =
        if d.total > 0 { (d.received as f32 / d.total as f32).clamp(0.02, 1.) } else { 0.02 };
    div().flex_col().gap(2.).child(row).when(running, |c| {
        c.child(
            div()
                .h(2.)
                .w_full()
                .bg("surface-raised")
                .child(div().h(2.).w_frac(fraction).bg("accent")),
        )
    })
}

/// Bytes, for people: `512 B`, `1.4 MB`.
fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1000.;
    let mut unit = 0;
    while value >= 1000. && unit < UNITS.len() - 1 {
        value /= 1000.;
        unit += 1;
    }
    if value < 10. {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

fn same_dialog(a: &WebviewDialogInfo, b: &WebviewDialogInfo) -> bool {
    (&a.kind, &a.message, &a.default_text, &a.origin)
        == (&b.kind, &b.message, &b.default_text, &b.origin)
}

/// A page's JavaScript dialog: who's asking, the message, a prompt's field,
/// and OK (Enter) and Cancel (Escape).
fn dialog_bar(view: u64, key: &str, dialog: &WebviewDialogInfo) -> El {
    let from = if dialog.origin.is_empty() {
        "The page says".to_owned()
    } else {
        format!("{} says", dialog.origin)
    };
    if permissions::is_question(&dialog.kind) {
        return question_bar(view, dialog);
    }
    let prompt = dialog.kind == "prompt";
    let alert = dialog.kind == "alert";
    let enter = hal_sdk::util::mac_or("⏎", "enter");
    let esc = hal_sdk::util::mac_or("esc", "escape");
    let keys = if alert { format!("{enter} OK") } else { format!("{enter} OK  ·  {esc} Cancel") };
    div()
        .flex_none()
        .flex_col()
        .gap(6.)
        .px(10.)
        .py(8.)
        .border_b(1.)
        .border_color("border")
        .bg("surface")
        .text_sm()
        .child(div().text_xs().text_color("text-muted").child(text(from)))
        .child(div().max_h(160.).scroll_y().child(sel_text(dialog.message.clone())))
        .when(prompt, |d| {
            d.child(
                div()
                    .px(6.)
                    .py(3.)
                    .rounded(5.)
                    .bg("app-bg")
                    .border_1()
                    .border_color("border")
                    .child(
                        text_input(input_id(DIALOG, key), "")
                            .max_lines(1)
                            .intercept(&["enter", "escape"]),
                    ),
            )
        })
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(6.)
                .child(div().flex_1().text_xs().text_color("text-faint").child(text(keys)))
                .when(!alert, |d| {
                    d.child(ghost_button("Cancel").on_click(format!("dialog-cancel:{view}")))
                })
                .child(primary_button("OK").on_click(format!("dialog-ok:{view}"))),
        )
}

/// A site asking the user for something: a download it started without a
/// click (named in the message), the camera or microphone. Allow (Enter) or
/// Don't Allow (Escape); the answer is remembered for the site.
fn question_bar(view: u64, dialog: &WebviewDialogInfo) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(10.)
        .py(8.)
        .border_b(1.)
        .border_color("border")
        .bg("surface")
        .text_sm()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_col()
                .gap(2.)
                .child(text(permissions::question(&dialog.kind, &dialog.origin)))
                .when(!dialog.message.is_empty(), |d| {
                    d.child(
                        text(dialog.message.clone())
                            .text_xs()
                            .text_color("text-muted")
                            .nowrap()
                            .truncate(),
                    )
                }),
        )
        .child(div().flex_none().text_xs().text_color("text-faint").child(text(format!(
            "{} Allow  ·  {} Don't Allow",
            hal_sdk::util::mac_or("⏎", "enter"),
            hal_sdk::util::mac_or("esc", "escape")
        ))))
        .child(ghost_button("Don't Allow").on_click(format!("dialog-cancel:{view}")))
        .child(primary_button("Allow").on_click(format!("dialog-ok:{view}")))
}

fn error_bar(view: u64, error: &str) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(10.)
        .py(6.)
        .border_b(1.)
        .border_color("border")
        .bg("surface")
        .text_sm()
        .child(icon("alert").size(14.).text_color("danger"))
        .child(div().flex_1().min_w(0.).child(sel_text(error.to_owned())))
        .child(button("Try again").on_click(format!("reload:{view}")))
}

/// The address a reference starts at.
fn start_url(reference: &str) -> String {
    reference.to_owned()
}

/// `https://example.com/x` → `example.com`.
fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let host = rest.split(['/', '?', '#']).next()?;
    (!host.is_empty()).then(|| host.to_owned())
}

/// What's typed in the address bar, as an address: as it is with a scheme,
/// `http://` for local hosts, `https://` for anything else that looks like a
/// host, and a search for the rest.
fn to_url(typed: &str, search_prefix: &str) -> Option<String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return None;
    }
    let has_scheme = typed.split_once(':').is_some_and(|(scheme, rest)| {
        matches!(scheme, "http" | "https" | "file" | "about" | "data")
            && (scheme == "about" || scheme == "data" || rest.starts_with("//"))
    });
    if has_scheme {
        return Some(typed.to_owned());
    }
    if typed.contains(char::is_whitespace) {
        return Some(format!("{search_prefix}{}", encode(typed)));
    }
    let host = typed.split(['/', '?', '#']).next().unwrap_or(typed);
    let name = host
        .rsplit_once(':')
        .filter(|(_, port)| port.chars().all(|c| c.is_ascii_digit()))
        .map_or(host, |(h, _)| h);
    let local = name == "localhost"
        || name.ends_with(".localhost")
        || name.ends_with(".local")
        || name.starts_with("127.")
        || name == "0.0.0.0"
        || name.starts_with("192.168.")
        || name.starts_with("10.");
    if local {
        return Some(format!("http://{typed}"));
    }
    if name.contains('.') && !name.starts_with('.') && !name.ends_with('.') {
        return Some(format!("https://{typed}"));
    }
    Some(format!("{search_prefix}{}", encode(typed)))
}

/// Percent-encode for a query string.
fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => {
                write!(out, "%{b:02X}").ok();
            }
        }
    }
    out
}

export_plugin!(Browser);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_text_becomes_an_address_or_a_search() {
        let ddg = SEARCH_ENGINES[0].2;
        assert_eq!(to_url("https://x.dev/a", ddg).as_deref(), Some("https://x.dev/a"));
        assert_eq!(to_url("example.com", ddg).as_deref(), Some("https://example.com"));
        assert_eq!(to_url("localhost:3000/app", ddg).as_deref(), Some("http://localhost:3000/app"));
        assert_eq!(to_url("127.0.0.1:8080", ddg).as_deref(), Some("http://127.0.0.1:8080"));
        assert_eq!(
            to_url("rust iterators", ddg).as_deref(),
            Some("https://duckduckgo.com/?q=rust+iterators")
        );
        assert_eq!(
            to_url("gpui", SEARCH_ENGINES[1].2).as_deref(),
            Some("https://www.google.com/search?q=gpui")
        );
        assert_eq!(to_url("about:blank", ddg).as_deref(), Some("about:blank"));
        assert_eq!(to_url("  ", ddg), None);
    }

    #[test]
    fn sizes() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(999), "999 B");
        assert_eq!(size(1_400_000), "1.4 MB");
        assert_eq!(size(52_000_000), "52 MB");
        assert_eq!(size(3_000_000_000_000_000), "3000 TB");
    }

    #[test]
    fn hosts() {
        assert_eq!(host_of("https://docs.rs/gpui?x").as_deref(), Some("docs.rs"));
        assert_eq!(host_of("about:blank"), None);
    }
}
