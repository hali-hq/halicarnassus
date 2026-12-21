# Coordinating workers and reviewers

Read this before you start or brief a worker or reviewer thread, and when you work as one.
`AGENTS.md` has the rules that apply on every turn; this file is the procedure.

## Starting threads

- **Start every subthread with `--background`** (`hal thread new --background`), builders and
  reviewers alike, unless the user asks otherwise. They report back all the same, and
  needs-input prompts still alert, but they open no tabs in the user's pane and leave no
  badges. One started in the foreground can be moved with `hal thread background <id>`, with
  the user's OK; a tab it already opened stays.
- **File the issues first,** so each brief can name its issue.
- **Start workers by role:** `hal thread new --background --role <id>`. The app takes the
  first model on the role's list (Settings → Roles) that can be used and has allowance left,
  with its effort and account, and adds the role's prompt. The output says which model and
  why. The role comes from the roles of the project the new thread goes to; a project with
  no roles of its own uses the computer's. `hal call orchestrator roles` lists the roles of
  your thread's project. `--model` wins over the role's list; the role then adds only its
  prompt.
- **Status lines:** a worker says what it does with `hal call orchestrator status <text>`, and
  `--done <result>` when its work is done. The Run section of the coordinator's drawer
  shows it next to the worker's role, model and state; the worker's next turn clears it.
- **Allowance alerts** come to the coordinator as a message from the Orchestrator plugin when
  a bucket its run uses is low. Ask the user, then start that role's next workers with
  `--role <id> --model <the model chosen>`.
- **Start a fresh worker for a new task** once a worker's context is mostly full. `hal thread
  show <id>` says how full it is and how often it has compacted.

## Messages between threads

- **Workers and reviewers send results, questions, blockers, findings and sign-offs,** not
  progress-only notes: each message costs the receiver a turn. On a long task, one short
  progress note about every 10 minutes is fine.
- **Reports, findings and sign-offs go as a plain `hal thread send <thread>`,** never
  `--queue`: a plain send steers the receiver's running turn, so a thread waiting on
  background tasks still gets it. While the receiver waits on a prompt to the user, the app
  holds the message until the user answers. "Sent" means the app took it; a reply shows it
  was read. Look at a quiet worker with `hal thread show <id>` before assuming it's busy.
- **Coordinator to worker:** anything that changes what the worker does goes as a plain send
  too. Use `--queue` only for FYIs the receiver shouldn't act on mid-turn: it waits for the
  turn to end and can't be taken back, so it arrives even after plans change.
- **Reports say what ran.** A builder lists the test commands it ran on the reported commit,
  for every platform whose files it changed, and names a new test only after running it by
  name. A coordinator passes on what a report shows, says "the builder reports" for what it
  didn't see, and checks what the merge depends on itself.
- **Name commits by id.** When a worker is told to merge another branch, the coordinator names
  the commit and the worker merges that commit. Report ids from `git rev-parse`, never from
  memory.

## Roles

For work bigger than one thread, a coordinating thread plans, delegates, triages findings and
merges. It doesn't write the code or review it itself. Each role is its own thread: builder,
code reviewer, visual reviewer and design challenger (only when the user agrees). Their models
and prompts are the user's, in Settings → Roles, for each project or for the whole computer;
start each with `--role` (above). The role methods of `hal call orchestrator` change the
roles of the calling thread's project (its first change copies the computer's roles);
`--computer` changes the computer's. The two allowance levels are always the computer's.

**When the Orchestrator plugin is off,** `--role` fails. Start a worker by hand instead: pick
the model with `hal models` (never from memory), and give the role's job in the brief.

```sh
hal thread new --background --model <id from hal models> --effort high \
  --cwd <worktree> "Read /tmp/<brief>.md and do what it says."
```

## Design challenge

Before building a new subsystem, changing a contract (the WIT, the remote protocol, persisted
formats) or anything else that's costly to undo, write the design down and offer the user an
adversarial review by the design challenger. Don't start one unasked: say what it would look
at and let the user decide. Its brief asks what breaks, what's missing and what a simpler
design would be; the findings go back into the design before the builder starts.

## Stages and briefs

- **Split the feature into stage issues,** each later one blocked by the one before
  (`--blocked-by <n>`), and file them first.
- **Give each builder a brief in `/tmp` that stands on its own:** what's merged, what to read,
  the scope, the files it must not touch, the failure paths to test next to the happy path,
  how to test and how to report.
- **No line caps in briefs.** Pass on the size the user approved, if any. A builder that goes
  past it stops coding and tells the coordinator, which asks the user. Tests don't count, and
  nobody trims tests or skips a fix to fit.
- **Parallel stages own separate files.** Where they meet, one leaves a single hook (a view or
  function in its own file) for the other to fill. Each builder gets its own test resources:
  data dir, simulator or emulator device, and ports.

## Reviews

- **Every change gets a code reviewer,** started by the coordinator on the builder's worktree
  with `--background`. Anything visible also gets a visual reviewer, a separate background
  thread. Reviewers never edit the branch.
- **For visible changes, the builder** starts its test instance, emulator or simulator and any
  demo or fake host once, installs its build, and starts its own visual reviewer pointed at
  that live device and port. It keeps them running across fix rounds and tears them down once
  the visual reviewer signs off, with a backstop such as `HAL_EXIT_AFTER=1800`.
- **On its first clean commit,** the builder sends the commit id to the coordinator, so code
  review runs in parallel with visual review.
- **Findings are ranked** must fix, should fix and nit, each with a concrete failure. Visual
  findings name the screen and element, include a screenshot and say what it should be (a
  value, a theme token, the Mac or Android screen to match).
- **The visual reviewer checks** light and dark, the smallest screen and the largest text size,
  overflow and empty states, the platform's idioms, accessibility (labels, 44 pt touch
  targets), and parity with the Mac app and the other phone app.
- **New screens** can start with a short design note from the visual reviewer, so its review
  checks the build against something agreed.

## Fix loop

- The builder fixes visual findings on the live device and sends each fix commit to the same
  visual reviewer, which re-reviews only the new commits. Once it signs off, the builder shuts
  its test device down and reports the commit id, the sign-off and the screenshot paths.
- The coordinator routes code-review findings the same way, and re-runs visual review if a
  code fix changes anything visible.
- Cap at two fix rounds, then tell the user what's left.
- Show the user the screenshots as soon as they arrive and ask whether they approve them, so
  their answer doesn't hold up the merge.
- Show each screen once. In a later round, builders send and coordinators show only screens
  that changed since the last one the user saw, and say which earlier picture each replaces. A
  passing test or a new report is no reason to show screens again.
- Merge only once each reviewer has signed off on the exact commit you merge
  (`docs/agents/merging.md`).

## Merge order

If a later stage is ready first, merge it, then have the other builder merge `main` at a named
commit and do the wiring between them. The reviewer who knows the landed stage reviews that
merge.
