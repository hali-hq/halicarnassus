//! Reading a `sequenceDiagram`'s statements.

use std::collections::{HashMap, hash_map::Entry};

use hal_sdk::Color;

use super::{
    Event, Figure, Fragment, Group, Head, MAX_DEPTH, MAX_EVENTS, MAX_PARTICIPANTS, Message, Note,
    Participant, Sequence, Side, clean_text,
};
use crate::diagram::css_color;

/// `box` groups: Mermaid draws few, and each costs a frame.
const MAX_GROUPS: usize = 32;
/// A statement longer than this isn't read: scanning one for arrows and
/// entities mustn't take long, whatever it holds.
const MAX_STATEMENT: usize = 4096;
/// Arrows looked at in one statement: a message has one; more are text.
const MAX_ARROWS: usize = 8;

/// The arrows, longest first where one starts another.
const ARROWS: [(&str, bool, Head, bool); 10] = [
    ("<<-->>", true, Head::Arrow, true),
    ("<<->>", false, Head::Arrow, true),
    ("-->>", true, Head::Arrow, false),
    ("->>", false, Head::Arrow, false),
    ("-->", true, Head::None, false),
    ("->", false, Head::None, false),
    ("--x", true, Head::Cross, false),
    ("-x", false, Head::Cross, false),
    ("--)", true, Head::Open, false),
    ("-)", false, Head::Open, false),
];

pub(super) fn parse(source: &str) -> Result<Sequence, String> {
    let mut p = Parser::default();
    let mut lines = statements(source);
    // The `sequenceDiagram` line.
    lines.next();
    let mut in_description = false;
    for line in lines {
        // `accDescr { … }` runs over lines.
        if in_description {
            in_description = !line.contains('}');
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("accdescr") && line.contains('{') && !line.contains('}') {
            in_description = true;
            continue;
        }
        if line.len() > MAX_STATEMENT {
            return Err(format!("a line is too long to read (over {MAX_STATEMENT} bytes)"));
        }
        p.statement(line)?;
        if let Some(why) = p.too_big.take() {
            return Err(format!("It's too big to draw: {why}."));
        }
    }
    // Fragments left open close at the end.
    for open in p.stack.iter().rev() {
        if let Open::Fragment = open {
            p.seq.events.push(Event::Close);
        }
    }
    Ok(p.finish())
}

/// Its statements, trimmed, without blank lines and `%%` comments. A line
/// splits at `;` too, but not at an entity's (`#59;`, `&amp;`).
fn statements(source: &str) -> impl Iterator<Item = &str> {
    source
        .lines()
        .flat_map(split_semicolons)
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("%%"))
}

fn split_semicolons(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    // Where an entity may have started: after the last '#' or '&'.
    let mut mark: Option<usize> = None;
    for (i, c) in line.char_indices() {
        match c {
            '#' | '&' => mark = Some(i + 1),
            ';' => {
                let entity = mark.is_some_and(|m| {
                    let name = &line[m..i];
                    !name.is_empty()
                        && name.len() <= 10
                        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '#')
                });
                if !entity {
                    out.push(&line[start..i]);
                    start = i + 1;
                }
                mark = None;
            }
            _ => {}
        }
    }
    out.push(&line[start..]);
    out
}

/// What's open: `end` closes the innermost.
enum Open {
    Group,
    Fragment,
}

#[derive(Default)]
struct Parser {
    seq: Sequence,
    ids: HashMap<String, usize>,
    stack: Vec<Open>,
    /// The `box` participants go in.
    group: Option<usize>,
    /// Fragments open.
    depth: usize,
    /// `autonumber`: the next number, and the step.
    numbers: Option<(u32, u32)>,
    /// Past a limit: which.
    too_big: Option<String>,
}

impl Parser {
    fn statement(&mut self, line: &str) -> Result<(), String> {
        let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim();
        let keyword = word.to_ascii_lowercase();
        match keyword.split(':').next().unwrap_or_default() {
            "participant" | "actor" => self.declare(&keyword, rest),
            "create" => {
                let (kind, rest) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                let kind = kind.to_ascii_lowercase();
                if kind != "participant" && kind != "actor" {
                    return Err(cant_read(line));
                }
                self.declare(&kind, rest.trim());
            }
            "destroy" => {
                self.participant(rest);
            }
            "box" => self.open_group(rest),
            "end" if rest.is_empty() => match self.stack.pop() {
                Some(Open::Fragment) => {
                    self.depth -= 1;
                    self.push(Event::Close);
                }
                Some(Open::Group) => self.group = None,
                None => {}
            },
            "loop" => self.open(Fragment::Loop, rest),
            "alt" => self.open(Fragment::Alt, rest),
            "opt" => self.open(Fragment::Opt, rest),
            "par" => self.open(Fragment::Par, rest),
            "critical" => self.open(Fragment::Critical, rest),
            "break" => self.open(Fragment::Break, rest),
            "rect" => self.open(Fragment::Rect, rest),
            "else" | "and" | "option" => {
                if let Some(Open::Fragment) = self.stack.last() {
                    self.push(Event::Section(clean_text(rest)));
                }
            }
            "note" => self.note(rest).ok_or_else(|| cant_read(line))?,
            "activate" => {
                let p = self.participant(rest);
                self.push(Event::Activate(p));
            }
            "deactivate" => {
                let p = self.participant(rest);
                self.push(Event::Deactivate(p));
            }
            "autonumber" => self.autonumber(rest),
            "title" => {
                // "title" is ASCII, so the line's first five bytes.
                let title = line.get(5..).unwrap_or_default().trim_start();
                self.seq.title = clean_text(title.strip_prefix(':').unwrap_or(title));
            }
            "acctitle" | "accdescr" | "links" | "link" | "properties" | "details" => {}
            _ => self.message(line).ok_or_else(|| cant_read(line))?,
        }
        Ok(())
    }

    /// `participant A`, `actor A as Alice`, `participant DB@{ "type": "database" } as Store`.
    fn declare(&mut self, keyword: &str, rest: &str) {
        let (id, meta, after) = match rest.split_once("@{") {
            Some((id, meta)) => {
                let (meta, after) = meta.split_once('}').unwrap_or((meta, ""));
                (id, meta, after)
            }
            None => (rest, "", rest),
        };
        let (id, label) = if meta.is_empty() {
            match split_as(rest) {
                Some((id, label)) => (id, Some(label)),
                None => (rest, None),
            }
        } else {
            (id, split_as(after).map(|(_, label)| label))
        };
        let figure = match type_of(meta).as_deref() {
            Some("actor") => Figure::Actor,
            Some("database") => Figure::Database,
            Some("collections") => Figure::Collections,
            _ if keyword.starts_with("actor") => Figure::Actor,
            _ => Figure::Box,
        };
        let ix = self.participant(id);
        let Some(p) = self.seq.participants.get_mut(ix) else { return };
        if let Some(label) = label {
            p.label = clean_text(&unquote(label));
        }
        p.figure = figure;
        if self.group.is_some() {
            p.group = self.group;
        }
    }

    /// `box Aqua Title`, `box rgb(1,2,3) Title`, `box Title`.
    fn open_group(&mut self, rest: &str) {
        self.stack.push(Open::Group);
        if self.seq.groups.len() >= MAX_GROUPS {
            self.too_big = Some(format!("at most {MAX_GROUPS} boxes"));
            return;
        }
        let (color, title) = if rest.to_ascii_lowercase().starts_with("rgb") {
            match rest.find(')') {
                Some(close) => (color(&rest[..=close]), &rest[close + 1..]),
                None => (None, rest),
            }
        } else {
            let (first, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            match color(first) {
                Some(c) => (Some(c), after),
                None => (None, rest),
            }
        };
        self.seq.groups.push(Group { title: clean_text(title), color });
        self.group = Some(self.seq.groups.len() - 1);
    }

    fn open(&mut self, kind: Fragment, rest: &str) {
        self.stack.push(Open::Fragment);
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.too_big = Some(format!("fragments at most {MAX_DEPTH} deep"));
            return;
        }
        let (label, color) = match kind {
            Fragment::Rect => (String::new(), color(rest)),
            _ => (clean_text(rest), None),
        };
        self.push(Event::Open(kind, label, color));
    }

    /// `right of A: text`, `left of A: text`, `over A: text`, `over A,B: text`.
    fn note(&mut self, rest: &str) -> Option<()> {
        let (place, text) = rest.split_once(':').unwrap_or((rest, ""));
        let lower = place.to_ascii_lowercase();
        let (side, at) = [("right of", Side::Right), ("left of", Side::Left), ("over", Side::Over)]
            .into_iter()
            .find_map(|(word, side)| {
                lower.starts_with(word).then(|| (side, place.get(word.len()..).unwrap_or("")))
            })?;
        let (a, b) = match at.split_once(',') {
            Some((a, b)) => (a, b),
            None => (at, at),
        };
        if a.trim().is_empty() || b.trim().is_empty() {
            return None;
        }
        let (a, b) = (self.participant(a), self.participant(b));
        self.push(Event::Note(Note { side, a, b, text: clean_text(text) }));
        Some(())
    }

    /// `autonumber`, `autonumber 10`, `autonumber 10 5`, `autonumber off`.
    fn autonumber(&mut self, rest: &str) {
        if rest.eq_ignore_ascii_case("off") {
            self.numbers = None;
            return;
        }
        let mut nums = rest.split_whitespace().map(|n| n.parse::<u32>().ok());
        let start = nums.next().flatten().unwrap_or(1);
        let step = nums.next().flatten().unwrap_or(1);
        self.numbers = Some((start, step));
    }

    /// `A->>B: text`, `A-->>+B: text`, `B--x-A`, `A<<->>B: text`.
    fn message(&mut self, line: &str) -> Option<()> {
        let (head, text) = line.split_once(':').unwrap_or((line, ""));
        // Every place an arrow could be; names may hold a `-`.
        let mut found: Vec<(usize, usize, bool, Head, bool)> = Vec::new();
        let mut i = 0;
        while i < head.len() {
            let rest = &head[i..];
            match ARROWS.iter().find(|(a, ..)| rest.starts_with(a)) {
                Some(&(arrow, dotted, kind, both)) => {
                    found.push((i, i + arrow.len(), dotted, kind, both));
                    if found.len() == MAX_ARROWS {
                        break;
                    }
                    i += arrow.len();
                }
                None => i += rest.chars().next().map_or(1, char::len_utf8),
            }
        }
        // The one after a participant we know, else the first with a `>`
        // (no name holds one), else the first.
        let pick = found
            .iter()
            .find(|f| self.ids.contains_key(head[..f.0].trim()))
            .or_else(|| found.iter().find(|f| head[f.0..f.1].contains('>')))
            .or_else(|| found.first())?;
        let &(start, end, dotted, head_kind, both) = pick;
        let from = head[..start].trim();
        let mut to = head[end..].trim();
        let mut activate = false;
        let mut deactivate = false;
        if let Some(t) = to.strip_prefix('+') {
            activate = true;
            to = t.trim();
        } else if let Some(t) = to.strip_prefix('-') {
            deactivate = true;
            to = t.trim();
        }
        if from.is_empty() || to.is_empty() {
            return None;
        }
        let (from, to) = (self.participant(from), self.participant(to));
        let number = self.numbers.map(|(n, step)| {
            self.numbers = Some((n.saturating_add(step), step));
            n
        });
        self.push(Event::Message(Message {
            from,
            to,
            text: clean_text(text),
            dotted,
            head: head_kind,
            both,
            activate,
            deactivate,
            number,
        }));
        Some(())
    }

    /// The participant `id`, made if it's new (in the open `box`).
    fn participant(&mut self, id: &str) -> usize {
        let slot = match self.ids.entry(unquote(id)) {
            Entry::Occupied(known) => return *known.get(),
            Entry::Vacant(slot) => slot,
        };
        if self.seq.participants.len() >= MAX_PARTICIPANTS {
            // A stand-in: `parse` stops after this statement.
            self.too_big = Some(format!("at most {MAX_PARTICIPANTS} participants"));
            return 0;
        }
        let ix = self.seq.participants.len();
        self.seq.participants.push(Participant {
            label: clean_text(slot.key()),
            id: slot.key().clone(),
            figure: Figure::Box,
            group: self.group,
        });
        slot.insert(ix);
        ix
    }

    fn push(&mut self, event: Event) {
        if self.seq.events.len() >= MAX_EVENTS {
            self.too_big = Some(format!("at most {MAX_EVENTS} messages, notes and fragments"));
            return;
        }
        self.seq.events.push(event);
    }

    /// The diagram, its participants in columns: each group's members side
    /// by side, where its first member was.
    fn finish(self) -> Sequence {
        let mut seq = self.seq;
        let n = seq.participants.len();
        let mut order: Vec<usize> = Vec::with_capacity(n);
        let mut placed = vec![false; n];
        for i in 0..n {
            if placed[i] {
                continue;
            }
            match seq.participants[i].group {
                Some(g) => {
                    for j in i..n {
                        if seq.participants[j].group == Some(g) {
                            placed[j] = true;
                            order.push(j);
                        }
                    }
                }
                None => {
                    placed[i] = true;
                    order.push(i);
                }
            }
        }
        let mut column = vec![0; n];
        for (col, &i) in order.iter().enumerate() {
            column[i] = col;
        }
        let mut participants: Vec<Option<Participant>> =
            seq.participants.into_iter().map(Some).collect();
        seq.participants = order.iter().filter_map(|&i| participants[i].take()).collect();
        for event in &mut seq.events {
            match event {
                Event::Message(m) => {
                    m.from = column[m.from];
                    m.to = column[m.to];
                }
                Event::Note(note) => {
                    note.a = column[note.a];
                    note.b = column[note.b];
                }
                Event::Activate(p) | Event::Deactivate(p) => *p = column[*p],
                Event::Open(..) | Event::Section(_) | Event::Close => {}
            }
        }
        seq
    }
}

/// `A as Alice`: ("A", "Alice").
fn split_as(text: &str) -> Option<(&str, &str)> {
    let lower = text.to_ascii_lowercase();
    let at = lower.find(" as ")?;
    Some((text[..at].trim(), text[at + 4..].trim()))
}

/// The `"type"` in a participant's `@{ … }`.
fn type_of(meta: &str) -> Option<String> {
    let at = meta.find("\"type\"")?;
    let after = meta[at + 6..].trim_start().strip_prefix(':')?.trim_start();
    let value = after.strip_prefix('"')?;
    let end = value.find('"')?;
    Some(value[..end].to_ascii_lowercase())
}

fn unquote(text: &str) -> String {
    let t = text.trim();
    t.strip_prefix('"').and_then(|t| t.strip_suffix('"')).unwrap_or(t).to_owned()
}

/// Why a statement wasn't read: it, cut short.
fn cant_read(line: &str) -> String {
    let short: String = line.chars().take(48).collect();
    let more = if short.len() < line.len() { "…" } else { "" };
    format!("can't read “{short}{more}”")
}

/// A color as `rect` and `box` write it: CSS, or one of the names Mermaid
/// examples use that `css_color` doesn't know.
fn color(text: &str) -> Option<Color> {
    css_color(text).or_else(|| {
        let rgb: u32 = match text.trim().to_ascii_lowercase().as_str() {
            "aqua" | "cyan" => 0x00ffff,
            "teal" => 0x008080,
            "navy" => 0x000080,
            "lime" => 0x00ff00,
            "olive" => 0x808000,
            "maroon" => 0x800000,
            "silver" => 0xc0c0c0,
            "fuchsia" | "magenta" => 0xff00ff,
            "lightblue" => 0xadd8e6,
            "lightgreen" => 0x90ee90,
            "lightyellow" => 0xffffe0,
            "lightpink" => 0xffb6c1,
            "lightcyan" => 0xe0ffff,
            "lightcoral" => 0xf08080,
            "lightsalmon" => 0xffa07a,
            "lightsteelblue" => 0xb0c4de,
            "lightskyblue" => 0x87cefa,
            "skyblue" => 0x87ceeb,
            "powderblue" => 0xb0e0e6,
            "aliceblue" => 0xf0f8ff,
            "lavender" => 0xe6e6fa,
            "beige" => 0xf5f5dc,
            "wheat" => 0xf5deb3,
            "khaki" => 0xf0e68c,
            "gold" => 0xffd700,
            "coral" => 0xff7f50,
            "salmon" => 0xfa8072,
            "tomato" => 0xff6347,
            "crimson" => 0xdc143c,
            "indigo" => 0x4b0082,
            "violet" => 0xee82ee,
            "plum" => 0xdda0dd,
            "orchid" => 0xda70d6,
            "thistle" => 0xd8bfd8,
            "tan" => 0xd2b48c,
            "brown" => 0xa52a2a,
            "chocolate" => 0xd2691e,
            "darkblue" => 0x00008b,
            "darkgreen" => 0x006400,
            "darkred" => 0x8b0000,
            "steelblue" => 0x4682b4,
            "royalblue" => 0x4169e1,
            "slategray" | "slategrey" => 0x708090,
            "whitesmoke" => 0xf5f5f5,
            "gainsboro" => 0xdcdcdc,
            "honeydew" => 0xf0fff0,
            "mintcream" => 0xf5fffa,
            "azure" => 0xf0ffff,
            "ivory" => 0xfffff0,
            "linen" => 0xfaf0e6,
            "palegreen" => 0x98fb98,
            "peachpuff" => 0xffdab9,
            "mistyrose" => 0xffe4e1,
            "lemonchiffon" => 0xfffacd,
            "cornsilk" => 0xfff8dc,
            "seashell" => 0xfff5ee,
            _ => return None,
        };
        Some(Color::Rgba(rgb << 8 | 0xff))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seq(src: &str) -> Sequence {
        parse(src).unwrap()
    }

    fn ids(s: &Sequence) -> Vec<&str> {
        s.participants.iter().map(|p| p.id.as_str()).collect()
    }

    fn messages(s: &Sequence) -> Vec<&Message> {
        s.events
            .iter()
            .filter_map(|e| match e {
                Event::Message(m) => Some(m),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn participants_actors_and_aliases() {
        let s = seq("sequenceDiagram\n\
             participant A as Alice<br>Smith\n\
             actor U as \"The user\"\n\
             participant DB@{ \"type\" : \"database\" }\n\
             participant Web Server\n\
             A->>New: hi");
        assert_eq!(ids(&s), ["A", "U", "DB", "Web Server", "New"]);
        let labels: Vec<&str> = s.participants.iter().map(|p| p.label.as_str()).collect();
        assert_eq!(labels, ["Alice\nSmith", "The user", "DB", "Web Server", "New"]);
        let figures: Vec<Figure> = s.participants.iter().map(|p| p.figure).collect();
        assert_eq!(
            figures,
            [Figure::Box, Figure::Actor, Figure::Database, Figure::Box, Figure::Box]
        );
    }

    #[test]
    fn every_arrow() {
        let s = seq("sequenceDiagram\n\
             A->>B: solid\nA-->>B: dotted\nA-xB\nA--xB\nA-)B\nA--)B\nA->B\nA-->B\n\
             A<<->>B: both\nA<<-->>B");
        let kinds: Vec<(bool, Head, bool)> =
            messages(&s).iter().map(|m| (m.dotted, m.head, m.both)).collect();
        assert_eq!(
            kinds,
            [
                (false, Head::Arrow, false),
                (true, Head::Arrow, false),
                (false, Head::Cross, false),
                (true, Head::Cross, false),
                (false, Head::Open, false),
                (true, Head::Open, false),
                (false, Head::None, false),
                (true, Head::None, false),
                (false, Head::Arrow, true),
                (true, Head::Arrow, true),
            ]
        );
        assert_eq!(ids(&s), ["A", "B"]);
        assert_eq!(messages(&s)[0].text, "solid");
    }

    #[test]
    fn names_with_hyphens_and_arrows_in_text() {
        let s = seq("sequenceDiagram\n\
             participant my-xds\n\
             my-xds->>auth-service: a->b: c\n\
             auth-service-xmy-xds: no");
        assert_eq!(ids(&s), ["my-xds", "auth-service"]);
        let m = messages(&s);
        assert_eq!((m[0].from, m[0].to, m[0].text.as_str()), (0, 1, "a->b: c"));
        assert_eq!((m[1].from, m[1].to, m[1].head), (1, 0, Head::Cross));
    }

    #[test]
    fn activations_both_ways() {
        let s = seq("sequenceDiagram\nA->>+B: go\nB-->>-A: back\nactivate A\ndeactivate A");
        let m = messages(&s);
        assert!(m[0].activate && !m[0].deactivate);
        assert!(m[1].deactivate && !m[1].activate);
        assert!(matches!(s.events[2], Event::Activate(0)));
        assert!(matches!(s.events[3], Event::Deactivate(0)));
    }

    #[test]
    fn notes_fragments_and_sections() {
        let s = seq("sequenceDiagram\n\
             Note right of A: one\n\
             note over A, B: two\n\
             loop Every minute\n\
               alt ok\n  A->>B: x\n  else failed\n  A->>B: y\n  end\n\
             end\n\
             rect rgb(191, 223, 255)\nA->>B: z\nend\n\
             par one\nA->>B: p\nand two\nA->>C: q\nend\n\
             critical c\nA->>B: r\noption timeout\nA->>B: s\nend\n\
             break when\nA->>B: t\nend\n\
             opt maybe\nA->>B: u");
        assert!(
            matches!(&s.events[0], Event::Note(n) if n.side == Side::Right && n.a == 0 && n.b == 0)
        );
        assert!(
            matches!(&s.events[1], Event::Note(n) if n.side == Side::Over && n.a == 0 && n.b == 1)
        );
        let shape: Vec<String> = s
            .events
            .iter()
            .map(|e| match e {
                Event::Message(m) => m.text.clone(),
                Event::Note(_) => "note".into(),
                Event::Open(k, label, color) => {
                    format!("{}[{label}]{}", k.keyword(), if color.is_some() { "#" } else { "" })
                }
                Event::Section(label) => format!("|{label}"),
                Event::Close => "end".into(),
                Event::Activate(_) | Event::Deactivate(_) => "act".into(),
            })
            .collect();
        assert_eq!(
            shape,
            [
                "note",
                "note",
                "loop[Every minute]",
                "alt[ok]",
                "x",
                "|failed",
                "y",
                "end",
                "end",
                "rect[]#",
                "z",
                "end",
                "par[one]",
                "p",
                "|two",
                "q",
                "end",
                "critical[c]",
                "r",
                "|timeout",
                "s",
                "end",
                "break[when]",
                "t",
                "end",
                "opt[maybe]",
                "u",
                // Left open: closed at the end.
                "end",
            ]
        );
    }

    #[test]
    fn boxes_keep_their_members_together() {
        let s = seq("sequenceDiagram\n\
             participant A\n\
             box Aqua Backend\nparticipant B\nparticipant C\nend\n\
             box rgb(10, 20, 30)\nparticipant D\nend\n\
             box Plain title\nparticipant E\nend\n\
             A->>C: x\nC->>B: y\nD->>E: z");
        assert_eq!(ids(&s), ["A", "B", "C", "D", "E"]);
        assert_eq!(s.groups.len(), 3);
        assert_eq!(s.groups[0].title, "Backend");
        assert!(matches!(s.groups[0].color, Some(Color::Rgba(0x00ffffff))));
        assert!(matches!(s.groups[1].color, Some(Color::Rgba(0x0a141eff))));
        assert_eq!(s.groups[1].title, "");
        assert_eq!(s.groups[2].title, "Plain title");
        assert!(s.groups[2].color.is_none());
        let groups: Vec<Option<usize>> = s.participants.iter().map(|p| p.group).collect();
        assert_eq!(groups, [None, Some(0), Some(0), Some(1), Some(2)]);

        // Mentioned before its box, then declared in it: moved next to the
        // box's other members, and the messages follow.
        let s =
            seq("sequenceDiagram\nB->>A: x\nbox G\nparticipant C\nparticipant B\nend\nA->>D: y");
        assert_eq!(ids(&s), ["B", "C", "A", "D"]);
        assert_eq!((messages(&s)[0].from, messages(&s)[0].to), (0, 2));
    }

    #[test]
    fn autonumber_titles_comments_and_semicolons() {
        let s = seq("sequenceDiagram\n\
             title: Login\n\
             %% a comment\n\
             accDescr {\n  many\n  lines\n}\n\
             A->>B: before\n\
             autonumber 10 5\n\
             A->>B: one; B->>A: two #59; still two\n\
             autonumber off\n\
             A->>B: after");
        assert_eq!(s.title, "Login");
        let m = messages(&s);
        let nums: Vec<Option<u32>> = m.iter().map(|m| m.number).collect();
        assert_eq!(nums, [None, Some(10), Some(15), None]);
        assert_eq!(m[2].text, "two ; still two");
    }

    #[test]
    fn unreadable_lines_say_which() {
        let err = parse("sequenceDiagram\nA->>B: ok\nthis is not a statement").err().unwrap();
        assert!(err.contains("this is not a statement"), "{err}");
        assert!(parse("sequenceDiagram\nNote nowhere: x").is_err());
        assert!(parse("sequenceDiagram\nA->>: x").is_err());
        assert!(parse("sequenceDiagram\ncreate thing X").is_err());
        let long = format!("sequenceDiagram\n{}", "ü".repeat(200));
        assert!(parse(&long).err().unwrap().ends_with("…”"));
    }

    #[test]
    fn stray_ends_and_sections_are_ignored() {
        let s = seq("sequenceDiagram\nend\nelse x\nA->>B: x\nend");
        assert_eq!(messages(&s).len(), 1);
        assert_eq!(s.events.len(), 1);
    }

    #[test]
    fn too_big_says_so() {
        let many = (0..100).map(|i| format!("participant P{i}")).collect::<Vec<_>>().join("\n");
        let err = parse(&format!("sequenceDiagram\n{many}")).err().unwrap();
        assert!(err.contains("too big") && err.contains("participants"), "{err}");
        let deep = "loop x\n".repeat(MAX_DEPTH + 1);
        let err = parse(&format!("sequenceDiagram\n{deep}A->>B: x")).err().unwrap();
        assert!(err.contains("deep"), "{err}");
        let long = "A->>B: x\n".repeat(MAX_EVENTS + 1);
        let err = parse(&format!("sequenceDiagram\n{long}")).err().unwrap();
        assert!(err.contains("messages"), "{err}");
        let boxes = "box x\nend\n".repeat(MAX_GROUPS + 1);
        assert!(parse(&format!("sequenceDiagram\n{boxes}")).err().unwrap().contains("boxes"));
    }

    #[test]
    fn long_lines_stay_quick() {
        // Each would take seconds if a line's scan grew with its square.
        let long = format!("sequenceDiagram\nparticipant Z\n{}", "->".repeat(MAX_STATEMENT));
        assert!(parse(&long).err().unwrap().contains("too long"));
        let arrows = format!("sequenceDiagram\nparticipant Z\nA{}B: x", "->".repeat(1000));
        let s = seq(&arrows);
        assert_eq!(messages(&s).len(), 1);
        let hashes = format!("sequenceDiagram\nA->>B: {}", "#".repeat(MAX_STATEMENT - 20));
        assert_eq!(
            messages(&seq(&hashes))[0].text.chars().count(),
            super::super::MAX_LABEL_CHARS + 1
        );
    }
}
