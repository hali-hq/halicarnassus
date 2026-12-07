//! Channels: JSON values plugins publish under a name (`publish`) for
//! any plugin to read (`published`) and hear about (`channel-changed`).
//!
//! The host stores and scopes them and knows nothing of what they mean.
//! Each value belongs to the plugin that published it, under (channel, key);
//! the host stamps the publisher, so no plugin writes as another.
//!
//! - **Who counts:** only the instance serving a plugin ([`adopt_serving`],
//!   by the serial it loaded with, `PluginEntry::serial`). A new build
//!   taking over withdraws the old one's values, and anything the old one
//!   still had on its way is ignored. A crash or removal withdraws them,
//!   and nothing counts until a new instance takes over ([`revoke`]).
//! - **Disabled plugins:** their values stay, and reads skip them (by the
//!   app's `disabled` setting, whichever way it changes); [`announce`] tells
//!   readers when a plugin is disabled or enabled again. A plugin isn't
//!   called while disabled, and enabling it doesn't run its `init` again, so
//!   it couldn't publish them again.
//! - **Scope:** a project plugin's values are seen only by readers that
//!   pass a folder in its project; app-wide ones everywhere. Renders for
//!   the phone see only app-wide ones ([`super::registry::for_phone`]).
//! - **Events:** a change marks its channel's name; a frame later, each name
//!   marked is broadcast once (`channel-changed`), to the plugins that listed
//!   it. Republishing a value unchanged marks nothing.
//! - **Loops:** each change carries its round: 1, or one more than the
//!   change being broadcast when it was published (a plugin answering
//!   `channel-changed` by publishing). Past [`MAX_ROUNDS`], the round is
//!   dropped and logged once per loop (a round within the limit clears it):
//!   a frame's timer separates rounds, so `storm`'s per-turn limit never
//!   sees them. Publishing from `render` is refused outright: each render
//!   would be round 1 again.
//! - **Limits:** see [`check`] and [`MAX_TOTAL`]; going over is refused
//!   with an error the publisher gets back from `publish`.

use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use gpui::{App, Global};

use super::{
    config::UiConfig,
    registry::{self, PluginEntry, PluginRegistry},
    runtime::{Effect, t, wit::hal::plugin::host::ChannelValue},
};

/// A channel's name, at most (bytes).
pub const MAX_NAME: usize = 128;
/// A key, at most (bytes).
pub const MAX_KEY: usize = 256;
/// One value, at most (bytes of JSON).
pub const MAX_VALUE: usize = 64 * 1024;
/// What one plugin may keep published in all: names, keys and values
/// (bytes).
pub const MAX_TOTAL: usize = 1024 * 1024;
/// Rounds of changes answering changes, at most, before they're dropped.
pub const MAX_ROUNDS: u32 = 8;

/// Whether `channel`, `key` and `value` (empty: a withdrawal) may be
/// published, and if not, why.
pub fn check(channel: &str, key: &str, value: &str) -> Result<(), String> {
    if channel.is_empty() {
        return Err("A channel needs a name, like “hal.allowance/v1”.".to_owned());
    }
    if channel.len() > MAX_NAME {
        return Err(format!("The channel's name is longer than {MAX_NAME} bytes."));
    }
    if channel.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!("The channel {channel:?} has a space or a control character in it."));
    }
    if key.len() > MAX_KEY {
        return Err(format!("The key is longer than {MAX_KEY} bytes."));
    }
    if key.chars().any(char::is_control) {
        return Err(format!("The key {key:?} has a control character in it."));
    }
    if value.len() > MAX_VALUE {
        return Err(format!(
            "The value is {} bytes, over the {} KiB a value may take.",
            value.len(),
            MAX_VALUE / 1024
        ));
    }
    if !value.is_empty()
        && let Err(err) = serde_json::from_str::<serde::de::IgnoredAny>(value)
    {
        return Err(format!("The value isn't JSON: {err}"));
    }
    Ok(())
}

/// The host side of `publish`, for `plugin`, whose call so far asked for
/// `pending`: whether it may publish `value` for (`channel`, `key`), counting
/// what that call published already, as it lands first.
pub fn check_publish(
    store: Option<&Store>,
    plugin: &str,
    pending: &[Effect],
    (channel, key, value): (&str, &str, &str),
) -> Result<(), String> {
    check(channel, key, value)?;
    if value.is_empty() {
        return Ok(());
    }
    let pending = pending.iter().filter_map(|e| match e {
        Effect::Publish { channel, key, value, .. } => {
            Some((channel.as_str(), key.as_str(), value.len()))
        }
        _ => None,
    });
    let empty = Store::default();
    let total =
        store.unwrap_or(&empty).projected_total(plugin, pending, (channel, key, value.len()));
    if total > MAX_TOTAL { Err(over_total(total)) } else { Ok(()) }
}

/// Where a plugin's values are seen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Visibility {
    /// Everywhere, the phone included.
    App,
    /// Only by readers in this project folder (or beneath it).
    Project(PathBuf),
}

impl Visibility {
    /// Where `entry`'s values are seen: a scoped project plugin's in its
    /// project, anyone else's everywhere.
    fn of(entry: &PluginEntry) -> Self {
        match entry.project_root() {
            Some(root) if entry.scoped() => Visibility::Project(root.to_owned()),
            _ => Visibility::App,
        }
    }

    fn seen_from(&self, project: Option<&Path>) -> bool {
        match self {
            Visibility::App => true,
            Visibility::Project(root) => project.is_some_and(|p| p.starts_with(root)),
        }
    }
}

/// One plugin's values.
#[derive(Debug)]
struct Publisher {
    /// The instance whose publishes count.
    serial: u64,
    visibility: Visibility,
    /// By channel, then key.
    values: BTreeMap<String, BTreeMap<String, String>>,
    /// What they take, as counted against [`MAX_TOTAL`].
    total: usize,
}

impl Publisher {
    fn names(&self) -> BTreeSet<String> {
        self.values.keys().cloned().collect()
    }

    fn get(&self, channel: &str, key: &str) -> Option<&String> {
        self.values.get(channel)?.get(key)
    }
}

fn size(channel: &str, key: &str, value: usize) -> usize {
    channel.len() + key.len() + value
}

/// Every plugin's values, by plugin id. Knows nothing of the app, so tests
/// can drive it directly; the functions below keep it in a global and tell
/// plugins.
#[derive(Debug, Default)]
pub struct Store {
    plugins: BTreeMap<String, Publisher>,
}

impl Store {
    /// Instance `serial` serves `plugin` from now on, its values seen as
    /// `visibility`: what an earlier one published goes. The names whose
    /// values changed. Nothing changes when it's the instance serving
    /// already.
    pub fn adopt(&mut self, plugin: &str, serial: u64, visibility: Visibility) -> BTreeSet<String> {
        match self.plugins.get_mut(plugin) {
            Some(publisher) if publisher.serial == serial => BTreeSet::new(),
            Some(publisher) => {
                let names = publisher.names();
                *publisher = Publisher { serial, visibility, values: BTreeMap::new(), total: 0 };
                names
            }
            None => {
                let publisher = Publisher { serial, visibility, values: BTreeMap::new(), total: 0 };
                self.plugins.insert(plugin.to_owned(), publisher);
                BTreeSet::new()
            }
        }
    }

    /// `plugin` crashed or went: its values go, and no instance's publishes
    /// count until one takes over ([`Store::adopt`]). The names whose values
    /// changed.
    pub fn revoke(&mut self, plugin: &str) -> BTreeSet<String> {
        self.plugins.remove(plugin).map(|p| p.names()).unwrap_or_default()
    }

    /// The names `plugin` has values under.
    pub fn names_of(&self, plugin: &str) -> BTreeSet<String> {
        self.plugins.get(plugin).map(Publisher::names).unwrap_or_default()
    }

    /// What `plugin` would take in all with what it has, plus `pending`
    /// (channel, key, value bytes; later ones replacing earlier ones; 0:
    /// withdrawn), plus `value` bytes for `(channel, key)`. Costs a lookup
    /// per slot named, whatever the plugin keeps.
    pub fn projected_total<'a>(
        &self,
        plugin: &str,
        pending: impl IntoIterator<Item = (&'a str, &'a str, usize)>,
        latest: (&'a str, &'a str, usize),
    ) -> usize {
        let mut slots: BTreeMap<(&str, &str), usize> = BTreeMap::new();
        for (channel, key, value) in pending.into_iter().chain([latest]) {
            slots.insert((channel, key), value);
        }
        let publisher = self.plugins.get(plugin);
        let mut total = publisher.map_or(0, |p| p.total);
        for ((channel, key), value) in slots {
            if let Some(old) = publisher.and_then(|p| p.get(channel, key)) {
                total -= size(channel, key, old.len());
            }
            if value > 0 {
                total += size(channel, key, value);
            }
        }
        total
    }

    /// `plugin`'s instance `serial` publishes `value` for (`channel`, `key`)
    /// (empty: withdraws it). `Ok(true)` when it changed what's kept;
    /// `Err` when it was refused: the instance doesn't serve `plugin` (any
    /// more), or the limits say no.
    pub fn publish(
        &mut self,
        plugin: &str,
        serial: u64,
        channel: &str,
        key: &str,
        value: &str,
    ) -> Result<bool, String> {
        check(channel, key, value)?;
        let Some(publisher) = self.plugins.get_mut(plugin).filter(|p| p.serial == serial) else {
            return Err("it came from an instance that no longer runs".to_owned());
        };
        let old = publisher.get(channel, key).map(String::len);
        if value.is_empty() {
            let Some(old) = old else { return Ok(false) };
            if let Some(keys) = publisher.values.get_mut(channel) {
                keys.remove(key);
                if keys.is_empty() {
                    publisher.values.remove(channel);
                }
            }
            publisher.total -= size(channel, key, old);
            return Ok(true);
        }
        if publisher.get(channel, key).is_some_and(|old| old == value) {
            return Ok(false);
        }
        let total = publisher.total - old.map_or(0, |old| size(channel, key, old))
            + size(channel, key, value.len());
        if total > MAX_TOTAL {
            return Err(over_total(total));
        }
        publisher.total = total;
        let keys = publisher.values.entry(channel.to_owned()).or_default();
        keys.insert(key.to_owned(), value.to_owned());
        Ok(true)
    }

    /// What readers in `project` (none: no project) see under `channel`, by
    /// plugin id, then key, leaving out the plugins `skip` says (disabled
    /// ones).
    pub fn read(
        &self,
        channel: &str,
        project: Option<&Path>,
        skip: impl Fn(&str) -> bool,
    ) -> Vec<ChannelValue> {
        let mut out = Vec::new();
        for (plugin, publisher) in &self.plugins {
            if !publisher.visibility.seen_from(project) || skip(plugin) {
                continue;
            }
            for (key, value) in publisher.values.get(channel).into_iter().flatten() {
                out.push(ChannelValue {
                    plugin: plugin.clone(),
                    key: key.clone(),
                    value: value.clone(),
                });
            }
        }
        out
    }
}

/// Why a publish that would take `total` bytes in all is refused.
pub fn over_total(total: usize) -> String {
    format!(
        "Your values would take {total} bytes in all, over the {} KiB a plugin may publish.",
        MAX_TOTAL / 1024
    )
}

/// A name's changes waiting for the next flush.
#[derive(Debug, Default)]
struct Pending {
    /// The highest round among them.
    round: u32,
    /// Who published them (none for the host's own: withdrawals).
    plugins: BTreeSet<String>,
    /// Where the changes came from, joined: one a remote view set off
    /// makes the news a remote view's (`provenance`).
    provenance: Option<super::provenance::Captured>,
}

/// The store, and the names changed since plugins last heard (`None`: no
/// flush is due).
#[derive(Default)]
struct Channels {
    store: Store,
    pending: Option<BTreeMap<String, Pending>>,
    /// Names whose loop was logged already.
    looped: BTreeSet<String>,
}

impl Global for Channels {}

thread_local! {
    /// The round of the change being broadcast now (0: none).
    static ANSWERING: Cell<u32> = const { Cell::new(0) };
}

/// The round a publish made now is in: one more than the change being
/// broadcast, if any.
pub fn round_now() -> u32 {
    ANSWERING.get() + 1
}

/// The store, if anything was published or adopted yet.
pub fn store(cx: &App) -> Option<&Store> {
    cx.try_global::<Channels>().map(|s| &s.store)
}

/// What readers in `project` see under `channel` (see [`Store::read`]),
/// leaving out disabled plugins. Renders for the phone have no project.
pub fn published(channel: &str, project: Option<&str>, cx: &App) -> Vec<ChannelValue> {
    let Some(store) = store(cx) else { return Vec::new() };
    let project = if registry::for_phone() { None } else { project.map(Path::new) };
    let disabled = cx.try_global::<UiConfig>().map(|c| &c.disabled);
    store.read(channel, project, |plugin| disabled.is_some_and(|d| d.contains(plugin)))
}

/// Publish `value` as `plugin`'s, as a running instance of it would.
#[cfg(test)]
pub fn publish_for_test(plugin: &str, channel: &str, key: &str, value: &str, cx: &mut App) {
    let store = &mut cx.default_global::<Channels>().store;
    store.adopt(plugin, 1, Visibility::App);
    store.publish(plugin, 1, channel, key, value).unwrap();
}

/// Apply `plugin`'s `Effect::Publish`, made in `round`. A refusal goes to
/// its log: it passed the checks when it called, so only another publish
/// landing first, or a replaced instance, gets here.
pub fn apply(
    plugin: &str,
    (serial, round): (u64, u32),
    channel: &str,
    key: &str,
    value: &str,
    cx: &mut App,
) {
    // The layout's close marker is never channel state (`layout_close`).
    if channel == super::layout_close::CHANNEL {
        return;
    }
    match cx.default_global::<Channels>().store.publish(plugin, serial, channel, key, value) {
        Ok(true) => changed([channel.to_owned()].into(), round, Some(plugin), cx),
        Ok(false) => {}
        Err(err) => plugin_log!(plugin, "[plugin {plugin}] publish to {channel:?} ignored: {err}"),
    }
}

/// Whichever instance serves `plugin` now (a new build, the built-in its
/// removed copy hid) takes over its values; none: they go.
pub fn adopt_serving(plugin: &str, cx: &mut App) {
    let serving = cx.global::<PluginRegistry>().serving(plugin).and_then(|entry| {
        let serial = entry.serial?;
        Some((serial, Visibility::of(entry)))
    });
    let names = match serving {
        Some((serial, visibility)) => {
            cx.default_global::<Channels>().store.adopt(plugin, serial, visibility)
        }
        None => revoke_store(plugin, cx),
    };
    changed(names, 1, None, cx);
}

/// `plugin` crashed: its values go, and what it had on its way is ignored.
pub fn revoke(plugin: &str, cx: &mut App) {
    let names = revoke_store(plugin, cx);
    changed(names, 1, None, cx);
}

fn revoke_store(plugin: &str, cx: &mut App) -> BTreeSet<String> {
    match cx.try_global::<Channels>() {
        Some(_) => cx.global_mut::<Channels>().store.revoke(plugin),
        None => BTreeSet::new(),
    }
}

/// `plugin` was disabled or enabled again (reads go by the setting): tell
/// the readers of what it published.
pub fn announce(plugin: &str, cx: &mut App) {
    let names = store(cx).map(|s| s.names_of(plugin)).unwrap_or_default();
    changed(names, 1, None, cx);
}

/// Something the host itself says on channel `name` changed (it has no
/// values; `channel-changed` is the news): tell those who listen, a frame
/// from now.
pub fn host_changed(name: &str, cx: &mut App) {
    changed([name.to_owned()].into(), 1, None, cx);
}

/// These names' values changed, in `round` (by `plugin`): tell those who
/// listen, once each, a frame from the first change.
fn changed(names: BTreeSet<String>, round: u32, plugin: Option<&str>, cx: &mut App) {
    if names.is_empty() {
        return;
    }
    // A plugin's publish has its call's (Unknown, and warned, if nothing
    // was set); only the host's own news (withdrawals) is Local by default.
    let provenance = match plugin {
        Some(_) => super::provenance::capture(),
        None => super::provenance::capture_host_event(),
    };
    let channels = cx.default_global::<Channels>();
    let first = channels.pending.is_none();
    let pending = channels.pending.get_or_insert_default();
    for name in names {
        let entry = pending.entry(name).or_default();
        entry.round = entry.round.max(round);
        entry.plugins.extend(plugin.map(str::to_owned));
        entry.provenance = Some(entry.provenance.map_or(provenance, |p| p.join(provenance)));
    }
    if first {
        // Host-internal: `flush` restores each name's own.
        cx.spawn(async move |cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
            cx.update(flush);
        })
        .detach();
    }
}

/// Broadcast `channel-changed` for each name changed since the last flush,
/// unless its changes have answered changes too many rounds.
fn flush(cx: &mut App) {
    let channels = cx.default_global::<Channels>();
    let pending = channels.pending.take().unwrap_or_default();
    for (name, Pending { round, plugins, provenance }) in pending {
        let looped = &mut cx.default_global::<Channels>().looped;
        if round > MAX_ROUNDS {
            if looped.insert(name.clone()) {
                let plugins: Vec<&str> = plugins.iter().map(String::as_str).collect();
                log!(
                    "[channels] {name} keeps changing in answer to itself (plugins {}): not \
                     telling anyone of it",
                    plugins.join(", ")
                );
            }
            continue;
        }
        // Not looping (any more): a later loop is news again.
        looped.remove(&name);
        let outer = ANSWERING.replace(round);
        let provenance = provenance.unwrap_or(super::provenance::Captured::LOCAL);
        provenance.run(|| registry::broadcast(t::HostEvent::ChannelChanged(name), cx));
        ANSWERING.set(outer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::registry::{
        Origin,
        tests::{bare_app, entry, registry},
    };

    const A: &str = "hal.allowance/v1";

    fn names(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|&s| s.to_owned()).collect()
    }

    fn read(store: &Store, channel: &str, project: Option<&str>) -> Vec<(String, String, String)> {
        store
            .read(channel, project.map(Path::new), |_| false)
            .into_iter()
            .map(|v| (v.plugin, v.key, v.value))
            .collect()
    }

    fn row(plugin: &str, key: &str, value: &str) -> (String, String, String) {
        (plugin.to_owned(), key.to_owned(), value.to_owned())
    }

    fn store_with(plugins: &[(&str, u64, Visibility)]) -> Store {
        let mut store = Store::default();
        for (plugin, serial, visibility) in plugins {
            store.adopt(plugin, *serial, visibility.clone());
        }
        store
    }

    /// What `plugin` takes, counted from scratch.
    fn recount(store: &Store, plugin: &str) -> usize {
        store.plugins[plugin]
            .values
            .iter()
            .flat_map(|(channel, keys)| keys.iter().map(move |(k, v)| size(channel, k, v.len())))
            .sum()
    }

    #[test]
    fn values_read_back_in_plugin_then_key_order() {
        let mut store = store_with(&[("b", 1, Visibility::App), ("a", 2, Visibility::App)]);
        assert_eq!(store.publish("b", 1, A, "y", "1"), Ok(true));
        assert_eq!(store.publish("b", 1, A, "x", "2"), Ok(true));
        assert_eq!(store.publish("a", 2, A, "z", "3"), Ok(true));
        assert_eq!(store.publish("a", 2, "other/v1", "z", "4"), Ok(true));
        assert_eq!(
            read(&store, A, None),
            [row("a", "z", "3"), row("b", "x", "2"), row("b", "y", "1")]
        );
        assert_eq!(read(&store, "other/v1", None), [row("a", "z", "4")]);
        assert!(read(&store, "hal.allowance", None).is_empty(), "no prefix matches");
        let skipped: Vec<String> =
            store.read(A, None, |p| p == "a").into_iter().map(|v| v.plugin).collect();
        assert_eq!(skipped, ["b", "b"], "skipped plugins' values aren't read");
    }

    #[test]
    fn republishing_the_same_value_changes_nothing() {
        let mut store = store_with(&[("p", 1, Visibility::App)]);
        assert_eq!(store.publish("p", 1, A, "k", r#"{"used":1}"#), Ok(true));
        assert_eq!(store.publish("p", 1, A, "k", r#"{"used":1}"#), Ok(false));
        assert_eq!(store.publish("p", 1, A, "k", r#"{"used":2}"#), Ok(true));
        assert_eq!(store.publish("p", 1, A, "k", ""), Ok(true), "withdrawn");
        assert_eq!(store.publish("p", 1, A, "k", ""), Ok(false), "nothing left to withdraw");
        assert!(read(&store, A, None).is_empty());
        assert_eq!(store.names_of("p"), names(&[]), "an emptied channel goes");
    }

    #[test]
    fn project_values_are_seen_only_in_their_project() {
        let mut store = store_with(&[
            ("app", 1, Visibility::App),
            ("proj", 2, Visibility::Project(PathBuf::from("/work/proj"))),
        ]);
        store.publish("app", 1, A, "k", "1").unwrap();
        store.publish("proj", 2, A, "k", "2").unwrap();
        let both = [row("app", "k", "1"), row("proj", "k", "2")];
        assert_eq!(read(&store, A, Some("/work/proj")), both);
        assert_eq!(read(&store, A, Some("/work/proj/sub")), both, "beneath it");
        assert_eq!(read(&store, A, Some("/work/other")), [row("app", "k", "1")]);
        assert_eq!(read(&store, A, Some("/work/project")), [row("app", "k", "1")], "not a prefix");
        assert_eq!(read(&store, A, None), [row("app", "k", "1")], "no project: app-wide only");
    }

    #[test]
    fn the_phone_sees_only_app_wide_values() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let mut store = store_with(&[
                ("app", 1, Visibility::App),
                ("proj", 2, Visibility::Project("/work/proj".into())),
            ]);
            store.publish("app", 1, A, "k", "1").unwrap();
            store.publish("proj", 2, A, "k", "2").unwrap();
            cx.set_global(Channels { store, ..Channels::default() });
            assert_eq!(published(A, Some("/work/proj"), cx).len(), 2);
            let phone = registry::rendering_for_phone(|| published(A, Some("/work/proj"), cx));
            assert_eq!(phone.iter().map(|v| v.plugin.as_str()).collect::<Vec<_>>(), ["app"]);
        });
    }

    #[test]
    fn a_new_instance_takes_over_and_the_old_ones_publishes_are_ignored() {
        let mut store = store_with(&[("p", 1, Visibility::App)]);
        store.publish("p", 1, A, "k", "1").unwrap();
        store.publish("p", 1, "b/v1", "k", "1").unwrap();
        assert_eq!(store.adopt("p", 1, Visibility::App), names(&[]), "the same instance");
        assert_eq!(store.adopt("p", 2, Visibility::App), names(&[A, "b/v1"]));
        assert!(read(&store, A, None).is_empty(), "the old build's values went");
        let late = store.publish("p", 1, A, "k", r#""late""#);
        assert!(late.unwrap_err().contains("no longer runs"));
        assert!(read(&store, A, None).is_empty());
        assert_eq!(store.publish("p", 2, A, "k", r#""new""#), Ok(true));
        assert_eq!(read(&store, A, None), [row("p", "k", r#""new""#)]);
    }

    #[test]
    fn a_crash_or_removal_withdraws_everything_until_another_instance_serves() {
        let mut store = store_with(&[("p", 1, Visibility::App), ("q", 3, Visibility::App)]);
        store.publish("p", 1, A, "k", "1").unwrap();
        store.publish("q", 3, A, "k", "3").unwrap();
        assert_eq!(store.revoke("p"), names(&[A]));
        assert_eq!(read(&store, A, None), [row("q", "k", "3")], "only its own went");
        let late = store.publish("p", 1, A, "k", r#""late""#);
        assert!(late.unwrap_err().contains("no longer runs"));
        assert_eq!(store.revoke("p"), names(&[]), "nothing more to tell");
        store.adopt("p", 2, Visibility::App);
        assert_eq!(store.publish("p", 2, A, "k", "2"), Ok(true));
    }

    #[test]
    fn limits_refuse_with_a_reason() {
        let long = |n| "x".repeat(n);
        assert!(check(A, "k", "1").is_ok());
        assert!(check("", "k", "1").unwrap_err().contains("needs a name"));
        assert!(check(&long(MAX_NAME + 1), "k", "1").unwrap_err().contains("longer than"));
        assert!(check(&long(MAX_NAME), "k", "1").is_ok());
        assert!(check("a channel", "k", "1").unwrap_err().contains("space"));
        assert!(check(A, &long(MAX_KEY + 1), "1").unwrap_err().contains("key"));
        assert!(check(A, "a\nb", "1").unwrap_err().contains("control"));
        assert!(check(A, "", "1").is_ok(), "an empty key is a key");
        assert!(check(A, "k", "{not json").unwrap_err().contains("isn't JSON"));
        assert!(check(A, "k", "").is_ok(), "a withdrawal");
        let big = format!("\"{}\"", long(MAX_VALUE));
        assert!(check(A, "k", &big).unwrap_err().contains("KiB"));

        // In all: 16 values of 64 KiB, plus their names and keys, is over 1 MiB.
        let mut store = store_with(&[("p", 1, Visibility::App)]);
        let value = format!("\"{}\"", long(MAX_VALUE - 2));
        let mut refused = None;
        for n in 0..20 {
            if let Err(err) = store.publish("p", 1, A, &n.to_string(), &value) {
                refused = Some((n, err));
                break;
            }
        }
        let (n, err) = refused.expect("refused before 20");
        assert_eq!(n, 15, "the 16th");
        assert!(err.contains("in all"), "{err}");
        assert_eq!(read(&store, A, None).len(), 15, "the refused one isn't kept");
        // Replacing one counts it once.
        assert_eq!(store.publish("p", 1, A, "0", &format!("\"{}\"", long(10))), Ok(true));
        assert_eq!(store.publish("p", 1, A, "15", &value), Ok(true));
    }

    #[test]
    fn the_running_total_follows_what_is_kept() {
        let mut store = store_with(&[("p", 1, Visibility::App)]);
        store.publish("p", 1, A, "k", "1234").unwrap();
        store.publish("p", 1, A, "j", "12").unwrap();
        store.publish("p", 1, "b/v1", "k", "1").unwrap();
        store.publish("p", 1, A, "k", "1").unwrap();
        store.publish("p", 1, A, "j", "").unwrap();
        store.publish("p", 1, A, "j", "").unwrap();
        assert_eq!(store.plugins["p"].total, recount(&store, "p"));
        assert_eq!(store.plugins["p"].total, size(A, "k", 1) + size("b/v1", "k", 1));
        store.adopt("p", 2, Visibility::App);
        assert_eq!(store.plugins["p"].total, 0, "a new instance starts empty");
    }

    #[test]
    fn the_projected_total_counts_what_is_on_its_way() {
        let mut store = store_with(&[("p", 1, Visibility::App)]);
        store.publish("p", 1, A, "k", "1234").unwrap();
        let base = size(A, "k", 4);
        assert_eq!(store.projected_total("p", [], (A, "k", 2)), base - 2, "replaces it");
        assert_eq!(store.projected_total("p", [], (A, "j", 3)), base + size(A, "j", 3));
        assert_eq!(store.projected_total("p", [(A, "j", 3)], (A, "k", 0)), size(A, "j", 3));
        assert_eq!(store.projected_total("q", [], (A, "k", 1)), size(A, "k", 1));
    }

    #[test]
    fn the_host_call_counts_what_the_same_call_published() {
        let mut store = store_with(&[("p", 1, Visibility::App)]);
        let value = format!("\"{}\"", "x".repeat(MAX_VALUE - 2));
        for n in 0..14 {
            store.publish("p", 1, A, &n.to_string(), &value).unwrap();
        }
        let publish = |key: &str| Effect::Publish {
            serial: 1,
            round: 1,
            channel: A.into(),
            key: key.into(),
            value: value.clone(),
        };
        // One more fits; two more in one call don't.
        assert!(check_publish(Some(&store), "p", &[], (A, "a", &value)).is_ok());
        let pending = [Effect::RequestRender, publish("a")];
        let err = check_publish(Some(&store), "p", &pending, (A, "b", &value)).unwrap_err();
        assert!(err.contains("in all"), "{err}");
        // Withdrawing one in the same call makes room again.
        let mut freed = publish("0");
        if let Effect::Publish { value, .. } = &mut freed {
            value.clear();
        }
        let pending = [publish("a"), freed];
        assert!(check_publish(Some(&store), "p", &pending, (A, "b", &value)).is_ok());
        // The rest is checked as `check` does, and withdrawing always fits.
        assert!(check_publish(None, "p", &[], (A, "k", "{")).unwrap_err().contains("JSON"));
        let pending = [publish("a"), publish("b")];
        assert!(check_publish(Some(&store), "p", &pending, (A, "c", "")).is_ok());
    }

    /// How many `channel-changed`s went out: each moves the render epoch.
    fn broadcasts(app: &mut gpui::TestAppContext, f: impl FnOnce(&mut App)) -> u64 {
        let epoch = |app: &gpui::TestAppContext| {
            app.read(|cx| cx.try_global::<registry::RenderEpoch>().map_or(0, |e| e.0))
        };
        let before = epoch(app);
        app.update(f);
        app.executor().advance_clock(std::time::Duration::from_millis(20));
        app.run_until_parked();
        epoch(app) - before
    }

    fn plain_app() -> gpui::TestAppContext {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(PluginRegistry::default());
            cx.set_global(UiConfig::default());
            cx.default_global::<Channels>().store.adopt("p", 1, Visibility::App);
        });
        app
    }

    /// Mark `plugin` disabled or not, as `config::update` would, without
    /// saving the user's `ui.json`.
    fn set_disabled(plugin: &str, disabled: bool, cx: &mut App) {
        let mut config = cx.global::<UiConfig>().clone();
        if disabled {
            config.disabled.insert(plugin.to_owned());
        } else {
            config.disabled.remove(plugin);
        }
        cx.set_global(config);
    }

    #[test]
    fn changes_are_told_once_per_channel_a_frame_and_not_for_the_same_value() {
        let mut app = plain_app();
        let told = broadcasts(&mut app, |cx| {
            apply("p", (1, 1), A, "k", "1", cx);
            apply("p", (1, 1), A, "j", "2", cx);
            apply("p", (1, 1), A, "k", "5", cx);
            apply("p", (1, 1), "b/v1", "k", "1", cx);
        });
        assert_eq!(told, 2, "one per channel");
        assert_eq!(broadcasts(&mut app, |cx| apply("p", (1, 1), A, "k", "5", cx)), 0, "the same");
        assert_eq!(broadcasts(&mut app, |cx| apply("p", (7, 1), A, "k", "4", cx)), 0, "stale");
        assert_eq!(broadcasts(&mut app, |cx| revoke("p", cx)), 2, "crashed");
        assert_eq!(broadcasts(&mut app, |cx| revoke("p", cx)), 0, "nothing left");
        app.read(|cx| assert!(published(A, None, cx).is_empty()));
    }

    #[test]
    fn a_disabled_plugins_values_are_skipped_however_it_comes_back() {
        let mut app = plain_app();
        broadcasts(&mut app, |cx| apply("p", (1, 1), A, "k", "1", cx));
        // `set_enabled(false)`: the setting, then `announce`.
        let told = broadcasts(&mut app, |cx| {
            set_disabled("p", true, cx);
            announce("p", cx);
        });
        assert_eq!(told, 1);
        app.read(|cx| assert!(published(A, None, cx).is_empty(), "skipped while disabled"));
        // Blocked at launch, the requirements check runs `init` while it's
        // still disabled: what it publishes is kept...
        assert_eq!(broadcasts(&mut app, |cx| apply("p", (1, 1), A, "k", "2", cx)), 1);
        app.read(|cx| assert!(published(A, None, cx).is_empty()));
        // ...and `requirements::finish` enabling it by the setting alone
        // shows it, with `announce` telling readers.
        let told = broadcasts(&mut app, |cx| {
            set_disabled("p", false, cx);
            announce("p", cx);
        });
        assert_eq!(told, 1);
        app.read(|cx| {
            let values: Vec<String> = published(A, None, cx).into_iter().map(|v| v.value).collect();
            assert_eq!(values, ["2"]);
        });
    }

    #[test]
    fn changes_answering_changes_stop_after_a_few_rounds() {
        let mut app = plain_app();
        assert_eq!(round_now(), 1, "not answering anything");
        ANSWERING.set(3);
        assert_eq!(round_now(), 4, "answering a change of round 3");
        ANSWERING.set(0);
        let told = broadcasts(&mut app, |cx| apply("p", (1, MAX_ROUNDS), A, "k", "1", cx));
        assert_eq!(told, 1, "still within the limit");
        let told = broadcasts(&mut app, |cx| apply("p", (1, MAX_ROUNDS + 1), A, "k", "2", cx));
        assert_eq!(told, 0, "dropped");
        app.read(|cx| {
            assert!(cx.global::<Channels>().looped.contains(A), "logged");
            assert_eq!(published(A, None, cx)[0].value, "2", "the value is kept");
        });
        // A round past the limit doesn't hold back another name's.
        let told = broadcasts(&mut app, |cx| {
            apply("p", (1, MAX_ROUNDS + 1), A, "k", "3", cx);
            apply("p", (1, 2), "b/v1", "k", "1", cx);
        });
        assert_eq!(told, 1);
        // A frame with no loop round for it: its next loop logs again.
        broadcasts(&mut app, |cx| apply("p", (1, 1), A, "k", "4", cx));
        app.read(|cx| assert!(!cx.global::<Channels>().looped.contains(A), "cleared"));
        broadcasts(&mut app, |cx| apply("p", (1, MAX_ROUNDS + 1), A, "k", "5", cx));
        app.read(|cx| assert!(cx.global::<Channels>().looped.contains(A), "logged again"));
        // A round is the answering one only while it's broadcast.
        app.update(|cx| {
            cx.default_global::<Channels>().pending =
                Some(BTreeMap::from([(A.to_owned(), Pending { round: 5, ..Pending::default() })]));
            flush(cx);
        });
        assert_eq!(ANSWERING.get(), 0, "reset after the broadcast");
    }

    /// Astra round 5, MUST 2: a remote view's publication reaches its
    /// subscribers as a remote view's, even coalesced with a local one: a
    /// terminal plugin acting on the news can't end its shell. Local news
    /// alone can.
    #[test]
    fn a_remote_publication_reaches_subscribers_as_a_remote_views() {
        use crate::plugins::{
            provenance::{self, Provenance},
            registry::tests::{BROADCAST, HOST_HANDLER},
            runtime::HostState,
        };
        let terminal = crate::remote::closing::TERMINAL_PLUGIN;
        let opts = t::SpawnOptions {
            command: vec!["sleep".into(), "30".into()],
            cwd: std::env::temp_dir().display().to_string(),
            env: Vec::new(),
            pty: None,
        };
        crate::processes::global().spawn(terminal, "term-chan-1", opts).unwrap();
        let running = || {
            crate::processes::global()
                .list(terminal)
                .iter()
                .any(|p| p.id == "term-chan-1" && p.running)
        };
        HOST_HANDLER.with_borrow_mut(|h| {
            *h = Some(Box::new(move |event, cx| {
                if let t::HostEvent::ChannelChanged(_) = event {
                    let mut host = HostState::new(Default::default(), cx as *mut App, None);
                    host.plugin_id = terminal.into();
                    crate::processes::kill(&mut host, "term-chan-1", Some(libc::SIGKILL));
                }
            }));
        });
        let mut app = plain_app();
        BROADCAST.with_borrow_mut(Vec::clear);
        broadcasts(&mut app, |cx| {
            provenance::local(|| apply("p", (1, 1), A, "k", "1", cx));
            provenance::remote(|| apply("p", (1, 1), A, "k", "2", cx));
        });
        assert_eq!(
            BROADCAST.with_borrow_mut(std::mem::take),
            [("channel-changed", Provenance::Remote)]
        );
        assert!(running(), "the subscriber's kill was a remote view's");
        // A publish nobody marked: its news is Unknown (refused, warned),
        // never Local.
        broadcasts(&mut app, |cx| apply("p", (1, 1), A, "k", "4", cx));
        assert_eq!(
            BROADCAST.with_borrow_mut(std::mem::take),
            [("channel-changed", Provenance::Unknown)]
        );
        assert!(running(), "an unknown subscriber's kill");
        broadcasts(&mut app, |cx| provenance::local(|| apply("p", (1, 1), A, "k", "5", cx)));
        assert_eq!(
            BROADCAST.with_borrow_mut(std::mem::take),
            [("channel-changed", Provenance::Local)]
        );
        crate::processes::eventually("the local news's kill", || !running());
        HOST_HANDLER.with_borrow_mut(|h| *h = None);
        crate::processes::global().forget(terminal, "term-chan-1");
    }

    /// `plugin`'s entry in the registry, by crate key and origin.
    fn entry_mut<'a>(
        cx: &'a mut App,
        key: &str,
        origin: Origin,
    ) -> &'a mut crate::plugins::registry::PluginEntry {
        let registry = cx.global_mut::<PluginRegistry>();
        registry.entries.iter_mut().find(|e| e.key == key && e.origin == origin).unwrap()
    }

    fn values(cx: &App) -> Vec<String> {
        published(A, None, cx).into_iter().map(|v| v.value).collect()
    }

    #[test]
    fn whoever_serves_a_plugin_owns_its_values_through_loads_copies_and_removal() {
        let mut app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(UiConfig::default());
            let mut builtin = entry("files", Origin::Builtin, "hal.files");
            builtin.serial = Some(1);
            cx.set_global(registry(vec![builtin]));
        });
        // `swap_in` of the built-in alone.
        broadcasts(&mut app, |cx| {
            adopt_serving("hal.files", cx);
            apply("hal.files", (1, 1), A, "k", "1", cx);
        });
        app.read(|cx| assert_eq!(values(cx), ["1"]));
        // The user's copy loads (`swap_in`): it serves the id from now on.
        let told = broadcasts(&mut app, |cx| {
            let mut copy = entry("files", Origin::User, "hal.files");
            copy.serial = Some(2);
            cx.global_mut::<PluginRegistry>().entries.push(copy);
            adopt_serving("hal.files", cx);
            apply("hal.files", (1, 1), A, "k", "late", cx);
        });
        assert_eq!(told, 1, "the built-in's values went");
        app.read(|cx| assert!(values(cx).is_empty(), "the hidden built-in's publish is ignored"));
        broadcasts(&mut app, |cx| apply("hal.files", (2, 1), A, "k", "2", cx));
        // The built-in reloads behind its copy: the copy keeps its values.
        let told = broadcasts(&mut app, |cx| {
            entry_mut(cx, "files", Origin::Builtin).serial = Some(3);
            adopt_serving("hal.files", cx);
            apply("hal.files", (3, 1), A, "k", "3", cx);
        });
        assert_eq!(told, 0);
        app.read(|cx| assert_eq!(values(cx), ["2"]));
        // The copy is removed or reset: the built-in takes over.
        let told = broadcasts(&mut app, |cx| {
            cx.global_mut::<PluginRegistry>().entries.retain(|e| e.origin != Origin::User);
            adopt_serving("hal.files", cx);
        });
        assert_eq!(told, 1, "the copy's values went");
        broadcasts(&mut app, |cx| apply("hal.files", (3, 1), A, "k", "3", cx));
        app.read(|cx| assert_eq!(values(cx), ["3"]));
        // The last one goes: nothing serves it, and nothing counts.
        let told = broadcasts(&mut app, |cx| {
            cx.global_mut::<PluginRegistry>().entries.clear();
            adopt_serving("hal.files", cx);
            apply("hal.files", (3, 1), A, "k", "4", cx);
        });
        assert_eq!(told, 1);
        app.read(|cx| assert!(values(cx).is_empty()));
    }

    #[test]
    fn a_project_plugins_values_stay_in_its_project() {
        let mut app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(UiConfig::default());
            let mut tasks = entry("tasks", Origin::Project, "me.tasks");
            tasks.serial = Some(1);
            cx.set_global(registry(vec![tasks]));
        });
        broadcasts(&mut app, |cx| {
            adopt_serving("me.tasks", cx);
            apply("me.tasks", (1, 1), A, "k", "1", cx);
        });
        app.read(|cx| {
            assert_eq!(published(A, Some("/repo/src"), cx).len(), 1);
            assert!(published(A, Some("/elsewhere"), cx).is_empty());
            assert!(published(A, None, cx).is_empty());
        });
    }

    #[test]
    fn a_crash_withdraws_before_the_crashed_calls_own_publishes_land() {
        let mut app = bare_app();
        let publish = |value: &str| Effect::Publish {
            serial: 5,
            round: 1,
            channel: A.into(),
            key: "k".into(),
            value: value.into(),
        };
        app.update(|cx| {
            entry_mut(cx, "evil", Origin::User).serial = Some(5);
            adopt_serving("user.evil", cx);
        });
        // A call that returns: its publish lands.
        broadcasts(&mut app, |cx| registry::after_call("user.evil", false, vec![publish("1")], cx));
        app.read(|cx| assert_eq!(values(cx), ["1"]));
        // A call that crashes: what it published goes, and so does what it
        // published in that call.
        let told = broadcasts(&mut app, |cx| {
            registry::after_call("user.evil", true, vec![publish("2")], cx);
        });
        assert!(told >= 1, "readers heard it went");
        app.read(|cx| assert!(values(cx).is_empty()));
    }
}
