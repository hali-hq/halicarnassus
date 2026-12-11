//! Plugins' storage (`kv-set`) goes to disk from a thread of its own, not
//! the main thread.
//!
//! A plugin's storage was saved after every call that changed it, on the
//! main thread, inside whatever called the plugin (a render, a broadcast).
//! A file write is quick until the disk or the Mac's file checks
//! (Endpoint Security, just after waking) are slow, and then every call
//! waits on it: on 2026-11-24 the window stopped answering for over a
//! minute (T-y0yc). Now a call only hands over a copy ([`queue_committing`]). The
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
//!
//! # Commits (`kv-commit`)
//!
//! A plugin that must know its storage is on disk before it does something
//! it can't undo (spending a reset credit) commits it: its copy goes in with
//! the plugin's `on-saved` action ([`queue_committing`]). Copies are
//! numbered, and a commit is answered by the first write of its copy or a
//! newer one: every commit made before that write, however many. A copy
//! with commits waiting is written durably (`store::write_durable`: synced,
//! renamed, its folder synced), and only by the writer thread: a flush on
//! the main thread (unload, reload, quit) writes without syncing and leaves
//! its commits for the writer, which writes that copy again.
//!
//! The answer is kept ([`answer`]) and the plugin is sent `on-saved` on the
//! main thread ([`init`]), whether the write worked or not: it reads which
//! with `kv-commit-result`. A failed write answers its commits with the
//! error; the writer still tries the copy again, but those commits stay
//! failed. Committing an action again forgets its earlier answer and
//! replaces its earlier commit still waiting, so an answer is always the
//! latest commit's. Answers live in memory only: after a restart, or once
//! [`ANSWERS_KEPT`] newer ones came, an old commit reads as unanswered for
//! good, and the plugin commits again.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        LazyLock, Mutex, MutexGuard, PoisonError,
        mpsc::{self, RecvTimeoutError},
    },
    time::{Duration, Instant},
};

use futures::{StreamExt as _, channel::mpsc as async_mpsc};
use gpui::App;

use crate::{
    plugins::{
        interests::{self, Change},
        registry,
        runtime::t,
    },
    store::Retry,
};

/// How long the writer waits after a copy comes, for more to come with it.
const SETTLE: Duration = Duration::from_millis(250);
/// How long a copy waits after a failed write before the next try.
const RETRY: Duration = Duration::from_secs(5);
/// Answers kept per plugin, for `kv-commit-result` (a plugin reloaded before
/// its answer came asks again).
const ANSWERS_KEPT: usize = 32;

type Kv = super::config::KvMap;
use super::config::KvDirty;

/// How a commit went: written, or why not.
pub type Answer = Result<(), String>;

/// A copy of a plugin's storage, numbered in the order copies were made.
struct Copy {
    seq: u64,
    kv: Kv,
    dirty: KvDirty,
}

#[derive(Default)]
struct Queue {
    /// The newest unwritten copy of each plugin's storage, by plugin id.
    copies: HashMap<String, Copy>,
    /// Failing plugins: when to try again, and whether an error is news.
    retries: HashMap<String, Retry>,
    writer: Writer,
    /// The last copy number given out (for any plugin).
    seq: u64,
    /// Commits waiting for a write, by plugin id: the number of the copy
    /// that covers each, and its `on-saved` action.
    waiting: HashMap<String, Vec<(u64, String)>>,
    /// Commits answered, by plugin id, oldest first: (`on-saved`, answer).
    answers: HashMap<String, VecDeque<(String, Answer)>>,
}

impl Queue {
    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    /// Wait for copy `seq` to answer `commits`. A commit of the same action
    /// still waiting is replaced, and an answer it had is forgotten: the
    /// newer commit is the one answered.
    fn wait(&mut self, plugin_id: &str, seq: u64, commits: Vec<String>) {
        if commits.is_empty() {
            return;
        }
        if let Some(answers) = self.answers.get_mut(plugin_id) {
            answers.retain(|(a, _)| !commits.contains(a));
        }
        let waiting = self.waiting.entry(plugin_id.to_owned()).or_default();
        waiting.retain(|(_, a)| !commits.contains(a));
        waiting.extend(commits.into_iter().map(|action| (seq, action)));
    }

    /// Commits of `plugin_id`'s are waiting for copy `seq` (or an older one).
    fn awaits(&self, plugin_id: &str, seq: u64) -> bool {
        self.waiting.get(plugin_id).is_some_and(|w| w.iter().any(|(s, _)| *s <= seq))
    }

    /// Wake the writer for a new copy. `false`: there's no writer, so the
    /// caller writes it.
    fn wake(&mut self) -> bool {
        if matches!(self.writer, Writer::NotStarted) {
            self.writer = start();
        }
        if let Writer::Running(wake) = &self.writer {
            if wake.send(()).is_ok() {
                return true;
            }
            // Only a panic ends it.
            log!("[plugins] the storage writer stopped: saving on the main thread");
            self.writer = Writer::Gone;
        }
        false
    }

    /// Answer `plugin_id`'s commits that copy `seq` covers. Returns the
    /// actions to send it.
    fn settle(&mut self, plugin_id: &str, seq: u64, answer: &Answer) -> Vec<String> {
        let Some(waiting) = self.waiting.get_mut(plugin_id) else { return Vec::new() };
        let (done, still): (Vec<_>, Vec<_>) = waiting.drain(..).partition(|(s, _)| *s <= seq);
        *waiting = still;
        if waiting.is_empty() {
            self.waiting.remove(plugin_id);
        }
        let actions: Vec<String> = done.into_iter().map(|(_, action)| action).collect();
        for action in &actions {
            self.record(plugin_id, action, answer.clone());
        }
        actions
    }

    /// Keep `answer` for `kv-commit-result`, replacing an older one for the
    /// same action.
    fn record(&mut self, plugin_id: &str, action: &str, answer: Answer) {
        let answers = self.answers.entry(plugin_id.to_owned()).or_default();
        answers.retain(|(a, _)| a != action);
        answers.push_back((action.to_owned(), answer));
        while answers.len() > ANSWERS_KEPT {
            answers.pop_front();
        }
    }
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
/// Where answered commits go to be sent to their plugins ([`init`]).
static ANSWERED: Mutex<Option<async_mpsc::UnboundedSender<(String, String)>>> = Mutex::new(None);

fn queue_lock() -> MutexGuard<'static, Queue> {
    // Every change to the queue is a single map operation: nothing is left
    // half-done by a panic.
    QUEUE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn writing() -> MutexGuard<'static, ()> {
    WRITING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Start sending plugins their `on-saved` actions, on the main thread. Call
/// once at startup.
pub fn init(cx: &mut App) {
    let (tx, mut rx) = async_mpsc::unbounded::<(String, String)>();
    *ANSWERED.lock().unwrap_or_else(PoisonError::into_inner) = Some(tx);
    cx.spawn(async move |cx| {
        while let Some(first) = rx.next().await {
            let mut answered = vec![first];
            while let Ok(next) = rx.try_recv() {
                answered.push(next);
            }
            cx.update(|cx| deliver(answered, cx));
        }
    })
    .detach();
}

/// Send each plugin its answered commits' actions.
fn deliver(answered: Vec<(String, String)>, cx: &mut App) {
    let mut told = HashSet::new();
    for (plugin, action) in answered {
        let event = t::UiEvent::Action(action);
        // A plugin that isn't loaded (or crashed) misses it, and asks with
        // `kv-commit-result` once it's back. A trap shows where its panel is.
        if let Err(err) = registry::call(&plugin, cx, |p, s| p.call_handle(s, None, &event)) {
            plugin_log!(plugin, "[plugins] couldn't tell it its storage was saved: {err}");
        }
        told.insert(plugin);
    }
    for plugin in told {
        interests::bump(Change::plugin(plugin), cx);
    }
}

/// Tell the main thread about answered commits (after the queue's lock is
/// released). Without [`init`] (unit tests) they're only kept.
fn send(plugin_id: &str, actions: Vec<String>) {
    let sender = ANSWERED.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let Some(tx) = sender else { return };
    for action in actions {
        // Gone only when the app is: nobody's left to tell.
        if tx.unbounded_send((plugin_id.to_owned(), action)).is_err() {
            return;
        }
    }
}

/// Save `kv` as plugin `plugin_id`'s storage, soon, off this thread. Replaces
/// a copy still waiting. Only tests queue without commits now.
#[cfg(test)]
pub fn queue(plugin_id: &str, kv: Kv) {
    queue_committing(plugin_id, kv, KvDirty::ALL, Vec::new());
}

/// Queue `kv` like `queue`, and answer `commits` (their `on-saved` actions) once this copy
/// or a newer one is written. Only the partitions marked in `dirty` are written.
pub fn queue_committing(plugin_id: &str, kv: Kv, dirty: KvDirty, commits: Vec<String>) {
    let mut queue = queue_lock();
    let seq = queue.next_seq();
    let mut merged_dirty = dirty;
    if let Some(prev) = queue.copies.get(plugin_id) {
        merged_dirty.merge(prev.dirty);
    }
    queue.copies.insert(plugin_id.to_owned(), Copy { seq, kv, dirty: merged_dirty });
    queue.wait(plugin_id, seq, commits);
    if queue.wake() {
        return;
    }
    // No writer: write here, as it was before.
    drop(queue);
    write_due(Instant::now(), false);
}

/// Forget the answer to a commit of `on_saved`: it's being committed again,
/// and reads as unanswered until that's answered.
pub fn forget(plugin_id: &str, on_saved: &str) {
    if let Some(answers) = queue_lock().answers.get_mut(plugin_id) {
        answers.retain(|(a, _)| a != on_saved);
    }
}

/// Answer `commits` with `why` at once: nothing of theirs will be written
/// (an instance whose storage isn't its plugin's, or one going away).
pub fn refuse(plugin_id: &str, commits: Vec<String>, why: &str) {
    if commits.is_empty() {
        return;
    }
    let mut queue = queue_lock();
    for action in &commits {
        queue.record(plugin_id, action, Err(why.to_owned()));
    }
    drop(queue);
    send(plugin_id, commits);
}

/// How the commit with action `on_saved` went, if it's been answered (and
/// not forgotten: the last [`ANSWERS_KEPT`] are kept per plugin).
pub fn answer(plugin_id: &str, on_saved: &str) -> Option<Answer> {
    queue_lock()
        .answers
        .get(plugin_id)?
        .iter()
        .rev()
        .find(|(a, _)| a == on_saved)
        .map(|(_, answer)| answer.clone())
}

/// The copy of `plugin_id`'s storage waiting to be written, if any: newer
/// than its file.
pub fn queued(plugin_id: &str) -> Option<Kv> {
    queue_lock().copies.get(plugin_id).map(|copy| copy.kv.clone())
}

/// Write `plugin_id`'s storage now, on this thread: `kv` if given (newer
/// than anything queued, which it replaces), else the copy queued for it.
/// Waits for a write of it already under way. Commits waiting on it aren't
/// answered here (this may be the main thread, which mustn't sync): the
/// copy goes back to the writer, which writes it durably and answers them.
pub fn flush(plugin_id: &str, kv: Option<&Kv>) -> anyhow::Result<()> {
    let dirty = if kv.is_some() { KvDirty::ALL } else { KvDirty::NONE };
    flush_inner(plugin_id, kv, dirty, Vec::new()).map_err(|(_, err)| err)
}

/// [`flush`] `kv`'s `dirty` partitions, which `commits` wait for. On error,
/// returns the partitions still unsaved.
pub fn flush_committing(
    plugin_id: &str,
    kv: &Kv,
    dirty: KvDirty,
    commits: Vec<String>,
) -> Result<(), (KvDirty, anyhow::Error)> {
    flush_inner(plugin_id, Some(kv), dirty, commits)
}

fn flush_inner(
    plugin_id: &str,
    kv: Option<&Kv>,
    dirty: KvDirty,
    commits: Vec<String>,
) -> Result<(), (KvDirty, anyhow::Error)> {
    let _writing = writing();
    let (queued, seq) = {
        let mut queue = queue_lock();
        let queued = queue.copies.remove(plugin_id);
        let seq = match (kv, &queued) {
            (Some(_), _) => queue.next_seq(),
            (None, Some(copy)) => copy.seq,
            (None, None) => return Ok(()),
        };
        queue.wait(plugin_id, seq, commits);
        drop(queue);
        (queued, seq)
    };
    let mut to_write = dirty;
    if let Some(prev) = &queued {
        to_write.merge(prev.dirty);
    }
    let Some(kv) = kv.or_else(|| queued.as_ref().map(|copy| &copy.kv)) else { return Ok(()) };
    let written = super::config::save_kv_parts(plugin_id, kv, to_write, false);
    let mut queue = queue_lock();
    let requeue_dirty = match &written {
        Ok(()) => {
            queue.retries.remove(plugin_id);
            if queue.awaits(plugin_id, seq) {
                let mut requeue = to_write;
                requeue.main = true;
                requeue
            } else {
                KvDirty::NONE
            }
        }
        Err((remaining, _)) => *remaining,
    };
    // Kept for the writer: to try again, or to write durably for commits.
    if written.is_err() || queue.awaits(plugin_id, seq) {
        queue
            .copies
            .entry(plugin_id.to_owned())
            .and_modify(|newer| newer.dirty.merge(requeue_dirty))
            .or_insert_with(|| Copy { seq, kv: kv.clone(), dirty: requeue_dirty });
        if !queue.wake() {
            // No writer: nothing will sync it.
            let why = "The storage writer stopped, so it couldn't be synced to disk.".to_owned();
            let actions = queue.settle(plugin_id, seq, &Err(why));
            drop(queue);
            send(plugin_id, actions);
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
        write_due(Instant::now(), true);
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

/// Write each queued copy whose plugin isn't waiting out a failure. Copies
/// with commits waiting are written durably `on_writer` (the writer thread);
/// elsewhere (no writer) they're written plainly and the commits refused.
fn write_due(now: Instant, on_writer: bool) {
    let _writing = writing();
    let due: Vec<(String, Copy, bool)> = {
        let mut queue = queue_lock();
        #[expect(
            clippy::needless_collect,
            reason = "the ids are taken first: `copies` is removed from while going through them"
        )]
        let ids: Vec<String> = queue
            .copies
            .keys()
            .filter(|id| queue.retries.get(*id).is_none_or(|r| r.due(now)))
            .cloned()
            .collect();
        ids.into_iter()
            .filter_map(|id| {
                let copy = queue.copies.remove(&id)?;
                let committed = queue.awaits(&id, copy.seq);
                Some((id, copy, committed))
            })
            .collect()
    };
    for (id, copy, committed) in due {
        let durable = committed && on_writer;
        let mut to_write = copy.dirty;
        if committed {
            to_write.main = true;
        }
        let written = super::config::save_kv_parts(&id, &copy.kv, to_write, durable);
        let mut queue = queue_lock();
        let actions = match written {
            Ok(()) => {
                let was_failing = queue.retries.remove(&id).is_some();
                let answer = if durable || !committed {
                    Ok(())
                } else {
                    Err("The storage writer stopped, so it couldn't be synced to disk.".to_owned())
                };
                let actions = queue.settle(&id, copy.seq, &answer);
                drop(queue);
                if was_failing {
                    plugin_log!(id, "[plugins] saved its storage again");
                }
                actions
            }
            Err((remaining, err)) => {
                let cause = err.root_cause().to_string();
                let actions = queue.settle(&id, copy.seq, &Err(format!("{err:#}")));
                // Unless a newer copy came meanwhile: merge `remaining` into it so
                // no failed partition is dropped.
                let seq = copy.seq;
                queue
                    .copies
                    .entry(id.clone())
                    .and_modify(|newer| newer.dirty.merge(remaining))
                    .or_insert(Copy { seq, kv: copy.kv, dirty: remaining });
                let retry = queue.retries.entry(id.clone()).or_insert(Retry::new(RETRY, RETRY));
                let news = retry.failed(&cause, Instant::now());
                drop(queue);
                if news {
                    plugin_log!(id, "[plugins] couldn't save its storage (trying again): {err:#}");
                }
                actions
            }
        };
        send(&id, actions);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kv(pairs: &[(&str, &str)]) -> Kv {
        super::super::config::KvMap::new(
            pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(),
        )
    }

    fn commits(actions: &[&str]) -> Vec<String> {
        actions.iter().map(|a| (*a).to_owned()).collect()
    }

    /// A plugin id no other test uses, so tests can run side by side.
    fn plugin(name: &str) -> String {
        format!("test.kv-writer.{name}")
    }

    /// The answer to `action`, once the writer thread gives one (60 s at
    /// most). One writer syncs every plugin's copies in turn: on a loaded
    /// machine each sync can take seconds, and an answer 15 s.
    fn answered(id: &str, action: &str) -> Option<Answer> {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            match answer(id, action) {
                Some(answer) => return Some(answer),
                None if Instant::now() > deadline => return None,
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    fn kv_file(id: &str) -> std::path::PathBuf {
        super::super::config::kv_path(id)
    }

    fn kv_cache_file(id: &str) -> std::path::PathBuf {
        super::super::config::kv_cache_path(id)
    }

    #[test]
    fn a_commit_is_answered_once_its_copy_is_on_disk() {
        let id = plugin("one");
        queue_committing(&id, kv(&[("attempt", "a1")]), KvDirty::MAIN, commits(&["saved:a1"]));
        assert_eq!(answered(&id, "saved:a1"), Some(Ok(())));
        assert_eq!(super::super::config::load_kv(&id), kv(&[("attempt", "a1")]));
    }

    #[test]
    fn several_commits_before_one_write_are_all_answered() {
        let id = plugin("several");
        let _writing = writing();
        queue_committing(&id, kv(&[("a", "1")]), KvDirty::MAIN, commits(&["first"]));
        queue_committing(&id, kv(&[("a", "2")]), KvDirty::MAIN, commits(&["second", "third"]));
        // A plain save after them is newer, so it covers them too.
        queue(&id, kv(&[("a", "3")]));
        drop(_writing);
        for action in ["first", "second", "third"] {
            assert_eq!(answered(&id, action), Some(Ok(())), "{action}");
        }
        assert_eq!(super::super::config::load_kv(&id), kv(&[("a", "3")]));
    }

    #[test]
    fn a_main_thread_flush_leaves_commits_to_the_writer() {
        let id = plugin("flush");
        flush_committing(&id, &kv(&[("a", "1")]), KvDirty::MAIN, commits(&["saved"])).unwrap();
        // Written (plainly) at once, then synced and answered by the writer.
        assert_eq!(super::super::config::load_kv(&id), kv(&[("a", "1")]));
        assert_eq!(answered(&id, "saved"), Some(Ok(())));
    }

    #[test]
    fn only_the_copy_written_answers_its_commits() {
        let id = plugin("older");
        // An older copy is taken for writing while a newer commit waits:
        // the older write answers the older commit only.
        let mut queue = queue_lock();
        let older = queue.next_seq();
        let newer = queue.next_seq();
        queue.wait(&id, older, commits(&["older"]));
        queue.wait(&id, newer, commits(&["newer"]));
        assert_eq!(queue.settle(&id, older, &Ok(())), ["older"]);
        assert!(queue.awaits(&id, newer));
        drop(queue);
        assert_eq!(answer(&id, "older"), Some(Ok(())));
        assert_eq!(answer(&id, "newer"), None);
    }

    #[test]
    fn committing_an_action_again_replaces_the_earlier_commit() {
        let id = plugin("again");
        queue_committing(&id, kv(&[("a", "1")]), KvDirty::MAIN, commits(&["saved"]));
        assert_eq!(answered(&id, "saved"), Some(Ok(())));
        // The host forgets the answer when the plugin commits again …
        forget(&id, "saved");
        assert_eq!(answer(&id, "saved"), None);
        // … and a commit still waiting under the same action is replaced:
        // the older copy's write doesn't answer the newer commit.
        let mut queue = queue_lock();
        let older = queue.next_seq();
        queue.wait(&id, older, commits(&["saved"]));
        let newer = queue.next_seq();
        queue.wait(&id, newer, commits(&["saved"]));
        assert!(queue.settle(&id, older, &Ok(())).is_empty());
        assert_eq!(queue.settle(&id, newer, &Ok(())), ["saved"]);
    }

    #[test]
    fn a_failed_write_answers_with_the_error() {
        let id = plugin("fails");
        // Its file's place is taken by a folder, so writing it fails.
        let path = kv_file(&id);
        std::fs::create_dir_all(path.join("in-the-way")).unwrap();
        queue_committing(&id, kv(&[("a", "1")]), KvDirty::MAIN, commits(&["saved:1"]));
        assert!(matches!(answered(&id, "saved:1"), Some(Err(why)) if !why.is_empty()));
        // The copy stays queued for the writer to try again. Looked at while
        // no write is under way: a retry takes it off the queue while it tries.
        let writing = writing();
        assert_eq!(queued(&id), Some(kv(&[("a", "1")])));
        std::fs::remove_dir_all(&path).unwrap();
        drop(writing);
        flush(&id, None).unwrap();
        // A later write doesn't turn the failed commit into a success.
        assert!(matches!(answer(&id, "saved:1"), Some(Err(_))));
        // A new commit is answered by its own write.
        queue_committing(&id, kv(&[("a", "1")]), KvDirty::MAIN, commits(&["saved:2"]));
        assert_eq!(answered(&id, "saved:2"), Some(Ok(())));
    }

    #[test]
    fn refused_commits_are_answered_at_once() {
        let id = plugin("refused");
        refuse(&id, commits(&["saved"]), "It was unloaded first.");
        assert_eq!(answer(&id, "saved"), Some(Err("It was unloaded first.".into())));
        assert_eq!(answer(&id, "other"), None);
    }

    #[test]
    fn answers_are_kept_for_a_while() {
        let id = plugin("kept");
        let actions: Vec<String> = (0..ANSWERS_KEPT + 3).map(|n| format!("saved:{n}")).collect();
        refuse(&id, actions, "no");
        assert_eq!(answer(&id, "saved:0"), None, "the oldest are forgotten");
        assert!(answer(&id, &format!("saved:{}", ANSWERS_KEPT + 2)).is_some());
    }

    #[test]
    fn durable_writes_replace_the_file() {
        let path = kv_file(&plugin("durable"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        crate::store::write_durable(&path, b"{}").unwrap();
        crate::store::write_durable(&path, b"{\"a\": \"1\"}").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"a\": \"1\"}");
    }

    #[test]
    fn answers_are_delivered_on_the_main_thread() {
        let app = gpui::TestAppContext::single();
        let id = plugin("deliver");
        app.update(|cx| {
            cx.set_global(super::super::config::UiConfig::default());
            cx.set_global(super::super::registry::tests::registry(Vec::new()));
            init(cx);
        });
        let after = crate::log::last_seq();
        refuse(&id, commits(&["saved"]), "no");
        app.run_until_parked();
        // It isn't loaded, so delivering it is logged against it.
        let lines = crate::log::lines(Some(&id), after, 100);
        assert!(lines.iter().any(|l| l.text.contains("couldn't tell it")), "{}", lines.len());
    }

    #[test]
    fn queued_snapshot_shares_arc_and_concurrent_write_copies_on_write() {
        let id = plugin("cow");
        let _writing = writing();

        let mut live = kv(&[("k", "v1")]);
        queue_committing(&id, live.clone(), KvDirty::MAIN, Vec::new());

        let snapshot1 = queued(&id).expect("first snapshot queued");
        assert!(snapshot1.ptr_eq(&live), "queueing shares the Arc without deep-cloning");
        assert_eq!(snapshot1.get("k").map(String::as_str), Some("v1"));

        // Mutating live while kv_writer holds snapshot1 triggers copy-on-write,
        // leaving snapshot1 intact.
        live.insert("k".into(), "v2".into());
        assert!(!snapshot1.ptr_eq(&live));
        assert_eq!(snapshot1.get("k").map(String::as_str), Some("v1"));
        assert_eq!(live.get("k").map(String::as_str), Some("v2"));

        // Queueing the new snapshot persists v2 on disk cleanly.
        queue_committing(&id, live.clone(), KvDirty::MAIN, commits(&["saved:v2"]));
        drop(_writing);
        assert_eq!(answered(&id, "saved:v2"), Some(Ok(())));
        assert_eq!(super::super::config::load_kv(&id), kv(&[("k", "v2")]));
    }

    fn remove_if_exists(path: &std::path::Path) {
        if let Err(err) = std::fs::remove_file(path) {
            assert_eq!(
                err.kind(),
                std::io::ErrorKind::NotFound,
                "remove {}: {err}",
                path.display()
            );
        }
    }

    fn measure_single_file_writes(
        live: &Kv,
        path: &std::path::Path,
        count: usize,
    ) -> (u64, Duration) {
        let mut combined: std::collections::BTreeMap<String, String> = live
            .main()
            .iter()
            .chain(live.cache().iter())
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let pad = "o".repeat(4090);
        let start = Instant::now();
        let mut total_bytes: u64 = 0;
        for i in 0..count {
            combined.insert("issue-ops".into(), format!("{pad}{i:06}"));
            let bytes = serde_json::to_vec_pretty(&combined).unwrap();
            crate::store::write_atomic(path, &bytes).unwrap();
            total_bytes += std::fs::metadata(path).unwrap().len();
        }
        let elapsed = start.elapsed();
        remove_if_exists(path);
        (total_bytes, elapsed)
    }

    #[test]
    fn split_cache_keys_avoid_rewriting_cache_file_on_main_writes_and_reload_cold() {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;

        let id = plugin("split-cache-perf");
        let main_path = kv_file(&id);
        let cache_path = kv_cache_file(&id);
        remove_if_exists(&main_path);
        remove_if_exists(&cache_path);

        // Populate ~1.4 MB of `cache:pr:*` keys (20 × 70 KB) plus ~5 KB of
        // `issue-ops` / `issue-claims`.
        let mut live = Kv::default();
        let pr_payload = "x".repeat(70 * 1024);
        for i in 1..=20 {
            live.insert(format!("cache:pr:example-org/example-app#{i}"), pr_payload.clone());
        }
        live.insert(
            "cache:pr-index".into(),
            (1..=20).map(|i| format!("example-org/example-app#{i}")).collect::<Vec<_>>().join("\n"),
        );
        live.insert("issue-claims".into(), "c".repeat(1024));
        live.insert("issue-ops".into(), "o".repeat(4096));

        // Initial flush writes both `<safe>.json` (~5 KB) and `<safe>.cache.json` (~1.4 MB).
        flush_committing(&id, &live, KvDirty::ALL, Vec::new()).unwrap();
        let main_meta0 = std::fs::metadata(&main_path).unwrap();
        let cache_meta0 = std::fs::metadata(&cache_path).unwrap();
        assert!(
            main_meta0.len() < 16 * 1024,
            "main file should be ~5 KB, got {}",
            main_meta0.len()
        );
        assert!(
            cache_meta0.len() > 1_300_000,
            "cache file should be ~1.4 MB, got {}",
            cache_meta0.len()
        );
        let cache_mtime0 = cache_meta0.modified().unwrap();
        #[cfg(unix)]
        let cache_ino0 = cache_meta0.ino();

        // Measure single-file baseline vs split-file `kv_writer` across 20 `issue-ops` saves.
        let (before_total_bytes, before_elapsed) =
            measure_single_file_writes(&live, &main_path.with_extension("combined.json"), 20);
        let pad = "o".repeat(4090);
        let after_start = Instant::now();
        let mut total_main_bytes: u64 = 0;
        let mut cache_writes: usize = 0;
        for i in 0..20 {
            live.insert("issue-ops".into(), format!("{pad}{i:06}"));
            flush_committing(&id, &live, KvDirty::MAIN, Vec::new()).unwrap();
            total_main_bytes += std::fs::metadata(&main_path).unwrap().len();
            let cache_meta = std::fs::metadata(&cache_path).unwrap();
            #[cfg(unix)]
            let cache_changed =
                cache_meta.ino() != cache_ino0 || cache_meta.modified().unwrap() != cache_mtime0;
            #[cfg(not(unix))]
            let cache_changed = cache_meta.modified().unwrap() != cache_mtime0;
            if cache_changed {
                cache_writes += 1;
            }
        }
        let after_elapsed = after_start.elapsed();
        println!(
            "[perf #648] 20 issue-ops saves: before(single-file)={before_total_bytes} B ({:.2} ms), after(split)={total_main_bytes} B ({:.2} ms), main_file={} B, cache_file={} B, cache_writes={cache_writes}",
            before_elapsed.as_secs_f64() * 1000.0,
            after_elapsed.as_secs_f64() * 1000.0,
            std::fs::metadata(&main_path).unwrap().len(),
            cache_meta0.len(),
        );
        assert_eq!(cache_writes, 0, "main writes must not rewrite .cache.json");
        assert!(
            total_main_bytes < 200 * 1024,
            "20 main writes should total ~100 KB, got {total_main_bytes} B"
        );
        assert!(before_total_bytes > 25 * 1024 * 1024, "20 single-file writes should exceed 25 MB");

        // Durable `kv_commit` for a main write must also leave `.cache.json` untouched.
        live.insert("issue-ops".into(), "o".repeat(4096));
        queue_committing(&id, live.clone(), KvDirty::MAIN, commits(&["saved:op"]));
        assert_eq!(answered(&id, "saved:op"), Some(Ok(())));
        let cache_meta_after_commit = std::fs::metadata(&cache_path).unwrap();
        assert_eq!(cache_meta_after_commit.modified().unwrap(), cache_mtime0);
        #[cfg(unix)]
        assert_eq!(cache_meta_after_commit.ino(), cache_ino0);

        // Writing a `cache:pr:*` key rewrites `<safe>.cache.json` and touches `<safe>.json` 0 times.
        let main_meta_before = std::fs::metadata(&main_path).unwrap();
        live.insert("cache:pr:example-org/example-app#20".into(), "y".repeat(70 * 1024));
        flush_committing(&id, &live, KvDirty::CACHE, Vec::new()).unwrap();
        let main_meta_after = std::fs::metadata(&main_path).unwrap();
        assert_eq!(main_meta_after.modified().unwrap(), main_meta_before.modified().unwrap());
        #[cfg(unix)]
        assert_eq!(main_meta_after.ino(), main_meta_before.ino());

        // Cold reload (`load_kv`) restores both `issue-ops` and all 20 `cache:pr:*` keys.
        let reloaded = super::super::config::load_kv(&id);
        assert_eq!(reloaded.cache().len(), 21);
        assert_eq!(reloaded, live);
    }

    #[test]
    fn corrupt_cache_file_is_set_aside_without_losing_main_kv() {
        let id = plugin("corrupt-cache");
        let main_path = kv_file(&id);
        let cache_path = kv_cache_file(&id);
        remove_if_exists(&main_path);
        remove_if_exists(&cache_path);

        let initial = kv(&[
            ("issue-ops", "{\"ops\":[\"op1\"]}"),
            ("issue-claims", "{\"648\":\"thread-1\"}"),
            ("cache:pr:example-org/example-app#1", "1\n{}"),
        ]);
        flush_committing(&id, &initial, KvDirty::ALL, Vec::new()).unwrap();

        // Corrupt `.cache.json` while leaving `<safe>.json` valid.
        std::fs::write(&cache_path, b"{not valid json").unwrap();

        let loaded = super::super::config::load_kv(&id);
        assert_eq!(loaded.get("issue-ops").map(String::as_str), Some("{\"ops\":[\"op1\"]}"));
        assert_eq!(loaded.get("issue-claims").map(String::as_str), Some("{\"648\":\"thread-1\"}"));
        assert!(loaded.cache().is_empty(), "corrupt cache should fall back to empty");

        // A `.corrupt-*` sidecar copy of the corrupt cache file was created.
        let dir = cache_path.parent().unwrap();
        let cache_name = cache_path.file_name().unwrap().to_string_lossy().into_owned();
        let has_aside = std::fs::read_dir(dir).unwrap().flatten().any(|e| {
            e.file_name().to_string_lossy().starts_with(&format!("{cache_name}.corrupt-"))
        });
        assert!(has_aside, "corrupt cache file should be copied aside");
    }

    #[test]
    fn coalesced_main_and_cache_writes_merge_dirty_flags() {
        let id = plugin("coalesce-dirty");
        let main_path = kv_file(&id);
        let cache_path = kv_cache_file(&id);
        remove_if_exists(&main_path);
        remove_if_exists(&cache_path);

        let _writing = writing();
        let mut live = kv(&[("k", "v1"), ("cache:a", "c1")]);
        queue_committing(&id, live.clone(), KvDirty::CACHE, Vec::new());
        live.insert("k".into(), "v2".into());
        queue_committing(&id, live.clone(), KvDirty::MAIN, commits(&["saved:both"]));
        drop(_writing);

        assert_eq!(answered(&id, "saved:both"), Some(Ok(())));
        let loaded = super::super::config::load_kv(&id);
        assert_eq!(loaded.get("k").map(String::as_str), Some("v2"));
        assert_eq!(loaded.get("cache:a").map(String::as_str), Some("c1"));
    }

    #[test]
    fn clearing_all_cache_keys_removes_cache_file() {
        let id = plugin("clear-cache");
        let cache_path = kv_cache_file(&id);
        let mut live = kv(&[("k", "v1"), ("cache:a", "c1")]);
        flush_committing(&id, &live, KvDirty::ALL, Vec::new()).unwrap();
        assert!(cache_path.exists());

        live.remove("cache:a");
        flush_committing(&id, &live, KvDirty::CACHE, Vec::new()).unwrap();
        assert!(!cache_path.exists(), "empty cache partition removes .cache.json");
        assert_eq!(super::super::config::load_kv(&id), kv(&[("k", "v1")]));
    }

    #[test]
    fn partial_cache_failure_preserves_cache_dirty_across_newer_main_write() {
        let id = plugin("partial-cache-fail");
        let main_path = kv_file(&id);
        let cache_path = kv_cache_file(&id);
        remove_if_exists(&main_path);
        if cache_path.is_dir() {
            std::fs::remove_dir_all(&cache_path).unwrap();
        } else {
            remove_if_exists(&cache_path);
        }

        // Block `.cache.json` with a directory so writing `main` succeeds while
        // writing `cache` fails.
        std::fs::create_dir_all(cache_path.join("in-the-way")).unwrap();

        let initial = kv(&[("issue-ops", "op1"), ("cache:pr:example-org/example-app#1", "v1")]);
        queue_committing(&id, initial, KvDirty::ALL, commits(&["saved:partial"]));
        assert!(matches!(answered(&id, "saved:partial"), Some(Err(why)) if !why.is_empty()));

        // `<safe>.json` succeeded while the requeued copy kept only `cache` dirty.
        assert!(main_path.exists(), "main file should have been written before cache failed");
        let writing = writing();
        let pending_dirty =
            queue_lock().copies.get(&id).expect("failed cache copy stays queued").dirty;
        assert_eq!(pending_dirty, KvDirty::CACHE);

        // A newer MAIN-only write merges with the queued CACHE dirty flag.
        let updated = kv(&[("issue-ops", "op2"), ("cache:pr:example-org/example-app#1", "v1")]);
        queue_committing(&id, updated, KvDirty::MAIN, Vec::new());
        let merged_dirty = queue_lock().copies.get(&id).expect("merged copy stays queued").dirty;
        assert_eq!(merged_dirty, KvDirty::ALL);

        // Remove the blocking directory and flush: both partitions persist cleanly.
        std::fs::remove_dir_all(&cache_path).unwrap();
        drop(writing);
        flush(&id, None).unwrap();

        let reloaded = super::super::config::load_kv(&id);
        assert_eq!(reloaded.get("issue-ops").map(String::as_str), Some("op2"));
        assert_eq!(
            reloaded.get("cache:pr:example-org/example-app#1").map(String::as_str),
            Some("v1")
        );
    }
}
