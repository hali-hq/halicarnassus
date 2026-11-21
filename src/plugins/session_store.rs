//! Per-plugin session state (`state-get`/`state-set`/`state-keys`): kept by
//! the host in memory, so it survives hot reloads and plugin crashes, but not
//! quitting the app.
//!
//! CONTRACT STUB: signatures are fixed; the bodies are to be implemented.

pub fn get(plugin: &str, key: &str) -> Option<String> {
    let _ = (plugin, key);
    None
}

pub fn set(plugin: &str, key: String, value: Option<String>) {
    let _ = (plugin, key, value);
}

pub fn keys(plugin: &str) -> Vec<String> {
    let _ = plugin;
    Vec::new()
}

/// Drop everything a plugin stored (it was disabled, reset or removed).
pub fn clear(plugin: &str) {
    let _ = plugin;
}
