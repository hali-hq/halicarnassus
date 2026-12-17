//! Quiet mode: the transcript shows its last turn, with a line for each
//! earlier turn above it, out of view until the user scrolls up. A line opens
//! its turn in place.
//!
//! On or off for every thread (Settings › Layout › Conversation), and for one
//! thread with its header's button, which wins until it's changed back. This
//! only picks the transcript's rows. The host is asked for one thing: that the
//! rows from the last turn on fill the pane (`host::set_list_fill`).

use std::{collections::BTreeMap, ops::Range};

use hal_sdk::*;

use crate::groups::Row;

/// The setting, for Settings' search, and its key in the plugin's store.
pub const SETTING: &str = "quiet-mode";
/// The threads with a choice of their own, in the plugin's store: a line
/// each, `1 <thread>` (quiet) or `0 <thread>`.
const THREADS: &str = "quiet-mode-threads";
/// The setting's switch was clicked.
pub const ALL: &str = "quiet-all";
/// The command, and `quiet:<thread>` from the thread's header.
pub const THREAD: &str = "quiet";
/// `quiet-turn:<thread>|<the turn's first item>`: open or close its line.
pub const TURN: &str = "quiet-turn";
/// `quiet-earlier:<view>`: scroll up to the lines.
pub const EARLIER: &str = "quiet-earlier";
/// A turn's line, after `<thread>|`: see [`TurnLine`].
const TURN_KEY: &str = "t:";
/// The "N earlier turns" row, after `<thread>|`: `q:<last item above>:<N>`.
const EARLIER_KEY: &str = "q:";
/// How many lines [`EARLIER`] scrolls up to at most.
pub const LINES_SHOWN: u32 = 12;

const ICON: &str = "hal.conversation/quiet";
/// Lines of text, the earlier ones dotted.
const ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M5 5h.01M10 5h.01M15 5h.01M20 5h.01M5 10h.01M10 10h.01M15 10h.01M20 10h.01M4 15h16M4 20h11"/></svg>"#;

/// Where quiet mode is on.
#[derive(Debug, Default, PartialEq)]
pub struct Quiet {
    all: bool,
    /// Threads whose choice differs from `all` when it was made.
    threads: BTreeMap<String, bool>,
}

impl Quiet {
    pub fn load() -> Self {
        if let Err(err) = register_icon("quiet", ICON_SVG) {
            host::log(&format!("quiet icon: {err}"));
        }
        Quiet {
            all: host::kv_get(SETTING).as_deref() == Some("on"),
            threads: parse_threads(&host::kv_get(THREADS).unwrap_or_default()),
        }
    }

    /// On in every thread, without the plugin's store.
    #[cfg(test)]
    pub fn everywhere() -> Self {
        Quiet { all: true, ..Quiet::default() }
    }

    pub fn all(&self) -> bool {
        self.all
    }

    pub fn is_on(&self, thread: &str) -> bool {
        self.threads.get(thread).copied().unwrap_or(self.all)
    }

    /// Whether `thread` goes by the setting.
    pub fn follows_setting(&self, thread: &str) -> bool {
        !self.threads.contains_key(thread)
    }

    pub fn toggle_all(&mut self) {
        self.all = !self.all;
        host::kv_set(SETTING, Some(if self.all { "on" } else { "off" }));
    }

    pub fn toggle(&mut self, thread: &str) {
        self.flip(thread);
        self.save_threads();
    }

    /// Back to what the setting says is no choice of its own.
    fn flip(&mut self, thread: &str) {
        let on = !self.is_on(thread);
        if on == self.all {
            self.threads.remove(thread);
        } else {
            self.threads.insert(thread.to_owned(), on);
        }
    }

    pub fn forget(&mut self, thread: &str) {
        if self.threads.remove(thread).is_some() {
            self.save_threads();
        }
    }

    fn save_threads(&self) {
        let lines = threads_text(&self.threads);
        host::kv_set(THREADS, Some(lines.as_str()).filter(|l| !l.is_empty()));
    }
}

fn parse_threads(text: &str) -> BTreeMap<String, bool> {
    text.lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(on, thread)| (thread.to_owned(), on == "1"))
        .collect()
}

fn threads_text(threads: &BTreeMap<String, bool>) -> String {
    let lines: Vec<String> =
        threads.iter().map(|(thread, on)| format!("{} {thread}", u8::from(*on))).collect();
    lines.join("\n")
}

/// What an item is to the turns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// A message that can start a turn (an automatic compact doesn't).
    Message,
    /// A turn's end.
    End,
    Other,
}

/// The turns in items that are `parts`, in order, every item in one. A turn
/// starts at the first message after the last one's end, so a message sent
/// while the agent works is part of the turn under way.
pub fn turns(parts: impl IntoIterator<Item = Part>) -> Vec<Range<usize>> {
    let mut turns: Vec<Range<usize>> = Vec::new();
    let mut ended = false;
    for (ix, part) in parts.into_iter().enumerate() {
        match turns.last_mut() {
            Some(turn) if !(ended && part == Part::Message) => turn.end = ix + 1,
            _ => {
                turns.push(ix..ix + 1);
                ended = false;
            }
        }
        ended |= part == Part::End;
    }
    turns
}

/// An earlier turn's line in the transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Turn {
    pub items: Range<usize>,
    /// Its first message, if it has one.
    pub prompt: Option<usize>,
    /// Tool calls in it.
    pub calls: usize,
    /// It ended with an error.
    pub failed: bool,
    /// Something in it waits for the user, so its rows show.
    pub waiting: bool,
}

/// The turn that holds item `at`, if it can be a line: not the last one.
pub fn earlier_turn(turns: &[Turn], at: usize) -> Option<&Turn> {
    let (_, earlier) = turns.split_last()?;
    earlier.iter().find(|turn| turn.items.contains(&at))
}

/// `rows` with the turns before item `whole` as lines, the rows of those that
/// are `open` or waiting under theirs, then how many there are. As they are
/// when no turn comes before.
pub fn rows(
    rows: Vec<Row>,
    turns: impl IntoIterator<Item = Turn>,
    whole: usize,
    open: impl Fn(&Turn) -> bool,
) -> Vec<Row> {
    let mut left = rows.into_iter().peekable();
    let mut out = Vec::new();
    let mut count = 0;
    for turn in turns.into_iter().take_while(|t| t.items.start < whole) {
        count += 1;
        let (end, folded) = (turn.items.end, !turn.waiting && !open(&turn));
        out.push(Row::Turn { turn, folded });
        while let Some(row) = left.next_if(|row| row.first_item().is_some_and(|ix| ix < end)) {
            if !folded {
                out.push(row);
            }
        }
    }
    if count > 0 {
        out.push(Row::Earlier { turns: count, above: whole - 1 });
    }
    out.extend(left);
    out
}

/// The key of a turn's line, after `<thread>|`. Its first and last items say
/// what it covers, for what's read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TurnLine {
    pub first: u64,
    last: u64,
    prompt: Option<u64>,
    calls: usize,
    failed: bool,
    pub folded: bool,
}

impl TurnLine {
    pub fn new(turn: &Turn, folded: bool, items: &[ItemKey]) -> Self {
        TurnLine {
            first: items[turn.items.start].id,
            last: items[turn.items.end - 1].id,
            prompt: turn.prompt.map(|ix| items[ix].id),
            calls: turn.calls,
            failed: turn.failed,
            folded,
        }
    }

    pub fn key(&self) -> String {
        let TurnLine { first, last, prompt, calls, failed, folded } = *self;
        let prompt = prompt.map(|id| id.to_string()).unwrap_or_default();
        let (failed, folded) = (u8::from(failed), u8::from(folded));
        format!("{TURN_KEY}{first}:{last}:{prompt}:{calls}:{failed}:{folded}")
    }

    pub fn parse(key: &str) -> Option<Self> {
        let key = key.strip_prefix(TURN_KEY)?.split('#').next()?;
        let mut fields = key.split(':');
        Some(TurnLine {
            first: fields.next()?.parse().ok()?,
            last: fields.next()?.parse().ok()?,
            prompt: fields.next()?.parse().ok(),
            calls: fields.next()?.parse().ok()?,
            failed: fields.next()? == "1",
            folded: fields.next()? == "1",
        })
    }
}

/// The key of the "N earlier turns" row, after `<thread>|`, under the item
/// `last`. 0 when how many isn't known yet.
pub fn earlier_key(last: u64, turns: usize) -> String {
    format!("{EARLIER_KEY}{last}:{turns}")
}

fn parse_earlier(key: &str) -> Option<(u64, usize)> {
    let (last, turns) = key.strip_prefix(EARLIER_KEY)?.split('#').next()?.split_once(':')?;
    Some((last.parse().ok()?, turns.parse().ok()?))
}

/// The items before this one are read once the row keyed `key` was seen, if
/// it's one of quiet mode's: a closed line covers its turn.
pub fn read_before(key: &str) -> Option<u64> {
    if let Some(line) = TurnLine::parse(key) {
        return Some(if line.folded { line.last + 1 } else { line.first });
    }
    parse_earlier(key).map(|(last, _)| last + 1)
}

/// The row keyed `key` (after `<thread>|`), if it's one of quiet mode's.
pub fn row(view: u64, thread: &str, key: &str) -> Option<El> {
    if let Some(line) = TurnLine::parse(key) {
        return Some(turn_line(thread, line));
    }
    parse_earlier(key).map(|(_, turns)| earlier_row(view, turns))
}

fn turn_line(thread: &str, line: TurnLine) -> El {
    let TurnLine { first, prompt, calls, failed, folded, .. } = line;
    let sender = prompt.and_then(|id| host::item_sender(thread, id));
    let text_of = prompt.map(|id| match host::thread_item(thread, id) {
        Some(Item::User((message, files))) => title(&message, files.len()),
        _ => String::new(),
    });
    let at = prompt.and_then(|id| host::item_time(thread, id));
    let glyph = if folded { "chevron-right" } else { "chevron-down" };
    let from = sender.filter(|s| !s.is_user());
    div()
        .id(format!("quiet-turn-{thread}-{first}"))
        .flex_row()
        .items_center()
        .gap(8.)
        .px(8.)
        .py(6.)
        .rounded(6.)
        .text_sm()
        .text_color("text-muted")
        .hover(|s| s.bg("surface").text_color("text"))
        .on_click(action(TURN, format!("{thread}|{first}")))
        .child(icon(glyph).size(14.).flex_none().text_color("text-faint"))
        .when_some(from, |d, from| {
            d.child(
                div()
                    .flex_none()
                    .tooltip(format!("From {}", from.name))
                    .child(icon("bot").size(14.).text_color("accent")),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(text_of.unwrap_or_else(|| "Earlier messages".to_owned())),
        )
        .when(failed, |d| d.child(icon("x").size(14.).flex_none().text_color("danger")))
        .when(calls > 0, |d| d.child(faint(format!("{calls} call{}", crate::plural(calls)))))
        .when_some(at, |d, at| {
            d.child(faint(crate::time::when(at, host::now())).tooltip(crate::time::full(at)))
        })
}

fn faint(label: String) -> El {
    div().flex_none().text_xs().text_color("text-faint").child(label)
}

/// A turn's message on one line.
fn title(message: &str, files: usize) -> String {
    let message = crate::handback_report(message).unwrap_or_else(|| message.to_owned());
    let (body, _) = crate::split_thread_contexts(&message);
    let line = crate::landmarks::snippet(&body);
    match (line.is_empty(), files) {
        (false, _) => line,
        (true, 1) => "1 attachment".to_owned(),
        (true, n) if n > 1 => format!("{n} attachments"),
        _ => "Message".to_owned(),
    }
}

fn earlier_row(view: u64, turns: usize) -> El {
    let label = match turns {
        0 => "Earlier turns".to_owned(),
        n => format!("{n} earlier turn{}", crate::plural(n)),
    };
    div().flex_row().justify_center().child(
        div()
            .id(format!("quiet-earlier-{view}"))
            .flex_row()
            .items_center()
            .gap(6.)
            .px(10.)
            .py(3.)
            .rounded_full()
            .text_xs()
            .text_color("text-faint")
            .hover(|s| s.bg("surface").text_color("text-muted"))
            .on_click(action(EARLIER, view.to_string()))
            .child(icon("arrow-up").size(12.))
            .child(label),
    )
}

/// The button in a thread's header.
pub fn button(thread: &str, on: bool) -> El {
    let tip = if on {
        "Quiet mode is on: click to show every turn of this thread"
    } else {
        "Quiet mode: show only this thread's last turn, and the others as you scroll up"
    };
    icon_button(ICON)
        .id(format!("quiet-{thread}"))
        .tooltip(tip)
        .on_click(action(THREAD, thread))
        .when(on, |d| d.bg("accent-soft").text_color("accent"))
}

/// Settings › Layout › Conversation, under the width.
pub fn settings(on: bool, highlighted: bool) -> El {
    div()
        .flex_col()
        .gap(10.)
        .child(settings_heading("Quiet mode", highlighted))
        .child(
            text(
                "Conversations show only their last turn. Scroll up for a line per earlier turn, \
                 and click one to open it. The button in a thread's header turns this on or off \
                 for that thread alone.",
            )
            .text_xs()
            .text_color("text-muted"),
        )
        .child(ui::toggle("Show only the last turn", on, ALL))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Part::{End, Message, Other};

    fn turn(items: Range<usize>) -> Turn {
        Turn { prompt: Some(items.start), items, calls: 0, failed: false, waiting: false }
    }

    #[test]
    #[expect(clippy::single_range_in_vec_init, reason = "a list of one turn")]
    fn a_turn_starts_at_the_message_after_an_end() {
        assert_eq!(turns([Message, Other, End, Message, Other, End]), [0..3, 3..6]);
        // Sent while the agent works: the same turn.
        assert_eq!(turns([Message, Other, Message, Other, End]), [0..5]);
        // A notice, or a reply nobody asked for, stays with the turn it follows.
        assert_eq!(turns([Message, End, Other, Other, Message]), [0..4, 4..5]);
        // An automatic compact: not a message, but its turn ends too.
        assert_eq!(turns([Message, End, Other, End, Message]), [0..4, 4..5]);
        // What comes before the first message goes with it.
        assert_eq!(turns([Other, Message, End]), [0..3]);
        // A remote thread held from the middle of a turn.
        assert_eq!(turns([Other, End, Message, End]), [0..2, 2..4]);
        assert_eq!(turns([]), Vec::<Range<usize>>::new());
    }

    #[test]
    fn earlier_turns_are_lines_and_open_ones_keep_their_rows() {
        let all = || (0..6).map(Row::Item).collect::<Vec<_>>();
        let turns = || [turn(0..2), turn(2..4), turn(4..6)];
        let line = |ix: Range<usize>, folded| Row::Turn { turn: turn(ix), folded };
        assert_eq!(
            rows(all(), turns(), 4, |t| t.items.start == 2),
            [
                line(0..2, true),
                line(2..4, false),
                Row::Item(2),
                Row::Item(3),
                Row::Earlier { turns: 2, above: 3 },
                Row::Item(4),
                Row::Item(5),
            ]
        );
        // From the first turn on, there's nothing to hide.
        assert_eq!(rows(all(), turns(), 0, |_| false), all());
        // What waits for the user is never hidden.
        let waits = Turn { waiting: true, ..turn(0..2) };
        let shown = rows(all(), [waits], 2, |_| false);
        assert!(shown.contains(&Row::Item(0)) && shown.contains(&Row::Item(1)));
        assert_eq!(rows(Vec::new(), [], 0, |_| false), []);
    }

    #[test]
    fn a_folded_group_goes_with_its_turn() {
        let group = crate::groups::Group {
            items: 1..3,
            last_call: 2,
            count: 2,
            status: crate::groups::Call::Ok,
        };
        let all = vec![Row::Item(0), Row::Header { group, folded: true }, Row::Item(3)];
        assert_eq!(
            rows(all, [turn(0..3), turn(3..4)], 3, |_| false),
            [
                Row::Turn { turn: turn(0..3), folded: true },
                Row::Earlier { turns: 1, above: 2 },
                Row::Item(3)
            ]
        );
    }

    #[test]
    fn the_last_turn_is_never_one_to_open() {
        let turns = [turn(0..3), turn(3..6)];
        assert_eq!(earlier_turn(&turns, 2), Some(&turns[0]));
        assert_eq!(earlier_turn(&turns, 4), None);
        assert_eq!(earlier_turn(&[], 0), None);
    }

    #[test]
    fn line_keys_round_trip_and_say_what_was_read() {
        let items: Vec<ItemKey> = [3, 5, 9].map(|id| ItemKey { id, rev: 0 }).into();
        let one = Turn { items: 0..3, prompt: None, calls: 4, failed: true, waiting: false };
        for folded in [true, false] {
            let line = TurnLine::new(&one, folded, &items);
            assert_eq!(TurnLine::parse(&line.key()), Some(line));
            // With the column's width after it.
            assert_eq!(TurnLine::parse(&format!("{}#w2", line.key())), Some(line));
            assert_eq!(read_before(&line.key()), Some(if folded { 10 } else { 3 }));
        }
        assert_eq!(parse_earlier(&format!("{}#w1", earlier_key(9, 2))), Some((9, 2)));
        assert_eq!(read_before(&earlier_key(9, 2)), Some(10));
        for other in ["9@1", "g:1:2:2:ok:f", "end@9", "unread", "t:", "q:x"] {
            assert_eq!(read_before(other), None, "{other}");
        }
    }

    #[test]
    fn a_threads_choice_wins_until_its_the_settings() {
        let mut quiet = Quiet { all: true, ..Quiet::default() };
        assert!(quiet.is_on("a"));
        quiet.flip("a");
        assert!(!quiet.is_on("a") && quiet.is_on("b"));
        // The setting changes: the thread keeps its choice.
        quiet.all = false;
        assert!(!quiet.is_on("a") && !quiet.is_on("b"));
        quiet.all = true;
        quiet.flip("a");
        assert!(quiet.follows_setting("a"));
    }

    #[test]
    fn threads_choices_round_trip() {
        let threads: BTreeMap<String, bool> =
            [("a".to_owned(), true), ("remote:0123:b c".to_owned(), false)].into();
        assert_eq!(parse_threads(&threads_text(&threads)), threads);
        assert!(parse_threads("").is_empty());
        assert!(parse_threads("junk").is_empty());
    }
}
