//! Acting on threads on other computers (stage 4 of
//! `docs/design/desktop-remote-client.md`), on the main thread: what
//! [`routing::apply`](super::routing::apply) hands over, carried out on the
//! computers' links, with their answers brought back.
//!
//! - **Sends and drafts** are [`Sends`]'s; this reads their images off the
//!   disk (in the background), runs what it asks on the links, and arms one
//!   timer for the earliest wait to run out, only while a send waits here.
//! - **Answers, interrupts, settings, unqueueing, details** are one request
//!   each: refused here when stale or unsupported, and a failure the
//!   computer reports shows as a toast.
//! - **Models** are the computer's, for the thread's project, asked for
//!   when a view shows the thread or a draft is made, and kept per
//!   connection.
//! - **Seen** is the computer's: a visit here tells it.
//! - **Alerts** come from the computer's own notifications ([`Alerts`]).
//! - **Pictures** come when drawn, into memory (`images.rs`).
//! - **Pins** are this computer's own, by qualified id: the only thing here
//!   that's saved (opaque ids, in Settings).
//!
//! Nothing a computer sends is written to this one's disk.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use futures::channel::oneshot;
use gpui::{App, AppContext as _};
use hal_remote_client::{DetailUpdate, Error, HeldOp};

use super::panels::Session;
use hal_remote_proto::{self as proto, DetailPart, Request, Response};

use super::{
    Global_, Remotes, ServerState,
    alerts::{self, Alert, Alerts},
    ids::{self, Remote, qualify},
    mirror::Applied,
    outgoing,
    sends::{self, Do, Image, Sends, State},
};
use crate::{
    app_state,
    plugins::{
        interests::{self, Change, Topics},
        notifications,
        runtime::{
            t,
            wit::hal::plugin::host::{self as h, Topic},
        },
    },
    thread::{Asked, Handover},
};

/// Where the app's alerts and toasts about other computers come from.
pub const SOURCE: &str = "hal.remote";

/// The models a computer offers for a folder there.
#[derive(Debug)]
enum Models {
    Loading,
    Ready(Vec<proto::Model>),
    Failed,
}

/// What acting on other computers keeps (in [`Remotes`]).
#[derive(Default)]
pub struct Acting {
    pub sends: Sends,
    alerts: Alerts,
    /// By (server, folder there).
    models: HashMap<(String, String), Models>,
    /// Pinned threads by qualified project, in order (qualified ids).
    pins: BTreeMap<String, Vec<String>>,
    /// The timer for the earliest send waiting here to run out, and when.
    timer: Option<(u64, gpui::Task<()>)>,
}

impl Acting {
    /// What Settings kept: the pins.
    pub fn load(pins: BTreeMap<String, Vec<String>>) -> Self {
        Acting { pins, ..Acting::default() }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn acting_of(cx: &mut App) -> Option<&mut Acting> {
    if !cx.has_global::<Remotes>() {
        return None;
    }
    Some(&mut cx.global_mut::<Remotes>().acting)
}

/// Server `server`'s name as the user sees it, told apart from a paired
/// look-alike ([`super::mirror::display_name`]).
pub(super) fn server_name(server: &str, cx: &App) -> String {
    super::mirror(cx)
        .and_then(|m| m.display_name(server))
        .unwrap_or_else(|| UNKNOWN_COMPUTER.to_owned())
}

/// What [`server_name`] calls a computer it doesn't know.
pub(super) const UNKNOWN_COMPUTER: &str = "another computer";

/// Run `change` on server `server`'s link. Whether it has one (if not, the
/// change is dropped, and so is any responder it holds: its waiter hears
/// "disconnected").
fn link(server: &str, change: super::model::Change, cx: &App) -> bool {
    cx.try_global::<Global_>().is_some_and(|g| g.model.run_on(server, change))
}

/// What reads `remote-sends`, `remote-draft` or a thread's items draws again.
fn touch(target: &str, cx: &mut App) {
    let topics = Topics::of(Topic::Threads).with(Topic::ThreadItems);
    interests::bump(Change { topics, thread: Some(target.to_owned()), ..Change::default() }, cx);
}

/// Tell the user something about `server` went wrong (a toast).
fn toast(server: &str, title: String, body: Option<String>, cx: &mut App) {
    let spec = t::NotificationSpec {
        key: String::new(),
        kind: "remote.failed".into(),
        level: t::NotificationLevel::Warning,
        title,
        body,
        open: None,
        actions: Vec::new(),
        sticky: false,
    };
    let name = server_name(server, cx);
    notifications::notify(notifications::next_id(), SOURCE, &name, spec, cx);
}

/// `request` on `server`'s link; its answer (or why there's none) goes to
/// `then` on the main thread.
fn ask(
    server: &str,
    request: Request,
    made_ms: Option<u64>,
    then: impl FnOnce(Result<Response, Error>, &mut App) + 'static,
    cx: &mut App,
) {
    let (tx, rx) = oneshot::channel();
    link(server, Box::new(move |s: &mut Session| s.request(request, tx, made_ms)), cx);
    cx.spawn(async move |cx| {
        let result = rx.await.unwrap_or(Err(Error::Disconnected));
        cx.update(|cx| then(result, cx));
    })
    .detach();
}

/// `request` on `server`'s link, telling the user if it fails (`what`:
/// "answer the prompt", …).
fn tell(server: &str, request: Request, what: &'static str, cx: &mut App) {
    let server_id = server.to_owned();
    ask(
        server,
        request,
        None,
        move |result, cx| {
            if let Err(error) = result {
                let name = server_name(&server_id, cx);
                toast(
                    &server_id,
                    format!("Couldn't {what} on {name}"),
                    Some(error.to_string()),
                    cx,
                );
            }
        },
        cx,
    );
}

// ---- Sends ---------------------------------------------------------------------------------

/// A message to remote thread (or draft) `thread`, from `plugin` for the
/// user. `user`: a built-in sends it for the user (a plugin can't send on
/// its own behalf to another computer, which would show it as the user's).
pub fn send(
    plugin: &str,
    thread: Remote,
    text: String,
    attachments: &[t::Attachment],
    queue: bool,
    user: bool,
    cx: &mut App,
) {
    let qualified = thread.qualified();
    if !user {
        plugin_log!(plugin, "[remote] send: only the user sends to another computer ({qualified})");
        return;
    }
    if text.trim().is_empty() && attachments.is_empty() {
        return;
    }
    if super::mirror(cx).and_then(|m| m.server(thread.server)).is_none() {
        plugin_log!(plugin, "[remote] send: no paired computer has {qualified}");
        return;
    }
    // Only pictures attached here: held in memory, or (attached before the
    // composer knew the thread) the app's own imported files. Never a path
    // a server gave.
    let images = match images_to_send(attachments, cx) {
        Ok(images) => images,
        Err(why) => return toast(thread.server, "Couldn't send that".into(), Some(why), cx),
    };
    let count = u32::try_from(images.len()).unwrap_or(u32::MAX);
    let Some(acting) = acting_of(cx) else { return };
    let op = match acting.sends.add(thread.server, thread.id, text, count, queue, now_ms()) {
        Ok(op) => op,
        Err(why) => return toast(thread.server, "Couldn't send that".into(), Some(why), cx),
    };
    // The send holds the pictures now: the composer's copies go.
    for a in attachments {
        cx.default_global::<outgoing::Outgoing>().remove(&a.path);
    }
    if !images.is_empty() {
        cx.spawn(async move |cx| {
            let read = cx.background_executor().spawn(async move { read_images(&images) }).await;
            cx.update(|cx| {
                let target = acting_of(cx).and_then(|a| {
                    a.sends.read(&op, read);
                    a.sends.get(&op).map(sends::Send::target)
                });
                if let Some(target) = target {
                    touch(&target, cx);
                }
                pump(cx);
            });
        })
        .detach();
    }
    touch(&qualified, cx);
    pump(cx);
}

/// A picture a message takes, in the order it was attached.
enum ToSend {
    /// Held in memory (`outgoing`): its bytes are copied for the send off
    /// the main thread.
    Held { image: std::sync::Arc<gpui::Image>, media_type: String, name: String },
    /// The app's own imported file: its path, type and name.
    File { path: std::path::PathBuf, media_type: String, name: String },
}

/// The attachments' pictures, in order: those held in memory, and the
/// files of the others if they're all images the app imported (in its
/// attachments folder). No disk access: a path check only.
fn images_to_send(attachments: &[t::Attachment], cx: &App) -> Result<Vec<ToSend>, String> {
    let dir = crate::store::attachments_dir();
    attachments
        .iter()
        .map(|a| {
            if outgoing::is_handle(&a.path) {
                let gone = || format!("{} is no longer held: attach it again.", a.name);
                let held = cx.try_global::<outgoing::Outgoing>().and_then(|o| o.get(&a.path));
                let held = held.ok_or_else(gone)?;
                return Ok(ToSend::Held {
                    image: held.image.clone(),
                    media_type: held.media_type.clone(),
                    name: held.name.clone(),
                });
            }
            let path = std::path::PathBuf::from(&a.path);
            let ours = path.parent() == Some(dir.as_path())
                && path.file_name().is_some_and(|n| n != "..")
                && crate::attachments::is_image(&path);
            if !ours {
                return Err("Only pictures attached in the composer go to another computer.".into());
            }
            Ok(ToSend::File { path, media_type: a.media_type.clone(), name: a.name.clone() })
        })
        .collect()
}

/// The pictures' bytes (off the main thread): held ones copied, files read,
/// each at most [`sends::MAX_IMAGE_BYTES`].
fn read_images(images: &[ToSend]) -> Result<Vec<Image>, String> {
    use std::io::Read as _;
    images
        .iter()
        .map(|picture| match picture {
            ToSend::Held { image, media_type, name } => Ok(Image {
                name: name.clone(),
                media_type: media_type.clone(),
                bytes: image.bytes.as_slice().into(),
            }),
            ToSend::File { path, media_type, name } => {
                let (file, meta) = crate::plugins::fs::open_regular_file(path)
                    .map_err(|err| format!("Couldn't read {name}: {err}"))?;
                if meta.len() > sends::MAX_IMAGE_BYTES as u64 {
                    return Err(format!("{name} is too big to send to another computer."));
                }
                let mut bytes = Vec::new();
                file.take(sends::MAX_IMAGE_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|err| format!("Couldn't read {name}: {err}"))?;
                Ok(Image {
                    name: name.clone(),
                    media_type: media_type.clone(),
                    bytes: bytes.into(),
                })
            }
        })
        .collect()
}

/// Hand out what can go now, and arm the timer for what waits.
pub fn pump(cx: &mut App) {
    // Whatever a pairing completed since stops first: never on the new link.
    super::stop_repaired(cx);
    let connected: HashSet<String> = super::mirror(cx)
        .map(|m| {
            m.servers()
                .iter()
                .filter(|s| s.info.state == ServerState::Connected)
                .map(|s| s.info.id.clone())
                .collect()
        })
        .unwrap_or_default();
    // What each connected computer listed on this connection, for the
    // new-thread gate; the names to say a project is gone.
    let listed: HashMap<String, Vec<String>> = super::mirror(cx)
        .map(|m| {
            (m.servers().iter())
                .filter(|s| s.info.state == ServerState::Connected && s.synced)
                .map(|s| (s.info.id.clone(), s.projects.iter().map(|p| p.path.clone()).collect()))
                .collect()
        })
        .unwrap_or_default();
    let names: HashMap<String, String> =
        listed.keys().map(|server| (server.clone(), server_name(server, cx))).collect();
    let offer = |server: &str, project: &str| match listed.get(server) {
        None => sends::Offer::Wait,
        Some(paths) if paths.iter().any(|p| p == project) => sends::Offer::Listed,
        // This list hasn't it, so its folder names it.
        Some(_) => {
            sends::Offer::Gone(project_gone(project, None, names.get(server).map_or("", |n| n)))
        }
    };
    let Some(acting) = acting_of(cx) else { return };
    let doing = acting.sends.pump(|server| connected.contains(server), offer);
    for d in doing {
        run(d, cx);
    }
    arm(cx);
}

/// Where a new thread's project isn't ("Shop app isn't on Ada's MacBook
/// Pro any more"): `name` is the project's name there, as its last list
/// said (the folder's, if it never did). [`sends::Sends`] says whether it
/// was sent.
fn project_gone(project: &str, name: Option<&str>, computer: &str) -> String {
    let folder =
        project.trim_end_matches('/').rsplit('/').find(|s| !s.is_empty()).unwrap_or(project);
    let name = name.filter(|n| !n.trim().is_empty()).unwrap_or(folder);
    format!("{name} isn't on {computer} any more")
}

/// What server `server`'s lists last called project `path`, if they did.
fn listed_name(server: &str, path: &str, cx: &App) -> Option<String> {
    let server = super::mirror(cx)?.server(server)?;
    server.projects.iter().find(|p| p.path == path).map(|p| p.name.clone())
}

/// When the link refused op `op`'s send or image because its computer's
/// list doesn't have its project ([`Error::ProjectGone`]): where it isn't,
/// by name, for [`sends::Sends::gone`]. That's this side's refusal, not
/// the computer's answer, so it never becomes one.
fn gone_where<T>(result: &Result<T, Error>, op: &str, cx: &App) -> Option<String> {
    let Err(Error::ProjectGone) = result else { return None };
    let send = cx.try_global::<Remotes>().map(|r| &r.acting).and_then(|a| {
        let send = a.sends.get(op)?;
        let sends::What::NewThread { draft } = &send.what else { return None };
        Some((send.server.clone(), a.sends.draft(draft)?.project.clone()))
    });
    Some(match send {
        Some((server, project)) => project_gone(
            &project,
            listed_name(&server, &project, cx).as_deref(),
            &server_name(&server, cx),
        ),
        None => "Its project isn't on that computer any more".to_owned(),
    })
}

fn target_of(op: &str, cx: &mut App) -> Option<String> {
    acting_of(cx)?.sends.get(op).map(sends::Send::target)
}

fn run(d: Do, cx: &mut App) {
    match d {
        Do::Upload { server, op, attempt, index, image, project } => {
            if let Some(target) = target_of(&op, cx) {
                touch(&target, cx);
            }
            let (tx, rx) = oneshot::channel();
            link(
                &server,
                // Encoded on the link's thread, not this one.
                Box::new(move |s: &mut Session| {
                    use base64::Engine as _;
                    let data_base64 =
                        base64::engine::general_purpose::STANDARD.encode(&image.bytes);
                    let request = Request::Upload {
                        name: image.name,
                        media_type: image.media_type,
                        data_base64,
                    };
                    // A new thread's image goes only while this connection's
                    // list has its project, checked right before it's sent.
                    match project {
                        Some(project) => s.upload_for_new_thread(request, tx, &project),
                        None => s.request(request, tx, None),
                    }
                }),
                cx,
            );
            cx.spawn(async move |cx| {
                let result = match rx.await.unwrap_or(Err(Error::Disconnected)) {
                    Ok(Response::Uploaded { upload }) => Ok(upload),
                    Ok(_) => Err(Error::Unexpected),
                    Err(error) => Err(error),
                };
                cx.update(|cx| {
                    let gone = gone_where(&result, &op, cx);
                    let target = target_of(&op, cx);
                    let next = acting_of(cx)
                        .map(|a| match &gone {
                            Some(why) => {
                                a.sends.gone(&op, attempt, why);
                                Vec::new()
                            }
                            None => a.sends.uploaded(&op, attempt, index, result),
                        })
                        .unwrap_or_default();
                    for d in next {
                        run(d, cx);
                    }
                    if let Some(target) = target {
                        touch(&target, cx);
                    }
                    pump(cx);
                });
            })
            .detach();
        }
        Do::Call { server, op, attempt, request, made_ms } => {
            if let Some(target) = target_of(&op, cx) {
                touch(&target, cx);
            }
            ask(
                &server,
                request,
                Some(made_ms),
                move |result, cx| {
                    let gone = gone_where(&result, &op, cx);
                    let target = target_of(&op, cx);
                    let bound = acting_of(cx).and_then(|a| match &gone {
                        Some(why) => {
                            a.sends.gone(&op, attempt, why);
                            None
                        }
                        None => a.sends.answered(&op, attempt, result),
                    });
                    if let Some(target) = target {
                        touch(&target, cx);
                    }
                    if let Some(bound) = bound {
                        bind(&bound, cx);
                    }
                    pump(cx);
                },
                cx,
            );
        }
        Do::Cancel { server, op } => {
            // Its call hears it was cancelled. If it went out meanwhile, it
            // can't be: say so.
            let (tx, rx) = oneshot::channel();
            let asked = link(
                &server,
                Box::new(move |s: &mut Session| drop(tx.send(s.cancel_held(&op)))),
                cx,
            );
            if asked {
                cx.spawn(async move |cx| {
                    if let Ok(Err(error)) = rx.await {
                        cx.update(|cx| {
                            let name = server_name(&server, cx);
                            let title = format!("Couldn't take back the message to {name}");
                            toast(&server, title, Some(error.to_string()), cx);
                        });
                    }
                })
                .detach();
            }
        }
    }
}

/// A draft's thread started: the user, if in the draft, goes to it.
fn bind(bound: &sends::Bound, cx: &mut App) {
    let state = app_state::get(cx);
    if state.read(cx).remote_active() == Some(bound.draft.as_str()) {
        state.update(cx, |s, cx| s.select_remote(bound.thread.clone(), cx));
    }
    touch(&bound.draft, cx);
    touch(&bound.thread, cx);
}

/// Keep one timer for the earliest send waiting here to run out.
fn arm(cx: &mut App) {
    let Some(acting) = acting_of(cx) else { return };
    let Some(deadline) = acting.sends.next_deadline() else {
        acting.timer = None;
        return;
    };
    if acting.timer.as_ref().is_some_and(|(at, _)| *at == deadline) {
        return;
    }
    let wait = Duration::from_millis(deadline.saturating_sub(now_ms()));
    let task = cx.spawn(async move |cx| {
        cx.background_executor().timer(wait).await;
        cx.update(|cx| {
            let targets: Vec<String> = acting_of(cx)
                .map(|a| {
                    a.timer = None;
                    a.sends.expire(now_ms());
                    a.sends.servers()
                })
                .unwrap_or_default();
            if !targets.is_empty() {
                interests::bump(Change::topics(Topics::of(Topic::Threads)), cx);
            }
            pump(cx);
        });
    });
    if let Some(acting) = acting_of(cx) {
        acting.timer = Some((deadline, task));
    }
}

/// Cancel, retry or forget send `op`.
pub fn act_on_send(op: &str, action: h::RemoteSendAction, cx: &mut App) -> Result<(), String> {
    acting_of(cx).ok_or("No computers are paired.")?.sends.check(
        op,
        send_action(action),
        now_ms(),
    )?;
    let acting = acting_of(cx).ok_or("No computers are paired.")?;
    let target = acting.sends.get(op).map(sends::Send::target).ok_or("That send is gone.")?;
    match action {
        h::RemoteSendAction::Cancel => {
            if let Some(d) = acting.sends.cancel(op)? {
                run(d, cx);
            }
        }
        h::RemoteSendAction::Retry => acting.sends.retry(op, now_ms())?,
        h::RemoteSendAction::Dismiss => acting.sends.dismiss(op)?,
    }
    touch(&target, cx);
    pump(cx);
    Ok(())
}

fn send_action(action: h::RemoteSendAction) -> sends::Action {
    match action {
        h::RemoteSendAction::Cancel => sends::Action::Cancel,
        h::RemoteSendAction::Retry => sends::Action::Retry,
        h::RemoteSendAction::Dismiss => sends::Action::Dismiss,
    }
}

/// Whether `action` can be done to send `op` now (for the host call).
pub fn check_send(op: &str, action: h::RemoteSendAction, cx: &App) -> Result<(), String> {
    let remotes = cx.try_global::<Remotes>().ok_or("No computers are paired.")?;
    remotes.acting.sends.check(op, send_action(action), now_ms())
}

/// The sends to qualified thread or draft `thread` not done yet.
pub fn sends_of(thread: &str, cx: &App) -> Vec<h::RemoteSend> {
    let Some(remotes) = cx.try_global::<Remotes>() else { return Vec::new() };
    remotes
        .acting
        .sends
        .of(thread)
        .map(|s| h::RemoteSend {
            id: s.op.clone(),
            thread: s.target(),
            new_thread: matches!(s.what, sends::What::NewThread { .. }),
            queue: matches!(s.what, sends::What::Message { queue: true, .. }),
            text: s.text.clone(),
            images: s.image_count,
            state: match s.state {
                State::Waiting | State::Held => h::RemoteSendState::Waiting,
                State::Uploading => h::RemoteSendState::Uploading,
                State::Sent => h::RemoteSendState::Sent,
                State::Failed => h::RemoteSendState::Failed,
                State::Unconfirmed => h::RemoteSendState::Unconfirmed,
            },
            error: s.error.clone(),
            at: s.made_ms,
        })
        .collect()
}

// ---- Drafts --------------------------------------------------------------------------------

/// A new thread in folder `folder` (qualified) of a paired computer: a
/// draft, selected. Its first message starts it.
pub fn new_draft(plugin: &str, folder: Remote, cx: &mut App) {
    let known = super::mirror(cx).and_then(|m| m.server(folder.server)).is_some();
    if !known || !folder.id.starts_with('/') {
        plugin_log!(plugin, "[remote] new-thread: no paired computer has {}", folder.qualified());
        return;
    }
    let Some(acting) = acting_of(cx) else { return };
    let id = acting.sends.new_draft(folder.server, folder.id);
    want_models(folder.server, folder.id, cx);
    app_state::get(cx).update(cx, |s, cx| s.select_remote(id, cx));
}

/// Draft `id`, as plugins see it.
pub fn draft(id: &str, cx: &App) -> Option<h::RemoteNewThread> {
    let d = cx.try_global::<Remotes>()?.acting.sends.draft(id)?;
    Some(h::RemoteNewThread {
        id: id.to_owned(),
        server: d.server.clone(),
        project: qualify(&d.server, &d.project),
        path: d.project.clone(),
        model: d.model.clone(),
        effort: d.effort.clone(),
        mode: d.mode.and_then(from_mode),
        thread: d.thread.as_ref().map(|t| qualify(&d.server, t)),
    })
}

/// Whether `id` names a draft that's there.
pub fn is_draft(id: &str, cx: &App) -> bool {
    cx.try_global::<Remotes>().is_some_and(|r| r.acting.sends.draft(id).is_some())
}

/// Whether a draft just started remote thread `thread` and the server's
/// listing hasn't included it yet.
pub fn is_unlisted_started_draft(thread: Remote, cx: &App) -> bool {
    cx.try_global::<Remotes>()
        .is_some_and(|r| r.acting.sends.has_unlisted_started(thread.server, thread.id))
}

/// Draft `id` as a thread's info: what plugins showing a thread read.
pub fn draft_info(id: &str, cx: &App) -> Option<t::ThreadInfo> {
    let d = draft(id, cx)?;
    Some(t::ThreadInfo {
        id: d.id,
        title: None,
        cwd: d.project,
        status: t::ThreadStatus::Idle,
        model: d.model.clone(),
        model_label: d.model.unwrap_or_default(),
        resolved_model: None,
        effort: d.effort,
        effort_levels: Vec::new(),
        mode: d.mode.unwrap_or(t::PermissionMode::Auto),
        total_cost: 0.0,
        turn_elapsed_ms: None,
        context: None,
        needs_input: false,
        pending_question: false,
        plugin_source: None,
        session_id: None,
        outbox: Vec::new(),
        cache_expires_at: None,
        cache_ttl: None,
        parent: None,
        instructions: None,
        rules: t::PermissionRules { allow: Vec::new(), deny: Vec::new(), ask: Vec::new() },
        background: false,
        account: None,
    })
}

fn to_mode(mode: t::PermissionMode) -> proto::PermissionMode {
    match mode {
        t::PermissionMode::Auto => proto::PermissionMode::Auto,
        t::PermissionMode::Ask => proto::PermissionMode::Ask,
        t::PermissionMode::AcceptEdits => proto::PermissionMode::AcceptEdits,
        t::PermissionMode::Plan => proto::PermissionMode::Plan,
        t::PermissionMode::FullAccess => proto::PermissionMode::FullAccess,
    }
}

fn from_mode(mode: proto::PermissionMode) -> Option<t::PermissionMode> {
    Some(match mode {
        proto::PermissionMode::Auto => t::PermissionMode::Auto,
        proto::PermissionMode::Ask => t::PermissionMode::Ask,
        proto::PermissionMode::AcceptEdits => t::PermissionMode::AcceptEdits,
        proto::PermissionMode::Plan => t::PermissionMode::Plan,
        proto::PermissionMode::FullAccess => t::PermissionMode::FullAccess,
        proto::PermissionMode::Unknown => return None,
    })
}

// ---- Settings, answers, interrupt ----------------------------------------------------------

/// A setting for a remote thread or a draft.
pub enum Setting {
    /// The model, and whether this computer's user confirmed handing the
    /// thread over to another provider for it (the composer's question).
    Model(Option<String>, Handover),
    Effort(Option<String>),
    Mode(t::PermissionMode),
}

pub fn set(plugin: &str, thread: Remote, setting: Setting, cx: &mut App) {
    let qualified = thread.qualified();
    // A dismissed handover question ends here: nothing to send.
    if matches!(setting, Setting::Model(_, Handover::Withdraw)) {
        ASKED.with_borrow_mut(|asked| asked.remove(&qualified));
        return;
    }
    if let Some(draft) = acting_of(cx).and_then(|a| a.sends.draft_mut(&qualified))
        && draft.thread.is_none()
    {
        match setting {
            Setting::Model(model, _) => {
                // A new model takes its own efforts.
                draft.effort = None;
                draft.model = model;
            }
            Setting::Effort(effort) => draft.effort = effort,
            Setting::Mode(mode) => draft.mode = Some(to_mode(mode)),
        }
        touch(&qualified, cx);
        return;
    }
    if sends::is_draft(thread.id) {
        plugin_log!(plugin, "[remote] settings: the new thread started; set them on it");
        return;
    }
    let id = thread.id.to_owned();
    let (request, what) = match setting {
        Setting::Model(Some(model), handover) => {
            let summary = super::mirror(cx).and_then(|m| m.summary(thread));
            let asked = ASKED.with_borrow_mut(|asked| asked.remove(&qualified));
            let now = crate::store::now_unix();
            match model_pick(id, model, handover, summary, asked.as_ref(), now) {
                Pick::Send(request) => (request, "change the model"),
                Pick::Ask(question) => {
                    let model = question.model.clone();
                    ASKED.with_borrow_mut(|asked| asked.insert(qualified.clone(), question));
                    // A question the user can't see can't be answered.
                    if !crate::plugins::ask_handover(&qualified, &model, None, cx) {
                        ASKED.with_borrow_mut(|asked| asked.remove(&qualified));
                    }
                    return;
                }
            }
        }
        Setting::Effort(Some(effort)) => {
            (Request::SetEffort { thread: id, effort }, "change the effort")
        }
        Setting::Mode(mode) => {
            (Request::SetMode { thread: id, mode: to_mode(mode) }, "change the mode")
        }
        Setting::Model(None, _) | Setting::Effort(None) => {
            plugin_log!(
                plugin,
                "[remote] settings: going back to the default isn't available on another \
                 computer ({qualified})"
            );
            return;
        }
    };
    tell(thread.server, request, what, cx);
}

thread_local! {
    /// The handovers the composer asked this computer's user about, by
    /// qualified remote thread (see [`model_pick`]).
    static ASKED: std::cell::RefCell<HashMap<String, Asked>> =
        std::cell::RefCell::new(HashMap::new());
}

/// What a model pick for a remote thread comes to.
#[derive(Debug, PartialEq)]
pub(super) enum Pick {
    /// Ask the remote computer for it.
    Send(Request),
    /// Ask this computer's user first (the composer's question).
    Ask(Asked),
}

/// A model pick for remote thread `thread`, as last heard (`summary`).
/// Another provider's model for a thread bound there is a handover: the
/// composer's pick on the user's input ([`Handover::UserPick`]) asks, every
/// time, and only the question's answer ([`Handover::Answer`]) for the same
/// model, while the thread is on the same binding and soon after (`asked`,
/// at `now`), goes with a `transition`. Anything else, a plugin's change
/// included, confirms nothing, so the remote computer refuses a provider
/// change it sees rather than taking it on this computer's guess: also
/// when it isn't known which provider the thread runs on, or the thread
/// was bound there since it was last heard.
pub(super) fn model_pick(
    thread: String,
    model: String,
    handover: Handover,
    summary: Option<&proto::ThreadSummary>,
    asked: Option<&Asked>,
    now: u64,
) -> Pick {
    let plain = |thread, model| Request::SetModel {
        thread,
        model,
        effort: None,
        handover: false,
        transition: None,
    };
    let ends = summary.filter(|s| s.started).and_then(|s| {
        // Its provider's id, else the one its model names (an older Mac).
        let from = s.provider_id.clone().or_else(|| {
            [s.model_id.as_deref(), s.model.as_deref()]
                .into_iter()
                .flatten()
                .find_map(crate::agent::plugins::provider_of)
        })?;
        let to = crate::agent::plugins::provider_of(&model)?;
        (from != to).then_some((from, to, s.binding))
    });
    let users = matches!(handover, Handover::UserPick | Handover::Answer);
    let Some((from, to, generation)) = ends.filter(|_| users) else {
        return Pick::Send(plain(thread, model));
    };
    let answered = handover == Handover::Answer
        && asked.is_some_and(|a| a.answered_by(&model, None, generation, now));
    if !answered {
        return Pick::Ask(Asked { model, account: None, generation, at: now });
    }
    Pick::Send(Request::SetModel {
        thread,
        model,
        effort: None,
        handover: true,
        transition: Some(proto::Transition {
            from: proto::Binding { provider: from },
            to: proto::Binding { provider: to },
            generation,
        }),
    })
}

pub fn interrupt(thread: Remote, cx: &mut App) {
    if sends::is_draft(thread.id) {
        return;
    }
    tell(thread.server, Request::Stop { thread: thread.id.to_owned() }, "stop the thread", cx);
}

pub fn unqueue(thread: Remote, message: u64, cx: &mut App) {
    let request = Request::Unqueue { thread: thread.id.to_owned(), message };
    tell(thread.server, request, "take back the message", cx);
}

/// An answer to a prompt.
pub enum Answer {
    Permission { allow: bool, always: bool },
    Question(Vec<(String, String)>),
}

/// Answer the prompt on tool `tool` (as `thread-item` gives its id) of
/// remote thread `thread`: only while it's pending as last heard, bound to
/// its item's id there.
pub fn answer(thread: Remote, tool: &str, answer: Answer, cx: &mut App) {
    let question = matches!(answer, Answer::Question(_));
    let item = super::mirror(cx).and_then(|m| m.transcript(thread)).and_then(|held| {
        held.entries().find_map(|(item, _)| {
            let proto::ItemKind::Tool(t) = &item.kind else { return None };
            let id = item.meta.as_ref().and_then(|m| m.tool.as_ref()).map(|m| m.id.as_str());
            let named = id == Some(tool) || format!("remote-{}", item.id) == tool;
            let pending = if question {
                !t.questions.is_empty() && t.answers.is_empty()
            } else {
                matches!(t.permission, Some(proto::Permission::Pending { .. }))
            };
            (named && pending).then_some(item.id)
        })
    });
    let Some(item) = item else {
        let name = server_name(thread.server, cx);
        let body = Some("It was answered already, or it's gone.".to_owned());
        return toast(thread.server, format!("That prompt on {name} isn't waiting"), body, cx);
    };
    let id = thread.id.to_owned();
    let request = match answer {
        Answer::Permission { allow, always } => {
            Request::AnswerPermission { thread: id, item, allow, remember: always }
        }
        Answer::Question(answers) => Request::AnswerQuestion {
            thread: id,
            item,
            answers: answers
                .into_iter()
                .map(|(question, answer)| proto::Answer { question, answer })
                .collect(),
        },
    };
    tell(thread.server, request, "answer the prompt", cx);
}

// ---- Seen, details, models -----------------------------------------------------------------

/// The user looked at qualified thread `thread`: tell its computer, if its
/// result was unseen there.
pub fn mark_seen(thread: &str, cx: &mut App) {
    let Some(remote) = ids::remote(thread) else { return };
    let unseen = super::mirror(cx).and_then(|m| m.summary(remote)).is_some_and(|s| s.unseen);
    if unseen {
        let id = remote.id.to_owned();
        link(remote.server, Box::new(move |s: &mut Session| s.mark_seen(&id)), cx);
    }
    let alert = acting_of(cx).and_then(|a| a.alerts.seen(thread));
    if let Some(alert) = alert {
        post(remote.server, alert, cx);
    }
}

/// Item `item` of remote thread `thread` was expanded: fetch what its eager
/// form cut short (once per revision; the link keeps what came).
pub fn expanded(thread: Remote, item: u64, cx: &mut App) {
    let Some(held) = super::mirror(cx).and_then(|m| m.transcript(thread)) else { return };
    let Some(found) = held.item(item) else { return };
    let parts = detail_parts(found);
    if parts.is_empty() {
        return;
    }
    let started = cx.global_mut::<Remotes>().mirror.detail_asked(thread, item, &parts);
    if !started {
        return;
    }
    let id = thread.id.to_owned();
    link(
        thread.server,
        Box::new(move |s: &mut Session| {
            for part in parts {
                s.request_detail(&id, item, part);
            }
        }),
        cx,
    );
}

/// What of `item` its eager form cut short.
fn detail_parts(item: &proto::Item) -> Vec<DetailPart> {
    let proto::ItemKind::Tool(tool) = &item.kind else { return Vec::new() };
    let Some(meta) = item.meta.as_ref().and_then(|m| m.tool.as_ref()) else { return Vec::new() };
    let mut parts = Vec::new();
    if meta.input_bytes > tool.input.len() as u64 {
        parts.push(DetailPart::ToolInput);
    }
    let shown = tool.output.as_ref().map_or(0, |o| o.text.len() as u64);
    if meta.output_bytes.is_some_and(|total| total > shown) {
        parts.push(DetailPart::ToolOutput);
    }
    if meta.sub_steps > 0 {
        parts.push(DetailPart::SubSteps);
    }
    parts
}

/// Ask server `server` for the models of folder `cwd` there, unless they
/// came (or are coming) on this connection.
pub fn want_models(server: &str, cwd: &str, cx: &mut App) {
    let connected = super::mirror(cx)
        .and_then(|m| m.server(server))
        .is_some_and(|s| s.info.state == ServerState::Connected);
    let key = (server.to_owned(), cwd.to_owned());
    let Some(acting) = acting_of(cx) else { return };
    if !connected || matches!(acting.models.get(&key), Some(Models::Loading | Models::Ready(_))) {
        return;
    }
    acting.models.insert(key.clone(), Models::Loading);
    let request = Request::Models { cwd: Some(cwd.to_owned()) };
    ask(
        server,
        request,
        None,
        move |result, cx| {
            let models = match result {
                Ok(Response::Models { models }) => Models::Ready(models),
                _ => Models::Failed,
            };
            if let Some(acting) = acting_of(cx) {
                acting.models.insert(key, models);
            }
            interests::bump(Change::topics(Topics::of(Topic::Models).with(Topic::Threads)), cx);
        },
        cx,
    );
}

/// The models remote thread (or draft) `thread` can use, once they came.
pub fn models(thread: &str, cx: &App) -> Option<Vec<h::RemoteModel>> {
    let remote = ids::remote(thread)?;
    let remotes = cx.try_global::<Remotes>()?;
    let cwd = match remotes.acting.sends.draft(thread) {
        Some(d) => d.project.clone(),
        None => remotes.mirror.summary(remote)?.cwd.clone(),
    };
    let Models::Ready(models) = remotes.acting.models.get(&(remote.server.to_owned(), cwd))? else {
        return None;
    };
    Some(
        models
            .iter()
            .map(|m| h::RemoteModel {
                // Stage 5 (#450): the owner's accounts, when it grants them.
                account: None,
                account_name: None,
                value: m.value.clone(),
                display_name: m.display_name.clone(),
                description: m.description.clone(),
                provider: m.provider.clone(),
                effort_levels: m.effort_levels.clone(),
                default: m.default,
            })
            .collect(),
    )
}

/// A view started showing remote thread `thread` of `server`.
pub fn shown(server: &str, thread: &str, cx: &mut App) {
    let cwd = super::mirror(cx)
        .and_then(|m| m.summary(Remote { server, id: thread }))
        .map(|s| s.cwd.clone());
    if let Some(cwd) = cwd {
        want_models(server, &cwd, cx);
    }
}

// ---- What links bring ----------------------------------------------------------------------

/// What a link's changes bring beyond the lists and transcripts.
pub struct Extra {
    pub held: Option<Vec<HeldOp>>,
    pub notifications: Vec<proto::Notification>,
    pub withdrawn: Vec<String>,
    pub details: Vec<DetailUpdate>,
    /// The connection came back.
    pub connected: bool,
}

/// Server `server`'s changes reached the mirror (`applied`); `extra` is
/// what else came with them.
pub fn drained(server: &str, extra: Extra, applied: &Applied, cx: &mut App) {
    if extra.connected {
        // Models, and pictures that failed, are asked again on this connection.
        if let Some(acting) = acting_of(cx) {
            acting.models.retain(|(s, _), m| s != server || matches!(m, Models::Ready(_)));
        }
        cx.global_mut::<Remotes>().pictures.reconnected(server);
    }
    // Uploads that failed with the last connection go again on this one,
    // once it's there: connected, or its project list came (a reconnect
    // taken in one batch says so only with its list).
    let synced = super::mirror(cx).and_then(|m| m.server(server)).is_some_and(|s| s.synced);
    let fresh = extra.connected || (applied.list && synced);
    if fresh && let Some(acting) = acting_of(cx) {
        acting.sends.connected(server);
    }
    if let Some(held) = extra.held {
        let targets = acting_of(cx).map(|a| a.sends.held(server, &held)).unwrap_or_default();
        for target in targets {
            touch(&target, cx);
        }
    }
    for update in extra.details {
        let thread = update.key.thread.clone();
        let changed = cx.global_mut::<Remotes>().mirror.detail(server, update);
        if let Some(count) = changed {
            super::routing::items_changed(qualify(server, &thread), count, cx);
        }
    }
    // What the lists say settles alerts first: a notification in the same
    // batch is newer than they are.
    let mut alerts = Vec::new();
    let mut seen = Vec::new();
    for thread in &applied.threads {
        let Some(remote) = ids::remote(thread) else { continue };
        let summary = super::mirror(cx).and_then(|m| m.summary(remote)).cloned();
        let Some(acting) = acting_of(cx) else { return };
        match summary {
            Some(s) => {
                alerts.extend(acting.alerts.summary(server, &s));
                if s.unseen {
                    seen.push(thread.clone());
                }
            }
            None => alerts.extend(acting.alerts.removed(server, remote.id)),
        }
    }
    let name = server_name(server, cx);
    let Some(acting) = acting_of(cx) else { return };
    for thread in extra.withdrawn {
        alerts.extend(acting.alerts.withdrawn(server, &thread));
    }
    for note in &extra.notifications {
        alerts.push(acting.alerts.notified(server, &name, note));
    }
    for alert in alerts {
        post(server, alert, cx);
    }
    // A turn that ended while the user is in its thread here has been seen.
    for thread in seen {
        if crate::plugins::screen::in_thread(&thread, cx) {
            mark_seen(&thread, cx);
        }
    }
    if fresh {
        pump(cx);
    }
}

/// Post or take back an alert.
fn post(server: &str, alert: Alert, cx: &mut App) {
    match alert {
        Alert::Post { key, thread, kind, level, title, body, sticky } => {
            let spec = t::NotificationSpec {
                key,
                kind: kind.into(),
                level: match level {
                    alerts::Level::Success => t::NotificationLevel::Success,
                    alerts::Level::Warning => t::NotificationLevel::Warning,
                    alerts::Level::Error => t::NotificationLevel::Error,
                    alerts::Level::Info => t::NotificationLevel::Info,
                },
                title,
                body,
                open: Some(format!("thread:{thread}")),
                actions: Vec::new(),
                sticky,
            };
            let name = server_name(server, cx);
            notifications::notify(notifications::next_id(), SOURCE, &name, spec, cx);
        }
        Alert::Withdraw { key } => notifications::withdraw(SOURCE, &key, cx),
    }
}

/// Server `server` (named `name`) was paired again: its sends from the old
/// pairing stop, their drafts and text kept ([`sends::Sends::repaired`]).
pub fn repaired(server: &str, name: &str, cx: &mut App) {
    let Some(acting) = acting_of(cx) else { return };
    let targets = acting.sends.repaired(server, name);
    for target in &targets {
        touch(target, cx);
    }
    arm(cx);
}

/// Server `server` was forgotten: its sends, drafts, alerts, models, pins
/// and the places of it in the recent list go.
pub fn forgotten(server: &str, cx: &mut App) {
    if cx.has_global::<Remotes>() {
        cx.global_mut::<Remotes>().pictures.forget_server(server);
    }
    let qualified = qualify(server, "");
    // `thread:remote:<server>:…`, `project:remote:<server>:…`, and its
    // panels, `remote:<server>:panel:…`.
    let names_it = |key: &str| {
        key.starts_with(&qualified)
            || key.split_once(':').is_some_and(|(_, rest)| rest.starts_with(&qualified))
    };
    crate::plugins::recent::forget(names_it, cx);
    let Some(acting) = acting_of(cx) else { return };
    acting.sends.forget_server(server);
    acting.models.retain(|(s, _), _| s != server);
    let prefix = qualify(server, "");
    let before = acting.pins.len();
    acting.pins.retain(|project, _| !project.starts_with(&prefix));
    let pins_changed = acting.pins.len() != before;
    let alerts = acting.alerts.forget_server(server);
    for alert in alerts {
        post(server, alert, cx);
    }
    if pins_changed {
        save_pins(cx);
    }
    arm(cx);
}

// ---- Pins ----------------------------------------------------------------------------------

/// The pinned threads of remote project `project` (qualified).
pub fn pinned(project: &str, cx: &App) -> Vec<String> {
    cx.try_global::<Remotes>().and_then(|r| r.acting.pins.get(project).cloned()).unwrap_or_default()
}

/// Pin remote thread `thread` at `to` among its project's pins (none:
/// last), or take it out (`to` is `None` and `unpin`).
pub fn pin(thread: Remote, to: Option<usize>, unpin: bool, cx: &mut App) {
    let Some(project) = super::mirror(cx)
        .and_then(|m| m.summary(thread))
        .map(|s| qualify(thread.server, &s.project))
    else {
        return;
    };
    let qualified = thread.qualified();
    let Some(acting) = acting_of(cx) else { return };
    let pins = acting.pins.entry(project.clone()).or_default();
    let before = pins.clone();
    pins.retain(|p| *p != qualified);
    if !unpin {
        let at = to.unwrap_or(usize::MAX).min(pins.len());
        pins.insert(at, qualified);
    }
    if *pins == before {
        return;
    }
    if pins.is_empty() {
        acting.pins.remove(&project);
    }
    save_pins(cx);
    interests::bump(Change::topics(Topics::of(Topic::Threads)), cx);
}

/// Save the pins (ids only), off the main thread. The newest save wins:
/// each checks, under Settings' own lock, that it's still the newest.
fn save_pins(cx: &mut App) {
    static LATEST: AtomicU64 = AtomicU64::new(0);
    let Some(acting) = acting_of(cx) else { return };
    let pins = acting.pins.clone();
    let seq = LATEST.fetch_add(1, Ordering::SeqCst) + 1;
    cx.background_spawn(async move {
        let saved = crate::settings::update(|s| {
            if LATEST.load(Ordering::SeqCst) == seq {
                s.remote_pins = pins;
            }
        });
        if let Err(err) = saved {
            log!("[computers] couldn't save the pins of remote threads: {err}");
        }
    })
    .detach();
}
