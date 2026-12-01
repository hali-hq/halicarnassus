//! Laying a sequence out: columns across, events down.
//!
//! Columns are spaced by their headers' widths, then pushed apart until
//! every message's text, self-message and side note fits between the
//! lifelines it spans. Then the events walk down the page from one cursor,
//! each taking the height its text needs. Fragments are framed when they
//! close, around everything drawn inside them (nested ones included).

use hal_sdk::{
    Color, TextMeasure, VectorCircle, VectorPath, VectorRect, VectorScene, VectorSegment,
    VectorShape, VectorText, Weight,
};

use super::{Event, Figure, Fragment, Head, Message, Note, Sequence, Side};
use crate::diagram::{Measure, cylinder_shapes, faded, look, token, wrap};

/// Message text, and notes'.
const MSG_SIZE: f32 = 12.5;
/// Labels wider than these wrap (messages and `Note over` get this per
/// column gap they span).
const MAX_HEAD_W: f32 = 180.;
const MAX_MSG_W: f32 = 220.;
const MAX_NOTE_W: f32 = 220.;
/// Fragment keywords and conditions, `box` titles.
const LABEL_SIZE: f32 = look::SMALL_SIZE;
const NUMBER_SIZE: f32 = 10.;
const TITLE_SIZE: f32 = 15.5;

/// A header box's padding and least size.
const HEAD_PAD: (f32, f32) = (16., 10.);
const HEAD_MIN: (f32, f32) = (72., 38.);
/// An actor's stick figure, over its name.
const FIGURE_H: f32 = 32.;
/// Between header boxes.
const COL_GAP: f32 = 32.;
/// Each side of a message's text, between the lifelines.
const MSG_PAD: f32 = 14.;
/// Between a message's text and its line.
const TEXT_GAP: f32 = 5.;
/// Below each row.
const ROW_GAP: f32 = 16.;
/// Above the first row.
const FIRST_GAP: f32 = 18.;
/// Activation bars, and how far right each nested one sits.
const BAR_W: f32 = 10.;
const BAR_STEP: f32 = 5.;
/// A self-message's loop.
const LOOP: (f32, f32) = (30., 18.);
const NOTE_PAD: (f32, f32) = (10., 6.);
/// Between a side note and its lifeline; how far a note over lifelines
/// reaches past them.
const NOTE_GAP: f32 = 10.;
const NOTE_OVER: f32 = 18.;
/// A frame around its contents, its title tab's padding.
const FRAME_PAD: f32 = 10.;
const TAB_PAD: (f32, f32) = (8., 3.);
/// A `box` around its headers, and its title's room.
const GROUP_PAD: f32 = 10.;
const GROUP_TITLE: f32 = 20.;
/// Lifelines longer than this get their headers again at the bottom.
const MIRROR_AFTER: f32 = 320.;
/// A source color's opacity at most, for tints behind text: Mermaid
/// examples pick pale colors for a light page, which glare on a dark one.
const TINT_ALPHA: u32 = 0x1a;
/// Room for text drawn wider than measured. Scaled (inline, or zoomed), the
/// host draws text up to 3% larger (its sizes snap to twelve steps an
/// octave) and the system font's small sizes run wider still: notes came
/// out about 8% wider than `measure-text` said.
const TEXT_HEADROOM: f32 = 1.1;

/// Extents, as they grow.
#[derive(Clone, Copy, Debug)]
struct Span {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl Span {
    fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> Span {
        Span { x0: x0.min(x1), y0: y0.min(y1), x1: x0.max(x1), y1: y0.max(y1) }
    }

    fn union(self, o: Span) -> Span {
        Span {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
        }
    }
}

/// What the shapes go in: layers, drawn bottom first.
struct Canvas {
    /// `box` and `rect` tints.
    back: Vec<VectorShape>,
    lifelines: Vec<VectorShape>,
    bars: Vec<VectorShape>,
    /// Over the bars, as Mermaid draws them: the tabs and conditions mask
    /// what they cross.
    frames: Vec<VectorShape>,
    /// Messages, notes and headers.
    front: Vec<VectorShape>,
    extent: Option<Span>,
}

impl Canvas {
    fn grow(&mut self, s: Span) {
        self.extent = Some(self.extent.map_or(s, |e| e.union(s)));
    }
}

/// A condition and its measured size.
type Condition = (String, (f32, f32));

/// A fragment being laid out.
struct Frame {
    kind: Fragment,
    /// Its condition's size, measured.
    label: Option<Condition>,
    color: Option<Color>,
    top: f32,
    /// The tab's height (its keyword's and condition's), none for `rect`.
    tab_h: f32,
    /// `else` / `and` / `option`: where, and their conditions.
    sections: Vec<(f32, Option<Condition>)>,
    /// Across what's been drawn inside it.
    ink: Option<(f32, f32)>,
}

impl Frame {
    fn ink(&mut self, x0: f32, x1: f32) {
        let (a, b) = (x0.min(x1), x0.max(x1));
        self.ink = Some(self.ink.map_or((a, b), |(p, q)| (p.min(a), q.max(b))));
    }
}

pub(super) fn layout(seq: &Sequence, m: &mut dyn Measure) -> VectorScene {
    let sizes = Sizes::measure(seq, m);
    let n = seq.participants.len();

    // Headers: a box, or a figure over the name.
    let head: Vec<(f32, f32)> = seq
        .participants
        .iter()
        .zip(&sizes.heads)
        .map(|(p, &(tw, th))| match p.figure {
            Figure::Actor => (tw.max(36.), FIGURE_H + 4. + th),
            figure => {
                let w = (tw + HEAD_PAD.0 * 2.).max(HEAD_MIN.0);
                let h = (th + HEAD_PAD.1 * 2.).max(HEAD_MIN.1);
                match figure {
                    Figure::Database => (w, h + 10.),
                    Figure::Collections => (w + 4., h + 4.),
                    _ => (w, h),
                }
            }
        })
        .collect();
    let centers = columns(seq, &head, &sizes);

    let mut canvas = Canvas {
        back: Vec::new(),
        lifelines: Vec::new(),
        frames: Vec::new(),
        bars: Vec::new(),
        front: Vec::new(),
        extent: None,
    };

    // Down the page: the title, `box` titles, then the headers.
    let mut y = 0.;
    if !seq.title.is_empty() {
        y += sizes.title.1 + 14.;
    }
    let grouped = !seq.groups.is_empty();
    let group_top = y;
    if grouped {
        y += GROUP_PAD;
        if seq.groups.iter().any(|g| !g.title.is_empty()) {
            y += GROUP_TITLE;
        }
    }
    let head_h = head.iter().map(|h| h.1).fold(0., f32::max);
    let head_top = y;
    let life_top = head_top + head_h;
    for (i, p) in seq.participants.iter().enumerate() {
        let (w, h) = head[i];
        let s = Span::new(centers[i] - w / 2., life_top - h, centers[i] + w / 2., life_top);
        header(&mut canvas, p.figure, &sizes.head_labels[i], sizes.heads[i], s);
    }

    // The events.
    let mut walk = Walk {
        centers: &centers,
        y: life_top + FIRST_GAP,
        anchor: life_top + FIRST_GAP,
        active: vec![Vec::new(); n],
        frames: Vec::new(),
        canvas: &mut canvas,
    };
    for (i, (event, size)) in seq.events.iter().zip(&sizes.events).enumerate() {
        walk.event(event, &sizes.event_labels[i], *size, &sizes);
    }
    while !walk.frames.is_empty() {
        walk.close(&sizes);
    }
    let life_end = walk.y + 4.;
    for p in 0..n {
        while let Some(start) = walk.active[p].pop() {
            let level = walk.active[p].len() + 1;
            walk.bar(p, level, start, life_end - 4.);
        }
    }

    for &c in &centers {
        canvas.lifelines.push(
            VectorPath::new((c, life_top))
                .line_to((c, life_end))
                .stroke(faded("text", 0.14), look::STROKE)
                .dashed(4., 4.)
                .into(),
        );
        canvas.grow(Span::new(c, life_top, c, life_end));
    }
    let mut bottom = life_end;
    if life_end - life_top > MIRROR_AFTER {
        for (i, p) in seq.participants.iter().enumerate() {
            let (w, h) = head[i];
            let s = Span::new(centers[i] - w / 2., life_end, centers[i] + w / 2., life_end + h);
            header(&mut canvas, p.figure, &sizes.head_labels[i], sizes.heads[i], s);
        }
        bottom += head_h;
    }

    // `box` groups, around their headers, top to bottom.
    for (gi, group) in seq.groups.iter().enumerate() {
        let members: Vec<usize> =
            (0..n).filter(|&i| seq.participants[i].group == Some(gi)).collect();
        let (Some(&first), Some(&last)) = (members.first(), members.last()) else { continue };
        let x0 = centers[first] - head[first].0 / 2. - GROUP_PAD;
        let x1 = centers[last] + head[last].0 / 2. + GROUP_PAD;
        let s = Span::new(x0, group_top, x1, bottom + GROUP_PAD);
        let fill = group.color.clone().map_or_else(|| faded("text", 0.035), tint);
        canvas.back.push(
            VectorRect::new(s.x0, s.y0, s.x1 - s.x0, s.y1 - s.y0)
                .radius(look::RADIUS + 2.)
                .fill(fill)
                .stroke(look::GROUP_STROKE, look::STROKE)
                .into(),
        );
        if !group.title.is_empty() {
            canvas.front.push(
                VectorText::new(
                    (x0 + x1) / 2.,
                    group_top + GROUP_PAD / 2. + GROUP_TITLE / 2.,
                    group.title.clone(),
                    LABEL_SIZE,
                )
                .color(look::TEXT_MUTED)
                .weight(Weight::Semibold)
                .center()
                .into(),
            );
        }
        canvas.grow(s);
    }

    // The title, centred over it all.
    let extent = canvas.extent.unwrap_or_else(|| Span::new(0., 0., 1., 1.));
    let mut extent = extent;
    if !seq.title.is_empty() {
        let (tw, th) = sizes.title;
        let cx = (extent.x0 + extent.x1) / 2.;
        canvas.front.push(
            VectorText::new(cx, th / 2., seq.title.clone(), TITLE_SIZE)
                .color(look::TEXT)
                .weight(Weight::Semibold)
                .center()
                .into(),
        );
        extent = extent.union(Span::new(cx - tw / 2., 0., cx + tw / 2., th));
    }

    let (dx, dy) = (look::MARGIN - extent.x0, look::MARGIN - extent.y0);
    let Canvas { back, lifelines, bars, frames, front, .. } = canvas;
    let shapes = [back, lifelines, bars, frames, front].into_iter().flatten();
    VectorScene::new(
        extent.x1 - extent.x0 + look::MARGIN * 2.,
        extent.y1 - extent.y0 + look::MARGIN * 2.,
    )
    .contain()
    .shapes(shapes.map(|s| moved(s, dx, dy)))
}

/// Every text's size, measured once (and once more for what wraps).
struct Sizes {
    heads: Vec<(f32, f32)>,
    head_labels: Vec<String>,
    title: (f32, f32),
    /// Each event's text: a message's, a note's, a fragment's condition.
    events: Vec<(f32, f32)>,
    event_labels: Vec<String>,
    /// Each fragment's keyword, by [`Fragment`] order.
    keywords: Vec<(f32, f32)>,
}

const KINDS: [Fragment; 7] = [
    Fragment::Loop,
    Fragment::Alt,
    Fragment::Opt,
    Fragment::Par,
    Fragment::Critical,
    Fragment::Break,
    Fragment::Rect,
];

impl Sizes {
    fn measure(seq: &Sequence, m: &mut dyn Measure) -> Sizes {
        let mut texts: Vec<TextMeasure> = Vec::new();
        texts.extend(
            seq.participants
                .iter()
                .map(|p| TextMeasure::new(&p.label, look::TEXT_SIZE).weight(Weight::Medium)),
        );
        texts.push(TextMeasure::new(&seq.title, TITLE_SIZE).weight(Weight::Semibold));
        texts.extend(seq.events.iter().map(|e| match e {
            Event::Message(msg) => TextMeasure::new(&msg.text, MSG_SIZE),
            Event::Note(note) => TextMeasure::new(&note.text, MSG_SIZE),
            Event::Open(_, label, _) | Event::Section(label) => {
                TextMeasure::new(bracketed(label), LABEL_SIZE)
            }
            Event::Activate(_) | Event::Deactivate(_) | Event::Close => {
                TextMeasure::new("", MSG_SIZE)
            }
        }));
        texts.extend(
            KINDS
                .iter()
                .map(|k| TextMeasure::new(k.keyword(), LABEL_SIZE).weight(Weight::Semibold)),
        );
        let mut sized = m.measure(&texts);
        sized.resize(texts.len(), (0., 0.));
        let n = seq.participants.len();
        let e = seq.events.len();
        let mut again = Vec::new();
        for (i, text) in texts.iter_mut().enumerate().take(n) {
            if sized[i].0 > MAX_HEAD_W {
                let wrapped = wrap(&text.content, sized[i].0, MAX_HEAD_W);
                if wrapped != text.content {
                    text.content = wrapped;
                    again.push(i);
                }
            }
        }
        for (j, event) in seq.events.iter().enumerate() {
            let max = match event {
                Event::Message(msg) => MAX_MSG_W * msg.from.abs_diff(msg.to).max(1) as f32,
                Event::Note(Note { side: Side::Over, a, b, .. }) => {
                    MAX_NOTE_W * a.abs_diff(*b).max(1) as f32
                }
                Event::Note(_) => MAX_NOTE_W,
                _ => continue,
            };
            let i = n + 1 + j;
            if sized[i].0 > max {
                let wrapped = wrap(&texts[i].content, sized[i].0, max);
                if wrapped != texts[i].content {
                    texts[i].content = wrapped;
                    again.push(i);
                }
            }
        }
        if !again.is_empty() {
            let wrapped: Vec<TextMeasure> = again.iter().map(|&i| texts[i].clone()).collect();
            for (k, size) in m.measure(&wrapped).into_iter().enumerate().take(again.len()) {
                sized[again[k]] = size;
            }
        }
        for (t, size) in texts.iter().zip(sized.iter_mut()) {
            if t.content.is_empty() {
                // Nothing takes no room.
                *size = (0., 0.);
            } else {
                size.0 *= TEXT_HEADROOM;
            }
        }
        let mut labels = texts.into_iter().map(|t| t.content);
        let head_labels: Vec<String> = labels.by_ref().take(n).collect();
        let _title = labels.next();
        let event_labels: Vec<String> = labels.take(e).collect();
        Sizes {
            heads: sized[..n].to_vec(),
            head_labels,
            title: sized[n],
            events: sized[n + 1..n + 1 + e].to_vec(),
            event_labels,
            keywords: sized[n + 1 + e..].to_vec(),
        }
    }

    fn keyword(&self, kind: Fragment) -> (f32, f32) {
        let ix = KINDS.iter().position(|k| *k == kind).unwrap_or(0);
        self.keywords.get(ix).copied().unwrap_or_default()
    }
}

/// `[condition]`, or nothing.
fn bracketed(label: &str) -> String {
    if label.is_empty() { String::new() } else { format!("[{label}]") }
}

/// Each participant's lifeline x: headers apart, then wider where text
/// between them needs it.
fn columns(seq: &Sequence, head: &[(f32, f32)], sizes: &Sizes) -> Vec<f32> {
    let n = head.len();
    let group = |i: usize| seq.participants[i].group;
    let mut gaps: Vec<f32> = (0..n.saturating_sub(1))
        .map(|i| {
            let apart = if group(i) != group(i + 1) { GROUP_PAD * 2. } else { 0. };
            (head[i].0 + head[i + 1].0) / 2. + COL_GAP + apart
        })
        .collect();
    // (from, to, room): the gaps from..to together need room.
    let mut needs: Vec<(usize, usize, f32)> = Vec::new();
    for (event, &(tw, _)) in seq.events.iter().zip(&sizes.events) {
        match event {
            Event::Message(Message { from, to, number, .. }) if from != to => {
                let numbered = if number.is_some() { 18. } else { 0. };
                needs.push((
                    (*from).min(*to),
                    (*from).max(*to),
                    tw + MSG_PAD * 2. + BAR_W + numbered,
                ));
            }
            Event::Message(Message { from, .. }) => {
                needs.push((*from, from + 1, (tw + 6.).max(LOOP.0) + MSG_PAD + BAR_W));
            }
            // Beside the rightmost (or leftmost) it names, as `note` draws it.
            Event::Note(Note { side: Side::Right, a, b, .. }) => {
                let p = (*a).max(*b);
                needs.push((p, p + 1, tw + NOTE_PAD.0 * 2. + NOTE_GAP * 2. + BAR_W));
            }
            Event::Note(Note { side: Side::Left, a, b, .. }) if (*a).min(*b) > 0 => {
                let p = (*a).min(*b);
                needs.push((p - 1, p, tw + NOTE_PAD.0 * 2. + NOTE_GAP * 2. + BAR_W));
            }
            _ => {}
        }
    }
    // Narrow spans first, so wide ones only add what's still missing.
    needs.retain(|&(lo, hi, _)| hi < n && lo < hi);
    needs.sort_by_key(|&(lo, hi, _)| hi - lo);
    for (lo, hi, room) in needs {
        let have: f32 = gaps[lo..hi].iter().sum();
        if have < room {
            let more = (room - have) / (hi - lo) as f32;
            for gap in &mut gaps[lo..hi] {
                *gap += more;
            }
        }
    }
    let mut centers = Vec::with_capacity(n);
    let mut x = 0.;
    for i in 0..n {
        centers.push(x);
        x += gaps.get(i).copied().unwrap_or(0.);
    }
    centers
}

/// The events, down the page.
struct Walk<'a> {
    centers: &'a [f32],
    y: f32,
    /// Where the last message (or note) was: activations start and end there.
    anchor: f32,
    /// Each participant's open activations: where they started.
    active: Vec<Vec<f32>>,
    frames: Vec<Frame>,
    canvas: &'a mut Canvas,
}

impl Walk<'_> {
    fn event(&mut self, event: &Event, text: &str, size: (f32, f32), sizes: &Sizes) {
        match event {
            Event::Message(msg) if msg.from == msg.to => self.self_message(msg, text, size),
            Event::Message(msg) => self.message(msg, text, size),
            Event::Note(note) => self.note(note, text, size),
            Event::Activate(p) => {
                self.active[*p].push(self.anchor);
                self.ink_column(*p);
            }
            Event::Deactivate(p) => {
                if let Some(start) = self.active[*p].pop() {
                    let level = self.active[*p].len() + 1;
                    self.bar(*p, level, start, self.anchor);
                }
            }
            Event::Open(kind, label, color) => {
                let label = (!label.is_empty()).then(|| (bracketed(label), size));
                let tab_h = if *kind == Fragment::Rect {
                    0.
                } else {
                    sizes.keyword(*kind).1.max(size.1) + TAB_PAD.1 * 2.
                };
                self.y += 4.;
                let top = self.y;
                self.frames.push(Frame {
                    kind: *kind,
                    label,
                    color: color.clone(),
                    top,
                    tab_h,
                    sections: Vec::new(),
                    ink: None,
                });
                self.y = top + tab_h + 10.;
            }
            Event::Section(label) => {
                if self.frames.is_empty() {
                    return;
                }
                self.y += 2.;
                let at = self.y;
                let label = (!label.is_empty()).then(|| (bracketed(label), size));
                if let Some(frame) = self.frames.last_mut() {
                    frame.sections.push((at, label));
                }
                self.y = at + if size.1 > 0. { size.1 + 4. + 10. } else { 10. };
            }
            Event::Close => {
                if !self.frames.is_empty() {
                    self.close(sizes);
                }
            }
        }
    }

    /// Where a message meets `p`'s lifeline, or its top activation's side.
    fn edge(&self, p: usize, right: bool) -> f32 {
        let c = self.centers[p];
        let level = self.active[p].len();
        if level == 0 {
            return c;
        }
        let mid = c + (level - 1) as f32 * BAR_STEP;
        if right { mid + BAR_W / 2. } else { mid - BAR_W / 2. }
    }

    fn message(&mut self, msg: &Message, text: &str, (tw, th): (f32, f32)) {
        let line_y = self.y + if th > 0. { th + TEXT_GAP } else { 2. };
        if msg.activate {
            self.active[msg.to].push(line_y);
        }
        let right = self.centers[msg.to] > self.centers[msg.from];
        let x0 = self.edge(msg.from, right);
        let x1 = self.edge(msg.to, !right);
        let dir = if right { 1. } else { -1. };
        self.arrow(msg, &[(x0, line_y), (x1, line_y)], dir);
        let mid = (x0 + x1) / 2.;
        if th > 0. {
            self.text(mid, self.y + th / 2., text, tw, th);
        }
        if let Some(n) = msg.number {
            self.number(x0, line_y, n);
        }
        if msg.deactivate
            && let Some(start) = self.active[msg.from].pop()
        {
            let level = self.active[msg.from].len() + 1;
            self.bar(msg.from, level, start, line_y);
        }
        self.ink(mid - tw / 2., mid + tw / 2.);
        self.ink_column(msg.from);
        self.ink_column(msg.to);
        self.canvas.grow(Span::new(mid - tw / 2., self.y, mid + tw / 2., line_y + 4.));
        self.anchor = line_y;
        self.y = line_y + ROW_GAP;
    }

    /// A message to itself: a loop out to the right and back, its text above.
    fn self_message(&mut self, msg: &Message, text: &str, (tw, th): (f32, f32)) {
        let p = msg.from;
        let top = self.y + if th > 0. { th + TEXT_GAP } else { 2. };
        let bottom = top + LOOP.1;
        let x0 = self.edge(p, true);
        if msg.activate {
            self.active[p].push(bottom);
        }
        let x1 = self.edge(p, true);
        let out = x0.max(x1) + LOOP.0;
        self.arrow(msg, &[(x0, top), (out, top), (out, bottom), (x1, bottom)], -1.);
        if th > 0. {
            let at = x0 + 6.;
            self.canvas.front.push(
                VectorText::new(at, self.y + th / 2., text.to_owned(), MSG_SIZE)
                    .color(look::TEXT)
                    .into(),
            );
            self.canvas.grow(Span::new(at, self.y, at + tw, self.y + th));
        }
        if let Some(n) = msg.number {
            self.number(x0, top, n);
        }
        if msg.deactivate
            && let Some(start) = self.active[p].pop()
        {
            let level = self.active[p].len() + 1;
            self.bar(p, level, start, bottom);
        }
        self.ink(x0, out.max(x0 + 6. + tw));
        self.ink_column(p);
        self.canvas.grow(Span::new(x0, top, out, bottom));
        self.anchor = bottom;
        self.y = bottom + ROW_GAP;
    }

    /// A message's line through `points`, its heads, dotted or not. `dir`
    /// is which way the line runs at its end (1 right, -1 left).
    fn arrow(&mut self, msg: &Message, points: &[(f32, f32)], dir: f32) {
        let (Some(&start), Some(&end)) = (points.first(), points.last()) else { return };
        let stroke = faded(look::EDGE, 0.78);
        let mut line =
            VectorPath::polyline(points.iter().copied()).stroke(stroke.clone(), look::EDGE_WIDTH);
        if msg.dotted {
            line = line.dashed(3., 3.);
        }
        if msg.head == Head::Arrow {
            line = line.arrow();
        }
        self.canvas.front.push(line.into());
        let (x, y) = end;
        match msg.head {
            Head::Cross => {
                let (cx, r) = (x - dir * 5., 4.);
                for (a, b) in [((-r, -r), (r, r)), ((-r, r), (r, -r))] {
                    self.canvas.front.push(
                        VectorPath::new((cx + a.0, y + a.1))
                            .line_to((cx + b.0, y + b.1))
                            .stroke(stroke.clone(), look::EDGE_WIDTH)
                            .into(),
                    );
                }
            }
            Head::Open => {
                self.canvas.front.push(
                    VectorPath::polyline([
                        (x - dir * 7., y - 4.5),
                        (x, y),
                        (x - dir * 7., y + 4.5),
                    ])
                    .stroke(stroke.clone(), look::EDGE_WIDTH)
                    .into(),
                );
            }
            Head::Arrow | Head::None => {}
        }
        if msg.both {
            // The start's head: a short stroke back onto it, against the
            // way the line leaves (a self-message's leaves rightwards).
            let away = if points.len() == 2 { dir } else { 1. };
            self.canvas.front.push(
                VectorPath::new((start.0 + away * 6., start.1))
                    .line_to(start)
                    .stroke(stroke, look::EDGE_WIDTH)
                    .arrow()
                    .into(),
            );
        }
    }

    /// An `autonumber` number, in a dot where the message starts.
    fn number(&mut self, x: f32, y: f32, n: u32) {
        let r = 8.;
        self.canvas.front.push(VectorCircle::new(x, y, r).fill(look::LABEL_BG).into());
        self.canvas.front.push(
            VectorCircle::new(x, y, r)
                .fill(token("accent-soft"))
                .stroke(token("accent"), look::STROKE)
                .into(),
        );
        self.canvas.front.push(
            VectorText::new(x, y, n.to_string(), NUMBER_SIZE)
                .color(token("accent"))
                .weight(Weight::Semibold)
                .center()
                .into(),
        );
        self.ink(x - r, x + r);
        self.canvas.grow(Span::new(x - r, y - r, x + r, y + r));
    }

    fn text(&mut self, cx: f32, cy: f32, text: &str, tw: f32, th: f32) {
        self.canvas.front.push(
            VectorText::new(cx, cy, text.to_owned(), MSG_SIZE).color(look::TEXT).center().into(),
        );
        self.canvas.grow(Span::new(cx - tw / 2., cy - th / 2., cx + tw / 2., cy + th / 2.));
    }

    fn note(&mut self, note: &Note, text: &str, (tw, th): (f32, f32)) {
        let (lo, hi) = (note.a.min(note.b), note.a.max(note.b));
        let w = tw + NOTE_PAD.0 * 2.;
        let h = th + NOTE_PAD.1 * 2.;
        let (x, w) = match note.side {
            Side::Right => (self.edge(hi, true) + NOTE_GAP, w),
            Side::Left => (self.edge(lo, false) - NOTE_GAP - w, w),
            Side::Over => {
                let (a, b) = (self.centers[lo], self.centers[hi]);
                let w = w.max(b - a + NOTE_OVER * 2.).max(48.);
                ((a + b) / 2. - w / 2., w)
            }
        };
        let top = self.y;
        // Opaque backing first so lifelines and activation bars don't bleed through.
        self.canvas
            .front
            .push(VectorRect::new(x, top, w, h).radius(6.).fill(look::LABEL_BG).into());
        self.canvas.front.push(
            VectorRect::new(x, top, w, h)
                .radius(6.)
                .fill(faded("accent", 0.09))
                .stroke(faded("accent", 0.35), look::STROKE)
                .into(),
        );
        if th > 0. {
            self.text(x + w / 2., top + h / 2., text, tw, th);
        }
        self.ink(x, x + w);
        self.canvas.grow(Span::new(x, top, x + w, top + h));
        self.anchor = top + h;
        self.y = top + h + ROW_GAP;
    }

    /// An activation bar on `p`, `level` deep.
    fn bar(&mut self, p: usize, level: usize, start: f32, end: f32) {
        let x = self.centers[p] + level.saturating_sub(1) as f32 * BAR_STEP - BAR_W / 2.;
        let end = end.max(start + 8.);
        self.canvas.bars.push(
            VectorRect::new(x, start, BAR_W, end - start)
                .radius(3.)
                .fill(faded("accent", 0.16))
                .stroke(faded("accent", 0.50), look::STROKE)
                .into(),
        );
        self.canvas.grow(Span::new(x, start, x + BAR_W, end));
    }

    /// Mark `p`'s lifeline and its activations as in the innermost open
    /// frame, so the frame clears them.
    fn ink_column(&mut self, p: usize) {
        let c = self.centers[p];
        let nested = self.active[p].len().saturating_sub(1) as f32 * BAR_STEP;
        self.ink(c - BAR_W, c + BAR_W + nested);
    }

    /// Mark x0..x1 as drawn in the innermost open frame.
    fn ink(&mut self, x0: f32, x1: f32) {
        if let Some(frame) = self.frames.last_mut() {
            frame.ink(x0, x1);
        }
    }

    /// Close the innermost frame: draw it around what's inside, and count
    /// it as drawn in the frame around it.
    fn close(&mut self, sizes: &Sizes) {
        let Some(frame) = self.frames.pop() else { return };
        self.y += 2.;
        let bottom = self.y;
        let (kw, _) = sizes.keyword(frame.kind);
        let tab_w = kw + TAB_PAD.0 * 2.;
        let label_w = frame.label.as_ref().map_or(0., |(_, (w, _))| w + 8.);
        let section_w = frame
            .sections
            .iter()
            .filter_map(|(_, l)| l.as_ref().map(|(_, (w, _))| *w))
            .fold(0., f32::max);
        let least = if frame.kind == Fragment::Rect {
            40.
        } else {
            (tab_w + label_w + 12.).max(section_w + TAB_PAD.0 * 2.)
        };
        let (x0, mut x1) = match frame.ink {
            Some((a, b)) => (a - FRAME_PAD, b + FRAME_PAD),
            None => {
                let c = self.centers.first().copied().unwrap_or(0.);
                (c - FRAME_PAD, c + FRAME_PAD)
            }
        };
        x1 = x1.max(x0 + least);
        let (top, h) = (frame.top, bottom - frame.top);
        let c = &mut *self.canvas;
        if frame.kind == Fragment::Rect {
            let fill = frame.color.map_or_else(|| faded("accent", 0.08), tint);
            c.back.push(VectorRect::new(x0, top, x1 - x0, h).radius(6.).fill(fill).into());
        } else {
            c.frames.push(
                VectorRect::new(x0, top, x1 - x0, h)
                    .radius(8.)
                    .stroke(faded("text", 0.16), look::STROKE)
                    .into(),
            );
            for fill in [token(look::LABEL_BG), faded("text", 0.07)] {
                c.frames.push(
                    VectorRect::new(x0, top, tab_w, frame.tab_h).radius(6.).fill(fill).into(),
                );
            }
            let mid = top + frame.tab_h / 2.;
            c.frames.push(
                VectorText::new(x0 + TAB_PAD.0, mid, frame.kind.keyword(), LABEL_SIZE)
                    .color(look::TEXT_MUTED)
                    .weight(Weight::Semibold)
                    .into(),
            );
            if let Some((label, size)) = &frame.label {
                condition(c, x0 + tab_w + 8., mid, label, *size);
            }
            for (at, label) in &frame.sections {
                c.frames.push(
                    VectorPath::new((x0, *at))
                        .line_to((x1, *at))
                        .stroke(look::NODE_STROKE, look::STROKE)
                        .dashed(4., 3.)
                        .into(),
                );
                if let Some((label, size)) = label {
                    condition(c, x0 + TAB_PAD.0, at + 4. + size.1 / 2., label, *size);
                }
            }
        }
        c.grow(Span::new(x0, top, x1, bottom));
        self.ink(x0, x1);
        self.y = bottom + 10.;
    }
}

/// A fragment's `[condition]`, starting at `x`, on a backing that masks
/// the lifelines and bars it crosses.
fn condition(c: &mut Canvas, x: f32, y: f32, label: &str, (w, h): (f32, f32)) {
    c.frames.push(
        VectorRect::new(x - 3., y - h / 2., w + 6., h).radius(3.).fill(look::LABEL_BG).into(),
    );
    c.frames
        .push(VectorText::new(x, y, label.to_owned(), LABEL_SIZE).color(look::TEXT_MUTED).into());
}

/// A header: the participant's box (or figure) and name, in `s`.
fn header(c: &mut Canvas, figure: Figure, label: &str, (_, th): (f32, f32), s: Span) {
    let (w, h) = (s.x1 - s.x0, s.y1 - s.y0);
    let cx = (s.x0 + s.x1) / 2.;
    let boxed = |x: f32, y: f32, w: f32, h: f32, r: f32| -> VectorShape {
        VectorRect::new(x, y, w, h)
            .radius(r)
            .fill(look::NODE_FILL)
            .stroke(look::NODE_STROKE, look::STROKE)
            .into()
    };
    let name_y = match figure {
        Figure::Box => {
            c.front.push(boxed(s.x0, s.y0, w, h, look::RADIUS));
            s.y0 + h / 2.
        }
        Figure::Collections => {
            c.front.push(boxed(s.x0 + 4., s.y0, w - 4., h - 4., look::RADIUS));
            c.front.push(boxed(s.x0, s.y0 + 4., w - 4., h - 4., look::RADIUS));
            s.y0 + 4. + (h - 4.) / 2.
        }
        Figure::Database => {
            c.front.extend(cylinder_shapes(
                (s.x0, s.y0, s.x1, s.y1),
                faded("series-1", 0.11),
                faded("series-1", 0.50),
                look::STROKE,
                false,
            ));
            s.y0 + h / 2. + 3.
        }
        Figure::Actor => {
            let top = s.y0;
            let stroke = |p: VectorPath| -> VectorShape { p.stroke(look::TEXT_MUTED, 1.4).into() };
            c.front.push(
                VectorCircle::new(cx, top + 6.5, 6.)
                    .fill(look::NODE_FILL)
                    .stroke(look::TEXT_MUTED, 1.4)
                    .into(),
            );
            c.front.push(stroke(VectorPath::new((cx, top + 12.5)).line_to((cx, top + 23.))));
            c.front.push(stroke(
                VectorPath::new((cx - 10., top + 16.)).line_to((cx + 10., top + 16.)),
            ));
            c.front.push(stroke(VectorPath::polyline([
                (cx - 8., top + FIGURE_H),
                (cx, top + 23.),
                (cx + 8., top + FIGURE_H),
            ])));
            top + FIGURE_H + 4. + th / 2.
        }
    };
    c.front.push(
        VectorText::new(cx, name_y, label.to_owned(), look::TEXT_SIZE)
            .weight(Weight::Medium)
            .color(look::TEXT)
            .center()
            .into(),
    );
    c.grow(s);
}

/// A source color as a tint behind text: no more opaque than [`TINT_ALPHA`].
fn tint(color: Color) -> Color {
    match color {
        Color::Rgba(rgba) => Color::Rgba(rgba & !0xff | (rgba & 0xff).min(TINT_ALPHA)),
        other => other,
    }
}

/// `shape`, moved by (`dx`, `dy`).
fn moved(shape: VectorShape, dx: f32, dy: f32) -> VectorShape {
    let at = |(x, y): (f32, f32)| (x + dx, y + dy);
    match shape {
        VectorShape::Path(mut p) => {
            p.start = at(p.start);
            for seg in &mut p.segments {
                *seg = match *seg {
                    VectorSegment::LineTo(to) => VectorSegment::LineTo(at(to)),
                    VectorSegment::CubicTo((c1, c2, to)) => {
                        VectorSegment::CubicTo((at(c1), at(c2), at(to)))
                    }
                };
            }
            VectorShape::Path(p)
        }
        VectorShape::Rect(mut r) => {
            (r.x, r.y) = at((r.x, r.y));
            VectorShape::Rect(r)
        }
        VectorShape::Circle(mut c) => {
            (c.x, c.y) = at((c.x, c.y));
            VectorShape::Circle(c)
        }
        VectorShape::Text(mut t) => {
            (t.x, t.y) = at((t.x, t.y));
            VectorShape::Text(t)
        }
        VectorShape::Hotspot(mut h) => {
            (h.x, h.y) = at((h.x, h.y));
            VectorShape::Hotspot(h)
        }
    }
}

#[cfg(test)]
mod tests;
