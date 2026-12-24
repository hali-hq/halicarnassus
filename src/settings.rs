//! App-wide settings, saved in `<data>/settings.json`.
//!
//! Loaded once on first use; every change is written straight back.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

use serde::{Deserialize, Serialize};

use crate::store::SetAside;

/// Per-project overrides saved in `<data>/settings.json`.
/// Any omitted field inherits the default (folder basename, auto-derived
/// initials, or global new-thread defaults).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSettings {
    /// Custom display name (`None`: the folder's basename).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Custom initials for the project icon badge (`None`: derived from name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initials: Option<String>,
    /// Default provider plugin id for new parentless threads (e.g. `"hal.codex"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Default qualified model id for new parentless threads (e.g. `"hal.codex:gpt-5.4"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Default reasoning effort for new parentless threads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Archive this project's threads after this many hours without
    /// activity, whatever the app-wide setting says. `Some(0)`: never.
    /// `None`: the app-wide setting (see [`auto_archive_after`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_archive_hours: Option<u32>,
    /// More folders its threads' agents may read and edit, beside the
    /// project's own (absolute paths; see [`project_folders`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_folders: Vec<PathBuf>,
}

impl ProjectSettings {
    pub fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.initials.is_none()
            && self.provider.is_none()
            && self.model.is_none()
            && self.effort.is_none()
            && self.auto_archive_hours.is_none()
            && self.extra_folders.is_empty()
    }

    pub fn has_thread_defaults(&self) -> bool {
        self.provider.is_some() || self.model.is_some() || self.effort.is_some()
    }

    /// Clean blank fields, normalize initials (trimmed, uppercase, up to 3
    /// characters), and keep `provider` consistent with `model` when both are
    /// set.
    pub fn normalized(mut self) -> Self {
        let blank = |v: Option<String>| v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        self.name = blank(self.name);
        self.initials =
            blank(self.initials).map(|s| s.chars().take(3).collect::<String>().to_uppercase());
        self.provider = blank(self.provider);
        self.model = blank(self.model).map(crate::agent::plugins::qualify_model);
        if let Some(ref model) = self.model
            && let Some(provider) = crate::agent::plugins::provider_of(model)
        {
            self.provider = Some(provider);
        }
        self.effort = blank(self.effort);
        self.auto_archive_hours = self.auto_archive_hours.map(|h| h.min(MAX_AUTO_ARCHIVE_HOURS));
        let mut seen = std::collections::HashSet::new();
        self.extra_folders = std::mem::take(&mut self.extra_folders)
            .into_iter()
            .filter_map(|f| {
                let f = PathBuf::from(f.to_string_lossy().trim());
                (f.is_absolute() && seen.insert(f.clone())).then_some(f)
            })
            .collect();
        self
    }
}

#[derive(Serialize, Deserialize)]
#[expect(clippy::struct_excessive_bools, reason = "independent user settings, one toggle each")]
pub struct Settings {
    /// The Claude config folder (see `claude::config_dir`). `None`: the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_config_dir: Option<PathBuf>,
    /// Write the prompt cache with the 1-hour lifetime instead of 5 minutes
    /// (`ENABLE_PROMPT_CACHING_1H`). On by default.
    #[serde(default = "yes")]
    pub prompt_cache_1h: bool,
    /// End a thread's agent process once it has been idle this many minutes
    /// (see `Thread::end_if_idle`); its next message starts it again. `0`:
    /// never.
    #[serde(default = "idle_session_minutes")]
    pub idle_session_minutes: u32,
    /// Archive background threads nothing has happened in for `auto_archive_hours`
    /// (see `AppState::auto_archive`). Off by default; a project can
    /// override it ([`ProjectSettings::auto_archive_hours`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_archive: bool,
    /// How long, in hours. Kept while `auto_archive` is off, so turning it
    /// back on brings back the same delay.
    #[serde(default = "auto_archive_hours")]
    pub auto_archive_hours: u32,
    /// Shared selection for the mini-agent and background completions. None follows the thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mini_agent_model: Option<String>,
    /// What new threads start with. `None`: carried over, i.e. the model and
    /// effort of the thread you're in and the mode you picked last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_thread_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_thread_effort: Option<String>,
    /// One this build doesn't know (a newer build's) reads as `None`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::store::lenient"
    )]
    pub new_thread_mode: Option<crate::agent::PermissionMode>,
    /// Where a release build looks for updates (see `updater`). `None`, or
    /// one this build doesn't know: `Production`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::store::lenient"
    )]
    pub update_channel: Option<UpdateChannel>,
    /// How a newer release goes in (see `updater`). `None`, or one this
    /// build doesn't know: `Ask`, or `Automatic` on a headless server
    /// (`updater::install_mode`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::store::lenient"
    )]
    pub update_install: Option<UpdateInstall>,
    /// The icon in the Dock, ⌘Tab and the app's own views (Settings →
    /// Appearance). `None`, or one this build doesn't know: this copy's own
    /// (`AppIcon::for_this_build`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::store::lenient"
    )]
    pub app_icon: Option<AppIcon>,
    /// Claude Code is turned off (Settings › Providers › Claude, or
    /// onboarding): its models leave the picker and new threads run on
    /// another provider. Threads already on it keep working.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub claude_off: bool,
    /// Per-project overrides keyed by project root path.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub projects: BTreeMap<PathBuf, ProjectSettings>,
    /// Remote access for paired devices (Settings → Remote; `src/remote/`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub remote_enabled: bool,
    /// The port `tailscale serve` takes for it on the Mac's tailnet name.
    /// `None`: 47443.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_port: Option<u16>,
    /// What it listens on: `"unix"` (a socket in the data folder) or
    /// `"tcp"` (`127.0.0.1:<remote_tcp_port>` behind a secret path prefix).
    /// `None`: the socket, unless `tailscale serve` can't reach it
    /// (Tailscale's sandboxed Mac app); then a free localhost port behind a
    /// secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_listen: Option<String>,
    /// With `remote_listen: "tcp"`, the port. `None`: 47444.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_tcp_port: Option<u16>,
    /// Remote access on the local network too (Settings → Remote): a
    /// listener on every interface, advertised with Bonjour. Off by default.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub remote_lan: bool,
    /// Its port. `None`: 47442.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_lan_port: Option<u16>,
    /// Other computers this one connects to as a client (Settings → Remote;
    /// `src/computers/`). Their keys are in the Keychain, never here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub computers: Vec<crate::computers::Saved>,
    /// Threads pinned in other computers' projects, by qualified project
    /// id, in order (qualified thread ids only: nothing of their content).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub remote_pins: std::collections::BTreeMap<String, Vec<String>>,
    /// New threads on other computers before their first message, oldest
    /// first: where each starts and with what, so a restart keeps them.
    /// An entry this build can't read is dropped, not the whole file.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "crate::computers::sends::lenient_drafts"
    )]
    pub remote_drafts: Vec<crate::computers::sends::SavedDraft>,
}

/// The app's icons: the same rendered temple in several settings and styles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppIcon {
    /// Warm light: a release's icon.
    Original,
    /// The same in a pale blue light: Halicarnassium's (built from source).
    PaleBlue,
    /// Its edges as white lines on blueprint blue.
    Blueprint,
    /// Perched on a craggy limestone promontory under a golden-hour sky.
    GoldenHour,
    /// Bright Mediterranean midday sun with billowing 3D cumulus clouds.
    Midday,
    /// Starlit moonlit night with warm amber firelight glowing inside the colonnade.
    Night,
    /// Brooding storm clouds, forked lightning, and rain-slicked wet stone.
    Storm,
    /// Follows the local clock across Midday, Golden hour, and Night.
    Auto,
}

/// Which releases a release build follows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UpdateChannel {
    /// The latest published GitHub release.
    #[default]
    Production,
    /// Don't check.
    Off,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UpdateInstall {
    /// Download it at once, then put it in place and restart in place once
    /// the app is idle.
    Automatic,
    /// The title row's update button (`hal.layouts`) offers it; nothing
    /// downloads until the user says so.
    #[default]
    Ask,
}

fn yes() -> bool {
    true
}

fn idle_session_minutes() -> u32 {
    60
}

fn auto_archive_hours() -> u32 {
    24 * 7
}

/// The longest auto-archive delay: a year.
pub const MAX_AUTO_ARCHIVE_HOURS: u32 = 24 * 365;

/// How long (in seconds) the threads of the project at `path` may go
/// without activity before they're archived: its own setting, else the
/// app-wide one. `None`: never.
pub fn auto_archive_after(path: &Path) -> Option<u64> {
    let (on, global, has_projects) =
        get(|s| (s.auto_archive, s.auto_archive_hours, !s.projects.is_empty()));
    let own = if has_projects { project_settings(path).auto_archive_hours } else { None };
    archive_after(own, on, global)
}

/// [`auto_archive_after`] for threads with no project: the app-wide setting.
pub fn global_auto_archive_after() -> Option<u64> {
    let (on, global) = get(|s| (s.auto_archive, s.auto_archive_hours));
    archive_after(None, on, global)
}

/// [`auto_archive_after`] from a project's own setting (`own`) and the
/// app-wide one (`on`, `global` hours).
fn archive_after(own: Option<u32>, on: bool, global: u32) -> Option<u64> {
    let hours = match own {
        Some(hours) => hours,
        None if on => global,
        None => 0,
    };
    (hours > 0).then(|| u64::from(hours) * 3600)
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            claude_config_dir: None,
            prompt_cache_1h: true,
            idle_session_minutes: idle_session_minutes(),
            auto_archive: false,
            auto_archive_hours: auto_archive_hours(),
            mini_agent_model: None,
            new_thread_model: None,
            new_thread_effort: None,
            new_thread_mode: None,
            update_channel: None,
            update_install: None,
            app_icon: None,
            claude_off: false,
            projects: BTreeMap::new(),
            remote_enabled: false,
            remote_port: None,
            remote_listen: None,
            remote_tcp_port: None,
            remote_lan: false,
            remote_lan_port: None,
            computers: Vec::new(),
            remote_pins: std::collections::BTreeMap::new(),
            remote_drafts: Vec::new(),
        }
    }
}

fn canonical_cache() -> &'static Mutex<HashMap<PathBuf, PathBuf>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, PathBuf>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Canonicalize `path` once and cache the result in memory so hot paths
/// (sidebar/workspace renders, archived thread listings, host queries) never
/// repeat filesystem syscalls for seen paths.
pub(crate) fn canonical_project_path(path: &Path) -> PathBuf {
    let mut cache = match canonical_cache().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(cached) = cache.get(path) {
        return cached.clone();
    }
    let resolved = dunce::canonicalize(path).unwrap_or_else(|_| path.components().collect());
    cache.insert(path.to_path_buf(), resolved.clone());
    if resolved != path {
        cache.insert(resolved.clone(), resolved.clone());
    }
    resolved
}

fn refresh_project_key(path: &Path) -> PathBuf {
    let resolved = dunce::canonicalize(path).unwrap_or_else(|_| path.components().collect());
    let mut cache = match canonical_cache().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    cache.insert(path.to_path_buf(), resolved.clone());
    if resolved != path {
        cache.insert(resolved.clone(), resolved.clone());
    }
    resolved
}

pub(crate) fn same_project_path(a: &Path, b: &Path) -> bool {
    a == b || canonical_project_path(a) == canonical_project_path(b)
}

/// Whether any project currently has saved overrides.
pub(crate) fn has_project_settings() -> bool {
    get(|s| !s.projects.is_empty())
}

/// Saved settings for the project at `path` (default/empty when unset).
pub fn project_settings(path: &Path) -> ProjectSettings {
    get(|s| project_settings_in(&s.projects, path))
}

/// All saved per-project settings, sorted by key.
pub fn all_project_settings() -> Vec<(PathBuf, ProjectSettings)> {
    get(|s| s.projects.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
}

/// The extra folders of the project at `path` (see
/// [`ProjectSettings::extra_folders`]), as saved: some may be gone.
pub fn project_folders(path: &Path) -> Vec<PathBuf> {
    if !has_project_settings() {
        return Vec::new();
    }
    project_settings(path).extra_folders
}

/// Save the extra folders of the project at `path`, keeping its other
/// settings. Blanks, duplicates, relative paths and the project's own
/// folder are dropped.
pub fn set_project_folders(path: &Path, folders: Vec<PathBuf>) -> Result<(), String> {
    update(|s| {
        let mut next = project_settings_in(&s.projects, path);
        next.extra_folders = folders;
        set_project_settings_in(&mut s.projects, path, next);
    })
}

/// Custom display name for the project at `path`, if set.
pub fn project_display_name(path: &Path) -> Option<String> {
    project_settings(path).name
}

/// Update saved settings for `path`, keeping its extra folders as saved (see
/// [`set_project_folders`]). Clearing every field removes the entry.
pub fn set_project_settings(path: &Path, mut next: ProjectSettings) -> Result<(), String> {
    update(|s| {
        next.extra_folders = project_settings_in(&s.projects, path).extra_folders;
        set_project_settings_in(&mut s.projects, path, next);
    })
}

fn project_settings_in(
    projects: &BTreeMap<PathBuf, ProjectSettings>,
    path: &Path,
) -> ProjectSettings {
    if projects.is_empty() {
        return ProjectSettings::default();
    }
    if let Some(found) = projects.get(path) {
        return found.clone();
    }
    let key = canonical_project_path(path);
    if let Some(found) = projects.get(&key) {
        return found.clone();
    }
    projects
        .iter()
        .find(|(k, _)| canonical_project_path(k) == key)
        .map(|(_, v)| v.clone())
        .unwrap_or_default()
}

fn set_project_settings_in(
    projects: &mut BTreeMap<PathBuf, ProjectSettings>,
    path: &Path,
    next: ProjectSettings,
) {
    let mut normalized = next.normalized();
    let key = refresh_project_key(path);
    normalized.extra_folders.retain(|f| f != path && canonical_project_path(f) != key);
    let stale: Vec<PathBuf> = projects
        .keys()
        .filter(|k| k.as_path() == path || canonical_project_path(k) == key)
        .cloned()
        .collect();
    for stale_key in stale {
        projects.remove(&stale_key);
    }
    if !normalized.is_empty() {
        projects.insert(key, normalized);
    }
}

fn path() -> PathBuf {
    crate::store::data_dir().join("settings.json")
}

fn settings() -> &'static Mutex<Settings> {
    static SETTINGS: OnceLock<Mutex<Settings>> = OnceLock::new();
    // A file that won't parse is copied aside before a change is saved over
    // it (`load_json`).
    SETTINGS.get_or_init(|| {
        Mutex::new(crate::store::load_json(&path(), SetAside::Copy).unwrap_or_default())
    })
}

/// Read a setting.
pub fn get<T>(read: impl FnOnce(&Settings) -> T) -> T {
    match settings().lock() {
        Ok(settings) => read(&settings),
        Err(poisoned) => read(&poisoned.into_inner()),
    }
}

/// Change settings and save them.
pub fn update(change: impl FnOnce(&mut Settings)) -> Result<(), String> {
    let mut settings = settings().lock().map_err(|_| "settings lock poisoned".to_owned())?;
    change(&mut settings);
    let bytes = serde_json::to_vec_pretty(&*settings).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(crate::store::data_dir())
        .map_err(anyhow::Error::from)
        .and_then(|()| crate::store::write_atomic(&path(), &bytes))
        .map_err(|e| format!("{e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `p`, a POSIX absolute path, made absolute on this platform too
    /// (`C:/q` on Windows, where `/q` has no drive).
    fn abs(p: &str) -> String {
        if cfg!(windows) { format!("C:{p}") } else { p.to_owned() }
    }

    #[test]
    fn old_files_get_the_1h_cache() {
        let s: Settings = serde_json::from_str(r#"{"claude_config_dir":"/x"}"#).unwrap();
        assert!(s.prompt_cache_1h);
        assert_eq!(s.claude_config_dir, Some(PathBuf::from("/x")));
        let s: Settings = serde_json::from_str(r#"{"prompt_cache_1h":false}"#).unwrap();
        assert!(!s.prompt_cache_1h);
    }

    #[test]
    fn a_newer_builds_mode_doesnt_reset_the_settings() {
        let s: Settings =
            serde_json::from_str(r#"{"new_thread_mode":"Yolo","idle_session_minutes":5}"#).unwrap();
        assert_eq!(s.new_thread_mode, None);
        assert_eq!(s.idle_session_minutes, 5);
        let s: Settings = serde_json::from_str(r#"{"new_thread_mode":"Ask"}"#).unwrap();
        assert_eq!(s.new_thread_mode, Some(crate::agent::PermissionMode::Ask));
    }

    #[test]
    fn idle_sessions_end_after_an_hour_unless_set() {
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(s.idle_session_minutes, 60);
        assert_eq!(Settings::default().idle_session_minutes, 60);
        let s: Settings = serde_json::from_str(r#"{"idle_session_minutes":0}"#).unwrap();
        assert_eq!(s.idle_session_minutes, 0);
    }

    #[test]
    fn auto_archive_is_off_with_a_week_kept_unless_set() {
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert!(!s.auto_archive);
        assert_eq!(s.auto_archive_hours, 168);
        let s: Settings =
            serde_json::from_str(r#"{"auto_archive":true,"auto_archive_hours":12}"#).unwrap();
        assert!(s.auto_archive);
        assert_eq!(s.auto_archive_hours, 12);
        // Only a project's own `Some(0)` says never; unset keeps it out of the file.
        assert!(
            ProjectSettings { auto_archive_hours: Some(0), ..Default::default() }
                .normalized()
                .auto_archive_hours
                .is_some()
        );
        assert!(ProjectSettings::default().is_empty());
    }

    #[test]
    fn a_projects_own_auto_archive_wins() {
        // Unset: the app-wide setting, when it's on.
        assert_eq!(archive_after(None, false, 24), None);
        assert_eq!(archive_after(None, true, 24), Some(24 * 3600));
        // Its own delay, even with the app-wide one off.
        assert_eq!(archive_after(Some(2), false, 24), Some(2 * 3600));
        // Never, even with it on.
        assert_eq!(archive_after(Some(0), true, 24), None);
        assert_eq!(archive_after(None, true, 0), None);
    }

    /// A plugin saving the other settings (`set-project-settings`, whose
    /// record has no folders) keeps them.
    #[test]
    fn saving_other_settings_keeps_the_extra_folders() {
        let path = std::env::temp_dir().join(format!("hal-proj-{}", uuid::Uuid::new_v4()));
        let one = PathBuf::from(abs("/q/one"));
        set_project_folders(&path, vec![one.clone()]).unwrap();
        let renamed = ProjectSettings { name: Some("App".into()), ..ProjectSettings::default() };
        set_project_settings(&path, renamed).unwrap();
        let got = project_settings(&path);
        assert_eq!(got.name.as_deref(), Some("App"));
        assert_eq!(got.extra_folders, [one.clone()]);
        // Clearing the rest keeps them too; clearing them is its own call.
        set_project_settings(&path, ProjectSettings::default()).unwrap();
        assert_eq!(project_folders(&path), [one]);
        set_project_folders(&path, Vec::new()).unwrap();
        assert_eq!(project_settings(&path), ProjectSettings::default());
    }

    #[test]
    fn extra_folders_are_cleaned_and_kept_on_their_own() {
        let mut map = BTreeMap::new();
        let own = abs("/nonexistent/hal-proj-folders");
        let path = PathBuf::from(&own);
        let (one, two) = (abs("/q/one"), abs("/q/two"));
        let folders = [&*one, &format!(" {two} "), &one, "relative", "", &own];
        set_project_settings_in(
            &mut map,
            &path,
            ProjectSettings {
                extra_folders: folders.iter().map(PathBuf::from).collect(),
                ..ProjectSettings::default()
            },
        );
        // No other setting, yet it's kept.
        let got = project_settings_in(&map, &path);
        assert_eq!(got.extra_folders, [PathBuf::from(&one), PathBuf::from(&two)]);
        // Saved and read back; an older file without them reads as none.
        let json = serde_json::to_value(&got).unwrap();
        assert_eq!(json, serde_json::json!({"extra_folders": [one, two]}));
        let older: ProjectSettings = serde_json::from_str(r#"{"name": "App"}"#).unwrap();
        assert!(older.extra_folders.is_empty());
        // Clearing them leaves nothing saved.
        set_project_settings_in(&mut map, &path, ProjectSettings::default());
        assert!(map.is_empty());
    }

    #[test]
    fn project_settings_normalize_and_prune_empty() {
        let mut map = BTreeMap::new();
        let path = PathBuf::from("/nonexistent/hal-proj-a");
        set_project_settings_in(
            &mut map,
            &path,
            ProjectSettings {
                name: Some("  Core App  ".into()),
                initials: Some(" abcd ".into()),
                provider: Some("hal.claude".into()),
                model: Some("hal.codex:gpt-5.4".into()),
                effort: Some(" high ".into()),
                auto_archive_hours: Some(u32::MAX),
                extra_folders: Vec::new(),
            },
        );
        let got = project_settings_in(&map, &path);
        assert_eq!(got.name.as_deref(), Some("Core App"));
        assert_eq!(got.initials.as_deref(), Some("ABC"));
        // Provider follows the qualified model's provider.
        assert_eq!(got.provider.as_deref(), Some("hal.codex"));
        assert_eq!(got.model.as_deref(), Some("hal.codex:gpt-5.4"));
        assert_eq!(got.effort.as_deref(), Some("high"));
        assert_eq!(got.auto_archive_hours, Some(MAX_AUTO_ARCHIVE_HOURS));

        // Clearing every field removes the entry.
        set_project_settings_in(&mut map, &path, ProjectSettings::default());
        assert!(map.is_empty());
        assert_eq!(project_settings_in(&map, &path), ProjectSettings::default());

        // Legacy Settings JSON without `projects` still loads cleanly.
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert!(s.projects.is_empty());
    }

    #[test]
    #[cfg_attr(windows, ignore = "assumes POSIX paths, symlinks or the Mac's modifiers (#531)")]
    fn project_settings_match_canonical_and_symlink_paths() {
        let tmp = std::env::temp_dir().join(format!("hal-ps-{}", uuid::Uuid::new_v4()));
        let real = tmp.join("real");
        let link = tmp.join("link");
        std::fs::create_dir_all(&real).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let mut map = BTreeMap::new();
        set_project_settings_in(
            &mut map,
            &link,
            ProjectSettings {
                provider: Some("hal.codex".into()),
                effort: Some("high".into()),
                ..Default::default()
            },
        );
        assert_eq!(map.len(), 1);
        let from_real = project_settings_in(&map, &real);
        let from_link = project_settings_in(&map, &link);
        assert_eq!(from_real.provider.as_deref(), Some("hal.codex"));
        assert_eq!(from_real, from_link);

        // Updating via real path replaces rather than duplicating.
        set_project_settings_in(
            &mut map,
            &real,
            ProjectSettings { name: Some("Renamed".into()), ..Default::default() },
        );
        assert_eq!(map.len(), 1);
        assert_eq!(project_settings_in(&map, &link).name.as_deref(), Some("Renamed"));
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}
