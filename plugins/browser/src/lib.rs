//! Browser: web pages in panes, drawn by the system's WebKit.
//!
//! It shows `http:` and `https:` references, so whatever opens one gets a
//! page here: a link clicked in a conversation, `hal open https://…`, ⌘K's
//! "New web page" (an `about:blank#<n>` reference). The page itself is
//! the host's (`webview-open`), a native view the host keeps over this
//! plugin's page node (`webview-show`); this plugin draws the toolbar, the
//! find bar and the keys around it.
//!
//! One page per reference, opened when a view first shows it and closed once
//! nothing shows it, in this workspace or another. A pane's reference is the
//! address it was opened with; where the page has got to since is kept per
//! reference in session state, so a page comes back where it was after a hot
//! reload or a restart (a restart loses the pages themselves: they're opened
//! again).
//!
//! Keys (rebindable in Settings) are claimed for the view with
//! `set-view-keys`, so they work while the page has the keyboard too: the
//! host gives this view the keyboard whenever its page takes it. ⌘[ and ⌘]
//! go back and forward in the page, and in the pane's own history when the
//! page has nowhere to go.
//!
//! A page's JavaScript dialogs (`alert()`, `confirm()`, `prompt()`) show as a
//! bar under the toolbar, since nothing can draw over the page: Enter answers
//! OK, Escape Cancel, and a prompt's field gets the keyboard.
//!
//! Downloads (saved by the host to the Downloads folder) are listed under the
//! toolbar of the page that started them, or every pane's once that page is
//! gone, until dismissed: progress, then Show in Finder.

use std::collections::{BTreeMap, BTreeSet};

use hal_sdk::{
    host::{WebviewDialogInfo, WebviewDownload, WebviewInfo},
    interests::{self, Interest, Topic},
    panes::Panes,
    *,
};

const ID: &str = "hal.browser";
/// Session-state key for the pages: reference → [`Page`].
const PAGES_KEY: &str = "pages";
/// Session-state key for the next blank page's number.
const NEXT_KEY: &str = "next-blank";
/// `webview-open`'s change action, for every page.
const CHANGED: &str = "changed";
/// A pane's address input is `addr:<view id>`, its find input `find:<view id>`.
const ADDR: &str = "addr:";
const FIND: &str = "find:";
/// A pane's dialog input (a prompt's answer) is `dialog:<view id>`.
const DIALOG: &str = "dialog:";
/// Blank pages' references: `about:blank#<n>`.
const BLANK: &str = "about:blank";
/// The launcher in a new pane's picker and ⌘K ("New web page"): a pane asked to
/// show it shows a new blank page instead (the layout keeps no history of it).
const NEW: &str = "about:new";
/// Where typed text that isn't an address goes.
const SEARCH: &str = "https://duckduckgo.com/?q=";
const ZOOMS: [f32; 11] = [0.5, 0.67, 0.75, 0.8, 0.9, 1., 1.1, 1.25, 1.5, 1.75, 2.];

/// Downloads listed in a pane, at most (the newest).
const MAX_DOWNLOADS: usize = 4;

/// The view's keys, as (name, title, defaults).
const KEYS: [(&str, &str, &[&str]); 13] = [
    ("address", "Browser: Edit the address", &["cmd-l"]),
    ("reload", "Browser: Reload", &["cmd-r"]),
    ("stop", "Browser: Stop loading", &["cmd-."]),
    ("back", "Browser: Back", &["cmd-["]),
    ("forward", "Browser: Forward", &["cmd-]"]),
    ("find", "Browser: Find in the page", &["cmd-f"]),
    ("find-next", "Browser: Next match", &["cmd-g"]),
    ("find-previous", "Browser: Previous match", &["cmd-shift-g"]),
    ("zoom-in", "Browser: Zoom in", &["cmd-="]),
    ("zoom-out", "Browser: Zoom out", &["cmd--"]),
    ("zoom-reset", "Browser: Actual size", &["cmd-0"]),
    ("show-download", "Browser: Show the latest download in Finder", &["cmd-alt-l"]),
    ("dismiss-downloads", "Browser: Dismiss downloads (cancelling running ones)", &["cmd-alt-k"]),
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
    /// The host's handle; stale after a restart (`webview-state` says none).
    handle: u32,
    /// Where it is now.
    url: String,
    zoom: f32,
}
persist!(Page { handle, url, zoom });

/// Per-pane UI state (keyed by layout slot via [`Panes`]), so two browser panes
/// keep independent address/find/dialog bars and workspace switches don't reset
/// an open find bar.
#[derive(Default)]
struct PaneUi {
    /// Reference shown last; switching a pane to a different page resets its
    /// find and dialog state.
    reference: String,
    /// Address input has the keyboard (the user is typing).
    editing: bool,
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
    /// What each live view shows, as of its last render.
    views: BTreeMap<u64, String>,
    /// The view rendered last, for commands when none of ours has focus.
    last_view: Option<u64>,
    /// Which page each page node shows, as last told to the host.
    shown: BTreeMap<String, u32>,
    /// Views showing the launcher (`about:new`): the blank page each became.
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
    /// The keys, as bound now (read on the first render).
    keys: Option<Vec<(&'static str, Vec<String>)>>,
    /// What we last put in the catalog.
    /// `None` until the first publish, which must happen even with no pages:
    /// the catalog always has the "Browser" launcher.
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
            .command("new-page", "New web page", None)
            .command("open-external", "Browser: Open the page in the default browser", None)
            .command("copy-address", "Browser: Copy the page's address", None)
            .command("focus-page", "Browser: Give the page the keyboard", None)
            .capability("web")
            .skill(
                "browser",
                "Use to open a web page in the app's browser pane (docs, a dev server on localhost, a \
                 preview of what you're building) and to read its text, run JavaScript in it or take a \
                 screenshot of it with `hal browser`.",
                SKILL,
            );
        KEYS.iter()
            .fold(manifest, |m, (name, title, defaults)| m.key(name, title, defaults))
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        self.pages = session::load(PAGES_KEY).unwrap_or_default();
        // What a page does comes to us as its `changed` action, whatever we list.
        interests::subscribe(&[
            // Panes closed (`ViewsChanged`): their pages are closed too.
            Interest::all(Topic::Views),
            // The user answering the "web" question (`PluginsChanged`).
            Interest::all(Topic::Plugins),
            // Rebound keys (`KeybindingsChanged`): the keys taken and the hints.
            Interest::all(Topic::Keybindings),
        ]);
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        self.sync_keys();
        self.panes.learn(view.id);
        self.rendered = true;
        let mut reference = view.reference.clone();
        if reference == NEW {
            // The pane gets a page of its own instead (asked once per view;
            // a layout that can't swap it leaves that page showing here).
            reference = match self.launched.get(&view.id) {
                Some(blank) => blank.clone(),
                None => {
                    let blank = self.take_blank();
                    host::call_plugin(
                        "hal.layouts",
                        "show-instead",
                        &[NEW.to_owned(), blank.clone()],
                    );
                    self.launched.insert(view.id, blank.clone());
                    blank
                }
            };
        }
        self.views.insert(view.id, reference.clone());
        self.last_view = Some(view.id);
        let key = self.panes.key(view.id);
        {
            let pane = self.panes.get_or_default(view.id);
            if pane.reference != reference {
                *pane = PaneUi { reference: reference.clone(), ..PaneUi::default() };
                host::set_input_text(&input_id(FIND, &key), "");
            }
        }
        let handle = self.page(&reference);
        let info = handle.and_then(host::webview_state);
        let node = page_node(view.id);
        if self.shown.get(&node) != handle.as_ref() {
            match handle {
                Some(h) => self.shown.insert(node.clone(), h),
                None => self.shown.remove(&node),
            };
            host::webview_show(&node, handle);
        }
        self.sync_address(view.id, &key, info.as_ref(), &reference);
        let dialog = handle.and_then(|h| self.dialogs.get(&h)).cloned();
        let find = {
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
                    pane.dialog_text = dialog.default_text.clone();
                    host::select_input(&input);
                } else {
                    // For Enter and Escape (see `claim_keys`).
                    host::focus_view_itself(view.id);
                }
            }
            find
        };
        let hints = self.hints();
        div()
            .size_full()
            .flex_col()
            .child(toolbar(view.id, &key, info.as_ref()))
            .child(progress(info.as_ref()))
            .when_some(dialog, |d, dialog| d.child(dialog_bar(view.id, &key, &dialog)))
            .when_some(self.downloads_bar(view.id), |d, bar| d.child(bar))
            .when(find.is_some(), |d| d.child(find_bar(view.id, &key)))
            .when_some(info.as_ref().and_then(|i| i.error.clone()), |d, err| {
                d.child(error_bar(view.id, &err))
            })
            .child(match (handle, self.error.as_ref().or_else(|| self.failed.get(&reference))) {
                (Some(_), _) => div().id(node).flex_1().min_h_0().w_full().bg("app-bg"),
                (None, Some(err)) => notice(err),
                (None, None) if self.waiting => notice("Waiting for you to allow web pages…"),
                (None, None) => notice("No page to show."),
            })
            .child(hints)
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        self.handle_event(view, event);
        self.publish();
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ViewsChanged => self.close_unshown(),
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
            UiEvent::Action(action) => {
                let (name, arg) = action.split_once(':').unwrap_or((action.as_str(), ""));
                if let Some(op) = name.strip_prefix("download-") {
                    if let Ok(id) = arg.parse::<u32>() {
                        self.download_op(op, id);
                    }
                } else if let Ok(id) = arg.parse::<u64>() {
                    self.run(name, id);
                }
            }
            UiEvent::Command(name) => {
                if name == "new-page" {
                    self.new_page();
                } else if let Some(id) = self.target_view() {
                    self.run(&name, id);
                }
            }
            UiEvent::InputKey((state, key)) => {
                if let Some(pane_key) = parse_key(&state.id, ADDR) {
                    if let Some(id) =
                        view.map(|v| v.id).or_else(|| self.panes.view_for_key(pane_key))
                    {
                        match key.as_str() {
                            "enter" => self.go(id, &state.text),
                            "escape" => {
                                if let Some(pane) = self.panes.get_mut(id) {
                                    pane.addr_synced = None;
                                }
                                self.run("focus-page", id);
                            }
                            _ => {}
                        }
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
                    // One of our keys, while the view (or its page) has the keyboard.
                    let id = view.map(|v| v.id).or_else(|| self.target_view());
                    let dialog = id.filter(|id| self.dialog_of(*id).is_some());
                    match (key.as_str(), dialog) {
                        ("enter", Some(id)) => self.run("dialog-ok", id),
                        ("escape", Some(id)) => self.run("dialog-cancel", id),
                        _ => {
                            if let (Some(name), Some(id)) = (self.key_name(&key), id) {
                                self.run(name, id);
                            }
                        }
                    }
                }
            }
            UiEvent::InputChanged(state) => {
                if let Some(pane_key) = parse_key(&state.id, DIALOG) {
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
                    if !focused {
                        // Show where the page is again.
                        pane.addr_synced = None;
                    }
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
            ("back", _) => host::run_command("hal.layouts/back"),
            ("forward", Some(h)) if info.as_ref().is_some_and(|i| i.can_go_forward) => {
                host::webview_forward(h)
            }
            ("forward", _) => host::run_command("hal.layouts/forward"),
            ("reload", Some(h)) => host::webview_reload(h),
            ("stop", Some(h)) => host::webview_stop(h),
            ("reload-or-stop", Some(h)) if info.as_ref().is_some_and(|i| i.loading) => {
                host::webview_stop(h)
            }
            ("reload-or-stop", Some(h)) => host::webview_reload(h),
            ("find", _) => {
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

    /// The address bar's Enter: go to what's typed, an address or a search.
    fn go(&mut self, id: u64, typed: &str) {
        let Some(url) = to_url(typed) else { return };
        if let Some(handle) = self.handle_of(id) {
            host::webview_navigate(handle, &url);
            host::webview_focus(handle);
        }
        if let Some(pane) = self.panes.get_mut(id) {
            pane.addr_synced = None;
        }
    }

    /// Answer the dialog view `id`'s page is waiting on; the page gets the
    /// keyboard back.
    fn answer(&mut self, id: u64, ok: bool, text: &str) {
        let Some(handle) = self.handle_of(id) else {
            return;
        };
        if self.dialogs.remove(&handle).is_none() {
            return;
        }
        host::webview_answer_dialog(handle, ok, text);
        if let Some(pane) = self.panes.get_mut(id) {
            pane.dialog_text.clear();
        }
        self.claim_keys();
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
        let open: BTreeSet<u32> = self.pages.values().map(|p| p.handle).collect();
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
        let mut dialogs = BTreeMap::new();
        for page in self.pages.values_mut() {
            if let Some(info) = host::webview_state(page.handle)
                && !info.url.is_empty()
                && info.url != page.url
            {
                page.url = info.url;
                dirty = true;
            }
            if let Some(dialog) = host::webview_dialog(page.handle) {
                dialogs.insert(page.handle, dialog);
            }
        }
        if dirty {
            session::save(PAGES_KEY, &self.pages);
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
            self.claim_keys();
        }
    }

    /// The page for `reference`: the open one, or a new one (where it was
    /// last, if it was open before a restart).
    fn page(&mut self, reference: &str) -> Option<u32> {
        if let Some(page) = self.pages.get(reference)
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
        match host::webview_open(&url, CHANGED) {
            Ok(handle) => {
                let zoom = saved.map_or(1., |p| if p.zoom > 0. { p.zoom } else { 1. });
                if (zoom - 1.).abs() > 0.01 {
                    host::webview_set_zoom(handle, zoom);
                }
                self.pages.insert(reference.to_owned(), Page { handle, url, zoom });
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
        self.views.get(&view).and_then(|r| self.pages.get(r)).map(|p| p.handle)
    }

    /// The view a command is for: ours with the keyboard, else the one drawn last.
    fn target_view(&self) -> Option<u64> {
        host::focused_view().filter(|v| self.views.contains_key(v)).or(self.last_view)
    }

    fn new_page(&mut self) {
        let blank = self.take_blank();
        host::open(&blank, Placement::Beside);
    }

    /// A blank page's reference no page has had yet (`about:blank#<n>`).
    fn take_blank(&mut self) -> String {
        let mut n: u64 = session::load(NEXT_KEY).unwrap_or(1);
        while self.pages.contains_key(&format!("{BLANK}#{n}")) {
            n += 1;
        }
        session::save(NEXT_KEY, &(n + 1));
        format!("{BLANK}#{n}")
    }

    /// Keep the address input showing where the page is, unless the user is
    /// typing in it. A blank page's input gets the keyboard.
    fn sync_address(&mut self, view: u64, key: &str, info: Option<&WebviewInfo>, reference: &str) {
        let has_slot = self.panes.slot(view).is_some();
        let pane = self.panes.get_or_default(view);
        if pane.editing {
            return;
        }
        let url = info
            .map(|i| i.url.clone())
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| start_url(reference));
        let shown = if url.starts_with(BLANK) { String::new() } else { url };
        let input = input_id(ADDR, key);
        if pane.addr_synced.as_ref().is_none_or(|(id, text)| id != &input || text != &shown) {
            // Only auto-focus a blank page once its slot is known so returning
            // from another workspace doesn't steal focus on Frame 1.
            if has_slot
                && shown.is_empty()
                && pane.addr_synced.as_ref().is_none_or(|(id, _)| id != &input)
            {
                pane.addr_focus = true;
            }
            host::set_input_text(&input, &shown);
            pane.addr_synced = Some((input, shown));
        }
    }

    /// Read the keys once, and claim them while a view of ours has the keyboard.
    fn sync_keys(&mut self) {
        if self.keys.is_some() {
            return;
        }
        let keys: Vec<_> = KEYS.iter().map(|(name, ..)| (*name, host::keys_for(name))).collect();
        // Before the first render `keys-for` has nothing: try again then.
        if keys.iter().all(|(_, k)| k.is_empty()) {
            return;
        }
        self.keys = Some(keys);
        self.claim_keys();
    }

    /// Claim our keys for our views, and Enter and Escape too while a page
    /// waits on a dialog (they answer it).
    fn claim_keys(&self) {
        let Some(keys) = &self.keys else { return };
        let dialog = (!self.dialogs.is_empty()).then_some(["enter", "escape"].map(String::from));
        host::set_view_keys(
            &keys
                .iter()
                .flat_map(|(_, k)| k.iter().cloned())
                .chain(dialog.into_iter().flatten())
                .collect::<Vec<_>>(),
        );
    }

    fn key_name(&self, key: &str) -> Option<&'static str> {
        self.keys
            .as_ref()?
            .iter()
            .find(|(_, keys)| keys.iter().any(|k| k == key))
            .map(|(name, _)| *name)
    }

    fn keys_of(&self, name: &str) -> String {
        self.keys
            .as_ref()
            .and_then(|keys| keys.iter().find(|(n, _)| *n == name))
            .and_then(|(_, k)| k.first())
            .map(|k| util::pretty_keys(k))
            .unwrap_or_default()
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
        let views = host::views();
        self.panes.sync_views(&views, ID);
        let on_screen: BTreeSet<&str> = views
            .iter()
            .filter(|v| v.plugin == ID && !v.slot.is_empty())
            .map(|v| v.slot.as_str())
            .collect();
        for (slot, pane) in self.panes.iter_slots_mut() {
            if pane.editing && !on_screen.contains(slot) {
                pane.editing = false;
                pane.addr_synced = None;
            }
        }
        let ours: BTreeSet<u64> = views.iter().filter(|v| v.plugin == ID).map(|v| v.id).collect();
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
            .filter(|v| v.plugin == ID)
            .map(|v| v.reference)
            .chain(host::offscreen())
            .collect();
        let before = self.pages.len();
        let rendered = self.rendered;
        self.pages.retain(|reference, page| {
            let live = host::webview_state(page.handle).is_some();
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

    /// Every open page in the catalog (⌘K, a new pane's picker), by title.
    fn publish(&mut self) {
        let now: Vec<(String, String, bool)> = self
            .pages
            .iter()
            .map(|(reference, page)| {
                let info = host::webview_state(page.handle);
                let title = info.as_ref().map(|i| i.title.clone()).filter(|t| !t.is_empty());
                let url = info.as_ref().map(|i| i.url.clone()).unwrap_or_else(|| page.url.clone());
                let title =
                    title.unwrap_or_else(|| host_of(&url).unwrap_or_else(|| "New page".into()));
                (reference.clone(), title, info.is_some_and(|i| i.loading))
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
                        .filter(|u| !u.starts_with(BLANK)),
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

/// Back, forward, reload, the address, zoom and "open in the default browser".
fn toolbar(view: u64, key: &str, info: Option<&WebviewInfo>) -> El {
    let back = info.is_some_and(|i| i.can_go_back);
    let forward = info.is_some_and(|i| i.can_go_forward);
    let loading = info.is_some_and(|i| i.loading);
    let zoom = info.map_or(1., |i| i.zoom);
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
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(4.)
        .px(8.)
        .py(4.)
        .border_b(1.)
        .border_color("border")
        .child(nav("back", "‹", back, "Back"))
        .child(nav("forward", "›", forward, "Forward"))
        .child(
            icon_button(if loading { "x" } else { "refresh" })
                .tooltip(if loading { "Stop" } else { "Reload" })
                .on_click(format!("reload-or-stop:{view}")),
        )
        .child(
            div()
                .flex_1()
                .min_w(0.)
                .flex_row()
                .items_center()
                .gap(6.)
                .px(8.)
                .py(3.)
                .rounded(6.)
                .bg("app-bg")
                .border_1()
                .border_color("border")
                .child(icon("globe").size(12.).text_color("text-faint"))
                .child(
                    div().flex_1().min_w(0.).child(
                        text_input(input_id(ADDR, key), "Search or type an address")
                            .max_lines(1)
                            .intercept(&["enter", "escape"]),
                    ),
                ),
        )
        .when((zoom - 1.).abs() > 0.01, |d| {
            d.child(
                div()
                    .px(6.)
                    .py(1.)
                    .rounded(4.)
                    .text_xs()
                    .text_color("text-muted")
                    .bg("surface-raised")
                    .hover(|s| s.bg("surface-hover"))
                    .child(text(format!("{}%", (zoom * 100.).round())))
                    .tooltip("Actual size")
                    .on_click(format!("zoom-reset:{view}")),
            )
        })
        .child(
            icon_button("panel-right")
                .tooltip("Open in the default browser")
                .on_click(format!("open-external:{view}")),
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
            r.child(ghost_button("Show in Finder").on_click(format!("download-reveal:{id}")))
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
    let prompt = dialog.kind == "prompt";
    let alert = dialog.kind == "alert";
    let keys = if alert { "⏎ OK" } else { "⏎ OK  ·  esc Cancel" };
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

fn notice(message: &str) -> El {
    div()
        .flex_1()
        .flex_col()
        .items_center()
        .pt(32.)
        .px(16.)
        .text_color("text-faint")
        .child(sel_text(message.to_owned()).text_center())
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
fn to_url(typed: &str) -> Option<String> {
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
        return Some(format!("{SEARCH}{}", encode(typed)));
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
    Some(format!("{SEARCH}{}", encode(typed)))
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
            _ => out.push_str(&format!("%{b:02X}")),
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
        assert_eq!(to_url("https://x.dev/a").as_deref(), Some("https://x.dev/a"));
        assert_eq!(to_url("example.com").as_deref(), Some("https://example.com"));
        assert_eq!(to_url("localhost:3000/app").as_deref(), Some("http://localhost:3000/app"));
        assert_eq!(to_url("127.0.0.1:8080").as_deref(), Some("http://127.0.0.1:8080"));
        assert_eq!(
            to_url("rust iterators").as_deref(),
            Some("https://duckduckgo.com/?q=rust+iterators")
        );
        assert_eq!(to_url("gpui").as_deref(), Some("https://duckduckgo.com/?q=gpui"));
        assert_eq!(to_url("about:blank").as_deref(), Some("about:blank"));
        assert_eq!(to_url("  "), None);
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
