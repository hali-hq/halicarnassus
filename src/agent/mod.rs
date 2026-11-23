//! The agent a thread runs, independent of who provides it (Claude Code today;
//! Codex, Antigravity and Gemini CLI through provider plugins next). See
//! `docs/design/agent-providers.md`.

pub mod plugins;
pub mod protocol;
pub mod session;

pub use protocol::{
    AgentCommand, AgentEvent, BlockKind, CommandInfo, ContentBlock, ContextKind, ContextUsage,
    Delta, ModelInfo, PermissionMode, PermissionRequest, TaskEvent, TurnResult,
};
pub use session::{AgentSession, CLAUDE, HalIntegration, Handoff, StartConfig};
