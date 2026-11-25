//! Plugin workers (`worker-post`): heavy plugin work off the main thread.
//!
//! A plugin runs on the main thread, between frames. A worker is a second
//! instance of its component on a thread of its own, like a web page's Web
//! Worker: the plugin posts it messages (strings), the host calls the
//! worker's `worker` export with each, one at a time and in order, and
//! what the worker sends back (`worker-emit`) reaches the plugin as
//! `worker-message` host events, batched to a frame like process output.
//!
//! - **What a worker may call.** It's linked with only the host functions
//!   that need no app state ([`ALLOWED`]); every other import traps with a
//!   message naming it. So `HostState::app` is never reached on a worker
//!   thread. File and process functions check capabilities, which live in
//!   app state: the plugin's standing is read on the main thread at each
//!   post ([`super::super::processes::grants::worker_capabilities`]) and
//!   travels with the message. A worker never asks the user.
//! - **Lifetime.** The plugin's instance owns its workers ([`Workers`], in
//!   its `HostState`): a reload, unload or quit drops it, which stops them.
//!   Stopping sets a flag the epoch callback checks every tick, so a long
//!   message is cut short within about 10 ms. Events from a worker carry
//!   its owner's [`HostState::serial`], so those of a replaced instance are
//!   dropped rather than delivered to the new build.
//! - **Failure.** A worker that traps (a crash, a call it can't make, over
//!   [`BUDGET`]) is dropped with the messages queued for it; the plugin
//!   hears `worker-error`, and the next post starts a fresh instance.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use futures::{StreamExt as _, channel::mpsc as async_mpsc};
use gpui::App;
use wasmtime::{
    Store, StoreContextMut, UpdateDeadline,
    component::{Component, Linker, LinkerInstance, types::ComponentItem},
};

use super::{
    interests::{self, Change},
    registry,
    runtime::{
        HostState, Runtime, Usage, t,
        wit::{self, hal::plugin::host::Host as _},
    },
};

/// The most workers one plugin instance runs at once.
pub const MAX_WORKERS: usize = 8;

/// How long one message may take before the worker is stopped.
pub const BUDGET: Duration = Duration::from_secs(60);

/// About one frame: the most often workers' events are delivered.
const FRAME: Duration = Duration::from_millis(16);

/// The host functions a worker may call: none of them reads app state.
/// Defined for workers in [`define_allowed`]; every other import traps.
const ALLOWED: [&str; 11] = [
    "log",
    "now",
    "utc-offset",
    "home-dir",
    "worker-emit",
    "read-file",
    "read-file-range",
    "read-folder",
    "process",
    "process-read",
    // Lets a worker see what it may do before it tries.
    "capability",
];

/// A plugin instance's workers, by name. Dropping it stops them.
#[derive(Default)]
pub struct Workers(HashMap<String, Handle>);

impl Workers {
    /// What the running workers have cost, summed.
    pub fn usage(&self) -> Usage {
        let mut sum = Usage::default();
        for handle in self.0.values() {
            let usage = *handle.usage.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            sum.memory += usage.memory;
            sum.cpu += usage.cpu;
            sum.calls += usage.calls;
        }
        sum
    }
}

/// What a worker's own `HostState` knows about being one.
pub struct WorkerSide {
    pub name: String,
    /// The owning plugin instance's [`HostState::serial`].
    owner: u64,
    /// The capabilities its plugin had when the message it's handling was
    /// posted: the only ones its calls may use.
    pub allowed: Vec<&'static str>,
    /// When the message it's handling started (for [`BUDGET`]).
    started: Instant,
    /// Set to stop it (its handle was dropped).
    stop: Arc<AtomicBool>,
}

impl WorkerSide {
    /// `grants::gate` for a worker: allowed only if the plugin was when it
    /// posted.
    pub fn gate(&self, capability: &str, doing: &str) -> Result<(), String> {
        if self.allowed.contains(&capability) {
            Ok(())
        } else {
            Err(format!(
                "A worker can't {doing}: its plugin isn't allowed to (\"{capability}\" capability), \
                 and a worker can't ask. Make a call that needs it from the plugin first."
            ))
        }
    }
}

/// The plugin's end of a worker.
struct Handle {
    jobs: mpsc::Sender<Job>,
    stop: Arc<AtomicBool>,
    usage: Arc<Mutex<Usage>>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        // The thread notices at the next epoch tick if it's running a
        // message, or when its channel closes (now) if it's waiting.
        self.stop.store(true, Ordering::Release);
    }
}

struct Job {
    message: String,
    allowed: Vec<&'static str>,
}

/// Who a worker belongs to: what its `HostState` is set up from.
struct Owner {
    plugin_id: String,
    plugin_name: String,
    capabilities: Vec<String>,
    source: Option<(registry::Origin, String)>,
    serial: u64,
}

/// `worker-post`: hand `message` to the plugin's worker `name`, starting it
/// if it isn't running. Called on the main thread, in a call into the plugin.
pub fn post(
    host: &mut HostState,
    name: String,
    message: String,
    allowed: Vec<&'static str>,
) -> Result<(), String> {
    let job = Job { message, allowed };
    // A worker whose thread is gone (it couldn't start one) is started again.
    let job = match host.workers.0.get(&name) {
        Some(handle) => match handle.jobs.send(job) {
            Ok(()) => return Ok(()),
            Err(mpsc::SendError(job)) => {
                host.workers.0.remove(&name);
                job
            }
        },
        None => job,
    };
    if host.workers.0.len() >= MAX_WORKERS {
        return Err(format!(
            "This plugin already runs {MAX_WORKERS} workers: stop one (`worker-stop`) first."
        ));
    }
    let component = host.component.clone().ok_or("This plugin can't start workers.")?;
    let owner = Owner {
        plugin_id: host.plugin_id.clone(),
        plugin_name: host.plugin_name.clone(),
        capabilities: host.capabilities.clone(),
        source: host.source.clone(),
        serial: host.serial,
    };
    let handle = spawn(owner, name.clone(), component).map_err(|err| format!("{err:#}"))?;
    handle.jobs.send(job).map_err(|_| "The worker stopped before it started.".to_owned())?;
    host.workers.0.insert(name, handle);
    Ok(())
}

/// `worker-stop`.
pub fn stop(host: &mut HostState, name: &str) {
    host.workers.0.remove(name);
}

/// `worker-emit`: in a worker, send `message` to its plugin.
pub fn emit(host: &HostState, message: String) {
    if let Some(worker) = &host.worker {
        send(
            &host.plugin_id,
            worker.owner,
            t::HostEvent::WorkerMessage((worker.name.clone(), message)),
        );
    }
}

fn spawn(owner: Owner, name: String, component: Component) -> Result<Handle> {
    let (jobs, queue) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let usage = Arc::new(Mutex::new(Usage::default()));
    let thread = Thread { owner, name, component, stop: stop.clone(), usage: usage.clone() };
    std::thread::Builder::new()
        .name(format!("plugin-worker {}/{}", thread.owner.plugin_id, thread.name))
        .spawn(move || thread.run(&queue))
        .context("couldn't start a thread for the worker")?;
    Ok(Handle { jobs, stop, usage })
}

/// A worker's thread.
struct Thread {
    owner: Owner,
    name: String,
    component: Component,
    stop: Arc<AtomicBool>,
    usage: Arc<Mutex<Usage>>,
}

/// A running worker instance.
struct Live {
    store: Store<HostState>,
    bindings: wit::Plugin,
}

impl Thread {
    fn run(self, queue: &mpsc::Receiver<Job>) {
        let mut live: Option<Live> = None;
        while let Ok(job) = queue.recv() {
            if self.stopped() {
                return;
            }
            let instance = match &mut live {
                Some(instance) => instance,
                None => match self.start() {
                    Ok(instance) => live.insert(instance),
                    Err(err) => {
                        self.fail(&format!("The worker couldn't start: {err:#}"), queue);
                        continue;
                    }
                },
            };
            let result = self.handle(instance, job);
            if self.stopped() {
                return;
            }
            if let Err(error) = result {
                live = None;
                self.fail(&error, queue);
            }
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /// Tell the plugin, and drop what's queued (the next post starts over).
    fn fail(&self, error: &str, queue: &mpsc::Receiver<Job>) {
        plugin_log!(self.owner.plugin_id, "[plugins] worker \"{}\": {error}", self.name);
        while queue.try_recv().is_ok() {}
        let event = t::HostEvent::WorkerError((self.name.clone(), error.to_owned()));
        send(&self.owner.plugin_id, self.owner.serial, event);
    }

    fn start(&self) -> Result<Live> {
        let rt = super::runtime::runtime()?;
        let linker = linker(rt, &self.component)?;
        let mut state = HostState::new(BTreeMap::new(), std::ptr::null_mut(), None);
        state.plugin_id.clone_from(&self.owner.plugin_id);
        state.plugin_name.clone_from(&self.owner.plugin_name);
        state.capabilities.clone_from(&self.owner.capabilities);
        state.source.clone_from(&self.owner.source);
        state.worker = Some(WorkerSide {
            name: self.name.clone(),
            owner: self.owner.serial,
            allowed: Vec::new(),
            started: Instant::now(),
            stop: self.stop.clone(),
        });
        let mut store = Store::new(rt.engine(), state);
        store.limiter(|state| &mut state.usage);
        // Checked every tick: stopped, or over its budget.
        store.epoch_deadline_callback(|cx| {
            let Some(worker) = &cx.data().worker else { return Ok(UpdateDeadline::Continue(1)) };
            if worker.stop.load(Ordering::Acquire) {
                Err(wasmtime::Error::msg("it was stopped"))
            } else if worker.started.elapsed() > BUDGET {
                Err(wasmtime::Error::msg(format!(
                    "it took too long (over {}s) and was stopped",
                    BUDGET.as_secs()
                )))
            } else {
                Ok(UpdateDeadline::Continue(1))
            }
        });
        store.set_epoch_deadline(1);
        if let Some(worker) = &mut store.data_mut().worker {
            worker.started = Instant::now();
        }
        let bindings = wit::Plugin::instantiate(&mut store, &self.component, &linker)?;
        Ok(Live { store, bindings })
    }

    /// Run one message; what went wrong, if it trapped.
    fn handle(&self, live: &mut Live, job: Job) -> Result<(), String> {
        if let Some(worker) = &mut live.store.data_mut().worker {
            worker.allowed = job.allowed;
            worker.started = Instant::now();
        }
        live.store.set_epoch_deadline(1);
        let started = Instant::now();
        let result = live.bindings.call_worker(&mut live.store, &self.name, &job.message);
        let state = live.store.data_mut();
        state.usage.cpu += started.elapsed();
        state.usage.calls += 1;
        *self.usage.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = state.usage;
        let lines = state.output.take_lines(result.is_err());
        let printed = lines.join("\n");
        if !lines.is_empty() {
            let prefix = format!("[worker {}] ", self.name);
            crate::log::printed(
                &self.owner.plugin_id,
                lines.into_iter().map(|line| format!("{prefix}{line}")),
            );
        }
        result.map_err(|err| {
            // Ours (stopped, too long, a refused call) is the root cause,
            // under wasmtime's backtrace.
            let trap = match err.downcast_ref::<wasmtime::Trap>() {
                Some(trap) => format!("{trap}"),
                None => err.root_cause().to_string(),
            };
            match printed.trim() {
                "" => format!("The worker crashed: {trap}"),
                printed => format!("The worker crashed: {trap}\n{printed}"),
            }
        })
    }
}

/// A linker for one component's workers: WASI, the [`ALLOWED`] host
/// functions, and a trap for each other one it imports.
fn linker(rt: &Runtime, component: &Component) -> Result<Linker<HostState>> {
    let engine = rt.engine();
    let mut linker = Linker::new(engine);
    wasmtime_wasi::p2::add_to_linker_sync(&mut linker)?;
    let ty = component.component_type();
    for (import, item) in ty.imports(engine) {
        if !import.starts_with("hal:plugin/") {
            continue;
        }
        let ComponentItem::ComponentInstance(instance) = item.ty else { continue };
        let mut functions = linker.instance(import)?;
        for (name, item) in instance.exports(engine) {
            if !matches!(item.ty, ComponentItem::ComponentFunc(_)) {
                continue;
            }
            if define_allowed(&mut functions, name)? {
                continue;
            }
            let refusal = format!(
                "it called `{name}`, which workers can't (see `worker-post` for what they may call)"
            );
            functions
                .func_new(name, move |_, _, _, _| Err(wasmtime::Error::msg(refusal.clone())))?;
        }
    }
    Ok(linker)
}

/// Define `name` for workers if it's one of [`ALLOWED`]; whether it was.
fn define_allowed(functions: &mut LinkerInstance<'_, HostState>, name: &str) -> Result<bool> {
    type Cx<'a> = StoreContextMut<'a, HostState>;
    match name {
        "log" => functions.func_wrap(name, |mut cx: Cx<'_>, (message,): (String,)| {
            cx.data_mut().log(message);
            Ok(())
        })?,
        "now" => functions.func_wrap(name, |mut cx: Cx<'_>, (): ()| Ok((cx.data_mut().now(),)))?,
        "utc-offset" => {
            functions
                .func_wrap(name, |mut cx: Cx<'_>, (): ()| Ok((cx.data_mut().utc_offset(),)))?;
        }
        "home-dir" => {
            functions.func_wrap(name, |mut cx: Cx<'_>, (): ()| Ok((cx.data_mut().home_dir(),)))?;
        }
        "worker-emit" => functions.func_wrap(name, |cx: Cx<'_>, (message,): (String,)| {
            emit(cx.data(), message);
            Ok(())
        })?,
        "read-file" => functions.func_wrap(name, |mut cx: Cx<'_>, (path,): (String,)| {
            Ok((cx.data_mut().read_file(path),))
        })?,
        "read-file-range" => functions.func_wrap(
            name,
            |mut cx: Cx<'_>, (path, offset, max): (String, u64, u32)| {
                Ok((cx.data_mut().read_file_range(path, offset, max),))
            },
        )?,
        "read-folder" => functions.func_wrap(name, |mut cx: Cx<'_>, (path,): (String,)| {
            Ok((cx.data_mut().read_folder(path),))
        })?,
        "process" => functions
            .func_wrap(name, |mut cx: Cx<'_>, (id,): (String,)| Ok((cx.data_mut().process(id),)))?,
        "process-read" => {
            functions.func_wrap(name, |mut cx: Cx<'_>, (id, offset, max): (String, u64, u32)| {
                Ok((cx.data_mut().process_read(id, offset, max),))
            })?
        }
        "capability" => functions.func_wrap(name, |cx: Cx<'_>, (name,): (String,)| {
            Ok((capability(cx.data(), &name),))
        })?,
        _ => return Ok(false),
    }
    debug_assert!(ALLOWED.contains(&name));
    Ok(true)
}

/// `capability` in a worker: allowed if its plugin was when it posted;
/// otherwise as good as declined, since a worker can't ask.
fn capability(host: &HostState, name: &str) -> t::CapabilityState {
    let allowed = host.worker.as_ref().is_some_and(|w| w.allowed.iter().any(|c| *c == name));
    if allowed { t::CapabilityState::Allowed } else { t::CapabilityState::Declined }
}

// ---- Back to the main thread ------------------------------------------------------

struct Delivery {
    plugin: String,
    /// The owning instance's [`HostState::serial`].
    serial: u64,
    event: t::HostEvent,
}

static PUMP: Mutex<Option<async_mpsc::UnboundedSender<Delivery>>> = Mutex::new(None);

fn send(plugin: &str, serial: u64, event: t::HostEvent) {
    let pump = PUMP.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(tx) = pump.as_ref() {
        let _ = tx.unbounded_send(Delivery { plugin: plugin.to_owned(), serial, event });
    }
}

/// Start delivering workers' events on the main thread. Call once at startup.
pub fn init(cx: &mut App) {
    let (tx, mut rx) = async_mpsc::unbounded::<Delivery>();
    *PUMP.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tx);
    cx.spawn(async move |cx| {
        while let Some(first) = rx.next().await {
            let mut batch = vec![first];
            while let Ok(next) = rx.try_recv() {
                batch.push(next);
            }
            cx.update(|cx| deliver(batch, cx));
            cx.background_executor().timer(FRAME).await;
        }
    })
    .detach();
}

/// Hand a batch of events to their plugins, if the instance that started
/// the worker is still the one running; then let their views draw once.
fn deliver(batch: Vec<Delivery>, cx: &mut App) {
    let mut told: Vec<String> = Vec::new();
    for Delivery { plugin, serial, event } in batch {
        let current = registry::instance(&plugin, cx)
            .and_then(|instance| instance.try_borrow().ok().map(|i| i.serial()));
        if current != Some(serial) {
            continue;
        }
        if let Err(err) = registry::deliver(&plugin, &event, cx) {
            plugin_log!(plugin, "[plugins] {plugin} failed handling a worker's message: {err}");
        }
        if !told.contains(&plugin) {
            told.push(plugin);
        }
    }
    for plugin in told {
        interests::bump(Change::plugin(plugin), cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_allowed_function_is_defined_and_nothing_else() {
        let engine = wasmtime::Engine::default();
        let mut linker = Linker::<HostState>::new(&engine);
        let mut functions = linker.instance("hal:plugin/host").unwrap();
        for name in ALLOWED {
            assert!(define_allowed(&mut functions, name).unwrap(), "{name} isn't defined");
        }
        assert!(!define_allowed(&mut functions, "threads").unwrap());
        assert!(!define_allowed(&mut functions, "worker-post").unwrap());
    }

    #[test]
    fn a_worker_may_do_only_what_its_plugin_could_when_it_posted() {
        let side = WorkerSide {
            name: "scan".into(),
            owner: 1,
            allowed: vec![crate::textfiles::CAPABILITY],
            started: Instant::now(),
            stop: Arc::default(),
        };
        assert!(side.gate(crate::textfiles::CAPABILITY, "read files").is_ok());
        let refused = side.gate(crate::processes::CAPABILITY, "run processes").unwrap_err();
        assert!(refused.contains("can't ask"), "{refused}");
    }
}
