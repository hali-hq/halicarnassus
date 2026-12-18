# Agent providers (T-38xc)

Threads run more than Claude Code: OpenAI's Codex, Google's Antigravity and Gemini CLI. Each
*provider* is a plugin, and Claude Code becomes one too (`hal.claude`).

## Decisions (with the user, 2026-11-22)

- **Providers are agent CLIs**, not API backends for Claude Code. First Codex (`codex
  app-server`), then Antigravity (`agy acp`) and Gemini CLI (`gemini --acp`) through one
  Agent Client Protocol (ACP) plugin.
- **Generic provider concept, through plugins.** Claude Code moves behind it **first**, so the
  richest provider shapes the interface. Codex follows, then ACP.
- **The model picker chooses the provider.** It lists every provider's models, grouped. A new
  thread takes the provider of the model you pick. A started thread keeps its provider, so only
  that provider's models are offered. Settings → Composer's default model can be any
  provider's.
- **Restart in place keeps every provider's turns running**, as it does Claude's today.
- **Other providers get the `hal` MCP tool.** For now the halicarnassus skills stay Claude-only.
- **Provider plugins are built in.** If a CLI is missing or logged out, its models don't show,
  and Settings says why.
- **Other providers are off until the user turns them on** (decided 2026-11-23). Each has a tab
  in Settings › Providers with an Off/On choice. While off it runs nothing and offers no models.
  Threads already on it keep working, since a thread can't change provider.

## What moves and what stays

The host keeps the **thread engine**: items, streaming bookkeeping, the outbox and steering,
permission cards, tasks, persistence, the sidebar and the WIT surface plugins already use.
`Thread` stops talking to `ClaudeSession` and talks to an **agent session** instead: it sends
commands and receives `AgentEvent`s.

A **provider plugin** owns its CLI end to end:
- it spawns the CLI as a plugin process (the `process` capability), which already outlives hot
  reloads and restarts in place;
- it reads the CLI's output (`process-output` → `process-read`);
- it parses that protocol and emits normalized `AgentEvent`s into the thread;
- it turns the host's commands into protocol writes (`process-write`).

The event model is today's `ClaudeEvent`, renamed and made provider-neutral. It is already
nearly that: messages, blocks and deltas, tool uses and results, permission requests, turn
results, context usage, tasks and compaction. Providers emit the parts they have. Codex and ACP
emit no `Task`, `PeerMessage` or cache usage, and the UI already copes with their absence.

## The contract

The contract may only grow by adding things (no new record fields or variant cases), so:

- **Events and commands are JSON.** Their types are in the host's `src/agent/protocol.rs`
  (serde), with tests that pin the JSON form down. The SDK can't share them: it deliberately
  has no dependencies, serde included, so plugins build anywhere. Instead, phase 2 mirrors
  them in `sdk::agent` on top of the SDK's own `json` module, and a test checks that both read
  the same sample JSON. New event kinds can be added later without breaking plugins. Unknown
  event kinds are ignored.
- **A plugin declares itself a provider** with the capability `agent-provider` (an existing
  manifest field, no approval: what a provider can do to the system it does through
  processes, which need it). It *pushes* what it offers with `agent-provide(info)`: name,
  whether its CLI is ready, a note, its models. Asking would need a synchronous call, and
  listing models means asking the CLI, which takes a while.
- **Host → provider** goes through the existing `call` export, three reserved methods:
  `agent.start [session, start-request]`, `agent.command [session, command]` (every
  `AgentCommand`: send, interrupt, stop-task, set-model/effort/mode, context-usage, allow,
  deny) and `agent.stop [session]`. They're queued and delivered in order from the main
  thread, never reentrantly. Calls return at once; results come back as events. A failed call
  becomes a `command_failed` event (and `exited`, for a start).
- **Provider → host** goes through `agent-emit(session, events)`, a JSON array. No offsets in
  it: the plugin keeps its read offsets in its session store, which survives its crashes and
  restarts in place like its processes do. Events for a session no thread has adopted yet
  (just after a restart) wait for it; events that arrive while a thread is paused for a
  handoff are handed over with it.
- **For plugins**, `providers()` lists the registered providers and `thread-provider(thread)`
  returns the provider for a particular thread. Every provider qualifies its models as
  `<plugin-id>:<model>`. Older saved Claude aliases, including Bedrock IDs containing a colon,
  are qualified when read.
- **Picking:** a thread takes its provider from its model until it has had a session; after
  that, a model of another provider is refused with a notice. The composer offers a started
  thread only its provider's models, and groups a new thread's by provider.

### Background model selection (2026-11-26)

The mini-agent and thread naming share one saved model choice. Automatic takes the fast model
advertised by the originating thread’s provider. A provider publishes its unqualified
`fast_model` in `agent-provide`. A background request arrives as `agent.utility` with the
request id, bare model, instructions, input and optional source session. The provider returns
assistant text or a command failure through `agent-emit` and cancels the request on `agent.stop`.

A provider that needs an existing turn advertises `utility: "AfterTurn"`. Hal names its worktree
from the first message immediately and asks for a title after the originating thread finishes
its first turn. Codex uses its native `thread/sample`, which returns no text when the model
attempts a tool. When Codex is pinned for a thread on another provider, naming falls back
to that thread provider’s fast model. Antigravity advertises Gemini Hydrogen for this purpose.

## Provider and host responsibilities

- `hal.claude` discovers its CLI, supplies models and project completions, and runs Claude
  sessions. Its Settings panel owns the enable switch, config folder and prompt-cache choice.
- Hal stores the conversation and creates worktrees with Git under `.hal/worktrees/`. Old
  Claude-managed worktrees keep their paths and branch names.
- `src/plugins/skill.rs` publishes skills and the Hal MCP server description. `hal.claude`
  builds its `--settings` (permission rules, `hal hook` hooks) from `HalTools` and writes the
  skills folder's `.claude-plugin/plugin.json` as it launches (`plugins/claude/src/hal_settings.rs`).
  The host's `src/claude/integration.rs` only feeds the deprecated `HalTools.claude_settings`
  and writes the same `plugin.json` for older plugins, until that field goes.
- Saved sessions carry their provider and its resume token. Hal recognizes older Claude
  sessions, including pending worktree requests.
- **Preparing a resume (#668).** A provider that says `prepares` gets
  `agent.prepare [request, {resume, account, session_state}]` before a thread resumes its
  session on an account, or moves it to another account. Messages wait in the outbox
  meanwhile. It answers on the request id with `session_state` (the new state) or
  `command_failed` (why not); the host waits up to 5 minutes, then sends `agent.stop` for
  the request. Only on success does the host record the state, commit the account and write
  the move divider. `hal.claude` copies the session into the account's config folder with a
  shell helper process. An older `hal.claude` that doesn't prepare gets the host's copy
  (`src/claude/config_dir.rs`) until `claude_settings` goes.
- **Accounts (#669).** A provider with accounts publishes them on `hal.accounts/v1`, one
  value per provider (`{"default", "list": [{"id", "name", "initials", "env", "models"}]}`,
  read with `hal_sdk::accounts`); where an account keeps its data stays the provider's. The
  host keeps the selection: a thread names an account id of its provider, pinned to the
  default at its first launch, which also copies the account's `env` under the thread's
  own; one that's gone runs on the default. The composer, schedules and `hal models` show
  every provider's. `hal.claude` also publishes the old `hal.claude.accounts/v1` (with
  folders) for one release, and records its folder in the session state at start.
- **The thread's folder** comes from the provider's `work_dir` event. `hal.claude` reads the
  end of each session's transcript in a worker (`read-files`) after tool results and at the
  end of a turn, one read per session at a time; the host no longer reads Claude's
  transcript.
- **Tool rendering:** `ui::tool_summary` and the conversation plugin know Claude's tool
  names. Providers map their items onto them where the meaning matches:
  - Codex `commandExecution` → `Bash {command}`
  - `fileChange` → `Edit`/`Write`
  - `webSearch` → `WebSearch`
  - `mcpToolCall` → `mcp__<server>__<tool>`
  - anything else → a generic tool with a title

## Risks

- **One plugin carries every Claude thread.** If `hal.claude` panics, those threads stall until
  it reloads. Their processes keep running (the host owns them), and with the offsets above,
  nothing is lost. The error box with **Reload** already exists. Keep the plugin small, and
  keep its parsing as tolerant as `protocol.rs` is.
- **The main thread and the call budget (~1.5 s per call).** Parsing a burst of deltas is
  well under that. Events are batched per `agent-emit` call, as `Thread::listen` batches them
  today.
- **The handoff gets simpler.** Thread handoff keeps only its streaming bookkeeping. The
  process, its pipes and its buffered output go through `processes::Registry::handoff`, and
  the plugin's parse state through `save-state`.

## Phases

1. **Host-side agent session (refactor, no behavior change).** Add `src/agent/`. `Thread`
   talks to `AgentSession`, with the native Claude engine behind it. Rename `ClaudeEvent` →
   `AgentEvent`, add `provider` to the snapshot. Tests stay green, and Claude threads behave
   as before.
2. **Provider plugins in the contract.** Add the `agent-provider` capability, the `agent.*`
   calls, `agent-emit`, `providers()`, `thread-provider()`, qualified model values, the
   registry's leftover cleanup, and SDK helpers (`sdk::agent`).
3. **`hal.claude`** runs sessions as host-managed plugin processes. T-hybh introduced
   the provider. T-g9v2 moved discovery, catalog and settings into it and made provider
   selection explicit. The native adapter can still adopt a session handed over by an older
   running build.
4. **`hal.codex`**: `codex app-server` over JSON-RPC.
   - The model list comes from `model/list`.
   - Threads map to `thread/start`, `thread/resume` and `thread/fork`.
   - Messages map to `turn/start` and `turn/interrupt`.
   - Approval requests become permission cards.
   - Permission modes map onto approval policy and sandbox: Ask → `on-request` +
     `workspace-write`; Accept edits → `on-failure` + `workspace-write`; Plan → `read-only`;
     Full access → `never` + `danger-full-access`.
   - The `hal` MCP server is passed through `-c mcp_servers.hal…`.
   *Done (T-3nn9):* `plugins/codex`. One app-server per session. A model probe at load
   provides the models (or says Codex isn't installed). Messages start a turn, or join the
   running one with `turn/steer`. Approvals of commands, file changes and MCP tool calls (MCP
   *elicitations*, tied to the latest tool call) become permission cards; "Always allow"
   sends Codex's proposed exec-policy amendment, or `acceptForSession`. Modes map as above,
   except Accept edits, which is `on-request` like Auto (`on-failure` is gone). Context usage
   comes from `thread/tokenUsage/updated`. Codex reports no cost. Questions
   (`item/tool/requestUserInput`) become question cards; the plugin turns the tool on outside
   Plan mode and tells the thread to use it.
5. **`hal.acp`**: one ACP client for Antigravity (`agy acp`) and Gemini CLI (`gemini --acp`).
   - Uses `session/new` with `mcpServers`, `session/load`, `session/prompt`, `session/cancel`
     and `session/request_permission`.
   *Done (T-r8qn), as `hal.antigravity`:* Antigravity only. The user dropped Gemini CLI
   (2026-11-25): it's deprecated. `plugins/antigravity`, one `agy acp` per session.
   - `agy` refuses sessions until `authenticate` (`oauth-personal`) is sent, even when logged in.
   - Sessions open with `session/new`, carrying the `hal` MCP server and the appended system
     prompt (`_meta.antigravity.systemPrompt.append`). They resume with `session/resume`, which
     doesn't replay history.
   - Model, thinking level and mode are session config options (`session/set_config_option`).
     The picker lists each model of the `model` option, with the effort levels its ids come in
     (`gemini-3.8-flash-low`, …). A model probe at load opens a session in `/tmp` to read them.
   - Modes: Ask → `default`, Accept edits → `accept-edits`, Auto → `auto`, Plan → `plan`.
     Full access → `auto`, with the plugin allowing whatever is still asked.
   - `hal` MCP calls go through unless the thread's rules ask before `hal` (now
     `agent::Rules::asks_before_hal`, shared with Codex).
   - ACP can't join a running turn. A message sent meanwhile waits in the plugin and starts the
     next turn, Stop included, as Claude Code does. The provider says it `echoes`, and echoes
     each prompt as it sends it, so the message joins the transcript there.
   - Tools map by ACP `kind`: `execute` → `Bash`, `read` → `Read`, `edit` → `Edit`/`Write` (from
     the diff), `fetch` → `WebFetch`/`WebSearch`, `mcp_<server>_<tool>` →
     `mcp__<server>__<tool>`. A `plan` update becomes a `TodoWrite`.
   - No fork: ACP has no `session/fork` here, so forking an Antigravity thread is refused.
     Antigravity reports no cost.
