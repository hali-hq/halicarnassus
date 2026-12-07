//! A thread's live agent, whichever provider runs it: Claude Code, run
//! natively (`crate::claude::ClaudeSession`), or a provider plugin
//! ([`super::plugins`]). A thread only ever sees [`AgentSession`].

use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicU64},
};

use anyhow::Result;
use futures::channel::mpsc::UnboundedReceiver;

use super::{
    plugins::{PluginHandoff, PluginSession},
    protocol::{
        AgentCommand, AgentEvent, DeliveryOrigin, HalTools, IMPORTED_SKILLS_VERSION,
        ImportedSkills, PermissionMode, StartRequest,
    },
};
use crate::claude::{ClaudeSession, SessionHandoff};

/// The provider used by legacy snapshots with a Claude session and no provider id.
pub const CLAUDE: &str = "hal.claude";

/// A model value as its provider knows it: without the `<provider>:` that
/// qualifies other providers' models in the app (`hal.codex:gpt-5.5`).
pub fn bare_model<'a>(provider: &str, value: &'a str) -> &'a str {
    value.strip_prefix(provider).and_then(|rest| rest.strip_prefix(':')).unwrap_or(value)
}

/// What a provider needs to start (or resume) a thread's agent.
#[derive(Clone, Debug)]
pub struct StartConfig {
    /// The provider plugin that runs the session.
    pub provider: String,
    pub cwd: PathBuf,
    /// The model, qualified as the app shows it (see [`bare_model`]).
    pub model: Option<String>,
    /// Effort level (`low`, `medium`, …); `None` means the agent's default.
    pub effort: Option<String>,
    pub permission_mode: PermissionMode,
    /// Resume this session (the id from [`AgentEvent::SessionInfo`]).
    pub resume: Option<String>,
    /// With `resume`: start a new session from that one's history (a fork).
    pub fork_session: bool,
    /// With `resume`: only the conversation up to this checkpoint
    /// ([`AgentEvent::Checkpoint`]).
    pub resume_at: Option<String>,
    /// A new session starts in a new git worktree of this name, made by the
    /// agent (Claude Code's `--worktree`), and stays based in `cwd`. Ignored
    /// with `resume`: a resumed session goes back into its own worktree.
    pub worktree: Option<String>,
    /// Added to the agent's system prompt.
    pub append_system_prompt: Option<String>,
    /// Extra environment for the agent (and so for its tools).
    pub env: Vec<(String, String)>,
    /// What the agent gets of the app itself.
    pub hal: HalIntegration,
    /// The skills found for `cwd` (`crate::skills`), looked for just before
    /// this start. `None`: that failed, so the agent gets the app's skills
    /// and its own only.
    pub skills: Option<Arc<crate::skills::Snapshot>>,
    /// The provider account the thread is bound to (see
    /// `crate::agent::accounts`); `None` for a provider without accounts.
    pub account: Option<String>,
    /// The account list's revision it was admitted at.
    pub revision: Option<u64>,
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

impl StartConfig {
    /// As a provider plugin is asked for it (`agent.start`).
    fn request(&self, provider: &str) -> StartRequest {
        let builtin = match &self.skills {
            Some(snapshot) => snapshot.builtin.clone(),
            None => Some(crate::plugins::skill::plugin_dir()).filter(|dir| dir.exists()),
        };
        // A new worktree the agent makes itself: its skills aren't known yet,
        // so only the home folder's (`Snapshot::home_only`) until it's resumed
        // there.
        let makes_worktree = self.worktree.is_some() && self.resume.is_none();
        // A provider that takes them always gets a list, empty when looking
        // took too long, so it can tell "none" from an older app.
        let imported_skills = match &self.skills {
            Some(snapshot) if makes_worktree => Some(snapshot.home_only()),
            Some(snapshot) => Some(snapshot.imported()),
            None => crate::agent::plugins::imports_skills(provider).then(|| ImportedSkills {
                version: IMPORTED_SKILLS_VERSION,
                ..ImportedSkills::default()
            }),
        };
        StartRequest {
            cwd: self.cwd.display().to_string(),
            model: self
                .model
                .as_deref()
                .map(|m| bare_model(provider, m))
                .filter(|m| *m != "default")
                .map(str::to_owned),
            effort: self.effort.clone(),
            permission_mode: self.permission_mode,
            resume: self.resume.clone(),
            fork_session: self.fork_session,
            resume_at: self.resume_at.clone().filter(|_| self.resume.is_some()),
            worktree: self.worktree.clone().filter(|_| self.resume.is_none()),
            append_system_prompt: self.append_system_prompt.clone(),
            env: self.env.iter().cloned().collect(),
            hal: HalTools {
                thread: self.hal.thread.clone(),
                mcp: crate::plugins::skill::hal_mcp_server(&self.hal.thread),
                rules: self.hal.rules.clone(),
                skills_dir: builtin.map(|dir| dir.display().to_string()),
                claude_settings: (provider == CLAUDE)
                    .then(|| crate::claude::integration::session_settings(&self.hal.rules)),
                imported_skills,
            },
            account: self.account.clone(),
            revision: self.revision.filter(|_| self.account.is_some()),
        }
    }
}

/// A live agent handed to the next build of the app (see `crate::handoff`).
#[derive(Debug)]
pub enum Handoff {
    Claude(SessionHandoff),
    Plugin(PluginHandoff),
}

/// A running agent. Dropping it ends the agent.
pub struct AgentSession {
    inner: Inner,
}

enum Inner {
    Claude(ClaudeSession),
    Plugin(PluginSession),
}

impl AgentSession {
    /// Start the provider's agent; its events arrive on the receiver.
    pub fn start(config: &StartConfig) -> Result<(Self, UnboundedReceiver<AgentEvent>)> {
        let (session, events) =
            PluginSession::start(&config.provider, &config.request(&config.provider))?;
        Ok((Self { inner: Inner::Plugin(session) }, events))
    }

    /// Take over an agent an earlier build of the app was running (after an
    /// `exec`; see `crate::handoff`).
    pub fn adopt(handoff: Handoff) -> (Self, UnboundedReceiver<AgentEvent>) {
        let (inner, events) = match handoff {
            Handoff::Claude(handoff) => {
                let (session, events) = ClaudeSession::adopt(&handoff);
                (Inner::Claude(session), events)
            }
            Handoff::Plugin(handoff) => {
                let (session, events) = PluginSession::adopt(handoff);
                (Inner::Plugin(session), events)
            }
        };
        (Self { inner }, events)
    }

    /// Carry out a command. The outcome, if any, comes back as events.
    pub fn send(&self, command: AgentCommand) -> Result<()> {
        match &self.inner {
            Inner::Claude(session) => session.send(command),
            Inner::Plugin(session) => session.send(&command),
        }
    }

    /// Carry out a `Send` command correlated with its turn start or steer id, so
    /// a host-side plugin transport failure reconciles only that exact intent.
    pub fn send_correlated(&self, command: AgentCommand, origin: DeliveryOrigin) -> Result<()> {
        match &self.inner {
            Inner::Claude(session) => session.send(command),
            Inner::Plugin(session) => session.send_correlated(&command, Some(origin)),
        }
    }

    /// Whether this session is backed by a provider plugin (as opposed to the
    /// legacy native `ClaudeSession`).
    pub fn is_plugin(&self) -> bool {
        matches!(self.inner, Inner::Plugin(_))
    }

    /// The agent's process id, when the app runs it itself.
    pub fn pid(&self) -> Option<i32> {
        match &self.inner {
            Inner::Claude(session) => Some(session.pid()),
            Inner::Plugin(session) => session.pid(),
        }
    }

    /// The provider plugin running this session (`hal.claude`, `hal.codex`, …).
    pub fn provider(&self) -> &str {
        match &self.inner {
            Inner::Claude(_) => CLAUDE,
            Inner::Plugin(session) => session.provider(),
        }
    }

    /// Session handle known to the current provider plugin.
    pub fn plugin_id_for_request(&self) -> Option<&str> {
        match &self.inner {
            Inner::Plugin(p) => Some(p.id()),
            Inner::Claude(_) => None,
        }
    }

    /// Whether the agent echoes user messages as it reads them
    /// ([`AgentEvent::UserEcho`]).
    pub fn replays_user_messages(&self) -> bool {
        match &self.inner {
            Inner::Claude(session) => session.replays_user_messages(),
            Inner::Plugin(session) => session.echoes(),
        }
    }

    /// Count of events the thread has handled; bump it as events are
    /// processed, so a handoff can tell when the channel is drained.
    pub fn handled_counter(&self) -> Arc<AtomicU64> {
        match &self.inner {
            Inner::Claude(session) => session.handled_counter(),
            Inner::Plugin(session) => session.handled_counter(),
        }
    }

    /// Stop taking in the agent's output, at a clean point (for a handoff).
    pub fn pause(&self) {
        match &self.inner {
            Inner::Claude(session) => session.pause(),
            Inner::Plugin(session) => session.pause(),
        }
    }

    pub fn resume(&self) {
        match &self.inner {
            Inner::Claude(session) => session.resume(),
            Inner::Plugin(session) => session.resume(),
        }
    }

    /// Paused, with every event sent handled.
    pub fn is_quiet(&self) -> bool {
        match &self.inner {
            Inner::Claude(session) => session.is_quiet(),
            Inner::Plugin(session) => session.is_quiet(),
        }
    }

    /// Hand the agent to the next build. Call once paused and quiet; the
    /// session must not be dropped afterwards (the app `exec`s instead).
    pub fn handoff(&self) -> Handoff {
        match &self.inner {
            Inner::Claude(session) => Handoff::Claude(session.handoff()),
            Inner::Plugin(session) => Handoff::Plugin(session.handoff()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_models() {
        assert_eq!(bare_model("hal.codex", "hal.codex:gpt-5.5"), "gpt-5.5");
        assert_eq!(bare_model("hal.codex", "gpt-5.5"), "gpt-5.5");
        // A Bedrock model id isn't a provider's.
        let bedrock = "us.anthropic.claude-sonnet-4-v1:0";
        assert_eq!(bare_model(CLAUDE, bedrock), bedrock);
    }

    #[test]
    fn a_provider_that_imports_skills_always_gets_a_list() {
        let importing = "test.session-importing";
        crate::agent::plugins::provide(importing, None, r#"{"name": "T", "imports_skills": true}"#)
            .unwrap();
        let config = StartConfig {
            provider: importing.into(),
            cwd: "/tmp/example-app".into(),
            model: None,
            effort: None,
            permission_mode: PermissionMode::Auto,
            resume: None,
            fork_session: false,
            resume_at: None,
            worktree: None,
            append_system_prompt: None,
            env: Vec::new(),
            account: None,
            revision: None,
            hal: HalIntegration { thread: "t".into(), rules: Default::default() },
            skills: None,
        };
        // Looking for them took too long: an empty list, not none, so it
        // doesn't take the app for an older one.
        let sent = config.request(importing).hal.imported_skills.unwrap();
        assert!(sent.skills.is_empty());
        assert_eq!(sent.version, IMPORTED_SKILLS_VERSION);
        // Others get none.
        assert!(config.request(CLAUDE).hal.imported_skills.is_none());
    }
}
