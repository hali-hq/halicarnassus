//! Calls of the `hal` tool (`mcp__hal__hal`), drawn as what they do rather
//! than as an MCP call with a JSON list: **Halicarnassus · Tasks · list**,
//! **Halicarnassus · Thread · send d7faea42**, **Halicarnassus · Build ·
//! hal.layouts**, with the rest of the words after it. Any plugin method is
//! "Halicarnassus · <Plugin> · <method>". Every row has the app icon and the
//! app's name first, so it reads as the app's own command, not a built-in tool.
//!
//! One implementation for every app that draws these rows: the Mac's
//! conversation plugin (as `hal_sdk::hal_call`) and the phone apps' core.
//! Each reads the words out of the tool's input with its own JSON parser and
//! says how to name a plugin; the rest is here.
//!
//! It also reads what `hal call preview show` was asked to show
//! ([`preview_show`]): the preview itself, its transcript card, the host's
//! phone conversion and the phones read those words the same way.

pub mod sent;

/// The tool's name as Claude Code reports it.
pub const TOOL: &str = "mcp__hal__hal";

/// What every call's title starts with.
pub const APP: &str = "Halicarnassus";

/// The `item-meta` key, followed by a file's place among the call's files
/// ([`preview_show`]'s), whose value is the handle of the picture another
/// computer sent with its `preview show` call: what the call's card draws.
pub const PICTURE_META: &str = "hal.remote-picture:";

/// How a call reads in its row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HalCall {
    /// "Halicarnassus · Thread · send d7faea42".
    pub title: String,
    /// The words the title doesn't show: options, a message's text.
    pub detail: String,
}

/// A subagent's report as an Agent or Task call's row draws it (markdown):
/// without Claude Code's hand-back frame (the preamble up to "The report
/// follows:", the `agentId:` footer, the `<usage>` block) and without its
/// common indentation. The Mac's row and the phones' read it the same way.
pub fn agent_report(content: &str) -> String {
    let body = content.split_once("The report follows:").map_or(content, |(_, rest)| rest);
    let body = body.split("\nagentId:").next().unwrap_or(body);
    let body = body.split("\n<usage>").next().unwrap_or(body);
    let lines: Vec<&str> = body.lines().collect();
    let indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    lines
        .iter()
        .map(|l| l.get(indent..).unwrap_or_else(|| l.trim_start()))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

/// The command's words from the host's one-line summary (`hal call tasks
/// list`), for calls whose input isn't there (subagent steps) or won't parse
/// (cut short). Quoted words come out split, which only touches the detail.
pub fn words_from_summary(summary: &str) -> Vec<String> {
    let mut words = summary.split_whitespace();
    let first = words.next();
    first.filter(|w| *w != "hal").into_iter().chain(words).map(str::to_owned).collect()
}

/// The whole command, as the CLI would take it, for the expanded row.
pub fn command_line(words: &[String]) -> String {
    let quoted = words.iter().map(|w| {
        let plain =
            !w.is_empty() && w.chars().all(|c| c.is_alphanumeric() || "-_./:=@,+%{}".contains(c));
        if plain { w.clone() } else { format!("'{}'", w.replace('\'', "'\\''")) }
    });
    std::iter::once("hal".to_owned()).chain(quoted).collect::<Vec<_>>().join(" ")
}

/// `thread` subcommands whose first word after them is a thread.
const TAKES_A_THREAD: &[&str] =
    &["send", "show", "wait", "fork", "rename", "archive", "unarchive", "delete", "rm"];

/// Describe `hal <words…>`. `plugin_name` gives a plugin's name from what
/// `call` was given (an id or its last part); without one, the id's last
/// part, capitalized, stands in.
pub fn describe(words: &[String], plugin_name: &dyn Fn(&str) -> Option<String>) -> HalCall {
    let word = |i: usize| words.get(i).map(String::as_str);
    let rest = |i: usize| words.get(i..).unwrap_or_default().join(" ");
    match (word(0), word(1)) {
        (Some("call"), Some(plugin)) => {
            let name = plugin_name(plugin)
                .unwrap_or_else(|| capitalize(plugin.rsplit('.').next().unwrap_or(plugin)));
            match word(2) {
                Some(method @ ("show" | "show-at")) if is_preview(plugin) => {
                    match preview_show(method, words.get(3..).unwrap_or_default()) {
                        Ok(show) => call(&format!("{name} · show"), &show.about()),
                        Err(_) => call(&format!("{name} · {method}"), &rest(3)),
                    }
                }
                Some(method) => call(&format!("{name} · {method}"), &rest(3)),
                None => call(&name, ""),
            }
        }
        (Some("thread"), Some(sub)) => {
            let sub = match sub {
                "ls" => "list",
                "rm" => "delete",
                sub => sub,
            };
            // The thread it's about, if any: its first word that isn't an option.
            let target = TAKES_A_THREAD
                .contains(&sub)
                .then(|| words[2..].iter().position(|w| !w.starts_with('-')).map(|i| i + 2))
                .flatten();
            match target {
                Some(at) => {
                    let others: Vec<&str> = words[2..]
                        .iter()
                        .enumerate()
                        .filter(|&(i, w)| i + 2 != at && w != "--")
                        .map(|(_, w)| w.as_str())
                        .collect();
                    call(&format!("Thread · {sub} {}", short_id(&words[at])), &others.join(" "))
                }
                None => call(&format!("Thread · {sub}"), &rest(2)),
            }
        }
        (Some(command), target) => {
            let title = command_title(command);
            match target.filter(|t| !t.starts_with('-')) {
                Some(target) => call(&format!("{title} · {target}"), &rest(2)),
                None => call(&title, &rest(1)),
            }
        }
        (None, _) => HalCall { title: APP.to_owned(), detail: String::new() },
    }
}

/// Whether `hal call <given>` means the plugin `id`: `given` is its id or
/// the id's last part ("tasks" for "halicarnassus.tasks"). `hal call` takes
/// the first plugin that matches; `describe`'s callers do the same.
pub fn plugin_matches(id: &str, given: &str) -> bool {
    id == given || id.rsplit('.').next() == Some(given)
}

/// Whether `hal call <given>` names the preview (`preview`, `hal.preview`).
pub fn is_preview(given: &str) -> bool {
    plugin_matches(PREVIEW, given)
}

/// The preview's plugin id.
pub const PREVIEW: &str = "hal.preview";

/// What `hal call preview show` (or `show-at`) was asked to show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreviewShow {
    /// What the whole set is (`--title`).
    pub title: Option<String>,
    /// The files, in order, each with its caption.
    pub files: Vec<PreviewFile>,
    /// The file to start at: `show-at`'s index, 0 for `show`. Not checked
    /// against `files`: the preview clamps it.
    pub start: usize,
}

/// One file of a [`PreviewShow`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewFile {
    /// As given: relative paths are the caller's to resolve.
    pub path: String,
    /// What it shows and what to look at (`--caption` before it).
    pub caption: Option<String>,
}

impl PreviewShow {
    /// One line about it: the title, else the captions joined " · ", else
    /// the files' names.
    pub fn about(&self) -> String {
        if let Some(title) = &self.title {
            return title.clone();
        }
        let captions: Vec<&str> = self.files.iter().filter_map(|f| f.caption.as_deref()).collect();
        if !captions.is_empty() {
            return captions.join(" · ");
        }
        self.files.iter().map(|f| file_name(&f.path)).collect::<Vec<_>>().join(" · ")
    }

    /// Whether the agent said anything about it: a title or a caption.
    pub fn is_described(&self) -> bool {
        self.title.is_some() || self.files.iter().any(|f| f.caption.is_some())
    }
}

/// How `show` and `show-at` are written, for errors.
pub const PREVIEW_USAGE: &str = "show [--title <t>] [--caption <c>] <path> [--caption <c>] <path>…, \
     or show-at <n> followed by the same";

/// Read `hal call preview <method> <args…>`, where `method` is `show` or
/// `show-at`:
///
/// ```text
/// show    [--title <t>] [--caption <c>] <path> [--caption <c>] <path> …
/// show-at <n> [same as above]
/// ```
///
/// `--title` names the set (once). `--caption` is for the path right after
/// it. `--` ends the options: every word after it is a path. Blank titles
/// and captions count as none. Paths come back as given, but blank ones are
/// dropped with their captions, and `start` counts only the files kept.
pub fn preview_show(method: &str, args: &[String]) -> Result<PreviewShow, String> {
    let (start, words) = match method {
        "show" => (0, args),
        "show-at" => {
            let (first, rest) = args
                .split_first()
                .ok_or_else(|| format!("Name where to start: {PREVIEW_USAGE}."))?;
            // Why it isn't a number ("invalid digit") says less than this.
            let Ok(start) = first.trim().parse::<usize>() else {
                return Err(format!("\"{first}\" isn't an index (0, 1, …): {PREVIEW_USAGE}."));
            };
            (start, rest)
        }
        _ => return Err(format!("\"{method}\" isn't show or show-at.")),
    };
    let text = |word: &String| Some(word.trim().to_owned()).filter(|t| !t.is_empty());
    // An option's value: the next word, unless it's an option itself (a
    // value forgotten, more likely than a title starting "--").
    let value = |next: Option<&String>, flag: &str, what: &str| match next {
        Some(word) if !OPTIONS.contains(&word.as_str()) => Ok(text(word)),
        _ => Err(format!("{flag} needs the {what} after it.")),
    };
    let mut show = PreviewShow { start, ..PreviewShow::default() };
    let mut titled = false;
    let mut caption: Option<Option<String>> = None;
    // Paths so far, blank ones included: `start` counts those.
    let mut given = 0;
    let mut options = true;
    let mut words = words.iter();
    while let Some(word) = words.next() {
        if !(options && word.starts_with("--")) {
            let caption = caption.take().flatten();
            // A blank path names nothing: it goes, with its caption, and
            // the start moves with the files after it.
            if word.trim().is_empty() {
                if given < start {
                    show.start -= 1;
                }
            } else {
                show.files.push(PreviewFile { path: word.clone(), caption });
            }
            given += 1;
            continue;
        }
        match word.as_str() {
            "--" => options = false,
            "--title" => {
                let title = value(words.next(), "--title", "title")?;
                if std::mem::replace(&mut titled, true) {
                    return Err("--title is given twice: the set has one title.".into());
                }
                show.title = title;
            }
            "--caption" => {
                let text = value(words.next(), "--caption", "caption")?;
                if caption.is_some() {
                    return Err(
                        "Two --caption in a row: each is for the path right after it.".into()
                    );
                }
                caption = Some(text);
            }
            other => {
                return Err(format!(
                    "Unknown option \"{other}\": show takes --title <t>, --caption <c> (for the \
                     path after it) and -- (only paths after it)."
                ));
            }
        }
    }
    if caption.is_some() {
        return Err("--caption has no path after it: it's for the path right after it.".into());
    }
    Ok(show)
}

/// The words `show` takes as options.
const OPTIONS: [&str; 3] = ["--title", "--caption", "--"];

/// A path's last part ("a.png" for "/tmp/shots/a.png").
pub fn file_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

/// A row titled "Halicarnassus · `title`".
fn call(title: &str, detail: &str) -> HalCall {
    HalCall {
        title: format!("{APP} · {}", one_line(title, TITLE_MAX)),
        detail: one_line(detail, DETAIL_MAX),
    }
}

/// Characters a row shows of its title: words are any text, and the row has
/// one line.
pub const TITLE_MAX: usize = 80;
/// Characters a row shows of its detail (a whole message, for `thread send`).
pub const DETAIL_MAX: usize = 200;

/// `text` on one line, cut to `max` characters.
fn one_line(text: &str, max: usize) -> String {
    let mut line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((cut, _)) = line.char_indices().nth(max) {
        line.truncate(cut);
        line.push('…');
    }
    line
}

/// A command's name in a row: the command, capitalized, but for a few.
fn command_title(command: &str) -> String {
    let title = match command {
        "new" => "New plugin",
        "whoami" => "Who am I",
        "help" | "--help" | "-h" => "Help",
        "ui" => "UI",
        _ => return capitalize(command),
    };
    title.to_owned()
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// A thread's full id cut to the 8 characters `thread list` shows.
pub fn short_id(id: &str) -> &str {
    let bare = id.strip_prefix("thread:").unwrap_or(id);
    let full = bare.len() == 36 && bare.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    if full { bare.get(..8).unwrap_or(bare) } else { id }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(words: &str) -> Vec<String> {
        words.split(' ').map(str::to_owned).collect()
    }

    fn names(plugin: &str) -> Option<String> {
        (plugin == "tasks" || plugin == "halicarnassus.tasks").then(|| "Tasks".to_owned())
    }

    /// The row's title after the app's name, which every one starts with,
    /// and its detail.
    fn row(words: &str) -> (String, String) {
        let call = describe(&w(words), &names);
        let title = call.title.strip_prefix("Halicarnassus · ").expect("the app's name first");
        (title.to_owned(), call.detail)
    }

    #[test]
    fn plugins_match_by_id_or_its_last_part() {
        assert!(plugin_matches("halicarnassus.tasks", "tasks"));
        assert!(plugin_matches("halicarnassus.tasks", "halicarnassus.tasks"));
        assert!(plugin_matches("tasks", "tasks"));
        assert!(!plugin_matches("halicarnassus.tasks", "halicarnassus"));
        assert!(!plugin_matches("halicarnassus.tasks", "task"));
    }

    #[test]
    fn every_row_names_the_app() {
        assert_eq!(describe(&w("help"), &names).title, "Halicarnassus · Help");
        assert_eq!(describe(&w("log -n 200"), &names).title, "Halicarnassus · Log");
        assert_eq!(describe(&w("call tasks list"), &names).title, "Halicarnassus · Tasks · list");
        assert_eq!(describe(&[], &names).title, "Halicarnassus");
    }

    #[test]
    fn plugin_methods_read_as_plugin_and_method() {
        assert_eq!(
            row("call tasks list --sort size"),
            ("Tasks · list".into(), "--sort size".into())
        );
        assert_eq!(row("call halicarnassus.tasks show T-1"), ("Tasks · show".into(), "T-1".into()));
        assert_eq!(row("call me.clock now"), ("Clock · now".into(), String::new()));
        assert_eq!(row("call tasks").0, "Tasks");
    }

    #[test]
    fn thread_commands_name_their_thread() {
        let full = "d7faea42-0000-4000-8000-000000000000";
        assert_eq!(
            row(&format!("thread send {full} --queue all done")),
            ("Thread · send d7faea42".into(), "--queue all done".into())
        );
        assert_eq!(row("thread send --queue d7fa -- --x").0, "Thread · send d7fa");
        assert_eq!(row("thread send --queue d7fa -- --x").1, "--queue --x");
        assert_eq!(row("thread rm ab12").0, "Thread · delete ab12");
        assert_eq!(row("thread ls"), ("Thread · list".into(), String::new()));
        assert_eq!(row("thread new --title W go").0, "Thread · new");
        assert_eq!(row("thread new --title W go").1, "--title W go");
    }

    #[test]
    fn other_commands_read_as_command_and_target() {
        assert_eq!(row("build hal.layouts"), ("Build · hal.layouts".into(), String::new()));
        assert_eq!(
            row("open file:/a.rs --beside"),
            ("Open · file:/a.rs".into(), "--beside".into())
        );
        assert_eq!(row("whoami").0, "Who am I");
        assert_eq!(row("new my-panel").0, "New plugin · my-panel");
        assert_eq!(row("ui --text"), ("UI".into(), "--text".into()));
        assert_eq!(row("log -n 200"), ("Log".into(), "-n 200".into()));
        assert_eq!(row("mouse click 10 20"), ("Mouse · click".into(), "10 20".into()));
    }

    #[test]
    fn rows_stay_on_one_short_line() {
        let long = "word ".repeat(100);
        let words =
            vec!["thread".into(), "send".into(), "ab".into(), format!("first\nsecond {long}")];
        let call = describe(&words, &names);
        assert!(call.detail.starts_with("first second word"));
        assert_eq!(call.detail.chars().count(), DETAIL_MAX + 1);
        assert!(call.detail.ends_with('…'));
        let call = describe(&["build".into(), "x".repeat(500)], &names);
        assert_eq!(call.title.chars().count(), "Halicarnassus · ".chars().count() + TITLE_MAX + 1);
    }

    fn show(method: &str, args: &[&str]) -> Result<PreviewShow, String> {
        preview_show(method, &args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>())
    }

    fn file(path: &str, caption: Option<&str>) -> PreviewFile {
        PreviewFile { path: path.into(), caption: caption.map(Into::into) }
    }

    #[test]
    fn preview_shows_read_plain_paths_as_before() {
        let plain = show("show", &["a.png", "/b/c.png"]).unwrap();
        assert_eq!(
            plain,
            PreviewShow {
                title: None,
                files: vec![file("a.png", None), file("/b/c.png", None)],
                start: 0
            }
        );
        assert!(!plain.is_described());
        let at = show("show-at", &["2", "/a.png", "/b.png"]).unwrap();
        assert_eq!((at.start, at.files.len()), (2, 2));
        // A JSON number arrives as its word.
        assert_eq!(show("show-at", &[" 1 ", "/a.png"]).unwrap().start, 1);
        assert!(show("show", &[]).unwrap().files.is_empty());
    }

    #[test]
    fn preview_shows_take_a_title_and_captions_anywhere() {
        let set = show(
            "show",
            &[
                "--caption",
                "Tabs, dark",
                "a.png",
                "b.png",
                "--title",
                "Tab bar",
                "--caption",
                "Empty",
                "c.png",
            ],
        )
        .unwrap();
        assert_eq!(set.title.as_deref(), Some("Tab bar"));
        assert_eq!(
            set.files,
            [file("a.png", Some("Tabs, dark")), file("b.png", None), file("c.png", Some("Empty"))]
        );
        assert!(set.is_described());
        // Title last, after the paths.
        let last = show("show", &["a.png", "--title", "T"]).unwrap();
        assert_eq!((last.title.as_deref(), last.files.len()), (Some("T"), 1));
        // show-at: the index first, then the same.
        let at =
            show("show-at", &["1", "--title", "T", "--caption", "x", "/a.png", "/b.png"]).unwrap();
        assert_eq!(at.start, 1);
        assert_eq!(at.files, [file("/a.png", Some("x")), file("/b.png", None)]);
        // Blank ones count as none, and text is trimmed.
        let blank =
            show("show", &["--title", " ", "--caption", "", "a.png", "--caption", " y ", "b"])
                .unwrap();
        assert_eq!(blank.title, None);
        assert_eq!(blank.files, [file("a.png", None), file("b", Some("y"))]);
    }

    #[test]
    fn preview_shows_drop_blank_paths_and_keep_the_start_on_its_file() {
        // Index 1 was a.png: still a.png once the blank before it goes.
        let at = show("show-at", &["1", "", "a.png", "b.png"]).unwrap();
        assert_eq!((at.start, at.files), (0, vec![file("a.png", None), file("b.png", None)]));
        // A blank after the start doesn't move it; its caption goes with it.
        let at = show("show-at", &["1", "a.png", "b.png", "--caption", "x", " ", "c.png"]).unwrap();
        assert_eq!(at.start, 1);
        assert_eq!(at.files, [file("a.png", None), file("b.png", None), file("c.png", None)]);
        // Two blanks before, one after.
        let at = show("show-at", &["3", "", "a", " ", "b", "", "c"]).unwrap();
        assert_eq!((at.start, at.files.len()), (1, 3));
        assert!(show("show", &[" ", ""]).unwrap().files.is_empty());
    }

    #[test]
    fn preview_shows_end_options_with_a_double_dash() {
        let set = show("show", &["--caption", "odd", "--", "--weird.png", "--title"]).unwrap();
        assert_eq!(set.files, [file("--weird.png", Some("odd")), file("--title", None)]);
        assert_eq!(set.title, None);
        // Words that start with one dash are paths.
        assert_eq!(show("show", &["-a.png"]).unwrap().files, [file("-a.png", None)]);
    }

    #[test]
    fn preview_shows_refuse_what_they_cant_read() {
        let err = |method: &str, args: &[&str]| show(method, args).unwrap_err();
        assert!(err("show", &["--title", "a", "--title", "b", "x.png"]).contains("twice"));
        assert!(err("show", &["a.png", "--caption", "dangling"]).contains("no path after"));
        assert!(err("show", &["--caption", "a", "--caption", "b", "x.png"]).contains("in a row"));
        assert!(err("show", &["--caption"]).contains("needs"));
        assert!(err("show", &["a.png", "--title"]).contains("needs"));
        // A value forgotten: the next option isn't taken as it.
        assert!(err("show", &["--title", "--caption", "x", "a.png"]).contains("--title needs"));
        assert!(err("show", &["--caption", "--title", "T", "a.png"]).contains("--caption needs"));
        assert!(err("show", &["--caption", "--", "a.png"]).contains("--caption needs"));
        assert!(err("show", &["--title", "--title", "a.png"]).contains("--title needs"));
        // Once, even if the first was blank.
        assert!(err("show", &["--title", " ", "--title", "T", "a.png"]).contains("twice"));
        let unknown = err("show", &["--captions", "x", "a.png"]);
        assert!(unknown.contains("--captions") && unknown.contains("--title"), "{unknown}");
        assert!(err("show-at", &[]).contains("where to start"));
        assert!(err("show-at", &["a.png"]).contains("isn't an index"));
        assert!(err("show-at", &["-1", "a.png"]).contains("isn't an index"));
        assert!(err("close", &[]).contains("show or show-at"));
    }

    #[test]
    fn preview_names_match() {
        assert!(is_preview("preview"));
        assert!(is_preview("hal.preview"));
        assert!(!is_preview("previews"));
        assert!(!is_preview("me.preview2"));
    }

    #[test]
    fn preview_rows_say_what_they_show() {
        let names = |p: &str| is_preview(p).then(|| "Preview".to_owned());
        let row = |words: &str| {
            let call = describe(&w(words), &names);
            (call.title.strip_prefix("Halicarnassus · ").unwrap().to_owned(), call.detail)
        };
        assert_eq!(
            row("call preview show --title Tabs --caption dark /a.png /b.png"),
            ("Preview · show".into(), "Tabs".into())
        );
        assert_eq!(
            row("call hal.preview show-at 1 --caption dark /a.png --caption light b.png"),
            ("Preview · show".into(), "dark · light".into())
        );
        assert_eq!(
            row("call preview show /x/a.png b.png"),
            ("Preview · show".into(), "a.png · b.png".into())
        );
        // What doesn't parse reads as any call; other methods too.
        assert_eq!(
            row("call preview show --bogus a.png"),
            ("Preview · show".into(), "--bogus a.png".into())
        );
        assert_eq!(row("call preview show-at x a.png").0, "Preview · show-at");
        assert_eq!(row("call preview close"), ("Preview · close".into(), String::new()));
    }

    #[test]
    fn agent_reports_lose_their_frame() {
        let raw =
            "Done. The report follows:\n\n    ## Found\n    - a\n\nagentId: x1\n<usage>9</usage>";
        assert_eq!(agent_report(raw), "## Found\n- a");
        assert_eq!(agent_report("  plain\n  text"), "plain\ntext");
    }

    #[test]
    fn reads_the_summary_and_writes_the_command_line() {
        assert_eq!(words_from_summary("hal thread list"), w("thread list"));
        assert_eq!(command_line(&w("thread send ab")), "hal thread send ab");
        assert_eq!(command_line(&["keys".into(), "it's".into()]), "hal keys 'it'\\''s'");
    }
}
