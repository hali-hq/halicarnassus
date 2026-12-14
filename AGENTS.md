# Working on Halicarnassus

`CONTRIBUTOR.md` explains how the app fits together; the `halicarnassus:ui-plugins` skill covers
plugin work. This file holds the rules that apply on every turn. Procedures live in their own
files: read the one a step names before you do that step.

| Before you… | Read |
|---|---|
| start or brief a worker or reviewer thread, or work as one | `docs/agents/coordination.md` |
| launch a test instance, an emulator or a phone build | `docs/agents/testing.md` |
| change rendering, `notify`, timers, animations, the epoch or broadcasts | `.claude/skills/rust-review/gpui-performance.md` |
| merge, install, remove a worktree, or update the release summary | `docs/agents/merging.md` |

**`hal …` means the `hal` tool** (`mcp__hal__hal` in Claude Code), with the command's words as
its `args` list. Use the CLI only where the tool can't reach: test instances, scripts and
background commands. Check `hal <cmd> --help`, `hal call <plugin> help` and `hal models` rather
than guessing commands, flags or model ids.

**Keep this file under 16 KB** (`lint.py` warns): Codex reads only its first 32 KiB and
Antigravity about 24 KB. New procedures go in `docs/agents/`, incident stories in `docs/history/`.

## Build the simplest thing that works

This rule comes first, before every other process in this file.

- **Build the plain version, then stop.** If the feature is "a record per account and a folder
  at launch", write that. Don't add state machines, handshakes, revisions, recovery screens,
  restart carry-over or provenance checks unless the user asked for them. (In #438 stage 1 a
  few-hundred-line need grew to 18,000 lines over 23 review rounds and was reverted.)
- **The threat model is small.** The user, their devices (a paired phone has its own lock),
  plugins (run at the user's risk) and agents (act for the user) are never attackers. The only
  thing to defend is the remote transport: pairing and the connection must stand up to a man in
  the middle on a local network or public Wi-Fi. An authenticated device can do anything the
  user can. So no gesture or provenance checks, no plugin-authority chains, no refusals for
  paired devices. A security review covers the remote transport only.
- **The user decides every security risk,** inside the threat model or outside it. Don't
  design around it or wave it away: tell them what could happen, how likely it is and what a
  guard would cost, and argue for one if needed. Ask with `AskUserQuestion` until they answer.
  Nothing security-related merges without their explicit answer.
- **Reviews judge correctness and simplicity.** They don't hunt rare edge cases.
- **Cap review loops.** After two fix rounds, stop and tell the user what's left and what it
  costs. Don't send round three on your own.
- **Watch the size.** Past a few hundred lines of production code (tests and docs don't count),
  stop coding and ask the user; a note in a report isn't asking. It's a point to ask, not a
  budget: never cut tests or skip a fix to fit under it.

## Every provider reads this

Threads here run on Claude Code, Codex, Antigravity and local models. Skills reach the first
three but not local models, and Claude's memory reaches only Claude, so a rule every agent must
follow goes in this file or in `docs/agents/`.

- **Hali has four providers.** Shared plugins draw the UI; providers only supply data and the
  actions they support. Don't add a provider-specific renderer for something a shared view
  already shows. When you add or fix provider support, compare it end to end with the Claude
  path, and look for Claude-only text or commands left in shared UI.
- **Answer the user in ASD-STE100 Simplified Technical English** in replies, reports, questions
  and summaries. Use short sentences (20 words at most for
  an instruction, 25 for a description), one instruction per sentence, the active voice, the
  imperative for steps, and the same word for the same thing every time. Code, commands, paths,
  identifiers, quoted text and links stay as they are. Commit messages, issues and docs keep
  their own style.
- **Keep the WIT small.** Only host primitives plugins can't build (OS, window, process, file
  and network access, thread lifecycle, cross-plugin plumbing) go in the WIT. Domain services
  (git, GitHub, tasks, providers) are plugins sharing data over `sdk::channels` and `call_plugin`.
- **Sandboxed shells.** A sandbox or permission error has told you nothing: rerun outside the
  sandbox before reporting a result. Git writes from a worktree, cargo, gradle, `rg`, adb, `hal`
  on a test instance and launching the app usually need that, so ask on the first call. A test
  that fails only inside the sandbox isn't a flake. In Antigravity, git works but `gh` doesn't.

## Rust: review and lint

- **Another agent reviews every Rust change** that reaches `main`, plugin-only commits made
  straight on `main` included. No change is too small. The reviewer follows
  `.claude/skills/rust-review/SKILL.md` over the diff from where the branch left `main`. On
  Claude Code, the `rust-review` skill runs as its own subagent; elsewhere, start a reviewer
  thread whose brief is that file. Checking your own diff, running `lint.py`, or a coordinator
  reading the diff is not the review.
- **A sign-off covers the diff the reviewer saw.** Fix every must-fix and should-fix finding;
  one stays only if the user agrees. After any later change to reviewed code (fixes,
  formatting, a resolved conflict), get the reviewer's sign-off on the new commit and read it
  before merging. That goes for coordinators too.
- **Lint as you write.** Run `.claude/skills/rust-lint/scripts/lint.py` on the Rust you change
  and fix what it finds. Keep a finding only for a good reason (a false positive, an idiom
  `lints.md` accepts), with a narrow `#[expect(.., reason = "..")]`.
- **Lint before every merge.** Whoever merges Rust into `main` runs `lint.py --base <commit the
  branch left main at>` on the exact commit being merged and reads the result. A review that
  "ran the lint too" doesn't replace this. Fix every baseline clippy and rustfmt finding. If it
  says Dylint was skipped, the lint hasn't run: install `cargo-dylint` or stop. Put the final
  count in the history entry.

## The repo is public: nothing private goes in

Every commit, fixture, history file, screenshot, issue, comment and attachment is published,
and history can't be taken back. The user's other projects are in this same app, so private
material is always close at hand. Keep it out.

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
- **Make examples up,** even when real work inspired them: `example-org/example-app`, "Ada's
  MacBook Pro", `/Users/me`, `192.168.1.x`. A test built from real model output gets new labels
  and a new domain; renamed identifiers aren't enough if the shape still describes someone's
  system.
- **Notes and issues describe, they don't name.** Write "checked on a large real PR (204
  files)", not which PR in which repo. Don't paste thread titles, transcripts or paths from
  other projects.
- **Screenshots come from test instances with demo data,** never the user's own window or
  data dir. Before attaching one, look at every visible thread title, project name and path.
- **Check before you commit:** read `git diff --cached` for the above. If something private
  has already landed on `main`, stop and tell the user before pushing more: removing it
  means rewriting history.

## Vague feature requests: ask first

When a feature request of a sentence or two could be built more than one way, ask before
writing code: with `AskUserQuestion`, concrete options, everything in one go. A wrong guess
costs a build, a merge and a revert. Skip this only when there's one obvious reading.

**Settle the product before the technology.** Ask who uses it and when, the steps from start
to finish, what they see on each screen and device, what happens the next time, what it must
not do, and what "done" looks like. Describe the main scenario back and have the user confirm
it before asking about storage, protocols or security. Don't fill gaps in the scenario yourself.

- **Bug fixes cover the siblings.** Fix the same bug in similar components without asking.
- **Making something generic:** the existing implementation is the spec.
- **A question isn't an order.** When the user asks why or whether, answer, and change nothing
  until they ask for it.

## Plans: GitHub Issues

Work for later lives in the repo's GitHub issues (hali-hq/halicarnassus). Use
`hal call github-pr issue-…`, never `gh issue`: it checks each write for the right repository
and for private terms. `hal call github-pr help` lists the methods, flags and labels.

- **Asked to do it now:** do it, without an issue. **Mentioned for later:** file it at once
  (`--status backlog` for an idea not wanted yet). **Not clear:** ask the user.
- **Starting an issue:** claim it and read the result; ask the user before taking over another
  thread's claim. Unclaim it if you stop partway.
- **A refused write:** rewrite the text; don't work around the check. Never retry an `unknown`
  result: ask for the result again first.
- **Finishing:** `issue-close` from the branch records it; close it from `main` after the merge.

## History: `docs/history/`

- **One file per day:** `docs/history/YYYY-MM-DD.md`, using the local date.
- **What to log:** every change that lands and every decision, rejected approaches included: a
  short `###` entry with what, why and where. Never rewrite an earlier entry. Append with an
  edit, never write the whole file back: other threads' entries may be in it uncommitted.
- **Closing a day:** before your first entry on a new day, give every earlier day file that has
  no `## Summary` a 3–6 line summary at the top, and a one-line entry in
  `docs/history/README.md`. That index is the place to look things up first.

## Parallel work

The user usually has several threads working on this repo at once.

- **See what others are doing** before touching host code (`src/`, the WIT, the SDK):
  `git worktree list`, `git -C <worktree> status`, `hal thread list`. Read `hal query --help`
  before your first query: guessed columns are the commonest `hal` error.
- **The main checkout is shared.** Stage only your own changes (explicit paths or `git add -p`,
  never `git add -A`) and read `git diff --cached` before committing. Never copy files from a
  worktree into `main`: merge the branch.
- **Do non-trivial or host-side work in a new worktree** from the local `main` (`git merge
  --ff-only main` in an older one). In history files, edit only your own entries and keep both
  sides when merging.
- **Subthreads start with `--background`** unless the user asks otherwise. Read
  `docs/agents/coordination.md` before you start or brief one.
- **Architectural decisions get a challenge offer.** Before building a new subsystem or changing
  a contract (the WIT, the remote protocol, persisted formats), offer the user an adversarial
  review of the written design. Start one only if they agree.

## Performance

The app is meant to be light: close to no CPU when idle, redrawing only what changed, and
smooth on a 5K display at 120 Hz, where a frame has 8 ms and input waits behind drawing.

- **Nothing redraws at frame rate when nothing changes:** no `with_animation`,
  `request_animation_frame` or per-frame timer. Use a GPU scene animation, as `ui::spinner()` does.
- **Invalidate narrowly.** Notify the entity that changed, not a parent. `refresh_windows`, the
  render epoch and host broadcasts are for global, drawn changes. Batch streams per frame.
- **No slow work on the main thread** (`render`, `cx.update`, a host call): no file I/O, git
  lookups or thread joins. In a plugin, use `hal_sdk::worker`.
- **Don't poll for what the app can hear about:** use the watcher, a channel or a host event.
  Timers are for time on screen, debounces and bounded retries, armed from `render`.
- **Plugins mustn't answer their own echo.** "host events in one pass, a loop?" is a bug.
- **Measure when you touch rendering or invalidation,** before and after, with the numbers in
  the history entry. Read "Measuring" in `.claude/skills/rust-review/gpui-performance.md` before you start editing.
  Counting draws needs `HAL_FLOAT=1`, over the user's work: ask the user first.

## Testing changes

- **Claim only what you checked.** Cite file:line for a fact about the code, or call it a guess.
  "Tested" names the commands you ran on the commit you report.
- **Test the failure paths, not only the happy ones:** git refusing, a folder or process that's
  gone, a target missing by the time it's used. Check that the user sees why, that nothing is
  lost, and that they can recover. Briefs list these cases; reviews flag success-only tests.
- **Flaky tests: prove the fix with a forced repro** (make the race happen on purpose), not
  with load.
- **Unit tests first.** For plugin-only work, tests and `hal build <id>`, which hot-swaps the
  plugin. Launch a test instance only when nothing else can check the change, and read
  `docs/agents/testing.md` first. Test instances always get `HAL_BACKGROUND=1` and their own
  `HAL_DATA_DIR=/tmp/<name>`, never open in front unless the user agrees, and are shut down
  before you report back.
- **Tests and scratch scripts never touch the real data dir.** Check whether a helper saves
  anything before calling it from a test.
- **Show visible changes before merging them.** Screenshot the panel you changed, its overflow
  case included, and show it with `hal call preview show`, with a `--title` and a `--caption`
  per picture. Then ask the user whether they approve. Only an explicit yes for this round
  counts: not opening the preview, silence, a reviewer's sign-off or an earlier round's yes.
  Workers send their screenshots to the coordinator, which shows them and asks. Later rounds
  show only screens that changed.
- **Before telling the user how to try something, run that exact path yourself.** A new pane
  or command needs search keywords, so ⌘K finds it.
- **Clean up after yourself.** Remove the copies, target dirs and data dirs you made. Scratch
  files go in `/tmp`, never in the checkout.
- **Keep `main` clean.** If lint, a build warning or a flaky test shows up that isn't yours,
  fix it when it's tiny, otherwise file an issue. Don't re-check it and step around it.
- **The app you run in:** never quit or kill it; other threads run in it. Restarting it in place
  keeps every conversation running, so do it without asking (this overrides the app's general
  rule): `scripts/install.sh` after a merge, or `scripts/bundle.sh` then `hal restart`.
- **The user's phone:** install only with `mobile/android/install-phone.sh`, outside the
  sandbox; never call adb on it yourself.

## Merging

"Merge" and "merge and install" mean every step of `docs/agents/merging.md`, install included;
skip the install only when the user says so. Once work is finished and tested, go through it
yourself without waiting for those words. Read that file before you start.

## Releases

- After a push users would notice, update the "Next release" summary (`docs/agents/merging.md`).
- Only the user cuts a release. Never push a tag yourself.

## Repo facts

- Plugin crates are named after their folder (`-p conversation`). The host has no lib target:
  `cargo test --bin halicarnassus`.
- `plugins/sdk/src/bindings.rs` is generated. On a conflict, resolve the WIT and regenerate it
  (`cargo run --manifest-path plugins/sdk/gen/Cargo.toml`); don't merge it by hand.
