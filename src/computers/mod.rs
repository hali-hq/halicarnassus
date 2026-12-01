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
//!
//! What this stage keeps of a computer is its connection state and how
//! many projects and threads it shares (Settings → Computers). Nothing it
//! sends is shown elsewhere yet, so nothing of it is exported again to
//! this app's own phones or clients: `src/remote/` serves local threads
//! only. Its notifications, clipboard, link and view effects are dropped
//! (the client has no extension for views).
//!
//! Pairing links and codes stay in memory: never in Settings, the log, or
//! what `hal` prints.

mod driver;
mod model;
mod network;
mod secrets;

use std::sync::{Arc, mpsc as std_mpsc};

use futures::{StreamExt as _, channel::mpsc};
use gpui::{App, AppContext as _, Global};
use serde::{Deserialize, Serialize};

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

/// Load the paired computers and connect to them. Once, at launch.
pub fn init(cx: &mut App) {
    let (tx, mut rx) = mpsc::unbounded();
    // The name pairing gives the other computer runs `scutil` once:
    // here, off the main thread, before any link is made.
    cx.background_spawn(async {
        crate::remote::computer_name();
    })
    .detach();
    let saved = crate::settings::get(|s| s.computers.clone());
    let model = Computers::load(saved);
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
}

fn handle(msg: Msg, cx: &mut App) {
    let mut new_link = link_maker(cx);
    let model = &mut cx.global_mut::<Global_>().model;
    match msg {
        Msg::Drained(link, drained) => model.drained(link, *drained),
        Msg::Done(done) => model.done(done, &mut new_link),
        Msg::Network { lan, tailnet } => model.network_changed(lan, tailnet),
        Msg::Lan { server, addr } => model.lan(&server, addr.as_deref()),
    }
    settle(cx);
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
    if cx.global_mut::<Global_>().model.take_changed() {
        crate::plugins::settings_changed(cx);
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
/// Settings shows), for everything, asking for every protocol feature.
fn options() -> hal_remote_client::Options {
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
/// builds, for test instances.
fn hosts() -> hal_remote_proto::Hosts {
    if cfg!(debug_assertions) {
        hal_remote_proto::Hosts::Any
    } else {
        hal_remote_proto::Hosts::Strict
    }
}

// ---- What the host calls and `hal computers` use ------------------------------------------

/// The computers and pairings, for Settings → Computers.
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
