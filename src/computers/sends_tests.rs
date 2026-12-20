use hal_remote_client::{Error, HOLD_MS, HeldOp};
use hal_remote_proto::{self as proto, Request, Response};

use super::*;

const S: &str = "0123456789abcdef";
const NOW: u64 = 1_000_000_000;

fn image(len: usize) -> Image {
    Image {
        name: "a.png".into(),
        media_type: "image/png".into(),
        bytes: vec![7; len].into(),
        handle: None,
    }
}

/// Hand out what can go, every new thread's project listed (the gate has
/// its own tests).
fn pump(sends: &mut Sends, connected: bool) -> Vec<Do> {
    sends.pump(|_| connected, |_, _| Offer::Listed)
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
    // Recovery reuses the op (the server answers a repeat with its first
    // reply) while the server still remembers it, never after.
    assert!(sends.retry(&b, NOW + HOLD_MS).is_err());
    sends.retry(&b, NOW + 60_000).unwrap();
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

/// The composer knows a send by its id: an automatic retry after a lost
/// upload takes a new op but keeps the id, so when that retry fails, Edit
/// finds the send and its picture.
#[test]
fn a_send_keeps_its_id_and_picture_through_an_automatic_retry() {
    let mut sends = Sends::default();
    let id = sends.add(S, "t1", "look".into(), 1, false, NOW).unwrap();
    sends.read(&id, Ok(vec![Image { handle: Some("h1".into()), ..image(10) }]));
    let ups = uploads(&pump(&mut sends, true));
    let (_, attempt, _) = call(&sends.uploaded(&id, ups[0].1, 0, Ok(proto::Upload("u".into()))));
    let lost = Error::Host { reason: proto::UPLOAD_LOST.into() };
    assert!(sends.answered(&id, attempt, Err(lost)).is_none());
    let ups = uploads(&pump(&mut sends, true));
    let op = ups[0].0.clone();
    assert_ne!(op, id);
    assert_eq!(sends.op_of(&id), Some(op.as_str()));
    let (_, attempt, _) = call(&sends.uploaded(&op, ups[0].1, 0, Ok(proto::Upload("u2".into()))));
    let refused = Error::Host { reason: "No such thread.".into() };
    assert!(sends.answered(&op, attempt, Err(refused)).is_none());
    let send = sends.get(&op).unwrap();
    assert_eq!((send.id.as_str(), send.state), (id.as_str(), State::Failed));
    assert_eq!(send.images[0].handle.as_deref(), Some("h1"), "Edit puts this picture back");
}

#[test]
fn a_lost_upload_that_cannot_retry_shows_the_desktop_message() {
    let mut sends = Sends::default();
    let op = sends.add(S, "t1", "look".into(), 0, false, NOW).unwrap();
    let (_, attempt, _) = call(&pump(&mut sends, true));
    let lost = Error::Host { reason: proto::UPLOAD_LOST.into() };

    sends.answered(&op, attempt, Err(lost));

    let send = sends.get(&op).unwrap();
    assert_eq!(send.state, State::Failed);
    assert_eq!(send.error, Some(for_computer(proto::UPLOAD_LOST_MESSAGE)));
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
    assert!(!new.new_worktree && new.worktree.is_none());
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
    assert!(sends.check(&op, Action::Cancel, NOW).is_ok());
    assert!(sends.check(&op, Action::Retry, NOW).is_err());
    assert!(sends.check(&op, Action::Dismiss, NOW).is_err());
    sends.held(S, &[HeldOp { op: op.clone(), sent: true }]);
    assert_eq!(sends.check(&op, Action::Cancel, NOW), Err(Error::AlreadySent.to_string()));
    assert!(sends.check("gone", Action::Cancel, NOW).is_err());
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
    let up = uploads(&sends.pump(|s| s == OTHER, |_, _| Offer::Listed));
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
        assert!(sends.check(op, Action::Retry, NOW).is_err());
        assert!(sends.retry(op, NOW).is_err());
    }
    assert!(pump(&mut sends, true).is_empty());
    sends.dismiss(&f.sent.0).unwrap();
    // ...while one that never went is the user's to send again.
    sends.check(&f.new_thread, Action::Retry, NOW).unwrap();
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
    assert!(sends.check(&op, Action::Retry, NOW).is_err());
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
        let (_, attempt, _) = call(&sends.pump(|s| s == OTHER, |_, _| Offer::Listed));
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
    sends.check(&op, Action::Retry, NOW).unwrap();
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

// ---- The new-thread gate --------------------------------------------------------

const APP: &str = "/Users/me/app";

fn gone(_: &str, _: &str) -> Offer {
    Offer::Gone("app isn't on Ada's MacBook Pro any more".into())
}

/// A new thread's first message waits, offline or before its computer's list
/// came on this connection, without going to the link; it goes once the
/// list has the draft's project. Messages to existing threads aren't held.
#[test]
fn a_new_thread_waits_until_its_project_is_listed() {
    let mut sends = Sends::default();
    let draft = sends.new_draft(S, APP);
    let id = draft.strip_prefix(&format!("remote:{S}:")).unwrap().to_owned();
    let op = sends.add(S, &id, "start".into(), 0, false, NOW).unwrap();
    let msg = sends.add(OTHER, "t1", "hi".into(), 0, false, NOW).unwrap();
    let done = sends.pump(|_| false, |_, _| Offer::Wait);
    // Only the message to an existing thread went to its link.
    assert_eq!(call(&done).0, msg);
    assert_eq!(sends.get(&op).unwrap().state, State::Waiting);
    assert!(sends.pump(|_| true, |_, _| Offer::Wait).is_empty());
    let asked = std::cell::RefCell::new(Vec::new());
    let done = sends.pump(
        |_| true,
        |server, project| {
            asked.borrow_mut().push((server.to_owned(), project.to_owned()));
            Offer::Listed
        },
    );
    let (called, _, request) = call(&done);
    assert_eq!(called, op);
    assert!(matches!(request, Request::NewThread(n) if n.cwd == APP));
    assert_eq!(asked.into_inner(), [(S.to_owned(), APP.to_owned())]);
}

/// A list on this connection without the project stops it, never sent, its
/// draft as it was; what comes after it isn't held back.
#[test]
fn a_new_thread_whose_project_is_gone_stops_unsent_with_its_draft() {
    let mut sends = Sends::default();
    let draft = sends.new_draft(S, APP);
    let id = draft.strip_prefix(&format!("remote:{S}:")).unwrap().to_owned();
    let op = sends.add(S, &id, "start".into(), 0, false, NOW).unwrap();
    let after = sends.add(S, "t1", "hi".into(), 0, false, NOW).unwrap();
    let done = sends.pump(|_| true, gone);
    assert_eq!(call(&done).0, after);
    let send = sends.get(&op).unwrap();
    assert_eq!(send.state, State::Failed);
    assert!(!send.handed);
    assert!(send.error.as_deref().unwrap().contains("isn't on Ada's MacBook Pro any more"));
    assert_eq!(sends.draft(&draft).unwrap().project, APP);
    assert_eq!(sends.draft(&draft).unwrap().thread, None);
    // Retried once it's back, it goes.
    sends.retry(&op, NOW).unwrap();
    assert_eq!(call(&pump(&mut sends, true)).0, op);
}

/// A new thread's images wait for the gate too, then each upload carries
/// the draft's project for the link to check right before it goes; an
/// existing thread's carry none. The link refusing one (the project gone
/// during the upload) stops it, never sent, and nothing more goes up.
#[test]
fn a_new_threads_uploads_carry_its_project_and_stop_if_it_goes() {
    let mut sends = Sends::default();
    let draft = sends.new_draft(S, APP);
    let id = draft.strip_prefix(&format!("remote:{S}:")).unwrap().to_owned();
    let op = sends.add(S, &id, "look".into(), 2, false, NOW).unwrap();
    sends.read(&op, Ok(vec![image(3), image(4)]));
    assert!(sends.pump(|_| true, |_, _| Offer::Wait).is_empty());
    let done = sends.pump(|_| true, |_, _| Offer::Listed);
    let projects: Vec<Option<&str>> = done
        .iter()
        .map(|d| match d {
            Do::Upload { project, .. } => project.as_deref(),
            other => panic!("expected uploads, got {other:?}"),
        })
        .collect();
    assert_eq!(projects, [Some(APP), Some(APP)]);
    let (_, attempt, _) = uploads(&done)[0].clone();
    assert!(sends.gone(&op, attempt, "app isn't on Ada's MacBook Pro any more"));
    let send = sends.get(&op).unwrap();
    assert_eq!(send.state, State::Failed);
    assert!(!send.handed);
    // The other image's answer is stale now: no call goes.
    let upload = proto::Upload("u2".into());
    assert!(sends.uploaded(&op, attempt, 1, Ok(upload)).is_empty());
    assert!(pump(&mut sends, true).is_empty());
    assert_eq!(sends.draft(&draft).unwrap().thread, None);

    // An existing thread's images carry no project.
    let msg = sends.add(S, "t1", "hi".into(), 1, false, NOW).unwrap();
    sends.read(&msg, Ok(vec![image(3)]));
    let done = pump(&mut sends, true);
    assert!(matches!(&done[..], [Do::Upload { project: None, .. }]));
}

/// A new thread whose op may have reached its computer (it went out, then
/// ended unconfirmed) and is retried while the project is gone stays
/// unconfirmed with its op: it may yet have run, so a fresh first message
/// can't start the thread a second time. That holds whether this side's
/// gate stops it or the link refuses it on its own list (a race), and the
/// link's refusal never spends the op.
#[test]
fn a_possibly_sent_new_thread_stays_unconfirmed_when_its_project_goes() {
    let mut sends = Sends::default();
    let draft = sends.new_draft(S, APP);
    let id = draft.strip_prefix(&format!("remote:{S}:")).unwrap().to_owned();
    let op = sends.add(S, &id, "start".into(), 0, false, NOW).unwrap();
    let (_, attempt, _) = call(&pump(&mut sends, true));
    sends.held(S, &[HeldOp { op: op.clone(), sent: true }]);
    assert!(sends.answered(&op, attempt, Err(Error::Unconfirmed)).is_none());
    assert_eq!(sends.get(&op).unwrap().state, State::Unconfirmed);

    // Retried, this side's gate finds the project gone.
    sends.retry(&op, NOW).unwrap();
    assert!(sends.pump(|_| true, gone).is_empty());
    let send = sends.get(&op).unwrap();
    assert_eq!(send.state, State::Unconfirmed);
    assert!(send.error.as_deref().unwrap().contains("may have reached it"));
    assert!(sends.add(S, &id, "again".into(), 0, false, NOW).is_err(), "no second start");

    // Retried, this side lists it but the link's list doesn't: the link's
    // refusal keeps it unconfirmed, and its op.
    sends.retry(&op, NOW).unwrap();
    let (called, attempt, _) = call(&pump(&mut sends, true));
    assert_eq!(called, op);
    assert!(sends.answered(&op, attempt, Err(Error::ProjectGone)).is_none());
    assert_eq!(sends.get(&op).unwrap().state, State::Unconfirmed);
    sends.retry(&op, NOW).unwrap();
    let (called, attempt, _) = call(&pump(&mut sends, true));
    assert_eq!(called, op, "the same op goes once it's back");
    assert!(sends.gone(&op, attempt, "app isn't on Ada's MacBook Pro any more"));
    assert_eq!(sends.get(&op).unwrap().state, State::Unconfirmed);
    assert!(sends.add(S, &id, "again".into(), 0, false, NOW).is_err());
}

/// One that never went out, refused by the link because its list lacks the
/// project, failed unsent: its op isn't spent, so a retry keeps it.
#[test]
fn a_link_refusal_for_a_gone_project_doesnt_spend_the_op() {
    let mut sends = Sends::default();
    let draft = sends.new_draft(S, APP);
    let id = draft.strip_prefix(&format!("remote:{S}:")).unwrap().to_owned();
    let op = sends.add(S, &id, "start".into(), 0, false, NOW).unwrap();
    let (_, attempt, _) = call(&pump(&mut sends, true));
    assert!(sends.gone(&op, attempt, "app isn't on Ada's MacBook Pro any more"));
    let send = sends.get(&op).unwrap();
    assert_eq!(send.state, State::Failed);
    assert!(send.error.as_deref().unwrap().ends_with("it wasn't sent."));
    sends.retry(&op, NOW).unwrap();
    assert_eq!(call(&pump(&mut sends, true)).0, op);
}

// ---- Retrying one that may have run ---------------------------------------------

/// A new thread that went out, lost its answer and ended unconfirmed.
fn unconfirmed_new_thread(sends: &mut Sends, images: u32) -> (String, String) {
    let draft = sends.new_draft(S, APP);
    let id = draft.strip_prefix(&format!("remote:{S}:")).unwrap().to_owned();
    let op = sends.add(S, &id, "start".into(), images, false, NOW).unwrap();
    if images > 0 {
        sends.read(&op, Ok((0..images).map(|_| image(3)).collect()));
        let up = uploads(&pump(sends, true));
        let mut last = Vec::new();
        for (op, attempt, index) in up {
            last = sends.uploaded(&op, attempt, index, Ok(proto::Upload(format!("u{index}"))));
        }
        assert!(matches!(&last[..], [Do::Call { .. }]));
    } else {
        call(&pump(sends, true));
    }
    let attempt = sends.get(&op).unwrap().attempt;
    sends.held(S, &[HeldOp { op: op.clone(), sent: true }]);
    assert!(sends.answered(&op, attempt, Err(Error::Unconfirmed)).is_none());
    assert_eq!(sends.get(&op).unwrap().state, State::Unconfirmed);
    (op, id)
}

/// Past its first send's deadline, one that may have run is never sent
/// again, even with its project back: the computer may have forgotten the
/// op. Before it, a retry keeps that deadline rather than renewing it.
#[test]
fn a_possibly_run_op_is_never_retried_after_its_first_deadline() {
    let mut sends = Sends::default();
    let (op, id) = unconfirmed_new_thread(&mut sends, 0);
    // Retried within the window: it keeps its first send's deadline.
    sends.retry(&op, NOW + 60_000).unwrap();
    assert_eq!(sends.get(&op).unwrap().made_ms, NOW);
    let (_, attempt, _) = call(&pump(&mut sends, true));
    assert!(sends.gone(&op, attempt, "app isn't on Ada's MacBook Pro any more"));
    assert_eq!(sends.get(&op).unwrap().state, State::Unconfirmed);
    // The project comes back, much later: refused, and nothing goes.
    let late = NOW + HOLD_MS;
    assert!(sends.check(&op, Action::Retry, late).is_err());
    assert!(sends.retry(&op, late).is_err());
    assert!(pump(&mut sends, true).is_empty(), "no call reaches the link");
    assert_eq!(sends.get(&op).unwrap().state, State::Unconfirmed);
    assert!(sends.add(S, &id, "again".into(), 0, false, late).is_err());
}

/// A retry of one that may have run, stopped on this side (offline past its
/// limit, a failed upload, or cancelled before it went), stays unconfirmed:
/// its draft refuses a second first message.
#[test]
fn local_failures_of_a_retry_keep_it_unconfirmed() {
    // Offline past the limit.
    let mut sends = Sends::default();
    let (op, id) = unconfirmed_new_thread(&mut sends, 0);
    sends.retry(&op, NOW + 1_000).unwrap();
    assert!(sends.pump(|_| false, |_, _| Offer::Wait).is_empty());
    assert!(sends.expire(NOW + HOLD_MS));
    assert_eq!(sends.get(&op).unwrap().state, State::Unconfirmed);
    assert!(sends.add(S, &id, "again".into(), 0, false, NOW).is_err());

    // Its images going up again fail.
    let mut sends = Sends::default();
    let (op, id) = unconfirmed_new_thread(&mut sends, 1);
    sends.retry(&op, NOW + 1_000).unwrap();
    let up = uploads(&pump(&mut sends, true));
    let (_, attempt, _) = up[0];
    let refused = Error::Host { reason: "too big".into() };
    assert!(sends.uploaded(&op, attempt, 0, Err(refused)).is_empty());
    assert_eq!(sends.get(&op).unwrap().state, State::Unconfirmed);
    assert!(sends.add(S, &id, "again".into(), 0, false, NOW).is_err());

    // Cancelled while waiting, and while held by the link.
    let mut sends = Sends::default();
    let (op, id) = unconfirmed_new_thread(&mut sends, 0);
    sends.retry(&op, NOW + 1_000).unwrap();
    assert!(matches!(sends.cancel(&op), Ok(None)));
    assert_eq!(sends.get(&op).unwrap().state, State::Unconfirmed);
    sends.retry(&op, NOW + 1_000).unwrap();
    let (_, attempt, _) = call(&pump(&mut sends, true));
    assert!(matches!(sends.cancel(&op), Ok(Some(Do::Cancel { .. }))));
    assert!(sends.answered(&op, attempt, Err(Error::Cancelled)).is_none());
    assert_eq!(sends.get(&op).unwrap().state, State::Unconfirmed);
    assert!(sends.add(S, &id, "again".into(), 0, false, NOW).is_err());
}

/// The computer's own rejection settles an op the link said it sent: a
/// retry, however late, goes with a fresh op. One left unconfirmed still
/// refuses past its deadline.
#[test]
fn a_host_rejection_settles_a_sent_op_for_a_late_retry() {
    let mut sends = Sends::default();
    let op = sends.add(S, "t1", "hi".into(), 0, false, NOW).unwrap();
    let (_, attempt, _) = call(&pump(&mut sends, true));
    sends.held(S, &[HeldOp { op: op.clone(), sent: true }]);
    let rejected = Error::Host { reason: "That thread is gone.".into() };
    assert!(sends.answered(&op, attempt, Err(rejected)).is_none());
    assert_eq!(sends.get(&op).unwrap().state, State::Failed);
    let late = NOW + HOLD_MS + 1;
    sends.check(&op, Action::Retry, late).unwrap();
    sends.retry(&op, late).unwrap();
    let (fresh, _, _) = call(&pump(&mut sends, true));
    assert_ne!(fresh, op, "a fresh op");

    let mut sends = Sends::default();
    let (op, _) = unconfirmed_new_thread(&mut sends, 0);
    assert!(sends.retry(&op, late).is_err());
}

/// A draft holds the picked row as a pair: another provider's row clears
/// the account, an account-only change keeps the effort, and the first
/// message carries the final pair. Once it's on its way, nothing changes.
#[test]
fn a_draft_keeps_its_model_and_account_as_a_pair_until_it_goes() {
    let mut sends = Sends::default();
    let draft = sends.new_draft(S, "/srv/project");
    let inner = draft.strip_prefix(&format!("remote:{S}:")).unwrap().to_owned();
    let opus = "hal.claude:claude-opus-5-5";
    let d = sends.editable_draft(&draft).unwrap();
    // The default model, on Work, at high.
    d.effort = Some("high".into());
    d.pick(opus.into(), Some("work".into()), Some(opus));
    assert_eq!((d.account.as_deref(), d.effort.as_deref()), (Some("work"), Some("high")));
    // Only the account changes: the effort stays.
    d.pick(opus.into(), Some("home".into()), Some(opus));
    assert_eq!((d.account.as_deref(), d.effort.as_deref()), (Some("home"), Some("high")));
    // Codex: no account, and its own efforts.
    d.pick("hal.codex:gpt-6".into(), None, Some(opus));
    assert_eq!((d.account.as_deref(), d.effort.as_deref()), (None, None));
    // Back to Opus on Home: that's what the first message starts with.
    d.pick(opus.into(), Some("home".into()), Some("hal.codex:gpt-6"));
    let op = sends.add(S, &inner, "start".into(), 0, false, NOW).unwrap();
    // On its way (waiting, then handed out): locked.
    assert!(sends.editable_draft(&draft).is_none());
    let (_, attempt, request) = call(&pump(&mut sends, true));
    assert!(sends.editable_draft(&draft).is_none());
    let Request::NewThread(new) = request else { panic!("not a new thread") };
    assert_eq!((new.model.as_deref(), new.account.as_deref()), (Some(opus), Some("home")));
    // Refused: it can change again before a retry.
    let refused = Error::Host { reason: "No such project".into() };
    assert!(sends.answered(&op, attempt, Err(refused)).is_none());
    assert!(sends.editable_draft(&draft).is_some());
    // Started: locked for good (set them on the thread).
    sends.retry(&op, NOW).unwrap();
    let (op, attempt, _) = call(&pump(&mut sends, true));
    sends.answered(&op, attempt, Ok(Response::ThreadStarted { thread: "t9".into() }));
    assert!(sends.editable_draft(&draft).is_none());
}

/// The composer's Orchestrate on a draft: the role and the worktree choice
/// go with the first message and stay with it through a retry, after a
/// lost answer (the same op) and after a refusal (a new one).
#[test]
fn a_drafts_role_and_worktree_stay_with_its_first_message() {
    let mut sends = Sends::default();
    let draft = sends.new_draft(S, "/srv/project");
    let inner = draft.strip_prefix(&format!("remote:{S}:")).unwrap().to_owned();
    sends.draft_mut(&draft).unwrap().new_worktree = true;
    let role = Some("coordinator".to_owned());
    let op = sends.add_as(S, &inner, "plan".into(), 0, false, role, NOW).unwrap();
    let asked = |request: &Request| match request {
        Request::NewThread(n) => (n.role.clone(), n.new_worktree, n.op.clone()),
        _ => panic!("not a new thread"),
    };
    let (_, attempt, request) = call(&pump(&mut sends, true));
    assert_eq!(asked(&request), (Some("coordinator".into()), true, Some(op.clone())));
    // The link dropped before the answer: unconfirmed, then the same op.
    sends.answered(&op, attempt, Err(Error::Unconfirmed));
    assert_eq!(sends.get(&op).unwrap().state, State::Unconfirmed);
    sends.retry(&op, NOW).unwrap();
    let (_, attempt, request) = call(&pump(&mut sends, true));
    assert_eq!(asked(&request), (Some("coordinator".into()), true, Some(op.clone())));
    // Reconnected to an older build: refused on this side. It may have run
    // there before, so it stays unconfirmed, and goes again with its op.
    let older = Error::NotGranted { reason: "Update the app on that computer".into() };
    sends.answered(&op, attempt, Err(older));
    assert_eq!(sends.get(&op).unwrap().state, State::Unconfirmed);
    sends.retry(&op, NOW).unwrap();
    let (_, attempt, request) = call(&pump(&mut sends, true));
    assert_eq!(asked(&request), (Some("coordinator".into()), true, Some(op.clone())));
    // Refused there (the plugin off): a retry is a new op, still the same ask.
    let refused = Error::Host { reason: "Roles need the Orchestrator plugin".into() };
    sends.answered(&op, attempt, Err(refused));
    assert_eq!(sends.get(&op).unwrap().state, State::Failed);
    sends.retry(&op, NOW).unwrap();
    let (again, _, request) = call(&pump(&mut sends, true));
    assert_ne!(again, op);
    assert_eq!(asked(&request), (Some("coordinator".into()), true, Some(again)));
    // Without one, none goes.
    let other = sends.new_draft(S, "/srv/project");
    let other = other.strip_prefix(&format!("remote:{S}:")).unwrap().to_owned();
    sends.add(S, &other, "hi".into(), 0, false, NOW).unwrap();
    let (_, _, request) = call(&pump(&mut sends, true));
    assert_eq!(asked(&request).0, None);
}

/// The composer's "New worktree" on a draft goes with its first message.
#[test]
fn a_draft_in_a_new_worktree_asks_for_one() {
    let mut sends = Sends::default();
    let draft = sends.new_draft(S, "/srv/project");
    let inner = draft.strip_prefix(&format!("remote:{S}:")).unwrap().to_owned();
    sends.draft_mut(&draft).unwrap().new_worktree = true;
    let op = sends.add(S, &inner, "start".into(), 0, false, NOW).unwrap();
    let (_, attempt, request) = call(&pump(&mut sends, true));
    assert!(matches!(request, Request::NewThread(n) if n.new_worktree && n.cwd == "/srv/project"));
    // It failed and was dismissed; sent again on the main checkout (the
    // composer chose nothing this time), no worktree.
    let refused = Error::Host { reason: "not a git repository".into() };
    sends.answered(&op, attempt, Err(refused));
    sends.dismiss(&op).unwrap();
    sends.add(S, &inner, "start".into(), 0, false, NOW).unwrap();
    let (_, _, request) = call(&pump(&mut sends, true));
    assert!(matches!(request, Request::NewThread(n) if !n.new_worktree));
}

/// A draft in the computer's "No project" group asks for a chat with no
/// project: no folder and no worktree, whatever the draft said (#576).
#[test]
fn a_draft_with_no_project_asks_for_a_projectless_chat() {
    let mut sends = Sends::default();
    let draft = sends.new_draft(S, proto::PROJECTLESS_KEY);
    let inner = draft.strip_prefix(&format!("remote:{S}:")).unwrap().to_owned();
    sends.draft_mut(&draft).unwrap().new_worktree = true;
    sends.add(S, &inner, "hello".into(), 0, false, NOW).unwrap();
    let (_, _, request) = call(&pump(&mut sends, true));
    let Request::NewThread(new) = request else { panic!("not a new thread") };
    assert!(new.projectless && new.cwd.is_empty(), "{new:?}");
    assert!(!new.new_worktree && new.worktree.is_none());
    // A folder's draft is never projectless.
    let draft = sends.new_draft(S, "/srv/project");
    let inner = draft.strip_prefix(&format!("remote:{S}:")).unwrap().to_owned();
    sends.add(S, &inner, "hi".into(), 0, false, NOW).unwrap();
    let (_, _, request) = call(&pump(&mut sends, true));
    assert!(matches!(request, Request::NewThread(n) if !n.projectless && n.cwd == "/srv/project"));
}

// ---- Drafts kept over a restart (#577) ----

/// A draft set up as the user left it: another project, a model on an
/// account, an effort, a mode and a new worktree.
fn set_up_draft(sends: &mut Sends) -> (String, String) {
    let draft = sends.new_draft(S, "/srv/first");
    let inner = draft.strip_prefix(&format!("remote:{S}:")).unwrap().to_owned();
    let d = sends.draft_mut(&draft).unwrap();
    d.project = APP.into();
    d.model = Some("hal.claude:opus".into());
    d.account = Some("work".into());
    d.effort = Some("high".into());
    d.mode = Some(proto::PermissionMode::Plan);
    d.new_worktree = true;
    (draft, inner)
}

/// Saved as Settings writes it, and read back into a new app's sends.
fn restarted(sends: &Sends) -> Sends {
    let json = serde_json::to_string(&sends.saved_drafts()).unwrap();
    let saved: Vec<SavedDraft> = serde_json::from_str(&json).unwrap();
    let mut after = Sends::default();
    after.restore_drafts(saved, |server| server == S);
    after
}

#[test]
fn a_draft_comes_back_after_a_restart_with_where_and_how_it_starts() {
    let mut sends = Sends::default();
    let (draft, _) = set_up_draft(&mut sends);
    // One that started its thread isn't kept: its pane moved to the thread.
    let started = sends.new_draft(S, APP);
    let inner = started.strip_prefix(&format!("remote:{S}:")).unwrap().to_owned();
    let op = sends.add(S, &inner, "go".into(), 0, false, NOW).unwrap();
    let (_, attempt, _) = call(&pump(&mut sends, true));
    sends.answered(&op, attempt, Ok(Response::ThreadStarted { thread: "t9".into() }));

    let after = restarted(&sends);
    assert!(after.draft(&started).is_none());
    let d = after.draft(&draft).unwrap();
    assert_eq!((d.server.as_str(), d.project.as_str()), (S, APP));
    assert_eq!(d.model.as_deref(), Some("hal.claude:opus"));
    assert_eq!(d.account.as_deref(), Some("work"));
    assert_eq!(d.effort.as_deref(), Some("high"));
    assert_eq!(d.mode, Some(proto::PermissionMode::Plan));
    assert!(d.new_worktree && d.thread.is_none());
    assert_eq!(after.draft_folders(S), vec![APP.to_owned()]);
}

#[test]
fn a_restored_draft_starts_its_thread_once_in_its_project() {
    let mut sends = Sends::default();
    let (draft, inner) = set_up_draft(&mut sends);
    let mut after = restarted(&sends);
    let op = after.add(S, &inner, "start".into(), 0, false, NOW).unwrap();
    // Its first message is on its way: no second one, no second thread.
    assert!(after.add(S, &inner, "again".into(), 0, false, NOW).is_err());
    let (called, attempt, request) = call(&pump(&mut after, true));
    assert_eq!(called, op);
    let Request::NewThread(new) = request else { panic!("not a new thread") };
    assert_eq!(new.cwd, APP);
    assert!(new.new_worktree);
    assert_eq!(new.model.as_deref(), Some("hal.claude:opus"));
    assert_eq!(new.account.as_deref(), Some("work"));
    assert_eq!(new.effort.as_deref(), Some("high"));
    assert_eq!(new.mode, Some(proto::PermissionMode::Plan));
    assert!(pump(&mut after, true).is_empty());
    let bound = after.answered(&op, attempt, Ok(Response::ThreadStarted { thread: "t9".into() }));
    assert_eq!(bound, Some(Bound { draft, thread: qualify(S, "t9") }));
    // Started: nothing of it is kept any more.
    assert!(after.saved_drafts().is_empty());
}

#[test]
fn a_restored_draft_whose_project_is_gone_stops_unsent_and_stays() {
    let mut sends = Sends::default();
    let (draft, inner) = set_up_draft(&mut sends);
    let mut after = restarted(&sends);
    let op = after.add(S, &inner, "start".into(), 0, false, NOW).unwrap();
    assert!(after.pump(|_| true, gone).is_empty());
    let send = after.get(&op).unwrap();
    assert_eq!(send.state, State::Failed);
    assert!(send.error.as_deref().unwrap().contains("isn't on Ada's MacBook Pro any more"));
    assert_eq!(send.text, "start");
    assert_eq!(after.draft(&draft).unwrap().project, APP);
}

#[test]
fn a_forgotten_computers_drafts_and_bad_ids_dont_come_back() {
    let mut sends = Sends::default();
    let (draft, _) = set_up_draft(&mut sends);
    let mut saved = sends.saved_drafts();
    let other = SavedDraft { id: qualify("fedcba9876543210", "new-1"), ..saved[0].clone() };
    let not_a_draft = SavedDraft { id: qualify(S, "t1"), ..saved[0].clone() };
    let elsewhere = SavedDraft {
        id: qualify("fedcba9876543210", "new-2"),
        server: S.into(),
        ..saved[0].clone()
    };
    saved.extend([other.clone(), not_a_draft.clone(), elsewhere.clone()]);
    let mut after = Sends::default();
    after.restore_drafts(saved.clone(), |server| server == S);
    assert!(after.draft(&draft).is_some());
    assert!(after.draft(&not_a_draft.id).is_none());
    assert!(after.draft(&elsewhere.id).is_none());
    assert!(after.draft(&other.id).is_none());
    // Forgotten: none of its drafts at all.
    let mut forgotten = Sends::default();
    forgotten.restore_drafts(saved, |_| false);
    assert!(forgotten.saved_drafts().is_empty());
}

#[test]
fn settings_from_before_drafts_were_kept_still_load() {
    let old: crate::settings::Settings =
        serde_json::from_str(r#"{"remote_pins":{"remote:s:/p":["remote:s:t1"]}}"#).unwrap();
    assert!(old.remote_drafts.is_empty());
    // The fewest fields a saved draft has.
    let json = format!(r#"[{{"id":"remote:{S}:new-1","server":"{S}","project":"/srv/app"}}]"#);
    let saved: Vec<SavedDraft> = serde_json::from_str(&json).unwrap();
    let mut sends = Sends::default();
    sends.restore_drafts(saved, |_| true);
    let d = sends.draft(&qualify(S, "new-1")).unwrap();
    assert!(d.model.is_none() && d.mode.is_none() && !d.new_worktree);
    // An entry this build can't read goes; the rest stays.
    let mixed = format!(
        r#"{{"remote_pins":{{"remote:s:/p":["remote:s:t1"]}},"remote_drafts":[
            {{"id":"remote:{S}:new-1","server":"{S}","project":7}},
            {{"id":"remote:{S}:new-2","server":"{S}","project":"/srv/app"}},
            "not a draft"]}}"#
    );
    let read: crate::settings::Settings = serde_json::from_str(&mixed).unwrap();
    let ids: Vec<&str> = read.remote_drafts.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids, [qualify(S, "new-2")]);
    assert_eq!(read.remote_pins.len(), 1);
    // Not a list at all: no drafts, and the rest of the file still reads.
    let wrong = r#"{"remote_drafts":{"x":1},"remote_pins":{"remote:s:/p":["remote:s:t1"]}}"#;
    let read: crate::settings::Settings = serde_json::from_str(wrong).unwrap();
    assert!(read.remote_drafts.is_empty());
    assert_eq!(read.remote_pins.len(), 1);
}

#[test]
fn only_the_newest_drafts_are_saved() {
    let mut sends = Sends::default();
    let made: Vec<String> = (0..20).map(|_| sends.new_draft(S, APP)).collect();
    let saved: Vec<String> = sends.saved_drafts().into_iter().map(|d| d.id).collect();
    assert_eq!(saved, made[4..]);
}
