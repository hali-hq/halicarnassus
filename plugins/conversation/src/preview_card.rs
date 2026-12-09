//! What an agent showed with `hal call preview show` (or `show-at`): once
//! the call has finished well, its own card in the transcript instead of a
//! tool row, lifted out of its group of calls so it's always in sight. The
//! card has the set's title, the pictures with their captions, and reopens
//! the set as the agent showed it, at the picture clicked.
//!
//! A remote thread's card draws the pictures its computer sent with the
//! call (`item-meta`'s [`PICTURE_META`] handles), from memory. A PDF it
//! sent shows its name and opens in the preview, fetched from that computer
//! (`hal_sdk::remote::is_document`); a file it didn't send shows its name
//! and opens nothing. A call that runs or failed keeps the tool row.

use std::collections::HashMap;

use hal_sdk::hal_call::{
    PICTURE_META, PREVIEW, PreviewFile, PreviewShow, is_preview, preview_show,
};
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

/// A card: the set the agent showed, and for another computer's call each
/// file's picture handle (`None` for one it didn't send).
pub(super) struct Card {
    show: PreviewShow,
    remote: Option<Vec<Option<String>>>,
}

impl Card {
    /// Whether a click on file `ix` (`None`: the header) opens anything:
    /// another computer's set opens only the pictures it sent.
    fn opens(&self, ix: Option<usize>) -> bool {
        match (&self.remote, ix) {
            (None, _) => true,
            (Some(pictures), None) => pictures.iter().any(Option::is_some),
            (Some(_), Some(ix)) => self.picture(ix).is_some(),
        }
    }

    /// What draws file `ix`'s thumbnail, if it's a picture this app draws.
    fn picture(&self, ix: usize) -> Option<&str> {
        match &self.remote {
            Some(pictures) => pictures.get(ix)?.as_deref(),
            None => self.show.files.get(ix).map(|f| f.path.as_str()).filter(|p| is_image(p)),
        }
    }
}

/// The cards in the transcripts, by "<thread>|<item>". Kept up to date with
/// the items as the transcript notes them (`Conversation::item_info`), so a
/// call's words are read once per change, not on every draw.
#[derive(Default)]
pub(super) struct Cards {
    cards: HashMap<String, Card>,
}

impl Cards {
    /// Read the item at `slot` again; whether it's a card.
    pub(super) fn note(&mut self, slot: &str, item: Option<&Item>) -> bool {
        let (thread, id) = slot.rsplit_once('|').unwrap_or((slot, ""));
        let shown = match item {
            Some(Item::Tool(tool)) if hal_sdk::is_remote(slot) => shown(tool).map(|show| {
                let meta = id.parse().map(|id| host::item_meta(thread, id)).unwrap_or_default();
                let remote = Some(remote_pictures(show.files.len(), &meta));
                Card { show, remote }
            }),
            Some(Item::Tool(tool)) => shown(tool).map(|show| {
                let cwd = host::thread(thread).map(|t| t.cwd).unwrap_or_default();
                Card { show: resolved(show, &cwd), remote: None }
            }),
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
    pub(super) fn get(&self, slot: &str) -> Option<&Card> {
        self.cards.get(slot)
    }

    /// Show the set at `slot` again, at picture `at` (`None`: where the
    /// agent started it).
    pub(super) fn open(&self, slot: &str, at: Option<usize>) {
        let Some(card) = self.cards.get(slot) else { return };
        let args = match &card.remote {
            None => reopen_args(&card.show, at.unwrap_or(card.show.start)),
            Some(pictures) => {
                let Some(args) = remote_reopen_args(&card.show, pictures, at) else { return };
                args
            }
        };
        host::call_plugin(PREVIEW, "show-at", &args);
    }
}

/// Each of a remote call's `files` files' picture handle, from its
/// `item-meta`.
fn remote_pictures(files: usize, meta: &[(String, String)]) -> Vec<Option<String>> {
    (0..files)
        .map(|ix| {
            let key = format!("{PICTURE_META}{ix}");
            meta.iter().find(|(k, _)| *k == key).map(|(_, handle)| handle.clone())
        })
        .collect()
}

/// [`reopen_args`] for another computer's set: its pictures only (the
/// files it sent), at file `at`'s picture (`None`: the agent's start, or
/// the first picture if that file has none). `None` when file `at` has no
/// picture (a PDF opens nothing, not another file) or it sent none.
fn remote_reopen_args(
    show: &PreviewShow,
    pictures: &[Option<String>],
    at: Option<usize>,
) -> Option<Vec<String>> {
    let sent: Vec<(usize, &str)> =
        pictures.iter().enumerate().filter_map(|(ix, p)| Some((ix, p.as_deref()?))).collect();
    let start = match at {
        Some(at) => sent.iter().position(|(ix, _)| *ix == at)?,
        None => sent.iter().position(|(ix, _)| *ix == show.start).unwrap_or(0),
    };
    if sent.is_empty() {
        return None;
    }
    let mut args = vec![start.to_string()];
    if let Some(title) = &show.title {
        args.extend(["--title".to_owned(), title.clone()]);
    }
    for (ix, handle) in sent {
        if let Some(caption) = show.files.get(ix).and_then(|f| f.caption.as_ref()) {
            args.extend(["--caption".to_owned(), caption.clone()]);
        }
        args.push(handle.to_owned());
    }
    Some(args)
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
        file.path = hal_sdk::path::join(cwd, path);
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
pub(super) fn card(slot: &str, card: &Card) -> El {
    let show = &card.show;
    let header = div()
        .id(format!("preview-card-{slot}"))
        .flex_row()
        .items_center()
        .gap(8.)
        .px(8.)
        .py(4.)
        .rounded(6.)
        .text_sm()
        .when(card.opens(None), |d| {
            d.cursor_pointer()
                .hover(|s| s.bg("surface"))
                .tooltip(header_tip(show))
                .on_click(format!("preview-card:{slot}"))
        })
        .when(!card.opens(None), |d| {
            d.when_some(show.title.as_deref(), |d, t| d.tooltip(short(t, TOOLTIP_MAX)))
        })
        .child(icon("image").size(14.).text_color("text-faint"))
        .child(div().flex_none().medium().text_color("text-muted").child("Preview"))
        .child(div().flex_none().text_color("text-faint").child("·"))
        .child(div().flex_1().min_w_0().truncate().text_color("text").child(heading(show)));
    let tiles = (show.files.iter().enumerate())
        .map(|(ix, file)| tile(slot, ix, file, card.picture(ix), card.opens(Some(ix))));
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

/// One file: its thumbnail (`picture`; an icon and its name when it isn't
/// a picture this app draws) with its caption under it.
/// `opens`: whether a click on it opens anything (it's drawn as clickable).
fn tile(slot: &str, ix: usize, file: &PreviewFile, picture: Option<&str>, opens: bool) -> El {
    let name = file_name(&file.path);
    let frame = div()
        .w(THUMB_W)
        .h(THUMB_H)
        .rounded(8.)
        .overflow_hidden()
        .border_1()
        .border_color("border")
        .bg("code-bg")
        .when(opens, |d| d.hover(|s| s.border_color("border-strong")));
    let remote = hal_sdk::is_remote(picture.unwrap_or_default());
    // Another computer's PDF: its name, as a local one has.
    let picture = picture.filter(|p| !hal_sdk::remote::is_document(p));
    let frame = if let Some(picture) = picture.filter(|_| !remote) {
        frame.child(thumbnail(picture).size_full().object_cover())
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
    // Another computer's picture covers its name once it's here: until
    // then, or if it can't be fetched, the name shows.
    let frame = match picture.filter(|_| remote) {
        Some(picture) => frame.relative().child(
            div()
                .absolute()
                .top(0.)
                .left(0.)
                .size_full()
                .child(thumbnail(picture).size_full().object_cover()),
        ),
        None => frame,
    };
    // The caption is part of what's clicked, not just the picture.
    div()
        .id(format!("preview-card-{slot}-{ix}"))
        .flex_col()
        .gap(4.)
        .w(THUMB_W)
        .tooltip(short(file.caption.as_deref().unwrap_or(name), TOOLTIP_MAX))
        .when(opens, |d| d.cursor_pointer().on_click(format!("preview-card:{slot}|{ix}")))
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
    hal_sdk::path::file_name(path)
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
    fn a_remote_card_draws_only_the_pictures_its_computer_sent() {
        // a.png and c.png came; b.pdf (not a picture) didn't.
        let words = words_of(
            r#"{"args": ["call", "preview", "show", "--title", "Report", "a.png",
                "--caption", "The PDF", "b.pdf", "--caption", "Light", "c.png"]}"#,
        );
        let show = preview_call(&words).unwrap();
        let meta = [
            (format!("{PICTURE_META}2"), "remote:0123456789abcdef:image/t1/f:c".to_owned()),
            (format!("{PICTURE_META}0"), "remote:0123456789abcdef:image/t1/f:a".to_owned()),
            ("hal.divider".to_owned(), String::new()),
        ];
        let pictures = remote_pictures(show.files.len(), &meta);
        let card = Card { show: show.clone(), remote: Some(pictures.clone()) };
        assert_eq!(card.picture(0), Some("remote:0123456789abcdef:image/t1/f:a"));
        assert_eq!(card.picture(1), None, "the PDF shows its name");
        assert_eq!(card.picture(2), Some("remote:0123456789abcdef:image/t1/f:c"));
        // Only what opens something is drawn as clickable.
        assert!(card.opens(None) && card.opens(Some(0)) && card.opens(Some(2)));
        assert!(!card.opens(Some(1)));
        // Its paths are the other computer's: never drawn from here.
        assert_eq!(heading(&card.show), "Report");
        // Reopened with the handles only, at the picture clicked.
        assert_eq!(
            remote_reopen_args(&show, &pictures, Some(2)).unwrap(),
            [
                "1",
                "--title",
                "Report",
                "remote:0123456789abcdef:image/t1/f:a",
                "--caption",
                "Light",
                "remote:0123456789abcdef:image/t1/f:c"
            ]
        );
        assert_eq!(remote_reopen_args(&show, &pictures, Some(0)).unwrap()[0], "0");
        assert_eq!(remote_reopen_args(&show, &pictures, None).unwrap()[0], "0");
        // A click on the PDF opens nothing, not another file.
        assert!(remote_reopen_args(&show, &pictures, Some(1)).is_none());
        assert!(remote_reopen_args(&show, &pictures, Some(9)).is_none());
    }

    #[test]
    fn a_remote_pdf_its_computer_sent_opens_in_the_preview() {
        let words = words_of(
            r#"{"args": ["call", "preview", "show", "a.png", "--caption", "The PDF", "b.pdf"]}"#,
        );
        let show = preview_call(&words).unwrap();
        let pdf = "remote:0123456789abcdef:document/d:00ab";
        let meta = [
            (format!("{PICTURE_META}0"), "remote:0123456789abcdef:image/t1/f:a".to_owned()),
            (format!("{PICTURE_META}1"), pdf.to_owned()),
        ];
        let pictures = remote_pictures(show.files.len(), &meta);
        let card = Card { show: show.clone(), remote: Some(pictures.clone()) };
        assert!(card.opens(Some(1)), "the PDF's tile is clickable");
        assert!(hal_sdk::remote::is_document(card.picture(1).unwrap()));
        assert_eq!(
            remote_reopen_args(&show, &pictures, Some(1)).unwrap(),
            ["1", "remote:0123456789abcdef:image/t1/f:a", "--caption", "The PDF", pdf]
        );
    }

    #[test]
    fn a_remote_card_without_pictures_shows_names_and_opens_nothing() {
        // An older computer, or a set of PDFs: nothing sent.
        let show = preview_call(&words_of(r#"{"args": ["call", "preview", "show", "/s/a.png"]}"#))
            .unwrap();
        let pictures = remote_pictures(show.files.len(), &[]);
        let card = Card { show: show.clone(), remote: Some(pictures.clone()) };
        assert_eq!(card.picture(0), None);
        assert!(!card.opens(None) && !card.opens(Some(0)));
        assert!(remote_reopen_args(&show, &pictures, None).is_none());
        // A local card draws its own pictures by path.
        let local = Card { show, remote: None };
        assert_eq!(local.picture(0), Some("/s/a.png"));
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
