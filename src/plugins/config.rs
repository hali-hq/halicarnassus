//! User choices about the plugin UI: the active layout, disabled plugins,
//! plugins that reload live, capabilities the user allowed or declined, and projects whose plugins they
//! trust. Saved to `ui.json` in the data dir.
//! (Older files also have `regions`; they're ignored now.)

use std::collections::{BTreeMap, BTreeSet};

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
    // Which layout runs (the selected one, or the copy of it that's
    // active): this computer's own terminal closes settling under the one
    // before don't go on, even if it's selected again before they settle.
    // Only asked while one is settling.
    let before =
        crate::remote::closing::settling(cx).then(|| crate::remote::closing::layout_identity(cx));
    cx.set_global(config);
    if before.is_some_and(|before| crate::remote::closing::layout_identity(cx) != before) {
        crate::remote::closing::layout_selection_changed(cx);
    }
}

/// Per-plugin key-value storage (`kv-get`/`kv-set`). A copy still waiting
/// to be written goes to disk first. A file that's there but can't be read
/// loads as [`KV_UNREADABLE`]'s alone: that map, and every copy of it the
/// plugin saves, never writes over the file ([`Lost`]).
pub fn load_kv(plugin_key: &str) -> BTreeMap<String, String> {
    if let Err(err) = super::kv_writer::flush(plugin_key, None) {
        plugin_log!(plugin_key, "[plugins] couldn't save its storage: {err:#}");
        // Newer than the file: the writer keeps trying to save it.
        if let Some(kv) = super::kv_writer::queued(plugin_key) {
            return kv;
        }
    }
    let path = kv_path(plugin_key);
    let (kind, why) = match std::fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(kv) => return kv,
            Err(err) => (Lost::UNPARSABLE, format!("couldn't parse {}: {err}", path.display())),
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return BTreeMap::new(),
        Err(err) => (Lost::UNREAD, format!("couldn't read {}: {err}", path.display())),
    };
    plugin_log!(plugin_key, "[plugins] its storage: {why}; it's left as it is");
    // Not a fresh install: the plugin hears that it was lost
    // (`hal_sdk::KV_UNREADABLE`). The mark is never saved ([`saved`]).
    static LOADS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let load = LOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    BTreeMap::from([(KV_UNREADABLE.to_owned(), format!("{kind} {load}: {why}"))])
}

/// `hal_sdk::KV_UNREADABLE`: in a plugin's storage that was there but
/// couldn't be read ([`load_kv`]).
pub const KV_UNREADABLE: &str = "hal.storage-unreadable";

/// How a load that couldn't read a plugin's storage file lets the copies
/// of its map write: the map carries it, in [`KV_UNREADABLE`]'s value
/// (`<kind> <load>: <why>`), so only that load's copies are bound by it,
/// and another load that read the file whole writes as usual.
/// - `unread`: the file couldn't be read (a transient error, say). Its
///   copies are never written: what the plugin sets stays in memory, and
///   the next load reads the file whole.
/// - `unparsable`: it reads but won't parse. The first save moves it aside
///   (`<name>.json.unreadable-<unix time>[-n]`, never over another) and
///   writes; later saves of that load write. One that parses again by then
///   (recovered meanwhile) isn't written over.
struct Lost;

impl Lost {
    const UNREAD: &str = "unread";
    const UNPARSABLE: &str = "unparsable";
}

/// The `unparsable` loads whose file was moved aside: their copies write.
fn adopted() -> std::sync::MutexGuard<'static, std::collections::HashSet<String>> {
    static ADOPTED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::LazyLock::new(Default::default);
    ADOPTED.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether `kv` (a copy of `plugin_id`'s map) may be written to `path`
/// now ([`Lost`]). Reads the disk (and may move the file aside) only for
/// a copy of a load that couldn't read it.
fn may_write(
    plugin_id: &str,
    path: &std::path::Path,
    kv: &BTreeMap<String, String>,
) -> anyhow::Result<bool> {
    let Some(mark) = kv.get(KV_UNREADABLE) else { return Ok(true) };
    let load = mark.split(':').next().unwrap_or_default();
    if !load.starts_with(Lost::UNPARSABLE) {
        return Ok(false);
    }
    if adopted().contains(load) {
        return Ok(true);
    }
    let parses = std::fs::read(path)
        .ok()
        .is_some_and(|b| serde_json::from_slice::<BTreeMap<String, String>>(&b).is_ok());
    if parses {
        plugin_log!(plugin_id, "[plugins] its storage reads again: this load's copy isn't saved");
        return Ok(false);
    }
    if let Some(aside) = store::keep_aside(path)? {
        plugin_log!(
            plugin_id,
            "[plugins] its storage that couldn't be read is kept at {}",
            aside.display()
        );
    }
    adopted().insert(load.to_owned());
    Ok(true)
}

/// Save a plugin's storage, here and now (`kv_writer` calls it). A copy of
/// a load that couldn't read the file isn't written ([`Lost`]).
pub fn save_kv(plugin_id: &str, kv: &BTreeMap<String, String>) -> anyhow::Result<()> {
    save_kv_if_written(plugin_id, kv).map(drop)
}

/// [`save_kv`], for a change someone waits on: an error if it isn't
/// written (a copy of a load that couldn't read the file).
pub fn save_kv_or_refuse(plugin_id: &str, kv: &BTreeMap<String, String>) -> anyhow::Result<()> {
    if !save_kv_if_written(plugin_id, kv)? {
        anyhow::bail!("its storage couldn't be read, so it isn't written until it can");
    }
    Ok(())
}

/// [`save_kv`], and whether it wrote.
fn save_kv_if_written(plugin_id: &str, kv: &BTreeMap<String, String>) -> anyhow::Result<bool> {
    let path = kv_path(plugin_id);
    if !may_write(plugin_id, &path, kv)? {
        return Ok(false);
    }
    save_json(&path, &saved(kv)).map(|()| true)
}

/// What of `kv` goes to disk: all but [`KV_UNREADABLE`], which only says
/// how one load went.
fn saved(kv: &BTreeMap<String, String>) -> std::borrow::Cow<'_, BTreeMap<String, String>> {
    if kv.contains_key(KV_UNREADABLE) {
        let mut kv = kv.clone();
        kv.remove(KV_UNREADABLE);
        std::borrow::Cow::Owned(kv)
    } else {
        std::borrow::Cow::Borrowed(kv)
    }
}

/// [`save_kv`], synced to disk before it returns (`store::write_durable`):
/// for storage a plugin committed (`kv-commit`). Not on the main thread.
/// A copy that isn't written isn't durable: an error.
pub fn save_kv_durable(plugin_id: &str, kv: &BTreeMap<String, String>) -> anyhow::Result<()> {
    let path = kv_path(plugin_id);
    if !may_write(plugin_id, &path, kv)? {
        anyhow::bail!("its storage couldn't be read at load, so it isn't written until it can");
    }
    let bytes = serde_json::to_vec_pretty(&*saved(kv))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn kv(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    /// `id`'s files: its storage and what was kept aside.
    fn files(id: &str) -> Vec<std::path::PathBuf> {
        let path = kv_path(id);
        std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_string_lossy().contains(id))
            .collect()
    }

    fn clean(id: &str) {
        for file in files(id) {
            std::fs::remove_file(file).unwrap();
        }
    }

    fn aside(id: &str) -> Vec<String> {
        let mut kept: Vec<String> = files(id)
            .into_iter()
            .filter(|p| p.to_string_lossy().contains(".json.unreadable-"))
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect();
        kept.sort();
        kept
    }

    /// Storage that won't parse isn't a fresh install: the plugin finds
    /// [`KV_UNREADABLE`] alone, and the first save keeps the file aside
    /// whole before writing; the mark is never saved. Two in a row (the
    /// same second) are both kept.
    #[test]
    fn storage_that_wont_parse_is_kept_aside_before_a_save() {
        let id = format!("test.config.unparsable-{}", uuid::Uuid::new_v4());
        let path = kv_path(&id);
        assert_eq!(load_kv(&id), BTreeMap::new(), "missing: a fresh install");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for (i, original) in ["{\"accounts_used\": \"1\", oops", "{second"].iter().enumerate() {
            std::fs::write(&path, original).unwrap();
            let mut loaded = load_kv(&id);
            assert_eq!(loaded.keys().collect::<Vec<_>>(), [KV_UNREADABLE]);
            loaded.insert("cache".into(), i.to_string());
            save_kv(&id, &loaded).unwrap();
            loaded.insert("more".into(), "1".into());
            save_kv(&id, &loaded).unwrap();
            assert_eq!(load_kv(&id), kv(&[("cache", &i.to_string()), ("more", "1")]));
        }
        assert_eq!(aside(&id), ["{\"accounts_used\": \"1\", oops", "{second"]);
        clean(&id);
    }

    /// A load that couldn't read the file never writes over it, even after
    /// another load read it whole: the original bytes stay, a durable save
    /// of that load's copy fails, and the other load's copy writes.
    #[cfg(unix)]
    #[test]
    fn a_load_that_couldnt_read_never_writes() {
        use std::os::unix::fs::PermissionsExt as _;
        let id = format!("test.config.unread-{}", uuid::Uuid::new_v4());
        let path = kv_path(&id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let original = kv(&[("accounts", "{…}"), ("accounts_used", "1")]);
        save_kv(&id, &original).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&path).is_ok() {
            // Run as a user who reads anything: nothing to test here.
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            clean(&id);
            return;
        }
        let mut first = load_kv(&id);
        assert_eq!(first.keys().collect::<Vec<_>>(), [KV_UNREADABLE]);
        first.insert("enabled".into(), "1".into());
        save_kv(&id, &first).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let second = load_kv(&id);
        assert_eq!(second, original, "read whole once it can be");
        save_kv(&id, &first).unwrap();
        assert!(save_kv_or_refuse(&id, &first).is_err(), "not written: an error");
        assert!(save_kv_durable(&id, &first).is_err(), "not written, so not durable");
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "the original bytes");
        save_kv(&id, &kv(&[("a", "1")])).unwrap();
        assert_eq!(load_kv(&id), kv(&[("a", "1")]), "a load that read it writes");
        clean(&id);
    }
}
