//! Viewer: shows `file:` references, read-only, whatever their size.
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
//! Go to line is per pane: its input id carries the view id, so two panes
//! never share it. It shows on ctrl-G and hides again on Enter or Escape,
//! handing the keyboard back to the file.

use std::collections::{BTreeMap, BTreeSet};

use hal_sdk::*;

const ID: &str = "hal.viewer";
/// Session-state key for the open files: absolute path → handle.
const FILES_KEY: &str = "files";
/// A pane's Go to line input is `goto:<view id>`.
const GOTO: &str = "goto:";
/// Timer token to give pane `<view id>`'s keyboard back to its file once the
/// Go to line box is gone: `refocus:<view id>`.
const REFOCUS: &str = "refocus:";
/// Long enough for a frame without the box to be drawn, so the host picks
/// the file view as the pane's focusable rather than the gone input.
const REFOCUS_MS: u32 = 50;

#[derive(Default)]
struct Viewer {
    /// Open files: absolute path → handle.
    files: BTreeMap<String, u32>,
    /// Opening a file failed (not a permission problem), by path.
    errors: BTreeMap<String, String>,
    /// Waiting for the user to allow reading files; retried on `plugins-changed`.
    waiting: bool,
    /// The user declined to let this plugin read files.
    declined: bool,
    /// What each of our views shows, as of its last render: view id → path.
    views: BTreeMap<u64, String>,
    /// Views showing their Go to line box.
    goto_open: BTreeSet<u64>,
    /// Views whose Go to line box should get the keyboard once drawn.
    goto_focus: BTreeSet<u64>,
    /// What we last put in the catalog.
    published: Vec<String>,
}

impl Plugin for Viewer {
    fn manifest(&self) -> Manifest {
        manifest(ID, "Viewer")
            .description("Shows text files of any size, read-only: sources, logs, data")
            .panel("file", "File")
            .viewer(Ref::FILE, "file")
            .command("go-to-line", "Viewer: Go to line…", Some("ctrl-g"))
            .command("mention", "Viewer: Mention the file in the composer", None)
            .command("copy-path", "Viewer: Copy the file's path", None)
            .command(
                "open-default",
                "Viewer: Open the file with its default app",
                None,
            )
            .capability("read-files")
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        self.files = session::load(FILES_KEY).unwrap_or_default();
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        let Some(path) = Ref::of(view).and_then(|r| r.id_of(Ref::FILE).map(str::to_owned)) else {
            return notice("No file to show.", None);
        };
        self.views.insert(view.id, path.clone());
        let handle = self.handle(&path);
        let info = handle.and_then(host::file);
        let goto = self.goto_open.contains(&view.id) && info.as_ref().is_some_and(|i| !i.binary);
        if goto && self.goto_focus.remove(&view.id) {
            host::focus_input(&goto_id(view.id));
        }
        let error = self.errors.get(&path).cloned();
        div()
            .size_full()
            .flex_col()
            .text_sm()
            .child(header(view.id, &path, info.as_ref()))
            .when(goto, |d| d.child(goto_bar(view.id)))
            .child(self.body(&path, handle, info.as_ref(), error.as_deref()))
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        self.handle_event(view, event);
        self.publish();
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ViewsChanged => self.close_unshown(),
            // Maybe the user answered the "read files" question: try again.
            HostEvent::PluginsChanged => self.waiting = false,
            _ => {}
        }
        self.publish();
    }
}

impl Viewer {
    fn handle_event(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        let action = match event {
            UiEvent::Action(a) | UiEvent::Command(a) => a,
            UiEvent::InputKey((state, key)) => {
                if let Some(id) = parse_view(&state.id, GOTO) {
                    match key.as_str() {
                        "enter" => {
                            self.go_to(id, &state.text);
                            self.close_goto(id);
                        }
                        "escape" => self.close_goto(id),
                        _ => {}
                    }
                }
                return;
            }
            // Clicking away (into the file, say) puts the box away.
            UiEvent::InputFocus((input, false)) => {
                if let Some(id) = parse_view(&input, GOTO) {
                    self.goto_open.remove(&id);
                }
                return;
            }
            UiEvent::Timer(token) => {
                if let Some(id) = parse_view(&token, REFOCUS)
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
        let ours = view.map(|v| v.id).filter(|id| self.views.contains_key(id));
        let target = arg.parse().ok().or(ours).or_else(|| self.command_target());
        let path = target.and_then(|id| self.views.get(&id).cloned());
        match (name, target, path) {
            ("go-to-line", Some(id), Some(_)) => {
                if self.goto_open.contains(&id) {
                    host::focus_input(&goto_id(id));
                } else {
                    self.goto_open.insert(id);
                    self.goto_focus.insert(id);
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
        if let Some(id) = host::focused_view().filter(|id| self.views.contains_key(id)) {
            return Some(id);
        }
        let ours: Vec<u64> = host::views()
            .into_iter()
            .filter(|v| v.plugin == ID)
            .map(|v| v.id)
            .collect();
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

    /// Put view `id`'s Go to line box away and give the keyboard back to
    /// its file once a frame without the box is drawn.
    fn close_goto(&mut self, id: u64) {
        self.goto_open.remove(&id);
        self.goto_focus.remove(&id);
        host::set_input_text(&goto_id(id), "");
        host::set_timer(REFOCUS_MS, &format!("{REFOCUS}{id}"));
    }

    /// The handle `path` is shown with, opening it the first time.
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
            Err(err) if err.contains("Waiting for the user") => {
                self.waiting = true;
                None
            }
            Err(err) if err.contains("declined") => {
                self.declined = true;
                None
            }
            Err(err) => {
                self.errors.insert(path.to_owned(), err);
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
                let view = div()
                    .flex_1()
                    .min_h_0()
                    .child(file_view(handle.unwrap_or_default()));
                match &info.error {
                    Some(err) => div()
                        .flex_1()
                        .min_h_0()
                        .flex_col()
                        .child(
                            div()
                                .px(10.)
                                .py(4.)
                                .text_xs()
                                .text_color("warning")
                                .child(err.clone()),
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
        let views = host::views();
        let ours: BTreeSet<u64> = views
            .iter()
            .filter(|v| v.plugin == ID)
            .map(|v| v.id)
            .collect();
        self.views.retain(|id, _| ours.contains(id));
        self.goto_open.retain(|id| ours.contains(id));
        self.goto_focus.retain(|id| ours.contains(id));
        let shown: BTreeSet<String> = views
            .into_iter()
            .filter(|v| v.plugin == ID)
            .map(|v| v.reference)
            .chain(host::offscreen())
            .filter_map(|r| Some(Ref::parse(&r)?.id_of(Ref::FILE)?.to_owned()))
            .collect();
        let before = self.files.len();
        self.files.retain(|path, handle| {
            let keep = shown.contains(path);
            if !keep {
                host::file_close(*handle);
            }
            keep
        });
        self.errors.retain(|path, _| shown.contains(path));
        if self.files.len() != before {
            session::save(FILES_KEY, &self.files);
        }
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
                    busy: false,
                    status: None,
                }
            })
            .collect();
        host::publish_catalog(&entries);
        self.published = paths;
    }
}

// ---- Pieces ---------------------------------------------------------------------

/// The file's name and folder, its size and line count, and buttons.
fn header(view: u64, path: &str, info: Option<&FileInfo>) -> El {
    let status = match info {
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
    };
    let text_file = info.is_some_and(|i| !i.binary);
    // The pane's title has the name already: the full path, here.
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(6.)
        .px(10.)
        .py(3.)
        .border_b(1.)
        .border_color("border")
        .text_xs()
        .text_color("text-faint")
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(sel_text(path.to_owned()))
                .tooltip(path.to_owned()),
        )
        .child(div().flex_none().child(status))
        .when(text_file, |d| {
            d.child(
                icon_button("list")
                    .size(20.)
                    .tooltip("Go to line")
                    .on_click(format!("go-to-line:{view}")),
            )
        })
        .child(
            icon_button("message")
                .size(20.)
                .tooltip("Mention in composer")
                .on_click(format!("mention:{view}")),
        )
        .child(
            icon_button("copy")
                .size(20.)
                .tooltip("Copy path")
                .on_click(format!("copy-path:{view}")),
        )
}

/// The Go to line box, under the header.
fn goto_bar(view: u64) -> El {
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
                    text_input(goto_id(view), "Line number")
                        .max_lines(1)
                        .intercept(&["enter", "escape"]),
                ),
        )
        .child(text("Enter to go, Esc to cancel").text_color("text-faint"))
}

fn notice(message: &str, button_action: Option<(&str, &str)>) -> El {
    div()
        .flex_1()
        .flex_col()
        .items_center()
        .gap(10.)
        .pt(32.)
        .px(16.)
        .text_color("text-faint")
        .child(sel_text(message.to_owned()).text_center())
        .when_some(button_action, |d, (label, act)| {
            d.child(button(label).on_click(act))
        })
}

fn goto_id(view: u64) -> String {
    format!("{GOTO}{view}")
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

/// `file://` URL for an absolute path, percent-encoding what URLs don't allow.
fn file_url(path: &str) -> String {
    let mut url = String::from("file://");
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            url.push(byte as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            url.push('%');
            url.push(char::from(HEX[usize::from(byte >> 4)]));
            url.push(char::from(HEX[usize::from(byte & 0xf)]));
        }
    }
    url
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
    if unit == 0 {
        format!("{n} bytes")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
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

export_plugin!(Viewer);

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

    #[test]
    fn encodes_file_urls() {
        assert_eq!(
            file_url("/Users/me/My Docs/ü.txt"),
            "file:///Users/me/My%20Docs/%C3%BC.txt"
        );
    }
}
