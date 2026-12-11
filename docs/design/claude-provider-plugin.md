# Finish moving Claude Code into its provider plugin (#646): plan

Revised 2026-12-11 after a design challenge (Codex, thread 8bb84b2f). Facts checked against
`main` at `3d1d0ecd6`.

## Where things stand

New Claude sessions already run in `hal.claude` (`AgentSession::start` always starts a plugin
session, `src/agent/session.rs:150`). What is still Claude-specific in the host:

| Part | Where | Live or legacy |
|---|---|---|
| Native `claude -p` session and its parser (the plugin has its own copy) | `src/claude/session.rs`, `protocol.rs`; `Inner::Claude`, `Handoff::Claude`, `ThreadHandoff.session`, `is_plugin()` branches | Legacy: sessions adopted from older builds |
| Settings migration inputs | `settings.claude_off`, `claude_config_dir`, `prompt_cache_1h`; WIT `legacy-claude-settings`, `prompt-cache-1h`'s fallback | Legacy, but still read by the plugin's one-time migration |
| WIT functions nothing calls | `set-claude-enabled`, `cli-version`, `slash-commands` | Dead |
| `set-prompt-cache-1h` | the host writes into `hal.claude`'s own kv for it | Live, circular |
| Config folder and session copy | `src/claude/config_dir.rs`; `Thread.claude_config_dir`, `resume_pending`, `prepare_resume` | Live |
| Transcript cwd | `refresh_location` reads Claude's transcript | Live |
| Accounts | `src/claude/accounts.rs`; `Thread.account`, `pin_account`, `take_account_env`, `set_account`; WIT account functions; `remote-proto` `Account`, `SetModel.account`, `NewThread.account`; CLI `--account`; phones | Live |
| `--settings` hooks and the skills package | `src/claude/integration.rs`, `src/plugins/skill.rs` (writes `.claude-plugin/plugin.json`), `HalTools.claude_settings` | Live |

## Principles

- **The host keeps the guarantees.** Durable delivery (the outbox), forks, handovers, account
  selection and remote thread actions stay in the host. The provider does the
  provider-specific work and reports the result; the host commits state only on success.
- **Provider session state.** A provider can keep a small opaque JSON value with each session,
  saved beside the session's resume token and account, returned in `StartRequest`. It lives in
  the agent protocol (JSON), so the WIT doesn't change.
- **Nothing in use leaves the WIT or `remote-proto`.** Removed record fields break plugins built
  against older WIT, and removed protocol fields break shipped phones. Functions nothing calls
  are removed; a compiled plugin that doesn't import them still links.
- **Each stage is one branch**, built by a builder thread, reviewed by another agent, merged on
  its own, with failure-path tests listed in its issue.

## Stages

**1. Retire the legacy native session** (m, independent).
Delete `src/claude/session.rs`, `protocol.rs`, `Inner::Claude` and the `is_plugin()` branches.
Keep a small reader for the old handoff format: native entries go to process cleanup before
threads claim their handoffs, their threads are restored as interrupted (like any interrupted
turn), and they resume through the plugin on the next send. Plugin handoffs in the same file
stay adoptable. *Cost:* a native turn running at the upgrade stops, and output since its last
save can be lost (needs the user's OK). Tests: a handoff file with a native entry, with a mix of
native and plugin entries, and a native entry mid-turn.

**2. Remove the dead WIT functions** (s, independent).
Remove `set-claude-enabled`, `cli-version` and `slash-commands` from the WIT and the host.
Before: list the imports of every shipped component (the built-ins' wasm and the SDK's
dependencies, and the user's own plugins) to confirm none imports them. After: run the frozen
`compat_probe` test. `hal.claude` keeps its prompt-cache preference in its own kv, so
`set-prompt-cache-1h` goes too (the plugin is its only caller). The migration readers
(`legacy-claude-settings`, the `prompt-cache-1h` fallback, the three settings fields) stay
until a later release, because a skipped release or an unloaded plugin may still need them.

**3. Provider session state, `work-dir`, and the import path** (l).
- Session state saved with the resume token and account, on the live session and on past
  sessions. Fork-at-item and a handback restore the matching state and account; a fresh start
  clears it.
- Legacy seed: a Claude session with a saved `claude_config_dir` gets it as its state. A past
  session without one keeps today's discovery fallback. Old folder-to-account pinning is kept
  when the default has since changed.
- Imports pass the source folder as session state instead of the host writing
  `claude_config_dir` (test a custom root outside home).
- A generic `work-dir` agent event replaces reading Claude's transcript for the thread's
  folder. The host's branch refresh keeps running when the folder stays the same.
- No behaviour change yet: the host still copies sessions, reading the folder from the state.

**4. Provider preparation; the session copy moves into the plugin** (l, after 3).
- The host keeps its preparation gate: messages wait in the outbox. The host sends the
  provider a JSON preparation request (`agent.prepare`: target account, recorded state) and
  waits for its answer.
- `hal.claude` copies with an asynchronous process helper (it has the `process` capability; no
  new WIT, no main-thread I/O): the recorded source wins over a stale target; sibling data and
  file history first, the transcript last. It answers with the new state or an error.
- On success the host records the new state, commits the account, and writes the move divider.
  On failure the account stays, no divider, and the queued messages stay editable and
  retryable. The CLI's availability is checked before the outbox drains.
- The host's copy code (`config_dir.rs`'s copy and resume, `resume_pending`) goes.
- Tests: copy failure, source folder gone, CLI missing, restart during preparation, restart
  mid-turn after delivery (the process is adopted, nothing is copied or resent).

**5. Provider-neutral accounts** (l, after 4).
- One account channel that each provider publishes, keyed by the publisher. The host, the
  composer and schedules read it. `src/claude/accounts.rs` and the Claude-only parsing go.
- Kept as they are: first-launch environment copying under thread overrides, default pinning,
  and the fallback when an account disappears.
- Remote: the old `accounts` list stays Claude-only (an empty model list means "every Claude
  model" to shipped clients). A new optional provider-keyed catalog carries all providers; new
  clients fall back to the old list as Claude, default first. `SetModel.account` applies to the
  target provider, after the model switch (today the account is set first, which can start a
  copy for the departing session). Tests in both directions with overlapping ids and empty
  model lists.
- The composer, schedules, the CLI and phones drop their `"hal.claude"` checks.

**6. `--settings` hooks and the skills package** (m, independent once its inputs are agreed).
`hal.claude` builds its `--settings` from `HalTools`, with one source for the preapproved
command list (today split between `integration.rs` and `hal_rules.rs`), and writes or ships the
`.claude-plugin/plugin.json` the host writes today. The plugin is updated before
`claude_settings` is dropped, so an older plugin never launches without the hooks. The generic
pid-to-thread lookup and the sender-name fallback stay in the host.

## Order

Stages 1, 2 and 6 are independent. Stages 3, 4 and 5 run in that order.

## What stays in the host

The thread engine and outbox; account selection as a generic id per thread; the account move as
an action that commits only on success; the remote protocol's account fields (plus the new
provider-keyed catalog); the migration readers for now.

## Decided

- Unused WIT functions are removed (2026-12-11).
- Accounts: selection stays in the host, provider-neutral; folders and copies go to the plugin
  (recommended by both the plan and the design challenge; to be confirmed by the user).

## Open

- Stage 1's cost: may a native turn still running at the upgrade stop?
