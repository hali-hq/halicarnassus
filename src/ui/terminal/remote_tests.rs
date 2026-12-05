use std::{cell::RefCell, rc::Rc};

use hal_remote_proto::term::{FrameMeta, Gap, Style, TermFrame, TermRow, flags};

use super::*;
use crate::ui::terminal::state::TermState;

/// A link that records what the pane sends.
#[derive(Default)]
struct Recorder {
    sent: RefCell<Vec<Input>>,
    wants: RefCell<u32>,
}

impl Link for Recorder {
    fn want(&self, _: &str, _: u64, _: &str, _: &mut App) {
        *self.wants.borrow_mut() += 1;
    }
    fn input(&self, _: &str, _: u64, input: Input, _: &mut App) {
        self.sent.borrow_mut().push(input);
    }
    fn usable(&self, _: &str, _: &App) -> bool {
        true
    }
}

fn pane(cx: &mut App) -> (Entity<RemoteTerminalView>, Rc<Recorder>) {
    let link = Rc::new(Recorder::default());
    let view = view("srv", 7, "term-1", link.clone(), cx);
    view.update(cx, |v, _| {
        v.handle = Some(3);
        v.baseline = true;
    });
    (view, link)
}

fn frame(
    rev: u64,
    base: Option<u64>,
    meta: FrameMeta,
    rows: Vec<TermRow>,
    history: Vec<TermRow>,
) -> TermFrame {
    TermFrame {
        handle: 3,
        rev,
        base,
        part: 0,
        parts: 1,
        meta: Some(meta),
        rows,
        history,
        ..TermFrame::default()
    }
}

fn row(line: u64, text: &str) -> TermRow {
    TermRow { line, text: text.into(), ..TermRow::default() }
}

#[gpui::test]
fn hal_input_is_refused_before_anything_is_queued(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let (view, link) = pane(cx);
        view.update(cx, |v, cx| {
            crate::plugins::drive::as_synthetic(|| v.commit("rm -rf ~\r", cx));
            assert!(link.sent.borrow().is_empty());
            v.commit("ls\r", cx);
        });
        assert_eq!(*link.sent.borrow(), [Input::Text("ls\r".into())]);
    });
}

#[gpui::test]
fn a_composition_committed_after_focus_moved_is_dropped(cx: &mut gpui::TestAppContext) {
    let window = cx.add_window(|_, _| gpui::Empty);
    window
        .update(cx, |_, window, cx| {
            let (view, link) = pane(cx);
            view.update(cx, |v, cx| {
                v.replace_and_mark_text_in_range(None, "にほ", None, window, cx);
                // Focus moved before the commit.
                v.focus_token += 1;
                v.replace_text_in_range(None, "日本", window, cx);
                assert!(link.sent.borrow().is_empty());
                // Marked and committed under one token: it goes.
                v.replace_and_mark_text_in_range(None, "にほ", None, window, cx);
                v.replace_text_in_range(None, "日本", window, cx);
            });
            assert_eq!(*link.sent.borrow(), [Input::Text("日本".into())]);
        })
        .unwrap();
}

#[gpui::test]
fn selection_is_anchored_to_rows_and_cleared_when_they_move(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let (view, _) = pane(cx);
        view.update(cx, |v, cx| {
            let meta = FrameMeta { rows: 2, cols: 4, ..FrameMeta::default() };
            v.model
                .apply(&[frame(
                    1,
                    None,
                    meta.clone(),
                    vec![row(0, "ab  "), row(1, "cd  ")],
                    vec![row(0, "h0  ")],
                )])
                .unwrap();
            v.applied(cx);
            v.scroll = 1;
            v.selection = Some((
                Anchor { row: RowId::History(0), col: 0 },
                Anchor { row: RowId::Screen(0), col: 1 },
            ));
            assert_eq!(v.selection_text().as_deref(), Some("h0\nab"));
            // A delta that only adds rows keeps it (anchored by identity).
            let mut more = frame(2, Some(1), meta.clone(), vec![row(1, "ef  ")], vec![]);
            more.meta.as_mut().unwrap().gap = Some(Gap { from: 1, to: 9 });
            v.model.apply(&[more]).unwrap();
            v.applied(cx);
            assert!(v.selection.is_some());
            // A buffer switch moves everything: cleared.
            let mut alt = meta;
            alt.modes = wire::mode::ALT_SCREEN;
            v.model.apply(&[frame(3, Some(2), alt, vec![], vec![])]).unwrap();
            v.applied(cx);
            assert!(v.selection.is_none());
            assert_eq!(v.scroll, 0);
        });
    });
}

#[test]
fn copying_joins_wrapped_rows_and_skips_spacers() {
    let wide = Style { flags: flags::WIDE, ..Style::plain() };
    let spacer = Style { flags: flags::WIDE_SPACER, ..Style::plain() };
    let lead = Style { flags: flags::LEADING_WIDE_SPACER, ..Style::plain() };
    let mut a = Line::blank(4);
    a.text = "ab  ".into();
    a.wrapped = true;
    a.push_style(3, lead);
    let mut b = Line::blank(4);
    b.text = "漢 c ".into();
    b.push_style(0, wide);
    b.push_style(1, spacer);
    b.push_style(2, Style::plain());
    let rows = [(RowId::Screen(0), &a), (RowId::Screen(1), &b)];
    let start = Anchor { row: RowId::Screen(0), col: 0 };
    let end = Anchor { row: RowId::Screen(1), col: 3 };
    assert_eq!(copy_rows(&rows, start, end), "ab 漢c");
}

/// What a layout shows: each run's place and text, each background.
fn summary(layout: &GridLayout) -> String {
    format!("{layout:?}")
}

#[test]
fn a_model_lays_out_as_the_terminal_it_came_from() {
    use crate::processes::term_core::{Size, TermCore};
    let demo = concat!(
        "\x1b[1;32muser@host\x1b[0m:\x1b[1;34m~/src\x1b[0m$ ls\r\n",
        "\x1b[41m  \x1b[42m  \x1b[0m \x1b[48;5;196m  \x1b[48;2;255;100;0m  \x1b[0m\r\n",
        "\x1b[1mbold\x1b[0m \x1b[3mitalic\x1b[0m \x1b[4mul\x1b[0m \x1b[9mstrike\x1b[0m \x1b[2mdim\x1b[0m \x1b[7minv\x1b[0m\r\n",
        "wide: 漢字 e\u{301} \u{2764}\u{fe0f} │ box\r\n",
        "\x1b[38;2;255;140;80mtruecolor\x1b[0m \x1b[38;5;141m256\x1b[0m$ ",
    );
    let (rows, cols) = (8, 40);
    let mut local = TermState::new(TermSize { rows, cols });
    local.feed(demo.as_bytes());
    let mut core = TermCore::new(Size { rows, cols }, &Palette::current());
    core.feed(demo.as_bytes(), true);
    let screen = core.publish();
    let lines: Vec<Line> = screen.lines.iter().map(|l| (**l).clone()).collect();
    let source = ModelSource {
        visible: lines
            .iter()
            .enumerate()
            .map(|(i, l)| Visible::Screen(u16::try_from(i).unwrap(), l))
            .collect(),
        cols,
        cursor: Some(GridCursor {
            row: screen.cursor.row as usize,
            col: screen.cursor.col as usize,
            shape: CursorShape::Block,
            wide: false,
        }),
        selection: None,
        palette: Palette::current(),
        overrides: Colors::default(),
    };
    let remote = super::super::element::layout_source(&source, true);
    let here = super::super::element::layout_grid(&local.term, true);
    assert_eq!(summary(&remote), summary(&here));
}

#[gpui::test]
fn no_input_goes_until_the_handles_first_full_frame(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let (view, link) = pane(cx);
        view.update(cx, |v, cx| {
            v.model
                .apply(&[frame(
                    1,
                    None,
                    FrameMeta { rows: 1, cols: 4, ..FrameMeta::default() },
                    vec![row(0, "old ")],
                    vec![],
                )])
                .unwrap();
            // A new handle: the old screen goes, and input waits.
            v.rebind(Some(4), cx);
            assert_eq!(v.model.rows, 0, "nothing of the last handle's is shown");
            v.commit("ls\r", cx);
            assert!(link.sent.borrow().is_empty());
        });
    });
}

#[gpui::test]
fn a_new_handle_hears_the_panes_size_again(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let (view, link) = pane(cx);
        view.update(cx, |v, cx| {
            let fits = TermSize { rows: 50, cols: 160 };
            v.prefer(fits, (8, 16), false, cx);
            v.prefer(fits, (8, 16), false, cx);
            assert_eq!(link.sent.borrow().len(), 1, "once per size");
            v.rebind(Some(4), cx);
            v.prefer(fits, (8, 16), false, cx);
        });
        let sizes = link.sent.borrow().iter().filter(|i| matches!(i, Input::Size { .. })).count();
        assert_eq!(sizes, 2, "the new handle is told");
    });
}

#[test]
fn a_double_click_takes_the_word_around_it() {
    let text = "ls ~/src/app.rs  done";
    assert_eq!(word_at(text, 5), (3, 14));
    assert_eq!(word_at(text, 0), (0, 1));
    assert_eq!(word_at(text, 15), (15, 15), "a space is its own");
    assert_eq!(word_at(text, 20), (17, 20));
    assert_eq!(word_at(text, 99), (99, 99));
}

/// A full frame applied lets input go; a delta alone doesn't, and a frame
/// refused leaves the pane as it was.
#[gpui::test]
fn input_goes_once_a_full_frame_applied(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let link = Rc::new(Recorder::default());
        let view = view("srv", 7, "term-2", link.clone(), cx);
        view.update(cx, |v, cx| {
            v.handle = Some(3);
            let meta = FrameMeta { rows: 1, cols: 4, ..FrameMeta::default() };
            // A delta first (a base this pane never had): refused.
            assert!(!v.apply_frame(&[frame(2, Some(1), meta.clone(), vec![], vec![])], cx));
            assert!(!v.baseline);
            v.commit("ls\r", cx);
            assert!(link.sent.borrow().is_empty());
            assert!(v.apply_frame(&[frame(1, None, meta, vec![row(0, "ab  ")], vec![])], cx));
            assert!(v.baseline);
            v.commit("ls\r", cx);
        });
        assert_eq!(*link.sent.borrow(), [Input::Text("ls\r".into())]);
    });
}
