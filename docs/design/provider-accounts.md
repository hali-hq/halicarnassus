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
- **The account is a separate field, not part of the model id** (decided after the design
  review).
  - Model ids stay exactly as today. An `account` field sits next to the model wherever one is
    saved or sent, and `--account` next to `--model`.
  - Saved items and old threads without an account stay on `main`.
  - Rejected: an account inside the model id (`<provider>@<account>:<model>`). It needed its
    own parser, `@` rules and provider-id collision checks.
- **The WIT gets `account` fields on its existing records** (decided after the account-field
  review, the user's standing preference).
  - Plugins built against the old WIT are rebuilt, the built-ins ship with the host, and
    `compat_probe` is rebuilt.
  - Rejected: an additive-only contract (about nine parallel functions, plus account-preserving
    rules for old setters), which existed only to keep old compiled plugins loading.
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

- **`id`.** A slug made from the first name: `[a-z0-9][a-z0-9-]{0,31}`. It never changes and is **never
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
  ids). One account is the **default**. Which account a model without one resolves to is
  §2's resolution rule: sometimes the default, sometimes `main`.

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

## 2. Identity in threads, and the account field

**Accounts live inside the provider, not as provider instances.** Instances would duplicate
`PROVIDERS` entries, settings sections, enable switches, detection and model probes for one
CLI, and a switch between them would take the recap path. Accounts change only the folder and
the auth policy. Ticked models, effort levels, prices and the fast model stay per provider.

**Model ids don't change** (decided). An account is **a separate field next to the model**,
wherever a model is saved or sent on its own. There's no model-id grammar, no parser and no `@`
rule. Only Claude and Codex have accounts. For other providers the account is always absent and
ignored.

**One resolution rule for (model, account).** A new thread's model comes from the first source
that names one, in the order `app_state` already uses: explicit (the request), then parent
(a sub-thread, `src/app_state.rs:1522`), project default, global new-thread default, focused
thread, and fallback (the provider's default model, `src/app_state.rs:3015`). The **account is
taken from the same source as the model**, never defaulted afterwards on its own:

| Winning source | Its account | If it has none |
|---|---|---|
| **Explicit** model and account | As given. It must be an account of that model's provider, else the request is refused. | The model provider's **current default**, because this is a live request. |
| **Explicit** account, no model | The model comes from the next source, and the account must belong to its provider, else refused. In the CLI, `--account` without `--model` is refused. | — |
| **Parent** thread | The parent's bound account, if the model's provider is the same. | The provider's current default. |
| **Project** or **global** default (saved) | The saved account. | **`main`**: a saved omission. |
| **Focused** thread | Its bound account. | `main`, for a row that was never bound. |
| **Fallback** | The provider's current default. | — |

- If a provider is off or unavailable and the resolution moves on to another provider, the
  account is resolved again for that provider. An account id is never carried across
  providers, even when the same slug exists on both.
- An account that was **named** but no longer exists holds the thread, or fails the request,
  with the account list. It never falls back.
- The resolved pair is bound atomically when the thread binds (below).

**Bound threads.** A model change on a bound thread keeps its account. Only a move changes it
(§3).

**The utility-model setting.** For a helper working on a thread's content:

- **An explicit utility pair wins**, account included. The user chose it.
- If the setting names the thread's provider **without an account**, the thread's account is
  used, so the content stays on its account.
- If it names another provider without an account, that provider's `main` is used.

**Schedules.**

- **A saved schedule is a saved source.** Before each run, a schedule saved before accounts
  existed is normalized, with nothing running on the current default.
  - A schedule with a model and no account gets `main` of that model's provider.
  - A schedule with no model of its own inherits **the model** from the winning source
    (project, then global), and gets `main` of that model's provider. It never takes the
    project's saved account. That is the legacy-omission rule.
  - Migration into `schedules-v2` writes this down: every legacy schedule gets an explicit
    `account: main`, resolved against whichever provider its model turns out to be.
    Schedules created later carry whatever account they were given.
- Projectless runs (`plugins/schedules/src/lib.rs:486,886`) follow the same rule.
- An older copy of the schedules plugin is handled in §7.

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

- **To the pair the resolution rule gives**: the account supplied by the winning source. It
  binds at creation if that pair is known then, otherwise at the first send.
  - Example: an empty request in a project whose saved default is Claude · Work binds to Work,
    even while Personal is the current default.
- **The live default is consulted only where the table says so**: an explicit model without an
  account, a parent without one, and the fallback. In those cases it's read from the
  provider's live handshake (§7), never from the display channel.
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

- Every pre-upgrade row with conversation history, held input, a past session or a pending
  recap binds to `main`. A restart never turns its retained input into a fresh launch on the
  default account.
- A Claude row keeps its recorded folder as `session_dir`. If that differs from `main`'s
  folder, its next send copies from it, as today's folder change does.
- Rows without history are unbound drafts.

**Naming an account.** An `account` is a provider's account id. It is checked against the live
registry, and an unknown or removed id is refused, listing that provider's accounts. It never
falls back to another account.

| Surface | How |
|---|---|
| `hal thread new`, schedules, and every command that takes `--model` | `--account <id>` next to `--model`. It's checked against the provider of the **resolved** model, a bare model name included. `--account` without `--model`, or for a provider without accounts, is refused by the CLI. That's unlike a legacy schedule without a model, which inherits its model and runs on that provider's `main`. |
| `hal models` | The model lines are unchanged. Each provider block that has accounts ends with one metadata line, set apart from the model lines (`# accounts: main (Main, default) · work (Work)`), so nothing reads it as a model. `--json` puts the list in an `accounts` field on the provider. Removed accounts aren't listed. |
| `hal thread show` | A line `Claude Code · Work` (§6). |
| The new-thread default, a project's default model, the utility-model setting | An account saved next to the model, through the `account` fields (§7). Absent: as in the resolution rule. Saving a project default reaches only untouched threads, under today's guard (`src/thread.rs:1124`), and the account follows it there: a thread that is bound, holds input or has history keeps its account and binding generation. |
| A schedule naming a removed account | It fails with the refusal above; it doesn't fall back. |

## 3. Switching

**Menu.** When a provider has more than one account, the composer's model menu groups its ticked
models by account ("Claude · Work", "Claude · Personal"). Each row is a (model, account) pair,
and the composer sets both together (§7).

**Every change of (provider, account) on a bound thread asks first.** That covers moving to
another account and handing over to another provider, which is today's handover question.

- "Move to Claude · Personal? The conversation carries on there with its full history. Running
  background tasks stop."
- A provider change keeps today's handover question, and goes on as today (a recap).
- The question is the host's own: the confirmation #440 put in `Thread::set_model`, extended
  as below. Who may confirm is in §8.

**One resolver and authorizer for both setters.** `set-model` and `set-model-account` both go
through it:

1. **Resolve the destination triple** (provider, model, account).
   - `set-model-account` names it.
   - Legacy `set-model` **keeps the account only for a same-provider change**.
   - For a bound thread, a cross-provider `set-model` needs an unambiguous target account:
     the target provider has never used several accounts (`accounts_used` unset), and so has
     one. Otherwise it's refused: "Pick the account in the model menu."
   - A reset to the default (`None`) resolves the same way and never moves an account by
     itself.
2. **Compare the whole triple with the binding before the no-op check.** Today's early return
   on an equal model would otherwise drop a request for the same model on another account.
3. **On a bound thread whose (provider, account) changes,** the host asks. Its stored
   question (today's `handover::Asked`) holds the thread id, the source binding generation
   and the exact target triple.
4. **It takes only the matching answer**, checked again on arrival: the same thread and
   generation, the exact triple, and the target account still live.
   - An answer about one account never satisfies a question about another.
   - The same slug on two providers is two different bindings.

- `binding_gen` is bumped on account changes, as it is on provider changes.
- The composer keeps (thread, model, account) for its open question, and the confirmed triple
  travels through effects and paired routing unchanged.
- A genuine composer event can raise the question. Only its matching answer authorizes the
  move.
- No plugin or agent gets move authority through the new function, through `None`, or through
  a model reset.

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

**Legacy setter.** WIT `set-claude-config-dir` stays for linking. It always refuses ("Use
Settings → Claude Code → Accounts"), for built-ins and others alike, even before a second
account, so neither the Settings-only rule nor the fixed-folder rule can be bypassed. Main's
folder moves through Settings' Change folder alone. The plugin reads `config-dir` only for
main's folder at the first load, and writes main's back over it after. `claude-config` still answers for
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
  - A thread bound to a removed account reads "Work (removed)", even when only one account is
    left, and the menu ticks no other account for it.
- **⌘K:** "Claude accounts" and "Codex accounts" open the Settings list. Their keywords are
  account, login, sign in, profile, CLAUDE_CONFIG_DIR and CODEX_HOME. Switching goes through
  the model menu.
- **`hal thread show`:** a line `Claude Code · Work`, plus "moving to Personal" while a move is
  unfinished.
- **Helpers on thread content follow the thread's account.**
  - Automatic titles, and any utility request whose input is the thread's text, carry the
    thread's account (`utility::Model` gains `account`).
  - The rule is §2's utility rule: an explicit utility pair wins, and only a setting without
    an account, for the same provider, inherits the thread's account.
- **Phones and a paired computer** (the remote protocol):
  - Clients announce `Feature::Transitions` (from stage 0) and `Feature::Accounts` (from
    stage 1) in `Hello.features`.
  - **With `Feature::Accounts` negotiated both ways** (the client asked, and the serving host's
    `Welcome.features` granted it on **this** connection):
    - `Model` entries come once per (model, account), with `account` and `account_name`.
    - `ThreadSummary` carries `account` and `account_name`.
    - `SetModel` and new-thread requests carry `account`.
    - Model ids are as today.
  - **A client sends account fields only after the serving host has granted `Accounts`.** It
    checks again on every reconnect, and before retrying a saved new-thread request.
    - If the new connection can't carry an explicit account choice (an older host), the
      request is held with "<computer> needs an update to use the Work account". It is never
      sent without the account.
    - The owner reads `account` only on connections where it granted `Accounts`. An account
      field on any other connection grants nothing.
  - **Rows are keyed by (model, account)** on the phones and on the paired computer's picker:
    row identity, the checked state, the remembered new-thread choice and retries.
    - Today these key on the model value: `src/remote/convert.rs:1003` dedupes by value, iOS
      `ComposerMeta.swift:50` compares value, and `NewThreadScreen.swift:98` remembers value.
    - Pricing and visibility stay keyed by model.
    - Clients without the feature still get one row per model.
  - **A confirmed change is its own request.** `SetModel { …, account, transition: Some({ from:
    (provider, account), to: (provider, account) }) }` is sent only after the client's own
    confirm, for a move or a handover.
    - The owner checks both ends. `from` must still be the thread's binding, which rejects
      stale menus. `to` must equal the requested model's provider and the requested
      `account`.
  - **Clients without `Feature::Accounts`** (today's phones and paired computers) see models once
    per provider, as today, with no account fields.
    - Their model change on a bound thread keeps its account (§2).
    - Their new threads get the pair from §2's resolution rule. A request with no model takes
      the winning saved pair, such as a project's Work. A request naming only a model takes
      that provider's current default.
    - They can't move a thread between accounts.
  - **A client with `Transitions` but not `Accounts`** confirmed a provider, not an account.
    The owner never fills in a destination default for it. Its handover to a provider that
    has ever used several accounts is refused, exactly like the phone rule below.
  - **What the owner refuses, from stage 0 (#440):** a cross-provider `handover: true` without
    `transition`, unless the device is a **positively identified phone**
    (`Device.computer == Some(false)`).
    - A known computer is refused.
    - So is a legacy pairing of unknown kind (`None`), which `is_computer()` would treat as a
      phone (`src/remote/devices.rs:42`).
    - The message: "Confirm this on <computer>, or update and pair again". Today's computers
      set the flag for every model change.
  - **From stage 1, also refused:** any `SetModel` that changes a bound thread's account
    without `transition` ("Update Halicarnassus on this device to move threads between
    accounts").
  - **A known phone's `handover: true`** still hands over across providers, because its app asks
    first.
    - **Without an account** (every phone without `Feature::Accounts`): accepted only if the
      target provider has **never used several accounts** (`accounts_used` unset). The thread
      then binds to that provider's one account.
    - Otherwise the phone must name a live account, or the owner refuses with "Confirm this on
      <computer>". The phone's menu may be older than the account list. For example, it may
      still show Main after Work replaced it as the only account.
- **A paired computer's own UI** works as on this device. Its composer confirms, its host checks
  the confirmation as in §8, and it sends `transition`. A plugin's ordinary `SetModel` effect is
  routed without one, so a cross-(provider, account) change from it is refused.
  - **Its picker** reads the owner's (model, account) rows through `remote-models`, whose
    `remote-model` gains `account` and `account-name` (§7), scoped to that remote thread and
    server. It also reads the thread's bound account and the draft's choice.
  - A remote model is **never joined** to this computer's own account channel. Two machines'
    "Work" are unrelated.

## 7. Contract changes

**WIT: an `account` field on the existing records** (decided). Compiled compatibility isn't
kept, but source compatibility is.

| Change | Carries |
|---|---|
| `thread-info.account: option<account-ref>`, with a new `record account-ref { provider, id, name, removed: bool }` | A thread's binding, mirrored remote threads included (their owner's account, by name). The sidebar already reads `thread-info`, so this adds no extra call per row. |
| `thread-options.account: option<string>` | The account for `start-thread-with` and `start-projectless-thread`, set in the same call, so it can't race the first prompt. |
| `thread-defaults.account: option<string>` | The new-thread default's account, read and saved with the model. |
| `project-settings.account: option<string>` | A project's default account, read and saved with its model. |
| `remote-model.account` and `remote-model.account-name: option<string>` | The owner's (model, account) rows for the paired computer's picker (§6). |
| New `set-model-account(thread, model: option<string>, account: option<string>)` | `set-model` has no record to extend (§3). |
| New `mini-agent-model-account(provider) -> option<string>` and `set-mini-agent-model-account(choice, account)`, with the existing ownership check | The utility-model setting returns a tuple and takes a string, so it has no record either. |

- **Plugins built against the old WIT must be rebuilt.** A changed record changes its component
  type, so they no longer link. The built-ins ship together with the host, and
  `compat_probe.wasm` (`src/plugins/runtime.rs:886`) is rebuilt against the new WIT.
- **Source compatibility:** every new field is optional.
  - Callers that use `..Default::default()` or a constructor keep compiling, and send `None`.
  - Exhaustive struct literals need `account: None` added by hand. Today's schedules plugin
    has one (`ThreadOptions` at `plugins/schedules/src/lib.rs:486`), and so will the
    old-behaviour test fixture built from it.
- A saved record with `account: None` means `main`, per §2's resolution rule. There are no
  special rules for old setters.
- The rest is as before: account names on a display-only channel, ids and folders in the
  providers' private JSON, and `provider-info` unchanged.

**Schedules storage moves to `schedules-v2`.** It's cheap, and it still protects against two
things:

- a user's copy of the schedules plugin rebuilt from old source (which compiles, and would save
  the list without accounts, erasing Work);
- a rollback to an older build before a second account exists, when the downgrade guard isn't
  set yet.

How it works:

- The new plugin moves schedules to the new kv key, with accounts normalized as in §2. In the
  same write it leaves the old key holding an empty list and a "moved" marker.
- An old copy finds nothing to run or overwrite, so it fails closed.
- **Launches from an old copy.** An old copy's own new schedules launch with a model and no
  account (`plugins/schedules/src/lib.rs:486`). Under §2's rule an explicit live model would
  take the current default, so the host fixes this at the boundary:
  - Once any provider has `accounts_used`, a `start-thread-with` or
    `start-projectless-thread` call from `hal.schedules` for a provider with accounts, with
    `account: None`, is a **saved launch**. It binds to that provider's `main`, never to the
    current default.
  - The new plugin always sends an explicit account, so this only ever catches old copies.
- **Runs waiting for their header** survive a plugin swap.
  - The new plugin keeps its pending runs in kv (`schedules-v2-pending`), under its own field
    names, not in the state an old copy would restore.
  - So an old copy sees no waiting id it could drop after failing to find it in the empty v1
    list (`plugins/schedules/src/lib.rs:130,599`).
  - Putting the new build back recovers the pending runs from kv and keeps waiting.
- Runs already started carry on.
- **Tests** (Personal is the default throughout):
  - Save a Work schedule, then replace the plugin with a build from today's source. Nothing
    runs, and putting the new build back finds the Work schedule intact.
  - That old build creates its own Claude schedule, project and projectless: it runs on
    `main`, not Personal.
  - A run waiting for its header when the plugin is swapped to the old build and back is
    still recovered.

| Change | Where | Why |
|---|---|---|
| Held messages persist `Queued`, `Written` or `Confirmed`, with a delivery id | Persisted (`conversations.sqlite`) | Uncertain writes are never retried automatically (§3). |
| `hal.accounts/v1`, published by each provider: `{provider, accounts: [{id, name, initials, default, state}]}`, with no folders | SDK channel (`sdk::channels`) | Names and badges for the composer, header, Settings mounts and Usage. Display only, never authority. |
| `agent-provide` JSON gains `accounts: {api: 1, revision, default, list: [{id, dir, env_auth}]}` | SDK (private JSON) | The live handshake: folders, the authoritative default and the registry revision (§2). |
| Private `provider.accounts-ack [challenge, revision]`, host → provider; a per-load challenge in `agent-provide` | SDK (private method, reserved and authenticated) | The provider offers account management, and account-aware starts, only after an authenticated ack in this loaded instance. |
| `StartRequest`, utility requests and `provider.probe-project` gain `account` (an id) and `revision` | SDK (private JSON) | The provider resolves the folder and policy from its own list, and refuses an unknown or removed id. Folders and switches are never taken from the request. |
| Private `agent.session-ids [session]` | SDK (private method, reserved) | Codex's reachable sub-agent ids; the host finds and copies the files (§3). |
| The `account` fields, `account-ref`, `set-model-account` and the utility-model account functions above | WIT (record fields and new functions; plugins rebuilt) | Above. |
| Saved account next to the new-thread default, each project's default model and the utility-model setting | Persisted (app settings) | Absent means `main` (§2). |
| Schedules in `schedules-v2`, with an account; the old key emptied with a "moved" marker | Persisted (plugin) | Above. |
| `--account <id>` beside every `--model`; `hal models` lists accounts per provider | CLI | §2. |
| `ThreadSnapshot.account`, `session_dir` (alias of `claude_config_dir`), `account_move` (with `op`, `kind`, `revision`) and the `op` counter; `PastSession.account` and `session_dir` | Persisted (`conversations.sqlite`) | Binding, moves, fencing and forks. |
| A store-level "requires accounts" marker, durable before the first ack of a revision with a second account or a non-`main` binding | Persisted (`conversations.sqlite` meta) | The downgrade guard (decided). Hosts from stage 0 on refuse a marked store. |
| Provider kv `accounts_used` (never cleared) | Persisted (plugin) | Gates a newer provider under an older host. |
| Provider kv `accounts`, removed ids, revision, login generations; Codex child manifest; `config-dir` kept equal to `main` | Persisted (plugin) | The list's owner, fencing, child discovery, rollback. |
| Allowance ids `claude:<account>` and `codex:<account>`, with readings and attempts keyed by account and identity | Channel values (same schema) and plugin kv | One source per account (§5). |
| `Feature::Transitions` and `SetModel.transition {from, to}` (stage 0). `Feature::Accounts` (stage 1): `account` and `account_name` on `Model` and `ThreadSummary`, and `account` on `SetModel` and new-thread requests | Remote protocol (additive) | Confirmed handovers and moves from phones and paired computers (§6). |
| `hal.terminal` allow-list: login and status shapes with one validated folder assignment | Plugin | Sign-in from Settings (§4). |
| Project completions keyed by (cwd, provider, account) | Host (in memory) | §3. |
| `set-claude-config-dir` always refuses; `claude-config` stops scanning home | Behaviour only, same WIT | §4. |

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
- **With a provider built from older source** (rebuilt against the new WIT, but with no
  `accounts` in its handshake):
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
  - Work for no thread (probes, usage) and unqualified sessions and helpers wait for the ack
    even before accounts were used, since only the host knows when a reset list isn't to be
    trusted. Built-in providers ship with their host, and an older host can't load this WIT,
    so this only bites a mismatched install; its message says to update the app.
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
  - the answer to the host's own question (§3). The composer raises it on a genuine user
    event and answers it with the exact triple. The host matches the answer against the
    stored question: thread, binding generation and (provider, model, account).
  - a paired client's `transition`, with both ends checked (§6);
  - the account prompt shown to a thread of a removed account (§4).

  A request from any other plugin, an agent, `hal` input, or a built-in acting for a plugin,
  through `set-model` or `set-model-account`, is refused for such a change. Same-(provider, account) model changes stay open as today. New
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
  - `StartRequest.account`, the WIT `account` fields and functions (§7), `schedules-v2`, saved accounts in
    settings, `--account`, the (model, account) resolution rule and the binding rules;
  - the single resolver and authorizer for `set-model` and `set-model-account`;
  - `AccountMove` with `op` fencing and the host copy, and the one launch function;
  - the account channel, completions keyed by account, composer groups and confirm, footer and
    header;
  - `hal models`, `hal thread new` and `hal thread show`;
  - Settings with "Add existing folder", Rename and Make default;
  - the owner refusing unconfirmed cross-account `SetModel` from any remote client (§6).
- **Gate:** "Add existing folder" turns on for a credential backend only after stage 2's
  two-identity isolation test has passed on it. It may run early for this. Passed on the
  macOS Keychain backend on 2026-12-07 (two folders signed in to two accounts at once, each
  keeping its own login), so it's on by default; plugin kv `accounts-add-existing` = `off`
  turns it off.
- **Tests on the account field:**
  - model ids round-trip unchanged everywhere, including Bedrock ARNs and Vertex `@` values;
  - **resolution**, one test per winning source:
    - explicit model and account; explicit model without an account (the current default);
    - parent (its account); focused thread;
    - a project with a saved Claude/Work default and a request with no model binds to Work
      while Personal is the default; the same from an old phone's new-thread request;
    - a saved default without an account (`main`, even after Make default); the fallback;
    - a provider that's off, so resolution moves to another provider and the account is
      resolved again;
    - the same slug on two providers is never carried across;
    - a named account that's gone holds or fails;
  - legacy schedules, with the project's saved default set to Claude · Work and Personal as
    the default:
    - one with a model and no account runs on `main`;
    - one with no model inherits the project's **model** and runs on `main`, not Work and not
      Personal;
  - old rows with held input, a past session or a pending recap restart on `main`;
  - saving a project default of Personal while a Work thread holds input, and creating a
    Personal child of a Work thread: the Work binding and its generation stay intact;
  - utility: a Work thread with Personal explicitly chosen in the same provider's utility
    setting uses Personal. With the setting's account omitted, it uses Work;
  - **present** account: each of those surfaces runs on the named account;
  - an unknown or removed `--account`, `--account` without `--model`, and `--account` for a
    provider without accounts are refused, never falling back;
  - **the authorizer:**
    - `set-model-account` for the same model on another account isn't treated as a no-op;
    - a legacy cross-provider `set-model` on a bound thread is refused when the target
      provider has used several accounts;
    - an answer for Work doesn't satisfy a question about Personal;
    - a stale binding generation (after an account change) is refused;
    - a target account removed before the answer is refused;
    - `None` and model resets never move an account;
  - **compatibility:**
    - `compat_probe.wasm`, rebuilt against the new WIT, links;
    - plugins rebuilt from old source compile and send `account: None`;
    - a saved record with `None` resolves to `main`;
    - the schedules plugin replaced by a build from today's source, after saving a Work
      schedule while Personal is the default, runs nothing;
  - `hal models` puts the accounts metadata line inside its provider's block, and in `--json`
    as a separate field; `--account` is checked against the resolved model's provider, a
    bare model name included;
  - a removed binding with one surviving account shows "Work (removed)", and Main isn't
    ticked for it.
- **Tests on binding:**
  - old rows, archived ones included, bind to `main` however late they're opened, before or
    after another account is added;
  - a later default change doesn't move them;
  - a removed id is never recycled and never falls back;
  - a first send without an account binds atomically while Make default runs, and a Make default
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
  - a Claude provider built from today's source against the new WIT, which ignores
    `StartRequest.account` and sends no `accounts`: `main` threads run, other accounts hold;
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
  - an **old phone**, without `Feature::Accounts`: no account fields; a model change keeps the
    thread's account; a new thread follows §2's resolution rule (a project's saved Work wins
    over the default when it names no model); a cross-provider handover to a provider
    that never used several accounts still works;
  - an updated client: models listed per (model, account), and duplicate and renamed account
    names;
  - **two accounts offering the same model**, end to end on iOS, Android and the paired
    computer's picker: row identity, the checked state, the remembered new-thread choice and
    a retry all keep the account;
  - **negotiation:** a new client facing an older host holds an explicit account choice instead
    of sending it; the check runs again on reconnect and on retrying a saved new-thread
    request; an account field on a connection without `Accounts` grants nothing;
  - a `Transitions`-only client's handover to a provider that has used several accounts is
    refused;
  - the paired computer's picker shows the owner's accounts, never its own;
  - a stale menu (`from` mismatch), and a `to` that doesn't match the requested model and
    account;
  - a **paired computer**: a plugin's model change is never sent as a transition, and a
    composer-confirmed one is;
  - an old paired computer, and an unknown-kind legacy pairing: `handover: true` refused;
  - a known phone's handover with no account to a provider with `accounts_used` set: refused;
  - a known phone's menu showing Main, then Work replaces Main as the only account, then the
    phone confirms a handover with no account: refused.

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
