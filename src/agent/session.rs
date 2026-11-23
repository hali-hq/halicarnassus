//! A thread's live agent, whichever provider runs it.
//!
//! For now Claude Code is the only provider, run natively
//! (`crate::claude::ClaudeSession`). Provider plugins come next (see
//! `docs/design/agent-providers.md`); a thread only ever sees this type.

use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicU64},
};

use anyhow::{Result, bail};
use futures::channel::mpsc::UnboundedReceiver;

use super::protocol::{AgentCommand, AgentEvent, PermissionMode};
use crate::claude::{ClaudeSession, SessionHandoff};

/// The provider of threads that don't name one: Claude Code.
pub const CLAUDE: &str = "hal.claude";

/// The provider a thread's `provider` field means (`None`: Claude Code).
pub fn provider_or_default(provider: Option<&str>) -> &str {
    provider.unwrap_or(CLAUDE)
}

/// What a provider needs to start (or resume) a thread's agent.
#[derive(Clone, Debug)]
pub struct StartConfig {
    /// The provider's id; `None` is Claude Code.
    pub provider: Option<String>,
    pub cwd: PathBuf,
    pub model: Option<String>,
    /// Effort level (`low`, `medium`, …); `None` means the agent's default.
    pub effort: Option<String>,
    pub permission_mode: PermissionMode,
    /// Resume this session (the id from [`AgentEvent::SessionInfo`]).
    pub resume: Option<String>,
    /// With `resume`: start a new session from that one's history (a fork).
    pub fork_session: bool,
    /// Added to the agent's system prompt.
    pub append_system_prompt: Option<String>,
    /// Extra environment for the agent (and so for its tools).
    pub env: Vec<(String, String)>,
    /// What the agent gets of the app itself.
    pub hal: HalIntegration,
}

/// The app's own tools for a thread's agent: the `hal` MCP server, the
/// skills, and the permission rules. Each provider uses what it can.
#[derive(Clone, Debug)]
pub struct HalIntegration {
    /// The thread, so `hal` knows who's calling.
    pub thread: String,
    /// The thread's own permission rules.
    pub rules: crate::thread::PermissionRules,
}

/// A running agent. Dropping it ends the agent's process.
pub struct AgentSession {
    inner: Inner,
}

enum Inner {
    Claude(ClaudeSession),
}

impl AgentSession {
    /// Start the provider's agent; its events arrive on the receiver.
    pub fn start(config: &StartConfig) -> Result<(Self, UnboundedReceiver<AgentEvent>)> {
        match provider_or_default(config.provider.as_deref()) {
            CLAUDE => {
                let (session, events) = ClaudeSession::spawn(config)?;
                Ok((
                    Self {
                        inner: Inner::Claude(session),
                    },
                    events,
                ))
            }
            other => bail!("There's no provider `{other}`."),
        }
    }

    /// Take over a Claude Code session an earlier build of the app was
    /// running (after an `exec`; see `crate::handoff`).
    pub fn adopt(handoff: &SessionHandoff) -> (Self, UnboundedReceiver<AgentEvent>) {
        let (session, events) = ClaudeSession::adopt(handoff);
        (
            Self {
                inner: Inner::Claude(session),
            },
            events,
        )
    }

    /// Carry out a command. The outcome, if any, comes back as events.
    pub fn send(&self, command: AgentCommand) -> Result<()> {
        match &self.inner {
            Inner::Claude(session) => session.send(command),
        }
    }

    /// The agent's process id.
    pub fn pid(&self) -> i32 {
        match &self.inner {
            Inner::Claude(session) => session.pid(),
        }
    }

    /// Whether the agent echoes user messages as it reads them
    /// ([`AgentEvent::UserEcho`]).
    pub fn replays_user_messages(&self) -> bool {
        match &self.inner {
            Inner::Claude(session) => session.replays_user_messages(),
        }
    }

    /// Count of events the thread has handled; bump it as events are
    /// processed, so a handoff can tell when the channel is drained.
    pub fn handled_counter(&self) -> Arc<AtomicU64> {
        match &self.inner {
            Inner::Claude(session) => session.handled_counter(),
        }
    }

    /// Stop reading the agent's output, at a clean point (for a handoff).
    pub fn pause(&self) {
        match &self.inner {
            Inner::Claude(session) => session.pause(),
        }
    }

    pub fn resume(&self) {
        match &self.inner {
            Inner::Claude(session) => session.resume(),
        }
    }

    /// Paused, with every event sent handled.
    pub fn is_quiet(&self) -> bool {
        match &self.inner {
            Inner::Claude(session) => session.is_quiet(),
        }
    }

    /// Hand the agent to the next build (see `ClaudeSession::handoff`). The
    /// session must be forgotten afterwards, not dropped.
    pub fn handoff(&self) -> SessionHandoff {
        match &self.inner {
            Inner::Claude(session) => session.handoff(),
        }
    }
}
