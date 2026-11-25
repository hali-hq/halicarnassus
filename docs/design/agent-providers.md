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
- **For plugins**, with new functions only:
  - `providers() -> list<provider-info>`: Claude Code first.
  - `thread-provider(thread) -> option<string>`
  - model values of providers other than Claude are qualified as `<plugin-id>:<model>` (e.g.
    `hal.codex:gpt-5.5`), so `models()`, `set-model` and `start-thread` work unchanged. Only
    registered provider ids count as a prefix: Bedrock model ids have colons too.
  - Claude models keep their bare values, so saved threads and settings still mean the same.
- **Picking:** a thread takes its provider from its model until it has had a session; after
  that, a model of another provider is refused with a notice. The composer offers a started
  thread only its provider's models, and groups a new thread's by provider.

## Claude-specific pieces and where they go

- **Into `hal.claude`:**
  - the stream-json protocol (`src/claude/protocol.rs`) and spawn flags (`session.rs`);
  - `probe`;
  - `suggest_title`, which other providers fall back to when they have no `agent.title`;
  - the config folder (`config_dir.rs`) and the prompt-cache setting, which become its own
    Settings section;
  - transcript lookup and `--resume`/`--fork-session`.
- **Stays in the host:**
  - `skill.rs` writes the hal skill folder, the `hal` MCP config and the hal permission rules.
    It now passes them to `agent.start` as a provider-neutral "hal integration" record (MCP
    server command, rules, skill folder, hook command), and each provider uses what it can.
  - Claude's `--settings` with its PreToolUse hooks is built by `hal.claude` from that record.
- **Leftover cleanup:** `live.rs` today ends orphaned `claude` processes after a crash. The
  process registry gets the same thing for every plugin process (pid + start time in a file),
  which the terminal plugin needs too.
- **Persisted state:**
  - `ThreadSnapshot` gains `provider: Option<String>`, where `None` means `hal.claude`, so old
    threads load unchanged.
  - `session_id` becomes the provider's resume token.
  - `claude_config_dir` moves into an opaque per-thread `provider_state` the plugin owns.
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
3. **`hal.claude`.** Port the protocol, spawning, probe, title, config folder and prompt-cache
   setting into the plugin, and route Claude threads through it. Keep the native engine as a
   fallback while the plugin fails to load. Remove it once `hal.claude` has run for a while.
   *Done (T-hybh):* Claude threads' sessions run through `hal.claude` (`plugins/claude`). It
   spawns `claude -p` as a plugin process, through `env` so variables the app wants unset are
   (`HAL_UNSET`), and finds the CLI in `CLAUDE_BIN`, both set by the host. It reports the
   process id (`process_started`, via the new `process-pid`) for the task manager and for
   peer messages. The model catalog, slash commands, title suggestions and the config-folder
   setting stay in the host for now. New sessions fall back to the native engine while
   `hal.claude` isn't loaded or has crashed, or with `HAL_NATIVE_CLAUDE=1`. Built-in
   providers may run processes without asking.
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
   (`item/tool/requestUserInput`) are declined for now.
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
