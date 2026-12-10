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

/// Copy-on-write plugin key-value map backed by [`Arc<BTreeMap<String, String>>`].
/// Cloning is O(1) (`Arc::clone`), so handing snapshots to [`super::kv_writer`]
/// never deep-clones on the main thread; mutations copy only when another
/// snapshot holder (such as the writer thread) still shares the map.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KvMap(Arc<BTreeMap<String, String>>);

impl KvMap {
    pub fn new(map: BTreeMap<String, String>) -> Self {
        Self(Arc::new(map))
    }

    pub fn insert(&mut self, key: String, value: String) -> Option<String> {
        Arc::make_mut(&mut self.0).insert(key, value)
    }

    pub fn remove(&mut self, key: &str) -> Option<String> {
        Arc::make_mut(&mut self.0).remove(key)
    }

    #[cfg(test)]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::ops::Deref for KvMap {
    type Target = BTreeMap<String, String>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Per-plugin key-value storage (`kv-get`/`kv-set`). A file that won't parse
/// is copied aside, as for `load`. A copy still waiting to be written goes
/// to disk first.
pub fn load_kv(plugin_key: &str) -> KvMap {
    if let Err(err) = super::kv_writer::flush(plugin_key, None) {
        plugin_log!(plugin_key, "[plugins] couldn't save its storage: {err:#}");
        // Newer than the file: the writer keeps trying to save it.
        if let Some(kv) = super::kv_writer::queued(plugin_key) {
            return kv;
        }
    }
    KvMap::new(store::load_json(&kv_path(plugin_key), SetAside::Copy).unwrap_or_default())
}

/// Save a plugin's storage, here and now (`kv_writer` calls it).
pub fn save_kv(plugin_id: &str, kv: &BTreeMap<String, String>) -> anyhow::Result<()> {
    save_json(&kv_path(plugin_id), kv)
}

/// [`save_kv`], synced to disk before it returns (`store::write_durable`):
/// for storage a plugin committed (`kv-commit`). Not on the main thread.
pub fn save_kv_durable(plugin_id: &str, kv: &BTreeMap<String, String>) -> anyhow::Result<()> {
    let path = kv_path(plugin_id);
    let bytes = serde_json::to_vec_pretty(kv)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("couldn't create {}", dir.display()))?;
    }
    store::write_durable(&path, &bytes)
}

fn save_json(path: &std::path::Path, value: &impl Serialize) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("couldn't create {}", dir.display()))?;
    }
    store::write_atomic(path, &bytes)
}

fn kv_path(plugin_id: &str) -> std::path::PathBuf {
    let safe: String = plugin_id
        .chars()
        .map(
            |c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '_' },
        )
        .collect();
    store::data_dir().join("plugin-data").join(format!("{safe}.json"))
}
