//! User choices about the plugin UI: the active layout, disabled plugins,
//! plugins that reload live, capabilities the user allowed or declined, and projects whose plugins they
//! trust. Saved to `ui.json` in the data dir.
//! (Older files also have `regions`; they're ignored now.)

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::Context as _;
use gpui::{App, Global};
use serde::{Deserialize, Serialize};

use crate::store::{self, SetAside};

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct UiConfig {
    /// Qualified layout name ("hal.layouts/tiling").
    #[serde(default)]
    pub layout: Option<String>,
    /// Plugin ids the user switched off.
    #[serde(default)]
    pub disabled: BTreeSet<String>,
    /// Last verified prerequisite declarations, rechecked on explicit enable or a setup error.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub verified_requirements: BTreeMap<String, Vec<String>>,
    /// Plugin ids that reload as soon as their source is saved. Others
    /// wait for their changes to be published (`hal build`, Load changes).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub live_reload: BTreeSet<String>,
    /// Project folder → "project-plugins" → whether the user trusts its
    /// plugins (`grants::project_trust`). Missing: not asked yet. Older files
    /// also keep plugin grants here under manifest ids; they move to
    /// `grants` (`grants::adopt_legacy`).
    #[serde(default)]
    pub capabilities: BTreeMap<String, BTreeMap<String, bool>>,
    /// Who a grant is for (`grants::Grantee::config_key`: "builtin:files",
    /// "user:<crate>", "project:<crate>@<folder>") → capability ("process")
    /// → whether the user allowed it. Missing: not asked yet.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub grants: BTreeMap<String, BTreeMap<String, bool>>,
    /// Keybinding id → the keys the user chose instead of its defaults
    /// (empty: unbound). See `keys.rs`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub keybindings: BTreeMap<String, Vec<String>>,
}

impl Global for UiConfig {}

fn path() -> std::path::PathBuf {
    store::data_dir().join("ui.json")
}

/// The saved config. One that won't parse is copied aside (`store::load_json`),
/// so saving a change over it doesn't lose the user's grants and keys.
pub fn load() -> UiConfig {
    store::load_json(&path(), SetAside::Copy).unwrap_or_default()
}

/// Change the config and save it. A failed save is logged; the change
/// still applies to this run.
pub fn update(cx: &mut App, f: impl FnOnce(&mut UiConfig)) {
    let mut config = cx.global::<UiConfig>().clone();
    f(&mut config);
    if let Err(err) = save_json(&path(), &config) {
        log!("[config] couldn't save the UI config: {err:#}");
    }
    cx.set_global(config);
}

/// Prefix for cache-only plugin KV keys stored in a sibling `<safe>.cache.json`
/// file so small non-cache writes never rewrite large cached payloads.
pub const CACHE_PREFIX: &str = "cache:";

/// Whether `key` lives in the plugin's sibling `<safe>.cache.json` file.
pub fn is_cache_key(key: &str) -> bool {
    key.starts_with(CACHE_PREFIX)
}

/// Which partitions of a plugin's [`KvMap`] have unsaved changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KvDirty {
    pub main: bool,
    pub cache: bool,
}

impl KvDirty {
    pub const NONE: Self = Self { main: false, cache: false };
    #[cfg(test)]
    pub const MAIN: Self = Self { main: true, cache: false };
    #[cfg(test)]
    pub const CACHE: Self = Self { main: false, cache: true };
    pub const ALL: Self = Self { main: true, cache: true };

    pub const fn any(self) -> bool {
        self.main || self.cache
    }

    pub fn merge(&mut self, other: Self) {
        self.main |= other.main;
        self.cache |= other.cache;
    }
}

/// Copy-on-write plugin key-value map split into two [`Arc<BTreeMap<String, String>>`]
/// partitions: `main` (persisted to `<safe>.json`) and `cache` (`cache:` keys,
/// persisted to `<safe>.cache.json`).
/// Cloning is O(1) (`Arc::clone`), so handing snapshots to [`super::kv_writer`]
/// never deep-clones on the main thread; mutations copy only the touched
/// partition when another snapshot holder (such as the writer thread) still
/// shares it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KvMap {
    main: Arc<BTreeMap<String, String>>,
    cache: Arc<BTreeMap<String, String>>,
}

impl KvMap {
    pub fn new(map: BTreeMap<String, String>) -> Self {
        let mut main = BTreeMap::new();
        let mut cache = BTreeMap::new();
        for (k, v) in map {
            if is_cache_key(&k) {
                cache.insert(k, v);
            } else {
                main.insert(k, v);
            }
        }
        Self::from_parts(main, cache)
    }

    fn from_parts(main: BTreeMap<String, String>, cache: BTreeMap<String, String>) -> Self {
        Self { main: Arc::new(main), cache: Arc::new(cache) }
    }

    pub fn get(&self, key: &str) -> Option<&String> {
        if is_cache_key(key) { self.cache.get(key) } else { self.main.get(key) }
    }

    pub fn contains_key(&self, key: &str) -> bool {
        if is_cache_key(key) { self.cache.contains_key(key) } else { self.main.contains_key(key) }
    }

    pub fn insert(&mut self, key: String, value: String) -> Option<String> {
        if is_cache_key(&key) {
            Arc::make_mut(&mut self.cache).insert(key, value)
        } else {
            Arc::make_mut(&mut self.main).insert(key, value)
        }
    }

    pub fn remove(&mut self, key: &str) -> Option<String> {
        if is_cache_key(key) {
            Arc::make_mut(&mut self.cache).remove(key)
        } else {
            Arc::make_mut(&mut self.main).remove(key)
        }
    }

    pub fn main(&self) -> &BTreeMap<String, String> {
        &self.main
    }

    pub fn cache(&self) -> &BTreeMap<String, String> {
        &self.cache
    }

    #[cfg(test)]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        self.main_ptr_eq(other) && self.cache_ptr_eq(other)
    }

    #[cfg(test)]
    pub fn main_ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.main, &other.main)
    }

    #[cfg(test)]
    pub fn cache_ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.cache, &other.cache)
    }
}

/// Per-plugin key-value storage (`kv-get`/`kv-set`). Loads `<safe>.json` and
/// (when present) `<safe>.cache.json`. A file that won't parse is copied aside,
/// as for `load`, without affecting the other file. A copy still waiting to be
/// written goes to disk first.
pub fn load_kv(plugin_key: &str) -> KvMap {
    if let Err(err) = super::kv_writer::flush(plugin_key, None) {
        plugin_log!(plugin_key, "[plugins] couldn't save its storage: {err:#}");
        // Newer than the file: the writer keeps trying to save it.
        if let Some(kv) = super::kv_writer::queued(plugin_key) {
            return kv;
        }
    }
    let mut main: BTreeMap<String, String> =
        store::load_json(&kv_path(plugin_key), SetAside::Copy).unwrap_or_default();
    let mut cache: BTreeMap<String, String> =
        store::load_json(&kv_cache_path(plugin_key), SetAside::Copy).unwrap_or_default();
    // Migrate any `cache:` keys found in `<safe>.json` into the cache partition
    // so `KvMap::get` always finds them.
    let misplaced: Vec<String> = main.keys().filter(|k| is_cache_key(k)).cloned().collect();
    for key in misplaced {
        if let Some(val) = main.remove(&key) {
            cache.entry(key).or_insert(val);
        }
    }
    KvMap::from_parts(main, cache)
}

/// Save the `dirty` partitions of a plugin's storage (`kv_writer` calls it).
/// When `durable` is true, each written file is synced to disk before returning
/// (`store::write_durable`). On error, returns the partitions still unsaved.
pub fn save_kv_parts(
    plugin_id: &str,
    kv: &KvMap,
    dirty: KvDirty,
    durable: bool,
) -> Result<(), (KvDirty, anyhow::Error)> {
    let mut remaining = dirty;
    if remaining.main {
        let path = kv_path(plugin_id);
        let res =
            if durable { save_json_durable(&path, kv.main()) } else { save_json(&path, kv.main()) };
        if let Err(err) = res {
            return Err((remaining, err));
        }
        remaining.main = false;
    }
    if remaining.cache {
        let path = kv_cache_path(plugin_id);
        let res =
            if kv.cache().is_empty() {
                match std::fs::remove_file(&path) {
                    Ok(()) => Ok(()),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(err) => Err(anyhow::Error::new(err)
                        .context(format!("couldn't remove {}", path.display()))),
                }
            } else if durable {
                save_json_durable(&path, kv.cache())
            } else {
                save_json(&path, kv.cache())
            };
        if let Err(err) = res {
            return Err((remaining, err));
        }
    }
    Ok(())
}

fn save_json(path: &std::path::Path, value: &impl Serialize) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("couldn't create {}", dir.display()))?;
    }
    store::write_atomic(path, &bytes)
}

fn save_json_durable(path: &std::path::Path, value: &impl Serialize) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("couldn't create {}", dir.display()))?;
    }
    store::write_durable(path, &bytes)
}

fn safe_plugin_id(plugin_id: &str) -> String {
    plugin_id
        .chars()
        .map(
            |c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '_' },
        )
        .collect()
}

pub(super) fn kv_path(plugin_id: &str) -> std::path::PathBuf {
    let safe = safe_plugin_id(plugin_id);
    store::data_dir().join("plugin-data").join(format!("{safe}.json"))
}

pub(super) fn kv_cache_path(plugin_id: &str) -> std::path::PathBuf {
    let safe = safe_plugin_id(plugin_id);
    store::data_dir().join("plugin-data").join(format!("{safe}.cache.json"))
}
