//! A paired computer's interactive terminals on the main thread: what its
//! session's worker heard ([`TermNews`]) applied to the panes
//! (`ui::terminal::remote`), and what the panes ask (attach, input, acks)
//! handed to the worker. The models' history is budgeted across every
//! computer's terminals ([`HISTORY_BUDGET`]).

use std::rc::Rc;

use gpui::App;
use hal_remote_client::terminals::Input;

use super::{panels, term_worker::TermNews};
use crate::ui::terminal::remote::{self, Link};

/// The most all remote terminals' history may take; past it the biggest
/// loses its oldest rows (as a gap).
pub const HISTORY_BUDGET: usize = 64 << 20;

/// What the panes call.
pub struct Computers;

impl Link for Computers {
    fn want(&self, server: &str, mount: u64, process: &str, cx: &mut App) {
        if !panels::terminal_access(server, cx).input {
            return;
        }
        let process = process.to_owned();
        panels::on_session(
            server,
            move |s| {
                if let Some((request, tag)) = s.ext_mut().terms.attach(mount, &process) {
                    s.send_tagged(request, Some(tag));
                }
            },
            cx,
        );
    }

    fn input(&self, server: &str, handle: u64, input: Input, cx: &mut App) {
        panels::on_session(
            server,
            move |s| {
                let requests = s.ext_mut().terms.input(handle, input);
                send(s, requests);
            },
            cx,
        );
    }

    fn usable(&self, server: &str, cx: &App) -> bool {
        panels::usable(server, cx)
    }

    fn name(&self, server: &str, cx: &App) -> String {
        panels::server_name(server, cx)
    }
}

fn send(s: &mut panels::Session, requests: Vec<(hal_remote_proto::Request, u64)>) {
    for (request, tag) in requests {
        s.send_tagged(request, Some(tag));
    }
}

/// The pane for `process` in mount `mount` of `server`.
pub fn pane(
    server: &str,
    mount: u64,
    process: &str,
    cx: &mut App,
) -> gpui::Entity<remote::RemoteTerminalView> {
    remote::view(server, mount, process, Rc::new(Computers), cx)
}

/// What `server`'s worker heard of its terminals.
pub fn news(server: &str, news: Vec<TermNews>, cx: &mut App) {
    let mut applied = false;
    for item in news {
        match item {
            TermNews::Attached { view, process, handle } => {
                match remote::by_mount(view, &process, cx) {
                    Some(pane) => pane.update(cx, |pane, cx| {
                        pane.rebind(Some(handle), cx);
                        pane.error = None;
                    }),
                    // Its pane went meanwhile.
                    None => panels::on_session(
                        server,
                        move |s| {
                            if let Some(request) = s.ext_mut().terms.release(handle) {
                                s.send_tagged(request, None);
                            }
                        },
                        cx,
                    ),
                }
            }
            TermNews::Failed { view, process, reason } => {
                if let Some(pane) = remote::by_mount(view, &process, cx) {
                    pane.update(cx, |pane, cx| {
                        pane.error = Some(reason);
                        cx.notify();
                    });
                }
            }
            TermNews::Frame { handle, parts, reservation } => {
                let Some(pane) = remote::by_handle(server, handle, cx) else { continue };
                let rev = parts.first().map(|p| p.rev).unwrap_or_default();
                let delta = parts.first().is_some_and(|p| p.base.is_some());
                let ok = pane.update(cx, |pane, cx| pane.apply_frame(&parts, cx));
                // Applied (or not): its memory is given back before the ack
                // can bring more.
                drop((parts, reservation));
                applied = true;
                panels::on_session(
                    server,
                    move |s| {
                        let requests = if ok {
                            s.ext_mut().terms.ack(handle, rev, delta)
                        } else {
                            s.ext_mut().terms.reattach(handle)
                        };
                        send(s, requests);
                    },
                    cx,
                );
            }
            TermNews::Gone { handle, retry_in } => {
                if let Some(pane) = remote::by_handle(server, handle, cx) {
                    pane.update(cx, |pane, cx| pane.rebind(None, cx));
                    // Drawn again once the wait is up: it asks to attach
                    // then (the worker refuses sooner).
                    if let Some(wait) = retry_in {
                        let pane = pane.downgrade();
                        cx.spawn(async move |cx| {
                            cx.background_executor().timer(wait).await;
                            pane.update(cx, |_, cx| cx.notify()).ok();
                        })
                        .detach();
                    }
                }
            }
            TermNews::Reset => {
                for pane in remote::of_server(server, cx) {
                    pane.update(cx, |pane, cx| {
                        pane.rebind(None, cx);
                        pane.error = None;
                    });
                }
            }
            TermNews::CloseSent { process } => super::term_close::went(server, &process, cx),
            TermNews::CloseAnswer { process, result } => {
                super::term_close::answered(server, &process, &result, cx);
            }
            TermNews::Refused { handle, reason } => {
                let Some(pane) = remote::by_handle(server, handle, cx) else { continue };
                let words = match reason.as_str() {
                    hal_remote_proto::term::errors::BUSY => {
                        "The terminal isn't reading its input: what you typed didn't go."
                    }
                    hal_remote_proto::term::errors::UNCERTAIN => {
                        "Pasting and the mouse are off until this program switches screens."
                    }
                    // Stale mouse events and the like: nothing to say.
                    _ => continue,
                };
                pane.update(cx, |pane, cx| {
                    pane.notice = Some(words.to_owned());
                    cx.notify();
                });
            }
        }
    }
    if applied {
        budget(cx);
    }
}

/// Keep every remote terminal's history within [`HISTORY_BUDGET`]: the
/// biggest gives up its oldest rows first.
fn budget(cx: &mut App) {
    let panes: Vec<gpui::Entity<remote::RemoteTerminalView>> = cx
        .try_global::<remote::Store>()
        .map(|s| s.views.values().cloned().collect())
        .unwrap_or_default();
    let mut total: usize = panes.iter().map(|p| p.read(cx).history_bytes).sum();
    while total > HISTORY_BUDGET {
        let Some(biggest) = panes.iter().max_by_key(|p| p.read(cx).history_bytes).cloned() else {
            return;
        };
        let before = biggest.read(cx).history_bytes;
        biggest.update(cx, |pane, cx| {
            let keep = pane.model.history.len() * 3 / 4;
            pane.model.trim(keep);
            pane.applied(cx);
        });
        let after = biggest.read(cx).history_bytes;
        if after >= before {
            return;
        }
        total -= before - after;
    }
}

// ---- Creating a terminal on a computer ------------------------------------------------

/// How long a pane retries a create it never heard back about, from when
/// it started.
pub const CREATE_RETRY_MS: u64 = 10 * 60 * 1000;
/// How long a pane waits to ask again after its ask went unanswered (not
/// sent, or the reply lost).
const CREATE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// What "New terminal on B" asks for, kept in the pane's reference (its
/// props), so a pane that outlives this app (restart, crash) asks again
/// with the same id and B opens no second shell.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CreateProps {
    /// 128 random bits, hex: B opens at most one terminal for it.
    pub create: String,
    /// B's run when it was made ([`hal_remote_proto::Event::TerminalBoot`]):
    /// B refuses it after starting cold.
    #[serde(default)]
    pub boot: Option<String>,
}

impl CreateProps {
    pub fn fresh(boot: Option<String>) -> Self {
        let mut bytes = [0u8; 16];
        // A failure leaves zeros, then a time-based id: still unique enough
        // for one device's creates.
        if getrandom::fill(&mut bytes).is_err() {
            bytes[..8].copy_from_slice(&now_ms().to_le_bytes());
        }
        let create = bytes.iter().fold(String::new(), |mut hex, b| {
            // Writing to a String can't fail.
            std::fmt::Write::write_fmt(&mut hex, format_args!("{b:02x}")).ok();
            hex
        });
        CreateProps { create, boot }
    }

    pub fn read(props: &str) -> Option<Self> {
        serde_json::from_str(props).ok()
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// A create this app started: one id, on one computer (its paired id, not
/// its name), in one of its runs, for one project and thread, shown in one
/// pane. The request and every retry are made from this alone. In memory
/// only: after this app restarts a pane still carrying its id starts it
/// again, the same id included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Started {
    pub server: String,
    pub boot: String,
    pub project: Option<String>,
    pub thread: Option<String>,
    pub create: String,
    /// The pane's reference it was made for.
    pub reference: String,
    /// The layout's pane it started in (`pane-3`): the terminal replaces
    /// the launcher there, and nowhere else.
    pub slot: Option<String>,
    /// When it started (ms): retries stop [`CREATE_RETRY_MS`] later.
    pub minted: u64,
    /// This app minted its create id, so whatever terminal it opens is this
    /// pane's own: it may become the workspace's shell. An id the pane
    /// already carried (asked before this app restarted) may name a
    /// terminal B opened for another pane (B answers the same id with the
    /// same terminal): that one is only placed, never recorded.
    pub fresh: bool,
    /// The layout plugin that took this create as pending in the workspace
    /// holding `slot` ([`registry::shell_pending`]): only that layout, still
    /// the one shown, may record what opens, and only in that workspace,
    /// while it lasts. None: placed only.
    ///
    /// [`registry::shell_pending`]: crate::plugins::registry::shell_pending
    pub layout: Option<String>,
    /// The layout that drew the pane in `slot`: with the reference, that
    /// pane's exact mount, which alone may hand its focus to the terminal.
    pub origin: Option<String>,
}

impl Started {
    /// Whether `pane` is the one this was made for: same computer, run,
    /// project, thread, id and reference.
    fn fits(&self, pane: &CreateOp) -> bool {
        let props = pane.props.as_ref();
        self.server == pane.server
            && self.reference == pane.reference
            && self.project == pane.context.project
            && self.thread == pane.context.thread
            && props.is_some_and(|p| p.create == self.create && p.boot.as_ref() == Some(&self.boot))
    }

    fn expired(&self, now: u64) -> bool {
        now.saturating_sub(self.minted) > CREATE_RETRY_MS
    }

    fn request(&self) -> hal_remote_proto::Request {
        hal_remote_proto::Request::TerminalCreate {
            create: self.create.clone(),
            project: self.project.clone(),
            thread: self.thread.clone(),
            boot: Some(self.boot.clone()),
        }
    }
}

/// The creates still under way, by create id.
#[derive(Default)]
struct Starts(std::collections::HashMap<String, Started>);

impl gpui::Global for Starts {}

fn started(create: &str, cx: &App) -> Option<Started> {
    cx.try_global::<Starts>().and_then(|a| a.0.get(create).cloned())
}

/// The layout `layout` took create `create` as pending in its workspace.
fn set_layout(create: &str, layout: String, cx: &mut App) {
    if let Some(started) = cx.default_global::<Starts>().0.get_mut(create) {
        started.layout = Some(layout);
    }
}

/// Create `create` started in a pane drawn by `layout`.
fn set_origin(create: &str, layout: Option<String>, cx: &mut App) {
    if let Some(started) = cx.default_global::<Starts>().0.get_mut(create) {
        started.origin = layout;
    }
}

/// Done with: answered for good, expired or refused.
fn retire(create: &str, cx: &mut App) {
    if cx.has_global::<Starts>() {
        cx.global_mut::<Starts>().0.remove(create);
    }
}

/// Server `server` was paired again: a reply under the old pairing is
/// stale, and a pane still opening a terminal there asks again on the new
/// one, with the same id.
pub fn repaired(server: &str, cx: &mut App) {
    let ops: Vec<gpui::Entity<CreateOp>> = cx
        .try_global::<Creates>()
        .map(|c| c.0.values().filter(|op| op.read(cx).server == server).cloned().collect())
        .unwrap_or_default();
    for op in ops {
        op.update(cx, |op, cx| {
            op.ask += 1;
            if op.state == CreateState::Asking {
                op.state = CreateState::Waiting;
            }
            op.retry = None;
            cx.notify();
        });
    }
}

fn start(started: Started, cx: &mut App) {
    let starts = &mut cx.default_global::<Starts>().0;
    let now = now_ms();
    starts.retain(|_, a| !a.expired(now));
    starts.insert(started.create.clone(), started);
}

/// Where a pane's create stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CreateState {
    /// Not started in this app's run yet: starts when its pane draws and
    /// the computer is ready.
    New,
    /// To ask (again) once the computer is connected.
    Waiting,
    Asking,
    /// Refused, as said.
    Failed(String),
    /// Retried for too long without an answer.
    Expired,
}

/// A create of a terminal on B, shared by every pane showing its
/// reference (`terminal:new` with one create id): its ask and the answer.
/// Each pane showing it is a [`CreatePane`] of its own.
pub struct CreateOp {
    pub server: String,
    /// The pane's reference now (with its create id, when it has one).
    pub reference: String,
    pub context: panels::RemoteProps,
    pub props: Option<CreateProps>,
    pub state: CreateState,
    /// When a pane last drew it: one gone from the layout isn't.
    drawn: std::time::Instant,
    /// Set after an unanswered ask: no new one until it fires.
    retry: Option<gpui::Task<()>>,
    /// Counts its asks, in memory: a reply to an earlier one (made before
    /// the computer was paired again) is stale.
    ask: u64,
}

/// One pane showing a [`CreateOp`] ("New terminal on B" while B opens
/// it): which of the layout's panes, and its own keyboard focus.
pub struct CreatePane {
    op: gpui::Entity<CreateOp>,
    /// Redraws when the create changes.
    follow: gpui::Subscription,
    server: String,
    /// The layout's pane it's drawn in (`pane-3`): the terminal replaces
    /// this one and no other.
    slot: Option<String>,
    /// The layout that drew it (`<plugin>/<surface>`), with `slot`.
    layout: Option<String>,
    /// Keyboard focus. Never taken by the pane itself: one a thread or a
    /// layout opened mustn't catch keys meant for what the user is typing in.
    focus: gpui::FocusHandle,
    /// Takes the focus at its first draw: it replaced the pane it started
    /// in (with a new id), which had it.
    inherit_focus: Option<gpui::FocusHandle>,
    /// Whether it had the keyboard when last drawn: a finished create hands
    /// it on to the terminal only then.
    last_focus: Option<gpui::FocusHandle>,
    /// When it was last drawn: a pane gone from the layout isn't.
    drawn: std::time::Instant,
    /// Its id among the views (`host::views`), as the view drawing it
    /// records it: a layout's request to focus its pane finds it by this.
    view_id: u64,
}

/// How many create panes are kept before idle ones are dropped.
const MAX_CREATE_PANES: usize = 32;
/// How long an idle create pane may go undrawn before it may be dropped:
/// long, since a window in the background draws nothing even where the
/// pane is on screen.
const UNDRAWN: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// The pane reference a started pane hands its focus to (it replaces
/// itself with that one, in its slot), and when: it lapses if no pane
/// takes it soon.
#[derive(Default)]
struct HandOnFocus(Option<(MountKey, std::time::Instant, gpui::FocusHandle)>);

/// How long [`HandOnFocus`] waits for its pane.
const HAND_ON: std::time::Duration = std::time::Duration::from_secs(5);

impl gpui::Global for HandOnFocus {}

/// The creates, by reference.
#[derive(Default)]
struct Creates(std::collections::HashMap<String, gpui::Entity<CreateOp>>);

impl gpui::Global for Creates {}

/// Where a create pane is drawn: its reference, the layout's pane slot,
/// and the layout that drew it (`<plugin>/<surface>`).
type MountKey = (String, Option<String>, Option<String>);

/// The panes showing them, by reference, slot and layout.
#[derive(Default)]
struct Mounts(std::collections::HashMap<MountKey, gpui::Entity<CreatePane>>);

impl gpui::Global for Mounts {}

/// Tests: where a terminal replaced its launcher (slot, old, new, and the
/// layout method that would have: [`REPLACE_IN_PANE`] or
/// [`TERMINAL_CREATED`]), instead of asking the layout.
#[cfg(test)]
#[derive(Default)]
struct Placed(Vec<(String, String, String, &'static str)>);

#[cfg(test)]
impl gpui::Global for Placed {}

/// Tests: the built-in layout.
#[cfg(test)]
const TILING: &str = "hal.layouts/tiling";

/// Tests: the layout shown, while [`Placed`] stands in for one
/// (`hal.layouts/tiling` unless a test sets another).
#[cfg(test)]
struct LayoutNow(String);

#[cfg(test)]
impl gpui::Global for LayoutNow {}

/// Tests: what [`pending`] told the layout (slot, create).
#[cfg(test)]
#[derive(Default)]
struct Pending(Vec<(String, String)>);

#[cfg(test)]
impl gpui::Global for Pending {}

/// The layout drawn now (`<plugin>/<surface>`).
fn layout_now(cx: &App) -> Option<String> {
    #[cfg(test)]
    if cx.has_global::<Placed>() {
        return Some(cx.try_global::<LayoutNow>().map_or(TILING, |l| l.0.as_str()).into());
    }
    crate::plugins::registry::current_layout(cx)
}

/// Tell the layout that create `create`, just placed in its pane `slot`,
/// waits for its terminal there. The layout that took it,
/// if one did.
fn pending(slot: &str, create: &str, cx: &mut App) -> Option<String> {
    #[cfg(test)]
    if cx.has_global::<Placed>() {
        cx.default_global::<Pending>().0.push((slot.into(), create.into()));
        return layout_now(cx);
    }
    crate::plugins::registry::shell_pending(slot, create, cx)
}

#[cfg(test)]
const REPLACE_IN_PANE: &str = "replace-in-pane";
#[cfg(test)]
const TERMINAL_CREATED: &str = "terminal-created";

/// Show `new` instead of `old` in the layout's pane `slot` only (nothing
/// when that pane is gone or shows something else): a launcher taking a
/// new create id. Never records a workspace's shell.
fn place(slot: &str, old: &str, new: &str, cx: &mut App) {
    #[cfg(test)]
    if cx.has_global::<Placed>() {
        cx.global_mut::<Placed>().0.push((slot.into(), old.into(), new.into(), REPLACE_IN_PANE));
        return;
    }
    crate::plugins::registry::replace_in_pane(slot, old, new, cx);
}

/// Terminal `new` that B opened for the create `old` (a launcher with its
/// create id), started in the layout's pane `slot` and taken as pending by layout `layout`: placed there only, as [`place`]
/// does, through the layout's host-only `terminal-created`, which may also
/// record it as that workspace's shell. Only placed (`replace-in-pane`)
/// when another layout is shown now, or for one without the method.
fn place_created(slot: &str, old: &str, new: &str, layout: &str, cx: &mut App) {
    if layout_now(cx).as_deref() != Some(layout) {
        return place(slot, old, new, cx);
    }
    #[cfg(test)]
    if cx.has_global::<Placed>() {
        cx.global_mut::<Placed>().0.push((slot.into(), old.into(), new.into(), TERMINAL_CREATED));
        return;
    }
    // A layout without the method (a user's own) still places it, as
    // before, recording nothing; for one that has it, a pane that moved on
    // isn't there either way.
    if !crate::plugins::registry::terminal_created(slot, old, new, cx) {
        crate::plugins::registry::replace_in_pane(slot, old, new, cx);
    }
}

/// Create references that opened their terminal, newest last: a pane
/// showing one again says so rather than asking to open it.
#[derive(Default)]
struct Completed(std::collections::VecDeque<String>);

impl gpui::Global for Completed {}

/// How many [`Completed`] references are kept.
const COMPLETED: usize = 256;

fn completed(reference: &str, cx: &mut App) {
    let done = &mut cx.default_global::<Completed>().0;
    if !done.iter().any(|r| r == reference) {
        if done.len() >= COMPLETED {
            done.pop_front();
        }
        done.push_back(reference.to_owned());
    }
}

/// What a create whose terminal opened on `server` says.
fn opened(server: &str, cx: &App) -> CreateState {
    let name = panels::server_name(server, cx);
    CreateState::Failed(format!(
        "The terminal opened on {name}: it's listed in {name}'s terminals."
    ))
}

/// What a pane showing `remote` (a computer's `terminal:new`) draws in
/// the layout's slot `slot`: a create started here goes on (and is
/// retried); a new one starts. With its focus handle, for the view's focus
/// cycle, and its view id, which the view drawing it records it under.
pub fn create_pane(
    remote: &panels::RemoteRef,
    slot: Option<&str>,
    layout: Option<&str>,
    cx: &mut App,
) -> (gpui::AnyElement, gpui::FocusHandle, u64) {
    use gpui::{AppContext as _, IntoElement as _};
    let reference = remote.qualified();
    let op = match cx.default_global::<Creates>().0.get(&reference).cloned() {
        Some(op) => op,
        None => {
            let done = cx.try_global::<Completed>().is_some_and(|d| d.0.contains(&reference));
            let state = if done { opened(&remote.server, cx) } else { CreateState::New };
            let op = cx.new(|_| CreateOp {
                server: remote.server.clone(),
                reference: reference.clone(),
                context: remote.context.clone(),
                props: CreateProps::read(&remote.context.props),
                state,
                drawn: std::time::Instant::now(),
                retry: None,
                ask: 0,
            });
            // Panes closed while they asked or failed leave theirs behind:
            // past a few, drop those not opening anything and not drawn
            // for a while (gone from the layout, not just covered).
            evict(|cx| &mut cx.default_global::<Creates>().0, CreateOp::idle, cx);
            cx.default_global::<Creates>().0.insert(reference.clone(), op.clone());
            op
        }
    };
    let key = (reference, slot.map(str::to_owned), layout.map(str::to_owned));
    let pane = match cx.default_global::<Mounts>().0.get(&key).cloned() {
        // Its create may have been dropped and made again meanwhile.
        Some(pane) if pane.read(cx).op != op => {
            pane.update(cx, |pane, cx| pane.show(op, cx));
            pane
        }
        Some(pane) => pane,
        None => {
            let handed = cx.default_global::<HandOnFocus>();
            if handed.0.as_ref().is_some_and(|(_, at, _)| at.elapsed() > HAND_ON) {
                handed.0 = None;
            }
            // Only the pane in that layout's slot: another layout's, with
            // the same slot name, never gets it.
            let inherit_focus = if handed.0.as_ref().is_some_and(|(mount, _, _)| *mount == key) {
                handed.0.take().map(|(_, _, from)| from)
            } else {
                None
            };
            let pane = CreatePane::new(&op, key.1.clone(), key.2.clone(), inherit_focus, cx);
            // By its own drawing alone: a create still asking keeps its own
            // record.
            evict(|cx| &mut cx.default_global::<Mounts>().0, |p| p.drawn.elapsed() > UNDRAWN, cx);
            cx.default_global::<Mounts>().0.insert(key, pane.clone());
            pane
        }
    };
    let (focus, id) = (pane.read(cx).focus.clone(), pane.read(cx).view_id);
    (pane.into_any_element(), focus, id)
}

/// Past [`MAX_CREATE_PANES`], drop the entries `idle` picks.
fn evict<K: Clone + Eq + std::hash::Hash, V: 'static>(
    map: fn(&mut App) -> &mut std::collections::HashMap<K, gpui::Entity<V>>,
    idle: impl Fn(&V) -> bool,
    cx: &mut App,
) {
    if map(cx).len() < MAX_CREATE_PANES {
        return;
    }
    let idle: Vec<K> =
        map(cx).clone().iter().filter(|(_, v)| idle(v.read(cx))).map(|(k, _)| k.clone()).collect();
    let map = map(cx);
    for key in idle {
        map.remove(&key);
    }
}

/// What a refusal says to the user. `name`: the computer's.
pub fn create_refusal(reason: &str, name: &str) -> String {
    use hal_remote_proto::term::errors as e;
    match reason {
        e::ENDED => format!("That terminal ended on {name}."),
        e::MISMATCH => format!("{name} opened that terminal for another folder."),
        e::FULL => format!(
            "{name} already runs 32 terminals opened from this device. Close some: they're \
             listed under {name}."
        ),
        e::NOT_ALLOWED => format!(
            "Terminal isn't allowed to run programs on {name} yet. On {name}, allow it in \
             Settings → Plugins, or run: hal grant hal.terminal process"
        ),
        e::RATE => {
            format!("Too many new terminals on {name} in the last minute: try again in a moment.")
        }
        e::BUSY => format!("{name} is busy opening terminals: try again shortly."),
        e::NO_SUCH_PROJECT => format!("That project's folder isn't on {name} (any more)."),
        e::RESTARTED => format!("{name} restarted before the terminal opened."),
        other => other.to_owned(),
    }
}

impl CreateOp {
    /// Its id's create under way, if there is one: made for this pane
    /// (`true`) or for another carrying the same id (`false`).
    fn started(&self, cx: &App) -> Option<bool> {
        let create = self.props.as_ref()?.create.as_str();
        started(create, cx).map(|a| a.fits(self))
    }

    /// Not opening anything, and not drawn for a while: may be dropped.
    fn idle(&self) -> bool {
        !matches!(self.state, CreateState::Waiting | CreateState::Asking)
            && self.drawn.elapsed() > UNDRAWN
    }

    /// Ask, if it's time; otherwise come back in a moment while waiting.
    fn step(&mut self, cx: &mut gpui::Context<Self>) {
        let Some(create) = self.props.as_ref().map(|p| p.create.clone()) else { return };
        if self.state == CreateState::New {
            // Started for this very pane: goes on.
            match started(&create, cx) {
                Some(started) if started.fits(self) => {
                    self.state = CreateState::Waiting;
                    cx.notify();
                }
                _ => return,
            }
        }
        if self.state != CreateState::Waiting {
            return;
        }
        let Some(started) = started(&create, cx).filter(|a| a.fits(self)) else {
            // Retired meanwhile: another start evicted its record as expired.
            self.state = CreateState::Expired;
            cx.notify();
            return;
        };
        if started.expired(now_ms()) {
            retire(&create, cx);
            self.state = CreateState::Expired;
            cx.notify();
            return;
        }
        let access = panels::terminal_access(&started.server, cx);
        // Until this connection says which run B is in, nothing goes; the
        // pane hears when it does (`access_changed`). After an unanswered
        // ask, not before its wait is up.
        let ready = panels::usable(&started.server, cx) && access.create && access.boot.is_some();
        if !ready || self.retry.is_some() {
            return;
        }
        if access.boot.as_deref() != Some(started.boot.as_str()) {
            // B started cold since: it would refuse it.
            retire(&create, cx);
            let name = panels::server_name(&started.server, cx);
            self.state = CreateState::Failed(create_refusal(
                hal_remote_proto::term::errors::RESTARTED,
                &name,
            ));
            cx.notify();
            return;
        }
        self.state = CreateState::Asking;
        self.ask += 1;
        let ask = self.ask;
        cx.notify();
        let request = started.request();
        let (tx, rx) = futures::channel::oneshot::channel();
        panels::on_session(&started.server, move |s| s.request(request, tx, None), cx);
        cx.spawn(async move |this, cx| {
            let reply = rx.await;
            this.update(cx, |pane, cx| pane.answered(&create, ask, reply, cx)).ok();
        })
        .detach();
    }

    /// The reply to ask `ask` for `create`. One to an earlier ask is
    /// dropped: it may come from a pairing since replaced.
    fn answered(
        &mut self,
        create: &str,
        ask: u64,
        reply: Result<
            Result<hal_remote_proto::Response, hal_remote_client::Error>,
            futures::channel::oneshot::Canceled,
        >,
        cx: &mut gpui::Context<Self>,
    ) {
        use hal_remote_client::Error;
        if ask != self.ask {
            return;
        }
        match reply {
            Ok(Ok(hal_remote_proto::Response::TerminalCreated { reference })) => {
                // The pane it started in: the terminal replaces that one,
                // whichever other panes show this create.
                let started = started(create, cx);
                // Only an id this app minted, pending in a layout, may be
                // recorded there: any other is placed only.
                let layout = (started.as_ref()).filter(|a| a.fresh).and_then(|a| a.layout.clone());
                let origin = started.as_ref().and_then(|a| a.origin.clone());
                let slot = started.and_then(|a| a.slot);
                retire(create, cx);
                // The terminal takes the focus only from that pane (in the
                // layout that drew it: another's with the same slot name is
                // another pane), and only if it still has it when the
                // terminal shows: if the user moved on meanwhile, it stays
                // where they are.
                let mount = (self.reference.clone(), slot.clone(), origin);
                let from = (cx.try_global::<Mounts>())
                    .and_then(|m| m.0.get(&mount))
                    .and_then(|pane| pane.read(cx).last_focus.clone());
                if let Some(process) = reference.strip_prefix("terminal:")
                    && let Some(from) = from
                {
                    remote::focus_when_shown(&self.server, process, from, cx);
                }
                let context = panels::RemoteProps { props: String::new(), ..self.context.clone() };
                let new = panels::RemoteRef::new(&self.server, &reference, context).qualified();
                let old = self.reference.clone();
                // Any pane still showing this create (another copy, or
                // this one placed nowhere) says where the shell is, now and
                // whenever it's drawn again: never asks for it again.
                self.state = opened(&self.server, cx);
                completed(&old, cx);
                // In that pane, in place, whether in front, in a hidden tab
                // or on another workspace; nothing selected, revealed or
                // opened beside. A pane gone or showing something else
                // gets nothing: the shell stays on the computer, listed there.
                cx.defer(move |cx| {
                    if let Some(slot) = slot {
                        match layout {
                            Some(layout) => place_created(&slot, &old, &new, &layout, cx),
                            None => place(&slot, &old, &new, cx),
                        }
                    }
                });
            }
            Ok(Err(Error::Host { reason })) => {
                retire(create, cx);
                let name = panels::server_name(&self.server, cx);
                self.state = CreateState::Failed(create_refusal(&reason, &name));
            }
            Ok(Ok(_)) => {
                retire(create, cx);
                self.state =
                    CreateState::Failed("The other computer answered something else.".into());
            }
            // Not sent, or the reply was lost: the same request again, in a
            // moment (not from the redraw this causes).
            _ => {
                self.state = CreateState::Waiting;
                self.retry = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(CREATE_WAIT).await;
                    // Gone meanwhile: nothing to do.
                    this.update(cx, |pane, cx| {
                        pane.retry = None;
                        cx.notify();
                    })
                    .ok();
                }));
            }
        }
        cx.notify();
    }

    /// What the pane says, its button's label (none: no button) and whether
    /// it shows a spinner.
    /// `known`: the computer is connected and its run known (else a pane
    /// asking waits for it).
    fn says(&self, name: &str, known: bool, cx: &App) -> (String, &'static str, bool) {
        match &self.state {
            // Connected, but it doesn't take creates from this device:
            // nothing to wait for.
            CreateState::New | CreateState::Waiting
                if panels::usable(&self.server, cx)
                    && !panels::terminal_access(&self.server, cx).create =>
            {
                (format!("{name} doesn't open terminals for this device."), "", false)
            }
            CreateState::New | CreateState::Waiting if !known => {
                (format!("Waiting for {name} to open a terminal…"), "", true)
            }
            CreateState::New | CreateState::Waiting | CreateState::Asking => {
                (format!("Opening a terminal on {name}…"), "", true)
            }
            CreateState::Failed(why) => (why.clone(), "Open a new terminal", false),
            CreateState::Expired => (
                format!(
                    "Couldn't confirm the new terminal on {name}. It may be running there: \
                     look for it in {name}'s terminals."
                ),
                "Open a new terminal",
                false,
            ),
        }
    }

    /// Start it from the pane in `slot` (where the keyboard was on
    /// `focus`): when the pane first draws it, or on "Open a new terminal"
    /// after it failed.
    ///
    /// A pane that has an id no create under way holds (this app restarted
    /// while it waited) starts as it is, the same id included, so B opens
    /// no second shell if it already answered the first ask. Any other pane
    /// gets a new id, in a new pane reference. Either way it records
    /// `slot`: the terminal goes there only. `layout`: the one that drew
    /// the pane in `slot`; another shown now (the configured layout changed
    /// while the old pane was still drawn) starts nothing.
    fn start(
        &mut self,
        slot: Option<String>,
        layout: Option<String>,
        focus: Option<gpui::FocusHandle>,
        cx: &mut gpui::Context<Self>,
    ) {
        if slot.is_some() && (layout.is_none() || layout != layout_now(cx)) {
            return;
        }
        // Only a create not started for it yet, or one that ended (a new
        // one, then): one on its way opens no second shell.
        let started = self.started(cx);
        let open = match self.state {
            CreateState::New => started != Some(true),
            CreateState::Waiting | CreateState::Asking => false,
            CreateState::Failed(_) | CreateState::Expired => true,
        };
        if !open || !ready(&self.server, cx) {
            return;
        }
        let access = panels::terminal_access(&self.server, cx);
        if !access.create {
            return;
        }
        let Some(boot) = access.boot else { return };
        let name = panels::server_name(&self.server, cx);
        // Its id started for another pane (another context): a new one for
        // this pane's own.
        let again = matches!(self.state, CreateState::New) && started.is_none();
        if let Some(props) = self.props.clone().filter(|_| again) {
            if props.boot.as_deref() != Some(boot.as_str()) {
                // Asked of an earlier run of B: whatever it did then is gone.
                self.state = CreateState::Failed(create_refusal(
                    hal_remote_proto::term::errors::RESTARTED,
                    &name,
                ));
                cx.notify();
                return;
            }
            let create = props.create.clone();
            self.record(boot, props.create, self.reference.clone(), slot, false, cx);
            set_origin(&create, layout, cx);
            // No earlier ask's reply counts.
            self.ask += 1;
            self.state = CreateState::Waiting;
            cx.notify();
            return;
        }
        let props = CreateProps::fresh(Some(boot.clone()));
        if slot.is_none() {
            // A panel's own pane: nothing would draw a new reference, so
            // this op asks for the fresh id itself.
            let create = props.create.clone();
            self.props = Some(props);
            self.record(boot, create.clone(), self.reference.clone(), None, true, cx);
            set_origin(&create, layout, cx);
            self.ask += 1;
            self.state = CreateState::Waiting;
            cx.notify();
            return;
        }
        let mut context = self.context.clone();
        context.props = serde_json::to_string(&props).unwrap_or_default();
        let new = panels::RemoteRef::new(&self.server, "terminal:new", context).qualified();
        let create = props.create.clone();
        self.record(boot, props.create, new.clone(), slot.clone(), true, cx);
        set_origin(&create, layout.clone(), cx);
        let old = self.reference.clone();
        // Its pane shows the new reference from now on: this one is done
        // and never starts another.
        self.props = None;
        self.state = CreateState::Waiting;
        cx.notify();
        if let Some(from) = focus {
            let mount = (new.clone(), slot.clone(), layout.clone());
            cx.default_global::<HandOnFocus>().0 = Some((mount, std::time::Instant::now(), from));
        }
        // In this pane, in place.
        cx.defer(move |cx| {
            cx.default_global::<Creates>().0.remove(&old);
            // Only in the layout that drew the pane, still shown.
            if let Some(slot) = slot
                && layout.is_some()
                && layout == layout_now(cx)
            {
                place(&slot, &old, &new, cx);
                // Its workspace waits for it: what opens may become that
                // workspace's shell, there only.
                if let Some(taken) = pending(&slot, &new, cx).filter(|l| Some(l) == layout.as_ref())
                {
                    set_layout(&create, taken, cx);
                }
            }
        });
    }

    /// Record `create` as started in this create's computer, project and
    /// thread, in B's run `boot`, for the pane reference `reference` in the
    /// layout's pane `slot`, now. `fresh`: this app minted the id (see
    /// [`Started::fresh`]).
    fn record(
        &self,
        boot: String,
        create: String,
        reference: String,
        slot: Option<String>,
        fresh: bool,
        cx: &mut App,
    ) {
        start(
            Started {
                server: self.server.clone(),
                boot,
                project: self.context.project.clone(),
                thread: self.context.thread.clone(),
                create,
                reference,
                slot,
                minted: now_ms(),
                fresh,
                layout: None,
                origin: None,
            },
            cx,
        );
    }
}

impl CreatePane {
    fn new(
        op: &gpui::Entity<CreateOp>,
        slot: Option<String>,
        layout: Option<String>,
        inherit_focus: Option<gpui::FocusHandle>,
        cx: &mut App,
    ) -> gpui::Entity<Self> {
        use gpui::AppContext as _;
        let server = op.read(cx).server.clone();
        let view_id = {
            let registry = cx.default_global::<crate::plugins::registry::PluginRegistry>();
            registry.next_view_id += 1;
            registry.next_view_id
        };
        cx.new(|cx| CreatePane {
            follow: cx.observe(op, |_, _, cx| cx.notify()),
            server,
            op: op.clone(),
            slot,
            layout,
            focus: cx.focus_handle(),
            inherit_focus,
            last_focus: None,
            drawn: std::time::Instant::now(),
            view_id,
        })
    }

    /// Show `op` (made again since this pane last drew).
    fn show(&mut self, op: gpui::Entity<CreateOp>, cx: &mut gpui::Context<Self>) {
        self.follow = cx.observe(&op, |_, _, cx| cx.notify());
        self.op = op;
        cx.notify();
    }

    /// Start its create from this pane: see [`CreateOp::start`].
    fn start(&mut self, cx: &mut gpui::Context<Self>) {
        let (slot, focus) = (self.slot.clone(), self.last_focus.clone());
        let layout = self.layout.clone();
        self.op.update(cx, |op, cx| op.start(slot, layout, focus, cx));
    }
}

/// `server`'s terminal access (its grants, its run) changed: the panes
/// opening one there look again.
pub fn access_changed(server: &str, cx: &mut App) {
    super::term_close::access_changed(cx);
    let ops: Vec<_> = cx
        .try_global::<Creates>()
        .map(|c| c.0.values().filter(|op| op.read(cx).server == server).cloned().collect())
        .unwrap_or_default();
    for op in ops {
        op.update(cx, |_, cx| cx.notify());
    }
}

/// Whether a pane may start a create on `server`: connected, and its run
/// known.
fn ready(server: &str, cx: &App) -> bool {
    panels::terminal_access(server, cx).boot.is_some() && panels::usable(server, cx)
}

/// The create pane's button ("Open a new terminal", after one failed).
fn retry_button(label: &'static str, cx: &mut gpui::Context<CreatePane>) -> impl gpui::IntoElement {
    use crate::ui::{fonts, theme};
    use gpui::{
        FontWeight, InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _,
        Styled as _, px,
    };
    gpui::div()
        .id("new-remote-terminal")
        .flex_none()
        .px(px(10.))
        .py(px(4.))
        .rounded(px(6.))
        .bg(theme::accent())
        .hover(|s| s.bg(theme::accent_hover()))
        .text_color(theme::app_bg())
        .font_weight(FontWeight::MEDIUM)
        .text_size(fonts::scaled(13.))
        .cursor_pointer()
        .child(label)
        .on_click(cx.listener(|pane, _, _, cx| pane.start(cx)))
}

impl gpui::Focusable for CreatePane {
    fn focus_handle(&self, _: &App) -> gpui::FocusHandle {
        self.focus.clone()
    }
}

impl gpui::Render for CreatePane {
    fn render(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use crate::ui::{fonts, icons::Icon, theme};
        use gpui::{
            InteractiveElement as _, IntoElement as _, ParentElement as _, Styled as _,
            prelude::FluentBuilder as _, px,
        };
        // The pane it replaced still has the keyboard (the user didn't
        // move on): it takes it over.
        if let Some(from) = self.inherit_focus.take()
            && from.is_focused(window)
        {
            window.focus(&self.focus, cx);
        }
        // Every focus change redraws the window: this follows it.
        self.last_focus = self.focus.is_focused(window).then(|| self.focus.clone());
        self.drawn = std::time::Instant::now();
        // Right after this draw, not in it: the create is another entity. A
        // new one starts from the first pane that draws it.
        let op = self.op.clone();
        let (slot, layout, focus) =
            (self.slot.clone(), self.layout.clone(), self.last_focus.clone());
        cx.defer(move |cx| {
            op.update(cx, |op, cx| {
                op.drawn = std::time::Instant::now();
                if op.state == CreateState::New {
                    op.start(slot, layout, focus, cx);
                }
                op.step(cx);
            });
        });
        let name = panels::server_name(&self.server, cx);
        let ready = ready(&self.server, cx);
        let (text, button, busy) = self.op.read(cx).says(&name, ready, cx);
        let button = if ready { button } else { "" };
        gpui::div()
            .id("create-remote-terminal")
            .track_focus(&self.focus)
            .key_context("CreateRemoteTerminal")
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .p_4()
            .bg(theme::code_bg())
            // As a remote view says it has nothing to draw: an icon (the
            // spinner, while it waits) over the centred words.
            .child(
                gpui::div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    // Never wider than the pane: a narrow one wraps the
                    // computer's name and the folder rather than clipping.
                    .w_full()
                    .min_w_0()
                    .max_w(px(360.))
                    .child(if busy {
                        crate::ui::spinner().into_any_element()
                    } else {
                        Icon::Terminal
                            .svg()
                            .size_5()
                            .text_color(theme::text_faint())
                            .into_any_element()
                    })
                    .child(
                        gpui::div()
                            .w_full()
                            .min_w_0()
                            .text_center()
                            .text_size(fonts::scaled(13.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .child(text),
                    ),
            )
            .when(!button.is_empty(), |d| d.child(retry_button(button, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_creates_id_lives_in_the_panes_props() {
        let props = CreateProps::fresh(Some("boot-1".into()));
        assert_eq!(props.create.len(), 32);
        assert_ne!(props.create, CreateProps::fresh(None).create);
        let json = serde_json::to_string(&props).unwrap();
        // What a restart in place reads back from the layout.
        let remote = panels::RemoteRef::new(
            "0123456789abcdef",
            "terminal:new",
            panels::RemoteProps { project: Some("/p".into()), thread: None, props: json },
        );
        let back = panels::parse(&remote.qualified()).unwrap();
        assert_eq!(CreateProps::read(&back.context.props), Some(props));
        assert_eq!(CreateProps::read(""), None);
    }

    #[test]
    fn refusals_say_what_to_do() {
        use hal_remote_proto::term::errors as e;
        assert!(create_refusal(e::RESTARTED, "B").contains("restarted before"));
        let grant = create_refusal(e::NOT_ALLOWED, "Build box");
        assert!(grant.contains("On Build box, allow it in Settings"), "{grant}");
        assert!(create_refusal(e::ENDED, "B").contains("ended"));
        assert_eq!(
            create_refusal(e::FULL, "B"),
            "B already runs 32 terminals opened from this device. Close some: they're listed \
             under B."
        );
        assert_eq!(create_refusal("something new", "B"), "something new");
    }

    const SERVER: &str = "0123456789abcdef";

    /// A create as the layout shows it: `props` in its reference.
    fn pane_for(
        props: Option<CreateProps>,
        context: panels::RemoteProps,
        cx: &mut gpui::TestAppContext,
    ) -> gpui::Entity<CreateOp> {
        let context = panels::RemoteProps {
            props: props.as_ref().map(|p| serde_json::to_string(p).unwrap()).unwrap_or_default(),
            ..context
        };
        let reference = panels::RemoteRef::new(SERVER, "terminal:new", context.clone()).qualified();
        cx.update(|cx| new_op(SERVER, &reference, context, props, cx))
    }

    fn new_op(
        server: &str,
        reference: &str,
        context: panels::RemoteProps,
        props: Option<CreateProps>,
        cx: &mut App,
    ) -> gpui::Entity<CreateOp> {
        use gpui::AppContext as _;
        cx.new(|_| CreateOp {
            server: server.into(),
            reference: reference.into(),
            context,
            props,
            state: CreateState::New,
            drawn: std::time::Instant::now(),
            retry: None,
            ask: 0,
        })
    }

    /// A pane showing `op` in the layout's `slot`, as `create_pane` mounts
    /// it.
    fn mount(
        op: &gpui::Entity<CreateOp>,
        slot: Option<&str>,
        cx: &mut App,
    ) -> gpui::Entity<CreatePane> {
        let layout = slot.map(|_| TILING.to_owned());
        let pane = CreatePane::new(op, slot.map(str::to_owned), layout.clone(), None, cx);
        let key = (op.read(cx).reference.clone(), slot.map(str::to_owned), layout);
        cx.default_global::<Mounts>().0.insert(key, pane.clone());
        pane
    }

    /// No layout: where a terminal goes is recorded in [`Placed`].
    fn no_layout(cx: &mut App) {
        cx.set_global(crate::plugins::registry::PluginRegistry::default());
        cx.set_global(crate::plugins::config::UiConfig::default());
        cx.set_global(Placed::default());
    }

    /// B's reply to `op`'s ask for `create`: `process` opened.
    fn created(op: &gpui::Entity<CreateOp>, create: &str, process: &str, cx: &mut App) {
        let reference = format!("terminal:{process}");
        op.update(cx, |op, cx| {
            let reply = Ok(Ok(hal_remote_proto::Response::TerminalCreated { reference }));
            let ask = op.ask;
            op.answered(create, ask, reply, cx);
        });
    }

    /// A launcher carrying `props` (asked before this app restarted).
    fn with_props(props: &CreateProps) -> panels::RemoteRef {
        let context = panels::RemoteProps {
            props: serde_json::to_string(props).unwrap(),
            ..panels::RemoteProps::default()
        };
        panels::RemoteRef::new(SERVER, "terminal:new", context)
    }

    fn connected(boot: &str, cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            panels::set_terminal_access(
                SERVER,
                panels::TermAccess {
                    input: true,
                    create: true,
                    close: false,
                    boot: Some(boot.into()),
                },
                cx,
            );
        });
    }

    /// `f` (a start) while the computer is connected; offline again after,
    /// so nothing asks it.
    fn press(cx: &mut gpui::TestAppContext, f: impl FnOnce(&mut gpui::TestAppContext)) {
        use super::super::mirror::ServerState;
        cx.update(|cx| online(ServerState::Connected, cx));
        f(cx);
        cx.update(|cx| online(ServerState::Offline, cx));
    }

    /// The computer's connection, as the app's list of them says.
    fn online(state: super::super::mirror::ServerState, cx: &mut App) {
        let info = super::super::mirror::ServerInfo {
            id: SERVER.into(),
            name: "B".into(),
            initials: None,
            state,
            device_id: None,
        };
        cx.default_global::<super::super::Remotes>().mirror.set_servers(vec![info]);
    }

    /// Start `pane`'s own id, as `start` does for a pane that carried it.
    fn started_here(pane: &gpui::Entity<CreateOp>, boot: &str, cx: &mut gpui::TestAppContext) {
        pane.update(cx, |pane, cx| {
            let create = pane.props.clone().unwrap().create;
            pane.record(boot.into(), create, pane.reference.clone(), None, false, cx);
        });
    }

    /// A new terminal on B opens without asking: drawn, a plain launcher
    /// takes a new id in its pane, once; while B is offline it waits.
    #[gpui::test]
    fn a_new_pane_starts_once_the_computer_is_ready(cx: &mut gpui::TestAppContext) {
        use super::super::mirror::ServerState;
        connected("boot-1", cx);
        cx.update(|cx| {
            online(ServerState::Offline, cx);
            no_layout(cx);
        });
        let plain = panels::RemoteRef::new(SERVER, "terminal:new", panels::RemoteProps::default());
        let [pane, _] = mounted(&plain, ["pane-1", "pane-2"], cx);
        let (root, cx) = cx.add_window_view(|_, cx| Typing {
            field: cx.focus_handle(),
            typed: std::rc::Rc::default(),
            pane: pane.clone(),
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(starts(cx), 0, "offline: nothing yet");
            let op = pane.read(cx).op.clone();
            assert!(op.read(cx).says("B", false, cx).0.contains("Waiting"));
        });
        cx.update(|_, cx| {
            online(ServerState::Connected, cx);
            root.update(cx, |_, cx| cx.notify());
        });
        cx.run_until_parked();
        cx.update(|_, cx| root.update(cx, |_, cx| cx.notify()));
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(starts(cx), 1);
            let placed = cx.default_global::<Placed>().0.clone();
            assert_eq!(placed.len(), 1, "{placed:?}");
            assert_eq!((placed[0].0.as_str(), &placed[0].1), ("pane-1", &plain.qualified()));
            assert_eq!(pane.read(cx).op.read(cx).state, CreateState::Waiting);
        });
    }

    /// A plain launcher in a panel's own slot (no layout pane) starts one
    /// create under its own reference, however often its panel draws.
    #[gpui::test]
    fn a_new_pane_in_a_panel_starts_once(cx: &mut gpui::TestAppContext) {
        use super::super::mirror::ServerState;
        connected("boot-1", cx);
        cx.update(|cx| {
            online(ServerState::Connected, cx);
            no_layout(cx);
        });
        let plain = panels::RemoteRef::new(SERVER, "terminal:new", panels::RemoteProps::default());
        let pane = cx.update(|cx| {
            create_pane(&plain, None, None, cx);
            cx.default_global::<Mounts>().0[&(plain.qualified(), None, None)].clone()
        });
        let (root, cx) = cx.add_window_view(|_, cx| Typing {
            field: cx.focus_handle(),
            typed: std::rc::Rc::default(),
            pane: pane.clone(),
        });
        for _ in 0..3 {
            cx.update(|_, cx| {
                create_pane(&plain, None, None, cx);
                root.update(cx, |_, cx| cx.notify());
            });
            cx.run_until_parked();
        }
        cx.update(|_, cx| {
            assert_eq!(starts(cx), 1);
            let op = pane.read(cx).op.read(cx);
            assert_eq!(op.reference, plain.qualified());
            assert!(op.props.is_some());
            assert!(matches!(op.state, CreateState::Waiting | CreateState::Asking));
            assert!(cx.default_global::<Placed>().0.is_empty(), "no slot: placed nowhere");
        });
    }

    fn state(pane: &gpui::Entity<CreateOp>, cx: &mut gpui::TestAppContext) -> CreateState {
        pane.update(cx, |pane, cx| pane.step(cx));
        pane.read_with(cx, |pane, _| pane.state.clone())
    }

    /// A create under way is for the pane it was made for: the same id in a
    /// pane for another computer, run, project or thread doesn't ask.
    #[gpui::test]
    fn an_id_started_for_another_pane_doesnt_ask_here(cx: &mut gpui::TestAppContext) {
        connected("boot-1", cx);
        let props = CreateProps::fresh(Some("boot-1".into()));
        let context =
            panels::RemoteProps { project: Some("/p".into()), ..panels::RemoteProps::default() };
        let pane = pane_for(Some(props.clone()), context.clone(), cx);
        started_here(&pane, "boot-1", cx);
        assert_eq!(state(&pane, cx), CreateState::Waiting);

        let other_project = panels::RemoteProps { project: Some("/q".into()), ..context.clone() };
        let other_thread = panels::RemoteProps { thread: Some("t".into()), ..context.clone() };
        let newer_boot = CreateProps { boot: Some("boot-2".into()), ..props.clone() };
        for copy in [
            pane_for(Some(props.clone()), other_project, cx),
            pane_for(Some(props.clone()), other_thread, cx),
            pane_for(Some(newer_boot), context.clone(), cx),
        ] {
            assert_eq!(state(&copy, cx), CreateState::New);
        }
        // Another computer, with everything else the same.
        let elsewhere = pane_for(Some(props.clone()), context.clone(), cx);
        elsewhere.update(cx, |pane, _| pane.server = "fedcba9876543210".into());
        assert_eq!(state(&elsewhere, cx), CreateState::New);
        // Another pane with the same reference text but not the one made:
        // the reference must match too.
        let same = pane_for(Some(props), context, cx);
        same.update(cx, |pane, _| pane.reference.push('x'));
        assert_eq!(state(&same, cx), CreateState::New);
    }

    /// Pairing the computer again (#420): a pane waiting to open a terminal
    /// there asks the new pairing, with the same id. Another computer's
    /// create stays as it was.
    #[gpui::test]
    fn pairing_again_asks_the_new_pairing(cx: &mut gpui::TestAppContext) {
        use super::super::mirror::ServerState;
        connected("boot-1", cx);
        let props = CreateProps::fresh(Some("boot-1".into()));
        let pane = pane_for(Some(props.clone()), panels::RemoteProps::default(), cx);
        let elsewhere = pane_for(
            Some(CreateProps::fresh(Some("boot-1".into()))),
            panels::RemoteProps::default(),
            cx,
        );
        elsewhere.update(cx, |pane, _| pane.server = "fedcba9876543210".into());
        cx.update(|cx| {
            for op in [&pane, &elsewhere] {
                let reference = op.read(cx).reference.clone();
                cx.default_global::<Creates>().0.insert(reference, op.clone());
            }
        });
        started_here(&pane, "boot-1", cx);
        started_here(&elsewhere, "boot-1", cx);
        // Offline: waiting to ask once the computer is back.
        assert_eq!(state(&pane, cx), CreateState::Waiting);
        cx.update(|cx| repaired(SERVER, cx));
        assert_eq!(pane.read_with(cx, |pane, _| pane.state.clone()), CreateState::Waiting);
        cx.update(|cx| assert_eq!(cx.default_global::<Starts>().0.len(), 2));
        // The new pairing connects in the same run of B: asked again.
        cx.update(|cx| online(ServerState::Connected, cx));
        assert_eq!(state(&pane, cx), CreateState::Asking);
    }

    /// A pane asking when the computer is paired again asks again, and the
    /// old ask's reply, a failure or a success, changes nothing: no retry,
    /// no terminal placed.
    #[gpui::test]
    fn an_ask_under_way_when_paired_again_asks_again(cx: &mut gpui::TestAppContext) {
        use super::super::mirror::ServerState;
        connected("boot-1", cx);
        cx.update(|cx| {
            online(ServerState::Connected, cx);
            no_layout(cx);
        });
        let props = CreateProps::fresh(Some("boot-1".into()));
        let pane = pane_for(Some(props.clone()), panels::RemoteProps::default(), cx);
        cx.update(|cx| {
            let reference = pane.read(cx).reference.clone();
            cx.default_global::<Creates>().0.insert(reference, pane.clone());
        });
        pane.update(cx, |pane, cx| {
            let create = props.create.clone();
            pane.record(
                "boot-1".into(),
                create,
                pane.reference.clone(),
                Some("pane-1".into()),
                false,
                cx,
            );
        });
        assert_eq!(state(&pane, cx), CreateState::Asking);
        let old = pane.read_with(cx, |pane, _| pane.ask);
        cx.update(|cx| repaired(SERVER, cx));
        let waiting = |cx: &mut gpui::TestAppContext| {
            assert_eq!(pane.read_with(cx, |pane, _| pane.state.clone()), CreateState::Waiting);
            pane.read_with(cx, |pane, _| assert!(pane.retry.is_none()));
        };
        waiting(cx);
        let lost = Ok(Err(hal_remote_client::Error::Disconnected));
        pane.update(cx, |pane, cx| pane.answered(&props.create, old, lost, cx));
        waiting(cx);
        let created = Ok(Ok(hal_remote_proto::Response::TerminalCreated {
            reference: "terminal:old".into(),
        }));
        pane.update(cx, |pane, cx| pane.answered(&props.create, old, created, cx));
        waiting(cx);
        cx.run_until_parked();
        cx.update(|cx| assert!(cx.default_global::<Placed>().0.is_empty(), "nothing placed"));
        waiting(cx);
    }

    /// An ask made under the old pairing is answered late, after the
    /// computer was paired again and the same create was asked of the new
    /// one: the old reply is stale. It neither retires the create nor says
    /// the terminal opened.
    #[gpui::test]
    fn a_reply_from_before_pairing_again_changes_nothing(cx: &mut gpui::TestAppContext) {
        use super::super::mirror::ServerState;
        connected("boot-1", cx);
        cx.update(|cx| {
            online(ServerState::Connected, cx);
            no_layout(cx);
        });
        let props = CreateProps::fresh(Some("boot-1".into()));
        let pane = pane_for(Some(props.clone()), panels::RemoteProps::default(), cx);
        cx.update(|cx| {
            let reference = pane.read(cx).reference.clone();
            cx.default_global::<Creates>().0.insert(reference, pane.clone());
        });
        started_here(&pane, "boot-1", cx);
        assert_eq!(state(&pane, cx), CreateState::Asking);
        let old = pane.read_with(cx, |pane, _| pane.ask);
        cx.update(|cx| repaired(SERVER, cx));
        // Asked again of the new pairing, the same id.
        assert_eq!(state(&pane, cx), CreateState::Asking);
        let created_reply = |process: &str| {
            Ok(Ok(hal_remote_proto::Response::TerminalCreated {
                reference: format!("terminal:{process}"),
            }))
        };
        pane.update(cx, |pane, cx| pane.answered(&props.create, old, created_reply("old"), cx));
        cx.update(|cx| {
            assert!(started(&props.create, cx).is_some(), "still under way");
            assert!(!cx.default_global::<Completed>().0.iter().any(|r| r.contains(&props.create)));
        });
        assert_eq!(pane.read_with(cx, |pane, _| pane.state.clone()), CreateState::Asking);
        // A late failure of the old ask is stale too.
        let refused = Ok(Err(hal_remote_client::Error::Host { reason: "no".into() }));
        pane.update(cx, |pane, cx| pane.answered(&props.create, old, refused, cx));
        assert_eq!(pane.read_with(cx, |pane, _| pane.state.clone()), CreateState::Asking);
        // The new ask's own reply counts.
        cx.update(|cx| created(&pane, &props.create, "new", cx));
        cx.update(|cx| assert!(started(&props.create, cx).is_none(), "done"));
        assert!(matches!(pane.read_with(cx, |pane, _| pane.state.clone()), CreateState::Failed(_)));
    }

    /// After this app restarts nothing is under way: a pane carrying an id
    /// starts it again, the same id, so B opens no second shell if it
    /// answered the first ask.
    #[gpui::test]
    fn after_a_restart_a_pane_starts_its_same_id(cx: &mut gpui::TestAppContext) {
        connected("boot-1", cx);
        let props = CreateProps::fresh(Some("boot-1".into()));
        let pane = pane_for(Some(props.clone()), panels::RemoteProps::default(), cx);
        let reference = pane.read_with(cx, |pane, _| pane.reference.clone());
        assert_eq!(state(&pane, cx), CreateState::New);
        press(cx, |cx| pane.update(cx, |pane, cx| pane.start(None, None, None, cx)));
        let made = cx.update(|cx| started(&props.create, cx)).expect("started");
        assert_eq!(made.create, props.create);
        assert_eq!(made.reference, reference);
        assert_eq!(made.boot, "boot-1");
        assert_eq!(state(&pane, cx), CreateState::Waiting);
        // What goes: the record's, nothing of the pane's.
        assert_eq!(
            made.request(),
            hal_remote_proto::Request::TerminalCreate {
                create: props.create.clone(),
                project: None,
                thread: None,
                boot: Some("boot-1".into()),
            }
        );

        // B started cold meanwhile: it says so, sends nothing.
        cx.update(|cx| retire(&props.create, cx));
        pane.update(cx, |pane, _| pane.state = CreateState::New);
        connected("boot-2", cx);
        press(cx, |cx| pane.update(cx, |pane, cx| pane.start(None, None, None, cx)));
        cx.update(|cx| assert!(started(&props.create, cx).is_none()));
        assert!(matches!(state(&pane, cx), CreateState::Failed(why) if why.contains("restarted")));
    }

    /// Before this connection says which run B is in, nothing starts.
    #[gpui::test]
    fn nothing_starts_before_bs_run_is_known(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            panels::set_terminal_access(
                SERVER,
                panels::TermAccess { input: true, create: true, close: false, boot: None },
                cx,
            );
        });
        let props = CreateProps::fresh(Some("boot-1".into()));
        let pane = pane_for(Some(props.clone()), panels::RemoteProps::default(), cx);
        press(cx, |cx| pane.update(cx, |pane, cx| pane.start(None, None, None, cx)));
        cx.update(|cx| assert!(started(&props.create, cx).is_none()));
        assert_eq!(state(&pane, cx), CreateState::New);
    }

    #[gpui::test]
    fn a_create_unanswered_for_ten_minutes_stops_retrying(cx: &mut gpui::TestAppContext) {
        connected("boot-1", cx);
        let props = CreateProps::fresh(Some("boot-1".into()));
        let pane = pane_for(Some(props.clone()), panels::RemoteProps::default(), cx);
        started_here(&pane, "boot-1", cx);
        cx.update(|cx| {
            let starts = &mut cx.default_global::<Starts>().0;
            starts.get_mut(&props.create).unwrap().minted = now_ms() - CREATE_RETRY_MS - 1;
        });
        assert_eq!(state(&pane, cx), CreateState::Expired);
        // Retired: nothing more goes for it.
        cx.update(|cx| assert!(started(&props.create, cx).is_none()));
    }

    /// A text field the user types in, beside a pane asking to open a
    /// terminal.
    struct Typing {
        field: gpui::FocusHandle,
        typed: std::rc::Rc<std::cell::RefCell<String>>,
        pane: gpui::Entity<CreatePane>,
    }

    impl gpui::Render for Typing {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            use gpui::{InteractiveElement as _, ParentElement as _, Styled as _};
            let typed = self.typed.clone();
            gpui::div()
                .size_full()
                .child(
                    gpui::div()
                        .id("field")
                        .track_focus(&self.field)
                        .on_key_down(move |event: &gpui::KeyDownEvent, _, _| {
                            typed.borrow_mut().push_str(&event.keystroke.key);
                        })
                        .size_10(),
                )
                .child(self.pane.clone())
        }
    }

    /// Two layouts drew the same create in a slot of the same name: the
    /// one it didn't start in never lends its keyboard focus to the
    /// terminal, whichever pane it is; the one it started in does.
    #[gpui::test]
    fn another_layouts_pane_in_the_same_slot_never_lends_its_focus(cx: &mut gpui::TestAppContext) {
        const GRID: &str = "someone.grid/grid";
        connected("boot-1", cx);
        cx.update(no_layout);
        let props = CreateProps::fresh(Some("boot-1".into()));
        let op = pane_for(Some(props.clone()), panels::RemoteProps::default(), cx);
        let started_in = cx.update(|cx| mount(&op, Some("pane-1"), cx));
        let other = cx.update(|cx| {
            let pane = CreatePane::new(&op, Some("pane-1".into()), Some(GRID.into()), None, cx);
            let key = (op.read(cx).reference.clone(), Some("pane-1".into()), Some(GRID.into()));
            cx.default_global::<Mounts>().0.insert(key, pane.clone());
            pane
        });
        let (root, cx) = cx.add_window_view(|_, cx| Typing {
            field: cx.focus_handle(),
            typed: std::rc::Rc::default(),
            pane: started_in.clone(),
        });
        let approve = |op: &gpui::Entity<CreateOp>, cx: &mut App| {
            op.update(cx, |op, cx| {
                let reference = op.reference.clone();
                let create = props.create.clone();
                op.record("boot-1".into(), create, reference, Some("pane-1".into()), false, cx);
                set_origin(&props.create, Some(TILING.into()), cx);
            });
        };
        cx.update(|window, cx| {
            let field = root.read(cx).field.clone();
            window.focus(&field, cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let field = root.read(cx).field.clone();
            approve(&op, cx);
            other.update(cx, |pane, _| pane.last_focus = Some(field.clone()));
            started_in.update(cx, |pane, _| pane.last_focus = None);
            created(&op, &props.create, "term-x-1", cx);
            assert!(!remote::take_focus_request(SERVER, "term-x-1", window, cx));
            // The pane it started in, with the focus: it hands it on.
            approve(&op, cx);
            started_in.update(cx, |pane, _| pane.last_focus = Some(field));
            created(&op, &props.create, "term-x-2", cx);
            assert!(remote::take_focus_request(SERVER, "term-x-2", window, cx));
        });
    }

    /// A finished create hands the focus on when its pane has it: the pane
    /// after a fresh id took over the replaced pane's focus.
    #[gpui::test]
    fn a_created_terminal_takes_the_focus_from_the_handle_that_has_it(
        cx: &mut gpui::TestAppContext,
    ) {
        connected("boot-1", cx);
        let props = CreateProps::fresh(Some("boot-1".into()));
        let op = pane_for(Some(props.clone()), panels::RemoteProps::default(), cx);
        let pane = cx.update(|cx| mount(&op, None, cx));
        let (root, cx) = cx.add_window_view(|_, cx| Typing {
            field: cx.focus_handle(),
            typed: std::rc::Rc::default(),
            pane: pane.clone(),
        });
        // The fresh-id path: the replaced pane had the keyboard; the new
        // pane takes it.
        cx.update(|window, cx| {
            cx.set_global(crate::plugins::registry::PluginRegistry::default());
            cx.set_global(crate::plugins::config::UiConfig::default());
            let old = cx.focus_handle();
            window.focus(&old, cx);
            pane.update(cx, |pane, _| pane.inherit_focus = Some(old));
            root.update(cx, |_, cx| cx.notify());
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(pane.read(cx).focus.is_focused(window), "on the pane");
            created(&op, &props.create, "term-x-1", cx);
            assert!(remote::take_focus_request(SERVER, "term-x-1", window, cx));
        });
        // Neither: nothing to hand on.
        cx.update(|window, cx| {
            let field = root.read(cx).field.clone();
            window.focus(&field, cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            created(&op, &props.create, "term-x-3", cx);
            assert!(!remote::take_focus_request(SERVER, "term-x-3", window, cx));
        });
        // No layout to place it in: it says where the shell is, and offers
        // a new one rather than this create again.
        cx.run_until_parked();
        cx.update(|_, cx| {
            let op = op.read(cx);
            assert!(
                matches!(&op.state, CreateState::Failed(why) if why.contains("listed in")),
                "{:?}",
                op.state
            );
            assert_eq!(op.says("B", true, cx).1, "Open a new terminal");
        });
    }

    /// The panes `create_pane` mounted for `remote` in `slots`.
    fn mounted(
        remote: &panels::RemoteRef,
        slots: [&str; 2],
        cx: &mut gpui::TestAppContext,
    ) -> [gpui::Entity<CreatePane>; 2] {
        cx.update(|cx| {
            slots.map(|slot| {
                create_pane(remote, Some(slot), Some(TILING), cx);
                let key = (remote.qualified(), Some(slot.to_owned()), Some(TILING.to_owned()));
                cx.default_global::<Mounts>().0[&key].clone()
            })
        })
    }

    /// One create shown in two panes (two workspaces, or the layout showing
    /// it twice): one ask, and its terminal goes to the pane it started in,
    /// whichever drew last.
    #[gpui::test]
    fn a_create_shown_twice_goes_to_the_pane_it_started_in(cx: &mut gpui::TestAppContext) {
        connected("boot-1", cx);
        cx.update(|cx| {
            no_layout(cx);
        });
        // Its id, asked before this app restarted: the same id again.
        let props = CreateProps::fresh(Some("boot-1".into()));
        let remote = with_props(&props);
        let [first, second] = mounted(&remote, ["pane-1", "pane-2"], cx);
        let op = first.read_with(cx, |p, _| p.op.clone());
        assert!(second.read_with(cx, |p, _| p.op == op), "one create");
        press(cx, |cx| first.update(cx, |pane, cx| pane.start(cx)));
        cx.update(|cx| {
            let made = started(&props.create, cx).expect("started");
            assert_eq!(made.slot.as_deref(), Some("pane-1"));
        });
        // The second draws again; then the reply lands.
        mounted(&remote, ["pane-2", "pane-1"], cx);
        cx.update(|cx| created(&op, &props.create, "term-x-1", cx));
        cx.run_until_parked();
        let old = remote.qualified();
        cx.update(|cx| {
            let placed = &cx.default_global::<Placed>().0;
            assert_eq!(placed.len(), 1, "{placed:?}");
            assert_eq!((placed[0].0.as_str(), &placed[0].1), ("pane-1", &old));
            // Its id came with the pane (asked before a restart): placed
            // only, never recorded as a workspace's shell, since B answers
            // that id with whatever terminal it opened for it, maybe for
            // another pane.
            assert_eq!(placed[0].3, REPLACE_IN_PANE);
            // The other pane says where it went, and the create stays
            // answered: no second ask when it draws again.
            let op = op.read(cx);
            assert!(matches!(&op.state, CreateState::Failed(why) if why.contains("listed in")));
            assert!(cx.default_global::<Creates>().0.contains_key(&old));
            // Even once its record is dropped: shown again, it says so.
            cx.default_global::<Creates>().0.clear();
            cx.default_global::<Mounts>().0.clear();
            create_pane(&remote, Some("pane-3"), Some(TILING), cx);
            let op = cx.default_global::<Creates>().0[&old].clone();
            assert!(
                matches!(&op.read(cx).state, CreateState::Failed(why) if why.contains("listed in"))
            );
        });

        // A new id: the pane it started in gets it.
        cx.update(|cx| cx.default_global::<Placed>().0.clear());
        let remote = panels::RemoteRef::new(SERVER, "terminal:new", panels::RemoteProps::default());
        let [first, second] = mounted(&remote, ["pane-1", "pane-2"], cx);
        press(cx, |cx| first.update(cx, |pane, cx| pane.start(cx)));
        cx.run_until_parked();
        cx.update(|cx| {
            let placed = cx.default_global::<Placed>().0.clone();
            assert_eq!(placed.len(), 1, "{placed:?}");
            assert_eq!((placed[0].0.as_str(), &placed[0].1), ("pane-1", &remote.qualified()));
            // A new id isn't a terminal: the generic replacement, which
            // records nothing.
            assert_eq!(placed[0].3, REPLACE_IN_PANE);
            // The other shows the same create: on its way, not started again.
            let other = second.read(cx).op.read(cx);
            assert_eq!(other.state, CreateState::Waiting);
            assert_eq!(other.reference, remote.qualified());
        });
    }

    fn starts(cx: &mut App) -> usize {
        cx.default_global::<Starts>().0.len()
    }

    /// Starting a create already on its way (its reply withheld), from the
    /// pane it started in or another showing it, mints nothing more: one
    /// id, one ask.
    #[gpui::test]
    fn starting_again_while_a_create_is_on_its_way_mints_nothing(cx: &mut gpui::TestAppContext) {
        connected("boot-1", cx);
        cx.update(|cx| {
            no_layout(cx);
        });
        // The same id again (asked before a restart).
        let props = CreateProps::fresh(Some("boot-1".into()));
        let remote = with_props(&props);
        let [first, second] = mounted(&remote, ["pane-1", "pane-2"], cx);
        press(cx, |cx| first.update(cx, |pane, cx| pane.start(cx)));
        press(cx, |cx| first.update(cx, |pane, cx| pane.start(cx)));
        press(cx, |cx| second.update(cx, |pane, cx| pane.start(cx)));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(starts(cx), 1);
            assert!(cx.default_global::<Placed>().0.is_empty(), "no new id");
            assert_eq!(first.read(cx).op.read(cx).state, CreateState::Waiting);
        });

        // A plain launcher: starting gives it a new id, in its pane.
        let remote = panels::RemoteRef::new(SERVER, "terminal:new", panels::RemoteProps::default());
        let [plain, _] = mounted(&remote, ["pane-3", "pane-4"], cx);
        press(cx, |cx| plain.update(cx, |pane, cx| pane.start(cx)));
        cx.run_until_parked();
        let new = cx.update(|cx| {
            let placed = cx.default_global::<Placed>().0.clone();
            assert_eq!(placed.len(), 1, "{placed:?}");
            assert_eq!(starts(cx), 2);
            placed[0].2.clone()
        });
        let fresh = panels::parse(&new).unwrap();
        let [mine, copy] = mounted(&fresh, ["pane-3", "pane-4"], cx);
        // Its pane and a copy, started again: one id for each create.
        press(cx, |cx| mine.update(cx, |pane, cx| pane.start(cx)));
        press(cx, |cx| copy.update(cx, |pane, cx| pane.start(cx)));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(starts(cx), 2, "one id for each create");
            assert_eq!(cx.default_global::<Placed>().0.len(), 1);
        });
    }

    /// A pane carrying an id started for another pane (another project,
    /// say) isn't stuck: it makes a new create for its own context, leaving
    /// the other's alone.
    #[gpui::test]
    fn a_copied_id_started_elsewhere_gets_a_new_one(cx: &mut gpui::TestAppContext) {
        connected("boot-1", cx);
        cx.update(|cx| {
            no_layout(cx);
        });
        let props = CreateProps::fresh(Some("boot-1".into()));
        let theirs =
            panels::RemoteProps { project: Some("/p".into()), ..panels::RemoteProps::default() };
        let op = pane_for(Some(props.clone()), theirs, cx);
        started_here(&op, "boot-1", cx);
        let made = cx.update(|cx| started(&props.create, cx).unwrap());
        // The same id in a pane for another project.
        let mine = panels::RemoteProps {
            project: Some("/q".into()),
            props: serde_json::to_string(&props).unwrap(),
            ..panels::RemoteProps::default()
        };
        let remote = panels::RemoteRef::new(SERVER, "terminal:new", mine);
        let [pane, _] = mounted(&remote, ["pane-1", "pane-2"], cx);
        press(cx, |cx| pane.update(cx, |pane, cx| pane.start(cx)));
        cx.run_until_parked();
        cx.update(|cx| {
            let placed = cx.default_global::<Placed>().0.clone();
            assert_eq!(placed.len(), 1, "a new create, in this pane: {placed:?}");
            assert_eq!(placed[0].0, "pane-1");
            let new = panels::parse(&placed[0].2).unwrap();
            let fresh = CreateProps::read(&new.context.props).unwrap();
            assert_ne!(fresh.create, props.create);
            let started = started(&fresh.create, cx).unwrap();
            assert_eq!(started.project.as_deref(), Some("/q"));
            assert_eq!(started.slot.as_deref(), Some("pane-1"));
            assert_eq!(super::started(&props.create, cx), Some(made), "theirs untouched");
        });
    }

    /// A create that mints its id records what opens (through the layout's
    /// `terminal-created`); the same id started again in another pane after
    /// a restart (the app's memory of it gone, B answering with the
    /// terminal it already opened) is only placed there, never recorded.
    #[gpui::test]
    fn only_a_minted_create_may_become_a_workspaces_shell(cx: &mut gpui::TestAppContext) {
        connected("boot-1", cx);
        cx.update(no_layout);
        let mine = panels::RemoteProps {
            project: Some("/w/app".into()),
            ..panels::RemoteProps::default()
        };
        let plain = panels::RemoteRef::new(SERVER, "terminal:new", mine);
        let [pane, _] = mounted(&plain, ["pane-1", "pane-2"], cx);
        press(cx, |cx| pane.update(cx, |pane, cx| pane.start(cx)));
        cx.run_until_parked();
        let minted = cx.update(|cx| {
            let placed = cx.default_global::<Placed>().0.clone();
            assert_eq!(placed.len(), 1, "{placed:?}");
            assert_eq!(placed[0].3, REPLACE_IN_PANE, "the new id's own swap");
            panels::parse(&placed[0].2).unwrap()
        });
        let props = CreateProps::read(&minted.context.props).unwrap();
        cx.update(|cx| {
            // Its workspace was told it waits there, by the layout shown.
            let pending = cx.default_global::<Pending>().0.clone();
            assert_eq!(pending, [("pane-1".to_owned(), minted.qualified())]);
            let layout = started(&props.create, cx).and_then(|a| a.layout);
            assert_eq!(layout.as_deref(), Some("hal.layouts/tiling"));
        });
        let [first, _] = mounted(&minted, ["pane-1", "pane-2"], cx);
        let op = first.read_with(cx, |p, _| p.op.clone());
        cx.update(|cx| created(&op, &props.create, "term-1", cx));
        cx.run_until_parked();
        cx.update(|cx| {
            let placed = cx.default_global::<Placed>().0.clone();
            assert_eq!(placed.len(), 2, "{placed:?}");
            assert_eq!((placed[1].0.as_str(), placed[1].3), ("pane-1", TERMINAL_CREATED));
            // The app restarts: what it knew of that create is gone.
            cx.default_global::<Placed>().0.clear();
            cx.default_global::<Starts>().0.clear();
            cx.default_global::<Completed>().0.clear();
            cx.default_global::<Creates>().0.clear();
            cx.default_global::<Mounts>().0.clear();
        });
        // The launcher with that id, shown in another workspace's pane,
        // started there: B answers with the terminal it opened before.
        let [copy, _] = mounted(&minted, ["pane-1048577", "pane-1048578"], cx);
        press(cx, |cx| copy.update(cx, |pane, cx| pane.start(cx)));
        cx.run_until_parked();
        let op = copy.read_with(cx, |p, _| p.op.clone());
        cx.update(|cx| {
            assert_eq!(started(&props.create, cx).map(|a| a.fresh), Some(false));
            created(&op, &props.create, "term-1", cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let placed = cx.default_global::<Placed>().0.clone();
            assert_eq!(placed.len(), 1, "{placed:?}");
            assert_eq!((placed[0].0.as_str(), placed[0].3), ("pane-1048577", REPLACE_IN_PANE));
            assert!(cx.default_global::<Pending>().0.len() == 1, "a carried id waits nowhere");
        });
    }

    /// The configured layout changes while the old layout's pane is still
    /// drawn: starting from it records, places and marks nothing, in the
    /// layout shown now or any other. Nor does one whose layout changes
    /// between the start and its swap.
    #[gpui::test]
    fn a_start_from_a_layout_no_longer_shown_does_nothing(cx: &mut gpui::TestAppContext) {
        connected("boot-1", cx);
        cx.update(no_layout);
        let mine = panels::RemoteProps {
            project: Some("/w/app".into()),
            ..panels::RemoteProps::default()
        };
        let plain = panels::RemoteRef::new(SERVER, "terminal:new", mine);
        let [pane, _] = mounted(&plain, ["pane-1", "pane-2"], cx);
        cx.update(|cx| cx.set_global(LayoutNow("someone.grid/grid".into())));
        press(cx, |cx| pane.update(cx, |pane, cx| pane.start(cx)));
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(cx.default_global::<Placed>().0.is_empty());
            assert!(cx.default_global::<Pending>().0.is_empty());
            assert!(cx.default_global::<Starts>().0.is_empty(), "nothing started");
        });
        // Back on tiling, it starts; but the layout changes before
        // its swap: placed and marked nowhere.
        cx.update(|cx| cx.set_global(LayoutNow(TILING.into())));
        press(cx, |cx| {
            pane.update(cx, |pane, cx| {
                pane.start(cx);
                cx.set_global(LayoutNow("someone.grid/grid".into()));
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(cx.default_global::<Placed>().0.is_empty());
            assert!(cx.default_global::<Pending>().0.is_empty());
        });
    }

    /// Another layout is shown by the time B answers a create started under
    /// the first: the terminal is placed, never recorded.
    #[gpui::test]
    fn a_create_answered_under_another_layout_is_only_placed(cx: &mut gpui::TestAppContext) {
        connected("boot-1", cx);
        cx.update(no_layout);
        let mine = panels::RemoteProps {
            project: Some("/w/app".into()),
            ..panels::RemoteProps::default()
        };
        let plain = panels::RemoteRef::new(SERVER, "terminal:new", mine);
        let [pane, _] = mounted(&plain, ["pane-1", "pane-2"], cx);
        press(cx, |cx| pane.update(cx, |pane, cx| pane.start(cx)));
        cx.run_until_parked();
        let minted = cx.update(|cx| panels::parse(&cx.default_global::<Placed>().0[0].2).unwrap());
        let props = CreateProps::read(&minted.context.props).unwrap();
        let [first, _] = mounted(&minted, ["pane-1", "pane-2"], cx);
        let op = first.read_with(cx, |p, _| p.op.clone());
        cx.update(|cx| {
            cx.set_global(LayoutNow("someone.grid/grid".into()));
            created(&op, &props.create, "term-1", cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let placed = cx.default_global::<Placed>().0.clone();
            assert_eq!(placed.len(), 2, "{placed:?}");
            assert_eq!((placed[1].0.as_str(), placed[1].3), ("pane-1", REPLACE_IN_PANE));
        });
    }
}
