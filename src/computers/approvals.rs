//! A paired computer's approval cards and its own notifications (#574),
//! shown here as it sends them ([`proto::Feature::Approvals`]). Answers go
//! back to it as the user's: the card runs there, through the code its own
//! window runs. Its notifications show as this app's toasts, with the
//! computer's mark (their source is [`source`]), and a click or a button
//! goes back to it with its own notification id: never to this app's list.

use std::collections::{BTreeMap, HashMap, HashSet};

use gpui::{App, Global};
use hal_remote_proto::{self as proto, Request};

use super::{
    actions::{ask, server_name, tell, toast},
    ids::qualify,
};
use crate::plugins::{notifications, runtime::t};

/// Each paired computer's cards. The root draws the first: it's changed
/// only when what it draws does.
#[derive(Default)]
pub struct Cards {
    /// Its cards waiting, oldest first, by server id.
    cards: BTreeMap<String, Vec<proto::Approval>>,
    /// Cards answered here, by server and id, kept off the screen until
    /// the computer's next list says what's still up (or the answer fails).
    answering: HashSet<(String, u64)>,
}

impl Global for Cards {}

/// Each paired computer's notifications shown here (by its ids), so a
/// list sent again (after a reconnect, or for another change) shows none
/// twice. Apart from [`Cards`], which the root watches.
#[derive(Default)]
struct Shown(HashMap<String, Vec<u64>>);

impl Global for Shown {}
#[cfg(test)]
impl Cards {
    pub fn cards_of(&self, server: &str) -> Option<&Vec<proto::Approval>> {
        self.cards.get(server)
    }
}

/// What this app's notifications from computer `server` come from: its
/// toast plugin draws the computer's mark for it.
pub fn source(server: &str) -> String {
    qualify(server, "app")
}

/// Computer `server` sent its cards (`approvals`) or notifications, or the
/// connection went (`lost`: its cards can't be answered until it's back,
/// when it sends them again).
pub fn apply(
    server: &str,
    approvals: Option<Vec<proto::Approval>>,
    app_notifications: Option<Vec<proto::AppNotification>>,
    lost: bool,
    cx: &mut App,
) {
    let approvals = approvals.or_else(|| lost.then(Vec::new));
    if let Some(approvals) = approvals {
        let now = cx.try_global::<Cards>();
        let had = now.and_then(|c| c.cards.get(server));
        let answering = now.is_some_and(|c| c.answering.iter().any(|(s, _)| s == server));
        if answering || had.map_or(!approvals.is_empty(), |had| *had != approvals) {
            let cards = cx.default_global::<Cards>();
            cards.answering.retain(|(s, _)| s != server);
            if approvals.is_empty() {
                cards.cards.remove(server);
            } else {
                cards.cards.insert(server.to_owned(), approvals);
            }
        }
    }
    if let Some(list) = app_notifications {
        show(server, list, cx);
    }
}

/// Show what's new in computer `server`'s notifications `list`, and take
/// back what's gone from it.
fn show(server: &str, list: Vec<proto::AppNotification>, cx: &mut App) {
    let shown = cx.default_global::<Shown>().0.remove(server).unwrap_or_default();
    let source = source(server);
    for gone in shown.iter().filter(|id| !list.iter().any(|n| n.id == **id)) {
        notifications::withdraw(&source, &gone.to_string(), cx);
    }
    let name = server_name(server, cx);
    let mut now = Vec::with_capacity(list.len());
    for n in list {
        now.push(n.id);
        if shown.contains(&n.id) {
            continue;
        }
        let spec = t::NotificationSpec {
            key: n.id.to_string(),
            kind: "remote.app".into(),
            level: level(n.level),
            title: n.title,
            body: n.body,
            open: n.thread.map(|thread| format!("thread:{}", qualify(server, &thread))),
            actions: (n.actions.into_iter())
                .map(|a| t::NotificationAction { id: a.id, label: a.label })
                .collect(),
            sticky: n.sticky,
        };
        notifications::notify(notifications::next_id(), &source, &name, spec, cx);
    }
    if !now.is_empty() {
        cx.default_global::<Shown>().0.insert(server.to_owned(), now);
    }
}

/// A toast's level as this app has it.
pub fn level(level: proto::ToastLevel) -> t::NotificationLevel {
    match level {
        proto::ToastLevel::Success => t::NotificationLevel::Success,
        proto::ToastLevel::Warning => t::NotificationLevel::Warning,
        proto::ToastLevel::Error => t::NotificationLevel::Error,
        proto::ToastLevel::Info | proto::ToastLevel::Unknown => t::NotificationLevel::Info,
    }
}

/// The first card a paired computer waits on, and whose it is.
pub fn first(cx: &App) -> Option<(String, proto::Approval)> {
    let cards = cx.try_global::<Cards>()?;
    cards.cards.iter().find_map(|(server, list)| {
        let card = list.iter().find(|c| !cards.answering.contains(&(server.clone(), c.id)))?;
        Some((server.clone(), card.clone()))
    })
}

/// The user answered computer `server`'s card `id`. It goes from the
/// screen at once; the computer's next list says what's still up there.
/// If the answer fails (the card was answered there already, or on
/// another device, or the connection dropped), the user is told why, and
/// a card still up comes back.
pub fn answer(server: &str, id: u64, allow: bool, cx: &mut App) {
    let key = (server.to_owned(), id);
    cx.default_global::<Cards>().answering.insert(key.clone());
    let request = Request::AnswerApproval { id, allow };
    #[cfg(test)]
    sent::record(server, &request);
    ask(
        server,
        request,
        None,
        move |result, cx| {
            let Err(error) = result else { return };
            if cx.try_global::<Cards>().is_some_and(|c| c.answering.contains(&key)) {
                cx.global_mut::<Cards>().answering.remove(&key);
            }
            let name = server_name(&key.0, cx);
            let title = format!("Couldn't answer the question on {name}");
            toast(&key.0, title, Some(error.to_string()), cx);
        },
        cx,
    );
}

/// The user clicked, acted on (`action`) or dismissed notification `key`
/// of `source`. Whether it was a paired computer's (and so went back to
/// it); otherwise it's this app's to handle.
pub fn acted(source: &str, key: &str, action: Option<String>, cx: &mut App) -> bool {
    let Some(remote) = super::ids::remote(source).filter(|r| r.id == "app") else {
        return false;
    };
    let Ok(id) = key.parse() else { return true };
    let server = remote.server.to_owned();
    let request = Request::NotificationAction { id, action };
    #[cfg(test)]
    sent::record(&server, &request);
    tell(&server, request, "act on the notification", cx);
    true
}

/// What was sent to paired computers from here, for tests.
#[cfg(test)]
pub mod sent {
    use std::cell::RefCell;

    use hal_remote_proto::Request;

    thread_local! {
        static SENT: RefCell<Vec<(String, Request)>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn record(server: &str, request: &Request) {
        SENT.with_borrow_mut(|sent| sent.push((server.to_owned(), request.clone())));
    }

    /// What was sent since the last take, by server.
    pub fn take() -> Vec<(String, Request)> {
        SENT.take()
    }
}
