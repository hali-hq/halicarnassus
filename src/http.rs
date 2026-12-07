//! HTTP(S) requests for plugins, to servers on this Mac and the local
//! network (the "local-network" capability): `http-request` and friends in
//! the WIT. The first user is the local-models provider, streaming chat
//! completions from Ollama.
//!
//! How it fits together:
//!
//! - [`Registry`] owns the requests, keyed by (plugin id, handle), so they
//!   outlive hot reloads and crashes as processes do. It doesn't need GPUI.
//! - Each request runs on its own thread with its own `ureq` agent: blocking
//!   I/O, nothing on the main thread. Cancelling shuts the agent down, which
//!   interrupts a read in flight.
//! - [`LocalOnly`] is the agent's resolver, so it sees every host, redirects
//!   included. It decides by the name first ([`classify`]): IP literals,
//!   `localhost`, and local-only names (`*.local`, `*.lan`, single labels…)
//!   go on; anything else is refused without a lookup. A lookup of a public
//!   name would reach whoever runs its DNS, and its answer (or none) would
//!   come back to the plugin: a channel to the internet. The addresses a name
//!   resolves to are checked too ([`is_local`]), and only those are connected
//!   to. The agent uses no proxy, which would get around it.
//! - A plugin has at most [`MAX_RUNNING`] worker threads alive, cancelled and
//!   forgotten ones included until they've stopped: cancelling can't
//!   interrupt a lookup, so counting requests instead would let a plugin
//!   start threads without end.
//! - The body goes into a ring buffer (the last [`BUFFER`] bytes) addressed
//!   by absolute offsets, as process output does.
//! - A request "pokes" the pump [`init`] starts at most once until the pump
//!   looks at it, and the pump waits a frame between rounds: a plugin hears
//!   `ui-event::action(on-change)` at most about once a frame per request.
//!   With no request running, nothing ticks.

use std::{
    collections::{HashMap, HashSet},
    io::{ErrorKind, Read as _},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs as _},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use futures::{StreamExt as _, channel::mpsc};
use gpui::App;
use ureq::{
    Agent,
    config::Config,
    http::{self, Uri},
    tls::{RootCerts, TlsConfig},
    unversioned::{
        resolver::{ResolvedSocketAddrs, Resolver},
        transport::{DefaultConnector, NextTimeout},
    },
};

use crate::{
    plugins::{
        interests::{self, Change},
        provenance::{self, Captured},
        registry as plugins,
        runtime::{
            HostState, t,
            wit::hal::plugin::host::{HttpChunk, HttpInfo, HttpSpec},
        },
    },
    processes::ring::Ring,
};

/// The capability plugins need: HTTP to local servers.
pub const CAPABILITY: &str = "local-network";

/// Worker threads one plugin can have alive at once.
const MAX_RUNNING: usize = 8;

/// Finished requests kept per plugin until it forgets them; past this the
/// oldest go when it starts another.
const MAX_KEPT: usize = 32;

/// Body bytes kept per request (the newest).
const BUFFER: usize = 4 << 20;

/// How long connecting (TLS included) may take. Local servers answer at
/// once or not at all.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Name suffixes that stay on this Mac or the local network: mDNS (`.local`)
/// and the special-use and home-router domains. A lookup of one doesn't reach
/// a server on the internet that its owner could watch.
const LOCAL_SUFFIXES: [&str; 4] = [".local", ".lan", ".home.arpa", ".internal"];

/// About one frame: the most often a request's `on-change` is delivered.
const FRAME: Duration = Duration::from_millis(16);

/// The most body read in one go.
const READ_CHUNK: usize = 64 << 10;

/// A request by (plugin id, handle).
pub type Key = (String, u32);

/// Tells the pump a request changed.
type Notify = Arc<dyn Fn(&Key) + Send + Sync>;

/// Looks a name up (the system's resolver; a stand-in in tests).
type Lookup = Arc<
    dyn Fn(&Uri, &Config, NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> + Send + Sync,
>;

/// Every plugin's requests.
pub struct Registry {
    requests: Mutex<HashMap<Key, Arc<Request>>>,
    /// Worker threads alive per plugin (see [`Live`]).
    live: Mutex<HashMap<String, Arc<AtomicUsize>>>,
    /// The last handle handed out. Seeded per launch, so a handle a plugin
    /// kept across a restart in place doesn't name a new request.
    last: AtomicU32,
    notify: Notify,
    lookup: Lookup,
}

/// One worker thread counted in its plugin's [`Registry::live`] while it's
/// alive, panics included.
struct Live(Arc<AtomicUsize>);

impl Drop for Live {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Request {
    key: Key,
    on_change: String,
    /// Where the call that started it came from: its `on-change` is
    /// delivered with it (`plugins::provenance`).
    provenance: Captured,
    state: Mutex<State>,
    /// The agent running it, once it's running: [`Request::cancel`] shuts it
    /// down.
    agent: Mutex<Option<Agent>>,
    cancelled: AtomicBool,
    /// Set when the pump has been told and hasn't looked yet.
    poked: AtomicBool,
    notify: Notify,
}

struct State {
    status: Option<u16>,
    headers: Vec<(String, String)>,
    body: Ring,
    error: Option<String>,
    /// When it finished (the body ended, it failed or was cancelled).
    finished: Option<Instant>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Request {
    /// Tell the pump, unless it has been told and hasn't looked yet.
    fn poke(&self) {
        if !self.poked.swap(true, Ordering::AcqRel) {
            (self.notify)(&self.key);
        }
    }

    fn update(&self, f: impl FnOnce(&mut State)) {
        f(&mut lock(&self.state));
        self.poke();
    }

    /// End it with `error` (none: the body ended), unless it has ended.
    fn finish(&self, error: Option<String>) {
        self.update(|state| {
            if state.finished.is_none() {
                state.finished = Some(Instant::now());
                state.error = error;
            }
        });
    }

    fn cancel(&self) {
        // Ended first: a worker that sees the flag can't end it as a success.
        self.finish(Some(CANCELLED.to_owned()));
        self.cancelled.store(true, Ordering::SeqCst);
        // Interrupts a connect or read in flight. Taken under the lock the
        // worker stores it under: either it's here to shut down, or the
        // worker stores it after this and then sees `cancelled`.
        let agent = lock(&self.agent).take();
        if let Some(agent) = agent {
            agent.shutdown();
        }
    }
}

/// How a cancelled request ends.
const CANCELLED: &str = "Cancelled.";

/// A number unlikely to repeat across launches: the time's low 32 bits of
/// nanoseconds.
fn seed() -> u32 {
    let nanos =
        SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    u32::try_from(nanos % (1 << 32)).unwrap_or(0)
}

impl Registry {
    pub fn new(notify: Notify) -> Self {
        let lookup: Lookup = Arc::new(|uri: &Uri, _: &Config, _: NextTimeout| system_lookup(uri));
        Registry::with(notify, lookup, seed())
    }

    fn with(notify: Notify, lookup: Lookup, seed: u32) -> Self {
        Registry {
            requests: Mutex::default(),
            live: Mutex::default(),
            last: AtomicU32::new(seed),
            notify,
            lookup,
        }
    }

    fn get(&self, plugin: &str, handle: u32) -> Option<Arc<Request>> {
        lock(&self.requests).get(&(plugin.to_owned(), handle)).cloned()
    }

    /// Start `spec` for `plugin` on a thread of its own. Called in the
    /// plugin's call: where that came from goes with the request.
    pub fn start(&self, plugin: &str, spec: HttpSpec, on_change: String) -> Result<u32, String> {
        let provenance = provenance::capture();
        let request = build(spec.method, &spec.url, spec.headers, spec.body)?;
        let timeout = spec.timeout_ms.map(|ms| Duration::from_millis(ms.into()));
        let live = {
            let mut live = lock(&self.live);
            let count = live.entry(plugin.to_owned()).or_default();
            if count.load(Ordering::SeqCst) >= MAX_RUNNING {
                return Err(format!(
                    "You have {MAX_RUNNING} requests running already (cancelled ones count \
                     until they've stopped): wait for one to end."
                ));
            }
            count.fetch_add(1, Ordering::SeqCst);
            Live(count.clone())
        };
        let req = {
            let mut requests = lock(&self.requests);
            let mut finished: Vec<(Instant, u32)> = Vec::new();
            for ((owner, handle), req) in requests.iter() {
                let ended = lock(&req.state).finished;
                if let (true, Some(at)) = (owner == plugin, ended) {
                    finished.push((at, *handle));
                }
            }
            // Room for one more finished request: drop the oldest.
            finished.sort_unstable();
            let excess = (finished.len() + 1).saturating_sub(MAX_KEPT);
            for (_, handle) in finished.into_iter().take(excess) {
                requests.remove(&(plugin.to_owned(), handle));
            }
            let handle = self.next_handle(&requests);
            let key = (plugin.to_owned(), handle);
            let req = Arc::new(Request {
                key: key.clone(),
                on_change,
                provenance,
                state: Mutex::new(State {
                    status: None,
                    headers: Vec::new(),
                    body: Ring::new(BUFFER),
                    error: None,
                    finished: None,
                }),
                agent: Mutex::new(None),
                cancelled: AtomicBool::new(false),
                poked: AtomicBool::new(false),
                notify: self.notify.clone(),
            });
            requests.insert(key, req.clone());
            req
        };
        let worker = req.clone();
        let lookup = self.lookup.clone();
        // A failed spawn drops the closure, and `live` with it.
        let spawned = std::thread::Builder::new()
            .name(format!("http {}#{}", req.key.0, req.key.1))
            .spawn(move || {
                let _live = live;
                let result = run(&worker, request, timeout, lookup);
                worker.finish(result.err());
                // Its connection is closed; the plugin may keep the request a while.
                drop(lock(&worker.agent).take());
            });
        if let Err(err) = spawned {
            lock(&self.requests).remove(&req.key);
            return Err(format!("Couldn't start the request: {err}"));
        }
        Ok(req.key.1)
    }

    /// A handle no request of any plugin has (they're never 0).
    fn next_handle(&self, requests: &HashMap<Key, Arc<Request>>) -> u32 {
        loop {
            let handle = self.last.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            if handle != 0 && !requests.keys().any(|(_, h)| *h == handle) {
                return handle;
            }
        }
    }

    pub fn info(&self, plugin: &str, handle: u32) -> Option<HttpInfo> {
        let req = self.get(plugin, handle)?;
        let state = lock(&req.state);
        Some(HttpInfo {
            status: state.status,
            headers: state.headers.clone(),
            received: state.body.end(),
            done: state.finished.is_some(),
            error: state.error.clone(),
        })
    }

    pub fn read(&self, plugin: &str, handle: u32, offset: u64, max: usize) -> Option<HttpChunk> {
        let req = self.get(plugin, handle)?;
        let (data, start, end) = lock(&req.state).body.read(offset, max);
        Some(HttpChunk { data, start, end })
    }

    pub fn cancel(&self, plugin: &str, handle: u32) {
        if let Some(req) = self.get(plugin, handle) {
            req.cancel();
        }
    }

    pub fn forget(&self, plugin: &str, handle: u32) {
        let req = lock(&self.requests).remove(&(plugin.to_owned(), handle));
        if let Some(req) = req {
            req.cancel();
        }
    }

    /// Cancel and drop every request `plugin` has (it was disabled, reset,
    /// removed, or the user declined the capability).
    pub fn close_plugin(&self, plugin: &str) {
        let mut gone = Vec::new();
        lock(&self.requests).retain(|(owner, _), req| {
            let keep = owner != plugin;
            if !keep {
                gone.push(req.clone());
            }
            keep
        });
        for req in gone {
            req.cancel();
        }
    }

    /// For the pump: who to tell that `key` changed, (plugin, on-change),
    /// with where the request came from, and let the request poke again.
    fn take_poke(&self, key: &Key) -> Option<((String, String), Captured)> {
        let req = lock(&self.requests).get(key).cloned()?;
        // Before the plugin reads: anything after this pokes again.
        req.poked.store(false, Ordering::Release);
        Some(((key.0.clone(), req.on_change.clone()), req.provenance))
    }
}

/// Check what a plugin asked for, and make it a request.
fn build(
    method: String,
    url: &str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
) -> Result<http::Request<Vec<u8>>, String> {
    let uri: Uri = url.parse().map_err(|err| format!("“{url}” isn't a URL: {err}"))?;
    if !matches!(uri.scheme_str(), Some("http" | "https")) {
        return Err(format!("“{url}” isn't an http:// or https:// URL."));
    }
    if uri.host().is_none_or(str::is_empty) {
        return Err(format!("“{url}” has no host."));
    }
    let method = if method.is_empty() { "GET".to_owned() } else { method };
    let method = http::Method::from_bytes(method.as_bytes())
        .map_err(|err| format!("“{method}” isn't an HTTP method: {err}"))?;
    let mut request = http::Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        let name = http::HeaderName::from_bytes(name.as_bytes())
            .map_err(|err| format!("“{name}” isn't a header name: {err}"))?;
        let value = http::HeaderValue::from_str(&value)
            .map_err(|err| format!("The {name} header's value can't be sent: {err}"))?;
        request = request.header(name, value);
    }
    request.body(body).map_err(|err| format!("Couldn't make the request: {err}"))
}

/// Run `request` for `req`, filling in its state. Errors are for people.
fn run(
    req: &Request,
    request: http::Request<Vec<u8>>,
    timeout: Option<Duration>,
    lookup: Lookup,
) -> Result<(), String> {
    let uri = request.uri().clone();
    let refused = Arc::new(Mutex::new(None));
    let resolver = LocalOnly { plugin: req.key.0.clone(), refused: refused.clone(), lookup };
    let agent = agent(timeout, resolver);
    *lock(&req.agent) = Some(agent.clone());
    if req.cancelled.load(Ordering::SeqCst) {
        return Err(CANCELLED.to_owned());
    }
    // Cancelling interrupts the I/O with an error, which `finish` ignores:
    // the request has ended as cancelled already.
    let explain = |err: ureq::Error| describe(&err, &uri, lock(&refused).take(), timeout);
    // Methods that take no body get none when it's empty, rather than a
    // `content-length: 0` some servers refuse.
    let (parts, body) = request.into_parts();
    let response = if body.is_empty()
        && matches!(parts.method, http::Method::GET | http::Method::HEAD | http::Method::OPTIONS)
    {
        agent.run(http::Request::from_parts(parts, ()))
    } else {
        agent.run(http::Request::from_parts(parts, body))
    }
    .map_err(explain)?;
    let (head, body) = response.into_parts();
    req.update(|state| {
        state.status = Some(head.status.as_u16());
        state.headers = head
            .headers
            .iter()
            .map(|(name, value)| {
                (name.as_str().to_owned(), String::from_utf8_lossy(value.as_bytes()).into_owned())
            })
            .collect();
    });
    // No limit: the ring keeps the newest bytes of a body of any size.
    let mut reader = body.into_with_config().limit(u64::MAX).reader();
    let mut buf = vec![0; READ_CHUNK];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                if req.cancelled.load(Ordering::SeqCst) {
                    return Err(CANCELLED.to_owned());
                }
                req.update(|state| state.body.push(&buf[..n]));
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) => return Err(explain(ureq::Error::from(err))),
        }
    }
}

/// An agent for one request: local addresses only, no proxy, error statuses
/// as responses, and macOS's trust store for HTTPS.
fn agent(timeout: Option<Duration>, resolver: LocalOnly) -> Agent {
    let config = Config::builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(timeout)
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
        .user_agent(concat!("Halicarnassus/", env!("CARGO_PKG_VERSION")))
        .build();
    Agent::with_parts(config, DefaultConnector::default(), resolver)
}

/// What went wrong, for people.
fn describe(
    err: &ureq::Error,
    uri: &Uri,
    refused: Option<String>,
    timeout: Option<Duration>,
) -> String {
    if let Some(refused) = refused {
        return refused;
    }
    let host = uri.host().unwrap_or_default();
    let server = uri.authority().map_or(host, |a| a.as_str());
    match err {
        ureq::Error::HostNotFound => format!("Couldn't find {host}: no such host."),
        ureq::Error::Io(io) if io.kind() == ErrorKind::ConnectionRefused => {
            format!("Nothing is listening at {server} (connection refused). Is the server running?")
        }
        ureq::Error::ConnectionFailed => format!("Couldn't connect to {server}."),
        ureq::Error::Timeout(ureq::Timeout::Connect) => {
            format!("{server} didn't answer within {} s.", CONNECT_TIMEOUT.as_secs())
        }
        ureq::Error::Timeout(_) => match timeout {
            Some(limit) => format!("Timed out after {} ms.", limit.as_millis()),
            None => "Timed out.".to_owned(),
        },
        ureq::Error::Tls(why) => format!("TLS with {host} failed: {why}"),
        ureq::Error::Rustls(why) => format!("TLS with {host} failed: {why}"),
        ureq::Error::TooManyRedirects => format!("{server} redirected too many times."),
        other => format!("{server}: {other}"),
    }
}

/// The agent's resolver: only addresses on this Mac or the local network,
/// and only names that can't reach the internet to be looked up (see the
/// module docs). Why it refused is left in `refused` for [`describe`].
struct LocalOnly {
    plugin: String,
    refused: Arc<Mutex<Option<String>>>,
    lookup: Lookup,
}

impl std::fmt::Debug for LocalOnly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalOnly").field("plugin", &self.plugin).finish_non_exhaustive()
    }
}

/// What [`LocalOnly`] does with a host, by its name alone.
#[derive(Debug, PartialEq)]
enum HostKind {
    /// An IP address: checked with [`is_local`].
    Ip(IpAddr),
    /// `localhost` or `*.localhost`: loopback, without a lookup.
    Loopback,
    /// A name whose lookup stays on the local network: look it up, then
    /// check the addresses.
    Local,
    /// Anything else: refused without a lookup.
    Public,
}

/// How [`LocalOnly`] treats `host` (as `Uri::host` gives it: IPv6 in
/// brackets).
fn classify(host: &str) -> HostKind {
    if let Some(bracketed) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        // Only an IPv6 address belongs in brackets (a zone id or an IPvFuture
        // literal isn't one we can check).
        return bracketed.parse::<IpAddr>().map_or(HostKind::Public, HostKind::Ip);
    }
    let bare = host;
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return HostKind::Ip(ip);
    }
    let name = bare.strip_suffix('.').unwrap_or(bare).to_ascii_lowercase();
    if name == "localhost" || name.ends_with(".localhost") {
        HostKind::Loopback
    } else if !name.is_empty()
        && (!name.contains('.') || LOCAL_SUFFIXES.iter().any(|s| name.ends_with(s)))
    {
        HostKind::Local
    } else {
        HostKind::Public
    }
}

impl LocalOnly {
    fn refuse(&self, host: &str) -> ureq::Error {
        *lock(&self.refused) = Some(format!(
            "{host} isn't on this device or the local network. Plugins can only reach local servers."
        ));
        ureq::Error::HostNotFound
    }
}

impl Resolver for LocalOnly {
    fn resolve(
        &self,
        uri: &Uri,
        config: &Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let host = uri.host().unwrap_or_default();
        let port = uri
            .port_u16()
            .unwrap_or_else(|| if uri.scheme_str() == Some("https") { 443 } else { 80 });
        let mut local = self.empty();
        match classify(host) {
            HostKind::Ip(ip) if is_local(ip) => local.push(SocketAddr::new(ip, port)),
            HostKind::Ip(_) | HostKind::Public => return Err(self.refuse(host)),
            HostKind::Loopback => {
                local.push(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port));
                local.push(SocketAddr::new(Ipv6Addr::LOCALHOST.into(), port));
            }
            HostKind::Local => {
                let found = (self.lookup)(uri, config, timeout)?;
                for addr in found.iter().filter(|a| is_local(a.ip())) {
                    local.push(*addr);
                }
                if local.is_empty() {
                    // Not for the plugin: the addresses are what a lookup
                    // told whoever answered it.
                    let addrs: Vec<String> = found.iter().map(|a| a.ip().to_string()).collect();
                    let plugin = &self.plugin;
                    plugin_log!(
                        plugin,
                        "[http] {host} resolves to {}: not local",
                        addrs.join(", ")
                    );
                    return Err(self.refuse(host));
                }
            }
        }
        Ok(local)
    }
}

/// Look `uri`'s host up with the system's resolver, on this thread. Not
/// ureq's resolver: with a timeout it looks up on a thread of its own and
/// stops waiting, leaving that thread running outside the plugin's
/// [`Live`] count. Here the worker waits, so it counts until the lookup
/// returns (getaddrinfo's own timeout bounds it); a cancel ends the request
/// for the plugin at once anyway.
fn system_lookup(uri: &Uri) -> Result<ResolvedSocketAddrs, ureq::Error> {
    let host = uri.host().unwrap_or_default();
    let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    let port =
        uri.port_u16().unwrap_or_else(|| if uri.scheme_str() == Some("https") { 443 } else { 80 });
    let mut addrs = ResolvedSocketAddrs::from_fn(|_| SocketAddr::from(([0, 0, 0, 0], 0)));
    for addr in (host, port).to_socket_addrs()? {
        if addrs.try_push(addr).is_err() {
            break;
        }
    }
    if addrs.is_empty() { Err(ureq::Error::HostNotFound) } else { Ok(addrs) }
}

/// Whether `ip` is on this Mac or the local network: loopback, private
/// (10/8, 172.16/12, 192.168/16, fc00::/7) or link-local (169.254/16,
/// fe80::/10), IPv4 in IPv6 included.
fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => is_local(IpAddr::V4(v4)),
            None => v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local(),
        },
    }
}

/// An agent for what the app itself fetches from the internet (pictures in
/// a pull request): the inverse of a plugin's agent. Text someone else wrote
/// picks the URL, so it mustn't reach this Mac or the local network: names
/// that stay local are refused unlooked-up, and only public addresses a
/// lookup returns are connected to (redirects included). No proxy.
pub fn public_agent(timeout: Duration) -> Agent {
    let config = Config::builder()
        .proxy(None)
        .timeout_global(Some(timeout))
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
        .user_agent(concat!("Halicarnassus/", env!("CARGO_PKG_VERSION")))
        .build();
    Agent::with_parts(config, DefaultConnector::default(), PublicOnly)
}

/// [`public_agent`]'s resolver.
#[derive(Debug)]
struct PublicOnly;

/// Whether connecting to `ip` could reach this Mac or the local network:
/// [`is_local`], or an address the system treats as this Mac (0.0.0.0, ::).
fn reaches_inside(ip: IpAddr) -> bool {
    is_local(ip) || ip.is_unspecified()
}

impl Resolver for PublicOnly {
    fn resolve(
        &self,
        uri: &Uri,
        _config: &Config,
        _timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let host = uri.host().unwrap_or_default();
        match classify(host) {
            HostKind::Loopback | HostKind::Local => return Err(ureq::Error::HostNotFound),
            HostKind::Ip(ip) if reaches_inside(ip) => return Err(ureq::Error::HostNotFound),
            HostKind::Ip(_) | HostKind::Public => {}
        }
        let mut public = ResolvedSocketAddrs::from_fn(|_| SocketAddr::from(([0, 0, 0, 0], 0)));
        for addr in system_lookup(uri)?.iter().filter(|a| !reaches_inside(a.ip())) {
            if public.try_push(*addr).is_err() {
                break;
            }
        }
        if public.is_empty() { Err(ureq::Error::HostNotFound) } else { Ok(public) }
    }
}

// ---- The app's registry, and the pump ----------------------------------------

static PUMP: Mutex<Option<mpsc::UnboundedSender<Key>>> = Mutex::new(None);

/// The app's registry. Its notifier forwards to the pump [`init`] starts.
pub fn global() -> &'static Registry {
    static GLOBAL: OnceLock<Registry> = OnceLock::new();
    GLOBAL.get_or_init(|| {
        Registry::new(Arc::new(|key: &Key| {
            if let Some(tx) = lock(&PUMP).as_ref() {
                let _ = tx.unbounded_send(key.clone());
            }
        }))
    })
}

/// Start telling plugins about their requests, on the main thread. Call
/// once at startup.
pub fn init(cx: &mut App) {
    let (tx, mut rx) = mpsc::unbounded::<Key>();
    *lock(&PUMP) = Some(tx);
    cx.spawn(async move |cx| {
        while let Some(first) = rx.next().await {
            let mut dirty: HashSet<Key> = HashSet::from([first]);
            while let Ok(key) = rx.try_recv() {
                dirty.insert(key);
            }
            cx.update(|cx| deliver(dirty, cx));
            cx.background_executor().timer(FRAME).await;
        }
    })
    .detach();
}

/// Tell each plugin whose requests changed, once per `on-change`.
fn deliver(dirty: HashSet<Key>, cx: &mut App) {
    let targets = targets(dirty.into_iter().filter_map(|key| global().take_poke(&key)));
    if targets.is_empty() {
        return;
    }
    let mut told = HashSet::new();
    for ((plugin, action), provenance) in targets {
        let event = t::UiEvent::Action(action);
        // A crashed or unloaded plugin misses it (its requests carry on, and
        // it reads them again once it's back). A trap is reported where the
        // plugin's panel is; logging here would add a line a frame.
        let _provenance = provenance.enter();
        let _ = plugins::call(&plugin, cx, |p, s| p.call_handle(s, None, &event));
        told.insert(plugin);
    }
    // Only those told may draw something else.
    for plugin in told {
        interests::bump(Change::plugin(plugin), cx);
    }
}

/// Each (plugin, on-change) once, with where its requests came from,
/// joined: one a remote view started makes the callback a remote view's.
fn targets(
    pokes: impl Iterator<Item = ((String, String), Captured)>,
) -> std::collections::BTreeMap<(String, String), Captured> {
    let mut targets = std::collections::BTreeMap::new();
    for (target, provenance) in pokes {
        targets
            .entry(target)
            .and_modify(|p: &mut Captured| *p = p.join(provenance))
            .or_insert(provenance);
    }
    targets
}

/// `http-request`: needs the capability; asks the user the first time.
pub fn request(host: &mut HostState, spec: HttpSpec, on_change: String) -> Result<u32, String> {
    crate::processes::grants::gate(host, CAPABILITY, "reach local servers", true)?;
    global().start(&host.plugin_id, spec, on_change)
}

/// Cancel and drop every request `plugin` has.
pub fn close_plugin(plugin: &str) {
    global().close_plugin(plugin);
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead as _, BufReader, Write as _},
        net::{TcpListener, TcpStream},
        sync::mpsc as std_mpsc,
        thread,
    };

    use ureq::unversioned::resolver::ArrayVec;

    use super::*;

    const PLUGIN: &str = "test.http";

    /// A registry whose pokes go to the returned channel, and whose lookups
    /// fail and are counted in [`LOOKUPS`]: no test reaches real DNS.
    fn registry() -> (Registry, std_mpsc::Receiver<Key>) {
        registry_with(
            Arc::new(|_: &Uri, _: &Config, _: NextTimeout| {
                LOOKUPS.fetch_add(1, Ordering::SeqCst);
                Err(ureq::Error::HostNotFound)
            }),
            0,
        )
    }

    /// Lookups by [`registry`]'s registries, in every test.
    static LOOKUPS: AtomicUsize = AtomicUsize::new(0);

    fn registry_with(lookup: Lookup, seed: u32) -> (Registry, std_mpsc::Receiver<Key>) {
        let (tx, rx) = std_mpsc::channel();
        let tx = Mutex::new(tx);
        let notify: Notify = Arc::new(move |key: &Key| drop(lock(&tx).send(key.clone())));
        (Registry::with(notify, lookup, seed), rx)
    }

    /// A lookup that waits until [`Gate::open`], counting the lookups that
    /// have started, then answers `answer`.
    #[derive(Default)]
    struct Gate {
        open: Mutex<bool>,
        changed: std::sync::Condvar,
        entered: AtomicUsize,
    }

    impl Gate {
        fn lookup(self: &Arc<Self>, answer: Option<SocketAddr>) -> Lookup {
            let gate = self.clone();
            Arc::new(move |_: &Uri, _: &Config, _: NextTimeout| {
                gate.entered.fetch_add(1, Ordering::SeqCst);
                let mut open = lock(&gate.open);
                while !*open {
                    open = gate.changed.wait(open).unwrap_or_else(PoisonError::into_inner);
                }
                let mut addrs = ArrayVec::from_fn(|_| SocketAddr::from(([0, 0, 0, 0], 0)));
                match answer {
                    Some(addr) => {
                        addrs.push(addr);
                        Ok(addrs)
                    }
                    None => Err(ureq::Error::HostNotFound),
                }
            })
        }

        fn open(&self) {
            *lock(&self.open) = true;
            self.changed.notify_all();
        }

        fn wait_entered(&self, n: usize) {
            let deadline = Instant::now() + Duration::from_secs(10);
            while self.entered.load(Ordering::SeqCst) < n {
                assert!(Instant::now() < deadline, "only {:?} lookups started", self.entered);
                thread::sleep(Duration::from_millis(2));
            }
        }
    }

    fn live(reg: &Registry, plugin: &str) -> usize {
        lock(&reg.live).get(plugin).map_or(0, |n| n.load(Ordering::SeqCst))
    }

    fn wait_idle(reg: &Registry, plugin: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while live(reg, plugin) > 0 {
            assert!(Instant::now() < deadline, "{} workers still alive", live(reg, plugin));
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn refusal(host: &str) -> String {
        format!(
            "{host} isn't on this device or the local network. Plugins can only reach local servers."
        )
    }

    fn spec(method: &str, url: &str) -> HttpSpec {
        HttpSpec {
            method: method.into(),
            url: url.into(),
            headers: Vec::new(),
            body: Vec::new(),
            timeout_ms: None,
        }
    }

    /// A server on a free local port that hands its first connection, once
    /// the request's head and body have been read, to `respond` with the
    /// request.
    fn serve(
        respond: impl FnOnce(TcpStream, String) + Send + 'static,
    ) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let worker = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
                request.push_str(&line);
                if line == "\r\n" || line.is_empty() {
                    break;
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            request.push_str(&String::from_utf8(body).unwrap());
            respond(stream, request);
        });
        (url, worker)
    }

    /// Wait for `f` to hold of the request's state.
    fn wait_for(reg: &Registry, handle: u32, f: impl Fn(&HttpInfo) -> bool) -> HttpInfo {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let info = reg.info(PLUGIN, handle).expect("the request is gone");
            if f(&info) {
                return info;
            }
            assert!(Instant::now() < deadline, "timed out waiting; now {info:?}");
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn body(reg: &Registry, handle: u32) -> String {
        String::from_utf8(reg.read(PLUGIN, handle, 0, usize::MAX).unwrap().data).unwrap()
    }

    #[test]
    fn the_public_agent_never_reaches_this_mac() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        server.set_nonblocking(true).unwrap();
        let port = server.local_addr().unwrap().port();
        let agent = public_agent(Duration::from_secs(2));
        for host in ["127.0.0.1", "localhost", "[::ffff:127.0.0.1]", "0.0.0.0", "printer.local"] {
            let url = format!("http://{host}:{port}/");
            assert!(agent.get(&url).call().is_err(), "{url} went through");
        }
        assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    }

    /// Astra round 5, MUST 2: a request started by what a remote view set
    /// off calls back as a remote view's, and so does a callback it shares
    /// with a local request.
    #[test]
    fn a_callback_keeps_where_its_request_came_from() {
        use crate::plugins::provenance::Provenance;
        // A lookup that fails uncounted: `LOOKUPS` is another test's.
        let (reg, _pokes) = registry_with(
            Arc::new(|_: &Uri, _: &Config, _: NextTimeout| Err(ureq::Error::HostNotFound)),
            0,
        );
        let remote = provenance::remote(|| {
            reg.start(PLUGIN, spec("GET", "http://hole.lan/"), "shared".into()).unwrap()
        });
        let local = provenance::local(|| {
            reg.start(PLUGIN, spec("GET", "http://hole.lan/"), "shared".into()).unwrap()
        });
        let alone = provenance::local(|| {
            reg.start(PLUGIN, spec("GET", "http://hole.lan/"), "alone".into()).unwrap()
        });
        let poke = |handle| reg.take_poke(&(PLUGIN.to_owned(), handle)).unwrap();
        assert_eq!(poke(remote).1.provenance(), Provenance::Remote);
        let targets = targets([poke(remote), poke(local), poke(alone)].into_iter());
        let seen: Vec<_> =
            targets.iter().map(|((_, action), p)| (action.as_str(), p.provenance())).collect();
        assert_eq!(seen, [("alone", Provenance::Local), ("shared", Provenance::Remote)]);
        reg.close_plugin(PLUGIN);
    }

    #[test]
    fn a_plain_response_with_its_request_sent_whole() {
        let (tx, got) = std_mpsc::channel();
        let (url, server) = serve(move |mut stream, request| {
            tx.send(request).unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nX-Test: yes\r\n\r\nhello")
                .unwrap();
        });
        let (reg, pokes) = registry();
        let mut post = spec("POST", &format!("{url}/v1/chat"));
        post.headers.push(("content-type".into(), "application/json".into()));
        post.body = br#"{"a":1}"#.to_vec();
        let handle = reg.start(PLUGIN, post, "chat".into()).unwrap();
        let info = wait_for(&reg, handle, |i| i.done);
        assert_eq!((info.status, info.error, info.received), (Some(200), None, 5));
        assert!(info.headers.contains(&("x-test".into(), "yes".into())));
        assert_eq!(body(&reg, handle), "hello");
        let request = got.recv().unwrap();
        assert!(request.starts_with("POST /v1/chat HTTP/1.1\r\n"), "{request}");
        assert!(request.to_ascii_lowercase().contains("content-type: application/json"));
        assert!(request.ends_with("\r\n\r\n{\"a\":1}"), "{request}");
        // The head, the body and the end were one poke: the pump hadn't looked.
        assert_eq!(pokes.try_iter().count(), 1);
        let key = (PLUGIN.to_owned(), handle);
        assert_eq!(reg.take_poke(&key).map(|(t, _)| t), Some((PLUGIN.into(), "chat".into())));
        server.join().unwrap();
    }

    #[test]
    fn a_chunked_stream_arrives_as_it_is_sent() {
        let (next, go) = std_mpsc::channel::<()>();
        let (url, server) = serve(move |mut stream, _| {
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                        Transfer-Encoding: chunked\r\n\r\n";
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(b"9\r\ndata: a\n\n\r\n").unwrap();
            stream.flush().unwrap();
            go.recv().unwrap();
            stream.write_all(b"9\r\ndata: b\n\n\r\n0\r\n\r\n").unwrap();
        });
        let (reg, _pokes) = registry();
        let handle = reg.start(PLUGIN, spec("GET", &url), "s".into()).unwrap();
        // The first event, while the server holds the rest back.
        let info = wait_for(&reg, handle, |i| i.received > 0);
        assert!(!info.done);
        assert_eq!(body(&reg, handle), "data: a\n\n");
        next.send(()).unwrap();
        let info = wait_for(&reg, handle, |i| i.done);
        assert_eq!(info.error, None);
        let rest = reg.read(PLUGIN, handle, 9, 100).unwrap();
        assert_eq!((rest.data.as_slice(), rest.start, rest.end), (&b"data: b\n\n"[..], 9, 18));
        server.join().unwrap();
    }

    #[test]
    fn an_error_status_is_a_response_with_a_body() {
        let (url, server) = serve(|mut stream, _| {
            let body = r#"{"error":"model 'x' not found"}"#;
            let response =
                format!("HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            stream.write_all(response.as_bytes()).unwrap();
        });
        let (reg, _pokes) = registry();
        let handle = reg.start(PLUGIN, spec("GET", &url), "e".into()).unwrap();
        let info = wait_for(&reg, handle, |i| i.done);
        assert_eq!((info.status, info.error), (Some(404), None));
        assert!(body(&reg, handle).contains("not found"));
        server.join().unwrap();
    }

    #[test]
    fn connection_refused_says_nothing_is_listening() {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (reg, _pokes) = registry();
        let url = format!("http://127.0.0.1:{port}/");
        let handle = reg.start(PLUGIN, spec("GET", &url), "r".into()).unwrap();
        let info = wait_for(&reg, handle, |i| i.done);
        let error = info.error.unwrap();
        assert!(error.contains("Nothing is listening"), "{error}");
        assert!(error.contains("Is the server running?"), "{error}");
        assert_eq!(info.status, None);
    }

    #[test]
    fn a_timeout_ends_it() {
        let (stop, wait) = std_mpsc::channel::<()>();
        let (url, server) = serve(move |_stream, _| {
            let _ = wait.recv();
        });
        let (reg, _pokes) = registry();
        let mut slow = spec("GET", &url);
        slow.timeout_ms = Some(200);
        let handle = reg.start(PLUGIN, slow, "t".into()).unwrap();
        let info = wait_for(&reg, handle, |i| i.done);
        assert_eq!(info.error.as_deref(), Some("Timed out after 200 ms."));
        stop.send(()).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn cancelling_ends_it_and_closes_the_connection() {
        let (closed, was_closed) = std_mpsc::channel();
        let (url, server) = serve(move |mut stream, _| {
            let head = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n";
            stream.write_all(head.as_bytes()).unwrap();
            // Nothing more: the client is left waiting until it hangs up.
            let mut rest = Vec::new();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            closed.send(stream.read_to_end(&mut rest).is_ok()).unwrap();
        });
        let (reg, _pokes) = registry();
        let handle = reg.start(PLUGIN, spec("GET", &url), "c".into()).unwrap();
        wait_for(&reg, handle, |i| i.received == 3);
        reg.cancel(PLUGIN, handle);
        let info = reg.info(PLUGIN, handle).unwrap();
        assert_eq!((info.done, info.error.as_deref()), (true, Some("Cancelled.")));
        assert!(was_closed.recv().unwrap(), "the server never saw the connection close");
        server.join().unwrap();
        // The worker ending afterwards doesn't change how it ended.
        thread::sleep(Duration::from_millis(20));
        assert_eq!(reg.info(PLUGIN, handle).unwrap().error.as_deref(), Some("Cancelled."));
        reg.forget(PLUGIN, handle);
        assert!(reg.info(PLUGIN, handle).is_none());
    }

    #[test]
    fn remote_hosts_are_refused() {
        let (reg, _pokes) = registry();
        let handle = reg.start(PLUGIN, spec("GET", "http://1.1.1.1/"), "x".into()).unwrap();
        let info = wait_for(&reg, handle, |i| i.done);
        assert_eq!(
            info.error.as_deref(),
            Some(
                "1.1.1.1 isn't on this device or the local network. Plugins can only reach local \
                 servers."
            )
        );
        let v6 = spec("GET", "https://[2606:4700::1111]/");
        let handle = reg.start(PLUGIN, v6, "x".into()).unwrap();
        let info = wait_for(&reg, handle, |i| i.done);
        assert!(info.error.unwrap().contains("isn't on this device"));
    }

    #[test]
    fn bad_requests_fail_before_starting() {
        let (reg, _pokes) = registry();
        for url in ["ftp://localhost/", "localhost:11434", "not a url", "http:///path"] {
            assert!(reg.start(PLUGIN, spec("GET", url), "x".into()).is_err(), "{url}");
        }
        let mut header = spec("GET", "http://localhost/");
        header.headers.push(("bad name".into(), "x".into()));
        assert!(reg.start(PLUGIN, header, "x".into()).is_err());
        let method = spec("NOT A METHOD", "http://localhost/");
        assert!(reg.start(PLUGIN, method, "x".into()).is_err());
        assert!(lock(&reg.requests).is_empty());
    }

    #[test]
    fn a_plugin_runs_so_many_at_once_and_closing_it_ends_them() {
        // Connections wait in the backlog, never answered.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let (reg, _pokes) = registry();
        let handles: Vec<u32> = (0..MAX_RUNNING)
            .map(|_| reg.start(PLUGIN, spec("GET", &url), "x".into()).unwrap())
            .collect();
        let refused = reg.start(PLUGIN, spec("GET", &url), "x".into()).unwrap_err();
        assert!(refused.contains("requests running already"), "{refused}");
        // Another plugin's count is its own.
        let other = reg.start("other", spec("GET", &url), "x".into()).unwrap();
        reg.close_plugin(PLUGIN);
        assert!(handles.iter().all(|h| reg.info(PLUGIN, *h).is_none()));
        assert!(reg.info("other", other).is_some());
        reg.close_plugin("other");
    }

    #[test]
    fn finished_requests_past_the_limit_go_oldest_first() {
        let (reg, _pokes) = registry();
        let start = |reg: &Registry| {
            let handle = reg.start(PLUGIN, spec("GET", "http://1.1.1.1/"), "x".into()).unwrap();
            wait_for(reg, handle, |i| i.done);
            handle
        };
        let first = start(&reg);
        for _ in 1..MAX_KEPT {
            start(&reg);
        }
        assert!(reg.info(PLUGIN, first).is_some());
        start(&reg);
        assert!(reg.info(PLUGIN, first).is_none());
        assert_eq!(lock(&reg.requests).len(), MAX_KEPT);
    }

    #[test]
    fn hosts_by_name() {
        let local = ["box", "Ollama.LOCAL.", "router.lan", "nas.home.arpa", "svc.internal"];
        for host in local {
            assert_eq!(classify(host), HostKind::Local, "{host}");
        }
        for host in ["localhost", "localhost.", "api.LocalHost"] {
            assert_eq!(classify(host), HostKind::Loopback, "{host}");
        }
        let public =
            ["example.com", "x.local.example.com", "evil.lan.example", "127.1.example.com", "."];
        for host in public {
            assert_eq!(classify(host), HostKind::Public, "{host}");
        }
        assert_eq!(classify("[::1]"), HostKind::Ip(Ipv6Addr::LOCALHOST.into()));
        for host in ["[fe80::1%25en0]", "[v1.x.lan]", "[box]"] {
            assert_eq!(classify(host), HostKind::Public, "{host}");
        }
        assert_eq!(classify("8.8.8.8"), HostKind::Ip([8, 8, 8, 8].into()));
    }

    #[test]
    fn public_names_are_refused_without_a_lookup() {
        let (reg, _pokes) = registry();
        let before = LOOKUPS.load(Ordering::SeqCst);
        for host in ["c2VjcmV0.attacker.example", "example.com", "ollama.local.example.com"] {
            let handle = reg.start(PLUGIN, spec("GET", &format!("http://{host}/")), "x".into());
            let info = wait_for(&reg, handle.unwrap(), |i| i.done);
            assert_eq!(info.error, Some(refusal(host)));
        }
        // Other tests run alongside, but none of theirs reach the lookup either.
        assert_eq!(LOOKUPS.load(Ordering::SeqCst), before);
    }

    #[test]
    fn local_names_are_looked_up_and_their_addresses_checked() {
        let gate = Arc::new(Gate::default());
        gate.open();
        let (reg, _pokes) =
            registry_with(gate.lookup(Some(SocketAddr::from(([1, 1, 1, 1], 80)))), 1);
        let handle = reg.start(PLUGIN, spec("GET", "http://nas.lan/"), "x".into()).unwrap();
        let info = wait_for(&reg, handle, |i| i.done);
        // The address the lookup found isn't told to the plugin.
        assert_eq!(info.error, Some(refusal("nas.lan")));
        assert_eq!(gate.entered.load(Ordering::SeqCst), 1);

        let (url, server) = serve(|mut stream, _| {
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").unwrap();
        });
        let addr: SocketAddr = url.trim_start_matches("http://").parse().unwrap();
        let (reg, _pokes) = registry_with(gate.lookup(Some(addr)), 1);
        let local = spec("GET", &format!("http://box:{}/", addr.port()));
        let handle = reg.start(PLUGIN, local, "x".into()).unwrap();
        let info = wait_for(&reg, handle, |i| i.done);
        assert_eq!((info.status, info.error), (Some(200), None));
        server.join().unwrap();
    }

    #[test]
    fn localhost_is_loopback() {
        let (url, server) = serve(|mut stream, _| {
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").unwrap();
        });
        let (reg, _pokes) = registry();
        let url = url.replace("127.0.0.1", "localhost");
        let handle = reg.start(PLUGIN, spec("GET", &url), "x".into()).unwrap();
        let info = wait_for(&reg, handle, |i| i.done);
        assert_eq!((info.status, info.error), (Some(200), None));
        assert_eq!(body(&reg, handle), "ok");
        server.join().unwrap();
    }

    #[test]
    fn redirects_off_the_local_network_are_refused() {
        for target in ["http://attacker.example/x", "http://1.1.1.1/x"] {
            let location = target.to_owned();
            let (url, server) = serve(move |mut stream, _| {
                let response = format!(
                    "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\n\r\n"
                );
                stream.write_all(response.as_bytes()).unwrap();
            });
            let (reg, _pokes) = registry();
            let handle = reg.start(PLUGIN, spec("GET", &url), "x".into()).unwrap();
            let info = wait_for(&reg, handle, |i| i.done);
            let host = target.trim_start_matches("http://").trim_end_matches("/x");
            assert_eq!(info.error, Some(refusal(host)));
            server.join().unwrap();
        }
    }

    #[test]
    fn cancelling_while_connecting_ends_it_at_once() {
        let gate = Arc::new(Gate::default());
        let (reg, _pokes) = registry_with(gate.lookup(None), 1);
        let handle = reg.start(PLUGIN, spec("GET", "http://slow.lan/"), "x".into()).unwrap();
        gate.wait_entered(1);
        reg.cancel(PLUGIN, handle);
        let info = reg.info(PLUGIN, handle).unwrap();
        assert_eq!((info.done, info.error.as_deref()), (true, Some(CANCELLED)));
        assert_eq!(live(&reg, PLUGIN), 1, "the worker is still in the lookup");
        gate.open();
        wait_idle(&reg, PLUGIN);
        let info = reg.info(PLUGIN, handle).unwrap();
        assert_eq!((info.status, info.error.as_deref()), (None, Some(CANCELLED)));
    }

    #[test]
    fn forgotten_workers_count_until_they_stop() {
        let gate = Arc::new(Gate::default());
        let (reg, _pokes) = registry_with(gate.lookup(None), 1);
        let start = |reg: &Registry| reg.start(PLUGIN, spec("GET", "http://hole.lan/"), "x".into());
        // Each forgotten while its lookup runs, which cancelling can't stop.
        for n in 1..=MAX_RUNNING {
            let handle = start(&reg).unwrap();
            gate.wait_entered(n);
            reg.forget(PLUGIN, handle);
        }
        assert!(lock(&reg.requests).is_empty());
        let refused = start(&reg).unwrap_err();
        assert!(refused.contains("requests running already"), "{refused}");
        gate.open();
        wait_idle(&reg, PLUGIN);
        start(&reg).unwrap();
    }

    #[test]
    fn a_timeout_during_a_lookup_counts_until_the_lookup_returns() {
        let gate = Arc::new(Gate::default());
        let (reg, _pokes) = registry_with(gate.lookup(None), 1);
        let mut quick = spec("GET", "http://slow.lan/");
        quick.timeout_ms = Some(1);
        reg.start(PLUGIN, quick, "x".into()).unwrap();
        gate.wait_entered(1);
        thread::sleep(Duration::from_millis(20));
        assert_eq!(live(&reg, PLUGIN), 1, "the lookup's thread is the worker, still counted");
        gate.open();
        wait_idle(&reg, PLUGIN);
    }

    #[test]
    fn the_system_lookup_answers_on_the_calling_thread() {
        // Literals need no DNS: this checks the port and the brackets.
        let v4 = system_lookup(&"http://127.0.0.1:8080/".parse().unwrap()).unwrap();
        assert_eq!(*v4, [SocketAddr::from(([127, 0, 0, 1], 8080))]);
        let v6 = system_lookup(&"https://[::1]/".parse().unwrap()).unwrap();
        assert_eq!(*v6, [SocketAddr::new(Ipv6Addr::LOCALHOST.into(), 443)]);
    }

    #[test]
    fn handles_skip_zero_and_ones_in_use() {
        let (reg, _pokes) = registry_with(registry().0.lookup, u32::MAX - 1);
        let refused = |reg: &Registry| {
            let handle = reg.start(PLUGIN, spec("GET", "http://1.1.1.1/"), "x".into()).unwrap();
            wait_for(reg, handle, |i| i.done);
            handle
        };
        assert_eq!(refused(&reg), u32::MAX);
        assert_eq!(refused(&reg), 1);
        // Seeded so the next would be one in use.
        reg.last.store(0, Ordering::SeqCst);
        assert_eq!(refused(&reg), 2);
        // Seeds differ between launches.
        assert_ne!(seed(), {
            thread::sleep(Duration::from_millis(1));
            seed()
        });
    }

    #[test]
    fn local_addresses() {
        let local = [
            "127.0.0.1",
            "127.8.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.20",
            "169.254.1.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:192.168.0.2",
        ];
        let remote = [
            "8.8.8.8",
            "172.32.0.1",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "2606:4700::1111",
            "::ffff:8.8.8.8",
            "::",
        ];
        for ip in local {
            assert!(is_local(ip.parse().unwrap()), "{ip}");
        }
        for ip in remote {
            assert!(!is_local(ip.parse().unwrap()), "{ip}");
        }
    }
}
