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
//! A view can declare for itself too (`subscribe-view`, [`declare_view`]):
//! it then renders again only for what it listed (or its plugin handling
//! something), whatever the plugin declared. So of a plugin's conversations
//! on screen, only the one whose thread streams renders. The plugin hears
//! the host events of its own declaration and of its views'.
//!
//! `HAL_NO_INTERESTS=1` ignores declarations (see `src/dev.rs`): a view that
//! goes stale only with them is missing an interest.

use std::{
    collections::{BTreeSet, HashMap, hash_map::Entry},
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
const TOPICS: [Topic; 12] = [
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
    Topic::Channels,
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
        Topic::Channels => 11,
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
    /// For [`Topic::Channels`], the one channel it's about, by name;
    /// `None`: any of them.
    pub channel: Option<String>,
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
        Change { topics: Topics::of(topic), thread: Some(thread.into()), ..Change::default() }
    }

    /// A change on the channel `name`.
    pub fn channel(name: impl Into<String>) -> Self {
        Change {
            topics: Topics::of(Topic::Channels),
            channel: Some(name.into()),
            ..Change::default()
        }
    }

    /// Only `plugin` itself (it handled something).
    pub fn plugin(plugin: impl Into<String>) -> Self {
        Change { plugin: Some(plugin.into()), ..Change::default() }
    }
}

/// Which threads an interest in a thread topic covers, or which channels
/// one in [`Topic::Channels`] does.
#[derive(Clone, Debug, PartialEq)]
enum Scope {
    All,
    Only(BTreeSet<String>),
}

impl Scope {
    /// Whether it covers a change about `subject` (a thread, a shared
    /// topic's name).
    fn covers(&self, subject: Option<&str>) -> bool {
        match (self, subject) {
            // Not about one thread: the list as a whole changed (a thread
            // made active, projects reordered), which may show anywhere.
            // Not about one name: any of them may have changed.
            (Scope::All, _) | (Scope::Only(_), None) => true,
            (Scope::Only(ids), Some(id)) => ids.contains(id),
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
            let only = match interest.topic {
                Topic::Threads | Topic::ThreadItems => interest.threads.as_ref(),
                Topic::Channels => interest.channels.as_ref(),
                _ => None,
            };
            let scope = match only {
                Some(ids) => Scope::Only(ids.iter().cloned().collect()),
                None => Scope::All,
            };
            *slot = Some(match (slot.take(), scope) {
                (Some(Scope::Only(mut a)), Scope::Only(b)) => {
                    a.extend(b);
                    Scope::Only(a)
                }
                (None, scope) => scope,
                _ => Scope::All,
            });
        }
        declared
    }

    /// Whether `change` concerns a plugin that declared this.
    pub fn wants(&self, change: &Change) -> bool {
        change.topics.iter().any(|topic| {
            let subject = match topic {
                Topic::Channels => change.channel.as_deref(),
                _ => change.thread.as_deref(),
            };
            self.0[index(topic)].as_ref().is_some_and(|s| s.covers(subject))
        })
    }

    /// Whether it listed what a read of `topic` reads.
    pub fn covers(&self, topic: Topic, read: Read) -> bool {
        match (&self.0[index(topic)], read) {
            (None, _) => false,
            (Some(Scope::All), _) | (Some(Scope::Only(_)), Read::List) => true,
            (Some(Scope::Only(ids)), Read::Thread(id) | Read::Channel(id)) => ids.contains(id),
            (Some(Scope::Only(_)), Read::EveryThread) => false,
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
    /// One channel's values, by name (`published`).
    Channel(&'a str),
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

/// One view's own declaration (`subscribe-view`).
struct ViewInterest {
    /// The view's plugin, which declared it.
    plugin: String,
    declared: Arc<Declared>,
    /// The last epoch that brought it a change.
    changed_at: u64,
}

/// Views' own declarations, by view id. Views that never declared for
/// themselves go by their plugin's.
#[derive(Default)]
struct Views {
    declared: HashMap<u64, ViewInterest>,
    /// Each live view's plugin: a plugin declares only for its own views,
    /// so it can't change how another plugin's views render, and nothing
    /// outlives the view it's for.
    owners: HashMap<u64, String>,
}

impl Global for Views {}

impl Views {
    fn mark(&mut self, change: &Change, epoch: u64) {
        for v in self.declared.values_mut() {
            if change.plugin.as_ref() == Some(&v.plugin) || v.declared.wants(change) {
                v.changed_at = epoch;
            }
        }
    }

    /// `view`'s own declaration, if `plugin` made one for it.
    fn of(&self, plugin: &str, view: u64) -> Option<&ViewInterest> {
        self.declared.get(&view).filter(|v| v.plugin == plugin)
    }

    /// Record what `plugin` declared for `view`. False (and nothing kept)
    /// when `view` isn't a live view of `plugin`'s.
    fn declare(&mut self, plugin: &str, view: u64, declared: Declared, epoch: u64) -> bool {
        if self.owners.get(&view).is_none_or(|owner| owner != plugin) {
            return false;
        }
        match self.declared.entry(view) {
            Entry::Occupied(o) if *o.get().declared == declared => {}
            Entry::Occupied(mut o) => {
                let v = o.get_mut();
                v.declared = Arc::new(declared);
                v.changed_at = epoch;
            }
            Entry::Vacant(slot) => {
                let declared = Arc::new(declared);
                slot.insert(ViewInterest {
                    plugin: plugin.to_owned(),
                    declared,
                    changed_at: epoch,
                });
            }
        }
        true
    }

    /// Whether any of `plugin`'s views listed what `change` is about.
    fn want(&self, plugin: &str, change: &Change) -> bool {
        self.declared.values().any(|v| v.plugin == plugin && v.declared.wants(change))
    }
}

/// `HAL_NO_INTERESTS=1`: every plugin counts as caring about everything.
fn ignored() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("HAL_NO_INTERESTS").is_some_and(|v| v == "1"))
}

/// `HAL_NO_VIEW_INTERESTS=1`: views go by their plugin's declaration.
fn views_ignored() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("HAL_NO_VIEW_INTERESTS").is_some_and(|v| v == "1"))
}

/// Whether views' own declarations count (neither `HAL_NO_INTERESTS` nor
/// `HAL_NO_VIEW_INTERESTS`), for checking renders against them.
pub fn views_declare() -> bool {
    !ignored() && !views_ignored()
}

pub(crate) fn epoch(cx: &App) -> u64 {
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
    if cx.try_global::<Views>().is_some_and(|v| !v.declared.is_empty()) {
        cx.global_mut::<Views>().mark(&change, next);
    }
    cx.set_global(RenderEpoch(next));
}

/// Whether `plugin`'s view `view` may draw something else than it did when
/// it rendered at `epoch`.
pub fn changed_since(plugin: &str, view: u64, rendered: u64, cx: &App) -> bool {
    if let Some(v) = cx.try_global::<Views>().and_then(|v| v.of(plugin, view)) {
        return v.changed_at > rendered;
    }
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

/// `subscribe-view`: what `plugin`'s view `view` cares about from now on.
/// Ignored (and logged once) for a view that isn't `plugin`'s.
pub fn declare_view(plugin: &str, view: u64, interests: &[Interest], cx: &mut App) {
    if !views_declare() {
        return;
    }
    let epoch = epoch(cx);
    let views = cx.default_global::<Views>();
    if !views.declare(plugin, view, Declared::new(interests), epoch) {
        static SAID: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let first = {
            let mut said = SAID.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let first = !said.iter().any(|p| p == plugin);
            if first {
                said.push(plugin.to_owned());
            }
            first
        };
        if first {
            plugin_log!(
                plugin,
                "[interests] {plugin} declared for view {view}, which isn't one of its own"
            );
        }
    }
}

/// `plugin`'s view `view` was made: it may declare for itself.
pub fn view_mounted(view: u64, plugin: &str, cx: &mut App) {
    cx.default_global::<Views>().owners.insert(view, plugin.to_owned());
}

/// A view went away: so does what it declared.
pub fn forget_view(view: u64, cx: &mut App) {
    if let Some(views) = cx.try_global::<Views>()
        && (views.owners.contains_key(&view) || views.declared.contains_key(&view))
    {
        let views = cx.global_mut::<Views>();
        views.owners.remove(&view);
        views.declared.remove(&view);
    }
}

/// A new build of `plugin` is in: it cares about everything until it says,
/// and so do its views.
pub fn forget(plugin: &str, cx: &mut App) {
    if cx.try_global::<Interests>().is_some_and(|i| i.0.contains_key(plugin)) {
        cx.global_mut::<Interests>().0.remove(plugin);
    }
    if cx.try_global::<Views>().is_some_and(|v| v.declared.values().any(|v| v.plugin == plugin)) {
        cx.global_mut::<Views>().declared.retain(|_, v| v.plugin != plugin);
    }
}

/// What `plugin`'s view `view` goes by, for checking its render's reads
/// (debug builds only; `None` when neither declared), and whether that's
/// the view's own declaration.
pub fn render_check(plugin: &str, view: u64, cx: &App) -> Option<(Arc<Declared>, bool)> {
    if !cfg!(debug_assertions) {
        return None;
    }
    if let Some(v) = cx.try_global::<Views>().and_then(|v| v.of(plugin, view)) {
        return Some((v.declared.clone(), true));
    }
    cx.try_global::<Interests>()?.0.get(plugin).map(|p| (p.declared.clone(), false))
}

/// Whether `plugin` hears a host event that makes `change`: what it
/// declared, or one of its views did, lists it.
pub fn hears(plugin: &str, change: &Change, cx: &App) -> bool {
    match cx.try_global::<Interests>().and_then(|i| i.0.get(plugin)) {
        Some(p) => {
            p.declared.wants(change)
                || cx.try_global::<Views>().is_some_and(|v| v.want(plugin, change))
        }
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
        H::ThreadRead(id) => Change::thread(Topic::Threads, id),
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
        H::ChannelChanged(name) => Change::channel(name),
        // Only ever sent to the plugin they're about, never broadcast.
        H::ProcessOutput(_)
        | H::ProcessExited(_)
        | H::ProcessTitle(_)
        | H::PathChanged(_)
        | H::FileChanged(_)
        | H::WorkerMessage(_)
        | H::WorkerError(_)
        | H::PhoneViewsChanged => Change::everything(),
        // Only ever delivered to the plugin of the view it's about.
        H::ListSeen(_) => Change::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interest(topic: Topic, threads: Option<&[&str]>) -> Interest {
        Interest {
            topic,
            threads: threads.map(|ids| ids.iter().map(|&s| s.to_owned()).collect()),
            channels: None,
        }
    }

    fn channels(names: Option<&[&str]>) -> Interest {
        Interest {
            topic: Topic::Channels,
            threads: None,
            channels: names.map(|n| n.iter().map(|&s| s.to_owned()).collect()),
        }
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
    fn a_view_goes_by_its_own_declaration() {
        let mut views = Views::default();
        views.owners.insert(1, "conv".into());
        views.owners.insert(2, "conv".into());
        views.owners.insert(3, "other".into());
        let declare = |views: &mut Views, plugin, view, thread| {
            let declared = Declared::new(&[interest(Topic::ThreadItems, Some(&[thread]))]);
            views.declare(plugin, view, declared, 1)
        };
        assert!(declare(&mut views, "conv", 1, "a"));
        assert!(declare(&mut views, "conv", 2, "b"));
        views.mark(&Change::thread(Topic::ThreadItems, "a"), 2);
        assert_eq!(views.of("conv", 1).map(|v| v.changed_at), Some(2), "its thread streamed");
        assert_eq!(views.of("conv", 2).map(|v| v.changed_at), Some(1), "another thread's");
        // Its plugin handling something reaches every view of it.
        views.mark(&Change::plugin("conv"), 3);
        assert_eq!(views.of("conv", 2).map(|v| v.changed_at), Some(3));
        // Hearing goes by any of the plugin's views.
        assert!(views.want("conv", &Change::thread(Topic::ThreadItems, "b")));
        assert!(!views.want("conv", &Change::thread(Topic::ThreadItems, "c")));
        assert!(!views.want("other", &Change::thread(Topic::ThreadItems, "a")));
        // Only the plugin that declared it counts it, and a plugin declares
        // only for its own live views.
        assert!(views.of("other", 1).is_none());
        assert!(!declare(&mut views, "other", 1, "x"), "another plugin's view");
        assert!(!declare(&mut views, "other", 99, "x"), "no such view");
        assert!(views.of("conv", 1).is_some() && !views.declared.contains_key(&99));
        // Declaring the same again changes nothing; something else marks it.
        assert!(declare(&mut views, "conv", 1, "a"));
        assert_eq!(views.of("conv", 1).map(|v| v.changed_at), Some(3));
        let declared = Declared::new(&[interest(Topic::ThreadItems, Some(&["c"]))]);
        assert!(views.declare("conv", 1, declared, 4));
        assert_eq!(views.of("conv", 1).map(|v| v.changed_at), Some(4));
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

    #[test]
    fn channels_wake_only_who_named_them() {
        let declared = Declared::new(&[channels(Some(&["hal.allowance/v1"]))]);
        assert!(declared.wants(&Change::channel("hal.allowance/v1")));
        assert!(!declared.wants(&Change::channel("other/v1")), "another channel's change");
        assert!(!declared.wants(&Change::topic(Topic::Views)));
        assert!(declared.covers(Topic::Channels, Read::Channel("hal.allowance/v1")));
        assert!(!declared.covers(Topic::Channels, Read::Channel("other/v1")));
        // A thread change of the same text isn't a name.
        let threads = Declared::new(&[interest(Topic::Threads, Some(&["hal.allowance/v1"]))]);
        assert!(!threads.wants(&Change::channel("hal.allowance/v1")));
        // No names: every channel. Names merge.
        let every = Declared::new(&[channels(None)]);
        assert!(every.wants(&Change::channel("anything/v1")));
        let both = Declared::new(&[channels(Some(&["a/v1"])), channels(Some(&["b/v1"]))]);
        assert!(both.wants(&Change::channel("b/v1")) && !both.wants(&Change::channel("c/v1")));
        // Who never listed channels hears none of them.
        let views = Declared::new(&[interest(Topic::Views, None)]);
        assert!(!views.wants(&Change::channel("a/v1")));
        assert_eq!(
            event_change(&t::HostEvent::ChannelChanged("a/v1".into())),
            Change::channel("a/v1")
        );
    }

    #[test]
    fn one_views_channel_changing_leaves_anothers_view_alone() {
        let mut views = Views::default();
        views.owners.insert(1, "usage".into());
        views.owners.insert(2, "conv".into());
        assert!(views.declare("usage", 1, Declared::new(&[channels(Some(&["a/v1"]))]), 1));
        assert!(views.declare("conv", 2, Declared::new(&[channels(Some(&["b/v1"]))]), 1));
        views.mark(&Change::channel("a/v1"), 2);
        assert_eq!(views.of("usage", 1).map(|v| v.changed_at), Some(2));
        assert_eq!(views.of("conv", 2).map(|v| v.changed_at), Some(1));
    }
}
