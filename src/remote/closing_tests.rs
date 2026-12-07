//! The host's half of closing a terminal from a paired computer: what the
//! terminal plugin is told. The plugin is a fake here that answers in its
//! words (its rules are tested in `plugins/terminal`).

use std::{cell::RefCell, collections::HashMap};

use super::*;
use crate::{
    plugins::{
        config::UiConfig,
        layout_close::tests::{ASKED, answer},
    },
    remote::{
        Conn,
        server::{Outbox, Via},
    },
};

/// The fake plugin's answer to a method and its arguments.
type Answer = Box<dyn FnMut(&str, &[String]) -> Result<String, String>>;

struct Fake {
    calls: Vec<(String, Vec<String>)>,
    answer: Answer,
}

thread_local! {
    static FAKE: RefCell<Option<Fake>> = const { RefCell::new(None) };
}

pub(super) fn fake_call(method: &str, args: &[String]) -> Option<Result<String, String>> {
    FAKE.with_borrow_mut(|fake| {
        let fake = fake.as_mut()?;
        fake.calls.push((method.to_owned(), args.to_vec()));
        Some((fake.answer)(method, args))
    })
}

fn fake(answer: impl FnMut(&str, &[String]) -> Result<String, String> + 'static) {
    FAKE.with_borrow_mut(|f| *f = Some(Fake { calls: Vec::new(), answer: Box::new(answer) }));
}

fn calls() -> Vec<(String, Vec<String>)> {
    FAKE.with_borrow_mut(|f| std::mem::take(&mut f.as_mut().unwrap().calls))
}

fn app() -> gpui::TestAppContext {
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        cx.set_global(UiConfig::default());
        cx.set_global(registry::PluginRegistry::default());
        let (tx, _rx) = futures::channel::mpsc::unbounded();
        cx.set_global(Remote::new(tx));
        views::init(cx);
    });
    answer(None);
    app
}

/// Connection `conn` of a new device paired as a computer. Its device.
fn connect(conn: u64, cx: &mut App) -> String {
    let kind = crate::remote::devices::Kind::Computer;
    let device =
        SHARED.devices.peek().get_or_insert_with(Default::default).add("Device", 1, kind).id;
    let mut features = proto::Feature::ALL.to_vec();
    proto::Feature::prune(&mut features);
    let (outbox, _rx, _) = Outbox::detached();
    cx.global_mut::<Remote>().conns.insert(
        conn,
        Conn {
            via: Via::Lan,
            device: device.clone(),
            mode: proto::Mode::Full,
            out: outbox,
            open: HashMap::new(),
            granted: crate::remote::rich::Granted::of(&features),
        },
    );
    device
}

fn strings(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| (*w).to_owned()).collect()
}

#[test]
fn a_close_asks_the_layout_and_tells_the_plugin_what_shows_it() {
    let app = app();
    fake(|_, _| Ok("closed".into()));
    app.update(|cx| {
        answer(Some(Membership::No));
        let device = connect(1, cx);
        let closed = close(1, "term-1", cx);
        assert_eq!(closed, Ok(proto::Response::TerminalClosed { outcome: CloseOutcome::Closed }));
        assert_eq!(ASKED.with_borrow(Clone::clone), [(String::new(), "term-1".to_owned())]);
        let args = [device.as_str(), "term-1", "no", "0"];
        assert_eq!(calls(), [(CLOSE.to_owned(), strings(&args))]);
    });
}

#[test]
fn the_closing_connections_own_view_doesnt_count_but_anothers_does() {
    let app = app();
    fake(|_, _| Ok("kept".into()));
    app.update(|cx| {
        answer(Some(Membership::Unsure));
        let device = connect(1, cx);
        connect(2, cx);
        views::test_terminal_pane(1, 5, "term-1", false, cx);
        let kept = close(1, "term-1", cx);
        assert_eq!(kept, Ok(proto::Response::TerminalClosed { outcome: CloseOutcome::Kept }));
        let args = [device.as_str(), "term-1", "unsure", "0"];
        assert_eq!(calls(), [(CLOSE.to_owned(), strings(&args))], "its own pane: not counted");
        views::test_terminal_pane(2, 6, "term-1", false, cx);
        close(1, "term-1", cx).unwrap();
        let args = [device.as_str(), "term-1", "unsure", "1"];
        assert_eq!(calls(), [(CLOSE.to_owned(), strings(&args))], "another's: counted");
    });
}

#[test]
fn a_close_is_bounded_and_an_unknown_answer_is_an_error() {
    let app = app();
    fake(|_, _| Ok("vaporized".into()));
    app.update(|cx| {
        answer(Some(Membership::No));
        connect(1, cx);
        assert!(close(1, "", cx).is_err());
        assert!(close(1, &"x".repeat(wire::MAX_PROCESS + 1), cx).is_err());
        assert!(calls().is_empty(), "never asked");
        assert!(close(1, "term-1", cx).is_err());
        assert!(close(9, "term-1", cx).is_err(), "no such connection");
    });
}

#[test]
fn a_view_pins_its_terminal_once() {
    let app = app();
    fake(|_, _| Ok("pinned".into()));
    app.update(|cx| {
        let device = connect(1, cx);
        views::test_terminal_pane(1, 5, "term-1", false, cx);
        assert!(views::test_pin_shown(1, 5, cx));
        assert!(views::test_pin_shown(1, 5, cx));
        assert_eq!(calls(), [(PIN.to_owned(), strings(&[&device, "term-1"]))], "once");
    });
}

#[test]
fn this_computers_close_settles_then_asks_the_plugin() {
    let app = app();
    fake(|_, _| Ok("closed".into()));
    app.update(|cx| {
        answer(Some(Membership::No));
        local_closed("term-1", cx);
    });
    assert!(calls().is_empty(), "settling");
    app.executor().advance_clock(LOCAL_SETTLE);
    app.run_until_parked();
    assert_eq!(calls(), [(LOCAL_CLOSED.to_owned(), strings(&["term-1", "no", "0"]))]);
}
