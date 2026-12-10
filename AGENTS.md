# Working on Halicarnassus

Start with `CONTRIBUTOR.md` to see how the app fits together. The `halicarnassus:ui-plugins` skill
covers plugin work. This file is about how we work: tracking, git, testing and merging.

**`hal …` below means the `hal` tool** (`mcp__hal__hal`; load it with ToolSearch
`select:mcp__hal__hal` the first time), with the command's words as its `args` list:
`hal build <id>` is `{"args": ["build", "<id>"]}`. Don't run the CLI through Bash for these:
the app draws tool calls as tidy rows and Bash calls as raw shell. The CLI is only for test
instances (`HAL_DATA_DIR=/tmp/<name> hal …`, which the tool can't reach), scripts and
background commands.

## Build the simplest thing that works

This rule comes first, before every other process in this file.

- **Build the plain version, then stop.** If the feature is "a record per account and a folder
  at launch", write that. Don't add state machines, handshakes, revisions, recovery screens,
  restart carry-over or provenance checks unless the user asked for them.
- **The threat model is small.** The user is never an attacker, and neither are their own
  devices: a paired phone is protected by its own lock, not by the app. Plugins run at the
  user's own risk and may do anything. Agents act for the user. The only thing to defend is
  the remote transport: pairing and the connection must stand up to a man in the middle on a
  local network or public Wi-Fi. Once a device is authenticated, it can do anything the user
  can. So no gesture or provenance checks, no plugin-authority chains, no refusals for paired
  devices. A security review covers the remote transport only.
- **The user decides every security risk.** When you see a risk, inside the threat model or
  outside it, don't design around it and don't wave it away. Present it to the user: what
  could happen, how likely it is, and what guarding against it would cost. Argue for a
  guard if you think it's needed. The user makes the call. Ask with `AskUserQuestion`, not in
  passing. If they don't answer, ask again until they do. Nothing security-related merges
  without their explicit answer.
- **Reviews judge correctness and simplicity.** They don't hunt rare edge cases.
- **Cap review loops.** After two fix rounds, stop and tell the user what's left and what it
  costs. Don't send round three on your own.
- **Watch the size.** If a change grows past a few hundred lines, stop and ask the user before
  going on.
- **Why:** on 2026-12-06 and 07, multiple Claude accounts (#438 stage 1) grew to about 18,000
  lines over 23 security-review rounds. What the user needed was a list of account records and
  `CLAUDE_CONFIG_DIR` set at launch: a few hundred lines. It was reverted.

## Every provider reads this

Threads here run on Claude Code, Codex, Antigravity and local models, and this file is the one
piece of guidance they all read. Claude's skills and memory don't reach the others.

- **Hali has four providers:** Claude Code, Codex, Antigravity and Local. Shared plugins draw
  the UI; providers only supply data and the actions they support. Don't add a
  provider-specific renderer for something a shared view already shows. When you add or fix
  provider support, compare it end to end with the Claude path, and look for Claude-only text
  or commands left in shared UI.
- **Answer the user in ASD-STE100 Simplified Technical English** when you write prose to them:
  replies, status reports, questions and summaries. Use short sentences (20 words at most for
  an instruction, 25 for a description), one instruction per sentence, the active voice, the
  imperative for steps, and the same word for the same thing every time. Code, commands, paths,
  identifiers, quoted text and links stay as they are. Commit messages, issues and docs keep
  their own style.
- **Keep the WIT small and domain-agnostic.** Before adding anything to the WIT
  (`plugins/sdk/wit/halicarnassus.wit`), ask whether it is truly fundamental to Halicarnassus
  or can be a plugin instead. Only host primitives that plugins genuinely cannot build
  themselves (OS/window/process/file/watcher/network access, thread lifecycle, cross-plugin
  plumbing) belong in the WIT. Domain tools and shared services (git, GitHub, tasks, usage,
  providers) belong in plugins, sharing data with other plugins over versioned channels
  (`sdk::channels`) and `call_plugin` — zero WIT churn, hot-swappable, and never locking
  tool-specific semantics into the host contract.
- **Rust reviews are done by another agent.** Every Rust change that reaches `main` gets a
  review by an agent that didn't write it, plugin-only commits made straight on `main`
  included. No change is too small for it. The reviewer follows the `rust-review` skill
  (`.claude/skills/rust-review/SKILL.md`) over the branch's diff from where it left `main`.
  - **How to start one:** a subagent or a reviewer thread (`hal thread new --background`,
    unless the user asks otherwise). On Claude Code, the `rust-review` skill runs as its own
    subagent (`context: fork`), so running the skill is enough. On Codex, Antigravity and other providers without that skill, its brief is to
    follow `.claude/skills/rust-review/SKILL.md`.
  - **What isn't the review:** reading the skill and checking your own diff, running
    `rust-lint` (`lint.py`), or a coordinator reading the diff.
  - **Sign-off:** fix its must and should findings. A review covers the diff it saw: after
    fixing findings, or resolving a merge conflict in reviewed code, get the reviewer's
    sign-off on the new commit, and read its result, before merging. That goes for
    coordinators too.
- **Lint as you write.** Whoever writes or changes Rust code runs
  `.claude/skills/rust-lint/scripts/lint.py` on it and fixes what it finds before calling the
  work done. Keep a finding only for a good reason, such as a false positive or an idiom
  `.claude/skills/rust-lint/lints.md` accepts, with a narrow `#[expect(.., reason = "..")]`.
- **Lint before every merge.** Whoever merges Rust code into `main` runs
  `.claude/skills/rust-lint/scripts/lint.py --base <commit the branch left main at>` on the
  exact commit being merged, and reads the result. A review that "runs rust-lint too" doesn't
  replace this. It runs clippy, our own Dylint lints (`lints/`) and rustfmt over the branch's
  changed lines, on the host and the plugins.
  - Baseline clippy (defaults plus the `[lints]` tables) and rustfmt: fix every finding.
  - Our own lints and the review tier: fix each finding, or keep it with a narrow
    `#[expect(.., reason = "..")]`. `.claude/skills/rust-lint/lints.md` says which are
    accepted idioms here.
  - If it says Dylint was skipped (no `cargo-dylint`), the lint hasn't run: install it or
    stop. Put the final count in the history entry.
  - **Why:** on 2026-12-08 a full run found 12 baseline warnings on `main`, 10 of them from
    that week, and three new blocking calls on the main thread. Reviews were trusted to run
    the lint, and nobody checked that they had.
- **Sandboxed shells.** A command that fails with a sandbox or permission error has told you
  nothing: rerun it outside the sandbox before reporting a result. Git writes from a worktree
  (`git worktree add`, `git merge-tree` included), cargo, gradle, `rg`, adb, `hal` on a test
  instance's socket and launching the app usually need that, so ask for it on the first call
  rather than retrying. A test that fails only inside the sandbox isn't
  a flake: rerun it outside before calling it one. Antigravity threads get their repository's
  git directories added to agy's sandbox, so git works there; `gh` still doesn't.

## The repo is public: nothing private goes in

Everything committed is published: code, tests and fixtures, `docs/history/`, screenshots and
commit messages, and so is every GitHub issue, comment and attachment. History can't be taken back. The user works
on other projects in this same app, so private material is always close at hand. Keep it out.

- **Never commit** any of these, in code, comments, tests, issues, notes or messages:
  - Other projects: the names of employers, clients or the user's other projects, their repo
    names, PR or issue numbers, URLs, internal tools and workspaces, or anything about how
    they work (architecture, script and function names, pipelines).
  - The user's machines and network: computer and host names (including the forms in log and
    crash-report file names), phone and device names, real IP addresses, tailnet names,
    serials.
  - People: names other than the git author's, and email addresses. The repo's git config
    sets the commit email to the GitHub noreply address; don't override it.
  - Secrets: keys, tokens, pairing secrets, signing material, `.env` files.
- **Make examples up,** even when real work inspired them. Use `example-org/example-app` and
  made-up PR numbers, "Ada's MacBook Pro", `/Users/me`, `192.168.1.x`, or `10.0.2.2` for the
  emulator. A test built from real model output (a diagram, a transcript, a recorded
  response) gets new labels and a new domain before it's committed; renaming identifiers
  isn't enough if the shape still describes someone's system.
- **Notes and issues describe, they don't name.** Write "checked on a large real PR (204
  files)", not which PR in which repo. Don't paste thread titles, transcripts or paths from
  other projects.
- **Screenshots come from test instances with demo data,** never the user's own window or
  data dir. Before attaching one, look at every visible thread title, project name and path.
- **Check before you commit:** read `git diff --cached` for the above. If something private
  has already landed on `main`, stop and tell the user before pushing more: removing it
  means rewriting history.

## Vague feature requests: ask first

When the user asks for a feature in a sentence or two and it could be built more than one way,
question them before writing code. Ask about where it appears (which screen, panel or row),
how it's reached (click, keys), what it replaces and what it leaves alone. Use
`AskUserQuestion` and offer concrete options, with a sketch or screenshot when that's clearer.
A wrong guess costs a build, a merge and a revert. A question costs one turn. Skip this only
when there's one obvious reading.

**Settle the product before the technology.** For a new feature, ask about the product
first, not the implementation:

- who uses it, and in which situation;
- the steps from start to finish;
- what they see and do on each screen and device;
- what happens the next time (reusing, changing or removing what they made);
- what it must not do;
- what "done" looks like.

Then describe the main scenario back to the user in their own words, and have them confirm
it. Only then ask about storage, protocols or security trade-offs, or offer a design
challenge. Don't fill gaps in the scenario yourself: a step you assumed and built into the
design is a wrong guess too. **Why:** on 2026-12-07 a secrets feature went to design review
built around a phone → Mac → server relay the user never asked for. The user pairs the phone
directly with the server. Every question asked had been technical: storage, leak guards,
scope.

Asking is for features, not for everything:

- **Bug fixes cover the siblings.** If the same bug is in similar components (every dropdown,
  every pane), fix them all without asking.
- **Making something generic:** the existing implementation is the spec. Extend it to the other
  providers or plugins rather than redesigning it.
- **Ask everything in one go,** not one question per turn.
- **A question isn't an order.** When the user asks why or whether, answer, and change nothing
  until they ask for it.

## Plans: GitHub Issues

Work for later lives in the repo's GitHub issues (hali-hq/halicarnassus), so any thread can pick
it up. Go through the app, not `gh issue`: `hal call github-pr issue-…` checks every write
(right repository, no private terms) before anything is sent, and works where `gh` can't run
(Antigravity's sandbox). `hal call github-pr help` lists the methods; Claude has them as the
`halicarnassus:github-issues` skill.

- **Reads:** `issue-list [--ready] [--label <l>]`, `issue-ready` (what to pick up, in order) and
  `issue-show <n>`. Ids from the retired `.tasks/` tracker (`T-k3f9`) still work in
  `issue-show`; `docs/tasks-to-issues.md` maps them all.
- **Every write takes an operation id** you make up for that one request: `--op <id>` (3 to 64
  letters, digits, dots, dashes or underscores, like `fix-sidebar-k3f9`). The same id with the
  same request never writes twice; after a failure, or for a different request, use a new one.
  Read the result before moving on: `hal call` waits for it, else
  `hal call github-pr issue-result <id>`. An `unknown` result is never retried: ask for the
  result again, which checks GitHub, before writing anything again.
- **Writes go only to the configured repository,** from its own checkout: each clone opts in
  once with `git config hal.issues-repo hali-hq/halicarnassus`. Without it every write is
  refused.
- **The private-terms check runs first.** Every title, body, comment, label, file name and URL
  is checked against `.git/hooks/private-terms.txt`; a match (or a missing list) refuses the
  write and names the field, never the term. Rewrite the text; don't work around it. The
  public-repo rules above apply to issues as much as to commits.
- **Fields are labels:** `priority: urgent|high|medium|low`, `size: xs|s|m|l|xl`, `backlog`
  (an idea, not wanted yet) and `in progress` (a thread holds a claim). Blockers are GitHub's
  issue dependencies (`--blocked-by <n>`).

How to use it:

- **Asked to do it now:** just do it. Don't file an issue. Log it in history once it lands.
- **Mentioned for later** (a fix, feature or idea that isn't the current task): file it the
  moment it comes up with `issue-create "<title>" --body "…" --op <id>`, adding
  `--status backlog` for an idea that isn't wanted yet. There's nothing to commit: every
  worktree and thread sees it at once.
- **Not clear whether to file:** ask the user rather than guessing.
- **Starting an issue:** `issue-show` it, then `issue-claim <n> --op <id>`, and read the
  result. Claims are per thread and kept by the app; a claim another thread holds is refused
  and names it: ask the user before taking it over. `issue-unclaim` if you stop partway.
- **Ready work:** `issue-ready` lists open issues that aren't `backlog`, aren't claimed and
  have no open blockers, most urgent first. Take the first.
- **Finishing:** `issue-close <n> "<what changed and where>" --op <id>`. From a worktree
  branch that only records it as finished there; the issue stays open until the branch is on
  `main`. After the squash-merge, close it from the main checkout with
  `issue-close <n> --op <new id>` (coordinators do this for their workers' branches). Write
  it up in today's history file too. A coordinator can record its worker's issue from the
  worker's worktree although the worker holds the claim, or give the comment in the close
  from the main checkout; it never needs the worker to unclaim.
- **Screenshots** go on an issue with `issue-comment <n> "<text>" --file <png> --op <id>`;
  nothing is committed.

## History: `docs/history/`

- **One file per day:** `docs/history/YYYY-MM-DD.md`, using the local date. Create it the first
  time you write to it that day.
- **What to log:** an entry for every change that lands and every decision made, with the
  reason. A rejected approach counts as a decision. Entries are short: a `###` heading, then
  what changed or was decided, why, and where (files, commits, branches). Never rewrite an
  earlier entry. If things changed, add a new one that says so. Append with an edit; never
  write the whole file back, since other threads' entries may be in it uncommitted.
  `.gitattributes` merges these files as a union, so parallel appends merge without conflicts.
- **Closing a day:** before your first history entry on a new day, check earlier day files for
  a `## Summary`. Any file without one gets a 3–6 line summary at the top, plus a one-line entry
  in `docs/history/README.md`. That index is the place to look things up first; open a day file
  only for detail.

## Parallel work

The user usually has several threads working on this repo at once.

- **See what others are doing** before touching host code (`src/`, the WIT, the SDK):
  - `git worktree list`
  - `git -C <worktree> status`
  - the app's thread list and thread show commands for live status and recent items. For SQL,
    use `hal query`, or a consistent offline copy of `conversations.sqlite` including any
    outstanding WAL. Read `hal query --help` before your first query: it lists the tables and
    columns, and guessed columns are the commonest `hal` error. `thread_stats` has title, cwd
    and archived (`threads` has no `title`), and they join on `thread_stats.id = threads.id =
    items.thread_id` (there is no `thread_stats.thread_id`). `items` holds transcript entries
    ordered by position; their text is in the `payload` JSON, under `kind.User`,
    `kind.Assistant` or `kind.Tool`.
- **The main checkout is shared.** Other threads' uncommitted edits sit in the same files.
  Stage only your own changes (explicit paths or `git add -p`, never `git add -A`) and read
  `git diff --cached` before committing. Before squash-merging, check `git status` on `main` is
  clean; if a merge can't be finished, `git merge --abort` rather than leaving `main` conflicted.
  Never copy files from a worktree into `main`: merge the branch again.
- **Do non-trivial or host-side work in a new worktree.** Wait for overlapping work to land
  first when the user asks you to.
- **Docs edits in worktrees:** issues and history files get edited on several branches,
  so only append or edit your own entries. When merging, keep both sides.
- **Start from current `main`.** `.claude/settings.json` makes new worktrees branch from the
  local HEAD (Claude Code's default is `origin/main`, which lags: it isn't pushed often). In an
  older worktree, `git merge --ff-only main` before you change anything, and never run
  `cargo fmt` on a base without `rustfmt.toml`.
- **Handing work to worker threads** (`hal thread new --worktree`):
  - Start every subthread with `--background`, builders and reviewers alike, unless the user
    asks otherwise. They report back to you all the same, and needs-input prompts still alert,
    but they don't open tabs in the user's pane or leave badges. One started in the foreground
    can be moved later with `hal thread background <id>` (the sidebar's "Move to background"),
    with the user's OK: it mutes its alerts and badges, but a tab it already opened stays.
  - File the issues first, so each brief can name its issue.
  - Have every worker's branch reviewed by an agent that didn't write it, as "Coordinating
    workers and reviewers" below describes, and merge only once the review signs off.
  - Workers and reviewers send results, questions, blockers, findings and sign-offs, not
    progress-only notes ("still reading…"): each message costs the receiver a turn. On a task
    that runs long, one short progress note about every 10 minutes is fine.
  - Workers and reviewers send reports, findings and sign-offs with a plain `hal thread send
    <thread>`, never `--queue`: it steers the receiver's running turn, so a thread that waits
    on background tasks still gets it. While the receiver waits on a prompt to the user, the
    app holds the message and sends it once the user answers. "Sent" means the app took the
    message; a reply from the receiver shows it was read. Check a quiet worker's thread file
    before assuming it's still busy.
  - Coordinator to worker: anything that changes what the worker is doing goes as a plain
    `hal thread send` too. Use `--queue` only for FYIs the receiver shouldn't act on mid-turn:
    it waits for the turn to end, and a queued message can't be taken back, so it arrives even
    after plans change.
  - Start a fresh worker for a new task once a worker's context is mostly full. `hal thread
    show <id>` says how full it is and how often it has compacted (`thread list` has the
    percentage).
  - When a worker is told to merge another branch, the coordinator names the commit, and the
    worker merges that commit, not whatever the branch pointed at earlier. Report commit ids
    from `git rev-parse`, never from memory.
  - Before merging, see what conflicts with `git merge-tree --write-tree main <branch>` (and
    stop if it does: don't chain the merge after it). Any `CONFLICT` line in its output means
    it conflicts. Land the branch with `git merge --squash`, not by applying its diff. After merging branches that touched the
    same crate, run that workspace's tests again: tests can disagree when git merges cleanly.

### Coordinating workers and reviewers

For work bigger than one thread, a coordinating thread plans, delegates, triages findings and
merges. It doesn't write the code or review it itself. These roles do the work, each its own
thread:

| Role | `--model`, `--effort` | Job |
|---|---|---|
| Builder | `hal.claude:claude-opus-5-5`, `medium` | Writes all the code, UI included |
| Code reviewer | `hal.claude:claude-opus-5-5`, `high` | Correctness, quality, performance (`rust-review` for Rust); signs off |
| Visual reviewer | `hal.antigravity:gemini-4-neon`, `high` | Runs the change and judges how it looks; signs off on screens |
| Design challenger | `hal.codex:gpt-6.2-astra`, `high` | Attacks an architectural design before it's built; only when the user agrees |

These ids go stale as providers ship new models. `hal models` lists the ids and effort levels
`--model` takes right now: run it before starting a thread rather than guessing, and pick the
current model of the same family if one here is gone.

- **Architectural decisions get a challenge offer.** Before building a new subsystem, a change
  to a contract (the WIT, the remote protocol, persisted formats) or anything else that's
  costly to undo, write the design down and offer the user an adversarial review of it by the
  design challenger. Don't start one unasked: propose it, say what it would look at, and let
  the user decide. Its brief asks it to find what breaks, what's missing and what a simpler
  design would be; the findings go back into the design before the builder starts.
- **Stages and briefs.** Split the feature into stage issues, each later one blocked by the
  one before (`--blocked-by <n>`), and file them first. Give each builder a brief in `/tmp` that stands on its own: what's merged, what
  to read, the scope, the files it must not touch, how to test and how to report.
- **Parallel stages** own separate files. Where they meet, one leaves a single hook (a view or
  function in its own file) for the other to fill. Each builder gets its own test resources:
  data dir, simulator or emulator device, and ports.
- **Reviews.** Every change gets a code reviewer (started by the coordinator on the builder's
  worktree with `--background`), and anything visible gets a visual reviewer (a separate
  `--background` thread; reviewers never edit the branch).
  - For visible changes, the **builder** starts its assigned test instance, emulator or
    simulator and any demo/fake host once, installs its build, and spawns its own visual
    reviewer subthread pointed at that live device and port. It keeps the device and host
    running across fix rounds so incremental reinstalls and re-checks take seconds instead of
    rebooting, and tears them down once the visual reviewer signs off (with a timeout backstop
    such as `HAL_EXIT_AFTER=1800` so nothing leaks).
  - When the builder makes its first clean commit, it sends the commit id to the coordinator so
    code review starts in parallel while visual review runs on the live device.
  - Findings are ranked must fix, should fix and nit, each with a concrete failure. Visual
    findings name the screen and element, include a screenshot and say what it should be (a
    value, a theme token, the Mac or Android screen to match), so the builder can act on them
    without seeing the screen.
- **The visual reviewer checks** light and dark, the smallest screen and the largest text size,
  overflow and empty states, the platform's idioms, accessibility (labels, 44 pt touch
  targets), and parity with the Mac app and the other phone app.
- **Fix loop.** The builder fixes visual findings on the live device and sends each fix commit
  back to the same visual reviewer (re-reviews cover only the new commits). Once visual review
  signs off, the builder shuts down its test device and reports the commit id, visual sign-off
  and screenshot paths to the coordinator. The coordinator routes code-review findings the same
  way (and re-runs visual review if a code fix changes anything visible). Cap at two fix rounds
  before escalating to the user. Merge only once each reviewer has signed off on the exact
  commit you merge.
- **Show the user the screenshots as soon as they arrive, and ask whether they approve them**
  (see "Show visible changes before merging them"), so their answer doesn't hold up the merge.
- **New screens** (not ports of an existing one) can start with a short design note from the
  visual reviewer, so its review checks the build against something agreed. A design pass
  works the same way: the visual reviewer audits and writes findings, the builder fixes them,
  the visual reviewer checks the result.
- **Merge order can change.** If a later stage is ready first, merge it, then have the other
  builder merge `main` at a named commit and do the wiring between them. The reviewer who
  knows the landed stage reviews that merge.

## Performance

The app is meant to be light. Idle, it should use close to no CPU, and it should redraw only
what changed. It should stay smooth on a 5K display at 120 Hz. There a frame has 8 ms and covers
far more of the window than on a laptop, and input waits on the main thread behind drawing.
So waste turns into lag, not just into heat.

- **Nothing redraws at frame rate when nothing changes.** Don't animate with
  `with_animation`, `request_animation_frame` or a per-frame timer. Each one rebuilds the
  window on every refresh for as long as it's on screen. Use a GPU scene animation
  (`svg().with_timed_transformation(..).with_max_fps(..)`, as `ui::spinner()` does).
- **Invalidate narrowly.** Notify the entity that changed, not a parent. Keep
  `refresh_windows` for changes that really are global. Don't bump the render epoch or
  broadcast a host event for a change nothing draws. Batch streams to one update per frame
  at most.
- **Keep render cheap and slow work off the main thread** (see the review skill's
  `project.md`). That includes file reads and writes on every event or plugin call:
  after the Mac wakes, its security checks can make each one slow, and the window froze
  for a minute that way once. Reviews keep finding the same calls: `canonicalize`,
  `metadata`, git lookups, `fsync`, `remove_file` and joining a thread, inside `render`,
  `cx.update` or a host call. Look for them in your diff before reporting.
  In a plugin, slow work goes in a worker (`hal_sdk::worker`).
  Use one when the main thread would wait on I/O, or when the answer is much smaller than
  the work, not to reshape data the plugin must decode again. Measure with
  `HAL_SLOW_CALLS=<ms>` on a release build first.
- **Don't poll for what the app can hear about.** A thread waking on a tick, a view checking
  every half second or a plugin timer re-reading state all wake the app while nothing
  changes. Files and folders: the app's watcher (`src/watcher.rs`). Another thread's work: a
  condvar or channel it signals. Plugins: a host event (a new event case is fine). A timer is
  for time shown on screen (a countdown, "3 min ago"), a settle or debounce, or a bounded
  retry. Arm it from `render`, so it stops when nothing draws.
- **Plugins mustn't answer their own echo.** An effect that causes an event the same
  plugin (or another) answers with that effect again loops without the window getting a
  turn. The host breaks it up and logs "host events in one pass, a loop?"; treat that
  line as a bug.
- **Measure when you touch rendering or invalidation.** That covers render code, `notify`,
  `refresh`, timers, animations, the epoch and broadcasts, in the host or in a plugin.
  Count draws and sample the main thread before and after, on a test instance, and put
  the numbers in the history entry. A covered window draws nothing, so counting draws
  needs `HAL_FLOAT=1`, which puts the window in front of the user's work: ask the user
  first, and keep it brief. A window in the background measures only what you drive (input,
  or the frames `HAL_PUMP_FRAMES=1` plays before a screenshot); its idle numbers mean nothing.
  - **With the panel you changed on screen,** and the ones it affects: a loop shows only
    while its view draws. The viewer rendered itself 30 times a second for as long as a
    file was open, unnoticed until someone measured with one.
  - **Build the "before" first.** Editing while it builds leaks your changes into it. Once
    you've started, build the base from a clean copy (`git archive <base> | tar -x -C
    /tmp/<name>`, with its own `CARGO_TARGET_DIR`), and give it its own data dir: plugins
    rebuilt against a changed WIT won't load in the old host.
  `.claude/skills/rust-review/gpui-performance.md` explains how GPUI frames work, how to
  measure, and what reviews flag.

## Testing changes

- **Test the failure paths, not only the happy ones.** For each action a change adds, test
  what happens when it fails or can't apply: git refusing, a folder or process that's gone,
  a target that's missing by the time it's used, the option not being offered. Check that
  the user sees why, that nothing is lost (a waiting message, unsaved input) and that they
  can still recover. Briefs list these cases next to the happy path, and reviews flag a
  change whose tests only cover success. **Why:** on 2026-12-08 the first round of #519
  (resume a thread whose worktree was removed) tested only its two buttons succeeding; a
  failed recreate left the user without the buttons, which only came out by asking.
- **Flaky tests: prove the fix with a forced repro, not with load.** Find the race first,
  then make it happen on purpose (a delay or a held reply put in the code or the fake host for
  a while) and show the old test failing and the fixed one passing with it. That takes
  minutes. Load runs come after, at moderate load only (a few CPU hogs, or two or three
  parallel test processes): at extreme load unrelated steps fail and the runs prove nothing.
  Rerun only the affected test classes, not the whole suite. **Why:** on 2026-12-10 #629 took
  two hours, 111 minutes of them waiting on simulator runs. 42 were at load 80-190, where other
  steps failed and every run had to be done again; the forced repro showed the bug and the fix
  in 12.
- **Plugins:** `hal build <id>` builds and hot-swaps the plugin into the running app.
- **Test instances stay behind the user's work.** Launch one only when a change can't be
  checked any other way: unit tests first, and for plugin-only work, tests and `hal build`.
  When you do, launch it with `HAL_BACKGROUND=1`: its window opens behind every other
  window and never takes the keyboard. `hal screenshot`, `hal ui`, `click`, `keys` and
  `mouse` still work on it. Never open one in front (no `HAL_FLOAT`, no plain launch)
  unless the user agrees; a window popping up over their work is disruptive.
- **Host changes:** test them on a separate instance first. Build the worktree and launch it
  with `HAL_DATA_DIR=/tmp/<name> HAL_BACKGROUND=1`, which gets its own data and its own `hal` socket. Reach it
  with the CLI, `HAL_DATA_DIR=/tmp/<name> "$HAL_CLI" …` in Bash (the tool only reaches the app
  you run in), which wins over the `HAL_SOCKET` your thread inherits from that app. The other `HAL_*` test hooks are documented at the top of
  `src/dev.rs`; `HAL_RESTART_AT` tests restarting in place.
- **Setting up a test instance:**
  - A worktree's own `./target/debug/halicarnassus` loads that worktree's `plugins/`, so it's
    how you try a branch's plugins too. The installed app (and `hal build`) builds from the
    main checkout. Don't copy wasm or sources into a data dir, and don't merge just to test.
  - Start it as a background command with its output in a log, not as a blocking one, and
    wait until `whoami` answers on its data dir (not until a socket file appears).
  - `HAL_GRANT_ALL=1` skips capability prompts and `HAL_SKIP_ONBOARDING=1` skips the welcome
    screen a fresh data dir opens on. A folder passed as the argument opens as a project with
    a thread, so the composer is up: `HAL_DATA_DIR=/tmp/<name> HAL_BACKGROUND=1
    HAL_SKIP_ONBOARDING=1 ./target/debug/halicarnassus /tmp/<name>/project`. Don't hand-write
    plugin data, `index.json` or sqlite rows for this.
  - To seed real conversations, clone the database and its WAL together into a fresh folder,
    then check the copy: `cp -c <data>/conversations.sqlite <data>/conversations.sqlite-wal
    /tmp/<name>/` and `sqlite3 /tmp/<name>/conversations.sqlite 'pragma quick_check'`. The
    running app keeps the file locked, so `sqlite3 ".backup"` fails with "database is locked".
- **Tests and scratch scripts never touch the real data dir.** Before calling a helper from a
  test, check whether it saves anything. A test once overwrote the user's `ui.json` and lost
  their plugin grants.
- **Show visible changes before merging them.** Screenshot the panel you changed (including
  its overflow case, like a list that now has to scroll) and show it in the conversation with
  `hal call preview show <png>`, not as a path. Always say what it is: `--title` for the set
  and a `--caption` before each picture saying what changed and what to look at
  (`hal call preview show --title "Tab bar fix" --caption "6 tabs, dark: check the overflow
  fade" a.png --caption "Empty pane, light" b.png`). Reading the PNG yourself shows it to you, not
  the user.
  - **Showing isn't approval.** A visible change merges only after the user says in words
    that they're happy with it. Right after `preview show`, ask with AskUserQuestion (or a
    plain question where that tool isn't available), naming the screenshots and the change.
  - **What doesn't count:** opening the preview, silence, a reply about something else, a
    reviewer's sign-off, or the user approving an earlier round. Each round that changes what's
    visible needs its own answer, including fix rounds after the user tried it.
  - **Workers' screenshots** go to the coordinator, which shows them and asks (the app tells a
    background worker this). Before telling the user how to try something,
  run that exact path yourself. A new pane or command needs search keywords, so ⌘K finds it.
- **Clean up after yourself.** Remove the `/tmp` copies, target dirs, data dirs and app copies
  you made. Scratch files go in `/tmp`, never in the checkout.
- **Keep `main` clean.** If lint, a build warning or a flaky test shows up that isn't yours,
  fix it when it's tiny, otherwise file an issue. Don't re-check it and step around it.
- **Shut test instances down when you're done** with them, before you report back. The user
  shouldn't find leftover windows. Also stop the old one before relaunching after a
  rebuild: a leftover instance on the same data dir keeps the socket, so `hal` keeps talking
  to the old build.
  - Get its pid from `HAL_DATA_DIR=/tmp/<name> "$HAL_CLI" whoami` (check that the app path and data
    dir are yours), then `kill <pid>`. Or note `$!` when you launch it.
  - Don't `pkill -f` on the worktree path. The command line is only
    `./target/debug/halicarnassus`, so the pattern matches nothing and the instance lives on.
  - Kill only instances you started; other threads' test copies aren't yours to stop.
  - As a backstop, launch with `HAL_EXIT_AFTER=<seconds>` (say 1800), so one you forget
    still quits on its own.
- **Updating the app you're running in (the main instance):** never quit, kill or relaunch
  it; other threads run in it. Restarting it in place is fine: to put a host change live,
  rebuild with `scripts/bundle.sh`, then run `hal restart`. You don't need to ask first. The app restarts in place on the new build. Every conversation keeps
  running, turns in progress included (yours too), and so do terminals. Run `hal whoami` first
  to check which instance you're talking to.
- **Plugin changes need no restart.** Publishing one (`hal build <id>`) rebuilds it from the
  tree the app runs from (the main checkout, for the installed app) and hot-swaps it.
  `hal whoami`'s `host:` line says whether the host is behind that tree, and so whether a
  rebuild and restart would change anything.
- **Installing on the user's phone:** always run `mobile/android/install-phone.sh`, outside
  the sandbox. It builds the debug APK, finds the phone over wireless debugging, installs it
  and opens the app. Don't call adb on the phone yourself: the default adb server can't reach
  it ("No route to host"). `--find` only checks that the phone is reachable, and an `ip:port`
  argument skips the search. If it finds no phone, ask the user to turn on Wireless debugging.

## Repo facts

- Check `hal help` or `hal <cmd> --help` before a subcommand or flag you haven't used.
  `hal models` lists the model ids (`<provider>:<model>`) and effort levels `hal thread new`
  takes; don't guess them or dig them out with `hal query`. Built-in plugin ids are
  `hal.<name>`. Project plugins (a project's `.halicarnassus/plugins/`) take
  its prefix (`<project>.<name>`), and `hal status` lists them all. Every plugin answers
  `hal call <id> help` with its methods (its skills' text, when it gives no answer of its own).
- Plugin crates are named after their folder (`-p conversation`). The host has no lib target:
  `cargo test --bin halicarnassus`.
- `plugins/sdk/src/bindings.rs` is generated. On a conflict, resolve the WIT and regenerate it
  (`cargo run --manifest-path plugins/sdk/gen/Cargo.toml`); don't merge it by hand.

## "Merge and install"

When the user says **merge and install**, do all of these. You don't need to wait for those
words: once work is finished and tested, go through these steps yourself, install included.
Restarting in place keeps every conversation and terminal running, so it needs no permission.

1. Get the Rust changes reviewed by another agent (see "Rust reviews are done by another
   agent"). Fix the "must fix" and "should fix" findings, or
   tell the user why one stays, then run the tests again, and have the reviewer check the
   fixes before you merge. Sloppy code shouldn't reach `main`.
   While the work is still on its branch and changing, the review can wait. If the change is
   visible, the user has approved its screenshots in words in this thread, for the exact
   round you merge. Showing them with `hal call preview show` isn't approval, and neither is a
   worker reading its own PNGs (see "Show visible changes before merging them").
   Then run the lint yourself on the commit you'll merge, and fix what it finds (see "Lint
   before every merge").
2. Format with `cargo fmt` at the root and `cargo fmt --all` in `plugins/`. Append today's history
   entry and commit it alongside the code and tests on the branch so they land together.
   `issue-close` the issue from the branch with a comment describing the change; it's closed
   for real after step 3 (see "Plans: GitHub Issues").
3. **Squash-merge each finished branch into one commit on main.** From the main checkout,
   run `git merge --squash <branch>`, inspect the staged diff, then `git commit` with a
   message describing the completed change. Never `git merge --no-ff`: `main` gets one
   commit per branch. A Claude Code session in a worktree can use
   `ExitWorktree` with `keep` to return to the main checkout for this step.
   Then close the branch's issues from the main checkout (`hal call github-pr issue-close <n>
   --op <new id>`), which posts the comment recorded on the branch.
4. Push immediately with `git push origin main`. If the remote advanced, fetch it, rebase
   the unpublished squash commit onto `origin/main`, and verify the result before pushing.
   Keep published history intact.
   After a push that changes something users notice, update the release summary (see
   "Releases").
5. Run `scripts/install.sh`. If only plugins changed, it publishes the built-ins with
   unpublished changes (`hal build`, which hot-swaps them) and stops: no restart. If the
   host changed (`hal whoami`'s `host:` line says "behind"), it builds the bundle and puts it
   in `/Applications`, where Spotlight finds it. If the app is running (from `/Applications`
   or `target/release`), it swaps the bundle and restarts that app in place, so every
   conversation keeps running. `--rebuild` installs even when nothing host-side changed. Never
   quit the app yourself: other threads may be running in it. Run it from the main checkout on
   `main`, after merging; it refuses from a worktree or another branch, because the installed
   app keeps building plugins from the tree it came from.
6. Stop the test instances you started, and the emulators, simulators and VMs you booted.
   Coordinators also clean up after their workers once a branch is merged: archive its
   finished subthreads (builder and reviewers, `hal thread archive <id>`), check that their
   test devices are stopped, and remove their worktrees as below. **Why:** on 2026-12-07 to 10
   the user asked for this cleanup again and again, and leftover emulators and VMs slowed the
   Mac down. Before removing a merged worktree, check whether any
   active (not archived) thread still uses it. Use `hal query` on `threads` joined to
   `thread_stats` (`threads` has `id` and `metadata`; `thread_stats` has the title and
   `archived`): among threads with `archived = 0`, check both
   `json_extract(metadata,'$.cwd')` and `json_extract(metadata,'$.work_dir')` for the
   worktree's absolute path or a directory beneath it. Also keep the worktree if the current
   session is running there. An idle thread can resume later in the same folder. Archived
   threads don't count: their worktrees can be removed. Keep the checkout and branch while an
   active thread depends on them or if you cannot verify the paths. Once unused, verify the
   branch tip is the one you squash-merged before removing its worktree and deleting the
   branch. Git's ancestry check cannot recognize a squash merge, so use `git branch -D <branch>`
   only after verifying that tip landed in full.

"Merge" on its own means all of these steps, install included. Skip the install only when the
user says so.

## Releases

`CONTRIBUTOR.md`'s "Releases and updates" explains how releases are built.

- **The summary is ours to keep up.** Each push to `main` regenerates the "Next release"
  draft's list of changes on GitHub, but its summary is written by hand. After pushing
  something users would notice, wait for the "Release notes" workflow, then read the draft
  (`scripts/release-notes.sh show`). Rewrite the summary to cover everything since the last
  release: an opening paragraph, then a bullet for each change worth knowing about, in
  terms of what someone using the app sees, not commit titles. Then put it back with
  `scripts/release-notes.sh set-summary <file>`. Keep the summaries other threads wrote, and
  only add to them or reword them.
- **Only the user cuts a release.** When they ask, push `main` first, then run
  `gh workflow run release.yml --ref main -f version=X.Y.Z` (the next version after the last
  `v*` tag, unless they name one). Don't push a tag yourself: the workflow builds, then tags
  the commit and publishes the draft, so a failed build leaves no tag. The version comes from
  there, so `Cargo.toml`'s doesn't need a bump. Watch the run (`gh run watch`) and report the
  release, or the failure.
