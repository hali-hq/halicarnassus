//! Per-pane UI state, keyed by each pane's layout **slot** (`view-entry.slot`,
//! e.g. `"pane-3"`), not its view id.
//!
//! A view id goes away while its workspace or tab is off screen, and comes back
//! as a fresh id when the user switches back. The slot outlives it, so keying a
//! pane's UI state (selected item, open tab, zoom, search query, folded
//! folders, split ratio) by slot keeps two panes of the same plugin independent
//! and stops workspace switches from resetting them.
//!
//! A view isn't in `host::views()` yet on its first render: until the host
//! lists it (on a later render, an event, or [`crate::HostEvent::ViewsChanged`]),
//! [`Panes`] keeps its state in an interim bucket keyed by view id and moves it
//! to the real slot once known. If that slot already had state (switching back
//! to a workspace), the existing state wins over the first-render default.
//!
//! Subscribe to [`crate::interests::Topic::Views`] and call [`Panes::sync`] (or
//! [`Panes::sync_views`] / [`Panes::sync_views_matching`]) on
//! [`crate::HostEvent::ViewsChanged`] and
//! [`crate::HostEvent::PhoneViewsChanged`], and [`Panes::learn`] at the start of
//! `render` and `handle`. Multi-surface plugins (those with drawer sections or
//! summaries alongside panes) should use [`Panes::sync_matching`] or
//! [`Panes::sync_views_matching`] so non-pane views aren't tracked as panes.
//!
//! Views another device mounted (a paired computer's pane, a phone's; they're
//! in `host::phone_views()`, with slot [`REMOTE_SLOT`]) have no slot here:
//! each keeps its state under its view id (its [`Panes::key`] is
//! `view-<id>`, [`Panes::slot`] stays `None`) for as long as it's mounted.
//! Pass [`all_views`] to the sync so they count as live, and sync on
//! `PhoneViewsChanged` too: unmounting one sends that, not `ViewsChanged`.

use std::collections::{BTreeMap, BTreeSet};

use crate::{ViewEntry, host};

/// Off-screen panes kept before [`Panes::sync`] prunes the least recently used.
pub const DEFAULT_MAX_KEPT: usize = 64;

/// Prefix of an interim key before a view's slot is known (`view-<id>`).
const INTERIM_PREFIX: &str = "view-";

/// The layout publishes here what its panes can still bring back: what
/// Back and Forward (⌘[ ⌘]) lead to, though no tab shows it now. Not
/// what ⌘Z can reopen. One value, [`KEPT_KEY`], a JSON array of references
/// (empty when nothing is kept).
/// A plugin that ends something when its last pane goes (a terminal's
/// shell) keeps what's listed here, so going back finds it still running.
pub const KEPT_CHANNEL: &str = "hal.layouts.kept/v1";
/// The plugin whose [`KEPT_CHANNEL`] value [`kept`] reads: the layout.
const LAYOUT_PLUGIN: &str = "hal.layouts";
/// The key of [`KEPT_CHANNEL`]'s one value.
pub const KEPT_KEY: &str = "references";

/// What the layout's panes keep for later ([`KEPT_CHANNEL`]); `None` until
/// the layout has said (just loaded, or reloading).
pub fn kept() -> Option<Vec<String>> {
    let value = crate::channels::published(KEPT_CHANNEL, None)
        .into_iter()
        .find(|v| v.plugin == LAYOUT_PLUGIN && v.key == KEPT_KEY)?;
    let refs = crate::json::Value::parse(&value.value)?;
    Some(refs.as_array()?.iter().filter_map(|r| r.as_str().map(str::to_owned)).collect())
}

/// The slot `host::phone_views()` gives every view another device mounted.
pub const REMOTE_SLOT: &str = "phone";

/// Every view of yours that's live: this window's (`host::views()`) and
/// those other devices mounted (`host::phone_views()`), for
/// [`Panes::sync_views`] and [`Panes::sync_views_matching`].
pub fn all_views() -> Vec<ViewEntry> {
    let mut views = host::views();
    views.extend(host::phone_views());
    views
}

/// Hear [`crate::HostEvent::PhoneViewsChanged`] from now on: the host
/// sends it only to a plugin that has read `host::phone_views()`. Call it
/// in `init` if you sync on that event, so a view another device mounts
/// and unmounts before this Mac's window changes is still forgotten.
pub fn hear_remote_views() {
    host::phone_views();
}

/// Whether `view` is in a slot of this window (not mounted by another device).
fn slotted(view: &ViewEntry) -> bool {
    !view.slot.is_empty() && view.slot != REMOTE_SLOT
}

/// Per-pane UI state `T`, keyed by layout slot with first-render fallback and
/// bounded pruning of closed panes.
#[derive(Debug, Clone)]
pub struct Panes<T> {
    /// Live view id → its pane's slot (`view-entry.slot`).
    slots: BTreeMap<u64, String>,
    /// State for panes whose slot is known, keyed by slot.
    panes: BTreeMap<String, T>,
    /// State for views seen on their first render before `host::views()` listed
    /// them, moved into `panes` once the slot is learned; and for views
    /// another device mounted, for as long as they're mounted.
    interim: BTreeMap<u64, T>,
    /// Monotonic touch order per slot, so pruning drops the oldest off-screen
    /// panes first.
    seen: BTreeMap<String, u64>,
    seq: u64,
    max_kept: usize,
}

impl<T> Default for Panes<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Panes<T> {
    /// An empty map keeping up to [`DEFAULT_MAX_KEPT`] off-screen panes.
    pub fn new() -> Self {
        Self {
            slots: BTreeMap::new(),
            panes: BTreeMap::new(),
            interim: BTreeMap::new(),
            seen: BTreeMap::new(),
            seq: 0,
            max_kept: DEFAULT_MAX_KEPT,
        }
    }

    /// Cap how many panes are kept once off screen (on-screen panes are never
    /// pruned).
    #[must_use]
    pub fn with_max_kept(mut self, max_kept: usize) -> Self {
        self.max_kept = max_kept;
        self
    }

    fn touch(&mut self, slot: &str) {
        self.seq += 1;
        if let Some(at) = self.seen.get_mut(slot) {
            *at = self.seq;
        } else {
            self.seen.insert(slot.to_owned(), self.seq);
        }
    }

    fn bind_inner(&mut self, view: u64, slot: String) -> (bool, Option<T>) {
        if slot.is_empty() {
            return (false, None);
        }
        let had = self.panes.contains_key(&slot);
        self.slots.insert(view, slot.clone());
        self.touch(&slot);
        let discarded = match self.interim.remove(&view) {
            Some(pending) if had => Some(pending),
            Some(pending) => {
                self.panes.insert(slot, pending);
                None
            }
            None => None,
        };
        (had, discarded)
    }

    /// Bind live view `view` to `slot`, moving any first-render state stored
    /// under `view` into `slot` unless `slot` already had state (e.g. a pane
    /// returning from an off-screen workspace).
    ///
    /// Returns `true` if `slot` already had saved state before this bind.
    pub fn bind(&mut self, view: u64, slot: String) -> bool {
        self.bind_inner(view, slot).0
    }

    /// Learn `view`'s slot from `host::views()`, if not already known.
    ///
    /// Cheap once learned: returns the cached slot without calling the host.
    pub fn learn(&mut self, view: u64) -> Option<&str> {
        if self.slots.contains_key(&view) {
            return self.slots.get(&view).map(String::as_str);
        }
        let views = host::views();
        self.learn_from(view, &views)
    }

    /// Learn `view`'s slot from a `views` snapshot (e.g. one you already
    /// fetched, or in tests).
    pub fn learn_from(&mut self, view: u64, views: &[ViewEntry]) -> Option<&str> {
        if !self.slots.contains_key(&view)
            && let Some(entry) = views.iter().find(|v| v.id == view && slotted(v))
        {
            self.bind(view, entry.slot.clone());
        }
        self.slots.get(&view).map(String::as_str)
    }

    /// Reconcile with [`all_views`] (this window's views and those other
    /// devices mounted) on [`crate::HostEvent::ViewsChanged`] and
    /// [`crate::HostEvent::PhoneViewsChanged`]: learn slots for `plugin`'s
    /// newly mounted views, forget dead view ids, and prune the oldest
    /// off-screen panes past `max_kept`.
    ///
    /// Returns any `(key, state)` entries that were dropped (pruned off-screen
    /// slots, dead interim views, and interim entries superseded by existing
    /// slot state) so callers can release associated host resources.
    ///
    /// Multi-surface plugins should use [`Self::sync_matching`] instead so
    /// non-pane surfaces (e.g. summaries or drawer sections) aren't tracked.
    pub fn sync(&mut self, plugin: &str) -> Vec<(String, T)> {
        let views = all_views();
        self.sync_views(&views, plugin)
    }

    /// Like [`Self::sync`], using an already-fetched `views` snapshot.
    pub fn sync_views(&mut self, views: &[ViewEntry], plugin: &str) -> Vec<(String, T)> {
        self.sync_views_matching(views, |v| v.plugin == plugin)
    }

    /// Like [`Self::sync`], tracking only views for which `keep` returns `true`
    /// (for multi-surface plugins that only want pane surfaces in `Panes`).
    pub fn sync_matching(&mut self, keep: impl FnMut(&ViewEntry) -> bool) -> Vec<(String, T)> {
        let views = all_views();
        self.sync_views_matching(&views, keep)
    }

    /// Like [`Self::sync_views`], tracking only views for which `keep` returns
    /// `true`.
    ///
    /// Returns every `(key, state)` entry dropped during reconciliation:
    /// superseded interim entries (`"view-<id>"`), dead interim views, and
    /// pruned off-screen slots.
    pub fn sync_views_matching(
        &mut self,
        views: &[ViewEntry],
        mut keep: impl FnMut(&ViewEntry) -> bool,
    ) -> Vec<(String, T)> {
        let matched: Vec<&ViewEntry> = views.iter().filter(|v| keep(v)).collect();
        let mut dropped = Vec::new();
        for v in matched.iter().filter(|v| slotted(v)) {
            if !self.slots.contains_key(&v.id) {
                let (_, discarded) = self.bind_inner(v.id, v.slot.clone());
                if let Some(state) = discarded {
                    dropped.push((format!("{INTERIM_PREFIX}{}", v.id), state));
                }
            }
        }
        let live: BTreeSet<u64> = matched.iter().map(|v| v.id).collect();
        self.slots.retain(|id, _| live.contains(id));
        let dead_interim: Vec<u64> =
            self.interim.keys().copied().filter(|id| !live.contains(id)).collect();
        for id in dead_interim {
            if let Some(state) = self.interim.remove(&id) {
                dropped.push((format!("{INTERIM_PREFIX}{id}"), state));
            }
        }
        let on_screen: BTreeSet<&str> =
            matched.iter().filter(|v| slotted(v)).map(|v| v.slot.as_str()).collect();
        for slot in &on_screen {
            if self.panes.contains_key(*slot) {
                self.touch(slot);
            }
        }
        if self.panes.len() > self.max_kept {
            let mut offscreen: Vec<(u64, String)> = self
                .panes
                .keys()
                .filter(|slot| !on_screen.contains(slot.as_str()))
                .map(|slot| (self.seen.get(slot).copied().unwrap_or(0), slot.clone()))
                .collect();
            offscreen.sort();
            let extra = self.panes.len() - self.max_kept;
            for (_, slot) in offscreen.into_iter().take(extra) {
                self.seen.remove(&slot);
                if let Some(state) = self.panes.remove(&slot) {
                    dropped.push((slot, state));
                }
            }
        }
        dropped
    }

    /// The learned slot of `view`, or `None` before it has been seen in
    /// `host::views()`, and always for a view another device mounted.
    pub fn slot(&self, view: u64) -> Option<&str> {
        self.slots.get(&view).map(String::as_str)
    }

    /// A stable string key for `view`'s element, input, list or split ids: its
    /// slot once learned, else `"view-<id>"`.
    pub fn key(&self, view: u64) -> String {
        self.slots.get(&view).cloned().unwrap_or_else(|| format!("{INTERIM_PREFIX}{view}"))
    }

    /// Resolve a key captured earlier (e.g. inside an input id or timer name):
    /// if it is an interim `"view-<id>"` key whose view has since learned its
    /// slot, returns that slot; otherwise returns `raw` unchanged.
    pub fn resolve_key(&self, raw: &str) -> String {
        if let Some(id) = raw.strip_prefix(INTERIM_PREFIX).and_then(|s| s.parse::<u64>().ok()) {
            return self.key(id);
        }
        raw.to_owned()
    }

    /// The live view currently mounted in `slot`, if any.
    pub fn view_for_slot(&self, slot: &str) -> Option<u64> {
        self.slots.iter().find_map(|(&id, s)| (s == slot).then_some(id))
    }

    /// The live view matching a [`Self::key`] string (either a slot name or a
    /// live interim `"view-<id>"`), if any.
    pub fn view_for_key(&self, key: &str) -> Option<u64> {
        if let Some(view) = self.view_for_slot(key) {
            return Some(view);
        }
        let id: u64 = key.strip_prefix(INTERIM_PREFIX)?.parse().ok()?;
        (self.slots.contains_key(&id) || self.interim.contains_key(&id)).then_some(id)
    }

    /// State for `view`'s pane, if any.
    pub fn get(&self, view: u64) -> Option<&T> {
        match self.slots.get(&view) {
            Some(slot) => self.panes.get(slot),
            None => self.interim.get(&view),
        }
    }

    /// Mutable state for `view`'s pane, if any.
    pub fn get_mut(&mut self, view: u64) -> Option<&mut T> {
        match self.slots.get(&view).cloned() {
            Some(slot) => {
                if self.panes.contains_key(&slot) {
                    self.touch(&slot);
                }
                self.panes.get_mut(&slot)
            }
            None => self.interim.get_mut(&view),
        }
    }

    /// State for `view`'s pane, inserting `f()` if none exists yet.
    pub fn get_or_insert_with(&mut self, view: u64, f: impl FnOnce() -> T) -> &mut T {
        match self.slots.get(&view).cloned() {
            Some(slot) => {
                self.touch(&slot);
                self.panes.entry(slot).or_insert_with(f)
            }
            None => self.interim.entry(view).or_insert_with(f),
        }
    }

    /// State for `view`'s pane, inserting `T::default()` if none exists yet.
    pub fn get_or_default(&mut self, view: u64) -> &mut T
    where
        T: Default,
    {
        self.get_or_insert_with(view, T::default)
    }

    /// State stored under `slot` directly.
    pub fn by_slot(&self, slot: &str) -> Option<&T> {
        self.panes.get(slot)
    }

    /// Mutable state stored under `slot` directly.
    pub fn by_slot_mut(&mut self, slot: &str) -> Option<&mut T> {
        if self.panes.contains_key(slot) {
            self.touch(slot);
        }
        self.panes.get_mut(slot)
    }

    /// State stored under a [`Self::key`] string (real slot or interim
    /// `"view-<id>"`).
    pub fn by_key(&self, key: &str) -> Option<&T> {
        if let Some(v) = self.panes.get(key) {
            return Some(v);
        }
        let id: u64 = key.strip_prefix(INTERIM_PREFIX)?.parse().ok()?;
        self.get(id)
    }

    /// Mutable state stored under a [`Self::key`] string (real slot or interim
    /// `"view-<id>"`).
    pub fn by_key_mut(&mut self, key: &str) -> Option<&mut T> {
        if self.panes.contains_key(key) {
            self.touch(key);
            return self.panes.get_mut(key);
        }
        let id: u64 = key.strip_prefix(INTERIM_PREFIX)?.parse().ok()?;
        self.get_mut(id)
    }

    /// Insert or replace state for a known slot (e.g. when restoring saved
    /// state in `init`). Empty slot names are ignored.
    pub fn insert_slot(&mut self, slot: String, value: T) {
        if slot.is_empty() {
            return;
        }
        self.touch(&slot);
        self.panes.insert(slot, value);
    }

    /// Replace the known-slot map from saved state (e.g. `session::load` or
    /// `save_state`), leaving live slot bindings untouched.
    pub fn restore(&mut self, saved: BTreeMap<String, T>) {
        self.panes.clear();
        self.seen.clear();
        for (slot, value) in saved {
            self.insert_slot(slot, value);
        }
    }

    /// Remove state for `view`'s pane (whether bound to a slot or interim).
    pub fn remove(&mut self, view: u64) -> Option<T> {
        match self.slots.get(&view).cloned() {
            Some(slot) => {
                self.seen.remove(&slot);
                self.panes.remove(&slot)
            }
            None => self.interim.remove(&view),
        }
    }

    /// The known-slot map (excludes ephemeral first-render views), suitable
    /// for persisting with `save_state` or [`crate::session`].
    pub fn slots_map(&self) -> &BTreeMap<String, T> {
        &self.panes
    }

    /// Iterate over `(slot, state)` pairs for all known slots (excludes
    /// ephemeral first-render views).
    pub fn iter_slots(&self) -> impl Iterator<Item = (&str, &T)> {
        self.panes.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Iterate mutably over `(slot, state)` pairs for all known slots without
    /// altering LRU recency (use this for off-screen cleanup during
    /// [`crate::HostEvent::ViewsChanged`]).
    pub fn iter_slots_mut(&mut self) -> impl Iterator<Item = (&str, &mut T)> {
        self.panes.iter_mut().map(|(k, v)| (k.as_str(), v))
    }

    /// Iterate over all pane states (known slots and interim first-render views).
    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.panes.values().chain(self.interim.values())
    }

    /// Iterate mutably over all pane states (known slots and interim
    /// first-render views) without altering LRU recency.
    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.panes.values_mut().chain(self.interim.values_mut())
    }

    /// Whether there are any live views currently tracked (bound to slots or
    /// interim first-render views).
    pub fn has_live_views(&self) -> bool {
        !self.slots.is_empty() || !self.interim.is_empty()
    }

    /// The [`Self::key`] of every live view (bound slots plus interim
    /// first-render views), deduplicated.
    pub fn live_keys(&self) -> Vec<String> {
        let mut keys: BTreeSet<String> = self.slots.values().cloned().collect();
        for id in self.interim.keys() {
            keys.insert(format!("{INTERIM_PREFIX}{id}"));
        }
        keys.into_iter().collect()
    }

    /// Number of stored panes (known slots plus interim views).
    pub fn len(&self) -> usize {
        self.panes.len() + self.interim.len()
    }

    /// Whether no panes are stored.
    pub fn is_empty(&self) -> bool {
        self.panes.is_empty() && self.interim.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: u64, plugin: &str, slot: &str) -> ViewEntry {
        entry_surface(id, plugin, "main", slot)
    }

    fn entry_surface(id: u64, plugin: &str, surface: &str, slot: &str) -> ViewEntry {
        ViewEntry {
            id,
            plugin: plugin.into(),
            surface: surface.into(),
            reference: String::new(),
            props: String::new(),
            parent: Some(1),
            slot: slot.into(),
        }
    }

    #[test]
    fn first_render_state_migrates_to_slot_when_learned() {
        let mut panes: Panes<String> = Panes::new();
        // First render: view 10 isn't in host::views() yet.
        assert_eq!(panes.learn_from(10, &[]), None);
        assert_eq!(panes.key(10), "view-10");
        *panes.get_or_default(10) = "hello".into();
        assert_eq!(panes.get(10).map(String::as_str), Some("hello"));
        assert_eq!(panes.by_key("view-10").map(String::as_str), Some("hello"));
        assert_eq!(panes.view_for_key("view-10"), Some(10));
        assert!(panes.slots_map().is_empty());

        // Next frame: view 10 is listed in slot "pane-3".
        let views = [entry(10, "hal.test", "pane-3")];
        assert_eq!(panes.learn_from(10, &views), Some("pane-3"));
        assert_eq!(panes.key(10), "pane-3");
        assert_eq!(panes.get(10).map(String::as_str), Some("hello"));
        assert_eq!(panes.by_slot("pane-3").map(String::as_str), Some("hello"));
        assert_eq!(panes.by_key("view-10").map(String::as_str), Some("hello"));
        assert_eq!(panes.resolve_key("view-10"), "pane-3");
        assert_eq!(panes.resolve_key("pane-3"), "pane-3");
        assert_eq!(panes.slots_map().len(), 1);
    }

    #[test]
    fn workspace_switch_keeps_existing_slot_state_over_first_render_default() {
        let mut panes: Panes<u32> = Panes::new();
        let ws1 = [entry(10, "hal.test", "pane-3")];
        panes.sync_views(&ws1, "hal.test");
        *panes.get_or_default(10) = 42;

        // Switch away: view 10 disappears, but pane-3 state survives.
        assert!(panes.sync_views(&[], "hal.test").is_empty());
        assert_eq!(panes.slot(10), None);
        assert_eq!(panes.view_for_key("view-10"), None);
        assert_eq!(panes.by_slot("pane-3"), Some(&42));

        // Switch back: new view id 25 renders before host::views() lists it.
        *panes.get_or_default(25) = 0;
        assert_eq!(panes.get(25), Some(&0));

        // ViewsChanged binds view 25 to pane-3: saved 42 wins over interim 0,
        // and the discarded interim entry is returned for resource cleanup.
        let ws1_again = [entry(25, "hal.test", "pane-3")];
        let dropped = panes.sync_views(&ws1_again, "hal.test");
        assert_eq!(dropped, vec![("view-25".to_owned(), 0)]);
        assert_eq!(panes.slot(25), Some("pane-3"));
        assert_eq!(panes.get(25), Some(&42));
        assert_eq!(panes.len(), 1);
    }

    #[test]
    fn pruning_keeps_on_screen_and_most_recently_used_offscreen() {
        let mut panes: Panes<u32> = Panes::new().with_max_kept(2);
        panes.insert_slot("pane-1".into(), 1);
        panes.insert_slot("pane-2".into(), 2);
        panes.insert_slot("pane-3".into(), 3);
        // Touch pane-1 so pane-2 is the oldest off-screen slot.
        let _ = panes.by_slot_mut("pane-1");
        // Non-touching iter_slots_mut must not disturb LRU order.
        for (_, v) in panes.iter_slots_mut() {
            *v += 10;
        }

        let views = [entry(7, "hal.test", "pane-4")];
        // First sync: 3 off-screen slots > max_kept (2), so oldest (pane-2) goes.
        let pruned = panes.sync_views(&views, "hal.test");
        assert_eq!(pruned, vec![("pane-2".to_owned(), 12)]);

        // Now pane-4 gets state (3 slots total, pane-4 on screen); next sync
        // prunes pane-3, keeping on-screen pane-4 and touched pane-1.
        *panes.get_or_default(7) = 4;
        let pruned = panes.sync_views(&views, "hal.test");
        assert_eq!(pruned, vec![("pane-3".to_owned(), 13)]);
        assert_eq!(panes.by_slot("pane-1"), Some(&11));
        assert_eq!(panes.by_slot("pane-4"), Some(&4));
    }

    #[test]
    fn a_remote_view_keeps_its_own_state_while_mounted() {
        let mut panes: Panes<u32> = Panes::new();
        let views = [entry(1, "hal.test", "pane-1"), entry(9, "hal.test", REMOTE_SLOT)];
        *panes.get_or_default(9) = 5;
        *panes.get_or_default(1) = 3;
        panes.sync_views(&views, "hal.test");
        // Not bound to the shared "phone" slot: its own, by view id.
        assert_eq!(panes.slot(9), None);
        assert_eq!(panes.key(9), "view-9");
        assert_eq!(panes.get(9), Some(&5));
        assert_eq!(panes.slot(1), Some("pane-1"));
        // A second remote view doesn't share the first's state.
        assert_eq!(panes.get(10), None);
        // Unmounted: forgotten.
        panes.sync_views(&views[..1], "hal.test");
        assert_eq!(panes.get(9), None);
        assert_eq!(panes.get(1), Some(&3));
    }

    #[test]
    fn sync_views_matching_ignores_non_pane_surfaces() {
        let mut panes: Panes<u32> = Panes::new();
        let views = [
            entry_surface(1, "hal.test", "summary", "header-1"),
            entry_surface(2, "hal.test", "pane", "pane-1"),
        ];
        panes.sync_views_matching(&views, |v| v.plugin == "hal.test" && v.surface == "pane");
        assert_eq!(panes.slot(1), None);
        assert_eq!(panes.slot(2), Some("pane-1"));
        assert!(panes.has_live_views());

        // Only summary remains -> no live pane views.
        let summary_only = [entry_surface(1, "hal.test", "summary", "header-1")];
        panes.sync_views_matching(&summary_only, |v| v.plugin == "hal.test" && v.surface == "pane");
        assert!(!panes.has_live_views());
    }

    #[test]
    fn dead_interim_views_are_cleaned_up_on_sync() {
        let mut panes: Panes<u32> = Panes::new();
        *panes.get_or_default(99) = 7;
        let dropped = panes.sync_views(&[], "hal.test");
        assert_eq!(dropped, vec![("view-99".to_owned(), 7)]);
        assert!(panes.is_empty());
        assert_eq!(panes.view_for_key("view-99"), None);
    }

    #[test]
    fn empty_slot_is_ignored() {
        let mut panes: Panes<u32> = Panes::new();
        panes.insert_slot(String::new(), 1);
        assert!(panes.is_empty());
    }
}
