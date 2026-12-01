//! `hal.preview`: a file seen full size, over the whole window. Images draw
//! natively; video, audio, PDFs, SVG, HEIC and TIFF play in a WebKit page
//! over the preview (the "web" capability, which built-ins have). Anything
//! else gets its name and buttons to open it in its app or show it in Finder.
//!
//! Other plugins ask for a preview with `host::call_plugin("hal.preview",
//! "show", paths)` (or `show-at` with the index to start at), so the
//! conversation, the composer and anything else share one viewer, and a
//! copy of this plugin can replace it. Claude can too: `hal call preview
//! show <path>…` (see the skill). It opens with `host::open_fullscreen`;
//! Esc, Space or its close button closes it (a click on the picture or
//! around it doesn't, so a misclick can't lose it), ← and → step through
//! the files it was given.
//!
//! The panel is also a viewer for `hal.preview:<path>` references, which
//! keeps it out of pane pickers and lets a pane show one file.

use std::fmt::Write as _;

use hal_sdk::{
    interests::{self, Interest, Topic},
    *,
};

const ID: &str = "hal.preview";
const PANEL: &str = "preview";
/// The node the WebKit page is put over.
const PAGE_NODE: &str = "preview-page";
/// `ui-event::action` when the page changes (loads, fails): draw again.
const PAGE_CHANGED: &str = "page-changed";
/// The timer that hides what the last button did (`DONE_TIMER:<n>`).
const DONE_TIMER: &str = "done";
/// How long that shows.
const DONE_MS: u32 = 1600;

/// The keys the preview takes while it has the keyboard: (name, title, defaults).
const KEYS: [(&str, &str, &[&str]); 6] = [
    ("preview-prev", "Preview: Previous file", &["left"]),
    ("preview-next", "Preview: Next file", &["right"]),
    ("preview-close", "Preview: Close", &["space"]),
    ("preview-open", "Preview: Open in its app", &["o"]),
    ("preview-reveal", "Preview: Show in Finder", &["f"]),
    ("preview-copy-path", "Preview: Copy path", &["c"]),
];

/// GPUI draws these itself.
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp", "ico"];
/// WebKit plays or shows these.
const VIDEO_EXTENSIONS: &[&str] = &["mp4", "m4v", "mov", "webm"];
const AUDIO_EXTENSIONS: &[&str] =
    &["mp3", "m4a", "aac", "wav", "flac", "aiff", "aif", "ogg", "opus"];
const WEB_EXTENSIONS: &[&str] = &["pdf", "svg", "heic", "heif", "tif", "tiff", "avif"];

const SKILL: &str = r#"The app can show the user a file full size, over the whole window: images, video, audio,
PDFs and SVGs. Use it when you've made or found something the user should look at (a
screenshot, a rendered chart, a recording), or when they ask to see one.

- `hal call preview show <path> [<path>…]`: show the first; ← and → step through the rest.
  Relative paths are taken from the folder you run it in.
- `hal call preview show-at <n> <path>…`: start at the n-th (from 0).
- `hal call preview close`: close it.

The user closes it with Esc, Space or its close button. Images you `Read` and images the
user attaches already open this way when clicked in the conversation."#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Image,
    Video,
    Audio,
    /// A PDF, SVG, HEIC…: shown by WebKit.
    Document,
    /// Nothing here can show it.
    Other,
}

impl Kind {
    fn of(path: &str) -> Self {
        if hal_sdk::is_remote(path) {
            return Kind::Image;
        }
        let ext = extension(path);
        let is = |list: &[&str]| list.contains(&ext.as_str());
        if is(IMAGE_EXTENSIONS) {
            Kind::Image
        } else if is(VIDEO_EXTENSIONS) {
            Kind::Video
        } else if is(AUDIO_EXTENSIONS) {
            Kind::Audio
        } else if is(WEB_EXTENSIONS) {
            Kind::Document
        } else {
            Kind::Other
        }
    }

    /// Shown in a WebKit page.
    fn in_page(self) -> bool {
        matches!(self, Kind::Video | Kind::Audio | Kind::Document)
    }

    fn icon(self) -> &'static str {
        match self {
            Kind::Image => "palette",
            Kind::Video | Kind::Audio => "circle-half",
            Kind::Document | Kind::Other => "file",
        }
    }
}

#[derive(Default)]
struct Preview {
    /// The files being previewed, as absolute paths.
    items: Vec<String>,
    /// Which one shows.
    index: usize,
    /// The WebKit page showing the current file, if it's one WebKit shows:
    /// (path, handle).
    page: Option<(String, u32)>,
    /// Why the page couldn't open (no "web" capability…).
    page_error: Option<String>,
    /// The page put over `PAGE_NODE`, as last told to the host.
    shown: Option<u32>,
    /// The view last given the keyboard: once per opening.
    focused: Option<u64>,
    /// `views()` has listed the preview open since it was last closed. Only
    /// then does its going away close the page: the views-changed of the
    /// frame before it opened can arrive after it opened the page.
    seen_open: bool,
    /// The keys bound to `KEYS` now, once asked.
    keys: Option<Vec<(&'static str, Vec<String>)>>,
    /// What the last button or key did ("Path copied"), shown beside the
    /// buttons for a moment, and its number: the timer that hides it hides
    /// only that one. (The app's toasts are hidden while a window is open.)
    done: Option<(String, u64)>,
    done_count: u64,
}

// The page is kept over a reload (so it can be closed or reused); the host
// forgets where it was shown, so `shown` starts empty.
persist!(Preview { items, index, page, seen_open });

impl Plugin for Preview {
    fn manifest(&self) -> Manifest {
        let manifest = manifest(ID, "Preview")
            .description("Images, video, audio and PDFs full size, over the whole window")
            .panel(PANEL, "Preview")
            .viewer(ID, PANEL)
            .capability("web")
            .skill(
                "preview",
                "Use to show the user an image, video, audio file or PDF full size in the app \
                 (`hal call preview show <path>`), e.g. a screenshot or chart you made.",
                SKILL,
            );
        KEYS.iter()
            .fold(manifest, |m, (name, title, defaults)| m.key(name, title, defaults))
            .build()
    }

    fn init(&mut self, previous: Option<String>) {
        if let Some(saved) = util::restore::<Preview>(previous) {
            *self = saved;
        }
        // Closing it (`views`) stops a playing page; the hints show the
        // keys (`keybindings`). Everything else it draws is its own.
        interests::subscribe(&[Interest::all(Topic::Views), Interest::all(Topic::Keybindings)]);
    }

    fn save_state(&self) -> Option<String> {
        if self.items.iter().any(|p| hal_sdk::is_remote(p)) {
            let current = self.items.get(self.index).map(String::as_str);
            // If the shown image itself is remote, save an empty preview so
            // reload doesn't jump to an unrelated local file.
            if current.is_some_and(hal_sdk::is_remote) {
                let clean = Preview {
                    page: self.page.clone(),
                    seen_open: self.seen_open,
                    ..Preview::default()
                };
                return util::save(&clean);
            }
            let local_items: Vec<String> =
                self.items.iter().filter(|p| !hal_sdk::is_remote(p)).cloned().collect();
            let index = current.and_then(|c| local_items.iter().position(|p| p == c)).unwrap_or(0);
            let clean = Preview {
                items: local_items,
                index,
                page: self.page.clone(),
                seen_open: self.seen_open,
                ..Preview::default()
            };
            return util::save(&clean);
        }
        util::save(self)
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        self.sync_keys();
        // A pane showing `hal.preview:<path>`: just that file.
        if let Some(path) = view.reference.strip_prefix(&format!("{ID}:")) {
            return in_pane(path);
        }
        if self.focused != Some(view.id) {
            self.focused = Some(view.id);
            host::focus_view_itself(view.id);
        }
        let Some(path) = self.items.get(self.index).cloned() else {
            self.close_page();
            subscribe_for(None);
            return backdrop().child(
                div()
                    .flex_1()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .text_color(rgba(0xffffffaa))
                    .child(text("Nothing to preview")),
            );
        };
        subscribe_for(remote_image_thread(&path).as_deref());
        let kind = Kind::of(&path);
        if kind.in_page() {
            self.open_page(&path);
        } else {
            self.close_page();
        }
        let stage = match kind {
            Kind::Image => scoped_image(&path).size_full(),
            _ if kind.in_page() => match (&self.page, &self.page_error) {
                (Some(_), _) => {
                    // Not the whole stage for audio: its controls are a bar.
                    let page =
                        div().id(PAGE_NODE).rounded(8.).overflow_hidden().bg(rgba(0x000000ff));
                    if kind == Kind::Audio {
                        page.w(480.).max_w(480.).h(64.)
                    } else {
                        page.size_full()
                    }
                }
                (None, error) => no_preview(&path, error.as_deref()),
            },
            _ => no_preview(&path, None),
        };
        let total = self.items.len();
        backdrop()
            .child(self.top_bar(&path))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .px(if total > 1 { 72. } else { 24. })
                    .py(8.)
                    .child(stage)
                    .when(total > 1, |d| {
                        d.child(side_button("prev", "←", "left", self.index > 0))
                            .child(side_button("next", "→", "right", self.index + 1 < total))
                    }),
            )
            .when(total > 1, |d| d.child(self.strip()))
            .child(self.hints())
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Action(action) => {
                let (name, arg) = action.split_once(':').unwrap_or((&action, ""));
                match name {
                    "go" => {
                        if let Ok(ix) = arg.parse::<usize>() {
                            self.go(ix);
                        }
                    }
                    PAGE_CHANGED => host::request_render(),
                    // From a pane showing one file (`in_pane`).
                    "show-one" if !arg.is_empty() => self.show(vec![arg.to_owned()], 0),
                    name => self.run(name),
                }
            }
            UiEvent::Timer(token) => {
                let n = token
                    .strip_prefix(&format!("{DONE_TIMER}:"))
                    .and_then(|n| n.parse::<u64>().ok());
                if n.is_some() && self.done.as_ref().map(|(_, k)| *k) == n {
                    self.done = None;
                    host::request_render();
                }
            }
            UiEvent::InputKey((input, key)) if input.id.is_empty() => {
                let name = KEYS
                    .iter()
                    .map(|(name, ..)| *name)
                    .find(|name| self.keys_of(name).contains(&key));
                if let Some(name) = name {
                    self.run(name.trim_start_matches("preview-"));
                }
            }
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            // Closed (Esc, another window opened over it): the page goes,
            // so a video doesn't play on unseen.
            HostEvent::ViewsChanged => {
                if is_open() {
                    self.seen_open = true;
                } else if std::mem::take(&mut self.seen_open) {
                    self.focused = None;
                    self.close_page();
                    subscribe_for(None);
                }
            }
            HostEvent::KeybindingsChanged => {
                self.keys = None;
                host::request_render();
            }
            _ => {}
        }
    }

    fn call(&mut self, method: &str, args: Vec<String>, caller: &Caller) -> Result<String, String> {
        let (index, paths) = match method {
            "preview-link" => {
                let [path] = args.as_slice() else { return Err("Expected one local path.".into()) };
                if Kind::of(path) == Kind::Other {
                    return Ok("unsupported".into());
                }
                self.show(args, 0);
                return Ok("shown".into());
            }
            "show" => (0, args.as_slice()),
            "show-at" => {
                let (first, rest) = args.split_first().ok_or("Usage: show-at <n> <path>…")?;
                let n = first
                    .parse::<usize>()
                    .map_err(|_| format!("\"{first}\" isn't an index (0, 1, …)."))?;
                (n, rest)
            }
            "close" => {
                if !is_open() {
                    return Ok("The preview isn't open.".into());
                }
                host::close_modal();
                return Ok("Closed.".into());
            }
            _ => {
                return Err(format!(
                    "The preview has no method \"{method}\". Try show, show-at or close."
                ));
            }
        };
        let paths: Vec<String> = paths
            .iter()
            .filter(|p| !p.trim().is_empty())
            .map(|p| absolute(p.trim(), &caller.cwd))
            .collect();
        if paths.is_empty() {
            return Err("Name the files to show: show <path> [<path>…].".into());
        }
        let shown = paths
            .get(index.min(paths.len() - 1))
            .map(|p| file_name(p).to_owned())
            .unwrap_or_default();
        let count = paths.len();
        self.show(paths, index);
        Ok(if count > 1 {
            format!("Showing {shown} ({count} files).")
        } else {
            format!("Showing {shown}.")
        })
    }
}

impl Preview {
    fn show(&mut self, items: Vec<String>, index: usize) {
        self.index = index.min(items.len().saturating_sub(1));
        self.items = items;
        self.focused = None;
        host::open_fullscreen(&format!("{ID}/{PANEL}"), "{}");
        host::request_render();
    }

    fn go(&mut self, index: usize) {
        if index < self.items.len() && index != self.index {
            self.index = index;
            host::request_render();
        }
    }

    /// A key's or a button's action, by name without the `preview-` prefix.
    fn run(&mut self, name: &str) {
        let path = self.items.get(self.index).cloned();
        match (name, path) {
            ("close", _) => host::close_modal(),
            ("prev", _) => self.go(self.index.saturating_sub(1)),
            ("next", _) => self.go(self.index + 1),
            ("open", Some(path)) if !hal_sdk::is_remote(&path) => {
                host::open_url(&file_url(&path));
                self.say("Opened in its app");
            }
            ("reveal", Some(path)) if !hal_sdk::is_remote(&path) => {
                host::open_url(&file_url(parent(&path)));
                self.say("Shown in Finder");
            }
            ("copy-path", Some(path)) if !hal_sdk::is_remote(&path) => {
                host::copy_to_clipboard(&path);
                self.say("Path copied");
            }
            _ => {}
        }
    }

    /// Confirm what just happened, beside the buttons, for `DONE_MS`.
    fn say(&mut self, what: &str) {
        self.done_count += 1;
        self.done = Some((what.to_owned(), self.done_count));
        host::set_timer(DONE_MS, &format!("{DONE_TIMER}:{}", self.done_count));
        host::request_render();
    }

    /// Show `path` in the page. Each file gets a page of its own: WebKit lets
    /// a page read the folder of the first file it loaded, so navigating to
    /// one elsewhere loads nothing.
    fn open_page(&mut self, path: &str) {
        let current =
            self.page.as_ref().is_some_and(|(p, h)| p == path && host::webview_state(*h).is_some());
        if !current {
            self.close_page();
            match host::webview_open(&file_url(path), PAGE_CHANGED) {
                Ok(handle) => {
                    self.page = Some((path.to_owned(), handle));
                    self.page_error = None;
                }
                Err(err) => {
                    self.page = None;
                    self.page_error = Some(err);
                }
            }
        }
        let handle = self.page.as_ref().map(|(_, h)| *h);
        if self.shown != handle {
            self.shown = handle;
            host::webview_show(PAGE_NODE, handle);
        }
    }

    fn close_page(&mut self) {
        if self.shown.take().is_some() {
            host::webview_show(PAGE_NODE, None);
        }
        if let Some((_, handle)) = self.page.take() {
            host::webview_close(handle);
        }
        self.page_error = None;
    }

    fn top_bar(&self, path: &str) -> El {
        let total = self.items.len();
        let remote = hal_sdk::is_remote(path);
        let title = if remote { "Image".to_owned() } else { file_name(path).to_owned() };
        let subtitle = if remote {
            hal_sdk::remote::server_of(path)
                .map_or_else(|| "On another computer".to_owned(), |s| format!("On {}", s.name))
        } else {
            parent(path).to_owned()
        };
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(12.)
            .h(52.)
            // Clear of the window's traffic lights.
            .pl(84.)
            .pr(12.)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .items_center()
                    .child(
                        div()
                            .flex_row()
                            .gap(8.)
                            .items_baseline()
                            .min_w_0()
                            .child(text(title).text_color(rgba(0xffffffff)).semibold().truncate())
                            .when(total > 1, |d| {
                                d.child(
                                    text(format!("{} of {total}", self.index + 1))
                                        .text_color(rgba(0xffffff88))
                                        .text_xs()
                                        .nowrap(),
                                )
                            }),
                    )
                    .child(text(subtitle).text_color(rgba(0xffffff77)).text_xs().truncate()),
            )
            .child(
                div()
                    .relative()
                    .flex_row()
                    .gap(4.)
                    // Beside the buttons, out of the flow so the name stays put.
                    .when_some(self.done.as_ref(), |d, (what, _)| {
                        d.child(
                            div()
                                .absolute()
                                .right(140.)
                                .top(2.)
                                .flex_row()
                                .items_center()
                                .gap(6.)
                                .h(26.)
                                .px(10.)
                                .rounded_full()
                                .bg(rgba(0xffffff1f))
                                .text_color(rgba(0xffffffee))
                                .text_xs()
                                .nowrap()
                                .child(icon("check").size(12.))
                                .child(text(what.clone())),
                        )
                    })
                    .when(!remote, |d| {
                        d.child(bar_button(
                            "copy",
                            "copy-path",
                            &self.tip("Copy path", "preview-copy-path"),
                        ))
                        .child(bar_button(
                            "folder-open",
                            "reveal",
                            &self.tip("Show in Finder", "preview-reveal"),
                        ))
                        .child(bar_button(
                            "arrow-up",
                            "open",
                            &self.tip("Open in its app", "preview-open"),
                        ))
                    })
                    .child(bar_button("x", "close", "Close (Esc)")),
            )
    }

    /// The files, small, when there's more than one.
    fn strip(&self) -> El {
        div().flex_none().flex_row().justify_center().px(24.).pb(8.).child(
            div().flex_row().gap(6.).max_w(960.).scroll_x().py(4.).children(
                self.items.iter().enumerate().map(|(ix, path)| {
                    let current = ix == self.index;
                    let kind = Kind::of(path);
                    let thumb = div()
                        .id(format!("thumb-{ix}"))
                        .flex_none()
                        .size(52.)
                        .rounded(6.)
                        .overflow_hidden()
                        .border(2.)
                        .border_color(if current { rgba(0xffffffee) } else { rgba(0xffffff00) })
                        .bg(rgba(0xffffff14))
                        .opacity(if current { 1. } else { 0.6 })
                        .hover(|s| s.opacity(1.))
                        .tooltip(if hal_sdk::is_remote(path) { "Image" } else { file_name(path) })
                        .on_click(format!("go:{ix}"));
                    if kind == Kind::Image {
                        thumb.child(thumbnail(path).size_full().object_cover())
                    } else {
                        thumb
                            .flex_row()
                            .items_center()
                            .justify_center()
                            .text_color(rgba(0xffffffcc))
                            .child(icon(kind.icon()).size(18.))
                    }
                }),
            ),
        )
    }

    /// The keys, faint, along the bottom.
    fn hints(&self) -> El {
        let key = |name: &str| {
            self.keys_of(name).first().map(|k| util::pretty_keys(k)).unwrap_or_default()
        };
        let remote = self.items.get(self.index).is_some_and(|p| hal_sdk::is_remote(p));
        let mut parts = Vec::new();
        if self.items.len() > 1 {
            parts.push(format!("{} {} step", key("preview-prev"), key("preview-next")));
        }
        parts.push(format!("{} or Esc close", key("preview-close")));
        if !remote {
            parts.push(format!("{} open", key("preview-open")));
            parts.push(format!("{} Finder", key("preview-reveal")));
            parts.push(format!("{} copy path", key("preview-copy-path")));
        }
        div()
            .flex_none()
            .flex_row()
            .justify_center()
            .pb(12.)
            .child(text(parts.join("  ·  ")).text_xs().text_color(rgba(0xffffff66)))
    }

    fn tip(&self, title: &str, key: &str) -> String {
        match self.keys_of(key).first() {
            Some(k) => format!("{title} ({})", util::pretty_keys(k)),
            None => title.to_owned(),
        }
    }

    fn keys_of(&self, name: &str) -> &[String] {
        self.keys
            .as_ref()
            .and_then(|keys| keys.iter().find(|(n, _)| *n == name))
            .map_or(&[], |(_, k)| k.as_slice())
    }

    fn sync_keys(&mut self) {
        if self.keys.is_none() {
            let keys: Vec<_> =
                KEYS.iter().map(|(name, ..)| (*name, host::keys_for(name))).collect();
            host::set_view_keys(
                &keys.iter().flat_map(|(_, k)| k.iter().cloned()).collect::<Vec<_>>(),
            );
            self.keys = Some(keys);
        }
    }
}

/// The preview is up, as of the last frame (and not another plugin's window).
fn is_open() -> bool {
    host::views().iter().any(|v| v.plugin == ID && v.surface == PANEL && v.slot == "modal")
}

/// The preview's ground: nearly black whatever the theme, since pictures
/// read best on it (and over the host's dimming it's darker still).
fn backdrop() -> El {
    div().size_full().flex_col().bg(rgba(0x0c0c0ef0))
}

/// One file in a pane (`hal.preview:<path>`): images here, the rest full size.
fn in_pane(path: &str) -> El {
    let body = if Kind::of(path) == Kind::Image {
        scoped_image(path).size_full()
    } else {
        div()
            .flex_col()
            .items_center()
            .gap(12.)
            .text_color(rgba(0xffffffcc))
            .child(text(file_name(path)))
            .child(button("Preview").on_click(format!("show-one:{path}")))
    };
    backdrop().child(
        div().flex_1().min_h_0().p(16.).flex_row().items_center().justify_center().child(body),
    )
}

/// What shows for a file nothing here can show, or a page that wouldn't open.
fn no_preview(path: &str, error: Option<&str>) -> El {
    let ext = extension(path);
    let what = if ext.is_empty() { "this file".to_owned() } else { format!(".{ext} files") };
    div()
        .flex_col()
        .items_center()
        .gap(12.)
        .p(32.)
        .rounded(12.)
        .bg(rgba(0xffffff0d))
        .child(icon(Kind::of(path).icon()).size(32.).text_color(rgba(0xffffff99)))
        .child(text(file_name(path)).text_color(rgba(0xffffffee)).semibold())
        .child(
            text(error.map_or_else(
                || format!("There's no preview for {what}."),
                |e| format!("Can't show it here: {e}"),
            ))
            .text_sm()
            .text_color(rgba(0xffffff99)),
        )
        .child(
            div()
                .flex_row()
                .gap(8.)
                .child(button("Open in its app").on_click("open"))
                .child(button("Show in Finder").on_click("reveal")),
        )
}

/// A button in the top bar.
fn bar_button(icon_name: &str, action: &str, tooltip: &str) -> El {
    div()
        .flex_row()
        .items_center()
        .justify_center()
        .size(30.)
        .rounded(6.)
        .text_color(rgba(0xffffffbb))
        .hover(|s| s.bg(rgba(0xffffff1f)).text_color(rgba(0xffffffff)))
        .tooltip(tooltip)
        .on_click(action)
        .child(icon(icon_name).size(15.))
}

/// ← or → at the stage's side; faded when there's nothing that way.
fn side_button(action: &str, glyph: &str, side: &str, enabled: bool) -> El {
    let column = div().absolute().top(0.).bottom(0.).flex_col().justify_center();
    let column = if side == "left" { column.left(16.) } else { column.right(16.) };
    column.child(
        div()
            .flex_row()
            .items_center()
            .justify_center()
            .size(40.)
            .rounded_full()
            .bg(rgba(0xffffff14))
            .text_color(rgba(0xffffffcc))
            .text_lg()
            .opacity(if enabled { 1. } else { 0.3 })
            .when(enabled, |d| d.hover(|s| s.bg(rgba(0xffffff2e))).on_click(action))
            .child(text(glyph)),
    )
}

/// Views and keybindings, plus the items of the remote thread whose picture is
/// shown.
fn subscribe_for(remote_thread: Option<&str>) {
    let mut list = vec![Interest::all(Topic::Views), Interest::all(Topic::Keybindings)];
    if let Some(thread) = remote_thread {
        list.push(Interest::threads(Topic::ThreadItems, [thread]));
    }
    interests::subscribe(&list);
}

/// Extract the qualified remote thread id (`remote:<server>:<thread>`) from a
/// remote picture handle (`remote:<server>:image/<thread>/<ref>`).
fn remote_image_thread(handle: &str) -> Option<String> {
    let rest = handle.strip_prefix(hal_sdk::remote::PREFIX)?;
    let (server, inner) = rest.split_once(':')?;
    let (thread, _) = inner.strip_prefix("image/")?.split_once('/')?;
    (!server.is_empty() && !thread.is_empty()).then(|| format!("remote:{server}:{thread}"))
}

/// `path` as an absolute path: relative ones are taken from `cwd`.
/// Remote picture handles stay untouched.
fn absolute(path: &str, cwd: &str) -> String {
    if hal_sdk::is_remote(path) || path.starts_with('/') || cwd.is_empty() {
        path.to_owned()
    } else {
        format!("{}/{}", cwd.trim_end_matches('/'), path.trim_start_matches("./"))
    }
}

fn file_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

fn parent(path: &str) -> &str {
    match path.trim_end_matches('/').rsplit_once('/') {
        Some(("", _)) => "/",
        Some((parent, _)) => parent,
        None => "",
    }
}

fn extension(path: &str) -> String {
    file_name(path).rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()).unwrap_or_default()
}

/// A `file://` URL for an absolute path, with everything but unreserved
/// characters and `/` percent-encoded.
fn file_url(path: &str) -> String {
    let mut url = String::from("file://");
    for &byte in path.as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            url.push(char::from(byte));
        } else {
            let _ = write!(url, "%{byte:02X}");
        }
    }
    url
}

export_plugin!(Preview);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_by_extension() {
        assert_eq!(Kind::of("/a/b.PNG"), Kind::Image);
        assert_eq!(Kind::of("/a/clip.mov"), Kind::Video);
        assert_eq!(Kind::of("/a/x.m4a"), Kind::Audio);
        assert_eq!(Kind::of("/a/doc.pdf"), Kind::Document);
        assert_eq!(Kind::of("/a/notes"), Kind::Other);
        assert_eq!(Kind::of("/a.dir/notes"), Kind::Other);
    }

    #[test]
    fn urls_are_encoded() {
        assert_eq!(file_url("/tmp/a b/ü#1.mp4"), "file:///tmp/a%20b/%C3%BC%231.mp4");
    }

    #[test]
    fn paths() {
        assert_eq!(absolute("shot.png", "/w"), "/w/shot.png");
        assert_eq!(absolute("./shot.png", "/w/"), "/w/shot.png");
        assert_eq!(absolute("/abs.png", "/w"), "/abs.png");
        assert_eq!(parent("/a.png"), "/");
        assert_eq!(parent("/x/y/a.png"), "/x/y");
        assert_eq!(file_name("/x/y/a.png"), "a.png");
    }

    #[test]
    fn remote_image_handles_classify_as_images_and_stay_untouched() {
        let handle = "remote:0123456789abcdef:image/t1/att-0";
        assert_eq!(Kind::of(handle), Kind::Image);
        assert_eq!(absolute(handle, "/Users/me/proj"), handle);
        assert_eq!(remote_image_thread(handle).as_deref(), Some("remote:0123456789abcdef:t1"));
        assert_eq!(remote_image_thread("/tmp/a.png"), None);
    }
}
