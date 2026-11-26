//! App-wide settings, saved in `<data>/settings.json`.
//!
//! Loaded once on first use; every change is written straight back.

use std::{
    path::PathBuf,
    sync::{Mutex, OnceLock},
};

use serde::{Deserialize, Serialize};

use crate::store::SetAside;

#[derive(Serialize, Deserialize)]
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
}

/// The app's icons: the same rendered temple three ways.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppIcon {
    /// Warm light: a release's icon.
    Original,
    /// The same in a pale blue light: Halicarnassium's (built from source).
    PaleBlue,
    /// Its edges as white lines on blueprint blue.
    Blueprint,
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

fn yes() -> bool {
    true
}

fn idle_session_minutes() -> u32 {
    60
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            claude_config_dir: None,
            prompt_cache_1h: true,
            idle_session_minutes: idle_session_minutes(),
            mini_agent_model: None,
            new_thread_model: None,
            new_thread_effort: None,
            new_thread_mode: None,
            update_channel: None,
            app_icon: None,
            claude_off: false,
        }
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
}
