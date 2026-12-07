use super::*;

const B: &str = "0123456789abcdef";

fn id(process: &str) -> TermId {
    TermId { server: B.into(), process: process.into() }
}

fn at(secs: u64) -> Time {
    Time(Duration::from_secs(1000 + secs))
}

#[test]
fn a_close_settles_before_it_goes_and_goes_again_until_answered() {
    let mut c = Closes::default();
    c.record(id("t1"), at(0));
    c.record(id("t1"), at(1));
    assert_eq!(c.intents().len(), 1, "one per terminal");
    assert!(c.due(at(1)).is_empty(), "settling");
    assert_eq!(c.next_tick(at(0)), Some(at(0) + SETTLE));
    assert_eq!(c.due(at(2)), [id("t1")]);
    c.sent(&id("t1"), at(2));
    assert!(c.due(at(3)).is_empty(), "waiting for an answer");
    assert_eq!(c.next_tick(at(3)), Some(at(2) + RETRY));
    assert_eq!(c.due(at(4)), [id("t1")], "again");
    assert!(c.answered(B, "t1"));
    assert!(!c.answered(B, "t1"), "once");
    assert!(c.intents().is_empty());
}

#[test]
fn a_close_that_never_went_is_unreachable_after_ten_minutes_and_one_that_went_unconfirmed() {
    let mut c = Closes::default();
    c.record(id("t1"), at(0));
    c.record(id("t2"), at(0));
    c.record(id("t3"), at(0));
    c.sent(&id("t2"), at(2));
    c.went(&id("t2"));
    // Asked to go, but its connection had nothing to send it on.
    c.sent(&id("t3"), at(2));
    assert_eq!(c.next_tick(at(3)), Some(at(2) + RETRY), "the sent ones retry");
    assert!(c.expire(at(599)).is_empty());
    let ended = c.expire(at(600));
    let unreachable = Said::Unreachable;
    assert_eq!(
        ended,
        [(id("t1"), unreachable), (id("t2"), Said::Unconfirmed), (id("t3"), unreachable)]
    );
    assert!(c.intents().is_empty());
}

#[test]
fn a_reopened_or_forgotten_terminal_drops_its_close() {
    let mut c = Closes::default();
    c.record(id("t1"), at(0));
    c.record(TermId { server: "fedcba9876543210".into(), process: "t2".into() }, at(0));
    c.drop_close(&id("t1"));
    assert_eq!(c.intents().len(), 1);
    c.forget("fedcba9876543210");
    assert!(c.intents().is_empty());
}

#[test]
fn answers_and_their_toasts() {
    let closed = |outcome| ReplyResult::Ok(Response::TerminalClosed { outcome });
    assert_eq!(outcome_of(&closed(CloseOutcome::Closed)), None);
    assert_eq!(outcome_of(&closed(CloseOutcome::Kept)), Some(Said::StillOpenElsewhere));
    assert_eq!(outcome_of(&closed(CloseOutcome::Unknown)), Some(Said::Unconfirmed));
    assert_eq!(outcome_of(&ReplyResult::Error("gone".into())), Some(Said::Unconfirmed));
    assert_eq!(outcome_of(&ReplyResult::Ok(Response::Done)), Some(Said::Unconfirmed));
    assert_eq!(
        Said::StillOpenElsewhere.words("Ada's Mac"),
        "Still running on Ada's Mac: it's open elsewhere."
    );
    assert_eq!(
        Said::Unreachable.words("B"),
        "Couldn't reach B to close its terminal: it keeps running there."
    );
    assert_eq!(Said::Unconfirmed.words("B"), "Couldn't confirm whether the terminal on B closed.");
}

/// The app-level path: a closed terminal of a computer that takes closes
/// is recorded, one that doesn't isn't; the layout having it again at the
/// settle drops it.
#[test]
fn closes_are_recorded_only_for_computers_that_take_them_and_dropped_if_reopened() {
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        let access = |close| panels::TermAccess { input: true, create: true, close, boot: None };
        panels::set_terminal_access(B, access(true), cx);
        panels::set_terminal_access("fedcba9876543210", access(false), cx);
        let other = TermId { server: "fedcba9876543210".into(), process: "t2".into() };
        closed(BTreeSet::from([id("t1"), other]), cx);
        assert_eq!(state(cx).intents().iter().map(|i| &i.id).collect::<Vec<_>>(), [&id("t1")]);
    });
    // Not connected: it waits, and the layout isn't asked.
    crate::plugins::layout_close::tests::answer(Some(Membership::Yes));
    app.executor().advance_clock(SETTLE);
    app.run_until_parked();
    app.update(|cx| {
        assert_eq!(state(cx).intents().len(), 1);
        assert!(crate::plugins::layout_close::tests::ASKED.with_borrow(Vec::is_empty));
    });
}
