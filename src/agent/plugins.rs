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
    channel::{
        mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
        oneshot,
    },
};
use gpui::App;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::protocol::{AgentCommand, AgentEvent, ModelInfo, ProviderInfo, StartRequest};
use crate::plugins::{registry, runtime::t};

/// The capability that makes a plugin an agent provider.
pub const CAPABILITY: &str = "agent-provider";

/// Most events kept for a session no thread has yet (one a restarted app
/// hasn't adopted yet). Past this they're dropped, oldest first.
const MAX_ORPHANED: usize = 10_000;

/// What the providers said about themselves, by plugin id.
static PROVIDERS: LazyLock<Mutex<BTreeMap<String, ProviderInfo>>> = LazyLock::new(Default::default);

/// Woken (and dropped) when a provider says something new (see [`next_change`]).
static WATCHERS: LazyLock<Mutex<Vec<oneshot::Sender<()>>>> = LazyLock::new(Default::default);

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
}

/// Start delivering commands. Call once, at startup.
pub fn init(cx: &mut App) {
    let (tx, mut rx) = unbounded::<Delivery>();
    if OUTBOX.set(tx).is_err() {
        return;
    }
    cx.spawn(async move |cx| {
        while let Some(delivery) = rx.next().await {
            cx.update(|cx| deliver(delivery, cx));
            PENDING.fetch_sub(1, Ordering::AcqRel);
        }
    })
    .detach();
}

fn deliver(delivery: Delivery, cx: &mut App) {
    let Delivery { plugin, session, caller, method, args, what } = delivery;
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
    route.deliver(AgentEvent::CommandFailed { command: what, error });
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

/// `agent-provide`: what `plugin` offers.
/// Identical publications have no UI effect. A change of readiness also
/// invalidates any project probes that the old provider state was serving.
pub fn provide(plugin: &str, info: &str) -> Result<Option<bool>, String> {
    let info: ProviderInfo =
        serde_json::from_str(info).map_err(|err| format!("Not a provider description: {err}"))?;
    let mut providers = lock(&PROVIDERS);
    let previous = providers.get(plugin);
    if previous == Some(&info) {
        return Ok(None);
    }
    let readiness_changed =
        previous.is_some_and(|p| p.available && !p.off) != (info.available && !info.off);
    providers.insert(plugin.to_owned(), info);
    drop(providers);
    wake_watchers();
    Ok(Some(readiness_changed))
}

/// Wake [`next_change`]'s waiters: what the providers offer may have changed
/// (one said so, or the plugins finished loading).
pub fn wake_watchers() {
    let watchers = std::mem::take(&mut *lock(&WATCHERS));
    for watcher in watchers {
        // Its waiter may have stopped waiting: nothing to tell then.
        watcher.send(()).ok();
    }
}

/// Resolves the next time a provider says something new (or the app drops
/// the watchers). Take it before reading, so a change in between isn't missed.
pub fn next_change() -> oneshot::Receiver<()> {
    let (tx, rx) = oneshot::channel();
    let mut watchers = lock(&WATCHERS);
    // Those that stopped waiting (timed out) go, so they don't pile up.
    watchers.retain(|w| !w.is_canceled());
    watchers.push(tx);
    rx
}

/// `model` (with `effort`) checked for a new thread now, without waiting,
/// qualified with its provider. While a provider that might offer it is
/// still loading, it goes ahead as named (a bare id on Claude, as before
/// the check): a plugin's or a phone's request can't wait on the main thread.
pub fn check_new_model(model: &str, effort: Option<&str>, cx: &App) -> Result<String, String> {
    match super::model_check::check(model, effort, &model_providers(cx))? {
        super::model_check::Checked::Model(model) => Ok(model),
        super::model_check::Checked::Unsure { fallback, .. } => Ok(fallback),
    }
}

/// How far a provider is in saying what it offers, from what it said, for
/// [`model_providers`]. Still loading wins over available: a list on its way
/// may hold the model asked for.
fn model_state(info: &ProviderInfo, loaded: bool) -> super::model_check::State {
    use super::model_check::State;
    if info.off {
        State::Off
    } else if !loaded {
        State::Unavailable("its plugin isn't running.".into())
    } else if info.loading {
        State::Loading
    } else if info.available {
        State::Ready
    } else {
        State::Unavailable(info.note.clone())
    }
}

/// Every provider and what it offers now, for checking a new thread's
/// model (see [`super::model_check`]). Provider plugins that are running
/// but haven't said anything yet count as loading. In memory only: cheap
/// enough for the main thread.
pub fn model_providers(cx: &App) -> Vec<super::model_check::Provider> {
    use super::model_check::{Provider, State};
    let mut out: Vec<Provider> = lock(&PROVIDERS)
        .iter()
        .map(|(id, info)| Provider {
            id: id.clone(),
            name: info.name.clone(),
            state: model_state(info, loaded(id, cx)),
            models: info.models.clone(),
            prefixes: info.model_prefixes.clone(),
        })
        .collect();
    let silent = registry::provider_plugins(cx)
        .into_iter()
        .filter(|(id, _)| !out.iter().any(|p| &p.id == id))
        .collect::<Vec<_>>();
    for (id, name) in silent {
        out.push(Provider {
            id,
            name,
            state: State::Loading,
            models: Vec::new(),
            prefixes: Vec::new(),
        });
    }
    // Plugins not loaded yet can't be named: until the first load is done,
    // stand in for them.
    if !registry::plugins_ready(cx) {
        out.push(Provider {
            id: String::new(),
            name: "the app's plugins".into(),
            state: State::Loading,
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

fn loaded(plugin: &str, cx: &App) -> bool {
    registry::instance(plugin, cx)
        .is_some_and(|i| i.try_borrow().map_or(true, |i| i.poisoned().is_none()))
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
        session.queue("agent.start", serde_json::to_string(request)?, "agent.start".into())?;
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

    fn queue(&self, method: &'static str, arg: String, what: String) -> anyhow::Result<()> {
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
        })
    }

    pub fn send(&self, command: &AgentCommand) -> anyhow::Result<()> {
        let json = match command {
            AgentCommand::SetModel { model } => serde_json::to_value(AgentCommand::SetModel {
                model: super::session::bare_model(&self.plugin, model).to_owned(),
            })?,
            command => serde_json::to_value(command)?,
        };
        let what = json.get("type").and_then(Value::as_str).unwrap_or("command").to_owned();
        self.queue("agent.command", json.to_string(), what)
    }

    /// The agent's process id, once the plugin has said.
    pub fn pid(&self) -> Option<i32> {
        Some(self.pid.load(Ordering::Acquire)).filter(|&pid| pid > 0)
    }

    pub fn id(&self) -> &str {
        &self.id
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
        if let Err(err) = self.queue("agent.stop", String::new(), "agent.stop".into()) {
            log!("[agent] couldn't stop session {}: {err:#}", self.id);
        }
    }
}

#[cfg(test)]
mod tests {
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
    fn a_failed_provider_is_unavailable_not_loading() {
        use super::super::model_check::State;
        let info = |json: &str| serde_json::from_str::<ProviderInfo>(json).unwrap();
        // Couldn't start its CLI, install state unknown: still a refusal.
        let failed = info(r#"{"note":"Codex didn't start."}"#);
        assert_eq!(model_state(&failed, true), State::Unavailable("Codex didn't start.".into()));
        assert_eq!(model_state(&info(r#"{"loading":true}"#), true), State::Loading);
        // A list on its way wins over the one it has.
        assert_eq!(
            model_state(&info(r#"{"available":true,"loading":true}"#), true),
            State::Loading
        );
        assert_eq!(model_state(&info(r#"{"available":true}"#), true), State::Ready);
        assert_eq!(model_state(&info(r#"{"available":true,"off":true}"#), true), State::Off);
        assert!(matches!(
            model_state(&info(r#"{"available":true}"#), false),
            State::Unavailable(_)
        ));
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
}
