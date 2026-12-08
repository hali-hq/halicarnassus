//! Marks on a list's scrollbar (`set-list-marks`): a plugin's landmarks
//! for its rows, and where the scrollbar puts them.
//!
//! The bar (`crate::ui::scrollbar`) measures a list in rows, and marks sit
//! at their row on the same scale, so they stay put as GPUI measures rows.
//! It bins them when the list or its marks change, not on every frame.

use std::rc::Rc;

use gpui::{
    AnyElement, Bounds, InteractiveElement as _, IntoElement as _, ParentElement as _, Pixels,
    SharedString, Styled as _, Window, div, fill, point, prelude::FluentBuilder as _, px, size,
};

use crate::ui::{fonts, theme};

use super::runtime::t;

/// The most marks a list keeps, and the longest title and detail.
const MAX_MARKS: usize = 10_000;
const MAX_TITLE: usize = 80;
const MAX_DETAIL: usize = 240;

/// How urgent an emphasis is: where marks crowd, the higher shows. Muted
/// (0) shows only while the scrollbar does.
pub fn rank(emphasis: t::ListMarkEmphasis) -> u8 {
    match emphasis {
        t::ListMarkEmphasis::Muted => 0,
        t::ListMarkEmphasis::Accent => 1,
        t::ListMarkEmphasis::Danger => 2,
        t::ListMarkEmphasis::Attention => 3,
        t::ListMarkEmphasis::Pinned => 4,
    }
}

/// One mark, as the plugin gave it, cut to size.
#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub row: usize,
    pub emphasis: t::ListMarkEmphasis,
    pub title: SharedString,
    pub detail: SharedString,
    /// Unix seconds.
    pub at: Option<u64>,
}

/// A list's marks, sorted by row.
pub type Marks = Rc<[Mark]>;

/// The plugin's marks, cut to size and sorted by row.
pub fn from_wit(marks: Vec<t::ListMark>) -> Marks {
    let mut marks: Vec<Mark> = marks
        .into_iter()
        .take(MAX_MARKS)
        .map(|m| Mark {
            row: m.row as usize,
            emphasis: m.emphasis,
            title: cut(m.title, MAX_TITLE),
            detail: cut(m.detail, MAX_DETAIL),
            at: m.at,
        })
        .collect();
    marks.sort_by_key(|m| m.row);
    marks.into()
}

/// `text`, at most `max` characters of it.
fn cut(text: String, max: usize) -> SharedString {
    match text.char_indices().nth(max) {
        Some((end, _)) => {
            let mut text = text;
            text.truncate(end);
            text.push('…');
            text.into()
        }
        None => text.into(),
    }
}

/// How far in from each end of the track marks start, so the first and
/// last sit inside the track's rounded ends.
const MARK_INSET: f32 = 4.;

/// Where row `row`'s mark sits on a track `track` px long, for `rows`
/// rows: the middle of the row's share, between the insets.
pub fn mark_y(row: usize, rows: usize, track: f32) -> f32 {
    let rows = rows.max(1) as f32;
    let inner = (track - MARK_INSET * 2.).max(0.);
    (MARK_INSET + (row as f32 + 0.5) / rows * inner).clamp(0., track)
}

/// One stretch of the track and the mark drawn for it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bin {
    /// Where its mark is drawn (px down the track).
    pub y: f32,
    /// The mark it shows (an index into the marks): the most urgent, the
    /// first of those.
    pub mark: usize,
    /// How many marks fall in it.
    pub count: usize,
    /// Whether they're of more than one emphasis.
    pub mixed: bool,
}

/// The marks drawn on a track `track` px long for `rows` rows: one per
/// fixed `size` px stretch, so marks a few px apart don't chain into one.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a mark's y is between 0 and the track's length: its bin"
)]
pub fn bins(marks: &[Mark], rows: usize, track: f32, size: f32) -> Vec<Bin> {
    let size = size.max(1.);
    let mut bins: Vec<(usize, Bin)> = Vec::new();
    for (ix, mark) in marks.iter().enumerate() {
        if mark.row >= rows {
            continue;
        }
        let y = mark_y(mark.row, rows, track);
        let slot = (y / size) as usize;
        match bins.last_mut() {
            Some((at, bin)) if *at == slot => {
                bin.count += 1;
                let shown = marks[bin.mark].emphasis;
                bin.mixed |= mark.emphasis != shown;
                if rank(mark.emphasis) > rank(shown) {
                    bin.mark = ix;
                    bin.y = y;
                }
            }
            _ => bins.push((slot, Bin { y, mark: ix, count: 1, mixed: false })),
        }
    }
    bins.into_iter().map(|(_, bin)| bin).collect()
}

/// The bin a pointer `y` px down the track points at: the nearest within
/// `reach` px, the more urgent of two as near. `shown` says which bins
/// draw now (all while the bar shows; at rest, those that stay).
pub fn hit(
    bins: &[Bin],
    marks: &[Mark],
    y: f32,
    reach: f32,
    shown: impl Fn(&Bin) -> bool,
) -> Option<usize> {
    bins.iter()
        .enumerate()
        .filter(|(_, bin)| shown(bin) && (bin.y - y).abs() <= reach)
        .min_by(|(_, a), (_, b)| {
            let (da, db) = ((a.y - y).abs(), (b.y - y).abs());
            da.total_cmp(&db).then(rank(marks[b.mark].emphasis).cmp(&rank(marks[a.mark].emphasis)))
        })
        .map(|(ix, _)| ix)
}

/// Where a mark of `emphasis` is drawn on a vertical lane `lane` px wide
/// whose right edge is `right`, centred at `y`: its box and colour. At
/// rest (`active` false) it's smaller and faint, a muted one not at all;
/// `hovered` makes it larger.
fn shape(
    emphasis: t::ListMarkEmphasis,
    right: Pixels,
    lane: f32,
    y: Pixels,
    active: bool,
    hovered: bool,
) -> Option<(Bounds<Pixels>, gpui::Hsla, bool)> {
    use t::ListMarkEmphasis as E;
    let centre = right - px(lane / 2.);
    // (width, height, right-aligned, round, colour)
    let (w, h, flush, round, color) = match (emphasis, active, hovered) {
        (E::Muted, false, _) => return None,
        (E::Muted, true, _) => (8., 1., false, false, theme::text_faint().opacity(0.65)),
        (E::Accent, false, _) => (5., 1.5, false, false, theme::accent().opacity(0.33)),
        (E::Accent, true, false) => (7., 2., false, false, theme::accent().opacity(0.88)),
        (E::Accent, true, true) => (10., 3., false, false, theme::accent()),
        (E::Danger, false, _) => (4., 2., true, false, theme::danger().opacity(0.45)),
        (E::Danger, true, false) => (5.5, 2.5, true, false, theme::danger().opacity(0.92)),
        (E::Danger, true, true) => (9., 3.5, true, false, theme::danger()),
        (E::Attention, false, _) => (5., 5., false, true, theme::warning().opacity(0.92)),
        (E::Attention, true, false) => (6., 6., false, true, theme::warning()),
        (E::Attention, true, true) => (8., 8., false, true, theme::warning()),
        (E::Pinned, false, _) => (5., 5., false, true, theme::accent().opacity(0.92)),
        (E::Pinned, true, false) => (6., 6., false, true, theme::accent()),
        (E::Pinned, true, true) => (8., 8., false, true, theme::accent()),
    };
    let left = if flush { right - px(2. + w) } else { centre - px(w / 2.) };
    Some((Bounds::new(point(left, y - px(h / 2.)), size(px(w), px(h))), color, round))
}

/// Paint the marks of `bins` on a vertical strip `strip` whose lane is
/// `lane` px wide at its right edge (less `edge`).
#[expect(clippy::too_many_arguments, reason = "the strip's geometry, given by the bar")]
pub fn paint(
    bins: &[Bin],
    marks: &[Mark],
    strip: Bounds<Pixels>,
    edge: f32,
    lane: f32,
    active: bool,
    hovered: Option<usize>,
    window: &mut Window,
) {
    let right = strip.right() - px(edge);
    for (ix, bin) in bins.iter().enumerate() {
        let y = strip.top() + px(bin.y);
        let is_hovered = hovered == Some(ix);
        let emphasis = marks[bin.mark].emphasis;
        let Some((bounds, color, round)) = shape(emphasis, right, lane, y, active, is_hovered)
        else {
            continue;
        };
        if round {
            // A soft halo around the dot.
            let halo = bounds.dilate(px(if active { 3.5 } else { 3. }));
            window.paint_quad(fill(halo, color.opacity(0.22)).corner_radii(halo.size.width / 2.));
        }
        let radius = if round { bounds.size.width / 2. } else { bounds.size.height / 2. };
        window.paint_quad(fill(bounds, color).corner_radii(radius));
    }
}

/// The card a pointed-at bin shows: its mark's title, when it was, how many
/// marks the bin stands for, and two lines of what's there; at most
/// `max_w` px wide.
pub fn card(bin: &Bin, marks: &[Mark], max_w: f32) -> AnyElement {
    let mark = &marks[bin.mark];
    let when = mark.at.map(|at| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        super::cli::ago(at, now)
    });
    let note = (bin.count > 1).then(|| {
        if bin.mixed {
            format!("{} landmarks here", bin.count)
        } else {
            format!("+{} more", bin.count - 1)
        }
    });
    let header = [Some(mark.title.to_string()), when, note].into_iter().flatten();
    let dot = match mark.emphasis {
        t::ListMarkEmphasis::Muted => theme::text_faint(),
        t::ListMarkEmphasis::Accent => theme::accent(),
        t::ListMarkEmphasis::Danger => theme::danger(),
        t::ListMarkEmphasis::Attention => theme::warning(),
        t::ListMarkEmphasis::Pinned => theme::accent(),
    };
    // Laid out on its own, so it takes the interface's font and text size
    // itself.
    div()
        .id("list-mark-card")
        .max_w(px(max_w))
        .flex()
        .flex_col()
        .gap(fonts::scaled(3.))
        .px(fonts::scaled(10.))
        .py(fonts::scaled(7.))
        .rounded(px(10.))
        .bg(theme::surface_raised())
        .border_1()
        .border_color(theme::border_strong())
        .shadow_md()
        .font_family(fonts::ui())
        .text_size(fonts::scaled(12.))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.))
                .child(div().flex_none().size(px(6.)).rounded_full().bg(dot))
                .child(
                    div()
                        .min_w_0()
                        .text_color(theme::text_muted())
                        .text_ellipsis()
                        .child(header.collect::<Vec<_>>().join(" · ")),
                ),
        )
        .when(!mark.detail.is_empty(), |d| {
            d.child(div().text_color(theme::text()).line_clamp(2).child(mark.detail.clone()))
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use t::ListMarkEmphasis as Emphasis;

    fn mark(row: usize, emphasis: Emphasis) -> Mark {
        Mark { row, emphasis, title: "t".into(), detail: "".into(), at: None }
    }

    #[test]
    fn marks_are_cut_and_sorted() {
        let wit = |row, title: &str| t::ListMark {
            row,
            emphasis: t::ListMarkEmphasis::Danger,
            title: title.into(),
            detail: "é".repeat(300),
            at: Some(5),
        };
        let marks = from_wit(vec![wit(9, "late"), wit(2, &"x".repeat(100))]);
        assert_eq!(marks.iter().map(|m| m.row).collect::<Vec<_>>(), [2, 9]);
        assert_eq!(marks[0].title.chars().count(), MAX_TITLE + 1);
        assert_eq!(marks[0].detail.chars().count(), MAX_DETAIL + 1);
        assert_eq!(marks[1].title, "late");
        assert_eq!(marks[1].emphasis, Emphasis::Danger);
    }

    #[test]
    fn a_pinned_mark_keeps_its_spot_next_to_urgent_ones() {
        // An approval and a failure crowd the pinned mark's bin: it shows,
        // and a click there reaches it.
        let marks =
            [mark(2, Emphasis::Attention), mark(3, Emphasis::Pinned), mark(4, Emphasis::Danger)];
        let bins = bins(&marks, 100, 48., 4.);
        assert_eq!(bins.len(), 1);
        assert_eq!(bins[0].mark, 1);
        assert_eq!(hit(&bins, &marks, bins[0].y, 6., |_| true), Some(0));
    }

    #[test]
    fn crowded_marks_show_the_most_urgent_per_fixed_bin() {
        // Marks a row apart on a short track (40 px between its 4 px insets):
        // rows 0–9 of 100 fall in the 4–8 px bin and row 10 in the next; no
        // chaining into one.
        let marks: Vec<Mark> = (0..=10)
            .map(|row| mark(row, if row == 3 { Emphasis::Attention } else { Emphasis::Accent }))
            .collect();
        let bins = bins(&marks, 100, 48., 4.);
        assert_eq!(bins.len(), 2);
        assert_eq!(bins[0].mark, 3);
        assert_eq!(bins[0].count, 10);
        assert!(bins[0].mixed);
        assert_eq!(bins[1], Bin { y: mark_y(10, 100, 48.), mark: 10, count: 1, mixed: false });
        // Rows past the end (a list that shrank) draw nothing.
        assert!(super::bins(&[mark(5, Emphasis::Danger)], 3, 40., 4.).is_empty());
    }

    #[test]
    fn the_pointer_takes_the_nearest_mark_then_the_most_urgent() {
        let marks =
            [mark(10, Emphasis::Accent), mark(12, Emphasis::Danger), mark(80, Emphasis::Muted)];
        let bins = bins(&marks, 100, 100., 1.);
        let all = |_: &Bin| true;
        let (y10, y12) = (mark_y(10, 100, 100.), mark_y(12, 100, 100.));
        assert_eq!(hit(&bins, &marks, y10 + 0.2, 8., all), Some(0));
        assert_eq!(hit(&bins, &marks, (y10 + y12) / 2., 8., all), Some(1));
        assert_eq!(hit(&bins, &marks, y12, 8., all), Some(1));
        assert_eq!(hit(&bins, &marks, 50., 8., all), None);
        // At rest, muted marks aren't there to point at.
        let y80 = mark_y(80, 100, 100.);
        let at_rest = |b: &Bin| rank(marks[b.mark].emphasis) > 0;
        assert_eq!(hit(&bins, &marks, y80, 8., at_rest), None);
        assert_eq!(hit(&bins, &marks, y80, 8., all), Some(2));
        // The first and last marks sit inside the track's ends.
        assert_eq!(mark_y(0, 1, 100.), 50.);
        assert!(
            mark_y(0, 1000, 100.) >= MARK_INSET && mark_y(999, 1000, 100.) <= 100. - MARK_INSET
        );
    }
}
