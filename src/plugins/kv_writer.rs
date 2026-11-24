//! Plugins' storage (`kv-set`) goes to disk from a thread of its own, not
//! the main thread.
//!
//! A plugin's storage was saved after every call that changed it, on the
//! main thread, inside whatever called the plugin (a render, a broadcast).
//! A file write is quick until the disk or the Mac's file checks
//! (Endpoint Security, just after waking) are slow, and then every call
//! waits on it: on 2026-11-24 the window stopped answering for over a
//! minute (T-y0yc). Now a call only hands over a copy ([`queue`]). The
//! writer waits [`SETTLE`] for more, then writes the newest copy of each
//! plugin's storage. A copy that fails stays queued (unless a newer one
//! came) and is tried again after a while, as before.
//!
//! What reads the file first writes the copy queued for it ([`flush`]), so a
//! plugin loading never reads older storage than it saved. Quitting writes
//! them all ([`flush_all`]).
//!
//! The writer holds [`WRITING`] from taking a copy until it's on disk, and so
//! does [`flush`], so an older copy never lands after a newer one.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        LazyLock, Mutex, MutexGuard, PoisonError,
        mpsc::{self, RecvTimeoutError},
    },
    time::{Duration, Instant},
};

use crate::store::Retry;

/// How long the writer waits after a copy comes, for more to come with it.
const SETTLE: Duration = Duration::from_millis(250);
/// How long a copy waits after a failed write before the next try.
const RETRY: Duration = Duration::from_secs(5);

type Kv = BTreeMap<String, String>;

#[derive(Default)]
struct Queue {
    /// The newest unwritten copy of each plugin's storage, by plugin id.
    copies: HashMap<String, Kv>,
    /// Failing plugins: when to try again, and whether an error is news.
    retries: HashMap<String, Retry>,
    writer: Writer,
}

/// The writer thread, by the channel that wakes it.
#[derive(Default)]
enum Writer {
    #[default]
    NotStarted,
    Running(mpsc::Sender<()>),
    /// It couldn't start, or stopped: copies are written where they're queued.
    Gone,
}

static QUEUE: LazyLock<Mutex<Queue>> = LazyLock::new(Mutex::default);
/// Held while a copy is taken off the queue and written (see the module doc).
static WRITING: Mutex<()> = Mutex::new(());

fn queue_lock() -> MutexGuard<'static, Queue> {
    // Every change to the queue is a single map operation: nothing is left
    // half-done by a panic.
    QUEUE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn writing() -> MutexGuard<'static, ()> {
    WRITING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Save `kv` as plugin `plugin_id`'s storage, soon, off this thread. Replaces
/// a copy still waiting.
pub fn queue(plugin_id: &str, kv: Kv) {
    let mut queue = queue_lock();
    queue.copies.insert(plugin_id.to_owned(), kv);
    if matches!(queue.writer, Writer::NotStarted) {
        queue.writer = start();
    }
    if let Writer::Running(wake) = &queue.writer {
        if wake.send(()).is_ok() {
            return;
        }
        // Only a panic ends it.
        log!("[plugins] the storage writer stopped: saving on the main thread");
        queue.writer = Writer::Gone;
    }
    // No writer: write here, as it was before.
    drop(queue);
    write_due(Instant::now());
}

/// The copy of `plugin_id`'s storage waiting to be written, if any: newer
/// than its file.
pub fn queued(plugin_id: &str) -> Option<Kv> {
    queue_lock().copies.get(plugin_id).cloned()
}

/// Write `plugin_id`'s storage now, on this thread: `kv` if given (newer
/// than anything queued, which it replaces), else the copy queued for it.
/// Waits for a write of it already under way.
pub fn flush(plugin_id: &str, kv: Option<&Kv>) -> anyhow::Result<()> {
    let _writing = writing();
    let queued = queue_lock().copies.remove(plugin_id);
    let Some(kv) = kv.or(queued.as_ref()) else {
        return Ok(());
    };
    let written = super::config::save_kv(plugin_id, kv);
    let mut queue = queue_lock();
    match &written {
        Ok(()) => {
            queue.retries.remove(plugin_id);
        }
        // Keep it for the writer to try again.
        Err(_) => {
            queue.copies.entry(plugin_id.to_owned()).or_insert_with(|| kv.clone());
        }
    }
    written
}

/// Write every queued copy now, on this thread (at quit).
pub fn flush_all() {
    let ids: Vec<String> = queue_lock().copies.keys().cloned().collect();
    for id in ids {
        if let Err(err) = flush(&id, None) {
            plugin_log!(id, "[plugins] couldn't save its storage: {err:#}");
        }
    }
}

fn start() -> Writer {
    let (tx, rx) = mpsc::channel();
    match std::thread::Builder::new().name("plugin-storage".into()).spawn(move || run(&rx)) {
        Ok(_) => Writer::Running(tx),
        Err(err) => {
            log!("[plugins] couldn't start the storage writer, saving on the main thread: {err}");
            Writer::Gone
        }
    }
}

/// The writer: wake on a copy (or when a failed one is due), let more come,
/// write what's due.
fn run(rx: &mpsc::Receiver<()>) {
    loop {
        let woke = match next_retry() {
            Some(wait) => rx.recv_timeout(wait),
            None => rx.recv().map_err(|mpsc::RecvError| RecvTimeoutError::Disconnected),
        };
        if woke == Err(RecvTimeoutError::Disconnected) {
            return;
        }
        std::thread::sleep(SETTLE);
        // The wake-ups that came while it waited are for copies it's about to write.
        while rx.try_recv().is_ok() {}
        write_due(Instant::now());
    }
}

/// How long until the soonest failed copy may be tried again; `None` if
/// none failed.
fn next_retry() -> Option<Duration> {
    let queue = queue_lock();
    let now = Instant::now();
    queue
        .copies
        .keys()
        .filter_map(|id| queue.retries.get(id))
        .map(|retry| retry.until_due(now))
        .min()
}

/// Write each queued copy whose plugin isn't waiting out a failure.
fn write_due(now: Instant) {
    let _writing = writing();
    let due: Vec<(String, Kv)> = {
        let mut queue = queue_lock();
        let ids: Vec<String> = queue
            .copies
            .keys()
            .filter(|id| queue.retries.get(*id).is_none_or(|r| r.due(now)))
            .cloned()
            .collect();
        ids.into_iter().filter_map(|id| queue.copies.remove_entry(&id)).collect()
    };
    for (id, kv) in due {
        match super::config::save_kv(&id, &kv) {
            Ok(()) => {
                let was_failing = queue_lock().retries.remove(&id).is_some();
                if was_failing {
                    plugin_log!(id, "[plugins] saved its storage again");
                }
            }
            Err(err) => {
                let cause = err.root_cause().to_string();
                let news = {
                    let mut queue = queue_lock();
                    // Unless a newer copy came meanwhile: that one's tried instead.
                    queue.copies.entry(id.clone()).or_insert(kv);
                    let retry = queue.retries.entry(id.clone()).or_insert(Retry::new(RETRY, RETRY));
                    retry.failed(&cause, Instant::now())
                };
                if news {
                    plugin_log!(id, "[plugins] couldn't save its storage (trying again): {err:#}");
                }
            }
        }
    }
}
