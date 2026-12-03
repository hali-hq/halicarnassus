//! What an agent showed with `hal call preview show` (or `show-at`): once
//! the call has finished well, its own card in the transcript instead of a
//! tool row, lifted out of its group of calls so it's always in sight. The
//! card has the set's title, the pictures with their captions, and reopens
//! the set as the agent showed it, at the picture clicked.
//!
//! A remote thread's calls keep the tool row: their paths are on the other
//! computer. A call that runs or failed keeps it too.

use std::collections::HashMap;

use hal_sdk::hal_call::{PREVIEW, PreviewFile, PreviewShow, is_preview, preview_show};
use hal_sdk::*;

use super::{hal_call, images::is_image, parse_input};

/// A thumbnail's size (px).
const THUMB_W: f32 = 160.;
const THUMB_H: f32 = 110.;
/// Characters of a caption the card hands to layout at all: it shows two
/// lines (`line_clamp`), so this only keeps a huge one from being laid out
/// whole. The tooltip gives its first `TOOLTIP_MAX` characters, and the
/// preview a click opens has all of it.
const CAPTION_MAX: usize = 300;
/// Characters a tooltip shows, as the preview's own tooltips.
const TOOLTIP_MAX: usize = 90;

/// The cards in the transcripts, by "<thread>|<item>". Kept up to date with
/// the items as the transcript notes them (`Conversation::item_info`), so a
/// call's words are read once per change, not on every draw.
#[derive(Default)]
pub(super) struct Cards {
    cards: HashMap<String, PreviewShow>,
}

impl Cards {
    /// Read the item at `slot` again; whether it's a card.
    pub(super) fn note(&mut self, slot: &str, item: Option<&Item>) -> bool {
        let shown = match item {
            Some(Item::Tool(tool)) if !hal_sdk::is_remote(slot) => {
                let thread = slot.rsplit_once('|').map_or(slot, |(thread, _)| thread);
                shown(tool).map(|show| {
                    let cwd = host::thread(thread).map(|t| t.cwd).unwrap_or_default();
                    resolved(show, &cwd)
                })
            }
            _ => None,
        };
        match shown {
            Some(show) => {
                self.cards.insert(slot.to_owned(), show);
                true
            }
            None => {
                self.cards.remove(slot);
                false
            }
        }
    }

    /// The card at `slot`, if the item there is one.
    pub(super) fn get(&self, slot: &str) -> Option<&PreviewShow> {
        self.cards.get(slot)
    }

    /// Show the set at `slot` again, at picture `at` (`None`: where the
    /// agent started it).
    pub(super) fn open(&self, slot: &str, at: Option<usize>) {
        if let Some(show) = self.cards.get(slot) {
            host::call_plugin(PREVIEW, "show-at", &reopen_args(show, at.unwrap_or(show.start)));
        }
    }
}

/// What a finished, successful `hal call preview show|show-at` showed, with
/// paths as the agent gave them.
fn shown(tool: &ToolItem) -> Option<PreviewShow> {
    let done = tool.output.as_ref().is_some_and(|o| !o.is_error)
        && tool.permission != PermissionState::Denied;
    if !done || tool.name != hal_call::TOOL {
        return None;
    }
    preview_call(&hal_call::words(&parse_input(&tool.input))?)
}

/// `call preview show …` read, if that's what `words` are.
fn preview_call(words: &[String]) -> Option<PreviewShow> {
    let [call, plugin, method, args @ ..] = words else { return None };
    let wanted =
        call == "call" && is_preview(plugin) && matches!(method.as_str(), "show" | "show-at");
    let show = preview_show(method, args).ok().filter(|_| wanted)?;
    (!show.files.is_empty()).then_some(show)
}

/// `show` with its paths absolute, taken from `cwd` as the preview takes
/// them from its caller's.
/// `preview_show` has already dropped blank paths.
fn resolved(mut show: PreviewShow, cwd: &str) -> PreviewShow {
    for file in &mut show.files {
        let path = file.path.trim();
        file.path = if path.starts_with('/') || cwd.is_empty() {
            path.to_owned()
        } else {
            format!("{}/{}", cwd.trim_end_matches('/'), path.trim_start_matches("./"))
        };
    }
    show
}

/// The words after `hal call preview show-at` that show `show` again at `at`.
fn reopen_args(show: &PreviewShow, at: usize) -> Vec<String> {
    let mut args = vec![at.to_string()];
    if let Some(title) = &show.title {
        args.extend(["--title".to_owned(), title.clone()]);
    }
    for file in &show.files {
        if let Some(caption) = &file.caption {
            args.extend(["--caption".to_owned(), caption.clone()]);
        }
        // Read as an option otherwise; a relative path only gets here
        // when the thread has no folder.
        let path =
            if file.path.starts_with('-') { format!("./{}", file.path) } else { file.path.clone() };
        args.push(path);
    }
    args
}

/// What the header says after "Preview": the title, else how many files,
/// else the one file's name.
fn heading(show: &PreviewShow) -> String {
    match (&show.title, show.files.as_slice()) {
        (Some(title), _) => title.clone(),
        (None, [one]) => file_name(&one.path).to_owned(),
        (None, files) => format!("{} files", files.len()),
    }
}

/// The card for the call at `slot` ("<thread>|<item>").
pub(super) fn card(slot: &str, show: &PreviewShow) -> El {
    let header = div()
        .id(format!("preview-card-{slot}"))
        .flex_row()
        .items_center()
        .gap(8.)
        .px(8.)
        .py(4.)
        .rounded(6.)
        .text_sm()
        .cursor_pointer()
        .hover(|s| s.bg("surface"))
        .tooltip(header_tip(show))
        .on_click(format!("preview-card:{slot}"))
        .child(icon("image").size(14.).text_color("text-faint"))
        .child(div().flex_none().medium().text_color("text-muted").child("Preview"))
        .child(div().flex_none().text_color("text-faint").child("·"))
        .child(div().flex_1().min_w_0().truncate().text_color("text").child(heading(show)));
    let tiles = show.files.iter().enumerate().map(|(ix, file)| tile(slot, ix, file));
    div()
        .flex_col()
        .gap(6.)
        .pb(4.)
        .child(header)
        .child(div().flex_row().flex_wrap().gap(12.).px(8.).children(tiles))
}

/// The header's tooltip: the title's first `TOOLTIP_MAX` characters (more
/// than the header may fit; the preview a click opens has all of it), and
/// what a click does.
fn header_tip(show: &PreviewShow) -> String {
    match &show.title {
        Some(title) => format!("{} · Show again", short(title, TOOLTIP_MAX)),
        None => "Show again".to_owned(),
    }
}

/// One file: its thumbnail (an icon and its name when it isn't a picture)
/// with its caption under it.
fn tile(slot: &str, ix: usize, file: &PreviewFile) -> El {
    let name = file_name(&file.path);
    let frame = div()
        .w(THUMB_W)
        .h(THUMB_H)
        .rounded(8.)
        .overflow_hidden()
        .border_1()
        .border_color("border")
        .bg("code-bg")
        .hover(|s| s.border_color("border-strong"));
    let frame = if is_image(&file.path) {
        frame.child(thumbnail(&file.path).size_full().object_cover())
    } else {
        frame
            .flex_col()
            .items_center()
            .justify_center()
            .gap(6.)
            .px(8.)
            .text_color("text-muted")
            .child(icon(file_icon(&file.path)).size(24.))
            .child(div().w_full().truncate().text_center().text_xs().child(name.to_owned()))
    };
    // The caption is part of what's clicked, not just the picture.
    div()
        .id(format!("preview-card-{slot}-{ix}"))
        .flex_col()
        .gap(4.)
        .w(THUMB_W)
        .cursor_pointer()
        .tooltip(short(file.caption.as_deref().unwrap_or(name), TOOLTIP_MAX))
        .on_click(format!("preview-card:{slot}|{ix}"))
        .child(frame)
        .when_some(file.caption.as_deref(), |d, text| d.child(caption(text)))
}

/// A thumbnail's caption, two lines at most.
fn caption(text: &str) -> El {
    div()
        .w(THUMB_W)
        .text_xs()
        .text_color("text-muted")
        .line_clamp(2)
        .child(short(text, CAPTION_MAX))
}

/// The icon for a file that isn't a picture, as the preview's strip has it
/// (`Kind::icon` in `hal.preview`): keep the extensions in step with its
/// strip.
fn file_icon(path: &str) -> &'static str {
    let ext = path.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "mp4" | "mov" | "m4v" | "webm" | "mkv" | "avi" | "mp3" | "m4a" | "wav" | "aac" | "flac"
        | "ogg" | "opus" | "aiff" => "circle-half",
        _ => "file",
    }
}

/// `text` cut to at most `max` characters at a word's end, with "…".
fn short(text: &str, max: usize) -> String {
    let Some((cut, _)) = text.char_indices().nth(max) else { return text.to_owned() };
    let head = text.get(..cut).unwrap_or(text);
    let head = head.rsplit_once(char::is_whitespace).map_or(head, |(words, _)| words);
    format!("{}…", head.trim_end_matches(|c: char| c.is_whitespace() || ",;:".contains(c)))
}

fn file_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hal_sdk::json::Value;

    /// A tool input's words, as the card reads them.
    fn words_of(input: &str) -> Vec<String> {
        hal_call::words(&Value::parse(input).unwrap()).unwrap()
    }

    fn tool(input: &str, output: Option<(&str, bool)>) -> ToolItem {
        ToolItem {
            id: "t".into(),
            name: hal_call::TOOL.into(),
            input: input.into(),
            summary: String::new(),
            output: output
                .map(|(content, is_error)| ToolOutput { content: content.into(), is_error }),
            permission: PermissionState::None,
            permission_detail: None,
            can_always_allow: false,
            subagent: Vec::new(),
            answers: None,
            expanded: false,
        }
    }

    const CAPTIONED: &str = r#"{"args": ["call", "preview", "show", "--title", "Tab bar",
        "--caption", "Dark: check the fade", "a.png", "/abs/b.png", "--caption", "Light", "./c.mp4"]}"#;

    #[test]
    fn a_finished_show_is_a_card() {
        let show = shown(&tool(CAPTIONED, Some(("Showing 3 files", false)))).unwrap();
        assert_eq!(show.title.as_deref(), Some("Tab bar"));
        let show = resolved(show, "/p/");
        let files: Vec<_> =
            show.files.iter().map(|f| (f.path.as_str(), f.caption.as_deref())).collect();
        assert_eq!(
            files,
            [
                ("/p/a.png", Some("Dark: check the fade")),
                ("/abs/b.png", None),
                ("/p/c.mp4", Some("Light"))
            ]
        );
        assert_eq!(heading(&show), "Tab bar");
    }

    #[test]
    fn running_failed_and_other_calls_keep_the_tool_row() {
        assert!(shown(&tool(CAPTIONED, None)).is_none());
        assert!(shown(&tool(CAPTIONED, Some(("No such file", true)))).is_none());
        let other = r#"{"args": ["call", "tasks", "show", "T-ab12"]}"#;
        assert!(shown(&tool(other, Some(("…", false)))).is_none());
        let bad = r#"{"args": ["call", "preview", "show", "--caption", "x"]}"#;
        assert!(shown(&tool(bad, Some(("…", false)))).is_none());
        let none = r#"{"args": ["call", "hal.preview", "show"]}"#;
        assert!(shown(&tool(none, Some(("…", false)))).is_none());
        let mut bash = tool(CAPTIONED, Some(("…", false)));
        bash.name = "Bash".into();
        assert!(shown(&bash).is_none());
    }

    #[test]
    fn old_style_calls_and_show_at_read_too() {
        let show = preview_call(&words_of(
            r#"{"args": ["call", "hal.preview", "show-at", 1, "/a.png", "/b.png"]}"#,
        ))
        .unwrap();
        assert_eq!(show.start, 1);
        assert_eq!(heading(&show), "2 files");
        let one = preview_call(&words_of(r#"{"args": ["call", "preview", "show", "/x/a.png"]}"#));
        assert_eq!(heading(&one.unwrap()), "a.png");
    }

    #[test]
    fn reopening_shows_the_set_as_the_agent_did() {
        let show = resolved(preview_call(&words_of(CAPTIONED)).unwrap(), "/p");
        assert_eq!(
            reopen_args(&show, 2),
            [
                "2",
                "--title",
                "Tab bar",
                "--caption",
                "Dark: check the fade",
                "/p/a.png",
                "/abs/b.png",
                "--caption",
                "Light",
                "/p/c.mp4"
            ]
        );
        // What it sends reads back as the same set.
        let again = preview_show("show-at", &reopen_args(&show, 2)).unwrap();
        assert_eq!(again, PreviewShow { start: 2, ..show });
    }

    #[test]
    fn blank_paths_are_gone_and_the_start_stays_on_its_file() {
        let words =
            words_of(r#"{"args": ["call", "preview", "show-at", "1", "", "a.png", "b.png"]}"#);
        let show = resolved(preview_call(&words).unwrap(), "/p");
        let paths: Vec<_> = show.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["/p/a.png", "/p/b.png"]);
        // `show-at 1` started on a.png, the 2nd word; it's the 1st file now.
        assert_eq!(show.start, 0);
        assert_eq!(reopen_args(&show, show.start), ["0", "/p/a.png", "/p/b.png"]);
    }

    #[test]
    fn the_header_tooltip_has_the_title_cut_short() {
        let mut show = preview_call(&words_of(CAPTIONED)).unwrap();
        assert_eq!(header_tip(&show), "Tab bar · Show again");
        show.title = Some("word ".repeat(40));
        assert!(header_tip(&show).chars().count() < TOOLTIP_MAX + 20);
        show.title = None;
        assert_eq!(header_tip(&show), "Show again");
    }

    #[test]
    fn long_captions_end_at_a_word() {
        assert_eq!(short("Chips, dark", 52), "Chips, dark");
        assert_eq!(short("Narrow window, light theme: the tabs fold", 20), "Narrow window…");
        assert_eq!(short("Überschrift", 4), "Über…");
    }

    #[test]
    fn a_path_that_looks_like_an_option_stays_a_path() {
        let show =
            preview_call(&words_of(r#"{"args": ["call", "preview", "show", "--", "--x.png"]}"#))
                .unwrap();
        let args = reopen_args(&resolved(show, ""), 0);
        assert_eq!(args, ["0", "./--x.png"]);
    }
}
