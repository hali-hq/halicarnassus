//! Host-owned processes. Plugins spawn them through the host API; they belong
//! to the plugin id (not the wasm instance), so they outlive hot reloads and
//! crashes. Output is kept in a per-process ring buffer addressed by absolute
//! byte offsets.
//!
//! CONTRACT STUB: the signatures below are fixed (the host API and the native
//! terminal element call them); the bodies are to be implemented.

use gpui::App;

use crate::plugins::runtime::{HostState, t};

// ---- Host API (called from src/plugins/host_api.rs) ---------------------------

pub fn spawn(host: &mut HostState, id: String, opts: t::SpawnOptions) -> Result<(), String> {
    let _ = (host, id, opts);
    Err("processes are not implemented yet".into())
}

pub fn list(host: &mut HostState) -> Vec<t::ProcessInfo> {
    let _ = host;
    Vec::new()
}

pub fn info(host: &mut HostState, id: &str) -> Option<t::ProcessInfo> {
    let _ = (host, id);
    None
}

pub fn read(host: &mut HostState, id: &str, offset: u64, max_bytes: u32) -> Option<t::ProcessReadResult> {
    let _ = (host, id, offset, max_bytes);
    None
}

pub fn write(host: &mut HostState, id: &str, data: Vec<u8>) -> Result<(), String> {
    let _ = (host, id, data);
    Err("processes are not implemented yet".into())
}

pub fn close_stdin(host: &mut HostState, id: &str) {
    let _ = (host, id);
}

pub fn resize(host: &mut HostState, id: &str, rows: u16, cols: u16) {
    let _ = (host, id, rows, cols);
}

pub fn kill(host: &mut HostState, id: &str, signal: Option<i32>) {
    let _ = (host, id, signal);
}

pub fn forget(host: &mut HostState, id: &str) {
    let _ = (host, id);
}

// ---- Native seam (used by the terminal element, src/ui/terminal.rs) -----------

/// A chunk of buffered output.
pub struct Chunk {
    pub data: Vec<u8>,
    /// Absolute offset of `data[0]` (may be past the requested offset if older
    /// output was dropped from the ring buffer).
    pub start: u64,
    /// Absolute offset just past the data.
    pub end: u64,
}

/// Whether `plugin` owns a process `id`, and whether it runs on a PTY.
pub fn is_pty(plugin: &str, id: &str, cx: &App) -> Option<bool> {
    let _ = (plugin, id, cx);
    None
}

pub fn read_native(plugin: &str, id: &str, offset: u64, max_bytes: usize, cx: &App) -> Option<Chunk> {
    let _ = (plugin, id, offset, max_bytes, cx);
    None
}

pub fn write_native(plugin: &str, id: &str, data: &[u8], cx: &App) -> Result<(), String> {
    let _ = (plugin, id, data, cx);
    Err("processes are not implemented yet".into())
}

pub fn resize_native(plugin: &str, id: &str, rows: u16, cols: u16, cx: &App) {
    let _ = (plugin, id, rows, cols, cx);
}

/// Called on the main thread whenever a process has new output, with
/// (plugin, id, new end offset). Also fired (with the final offset) on exit.
pub fn on_output(cx: &mut App, listener: impl Fn(&str, &str, u64, &mut App) + 'static) {
    let _ = (cx, listener);
}
