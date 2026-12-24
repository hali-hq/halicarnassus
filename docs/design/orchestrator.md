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

Built and merged on 2026-12-20 (bbb634e85). The Run section was then a tab of the phone's Panels
pane on every thread; since #727 it is on coordinators only (below). The phone apps did not change. Checked on Android; the iOS check is #717.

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

**Persisted format (as built, 2026-12-20).** Kept in the plugin's kv under the key `notes`, one
JSON object: `{"notes": [Note…], "next": <the last id given>}`, where a Note is `{"id": n,
"project": "<the project's folder, as host::projects gives it>", "text": "…", "approved": bool,
"thread": "<the proposing thread's id>", "by": "<its title then>", "provider": "<its provider
plugin's id>"}`. A field missing reads as its default. The channel is
`hal.orchestrator.notes/v1`: one value per project with approved notes, the key the project's
folder, the value `{"notes": ["<text>", …]}` in the order they were proposed. The host takes the
value whose key is exactly the thread's own project (the group the thread is in, looked up with
its extra folders before each session starts), so a worktree's thread gets its project's notes and
a nested project never gets the notes of the project around it. It adds them under the heading
"# Project notes". A change to a project's
approved notes is published before it's saved: a refusal (a value over 64 KiB, a folder path over
256 bytes) leaves the note as it was, and the panel says why.

Built and merged on 2026-12-20 (b480d3dc0), about 680 lines against the 550 guessed. The Run
section's "Notes…" opens the project's panel beside the conversation, or brings the open one
into focus. On a phone the Notes panel is a tab of the Project Hub, and the Run tab only counts
the notes that wait. Checked on the desktop and on Android; not checked on iOS (#717) or with a
thread on a paired computer.

### Other computers (stage 5, #713)

The rule (the user, 2026-12-19): a mainframe and a terminal. A run on a paired computer happens
there: its coordinator, workers, roles, records, statuses and alerts are that computer's. This
computer shows the run and sends what the user does. Every orchestrator screen and action that
works for a local thread works the same for a thread on a paired computer. A run with workers
on more than one computer isn't asked for.

What is there already (read from the code on 2026-12-19 and checked by the design challenger,
not yet tried between two computers):

- The drawer of a thread on another computer lists that computer's drawer sections, drawn by
  it (`plugins/conversation/src/drawer.rs`, `host.computer-panels`,
  `docs/design/desktop-remote-panels.md`). The Run section and its summary aren't kept from
  computers. A mount gets the other computer's own thread id, which is the id its records use
  (`src/computers/panels.rs`, `plugins/orchestrator/src/pane.rs`), and a click on a worker row
  opens that worker here as a thread on that computer (`src/remote/views.rs`).
- A paired computer's Settings open here as a window, and Roles isn't one of the sections kept
  from computers (`NOT_ON_COMPUTERS`, `plugins/settings/src/lib.rs`). The page reads that
  computer's models and accounts.
- Plugins load on a computer without a window (init, host events, timers, `call`), so roles,
  records and alerts work there. An alert goes to the coordinator there, and its question
  reaches this computer as any remote thread's question does.
- `hal thread new --on <computer> --role <id> --cwd <absolute path there>` is forwarded and
  resolved there.

What is missing:

1. **Orchestrate on a new thread on another computer.** `NewThread` (`crates/remote-proto`)
   carries no role, a remote send drops the role metadata (`src/computers/routing.rs`), and the
   composer hides the toggle for a remote thread.
   - `NewThread` gets `role: Option<String>`, defaulted and left off the wire when it is
     `None`, with a new feature so an older computer isn't sent it. The phone core sets `None`
     (`mobile/core/src/views.rs` builds the struct field by field) until #728.
   - The composer shows the toggle for a new thread on a computer that grants the feature and
     offers the Orchestrator plugin, whatever the state of this computer's own plugin.
   - The role and the worktree choice both go with the first send and stay with it through a
     retry. The session checks the feature again when it admits the request, as it does for
     mentions: after a reconnect to an older build the send fails with the reason, and never
     starts a thread without its role. A request that was already sent keeps its op and shows
     as unconfirmed.
   - The other computer resolves the role first: before it checks the draft's model, takes the
     uploads or makes the thread or its worktree. It uses the role's model, effort and account
     together, and the draft's when the role lists no models. A role that can't be resolved
     fails the request with the reasons and leaves no thread or worktree behind. The record is
     written before the prompt goes out.
   - A refused send keeps the draft whole: the text, and a pasted picture that can still be
     sent. Today the picture's handle is dead after Edit.
2. **"Orchestrator: Show the run" on a remote thread.** The command passes this computer's
   panel name, which matches none of the remote references in that drawer, so the drawer opens
   its first section. It opens the other computer's Run section, by the reference the drawer
   lists, or says why there is none.
3. **A thread without a project on another computer.** Both ends refuse every mount for it, and
   the drawer falls back to this computer's sections, which know nothing of that run.
   Thread-scoped sections (the Run section and its summary) mount without a project; folder
   panels stay refused. Roles opens from such a thread with the app as its context.
4. **Roles in a Settings window opened again.** A new mount has empty inputs, but the page
   fills them once per role, not per mount, so typing can overwrite the saved prompt. Fill per
   mount, and again after a change made through `hal`.
5. **Roles through `hal`.** `hal call orchestrator` gets methods that change roles: show one
   role whole, set its title, its prompt and its model list, add a role, remove one, and set
   the floor and the warn level. They check what the Settings page checks. The prompt is passed
   as text, not as a path, so a forwarded call needs no file on the other computer. They are
   for a computer without a window and for agents.
6. **`hal call orchestrator … --on <computer>`** for the role methods only, forwarded as
   `thread`, `models` and `project` are (`src/computers/forward.rs`, and the accepted list in
   `src/plugins/cli.rs`). `status`, `record` and `resolve` aren't forwarded: a forwarded
   `status` has no calling thread there. When the answer is lost, the output says to read the
   roles there before repeating the change. The user approved this command group on
   2026-12-19 (`docs/design/agents-on-remote-threads.md` asks for that).
7. **A trial between two computers,** one of them without a window, and fixes for what it
   finds: the Run section and its header summary on a remote thread, opening a worker from it,
   the other computer's Settings → Roles, one alert and its question, and "Orchestrator: Show
   the run".

The records stay on the computer of the run; only its views cross the link. This computer's
plugin keeps nothing about another computer's run.

Failure paths to test: an older computer (no feature) shows no toggle; the Orchestrator plugin
off there, or every model of the role unusable there, fails the first send with the reasons,
leaves no thread or worktree there, and keeps the draft with its text and picture; a reconnect
to an older build between the toggle and the send; the link dropping before the answer leaves
the send unconfirmed, as for any new thread there; a role method with `--on` whose answer is
lost.

Security: nothing changes in pairing or the transport. The new field and the forwarded command
are for an authenticated, paired computer, which can already start threads and run `hal thread`
there.

Challenge of this stage (2026-12-19): a GPT Astra thread challenged the section at 4e6bc584b
by reading the code, with no trial: seven must-fix findings, two should-fix and a nit, all
taken (the bullets under item 1, and items 2, 3, 4 and the limits in 5 and 6). Not taken: its
advice to leave role changes through `hal` and their forwarding for a later stage, because
the user asked for both.

Built and merged on 2026-12-19 (d2d66fb0b). Where it differs from the list above: the
read-only `roles` list is forwarded with `--on` too, so a lost answer can be checked in one
call; a send has one id for the composer while its op on the wire changes, which is what keeps
a picture with its send through a retry; a mounted input takes its computer's text without
sending an edit back; and the Roles page got a layout for narrow panes, because a paired
computer's Settings open in a pane. Tried between two paired test instances, one without a
window (`docs/agents/testing.md`, "Two paired test instances"). Not tried: typing into a
focused input of a remote view after a change through `hal` (only its unit test), and an
allowance alert sent on a computer without a window (the existing paths, read in the code).

### Roles for each project (stage 6, #720)

Decided with the user on 2026-12-21, then challenged (read only) and changed where the challenge
found a problem.

- **A whole list per project.** A project with no list of its own uses the computer's list. The
  first change for a project copies the computer's list (its roles and `filled`), applies the
  change to the copy, and keeps the copy only if the change is valid. "Use the roles of this
  computer" removes the project's list. A later change to the computer's list does not reach a
  project that has its own. Single roles that follow the computer are not in scope.
- **Saved format.** `roles` stays the computer's list, with floor and warn. A project with its
  own list has one more kv value, `roles:<project folder>`, holding `{"roles": [Role…],
  "filled": [id…]}`: no floor or warn. The folder is the project's folder as `host::projects`
  gives it (the key the notes use). There is no index: a project's list is read on its first
  lookup, and hits and misses are remembered. A value whose `roles` is not an array (for
  example `{"roles":false}`) or that does not parse is kept once under
  `roles-unreadable:<folder>`, and the project uses the computer's list. An older version
  ignores the new keys. A project whose folder moves loses its list, as its notes do.
- **Shipped prompts and default models** go to every list: a project's list is upgraded when it
  is read, and `fill_defaults` runs on it when it is used.
- **The two allowance levels stay with the computer.** `set-floor` and `set-warn` always change
  the computer's values, also from a thread in a project, and never make a project's copy; with
  `--project` they are refused. Every list, the alerts included, reads the computer's values.
- **Which list a method uses.** The role methods of `hal call orchestrator` (`roles`/`list`,
  `role`, the edit methods and the new `use-computer-roles`) use the project of the calling
  thread (`notes::project_of`). `--computer` means the computer's list; `--project <folder>`
  names a project and takes only a folder that `host::projects` lists. No thread, or a thread
  in no project, means the computer's list. Each answer names the list it read or changed.
- **`--on <computer>`** has no calling thread there: it means that computer's list, unless
  `--project` names a folder there. The option goes through the forwarding that is there, with
  no guard for an older version on the other computer (the user's decision: no other computer
  runs an older orchestrator). The text after `--` is passed on as it is, and the text after a
  lost connection names the project to read back.
- **`resolve`** takes `--project <folder>` (with `--prompt-only` or without) from the host,
  which may name a project that is about to be added. The host names the project it files the
  thread under, so it works the project out before it asks: a named worktree goes to its main
  checkout's project, a folder to `place(..).project()`, a thread that exists (the composer's
  Orchestrate) to `AppState::project_of`. A scratch folder and a thread with no project resolve
  from the computer's list. On another computer the resolve still comes before the uploads.
- **The Run section and the alerts** use the list of the coordinator's project.
- **Settings → Roles** has a selector at the top: "This computer" and each project. Each view
  keeps its own state (the list shown, the selected role, the open menu, the confirmations) and
  its own inputs, which are filled again when the list shown changes. A project with no list
  shows the computer's roles and says that a change gives it its own list. A project with its
  own list has "Use the roles of this computer", which asks once more. The allowance levels
  show only for "This computer". The "Roles…" button of a Run section opens Settings with the
  run's project selected (a `project` property that Settings passes on to the page). The Roles
  page of a paired computer lists that computer's projects.

Built and merged on 2026-12-21 (9e6d39b1d), 595 production lines against the 470 guessed (the
user accepted the size). Checked on a test instance with two projects; not checked with a
paired computer or on Windows.

### The Run section only for a run (#727)

Decided with the user on 2026-12-24. The Run section and its header summary show only in a
conversation that started as the coordinator (its record says `coordinator`), on the desktop, for a
thread on a paired computer and on Android. A normal conversation that starts workers with a role
has its Subthreads section only.

- **How a surface knows:** the shared channel `hal.panels/threads/v1` (`hal_sdk::channels`,
  `limit_panel`). A plugin publishes, for one of its panels, the only threads it's for; no value
  means every thread. The orchestrator publishes the live coordinators, worked out from its
  records at start (before it adds the section), when a thread is recorded and when the archive
  changes. An archived thread shows no panels until it's restored.
- **Other devices** get the list with the panel (`PanelOffer::threads`, optional): the host sends its
  catalogs again when it changes, and open panels stay as they are. A computer older than this
  sends none, so its Run section shows on every thread, as before. iOS ignores the list for now
  (#729).
- **"Orchestrator: Show the run"** in a conversation without a run says why.
- **A fork of a coordinator** has no record of its own, so it has no Run section. Before, it had
  one that showed its threads without roles.
- **A note that waits** sends a notification (one for each project, a later note replaces it) which
  opens the project's Notes panel. It goes away when no note of the project waits.

### Orchestrate on Android (#728)

Decided with the user on 2026-12-24; iOS follows in #729. Android's new-thread screen has an
Orchestrate chip next to the worktree chip, and the Mac's composer is its spec.

- **Where it starts:** as the project's setting says. The host sends that with each project
  (`Project::orchestrate`, optional) and again when the setting changes or the plugin is turned on
  or off. No value (an older computer, or the plugin off there) means no chip. The "No project"
  group's is always off.
- **The user's choice** wins and stays with that draft. It changes no setting, and the next new
  thread starts from the setting again. The draft also keeps the setting as last known, apart from
  the choice: it counts only until the computer sends its projects (offline after the app restarts).
- **The start** carries the `coordinator` role (`NewThread::role`, `Feature::Roles`), as a paired
  computer's does (stage 5). A computer that can't give the role starts nothing and says why; the
  phone puts the prompt back with the chip still on. A phone that knows the plugin is off there
  (no `Project::orchestrate` in this connection's list) says the same and sends nothing, a start
  that waited for the connection included.
- **While a start is under way** both chips are off and show what it was sent with.
- **The model:** a line above the chips says that the Coordinator role's model is used, if it has
  one. The picker stays and counts when the role lists no models. The line goes where a small screen
  has no room for it.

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

After the challenge of stage 5, still a guess: about 800 lines, approved by the user as one
stage on 2026-12-19. The role on `NewThread` with
its gate, retry, the resolve before the thread is made and the kept draft about 300; "Show the
run", the mounts for a thread without a project and the Roles inputs about 130; the role
methods about 200; forwarding about 60; fixes from the trial about 100.

Stage 6 (roles for each project, #720): about 470 lines after its challenge, approved by the
user on 2026-12-21. The store and the lookup, the methods and their scope, the host's resolve
after the project is known, the Run section and the alerts, and the Roles page with its state
for each view.
