//! A paired computer's thread actions here (#570): offered only when it
//! grants them, routed to it, its archive in the sidebar's list, and each
//! failure (an older computer, an offline one, a lost fork answer, a stale
//! archive list) said in a toast.

use std::{path::PathBuf, time::Instant};

use gpui::App;
use hal_remote_client::Changes;
use hal_remote_proto::{self as proto, Feature};

use super::*;
use crate::computers::{
    Remotes, ServerState,
    mirror::{
        Mirror,
        tests::{A, info, notice, patch, project, summary, synced},
    },
    routing::{self, Route},
};
use crate::plugins::{
    registry,
    runtime::{
        Effect, HostState,
        wit::hal::plugin::host::{Host as _, OperationSupport},
    },
};

const PATH: &str = "/srv/project";
const THREAD: &str = "11111111-2222-3333-4444-555555555555";

/// Server A, connected and synced, sharing `THREAD` in `PATH` with item 7
/// held; it granted `features`.
fn app(features: &[Feature]) -> gpui::TestAppContext {
    let app = registry::tests::bare_app();
    app.update(|cx| {
        let mut mirror = Mirror::default();
        mirror.set_servers(vec![info(A, ServerState::Connected)]);
        let mut changes = synced(vec![project(PATH, &[THREAD])], vec![summary(THREAD, PATH)]);
        changes.granted = Some(features.to_vec());
        mirror.apply(A, changes);
        let shown = [((A.to_owned(), THREAD.to_owned()), 1)].into_iter().collect();
        mirror.set_consumers(&shown);
        let mut item = notice(7, 0, "hi");
        item.meta = Some(Box::new(proto::ItemMeta { forkable: true, ..Default::default() }));
        let items = vec![item, notice(8, 1, "no fork here")];
        let transcripts = vec![patch(THREAD, true, items, 2)];
        mirror.apply(A, Changes { transcripts, ..Default::default() });
        cx.set_global(Remotes { mirror, ..Remotes::default() });
    });
    app
}

fn id() -> String {
    qualify(A, THREAD)
}

fn host(cx: &mut App) -> HostState {
    let mut host = HostState::new(Default::default(), cx as *mut App, None);
    host.plugin_id = "hal.sidebar".into();
    host.source = Some((registry::Origin::Builtin, "sidebar".into()));
    host
}

/// What the toasts say so far.
fn toasts(cx: &App) -> String {
    crate::plugins::notifications::describe(cx)
}

fn apply(effect: Effect, app: &gpui::TestAppContext) {
    app.update(|cx| registry::apply_effects("hal.sidebar", vec![effect], cx));
    app.run_until_parked();
}

#[test]
fn actions_are_offered_only_when_the_computer_grants_them() {
    let ops = ["rename", "background", "fork", "stop-task", "send-queued", "move"];
    let older = app(&[]);
    older.update(|cx| {
        for op in ops.iter().chain(&["archive"]) {
            assert_eq!(routing::support(&id(), op, cx), OperationSupport::Unavailable, "{op}");
        }
        // What every computer does stays.
        assert_eq!(routing::support(&id(), "send", cx), OperationSupport::Supported);
    });
    let newer = app(&[Feature::ThreadArchive, Feature::ThreadOps]);
    newer.update(|cx| {
        for op in ops.iter().chain(&["archive"]) {
            assert_eq!(routing::support(&id(), op, cx), OperationSupport::Supported, "{op}");
        }
    });
}

#[test]
fn an_older_computer_says_why_it_cant() {
    let app = app(&[]);
    apply(Effect::RenameThread(id(), "New".into()), &app);
    app.update(|cx| assert!(toasts(cx).contains("That isn't available on"), "{}", toasts(cx)));
}

#[test]
fn an_action_on_a_computer_gone_offline_says_it_failed() {
    // No link to it: the request never goes, and the user hears so.
    let app = app(&[Feature::ThreadOps, Feature::ThreadArchive]);
    apply(Effect::RenameThread(id(), "New".into()), &app);
    apply(Effect::ArchiveThread(id()), &app);
    app.update(|cx| {
        let said = toasts(cx);
        assert!(said.contains("Couldn't rename the thread on"), "{said}");
        assert!(said.contains("Couldn't archive the thread on"), "{said}");
    });
}

#[test]
fn a_fork_whose_answer_was_lost_says_where_to_look() {
    let app = app(&[Feature::ThreadOps]);
    apply(Effect::ForkThread(id()), &app);
    app.update(|cx| {
        let said = toasts(cx);
        assert!(said.contains("Couldn't fork the thread on"), "{said}");
        assert!(said.contains("shows in the list once"), "{said}");
    });
}

#[test]
fn forking_from_a_message_names_the_fork_on_that_computer() {
    let newer = app(&[Feature::ThreadOps]);
    newer.update(|cx| {
        let mut host = host(cx);
        assert!(host.item_forkable(id(), 7));
        assert!(!host.item_forkable(id(), 8));
        let fork = host.fork_thread_at(id(), 7).unwrap();
        let remote = ids::remote(&fork).unwrap();
        assert_eq!(remote.server, A);
        assert!(uuid::Uuid::parse_str(remote.id).is_ok());
        assert!(host.fork_thread_at(id(), 8).is_err());
    });
    // An older computer: no fork button.
    let older = app(&[]);
    older.update(|cx| assert!(!host(cx).item_forkable(id(), 7)));
}

#[test]
fn a_fork_is_gone_to_once_its_computer_lists_it() {
    let app = app(&[Feature::ThreadOps]);
    let fork = "99999999-2222-3333-4444-555555555555";
    app.update(|cx| {
        go_to(qualify(A, fork), cx);
        let state = app_state::get(cx);
        assert_eq!(state.read(cx).remote_active(), None, "not listed yet");
        let changes = Changes { threads: vec![summary(fork, PATH)], ..Default::default() };
        cx.global_mut::<Remotes>().mirror.apply(A, changes);
        listed(&[qualify(A, fork)], cx);
        assert_eq!(state.read(cx).remote_active(), Some(qualify(A, fork).as_str()));
        // One listed much later doesn't move the window.
        let late = qualify(A, "88888888-2222-3333-4444-555555555555");
        let long_ago = Instant::now().checked_sub(GO_TO_WAIT * 2).unwrap();
        cx.global_mut::<Remotes>().acting.ops.go_to = Some((late.clone(), long_ago));
        listed(std::slice::from_ref(&late), cx);
        assert_ne!(state.read(cx).remote_active(), Some(late.as_str()));
        assert!(cx.global::<Remotes>().acting.ops.go_to.is_none());
    });
}

#[test]
fn moves_go_to_that_computer_and_pictures_held_go_with_a_send() {
    let to = qualify(A, "/srv/other");
    assert_eq!(
        routing::route(&Effect::MoveThreadToFolder(id(), PathBuf::from(&to))),
        Route::Remote
    );
    let picture = super::super::images::handle(A, THREAD, &proto::ImageRef("r1".into()));
    let send = Effect::Send {
        thread: id(),
        text: "again".into(),
        attachments: vec![t::Attachment {
            path: picture,
            media_type: String::new(),
            name: "image".into(),
        }],
        envelope: Default::default(),
    };
    assert_eq!(routing::route(&send), Route::Remote);
    // To a local thread, it's still not a file here.
    let Effect::Send { attachments, envelope, text, .. } = send else { unreachable!() };
    let local = Effect::Send { thread: THREAD.into(), text, attachments, envelope };
    assert!(matches!(routing::route(&local), Route::Refused(_)));
    // A folder on another computer for this one's thread: refused there.
    let app = app(&[Feature::ThreadOps]);
    apply(Effect::MoveThreadToFolder(id(), PathBuf::from(qualify("fedcba9876543210", "/x"))), &app);
    app.update(|cx| assert!(toasts(cx).contains("only to a folder on its own computer")));
}

#[test]
fn the_folder_gone_notice_offers_that_computers_choices() {
    for (features, offered) in [(vec![Feature::ThreadOps], true), (vec![], false)] {
        folder_gone_offers(&features, offered);
    }
}

/// What a folder-gone notice offers on a computer granting `features`:
/// `offered`, its two choices, else none (an older one can't move).
fn folder_gone_offers(features: &[Feature], offered: bool) {
    let app = app(features);
    app.update(|cx| {
        let mut item = notice(9, 2, "gone");
        item.kind = proto::ItemKind::Notice {
            text: "gone".into(),
            error: false,
            divider: false,
            folder_gone: Some(proto::FolderGone {
                recreate: Some("fix".into()),
                continue_in: Some("/srv/main".into()),
            }),
        };
        let changes = Changes {
            transcripts: vec![patch(THREAD, false, vec![item], 3)],
            ..Default::default()
        };
        cx.global_mut::<Remotes>().mirror.apply(A, changes);
        let meta = host(cx).item_meta(id(), 9);
        if !offered {
            assert!(meta.is_empty(), "{meta:?}");
            return;
        }
        assert!(meta.contains(&(crate::folder_gone::RECREATE_META.into(), "fix".into())));
        assert!(
            meta.contains(&(crate::folder_gone::CONTINUE_META.into(), qualify(A, "/srv/main")))
        );
    });
}

/// A's archive as listed: `THREAD` at generation 4.
fn archived(app: &gpui::TestAppContext) {
    app.update(|cx| {
        let mut s = summary(THREAD, PATH);
        s.archived_at = Some(5);
        s.archive_gen = Some(4);
        let ops = &mut cx.global_mut::<Remotes>().acting.ops;
        ops.archives.insert(A.into(), vec![s]);
    });
}

#[test]
fn the_archived_list_has_each_computers_threads_by_name() {
    let app = app(&[Feature::ThreadArchive]);
    archived(&app);
    app.update(|cx| {
        // A later one, listed after it there.
        let mut later = summary("77777777-2222-3333-4444-555555555555", PATH);
        later.archived_at = Some(9);
        later.archive_gen = Some(6);
        cx.global_mut::<Remotes>().acting.ops.archives.get_mut(A).unwrap().push(later);
        let list = host(cx).archived_threads();
        assert_eq!(list[0].archived_at, 9);
        let remote = list.iter().find(|a| a.id == id()).unwrap();
        assert_eq!(remote.project, qualify(A, PATH));
        assert_eq!(remote.project_name, "project", "its computer: a chip, from the id");
        assert_eq!(remote.archived_at, 5);
        // With this computer's own, the latest archived first.
        let times: Vec<u64> = list.iter().map(|a| a.archived_at).collect();
        assert!(times.windows(2).all(|w| w[0] >= w[1]), "{times:?}");
        // Forgotten: its archive goes with it.
        forget_server(A, cx);
        assert!(!host(cx).archived_threads().iter().any(|a| a.id == id()));
    });
}

#[test]
fn a_computers_archive_is_news_only_when_it_changed() {
    let app = app(&[Feature::ThreadArchive]);
    app.update(|cx| {
        let told = [channels::ARCHIVE_CHANNEL.to_owned()];
        let answer = |asked: u64, titles: &[&str], cx: &mut App| {
            cx.global_mut::<Remotes>().acting.ops.asked.insert(A.into(), 7);
            let threads = titles.iter().map(|t| {
                let mut s = summary(THREAD, PATH);
                s.title = Some((*t).to_owned());
                s
            });
            archive_listed(A.to_owned(), asked, threads.collect(), cx);
            channels::take_marked(cx)
        };
        // The computers changed first; its list comes on its own, later.
        routing::servers_changed(cx);
        assert_eq!(channels::take_marked(cx), [crate::computers::SERVERS_CHANNEL]);
        assert_eq!(answer(7, &["One"], cx), told);
        assert!(answer(7, &["One"], cx).is_empty(), "the same list, after a reconnect");
        assert!(answer(6, &["Late"], cx).is_empty(), "not the last one asked for");
        assert_eq!(answer(7, &["Two"], cx), told);
        forget_server(A, cx);
        assert_eq!(channels::take_marked(cx), told);
        forget_server(A, cx);
        assert!(channels::take_marked(cx).is_empty(), "had none left");
    });
}

#[test]
fn deleting_from_a_stale_list_is_refused_here() {
    let app = app(&[Feature::ThreadArchive]);
    archived(&app);
    // Restored meanwhile: no longer listed in the archive.
    app.update(|cx| cx.global_mut::<Remotes>().acting.ops.archives.insert(A.into(), Vec::new()));
    apply(Effect::DeleteThread(id()), &app);
    app.update(|cx| {
        assert!(toasts(cx).contains("isn't in that computer's archive"), "{}", toasts(cx));
    });
}

#[test]
fn archiving_the_open_remote_thread_leaves_it() {
    let app = app(&[Feature::ThreadArchive]);
    app.update(|cx| {
        let state = app_state::get(cx);
        state.update(cx, |s, cx| s.select_remote(id(), cx));
        archived_here(id(), cx);
        assert_eq!(state.read(cx).remote_active(), None);
    });
}
