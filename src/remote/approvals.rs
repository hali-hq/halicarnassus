//! This app's approval cards and its own notifications, for paired devices
//! (#574). A computer granted [`proto::Feature::Approvals`] gets the cards
//! (in the window's words, [`root::approval_card`]) and the notifications
//! that aren't a thread's, once connected and whenever they change, and
//! answers them as the user: through the code the window's card and toasts
//! run. A phone hears that a card waits, as it hears of a thread's
//! question: only while the user isn't at this computer. A phone that
//! connects after a card came up isn't told of it.

use gpui::{App, Global};
use hal_remote_proto::{self as proto, Request, Response, ServerMessage};

use super::{Conn, Outbox, Remote};
use crate::{
    plugins::{notifications::Notifications, root, runtime::t},
    processes::grants::{self, PendingApprovals},
};

/// What the connections were told last.
#[derive(Default)]
struct Sent {
    approvals: Vec<proto::Approval>,
    notifications: Vec<proto::AppNotification>,
    /// The newest card phones heard of.
    told_phones: u64,
}

impl Global for Sent {}

/// Tell connections when the cards or notifications change.
pub(super) fn init(cx: &mut App) {
    cx.observe_global::<PendingApprovals>(changed).detach();
    cx.observe_global::<Notifications>(changed).detach();
}

/// The cards waiting, oldest first.
fn approvals(cx: &App) -> Vec<proto::Approval> {
    let Some(pending) = cx.try_global::<PendingApprovals>() else { return Vec::new() };
    pending.0.iter().map(|p| root::approval_card(p.id, &p.question)).collect()
}

/// The kinds of this app's notifications paired computers hear of: about
/// the app itself, not feedback on something done in its window. A failed
/// schedule, an update offered or failed, a new model.
const FORWARDED: [&str; 3] = ["schedule", "app.update", "models.new"];

/// This app's own notifications of the [`FORWARDED`] kinds not handled
/// yet, except one the user saw as it came. Never a thread's: those go as
/// [`proto::Event::Notify`].
fn app_notifications(cx: &App) -> Vec<proto::AppNotification> {
    let Some(notifications) = cx.try_global::<Notifications>() else { return Vec::new() };
    notifications.items().iter().filter(|n| forwarded(n)).map(convert).collect()
}

fn forwarded(n: &t::Notification) -> bool {
    !n.quiet
        && FORWARDED.contains(&n.kind.as_str())
        && !n.source.starts_with(crate::computers::ids::PREFIX)
}

fn convert(n: &t::Notification) -> proto::AppNotification {
    proto::AppNotification {
        id: n.id,
        level: match n.level {
            t::NotificationLevel::Info => proto::ToastLevel::Info,
            t::NotificationLevel::Success => proto::ToastLevel::Success,
            t::NotificationLevel::Warning => proto::ToastLevel::Warning,
            t::NotificationLevel::Error => proto::ToastLevel::Error,
        },
        title: n.title.clone(),
        body: n.body.clone(),
        thread: (n.open.as_deref())
            .and_then(|r| r.strip_prefix("thread:"))
            .filter(|id| !id.starts_with(crate::computers::ids::PREFIX))
            .map(str::to_owned),
        actions: (n.actions.iter())
            .map(|a| proto::NotificationButton { id: a.id.clone(), label: a.label.clone() })
            .collect(),
        sticky: n.sticky,
    }
}

/// A connection granted the feature joined: what's up now.
pub(super) fn welcome(out: &Outbox, cx: &App) {
    out.send(&ServerMessage::Event(proto::Event::Approvals { approvals: approvals(cx) }));
    let notifications = app_notifications(cx);
    out.send(&ServerMessage::Event(proto::Event::AppNotifications { notifications }));
}

/// The cards or notifications may have changed: tell the connections what
/// did.
fn changed(cx: &mut App) {
    if !cx.has_global::<Remote>() {
        return;
    }
    let approvals = approvals(cx);
    let notifications = app_notifications(cx);
    let sent = cx.default_global::<Sent>();
    let new_cards = approvals != sent.approvals;
    let new_notifications = notifications != sent.notifications;
    if !new_cards && !new_notifications {
        return;
    }
    let told = sent.told_phones;
    let newest = approvals.iter().map(|a| a.id).max().unwrap_or(told).max(told);
    let fresh: Vec<&proto::Approval> = approvals.iter().filter(|a| a.id > told).collect();
    let conns = &cx.global::<Remote>().conns;
    let granted = || conns.values().filter(|c| c.granted.approvals);
    let away = super::should_notify_phone(
        crate::plugins::screen::mac_input_age(cx),
        super::convert::TurnFrom::Here,
    );
    if new_cards {
        let event = ServerMessage::Event(proto::Event::Approvals { approvals: approvals.clone() });
        granted().for_each(|c| c.out.send(&event));
        let fresh = if away { fresh } else { Vec::new() };
        if conns.values().any(is_phone) {
            // Never looked up here: the first lookup runs a process.
            let host = super::server::host_name_if_known();
            for message in phone_notices(&fresh, approvals.is_empty(), host.as_deref()) {
                conns.values().filter(|c| is_phone(c)).for_each(|c| c.out.send(&message));
            }
        }
    }
    if new_notifications {
        let event = ServerMessage::Event(proto::Event::AppNotifications {
            notifications: notifications.clone(),
        });
        granted().for_each(|c| c.out.send(&event));
    }
    let sent = cx.global_mut::<Sent>();
    sent.approvals = approvals;
    sent.notifications = notifications;
    sent.told_phones = newest;
}

/// A phone, not another computer: it can't answer a card yet, only hear
/// that one waits.
fn is_phone(conn: &Conn) -> bool {
    !conn.granted.computer
}

/// What phones hear: a notice for each new card (`fresh`), or once none
/// is left, that the notice is out of date. `host`: this computer's name,
/// if it's known. Not about a thread: [`PHONE_THREAD`].
fn phone_notices(
    fresh: &[&proto::Approval],
    none_left: bool,
    host: Option<&str>,
) -> Vec<ServerMessage> {
    if none_left {
        let thread = PHONE_THREAD.to_owned();
        return vec![ServerMessage::Event(proto::Event::WithdrawNotify { thread })];
    }
    (fresh.iter())
        .map(|card| {
            ServerMessage::Event(proto::Event::Notify(proto::Notification {
                thread: PHONE_THREAD.to_owned(),
                kind: proto::NotificationKind::NeedsInput,
                title: card.title.clone(),
                body: match host {
                    Some(host) => format!("Waiting for your answer on {host}."),
                    None => "Waiting for your answer on this computer.".to_owned(),
                },
            }))
        })
        .collect()
}

/// The thread a phone's approval notice names: none. Android ignores a
/// tap on it with an empty thread; iOS opens a thread view with no thread.
const PHONE_THREAD: &str = "";

/// [`Request::AnswerApproval`] and [`Request::NotificationAction`], from
/// a connection granted the feature.
pub(super) fn request(request: Request, cx: &mut App) -> Result<Response, String> {
    match request {
        Request::AnswerApproval { id, allow } => grants::answer_pending(id, allow, cx)?,
        Request::NotificationAction { id, action } => {
            let present = cx
                .try_global::<Notifications>()
                .is_some_and(|n| n.items().iter().any(|n| n.id == id));
            // Dismissing one that's gone already did what was asked.
            if !present && action.is_none() {
                return Ok(Response::Done);
            }
            if !present {
                return Err("That notification was handled already.".into());
            }
            match action {
                Some(action) => crate::plugins::notifications::activate(id, Some(action), cx),
                None => crate::plugins::notifications::dismiss(id, cx),
            }
        }
        _ => return Err("Not a request about approvals.".into()),
    }
    Ok(Response::Done)
}
