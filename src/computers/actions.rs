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
//! - **Models** and Claude accounts are the computer's, for the thread's
//!   project, asked for when a view shows the thread or a draft is made,
//!   and kept per connection: a reconnect asks again.
//! - **Seen** is the computer's: a visit here tells it.
//! - **Alerts** come from the computer's own notifications ([`Alerts`]).
//! - **Pictures** come when drawn, into memory (`images.rs`).
//! - **Pins** are this computer's own, by qualified id, saved in Settings.
//! - **Drafts** whose thread hasn't started are saved in Settings too, as
//!   the user set them up ([`sends::SavedDraft`]).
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
};

/// Where the app's alerts and toasts about other computers come from.
pub const SOURCE: &str = "hal.remote";

/// The models a computer offers for a folder there, with its providers'
/// accounts (each the default first).
#[derive(Debug)]
enum Models {
    /// Asked, no answer yet (nothing came before).
    Loading,
    /// The models, the accounts by provider (an older computer's Claude
    /// list as `hal.claude`'s: [`proto::ProviderAccounts::catalog`]), and
    /// the effort a new thread starts at with none given
    /// ([`Response::Models::effort`]).
    Ready {
        models: Vec<proto::Model>,
        accounts: Vec<proto::ProviderAccounts>,
        effort: Option<String>,
    },
    Failed,
}

/// What acting on other computers keeps (in [`Remotes`]).
#[derive(Default)]
pub struct Acting {
    pub sends: Sends,
    alerts: Alerts,
    /// By (server, folder there).
    models: HashMap<(String, String), Models>,
    /// The request each folder's catalog waits for, by number: only its
    /// answer is kept.
    asked: HashMap<(String, String), u64>,
    /// Pinned threads by qualified project, in order (qualified ids).
    pins: BTreeMap<String, Vec<String>>,
    /// The timer for the earliest send waiting here to run out, and when.
    timer: Option<(u64, gpui::Task<()>)>,
    /// Each computer's archived threads, and a fork to go to once listed.
    pub ops: super::thread_ops::Ops,
    /// The drafts last given to Settings (none: not since launch).
    saved_drafts: Option<Vec<sends::SavedDraft>>,
}

impl Acting {
    /// What Settings kept: the pins, and the drafts of the computers still
    /// `paired`.
    pub fn load(
        pins: BTreeMap<String, Vec<String>>,
        drafts: Vec<sends::SavedDraft>,
        paired: impl Fn(&str) -> bool,
    ) -> Self {
        let mut acting = Acting { pins, ..Acting::default() };
        acting.sends.restore_drafts(drafts, paired);
        acting
    }

    /// Server `server` connected again: the folders to ask again, those
    /// its catalogs are for and its drafts' (one made while it was offline
    /// was never asked). The catalogs stay until the answers come.
    fn reconnected(&mut self, server: &str) -> Vec<String> {
        let ours = |(s, _): &(String, String)| s == server;
        let mut folders: Vec<String> =
            self.models.keys().filter(|k| ours(k)).map(|(_, cwd)| cwd.clone()).collect();
        // The last connection's requests are answered no more.
        self.asked.retain(|k, _| !ours(k));
        folders.extend(self.sends.draft_folders(server));
        folders.sort();
        folders.dedup();
        folders
    }

    /// Request `asked` for `key`'s catalog answered `models`. Kept only if
    /// it's the request still waited for: a later ask (after a reconnect)
    /// wins over an earlier one's late answer.
    /// A failed answer leaves a list that came before as it is.
    fn answered(&mut self, key: &(String, String), asked: u64, models: Models) -> bool {
        match self.asked.entry(key.clone()) {
            std::collections::hash_map::Entry::Occupied(e) if *e.get() == asked => {
                e.remove();
            }
            _ => return false,
        }
        let Some(entry) = self.models.get_mut(key) else { return false };
        if !(matches!(models, Models::Failed) && matches!(entry, Models::Ready { .. })) {
            *entry = models;
        }
        true
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

pub(super) fn acting_of(cx: &mut App) -> Option<&mut Acting> {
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
pub(super) fn link(server: &str, change: super::model::Change, cx: &App) -> bool {
    cx.try_global::<Global_>().is_some_and(|g| g.model.run_on(server, change))
}

/// What reads `remote-sends`, `remote-draft` or a thread's items draws again.
fn touch(target: &str, cx: &mut App) {
    let topics = Topics::of(Topic::Threads).with(Topic::ThreadItems);
    interests::bump(Change { topics, thread: Some(target.to_owned()), ..Change::default() }, cx);
}

/// Tell the user something about `server` went wrong (a toast).
pub(super) fn toast(server: &str, title: String, body: Option<String>, cx: &mut App) {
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
pub(super) fn ask(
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
pub(super) fn tell(server: &str, request: Request, what: &'static str, cx: &mut App) {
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
/// user, in `envelope`: with no sender, a built-in sends it for the user (a
/// plugin can't send on its own behalf to another computer, which would
/// show it as the user's); a draft's first message starts its thread as
/// the role its [`crate::thread::ROLE_META`] names (the composer's
/// Orchestrate), as that computer gives it.
pub fn send(
    plugin: &str,
    thread: Remote,
    text: String,
    attachments: &[t::Attachment],
    queue: bool,
    envelope: &crate::thread::Envelope,
    cx: &mut App,
) {
    let qualified = thread.qualified();
    if envelope.sender.is_some() {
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
    let role = envelope.meta.get(crate::thread::ROLE_META).cloned();
    let op = match acting.sends.add_as(thread.server, thread.id, text, count, queue, role, now_ms())
    {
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
    /// `handle`: the composer's (`outgoing`), if it came from there.
    Held {
        image: std::sync::Arc<gpui::Image>,
        media_type: String,
        name: String,
        handle: Option<String>,
    },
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
                    handle: Some(a.path.clone()),
                });
            }
            // A picture of a message on another computer (a fork's draft):
            // sent again from memory.
            if super::images::is_picture(&a.path) {
                let gone = || format!("{} is no longer held: attach it again.", a.name);
                let image = super::images::held(&a.path, cx).ok_or_else(gone)?;
                let media_type = image.format.mime_type().to_owned();
                return Ok(ToSend::Held { image, media_type, name: a.name.clone(), handle: None });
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
            ToSend::Held { image, media_type, name, handle } => Ok(Image {
                name: name.clone(),
                media_type: media_type.clone(),
                bytes: image.bytes.as_slice().into(),
                handle: handle.clone(),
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
                    handle: None,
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
        let sends::What::NewThread { draft, .. } = &send.what else { return None };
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
    save_drafts(cx);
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

/// Cancel, retry or forget send `id` ([`sends::Send::id`]), under the op
/// it goes under now.
pub fn act_on_send(id: &str, action: h::RemoteSendAction, cx: &mut App) -> Result<(), String> {
    let acting = acting_of(cx).ok_or("No computers are paired.")?;
    let op = acting.sends.op_of(id).ok_or("That send is gone.")?.to_owned();
    let op = op.as_str();
    acting.sends.check(op, send_action(action), now_ms())?;
    let target = acting.sends.get(op).map(sends::Send::target).ok_or("That send is gone.")?;
    match action {
        h::RemoteSendAction::Cancel => {
            if let Some(d) = acting.sends.cancel(op)? {
                run(d, cx);
            }
        }
        h::RemoteSendAction::Retry => acting.sends.retry(op, now_ms())?,
        h::RemoteSendAction::Dismiss => {
            // Put back to edit (the composer's Edit dismisses it): its
            // pictures are the composer's again, so they can still be sent.
            let images = acting.sends.get(op).map(|s| s.images.clone()).unwrap_or_default();
            acting.sends.dismiss(op)?;
            let outgoing = cx.default_global::<outgoing::Outgoing>();
            for image in images {
                if let Some(handle) = image.handle {
                    outgoing.hold_at(handle, image.bytes.to_vec(), image.media_type, image.name);
                }
            }
        }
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

/// Whether `action` can be done to send `id` ([`sends::Send::id`]) now
/// (for the host call).
pub fn check_send(id: &str, action: h::RemoteSendAction, cx: &App) -> Result<(), String> {
    let remotes = cx.try_global::<Remotes>().ok_or("No computers are paired.")?;
    let op = remotes.acting.sends.op_of(id).ok_or("That send is gone.")?;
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
            id: s.id.clone(),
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
    // A folder, or the computer's "No project" group (its first message
    // asks for a chat with no project: [`sends::Sends`]).
    if !known || !(folder.id.starts_with('/') || folder.id == proto::PROJECTLESS_KEY) {
        plugin_log!(plugin, "[remote] new-thread: no paired computer has {}", folder.qualified());
        return;
    }
    let Some(acting) = acting_of(cx) else { return };
    let id = acting.sends.new_draft(folder.server, folder.id);
    save_drafts(cx);
    // Asked again: the default follows the thread the computer used last.
    want_models(folder.server, folder.id, true, cx);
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

/// A change to a new remote thread before its first message (its first
/// message takes the worktree choice with it: [`sends::What::NewThread`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DraftChange {
    /// Start in another of its computer's projects (the path there).
    Folder(String),
    /// Start in a new git worktree of its project.
    NewWorktree,
}

/// The project of draft `id`'s computer, as listed, that `folder` (qualified)
/// names: where the draft may start instead. `Ok`: its path there.
pub fn draft_folder(id: &str, folder: &str, cx: &App) -> Result<String, String> {
    let (draft, project) = draft_project(id, Some(folder), cx)?;
    if draft.thread.is_some() {
        return Err("The new thread has started: it can't move to another project.".into());
    }
    Ok(project.path.clone())
}

/// Draft `id`, and its computer's project that `folder` (qualified, or none:
/// the draft's own) names.
fn draft_project<'a>(
    id: &str,
    folder: Option<&str>,
    cx: &'a App,
) -> Result<(&'a sends::Draft, &'a proto::Project), String> {
    let remotes = cx.try_global::<Remotes>().ok_or("Other computers aren't loaded yet.")?;
    let draft = remotes.acting.sends.draft(id).ok_or("That new thread is gone.")?;
    let path = match folder.map(ids::remote) {
        None => draft.project.as_str(),
        Some(Some(f)) if f.server == draft.server => f.id,
        Some(_) => return Err("A new thread stays on its own computer.".into()),
    };
    let server = remotes.mirror.server(&draft.server).ok_or("That computer isn't paired.")?;
    let project = (server.projects.iter())
        .find(|p| p.path == path)
        .ok_or_else(|| format!("{path} isn't a project there any more."))?;
    Ok((draft, project))
}

/// New remote thread `id`'s place, for the worktree choice: its project's
/// folder as a main checkout, when its computer says it's a git repository.
pub fn draft_location(id: &str, cx: &App) -> Option<t::WorkLocation> {
    let (draft, project) = draft_project(id, None, cx).ok()?;
    let folder = qualify(&draft.server, &project.path);
    (project.git == Some(true) && draft.thread.is_none()).then(|| t::WorkLocation {
        dir: folder.clone(),
        checkout: Some(folder),
        branch: None,
        commit: None,
        worktree: false,
        worktree_status: None,
    })
}

/// Make `change` to draft `id`, if what it starts with can still change.
pub fn change_draft(id: &str, change: DraftChange, cx: &mut App) {
    // Its first message went meanwhile: it starts as it was.
    let Some(draft) = acting_of(cx).and_then(|a| a.sends.editable_draft(id)) else { return };
    match change {
        DraftChange::Folder(path) => {
            draft.project = path;
            draft.new_worktree = false;
            let (server, path) = (draft.server.clone(), draft.project.clone());
            want_models(&server, &path, false, cx);
        }
        DraftChange::NewWorktree => draft.new_worktree = true,
    }
    save_drafts(cx);
    touch(id, cx);
}

/// Whether a draft just started remote thread `thread` and the server's
/// listing hasn't included it yet.
pub fn is_unlisted_started_draft(thread: Remote, cx: &App) -> bool {
    cx.try_global::<Remotes>()
        .is_some_and(|r| r.acting.sends.has_unlisted_started(thread.server, thread.id))
}

/// Draft `id` as a thread's info: what plugins showing a thread read. On
/// its computer's default model, the effort it starts at is that
/// computer's pick unless one was chosen.
pub fn draft_info(id: &str, cx: &App) -> Option<t::ThreadInfo> {
    let d = draft(id, cx)?;
    let effort = d.effort.or_else(|| {
        let remotes = cx.try_global::<Remotes>()?;
        match remotes.acting.models.get(&(d.server.clone(), d.path.clone()))? {
            Models::Ready { effort, .. } if d.model.is_none() => effort.clone(),
            _ => None,
        }
    });
    Some(t::ThreadInfo {
        id: d.id,
        title: None,
        cwd: d.project,
        status: t::ThreadStatus::Idle,
        model: d.model.clone(),
        model_label: d.model.unwrap_or_default(),
        resolved_model: None,
        effort,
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
        unread_from: u64::MAX,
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
    Model(Option<String>),
    /// A model menu's row: a model, on an account of its provider if it
    /// names one.
    ModelAndAccount {
        model: String,
        account: Option<String>,
    },
    Effort(Option<String>),
    Mode(t::PermissionMode),
}

/// What setting `setting` on started thread `id` asks of its computer,
/// and what it's called for a toast; `now`: the account its list last
/// said, when the model is its provider's ([`runs_on`]). None: going back to the default, which remote threads can't.
fn setting_request(
    id: &str,
    setting: Setting,
    now: Option<&str>,
) -> Option<(Request, &'static str)> {
    let thread = id.to_owned();
    Some(match setting {
        // The composer asks before a started thread goes to another
        // provider, so a provider change here is a confirmed handover.
        Setting::Model(Some(model)) => (
            Request::SetModel { thread, model, effort: None, handover: true, account: None },
            "change the model",
        ),
        // One request: the computer moves the account, then changes the
        // model. The account shows once its list says so.
        Setting::ModelAndAccount { model, account } => {
            let account = account.filter(|a| now != Some(a.as_str()));
            (
                Request::SetModel { thread, model, effort: None, handover: true, account },
                "change the model",
            )
        }
        Setting::Effort(Some(effort)) => {
            (Request::SetEffort { thread, effort }, "change the effort")
        }
        Setting::Mode(mode) => {
            (Request::SetMode { thread, mode: to_mode(mode) }, "change the mode")
        }
        Setting::Model(None) | Setting::Effort(None) => return None,
    })
}

pub fn set(plugin: &str, thread: Remote, setting: Setting, cx: &mut App) {
    let qualified = thread.qualified();
    let default = default_model(&qualified, cx);
    if let Some(draft) = acting_of(cx).and_then(|a| a.sends.editable_draft(&qualified)) {
        match setting {
            Setting::Model(model) => {
                // A new model takes its own efforts; another provider's
                // starts on its own default account.
                draft.effort = None;
                let provider = |m: Option<&str>| m.map(proto::provider_of).map(str::to_owned);
                let now = provider(draft.model.as_deref().or(default.as_deref()));
                if provider(model.as_deref()) != now {
                    draft.account = None;
                }
                draft.model = model;
            }
            Setting::ModelAndAccount { model, account } => {
                let current = draft.model.clone().or(default);
                draft.pick(model, account, current.as_deref());
            }
            Setting::Effort(effort) => draft.effort = effort,
            Setting::Mode(mode) => draft.mode = Some(to_mode(mode)),
        }
        save_drafts(cx);
        touch(&qualified, cx);
        return;
    }
    if sends::is_draft(thread.id) {
        let waiting = cx
            .try_global::<Remotes>()
            .and_then(|r| r.acting.sends.draft(&qualified))
            .is_some_and(|d| d.thread.is_none());
        let why = if waiting {
            "its first message is on its way"
        } else {
            "the new thread started; set them on it"
        };
        plugin_log!(plugin, "[remote] settings: {why} ({qualified})");
        return;
    }
    let now = match &setting {
        Setting::ModelAndAccount { model, .. } => runs_on(&qualified, model, cx),
        _ => None,
    };
    let Some((request, what)) = setting_request(thread.id, setting, now.as_deref()) else {
        plugin_log!(
            plugin,
            "[remote] settings: going back to the default isn't available on another \
             computer ({qualified})"
        );
        return;
    };
    tell(thread.server, request, what, cx);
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

/// Secret request `id` on one of `server`'s threads, as last heard: its
/// thread and the request.
pub fn secret_request(server: &str, id: &str, cx: &App) -> Option<(String, proto::SecretRequest)> {
    let threads = &super::mirror(cx)?.server(server)?.threads;
    threads.iter().find_map(|(thread, summary)| {
        let request = summary.secret_requests.iter().find(|r| r.id == id)?;
        Some((thread.clone(), request.clone()))
    })
}

/// Answer secret request `id` on `server`'s thread `thread` (none:
/// decline), as a phone does: the value goes only to that computer, which
/// stores it. `then` gets the computer's reason if it didn't take it.
pub fn answer_secret(
    server: &str,
    thread: String,
    id: String,
    value: Option<String>,
    cx: &mut App,
    then: impl FnOnce(Result<(), String>, &mut App) + 'static,
) {
    let value = value.map(proto::SecretValue);
    let request = Request::AnswerSecret { thread, secret: id, value };
    ask(
        server,
        request,
        None,
        move |result, cx| then(result.map(drop).map_err(|e| e.to_string()), cx),
        cx,
    );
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
/// came (or are coming) on this connection; `again`: even if they came
/// (what came stays until the answer does).
pub fn want_models(server: &str, cwd: &str, again: bool, cx: &mut App) {
    let connected = super::mirror(cx)
        .and_then(|m| m.server(server))
        .is_some_and(|s| s.info.state == ServerState::Connected);
    let key = (server.to_owned(), cwd.to_owned());
    let Some(acting) = acting_of(cx) else { return };
    match acting.models.get(&key) {
        _ if !connected => return,
        Some(Models::Loading) => return,
        Some(Models::Ready { .. }) if !again => return,
        Some(Models::Ready { .. } | Models::Failed) | None => {}
    }
    fetch_models(key, cx);
}

/// Ask `key`'s server for its models and accounts for `key`'s folder. What
/// came before stays until the answer does.
fn fetch_models(key: (String, String), cx: &mut App) {
    static ASKED: AtomicU64 = AtomicU64::new(0);
    let asked = ASKED.fetch_add(1, Ordering::Relaxed);
    let Some(acting) = acting_of(cx) else { return };
    acting.asked.insert(key.clone(), asked);
    if !matches!(acting.models.get(&key), Some(Models::Ready { .. })) {
        acting.models.insert(key.clone(), Models::Loading);
    }
    let server = key.0.clone();
    let request = Request::Models { cwd: Some(key.1.clone()) };
    ask(
        &server,
        request,
        None,
        move |result, cx| {
            let models = match result {
                Ok(Response::Models { models, accounts, effort, provider_accounts }) => {
                    let accounts = proto::ProviderAccounts::catalog(accounts, provider_accounts);
                    Models::Ready { models, accounts, effort }
                }
                _ => Models::Failed,
            };
            let kept = acting_of(cx).is_some_and(|a| a.answered(&key, asked, models));
            if kept {
                interests::bump(Change::topics(Topics::of(Topic::Models).with(Topic::Threads)), cx);
            }
        },
        cx,
    );
}

/// The models and accounts (by provider) remote thread (or draft)
/// `thread`'s computer offers for its folder, once they came.
fn catalog<'a>(
    thread: &str,
    cx: &'a App,
) -> Option<(&'a [proto::Model], &'a [proto::ProviderAccounts])> {
    let remote = ids::remote(thread)?;
    let remotes = cx.try_global::<Remotes>()?;
    let cwd = match remotes.acting.sends.draft(thread) {
        Some(d) => d.project.clone(),
        None => remotes.mirror.summary(remote)?.cwd.clone(),
    };
    match remotes.acting.models.get(&(remote.server.to_owned(), cwd))? {
        Models::Ready { models, accounts, .. } => Some((models, accounts)),
        Models::Loading | Models::Failed => None,
    }
}

/// The model a new thread in `thread`'s folder gets when it names none.
fn default_model(thread: &str, cx: &App) -> Option<String> {
    let (models, _) = catalog(thread, cx)?;
    models.iter().find(|m| m.default).or_else(|| models.first()).map(|m| m.value.clone())
}

/// The accounts of remote thread (or draft) `thread`'s computer, each
/// provider's the default first: none for a provider with under two, or
/// before its models came. Each lists the model values it offers, always
/// (an account that names none offers all of its provider's there), so its
/// models say which provider it is: ids can repeat across providers.
pub fn accounts(thread: &str, cx: &App) -> Vec<h::RemoteAccount> {
    let Some((models, accounts)) = catalog(thread, cx) else { return Vec::new() };
    let mut out = Vec::new();
    for p in accounts.iter().filter(|p| p.accounts.len() > 1) {
        let all: Vec<String> = models
            .iter()
            .filter(|m| proto::provider_of(&m.value) == p.provider)
            .map(|m| m.value.clone())
            .collect();
        for a in &p.accounts {
            let models = if a.models.is_empty() { all.clone() } else { a.models.clone() };
            // Nothing to pick it with here.
            if models.is_empty() {
                continue;
            }
            let (id, name, initials) = (a.id.clone(), a.name.clone(), a.initials.clone());
            out.push(h::RemoteAccount { id, name, initials, models });
        }
    }
    out
}

/// The account remote thread (or draft) `thread` runs on: a draft's
/// pick, a started thread's as its computer's list last said (none until
/// it says, never a guessed default). It is its model's provider's.
pub fn account(thread: &str, cx: &App) -> Option<String> {
    let remote = ids::remote(thread)?;
    let remotes = cx.try_global::<Remotes>()?;
    if sends::is_draft(remote.id) {
        return remotes.acting.sends.draft(thread)?.account.clone();
    }
    let summary = remotes.mirror.summary(remote)?;
    Some(summary.provider_account.as_ref().or(summary.account.as_ref())?.id.clone())
}

/// The account remote thread (or draft) `thread` is on, if it runs on
/// `model`'s provider, for telling a move from a model change:
/// [`account`], and for a draft that names none, its computer's default
/// for that provider. None on another provider: there the same id is
/// another account.
pub fn runs_on(thread: &str, model: &str, cx: &App) -> Option<String> {
    let remote = ids::remote(thread)?;
    let remotes = cx.try_global::<Remotes>()?;
    let draft = sends::is_draft(remote.id);
    let now = if draft {
        remotes.acting.sends.draft(thread)?.model.clone().or_else(|| default_model(thread, cx))
    } else {
        let summary = remotes.mirror.summary(remote)?;
        summary.model_id.clone().or_else(|| summary.model.clone())
    };
    // A thread whose model its list doesn't name (an older computer's)
    // counts as on it.
    let provider = proto::provider_of(model);
    if now.as_deref().is_some_and(|now| proto::provider_of(now) != provider) {
        return None;
    }
    account(thread, cx).or_else(|| {
        let (_, accounts) = catalog(thread, cx).filter(|_| draft)?;
        let list = &accounts.iter().find(|p| p.provider == provider)?.accounts;
        list.first().filter(|_| list.len() > 1).map(|a| a.id.clone())
    })
}

/// The models remote thread (or draft) `thread` can use, once they came.
pub fn models(thread: &str, cx: &App) -> Option<Vec<h::RemoteModel>> {
    let (models, _) = catalog(thread, cx)?;
    Some(
        models
            .iter()
            .map(|m| h::RemoteModel {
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

/// The icons and groups of the models remote thread (or draft) `thread`
/// can use, as `provider-facts` gives them: `{"providers": {}, "models":
/// {value: {"icon": …, "group": …}}}`. Empty until they came, or from an
/// older computer, which sends neither.
pub fn model_facts(thread: &str, cx: &App) -> serde_json::Value {
    let mut models = serde_json::Map::new();
    for m in catalog(thread, cx).map(|(models, _)| models).into_iter().flatten() {
        let mut facts = serde_json::Map::new();
        if let Some(icon) = &m.icon {
            facts.insert("icon".into(), icon.clone().into());
        }
        if let Some(group) = &m.group {
            facts.insert("group".into(), group.clone().into());
        }
        // By the names plugins read (`PermissionMode`'s variants).
        let modes: Vec<&str> = m.modes.iter().filter_map(|mode| mode_name(*mode)).collect();
        if !modes.is_empty() {
            facts.insert("modes".into(), modes.into());
        }
        if !facts.is_empty() {
            models.insert(m.value.clone(), facts.into());
        }
    }
    serde_json::json!({ "providers": {}, "models": models })
}

/// A mode as plugins name it, if this build knows it.
fn mode_name(mode: proto::PermissionMode) -> Option<&'static str> {
    Some(match mode {
        proto::PermissionMode::Auto => "Auto",
        proto::PermissionMode::Ask => "Ask",
        proto::PermissionMode::AcceptEdits => "AcceptEdits",
        proto::PermissionMode::Plan => "Plan",
        proto::PermissionMode::FullAccess => "FullAccess",
        proto::PermissionMode::Unknown => return None,
    })
}

/// A view started showing remote thread `thread` of `server`.
pub fn shown(server: &str, thread: &str, cx: &mut App) {
    let cwd = super::mirror(cx)
        .and_then(|m| m.summary(Remote { server, id: thread }))
        .map(|s| s.cwd.clone());
    if let Some(cwd) = cwd {
        want_models(server, &cwd, false, cx);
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
    /// Its archive changed ([`proto::Event::ArchivedChanged`]).
    pub archive_changed: bool,
}

/// Server `server`'s changes reached the mirror (`applied`); `extra` is
/// what else came with them.
pub fn drained(server: &str, extra: Extra, applied: &Applied, cx: &mut App) {
    if extra.connected {
        // Models and accounts (which the computer may have changed while
        // away), and pictures that failed, are asked again on this
        // connection: the folders asked for before, which views showed.
        // What came stays until the answer does (no flash of "loading").
        let folders = acting_of(cx).map(|a| a.reconnected(server)).unwrap_or_default();
        for cwd in folders {
            fetch_models((server.to_owned(), cwd), cx);
        }
        cx.global_mut::<Remotes>().pictures.reconnected(server);
        super::complete::reconnected(server, cx);
    }
    if extra.connected || extra.archive_changed {
        super::thread_ops::fetch_archive(server, cx);
    }
    super::thread_ops::listed(&applied.threads, cx);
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
    if !applied.threads.is_empty() {
        crate::secrets::mirror_cards(server, cx);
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
    crate::secrets::mirror_cards(server, cx);
    super::thread_ops::forget_server(server, cx);
    let Some(acting) = acting_of(cx) else { return };
    acting.sends.forget_server(server);
    acting.models.retain(|(s, _), _| s != server);
    acting.asked.retain(|(s, _), _| s != server);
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
    save_drafts(cx);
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

/// Save the drafts whose thread hasn't started, off the main thread, when
/// they changed. The newest save wins, as for [`save_pins`].
fn save_drafts(cx: &mut App) {
    static LATEST: AtomicU64 = AtomicU64::new(0);
    let Some(acting) = acting_of(cx) else { return };
    let drafts = acting.sends.saved_drafts();
    if acting.saved_drafts.as_ref() == Some(&drafts) {
        return;
    }
    acting.saved_drafts = Some(drafts.clone());
    let seq = LATEST.fetch_add(1, Ordering::SeqCst) + 1;
    cx.background_spawn(async move {
        let saved = crate::settings::update(|s| {
            if LATEST.load(Ordering::SeqCst) == seq {
                s.remote_drafts = drafts;
            }
        });
        if let Err(err) = saved {
            log!("[computers] couldn't save the new threads drafted for other computers: {err}");
        }
    })
    .detach();
}

/// Give `server`'s folder `cwd` a catalog, as if the computer sent it.
#[cfg(test)]
pub(crate) fn set_catalog(
    server: &str,
    cwd: &str,
    models: Vec<proto::Model>,
    accounts: Vec<proto::ProviderAccounts>,
    cx: &mut App,
) {
    let key = (server.to_owned(), cwd.to_owned());
    acting_of(cx).unwrap().models.insert(key, Models::Ready { models, accounts, effort: None });
}

/// Whether `server`'s folder `cwd` has its catalog asked for (no answer yet).
#[cfg(test)]
pub(crate) fn catalog_asked(server: &str, cwd: &str, cx: &App) -> bool {
    let key = (server.to_owned(), cwd.to_owned());
    cx.global::<Remotes>().acting.asked.contains_key(&key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_model(request: Request) -> (String, Option<String>, bool) {
        let Request::SetModel { model, account, handover, .. } = request else {
            panic!("not a set-model: {request:?}")
        };
        (model, account, handover)
    }

    /// Only the answer to the request waited for is kept: the old
    /// connection's late one leaves the new ask waiting.
    #[test]
    fn a_late_answer_from_an_earlier_ask_is_dropped() {
        let mut acting = Acting::default();
        let key = ("s".to_owned(), "/p".to_owned());
        let ready = || Models::Ready { models: Vec::new(), accounts: Vec::new(), effort: None };
        acting.models.insert(key.clone(), Models::Loading);
        acting.asked.insert(key.clone(), 2);
        assert!(!acting.answered(&key, 1, Models::Failed));
        assert!(matches!(acting.models.get(&key), Some(Models::Loading)));
        assert!(acting.answered(&key, 2, ready()));
        assert!(matches!(acting.models.get(&key), Some(Models::Ready { .. })));
        // Asked again (`again`): a failure keeps the list that came.
        acting.asked.insert(key.clone(), 3);
        assert!(acting.answered(&key, 3, Models::Failed));
        assert!(matches!(acting.models.get(&key), Some(Models::Ready { .. })));
        // Gone meanwhile (the computer was forgotten): not put back.
        let gone = ("s".to_owned(), "/q".to_owned());
        assert!(!acting.answered(&gone, 4, ready()));
        assert!(!acting.models.contains_key(&gone));
    }

    /// A row's model and account go as one SetModel; the account is left
    /// out when the thread's list says it's on it already.
    #[test]
    fn a_started_thread_gets_one_request_for_its_model_and_account() {
        let opus = "hal.claude:claude-opus-5-5";
        let pick = |account: Option<&str>| Setting::ModelAndAccount {
            model: opus.into(),
            account: account.map(str::to_owned),
        };
        let (request, _) = setting_request("t1", pick(Some("home")), Some("work")).unwrap();
        assert_eq!(set_model(request), (opus.into(), Some("home".into()), true));
        let (request, _) = setting_request("t1", pick(Some("work")), Some("work")).unwrap();
        assert_eq!(set_model(request), (opus.into(), None, true));
        // A thread off Claude (its list names no account) still sends it.
        let (request, _) = setting_request("t1", pick(Some("work")), None).unwrap();
        assert_eq!(set_model(request), (opus.into(), Some("work".into()), true));
        let (request, _) = setting_request("t1", pick(None), Some("work")).unwrap();
        assert_eq!(set_model(request), (opus.into(), None, true));
        // On another provider (`runs_on` gave none): the same id goes.
        let codex = Setting::ModelAndAccount {
            model: "hal.codex:gpt-6".into(),
            account: Some("work".into()),
        };
        let (request, _) = setting_request("t1", codex, None).unwrap();
        assert_eq!(set_model(request), ("hal.codex:gpt-6".into(), Some("work".into()), true));
        // Back to the default isn't a request there.
        assert!(setting_request("t1", Setting::Model(None), None).is_none());
    }
}
