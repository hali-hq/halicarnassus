//! `hal.preview`: a file seen full size, over the whole window. Images draw
//! natively; video, audio, PDFs, SVG, HEIC and TIFF play in a WebKit page
//! over the preview (the "web" capability, which built-ins have). Anything
//! else gets its name and buttons to open it in its app or show it in Finder.
//!
//! Other plugins ask for a preview with `host::call_plugin("hal.preview",
//! "show", paths)` (or `show-at` with the index to start at), so the
//! conversation, the composer and anything else share one viewer, and a
//! copy of this plugin can replace it. Claude can too: `hal call preview
//! show [--title <t>] [--caption <c>] <path>…` (see the skill; the words are
//! read by `hal_call::preview_show`, as the transcript and phones read them).
//! The title heads the top bar and each file's caption shows under it. It opens with `host::open_fullscreen`;
//! Esc, Space or its close button closes it (a click on the picture or
//! around it doesn't, so a misclick can't lose it), ← and → step through
//! the files it was given.
//!
//! The panel is also a viewer for `hal.preview:<path>` references, which
//! keeps it out of pane pickers and lets a pane show one file.

use hal_sdk::util::file_url;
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

- `hal call preview show [--title <t>] [--caption <c>] <path> [--caption <c>] <path>…`: offer
  the files; the preview starts at the first, and ← and → step through the rest. Relative paths are taken from the folder you run
  it in.
  - `--title <t>`: what the whole set is, shown as the heading (once).
  - `--caption <c>`: what the path right after it shows, under the picture.
  - `--`: everything after it is a path, even if it starts with `-`.
- `hal call preview show-at <n> …`: the same, starting at the n-th file (from 0).
- `hal call preview close`: close it.

It never opens by itself: each call sends the user a notification of its own, and the preview
opens with those files when they click it. Don't call it again to make it show; one call per
set is enough.

Always caption what you show: a title for the set, and for each picture what changed and
what to look at. A bare file name tells the user nothing, and the title is also what the
notification says. For example:

    hal call preview show --title "Tab bar: overflow fix" \
      --caption "6 tabs, dark: the last tab fades out instead of clipping" a.png \
      --caption "Empty pane, light: no tab bar at all" b.png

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
        if hal_sdk::remote::is_document(path) {
            return Kind::Document;
        }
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
    /// What each of `items` shows (`--caption`), by position. May be
    /// shorter than `items` (an older saved state): [`Preview::caption`].
    captions: Vec<Option<String>>,
    /// What the whole set is (`--title`).
    title: Option<String>,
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
    /// View keys (`KEYS`).
    keys: keys::ViewKeys,
    /// What the last button or key did ("Path copied"), shown beside the
    /// buttons for a moment, and its number: the timer that hides it hides
    /// only that one. (The app's toasts are hidden while a window is open.)
    done: Option<(String, u64)>,
    done_count: u64,
}

// The page is kept over a reload (so it can be closed or reused); the host
// forgets where it was shown, so `shown` starts empty.
persist!(Preview { items, captions, title, index, page, seen_open });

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
        // "Finder" is the Mac's word; off it, the system's file manager.
        KEYS.iter()
            .fold(manifest, |m, (name, title, defaults)| {
                m.key(name, &title.replace("Finder", util::file_manager()), defaults)
            })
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
            // Captions go with the items they're kept with.
            let (local_items, captions): (Vec<String>, Vec<Option<String>>) = self
                .items
                .iter()
                .enumerate()
                .filter(|(_, p)| !hal_sdk::is_remote(p))
                .map(|(ix, p)| (p.clone(), self.caption(ix).map(str::to_owned)))
                .unzip();
            let index = current.and_then(|c| local_items.iter().position(|p| p == c)).unwrap_or(0);
            let clean = Preview {
                items: local_items,
                captions,
                title: self.title.clone(),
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
        let failure = self.page.as_ref().and_then(|(_, h)| failed(&path, *h));
        let stage = match kind {
            Kind::Image => scoped_image(&path).size_full(),
            _ if kind.in_page() => match (&self.page, &self.page_error) {
                (Some(_), _) if failure.is_some() => no_preview(&path, failure.as_deref()),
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
            .when_some(self.caption(self.index), |d, caption| d.child(caption_band(caption)))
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
                    "show-one" if !arg.is_empty() => {
                        self.show(Shown::plain(vec![arg.to_owned()]), 0);
                    }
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
                if let Some(name) = self.keys.resolve(&KEYS, &input, &key) {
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
                self.keys.invalidate();
                host::request_render();
            }
            _ => {}
        }
    }

    fn call(&mut self, method: &str, args: Vec<String>, caller: &Caller) -> Result<String, String> {
        let show = match method {
            "preview-link" => {
                let [path] = args.as_slice() else { return Err("Expected one local path.".into()) };
                if Kind::of(path) == Kind::Other {
                    return Ok("unsupported".into());
                }
                self.show(Shown::plain(args), 0);
                return Ok("shown".into());
            }
            "show" | "show-at" => hal_call::preview_show(method, &args)?,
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
        let described = show.is_described();
        let index = show.start;
        let shown = Shown::from_call(show, &caller.cwd);
        if shown.items.is_empty() {
            return Err(format!("Name the files to show: {}.", hal_call::PREVIEW_USAGE));
        }
        let count = shown.items.len();
        let name = shown
            .items
            .get(index.min(count - 1))
            .map(|p| file_name(p).to_owned())
            .unwrap_or_default();
        self.show(shown, index);
        let mut reply = if count > 1 {
            format!("Showing {name} ({count} files).")
        } else {
            format!("Showing {name}.")
        };
        // From Claude (not another plugin): ask for words next time.
        if caller.plugin.is_none() && !described {
            reply.push_str(
                "\nNext time, say what the user is looking at: --title <what this is> and \
                 --caption <what changed, what to look at> before each path.",
            );
        }
        Ok(reply)
    }
}

/// What to show: the files, their captions and the set's title.
struct Shown {
    items: Vec<String>,
    captions: Vec<Option<String>>,
    title: Option<String>,
}

impl Shown {
    /// Files without words about them.
    fn plain(items: Vec<String>) -> Self {
        let captions = vec![None; items.len()];
        Self { items, captions, title: None }
    }

    /// A `show`'s files, absolute (relative ones from `cwd`). The parser
    /// has already dropped blank ones, and kept `start` on its file.
    fn from_call(show: hal_call::PreviewShow, cwd: &str) -> Self {
        let (items, captions) =
            show.files.into_iter().map(|f| (absolute(f.path.trim(), cwd), f.caption)).unzip();
        Self { items, captions, title: show.title }
    }

    /// What the held-window notification says: the title, else the first
    /// caption, with the count when there's more than one file.
    fn about(&self) -> Option<String> {
        let about =
            clip(self.title.as_ref().or_else(|| self.captions.iter().flatten().next())?, ABOUT_MAX);
        Some(if self.items.len() > 1 {
            format!("{about} ({} files)", self.items.len())
        } else {
            about
        })
    }
}

impl Preview {
    fn show(&mut self, shown: Shown, index: usize) {
        let props = match shown.about() {
            Some(about) => {
                json::Value::Object([("about".to_owned(), json::Value::String(about))].into())
                    .to_string()
            }
            None => "{}".to_owned(),
        };
        self.index = index.min(shown.items.len().saturating_sub(1));
        self.items = shown.items;
        // Clipped once here, not on every render of the band.
        self.captions =
            shown.captions.into_iter().map(|c| c.map(|c| clip(&c, CAPTION_MAX))).collect();
        self.title = shown.title;
        self.focused = None;
        host::open_fullscreen(&format!("{ID}/{PANEL}"), &props);
        host::request_render();
    }

    /// The caption of file `ix`, if it has one.
    fn caption(&self, ix: usize) -> Option<&str> {
        self.captions.get(ix).and_then(Option::as_deref)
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
                self.say(&format!("Shown in {}", util::file_manager()));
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
            // Another computer's PDF: the host fetches it into the page.
            let url =
                if hal_sdk::remote::is_document(path) { path.to_owned() } else { file_url(path) };
            match host::webview_open(&url, PAGE_CHANGED) {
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
        // One that didn't come keeps its page (it isn't asked for again)
        // but hides it: the reason shows instead.
        let handle = self.page.as_ref().map(|(_, h)| *h).filter(|h| failed(path, *h).is_none());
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
        let name = shown_name(path).to_owned();
        let computer = if remote {
            let computers = hal_sdk::remote::Computers::read();
            computers.of(path).map(|(server, unknown)| {
                let name = computers.name(&server.id).unwrap_or(&server.name);
                hal_sdk::remote::computer_mark_on_named(
                    server,
                    unknown,
                    rgba(PREVIEW_BACKDROP),
                    name,
                )
            })
        } else {
            None
        };
        let place = if remote && computer.is_some() {
            String::new()
        } else if remote {
            "On another computer".to_owned()
        } else {
            parent(path).to_owned()
        };
        // With a title, it's the heading and the file moves to the line under it.
        let (title, subtitle) = match &self.title {
            Some(title) if place.is_empty() => (title.clone(), name),
            Some(title) => (title.clone(), format!("{name} · {place}")),
            None => (name, place),
        };
        let room = hal_sdk::util::window_controls_room();
        // Centred on the Mac, full screen too.
        let centred = hal_sdk::util::on_mac();
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(12.)
            // Taller with large text, rather than cut.
            .min_h(52.)
            .py(6.)
            // Clear of the window's controls: the traffic lights, or the
            // buttons at the right off the Mac.
            .pl(if room.0 > 0. { 84. } else { 12. })
            .pr(12. + room.1)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    // Centred on the Mac; off it, at the left as diagrams has
                    // it, since the buttons' room would push a centred title
                    // off the window's middle.
                    .when(centred, El::items_center)
                    .child(
                        // As wide as the column, so a long title truncates
                        // before "2 of 5" rather than pushing it out.
                        div()
                            .w_full()
                            .flex_row()
                            .when(centred, El::justify_center)
                            .gap(8.)
                            .items_baseline()
                            .min_w_0()
                            .child(
                                text(title)
                                    .min_w_0()
                                    .text_color(rgba(0xffffffff))
                                    .semibold()
                                    .truncate(),
                            )
                            .when(total > 1, |d| {
                                d.child(
                                    text(format!("{} of {total}", self.index + 1))
                                        .flex_none()
                                        .text_color(rgba(0xffffff88))
                                        .text_xs()
                                        .nowrap(),
                                )
                            }),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex_row()
                            .when(centred, El::justify_center)
                            .items_center()
                            .gap(6.)
                            .when_some(computer, El::child)
                            .when(!subtitle.is_empty(), |d| {
                                d.child(
                                    text(subtitle)
                                        .min_w_0()
                                        .text_color(rgba(0xffffff77))
                                        .text_xs()
                                        .truncate(),
                                )
                            }),
                    ),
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
                            &self.tip(
                                &format!("Show in {}", util::file_manager()),
                                "preview-reveal",
                            ),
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
                        .tooltip(match self.caption(ix) {
                            // Kept narrower than the window: tooltips don't wrap.
                            Some(caption) => cut(caption, TOOLTIP_MAX),
                            None => shown_name(path).to_owned(),
                        })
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
        let key = keys::pretty;
        let remote = self.items.get(self.index).is_some_and(|p| hal_sdk::is_remote(p));
        let mut parts = Vec::new();
        if self.items.len() > 1 {
            parts.push(format!("{} {} step", key("preview-prev"), key("preview-next")));
        }
        parts.push(format!("{} or Esc close", key("preview-close")));
        if !remote {
            parts.push(format!("{} open", key("preview-open")));
            parts.push(format!("{} {}", key("preview-reveal"), util::file_manager()));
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
        match keys::first(key) {
            Some(k) => format!("{title} ({})", util::pretty_keys(&k)),
            None => title.to_owned(),
        }
    }

    fn sync_keys(&mut self) {
        self.keys.sync(&KEYS);
    }
}

/// The current file's caption, under the picture: centered, wrapping, at
/// most three lines.
fn caption_band(caption: &str) -> El {
    div().flex_none().flex_row().justify_center().px(24.).pb(8.).child(
        text(caption)
            .max_w(960.)
            .text_sm()
            .line_height(1.4)
            .text_center()
            .line_clamp(3)
            .text_color(rgba(0xffffffdd)),
    )
}

/// Characters of a caption kept ([`Preview::show`]): far more than the
/// band's three lines hold, only so a runaway one isn't shaped in full on
/// every frame.
const CAPTION_MAX: usize = 2000;

/// Characters of a caption a thumbnail's tooltip shows.
const TOOLTIP_MAX: usize = 90;
/// Characters of the title or caption the held-window notification gets,
/// so " (N files)" after it survives the host's cut.
const ABOUT_MAX: usize = 140;

/// `text` on one line, cut to `max` characters with "…".
fn clip(text: &str, max: usize) -> String {
    cut(&text.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

/// `text` (one line already) cut to `max` characters, with "…" after the
/// last word kept. Looks at `max` characters at most.
fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", text.get(..at).unwrap_or(text).trim_end()),
        None => text.to_owned(),
    }
}

/// The preview is up, as of the last frame (and not another plugin's window).
fn is_open() -> bool {
    host::views().iter().any(|v| v.plugin == ID && v.surface == PANEL && v.slot == "modal")
}

/// The preview's ground: nearly black whatever the theme, since pictures
/// read best on it (and over the host's dimming it's darker still).
const PREVIEW_BACKDROP: u32 = 0x0c0c0ef0;

fn backdrop() -> El {
    div().size_full().flex_col().bg(rgba(PREVIEW_BACKDROP))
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
        .child(text(shown_name(path)).text_color(rgba(0xffffffee)).semibold())
        .child(
            text(error.map_or_else(
                || format!("There's no preview for {what}."),
                |e| format!("Can't show it here: {e}"),
            ))
            .text_sm()
            .text_color(rgba(0xffffff99)),
        )
        // Another computer's file isn't here to open or show.
        .when(!hal_sdk::is_remote(path), |d| {
            d.child(
                div()
                    .flex_row()
                    .gap(8.)
                    .child(button("Open in its app").on_click("open"))
                    .child(button(format!("Show in {}", util::file_manager())).on_click("reveal")),
            )
        })
}

/// What file `path` is called on screen: another computer's has no name
/// here, only what it is.
fn shown_name(path: &str) -> &str {
    if hal_sdk::remote::is_document(path) {
        "PDF"
    } else if hal_sdk::is_remote(path) {
        "Image"
    } else {
        file_name(path)
    }
}

/// Why page `handle`, showing another computer's PDF `path`, has nothing:
/// it didn't come (offline, refused, too big).
fn failed(path: &str, handle: u32) -> Option<String> {
    if !hal_sdk::remote::is_document(path) {
        return None;
    }
    host::webview_state(handle).and_then(|s| s.error)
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
        list.push(Interest::all(Topic::Settings));
        list.push(Interest::all(Topic::Threads));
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
    if hal_sdk::is_remote(path) { path.to_owned() } else { hal_sdk::path::join(cwd, path) }
}

fn file_name(path: &str) -> &str {
    hal_sdk::path::file_name(path)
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
    fn paths() {
        assert_eq!(absolute("shot.png", "/w"), "/w/shot.png");
        assert_eq!(absolute("./shot.png", "/w/"), "/w/shot.png");
        assert_eq!(absolute("/abs.png", "/w"), "/abs.png");
        // Windows: a drive is absolute, and an agent's backslashes are `/`.
        assert_eq!(absolute(r"C:\w\shot.png", "C:/p"), "C:/w/shot.png");
        assert_eq!(absolute(r"out\shot.png", "C:/p"), "C:/p/out/shot.png");
        assert_eq!(file_name(r"C:\w\shot.png"), "shot.png");
        assert_eq!(parent("/a.png"), "/");
        assert_eq!(parent("/x/y/a.png"), "/x/y");
        assert_eq!(file_name("/x/y/a.png"), "a.png");
    }

    fn call_words(words: &[&str]) -> Shown {
        let words: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
        Shown::from_call(hal_call::preview_show("show", &words).unwrap(), "/w")
    }

    #[test]
    fn shows_keep_captions_with_their_files() {
        let shown = call_words(&[
            "--caption",
            "dark",
            "a.png",
            "--caption",
            "gone",
            " ",
            "--caption",
            "light",
            "/b.png",
        ]);
        assert_eq!(shown.items, ["/w/a.png", "/b.png"]);
        assert_eq!(shown.captions, [Some("dark".to_owned()), Some("light".to_owned())]);
        assert_eq!(shown.about().as_deref(), Some("dark (2 files)"));
        let titled = call_words(&["--title", "Tabs", "a.png"]);
        assert_eq!(titled.about().as_deref(), Some("Tabs"));
        assert_eq!(call_words(&["a.png", "b.png"]).about(), None);
        assert_eq!(Shown::plain(vec!["/a".into()]).captions, [None]);
    }

    #[test]
    fn saving_drops_remote_files_with_their_captions() {
        let preview = Preview {
            items: vec!["/a.png".into(), "remote:0123:image/t/1".into(), "/c.png".into()],
            captions: vec![Some("a".into()), Some("remote".into()), Some("c".into())],
            title: Some("T".into()),
            index: 2,
            ..Preview::default()
        };
        let saved = util::restore::<Preview>(preview.save_state()).unwrap();
        assert_eq!(saved.items, ["/a.png", "/c.png"]);
        assert_eq!(saved.captions, [Some("a".to_owned()), Some("c".to_owned())]);
        assert_eq!((saved.index, saved.title.as_deref()), (1, Some("T")));
        // A state saved before captions: none, and nothing out of line.
        let old = Preview { items: vec!["/a.png".into()], ..Preview::default() };
        assert_eq!(old.caption(0), None);
    }

    #[test]
    fn long_words_keep_the_file_count_and_tooltips_stay_short() {
        let long = format!("{} end", "word ".repeat(100));
        let shown = Shown { title: Some(long), ..Shown::plain(vec!["/a".into(), "/b".into()]) };
        let about = shown.about().unwrap();
        assert!(about.ends_with("… (2 files)"), "{about}");
        assert!(!about.contains(" …"), "{about}");
        assert_eq!(cut("abc def", 4), "abc…");
        assert_eq!(cut("short", TOOLTIP_MAX), "short");
    }

    #[test]
    fn long_captions_are_cut() {
        assert_eq!(clip("a\n b", 10), "a b");
        assert_eq!(
            clip(&"x".repeat(CAPTION_MAX + 50), CAPTION_MAX).chars().count(),
            CAPTION_MAX + 1
        );
    }

    #[test]
    fn remote_pdfs_open_as_pages_named_for_what_they_are() {
        let pdf = "remote:0123456789abcdef:document/d:00ab";
        assert_eq!(Kind::of(pdf), Kind::Document);
        assert_eq!(shown_name(pdf), "PDF");
        assert_eq!(absolute(pdf, "/Users/me/proj"), pdf);
        assert_eq!(remote_image_thread(pdf), None);
        assert_eq!(shown_name("remote:0123456789abcdef:image/t1/f:a"), "Image");
        assert_eq!(shown_name("/a/b.pdf"), "b.pdf");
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
