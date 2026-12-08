//! A thread whose folder is gone, on a paired phone (#521), end to end
//! through `answer`: the notice carries what it offers, and each choice is a
//! [`Request::MoveThreadToFolder`], failures included.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

use futures::channel::mpsc;
use gpui::{AppContext as _, Entity, TestAppContext};
use hal_remote_proto::{self as proto, Mode, Request, Response};

use super::test_resources::TestPairing;
use super::{Conn, Remote, devices, rich, server};
use crate::app_state::{self, AppState};
use crate::folder_gone::testing;
use crate::thread::{ItemKind, Thread};

const PROVIDER: &str = "test.remote-folder-gone";

/// A thread working in worktree `fix` of a repository, which was removed:
/// its notice waits for a choice. One phone connection (1).
struct Setup {
    app: TestAppContext,
    thread: Entity<Thread>,
    id: String,
    main: PathBuf,
    gone: PathBuf,
    out: Receiver<server::Out>,
    _dir: testing::Temp,
    _pairing: TestPairing,
}

impl Setup {
    /// `fix`'s branch is out in another worktree when `branch_taken`, so
    /// git can't make it again.
    fn new(branch_taken: bool) -> Self {
        let (dir, main) = testing::repo();
        let gone = testing::removed_worktree(&main, "fix");
        if branch_taken {
            crate::git::prune_worktrees(&main);
            let other = dir.0.join("other");
            testing::git(&main, &["worktree", "add", other.to_str().unwrap(), "fix"]);
        }
        crate::agent::plugins::provide(PROVIDER, r#"{"name": "T", "available": true}"#).unwrap();
        crate::agent::plugins::load_for_test(PROVIDER);
        let app = TestAppContext::single();
        app.executor().allow_parking();
        let pairing = TestPairing(
            super::SHARED
                .devices
                .peek()
                .get_or_insert_with(Default::default)
                .add("Ada's Phone", 0, devices::Kind::Phone)
                .id,
        );
        let (outbox, out, _) = server::Outbox::detached();
        let thread = app.update(|cx| {
            let state = cx.new(|cx| AppState::new(None, crate::store::Index::default(), cx));
            cx.set_global(app_state::AppStateHandle(state.clone()));
            let thread = state.update(cx, |s, cx| {
                s.start_thread_with(main.clone(), None, app_state::NewThread::default(), cx)
            });
            thread.update(cx, |t, cx| {
                t.push_for_test(ItemKind::Notice {
                    text: "Started".into(),
                    error: false,
                    divider: false,
                });
                t.provider = Some(PROVIDER.into());
                t.check_folder_for_test();
                t.cwd.clone_from(&gone);
                // It finds the folder gone (off the main thread) and waits.
                t.send("Hi".into(), Vec::new(), cx);
            });
            let (tx, _rx) = mpsc::unbounded();
            let mut remote = Remote::new(tx);
            let conn = Conn {
                via: server::Via::Lan,
                device: pairing.0.clone(),
                mode: Mode::Full,
                granted: rich::Granted::default(),
                out: outbox,
                open: std::collections::HashMap::new(),
            };
            remote.conns.insert(1, conn);
            cx.set_global(remote);
            thread
        });
        let id = app.update(|cx| thread.read(cx).id.clone());
        for _ in 0..2000 {
            app.run_until_parked();
            if app.update(|cx| thread.read(cx).waits_for_folder()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        Setup { app, thread, id, main, gone, out, _dir: dir, _pairing: pairing }
    }

    fn ask(&self, request: Request) -> Result<Response, String> {
        let (done, reply) = std::sync::mpsc::channel();
        self.app
            .spawn(move |mut cx| async move {
                let permit = server::Permit::detached();
                let _ = done.send(super::answer(1, request, &permit, &mut cx).await);
            })
            .detach();
        for _ in 0..2000 {
            self.app.run_until_parked();
            if let Ok(reply) = reply.try_recv() {
                return reply;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        panic!("no answer")
    }

    fn move_to(&self, folder: &Path) -> Result<Response, String> {
        let folder = folder.to_str().unwrap().to_owned();
        self.ask(Request::MoveThreadToFolder { thread: self.id.clone(), folder })
    }

    /// The thread's notices as the phone gets them on opening it: (text,
    /// offer).
    fn notices(&self) -> Vec<(String, Option<proto::FolderGone>)> {
        let request = Request::OpenThread { thread: self.id.clone(), last: 50 };
        let Ok(Response::Transcript(transcript)) = self.ask(request) else { panic!() };
        transcript
            .items
            .into_iter()
            .filter_map(|item| match item.kind {
                proto::ItemKind::Notice { text, folder_gone, .. } => Some((text, folder_gone)),
                _ => None,
            })
            .collect()
    }

    fn offer(&self) -> proto::FolderGone {
        proto::FolderGone {
            recreate: Some("fix".into()),
            continue_in: Some(self.main.display().to_string()),
        }
    }

    /// (What was sent to the agent, what still waits in the outbox.)
    fn messages(&self) -> (Vec<String>, Vec<String>) {
        self.app.update(|cx| {
            let t = self.thread.read(cx);
            let sent = t
                .history()
                .unwrap()
                .iter()
                .filter_map(|item| match &item.kind {
                    ItemKind::User { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .collect();
            (sent, t.outbox.iter().map(|o| o.text.clone()).collect())
        })
    }

    fn waits(&self) -> bool {
        self.messages() == (Vec::<String>::new(), vec!["Hi".to_owned()])
    }

    /// Wait for git, which runs in the background.
    fn settle(&self) {
        for _ in 0..2000 {
            self.app.run_until_parked();
            if !self.app.update(|cx| self.thread.read(cx).has_pending_dispatch()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        panic!("git never finished")
    }
}

/// Only the notice that waits carries the offer; carrying on in the main
/// checkout from the phone moves the thread there, and the phone gets the
/// notice again without its buttons.
#[test]
fn a_phone_carries_on_in_the_main_checkout() {
    let s = Setup::new(false);
    let notices = s.notices();
    assert_eq!(notices.len(), 2);
    assert_eq!(notices[0].1, None, "a plain notice offers nothing");
    assert_eq!(notices[1].1, Some(s.offer()));
    assert!(s.waits());
    s.out.try_iter().for_each(drop);

    assert_eq!(s.move_to(&s.main), Ok(Response::Done));
    s.app.update(|cx| {
        let t = s.thread.read(cx);
        assert_eq!(t.cwd, s.main);
        assert!(!t.waits_for_folder());
        // Stands in for `AppState::take_changes`, which marks it for a flush.
        cx.global_mut::<Remote>().dirty.items.insert(s.id.clone());
        super::flush(cx);
    });
    let resent: Vec<serde_json::Value> = s
        .out
        .try_iter()
        .filter_map(|out| match out {
            server::Out::Message(text, _) => serde_json::from_str(&text).ok(),
            _ => None,
        })
        .filter(|event: &serde_json::Value| event["event"] == "items")
        .flat_map(|event| event["items"].as_array().cloned().unwrap_or_default())
        .collect();
    assert!(
        resent.iter().any(|item| item["kind"] == "notice" && item.get("folder_gone").is_none()),
        "the notice comes again, offering nothing: {resent:?}"
    );
    assert!(s.notices().iter().all(|(_, offer)| offer.is_none()));
    // What waited goes, once the main checkout is found.
    s.settle();
    assert_eq!(s.messages(), (vec!["Hi".to_owned()], Vec::new()));
}

/// "Recreate worktree" from the phone: a move to the thread's own folder
/// makes the worktree again.
#[test]
fn a_phone_makes_the_worktree_again() {
    let s = Setup::new(false);
    assert_eq!(s.move_to(&s.gone), Ok(Response::Done));
    s.settle();
    assert!(s.gone.is_dir());
    s.app.update(|cx| {
        let t = s.thread.read(cx);
        assert_eq!(t.cwd, s.gone);
        assert!(!t.waits_for_folder());
    });
    assert!(s.notices().iter().all(|(_, offer)| offer.is_none()));
}

/// Git can't make it again: the request still answers `Done` (git runs
/// after), and the phone gets a new notice saying why, with the same
/// choices; the old one offers nothing.
#[test]
fn a_failed_recreate_offers_the_choices_again_on_the_phone() {
    let s = Setup::new(true);
    assert_eq!(s.move_to(&s.gone), Ok(Response::Done));
    s.settle();
    assert!(!s.gone.is_dir());
    let notices = s.notices();
    let [.., (_, old), (text, new)] = notices.as_slice() else { panic!("{notices:?}") };
    assert_eq!(*old, None);
    assert!(text.starts_with("Couldn't make the worktree again"), "{text}");
    assert_eq!(*new, Some(s.offer()));
    assert!(s.app.update(|cx| s.thread.read(cx).waits_for_folder()));
    assert!(s.waits(), "the message still waits");
}

/// A move the Mac refuses answers with why, and leaves the offer as it
/// was, so the phone can still pick.
#[test]
fn a_refused_move_says_why_and_keeps_the_offer() {
    let s = Setup::new(false);
    let refused = s.move_to(&crate::scratch::root()).unwrap_err();
    assert!(refused.contains("can't be a project"), "{refused}");
    let relative = s
        .ask(Request::MoveThreadToFolder { thread: s.id.clone(), folder: "app".into() })
        .unwrap_err();
    assert!(relative.contains("full path"), "{relative}");
    let unknown = s
        .ask(Request::MoveThreadToFolder {
            thread: "no-such-thread".into(),
            folder: s.main.display().to_string(),
        })
        .unwrap_err();
    assert!(!unknown.is_empty());
    assert!(s.app.update(|cx| s.thread.read(cx).waits_for_folder()));
    assert!(s.waits(), "the message still waits");
    assert_eq!(s.notices().last().unwrap().1, Some(s.offer()));
    // The Mac moved it already (its own button, or another phone's).
    assert_eq!(s.move_to(&s.main), Ok(Response::Done));
    let again = s.move_to(&s.main).unwrap_err();
    assert!(again.starts_with("It's in ") && again.ends_with("already."), "{again}");
}
