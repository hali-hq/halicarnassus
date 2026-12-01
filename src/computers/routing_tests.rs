use std::path::PathBuf;

use gpui::{App, AppContext as _};

use hal_remote_client::Changes;

use super::*;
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
            t.push_for_test(ItemKind::Notice { text: "local only".into(), error: false });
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
        cx.set_global(Remotes { mirror });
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
        assert!(host.slash_commands(cwd.clone()).is_empty());
        assert!(host.skills(cwd.clone()).is_empty());
        host.import_attachments("composer".into(), vec![file.clone()]);
        // Nothing went on its way: no index, no watch, no files picked up.
        for effect in &host.effects {
            match effect {
                Effect::ImportAttachments(_, paths, _) => assert!(paths.is_empty()),
                Effect::EnsureProject(_) | Effect::Watch(..) => panic!("{effect:?}"),
                _ => {}
            }
        }
        assert!(crate::processes::list(&mut host).is_empty(), "nothing started");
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
    assert!(matches!(route(&Effect::NewPaneThread(Some(remote_path()))), Route::Refused(_)));
    assert_eq!(route(&Effect::NewPaneThread(Some(SHARED_PATH.into()))), Route::Local);
    assert_eq!(route(&Effect::OpenFolder), Route::Local);
    // A folder on another computer for a local thread: refused.
    let moved = Effect::MoveThreadToFolder(SHARED_ID.into(), PathBuf::from(remote_path()));
    assert!(matches!(route(&moved), Route::Refused(_)));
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
        for op in ["send", "interrupt", "answer", "files", "organize", "settings", "fork"] {
            assert_eq!(host.thread_support(remote_id(), op.into()), S::Unavailable, "{op}");
        }
        assert_eq!(host.thread_support(SHARED_ID.into(), "teleport".into()), S::Unavailable);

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
        cx.set_global(Remotes { mirror });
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
