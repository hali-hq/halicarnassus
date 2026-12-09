//! A paired computer's approval cards and notifications as this app keeps
//! and shows them (#574): the first card on top, cards gone with the
//! connection, notifications shown once each and taken back with theirs.

use gpui::TestAppContext;
use hal_remote_proto as proto;

use super::approvals::{self, Cards};
use crate::plugins::{
    config::UiConfig,
    notifications::{self, Notifications},
    registry::PluginRegistry,
};

const SERVER: &str = "0123456789abcdef";

fn app() -> TestAppContext {
    let app = TestAppContext::single();
    app.update(|cx| {
        cx.set_global(UiConfig::default());
        cx.set_global(PluginRegistry::default());
    });
    app
}

fn card(id: u64) -> proto::Approval {
    proto::Approval { id, title: format!("Card {id}"), ..Default::default() }
}

fn note(id: u64) -> proto::AppNotification {
    proto::AppNotification {
        id,
        title: format!("Note {id}"),
        thread: Some("t1".into()),
        actions: vec![proto::NotificationButton { id: "install".into(), label: "Install".into() }],
        ..Default::default()
    }
}

fn shown(app: &mut TestAppContext) -> Vec<(String, String, Option<String>)> {
    app.update(|cx| {
        cx.try_global::<Notifications>()
            .map(|n| {
                n.items()
                    .iter()
                    .map(|n| (n.source.clone(), n.title.clone(), n.open.clone()))
                    .collect()
            })
            .unwrap_or_default()
    })
}

#[test]
fn the_first_card_shows_until_the_connection_goes() {
    let app = app();
    app.update(|cx| {
        assert!(approvals::first(cx).is_none());
        approvals::apply(SERVER, Some(vec![card(4), card(7)]), None, false, cx);
        assert_eq!(approvals::first(cx).map(|(s, c)| (s, c.id)), Some((SERVER.into(), 4)));
        // A list with no card news (notifications only) keeps them.
        approvals::apply(SERVER, None, Some(Vec::new()), false, cx);
        assert_eq!(approvals::first(cx).map(|(_, c)| c.id), Some(4));
        // Gone with the connection: it sends them again once it's back.
        approvals::apply(SERVER, None, None, true, cx);
        assert!(approvals::first(cx).is_none());
        assert!(cx.global::<Cards>().cards_of(SERVER).is_none());
    });
}

#[test]
fn answering_while_disconnected_says_so() {
    let mut app = app();
    app.update(|cx| {
        approvals::apply(SERVER, Some(vec![card(4)]), None, false, cx);
        approvals::answer(SERVER, 4, true, cx);
        assert!(approvals::first(cx).is_none(), "off the screen at once");
    });
    app.run_until_parked();
    // The answer failed: the card is still up there, so it's back here.
    app.update(|cx| assert_eq!(approvals::first(cx).map(|(_, c)| c.id), Some(4)));
    let toasts = shown(&mut app);
    assert!(
        toasts.iter().any(|(_, title, _)| title.starts_with("Couldn't answer the question")),
        "{toasts:?}"
    );
}

#[test]
fn notifications_show_once_and_go_with_theirs() {
    let mut app = app();
    let source = approvals::source(SERVER);
    app.update(|cx| approvals::apply(SERVER, None, Some(vec![note(1), note(2)]), false, cx));
    let first = shown(&mut app);
    assert_eq!(first.len(), 2);
    assert!(first.iter().all(|(s, _, _)| *s == source));
    assert_eq!(first[0].2.as_deref(), Some(format!("thread:remote:{SERVER}:t1").as_str()));
    // Sent again (a reconnect): nothing shows twice.
    app.update(|cx| approvals::apply(SERVER, None, Some(vec![note(1), note(2)]), true, cx));
    assert_eq!(shown(&mut app).len(), 2);
    // Handled there: taken back here.
    app.update(|cx| approvals::apply(SERVER, None, Some(vec![note(2)]), false, cx));
    let left = shown(&mut app);
    assert_eq!(left.iter().map(|(_, t, _)| t.as_str()).collect::<Vec<_>>(), ["Note 2"]);
}

#[test]
fn only_a_paired_computers_notifications_go_back_to_it() {
    let app = app();
    app.update(|cx| {
        assert!(!approvals::acted(notifications::HAL, "1", None, cx));
        assert!(!approvals::acted(&super::ids::qualify(SERVER, "panels"), "1", None, cx));
        assert!(approvals::acted(&approvals::source(SERVER), "1", Some("install".into()), cx));
    });
}

#[test]
fn this_apps_own_card_shows_before_a_computers() {
    let app = app();
    app.update(|cx| {
        approvals::apply(SERVER, Some(vec![card(4)]), None, false, cx);
        let top = crate::plugins::root::top_approval(cx).map(|(c, from, _)| (c.id, from.is_some()));
        assert_eq!(top, Some((4, true)), "the computer's, with its chip");
        crate::processes::grants::request_disk_log(5, cx);
        let top = crate::plugins::root::top_approval(cx).map(|(c, from, _)| (c.title, from));
        assert_eq!(top, Some(("Write the app's log to disk?".to_owned(), None)));
    });
}

#[test]
fn the_cards_allow_sends_the_answer_to_its_computer_and_closes_it() {
    let app = app();
    approvals::sent::take();
    app.update(|cx| {
        approvals::apply(SERVER, Some(vec![card(4), card(5)]), None, false, cx);
        // What the card's Allow button runs (the root's card).
        let (shown, from, answer) = crate::plugins::root::top_approval(cx).unwrap();
        assert_eq!((shown.id, from.is_some()), (4, true));
        answer(true, cx);
        assert_eq!(
            approvals::sent::take(),
            [(SERVER.to_owned(), proto::Request::AnswerApproval { id: 4, allow: true })]
        );
        // Closed at once: the next card shows.
        assert_eq!(approvals::first(cx).map(|(_, c)| c.id), Some(5));
        // The computer's next list confirms it.
        approvals::apply(SERVER, Some(vec![card(5)]), None, false, cx);
        assert_eq!(approvals::first(cx).map(|(_, c)| c.id), Some(5));
    });
}

#[test]
fn a_toasts_button_goes_to_its_computer_with_its_id() {
    let mut app = app();
    approvals::sent::take();
    app.update(|cx| approvals::apply(SERVER, None, Some(vec![note(42)]), false, cx));
    let local = app.update(|cx| cx.global::<Notifications>().items()[0].id);
    app.update(|cx| notifications::activate(local, Some("install".into()), cx));
    app.run_until_parked();
    let sent = approvals::sent::take();
    assert_eq!(
        sent,
        [(
            SERVER.to_owned(),
            proto::Request::NotificationAction { id: 42, action: Some("install".into()) }
        )]
    );
    // Dismissed here: dismissed there too.
    app.update(|cx| approvals::apply(SERVER, None, Some(vec![note(42), note(43)]), false, cx));
    let other = app.update(|cx| {
        cx.global::<Notifications>().items().iter().find(|n| n.key == "43").unwrap().id
    });
    app.update(|cx| notifications::dismiss(other, cx));
    let sent = approvals::sent::take();
    assert_eq!(
        sent,
        [(SERVER.to_owned(), proto::Request::NotificationAction { id: 43, action: None })]
    );
    assert!(shown(&mut app).iter().all(|(_, t, _)| t != "Note 43"));
}
