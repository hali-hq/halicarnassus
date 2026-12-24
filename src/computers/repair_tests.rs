//! #420: what was on its way under an earlier pairing stops before anything
//! can go on the new link.

use super::{
    Global_, Remotes, ServerState, actions,
    mirror::{Mirror, ServerInfo},
    model::Computers,
    sends::{Image, State},
};
use futures::channel::mpsc;

const S: &str = "0123456789abcdef";

/// A connected computer with a new thread's message waiting to upload its
/// image; `paired_again`: its pairing has just completed, not handled yet.
/// The send's op.
fn app(paired_again: bool) -> (gpui::TestAppContext, String) {
    let app = gpui::TestAppContext::single();
    let op = app.update(|cx| {
        let mut mirror = Mirror::default();
        mirror.set_servers(vec![ServerInfo {
            id: S.into(),
            name: "B".into(),
            initials: None,
            state: ServerState::Connected,
            device_id: None,
        }]);
        // Its project list came on this connection: a new thread may go.
        let project = hal_remote_proto::Project {
            path: "/p".into(),
            name: "p".into(),
            icon: None,
            threads: Vec::new(),
            git: None,
            projectless: false,
            orchestrate: None,
        };
        let changes =
            hal_remote_client::Changes { projects: Some(vec![project]), ..Default::default() };
        mirror.apply(S, changes);
        let mut remotes = Remotes { mirror, ..Remotes::default() };
        let sends = &mut remotes.acting.sends;
        let draft = sends.new_draft(S, "/p");
        let draft_id = draft.rsplit(':').next().unwrap().to_owned();
        let op = sends.add(S, &draft_id, "start".into(), 1, false, 0).unwrap();
        let image = Image {
            name: "a.png".into(),
            media_type: "image/png".into(),
            bytes: vec![7; 4].into(),
            handle: None,
        };
        sends.read(&op, Ok(vec![image]));
        cx.set_global(remotes);
        let mut model = Computers::default();
        if paired_again {
            model.paired_again_for_test(S);
        }
        let (tx, _) = mpsc::unbounded();
        cx.set_global(Global_ {
            model,
            tx,
            worker: None,
            network: None,
            browser: None,
            watch_failed: false,
        });
        op
    });
    (app, op)
}

fn state(app: &gpui::TestAppContext, op: &str) -> State {
    app.update(|cx| cx.global::<Remotes>().acting.sends.get(op).unwrap().state)
}

/// A pump that comes before the pairing's own handling still stops the
/// old pairing's send first: it never starts uploading on the new link.
#[test]
fn nothing_pumps_on_the_new_link_before_pairing_again_is_handled() {
    let (app, op) = app(true);
    app.update(actions::pump);
    assert_eq!(state(&app, &op), State::Failed);
    app.update(actions::pump);
    assert_eq!(state(&app, &op), State::Failed);
}

/// Without a new pairing, the same pump uploads it.
#[test]
fn without_a_new_pairing_it_goes() {
    let (app, op) = app(false);
    app.update(actions::pump);
    assert_eq!(state(&app, &op), State::Uploading);
}

/// A drop and a reconnect taken in one batch: the mirror's list is the last
/// connection's, so a new thread's image doesn't go up on it, and the
/// upload that failed with the drop goes again once this connection's list
/// comes, with no other reconnect to wake it.
#[test]
fn a_reconnect_in_one_batch_waits_for_its_own_list_then_uploads() {
    let (app, op) = app(false);
    app.update(actions::pump);
    assert_eq!(state(&app, &op), State::Uploading);
    let extra = |connected| actions::Extra {
        archive_changed: false,
        held: None,
        notifications: Vec::new(),
        withdrawn: Vec::new(),
        details: Vec::new(),
        connected,
    };
    app.update(|cx| {
        // The upload fails with the connection; it parks.
        let acting = &mut cx.global_mut::<Remotes>().acting;
        assert!(
            acting
                .sends
                .uploaded(&op, 1, 0, Err(hal_remote_client::Error::Disconnected))
                .is_empty()
        );
        // Dropped and welcomed again before the app took any of it: the
        // link says its list isn't this connection's yet.
        let changes = hal_remote_client::Changes {
            connection: Some(hal_remote_client::Connection::Connected {
                host_name: "B".into(),
                host_version: "1".into(),
            }),
            synced: Some(false),
            ..Default::default()
        };
        let applied = cx.global_mut::<Remotes>().mirror.apply(S, changes);
        actions::drained(S, extra(true), &applied, cx);
    });
    assert_eq!(state(&app, &op), State::Waiting, "not on the last connection's list");
    app.update(|cx| {
        let project = hal_remote_proto::Project {
            path: "/p".into(),
            name: "p".into(),
            icon: None,
            threads: Vec::new(),
            git: None,
            projectless: false,
            orchestrate: None,
        };
        let changes = hal_remote_client::Changes {
            projects: Some(vec![project]),
            synced: Some(true),
            ..Default::default()
        };
        let applied = cx.global_mut::<Remotes>().mirror.apply(S, changes);
        actions::drained(S, extra(false), &applied, cx);
    });
    assert_eq!(state(&app, &op), State::Uploading, "this connection's list wakes it");
}
