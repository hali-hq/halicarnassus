use super::*;

const B: &str = "0123456789abcdef";
const C: &str = "fedcba9876543210";
const SERIAL: u64 = 7;

fn id(server: &str, process: &str) -> TermId {
    TermId { server: server.into(), process: process.into() }
}

fn access() -> panels::TermAccess {
    panels::TermAccess { input: true, create: true, close: true, boot: Some("run-1".into()) }
}

/// Holding `process` on `server` with `generation`.
fn holding(c: &mut Closes, server: &str, process: &str, generation: u64) {
    c.hold(server, process, Some(generation), Some("run-1"));
}

fn closed_ok(c: &mut Closes, t: &TermId, now: Time) {
    assert_eq!(c.record(t.clone(), SERIAL, &access(), false, now), Ok(true));
}

/// Settle and send everything due: every computer reachable.
fn send_all(c: &mut Closes, now: Time) -> Vec<(String, Request)> {
    c.due(now, |_| true).into_iter().map(|(server, request, _)| (server, request)).collect()
}

/// A worker whose newest attach of `process` gave hold `generation` in
/// run-1 (on view 5, handle 1).
fn worker_holding(process: &str, generation: u64) -> super::super::term_worker::TermWorker {
    let mut w = super::super::term_worker::TermWorker::default();
    let (_, tag) = w.attach(5, process).unwrap();
    let attached = Response::TerminalAttached { handle: 1, hold: Some(generation) };
    w.reply(tag, ReplyResult::Ok(attached), Some("run-1"));
    w.take_news();
    w
}

fn closed(outcome: CloseOutcome, why: Option<RetainedWhy>) -> ReplyResult {
    ReplyResult::Ok(Response::TerminalClosed { outcome, why })
}

#[test]
fn nothing_is_asked_without_a_hold_a_close_grant_or_a_live_shell() {
    let mut c = Closes::default();
    let t = id(B, "t1");
    let now = Time::now();
    // An older B gives no hold: closing only detaches.
    assert_eq!(c.record(t.clone(), SERIAL, &access(), false, now), Ok(false));
    holding(&mut c, B, "t1", 1);
    let old_b = panels::TermAccess { close: false, ..access() };
    assert_eq!(c.record(t.clone(), SERIAL, &old_b, false, now), Ok(false));
    assert_eq!(c.record(t.clone(), SERIAL, &access(), true, now), Ok(false), "it exited");
    let unknown_run = panels::TermAccess { boot: None, ..access() };
    assert_eq!(c.record(t, SERIAL, &unknown_run, false, now), Ok(false), "B's run unknown");
    assert!(c.intents.is_empty());
}

#[test]
fn only_the_newest_attach_says_what_is_held() {
    let mut w = super::super::term_worker::TermWorker::default();
    let (_, older) = w.attach(5, "t1").unwrap();
    let (_, newer) = w.attach(6, "t1").unwrap();
    use super::super::term_worker::TermNews;
    let holds = |w: &mut super::super::term_worker::TermWorker| -> Vec<Option<u64>> {
        w.take_news()
            .into_iter()
            .filter_map(|n| match n {
                TermNews::Hold { hold, .. } => Some(hold),
                _ => None,
            })
            .collect()
    };
    let run = Some("run-1");
    w.reply(newer, ReplyResult::Ok(Response::TerminalAttached { handle: 2, hold: Some(9) }), run);
    assert_eq!(holds(&mut w), [Some(9)]);
    // A late reply to the older attach brings nothing back.
    w.reply(older, ReplyResult::Ok(Response::TerminalAttached { handle: 1, hold: Some(3) }), run);
    assert!(holds(&mut w).is_empty());
    // A newest reply with no hold forgets it.
    w.release(2);
    let (_, newest) = w.attach(7, "t1").unwrap();
    w.reply(newest, ReplyResult::Ok(Response::TerminalAttached { handle: 4, hold: None }), run);
    assert_eq!(holds(&mut w), [None]);
    let mut c = Closes::default();
    c.hold(B, "t1", Some(9), Some("run-1"));
    c.hold(B, "t1", None, Some("run-1"));
    assert_eq!(c.record(id(B, "t1"), SERIAL, &access(), false, Time::now()), Ok(false));
}

#[test]
fn close_answers_come_back_by_their_close_id_and_a_new_connection_forgets_them() {
    use super::super::term_worker::{TermNews, TermWorker};
    let mut w = TermWorker::default();
    let request = Request::TerminalCloseStatus { close: "c1".into() };
    let (_, tag, _) = w.close("c1", request.clone()).unwrap();
    assert!(super::super::term_worker::is_terminal_tag(tag));
    w.reply(tag, closed(CloseOutcome::Closed, None), None);
    assert!(matches!(&w.take_news()[..], [TermNews::CloseAnswer { close, .. }] if close == "c1"));
    let (_, tag, _) = w.close("c2", request).unwrap();
    w.reset();
    w.take_news();
    w.reply(tag, closed(CloseOutcome::Closed, None), None);
    assert!(w.take_news().is_empty(), "a reply to an earlier connection's close is lost");
}

#[test]
fn a_close_settles_then_goes_and_a_reappearance_first_keeps_it_unsent() {
    let mut c = Closes::default();
    let t = id(B, "t1");
    holding(&mut c, B, "t1", 1);
    let now = Time::now();
    closed_ok(&mut c, &t, now);
    assert_eq!(c.asking(128), [t.clone()]);
    assert!(send_all(&mut c, now + SETTLE / 2).is_empty(), "settling");
    // The same terminal under another context, kept in Back: the layout
    // says it's there, and nothing goes.
    let ended = c.invalidate(Some(SERIAL), |_| true);
    assert!(ended.is_empty());
    assert!(c.intents.is_empty());
    assert!(send_all(&mut c, now + SETTLE + GIVE_UP / 10).is_empty());
    // Closed again, nowhere left: it goes after the settle, with its hold.
    closed_ok(&mut c, &t, now);
    assert!(c.invalidate(Some(SERIAL), |_| false).is_empty());
    let sent = send_all(&mut c, now + SETTLE);
    assert!(
        matches!(&sent[..], [(server, Request::TerminalClose { generation: 1, boot, process, close })]
        if server == B && boot == "run-1" && process == "t1" && valid(close))
    );
}

fn valid(close: &str) -> bool {
    hal_remote_proto::term::valid_close_id(close)
}

#[test]
fn another_layout_or_pairing_drops_an_unsent_close_and_recovers_a_sent_one() {
    let mut c = Closes::default();
    holding(&mut c, B, "t1", 1);
    holding(&mut c, B, "t2", 1);
    let now = Time::now();
    closed_ok(&mut c, &id(B, "t1"), now);
    send_all(&mut c, now + SETTLE);
    closed_ok(&mut c, &id(B, "t2"), now + SETTLE);
    // The layout changed: t2 (unsent) goes, t1 (sent) asks its status.
    assert!(c.invalidate(Some(SERIAL + 1), |_| false).is_empty());
    assert_eq!(c.intents.len(), 1);
    assert_eq!(c.intents[0].stage, Stage::Recovering);
    let sent = send_all(&mut c, now + SETTLE * 2);
    assert!(matches!(&sent[..], [(_, Request::TerminalCloseStatus { .. })]));
    // Paired again: its holds go too.
    c.repaired(B, false);
    assert_eq!(c.record(id(B, "t2"), SERIAL, &access(), false, now), Ok(false));
}

#[test]
fn b_starting_again_before_the_send_counts_as_closed() {
    let mut c = Closes::default();
    holding(&mut c, B, "t1", 1);
    let now = Time::now();
    closed_ok(&mut c, &id(B, "t1"), now);
    c.boot(B, Some("run-2"));
    let ended = c.invalidate(Some(SERIAL), |_| false);
    assert!(matches!(&ended[..], [(_, Outcome::Closed)]));
}

#[test]
fn an_unanswered_close_goes_again_with_the_same_id_until_it_gives_up() {
    let mut c = Closes::default();
    holding(&mut c, B, "t1", 1);
    let now = Time::now();
    closed_ok(&mut c, &id(B, "t1"), now);
    let first = send_all(&mut c, now + SETTLE);
    assert!(send_all(&mut c, now + SETTLE + RETRY / 2).is_empty());
    let again = send_all(&mut c, now + SETTLE + RETRY);
    let close = |s: &[(String, Request)]| match &s[0].1 {
        Request::TerminalClose { close, .. } => close.clone(),
        _ => panic!("a close"),
    };
    assert_eq!(close(&first), close(&again));
    let ended = c.expire(now + GIVE_UP);
    assert!(matches!(&ended[..], [(_, Outcome::Say(Said::Unconfirmed))]));
    // Never reachable: "Couldn't reach…".
    closed_ok(&mut c, &id(B, "t1"), now);
    assert!(c.due(now + SETTLE, |_| false).is_empty());
    let ended = c.expire(now + GIVE_UP);
    assert!(matches!(&ended[..], [(_, Outcome::Say(Said::Unreachable))]));
}

#[test]
fn sixty_four_closes_per_computer_then_a_refusal() {
    let mut c = Closes::default();
    let now = Time::now();
    for n in 0..MAX_PER_COMPUTER {
        holding(&mut c, B, &format!("t{n}"), 1);
        closed_ok(&mut c, &id(B, &format!("t{n}")), now);
    }
    holding(&mut c, B, "one-more", 1);
    assert_eq!(c.record(id(B, "one-more"), SERIAL, &access(), false, now), Err(Said::TooMany));
    // Another computer has its own 64.
    holding(&mut c, C, "t0", 1);
    closed_ok(&mut c, &id(C, "t0"), now);
    // A second close of the same hold joins the first.
    closed_ok(&mut c, &id(B, "t0"), now);
    assert_eq!(c.intents.len(), MAX_PER_COMPUTER + 1);
}

#[test]
fn each_answer_spends_only_its_own_generation() {
    let mut c = Closes::default();
    let t = id(B, "t1");
    holding(&mut c, B, "t1", 1);
    let now = Time::now();
    closed_ok(&mut c, &t, now);
    send_all(&mut c, now + SETTLE);
    // Lost reply, then reopened: gen 1 only asks its status.
    c.invalidate(Some(SERIAL), |_| true);
    holding(&mut c, B, "t1", 2);
    closed_ok(&mut c, &t, now + SETTLE);
    assert_eq!(c.intents.len(), 2);
    let gen1 = c.intents[0].close.clone();
    let gen2 = c.intents[1].close.clone();
    // Gen 2 isn't held up by gen 1: another generation.
    let sent = send_all(&mut c, now + SETTLE * 3);
    assert_eq!(sent.len(), 2);
    let (_, outcome) = c
        .answered(B, &gen1, false, &closed(CloseOutcome::Retained, Some(RetainedWhy::Shown)))
        .unwrap();
    assert_eq!(outcome, Outcome::Say(Said::StillOpenElsewhere));
    assert_eq!(
        c.holds.get(&(B.into(), "t1".into())).map(|h| h.generation),
        Some(2),
        "gen 2's hold stays"
    );
    let (_, outcome) = c.answered(B, &gen2, false, &closed(CloseOutcome::Closed, None)).unwrap();
    assert_eq!(outcome, Outcome::Closed);
    assert!(c.holds.is_empty());
    assert!(c.answered(B, &gen2, false, &closed(CloseOutcome::Closed, None)).is_none(), "once");
}

#[test]
fn a_close_of_a_recovering_generation_waits_and_parks_once_it_was_decided() {
    let mut c = Closes::default();
    let t = id(B, "t1");
    holding(&mut c, B, "t1", 1);
    let now = Time::now();
    closed_ok(&mut c, &t, now);
    send_all(&mut c, now + SETTLE);
    c.invalidate(Some(SERIAL), |_| true);
    // Shown again with the same hold, and closed again.
    closed_ok(&mut c, &t, now + SETTLE);
    let sent = send_all(&mut c, now + SETTLE * 3);
    assert!(
        sent.iter().all(|(_, r)| matches!(r, Request::TerminalCloseStatus { .. })),
        "only the status goes: {sent:?}"
    );
    let first = c.intents[0].close.clone();
    c.answered(B, &first, false, &closed(CloseOutcome::Stale, None)).unwrap();
    assert!(c.intents.is_empty(), "decided: the waiting close parks");
}

#[test]
fn refusals_that_change_nothing_spend_nothing() {
    let mut c = Closes::default();
    holding(&mut c, B, "t1", 1);
    let now = Time::now();
    closed_ok(&mut c, &id(B, "t1"), now);
    send_all(&mut c, now + SETTLE);
    let close = c.intents[0].close.clone();
    let stale = ReplyResult::Error(errors::STALE.into());
    let (_, outcome) = c.answered(B, &close, false, &stale).unwrap();
    assert_eq!(outcome, Outcome::UnlessShown);
    assert_eq!(c.holds.get(&(B.into(), "t1".into())).map(|h| h.generation), Some(1));
}

#[test]
fn what_each_answer_tells_the_user() {
    use Outcome::*;
    let o = |r: ReplyResult| outcome_of(&r, false).0;
    assert_eq!(o(closed(CloseOutcome::Closed, None)), Closed);
    assert_eq!(o(ReplyResult::Error(errors::RESTARTED.into())), Closed);
    assert_eq!(o(closed(CloseOutcome::Retained, Some(RetainedWhy::Held))), Say(Said::StillHeld));
    assert_eq!(
        o(closed(CloseOutcome::Retained, Some(RetainedWhy::Unsure))),
        Say(Said::StillUnsure)
    );
    assert_eq!(o(closed(CloseOutcome::Retained, None)), Say(Said::StillUnsure));
    assert_eq!(o(closed(CloseOutcome::NotOffered, None)), UnlessShown);
    assert_eq!(o(closed(CloseOutcome::Unknown, None)), Say(Said::Unconfirmed));
    for refusal in [errors::UNKNOWN, errors::MISMATCH, errors::NOT_GRANTED, errors::MALFORMED] {
        assert_eq!(o(ReplyResult::Error(refusal.into())), Say(Said::Unconfirmed), "{refusal}");
    }
    assert_eq!(
        Said::StillOpenElsewhere.words("Ada's MacBook Pro"),
        "Still running on Ada's MacBook Pro: it's open elsewhere."
    );
    assert_eq!(
        Said::Unconfirmed.words("Ada's MacBook Pro"),
        "Couldn't confirm whether the terminal on Ada's MacBook Pro closed."
    );
    // No interface text names a Mac.
    for said in [
        Said::StillOpenElsewhere,
        Said::StillHeld,
        Said::StillUnsure,
        Said::CouldntClose,
        Said::Unconfirmed,
        Said::Unreachable,
        Said::TooMany,
    ] {
        assert!(!said.words("B").contains("Mac"));
    }
}

#[test]
fn a_refused_or_holdless_newest_attach_leaves_nothing_to_spend() {
    use super::super::term_worker::{TermNews, TermWorker};
    let mut w = TermWorker::default();
    let (_, tag) = w.attach(5, "t1").unwrap();
    w.take_news();
    // The newest attach refused: the older hold goes with it.
    w.reply(tag, ReplyResult::Error("busy".into()), Some("run-1"));
    let news = w.take_news();
    assert!(news.iter().any(|n| matches!(n, TermNews::Hold { hold: None, .. })), "{news:?}");
    // A close settling when a no-hold reply comes never goes.
    let mut c = Closes::default();
    let t = id(B, "t1");
    let now = Time::now();
    holding(&mut c, B, "t1", 1);
    closed_ok(&mut c, &t, now);
    c.hold(B, "t1", None, Some("run-1"));
    assert!(c.intents.is_empty(), "the unsent close went with its hold");
    assert!(send_all(&mut c, now + SETTLE).is_empty());
    // Nor when a newer hold replaced it.
    holding(&mut c, B, "t1", 1);
    closed_ok(&mut c, &t, now);
    holding(&mut c, B, "t1", 2);
    assert!(c.intents.is_empty());
}

#[test]
fn a_close_needs_the_run_its_hold_came_in_known_now() {
    let mut c = Closes::default();
    let t = id(B, "t1");
    let now = Time::now();
    // The hold came while B's run wasn't known: none is kept.
    c.hold(B, "t1", Some(1), None);
    assert_eq!(c.record(t.clone(), SERIAL, &access(), false, now), Ok(false));
    // Held in run-1, but the connection doesn't know B's run now.
    holding(&mut c, B, "t1", 1);
    let unknown = panels::TermAccess { boot: None, ..access() };
    assert_eq!(c.record(t.clone(), SERIAL, &unknown, false, now), Ok(false));
    let other = panels::TermAccess { boot: Some("run-2".into()), ..access() };
    assert_eq!(c.record(t.clone(), SERIAL, &other, false, now), Ok(false), "another run");
    // Re-paired since: the old pairing's hold is gone.
    c.repaired(B, false);
    assert_eq!(c.record(t, SERIAL, &access(), false, now), Ok(false));
}

#[test]
fn restarted_to_a_status_query_is_unconfirmed_and_spends_nothing() {
    let restarted = ReplyResult::Error(errors::RESTARTED.into());
    assert_eq!(outcome_of(&restarted, true), (Outcome::Say(Said::Unconfirmed), false));
    assert_eq!(outcome_of(&restarted, false), (Outcome::Closed, true), "to the close itself");
    let mut c = Closes::default();
    let t = id(B, "t1");
    let now = Time::now();
    holding(&mut c, B, "t1", 1);
    closed_ok(&mut c, &t, now);
    let close = c.intents[0].close.clone();
    let (_, outcome) = c.answered(B, &close, true, &restarted).unwrap();
    assert_eq!(outcome, Outcome::Say(Said::Unconfirmed));
    assert!(c.holds.contains_key(&(B.into(), "t1".into())), "nothing spent");
}

#[test]
fn a_close_still_settling_past_the_deadline_never_goes() {
    let mut c = Closes::default();
    let t = id(B, "t1");
    let now = Time::now();
    holding(&mut c, B, "t1", 1);
    closed_ok(&mut c, &t, now);
    // Asleep through the settle and the deadline.
    let late = now + GIVE_UP + SETTLE;
    assert!(send_all(&mut c, late).is_empty(), "nothing goes past the deadline");
    let ended = c.expire(late);
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].1, Outcome::Say(Said::Unreachable));
}

#[test]
fn an_old_pairings_answer_spends_only_its_own_hold() {
    let mut c = Closes::default();
    let t = id(B, "t1");
    let now = Time::now();
    holding(&mut c, B, "t1", 1);
    closed_ok(&mut c, &t, now);
    let old = c.intents[0].close.clone();
    send_all(&mut c, now + SETTLE);
    // Paired again; the new pairing holds the same number.
    c.repaired(B, false);
    holding(&mut c, B, "t1", 1);
    closed_ok(&mut c, &t, now + SETTLE);
    let unknown = closed(CloseOutcome::Unknown, None);
    c.answered(B, &old, false, &unknown).unwrap();
    assert!(c.holds.contains_key(&(B.into(), "t1".into())), "the new pairing's hold stays");
    assert_eq!(c.intents.len(), 1, "and so does its close");
}

#[test]
fn two_requests_wait_per_close_and_kind_however_often_it_goes_again() {
    use super::super::term_worker::TermWorker;
    let mut w = TermWorker::default();
    let request = Request::TerminalCloseStatus { close: "c1".into() };
    let mut retired_total = 0;
    for _ in 0..1000 {
        let (_, _, retired) = w.close("c1", request.clone()).unwrap();
        retired_total += retired.len();
    }
    assert_eq!(retired_total, 998, "each attempt retires the one before, but the first");
    // The close is over: its first and last requests go too.
    assert_eq!(w.retire(|c| c == "c1").len(), 2);
    assert!(w.retire(|_| true).is_empty(), "nothing left waiting");
}

/// A computer that answers slower than the retries still gets its answer
/// to the first attempt taken.
#[test]
fn a_slow_computers_answer_to_the_first_attempt_still_counts() {
    use super::super::term_worker::TermNews;
    let mut w = worker_holding("t1", 1);
    let close = Request::TerminalClose {
        close: "c1".into(),
        process: "t1".into(),
        generation: 1,
        boot: "run-1".into(),
    };
    let (_, first, _) = w.close("c1", close.clone()).unwrap();
    for _ in 0..3 {
        w.close("c1", close.clone()).unwrap();
    }
    // A status query is its own kind: it doesn't retire the close's.
    let (_, _, retired) =
        w.close("c1", Request::TerminalCloseStatus { close: "c1".into() }).unwrap();
    assert!(retired.is_empty());
    w.reply(first, closed(CloseOutcome::Closed, None), None);
    let news = w.take_news();
    assert!(
        matches!(&news[..], [TermNews::CloseAnswer { close, status: false, .. }] if close == "c1"),
        "{news:?}"
    );
}

/// A sent close whose answer was lost with its connection goes again,
/// with the same id, on the next one; the old connection's tag is gone.
#[test]
fn a_close_lost_to_a_reconnect_goes_again_with_the_same_id() {
    use super::super::term_worker::TermNews;
    let mut c = Closes::default();
    let mut w = worker_holding("t1", 1);
    holding(&mut c, B, "t1", 1);
    let now = Time::now();
    closed_ok(&mut c, &id(B, "t1"), now);
    let sent = send_all(&mut c, now + SETTLE);
    let [(_, first)] = &sent[..] else { panic!("{sent:?}") };
    let (_, old_tag, _) = w.close(&c.intents[0].close, first.clone()).unwrap();
    w.release(1);
    w.reset();
    w.take_news();
    let again = send_all(&mut c, now + SETTLE + RETRY);
    let [(_, second)] = &again[..] else { panic!("{again:?}") };
    assert_eq!(first, second, "the same close id, generation and run");
    let (_, tag, _) = w.close(&c.intents[0].close, second.clone()).unwrap();
    w.reply(old_tag, closed(CloseOutcome::Closed, None), None);
    assert!(w.take_news().is_empty(), "the old connection's tag means nothing");
    w.reply(tag, closed(CloseOutcome::Closed, None), None);
    let Some(TermNews::CloseAnswer { close, status, result }) = w.take_news().pop() else {
        panic!("an answer")
    };
    let (_, outcome) = c.answered(B, &close, status, &result).unwrap();
    assert_eq!(outcome, Outcome::Closed);
}

#[test]
fn restarted_to_a_sent_close_counts_as_closed_and_spends_its_hold() {
    let mut c = Closes::default();
    holding(&mut c, B, "t1", 1);
    let now = Time::now();
    closed_ok(&mut c, &id(B, "t1"), now);
    send_all(&mut c, now + SETTLE);
    let close = c.intents[0].close.clone();
    let restarted = ReplyResult::Error(errors::RESTARTED.into());
    let (_, outcome) = c.answered(B, &close, false, &restarted).unwrap();
    assert_eq!(outcome, Outcome::Closed);
    assert!(c.holds.is_empty(), "spent");
}

#[test]
fn a_status_query_refused_for_its_rate_is_asked_again() {
    let mut c = Closes::default();
    holding(&mut c, B, "t1", 1);
    let now = Time::now();
    closed_ok(&mut c, &id(B, "t1"), now);
    send_all(&mut c, now + SETTLE);
    c.invalidate(Some(SERIAL), |_| true);
    let sent = send_all(&mut c, now + SETTLE * 2);
    assert!(matches!(&sent[..], [(_, Request::TerminalCloseStatus { .. })]));
    let close = c.intents[0].close.clone();
    let rate = ReplyResult::Error(errors::RATE.into());
    assert_eq!(outcome_of(&rate, true), (Outcome::Again, false));
    assert!(c.answered(B, &close, true, &rate).is_none(), "no decision");
    assert_eq!(c.intents[0].stage, Stage::Recovering);
    let again = send_all(&mut c, now + SETTLE * 2 + RETRY);
    assert!(matches!(&again[..], [(_, Request::TerminalCloseStatus { .. })]));
    // To the close itself, it's no decision either: unless shown.
    assert_eq!(outcome_of(&rate, false), (Outcome::UnlessShown, false));
}

/// A newest attach whose pane went before its reply never says what's
/// held: the older hold goes, and a close settling on it with it.
#[test]
fn a_newest_attach_unmounted_before_its_reply_takes_the_old_hold_with_it() {
    use super::super::term_worker::{TermNews, TermWorker};
    let mut w = TermWorker::default();
    let (_, tag) = w.attach(5, "t1").unwrap();
    w.take_news();
    w.view_gone(5);
    let news = w.take_news();
    let [TermNews::Hold { process, hold: None, boot: None }] = &news[..] else {
        panic!("{news:?}")
    };
    assert_eq!(process, "t1");
    // Its refusal, arriving later, is nobody's.
    w.reply(tag, ReplyResult::Error("busy".into()), Some("run-1"));
    assert!(w.take_news().is_empty());
    // Through the main thread: the settling close goes with the hold.
    let mut c = Closes::default();
    holding(&mut c, B, "t1", 1);
    closed_ok(&mut c, &id(B, "t1"), Time::now());
    c.hold(B, "t1", None, None);
    assert!(c.intents.is_empty());
}

/// The run a hold is bound to is the one the connection knew when the
/// reply came: none known then is none, whatever's said later; and a
/// new connection drops the last one's holds not taken yet.
#[test]
fn a_hold_is_bound_to_the_run_known_when_its_reply_came() {
    use super::super::term_worker::{TermNews, TermWorker};
    let hold_of = |news: Vec<TermNews>| {
        news.into_iter().find_map(|n| match n {
            TermNews::Hold { hold, boot, .. } => Some((hold, boot)),
            _ => None,
        })
    };
    let attached = |hold| ReplyResult::Ok(Response::TerminalAttached { handle: 1, hold });
    let mut w = TermWorker::default();
    let (_, tag) = w.attach(5, "t1").unwrap();
    w.reply(tag, attached(Some(3)), None);
    let (hold, boot) = hold_of(w.take_news()).unwrap();
    assert_eq!((hold, boot.as_deref()), (None, None), "no run known: no hold");
    let mut c = Closes::default();
    c.hold(B, "t1", hold, boot.as_deref());
    assert_eq!(c.record(id(B, "t1"), SERIAL, &access(), false, Time::now()), Ok(false));
    // Known at receipt: kept.
    w.release(1);
    let (_, tag) = w.attach(6, "t1").unwrap();
    w.reply(tag, attached(Some(4)), Some("run-1"));
    let (hold, boot) = hold_of(w.take_news()).unwrap();
    c.hold(B, "t1", hold, boot.as_deref());
    assert_eq!(c.record(id(B, "t1"), SERIAL, &access(), false, Time::now()), Ok(true));
    // A reconnect before the drain: the hold it gave comes as a revocation.
    let (_, tag) = w.attach(7, "t2").unwrap();
    w.reply(tag, attached(Some(5)), Some("run-1"));
    w.reset();
    assert_eq!(hold_of(w.take_news()), Some((None, None)));
    // Revoking one still counts.
    let (_, tag) = w.attach(8, "t3").unwrap();
    w.take_news();
    w.view_gone(8);
    w.reset();
    assert_eq!(hold_of(w.take_news()), Some((None, None)));
    w.reply(tag, attached(Some(6)), Some("run-1"));
    assert!(hold_of(w.take_news()).is_none(), "the last connection's reply is nobody's");
}

#[test]
fn a_close_waiting_only_on_its_computer_ticks_only_at_its_deadlines() {
    let mut c = Closes::default();
    holding(&mut c, B, "t1", 1);
    let now = Time::now();
    assert_eq!(c.next_tick(now, |_| true), None, "nothing waits");
    closed_ok(&mut c, &id(B, "t1"), now);
    assert_eq!(c.next_tick(now, |_| false), Some(now + SETTLE), "settling");
    assert!(c.due(now + SETTLE, |_| false).is_empty());
    let later = now + SETTLE;
    assert_eq!(c.next_tick(later, |_| false), Some(now + GIVE_UP), "only its give-up");
    assert_eq!(c.next_tick(later, |_| true), Some(later + RETRY), "it can go");
    send_all(&mut c, later);
    assert_eq!(c.next_tick(later, |_| false), Some(later + RETRY), "sent: retried");
}

#[test]
fn a_computer_that_stops_granting_closes_ends_them_at_once() {
    let mut c = Closes::default();
    holding(&mut c, B, "t1", 1);
    holding(&mut c, B, "t2", 1);
    holding(&mut c, C, "t1", 1);
    let now = Time::now();
    closed_ok(&mut c, &id(B, "t1"), now);
    send_all(&mut c, now + SETTLE);
    closed_ok(&mut c, &id(B, "t2"), now + SETTLE);
    closed_ok(&mut c, &id(C, "t1"), now + SETTLE);
    let ended = c.not_granted(B);
    assert!(
        matches!(&ended[..], [(i, Outcome::Say(Said::Unconfirmed))] if i.id.process == "t1"),
        "the sent one is unconfirmed, the unsent one parks quietly: {ended:?}"
    );
    assert_eq!(c.intents.len(), 1, "another computer's stays");
}

#[test]
fn the_sleep_counting_clock_moves_forward() {
    let a = Time::now();
    std::thread::sleep(Duration::from_millis(2));
    let b = Time::now();
    assert!(b > a && b.duration_since(a) >= Duration::from_millis(2));
    assert_eq!(a.duration_since(b), Duration::ZERO);
}

/// The pane unmounts while its re-attach is under way, and the main
/// thread hasn't heard the revocation when the settle sends: the worker
/// refuses the close itself, which then ends quietly.
#[test]
fn a_close_of_a_hold_the_worker_revoked_never_goes() {
    use super::super::term_worker::TermNews;
    let mut w = worker_holding("t1", 1);
    let mut c = Closes::default();
    holding(&mut c, B, "t1", 1);
    let now = Time::now();
    closed_ok(&mut c, &id(B, "t1"), now);
    // A re-attach on another view, which unmounts before its reply.
    w.attach(6, "t1").unwrap();
    w.view_gone(6);
    let revocation = w.take_news();
    // The settle sends before the revocation reaches the main thread.
    let sent = send_all(&mut c, now + SETTLE);
    let [(_, request)] = &sent[..] else { panic!("{sent:?}") };
    let close = c.intents[0].close.clone();
    assert!(w.close(&close, request.clone()).is_none(), "nothing goes");
    let news = w.take_news();
    let [TermNews::CloseRefused { close: refused }] = &news[..] else { panic!("{news:?}") };
    assert_eq!(refused, &close);
    // Over, with nothing to say: nothing changed on the computer.
    c.refused_here(B, refused);
    // The revocation then lands, with nothing left to drop.
    for news in revocation {
        if let TermNews::Hold { process, hold, boot } = news {
            c.hold(B, &process, hold, boot.as_deref());
        }
    }
    assert!(c.intents.is_empty() && c.holds.is_empty());
}

/// A replacement hold the worker had and the main thread hadn't, lost to a
/// reconnect: the main thread's older one goes, and so does the unsent
/// close that would spend it.
#[test]
fn a_reconnect_never_brings_back_an_older_hold() {
    use super::super::term_worker::TermNews;
    let mut w = worker_holding("t1", 1);
    let mut c = Closes::default();
    holding(&mut c, B, "t1", 1);
    let now = Time::now();
    closed_ok(&mut c, &id(B, "t1"), now);
    // g2 arrives on the worker, and the connection drops before a drain.
    let (_, tag) = w.attach(6, "t1").unwrap();
    let attached = Response::TerminalAttached { handle: 2, hold: Some(2) };
    w.reply(tag, ReplyResult::Ok(attached), Some("run-1"));
    // And a newest attach the connection never answered.
    w.attach(7, "t2").unwrap();
    w.reset();
    let mut revoked = Vec::new();
    for news in w.take_news() {
        if let TermNews::Hold { process, hold, boot } = news {
            assert_eq!((hold, boot.as_deref()), (None, None), "{process}");
            revoked.push(process.clone());
            c.hold(B, &process, hold, boot.as_deref());
        }
    }
    revoked.sort();
    assert_eq!(revoked, ["t1", "t2"]);
    assert!(c.intents.is_empty(), "the unsent close went with its hold");
    assert!(send_all(&mut c, now + SETTLE).is_empty());
    // Nor does the worker send g1 on the next connection.
    let g1 = Request::TerminalClose {
        close: "c1".into(),
        process: "t1".into(),
        generation: 1,
        boot: "run-1".into(),
    };
    assert!(w.close("c1", g1).is_none());
}

/// A sent close whose computer has started again since (same pairing):
/// its shell ended with that run. It counts as closed and is never sent to
/// the new one.
#[test]
fn a_sent_close_counts_as_closed_once_its_computer_started_again() {
    let mut c = Closes::default();
    holding(&mut c, B, "t1", 1);
    let now = Time::now();
    closed_ok(&mut c, &id(B, "t1"), now);
    send_all(&mut c, now + SETTLE);
    c.boot(B, Some("run-2"));
    let ended = c.invalidate(Some(SERIAL), |_| false);
    assert!(matches!(&ended[..], [(_, Outcome::Closed)]), "{ended:?}");
    assert!(send_all(&mut c, now + SETTLE + RETRY).is_empty());
    // Under another pairing it isn't decided: it only asks its status.
    holding(&mut c, B, "t2", 1);
    c.boot(B, Some("run-1"));
    closed_ok(&mut c, &id(B, "t2"), now);
    send_all(&mut c, now + SETTLE);
    c.repaired(B, false);
    c.boot(B, Some("run-3"));
    assert!(c.invalidate(Some(SERIAL), |_| false).is_empty());
    assert_eq!(c.intents[0].stage, Stage::Recovering);
}

/// A sent close whose hold went (a newer attach, or a revocation) may have
/// reached the computer: it asks its status rather than going again.
#[test]
fn a_sent_close_whose_hold_went_asks_its_status() {
    let mut c = Closes::default();
    holding(&mut c, B, "t1", 1);
    let now = Time::now();
    closed_ok(&mut c, &id(B, "t1"), now);
    send_all(&mut c, now + SETTLE);
    c.hold(B, "t1", None, None);
    assert_eq!(c.intents[0].stage, Stage::Recovering);
    let sent = send_all(&mut c, now + SETTLE + RETRY);
    assert!(matches!(&sent[..], [(_, Request::TerminalCloseStatus { .. })]), "{sent:?}");
}

/// The computer saying what this device says of its own refusals is just
/// an error it doesn't know: unconfirmed.
#[test]
fn the_computer_saying_revoked_here_is_unconfirmed() {
    let said = ReplyResult::Error("revoked-here".into());
    assert_eq!(outcome_of(&said, false), (Outcome::Say(Said::Unconfirmed), false));
    assert_eq!(outcome_of(&said, true), (Outcome::Say(Said::Unconfirmed), false));
}

/// Decided closes spend their grants on the worker too: round after round
/// leaves none behind, and a newer generation given meanwhile stays.
#[test]
fn decided_closes_leave_no_grants_behind() {
    use super::super::term_worker::TermWorker;
    let mut w = TermWorker::default();
    let attached = |hold| ReplyResult::Ok(Response::TerminalAttached { handle: 1, hold });
    for round in 0..50u64 {
        let process = format!("t{round}");
        let (_, tag) = w.attach(5, &process).unwrap();
        w.reply(tag, attached(Some(round)), Some("run-1"));
        let close = format!("c{round}");
        let request = Request::TerminalClose {
            close: close.clone(),
            process: process.clone(),
            generation: round,
            boot: "run-1".into(),
        };
        let (_, tag, _) = w.close(&close, request).unwrap();
        w.release(1);
        w.reply(tag, closed(CloseOutcome::Closed, None), None);
        w.retire(|c| c == close);
        w.take_news();
    }
    assert_eq!(w.granted_len(), 0);
    // A newer generation given before the answer stays.
    let (_, tag) = w.attach(5, "t").unwrap();
    w.reply(tag, attached(Some(1)), Some("run-1"));
    let request = Request::TerminalClose {
        close: "c".into(),
        process: "t".into(),
        generation: 1,
        boot: "run-1".into(),
    };
    let (_, close_tag, _) = w.close("c", request).unwrap();
    w.release(1);
    let (_, tag) = w.attach(6, "t").unwrap();
    w.reply(tag, attached(Some(2)), Some("run-1"));
    w.reply(close_tag, closed(CloseOutcome::Retained, Some(RetainedWhy::Shown)), None);
    assert_eq!(w.granted_len(), 1, "generation 2 stays");
}

/// Past the bound, a new hold takes the place of the oldest no pane
/// follows; the one it replaced only detaches from then on.
#[test]
fn holds_kept_per_computer_are_bounded() {
    use super::super::term_worker::{MAX_GRANTED, TermNews, TermWorker};
    let mut w = TermWorker::default();
    let holds = |w: &mut TermWorker| -> Vec<(String, Option<u64>)> {
        (w.take_news().into_iter())
            .filter_map(|news| match news {
                TermNews::Hold { process, hold, .. } => Some((process, hold)),
                _ => None,
            })
            .collect()
    };
    for n in 0..MAX_GRANTED as u64 {
        let (_, tag) = w.attach(n, &format!("t{n}")).unwrap();
        let attached = Response::TerminalAttached { handle: n + 1, hold: Some(1) };
        w.reply(tag, ReplyResult::Ok(attached), Some("run-1"));
        // All but the first stay shown.
        if n == 0 {
            w.release(1);
        }
    }
    // The oldest still shown is t1, but t0 no pane follows: t0 goes.
    w.take_news();
    let (_, tag) = w.attach(9999, "late").unwrap();
    let attached = Response::TerminalAttached { handle: 9999, hold: Some(1) };
    w.reply(tag, ReplyResult::Ok(attached), Some("run-1"));
    let said = holds(&mut w);
    assert!(said.contains(&("t0".into(), None)), "{said:?}");
    assert!(said.contains(&("late".into(), Some(1))), "{said:?}");
    assert_eq!(w.granted_len(), MAX_GRANTED);
}

/// Holds from a run that ended are dropped once the computer says its new
/// one, so they never fill the bound: a fresh hold in the new run is kept.
/// The same run, after a reconnect, keeps its holds.
#[test]
fn a_new_run_drops_the_old_runs_holds() {
    use super::super::term_worker::{MAX_GRANTED, TermNews, TermWorker};
    let attach = |w: &mut TermWorker, n: u64, run: &str| {
        let (_, tag) = w.attach(n, &format!("t{n}")).unwrap();
        let attached = Response::TerminalAttached { handle: n + 1, hold: Some(1) };
        w.reply(tag, ReplyResult::Ok(attached), Some(run));
        w.release(n + 1);
        w.take_news().into_iter().find_map(|news| match news {
            TermNews::Hold { hold, .. } => Some(hold),
            _ => None,
        })
    };
    let mut w = TermWorker::default();
    for n in 0..MAX_GRANTED as u64 {
        assert_eq!(attach(&mut w, n, "run-1"), Some(Some(1)));
    }
    assert_eq!(w.granted_len(), MAX_GRANTED);
    // The same run after a reconnect: kept.
    w.reset();
    w.take_news();
    w.run_known("run-1");
    assert_eq!(w.granted_len(), MAX_GRANTED);
    // A new run: they go, and a fresh hold is accepted.
    w.reset();
    w.run_known("run-2");
    assert_eq!(w.granted_len(), 0);
    assert_eq!(attach(&mut w, 9999, "run-2"), Some(Some(1)));
    // An old run's close never goes.
    let old = Request::TerminalClose {
        close: "c".into(),
        process: "t9999".into(),
        generation: 1,
        boot: "run-1".into(),
    };
    assert!(w.close("c", old).is_none());
    // The main thread drops the old run's holds too.
    let mut c = Closes::default();
    holding(&mut c, B, "t1", 1);
    c.boot(B, Some("run-1"));
    assert_eq!(c.holds.len(), 1);
    c.boot(B, Some("run-2"));
    assert!(c.holds.is_empty());
}
