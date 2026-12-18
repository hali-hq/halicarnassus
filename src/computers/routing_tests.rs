use std::path::PathBuf;

use gpui::{App, AppContext as _};

use hal_remote_client::Changes;

use super::*;
use crate::computers::actions;
use crate::{
    agent::PermissionMode,
    computers::mirror::{
        Mirror, ServerInfo,
        tests::{A, B, info, notice, patch, project, summary, synced},
    },
    plugins::{
        registry,
        runtime::{HostState, wit::hal::plugin::host::Host as _},
    },
    thread::{ItemKind, Thread},
};

/// The same folder on this Mac and on server A, and a thread with the
/// same id on both.
const SHARED_PATH: &str = "/tmp/hal-remote-boundary/project";
const SHARED_ID: &str = "11111111-2222-3333-4444-555555555555";

#[test]
fn automatic_computer_initials_follow_the_display_name() {
    assert_eq!(name_initials("Ada’s MacBook Pro").as_deref(), Some("AM"));
    assert_eq!(name_initials("MacBook").as_deref(), Some("MA"));
    assert_eq!(name_initials("build-box").as_deref(), Some("BB"));
    assert_eq!(name_initials("mac-studio").as_deref(), Some("MS"));
    assert_eq!(name_initials("build_box").as_deref(), Some("BB"));
    assert_eq!(name_initials("  !  É  Box ").as_deref(), Some("ÉB"));
    assert_eq!(name_initials("!"), None);
}

/// The app with a local thread `SHARED_ID` in `SHARED_PATH`, and server A
/// (connected, synced) sharing a project at the same path with a thread of
/// the same id, shown in a view.
fn colliding_app() -> gpui::TestAppContext {
    let app = registry::tests::bare_app();
    app.update(|cx| {
        let local = cx.new(|_| {
            let mut t = Thread::new(SHARED_PATH.into(), None, None, PermissionMode::Auto);
            t.id = SHARED_ID.into();
            t.title = Some("local".into());
            t.push_for_test(ItemKind::Notice {
                text: "local only".into(),
                error: false,
                divider: false,
            });
            t
        });
        let state = app_state::get(cx);
        state.update(cx, |s, cx| {
            s.insert_for_test(local.clone(), cx);
            s.activate(local, cx);
        });
        let mut mirror = Mirror::default();
        mirror.set_servers(vec![info(A, ServerState::Connected)]);
        let mut remote = summary(SHARED_ID, SHARED_PATH);
        remote.title = Some("remote".into());
        mirror.apply(A, synced(vec![project(SHARED_PATH, &[SHARED_ID])], vec![remote]));
        let shown = [((A.to_owned(), SHARED_ID.to_owned()), 1)].into_iter().collect();
        mirror.set_consumers(&shown);
        let items = vec![notice(7, 0, "remote item")];
        mirror.apply(
            A,
            Changes { transcripts: vec![patch(SHARED_ID, true, items, 1)], ..Default::default() },
        );
        cx.set_global(Remotes { mirror, ..Remotes::default() });
    });
    app
}

/// A plugin's calls, as a built-in's (the palette's): past the capability
/// gates, so what stops them is the boundary.
fn host(cx: &mut App) -> HostState {
    let mut host = HostState::new(Default::default(), cx as *mut App, None);
    host.plugin_id = "hal.palette".into();
    host.source = Some((registry::Origin::Builtin, "palette".into()));
    host
}

fn remote_id() -> String {
    qualify(A, SHARED_ID)
}

fn remote_path() -> String {
    qualify(A, SHARED_PATH)
}

#[test]
fn a_started_remote_thread_says_it_has_a_session() {
    // The composer asks before handing a thread with a session over to
    // another provider; a remote one's session isn't named here.
    let app = colliding_app();
    app.update(|cx| {
        let mut host = host(cx);
        assert_eq!(host.thread(remote_id()).unwrap().session_id, None);
        let mut started = summary(SHARED_ID, SHARED_PATH);
        started.started = true;
        let remotes = cx.global_mut::<Remotes>();
        remotes.mirror.apply(A, Changes { threads: vec![started], ..Default::default() });
        assert_eq!(host.thread(remote_id()).unwrap().session_id.as_deref(), Some(""));
    });
}

#[test]
fn reads_route_by_target_and_never_mix_up_colliding_ids() {
    let app = colliding_app();
    app.update(|cx| {
        let mut host = host(cx);
        let local = host.thread(SHARED_ID.into()).unwrap();
        assert_eq!(local.title.as_deref(), Some("local"));
        assert_eq!(local.cwd, SHARED_PATH);
        let remote = host.thread(remote_id()).unwrap();
        assert_eq!(remote.title.as_deref(), Some("remote"));
        assert_eq!(remote.id, remote_id());
        // Its folder is qualified: never a local path.
        assert_eq!(remote.cwd, remote_path());
        assert_eq!(host.remote_thread_info(remote_id()).unwrap().path, SHARED_PATH);

        // Items: each thread's own.
        let local_items = host.thread_items(SHARED_ID.into());
        let remote_items = host.thread_items(remote_id());
        assert_eq!(remote_items.len(), 1);
        assert_eq!(remote_items[0].id, 7);
        match host.thread_item(remote_id(), 7) {
            Some(t::Item::Notice((text, false))) => assert_eq!(text, "remote item"),
            other => panic!("{other:?}"),
        }
        assert!(!local_items.is_empty());
        for key in local_items {
            if let Some(t::Item::Notice((text, _))) = host.thread_item(SHARED_ID.into(), key.id) {
                assert_eq!(text, "local only");
            }
        }
        // What needs this Mac's own session has nothing for it.
        assert!(host.thread_location(remote_id()).is_none());
        assert!(host.thread_tasks(remote_id()).is_empty());
        // threads() and projects() stay local.
        assert!(host.threads().iter().all(|t| !ids::is_remote(&t.id)));
        assert!(host.projects().iter().all(|p| !ids::is_remote(&p.path)));
        // A server with the same ids and paths but not paired: nothing.
        assert!(host.thread(qualify(B, SHARED_ID)).is_none());
        // A malformed remote id: nothing, and never the local thread.
        assert!(host.thread(format!("remote:{SHARED_ID}")).is_none());
        assert!(host.thread_items(format!("remote:x:{SHARED_ID}")).is_empty());
    });
}

/// The local-I/O boundary: with identical local and remote paths and ids,
/// nothing a plugin asks with the remote ones reads, watches, searches or
/// runs anything on this Mac, or puts its context in a message.
#[test]
fn nothing_remote_reaches_the_local_disk_or_processes() {
    let app = colliding_app();
    app.update(|cx| {
        let mut host = host(cx);
        let cwd = host.thread(remote_id()).unwrap().cwd;
        let file = format!("{cwd}/README.md");

        let refused = |r: Result<(), String>| {
            let err = r.unwrap_err();
            assert!(err.contains("another computer"), "{err}");
        };
        refused(host.read_folder(cwd.clone()).map(drop));
        refused(host.file_open(file.clone()).map(drop));
        refused(host.watch(cwd.clone(), true));
        refused(host.import_attachment(file.clone()).map(drop));
        let spawn = t::SpawnOptions {
            command: vec!["touch".into(), "boundary".into()],
            cwd: cwd.clone(),
            env: Vec::new(),
            pty: None,
        };
        refused(host.process_spawn("p1".into(), spawn));
        refused(host.start_thread_with(cwd.clone(), String::new(), thread_options()).map(drop));
        refused(host.new_worktree_thread(cwd.clone(), "w".into(), String::new()).map(drop));
        // Answered with nothing.
        assert!(host.search_files(cwd.clone(), String::new(), 10).is_empty());
        assert!(host.mentionables(cwd.clone()).is_empty());
        assert!(host.skills(cwd).is_empty());
        host.import_attachments("composer".into(), vec![file]);
        // Nothing went on its way: no index, no watch, no files picked up.
        for effect in &host.effects {
            match effect {
                Effect::ImportAttachments(_, paths, ..) => assert!(paths.is_empty()),
                Effect::EnsureProject(_) | Effect::Watch(..) => panic!("{effect:?}"),
                _ => {}
            }
        }
        assert!(crate::processes::list(&mut host).is_empty(), "nothing started");
    });
}

/// Pictures imported for a remote thread are held in memory; for a local
/// one (the same id), copied to disk as ever.
#[test]
fn imports_for_a_remote_thread_ask_for_memory() {
    let app = colliding_app();
    app.update(|cx| {
        let mut host = host(cx);
        let file = "/tmp/hal-remote-boundary/shot.png".to_owned();
        host.import_attachments_for(remote_id(), "import:1".into(), vec![file.clone()]);
        host.import_attachments_for(SHARED_ID.into(), "import:2".into(), vec![file.clone()]);
        host.import_attachments("import:3".into(), vec![file]);
        let memory: Vec<(&str, bool)> = host
            .effects
            .iter()
            .filter_map(|e| match e {
                Effect::ImportAttachments(input, _, _, memory) => Some((input.as_str(), *memory)),
                _ => None,
            })
            .collect();
        assert_eq!(memory, [("import:1", true), ("import:2", false), ("import:3", false)]);
    });
}

fn thread_options() -> t::ThreadOptions {
    t::ThreadOptions {
        model: None,
        mode: None,
        effort: None,
        title: None,
        instructions: None,
        rules: t::PermissionRules { allow: Vec::new(), deny: Vec::new(), ask: Vec::new() },
        parent: None,
        background: false,
        account: None,
    }
}

/// The dispatcher: an effect on a remote thread never lands on the local
/// one with the same id, and a remote folder never becomes a project here.
#[test]
fn effects_on_remote_threads_never_fall_through_to_local_ones() {
    let app = colliding_app();
    app.update(|cx| {
        let state = app_state::get(cx);
        let local = state.read(cx).thread(SHARED_ID, cx).unwrap();
        let count = |t: &Thread| t.item_ids().map(Iterator::count).unwrap_or(0);
        let before = count(local.read(cx));
        let attachment = t::Attachment {
            path: format!("{SHARED_PATH}/a.png"),
            media_type: "image/png".into(),
            name: "a".into(),
        };
        let effects = vec![
            Effect::Send {
                thread: remote_id(),
                text: "hello".into(),
                attachments: vec![attachment],
                envelope: Default::default(),
            },
            Effect::Interrupt(remote_id()),
            Effect::RenameThread(remote_id(), "renamed".into()),
            Effect::ToggleExpanded(remote_id(), 7),
            Effect::NewThread(Some(remote_path())),
            Effect::Watch(PathBuf::from(remote_path()), true),
            Effect::EnsureProject(PathBuf::from(remote_path())),
            Effect::DeleteThread(format!("remote:{SHARED_ID}")),
        ];
        let projects = state.read(cx).projects.len();
        registry::apply_effects("user.probe", effects, cx);
        let local = local.read(cx);
        assert_eq!(count(local), before, "nothing sent to the local thread");
        assert_eq!(local.title.as_deref(), Some("local"));
        assert!(local.outbox.is_empty());
        assert_eq!(state.read(cx).projects.len(), projects, "no project made of a remote folder");
        assert!(state.read(cx).thread(SHARED_ID, cx).is_some(), "not deleted");
        // The row expanded is the remote one's, kept here.
        let held = super::super::mirror(cx)
            .unwrap()
            .transcript(ids::remote(&remote_id()).unwrap())
            .unwrap();
        assert!(held.expanded(7));
    });
}

#[test]
fn routes_say_where_each_effect_goes() {
    assert_eq!(route(&Effect::Interrupt(SHARED_ID.into())), Route::Local);
    assert_eq!(route(&Effect::Interrupt(remote_id())), Route::Remote);
    assert!(matches!(route(&Effect::Interrupt("remote:nope".into())), Route::Refused(_)));
    // A new thread in a remote project: a draft there.
    assert_eq!(route(&Effect::NewPaneThread(Some(remote_path()))), Route::Remote);
    assert!(matches!(route(&Effect::NewThread(Some("remote:nope".into()))), Route::Refused(_)));
    assert_eq!(route(&Effect::NewPaneThread(Some(SHARED_PATH.into()))), Route::Local);
    assert_eq!(route(&Effect::OpenFolder), Route::Local);
    // A folder on another computer for a local thread: refused.
    let moved = Effect::MoveThreadToFolder(SHARED_ID.into(), PathBuf::from(remote_path()));
    assert!(matches!(route(&moved), Route::Refused(_)));
    // A picture held in memory goes with a message to another computer,
    // never to a local thread.
    let held = crate::computers::outgoing::Outgoing::default()
        .hold(vec![1], "image/png".into(), "a.png".into())
        .unwrap();
    let held = t::Attachment {
        path: held.path.to_string_lossy().into_owned(),
        media_type: held.media_type,
        name: held.name,
    };
    let send = |thread: String| Effect::Send {
        thread,
        text: "look".into(),
        attachments: vec![held.clone()],
        envelope: Default::default(),
    };
    assert_eq!(route(&send(remote_id())), Route::Remote);
    assert!(matches!(route(&send(SHARED_ID.into())), Route::Refused(_)));
}

/// A picture attached for another computer stays in memory: the send takes
/// it from there, and the composer's copy goes.
#[test]
fn a_held_picture_goes_with_the_send_from_memory() {
    let app = colliding_app();
    app.update(|cx| {
        let held = crate::computers::outgoing::hold_all(
            vec![(vec![0x89, b'P', b'N', b'G'], "image/png".into(), "shot.png".into())],
            cx,
        );
        let attachment = t::Attachment {
            path: held[0].path.to_string_lossy().into_owned(),
            media_type: held[0].media_type.clone(),
            name: held[0].name.clone(),
        };
        let gone = t::Attachment { path: format!("{}x", attachment.path), ..attachment.clone() };
        let send = |text: &str, attachments| Effect::Send {
            thread: remote_id(),
            text: text.into(),
            attachments,
            envelope: Default::default(),
        };
        let effects = vec![send("gone", vec![gone]), send("look", vec![attachment])];
        registry::apply_effects("hal.composer", effects, cx);
    });
    app.run_until_parked();
    app.update(|cx| {
        let mut host = host(cx);
        let sends = host.remote_sends(remote_id());
        // The one whose picture is no longer held never became a send.
        assert_eq!(sends.len(), 1, "{sends:?}");
        assert_eq!((sends[0].text.as_str(), sends[0].images), ("look", 1));
        // The send holds it now; the composer's copy went.
        assert_eq!(cx.global::<crate::computers::outgoing::Outgoing>().bytes(), 0);
    });
}

/// Selecting a remote thread makes it the active one (so the composer and
/// layout follow it), while the last local thread stays what it was; going
/// to a local thread again leaves the remote one.
#[test]
fn the_active_thread_can_be_remote_apart_from_the_last_local_one() {
    let app = colliding_app();
    app.update(|cx| {
        let state = app_state::get(cx);
        registry::apply_effects("user.probe", vec![Effect::SelectThread(remote_id())], cx);
        let s = state.read(cx);
        assert_eq!(s.active_id(cx), Some(remote_id()));
        assert_eq!(s.active_local_id(cx).as_deref(), Some(SHARED_ID));
        assert!(s.active_local().is_none(), "no local thread is shown");
        assert_eq!(host(cx).active_thread(), Some(remote_id()));
        // A remote thread of a server that isn't paired can't be selected.
        registry::apply_effects("user.probe", vec![Effect::SelectThread(qualify(B, "x"))], cx);
        assert_eq!(state.read(cx).active_id(cx), Some(remote_id()));
        // Back to the local thread (the same one as before).
        registry::apply_effects("user.probe", vec![Effect::SelectThread(SHARED_ID.into())], cx);
        assert_eq!(state.read(cx).active_id(cx).as_deref(), Some(SHARED_ID));
        // Forgetting the server of the active remote thread leaves it.
        registry::apply_effects("user.probe", vec![Effect::SelectThread(remote_id())], cx);
        cx.global_mut::<Remotes>().mirror.set_servers(Vec::<ServerInfo>::new());
        servers_changed(cx);
        assert_eq!(state.read(cx).active_id(cx).as_deref(), Some(SHARED_ID));
    });
}

#[test]
fn presence_and_support_say_what_works() {
    let app = colliding_app();
    app.update(|cx| {
        let mut host = host(cx);
        use h::{Existence as E, OperationSupport as S};
        assert_eq!(host.thread_presence(SHARED_ID.into()), E::Present);
        assert_eq!(host.thread_presence("no-such-local".into()), E::Removed);
        assert_eq!(host.thread_presence(remote_id()), E::Present);
        assert_eq!(host.thread_presence(qualify(A, "gone")), E::Removed);
        assert_eq!(host.thread_presence(qualify(B, SHARED_ID)), E::Forgotten);
        assert_eq!(host.thread_presence("remote:bad".into()), E::Forgotten);

        assert_eq!(host.thread_support(SHARED_ID.into(), "send".into()), S::Supported);
        assert_eq!(host.thread_support(remote_id(), "read".into()), S::Supported);
        assert_eq!(host.thread_support(remote_id(), "expand".into()), S::PresentationOnly);
        for op in ["send", "attach", "interrupt", "answer", "settings", "mark-seen"] {
            assert_eq!(host.thread_support(remote_id(), op.into()), S::Supported, "{op}");
        }
        // Pins are this computer's own.
        assert_eq!(host.thread_support(remote_id(), "organize".into()), S::PresentationOnly);
        for op in [
            "fork",
            "rename",
            "background",
            "archive",
            "reset-settings",
            "send-queued",
            "stop-task",
        ] {
            assert_eq!(host.thread_support(remote_id(), op.into()), S::Unavailable, "{op}");
            assert_eq!(host.thread_support(SHARED_ID.into(), op.into()), S::Supported, "{op}");
        }
        assert_eq!(host.thread_support(SHARED_ID.into(), "teleport".into()), S::Unavailable);
        // The composer's lists come from that computer once it grants them
        // (an older app doesn't).
        for op in ["commands", "files"] {
            assert_eq!(host.thread_support(remote_id(), op.into()), S::Unavailable, "{op}");
        }
        let granted =
            Changes { granted: Some(vec![proto::Feature::Completion]), ..Changes::default() };
        cx.global_mut::<Remotes>().mirror.apply(A, granted);
        for op in ["commands", "files"] {
            assert_eq!(host.thread_support(remote_id(), op.into()), S::Supported, "{op}");
        }

        let servers = host.remote_servers();
        assert_eq!(servers.len(), 1);
        assert!(servers[0].synced);
        let share = host.remote_threads(A.into()).unwrap();
        assert_eq!(share.projects[0].id, remote_path());
        assert_eq!(share.projects[0].threads, [remote_id()]);
        assert_eq!(share.threads[0].summary.cwd, remote_path());
        assert!(host.remote_threads(B.into()).is_none());
        let transcript = host.remote_transcript(remote_id()).unwrap();
        assert!(transcript.live && transcript.loaded);
    });
}

/// At launch, before a server's first list: its threads are pending, its
/// share empty, and nothing is confirmed gone.
#[test]
fn a_cold_restore_shows_servers_pending() {
    let app = registry::tests::bare_app();
    app.update(|cx| {
        let mut mirror = Mirror::default();
        mirror.set_servers(vec![info(A, ServerState::Connecting)]);
        cx.set_global(Remotes { mirror, ..Remotes::default() });
        let mut host = host(cx);
        assert_eq!(host.thread_presence(remote_id()), h::Existence::PendingSync);
        let share = host.remote_threads(A.into()).unwrap();
        assert!(!share.synced && share.projects.is_empty());
        assert!(host.thread(remote_id()).is_none());
        // Selecting it works already: the pane waits for it.
        registry::apply_effects("user.probe", vec![Effect::SelectThread(remote_id())], cx);
        assert_eq!(app_state::get(cx).read(cx).active_id(cx), Some(remote_id()));
    });
}

/// A remote thread its server removed, or whose server was forgotten,
/// isn't the active one any more; losing the last local thread while the
/// user is in a remote one leaves them there.
#[test]
fn the_active_remote_thread_goes_when_it_does_and_only_then() {
    let app = colliding_app();
    app.update(|cx| {
        let state = app_state::get(cx);
        registry::apply_effects("user.probe", vec![Effect::SelectThread(remote_id())], cx);
        // The last local thread is deleted: still in the remote one.
        state.update(cx, |s, cx| s.delete_thread(SHARED_ID, cx));
        assert_eq!(state.read(cx).active_id(cx), Some(remote_id()));
        // Its server removes it.
        let removed = Changes { removed_threads: vec![SHARED_ID.into()], ..Changes::default() };
        let applied = cx.global_mut::<Remotes>().mirror.apply(A, removed);
        tell(applied, cx);
        assert_ne!(state.read(cx).active_id(cx), Some(remote_id()));
    });
}

/// Remote and local effects in one batch are applied in the order queued.
#[test]
fn a_batch_keeps_its_order_across_remote_and_local_effects() {
    let app = colliding_app();
    app.update(|cx| {
        let effects =
            vec![Effect::SelectThread(remote_id()), Effect::SelectThread(SHARED_ID.into())];
        registry::apply_effects("user.probe", effects, cx);
        assert_eq!(app_state::get(cx).read(cx).active_id(cx).as_deref(), Some(SHARED_ID));
        let effects =
            vec![Effect::SelectThread(SHARED_ID.into()), Effect::SelectThread(remote_id())];
        registry::apply_effects("user.probe", effects, cx);
        assert_eq!(app_state::get(cx).read(cx).active_id(cx), Some(remote_id()));
    });
}

/// A message to a remote thread from the composer: one send, which says
/// how it stands. With no link to go on (none here), it fails rather than
/// vanish, and can be retried or dismissed. A plugin on its own behalf, or
/// a picture that isn't one the app imported, sends nothing.
#[test]
fn a_send_to_a_remote_thread_says_how_it_stands() {
    let app = colliding_app();
    app.update(|cx| {
        let foreign = t::Attachment {
            path: format!("{SHARED_PATH}/a.png"),
            media_type: "image/png".into(),
            name: "a".into(),
        };
        let as_plugin = crate::thread::Envelope {
            sender: Some(crate::thread::Sender::Plugin {
                id: "user.probe".into(),
                name: "Probe".into(),
            }),
            ..Default::default()
        };
        let send = |text: &str, attachments, envelope| Effect::Send {
            thread: remote_id(),
            text: text.into(),
            attachments,
            envelope,
        };
        let effects = vec![
            send("picture", vec![foreign], Default::default()),
            send("on my own behalf", Vec::new(), as_plugin),
            send("hello", Vec::new(), Default::default()),
        ];
        registry::apply_effects("hal.composer", effects, cx);
    });
    app.run_until_parked();
    app.update(|cx| {
        let mut host = host(cx);
        let sends = host.remote_sends(remote_id());
        assert_eq!(sends.len(), 1, "{sends:?}");
        assert_eq!(sends[0].text, "hello");
        assert_eq!(sends[0].state, h::RemoteSendState::Failed);
        assert!(sends[0].error.is_some());
        // Retried, it goes again (and fails again, with no link).
        let id = sends[0].id.clone();
        host.remote_send_act(id, h::RemoteSendAction::Retry).unwrap();
        let effects = std::mem::take(&mut host.effects);
        registry::apply_effects("hal.composer", effects, cx);
    });
    app.run_until_parked();
    app.update(|cx| {
        let mut host = host(cx);
        let id = host.remote_sends(remote_id())[0].id.clone();
        host.remote_send_act(id, h::RemoteSendAction::Dismiss).unwrap();
        let effects = std::mem::take(&mut host.effects);
        registry::apply_effects("hal.composer", effects, cx);
        assert!(host.remote_sends(remote_id()).is_empty());
        // The local thread with the same id got nothing.
        let local = app_state::get(cx).read(cx).thread(SHARED_ID, cx).unwrap();
        assert!(local.read(cx).outbox.is_empty());
    });
}

/// A new thread in a remote project is a draft, selected, that reads as a
/// thread in that project until its first message starts it.
#[test]
fn a_new_remote_thread_is_a_draft_until_it_starts() {
    let app = colliding_app();
    app.update(|cx| {
        registry::apply_effects("hal.sidebar", vec![Effect::NewThread(Some(remote_path()))], cx);
        let state = app_state::get(cx);
        let draft = state.read(cx).active_id(cx).unwrap();
        assert!(draft.starts_with(&format!("remote:{A}:new-")), "{draft}");
        let mut host = host(cx);
        use h::OperationSupport as S;
        assert_eq!(host.thread_presence(draft.clone()), h::Existence::Present);
        assert_eq!(host.thread_support(draft.clone(), "send".into()), S::Supported);
        assert_eq!(host.thread_support(draft.clone(), "interrupt".into()), S::Unavailable);
        let info = host.thread(draft.clone()).unwrap();
        assert_eq!(info.cwd, remote_path());
        assert!(host.thread_items(draft.clone()).is_empty());
        let described = host.remote_draft(draft.clone()).unwrap();
        assert_eq!(described.path, SHARED_PATH);
        assert_eq!(described.project, remote_path());
        assert!(described.thread.is_none());
        assert_eq!(host.remote_thread_info(draft.clone()).unwrap().path, SHARED_PATH);
        // Settings on a draft are what the thread will start with.
        let effects = vec![
            Effect::SetModel(draft.clone(), Some("hal.claude:opus".into())),
            Effect::SetMode(draft.clone(), t::PermissionMode::Plan),
        ];
        registry::apply_effects("hal.composer", effects, cx);
        let described = host.remote_draft(draft.clone()).unwrap();
        assert_eq!(described.model.as_deref(), Some("hal.claude:opus"));
        assert_eq!(described.mode, Some(t::PermissionMode::Plan));
        // Its first message starts it: one new-thread send.
        let send = Effect::Send {
            thread: draft.clone(),
            text: "start here".into(),
            attachments: Vec::new(),
            envelope: Default::default(),
        };
        registry::apply_effects("hal.composer", vec![send], cx);
        let sends = host.remote_sends(draft.clone());
        assert_eq!(sends.len(), 1);
        assert!(sends[0].new_thread);
        // A folder of a server that isn't paired makes no draft.
        registry::apply_effects("hal.sidebar", vec![Effect::NewThread(Some(qualify(B, "/x")))], cx);
        assert_eq!(state.read(cx).active_id(cx), Some(draft.clone()));
        // Before the server's Threads snapshot includes the started thread,
        // thread_presence reports PendingSync rather than Removed so the pane
        // isn't kicked back to a local thread on hand-off.
        cx.global_mut::<crate::computers::Remotes>()
            .acting
            .sends
            .draft_mut(&draft)
            .unwrap()
            .thread = Some("just-started".into());
        assert_eq!(host.thread_presence(qualify(A, "just-started")), h::Existence::PendingSync);
        // Once the server lists it, it's Present — and if a later update drops
        // it, thread_presence reports Removed rather than staying PendingSync.
        let listed = cx.global_mut::<Remotes>().mirror.apply(
            A,
            synced(
                vec![project(SHARED_PATH, &[SHARED_ID, "just-started"])],
                vec![summary("just-started", SHARED_PATH)],
            ),
        );
        tell(listed, cx);
        assert_eq!(host.thread_presence(qualify(A, "just-started")), h::Existence::Present);
        let removed =
            Changes { removed_threads: vec!["just-started".into()], ..Changes::default() };
        let applied = cx.global_mut::<Remotes>().mirror.apply(A, removed);
        tell(applied, cx);
        assert_eq!(host.thread_presence(qualify(A, "just-started")), h::Existence::Removed);
    });
}

/// An answer goes only to a prompt still pending as last heard: a stale one
/// is refused here, with a toast, and nothing is asked of the server.
#[test]
fn a_stale_answer_is_refused() {
    let app = colliding_app();
    app.update(|cx| {
        let answer = Effect::AnswerPermission {
            thread: remote_id(),
            tool: "remote-7".into(),
            allow: true,
            always: false,
        };
        registry::apply_effects("hal.conversation", vec![answer], cx);
        let toasts = cx.global::<crate::plugins::notifications::Notifications>().items();
        assert!(toasts.iter().any(|n| n.source == actions::SOURCE && n.title.contains("waiting")));
    });
}

/// Pins of remote threads are this computer's, by qualified id.
#[test]
fn remote_pins_are_kept_here_by_id() {
    let app = colliding_app();
    app.update(|cx| {
        registry::apply_effects("hal.sidebar", vec![Effect::PinThread(remote_id(), None)], cx);
        let mut host = host(cx);
        assert_eq!(host.remote_pinned(remote_path()), [remote_id()]);
        assert!(
            host.projects().iter().all(|p| p.pinned.is_empty() || !p.pinned.contains(&remote_id()))
        );
        registry::apply_effects("hal.sidebar", vec![Effect::UnpinThread(remote_id())], cx);
        assert!(host.remote_pinned(remote_path()).is_empty());
    });
}

/// Forgetting a computer takes its threads and projects out of the recent
/// list (saved to disk) too; another computer's and local ones stay.
#[test]
fn forgetting_a_computer_drops_it_from_the_recent_list() {
    let app = colliding_app();
    app.update(|cx| {
        let other = format!("thread:{}", qualify("server-b", SHARED_ID));
        let keys = [
            format!("thread:{}", remote_id()),
            format!("project:{}", remote_path()),
            other.clone(),
            format!("thread:{SHARED_ID}"),
        ];
        for key in keys.iter().rev() {
            crate::plugins::recent::visit(key, cx);
        }
        crate::computers::actions::forgotten(A, cx);
        let left = crate::plugins::recent::keys(cx);
        assert_eq!(left, [other, format!("thread:{SHARED_ID}")]);
    });
}

/// Messages this machine itself sent (`mobile:<our device id>`) omit the
/// "From <computer>" sender; messages from other devices or threads keep theirs.
#[test]
fn self_sent_messages_omit_sender_while_other_devices_keep_theirs() {
    let app = colliding_app();
    app.update(|cx| {
        let mut srv = info(A, ServerState::Connected);
        srv.device_id = Some("dev-self".into());
        let mirror = &mut cx.global_mut::<Remotes>().mirror;
        mirror.set_servers(vec![srv]);
        let user_item = |id: u64, ix: u64, reference: &str, name: &str| proto::Item {
            id,
            ix,
            at: Some(0),
            kind: proto::ItemKind::User {
                text: "hi".into(),
                images: Vec::new(),
                sender: Some(name.into()),
                from_other: Some(false),
            },
            meta: Some(Box::new(proto::ItemMeta {
                sender: Some(proto::SenderInfo { reference: reference.into(), name: name.into() }),
                ..Default::default()
            })),
        };
        let items = vec![
            user_item(10, 0, "mobile:dev-self", "My Mac"),
            user_item(11, 1, "mobile:dev-phone", "Pixel 9"),
            user_item(12, 2, "thread:other-thread", "Helper"),
        ];
        mirror.apply(
            A,
            Changes { transcripts: vec![patch(SHARED_ID, true, items, 3)], ..Default::default() },
        );
        let mut host = host(cx);
        assert!(host.item_sender(remote_id(), 10).is_none());
        let phone = host.item_sender(remote_id(), 11).expect("other device keeps sender");
        assert_eq!(phone.reference, "mobile:dev-phone");
        assert_eq!(phone.name, "Pixel 9");
        let peer = host.item_sender(remote_id(), 12).expect("peer thread keeps sender");
        assert_eq!(peer.reference, format!("thread:{}", qualify(A, "other-thread")));
    });
}

/// A mirrored thread's message reads back with the tags its computer sent
/// (an automatic `/compact`'s mark), as a local one does; one from an older
/// host has none, and the local thread with the same id isn't asked.
#[test]
fn a_remote_messages_tags_read_back_as_a_local_ones() {
    let app = colliding_app();
    app.update(|cx| {
        let message = |id: u64, ix: u64, tags: &[(&str, &str)]| proto::Item {
            id,
            ix,
            at: Some(0),
            kind: proto::ItemKind::User {
                text: "/compact".into(),
                images: Vec::new(),
                sender: Some("Compact".into()),
                from_other: Some(true),
            },
            meta: (!tags.is_empty()).then(|| {
                Box::new(proto::ItemMeta {
                    tags: tags.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())).collect(),
                    ..Default::default()
                })
            }),
        };
        let items = vec![message(8, 0, &[("auto-compact", "cache-expiring")]), message(9, 1, &[])];
        let remotes = cx.global_mut::<Remotes>();
        let changes = vec![patch(SHARED_ID, true, items, 2)];
        remotes.mirror.apply(A, Changes { transcripts: changes, ..Default::default() });
        let mut host = host(cx);
        let tags = vec![("auto-compact".to_owned(), "cache-expiring".to_owned())];
        assert_eq!(host.item_meta(remote_id(), 8), tags);
        assert!(host.item_meta(remote_id(), 9).is_empty());
        assert!(host.item_meta(SHARED_ID.into(), 8).is_empty());
    });
}

/// A mirrored thread's divider notice (a move to another account or
/// provider) is marked for the conversation as a local one is; its other
/// notices, and the local thread with the same id, aren't.
#[test]
fn a_remote_divider_notice_is_marked_as_one() {
    let app = colliding_app();
    app.update(|cx| {
        let mut moved = notice(8, 1, "Moved to Claude Code · Work");
        moved.kind = proto::ItemKind::Notice {
            text: "Moved to Claude Code · Work".into(),
            error: false,
            divider: true,
            folder_gone: None,
        };
        let remotes = cx.global_mut::<Remotes>();
        let changes = vec![patch(SHARED_ID, false, vec![moved], 2)];
        remotes.mirror.apply(A, Changes { transcripts: changes, ..Default::default() });
        let mut host = host(cx);
        let divider = vec![(crate::thread::DIVIDER_META.to_owned(), String::new())];
        assert_eq!(host.item_meta(remote_id(), 8), divider);
        assert!(host.item_meta(remote_id(), 7).is_empty());
        assert!(host.item_meta(SHARED_ID.into(), 8).is_empty());
    });
}

/// A mirrored thread's items carry the time their server sent; an item
/// without one, one not held, and the local thread with the same id have
/// none.
#[test]
fn a_remote_items_time_is_what_its_server_sent() {
    let app = colliding_app();
    app.update(|cx| {
        let mut timed = notice(8, 1, "timed");
        timed.at = Some(1_700_000_000);
        let mut untimed = notice(9, 2, "untimed");
        untimed.at = None;
        let remotes = cx.global_mut::<Remotes>();
        let changes = vec![patch(SHARED_ID, false, vec![timed, untimed], 3)];
        remotes.mirror.apply(A, Changes { transcripts: changes, ..Default::default() });
        let mut host = host(cx);
        assert_eq!(host.item_time(remote_id(), 8), Some(1_700_000_000));
        assert_eq!(host.item_time(remote_id(), 9), None);
        assert_eq!(host.item_time(remote_id(), 42), None);
        assert_eq!(host.item_time(SHARED_ID.into(), 8), None);
    });
}

#[test]
#[expect(clippy::significant_drop_tightening, reason = "an entity read, not a lock")]
fn thread_asked_answers_here_and_for_a_synced_computer_only() {
    let app = colliding_app();
    app.update(|cx| {
        let mut host = host(cx);
        let local = app_state::get(cx).read(cx).thread(SHARED_ID, cx).unwrap();
        local.update(cx, |t, _| t.set_asked_for_test(Some(4)));
        let mut remote = summary(SHARED_ID, SHARED_PATH);
        remote.asked = Some(9);
        cx.global_mut::<Remotes>()
            .mirror
            .apply(A, synced(vec![project(SHARED_PATH, &[SHARED_ID])], vec![remote]));
        let ids = vec![
            SHARED_ID.into(),
            remote_id(),
            qualify(B, SHARED_ID),
            "remote:bad".into(),
            "no-such-local".into(),
        ];
        assert_eq!(host.thread_asked(ids.clone()), [Some(4), Some(9), None, None, None]);
        let kinds = |host: &mut HostState| {
            host.thread_activity(ids.clone())
                .into_iter()
                .map(|s| s?.status.map(|v| (v.kind, v.label)))
                .collect::<Vec<_>>()
        };
        let asked = || Some((t::StatusKind::Done, "Asked you".to_string()));
        assert_eq!(kinds(&mut host), [asked(), asked(), None, None, None]);
        assert!(host.thread_question_visible(remote_id()));
        host.set_dismissed_questions(vec![(remote_id(), 9)]);
        registry::apply_effects("hal.sidebar", std::mem::take(&mut host.effects), cx);
        assert_eq!(kinds(&mut host), [asked(), None, None, None, None]);
        assert!(!host.thread_question_visible(remote_id()));
        assert_eq!(host.thread_asked(vec![remote_id()]), [Some(9)]);
        host.set_dismissed_questions(vec![(SHARED_ID.into(), 4)]);
        registry::apply_effects("hal.sidebar", std::mem::take(&mut host.effects), cx);
        assert_eq!(kinds(&mut host), [None, asked(), None, None, None]);
        local.update(cx, |t, _| t.set_asked_for_test(Some(0)));
        assert_eq!(kinds(&mut host), [asked(), asked(), None, None, None]);
        local.update(cx, |t, _| t.set_asked_for_test(None));
        assert_eq!(kinds(&mut host), [None, asked(), None, None, None]);
        // Its computer offline: not known, so none.
        cx.global_mut::<Remotes>().mirror.set_servers(vec![info(A, ServerState::Offline)]);
        assert_eq!(host.thread_asked(vec![remote_id()]), [None]);
        assert!(!host.thread_question_visible(remote_id()));
        assert_eq!(kinds(&mut host), [None, None, None, None, None]);
    });
}

#[test]
fn a_remote_turn_counts_from_the_hosts_start() {
    let idle = summary("t1", "/p");
    assert_eq!(turn_elapsed_ms(&idle, 10_000), None);
    let running = proto::ThreadSummary {
        status: proto::ThreadStatus::Running,
        turn_started_at: Some(4_000),
        ..idle
    };
    assert_eq!(turn_elapsed_ms(&running, 10_000), Some(6_000));
    // The host's clock ahead of this one: 0s, not an underflow.
    assert_eq!(turn_elapsed_ms(&running, 3_000), Some(0));
    // An older host doesn't say when the turn started.
    let old = proto::ThreadSummary { turn_started_at: None, ..running.clone() };
    assert_eq!(turn_elapsed_ms(&old, 10_000), None);
    // A start left over from a finished turn doesn't count.
    let finished = proto::ThreadSummary { status: proto::ThreadStatus::Idle, ..running };
    assert_eq!(turn_elapsed_ms(&finished, 10_000), None);
}

#[test]
fn senders_lose_the_servers_quotes_and_our_replies_name_our_thread() {
    const OURS: &str = "0123456789abcdef0123456789abcdef";
    let shown = |name: &str, reference: &str| {
        let info = proto::SenderInfo { name: name.into(), reference: reference.into() };
        shown_sender(&info, A, Some(OURS)).map(|s| (s.reference, s.name))
    };
    let ours = format!("thread:reply:{OURS}:t-1");
    assert_eq!(
        shown("“Plan on Ada's MacBook Pro”", &ours),
        Some(("thread:t-1".into(), "Plan on Ada's MacBook Pro".into())),
        "our own thread, quotes off"
    );
    let theirs = "thread:reply:ffffffffffffffffffffffffffffffff:t-1";
    assert_eq!(
        shown("“Plan”", theirs).unwrap().0,
        format!("thread:{}", qualify(A, "reply:ffffffffffffffffffffffffffffffff:t-1")),
        "another device's thread stays theirs"
    );
    assert_eq!(
        shown("“Worker”", "thread:t-2"),
        Some((format!("thread:{}", qualify(A, "t-2")), "Worker".into()))
    );
    assert_eq!(shown("“nightly”", "session:nightly").unwrap().1, "nightly");
    assert_eq!(shown("Tasks", "plugin:hal.tasks").unwrap().1, "Tasks");
    assert_eq!(shown("Pixel 9", "mobile:phone").unwrap().1, "Pixel 9");
    assert_eq!(shown("Ada's MacBook Pro", &format!("mobile:{OURS}")), None, "typed here");
}

#[test]
fn a_worker_this_mac_started_there_nests_under_its_local_coordinator() {
    const OURS: &str = "0123456789abcdef0123456789abcdef";
    let parent = |parent: Option<&str>, reports_to: Option<&str>| {
        let s = proto::ThreadSummary {
            parent: parent.map(Into::into),
            reports_to: reports_to.map(Into::into),
            ..crate::computers::mirror::tests::summary("w-1", "/p")
        };
        match super::parent(A, Some(OURS), &s) {
            Some(t::ThreadParent::Thread(id)) => Some(id),
            Some(t::ThreadParent::Plugin(_)) => panic!("a thread's"),
            None => None,
        }
    };
    let ours = format!("reply:{OURS}:t-1");
    assert_eq!(parent(None, Some(&ours)).as_deref(), Some("t-1"), "our coordinator");
    assert_eq!(parent(None, Some("reply:ffffffffffffffffffffffffffffffff:t-1")), None);
    assert_eq!(parent(None, Some("p-1")), None, "a thread there it reports to isn't a parent");
    assert_eq!(parent(None, None), None);
    // Its own parent there wins.
    assert_eq!(parent(Some("p-1"), Some(&ours)), Some(qualify(A, "p-1")));
}

/// A new worker this Mac's thread started there redraws that thread's views
/// (its subthreads), which don't watch the worker's id yet.
#[test]
fn a_new_remote_worker_tells_its_local_coordinators_views() {
    const OURS: &str = "0123456789abcdef0123456789abcdef";
    let app = registry::tests::bare_app();
    app.update(|cx| {
        let mut mirror = Mirror::default();
        let ours = ServerInfo { device_id: Some(OURS.into()), ..info(A, ServerState::Connected) };
        mirror.set_servers(vec![ours]);
        cx.set_global(Remotes { mirror, ..Remotes::default() });
        let watching = |thread: &str| h::Interest {
            topic: Topic::Threads,
            threads: Some(vec![thread.into()]),
            channels: None,
        };
        interests::declare("user.coordinator", &[watching("t-1")], cx);
        interests::declare("user.other", &[watching("t-2")], cx);
        let before = interests::epoch(cx);
        let worker = proto::ThreadSummary {
            reports_to: Some(format!("reply:{OURS}:t-1")),
            ..summary("w-1", "/p")
        };
        let changes = Changes { threads: vec![worker], ..Changes::default() };
        let applied = cx.global_mut::<Remotes>().mirror.apply(A, changes);
        tell(applied, cx);
        assert!(interests::changed_since("user.coordinator", 0, before, cx));
        assert!(!interests::changed_since("user.other", 0, before, cx));
    });
}

/// A thread that goes redraws what shows it (a tab, a row, a badge), though
/// it reports to no thread here: its removal is among the changed threads.
#[test]
fn a_removed_remote_thread_tells_its_own_views() {
    let app = registry::tests::bare_app();
    app.update(|cx| {
        let mut mirror = Mirror::default();
        mirror.set_servers(vec![info(A, ServerState::Connected)]);
        let running =
            proto::ThreadSummary { status: proto::ThreadStatus::Running, ..summary("t-9", "/p") };
        mirror.apply(A, Changes { threads: vec![running], ..Changes::default() });
        cx.set_global(Remotes { mirror, ..Remotes::default() });
        let watching = |topic, thread: String| h::Interest {
            topic,
            threads: (topic == Topic::Threads).then(|| vec![thread]),
            channels: None,
        };
        let id = qualify(A, "t-9");
        interests::declare("user.tab", &[watching(Topic::Threads, id.clone())], cx);
        interests::declare("user.badge", &[watching(Topic::Catalog, id)], cx);
        interests::declare("user.other", &[watching(Topic::Threads, qualify(A, "t-8"))], cx);
        let before = interests::epoch(cx);
        let gone = Changes { removed_threads: vec!["t-9".into()], ..Changes::default() };
        let applied = cx.global_mut::<Remotes>().mirror.apply(A, gone);
        assert!(applied.removed.iter().all(|(_, s)| s.reports_to.is_none()));
        tell(applied, cx);
        assert!(interests::changed_since("user.tab", 0, before, cx));
        assert!(interests::changed_since("user.badge", 0, before, cx));
        assert!(!interests::changed_since("user.other", 0, before, cx));
    });
}

/// A worker that goes (removed, archived, its project dropped) redraws its
/// local coordinator too, though the mirror no longer has its summary: the
/// coordinator's "subthreads working" mark has to clear.
#[test]
fn a_removed_remote_worker_tells_its_local_coordinator() {
    const OURS: &str = "0123456789abcdef0123456789abcdef";
    let app = registry::tests::bare_app();
    app.update(|cx| {
        let mut mirror = Mirror::default();
        let ours = ServerInfo { device_id: Some(OURS.into()), ..info(A, ServerState::Connected) };
        mirror.set_servers(vec![ours]);
        let worker = proto::ThreadSummary {
            status: proto::ThreadStatus::Running,
            reports_to: Some(format!("reply:{OURS}:t-1")),
            ..summary("w-1", "/p")
        };
        mirror.apply(A, Changes { threads: vec![worker], ..Changes::default() });
        cx.set_global(Remotes { mirror, ..Remotes::default() });
        // Its status reads the catalog: that topic, for the coordinator.
        let watching = |thread: &str| h::Interest {
            topic: Topic::Catalog,
            threads: Some(vec![thread.into()]),
            channels: None,
        };
        let threads = |thread: &str| h::Interest {
            topic: Topic::Threads,
            threads: Some(vec![thread.into()]),
            channels: None,
        };
        interests::declare("user.coordinator", &[threads("t-1"), watching("t-1")], cx);
        interests::declare("user.other", &[threads("t-2")], cx);
        let before = interests::epoch(cx);
        let gone = Changes { removed_threads: vec!["w-1".into()], ..Changes::default() };
        let applied = cx.global_mut::<Remotes>().mirror.apply(A, gone);
        assert!(cx.global::<Remotes>().mirror.summary(Remote { server: A, id: "w-1" }).is_none());
        tell(applied, cx);
        assert!(interests::changed_since("user.coordinator", 0, before, cx));
        assert!(!interests::changed_since("user.other", 0, before, cx));
    });
}

// ---- Claude accounts on another computer (#566) ----

const OPUS: &str = "hal.claude:claude-opus-5-5";

fn account(id: &str, name: &str) -> proto::Account {
    proto::Account {
        id: id.into(),
        name: name.into(),
        initials: name.chars().take(1).collect(),
        models: Vec::new(),
    }
}

/// Server A's catalog for the shared folder: Opus (its default) and
/// Codex, on `accounts`.
fn catalog(accounts: &[(&str, &str)], cx: &mut App) {
    let model = |value: &str, default| proto::Model {
        value: value.into(),
        display_name: value.into(),
        description: String::new(),
        provider: String::new(),
        effort_levels: vec!["low".into(), "high".into()],
        default,
        icon: None,
        group: None,
        modes: Vec::new(),
    };
    let accounts = accounts.iter().map(|(id, name)| account(id, name)).collect();
    let models = vec![model(OPUS, true), model("hal.codex:gpt-6", false)];
    // As an older computer sends it: Claude's list only.
    let accounts = proto::ProviderAccounts::catalog(accounts, Vec::new());
    actions::set_catalog(A, SHARED_PATH, models, accounts, cx);
}

/// What server A's list says of the shared thread now.
fn say(change: impl FnOnce(&mut proto::ThreadSummary), cx: &mut App) {
    let mut s = summary(SHARED_ID, SHARED_PATH);
    change(&mut s);
    let applied = cx
        .global_mut::<Remotes>()
        .mirror
        .apply(A, Changes { threads: vec![s], ..Default::default() });
    tell(applied, cx);
}

#[test]
fn a_remote_threads_accounts_come_with_its_models() {
    let app = colliding_app();
    app.update(|cx| {
        let mut host = host(cx);
        // Before the catalog came: none.
        assert!(host.remote_accounts(remote_id()).is_empty());
        catalog(&[("work", "Work"), ("home", "Home")], cx);
        let ids: Vec<String> =
            host.remote_accounts(remote_id()).into_iter().map(|a| a.id).collect();
        assert_eq!(ids, ["work", "home"], "the default first");
        // Under two: nothing to choose.
        catalog(&[("work", "Work")], cx);
        assert!(host.remote_accounts(remote_id()).is_empty());
        assert_eq!(host.remote_models(remote_id()).unwrap().len(), 2);
    });
}

#[test]
fn a_reconnect_asks_again_for_models_and_accounts() {
    let app = colliding_app();
    app.update(|cx| {
        catalog(&[("work", "Work"), ("home", "Home")], cx);
        // A draft made while it was offline: never asked for.
        let other = "/srv/other";
        cx.global_mut::<Remotes>().acting.sends.new_draft(A, other);
        assert!(!actions::catalog_asked(A, other, cx));
        let extra = actions::Extra {
            held: None,
            notifications: Vec::new(),
            withdrawn: Vec::new(),
            details: Vec::new(),
            connected: true,
            archive_changed: false,
        };
        actions::drained(A, extra, &Default::default(), cx);
        // Asked again (an account added meanwhile shows when the answer
        // comes); what came stays until then, so nothing flashes.
        let mut host = host(cx);
        assert_eq!(host.remote_models(remote_id()).unwrap().len(), 2);
        assert_eq!(host.remote_accounts(remote_id()).len(), 2);
        assert!(actions::catalog_asked(A, SHARED_PATH, cx));
        assert!(actions::catalog_asked(A, other, cx), "the draft's folder too");
    });
}

/// `want_models(again)`: a list that came is asked for again, and stays
/// until the answer; a failed answer keeps it.
#[test]
fn asking_again_keeps_the_list_until_the_answer() {
    let app = colliding_app();
    app.update(|cx| {
        catalog(&[("work", "Work"), ("home", "Home")], cx);
        actions::want_models(A, SHARED_PATH, false, cx);
        assert!(!actions::catalog_asked(A, SHARED_PATH, cx), "it came already");
        actions::want_models(A, SHARED_PATH, true, cx);
        assert!(actions::catalog_asked(A, SHARED_PATH, cx));
        assert_eq!(host(cx).remote_accounts(remote_id()).len(), 2);
    });
    // No link here: the answer is "disconnected".
    app.run_until_parked();
    app.update(|cx| {
        assert!(!actions::catalog_asked(A, SHARED_PATH, cx), "answered");
        assert_eq!(host(cx).remote_accounts(remote_id()).len(), 2, "the list stays");
    });
}

#[test]
fn a_remote_threads_account_is_what_its_list_says() {
    let app = colliding_app();
    app.update(|cx| {
        let mut host = host(cx);
        catalog(&[("work", "Work"), ("home", "Home")], cx);
        // No account said (an older computer, or off Claude): none, not a
        // guessed default.
        assert_eq!(host.thread_account(remote_id()), None);
        say(|s| s.account = Some(account("home", "Home")), cx);
        assert_eq!(host.thread_account(remote_id()).as_deref(), Some("home"));
    });
}

/// From an older computer (Claude's list only), an account that names no
/// models offers every Claude model there, and none of another provider's.
#[test]
fn an_older_computers_accounts_offer_every_claude_model() {
    let app = colliding_app();
    app.update(|cx| {
        catalog(&[("work", "Work"), ("home", "Home")], cx);
        let listed = host(cx).remote_accounts(remote_id());
        let by: Vec<_> = listed.iter().map(|a| (a.id.as_str(), a.models.clone())).collect();
        assert_eq!(by, [("work", vec![OPUS.to_owned()]), ("home", vec![OPUS.to_owned()])]);
    });
}

/// A newer computer lists every provider's: the same id under two
/// providers is two accounts, each with its own models, and a thread's
/// account counts only on its own provider.
#[test]
fn the_same_account_id_on_two_providers_is_two_accounts() {
    let app = colliding_app();
    app.update(|cx| {
        let model = |value: &str, default| proto::Model {
            value: value.into(),
            display_name: value.into(),
            description: String::new(),
            provider: String::new(),
            effort_levels: Vec::new(),
            default,
            icon: None,
            group: None,
            modes: Vec::new(),
        };
        let models = vec![model(OPUS, true), model("hal.codex:gpt-6", false)];
        let accounts = vec![
            proto::ProviderAccounts {
                provider: "hal.claude".into(),
                accounts: vec![account("work", "Work"), account("home", "Home")],
            },
            proto::ProviderAccounts {
                provider: "hal.codex".into(),
                accounts: vec![account("spare", "Spare"), account("work", "Codex work")],
            },
            // Under two: nothing to choose.
            proto::ProviderAccounts {
                provider: "hal.antigravity".into(),
                accounts: vec![account("solo", "Solo")],
            },
        ];
        actions::set_catalog(A, SHARED_PATH, models, accounts, cx);
        let listed = host(cx).remote_accounts(remote_id());
        let by: Vec<_> = listed.iter().map(|a| (a.name.as_str(), a.models[0].as_str())).collect();
        assert_eq!(
            by,
            [
                ("Work", OPUS),
                ("Home", OPUS),
                ("Spare", "hal.codex:gpt-6"),
                ("Codex work", "hal.codex:gpt-6")
            ]
        );
        // On Claude's "work": Codex's "work" is another account, so a pick
        // of it is a move there, not a model change on the same account.
        say(
            |s| {
                s.model_id = Some(OPUS.into());
                s.provider_account = Some(account("work", "Work"));
            },
            cx,
        );
        let thread = remote_id();
        assert_eq!(actions::runs_on(&thread, OPUS, cx).as_deref(), Some("work"));
        assert_eq!(actions::runs_on(&thread, "hal.codex:gpt-6", cx), None);
        assert_eq!(host(cx).thread_account(thread.clone()).as_deref(), Some("work"));
        // An older computer's summary: Claude's old field still counts.
        say(
            |s| {
                s.model_id = Some(OPUS.into());
                s.account = Some(account("home", "Home"));
            },
            cx,
        );
        assert_eq!(host(cx).thread_account(thread).as_deref(), Some("home"));
    });
}

/// The phones match `model_id` first: an alias the computer stores still
/// finds its catalog row.
#[test]
fn a_remote_threads_model_is_its_catalog_value_first() {
    let app = colliding_app();
    app.update(|cx| {
        let mut host = host(cx);
        say(
            |s| {
                s.model = Some("hal.claude:opus".into());
                s.model_id = Some(OPUS.into());
            },
            cx,
        );
        assert_eq!(host.thread(remote_id()).unwrap().model.as_deref(), Some(OPUS));
        say(|s| s.model = Some("hal.claude:opus".into()), cx);
        assert_eq!(host.thread(remote_id()).unwrap().model.as_deref(), Some("hal.claude:opus"));
    });
}

/// `set-model-and-account`: one effect, for a remote thread or a local
/// one (whose account is the new model's provider's); an account needs the
/// threads grant.
#[test]
fn set_model_and_account_goes_as_one_choice() {
    let app = colliding_app();
    app.update(|cx| {
        let mut host = host(cx);
        host.set_model_and_account(remote_id(), OPUS.into(), Some("home".into()));
        let want = Effect::SetModelAndAccount {
            thread: remote_id(),
            model: OPUS.into(),
            account: Some("home".into()),
        };
        assert!(matches!(host.effects.as_slice(), [e] if format!("{e:?}") == format!("{want:?}")));
        assert_eq!(route(&want), Route::Remote);
        host.effects.clear();
        host.set_model_and_account(SHARED_ID.into(), OPUS.into(), Some("home".into()));
        assert!(matches!(
            host.effects.as_slice(),
            [Effect::SetModelAndAccount { model: m, account: Some(a), .. }] if a == "home" && m == OPUS
        ));
        host.effects.clear();
        // A third-party plugin without the grant moves no account.
        let mut other = HostState::new(Default::default(), cx as *mut App, None);
        other.plugin_id = "user.mover".into();
        other.source = Some((registry::Origin::User, "mover".into()));
        other.set_model_and_account(remote_id(), OPUS.into(), Some("home".into()));
        assert!(other.effects.is_empty(), "{:?}", other.effects);
        // On that account already, a model change isn't a move: it goes.
        say(|s| s.account = Some(account("home", "Home")), cx);
        other.set_model_and_account(remote_id(), OPUS.into(), Some("home".into()));
        assert!(matches!(other.effects.as_slice(), [Effect::SetModelAndAccount { .. }]));
        other.effects.clear();
        let local = app_state::get(cx).read(cx).thread(SHARED_ID, cx);
        local.unwrap().update(cx, |t, _| t.account = Some("work".into()));
        other.set_model_and_account(SHARED_ID.into(), OPUS.into(), Some("work".into()));
        // Its own account goes along (a no-op there), as after a switch the
        // same id may be another provider's account.
        assert!(
            matches!(other.effects.as_slice(),
                [Effect::SetModelAndAccount { model: m, account: Some(a), .. }] if m == OPUS && a == "work"),
            "{:?}",
            other.effects
        );
        other.effects.clear();
        other.set_model_and_account(SHARED_ID.into(), OPUS.into(), Some("home".into()));
        assert!(other.effects.is_empty(), "{:?}", other.effects);
        // The same id on another provider is another account: a move.
        let local = app_state::get(cx).read(cx).thread(SHARED_ID, cx);
        local.unwrap().update(cx, |t, _| t.provider = Some(crate::agent::CLAUDE.into()));
        other.set_model_and_account(SHARED_ID.into(), "hal.codex:gpt-5.5".into(), Some("work".into()));
        assert!(other.effects.is_empty(), "{:?}", other.effects);
    });
}

/// A draft keeps the picked row; its started thread's account is the
/// computer's to say, in either order of ThreadStarted and its summary.
#[test]
fn a_remote_drafts_account_hands_over_to_its_thread() {
    for summary_first in [false, true] {
        let app = colliding_app();
        app.update(|cx| {
            catalog(&[("work", "Work"), ("home", "Home")], cx);
            registry::apply_effects(
                "hal.sidebar",
                vec![Effect::NewThread(Some(remote_path()))],
                cx,
            );
            let draft = app_state::get(cx).read(cx).active_id(cx).unwrap();
            let pick = Effect::SetModelAndAccount {
                thread: draft.clone(),
                model: OPUS.into(),
                account: Some("home".into()),
            };
            // A plugin without the threads grant may change a draft's model
            // on the default account (Work, the first) it starts on, not
            // move it.
            let mut other = HostState::new(Default::default(), cx as *mut App, None);
            other.plugin_id = "user.mover".into();
            other.source = Some((registry::Origin::User, "mover".into()));
            other.set_model_and_account(draft.clone(), OPUS.into(), Some("work".into()));
            assert!(matches!(other.effects.as_slice(), [Effect::SetModelAndAccount { .. }]));
            other.effects.clear();
            other.set_model_and_account(draft.clone(), OPUS.into(), Some("home".into()));
            assert!(other.effects.is_empty(), "{:?}", other.effects);
            registry::apply_effects("hal.composer", vec![pick], cx);
            let mut host = host(cx);
            assert_eq!(host.thread_account(draft.clone()).as_deref(), Some("home"));
            assert_eq!(host.remote_draft(draft.clone()).unwrap().model.as_deref(), Some(OPUS));
            let started = qualify(A, SHARED_ID);
            let list = |cx: &mut App| say(|s| s.account = Some(account("home", "Home")), cx);
            if summary_first {
                list(cx);
            }
            cx.global_mut::<Remotes>().acting.sends.draft_mut(&draft).unwrap().thread =
                Some(SHARED_ID.into());
            if !summary_first {
                // Its list says no account yet: nothing, not the draft's
                // guess.
                say(|s| s.account = None, cx);
                assert_eq!(host.thread_account(started.clone()), None);
                list(cx);
            }
            assert_eq!(host.thread_account(started).as_deref(), Some("home"));
            // The draft's started: its pair can't change any more.
            let late = Effect::SetModelAndAccount {
                thread: draft.clone(),
                model: "hal.codex:gpt-6".into(),
                account: None,
            };
            registry::apply_effects("hal.composer", vec![late], cx);
            assert_eq!(host.remote_draft(draft.clone()).unwrap().model.as_deref(), Some(OPUS));
            assert_eq!(host.thread_account(draft).as_deref(), Some("home"));
        });
    }
}

/// A remote thread's `/` menu and `@` search ask its computer, by its own
/// id and by the folder's path there; a draft's ask by its project's path.
#[test]
fn the_composer_lists_ask_the_threads_computer() {
    use crate::computers::complete::{CommandList, Want};
    let app = colliding_app();
    app.update(|cx| {
        let draft = cx.global_mut::<Remotes>().acting.sends.new_draft(A, "/srv/other");
        let mut host = host(cx);
        let asked = |host: &mut HostState| match std::mem::take(&mut host.effects).as_slice() {
            [Effect::RemoteComplete(want)] => want.clone(),
            other => panic!("{other:?}"),
        };
        assert!(host.thread_commands(remote_id(), false).is_empty());
        let want = Want::Commands {
            server: A.into(),
            list: CommandList::Thread(SHARED_ID.into()),
            skills: false,
        };
        assert_eq!(asked(&mut host), want);
        assert!(host.thread_commands(draft, true).is_empty());
        let list = CommandList::Draft { cwd: "/srv/other".into(), model: None };
        assert_eq!(asked(&mut host), Want::Commands { server: A.into(), list, skills: true });
        assert!(host.search_files(remote_path(), "ma".into(), 10).is_empty());
        let want = Want::Files { server: A.into(), cwd: SHARED_PATH.into(), query: "ma".into() };
        assert_eq!(asked(&mut host), want);
    });
}

/// A new remote thread, before its first message, moves to another of its
/// computer's projects and picks a new worktree in a git one; what can't
/// apply is refused with the reason.
#[test]
fn a_new_remote_thread_changes_project_and_worktree_before_it_starts() {
    let app = colliding_app();
    app.update(|cx| {
        let notes = proto::Project { git: Some(false), ..project("/srv/notes", &[]) };
        let listed = synced(vec![project(SHARED_PATH, &[SHARED_ID]), notes], Vec::new());
        cx.global_mut::<Remotes>().mirror.apply(A, listed);
        let draft = cx.global_mut::<Remotes>().acting.sends.new_draft(A, SHARED_PATH);
        let mut host = host(cx);
        let draft_of = |cx: &App| cx.global::<Remotes>().acting.sends.draft(&draft).cloned();
        let apply = |host: &mut HostState, cx: &mut App| {
            registry::apply_effects("hal.composer", std::mem::take(&mut host.effects), cx);
        };

        // In a git project: its folder is the checkout, and a new worktree
        // goes with the first message.
        let place = host.thread_location(draft.clone()).unwrap();
        assert_eq!(place.checkout, Some(remote_path()));
        assert!(!place.worktree);
        host.move_to_new_worktree(draft.clone(), "hi".into()).unwrap();
        apply(&mut host, cx);
        assert!(draft_of(cx).unwrap().new_worktree);

        // Another project there: the worktree choice starts over.
        host.move_thread_to_folder(draft.clone(), qualify(A, "/srv/notes")).unwrap();
        apply(&mut host, cx);
        let moved = draft_of(cx).unwrap();
        assert_eq!((moved.project.as_str(), moved.new_worktree), ("/srv/notes", false));
        // Not a git repository: no worktree.
        assert!(host.thread_location(draft.clone()).is_none());
        assert!(host.move_to_new_worktree(draft.clone(), "hi".into()).is_err());

        // Another computer, or a folder that isn't one of its projects.
        let err = host.move_thread_to_folder(draft.clone(), qualify(B, "/srv/notes")).unwrap_err();
        assert!(err.contains("own computer"), "{err}");
        let err = host.move_thread_to_folder(draft.clone(), qualify(A, "/srv/gone")).unwrap_err();
        assert!(err.contains("isn't a project"), "{err}");
        assert!(host.move_thread_to_folder(draft.clone(), "/Users/me/app".into()).is_err());

        // Once its thread started, it stays.
        cx.global_mut::<Remotes>().acting.sends.draft_mut(&draft).unwrap().thread =
            Some("t9".into());
        let err = host.move_thread_to_folder(draft.clone(), remote_path()).unwrap_err();
        assert!(err.contains("has started"), "{err}");
        assert!(host.thread_location(draft.clone()).is_none());
        assert!(host.effects.is_empty());
    });
}
