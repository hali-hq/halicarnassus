//! `set-list-fill`: the rows of a list from one on fill at least its height.
//!
//! The list's last row takes up what's missing. Its height depends on rows
//! laid out in the same pass, and a list that follows its tail lays the last
//! row out first. So the last row checks, as it's placed, where the first
//! filling row went, and if its height is off has the list lay itself out
//! again in the same frame. A frame later would show: text streaming in
//! would make the rows jump by a line.

use std::{cell::Cell, rc::Rc};

use gpui::{
    AnyElement, App, Bounds, IntoElement, ListState, ParentElement, Pixels, Styled, Window, canvas,
    div, point, px,
};

/// How far off (px) the last row's height can be before it's put right.
const SLACK: Pixels = px(0.01);

/// One frame's filling of a list.
pub struct Fill {
    first: usize,
    last: usize,
    /// How tall the last row is at least.
    height: Cell<Pixels>,
    /// The first filling row placed in this pass, and its top.
    top: Cell<Option<(usize, Pixels)>>,
    /// The heights of the rows `first..last` before this frame, for those
    /// this pass leaves out. Empty when the last row made up nothing.
    known: Vec<Option<Pixels>>,
    /// The list follows its tail, so laying it out again keeps it there.
    following: bool,
    /// It was laid out again in this frame: the list does that once.
    again: Cell<bool>,
}

impl Fill {
    /// Rows `first` to the last of `state`'s `rows` fill it, after `before`
    /// (the last frame's). None when there's no such row.
    pub fn new(
        first: usize,
        rows: usize,
        state: &ListState,
        before: Option<&Self>,
    ) -> Option<Rc<Self>> {
        let last = rows.checked_sub(1).filter(|last| first <= *last)?;
        let height = before.map_or(px(0.), |b| b.height.get());
        // With something made up, the rows all fit: there are few.
        let known = if height > px(0.) {
            (first..last).map(|ix| state.bounds_for_item(ix).map(|b| b.size.height)).collect()
        } else {
            Vec::new()
        };
        Some(Rc::new(Self {
            first,
            last,
            height: Cell::new(height),
            top: Cell::new(None),
            known,
            following: state.is_following_tail(),
            again: Cell::new(false),
        }))
    }

    /// The last row's height so the rows end at the bottom of `view`, with
    /// its top at `at`. 0 if the rows above what was placed have no known
    /// height: they were never all in view, so they fill it by themselves.
    fn wanted(&self, view: Pixels, at: Pixels) -> Pixels {
        let (row, top) = self.top.take().unwrap_or((self.last, at));
        let above: Option<Pixels> = (self.first..row)
            .map(|ix| self.known.get(ix - self.first).copied().flatten())
            .try_fold(px(0.), |sum, height| Some(sum + height?));
        above.map_or(px(0.), |above| (view - above - (at - top)).max(px(0.)))
    }

    /// `element`, the list's row `row`, doing its part. `redraw` draws the list
    /// again, for a height that couldn't be put right in this frame.
    pub fn row(
        self: &Rc<Self>,
        row: usize,
        element: AnyElement,
        redraw: impl FnOnce(&mut App) + 'static,
    ) -> AnyElement {
        if row < self.first || row > self.last {
            return element;
        }
        let fill = self.clone();
        let place = move |bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App| {
            if row < fill.last {
                if fill.top.get().is_none_or(|(first, _)| row < first) {
                    fill.top.set(Some((row, bounds.top())));
                }
                return;
            }
            // The list clips its rows to what it shows as it places them.
            let view = window.content_mask().bounds;
            let height = fill.wanted(view.size.height, bounds.top());
            if (height - fill.height.get()).abs() <= SLACK {
                return;
            }
            fill.height.set(height);
            if fill.following && !fill.again.replace(true) {
                // Asking for something just above the view makes the list lay
                // itself out again; following its tail, it then goes there.
                window.request_autoscroll(Bounds::from_corners(
                    point(view.left(), view.top() - px(1.)),
                    point(view.right(), view.top()),
                ));
            } else {
                cx.defer(redraw);
            }
        };
        div()
            .relative()
            .w_full()
            .min_h(if row == self.last { self.height.get() } else { px(0.) })
            .child(element)
            .child(canvas(place, |_, (), _, _| {}).absolute().top_0().left_0().size_full())
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use gpui::{
        AppContext, AvailableSpace, Context, FollowMode, ListAlignment, ListOffset, Render,
        VisualTestContext, list, size,
    };

    use super::*;

    const VIEW: f32 = 400.;

    /// The list as a view, as GPUI draws lists only in one.
    struct Rows {
        state: ListState,
        row: Rc<dyn Fn(usize) -> AnyElement>,
    }

    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let row = self.row.clone();
            div().size_full().child(list(self.state.clone(), move |ix, _, _| row(ix)).size_full())
        }
    }

    /// A list that follows its tail, drawn as `view.rs` draws one.
    struct Drawn {
        state: ListState,
        fill: Option<Rc<Fill>>,
        redraws: Rc<Cell<usize>>,
        /// The top and height of every row in the last pass of a frame.
        placed: Rc<RefCell<Vec<(usize, f32)>>>,
    }

    impl Drawn {
        fn new(rows: usize) -> Self {
            let state = ListState::new(rows, ListAlignment::Top, px(800.));
            state.set_follow_mode(FollowMode::Tail);
            Drawn { state, fill: None, redraws: Rc::default(), placed: Rc::default() }
        }

        /// One frame of rows `heights` px tall, filling from `first`.
        fn frame(&mut self, cx: &mut VisualTestContext, first: usize, heights: &[f32]) {
            let before = self.state.item_count();
            if before != heights.len() {
                self.state.splice(before.min(heights.len())..before, heights.len() - before);
            }
            self.fill = Fill::new(first, heights.len(), &self.state, self.fill.as_deref());
            let (state, fill) = (self.state.clone(), self.fill.clone());
            let (heights, redraws) = (heights.to_vec(), self.redraws.clone());
            let placed = self.placed.clone();
            let space = size(px(300.), px(VIEW)).map(AvailableSpace::Definite);
            // A list draws only in a view.
            let rows = Rows {
                state,
                row: Rc::new(move |row| {
                    let placed = placed.clone();
                    let note = move |bounds: Bounds<Pixels>, _: &mut Window, _: &mut App| {
                        let mut placed = placed.borrow_mut();
                        placed.retain(|(r, _)| *r != row);
                        placed.push((row, bounds.top().into()));
                    };
                    let element = div()
                        .relative()
                        .h(px(heights[row]))
                        .child(canvas(note, |_, (), _, _| {}).absolute().size_full())
                        .into_any_element();
                    let redraws = redraws.clone();
                    match &fill {
                        Some(fill) => {
                            fill.row(row, element, move |_| redraws.set(redraws.get() + 1))
                        }
                        None => element,
                    }
                }),
            };
            cx.draw(point(px(0.), px(0.)), space, move |_, cx| cx.new(|_| rows).into_any_element());
        }

        fn top_of(&self, row: usize) -> f32 {
            self.placed.borrow().iter().find(|(r, _)| *r == row).map_or(f32::NAN, |(_, top)| *top)
        }
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.1
    }

    #[test]
    fn short_rows_fill_the_list_in_the_first_frame() {
        let mut app = gpui::TestAppContext::single();
        let cx = app.add_empty_window();
        let mut drawn = Drawn::new(5);
        // Rows 3 and 4 are 124 px together: row 3 goes to the top anyway.
        drawn.frame(cx, 3, &[100., 100., 100., 100., 24.]);
        assert!(near(drawn.top_of(3), 0.), "{}", drawn.top_of(3));
        assert!(near(drawn.top_of(4), 100.));
        assert_eq!(drawn.redraws.get(), 0);
        assert!(drawn.state.is_following_tail());
    }

    #[test]
    fn rows_that_grow_and_shrink_dont_move_the_first_one() {
        let mut app = gpui::TestAppContext::single();
        let cx = app.add_empty_window();
        let mut drawn = Drawn::new(4);
        // The first row is short, so a frame's growth can push it out of
        // what the list lays out first.
        for height in [20., 44., 300., 120., 355., 20.] {
            drawn.frame(cx, 1, &[500., 20., height, 24.]);
            drawn.state.remeasure_items(2..3);
            assert!(near(drawn.top_of(1), 0.), "{height}: {}", drawn.top_of(1));
        }
        assert_eq!(drawn.redraws.get(), 0);
    }

    #[test]
    fn a_new_first_row_takes_the_top_at_once() {
        let mut app = gpui::TestAppContext::single();
        let cx = app.add_empty_window();
        let mut drawn = Drawn::new(3);
        drawn.frame(cx, 1, &[100., 100., 24.]);
        assert!(near(drawn.top_of(1), 0.));
        // Another turn: rows 2 and 3 come after what was the last row.
        drawn.frame(cx, 3, &[100., 100., 60., 60., 24.]);
        assert!(near(drawn.top_of(3), 0.), "{}", drawn.top_of(3));
    }

    #[test]
    fn tall_rows_stay_at_their_end() {
        let mut app = gpui::TestAppContext::single();
        let cx = app.add_empty_window();
        let mut drawn = Drawn::new(4);
        drawn.frame(cx, 1, &[100., 300., 300., 24.]);
        // The last row's end is the list's, with nothing made up.
        assert!(near(drawn.top_of(3), VIEW - 24.), "{}", drawn.top_of(3));
        // From filling to too tall, text streaming in.
        for height in [100., 340., 380., 500.] {
            drawn.frame(cx, 1, &[100., 40., height, 24.]);
            drawn.state.remeasure_items(2..3);
        }
        assert!(near(drawn.top_of(3), VIEW - 24.), "{}", drawn.top_of(3));
    }

    #[test]
    fn scrolled_up_it_stays_put_and_asks_for_another_frame() {
        let mut app = gpui::TestAppContext::single();
        let cx = app.add_empty_window();
        let mut drawn = Drawn::new(4);
        drawn.frame(cx, 2, &[300., 300., 100., 24.]);
        drawn.state.set_follow_mode(FollowMode::Normal);
        drawn.state.scroll_to(ListOffset { item_ix: 1, offset_in_item: px(200.) });
        drawn.frame(cx, 2, &[300., 300., 100., 24.]);
        assert!(near(drawn.top_of(2), 100.), "{}", drawn.top_of(2));
        // The turn grows: what's in view doesn't move, and the next frame
        // has the right height to scroll by.
        drawn.frame(cx, 2, &[300., 300., 150., 24.]);
        assert!(near(drawn.top_of(2), 100.), "{}", drawn.top_of(2));
        assert_eq!(drawn.redraws.get(), 1);
        drawn.frame(cx, 2, &[300., 300., 150., 24.]);
        assert_eq!(drawn.redraws.get(), 1, "settled");
    }

    #[test]
    fn a_first_row_past_the_last_fills_nothing() {
        let state = ListState::new(2, ListAlignment::Top, px(800.));
        assert!(Fill::new(2, 2, &state, None).is_none());
        assert!(Fill::new(0, 0, &state, None).is_none());
        assert!(Fill::new(1, 2, &state, None).is_some());
    }
}
