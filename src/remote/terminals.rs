//! Interactive terminals for paired computers ([`proto::Feature::TerminalInput`]):
//! the handles a connection attaches to the terminals its desktop views
//! show, on the main thread. The frames themselves are cut and sent by the
//! connection's writer (`term_stream`), from the terminal cores' published
//! screens.
//!
//! A handle is bound to its connection, the view it was attached through,
//! that view's plugin instance and the process (its serial). It's checked
//! at every request, and ends (with `Event::TerminalGone`) when any of
//! those goes: the process leaves the view's tree, the view is unmounted,
//! the plugin is swapped or crashes, the process is forgotten, the device
//! may no longer use terminals, or the connection goes. Handle ids come
//! from one counter for the whole app and are never reused, so they also
//! name the handle's side in the terminal's size arbiter.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use alacritty_terminal::term::TermMode;

use gpui::{App, Global};
use hal_remote_proto::{
    self as proto, ServerMessage,
    term::{self as wire, GoneReason, errors},
};

use super::Remote;
use crate::{
    plugins::registry,
    processes::{
        self,
        size::{Pref, Side},
        term_core,
    },
    ui::terminal::keys,
};

static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);

/// One attached terminal.
#[derive(Clone, Debug)]
pub(super) struct Handle {
    pub conn: u64,
    pub view: u64,
    pub plugin: String,
    plugin_gen: u64,
    pub process: String,
    serial: u64,
}

#[derive(Default)]
pub(super) struct Terminals {
    handles: BTreeMap<u64, Handle>,
    /// Pastes waiting for their last part, by handle.
    pastes: HashMap<u64, Paste>,
    /// Creates in the last minute, by device: when, and the create id.
    creates: HashMap<String, VecDeque<(Instant, String)>>,
}

impl Global for Terminals {}

fn terminals(cx: &mut App) -> &mut Terminals {
    if !cx.has_global::<Terminals>() {
        cx.set_global(Terminals::default());
        processes::on_output(cx, |plugin, id, _end, cx| output(plugin, id, cx));
    }
    cx.global_mut::<Terminals>()
}

/// What a connection that wasn't granted terminals is told.
const NOT_GRANTED: &str = "This connection can't use the remote computer's terminals.";

/// Whether connection `conn` may use terminals now: granted at its Welcome,
/// and its device still paired.
fn granted(conn: u64, cx: &App) -> bool {
    cx.try_global::<Remote>()
        .and_then(|r| r.conns.get(&conn))
        .is_some_and(|c| c.granted.terminals && super::still_paired(&c.device))
}

/// `Request::TerminalAttach`: follow `process`, which must be a terminal
/// (on a PTY) in desktop view `view`'s current tree.
pub(super) fn attach(conn: u64, view: u64, process: &str, cx: &mut App) -> Result<u64, String> {
    if !granted(conn, cx) {
        return Err(NOT_GRANTED.into());
    }
    let plugin = super::views::desktop_terminal(conn, view, process, cx)?;
    if processes::global().is_pty(&plugin, process) != Some(true) {
        return Err("That isn't a terminal.".into());
    }
    let count = terminals(cx).handles.values().filter(|h| h.conn == conn).count();
    if count >= wire::MAX_HANDLES {
        return Err(format!("At most {} terminals at once.", wire::MAX_HANDLES));
    }
    let serial = processes::global().serial(&plugin, process).ok_or(errors::GONE)?;
    let source = cx.global::<Remote>().conns.get(&conn).ok_or(errors::GONE)?.out.terminals.clone();
    let handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
    let sub = processes::global()
        .subscribe(&plugin, process, source.waker())
        .ok_or("That isn't a terminal.")?;
    let plugin_gen = registry::generation(&plugin, cx);
    terminals(cx).handles.insert(
        handle,
        Handle {
            conn,
            view,
            plugin: plugin.clone(),
            plugin_gen,
            process: process.to_owned(),
            serial,
        },
    );
    source.attach(handle, sub);
    if let Some(status) = exit_status(&plugin, process) {
        source.exited(handle, status);
    }
    Ok(handle)
}

/// `Request::TerminalDetach`.
pub(super) fn detach(conn: u64, handle: u64, cx: &mut App) -> Result<(), String> {
    let owned = terminals(cx).handles.get(&handle).is_some_and(|h| h.conn == conn);
    if !owned {
        return Err(errors::GONE.into());
    }
    remove(handle, None, cx);
    Ok(())
}

/// `Request::TerminalAck`.
pub(super) fn ack(conn: u64, handle: u64, rev: u64, cx: &mut App) -> Result<(), String> {
    valid(conn, handle, cx)?;
    if let Some(remote) = cx.global::<Remote>().conns.get(&conn) {
        remote.out.terminals.ack(handle, rev);
    }
    Ok(())
}

// ---- Creating -------------------------------------------------------------------

/// The most terminals one device may open in a minute.
const CREATES_PER_MINUTE: usize = 10;

/// A create checked on the main thread: who asks, and the folder to check
/// off it.
pub(super) struct CreatePlan {
    device: String,
    create: String,
    /// The project's folder; `None`: the home folder.
    project: Option<String>,
    thread: Option<String>,
}

impl CreatePlan {
    /// Off the main thread: the folder it opens in, which must be a folder
    /// here (never swapped for home when a project's has gone).
    pub(super) fn folder(&self) -> Result<String, String> {
        match &self.project {
            Some(path) if std::fs::metadata(path).is_ok_and(|m| m.is_dir()) => Ok(path.clone()),
            Some(_) => Err(errors::NO_SUCH_PROJECT.into()),
            None => std::env::var("HOME")
                .ok()
                .filter(|h| !h.is_empty())
                .ok_or_else(|| "The remote computer has no home folder.".into()),
        }
    }
}

/// `Request::TerminalCreate`, on the main thread: the grant, a project or
/// thread this connection was sent (a thread opens in its project), and the
/// rate. The device is the connection's, whatever the request says.
pub(super) fn plan_create(
    conn: u64,
    create: String,
    project: Option<&str>,
    thread: Option<&str>,
    boot: Option<&str>,
    cx: &mut App,
) -> Result<CreatePlan, String> {
    let remote = cx.global::<Remote>();
    let entry = remote.conns.get(&conn).ok_or(errors::GONE)?;
    if !(entry.granted.create && entry.granted.terminals && super::still_paired(&entry.device)) {
        return Err(NOT_GRANTED.into());
    }
    // Made before this host's last cold start (or not saying): whether it
    // opened one then can't be known. Fail closed: start nothing.
    if boot != Some(crate::handoff::boot_id()) {
        return Err(errors::RESTARTED.into());
    }
    if create.is_empty() || create.len() > 64 {
        return Err("A create id is 1 to 64 characters.".into());
    }
    let device = entry.device.clone();
    let project = create_project(project, thread, cx)?.map(str::to_owned);
    let now = Instant::now();
    let creates = &mut terminals(cx).creates;
    // Devices with nothing in the last minute are forgotten.
    creates.retain(|_, recent| {
        recent.retain(|(at, _)| now.duration_since(*at) < Duration::from_secs(60));
        !recent.is_empty()
    });
    let recent = creates.entry(device.clone()).or_default();
    // A retry of one it asked for already doesn't count again.
    if !recent.iter().any(|(_, id)| *id == create) {
        if recent.len() >= CREATES_PER_MINUTE {
            return Err(errors::RATE.into());
        }
        recent.push_back((now, create.clone()));
    }
    Ok(CreatePlan { device, create, project, thread: thread.map(str::to_owned) })
}

/// The advertised target must also be in live app state. The broadcast list
/// can lag behind project removals and thread moves.
fn create_project<'a>(
    project: Option<&'a str>,
    thread: Option<&str>,
    cx: &'a App,
) -> Result<Option<&'a str>, String> {
    let remote = cx.global::<Remote>();
    let path = match (thread, project) {
        (Some(thread), _) => {
            let summary = remote.sent_threads.get(thread).ok_or(errors::NO_SUCH_PROJECT)?;
            if project.is_some_and(|p| p != summary.project) {
                return Err(errors::NO_SUCH_PROJECT.into());
            }
            summary.project.as_str()
        }
        (None, Some(project)) if remote.sent_projects.iter().any(|p| p.path == project) => project,
        (None, Some(_)) => return Err(errors::NO_SUCH_PROJECT.into()),
        (None, None) => return Ok(None),
    };
    let state = crate::app_state::get(cx).read(cx);
    let offered = state.projects.iter().any(|p| {
        p.path.to_str() == Some(path)
            && thread.is_none_or(|id| p.threads.iter().any(|t| t.read(cx).id == id))
    });
    if !offered {
        return Err(errors::NO_SUCH_PROJECT.into());
    }
    Ok(Some(path))
}

/// Opens the terminal (`hal.terminal`'s `computer-create`, as the host) in
/// `folder`, answering with its reference.
pub(super) fn finish_create(
    plan: CreatePlan,
    folder: String,
    cx: &mut App,
) -> Result<proto::Response, String> {
    create_project(plan.project.as_deref(), plan.thread.as_deref(), cx)?;
    let args = [plan.device, plan.create, folder, plan.project.unwrap_or_default()];
    let id = registry::call_as_host(TERMINAL_PLUGIN, "computer-create", &args, cx)?;
    Ok(proto::Response::TerminalCreated { reference: format!("terminal:{id}") })
}

/// The plugin that opens terminals.
const TERMINAL_PLUGIN: &str = "hal.terminal";

// ---- Input ----------------------------------------------------------------------

/// How long a paste may wait for its next part.
const PASTE_IDLE: Duration = Duration::from_secs(30);
/// What an empty paste is refused with.
const EMPTY_PASTE: &str = "An empty paste.";
/// The most paste text a connection may have waiting for its last part.
const PASTES_PER_CONNECTION: usize = 512 * 1024;

/// A paste coming in parts.
struct Paste {
    conn: u64,
    paste: u64,
    next: u32,
    text: String,
    at: Instant,
}

/// What a computer's input asks of the terminal now: its modes, size
/// sequence and whether it's sure of them, from its last published screen.
struct Now {
    modes: TermMode,
    size_seq: u64,
    /// The published screen's size (rows, cols).
    size: (u16, u16),
    uncertain: bool,
}

fn now(handle: &Handle) -> Result<Now, String> {
    if exit_status(&handle.plugin, &handle.process).is_some() {
        return Err(errors::EXITED.into());
    }
    let term = processes::global().term(&handle.plugin, &handle.process).ok_or(errors::GONE)?;
    let screen = term.latest();
    Ok(Now {
        modes: term_core::mode_from(term.modes()),
        size_seq: screen.as_ref().map_or(0, |s| s.size_seq),
        size: screen.as_ref().map_or((0, 0), |s| (s.size.rows, s.size.cols)),
        // No screen yet: nothing says the modes are the program's.
        uncertain: screen.is_none_or(|s| s.uncertain),
    })
}

/// Writes `bytes` as `handle`'s side's input, after making it the active
/// side (so the PTY has its size first).
fn write(id: u64, handle: &Handle, bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Ok(());
    }
    processes::global().size_claim(&handle.plugin, &handle.process, Side::Handle(id));
    processes::global().write_remote(&handle.plugin, &handle.process, id, bytes).map_err(|err| {
        if err == processes::stdin::BUSY {
            errors::BUSY.to_owned()
        } else {
            errors::EXITED.to_owned()
        }
    })
}

/// `Request::TerminalKey`: encoded with the terminal's modes now, as a key
/// pressed in this computer's window would be.
pub(super) fn key(
    conn: u64,
    id: u64,
    key: &str,
    mods: wire::Modifiers,
    cx: &mut App,
) -> Result<(), String> {
    let handle = valid(conn, id, cx)?;
    let now = now(&handle)?;
    let modifiers = keys::from_wire(mods);
    let keystroke = gpui::Keystroke { modifiers, key: key.to_owned(), key_char: None };
    match keys::to_esc(&keystroke, now.modes, true) {
        Some(bytes) => write(id, &handle, bytes.as_bytes()),
        // Not a terminal key: still the user at it.
        None => {
            processes::global().size_claim(&handle.plugin, &handle.process, Side::Handle(id));
            Ok(())
        }
    }
}

/// `Request::TerminalText`: typed or committed text, as it is.
pub(super) fn text(conn: u64, id: u64, text: &str, cx: &mut App) -> Result<(), String> {
    if text.is_empty() {
        return Err("Empty text.".into());
    }
    if text.len() > wire::MAX_TEXT {
        return Err(format!("At most {} bytes of text at once.", wire::MAX_TEXT));
    }
    let handle = valid(conn, id, cx)?;
    now(&handle)?;
    write(id, &handle, text.as_bytes())
}

/// `Request::TerminalPaste`: one part of a paste, kept until the last,
/// which pastes it whole with the terminal's modes then, or not at all.
pub(super) fn paste(
    conn: u64,
    id: u64,
    paste: u64,
    part: u32,
    last: bool,
    text: &str,
    cx: &mut App,
) -> Result<(), String> {
    if text.len() > wire::MAX_PASTE_PART {
        return Err(format!("At most {} bytes in a part.", wire::MAX_PASTE_PART));
    }
    let handle = valid(conn, id, cx)?;
    let at = Instant::now();
    let terminals = terminals(cx);
    terminals.pastes.retain(|_, p| at.duration_since(p.at) < PASTE_IDLE);
    let mut assembly = match terminals.pastes.remove(&id) {
        Some(p) if p.paste == paste && p.next == part => p,
        _ if part == 0 => Paste { conn, paste, next: 0, text: String::new(), at },
        _ => return Err("A paste's parts came out of order: paste again.".into()),
    };
    if assembly.text.len() + text.len() > wire::MAX_PASTE {
        return Err(format!("At most {} KiB in one paste.", wire::MAX_PASTE / 1024));
    }
    let waiting: usize =
        terminals.pastes.values().filter(|p| p.conn == conn).map(|p| p.text.len()).sum();
    if waiting + assembly.text.len() + text.len() > PASTES_PER_CONNECTION {
        return Err(errors::BUSY.into());
    }
    assembly.text.push_str(text);
    assembly.next += 1;
    assembly.at = at;
    if !last {
        terminals.pastes.insert(id, assembly);
        return Ok(());
    }
    // Nothing to paste (a bracketed paste drops escapes, so only escapes is
    // nothing there): no bracket markers alone either.
    if assembly.text.chars().all(|c| c == '\x1b') {
        return Err(EMPTY_PASTE.into());
    }
    let now = now(&handle)?;
    if now.uncertain {
        return Err(errors::UNCERTAIN.into());
    }
    let bytes = crate::ui::terminal::paste_bytes(&assembly.text, now.modes);
    write(id, &handle, bytes.as_bytes())
}

/// `Request::TerminalMouse`: a report for the program, only if the size it
/// was drawn at is still the terminal's and the program still asks for the
/// mouse.
#[expect(clippy::too_many_arguments, reason = "the request's fields, as they come")]
pub(super) fn mouse(
    conn: u64,
    id: u64,
    size_seq: u64,
    kind: wire::MouseKind,
    button: wire::MouseButton,
    (row, col): (u16, u16),
    mods: wire::Modifiers,
    cx: &mut App,
) -> Result<(), String> {
    let handle = valid(conn, id, cx)?;
    // The user is at this side: its size is applied first, so the checks
    // below are against the size the program has.
    processes::global().size_claim(&handle.plugin, &handle.process, Side::Handle(id));
    let now = now(&handle)?;
    if now.uncertain {
        return Err(errors::UNCERTAIN.into());
    }
    let applied = processes::global().size_applied(&handle.plugin, &handle.process);
    if size_seq != now.size_seq
        || !now.modes.intersects(TermMode::MOUSE_MODE)
        || applied.is_some_and(|size| size != now.size)
        || row >= now.size.0
        || col >= now.size.1
    {
        return Err(errors::STALE.into());
    }
    let base = match button {
        wire::MouseButton::Left => 0,
        wire::MouseButton::Middle => 1,
        wire::MouseButton::Right => 2,
        wire::MouseButton::Unknown => return Err("An unknown mouse button.".into()),
    };
    let (code, pressed) = match kind {
        wire::MouseKind::Down => (base, true),
        wire::MouseKind::Up => (base, false),
        wire::MouseKind::Drag => {
            if !now.modes.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) {
                return Ok(());
            }
            (base + 32, true)
        }
        wire::MouseKind::WheelUp => (64, true),
        wire::MouseKind::WheelDown => (65, true),
        wire::MouseKind::Unknown => return Err("An unknown mouse event.".into()),
    };
    let cell = (usize::from(row), usize::from(col));
    match crate::ui::terminal::mouse_report(code, pressed, cell, keys::from_wire(mods), now.modes) {
        Some(bytes) => write(id, &handle, &bytes),
        None => Ok(()),
    }
}

/// `Request::TerminalSize`: this handle's preferred size, and with `claim`
/// the user is at it, so it wins.
#[expect(clippy::too_many_arguments, reason = "the request's fields, as they come")]
pub(super) fn size(
    conn: u64,
    id: u64,
    seq: u64,
    rows: u16,
    cols: u16,
    cell: (f32, f32),
    claim: bool,
    cx: &mut App,
) -> Result<(), String> {
    let handle = valid(conn, id, cx)?;
    let px = |v: f32| {
        // Clamped first: 1 to 1,000 fits a u16 whole.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped to 1..=1000"
        )]
        let px = v.round().clamp(1., 1000.) as u16;
        if v.is_finite() { px } else { 0 }
    };
    let cell_px = match (px(cell.0), px(cell.1)) {
        (0, _) | (_, 0) => (8, 16),
        size => size,
    };
    let pref = Pref { size: term_core::Size { rows, cols }, cell_px, seq };
    processes::global().size_prefer(&handle.plugin, &handle.process, Side::Handle(id), pref);
    if claim {
        processes::global().size_claim(&handle.plugin, &handle.process, Side::Handle(id));
    }
    Ok(())
}

/// A program's clipboard write for `id`'s side (OSC 52), delivered as the
/// existing copy-to-clipboard event for the view it's attached through, if
/// the handle is still good; otherwise dropped.
pub fn clipboard(id: u64, text: String, cx: &mut App) {
    let Some(handle) = cx.try_global::<Terminals>().and_then(|t| t.handles.get(&id)).cloned()
    else {
        return;
    };
    if why_invalid(&handle, cx).is_some() {
        return;
    }
    if let Some(conn) = cx.global::<Remote>().conns.get(&handle.conn) {
        let event = proto::Event::CopyText { text, view: Some(handle.view) };
        conn.out.send(&ServerMessage::Event(event));
    }
}

/// Handle `handle` of connection `conn`, if it's still good; one that isn't
/// ends here (`TerminalGone`), and the request fails with `gone`.
pub(super) fn valid(conn: u64, handle: u64, cx: &mut App) -> Result<Handle, String> {
    let Some(found) = terminals(cx).handles.get(&handle).cloned() else {
        return Err(errors::GONE.into());
    };
    if found.conn != conn {
        return Err(errors::GONE.into());
    }
    if let Some(reason) = why_invalid(&found, cx) {
        remove(handle, Some(reason), cx);
        return Err(errors::GONE.into());
    }
    Ok(found)
}

/// Why `handle` can't go on, if it can't.
fn why_invalid(handle: &Handle, cx: &App) -> Option<GoneReason> {
    if !granted(handle.conn, cx) {
        return Some(GoneReason::Revoked);
    }
    if !super::views::shows_terminal(handle.conn, handle.view, &handle.process, cx) {
        return Some(GoneReason::NotShown);
    }
    if registry::generation(&handle.plugin, cx) != handle.plugin_gen {
        return Some(GoneReason::Plugin);
    }
    if processes::global().serial(&handle.plugin, &handle.process) != Some(handle.serial) {
        return Some(GoneReason::Forgotten);
    }
    None
}

/// Forget `handle`: its stream stops, its side leaves the size arbiter, and
/// with a `reason` its computer is told.
fn remove(handle: u64, reason: Option<GoneReason>, cx: &mut App) {
    terminals(cx).pastes.remove(&handle);
    let Some(gone) = terminals(cx).handles.remove(&handle) else { return };
    processes::global().size_release(&gone.plugin, &gone.process, Side::Handle(handle));
    // Its input not yet handed to the program goes with it.
    processes::global().purge_remote(&gone.plugin, &gone.process, handle);
    let Some(conn) = cx.try_global::<Remote>().and_then(|r| r.conns.get(&gone.conn)) else {
        return;
    };
    conn.out.terminals.detach(handle);
    if let Some(reason) = reason {
        conn.out.send(&ServerMessage::Event(proto::Event::TerminalGone { handle, reason }));
    }
}

/// Every handle that can't go on ends, with its reason: after a view's
/// tree changed, a plugin was swapped, a process was forgotten.
pub(super) fn sweep(cx: &mut App) {
    let Some(terminals) = cx.try_global::<Terminals>() else { return };
    let gone: Vec<(u64, GoneReason)> = terminals
        .handles
        .iter()
        .filter_map(|(id, h)| why_invalid(h, cx).map(|why| (*id, why)))
        .collect();
    for (handle, reason) in gone {
        remove(handle, Some(reason), cx);
    }
}

/// Desktop view `view` of `conn` went (unmounted, ended): its handles go,
/// told why.
pub(super) fn view_gone(conn: u64, view: u64, cx: &mut App) {
    let Some(terminals) = cx.try_global::<Terminals>() else { return };
    let gone: Vec<u64> = terminals
        .handles
        .iter()
        .filter(|(_, h)| h.conn == conn && h.view == view)
        .map(|(id, _)| *id)
        .collect();
    for handle in gone {
        remove(handle, Some(GoneReason::Unmounted), cx);
    }
}

/// The connection went: its handles go, untold.
pub(super) fn closed(conn: u64, cx: &mut App) {
    if let Some(conn) = cx.try_global::<Remote>().and_then(|r| r.conns.get(&conn)) {
        conn.out.terminals.close();
    }
    if !cx.has_global::<Terminals>() {
        return;
    }
    let terminals = cx.global_mut::<Terminals>();
    let gone: Vec<(u64, Handle)> = terminals
        .handles
        .iter()
        .filter(|(_, h)| h.conn == conn)
        .map(|(id, h)| (*id, h.clone()))
        .collect();
    terminals.pastes.retain(|_, p| p.conn != conn);
    for (id, handle) in gone {
        terminals.handles.remove(&id);
        processes::global().size_release(&handle.plugin, &handle.process, Side::Handle(id));
        processes::global().purge_remote(&handle.plugin, &handle.process, id);
    }
}

/// How `plugin`'s `process` ended, once it has.
fn exit_status(plugin: &str, process: &str) -> Option<wire::ExitStatus> {
    let info = processes::global().info(plugin, process)?;
    if info.running {
        return None;
    }
    Some(match info.exit_code {
        Some(code) => wire::ExitStatus::Exited { code },
        None => wire::ExitStatus::Ended,
    })
}

/// A process had output, or exited: tell the streams of an exit.
fn output(plugin: &str, process: &str, cx: &mut App) {
    let Some(terminals) = cx.try_global::<Terminals>() else { return };
    let ours: Vec<(u64, u64)> = terminals
        .handles
        .iter()
        .filter(|(_, h)| h.plugin == plugin && h.process == process)
        .map(|(id, h)| (*id, h.conn))
        .collect();
    if ours.is_empty() {
        return;
    }
    let Some(status) = exit_status(plugin, process) else { return };
    for (handle, conn) in ours {
        if let Some(conn) = cx.global::<Remote>().conns.get(&conn) {
            conn.out.terminals.exited(handle, status);
        }
    }
}

/// Every attached terminal, for tests and `hal`: (handle, connection,
/// plugin, process).
#[cfg(test)]
pub(super) fn handles(cx: &App) -> Vec<(u64, u64, String, String)> {
    cx.try_global::<Terminals>()
        .map(|t| {
            t.handles
                .iter()
                .map(|(id, h)| (*id, h.conn, h.plugin.clone(), h.process.clone()))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "terminals_tests.rs"]
mod tests;
