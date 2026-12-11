//! Approval cards and the app's own notifications for paired devices
//! (#574), end to end through `answer`: ids, a stale answer, two devices
//! answering one card, a card up before the connection, and an older
//! computer that didn't ask for any of it.

use std::collections::HashMap;
use std::sync::mpsc::Receiver;

use futures::channel::mpsc;
use gpui::{AppContext as _, TestAppContext};
use hal_remote_proto::{self as proto, Feature, Mode, Request, Response};

use super::test_resources::TestPairing;
use super::{Conn, Remote, devices, rich, server};
use crate::app_state::{self, AppState};
use crate::plugins::{config::UiConfig, notifications, registry::PluginRegistry, runtime::t};
use crate::processes::grants;

/// Connection 1 is a computer that asked for approvals, 2 an older
/// computer that didn't, 3 a phone.
struct Setup {
    app: TestAppContext,
    out: HashMap<u64, Receiver<server::Out>>,
    _pairing: TestPairing,
}

impl Setup {
    fn new() -> Self {
        let app = TestAppContext::single();
        app.executor().allow_parking();
        let device = TestPairing(
            super::SHARED
                .devices
                .peek()
                .get_or_insert_with(Default::default)
                .add("Ada's MacBook Pro", 0, devices::Kind::Computer)
                .id,
        );
        let mut out = HashMap::new();
        app.update(|cx| {
            let state = cx.new(|cx| AppState::new(None, crate::store::Index::default(), cx));
            cx.set_global(app_state::AppStateHandle(state));
            cx.set_global(UiConfig::default());
            cx.set_global(PluginRegistry::default());
            let (tx, _rx) = mpsc::unbounded();
            let mut remote = Remote::new(tx);
            for (conn, features) in [
                (1, vec![Feature::Computer, Feature::Approvals]),
                (2, vec![Feature::Computer]),
                (3, vec![]),
            ] {
                let (outbox, rx, _) = server::Outbox::detached();
                out.insert(conn, rx);
                remote.conns.insert(
                    conn,
                    Conn::new(
                        server::Via::Lan,
                        device.0.clone(),
                        Mode::Full,
                        rich::Granted::of(&features),
                        outbox,
                    ),
                );
            }
            cx.set_global(remote);
            super::approvals::init(cx);
        });
        Setup { app, out, _pairing: device }
    }

    fn ask(&self, conn: u64, request: Request) -> Result<Response, String> {
        let (done, reply) = std::sync::mpsc::channel();
        self.app
            .spawn(move |mut cx| async move {
                let permit = server::Permit::detached();
                let reply = super::answer(conn, request, &permit, &mut cx).await;
                done.send(reply).expect("the test waits for it");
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

    /// The events connection `conn` was sent since last asked.
    fn events(&self, conn: u64) -> Vec<proto::Event> {
        self.out[&conn]
            .try_iter()
            .filter_map(|out| match out {
                server::Out::Message(text, _) => match serde_json::from_str(&text).ok()? {
                    proto::ServerMessage::Event(event) => Some(event),
                    proto::ServerMessage::Reply { .. } => None,
                },
                _ => None,
            })
            .collect()
    }

    /// The last card list connection `conn` was sent, if any.
    fn cards(&self, conn: u64) -> Option<Vec<proto::Approval>> {
        self.events(conn).into_iter().rev().find_map(|e| match e {
            proto::Event::Approvals { approvals } => Some(approvals),
            _ => None,
        })
    }

    fn ask_disk_log(&self) {
        self.app.update(|cx| grants::request_disk_log(5, cx));
        self.app.run_until_parked();
    }
}

#[test]
fn a_card_reaches_computers_that_asked_and_phones_hear_of_it() {
    let s = Setup::new();
    s.ask_disk_log();
    let cards = s.cards(1).expect("sent to the computer that asked");
    let [card] = cards.as_slice() else { panic!("{cards:?}") };
    assert_eq!(card.title, "Write the app's log to disk?");
    assert!(card.intro.contains("5 minutes"), "{}", card.intro);
    assert!(s.events(2).is_empty(), "an older computer gets nothing new");
    let notices = s.events(3);
    let [proto::Event::Notify(notice)] = notices.as_slice() else { panic!("{notices:?}") };
    assert_eq!(notice.title, card.title);
    assert_eq!(notice.kind, proto::NotificationKind::NeedsInput);

    // Answered from the computer: gone there, and the phone's notice too.
    let answer = Request::AnswerApproval { id: card.id, allow: false };
    assert_eq!(s.ask(1, answer), Ok(Response::Done));
    assert_eq!(s.cards(1), Some(Vec::new()));
    assert!(s.app.update(|cx| !grants::is_disk_log_pending(cx)));
    let withdrawn = s.events(3);
    assert!(matches!(withdrawn.as_slice(), [proto::Event::WithdrawNotify { .. }]), "{withdrawn:?}");
}

#[test]
fn active_mac_approval_clears_send_no_withdraw_to_phones() {
    let s = Setup::new();
    s.app.update(|cx| {
        cx.global_mut::<Remote>().test_input_age = Some(std::time::Duration::from_secs(5));
    });
    for _ in 0..20 {
        s.ask_disk_log();
        let id = s.cards(1).expect("sent to computer")[0].id;
        assert_eq!(s.ask(1, Request::AnswerApproval { id, allow: false }), Ok(Response::Done));
    }
    assert!(
        s.events(3).is_empty(),
        "phone receives 0 Notify and 0 WithdrawNotify over 20 Mac-active approval clears"
    );
}

#[test]
fn a_card_answered_elsewhere_refuses_a_second_answer() {
    let s = Setup::new();
    s.ask_disk_log();
    let id = s.cards(1).unwrap()[0].id;
    // Two devices answer the same card: the first one counts.
    assert_eq!(s.ask(1, Request::AnswerApproval { id, allow: false }), Ok(Response::Done));
    let second = s.ask(1, Request::AnswerApproval { id, allow: true });
    assert!(second.unwrap_err().contains("answered already"));
    assert!(crate::log::disk_until().is_none(), "the late Allow did nothing");

    // Asked again: a new id, so the old card's answer doesn't reach it.
    s.ask_disk_log();
    let again = s.cards(1).unwrap()[0].id;
    assert_ne!(again, id);
    assert!(s.ask(1, Request::AnswerApproval { id, allow: true }).is_err());
    assert!(s.app.update(|cx| grants::is_disk_log_pending(cx)), "still up");
}

#[test]
fn a_computer_that_didnt_ask_is_refused() {
    let s = Setup::new();
    s.ask_disk_log();
    let id = s.app.update(|cx| cx.global::<grants::PendingApprovals>().0[0].id);
    assert!(s.ask(2, Request::AnswerApproval { id, allow: true }).is_err());
    assert!(s.app.update(|cx| grants::is_disk_log_pending(cx)));
}

#[test]
fn a_card_up_before_the_connection_is_sent_on_connect() {
    let s = Setup::new();
    s.ask_disk_log();
    s.events(1);
    let (outbox, rx, _) = server::Outbox::detached();
    s.app.update(|cx| {
        super::welcome(
            &outbox,
            rich::Granted::of(&[Feature::Approvals]),
            super::server::WelcomeRevs::default(),
            cx,
        );
    });
    let sent: Vec<String> = rx
        .try_iter()
        .filter_map(|out| match out {
            server::Out::Message(text, _) => Some(text),
            _ => None,
        })
        .collect();
    assert!(sent.iter().any(|m| m.contains("\"approvals\"") && m.contains("log to disk")));
    // Without the feature: nothing about cards.
    let (outbox, rx, _) = server::Outbox::detached();
    s.app.update(|cx| {
        super::welcome(&outbox, rich::Granted::of(&[]), super::server::WelcomeRevs::default(), cx);
    });
    assert!(rx.try_iter().all(|out| match out {
        server::Out::Message(text, _) => !text.contains("\"approvals\""),
        _ => true,
    }));
}

fn spec(kind: &str, title: &str) -> t::NotificationSpec {
    t::NotificationSpec {
        key: String::new(),
        kind: kind.into(),
        level: t::NotificationLevel::Error,
        title: title.into(),
        body: None,
        open: Some("thread:abc".into()),
        actions: vec![t::NotificationAction { id: "retry".into(), label: "Retry".into() }],
        sticky: false,
    }
}

#[test]
fn app_notifications_go_to_computers_and_act_here() {
    let s = Setup::new();
    s.app.update(|cx| {
        let id = notifications::next_id();
        notifications::notify(id, "hal.schedules", "Schedules", spec("schedule", "Run failed"), cx);
        // A thread's: forwarded as `Notify`, not here.
        let other = notifications::next_id();
        notifications::notify(other, "hal.notifications", "N", spec("thread.finished", "x"), cx);
        // Feedback on something done in this window: stays here.
        let feedback = notifications::next_id();
        notifications::notify(feedback, "hal.sidebar", "S", spec("sidebar.error", "y"), cx);
    });
    s.app.run_until_parked();
    let events = s.events(1);
    let Some(proto::Event::AppNotifications { notifications: list }) = events.last() else {
        panic!("{events:?}")
    };
    let [n] = list.as_slice() else { panic!("{list:?}") };
    assert_eq!(n.title, "Run failed");
    assert_eq!(n.thread.as_deref(), Some("abc"));
    assert_eq!(n.actions[0].id, "retry");
    assert!(s.events(2).is_empty() && s.events(3).is_empty());

    // A button pressed there: taken here, as a click in the window takes
    // it. Pressed again (another device, late): it says so.
    let press = Request::NotificationAction { id: n.id, action: Some("retry".into()) };
    assert_eq!(s.ask(1, press.clone()), Ok(Response::Done));
    let left = s.app.update(|cx| cx.global::<notifications::Notifications>().items().len());
    assert_eq!(left, 2, "the thread's and the window's feedback are left");
    assert!(s.ask(1, press).unwrap_err().contains("handled already"));
    // Dismissing one that's gone did what was asked.
    let dismiss = Request::NotificationAction { id: n.id, action: None };
    assert_eq!(s.ask(1, dismiss), Ok(Response::Done));
}

#[test]
fn a_dismissal_from_the_computer_takes_it_here() {
    let s = Setup::new();
    let id = notifications::next_id();
    s.app.update(|cx| {
        notifications::notify(id, "hal", "Halicarnassus", spec("app.update", "Update ready"), cx);
    });
    s.app.run_until_parked();
    assert!(matches!(s.events(1).last(), Some(proto::Event::AppNotifications { .. })));
    let dismiss = Request::NotificationAction { id, action: None };
    assert_eq!(s.ask(1, dismiss), Ok(Response::Done));
    let left = s.app.update(|cx| cx.global::<notifications::Notifications>().items().len());
    assert_eq!(left, 0);
    let events = s.events(1);
    let Some(proto::Event::AppNotifications { notifications: list }) = events.last() else {
        panic!("{events:?}")
    };
    assert!(list.is_empty(), "the computer hears it went");
}
