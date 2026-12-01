//! `sequenceDiagram`: participants, messages, notes and boxes over time.
//!
//! [`parse`] reads the statements into a [`Sequence`]: participants (and
//! the `box` groups around them) in column order, and the events down the
//! page: messages, notes, activations and fragments (`loop`, `alt`/`else`,
//! `opt`, `par`/`and`, `critical`/`option`, `break`, `rect`). [`layout`]
//! spaces the columns by their labels and what passes between them, walks
//! the events down the page and draws them.
//!
//! Not drawn: `create` (the participant shows from the top), `destroy`,
//! `links` menus and participant types other than `database` and
//! `collections` (drawn as boxes).

mod layout;
mod parse;

use hal_sdk::Color;

use crate::diagram::{Diagram, Drawn, Measure};

/// More than these is too much to lay out on the main thread, or to read.
const MAX_PARTICIPANTS: usize = 64;
const MAX_EVENTS: usize = 1500;
/// Fragments inside fragments.
const MAX_DEPTH: usize = 24;
/// A label longer than this is cut, with an ellipsis.
const MAX_LABEL_CHARS: usize = 400;

pub fn draw(source: &str, m: &mut dyn Measure) -> Drawn {
    let seq = parse::parse(source)?;
    if seq.participants.is_empty() {
        return Err("There are no participants to draw.".into());
    }
    Ok(Diagram {
        kind: "sequence diagram".into(),
        titled: !seq.title.is_empty(),
        is_chart: false,
        scene: layout::layout(&seq, m),
    })
}

// ---- The diagram ----------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Figure {
    /// A box.
    Box,
    /// A stick figure (`actor`).
    Actor,
    /// A cylinder (`participant X@{ "type": "database" }`).
    Database,
    /// Boxes stacked (`collections`).
    Collections,
}

#[derive(Debug)]
struct Participant {
    /// As the source names it.
    #[cfg_attr(not(test), expect(dead_code, reason = "tests read it; drawing needs the label"))]
    id: String,
    label: String,
    figure: Figure,
    /// The `box` it's in.
    group: Option<usize>,
}

#[derive(Debug)]
struct Group {
    title: String,
    color: Option<Color>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Head {
    /// `->`, `-->`.
    None,
    /// `->>`, `-->>`.
    Arrow,
    /// `-x`, `--x`.
    Cross,
    /// `-)`, `--)`: async.
    Open,
}

#[derive(Debug)]
struct Message {
    from: usize,
    to: usize,
    text: String,
    dotted: bool,
    head: Head,
    /// `<<->>`: arrowheads at both ends.
    both: bool,
    /// `->>+`: `to` activates.
    activate: bool,
    /// `->>-`: `from` deactivates.
    deactivate: bool,
    /// From `autonumber`.
    number: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Left,
    Right,
    Over,
}

#[derive(Debug)]
struct Note {
    side: Side,
    /// The participants it's by, or over (first, last).
    a: usize,
    b: usize,
    text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fragment {
    Loop,
    Alt,
    Opt,
    Par,
    Critical,
    Break,
    /// `rect`: a tint behind, no frame.
    Rect,
}

impl Fragment {
    fn keyword(self) -> &'static str {
        match self {
            Fragment::Loop => "loop",
            Fragment::Alt => "alt",
            Fragment::Opt => "opt",
            Fragment::Par => "par",
            Fragment::Critical => "critical",
            Fragment::Break => "break",
            Fragment::Rect => "rect",
        }
    }
}

#[derive(Debug)]
enum Event {
    Message(Message),
    Note(Note),
    Activate(usize),
    Deactivate(usize),
    /// A fragment opens: its kind, its label (`[condition]`) and, for
    /// `rect`, its color.
    Open(Fragment, String, Option<Color>),
    /// `else`, `and`, `option`: the next section of the open fragment.
    Section(String),
    Close,
}

#[derive(Debug, Default)]
struct Sequence {
    title: String,
    /// In column order (a group's members side by side).
    participants: Vec<Participant>,
    groups: Vec<Group>,
    events: Vec<Event>,
}

/// A label as it reads: `<br>` breaks the line, Mermaid's `#59;` and
/// HTML's `&lt;` entities become their characters, and it's cut at
/// [`MAX_LABEL_CHARS`].
fn clean_text(text: &str) -> String {
    let mut out = text.trim().to_owned();
    for br in ["<br/>", "<br />", "<br>", "<BR>", "<BR/>", "\\n"] {
        out = out.replace(br, "\n");
    }
    let out = decode_entities(&out);
    let mut lines: Vec<&str> = out.lines().map(str::trim).collect();
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    let joined = lines.join("\n");
    match joined.char_indices().nth(MAX_LABEL_CHARS) {
        Some((cut, _)) => format!("{}…", &joined[..cut]),
        None => joined,
    }
}

/// `#59;`, `#quot;`, `&lt;`, `&#35;` and the like.
fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['#', '&']) {
        out.push_str(&rest[..at]);
        let after = &rest[at..];
        match entity(after) {
            Some((c, len)) => {
                out.push(c);
                rest = &after[len..];
            }
            None => {
                // '#' and '&' are one byte each.
                out.push_str(&after[..1]);
                rest = &after[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The entity `text` starts with (`#59;`, `&amp;`, `&#x41;`) and its length.
fn entity(text: &str) -> Option<(char, usize)> {
    // Within its first dozen bytes, so a label full of '#' stays linear.
    // ';' is ASCII, so `end` is a char boundary.
    let near = text.as_bytes().get(1..text.len().min(13))?;
    let end = near.iter().position(|&b| b == b';')? + 1;
    let name = text[1..end].trim_start_matches('#');
    let c = match name {
        "quot" => '"',
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "apos" => '\'',
        "nbsp" => ' ',
        _ => match name.strip_prefix(['x', 'X']) {
            Some(hex) => char::from_u32(u32::from_str_radix(hex, 16).ok()?)?,
            None => char::from_u32(name.parse().ok()?)?,
        },
    };
    (!c.is_control()).then_some((c, end + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_breaks_entities_and_long_text() {
        assert_eq!(clean_text(" a<br>b <br/> c "), "a\nb\nc");
        assert_eq!(
            clean_text("x #59; y #quot;z#quot; &lt;T&gt; #9829; &#x41;"),
            "x ; y \"z\" <T> ♥ A"
        );
        assert_eq!(clean_text("#notanentity & more #1;"), "#notanentity & more #1;");
        let long = "é".repeat(MAX_LABEL_CHARS + 10);
        let cut = clean_text(&long);
        assert_eq!(cut.chars().count(), MAX_LABEL_CHARS + 1);
        assert!(cut.ends_with('…'));
        // Not a char: left as written.
        assert_eq!(clean_text("#55296;"), "#55296;");
    }
}
