//! Quiet mode: the transcript shows its last turn, with a line for each
//! earlier turn above it, out of view until the user scrolls up. A line opens
//! its turn in place. The turn the user answered stays whole over the one
//! their message starts, until their next message: they may still read it.
//! Turns that came since the user last read have their lines in view, right
//! above the last turn, with how each reply starts.
//!
//! The last turn is the last one the user started. A turn another thread
//! starts (a subthread's report, say) never takes the page: it's a line under
//! that one, so what the user reads stays put, and the back and forth between
//! agents stays out of the way. It shows whole only when it asks the user
//! something: a prompt, or a reply that ends on a question.
//!
//! Where it's on, a short update the agent writes between its calls folds in
//! with those calls ([`fold_updates`]), unless its own switch in Settings is
//! off: a turn of many small steps reads as its reply and a few groups.
//!
//! On (the default) or off for every thread (Settings › Layout › Conversation), and for one
//! thread with its header's button, which wins until it's changed back. This
//! only picks the transcript's rows. The host is asked for one thing: that the
//! rows from the last turn on fill the pane (`host::set_list_fill`).

use std::{collections::BTreeMap, ops::Range};

use hal_sdk::*;

use crate::groups::{Kind, Row};

/// The setting, for Settings' search, and its key in the plugin's store.
pub const SETTING: &str = "quiet-mode";
/// The threads with a choice of their own, in the plugin's store: a line
/// each, `1 <thread>` (quiet) or `0 <thread>`.
const THREADS: &str = "quiet-mode-threads";
/// The setting's switch was clicked.
pub const ALL: &str = "quiet-all";
/// Whether short updates fold with their calls where quiet mode is on: the
/// setting, for Settings' search, and its key in the plugin's store.
pub const UPDATES_SETTING: &str = "quiet-fold-updates";
/// Its switch was clicked.
pub const UPDATES: &str = "quiet-updates";
/// The longest update that folds, in characters: about two sentences.
const UPDATE_CHARS: usize = 200;
/// The command, and `quiet:<thread>` from the thread's header.
pub const THREAD: &str = "quiet";
/// `quiet-turn:<thread>|<the turn's first item>|<view>`: open or close its line.
pub const TURN: &str = "quiet-turn";
/// `quiet-earlier:<view>`: scroll up to the lines.
pub const EARLIER: &str = "quiet-earlier";
/// A turn's line, after `<thread>|`: see [`TurnLine`].
const TURN_KEY: &str = "t:";
/// The "N earlier turns" row, after `<thread>|`: see [`earlier_key`].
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
    /// Short updates fold with their calls, where quiet mode is on.
    updates: bool,
    /// Threads whose choice differs from `all` when it was made.
    threads: BTreeMap<String, bool>,
}

impl Quiet {
    pub fn load() -> Self {
        if let Err(err) = register_icon("quiet", ICON_SVG) {
            host::log(&format!("quiet icon: {err}"));
        }
        Quiet {
            all: host::kv_get(SETTING).as_deref() != Some("off"),
            updates: host::kv_get(UPDATES_SETTING).as_deref() != Some("off"),
            threads: parse_threads(&host::kv_get(THREADS).unwrap_or_default()),
        }
    }

    /// On in every thread, without the plugin's store.
    #[cfg(test)]
    pub fn everywhere() -> Self {
        Quiet { all: true, ..Quiet::default() }
    }

    /// [`Self::everywhere`], with short updates folding.
    #[cfg(test)]
    pub fn folding() -> Self {
        Quiet { all: true, updates: true, ..Quiet::default() }
    }

    pub fn is_on(&self, thread: &str) -> bool {
        self.threads.get(thread).copied().unwrap_or(self.all)
    }

    /// Whether short updates fold with their calls in `thread`: where quiet
    /// mode is on, unless their own switch is off.
    pub fn folds_updates(&self, thread: &str) -> bool {
        self.updates && self.is_on(thread)
    }

    pub fn toggle_updates(&mut self) {
        self.updates = !self.updates;
        host::kv_set(UPDATES_SETTING, Some(if self.updates { "on" } else { "off" }));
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
    /// A message of the user's own: it can start a turn (an automatic compact
    /// doesn't).
    Message,
    /// A message from another thread that this one doesn't work for: it can
    /// start a turn too, which isn't the user's then.
    Incoming,
    /// A turn's end.
    End,
    /// An error: it ends a turn that has no end of its own (one that never
    /// started, or whose process died), unless the agent works on after it.
    Error,
    /// What the agent does: replies, thoughts and calls.
    Work,
    Other,
}

/// The turns in items that are `parts`, in order, every item in one. A turn
/// starts at the first message after the last one's end, so a message sent
/// while the agent works is part of the turn under way.
pub fn turns(parts: impl IntoIterator<Item = Part>) -> Vec<Range<usize>> {
    let mut turns: Vec<Range<usize>> = Vec::new();
    let (mut ended, mut broke) = (false, false);
    for (ix, part) in parts.into_iter().enumerate() {
        let starts = matches!(part, Part::Message | Part::Incoming);
        match turns.last_mut() {
            Some(turn) if !((ended || broke) && starts) => turn.end = ix + 1,
            _ => {
                turns.push(ix..ix + 1);
                (ended, broke) = (false, false);
            }
        }
        match part {
            Part::End => ended = true,
            Part::Error => broke = true,
            Part::Work => broke = false,
            Part::Message | Part::Incoming | Part::Other => {}
        }
    }
    turns
}

/// Whether `reply` ends on a question: its last line of text does, emphasis
/// or a bracket after the "?" aside. The host says so of a thread's last turn
/// ("Asked you"); this says it of any turn, so one that asked stays open when
/// another comes after it.
pub fn asks(reply: &str) -> bool {
    let last = reply.lines().map(str::trim).rfind(|line| !line.is_empty());
    last.is_some_and(|line| line.trim_end_matches(['*', '_', ')', ']']).ends_with('?'))
}

/// What the agent says in an item, as far as folding updates goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    Nothing,
    /// A [`short_update`].
    Briefly,
    /// Any other text.
    More,
}

/// Whether `text` is short enough to fold with the calls around it: one
/// plain paragraph of at most [`UPDATE_CHARS`] characters that asks nothing.
/// A list, a table, a heading, a quote or a code block says more than "now
/// I'm doing this", whatever its length.
pub fn short_update(text: &str) -> bool {
    let text = text.trim();
    let structured = |line: &str| {
        let line = line.trim_start();
        let numbered = line.trim_start_matches(|c: char| c.is_ascii_digit());
        line.starts_with(['#', '|', '>'])
            || line.starts_with("```")
            || ["- ", "* ", "+ "].iter().any(|bullet| line.starts_with(bullet))
            || (numbered.len() < line.len()
                && [". ", ") "].iter().any(|mark| numbered.starts_with(mark)))
    };
    !text.is_empty()
        && text.chars().count() <= UPDATE_CHARS
        && !text.contains("\n\n")
        && !text.lines().any(structured)
        && !asks(text)
}

/// Marks the short updates in `kinds` that fold with the calls after them
/// ([`Kind::Update`]). One folds when a call comes next (thoughts aside) and
/// the agent says something more later in the same turn. So what it writes
/// now, what it says before a question card, and its reply stay whole.
/// `said` is what each item says, and `turns` are the items of each turn.
pub fn fold_updates(kinds: &mut [Kind], said: impl Fn(usize) -> Said, turns: &[Range<usize>]) {
    for turn in turns {
        let mut says_more = false;
        let mut next = Kind::Other;
        for ix in turn.clone().rev() {
            let said = said(ix);
            if said == Said::Briefly && says_more && matches!(next, Kind::Call(_)) {
                kinds[ix] = Kind::Update;
            }
            says_more |= said != Said::Nothing;
            if kinds[ix] != Kind::Quiet {
                next = kinds[ix];
            }
        }
    }
}

/// An earlier turn's line in the transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "separate facts about a turn, not a state")]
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
    /// Its last reply: how it starts goes under its line, for a turn that
    /// came since the user last read.
    pub reply: Option<usize>,
    /// It came since the user last read, and they haven't opened it.
    pub new: bool,
    /// The user's: a message of theirs or their answers to a question are in
    /// it, or no message of another thread's.
    pub own: bool,
    /// It hasn't ended.
    pub running: bool,
}

#[cfg(test)]
impl Turn {
    /// A plain turn of `items`, the first one its message.
    pub fn of(items: Range<usize>) -> Self {
        Turn {
            prompt: Some(items.start),
            items,
            calls: 0,
            failed: false,
            waiting: false,
            reply: None,
            new: false,
            own: true,
            running: false,
        }
    }
}

/// The turn that shows whole when nothing else says which: the last one the
/// user started, or the last one if none is theirs.
pub fn page(turns: &[Turn]) -> Option<&Turn> {
    turns.iter().rfind(|turn| turn.own).or_else(|| turns.last())
}

/// The turn that holds item `at`.
pub fn turn_at(turns: &[Turn], at: usize) -> Option<&Turn> {
    turns.iter().find(|turn| turn.items.contains(&at))
}

/// `rows` with the turns before item `whole` as lines, and those after its
/// turn that the user didn't start. The rows of the ones that are `open` or
/// waiting go under theirs. How many lines come before goes after them, but
/// above those from item `new` on, which came since the user last read.
pub fn rows(
    rows: Vec<Row>,
    turns: Vec<Turn>,
    whole: usize,
    new: Option<usize>,
    open: impl Fn(&Turn) -> bool,
) -> Vec<Row> {
    let before = |at: usize| turns.iter().take_while(|t| t.items.start < at).count();
    let lines = before(whole);
    let read = new.map_or(lines, before).min(lines);
    let mut earlier = (lines > 0).then(|| Row::Earlier {
        turns: Some(read),
        // With the turn that shows whole.
        new: if read < lines { lines - read + 1 } else { 0 },
        below: turns.get(read).map_or(whole, |t| t.items.start),
    });
    let mut left = rows.into_iter().peekable();
    let mut out = Vec::new();
    for (ix, turn) in turns.into_iter().enumerate() {
        if ix == read {
            out.extend(earlier.take());
        }
        let line = ix < lines || (ix > lines && !turn.own);
        let (end, folded) = (turn.items.end, line && !turn.waiting && !open(&turn));
        if line {
            out.push(Row::Turn { turn, folded });
        }
        while let Some(row) = left.next_if(|row| row.first_item().is_some_and(|ix| ix < end)) {
            if !folded {
                out.push(row);
            }
        }
    }
    out.extend(left);
    out
}

/// The key of a turn's line, after `<thread>|`. Its first and last items say
/// what it covers, for what's read.
#[derive(Clone, Copy, Debug, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the fields of a line's key, each drawn its own way"
)]
pub struct TurnLine {
    pub first: u64,
    last: u64,
    prompt: Option<u64>,
    calls: usize,
    failed: bool,
    pub folded: bool,
    reply: Option<u64>,
    new: bool,
    running: bool,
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
            reply: turn.reply.filter(|_| folded).map(|ix| items[ix].id),
            new: turn.new,
            running: turn.running,
        }
    }

    pub fn key(&self) -> String {
        let TurnLine { first, last, prompt, calls, failed, folded, reply, new, running } = *self;
        let [prompt, reply] =
            [prompt, reply].map(|id| id.map(|id| id.to_string()).unwrap_or_default());
        let [failed, folded, new, running] = [failed, folded, new, running].map(u8::from);
        format!(
            "{TURN_KEY}{first}:{last}:{prompt}:{calls}:{failed}:{folded}:{reply}:{new}:{running}"
        )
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
            reply: fields.next()?.parse().ok(),
            new: fields.next()? == "1",
            running: fields.next()? == "1",
        })
    }
}

/// The key of the "N earlier turns" row, after `<thread>|`, above the item
/// `below`: `q:<below>:<turns>:<new>`, as [`Row::Earlier`] has them.
pub fn earlier_key(below: u64, turns: Option<usize>, new: usize) -> String {
    let turns = turns.map(|n| n.to_string()).unwrap_or_default();
    format!("{EARLIER_KEY}{below}:{turns}:{new}")
}

fn parse_earlier(key: &str) -> Option<(u64, Option<usize>, usize)> {
    let mut fields = key.strip_prefix(EARLIER_KEY)?.split('#').next()?.split(':');
    Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok(), fields.next()?.parse().ok()?))
}

/// The items before this one are read once the row keyed `key` was seen, if
/// it's one of quiet mode's: a closed line covers its turn.
pub fn read_before(key: &str) -> Option<u64> {
    if let Some(line) = TurnLine::parse(key) {
        return Some(if line.folded { line.last + 1 } else { line.first });
    }
    parse_earlier(key).map(|(below, ..)| below)
}

/// The row keyed `key` (after `<thread>|`), if it's one of quiet mode's.
pub fn row(view: u64, thread: &str, key: &str) -> Option<El> {
    if let Some(line) = TurnLine::parse(key) {
        return Some(turn_line(view, thread, line));
    }
    parse_earlier(key).map(|(_, turns, new)| earlier_row(view, turns, new))
}

fn turn_line(view: u64, thread: &str, line: TurnLine) -> El {
    let TurnLine { first, prompt, calls, failed, folded, reply, new, running, .. } = line;
    // Its reply isn't there yet.
    let working = running && folded;
    let sender = prompt.and_then(|id| host::item_sender(thread, id));
    let text_of = prompt.map(|id| match host::thread_item(thread, id) {
        Some(Item::User((message, files))) => title(&message, files.len()),
        _ => String::new(),
    });
    let reply = reply.and_then(|id| match host::thread_item(thread, id) {
        Some(Item::Assistant((text, _))) => Some(opening(&text)),
        _ => None,
    });
    let reply = if working { Some("Working…".to_owned()) } else { reply };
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
        .on_click(action(TURN, format!("{thread}|{first}|{view}")))
        .child(icon(glyph).size(14.).flex_none().text_color("text-faint"))
        .when(working, |d| d.child(div().flex_none().child(spinner())))
        .when(new && !working, |d| d.child(div().flex_none().size(6.).rounded_full().bg("accent")))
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
                .flex_col()
                .child(
                    div()
                        .truncate()
                        .when(new, |d| d.medium().text_color("text"))
                        .child(text_of.unwrap_or_else(|| "Earlier messages".to_owned())),
                )
                .when_some(reply, |d, reply| d.child(div().truncate().child(reply))),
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

/// How a reply starts, on one line, without its Markdown marks.
fn opening(reply: &str) -> String {
    let text = reply.replace("**", "").replace('`', "");
    crate::landmarks::snippet(text.trim_start_matches(['#', ' ', '\n']))
}

fn earlier_row(view: u64, turns: Option<usize>, new: usize) -> El {
    div()
        .flex_col()
        .when(turns != Some(0), |d| d.child(earlier_button(view, turns)))
        .when(new > 0, |d| d.child(crate::unread_rule(format!("{new} new turns"))))
}

fn earlier_button(view: u64, turns: Option<usize>) -> El {
    let label = match turns {
        None => "Earlier turns".to_owned(),
        Some(n) => format!("{n} earlier turn{}", crate::plural(n)),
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
pub fn settings(quiet: &Quiet, highlighted: bool, updates_highlighted: bool) -> El {
    let section = || div().flex_col().gap(10.);
    let quiet_mode = section()
        .child(settings_heading("Quiet mode", highlighted))
        .child(
            text(
                "Conversations show only their last turn, with a line above it for each one that \
                 came while you were away. The turn you answered stays open until your next \
                 message. A turn that another thread starts is a line under the last turn, \
                 unless it asks you something. Scroll up for the earlier turns, and click a line \
                 to open it. The button in a thread's header turns this on or off for that \
                 thread alone.",
            )
            .text_xs()
            .text_color("text-muted"),
        )
        .child(ui::toggle("Show only the last turn", quiet.all, ALL));
    let updates = section()
        .child(settings_heading("Short updates", updates_highlighted))
        .child(
            text(
                "In a thread in quiet mode, a short update that the agent writes between its \
                 tool calls folds in with those calls: \"3 updates · 5 calls\". Click the group to \
                 read them. A longer update, a list, a question, what the agent writes now and \
                 its reply stay whole.",
            )
            .text_xs()
            .text_color("text-muted"),
        )
        .child(ui::toggle("Fold short updates with their calls", quiet.updates, UPDATES));
    div().flex_col().gap(24.).child(quiet_mode).child(updates)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Part::{End, Error, Incoming, Message, Other, Work};

    fn turn(items: Range<usize>) -> Turn {
        Turn::of(items)
    }

    /// The "N earlier turns" row over item `below`, with nothing unread.
    fn earlier(turns: usize, below: usize) -> Row {
        Row::Earlier { turns: Some(turns), new: 0, below }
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
    fn an_error_ends_a_turn_unless_work_goes_on() {
        assert_eq!(turns([Message, Error, Message, Work, End]), [0..2, 2..5]);
        // What the app says about it after that changes nothing.
        assert_eq!(turns([Message, Work, Error, Other, Message]), [0..4, 4..5]);
        // "Couldn't switch model", say, while the agent works.
        assert_eq!(turns([Message, Work, Error, Work, Message, End, Message]), [0..6, 6..7]);
        // The turn had ended already.
        assert_eq!(turns([Message, End, Error, Work, Message]), [0..4, 4..5]);
    }

    #[test]
    fn earlier_turns_are_lines_and_open_ones_keep_their_rows() {
        let all = || (0..6).map(Row::Item).collect::<Vec<_>>();
        let turns = || vec![turn(0..2), turn(2..4), turn(4..6)];
        let line = |ix: Range<usize>, folded| Row::Turn { turn: turn(ix), folded };
        assert_eq!(
            rows(all(), turns(), 4, None, |t| t.items.start == 2),
            [
                line(0..2, true),
                line(2..4, false),
                Row::Item(2),
                Row::Item(3),
                earlier(2, 4),
                Row::Item(4),
                Row::Item(5),
            ]
        );
        // From the first turn on, there's nothing to hide.
        assert_eq!(rows(all(), turns(), 0, None, |_| false), all());
        // What waits for the user is never hidden.
        let waits = Turn { waiting: true, ..turn(0..2) };
        let shown = rows(all(), vec![waits], 2, None, |_| false);
        assert!(shown.contains(&Row::Item(0)) && shown.contains(&Row::Item(1)));
        assert_eq!(rows(Vec::new(), Vec::new(), 0, None, |_| false), []);
    }

    #[test]
    fn lines_of_turns_that_came_go_under_the_count() {
        let all = || (0..8).map(Row::Item).collect::<Vec<_>>();
        let turns = || vec![turn(0..2), turn(2..4), turn(4..6), turn(6..8)];
        let line = |ix: Range<usize>| Row::Turn { turn: turn(ix), folded: true };
        // Two lines and the last turn came.
        let count = |turns, new, below| Row::Earlier { turns: Some(turns), new, below };
        assert_eq!(
            rows(all(), turns(), 6, Some(2), |_| false),
            [line(0..2), count(1, 3, 2), line(2..4), line(4..6), Row::Item(6), Row::Item(7)]
        );
        // All of them.
        assert_eq!(rows(all(), turns(), 6, Some(0), |_| false)[0], count(0, 4, 0));
        // None that has a line.
        assert_eq!(rows(all(), turns(), 6, Some(6), |_| false)[3], count(3, 0, 6));
    }

    #[test]
    fn a_replys_opening_is_one_plain_line() {
        assert_eq!(opening("## **Done**\n\nThe `refill` is\nfixed."), "Done The refill is fixed.");
        assert_eq!(opening(""), "");
    }

    #[test]
    fn updates_fold_only_where_quiet_mode_is_on() {
        let mut quiet = Quiet::folding();
        assert!(quiet.folds_updates("a"));
        // The thread's own button turns quiet mode off there, and this with it.
        quiet.flip("a");
        assert!(!quiet.folds_updates("a") && quiet.folds_updates("b"));
        // Without the switch, nowhere.
        assert!(!Quiet::everywhere().folds_updates("b"));
    }

    #[test]
    fn a_short_update_is_one_plain_paragraph_that_asks_nothing() {
        assert!(short_update("The counter is in. Now I'm running the limiter tests."));
        assert!(short_update("  The refusal path is in `check`.\nI'm adding a counter there.\n"));
        // A number that starts a sentence isn't a list.
        assert!(short_update("12 tests pass. 3.5 seconds."));
        // As long as it may be (in characters, not bytes), and one more.
        assert!(short_update(&"é".repeat(UPDATE_CHARS)));
        assert!(!short_update(&"x".repeat(UPDATE_CHARS + 1)));
        for more in [
            "",
            "  ",
            "Two paragraphs.\n\nHere.",
            "Found:\n- a bug",
            "1. First",
            "2) Second",
            "## Done",
            "| a | b |",
            "> quoted",
            "```\ncode\n```",
            "Which page do you want?",
        ] {
            assert!(!short_update(more), "{more:?}");
        }
    }

    #[test]
    #[expect(clippy::single_range_in_vec_init, reason = "a list of one turn")]
    fn a_short_update_folds_when_a_call_and_more_text_follow() {
        use crate::groups::Call;
        let (call, thought, o, update) =
            (Kind::Call(Call::Ok), Kind::Quiet, Kind::Other, Kind::Update);
        let (b, m, n) = (Said::Briefly, Said::More, Said::Nothing);
        let fold = |kinds: &[Kind], said: &[Said], turns: &[Range<usize>]| {
            let mut kinds = kinds.to_vec();
            fold_updates(&mut kinds, |ix| said[ix], turns);
            kinds
        };
        // A message, two steps of an update and a call, the reply, the end.
        let kinds = [o, o, call, thought, o, call, o, o];
        let said = [n, b, n, n, b, n, m, n];
        assert_eq!(fold(&kinds, &said, &[0..8]), [o, update, call, thought, update, call, o, o]);
        // While the turn runs, what the agent wrote last stays whole.
        assert_eq!(fold(&kinds[..6], &said[..6], &[0..6]), [o, update, call, thought, o, call]);
        // So does a long update, and a short one before a card (no call).
        assert_eq!(
            fold(&[o, o, call, o, o, o], &[n, m, n, b, n, m], &[0..6]),
            [o, o, call, o, o, o]
        );
        // A short reply is no update, whatever the next turn says.
        let two = [o, o, call, o, o, o, call, o];
        let said = [n, b, n, b, n, b, n, m];
        assert_eq!(fold(&two, &said, &[0..4, 4..8]), [o, update, call, o, o, update, call, o]);
        assert_eq!(fold(&two[..3], &said[..3], &[0..3]), [o, o, call]);
    }

    #[test]
    fn a_folded_group_goes_with_its_turn() {
        let group = crate::groups::Group {
            items: 1..3,
            last_call: 2,
            count: 2,
            updates: 0,
            status: crate::groups::Call::Ok,
        };
        let all = vec![Row::Item(0), Row::Header { group, folded: true }, Row::Item(3)];
        assert_eq!(
            rows(all, vec![turn(0..3), turn(3..4)], 3, None, |_| false),
            [Row::Turn { turn: turn(0..3), folded: true }, earlier(1, 3), Row::Item(3)]
        );
    }

    #[test]
    fn an_item_is_in_one_turn() {
        let turns = [turn(0..3), turn(3..6)];
        assert_eq!(turn_at(&turns, 2), Some(&turns[0]));
        assert_eq!(turn_at(&turns, 4), Some(&turns[1]));
        assert_eq!(turn_at(&[], 0), None);
    }

    #[test]
    fn the_page_is_the_last_turn_the_user_started() {
        let theirs = |ix: Range<usize>| Turn { own: false, ..turn(ix) };
        let turns = [turn(0..2), turn(2..4), theirs(4..6)];
        assert_eq!(page(&turns), Some(&turns[1]));
        // None is the user's: the last one.
        let turns = [theirs(0..2), theirs(2..4)];
        assert_eq!(page(&turns), Some(&turns[1]));
        assert_eq!(page(&[]), None);
    }

    #[test]
    fn a_reply_asks_when_its_last_line_ends_on_a_question() {
        assert!(asks("Done.\n\n**Your decision:** shall I raise the burst to 240?"));
        assert!(asks("Merge it now (or wait for the review)?\n\n"));
        assert!(asks("**Shall I go on?**"));
        assert!(!asks("Is it ready? Yes: all 12 tests pass."));
        assert!(!asks("Why did it fail?\n\nThe clock jumped."));
        assert!(!asks(""));
    }

    #[test]
    fn someone_elses_message_starts_a_turn_too() {
        assert_eq!(turns([Message, Work, End, Incoming, Work, End]), [0..3, 3..6]);
        // While the agent works, it's part of the turn under way.
        assert_eq!(turns([Message, Work, Incoming, Work, End, Message]), [0..5, 5..6]);
    }

    #[test]
    fn turns_someone_else_started_are_lines_under_the_one_that_shows() {
        let all = || (0..8).map(Row::Item).collect::<Vec<_>>();
        let theirs = |ix: Range<usize>| Turn { own: false, ..turn(ix) };
        let turns = || vec![turn(0..2), turn(2..4), theirs(4..6), theirs(6..8)];
        let line = |turn: Turn, folded| Row::Turn { turn, folded };
        assert_eq!(
            rows(all(), turns(), 2, None, |t| t.items.start == 6),
            [
                line(turn(0..2), true),
                earlier(1, 2),
                Row::Item(2),
                Row::Item(3),
                line(theirs(4..6), true),
                line(theirs(6..8), false),
                Row::Item(6),
                Row::Item(7),
            ]
        );
        // One that waits for the user shows its rows.
        let waits = Turn { waiting: true, ..theirs(2..4) };
        let shown =
            rows((0..4).map(Row::Item).collect(), vec![turn(0..2), waits], 0, None, |_| false);
        assert_eq!(shown.len(), 5);
        assert!(matches!(shown[2], Row::Turn { folded: false, .. }));
        // One of the user's own that came further down shows whole, and so
        // does one of someone else's that the page starts with.
        let mixed = vec![theirs(0..2), turn(2..4)];
        assert_eq!(rows((0..4).map(Row::Item).collect(), mixed, 0, None, |_| false).len(), 4);
    }

    #[test]
    fn line_keys_round_trip_and_say_what_was_read() {
        let items: Vec<ItemKey> = [3, 5, 9].map(|id| ItemKey { id, rev: 0 }).into();
        let one = Turn { prompt: None, calls: 4, failed: true, ..turn(0..3) };
        let came = Turn { reply: Some(2), new: true, ..turn(0..3) };
        for (turn, folded) in [(&one, true), (&one, false), (&came, true), (&came, false)] {
            let line = TurnLine::new(turn, folded, &items);
            assert_eq!(TurnLine::parse(&line.key()), Some(line));
            // With the column's width after it.
            assert_eq!(TurnLine::parse(&format!("{}#w2", line.key())), Some(line));
            assert_eq!(read_before(&line.key()), Some(if folded { 10 } else { 3 }));
        }
        for (turns, new) in [(Some(2), 0), (Some(0), 3), (None, 0)] {
            let key = earlier_key(10, turns, new);
            assert_eq!(parse_earlier(&format!("{key}#w1")), Some((10, turns, new)));
            assert_eq!(read_before(&key), Some(10));
        }
        for other in ["9@1", "g:1:2:2:0:ok:f", "end@9", "unread", "t:", "q:x"] {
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
