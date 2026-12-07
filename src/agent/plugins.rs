//! Provider plugins: plugins that run threads on an agent CLI (see
//! `docs/design/agent-providers.md`).
//!
//! A plugin is one by declaring the `agent-provider` capability. It tells the
//! host what it offers with `agent-provide` (name, status, models), and the
//! host drives it through its `call` export:
//!
//! - `agent.start [session, start-request]` starts an agent for a thread;
//! - `agent.command [session, command]` passes on an [`AgentCommand`];
//! - `agent.stop [session]`: the thread is done with it.
//!
//! The plugin answers with events, `agent-emit(session, [event, …])`, at any
//! time. A session id names one agent the host asked for; the plugin keeps
//! whatever it needs about it (the process, read offsets) in its session
//! store, which outlives its crashes and the app's restarts in place.
//!
//! Commands are queued and delivered from the main thread in order, rather
//! than called at once: a thread sends them from inside its own update, often
//! while a plugin call is on the stack (a plugin asking the host to
//! interrupt a thread), and plugins can't be called reentrantly.
//!
//! All of this is process-wide state rather than gpui globals: host
//! functions get only `&App`, and `AgentSession` has no `cx` at all.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        Arc, LazyLock, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering},
    },
};

use futures::{
    StreamExt as _,
    channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
};
use gpui::App;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::protocol::{
    AgentCommand, AgentEvent, DeliveryOrigin, ModelInfo, ProviderInfo, StartRequest,
};
use crate::plugins::{registry, runtime::t};

/// The capability that makes a plugin an agent provider.
pub const CAPABILITY: &str = "agent-provider";

/// Most events kept for a session no thread has yet (one a restarted app
/// hasn't adopted yet). Past this they're dropped, oldest first.
const MAX_ORPHANED: usize = 10_000;

/// What the providers said about themselves, by plugin id.
static PROVIDERS: LazyLock<Mutex<BTreeMap<String, ProviderInfo>>> = LazyLock::new(Default::default);

/// Each provider's last full model list, by plugin id: what a new thread's
/// model is checked against while the provider refreshes its own (stale while
/// revalidating). Kept in [`KNOWN_FILE`] across launches.
static KNOWN: LazyLock<Mutex<BTreeMap<String, Known>>> = LazyLock::new(Default::default);

/// Hands [`KNOWN`] to the thread that writes it to disk (set by [`init`];
/// tests never write).
static KNOWN_WRITER: OnceLock<std::sync::mpsc::Sender<()>> = OnceLock::new();

/// Where [`KNOWN`] is kept, in the data folder.
const KNOWN_FILE: &str = "provider-models.json";

/// A provider's last full model list (see [`KNOWN`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Known {
    name: String,
    models: Vec<ModelInfo>,
    #[serde(default)]
    model_prefixes: Vec<String>,
}

/// Where each live session's events go, by session id.
static ROUTES: LazyLock<Mutex<HashMap<String, Route>>> = LazyLock::new(Default::default);

/// Events for a session no thread has (yet): the plugin's, and the events.
type Orphaned = (String, Vec<AgentEvent>);

/// Events for sessions no thread has (yet), by session id.
static ORPHANS: LazyLock<Mutex<HashMap<String, Orphaned>>> = LazyLock::new(Default::default);

/// Sessions the host is done with: their late events are refused, not kept.
static ENDED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

/// Commands on their way to plugins (see [`init`]).
static OUTBOX: OnceLock<UnboundedSender<Delivery>> = OnceLock::new();

/// Commands queued in [`OUTBOX`] and not yet delivered (see [`commands_pending`]).
static PENDING: AtomicUsize = AtomicUsize::new(0);

fn lock<T>(mutex: &'static Mutex<T>) -> MutexGuard<'static, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct Route {
    plugin: String,
    tx: UnboundedSender<AgentEvent>,
    /// Events sent to the thread (see [`PluginSession::is_quiet`]).
    sent: Arc<AtomicU64>,
    /// Paused for a handoff: events wait in `held` instead.
    paused: bool,
    held: Vec<AgentEvent>,
    /// The agent's process, once the plugin said (0: not yet).
    pid: Arc<AtomicI32>,
}

impl Route {
    fn deliver(&mut self, event: AgentEvent) {
        if let AgentEvent::ProcessStarted { pid } = event {
            self.pid.store(pid, Ordering::Release);
        }
        if self.paused {
            self.held.push(event);
        } else if self.tx.unbounded_send(event).is_ok() {
            self.sent.fetch_add(1, Ordering::AcqRel);
        }
    }
}

/// One call to make on a plugin's `call` export.
struct Delivery {
    plugin: String,
    session: String,
    caller: t::Caller,
    method: &'static str,
    args: Vec<String>,
    /// What to call it in an error (`agent.command`'s command, say).
    what: String,
    /// Host-internal correlation for `agent.command` send failures.
    origin: Option<DeliveryOrigin>,
    /// For a start or a helper: the provider account it runs on, admitted
    /// again right before it's delivered ([`admit`]).
    account: Option<String>,
}

/// Start delivering commands, and keeping the providers' last model lists.
/// Call once, at startup.
pub fn init(cx: &mut App) {
    let (tx, mut rx) = unbounded::<Delivery>();
    if OUTBOX.set(tx).is_err() {
        return;
    }
    keep_known(crate::store::data_dir().join(KNOWN_FILE));
    cx.spawn(async move |cx| {
        while let Some(delivery) = rx.next().await {
            // The host's own pipeline to its providers (`plugins::provenance`).
            cx.update(|cx| crate::plugins::provenance::local(|| deliver(delivery, cx)));
            PENDING.fetch_sub(1, Ordering::AcqRel);
        }
    })
    .detach();
}

/// Read the last model lists from `path`, then write [`KNOWN`] back there
/// whenever it changes, on a thread of its own: the file is read and written
/// off the main thread.
fn keep_known(path: std::path::PathBuf) {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    if KNOWN_WRITER.set(tx).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new().name("provider-models".into()).spawn(move || {
        let saved: BTreeMap<String, Known> =
            crate::store::load_json(&path, crate::store::SetAside::Copy).unwrap_or_default();
        {
            // What providers said since launch is newer than the file.
            let mut known = lock(&KNOWN);
            for (id, list) in saved {
                known.entry(id).or_insert(list);
            }
        }
        while rx.recv().is_ok() {
            // One write for a burst of changes, of what's known now (the
            // saved lists merged in above included).
            while rx.try_recv().is_ok() {}
            let latest = lock(&KNOWN).clone();
            let written = serde_json::to_vec(&latest)
                .map_err(anyhow::Error::from)
                .and_then(|json| crate::store::write_atomic(&path, &json));
            if let Err(err) = written {
                log!("[agent] couldn't keep the providers' model lists: {err:#}");
            }
        }
    });
    if let Err(err) = spawned {
        log!("[agent] couldn't start keeping the providers' model lists: {err}");
    }
}

fn deliver(delivery: Delivery, cx: &mut App) {
    let Delivery { plugin, session, caller, method, mut args, what, origin, account } = delivery;
    let refused = match &account {
        Some(account) => admit(&plugin, account, method, &mut args, cx).err(),
        None => lock(&REFUSED).iter().find(|(s, _)| *s == session).map(|(_, why)| why.clone()),
    };
    if let Some(why) = &refused {
        if method == "agent.start" {
            // Nothing reached the provider: the session's first message,
            // delivered next, goes back to the queue unread with this.
            plugin_log!(plugin, "[agent] {plugin}: not starting session {session}: {why}");
            let mut refused = lock(&REFUSED);
            if refused.len() >= MAX_REFUSED {
                refused.pop_front();
            }
            refused.push_back((session, why.clone()));
            return;
        }
        if method == "agent.stop" {
            lock(&REFUSED).retain(|(s, _)| *s != session);
            return;
        }
        if origin.is_none() && method != "agent.utility" {
            // A command for a session that never started: nothing to say.
            return;
        }
    }
    let result = match refused {
        Some(why) => Err(why),
        None => registry::call(&plugin, cx, |p, s| p.call_call(s, method, &args, &caller))
            .and_then(|r| r),
    };
    let Err(error) = result else { return };
    plugin_log!(plugin, "[agent] {plugin} failed {what} for session {session}: {error}");
    if method == "agent.stop" {
        return;
    }
    let mut routes = lock(&ROUTES);
    let Some(route) = routes.get_mut(&session) else {
        return;
    };
    let event = match origin {
        Some(origin) => AgentEvent::DeliveryFailed { command: what, error, origin },
        None => AgentEvent::CommandFailed { command: what, error },
    };
    route.deliver(event);
    if method == "agent.start" {
        // No agent, so nothing will end it: say it ended.
        route.deliver(AgentEvent::Exited { code: None });
    }
}

/// `agent.utility`'s arguments: `[session, model, instructions, input,
/// source]`, and the account (an id) as the 6th only for one (a provider
/// with accounts): others take five. The revision is added when it's
/// delivered ([`admit`]).
pub fn utility_args(
    session: &str,
    model: &str,
    instructions: &str,
    input: String,
    source: Option<&str>,
    account: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        session.to_owned(),
        model.to_owned(),
        instructions.to_owned(),
        input,
        source.unwrap_or_default().to_owned(),
    ];
    args.extend(account.map(str::to_owned));
    args
}

/// Sessions whose start wasn't delivered ([`admit`]), with why: what's
/// sent to them after fails with that, unread. The newest few.
static REFUSED: Mutex<std::collections::VecDeque<(String, String)>> =
    Mutex::new(std::collections::VecDeque::new());
const MAX_REFUSED: usize = 64;

/// Admit a start or a helper on `account` of `plugin` right before it's
/// delivered (docs/design/provider-accounts.md §7 "Live provider
/// required"): the instance serving it now must be the one whose list the
/// host acked, and the account in it. What was admitted when the thread
/// queued it may not hold any more (a reload, a rebuild from older source,
/// a removal). The request carries the revision admitted now.
fn admit(
    plugin: &str,
    account: &str,
    method: &str,
    args: &mut Vec<String>,
    cx: &App,
) -> Result<(), String> {
    use super::accounts::Admission;
    let revision = match super::accounts::admission(plugin, account, cx) {
        Admission::Ready(revision) => revision,
        Admission::Pending => {
            return Err(format!(
                "{} is still starting up, so nothing was sent",
                name(Some(plugin))
            ));
        }
        Admission::Hold(why) => return Err(why),
    };
    match method {
        "agent.start" => {
            let request = args.get_mut(1).ok_or("no start request")?;
            let mut json: serde_json::Value =
                serde_json::from_str(request).map_err(|err| format!("bad start request: {err}"))?;
            let fields = json.as_object_mut().ok_or("bad start request")?;
            fields.insert("account".into(), account.into());
            match revision {
                Some(revision) => fields.insert("revision".into(), revision.into()),
                None => fields.remove("revision"),
            };
            *request = json.to_string();
        }
        "agent.utility" => {
            // [session, model, instructions, input, source, account, revision]
            args.truncate(6);
            args.extend(revision.map(|r| r.to_string()));
        }
        _ => {}
    }
    Ok(())
}

fn queue(delivery: Delivery) -> anyhow::Result<()> {
    #[cfg(test)]
    if SWALLOW_FOR_TEST.get() {
        drop(delivery);
        return Ok(());
    }
    let outbox = OUTBOX.get().ok_or_else(|| anyhow::anyhow!("provider plugins aren't running"))?;
    PENDING.fetch_add(1, Ordering::AcqRel);
    outbox.unbounded_send(delivery).map_err(|err| {
        PENDING.fetch_sub(1, Ordering::AcqRel);
        anyhow::anyhow!("provider plugins have stopped: {err}")
    })
}

/// Whether commands are still on their way to plugins. A restart in place
/// waits for them: the queue lives only in memory, so the new build would
/// never deliver them.
pub fn commands_pending() -> bool {
    PENDING.load(Ordering::Acquire) > 0
}

// ---- Host functions ---------------------------------------------------------------

/// What [`provide`] found.
#[derive(Debug, Default)]
pub struct Provided {
    /// The description changed, and whether its readiness did (`None`:
    /// nothing changed).
    pub changed: Option<bool>,
    /// The ack the host owes for its accounts ([`super::accounts`]).
    pub ack: Option<super::accounts::Ack>,
}

/// `agent-provide`: what `plugin` offers.
/// Identical publications have no UI effect. A change of readiness also
/// invalidates any project probes that the old provider state was serving.
/// Its accounts go to [`super::accounts`], never into what's kept here:
/// nothing else reads them.
/// `serial` is the instance's that said it (`None` in tests).
pub fn provide(plugin: &str, serial: Option<u64>, info: &str) -> Result<Provided, String> {
    let mut info: ProviderInfo =
        serde_json::from_str(info).map_err(|err| format!("Not a provider description: {err}"))?;
    let ack = super::accounts::publish(plugin, serial, info.accounts.take());
    let mut providers = lock(&PROVIDERS);
    let previous = providers.get(plugin);
    if previous == Some(&info) {
        return Ok(Provided { changed: None, ack });
    }
    let readiness_changed =
        previous.is_some_and(|p| p.available && !p.off) != (info.available && !info.off);
    let full_list = info.available && !info.off && !info.loading && !info.models.is_empty();
    let known = full_list.then(|| Known {
        name: info.name.clone(),
        models: info.models.clone(),
        model_prefixes: info.model_prefixes.clone(),
    });
    providers.insert(plugin.to_owned(), info);
    drop(providers);
    if let Some(known) = known {
        remember_known(plugin, known);
    }
    Ok(Provided { changed: Some(readiness_changed), ack })
}

/// Whether `plugin` has said what it offers since the app started.
pub fn has_provided(plugin: &str) -> bool {
    lock(&PROVIDERS).contains_key(plugin)
}

/// Keep `plugin`'s full list as its last known one, on disk too when it
/// changed (see [`KNOWN`]).
fn remember_known(plugin: &str, list: Known) {
    let mut known = lock(&KNOWN);
    if known.get(plugin) == Some(&list) {
        return;
    }
    known.insert(plugin.to_owned(), list);
    drop(known);
    if let Some(writer) = KNOWN_WRITER.get() {
        // The writer only stops with the app.
        writer.send(()).ok();
    }
}

/// `model` (with `effort`) checked for a new thread, qualified with its
/// provider, or why it's refused (see [`super::model_check`]). Never waits:
/// a provider still refreshing is checked against its last known list.
pub fn check_new_model(model: &str, effort: Option<&str>, cx: &App) -> Result<String, String> {
    super::model_check::check(model, effort, &model_providers(cx))
}

/// How far a provider is in saying what it offers, from what it said,
/// whether its plugin runs (one that doesn't is disabled, uninstalled or
/// crashed: reloads swap instances in place), and whether a list of its is
/// known (its own, or the last one it gave), for [`model_providers`]. Still
/// loading wins over available: the list it has may be about to change.
fn model_state(info: &ProviderInfo, loaded: bool, has_list: bool) -> super::model_check::State {
    use super::model_check::State;
    if info.off {
        State::Off
    } else if !loaded {
        State::Unavailable("its plugin isn't running.".into())
    } else if info.loading {
        // Refreshing: its last list stands.
        if has_list { State::Stale } else { State::Unknown }
    } else if info.available {
        State::Ready
    } else {
        State::Unavailable(info.note.clone())
    }
}

/// `provider`'s accounts for `hal models`, from its live handshake.
fn account_lines(provider: &str) -> Vec<super::model_check::AccountLine> {
    super::accounts::listing(provider)
        .unwrap_or_default()
        .into_iter()
        .map(|(id, name, default)| super::model_check::AccountLine { id, name, default })
        .collect()
}

/// Every provider and what it offers now, for checking a new thread's
/// model (see [`super::model_check`]). A provider that's loading or
/// refreshing is checked against its last known list ([`KNOWN`]); one that
/// has none is unknown. In memory only: cheap enough for the main thread.
pub fn model_providers(cx: &App) -> Vec<super::model_check::Provider> {
    use super::model_check::{Provider, State};
    let known = lock(&KNOWN).clone();
    let mut out: Vec<Provider> = lock(&PROVIDERS)
        .iter()
        .map(|(id, info)| {
            let last = known.get(id);
            let (models, prefixes) = match last {
                Some(last) if info.models.is_empty() => {
                    (last.models.clone(), last.model_prefixes.clone())
                }
                _ => (info.models.clone(), info.model_prefixes.clone()),
            };
            Provider {
                id: id.clone(),
                name: info.name.clone(),
                state: model_state(info, loaded(id, cx), !models.is_empty()),
                models,
                prefixes,
                accounts: account_lines(id),
            }
        })
        .collect();
    // Running but silent so far; or, until the first load is done, any
    // provider known from before.
    let mut silent = registry::provider_plugins(cx);
    if !registry::plugins_ready(cx) {
        silent.extend(known.iter().map(|(id, k)| (id.clone(), k.name.clone())));
    }
    for (id, name) in silent {
        if out.iter().any(|p| p.id == id) {
            continue;
        }
        out.push(match known.get(&id) {
            Some(last) => Provider {
                accounts: account_lines(&id),
                id,
                name: last.name.clone(),
                state: State::Stale,
                models: last.models.clone(),
                prefixes: last.model_prefixes.clone(),
            },
            None => Provider {
                id,
                name,
                state: State::Unknown,
                models: Vec::new(),
                prefixes: Vec::new(),
                accounts: Vec::new(),
            },
        });
    }
    // Plugins not loaded yet can't be named: until the first load is done,
    // stand in for them.
    if !registry::plugins_ready(cx) {
        out.push(Provider {
            id: String::new(),
            name: "the app's plugins".into(),
            state: State::Unknown,
            models: Vec::new(),
            prefixes: Vec::new(),
            accounts: Vec::new(),
        });
    }
    out
}

/// `agent-emit`: events from `plugin` for `session`, a JSON array. Events the
/// host doesn't know (a newer SDK's) are skipped.
pub fn emit(plugin: &str, session: &str, events: &str) -> Result<(), String> {
    let values: Vec<Value> = serde_json::from_str(events)
        .map_err(|err| format!("Events must be a JSON array: {err}"))?;
    let events = values.into_iter().filter_map(|value| match serde_json::from_value(value) {
        Ok(AgentEvent::DeliveryFailed { .. }) => None,
        Ok(event) => Some(event),
        Err(err) => {
            plugin_log!(plugin, "[agent] {plugin} sent an event the app doesn't know: {err}");
            None
        }
    });
    let mut routes = lock(&ROUTES);
    match routes.get_mut(session) {
        Some(route) if route.plugin == plugin => {
            for event in events {
                route.deliver(event);
            }
            Ok(())
        }
        Some(_) => Err(format!("The session “{session}” isn't yours.")),
        None => {
            drop(routes);
            if lock(&ENDED).contains(session) {
                return Err(format!("The session “{session}” has ended."));
            }
            // Utility calls aren't adopted after a restart. An old completion
            // must not leave an orphan waiting for a conversation to claim it.
            if session.starts_with("utility-") {
                return Ok(());
            }
            // Not adopted yet (the app just restarted in place).
            let mut orphans = lock(&ORPHANS);
            let (owner, held) = orphans
                .entry(session.to_owned())
                .or_insert_with(|| (plugin.to_owned(), Vec::new()));
            if owner != plugin {
                return Err(format!("The session “{session}” isn't yours."));
            }
            held.extend(events);
            let over = held.len().saturating_sub(MAX_ORPHANED);
            held.drain(..over);
            Ok(())
        }
    }
}

/// `plugin` has said what it provides and is loaded and working.
pub fn ready(plugin: &str, cx: &App) -> bool {
    lock(&PROVIDERS).contains_key(plugin) && loaded(plugin, cx)
}

/// Admission status of a provider (or the thread's default provider) before
/// starting a session or dispatching a send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Readiness {
    /// Provider is loaded, enabled, and ready.
    Ready,
    /// Plugins are still starting up, the provider is building, or its
    /// initial `detect()` probe is still `loading: true`.
    Pending,
    /// Provider is definitively unavailable (disabled, missing CLI, failed
    /// load, or no provider is enabled).
    Unavailable(String),
}

fn any_provider_loading(cx: &App) -> bool {
    lock(&PROVIDERS).iter().any(|(id, info)| !info.off && info.loading && loaded(id, cx))
        || registry::any_provider_building(cx)
}

/// Readiness of one specific provider plugin `id`.
pub fn single_provider_readiness(id: &str, cx: &App) -> Readiness {
    let is_loaded = loaded(id, cx);
    let info = lock(&PROVIDERS).get(id).cloned();
    if is_loaded && let Some(info) = info {
        if info.off {
            return Readiness::Unavailable(format!(
                "The {} provider is unavailable or disabled.",
                info.name
            ));
        }
        if info.available {
            return Readiness::Ready;
        }
        if info.loading {
            return Readiness::Pending;
        }
        return Readiness::Unavailable(format!(
            "The {} provider is unavailable or disabled.",
            info.name
        ));
    }
    if registry::plugins_starting(cx) || registry::provider_building(id, cx) {
        return Readiness::Pending;
    }
    Readiness::Unavailable(format!("The {} provider is unavailable or disabled.", name(Some(id))))
}

/// Shared provider admission query for both explicit-provider and default-provider
/// threads. When no explicit provider is pinned yet, waits for a configured
/// project/global preferred provider while it is still loading or probing instead
/// of silently falling back to a different provider.
pub fn readiness(provider: Option<&str>, cwd: &std::path::Path, cx: &App) -> Readiness {
    readiness_with(provider, cwd, configured_model().as_deref(), cx)
}

/// The model a thread in `cwd` with neither a provider nor a model of its own
/// binds to: [`default_model_for`]'s, but only once [`readiness`] has
/// decided. While a preferred provider is still starting, admission waits for
/// it, and the ready fallback that `default_model_for` would name isn't
/// where the thread's first message will go: `None` until then (#440).
/// With the account from the same source (see [`default_binding_for`]).
pub fn binding_for(cwd: &std::path::Path, cx: &App) -> Option<(String, Option<String>)> {
    (readiness(None, cwd, cx) == Readiness::Ready).then(|| default_binding_for(cwd, cx)).flatten()
}

/// The preference [`readiness`] is waiting for in `cwd`, for a thread with
/// no provider of its own: a project's or the global "new threads use"
/// provider that's still starting, and its model if it names one. `None`
/// when admission isn't waiting on a preference (#440).
/// With the account saved next to it (`None`: a saved omission, `main`).
pub fn awaited_binding(
    cwd: &std::path::Path,
    cx: &App,
) -> Option<(String, Option<String>, Option<String>)> {
    let mut preferences = Vec::with_capacity(2);
    if crate::settings::has_project_settings() {
        let root = crate::app_state::project_root_in_memory(cwd, cx);
        let project = crate::settings::project_settings(&root);
        let model = project.model.map(qualify_model);
        if let Some(provider) = model.as_deref().and_then(provider_of).or(project.provider) {
            preferences.push((provider, model, project.account));
        }
    }
    if let Some(model) = configured_model()
        && let Some(provider) = provider_of(&model)
    {
        let account = crate::settings::get(|s| s.new_thread_account.clone());
        preferences.push((provider, Some(model), account));
    }
    // As `readiness_with`: the first preference that isn't unavailable.
    for (provider, model, account) in preferences {
        match single_provider_readiness(&provider, cx) {
            Readiness::Pending => {
                let account = account.filter(|_| super::accounts::keeps_accounts(&provider));
                return Some((provider, model, account));
            }
            Readiness::Ready => return None,
            Readiness::Unavailable(_) => {}
        }
    }
    None
}

/// The global "new threads use" model, qualified.
fn configured_model() -> Option<String> {
    #[cfg(test)]
    if let Some(model) = CONFIGURED_FOR_TEST.with_borrow(Clone::clone) {
        return Some(model);
    }
    crate::settings::get(|s| s.new_thread_model.clone()).map(qualify_model)
}

#[cfg(test)]
thread_local! {
    /// A "new threads use" model for this test thread, in place of the
    /// settings file's ([`configured_model`]).
    static CONFIGURED_FOR_TEST: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// Make `model` the "new threads use" model on this test thread (`None`
/// puts the settings' back).
#[cfg(test)]
pub fn configure_for_test(model: Option<&str>) {
    CONFIGURED_FOR_TEST.set(model.map(str::to_owned));
}

fn readiness_with(
    provider: Option<&str>,
    cwd: &std::path::Path,
    configured_model: Option<&str>,
    cx: &App,
) -> Readiness {
    if let Some(id) = provider {
        return single_provider_readiness(id, cx);
    }
    if crate::settings::has_project_settings() {
        let root = crate::app_state::project_root_in_memory(cwd, cx);
        let project = crate::settings::project_settings(&root);
        let proj_model = project.model.map(qualify_model);
        let proj_provider = proj_model.as_deref().and_then(provider_of).or(project.provider);
        if let Some(pref) = proj_provider {
            match single_provider_readiness(&pref, cx) {
                Readiness::Ready => return Readiness::Ready,
                Readiness::Pending => return Readiness::Pending,
                Readiness::Unavailable(_) => {}
            }
        }
    }
    if let Some(pref) = configured_model.and_then(provider_of) {
        match single_provider_readiness(&pref, cx) {
            Readiness::Ready => return Readiness::Ready,
            Readiness::Pending => return Readiness::Pending,
            Readiness::Unavailable(_) => {}
        }
    }
    if registry::plugins_starting(cx) {
        return Readiness::Pending;
    }
    if first_model_on(cx).is_some() {
        return Readiness::Ready;
    }
    if any_provider_loading(cx) {
        return Readiness::Pending;
    }
    Readiness::Unavailable("Enable an available agent provider before sending a message.".into())
}

pub(crate) fn loaded(plugin: &str, cx: &App) -> bool {
    #[cfg(test)]
    if LOADED_FOR_TEST.with(|ids| ids.borrow().contains(plugin)) {
        return true;
    }
    registry::instance(plugin, cx)
        .is_some_and(|i| i.try_borrow().map_or(true, |i| i.poisoned().is_none()))
}

/// Why provider `plugin`'s sessions can't resume in another folder, if it
/// said they can't ([`ProviderInfo::cant_move`]), or if it hasn't said what
/// it offers since the app started (not loaded yet, turned off as a plugin,
/// or failed to load): until it does, nothing says they can.
pub fn cant_move(plugin: &str) -> Option<String> {
    match lock(&PROVIDERS).get(plugin) {
        Some(info) => info.cant_move.clone(),
        None => Some(format!(
            "Its provider ({plugin}) isn't loaded, so there's no telling whether its \
             conversation can resume in another folder. Move it once the provider is running."
        )),
    }
}

/// Forget what provider `plugin` said, as tests that [`provide`] one do
/// when they end.
#[cfg(test)]
pub fn forget(plugin: &str) {
    lock(&PROVIDERS).remove(plugin);
}

/// The provider plugins that told the host about
/// themselves and are loaded now:
/// (plugin id, what it said).
pub fn providers(cx: &App) -> Vec<(String, ProviderInfo)> {
    lock(&PROVIDERS)
        .iter()
        .filter(|(id, _)| registry::instance(id, cx).is_some())
        .map(|(id, info)| (id.clone(), info.clone()))
        .collect()
}

/// Every model the providers list now, by qualified value
/// (`<provider>:<value>`), in catalog order.
pub fn catalog() -> Vec<(String, ModelInfo)> {
    lock(&PROVIDERS)
        .iter()
        .flat_map(|(id, info)| {
            info.models.iter().map(move |m| (format!("{id}:{}", m.value), m.clone()))
        })
        .collect()
}

/// The provider plugin whose model `value` is (`hal.codex:gpt-5.5` is
/// `hal.codex`'s), if it's one's. Legacy Bedrock
/// model ids have colons too.
pub fn provider_of(value: &str) -> Option<String> {
    let (id, _) = value.split_once(':')?;
    // Persisted qualified ids stay bound to their provider while it is
    // uninstalled. Older Claude/Bedrock ids include colons in ARNs and
    // model revision suffixes.
    let bedrock = id == "arn" || id.starts_with("anthropic.") || id.contains(".anthropic.");
    (!id.is_empty() && !bedrock).then(|| id.to_owned())
}

/// Convert a saved, unqualified Claude model at the compatibility boundary.
pub fn qualify_model(value: String) -> String {
    if provider_of(&value).is_some() { value } else { format!("{}:{value}", super::CLAUDE) }
}

/// Resolve an offered model against one provider, without cloning its catalog.
pub(super) fn utility_model(
    id: &str,
    model: Option<&str>,
    cx: &App,
) -> Option<super::utility::Model> {
    if !ready(id, cx) {
        return None;
    }
    let providers = lock(&PROVIDERS);
    let info = providers.get(id)?;
    let model = model.or(info.fast_model.as_deref())?;
    if info.off || !info.available || !info.models.iter().any(|m| m.value == model) {
        return None;
    }
    Some(super::utility::Model {
        provider: id.into(),
        model: model.into(),
        utility: info.utility,
        account: None,
    })
}

/// The first ready provider when a new thread has no usable preference.
pub fn first_model_on(cx: &App) -> Option<String> {
    lock(&PROVIDERS).iter().find(|(id, info)| !info.off && info.available && loaded(id, cx)).map(
        |(id, info)| {
            let model = info.models.first().map_or("default", |m| m.value.as_str());
            format!("{id}:{model}")
        },
    )
}

/// The provider's default (first) model, qualified, when it is enabled and ready.
pub fn first_model_for(id: &str, cx: &App) -> Option<String> {
    if !loaded(id, cx) {
        return None;
    }
    lock(&PROVIDERS).get(id).filter(|info| !info.off && info.available).map(|info| {
        let model = info.models.first().map_or("default", |m| m.value.as_str());
        format!("{id}:{model}")
    })
}

/// Whether provider `id` takes skills from other CLIs' folders
/// ([`ProviderInfo::imports_skills`](super::protocol::ProviderInfo)).
pub fn imports_skills(id: &str) -> bool {
    lock(&PROVIDERS).get(id).is_some_and(|p| p.imports_skills)
}

pub fn available(id: &str, cx: &App) -> bool {
    ready(id, cx) && lock(&PROVIDERS).get(id).is_some_and(|p| !p.off && p.available)
}

/// Resolve a thread created while provider plugins were still loading.
pub fn default_model(cx: &App) -> Option<String> {
    configured_model()
        .filter(|value| provider_of(value).is_some_and(|id| available(&id, cx)))
        .or_else(|| first_model_on(cx))
}

/// Resolve a thread created in `cwd` before provider plugins loaded, checking
/// its project's defaults first and falling back to [`default_model`].
/// Uses only in-memory project roots so `host::thread` never touches disk.
pub fn default_model_for(cwd: &std::path::Path, cx: &App) -> Option<String> {
    default_binding_for(cwd, cx).map(|(model, _)| model)
}

/// [`default_model_for`], with the account from the same source (§2): a
/// saved default's saved account, else `main`; `None` for the fallback,
/// whose provider's current default it binds to.
pub fn default_binding_for(cwd: &std::path::Path, cx: &App) -> Option<(String, Option<String>)> {
    use super::accounts::{MAIN, keeps_accounts};
    let saved = |model: &str, account: Option<String>| {
        provider_of(model)
            .is_some_and(|p| keeps_accounts(&p))
            .then(|| account.unwrap_or_else(|| MAIN.to_owned()))
    };
    if crate::settings::has_project_settings() {
        let root = crate::app_state::project_root_in_memory(cwd, cx);
        let project = crate::settings::project_settings(&root);
        let proj_model = project.model.map(qualify_model);
        let proj_provider = proj_model.as_deref().and_then(provider_of).or(project.provider);
        if let Some(provider) = proj_provider
            && available(&provider, cx)
        {
            return proj_model.or_else(|| first_model_for(&provider, cx)).map(|model| {
                let account = saved(&model, project.account);
                (model, account)
            });
        }
    }
    if let Some(model) =
        configured_model().filter(|value| provider_of(value).is_some_and(|id| available(&id, cx)))
    {
        let account = saved(&model, crate::settings::get(|s| s.new_thread_account.clone()));
        return Some((model, account));
    }
    first_model_on(cx).map(|model| (model, None))
}

/// The ready provider's fast model, qualified for use in the picker.
pub fn fast_model(id: &str, cx: &App) -> Option<String> {
    utility_model(id, None, cx).map(|m| format!("{id}:{}", m.model))
}

/// A provider plugin's model, by its qualified value.
pub fn model(value: &str) -> Option<ModelInfo> {
    let (id, bare) = value.split_once(':')?;
    lock(&PROVIDERS).get(id)?.models.iter().find(|m| m.value == bare).cloned()
}

/// What to call the selected provider in messages.
pub fn name(provider: Option<&str>) -> String {
    let Some(id) = provider else { return "Agent".into() };
    lock(&PROVIDERS).get(id).map_or_else(|| id.to_owned(), |info| info.name.clone())
}

// ---- Sessions ---------------------------------------------------------------------

/// A thread's agent, run by a provider plugin.
pub struct PluginSession {
    plugin: String,
    id: String,
    caller: t::Caller,
    sent: Arc<AtomicU64>,
    handled: Arc<AtomicU64>,
    pid: Arc<AtomicI32>,
    /// Its agent echoes user messages ([`ProviderInfo::echoes`]).
    echoes: bool,
}

/// A plugin session handed to the next build (see `crate::handoff`).
#[derive(Debug, Serialize, Deserialize)]
pub struct PluginHandoff {
    pub plugin: String,
    pub id: String,
    pub thread: String,
    pub cwd: String,
    /// Events that arrived while paused, not yet handled.
    pub held: Vec<AgentEvent>,
    /// The agent's process id (0: not known).
    #[serde(default)]
    pub pid: i32,
    #[serde(default)]
    pub echoes: bool,
}

impl PluginSession {
    /// Ask `plugin` for an agent.
    pub fn start(
        plugin: &str,
        request: &StartRequest,
    ) -> anyhow::Result<(Self, UnboundedReceiver<AgentEvent>)> {
        let id = uuid::Uuid::new_v4().to_string();
        let caller = t::Caller {
            plugin: None,
            thread: Some(request.hal.thread.clone()),
            cwd: request.cwd.clone(),
        };
        let echoes = lock(&PROVIDERS).get(plugin).is_some_and(|p| p.echoes);
        let (session, events) = Self::open(plugin, id, caller, Vec::new(), 0, echoes);
        // Every start on a provider with accounts is admitted at delivery,
        // `main` included.
        let account = request.account.clone().or_else(|| {
            super::accounts::keeps_accounts(plugin).then(|| super::accounts::MAIN.to_owned())
        });
        session.deliver(
            "agent.start",
            vec![session.id.clone(), serde_json::to_string(request)?],
            "agent.start".into(),
            None,
            account,
        )?;
        Ok((session, events))
    }

    /// Request a single utility response without opening a conversation session.
    pub fn utility(
        plugin: &str,
        model: &str,
        instructions: &str,
        input: String,
        source: Option<String>,
        account: Option<String>,
    ) -> anyhow::Result<(Self, UnboundedReceiver<AgentEvent>)> {
        let caller = t::Caller {
            plugin: None,
            thread: None,
            cwd: std::env::temp_dir().to_string_lossy().into_owned(),
        };
        let id = format!("utility-{}", uuid::Uuid::new_v4());
        let (session, rx) = Self::open(plugin, id.clone(), caller.clone(), Vec::new(), 0, false);
        let args =
            utility_args(&id, model, instructions, input, source.as_deref(), account.as_deref());
        queue(Delivery {
            plugin: plugin.into(),
            session: id.clone(),
            caller,
            method: "agent.utility",
            account: args.get(5).cloned(),
            args,
            what: "utility completion".into(),
            origin: None,
        })?;
        Ok((session, rx))
    }

    /// Take over a session an earlier build of the app handed over.
    pub fn adopt(handoff: PluginHandoff) -> (Self, UnboundedReceiver<AgentEvent>) {
        let caller = t::Caller { plugin: None, thread: Some(handoff.thread), cwd: handoff.cwd };
        Self::open(&handoff.plugin, handoff.id, caller, handoff.held, handoff.pid, handoff.echoes)
    }

    /// Route the session's events to a new channel, those already in first.
    fn open(
        plugin: &str,
        id: String,
        caller: t::Caller,
        held: Vec<AgentEvent>,
        pid: i32,
        echoes: bool,
    ) -> (Self, UnboundedReceiver<AgentEvent>) {
        let (tx, rx) = unbounded();
        let sent = Arc::new(AtomicU64::new(0));
        let pid = Arc::new(AtomicI32::new(pid));
        let mut route = Route {
            plugin: plugin.to_owned(),
            tx,
            sent: sent.clone(),
            paused: false,
            held: Vec::new(),
            pid: pid.clone(),
        };
        let orphaned = lock(&ORPHANS)
            .remove(&id)
            .filter(|(owner, _)| owner == plugin)
            .map(|(_, events)| events);
        for event in held.into_iter().chain(orphaned.into_iter().flatten()) {
            route.deliver(event);
        }
        lock(&ROUTES).insert(id.clone(), route);
        let session = Self {
            plugin: plugin.to_owned(),
            id,
            caller,
            sent,
            handled: Arc::new(AtomicU64::new(0)),
            pid,
            echoes,
        };
        (session, rx)
    }

    fn queue(
        &self,
        method: &'static str,
        arg: String,
        what: String,
        origin: Option<DeliveryOrigin>,
    ) -> anyhow::Result<()> {
        let mut args = vec![self.id.clone()];
        if !arg.is_empty() {
            args.push(arg);
        }
        self.deliver(method, args, what, origin, None)
    }

    /// Queue `method` with `args` for this session, admitted on `account`
    /// when it's delivered.
    fn deliver(
        &self,
        method: &'static str,
        args: Vec<String>,
        what: String,
        origin: Option<DeliveryOrigin>,
        account: Option<String>,
    ) -> anyhow::Result<()> {
        queue(Delivery {
            plugin: self.plugin.clone(),
            session: self.id.clone(),
            caller: self.caller.clone(),
            method,
            args,
            what,
            origin,
            account,
        })
    }

    pub fn send(&self, command: &AgentCommand) -> anyhow::Result<()> {
        self.send_correlated(command, None)
    }

    pub fn send_correlated(
        &self,
        command: &AgentCommand,
        origin: Option<DeliveryOrigin>,
    ) -> anyhow::Result<()> {
        let json = match command {
            AgentCommand::SetModel { model } => serde_json::to_value(AgentCommand::SetModel {
                model: super::session::bare_model(&self.plugin, model).to_owned(),
            })?,
            command => serde_json::to_value(command)?,
        };
        let what = json.get("type").and_then(Value::as_str).unwrap_or("command").to_owned();
        self.queue("agent.command", json.to_string(), what, origin)
    }

    /// The agent's process id, once the plugin has said.
    pub fn pid(&self) -> Option<i32> {
        Some(self.pid.load(Ordering::Acquire)).filter(|&pid| pid > 0)
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn provider(&self) -> &str {
        &self.plugin
    }

    pub fn echoes(&self) -> bool {
        self.echoes
    }

    pub fn handled_counter(&self) -> Arc<AtomicU64> {
        self.handled.clone()
    }

    pub fn pause(&self) {
        if let Some(route) = lock(&ROUTES).get_mut(&self.id) {
            route.paused = true;
        }
    }

    pub fn resume(&self) {
        if let Some(route) = lock(&ROUTES).get_mut(&self.id) {
            route.paused = false;
            for event in std::mem::take(&mut route.held) {
                route.deliver(event);
            }
        }
    }

    /// Every event sent to the thread has been handled (new ones wait while
    /// paused).
    pub fn is_quiet(&self) -> bool {
        self.sent.load(Ordering::Acquire) == self.handled.load(Ordering::Acquire)
    }

    pub fn handoff(&self) -> PluginHandoff {
        // Copied, not taken: if the restart fails, `resume` still has them.
        let held = lock(&ROUTES).get(&self.id).map(|r| r.held.clone()).unwrap_or_default();
        PluginHandoff {
            plugin: self.plugin.clone(),
            id: self.id.clone(),
            thread: self.caller.thread.clone().unwrap_or_default(),
            cwd: self.caller.cwd.clone(),
            held,
            pid: self.pid.load(Ordering::Acquire),
            echoes: self.echoes,
        }
    }
}

impl Drop for PluginSession {
    /// The thread is done with it: the plugin can end the agent.
    fn drop(&mut self) {
        lock(&ROUTES).remove(&self.id);
        if !self.id.starts_with("utility-") {
            lock(&ENDED).insert(self.id.clone());
        }
        if let Err(err) = self.queue("agent.stop", String::new(), "agent.stop".into(), None) {
            log!("[agent] couldn't stop session {}: {err:#}", self.id);
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Provider ids tests count as loaded, without a plugin instance.
    static LOADED_FOR_TEST: std::cell::RefCell<std::collections::HashSet<String>> =
        std::cell::RefCell::default();
}

/// Have provider `plugin` count as loaded in this test thread (with
/// [`provide`] for what it offers).
#[cfg(test)]
pub fn load_for_test(plugin: &str) {
    LOADED_FOR_TEST.with(|ids| ids.borrow_mut().insert(plugin.to_owned()));
}

#[cfg(test)]
thread_local! {
    /// Deliveries tests take as made, without a provider to make them to.
    static SWALLOW_FOR_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Have commands for providers count as delivered on this test thread,
/// though nothing receives them (`false`: as the app does).
#[cfg(test)]
pub fn swallow_deliveries_for_test(on: bool) {
    SWALLOW_FOR_TEST.set(on);
}

/// Remove `plugin` from the test-loaded set.
#[cfg(test)]
pub fn unload_for_test(plugin: &str) {
    LOADED_FOR_TEST.with(|ids| ids.borrow_mut().remove(plugin));
}

#[cfg(test)]
mod tests {
    /// §7: a start is admitted again right before it's delivered, against
    /// the instance serving the provider then. What's admitted carries the
    /// revision admitted now; a helper on a removed account is refused;
    /// and when another instance serves the provider than the one whose
    /// list was acked (a rebuild that hasn't said anything yet), nothing
    /// reaches it, and the session's first message comes back unread, with
    /// why, to wait in the queue.
    #[test]
    fn starts_and_helpers_are_admitted_when_delivered() {
        use super::super::accounts;
        let p = "test.accounts.delivery";
        accounts::forget_for_test(p);
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let mut shake =
                accounts::handshake_for_test(3, "main", &[("main", "Main"), ("work", "Work")]);
            accounts::publish_acked_for_test(p, shake.clone());
            let mut args = vec![
                "s".to_owned(),
                serde_json::json!({ "account": "work", "revision": 1 }).to_string(),
            ];
            admit(p, "work", "agent.start", &mut args, cx).unwrap();
            let sent: Value = serde_json::from_str(&args[1]).unwrap();
            assert_eq!(
                (sent["account"].as_str(), sent["revision"].as_u64()),
                (Some("work"), Some(3))
            );
            let mut helper = utility_args("utility-1", "m", "i", "x".into(), None, Some("work"));
            admit(p, "work", "agent.utility", &mut helper, cx).unwrap();
            assert_eq!(helper.get(6).map(String::as_str), Some("3"));
            // Work removed since: a helper for it is refused, not run elsewhere.
            shake.revision = 4;
            shake.list.retain(|a| a.id != "work");
            shake.removed.push(accounts::Removed { id: "work".into(), name: "Work".into() });
            accounts::publish_acked_for_test(p, shake.clone());
            let err = admit(p, "work", "agent.utility", &mut helper, cx).unwrap_err();
            assert!(err.contains("removed"), "{err}");
            // Acked for instance 7, and another one serves it now.
            accounts::publish_acked_by_for_test(p, Some(7), shake);
            let caller = t::Caller { plugin: None, thread: Some("t".into()), cwd: "/".into() };
            let (session, mut events) =
                PluginSession::open(p, "s-refused".into(), caller.clone(), Vec::new(), 0, false);
            let delivery = |method, args: Vec<String>, origin, account: Option<&str>| Delivery {
                plugin: p.into(),
                session: "s-refused".into(),
                caller: caller.clone(),
                method,
                args,
                what: method.into(),
                origin,
                account: account.map(str::to_owned),
            };
            deliver(
                delivery("agent.start", vec!["s-refused".into(), "{}".into()], None, Some("main")),
                cx,
            );
            let origin = DeliveryOrigin::TurnStart { turn_id: "turn".into(), written_count: 1 };
            deliver(
                delivery(
                    "agent.command",
                    vec!["s-refused".into(), "{}".into()],
                    Some(origin),
                    None,
                ),
                cx,
            );
            match events.try_recv() {
                Ok(AgentEvent::DeliveryFailed {
                    error,
                    origin: DeliveryOrigin::TurnStart { .. },
                    ..
                }) => assert!(error.contains("still starting up"), "{error}"),
                other => panic!("{other:?}"),
            }
            assert!(events.try_recv().is_err(), "nothing else: no exit, no start");
            drop(session);
        });
        accounts::forget_for_test(p);
    }

    use super::*;

    #[test]
    fn qualified_model_ids_survive_missing_providers() {
        let custom = "user.llm:fast";
        assert_eq!(qualify_model(custom.into()), custom);
        assert_eq!(provider_of(custom).as_deref(), Some("user.llm"));
        for legacy in
            ["opus", "anthropic.claude-v1:0", "us.anthropic.claude:0", "arn:aws:bedrock:abc"]
        {
            assert_eq!(qualify_model(legacy.into()), format!("hal.claude:{legacy}"));
        }
    }

    #[test]
    fn a_refreshing_provider_keeps_its_last_list() {
        use super::super::model_check::State;
        let info = |json: &str| serde_json::from_str::<ProviderInfo>(json).unwrap();
        // Couldn't start its CLI: a refusal, not "loading".
        let failed = info(r#"{"note":"Codex didn't start."}"#);
        assert_eq!(
            model_state(&failed, true, true),
            State::Unavailable("Codex didn't start.".into())
        );
        // Refreshing: the last list stands, or nothing is known.
        assert_eq!(model_state(&info(r#"{"loading":true}"#), true, true), State::Stale);
        assert_eq!(model_state(&info(r#"{"loading":true}"#), true, false), State::Unknown);
        let refreshing = info(r#"{"available":true,"loading":true}"#);
        assert_eq!(model_state(&refreshing, true, true), State::Stale);
        let ready = info(r#"{"available":true}"#);
        assert_eq!(model_state(&ready, true, true), State::Ready);
        assert_eq!(model_state(&info(r#"{"available":true,"off":true}"#), true, true), State::Off);
        // Disabled, uninstalled or crashed: its list doesn't count, however full.
        assert!(matches!(model_state(&ready, false, true), State::Unavailable(_)));
        assert!(matches!(model_state(&refreshing, false, true), State::Unavailable(_)));
    }

    #[test]
    fn only_full_lists_become_the_last_known_one() {
        let id = "test.known";
        provide(
            id,
            None,
            r#"{"name":"T","available":true,"loading":true,"models":[{"value":"a"}]}"#,
        )
        .unwrap();
        assert!(!lock(&KNOWN).contains_key(id));
        provide(id, None, r#"{"name":"T","available":true,"models":[{"value":"a"}]}"#).unwrap();
        assert_eq!(lock(&KNOWN)[id].models[0].value, "a");
        // Off, or an empty list while it looks again: the last one stays.
        provide(id, None, r#"{"name":"T","off":true}"#).unwrap();
        provide(id, None, r#"{"name":"T","loading":true}"#).unwrap();
        assert_eq!(lock(&KNOWN)[id].models[0].value, "a");
    }

    #[test]
    fn provider_reports_distinguish_readiness_and_catalog_changes() {
        let id = "test.readiness";
        assert_eq!(provide(id, None, "{}").unwrap().changed, Some(false));
        assert_eq!(provide(id, None, "{}").unwrap().changed, None);
        assert_eq!(provide(id, None, r#"{"available":true}"#).unwrap().changed, Some(true));
        assert_eq!(
            provide(id, None, r#"{"available":true,"note":"v2"}"#).unwrap().changed,
            Some(false)
        );
        assert_eq!(
            provide(id, None, r#"{"available":true,"off":true}"#).unwrap().changed,
            Some(true)
        );
        assert_eq!(provide(id, None, r#"{"available":true,"off":true}"#).unwrap().changed, None);
        assert_eq!(provide(id, None, r#"{"available":true}"#).unwrap().changed, Some(true));
        lock(&PROVIDERS).remove(id);
    }

    #[test]
    fn events_wait_for_their_session() {
        // Emitted before a restarted app adopts the session.
        emit("p", "s-early", r#"[{"type":"stderr","line":"a"},{"type":"from_the_future"}]"#)
            .unwrap();
        assert!(emit("q", "s-early", "[]").is_err(), "another plugin's session");
        let caller = t::Caller { plugin: None, thread: None, cwd: String::new() };
        let (session, mut events) =
            PluginSession::open("p", "s-early".into(), caller, Vec::new(), 0, false);
        assert_eq!(events.try_recv().ok(), Some(AgentEvent::Stderr { line: "a".into() }));
        assert!(events.try_recv().is_err(), "unknown events are skipped");

        // Paused: held for the handoff, not sent.
        session.pause();
        emit("p", "s-early", r#"[{"type":"exited","code":0}]"#).unwrap();
        assert!(events.try_recv().is_err());
        let handoff = session.handoff();
        assert_eq!(handoff.held, [AgentEvent::Exited { code: Some(0) }]);
        drop(session);
        assert!(!lock(&ROUTES).contains_key("s-early"));
        assert!(emit("p", "s-early", "[]").is_err(), "it has ended");
    }

    #[test]
    fn emit_ignores_host_internal_delivery_failed() {
        let caller = t::Caller { plugin: None, thread: None, cwd: String::new() };
        let (session, mut events) =
            PluginSession::open("p", "s-forged".into(), caller, Vec::new(), 0, false);
        emit(
            "p",
            "s-forged",
            r#"[{"type":"delivery_failed","command":"send","error":"forged","origin":{"TurnStart":{"turn_id":"t1","written_count":1}}},{"type":"stderr","line":"ok"}]"#,
        )
        .unwrap();
        assert_eq!(events.try_recv().ok(), Some(AgentEvent::Stderr { line: "ok".into() }));
        assert!(events.try_recv().is_err());
        drop(session);
    }

    #[test]
    fn readiness_waits_for_plugins_starting_and_detect_loading() {
        let app = gpui::TestAppContext::single();
        let id = "test.readiness-startup";
        app.update(|cx| {
            cx.default_global::<crate::plugins::config::UiConfig>();
            cx.set_global(registry::PluginRegistry::default());
            assert_eq!(single_provider_readiness(id, cx), Readiness::Pending);

            // Startup done, provider loaded, detect() still running.
            cx.global_mut::<registry::PluginRegistry>().ready = true;
            load_for_test(id);
            provide(id, None, r#"{"name":"TestProv","loading":true,"available":false}"#).unwrap();
            assert_eq!(single_provider_readiness(id, cx), Readiness::Pending);

            // detect() finishes ready.
            provide(id, None, r#"{"name":"TestProv","loading":false,"available":true}"#).unwrap();
            assert_eq!(single_provider_readiness(id, cx), Readiness::Ready);

            // Provider turned off -> Unavailable.
            provide(id, None, r#"{"name":"TestProv","off":true,"available":false}"#).unwrap();
            assert!(matches!(single_provider_readiness(id, cx), Readiness::Unavailable(_)));

            unload_for_test(id);
            forget(id);
        });
    }

    #[test]
    fn readiness_waits_for_preferred_provider_before_falling_back() {
        let app = gpui::TestAppContext::single();
        let pref = "test.pref-provider-a";
        let other = "test.other-provider-b";
        let configured = format!("{pref}:m1");
        app.update(|cx| {
            cx.default_global::<crate::plugins::config::UiConfig>();
            cx.set_global(registry::PluginRegistry { ready: true, ..Default::default() });

            // Fallback provider B is already ready, while preferred provider A is still probing.
            load_for_test(other);
            provide(other, None, r#"{"name":"OtherB","available":true,"models":[{"value":"b1"}]}"#)
                .unwrap();
            load_for_test(pref);
            provide(pref, None, r#"{"name":"PrefA","loading":true,"available":false}"#).unwrap();

            assert_eq!(
                readiness_with(None, std::path::Path::new("/repo"), Some(&configured), cx),
                Readiness::Pending,
                "must not fall back to provider B while preferred provider A is still probing"
            );
            // Nor does a thread bind to B meanwhile (#440).
            configure_for_test(Some(&configured));
            assert_eq!(binding_for(std::path::Path::new("/repo"), cx), None);

            // Once preferred provider A becomes available, it is selected.
            provide(pref, None, r#"{"name":"PrefA","loading":false,"available":true}"#).unwrap();
            assert_eq!(
                readiness_with(None, std::path::Path::new("/repo"), Some(&configured), cx),
                Readiness::Ready
            );
            assert_eq!(
                binding_for(std::path::Path::new("/repo"), cx),
                Some((configured.clone(), None))
            );

            // Only if preferred provider A is definitively unavailable do we fall back to B.
            provide(pref, None, r#"{"name":"PrefA","loading":false,"available":false}"#).unwrap();
            assert_eq!(
                readiness_with(None, std::path::Path::new("/repo"), Some(&configured), cx),
                Readiness::Ready
            );
            assert_eq!(
                binding_for(std::path::Path::new("/repo"), cx).map(|(m, _)| m).as_deref(),
                Some("test.other-provider-b:b1")
            );
            configure_for_test(None);

            unload_for_test(pref);
            unload_for_test(other);
            forget(pref);
            forget(other);
        });
    }
}
