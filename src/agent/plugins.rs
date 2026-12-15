//! Provider plugins: plugins that run threads on an agent CLI (see
//! `docs/design/agent-providers.md`).
//!
//! A plugin is one by declaring the `agent-provider` capability. It tells the
//! host what it offers with `agent-provide` (name, status, models), and the
//! host drives it through its `call` export:
//!
//! - `agent.start [session, start-request]` starts an agent for a thread;
//! - `agent.command [session, command]` passes on an [`AgentCommand`];
//! - `agent.stop [session]`: the thread is done with it;
//! - `agent.prepare [request, prepare-request]`: make a session resumable
//!   on an account before a thread resumes or moves it ([`prepare`]).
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
    AgentCommand, AgentEvent, DeliveryOrigin, ModelInfo, PermissionMode, PrepareRequest,
    ProviderInfo, StartRequest,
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

/// The start of an `agent.prepare` request's id: short-lived, like
/// `utility-` ones, so its late events are just dropped. The host's own:
/// providers treat request ids as opaque.
const PREPARE_PREFIX: &str = "prepare-";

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
            cx.update(|cx| deliver(delivery, cx));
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
    let Delivery { plugin, session, caller, method, args, what, origin } = delivery;
    let result =
        registry::call(&plugin, cx, |p, s| p.call_call(s, method, &args, &caller)).and_then(|r| r);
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

fn queue(delivery: Delivery) -> anyhow::Result<()> {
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

/// [`provide_from`] a built-in plugin, as tests do.
#[cfg(test)]
pub fn provide(plugin: &str, info: &str) -> Result<Option<bool>, String> {
    provide_from(plugin, info, true)
}

/// `agent-provide`: what `plugin` offers. Only a `builtin` plugin's
/// `sign_in` commands are kept: Terminal runs them for it.
/// Identical publications have no UI effect. A change of readiness also
/// invalidates any project probes that the old provider state was serving.
pub fn provide_from(plugin: &str, info: &str, builtin: bool) -> Result<Option<bool>, String> {
    let mut info: ProviderInfo =
        serde_json::from_str(info).map_err(|err| format!("Not a provider description: {err}"))?;
    if !builtin {
        info.sign_in.clear();
    }
    crate::pricing::announce(
        plugin,
        crate::pricing::Table { prices: info.prices.clone(), models_dev: info.models_dev.clone() },
    );
    let mut providers = lock(&PROVIDERS);
    let previous = providers.get(plugin);
    if previous == Some(&info) {
        return Ok(None);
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
    Ok(Some(readiness_changed))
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
            if session.starts_with("utility-") || session.starts_with(PREPARE_PREFIX) {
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
    let configured = crate::settings::get(|s| s.new_thread_model.clone()).map(qualify_model);
    readiness_with(provider, cwd, configured.as_deref(), cx)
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
    #[cfg(test)]
    let running = |id: &str| {
        LOADED_FOR_TEST.with(|ids| ids.borrow().contains(id))
            || registry::instance(id, cx).is_some()
    };
    #[cfg(not(test))]
    let running = |id: &str| registry::instance(id, cx).is_some();
    lock(&PROVIDERS)
        .iter()
        .filter(|(id, _)| running(id))
        .map(|(id, info)| (id.clone(), info.clone()))
        .collect()
}

/// What provider `id` last said about itself, loaded now or not.
pub fn announced(id: &str) -> Option<ProviderInfo> {
    lock(&PROVIDERS).get(id).cloned()
}

/// The facts the loaded providers announce beyond the `provider-info` and
/// `model-info` records, for `provider-facts`: `{"providers": {id: {…}},
/// "models": {qualified value: {"group": …}}}`, with the empty ones left out.
pub fn facts(cx: &App) -> Value {
    let mut providers = serde_json::Map::new();
    let mut models = serde_json::Map::new();
    for (id, info) in self::providers(cx) {
        for m in &info.models {
            if let Some(group) = &m.group {
                models.insert(format!("{id}:{}", m.value), serde_json::json!({ "group": group }));
            }
        }
        let mut facts = serde_json::Map::new();
        let mut put = |key: &str, value: Value| {
            facts.insert(key.to_owned(), value);
        };
        if !info.blurb.is_empty() {
            put("blurb", info.blurb.into());
        }
        let strings = [
            ("install_url", info.install_url),
            ("resume_hint", info.resume_hint),
            ("icon", info.icon),
            ("cost_panel", info.cost_panel),
            ("diagrams_skill", info.diagrams_skill),
        ];
        for (key, value) in strings {
            if let Some(value) = value {
                put(key, value.into());
            }
        }
        if info.imports_in_place {
            put("imports_in_place", true.into());
        }
        if info.picks_models {
            put("picks_models", true.into());
        }
        if let Some(bytes) = info.recap_bytes {
            put("recap_bytes", bytes.into());
        }
        if !info.sign_in.is_empty() {
            put("sign_in", info.sign_in.into());
        }
        if !info.modes.is_empty() {
            put("modes", serde_json::json!(info.modes));
        }
        providers.insert(id, facts.into());
    }
    serde_json::json!({ "providers": providers, "models": models })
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
    Some(super::utility::Model { provider: id.into(), model: model.into(), utility: info.utility })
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

/// `mode` if provider `id`'s agents run in it ([`ProviderInfo::modes`]),
/// else the first mode it declares. A provider that declares none, or isn't
/// known, keeps every mode.
pub fn allowed_mode(id: Option<&str>, mode: PermissionMode) -> PermissionMode {
    let providers = lock(&PROVIDERS);
    let modes = id.and_then(|id| providers.get(id)).map(|info| info.modes.as_slice());
    match modes {
        Some(modes @ [first, ..]) if !modes.contains(&mode) => *first,
        _ => mode,
    }
}

/// Whether provider `id` takes skills from other CLIs' folders
/// ([`ProviderInfo::imports_skills`](super::protocol::ProviderInfo)).
pub fn imports_skills(id: &str) -> bool {
    lock(&PROVIDERS).get(id).is_some_and(|p| p.imports_skills)
}

/// Whether provider `id` answers `agent.prepare` ([`ProviderInfo::prepares`]).
pub fn prepares(id: &str) -> bool {
    lock(&PROVIDERS).get(id).is_some_and(|p| p.prepares)
}

/// Whether a session of provider `id` is made resumable on its account
/// before it resumes or moves: by the provider (`agent.prepare`), or by the
/// host for Claude, whose older plugin doesn't prepare. Remove the Claude
/// case with `claude_settings`.
pub fn prepares_first(id: &str) -> bool {
    prepares(id) || id == super::CLAUDE
}

/// How long [`prepare`] waits for the provider's answer.
const PREPARE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// Ask provider `plugin` to make `request.resume` resumable on
/// `request.account` (`agent.prepare`), for thread `thread`. Resolves to
/// the session's new state, or why it can't be (the provider's own words, a
/// failed call, or no answer within [`PREPARE_TIMEOUT`]). Nothing waits on
/// the main thread; the request ends (`agent.stop`) once it resolves.
pub fn prepare(
    plugin: &str,
    thread: &str,
    request: &PrepareRequest,
    cx: &App,
) -> gpui::Task<Result<Value, String>> {
    let name = name(Some(plugin));
    let opened = PluginSession::prepare(plugin, thread, request);
    let timer = cx.background_executor().timer(PREPARE_TIMEOUT);
    cx.background_executor().spawn(async move {
        let (session, events) = opened.map_err(|err| format!("{err:#}"))?;
        wait_prepared(session, events, timer, &name).await
    })
}

/// The first answer on an `agent.prepare` request's route, or `timer`
/// running out first; the route goes either way.
async fn wait_prepared(
    session: PluginSession,
    mut events: UnboundedReceiver<AgentEvent>,
    timer: impl std::future::Future<Output = ()> + Unpin,
    name: &str,
) -> Result<Value, String> {
    let answer = futures::future::select(events.next(), timer).await;
    drop(session);
    match answer {
        futures::future::Either::Left((Some(event), _)) => prepared(event),
        futures::future::Either::Left((None, _)) => Err(format!("{name} stopped")),
        futures::future::Either::Right(_) => {
            Err(format!("{name} didn't answer within {} minutes", PREPARE_TIMEOUT.as_secs() / 60))
        }
    }
}

/// What a provider's first answer to `agent.prepare` means.
fn prepared(event: AgentEvent) -> Result<Value, String> {
    match event {
        AgentEvent::SessionState { state } => Ok(state),
        AgentEvent::CommandFailed { error, .. } | AgentEvent::DeliveryFailed { error, .. } => {
            Err(error)
        }
        other => Err(format!("an unexpected answer ({other:?})")),
    }
}

pub fn available(id: &str, cx: &App) -> bool {
    ready(id, cx) && lock(&PROVIDERS).get(id).is_some_and(|p| !p.off && p.available)
}

/// Resolve a thread created while provider plugins were still loading.
pub fn default_model(cx: &App) -> Option<String> {
    let configured = crate::settings::get(|s| s.new_thread_model.clone()).map(qualify_model);
    configured
        .filter(|value| provider_of(value).is_some_and(|id| available(&id, cx)))
        .or_else(|| first_model_on(cx))
}

/// Resolve a thread created in `cwd` before provider plugins loaded, checking
/// its project's defaults first and falling back to [`default_model`].
/// Uses only in-memory project roots so `host::thread` never touches disk.
pub fn default_model_for(cwd: &std::path::Path, cx: &App) -> Option<String> {
    if !crate::settings::has_project_settings() {
        return default_model(cx);
    }
    let root = crate::app_state::project_root_in_memory(cwd, cx);
    let project = crate::settings::project_settings(&root);
    let proj_model = project.model.map(qualify_model);
    let proj_provider = proj_model.as_deref().and_then(provider_of).or(project.provider);
    if let Some(provider) = proj_provider
        && available(&provider, cx)
    {
        return proj_model.or_else(|| first_model_for(&provider, cx));
    }
    default_model(cx)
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
        session.queue(
            "agent.start",
            serde_json::to_string(request)?,
            "agent.start".into(),
            None,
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
    ) -> anyhow::Result<(Self, UnboundedReceiver<AgentEvent>)> {
        let caller = t::Caller {
            plugin: None,
            thread: None,
            cwd: std::env::temp_dir().to_string_lossy().into_owned(),
        };
        let id = format!("utility-{}", uuid::Uuid::new_v4());
        let (session, rx) = Self::open(plugin, id.clone(), caller.clone(), Vec::new(), 0, false);
        queue(Delivery {
            plugin: plugin.into(),
            session: id.clone(),
            caller,
            method: "agent.utility",
            args: vec![id, model.into(), instructions.into(), input, source.unwrap_or_default()],
            what: "utility completion".into(),
            origin: None,
        })?;
        Ok((session, rx))
    }

    /// Open a route for an `agent.prepare` request and queue it (see [`prepare`]).
    fn prepare(
        plugin: &str,
        thread: &str,
        request: &PrepareRequest,
    ) -> anyhow::Result<(Self, UnboundedReceiver<AgentEvent>)> {
        let caller = t::Caller {
            plugin: None,
            thread: Some(thread.to_owned()),
            cwd: std::env::temp_dir().to_string_lossy().into_owned(),
        };
        let id = format!("{PREPARE_PREFIX}{}", uuid::Uuid::new_v4());
        let (session, rx) = Self::open(plugin, id, caller, Vec::new(), 0, false);
        session.queue(
            "agent.prepare",
            serde_json::to_string(request)?,
            "agent.prepare".into(),
            None,
        )?;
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
        queue(Delivery {
            plugin: self.plugin.clone(),
            session: self.id.clone(),
            caller: self.caller.clone(),
            method,
            args,
            what,
            origin,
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
        if !self.id.starts_with("utility-") && !self.id.starts_with(PREPARE_PREFIX) {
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

/// Remove `plugin` from the test-loaded set.
#[cfg(test)]
pub fn unload_for_test(plugin: &str) {
    LOADED_FOR_TEST.with(|ids| ids.borrow_mut().remove(plugin));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `provider-facts`: what each loaded provider announces, unavailable
    /// ones too, with the empty facts left out. Only a built-in keeps its
    /// sign-in commands; one that announces nothing is listed with none.
    #[test]
    fn facts_are_what_loaded_providers_announce() {
        let (ours, users, quiet) = ("test.facts-ours", "test.facts-users", "test.facts-quiet");
        let ours_info = r#"{"name": "Ours", "available": false, "resume_hint": "Resumes",
            "cost_panel": "thread-cost", "recap_bytes": 60000, "sign_in": [["ours", "login"]],
            "modes": ["FullAccess", "NotYetInvented"], "picks_models": true,
            "models": [{"value": "a", "display_name": "A", "group": "G"},
                       {"value": "b", "display_name": "B"}]}"#;
        provide_from(ours, ours_info, true).unwrap();
        provide_from(users, r#"{"name": "Users", "sign_in": [["sh", "-c", "x"]]}"#, false).unwrap();
        provide_from(quiet, r#"{"name": "Quiet"}"#, true).unwrap();
        for id in [ours, users, quiet] {
            load_for_test(id);
        }
        let app = gpui::TestAppContext::single();
        let facts = app.update(|cx| facts(cx));
        for id in [ours, users, quiet] {
            unload_for_test(id);
            forget(id);
        }
        assert_eq!(
            facts["providers"][ours],
            serde_json::json!({"resume_hint": "Resumes", "cost_panel": "thread-cost",
                "recap_bytes": 60000, "sign_in": [["ours", "login"]], "modes": ["FullAccess"],
                "picks_models": true})
        );
        assert_eq!(facts["providers"][users], serde_json::json!({}), "no sign-in from a user's");
        assert_eq!(facts["providers"][quiet], serde_json::json!({}));
        assert_eq!(facts["models"], serde_json::json!({"test.facts-ours:a": {"group": "G"}}));
    }

    #[test]
    fn a_prepare_answer_is_the_new_state_or_why_not() {
        let state = serde_json::json!({"config_dir": "/c"});
        assert_eq!(prepared(AgentEvent::SessionState { state: state.clone() }), Ok(state));
        let failed =
            AgentEvent::CommandFailed { command: "agent.prepare".into(), error: "gone".into() };
        assert_eq!(prepared(failed), Err("gone".into()));
        assert!(prepared(AgentEvent::Exited { code: None }).is_err());
    }

    /// The provider's answer on the request's route resolves the wait, and
    /// the route goes; a provider that doesn't answer in time is an error.
    #[gpui::test]
    async fn a_prepare_waits_for_the_answer_on_its_route(cx: &mut gpui::TestAppContext) {
        let open = |id: &str| {
            let caller = t::Caller { plugin: None, thread: None, cwd: "/tmp".into() };
            PluginSession::open("test.prep", id.to_owned(), caller, Vec::new(), 0, false)
        };
        let id = format!("{PREPARE_PREFIX}answered");
        let (session, events) = open(&id);
        let never = futures::future::pending::<()>();
        let wait = cx.background_executor.spawn(wait_prepared(session, events, never, "Prep"));
        emit("test.prep", &id, r#"[{"type":"session_state","state":{"config_dir":"/b"}}]"#)
            .unwrap();
        assert_eq!(wait.await, Ok(serde_json::json!({"config_dir": "/b"})));
        assert!(!lock(&ROUTES).contains_key(&id), "the route goes with the answer");

        let id = format!("{PREPARE_PREFIX}silent");
        let (session, events) = open(&id);
        let timed_out = wait_prepared(session, events, futures::future::ready(()), "Prep").await;
        assert!(timed_out.is_err_and(|why| why.starts_with("Prep didn't answer")));
        assert!(!lock(&ROUTES).contains_key(&id));
    }

    /// A late answer to a request the host gave up on (or one from before a
    /// restart) is dropped, not kept for a thread that never claims it.
    #[test]
    fn a_late_prepare_answer_is_dropped() {
        let id = format!("{PREPARE_PREFIX}late");
        emit("hal.claude", &id, r#"[{"type":"session_state","state":{}}]"#).unwrap();
        assert!(!lock(&ORPHANS).contains_key(&id));
    }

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
        provide(id, r#"{"name":"T","available":true,"loading":true,"models":[{"value":"a"}]}"#)
            .unwrap();
        assert!(!lock(&KNOWN).contains_key(id));
        provide(id, r#"{"name":"T","available":true,"models":[{"value":"a"}]}"#).unwrap();
        assert_eq!(lock(&KNOWN)[id].models[0].value, "a");
        // Off, or an empty list while it looks again: the last one stays.
        provide(id, r#"{"name":"T","off":true}"#).unwrap();
        provide(id, r#"{"name":"T","loading":true}"#).unwrap();
        assert_eq!(lock(&KNOWN)[id].models[0].value, "a");
    }

    #[test]
    fn provider_reports_distinguish_readiness_and_catalog_changes() {
        let id = "test.readiness";
        assert_eq!(provide(id, "{}").unwrap(), Some(false));
        assert_eq!(provide(id, "{}").unwrap(), None);
        assert_eq!(provide(id, r#"{"available":true}"#).unwrap(), Some(true));
        assert_eq!(provide(id, r#"{"available":true,"note":"v2"}"#).unwrap(), Some(false));
        assert_eq!(provide(id, r#"{"available":true,"off":true}"#).unwrap(), Some(true));
        assert_eq!(provide(id, r#"{"available":true,"off":true}"#).unwrap(), None);
        assert_eq!(provide(id, r#"{"available":true}"#).unwrap(), Some(true));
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
            provide(id, r#"{"name":"TestProv","loading":true,"available":false}"#).unwrap();
            assert_eq!(single_provider_readiness(id, cx), Readiness::Pending);

            // detect() finishes ready.
            provide(id, r#"{"name":"TestProv","loading":false,"available":true}"#).unwrap();
            assert_eq!(single_provider_readiness(id, cx), Readiness::Ready);

            // Provider turned off -> Unavailable.
            provide(id, r#"{"name":"TestProv","off":true,"available":false}"#).unwrap();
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
            provide(other, r#"{"name":"OtherB","available":true,"models":[{"value":"b1"}]}"#)
                .unwrap();
            load_for_test(pref);
            provide(pref, r#"{"name":"PrefA","loading":true,"available":false}"#).unwrap();

            assert_eq!(
                readiness_with(None, std::path::Path::new("/repo"), Some(&configured), cx),
                Readiness::Pending,
                "must not fall back to provider B while preferred provider A is still probing"
            );

            // Once preferred provider A becomes available, it is selected.
            provide(pref, r#"{"name":"PrefA","loading":false,"available":true}"#).unwrap();
            assert_eq!(
                readiness_with(None, std::path::Path::new("/repo"), Some(&configured), cx),
                Readiness::Ready
            );

            // Only if preferred provider A is definitively unavailable do we fall back to B.
            provide(pref, r#"{"name":"PrefA","loading":false,"available":false}"#).unwrap();
            assert_eq!(
                readiness_with(None, std::path::Path::new("/repo"), Some(&configured), cx),
                Readiness::Ready
            );

            unload_for_test(pref);
            unload_for_test(other);
            forget(pref);
            forget(other);
        });
    }
}
