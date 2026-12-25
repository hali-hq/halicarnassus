//! Conversations with no project on paired devices
//! ([`proto::Feature::Projectless`]), end to end through `answer`: starting
//! one, what a connection that asked sees and one that didn't (an older
//! phone) doesn't, and the "No project" key never standing for a folder.

use std::collections::HashMap;
use std::sync::mpsc::Receiver;

use futures::channel::mpsc;
use gpui::{AppContext as _, Entity, TestAppContext};
use hal_remote_proto::{self as proto, Mode, Request, Response};

use super::test_resources::{TempProject, TestPairing};
use super::{
    Conn, Hidden, NO_PROJECTLESS, Remote, convert, devices, find, for_conn, rich, server, welcome,
};
use crate::app_state::{self, AppState};
use crate::thread::{ItemKind, Thread};

/// A new phone (1: asked for chats with no project and the archive) and an
/// older one (2: the archive only), on one paired device.
struct Setup {
    app: TestAppContext,
    state: Entity<AppState>,
    project: TempProject,
    out: HashMap<u64, Receiver<server::Out>>,
    pairing: TestPairing,
}

const NEW: u64 = 1;
const OLD: u64 = 2;

impl Setup {
    fn new() -> Self {
        let app = TestAppContext::single();
        app.executor().allow_parking();
        let project = TempProject::new();
        let pairing = TestPairing(
            super::SHARED
                .devices
                .peek()
                .get_or_insert_with(Default::default)
                .add("Ada's Phone", 0, devices::Kind::Phone)
                .id,
        );
        let mut out = HashMap::new();
        let dir = project.0.clone();
        let state = app.update(|cx| {
            let state = cx.new(|cx| AppState::new(None, crate::store::Index::default(), cx));
            cx.set_global(app_state::AppStateHandle(state.clone()));
            state.update(cx, |s, cx| s.add_project_now(dir, cx));
            let (tx, _rx) = mpsc::unbounded();
            let mut remote = Remote::new(tx);
            for (conn, features) in [
                (NEW, vec![proto::Feature::ThreadArchive, proto::Feature::Projectless]),
                (OLD, vec![proto::Feature::ThreadArchive]),
            ] {
                let (outbox, rx, _) = server::Outbox::detached();
                out.insert(conn, rx);
                let granted = rich::Granted::of(&features);
                let device = pairing.0.clone();
                let open = HashMap::new();
                let mut conn_state =
                    Conn::new(server::Via::Lan, device, Mode::Full, granted, outbox);
                conn_state.open = open;
                remote.conns.insert(conn, conn_state);
            }
            cx.set_global(remote);
            state
        });
        Setup { app, state, project, out, pairing }
    }

    /// A chat with no project, with a notice in it (so archiving keeps it).
    fn chat(&self) -> (String, Entity<Thread>) {
        self.app.update(|cx| {
            let thread = self.state.update(cx, |s, cx| {
                s.start_projectless_with(None, app_state::NewThread::default(), cx)
            });
            thread.update(cx, |t, cx| {
                t.push_for_test(ItemKind::Notice {
                    text: "hello".into(),
                    error: false,
                    divider: false,
                });
                cx.notify();
            });
            (thread.read(cx).id.clone(), thread)
        })
    }

    /// What the connections were sent last: the lists a flush keeps.
    fn sent_as_now(&self) {
        self.app.update(|cx| {
            let projects = convert::projects(cx, &mut convert::Images::default());
            let threads = convert::summaries(cx);
            let remote = cx.global_mut::<Remote>();
            remote.sent_projects = projects;
            remote.sent_threads = threads;
        });
    }

    /// The kinds of events connection `conn` was sent since last asked
    /// (`"notify"`, `"withdraw_notify"`, …), with the thread each names.
    fn events(&self, conn: u64) -> Vec<(String, Option<String>)> {
        self.out[&conn]
            .try_iter()
            .filter_map(|out| match out {
                server::Out::Message(text, _) => {
                    serde_json::from_str::<serde_json::Value>(&text).ok()
                }
                _ => None,
            })
            .filter_map(|json| {
                let kind = json.get("event")?.as_str()?.to_owned();
                let thread = json.get("thread").and_then(|t| t.as_str()).map(str::to_owned);
                Some((kind, thread))
            })
            .collect()
    }

    fn ask(&self, conn: u64, request: Request) -> Result<Response, String> {
        let (done, reply) = std::sync::mpsc::channel();
        self.app
            .spawn(move |mut cx| async move {
                let permit = server::Permit::detached();
                let _ = done.send(super::answer(conn, request, &permit, &mut cx).await);
            })
            .detach();
        for _ in 0..500 {
            self.app.run_until_parked();
            if let Ok(reply) = reply.try_recv() {
                return reply;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        panic!("no answer")
    }
}

fn projectless(change: impl FnOnce(&mut proto::NewThread)) -> Request {
    let mut new = proto::NewThread { projectless: true, ..Default::default() };
    change(&mut new);
    Request::NewThread(new)
}

#[test]
fn a_phone_that_asked_starts_a_chat_with_no_project() {
    let setup = Setup::new();
    let Ok(Response::ThreadStarted { thread }) = setup.ask(NEW, projectless(|_| {})) else {
        panic!("not started");
    };
    setup.app.update(|cx| {
        let state = setup.state.read(cx);
        assert!(state.is_projectless(&thread, cx));
        let cwd = state.thread(&thread, cx).unwrap().read(cx).cwd.clone();
        assert!(crate::scratch::is_inside(&cwd), "{cwd:?}");
    });
    // An older phone never sends it; one that didn't ask is refused.
    assert_eq!(setup.ask(OLD, projectless(|_| {})).unwrap_err(), NO_PROJECTLESS);
    // No folder, no worktree.
    let cwd = setup.project.0.display().to_string();
    let err = setup.ask(NEW, projectless(|n| n.cwd = cwd)).unwrap_err();
    assert!(err.contains("takes no folder"), "{err}");
    for worktree in
        [projectless(|n| n.worktree = Some("topic".into())), projectless(|n| n.new_worktree = true)]
    {
        let err = setup.ask(NEW, worktree).unwrap_err();
        assert!(err.contains("git worktree"), "{err}");
    }
}

#[test]
fn a_chat_with_no_project_starts_on_the_account_the_phone_chose() {
    let setup = Setup::new();
    let request = projectless(|n| n.account = Some("work".into()));
    let Ok(Response::ThreadStarted { thread }) = setup.ask(NEW, request) else {
        panic!("not started");
    };
    setup.app.update(|cx| {
        let thread = setup.state.read(cx).thread(&thread, cx).unwrap();
        assert_eq!(thread.read(cx).account.as_deref(), Some("work"));
    });
}

#[test]
fn the_grant_is_checked_again_when_the_chat_starts() {
    let setup = Setup::new();
    assert!(super::SHARED.devices.peek().as_mut().unwrap().revoke(&setup.pairing.0));
    let err = setup.ask(NEW, projectless(|_| {})).unwrap_err();
    assert_eq!(err, "This device isn't paired with the remote computer any more.");
    setup.app.update(|cx| assert!(setup.state.read(cx).projectless.threads.is_empty()));
}

#[test]
fn the_group_key_is_never_a_folder_to_start_in() {
    let setup = Setup::new();
    let cwd = proto::PROJECTLESS_KEY.to_owned();
    let new = proto::NewThread { cwd: cwd.clone(), ..Default::default() };
    let err = setup.ask(NEW, Request::NewThread(new)).unwrap_err();
    assert!(err.contains(&cwd), "{err}");
}

#[test]
fn only_a_connection_that_asked_sees_the_group() {
    let setup = Setup::new();
    let (id, _) = setup.chat();
    setup.app.update(|cx| {
        let projects = convert::projects(cx, &mut convert::Images::default());
        let group = projects.last().unwrap();
        assert!(group.projectless && group.path == proto::PROJECTLESS_KEY);
        assert_eq!(group.git, Some(false));
        assert_eq!(group.threads, std::slice::from_ref(&id));
        assert!(!projects[0].projectless);
        let summary = convert::summaries(cx).remove(&id).unwrap();
        assert_eq!(summary.project, proto::PROJECTLESS_KEY);

        let new = rich::Granted::of(&[proto::Feature::Projectless]);
        let old = rich::Granted::default();
        let listed = proto::Event::Projects { projects };
        let Some(proto::Event::Projects { projects }) =
            for_conn(&listed, old, &Hidden::default()).map(|e| e.into_owned())
        else {
            panic!("the list goes to every connection");
        };
        assert_eq!(projects.len(), 1);
        assert!(for_conn(&listed, new, &Hidden::default()).is_some_and(|e| e.as_ref() == &listed));
        let thread = proto::Event::Thread(summary);
        assert!(for_conn(&thread, old, &Hidden::default()).is_none());
        assert!(for_conn(&thread, new, &Hidden::default()).is_some());

        // Its removal, by the summary sent before, likewise.
        let removed = proto::Event::ThreadRemoved { thread: id.clone() };
        let gone = Hidden { removed: [id.clone()].into(), ..Hidden::default() };
        assert!(for_conn(&removed, old, &gone).is_none());
        assert!(for_conn(&removed, new, &gone).is_some());
        assert!(for_conn(&removed, old, &Hidden::default()).is_some());

        // By its id too.
        assert!(find(NEW, &id, cx).is_ok());
        assert!(find(OLD, &id, cx).is_err());
    });
}

#[test]
fn its_archive_entries_go_by_the_key_and_only_where_asked() {
    let setup = Setup::new();
    let (id, _) = setup.chat();
    let Ok(Response::ArchiveResult { archive_gen: Some(generation), .. }) =
        setup.ask(NEW, Request::ArchiveThread { thread: id.clone(), force: false })
    else {
        panic!("not archived");
    };
    let list = |conn, project: Option<&str>| {
        let project = project.map(str::to_owned);
        let request = Request::Archived {
            query: None,
            project,
            limit: None,
            offset: None,
            families: false,
            under: None,
        };
        match setup.ask(conn, request).unwrap() {
            Response::Archived { threads, .. } => threads,
            other => panic!("{other:?}"),
        }
    };
    let listed = list(NEW, Some(proto::PROJECTLESS_KEY));
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].project, proto::PROJECTLESS_KEY);
    assert_eq!(listed[0].cwd, "");
    // Not under a project's folder, nor the empty path it's stored with.
    let folder = setup.project.0.display().to_string();
    assert!(list(NEW, Some(&folder)).is_empty());
    assert!(list(NEW, Some("")).is_empty());
    // An older phone never hears of it.
    assert!(list(OLD, None).is_empty());
    let read = Request::OpenArchived { thread: id.clone(), archive_gen: generation, last: 10 };
    assert_eq!(setup.ask(OLD, read).unwrap_err(), app_state::ARCHIVE_MOVED);
    let restore = || Request::UnarchiveThread { thread: id.clone(), archive_gen: generation };
    assert_eq!(setup.ask(OLD, restore()).unwrap_err(), app_state::ARCHIVE_MOVED);
    // Restored from the phone, it's back in the group.
    assert!(matches!(setup.ask(NEW, restore()), Ok(Response::Done)));
    setup.app.update(|cx| {
        let state = setup.state.read(cx);
        assert!(state.projectless.threads.iter().any(|t| t.read(cx).id == id));
    });
}

#[test]
#[expect(
    clippy::significant_drop_tightening,
    reason = "the harness keeps its guard for the whole test"
)]
fn pages_by_conversation_hide_its_chats_where_not_asked() {
    let setup = Setup::new();
    let (chat, _) = setup.chat();
    let (under_chat, thread) = setup.chat();
    let parent = Some(crate::thread::ThreadParent::Thread(chat.clone()));
    setup.app.update(|cx| thread.update(cx, |t, _| t.parent = parent));
    let archive = |id: &str| {
        let request = Request::ArchiveThread { thread: id.to_owned(), force: false };
        assert!(matches!(setup.ask(NEW, request), Ok(Response::ArchiveResult { .. })));
    };
    archive(&under_chat);
    let ask = |conn| {
        let request = Request::Archived {
            query: None,
            project: Some(proto::PROJECTLESS_KEY.into()),
            limit: Some(0),
            offset: None,
            families: true,
            under: None,
        };
        match setup.ask(conn, request).unwrap() {
            Response::Archived { total, under, .. } => (total, under),
            other => panic!("{other:?}"),
        }
    };
    let below = proto::ArchivedUnder { thread: chat.clone(), conversations: 1, threads: 1 };
    assert_eq!(ask(NEW), (Some(0), vec![below]));
    assert_eq!(ask(OLD), (Some(0), vec![]), "no counts, and no live chat's id");
    archive(&chat);
    assert_eq!(ask(NEW), (Some(1), vec![]));
    assert_eq!(ask(OLD), (Some(0), vec![]));
}

#[test]
#[expect(
    clippy::significant_drop_tightening,
    reason = "the harness keeps its guard for the whole test"
)]
fn a_projects_archived_thread_never_names_a_chat_as_its_parent_where_not_asked() {
    let setup = Setup::new();
    let (chat, _) = setup.chat();
    let folder = setup.project.0.clone();
    let id = setup.app.update(|cx| {
        let new = app_state::NewThread {
            parent: Some(crate::thread::ThreadParent::Thread(chat.clone())),
            ..app_state::NewThread::default()
        };
        let thread =
            setup.state.update(cx, |s, cx| s.start_thread_with(folder.clone(), None, new, cx));
        thread.update(cx, |t, _| {
            t.push_for_test(ItemKind::Notice {
                text: "hello".into(),
                error: false,
                divider: false,
            });
            t.id.clone()
        })
    });
    let request = Request::ArchiveThread { thread: id.clone(), force: false };
    assert!(matches!(setup.ask(NEW, request), Ok(Response::ArchiveResult { .. })));
    let ask = |conn| {
        let request = Request::Archived {
            query: None,
            project: Some(folder.display().to_string()),
            limit: None,
            offset: None,
            families: true,
            under: None,
        };
        match setup.ask(conn, request).unwrap() {
            Response::Archived { threads, total, .. } => {
                (threads.into_iter().map(|t| (t.id, t.parent)).collect::<Vec<_>>(), total)
            }
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(ask(NEW), (vec![(id.clone(), Some(chat))], Some(1)));
    assert_eq!(ask(OLD), (vec![(id, None)], Some(1)));
}

#[test]
fn no_terminal_opens_for_the_group_or_its_chats() {
    let setup = Setup::new();
    let (id, _) = setup.chat();
    setup.sent_as_now();
    // Only a computer opens terminals: say this one may.
    setup.app.update(|cx| {
        let conn = cx.global_mut::<Remote>().conns.get_mut(&NEW).unwrap();
        conn.granted.terminals = true;
        conn.granted.create = true;
    });
    let create = |project: Option<&str>, thread: Option<&str>| Request::TerminalCreate {
        create: "example-terminal".into(),
        project: project.map(str::to_owned),
        thread: thread.map(str::to_owned),
        boot: Some(crate::handoff::boot_id().into()),
    };
    for request in [create(Some(proto::PROJECTLESS_KEY), None), create(None, Some(&id))] {
        let err = setup.ask(NEW, request).unwrap_err();
        assert_eq!(err, proto::term::errors::NO_SUCH_PROJECT);
    }
}

#[test]
fn phones_and_computers_get_chats_with_no_project() {
    use proto::Feature;
    // This app, as another computer's client, asks for the group (#576).
    let asked = crate::computers::options().features;
    assert!(asked.contains(&Feature::Projectless), "{asked:?}");
    assert!(asked.contains(&Feature::DesktopViews) && asked.contains(&Feature::ThreadArchive));
    // Whoever asks gets it: a computer, or a phone saying it's one.
    let everything = Feature::ALL.to_vec();
    for claims_computer in [true, false] {
        let computer = server::grant(&everything, claims_computer, true);
        assert!(computer.contains(&Feature::Projectless), "{computer:?}");
        let phone = server::grant(&everything, claims_computer, false);
        assert!(phone.contains(&Feature::Projectless), "{phone:?}");
        assert!(!phone.contains(&Feature::DesktopViews));
    }
    // An older computer that doesn't ask isn't sent it.
    let older: Vec<Feature> =
        asked.iter().copied().filter(|f| *f != Feature::Projectless).collect();
    assert!(!server::grant(&older, true, true).contains(&Feature::Projectless));
    // The paired computer keeps the rest of what it gets.
    let computer = server::grant(&asked, true, true);
    assert!(
        computer.contains(&Feature::DesktopViews) && computer.contains(&Feature::TerminalCreate)
    );
}

#[test]
fn an_older_phone_gets_no_parent_it_cant_open() {
    let setup = Setup::new();
    let (chat, _) = setup.chat();
    // A thread in a project, started from the chat.
    let dir = setup.project.0.clone();
    let child = setup.app.update(|cx| {
        let setup_new = app_state::NewThread::default();
        let thread = setup.state.update(cx, |s, cx| s.start_thread_with(dir, None, setup_new, cx));
        thread
            .update(cx, |t, _| t.parent = Some(crate::thread::ThreadParent::Thread(chat.clone())));
        thread.read(cx).id.clone()
    });
    setup.app.update(|cx| {
        let summary = convert::summaries(cx).remove(&child).unwrap();
        assert_eq!(summary.parent.as_deref(), Some(chat.as_str()));
        let hidden = Hidden::parents_of([&summary], cx);
        assert!(hidden.parents.contains(&chat));
        let event = proto::Event::Thread(summary);
        let old = rich::Granted::default();
        let new = rich::Granted::of(&[proto::Feature::Projectless]);
        let Some(proto::Event::Thread(sent)) =
            for_conn(&event, old, &hidden).map(|e| e.into_owned())
        else {
            panic!("the child goes to every connection");
        };
        assert_eq!(sent.parent, None, "an older phone gets it on its own");
        assert!(for_conn(&event, new, &hidden).is_some_and(|e| e.as_ref() == &event));
    });
}

#[test]
fn alerts_and_withdrawals_reach_only_a_connection_that_asked() {
    let setup = Setup::new();
    let (chat, _) = setup.chat();
    // A project's thread, for contrast: every connection hears of it.
    let dir = setup.project.0.clone();
    let other = setup.app.update(|cx| {
        let thread = setup.state.update(cx, |s, cx| {
            s.start_thread_with(dir, None, app_state::NewThread::default(), cx)
        });
        thread.update(cx, |t, _| {
            t.push_for_test(ItemKind::Notice { text: "done".into(), error: false, divider: false });
        });
        thread.read(cx).id.clone()
    });
    setup.app.update(|cx| {
        // Every alert, whoever is at this Mac: the test doesn't depend on it.
        for conn in cx.global_mut::<Remote>().conns.values_mut() {
            conn.granted.all_alerts = true;
        }
    });
    for conn in [NEW, OLD] {
        setup.events(conn);
    }
    let kinds = |events: Vec<(String, Option<String>)>, id: &str| -> Vec<String> {
        events.into_iter().filter(|(_, t)| t.as_deref() == Some(id)).map(|(k, _)| k).collect()
    };
    for id in [&chat, &other] {
        setup.app.update(|cx| {
            super::notify(&crate::app_state::AppEvent::TurnFinished(id.clone()), cx);
            super::notify(&crate::app_state::AppEvent::TurnStarted(id.clone()), cx);
        });
        let (new, old) = (setup.events(NEW), setup.events(OLD));
        assert_eq!(kinds(new, id), ["notify", "withdraw_notify"], "{id}");
        let old = kinds(old, id);
        if *id == chat {
            assert!(old.is_empty(), "an older phone heard of the chat: {old:?}");
        } else {
            assert_eq!(old, ["notify", "withdraw_notify"]);
        }
    }
}

/// A connection's start ends its threads with [`proto::Event::ThreadsListed`]
/// when granted it ([`proto::Feature::ThreadsListed`]), and only then.
#[test]
fn the_end_of_the_list_follows_the_last_thread() {
    let setup = Setup::new();
    let (id, _) = setup.chat();
    for (features, marked) in [
        (vec![proto::Feature::Projectless, proto::Feature::ThreadsListed], true),
        (vec![proto::Feature::Projectless], false),
    ] {
        let (outbox, rx, _) = server::Outbox::detached();
        setup.app.update(|cx| {
            welcome(&outbox, rich::Granted::of(&features), server::WelcomeRevs::default(), cx);
        });
        let kinds: Vec<String> = rx
            .try_iter()
            .filter_map(|out| match out {
                server::Out::Message(text, _) => {
                    serde_json::from_str::<serde_json::Value>(&text).ok()
                }
                _ => None,
            })
            .filter_map(|json| Some(json.get("event")?.as_str()?.to_owned()))
            .collect();
        let last_thread = kinds.iter().rposition(|k| k == "thread");
        let marker = kinds.iter().position(|k| k == "threads_listed");
        assert!(last_thread.is_some(), "the chat {id} is listed: {kinds:?}");
        if marked {
            assert_eq!(marker, last_thread.map(|at| at + 1), "{kinds:?}");
        } else {
            assert_eq!(marker, None, "an older client gets none: {kinds:?}");
        }
    }
}

#[test]
fn missing_mentions_fail_before_a_message_or_new_thread_is_created() {
    let setup = Setup::new();
    let (id, thread) = setup.chat();
    setup.app.update(|cx| {
        cx.global_mut::<Remote>().conns.get_mut(&NEW).unwrap().granted.mentions = true;
    });
    let issue = proto::MentionTarget::Issue { repo: "example-org/example-app".into(), number: 7 };
    for (target, error) in [
        (issue, "Choose a project"),
        (proto::MentionTarget::Thread("gone".into()), "no such thread"),
    ] {
        let mentions = vec![proto::Mention { start: 0, end: 2, target }];
        let create = || {
            projectless(|new| {
                new.prompt = "@A".into();
                new.mentions = mentions.clone();
            })
        };
        assert_eq!(setup.ask(OLD, create()).unwrap_err(), super::NOT_GRANTED);
        assert!(setup.ask(NEW, create()).unwrap_err().contains(error));
        let send = Request::Send {
            thread: id.clone(),
            text: "@A".into(),
            mentions,
            images: vec![],
            queue: false,
            op: Some("s".into()),
        };
        assert!(setup.ask(NEW, send).unwrap_err().contains(error));
    }
    setup.app.update(|cx| {
        assert_eq!(setup.state.read(cx).projectless.threads.len(), 1);
        assert!(!thread.read(cx).is_running());
    });
}

#[test]
fn placement_before_the_first_flush_announces_the_thread_first() {
    let setup = Setup::new();
    let (id, _) = setup.chat();
    let device = setup.pairing.0.clone();
    setup.app.update(|cx| {
        let remote = cx.global_mut::<Remote>();
        remote.conns.remove(&OLD);
        remote.conns.get_mut(&NEW).unwrap().granted.panes = true;
        assert!(!remote.sent_threads.contains_key(&id));
    });
    let task = setup.app.to_async().spawn(async move |cx| {
        super::pane_request(&device, "", vec![format!("thread:{id}")], false, cx).await
    });
    setup.app.run_until_parked();
    let kinds: Vec<_> = setup.events(NEW).into_iter().map(|(kind, _)| kind).collect();
    drop(task);
    drop(setup);
    assert_eq!(kinds, ["thread", "agent_pane"]);
}
