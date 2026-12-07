//! The archive's requests end to end through `answer`, on a test app with
//! paired devices: generations, the busy check, read-only previews and who
//! hears of changes.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;

use futures::channel::mpsc;
use gpui::{AppContext as _, Entity, TestAppContext};
use hal_remote_proto::{self as proto, Mode, Request, Response};

use super::super::test_resources::{TempProject, TestPairing};
use super::super::{Conn, Remote, devices, flush, rich, server};
use crate::app_state::{self, AppState};
use crate::thread::{ItemKind, PermissionState, Thread, ToolCall, ToolOutput};

/// Connection 1 and 3 asked for the archive, 2 didn't; all on paired devices.
struct Setup {
    app: TestAppContext,
    state: Entity<AppState>,
    project: TempProject,
    out: HashMap<u64, Receiver<server::Out>>,
    _pairing: TestPairing,
}

impl Setup {
    fn new() -> Self {
        let app = TestAppContext::single();
        app.executor().allow_parking();
        let project = TempProject::new();
        let device = TestPairing(
            super::super::SHARED
                .devices
                .peek()
                .get_or_insert_with(Default::default)
                .add("Ada's Phone", 0, devices::Kind::Phone)
                .id,
        );
        let mut out = HashMap::new();
        let state = app.update(|cx| {
            let state = cx.new(|cx| AppState::new(None, crate::store::Index::default(), cx));
            cx.set_global(app_state::AppStateHandle(state.clone()));
            let (tx, _rx) = mpsc::unbounded();
            let mut remote = Remote::new(tx);
            for (conn, features) in [
                (1, vec![proto::Feature::ThreadArchive]),
                (2, vec![]),
                (3, vec![proto::Feature::ThreadArchive]),
            ] {
                let (outbox, rx, _) = server::Outbox::detached();
                out.insert(conn, rx);
                remote.conns.insert(
                    conn,
                    Conn {
                        via: server::Via::Lan,
                        device: device.0.clone(),
                        mode: Mode::Full,
                        granted: rich::Granted::of(&features),
                        out: outbox,
                        open: HashMap::new(),
                    },
                );
            }
            cx.set_global(remote);
            state
        });
        Setup { app, state, project, out, _pairing: device }
    }

    /// A thread in the project with `notes` notices (none: untouched).
    fn thread(&self, notes: usize) -> (String, Entity<Thread>) {
        let dir = self.project.0.clone();
        self.app.update(|cx| {
            let thread = self.state.update(cx, |s, cx| {
                s.start_thread_with(dir, None, app_state::NewThread::default(), cx)
            });
            thread.update(cx, |t, cx| {
                for n in 0..notes {
                    t.push_for_test(ItemKind::Notice { text: format!("note {n}"), error: false });
                }
                cx.notify();
            });
            (thread.read(cx).id.clone(), thread)
        })
    }

    fn ask(&self, conn: u64, request: Request) -> Result<Response, String> {
        let (done, reply) = std::sync::mpsc::channel();
        self.app
            .spawn(move |mut cx| async move {
                let permit = server::Permit::detached();
                let _ = done.send(super::super::answer(conn, request, &permit, &mut cx).await);
            })
            .detach();
        // Reads finish on threads of their own: wait for them.
        for _ in 0..500 {
            self.app.run_until_parked();
            if let Ok(reply) = reply.try_recv() {
                return reply;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        panic!("no answer")
    }

    fn archive(&self, thread: &str, force: bool) -> Result<(bool, Option<u64>), String> {
        match self.ask(1, Request::ArchiveThread { thread: thread.into(), force })? {
            Response::ArchiveResult { archived, archive_gen } => Ok((archived, archive_gen)),
            other => panic!("{other:?}"),
        }
    }

    fn list(
        &self,
        project: Option<String>,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> (Vec<proto::ThreadSummary>, bool) {
        let request = Request::Archived { query: None, project, limit, offset };
        match self.ask(1, request).unwrap() {
            Response::Archived { threads, has_more } => (threads, has_more),
            other => panic!("{other:?}"),
        }
    }

    fn transcript(&self, conn: u64, request: Request) -> Result<proto::Transcript, String> {
        self.ask(conn, request).map(|r| match r {
            Response::Transcript(t) => t,
            other => panic!("{other:?}"),
        })
    }

    fn is_live(&self, id: &str) -> bool {
        self.app.update(|cx| self.state.read(cx).thread(id, cx).is_some())
    }

    /// The events connection `conn` was sent since last asked, by name.
    fn events(&self, conn: u64) -> Vec<String> {
        self.out[&conn]
            .try_iter()
            .filter_map(|out| match out {
                server::Out::Message(text, _) => {
                    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
                    Some(value.get("event")?.as_str()?.to_owned())
                }
                _ => None,
            })
            .collect()
    }

    fn flush(&self) {
        self.app.update(|cx| {
            cx.global_mut::<Remote>().dirty.list = true;
            flush(cx);
        });
    }
}

#[test]
fn archiving_and_restoring_leave_the_window_on_its_thread() {
    let s = Setup::new();
    let (shown, _) = s.thread(1);
    let (id, _) = s.thread(2);
    s.app.update(|cx| s.state.update(cx, |st, cx| st.select_thread(&shown, cx)));
    s.flush();
    for conn in [1, 2, 3] {
        s.events(conn);
    }

    let (archived, generation) = s.archive(&id, false).unwrap();
    assert!(archived);
    let generation = generation.unwrap();
    assert!(!s.is_live(&id));
    s.flush();
    let told = s.events(1);
    assert!(told.contains(&"thread_removed".to_owned()), "{told:?}");
    assert_eq!(told.iter().filter(|e| *e == "archived_changed").count(), 1);
    assert_eq!(s.events(3).iter().filter(|e| *e == "archived_changed").count(), 1, "both clients");
    assert!(!s.events(2).contains(&"archived_changed".to_owned()), "only those that asked");

    let (threads, has_more) = s.list(None, None, None);
    assert!(!has_more);
    let [listed] = threads.as_slice() else { panic!("{threads:?}") };
    assert_eq!((listed.id.as_str(), listed.archive_gen), (id.as_str(), Some(generation)));
    assert!(listed.archived_at.is_some());

    let restore = Request::UnarchiveThread { thread: id.clone(), archive_gen: generation };
    assert_eq!(s.ask(1, restore), Ok(Response::Done));
    assert!(s.is_live(&id));
    let active = s.app.update(|cx| s.state.read(cx).active_id(cx));
    assert_eq!(active.as_deref(), Some(shown.as_str()), "the window stays where it was");
    s.flush();
    let told = s.events(1);
    assert!(told.contains(&"thread".to_owned()) && told.contains(&"archived_changed".to_owned()));
    assert!(s.list(None, None, None).0.is_empty());
}

#[test]
fn an_old_generation_touches_nothing() {
    let s = Setup::new();
    let (id, thread) = s.thread(2);
    let (_, old) = s.archive(&id, false).unwrap();
    let old = old.unwrap();
    s.ask(1, Request::UnarchiveThread { thread: id.clone(), archive_gen: old }).unwrap();
    // Edited, then archived again under the same id.
    let thread_now = s.app.update(|cx| s.state.read(cx).thread(&id, cx).unwrap());
    assert_ne!(thread_now, thread, "restored as a new entity");
    s.app.update(|cx| {
        thread_now.update(cx, |t, cx| {
            t.push_for_test(ItemKind::Notice { text: "later".into(), error: false });
            cx.notify();
        });
    });
    let (_, new) = s.archive(&id, false).unwrap();
    let new = new.unwrap();
    assert_ne!(old, new);

    let first =
        s.transcript(1, Request::OpenArchived { thread: id.clone(), archive_gen: new, last: 10 });
    let first_id = first.unwrap().items[0].id;
    let stale = [
        Request::DeleteArchivedThread { thread: id.clone(), archive_gen: old },
        Request::UnarchiveThread { thread: id.clone(), archive_gen: old },
        Request::OpenArchived { thread: id.clone(), archive_gen: old, last: 10 },
        Request::EarlierArchived {
            thread: id.clone(),
            archive_gen: old,
            before: first_id,
            count: 5,
        },
    ];
    for request in stale {
        assert_eq!(s.ask(1, request.clone()), Err(app_state::ARCHIVE_MOVED.into()), "{request:?}");
    }
    // The newer archiving is untouched, and still reads.
    let (threads, _) = s.list(None, None, None);
    assert_eq!(threads.iter().map(|t| t.archive_gen).collect::<Vec<_>>(), [Some(new)]);
    let read =
        s.transcript(1, Request::OpenArchived { thread: id.clone(), archive_gen: new, last: 10 });
    assert_eq!(read.unwrap().items.len(), 3);
    assert!(!s.is_live(&id));
}

#[test]
fn deleting_never_takes_a_live_thread() {
    let s = Setup::new();
    let (id, _) = s.thread(1);
    for generation in [0, 1, 2] {
        let request = Request::DeleteArchivedThread { thread: id.clone(), archive_gen: generation };
        assert!(s.ask(1, request).is_err());
    }
    assert!(s.is_live(&id));
    let (_, generation) = s.archive(&id, false).unwrap();
    let request =
        Request::DeleteArchivedThread { thread: id.clone(), archive_gen: generation.unwrap() };
    assert_eq!(s.ask(1, request), Ok(Response::Done));
    assert!(s.list(None, None, None).0.is_empty());
    assert!(!s.is_live(&id));
}

fn pending_tool() -> ItemKind {
    let request = crate::agent::PermissionRequest {
        request_id: "r1".into(),
        tool_name: "Bash".into(),
        input: serde_json::json!({"command": "rm -r build"}),
        description: Some("Remove the build".into()),
        tool_use_id: Some("toolu_1".into()),
        suggestions: Vec::new(),
    };
    ItemKind::Tool(Box::new(ToolCall {
        id: "toolu_1".into(),
        name: "Bash".into(),
        partial_input: String::new(),
        input: serde_json::json!({"command": "rm -r build"}),
        output: None,
        permission: Some(PermissionState::Pending(request)),
        subagent: Vec::new(),
        answers: None,
        expanded: false,
    }))
}

#[test]
fn a_thread_waiting_on_the_user_is_archived_only_when_forced() {
    let s = Setup::new();
    let (id, thread) = s.thread(1);
    s.app.update(|cx| {
        thread.update(cx, |t, cx| {
            t.push_for_test(pending_tool());
            cx.notify();
        });
    });
    assert_eq!(s.archive(&id, false), Err(proto::ARCHIVE_BUSY.into()));
    assert!(s.is_live(&id));
    let (archived, generation) = s.archive(&id, true).unwrap();
    assert!(archived && generation.is_some());

    // Its preview shows the prompt settled, nothing to answer.
    let open = Request::OpenArchived { thread: id, archive_gen: generation.unwrap(), last: 10 };
    let items = s.transcript(1, open).unwrap().items;
    let tool = items.iter().find_map(|i| match &i.kind {
        proto::ItemKind::Tool(tool) => Some(tool),
        _ => None,
    });
    assert_eq!(tool.unwrap().permission, Some(proto::Permission::Denied));
}

#[test]
fn an_untouched_thread_is_dropped_with_nothing_to_undo() {
    let s = Setup::new();
    let (_keep, _) = s.thread(1);
    let (id, _) = s.thread(0);
    assert_eq!(s.archive(&id, false), Ok((false, None)));
    assert!(!s.is_live(&id));
    assert!(s.list(None, None, None).0.is_empty());
}

#[test]
fn previews_read_only_in_pages_and_hand_out_their_pictures() {
    let s = Setup::new();
    let (id, thread) = s.thread(5);
    s.app.update(|cx| {
        thread.update(cx, |t, cx| {
            t.push_for_test(ItemKind::Tool(Box::new(ToolCall {
                id: "toolu_2".into(),
                name: "Read".into(),
                partial_input: String::new(),
                input: serde_json::json!({"file_path": "shots/a.png"}),
                output: Some(ToolOutput { content: "ok".into(), is_error: false }),
                permission: None,
                subagent: Vec::new(),
                answers: None,
                expanded: false,
            })));
            cx.notify();
        });
    });
    let generation = s.archive(&id, false).unwrap().1.unwrap();
    let open = Request::OpenArchived { thread: id.clone(), archive_gen: generation, last: 3 };
    let last = s.transcript(1, open).unwrap();
    assert_eq!((last.items.len(), last.earlier), (3, 3));
    let earlier = Request::EarlierArchived {
        thread: id.clone(),
        archive_gen: generation,
        before: last.items[0].id,
        count: 10,
    };
    let earlier = s.transcript(1, earlier).unwrap();
    assert_eq!((earlier.items.len(), earlier.earlier), (3, 0));

    // The picture, by the thread's own folder, is served like a live one's.
    let proto::ItemKind::Tool(tool) = &last.items[2].kind else { panic!() };
    let [image] = tool.images.as_slice() else { panic!("{tool:?}") };
    let path = s.app.update(|cx| cx.global::<Remote>().images.get(image).map(PathBuf::from));
    assert_eq!(path, Some(s.project.0.join("shots/a.png")));

    // Nothing subscribed: a later change to the archive isn't streamed.
    s.app.update(|cx| {
        let remote = cx.global::<Remote>();
        assert!(remote.conns.values().all(|c| c.open.is_empty()));
    });
    // Only for a connection that asked.
    let open = Request::OpenArchived { thread: id, archive_gen: generation, last: 3 };
    assert_eq!(s.ask(2, open), Err(super::NOT_ASKED.into()));
    let request = Request::ArchiveThread { thread: "x".into(), force: false };
    assert_eq!(s.ask(2, request), Err(super::NOT_ASKED.into()));
}

#[test]
fn a_device_unpaired_meanwhile_is_refused() {
    let s = Setup::new();
    let (id, _) = s.thread(1);
    let generation = s.archive(&id, false).unwrap().1.unwrap();
    s.app.update(|cx| {
        cx.global_mut::<Remote>().conns.get_mut(&1).unwrap().device = "someone-else".into();
    });
    let open = Request::OpenArchived { thread: id.clone(), archive_gen: generation, last: 3 };
    assert!(s.ask(1, open).is_err());
    let restore = Request::UnarchiveThread { thread: id.clone(), archive_gen: generation };
    assert!(s.ask(1, restore).is_err());
    assert!(!s.is_live(&id), "nothing restored");
}

#[test]
fn removing_a_project_and_a_quick_undo_each_say_the_archive_changed() {
    let s = Setup::new();
    let (id, _) = s.thread(1);
    s.flush();
    s.events(1);
    // Archived and restored before the flush: still one word of it, and
    // the thread was never gone for the client.
    let generation = s.archive(&id, false).unwrap().1.unwrap();
    s.ask(1, Request::UnarchiveThread { thread: id.clone(), archive_gen: generation }).unwrap();
    s.flush();
    let told = s.events(1);
    assert_eq!(told.iter().filter(|e| *e == "archived_changed").count(), 1, "{told:?}");
    assert!(!told.contains(&"thread_removed".to_owned()), "{told:?}");
    // Nothing more to tell.
    s.flush();
    assert!(!s.events(1).contains(&"archived_changed".to_owned()));

    let path = s.project.0.clone();
    s.app.update(|cx| s.state.update(cx, |st, cx| st.remove_project(&path, cx))).unwrap();
    s.flush();
    assert!(s.events(1).contains(&"archived_changed".to_owned()));
    let (threads, _) = s.list(None, None, None);
    assert_eq!(threads.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), [id.as_str()]);
}

#[test]
fn the_list_pages_and_scopes_to_a_project() {
    let s = Setup::new();
    let other = TempProject::new();
    let mut ids = Vec::new();
    for _ in 0..5 {
        let (id, _) = s.thread(1);
        ids.push(id);
    }
    let elsewhere = s.app.update(|cx| {
        let thread = s.state.update(cx, |st, cx| {
            st.start_thread_with(other.0.clone(), None, app_state::NewThread::default(), cx)
        });
        thread.update(cx, |t, _| {
            t.push_for_test(ItemKind::Notice { text: "x".into(), error: false });
        });
        thread.read(cx).id.clone()
    });
    for id in ids.iter().chain([&elsewhere]) {
        s.archive(id, false).unwrap();
    }
    let here = Some(s.project.0.display().to_string());
    let (page, more) = s.list(here.clone(), Some(2), None);
    assert!(more);
    assert_eq!(page.iter().map(|t| &t.id).collect::<Vec<_>>(), [&ids[4], &ids[3]]);
    let (page, more) = s.list(here, Some(2), Some(4));
    assert!(!more);
    assert_eq!(page.iter().map(|t| &t.id).collect::<Vec<_>>(), [&ids[0]]);
    // An older client's ask: every match, unscoped.
    let (all, more) = s.list(None, None, None);
    assert_eq!((all.len(), more), (6, false));
    let legacy = serde_json::from_str::<Request>(r#"{"request":"archived"}"#).unwrap();
    let Ok(Response::Archived { threads, has_more: false }) = s.ask(1, legacy) else { panic!() };
    assert_eq!(threads.len(), 6);
}

/// A thread action another device asks for is remote-caused all the way to
/// what reaches plugins: the host events it causes reach a "Local unless
/// set" entry (as the plugins' subscriber's do) as Remote, never Local.
#[test]
fn a_remote_thread_action_reaches_local_unless_set_entries_as_remote() {
    use crate::plugins::provenance::{self, Provenance};
    use std::{cell::RefCell, rc::Rc};
    let s = Setup::new();
    let (id, _) = s.thread(1);
    let (local, _) = s.thread(1);
    let seen = Rc::new(RefCell::new(Vec::new()));
    s.app.update(|cx| {
        let seen = seen.clone();
        cx.subscribe(&s.state, move |_, event: &app_state::AppEvent, cx| {
            let seen = seen.clone();
            let event = format!("{event:?}");
            provenance::defer_local(cx, move |_| {
                let _entry = provenance::enter_local_unless_set();
                seen.borrow_mut().push((event, provenance::current()));
            });
        })
        .detach();
    });
    // What making the threads said is the test's own, not the request's.
    s.app.run_until_parked();
    seen.borrow_mut().clear();
    s.events(1);
    let request = Request::ArchiveThread { thread: id.clone(), force: false };
    let permit = server::Permit::detached();
    s.app.update(|cx| {
        super::super::inbound(server::Inbound::Request { conn: 1, id: 7, request, permit }, cx);
    });
    let mut replied = false;
    for _ in 0..500 {
        s.app.run_until_parked();
        replied = s.out[&1].try_iter().any(|out| matches!(out, server::Out::Message(_, Some(_))));
        if replied {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(replied, "no reply");
    assert!(!s.is_live(&id));
    let remote = std::mem::take(&mut *seen.borrow_mut());
    assert!(
        remote.iter().any(|(event, _)| event.starts_with("ThreadDeleted")),
        "the archive told the app state's subscribers: {remote:?}"
    );
    assert!(remote.iter().all(|(_, p)| *p == Provenance::Remote), "{remote:?}");
    assert!(!provenance::is_set(), "nothing left set");

    // The same action from this computer's window stays its own.
    s.app.update(|cx| {
        s.state.update(cx, |st, cx| st.select_thread(&local, cx));
    });
    s.app.run_until_parked();
    let own = std::mem::take(&mut *seen.borrow_mut());
    assert!(!own.is_empty() && own.iter().all(|(_, p)| *p == Provenance::Local), "{own:?}");
}
