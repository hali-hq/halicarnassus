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

use super::protocol::{AgentCommand, AgentEvent, ModelInfo, ProviderInfo, StartRequest};
use crate::plugins::{registry, runtime::t};

/// The capability that makes a plugin an agent provider.
pub const CAPABILITY: &str = "agent-provider";

/// Most events kept for a session no thread has yet (one a restarted app
/// hasn't adopted yet). Past this they're dropped, oldest first.
const MAX_ORPHANED: usize = 10_000;

/// What the providers said about themselves, by plugin id.
static PROVIDERS: LazyLock<Mutex<BTreeMap<String, ProviderInfo>>> = LazyLock::new(Default::default);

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
pub fn provide(plugin: &str, info: &str) -> Result<(), String> {
    let info: ProviderInfo =
        serde_json::from_str(info).map_err(|err| format!("Not a provider description: {err}"))?;
    lock(&PROVIDERS).insert(plugin.to_owned(), info);
    Ok(())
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
    lock(&PROVIDERS).contains_key(plugin)
        && registry::instance(plugin, cx)
            .is_some_and(|i| i.try_borrow().map_or(true, |i| i.poisoned().is_none()))
}

/// The provider plugins (other than Claude Code's) that told the host about
/// themselves and are loaded now:
/// (plugin id, what it said).
pub fn providers(cx: &App) -> Vec<(String, ProviderInfo)> {
    lock(&PROVIDERS)
        .iter()
        // Claude Code's plugin is the app's own provider, listed apart.
        .filter(|(id, _)| id.as_str() != super::CLAUDE && registry::instance(id, cx).is_some())
        .map(|(id, info)| (id.clone(), info.clone()))
        .collect()
}

/// The provider plugin whose model `value` is (`hal.codex:gpt-5.5` is
/// `hal.codex`'s), if it's one's. Only providers that said so count: other
/// model ids have colons too (Bedrock's `…-v1:0`).
pub fn provider_of(value: &str) -> Option<String> {
    let (id, _) = value.split_once(':')?;
    lock(&PROVIDERS).contains_key(id).then(|| id.to_owned())
}

/// Whether the user turned `provider` off (`None`: Claude Code, whose switch
/// is a setting).
pub fn is_off(provider: Option<&str>) -> bool {
    match provider {
        None | Some(super::CLAUDE) => crate::settings::get(|s| s.claude_off),
        Some(id) => lock(&PROVIDERS).get(id).is_some_and(|info| info.off),
    }
}

/// The first model a provider plugin that's on and ready offers, qualified:
/// what a new thread runs on when the one it would have used, and Claude
/// Code, are off.
pub fn first_model_on(cx: &App) -> Option<String> {
    providers(cx)
        .into_iter()
        .filter(|(_, info)| !info.off && info.available)
        .find_map(|(id, info)| info.models.first().map(|m| format!("{id}:{}", m.value)))
}

/// A provider plugin's model, by its qualified value.
pub fn model(value: &str) -> Option<ModelInfo> {
    let (id, bare) = value.split_once(':')?;
    lock(&PROVIDERS).get(id)?.models.iter().find(|m| m.value == bare).cloned()
}

/// What to call a provider (`None`: Claude Code) in messages.
pub fn name(provider: Option<&str>) -> String {
    match provider {
        None => "Claude Code".into(),
        Some(id) => {
            lock(&PROVIDERS).get(id).map_or_else(|| id.to_owned(), |info| info.name.clone())
        }
    }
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
        let caller =
            t::Caller { thread: Some(request.hal.thread.clone()), cwd: request.cwd.clone() };
        let echoes = lock(&PROVIDERS).get(plugin).is_some_and(|p| p.echoes);
        let (session, events) = Self::open(plugin, id, caller, Vec::new(), 0, echoes);
        session.queue("agent.start", serde_json::to_string(request)?, "agent.start".into())?;
        Ok((session, events))
    }

    /// Take over a session an earlier build of the app handed over.
    pub fn adopt(handoff: PluginHandoff) -> (Self, UnboundedReceiver<AgentEvent>) {
        let caller = t::Caller { thread: Some(handoff.thread), cwd: handoff.cwd };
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
        lock(&ENDED).insert(self.id.clone());
        if let Err(err) = self.queue("agent.stop", String::new(), "agent.stop".into()) {
            log!("[agent] couldn't stop session {}: {err:#}", self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_wait_for_their_session() {
        // Emitted before a restarted app adopts the session.
        emit("p", "s-early", r#"[{"type":"stderr","line":"a"},{"type":"from_the_future"}]"#)
            .unwrap();
        assert!(emit("q", "s-early", "[]").is_err(), "another plugin's session");
        let caller = t::Caller { thread: None, cwd: String::new() };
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
