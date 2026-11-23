//! Per-plugin session state (`state-get`/`state-set`/`state-keys`): kept by
//! the host in memory, so it survives hot reloads and plugin crashes, but not
//! quitting the app.
//!
//! The store is keyed by manifest id, not by instance, so a new build (or a
//! fresh instance after a crash) sees what the previous one wrote. It's
//! dropped with [`clear`] when a plugin is disabled, reset or removed.
//!
//! It lives in a process-wide static rather than a gpui `Global`: host
//! functions only get `&App`, so a global would need interior mutability
//! anyway, and this way the store needs no `cx` and is trivially testable.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{LazyLock, Mutex, MutexGuard},
};

/// Most a single plugin may keep (keys plus values, in bytes).
pub const MAX_BYTES_PER_PLUGIN: usize = 4 * 1024 * 1024;

static STORE: LazyLock<Mutex<Store>> = LazyLock::new(|| Mutex::new(Store::new(MAX_BYTES_PER_PLUGIN)));

fn store() -> MutexGuard<'static, Store> {
    // A panic while holding the lock can't leave a `Store` half-updated in a
    // way that matters (every mutation is a single map operation), so recover.
    STORE.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn get(plugin: &str, key: &str) -> Option<String> {
    store().get(plugin, key).map(str::to_owned)
}

/// Set (`Some`) or delete (`None`) a key. A write that would take the plugin
/// over [`MAX_BYTES_PER_PLUGIN`] is rejected (logged) and the old value kept.
pub fn set(plugin: &str, key: String, value: Option<String>) {
    if let Err(err) = store().set(plugin, key, value) {
        plugin_log!(plugin, "[plugin {plugin}] state-set rejected: {err}");
    }
}

pub fn keys(plugin: &str) -> Vec<String> {
    store().keys(plugin)
}

/// Everything stored, by plugin (for a restart in place; see `crate::handoff`).
pub fn export() -> HashMap<String, BTreeMap<String, String>> {
    store().plugins.iter().map(|(id, state)| (id.clone(), state.values.clone())).collect()
}

/// Put back what [`export`] gave (in a fresh process, before plugins load).
pub fn import(plugins: HashMap<String, BTreeMap<String, String>>) {
    let mut store = store();
    for (plugin, values) in plugins {
        for (key, value) in values {
            if let Err(err) = store.set(&plugin, key, Some(value)) {
                plugin_log!(plugin, "[plugin {plugin}] restoring session state: {err}");
            }
        }
    }
}

/// Drop everything a plugin stored (it was disabled, reset or removed).
pub fn clear(plugin: &str) {
    store().clear(plugin);
}

#[derive(Default)]
struct PluginState {
    values: BTreeMap<String, String>,
    bytes: usize,
}

struct Store {
    plugins: HashMap<String, PluginState>,
    cap: usize,
}

impl Store {
    fn new(cap: usize) -> Self {
        Self { plugins: HashMap::new(), cap }
    }

    fn get(&self, plugin: &str, key: &str) -> Option<&str> {
        self.plugins.get(plugin)?.values.get(key).map(String::as_str)
    }

    fn set(&mut self, plugin: &str, key: String, value: Option<String>) -> Result<(), String> {
        let Some(value) = value else {
            if let Some(state) = self.plugins.get_mut(plugin) {
                if let Some(old) = state.values.remove(&key) {
                    state.bytes -= key.len() + old.len();
                }
                if state.values.is_empty() {
                    self.plugins.remove(plugin);
                }
            }
            return Ok(());
        };
        let state = self.plugins.entry(plugin.to_owned()).or_default();
        let old = state.values.get(&key).map_or(0, |old| key.len() + old.len());
        let new = key.len() + value.len();
        let total = state.bytes - old + new;
        if total > self.cap {
            let err = format!(
                "\"{key}\" ({new} bytes) would bring this plugin's session state to {total} bytes, over the {} byte limit",
                self.cap
            );
            if state.values.is_empty() {
                self.plugins.remove(plugin);
            }
            return Err(err);
        }
        state.bytes = total;
        state.values.insert(key, value);
        Ok(())
    }

    fn keys(&self, plugin: &str) -> Vec<String> {
        self.plugins
            .get(plugin)
            .map(|s| s.values.keys().cloned().collect())
            .unwrap_or_default()
    }

    fn clear(&mut self, plugin: &str) {
        self.plugins.remove(plugin);
    }

    #[cfg(test)]
    fn bytes(&self, plugin: &str) -> usize {
        self.plugins.get(plugin).map_or(0, |s| s.bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_get_overwrite_delete() {
        let mut s = Store::new(1024);
        assert_eq!(s.get("a", "k"), None);
        s.set("a", "k".into(), Some("v1".into())).unwrap();
        assert_eq!(s.get("a", "k"), Some("v1"));
        s.set("a", "k".into(), Some("v2".into())).unwrap();
        assert_eq!(s.get("a", "k"), Some("v2"));
        assert_eq!(s.bytes("a"), 3);
        s.set("a", "k".into(), None).unwrap();
        assert_eq!(s.get("a", "k"), None);
        assert_eq!(s.bytes("a"), 0);
        // Deleting a missing key is fine.
        s.set("a", "missing".into(), None).unwrap();
        s.set("nobody", "missing".into(), None).unwrap();
    }

    #[test]
    fn plugins_are_isolated() {
        let mut s = Store::new(1024);
        s.set("a", "k".into(), Some("from a".into())).unwrap();
        s.set("b", "k".into(), Some("from b".into())).unwrap();
        assert_eq!(s.get("a", "k"), Some("from a"));
        assert_eq!(s.get("b", "k"), Some("from b"));
        s.clear("a");
        assert_eq!(s.get("a", "k"), None);
        assert_eq!(s.get("b", "k"), Some("from b"));
        assert!(s.keys("a").is_empty());
    }

    #[test]
    fn keys_are_sorted() {
        let mut s = Store::new(1024);
        for k in ["b", "c", "a"] {
            s.set("p", k.into(), Some(String::new())).unwrap();
        }
        assert_eq!(s.keys("p"), ["a", "b", "c"]);
        assert!(s.keys("other").is_empty());
    }

    #[test]
    fn cap_rejects_and_keeps_old_value() {
        let mut s = Store::new(10);
        s.set("p", "k".into(), Some("12345".into())).unwrap(); // 6 bytes
        assert!(s.set("p", "j".into(), Some("12345".into())).is_err()); // would be 12
        assert_eq!(s.get("p", "j"), None);
        assert_eq!(s.bytes("p"), 6);
        // Replacing counts the new size, not old + new.
        s.set("p", "k".into(), Some("123456789".into())).unwrap(); // 10 bytes
        assert!(s.set("p", "k".into(), Some("1234567890".into())).is_err());
        assert_eq!(s.get("p", "k"), Some("123456789"));
        // Freeing space makes room again.
        s.set("p", "k".into(), None).unwrap();
        s.set("p", "j".into(), Some("12345".into())).unwrap();
        // The cap is per plugin.
        s.set("q", "k".into(), Some("123456789".into())).unwrap();
    }

    #[test]
    fn rejected_first_write_leaves_no_entry() {
        let mut s = Store::new(4);
        assert!(s.set("p", "key".into(), Some("value".into())).is_err());
        assert!(!s.plugins.contains_key("p"));
    }

    #[test]
    fn global_functions() {
        let id = "test.session-store.global";
        set(id, "draft".into(), Some("hello".into()));
        assert_eq!(get(id, "draft").as_deref(), Some("hello"));
        assert_eq!(keys(id), ["draft"]);
        // Over the real cap: rejected, old value kept.
        set(id, "draft".into(), Some("x".repeat(MAX_BYTES_PER_PLUGIN)));
        assert_eq!(get(id, "draft").as_deref(), Some("hello"));
        clear(id);
        assert_eq!(get(id, "draft"), None);
        assert!(keys(id).is_empty());
    }
}
