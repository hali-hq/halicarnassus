# Provider accounts (#438)

Claude Code and Codex each hold several signed-in accounts. A thread runs on one of them, and
the user moves it to another by hand. The full session goes with it. Each account's limits show
in Usage and `hal quota`, and accounts are added and signed in from Settings.

## Decided with the user (settled)

- **Claude and Codex only.** Antigravity, Code Mode per account and automatic switching or
  failover are out of scope. Nothing here replicates a multi-account proxy.
- **Accounts are groups in the model menu** ("Claude · Work", "Claude · Personal"). Picking a
  model on another account asks first, as provider handover does. The thread then carries on
  with its **full session copied across**, not a recap.
- **Limits per account**, read directly from each signed-in account, not through the proxy.
- **Sign in from the app:** Settings → Add account runs the CLI's own login in a terminal pane.

Decided with the user after the first draft (they were open questions 1–5):

- **Each account's setup stays separate.** Every folder keeps its own settings, hooks, skills,
  agents, commands, `CLAUDE.md`/`AGENTS.md` and MCP servers. The app doesn't link, copy or sync
  any of it, and Settings says so (§3). Rejected: symlinking the read-mostly parts to the
  default account's folder and copying settings once, and having the app keep everything in
  sync (that means editing the CLIs' own files).
- **Environment auth:** the migrated account keeps inheriting auth variables from the app's
  environment. Accounts added in the app remove them (§1). Rejected: removing them for every
  account (breaks today's proxy setups), and inheriting them everywhere (every account would be
  the same login).
- **Removing an account keeps its threads.** Their next message asks which account to continue
  on, and the session is copied from the old folder (§4). Rejected: refusing removal until the
  threads have moved, and archiving them.
- **If Codex refuses a rollout made by another ChatGPT account,** the switch falls back to the
  recap handover with a notice (§3). Rejected: refusing the switch.
- **Agents and plugins:** new threads and schedules may name any account. Moving a started
  thread needs the user (§8). Rejected: needing the user for both (breaks schedules and worker
  threads that name an account), and needing it for neither.
- **Downgrade guard** (decided after the second review). Stage 0 adds a guard, and it ships
  before accounts do.
  - From stage 0 on, hosts refuse to open a data folder whose store is marked "requires
    accounts".
  - The marker is made durable **before** a second account is enabled or any binding other
    than `main` is published (§7).
  - Going back below stage 0 is unsupported.
  - Rejected: documenting downgrade as unsupported with only a pre-upgrade backup (it protects
    data but doesn't stop the wrong-account resume), and doing both.

## 1. What an account is, and who owns the list

An account is **one CLI config folder**: `CLAUDE_CONFIG_DIR` for Claude Code, `CODEX_HOME` for
Codex. Each CLI already keeps everything per folder: the login, settings, skills and sessions.

```
Account { id: "work", name: "Work", initials: "W", dir: "/Users/me/.claude-work", env_auth: false }
```

- **`id`.** A slug made from the first name (§2's grammar). It never changes and is **never
  reused**: the provider keeps the ids of removed accounts, so a new "Work" after removing the
  old one becomes `work-2`. A thread or schedule that names a removed id never lands on a
  different login.
- **`name` and `initials`.** Display only. Names must be unique within a provider.
- **`dir`.** Fixed once the account is created; a different folder means a new account. A
  folder can belong to one account only. Add checks this against the canonical path, with
  symlinks resolved, including the folder the migrated account actually uses (below). The
  check runs off the main thread.
- **`env_auth`.** Whether the account's processes keep auth variables from the app's
  environment (below).
- **Each provider plugin owns its list**, in its own kv storage (`accounts`, plus the removed
  ids). One account is the **default**, and a model id without an account means it.

**Migration.** The first time the new `hal.claude` loads, it turns today's setting into the
first account:

- The source is kv `config-dir`, or the older `settings.json` `claude_config_dir`.
- The account is `main`, named "Main", with `env_auth: true`, and it becomes the default.
- An empty setting means "follow the environment", exactly as today. `dir` is then whatever the
  process environment resolves to: `$CLAUDE_CONFIG_DIR` or `~/.claude`.
- Codex's first account, `main`, is likewise the inherited `$CODEX_HOME` if set, else
  `~/.codex`.
- The plugin keeps kv `config-dir` equal to `main`'s folder, so rolling back to an older build
  still runs in it.

**Environment auth.** Variables in the agent environment override a folder's own login. For
Claude these are `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_API_KEY`, `ANTHROPIC_BASE_URL` and
`CLAUDE_CODE_OAUTH_TOKEN`. For Codex they are `OPENAI_API_KEY`, `CODEX_API_KEY` and
`OPENAI_BASE_URL`.

A scratch check shows the effect: an empty `CLAUDE_CONFIG_DIR` reports `"loggedIn": true` while
such a variable is inherited, and `false` once it's removed. Each provider has **one launch
function** that applies the account's policy last, after every argument and environment
overlay (the thread's environment, project settings and the provider's own additions):

- It sets `CLAUDE_CONFIG_DIR` or `CODEX_HOME`, the same way for every process.
- For `env_auth: false`, it removes the auth variables.

Every process goes through that one function: sessions, titles and other helpers, model
probes, usage reads, limit resets, status, login and logout.

**Argv.** Secret values never go into argv. The thread's environment goes through the spawn's
own environment (Codex's `env K=V …` launch moves there, #442), and `env -u NAME` carries names
only. The folder assignment (`CLAUDE_CONFIG_DIR=<abs>`, `CODEX_HOME=<abs>`) isn't secret and is
the one value allowed in argv. The login terminal needs it there, because `hal.terminal` takes a
command vector. The terminal checks it (§4).

**Main's folder can change.** `main` follows the inherited environment, so its folder can
differ at the next launch. The uniqueness check runs again then. If `main` now resolves to
another account's folder, `main` holds its starts, with a notice in Settings, until that's
resolved.

## 2. Identity in threads and model ids

**Accounts live inside the provider, not as provider instances.** Instances would duplicate
`PROVIDERS` entries, settings sections, enable switches, detection and model probes for one
CLI, and a switch between them would take the recap path. Accounts change only the folder and
the auth policy. Ticked models, effort levels, prices and the fast model stay per provider.

**Model id grammar** (one parser, `ModelRef`, in the host, with the same helper in the SDK as
`hal_sdk::models::split`):

```
id       = provider [ "@" account ] ":" model  |  legacy-bare-model
account  = [a-z0-9] [a-z0-9-]{0,31}
```

1. Split at the first `:`. If the head is one of the existing raw Bedrock forms (`arn`,
   `anthropic.*`, `*.anthropic.*`, as `provider_of` checks today), the whole string is a
   legacy bare Claude id. A string with no `:` is a legacy bare id too, so bare Vertex values
   like `claude-x@20250101` stay bare.
2. Otherwise, check the head in order:
   1. **An exact provider id wins.** If the whole head is a registered or previously saved
      provider id, it is that provider with no account. Today's ids can contain `@`, so a
      provider called `example@work` stays one provider.
   2. **Otherwise split at the last `@`.** It is an account only if the part before it is a
      registered or saved provider id and the token matches `account`.
   3. **Anything else is refused** as an invalid account ("`Work!` isn't an account of
      Claude Code"), never guessed.
   4. **Collisions.** Adding an account whose qualified head (`<provider>@<id>`) equals a
      provider id is refused, and the user picks another id. This checks the same set the
      parser uses: registered ids and ids saved for providers that aren't loaded.
3. Everything after the first `:` is the model value, untouched. `:` and `@` inside it stay
   (Vertex revisions, Bedrock suffixes).
4. Provider ids saved for plugins that aren't loaded keep parsing as today.
5. New agent-provider plugins can't have `@` or `:` in their id (`manager::check_id`). No
   built-in has either.

**Output.** Ids the app prints or hands to plugins (`hal models`, `thread-summary.model`, the
remote protocol, `hal thread show`) carry `@account` whenever the provider has more than one
account. They also carry it when a thread's binding isn't the current default, which includes
a removed account. Otherwise they stay unqualified, which is unambiguous because an unqualified
id means the default.

- So a thread bound to a removed Work, with only Main left, prints `hal.claude@work:opus`. The
  menu doesn't tick Main for it, and the header reads "Work (removed)".
- Saved strings stay as the user or the composer wrote them.
- Going from one account to two doesn't change any **bound** thread (below). Only unqualified
  saved defaults and schedules follow the default account, as documented.

**Binding.** `ThreadSnapshot` gains these fields, persisted for every thread, even while only
one account exists:

- `account: Option<String>`: the account the thread is bound to.
- `session_dir: Option<PathBuf>`: where the session's newest copy is. It replaces
  `claude_config_dir`, read through a serde alias.
- `account_move: Option<AccountMove>`: an unfinished move (§3).

`PastSession` (the record of a session before a handover) gains `account` and `session_dir`, so
a fork from before a handover resumes on the account and folder that ran that part
(`app_state::cut_at`).

**When a thread binds.**

- **At creation** if the thread is created with a qualified model.
- **Otherwise at its first send**, to the default account, read from the provider's live
  handshake (§7), never from the display channel.
  - The default is resolved, and resolved again if the revision moves, **only up to the
    moment of binding**.
  - Binding (the id plus the handshake's revision) happens in one step, before the input is
    accepted.
  - After that the bound id is fixed. If the revision moves before the provider starts, the
    host checks that **the same id** still exists at the new revision. If it has been removed,
    the thread holds and asks which account to use (§4). A later Make default never moves it.
- A thread counts as **bound for good** once it has any accepted user item, a past session, a
  session id, held input or an unfinished move. That is wider than `has_started()`: after a
  handover, or in a fork carrying a pending recap, `session_id` is cleared, yet the thread
  still holds conversation content.
- Changing a bound thread's account is always a move (§3), never a silent rebind.

**Old Claude and Codex rows bind to `main`.** Rows of other providers get no account. The
rule is fixed at migration, when `main` is the only account, so it doesn't depend on when a row
is first opened (archived rows included):

- Every pre-upgrade row with conversation history binds to `main`.
- A Claude row keeps its recorded folder as `session_dir`. If that differs from `main`'s
  folder, its next send copies from it, as today's folder change does.
- Rows without history are unbound drafts.

Nothing binds to "whatever is default now", so making another account the default later can't
move a dormant thread. Drafts and schedules that never bound keep following the default.

**Naming one:**

| Surface | How |
|---|---|
| `hal models` | One block per account: `hal.claude@work: claude-opus-4-7, …` |
| `hal thread new --model` | `hal.claude@work:opus`. `model_check` resolves the account and refuses an unknown or removed one, listing the provider's accounts. |
| Schedules, `thread-options.model`, the new-thread default | The same string. A schedule that names a removed account fails with that message; it doesn't fall back. |

## 3. Switching

**Menu.** When a provider has more than one account, the composer's model menu groups its ticked
models by account ("Claude · Work", "Claude · Personal"), with qualified ids.

**Every change of (provider, account) on a bound thread asks first.** That covers moving to
another account and handing over to another provider, which is today's handover question.

- "Move to Claude · Personal? The conversation carries on there with its full history. Running
  background tasks stop."
- A provider change keeps today's handover question, and goes on as today (a recap).
- `crosses_providers` becomes "crosses (provider, account)".
- Who may confirm, and how the host knows it was confirmed, is in §8. This closes #440's
  unconfirmed path for both kinds of change.

**The move** is a persisted state machine, `ThreadSnapshot.account_move`:

```
AccountMove { op: 12, from: "work", from_dir, to: "personal", revision: 4,
              kind: Resume | Fresh, stage: Retiring | Copying | Resuming | Recap }
```

**Two fences.**

- **`op` fences the move.** It is a per-thread counter that is persisted and never resets.
  - Copy tasks, publication and the start of a target process carry it.
  - A step whose `op` isn't current does nothing.
  - Before publishing files and before starting the target process, the host checks again
    that the `op` is current and that the target account still exists at `revision`.
  - A pick during a move starts a new `op`. Picking the source account again cancels the
    move: nothing is copied, and the thread stays on the source.
- **A process id fences each process,** separately from `op`. The thread has at most one
  **current** process, and any number of **retiring** ones.
  - A retiring process's events still count for **its own** turn: transcript items, `Result`,
    cost, and `Exited` for the exit barrier in Retiring (`src/thread.rs:4649,4762` keep this
    bookkeeping).
  - A retiring process can never commit a move, set or clear the thread's session id, or
    release the outbox. Only the current process started under the current `op` can.
  - So confirming mid-turn lets the source's turn finish normally, and an earlier target that
    is still retiring after a cancel can't interfere.

**`kind`** comes from the binding, not from a guess:

- **Fresh:** this binding never had a session. Examples are a held first message, and a fork
  with an accepted recap but no session id. The move binds the new account, keeps the input
  and any pending recap, and starts one new session. Nothing is copied. A thread whose account
  was removed before its first delivery takes this path.
- **Resume:** a session id is recorded. A missing source, or any copy error, **holds** the move
  for recovery. It never becomes Fresh.

**Stages:**

1. **Retiring.** A running turn finishes on the old account. Then the move **waits until every
   process of the thread has exited**, including a process an obsolete earlier `op` started. So
   no writer still appends to a folder about to be read or overwritten. Background tasks and
   crons end with it, which the confirm says.
2. **Copying** (Resume only). The host copies from the recorded `from_dir` only, never scanning
   other folders, in a background task. Then it checks that the destination's files match the
   source in size.
3. **Resuming.** The process starts on the target, and the move commits (`account` and
   `session_dir` updated) when the target reports **the same session id**. That proves the
   session's identity. It doesn't prove a message was delivered; delivery follows the rules
   below.
   - **Codex:** `thread/resume` replies with the thread before any input. The move commits on
     that reply, and only then is the first message sent with `turn/start`. Nothing is written
     before the session is confirmed.
   - **Claude** reports the id only on `system/init`, after the first input, not on the
     `initialize` reply (`plugins/claude/src/protocol.rs:249`). So an **idle** move waits in
     Resuming, with the copy done, until the user sends something. That message is written
     with the resume and is uncertain until `system/init` arrives.
   - No content-free probe is used, because none is verified. If stage 1 finds a control
     request that makes Claude report the session without input, it can replace the wait.
     Until then, the wait is the rule.
4. **Recap** (Codex only). This is the decided fallback: its own transition, not `hand_over`.
   `hand_over` would refuse here, because `can_hand_over` counts the held message as busy
   (`src/thread.rs:1705`).
   - It runs only on Codex's account-scope refusal, recorded exactly in stage 4.
   - It refuses if other work is active.
   - It pushes a `PastSession` with the old account and folder, sets `handover_pending`
     durably, and keeps the held message.
   - It then starts a fresh session on the target and sends the message with the recap, under
     the delivery rules below.
   - Any other error holds with Retry.

**Delivery states.** Each held message is persisted as one of three states:

| State | Meaning | What happens |
|---|---|---|
| **Queued** | Not written. | It may be sent. |
| **Written** | Written to a process, not yet confirmed. | **Never retried automatically.** |
| **Confirmed** | The provider acknowledged it. | Done. |

- Later messages stay held behind a Written one.
- A Written message becomes Confirmed when the provider acknowledges it, or when reconciling
  against the provider's history finds it. That works through a stable delivery id where the
  provider records one; stage 1 checks whether Claude's transcript and Codex's rollout carry
  it.
- It goes back to Queued only on a **proven unread** rejection: the provider refused it before
  reading input, for example `thread/resume` failing before any `turn/start`.
- Otherwise (the process died, another session id came back, a restart, or a disconnect after
  the write) it holds as "This message may have been delivered", with **Send again** and
  **Discard**. The user decides.
- These rules apply to moves, Fresh starts and Recap alike. #441's fix uses the same states.

**While a move is unfinished, the outbox stays held.**

- On failure: a notice naming the cause, with **Retry** and **Back to Work**.
- After a restart: the move carries on from its stage. Copying is idempotent.
- An adopted process keeps the account it was started on until it is retired.
- This replaces today's send-after-failure (#441). The fallback folder scan stays only for old
  rows with no recorded folder.

**The copy** belongs to the host, and only for the two built-ins (`hal.claude`, `hal.codex`).
The roots and file kinds are registered in the host, never taken from a provider's publication.
A third-party provider never gets host file work.

- **Claude:** the exact transcript `projects/<project>/<id>.jsonl`, plus bounded walks that don't
  follow links of exactly two subtrees, `projects/<project>/<id>/` and `file-history/<id>/`.
  That is today's set.
- **Codex:** exact rollout files for a set of session ids, which are the thread itself plus
  every sub-agent reachable from it, grandchildren and finished ones included.
  - The plugin answers a private `agent.session-ids [session]` with the ids. It reads them from
    its durable child manifest (plugin kv, written as children appear) and from the rollouts'
    spawn records (read in a worker).
  - The host validates each id and finds `rollout-<ts>-<id>.jsonl` under `sessions/` or
    `archived_sessions/` itself.
  - **If the child set can't be shown complete, the move holds** with an explanation and Retry,
    rather than moving without the children.
- **One destination layout:** always `sessions/YYYY/MM/DD/<same file name>`, with the date from
  the file name. That is the layout the experiment verified. An archived source arrives
  unarchived, and stage 4 tests that it resumes.
- **The host checks every path.** It is relative and under its root, has no `..`, and is a
  regular file. Walks start at each exact root and never follow links.
- **Publication.** Files go into a per-`op` temp folder, then are renamed into place while
  holding the (session, destination) lock. The transcript or rollout goes last, and stale
  extras from an older copy are removed.
- **One copy at a time** per (session, destination). Copy bytes never pass through the main
  thread or Wasm.

**Verified by experiment** (codex-cli 0.172.0, scratch `CODEX_HOME`s, no login):

- Codex was pointed at a local fake Responses server, so the turns were real and no account
  was used.
- A rollout file copied alone into another home, at the same relative path, resumed by thread
  id with its full history. Codex rebuilt its paginated history database from the rollout.
- A newer rollout copied back over a stale one resumed with all turns, and the stale projection
  didn't win.
- `thread/resume` takes only `threadId`, so the copy has to land under the target home's
  `sessions/`.

**Not verified:** Codex across homes signed in to **different ChatGPT accounts**. Rollouts are
marked `account_scoped`, and the state database records `creator_account_id`. Stage 4 settles
it with disposable identities and records the exact error that triggers Recap.

**Forks** run on the source thread's current account and copy.

- A Claude checkpoint fork uses `--fork-session --resume-session-at`, as today.
- Codex reports no checkpoints, so `resume_at` is never set for it, and its forks behave as they
  do today.
- A fork from before a handover uses the past session's account and folder (§2).
- A fork made during a move waits for the move. If the move is cancelled or fails, the fork
  runs on the source account and folder, which are still the binding.

**Imports.** Codex import offers are listed per account home. An offer carries its account, and
loading it reads that home.

- When the same thread id is in two homes, there is one offer: the newest `updatedAt`. A tie
  goes to the smallest account id, so the choice is deterministic. The thread it makes binds to
  that account.
- The existing "already a thread" check matches by session id across accounts.

**Shared setup.** Each folder has its own settings, hooks, skills, agents, commands,
`CLAUDE.md`/`AGENTS.md` and MCP servers.

- The user's setup stays per folder (decided). The app doesn't link, copy or sync anything
  between accounts.
- Settings says so under the Accounts list: "Each account has its own settings, skills, hooks
  and MCP servers, kept in its folder." The Add sheet repeats it for a new folder.
- The app's own additions are injected per session whichever account runs: the `hal` tool, the
  system prompt and the auto-compact window.
- **Imported skills.** The cross-CLI skill scan (`src/skills.rs`) reads project folders and the
  home-level skills folders. With accounts:
  - Project skills and `~/.agents/skills` are shared and imported on every account.
  - A home CLI folder's skills belong to that folder's account. They are imported only into
    threads bound to that CLI's `main` account, or the account whose folder it is, and never
    into another account's threads.
  - The thread's own CLI reads its own account folder natively.
  - The prepared-skills key becomes (folder, provider, account).
- **Project completions** (`src/project.rs`: the slash commands and skills the composer offers)
  are keyed by (cwd, provider, account), and `provider.probe-project` gets the account as a
  private JSON argument.
  - Requests, published results, lookups and invalidation all go by that key, so a Work thread
    and a Personal thread open in the same project each see their own account's list.

## 4. Signing in, out, and removing

Settings → Claude Code (and Codex) gets an **Accounts** list:

- Each row shows the initials badge, the name, the folder (`~/…`) and the state: "Signed in as
  ada@example.com · Max", "Not signed in", or "Uses the app's environment".
- Each row has Rename, Make default, Sign in or Sign out, and Remove.
- The old "Claude config folder" section goes.

**Add account:**

1. The user gives a name, and a folder for it: a new one (`~/.claude-<id>` or `~/.codex-<id>`,
   created empty) or an existing one.
   - Existing folders are found by scanning the home folder only when the Add sheet opens, in
     a worker.
   - The scan isn't done on render, as `claude-config`'s `found()` does today.
2. A terminal pane opens through `hal.terminal`'s `run`, titled "Claude login · Work":
   - `/usr/bin/env -u ANTHROPIC_AUTH_TOKEN … CLAUDE_CONFIG_DIR=<abs> claude auth login`
   - `/usr/bin/env -u OPENAI_API_KEY … CODEX_HOME=<abs> codex login [--device-auth]`
   - The command comes from the same launch function as sessions (§1), so the login lands
     where sessions look. Claude's `PROFILE` unsets the variable for `~/.claude`, and logins are
     stored by folder.
3. `hal.terminal` allow-lists these exact shapes for the provider plugin itself, as it does for
   today's Codex login and Claude limit reset.
   - The folder assignment is one argument. Its name, `CLAUDE_CONFIG_DIR=` or `CODEX_HOME=`, is
     matched once as a prefix. The rest is the folder: absolute, no control characters, no `..`
     component. `=` is allowed, since it is part of the path.
   - The provider only ever passes a folder from its own registry. So any folder that passed
     Add also passes here, and Add, login and reset are tested against the same path.
   - The `-u` names come from a fixed list.
   - No other assignment is accepted.
   - This only constrains argv. Who may ask is checked below.

**Who may change accounts.** Add, Remove, Rename, Make default, Sign in and Sign out act only on
a **user event in the provider's own Settings panel**:

- a `UiEvent` from a click or a key,
- with `refuse_hal_input` passing (not `hal click` or `hal keys`),
- and with `drive::for_plugin()` empty (not a built-in acting for another plugin).

Replies from workers and processes (a status check, a login terminal exiting) only refresh what
the list shows. They don't carry who started the operation, so they never add, remove or
re-point an account.

**How it knows the login worked.** The plugin asks the CLI and never looks at credentials:

- Claude: `claude auth status --json`, using `loggedIn`, `authMethod` and the email when
  present.
- Codex: `account/read`, using the email and plan.

Checks run when the login terminal with that id exits (`run` returns the id, and the exit is
read from the terminal's catalog entry), when the Accounts list opens, and on "Check again".

- One check at a time per account, with a 20-second timeout. A newer check's generation
  replaces an older one's, so a stuck account doesn't hold up the others.
- Results are cached in the plugin, and the list redraws only when a result changes.
- Only the fields shown are kept, and the output is never logged. Nothing polls.

**Sign out** runs `claude auth logout` or `codex logout` through the launch function, without a
terminal, then checks again.

- It drops the account's cached reading and bumps its **login generation**.
- Unresolved reset attempts are **kept**, keyed by login identity (§5).

**Remove:**

- Optionally signs out first, then forgets the account and keeps its id as removed (§1).
- Withdraws its allowance source.
- Leaves the folder on disk, with a "Show in Finder" link. The app never deletes a CLI folder.
- The default account can't be removed until another is made default.
- Threads bound to it stay bound to the removed id. Their next message holds and asks which
  account to continue on, then moves (§3) from their recorded `session_dir`, which still
  exists (decided). A thread that never had a session takes the Fresh path.

**Legacy setter.** WIT `set-claude-config-dir` stays for linking. It now refuses once accounts
exist ("Use Settings → Claude Code → Accounts"), for built-ins and others alike, so neither the
Settings-only rule nor the fixed-folder rule can be bypassed. `claude-config` still answers for
old plugin copies, with `main`'s folder and no home scan.

## 5. Limits per account

Both plugins already ask the CLI rather than reading tokens. They now do it per account,
through the launch function.

| | Claude Code | Codex |
|---|---|---|
| Reading | Short-lived `claude -p` stream-json `get_usage`, falling back to `/usage` | Short-lived `codex app-server` `account/rateLimits/read`, plus a running session's `account/rateLimits/updated` |
| Where the login lives | macOS: Keychain, believed per folder (to be confirmed, §9). Elsewhere: `<dir>/.credentials.json` (seen in the CLI's code) | `<dir>/auth.json` or the OS keyring, per `cli_auth_credentials_store` (seen in the CLI's strings) |
| What the app reads | Nothing. The CLI reports. | Nothing. The CLI reports. |

**One source per account** on `hal.allowance/v1`: id `claude:<account>` or `codex:<account>`,
`account` = the name, `origin: direct`. The channel, the Usage card and `hal quota` already draw
several sources per provider. `hal quota` prints "Claude: 2 of 3 accounts usable".

**Isolation:**

- **Session updates.** Each session records its account and that account's **login
  generation** when it starts.
  - Its `account/rateLimits/updated` merges only into that account's reading, never into a
    shared snapshot as today.
  - It merges only while the generation still matches, so a session started before a re-login
    can't publish the old login's limits.
- **Readings.** Each reading is tagged with its account id, the login identity it reported
  (Claude's email or org, Codex's `accountId`) and the read's generation.
  - A reply whose generation is stale, or for an account that was removed or signed out
    meanwhile, is dropped.
  - A changed identity starts a fresh record.
- **Resets.** Reset offers and attempt records are keyed by account id plus login identity, and
  keep their durable attempt ids (the SDK's `emit` protection, `allowance/emit.rs:253`).
  - **Unresolved attempts are never dropped**: not by restarts, not by sign-out, not by
    re-login. Migration moves today's single record to `main`.
  - An attempt is quarantined from every other identity, so a different login can't resolve it
    or spend against it.
  - When the same identity signs in again, its unresolved attempt is reconciled by a fresh read
    before that identity may spend again.
  - While an outcome is unknown, a second offer for that identity is refused, as the SDK does
    today.
- **Order.** Readings run one account after another, on the existing refresh triggers. Each has
  a timeout and a queue of at most one pending read per account.
- **Environment accounts.** The migrated account behind an API key or custom endpoint reports
  NotApplicable, as today. `hal quota` lists it with the not-applicable sources, not among the
  usable direct logins.
- Claude's reset (`/limit-reset` in a terminal) opens through the launch function, on that
  account.

If a CLI stops offering a reading command, that account shows "unavailable". The app never falls
back to reading credentials.

## 6. Other surfaces

The account appears only when its provider has more than one.

- **Composer footer and thread header:** "Opus 4.7 · Work", with the initials badge next to the
  provider icon. Names come from the account channel (§7).
- **⌘K:** "Claude accounts" and "Codex accounts" open the Settings list. Their keywords are
  account, login, sign in, profile, CLAUDE_CONFIG_DIR and CODEX_HOME. Switching goes through
  the model menu.
- **`hal thread show`:** a line `Claude Code · Work`, plus "moving to Personal" while a move is
  unfinished.
- **Helpers on thread content follow the thread's account.**
  - Automatic titles, and any utility request whose input is the thread's text, carry the
    thread's account (`utility::Model` gains `account`).
  - If the global utility-model setting names the same provider without an account, the
    thread's account is used.
  - If it names an account explicitly, or another provider, the user chose that, and it is
    used as named.
- **Phones and a paired computer** (the remote protocol):
  - Clients announce `Feature::Transitions` (from stage 0) and `Feature::Accounts` (from
    stage 1) in `Hello.features`.
  - With the feature, `Model` and `ThreadSummary` carry `account` (the id) and `account_name`,
    and ids are qualified.
  - **A confirmed change is its own request.** `SetModel { …, transition: Some({ from:
    (provider, account), to: (provider, account) }) }` is sent only after the client's own
    confirm, for a move or a handover.
  - The owner checks both ends. `from` must still be the thread's binding, which rejects stale
    menus, and `to` must equal what the requested model resolves to.
  - **Clients without the feature** (today's phones and paired computers) get a label that is
    the same on both sides: `Model.provider` and `ThreadSummary.provider` both read "Claude ·
    Work". It stays unique when names collide ("Claude · Work (work-2)"). So a same-account
    change doesn't ask, and an account change shows their existing question.
  - **What the owner refuses, from stage 0 (#440):** a cross-provider `handover: true` without
    `transition`, unless the device is a **positively identified phone**
    (`Device.computer == Some(false)`).
    - A known computer is refused.
    - So is a legacy pairing of unknown kind (`None`), which `is_computer()` would treat as a
      phone (`src/remote/devices.rs:42`).
    - The message: "Confirm this on <computer>, or update and pair again". Today's computers
      set the flag for every model change.
  - **From stage 1, also refused:** any cross-account `SetModel` without `transition`,
    `handover: true` included ("Update Halicarnassus on this device to move threads between
    accounts").
  - **A known phone's `handover: true`** still hands over across providers, because its app asks
    first. That holds only when the destination account is unambiguous:
    - a qualified model id naming a live account; or
    - an unqualified id for a target provider that has **never used several accounts**
      (`accounts_used` unset).
    - Any other unqualified id is refused, with "Confirm this on <computer>". The phone's menu may
      be older than the account list. For example, it may still show Main after Work replaced
      it as the only account.
  - Clients of either kind can start new threads on any account.
- **A paired computer's own UI** works as on this device. Its composer confirms, its host checks
  the confirmation as in §8, and it sends `transition`. A plugin's ordinary `SetModel` effect is
  routed without one, so a cross-(provider, account) change from it is refused.

## 7. Contract changes

**No WIT change.** The reviewer's simpler contract is adopted. Shared UI reads accounts from a
versioned, display-only channel. The host and providers exchange ids and folders through the
private JSON they already use. Model ids carry accounts at the edges, and `provider-info` keeps
its shape, so compiled readers of `providers()` are unaffected.

| Change | Where | Why |
|---|---|---|
| Held messages persist `Queued`, `Written` or `Confirmed`, with a delivery id | Persisted (`conversations.sqlite`) | Uncertain writes are never retried automatically (§3). |
| `hal.accounts/v1`, published by each provider: `{provider, accounts: [{id, name, initials, default, state}]}`, with no folders | SDK channel (`sdk::channels`) | Names and badges for the composer, header, Settings mounts and Usage. Display only, never authority. |
| `agent-provide` JSON gains `accounts: {api: 1, revision, default, list: [{id, dir, env_auth}]}` | SDK (private JSON) | The live handshake: folders, the authoritative default and the registry revision (§2). |
| Private `provider.accounts-ack [challenge, revision]`, host → provider; a per-load challenge in `agent-provide` | SDK (private method, reserved and authenticated) | The provider offers account management, and account-aware starts, only after an authenticated ack in this loaded instance. |
| `StartRequest`, utility requests and `provider.probe-project` gain `account` (an id) and `revision` | SDK (private JSON) | The provider resolves the folder and policy from its own list, and refuses an unknown or removed id. Folders and switches are never taken from the request. |
| Private `agent.session-ids [session]` | SDK (private method, reserved) | Codex's reachable sub-agent ids; the host finds and copies the files (§3). |
| `hal_sdk::models::split` | SDK | The one parser (§2). |
| `ThreadSnapshot.account`, `session_dir` (alias of `claude_config_dir`), `account_move` (with `op`, `kind`, `revision`) and the `op` counter; `PastSession.account` and `session_dir` | Persisted (`conversations.sqlite`) | Binding, moves, fencing and forks. |
| A store-level "requires accounts" marker, durable before the first ack of a revision with a second account or a non-`main` binding | Persisted (`conversations.sqlite` meta) | The downgrade guard (decided). Hosts from stage 0 on refuse a marked store. |
| Provider kv `accounts_used` (never cleared) | Persisted (plugin) | Gates a newer provider under an older host. |
| Provider kv `accounts`, removed ids, revision, login generations; Codex child manifest; `config-dir` kept equal to `main` | Persisted (plugin) | The list's owner, fencing, child discovery, rollback. |
| Allowance ids `claude:<account>` and `codex:<account>`, with readings and attempts keyed by account and identity | Channel values (same schema) and plugin kv | One source per account (§5). |
| `Feature::Transitions` and `SetModel.transition {from, to}` (stage 0); `Feature::Accounts`, with `account` and `account_name` on `Model` and `ThreadSummary` (stage 1) | Remote protocol (additive) | Confirmed handovers and moves from phones and paired computers (§6). |
| `hal.terminal` allow-list: login and status shapes with one validated folder assignment | Plugin | Sign-in from Settings (§4). |
| Project completions keyed by (cwd, provider, account) | Host (in memory) | §3. |
| `set-claude-config-dir` refuses once accounts exist; `claude-config` stops scanning home | Behaviour only, same WIT | §4. |

**Live provider required.** An account-bound start, copy or bind goes ahead only on a
handshake from the **currently loaded instance** of the provider: its `accounts` publication,
acked by the host.

**The ack is authenticated at the provider.** An older host doesn't reserve
`provider.accounts-ack`, so the method name alone proves nothing.

- On each load, the provider makes a fresh random **challenge**. It puts the challenge only in
  its private `agent-provide` JSON. That JSON isn't in `providers()`, in
  `provider-models.json` or on any channel.
- The host acks with `[challenge, revision]`.
- The provider accepts the ack only when the challenge matches its current load and the caller
  is the host itself (no plugin, no thread).
- Without an authenticated ack, the provider refuses account-aware starts.

**The guard marker comes first.** The host writes the "requires accounts" marker (decided,
stage 0) durably before it acks the first revision that has a second account, or that
publishes a binding other than `main`. The provider enables that account only once that
revision is acked.

- Unloading, reloading or replacing the plugin clears the handshake, including when an older
  build replaces a newer one. A held send waits for the next handshake.
- Every operation that depends on the registry carries its `revision` and is checked against
  the live one (§2, §3).
- `provider-models.json` keeps only what menus need offline. It isn't consulted for folders or
  the default.
- **With an older compiled provider:**
  - A thread bound to `main` runs, since the old plugin's global `config-dir` is `main`'s folder.
    The launch-time folder-collision hold (§1) applies to these compatibility starts too.
  - A thread bound to any other account holds its outbox with "Update the Claude Code provider
    to use the Work account".
  - A bound thread never quietly falls back to the global folder or the default account.
- **A newer provider under an older host** never gets an authenticated ack.
  - It hides account management.
  - Once **accounts have ever been used**, it refuses to start sessions ("This Halicarnassus is
    older than your accounts setup"). That is a durable kv flag, set when a second account is
    first added and never cleared; tombstones count. So after Work is removed and only Main is
    left, threads still bound to Work are protected.
- **Downgrading the whole app** (an older host with its older built-in providers) is handled
  by the decided stage-0 guard. Going below stage 0 is unsupported.

## 8. Security

The threat model is other plugins and agents running in the app. They must not read or
exfiltrate an account's credentials, or move a thread to an account the user didn't pick.
Attacks that need write access to the user's own folders or the app's data dir are out of
scope. So is reading a CLI folder with a plugin granted `read-files`: that is already true of
`~/.claude`.

- **Provider lifecycle calls are the host's alone.** `call_method` refuses an exact list of
  private methods from every public caller: `hal call`, `call-plugin` and paired computers.
  - The list: `agent.start`, `agent.command`, `agent.stop`, `agent.session-ids`,
    `agent.utility`, `provider.probe-project`, `provider.config-changed` and
    `provider.accounts-ack`.
  - The host's own delivery (`agent::plugins::deliver`) is the only way in (#439).
  - **Public provider methods stay public** under their existing checks: `provider.detect`, and
    `provider.set-enabled`, which onboarding and the host's legacy enable bridge call
    (`plugins/onboarding/src/lib.rs:311,323`, `src/plugins/host_api.rs:468`). So do
    `allowance.*`.
  - Providers also ignore any folder, path or auth switch in a request. They resolve the
    `account` id against their own list.
- **Credentials never move.** Logins stay where the CLI keeps them. The app doesn't read, copy,
  log or persist `.credentials.json`, `auth.json`, `.claude.json` or Keychain items.
  - The copy takes only the provider-named session files, checked as in §3.
  - Status and usage come from the CLIs' own commands, and only the fields shown are kept.
- **Accounts change only from Settings,** on a user event, as §4 defines.
- **Changing a bound thread's (provider, account) needs the user**, whether it's a move or a
  handover. The host accepts such a change only from:
  - `hal.composer`, inside its handling of the user's confirm event. That means a built-in
    plugin, called while the host dispatches a user `UiEvent` to it, with `refuse_hal_input`
    passing and `drive::for_plugin()` empty.
    - The composer passes the exact model it asked about.
    - It drops an open question if the thread's binding changes meanwhile, so a stale question
      can't be confirmed.
    - No new WIT: the existing `set-model` carries it, and the host checks the circumstances of
      the call.
  - a paired client's `transition`, with both ends checked (§6);
  - the account prompt shown to a thread of a removed account (§4).

  `set-model` from any other plugin, an agent, `hal` input, or a built-in acting for a plugin
  is refused for such a change. Same-(provider, account) model changes stay open as today. New
  threads may name any account (decided).
- **Helpers don't leak across accounts.** Titles and other helpers that read thread content use
  the thread's account (§6).
- **Environment auth** is removed for accounts added in the app, by the one launch function, so
  a proxy or API key in the app's environment can't stand in for the account the user picked.
  No secret values reach argv. Only the validated folder assignment does (§1).

## 9. Stages

Each stage merges and is tested on its own. Tests use scratch folders under `/tmp`, fake
`claude` and `codex` scripts on `PATH` (as the provider tests do), and test instances with their
own data dir. Tests that need **real logins** use disposable test identities, never the user's
accounts, and are marked so below.

**0. Fix what is already broken**, and add the downgrade guard (decided). Stage 0 is released
before stage 1.

| Issue | What stage 0 does | Test |
|---|---|---|
| #439 | Reserve the exact private methods (§8) | `hal call hal.claude agent.start` is refused; **onboarding on a clean profile** still detects and enables each provider |
| #440 | Change a bound thread's provider only after a trusted confirm (§8). `Feature::Transitions` and `transition`. **The owner refuses** a cross-provider `handover: true` without `transition` unless the device is a known phone (§6). | Another plugin's `set-model` doesn't hand over. A paired computer sends a plugin's model change without a transition. An old desktop and an **unknown-kind legacy pairing** are refused. A known phone's handover still works. |
| #441 | Keep the outbox held after a failed copy, using the Queued / Written / Confirmed states (§3) | A copy error keeps the message queued. A disconnect after the write holds it as "may have been delivered", not retried. |
| #442 | Codex environment values move out of argv | `ps` shows no values |
| #443 | `claude-config` stops scanning the home folder | No `read_dir` on a Settings read |
| Downgrade guard (decided) | The store "requires accounts" check | A stage-0 host refuses a marked store with a clear message |

**1. Claude accounts and moves.**

- **Built:**
  - the account list, the migration and the handshake (`accounts`, ack, revision);
  - `StartRequest.account`, `ModelRef` and the binding rules;
  - `AccountMove` with `op` fencing and the host copy, and the one launch function;
  - the account channel, completions keyed by account, composer groups and confirm, footer and
    header;
  - `hal models`, `hal thread new` and `hal thread show`;
  - Settings with "Add existing folder", Rename and Make default;
  - the owner refusing unconfirmed cross-account `SetModel` from any remote client (§6).
- **Gate:** "Add existing folder" turns on for a credential backend only after stage 2's
  two-identity isolation test has passed on it. It may run early for this.
- **Tests on the grammar:**
  - Bedrock ARNs; bare Vertex `@` values; `:` and `@` inside the model;
  - empty, invalid and non-ASCII account tokens;
  - unknown providers, and ids saved for unloaded plugins;
  - `example@work` registered as its own provider alongside `example` with an account `work`
    (the collision is refused);
  - a removed binding with one surviving account.
- **Tests on binding:**
  - old rows, archived ones included, bind to `main` however late they're opened, before or
    after another account is added;
  - a later default change doesn't move them;
  - a removed id is never recycled and never falls back;
  - an unqualified first send binds atomically while Make default runs, and a Make default
    **after** binding doesn't move it;
  - a bound account removed between binding and start: the thread holds and asks;
  - Antigravity and Local rows get no account;
  - `main`'s folder changes at the next launch onto another account's folder.
- **Tests on moves:**
  - A → B → A;
  - a stale destination, a missing source, and a disk error;
  - a second pick during the copy, and returning to A while A → B is resuming: the obsolete
    process or copy finishes retiring, and its late completion is ignored;
  - a fork during a move, and after it is cancelled or fails;
  - a restart in place after the copy but before the acknowledgement;
  - an adopted process keeping its account;
  - **Fresh** moves: a held first message, a fork with a pending recap, and an account removed
    before first delivery;
  - confirming mid-turn: the source's `Result` and `Exited` still finish its turn and release
    Retiring, but can't commit the move or release the outbox;
  - cancelling while an earlier target is still retiring;
  - **delivery:**
    - Codex sends nothing before the `thread/resume` reply;
    - an idle Claude move waits for input;
    - a disconnect after the CLI consumed the message but before the acknowledgement, also
      during a Fresh or Recap send, ends in "may have been delivered", never in an automatic
      resend;
    - a proven-unread rejection goes back to Queued;
    - reconciling by delivery id, where the provider records one;
    - a fake CLI covers both event orders. Real CLI timing is checked once, with a disposable
      login.

  In every failure case the outbox stays held.
- **Tests on authority:** a crossing `set-model` is refused from another plugin, from `hal`
  input, from a built-in acting for a plugin, and from a stale composer question.
- **Tests on completions:** a Work and a Personal thread open in one project, each with its own
  list.
- **Compatibility:**
  - an old compiled Claude provider (a fixture built from today's `main`): `main` threads run,
    other accounts hold;
  - a newer provider on an old-host fixture: no account management. Once `accounts_used` is
    set it refuses to start, even with only `main` left. A **public**
    `provider.accounts-ack` (a wrong challenge, or a plugin or thread caller) is refused;
  - an older build replacing a newer one clears the handshake;
  - the collision hold on a compatibility start on `main`;
  - the guard marker is durable before the first second-account ack (crash between them).
- **Helpers and launch:** titles go to the thread's account. The launch function removes the
  auth variables, applies them last, and puts no secret values in argv.

**2. Sign-in from Settings.**

- **Built:** Add with a new folder, the login terminal, status checks, sign out, remove, and the
  removed-account prompt.
- **Tests:**
  - the `hal.terminal` allow-list, accepting and refusing: a bad folder, an extra assignment,
    an unknown `-u` name, and accepting a registered folder with `=` in its name for Add,
    login and reset;
  - provenance: a `hal click` or a call from another plugin can't add, remove or make default;
  - fake `claude auth status`, `login` and `logout` scripts, including a stuck one that times
    out without blocking the others;
  - folder uniqueness through a symlink and through `main`'s environment folder.
- **Real logins:** two disposable identities on each credential backend: macOS Keychain, the
  file store, and Codex's keyring and file modes.
  - Each folder reports its own identity.
  - Signing out of one leaves the other usable.
  - A backend is enabled only after this passes on it.

**3. Limits per account.**

- **Built:** a source per account; readings, resets and session updates keyed by account,
  identity and login generation.
- **Tests:**
  - a fake CLI answering `get_usage` per folder;
  - overlapping reads for two accounts;
  - a late reply after a remove or a sign-out, which is dropped;
  - a session started before a re-login, whose updates are dropped;
  - re-login as the **same** identity: its unresolved attempt is kept and reconciled before
    another spend;
  - re-login as a **different** identity: the attempt is quarantined;
  - a second offer while the first outcome is unknown, which is refused;
  - Usage fixtures and `hal quota` text with two accounts plus an environment account.

**4. Codex accounts.**

- **Built:** the launch function for every Codex process (sessions, probe, quota, queries, drawer,
  imports, login and reset spend), the child manifest and `agent.session-ids`, imports per home,
  and the Recap transition.
- **Tests:**
  - the experiment above as an ignored integration test: two scratch homes, a fake Responses
    server, start → copy → resume → copy back, with a child and a grandchild rollout;
  - child detail panes after a cold restart;
  - incomplete child discovery holding the move;
  - an archived source rollout resuming from the destination layout;
  - the same thread id in two homes (and equal `updatedAt`) making one deterministic offer;
  - Recap with a queued message, and a restart before and after its dispatch: the message is
    delivered exactly once.
- **Real logins:** two disposable ChatGPT identities. Move a thread between them, and record
  whether Codex accepts it and, if not, the exact error that triggers Recap.

**5. Phones and paired computers.**

- **Built:** `Feature::Accounts`, the protocol fields, `transition`, and the move wording on
  Android and iOS. The owner's refusals are already in from stage 1.
- **Tests:**
  - a remote-proto round trip;
  - an **old phone**: matching labels on both sides, no question for a same-account change,
    its question for a move, the owner refusing that move, and its cross-provider handover
    still working;
  - duplicate and renamed account names;
  - a stale menu (`from` mismatch), and a `to` that doesn't match the model;
  - a **paired computer**: a plugin's model change is never sent as a transition, and a
    composer-confirmed one is;
  - an old paired computer, and an unknown-kind legacy pairing: `handover: true` refused;
  - a known phone with an unqualified destination for a provider with several accounts:
    refused;
  - a known phone's menu showing Main, then Work replaces Main as the only account, then the
    phone confirms an unqualified handover: refused.

## 10. Open questions

None. Everything the user was asked is recorded under "Decided with the user" at the top: the
five first-draft questions and the downgrade guard.

## Already broken today

The design review found these. They are wrong without accounts too, and stage 0 fixes them.

- **#439:** `agent.start`, `agent.command` and `agent.stop` can be called publicly
  (`src/plugins/registry.rs:2368`, `plugins/claude/src/lib.rs:916`).
- **#440:** the handover confirm isn't enforced by the host (`src/plugins/host_api.rs:869`,
  `src/thread.rs:3667`), and a paired computer forwards every model change with `handover:
  true` (`src/computers/actions.rs:745`).
- **#441:** a failed session copy still sends the held message (`src/thread.rs:2708`), and
  `prepare_resume` falls back to stale copies (`src/claude/config_dir.rs:184`).
- **#442:** Codex puts the thread's environment values in argv (`plugins/codex/src/lib.rs:568`).
- **#443:** the `claude-config` host read scans the home folder on the main thread
  (`src/plugins/host_api.rs:1561`).
