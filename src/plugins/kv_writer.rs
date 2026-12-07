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
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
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
        provenance::{self, Captured},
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

type Kv = BTreeMap<String, String>;

/// How a commit went: written, or why not.
pub type Answer = Result<(), String>;

/// A copy of a plugin's storage, numbered in the order copies were made.
struct Copy {
    seq: u64,
    kv: Kv,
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
    /// that covers each, its `on-saved` action, and where the call that
    /// committed it came from (its answer is delivered with it).
    waiting: HashMap<String, Vec<(u64, String, Captured)>>,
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
        let provenance = provenance::capture();
        let waiting = self.waiting.entry(plugin_id.to_owned()).or_default();
        waiting.retain(|(_, a, _)| !commits.contains(a));
        waiting.extend(commits.into_iter().map(|action| (seq, action, provenance)));
    }

    /// Commits of `plugin_id`'s are waiting for copy `seq` (or an older one).
    fn awaits(&self, plugin_id: &str, seq: u64) -> bool {
        self.waiting.get(plugin_id).is_some_and(|w| w.iter().any(|(s, ..)| *s <= seq))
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
    /// actions to send it, each with where its commit came from.
    fn settle(&mut self, plugin_id: &str, seq: u64, answer: &Answer) -> Vec<(String, Captured)> {
        let Some(waiting) = self.waiting.get_mut(plugin_id) else { return Vec::new() };
        let (done, still): (Vec<_>, Vec<_>) = waiting.drain(..).partition(|(s, ..)| *s <= seq);
        *waiting = still;
        if waiting.is_empty() {
            self.waiting.remove(plugin_id);
        }
        let actions: Vec<(String, Captured)> =
            done.into_iter().map(|(_, action, provenance)| (action, provenance)).collect();
        for (action, _) in &actions {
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
static ANSWERED: Mutex<Option<async_mpsc::UnboundedSender<Answered>>> = Mutex::new(None);

/// An answered commit for the main thread: (plugin, `on-saved`, where the
/// commit came from).
type Answered = (String, String, Captured);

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
    let (tx, mut rx) = async_mpsc::unbounded::<Answered>();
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
fn deliver(answered: Vec<Answered>, cx: &mut App) {
    let mut told = HashSet::new();
    for (plugin, action, provenance) in answered {
        let event = t::UiEvent::Action(action);
        // A plugin that isn't loaded (or crashed) misses it, and asks with
        // `kv-commit-result` once it's back. A trap shows where its panel is.
        let _provenance = provenance.enter();
        #[cfg(test)]
        tests::DELIVERED.with_borrow_mut(|d| d.push((plugin.clone(), provenance::current())));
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
fn send(plugin_id: &str, actions: Vec<(String, Captured)>) {
    let sender = ANSWERED.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let Some(tx) = sender else { return };
    for (action, provenance) in actions {
        // Gone only when the app is: nobody's left to tell.
        if tx.unbounded_send((plugin_id.to_owned(), action, provenance)).is_err() {
            return;
        }
    }
}

/// Save `kv` as plugin `plugin_id`'s storage, soon, off this thread. Replaces
/// a copy still waiting. Only tests queue without commits now.
#[cfg(test)]
pub fn queue(plugin_id: &str, kv: Kv) {
    queue_committing(plugin_id, kv, Vec::new());
}

/// Queue `kv` like `queue`, and answer `commits` (their `on-saved` actions) once this copy
/// or a newer one is written.
pub fn queue_committing(plugin_id: &str, kv: Kv, commits: Vec<String>) {
    let mut queue = queue_lock();
    let seq = queue.next_seq();
    queue.copies.insert(plugin_id.to_owned(), Copy { seq, kv });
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
    let provenance = provenance::capture();
    send(plugin_id, commits.into_iter().map(|action| (action, provenance)).collect());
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
    flush_inner(plugin_id, kv, Vec::new())
}

/// [`flush`] `kv`, which `commits` wait for.
pub fn flush_committing(plugin_id: &str, kv: &Kv, commits: Vec<String>) -> anyhow::Result<()> {
    flush_inner(plugin_id, Some(kv), commits)
}

fn flush_inner(plugin_id: &str, kv: Option<&Kv>, commits: Vec<String>) -> anyhow::Result<()> {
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
    let Some(kv) = kv.or_else(|| queued.as_ref().map(|copy| &copy.kv)) else { return Ok(()) };
    let written = super::config::save_kv(plugin_id, kv);
    let mut queue = queue_lock();
    if written.is_ok() {
        queue.retries.remove(plugin_id);
    }
    // Kept for the writer: to try again, or to write durably for commits.
    if written.is_err() || queue.awaits(plugin_id, seq) {
        queue.copies.entry(plugin_id.to_owned()).or_insert_with(|| Copy { seq, kv: kv.clone() });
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
        let written = if durable {
            super::config::save_kv_durable(&id, &copy.kv)
        } else {
            super::config::save_kv(&id, &copy.kv)
        };
        let mut queue = queue_lock();
        let actions = match &written {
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
            Err(err) => {
                let cause = err.root_cause().to_string();
                let actions = queue.settle(&id, copy.seq, &Err(format!("{err:#}")));
                // Unless a newer copy came meanwhile: that one's tried instead.
                let seq = copy.seq;
                queue.copies.entry(id.clone()).or_insert(Copy { seq, kv: copy.kv });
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
pub(crate) mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::plugins::provenance::Provenance;

    thread_local! {
        /// The plugin each answer was delivered to, and the provenance
        /// it went with.
        pub static DELIVERED: RefCell<Vec<(String, Provenance)>> =
            const { RefCell::new(Vec::new()) };
    }

    fn actions(settled: Vec<(String, Captured)>) -> Vec<String> {
        settled.into_iter().map(|(action, _)| action).collect()
    }

    /// Astra round 5: a commit a remote view's work made is answered as
    /// that view's, each commit with its own.
    #[test]
    fn an_answer_keeps_where_its_commit_came_from() {
        let id = plugin("provenance");
        let mut queue = queue_lock();
        let seq = queue.next_seq();
        provenance::remote(|| queue.wait(&id, seq, commits(&["remote"])));
        provenance::local(|| queue.wait(&id, seq, commits(&["local"])));
        let settled: Vec<_> = queue
            .settle(&id, seq, &Ok(()))
            .into_iter()
            .map(|(action, p)| (action, p.provenance()))
            .collect();
        drop(queue);
        assert_eq!(
            settled,
            [("remote".to_owned(), Provenance::Remote), ("local".to_owned(), Provenance::Local)]
        );
    }

    fn kv(pairs: &[(&str, &str)]) -> Kv {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    fn commits(actions: &[&str]) -> Vec<String> {
        actions.iter().map(|a| (*a).to_owned()).collect()
    }

    /// A plugin id no other test uses, so tests can run side by side.
    fn plugin(name: &str) -> String {
        format!("test.kv-writer.{name}")
    }

    /// The answer to `action`, once the writer thread gives one (10 s at most).
    fn answered(id: &str, action: &str) -> Option<Answer> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match answer(id, action) {
                Some(answer) => return Some(answer),
                None if Instant::now() > deadline => return None,
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    fn kv_file(id: &str) -> std::path::PathBuf {
        crate::store::data_dir().join("plugin-data").join(format!("{id}.json"))
    }

    #[test]
    fn a_commit_is_answered_once_its_copy_is_on_disk() {
        let id = plugin("one");
        queue_committing(&id, kv(&[("attempt", "a1")]), commits(&["saved:a1"]));
        assert_eq!(answered(&id, "saved:a1"), Some(Ok(())));
        assert_eq!(super::super::config::load_kv(&id), kv(&[("attempt", "a1")]));
    }

    #[test]
    fn several_commits_before_one_write_are_all_answered() {
        let id = plugin("several");
        let _writing = writing();
        queue_committing(&id, kv(&[("a", "1")]), commits(&["first"]));
        queue_committing(&id, kv(&[("a", "2")]), commits(&["second", "third"]));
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
        flush_committing(&id, &kv(&[("a", "1")]), commits(&["saved"])).unwrap();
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
        assert_eq!(actions(queue.settle(&id, older, &Ok(()))), ["older"]);
        assert!(queue.awaits(&id, newer));
        drop(queue);
        assert_eq!(answer(&id, "older"), Some(Ok(())));
        assert_eq!(answer(&id, "newer"), None);
    }

    #[test]
    fn committing_an_action_again_replaces_the_earlier_commit() {
        let id = plugin("again");
        queue_committing(&id, kv(&[("a", "1")]), commits(&["saved"]));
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
        assert_eq!(actions(queue.settle(&id, newer, &Ok(()))), ["saved"]);
    }

    #[test]
    fn a_failed_write_answers_with_the_error() {
        let id = plugin("fails");
        // Its file's place is taken by a folder, so writing it fails.
        let path = kv_file(&id);
        std::fs::create_dir_all(path.join("in-the-way")).unwrap();
        queue_committing(&id, kv(&[("a", "1")]), commits(&["saved:1"]));
        assert!(matches!(answered(&id, "saved:1"), Some(Err(why)) if !why.is_empty()));
        // The copy stays queued for the writer to try again.
        assert_eq!(queued(&id), Some(kv(&[("a", "1")])));
        std::fs::remove_dir_all(&path).unwrap();
        flush(&id, None).unwrap();
        // A later write doesn't turn the failed commit into a success.
        assert!(matches!(answer(&id, "saved:1"), Some(Err(_))));
        // A new commit is answered by its own write.
        queue_committing(&id, kv(&[("a", "1")]), commits(&["saved:2"]));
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
        DELIVERED.with_borrow_mut(Vec::clear);
        provenance::remote(|| refuse(&id, commits(&["saved"]), "no"));
        app.run_until_parked();
        // Delivered as the call that committed it, and nothing left set.
        // (An earlier test's answers may land here too: only this one's.)
        let delivered: Vec<Provenance> = DELIVERED.with_borrow(|d| {
            d.iter().filter(|(plugin, _)| *plugin == id).map(|(_, p)| *p).collect()
        });
        assert_eq!(delivered, [Provenance::Remote]);
        assert!(!provenance::is_set());
        // It isn't loaded, so delivering it is logged against it.
        let lines = crate::log::lines(Some(&id), after, 100);
        assert!(lines.iter().any(|l| l.text.contains("couldn't tell it")), "{}", lines.len());
    }
}
