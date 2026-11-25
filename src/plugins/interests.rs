//! What plugins care about (`host::subscribe`), and so which of them a change
//! concerns.
//!
//! Every change to what plugins may draw moves the render epoch
//! ([`bump`]). A plugin that never declared counts as caring about
//! everything: its views render again on every epoch and it hears every host
//! event, as before declarations existed. One that declared is marked
//! changed only by a change to a topic it listed (and, for thread topics, to
//! a thread it listed), or by handling something itself; its views skip
//! `render` otherwise ([`changed_since`]), and host events of other topics
//! aren't delivered to it ([`hears`]).
//!
//! `HAL_NO_INTERESTS=1` ignores declarations (see `src/dev.rs`): a view that
//! goes stale only with them is missing an interest.

use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

use gpui::{App, Global};

use super::{
    registry::{RenderEpoch, trace_epoch},
    runtime::{
        t,
        wit::hal::plugin::host::{Interest, Topic},
    },
};

/// Every topic, in the WIT's order.
const TOPICS: [Topic; 11] = [
    Topic::Threads,
    Topic::ThreadItems,
    Topic::Views,
    Topic::Catalog,
    Topic::Notifications,
    Topic::Keybindings,
    Topic::Plugins,
    Topic::Mentionables,
    Topic::Models,
    Topic::Files,
    Topic::Settings,
];

fn index(topic: Topic) -> usize {
    match topic {
        Topic::Threads => 0,
        Topic::ThreadItems => 1,
        Topic::Views => 2,
        Topic::Catalog => 3,
        Topic::Notifications => 4,
        Topic::Keybindings => 5,
        Topic::Plugins => 6,
        Topic::Mentionables => 7,
        Topic::Models => 8,
        Topic::Files => 9,
        Topic::Settings => 10,
    }
}

/// A set of topics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Topics(u16);

impl Topics {
    pub const ALL: Topics = Topics((1 << TOPICS.len()) - 1);

    pub fn of(topic: Topic) -> Self {
        Topics(1 << index(topic))
    }

    #[must_use]
    pub fn with(self, topic: Topic) -> Self {
        Topics(self.0 | Self::of(topic).0)
    }

    #[must_use]
    pub fn union(self, other: Topics) -> Self {
        Topics(self.0 | other.0)
    }

    pub fn contains(self, topic: Topic) -> bool {
        self.0 & Self::of(topic).0 != 0
    }

    fn iter(self) -> impl Iterator<Item = Topic> {
        TOPICS.into_iter().filter(move |&topic| self.contains(topic))
    }
}

/// What changed: which plugins' views may draw something else now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Change {
    pub topics: Topics,
    /// For thread topics, the one thread it's about; `None`: any of them, or
    /// the thread list as a whole.
    pub thread: Option<String>,
    /// A plugin that handled something (an event, a timer, a call): its
    /// own state may have changed, whatever it declared.
    pub plugin: Option<String>,
}

impl Change {
    /// Anything may have changed: every plugin renders again.
    pub fn everything() -> Self {
        Change { topics: Topics::ALL, ..Change::default() }
    }

    pub fn topic(topic: Topic) -> Self {
        Change { topics: Topics::of(topic), ..Change::default() }
    }

    pub fn topics(topics: Topics) -> Self {
        Change { topics, ..Change::default() }
    }

    /// A change to `topic` about one thread.
    pub fn thread(topic: Topic, thread: impl Into<String>) -> Self {
        Change { topics: Topics::of(topic), thread: Some(thread.into()), plugin: None }
    }

    /// Only `plugin` itself (it handled something).
    pub fn plugin(plugin: impl Into<String>) -> Self {
        Change { plugin: Some(plugin.into()), ..Change::default() }
    }
}

/// Which threads an interest in a thread topic covers.
#[derive(Clone, Debug, PartialEq)]
enum Scope {
    All,
    Threads(BTreeSet<String>),
}

impl Scope {
    fn covers(&self, thread: Option<&str>) -> bool {
        match (self, thread) {
            // Not about one thread: the list as a whole changed (a thread
            // made active, projects reordered), which may show anywhere.
            (Scope::All, _) | (Scope::Threads(_), None) => true,
            (Scope::Threads(ids), Some(id)) => ids.contains(id),
        }
    }
}

/// What a plugin declared: a scope per topic it listed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Declared([Option<Scope>; TOPICS.len()]);

impl Declared {
    pub fn new(interests: &[Interest]) -> Self {
        let mut declared = Declared::default();
        for interest in interests {
            let slot = &mut declared.0[index(interest.topic)];
            let thread_topic = matches!(interest.topic, Topic::Threads | Topic::ThreadItems);
            let scope = match &interest.threads {
                Some(ids) if thread_topic => Scope::Threads(ids.iter().cloned().collect()),
                _ => Scope::All,
            };
            *slot = Some(match (slot.take(), scope) {
                (Some(Scope::Threads(mut a)), Scope::Threads(b)) => {
                    a.extend(b);
                    Scope::Threads(a)
                }
                (None, scope) => scope,
                _ => Scope::All,
            });
        }
        declared
    }

    /// Whether `change` concerns a plugin that declared this.
    pub fn wants(&self, change: &Change) -> bool {
        let thread = change.thread.as_deref();
        change
            .topics
            .iter()
            .any(|topic| self.0[index(topic)].as_ref().is_some_and(|s| s.covers(thread)))
    }

    /// Whether it listed what a read of `topic` reads.
    pub fn covers(&self, topic: Topic, read: Read) -> bool {
        match (&self.0[index(topic)], read) {
            (None, _) => false,
            (Some(Scope::All), _) | (Some(Scope::Threads(_)), Read::List) => true,
            (Some(Scope::Threads(ids)), Read::Thread(id)) => ids.contains(id),
            (Some(Scope::Threads(_)), Read::EveryThread) => false,
        }
    }
}

/// What a host read reads of its topic, for checking it against a
/// declaration ([`Declared::covers`]).
#[derive(Clone, Copy, Debug)]
pub enum Read<'a> {
    /// The topic as a whole, or for thread topics the list as a whole
    /// (projects, the active thread), which a change to reaches every
    /// plugin that listed the topic, for any threads.
    List,
    /// One thread's state.
    Thread(&'a str),
    /// Every thread's state (`threads`).
    EveryThread,
}

struct PluginInterest {
    declared: Arc<Declared>,
    /// The last epoch that brought it a change.
    changed_at: u64,
}

/// Each plugin's declaration, by plugin id. Plugins that never declared
/// aren't here.
#[derive(Default)]
struct Interests(HashMap<String, PluginInterest>);

impl Global for Interests {}

/// `HAL_NO_INTERESTS=1`: every plugin counts as caring about everything.
fn ignored() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("HAL_NO_INTERESTS").is_some_and(|v| v == "1"))
}

fn epoch(cx: &App) -> u64 {
    cx.try_global::<RenderEpoch>().map_or(0, |e| e.0)
}

/// Something plugins may draw changed: move the render epoch, marking the
/// plugins it concerns.
#[track_caller]
pub fn bump(change: Change, cx: &mut App) {
    let next = epoch(cx) + 1;
    if trace_epoch() {
        let caller = std::panic::Location::caller();
        if change == Change::everything() {
            eprintln!("[epoch] {next} from {caller}");
        } else {
            eprintln!("[epoch] {next} from {caller}: {change:?}");
        }
    }
    if cx.try_global::<Interests>().is_some_and(|i| !i.0.is_empty()) {
        for (id, p) in &mut cx.global_mut::<Interests>().0 {
            if change.plugin.as_ref() == Some(id) || p.declared.wants(&change) {
                p.changed_at = next;
            }
        }
    }
    cx.set_global(RenderEpoch(next));
}

/// Whether `plugin`'s views may draw something else than they did when they
/// rendered at `epoch`.
pub fn changed_since(plugin: &str, rendered: u64, cx: &App) -> bool {
    match cx.try_global::<Interests>().and_then(|i| i.0.get(plugin)) {
        Some(p) => p.changed_at > rendered,
        None => epoch(cx) > rendered,
    }
}

/// `subscribe`: what `plugin` cares about from now on.
pub fn declare(plugin: &str, interests: &[Interest], cx: &mut App) {
    if ignored() {
        return;
    }
    let declared = Declared::new(interests);
    let changed_at = epoch(cx);
    let all = cx.default_global::<Interests>();
    match all.0.get_mut(plugin) {
        // The same again (a plugin declaring on every render): nothing new.
        Some(p) if *p.declared == declared => {}
        Some(p) => {
            p.declared = Arc::new(declared);
            p.changed_at = changed_at;
        }
        None => {
            all.0.insert(
                plugin.to_owned(),
                PluginInterest { declared: Arc::new(declared), changed_at },
            );
        }
    }
}

/// A new build of `plugin` is in: it cares about everything until it says.
pub fn forget(plugin: &str, cx: &mut App) {
    if cx.try_global::<Interests>().is_some_and(|i| i.0.contains_key(plugin)) {
        cx.global_mut::<Interests>().0.remove(plugin);
    }
}

/// What `plugin` declared, for checking its render's reads (debug builds
/// only; `None` when it never declared).
pub fn render_check(plugin: &str, cx: &App) -> Option<Arc<Declared>> {
    if !cfg!(debug_assertions) {
        return None;
    }
    cx.try_global::<Interests>()?.0.get(plugin).map(|p| p.declared.clone())
}

/// Whether `plugin` hears a host event that makes `change`.
pub fn hears(plugin: &str, change: &Change, cx: &App) -> bool {
    match cx.try_global::<Interests>().and_then(|i| i.0.get(plugin)) {
        Some(p) => p.declared.wants(change),
        None => true,
    }
}

/// The change a broadcast host event stands for.
pub fn event_change(event: &t::HostEvent) -> Change {
    use t::HostEvent as H;
    match event {
        H::ActiveThreadChanged(_) => Change::topic(Topic::Threads),
        H::TurnStarted(id) | H::TurnFinished(id) | H::ThreadCreated(id) | H::ThreadDeleted(id) => {
            Change::thread(Topic::Threads, id)
        }
        H::ThreadInput(input) => Change::thread(Topic::Threads, &input.thread),
        H::ThreadStatusChanged(status) => Change::thread(Topic::Threads, &status.thread),
        H::ThreadItemsChanged((id, _)) => Change::thread(Topic::ThreadItems, id),
        // Plugins bring commands with their keys, panels to the catalog
        // and things to mention.
        H::PluginsChanged => Change {
            topics: Topics::of(Topic::Plugins)
                .with(Topic::Keybindings)
                .with(Topic::Catalog)
                .with(Topic::Mentionables),
            ..Change::default()
        },
        H::ViewsChanged | H::FocusChanged(_) => Change::topic(Topic::Views),
        H::CatalogChanged => Change::topic(Topic::Catalog),
        H::KeybindingsChanged => Change::topic(Topic::Keybindings),
        H::NotificationsChanged => Change::topic(Topic::Notifications),
        H::MentionablesChanged => Change::topic(Topic::Mentionables),
        H::FilesChanged(_) | H::GitChanged(_) => Change::topic(Topic::Files),
        // Only ever sent to the plugin they're about, never broadcast.
        H::ProcessOutput(_)
        | H::ProcessExited(_)
        | H::ProcessTitle(_)
        | H::PathChanged(_)
        | H::WorkerMessage(_)
        | H::WorkerError(_) => Change::everything(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interest(topic: Topic, threads: Option<&[&str]>) -> Interest {
        Interest { topic, threads: threads.map(|ids| ids.iter().map(|&s| s.to_owned()).collect()) }
    }

    #[test]
    fn topics_are_numbered_in_order() {
        for (ix, topic) in TOPICS.into_iter().enumerate() {
            assert_eq!(index(topic), ix);
        }
    }

    #[test]
    fn a_declaration_wants_only_what_it_lists() {
        let declared = Declared::new(&[interest(Topic::Views, None)]);
        assert!(declared.wants(&Change::topic(Topic::Views)));
        assert!(!declared.wants(&Change::topic(Topic::Catalog)));
        assert!(!declared.wants(&Change::thread(Topic::Threads, "a")));
        assert!(declared.wants(&Change::everything()));
        assert!(!declared.wants(&Change::plugin("someone")));
    }

    #[test]
    fn thread_scopes_narrow_thread_changes_but_not_list_changes() {
        let declared = Declared::new(&[
            interest(Topic::ThreadItems, Some(&["a"])),
            interest(Topic::Threads, Some(&["a"])),
        ]);
        assert!(declared.wants(&Change::thread(Topic::ThreadItems, "a")));
        assert!(!declared.wants(&Change::thread(Topic::ThreadItems, "b")));
        assert!(!declared.wants(&Change::thread(Topic::Threads, "b")));
        // A thread made active concerns every view of threads.
        assert!(declared.wants(&Change::topic(Topic::Threads)));
    }

    #[test]
    fn repeated_topics_merge() {
        let declared = Declared::new(&[
            interest(Topic::ThreadItems, Some(&["a"])),
            interest(Topic::ThreadItems, Some(&["b"])),
        ]);
        assert!(declared.wants(&Change::thread(Topic::ThreadItems, "b")));
        assert!(!declared.wants(&Change::thread(Topic::ThreadItems, "c")));
        let declared = Declared::new(&[
            interest(Topic::ThreadItems, Some(&["a"])),
            interest(Topic::ThreadItems, None),
        ]);
        assert!(declared.wants(&Change::thread(Topic::ThreadItems, "c")));
        // A thread list on a topic without threads means all of it.
        let declared = Declared::new(&[interest(Topic::Views, Some(&[]))]);
        assert!(declared.wants(&Change::topic(Topic::Views)));
    }

    #[test]
    fn reads_are_covered_by_their_threads() {
        let declared = Declared::new(&[interest(Topic::Threads, Some(&["a"]))]);
        assert!(declared.covers(Topic::Threads, Read::Thread("a")));
        assert!(!declared.covers(Topic::Threads, Read::Thread("b")));
        // Every thread's state isn't covered by one thread's...
        assert!(!declared.covers(Topic::Threads, Read::EveryThread));
        // ...but the list as a whole is: its changes reach every scope.
        assert!(declared.covers(Topic::Threads, Read::List));
        assert!(!declared.covers(Topic::ThreadItems, Read::Thread("a")));
        let everything = Declared::new(&[interest(Topic::Threads, None)]);
        assert!(everything.covers(Topic::Threads, Read::EveryThread));
    }
}
