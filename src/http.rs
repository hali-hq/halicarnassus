//! HTTP(S) requests for plugins, to servers on this Mac and the local
//! network (the "local-network" capability). Stub: the contract is settled,
//! the implementation follows.

use crate::plugins::runtime::{
    HostState,
    wit::hal::plugin::host::{HttpChunk, HttpInfo, HttpSpec},
};

/// The capability plugins need: HTTP to local servers.
pub const CAPABILITY: &str = "local-network";

/// The app's requests.
pub fn global() -> &'static Registry {
    static GLOBAL: Registry = Registry;
    &GLOBAL
}

/// Every plugin's requests.
pub struct Registry;

impl Registry {
    pub fn info(&self, _plugin: &str, _handle: u32) -> Option<HttpInfo> {
        None
    }
    pub fn read(
        &self,
        _plugin: &str,
        _handle: u32,
        _offset: u64,
        _max: usize,
    ) -> Option<HttpChunk> {
        None
    }
    pub fn cancel(&self, _plugin: &str, _handle: u32) {}
    pub fn forget(&self, _plugin: &str, _handle: u32) {}
}

/// `http-request`.
pub fn request(host: &mut HostState, _spec: HttpSpec, _on_change: String) -> Result<u32, String> {
    crate::processes::grants::gate(host, CAPABILITY, "reach local servers", true)?;
    Err("HTTP isn't implemented yet.".into())
}
