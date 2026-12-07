//! Closing a terminal from a paired computer ([`proto::Feature::TerminalClose`];
//! `docs/design/desktop-remote-terminals.md`, "Stage 2: closing"), and this
//! computer's own close of a terminal a computer showed.
//!
//! The terminal plugin keeps the records (pins, `retained` marks, pending
//! kills) in its session and decides; this side brings what only the host
//! knows: which device a connection is, which other views show the
//! terminal, and what the layout has ([`layout_close::query`]).

use std::time::Duration;

use gpui::App;
use hal_remote_proto::{
    self as proto,
    term::{self as wire, CloseOutcome},
};

use super::{Remote, SHARED, views};
use crate::plugins::{
    layout_close::{self, Membership},
    registry,
};

/// The plugin whose terminals these are, and its pane.
pub(crate) const TERMINAL_PLUGIN: &str = "hal.terminal";
pub(crate) const TERMINAL_PANE: &str = "single";

/// The terminal plugin's methods for paired computers' records.
const PIN: &str = "computer-pin";
const CLOSE: &str = "computer-close";
const DEVICES: &str = "computer-devices";
const LOCAL_CLOSED: &str = "local-closed";

/// How long this computer's own close waits before it's decided, as the
/// terminal plugin's reaper does.
const LOCAL_SETTLE: Duration = Duration::from_millis(1500);

/// A method of the terminal plugin, as the host. `quiet`: nothing it
/// changes is drawn, so no view renders again.
pub(super) fn call_terminal(
    quiet: bool,
    method: &str,
    args: &[String],
    cx: &mut App,
) -> Result<String, String> {
    #[cfg(test)]
    if let Some(answer) = tests::fake_call(method, args) {
        return answer;
    }
    if quiet {
        registry::call_as_host_quiet(TERMINAL_PLUGIN, method, args, cx)
    } else {
        registry::call_as_host(TERMINAL_PLUGIN, method, args, cx)
    }
}

/// The device behind connection `conn`, from its authentication.
fn device_of(conn: u64, cx: &App) -> Option<String> {
    cx.try_global::<Remote>().and_then(|r| r.conns.get(&conn)).map(|c| c.device.clone())
}

/// The paired devices, if the list is loaded.
fn paired() -> Option<Vec<String>> {
    SHARED.devices.peek().as_ref().map(|d| d.list().map(|d| d.id.clone()).collect())
}

/// The pairings changed: the pins of devices that aren't paired any more
/// go.
pub(super) fn devices_changed(cx: &mut App) {
    let Some(ids) = paired() else { return };
    if let Err(err) = call_terminal(true, DEVICES, &ids, cx) {
        log!("[closing] the terminal plugin didn't take the paired devices: {err}");
    }
}

/// Connection `conn`'s desktop view shows `process` in the terminal pane:
/// its device pins it, so the shell parks rather than ends when the view
/// goes. Whether it's pinned (false: no such terminal yet, or the plugin
/// couldn't be asked; asked again at the next render).
pub(super) fn pin(conn: u64, process: &str, cx: &mut App) -> bool {
    let Some(device) = device_of(conn, cx) else { return false };
    let args = [device, process.to_owned()];
    call_terminal(true, PIN, &args, cx).is_ok_and(|answer| answer == "pinned")
}

/// `Request::TerminalClose` from connection `conn`: the shell ends unless
/// something here still shows it (the layout, another connection's view,
/// another device's pin).
pub(super) fn close(conn: u64, process: &str, cx: &mut App) -> Result<proto::Response, String> {
    let device = device_of(conn, cx).ok_or(wire::errors::GONE)?;
    if process.is_empty() || process.len() > wire::MAX_PROCESS {
        return Err(format!("A terminal's id is 1 to {} bytes.", wire::MAX_PROCESS));
    }
    let asked = [(String::new(), process.to_owned())];
    let membership = layout_close::query(&asked, cx).first().copied().unwrap_or(Membership::Unsure);
    // The closing connection's own views don't count: the pane it closed
    // may stay mounted for a while.
    let others = views::terminal_viewers(process, cx).into_iter().any(|c| c != conn);
    let args = [device, process.to_owned(), membership.word().to_owned(), flag(others)];
    let outcome = match call_terminal(false, CLOSE, &args, cx)?.as_str() {
        "closed" => CloseOutcome::Closed,
        "kept" => CloseOutcome::Kept,
        other => return Err(format!("The terminal plugin answered “{other}”.")),
    };
    Ok(proto::Response::TerminalClosed { outcome })
}

fn flag(b: bool) -> String {
    if b { "1" } else { "0" }.to_owned()
}

/// This computer's user closed `terminal:<process>` in the layout. After
/// [`LOCAL_SETTLE`], the terminal plugin decides: it ends only a terminal
/// a computer showed when nothing needs it any more. One no computer has
/// shown is the plugin's ordinary reaper's.
pub fn local_closed(process: &str, cx: &mut App) {
    let process = process.to_owned();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(LOCAL_SETTLE).await;
        cx.update(|cx| settle_local(process, cx));
    })
    .detach();
}

/// A close of this computer's own settled: decided now, with the layout
/// asked again.
fn settle_local(process: String, cx: &mut App) {
    let asked = [(String::new(), process.clone())];
    let membership = layout_close::query(&asked, cx).first().copied().unwrap_or(Membership::Unsure);
    let remote_live = !views::terminal_viewers(&process, cx).is_empty();
    let args = [process, membership.word().to_owned(), flag(remote_live)];
    if let Err(err) = call_terminal(true, LOCAL_CLOSED, &args, cx) {
        log!("[remote] couldn't settle this computer's close of a terminal: {err}");
    }
}

#[cfg(test)]
#[path = "closing_tests.rs"]
mod tests;
