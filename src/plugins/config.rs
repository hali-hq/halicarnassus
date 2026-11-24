//! User choices about the plugin UI: the active layout, disabled plugins,
//! plugins that reload live, capabilities the user allowed or declined, and projects whose plugins they
//! trust. Saved to `ui.json` in the data dir.
//! (Older files also have `regions`; they're ignored now.)

use std::collections::{BTreeMap, BTreeSet};

use gpui::{App, Global};
use serde::{Deserialize, Serialize};

use crate::store;

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct UiConfig {
    /// Qualified layout name ("hal.layouts/tiling").
    #[serde(default)]
    pub layout: Option<String>,
    /// Plugin ids the user switched off.
    #[serde(default)]
    pub disabled: BTreeSet<String>,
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

pub fn load() -> UiConfig {
    std::fs::read(path())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Change the config and save it.
pub fn update(cx: &mut App, f: impl FnOnce(&mut UiConfig)) {
    let mut config = cx.global::<UiConfig>().clone();
    f(&mut config);
    if let Ok(bytes) = serde_json::to_vec_pretty(&config) {
        let _ = std::fs::create_dir_all(store::data_dir());
        let _ = std::fs::write(path(), bytes);
    }
    cx.set_global(config);
}

/// Per-plugin key-value storage (`kv-get`/`kv-set`).
pub fn load_kv(plugin_key: &str) -> BTreeMap<String, String> {
    std::fs::read(kv_path(plugin_key))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn save_kv(plugin_id: &str, kv: &BTreeMap<String, String>) {
    let path = kv_path(plugin_id);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(kv) {
        let _ = std::fs::write(path, bytes);
    }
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
