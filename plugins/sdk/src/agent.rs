//! Agent providers: run the app's threads on an agent CLI (Codex, Gemini
//! CLI, …) the way the app runs Claude Code.
//!
//! Add `.capability("agent-provider")` to your manifest (it needs no
//! approval), and `.capability("process")` to run the CLI. Then:
//!
//! 1. Say what you offer with [`provide`]: a name, whether the CLI is ready,
//!    and its models. The model picker lists them (qualified as
//!    `<your id>:<model>`); a new thread with one of them runs on you. Call
//!    it again when that changes (the CLI got installed, a login expired).
//! 2. The host asks for agents through your plugin's `call`. Hand those
//!    methods to [`Request::parse`] and answer at once: start the work,
//!    don't wait for it.
//!    - [`Request::Start`]: a thread wants an agent (start or resume one).
//!    - [`Request::Command`]: a message, interrupt, permission answer, ….
//!    - [`Request::Stop`]: the thread is done with it.
//! 3. Report what the agent does with [`emit`]: streamed text, tool calls,
//!    permission requests, the end of a turn, its exit.
//!
//! A session id names one agent the host asked for. Keep what you know about
//! each (its process id, how far you've read its output) in [`session`]
//! storage: your processes and that storage outlive your crashes, hot
//! reloads and the app's restarts in place, so a fresh instance picks up
//! where the last one stopped.
//!
//! ```ignore
//! fn call(&mut self, method: &str, args: Vec<String>, _: &Caller) -> Result<String, String> {
//!     match agent::Request::parse(method, &args) {
//!         Some(Ok(agent::Request::Start { session, config })) => self.start(session, config),
//!         Some(Ok(agent::Request::Command { session, command })) => self.command(&session, command),
//!         Some(Ok(agent::Request::Stop { session })) => self.stop(&session),
//!         Some(Err(err)) => return Err(err),
//!         None => return Err(format!("unknown method {method}")),
//!     }
//!     Ok(String::new())
//! }
//! ```
//!
//! [`session`]: crate::session

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    PermissionMode, host,
    json::{Persist, Value},
    persist, persist_enum,
};

persist_enum!(PermissionMode { Auto, Ask, AcceptEdits, Plan, FullAccess });

// ---- What you provide ---------------------------------------------------------------

/// How a provider can answer a text-only utility request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Utility {
    /// Start a standalone request.
    Standalone,
    /// Sample the originating session after a completed turn.
    AfterTurn,
}
persist_enum!(Utility { Standalone, AfterTurn });

/// What a provider offers (see [`provide`]). Build it with
/// `..Default::default()` after the fields you set: new fields keep coming.
#[derive(Clone, Debug, Default, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "wire format: hosts read these as separate flags, older ones without `loading`"
)]
pub struct ProviderInfo {
    /// What to call it, e.g. `Codex`.
    pub name: String,
    /// The agent CLI is installed and ready (logged in, …).
    pub available: bool,
    /// Why it isn't available, or anything else the user should know.
    pub note: String,
    /// The models it offers, with your own (unqualified) values.
    pub models: Vec<Model>,
    /// Unlisted model ids you take too: those starting with one of these
    /// (Claude Code lists aliases, and takes any `claude-…` id). A new
    /// thread's model is refused unless you list it or it starts with one.
    pub model_prefixes: Vec<String>,
    /// You're still finding out what you offer (looking for your CLI or
    /// server, or waiting for its model list): a new thread's model that
    /// only you might have waits for you, or isn't checked. Leave it off
    /// once you know, available or not.
    pub loading: bool,
    /// Unqualified value of the fast model for interactive helpers and background work.
    pub fast_model: Option<String>,
    /// How you handle `agent.utility`, if supported.
    pub utility: Option<Utility>,
    /// Your agents echo each user message as they read it
    /// ([`Event::UserEcho`]): a message sent mid-turn then joins the
    /// transcript where the agent took it in, not when it was sent.
    pub echoes: bool,
    /// The user turned you off: offer no models then. Onboarding and
    /// Settings count the providers that are on, so the last one can't go.
    pub off: bool,
    /// Whether your CLI (or server) is there, when you know, even while
    /// you're off: onboarding offers to turn on the ones that are. Answer
    /// `provider.detect` by finding out and saying so again.
    pub installed: Option<bool>,
    /// You pass skills from other CLIs' folders on to your agent
    /// ([`ImportedSkills`]): only then does the app send them, at start and
    /// in `provider.probe-project`.
    pub imports_skills: bool,
    /// Why your sessions can't resume in another folder, if they can't, in
    /// a sentence for the user. `None`: a thread on you can move (`hal
    /// thread move`); its next session starts with the new folder as its
    /// `cwd` and resumes the conversation by its session id. With a reason,
    /// a thread that has started is refused with it.
    pub cant_move: Option<String>,
    /// You answer `agent.prepare` ([`PrepareRequest::parse`]): the app asks you
    /// to make a session resumable on an account before it resumes it or
    /// moves it there. Without it, the app does nothing first.
    pub prepares: bool,
    /// A line about you on the welcome screen ("OpenAI's coding agent.").
    pub blurb: String,
    /// Where to get your CLI, for the welcome screen and its setup draft.
    pub install_url: Option<String>,
    /// How to resume one of your sessions outside the app, under its id in
    /// the conversation drawer ("Resumes with codex resume").
    pub resume_hint: Option<String>,
    /// Your icon's name, the same one your manifest and Settings use.
    /// `None`: the neutral `bot`.
    pub icon: Option<String>,
    /// Your own panel (unqualified) that draws a thread's cost in the
    /// drawer's Session section, inside Usage's summary. `None`: Usage's
    /// own estimate.
    pub cost_panel: Option<String>,
    /// The exact name under which your agents see the app's `diagrams`
    /// skill. `None`: they get no skill hint.
    pub diagrams_skill: Option<String>,
    /// An imported session resumes in place: you can't fork it. Explicit
    /// forks are never turned into in-place resumes.
    pub imports_in_place: bool,
    /// The most bytes of transcript a handover recap to you holds. `None`:
    /// the app's default (300000).
    pub recap_bytes: Option<usize>,
    /// The commands (program and arguments, each exactly as you pass it to
    /// Terminal's `run` after the title) Terminal may run for you: your
    /// sign-in, and any other interactive screen of your CLI. Only a
    /// built-in plugin's are kept.
    pub sign_in: Vec<Vec<String>>,
    /// What you charge per model, for turns you report no cost for
    /// (`cost_usd`): keyed by the model id your turns record, retired ones
    /// included so old turns keep a price. Usage prices those turns with it.
    /// Give only rates you know; leave the rest to `models_dev`.
    pub prices: Vec<ModelPrice>,
    /// The models.dev vendors (`openai`, `anthropic`, …) the app looks up
    /// a model in when `prices` has none. Empty: none (no cost shown).
    pub models_dev: Vec<String>,
    /// The permission modes your agents run in. Composers offer only these
    /// for a thread on one of your models, and picking one of your models
    /// in another mode switches the thread to the first. Empty: every mode.
    pub modes: Vec<PermissionMode>,
    /// The user picks which of your models the picker shows (in your
    /// Settings tab), so a model joining `models` is no news: the composer
    /// doesn't announce it.
    pub picks_models: bool,
}
persist!(ProviderInfo {
    name,
    available,
    note,
    models,
    model_prefixes,
    loading,
    fast_model,
    utility,
    echoes,
    off,
    installed,
    imports_skills,
    cant_move,
    prepares,
    blurb,
    install_url,
    resume_hint,
    icon,
    cost_panel,
    diagrams_skill,
    imports_in_place,
    recap_bytes,
    sign_in,
    prices,
    models_dev,
    modes,
    picks_models
});

/// Your price for one model (see [`ProviderInfo::prices`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelPrice {
    /// The model id your turns record, e.g. `gpt-5.3-codex`.
    pub model: String,
    /// What it costs.
    pub rate: crate::usage::ModelRate,
    /// Other ids that cost the same, exactly as recorded (not prefixes). A
    /// date (`-20260514`) or an effort level (`-high`) after `model` needs
    /// no variant: the app strips those.
    pub variants: Vec<String>,
}
persist!(ModelPrice { model, rate, variants });

// A price's rate, as the host reads it (`ProviderInfo::prices`). Here, not
// in `usage.rs`: the host compiles that file without this crate's `json`.
persist!(crate::usage::ModelRate {
    input_per_m,
    output_per_m,
    cache_read_per_m,
    cache_write_5m_per_m,
    cache_write_1h_per_m
});

impl ModelPrice {
    /// `model` and its `variants` at `rate`.
    pub fn new(model: &str, variants: &[&str], rate: crate::usage::ModelRate) -> Self {
        Self {
            model: model.to_owned(),
            rate,
            variants: variants.iter().map(|v| (*v).to_owned()).collect(),
        }
    }
}

/// A model you offer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Model {
    /// Your own value for it (the app adds `<your id>:` in front).
    pub value: String,
    /// Its name in the model picker.
    pub display_name: String,
    /// A line about it under the name in the picker.
    pub description: String,
    /// Effort levels it accepts, e.g. `["low", "medium", "high"]`; empty if none.
    pub effort_levels: Vec<String>,
    /// A sub-heading under your name in the picker, if you route to several
    /// back ends ("OpenRouter"). Give a model listed under several back ends
    /// a distinct value per back end.
    pub group: Option<String>,
}
/// Like `persist!`, but leaves `group` out when there's none. `persist!`
/// would write `"group": null`, and a model's JSON is a contract with the
/// host: `tests/agent-events.json` must match what the host writes, which
/// skips a missing group (`events_match_the_hosts_json`).
impl Persist for Model {
    fn to_json(&self) -> Value {
        let mut map = BTreeMap::new();
        map.insert("value".to_owned(), self.value.to_json());
        map.insert("display_name".to_owned(), self.display_name.to_json());
        map.insert("description".to_owned(), self.description.to_json());
        map.insert("effort_levels".to_owned(), self.effort_levels.to_json());
        if let Some(group) = &self.group {
            map.insert("group".to_owned(), group.to_json());
        }
        Value::Object(map)
    }
    fn from_json(value: &Value) -> Option<Self> {
        let field = |name: &str| value.get(name);
        let text = |name: &str| field(name).and_then(Value::as_str).unwrap_or_default().to_owned();
        value.as_object()?;
        Some(Model {
            value: text("value"),
            display_name: text("display_name"),
            description: text("description"),
            effort_levels: field("effort_levels").and_then(Vec::from_json).unwrap_or_default(),
            group: field("group").and_then(Value::as_str).map(str::to_owned),
        })
    }
}

/// Say what you offer. Call it in `init` and whenever it changes.
pub fn provide(info: &ProviderInfo) -> Result<(), String> {
    host::agent_provide(&info.to_json().to_string())
}

/// `call` method: find out whether your CLI (or server) is there, even while
/// you're off, and say so with [`provide`] (`installed`). Onboarding asks.
pub const DETECT: &str = "provider.detect";
/// `call` method, with `on` or `off`: turn yourself on or off, as your
/// Settings switch does. Refuse `off` when no other provider is on
/// ([`others_on`]).
pub const SET_ENABLED: &str = "provider.set-enabled";

/// How to turn provider `id` (shown as `tab` in Settings › Providers) on:
/// "turn it on in Settings › Providers › Codex, or with `hal call codex
/// provider.set-enabled on` in a terminal on that computer". The second way
/// works from a terminal (a headless server's too), not from a thread.
pub fn turn_on_hint(tab: &str, id: &str) -> String {
    let id = id.strip_prefix("hal.").unwrap_or(id);
    format!(
        "turn it on in Settings › Providers › {tab}, or with `hal call {id} {SET_ENABLED} on` in \
         a terminal on that computer"
    )
}

/// Whether a provider other than `me` is on: the last one on can't go off.
pub fn others_on(me: &str) -> bool {
    host::providers().iter().any(|p| p.id != me && p.enabled)
}

/// What to say when turning the last provider off is refused.
pub const LAST_ONE: &str = "Turn on another provider first: one has to stay on.";

// ---- What the host asks -------------------------------------------------------------

/// A request from the host, through your plugin's `call`.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// `agent.start`: start (or resume) an agent for a thread.
    Start {
        /// The id the host gives this agent; later requests and your
        /// [`emit`]s name it.
        session: String,
        /// How to start it.
        config: StartRequest,
    },
    /// `agent.command`: something for the agent to do.
    Command {
        /// The agent it's for.
        session: String,
        /// What to do.
        command: Command,
    },
    /// `agent.stop`: the thread is done with this agent; end it.
    Stop {
        /// The agent to end.
        session: String,
    },
}

impl Request {
    /// Read a `call`: `None` if it isn't an `agent.*` method, an error if
    /// its arguments don't make sense.
    pub fn parse(method: &str, args: &[String]) -> Option<Result<Request, String>> {
        let session = || args.first().cloned().ok_or_else(|| format!("{method}: no session"));
        let json = || {
            let text = args.get(1).ok_or_else(|| format!("{method}: no argument"))?;
            Value::parse(text).ok_or_else(|| format!("{method}: not JSON"))
        };
        Some(match method {
            "agent.start" => (|| {
                let config =
                    StartRequest::from_json(&json()?).ok_or("agent.start: not a start request")?;
                Ok(Request::Start { session: session()?, config })
            })(),
            "agent.command" => (|| {
                let command = Command::from_json(&json()?).ok_or("agent.command: not a command")?;
                Ok(Request::Command { session: session()?, command })
            })(),
            "agent.stop" => session().map(|session| Request::Stop { session }),
            _ => return None,
        })
    }
}

/// The `call` method a provider that [`ProviderInfo::prepares`] answers:
/// make a session resumable on an account before the app resumes it or
/// moves it there. Read it with [`PrepareRequest::parse`].
pub const PREPARE: &str = "agent.prepare";

/// What `agent.prepare` asks for. Answer on its request id with
/// [`Event::SessionState`] (the session's new state) or
/// [`Event::CommandFailed`] (why not, in a phrase for the user). The app
/// sends `agent.stop` for the request id once it has an answer or gives up.
/// The request id is the app's own, not one of your sessions: treat it as
/// an opaque name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PrepareRequest {
    /// The session to resume (the `session_id` you reported in [`Event::SessionInfo`]).
    pub resume: String,
    /// The account it will run on; `None`: the default.
    pub account: Option<String>,
    /// The last [`Event::SessionState`] you sent for it.
    pub session_state: Option<Value>,
}
persist!(PrepareRequest { resume, account, session_state });

impl PrepareRequest {
    /// Read an `agent.prepare` call: its request id and what to prepare.
    /// `None` for another method.
    pub fn parse(method: &str, args: &[String]) -> Option<Result<(String, Self), String>> {
        if method != PREPARE {
            return None;
        }
        Some((|| {
            let [request, json] = args else {
                return Err("agent.prepare: expected a request id and a request".to_owned());
            };
            let value = Value::parse(json).ok_or("agent.prepare: not JSON")?;
            let prepare = Self::from_json(&value).ok_or("agent.prepare: not a prepare request")?;
            Ok((request.clone(), prepare))
        })())
    }
}

/// How to start an agent ([`Request::Start`]).
#[derive(Clone, Debug, PartialEq)]
pub struct StartRequest {
    /// The folder to work in.
    pub cwd: String,
    /// One of your model values; `None`: your default.
    pub model: Option<String>,
    /// One of the model's effort levels; `None`: your default.
    pub effort: Option<String>,
    /// How much the agent may do without asking.
    pub permission_mode: PermissionMode,
    /// Resume this session (the `session_id` you reported in [`Event::SessionInfo`]).
    pub resume: Option<String>,
    /// With `resume`: start a new session from that one's history.
    pub fork_session: bool,
    /// With `resume`: only the conversation up to this [`Event::Checkpoint`]
    /// you reported, leaving out what came after it.
    pub resume_at: Option<String>,
    /// Start a new session in a new git worktree of this name (Claude Code's
    /// `--worktree`); never set with `resume`. A provider that can't make
    /// one starts in `cwd`.
    pub worktree: Option<String>,
    /// Add this to the agent's system prompt (or its first message).
    pub append_system_prompt: Option<String>,
    /// Environment for the agent's process.
    pub env: BTreeMap<String, String>,
    /// The app's own tools, for the agent.
    pub hal: HalTools,
    /// The thread's account, if it names one (Claude: see its accounts).
    pub account: Option<String>,
    /// With `resume`: the last [`Event::SessionState`] you sent for that
    /// session. `None` from an app that doesn't keep it.
    pub session_state: Option<Value>,
    /// More folders the agent may read and edit, beside `cwd`: its project's
    /// extra folders (Settings → Projects) that are there. Give them to the
    /// agent as your CLI can (Claude Code's `--add-dir`, say). Empty from an
    /// app that doesn't send them.
    pub dirs: Vec<String>,
}

impl Default for StartRequest {
    fn default() -> Self {
        Self {
            cwd: String::new(),
            model: None,
            effort: None,
            permission_mode: PermissionMode::Auto,
            resume: None,
            fork_session: false,
            resume_at: None,
            worktree: None,
            append_system_prompt: None,
            env: BTreeMap::new(),
            hal: HalTools::default(),
            account: None,
            session_state: None,
            dirs: Vec::new(),
        }
    }
}
persist!(StartRequest {
    cwd,
    model,
    effort,
    permission_mode,
    resume,
    fork_session,
    resume_at,
    worktree,
    append_system_prompt,
    env,
    hal,
    account,
    session_state,
    dirs
});

/// The app's own tools: give the agent what it can take.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HalTools {
    /// The thread the agent works for.
    pub thread: String,
    /// The `hal` MCP server, which lets the agent drive the app.
    pub mcp: McpServer,
    /// The thread's permission rules, in Claude Code's rule syntax.
    pub rules: Rules,
    /// A Claude Code plugin folder with the app's skills, if there is one.
    pub skills_dir: Option<String>,
    /// Claude Code `--settings` for the thread: the rules, the `hal` commands
    /// that are safe to run unasked, and hooks for the `hal` tool.
    ///
    /// Deprecated: build them from the other fields and [`Self::preapproved`]
    /// (`hal.claude` does). The app still sends it for older plugins; a later
    /// release drops it.
    #[deprecated(
        note = "build the settings from the other fields and `preapproved`; a later release \
                drops this"
    )]
    pub claude_settings: Option<String>,
    /// The `hal` commands (their first words, `thread list`) every thread
    /// may run without asking, for writing your agent's own rules for the
    /// `hal` CLI. Empty from an older app.
    pub preapproved: Vec<String>,
    /// Skills installed in the thread's repository and home folders, for you
    /// to pass on those your agent doesn't find itself
    /// ([`ImportedSkills::select`]). `None` from an app that doesn't send
    /// them.
    pub imported_skills: Option<ImportedSkills>,
}
#[allow(deprecated, reason = "still read and written, for older apps and plugins")]
mod hal_tools_persist {
    use super::{HalTools, persist};
    persist!(HalTools {
        thread,
        mcp,
        rules,
        skills_dir,
        claude_settings,
        preapproved,
        imported_skills
    });
}

/// The [`ImportedSkills`] format this SDK knows.
pub const IMPORTED_SKILLS_VERSION: u32 = 1;

/// Skill packages (`<root>/<folder>/SKILL.md`) the app found for a folder
/// in any CLI's skills folder (`.claude/skills`, `.agents/skills`,
/// `.codex/skills`): the repository's (the folder's own, then each one
/// above it up to the root), then the home folder's. The two are kept
/// apart, so a name can come once in each: pick after leaving out what may
/// not pass ([`Self::passable`], then [`Self::select`]).
///
/// The app sends it only to a provider that says it takes it
/// ([`ProviderInfo::imports_skills`]), with [`Request::Start`]
/// (`config.hal.imported_skills`) and as the second argument of
/// `provider.probe-project` ([`Self::from_probe`]). Every provider prepares
/// the same way, before the session starts or the probe lists anything:
///
/// 1. Find out whether your CLI already trusts the checkout (one of
///    [`Self::trust_paths`]), the way it decides for its own repository
///    skills, and keep only what it may have ([`Self::passable`]): never
///    widen what it would load from a repository.
/// 2. Find what the agent has already, for this folder: its own skills
///    (including the ones it found in these same folders), disabled ones,
///    the app's (`skills_dir`) and plugins'. If you can't tell completely,
///    pass none.
/// 3. [`Self::select`] the rest: those names are reserved, and the first
///    skill with a free name wins.
/// 4. Make them visible to the agent, the way it takes skills (Codex: each
///    winner's `path` as an extra skill root), then start the session (or
///    list the probe's skills), and check the agent lists each under the
///    name chosen. Keep what you made for as long as a process uses it,
///    across reloads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImportedSkills {
    /// The format it was written in ([`IMPORTED_SKILLS_VERSION`]).
    pub version: u32,
    /// Which list this is, for its folder: larger is newer, and the same
    /// number means the same list.
    pub generation: u64,
    /// The packages, first one first.
    pub skills: Vec<ImportedSkill>,
    /// The folders the checkout may be known by (the folder, its
    /// repository's root, a linked worktree's main checkout): pass `repo`
    /// skills on only if your CLI already trusts one of them.
    pub trust_paths: Vec<String>,
}
persist!(ImportedSkills { version, generation, skills, trust_paths });

/// One skill package the app found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImportedSkill {
    /// Its frontmatter name (else its folder's): letters, digits, `-`, `_`
    /// and `.`, safe as a file name.
    pub name: String,
    /// Its frontmatter `description` (empty if none).
    pub description: String,
    /// The package's folder (holding `SKILL.md`), symlinks resolved: inside
    /// the repository for `repo` skills, the home skills folder for `home`.
    pub path: String,
    /// Which CLI's skills folder it was found in: `claude`, `agents` or
    /// `codex`.
    pub kind: String,
    /// `repo` (the folder or one above it) or `home`.
    pub scope: String,
    /// Only the user may invoke it (Claude's `disable-model-invocation`,
    /// Codex's `allow_implicit_invocation: false`). Leave it out unless you
    /// can tell your agent so.
    pub manual_only: bool,
}
persist!(ImportedSkill { name, description, path, kind, scope, manual_only });

impl ImportedSkills {
    /// From `provider.probe-project`'s arguments (`[cwd, json]`). `None`
    /// from an app that sends no skills, or a list that won't read.
    pub fn from_probe(args: &[String]) -> Option<Self> {
        Self::from_json(&Value::parse(args.get(1)?)?)
    }

    /// The skills a provider may pass on: `home` ones, `repo` ones only if
    /// `trusted` (its CLI trusts the checkout), and manual-only ones only if
    /// it can keep them so (`manual_only_ok`).
    #[must_use]
    pub fn passable(&self, trusted: bool, manual_only_ok: bool) -> Self {
        Self {
            skills: self
                .skills
                .iter()
                .filter(|s| (s.scope == "home" || trusted) && (manual_only_ok || !s.manual_only))
                .cloned()
                .collect(),
            ..self.clone()
        }
    }

    /// The skills to pass on, in order: each whose name, letter case aside,
    /// isn't in `taken` (what the agent has already) or taken by an earlier
    /// one.
    pub fn select<S: AsRef<str>>(&self, taken: impl IntoIterator<Item = S>) -> Vec<&ImportedSkill> {
        let mut taken: BTreeSet<String> =
            taken.into_iter().map(|n| n.as_ref().to_lowercase()).collect();
        self.skills.iter().filter(|s| taken.insert(s.name.to_lowercase())).collect()
    }
}

/// An MCP server run over stdio.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct McpServer {
    /// The server's name, as the agent's tools see it (`mcp__<name>__…`).
    pub name: String,
    /// The program to run.
    pub command: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// Extra environment for it.
    pub env: BTreeMap<String, String>,
}
persist!(McpServer { name, command, args, env });

/// Permission rules, e.g. `Bash(git push:*)` (as in
/// [`PermissionRules`](crate::PermissionRules)).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rules {
    /// Run without asking.
    pub allow: Vec<String>,
    /// Never run.
    pub deny: Vec<String>,
    /// Always ask first.
    pub ask: Vec<String>,
}
persist!(Rules { allow, deny, ask });

impl Rules {
    /// Whether an ask rule covers `hal` commands: the `hal` tool
    /// (`hal`, `mcp__hal__hal`, `hal(thread send)`) or the `hal` program run
    /// in Bash, quoted or not, by any path. Agents that can't ask for some
    /// `hal` commands and not others ask before all of them then: the
    /// thread's owner (or the user) answers the rest.
    pub fn asks_before_hal(&self) -> bool {
        self.ask.iter().any(|rule| covers_hal(rule))
    }
}

fn covers_hal(rule: &str) -> bool {
    let rule = rule.trim();
    let tool = rule.split('(').next().unwrap_or(rule);
    matches!(tool, "hal" | "mcp__hal__hal")
        || rule.strip_prefix("Bash(").is_some_and(|cmd| {
            // The program, quoted or not, as the host reads it
            // (`src/plugins/hal_rules.rs`).
            let cmd = cmd.trim_start();
            let quoted = ['\'', '"']
                .into_iter()
                .find_map(|q| cmd.strip_prefix(q).and_then(|c| c.split_once(q)))
                .map(|(program, _)| program);
            let program =
                quoted.unwrap_or_else(|| cmd.split([' ', ':', ')']).next().unwrap_or_default());
            program == "hal" || program.ends_with("/hal")
        })
}

/// Something for the agent to do ([`Request::Command`]).
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// A user message: content blocks in the Anthropic Messages format,
    /// `{"type":"text","text":…}` and
    /// `{"type":"image","source":{"type":"base64","media_type":…,"data":…}}`.
    Send {
        /// The content blocks.
        content: Vec<Value>,
    },
    /// Stop the running turn.
    Interrupt,
    /// Stop one of the tasks you reported ([`Event::Task`]).
    StopTask {
        /// The task's id, as you reported it.
        task_id: String,
    },
    /// One of your model values, or `default`.
    SetModel {
        /// The model value.
        model: String,
    },
    /// `None`: your default.
    SetEffort {
        /// One of the model's effort levels.
        effort: Option<String>,
    },
    /// Change how much the agent may do without asking.
    SetMode {
        /// The new mode.
        mode: PermissionMode,
    },
    /// Report [`Event::ContextUsage`] (or [`Event::ContextUsageUnsupported`]).
    ContextUsage,
    /// Let the tool run: with `input` in place of what it asked for (say, a
    /// question's answers), and your suggested rules kept if `remember`.
    Allow {
        /// The request, as you reported it.
        request: PermissionRequest,
        /// The tool's input to use instead; `None`: as it asked.
        input: Option<Value>,
        /// Keep the request's `suggestions` as rules.
        remember: bool,
    },
    /// Don't let the tool run.
    Deny {
        /// The request, as you reported it.
        request: PermissionRequest,
    },
}

impl Command {
    fn from_json(value: &Value) -> Option<Self> {
        let str_field = |key| value.get(key).and_then(Value::as_str).map(str::to_owned);
        let request = || PermissionRequest::from_json(value.get("request")?);
        Some(match value.get("type")?.as_str()? {
            "send" => Command::Send { content: Vec::from_json(value.get("content")?)? },
            "interrupt" => Command::Interrupt,
            "stop_task" => Command::StopTask { task_id: str_field("task_id")? },
            "set_model" => Command::SetModel { model: str_field("model")? },
            "set_effort" => Command::SetEffort { effort: str_field("effort") },
            "set_mode" => Command::SetMode { mode: PermissionMode::from_json(value.get("mode")?)? },
            "context_usage" => Command::ContextUsage,
            "allow" => Command::Allow {
                request: request()?,
                input: value.get("input").filter(|v| !v.is_null()).cloned(),
                remember: value.get("remember").and_then(Value::as_bool).unwrap_or(false),
            },
            "deny" => Command::Deny { request: request()? },
            _ => return None,
        })
    }
}

// ---- What you report ----------------------------------------------------------------

/// Send events for one of your sessions, in order.
pub fn emit(session: &str, events: &[Event]) -> Result<(), String> {
    let json = Value::Array(events.iter().map(Event::to_json).collect());
    host::agent_emit(session, &json.to_string())
}

/// What an agent did. Report what your agent has; the app copes with any
/// event never arriving.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Ready: what it offers here (models also go to [`provide`]).
    Initialized {
        /// The models it offers.
        models: Vec<Model>,
        /// Its slash commands and skills.
        commands: Vec<CommandInfo>,
        /// The agent CLI's version, if it says.
        version: Option<String>,
    },
    /// The conversation was compacted: on request (`manual`) or by itself (`auto`).
    Compacted {
        /// `manual` or `auto`, if known.
        trigger: Option<String>,
        /// The context's size before compacting, in tokens.
        pre_tokens: Option<u64>,
        /// The context's size after compacting, in tokens.
        post_tokens: Option<u64>,
    },
    /// Where the session stands, at the start of each turn. `session_id` is
    /// what [`StartRequest::resume`] gets back.
    SessionInfo {
        /// What to resume it by later.
        session_id: String,
        /// The folder the session runs in.
        cwd: Option<String>,
        /// The model it runs on (one of your values).
        model: Option<String>,
        /// Its permission mode, if the agent has one.
        permission_mode: Option<PermissionMode>,
        /// The skills the user can run as `/name`.
        skills: Vec<String>,
    },
    /// The skills the user can run as `/name`, all of them, replacing what
    /// you reported before (an empty list means none, where an empty
    /// [`Event::SessionInfo`] `skills` means no change).
    Skills {
        /// The names, without the `/`.
        names: Vec<String>,
    },
    /// An assistant message starts streaming.
    MessageStart {
        /// Your id for the message; [`Event::Assistant`] repeats it.
        message_id: String,
    },
    /// A content block of it starts (`index` counts within the message).
    BlockStart {
        /// Its position in the message, from 0.
        index: u64,
        /// What it holds.
        kind: BlockKind,
    },
    /// More of a streamed content block.
    BlockDelta {
        /// The block's index, as in [`Event::BlockStart`].
        index: u64,
        /// The new text.
        delta: Delta,
    },
    /// A streamed content block is complete.
    BlockStop {
        /// The block's index, as in [`Event::BlockStart`].
        index: u64,
    },
    /// The whole message, which replaces what streamed. Without streaming,
    /// send just this.
    Assistant {
        /// Your id for the message (as in [`Event::MessageStart`]).
        message_id: String,
        /// Set when a subagent (that tool call) wrote it.
        parent_tool_use_id: Option<String>,
        /// Its content.
        blocks: Vec<ContentBlock>,
        /// How the request used the prompt cache, if known.
        cache: Option<CacheUsage>,
    },
    /// A point the conversation can be resumed from later, leaving out what
    /// comes after it ([`StartRequest::resume_at`]): your id for the message
    /// the agent just took in or wrote. Send these only if you can resume
    /// that way (a thread offers to fork from them), and only for the
    /// thread's own messages, not subagents'. The thread also notes the id
    /// on the message, so it can find it again later.
    Checkpoint {
        /// The message's id.
        id: String,
        /// The user's side of the conversation (a message, tools' results),
        /// not the agent's.
        user: bool,
    },
    /// The agent read one of the user's messages: its text.
    UserEcho {
        /// The message's text.
        text: String,
    },
    /// Another session's message, which the agent took in on its own.
    PeerMessage(PeerMessage),
    /// Tool calls finished.
    ToolResults {
        /// Set when a subagent (that tool call) made the calls.
        parent_tool_use_id: Option<String>,
        /// One per finished call.
        results: Vec<ToolResult>,
    },
    /// Ask the user before a tool runs; answered with [`Command::Allow`] or
    /// [`Command::Deny`].
    PermissionRequest(PermissionRequest),
    /// Never mind that request (the turn was interrupted, say).
    PermissionWithdrawn {
        /// The `request_id` of the [`Event::PermissionRequest`].
        request_id: String,
    },
    /// The agent can't report context usage: the app goes without the meter.
    ContextUsageUnsupported,
    /// A command didn't work: which (its `type`), and why.
    CommandFailed {
        /// The command's `type`, e.g. `set_model`.
        command: String,
        /// Why, for the user.
        error: String,
    },
    /// How full the context window is (answers [`Command::ContextUsage`]).
    ContextUsage(ContextUsage),
    /// Work the agent runs beside the conversation (background commands,
    /// subagents, …).
    Task(TaskEvent),
    /// What an API request used (for the Usage pane). Send
    /// it after the request's [`Event::Assistant`], and again whenever the
    /// figures grow: the last one for a message counts.
    Usage(RequestUsage),
    /// What the turn used, per model, subagents included. Send it just
    /// before the turn's [`Event::Result`].
    TurnUsage {
        /// One per model the turn used.
        models: Vec<ModelUsage>,
    },
    /// The turn is over.
    Result(TurnResult),
    /// A line the agent wrote to stderr (shown if it exits unexpectedly).
    Stderr {
        /// The line, without its newline.
        line: String,
    },
    /// The agent's process started: its id (for the task manager, and to
    /// tell which thread a peer message came from).
    ProcessStarted {
        /// The process id.
        pid: i32,
    },
    /// The agent's process ended.
    Exited {
        /// Its exit code; `None` if a signal ended it or it isn't known.
        code: Option<i32>,
    },
    /// Your own state for this session (a small JSON value, such as the
    /// folder its transcript is in), replacing what you sent before;
    /// `Value::Null` clears it. The app saves it beside the session id and
    /// gives it back in [`StartRequest::session_state`] when it resumes or
    /// forks the session.
    SessionState {
        /// The state.
        state: Value,
    },
    /// The folder the session works in now, when it moves away from where
    /// it started (a `cd`, a worktree).
    WorkDir {
        /// The folder, absolute.
        path: String,
    },
}

/// Fields first, then `"type"` (or another tag) on top.
fn tagged(tag: &str, ty: &str, fields: Value) -> Value {
    let mut map = match fields {
        Value::Object(map) => map,
        _ => BTreeMap::new(),
    };
    map.insert(tag.to_owned(), Value::String(ty.to_owned()));
    Value::Object(map)
}

fn object<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

impl Event {
    /// Its JSON, as `agent-emit` takes it.
    pub fn to_json(&self) -> Value {
        let (ty, fields) = match self {
            Event::Initialized { models, commands, version } => (
                "initialized",
                object([
                    ("models", models.to_json()),
                    ("commands", commands.to_json()),
                    ("version", version.to_json()),
                ]),
            ),
            Event::Compacted { trigger, pre_tokens, post_tokens } => (
                "compacted",
                object([
                    ("trigger", trigger.to_json()),
                    ("pre_tokens", pre_tokens.to_json()),
                    ("post_tokens", post_tokens.to_json()),
                ]),
            ),
            Event::SessionInfo { session_id, cwd, model, permission_mode, skills } => (
                "session_info",
                object([
                    ("session_id", session_id.to_json()),
                    ("cwd", cwd.to_json()),
                    ("model", model.to_json()),
                    ("permission_mode", permission_mode.to_json()),
                    ("skills", skills.to_json()),
                ]),
            ),
            Event::Skills { names } => ("skills", object([("names", names.to_json())])),
            Event::MessageStart { message_id } => {
                ("message_start", object([("message_id", message_id.to_json())]))
            }
            Event::BlockStart { index, kind } => {
                ("block_start", object([("index", index.to_json()), ("kind", kind.to_json())]))
            }
            Event::BlockDelta { index, delta } => {
                ("block_delta", object([("index", index.to_json()), ("delta", delta.to_json())]))
            }
            Event::BlockStop { index } => ("block_stop", object([("index", index.to_json())])),
            Event::Assistant { message_id, parent_tool_use_id, blocks, cache } => (
                "assistant",
                object([
                    ("message_id", message_id.to_json()),
                    ("parent_tool_use_id", parent_tool_use_id.to_json()),
                    ("blocks", Value::Array(blocks.iter().map(ContentBlock::to_json).collect())),
                    ("cache", cache.to_json()),
                ]),
            ),
            Event::UserEcho { text } => ("user_echo", object([("text", text.to_json())])),
            Event::Checkpoint { id, user } => {
                ("checkpoint", object([("id", id.to_json()), ("user", user.to_json())]))
            }
            Event::PeerMessage(peer) => ("peer_message", peer.to_json()),
            Event::ToolResults { parent_tool_use_id, results } => (
                "tool_results",
                object([
                    ("parent_tool_use_id", parent_tool_use_id.to_json()),
                    ("results", results.to_json()),
                ]),
            ),
            Event::PermissionRequest(request) => ("permission_request", request.to_json()),
            Event::PermissionWithdrawn { request_id } => {
                ("permission_withdrawn", object([("request_id", request_id.to_json())]))
            }
            Event::ContextUsageUnsupported => ("context_usage_unsupported", object([])),
            Event::CommandFailed { command, error } => (
                "command_failed",
                object([("command", command.to_json()), ("error", error.to_json())]),
            ),
            Event::ContextUsage(usage) => ("context_usage", usage.to_json()),
            Event::Task(task) => ("task", task.to_json()),
            Event::Usage(usage) => ("usage", usage.to_json()),
            Event::TurnUsage { models } => ("turn_usage", object([("models", models.to_json())])),
            Event::Result(result) => ("result", result.to_json()),
            Event::Stderr { line } => ("stderr", object([("line", line.to_json())])),
            Event::ProcessStarted { pid } => ("process_started", object([("pid", pid.to_json())])),
            Event::Exited { code } => ("exited", object([("code", code.to_json())])),
            Event::SessionState { state } => ("session_state", object([("state", state.clone())])),
            Event::WorkDir { path } => ("work_dir", object([("path", path.to_json())])),
        };
        tagged("type", ty, fields)
    }
}

/// A slash command or skill the agent accepts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CommandInfo {
    /// Its name, without the `/`.
    pub name: String,
    /// What it does.
    pub description: String,
    /// What arguments it takes, e.g. `<file>`; empty if none.
    pub argument_hint: String,
}
persist!(CommandInfo { name, description, argument_hint });

/// What a streamed content block holds.
#[derive(Clone, Debug, PartialEq)]
pub enum BlockKind {
    /// Text.
    Text,
    /// The agent's thinking.
    Thinking,
    /// A tool call, whose input streams as [`Delta::InputJson`].
    ToolUse {
        /// Your id for the call; [`ToolResult::tool_use_id`] refers to it.
        id: String,
        /// The tool's name.
        name: String,
    },
    /// Anything else.
    Other,
}

impl BlockKind {
    fn to_json(&self) -> Value {
        match self {
            BlockKind::Text => tagged("type", "text", object([])),
            BlockKind::Thinking => tagged("type", "thinking", object([])),
            BlockKind::ToolUse { id, name } => {
                tagged("type", "tool_use", object([("id", id.to_json()), ("name", name.to_json())]))
            }
            BlockKind::Other => tagged("type", "other", object([])),
        }
    }
}

/// More of a streamed content block.
#[derive(Clone, Debug, PartialEq)]
pub enum Delta {
    /// More text.
    Text(String),
    /// More thinking.
    Thinking(String),
    /// More of a tool call's input, as JSON text.
    InputJson(String),
}

impl Delta {
    fn to_json(&self) -> Value {
        let (ty, text) = match self {
            Delta::Text(text) => ("text", text),
            Delta::Thinking(text) => ("thinking", text),
            Delta::InputJson(text) => ("input_json", text),
        };
        object([("type", Value::String(ty.to_owned())), ("text", text.to_json())])
    }
}

/// A content block of a whole assistant message.
#[derive(Clone, Debug, PartialEq)]
pub enum ContentBlock {
    /// Text.
    Text {
        /// The text, as Markdown.
        text: String,
    },
    /// The agent's thinking.
    Thinking {
        /// The thinking text.
        text: String,
    },
    /// A tool call. Show what it does with names the app knows where they
    /// fit (`Bash {command}`, `Read {file_path}`, `Edit`, `Write`,
    /// `WebSearch`, `mcp__<server>__<tool>`).
    ToolUse {
        /// Your id for the call; [`ToolResult::tool_use_id`] refers to it.
        id: String,
        /// The tool's name.
        name: String,
        /// The tool's input (a JSON object).
        input: Value,
    },
}

impl ContentBlock {
    fn to_json(&self) -> Value {
        match self {
            ContentBlock::Text { text } => {
                tagged("type", "text", object([("text", text.to_json())]))
            }
            ContentBlock::Thinking { text } => {
                tagged("type", "thinking", object([("text", text.to_json())]))
            }
            ContentBlock::ToolUse { id, name, input } => tagged(
                "type",
                "tool_use",
                object([("id", id.to_json()), ("name", name.to_json()), ("input", input.clone())]),
            ),
        }
    }
}

/// How a tool call came out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolResult {
    /// The call it's for ([`ContentBlock::ToolUse`]'s `id`).
    pub tool_use_id: String,
    /// What the tool returned, as text.
    pub content: String,
    /// The call failed.
    pub is_error: bool,
}
persist!(ToolResult { tool_use_id, content, is_error });

/// The agent asks before using a tool.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PermissionRequest {
    /// Your id for the request; it comes back with the answer.
    pub request_id: String,
    /// The tool's name.
    pub tool_name: String,
    /// The tool's input (a JSON object).
    pub input: Value,
    /// What the call does, in a line, if the agent says.
    pub description: Option<String>,
    /// The tool call it's about, if you reported one.
    pub tool_use_id: Option<String>,
    /// Rules to keep if the user picks "always allow" (yours to define).
    pub suggestions: Vec<Value>,
}
persist!(PermissionRequest { request_id, tool_name, input, description, tool_use_id, suggestions });

/// How a turn ended.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnResult {
    /// The turn failed.
    pub is_error: bool,
    /// How it ended, e.g. `success`, `error_during_execution` (interrupted).
    pub subtype: String,
    /// The agent's final text, or the error.
    pub result: Option<String>,
    /// What the agent has cost so far, in US dollars: a running total, not
    /// this turn's share. The app takes the difference from the last one,
    /// and only when [`Event::TurnUsage`] doesn't give every model's cost.
    /// It may start from what a resumed session cost before (Claude Code
    /// carries that over).
    pub cost_usd: Option<f64>,
    /// How long the turn took, in milliseconds.
    pub duration_ms: Option<u64>,
    /// Tokens the turn generated.
    pub output_tokens: Option<u64>,
}
persist!(TurnResult { is_error, subtype, result, cost_usd, duration_ms, output_tokens });

/// How full the context window is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContextUsage {
    /// Used, buffer and free slices, in the agent's order.
    pub categories: Vec<ContextCategory>,
    /// What's inside the messages: (label, tokens).
    pub message_parts: Vec<(String, u64)>,
    /// Tokens in use.
    pub total_tokens: u64,
    /// The window's size, in tokens.
    pub max_tokens: u64,
    /// Compaction starts at this many tokens (`None`: never on its own).
    pub auto_compact_at: Option<u64>,
}
persist!(ContextUsage { categories, message_parts, total_tokens, max_tokens, auto_compact_at });

/// One slice of the context window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContextCategory {
    /// Stable id, e.g. `system_prompt`, `messages`, `free_space`.
    pub id: String,
    /// What to call it, e.g. `Messages`.
    pub name: String,
    /// Its size, in tokens.
    pub tokens: u64,
    /// Used, buffer or free.
    pub kind: ContextKind,
}
persist!(ContextCategory { id, name, tokens, kind });

/// What a [`ContextCategory`] is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ContextKind {
    /// Occupies the window (system prompt, tools, messages, …).
    #[default]
    Used,
    /// Kept free for compaction.
    Buffer,
    /// Still free.
    Free,
}
persist_enum!(ContextKind { Used, Buffer, Free });

/// Work the agent runs beside the conversation: a background command, a
/// subagent, ….
#[derive(Clone, Debug, PartialEq)]
pub enum TaskEvent {
    /// A task started.
    Started {
        /// Your id for it; the other task events and [`Command::StopTask`] use it.
        id: String,
        /// The tool call that started it.
        tool_use_id: Option<String>,
        /// What it does, in a line.
        description: String,
        /// The agent's word for it, e.g. `local_bash`, `local_agent`.
        kind: String,
        /// Started in the background (`false`: the turn waits for it).
        background: bool,
    },
    /// Every task running in the background now.
    Background {
        /// The tasks.
        tasks: Vec<TaskBrief>,
    },
    /// A task's status changed.
    Status {
        /// The task's id.
        id: String,
        /// The agent's word for its status, e.g. `killed`.
        status: String,
    },
    /// A task ended.
    Ended {
        /// The task's id.
        id: String,
        /// The tool call that started it.
        tool_use_id: Option<String>,
        /// `completed`, `failed`, `stopped`, ….
        status: String,
        /// A file holding its output, if there is one.
        output_file: Option<String>,
        /// What it came to, in a line or two.
        summary: Option<String>,
    },
    /// How far along a task is (subagents).
    Progress {
        /// The task's id.
        id: String,
        /// The tool call that started it.
        tool_use_id: Option<String>,
        /// Tokens it has used so far.
        tokens: Option<u64>,
        /// Tool calls it has made so far.
        tool_uses: Option<u64>,
        /// The tool it used last.
        last_tool: Option<String>,
    },
}

impl TaskEvent {
    fn to_json(&self) -> Value {
        let (ty, fields) = match self {
            TaskEvent::Started { id, tool_use_id, description, kind, background } => (
                "started",
                object([
                    ("id", id.to_json()),
                    ("tool_use_id", tool_use_id.to_json()),
                    ("description", description.to_json()),
                    ("kind", kind.to_json()),
                    ("background", background.to_json()),
                ]),
            ),
            TaskEvent::Background { tasks } => ("background", object([("tasks", tasks.to_json())])),
            TaskEvent::Status { id, status } => {
                ("status", object([("id", id.to_json()), ("status", status.to_json())]))
            }
            TaskEvent::Ended { id, tool_use_id, status, output_file, summary } => (
                "ended",
                object([
                    ("id", id.to_json()),
                    ("tool_use_id", tool_use_id.to_json()),
                    ("status", status.to_json()),
                    ("output_file", output_file.to_json()),
                    ("summary", summary.to_json()),
                ]),
            ),
            TaskEvent::Progress { id, tool_use_id, tokens, tool_uses, last_tool } => (
                "progress",
                object([
                    ("id", id.to_json()),
                    ("tool_use_id", tool_use_id.to_json()),
                    ("tokens", tokens.to_json()),
                    ("tool_uses", tool_uses.to_json()),
                    ("last_tool", last_tool.to_json()),
                ]),
            ),
        };
        tagged("task", ty, fields)
    }
}

/// A task in the background ([`TaskEvent::Background`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskBrief {
    /// Its id, as in [`TaskEvent::Started`].
    pub id: String,
    /// The agent's word for it, e.g. `local_bash`.
    pub kind: String,
    /// What it does, in a line.
    pub description: String,
}
persist!(TaskBrief { id, kind, description });

/// How a request used the prompt cache, in tokens.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CacheUsage {
    /// Read from the cache.
    pub read: u64,
    /// Written with the 5-minute lifetime.
    pub written_5m: u64,
    /// Written with the 1-hour lifetime.
    pub written_1h: u64,
}
persist!(CacheUsage { read, written_5m, written_1h });

/// Tokens a request (or a turn) used, as the provider counts them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TokenCounts {
    /// The uncached part of the prompt.
    pub input: u64,
    /// Generated.
    pub output: u64,
    /// Read from the prompt cache.
    pub cache_read: u64,
    /// Written to the cache with the 5-minute lifetime.
    pub written_5m: u64,
    /// Written to the cache with the 1-hour lifetime.
    pub written_1h: u64,
}
persist!(TokenCounts { input, output, cache_read, written_5m, written_1h });

/// What one API request used (see [`Event::Usage`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RequestUsage {
    /// The message it made, as in [`Event::Assistant`]. Empty: your own
    /// message streaming now (the last [`Event::MessageStart`]'s), for
    /// figures that come at the end of its stream.
    pub message_id: String,
    /// Set when a subagent (that tool call) made the request.
    pub parent_tool_use_id: Option<String>,
    /// The model that answered; `None`: as reported before for the message.
    pub model: Option<String>,
    /// What it used. If you can only say what a subagent's reply had
    /// generated when it started (Claude Code), its output is a lower
    /// bound; [`Event::TurnUsage`] has the real total.
    pub tokens: TokenCounts,
    /// You know only the total written to the cache: `written_5m` holds it
    /// all, a guess. It doesn't replace a split you reported before for the
    /// message, unless it's more.
    pub writes_unsplit: bool,
}
persist!(RequestUsage { message_id, parent_tool_use_id, model, tokens, writes_unsplit });

/// One model's share of a turn (see [`Event::TurnUsage`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelUsage {
    /// The model, as the provider names it.
    pub model: String,
    /// What the turn used of it.
    pub tokens: TokenCounts,
    /// In US dollars; `None` when you don't know. When every model's is
    /// set, their sum is the turn's cost, so include everything billed
    /// (a compaction's summary, a subagent's requests).
    pub cost_usd: Option<f64>,
}
persist!(ModelUsage { model, tokens, cost_usd });

/// A message from another session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PeerMessage {
    /// The sender's process id, when the agent checked it's a local session.
    pub pid: Option<i32>,
    /// The sender's address, e.g. `uds:/tmp/cc-socks/<pid>.sock`.
    pub from: String,
    /// The name the sender goes by, if it said.
    pub name: Option<String>,
    /// The message.
    pub body: String,
    /// A subagent handing its report back: (task id, report).
    pub handback: Option<(String, String)>,
}
persist!(PeerMessage { pid, from, name, body, handback });

#[cfg(test)]
mod tests {
    use super::*;

    /// What an older SDK's provider sends reads with every new field empty;
    /// a model without a group writes none, so its JSON is as it was.
    #[test]
    fn older_announcements_read_with_defaults() {
        let old = Value::parse(
            r#"{"name": "Old", "available": true, "models": [{"value": "m", "display_name": "M",
                "description": "", "effort_levels": []}]}"#,
        )
        .unwrap();
        let info = ProviderInfo::from_json(&old).unwrap();
        assert_eq!(info.name, "Old");
        assert_eq!(info.models[0].group, None);
        let defaults = ProviderInfo::default();
        assert_eq!(
            (&info.blurb, &info.install_url, &info.icon, &info.sign_in, info.imports_in_place),
            (&defaults.blurb, &defaults.install_url, &defaults.icon, &defaults.sign_in, false)
        );
        assert!(!info.picks_models, "a provider that doesn't say: its new models are news");
        assert!(info.models[0].to_json().get("group").is_none());
        assert!(info.modes.is_empty(), "no modes said: every mode");
        let pi =
            ProviderInfo { modes: vec![PermissionMode::FullAccess], ..ProviderInfo::default() };
        assert_eq!(pi.to_json().get("modes").unwrap().to_string(), r#"["FullAccess"]"#);
        assert_eq!(ProviderInfo::from_json(&pi.to_json()).unwrap().modes, pi.modes);
        let grouped = Model { group: Some("G".into()), ..info.models[0].clone() };
        assert_eq!(Model::from_json(&grouped.to_json()), Some(grouped));
    }

    #[test]
    fn ask_rules_that_cover_hal() {
        let asks = |rules: &[&str]| {
            Rules { ask: rules.iter().map(|r| (*r).to_owned()).collect(), ..Rules::default() }
                .asks_before_hal()
        };
        assert!(!asks(&[]));
        assert!(!asks(&["Bash(git push:*)", "Edit"]));
        assert!(asks(&["hal"]));
        assert!(asks(&["mcp__hal__hal"]));
        assert!(asks(&["hal(thread send)"]));
        assert!(asks(&["Bash(hal thread send:*)"]));
        assert!(asks(&["Bash(/Applications/X.app/Contents/MacOS/hal call:*)"]));
        assert!(asks(&["Bash('/Applications/My Apps/X.app/Contents/MacOS/hal' thread send:*)"]));
        assert!(asks(&["Bash(\"/opt/hal\" call:*)"]));
        assert!(!asks(&["Bash('/opt/halt' x)"]));
        assert!(!asks(&["halt"]));
    }

    /// One of every event, as the host's test (`src/agent/protocol.rs`)
    /// builds them: both must match `tests/agent-events.json`.
    fn every_event() -> Vec<Event> {
        let request = PermissionRequest {
            request_id: "r".into(),
            tool_name: "Bash".into(),
            input: Value::parse(r#"{"command":"ls"}"#).unwrap(),
            description: Some("List".into()),
            tool_use_id: Some("t".into()),
            suggestions: vec![],
        };
        vec![
            Event::Initialized {
                models: vec![Model {
                    value: "m".into(),
                    display_name: "M".into(),
                    description: "d".into(),
                    effort_levels: vec!["low".into()],
                    group: None,
                }],
                commands: vec![CommandInfo {
                    name: "c".into(),
                    description: "d".into(),
                    argument_hint: "a".into(),
                }],
                version: Some("1".into()),
            },
            Event::Compacted {
                trigger: Some("manual".into()),
                pre_tokens: Some(10),
                post_tokens: None,
            },
            Event::SessionInfo {
                session_id: "s".into(),
                cwd: Some("/p".into()),
                model: None,
                permission_mode: Some(PermissionMode::FullAccess),
                skills: vec!["k".into()],
            },
            Event::Skills { names: vec!["k".into()] },
            Event::MessageStart { message_id: "m1".into() },
            Event::BlockStart { index: 0, kind: BlockKind::Text },
            Event::BlockStart {
                index: 1,
                kind: BlockKind::ToolUse { id: "t".into(), name: "Bash".into() },
            },
            Event::BlockDelta { index: 0, delta: Delta::Text("hi".into()) },
            Event::BlockDelta { index: 1, delta: Delta::InputJson("{".into()) },
            Event::BlockStop { index: 0 },
            Event::Assistant {
                message_id: "m1".into(),
                parent_tool_use_id: None,
                blocks: vec![
                    ContentBlock::Text { text: "hi".into() },
                    ContentBlock::Thinking { text: "hm".into() },
                    ContentBlock::ToolUse {
                        id: "t".into(),
                        name: "Bash".into(),
                        input: Value::parse(r#"{"command":"ls"}"#).unwrap(),
                    },
                ],
                cache: Some(CacheUsage { read: 1, written_5m: 2, written_1h: 3 }),
            },
            Event::UserEcho { text: "hello".into() },
            Event::Checkpoint { id: "u".into(), user: true },
            Event::PeerMessage(PeerMessage {
                pid: Some(7),
                from: "uds:x".into(),
                name: None,
                body: "b".into(),
                handback: Some(("a".into(), "r".into())),
            }),
            Event::ToolResults {
                parent_tool_use_id: Some("p".into()),
                results: vec![ToolResult {
                    tool_use_id: "t".into(),
                    content: "out".into(),
                    is_error: true,
                }],
            },
            Event::PermissionRequest(request),
            Event::PermissionWithdrawn { request_id: "r".into() },
            Event::ContextUsageUnsupported,
            Event::CommandFailed { command: "set_model".into(), error: "no".into() },
            Event::ContextUsage(ContextUsage {
                categories: vec![ContextCategory {
                    id: "messages".into(),
                    name: "Messages".into(),
                    tokens: 5,
                    kind: ContextKind::Buffer,
                }],
                message_parts: vec![("Tool calls".into(), 4)],
                total_tokens: 5,
                max_tokens: 100,
                auto_compact_at: Some(90),
            }),
            Event::Task(TaskEvent::Started {
                id: "b".into(),
                tool_use_id: Some("t".into()),
                description: "d".into(),
                kind: "local_bash".into(),
                background: true,
            }),
            Event::Task(TaskEvent::Background {
                tasks: vec![TaskBrief {
                    id: "b".into(),
                    kind: "local_bash".into(),
                    description: "d".into(),
                }],
            }),
            Event::Task(TaskEvent::Status { id: "b".into(), status: "killed".into() }),
            Event::Task(TaskEvent::Ended {
                id: "b".into(),
                tool_use_id: None,
                status: "completed".into(),
                output_file: Some("/o".into()),
                summary: None,
            }),
            Event::Task(TaskEvent::Progress {
                id: "b".into(),
                tool_use_id: None,
                tokens: Some(3),
                tool_uses: Some(1),
                last_tool: Some("Read".into()),
            }),
            Event::Usage(RequestUsage {
                message_id: "m1".into(),
                parent_tool_use_id: Some("t".into()),
                model: Some("opus".into()),
                tokens: TokenCounts {
                    input: 1,
                    output: 2,
                    cache_read: 3,
                    written_5m: 4,
                    written_1h: 5,
                },
                writes_unsplit: true,
            }),
            Event::TurnUsage {
                models: vec![ModelUsage {
                    model: "opus".into(),
                    tokens: TokenCounts { input: 1, ..Default::default() },
                    cost_usd: Some(0.5),
                }],
            },
            Event::Result(TurnResult {
                is_error: false,
                subtype: "success".into(),
                result: Some("done".into()),
                cost_usd: Some(0.25),
                duration_ms: Some(1200),
                output_tokens: Some(9),
            }),
            Event::Stderr { line: "warn".into() },
            Event::ProcessStarted { pid: 42 },
            Event::Exited { code: Some(1) },
            Event::SessionState { state: Value::parse(r#"{"config_dir":"/c"}"#).unwrap() },
            Event::WorkDir { path: "/p/sub".into() },
        ]
    }

    #[test]
    fn events_match_the_hosts_json() {
        let expected = Value::parse(include_str!("../tests/agent-events.json")).unwrap();
        let expected = expected.as_array().unwrap();
        let events = every_event();
        assert_eq!(events.len(), expected.len());
        for (event, expected) in events.iter().zip(expected) {
            assert_eq!(&event.to_json(), expected, "{event:?}");
        }
    }

    #[test]
    fn reads_the_hosts_commands() {
        let commands = Value::parse(include_str!("../tests/agent-commands.json")).unwrap();
        let commands: Vec<Command> =
            commands.as_array().unwrap().iter().map(|c| Command::from_json(c).unwrap()).collect();
        let request = PermissionRequest {
            request_id: "r".into(),
            tool_name: "AskUserQuestion".into(),
            input: Value::parse("{}").unwrap(),
            description: None,
            tool_use_id: None,
            suggestions: vec![Value::parse(r#"{"type":"addRules"}"#).unwrap()],
        };
        assert_eq!(
            commands,
            [
                Command::Send {
                    content: vec![Value::parse(r#"{"type":"text","text":"hi"}"#).unwrap()]
                },
                Command::Interrupt,
                Command::StopTask { task_id: "b".into() },
                Command::SetModel { model: "m".into() },
                Command::SetEffort { effort: None },
                Command::SetMode { mode: PermissionMode::AcceptEdits },
                Command::ContextUsage,
                Command::Allow {
                    request: request.clone(),
                    input: Some(Value::parse(r#"{"answers":{}}"#).unwrap()),
                    remember: true,
                },
                Command::Deny { request },
            ]
        );
    }

    #[test]
    fn imported_skills_read_from_start_and_probe_and_select_free_names() {
        let args = vec!["s1".to_owned(), include_str!("../tests/agent-start.json").to_owned()];
        let Some(Ok(Request::Start { config, .. })) = Request::parse("agent.start", &args) else {
            panic!("not a start request");
        };
        let state = config.session_state.as_ref().and_then(|s| s.get("config_dir"));
        assert_eq!(state.and_then(Value::as_str), Some("/c"));
        let imported = config.hal.imported_skills.expect("sent");
        assert_eq!((imported.version, imported.generation), (IMPORTED_SKILLS_VERSION, 3));
        assert_eq!(imported.skills[0].name, "release-notes");
        assert_eq!(imported.skills[0].scope, "repo");
        assert!(imported.skills[1].manual_only);
        assert_eq!(imported.trust_paths, ["/tmp/example-app"]);
        // An older app's start request has none.
        let old = r#"{"cwd":"/p","permission_mode":"Ask","hal":{"thread":"t","mcp":{"name":"hal","command":"hal"}}}"#;
        let Some(Ok(Request::Start { config, .. })) =
            Request::parse("agent.start", &["s".to_owned(), old.to_owned()])
        else {
            panic!("not a start request");
        };
        assert_eq!(config.hal.imported_skills, None);
        assert_eq!(config.session_state, None);

        let probe = vec![
            "/tmp/example-app".to_owned(),
            r#"{"version":1,"generation":2,"trust_paths":["/tmp/example-app"],"skills":[{"name":"Deploy","scope":"repo"},{"name":"notes","scope":"home"},{"name":"NOTES","scope":"home"},{"name":"lint","scope":"repo"},{"name":"manual","scope":"home","manual_only":true}]}"#.to_owned(),
        ];
        let imported = ImportedSkills::from_probe(&probe).expect("sent");
        let names: Vec<_> =
            imported.select(["deploy", "other"]).into_iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["notes", "lint", "manual"]);
        assert_eq!(imported.trust_paths, ["/tmp/example-app"]);
        // An untrusted checkout: home skills only; and no manual-only ones
        // for an agent that can't keep them so.
        let passable = imported.passable(false, false);
        let names: Vec<_> = passable.select(["x"]).into_iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["notes"]);
        assert_eq!(ImportedSkills::from_probe(&probe[..1]), None);
    }

    fn prepare_args_without_json() -> Vec<String> {
        vec!["prepare-1".to_owned()]
    }

    #[test]
    fn reads_the_hosts_start_request() {
        let args = vec!["s1".to_owned(), include_str!("../tests/agent-start.json").to_owned()];
        let Some(Ok(Request::Start { session, config })) = Request::parse("agent.start", &args)
        else {
            panic!("not a start request");
        };
        assert_eq!(session, "s1");
        assert_eq!(config.cwd, "/p");
        assert_eq!(config.model.as_deref(), Some("m"));
        assert_eq!(config.permission_mode, PermissionMode::Ask);
        assert_eq!((config.fork_session, config.resume_at.as_deref()), (true, Some("u")));
        assert_eq!(config.env.get("HAL_THREAD").map(String::as_str), Some("t"));
        assert_eq!(config.hal.mcp.args, ["mcp"]);
        assert_eq!(config.hal.rules.deny, ["Bash(rm:*)"]);
        assert!(config.hal.rules.allow.is_empty(), "left out when empty");
        assert_eq!(config.hal.preapproved, ["thread list"]);
        assert_eq!(Request::parse("other", &args), None);
        let prepare =
            vec!["prepare-1".to_owned(), include_str!("../tests/agent-prepare.json").to_owned()];
        assert_eq!(Request::parse(PREPARE, &prepare), None, "not one of those");
        let Some(Ok((request, prepare))) = PrepareRequest::parse(PREPARE, &prepare) else {
            panic!("not a prepare request");
        };
        assert_eq!((request.as_str(), prepare.resume.as_str()), ("prepare-1", "s"));
        assert_eq!(prepare.account.as_deref(), Some("work"));
        let dir = prepare.session_state.as_ref().and_then(|s| s.get("config_dir"));
        assert_eq!(dir.and_then(Value::as_str), Some("/c"));
        assert!(matches!(
            PrepareRequest::parse(PREPARE, &prepare_args_without_json()),
            Some(Err(_))
        ));
        assert_eq!(PrepareRequest::parse("agent.start", &args), None);
        assert!(matches!(Request::parse("agent.command", &args[..1]), Some(Err(_))));
    }
}
