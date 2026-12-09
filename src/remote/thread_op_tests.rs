//! [`proto::Request::ThreadOp`] end to end through `answer` (#570): each
//! runs the code this computer's own sidebar runs, a fork sent twice forks
//! once, and a connection that didn't ask for it is refused.

use hal_remote_proto::{Request, Response, ThreadOp};

use super::archive::tests::Setup;
use crate::thread::ItemKind;

fn op(thread: &str, op: ThreadOp) -> Request {
    Request::ThreadOp { thread: thread.into(), op }
}

fn user(text: &str) -> ItemKind {
    ItemKind::User {
        text: text.into(),
        attachments: Vec::new(),
        sender: None,
        meta: Default::default(),
    }
}

#[test]
fn rename_and_background_run_here() {
    let s = Setup::new();
    let (id, thread) = s.thread(1);
    let renamed = s.ask(1, op(&id, ThreadOp::Rename { title: " Plans ".into() }));
    assert_eq!(renamed, Ok(Response::Done));
    let moved = s.ask(1, op(&id, ThreadOp::Background { on: true }));
    assert_eq!(moved, Ok(Response::Done));
    s.app.update(|cx| {
        let t = thread.read(cx);
        assert_eq!(t.title.as_deref(), Some("Plans"));
        assert!(t.background());
    });
    // No title: nothing changes, as here.
    assert_eq!(s.ask(1, op(&id, ThreadOp::Rename { title: "  ".into() })), Ok(Response::Done));
    s.app.update(|cx| assert_eq!(thread.read(cx).title.as_deref(), Some("Plans")));
}

#[test]
fn a_connection_without_the_feature_is_refused() {
    let s = Setup::new();
    let (id, thread) = s.thread(1);
    let refused = s.ask(2, op(&id, ThreadOp::Rename { title: "No".into() }));
    assert!(refused.is_err());
    s.app.update(|cx| assert_ne!(thread.read(cx).title.as_deref(), Some("No")));
}

#[test]
fn a_thread_thats_gone_says_so() {
    let s = Setup::new();
    let gone = s.ask(1, op("no-such-thread", ThreadOp::Background { on: true }));
    assert!(gone.unwrap_err().contains("no such thread"));
    let (id, _) = s.thread(1);
    // A task that ended already: nothing to stop, as on this computer.
    let task = s.ask(1, op(&id, ThreadOp::StopTask { task: "nope".into() }));
    assert_eq!(task, Ok(Response::Done));
    assert!(s.ask(1, op(&id, ThreadOp::Unknown)).is_err());
}

#[test]
fn a_fork_from_a_message_gets_the_id_asked_for_once() {
    let s = Setup::new();
    let (id, thread) = s.thread(0);
    let item = s.app.update(|cx| {
        thread.update(cx, |t, _| {
            let ix = t.push_for_test(user("first"));
            t.push_for_test(user("second"));
            t.item_ids().unwrap().nth(ix).unwrap()
        })
    });
    let fork = uuid::Uuid::new_v4().to_string();
    let ask = || op(&id, ThreadOp::Fork { at: Some(item), id: Some(fork.clone()) });
    let first = s.ask(1, ask());
    assert_eq!(first, Ok(Response::ThreadStarted { thread: fork.clone() }));
    // Its answer was lost, and it's sent again: the same fork, not a second.
    let count = |s: &Setup| s.app.update(|cx| s.state.read(cx).all_threads().count());
    let before = count(&s);
    assert_eq!(s.ask(1, ask()), Ok(Response::ThreadStarted { thread: fork.clone() }));
    assert_eq!(count(&s), before);
    // The window here stays on what it showed.
    s.app.update(|cx| {
        assert_ne!(s.state.read(cx).active_local_id(cx).as_deref(), Some(fork.as_str()));
    });
    // An id that isn't a UUID would name a file: refused.
    let bad = op(&id, ThreadOp::Fork { at: Some(item), id: Some("../x".into()) });
    assert!(s.ask(1, bad).is_err());
}

#[test]
fn items_say_where_a_fork_can_start() {
    let s = Setup::new();
    let (_, thread) = s.thread(1);
    s.app.update(|cx| {
        thread.update(cx, |t, _| {
            t.push_for_test(user("hi"));
        });
        let t = thread.read(cx);
        let history = t.history().unwrap();
        let metas: Vec<bool> = history
            .iter()
            .enumerate()
            .map(|(ix, item)| {
                let (_, meta) = super::convert::item_with_meta(
                    item,
                    ix,
                    1,
                    std::path::Path::new("/"),
                    &mut Default::default(),
                );
                meta.forkable
            })
            .collect();
        // The notice can't start one; the message can.
        assert_eq!(metas, vec![false, true]);
    });
}
