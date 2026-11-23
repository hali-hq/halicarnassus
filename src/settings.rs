//! App-wide settings, saved in `<data>/settings.json`.
//!
//! Loaded once on first use; every change is written straight back.

use std::{
    path::PathBuf,
    sync::{Mutex, OnceLock},
};

use serde::{Deserialize, Serialize};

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
    /// What new threads start with. `None`: carried over, i.e. the model and
    /// effort of the thread you're in and the mode you picked last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_thread_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_thread_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_thread_mode: Option<crate::agent::PermissionMode>,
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
            new_thread_model: None,
            new_thread_effort: None,
            new_thread_mode: None,
        }
    }
}

fn path() -> PathBuf {
    crate::store::data_dir().join("settings.json")
}

fn settings() -> &'static Mutex<Settings> {
    static SETTINGS: OnceLock<Mutex<Settings>> = OnceLock::new();
    SETTINGS.get_or_init(|| {
        let settings = std::fs::read(path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Mutex::new(settings)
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
    let path = path();
    let tmp = path.with_extension("json.tmp");
    std::fs::create_dir_all(crate::store::data_dir())
        .and_then(|()| std::fs::write(&tmp, bytes))
        .and_then(|()| std::fs::rename(&tmp, &path))
        .map_err(|e| format!("Couldn't save {}: {e}", path.display()))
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
    fn idle_sessions_end_after_an_hour_unless_set() {
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(s.idle_session_minutes, 60);
        assert_eq!(Settings::default().idle_session_minutes, 60);
        let s: Settings = serde_json::from_str(r#"{"idle_session_minutes":0}"#).unwrap();
        assert_eq!(s.idle_session_minutes, 0);
    }
}
