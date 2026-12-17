//! `hal` commands a paired computer's agents run here ([`Request::Hal`]),
//! and replies from threads here back to the threads there that wrote
//! ([`proto::Event::ThreadMessage`]). See
//! `docs/design/agents-on-remote-threads.md`.
//!
//! [`Request::Hal`]: hal_remote_proto::Request::Hal

use std::collections::HashMap;
use std::path::PathBuf;

use futures::channel::oneshot;
use futures::future::{self, Either};
use gpui::{App, AsyncApp};
use hal_remote_proto::{self as proto, FromThread, Mode, Response, ServerMessage};

use super::{Remote, SHARED, devices};
use crate::plugins::cli_thread::RemoteCaller;

/// Forwarded commands one connection may have running at once. Below its
/// requests under way (`server::MAX_IN_FLIGHT`, 16), so long waits leave
/// room for an interrupt or a [`proto::Request::ThreadMessageResult`].
const MAX_RUNNING: usize = 8;

/// What's under way, kept in [`Remote`].
#[derive(Default)]
pub(super) struct Hal {
    /// Each connection's commands running, by a number of their own: the
    /// sender's drop (the connection closing) ends a command's wait.
    running: HashMap<u64, HashMap<u64, oneshot::Sender<()>>>,
    next: u64,
    /// Desktop pane requests waiting for a result on their own connection.
    panes: HashMap<String, (u64, oneshot::Sender<Result<String, String>>)>,
    /// Messages sent back and not answered yet, by op: their connection,
    /// and who waits for the answer.
    replies: HashMap<String, (u64, oneshot::Sender<Option<String>>)>,
}

impl Hal {
    /// Connection `conn` went: its commands stop waiting, and replies on
    /// their way have no answer coming.
    pub(super) fn closed(&mut self, conn: u64) {
        self.running.remove(&conn);
        self.panes.retain(|_, (c, _)| *c != conn);
        self.replies.retain(|_, (c, _)| *c != conn);
    }
}

/// The name device `device` paired with, or what to call it without one.
fn device_name(device: &str) -> String {
    SHARED
        .devices
        .peek()
        .as_ref()
        .and_then(|d| d.name(device))
        .unwrap_or_else(|| "another computer".to_owned())
}

/// [`proto::Request::Hal`] from connection `conn`: run it as this app's
/// `hal` would, for that computer's thread `from`, until it's done or the
/// connection closes.
pub(super) async fn run(
    conn: u64,
    args: Vec<String>,
    from: Option<FromThread>,
    cwd: Option<String>,
    cx: &mut AsyncApp,
) -> Result<Response, String> {
    let cwd = cwd.map(PathBuf::from).unwrap_or_default();
    if !cwd.as_os_str().is_empty() && !cwd.is_absolute() {
        return Err("The folder must be an absolute path on this computer.".into());
    }
    let (stop, stopped) = oneshot::channel::<()>();
    let (device, number) = cx.update(|cx| {
        let remote = cx.global_mut::<Remote>();
        let found = remote.conns.get(&conn).ok_or("This connection is closing.")?;
        if !found.granted.hal {
            return Err("This connection can't run `hal` commands here.".to_owned());
        }
        let device = found.device.clone();
        let running = remote.hal.running.entry(conn).or_default();
        if running.len() >= MAX_RUNNING {
            return Err(format!(
                "{MAX_RUNNING} `hal` commands from that computer are running here already: wait \
                 for one to end."
            ));
        }
        let number = remote.hal.next;
        remote.hal.next += 1;
        running.insert(number, stop);
        Ok((device, number))
    })?;
    let mac_id = SHARED.paths.lock().unwrap_or_else(|e| e.into_inner()).mac_id.clone();
    let caller = RemoteCaller { device_name: device_name(&device), device, from, server: mac_id };
    let done = {
        let command = crate::plugins::cli::run_forwarded(&args, &cwd, &caller, cx);
        futures::pin_mut!(command);
        match future::select(command, stopped).await {
            Either::Left((done, _)) => Some(done),
            // The connection closed: nobody to answer (the thread waited on
            // goes on).
            Either::Right(_) => None,
        }
    };
    cx.update(|cx| {
        if let Some(running) = cx.global_mut::<Remote>().hal.running.get_mut(&conn) {
            running.remove(&number);
        }
    });
    let (ok, output) = done.ok_or("This connection closed.")?;
    Ok(Response::HalOutput { ok, output })
}

/// [`proto::Request::ThreadMessageResult`] from connection `conn`: tell
/// whoever sent message `op` there.
pub(super) fn result(conn: u64, op: &str, error: Option<String>, cx: &mut App) {
    let replies = &mut cx.global_mut::<Remote>().hal.replies;
    let Some((op, (c, answer))) = replies.remove_entry(op) else { return };
    if c == conn {
        // Whoever sent it stopped waiting: nothing to tell.
        let _ = answer.send(error);
    } else {
        // Another connection's message of the same id.
        replies.insert(op, (c, answer));
    }
}

/// Send `text` from thread `from` here to thread `thread` of paired device
/// `device`, which wrote here (`hal thread send reply:…`). Its answer comes
/// on the receiver: `None` delivered, `Some` why not. The receiver is
/// cancelled if the connection closes first: the outcome is unknown. Fails
/// at once if that device isn't connected; nothing is held.
pub fn thread_message(
    device: &str,
    thread: &str,
    text: String,
    queue: bool,
    from: FromThread,
    cx: &mut App,
) -> Result<oneshot::Receiver<Option<String>>, String> {
    let name = device_name(device);
    if !cx.has_global::<Remote>() {
        return Err(format!("{name} isn't connected."));
    }
    let remote = cx.global_mut::<Remote>();
    let mut conns = remote.conns.iter().filter(|(_, c)| c.device == device && c.mode == Mode::Full);
    let Some((&conn, found)) = conns.clone().find(|(_, c)| c.granted.hal) else {
        return Err(if conns.next().is_some() {
            format!("{name}'s Halicarnassus needs updating to take replies.")
        } else {
            format!("{name} isn't connected.")
        });
    };
    let op = devices::random_hex(16);
    let message = proto::Event::ThreadMessage {
        op: op.clone(),
        thread: thread.to_owned(),
        text,
        queue,
        from,
    };
    found.out.send(&ServerMessage::Event(message));
    let (answer, answered) = oneshot::channel();
    remote.hal.replies.insert(op, (conn, answer));
    Ok(answered)
}

pub(super) fn pane_result(conn: u64, op: &str, result: Result<String, String>, cx: &mut App) {
    let panes = &mut cx.global_mut::<Remote>().hal.panes;
    if let Some((key, (c, tx))) = panes.remove_entry(op) {
        if c == conn {
            tx.send(result).ok();
        } else {
            panes.insert(key, (c, tx));
        }
    }
}

/// One attempt on the latest connection. Never replay a placement on reconnect.
pub async fn pane_request(
    device: &str,
    thread: &str,
    args: Vec<String>,
    check: bool,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let name = device_name(device);
    let op = devices::random_hex(16);
    let rx = cx.update(|cx| {
        let remote = cx.try_global::<Remote>().ok_or_else(|| format!("{name} isn't connected."))?;
        let (&conn, found) = remote
            .conns
            .iter()
            .filter(|(_, c)| c.device == device && c.mode == Mode::Full)
            .max_by_key(|(id, _)| *id)
            .ok_or_else(|| format!("{name} isn't connected."))?;
        if !found.granted.panes {
            return Err(format!("Update {name} to support remote pane requests."));
        }
        let project = remote.sent_threads.get(thread).map(|s| s.project.clone());
        if !check && let Some(reference) = args.first() {
            // Creation and placement can precede the next batch of thread
            // summaries. The desktop would repair an unknown tab away.
            if let Some(id) = reference.strip_prefix("thread:")
                && !remote.sent_threads.contains_key(id)
            {
                let summary =
                    super::convert::thread_summary(id, &crate::agent::plugins::catalog(), cx)
                        .ok_or("That thread is no longer available.")?;
                found.out.send(&ServerMessage::Event(proto::Event::Thread(summary)));
            }
            super::views::check_pane(thread, project.clone(), reference, cx)?;
        }
        found.out.send(&ServerMessage::Event(proto::Event::AgentPane {
            op: op.clone(),
            thread: thread.to_owned(),
            project,
            args,
            check,
        }));
        let (tx, rx) = oneshot::channel();
        cx.global_mut::<Remote>().hal.panes.insert(op.clone(), (conn, tx));
        Ok(rx)
    })?;
    let timer = cx.background_executor().timer(std::time::Duration::from_secs(10));
    match future::select(rx, timer).await {
        Either::Left((Ok(result), _)) => {
            result.map(|s| format!("{name}: {s}")).map_err(|e| format!("{name}: {e}"))
        }
        _ => {
            cx.update(|cx| {
                cx.global_mut::<Remote>().hal.panes.remove(&op);
            });
            Err(format!("No answer from {name}. The outcome is unknown."))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_connection_drops_its_waits_and_replies() {
        let mut hal = Hal::default();
        let (stop, mut stopped) = oneshot::channel();
        hal.running.entry(1).or_default().insert(0, stop);
        let (answer, mut answered) = oneshot::channel();
        hal.replies.insert("op".into(), (1, answer));
        let (other, mut kept) = oneshot::channel::<Option<String>>();
        hal.replies.insert("other".into(), (2, other));
        hal.closed(1);
        assert_eq!(stopped.try_recv(), Err(oneshot::Canceled));
        assert_eq!(answered.try_recv(), Err(oneshot::Canceled));
        assert_eq!(kept.try_recv(), Ok(None), "another connection's waits on");
    }
}
