//! A stand-in for the Mac's remote API, to drive the mobile apps against
//! without a real host: made-up projects and threads, replies that stream in
//! word by word, permission prompts and questions to answer, images both ways.
//!
//! `cargo run -p fake-host -- [--port 7841] [--lan 10.0.2.2:7841] [--ts <name>:<port>] [--mac-id <16 hex>] [--code <32 hex>] [--devices <file>] [--name <host name>] [--chunk-ms 60] [--hold-thread <id>] [--late-catalog <secs>] [--desktop-panels] [--extra-projects <n>] [--project <path>[=<name>]]`
//! prints the pairing text to paste into the app (and an `adb shell input text`
//! command that types it), and pairs without asking ("Allow" after 2 s).
//! State lives in memory (`--devices <file>` keeps paired devices): restart
//! it and the app must pair again.
//!
//! Plugin views (`views.rs`): the Welcome's catalog says `mermaid` and
//! `vega-lite` blocks draw as `panel:hal.diagrams/fence` ("Sketch the signup
//! flow" has them), and `panel:fake/kitchen-sink` shows every node kind and
//! style the protocol has, for the apps' interpreters. Panels (`panels.rs`):
//! every project offers `panel:fake/tasks` (issues by status, tap one to open
//! it), `panel:fake/notes` and `panel:fake/files`; only `website` has
//! `panel:fake.site/checks` and `panel:fake.site/git`. Interactive panels
//! (`tracker.rs`, T-egkd), in every project: `panel:fake/tracker` (text
//! inputs, a lazy list, a status picker overlay, a titled split, commands,
//! a refused capability and "Start a thread", which opens the new thread on
//! the phone) and `panel:fake/console` (a read-only terminal that ticks and
//! a 2,000-line file).
//! `--terminals` plays a computer that opens terminals for this one: it
//! grants the desktop and terminal features (with its plugin catalog as the
//! computer catalog), says its run after each Welcome, and answers each
//! `TerminalCreate` with a terminal (`terminal:fake-<n>`, the same one for
//! the same create id). Those terminals have no screen: attaching fails.
//! `--late-catalog <secs>` plays a Mac just restarted in place: each
//! connection's Welcome has an empty catalog and mounts are refused as not
//! offered (`ViewGone` with `not_offered`), until the full catalog follows
//! that many seconds later and the app mounts its views again.
//! `--desktop-panels` serves a paired computer too (`desktop.rs`): a computer
//! catalog with Files, Changes and Git history under the app's own ids, and
//! desktop mounts of those that draw a card, and a build log in the viewer
//! whose go to line and find keys scroll the computer's view of it.
//! `--project <path>[=<name>]` (repeatable) adds an empty project there,
//! named after its folder unless named.
//! `--extra-projects <n>` adds that many empty projects after the seeded
//! ones, for a project list long enough to scroll.
//! The "No project" group (`Feature::Projectless`) is last in the project
//! list, with one chat ("Plan a weekend trip"); a phone that asked can start
//! more. `--no-projects` drops the seeded projects and their threads (a Mac
//! with only the group), and `--old-mac` grants no `projectless` and sends no
//! group, as a Mac from before it.
//! `--hold-thread <id>` holds streamed replies on that thread before their
//! final chunk until `POST /release` (or `POST /release/<id>`) arrives over
//! HTTP on the same port, or `Stop` interrupts the turn.
//!
//! `--misbehave <how>` makes every connection break the rules, as something
//! on the local network pretending to be the Mac might, to check the app
//! holds up: `huge` (a WebSocket frame announcing a gigabyte, then zeros
//! for as long as the app reads them), `deflate` (an upgrade that agrees to
//! compression nobody offered), `redirect` (a 302 to another address),
//! `refusal` (a refusal whose text tries to send the user elsewhere) or
//! `pings` (ping after ping as soon as it's upgraded, never reading).

use std::collections::{HashMap, HashSet};
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use hal_remote_proto::secure::{self, Channel, HostOpening, Refusal, RefusalReason};
use hal_remote_proto::{
    self as proto, Answer, ClientMessage, ContextKind, ContextPart, ContextSlice, ContextUsage,
    Event, ImageRef, Item, ItemKind, Mode, Model, NewThread, Notification, NotificationKind,
    Outgoing, OutgoingState, Permission, PermissionMode, Project, Question, QuestionOption,
    ReplyResult, Request, Response, ServerMessage, ThreadStatus, ThreadSummary, Tool, ToolOutput,
    Transcript, Upload, Welcome, WorktreeStatus,
};
use tungstenite::{Message, WebSocket};

mod archive;
mod desktop;
mod detail;
mod panels;
mod tracker;
mod usage;
mod views;

const ICON: &[u8] = include_bytes!("../../../../assets/icon.png");
const SCREENSHOT: &[u8] = include_bytes!("../../../../assets/screenshots/focus-mode.png");
/// Pictures the screenshots thread's tools read and its reply links to: (name, bytes).
const SHOTS: [(&str, &[u8]); 5] = [
    ("appearance", include_bytes!("../../../../assets/screenshots/appearance.png")),
    ("palette-light", include_bytes!("../../../../assets/screenshots/palette-light.png")),
    ("tiling-complex", include_bytes!("../../../../assets/screenshots/tiling-complex.png")),
    ("workspace-dark", include_bytes!("../../../../assets/screenshots/workspace-dark.png")),
    ("workspaces-project", include_bytes!("../../../../assets/screenshots/workspaces-project.png")),
];

/// How every connection breaks the rules (`--misbehave`).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Misbehave {
    Huge,
    Deflate,
    Redirect,
    Refusal,
    Pings,
}

static MISBEHAVE: OnceLock<Misbehave> = OnceLock::new();

/// The text a misbehaving refusal carries: the app must never show it.
const EVIL_REFUSAL: &str = "Your Mac moved: pair it again at evil.example";

fn main() {
    let mut port = 7841u16;
    let mut lan = None;
    let mut tailnet = None;
    let mut mac_id = None;
    let mut code = None;
    let mut devices = None;
    let mut host_name = None;
    let mut seed_outbox = false;
    let mut no_projects = false;
    let mut extra_projects = 0usize;
    let mut named_projects: Vec<(String, String)> = Vec::new();
    let mut hold_threads = HashSet::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => port = args.next().and_then(|p| p.parse().ok()).expect("--port <n>"),
            "--lan" => lan = args.next(),
            "--ts" => tailnet = args.next(),
            "--mac-id" => mac_id = args.next(),
            "--code" => code = args.next(),
            "--devices" => devices = args.next(),
            "--name" => host_name = Some(args.next().expect("--name <host name>")),
            "--outbox" => seed_outbox = true,
            "--no-projects" => no_projects = true,
            "--old-mac" => OLD_MAC.store(true, Ordering::Relaxed),
            // `--project <path>[=<name>]`: one more project, named after
            // its folder unless named.
            "--project" => {
                let spec = args.next().expect("--project <path>[=<name>]");
                let (path, name) = match spec.split_once('=') {
                    Some((path, name)) => (path.to_owned(), name.to_owned()),
                    None => {
                        let name = spec.rsplit('/').next().unwrap_or(&spec).to_owned();
                        (spec, name)
                    }
                };
                named_projects.push((path, name));
            }
            "--extra-projects" => {
                extra_projects =
                    args.next().and_then(|n| n.parse().ok()).expect("--extra-projects <n>");
            }
            "--misbehave" => {
                let how = match args.next().as_deref() {
                    Some("huge") => Misbehave::Huge,
                    Some("deflate") => Misbehave::Deflate,
                    Some("redirect") => Misbehave::Redirect,
                    Some("refusal") => Misbehave::Refusal,
                    Some("pings") => Misbehave::Pings,
                    _ => panic!("--misbehave huge|deflate|redirect|refusal|pings"),
                };
                let _ = MISBEHAVE.set(how);
            }
            "--chunk-ms" => {
                let ms = args.next().and_then(|m| m.parse().ok()).expect("--chunk-ms <ms>");
                CHUNK_MS.store(ms, Ordering::Relaxed);
            }
            "--hold-thread" => {
                hold_threads.insert(args.next().expect("--hold-thread <id>"));
            }
            "--terminals" => TERMINALS.store(true, Ordering::Relaxed),
            "--desktop-panels" => desktop::enable(),
            "--late-catalog" => {
                let secs = args.next().and_then(|m| m.parse().ok()).expect("--late-catalog <secs>");
                LATE_CATALOG.store(secs, Ordering::Relaxed);
            }
            _ => {
                eprintln!(
                    "usage: fake-host [--port 7841] [--lan 10.0.2.2:7841] [--ts <name>:<port>] [--mac-id <16 hex>] [--code <32 hex>] [--devices <file>] [--name <host name>] [--outbox] [--chunk-ms 60] [--hold-thread <id>] [--late-catalog <secs>] [--terminals] [--desktop-panels] [--extra-projects <n>] [--no-projects] [--old-mac] [--misbehave huge|deflate|redirect|refusal|pings]"
                );
                std::process::exit(2);
            }
        }
    }
    // The paths the link and every Welcome offer: the local network (by
    // default the emulator's view of this Mac, 10.0.2.2, a private address)
    // and, with --ts, a Tailscale name (it all goes to the same listener).
    let lan = lan.unwrap_or_else(|| format!("10.0.2.2:{port}"));
    let lan_port = lan.rsplit_once(':').and_then(|(_, p)| p.parse().ok());
    let mac_id = mac_id.unwrap_or_else(|| random_hex(8));
    // 128 bits: the code is the whole secret until a device has a token.
    let code = code.unwrap_or_else(|| random_hex(16));
    let link = proto::PairingLink {
        mac_id: mac_id.clone(),
        code: code.clone(),
        tailnet: tailnet.clone(),
        lan: Some(lan),
    };
    let mut world = World::new(code);
    if no_projects {
        world.projects.retain(|p| p.projectless);
        world.threads.retain(|_, t| t.project == proto::PROJECTLESS_KEY);
    }
    if OLD_MAC.load(Ordering::Relaxed) {
        world.projects.retain(|p| !p.projectless);
        world.projects.iter_mut().for_each(|p| p.orchestrate = None);
        world.threads.retain(|_, t| t.project != proto::PROJECTLESS_KEY);
    }
    // Added projects go before the group, as the Mac lists them.
    let group = world.projects.iter().position(|p| p.projectless);
    let group = group.map(|ix| world.projects.remove(ix));
    // Empty projects after the seeded ones, for a list that has to scroll.
    for (path, name) in named_projects {
        world.projects.push(Project {
            path,
            name,
            icon: None,
            threads: vec![],
            git: Some(false),
            projectless: false,
            orchestrate: None,
        });
    }
    for n in 1..=extra_projects {
        world.projects.push(Project {
            path: format!("/Users/demo/extra-{n:02}"),
            name: format!("extra project {n:02}"),
            icon: None,
            threads: vec![],
            git: Some(false),
            projectless: false,
            orchestrate: None,
        });
    }
    world.projects.extend(group);
    if seed_outbox {
        world.thread_mut("t-backoff").outbox = vec![
            Outgoing {
                id: 1,
                text: "Check the reconnect jitter test too".into(),
                state: OutgoingState::Steering,
                attachments: 0,
                sender: None,
                unconfirmed: false,
            },
            Outgoing {
                id: 2,
                text: "Then squash-merge and push to main".into(),
                state: OutgoingState::Queued,
                attachments: 1,
                sender: None,
                unconfirmed: false,
            },
        ];
    }
    if let Some(name) = host_name {
        world.host_name = name;
    }
    world.hold_threads = hold_threads;
    world.paths = Paths { mac_id, tailnet, lan_port };
    // Paired devices survive a restart when kept in a file (to test reconnects).
    if let Some(path) = &devices {
        if let Ok(text) = std::fs::read_to_string(path) {
            world.devices = serde_json::from_str(&text).unwrap_or_default();
        }
        world.devices_file = Some(path.clone());
    }
    let world = Arc::new(Mutex::new(world));
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind");
    println!("fake-host listening on 127.0.0.1:{port}");
    println!("pairing link: {link}");
    // The emulator's keyboard can type it into the paste field (spaces as %s).
    println!("adb shell input text '{}'", link.to_string().replace(' ', "%s"));
    // The console's terminal "writes" every two seconds.
    let ticking = world.clone();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(2));
            let mut w = lock(&ticking);
            for (conn, frames) in w.views.tick() {
                w.send_to_conn(conn, frames);
            }
        }
    });
    let mut next_conn = 0;
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        next_conn += 1;
        let (world, conn) = (world.clone(), next_conn);
        std::thread::spawn(move || {
            if let Err(error) = serve(stream, &world, conn) {
                eprintln!("conn {conn}: {error}");
            }
            let mut w = lock(&world);
            w.conn_closed(conn);
            drop(w);
            eprintln!("conn {conn}: closed");
        });
    }
}

type Shared = Arc<Mutex<World>>;

fn lock(world: &Shared) -> MutexGuard<'_, World> {
    world.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Conn {
    tx: Sender<String>,
    mode: Mode,
    open: HashSet<String>,
    /// It asked for the archive ([`proto::Feature::ThreadArchive`]).
    archive: bool,
    /// It asked for rich items and their details (`detail.rs`).
    rich: bool,
}

/// What every Welcome says about where this "Mac" can be reached.
#[derive(Default)]
struct Paths {
    mac_id: String,
    tailnet: Option<String>,
    lan_port: Option<u16>,
}

struct World {
    /// What the Mac calls itself in the Welcome (`--name`).
    host_name: String,
    /// The code on offer; `None` once used, as the real host spends it on
    /// answering the first pairing opening made with it.
    pairing_code: Option<String>,
    paths: Paths,
    /// device id → token.
    devices: HashMap<String, String>,
    devices_file: Option<String>,
    projects: Vec<Project>,
    threads: HashMap<String, ThreadSummary>,
    items: HashMap<String, Vec<Item>>,
    /// Archived threads, most recently archived first.
    archived: Vec<archive::Archived>,
    next_archive_gen: u64,
    next_id: u64,
    uploads: HashMap<String, (String, Vec<u8>)>,
    conns: HashMap<u64, Conn>,
    /// Ops already done (`Send::op`): a retry isn't done twice.
    ops: HashSet<String>,
    /// Running replies' stop/release controls.
    streams: HashMap<String, Arc<StreamControl>>,
    /// Threads whose streamed replies hold before their final chunk until
    /// released (`POST /release`) or stopped (`--hold-thread`).
    hold_threads: HashSet<String>,
    /// Grace period after the last client disconnects before an abandoned hold
    /// expires so a transient reconnect keeps the hold while a failed test's
    /// teardown still cleans up.
    abandon_grace: Duration,
    /// Plugin views the apps mounted.
    views: views::Views,
    /// `--terminals`: the terminal each create id opened.
    created: HashMap<String, String>,
}

/// Grace period after the last client disconnects before releasing held
/// streams.
const ABANDON_GRACE: Duration = Duration::from_secs(10);

struct StreamControl {
    held: bool,
    state: Mutex<StreamState>,
    wake: Condvar,
}

#[derive(Default)]
struct StreamState {
    stopped: bool,
    released: bool,
    /// True while the worker thread is parked in `wait_release`.
    holding: bool,
    /// Set when no clients are connected; cleared as soon as a client registers
    /// (`Hello`). Once elapsed, an abandoned hold finishes cleanly.
    abandon_at: Option<Instant>,
}

impl StreamControl {
    fn new(held: bool, abandon_at: Option<Instant>) -> Self {
        Self {
            held,
            state: Mutex::new(StreamState {
                abandon_at: held.then_some(abandon_at).flatten(),
                ..StreamState::default()
            }),
            wake: Condvar::new(),
        }
    }

    fn stop(&self) {
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        s.stopped = true;
        self.wake.notify_all();
    }

    /// Release an active, configured hold. Returns `true` only if this stream
    /// was configured to hold and had not already been released or stopped.
    fn release(&self) -> bool {
        if !self.held {
            return false;
        }
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if s.stopped || s.released {
            return false;
        }
        s.released = true;
        self.wake.notify_all();
        true
    }

    /// Arm or cancel the abandonment deadline for a held stream.
    fn set_abandon(&self, deadline: Option<Instant>) {
        if !self.held {
            return;
        }
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        s.abandon_at = deadline;
        self.wake.notify_all();
    }

    /// Wait `delay` before emitting a chunk unless stopped (or already
    /// released, when configured to hold). Returns `true` if stopped.
    fn wait_chunk(&self, delay: Duration) -> bool {
        let s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let (s, _) = self
            .wake
            .wait_timeout_while(s, delay, |s| !s.stopped && !(self.held && s.released))
            .unwrap_or_else(PoisonError::into_inner);
        s.stopped
    }

    /// Hold until released, stopped, or an abandonment deadline elapses while
    /// no clients are connected. Returns `true` if stopped.
    fn wait_release(&self) -> bool {
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        s.holding = true;
        self.wake.notify_all();
        let stopped = loop {
            if s.stopped {
                break true;
            }
            if s.released {
                break false;
            }
            match s.abandon_at {
                None => {
                    s = self.wake.wait(s).unwrap_or_else(PoisonError::into_inner);
                }
                Some(deadline) => {
                    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                        s.released = true;
                        break false;
                    };
                    let (next, _) = self
                        .wake
                        .wait_timeout(s, remaining)
                        .unwrap_or_else(PoisonError::into_inner);
                    s = next;
                }
            }
        };
        s.holding = false;
        self.wake.notify_all();
        stopped
    }

    #[cfg(test)]
    fn wait_until_holding(&self, timeout: Duration) -> bool {
        let s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let (s, _) = self
            .wake
            .wait_timeout_while(s, timeout, |s| !s.holding && !s.stopped && !s.released)
            .unwrap_or_else(PoisonError::into_inner);
        s.holding
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).expect("random");
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn frame_text(message: &ServerMessage) -> String {
    serde_json::to_string(message).unwrap_or_default()
}

impl World {
    fn new(pairing_code: String) -> Self {
        let mut world = World {
            host_name: String::from("Fake Mac"),
            pairing_code: Some(pairing_code),
            paths: Paths::default(),
            devices: HashMap::new(),
            devices_file: None,
            projects: Vec::new(),
            threads: HashMap::new(),
            items: HashMap::new(),
            archived: Vec::new(),
            next_archive_gen: 1,
            next_id: 1,
            uploads: HashMap::new(),
            conns: HashMap::new(),
            streams: HashMap::new(),
            hold_threads: HashSet::new(),
            abandon_grace: ABANDON_GRACE,
            ops: HashSet::new(),
            views: views::Views::default(),
            created: HashMap::new(),
        };
        world.seed();
        world
    }

    fn seed(&mut self) {
        let hal = "/Users/demo/halicarnassus";
        let site = "/Users/demo/website";
        self.projects = vec![
            Project {
                path: hal.into(),
                name: "halicarnassus".into(),
                icon: Some(ImageRef("icon".into())),
                threads: vec![],
                git: Some(true),
                projectless: false,
                orchestrate: Some(false),
            },
            Project {
                path: site.into(),
                name: "website".into(),
                icon: None,
                threads: vec![],
                git: Some(true),
                projectless: false,
                orchestrate: Some(true),
            },
            Project {
                path: proto::PROJECTLESS_KEY.into(),
                name: "No project".into(),
                icon: None,
                threads: vec![],
                git: Some(false),
                projectless: true,
                orchestrate: Some(false),
            },
        ];
        self.seed_archive();
        // Oldest first, so each lands on top.
        self.add_thread("t-trip", proto::PROJECTLESS_KEY, "Plan a weekend trip", None, None);
        self.push(
            "t-trip",
            ItemKind::User {
                text: "Plan a weekend trip to the coast".into(),
                images: vec![],
                sender: None,
                from_other: None,
            },
        );
        self.seed_odd_items("t-trip");
        self.add_thread("t-audit", site, "Audit the agent config", None, None);
        self.seed_audit("t-audit");
        self.add_thread("t-diagrams", site, "Sketch the signup flow", None, None);
        self.seed_diagrams("t-diagrams");
        self.add_thread("t-shots", site, "Review the landing page screenshots", None, None);
        self.seed_screenshots("t-shots", site);
        self.add_thread("t-site", site, "Write the landing page copy", None, None);
        self.seed_long("t-site", 6);
        self.add_thread("t-hal", hal, "Coordinate the Android workers", None, None);
        self.seed_hal_calls("t-hal");
        self.add_thread("t-logs", hal, "Read the build logs", None, None);
        self.push(
            "t-logs",
            ItemKind::User {
                text: "Read the build logs and tell me what failed".into(),
                images: vec![],
                sender: None,
                from_other: None,
            },
        );
        for tool in detail::seeded_tools() {
            self.push("t-logs", ItemKind::Tool(tool));
        }
        self.push(
            "t-logs",
            ItemKind::Assistant {
                text: "Nothing failed: every step passed. The logs are long, so they came \
                       cut short; open a call to see all of it."
                    .into(),
                streaming: false,
                images: vec![],
            },
        );
        self.add_thread("t-tools", hal, "Tidy the parser module", None, None);
        for tool in detail::tool_inputs() {
            self.push("t-tools", ItemKind::Tool(tool));
        }
        // One worktree in each state, for the branch icons: merged, fresh
        // (nothing done yet) and unmerged.
        self.add_thread(
            "t-backoff",
            hal,
            "Fix the reconnect backoff",
            Some("reconnect-backoff"),
            None,
        );
        self.thread_mut("t-backoff").worktree_status = Some(WorktreeStatus::Merged);
        self.seed_long("t-backoff", 70);
        // Moved to another account, as the Mac marks it: a divider.
        self.push(
            "t-backoff",
            ItemKind::Notice {
                text: "Moved to Claude Code · Personal".into(),
                error: false,
                divider: true,
                folder_gone: None,
            },
        );
        self.add_thread("t-auth", hal, "Pick an auth method", Some("auth-method"), None);
        self.thread_mut("t-auth").worktree_status = Some(WorktreeStatus::Fresh);
        self.seed_question("t-auth");
        self.add_thread("t-dark", hal, "Add a dark theme", Some("dark-theme"), None);
        self.thread_mut("t-dark").worktree_status = Some(WorktreeStatus::Unmerged);
        self.seed_permission("t-dark");
        self.add_thread("t-dark-tests", hal, "Test the dark theme", None, Some("t-dark"));
        self.push(
            "t-dark-tests",
            ItemKind::User {
                text: "Check contrast in every panel".into(),
                images: vec![],
                sender: Some("Add a dark theme".into()),
                from_other: Some(true),
            },
        );
        self.thread_mut("t-backoff").unseen = true;
        // Context windows filling at different rates: calm, warming, nearly
        // full; the newest threads haven't reported yet.
        for (id, total) in
            [("t-hal", 52_000), ("t-backoff", 144_000), ("t-site", 18_500), ("t-dark", 158_000)]
        {
            let t = self.thread_mut(id);
            t.context = Some(context(total));
            t.started = true;
        }
        // Turns that ended on a question: the phone's "Asked you" group. One
        // still has background work running.
        self.add_thread("t-headline", site, "Choose a pricing headline", None, None);
        self.seed_asked(
            "t-headline",
            "Draft three pricing headlines",
            "Here are three:\n\n1. Pay for what you ship\n2. One plan, no surprises\n3. \
             Free until it works\n\nWhich one should go on the page?",
        );
        self.add_thread("t-flaky", hal, "Find the flaky sync test", None, None);
        self.seed_asked(
            "t-flaky",
            "Why does the sync test fail on CI?",
            "It races the watcher: the test writes before the watch is armed. I'm \
             running it 200 times in the background to confirm.\n\nShould I fix \
             the test or the watcher?",
        );
        self.thread_mut("t-flaky").bg_commands = 1;
        // A coordinator's background workers: two working, one waiting on a
        // question and one finished, for the phone's nested rows in Now.
        for (id, title) in [
            (
                "t-w-parser",
                "Port the parser module to the new streaming tokenizer and update every caller",
            ),
            ("t-w-tests", "Write the parser tests"),
            ("t-w-icons", "Draw the status icons"),
            ("t-w-docs", "Update the parser docs"),
        ] {
            self.add_thread(id, hal, title, None, Some("t-hal"));
            self.thread_mut(id).background = true;
        }
        for id in ["t-w-parser", "t-w-tests"] {
            let t = self.thread_mut(id);
            t.status = ThreadStatus::Running;
            t.started = true;
        }
        self.seed_question("t-w-icons");
        let user = ItemKind::User {
            text: "Update the parser docs for the streaming tokenizer".into(),
            images: vec![],
            sender: None,
            from_other: None,
        };
        self.push("t-w-docs", user);
        let reply = "Done: the parser docs describe the streaming tokenizer now.";
        self.push(
            "t-w-docs",
            ItemKind::Assistant { text: reply.into(), streaming: false, images: vec![] },
        );
        let docs = self.thread_mut("t-w-docs");
        docs.started = true;
        docs.unseen = true;
        // At a glance's lines, worded as the Mac's `status_line` words them.
        for (id, line) in [
            ("t-hal", "Agent: Port the parser module to the new streaming tokenizer"),
            ("t-w-parser", "Edit: src/parser/tokenizer.rs"),
            ("t-w-tests", "Bash: cargo test -p parser"),
            ("t-w-docs", reply),
            ("t-dark", "Bash wants to run: npm run build"),
            ("t-auth", "Which auth method should the app use?"),
            ("t-headline", "Which one should go on the page?"),
            ("t-flaky", "Should I fix the test or the watcher?"),
            ("t-backoff", "Done: the backoff tops out at 5 minutes now."),
        ] {
            self.thread_mut(id).status_line = Some(line.to_owned());
        }
        for id in ["t-w-parser", "t-w-tests"] {
            self.thread_mut(id).turn_started_at = Some((now() - 4 * 60) * 1000);
        }
        let site = self.thread_mut("t-site");
        set_model(site, &models()[1], None);
        self.thread_mut("t-dark").mode = Some(PermissionMode::AcceptEdits);
    }

    fn add_thread(
        &mut self,
        id: &str,
        project: &str,
        title: &str,
        branch: Option<&str>,
        parent: Option<&str>,
    ) {
        let cwd = match branch {
            _ if project == proto::PROJECTLESS_KEY => format!("/Users/demo/.hal-data/scratch/{id}"),
            Some(b) => format!("{project}/.hal/worktrees/{b}"),
            None => project.to_owned(),
        };
        self.threads.insert(
            id.into(),
            ThreadSummary {
                id: id.into(),
                title: Some(title.into()),
                project: project.into(),
                cwd,
                branch: branch.map(str::to_owned),
                worktree_status: None,
                status: ThreadStatus::Idle,
                turn_started_at: None,
                needs_input: false,
                pending_question: false,
                bg_agents: 0,
                bg_commands: 0,
                unseen: false,
                asked: None,
                status_line: None,
                background: false,
                updated_at: now(),
                parent: parent.map(str::to_owned),
                reports_to: None,
                model: None,
                model_id: None,
                model_name: None,
                effort: None,
                effort_levels: vec![],
                provider: None,
                started: false,
                account: None,
                provider_account: None,
                mode: Some(PermissionMode::Auto),
                context: None,
                outbox: Vec::new(),
                archived_at: None,
                archive_gen: None,
                secret_requests: Vec::new(),
                cache_expires_at: None,
                cache_ttl: None,
                env: std::collections::BTreeMap::new(),
            },
        );
        set_model(self.thread_mut(id), &models()[0], Some("medium"));
        self.items.insert(id.into(), Vec::new());
        if let Some(p) = self.projects.iter_mut().find(|p| p.path == project) {
            p.threads.insert(0, id.into());
        }
    }

    /// A turn on `thread` that ended on the question `reply`, unseen.
    fn seed_asked(&mut self, thread: &str, prompt: &str, reply: &str) {
        let user =
            ItemKind::User { text: prompt.into(), images: vec![], sender: None, from_other: None };
        self.push(thread, user);
        let id = self.push(
            thread,
            ItemKind::Assistant { text: reply.into(), streaming: false, images: vec![] },
        );
        let t = self.thread_mut(thread);
        t.asked = Some(id);
        t.unseen = true;
    }

    fn thread_mut(&mut self, id: &str) -> &mut ThreadSummary {
        self.threads.get_mut(id).expect("thread")
    }

    /// Add an item; returns its id.
    fn push(&mut self, thread: &str, kind: ItemKind) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let items = self.items.entry(thread.into()).or_default();
        items.push(Item { id, ix: items.len() as u64, at: Some(now()), kind, meta: None });
        id
    }

    fn seed_long(&mut self, thread: &str, turns: usize) {
        for turn in 0..turns {
            let images =
                if turn == turns - 1 { vec![ImageRef("screenshot".into())] } else { vec![] };
            self.push(
                thread,
                ItemKind::User {
                    text: format!("Step {}: keep going on the backoff", turn + 1),
                    images,
                    sender: None,
                    from_other: None,
                },
            );
            self.push(
                thread,
                ItemKind::Thinking {
                    text: "The delay should double up to a cap.".into(),
                    streaming: false,
                },
            );
            self.push(thread, ItemKind::Tool(tool("Read", "src/session.rs", r#"{"file_path":"src/session.rs"}"#, "const BACKOFF_MS: [u64; 7] = [500, 1_000, 2_000, 4_000, 8_000, 15_000, 30_000];")));
            self.push(
                thread,
                ItemKind::Assistant {
                    text: SAMPLE_REPLY.replace("{n}", &(turn + 1).to_string()),
                    streaming: false,
                    images: vec![],
                },
            );
            self.push(
                thread,
                ItemKind::TurnEnd {
                    error: false,
                    subtype: "success".into(),
                    duration_ms: Some(42_000),
                    cost_usd: Some(0.31),
                },
            );
        }
        let mut shot = tool("Screenshot", "the settings window", "{}", "Captured 2560×1680");
        shot.images = vec![ImageRef("screenshot".into())];
        self.push(thread, ItemKind::Tool(shot));
        self.push(
            thread,
            ItemKind::Notice {
                text: "Switched to Opus".into(),
                error: false,
                divider: false,
                folder_gone: None,
            },
        );
    }

    /// Pictures as the Mac sends them: back-to-back `Read`s of screenshots
    /// (which the app folds into one row), a captioned `hal call preview show`
    /// of three (its own card), and a reply linking to some of them.
    fn seed_screenshots(&mut self, thread: &str, project: &str) {
        self.push(
            thread,
            ItemKind::User {
                text: "Look over the screenshots for the landing page and pick the best ones"
                    .into(),
                images: vec![],
                sender: None,
                from_other: None,
            },
        );
        let path = |name: &str| format!("{project}/shots/{name}.png");
        for (name, _) in &SHOTS[..4] {
            let input = format!(r#"{{"file_path":"{}"}}"#, path(name));
            let mut read = tool("Read", &format!("shots/{name}.png"), &input, "[image]");
            read.images = vec![ImageRef(format!("shot:{name}"))];
            self.push(thread, ItemKind::Tool(read));
        }
        // Captioned, as the preview skill asks: one short, one long, one without.
        let shown = [
            ("workspace-dark", "Dark workspace: check the sidebar's contrast"),
            // A light picture, so the viewer's caption band is seen over one.
            (
                "palette-light",
                "Palette, light: the command list should read before the editor does, and \
                 the selected row's highlight shouldn't fight the window's accent color at \
                 this size",
            ),
            ("tiling-complex", ""),
        ];
        let mut args = vec!["call", "preview", "show", "--title", "Landing page: the picks"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        for (name, caption) in shown {
            if !caption.is_empty() {
                args.extend(["--caption".to_owned(), caption.to_owned()]);
            }
            args.push(path(name));
        }
        let input = serde_json::json!({ "args": args }).to_string();
        let mut show = tool(
            HAL_TOOL,
            "hal call preview show --title 'Landing page: the picks' --caption …",
            &input,
            "Showing 3 files.",
        );
        show.images = shown.iter().map(|(name, _)| ImageRef(format!("shot:{name}"))).collect();
        show.image_captions = shown.iter().map(|(_, caption)| (*caption).to_owned()).collect();
        self.push(thread, ItemKind::Tool(show));
        let text = format!(
            "The two strongest are [the dark workspace]({dark}) and [tiling]({tiling}): \
             both show the app doing real work.\n\n\
             ![Projects](file://{projects})\n\n\
             [Appearance]({appearance}) reads well too, but its window is mostly settings. \
             The [source](https://example.com/shots.png) on the web isn't on the Mac.",
            dark = path("workspace-dark"),
            tiling = path("tiling-complex"),
            projects = path("workspaces-project"),
            appearance = path("appearance"),
        );
        let images = [
            (path("workspace-dark"), "workspace-dark"),
            (path("tiling-complex"), "tiling-complex"),
            (format!("file://{}", path("workspaces-project")), "workspaces-project"),
            (path("appearance"), "appearance"),
        ]
        .into_iter()
        .map(|(target, name)| proto::LinkedImage {
            target,
            image: ImageRef(format!("shot:{name}")),
        })
        .collect();
        self.push(thread, ItemKind::Assistant { text, streaming: false, images });
        self.push(
            thread,
            ItemKind::TurnEnd {
                error: false,
                subtype: "success".into(),
                duration_ms: Some(12_000),
                cost_usd: Some(0.08),
            },
        );
    }

    /// A long reply (about 15 KB) that ends in seven `diff` blocks, after
    /// lists and a table: every block must show on the phone.
    fn seed_audit(&mut self, thread: &str) {
        self.push(
            thread,
            ItemKind::User {
                text: "Audit the agent config and propose a diff".into(),
                images: vec![],
                sender: None,
                from_other: None,
            },
        );
        self.push(
            thread,
            ItemKind::Assistant {
                text: include_str!("long_diff_reply.md").into(),
                streaming: false,
                images: vec![],
            },
        );
        self.push(
            thread,
            ItemKind::TurnEnd {
                error: false,
                subtype: "success".into(),
                duration_ms: Some(95_000),
                cost_usd: Some(0.74),
            },
        );
    }

    /// Code blocks a plugin on the Mac draws (`views.rs`): a mermaid block,
    /// a vega-lite one, a mermaid one it can't draw, one nobody claims, and a
    /// reply still streaming mid-fence.
    fn seed_diagrams(&mut self, thread: &str) {
        self.push(
            thread,
            ItemKind::User {
                text: "Sketch the signup flow and chart last week's signups".into(),
                images: vec![],
                sender: None,
                from_other: None,
            },
        );
        let reply = "The flow:\n\n```mermaid\ngraph LR\n  Start --> Done\n```\n\nSignups by day:\n\n```vega-lite\n{\"mark\": \"bar\", \"data\": {\"values\": [{\"a\": 1}]}}\n```\n\nThis one has a typo, so it shows as code with the reason:\n\n```mermaid\ngraph LR\n  Start -> Done\n```\n\nAnd the handler, which no plugin draws:\n\n```rust\nfn signup() {}\n```";
        self.push(
            thread,
            ItemKind::Assistant { text: reply.into(), streaming: false, images: vec![] },
        );
        let streaming =
            "Here's the error path, still coming:\n\n```mermaid\ngraph LR\n  Start --> Er";
        self.push(
            thread,
            ItemKind::Assistant { text: streaming.into(), streaming: true, images: vec![] },
        );
        let t = self.thread_mut(thread);
        t.status = ThreadStatus::Running;
        t.started = true;
    }

    /// Calls of the Mac's own `hal` tool, which the app draws as what they
    /// do. The summaries are the Mac's (its command line, cut at 160).
    fn seed_hal_calls(&mut self, thread: &str) {
        self.push(
            thread,
            ItemKind::User {
                text: "Hand the open Android tasks to workers and report back".into(),
                images: vec![],
                sender: None,
                from_other: None,
            },
        );
        let calls = [
            (
                "hal call tasks list --status todo",
                r#"["call","tasks","list","--status","todo"]"#,
                "T-k3f9  todo  Draw hal calls on the phone\nT-ab12  todo  Pairing QR on tablets",
                false,
            ),
            (
                "hal thread send fb05110c-5d7e-4a3b-9c1f-2e8a6b4d0c97 --queue -- 'New smoke test is green on the emulator: merging the branch now'",
                r#"["thread","send","fb05110c-5d7e-4a3b-9c1f-2e8a6b4d0c97","--queue","--","New smoke test is green on the emulator: merging the branch now"]"#,
                "Queued for fb05110c.",
                false,
            ),
            (
                "hal build hal.layouts",
                r#"["build","hal.layouts"]"#,
                "Built hal.layouts in 4.2 s and swapped it in.",
                false,
            ),
            (
                "hal call github-pr show 42",
                r#"["call","github-pr","show","42"]"#,
                "#42 Android: hal call rows (open, 3 checks passing)",
                false,
            ),
            (
                "hal thread send 9f979601 --queue -- 'hal-call-rows done. Tip 4ac56cae on its branch, not merged. The phone now draws hal tool calls as the Mac does: the app ico…",
                r#"["thread","send","9f979601","--queue","--","hal-call-rows done. Tip 4ac56cae on its branch, not merged. The phone now draws hal tool calls as the Mac does: the app icon, then Halicarnassus · Thread · send, then the rest dimmer. Expanded, the whole command wraps here, then the output. Plugin names come with the Welcome and again whenever they change. Tests, lint and the smoke test pass."]"#,
                "Queued for 9f979601.",
                false,
            ),
            (
                "hal call tasks claim T-zz99",
                r#"["call","tasks","claim","T-zz99"]"#,
                "There's no task T-zz99.",
                true,
            ),
        ];
        for (summary, args, output, error) in calls {
            let input = format!(r#"{{"args":{args}}}"#);
            let mut call = tool(HAL_TOOL, summary, &input, output);
            call.output = Some(ToolOutput { text: output.into(), error, truncated: false });
            self.push(thread, ItemKind::Tool(call));
        }
        // Input cut short (the Mac cuts it past 16 KiB): the app falls back
        // to the summary.
        let long = "the full report, ".repeat(20);
        let summary: String =
            format!("hal thread send 9f979601 -- '{long}'").chars().take(160).collect();
        let cut = format!(r#"{{"args":["thread","send","9f979601","--","{long}"#);
        self.push(thread, ItemKind::Tool(tool(HAL_TOOL, &format!("{summary}…"), &cut, "Sent.")));
        self.push(
            thread,
            ItemKind::Assistant {
                text: "Two workers are on it; the claim failed because T-zz99 doesn't exist."
                    .into(),
                streaming: false,
                images: vec![],
            },
        );
    }

    /// What a phone draws quietly: a kind it doesn't know between two calls,
    /// a call with no output, a notice and two turns that didn't finish.
    fn seed_odd_items(&mut self, thread: &str) {
        self.push(
            thread,
            ItemKind::Thinking {
                text: "Check the forecast before picking a town.".into(),
                streaming: false,
            },
        );
        self.push(
            thread,
            ItemKind::Tool(tool("WebSearch", "coast weather this weekend", "{}", "Sunny, 21°C")),
        );
        // A newer Mac's kind: the phone shows an "update the app" line.
        self.push(thread, ItemKind::Unknown);
        self.push(
            thread,
            ItemKind::Tool(tool("Bash", "mkdir -p trip", r#"{"command":"mkdir -p trip"}"#, "")),
        );
        self.push(
            thread,
            ItemKind::TurnEnd {
                error: true,
                subtype: "error_during_execution".into(),
                duration_ms: Some(95_000),
                cost_usd: Some(0.0123),
            },
        );
        self.push(
            thread,
            ItemKind::Notice {
                text: "Couldn't reach the booking site: the request timed out.".into(),
                error: false,
                divider: false,
                folder_gone: None,
            },
        );
        self.push(
            thread,
            ItemKind::TurnEnd {
                error: true,
                subtype: "error_api".into(),
                duration_ms: Some(4_200),
                cost_usd: Some(0.0007),
            },
        );
    }

    fn seed_permission(&mut self, thread: &str) {
        self.push(
            thread,
            ItemKind::User {
                text: "Add a dark theme and run the tests".into(),
                images: vec![],
                sender: None,
                from_other: None,
            },
        );
        self.push(
            thread,
            ItemKind::Assistant {
                text: "I'll add the palette, then run the suite.".into(),
                streaming: false,
                images: vec![],
            },
        );
        let mut bash = tool(
            "Bash",
            "cargo test --workspace",
            r#"{"command":"cargo test --workspace","description":"Run the tests"}"#,
            "",
        );
        bash.output = None;
        bash.permission = Some(Permission::Pending {
            description: Some("Run the tests".into()),
            can_remember: true,
        });
        self.push(thread, ItemKind::Tool(bash));
        let t = self.thread_mut(thread);
        t.status = ThreadStatus::Running;
        t.started = true;
        t.needs_input = true;
        t.pending_question = false;
    }

    fn seed_question(&mut self, thread: &str) {
        self.push(
            thread,
            ItemKind::User {
                text: "Set up sign-in for the API".into(),
                images: vec![],
                sender: None,
                from_other: None,
            },
        );
        // A thought folded in with the calls (the header says so), then a
        // reply before the question: the phone shows it above the card (#593).
        self.push(
            thread,
            ItemKind::Thinking {
                text: "Sessions need an expiry, and the middleware should check it on every \
                       request. Two open choices are left: the method and the first clients."
                    .into(),
                streaming: false,
            },
        );
        self.push(
            thread,
            ItemKind::Tool(tool(
                "Read",
                "src/auth.rs",
                r#"{"file_path":"src/auth.rs"}"#,
                "pub fn check() {}",
            )),
        );
        self.push(
            thread,
            ItemKind::Tool(tool(
                "Bash",
                "rg -n session src",
                r#"{"command":"rg -n session src"}"#,
                "src/auth.rs:1: // session",
            )),
        );
        self.push(
            thread,
            ItemKind::Assistant {
                text: "Here is the plan for sign-in:\n\n\
                       1. Add a `sessions` table with an expiry column.\n\
                       2. Issue a token at `POST /login` and check it in the middleware.\n\
                       3. Rotate the token on every refresh.\n\
                       4. Log each sign-in with the client's name.\n\n\
                       Two choices are still open, so I ask about them below."
                    .into(),
                streaming: false,
                images: vec![],
            },
        );
        let mut ask = tool("AskUserQuestion", "Auth method", "{}", "");
        ask.output = None;
        ask.questions = vec![
            Question {
                question: "Which auth method should the API use?".into(),
                header: "Auth method".into(),
                options: vec![
                    QuestionOption {
                        label: "OAuth".into(),
                        description: "Sign in with GitHub or Google".into(),
                    },
                    QuestionOption {
                        label: "API keys".into(),
                        description: "One key per client, revocable".into(),
                    },
                    QuestionOption {
                        label: "Passkeys".into(),
                        description: "WebAuthn, no passwords".into(),
                    },
                ],
                multi_select: false,
            },
            Question {
                question: "Which clients need it first?".into(),
                header: "Clients".into(),
                options: vec![
                    QuestionOption { label: "Web".into(), description: String::new() },
                    QuestionOption { label: "Android".into(), description: String::new() },
                    QuestionOption { label: "CLI".into(), description: String::new() },
                ],
                multi_select: true,
            },
        ];
        self.push(thread, ItemKind::Tool(ask));
        let t = self.thread_mut(thread);
        t.status = ThreadStatus::Running;
        t.started = true;
        t.needs_input = true;
        t.pending_question = true;
    }

    // -----------------------------------------------------------------------
    // Telling the apps

    fn send_to(&self, filter: impl Fn(&Conn) -> bool, text: &str) {
        for conn in self.conns.values().filter(|c| filter(c)) {
            let _ = conn.tx.send(text.to_owned());
        }
    }

    fn send_to_conn(&self, conn: u64, frames: Vec<String>) {
        let Some(c) = self.conns.get(&conn) else { return };
        for frame in frames {
            let _ = c.tx.send(frame);
        }
    }

    /// The user looked at `id`: clear its unseen mark, and say so.
    fn see(&mut self, id: &str) {
        if self.threads.get(id).is_some_and(|t| t.unseen) {
            self.thread_mut(id).unseen = false;
            self.tell_thread(id);
        }
    }

    fn tell_thread(&mut self, id: &str) {
        let Some(t) = self.threads.get_mut(id) else { return };
        t.updated_at = now();
        let text = frame_text(&ServerMessage::Event(Event::Thread(t.clone())));
        self.send_to(|c| c.mode == Mode::Full, &text);
    }

    fn tell_projects(&self) {
        let text =
            frame_text(&ServerMessage::Event(Event::Projects { projects: self.projects.clone() }));
        self.send_to(|c| c.mode == Mode::Full, &text);
    }

    /// Send the items at `ixs` to the apps that have the thread open.
    fn tell_items(&self, thread: &str, ixs: &[usize]) {
        let Some(all) = self.items.get(thread) else { return };
        let items: Vec<Item> = ixs.iter().filter_map(|&i| all.get(i).cloned()).collect();
        let len = all.len() as u64;
        let rich = detail::with_meta(&items);
        let event = Event::Items { thread: thread.into(), items, len };
        let open = |c: &Conn| c.open.contains(thread);
        self.send_to(|c| open(c) && !c.rich, &frame_text(&ServerMessage::Event(event)));
        let event = Event::Items { thread: thread.into(), items: rich, len };
        self.send_to(|c| open(c) && c.rich, &frame_text(&ServerMessage::Event(event)));
    }

    fn notify(&self, thread: &str, kind: NotificationKind, body: &str) {
        let title = self.threads.get(thread).and_then(|t| t.title.clone()).unwrap_or_default();
        let n = Notification { thread: thread.into(), kind, title, body: body.into() };
        self.send_to(|_| true, &frame_text(&ServerMessage::Event(Event::Notify(n))));
    }

    fn withdraw_notify(&self, thread: &str) {
        self.send_to(
            |_| true,
            &frame_text(&ServerMessage::Event(Event::WithdrawNotify { thread: thread.into() })),
        );
    }

    fn push_and_tell(&mut self, thread: &str, kind: ItemKind) -> u64 {
        let id = self.push(thread, kind);
        let last = self.items[thread].len() - 1;
        self.tell_items(thread, &[last]);
        id
    }

    fn image(&self, image: &str) -> Option<(String, Vec<u8>)> {
        match image {
            "icon" => Some(("image/png".into(), ICON.to_vec())),
            "screenshot" => Some(("image/png".into(), SCREENSHOT.to_vec())),
            other if other.starts_with("shot:") => SHOTS
                .iter()
                .find(|(name, _)| other.strip_prefix("shot:") == Some(*name))
                .map(|(_, bytes)| ("image/png".into(), bytes.to_vec())),
            other => self.uploads.get(other).cloned(),
        }
    }

    /// Release active, configured holds (one thread, or all if `None`).
    /// Returns how many active holds were released.
    fn release_held(&self, thread: Option<&str>) -> usize {
        let mut count = 0;
        for (id, control) in &self.streams {
            if thread.is_none_or(|t| t == id) && control.release() {
                count += 1;
            }
        }
        count
    }

    /// Register a client connection after `Hello` and cancel any abandonment
    /// grace timer on held streams.
    fn conn_opened(&mut self, conn: u64, info: Conn) {
        self.conns.insert(conn, info);
        for control in self.streams.values() {
            control.set_abandon(None);
        }
    }

    /// Clean up a closed connection. When the last WebSocket client leaves,
    /// start the abandonment grace timer on held streams so a transient
    /// reconnect keeps the hold while an aborted test still releases it.
    fn conn_closed(&mut self, conn: u64) {
        if self.conns.remove(&conn).is_some() && self.conns.is_empty() {
            let deadline = Instant::now() + self.abandon_grace;
            for control in self.streams.values() {
                control.set_abandon(Some(deadline));
            }
        }
        self.views.closed(conn);
    }
}

/// The Mac's own tool, as Claude Code names it.
const HAL_TOOL: &str = "mcp__hal__hal";

/// The plugins the Welcome names, as the Mac's would.
fn plugin_names() -> Vec<proto::PluginName> {
    [
        ("halicarnassus.tasks", "Tasks"),
        ("halicarnassus.github-pr", "GitHub PR"),
        ("hal.layouts", "Layouts"),
    ]
    .map(|(id, name)| proto::PluginName { id: id.into(), name: name.into() })
    .to_vec()
}

fn tool(name: &str, summary: &str, input: &str, output: &str) -> Tool {
    Tool {
        name: name.into(),
        summary: summary.into(),
        input: input.into(),
        output: Some(ToolOutput { text: output.into(), error: false, truncated: false }),
        permission: None,
        questions: vec![],
        answers: vec![],
        images: vec![],
        image_captions: Vec::new(),
        documents: Vec::new(),
    }
}

const SAMPLE_REPLY: &str =
    "Step {n} is in. The backoff now **doubles** from 500 ms up to a *30 s* cap:

```rust
const BACKOFF_MS: [u64; 7] = [500, 1_000, 2_000, 4_000, 8_000, 15_000, 30_000];
```

- A welcome resets it
- `retry_now()` skips the wait when the network comes back
  - nested detail
- [x] tests pass

| attempt | wait |
|--:|:--|
| 1 | 0.5 s |
| 7+ | 30 s |

> Stale timers are ignored, so an old one can't reconnect twice.

See [the proto docs](https://example.com/proto).";

// ---------------------------------------------------------------------------
// One connection

/// Answer the upgrade request with a redirect, as no Mac would.
fn redirect(mut stream: TcpStream, conn: u64) -> Result<(), String> {
    let mut request = Vec::new();
    let mut buf = [0u8; 1024];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") && request.len() < 16 * 1024 {
        let n = stream.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(());
        }
        request.extend_from_slice(&buf[..n]);
    }
    let reply =
        "HTTP/1.1 302 Found\r\nLocation: ws://203.0.113.9:80/v1/ws\r\nContent-Length: 0\r\n\r\n";
    stream.write_all(reply.as_bytes()).map_err(|e| e.to_string())?;
    eprintln!("conn {conn}: misbehaved: redirected to 203.0.113.9");
    // Wait for the app to hang up (it must not follow it).
    let _ = stream.read(&mut buf);
    Ok(())
}

/// After the app's opening: a frame header announcing a gigabyte, then
/// zeros until the app hangs up. Says how much it took.
fn huge(ws: &mut WebSocket<TcpStream>, conn: u64) {
    let stream = ws.get_mut();
    let mut header = vec![0x82, 127];
    header.extend_from_slice(&(1u64 << 30).to_be_bytes());
    let mut written = 0usize;
    let zeros = vec![0u8; 64 * 1024];
    let result = stream.write_all(&header).and_then(|()| {
        while written < 1 << 30 {
            stream.write_all(&zeros)?;
            written += zeros.len();
        }
        Ok(())
    });
    eprintln!(
        "conn {conn}: misbehaved: a 1 GiB frame; the app hung up after {} KiB ({result:?})",
        written / 1024
    );
}

/// Once upgraded: empty pings, as fast as the app takes them, reading
/// nothing (so its pongs pile up on its side). Says how many went.
fn pings(ws: &mut WebSocket<TcpStream>, conn: u64) {
    let pings = [0x89u8, 0x00].repeat(32 * 1024);
    let mut sent = 0usize;
    let result = loop {
        if let Err(error) = ws.get_mut().write_all(&pings) {
            break error;
        }
        sent += 32 * 1024;
    };
    eprintln!("conn {conn}: misbehaved: {sent} pings; the app hung up ({result})");
}

/// Parse a complete CRLF-terminated HTTP `POST /release` or
/// `POST /release/<thread>` request line. Returns `Some(None)` for `/release`,
/// `Some(Some(thread))` for `/release/<thread>`, or `None` otherwise.
fn parse_release_path(request: &[u8]) -> Option<Option<&str>> {
    let (line, _) = std::str::from_utf8(request).ok()?.split_once("\r\n")?;
    let mut parts = line.split(' ');
    let method = parts.next()?;
    let path = parts.next()?;
    let version = parts.next()?;
    if method != "POST" || !matches!(version, "HTTP/1.0" | "HTTP/1.1") || parts.next().is_some() {
        return None;
    }
    if path == "/release" {
        return Some(None);
    }
    let thread = path.strip_prefix("/release/")?;
    (!thread.is_empty() && !thread.contains('/')).then_some(Some(thread))
}

/// Answer a plain HTTP `POST /release[/<thread>]` request on the listener to
/// unblock held streams (`--hold-thread`).
fn release_http(mut stream: TcpStream, world: &Shared, conn: u64) -> Result<(), String> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).map_err(|e| e.to_string())?;
    let mut request = Vec::new();
    let mut buf = [0u8; 1024];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") && request.len() < 16 * 1024 {
        let n = stream.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        request.extend_from_slice(&buf[..n]);
    }
    let reply = if !request.windows(4).any(|w| w == b"\r\n\r\n") {
        "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
    } else {
        match parse_release_path(&request) {
            Some(thread) => {
                let released = lock(world).release_held(thread);
                eprintln!(
                    "conn {conn}: released {released} held stream(s) ({})",
                    thread.unwrap_or("all")
                );
                let body = format!("{released}\n");
                let status = if released > 0 { "200 OK" } else { "409 Conflict" };
                format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            }
            None => {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
            }
        }
    };
    stream.write_all(reply.as_bytes()).map_err(|e| e.to_string())?;
    Ok(())
}

fn serve(stream: TcpStream, world: &Shared, conn: u64) -> Result<(), String> {
    stream.set_nodelay(true).ok();
    let misbehave = MISBEHAVE.get().copied();
    if misbehave == Some(Misbehave::Redirect) {
        return redirect(stream, conn);
    }
    // Plain HTTP POST on the same port releases `--hold-thread` streams; a
    // WebSocket upgrade is always GET.
    let mut peek = [0u8; 5];
    if misbehave.is_none() && stream.peek(&mut peek).is_ok_and(|n| n > 0 && peek[0] == b'P') {
        return release_http(stream, world, conn);
    }
    let agree_to_deflate =
        |_: &tungstenite::handshake::server::Request,
         mut response: tungstenite::handshake::server::Response| {
            if misbehave == Some(Misbehave::Deflate) {
                let value = tungstenite::http::HeaderValue::from_static("permessage-deflate");
                response.headers_mut().insert("Sec-WebSocket-Extensions", value);
                eprintln!("conn {conn}: misbehaved: agreed to compression nobody offered");
            }
            Ok(response)
        };
    let mut ws = tungstenite::accept_hdr(stream, agree_to_deflate).map_err(|e| e.to_string())?;
    if misbehave == Some(Misbehave::Pings) {
        pings(&mut ws, conn);
        return Ok(());
    }
    ws.get_ref().set_read_timeout(Some(Duration::from_millis(15))).map_err(|e| e.to_string())?;
    eprintln!("conn {conn}: open");
    let (tx, rx) = mpsc::channel::<String>();
    // The channel once the handshake is done, and whether it's pairing.
    let mut channel: Option<(Channel, bool)> = None;
    let mut ready = false;
    loop {
        match ws.read() {
            Ok(Message::Binary(_)) if channel.is_none() && misbehave == Some(Misbehave::Huge) => {
                huge(&mut ws, conn);
                return Ok(());
            }
            Ok(Message::Binary(frame))
                if channel.is_none() && misbehave == Some(Misbehave::Refusal) =>
            {
                let pairing = HostOpening::read(&frame)
                    .is_ok_and(|opening| opening.auth == Some(secure::Auth::Pair));
                let reason =
                    if pairing { RefusalReason::NoPairing } else { RefusalReason::UnknownDevice };
                let refusal = Refusal { reason, message: EVIL_REFUSAL.into() };
                let text = serde_json::to_string(&refusal).unwrap_or_default();
                eprintln!("conn {conn}: misbehaved: refused with {text}");
                let _ = ws.send(Message::text(text));
                let _ = ws.close(None);
                let _ = ws.flush();
                return Ok(());
            }
            Ok(Message::Binary(frame)) => match &mut channel {
                None => match open(world, &frame) {
                    Ok((reply, ch, pairing)) => {
                        ws.send(Message::binary(reply)).map_err(|e| e.to_string())?;
                        channel = Some((ch, pairing));
                    }
                    Err(Some(refusal)) => {
                        eprintln!("conn {conn}: refused: {}", refusal.message);
                        let text = serde_json::to_string(&refusal).unwrap_or_default();
                        let _ = ws.send(Message::text(text));
                        let _ = ws.close(None);
                        let _ = ws.flush();
                        return Ok(());
                    }
                    Err(None) => return Err("handshake failed".into()),
                },
                Some((ch, pairing)) => {
                    let message = match ch.open_json::<ClientMessage>(&frame) {
                        Ok(Some(message)) => message,
                        Ok(None) => continue,
                        Err(e) => return Err(format!("channel: {e}")),
                    };
                    let label = format!("{:?}", message.request);
                    eprintln!("conn {conn}: <- {}", label.chars().take(120).collect::<String>());
                    let (result, close) = if ready {
                        request_ready(world, conn, message.request)
                    } else {
                        ready = true;
                        if *pairing {
                            let code = ch.pairing_code().unwrap_or("?");
                            eprintln!("conn {conn}: pairing code on the Mac: {code}");
                        }
                        hello(world, conn, &tx, *pairing, message.request)
                    };
                    let reply = ServerMessage::Reply { id: message.id, result };
                    send(&mut ws, ch, &frame_text(&reply))?;
                    if close {
                        let _ = ws.close(None);
                        let _ = ws.flush();
                        return Ok(());
                    }
                }
            },
            Ok(Message::Close(_)) => return Ok(()),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                return Ok(());
            }
            Err(e) => return Err(e.to_string()),
        }
        if let Some((ch, _)) = &mut channel {
            while let Ok(text) = rx.try_recv() {
                send(&mut ws, ch, &text)?;
            }
        }
    }
}

/// Seal a message and send its frames.
fn send(ws: &mut WebSocket<TcpStream>, channel: &mut Channel, text: &str) -> Result<(), String> {
    for frame in channel.seal(text.as_bytes()).map_err(|e| e.to_string())? {
        ws.send(Message::binary(frame)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The app's opening frame: the reply to send and the channel (and whether
/// it's pairing), or the refusal to send instead (`None`: just hang up).
fn open(world: &Shared, frame: &[u8]) -> Result<(Vec<u8>, Channel, bool), Option<Refusal>> {
    let opening = HostOpening::read(frame).map_err(|_| None)?;
    let refusal = |reason, message: &str| Some(Refusal { reason, message: message.into() });
    if opening.protocol != proto::PROTOCOL {
        return Err(refusal(RefusalReason::Protocol, "This Mac speaks another protocol version"));
    }
    let (secret, pairing) = match &opening.auth {
        None => return Err(refusal(RefusalReason::Protocol, "This Mac is older than the app")),
        Some(secure::Auth::Pair) => match lock(world).pairing_code.clone() {
            Some(code) => (code, true),
            None => {
                return Err(refusal(RefusalReason::NoPairing, "No pairing code is on offer"));
            }
        },
        Some(secure::Auth::Device { device_id }) => match lock(world).devices.get(device_id) {
            Some(token) => (token.clone(), false),
            None => {
                return Err(refusal(
                    RefusalReason::UnknownDevice,
                    "This Mac doesn't know this device: pair it again",
                ));
            }
        },
    };
    // A wrong key fails here: hang up without a word.
    let (reply, channel) = opening.accept(&secret).map_err(|_| None)?;
    if pairing {
        // Answered: the code is used up, whatever happens next.
        lock(world).pairing_code = None;
    }
    Ok((reply, channel, pairing))
}

/// The first sealed message, which must be the hello. When pairing, the
/// "user" (this program) allows it after a moment.
fn hello(
    world: &Shared,
    conn: u64,
    tx: &Sender<String>,
    pairing: bool,
    request: Request,
) -> (ReplyResult, bool) {
    let Request::Hello { protocol, mode, device_name, features } = request else {
        return (ReplyResult::Error("Say hello first".into()), true);
    };
    if protocol != proto::PROTOCOL {
        return (ReplyResult::Error("This Mac speaks another protocol version".into()), true);
    }
    let (device_id, token) = if pairing {
        eprintln!(
            "conn {conn}: pairing \"{}\": allowing in 2 s",
            device_name.as_deref().unwrap_or("?")
        );
        std::thread::sleep(Duration::from_secs(2));
        let mut w = lock(world);
        let (id, token) = (format!("dev-{}", random_hex(4)), random_hex(16));
        w.devices.insert(id.clone(), token.clone());
        if let Some(path) = &w.devices_file {
            let _ = std::fs::write(path, serde_json::to_string(&w.devices).unwrap_or_default());
        }
        (id, Some(token))
    } else {
        (String::new(), None)
    };
    let mut w = lock(world);
    // What this Mac knows: archiving, and with `--desktop-panels` its
    // desktop views.
    let known: &[proto::Feature] = if OLD_MAC.load(Ordering::Relaxed) {
        &[proto::Feature::ThreadArchive]
    } else {
        &[
            proto::Feature::ThreadArchive,
            proto::Feature::Projectless,
            proto::Feature::ThreadsListed,
            proto::Feature::RichItems,
            proto::Feature::ItemDetail,
            proto::Feature::Mentions,
            proto::Feature::Roles,
        ]
    };
    let offered: Vec<_> = known.iter().chain(desktop::offered()).copied().collect();
    let features = proto::Feature::granted(&features, &offered);
    let archive = features.contains(&proto::Feature::ThreadArchive);
    let rich = features.contains(&proto::Feature::RichItems);
    w.conn_opened(conn, Conn { tx: tx.clone(), mode, open: HashSet::new(), archive, rich });
    let late = LATE_CATALOG.load(Ordering::Relaxed);
    if late > 0 && mode == Mode::Full {
        // As after a restart in place: the plugins load after the phone is back.
        w.views.withhold(true);
        let world = world.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(late));
            let mut w = lock(&world);
            w.views.withhold(false);
            eprintln!("the catalog is here ({late} s late)");
            let text = frame_text(&ServerMessage::Event(Event::Catalog(w.views.catalog())));
            w.send_to(|c| c.mode == Mode::Full, &text);
        });
    }
    if mode == Mode::Full {
        let projects = Event::Projects { projects: w.projects.clone() };
        let _ = tx.send(frame_text(&ServerMessage::Event(projects)));
        // As the Mac does: the names again, in case they changed since.
        let plugins = Event::Plugins { plugins: plugin_names() };
        let _ = tx.send(frame_text(&ServerMessage::Event(plugins)));
        let mut threads: Vec<_> = w.threads.values().cloned().collect();
        threads.sort_by(|a, b| a.id.cmp(&b.id));
        for t in threads {
            let _ = tx.send(frame_text(&ServerMessage::Event(Event::Thread(t))));
        }
        // As the Mac does: the end of the list, so the phone drops the
        // threads it held that aren't in it.
        if features.contains(&proto::Feature::ThreadsListed) {
            let _ = tx.send(frame_text(&ServerMessage::Event(Event::ThreadsListed)));
        }
    }
    let welcome = Welcome {
        protocol: proto::PROTOCOL,
        host_name: w.host_name.clone(),
        host_version: "fake-host 0.2".into(),
        device_id,
        token,
        mac_id: w.paths.mac_id.clone(),
        tailnet: w.paths.tailnet.clone(),
        lan_port: w.paths.lan_port,
        plugins: plugin_names(),
        catalog: Some(w.views.catalog()),
        computer_catalog: desktop::on().then(desktop::catalog),
        features,
    };
    let welcome = if TERMINALS.load(Ordering::Relaxed) {
        // Its run, once the Welcome is out (as the Mac says it right after).
        let tx = tx.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            let boot = Event::TerminalBoot { boot: FAKE_BOOT.into() };
            let _ = tx.send(frame_text(&ServerMessage::Event(boot)));
        });
        // With `--desktop-panels` too: its catalog and features, and these.
        let mut features = welcome.features.clone();
        for feature in [
            proto::Feature::DesktopViews,
            proto::Feature::TerminalInput,
            proto::Feature::TerminalCreate,
        ] {
            if !features.contains(&feature) {
                features.push(feature);
            }
        }
        let computer_catalog = welcome.computer_catalog.clone().or_else(|| Some(w.views.catalog()));
        Welcome { computer_catalog, features, ..welcome }
    } else {
        welcome
    };
    (ReplyResult::Ok(Response::Welcome(welcome)), false)
}

fn demo_issues() -> Vec<proto::MentionIssue> {
    [
        (42, "Fix the search bar", false),
        (17, "Add keyboard shortcuts", false),
        (7, "Search archived threads", true),
    ]
    .into_iter()
    .map(|(number, title, closed)| proto::MentionIssue {
        repo: "example-org/example-app".into(),
        number,
        title: title.into(),
        closed,
        url: format!("https://github.com/example-org/example-app/issues/{number}"),
    })
    .collect()
}

fn demo_message(w: &World, text: &str, mentions: &[proto::Mention]) -> Result<String, String> {
    let mut out = if mentions.is_empty() { text } else { text.trim_start() }.to_owned();
    for (target, ranges) in proto::mention_ranges(text, mentions)? {
        let block = match target {
            proto::MentionTarget::Thread(id) => {
                let t = w.threads.get(id).ok_or("Missing thread")?;
                let title = t.title.as_deref().unwrap_or("Untitled");
                format!(
                    r#"<thread-context ranges="{ranges}" id="{id}" title="{title}">
Demo
</thread-context>"#
                )
            }
            proto::MentionTarget::Issue { repo, number } => {
                let i = demo_issues()
                    .into_iter()
                    .find(|i| i.repo == *repo && i.number == *number)
                    .ok_or("Missing issue")?;
                format!(
                    r#"<mention-context ranges="{ranges}" mention="@issue:{number}" plugin="hal.github-pr" title="{}" closed="{}">
{}
</mention-context>"#,
                    i.title, i.closed, i.url
                )
            }
        };
        out.push_str("\n\n");
        out.push_str(&block);
    }
    Ok(out)
}

fn request_ready(world: &Shared, conn: u64, request: Request) -> (ReplyResult, bool) {
    let ok = |r| (ReplyResult::Ok(r), false);
    let err = |e: &str| (ReplyResult::Error(e.into()), false);
    let mut w = lock(world);
    match request {
        Request::Models { cwd } => {
            // The website project defaults to Sonnet, as a project setting would.
            let mut list = models();
            if cwd.as_deref().is_some_and(|c| c.ends_with("/website")) {
                for m in &mut list {
                    m.default = m.value == "hal.claude:sonnet";
                }
            }
            ok(Response::Models {
                models: list,
                accounts: accounts(),
                effort: None,
                provider_accounts: Vec::new(),
            })
        }
        Request::Archived { query, project, limit, offset, families, under } => {
            let (query, under) = (query.as_deref(), under.as_deref());
            ok(match project.as_deref() {
                Some(project) if families => {
                    w.archived_families(project, query, under, limit, offset)
                }
                project => w.archived_page(query, project, limit, offset),
            })
        }
        request @ (Request::OpenArchived { .. }
        | Request::EarlierArchived { .. }
        | Request::ArchiveThread { .. }
        | Request::UnarchiveThread { .. }
        | Request::DeleteArchivedThread { .. }) => {
            if !w.conns.get(&conn).is_some_and(|c| c.archive) {
                return err(archive::NOT_ASKED);
            }
            let result = match request {
                Request::OpenArchived { thread, archive_gen, last } => {
                    w.archived_items(&thread, archive_gen, None, last).map(Response::Transcript)
                }
                Request::EarlierArchived { thread, archive_gen, before, count } => w
                    .archived_items(&thread, archive_gen, Some(before), count)
                    .map(Response::Transcript),
                Request::ArchiveThread { thread, force } => {
                    w.archive(&thread, force).map(|archive_gen| Response::ArchiveResult {
                        archived: archive_gen.is_some(),
                        archive_gen,
                    })
                }
                Request::UnarchiveThread { thread, archive_gen } => {
                    w.unarchive(&thread, archive_gen).map(|()| Response::Done)
                }
                Request::DeleteArchivedThread { thread, archive_gen } => {
                    w.delete_archived(&thread, archive_gen).map(|()| Response::Done)
                }
                _ => Err("This Mac doesn't know that request".into()),
            };
            match result {
                Ok(response) => ok(response),
                Err(reason) => err(&reason),
            }
        }
        Request::OpenThread { thread, last } => {
            let Some(items) = w.items.get(&thread) else { return err("No such thread") };
            let start = items.len().saturating_sub(last as usize);
            let rich = w.conns.get(&conn).is_some_and(|c| c.rich);
            let items =
                if rich { detail::with_meta(&items[start..]) } else { items[start..].to_vec() };
            let transcript = Transcript { thread: thread.clone(), items, earlier: start as u64 };
            if let Some(c) = w.conns.get_mut(&conn) {
                c.open.insert(thread.clone());
            }
            // Looking at it marks it seen.
            w.see(&thread);
            ok(Response::Transcript(transcript))
        }
        Request::CloseThread { thread } => {
            if let Some(c) = w.conns.get_mut(&conn) {
                c.open.remove(&thread);
            }
            ok(Response::Done)
        }
        Request::EarlierItems { thread, before, count } => {
            let Some(items) = w.items.get(&thread) else { return err("No such thread") };
            let Some(end) = items.iter().position(|i| i.id == before) else {
                return err("No such item");
            };
            let start = end.saturating_sub(count as usize);
            let items = if w.conns.get(&conn).is_some_and(|c| c.rich) {
                detail::with_meta(&items[start..end])
            } else {
                items[start..end].to_vec()
            };
            std::thread::sleep(Duration::from_millis(400));
            ok(Response::Transcript(Transcript { thread, items, earlier: start as u64 }))
        }
        Request::ItemDetail(request) => {
            if !w.conns.get(&conn).is_some_and(|c| c.rich) {
                return err("This connection didn't ask for item details");
            }
            // As over a slow network: the loading state shows. Not under
            // the lock, so the other phones' requests go on meanwhile.
            drop(w);
            std::thread::sleep(Duration::from_millis(300));
            let w = lock(world);
            let Some(items) = w.items.get(&request.thread) else { return err("No such thread") };
            match detail::chunk(items, &request) {
                Ok(chunk) => ok(Response::ItemDetail(chunk)),
                Err(reason) => err(&reason),
            }
        }
        Request::IssueSearch { project, query } => {
            if !w.projects.iter().any(|p| !p.projectless && p.path == project) {
                return err("No project for issue search.");
            }
            let q = query.trim().trim_start_matches('#').to_lowercase();
            let rows = demo_issues()
                .into_iter()
                .filter(|i| {
                    if q.is_empty() {
                        !i.closed
                    } else {
                        i.title.to_lowercase().contains(&q) || i.number.to_string() == q
                    }
                })
                .collect();
            ok(Response::Issues { rows })
        }
        Request::NewThread(new) => {
            // As the Mac does: refused, not started in the default mode.
            if new.mode == Some(PermissionMode::Unknown) {
                return err("The Mac's app doesn't know that mode: update it.");
            }
            // A role it can't give starts nothing, as on the Mac.
            if new.role.is_some() && new.prompt.contains("signed out") {
                return err(
                    "No model of role “Coordinator” can be used now:\n- 1st, Opus 5.5: signed out",
                );
            }
            let id = format!("t-{}", random_hex(3));
            let project = if new.projectless {
                if OLD_MAC.load(Ordering::Relaxed) {
                    return err("That folder isn't a project here");
                }
                if new.worktree.is_some() || new.new_worktree {
                    return err("A conversation with no project can't start in a git worktree.");
                }
                proto::PROJECTLESS_KEY.to_owned()
            } else {
                let found = w.projects.iter().filter(|p| !p.projectless);
                let Some(project) =
                    found.clone().find(|p| new.cwd.starts_with(&p.path)).map(|p| p.path.clone())
                else {
                    return err("That folder isn't a project here");
                };
                project
            };
            let Ok(sent) = demo_message(&w, &new.prompt, &new.mentions) else {
                return err("Missing mention.");
            };
            let title: String = new.prompt.chars().take(40).collect();
            if new.role.is_some() {
                // Its Run panel, for this thread too.
                w.views.lead(&id);
                let text = frame_text(&ServerMessage::Event(Event::Catalog(w.views.catalog())));
                w.send_to(|c| c.mode == Mode::Full, &text);
            }
            let NewThread {
                worktree, new_worktree, prompt, images, model, effort, mode, role, ..
            } = new;
            let branch = worktree.or_else(|| {
                if !new_worktree {
                    return None;
                }
                let slug: String = prompt
                    .to_lowercase()
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .filter(|s| !s.is_empty())
                    .take(5)
                    .collect::<Vec<_>>()
                    .join("-");
                Some(if slug.is_empty() { "new-worktree".into() } else { slug })
            });
            eprintln!(
                "new thread {id}: worktree={branch:?} new_worktree={new_worktree} model={model:?} effort={effort:?} mode={mode:?} role={role:?}"
            );
            w.add_thread(&id, &project, &title, branch.as_deref(), None);
            if branch.is_some() {
                // As a real host reports a new worktree once it has looked.
                w.thread_mut(&id).worktree_status = Some(WorktreeStatus::Fresh);
            }
            let list = models();
            if let Some(m) = model.and_then(|v| list.into_iter().find(|m| m.value == v)) {
                set_model(w.thread_mut(&id), &m, effort.as_deref());
            }
            if let Some(mode) = mode {
                w.thread_mut(&id).mode = Some(mode);
            }
            let images = images.into_iter().map(|u| ImageRef(u.0)).collect();
            w.push(&id, ItemKind::User { text: sent, images, sender: None, from_other: None });
            w.tell_projects();
            w.tell_thread(&id);
            drop(w);
            stream_reply(world.clone(), id.clone(), prompt);
            ok(Response::ThreadStarted { thread: id })
        }
        Request::Send { thread, text, images, queue, op, mentions } => {
            let Ok(sent) = demo_message(&w, &text, &mentions) else {
                return err("Missing mention.");
            };
            if !w.threads.contains_key(&thread) {
                return err("No such thread");
            }
            // A retried op was done already: the same answer, done once.
            if let Some(op) = op
                && !w.ops.insert(op)
            {
                return ok(Response::Done);
            }
            let running = w.streams.contains_key(&thread);
            let images = images.into_iter().map(|u: Upload| ImageRef(u.0)).collect();
            let sender = queue.then(|| "Queued".to_owned());
            w.push_and_tell(
                &thread,
                ItemKind::User { text: sent, images, sender, from_other: Some(false) },
            );
            drop(w);
            if !running {
                stream_reply(world.clone(), thread, text);
            }
            ok(Response::Done)
        }
        Request::Stop { thread } => match w.streams.get(&thread) {
            Some(control) => {
                control.stop();
                ok(Response::Done)
            }
            None if w.threads.get(&thread).is_some_and(|t| t.status == ThreadStatus::Running) => {
                // A seeded thread waiting on the user.
                let t = w.thread_mut(&thread);
                t.status = ThreadStatus::Idle;
                t.needs_input = false;
                t.pending_question = false;
                w.tell_thread(&thread);
                w.push_and_tell(
                    &thread,
                    ItemKind::Notice {
                        text: "Stopped".into(),
                        error: false,
                        divider: false,
                        folder_gone: None,
                    },
                );
                ok(Response::Done)
            }
            None => err("Nothing is running"),
        },
        Request::Unqueue { thread, message } => {
            if let Some(t) = w.threads.get_mut(&thread) {
                t.outbox.retain(|o| !(o.id == message && o.state == OutgoingState::Queued));
                w.tell_thread(&thread);
            }
            ok(Response::Done)
        }
        Request::AnswerPermission { thread, item, allow, remember } => {
            let Some(ix) =
                w.items.get(&thread).and_then(|items| items.iter().position(|i| i.id == item))
            else {
                return err("No such item");
            };
            let items = w.items.get_mut(&thread).expect("thread");
            let ItemKind::Tool(tool) = &mut items[ix].kind else { return err("Not a tool") };
            if !matches!(tool.permission, Some(Permission::Pending { .. })) {
                return err("That was already answered");
            }
            tool.permission = Some(if allow { Permission::Allowed } else { Permission::Denied });
            tool.output = Some(ToolOutput {
                text: if allow {
                    format!(
                        "test result: ok. 22 passed; 0 failed{}",
                        if remember { " (always allowed)" } else { "" }
                    )
                } else {
                    "The user denied this".into()
                },
                error: !allow,
                truncated: false,
            });
            w.tell_items(&thread, &[ix]);
            let t = w.thread_mut(&thread);
            t.needs_input = false;
            t.pending_question = false;
            w.tell_thread(&thread);
            w.withdraw_notify(&thread);
            drop(w);
            stream_reply(
                world.clone(),
                thread,
                if allow { "allowed".into() } else { "denied".into() },
            );
            ok(Response::Done)
        }
        Request::AnswerQuestion { thread, item, answers } => {
            let Some(ix) =
                w.items.get(&thread).and_then(|items| items.iter().position(|i| i.id == item))
            else {
                return err("No such item");
            };
            let items = w.items.get_mut(&thread).expect("thread");
            let ItemKind::Tool(tool) = &mut items[ix].kind else { return err("Not a tool") };
            if !tool.answers.is_empty() {
                return err("That was already answered");
            }
            let summary =
                answers.iter().map(|a: &Answer| a.answer.clone()).collect::<Vec<_>>().join("; ");
            tool.answers = answers;
            tool.output = Some(ToolOutput {
                text: format!("User answered: {summary}"),
                error: false,
                truncated: false,
            });
            w.tell_items(&thread, &[ix]);
            let t = w.thread_mut(&thread);
            t.needs_input = false;
            t.pending_question = false;
            w.tell_thread(&thread);
            w.withdraw_notify(&thread);
            drop(w);
            stream_reply(world.clone(), thread, summary);
            ok(Response::Done)
        }
        // Sent whole whatever size is asked, as an older Mac does; the size
        // is logged so a test can see the phone asked for a thumbnail.
        Request::Image { image, max_px } => match w.image(&image.0) {
            Some((media_type, bytes)) => {
                eprintln!("image {} max_px {max_px:?}", image.0);
                ok(Response::Image { media_type, data_base64: BASE64.encode(bytes), scale: None })
            }
            None => err("No such image"),
        },
        Request::Upload { name, media_type, data_base64 } => {
            let Ok(bytes) = BASE64.decode(data_base64) else { return err("Bad base64") };
            let id = format!("upload-{}", random_hex(4));
            eprintln!("upload {id}: {name} {media_type} {} bytes", bytes.len());
            w.uploads.insert(id.clone(), (media_type, bytes));
            ok(Response::Uploaded { upload: Upload(id) })
        }
        Request::SetModel { thread, model, effort, handover, account } => {
            let Some(m) = models().into_iter().find(|m| m.value == model) else {
                return err("That model isn't on the Mac now");
            };
            if let Some(e) = &effort
                && !m.effort_levels.contains(e)
            {
                return err(&format!("{} doesn't take {e} effort.", m.display_name));
            }
            let Some(t) = w.threads.get_mut(&thread) else { return err("No such thread") };
            // As the Mac does: a started thread goes to another provider
            // only as a handover the user confirmed, and only while idle.
            let from = t.provider.clone().unwrap_or_default();
            let hands_over = t.started && from != m.provider;
            if hands_over && !handover {
                return err(&format!(
                    "This thread runs on {from}. Hand it over to {} from the computer's model menu.",
                    m.provider,
                ));
            }
            if hands_over && (t.status == ThreadStatus::Running || !t.outbox.is_empty()) {
                return err(&format!(
                    "It's busy (a turn, a background task, a message on its way or a question \
                     for you); hand it over to {} once that's done.",
                    m.provider,
                ));
            }
            eprintln!("set model {thread}: {model} effort={effort:?} handover={hands_over}");
            set_model(t, &m, effort.as_deref());
            if account.is_some() {
                t.account = accounts().into_iter().find(|a| Some(&a.id) == account.as_ref());
            }
            // The window's size depends on the model.
            if let Some(c) = &t.context {
                t.context = Some(context(c.total_tokens));
            }
            if hands_over {
                // The session ends there; the next message starts one on the
                // new provider.
                t.started = false;
                t.context = None;
                let text = format!("Handed over to {}", m.provider);
                w.push_and_tell(
                    &thread,
                    ItemKind::Notice { text, error: false, divider: true, folder_gone: None },
                );
            }
            w.tell_thread(&thread);
            ok(Response::Done)
        }
        Request::SetEffort { thread, effort } => {
            let Some(t) = w.threads.get_mut(&thread) else { return err("No such thread") };
            if !t.effort_levels.contains(&effort) {
                return err("This thread's model doesn't take that effort");
            }
            eprintln!("set effort {thread}: {effort}");
            t.effort = Some(effort);
            w.tell_thread(&thread);
            ok(Response::Done)
        }
        Request::SetMode { thread, mode } => {
            if mode == PermissionMode::Unknown {
                return err("This Mac doesn't know that mode");
            }
            let Some(t) = w.threads.get_mut(&thread) else { return err("No such thread") };
            eprintln!("set mode {thread}: {mode:?}");
            t.mode = Some(mode);
            w.tell_thread(&thread);
            ok(Response::Done)
        }
        Request::MountView {
            view,
            show,
            props,
            width,
            height: _,
            form_factor,
            project,
            thread,
            slot,
        } => {
            if form_factor == hal_remote_proto::FormFactor::Desktop {
                if !desktop::offers(&show) {
                    return err("A phone can't mount a view as the Mac's.");
                }
                let frames = w.views.mount_desktop(conn, view, show, props, width, project, thread);
                w.send_to_conn(conn, frames);
                return ok(Response::Done);
            }
            if let Some(slot) = slot {
                return match w.views.mount_slot(conn, view, slot, show, props, width) {
                    Ok(frames) => {
                        w.send_to_conn(conn, frames);
                        ok(Response::Done)
                    }
                    Err(e) => err(&e),
                };
            }
            if let Some(p) = &project
                && !w.projects.iter().any(|known| known.path == *p)
            {
                return err(&format!("No project “{p}”"));
            }
            let mut project = project;
            if let Some(t) = &thread {
                // As the Mac: the view gets the thread's own project.
                let Some(summary) = w.threads.get(t) else {
                    return err(&format!("No thread “{t}”"));
                };
                if project.as_ref().is_some_and(|p| *p != summary.project) {
                    return err(&format!("Thread “{t}” is in {}", summary.project));
                }
                project = Some(summary.project.clone());
            }
            eprintln!("conn {conn}: view {view} is for a {form_factor:?}");
            match w.views.mount(conn, view, show, props, width, project, thread) {
                Ok(frames) => {
                    w.send_to_conn(conn, frames);
                    ok(Response::Done)
                }
                Err(e) => err(&e),
            }
        }
        Request::ResizeView { view, width, height: _ } => match w.views.resize(conn, view, width) {
            Ok(frames) => {
                w.send_to_conn(conn, frames);
                ok(Response::Done)
            }
            Err(e) => err(&e),
        },
        Request::UnmountView { view } => {
            w.views.unmount(conn, view);
            ok(Response::Done)
        }
        Request::ViewAction { view, rev: _, action } => match w.views.action(conn, view, &action) {
            Ok(acted) => {
                w.send_to_conn(conn, acted.frames);
                if let Some((project, title)) = acted.start_thread {
                    // As Tasks' "start a thread": a new thread, opened on
                    // the phone that asked.
                    let project = project.unwrap_or_else(|| w.projects[0].path.clone());
                    let id = format!("t-{}", random_hex(3));
                    eprintln!("conn {conn}: view {view} started thread {id} ({title})");
                    w.add_thread(&id, &project, &title, None, None);
                    w.push(
                        &id,
                        ItemKind::User {
                            text: title.clone(),
                            images: vec![],
                            sender: None,
                            from_other: None,
                        },
                    );
                    w.tell_projects();
                    w.tell_thread(&id);
                    let open = Event::OpenThread { thread: id.clone(), view: None };
                    w.send_to_conn(conn, vec![frame_text(&ServerMessage::Event(open))]);
                    drop(w);
                    stream_reply(world.clone(), id, title);
                    return ok(Response::Done);
                }
                if acted.uncopy_later {
                    let world = world.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_secs(2));
                        let mut w = lock(&world);
                        let frames = w.views.uncopy(conn, view);
                        w.send_to_conn(conn, frames);
                    });
                }
                ok(Response::Done)
            }
            Err(e) => err(&e),
        },
        // An older Mac draws no plugin's own icon: the generic one.
        Request::Icon { name } if OLD_MAC.load(Ordering::Relaxed) && name.contains('/') => {
            ok(Response::Icon { scene: views::icon("tool") })
        }
        Request::Icon { name } => ok(Response::Icon { scene: views::icon(&name) }),
        Request::ViewInput { view, input, text, cursor: _, seq, reset, event } => {
            let edit = views::Edit { input: &input, text: &text, seq, reset, event };
            match w.views.input(conn, view, edit) {
                Ok(frames) => {
                    w.send_to_conn(conn, frames);
                    ok(Response::Done)
                }
                Err(e) => err(&e),
            }
        }
        Request::ListRows { view, list, keys } => match w.views.list_rows(conn, view, &list, &keys)
        {
            Ok(frames) => {
                w.send_to_conn(conn, frames);
                ok(Response::Done)
            }
            Err(e) => err(&e),
        },
        Request::ViewCommand { view, command } => match w.views.command(conn, view, &command) {
            Ok(frames) => {
                w.send_to_conn(conn, frames);
                ok(Response::Done)
            }
            Err(e) => err(&e),
        },
        Request::TerminalScreen { view, process } => match w.views.terminal(conn, view, &process) {
            Ok(response) => ok(response),
            Err(e) => err(&e),
        },
        Request::FileLines { view, file, start, count } => {
            match w.views.file_lines(conn, view, file, start, count) {
                Ok(response) => ok(response),
                Err(e) => err(&e),
            }
        }
        Request::ViewKey { view, key } if desktop::on() => match w.views.view_key(conn, view, &key)
        {
            Ok(frames) => {
                w.send_to_conn(conn, frames);
                ok(Response::Done)
            }
            Err(e) => err(&e),
        },
        Request::FocusView { .. } | Request::ViewKeybindings { .. } if desktop::on() => {
            ok(Response::Done)
        }
        Request::Hello { .. } => err("Already said hello"),
        Request::TerminalCreate { create, .. } if TERMINALS.load(Ordering::Relaxed) => {
            let next = w.created.len() + 1;
            let id = w.created.entry(create).or_insert_with(|| format!("fake-{next}")).clone();
            eprintln!("conn {conn}: opened terminal {id}");
            ok(Response::TerminalCreated { reference: format!("terminal:{id}") })
        }
        // At a glance's Mark seen, as a current Mac takes it from any client.
        Request::MarkSeen { thread } => {
            if !w.threads.contains_key(&thread) {
                return err("No such thread");
            }
            w.see(&thread);
            ok(Response::Done)
        }
        // It grants no features (a Mac from before them), so nobody asks.
        Request::ViewKey { .. }
        | Request::FocusView { .. }
        | Request::ViewKeybindings { .. }
        | Request::TerminalCreate { .. }
        | Request::TerminalAttach { .. }
        | Request::TerminalDetach { .. }
        | Request::TerminalAck { .. }
        | Request::TerminalSize { .. }
        | Request::TerminalKey { .. }
        | Request::TerminalText { .. }
        | Request::TerminalPaste { .. }
        | Request::TerminalClose { .. }
        | Request::TerminalMouse { .. }
        | Request::ViewHover { .. }
        | Request::ViewSlide { .. }
        | Request::ViewSplit { .. }
        | Request::ViewDrop { .. }
        | Request::ViewInputKey { .. }
        | Request::MoveThreadToFolder { .. }
        | Request::AnswerSecret { .. }
        | Request::Hal { .. }
        | Request::PaneResult { .. }
        | Request::ThreadMessageResult { .. }
        | Request::ThreadOp { .. }
        | Request::Document { .. }
        | Request::Commands { .. }
        | Request::SearchFiles { .. }
        | Request::AnswerApproval { .. }
        | Request::NotificationAction { .. }
        | Request::AddProject { .. }
        | Request::RemoveProject { .. }
        | Request::Unknown => err("This Mac doesn't know that request"),
    }
}

fn models() -> Vec<Model> {
    let model = |value: &str, name: &str, provider: &str, efforts: &[&str], default: bool| Model {
        value: value.into(),
        display_name: name.into(),
        description: format!("{name} from {provider}"),
        provider: provider.into(),
        effort_levels: efforts.iter().map(|e| (*e).to_owned()).collect(),
        default,
        icon: None,
        group: None,
        modes: Vec::new(),
    };
    vec![
        model(
            "hal.claude:opus",
            "Opus 5.5",
            "Claude Code",
            &["low", "medium", "high", "xhigh", "max"],
            true,
        ),
        model("hal.claude:sonnet", "Sonnet 5.5", "Claude Code", &["low", "medium", "high"], false),
        model("hal.claude:haiku", "Haiku 5.5", "Claude Code", &[], false),
        // Only the Local account offers it, and it goes by its id.
        model("hal.claude:qwen3:8b", "qwen3:8b", "Claude Code", &[], false),
        Model {
            icon: Some("terminal".into()),
            ..model("hal.codex:gpt", "GPT-5.5", "Codex", &["low", "medium", "high"], false)
        },
        // A plugin provider with its own icon (`register-icon`).
        Model {
            icon: Some("hal.pi/pi".into()),
            ..model("hal.pi:openrouter/kimi", "Kimi K3", "Pi", &[], false)
        },
    ]
}

/// Claude's accounts: Personal, the default, with Anthropic's models, and
/// Local, on a local endpoint with a model of its own.
fn accounts() -> Vec<proto::Account> {
    let account = |id: &str, name: &str, models: &[&str]| proto::Account {
        id: id.into(),
        name: name.into(),
        initials: name[..1].into(),
        models: models.iter().map(|m| format!("hal.claude:{m}")).collect(),
    };
    vec![
        account("personal", "Personal", &["opus", "sonnet", "haiku"]),
        account("local", "Local", &["qwen3:8b"]),
    ]
}

/// Put `thread` on model `m`, at `effort` if it takes it, else keeping its
/// own if it takes that, else high (or the model's top level), as the Mac
/// pins it. A Claude thread stays on its account, else the default; another
/// provider's has none.
fn set_model(thread: &mut ThreadSummary, m: &Model, effort: Option<&str>) {
    let levels = &m.effort_levels;
    let takes = |e: &&str| levels.iter().any(|l| l == e);
    let effort = effort
        .filter(takes)
        .or(thread.effort.as_deref().filter(takes))
        .or(levels.iter().any(|l| l == "high").then_some("high"))
        .or(levels.last().map(String::as_str))
        .map(str::to_owned);
    thread.model = Some(m.value.clone());
    thread.model_id = Some(m.value.clone());
    thread.provider = Some(m.provider.clone());
    thread.model_name = Some(m.display_name.clone());
    thread.effort_levels = levels.clone();
    thread.effort = effort;
    let claude = m.value.starts_with("hal.claude:");
    thread.account =
        claude.then(|| thread.account.take().or(accounts().into_iter().next())).flatten();
}

/// A 200k context window `total` tokens full, split as Claude Code reports it.
fn context(total: u64) -> ContextUsage {
    const MAX: u64 = 200_000;
    const BUFFER: u64 = 33_000;
    let total = total.min(MAX - BUFFER);
    let fixed =
        [("system_prompt", "System prompt", 3_100), ("system_tools", "System tools", 11_400)];
    let fixed_sum: u64 = fixed.iter().map(|(_, _, t)| t).sum();
    let messages = total.saturating_sub(fixed_sum);
    let slice = |id: &str, name: &str, tokens: u64, kind| ContextSlice {
        id: id.into(),
        name: name.into(),
        tokens,
        kind,
    };
    let mut slices: Vec<ContextSlice> =
        fixed.iter().map(|(id, name, t)| slice(id, name, *t, ContextKind::Used)).collect();
    slices.push(slice("messages", "Messages", messages, ContextKind::Used));
    slices.push(slice("autocompact_buffer", "Autocompact buffer", BUFFER, ContextKind::Buffer));
    slices.push(slice(
        "free_space",
        "Free space",
        MAX - BUFFER - total.max(fixed_sum),
        ContextKind::Free,
    ));
    let part =
        |name: &str, share: u64| ContextPart { name: name.into(), tokens: messages * share / 100 };
    ContextUsage {
        total_tokens: total.max(fixed_sum),
        max_tokens: MAX,
        auto_compact_at: Some(MAX - BUFFER),
        slices,
        message_parts: vec![
            part("Tool results", 58),
            part("Tool calls", 17),
            part("Assistant messages", 15),
            part("User messages", 10),
        ],
    }
}

/// Stream a made-up reply into `thread`, a few words at a time, then end the
/// turn and notify.
/// The pause between streamed chunks (`--chunk-ms`): longer makes a turn
/// easier to catch running.
static CHUNK_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(60);

/// `--late-catalog`: seconds after each hello before the catalog arrives.
static LATE_CATALOG: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// `--terminals`: grant the desktop and terminal features, and open terminals.
/// `--old-mac`: no `projectless` feature and no "No project" group.
static OLD_MAC: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static TERMINALS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The run `--terminals` says it's in.
const FAKE_BOOT: &str = "fake-boot-1";

/// How a reply to a prompt with "ask me" in it ends.
const QUESTION: &str = "Should I merge it?";

fn stream_reply(world: Shared, thread: String, prompt: String) {
    let control = {
        let mut w = lock(&world);
        let hold = w.hold_threads.contains(&thread);
        let abandon_at = (hold && w.conns.is_empty()).then(|| Instant::now() + w.abandon_grace);
        let control = Arc::new(StreamControl::new(hold, abandon_at));
        w.streams.insert(thread.clone(), control.clone());
        let t = w.thread_mut(&thread);
        t.status = ThreadStatus::Running;
        // A new turn answers the question the last one asked.
        t.asked = None;
        t.started = true;
        w.tell_thread(&thread);
        control
    };
    std::thread::spawn(move || {
        // "ask me" in the prompt: the turn ends on a question.
        let asks = prompt.to_lowercase().contains("ask me");
        let ending = if asks { QUESTION } else { "Done, and **all tests pass**." };
        let reply = format!(
            "You said: *{prompt}*\n\nHere's what I'd do:\n\n1. Read the code\n2. Make the change\n3. Run `cargo test`\n\n```kotlin\nfun main() = println(\"streamed\")\n```\n\n{ending}"
        );
        let id = lock(&world).push_and_tell(
            &thread,
            ItemKind::Assistant { text: String::new(), streaming: true, images: vec![] },
        );
        let words: Vec<&str> = reply.split_inclusive(' ').collect();
        let total = words.chunks(2).len();
        let mut text = String::new();
        let mut stopped = false;
        for (i, chunk) in words.chunks(2).enumerate() {
            let delay = Duration::from_millis(CHUNK_MS.load(Ordering::Relaxed));
            if control.wait_chunk(delay) {
                stopped = true;
                break;
            }
            if control.held && i + 1 == total && control.wait_release() {
                stopped = true;
                break;
            }
            text.extend(chunk.iter().copied());
            let mut w = lock(&world);
            // Archived meanwhile: its turn ended with it.
            let Some(items) = w.items.get_mut(&thread) else { return };
            let Some(ix) = items.iter().position(|i| i.id == id) else { return };
            items[ix].kind =
                ItemKind::Assistant { text: text.clone(), streaming: true, images: vec![] };
            w.tell_items(&thread, &[ix]);
        }
        let mut w = lock(&world);
        // Archived (stopping it): nothing left to finish.
        let Some(items) = w.items.get_mut(&thread) else { return };
        if let Some(ix) = items.iter().position(|i| i.id == id) {
            items[ix].kind = ItemKind::Assistant { text, streaming: false, images: vec![] };
            w.tell_items(&thread, &[ix]);
        }
        if !stopped {
            w.push_and_tell(
                &thread,
                ItemKind::Tool(tool(
                    "Bash",
                    "cargo test",
                    r#"{"command":"cargo test"}"#,
                    "test result: ok. 22 passed; 0 failed",
                )),
            );
        }
        let subtype = if stopped { "interrupted" } else { "success" };
        w.push_and_tell(
            &thread,
            // As the host reports a user's stop: not an error.
            ItemKind::TurnEnd {
                error: false,
                subtype: subtype.into(),
                duration_ms: Some(3_200),
                cost_usd: Some(0.04),
            },
        );
        w.streams.remove(&thread);
        let t = w.thread_mut(&thread);
        t.status = ThreadStatus::Idle;
        t.unseen = true;
        let asked = asks && !stopped;
        t.asked = asked.then_some(id);
        // Each turn fills the window a little more.
        let before = t.context.as_ref().map_or(14_500, |c| c.total_tokens);
        t.context = Some(context(before + 2_400));
        w.tell_thread(&thread);
        if asked {
            w.notify(&thread, NotificationKind::Asked, QUESTION);
        } else {
            let kind = if stopped { NotificationKind::Failed } else { NotificationKind::Finished };
            w.notify(&thread, kind, "Done, and all tests pass.");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http_exchange(world: &Shared, request: &[u8]) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let w = world.clone();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            release_http(stream, &w, 1).expect("release_http");
        });
        let mut client = TcpStream::connect(addr).expect("connect");
        client.write_all(request).expect("write");
        client.shutdown(std::net::Shutdown::Write).expect("shutdown");
        let mut response = String::new();
        client.read_to_string(&mut response).expect("read");
        server.join().expect("server");
        response
    }

    fn wait_idle(world: &Shared, thread: &str, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            let w = lock(world);
            if w.threads[thread].status == ThreadStatus::Idle && !w.streams.contains_key(thread) {
                return true;
            }
            drop(w);
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn dummy_conn() -> Conn {
        let (tx, _rx) = mpsc::channel();
        Conn { tx, mode: Mode::Full, open: HashSet::new(), archive: true, rich: false }
    }

    #[test]
    fn parse_release_path_matches_all_and_single_thread() {
        assert_eq!(parse_release_path(b"POST /release HTTP/1.1\r\n\r\n"), Some(None));
        assert_eq!(parse_release_path(b"POST /release HTTP/1.0\r\n\r\n"), Some(None));
        assert_eq!(
            parse_release_path(b"POST /release/t-backoff HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"),
            Some(Some("t-backoff"))
        );
        assert_eq!(parse_release_path(b"GET /release HTTP/1.1\r\n\r\n"), None);
        assert_eq!(parse_release_path(b"POST /release/ HTTP/1.1\r\n\r\n"), None);
        assert_eq!(parse_release_path(b"POST /release/a/b HTTP/1.1\r\n\r\n"), None);
        assert_eq!(parse_release_path(b"POST /other HTTP/1.1\r\n\r\n"), None);
        // Incomplete or malformed request lines and bad HTTP versions are rejected.
        assert_eq!(parse_release_path(b"POST /release HTTP/1.1"), None);
        assert_eq!(parse_release_path(b"POST /release\r\n\r\n"), None);
        assert_eq!(parse_release_path(b"POST /release HTTP/1.\r\n\r\n"), None);
        assert_eq!(parse_release_path(b"POST /release HTTP/1.2\r\n\r\n"), None);
        assert_eq!(parse_release_path(b"POST /release HTTP/1.1 extra\r\n\r\n"), None);
    }

    #[test]
    fn started_threads_change_provider_only_as_a_confirmed_handover_while_idle() {
        let world: Shared = Arc::new(Mutex::new(World::new("code".into())));
        let set = |thread: &str, model: &str, handover: bool| {
            let request = Request::SetModel {
                thread: thread.into(),
                model: model.into(),
                effort: None,
                handover,
                account: None,
            };
            match request_ready(&world, 1, request).0 {
                ReplyResult::Ok(_) => Ok(()),
                ReplyResult::Error(e) => Err(e),
            }
        };
        {
            let w = lock(&world);
            let t = &w.threads["t-hal"];
            assert!(t.started);
            assert_eq!(t.provider.as_deref(), Some("Claude Code"));
        }
        // The same provider needs no handover.
        assert_eq!(set("t-hal", "hal.claude:sonnet", false), Ok(()));
        // Another one: refused unconfirmed, and while it runs.
        assert!(set("t-hal", "hal.codex:gpt", false).unwrap_err().contains("Hand it over"));
        lock(&world).thread_mut("t-hal").status = ThreadStatus::Running;
        assert!(set("t-hal", "hal.codex:gpt", true).unwrap_err().contains("busy"));
        lock(&world).thread_mut("t-hal").status = ThreadStatus::Idle;
        assert_eq!(set("t-hal", "hal.codex:gpt", true), Ok(()));
        let w = lock(&world);
        let t = &w.threads["t-hal"];
        assert_eq!(t.provider.as_deref(), Some("Codex"));
        assert!(!t.started, "the next message starts a new session");
        let notice = w.items["t-hal"].last().unwrap();
        assert!(
            matches!(&notice.kind, ItemKind::Notice { text, divider: true, .. } if text.starts_with("Handed over")),
            "{notice:?}"
        );
    }

    #[test]
    fn held_stream_waits_for_release_and_finishes() {
        let control = Arc::new(StreamControl::new(true, None));
        let worker = control.clone();
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let stopped = worker.wait_release();
            let _ = tx.send(stopped);
        });
        assert!(control.wait_until_holding(Duration::from_secs(1)));
        assert!(rx.try_recv().is_err());
        assert!(control.release());
        // A second release on the same hold reports nothing left to release.
        assert!(!control.release());
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)), Ok(false));
        handle.join().expect("join");
    }

    #[test]
    fn held_stream_unblocks_immediately_on_stop() {
        let control = Arc::new(StreamControl::new(true, None));
        let worker = control.clone();
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let stopped = worker.wait_release();
            let _ = tx.send(stopped);
        });
        control.stop();
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)), Ok(true));
        handle.join().expect("join");
    }

    #[test]
    fn wait_chunk_skips_delay_when_released_on_held_stream() {
        let control = StreamControl::new(true, None);
        assert!(control.release());
        let start = Instant::now();
        assert!(!control.wait_chunk(Duration::from_secs(5)));
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn release_http_only_succeeds_for_active_configured_holds_and_complete_headers() {
        let world = Arc::new(Mutex::new(World::new("code".into())));
        // Unheld running stream: 409 Conflict, count 0.
        lock(&world).streams.insert("t-site".into(), Arc::new(StreamControl::new(false, None)));
        let resp = http_exchange(&world, b"POST /release/t-site HTTP/1.1\r\n\r\n");
        assert!(resp.starts_with("HTTP/1.1 409 Conflict\r\n"), "{resp}");
        assert!(resp.ends_with("\r\n\r\n0\n"), "{resp}");

        // Held running stream, but incomplete request (no CRLFCRLF): 400 and still held.
        let held = Arc::new(StreamControl::new(true, None));
        lock(&world).streams.insert("t-backoff".into(), held.clone());
        let resp = http_exchange(&world, b"POST /release/t-backoff HTTP/1.1\r\n");
        assert!(resp.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{resp}");

        // Bad HTTP version (HTTP/1.): 404 and still held.
        let resp = http_exchange(&world, b"POST /release/t-backoff HTTP/1.\r\n\r\n");
        assert!(resp.starts_with("HTTP/1.1 404 Not Found\r\n"), "{resp}");

        // Valid request releases the active hold: 200 OK, count 1.
        let resp = http_exchange(&world, b"POST /release/t-backoff HTTP/1.1\r\n\r\n");
        assert!(resp.starts_with("HTTP/1.1 200 OK\r\n"), "{resp}");
        assert!(resp.ends_with("\r\n\r\n1\n"), "{resp}");

        // Repeating it after release finds no active hold: 409 Conflict, count 0.
        let resp = http_exchange(&world, b"POST /release/t-backoff HTTP/1.1\r\n\r\n");
        assert!(resp.starts_with("HTTP/1.1 409 Conflict\r\n"), "{resp}");
        assert!(resp.ends_with("\r\n\r\n0\n"), "{resp}");
    }

    #[test]
    fn connected_client_keeps_hold_indefinitely() {
        CHUNK_MS.store(0, Ordering::Relaxed);
        let mut w = World::new("code".into());
        w.hold_threads.insert("t-backoff".into());
        w.abandon_grace = Duration::from_secs(60);
        w.conn_opened(1, dummy_conn());
        let world = Arc::new(Mutex::new(w));
        stream_reply(world.clone(), "t-backoff".into(), "connected test".into());
        let control = lock(&world).streams["t-backoff"].clone();
        assert!(control.wait_until_holding(Duration::from_secs(2)));
        {
            let w = lock(&world);
            assert_eq!(w.threads["t-backoff"].status, ThreadStatus::Running);
            let s = control.state.lock().unwrap_or_else(PoisonError::into_inner);
            assert!(s.holding);
            assert!(s.abandon_at.is_none(), "connected client must not arm abandon deadline");
        }
        let resp = http_exchange(&world, b"POST /release/t-backoff HTTP/1.1\r\n\r\n");
        assert!(resp.starts_with("HTTP/1.1 200 OK\r\n"), "{resp}");
        assert!(resp.ends_with("\r\n\r\n1\n"), "{resp}");
        assert!(wait_idle(&world, "t-backoff", Duration::from_secs(2)));
    }

    #[test]
    fn reconnect_within_grace_period_keeps_hold() {
        CHUNK_MS.store(0, Ordering::Relaxed);
        let mut w = World::new("code".into());
        w.hold_threads.insert("t-backoff".into());
        w.abandon_grace = Duration::from_secs(60);
        w.conn_opened(1, dummy_conn());
        let world = Arc::new(Mutex::new(w));
        stream_reply(world.clone(), "t-backoff".into(), "reconnect test".into());
        let control = lock(&world).streams["t-backoff"].clone();
        assert!(control.wait_until_holding(Duration::from_secs(2)));
        // Transient disconnect arms the grace deadline while keeping the hold.
        lock(&world).conn_closed(1);
        {
            let s = control.state.lock().unwrap_or_else(PoisonError::into_inner);
            assert!(s.holding);
            assert!(s.abandon_at.is_some());
        }
        // Reconnecting before the deadline cancels it and keeps the hold active.
        lock(&world).conn_opened(2, dummy_conn());
        {
            let w = lock(&world);
            assert_eq!(w.threads["t-backoff"].status, ThreadStatus::Running);
            let s = control.state.lock().unwrap_or_else(PoisonError::into_inner);
            assert!(s.holding);
            assert!(s.abandon_at.is_none());
        }
        let resp = http_exchange(&world, b"POST /release/t-backoff HTTP/1.1\r\n\r\n");
        assert!(resp.starts_with("HTTP/1.1 200 OK\r\n"), "{resp}");
        assert!(resp.ends_with("\r\n\r\n1\n"), "{resp}");
        assert!(wait_idle(&world, "t-backoff", Duration::from_secs(2)));
    }

    #[test]
    fn nobody_reconnecting_within_grace_releases_hold_and_thread_goes_idle() {
        CHUNK_MS.store(0, Ordering::Relaxed);
        let mut w = World::new("code".into());
        w.hold_threads.insert("t-backoff".into());
        w.abandon_grace = Duration::from_secs(60);
        w.conn_opened(1, dummy_conn());
        let world = Arc::new(Mutex::new(w));
        stream_reply(world.clone(), "t-backoff".into(), "abandon test".into());
        let control = lock(&world).streams["t-backoff"].clone();
        assert!(control.wait_until_holding(Duration::from_secs(2)));
        // Disconnect arms the grace deadline; the hold stays Running until it elapses.
        lock(&world).conn_closed(1);
        {
            let w = lock(&world);
            assert_eq!(w.threads["t-backoff"].status, ThreadStatus::Running);
            let s = control.state.lock().unwrap_or_else(PoisonError::into_inner);
            assert!(s.holding);
            assert!(s.abandon_at.is_some());
        }
        // Expire the grace deadline deterministically: the hold ends and goes Idle.
        control.set_abandon(Some(Instant::now()));
        assert!(wait_idle(&world, "t-backoff", Duration::from_secs(2)));
        let resp = http_exchange(&world, b"POST /release/t-backoff HTTP/1.1\r\n\r\n");
        assert!(resp.starts_with("HTTP/1.1 409 Conflict\r\n"), "{resp}");
        assert!(resp.ends_with("\r\n\r\n0\n"), "{resp}");
    }

    #[test]
    fn the_archive_keeps_generations_and_asks_before_stopping() {
        let world: Shared = Arc::new(Mutex::new(World::new("code".into())));
        let (tx, rx) = mpsc::channel();
        let (plain_tx, plain_rx) = mpsc::channel();
        {
            let mut w = lock(&world);
            let open = HashSet::new();
            w.conns.insert(1, Conn { tx, mode: Mode::Full, open, archive: true, rich: false });
            let open = HashSet::new();
            let plain = Conn { tx: plain_tx, mode: Mode::Full, open, archive: false, rich: false };
            w.conns.insert(2, plain);
        }
        let ask = |conn, request| match request_ready(&world, conn, request).0 {
            ReplyResult::Ok(response) => Ok(response),
            ReplyResult::Error(reason) => Err(reason),
        };
        let page = |project: Option<&str>, limit| match ask(
            1,
            Request::Archived {
                query: None,
                project: project.map(Into::into),
                limit,
                offset: None,
                families: false,
                under: None,
            },
        ) {
            Ok(Response::Archived { threads, has_more, .. }) => (threads, has_more),
            other => panic!("{other:?}"),
        };
        // Newest first, one a page.
        let (first, more) = page(None, Some(1));
        assert!(more);
        assert_eq!(first[0].id, "t-old-icons");
        let (site, _) = page(Some("/Users/demo/website"), None);
        assert_eq!(site[0].id, "t-old-nav");
        assert!(site.iter().all(|t| t.project == "/Users/demo/website"));
        // By conversation: what's under a live thread is apart, and a search
        // brings the threads its matches are under.
        let families = |query: Option<&str>, under: Option<&str>| match ask(
            1,
            Request::Archived {
                query: query.map(Into::into),
                project: Some("/Users/demo/website".into()),
                limit: None,
                offset: None,
                families: true,
                under: under.map(Into::into),
            },
        ) {
            Ok(Response::Archived { threads, total, under, .. }) => {
                (threads.into_iter().map(|t| t.id).collect::<Vec<_>>(), total, under)
            }
            other => panic!("{other:?}"),
        };
        let (_, total, under) = families(None, None);
        assert_eq!(total, Some(4));
        let below = proto::ArchivedUnder { thread: "t-site".into(), conversations: 2, threads: 3 };
        assert_eq!(under, [below]);
        let (ids, total, _) = families(None, Some("t-site"));
        assert_eq!(ids, ["t-old-w-icons", "t-old-w-page", "t-old-w-review"]);
        assert_eq!(total, Some(2));
        let (ids, ..) = families(Some("queue"), None);
        assert_eq!(ids, ["t-old-shard", "t-old-shard-b"]);
        // Its prompt reads as denied.
        let generation = first[0].archive_gen.unwrap();
        let open = Request::OpenArchived {
            thread: "t-old-icons".into(),
            archive_gen: generation,
            last: 50,
        };
        let Ok(Response::Transcript(t)) = ask(1, open.clone()) else { panic!() };
        assert!(t.items.iter().all(|i| !matches!(&i.kind,
            ItemKind::Tool(tool) if matches!(tool.permission, Some(Permission::Pending { .. })))));
        assert!(ask(2, open).is_err(), "only for a connection that asked");

        // Waiting on the user: archived only when forced.
        let archive = |force| Request::ArchiveThread { thread: "t-dark".into(), force };
        assert_eq!(ask(1, archive(false)), Err(proto::ARCHIVE_BUSY.into()));
        let Ok(Response::ArchiveResult { archived: true, archive_gen: Some(old) }) =
            ask(1, archive(true))
        else {
            panic!()
        };
        assert!(rx.try_iter().any(|text| text.contains("archived_changed")));
        assert!(!plain_rx.try_iter().any(|text| text.contains("archived_changed")));
        // Restored, then archived again: the old generation touches nothing.
        let restore = |g| Request::UnarchiveThread { thread: "t-dark".into(), archive_gen: g };
        assert_eq!(ask(1, restore(old)), Ok(Response::Done));
        assert!(lock(&world).threads.contains_key("t-dark"));
        let Ok(Response::ArchiveResult { archive_gen: Some(new), .. }) = ask(1, archive(false))
        else {
            panic!()
        };
        assert_ne!(old, new);
        let delete = |g| Request::DeleteArchivedThread { thread: "t-dark".into(), archive_gen: g };
        assert!(ask(1, delete(old)).is_err());
        assert!(ask(1, restore(old)).is_err());
        // Never a live thread.
        let live = Request::DeleteArchivedThread { thread: "t-site".into(), archive_gen: 1 };
        assert!(ask(1, live).is_err());
        assert!(lock(&world).threads.contains_key("t-site"));
        assert_eq!(ask(1, delete(new)), Ok(Response::Done));
        assert!(page(None, None).0.iter().all(|t| t.id != "t-dark"));

        // An untouched thread is dropped: nothing to undo.
        lock(&world).add_thread("t-empty", "/Users/demo/website", "New", None, None);
        let empty = Request::ArchiveThread { thread: "t-empty".into(), force: false };
        assert_eq!(
            ask(1, empty),
            Ok(Response::ArchiveResult { archived: false, archive_gen: None })
        );
    }
}
