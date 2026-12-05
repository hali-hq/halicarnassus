use hal_remote_client::{Error, HOLD_MS, HeldOp};
use hal_remote_proto::{self as proto, Request, Response};

use super::*;

const S: &str = "0123456789abcdef";
const NOW: u64 = 1_000_000_000;

fn image(len: usize) -> Image {
    Image { name: "a.png".into(), media_type: "image/png".into(), bytes: vec![7; len].into() }
}

fn pump(sends: &mut Sends, connected: bool) -> Vec<Do> {
    sends.pump(|_| connected)
}

/// The op and attempt of the one call in `done`, and its request.
fn call(done: &[Do]) -> (String, u64, Request) {
    match done {
        [Do::Call { op, attempt, request, .. }] => (op.clone(), *attempt, request.clone()),
        other => panic!("expected one call, got {other:?}"),
    }
}

fn uploads(done: &[Do]) -> Vec<(String, u64, usize)> {
    done.iter()
        .map(|d| match d {
            Do::Upload { op, attempt, index, .. } => (op.clone(), *attempt, *index),
            other => panic!("expected uploads, got {other:?}"),
        })
        .collect()
}

#[test]
fn a_message_goes_with_its_op_and_says_when_it_went() {
    let mut sends = Sends::default();
    let op = sends.add(S, "t1", "hi".into(), 0, false, NOW).unwrap();
    let (called, attempt, request) = call(&pump(&mut sends, false));
    assert_eq!(called, op);
    let Request::Send { thread, text, op: Some(sent_op), queue: false, .. } = request else {
        panic!("not a send")
    };
    assert_eq!((thread.as_str(), text.as_str(), sent_op.as_str()), ("t1", "hi", op.as_str()));
    // Offline, the link holds it: still cancellable.
    assert_eq!(sends.get(&op).unwrap().state, State::Held);
    sends.held(S, &[HeldOp { op: op.clone(), sent: true }]);
    assert_eq!(sends.get(&op).unwrap().state, State::Sent);
    assert_eq!(sends.cancel(&op).unwrap_err(), Error::AlreadySent.to_string());
    // Nothing goes twice.
    assert!(pump(&mut sends, true).is_empty());
    assert_eq!(sends.answered(&op, attempt, Ok(Response::Done)), None);
    assert!(sends.get(&op).is_none());
}

#[test]
fn held_ones_can_be_cancelled_until_they_go() {
    let mut sends = Sends::default();
    let op = sends.add(S, "t1", "hi".into(), 0, false, NOW).unwrap();
    let (_, attempt, _) = call(&pump(&mut sends, false));
    let Ok(Some(Do::Cancel { op: asked, .. })) = sends.cancel(&op) else { panic!() };
    assert_eq!(asked, op);
    // The link says whether it was.
    sends.answered(&op, attempt, Err(Error::Cancelled));
    assert_eq!(sends.of(&qualify(S, "t1")).count(), 0);
}

#[test]
fn an_expired_one_failed_and_an_unconfirmed_one_may_have_run() {
    let mut sends = Sends::default();
    let a = sends.add(S, "t1", "a".into(), 0, false, NOW).unwrap();
    let b = sends.add(S, "t1", "b".into(), 0, false, NOW).unwrap();
    let done = pump(&mut sends, false);
    let attempts: Vec<u64> = done
        .iter()
        .map(|d| match d {
            Do::Call { attempt, .. } => *attempt,
            _ => 0,
        })
        .collect();
    sends.answered(&a, attempts[0], Err(Error::Expired));
    sends.answered(&b, attempts[1], Err(Error::Unconfirmed));
    assert_eq!(sends.get(&a).unwrap().state, State::Failed);
    assert_eq!(sends.get(&b).unwrap().state, State::Unconfirmed);
    // Recovery reuses the op: the server answers a repeat with its first reply.
    sends.retry(&b, NOW + HOLD_MS).unwrap();
    let (op, _, _) = call(&pump(&mut sends, true));
    assert_eq!(op, b);
    sends.dismiss(&a).unwrap();
    assert!(sends.get(&a).is_none());
}

#[test]
fn images_upload_only_once_connected_and_in_order() {
    let mut sends = Sends::default();
    let first = sends.add(S, "t1", "look".into(), 2, false, NOW).unwrap();
    let second = sends.add(S, "t1", "and this".into(), 0, false, NOW).unwrap();
    // Still being read: nothing goes, not even the one after it.
    assert!(pump(&mut sends, true).is_empty());
    sends.read(&first, Ok(vec![image(10), image(20)]));
    // Offline: the bytes wait in memory, and so does the next message.
    assert!(pump(&mut sends, false).is_empty());
    assert_eq!(sends.held_bytes(), 30);
    let ups = uploads(&pump(&mut sends, true));
    assert_eq!(ups.len(), 2);
    let attempt = ups[0].1;
    assert!(sends.uploaded(&first, attempt, 0, Ok(proto::Upload("u0".into()))).is_empty());
    let (op, sent, request) =
        call(&sends.uploaded(&first, attempt, 1, Ok(proto::Upload("u1".into()))));
    assert_eq!(op, first);
    let Request::Send { images, .. } = request else { panic!() };
    assert_eq!(images, [proto::Upload("u0".into()), proto::Upload("u1".into())]);
    // The server may yet have lost its uploads (and need it again): the
    // next one waits for its answer, then goes.
    assert!(pump(&mut sends, true).is_empty());
    sends.answered(&first, sent, Ok(Response::Done));
    let (op, _, _) = call(&pump(&mut sends, true));
    assert_eq!(op, second);
}

#[test]
fn a_disconnect_between_upload_and_send_uploads_again_without_sending_twice() {
    let mut sends = Sends::default();
    let op = sends.add(S, "t1", "look".into(), 1, false, NOW).unwrap();
    sends.read(&op, Ok(vec![image(10)]));
    // Mid-upload, the connection goes: back to waiting, nothing sent.
    let ups = uploads(&pump(&mut sends, true));
    sends.uploaded(&op, ups[0].1, 0, Err(Error::Disconnected));
    assert_eq!(sends.get(&op).unwrap().state, State::Waiting);
    // A late answer for that round is stale.
    let stale = sends.uploaded(&op, ups[0].1, 0, Ok(proto::Upload("old".into())));
    assert!(stale.is_empty());
    // Not again at once (the app may not have heard the connection went):
    // with the next connection.
    assert!(pump(&mut sends, true).is_empty());
    sends.connected(S);
    // Uploaded on reconnect, then the connection goes before the message
    // does: the link holds it, and on the next connection the server has
    // lost the upload and refuses it without running it.
    let ups = uploads(&pump(&mut sends, true));
    let (_, attempt, _) = call(&sends.uploaded(&op, ups[0].1, 0, Ok(proto::Upload("u".into()))));
    let lost = Error::Host { reason: proto::UPLOAD_LOST.into() };
    assert!(sends.answered(&op, attempt, Err(lost)).is_none());
    // So it uploads again and goes with a new op (the server keeps its
    // refusal for the old one), once.
    let ups = uploads(&pump(&mut sends, true));
    let new_op = ups[0].0.clone();
    assert_ne!(new_op, op);
    let (sent_op, attempt, _) =
        call(&sends.uploaded(&new_op, ups[0].1, 0, Ok(proto::Upload("u2".into()))));
    assert_eq!(sent_op, new_op);
    assert!(sends.answered(&new_op, attempt, Ok(Response::Done)).is_none());
    assert_eq!(sends.held_bytes(), 0, "the bytes go once it's done");
}

#[test]
fn a_disconnect_between_send_and_answer_keeps_the_op() {
    let mut sends = Sends::default();
    let op = sends.add(S, "t1", "look".into(), 1, false, NOW).unwrap();
    sends.read(&op, Ok(vec![image(10)]));
    let ups = uploads(&pump(&mut sends, true));
    let (_, attempt, _) = call(&sends.uploaded(&op, ups[0].1, 0, Ok(proto::Upload("u".into()))));
    sends.held(S, &[HeldOp { op: op.clone(), sent: true }]);
    // The link sends it again itself, same op; the server answers the
    // repeat with its first reply. Nothing is uploaded again.
    assert!(pump(&mut sends, true).is_empty());
    assert_eq!(sends.get(&op).unwrap().state, State::Sent);
    sends.answered(&op, attempt, Ok(Response::Done));
    assert!(sends.get(&op).is_none());
}

#[test]
fn uploads_waiting_too_long_fail_unsent() {
    let mut sends = Sends::default();
    let op = sends.add(S, "t1", "look".into(), 1, false, NOW).unwrap();
    sends.read(&op, Ok(vec![image(10)]));
    assert!(pump(&mut sends, false).is_empty());
    assert_eq!(sends.next_deadline(), Some(NOW + HOLD_MS));
    assert!(!sends.expire(NOW + HOLD_MS - 1));
    assert!(sends.expire(NOW + HOLD_MS));
    let send = sends.get(&op).unwrap();
    assert_eq!(send.state, State::Failed);
    assert_eq!(send.error.as_deref(), Some(Error::Expired.to_string().as_str()));
    assert_eq!(sends.next_deadline(), None);
}

#[test]
fn image_bytes_are_bounded() {
    let mut sends = Sends::default();
    let big = sends.add(S, "t1", "x".into(), 1, false, NOW).unwrap();
    sends.read(&big, Ok(vec![image(MAX_IMAGE_BYTES + 1)]));
    assert_eq!(sends.get(&big).unwrap().state, State::Failed);
    let mut ops = Vec::new();
    for _ in 0..(MAX_HELD_BYTES / MAX_IMAGE_BYTES) {
        let op = sends.add(S, "t1", "x".into(), 1, false, NOW).unwrap();
        sends.read(&op, Ok(vec![image(MAX_IMAGE_BYTES)]));
        ops.push(op);
    }
    assert!(ops.iter().all(|op| sends.get(op).unwrap().state == State::Waiting));
    let over = sends.add(S, "t1", "x".into(), 1, false, NOW).unwrap();
    sends.read(&over, Ok(vec![image(1)]));
    assert_eq!(sends.get(&over).unwrap().state, State::Failed);
    assert!(sends.held_bytes() <= MAX_HELD_BYTES);
}

#[test]
fn a_draft_starts_its_thread_with_the_first_message_and_survives_failures() {
    let mut sends = Sends::default();
    let draft = sends.new_draft(S, "/srv/project");
    let inner = draft.strip_prefix(&format!("remote:{S}:")).unwrap().to_owned();
    assert!(is_draft(&inner));
    sends.draft_mut(&draft).unwrap().model = Some("hal.claude:opus".into());
    let op = sends.add(S, &inner, "start".into(), 0, false, NOW).unwrap();
    // A second message while it starts is refused.
    assert!(sends.add(S, &inner, "more".into(), 0, false, NOW).is_err());
    let (_, attempt, request) = call(&pump(&mut sends, true));
    let Request::NewThread(new) = request else { panic!("not a new thread") };
    assert_eq!(new.cwd, "/srv/project");
    assert_eq!(new.prompt, "start");
    assert_eq!(new.model.as_deref(), Some("hal.claude:opus"));
    assert_eq!(new.op.as_deref(), Some(op.as_str()));
    // A failure leaves the draft as it was.
    let refused = Error::Host { reason: "No such project".into() };
    assert!(sends.answered(&op, attempt, Err(refused)).is_none());
    assert!(sends.draft(&draft).unwrap().thread.is_none());
    // The server answered that op: a retry takes a new one.
    sends.retry(&op, NOW).unwrap();
    let (new_op, attempt, _) = call(&pump(&mut sends, true));
    assert_ne!(new_op, op);
    let bound =
        sends.answered(&new_op, attempt, Ok(Response::ThreadStarted { thread: "t9".into() }));
    assert_eq!(bound, Some(Bound { draft: draft.clone(), thread: qualify(S, "t9") }));
    assert_eq!(sends.draft(&draft).unwrap().thread.as_deref(), Some("t9"));
    // Sent to the draft again (its pane hasn't moved on): a message to the thread.
    sends.add(S, &inner, "more".into(), 0, false, NOW).unwrap();
    let (_, _, request) = call(&pump(&mut sends, true));
    assert!(matches!(request, Request::Send { thread, .. } if thread == "t9"));
}

#[test]
fn forgetting_a_server_drops_its_sends_and_drafts() {
    let mut sends = Sends::default();
    let draft = sends.new_draft(S, "/p");
    sends.add(S, "t1", "x".into(), 0, false, NOW).unwrap();
    let other = "fedcba9876543210";
    sends.add(other, "t1", "x".into(), 0, false, NOW).unwrap();
    sends.forget_server(S);
    assert!(sends.draft(&draft).is_none());
    assert_eq!(sends.servers(), [other.to_owned()]);
}

#[test]
fn an_upload_answered_with_something_else_fails_rather_than_loop() {
    let mut sends = Sends::default();
    let op = sends.add(S, "t1", "look".into(), 1, false, NOW).unwrap();
    sends.read(&op, Ok(vec![image(10)]));
    let ups = uploads(&pump(&mut sends, true));
    sends.uploaded(&op, ups[0].1, 0, Err(Error::Unexpected));
    assert_eq!(sends.get(&op).unwrap().state, State::Failed);
    assert!(pump(&mut sends, true).is_empty());
}

#[test]
fn a_new_thread_that_may_have_started_takes_no_second_first_message() {
    let mut sends = Sends::default();
    let draft = sends.new_draft(S, "/p");
    let inner = draft.strip_prefix(&format!("remote:{S}:")).unwrap().to_owned();
    let op = sends.add(S, &inner, "start".into(), 0, false, NOW).unwrap();
    let (_, attempt, _) = call(&pump(&mut sends, true));
    sends.answered(&op, attempt, Err(Error::Unconfirmed));
    let refused = sends.add(S, &inner, "again".into(), 0, false, NOW).unwrap_err();
    assert!(refused.contains("retry"), "{refused}");
    // Retrying goes with the same op (the server won't start it twice).
    sends.retry(&op, NOW).unwrap();
    let (again, _, _) = call(&pump(&mut sends, true));
    assert_eq!(again, op);
    // One that failed outright doesn't stand in the way.
    let other = sends.new_draft(S, "/p");
    let other_inner = other.strip_prefix(&format!("remote:{S}:")).unwrap().to_owned();
    let first = sends.add(S, &other_inner, "x".into(), 0, false, NOW).unwrap();
    let (_, attempt, _) = call(&pump(&mut sends, true));
    sends.answered(&first, attempt, Err(Error::Expired));
    assert!(sends.add(S, &other_inner, "y".into(), 0, false, NOW).is_ok());
}

#[test]
fn what_can_be_done_to_a_send_is_checked_first() {
    let mut sends = Sends::default();
    let op = sends.add(S, "t1", "hi".into(), 0, false, NOW).unwrap();
    call(&pump(&mut sends, false));
    assert!(sends.check(&op, Action::Cancel).is_ok());
    assert!(sends.check(&op, Action::Retry).is_err());
    assert!(sends.check(&op, Action::Dismiss).is_err());
    sends.held(S, &[HeldOp { op: op.clone(), sent: true }]);
    assert_eq!(sends.check(&op, Action::Cancel), Err(Error::AlreadySent.to_string()));
    assert!(sends.check("gone", Action::Cancel).is_err());
}

#[test]
fn failed_sends_give_their_pictures_up_for_new_ones() {
    let mut sends = Sends::default();
    let mut old = Vec::new();
    for _ in 0..(MAX_HELD_BYTES / MAX_IMAGE_BYTES) {
        let op = sends.add(S, "t1", "x".into(), 1, false, NOW).unwrap();
        sends.read(&op, Ok(vec![image(MAX_IMAGE_BYTES)]));
        old.push(op);
    }
    // They wait too long and fail, keeping their pictures for a retry...
    assert!(pump(&mut sends, false).is_empty());
    sends.expire(NOW + HOLD_MS);
    // ...until a new picture needs the room.
    let new = sends.add(S, "t1", "y".into(), 1, false, NOW + HOLD_MS).unwrap();
    sends.read(&new, Ok(vec![image(10)]));
    assert_eq!(sends.get(&new).unwrap().state, State::Waiting);
    assert!(sends.held_bytes() <= MAX_HELD_BYTES);
    assert!(sends.retry(&old[0], NOW + HOLD_MS).is_err(), "its picture is gone");
}

#[test]
fn held_only_reports_distinct_targets_whose_state_changed() {
    let mut sends = Sends::default();
    let a = sends.add(S, "t1", "a".into(), 0, false, NOW).unwrap();
    let b = sends.add(S, "t2", "b".into(), 0, false, NOW).unwrap();
    let c = sends.add(S, "t1", "c".into(), 0, false, NOW).unwrap();
    let done = pump(&mut sends, false);
    let a_attempt = done
        .iter()
        .find_map(|d| match d {
            Do::Call { op, attempt, .. } if op == &a => Some(*attempt),
            _ => None,
        })
        .unwrap();

    // Reporting the same Held state changes nothing.
    let same = sends.held(
        S,
        &[
            HeldOp { op: a.clone(), sent: false },
            HeldOp { op: b.clone(), sent: false },
            HeldOp { op: c.clone(), sent: false },
        ],
    );
    assert!(same.is_empty());

    // Flipping a, b, c to Sent reports each distinct target once (t1 once for a + c, t2 once for b).
    let flipped = sends.held(
        S,
        &[
            HeldOp { op: a.clone(), sent: true },
            HeldOp { op: b.clone(), sent: true },
            HeldOp { op: c.clone(), sent: true },
        ],
    );
    assert_eq!(flipped, vec![qualify(S, "t1"), qualify(S, "t2")]);

    // Acking A removes A; the follow-up held snapshot with B and C unchanged must not touch B or C.
    assert_eq!(sends.answered(&a, a_attempt, Ok(Response::Done)), None);
    let after_ack = sends.held(S, &[HeldOp { op: b, sent: true }, HeldOp { op: c, sent: true }]);
    assert!(after_ack.is_empty(), "unchanged surviving sends must not be touched");
}

/// What was on its way under the old pairing (#420): a held message, a new
/// thread with an image waiting for the connection, one uploading and one
/// that went without an answer.
struct InFlight {
    draft: String,
    held: (String, u64),
    new_thread: String,
    uploading: (String, u64),
    sent: (String, u64),
}

const OTHER: &str = "fedcba9876543210";

fn in_flight(sends: &mut Sends) -> InFlight {
    // One that went out on the old link, no answer yet.
    let sent = sends.add(S, "t0", "went".into(), 0, false, NOW).unwrap();
    let (_, sent_attempt, _) = call(&pump(sends, false));
    sends.held(S, &[HeldOp { op: sent.clone(), sent: true }]);
    // One with the link, not gone out.
    let held = sends.add(S, "t1", "held".into(), 0, false, NOW).unwrap();
    let (_, held_attempt, _) = call(&pump(sends, false));
    // Uploading its image: on another server, which goes through the same
    // steps, since here the held one's order would keep it waiting.
    let uploading = sends.add(OTHER, "t2", "pic".into(), 1, false, NOW).unwrap();
    sends.read(&uploading, Ok(vec![image(10)]));
    let up = uploads(&sends.pump(|s| s == OTHER));
    // A new thread with an image, offline: waits to upload.
    let draft = sends.new_draft(S, "/p");
    let draft_id = draft.strip_prefix(&qualify(S, "")).unwrap().to_owned();
    let new_thread = sends.add(S, &draft_id, "start".into(), 1, false, NOW).unwrap();
    sends.read(&new_thread, Ok(vec![image(10)]));
    assert!(pump(sends, false).is_empty(), "waits for the connection");
    InFlight {
        draft,
        held: (held, held_attempt),
        new_thread,
        uploading: (uploading, up[0].1),
        sent: (sent, sent_attempt),
    }
}

#[test]
fn pairing_again_stops_what_was_on_its_way() {
    let mut sends = Sends::default();
    let f = in_flight(&mut sends);
    sends.repaired(S, "Build box");
    sends.repaired(OTHER, "Other box");
    let state = |sends: &Sends, op: &str| sends.get(op).unwrap().state;

    // Never handed to a link: stopped, text and images kept to send again.
    for op in [&f.new_thread, &f.uploading.0] {
        let send = sends.get(op).unwrap();
        assert_eq!(send.state, State::Failed, "{op}");
        assert!(send.error.as_deref().unwrap().contains("was paired again: not sent"));
    }
    assert_eq!(sends.get(&f.new_thread).unwrap().images.len(), 1);
    assert_eq!(sends.draft(&f.draft).unwrap().project, "/p", "the draft stays");
    // Handed to the link, held or gone: it may have reached the old
    // computer. Unconfirmed, with its op and text.
    for op in [&f.held.0, &f.sent.0] {
        assert_eq!(state(&sends, op), State::Unconfirmed, "{op}");
    }
    assert_eq!(sends.get(&f.held.0).unwrap().text, "held");

    // The new link connects: nothing goes, and the old link's late answers
    // are stale.
    sends.connected(S);
    sends.connected(OTHER);
    assert!(pump(&mut sends, true).is_empty());
    let upload = proto::Upload("u1".into());
    assert!(sends.uploaded(&f.uploading.0, f.uploading.1, 0, Ok(upload)).is_empty());
    assert_eq!(sends.answered(&f.held.0, f.held.1, Err(Error::Disconnected)), None);
    assert_eq!(sends.answered(&f.sent.0, f.sent.1, Ok(Response::Done)), None);
    assert_eq!(state(&sends, &f.held.0), State::Unconfirmed);
    assert_eq!(state(&sends, &f.sent.0), State::Unconfirmed);
    assert!(pump(&mut sends, true).is_empty());

    // What may have reached the old computer is never repeated on the new
    // pairing...
    for op in [&f.held.0, &f.sent.0] {
        assert!(sends.check(op, Action::Retry).is_err());
        assert!(sends.retry(op, NOW).is_err());
    }
    assert!(pump(&mut sends, true).is_empty());
    sends.dismiss(&f.sent.0).unwrap();
    // ...while one that never went is the user's to send again.
    sends.check(&f.new_thread, Action::Retry).unwrap();
    sends.retry(&f.new_thread, NOW).unwrap();
    let up = uploads(&pump(&mut sends, true));
    assert_eq!(up[0].0, f.new_thread);
}

/// The race: the op was handed to the old link, which wrote it, but the
/// drain saying so hasn't run when the pairing completes (and the old
/// link's is dropped with it). Still unconfirmed, never sent again.
#[test]
fn a_send_handed_to_the_old_link_counts_as_possibly_sent() {
    let mut sends = Sends::default();
    let op = sends.add(S, "t1", "hi".into(), 0, false, NOW).unwrap();
    let (called, attempt, _) = call(&pump(&mut sends, true));
    assert_eq!(called, op);
    // No `held` report: as far as this side knows it's still held.
    assert_eq!(sends.get(&op).unwrap().state, State::Held);
    sends.repaired(S, "Build box");
    assert_eq!(sends.get(&op).unwrap().state, State::Unconfirmed);
    assert_eq!(sends.get(&op).unwrap().op, op, "keeps its op");
    // The old link's late answer is stale.
    assert_eq!(sends.answered(&op, attempt, Err(Error::Disconnected)), None);
    sends.connected(S);
    assert!(pump(&mut sends, true).is_empty());
    assert!(sends.check(&op, Action::Retry).is_err());
    assert!(sends.retry(&op, NOW).is_err());
    assert!(pump(&mut sends, true).is_empty());
}

/// An unconfirmed op the user retried on the old pairing, still waiting
/// for its images to go up when it's paired again, stays uncertain.
#[test]
fn a_retried_unconfirmed_send_stays_uncertain_after_pairing_again() {
    let mut sends = Sends::default();
    let op = sends.add(S, "t1", "pic".into(), 1, false, NOW).unwrap();
    sends.read(&op, Ok(vec![image(10)]));
    let up = uploads(&pump(&mut sends, true));
    let upload = proto::Upload("u1".into());
    let (_, attempt, _) = call(&sends.uploaded(&op, up[0].1, 0, Ok(upload)));
    sends.answered(&op, attempt, Err(Error::Unconfirmed));
    // Retried offline: waits to upload again, with the same op.
    sends.retry(&op, NOW).unwrap();
    assert!(pump(&mut sends, false).is_empty());
    assert_eq!(sends.get(&op).unwrap().state, State::Waiting);
    sends.repaired(S, "Build box");
    assert_eq!(sends.get(&op).unwrap().state, State::Unconfirmed);
    assert!(sends.retry(&op, NOW).is_err());
    sends.connected(S);
    assert!(pump(&mut sends, true).is_empty());
}

/// However many a new pairing stops, none is trimmed away: the user sees
/// each one.
#[test]
fn sends_stopped_by_pairing_again_are_never_trimmed() {
    let mut sends = Sends::default();
    let count = MAX_FINISHED + 10;
    let ops: Vec<String> =
        (0..count).map(|i| sends.add(S, "t1", format!("m{i}"), 0, false, NOW).unwrap()).collect();
    assert_eq!(pump(&mut sends, false).len(), count);
    sends.repaired(S, "Build box");
    // Other finished ones come and trim.
    for i in 0..MAX_FINISHED + 5 {
        let op = sends.add(OTHER, "t2", format!("o{i}"), 0, false, NOW).unwrap();
        let (_, attempt, _) = call(&sends.pump(|s| s == OTHER));
        sends.answered(&op, attempt, Err(Error::Host { reason: "no".into() }));
    }
    for op in &ops {
        assert_eq!(sends.get(op).map(|s| s.state), Some(State::Unconfirmed), "{op}");
    }
    let others = sends.sends.iter().filter(|s| s.server == OTHER).count();
    assert_eq!(others, MAX_FINISHED, "the rest are trimmed as before");
}

#[test]
fn an_unconfirmed_send_from_before_isnt_repeated_after_pairing_again() {
    let mut sends = Sends::default();
    let op = sends.add(S, "t1", "hi".into(), 0, false, NOW).unwrap();
    let (_, attempt, _) = call(&pump(&mut sends, false));
    sends.answered(&op, attempt, Err(Error::Unconfirmed));
    // Before: a retry repeats its op.
    sends.check(&op, Action::Retry).unwrap();
    assert_eq!(sends.repaired(S, "Build box"), vec![qualify(S, "t1")]);
    let send = sends.get(&op).unwrap();
    assert_eq!(send.state, State::Unconfirmed);
    // Why it won't go again shows at once, not only when Retry is refused.
    let error = send.error.as_deref().unwrap();
    assert!(error.contains("Build box was paired again: this may already have run"), "{error}");
    assert!(sends.retry(&op, NOW).is_err());
    assert!(pump(&mut sends, true).is_empty());
}

#[test]
fn forgetting_then_pairing_again_sends_nothing() {
    let mut sends = Sends::default();
    let _ = in_flight(&mut sends);
    sends.forget_server(S);
    sends.forget_server(OTHER);
    assert!(sends.repaired(S, "Build box").is_empty());
    sends.connected(S);
    assert!(pump(&mut sends, true).is_empty());
}

#[test]
fn a_reconnect_on_the_same_pairing_still_sends_what_waited() {
    let mut sends = Sends::default();
    let f = in_flight(&mut sends);
    // The old link drops: the upload waits for the next connection.
    let gone = sends.uploaded(&f.uploading.0, f.uploading.1, 0, Err(Error::Disconnected));
    assert!(gone.is_empty());
    sends.connected(S);
    sends.connected(OTHER);
    // No pairing completed: the new thread's and the parked upload go up
    // again (the held and sent ones are the link's to replay).
    let up = uploads(&pump(&mut sends, true));
    let ops: Vec<&str> = up.iter().map(|(op, _, _)| op.as_str()).collect();
    assert!(ops.contains(&f.uploading.0.as_str()), "{ops:?}");
    assert!(ops.contains(&f.new_thread.as_str()), "{ops:?}");
    assert_eq!(sends.get(&f.held.0).unwrap().state, State::Held);
    assert_eq!(sends.get(&f.sent.0).unwrap().state, State::Sent);
}
