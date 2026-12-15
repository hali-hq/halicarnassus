//! This app as a client of other computers running Halicarnassus (often a
//! headless Linux server, `halicarnassus --headless`): pairing with them,
//! their keys, and staying connected (T-km5m, stage 2 of
//! `docs/design/desktop-remote-client.md`). `src/remote/` is the other
//! side, the server phones and other computers connect to.
//!
//! - `model.rs`: the computers, pairings and their states; pure, tested.
//! - `driver.rs`: a remote client's sockets and timers, off the main thread.
//! - `secrets.rs`: keys in the Keychain (a private file off the Mac).
//! - `network.rs`: network changes. Bonjour answers with a paired
//!   computer's local address come from `remote::Browser`, beside the
//!   server's own advertisement.
//! - `ids.rs`: qualified ids (`remote:<server>:<id>`) and the typed target
//!   reads and effects route by (stage 3).
//! - `mirror.rs`: what paired computers share (projects, threads, the
//!   transcripts views show), in memory only.
//! - `routing.rs`: the host's two seams for remote ids: reads (for
//!   `host_api`) and effects (for the dispatcher).
//!
//! - `sends.rs`, `alerts.rs`, `actions.rs`: acting on remote threads
//!   (stage 4): messages and new threads held while offline, answers,
//!   settings, models, details, seen, the alerts, the pins.
//!
//! What another computer shares is never exported again to this app's own
//! phones or clients: `src/remote/` serves local threads only. Its
//! clipboard, link and view effects are dropped (the client has no
//! extension for views).
//!
//! Pairing links and codes stay in memory: never in Settings, the log, or
//! what `hal` prints.

pub mod actions;
mod alerts;
pub mod approvals;
pub mod complete;
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "remote PDFs open in WebKit pages, which only macOS has")
)]
pub mod documents;
mod driver;
pub mod forward;
pub mod ids;
pub mod images;
pub mod links;
pub(crate) mod mirror;
mod model;
mod network;
pub mod outgoing;
mod panel_nodes;
pub mod panels;
mod projects;
pub mod routing;
pub(crate) mod secrets;
pub(crate) mod sends;
pub mod term_close;
pub mod term_worker;
pub mod terminals;
pub mod thread_ops;

use std::sync::{Arc, mpsc as std_mpsc};

use futures::{StreamExt as _, channel::mpsc};
use gpui::{App, AppContext as _, Global};
use serde::{Deserialize, Serialize};

#[cfg(test)]
pub(crate) use mirror::ServerInfo;

#[cfg(test)]
mod approvals_tests;
#[cfg(test)]
mod projects_tests;
#[cfg(test)]
mod repair_tests;
pub use mirror::{Presence, ServerState};
pub use model::{Action, Listed, State};

use model::{Computers, Done, Job, LinkId};

/// A paired computer as Settings keeps it. Its key isn't here: it's in the
/// Keychain ([`secrets`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    /// The computer's own id (16 hex digits, its `Welcome::mac_id`), which
    /// never changes.
    pub id: String,
    /// What the list calls it: its own name, or the user's for it.
    pub name: String,
    /// The user named it: its own name doesn't replace theirs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub renamed: bool,
    /// The user's initials for this computer on this Mac.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initials: Option<String>,
    /// `<name>.<tailnet>.ts.net:<port>`, if it has a Tailscale path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailnet: Option<String>,
    /// `<ip>:<port>` on the local network, last known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lan: Option<String>,
    /// Unix seconds.
    #[serde(default)]
    pub paired_at: u64,
}

/// What comes to the main thread.
enum Msg {
    /// A link's changes ([`driver::Notify`]).
    Drained(LinkId, Box<model::Drained>),
    Done(Done),
    Network {
        lan: bool,
        tailnet: bool,
    },
    /// Bonjour found a computer's local address, or lost it.
    Lan {
        server: String,
        addr: Option<String>,
    },
    /// A `hal` command from local thread `thread` was taken to send to
    /// `server`: it may message that thread back ([`forward::allow_replies`]).
    AllowReplies {
        server: String,
        thread: String,
    },
}

struct Global_ {
    model: Computers,
    tx: mpsc::UnboundedSender<Msg>,
    /// To the worker thread, once it's started.
    worker: Option<std_mpsc::Sender<Job>>,
    /// Watching the network while any computer is paired.
    network: Option<network::Monitor>,
    /// Browsing for the computers on the local network, likewise.
    browser: Option<crate::remote::Browser>,
    /// Starting either failed: not tried again (and logged again) on every
    /// message, only once no computer is left and one comes.
    watch_failed: bool,
}

impl Global for Global_ {}

/// What paired computers share ([`mirror::Mirror`]), apart from their
/// connections so tests can fill it without any.
#[derive(Default)]
pub struct Remotes {
    pub mirror: mirror::Mirror,
    pub acting: actions::Acting,
    pub pictures: images::Pictures,
}

impl Global for Remotes {}

/// The channel the host says on that remote servers changed: one came or
/// went, its state or name changed, or its project list did
/// (`channel-changed`). Not for streaming updates.
pub const SERVERS_CHANNEL: &str = "hal.remote/servers";

/// What paired computers share, if it's set up.
pub fn mirror(cx: &App) -> Option<&mirror::Mirror> {
    cx.try_global::<Remotes>().map(|r| &r.mirror)
}

/// Load the paired computers and connect to them. Once, at launch.
pub fn init(cx: &mut App) {
    let (tx, mut rx) = mpsc::unbounded();
    // The name pairing gives the other computer runs `scutil` once:
    // here, off the main thread, before any link is made.
    cx.background_spawn(async {
        crate::remote::computer_name();
    })
    .detach();
    documents::sweep_at_launch(cx);
    let saved = crate::settings::get(|s| s.computers.clone());
    let (pins, drafts) = crate::settings::get(|s| (s.remote_pins.clone(), s.remote_drafts.clone()));
    let acting = actions::Acting::load(pins, drafts, |id| saved.iter().any(|c| c.id == id));
    let model = Computers::load(saved);
    cx.set_global(Remotes { acting, ..Remotes::default() });
    cx.set_global(Global_ {
        model,
        tx,
        worker: None,
        network: None,
        browser: None,
        watch_failed: false,
    });
    cx.spawn(async move |cx| {
        while let Some(msg) = rx.next().await {
            cx.update(|cx| handle(msg, cx));
        }
    })
    .detach();
    settle(cx);
    // At launch too: a cold restore finds its servers connecting, not gone.
    sync_servers(cx);
}

fn handle(msg: Msg, cx: &mut App) {
    if let Msg::AllowReplies { server, thread } = &msg {
        return forward::allow_replies(server, thread, cx);
    }
    let mut new_link = link_maker(cx);
    let model = &mut cx.global_mut::<Global_>().model;
    let mut shared = None;
    match msg {
        Msg::Drained(link, drained) => shared = model.drained(link, *drained),
        Msg::Done(done) => model.done(done, &mut new_link),
        Msg::Network { lan, tailnet } => model.network_changed(lan, tailnet),
        Msg::Lan { server, addr } => model.lan(&server, addr.as_deref()),
        Msg::AllowReplies { .. } => {}
    }
    settle(cx);
    if let Some((server, mut changes, mut panels)) = shared {
        panels.plugin_names = changes.plugins.take();
        let extra = actions::Extra {
            held: changes.held.take(),
            notifications: std::mem::take(&mut changes.notifications),
            withdrawn: std::mem::take(&mut changes.withdrawn_notifications),
            details: std::mem::take(&mut changes.details),
            archive_changed: changes.archive_changed,
            connected: matches!(
                changes.connection,
                Some(hal_remote_client::Connection::Connected { .. })
            ),
        };
        let lost = changes
            .connection
            .as_ref()
            .is_some_and(|c| !matches!(c, hal_remote_client::Connection::Connected { .. }));
        approvals::apply(
            &server,
            changes.approvals.take(),
            changes.app_notifications.take(),
            lost,
            cx,
        );
        let applied = cx.global_mut::<Remotes>().mirror.apply(&server, changes);
        actions::drained(&server, extra, &applied, cx);
        routing::tell(applied, cx);
        panels::apply(&server, panels, cx);
    }
}

/// After a change: start the jobs it queued, watch the network and browse
/// while any computer is there, and redraw Settings if the list changed.
fn settle(cx: &mut App) {
    let global = cx.global_mut::<Global_>();
    let jobs = global.model.take_jobs();
    if !jobs.is_empty() {
        let worker = global.worker.get_or_insert_with(|| start_worker(global.tx.clone()));
        for job in jobs {
            if worker.send(job).is_err() {
                log!("[computers] the worker is gone: a change wasn't saved");
            }
        }
    }
    let any = global.model.any();
    let watch = any && !global.watch_failed;
    if watch && global.network.is_none() {
        let tx = global.tx.clone();
        global.network = network::Monitor::start(move |lan, tailnet| {
            let _ = tx.unbounded_send(Msg::Network { lan, tailnet });
        })
        .map_err(|err| log!("[computers] can't watch the network: {err}"))
        .ok();
        global.watch_failed |= global.network.is_none();
    }
    if watch && global.browser.is_none() {
        let tx = global.tx.clone();
        global.browser = crate::remote::Browser::start(move |server, addr| {
            let _ = tx.unbounded_send(Msg::Lan { server, addr });
        })
        .map_err(|err| log!("[computers] can't look for computers on the local network: {err}"))
        .ok();
        global.watch_failed |= global.browser.is_none();
    }
    if !any {
        global.watch_failed = false;
        // Stopped off the main thread: the browser joins its thread.
        let network = global.network.take();
        let browser = global.browser.take();
        if network.is_some() || browser.is_some() {
            cx.background_spawn(async move {
                drop(network);
                drop(browser);
            })
            .detach();
        }
    }
    // Before `sync_servers`, which pumps: nothing on its way under an
    // earlier pairing goes on the new link.
    stop_repaired(cx);
    if cx.global_mut::<Global_>().model.take_changed() {
        crate::plugins::settings_changed(cx);
        sync_servers(cx);
    }
    // A new link has none of the old one's subscriptions.
    for server in cx.global_mut::<Global_>().model.take_relinked() {
        let mirror = &mut cx.global_mut::<Remotes>().mirror;
        mirror.relinked(&server);
        let live = mirror.live(&server);
        panels::relinked(&server, cx);
        let model = &cx.global::<Global_>().model;
        // A pairing that became the paired link got its lists while they
        // weren't taken: have them again.
        model.run_on(&server, Box::new(panels::Session::report_all));
        for thread in live {
            model.run_on(&server, Box::new(move |s| s.open_thread(thread)));
        }
    }
}

/// Stop what was on its way under an earlier pairing of each computer whose
/// pairing completed since last asked (#420). It has to run before anything
/// pumps sends: `settle` runs it right after a pairing completes, and
/// [`actions::pump`] first of all, so nothing reaches the new link before.
pub(super) fn stop_repaired(cx: &mut App) {
    if !cx.has_global::<Global_>() {
        return;
    }
    for server in cx.global_mut::<Global_>().model.take_repaired() {
        let model = &cx.global::<Global_>().model;
        let name = model.name(&server).unwrap_or("The computer").to_owned();
        actions::repaired(&server, &name, cx);
        terminals::repaired(&server, cx);
    }
}

/// The paired computers, as the mirror keeps them: a pairing under way
/// isn't one (pairing a paired one again lists it twice; the paired one
/// counts).
fn sync_servers(cx: &mut App) {
    let model = &cx.global::<Global_>().model;
    let servers: Vec<mirror::ServerInfo> = model
        .list()
        .into_iter()
        .filter(|c| !c.pairing)
        .map(|c| mirror::ServerInfo {
            state: match c.state {
                State::Connected => ServerState::Connected,
                State::Loading | State::Connecting | State::Comparing { .. } => {
                    ServerState::Connecting
                }
                State::Offline { .. } => ServerState::Offline,
                State::Unpaired { .. } => ServerState::Unpaired,
            },
            device_id: model.device_id(&c.id).map(str::to_owned),
            id: c.id,
            name: c.name,
            initials: c.initials,
        })
        .collect();
    let before: Vec<String> =
        cx.global::<Remotes>().mirror.servers().iter().map(|s| s.info.id.clone()).collect();
    let now: Vec<String> = servers.iter().map(|s| s.id.clone()).collect();
    if cx.global_mut::<Remotes>().mirror.set_servers(servers) {
        for gone in before.iter().filter(|id| !now.contains(id)) {
            actions::forgotten(gone, cx);
            panels::forget(gone, cx);
            term_close::forgotten(gone, cx);
        }
        // Their panels grey out or come back, and panes asking to open a
        // terminal there wait or offer it again.
        for server in &now {
            panels::notify_server(server, cx);
            terminals::access_changed(server, cx);
        }
        // One that came back connected: what waited for it goes.
        actions::pump(cx);
        routing::servers_changed(cx);
        // A pane may show a thread of a server that just came (or went).
        sync_subscriptions(cx);
    }
}

/// Follow open tabs across workspace switches, including on a new pairing.
pub fn sync_subscriptions(cx: &mut App) {
    use crate::plugins::screen;
    if cx.try_global::<Remotes>().is_none() {
        return;
    }
    views_shown(&screen::view_references(cx), &screen::offscreen(cx), cx);
}

fn views_shown(visible: &[String], hidden: &[String], cx: &mut App) {
    let mut counts = std::collections::BTreeMap::<(String, String), u32>::new();
    for reference in visible.iter().chain(hidden) {
        let Some(remote) = reference.strip_prefix("thread:").and_then(ids::remote) else {
            continue;
        };
        *counts.entry((remote.server.to_owned(), remote.id.to_owned())).or_default() += 1;
    }
    let subs = cx.global_mut::<Remotes>().mirror.set_consumers(&counts);
    let Some(global) = cx.try_global::<Global_>() else { return };
    for sub in subs {
        match sub {
            mirror::Sub::Open { server, thread } => {
                global.model.run_on(&server, Box::new(move |s| s.open_thread(thread)))
            }
            mirror::Sub::Close { server, thread } => {
                global.model.run_on(&server, Box::new(move |s| s.close_thread(&thread)))
            }
        };
    }
    // A tab can become visible without opening a subscription. Only visible
    // views need the model list, which is cached per folder.
    for reference in visible {
        if let Some(remote) = reference.strip_prefix("thread:").and_then(ids::remote) {
            actions::shown(remote.server, remote.id, cx);
        }
    }
}

/// Read further back in remote thread `thread`, if a view shows it.
pub fn load_earlier(thread: ids::Remote, cx: &mut App) {
    let live = mirror(cx).and_then(|m| m.transcript(thread)).is_some_and(|held| held.live());
    let Some(global) = cx.try_global::<Global_>() else { return };
    if live {
        let id = thread.id.to_owned();
        global.model.run_on(thread.server, Box::new(move |s| s.load_earlier(&id)));
    }
}

/// The worker: runs jobs in order, each blocking (the Keychain, Settings),
/// and sends back what they did. Waits on its queue, so it costs nothing
/// while idle.
fn start_worker(tx: mpsc::UnboundedSender<Msg>) -> std_mpsc::Sender<Job> {
    let (jobs, queue) = std_mpsc::channel::<Job>();
    let started = std::thread::Builder::new().name("computers".into()).spawn(move || {
        // Before any job: the links its answers make (on the main thread)
        // read the name only once it's known.
        crate::remote::computer_name();
        let secrets = secrets::system();
        let shelf = SettingsShelf;
        while let Ok(job) = queue.recv() {
            if let Some(done) = model::run_job(job, secrets.as_ref(), &shelf, &std::thread::sleep) {
                let _ = tx.unbounded_send(Msg::Done(done));
            }
        }
    });
    if let Err(err) = started {
        log!("[computers] couldn't start the worker: {err}");
    }
    jobs
}

/// Entries kept in Settings.
struct SettingsShelf;

impl model::Shelf for SettingsShelf {
    fn put(&self, saved: &Saved) -> Result<(), String> {
        crate::settings::update(|s| match s.computers.iter_mut().find(|c| c.id == saved.id) {
            Some(kept) => *kept = saved.clone(),
            None => s.computers.push(saved.clone()),
        })
    }

    fn remove(&self, server: &str) -> Result<(), String> {
        if !crate::settings::get(|s| s.computers.iter().any(|c| c.id == server)) {
            return Ok(());
        }
        crate::settings::update(|s| s.computers.retain(|c| c.id != server))
    }
}

/// What makes the links: a [`driver::Driver`] that tells the main thread
/// when it has something.
fn link_maker(cx: &App) -> impl FnMut(LinkId) -> Box<dyn model::Link> + use<> {
    let timers: Arc<dyn driver::Timers> =
        Arc::new(driver::Executor(cx.background_executor().clone()));
    let tx = cx.global::<Global_>().tx.clone();
    let notify: driver::Notify = Arc::new(move |link, drained| {
        let _ = tx.unbounded_send(Msg::Drained(link, Box::new(drained)));
    });
    move |id| {
        Box::new(driver::Driver::new(id, options(), timers.clone(), notify.clone()))
            as Box<dyn model::Link>
    }
}

/// How this app connects: as itself (the name the other computer's
/// Settings shows), for everything, asking for every protocol feature
/// (the "No project" group included: [`hal_remote_proto::Feature::Projectless`]).
pub(crate) fn options() -> hal_remote_client::Options {
    hal_remote_client::Options {
        // Looked up off the main thread at launch (`init`, the worker);
        // only pairing tells the other computer this name.
        device_name: crate::remote::computer_name_if_known()
            .unwrap_or_else(|| "Halicarnassus".to_owned()),
        mode: hal_remote_proto::Mode::Full,
        hosts: hosts(),
        features: hal_remote_proto::Feature::ALL.to_vec(),
    }
}

/// Which addresses pairing links may have: `.ts.net` names and private
/// addresses in release builds; anything (loopback, plain names) in debug
/// builds and with `HAL_DEV_COMPUTERS`, for test instances (two release
/// builds paired over loopback, to measure them).
fn hosts() -> hal_remote_proto::Hosts {
    if cfg!(debug_assertions) || std::env::var_os("HAL_DEV_COMPUTERS").is_some() {
        hal_remote_proto::Hosts::Any
    } else {
        hal_remote_proto::Hosts::Strict
    }
}

// ---- What the host calls and `hal computers` use ------------------------------------------

/// The computers and pairings, for Settings → Remote.
pub fn list(cx: &App) -> Vec<Listed> {
    cx.try_global::<Global_>().map(|g| g.model.list()).unwrap_or_default()
}

/// Whether `action` can be done now; `Ok` has the computer's id. For a
/// host call to answer before the action runs ([`act`], as its effect).
pub fn check(action: &Action, cx: &App) -> Result<String, String> {
    let global = cx.try_global::<Global_>().ok_or("Computers aren't loaded yet.")?;
    global.model.check(action, hosts())
}

/// Do `action`; `Ok` has the computer's id.
pub fn act(action: Action, cx: &mut App) -> Result<String, String> {
    let mut new_link = link_maker(cx);
    let result = cx.global_mut::<Global_>().model.act(action, hosts(), &mut new_link);
    settle(cx);
    result
}
