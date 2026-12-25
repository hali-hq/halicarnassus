//! Remote access: the API the mobile apps use to reach this Mac's projects
//! and threads (T-udio), and the Settings section that turns it on and pairs
//! phones (T-4th3, through `remote-*` host calls).
//!
//! The wire protocol is `hal_remote_proto`. The server listens on a Unix
//! socket in the data folder (or `127.0.0.1`, see [`Config`]); `tailscale
//! serve` passes HTTPS on our own port of the Mac's `*.ts.net` name on to
//! it, so only the tailnet reaches it, with a real certificate. The app
//! sets that entry up when remote access goes on, takes it down when it goes
//! off, and repairs it at launch.
//!
//! Connections live on threads of their own ([`server`]); what they ask
//! runs here, on the main thread, like any UI action. Off, nothing listens
//! and nothing here runs; on with no phone connected, state changes stop at
//! [`state_changed`]'s first line.

mod approvals;
mod archive;
pub(crate) mod closing;
pub(crate) mod convert;
mod devices;
mod hal;
mod lan;
mod mentions;
mod netwatch;
pub(crate) mod pairing;
pub(crate) mod projects;
mod rich;
mod server;
mod tailscale;
mod term_stream;
pub(crate) mod terminals;
mod thumbnail;

pub use hal::{pane_request, thread_message};

/// For `HAL_TERMINAL_DUMP`: each connection's terminal frames, parts and
/// bytes written so far.
pub fn terminal_counters(cx: &App) -> Vec<serde_json::Value> {
    use std::sync::atomic::Ordering;
    let Some(remote) = cx.try_global::<Remote>() else { return Vec::new() };
    remote
        .conns
        .iter()
        .map(|(conn, c)| {
            let n = &c.out.terminals.counters;
            serde_json::json!({
                "conn": conn,
                "frames": n.frames.load(Ordering::Relaxed),
                "parts": n.parts.load(Ordering::Relaxed),
                "bytes": n.bytes.load(Ordering::Relaxed),
            })
        })
        .collect()
}
#[cfg(test)]
mod approvals_tests;
#[cfg(test)]
mod completion_tests;
#[cfg(test)]
mod documents_tests;
#[cfg(test)]
mod folder_gone_tests;
#[cfg(test)]
mod projectless_tests;
#[cfg(test)]
mod projects_tests;
#[cfg(test)]
mod roles_tests;
#[cfg(test)]
mod secret_tests;
#[cfg(test)]
mod terminals_bench;
#[cfg(test)]
mod thread_op_tests;
mod view_nodes;
mod view_pace;
pub mod views;
#[cfg(test)]
mod worktree_tests;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, OnceLock},
    time::{Duration, Instant},
};

use base64::Engine as _;
use futures::{StreamExt as _, channel::mpsc};
use gpui::{App, AsyncApp, Global};
use hal_remote_proto::{self as proto, Mode, Request, Response, ServerMessage};

use self::{
    convert::Images,
    server::{Inbound, Listen, Outbox, PathSecret, Probe, Server, Shared},
    tailscale::ServeAt,
};
use crate::{
    app_state::{self, AppEvent},
    attachments::Attachment,
    thread::{Envelope, ItemKind, PermissionState},
};

/// The HTTPS port `tailscale serve` takes for us on the Mac's tailnet name
/// (not 443, which the user may serve something else on).
const DEFAULT_PORT: u16 = 47443;
/// Where the TCP listener goes, when that's chosen over the Unix socket.
const DEFAULT_TCP_PORT: u16 = 47444;
/// Changes to threads go out at most this often: a streaming reply is one
/// message per this, not one per token.
const FLUSH_EVERY: Duration = Duration::from_millis(50);
/// Streaming item updates to phones go out at most this often; non-streaming
/// updates (including completion) and paired computers stay at [`FLUSH_EVERY`].
const PHONE_FLUSH_EVERY: Duration = Duration::from_millis(150);
/// Unsolicited plugin view refreshes to phones go out at most this often;
/// direct user view interactions and paired computers stay at [`FLUSH_EVERY`].
const PHONE_VIEW_FLUSH_EVERY: Duration = Duration::from_millis(250);
/// How long what Tailscale said (and the Mac's local address) stays fresh
/// for Settings. Letting phones in has its own ([`server::LOGIN_FRESH`]).
const TAILSCALE_FRESH: Duration = Duration::from_secs(30);
/// The local-network listener's port, unless `remote_lan_port` says.
const DEFAULT_LAN_PORT: u16 = 47442;
/// How often Tailscale is looked at again while only notifications
/// connections come by its path ([`watch_every`]).
const NOTIFICATIONS_WATCH: Duration = Duration::from_secs(5 * 60);
/// The most items a transcript request returns.
const MAX_ITEMS: u32 = 500;
/// Uploads waiting to be sent, at most (the oldest go first).
const MAX_UPLOADS: usize = 32;
/// The largest image file sent to a phone.
const MAX_IMAGE: u64 = 16 << 20;

/// What the connections' threads share with this one.
static SHARED: LazyLock<Arc<Shared>> = LazyLock::new(|| {
    Arc::new(Shared {
        devices: devices::Store::new(private_dir().join("devices.json")),
        login: Mutex::default(),
        rechecking: Mutex::new(()),
        offer: Mutex::new(None),
        paths: Mutex::new(server::Paths::default()),
        plugins: Mutex::default(),
        catalog: Mutex::default(),
        computer_catalog: Mutex::default(),
        open: Arc::default(),
        unauthenticated_tailnet: Arc::default(),
        unauthenticated_lan: Arc::default(),
    })
});

/// This Mac's id (`Welcome::mac_id`, the link's `id=`, the Bonjour TXT):
/// 16 random lowercase hex digits, made once and kept in the private folder.
/// Not secret. Reads the disk: not on the main thread.
fn load_mac_id() -> String {
    let path = private_dir().join("mac-id");
    let ok =
        |id: &str| id.len() == 16 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if let Ok(id) = std::fs::read_to_string(&path)
        && ok(id.trim())
    {
        return id.trim().to_owned();
    }
    let id = devices::random_hex(8);
    if let Err(err) = crate::store::write_atomic(&path, id.as_bytes()) {
        log!("[remote] couldn't save this device's id: {err:#}");
    }
    id
}

/// Where to listen and how, from the settings (`remote_listen`,
/// `remote_port`, `remote_tcp_port`) or `HAL_REMOTE_TCP` (tests).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Config {
    listen: Choice,
    /// The HTTPS port on the tailnet name.
    port: u16,
    /// Set `tailscale serve` up and down, and check the Tailscale user.
    /// Off for `HAL_REMOTE_TCP`: a test instance mustn't touch the tailnet.
    tailscale: bool,
    /// No Tailscale path at all (`HAL_REMOTE_NO_TAILSCALE`, for test
    /// instances trying the local network alone).
    tailnet_off: bool,
}

/// Whether remote access uses Tailscale here: not on a test instance
/// (`HAL_REMOTE_TCP`, `HAL_REMOTE_NO_TAILSCALE`).
pub fn uses_tailscale() -> bool {
    Config::current().tailscale
}

/// A test instance's listener port: `HAL_REMOTE_TCP` itself, nothing else
/// (settings or the other dev hooks never make one). The pairing link and
/// the welcome offer it as the local-network path as well as the Tailscale
/// one, since an emulator or a test client isn't on a tailnet and would
/// never dial the `ts=` address; and only a test instance logs the link.
fn test_port() -> Option<u16> {
    crate::dev::remote_tcp_port()
}

/// How the Tailscale path listens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    /// The Unix socket, unless `tailscale serve` can't reach it (Tailscale's
    /// sandboxed Mac app: a probe through it gets a 502); then a free
    /// localhost port behind a secret prefix ([`Remote::tcp_fallback`]).
    Auto,
    /// The socket only (`remote_listen: "unix"`).
    Unix,
    /// `127.0.0.1:<port>` behind a secret prefix (`remote_listen: "tcp"`).
    Tcp(u16),
    /// A test instance's `HAL_REMOTE_TCP` port: no prefix, no Tailscale.
    Test(u16),
}

impl Choice {
    /// The listener to start now; a new secret each time. Windows always
    /// gets the port: Tailscale can't pass connections to a socket there.
    fn listener(self, tcp_fallback: bool) -> Listen {
        let tcp = |port| Listen::Tcp { port, prefix: Some(PathSecret::new()) };
        match self {
            Choice::Auto | Choice::Unix if cfg!(windows) => tcp(0),
            Choice::Auto if tcp_fallback => tcp(0),
            Choice::Auto | Choice::Unix => Listen::Unix(socket_path()),
            Choice::Tcp(port) => tcp(port),
            Choice::Test(port) => Listen::Tcp { port, prefix: None },
        }
    }
}

/// What `tailscale serve` passes connections on to, for a listener: holds
/// its secret prefix, so it's never logged or shown.
fn target_of(listen: &Listen) -> String {
    match listen {
        Listen::Unix(path) => format!("unix:{}", path.display()),
        Listen::Tcp { port, prefix } => match prefix {
            Some(prefix) => format!("http://127.0.0.1:{port}/{}", prefix.expose()),
            None => format!("http://127.0.0.1:{port}"),
        },
        Listen::Lan(addr) => format!("http://{addr}"),
    }
}

/// What `tailscale serve` should pass on to now (the running listener's
/// [`target_of`]), and the targets this app set before, kept in the private
/// folder: an entry left by an earlier listener, run or build is ours to
/// replace ([`ServeAt::Stale`]), anyone else's is left alone.
/// Holds secrets: no `Debug`, never logged.
#[derive(Clone, Default)]
struct Targets {
    current: Option<String>,
    earlier: Vec<String>,
}

static TARGETS: LazyLock<Mutex<Targets>> = LazyLock::new(Mutex::default);

/// How many earlier targets are kept.
const MAX_EARLIER: usize = 8;

fn targets() -> Targets {
    TARGETS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn targets_path() -> PathBuf {
    private_dir().join("serve-targets.json")
}

/// Read the earlier targets. The socket's is always ours (it's what every
/// build before this one set up). Reads the disk: not on the main thread.
fn load_targets() {
    let mut earlier: Vec<String> = std::fs::read(targets_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let socket = target_of(&Listen::Unix(socket_path()));
    if !earlier.contains(&socket) {
        earlier.push(socket);
    }
    TARGETS.lock().unwrap_or_else(|e| e.into_inner()).earlier = earlier;
}

/// Remember `target` as ours (before `tailscale serve` is told it, so a
/// crash in between still knows it), and save the list. Writes the disk:
/// not on the main thread.
fn remember_target(target: &str) {
    let earlier = {
        let mut targets = TARGETS.lock().unwrap_or_else(|e| e.into_inner());
        targets.earlier.retain(|old| old != target);
        targets.earlier.push(target.to_owned());
        // The oldest go first, never the socket's (every earlier build's).
        let socket = target_of(&Listen::Unix(socket_path()));
        while targets.earlier.len() > MAX_EARLIER {
            let Some(at) = targets.earlier.iter().position(|old| *old != socket) else { break };
            targets.earlier.remove(at);
        }
        targets.earlier.clone()
    };
    // Readable by the user alone, like the paired phones: it holds secrets.
    let saved = serde_json::to_string(&earlier)
        .map_err(|err| err.to_string())
        .and_then(|json| devices::save(&targets_path(), &json).map_err(|err| err.to_string()));
    if let Err(err) = saved {
        log!("[remote] couldn't keep which `tailscale serve` entries are ours: {err}");
    }
}

impl Config {
    fn current() -> Self {
        if let Some(port) = crate::dev::remote_tcp_port() {
            return Config {
                listen: Choice::Test(port),
                port,
                tailscale: false,
                tailnet_off: false,
            };
        }
        let (listen, port, tcp_port) =
            crate::settings::get(|s| (s.remote_listen.clone(), s.remote_port, s.remote_tcp_port));
        let listen = match listen.as_deref() {
            Some("tcp") => Choice::Tcp(tcp_port.unwrap_or(DEFAULT_TCP_PORT)),
            Some("unix") => Choice::Unix,
            _ => Choice::Auto,
        };
        Config {
            listen,
            port: port.unwrap_or(DEFAULT_PORT),
            tailscale: !crate::dev::remote_no_tailscale(),
            tailnet_off: crate::dev::remote_no_tailscale(),
        }
    }

    /// Where the local-network listener binds, when it's turned on
    /// (`remote_lan`): every interface on `remote_lan_port`, or loopback for
    /// a test instance (`HAL_REMOTE_LAN_LOOPBACK`, which no firewall asks
    /// about).
    fn lan() -> Option<std::net::SocketAddr> {
        let (on, port) = crate::settings::get(|s| (s.remote_lan, s.remote_lan_port));
        let port = port.unwrap_or(DEFAULT_LAN_PORT);
        let ip: std::net::IpAddr = if crate::dev::remote_lan_loopback() {
            std::net::Ipv4Addr::LOCALHOST.into()
        } else {
            std::net::Ipv6Addr::UNSPECIFIED.into()
        };
        on.then_some(std::net::SocketAddr::new(ip, port))
    }
}

/// The Unix socket, in a folder of its own that only this user can enter
/// (`server::bind_unix` makes it so): `<data>/remote/`, unless that path is
/// too long for a socket; then one in the user's own temporary folder
/// (`$TMPDIR`, private on macOS), named after the data folder.
fn socket_path() -> PathBuf {
    let data = crate::store::data_dir();
    let preferred = data.join("remote").join("remote.sock");
    if preferred.as_os_str().len() <= 100 {
        return preferred;
    }
    let hash =
        data.as_os_str().as_encoded_bytes().iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
        });
    std::env::temp_dir().join(format!("hal-remote-{hash:016x}")).join("remote.sock")
}

pub(crate) use lan::Browser;
#[cfg(target_os = "macos")]
pub(crate) use lan::tailscale_up;

/// What this computer is called ("Ada's MacBook Pro", else its host
/// name): what it tells computers it pairs with. Runs `scutil` the first
/// time: not on the main thread ([`computer_name_if_known`] is for that).
pub(crate) fn computer_name() -> String {
    server::host_name()
}

/// [`computer_name`], if it was looked up already.
pub(crate) fn computer_name_if_known() -> Option<String> {
    server::host_name_if_known()
}

/// `<data>/remote/`: the paired phones' tokens (and the socket, when its
/// path fits there). Only the user can enter it.
pub(crate) fn private_dir() -> PathBuf {
    crate::store::data_dir().join("remote")
}

/// Write `data` to `path` in [`private_dir`], readable by the user alone
/// from the start, replacing what was there in one step. Blocks on the
/// disk: not on the main thread.
pub(crate) fn save_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    devices::save(path, data)
}

/// The host-internal folders plugins mustn't reach into (remote secrets, the
/// remote socket folder, and `plugin-cache`, whose precompiled native code is
/// deserialized into the host).
fn secret_dir_list(data_dir: &std::path::Path, socket: &std::path::Path) -> [Option<PathBuf>; 3] {
    [
        Some(data_dir.join("remote")),
        socket.parent().map(PathBuf::from),
        Some(crate::plugins::compile_cache::dir_in(data_dir)),
    ]
}

fn collect_secret_dirs(dirs: &[Option<PathBuf>]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for dir in dirs.iter().flatten() {
        if let Err(err) = server::ensure_private_dir(dir) {
            log!("[remote] {err}");
        }
        out.push(folded(dir));
        if let Ok(real) = dunce::canonicalize(dir) {
            out.push(folded(&real));
        }
    }
    out
}

/// The folders plugins mustn't reach into, made if they're missing (so they
/// resolve) and resolved once: as written, and through any symlinks.
fn secret_dirs() -> &'static [PathBuf] {
    static DIRS: OnceLock<Vec<PathBuf>> = OnceLock::new();
    DIRS.get_or_init(|| {
        let socket = socket_path();
        collect_secret_dirs(&secret_dir_list(&crate::store::data_dir(), &socket))
    })
}

/// Whether `path` is one plugins mustn't read or write: anything in the
/// folders that hold the paired phones' tokens, the remote socket, or the
/// compiled-plugin cache (`plugin-cache`). Fails closed: a path with `..` in
/// it, or one that can't be resolved, counts. Compared without regard to case,
/// as the Mac's disks are.
pub fn is_secret(path: &std::path::Path) -> bool {
    is_secret_in(path, secret_dirs())
}

/// For many files in `dir` (search results, as paths relative to it):
/// whether each is secret. Resolves `dir` once, then checks each by prefix
/// (lowercased), not by resolving it. A file in `dir` that's a symlink into
/// a secret folder isn't caught this way: search results only list files,
/// and reading one goes through [`is_secret`].
pub fn secrets_under(dir: &std::path::Path) -> impl Fn(&str) -> bool + use<> {
    secrets_under_in(dir, secret_dirs())
}

fn secrets_under_in<'d>(
    dir: &std::path::Path,
    dirs: &'d [PathBuf],
) -> impl Fn(&str) -> bool + use<'d> {
    let guard = may_hold_secrets_in(dir, dirs);
    let root = guard.then(|| resolve(dir)).flatten().map(|r| folded(&r));
    move |file: &str| {
        if !guard {
            return false;
        }
        let Some(root) = &root else { return true };
        let path = root.join(file.to_lowercase());
        file.contains("..") || dirs.iter().any(|secret| path.starts_with(secret))
    }
}

/// Whether anything under `dir` could be secret: it's in a secret folder,
/// or one is inside it.
fn may_hold_secrets_in(dir: &std::path::Path, dirs: &[PathBuf]) -> bool {
    let Some(resolved) = resolve(dir) else { return true };
    [folded(dir), folded(&resolved)]
        .iter()
        .any(|dir| dirs.iter().any(|secret| secret.starts_with(dir) || dir.starts_with(secret)))
}

fn is_secret_in(path: &std::path::Path, dirs: &[PathBuf]) -> bool {
    if path.components().any(|c| c == std::path::Component::ParentDir) {
        return true;
    }
    let Some(resolved) = resolve(path) else { return true };
    let candidates = [folded(path), folded(&resolved)];
    candidates.iter().any(|p| dirs.iter().any(|dir| p.starts_with(dir)))
}

/// A path lowercased, for comparing as a case-insensitive disk would.
fn folded(path: &std::path::Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().to_lowercase())
}

/// Where `path` leads: through symlinks, even to a file that isn't there
/// (yet), its nearest folder that is resolved and the rest as written.
/// `None` when that can't be worked out (a loop, a `..` past a missing
/// folder).
fn resolve(path: &std::path::Path) -> Option<PathBuf> {
    let mut path = path.to_path_buf();
    for _ in 0..16 {
        if let Ok(real) = dunce::canonicalize(&path) {
            return Some(real);
        }
        if let Ok(target) = std::fs::read_link(&path) {
            path = path.parent()?.join(target);
            continue;
        }
        let mut rest = Vec::new();
        let mut base = path.as_path();
        loop {
            if let Ok(real) = dunce::canonicalize(base) {
                let mut out = real;
                for part in rest.iter().rev() {
                    out.push(part);
                }
                return Some(out);
            }
            if std::fs::symlink_metadata(base).is_ok() {
                // There, but not resolvable (a dangling link on the way).
                return None;
            }
            rest.push(base.file_name()?.to_owned());
            base = base.parent()?;
        }
    }
    None
}

/// What a host call asks for (`Effect::Remote`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Enable(bool),
    /// Turn the local-network path on or off (`remote_lan`).
    EnableLan(bool),
    /// A phone was forgotten ([`revoke_device`]): drop its connections.
    Revoke(String),
    /// Set `tailscale serve` up again.
    SetupServe,
    /// Look at Tailscale again (Settings is showing stale news).
    Refresh,
    /// The user's answer to the prompt with this id ([`PairingInfo::Asking`]).
    AnswerPairing {
        request: String,
        allow: bool,
    },
    /// Put the pairing link on the clipboard, to take it off again once
    /// its code is gone.
    CopyLink,
    /// A new code is on offer ([`pair`]), or the last one was taken back
    /// ([`cancel_pairing`]): the old link comes off the clipboard.
    CodeChanged {
        offered: bool,
    },
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags for separate work under way, not one state"
)]
struct Remote {
    tx: mpsc::UnboundedSender<Inbound>,
    /// The Tailscale path's listener.
    server: Option<Server>,
    starting: bool,
    /// The local-network path, while it runs.
    lan: Option<LanPath>,
    lan_starting: bool,
    /// Why the local-network path isn't running, while it's on.
    lan_error: Option<String>,
    /// Why the last pairing didn't finish (not either path's doing).
    pair_error: Option<String>,
    /// The Mac's address on the local network, and when it was looked at.
    lan_addr: Option<std::net::IpAddr>,
    lan_checked: Option<Instant>,
    /// Looking at that address is under way (in the background).
    lan_looking: bool,
    /// Asked to look while one was under way: look again once it's done.
    lan_again: bool,
    /// Bonjour's trouble, while it's re-registering or gave up.
    bonjour_error: Option<String>,
    /// Which start of the local-network path this is, so an earlier
    /// advertisement's news is told apart.
    lan_generation: u64,
    /// A local-network listener being stopped (and its port let go of): a
    /// new one starts after it.
    lan_stopping: Option<gpui::Task<()>>,
    /// Why it isn't listening (or `tailscale serve` failed), while on.
    error: Option<String>,
    conns: BTreeMap<u64, Conn>,
    dirty: Dirty,
    /// What the full connections were told last.
    sent_projects: Vec<proto::Project>,
    sent_threads: HashMap<String, proto::ThreadSummary>,
    /// The [`app_state::AppState::archive_rev`] connections were last told
    /// of ([`archive::tell_changed`]).
    sent_archive_rev: u64,
    images: Images,
    /// The detail being fetched, written out once for its chunks.
    held_detail: Option<rich::HeldDetail>,
    /// Images uploaded and not sent yet: (upload id, device, the stored copy).
    uploads: VecDeque<(String, String, Attachment)>,
    tailscale: Ts,
    devices_loaded: bool,
    /// A rebuild of the catalogs is deferred to the end of this pass
    /// ([`published_changed`]).
    catalog_pending: bool,
    /// Where pairing a phone stands.
    pairing: pairing::Pairing,
    /// The last save of the paired phones failed: shown, and retried, until
    /// one works (turning remote access off and on doesn't clear it).
    save_failed: bool,
    saves_in_flight: usize,
    /// When a save last started.
    saved_at: Option<Instant>,
    /// The pairing link put on the clipboard, to take off with its code.
    copied_link: Option<clipboard::Copied>,
    /// Ops done lately (by device and op id) and their replies, so a retry
    /// gets the first reply rather than doing it again.
    ops: HashMap<(String, String), Op>,
    /// Looking at Tailscale this often while phones are connected by its
    /// path ([`watch_tailnet`]), and which start of that this is.
    watching_tailnet: Option<Duration>,
    watch_generation: u64,
    /// Hears the Mac's addresses change while remote access is on.
    netwatch: Option<netwatch::Watch>,
    /// `tailscale serve` couldn't reach the socket (a probe got a 502): the
    /// Tailscale path listens on localhost TCP for the rest of this run.
    tcp_fallback: bool,
    /// The listener ([`Server::generation`]) a probe through `tailscale
    /// serve` is done for (it answered, or the 502 was acted on).
    probed: Option<u64>,
    /// The listener a probe is under way for.
    probing: Option<u64>,
    /// What the last failed probe said, so it's logged once.
    probe_failed: Option<String>,
    /// Paired computers' `hal` commands running here, and replies sent back.
    hal: hal::Hal,
    /// Paired device ids that received an [`proto::Event::Notify`] for each
    /// thread (or [`approvals::PHONE_THREAD`] `""` for approval notices) and
    /// haven't had it withdrawn yet. Keyed by device id (not connection id) so
    /// a phone that reconnects after Doze still receives `WithdrawNotify`.
    notified: HashMap<String, HashSet<String>>,
    #[cfg(test)]
    test_input_age: Option<Duration>,
}

impl Remote {
    fn new(tx: mpsc::UnboundedSender<Inbound>) -> Self {
        Remote {
            tx,
            server: None,
            starting: false,
            lan: None,
            lan_starting: false,
            lan_error: None,
            pair_error: None,
            lan_addr: None,
            lan_checked: None,
            lan_looking: false,
            lan_again: false,
            bonjour_error: None,
            lan_generation: 0,
            lan_stopping: None,
            error: None,
            conns: BTreeMap::new(),
            dirty: Dirty::default(),
            sent_projects: Vec::new(),
            sent_threads: HashMap::new(),
            sent_archive_rev: 0,
            images: Images::default(),
            held_detail: None,
            uploads: VecDeque::new(),
            tailscale: Ts::default(),
            devices_loaded: false,
            catalog_pending: false,
            pairing: pairing::Pairing::default(),
            copied_link: None,
            save_failed: false,
            saves_in_flight: 0,
            saved_at: None,
            ops: HashMap::new(),
            watching_tailnet: None,
            watch_generation: 0,
            netwatch: None,
            tcp_fallback: false,
            probed: None,
            probing: None,
            probe_failed: None,
            hal: hal::Hal::default(),
            notified: HashMap::new(),
            #[cfg(test)]
            test_input_age: None,
        }
    }

    fn forget_notified_device(&mut self, device: &str) {
        self.notified.retain(|_, devices| {
            devices.remove(device);
            !devices.is_empty()
        });
    }
}

/// An op: when it came, and its reply (once there is one).
struct Op {
    at: Instant,
    reply: futures::future::Shared<futures::channel::oneshot::Receiver<Result<Response, String>>>,
}

impl Global for Remote {}

/// The local-network listener and its Bonjour advertisement.
struct LanPath {
    server: Server,
    port: u16,
    advertisement: Option<lan::Advertisement>,
}

/// What Tailscale said last, and what the app is doing with it.
#[derive(Default)]
struct Ts {
    /// `Err`: Tailscale isn't installed or didn't answer.
    status: Option<Result<tailscale::Status, String>>,
    serve: Option<ServeAt>,
    checked: Option<Instant>,
    checking: bool,
    /// Setting `serve` up or taking it down.
    busy: bool,
    /// Asked to look while a look or `busy` was under way: look again once
    /// it's done (`true`: repairing), so a change heard meanwhile isn't
    /// lost to that look's older answer.
    again: Option<bool>,
}

struct Conn {
    via: server::Via,
    device: String,
    mode: Mode,
    /// What its hello asked for and this Mac granted.
    granted: rich::Granted,
    out: Outbox,
    /// Threads it has open: the item revisions it was last sent.
    open: HashMap<String, Vec<u64>>,
    /// When this phone last received a streaming item delta.
    last_item_flush: Option<Instant>,
    /// When this phone last received a background view refresh.
    last_view_flush: Option<Instant>,
    /// A direct user view interaction happened since the last refresh.
    view_immediate: bool,
}

impl Conn {
    fn new(
        via: server::Via,
        device: String,
        mode: Mode,
        granted: rich::Granted,
        out: Outbox,
    ) -> Self {
        Self {
            via,
            device,
            mode,
            granted,
            out,
            open: HashMap::new(),
            last_item_flush: None,
            last_view_flush: None,
            view_immediate: false,
        }
    }
}

#[derive(Default)]
struct Dirty {
    list: bool,
    /// The render epoch moved (or a scene changed) while phones show
    /// plugin views: render those again.
    views: bool,
    threads: BTreeSet<String>,
    items: BTreeSet<String>,
    armed_at: Option<Instant>,
    generation: u64,
}

/// Start it if it's on. Once, at launch (and after a restart in place).
pub fn init(cx: &mut App) {
    let (tx, mut rx) = mpsc::unbounded();
    cx.set_global(Remote::new(tx));
    views::init(cx);
    approvals::init(cx);
    cx.spawn(async move |cx| {
        while let Some(inbound) = rx.next().await {
            cx.update(|cx| self::inbound(inbound, cx));
        }
    })
    .detach();
    let state = app_state::get(cx);
    cx.subscribe(&state, |_, event: &AppEvent, cx| {
        if !wants_notify_event(event) || cx.global::<Remote>().conns.is_empty() {
            return;
        }
        let event = event.clone();
        // Not mid-update of the app state: reading the thread.
        cx.defer(move |cx| notify(&event, cx));
    })
    .detach();
    let load = cx.background_executor().spawn(async {
        // The private folders exist from now on, so plugin file calls can
        // always resolve them (`is_secret`).
        secret_dirs();
        drop(SHARED.devices.lock());
        SHARED.paths.lock().unwrap_or_else(|e| e.into_inner()).mac_id = load_mac_id();
        load_targets();
    });
    cx.spawn(async move |cx| {
        load.await;
        cx.update(|cx| {
            cx.global_mut::<Remote>().devices_loaded = true;
            if crate::settings::get(|s| s.remote_enabled) {
                start(cx);
            }
            settings_changed(cx);
        });
    })
    .detach();
}

/// The set of plugins changed: keep the names a Welcome gives them (for
/// the phone's `hal call` rows) up to date, and tell full connections when
/// they differ. After a restart a phone often connects before the plugins
/// finish loading, and would otherwise keep the empty list.
pub fn plugins_changed(cx: &mut App) {
    catalog_changed(cx);
    projects_restated(cx);
    let plugins: Vec<proto::PluginName> = cx
        .global::<crate::plugins::registry::PluginRegistry>()
        .names()
        .into_iter()
        .map(|(id, name)| proto::PluginName { id, name })
        .collect();
    {
        let mut shared = SHARED.plugins.lock().unwrap_or_else(|e| e.into_inner());
        if shared.value == plugins {
            return;
        }
        shared.rev += 1;
        shared.value.clone_from(&plugins);
    }
    let Some(remote) = cx.try_global::<Remote>() else { return };
    let event = ServerMessage::Event(proto::Event::Plugins { plugins });
    for conn in remote.conns.values().filter(|c| c.mode == Mode::Full) {
        conn.out.send(&event);
    }
}

/// A plugin limits its panels to other threads
/// ([`crate::plugins::channels::PANEL_THREADS`]): the catalogs say so. Panels
/// that are open stay as they are.
pub fn panel_threads_changed(cx: &mut App) {
    catalog_changed(cx);
}

/// A plugin published other entries for the pane picker: the computer
/// catalog lists them. Once per pass of the app, for every plugin that
/// published in it.
pub fn published_changed(cx: &mut App) {
    if !cx.has_global::<Remote>()
        || std::mem::replace(&mut cx.global_mut::<Remote>().catalog_pending, true)
    {
        return;
    }
    cx.defer(|cx| {
        if cx.has_global::<Remote>() {
            cx.global_mut::<Remote>().catalog_pending = false;
        }
        computer_catalog_changed(cx);
    });
}

/// [`catalog_changed`] for the computer catalog alone: what a plugin
/// publishes doesn't change a phone's.
fn computer_catalog_changed(cx: &mut App) {
    let computer = views::computer_catalog(cx);
    {
        let mut shared = SHARED.computer_catalog.lock().unwrap_or_else(|e| e.into_inner());
        if shared.value == computer {
            return;
        }
        shared.rev += 1;
        shared.value.clone_from(&computer);
    }
    let phone = views::phone_catalog(cx);
    views::set_catalog(phone, computer.clone(), cx);
    let Some(remote) = cx.try_global::<Remote>() else { return };
    let event = ServerMessage::Event(proto::Event::ComputerCatalog(computer));
    for conn in remote.conns.values().filter(|c| c.mode == Mode::Full && c.granted.desktop) {
        conn.out.send(&event);
    }
}

/// Keep what a Welcome says the plugins offer phones and computers up to
/// date, and tell full connections when theirs changes: each connection
/// gets its own (the phone catalog, and the computer catalog for those
/// granted `DesktopViews`).
fn catalog_changed(cx: &mut App) {
    let catalog = views::catalog(cx);
    let computer = views::computer_catalog(cx);
    views::set_catalog(catalog.clone(), computer.clone(), cx);
    let phone_changed = {
        let mut shared = SHARED.catalog.lock().unwrap_or_else(|e| e.into_inner());
        let changed = shared.value != catalog;
        if changed {
            shared.rev += 1;
            shared.value.clone_from(&catalog);
        }
        changed
    };
    let computer_changed = {
        let mut shared = SHARED.computer_catalog.lock().unwrap_or_else(|e| e.into_inner());
        let changed = shared.value != computer;
        if changed {
            shared.rev += 1;
            shared.value.clone_from(&computer);
        }
        changed
    };
    let Some(remote) = cx.try_global::<Remote>() else { return };
    let full = || remote.conns.values().filter(|c| c.mode == Mode::Full);
    if phone_changed {
        let event = ServerMessage::Event(proto::Event::Catalog(catalog));
        for conn in full() {
            conn.out.send(&event);
        }
    }
    if computer_changed {
        let event = ServerMessage::Event(proto::Event::ComputerCatalog(computer));
        for conn in full().filter(|c| c.granted.desktop) {
            conn.out.send(&event);
        }
    }
}

/// Who waits for what Settings shows to change: `hal remote pair` in a
/// headless server's terminal, waiting for a phone to ask ([`changed`]).
#[derive(Default)]
struct Waiters(Vec<futures::channel::oneshot::Sender<()>>);

impl Global for Waiters {}

/// Resolves the next time what [`info`] says may have changed (or never, if
/// the app goes first).
pub fn changed(cx: &mut App) -> futures::channel::oneshot::Receiver<()> {
    let (tx, rx) = futures::channel::oneshot::channel();
    cx.default_global::<Waiters>().0.push(tx);
    rx
}

/// Wake those waiting on [`changed`] only: for work they wait to see end
/// (a look at Tailscale, a probe) that changed nothing Settings shows.
fn wake_waiters(cx: &mut App) {
    if let Some(waiters) = cx.try_global::<Waiters>()
        && !waiters.0.is_empty()
    {
        for waiter in std::mem::take(&mut cx.global_mut::<Waiters>().0) {
            let _ = waiter.send(());
        }
    }
}

/// Whether the Tailscale path has settled since `since`: a look at it
/// finished after then, and nothing is under way (no look, `serve` setup,
/// listener start or probe, nor a look queued). `hal remote serve` waits
/// for this before it answers.
pub fn tailscale_settled(since: Instant, cx: &App) -> bool {
    cx.try_global::<Remote>().is_none_or(|remote| settled_since(remote, since))
}

fn settled_since(remote: &Remote, since: Instant) -> bool {
    let ts = &remote.tailscale;
    !ts.checking
        && !ts.busy
        && ts.again.is_none()
        && !remote.starting
        && remote.probing.is_none()
        && ts.checked.is_some_and(|at| at > since)
}

/// Something Settings shows changed. Also keeps what a Welcome says about
/// the paths ([`server::Paths`]) up to date.
fn settings_changed(cx: &mut App) {
    wake_waiters(cx);
    if let Some(remote) = cx.try_global::<Remote>() {
        let tailnet = tailnet_address(remote);
        let lan_port = remote.lan.as_ref().map(|lan| lan.port).or_else(test_port);
        let mut paths = SHARED.paths.lock().unwrap_or_else(|e| e.into_inner());
        paths.tailnet = tailnet;
        paths.lan_port = lan_port;
    }
    crate::plugins::settings_changed(cx);
}

// ---- On and off -----------------------------------------------------------------------------

pub fn act(action: Action, cx: &mut App) {
    match action {
        Action::Enable(on) => {
            if let Err(err) = crate::settings::update(|s| s.remote_enabled = on) {
                log!("[remote] couldn't save the setting: {err}");
            }
            if on {
                start(cx)
            } else {
                stop(cx)
            }
            retry_save(cx);
        }
        Action::EnableLan(on) => {
            if let Err(err) = crate::settings::update(|s| s.remote_lan = on) {
                log!("[remote] couldn't save the setting: {err}");
            }
            if !on {
                stop_lan(cx);
            } else if crate::settings::get(|s| s.remote_enabled) {
                start_lan(cx);
            }
        }
        Action::Revoke(id) => forget(&id, cx),
        Action::SetupServe => {
            let remote = cx.global_mut::<Remote>();
            remote.error = None;
            // And look again whether it reaches us.
            remote.probed = None;
            remote.probe_failed = None;
            check_tailscale(true, cx);
        }
        // Settings hears when the answers come.
        Action::Refresh => {
            if retry_due(cx.global::<Remote>()) {
                retry_save(cx);
            }
            if cx.global::<Remote>().lan.is_some() {
                look_at_lan_address(cx);
            }
            return check_tailscale(false, cx);
        }
        Action::CopyLink => copy_link(cx),
        Action::CodeChanged { offered } => {
            forget_copied_link(cx);
            let remote = cx.global_mut::<Remote>();
            remote.pair_error = None;
            let pairing = &mut remote.pairing;
            if offered {
                // Checked in the host call (`pair`): nothing ran in between.
                let _ = pairing.new_code();
            } else {
                pairing.cancel();
            }
        }
        Action::AnswerPairing { request, allow } => {
            // Checked in the host call (`can_answer_pairing`) too; this check
            // is the one that counts: a prompt that replaced it since is
            // refused and left waiting.
            if let Err(err) = cx.global_mut::<Remote>().pairing.answer(&request, allow) {
                log!("[remote] a pairing answer came too late: {err}");
            }
        }
    }
    settings_changed(cx);
}

/// Turn it on: the Tailscale path (it listens only once `tailscale serve`
/// says our port is free or already ours, [`check_tailscale`]; the test
/// listener starts at once), and the local-network path if that's on.
fn start(cx: &mut App) {
    let config = Config::current();
    cx.global_mut::<Remote>().error = None;
    if config.tailnet_off {
        // A test instance trying the local network alone.
    } else if config.tailscale {
        check_tailscale(true, cx);
    } else {
        listen(config, cx);
    }
    start_lan(cx);
    watch_network(cx);
}

/// Look at Tailscale (and the local address) again whenever the Mac's
/// addresses change, while remote access is on: Tailscale coming on after
/// the app started would otherwise go unnoticed until Settings looked, and
/// its path stay down.
fn watch_network(cx: &mut App) {
    let remote = cx.global_mut::<Remote>();
    if remote.netwatch.is_some() {
        return;
    }
    let tx = remote.tx.clone();
    match netwatch::Watch::start(move || {
        let _ = tx.unbounded_send(Inbound::NetworkChanged);
    }) {
        Ok(watch) => remote.netwatch = Some(watch),
        Err(err) => log!("[remote] {err}"),
    }
}

/// Start the local-network path if it's on and not running: the listener,
/// then its Bonjour advertisement, off the main thread.
fn start_lan(cx: &mut App) {
    let Some(addr) = Config::lan() else { return };
    let remote = cx.global_mut::<Remote>();
    if remote.lan.is_some() || remote.lan_starting {
        return;
    }
    remote.lan_starting = true;
    remote.lan_error = None;
    remote.bonjour_error = None;
    remote.lan_generation += 1;
    let generation = remote.lan_generation;
    let tx = remote.tx.clone();
    // After the last one is gone, or the port is still taken.
    let stopping = remote.lan_stopping.take();
    let executor = cx.background_executor().clone();
    let start = async move {
        if let Some(stopping) = stopping {
            stopping.await;
        }
        executor.spawn(bind_lan(addr, generation, tx)).await
    };
    cx.spawn(async move |cx| {
        let result = start.await;
        cx.update(|cx| {
            let remote = cx.global_mut::<Remote>();
            remote.lan_starting = false;
            let wanted = crate::settings::get(|s| s.remote_enabled && s.remote_lan);
            match result {
                // Turned off while it was starting.
                Ok(lan) if !wanted => drop_lan(lan, cx),
                Ok(lan) => {
                    log!("[remote] listening on the local network, port {}", lan.port);
                    cx.global_mut::<Remote>().lan = Some(lan);
                    look_at_lan_address(cx);
                }
                Err(err) => {
                    log!("[remote] {err}");
                    remote.lan_error = Some(err);
                }
            }
            settings_changed(cx);
        });
    })
    .detach();
}

/// Start a local-network listener on `addr`, and advertise it. Off the
/// main thread.
async fn bind_lan(
    addr: std::net::SocketAddr,
    generation: u64,
    tx: mpsc::UnboundedSender<Inbound>,
) -> Result<LanPath, String> {
    let server = Server::start(Listen::Lan(addr), None, SHARED.clone(), tx.clone())?;
    let mac_id = SHARED.paths.lock().unwrap_or_else(|e| e.into_inner()).mac_id.clone();
    let txt = lan::txt_record(&[(proto::MDNS_ID_KEY, &mac_id)]);
    let name = lan::service_name(&server::host_name());
    // Without Bonjour the link's address still works, until it changes.
    let notify = move |trouble| {
        let _ = tx.unbounded_send(Inbound::Bonjour { generation, trouble });
    };
    let advertisement = txt
        .ok_or_else(|| "a TXT record too long".to_owned())
        .and_then(|txt| {
            lan::Advertisement::register(&name, proto::MDNS_SERVICE, addr.port(), &txt, notify)
        })
        .map_err(|err| log!("[remote] {err}"))
        .ok();
    Ok(LanPath { server, port: addr.port(), advertisement })
}

/// Stop the local-network path, and drop the phones connected by it.
fn stop_lan(cx: &mut App) {
    let remote = cx.global_mut::<Remote>();
    remote.lan_error = None;
    remote.bonjour_error = None;
    close_connections(server::Via::Lan, cx);
    if let Some(lan) = cx.global_mut::<Remote>().lan.take() {
        drop_lan(lan, cx);
    }
    pairing_off_if_unreachable(cx);
}

/// Stop a local-network listener and deregister it, off the main thread.
/// The next start waits for this (and any stop before it), so the port is
/// free when it binds.
fn drop_lan(lan: LanPath, cx: &mut App) {
    let earlier = cx.global_mut::<Remote>().lan_stopping.take();
    let task = cx.background_executor().spawn(async move {
        if let Some(earlier) = earlier {
            earlier.await;
        }
        let LanPath { server, advertisement, .. } = lan;
        drop(advertisement);
        // Joins its accept thread: the port is let go of when this returns.
        server.stop();
    });
    cx.global_mut::<Remote>().lan_stopping = Some(task);
}

/// Look at which address the Mac has on the local network now, in the
/// background, one look at a time.
fn look_at_lan_address(cx: &mut App) {
    let remote = cx.global_mut::<Remote>();
    if remote.lan_looking {
        remote.lan_again = true;
        return;
    }
    remote.lan_looking = true;
    let look = cx.background_executor().spawn(async {
        if crate::dev::remote_lan_loopback() {
            Some(std::net::Ipv4Addr::LOCALHOST.into())
        } else {
            lan::local_address()
        }
    });
    cx.spawn(async move |cx| {
        let addr = look.await;
        cx.update(|cx| {
            let remote = cx.global_mut::<Remote>();
            remote.lan_looking = false;
            remote.lan_checked = Some(Instant::now());
            if remote.lan_addr != addr {
                remote.lan_addr = addr;
                settings_changed(cx);
            }
            if std::mem::take(&mut cx.global_mut::<Remote>().lan_again) {
                look_at_lan_address(cx);
            }
        });
    })
    .detach();
}

/// Close the connections that came by `via`, turn away a phone asking to
/// pair by it, and delete the uploads of phones no longer connected.
fn close_connections(via: server::Via, cx: &mut App) {
    let remote = cx.global_mut::<Remote>();
    remote.conns.retain(|_, conn| {
        let keep = conn.via != via;
        if !keep {
            conn.out.close();
        }
        keep
    });
    remote.pairing.path_stopped(via);
    let connected: BTreeSet<String> = remote.conns.values().map(|c| c.device.clone()).collect();
    let (kept, gone): (VecDeque<_>, VecDeque<_>) = std::mem::take(&mut remote.uploads)
        .into_iter()
        .partition(|(_, d, _)| connected.contains(d));
    remote.uploads = kept;
    if !gone.is_empty() {
        cx.background_executor()
            .spawn(async move {
                for (_, _, upload) in gone {
                    drop_upload(upload);
                }
            })
            .detach();
    }
    let remote = cx.global_mut::<Remote>();
    if !has_full(remote) {
        remote.sent_projects.clear();
        remote.sent_threads.clear();
    }
}

/// With neither path running, a phone asking to pair can't finish.
fn pairing_off_if_unreachable(cx: &mut App) {
    let remote = cx.global_mut::<Remote>();
    if remote.server.is_none() && remote.lan.is_none() {
        remote.pairing.off();
    }
}

fn listen(config: Config, cx: &mut App) {
    let remote = cx.global_mut::<Remote>();
    if remote.server.is_some() || remote.starting {
        return;
    }
    remote.starting = true;
    let tx = remote.tx.clone();
    let listen = config.listen.listener(remote.tcp_fallback);
    // `tailscale serve`'s identity headers: genuine on the socket, forgeable
    // by local processes over TCP, but still what keeps out other tailnet
    // users, tagged and shared devices and Funnel there. Checked against a
    // fresh look at Tailscale: a connection looks again itself when the
    // last look is stale.
    let recheck: Option<server::Recheck> = config.tailscale.then(|| {
        let port = config.port;
        Arc::new(move || recheck_tailscale(port)) as server::Recheck
    });
    let bind = cx.background_executor().spawn(async move {
        // A restart in place can find the old socket a moment longer.
        let mut tries = 0;
        loop {
            match Server::start(listen.clone(), recheck.clone(), SHARED.clone(), tx.clone()) {
                Ok(server) => return Ok(server),
                Err(err) if tries >= 3 => return Err(err),
                Err(_) => tries += 1,
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    });
    cx.spawn(async move |cx| {
        let result = bind.await;
        cx.update(|cx| {
            let remote = cx.global_mut::<Remote>();
            remote.starting = false;
            let on = crate::settings::get(|s| s.remote_enabled);
            match result {
                // Turned off while it was starting.
                // (`stop` joins its thread: not on the main thread.)
                Ok(server) if !on => {
                    cx.background_executor().spawn(async move { server.stop() }).detach();
                }
                Ok(server) => {
                    // `Debug` hides a secret prefix.
                    log!("[remote] listening on {:?}", server.listen());
                    TARGETS.lock().unwrap_or_else(|e| e.into_inner()).current =
                        Some(target_of(server.listen()));
                    remote.server = Some(server);
                    // Why it wasn't, from before, no longer holds.
                    remote.error = None;
                }
                Err(err) => {
                    log!("[remote] {err}");
                    remote.error = Some(err);
                }
            }
            // Now set `serve` up for it, if it isn't.
            check_tailscale(true, cx);
            settings_changed(cx);
        });
    })
    .detach();
}

/// Stop the Tailscale path's listener and drop the phones connected by it;
/// `why`, when it wasn't asked. The local-network path goes on.
fn stop_listening(why: Option<String>, cx: &mut App) {
    close_connections(server::Via::Tailnet, cx);
    let remote = cx.global_mut::<Remote>();
    if let Some(why) = why {
        log!("[remote] stopped listening: {why}");
        remote.error = Some(why);
    }
    if let Some(server) = remote.server.take() {
        TARGETS.lock().unwrap_or_else(|e| e.into_inner()).current = None;
        cx.background_executor().spawn(async move { server.stop() }).detach();
    }
    pairing_off_if_unreachable(cx);
}

fn stop(cx: &mut App) {
    stop_listening(None, cx);
    stop_lan(cx);
    let remote = cx.global_mut::<Remote>();
    if let Some(watch) = remote.netwatch.take() {
        // Dropping joins its thread: not on the main thread.
        cx.background_executor().spawn(async move { drop(watch) }).detach();
    }
    let remote = cx.global_mut::<Remote>();
    remote.error = None;
    remote.pair_error = None;
    remote.pairing.off();
    // Nothing to serve them to; the next connection hands them out again.
    remote.images = Images::default();
    for (_, _, upload) in remote.uploads.drain(..) {
        drop_upload(upload);
    }
    cancel_pairing();
    forget_copied_link(cx);
    let config = Config::current();
    if config.tailscale {
        take_serve_down(config, cx);
    }
}

/// Forget a paired phone: refused from now on, and saved before this says
/// it's done. Then its connections and uploads go ([`Action::Revoke`]).
pub fn revoke_device(id: &str) -> Result<(), String> {
    let known = SHARED.devices.peek().as_mut().is_some_and(|devices| devices.revoke(id));
    if known { Ok(()) } else { Err("There's no such phone.".into()) }
}

/// What Settings shows of paired devices' kinds beyond [`Info`]: whether
/// each paired as a computer, and whether the device asking to pair is one
/// (its prompt warns what pairing a computer gives it).
pub struct Access {
    pub devices: Vec<DeviceAccess>,
    pub asking_computer: bool,
}

/// A paired device's kind ([`Access`]).
pub struct DeviceAccess {
    pub id: String,
    pub computer: bool,
}

pub fn access(cx: &App) -> Access {
    let devices = (SHARED.devices.peek().as_ref())
        .map(|devices| {
            (devices.list())
                .map(|d| DeviceAccess { id: d.id.clone(), computer: d.is_computer() })
                .collect()
        })
        .unwrap_or_default();
    let asking_computer = cx.try_global::<Remote>().is_some_and(|r| r.pairing.asking_computer());
    Access { devices, asking_computer }
}

/// A phone was forgotten: hang up on it now (nothing more it was sent goes
/// out), delete its uploads, and save, off the main thread. A save that
/// fails shows in Settings.
fn forget(id: &str, cx: &mut App) {
    drop_connections_of(id, cx);
    cx.global_mut::<Remote>().forget_notified_device(id);
    save_devices(cx);
    // Its pins on this computer's terminals go.
    closing::devices_changed(cx);
}

/// What Settings says while the paired phones couldn't be saved.
const UNSAVED: &str = "Couldn't save that a phone was forgotten: it would be allowed back \
                       after a restart. Retrying…";

/// Save the paired phones off the main thread. A failure is remembered
/// ([`Remote::save_failed`]) and shown until a save works: retried when
/// remote access is turned on or off, when Settings looks again, and on the
/// way out ([`flush_on_exit`]).
fn save_devices(cx: &mut App) {
    let remote = cx.global_mut::<Remote>();
    remote.saves_in_flight += 1;
    remote.saved_at = Some(Instant::now());
    let save = cx.background_executor().spawn(async { SHARED.devices.save() });
    cx.spawn(async move |cx| {
        let result = save.await;
        cx.update(|cx| {
            let remote = cx.global_mut::<Remote>();
            remote.saves_in_flight -= 1;
            let failed = match result {
                Ok(()) => false,
                Err(err) => {
                    log!("[remote] couldn't save the paired phones: {err}");
                    true
                }
            };
            if remote.save_failed != failed {
                remote.save_failed = failed;
                settings_changed(cx);
            }
        });
    })
    .detach();
}

/// Whether a failed save is due another try (Settings asks, at most every
/// so often, while it shows the failure).
fn retry_due(remote: &Remote) -> bool {
    remote.save_failed
        && remote.saves_in_flight == 0
        && remote.saved_at.is_none_or(|at| at.elapsed() > TAILSCALE_FRESH)
}

/// Retry a save that failed.
fn retry_save(cx: &mut App) {
    let remote = cx.global::<Remote>();
    if remote.save_failed && remote.saves_in_flight == 0 {
        save_devices(cx);
    }
}

/// On the way out (quitting, or restarting in place, which skips the quit
/// hooks): write the paired phones now if a save failed or is under way,
/// so a forgotten phone stays forgotten.
pub fn flush_on_exit(cx: &mut App) {
    let Some(remote) = cx.try_global::<Remote>() else { return };
    if remote.save_failed || remote.saves_in_flight > 0 {
        // Waits for one under way (saves go one at a time), then writes
        // what's in memory now.
        if let Err(err) = SHARED.devices.save() {
            log!("[remote] couldn't save the paired phones on the way out: {err}");
        }
    }
}

/// The pairing card closed: its code stops working now. Then
/// [`Action::CodeChanged`].
pub fn cancel_pairing() {
    if let Some(devices) = SHARED.devices.peek().as_mut() {
        devices.cancel_code();
    }
    *SHARED.offer.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

fn drop_connections_of(id: &str, cx: &mut App) {
    let remote = cx.global_mut::<Remote>();
    let mut dropped = Vec::new();
    remote.conns.retain(|conn_id, conn| {
        let keep = conn.device != id;
        if !keep {
            conn.out.hang_up_now();
            dropped.push(*conn_id);
        }
        keep
    });
    for conn in dropped {
        terminals::closed(conn, cx);
        views::closed(conn, cx);
    }
    let remote = cx.global_mut::<Remote>();
    let (gone, kept) =
        std::mem::take(&mut remote.uploads).into_iter().partition(|(_, d, _)| d == id);
    remote.uploads = kept;
    for (_, _, upload) in Vec::from(gone) {
        drop_upload(upload);
    }
}

/// Delete an uploaded image that was never sent.
fn drop_upload(upload: Attachment) {
    if let Err(err) = std::fs::remove_file(&upload.path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        log!("[remote] couldn't delete an unsent upload: {err}");
    }
}

/// Whether device `id` is still paired: checked again before acting on
/// what it asked, since it may have been forgotten meanwhile.
fn still_paired(id: &str) -> bool {
    SHARED.devices.peek().as_ref().is_some_and(|devices| devices.token(id).is_some())
}

// ---- Tailscale ------------------------------------------------------------------------------

/// Ask Tailscale how things stand, in the background, and act on it:
/// listen while it's on and our port is free or ours (no Funnel), stop
/// listening when it isn't; `repair`: also set `serve` up when our entry is
/// missing (or left over as HTTPS from an earlier build).
fn check_tailscale(repair: bool, cx: &mut App) {
    let config = Config::current();
    if !config.tailscale {
        return;
    }
    let ts = &mut cx.global_mut::<Remote>().tailscale;
    if ts.checking || ts.busy {
        ts.again = Some(ts.again.unwrap_or(false) || repair);
        return;
    }
    let repair = repair || ts.again.take().unwrap_or(false);
    ts.checking = true;
    // The listener this look is for: one started meanwhile has another
    // target, and this look's answer isn't about it.
    let listener = cx.global::<Remote>().server.as_ref().map(Server::generation);
    let Targets { current, earlier } = targets();
    let port = config.port;
    // When this look starts: a later one's verdict wins over it.
    let started = Instant::now();
    let look = cx.background_executor().spawn(async move {
        let cli = tailscale::cli().ok_or_else(|| {
            "Tailscale isn't installed: get it from tailscale.com and sign in.".to_owned()
        })?;
        let status = tailscale::status(&cli)?;
        let serve = match (&status.dns_name, status.running()) {
            (Some(name), true) => {
                Some(tailscale::serve_status(&cli, name, port, current.as_deref(), &earlier)?)
            }
            _ => None,
        };
        Ok::<_, String>((status, serve))
    });
    cx.spawn(async move |cx| {
        let result = look.await;
        cx.update(|cx| {
            let remote = cx.global_mut::<Remote>();
            if remote.server.as_ref().map(Server::generation) != listener {
                // Stale: look again, for the listener there is now.
                remote.tailscale.checking = false;
                let again = remote.tailscale.again.take().unwrap_or(false);
                return check_tailscale(repair || again, cx);
            }
            let before = shown_of_tailscale(cx.global::<Remote>());
            let remote = cx.global_mut::<Remote>();
            let ts = &mut remote.tailscale;
            ts.checking = false;
            ts.checked = Some(Instant::now());
            let verdict = match result {
                Ok((status, serve)) => {
                    let verdict = tailnet_verdict(&status, serve.as_ref(), port);
                    ts.serve = serve;
                    ts.status = Some(Ok(status));
                    verdict
                }
                Err(err) => {
                    // Once per failure, not on every look while it lasts.
                    if ts.status.as_ref().is_none_or(|old| old.as_ref().err() != Some(&err)) {
                        log!("[remote] couldn't look at Tailscale: {err}");
                    }
                    ts.status = Some(Err(err.clone()));
                    ts.serve = None;
                    Err(err)
                }
            };
            // Who may connect now; a failed or changed look (Funnel on, our
            // entry gone or someone else's, another login) also hangs up on
            // the phones connected by the Tailscale path.
            let fine = verdict.is_ok();
            if let Some(why) = admit_tailnet(started, verdict) {
                tailnet_unsafe(&why, cx);
            }
            let remote = cx.global_mut::<Remote>();
            let ts = &mut remote.tailscale;
            let usable = matches!(&ts.status, Some(Ok(s)) if s.running() && !s.tagged);
            let serve = ts.serve.clone();
            let on = crate::settings::get(|s| s.remote_enabled);
            match serve {
                // Someone else's, or public: fail closed.
                Some(ServeAt::Other(what)) => {
                    if remote.server.is_some() || remote.starting {
                        stop_listening(
                            Some(format!(
                                "tailscale serve's port {} isn't remote access's alone ({what}), \
                                 so it stopped.",
                                config.port
                            )),
                            cx,
                        );
                    }
                }
                Some(ServeAt::Nothing | ServeAt::Ours { .. } | ServeAt::Stale { .. })
                    if on && usable =>
                {
                    if remote.server.is_none() {
                        listen(config, cx);
                    } else if repair {
                        match serve {
                            Some(ServeAt::Nothing) => set_serve_up(None, cx),
                            Some(ServeAt::Ours { https: true }) => set_serve_up(Some(true), cx),
                            Some(ServeAt::Stale { https }) => set_serve_up(Some(https), cx),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            // Passed on to us: see that it really reaches us.
            let remote = cx.global::<Remote>();
            if fine && on && matches!(remote.tailscale.serve, Some(ServeAt::Ours { https: false }))
            {
                probe_tailnet(cx);
            }
            // Only if Settings would show something else: the looks while a
            // phone is connected (`watch_tailnet`) mostly find what the last
            // did.
            if shown_of_tailscale(cx.global::<Remote>()) != before {
                settings_changed(cx);
            } else {
                // `hal remote serve` waits for the look to end.
                wake_waiters(cx);
            }
            if let Some(repair) = cx.global_mut::<Remote>().tailscale.again.take() {
                check_tailscale(repair, cx);
            }
        });
    })
    .detach();
}

/// What a look at Tailscale can change that Settings (or a Welcome) shows,
/// to tell whether one did.
#[derive(PartialEq)]
struct TailscaleShown {
    status: Option<Result<tailscale::Status, String>>,
    serve: Option<ServeAt>,
    error: Option<String>,
    listening: bool,
    starting: bool,
    busy: bool,
    conns: usize,
}

fn shown_of_tailscale(remote: &Remote) -> TailscaleShown {
    let ts = &remote.tailscale;
    TailscaleShown {
        status: ts.status.clone(),
        serve: ts.serve.clone(),
        error: remote.error.clone(),
        listening: remote.server.is_some(),
        starting: remote.starting,
        busy: ts.busy,
        conns: remote.conns.len(),
    }
}

/// Whether Tailscale is as the Tailscale path needs it, from what it said:
/// the Mac's login if so (running, signed in as a user rather than tagged,
/// our `serve` entry passing `port` on to us, no Funnel), else why not.
fn tailnet_verdict(
    status: &tailscale::Status,
    serve: Option<&ServeAt>,
    port: u16,
) -> Result<String, String> {
    if !status.running() {
        return Err("Tailscale isn't connected.".into());
    }
    if status.tagged {
        return Err("This device is tagged in Tailscale.".into());
    }
    match serve {
        Some(ServeAt::Ours { .. }) => {}
        Some(ServeAt::Other(what)) => {
            return Err(format!(
                "tailscale serve's port {port} isn't remote access's alone ({what})."
            ));
        }
        Some(ServeAt::Nothing | ServeAt::Stale { .. }) | None => {
            return Err(format!("tailscale serve doesn't pass port {port} on to remote access."));
        }
    }
    status
        .login
        .clone()
        .ok_or_else(|| "Tailscale didn't report a signed-in user for this device.".into())
}

/// Look at Tailscale now, on a connection's thread ([`server::Recheck`]):
/// the Mac's login if the Tailscale path may let phones in.
fn recheck_tailscale(port: u16) -> Result<String, String> {
    let cli = tailscale::cli().ok_or("Tailscale isn't installed.")?;
    let status = tailscale::status(&cli)?;
    let Targets { current, earlier } = targets();
    let serve = match (&status.dns_name, status.running()) {
        (Some(name), true) => {
            Some(tailscale::serve_status(&cli, name, port, current.as_deref(), &earlier)?)
        }
        _ => None,
    };
    tailnet_verdict(&status, serve.as_ref(), port)
}

/// Ask, through `tailscale serve`, whether this app answers there, once per
/// listener, in the background. A 502 on the socket in [`Choice::Auto`]
/// means Tailscale can't open it (its sandboxed Mac app): listen on
/// localhost TCP behind a fresh secret instead, which repairs `serve`.
fn probe_tailnet(cx: &mut App) {
    let remote = cx.global_mut::<Remote>();
    let Some(server) = &remote.server else { return };
    let generation = server.generation();
    let on_socket = matches!(server.listen(), Listen::Unix(_));
    if remote.probing == Some(generation) || remote.probed == Some(generation) {
        return;
    }
    let Some(Ok(status)) = &remote.tailscale.status else { return };
    let Some(host) = status.dns_name.clone() else { return };
    remote.probing = Some(generation);
    let config = Config::current();
    let port = config.port;
    let probe = cx.background_executor().spawn(async move { server::probe(&host, port) });
    cx.spawn(async move |cx| {
        let result = probe.await;
        cx.update(|cx| {
            let remote = cx.global_mut::<Remote>();
            if remote.probing == Some(generation) {
                remote.probing = None;
            }
            // Another listener since: its own probe tells.
            if remote.server.as_ref().map(Server::generation) != Some(generation) {
                return;
            }
            match result {
                Probe::Answered => {
                    remote.probed = Some(generation);
                    remote.probe_failed = None;
                    log!("[remote] reachable through `tailscale serve`");
                }
                Probe::BadGateway if on_socket && config.listen == Choice::Auto => {
                    remote.probed = Some(generation);
                    remote.tcp_fallback = true;
                    log!(
                        "[remote] `tailscale serve` can't open the socket (the Tailscale app \
                         is sandboxed): listening on a localhost port behind a secret instead"
                    );
                    stop_listening(None, cx);
                    listen(config, cx);
                }
                Probe::BadGateway => {
                    remote.probed = Some(generation);
                    let why = "Tailscale can't reach remote access (it answers 502).".to_owned();
                    log!("[remote] {why}");
                    remote.error = Some(why);
                    settings_changed(cx);
                }
                Probe::Failed(why) => {
                    // Tried again on the next look at Tailscale.
                    if remote.probe_failed.as_ref() != Some(&why) {
                        log!("[remote] couldn't check the Tailscale path: {why}");
                        remote.probe_failed = Some(why);
                    }
                }
            }
            // `hal remote serve` waits for the probe to end.
            wake_waiters(cx);
        });
    })
    .detach();
}

/// Let in, from now on, the login a look at Tailscale that started at
/// `started` found (`verdict`), or no one, unless a later look was kept
/// already ([`Login::record`]). Why the phones connected by the Tailscale
/// path must go, if they must.
fn admit_tailnet(started: Instant, verdict: Result<String, String>) -> Option<String> {
    SHARED.login.lock().unwrap_or_else(|e| e.into_inner()).record(started, verdict)
}

/// Tailscale isn't as the Tailscale path needs it (`why`): hang up on the
/// phones connected by it, and turn away one asking to pair by it. No new
/// one gets in until a look finds it in order again ([`Login::user`]).
fn tailnet_unsafe(why: &str, cx: &mut App) {
    let remote = cx.global::<Remote>();
    if remote.conns.values().any(|c| c.via == server::Via::Tailnet) {
        log!("[remote] hanging up on the phones connected over Tailscale: {why}");
    }
    close_connections(server::Via::Tailnet, cx);
}

/// How often to look at Tailscale again while phones are connected by its
/// path: nothing else looks while a connection idles, and `serve`'s entry,
/// Funnel or the Mac's login can change under it (a failed or changed look
/// hangs up on the Tailscale path's phones, [`check_tailscale`]).
/// [`server::LOGIN_FRESH`] while a full connection (the app on screen) is
/// open; [`NOTIFICATIONS_WATCH`] while only notifications connections are,
/// which a paired phone may keep open in the background around the clock:
/// they can't act (they may ask nothing, [`notifications_may`]), so a
/// policy change only needs to reach them in bounded time. `None` with
/// neither.
fn watch_every(remote: &Remote) -> Option<Duration> {
    let tailnet = || remote.conns.values().filter(|c| c.via == server::Via::Tailnet);
    if tailnet().any(|c| c.mode == Mode::Full) {
        Some(server::LOGIN_FRESH)
    } else if tailnet().next().is_some() {
        Some(NOTIFICATIONS_WATCH)
    } else {
        None
    }
}

/// Look at Tailscale again every [`watch_every`] while it says to. A timer,
/// as Tailscale offers no stable way to hear of those changes (`tailscale
/// debug watch-ipn` is a debugging aid); it's a security check, not polling
/// for something to show, and runs only while such phones are connected.
/// Started again, sooner, when a connection needs it more often than the
/// one running.
fn watch_tailnet(cx: &mut App) {
    let config = Config::current();
    let remote = cx.global_mut::<Remote>();
    let Some(every) = watch_every(remote).filter(|_| config.tailscale) else { return };
    if remote.watching_tailnet.is_some_and(|running| running <= every) {
        return;
    }
    remote.watch_generation += 1;
    let generation = remote.watch_generation;
    remote.watching_tailnet = Some(every);
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(every).await;
            let more = cx.update(|cx| {
                let remote = cx.global_mut::<Remote>();
                // Replaced by one that looks more often.
                if remote.watch_generation != generation {
                    return false;
                }
                let now = watch_every(remote);
                if now.is_none() {
                    remote.watching_tailnet = None;
                    return false;
                }
                check_tailscale(false, cx);
                if now != Some(every) {
                    // Another pace now: start again at it.
                    cx.global_mut::<Remote>().watching_tailnet = None;
                    watch_tailnet(cx);
                    return false;
                }
                true
            });
            if !more {
                break;
            }
        }
    })
    .detach();
}

/// Have `tailscale serve` pass our port on to us over HTTP (taking down an
/// stale entry of ours first: an earlier listener's, or an HTTPS one from an
/// earlier build).
fn set_serve_up(old: Option<bool>, cx: &mut App) {
    let config = Config::current();
    let remote = cx.global_mut::<Remote>();
    if remote.tailscale.busy {
        return;
    }
    // Only for a listener already bound: never a target nothing answers at.
    let Some(target) = targets().current else { return };
    remote.tailscale.busy = true;
    let port = config.port;
    let work = cx.background_executor().spawn(async move {
        let cli = tailscale::cli().ok_or("Tailscale isn't installed.")?;
        remember_target(&target);
        if let Some(old) = old {
            tailscale::teardown_serve(&cli, port, old)?;
        }
        tailscale::setup_serve(&cli, port, &target)
    });
    cx.spawn(async move |cx| {
        let result = work.await;
        cx.update(|cx| {
            let remote = cx.global_mut::<Remote>();
            remote.tailscale.busy = false;
            match result {
                Ok(()) => {
                    log!("[remote] set `tailscale serve` up on port {port}");
                    remote.error = None;
                }
                Err(err) => {
                    log!("[remote] {err}");
                    remote.error = Some(err);
                }
            }
            // And check it's ours now.
            check_tailscale(false, cx);
            settings_changed(cx);
        });
    })
    .detach();
}

/// Take our `serve` entry down, if it's still ours (never another's on our
/// port).
fn take_serve_down(config: Config, cx: &mut App) {
    cx.global_mut::<Remote>().tailscale.busy = true;
    let work = cx.background_executor().spawn(async move {
        let cli = tailscale::cli().ok_or("Tailscale isn't installed.")?;
        let status = tailscale::status(&cli)?;
        let running = status.running();
        let Some(name) = status.dns_name.filter(|_| running) else { return Ok(()) };
        let Targets { current, earlier } = targets();
        if let ServeAt::Ours { https } | ServeAt::Stale { https } =
            tailscale::serve_status(&cli, &name, config.port, current.as_deref(), &earlier)?
        {
            tailscale::teardown_serve(&cli, config.port, https)?;
        }
        Ok::<_, String>(())
    });
    cx.spawn(async move |cx| {
        let result = work.await;
        cx.update(|cx| {
            cx.global_mut::<Remote>().tailscale.busy = false;
            if let Err(err) = result {
                log!("[remote] couldn't take `tailscale serve` down: {err}");
            }
            check_tailscale(false, cx);
        });
    })
    .detach();
}

/// `http://<mac>.<tailnet>.ts.net:<port>`, or the test listener's address.
fn address(remote: &Remote) -> Option<String> {
    let config = Config::current();
    if config.tailnet_off {
        return None;
    }
    if !config.tailscale {
        let Choice::Test(port) = config.listen else { return None };
        let host = crate::dev::remote_link_host().unwrap_or_else(|| "127.0.0.1".into());
        return Some(format!("http://{host}:{port}"));
    }
    let Some(Ok(status)) = &remote.tailscale.status else { return None };
    status.dns_name.as_ref().map(|name| format!("http://{name}:{}", config.port))
}

/// The Tailscale path's `<mac>.<tailnet>.ts.net:<port>` (no scheme,
/// lowercase), while phones can reach it: listening and served.
fn tailnet_address(remote: &Remote) -> Option<String> {
    let config = Config::current();
    let served = !config.tailscale || matches!(remote.tailscale.serve, Some(ServeAt::Ours { .. }));
    // An error (a failed setup, a probe's 502) means phones can't get in:
    // not offered, and Settings says why.
    if remote.server.is_none() || !served || remote.error.is_some() {
        return None;
    }
    address(remote).and_then(|address| address.strip_prefix("http://").map(str::to_ascii_lowercase))
}

/// The local-network path's `<ip>:<port>`, while it runs and the Mac has a
/// private address to give.
fn lan_address(remote: &Remote) -> Option<String> {
    let port = remote.lan.as_ref()?.port;
    Some(std::net::SocketAddr::new(remote.lan_addr?, port).to_string())
}

/// The pairing link's `lan=`: the local-network listener's address, or, on a
/// test instance without one, the test listener's (the same `host:port` as
/// `ts=`; see [`test_port`]). Only an IP address: a phone refuses a link
/// whose `lan=` is a name (`HAL_REMOTE_LINK_HOST=localhost`), so that one
/// stays in `ts=` alone.
fn link_lan(lan: Option<String>, tailnet: Option<&str>, test_listener: bool) -> Option<String> {
    lan.or_else(|| {
        let test = tailnet.filter(|_| test_listener)?;
        test.parse::<std::net::SocketAddr>().is_ok().then(|| test.to_owned())
    })
}

// ---- What Settings shows ------------------------------------------------------------------

/// Remote access, for Settings.
pub struct Info {
    pub enabled: bool,
    /// Something that isn't one path's alone (forgetting a phone couldn't
    /// be saved, a pairing that didn't finish).
    pub error: Option<String>,
    pub tailscale: TailscaleInfo,
    pub lan: LanInfo,
    pub devices: Vec<DeviceInfo>,
    /// What Tailscale (or the Mac's local address) said is stale: look
    /// again (`Action::Refresh`).
    pub stale: bool,
    pub pairing: PairingInfo,
}

/// The Tailscale path.
pub struct TailscaleInfo {
    /// Phones on the tailnet can reach the Mac now: `address`.
    pub ready: bool,
    /// `<mac>.<tailnet>.ts.net:<port>`, once known.
    pub address: Option<String>,
    /// Setting `tailscale serve` up (or taking it down) is under way.
    pub busy: bool,
    /// Why it isn't ready: Tailscale isn't installed or signed in, the Mac is
    /// tagged, the port serves something else, `serve` failed.
    pub note: Option<String>,
}

/// The local-network path.
pub struct LanInfo {
    /// Turned on (`remote_lan`).
    pub on: bool,
    /// Listening (and advertised with Bonjour) now.
    pub ready: bool,
    /// `<ip>:<port>` phones on this network reach it at.
    pub address: Option<String>,
    /// Why it isn't listening, or that the Mac has no private address.
    pub error: Option<String>,
}

/// Where pairing a phone stands.
pub enum PairingInfo {
    None,
    /// A code is on offer, for a phone to scan.
    Offered(Offer),
    /// A phone that used it asks to pair, showing these six digits. `id`:
    /// what an answer must name ([`Action::AnswerPairing`]).
    Asking {
        id: String,
        name: String,
        code: String,
        /// It says it's another computer: the prompt warns what that gives it.
        computer: bool,
    },
    /// One does, but who and the digits aren't for this caller ([`redact`]).
    AskingHidden,
    /// The code shown was used up (denied, or the phone left): pairing again
    /// takes a new one.
    Used,
}

/// A pairing code on offer: its link (`HAL-PAIR-2 …`, holding the code:
/// shown, never logged), the QR code of it (a row per string, `#` dark),
/// and when it stops working (unix seconds).
/// `link` and `qr` are `None` only when [`redact`]ed.
#[derive(Clone)]
pub struct Offer {
    pub link: Option<String>,
    pub qr: Option<Vec<String>>,
    pub expires_at: u64,
}

pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub paired_at: u64,
    pub last_seen: Option<u64>,
    pub connected: bool,
    /// Paired as another computer, not a phone: it can use this Mac's
    /// panels.
    pub computer: bool,
}

pub fn info(cx: &App) -> Info {
    let (enabled, lan_on) = crate::settings::get(|s| (s.remote_enabled, s.remote_lan));
    let Some(remote) = cx.try_global::<Remote>() else {
        return Info {
            enabled,
            error: None,
            tailscale: TailscaleInfo { ready: false, address: None, busy: false, note: None },
            lan: LanInfo { on: lan_on, ready: false, address: None, error: None },
            devices: Vec::new(),
            stale: false,
            pairing: PairingInfo::None,
        };
    };
    let config = Config::current();
    let ts = &remote.tailscale;
    let note = match &ts.status {
        _ if config.tailnet_off => {
            Some("Off for this test instance (HAL_REMOTE_NO_TAILSCALE).".into())
        }
        _ if !config.tailscale => {
            Some("A test listener (HAL_REMOTE_TCP): Tailscale isn't used.".into())
        }
        Some(Err(err)) => Some(err.clone()),
        Some(Ok(s)) if !s.running() => Some(format!(
            "Tailscale isn't connected ({}): open it and sign in.",
            if s.backend.is_empty() { "stopped" } else { s.backend.as_str() }
        )),
        Some(Ok(s)) if s.tagged => Some(
            "This device is tagged in Tailscale. Remote access needs it signed in as your \
             own user, so only your devices can reach it."
                .into(),
        ),
        _ => match &ts.serve {
            Some(ServeAt::Other(what)) => Some(format!(
                "tailscale serve already uses port {} for something else ({what}). Set \
                 `remote_port` in settings.json to another port.",
                config.port
            )),
            _ => remote.error.clone(),
        },
    };
    let connected: BTreeSet<&str> = remote.conns.values().map(|c| c.device.as_str()).collect();
    let devices = SHARED
        .devices
        .peek()
        .as_ref()
        .map(|devices| {
            devices
                .list()
                .map(|d| DeviceInfo {
                    id: d.id.clone(),
                    name: d.name.clone(),
                    paired_at: d.paired_at,
                    last_seen: d.last_seen,
                    connected: connected.contains(d.id.as_str()),
                    computer: d.is_computer(),
                })
                .collect()
        })
        .unwrap_or_default();
    let lan_error =
        remote.lan_error.clone().or_else(|| remote.bonjour_error.clone()).or_else(|| {
            // Once it was looked for, not while the first look runs.
            (remote.lan.is_some() && remote.lan_checked.is_some() && remote.lan_addr.is_none())
                .then(|| {
                "This device has no local network address (Wi-Fi or Ethernet) to share with another device."
                    .to_owned()
            })
        });
    Info {
        enabled,
        error: remote.save_failed.then(|| UNSAVED.to_owned()).or_else(|| remote.pair_error.clone()),
        tailscale: TailscaleInfo {
            ready: tailnet_address(remote).is_some(),
            address: address(remote).map(|a| a.trim_start_matches("http://").to_owned()),
            busy: !config.tailnet_off && (ts.busy || remote.starting),
            note,
        },
        lan: LanInfo {
            on: lan_on,
            ready: remote.lan.is_some(),
            address: lan_address(remote),
            error: lan_error,
        },
        devices,
        pairing: pairing_info(remote),
        // Not while a check or a setup runs: asking then would do nothing,
        // and Settings would ask again on every render.
        stale: retry_due(remote)
            || remote.lan.is_some()
                && !remote.lan_looking
                && remote.lan_checked.is_none_or(|at| at.elapsed() > TAILSCALE_FRESH)
            || config.tailscale
                && !ts.checking
                && !ts.busy
                && ts.checked.is_none_or(|at| at.elapsed() > TAILSCALE_FRESH),
    }
}

fn pairing_info(remote: &Remote) -> PairingInfo {
    let open = SHARED.devices.peek().as_ref().is_some_and(|d| d.code_open(Instant::now()));
    let offer = SHARED.offer.lock().unwrap_or_else(|e| e.into_inner()).clone().filter(|_| open);
    match remote.pairing.phase(offer.is_some()) {
        pairing::Phase::None => PairingInfo::None,
        pairing::Phase::Offered => offer.map_or(PairingInfo::None, PairingInfo::Offered),
        pairing::Phase::Asking { id, name, code, computer } => {
            PairingInfo::Asking { id, name, code, computer }
        }
        pairing::Phase::Used => PairingInfo::Used,
    }
}

/// Whether a pairing secret may be on screen now: a code on offer (Settings
/// shows its QR code and link) or a phone asking (the digits to compare).
/// Plugins may not capture the window meanwhile ([`PAIRING_ON_SCREEN`]):
/// `remote-status` hides these from them, and a screenshot mustn't hand
/// them over instead.
pub fn pairing_secret_live(cx: &App) -> bool {
    cx.try_global::<Remote>().is_some_and(|remote| {
        matches!(pairing_info(remote), PairingInfo::Offered(_) | PairingInfo::Asking { .. })
    })
}

/// Why a plugin's screenshot was refused ([`pairing_secret_live`]).
pub const PAIRING_ON_SCREEN: &str = "Not while Settings → Remote shows a pairing code or digits: \
                                     plugins can't capture the window then.";

/// Whether the user can answer prompt `request` (its id) now.
pub fn can_answer_pairing(cx: &App, request: &str) -> Result<(), String> {
    cx.try_global::<Remote>()
        .ok_or_else(|| "Remote access isn't ready yet.".to_owned())?
        .pairing
        .can_answer(request)
}

/// What a plugin that isn't the app's own sees of the pairing: that there
/// is one and when it ends, never the code, its link, the phone's name or
/// the digits.
pub fn redact(pairing: PairingInfo) -> PairingInfo {
    match pairing {
        PairingInfo::Offered(offer) => {
            PairingInfo::Offered(Offer { link: None, qr: None, expires_at: offer.expires_at })
        }
        PairingInfo::Asking { .. } => PairingInfo::AskingHidden,
        other => other,
    }
}

/// Offer a new pairing code, replacing the last one (Settings shows it);
/// then [`Action::CodeChanged`].
pub fn pair(cx: &App) -> Result<(), String> {
    let remote = cx.try_global::<Remote>().ok_or("Remote access isn't ready yet.")?;
    if !crate::settings::get(|s| s.remote_enabled) {
        return Err("Turn remote access on first.".into());
    }
    // A second code would let a second phone replace the one asking.
    remote.pairing.can_offer()?;
    // Every path a phone can take now: at least one.
    let test_listener = test_port().is_some();
    let tailnet = tailnet_address(remote);
    let lan = link_lan(lan_address(remote), tailnet.as_deref(), test_listener);
    if tailnet.is_none() && lan.is_none() {
        return Err("Neither Tailscale nor the local network is ready yet: see above.".into());
    }
    let mac_id = SHARED.paths.lock().unwrap_or_else(|e| e.into_inner()).mac_id.clone();
    if mac_id.is_empty() {
        return Err("Still starting: try again in a moment.".into());
    }
    let code = SHARED
        .devices
        .peek()
        .as_mut()
        .map(|devices| devices.new_code(Instant::now()))
        .ok_or("Still reading the paired devices: try again in a moment.")?;
    // It holds the code: shown, never logged, except by a test instance.
    let link = proto::PairingLink { mac_id, code, tailnet, lan }.to_string();
    if test_listener {
        // The whole link, so a test pairs an emulator or a client without the
        // user's clipboard or decoding the QR code (`hal log` shows it too).
        log!("[remote] test pairing link: {link}");
    }
    let offer = Offer {
        qr: Some(qr_rows(&link)?),
        link: Some(link),
        expires_at: crate::store::now_unix() + devices::CODE_LIFETIME.as_secs(),
    };
    *SHARED.offer.lock().unwrap_or_else(|e| e.into_inner()) = Some(offer);
    Ok(())
}

/// Copy the link of the code on offer, and take it off the clipboard when
/// the code expires (if it's still there then).
fn copy_link(cx: &mut App) {
    let expires = SHARED.devices.peek().as_ref().and_then(|d| d.code_expires(Instant::now()));
    let offer = SHARED.offer.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let (Some(expires), Some(Offer { link: Some(link), .. })) = (expires, offer) else { return };
    let copied = clipboard::put(cx, &link);
    cx.global_mut::<Remote>().copied_link = Some(copied.clone());
    cx.spawn(async move |cx| {
        cx.background_executor().timer(expires.saturating_duration_since(Instant::now())).await;
        cx.update(|cx| {
            if cx.global::<Remote>().copied_link.as_ref() == Some(&copied) {
                forget_copied_link(cx);
            }
        });
    })
    .detach();
}

/// The code the copied link holds is gone: clear the clipboard if it still
/// holds that link (not if the user copied something else since).
fn forget_copied_link(cx: &mut App) {
    let Some(copied) = cx.global_mut::<Remote>().copied_link.take() else { return };
    clipboard::take_back(cx, &copied);
}

/// The clipboard, for the pairing link: on the Mac marked concealed and
/// transient (`org.nspasteboard.*`), so clipboard managers and Universal
/// Clipboard leave it alone, and taken back only if nothing was copied
/// since (the pasteboard's change count).
mod clipboard {
    use gpui::App;

    /// What was put there, to tell whether it's still there.
    #[derive(Clone, PartialEq, Eq)]
    pub struct Copied {
        text: String,
        change: Option<isize>,
    }

    #[cfg(target_os = "macos")]
    pub fn put(_cx: &mut App, text: &str) -> Copied {
        use objc2_app_kit::{NSPasteboard, NSPasteboardContentsOptions};
        use objc2_foundation::{NSData, NSString};
        let board = NSPasteboard::generalPasteboard();
        // Clears it, and keeps what's put next on this Mac: Universal
        // Clipboard doesn't hand it to the user's other devices.
        board.prepareForNewContentsWithOptions(NSPasteboardContentsOptions::CurrentHostOnly);
        // `NSPasteboardTypeString`'s value.
        let string_type = NSString::from_str("public.utf8-plain-text");
        board.setString_forType(&NSString::from_str(text), &string_type);
        // The nspasteboard.org convention clipboard managers follow:
        // Concealed, don't show or keep it in their history (it's a secret);
        // Transient, don't keep it at all (it's short-lived).
        let marker = NSData::with_bytes(&[]);
        for kind in ["org.nspasteboard.ConcealedType", "org.nspasteboard.TransientType"] {
            board.setData_forType(Some(&marker), &NSString::from_str(kind));
        }
        Copied { text: text.to_owned(), change: Some(board.changeCount()) }
    }

    #[cfg(target_os = "macos")]
    pub fn take_back(_cx: &mut App, copied: &Copied) {
        let board = objc2_app_kit::NSPasteboard::generalPasteboard();
        if Some(board.changeCount()) == copied.change {
            board.clearContents();
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn put(cx: &mut App, text: &str) -> Copied {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.to_owned()));
        Copied { text: text.to_owned(), change: None }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn take_back(cx: &mut App, copied: &Copied) {
        let current = cx.read_from_clipboard().and_then(|item| item.text());
        if current.as_deref() == Some(copied.text.as_str()) {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(String::new()));
        }
    }
}

/// A QR code of `text`, a row per string: `#` dark, space light.
fn qr_rows(text: &str) -> Result<Vec<String>, String> {
    let qr = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium)
        .map_err(|err| format!("Couldn't make a QR code: {err:?}"))?;
    let size = qr.size();
    Ok((0..size)
        .map(|y| (0..size).map(|x| if qr.get_module(x, y) { '#' } else { ' ' }).collect())
        .collect())
}

// ---- Connections ----------------------------------------------------------------------------

fn inbound(inbound: Inbound, cx: &mut App) {
    match inbound {
        Inbound::Connected { conn, route, device, mode, features, welcome_revs, out } => {
            // Before anything goes out to it: its path turned off (or
            // restarted) meanwhile, the Tailscale login it came in under
            // isn't the Mac's any more, or its phone was forgotten between
            // its proof and now. Hung up on at once.
            if !admitted(cx.global::<Remote>(), &route) || !still_paired(&device) {
                out.hang_up_now();
                return;
            }
            let granted = rich::Granted::of(&features);
            if mode == Mode::Full {
                welcome(&out, granted, welcome_revs, cx);
            }
            if granted.create {
                let boot = crate::handoff::boot_id().to_owned();
                out.send(&ServerMessage::Event(proto::Event::TerminalBoot { boot }));
            }
            let via = route.via;
            let entry = Conn::new(via, device, mode, granted, out);
            cx.global_mut::<Remote>().conns.insert(conn, entry);
            if via == server::Via::Tailnet {
                watch_tailnet(cx);
            }
            settings_changed(cx);
        }
        Inbound::Request { conn, id, request, permit } => {
            // For `HAL_DROP_REPLY` only.
            let kind = crate::dev_terminals::dropping_replies().then_some(()).and_then(|()| {
                serde_json::to_value(&request).ok()?.get("request")?.as_str().map(str::to_owned)
            });
            cx.spawn(async move |cx| {
                let result = handle(conn, request, &permit, cx).await;
                cx.update(|cx| {
                    // Its place among the connection's requests under way
                    // goes once the reply is written (or now, if it's gone).
                    if let Some(conn) = cx.global::<Remote>().conns.get(&conn) {
                        if kind.is_some_and(|kind| crate::dev_terminals::drop_reply(&kind)) {
                            conn.out.hang_up_now();
                            return;
                        }
                        conn.out.reply(id, result, Some(permit));
                    }
                });
            })
            .detach();
        }
        Inbound::TailnetChanged { why } => {
            tailnet_unsafe(&why, cx);
            // And look again here, for Settings and for who may connect.
            check_tailscale(false, cx);
            settings_changed(cx);
        }
        Inbound::Closed { conn } => {
            terminals::closed(conn, cx);
            views::closed(conn, cx);
            let remote = cx.global_mut::<Remote>();
            remote.hal.closed(conn);
            if remote.held_detail.as_ref().is_some_and(|held| held.conn == conn) {
                remote.held_detail = None;
            }
            if remote.conns.remove(&conn).is_some() && !has_full(remote) {
                remote.sent_projects.clear();
                remote.sent_threads.clear();
            }
            settings_changed(cx);
        }
        Inbound::NetworkChanged => {
            if !crate::settings::get(|s| s.remote_enabled) {
                return;
            }
            // Repairing: a missing `serve` entry is set up, and the path
            // starts listening, once Tailscale is connected.
            check_tailscale(true, cx);
            if cx.global::<Remote>().lan.is_some() {
                look_at_lan_address(cx);
            }
        }
        Inbound::DevicesChanged => settings_changed(cx),
        Inbound::Bonjour { generation, trouble } => {
            let remote = cx.global_mut::<Remote>();
            // Not an advertisement already stopped.
            if generation == remote.lan_generation {
                remote.bonjour_error = trouble;
                settings_changed(cx);
            }
        }
        Inbound::PairFailed { why } => {
            let remote = cx.global_mut::<Remote>();
            remote.pair_error = Some(why);
            remote.pairing.failed();
            settings_changed(cx);
        }
        Inbound::CodeUsed => {
            cx.global_mut::<Remote>().pairing.code_used();
            forget_copied_link(cx);
            settings_changed(cx);
        }
        Inbound::PairRequest { conn, route, name, code, computer, answer } => {
            let remote = cx.global_mut::<Remote>();
            // Its path stopped (or restarted, or the Tailscale login it came
            // in under changed) while this was on its way: no prompt.
            if !admitted(remote, &route) {
                let _ = answer.send(false);
                return;
            }
            // Settings draws the prompt with its id, and answers by it.
            let _id = remote.pairing.request(conn, route.via, name, code, computer, answer);
            settings_changed(cx);
        }
        Inbound::PairDone { conn, allowed } => {
            let remote = cx.global_mut::<Remote>();
            if let Some(why) = remote.pairing.done(conn, allowed) {
                remote.pair_error = Some(why.to_owned());
            }
            settings_changed(cx);
        }
    }
}

/// Whether a connection that came by `route` may be let in now: the
/// listener that took it is still the one running on its path, and on the
/// Tailscale path the login it came in under is still the Mac's.
fn admitted(remote: &Remote, route: &server::Route) -> bool {
    let listener = match route.via {
        server::Via::Tailnet => remote.server.as_ref(),
        server::Via::Lan => remote.lan.as_ref().map(|lan| &lan.server),
    };
    let login_ok = route.login.as_ref().is_none_or(|login| {
        let current = SHARED.login.lock().unwrap_or_else(|e| e.into_inner());
        current.user.as_ref().is_some_and(|user| user.eq_ignore_ascii_case(login))
    });
    listener.is_some_and(|server| server.generation() == route.listener) && login_ok
}

fn has_full(remote: &Remote) -> bool {
    remote.conns.values().any(|c| c.mode == Mode::Full)
}

/// Returns a clone of `m`'s value when its revision differs from `rev`
/// (something changed between `Response::Welcome` and `Inbound::Connected`).
fn stale<T: Clone>(m: &Mutex<server::Versioned<T>>, rev: u64) -> Option<T> {
    let shared = m.lock().unwrap_or_else(|e| e.into_inner());
    (shared.rev != rev).then(|| shared.value.clone())
}

/// A full connection's start: every project and thread.
fn welcome(out: &Outbox, granted: rich::Granted, welcome_revs: server::WelcomeRevs, cx: &mut App) {
    let mut images = std::mem::take(&mut cx.global_mut::<Remote>().images);
    let projects = convert::projects(cx, &mut images);
    let threads = convert::summaries(cx);
    let hidden = Hidden::parents_of(threads.values(), cx);
    let listed = ServerMessage::Event(proto::Event::Projects { projects: projects.clone() });
    send_for(out, &listed, granted, &hidden, None);
    // The Welcome had them too, but read on the connection's thread: only
    // resend if a change landed between Welcome and Inbound::Connected.
    if let Some(plugins) = stale(&SHARED.plugins, welcome_revs.plugins) {
        out.send(&ServerMessage::Event(proto::Event::Plugins { plugins }));
    }
    if let Some(catalog) = stale(&SHARED.catalog, welcome_revs.catalog) {
        out.send(&ServerMessage::Event(proto::Event::Catalog(catalog)));
    }
    if granted.desktop
        && let Some(catalog) = stale(&SHARED.computer_catalog, welcome_revs.computer_catalog)
    {
        out.send(&ServerMessage::Event(proto::Event::ComputerCatalog(catalog)));
    }
    for summary in threads.values() {
        let event = ServerMessage::Event(proto::Event::Thread(summary.clone()));
        send_for(out, &event, granted, &hidden, None);
    }
    if granted.threads_listed {
        out.send(&ServerMessage::Event(proto::Event::ThreadsListed));
    }
    if granted.approvals {
        approvals::welcome(out, cx);
    }
    let remote = cx.global_mut::<Remote>();
    remote.images = images;
    if !has_full(remote) {
        remote.sent_projects = projects;
        remote.sent_threads = threads;
        // A list it asks for is as of now.
        let rev = app_state::get(cx).read(cx).archive_rev();
        cx.global_mut::<Remote>().sent_archive_rev = rev;
    }
}

/// The app state changed (`AppState::take_changes`): tell full connections
/// about it, a moment later and once for the burst.
pub fn state_changed(changes: &app_state::StateChanges, cx: &mut App) {
    if !cx.has_global::<Remote>() {
        return;
    }
    let remote = cx.global_mut::<Remote>();
    if !has_full(remote) {
        return;
    }
    let dirty = &mut remote.dirty;
    dirty.list |= changes.list;
    for (thread, items) in &changes.threads {
        dirty.threads.insert(thread.clone());
        if *items {
            dirty.items.insert(thread.clone());
        }
    }
    arm_flush(cx);
}

/// What `threads` show of their worktrees changed
/// ([`crate::worktree_status`]): send their summaries again, without the
/// rest a state change brings.
pub fn threads_restated(threads: &[String], cx: &mut App) {
    if !cx.has_global::<Remote>() {
        return;
    }
    let remote = cx.global_mut::<Remote>();
    if !has_full(remote) {
        return;
    }
    remote.dirty.threads.extend(threads.iter().cloned());
    arm_flush(cx);
}

/// What the projects say of plugins changed (whether their new threads start
/// with Orchestrate on, [`proto::Project::orchestrate`]): look at the list
/// again. It goes out only if it differs.
pub fn projects_restated(cx: &mut App) {
    providers_changed(cx);
}

/// The providers' models changed (a provider finished starting after a
/// restart, one was turned on): summaries name models and their efforts by
/// the catalog, so look at every thread's again. Only the changed ones go out.
pub fn providers_changed(cx: &mut App) {
    if !cx.has_global::<Remote>() {
        return;
    }
    let remote = cx.global_mut::<Remote>();
    if !has_full(remote) {
        return;
    }
    remote.dirty.list = true;
    arm_flush(cx);
}

/// Flush a moment from now, once for whatever changes before then.
fn arm_flush(cx: &mut App) {
    arm_flush_after(FLUSH_EVERY, cx);
}

fn arm_flush_after(delay: Duration, cx: &mut App) {
    let due = cx.background_executor().now() + delay;
    let dirty = &mut cx.global_mut::<Remote>().dirty;
    if dirty.armed_at.is_some_and(|at| at <= due) {
        return;
    }
    dirty.armed_at = Some(due);
    dirty.generation = dirty.generation.wrapping_add(1);
    let generation = dirty.generation;
    cx.spawn(async move |cx| {
        cx.background_executor().timer(delay).await;
        cx.update(|cx| {
            if cx.global::<Remote>().dirty.generation == generation {
                flush(cx);
            }
        });
    })
    .detach();
}

/// Mark a connection as having a direct user view interaction so its next
/// view refresh bypasses [`PHONE_VIEW_FLUSH_EVERY`].
pub(super) fn mark_view_immediate(conn: u64, cx: &mut App) {
    if let Some(conn) = cx.global_mut::<Remote>().conns.get_mut(&conn)
        && !conn.granted.computer
    {
        conn.view_immediate = true;
    }
}

/// Remaining wait before sending `changed` items to a connection at `now`.
/// Returns `None` when the delta should go out immediately: paired computers,
/// no pending diff for this connection, any non-streaming item (including
/// completion) or length change, or once [`PHONE_FLUSH_EVERY`] has elapsed
/// since `last_flush`.
fn phone_item_wait(
    computer: bool,
    last_flush: Option<Instant>,
    now: Instant,
    sent: &[u64],
    revs: &[u64],
    changed: &[rich::Changed],
) -> Option<Duration> {
    if computer {
        return None;
    }
    if sent.len() != revs.len() {
        return None;
    }
    let mut diff = changed
        .iter()
        .filter(|c| {
            let ix = usize::try_from(c.item.ix).unwrap_or(usize::MAX);
            sent.get(ix) != revs.get(ix)
        })
        .peekable();
    diff.peek()?;
    let only_streaming = diff.all(|c| {
        matches!(
            c.item.kind,
            proto::ItemKind::Assistant { streaming: true, .. }
                | proto::ItemKind::Thinking { streaming: true, .. }
        )
    });
    if !only_streaming {
        return None;
    }
    let last = last_flush?;
    PHONE_FLUSH_EVERY.checked_sub(now.saturating_duration_since(last)).filter(|d| !d.is_zero())
}

/// Remaining wait before refreshing a connection's views at `now`.
/// Returns `None` for paired computers, direct user view interactions, or
/// once [`PHONE_VIEW_FLUSH_EVERY`] has elapsed since `last_flush`.
pub(super) fn phone_view_wait(
    computer: bool,
    immediate: bool,
    last_flush: Option<Instant>,
    now: Instant,
) -> Option<Duration> {
    if computer || immediate {
        return None;
    }
    let last = last_flush?;
    PHONE_VIEW_FLUSH_EVERY.checked_sub(now.saturating_duration_since(last)).filter(|d| !d.is_zero())
}

/// Whether `now` differs from the summary `sent` before, as worth sending:
/// a running thread's status line moves with every tool call, and its
/// prompt cache with every request, so while it runs a change to those
/// alone waits for the next summary sent for another reason (the context
/// poll's, every few seconds at most).
fn summary_changed(sent: Option<&proto::ThreadSummary>, now: &proto::ThreadSummary) -> bool {
    let Some(sent) = sent else { return true };
    if now.status == proto::ThreadStatus::Running {
        let masked = proto::ThreadSummary {
            status_line: sent.status_line.clone(),
            cache_expires_at: sent.cache_expires_at,
            cache_ttl: sent.cache_ttl,
            ..now.clone()
        };
        return *sent != masked;
    }
    sent != now
}

fn flush(cx: &mut App) {
    let remote = cx.global_mut::<Remote>();
    let generation = remote.dirty.generation;
    let dirty = std::mem::take(&mut remote.dirty);
    remote.dirty.generation = generation;
    let mut min_defer: Option<Duration> = None;
    if dirty.views
        && let Some(delay) = views::refresh(cx)
    {
        cx.global_mut::<Remote>().dirty.views = true;
        min_defer = Some(delay);
    }
    let remote = cx.global_mut::<Remote>();
    if !has_full(remote) {
        if let Some(delay) = min_defer {
            arm_flush_after(delay, cx);
        }
        return;
    }
    archive::tell_changed(cx);
    let remote = cx.global_mut::<Remote>();
    let mut events = Vec::new();
    // Chats with no project that went, by the summary sent before: an older
    // phone never heard of them.
    let mut removed = HashSet::new();
    let mut gone_projectless = |summary: &proto::ThreadSummary| {
        if summary.project == proto::PROJECTLESS_KEY {
            removed.insert(summary.id.clone());
        }
    };
    let mut images = std::mem::take(&mut remote.images);
    let mut sent_threads = std::mem::take(&mut remote.sent_threads);
    if dirty.list {
        let projects = convert::projects(cx, &mut images);
        let remote = cx.global_mut::<Remote>();
        if projects != remote.sent_projects {
            events.push(proto::Event::Projects { projects: projects.clone() });
            remote.sent_projects = projects;
            views::projects_changed(cx);
        }
        let now = convert::summaries(cx);
        for (gone, summary) in sent_threads.iter().filter(|(id, _)| !now.contains_key(*id)) {
            gone_projectless(summary);
            events.push(proto::Event::ThreadRemoved { thread: gone.clone() });
        }
        for (id, summary) in &now {
            if summary_changed(sent_threads.get(id), summary) {
                events.push(proto::Event::Thread(summary.clone()));
            }
        }
        sent_threads = now;
    } else {
        let catalog = crate::agent::plugins::catalog();
        for id in &dirty.threads {
            match convert::thread_summary(id, &catalog, cx) {
                Some(summary) if summary_changed(sent_threads.get(id), &summary) => {
                    events.push(proto::Event::Thread(summary.clone()));
                    sent_threads.insert(id.clone(), summary);
                }
                Some(_) => {}
                None => {
                    if let Some(summary) = sent_threads.remove(id) {
                        gone_projectless(&summary);
                        events.push(proto::Event::ThreadRemoved { thread: id.clone() });
                    }
                }
            }
        }
    }
    let items = item_changes(&dirty.items, &mut images, cx);
    let remote = cx.global_mut::<Remote>();
    remote.images = images;
    remote.sent_threads = sent_threads;
    // After `sent_threads` is back: it reads them.
    if events.iter().any(|e| matches!(e, proto::Event::ThreadRemoved { .. })) {
        views::threads_changed(cx);
    }
    let threads = events.iter().filter_map(|e| match e {
        proto::Event::Thread(summary) => Some(summary),
        _ => None,
    });
    let hidden = Hidden { removed, ..Hidden::parents_of(threads, cx) };
    let messages: Vec<ServerMessage> = events.into_iter().map(ServerMessage::Event).collect();
    let now = cx.background_executor().now();
    let mut deferred_items = BTreeSet::new();
    let remote = cx.global_mut::<Remote>();
    for conn in remote.conns.values_mut().filter(|c| c.mode == Mode::Full) {
        for message in &messages {
            send_for(&conn.out, message, conn.granted, &hidden, Some(&conn.open));
        }
        let mut sent_item = false;
        for (thread, revs, changed) in &items {
            let Some(sent) = conn.open.get_mut(thread) else { continue };
            if let Some(delay) = phone_item_wait(
                conn.granted.computer,
                conn.last_item_flush,
                now,
                sent,
                revs,
                changed,
            ) {
                deferred_items.insert(thread.clone());
                min_defer = Some(min_defer.map_or(delay, |m| m.min(delay)));
                continue;
            }
            // Each as this connection gets it: meta only if it asked.
            if let Some(event) = rich::delta(thread, sent, revs, changed, conn.granted.rich) {
                conn.out.send(&ServerMessage::Event(event));
                sent_item = true;
            }
        }
        if sent_item && !conn.granted.computer {
            conn.last_item_flush = Some(now);
        }
        for message in &messages {
            if let ServerMessage::Event(proto::Event::ThreadRemoved { thread }) = message {
                conn.open.remove(thread);
            }
        }
    }
    if !deferred_items.is_empty() {
        remote.dirty.items.extend(deferred_items);
    }
    if let Some(delay) = min_defer {
        arm_flush_after(delay, cx);
    }
}

/// For each thread whose items changed and that a connection has open: its
/// item revisions now, and the items any connection may lack (those whose
/// revision differs from the oldest a connection was sent). Each item is
/// converted once; its meta only when a connection that has the thread open
/// asked for it.
fn item_changes(
    threads: &BTreeSet<String>,
    images: &mut Images,
    cx: &App,
) -> Vec<(String, Vec<u64>, Vec<rich::Changed>)> {
    let remote = cx.global::<Remote>();
    let state = app_state::get(cx);
    let state = state.read(cx);
    let mut out = Vec::new();
    for id in threads {
        let open = || remote.conns.values().filter(|c| c.open.contains_key(id));
        let sent: Vec<&Vec<u64>> = open().filter_map(|c| c.open.get(id)).collect();
        if sent.is_empty() {
            continue;
        }
        let rich = open().any(|c| c.granted.rich);
        let Some(thread) = state.thread(id, cx) else { continue };
        let revs = state.item_revs(id).to_vec();
        let thread = thread.read(cx);
        // Items only change once the transcript is in memory.
        let Ok(items) = thread.history() else { continue };
        let changed = revs
            .iter()
            .enumerate()
            .filter(|(ix, rev)| sent.iter().any(|s| s.get(*ix) != Some(rev)))
            .filter_map(|(ix, rev)| {
                let stored = items.get(ix)?;
                let cwd = &thread.cwd;
                let mut changed = if rich {
                    let (item, meta) = convert::item_with_meta(stored, ix, *rev, cwd, images);
                    rich::Changed { item, meta: Some(meta) }
                } else {
                    rich::Changed { item: convert::item(stored, ix, cwd, images), meta: None }
                };
                convert::folder_gone_of(&mut changed.item, thread);
                Some(changed)
            })
            .collect();
        out.push((id.clone(), revs, changed));
    }
    out
}

/// How long after the last input anywhere on the Mac (a key, a click, a
/// scroll or a mouse move, in any app) the user still counts as sitting at
/// it, which keeps phone alerts back for turns not sent from the phone.
const MAC_ACTIVE_WINDOW: Duration = Duration::from_secs(120);

fn should_notify_phone(mac_input_age: Option<Duration>, from: convert::TurnFrom) -> bool {
    match from {
        convert::TurnFrom::Phone => true,
        // The user is at that computer, which hears of it itself.
        convert::TurnFrom::Computer => false,
        convert::TurnFrom::Here => {
            let at_mac = mac_input_age.is_some_and(|age| age < MAC_ACTIVE_WINDOW);
            !at_mac
        }
    }
}

/// Whether thread `id`, live or archived, is kept off connection `conn`: a
/// conversation with no project, and the connection didn't ask for those
/// ([`proto::Feature::Projectless`]: an older app, or another computer).
/// Every lookup for a device asks this (or [`entry_kept_from`]), so one
/// can't reach such a thread by its id.
fn kept_from(conn: u64, id: &str, cx: &App) -> bool {
    !granted(conn, cx).projectless
        && cx
            .try_global::<app_state::AppStateHandle>()
            .is_some_and(|state| state.0.read(cx).is_projectless(id, cx))
}

/// [`kept_from`] for an archive entry, and a connection granted `granted`.
fn entry_kept_from(granted: rich::Granted, entry: &crate::store::ArchivedEntry) -> bool {
    !granted.projectless && entry.projectless
}

/// What a connection that doesn't know of conversations with no project
/// mustn't hear of, beyond the group and its threads' own events
/// ([`for_conn`]).
#[derive(Default)]
struct Hidden {
    /// Parents the summaries sent name that are such conversations, live
    /// or archived ([`Hidden::parents_of`]).
    parents: HashSet<String>,
    /// Such conversations gone from the list: their
    /// [`proto::Event::ThreadRemoved`] (by the summary sent before).
    removed: HashSet<String>,
}

impl Hidden {
    /// The parents `summaries` name that are conversations with no project.
    fn parents_of<'a>(
        summaries: impl IntoIterator<Item = &'a proto::ThreadSummary>,
        cx: &App,
    ) -> Self {
        let Some(state) = cx.try_global::<app_state::AppStateHandle>() else {
            return Self::default();
        };
        let state = state.0.read(cx);
        let parents = summaries
            .into_iter()
            .filter_map(|s| s.parent.as_ref())
            .filter(|parent| state.is_projectless(parent, cx))
            .cloned()
            .collect();
        Hidden { parents, removed: HashSet::new() }
    }
}

/// `event` as a connection granted `granted` gets it: without
/// [`proto::Feature::Projectless`], the project list without the "No
/// project" group, none of its threads (added, changed or removed), and no
/// thread naming one as its parent (shown on its own, as a thread whose
/// parent isn't there, rather than with one the device can't open or
/// restore). `None`: not sent at all.
fn for_conn<'a>(
    event: &'a proto::Event,
    granted: rich::Granted,
    hidden: &Hidden,
) -> Option<std::borrow::Cow<'a, proto::Event>> {
    use std::borrow::Cow;
    if granted.projectless {
        return Some(Cow::Borrowed(event));
    }
    match event {
        proto::Event::Projects { projects } if projects.iter().any(|p| p.projectless) => {
            let projects = projects.iter().filter(|p| !p.projectless).cloned().collect();
            Some(Cow::Owned(proto::Event::Projects { projects }))
        }
        proto::Event::Thread(summary) if summary.project == proto::PROJECTLESS_KEY => None,
        proto::Event::Thread(summary)
            if summary.parent.as_ref().is_some_and(|p| hidden.parents.contains(p)) =>
        {
            let summary = proto::ThreadSummary { parent: None, ..summary.clone() };
            Some(Cow::Owned(proto::Event::Thread(summary)))
        }
        proto::Event::ThreadRemoved { thread } if hidden.removed.contains(thread) => None,
        _ => Some(Cow::Borrowed(event)),
    }
}

/// Drops heavy `ContextUsage` breakdown vecs (`slices`, `message_parts`) from
/// a `ThreadSummary` when sending to a phone that doesn't have the thread open.
/// Keeping the scalar totals avoids composer ring flicker or dismissing an open
/// sheet on reconnect; [`open_thread`] sends the full summary once opened.
fn trim_thread_context<'a>(
    event: std::borrow::Cow<'a, proto::Event>,
    granted: rich::Granted,
    is_open: impl FnOnce(&str) -> bool,
) -> std::borrow::Cow<'a, proto::Event> {
    if granted.computer {
        return event;
    }
    let proto::Event::Thread(summary) = event.as_ref() else {
        return event;
    };
    let has_breakdown = summary
        .context
        .as_ref()
        .is_some_and(|c| !c.slices.is_empty() || !c.message_parts.is_empty());
    if !has_breakdown || is_open(&summary.id) {
        return event;
    }
    let mut owned = event.into_owned();
    if let proto::Event::Thread(summary) = &mut owned
        && let Some(ctx) = &mut summary.context
    {
        ctx.slices.clear();
        ctx.message_parts.clear();
    }
    std::borrow::Cow::Owned(owned)
}

/// Sends `message` as a connection granted `granted` gets it
/// ([`for_conn`] and [`trim_thread_context`]), copying the event only when it
/// differs.
fn send_for(
    out: &Outbox,
    message: &ServerMessage,
    granted: rich::Granted,
    hidden: &Hidden,
    open: Option<&HashMap<String, Vec<u64>>>,
) {
    use std::borrow::Cow;
    let ServerMessage::Event(event) = message else {
        out.send(message);
        return;
    };
    let Some(event) = for_conn(event, granted, hidden) else {
        return;
    };
    let event = trim_thread_context(event, granted, |id| open.is_some_and(|m| m.contains_key(id)));
    match event {
        Cow::Borrowed(_) => out.send(message),
        Cow::Owned(event) => out.send(&ServerMessage::Event(event)),
    }
}

fn mac_input_age(cx: &App) -> Option<Duration> {
    #[cfg(test)]
    if let Some(age) = cx.try_global::<Remote>().and_then(|r| r.test_input_age) {
        return Some(age);
    }
    crate::plugins::screen::mac_input_age(cx)
}

fn broadcast_withdraw(thread_id: &str, cx: &mut App) {
    withdraw_notified(thread_id, false, cx);
}

fn withdraw_notified(thread_id: &str, deleted: bool, cx: &mut App) {
    if !cx.global::<Remote>().notified.contains_key(thread_id) {
        return;
    }
    // A device that wasn't told of it never heard of it. (A deleted one
    // can't be told apart: its id says nothing about it.)
    let projectless = cx
        .try_global::<app_state::AppStateHandle>()
        .is_some_and(|state| state.0.read(cx).is_projectless(thread_id, cx));
    let remote = cx.global_mut::<Remote>();
    let Some(devices) = remote.notified.get_mut(thread_id) else {
        return;
    };
    let message = ServerMessage::Event(proto::Event::WithdrawNotify { thread: thread_id.into() });
    let mut sent = HashSet::new();
    for conn in remote.conns.values() {
        if devices.contains(&conn.device) && (!projectless || conn.granted.projectless) {
            conn.out.send(&message);
            sent.insert(conn.device.clone());
        }
    }
    if deleted {
        remote.notified.remove(thread_id);
    } else {
        devices.retain(|d| !sent.contains(d));
        if devices.is_empty() {
            remote.notified.remove(thread_id);
        }
    }
}

/// An agent asked the user for a secret on `thread_id` ([`crate::secrets`]):
/// alert those that would hear of a prompt there ([`alert`]).
pub fn secret_requested(thread_id: &str, cx: &mut App) {
    if cx.has_global::<Remote>() {
        alert(thread_id, None, cx);
    }
}

/// A secret request on `thread_id` was answered: take its alert back.
pub fn secret_settled(thread_id: &str, cx: &mut App) {
    if cx.has_global::<Remote>() {
        broadcast_withdraw(thread_id, cx);
    }
}

/// Which [`AppEvent`]s may post or withdraw a phone notification.
fn wants_notify_event(event: &AppEvent) -> bool {
    matches!(
        event,
        AppEvent::TurnFinished(_)
            | AppEvent::TurnStarted(_)
            | AppEvent::ThreadDeleted(_)
            | AppEvent::ThreadInput(_)
            | AppEvent::StatusChanged { entered_background: true, needs_input: false, .. }
    )
}

/// A turn ended, a prompt appeared/settled, a new turn started, or a thread
/// went away: notify or withdraw on every connected phone.
fn notify(event: &AppEvent, cx: &mut App) {
    let state = app_state::get(cx);
    let (thread_id, item) = match event {
        AppEvent::TurnStarted(id) => {
            broadcast_withdraw(id, cx);
            return;
        }
        AppEvent::ThreadDeleted(id) => {
            withdraw_notified(id, true, cx);
            return;
        }
        AppEvent::ThreadInput(change) if !change.pending => {
            let remaining = state
                .read(cx)
                .thread(&change.thread, cx)
                .and_then(|t| t.read(cx).pending_prompts().next().map(|(item, _)| item));
            match remaining {
                Some(item) => (change.thread.as_str(), Some(item)),
                None => {
                    broadcast_withdraw(&change.thread, cx);
                    return;
                }
            }
        }
        AppEvent::TurnFinished(id) => (id.as_str(), None),
        AppEvent::ThreadInput(change) => (change.thread.as_str(), Some(change.item)),
        AppEvent::StatusChanged { thread, needs_input, entered_background, .. }
            if *entered_background && !needs_input =>
        {
            broadcast_withdraw(thread, cx);
            return;
        }
        _ => return,
    };
    alert(thread_id, item, cx);
}

/// Alert those that hear of `thread_id`'s news: of prompt `item`, else that
/// its turn finished, or (while it waits on a secret) the fixed "Secret
/// requested", never the secret's name or reason. An app that can't show the
/// request ([`proto::Feature::SecretRequests`]) is told where to answer it.
fn alert(thread_id: &str, item: Option<u64>, cx: &mut App) {
    enum Alert {
        Secret { title: String },
        Note(proto::Notification),
    }

    let (projectless, phones, alert) = {
        let state = cx.global::<app_state::AppStateHandle>().0.read(cx);
        let Some((project, thread)) = (state.projects.iter().chain([&state.projectless]))
            .find_map(|p| p.threads.iter().find(|t| t.read(cx).id == thread_id).map(|t| (p, t)))
        else {
            return;
        };
        // Only to connections that know of conversations with no project.
        let projectless = std::ptr::eq(project, &state.projectless);
        // The audience first: a client with its own policy (another computer,
        // `AllAlerts`) hears of every one; phones only when the turn came from a
        // phone, or from here while this Mac's user isn't at it (never one sent
        // from another computer: the user is there).
        let input_age = mac_input_age(cx);
        let phones = should_notify_phone(input_age, convert::last_turn_from(thread.read(cx)));
        let hears =
            |c: &Conn| hears_alert(c.granted, phones) && (!projectless || c.granted.projectless);
        if !cx.global::<Remote>().conns.values().any(hears) {
            return;
        }
        let secret = item.is_none() && !crate::secrets::requests_for(thread_id, cx).is_empty();
        let alert = if secret {
            Alert::Secret { title: convert::title(thread.read(cx), &project.name) }
        } else {
            let notification = match item {
                None => convert::turn_finished(thread.read(cx), &project.name),
                Some(item) => convert::needs_input(thread.read(cx), item, &project.name),
            };
            let Some(notification) = notification else { return };
            Alert::Note(notification)
        };
        (projectless, phones, alert)
    };
    let hears =
        |c: &Conn| hears_alert(c.granted, phones) && (!projectless || c.granted.projectless);
    let remote = cx.global_mut::<Remote>();
    let notified = remote.notified.entry(thread_id.to_owned()).or_default();
    match alert {
        Alert::Secret { title } => {
            for conn in remote.conns.values().filter(|c| hears(c)) {
                let body = if conn.granted.secrets {
                    "Secret requested"
                } else {
                    "Secret requested. Update the app to answer it here, or answer on the desktop."
                };
                conn.out.send(&ServerMessage::Event(proto::Event::Notify(proto::Notification {
                    thread: thread_id.to_owned(),
                    kind: proto::NotificationKind::NeedsInput,
                    title: title.clone(),
                    body: body.to_owned(),
                })));
                notified.insert(conn.device.clone());
            }
        }
        Alert::Note(notification) => {
            let message = ServerMessage::Event(proto::Event::Notify(notification));
            for conn in remote.conns.values().filter(|c| hears(c)) {
                conn.out.send(&message);
                notified.insert(conn.device.clone());
            }
        }
    }
}

/// Whether a connection granted `granted` gets an alert phones get only if
/// `phones`: one with its own audience policy always does.
fn hears_alert(granted: rich::Granted, phones: bool) -> bool {
    granted.all_alerts || phones
}

// ---- Requests -------------------------------------------------------------------------------

/// How long an op's reply is kept for a retry.
const OP_MEMORY: Duration = Duration::from_secs(10 * 60);
/// Ops remembered per phone.
const MAX_OPS: usize = 256;

/// A request, done once per op id (`NewThread::op`, `Send`'s): a repeat
/// from the same device gets the first reply.
async fn handle(
    conn: u64,
    request: Request,
    permit: &server::Permit,
    cx: &mut AsyncApp,
) -> Result<Response, String> {
    use futures::FutureExt as _;
    let op = match &request {
        Request::Send { op, .. } => op.clone(),
        Request::NewThread(new) => new.op.clone(),
        _ => None,
    };
    let found =
        cx.update(|cx| cx.global::<Remote>().conns.get(&conn).map(|c| (c.device.clone(), c.mode)));
    // Before the op is remembered: a refusal here mustn't be the answer a
    // retry on a full connection gets.
    if let Some((_, mode)) = &found {
        notifications_may(*mode, &request)?;
    }
    let device = found.map(|(device, _)| device);
    let (Some(op), Some(device)) = (op, device) else {
        return answer(conn, request, permit, cx).await;
    };
    let key = (device, op);
    let (done, reply) = futures::channel::oneshot::channel();
    let earlier = cx.update(|cx| {
        let ops = &mut cx.global_mut::<Remote>().ops;
        ops.retain(|_, op| op.at.elapsed() < OP_MEMORY);
        if let Some(op) = ops.get(&key) {
            return Some(op.reply.clone());
        }
        // No more than so many per phone: its own oldest goes, never
        // another phone's.
        let device = &key.0;
        while ops.keys().filter(|(d, _)| d == device).count() >= MAX_OPS {
            let oldest = ops
                .iter()
                .filter(|((d, _), _)| d == device)
                .min_by_key(|(_, op)| op.at)
                .map(|(k, _)| k.clone());
            let Some(oldest) = oldest else { break };
            ops.remove(&oldest);
        }
        ops.insert(key, Op { at: Instant::now(), reply: reply.shared() });
        None
    });
    if let Some(earlier) = earlier {
        return earlier.await.unwrap_or_else(|_| Err("Its first try didn't finish.".into()));
    }
    let result = answer(conn, request, permit, cx).await;
    let _ = done.send(result.clone());
    result
}

/// Whether a connection in `mode` may ask `request`. A notifications
/// connection (what a phone keeps open in the background) only gets
/// [`proto::Event::Notify`]: it may close a thread (nothing to close, but
/// harmless), and nothing else. Not read transcripts or images, start or
/// send to threads, stop them or answer their prompts: those are for the
/// app on screen, a full connection.
fn notifications_may(mode: Mode, request: &Request) -> Result<(), String> {
    match (mode, request) {
        (Mode::Full, _) | (Mode::Notifications, Request::CloseThread { .. }) => Ok(()),
        (Mode::Notifications, _) => {
            Err("A notifications connection only gets notifications: open the app for that.".into())
        }
    }
}

async fn answer(
    conn: u64,
    request: Request,
    permit: &server::Permit,
    cx: &mut AsyncApp,
) -> Result<Response, String> {
    let (device, _mode) = cx
        .update(|cx| {
            let conn = cx.global::<Remote>().conns.get(&conn)?;
            Some((conn.device.clone(), conn.mode))
        })
        .ok_or("This connection is closing.")?;
    match request {
        Request::Hello { .. } => Err("This connection said hello already.".into()),
        Request::Unknown => {
            Err("The remote computer's app doesn't know that request: update it.".into())
        }
        Request::TerminalAttach { view, process } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            let handle = terminals::attach(conn, view, &process, cx)?;
            Ok(Response::TerminalAttached { handle })
        }),
        Request::TerminalDetach { handle } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            terminals::detach(conn, handle, cx).map(|()| Response::Done)
        }),
        Request::TerminalAck { handle, rev } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            terminals::ack(conn, handle, rev, cx).map(|()| Response::Done)
        }),
        Request::TerminalSize { handle, seq, rows, cols, cell_w, cell_h, claim } => {
            cx.update(|cx| {
                allowed(conn, &device, cx)?;
                terminals::size(conn, handle, seq, rows, cols, (cell_w, cell_h), claim, cx)
                    .map(|()| Response::Done)
            })
        }
        Request::TerminalKey { handle, key, modifiers } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            terminals::key(conn, handle, &key, modifiers, cx).map(|()| Response::Done)
        }),
        Request::TerminalText { handle, text } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            terminals::text(conn, handle, &text, cx).map(|()| Response::Done)
        }),
        Request::TerminalPaste { handle, paste, part, last, text } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            terminals::paste(conn, handle, paste, part, last, &text, cx).map(|()| Response::Done)
        }),
        Request::TerminalMouse { handle, size_seq, kind, button, row, col, modifiers } => cx
            .update(|cx| {
                allowed(conn, &device, cx)?;
                terminals::mouse(conn, handle, size_seq, kind, button, (row, col), modifiers, cx)
                    .map(|()| Response::Done)
            }),
        // On the main thread, in order with the connection's other requests.
        Request::TerminalClose { process } => cx.update(|cx| closing::close(conn, &process, cx)),
        Request::TerminalCreate { create, project, thread, boot } => {
            let plan = cx.update(|cx| {
                allowed(conn, &device, cx)?;
                terminals::plan_create(
                    conn,
                    create,
                    project.as_deref(),
                    thread.as_deref(),
                    boot.as_deref(),
                    cx,
                )
            })?;
            // Whether the project's folder is there: off the main thread.
            let (plan, folder) = cx
                .background_executor()
                .spawn(async move {
                    let folder = plan.folder();
                    (plan, folder)
                })
                .await;
            let folder = folder?;
            cx.update(|cx| {
                allowed(conn, &device, cx)?;
                terminals::finish_create(plan, folder, cx)
            })
        }
        Request::MountView {
            view,
            show,
            props,
            width,
            height,
            form_factor,
            project,
            thread,
            slot,
        } => {
            cx.update(|cx| {
                allowed(conn, &device, cx)?;
                let size = (width, height);
                let mount = views::Mount { show, props, size, form_factor, project, thread, slot };
                match views::mount(conn, view, mount, cx) {
                    Ok(()) => Ok(Response::Done),
                    // Not an error: the phone mounts it again once a
                    // catalog offers it (after a restart, plugins load
                    // after the phone is back).
                    Err(views::Refused::NotOffered(reason)) => {
                        let gone = proto::Event::ViewGone { view, reason, not_offered: true };
                        if let Some(c) = cx.global::<Remote>().conns.get(&conn) {
                            c.out.send(&ServerMessage::Event(gone));
                        }
                        Ok(Response::Done)
                    }
                    Err(views::Refused::Error(reason)) => Err(reason),
                }
            })
        }
        Request::ResizeView { view, width, height } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            views::resize(conn, view, (width, height), cx)?;
            Ok(Response::Done)
        }),
        Request::UnmountView { view } => cx.update(|cx| {
            views::unmount(conn, view, cx);
            Ok(Response::Done)
        }),
        Request::ViewAction { view, rev: _, action } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            views::action(conn, view, action, cx)?;
            Ok(Response::Done)
        }),
        Request::Icon { name } => {
            // A plugin's own ("<plugin id>/<name>"): its bytes from the
            // instance serving it, read here; parsed off the main thread.
            let plugin = if name.contains('/') {
                Some(cx.update(|cx| crate::plugins::registry::icon(&name, cx)))
            } else {
                None
            };
            let scene = cx
                .background_executor()
                .spawn(async move {
                    match plugin {
                        Some(svg) => views::plugin_icon(svg.as_deref()),
                        None => views::icon(&name),
                    }
                })
                .await;
            Ok(Response::Icon { scene })
        }
        Request::ViewInput { view, input, text, cursor, seq, reset, event } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            let input = views::Input { id: input, text, cursor, seq, reset, event };
            views::input(conn, view, input, cx)?;
            Ok(Response::Done)
        }),
        Request::ListRows { view, list, keys } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            views::list_rows(conn, view, &list, keys, cx)?;
            Ok(Response::Done)
        }),
        Request::ViewCommand { view, command } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            views::run_command(conn, view, command, cx)?;
            Ok(Response::Done)
        }),
        Request::ViewKey { view, key } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            views::view_key(conn, view, &key, cx)?;
            Ok(Response::Done)
        }),
        Request::FocusView { view } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            views::focus_view(conn, view, cx)?;
            Ok(Response::Done)
        }),
        Request::ViewKeybindings { view, keys } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            views::view_keybindings(conn, view, keys, cx)?;
            Ok(Response::Done)
        }),
        Request::ViewHover { view, action, hovered } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            views::hover(conn, view, &action, hovered, cx)?;
            Ok(Response::Done)
        }),
        Request::ViewSlide { view, slider, stop } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            views::slide(conn, view, &slider, stop, cx)?;
            Ok(Response::Done)
        }),
        Request::ViewSplit { view, split, sizes } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            views::split(conn, view, split, sizes, cx)?;
            Ok(Response::Done)
        }),
        Request::ViewDrop { view, target, payload, edge, reference, .. } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            views::drop(conn, view, views::Dropped { target, payload, edge, reference }, cx)?;
            Ok(Response::Done)
        }),
        Request::ViewInputKey { view, input, key, text, cursor, seq, reset } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            let input = views::Input {
                id: input,
                text,
                cursor,
                seq,
                reset,
                event: proto::InputEvent::Changed,
            };
            views::input_key(conn, view, input, key, cx)?;
            Ok(Response::Done)
        }),
        Request::TerminalScreen { view, process } => {
            // It replays the process's output through an emulator: off the
            // main thread, one at a time per terminal. Claimed first, so a
            // refused request leaves the phone to be told of new output.
            let serving = views::Serving::claim(conn, view, format!("terminal:{process}"))?;
            let plugin = cx.update(|cx| {
                allowed(conn, &device, cx)?;
                views::terminal(conn, view, &process, cx)
            })?;
            on_own_thread(move || {
                let _serving = serving;
                views::terminal_screen(&plugin, &process)
            })
            .await
        }
        Request::FileLines { view, file, start, count } => {
            let (plugin, language) = cx.update(|cx| {
                allowed(conn, &device, cx)?;
                let plugin = views::file(conn, view, cx)?;
                let language = crate::ui::file_view::language(&plugin, file, cx);
                Ok::<_, String>((plugin, language))
            })?;
            // A read of the file: off the main thread, one at a time per file.
            let serving = views::Serving::claim(conn, view, format!("file:{file}"))?;
            on_own_thread(move || {
                let _serving = serving;
                views::file_lines(&plugin, file, start, count, language)
            })
            .await
        }
        Request::Models { cwd } => {
            // Which project's defaults: resolved off the main thread, as for
            // a new thread; a folder that's in none gets the global default.
            let projects = project_paths(cx);
            let composer_hidden = cx.update(|cx| {
                crate::plugins::registry::instance(COMPOSER_PLUGIN, cx).and_then(|instance| {
                    instance
                        .try_borrow_mut()
                        .ok()
                        .map(|mut i| i.state().kv.get(HIDDEN_MODELS_KEY).cloned())
                })
            });
            let (dir, raw_hidden) = match (cwd, composer_hidden) {
                (None, Some(raw)) => (None, raw),
                (cwd, composer_hidden) => {
                    cx.background_executor()
                        .spawn(async move {
                            let dir = cwd.and_then(|cwd| models_dir(&cwd, &projects));
                            let raw_hidden = match composer_hidden {
                                Some(raw) => raw,
                                None => crate::plugins::config::load_kv(COMPOSER_PLUGIN)
                                    .remove(HIDDEN_MODELS_KEY),
                            };
                            (dir, raw_hidden)
                        })
                        .await
                }
            };
            let hidden = parse_hidden_models(raw_hidden.as_deref());
            Ok(cx.update(|cx| models(dir.as_deref(), &hidden, cx)))
        }
        Request::Archived { query, project, limit, offset, families, under } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            let (query, under) = (query.as_deref(), under.as_deref());
            Ok(match project.as_deref() {
                Some(project) if families => {
                    archive::families(conn, project, query, under, limit, offset, cx)
                }
                project => archive::list(conn, query, project, limit, offset, cx),
            })
        }),
        Request::OpenArchived { thread, archive_gen, last } => {
            let slice = archive::Slice::Last(last);
            archive::read(conn, &device, thread, archive_gen, slice, cx).await
        }
        Request::EarlierArchived { thread, archive_gen, before, count } => {
            let slice = archive::Slice::Before { item: before, count };
            archive::read(conn, &device, thread, archive_gen, slice, cx).await
        }
        Request::ArchiveThread { thread, force } => {
            archive::archive(conn, &device, thread, force, cx).await
        }
        Request::UnarchiveThread { thread, archive_gen } => {
            archive::unarchive(conn, &device, thread, archive_gen, cx).await
        }
        Request::DeleteArchivedThread { thread, archive_gen } => {
            cx.update(|cx| archive::delete(conn, &device, &thread, archive_gen, cx))
        }
        Request::OpenThread { thread, last } => {
            let entity = loaded(conn, &thread, cx).await?;
            cx.update(|cx| {
                allowed(conn, &device, cx)?;
                open_thread(conn, thread, &entity, last, cx)
            })
        }
        Request::CloseThread { thread } => {
            cx.update(|cx| {
                if let Some(conn) = cx.global_mut::<Remote>().conns.get_mut(&conn) {
                    conn.open.remove(&thread);
                }
            });
            Ok(Response::Done)
        }
        Request::EarlierItems { thread, before, count } => {
            let entity = loaded(conn, &thread, cx).await?;
            cx.update(|cx| {
                allowed(conn, &device, cx)?;
                earlier_items(conn, thread, &entity, before, count, cx)
            })
        }
        Request::MarkSeen { thread } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            mark_seen(conn, &thread, cx)
        }),
        Request::ItemDetail(request) => {
            let entity = loaded(conn, &request.thread, cx).await?;
            let step = cx.update(|cx| {
                allowed(conn, &device, cx)?;
                item_detail(conn, &request, &entity, cx)
            })?;
            match step {
                rich::DetailStep::Chunk(chunk) => Ok(Response::ItemDetail(chunk)),
                rich::DetailStep::Write(value) => {
                    let text: Arc<str> =
                        on_own_thread(move || Ok(rich::held_text(value.to_string()))).await?;
                    cx.update(|cx| hold_detail(conn, &request, text, cx)).map(Response::ItemDetail)
                }
            }
        }
        Request::IssueSearch { project, query } => mentions::search(conn, project, query, cx).await,
        Request::NewThread(mut new) => {
            if !new.mentions.is_empty() {
                let project = if new.projectless { String::new() } else { new.cwd.clone() };
                mentions::resolve_message(conn, &mut new.prompt, &new.mentions, project, cx)
                    .await?;
            }
            new_thread(new, conn, &device, cx).await
        }
        Request::Hal { args, from, cwd } => hal::run(conn, args, from, cwd, cx).await,
        request @ (Request::AddProject { .. } | Request::RemoveProject { .. }) => {
            projects::request(conn, &device, request, cx).await
        }
        Request::Commands { thread, cwd, model, skills } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            completion_granted(conn, cx)?;
            commands(conn, thread, cwd, model, skills, cx)
        }),
        Request::SearchFiles { cwd, query, limit } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            completion_granted(conn, cx)?;
            let path = served_folder(conn, &cwd, cx)?;
            crate::project::ensure(&path, cx);
            let limit = limit.min(proto::MAX_FILE_MATCHES) as usize;
            let paths = crate::project::search_files(&path, &query, limit, cx);
            Ok(Response::Files { paths })
        }),
        Request::PaneResult { op, result } => {
            cx.update(|cx| hal::pane_result(conn, &op, result, cx));
            Ok(Response::Done)
        }
        Request::ThreadMessageResult { op, error } => {
            cx.update(|cx| hal::result(conn, &op, error, cx));
            Ok(Response::Done)
        }
        Request::Send { thread, mut text, images, queue, mentions, .. } => {
            let entity = loaded(conn, &thread, cx).await?;
            if !mentions.is_empty() {
                let project = cx
                    .update(|cx| app_state::get(cx).read(cx).project_of(&entity))
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                mentions::resolve_message(conn, &mut text, &mentions, project, cx).await?;
                cx.update(|cx| find(conn, &thread, cx))?;
            }
            cx.update(|cx| {
                allowed(conn, &device, cx)?;
                // Queued, it waits for the turn that asked to end, like any
                // other. An idle thread's prompt (a background agent's) has
                // no turn to wait for.
                let t = entity.read(cx);
                if t.has_pending_permission() && !(queue && t.is_running()) {
                    return Err("The thread is waiting for an answer to its question first.".into());
                }
                if text.trim().is_empty() && images.is_empty() {
                    return Err("Nothing to send.".into());
                }
                // Ready first, so a failure doesn't lose the uploads.
                entity.update(cx, |t, _| t.prepare_history())?;
                let attachments = take_uploads(&device, &images, cx)?;
                let envelope = from_device(&device, granted(conn, cx).computer);
                entity.update(cx, |t, cx| {
                    if queue {
                        t.queue_with(text, attachments, envelope, cx);
                    } else {
                        t.send_with(text, attachments, envelope, cx);
                    }
                    Ok(Response::Done)
                })
            })
        }
        Request::Stop { thread } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            find(conn, &thread, cx)?.update(cx, |t, cx| t.interrupt(cx))?;
            Ok(Response::Done)
        }),
        Request::Unqueue { thread, message } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            find(conn, &thread, cx)?.update(cx, |t, cx| {
                let _ = t.unqueue(message, cx);
            });
            Ok(Response::Done)
        }),
        Request::SetModel { thread, model, effort, handover, account } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            let entity = find(conn, &thread, cx)?;
            let t = entity.read(cx);
            let started = t.has_started().then(|| t.effective_provider(cx)).flatten();
            let switch = model_switch(
                &model,
                effort.as_deref(),
                t.effort.as_deref(),
                started.as_deref(),
                handover.then(|| t.can_hand_over()),
                &switchable(cx),
            )?;
            // The account is the target model's provider's: checked first,
            // so a refused one changes nothing, and set after the switch,
            // so the departing session isn't moved. A switch that didn't
            // happen (a refused handover) leaves the account alone too.
            if let Some(id) = &account {
                crate::agent::accounts::check_new(id, Some(&model), cx)?;
            }
            entity.update(cx, |t, cx| {
                t.set_model_and_account(model, account, cx)?;
                t.set_effort(switch.effort, cx)
            })?;
            Ok(Response::Done)
        }),
        Request::SetEffort { thread, effort } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            let entity = find(conn, &thread, cx)?;
            let t = entity.read(cx);
            let model = t.effective_model(cx);
            let catalog = crate::agent::plugins::catalog();
            let view =
                convert::thread_model(model.as_deref(), t.resolved_model.as_deref(), &catalog);
            effort_ok(&effort, view.as_ref())?;
            entity.update(cx, |t, cx| t.set_effort(Some(effort), cx))?;
            Ok(Response::Done)
        }),
        Request::SetMode { thread, mode } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            let mode = permission_mode(mode).ok_or(UNKNOWN_MODE)?;
            find(conn, &thread, cx)?.update(cx, |t, cx| t.set_mode(mode, cx))?;
            Ok(Response::Done)
        }),
        Request::MoveThreadToFolder { thread, folder } => {
            // Tidying may resolve the path on disk: off the main thread.
            let tidy = cx
                .background_executor()
                .spawn(async move { app_state::move_folder(Path::new(&folder)) })
                .await;
            cx.update(|cx| {
                allowed(conn, &device, cx)?;
                find(conn, &thread, cx)?;
                let folder = tidy?;
                app_state::get(cx)
                    .update(cx, |s, cx| s.move_thread_to_folder(&thread, &folder, cx))?;
                Ok(Response::Done)
            })
        }
        request @ (Request::AnswerApproval { .. } | Request::NotificationAction { .. }) => cx
            .update(|cx| {
                allowed(conn, &device, cx)?;
                if !granted(conn, cx).approvals {
                    return Err("Update the app on this computer to do that.".into());
                }
                approvals::request(request, cx)
            }),
        Request::ThreadOp { thread, op } => cx.update(|cx| {
            allowed(conn, &device, cx)?;
            if !granted(conn, cx).thread_ops {
                return Err("Update the app on this computer to do that.".into());
            }
            thread_op(conn, &thread, op, cx)
        }),
        Request::AnswerPermission { thread, item, allow, remember } => {
            let entity = loaded(conn, &thread, cx).await?;
            cx.update(|cx| {
                allowed(conn, &device, cx)?;
                entity.update(cx, |t, cx| {
                    let (ix, can_remember) = pending_tool(t, item, false)?;
                    // "Always allow" only where the agent offered a rule for it.
                    t.answer_permission(ix, allow, remember && can_remember, cx)?;
                    Ok(Response::Done)
                })
            })
        }
        Request::AnswerSecret { thread, secret, value } => {
            cx.update(|cx| allowed(conn, &device, cx))?;
            crate::secrets::answer(&thread, &secret, value.map(|v| v.0), cx).await?;
            Ok(Response::Done)
        }
        Request::AnswerQuestion { thread, item, answers } => {
            let entity = loaded(conn, &thread, cx).await?;
            cx.update(|cx| {
                allowed(conn, &device, cx)?;
                entity.update(cx, |t, cx| {
                    let (ix, _) = pending_tool(t, item, true)?;
                    let answers = answers.into_iter().map(|a| (a.question, a.answer)).collect();
                    t.answer_question(ix, answers, cx)?;
                    Ok(Response::Done)
                })
            })
        }
        Request::Image { image, max_px } => {
            let source = cx.update(|cx| {
                allowed(conn, &device, cx)?;
                let images = &cx.global::<Remote>().images;
                if let Some(png) = images.copied_for(&image, conn) {
                    Ok(Served::Copied(png))
                } else if let Some(source) = views::offered_image(conn, &image.0, cx) {
                    // A view's picture, only for a connection it was sent
                    // to: exactly what it was sent as.
                    Ok(match source {
                        convert::Staged::File(path) => Served::File(path),
                        convert::Staged::Web(url) => Served::Web(url),
                    })
                } else if let Some(path) = images.get(&image) {
                    Ok(Served::File(path.to_path_buf()))
                } else {
                    Err("No such image.".to_owned())
                }
            })?;
            // On a thread of its own: it may wait for room for the reply
            // (the connection's other replies being written) before reading
            // the file, so a phone asking for many big images at once holds
            // no more than the connection's limit of them in memory. A web
            // picture also waits for its download.
            let permit = permit.clone();
            match source {
                Served::File(path) => {
                    on_own_thread(move || read_image(&path, max_px, &permit)).await
                }
                Served::Web(url) => on_own_thread(move || web_image(&url, max_px, &permit)).await,
                Served::Copied(png) => {
                    on_own_thread(move || copied_image(&png, max_px, &permit)).await
                }
            }
        }
        Request::Document { document } => {
            let path = cx.update(|cx| {
                allowed(conn, &device, cx)?;
                if !granted(conn, cx).documents {
                    return Err("Update the app on this computer to do that.".to_owned());
                }
                // Only a PDF ref this computer handed out.
                let images = &cx.global::<Remote>().images;
                (images.get(&document))
                    .filter(|_| convert::Images::is_document(&document))
                    .map(std::path::Path::to_path_buf)
                    .ok_or_else(|| "No such document.".to_owned())
            })?;
            let permit = permit.clone();
            on_own_thread(move || read_document(&path, &permit)).await
        }
        Request::Upload { name, media_type, data_base64 } => {
            let attachment = cx
                .background_executor()
                .spawn(async move {
                    if !matches!(
                        media_type.as_str(),
                        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
                    ) {
                        return Err(format!(
                            "The remote computer takes PNG, JPEG, GIF or WebP images, not {media_type}."
                        ));
                    }
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(data_base64.as_bytes())
                        .map_err(|err| format!("The image didn't arrive whole: {err}"))?;
                    crate::attachments::store_bytes(bytes, &media_type, name)
                        .map_err(|err| format!("Couldn't keep the image: {err:#}"))
                })
                .await?;
            let id = devices::random_hex(16);
            cx.update(|cx| {
                if let Err(err) = allowed(conn, &device, cx) {
                    drop_upload(attachment);
                    return Err(err);
                }
                let uploads = &mut cx.global_mut::<Remote>().uploads;
                uploads.push_back((id.clone(), device, attachment));
                while uploads.len() > MAX_UPLOADS {
                    if let Some((_, _, old)) = uploads.pop_front() {
                        drop_upload(old);
                    }
                }
                Ok(Response::Uploaded { upload: proto::Upload(id) })
            })
        }
    }
}

/// [`Request::ThreadOp`] `op` on `thread`, through the code the sidebar
/// and the conversation run here. A fork stays out of this window.
fn thread_op(
    conn: u64,
    thread: &str,
    op: proto::ThreadOp,
    cx: &mut App,
) -> Result<Response, String> {
    use proto::ThreadOp as Op;
    let entity = find(conn, thread, cx)?;
    let done = Ok(Response::Done);
    match op {
        // An empty title changes nothing, as on this computer.
        Op::Rename { title } => {
            entity.update(cx, |t, cx| t.rename(&title, cx));
            done
        }
        Op::Background { on } => {
            entity.update(cx, |t, cx| t.set_background(on, cx));
            done
        }
        Op::StopTask { task } => entity.update(cx, |t, cx| t.stop_task(&task, cx)).and(done),
        Op::SendQueued { message } => {
            entity.update(cx, |t, cx| t.send_queued(message, cx));
            done
        }
        Op::Fork { at, id } => {
            let state = app_state::get(cx);
            if let Some(id) = &id {
                uuid::Uuid::parse_str(id).map_err(|err| format!("A fork's id is a UUID: {err}"))?;
                // Sent again (its answer was lost): it forked already.
                if state.read(cx).thread(id, cx).is_some() {
                    return Ok(Response::ThreadStarted { thread: id.clone() });
                }
            }
            let fork = state.update(cx, |s, cx| match at {
                Some(item) => s.fork_thread_at(thread, item, id, false, cx),
                None => s.fork_thread(thread, false, cx),
            })?;
            Ok(Response::ThreadStarted { thread: fork.read(cx).id.clone() })
        }
        Op::Unknown => Err("Update the app on this computer to do that.".into()),
    }
}

/// What connection `conn` granted (none if it's gone).
fn granted(conn: u64, cx: &App) -> rich::Granted {
    cx.global::<Remote>().conns.get(&conn).map(|c| c.granted).unwrap_or_default()
}

/// [`Request::OpenThread`]: the last `last` items of `thread`, and its
/// deltas from now on. Marks it seen, unless the connection opens apart
/// from seeing ([`rich::Granted::seen_apart`]).
fn open_thread(
    conn: u64,
    thread: String,
    entity: &gpui::Entity<crate::thread::Thread>,
    last: u32,
    cx: &mut App,
) -> Result<Response, String> {
    let granted = granted(conn, cx);
    let state = app_state::get(cx);
    let revs = state.read(cx).item_revs(&thread).to_vec();
    let mut images = std::mem::take(&mut cx.global_mut::<Remote>().images);
    let t = entity.read(cx);
    let history = t.history()?;
    let start = history.len().saturating_sub(last.min(MAX_ITEMS) as usize);
    let mut items = rich::items(history, &revs, start..history.len(), &t.cwd, &mut images, granted);
    convert::folder_gone(&mut items, t);
    let mut send_full_context = None;
    let remote = cx.global_mut::<Remote>();
    remote.images = images;
    if let Some(conn) = remote.conns.get_mut(&conn) {
        let was_open = conn.open.insert(thread.clone(), revs).is_some();
        if !was_open
            && !conn.granted.computer
            && let Some(summary) = remote.sent_threads.get(&thread)
            && summary
                .context
                .as_ref()
                .is_some_and(|c| !c.slices.is_empty() || !c.message_parts.is_empty())
        {
            send_full_context = Some((conn.out.clone(), conn.granted, summary.clone()));
        }
    }
    if let Some((out, granted, summary)) = send_full_context {
        let hidden = Hidden::parents_of([&summary], cx);
        let event = proto::Event::Thread(summary);
        if let Some(event) = for_conn(&event, granted, &hidden) {
            out.send(&ServerMessage::Event(event.into_owned()));
        }
    }
    if granted.open_marks_seen() {
        state.update(cx, |s, cx| s.mark_seen(&thread, cx));
    }
    Ok(Response::Transcript(proto::Transcript { thread, items, earlier: start as u64 }))
}

/// [`Request::EarlierItems`]: up to `count` items of `thread` before item
/// `before`.
fn earlier_items(
    conn: u64,
    thread: String,
    entity: &gpui::Entity<crate::thread::Thread>,
    before: u64,
    count: u32,
    cx: &mut App,
) -> Result<Response, String> {
    let granted = granted(conn, cx);
    let revs = app_state::get(cx).read(cx).item_revs(&thread).to_vec();
    let mut images = std::mem::take(&mut cx.global_mut::<Remote>().images);
    let t = entity.read(cx);
    let history = t.history()?;
    let found = history.iter().position(|item| item.id == before);
    let result = found.ok_or_else(|| "That item isn't in the thread.".to_owned()).map(|end| {
        let start = end.saturating_sub(count.min(MAX_ITEMS) as usize);
        let mut items = rich::items(history, &revs, start..end, &t.cwd, &mut images, granted);
        convert::folder_gone(&mut items, t);
        Response::Transcript(proto::Transcript { thread, items, earlier: start as u64 })
    });
    cx.global_mut::<Remote>().images = images;
    result
}

/// [`Request::MarkSeen`]: the user looked at the thread without opening it
/// (a phone's At a glance), or a connection that opens apart from seeing
/// says it was seen.
fn mark_seen(conn: u64, thread: &str, cx: &mut App) -> Result<Response, String> {
    find(conn, thread, cx)?;
    app_state::get(cx).update(cx, |s, cx| s.mark_seen(thread, cx));
    Ok(Response::Done)
}

/// [`Request::ItemDetail`]: a chunk of an item's detail, for a connection
/// that asked for details, or the value to write out first. The chunks after
/// the first are cut from the text held for them ([`hold_detail`]).
fn item_detail(
    conn: u64,
    request: &proto::DetailRequest,
    entity: &gpui::Entity<crate::thread::Thread>,
    cx: &mut App,
) -> Result<rich::DetailStep, String> {
    if !granted(conn, cx).detail {
        return Err("This connection didn't ask for item details.".into());
    }
    let remote = cx.global::<Remote>();
    let held =
        remote.held_detail.as_ref().filter(|h| h.is_for(conn, request)).map(|h| h.text.clone());
    let revs = app_state::get(cx).read(cx).item_revs(&request.thread);
    let history = entity.read(cx).history()?;
    let step = rich::detail_chunk(history, revs, request, held.as_deref())?;
    if held.is_some() && matches!(&step, rich::DetailStep::Chunk(chunk) if chunk.done()) {
        cx.global_mut::<Remote>().held_detail = None;
    }
    Ok(step)
}

/// The first chunk of a detail written out off the main thread, holding
/// `text` for the chunks after it (in place of any other held).
fn hold_detail(
    conn: u64,
    request: &proto::DetailRequest,
    text: Arc<str>,
    cx: &mut App,
) -> Result<proto::DetailChunk, String> {
    let chunk = rich::chunk_of(&text, request)?;
    cx.global_mut::<Remote>().held_detail = (!chunk.done()).then(|| rich::HeldDetail {
        conn,
        thread: request.thread.clone(),
        item: request.item,
        rev: request.rev,
        part: request.part,
        text,
    });
    Ok(chunk)
}

/// Run `f` on a thread of its own (it may block a while, which mustn't tie
/// up the background executor's few threads) and wait for its answer.
async fn on_own_thread<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::Builder::new()
        .name("remote-read".into())
        .spawn(move || {
            let _ = tx.send(f());
        })
        .map_err(|err| format!("The remote computer couldn't start reading it: {err}"))?;
    rx.await.unwrap_or_else(|_| Err("The remote computer couldn't read it.".into()))
}

/// An image file for [`Request::Image`]: room for its reply reserved first
/// (`permit`, waiting while the connection's other replies are written),
/// then read, and shrunk to `max_px` if that asks for less (see
/// [`thumbnail::reply`]). Blocks: not on the main thread.
fn read_image(
    path: &std::path::Path,
    max_px: Option<u32>,
    permit: &server::Permit,
) -> Result<Response, String> {
    use std::io::Read as _;
    let media_type =
        crate::attachments::media_type_for(path).ok_or("That isn't an image.")?.to_owned();
    // The app's own secrets (the phones' tokens) are never served, whatever
    // handed out the ref (`Images::file` promises this check).
    if is_secret(path) {
        return Err("No such image.".into());
    }
    let (file, meta) = crate::plugins::fs::open_regular_file(path)
        .map_err(|err| format!("Couldn't read it: {err}"))?;
    if meta.len() > MAX_IMAGE {
        return Err("That image is too big to send.".into());
    }
    // What the reply will take: the bytes in base64, and room for the rest.
    permit.reserve(reply_size(meta.len()))?;
    let mut bytes = Vec::new();
    file.take(MAX_IMAGE)
        .read_to_end(&mut bytes)
        .map_err(|err| format!("Couldn't read it: {err}"))?;
    Ok(thumbnail::reply(&bytes, media_type, None, max_px))
}

/// A PDF for [`Request::Document`], at most [`proto::MAX_DOCUMENT_BYTES`]:
/// room for its reply reserved first, then read. Blocks: not on the main
/// thread.
fn read_document(path: &std::path::Path, permit: &server::Permit) -> Result<Response, String> {
    use std::io::Read as _;
    // The app's own secrets are never served, whatever handed out the ref.
    if is_secret(path) {
        return Err("No such document.".into());
    }
    let (file, meta) = crate::plugins::fs::open_regular_file(path)
        .map_err(|err| format!("Couldn't read it: {err}"))?;
    if meta.len() > proto::MAX_DOCUMENT_BYTES {
        return Err("That document is too big to send.".into());
    }
    permit.reserve(reply_size(meta.len()))?;
    let mut bytes = Vec::new();
    file.take(proto::MAX_DOCUMENT_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|err| format!("Couldn't read it: {err}"))?;
    let data_base64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(Response::Document { data_base64 })
}

/// A picture a desktop view copied, for [`Request::Image`], shrunk to
/// `max_px` if that asks for less. Blocks: not on the main thread.
fn copied_image(
    png: &[u8],
    max_px: Option<u32>,
    permit: &server::Permit,
) -> Result<Response, String> {
    let len = u64::try_from(png.len()).unwrap_or(u64::MAX);
    if len > MAX_IMAGE {
        return Err("That image is too big to send.".into());
    }
    permit.reserve(reply_size(len))?;
    Ok(thumbnail::reply(png, "image/png".into(), None, max_px))
}

/// What an image ref handed out stands for.
enum Served {
    File(std::path::PathBuf),
    /// A picture a desktop view copied ([`convert::Images::copied`]).
    Copied(std::sync::Arc<[u8]>),
    /// A web picture's URL ([`convert::Images::web`]).
    Web(String),
}

/// A web picture for [`Request::Image`], fetched first if it isn't yet
/// (see [`crate::ui::remote_image::for_phone`]), and shrunk to `max_px`
/// if that asks for less. Blocks: not on the main thread.
fn web_image(url: &str, max_px: Option<u32>, permit: &server::Permit) -> Result<Response, String> {
    let picture =
        crate::ui::remote_image::for_phone(url, MAX_IMAGE, |len| permit.reserve(reply_size(len)))?;
    Ok(thumbnail::reply(&picture.bytes, picture.media_type.to_owned(), picture.scale, max_px))
}

/// About how big [`Response::Image`]'s reply is for a file of `len` bytes:
/// its base64, and room for the JSON around it.
fn reply_size(len: u64) -> usize {
    usize::try_from(len.div_ceil(3) * 4 + 256).unwrap_or(usize::MAX)
}

/// The connection is still open and its phone still paired: checked last
/// thing before acting, as either may have gone while a request waited.
fn allowed(conn: u64, device: &str, cx: &App) -> Result<(), String> {
    if cx.global::<Remote>().conns.contains_key(&conn) && still_paired(device) {
        Ok(())
    } else {
        Err("This device isn't paired with the remote computer any more.".into())
    }
}

/// How a message the user typed on paired device `device` is sent: marked
/// as theirs, from that device (the label in the transcript, the line the
/// agent reads), and trusted, so a lone slash command runs as it would typed
/// here. `computer`: the device said it is another computer running
/// Halicarnassus ([`proto::Feature::Computer`]), so the agent reads
/// "Halicarnassus on …" rather than "the mobile app on …".
fn from_device(device: &str, computer: bool) -> Envelope {
    let name = SHARED.devices.peek().as_ref().and_then(|d| d.name(device));
    device_envelope(device, name, computer)
}

fn device_envelope(device: &str, name: Option<String>, computer: bool) -> Envelope {
    let fallback = if computer { "another computer" } else { "a phone" };
    let name = name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| fallback.to_owned());
    Envelope {
        sender: Some(crate::thread::Sender::Mobile { device: device.to_owned(), name, computer }),
        trusted: true,
        ..Envelope::default()
    }
}

fn find(conn: u64, id: &str, cx: &App) -> Result<gpui::Entity<crate::thread::Thread>, String> {
    app_state::get(cx)
        .read(cx)
        .thread(id, cx)
        .filter(|_| !kept_from(conn, id, cx))
        .ok_or_else(|| "There's no such thread (it may have been archived).".to_owned())
}

/// Refuses a connection not granted [`proto::Feature::Completion`].
fn completion_granted(conn: u64, cx: &App) -> Result<(), String> {
    if granted(conn, cx).completion { Ok(()) } else { Err(NOT_GRANTED.into()) }
}

/// What a connection asks for without the feature that has it.
const NOT_GRANTED: &str = "This connection didn't ask for that.";

/// [`Request::Commands`]: the `/` menu this computer's composer shows for
/// `thread`, or for a new thread in project `cwd` on `model`'s provider.
fn commands(
    conn: u64,
    thread: Option<String>,
    cwd: Option<String>,
    model: Option<String>,
    skills: bool,
    cx: &mut App,
) -> Result<Response, String> {
    let (path, provider, own) = match (thread, cwd) {
        (Some(thread), _) => {
            let entity = find(conn, &thread, cx)?;
            let t = entity.read(cx);
            (t.cwd.clone(), t.effective_provider(cx), t.session_skills().map(<[String]>::to_vec))
        }
        (None, Some(cwd)) => {
            let path = served_folder(conn, &cwd, cx)?;
            let model = model.or_else(|| crate::agent::plugins::default_model(cx));
            (path, model.as_deref().and_then(crate::agent::plugins::provider_of), None)
        }
        (None, None) => return Err("Which thread or folder?".into()),
    };
    let Some(provider) = provider.filter(|p| crate::agent::plugins::available(p, cx)) else {
        return Ok(Response::Commands { commands: Vec::new() });
    };
    if crate::project::needs_probe(&path, &provider, cx) {
        crate::project::probe_commands(path.clone(), provider.clone(), cx);
    }
    let commands = crate::project::menu_commands(&path, &provider, own.as_deref(), skills, cx)
        .into_iter()
        .map(|c| proto::Command {
            name: c.name,
            description: c.description,
            argument_hint: c.argument_hint,
        })
        .collect();
    Ok(Response::Commands { commands })
}

/// `cwd` if it's a folder this computer lists to connection `conn`: a
/// project's, or the folder a thread it may see works in.
fn served_folder(conn: u64, cwd: &str, cx: &App) -> Result<PathBuf, String> {
    let path = PathBuf::from(cwd);
    let state = app_state::get(cx).read(cx);
    let listed = state.project_paths().contains(&path)
        || state.all_threads().any(|t| {
            let t = t.read(cx);
            t.cwd == path && !kept_from(conn, &t.id, cx)
        });
    if listed { Ok(path) } else { Err(format!("{cwd} isn't a folder this computer lists.")) }
}

/// The thread, with its transcript read in (in the background, if it
/// wasn't: the main thread doesn't wait on the database).
async fn loaded(
    conn: u64,
    id: &str,
    cx: &mut AsyncApp,
) -> Result<gpui::Entity<crate::thread::Thread>, String> {
    let thread = cx.update(|cx| find(conn, id, cx))?;
    if let Some(load) = cx.update(|cx| thread.update(cx, |t, cx| t.load_history(cx))) {
        load.await?;
    }
    Ok(thread)
}

/// The index of the tool at `item` if a prompt (`question`: a question)
/// still waits on it, and whether "always allow" is on offer for it.
fn pending_tool(
    thread: &crate::thread::Thread,
    item: u64,
    question: bool,
) -> Result<(usize, bool), String> {
    let ix = thread.item_index(item).ok_or("That item isn't in the thread.")?;
    let waiting = thread.history()?.get(ix).and_then(|i| match &i.kind {
        ItemKind::Tool(tool) if (tool.name == convert::QUESTION_TOOL) == question => {
            match &tool.permission {
                Some(PermissionState::Pending(request)) => Some(!request.suggestions.is_empty()),
                _ => None,
            }
        }
        _ => None,
    });
    if let Some(can_remember) = waiting {
        Ok((ix, can_remember))
    } else if question {
        Err("No question waits there (it may have been answered on the remote computer).".into())
    } else {
        Err("No permission prompt waits there (it may have been answered on the remote computer)."
            .into())
    }
}

/// The attachments `uploads` stand for, taken out of the waiting list.
fn take_uploads(
    device: &str,
    uploads: &[proto::Upload],
    cx: &mut App,
) -> Result<Vec<Attachment>, String> {
    let waiting = &mut cx.global_mut::<Remote>().uploads;
    let known = uploads.iter().all(|u| waiting.iter().any(|(id, d, _)| *id == u.0 && d == device));
    if !known {
        return Err(proto::UPLOAD_LOST.into());
    }
    Ok(uploads
        .iter()
        .filter_map(|u| {
            let at = waiting.iter().position(|(id, _, _)| *id == u.0)?;
            waiting.remove(at).map(|(_, _, attachment)| attachment)
        })
        .collect())
}

const COMPOSER_PLUGIN: &str = "hal.composer";
const HIDDEN_MODELS_KEY: &str = "hidden-models";

/// Parse `hal.composer`'s `hidden-models` KV entry into qualified model ids,
/// matching `plugins/composer`'s `hidden_models()`.
fn parse_hidden_models(saved: Option<&str>) -> Vec<String> {
    let Some(saved) = saved else { return Vec::new() };
    serde_json::from_str::<Vec<serde_json::Value>>(saved)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| v.as_str().map(|s| crate::agent::plugins::qualify_model(s.to_owned())))
        .collect()
}

/// The models a new thread can use, as the desktop's picker shows them
/// ([`convert::picker_models`]), each under the exact id it uses (so a phone's choice and the Mac's settings name a model the
/// same way), and the default marked, with its effort, as a new thread
/// there would get them with none given ([`app_state::AppState::new_thread_defaults`]):
/// `dir`'s project's, else Settings', else the thread used last.
fn models(dir: Option<&std::path::Path>, hidden: &[String], cx: &mut App) -> Response {
    let project = dir.map(|dir| app_state::project_root_in_memory(dir, cx));
    let (default, effort) = app_state::get(cx).read(cx).new_thread_defaults(project.as_deref(), cx);
    let listed = crate::agent::plugins::providers(cx)
        .into_iter()
        .filter(|(_, info)| !info.off && info.available)
        .flat_map(|(id, info)| {
            let provider = info.name.clone();
            let icon = info.icon.clone();
            let modes: Vec<proto::PermissionMode> =
                info.modes.iter().map(|m| convert::mode(*m)).collect();
            info.models.into_iter().map(move |m| {
                let raw = format!("{id}:{}", m.value);
                let value = convert::model_id(&raw, &m.display_name, &m.description);
                convert::Listed {
                    raw,
                    model: proto::Model {
                        default: false,
                        value,
                        display_name: m.display_name,
                        description: m.description,
                        provider: provider.clone(),
                        effort_levels: m.effort_levels,
                        icon: icon.clone(),
                        group: m.group,
                        modes: modes.clone(),
                    },
                }
            })
        })
        .collect::<Vec<_>>();
    let value = convert::account_model_value(&listed);
    let accounts = crate::agent::accounts::for_remote(cx, &value);
    let provider_accounts = crate::agent::accounts::catalog_for_remote(cx, &value);
    let models = convert::picker_models(listed, default.as_deref(), hidden);
    Response::Models { models, accounts, effort, provider_accounts }
}

async fn new_thread(
    mut new: proto::NewThread,
    conn: u64,
    device: &str,
    cx: &mut AsyncApp,
) -> Result<Response, String> {
    // Refused, not dropped: the Mac's default mode may allow more than the
    // phone asked for.
    let mode = new_thread_mode(new.mode)?;
    // The role before the model is checked, the uploads are taken or the
    // thread or its worktree is made, so one it can't give leaves nothing
    // behind; from the roles of the project the thread is filed under.
    if new.projectless {
        projectless_request(&new)?;
        return cx.update(|cx| {
            let role = new_thread_role(&mut new, None, conn, device, cx)?;
            if !granted(conn, cx).projectless {
                return Err(NO_PROJECTLESS.to_owned());
            }
            start_new_thread(&mut new, Place::Projectless, mode, role.as_ref(), conn, device, cx)
        });
    }
    let (cwd, worktree, auto_worktree) = (new.cwd.clone(), new.worktree.clone(), new.new_worktree);
    let projects = cx.update(|cx| app_state::get(cx).read(cx).project_paths());
    let folder = cx
        .background_executor()
        .spawn(async move { thread_folder(&cwd, worktree.as_deref(), auto_worktree, &projects) })
        .await;
    cx.update(|cx| {
        let folder = folder?;
        let role = new_thread_role(&mut new, folder.role_project.as_deref(), conn, device, cx)?;
        start_new_thread(&mut new, Place::Folder(folder), mode, role.as_ref(), conn, device, cx)
    })
}

const NO_PROJECTLESS: &str = "This connection didn't ask for conversations with no project.";

/// [`proto::NewThread::role`], if any, as the Orchestrator plugin gives it
/// now from the roles of `project` (as `hal thread new --role` asks it):
/// the new thread takes its model, effort and account together, or the
/// request's when it lists no models. An error (the plugin off, no such
/// role, no model of it usable here) refuses the request with the reasons.
fn new_thread_role(
    new: &mut proto::NewThread,
    project: Option<&Path>,
    conn: u64,
    device: &str,
    cx: &mut App,
) -> Result<Option<crate::plugins::cli_thread::RoleAnswer>, String> {
    let Some(role) = new.role.take() else { return Ok(None) };
    allowed(conn, device, cx)?;
    if !granted(conn, cx).roles {
        return Err("This connection didn't ask for roles.".to_owned());
    }
    // Said on the computer that asked: the Settings are this one's.
    let answer =
        crate::plugins::cli_thread::ask_role(&role, false, project, cx).map_err(|err| {
            if err == crate::plugins::cli_thread::PLUGIN_OFF {
                proto::ROLES_OFF.to_owned()
            } else {
                err
            }
        })?;
    take_role_choice(&answer, new);
    Ok(Some(answer))
}

/// The model, effort and account `new` starts on: the role's, together,
/// when it chose a model; else the request's, as they are.
fn take_role_choice(answer: &crate::plugins::cli_thread::RoleAnswer, new: &mut proto::NewThread) {
    if answer.model.is_some() {
        new.model.clone_from(&answer.model);
        new.effort.clone_from(&answer.effort);
        new.account.clone_from(&answer.account);
    }
}

/// A new conversation with no project names no folder and no worktree: the
/// host makes its folder.
fn projectless_request(new: &proto::NewThread) -> Result<(), String> {
    if !new.cwd.is_empty() {
        return Err("A conversation with no project takes no folder.".into());
    }
    if new.worktree.is_some() || new.new_worktree {
        return Err("A conversation with no project can't start in a git worktree.".into());
    }
    Ok(())
}

/// Where [`start_new_thread`] starts a thread.
enum Place {
    /// In a project's folder, or a worktree of it ([`thread_folder`]).
    Folder(ThreadFolder),
    /// In a new folder of its own, in the "No project" group.
    Projectless,
}

struct ThreadFolder {
    named: Option<Result<crate::git::NewWorktree, String>>,
    auto_main: Option<PathBuf>,
    /// Where it starts when not in a named worktree: `auto_main`, else the
    /// folder asked for.
    placed: app_state::Placed,
    /// The project it is filed under, whose roles it takes.
    role_project: Option<PathBuf>,
}

/// Where a new thread in `cwd` starts: any folder of this computer, as the
/// user could pick here. Reads the disk: not on the main thread.
fn thread_folder(
    cwd: &str,
    worktree: Option<&str>,
    auto_worktree: bool,
    projects: &[PathBuf],
) -> Result<ThreadFolder, String> {
    // Never relative to wherever the app runs, and never the "No project"
    // group's key, which isn't a folder.
    let dir = Some(PathBuf::from(cwd))
        .filter(|dir| dir.is_absolute())
        .and_then(|dir| dunce::canonicalize(&dir).ok())
        .filter(|dir| dir.is_dir())
        .ok_or_else(|| format!("{cwd} isn't a folder on the remote computer."))?;
    // Reported once the device is known to be allowed.
    let named = worktree.map(|name| crate::git::new_worktree(&dir, name));
    let auto_main = if named.is_none() && auto_worktree {
        let main = crate::git::checkout(&dir).and_then(|c| c.main).ok_or_else(|| {
            format!("{} isn't in a git repository with a main checkout.", dir.display())
        })?;
        Some(main)
    } else {
        None
    };
    let placed = app_state::place(auto_main.clone().unwrap_or(dir), projects);
    let main = named.as_ref().and_then(|n| n.as_ref().ok()).map(|n| n.main.clone());
    let role_project = app_state::role_project(Some(&placed), main, projects);
    Ok(ThreadFolder { named, auto_main, placed, role_project })
}

fn start_new_thread(
    new: &mut proto::NewThread,
    place: Place,
    mode: Option<crate::agent::PermissionMode>,
    role: Option<&crate::plugins::cli_thread::RoleAnswer>,
    conn: u64,
    device: &str,
    cx: &mut App,
) -> Result<Response, String> {
    allowed(conn, device, cx)?;
    let effort = new.effort.as_deref().map(str::trim).filter(|e| !e.is_empty()).map(str::to_owned);
    let model = new.model.as_deref().filter(|m| !m.trim().is_empty());
    let model = model
        .map(|model| crate::agent::plugins::check_new_model(model, effort.as_deref(), cx))
        .transpose()?;
    let attachments = take_uploads(device, &new.images, cx)?;
    let setup = app_state::NewThread {
        model,
        effort,
        mode,
        title: new.title.take(),
        instructions: role.and_then(|r| r.instructions(None)),
        ..Default::default()
    };
    let folder = match place {
        Place::Folder(folder) => folder,
        Place::Projectless => {
            let thread =
                app_state::get(cx).update(cx, |s, cx| s.start_projectless_with(None, setup, cx));
            return Ok(send_first(new, &thread, attachments, false, role, conn, device, cx));
        }
    };
    // A project with extra folders: the agent decides on a worktree.
    let note = folder.auto_main.is_some()
        && !crate::settings::project_folders(folder.placed.project()).is_empty();
    let thread = match (folder.named, folder.auto_main.filter(|_| !note)) {
        (Some(named), _) => {
            let named = named?;
            app_state::get(cx).update(cx, |s, cx| s.start_in_worktree(named, None, setup, cx))?
        }
        (None, Some(main)) => {
            let thread = app_state::get(cx)
                .update(cx, |s, cx| s.start_thread_placed(folder.placed, None, setup, cx));
            thread.update(cx, |t, cx| t.move_to_titled_worktree_in(main, &new.prompt, cx))?;
            thread
        }
        (None, None) => app_state::get(cx)
            .update(cx, |s, cx| s.start_thread_placed(folder.placed, None, setup, cx)),
    };
    Ok(send_first(new, &thread, attachments, note, role, conn, device, cx))
}

/// Puts a new thread on its account (its model's provider's), records its
/// `role` with what it got, then sends its first message, if it has one;
/// with `worktree_note`, asking the agent to decide on a worktree (see
/// [`crate::thread::WORKTREE_NOTE_META`]).
#[expect(clippy::too_many_arguments, reason = "one request's parts, passed on as they are")]
fn send_first(
    new: &mut proto::NewThread,
    thread: &gpui::Entity<crate::thread::Thread>,
    attachments: Vec<crate::attachments::Attachment>,
    worktree_note: bool,
    role: Option<&crate::plugins::cli_thread::RoleAnswer>,
    conn: u64,
    device: &str,
    cx: &mut App,
) -> Response {
    if let Some(account) = new.account.take() {
        thread.update(cx, |t, cx| t.set_account(Some(account), cx));
    }
    if let Some(role) = role
        && let (Err(err), _) = role.record_thread(thread, cx)
    {
        log::warn!("[remote] thread {}: its role wasn't recorded: {err}", thread.read(cx).id);
    }
    if !new.prompt.trim().is_empty() || !attachments.is_empty() {
        let mut envelope = from_device(device, granted(conn, cx).computer);
        if worktree_note {
            envelope.meta.insert(crate::thread::WORKTREE_NOTE_META.to_owned(), String::new());
        }
        let prompt = std::mem::take(&mut new.prompt);
        thread.update(cx, |t, cx| t.send_with(prompt, attachments, envelope, cx));
    }
    Response::ThreadStarted { thread: thread.read(cx).id.clone() }
}

/// The projects' folders.
fn project_paths(cx: &mut AsyncApp) -> Vec<PathBuf> {
    cx.update(|cx| app_state::get(cx).read(cx).project_paths())
}

/// The folder whose project defaults `Models` marks: `cwd` if it's in a
/// project (the same check as a new thread's), else none (the global
/// default). Reads the disk: not on the main thread.
fn models_dir(cwd: &str, projects: &[PathBuf]) -> Option<PathBuf> {
    project_folder(cwd, projects).ok()
}

/// `cwd`, resolved, if it's in one of `projects` (or in a git worktree of
/// one): the project whose defaults apply there. Reads the disk: not on the
/// main thread.
fn project_folder(cwd: &str, projects: &[PathBuf]) -> Result<PathBuf, String> {
    // Never relative to wherever the app runs, and never the "No project"
    // group's key, which isn't a folder.
    if !Path::new(cwd).is_absolute() {
        return Err(format!("{cwd} isn't a folder on the remote computer."));
    }
    let dir = match dunce::canonicalize(cwd) {
        Ok(dir) if dir.is_dir() => dir,
        _ => return Err(format!("{cwd} isn't a folder on the remote computer.")),
    };
    // The folders the app makes for conversations with no project aren't a
    // project's, even below one that holds the data dir.
    if crate::scratch::resolve_place(&dir).1 != crate::scratch::Place::Outside {
        return Err(format!("{cwd} isn't in one of the remote computer's projects."));
    }
    let roots: Vec<PathBuf> = projects.iter().filter_map(|p| dunce::canonicalize(p).ok()).collect();
    let inside = |dir: &Path| roots.iter().any(|root| dir.starts_with(root));
    let main = || {
        crate::git::checkout(&dir)
            .and_then(|c| c.main)
            .and_then(|main| dunce::canonicalize(main).ok())
    };
    if inside(&dir) || main().is_some_and(|main| inside(&main)) {
        Ok(dir)
    } else {
        Err(format!("{cwd} isn't in one of the remote computer's projects."))
    }
}

/// A new thread's mode, if the client chose one: an error for one this
/// computer doesn't know.
fn new_thread_mode(
    mode: Option<proto::PermissionMode>,
) -> Result<Option<crate::agent::PermissionMode>, String> {
    mode.map(|m| permission_mode(m).ok_or_else(|| UNKNOWN_MODE.to_owned())).transpose()
}

const UNKNOWN_MODE: &str = "The remote computer's app doesn't know that mode: update it.";

/// The host's mode for a phone's; `None` for one from a newer app.
fn permission_mode(mode: proto::PermissionMode) -> Option<crate::agent::PermissionMode> {
    use crate::agent::PermissionMode as M;
    Some(match mode {
        proto::PermissionMode::Auto => M::Auto,
        proto::PermissionMode::Ask => M::Ask,
        proto::PermissionMode::AcceptEdits => M::AcceptEdits,
        proto::PermissionMode::Plan => M::Plan,
        proto::PermissionMode::FullAccess => M::FullAccess,
        proto::PermissionMode::Unknown => return None,
    })
}

/// The models a phone may switch a thread to: those of the providers that
/// are on and ready, by qualified value.
fn switchable(cx: &App) -> Vec<(String, crate::agent::ModelInfo)> {
    crate::agent::plugins::providers(cx)
        .into_iter()
        .filter(|(_, info)| !info.off && info.available)
        .flat_map(|(id, info)| {
            info.models.into_iter().map(move |m| (format!("{id}:{}", m.value), m))
        })
        .collect()
}

/// Whether a thread may switch to `model` (a [`proto::Model::value`], as
/// [`models`] lists them, or a provider's own qualified value) and, if so,
/// the effort it runs at after: `effort` if the model takes it, else the one
/// it had if the model takes that, else the desktop's pick
/// ([`convert::pinned_effort`]). `started`: the provider a thread that has
/// started runs on. Another provider's model hands it over, which only a
/// request that asked for it may do: `handover` is then whether the thread
/// can be handed over now ([`Thread::can_hand_over`]). A busy one is an
/// error here, so the caller replies with it rather than `set_model` only
/// posting a notice.
fn model_switch(
    model: &str,
    effort: Option<&str>,
    current: Option<&str>,
    started: Option<&str>,
    handover: Option<Result<(), String>>,
    catalog: &[(String, crate::agent::ModelInfo)],
) -> Result<ModelSwitch, String> {
    let (raw, m) = catalog
        .iter()
        .find(|(raw, m)| {
            raw == model || convert::model_id(raw, &m.display_name, &m.description) == model
        })
        .ok_or("That model isn't on the remote computer now (its provider may be off).")?;
    let provider = crate::agent::plugins::provider_of(raw);
    let hands_over = started.is_some_and(|started| provider.as_deref() != Some(started));
    if hands_over && let Some(ready) = handover {
        ready?;
    } else if let Some(started) = started
        && hands_over
    {
        return Err(format!(
            "This thread runs on {}. Hand it over to {} from the computer's model menu.",
            crate::agent::plugins::name(Some(started)),
            crate::agent::plugins::name(provider.as_deref()),
        ));
    }
    if let Some(effort) = effort
        && !m.effort_levels.iter().any(|l| l == effort)
    {
        return Err(format!("{} doesn't take {effort} effort.", m.display_name));
    }
    Ok(ModelSwitch {
        effort: convert::pinned_effort(effort.or(current), &m.effort_levels),
        hands_over,
    })
}

/// What [`model_switch`] allows.
#[derive(Debug, PartialEq, Eq)]
struct ModelSwitch {
    /// The effort the thread runs at after.
    effort: Option<String>,
    /// The thread goes to another provider: it's handed over, so it must be
    /// idle.
    hands_over: bool,
}

/// Whether a thread on the model `view` describes may run at `effort`.
fn effort_ok(effort: &str, view: Option<&convert::ModelView>) -> Result<(), String> {
    let Some(view) = view.filter(|v| !v.effort_levels.is_empty()) else {
        return Err("This thread's model takes no effort setting.".into());
    };
    if view.effort_levels.iter().any(|l| l == effort) {
        Ok(())
    } else {
        Err(format!("{} doesn't take {effort} effort.", view.name))
    }
}

#[cfg(test)]
mod test_resources {
    use super::{PathBuf, SHARED, devices};

    pub(super) struct TempProject(pub(super) PathBuf);

    impl TempProject {
        pub(super) fn new() -> Self {
            let dir = dunce::canonicalize(std::env::temp_dir())
                .unwrap()
                .join(format!("hal-remote-project-{}", devices::random_hex(8)));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempProject {
        fn drop(&mut self) {
            if let Err(err) = std::fs::remove_dir_all(&self.0) {
                eprintln!("Could not remove test project: {err}");
            }
        }
    }

    pub(super) struct TestPairing(pub(super) String);

    impl Drop for TestPairing {
        fn drop(&mut self) {
            if let Some(devices) = SHARED.devices.peek().as_mut() {
                devices.revoke(&self.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use server::Login;
    use test_resources::{TempProject, TestPairing};

    #[test]
    fn a_running_threads_line_alone_isnt_sent() {
        let idle = proto::ThreadSummary {
            status_line: Some("Should I merge it?".into()),
            ..crate::computers::mirror::tests::summary("t", "/p")
        };
        let running = proto::ThreadSummary {
            status: proto::ThreadStatus::Running,
            status_line: Some("Bash: cargo test".into()),
            ..idle.clone()
        };
        assert!(summary_changed(None, &running), "a new thread goes");
        assert!(summary_changed(Some(&idle), &running), "starting goes, line and all");
        let next =
            proto::ThreadSummary { status_line: Some("Edit: src/a.rs".into()), ..running.clone() };
        assert!(!summary_changed(Some(&running), &next), "a tool call alone waits");
        let polled = proto::ThreadSummary { updated_at: 9, ..next.clone() };
        assert!(summary_changed(Some(&running), &polled), "and rides on the next change");
        let done = proto::ThreadSummary { status: proto::ThreadStatus::Idle, ..next };
        assert!(summary_changed(Some(&running), &done), "the turn's end goes");
        let asked = proto::ThreadSummary { status_line: Some("Go on?".into()), ..idle.clone() };
        assert!(summary_changed(Some(&idle), &asked), "an idle thread's line goes");
    }

    #[test]
    fn a_running_threads_cache_alone_isnt_sent() {
        let idle = crate::computers::mirror::tests::summary("t", "/p");
        let running = proto::ThreadSummary { status: proto::ThreadStatus::Running, ..idle.clone() };
        let refreshed = proto::ThreadSummary {
            cache_expires_at: Some(2_000),
            cache_ttl: Some(300),
            ..running.clone()
        };
        assert!(!summary_changed(Some(&running), &refreshed), "each request's refresh waits");
        let polled = proto::ThreadSummary { updated_at: 9, ..refreshed.clone() };
        assert!(summary_changed(Some(&running), &polled), "and rides on the next change");
        let done = proto::ThreadSummary { status: proto::ThreadStatus::Idle, ..refreshed };
        assert!(summary_changed(Some(&running), &done), "the turn's end goes, cache and all");
        let env =
            proto::ThreadSummary { env: [("A".to_owned(), "1".to_owned())].into(), ..idle.clone() };
        assert!(summary_changed(Some(&idle), &env), "a new environment goes");
    }

    #[test]
    fn qr_codes_hold_a_pairing_link() {
        // The longest there is: both paths, an IPv6 local address.
        let link = proto::PairingLink {
            mac_id: devices::random_hex(8),
            code: devices::random_hex(16),
            tailnet: Some("example-mac.tail1234.ts.net:47443".into()),
            lan: Some("[fd12:3456:789a::1]:47442".into()),
        }
        .to_string();
        let rows = qr_rows(&link).unwrap();
        assert!(rows.len() >= 21);
        assert!(rows.iter().all(|row| row.chars().count() == rows.len()));
        // The finder pattern's corner.
        assert!(rows[0].starts_with("#######"));
    }

    #[test]
    fn models_go_by_the_project_a_folder_is_in() {
        let base = std::env::temp_dir().join(format!("hal-remote-cwd-{}", std::process::id()));
        let project = base.join("project");
        let other = base.join("other");
        std::fs::create_dir_all(project.join("sub")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let projects = [project.clone()];
        // A project's folder picks its defaults; anything else the global
        // default rather than a refusal.
        let marked = models_dir(project.join("sub").to_str().unwrap(), &projects);
        assert!(marked.is_some_and(|d| d.ends_with("project/sub")));
        assert_eq!(models_dir(other.to_str().unwrap(), &projects), None);
        assert_eq!(models_dir("/no/such/folder", &projects), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    struct CreateDuringLookup {
        response: Result<Response, String>,
        threads: Vec<PathBuf>,
        project: PathBuf,
    }

    /// Change live state as each background lookup starts. Keep the
    /// advertised catalog stale, as it is before a flush.
    fn create_during_lookup(
        keep_parent: bool,
        request: impl FnOnce(String, String) -> Request,
        mut during_lookup: impl FnMut(usize, &Path, &str, &mut App) + 'static,
    ) -> CreateDuringLookup {
        use gpui::AppContext as _;

        let (app, _rx) = app_with(server::Via::Lan);
        let parent = TempProject::new();
        let project = parent.0.join("nested");
        std::fs::create_dir_all(&project).unwrap();
        let device = TestPairing(
            SHARED
                .devices
                .peek()
                .get_or_insert_with(Default::default)
                .add("Example Computer", 0, devices::Kind::Computer)
                .id,
        );
        let request = app.update(|cx| {
            let state = cx.new(|cx| app_state::AppState::new(None, Default::default(), cx));
            cx.set_global(app_state::AppStateHandle(state.clone()));
            if keep_parent {
                state.update(cx, |s, cx| {
                    s.add_project_now(project.parent().unwrap().to_path_buf(), cx)
                });
            }
            state.update(cx, |s, cx| s.add_project_now(project.clone(), cx));
            let id = state.read(cx).active_id(cx).unwrap();
            drop(state);
            let projects = convert::projects(cx, &mut convert::Images::default());
            let threads = convert::summaries(cx);
            let remote = cx.global_mut::<Remote>();
            remote.sent_projects = projects;
            remote.sent_threads = threads;
            let conn = remote.conns.get_mut(&1).unwrap();
            conn.device.clone_from(&device.0);
            conn.granted = rich::Granted::of(&proto::Feature::ALL);
            request(project.to_str().unwrap().to_owned(), id)
        });
        let (done, response) = std::sync::mpsc::channel();
        let lookup_project = project.clone();
        let lookup_device = device.0.clone();
        app.spawn(move |cx| async move {
            let permit = server::Permit::detached();
            let mut request_cx = cx.clone();
            let mut pending = std::pin::pin!(answer(1, request, &permit, &mut request_cx));
            let mut lookups = 0;
            let result = std::future::poll_fn(|task| {
                let polled = pending.as_mut().poll(task);
                if polled.is_pending() {
                    lookups += 1;
                    cx.update(|cx| during_lookup(lookups, &lookup_project, &lookup_device, cx));
                }
                polled
            })
            .await;
            done.send((result, lookups)).unwrap();
        })
        .detach();
        app.run_until_parked();
        let (response, lookups) = response.try_recv().unwrap();
        let threads = app.update(|cx| {
            app_state::get(cx).read(cx).all_threads().map(|t| t.read(cx).cwd.clone()).collect()
        });
        assert!(lookups > 0, "the request must wait for the first lookup");
        CreateDuringLookup { response, threads, project }
    }

    fn remove_create_project(project: &Path, cx: &mut App) {
        app_state::get(cx).update(cx, |s, cx| s.remove_project(project, cx)).unwrap();
    }

    fn create_after_removal(
        keep_parent: bool,
        request: impl FnOnce(String, String) -> Request,
    ) -> (Result<Response, String>, Vec<PathBuf>, PathBuf) {
        let result = create_during_lookup(keep_parent, request, |lookup, project, _, cx| {
            if lookup == 1 {
                remove_create_project(project, cx);
            }
        });
        (result.response, result.threads, result.project)
    }

    #[test]
    fn terminal_create_rechecks_its_advertised_project_or_thread_before_dispatch() {
        for by_thread in [false, true] {
            let (response, threads, project) =
                create_after_removal(true, |path, id| Request::TerminalCreate {
                    create: "example-terminal".into(),
                    project: (!by_thread).then_some(path),
                    thread: by_thread.then_some(id),
                    boot: Some(crate::handoff::boot_id().into()),
                });
            // No terminal plugin is installed in the test, so reaching the
            // dispatch would never return this project refusal.
            assert_eq!(response.unwrap_err(), proto::term::errors::NO_SUCH_PROJECT);
            assert_eq!(threads, [project.parent().unwrap().to_path_buf()]);
        }
    }

    #[test]
    fn new_thread_starts_in_any_folder() {
        let request = |cwd, _| Request::NewThread(proto::NewThread { cwd, ..Default::default() });
        let result = create_during_lookup(false, request, |_, project, _, cx| {
            remove_create_project(project, cx);
        });
        assert!(matches!(result.response.unwrap(), Response::ThreadStarted { .. }));
        assert!(result.threads.contains(&result.project));
    }

    #[test]
    fn new_thread_is_refused_after_the_device_is_revoked() {
        let request = |cwd, _| Request::NewThread(proto::NewThread { cwd, ..Default::default() });
        let result = create_during_lookup(true, request, |_, _, device, _| {
            assert!(SHARED.devices.peek().as_mut().unwrap().revoke(device));
        });
        assert_eq!(
            result.response.unwrap_err(),
            "This device isn't paired with the remote computer any more."
        );
        assert_eq!(result.threads.len(), 2, "only the test's two local threads");
    }

    #[cfg(unix)]
    #[test]
    fn plugins_cant_reach_the_secrets() {
        let base = std::env::temp_dir().join(format!("hal-remote-secrets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let data = base.join("data");
        let secret = data.join("remote");
        let cache = crate::plugins::compile_cache::dir_in(&data);
        let socket = base.join("sock").join("remote.sock");
        let dirs = collect_secret_dirs(&secret_dir_list(&data, &socket));
        let check = |path: &std::path::Path| is_secret_in(path, &dirs);
        // The file (there or not yet), its temporary files, other case.
        assert!(check(&secret.join("devices.json")));
        assert!(check(&secret.join(".devices.json.1.2.tmp")));
        assert!(check(&data.join("REMOTE").join("Devices.json")));
        // The compiled-plugin cache (native code deserialized into the host).
        assert!(check(&cache.join("0123456789abcdef.cwasm")));
        assert!(check(&data.join("PLUGIN-CACHE").join("0123456789abcdef.cwasm")));
        assert!(check(&data.join("nope").join("..").join("plugin-cache").join("a.cwasm")));
        // `..`, even through a folder that doesn't exist yet (which writing
        // would make).
        assert!(check(&data.join("nope").join("..").join("remote").join("devices.json")));
        // Through symlinks, to the file or the folder.
        let links = base.join("links");
        std::fs::create_dir_all(&links).unwrap();
        std::os::unix::fs::symlink(secret.join("devices.json"), links.join("file")).unwrap();
        std::os::unix::fs::symlink(&secret, links.join("folder")).unwrap();
        std::os::unix::fs::symlink(&cache, links.join("cache-folder")).unwrap();
        std::os::unix::fs::symlink(cache.join("x.cwasm"), links.join("cache-file")).unwrap();
        assert!(check(&links.join("file")));
        assert!(check(&links.join("folder").join("devices.json")));
        assert!(check(&links.join("cache-folder").join("x.cwasm")));
        assert!(check(&links.join("cache-file")));
        // A dangling link on the way can't be resolved: refused.
        std::os::unix::fs::symlink(base.join("missing"), links.join("dangling")).unwrap();
        assert!(check(&links.join("dangling").join("x")));
        // Folders that hold them, or are in them, get each file checked.
        assert!(may_hold_secrets_in(&data, &dirs));
        assert!(may_hold_secrets_in(&secret.join("sub"), &dirs));
        assert!(!may_hold_secrets_in(&links, &dirs));
        // Search results under a folder, checked by prefix.
        let in_data = secrets_under_in(&data, &dirs);
        assert!(in_data("remote/devices.json"));
        assert!(in_data("Remote/x"));
        assert!(in_data("x/../remote/devices.json"));
        assert!(!in_data("settings.json"));
        assert!(!secrets_under_in(&links, &dirs)("anything"));
        // What's not theirs is fine.
        assert!(!check(&data.join("settings.json")));
        assert!(!check(&base.join("new-folder").join("notes.md")));
        assert!(!check(std::path::Path::new("/etc/hosts")));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn other_plugins_never_see_the_code_or_the_digits() {
        let offer = Offer {
            link: Some("HAL-PAIR-2 mac.tail1.ts.net:47443 0123".into()),
            qr: Some(vec!["#".into()]),
            expires_at: 9,
        };
        let PairingInfo::Offered(seen) = redact(PairingInfo::Offered(offer)) else {
            panic!("still offered");
        };
        assert_eq!((seen.link, seen.qr, seen.expires_at), (None, None, 9));
        let asking = PairingInfo::Asking {
            id: "1".into(),
            name: "Pixel".into(),
            code: "123 456".into(),
            computer: false,
        };
        assert!(matches!(redact(asking), PairingInfo::AskingHidden));
        assert!(matches!(redact(PairingInfo::Used), PairingInfo::Used));
    }

    #[test]
    fn links_name_each_path_a_phone_can_take() {
        let mac_id = devices::random_hex(8);
        let code = devices::random_hex(16);
        let lan = |ip: &str| {
            let ip = lan::choose(&[("en0".into(), ip.parse().unwrap())]).unwrap();
            std::net::SocketAddr::new(ip, DEFAULT_LAN_PORT).to_string()
        };
        let cases = [
            (Some("mac.tail1.ts.net:47443".to_owned()), None),
            (None, Some(lan("192.168.1.20"))),
            (None, Some(lan("fd12::5"))),
            (Some("mac.tail1.ts.net:47443".to_owned()), Some(lan("10.0.0.7"))),
        ];
        for (tailnet, lan) in cases {
            let link = proto::PairingLink {
                mac_id: mac_id.clone(),
                code: code.clone(),
                tailnet: tailnet.clone(),
                lan: lan.clone(),
            };
            // A release build of the app reads it back as it was written.
            let read = proto::PairingLink::parse(&link.to_string(), proto::Hosts::Strict);
            assert_eq!(read, Some(link), "{tailnet:?} {lan:?}");
        }
    }

    #[test]
    fn messages_from_the_phone_say_so() {
        let envelope = device_envelope("d1", Some("Pixel 9".into()), false);
        let Some(crate::thread::Sender::Mobile { device, name, computer }) = &envelope.sender
        else {
            panic!("from the phone");
        };
        assert_eq!((device.as_str(), name.as_str(), *computer), ("d1", "Pixel 9", false));
        assert!(envelope.trusted && !envelope.quiet);
        let header = envelope.sender.as_ref().unwrap().header();
        assert!(header.contains("mobile app on “Pixel 9”"), "{header}");
        // Another computer's app says so, not the phone's.
        let other = device_envelope("d3", Some("Studio".into()), true);
        let sender = other.sender.unwrap();
        assert!(sender.header().contains("in Halicarnassus on “Studio”"), "{}", sender.header());
        assert!(!sender.header().contains("mobile"));
        assert_eq!(sender.name(), "Halicarnassus on “Studio”");
        assert!(sender.is_user());
        // A phone forgotten meanwhile still reads as one.
        let unnamed = device_envelope("d2", None, false);
        assert!(matches!(
            unnamed.sender,
            Some(crate::thread::Sender::Mobile { ref name, .. }) if name == "a phone"
        ));
    }

    /// The app with remote access's state and nothing else: (it, a
    /// connection by `via` that's in it, and that connection's queue).
    fn app_with(
        via: server::Via,
    ) -> (gpui::TestAppContext, std::sync::mpsc::Receiver<server::Out>) {
        let app = gpui::TestAppContext::single();
        let (outbox, rx, _) = Outbox::detached();
        app.update(|cx| {
            let (tx, _rx) = mpsc::unbounded();
            let mut remote = Remote::new(tx);
            let conn = Conn::new(via, "d1".into(), Mode::Full, rich::Granted::default(), outbox);
            remote.conns.insert(1, conn);
            cx.set_global(remote);
        });
        (app, rx)
    }

    /// What connection `rx` was sent, as JSON text, oldest first.
    fn sent(rx: &std::sync::mpsc::Receiver<server::Out>) -> Vec<String> {
        rx.try_iter()
            .filter_map(|out| match out {
                server::Out::Message(text, _) => Some(text),
                _ => None,
            })
            .collect()
    }

    /// An old phone (its hello asked for nothing) and a new client (it
    /// asked for everything) on one Mac at once, the client reconnecting in
    /// the background: each gets what it asked for, the phone exactly what
    /// phones always got, and only the phone's open marks the thread seen.
    #[test]
    fn an_old_phone_and_a_new_client_each_get_what_they_asked_for() {
        use crate::thread::{ItemKind, ToolCall, ToolOutput};
        use gpui::AppContext as _;
        let app = gpui::TestAppContext::single();
        let dir = std::env::temp_dir().join(format!("hal-remote-rich-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (phone_out, phone_rx, _) = Outbox::detached();
        let (desk_out, desk_rx, _) = Outbox::detached();
        let all = rich::Granted::of(&proto::Feature::ALL);
        let conn = |device: &str, granted, out| {
            Conn::new(server::Via::Lan, device.into(), Mode::Full, granted, out)
        };
        let output = "line\n".repeat(4000);
        let (state, thread) = app.update(|cx| {
            let state =
                cx.new(|cx| app_state::AppState::new(None, crate::store::Index::default(), cx));
            cx.set_global(app_state::AppStateHandle(state.clone()));
            let thread = state.update(cx, |s, cx| {
                s.start_thread_with(dir.clone(), None, app_state::NewThread::default(), cx)
            });
            thread.update(cx, |t, cx| {
                t.push_for_test(ItemKind::Notice {
                    text: "Started".into(),
                    error: false,
                    divider: false,
                });
                t.push_for_test(ItemKind::Tool(Box::new(ToolCall {
                    id: "toolu_1".into(),
                    name: "Bash".into(),
                    partial_input: String::new(),
                    input: serde_json::json!({"command": "cargo test"}),
                    output: Some(ToolOutput { content: output.clone(), is_error: false }),
                    permission: None,
                    subagent: Vec::new(),
                    answers: None,
                    expanded: false,
                })));
                t.set_finished_unseen(true, cx);
                cx.notify();
            });
            let (tx, _rx) = mpsc::unbounded();
            let mut remote = Remote::new(tx);
            remote.conns.insert(1, conn("phone", rich::Granted::default(), phone_out));
            remote.conns.insert(2, conn("desk", all, desk_out));
            cx.set_global(remote);
            (state, thread)
        });
        let id = app.update(|cx| thread.read(cx).id.clone());
        let unseen =
            |app: &gpui::TestAppContext| app.update(|cx| thread.read(cx).finished_unseen());
        let open = |app: &gpui::TestAppContext, conn: u64| {
            app.update(|cx| match open_thread(conn, id.clone(), &thread, 60, cx).unwrap() {
                Response::Transcript(t) => t,
                other => panic!("{other:?}"),
            })
        };

        // The client opens it: it follows the thread, which stays unseen.
        let desk = open(&app, 2);
        assert!(unseen(&app), "opening apart from seeing");
        // The phone opens it: that's looking at it, as it always was.
        let phone = open(&app, 1);
        assert!(!unseen(&app));
        // The phone's items are the plain ones; the client's carry meta.
        assert!(phone.items.iter().all(|item| item.meta.is_none()));
        assert!(desk.items.iter().all(|item| item.meta.is_some()));
        let plain: Vec<_> =
            desk.items.iter().map(|item| proto::Item { meta: None, ..item.clone() }).collect();
        assert_eq!(phone.items, plain, "the same items, less the meta");
        let size = |items: &[proto::Item]| serde_json::to_string(items).unwrap().len();
        assert!(size(&phone.items) < size(&desk.items));
        // The long output is cut short in both; the client can fetch it all.
        let tool = &desk.items[1];
        let meta = tool.meta.as_ref().unwrap();
        assert_eq!(meta.tool.as_ref().unwrap().output_bytes, Some(output.len() as u64));
        let request = proto::DetailRequest {
            thread: id.clone(),
            item: tool.id,
            rev: meta.rev,
            part: proto::DetailPart::ToolOutput,
            offset: 0,
        };
        let detail = app.update(|cx| item_detail(2, &request, &thread, cx)).unwrap();
        let rich::DetailStep::Chunk(chunk) = detail else { panic!() };
        assert!(chunk.done() && chunk.text == output);
        // The phone didn't ask for details.
        assert!(app.update(|cx| item_detail(1, &request, &thread, cx)).is_err());

        // A live delta: each connection gets it as it asked.
        app.update(|cx| {
            thread.update(cx, |t, cx| {
                t.push_for_test(ItemKind::Notice {
                    text: "Done".into(),
                    error: false,
                    divider: false,
                });
                cx.notify();
            });
        });
        sent(&phone_rx);
        sent(&desk_rx);
        app.update(|cx| {
            cx.global_mut::<Remote>().dirty.items.insert(id.clone());
            flush(cx);
        });
        let phone_delta = sent(&phone_rx);
        let desk_delta = sent(&desk_rx);
        let items = |text: &str| -> Vec<serde_json::Value> {
            let event: serde_json::Value = serde_json::from_str(text).unwrap();
            assert_eq!(event["event"], "items");
            event["items"].as_array().unwrap().clone()
        };
        let [phone_delta] = phone_delta.as_slice() else { panic!("{phone_delta:?}") };
        let [desk_delta] = desk_delta.as_slice() else { panic!("{desk_delta:?}") };
        assert!(items(phone_delta).iter().all(|item| item.get("meta").is_none()));
        assert!(items(desk_delta).iter().all(|item| item.get("meta").is_some()));
        assert!(phone_delta.len() < desk_delta.len());

        // The client reconnects in the background while a turn finished:
        // following the thread again leaves it unseen. Only its own word
        // that the user looked marks it seen.
        app.update(|cx| {
            thread.update(cx, |t, cx| t.set_finished_unseen(true, cx));
            inbound(Inbound::Closed { conn: 2 }, cx);
            let (out, _rx, _) = Outbox::detached();
            cx.global_mut::<Remote>().conns.insert(3, conn("desk", all, out));
        });
        open(&app, 3);
        assert!(unseen(&app), "a reconnect's reopen isn't a visit");
        app.update(|cx| mark_seen(3, &id, cx)).unwrap();
        assert!(!unseen(&app));
        // The old phone reconnecting marks it seen on opening, as before.
        app.update(|cx| {
            thread.update(cx, |t, cx| t.set_finished_unseen(true, cx));
            inbound(Inbound::Closed { conn: 1 }, cx);
            let (out, _rx, _) = Outbox::detached();
            cx.global_mut::<Remote>().conns.insert(4, conn("phone", rich::Granted::default(), out));
        });
        open(&app, 4);
        assert!(!unseen(&app));
        // The phone marks it seen without opening it (At a glance).
        app.update(|cx| thread.update(cx, |t, cx| t.set_finished_unseen(true, cx)));
        app.update(|cx| mark_seen(4, &id, cx)).unwrap();
        assert!(!unseen(&app));
        drop(state);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `hal remote serve`'s wait: `serve` set up (not busy) but the look
    /// that checks it still to come isn't settled; nor is a look that
    /// ended before the action.
    #[test]
    fn tailscale_settles_only_after_a_later_look_with_nothing_under_way() {
        let (tx, _rx) = mpsc::unbounded();
        let mut remote = Remote::new(tx);
        let before = Instant::now();
        remote.tailscale.checked = Some(before);
        let since = before + Duration::from_millis(1);
        assert!(!settled_since(&remote, since), "a look from before the action");
        // `set_serve_up` done: its look at the result is under way.
        remote.tailscale.checking = true;
        remote.tailscale.checked = Some(since + Duration::from_millis(1));
        assert!(!settled_since(&remote, since));
        remote.tailscale.checking = false;
        remote.tailscale.again = Some(true);
        assert!(!settled_since(&remote, since), "a look queued");
        remote.tailscale.again = None;
        remote.probing = Some(1);
        assert!(!settled_since(&remote, since), "a probe under way");
        remote.probing = None;
        assert!(settled_since(&remote, since));
    }

    #[test]
    fn a_connection_from_a_stopped_or_restarted_listener_is_hung_up_on_at_once() {
        let app = gpui::TestAppContext::single();
        let (tx, _rx) = mpsc::unbounded();
        app.update(|cx| cx.set_global(Remote::new(tx.clone())));
        let shared = Arc::new(Shared {
            devices: devices::Store::new(std::env::temp_dir().join("hal-remote-none.json")),
            login: Mutex::default(),
            rechecking: Mutex::new(()),
            offer: Mutex::new(None),
            paths: Mutex::default(),
            plugins: Mutex::default(),
            catalog: Mutex::default(),
            computer_catalog: Mutex::default(),
            open: Arc::default(),
            unauthenticated_tailnet: Arc::default(),
            unauthenticated_lan: Arc::default(),
        });
        let addr = std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 0));
        let lan = Server::start(Listen::Lan(addr), None, shared, tx).unwrap();
        let current = lan.generation();
        let route = |via, listener| server::Route { via, listener, login: None };
        let connect = |route: server::Route| {
            let (out, rx, hung_up) = Outbox::detached();
            let device = "d1".to_owned();
            app.update(|cx| {
                inbound(
                    Inbound::Connected {
                        conn: 7,
                        route,
                        device,
                        mode: Mode::Full,
                        welcome_revs: server::WelcomeRevs::default(),
                        out,
                        features: Vec::new(),
                    },
                    cx,
                );
            });
            let queued: Vec<_> = rx.try_iter().collect();
            (hung_up.load(std::sync::atomic::Ordering::SeqCst), queued)
        };
        // The Tailscale path isn't running.
        let (hung_up, queued) = connect(route(server::Via::Tailnet, current));
        assert!(hung_up, "hung up on at once");
        assert!(queued.iter().all(|out| !out.is_message()), "no projects or threads sent first");
        // The local network's is, but this came by an earlier listener of it
        // (turned off and on meanwhile).
        app.update(|cx| {
            cx.global_mut::<Remote>().lan =
                Some(LanPath { server: lan, port: 0, advertisement: None });
        });
        let (hung_up, queued) = connect(route(server::Via::Lan, current - 1));
        assert!(hung_up && queued.iter().all(|out| !out.is_message()));
        app.update(|cx| {
            let remote = cx.global::<Remote>();
            assert!(remote.conns.is_empty());
            assert!(admitted(remote, &route(server::Via::Lan, current)));
            assert!(!admitted(remote, &route(server::Via::Tailnet, current)));
        });
        let lan = app.update(|cx| cx.global_mut::<Remote>().lan.take()).unwrap();
        lan.server.stop();
    }

    #[test]
    fn tailscale_is_watched_often_for_an_open_app_and_now_and_then_for_notifications() {
        let (app, _rx) = app_with(server::Via::Tailnet);
        app.update(|cx| {
            let remote = cx.global_mut::<Remote>();
            assert_eq!(watch_every(remote), Some(server::LOGIN_FRESH));
            // A phone in the background, notifications only: still looked
            // at, every five minutes, not every thirty seconds.
            remote.conns.get_mut(&1).unwrap().mode = Mode::Notifications;
            assert_eq!(watch_every(remote), Some(NOTIFICATIONS_WATCH));
            // By the local network: Tailscale has nothing to do with it.
            remote.conns.get_mut(&1).unwrap().via = server::Via::Lan;
            assert_eq!(watch_every(remote), None);
        });
    }

    #[test]
    fn a_notifications_connection_may_ask_nothing_but_to_close() {
        let thread = || "t1".to_owned();
        let asks = [
            Request::Send {
                mentions: Vec::new(),
                thread: thread(),
                text: "hi".into(),
                images: vec![],
                queue: false,
                op: None,
            },
            Request::NewThread(proto::NewThread::default()),
            Request::Stop { thread: thread() },
            Request::Unqueue { thread: thread(), message: 1 },
            Request::AnswerPermission { thread: thread(), item: 1, allow: true, remember: false },
            Request::AnswerQuestion { thread: thread(), item: 1, answers: vec![] },
            Request::OpenThread { thread: thread(), last: 10 },
            Request::EarlierItems { thread: thread(), before: 1, count: 1 },
            Request::Image { image: proto::ImageRef("i".into()), max_px: None },
            Request::Upload {
                name: "a.png".into(),
                media_type: "image/png".into(),
                data_base64: String::new(),
            },
            Request::Models { cwd: None },
            Request::Archived {
                query: None,
                project: None,
                limit: None,
                offset: None,
                families: false,
                under: None,
            },
        ];
        for request in &asks {
            let refused = notifications_may(Mode::Notifications, request).unwrap_err();
            assert!(refused.contains("only gets notifications"), "{request:?}");
            assert!(notifications_may(Mode::Full, request).is_ok());
        }
        let close = Request::CloseThread { thread: thread() };
        assert!(notifications_may(Mode::Notifications, &close).is_ok());
    }

    #[test]
    fn phone_notifications_suppress_only_active_mac_turns() {
        let recent = Some(Duration::from_secs(30));
        let stale = Some(MAC_ACTIVE_WINDOW);
        use convert::TurnFrom::{Computer, Here, Phone};
        // Input anywhere on the Mac lately, for a Mac-originated turn: suppressed.
        assert!(!should_notify_phone(recent, Here));
        // The Mac idle past the window: notify.
        assert!(should_notify_phone(stale, Here));
        // No idle time to go on: notify rather than lose the alert.
        assert!(should_notify_phone(None, Here));
        // Turn sent from a phone: always notify, even with someone at the Mac.
        assert!(should_notify_phone(recent, Phone));
        // Sent from another computer: the user's there, so never, even on a
        // headless server with no input to go on.
        for age in [recent, stale, None] {
            assert!(!should_notify_phone(age, Computer));
        }
    }

    #[test]
    fn a_client_with_its_own_audience_hears_alerts_phones_dont() {
        let phone = rich::Granted::of(&[proto::Feature::RichItems]);
        let computer = rich::Granted::of(&proto::Feature::ALL);
        // Someone at this Mac, a turn not from a phone: the phone's held back,
        // another computer decides for itself.
        let phones = should_notify_phone(Some(Duration::from_secs(5)), convert::TurnFrom::Here);
        assert!(!hears_alert(phone, phones));
        assert!(hears_alert(computer, phones));
        assert!(hears_alert(phone, true) && hears_alert(computer, true));
    }

    #[test]
    fn withdraw_broadcasts_to_both_full_and_notification_connections() {
        let (app, rx) = app_with(server::Via::Tailnet);
        let (notif_out, notif_rx, _) = Outbox::detached();
        let (other_out, other_rx, _) = Outbox::detached();
        app.update(|cx| {
            let notif = Conn::new(
                server::Via::Lan,
                "d2".into(),
                Mode::Notifications,
                rich::Granted::default(),
                notif_out,
            );
            let other = Conn::new(
                server::Via::Lan,
                "d3".into(),
                Mode::Notifications,
                rich::Granted::default(),
                other_out,
            );
            let remote = cx.global_mut::<Remote>();
            remote.conns.insert(2, notif);
            remote.conns.insert(3, other);
            remote.notified.insert("t-42".into(), HashSet::from(["d1".into(), "d2".into()]));
            broadcast_withdraw("t-42", cx);
        });
        let expected = ServerMessage::Event(proto::Event::WithdrawNotify { thread: "t-42".into() });
        let take_msg = |rx: std::sync::mpsc::Receiver<server::Out>| match rx.try_recv().unwrap() {
            server::Out::Message(text, _) => serde_json::from_str::<ServerMessage>(&text).unwrap(),
            _ => panic!("expected server::Out::Message"),
        };
        assert_eq!(take_msg(rx), expected);
        assert_eq!(take_msg(notif_rx), expected);
        assert!(other_rx.try_recv().is_err(), "un-notified device receives no withdraw");
    }

    #[test]
    fn withdraw_notify_is_filtered_to_notified_devices_and_survives_reconnect() {
        use crate::thread::ItemKind;
        use gpui::AppContext as _;

        let dir = std::env::temp_dir().join(format!("hal-remote-withdraw-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let app = gpui::TestAppContext::single();
        let (phone_out, phone_rx, _) = Outbox::detached();
        let (desk_out, desk_rx, _) = Outbox::detached();
        let take_events = |rx: &std::sync::mpsc::Receiver<server::Out>| -> Vec<proto::Event> {
            rx.try_iter()
                .filter_map(|out| match out {
                    server::Out::Message(text, _) => match serde_json::from_str(&text).ok()? {
                        ServerMessage::Event(event) => Some(event),
                        ServerMessage::Reply { .. } => None,
                    },
                    _ => None,
                })
                .collect()
        };
        let make_conn = |device: &str, mode, granted, out| {
            Conn::new(server::Via::Tailnet, device.into(), mode, granted, out)
        };
        let thread_id = app.update(|cx| {
            let state = cx.new(|cx| {
                crate::app_state::AppState::new(None, crate::store::Index::default(), cx)
            });
            cx.set_global(crate::app_state::AppStateHandle(state.clone()));
            let thread = state.update(cx, |s, cx| {
                s.start_thread_with(dir.clone(), None, crate::app_state::NewThread::default(), cx)
            });
            drop(state);
            thread.update(cx, |t, cx| {
                t.push_for_test(ItemKind::Assistant { text: "Done.".into(), streaming: false });
                cx.notify();
            });
            let id = thread.read(cx).id.clone();
            drop(thread);
            let (tx, _rx) = mpsc::unbounded();
            let mut remote = Remote::new(tx);
            let all = rich::Granted::of(&[proto::Feature::AllAlerts]);
            remote.conns.insert(
                1,
                make_conn("phone-1", Mode::Notifications, rich::Granted::default(), phone_out),
            );
            remote.conns.insert(2, make_conn("desk-1", Mode::Full, all, desk_out));
            cx.set_global(remote);
            id
        });

        // 1. Active Mac (away == false): 50 turns send 0 Notify and 0 WithdrawNotify to the
        //    phone, while the paired computer with AllAlerts still receives Notify + WithdrawNotify.
        app.update(|cx| {
            cx.global_mut::<Remote>().test_input_age = Some(Duration::from_secs(5));
            for _ in 0..50 {
                notify(&AppEvent::TurnFinished(thread_id.clone()), cx);
                notify(&AppEvent::TurnStarted(thread_id.clone()), cx);
            }
            notify(&AppEvent::ThreadDeleted(thread_id.clone()), cx);
        });
        assert!(take_events(&phone_rx).is_empty());
        let desk_events = take_events(&desk_rx);
        assert_eq!(desk_events.iter().filter(|e| matches!(e, proto::Event::Notify(_))).count(), 50);
        assert_eq!(
            desk_events.iter().filter(|e| matches!(e, proto::Event::WithdrawNotify { .. })).count(),
            50
        );

        // 2. Away Mac (away == true): alert sends Notify, TurnStarted sends WithdrawNotify once,
        //    and a second TurnStarted sends 0.
        app.update(|cx| {
            cx.global_mut::<Remote>().test_input_age = Some(Duration::from_secs(300));
            notify(&AppEvent::TurnFinished(thread_id.clone()), cx);
            notify(&AppEvent::TurnStarted(thread_id.clone()), cx);
            notify(&AppEvent::TurnStarted(thread_id.clone()), cx);
        });
        let phone_events = take_events(&phone_rx);
        assert_eq!(phone_events.len(), 2, "{phone_events:?}");
        assert!(matches!(phone_events[0], proto::Event::Notify(_)));
        assert!(matches!(phone_events[1], proto::Event::WithdrawNotify { .. }));
        let _ = take_events(&desk_rx);

        // 3. Reconnect parity: phone receives Notify on conn 1, disconnects and reconnects as
        //    conn 3 with the same device id, and still receives WithdrawNotify on TurnStarted.
        let (reconn_out, reconn_rx, _) = Outbox::detached();
        app.update(|cx| {
            notify(&AppEvent::TurnFinished(thread_id.clone()), cx);
            let remote = cx.global_mut::<Remote>();
            remote.conns.remove(&1);
            remote.conns.insert(
                3,
                make_conn("phone-1", Mode::Notifications, rich::Granted::default(), reconn_out),
            );
            notify(&AppEvent::TurnStarted(thread_id.clone()), cx);
        });
        assert_eq!(take_events(&phone_rx).len(), 1, "original conn got Notify");
        assert_eq!(
            take_events(&reconn_rx),
            vec![proto::Event::WithdrawNotify { thread: thread_id }]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn offline_notified_device_stays_tracked_until_sent_or_thread_deleted() {
        let (app, rx) = app_with(server::Via::Tailnet);
        let (reconn_out, reconn_rx, _) = Outbox::detached();
        app.update(|cx| {
            let remote = cx.global_mut::<Remote>();
            remote.notified.insert("t-1".into(), HashSet::from(["d1".into(), "d-offline".into()]));
            // Withdraw while d-offline has no live connection: d1 receives WithdrawNotify
            // and is cleared, while d-offline stays tracked for a later event.
            broadcast_withdraw("t-1", cx);
            let remaining = cx.global::<Remote>().notified.get("t-1").cloned();
            assert_eq!(remaining, Some(HashSet::from(["d-offline".to_owned()])));

            // d-offline reconnects and a later withdraw event fires: it receives WithdrawNotify
            // and the empty map entry is removed.
            cx.global_mut::<Remote>().conns.insert(
                2,
                Conn::new(
                    server::Via::Tailnet,
                    "d-offline".into(),
                    Mode::Notifications,
                    rich::Granted::default(),
                    reconn_out,
                ),
            );
            broadcast_withdraw("t-1", cx);
            assert!(!cx.global::<Remote>().notified.contains_key("t-1"));

            // ThreadDeleted drops even offline devices since no later event will fire.
            cx.global_mut::<Remote>()
                .notified
                .insert("t-del".into(), HashSet::from(["d-gone".into()]));
            withdraw_notified("t-del", true, cx);
            assert!(!cx.global::<Remote>().notified.contains_key("t-del"));
        });
        let expected = ServerMessage::Event(proto::Event::WithdrawNotify { thread: "t-1".into() });
        let take_msg = |rx: std::sync::mpsc::Receiver<server::Out>| match rx.try_recv().unwrap() {
            server::Out::Message(text, _) => serde_json::from_str::<ServerMessage>(&text).unwrap(),
            _ => panic!("expected server::Out::Message"),
        };
        assert_eq!(take_msg(rx), expected);
        assert_eq!(take_msg(reconn_rx), expected);
    }

    #[test]
    fn entering_background_withdraws_phone_notification_unless_needs_input() {
        use gpui::AppContext as _;
        let (app, rx) = app_with(server::Via::Tailnet);
        let (notif_out, notif_rx, _) = Outbox::detached();
        app.update(|cx| {
            let state = cx.new(|cx| crate::app_state::AppState::new(None, Default::default(), cx));
            cx.set_global(crate::app_state::AppStateHandle(state));
            let notif = Conn::new(
                server::Via::Lan,
                "d2".into(),
                Mode::Notifications,
                rich::Granted::default(),
                notif_out,
            );
            let remote = cx.global_mut::<Remote>();
            remote.conns.insert(2, notif);
            remote.notified.insert("t-bg".into(), HashSet::from(["d1".into(), "d2".into()]));

            let events = [
                // Transition into background while idle and not waiting for input: withdraws on both.
                AppEvent::StatusChanged {
                    thread: "t-bg".into(),
                    status: crate::thread::ThreadStatus::Idle,
                    needs_input: false,
                    entered_background: true,
                },
                // Transition into background while waiting for input: keeps the needs-input alert.
                AppEvent::StatusChanged {
                    thread: "t-wait".into(),
                    status: crate::thread::ThreadStatus::Idle,
                    needs_input: true,
                    entered_background: true,
                },
                // Ordinary status change (not entering background): filtered out by subscription.
                AppEvent::StatusChanged {
                    thread: "t-other".into(),
                    status: crate::thread::ThreadStatus::Idle,
                    needs_input: false,
                    entered_background: false,
                },
            ];
            assert!(wants_notify_event(&events[0]));
            assert!(!wants_notify_event(&events[1]));
            assert!(!wants_notify_event(&events[2]));
            for event in &events {
                if wants_notify_event(event) {
                    notify(event, cx);
                }
            }
            // Direct call to `notify` with `needs_input: true` also keeps the alert.
            notify(&events[1], cx);
        });
        let expected = ServerMessage::Event(proto::Event::WithdrawNotify { thread: "t-bg".into() });
        let take_msg = |rx: &std::sync::mpsc::Receiver<server::Out>| match rx.try_recv().unwrap() {
            server::Out::Message(text, _) => serde_json::from_str::<ServerMessage>(&text).unwrap(),
            _ => panic!("expected server::Out::Message"),
        };
        assert_eq!(take_msg(&rx), expected);
        assert_eq!(take_msg(&notif_rx), expected);
        assert!(rx.try_recv().is_err(), "no withdraw for needs_input or non-entering transitions");
        assert!(notif_rx.try_recv().is_err());
    }

    #[test]
    fn an_image_reply_is_reserved_at_its_base64_size() {
        assert_eq!(reply_size(0), 256);
        assert_eq!(reply_size(3), 4 + 256);
        assert_eq!(reply_size(16 << 20), (16_usize << 20).div_ceil(3) * 4 + 256);
    }

    #[test]
    fn tailscale_out_of_order_hangs_up_on_its_phones_only() {
        let (app, rx) = app_with(server::Via::Tailnet);
        let (lan_out, lan_rx, _) = Outbox::detached();
        app.update(|cx| {
            let lan = Conn::new(
                server::Via::Lan,
                "d2".into(),
                Mode::Full,
                rich::Granted::default(),
                lan_out,
            );
            cx.global_mut::<Remote>().conns.insert(2, lan);
            tailnet_unsafe("Funnel makes it public", cx);
            let remote = cx.global::<Remote>();
            assert_eq!(remote.conns.keys().copied().collect::<Vec<_>>(), [2]);
        });
        assert!(rx.try_iter().any(|out| matches!(out, server::Out::Close)));
        assert!(lan_rx.try_iter().next().is_none());
    }

    #[test]
    fn each_look_at_tailscale_says_who_gets_in() {
        let status = |login: Option<&str>| tailscale::Status {
            backend: "Running".into(),
            dns_name: Some("mac.tail1.ts.net".into()),
            login: login.map(str::to_owned),
            tagged: false,
            https: false,
        };
        let ours = ServeAt::Ours { https: false };
        let me = Some("me@example.com");
        assert_eq!(tailnet_verdict(&status(me), Some(&ours), 1), Ok("me@example.com".into()));
        // Funnel, someone else's entry, no entry, stopped, tagged: no one.
        let funnel = ServeAt::Other("Funnel makes it public on the internet".into());
        assert!(tailnet_verdict(&status(me), Some(&funnel), 1).unwrap_err().contains("Funnel"));
        assert!(tailnet_verdict(&status(me), Some(&ServeAt::Nothing), 1).is_err());
        assert!(tailnet_verdict(&status(me), None, 1).is_err());
        let stopped = tailscale::Status { backend: "Stopped".into(), ..status(me) };
        assert!(tailnet_verdict(&stopped, Some(&ours), 1).is_err());
        let tagged = tailscale::Status { tagged: true, ..status(None) };
        assert!(tailnet_verdict(&tagged, Some(&ours), 1).is_err());

        // What follows from each: the same login lets in and keeps the
        // phones; another, or a failure, lets no one else in and hangs up.
        let admit = |verdict| admit_tailnet(Instant::now(), verdict);
        assert_eq!(admit(Ok("me@example.com".into())), None);
        let login = || SHARED.login.lock().unwrap().clone();
        assert_eq!(login().user.as_deref(), Some("me@example.com"));
        assert_eq!(admit(Ok("Me@Example.com".into())), None);
        assert!(admit(Ok("them@example.com".into())).unwrap().contains("another user"));
        assert_eq!(login().user.as_deref(), Some("them@example.com"));
        assert_eq!(admit(Err("Funnel".into())).as_deref(), Some("Funnel"));
        assert_eq!(login().user, None);
        assert!(login().checked.is_some());
        // Back in order after a failure: in again, nothing more to hang up.
        assert_eq!(admit(Ok("me@example.com".into())), None);
    }

    #[test]
    fn a_slow_look_at_tailscale_doesnt_undo_a_newer_one() {
        let mut login = Login::default();
        let older = Instant::now();
        let newer = older + Duration::from_millis(1);
        // The newer look found Funnel on and was kept first...
        assert!(login.record(newer, Err("Funnel".into())).is_some());
        // ...then the older one, from before Funnel, lands: not kept.
        assert_eq!(login.record(older, Ok("me@example.com".into())), None);
        assert_eq!(login, Login { user: None, checked: Some(newer) });
        // Nor the other way round: a stale failure doesn't undo a newer
        // all-clear (nor hang anyone up).
        let mut login = Login::default();
        assert_eq!(login.record(newer, Ok("me@example.com".into())), None);
        assert_eq!(login.record(older, Err("stopped".into())), None);
        assert_eq!(login.user.as_deref(), Some("me@example.com"));
    }

    #[test]
    fn plugins_cant_capture_the_window_while_a_pairing_secret_shows() {
        let (app, _rx) = app_with(server::Via::Lan);
        app.update(|cx| {
            assert!(!pairing_secret_live(cx));
            let (answer, _asked) = std::sync::mpsc::channel();
            let remote = cx.global_mut::<Remote>();
            remote.pairing.code_used();
            let id = remote.pairing.request(
                1,
                server::Via::Lan,
                "Pixel".into(),
                "1".into(),
                false,
                answer,
            );
            // The digits to compare are on screen.
            assert!(pairing_secret_live(cx));
            cx.global_mut::<Remote>().pairing.answer(&id, false).unwrap();
            // Answered: used up, nothing secret left to show.
            assert!(!pairing_secret_live(cx));
            // A code on offer: its QR code and link are on screen.
            cx.global_mut::<Remote>().pairing.new_code().unwrap();
            let code =
                SHARED.devices.peek().get_or_insert_with(Default::default).new_code(Instant::now());
            assert!(!code.is_empty());
            let offer = Offer { link: Some("link".into()), qr: None, expires_at: 0 };
            *SHARED.offer.lock().unwrap() = Some(offer);
            assert!(pairing_secret_live(cx));
            cancel_pairing();
            assert!(!pairing_secret_live(cx));
        });
    }

    #[test]
    fn targets_for_serve() {
        assert_eq!(target_of(&Listen::Unix("/d/remote.sock".into())), "unix:/d/remote.sock");
        let test = Listen::Tcp { port: 47444, prefix: None };
        assert_eq!(target_of(&test), "http://127.0.0.1:47444");
        // TCP for Tailscale: behind a secret, new for every listener, and
        // never in what's logged.
        let Listen::Tcp { port: 0, prefix: Some(a) } = Choice::Auto.listener(true) else {
            panic!("the fallback is any free localhost port, with a secret");
        };
        let Listen::Tcp { port: 47444, prefix: Some(b) } = Choice::Tcp(47444).listener(false)
        else {
            panic!("the setting's port, with a secret");
        };
        assert_ne!(a, b);
        assert_eq!(a.expose().len(), 32);
        let listen = Listen::Tcp { port: 5000, prefix: Some(a.clone()) };
        assert_eq!(target_of(&listen), format!("http://127.0.0.1:5000/{}", a.expose()));
        assert!(!format!("{listen:?}").contains(a.expose()));
        if cfg!(windows) {
            for choice in [Choice::Auto, Choice::Unix] {
                let Listen::Tcp { port: 0, prefix: Some(c) } = choice.listener(false) else {
                    panic!("Windows: any free localhost port, with a secret");
                };
                assert_ne!(c, a);
            }
        } else {
            assert!(matches!(Choice::Auto.listener(false), Listen::Unix(_)));
            assert!(matches!(Choice::Unix.listener(true), Listen::Unix(_)));
        }
        assert!(matches!(Choice::Test(9).listener(true), Listen::Tcp { port: 9, prefix: None }));
    }

    fn models() -> Vec<(String, crate::agent::ModelInfo)> {
        let entry = |raw: &str, name: &str, description: &str, levels: &[&str]| {
            (
                raw.to_owned(),
                crate::agent::ModelInfo {
                    value: raw.split_once(':').map_or(raw, |(_, v)| v).to_owned(),
                    display_name: name.to_owned(),
                    description: description.to_owned(),
                    effort_levels: levels.iter().map(|l| (*l).to_owned()).collect(),
                    group: None,
                },
            )
        };
        vec![
            entry(
                "hal.claude:opus",
                "Opus",
                "Opus 5.5 · Most capable",
                &["low", "medium", "high", "max"],
            ),
            entry("hal.claude:haiku", "Haiku 5.5", "", &[]),
            entry("hal.codex:gpt-5.5", "GPT-5.5", "", &["low", "medium"]),
        ]
    }

    #[test]
    fn phones_switch_models_the_picker_lists() {
        let effort = |model: &str, effort: Option<&str>, current: Option<&str>| {
            model_switch(model, effort, current, None, None, &models()).map(|s| s.effort)
        };
        // By the id the phone's picker has, or the provider's own value.
        assert_eq!(effort("hal.claude:claude-opus-5-5", Some("low"), None), Ok(Some("low".into())));
        assert_eq!(effort("hal.claude:opus", None, Some("max")), Ok(Some("max".into())));
        // Without an effort: the one it had if the model takes it, else the pinned one.
        assert_eq!(effort("hal.claude:opus", None, None), Ok(Some("high".into())));
        assert_eq!(effort("hal.codex:gpt-5.5", None, Some("max")), Ok(Some("medium".into())));
        assert_eq!(effort("hal.claude:haiku", None, Some("high")), Ok(None));
        // An effort the model doesn't take, or a model the Mac doesn't have.
        assert!(effort("hal.claude:haiku", Some("high"), None).unwrap_err().contains("Haiku"));
        assert!(effort("hal.claude:claude-opus-4-1", None, None).is_err());
    }

    #[test]
    fn phones_hand_a_started_thread_over_only_when_confirmed() {
        let switch = |model: &str, started: Option<&str>, handover: bool| {
            let ready = handover.then_some(Ok(()));
            model_switch(model, None, None, started, ready, &models()).map(|s| s.hands_over)
        };
        // The same provider: no handover, asked for or not.
        assert_eq!(switch("hal.claude:haiku", Some("hal.claude"), false), Ok(false));
        assert_eq!(switch("hal.claude:haiku", Some("hal.claude"), true), Ok(false));
        // Another provider: refused unless the user confirmed it (an older
        // app never does), then it's a handover.
        let across = switch("hal.codex:gpt-5.5", Some("hal.claude"), false).unwrap_err();
        assert!(across.contains("Hand it over"), "{across}");
        assert_eq!(switch("hal.codex:gpt-5.5", Some("hal.claude"), true), Ok(true));
        // One that hasn't started just changes provider.
        assert_eq!(switch("hal.codex:gpt-5.5", None, false), Ok(false));
        assert_eq!(switch("hal.codex:gpt-5.5", None, true), Ok(false));
        // A model the Mac doesn't have is refused all the same.
        assert!(switch("hal.codex:nope", Some("hal.claude"), true).is_err());
        // A busy thread isn't handed over: the caller hears why.
        let busy = |started: Option<&str>| {
            let ready = Some(Err("It's busy".to_owned()));
            model_switch("hal.codex:gpt-5.5", None, None, started, ready, &models())
        };
        assert_eq!(busy(Some("hal.claude")), Err("It's busy".to_owned()));
        // Busy doesn't matter when nothing is handed over.
        assert!(busy(None).is_ok());
    }

    #[test]
    fn phones_set_only_efforts_the_model_takes() {
        let view = |levels: &[&str]| convert::ModelView {
            id: None,
            name: "Opus 5.5".into(),
            effort_levels: levels.iter().map(|l| (*l).to_owned()).collect(),
        };
        assert_eq!(effort_ok("low", Some(&view(&["low", "high"]))), Ok(()));
        assert!(effort_ok("max", Some(&view(&["low", "high"]))).unwrap_err().contains("Opus 5.5"));
        assert!(effort_ok("low", Some(&view(&[]))).is_err());
        assert!(effort_ok("low", None).is_err());
    }

    #[test]
    fn modes_from_a_newer_app_are_refused() {
        // Starting a thread too: not quietly in the Mac's default mode.
        assert_eq!(new_thread_mode(None), Ok(None));
        assert_eq!(
            new_thread_mode(Some(proto::PermissionMode::Ask)),
            Ok(Some(crate::agent::PermissionMode::Ask))
        );
        assert_eq!(new_thread_mode(Some(proto::PermissionMode::Unknown)), Err(UNKNOWN_MODE.into()));
        assert_eq!(
            permission_mode(proto::PermissionMode::Plan),
            Some(crate::agent::PermissionMode::Plan)
        );
        assert_eq!(permission_mode(proto::PermissionMode::Unknown), None);
    }

    #[test]
    fn a_test_listener_is_offered_as_the_local_network_path_too() {
        let ts = Some("10.0.2.2:47490");
        // A test instance with no local-network listener: the emulator,
        // which isn't on a tailnet, dials the test listener as `lan=`.
        assert_eq!(link_lan(None, ts, true).as_deref(), Some("10.0.2.2:47490"));
        // A real local-network listener keeps its own address.
        let lan = Some("192.168.1.20:47442".to_owned());
        assert_eq!(link_lan(lan.clone(), ts, true), lan);
        // A real Mac never offers its tailnet name as `lan=`.
        assert_eq!(link_lan(None, Some("mac.tail1.ts.net:47443"), false), None);
        assert_eq!(link_lan(lan.clone(), None, false), lan);
        // A test host given by name stays in `ts=` alone: a phone refuses a
        // `lan=` that isn't an IP address.
        assert_eq!(link_lan(None, Some("localhost:47490"), true), None);
    }

    #[test]
    fn hidden_models_kv_parses_and_qualifies_legacy_claude_ids() {
        assert!(parse_hidden_models(None).is_empty());
        assert!(parse_hidden_models(Some("not json")).is_empty());
        assert_eq!(
            parse_hidden_models(Some(
                r#"["claude-haiku-5-5", "hal.antigravity:gemini-4-neon", 42]"#
            )),
            vec![
                "hal.claude:claude-haiku-5-5".to_owned(),
                "hal.antigravity:gemini-4-neon".to_owned(),
            ]
        );
    }

    #[test]
    fn phone_flush_pacing_paces_streaming_but_flushes_completion_and_computers_immediately() {
        let t0 = Instant::now();
        let streaming = vec![rich::Changed {
            item: proto::Item {
                ix: 0,
                id: 0,
                at: None,
                kind: proto::ItemKind::Assistant {
                    text: "hello".into(),
                    streaming: true,
                    images: vec![],
                },
                meta: None,
            },
            meta: None,
        }];
        let finished = vec![rich::Changed {
            item: proto::Item {
                ix: 0,
                id: 0,
                at: None,
                kind: proto::ItemKind::Assistant {
                    text: "hello world".into(),
                    streaming: false,
                    images: vec![],
                },
                meta: None,
            },
            meta: None,
        }];

        // Paired computers always flush immediately regardless of last_flush.
        assert_eq!(
            phone_item_wait(true, Some(t0), t0 + Duration::from_millis(10), &[1], &[2], &streaming),
            None
        );

        // Phone first token (length change: new item) flushes immediately.
        assert_eq!(
            phone_item_wait(false, Some(t0), t0 + Duration::from_millis(10), &[], &[1], &streaming),
            None
        );

        // Phone with no pending diff (already has latest rev) never spuriously defers.
        assert_eq!(
            phone_item_wait(
                false,
                Some(t0),
                t0 + Duration::from_millis(10),
                &[2],
                &[2],
                &streaming
            ),
            None
        );

        // Phone streaming updates at 20 Hz over 1 s flush at most every 150 ms (~7 flushes vs 20).
        let mut last = None;
        let mut flushes = 0usize;
        for step in 0..20u64 {
            let now = t0 + Duration::from_millis(step * 50);
            if phone_item_wait(false, last, now, &[step], &[step + 1], &streaming).is_none() {
                last = Some(now);
                flushes += 1;
            }
        }
        assert_eq!(flushes, 7, "1 s of 20 Hz streaming updates should pace to 7 phone flushes");

        // Completion (streaming: false) flushes immediately even 10 ms after the last streaming flush.
        assert_eq!(
            phone_item_wait(false, Some(t0), t0 + Duration::from_millis(10), &[1], &[2], &finished),
            None
        );

        // View refresh pacing: computers and direct user interactions bypass 250 ms pacing.
        assert_eq!(phone_view_wait(true, false, Some(t0), t0 + Duration::from_millis(10)), None);
        assert_eq!(phone_view_wait(false, true, Some(t0), t0 + Duration::from_millis(10)), None);
        assert_eq!(
            phone_view_wait(false, false, Some(t0), t0 + Duration::from_millis(50)),
            Some(Duration::from_millis(200))
        );
        assert_eq!(phone_view_wait(false, false, Some(t0), t0 + Duration::from_millis(250)), None);
    }

    #[test]
    fn phone_streaming_item_defers_while_computer_flushes_then_delivers_after_clock_advances() {
        use gpui::AppContext as _;
        let app = gpui::TestAppContext::single();
        let dir = std::env::temp_dir().join(format!("hal-remote-pace-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (phone_out, phone_rx, _) = Outbox::detached();
        let (desk_out, desk_rx, _) = Outbox::detached();
        let computer = rich::Granted { computer: true, ..rich::Granted::default() };
        let thread = app.update(|cx| {
            let state =
                cx.new(|cx| app_state::AppState::new(None, crate::store::Index::default(), cx));
            cx.set_global(app_state::AppStateHandle(state.clone()));
            let thread = state.update(cx, |s, cx| {
                s.start_thread_with(dir.clone(), None, app_state::NewThread::default(), cx)
            });
            thread.update(cx, |t, cx| {
                t.push_for_test(ItemKind::Assistant {
                    text: "streaming…".into(), streaming: true
                });
                cx.notify();
            });
            let (tx, _rx) = mpsc::unbounded();
            let mut remote = Remote::new(tx);
            let now = cx.background_executor().now();
            let mut phone = Conn::new(
                server::Via::Lan,
                "phone".into(),
                Mode::Full,
                rich::Granted::default(),
                phone_out,
            );
            phone.last_item_flush = Some(now);
            let desk = Conn::new(server::Via::Lan, "desk".into(), Mode::Full, computer, desk_out);
            remote.conns.insert(1, phone);
            remote.conns.insert(2, desk);
            cx.set_global(remote);
            thread
        });
        let id = app.update(|cx| thread.read(cx).id.clone());
        let drain = |rx: &std::sync::mpsc::Receiver<server::Out>| -> Vec<serde_json::Value> {
            rx.try_iter()
                .filter_map(|out| match out {
                    server::Out::Message(json, _) => serde_json::from_str(&json).ok(),
                    _ => None,
                })
                .collect()
        };

        // Both connections have the thread open at an older rev of item 0.
        app.update(|cx| {
            let remote = cx.global_mut::<Remote>();
            remote.conns.get_mut(&1).unwrap().open.insert(id.clone(), vec![0]);
            remote.conns.get_mut(&2).unwrap().open.insert(id.clone(), vec![0]);
        });

        // 50 ms later (< PHONE_FLUSH_EVERY): flush runs.
        app.executor().advance_clock(FLUSH_EVERY);
        app.update(|cx| {
            cx.global_mut::<Remote>().dirty.items.insert(id.clone());
            flush(cx);
        });

        // Paired computer receives the streaming delta immediately; phone stays deferred.
        let desk_msgs = drain(&desk_rx);
        assert_eq!(desk_msgs.len(), 1);
        assert_eq!(desk_msgs[0]["event"], "items");
        assert!(drain(&phone_rx).is_empty(), "phone streaming delta should defer within 150 ms");

        // Advance the executor clock past PHONE_FLUSH_EVERY with no further event:
        // the re-armed flush timer delivers the deferred delta to the phone.
        app.executor().advance_clock(PHONE_FLUSH_EVERY);
        app.run_until_parked();
        let phone_msgs = drain(&phone_rx);
        assert_eq!(phone_msgs.len(), 1, "re-armed flush must deliver deferred streaming delta");
        assert_eq!(phone_msgs[0]["event"], "items");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stale_skips_matching_rev_and_returns_value_when_changed() {
        let slot = Mutex::new(server::Versioned {
            rev: 4,
            value: vec![proto::PluginName { id: "tasks".into(), name: "Tasks".into() }],
        });
        assert_eq!(stale(&slot, 4), None, "matching rev must not duplicate");
        assert_eq!(
            stale(&slot, 3).map(|v| v.len()),
            Some(1),
            "stale rev must resend latest snapshot"
        );
        slot.lock().unwrap().rev = 5;
        assert_eq!(stale(&slot, 4).map(|v| v.len()), Some(1));
        assert_eq!(stale(&slot, 5), None);
    }

    #[test]
    fn phone_non_open_thread_omits_context_breakdown_until_opened() {
        let full_ctx = proto::ContextUsage {
            total_tokens: 40_000,
            max_tokens: 200_000,
            auto_compact_at: Some(160_000),
            slices: vec![proto::ContextSlice {
                id: "messages".into(),
                name: "Messages".into(),
                tokens: 30_000,
                kind: proto::ContextKind::Used,
            }],
            message_parts: vec![proto::ContextPart { name: "Tool results".into(), tokens: 12_000 }],
        };
        let mut summary: proto::ThreadSummary = serde_json::from_value(serde_json::json!({
            "id": "t1",
            "title": "Demo",
            "project": "/work/demo",
            "cwd": "/work/demo",
            "status": "idle",
            "needs_input": false,
            "unseen": false,
            "updated_at": 1,
        }))
        .unwrap();
        summary.context = Some(full_ctx.clone());
        let event = proto::Event::Thread(summary);
        let phone = rich::Granted::default();
        let computer = rich::Granted { computer: true, ..rich::Granted::default() };

        // Non-open phone connection: slices and message_parts stripped, scalar totals preserved.
        let trimmed = trim_thread_context(std::borrow::Cow::Borrowed(&event), phone, |_| false);
        let proto::Event::Thread(sent) = trimmed.as_ref() else { panic!() };
        let ctx = sent.context.as_ref().expect("scalar context stays present");
        assert_eq!(ctx.total_tokens, 40_000);
        assert_eq!(ctx.max_tokens, 200_000);
        assert_eq!(ctx.auto_compact_at, Some(160_000));
        assert!(ctx.slices.is_empty(), "non-open phone summary omits slices");
        assert!(ctx.message_parts.is_empty(), "non-open phone summary omits message_parts");

        // Open phone connection: receives full breakdown slices + message_parts.
        let open = trim_thread_context(std::borrow::Cow::Borrowed(&event), phone, |id| id == "t1");
        let proto::Event::Thread(sent_open) = open.as_ref() else { panic!() };
        assert_eq!(sent_open.context.as_ref(), Some(&full_ctx));

        // Paired computer (even when not open): receives full breakdown untouched.
        let desk = trim_thread_context(std::borrow::Cow::Borrowed(&event), computer, |_| false);
        let proto::Event::Thread(sent_desk) = desk.as_ref() else { panic!() };
        assert_eq!(sent_desk.context.as_ref(), Some(&full_ctx));
    }
}
