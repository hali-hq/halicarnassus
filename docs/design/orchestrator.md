# Orchestrator: roles, the run pane, allowance alerts and shared notes

Status: design, not built. Decisions below were made with the user on 2026-12-19.

## What it is for

Work bigger than one thread already runs as a coordinator thread with builder and reviewer
threads (`docs/agents/coordination.md`). Today the roles, their models and their prompts are
prose that each coordinator reads and retypes. This design makes them data the app owns, shows
a run on one pane, warns before an allowance runs out, and gives every provider the same
approved notes.

## Decisions (with the user, 2026-12-19)

- **A coordinator agent drives the run.** The app does not run a fixed pipeline. It supplies
  roles, model choice and the pane.
- **First version:** a run view, role settings, allowance alerts and shared notes.
- **Model choice:** each role has an ordered list of models. A stage takes the first one with
  allowance left. Nothing switches in the middle of a stage.
- **The app watches the allowance** (no monitor agent) and tells the coordinator, which asks
  the user before anything changes.
- **Phones** show the run view, the model-change question and note approvals. Roles are
  edited on the desktop.
- **Notes** are proposed by agents, approved by the user, and kept in the app's data per
  project, never in the repository.
- **Roles are the user's.** Roles can be added, renamed and removed, and every role's prompt
  can be edited and reset. The Settings screen is a role list with a detail view (mockup A).
- **The run pane is a stage line** (mockup B): workers grouped by role, in the order of the
  role list, with what needs the user pinned above it.
- **The code reviewer defaults to a different model family from the builder** (GPT Astra to
  the builder's Claude Opus).
- **Size:** about 2,100 lines of production code in four stages, approved; about 2,500 after
  the design challenge, approved the same day.
- **Accounts, not just models:** a role's list chooses the account each model runs on (the
  user, on accepting the challenge's changes).

## What the research said (2026-12-19)

- Orchestrator plus workers in separate worktrees is the common shape (Conductor, Claude
  Squad, Vibe Kanban, Claude Code agent teams). We have it.
- Anthropic's guidance: few stages, split by context and not by job title, a feature and its
  tests in one worker, an independent verifier that sees the artifact and the criteria but not
  the build history. Multi-agent work costs 3 to 10 times the tokens.
  <https://www.claude.com/blog/building-multi-agent-systems-when-and-how-to-use-them>
- Practitioners put the strongest model on planning and review and a cheaper one on building,
  and review with a different model family from the one that wrote the code. Nobody has a
  benchmark for it. <https://david.coffee/agentic-coding-with-4-personas/>
- No mainstream tool has a stage-to-model table; users ask for one with a visible reason and a
  manual override. <https://forum.cursor.com/t/multi-model-orchestration/167185>
- Allowance routing that works: decide once at the start, skip what is exhausted, keep the
  user's order otherwise, record why.
  <https://www.greptile.com/grepository/kunchenguid/no-mistakes/docs/quota-aware-agent-routing>
- Shared memory: files are the only layer every agent reads; the risk is agent-written notes
  gaining the authority of instructions, so record who wrote a note and have a person approve
  it. <https://aaif.io/blog/agent-memory-patterns-tradeoffs-open-problems>

Second round, same day:

- Agent managers have converged on one shape: a list grouped by the attention each agent
  needs, with "waiting on you" first.
  <https://agentpatterns.ai/patterns/agent-design/editor-manager-surface-separation/>
  <https://dev.to/tl77/parallel-agents-need-a-dashboard-not-chat-4ic3>
- Two mistakes to avoid: an agent waiting for approval drawn as complete, and idle rows that
  disappear (a hidden row is not a stopped one).
- A second reviewer from another provider finds what the first misses: in one preprint 56.5%
  of 154 confirmed defects were found by exactly one of eight models, and adding a second
  provider raised coverage from 33.6% to 57.1% (one author, directional).
  <https://zenodo.org/records/20519585>
- More reasoning effort is not always a better review: a vendor benchmark has its best model
  scoring higher at `high` than at `xhigh`.
  <https://www.qodo.ai/blog/which-llm-should-review-your-code/>
- Role prompts share a shape: role, inputs, rules, steps, stop conditions, report format.
  <https://gist.github.com/121watts/9b433d3e64c64cf6104f0c7f1775f376>
- Tools that switch models silently at a limit, or give no warning, draw complaints. Warning
  first and asking is the opposite of both.
- Pending-memory review works inline with approve, edit and discard; a bulk "approve all"
  defeats it. <https://www.augmentcode.com/blog/how-we-built-memory-review>

## The scenario

1. Once: Settings → Roles. A role has a name, an ordered list of models (each with effort and
   account) and a prompt.
2. In a new thread the user turns on "Orchestrate" in the composer and types the feature. The
   thread starts as the coordinator, with that role's model and prompt.
3. The coordinator starts each worker with `hal thread new --role <id>`. The app picks the
   first model on the role's list with allowance above the floor, and adds the role's prompt.
4. The run pane, next to the coordinator, has a row per worker: role, model (and why, when it
   isn't the first choice), state and a one-line status. Picking a row opens that thread.
5. When an allowance the run uses gets low, the app tells the coordinator, which asks the user
   whether to move a role to its next model.
6. An agent proposes a note; the user approves, edits or rejects it. Every new thread of the
   project, on every provider, gets the approved notes in its system prompt.
7. Next time, roles and notes are still there, and an old coordinator's pane still shows its run.

It must not: change a model mid-stage without the user's answer, save a note unapproved, or
draw anything for one provider only.

## What exists (checked 2026-12-19)

- A plugin can start a thread with a model, effort, account, instructions, parent and
  background (`start-thread-with`, `plugins/sdk/wit/halicarnassus.wit:3943`, options at
  `:1441`) and message one (`send`, `queue-message`, `:2846`, `:2850`).
- Every provider's appended system prompt is built in one place, `src/thread.rs:5227`, which
  already carries a thread's `--instructions`.
- Allowances are published on `hal.allowance/v1` (`plugins/sdk/src/allowance.rs:101`): per
  source, groups of buckets with `remaining` and `resets_at`.
- Subthreads are found by their `parent` (`plugins/sdk/src/el.rs:769`). A thread summary has
  status and needs-input but **no model** (`halicarnassus.wit:1397`).
- Plugins add Settings entries (`plugins/sdk/src/lib.rs:558`), panels with phone variants
  (`plugins/usage/src/lib.rs:228`) and keep data with `kv-get`/`kv-set` (`halicarnassus.wit:3556`).

## Design

One new shared plugin, `plugins/orchestrator` (`hal.orchestrator`). No WIT change. The plugin
owns the policy; the host has a thin adapter. This section is the design after the challenge
(see "Design challenge outcome").

### Roles (stage 1, #709)

- Stored as one JSON value in the plugin's key-value store: roles
  `{ id, title, prompt, candidates: [{ model, effort, account }] }`, plus `floor` (default 10%
  left) and `warn` (default 20% left). A role's `id` never changes; renaming changes `title`.
- Shipped roles: coordinator, builder, code reviewer, visual reviewer, design challenger, with
  prompts taken from `coordination.md` and written to one shape (role, inputs, rules, steps,
  stop conditions, report format).
- **Default models are filled once from the live catalog**, the first time the catalog is
  there: builder Claude Opus `medium`, code reviewer GPT Astra `high`, visual reviewer Gemini
  Neon `high`, design challenger GPT Astra `high`, each the newest listed model of that
  family, stored as an exact id. A family the catalog doesn't offer leaves the list empty and
  Settings says so. A role with an empty list takes its parent's model; the coordinator, which
  has no parent, takes the composer's.
- **A candidate is a model on an account.** Each entry of a role's list names the provider's
  model, the effort and the account, so the same model can be listed twice, on two accounts
  (Opus on the personal account first, then on the work account). The allowance checked is
  that account's. Defaults are filled with each provider's default account. The reason, the
  run pane and an alert name the account whenever its provider has more than one.
- Settings → Roles is a role list with a detail view: the ordered models with the allowance
  each has left, the two thresholds, and the prompt. The user can add, rename and remove
  roles, edit any prompt and reset a shipped one. The coordinator role can be edited but not
  removed. A prompt change applies to threads started after it.
- `resolve <role>` works in two steps. First it drops every candidate that can't be used: a
  model the provider no longer lists, an effort the model doesn't take, an account that is
  gone or doesn't offer the model, a source the Usage rules call unavailable or needing setup
  (`plugins/usage/src/allowance/quota.rs:85`). Then, among the rest, it takes the first whose
  allowance is above the floor, or, if none is, the first. A reading that failed, expired or
  can't be matched to the model counts as unknown, and unknown is never skipped. If nothing is
  usable it fails and gives each candidate's reason. The answer always carries the reason.
- **Which bucket applies to a model comes from the provider.** `allowance::Bucket` gains an
  optional list of the models it limits (empty: all of the source's), and `Source` the account
  id; the Claude, Codex and Antigravity emitters fill them. Selection and alerts use only
  buckets that apply.
- `hal thread new --role <id>` (host, `src/plugins/cli_thread.rs`) asks the plugin before it
  validates anything, takes model, effort and account together from the answer, appends the
  role's prompt to the thread's instructions, and tells the plugin the id of the thread it
  made (also when the first send fails: the thread exists). An explicit `--model` wins, and
  then the role gives only its prompt, not its account or effort. An unknown role lists the
  roles; a disabled plugin says so. Neither starts a thread.
- The plugin records, by thread id: role id, role title at the time, model, account, reason.
- `coordination.md` loses its model table, points at `--role` (with `--background`: only
  background workers get the worker note, `src/thread.rs:2255`), and keeps a short recipe for
  starting a worker by hand when the plugin is disabled.

### The run pane, the composer and alerts (stage 2, #710)

- A thread-scoped panel. One row per thread: the coordinator and every thread under it by
  `parent`, nested ones included once with their parent's label. State comes from one batched
  `thread-activity` read: waits for you, working, or idle. **Idle is not done**: a row is done
  only when its worker said so. Role, model and reason come from the plugin's record; a worker
  without one shows its current model and no role, after the others.
- Workers are grouped by role, in the order of the role list, as a line of stages. A stage's
  mark is the most urgent of its workers': waits for you, working, idle, done, not started.
  A stage is done only when each of its live workers said so (the user's choice, 2026-12-19).
  Workers that wait for the user are also listed first, above the line. No row is hidden for
  being idle, and a row whose thread is archived keeps its saved label.
- `hal call orchestrator status [--done] <text>` sets the calling thread's one-line status;
  `hal call` knows the caller (`src/plugins/cli.rs:617`), and a call without one is refused. A
  new turn of that thread clears the line and the done mark.
- The composer's "Orchestrate" toggle, on a new thread only, sends the first message with the
  role in its metadata. The host applies the role then, through the same helper as `--role`,
  on the draft thread the composer already has, so attachments and the worktree choice stay.
  If resolving fails, the draft is left as it was and the reason is shown.
- **Alerts are checked at checkpoints,** not continuously: when a worker of the run starts and
  when a thread of the run ends a turn, the plugin asks for a fresh reading if the last is
  stale and looks once more shortly after. A channel change only marks its reading stale; it
  starts nothing. A run is live while its coordinator exists and it or a thread under it is
  working or waiting.
- When a bucket that a live run uses is under `warn`, the plugin sends that coordinator one
  message, as itself (`send-with`, `as-plugin`), once the coordinator is not waiting on the
  user: the allowances that are low, what is left, when they reset, the roles on them and each
  role's next usable model, and the flag to start the next worker with. Several low buckets
  go in one message. It is sent once per coordinator, source, bucket and reset window, kept
  in the plugin's store; delivery is best effort (a restart can repeat one).
- **The user's yes is carried by the coordinator:** it starts that role's next workers with
  `--role <id> --model <the one chosen>`. Running workers and the saved roles don't change.
  With no usable alternative the message only informs.

### Phones (stage 3, #711)

The run pane's phone form: the same groups and rows, read-only; a row opens its thread.
Question cards from the coordinator already reach phones.

### Notes (stage 4, #712)

- `hal call orchestrator note-propose <text>` from any thread records a pending note with the
  proposing thread, its provider and the project that owns the thread's folder (a worktree
  belongs to its main checkout's project). A thread in no project is told so and nothing is
  recorded. The same pending text twice in one project is one note.
- **Notes have their own project-scoped panel,** on desktop and phone: pending and approved
  notes, approve, edit, reject and delete, one at a time, with the total size. The run pane
  only says how many wait and opens it.
- Approved notes are kept per project in the plugin's data and published on a channel, again
  at start and on every change; an empty set is withdrawn. If publishing fails the note is not
  shown as approved.
- The host adds the approved notes of a thread's own project to the system prompt chain at
  `src/thread.rs:5227`. **A new session gets the current notes; a running one keeps what it
  started with.** Antigravity doesn't get appended text on resume (#405).

### Other computers (stage 5, #713)

The rule (the user, 2026-12-19): a mainframe and a terminal. A run on a paired computer happens
there: its coordinator, workers, roles, records, statuses and alerts are that computer's. This
computer shows the run and sends what the user does. Every orchestrator screen and action that
works for a local thread works the same for a thread on a paired computer. A run with workers
on more than one computer isn't asked for.

What is there already (read from the code on 2026-12-19, not yet tried between two computers):

- The drawer of a thread on another computer lists that computer's drawer sections, drawn by
  it (`plugins/conversation/src/drawer.rs`, `host.computer-panels`,
  `docs/design/desktop-remote-panels.md`). Nothing keeps the Run section and its summary from
  computers, and the section reads its mount's thread, so the other computer's Run section
  should show here once that computer runs a build with stage 2.
- A paired computer's Settings open here as a window, and Roles isn't one of the sections kept
  from computers (`NOT_ON_COMPUTERS`, `plugins/settings/src/lib.rs`), so its roles should be
  editable from here.
- Plugins load on a computer without a window (init, host events, timers, `call`), so roles,
  records and alerts work there. An alert goes to the coordinator there, and its question
  reaches this computer as any remote thread's question does.
- `hal thread new --on <computer> --role <id>` is forwarded and resolved there.

What is missing:

1. **Orchestrate on a new thread on another computer.** `NewThread` (`crates/remote-proto`)
   carries no role, and the composer hides the toggle for a remote thread. `NewThread` gets
   `role: Option<String>`, with a new feature so an older computer isn't sent it (the toggle
   stays hidden for that computer). The other computer applies the role with the helper the
   local first send uses (`cli_thread::start_with_role`) before the prompt goes out. A role it
   can't apply fails the request with the reason: the send shows as failed with that reason and
   the draft stays, so nothing is lost and the user can turn Orchestrate off and send again.
2. **Roles through `hal`.** `hal call orchestrator` gets methods that change roles: show one
   role whole, set its title, its prompt (from a file) and its model list, add a role, remove
   one, and set the floor and the warn level. They check what the Settings page checks. They
   are for a computer without a window and for agents.
3. **`hal call orchestrator … --on <computer>`**, forwarded as `thread`, `models` and `project`
   are (`src/computers/forward.rs`, and the accepted list in `src/plugins/cli.rs`). Each
   forwarded command group needs the user's OK (`docs/design/agents-on-remote-threads.md`).
4. **A trial between two computers,** and fixes for what the reading above got wrong: the Run
   section and its header summary on a remote thread, opening a worker from it, the other
   computer's Settings → Roles, an alert and its question, and "Orchestrator: Show the run" on
   a remote thread.

No run data crosses the link, and this computer's plugin keeps nothing about another
computer's run.

Failure paths to test: an older computer (no feature) shows no toggle; the Orchestrator plugin
off there, or a role removed there between the toggle and the send, fails the first send with
the reason and keeps the draft; the link dropping before the answer leaves the send
unconfirmed, as for any new thread there.

Security: nothing changes in pairing or the transport. The new field and the forwarded command
are for an authenticated, paired computer, which can already start threads and run `hal thread`
there.

## Design challenge outcome (2026-12-19)

A GPT Astra thread challenged the design at f59ad4ebd: seven must-fix and five should-fix
findings, all taken, in their simplest form. What changed:

- Roles shipped without models would have put the reviewer on the builder's family on a clean
  install. Defaults are now filled once from the live catalog.
- The tightest bucket of a whole account could reject a usable model (two groups on
  Antigravity, per-model weekly buckets on Claude). Buckets now say which models they limit.
- "The first that exists" could pick a signed-out account. Unusable candidates are dropped
  before the floor is applied, and nothing usable is a failure with reasons.
- The composer couldn't apply a role through plugin calls (they return nothing, and it already
  has a draft thread). The host applies it at the first send.
- Nothing refreshed the reading while a run worked, and acting on a channel change is against
  the channel rules. Alerts are checked at worker starts and turn ends.
- A plugin's `send` steers a thread that is asking the user something. The alert waits.
- A yes changed nothing: under `warn` but over `floor` the same model resolves again. The
  coordinator passes the chosen model explicitly. Rejected: a stored per-run override (more
  state for the same effect).
- Warning keys are per coordinator; worker records are made at creation by thread id; idle is
  not done; notes carry their project and have their own panel.

Cut on the challenger's advice: inferring completion from idleness, warnings in the middle of
a long turn, exactly-once delivery of a warning.

## Failure paths to test

- A role's model is gone, or its account is signed out or needs setup: the next candidate,
  with the reason shown.
- No allowance reading at all, or one that failed or expired: the first usable candidate.
- Every candidate unusable: `--role` fails, with each reason, and starts no thread.
- A bucket for another model of the same account is empty: the model is still chosen.
- The plugin is disabled: `--role` fails with the reason; threads without it start as before;
  no notes are added.
- The coordinator is finished, archived or deleted when an alert is due: nothing is sent.
- The coordinator is waiting on the user: the alert waits behind the prompt, as any send does.
- A note is proposed twice, or approved after its thread is gone.

## Open questions

- Whether the provider plugins can name the models of every bucket (Antigravity gives display
  text). Where they can't, the bucket applies to none and the reading counts as unknown.
- Antigravity doesn't get appended instructions on resume (#405), so notes share that gap.

## Stages and size

Guesses, production code only. Before the challenge: roles about 600 lines, pane and alerts
about 700, phones about 300, notes about 500 (2,100, approved by the user). After it: roles
about 800 (the bucket-to-model data in the SDK and three emitters, the stricter resolve), pane
and alerts about 850 (the first-send helper, checkpoints), phones about 300, notes about 550:
about 2,500. Each stage is its own issue, builder, review and merge.

Stage 5 (other computers, #713), a guess made on 2026-12-19: about 500 lines. The role on
`NewThread`, both ends and the composer about 200; the role methods of `hal call orchestrator`
about 200; forwarding about 50; fixes from the trial between two computers unknown, say 50.
