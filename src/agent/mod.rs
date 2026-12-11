//! Agent provider plugins, their session lifecycle and their shared protocol.

pub mod accounts;
pub mod model_check;
pub mod plugins;
pub mod protocol;
pub mod session;
pub mod utility;

pub use protocol::{
    AgentCommand, AgentEvent, BlockKind, CommandInfo, ContentBlock, ContextKind, ContextUsage,
    Delta, ModelInfo, PermissionMode, PermissionRequest, PrepareRequest, TaskEvent, TurnResult,
};
pub use session::{AgentSession, CLAUDE, HalIntegration, StartConfig};
