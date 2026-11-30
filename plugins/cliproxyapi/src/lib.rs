//! CLIProxyAPI: the allowance of each account a local CLIProxyAPI pools,
//! published on `hal.allowance/v1` for the Usage pane, and the proxy's
//! accounts in Settings › Providers. Off until the user turns it on.
//!
//! With Claude Code pointed at the proxy (`ANTHROPIC_BASE_URL`), Claude's
//! own `/usage` can't say what's left: the proxy's OAuth accounts are
//! what's limited. This reads them through the proxy's v8 management API:
//! - `GET /v8/management/credentials`: the accounts, their status and
//!   cooldowns;
//! - `POST /v8/management/requests/api-call`: a request the proxy sends
//!   upstream with the account's token, so this plugin never handles one.
//!   Through it, Anthropic's `/api/oauth/usage` (windows and reset grants,
//!   one call per account) and `/api/oauth/profile` (organization and plan,
//!   once per account);
//! - `POST /v8/management/routing/cooldown/reset`: "Clear cooldown".
//!
//! The management key lives in the macOS Keychain (`security`, fed on
//! stdin), shared with the user plugin this replaces (`user.cliproxy`), and
//! in memory: never in saved state or a log.
//!
//! Refreshes come from `allowance.refresh` and when this plugin's Settings
//! section opens (if the last is over a minute old): no timer. A reset
//! (spending a grant) is accepted only from the Usage pane and follows
//! `hal_sdk::allowance`'s rules: the attempt is on disk before anything is
//! sent (`kv-commit`), an unanswered one stays unknown and is only ever
//! sent again with the same key.

mod proxy;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use hal_sdk::allowance::{
    self, AttemptState, Badge, Bucket, Group, Offer, OfferKind, Request, Resets, Source, State,
};
use hal_sdk::http::{self, Response};
use hal_sdk::json::Value;
use hal_sdk::process::{self, Output, Spawn};
use hal_sdk::*;

use hal_sdk::allowance::emit::{self, Begun, Emitter, FollowUp, Record};
use proxy::{Cred, Grants, Profile, Relay, Usage};

const ID: &str = "hal.cliproxyapi";
const NAME: &str = "CLIProxyAPI";
const SETTINGS: &str = "settings";
const API: &str = "/v8/management";
const DEFAULT_BASE: &str = "http://127.0.0.1:8317";
const KEYCHAIN_SERVICE: &str = "halicarnassus.cliproxy";
const KEYCHAIN_ACCOUNT: &str = "management-key";
const ENABLED_KEY: &str = "enabled";
const BASE_KEY: &str = "base";
/// The offer id of "Clear cooldown" (grant ids are lower case and can't
/// contain a space, so they never clash).
const COOLDOWN: &str = "Clear cooldown";
/// Organization and plan per auth index.
const PROFILES_KEY: &str = "profiles";
const ORIGIN: &str = "cliproxyapi";
const PROVIDER: &str = "claude";
/// The source published while there's nothing to read yet (no key).
const SETUP_SOURCE: &str = "cliproxyapi:setup";
const SETUP_MESSAGE: &str = "Set up CLIProxyAPI in Settings › Providers on your Mac";
/// Reads in flight at most (the host allows 8 requests; a reset needs room).
const MAX_READS: usize = 4;
/// A view opening refreshes a reading older than this.
const STALE_SECS: u64 = 60;
/// The claim's timeout, as Claude Code's own.
const CLAIM_TIMEOUT_MS: u32 = 25_000;
const READ_TIMEOUT_MS: u32 = 30_000;
const SECRET_FIELDS: [&str; 6] = ["token", "key", "secret", "password", "cookie", "authorization"];

/// Where the management key stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyState {
    /// Reading it from the Keychain.
    Loading,
    Missing,
    /// The password dialog is up.
    Asking,
    /// Trying a key the user gave.
    Checking,
    Ready,
}

/// The management key, kept out of `Debug` output.
#[derive(Clone)]
struct Secret(String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<management key>")
    }
}

/// What a request is for.
#[derive(Clone, Debug)]
enum Req {
    /// `GET /credentials` for refresh `generation`.
    Credentials(u64),
    /// `GET /credentials` with a key being tried.
    Login(Secret),
    /// Reading an account's usage, sent at `sent_at`.
    Usage {
        index: String,
        generation: u64,
        sent_at: u64,
    },
    Profile {
        index: String,
        generation: u64,
    },
    /// The claim of attempt `id` on `source`.
    Claim {
        source: String,
        id: String,
        begun: Begun,
    },
    /// The free offer: clearing `source`'s cooldown, as attempt `id`. A
    /// resend fails as a first send does: nothing is spent either way.
    Cooldown {
        source: String,
        id: String,
    },
    /// Clearing `source`'s cooldown after attempt `id` spent a grant: its
    /// follow-up.
    FollowUp {
        source: String,
        id: String,
    },
}

impl Req {
    fn is_read(&self) -> bool {
        matches!(self, Req::Usage { .. } | Req::Profile { .. })
    }
}

/// What an `allowance.reset` will send, once checked: the request to save
/// for it, and the account as the ledger tells them apart.
#[derive(Debug, PartialEq, Eq)]
struct Plan {
    request: String,
    account: String,
}

/// What a refresh reads.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Scope {
    /// Every account.
    All,
    /// One source's account.
    Only(String),
}

/// What a running process is for.
#[derive(Clone, Debug)]
enum Proc {
    KeychainLoad,
    KeychainSave,
    KeychainDelete,
    AskKey,
}

/// The last reading of one account.
#[derive(Clone, Debug, Default)]
struct Reading {
    usage: Option<Usage>,
    fetched_at: Option<u64>,
    /// When the read that gave `usage` was sent (for settling attempts).
    read_at: Option<u64>,
    error: Option<String>,
}

#[expect(clippy::struct_excessive_bools, reason = "independent flags, not one state")]
struct Cpa {
    enabled: bool,
    base: String,
    base_draft: String,
    key: Option<String>,
    key_state: KeyState,
    /// The proxy refused the key (401): set up again.
    key_refused: bool,
    /// Why the last listing or setup step failed.
    error: Option<String>,
    version: String,
    creds: Vec<Cred>,
    /// When the account list was last read.
    listed_at: Option<u64>,
    readings: BTreeMap<String, Reading>,
    profiles: BTreeMap<String, Profile>,
    /// What's published, and the reset attempts (`hal_sdk::allowance::emit`).
    emitter: Emitter,
    /// Requests out, by their action.
    http: BTreeMap<String, (Response, Req)>,
    /// Reads waiting for a slot.
    queue: VecDeque<Req>,
    /// The refresh in flight (results from older ones are dropped).
    generation: u64,
    refreshing: bool,
    /// Only this account is being read (`allowance.refresh <source>`).
    refreshing_only: Option<String>,
    /// A refresh asked for before the key was read.
    refresh_due: bool,
    /// A refresh asked for while one ran, to start once it's done.
    refresh_again: Option<Scope>,
    processes: BTreeMap<String, Proc>,
    seq: u64,
    /// This load's prefix for process ids, so an earlier load's don't match.
    load: u64,
    /// The Settings view last drawn.
    settings_view: Option<u64>,
    /// The token of the timer that refreshes when a view opens.
    open_timer: Option<String>,
    /// Redacted answers, for `hal call hal.cliproxyapi raw`.
    raw: BTreeMap<String, String>,
}

impl Default for Cpa {
    fn default() -> Self {
        Cpa {
            enabled: false,
            base: DEFAULT_BASE.into(),
            base_draft: DEFAULT_BASE.into(),
            key: None,
            key_state: KeyState::Missing,
            key_refused: false,
            error: None,
            version: String::new(),
            creds: Vec::new(),
            listed_at: None,
            readings: BTreeMap::new(),
            profiles: BTreeMap::new(),
            emitter: Emitter::default(),
            http: BTreeMap::new(),
            queue: VecDeque::new(),
            generation: 0,
            refreshing: false,
            refreshing_only: None,
            refresh_due: false,
            refresh_again: None,
            processes: BTreeMap::new(),
            seq: 0,
            load: 0,
            settings_view: None,
            open_timer: None,
            raw: BTreeMap::new(),
        }
    }
}

fn source_id(auth_index: &str) -> String {
    format!("{ORIGIN}:{auth_index}")
}

fn obj<const N: usize>(pairs: [(&str, Value); N]) -> Value {
    Value::Object(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

fn string(s: impl Into<String>) -> Value {
    Value::String(s.into())
}

/// The `/requests/api-call` body for a request to Anthropic as the account
/// with `index`.
fn api_call(index: &str, method: &str, path: &str, data: Option<&Value>) -> Value {
    let mut body = obj([
        ("authIndex", string(index)),
        ("method", string(method)),
        ("url", string(format!("{}{path}", proxy::ANTHROPIC))),
        (
            "header",
            obj([
                ("Authorization", string("Bearer $TOKEN$")),
                ("Accept", string("application/json")),
                ("Content-Type", string("application/json")),
                ("anthropic-beta", string("oauth-2025-04-20")),
                ("User-Agent", string("claude-cli/2.1.280 (external, cli)")),
            ]),
        ),
    ]);
    if let (Some(data), Value::Object(map)) = (data, &mut body) {
        map.insert("data".into(), string(data.to_string()));
    }
    body
}

/// Replace values of secret-looking fields, for output an agent reads.
fn redact(v: &Value) -> Value {
    match v {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    let lower = k.to_lowercase();
                    let secret = SECRET_FIELDS.iter().any(|s| lower.contains(s))
                        && !matches!(v, Value::Object(_) | Value::Array(_));
                    (k.clone(), if secret { string("<redacted>") } else { redact(v) })
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(redact).collect()),
        other => other.clone(),
    }
}

/// A `security -i` or AppleScript value: double-quoted, `\` and `"` escaped.
fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

// ---- Processes (the Keychain and the key dialog) ------------------------------------

impl Cpa {
    fn spawn(&mut self, proc: Proc, command: &[&str], stdin: Option<&str>) {
        self.seq += 1;
        let id = format!("{}-{}", self.load, self.seq);
        match Spawn::new(command.iter().copied()).start(&id) {
            Ok(()) => {
                if let Some(input) = stdin
                    && let Err(err) = process::write(&id, input)
                {
                    self.error = Some(format!("Couldn't talk to {}: {err}", command[0]));
                }
                process::close_stdin(&id);
                self.processes.insert(id, proc);
            }
            Err(err) => {
                self.error = Some(err);
                if matches!(proc, Proc::KeychainLoad) {
                    self.key_state = KeyState::Missing;
                }
            }
        }
    }

    fn load_key(&mut self) {
        self.key_state = KeyState::Loading;
        let command = [
            "/usr/bin/security",
            "find-generic-password",
            "-s",
            KEYCHAIN_SERVICE,
            "-a",
            KEYCHAIN_ACCOUNT,
            "-w",
        ];
        self.spawn(Proc::KeychainLoad, &command, None);
    }

    /// Save the key with `security -i`, so it's never an argument.
    fn save_key(&mut self, key: &str) {
        let line = format!(
            "add-generic-password -U -s {} -a {} -l {} -w {}\n",
            quote(KEYCHAIN_SERVICE),
            quote(KEYCHAIN_ACCOUNT),
            quote("CLIProxyAPI management key (Halicarnassus)"),
            quote(key),
        );
        self.spawn(Proc::KeychainSave, &["/usr/bin/security", "-i"], Some(&line));
    }

    fn delete_key(&mut self) {
        let command = [
            "/usr/bin/security",
            "delete-generic-password",
            "-s",
            KEYCHAIN_SERVICE,
            "-a",
            KEYCHAIN_ACCOUNT,
        ];
        self.spawn(Proc::KeychainDelete, &command, None);
    }

    /// Ask for the key in macOS's own password dialog: it shows dots, takes
    /// a paste, and hands the key over on stdout.
    fn ask_key(&mut self) {
        let base = self.base_draft.trim().trim_end_matches('/').to_owned();
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            self.error = Some("The address must start with http:// or https://.".into());
            return;
        }
        self.base = base;
        host::kv_set(BASE_KEY, Some(&self.base));
        self.error = None;
        self.key_state = KeyState::Asking;
        let script = format!(
            "set r to display dialog {} default answer \"\" with hidden answer with title \
             \"CLIProxyAPI\" buttons {{\"Cancel\", \"Log in\"}} default button \"Log in\" cancel \
             button \"Cancel\" with icon note\nreturn text returned of r\n",
            quote(&format!("Paste the management key for {}.", self.base)),
        );
        self.spawn(Proc::AskKey, &["/usr/bin/osascript", "-"], Some(&script));
    }

    fn forget_key(&mut self) {
        self.drop_key();
        self.delete_key();
        self.publish();
    }

    /// Forget the key and all it read: back to "set up", as before the
    /// first listing (so the setup stub is published, not nothing).
    fn drop_key(&mut self) {
        self.key = None;
        self.key_state = KeyState::Missing;
        self.creds.clear();
        self.listed_at = None;
        self.readings.clear();
        self.version.clear();
        self.error = None;
        self.generation += 1;
        self.queue.clear();
        self.refreshing = false;
        self.refreshing_only = None;
        self.refresh_again = None;
    }

    fn process_exited(&mut self, id: &str, code: Option<i32>) {
        let output = String::from_utf8_lossy(&Output::new(id).read()).into_owned();
        process::forget(id);
        let Some(proc) = self.processes.remove(id) else { return };
        let ok = code == Some(0);
        match proc {
            Proc::KeychainLoad => {
                let key = output.trim_end_matches(['\n', '\r']).to_owned();
                if ok && !key.is_empty() {
                    self.key = Some(key);
                    self.key_state = KeyState::Ready;
                    if std::mem::take(&mut self.refresh_due) {
                        self.refresh(None);
                    }
                } else {
                    self.key_state = KeyState::Missing;
                    self.publish();
                }
            }
            Proc::KeychainSave if !ok => {
                self.error =
                    Some(format!("Couldn't save the key in the Keychain: {}", output.trim()));
            }
            Proc::KeychainSave | Proc::KeychainDelete => {}
            Proc::AskKey => {
                let key = output.trim_end_matches(['\n', '\r']).trim().to_owned();
                if !ok {
                    // Cancelled (or the dialog couldn't open: say why).
                    self.key_state =
                        if self.key.is_some() { KeyState::Ready } else { KeyState::Missing };
                    if !output.contains("-128") {
                        self.error =
                            Some(format!("Couldn't show the key dialog: {}", output.trim()));
                    }
                } else if key.is_empty() || key.chars().any(char::is_control) {
                    self.key_state =
                        if self.key.is_some() { KeyState::Ready } else { KeyState::Missing };
                    self.error = Some("That key was empty or had line breaks in it.".into());
                } else {
                    self.key_state = KeyState::Checking;
                    self.send(
                        Req::Login(Secret(key.clone())),
                        "GET",
                        "/credentials",
                        None,
                        &key,
                        READ_TIMEOUT_MS,
                    );
                }
            }
        }
    }
}

// ---- Requests ---------------------------------------------------------------------

impl Cpa {
    /// Send a management request with `key`. A request that can't start
    /// fails at once, through the same path as one that failed later.
    fn send(
        &mut self,
        req: Req,
        method: &str,
        path: &str,
        body: Option<&Value>,
        key: &str,
        timeout_ms: u32,
    ) {
        self.seq += 1;
        let action = format!("http:{}-{}", self.load, self.seq);
        let url = format!("{}{API}{path}", self.base.trim_end_matches('/'));
        let mut request = http::request(method, &url).bearer(key).timeout_ms(timeout_ms);
        if let Some(body) = body {
            request = request.json(body);
        }
        match request.send(&action) {
            Ok(response) => {
                self.http.insert(action, (response, req));
            }
            Err(err) => self.not_sent(req, err),
        }
    }

    /// `req` couldn't go out at all. A claim that never left spent nothing,
    /// so it ends as `Begun::failed` says; anything else fails as usual.
    fn not_sent(&mut self, req: Req, why: String) {
        if let Req::Claim { source, id, begun } = req {
            let account = self.account_of(&source);
            let message = Some(format!("Not sent: {why}"));
            self.emitter.settle(&source, &id, begun.failed(), message, account.as_deref());
            return;
        }
        self.finished(req, None, &[], "", Some(why));
    }

    fn api(&mut self, req: Req, method: &str, path: &str, body: Option<&Value>, timeout_ms: u32) {
        match self.key.clone() {
            Some(key) => self.send(req, method, path, body, &key, timeout_ms),
            None => self.not_sent(req, "No management key".into()),
        }
    }

    fn reads_in_flight(&self) -> usize {
        self.http.values().filter(|(_, req)| req.is_read()).count()
    }

    /// Send queued reads while there's room.
    fn pump(&mut self) {
        while self.reads_in_flight() < MAX_READS {
            let Some(mut req) = self.queue.pop_front() else { break };
            let (index, path) = match &mut req {
                Req::Usage { index, sent_at, .. } => {
                    // When the read behind this reading began.
                    *sent_at = host::now();
                    (index.clone(), proxy::USAGE_PATH)
                }
                Req::Profile { index, .. } => (index.clone(), proxy::PROFILE_PATH),
                _ => continue,
            };
            let body = api_call(&index, "GET", path, None);
            self.api(req, "POST", "/requests/api-call", Some(&body), READ_TIMEOUT_MS);
        }
        if self.refreshing && self.queue.is_empty() && self.reads_in_flight() == 0 {
            self.refreshing = false;
            self.refreshing_only = None;
            self.publish();
            self.refresh_queued();
        }
    }

    /// Something arrived for the request behind `action`.
    fn http_changed(&mut self, action: &str) {
        let Some((response, _)) = self.http.get_mut(action) else { return };
        let Some(info) = response.state() else {
            // Gone (the app restarted): nothing will come.
            if let Some((_, req)) = self.http.remove(action) {
                self.finished(req, None, &[], "", Some("The request was lost".into()));
            }
            return;
        };
        if !info.done {
            return;
        }
        let body = response.read_string();
        response.forget();
        let Some((_, req)) = self.http.remove(action) else { return };
        self.finished(req, info.status, &info.headers, &body, info.error);
    }

    fn finished(
        &mut self,
        req: Req,
        status: Option<u16>,
        headers: &[(String, String)],
        body: &str,
        error: Option<String>,
    ) {
        match req {
            Req::Login(Secret(key)) => self.login_answered(key, status, body, error),
            Req::Credentials(generation) => {
                if generation == self.generation {
                    self.listed(status, headers, body, error);
                }
            }
            Req::Usage { index, generation, sent_at } => {
                if generation == self.generation {
                    let relay = proxy::relay(status, body, error.as_deref());
                    self.usage_read(&index, sent_at, &relay);
                }
                self.pump();
            }
            Req::Profile { index, generation } => {
                if generation == self.generation
                    && let Relay::Upstream(200..300, body) =
                        proxy::relay(status, body, error.as_deref())
                {
                    let profile = proxy::profile(&body);
                    self.profiles.insert(index, profile);
                    host::kv_set(PROFILES_KEY, Some(&profiles_json(&self.profiles)));
                    self.publish();
                }
                self.pump();
            }
            Req::Claim { source, id, begun } => {
                let relay = proxy::relay(status, body, error.as_deref());
                self.claim_answered(&source, &id, begun, &relay);
            }
            req @ (Req::Cooldown { .. } | Req::FollowUp { .. }) => {
                self.cooldown_answered(req, status, body, error.as_deref());
            }
        }
    }
}

fn profiles_json(profiles: &BTreeMap<String, Profile>) -> String {
    let map: BTreeMap<String, Value> = profiles
        .iter()
        .map(|(k, p)| {
            let field = |v: &Option<String>| v.clone().map_or(Value::Null, Value::String);
            (k.clone(), obj([("org", field(&p.org)), ("plan", field(&p.plan))]))
        })
        .collect();
    Value::Object(map).to_string()
}

fn profiles_from(json: Option<&str>) -> BTreeMap<String, Profile> {
    let Some(Value::Object(map)) = json.and_then(Value::parse) else { return BTreeMap::new() };
    map.iter()
        .map(|(k, v)| {
            let field = |f: &str| v.get(f).and_then(Value::as_str).map(str::to_owned);
            (
                k.clone(),
                Profile { org: field("org").filter(|o| proxy::is_uuid(o)), plan: field("plan") },
            )
        })
        .collect()
}

// ---- Refreshing ---------------------------------------------------------------------

impl Cpa {
    /// Read the accounts again, then `only` this source's account, or all
    /// of them. One refresh at a time: a second ask joins the first.
    fn refresh(&mut self, only: Option<&str>) {
        if !self.enabled {
            return;
        }
        match self.key_state {
            KeyState::Ready => {}
            KeyState::Loading => {
                self.refresh_due = true;
                return;
            }
            _ => return self.publish(),
        }
        if self.refreshing {
            // After this one: what it read may be from before whatever asked.
            let asked = only.map_or(Scope::All, |s| Scope::Only(s.to_owned()));
            self.refresh_again = Some(match self.refresh_again.take() {
                Some(first) if first != asked => Scope::All,
                _ => asked,
            });
            return;
        }
        self.generation += 1;
        self.refreshing = true;
        self.refreshing_only =
            only.and_then(|s| s.strip_prefix(&format!("{ORIGIN}:"))).map(str::to_owned);
        self.queue.clear();
        self.publish();
        self.api(Req::Credentials(self.generation), "GET", "/credentials", None, READ_TIMEOUT_MS);
    }

    /// Start the refresh asked for while the last one ran, if any.
    fn refresh_queued(&mut self) {
        match self.refresh_again.take() {
            Some(Scope::All) => self.refresh(None),
            Some(Scope::Only(source)) => self.refresh(Some(&source)),
            None => {}
        }
    }

    fn login_answered(
        &mut self,
        key: String,
        status: Option<u16>,
        body: &str,
        error: Option<String>,
    ) {
        match (status, error) {
            (Some(200), None) => {
                self.save_key(&key);
                self.key = Some(key);
                self.key_state = KeyState::Ready;
                self.key_refused = false;
                self.error = None;
                self.refresh(None);
            }
            (status, error) => {
                self.key_state =
                    if self.key.is_some() { KeyState::Ready } else { KeyState::Missing };
                self.error = Some(match (status, error) {
                    (_, Some(err)) => format!("Can't reach the proxy at {}: {err}", self.base),
                    (Some(401), _) => "The proxy refused that key.".into(),
                    (Some(s), _) => http::status_error(s, body),
                    (None, None) => "No answer from the proxy".into(),
                });
            }
        }
    }

    /// The account list came back.
    fn listed(
        &mut self,
        status: Option<u16>,
        headers: &[(String, String)],
        body: &str,
        error: Option<String>,
    ) {
        let now = host::now();
        let failed = |this: &mut Self, why: String| {
            this.error = Some(why);
            this.refreshing = false;
            this.refreshing_only = None;
            this.publish();
            this.refresh_queued();
        };
        if let Some(err) = error {
            return failed(self, format!("Can't reach the proxy at {}: {err}", self.base));
        }
        match status {
            Some(200) => {}
            Some(401) => {
                self.key_refused = true;
                return failed(
                    self,
                    "The proxy no longer takes the saved key: log in again.".into(),
                );
            }
            Some(s) => {
                return failed(
                    self,
                    format!("Couldn't list the accounts: {}", http::status_error(s, body)),
                );
            }
            None => return failed(self, "No answer from the proxy".into()),
        }
        let Some(json) = Value::parse(body) else {
            return failed(self, "The proxy's account list wasn't JSON".into());
        };
        let Some(creds) = proxy::credentials(&json) else {
            return failed(self, "The proxy's account list had no accounts field".into());
        };
        self.raw.insert("credentials".into(), redact(&json).pretty());
        if let Some((_, v)) = headers.iter().find(|(k, _)| k == "x-cpa-version") {
            self.version.clone_from(v);
        }
        self.error = None;
        self.key_refused = false;
        self.listed_at = Some(now);
        let listed: BTreeSet<&str> = creds.iter().map(|c| c.auth_index.as_str()).collect();
        self.readings.retain(|index, _| listed.contains(index.as_str()));
        self.creds = creds;
        let only = self.refreshing_only.clone();
        let to_read: Vec<String> = self
            .creds
            .iter()
            .filter(|c| c.provider == PROVIDER && !c.disabled)
            .filter(|c| only.as_ref().is_none_or(|o| *o == c.auth_index))
            .map(|c| c.auth_index.clone())
            .collect();
        let generation = self.generation;
        for index in to_read {
            if self.profiles.get(&index).is_none_or(|p| p.org.is_none()) {
                self.queue.push_back(Req::Profile { index: index.clone(), generation });
            }
            self.queue.push_back(Req::Usage { index, generation, sent_at: 0 });
        }
        self.publish();
        self.pump();
    }

    fn usage_read(&mut self, index: &str, sent_at: u64, relay: &Relay) {
        let now = host::now();
        let raw = match relay {
            Relay::Upstream(_, body) => redact(body).pretty(),
            other => format!("{other:?}"),
        };
        self.raw.insert(format!("usage {index}"), raw);
        let reading = self.readings.entry(index.to_owned()).or_default();
        let result = match relay {
            Relay::Upstream(200..300, body) => proxy::usage(body),
            Relay::Upstream(status, body) => Err(proxy::upstream_error(*status, body)),
            Relay::Proxy(_, why) => Err(format!("The proxy said: {why}")),
            Relay::Failed(why) => Err(format!("No answer from the proxy ({why})")),
        };
        match result {
            Ok(usage) => {
                // A grant block that didn't parse is dropped with it: nothing
                // half-read is offered.
                reading.usage = Some(usage);
                reading.fetched_at = Some(now);
                reading.read_at = Some(sent_at);
                reading.error = None;
            }
            // The last good reading stays.
            Err(why) => reading.error = Some(why),
        }
        // A full reading may settle an unknown attempt (`publish`).
        self.publish();
    }
}

// ---- Publishing -----------------------------------------------------------------------

/// A source to publish, with what the ledger needs beside it.
struct Next {
    source: Source,
    /// The account as the ledger tells them apart ([`Cpa::account_key`]).
    account: Option<String>,
    /// When the read behind a full reading was sent; `None` otherwise.
    read_at: Option<u64>,
}

impl Cpa {
    /// The account as the ledger tells them apart: the proxy's auth index,
    /// the login's email and its organization. Another login behind the
    /// same auth index, or the proxy pointing it at another organization,
    /// is another account: an unknown attempt isn't sent there again.
    fn account_key(&self, cred: &Cred) -> String {
        let org = self.profiles.get(&cred.auth_index).and_then(|p| p.org.as_deref());
        format!(
            "{} {} {}",
            cred.auth_index,
            cred.email.as_deref().unwrap_or_default(),
            org.unwrap_or_default()
        )
    }

    /// The sources this plugin should publish now.
    fn sources(&self, now: u64) -> Vec<Next> {
        let mut out = Vec::new();
        if !self.enabled {
            return out;
        }
        let setup = self.key_state == KeyState::Missing || self.key_refused;
        for cred in self.creds.iter().filter(|c| c.provider == PROVIDER) {
            let source = self.source_for(cred, setup, now);
            let read_at = (source.state == State::Ok)
                .then(|| self.readings.get(&cred.auth_index)?.read_at)
                .flatten();
            out.push(Next { source, account: Some(self.account_key(cred)), read_at });
        }
        if self.listed_at.is_none() {
            // Nothing listed yet: the sources from last time, as they were
            // (so readers keep them), or a stub.
            for old in self.emitter.sources().filter(|s| s.id != SETUP_SOURCE) {
                let mut source = old.clone();
                if setup {
                    source.state = State::NeedsSetup(SETUP_MESSAGE.into());
                } else if self.refreshing {
                    source.state = State::Refreshing;
                } else if let Some(err) = &self.error {
                    source.state = State::Error(err.clone());
                }
                out.push(Next { source, account: None, read_at: None });
            }
            if out.is_empty() {
                let mut stub = Source::new(SETUP_SOURCE, PROVIDER, ORIGIN);
                stub.state = if setup {
                    State::NeedsSetup(SETUP_MESSAGE.into())
                } else if let Some(err) = &self.error {
                    State::Error(err.clone())
                } else if self.refreshing {
                    State::Refreshing
                } else {
                    State::Idle
                };
                out.push(Next { source: stub, account: None, read_at: None });
            }
        }
        out
    }

    fn source_for(&self, cred: &Cred, setup: bool, now: u64) -> Source {
        let id = source_id(&cred.auth_index);
        let reading = self.readings.get(&cred.auth_index);
        let usage = reading.and_then(|r| r.usage.as_ref());
        let profile = self.profiles.get(&cred.auth_index);
        let record = self.emitter.ledger().record(&id);
        let mut source = Source::new(id, PROVIDER, ORIGIN);
        source.account = Some(cred.label.clone()).filter(|l| !l.is_empty());
        source.plan = profile.and_then(|p| p.plan.clone());
        source.fetched_at = reading.and_then(|r| r.fetched_at);
        let reading_now =
            self.refreshing && self.refreshing_only.as_ref().is_none_or(|o| *o == cred.auth_index);
        source.state = if cred.disabled {
            State::NotApplicable("Turned off in the proxy".into())
        } else if setup {
            State::NeedsSetup(SETUP_MESSAGE.into())
        } else if reading_now {
            State::Refreshing
        } else if let Some(err) =
            reading.and_then(|r| r.error.clone()).or_else(|| self.error.clone())
        {
            State::Error(err)
        } else if usage.is_some() {
            State::Ok
        } else {
            State::Idle
        };
        let buckets = match usage {
            Some(usage) => usage.buckets.clone(),
            None => signal_buckets(cred),
        };
        if !buckets.is_empty() {
            source.groups.push(Group {
                id: "claude".into(),
                label: "Claude".into(),
                subtitle: None,
                description: usage.is_none().then(|| {
                    "From the rate-limit headers of the proxy's last request with it".to_owned()
                }),
                buckets,
            });
        }
        if let Some(usage) = usage {
            source.balances.clone_from(&usage.balances);
        }
        if let Some(t) = cred.retry_at.filter(|t| *t > now) {
            source.notes.push(format!("The proxy pauses it until {}", proxy::local_time(t)));
        }
        if !cred.status_message.is_empty() && !cred.disabled {
            source.notes.push(cred.status_message.clone());
        }
        if cred.cooling(now) {
            source.badges.push(Badge { label: "Cooling down".into(), detail: None });
        }
        match record.map(|r| (r.follow_up, r.follow_up_message.clone())) {
            Some((FollowUp::Pending, _)) => {
                source.notes.push("The reset went through; clearing the proxy's cooldown…".into());
            }
            Some((FollowUp::Failed, why)) => source.notes.push(format!(
                "The reset went through, but the proxy's cooldown couldn't be cleared{}: clear \
                 it again.",
                why.map(|w| format!(" ({w})")).unwrap_or_default()
            )),
            _ => {}
        }
        let grants = usage.and_then(|u| u.grants.as_ref());
        let offers = Self::offers(cred, grants, record, now);
        if !offers.is_empty() {
            source.resets = Some(Resets { offers, ..Resets::default() });
        }
        source
    }

    fn offers(
        cred: &Cred,
        grants: Option<&Grants>,
        record: Option<&Record>,
        now: u64,
    ) -> Vec<Offer> {
        let mut offers: Vec<Offer> = grants
            .map(|status| {
                status
                    .grants
                    .iter()
                    .map(|g| {
                        let why_not = proxy::blocker(status, g, now);
                        Offer {
                            id: g.id.clone(),
                            label: proxy::grant_kind(g).into(),
                            kind: OfferKind::Spend,
                            clears: Some(g.clears.clone()),
                            left: Some(g.left),
                            total: Some(g.total),
                            expires_at: g.ends_at,
                            usable_now: why_not.is_none(),
                            why_not,
                            detail: Some(g.label.clone()).filter(|l| !l.is_empty()),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let follow_up_failed = record.is_some_and(|r| r.follow_up == FollowUp::Failed);
        if cred.cooling(now) || follow_up_failed {
            offers.push(Offer {
                id: COOLDOWN.into(),
                label: "Clear cooldown".into(),
                kind: OfferKind::Free,
                clears: None,
                usable_now: true,
                detail: proxy::cooldown_warning(cred, now),
                ..Offer::default()
            });
        }
        offers
    }

    /// Publish every source (the emitter sends what changed) and withdraw
    /// what's gone. An unknown spend a fresh reading settles as spent gets
    /// its follow-up, as a spend that came back does.
    fn publish(&mut self) {
        let next = self.sources(host::now());
        let gone: Vec<String> = self
            .emitter
            .sources()
            .map(|s| s.id.clone())
            .filter(|id| !next.iter().any(|n| n.source.id == *id))
            .collect();
        let mut spent = Vec::new();
        for n in next {
            let id = n.source.id.clone();
            let unknown = self
                .emitter
                .ledger()
                .record(&id)
                .filter(|r| r.state == AttemptState::Unknown && r.offer != COOLDOWN)
                .map(|r| r.id.clone());
            self.emitter.publish(n.source, n.account.as_deref(), n.read_at);
            if let Some(attempt) = unknown
                && self
                    .emitter
                    .ledger()
                    .record(&id)
                    .is_some_and(|r| r.id == attempt && r.state == AttemptState::Reset)
            {
                spent.push((id, attempt));
            }
        }
        for id in gone {
            self.emitter.withdraw(&id);
        }
        for (source, attempt) in spent {
            self.start_follow_up(&source, &attempt);
        }
    }
}

/// The 5-hour and weekly windows from the proxy's last rate-limit headers,
/// for an account not read from Anthropic yet.
fn signal_buckets(cred: &Cred) -> Vec<Bucket> {
    let bucket = |id: &str, label: &str, window: &str, secs: u64, s: proxy::Signal| Bucket {
        id: id.into(),
        label: label.into(),
        window: Some(window.into()),
        window_secs: Some(secs),
        remaining: 1. - s.used,
        resets_at: s.resets_at,
        resets_label: None,
        detail: None,
    };
    let mut out = Vec::new();
    if let Some(s) = cred.five_hour {
        out.push(bucket("five_hour", "5-hour", "5h", 5 * 3600, s));
    }
    if let Some(s) = cred.seven_day {
        out.push(bucket("seven_day", "Weekly", "weekly", 7 * 86_400, s));
    }
    out
}

// ---- Resets -----------------------------------------------------------------------

impl Cpa {
    /// `allowance.reset`, from the Usage pane once the user confirmed
    /// (`emit::authorize_reset` passed). The ledger saves the attempt; it's
    /// sent once that's on disk ([`Cpa::send_attempt`]).
    fn reset(
        &mut self,
        source: &str,
        offer: &str,
        attempt_id: &str,
        revision: u64,
    ) -> Result<(), String> {
        let previous = self.emitter.ledger().record(source);
        let plan = self.plan_reset(previous, source, offer, attempt_id, host::now())?;
        let Plan { request, account } = plan;
        self.emitter.begin(source, offer, attempt_id, revision, Some(&account), |_| request)?;
        Ok(())
    }

    /// The proxy's own checks on an `allowance.reset`, and the exact
    /// request to save for it. The ledger checks the rest when it begins:
    /// the revision, an attempt under way or unknown, an id used before,
    /// the offer usable, and the account for "Check again". Nothing is sent
    /// or saved here.
    fn plan_reset(
        &self,
        previous: Option<&Record>,
        source: &str,
        offer: &str,
        attempt_id: &str,
        now: u64,
    ) -> Result<Plan, String> {
        if self.listed_at.is_none() {
            return Err("The proxy's accounts haven't been listed yet: refresh first.".into());
        }
        let index = source.strip_prefix(&format!("{ORIGIN}:")).ok_or("No such source")?;
        let cred = self
            .creds
            .iter()
            .find(|c| c.auth_index == index && c.provider == PROVIDER)
            .ok_or("The proxy no longer lists this account")?;
        let account = self.account_key(cred);
        // "Check again" resends the request saved for it: nothing to build,
        // and the grant may well look spent now.
        if previous.is_some_and(|r| {
            r.state == AttemptState::Unknown && r.id == attempt_id && r.offer == offer
        }) {
            return Ok(Plan { request: String::new(), account });
        }
        if !proxy::valid_request_id(attempt_id) {
            return Err("An attempt id is 1 to 64 letters, digits, - or _.".into());
        }
        if offer == COOLDOWN {
            let follow_up_failed = previous.is_some_and(|r| r.follow_up == FollowUp::Failed);
            if !cred.cooling(now) && !follow_up_failed {
                return Err("The account isn't cooling down.".into());
            }
            let request = obj([("auth_index", string(&cred.auth_index))]).to_string();
            return Ok(Plan { request, account });
        }
        let grants = self
            .readings
            .get(index)
            .and_then(|r| r.usage.as_ref()?.grants.as_ref())
            .ok_or("This account's resets haven't been read: refresh first.")?;
        let grant = grants.grants.iter().find(|g| g.id == offer).ok_or("No such reset offered")?;
        if let Some(why) = proxy::blocker(grants, grant, now) {
            return Err(format!("Can't use it now: {why}."));
        }
        let org = self
            .profiles
            .get(index)
            .and_then(|p| p.org.clone())
            .ok_or("The account's organization isn't known yet: refresh first.")?;
        let data = obj([
            ("program", string(proxy::PROGRAM)),
            ("grant_id", string(&grant.id)),
            ("request_id", string(attempt_id)),
        ]);
        let path = format!("/api/organizations/{org}/reset_rate_limits");
        Ok(Plan { request: api_call(index, "POST", &path, Some(&data)).to_string(), account })
    }

    /// The account key of `source`'s account as listed now.
    fn account_of(&self, source: &str) -> Option<String> {
        let index = source.strip_prefix(&format!("{ORIGIN}:"))?;
        let cred = self.creds.iter().find(|c| c.auth_index == index)?;
        Some(self.account_key(cred))
    }

    /// The attempt is on disk: send it, exactly as saved.
    fn send_attempt(&mut self, record: &Record, begun: Begun) {
        let Some(body) = Value::parse(&record.request) else {
            let account = self.account_of(&record.source);
            self.emitter.settle(
                &record.source,
                &record.id,
                begun.failed(),
                Some("The saved request couldn't be read back, so it wasn't sent.".into()),
                account.as_deref(),
            );
            return;
        };
        let (source, id) = (record.source.clone(), record.id.clone());
        if record.offer == COOLDOWN {
            let req = Req::Cooldown { source, id };
            self.api(req, "POST", "/routing/cooldown/reset", Some(&body), READ_TIMEOUT_MS);
        } else {
            let req = Req::Claim { source, id, begun };
            self.api(req, "POST", "/requests/api-call", Some(&body), CLAIM_TIMEOUT_MS);
        }
    }

    fn claim_answered(&mut self, source: &str, id: &str, begun: Begun, relay: &Relay) {
        let outcome = proxy::claim_outcome(relay, begun == Begun::Again);
        let spent = outcome.state == AttemptState::Reset
            || (outcome.state == AttemptState::AlreadyUsed && begun == Begun::Again);
        let account = self.account_of(source);
        // The spend is saved first; its follow-up is kept apart from it.
        self.emitter.settle(source, id, outcome.state, Some(outcome.message), account.as_deref());
        if spent {
            self.start_follow_up(source, id);
        }
        self.refresh_source(source);
    }

    /// Read one account again, after any refresh running now.
    fn refresh_source(&mut self, source: &str) {
        // While a refresh runs this queues one after it: what that one reads
        // may be from before the answer that asked.
        self.refresh(Some(source));
    }

    /// After a spend: clear the proxy's cooldown, so it routes to the account
    /// again. A follow-up: its outcome never touches the spend, and trying it
    /// again (the free offer) never sends the claim.
    fn start_follow_up(&mut self, source: &str, id: &str) {
        let Some(index) = source.strip_prefix(&format!("{ORIGIN}:")).map(str::to_owned) else {
            return;
        };
        let account = self.account_of(source);
        self.emitter.follow_up(source, id, FollowUp::Pending, None, account.as_deref());
        let body = obj([("auth_index", string(index))]);
        let req = Req::FollowUp { source: source.to_owned(), id: id.to_owned() };
        self.api(req, "POST", "/routing/cooldown/reset", Some(&body), READ_TIMEOUT_MS);
    }

    /// The proxy's answer to a cooldown clear: `Ok` if it cleared that account.
    fn cooldown_cleared(
        index: &str,
        status: Option<u16>,
        body: &str,
        error: Option<&str>,
    ) -> Result<(), String> {
        if let Some(err) = error {
            return Err(err.to_owned());
        }
        let cleared = status == Some(200)
            && Value::parse(body).is_some_and(|v| {
                v.get("status").and_then(Value::as_str) == Some("ok")
                    && v.get("auth_index").and_then(Value::as_str) == Some(index)
            });
        match status {
            _ if cleared => Ok(()),
            Some(s) => Err(http::status_error(s, body)),
            None => Err("no answer".into()),
        }
    }

    /// How a free "Clear cooldown" went. Clearing spends nothing, so a
    /// failure is `Failed` even for a resend: an unknown one would block
    /// every reset on the account, and no reading could settle it.
    fn cooldown_outcome(
        cleared: Result<(), String>,
        warning: Option<String>,
    ) -> (AttemptState, String) {
        match cleared {
            Ok(()) => (
                AttemptState::Reset,
                warning.map_or_else(
                    || "Cooldown cleared".to_owned(),
                    |w| format!("Cooldown cleared. {w}"),
                ),
            ),
            Err(why) => (AttemptState::Failed, format!("Couldn't clear the cooldown: {why}")),
        }
    }

    fn cooldown_answered(
        &mut self,
        req: Req,
        status: Option<u16>,
        body: &str,
        error: Option<&str>,
    ) {
        let (source, id, free) = match req {
            Req::Cooldown { source, id } => (source, id, true),
            Req::FollowUp { source, id } => (source, id, false),
            _ => return,
        };
        let index = source.strip_prefix(&format!("{ORIGIN}:")).unwrap_or_default();
        let cleared = Self::cooldown_cleared(index, status, body, error);
        let account = self.account_of(&source);
        if free {
            // The free offer: its own outcome. Nothing is spent either way.
            let warning = self
                .creds
                .iter()
                .find(|c| c.auth_index == index)
                .and_then(|c| proxy::cooldown_warning(c, host::now()));
            let (state, message) = Self::cooldown_outcome(cleared, warning);
            self.emitter.settle(&source, &id, state, Some(message), account.as_deref());
        } else {
            let (state, message) = match cleared {
                Ok(()) => (FollowUp::Done, None),
                Err(why) => (FollowUp::Failed, Some(why)),
            };
            self.emitter.follow_up(&source, &id, state, message, account.as_deref());
        }
        self.refresh_source(&source);
    }
}

// ---- The Settings section -----------------------------------------------------------------

fn note(body: impl Into<String>) -> El {
    text(body.into()).text_xs().text_color("text-muted")
}

fn choice(on: bool, act: String) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(10.)
        .px(10.)
        .py(8.)
        .rounded(8.)
        .border_1()
        .border_color(if on { "accent" } else { "border" })
        .bg(if on { faded("accent", 0.12) } else { Color::from("surface") })
        .on_click(act)
}

fn error_banner(err: String) -> El {
    div()
        .flex_row()
        .gap(6.)
        .items_start()
        .p(8.)
        .rounded(8.)
        .bg("danger-soft")
        .text_sm()
        .child(icon("alert").size(14.).mt(2.).text_color("danger"))
        .child(div().flex_1().min_w_0().child(sel_text(err)))
}

fn pill(label: &str, color: &str, soft: Color) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(5.)
        .px(7.)
        .py(2.)
        .rounded_full()
        .bg(soft)
        .text_xs()
        .medium()
        .child(div().size(6.).rounded_full().bg(color))
        .child(text(label.to_owned()))
}

/// One window: label, a bar filling to what's left, percent left, reset.
#[expect(clippy::cast_possible_truncation, reason = "a share 0–1 as an f32 width")]
fn meter(b: &Bucket, now: u64) -> El {
    // The bar shows what's left, as its label says.
    let left = b.remaining.clamp(0., 1.);
    let fill = match left {
        l if l <= 0.05 => "danger",
        l if l <= 0.2 => "warning",
        _ => "accent",
    };
    let reset = b
        .resets_at
        .and_then(|t| {
            Some(format!("refills in {} · {}", allowance::countdown(t, now)?, proxy::local_time(t)))
        })
        .unwrap_or_default();
    div()
        .flex_col()
        .gap(4.)
        .child(
            div()
                .flex_row()
                .items_baseline()
                .gap(8.)
                .text_xs()
                .child(
                    div()
                        .w(130.)
                        .flex_none()
                        .text_color("text-muted")
                        .truncate()
                        .child(text(b.label.clone())),
                )
                .child(
                    div().medium().child(text(format!("{} left", allowance::percent(b.remaining)))),
                )
                .child(div().flex_1())
                .child(div().text_color("text-faint").child(text(reset))),
        )
        .child(
            div()
                .h(6.)
                .w_full()
                .rounded_full()
                .bg("surface-hover")
                .overflow_hidden()
                .child(div().h_full().w_frac(left as f32).rounded_full().bg(fill)),
        )
}

/// The last 20 activity buckets: failures stacked above successes.
#[expect(clippy::cast_precision_loss, reason = "request counts drawn as bar heights")]
fn activity(key: &str, recent: &[proxy::Activity]) -> El {
    const H: f32 = 24.;
    let max = recent.iter().map(|b| b.ok + b.failed).max().unwrap_or(0).max(1) as f32;
    let bars = recent.iter().enumerate().map(|(i, b)| {
        let when = if b.time.is_empty() { String::new() } else { format!("{} · ", b.time) };
        let tip = format!("{when}{} ok · {} failed", b.ok, b.failed);
        let col = div()
            .id(format!("bar-{key}-{i}"))
            .w(6.)
            .h(H)
            .flex_col()
            .justify_end()
            .gap(1.)
            .tooltip(tip);
        if b.ok + b.failed == 0 {
            return col.child(div().h(2.).rounded(1.).bg("border"));
        }
        let seg = |n: u64| (n as f32 / max * (H - 1.)).max(2.);
        col.when(b.failed > 0, |el| el.child(div().h(seg(b.failed)).rounded(2.).bg("danger")))
            .when(b.ok > 0, |el| el.child(div().h(seg(b.ok)).rounded(2.).bg("success")))
    });
    div().flex_none().flex_row().items_end().gap(2.).h(H).children(bars)
}

impl Cpa {
    fn settings(&self, hl: Option<&str>) -> El {
        div()
            .size_full()
            .scroll_y()
            .p(18.)
            .flex_col()
            .gap(10.)
            .child(settings_heading("Use CLIProxyAPI", hl == Some("enabled")))
            .child(note(
                "Read the allowance of each Claude account a local CLIProxyAPI pools, for the \
                 Usage pane's Allowance tab. It asks the proxy (its management API), which asks \
                 Anthropic as each account. While it's off, nothing is read.",
            ))
            .child(
                div()
                    .flex_row()
                    .gap(6.)
                    .child(
                        choice(!self.enabled, action("enabled", "off"))
                            .flex_1()
                            .child(text("Off").text_sm()),
                    )
                    .child(
                        choice(self.enabled, action("enabled", "on"))
                            .flex_1()
                            .child(text("On").text_sm()),
                    ),
            )
            .when(self.enabled, |d| {
                d.child(div().h(6.)).child(self.connection(hl == Some("connection")))
            })
            .when(self.enabled && self.key_state == KeyState::Ready, |d| {
                d.child(div().h(6.)).child(self.accounts(hl == Some("accounts")))
            })
    }

    fn connection(&self, highlighted: bool) -> El {
        let busy =
            matches!(self.key_state, KeyState::Loading | KeyState::Asking | KeyState::Checking);
        let status = match self.key_state {
            KeyState::Loading => "Reading the key from the Keychain…".to_owned(),
            KeyState::Asking => "Waiting for the key…".to_owned(),
            KeyState::Checking => "Checking the key…".to_owned(),
            KeyState::Missing => "No management key yet.".to_owned(),
            KeyState::Ready if self.key_refused => "The proxy refused the saved key.".to_owned(),
            KeyState::Ready if self.version.is_empty() => "Key in your Keychain.".to_owned(),
            KeyState::Ready => format!("Connected to CLIProxyAPI {}.", self.version),
        };
        div()
            .flex_col()
            .gap(8.)
            .child(settings_heading("Connection", highlighted))
            .child(
                div()
                    .px(8.)
                    .py(6.)
                    .rounded(8.)
                    .bg("surface")
                    .border_1()
                    .border_color("border-strong")
                    .child(text_input("base", DEFAULT_BASE).max_lines(1).intercept(&["enter"])),
            )
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .when(busy, |d| d.child(spinner()))
                    .child(text(status).flex_1().min_w_0().text_sm())
                    .when(!busy, |d| {
                        let label = if self.key.is_some() { "Change key…" } else { "Log in…" };
                        d.child(primary_button(label).on_click("login"))
                    })
                    .when(!busy && self.key.is_some(), |d| {
                        d.child(ghost_button("Forget key").on_click("forget"))
                    }),
            )
            .when_some(self.error.clone(), |d, err| d.child(error_banner(err)))
            .child(note(
                "Log in asks for the management key in a macOS password dialog. It's kept in your \
                 Keychain, not in Halicarnassus's files.",
            ))
    }

    fn accounts(&self, highlighted: bool) -> El {
        let now = host::now();
        let checked = self
            .listed_at
            .map(|t| format!("Checked {}", allowance::age(t, now)))
            .unwrap_or_default();
        div()
            .flex_col()
            .gap(8.)
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .child(settings_heading("Accounts", highlighted))
                    .child(div().flex_1())
                    .child(text(checked).text_xs().text_color("text-faint"))
                    .child(if self.refreshing {
                        spinner()
                    } else {
                        icon_button("refresh").on_click("refresh").tooltip("Refresh")
                    }),
            )
            .when(self.creds.is_empty() && !self.refreshing, |d| {
                d.child(note("No accounts in the proxy."))
            })
            .children(self.creds.iter().map(|c| self.account(c, now)))
            .child(note(
                "Reset credits are spent from the Usage pane (Allowance), which asks you to \
                 confirm first.",
            ))
    }

    #[expect(clippy::too_many_lines, reason = "one account's card, top to bottom")]
    fn account(&self, c: &Cred, now: u64) -> El {
        let (status, color, soft) = if c.disabled {
            ("Off", "text-faint", faded("text-faint", 0.15))
        } else if c.quota_blocked {
            ("At its limit", "warning", Color::from("warning-soft"))
        } else if c.cooling(now) {
            ("Cooling down", "warning", Color::from("warning-soft"))
        } else if ["error", "invalid", "unavailable"].iter().any(|s| c.status.contains(s)) {
            ("Error", "danger", Color::from("danger-soft"))
        } else {
            ("Active", "success", faded("success", 0.15))
        };
        let reading = self.readings.get(&c.auth_index);
        let usage = reading.and_then(|r| r.usage.as_ref());
        let buckets = usage.map_or_else(|| signal_buckets(c), |u| u.buckets.clone());
        let record = self.emitter.ledger().record(&source_id(&c.auth_index));
        let attempt = record.map(Record::attempt);
        let grants: Vec<String> = usage
            .and_then(|u| u.grants.as_ref())
            .map(|status| {
                status
                    .grants
                    .iter()
                    .map(|g| {
                        let why =
                            proxy::blocker(status, g, now).unwrap_or_else(|| "usable now".into());
                        {
                            let label = if g.label.is_empty() {
                                String::new()
                            } else {
                                format!(" ({})", g.label)
                            };
                            format!(
                                "{}{label}: {} of {} left · {why}",
                                proxy::grant_kind(g),
                                g.left,
                                g.total
                            )
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let total = c.ok + c.failed;
        div()
            .flex_col()
            .gap(8.)
            .p(12.)
            .rounded(10.)
            .bg("surface")
            .border_1()
            .border_color("border")
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .child(
                        div()
                            .flex_none()
                            .px(6.)
                            .py(1.)
                            .rounded(5.)
                            .bg("surface-raised")
                            .border_1()
                            .border_color("border")
                            .text_xs()
                            .text_color("text-muted")
                            .child(text(provider_name(&c.provider))),
                    )
                    .child(
                        div()
                            .id(format!("acct-{}", c.auth_index))
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .medium()
                            .truncate()
                            .tooltip(c.name.clone())
                            .child(text(c.label.clone())),
                    )
                    .when_some(
                        self.profiles.get(&c.auth_index).and_then(|p| p.plan.clone()),
                        |d, plan| d.child(text(plan).text_xs().text_color("text-muted")),
                    )
                    .child(pill(status, color, soft)),
            )
            .when_some(c.retry_at.filter(|t| *t > now), |el, t| {
                let left = allowance::countdown(t, now).unwrap_or_default();
                el.child(note(format!("Paused until {} (in {left})", proxy::local_time(t))))
            })
            .when(!c.status_message.is_empty(), |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color("text-faint")
                        .child(sel_text(c.status_message.clone())),
                )
            })
            .children(buckets.iter().map(|b| meter(b, now)))
            .when(usage.is_none() && !buckets.is_empty(), |el| {
                el.child(note(
                    "From the proxy's last request with it; not read from Anthropic yet.",
                ))
            })
            .when_some(reading.and_then(|r| r.error.clone()), |el, err| {
                el.child(text(format!("Reading it failed: {err}")).text_xs().text_color("danger"))
            })
            .children(grants.into_iter().map(note))
            .when_some(attempt, |el, a| {
                let message = a.message.unwrap_or_default();
                el.child(note(format!("Last reset attempt: {} · {message}", a.state.as_str())))
            })
            .child(
                div()
                    .flex_row()
                    .items_end()
                    .gap(12.)
                    .child(note(format!("{total} requests · {} failed", c.failed)).flex_1())
                    .when(!c.recent.is_empty(), |el| el.child(activity(&c.auth_index, &c.recent))),
            )
    }
}

fn provider_name(p: &str) -> String {
    match p {
        "claude" => "Claude".into(),
        "codex" => "Codex".into(),
        "gemini" | "gemini-cli" => "Gemini".into(),
        "antigravity" => "Antigravity".into(),
        "" => "Other".into(),
        other => {
            let mut c = other.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
        }
    }
}

// ---- Plugin -----------------------------------------------------------------------------

impl Cpa {
    fn set_enabled(&mut self, on: bool) {
        if on == self.enabled {
            return;
        }
        self.enabled = on;
        host::kv_set(ENABLED_KEY, on.then_some("on"));
        if on {
            if self.key.is_none() && self.key_state != KeyState::Loading {
                self.load_key();
            }
            self.refresh_due = true;
            if self.key_state == KeyState::Ready {
                self.refresh_due = false;
                self.refresh(None);
            }
        } else {
            self.generation += 1;
            self.queue.clear();
            self.refreshing = false;
        }
        self.publish();
    }

    fn status(&self) -> String {
        let accounts: Vec<String> = self
            .creds
            .iter()
            .map(|c| {
                let reading = self.readings.get(&c.auth_index);
                let windows: Vec<String> = reading
                    .and_then(|r| r.usage.as_ref())
                    .map(|u| {
                        u.buckets
                            .iter()
                            .map(|b| {
                                format!("{} {} left", b.label, allowance::percent(b.remaining))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let err = reading
                    .and_then(|r| r.error.as_deref())
                    .map(|e| format!(" (error: {e})"))
                    .unwrap_or_default();
                let attempt = self
                    .emitter
                    .ledger()
                    .record(&source_id(&c.auth_index))
                    .map(|r| format!("\n    attempt {} on {}: {}", r.id, r.offer, r.state.as_str()))
                    .unwrap_or_default();
                format!(
                    "\n  {} {} [{}]: {}{err}{attempt}",
                    c.provider,
                    c.label,
                    c.auth_index,
                    windows.join(", ")
                )
            })
            .collect();
        let accounts = accounts.concat();
        format!(
            "enabled: {}\nbase: {}\nkey: {:?}\nversion: {}\nrefreshing: {}\nrequests: {}\nerror: {}\npublished: {}\naccounts:{accounts}",
            self.enabled,
            self.base,
            self.key_state,
            self.version,
            self.refreshing,
            self.http.len(),
            self.error.as_deref().unwrap_or("-"),
            self.emitter.sources().map(|s| s.id.as_str()).collect::<Vec<_>>().join(", "),
        )
    }
}

impl Plugin for Cpa {
    fn manifest(&self) -> Manifest {
        manifest(ID, NAME)
            .description(
                "The allowance of each account a local CLIProxyAPI pools, for the Usage pane",
            )
            .capability("process")
            .capability("local-network")
            // Its section is a tab in Settings › Providers (see `init`).
            .settings(SETTINGS, NAME, "gauge")
            .setting(
                "enabled",
                "Use CLIProxyAPI",
                "cliproxyapi cliproxy proxy allowance quota limits enable turn on off",
            )
            .setting(
                "connection",
                "Connection",
                "cliproxyapi proxy management key address login keychain",
            )
            .setting(
                "accounts",
                "Accounts",
                "cliproxyapi proxy accounts cooldown status requests reset grants",
            )
            .command("refresh", "CLIProxyAPI: Refresh accounts", None)
            .command("toggle", "CLIProxyAPI: Turn on or off", None)
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        interests::subscribe(&[]);
        host::extend(&[settings_subsection(SETTINGS_PROVIDERS, SETTINGS, NAME, "gauge", 9)]);
        self.load = host::now();
        if let Some(base) = host::kv_get(BASE_KEY) {
            self.base.clone_from(&base);
            self.base_draft = base;
        }
        self.enabled = host::kv_get(ENABLED_KEY).is_some_and(|v| v == "on");
        self.profiles = profiles_from(host::kv_get(PROFILES_KEY).as_deref());
        // The last sources and the reset attempts; a pending attempt is
        // unknown now.
        self.emitter = Emitter::load();
        // Processes from an earlier load: their answers have nowhere to go.
        for p in process::list() {
            if p.running {
                process::kill(&p.id);
            } else {
                process::forget(&p.id);
            }
        }
        if self.enabled {
            self.load_key();
        }
        // On: what the last run read, published again until a refresh. Off:
        // nothing of this plugin's stays published.
        self.publish();
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            SETTINGS => {
                if self.settings_view != Some(view.id) {
                    self.settings_view = Some(view.id);
                    host::set_input_text("base", &self.base_draft);
                    let stale =
                        self.listed_at.is_none_or(|t| host::now().saturating_sub(t) >= STALE_SECS);
                    if self.enabled && stale {
                        // Not from `render`: refreshing publishes.
                        let token = timer_token("open");
                        host::set_timer(1, &token);
                        self.open_timer = Some(token);
                    }
                }
                self.settings(highlighted_setting(view).as_deref())
            }
            _ => div(),
        }
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        // An attempt on disk now: send it.
        if let Some((record, begun)) = self.emitter.saved(&event) {
            return self.send_attempt(&record, begun);
        }
        match event {
            UiEvent::Action(a) if a.starts_with("http:") => self.http_changed(&a),
            UiEvent::Action(a) => match a.split_once(':') {
                Some(("enabled", v)) => self.set_enabled(v == "on"),
                _ => match a.as_str() {
                    "login" => self.ask_key(),
                    "forget" => self.forget_key(),
                    "refresh" => self.refresh(None),
                    _ => {}
                },
            },
            UiEvent::InputChanged(input) if input.id == "base" => self.base_draft = input.text,
            UiEvent::InputKey((input, _)) | UiEvent::InputSubmit(input) if input.id == "base" => {
                self.base_draft = input.text;
                self.ask_key();
            }
            UiEvent::Timer(token) if self.open_timer.as_deref() == Some(token.as_str()) => {
                self.open_timer = None;
                self.refresh(None);
            }
            UiEvent::Command(c) if c == "refresh" => self.refresh(None),
            UiEvent::Command(c) if c == "toggle" => self.set_enabled(!self.enabled),
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        if let HostEvent::ProcessExited((id, code)) = event {
            self.process_exited(&id, code);
        }
    }

    fn call(&mut self, method: &str, args: Vec<String>, caller: &Caller) -> Result<String, String> {
        match Request::parse(method, &args) {
            Some(Ok(Request::Refresh { source })) => {
                if !self.enabled {
                    return Err(format!("{NAME} is off: turn it on in Settings › Providers."));
                }
                self.refresh(source.as_deref());
                return Ok(String::new());
            }
            Some(Ok(Request::Reset { source, offer, attempt, revision })) => {
                emit::authorize_reset(caller)?;
                if !self.enabled {
                    return Err(format!("{NAME} is off."));
                }
                self.reset(&source, &offer, &attempt, revision)?;
                return Ok(String::new());
            }
            Some(Err(err)) => return Err(err),
            None => {}
        }
        match method {
            "status" => Ok(self.status()),
            "raw" => {
                let what = args.first().map_or("credentials", String::as_str);
                let parts: Vec<String> = self
                    .raw
                    .iter()
                    .filter(|(k, _)| k.starts_with(what))
                    .map(|(k, v)| format!("== {k}\n{v}\n"))
                    .collect();
                Ok(parts.concat())
            }
            _ => Err(format!(
                "No method “{method}”. Methods: status, raw [credentials|usage], {}, {}.",
                allowance::REFRESH,
                allowance::RESET
            )),
        }
    }
}

export_plugin!(Cpa);

#[cfg(test)]
mod tests {
    use super::*;
    use hal_sdk::allowance::emit::Ledger;

    const ORG: &str = "086bca5f-52ef-42f1-8eff-f5931b43b2c9";
    /// 2026-11-30 12:00 UTC.
    const NOW: u64 = 1_795_996_800;

    /// One active account with a usable full reset, one cooling down at its
    /// limit under subscription_only: canned answers, nothing sent.
    fn proxy_state() -> Cpa {
        let creds = Value::parse(
            r#"{"files": [
            {"auth_index": "aaa", "provider": "claude", "email": "a@example.com", "status": "active"},
            {"auth_index": "bbb", "provider": "claude", "email": "b@example.com", "status": "error",
             "quota_blocked": true, "next_retry_after": "2026-12-02T14:00:00Z",
             "status_message": "Subscription usage is at its limit; extra usage is disabled by subscription_only.",
             "quota": {"signals": {"Anthropic-Ratelimit-Unified-7d-Utilization": "0.97",
                                   "Anthropic-Ratelimit-Unified-7d-Reset": "1796220000"}}},
            {"auth_index": "ccc", "provider": "codex", "email": "c@example.com"}
        ]}"#,
        )
        .unwrap();
        let usage = Value::parse(
            r#"{"limits": [{"kind": "session", "percent": 10, "resets_at": null},
                          {"kind": "weekly_all", "percent": 95, "resets_at": "2026-12-02T14:00:00Z"}],
                "cedar_ember": {"eligible": true, "at_limit": false, "cooldown_until": null,
                  "grants": [{"id": "full-reset-2611", "label": "One full reset", "resets_total": 1,
                    "resets_left": 1, "ends_at": "2026-12-10T22:00:00Z", "clears": ["five_hour", "seven_day"],
                    "paused": false, "usable_now": true, "use_requires_limit": false, "type": "full"},
                    {"id": "weekly-only", "label": "At a limit", "resets_total": 1, "resets_left": 1,
                     "usable_now": true, "use_requires_limit": true, "type": "weekly"}]}}"#,
        )
        .unwrap();
        let mut cpa = Cpa {
            enabled: true,
            key: Some("k".into()),
            key_state: KeyState::Ready,
            creds: proxy::credentials(&creds).unwrap(),
            listed_at: Some(NOW),
            ..Cpa::default()
        };
        cpa.readings.insert(
            "aaa".into(),
            Reading {
                usage: Some(proxy::usage(&usage).unwrap()),
                fetched_at: Some(NOW),
                read_at: Some(NOW - 5),
                error: None,
            },
        );
        cpa.profiles
            .insert("aaa".into(), Profile { org: Some(ORG.into()), plan: Some("Team".into()) });
        cpa.profiles.insert("bbb".into(), Profile { org: Some(ORG.into()), plan: None });
        cpa
    }

    impl Cpa {
        /// What `publish` would hand the emitter, by id, at revision 1.
        fn built(&self) -> BTreeMap<String, Source> {
            self.sources(NOW)
                .into_iter()
                .map(|n| {
                    let mut source = n.source;
                    source.revision = 1;
                    (source.id.clone(), source)
                })
                .collect()
        }

        /// `reset` without the host: the proxy's checks, then the ledger's.
        fn try_reset(
            &self,
            ledger: &mut Ledger,
            source: &str,
            offer: &str,
            id: &str,
            revision: u64,
        ) -> Result<Begun, String> {
            let plan = self.plan_reset(ledger.record(source), source, offer, id, NOW)?;
            let built = self.built();
            let current = built.get(source).ok_or("No such source")?;
            let Plan { request, account } = plan;
            ledger.begin(current, offer, id, revision, Some(&account), |_| request, NOW)
        }
    }

    #[test]
    fn publishes_claude_accounts_with_their_offers() {
        let cpa = proxy_state();
        let next = cpa.sources(NOW);
        let ids: Vec<&str> = next.iter().map(|n| n.source.id.as_str()).collect();
        assert_eq!(ids, ["cliproxyapi:aaa", "cliproxyapi:bbb"], "Claude accounts only");
        // A full reading carries when its read began; one from headers doesn't.
        assert_eq!(next[0].read_at, Some(NOW - 5));
        assert_eq!(next[1].read_at, None);
        assert_eq!(next[0].account.as_deref(), Some(format!("aaa a@example.com {ORG}").as_str()));
        let a = &next[0].source;
        assert_eq!((a.state.clone(), a.plan.as_deref()), (State::Ok, Some("Team")));
        assert_eq!(a.groups[0].buckets.len(), 2);
        let offers = &a.resets.as_ref().unwrap().offers;
        assert_eq!(offers.len(), 2, "no cooldown to clear");
        assert!(offers[0].usable_now);
        assert_eq!(
            offers[0].clears.as_deref(),
            Some(&["five_hour".to_owned(), "seven_day".to_owned()][..])
        );
        assert_eq!(
            (offers[1].usable_now, offers[1].why_not.as_deref()),
            (false, Some("Only at a limit"))
        );
        // Not read from Anthropic yet: the proxy's headers, and only the free offer.
        let b = &next[1].source;
        assert_eq!(b.state, State::Idle);
        assert!((b.groups[0].buckets[0].remaining - 0.03).abs() < 1e-9);
        let offers = &b.resets.as_ref().unwrap().offers;
        assert_eq!((offers.len(), offers[0].kind), (1, OfferKind::Free));
        assert!(offers[0].detail.as_deref().unwrap().contains("subscription_only"));
        assert_eq!(b.badges[0].label, "Cooling down");
    }

    #[test]
    fn needs_setup_without_a_key() {
        let mut cpa = Cpa { enabled: true, key_state: KeyState::Missing, ..Cpa::default() };
        let sources = cpa.built();
        assert_eq!(sources[SETUP_SOURCE].state, State::NeedsSetup(SETUP_MESSAGE.into()));
        // Turned off: nothing.
        cpa.enabled = false;
        assert!(cpa.sources(NOW).is_empty());
        // A refused key marks every account.
        let mut cpa = proxy_state();
        cpa.key_refused = true;
        assert!(cpa.built().values().all(|s| matches!(s.state, State::NeedsSetup(_))));
    }

    #[test]
    fn a_new_reset_saves_the_exact_request() {
        let cpa = proxy_state();
        let mut ledger = Ledger::default();
        let begun = cpa.try_reset(&mut ledger, "cliproxyapi:aaa", "full-reset-2611", "req_1", 1);
        assert_eq!(begun, Ok(Begun::New));
        let record = ledger.record("cliproxyapi:aaa").unwrap();
        assert_eq!((record.state, record.left_before), (AttemptState::Pending, Some(1)));
        assert_eq!(record.account.as_deref(), Some(format!("aaa a@example.com {ORG}").as_str()));
        let request = Value::parse(&record.request).unwrap();
        assert_eq!(request.get("authIndex").and_then(Value::as_str), Some("aaa"));
        assert_eq!(request.get("method").and_then(Value::as_str), Some("POST"));
        let url = request.get("url").and_then(Value::as_str).unwrap();
        assert_eq!(
            url,
            format!("https://api.anthropic.com/api/organizations/{ORG}/reset_rate_limits")
        );
        let data = Value::parse(request.get("data").and_then(Value::as_str).unwrap()).unwrap();
        assert_eq!(data.get("program").and_then(Value::as_str), Some("cedar_ember"));
        assert_eq!(data.get("grant_id").and_then(Value::as_str), Some("full-reset-2611"));
        assert_eq!(data.get("request_id").and_then(Value::as_str), Some("req_1"));
    }

    #[test]
    fn resets_are_refused_when_anything_is_off() {
        let cpa = proxy_state();
        let refused = |cpa: &Cpa, source: &str, offer: &str, id: &str, revision: u64| {
            cpa.try_reset(&mut Ledger::default(), source, offer, id, revision).unwrap_err()
        };
        let reset = "full-reset-2611";
        assert!(refused(&cpa, "cliproxyapi:aaa", reset, "r", 0).contains("changed"));
        assert!(refused(&cpa, "cliproxyapi:zzz", reset, "r", 1).contains("no longer lists"));
        assert!(refused(&cpa, "cliproxyapi:aaa", "nope", "r", 1).contains("No such reset"));
        assert!(
            refused(&cpa, "cliproxyapi:aaa", "weekly-only", "r", 1).contains("Only at a limit")
        );
        assert!(refused(&cpa, "cliproxyapi:aaa", reset, "has space", 1).contains("attempt id"));
        assert!(refused(&cpa, "cliproxyapi:bbb", reset, "r", 1).contains("haven't been read"));
        assert!(refused(&cpa, "cliproxyapi:aaa", COOLDOWN, "r", 1).contains("isn't cooling"));
        // No organization known: refresh first.
        let mut no_org = proxy_state();
        no_org.profiles.clear();
        assert!(refused(&no_org, "cliproxyapi:aaa", reset, "r", 1).contains("organization"));
    }

    #[test]
    fn an_unknown_attempt_is_only_ever_checked_again() {
        let cpa = proxy_state();
        let reset = "full-reset-2611";
        let mut ledger = Ledger::default();
        cpa.try_reset(&mut ledger, "cliproxyapi:aaa", reset, "req_1", 1).unwrap();
        // In flight: nothing else starts.
        let err = cpa.try_reset(&mut ledger, "cliproxyapi:aaa", reset, "req_2", 1).unwrap_err();
        assert!(err.contains("under way"), "{err}");
        // The app stops before the answer: unknown.
        let mut ledger = Ledger::restore(ledger.encode().as_deref());
        let err = cpa.try_reset(&mut ledger, "cliproxyapi:aaa", reset, "req_2", 1).unwrap_err();
        assert!(err.contains("isn't known"), "{err}");
        assert!(cpa.try_reset(&mut ledger, "cliproxyapi:aaa", COOLDOWN, "c1", 1).is_err());
        // Another login behind the same auth index: not sent again.
        let mut moved = proxy_state();
        let other = Some("00000000-0000-0000-0000-000000000000".into());
        moved.profiles.insert("aaa".into(), Profile { org: other, plan: None });
        let mut copy = ledger.clone();
        let err = moved.try_reset(&mut copy, "cliproxyapi:aaa", reset, "req_1", 1).unwrap_err();
        assert!(err.contains("another account"), "{err}");
        // The same account: check again, with the request saved first.
        let saved = ledger.record("cliproxyapi:aaa").unwrap().request.clone();
        let again = cpa.try_reset(&mut ledger, "cliproxyapi:aaa", reset, "req_1", 1);
        assert_eq!(again, Ok(Begun::Again));
        assert_eq!(ledger.record("cliproxyapi:aaa").unwrap().request, saved);
    }

    #[test]
    fn clearing_a_cooldown_is_free_and_warns() {
        let cpa = proxy_state();
        let mut ledger = Ledger::default();
        let begun = cpa.try_reset(&mut ledger, "cliproxyapi:bbb", COOLDOWN, "c1", 1);
        assert_eq!(begun, Ok(Begun::New));
        let record = ledger.record("cliproxyapi:bbb").unwrap();
        let request = Value::parse(&record.request).unwrap();
        assert_eq!(request.get("auth_index").and_then(Value::as_str), Some("bbb"));
        let offer = &cpa.built()["cliproxyapi:bbb"].resets.clone().unwrap().offers[0];
        assert!(offer.detail.as_deref().unwrap().contains("subscription_only"));
    }

    #[test]
    fn a_failed_follow_up_offers_clearing_the_cooldown() {
        let mut cpa = proxy_state();
        let mut ledger = Ledger::default();
        cpa.try_reset(&mut ledger, "cliproxyapi:aaa", "full-reset-2611", "req_1", 1).unwrap();
        ledger.settle("cliproxyapi:aaa", "req_1", AttemptState::Reset, None, NOW);
        ledger.follow_up("cliproxyapi:aaa", "req_1", FollowUp::Failed, Some("HTTP 500".into()));
        cpa.emitter = Emitter::default();
        let record = ledger.record("cliproxyapi:aaa").cloned();
        // Not cooling down, but the clear after the spend failed.
        let cred = cpa.creds.iter().find(|c| c.auth_index == "aaa").unwrap().clone();
        let offers = Cpa::offers(&cred, None, record.as_ref(), NOW);
        assert_eq!(offers.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(), [COOLDOWN]);
        // And it may be used for it.
        let plan = cpa.plan_reset(record.as_ref(), "cliproxyapi:aaa", COOLDOWN, "c1", NOW);
        assert!(plan.is_ok(), "{plan:?}");
        // The spend stays settled whatever the clear does.
        assert_eq!(ledger.record("cliproxyapi:aaa").unwrap().state, AttemptState::Reset);
    }

    #[test]
    fn cooldown_answers() {
        let ok = r#"{"status": "ok", "auth_index": "bbb", "models": []}"#;
        assert_eq!(Cpa::cooldown_cleared("bbb", Some(200), ok, None), Ok(()));
        assert!(Cpa::cooldown_cleared("aaa", Some(200), ok, None).is_err(), "another account");
        assert!(
            Cpa::cooldown_cleared("bbb", Some(404), r#"{"error": "auth not found"}"#, None)
                .unwrap_err()
                .contains("auth not found")
        );
        assert!(Cpa::cooldown_cleared("bbb", None, "", Some("timed out")).is_err());
    }

    #[test]
    fn a_failed_clear_is_failed_even_when_resent() {
        // A resent spend that fails stays unknown; a clear spends nothing.
        assert_eq!(Begun::Again.failed(), AttemptState::Unknown);
        let (state, message) = Cpa::cooldown_outcome(Err("HTTP 500".into()), None);
        assert_eq!(state, AttemptState::Failed);
        assert!(message.contains("HTTP 500"));
        let (state, message) = Cpa::cooldown_outcome(Ok(()), Some("Mind the guard.".into()));
        assert_eq!(
            (state, message.as_str()),
            (AttemptState::Reset, "Cooldown cleared. Mind the guard.")
        );
    }

    #[test]
    fn a_refresh_asked_for_during_one_runs_after_it() {
        let mut cpa = proxy_state();
        cpa.refreshing = true;
        cpa.refresh(Some("cliproxyapi:aaa"));
        assert_eq!(cpa.refresh_again, Some(Scope::Only("cliproxyapi:aaa".into())));
        cpa.refresh(Some("cliproxyapi:aaa"));
        assert_eq!(cpa.refresh_again, Some(Scope::Only("cliproxyapi:aaa".into())), "the same one");
        // Another source, or all: all of them.
        cpa.refresh(Some("cliproxyapi:bbb"));
        assert_eq!(cpa.refresh_again, Some(Scope::All));
        cpa.refresh(Some("cliproxyapi:aaa"));
        assert_eq!(cpa.refresh_again, Some(Scope::All), "all wins");
        let mut all_first = proxy_state();
        all_first.refreshing = true;
        all_first.refresh(None);
        all_first.refresh(Some("cliproxyapi:aaa"));
        assert_eq!(all_first.refresh_again, Some(Scope::All));
    }

    #[test]
    fn an_empty_listing_withdraws_last_runs_sources() {
        let mut cpa = proxy_state();
        cpa.creds.clear();
        assert!(cpa.sources(NOW).is_empty(), "listed, and no accounts: nothing");
        // Before the first listing: a stub (or last run's sources).
        cpa.listed_at = None;
        let ids: Vec<String> = cpa.sources(NOW).into_iter().map(|n| n.source.id).collect();
        assert_eq!(ids, [SETUP_SOURCE]);
    }

    #[test]
    fn check_again_before_the_first_listing_asks_for_a_refresh() {
        let mut cpa = proxy_state();
        cpa.listed_at = None;
        let err =
            cpa.plan_reset(None, "cliproxyapi:aaa", "full-reset-2611", "r1", NOW).unwrap_err();
        assert!(err.contains("refresh first"), "{err}");
    }

    #[test]
    fn the_key_stays_out_of_debug_output() {
        let req = Req::Login(Secret("s3cr3t-key".into()));
        assert!(!format!("{req:?}").contains("s3cr3t"));
    }

    #[test]
    fn an_answer_during_a_refresh_gets_a_read_after_it() {
        let mut cpa = proxy_state();
        cpa.refreshing = true;
        cpa.refresh_source("cliproxyapi:aaa");
        assert_eq!(cpa.refresh_again, Some(Scope::Only("cliproxyapi:aaa".into())));
    }

    #[test]
    fn forgetting_the_key_shows_setup() {
        let mut cpa = proxy_state();
        cpa.drop_key();
        let next = cpa.sources(NOW);
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].source.id, SETUP_SOURCE);
        assert_eq!(next[0].source.state, State::NeedsSetup(SETUP_MESSAGE.into()));
    }
}
