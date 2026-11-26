//! Claude Code, run natively: the `claude` CLI over stream-json. A thread
//! reaches it through `crate::agent::AgentSession`.

pub mod config_dir;
pub mod integration;
pub mod protocol;
pub mod session;

pub use session::{ClaudeSession, SessionHandoff};
