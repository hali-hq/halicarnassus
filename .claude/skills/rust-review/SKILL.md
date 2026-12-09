---
name: rust-review
description: Review the quality of Rust code in the Halicarnassus repo (host, plugin SDK, WIT contract, built-in plugins). Covers idiomatic Rust, error handling and panics, ownership and allocation, type and API design, GPUI concurrency, persisted-state compatibility, docs and tests. It checks the code against the Rust API Guidelines, Microsoft's Pragmatic Rust Guidelines and this project's conventions, and reports ranked findings. Use when asked to review, critique or audit Rust code here (a diff, branch, commit or paths), or before merging Rust changes. It's about quality; /code-review hunts correctness bugs and /simplify applies cleanups.
argument-hint: "[branch | ref | paths… | all]"
context: fork
allowed-tools: Bash(.claude/skills/rust-lint/scripts/lint.py) Bash(.claude/skills/rust-lint/scripts/lint.py *) Bash(${CLAUDE_PROJECT_DIR}/.claude/skills/rust-lint/scripts/lint.py *) Bash(git diff *) Bash(git log *) Bash(git merge-base *)
---

# Rust quality review

Review for **quality**: is this code idiomatic, robust, clear and easy to change, and does it fit
how this codebase works? Logic bugs you notice along the way count too, but the bug hunt is
`/code-review`'s job.

Target: `$ARGUMENTS`

## 1. Scope

| Argument | Review |
| --- | --- |
| (none) | the current branch vs `main`. On `main`: uncommitted changes. If there are none, say so and stop. |
| a branch or ref | `git diff $(git merge-base main <ref>)..<ref>` |
| paths | those files as they stand (an audit, not a diff review) |
| `all` | Too big for one review: it's the whole host and every built-in plugin. Stop and propose a split by area, one review per area. |

For a diff, read **whole functions** around each hunk, plus the callers of anything whose
signature or behavior changed. Reading hunks alone misses most quality problems. Skip
`plugins/sdk/src/bindings.rs` (generated).

## 2. Mechanical pass

Run the lint script on the same scope (see the `rust-lint` skill):

```sh
.claude/skills/rust-lint/scripts/lint.py [--base <ref> | --paths <paths…>]
```

The first run in a fresh worktree takes minutes, so start it in the background and read code
meanwhile. Its findings are leads. Confirm each against the code and the notes in
`.claude/skills/rust-lint/lints.md` before reporting it.

## 3. Read against the guidelines

- **[checklist.md](checklist.md):** general Rust quality, grouped by topic, with Rust API
  Guidelines (`C-*`) and Pragmatic Rust Guidelines (`M-*`) ids. Read the sections the change
  touches, not all of it.
- **[project.md](project.md):** how Halicarnassus does things: GPUI and the main thread, the
  plugin runtime and contract, persisted state, processes, logging, comments. Always read it;
  it's what a generic Rust reviewer would get wrong here.
- **[gpui-performance.md](gpui-performance.md):** what a frame costs and what makes GPUI
  redraw. Read it when the change touches rendering, `notify`/`refresh`, animations, timers,
  the render epoch, host-event broadcasts or view caching, in the host or in a plugin.
- **`unsafe`, FFI, `unsafe impl Send/Sync`, `pre_exec`, raw pointers:** if the change touches
  any of these, also run the `rust-unsafe-audit` skill on those sites.

Match the standard to the code:

- **Library standards** (API guidelines, docs on every public item, semver) apply to
  `plugins/sdk` and the WIT, which user plugins build against.
- **The host and built-in plugins** are application code, where `anyhow`, `pub(crate)`
  shortcuts and terse internals are fine.

## 4. Verify before reporting

For each candidate finding:

- **Re-read the code.** Is it real, given what the surrounding code guarantees?
- **Introduced or pre-existing?** In a diff review, findings on unchanged code go in a separate
  short section, and only if they matter.
- **Is it this repo's convention?** If the code does what the rest of the codebase does
  (`project.md`), it isn't a finding. Raise the convention itself as a separate suggestion if
  you think it's wrong.
- **Could you write the fix?** If you can't say what better looks like, drop it.

Drop anything that is pure taste. Five findings that matter beat thirty that don't.

## 5. Report

Lead with a two- or three-line verdict, then the findings, most important first:

```
### [must fix | should fix | consider] <one-line claim>
`path/to/file.rs:123`. What's wrong, and the concrete consequence (what breaks, when, for whom).
Why: <guideline id or project.md section>, if one applies.
Fix: <the specific change, with a few lines of code if that's clearer>.
```

- **must fix:** panics on reachable input, lost or corrupted user data, unsoundness, a UI freeze
  or main-thread blocking, a broken plugin contract, a swallowed error that hides a failure from
  the user.
- **should fix:** fragile or misleading code: lossy casts on external values, held locks, `_`
  arms that will swallow new variants, misleading names or comments, missing tests for tricky
  logic.
- **consider:** clearer structure, simpler types, small idioms. Give at most five.

End with **Pre-existing** (optional, short) and the **lint summary** (counts in scope, and
which lints you dismissed and why).

Don't edit code: the agent that asked for the review fixes the findings, one at a time, then
re-runs the lint script on the same scope, and `cargo test` for the host crate if host code
changed. To try a change, use a test instance you started (AGENTS.md, Testing
changes); restarting it is fine. Never restart the main instance, the app this conversation
runs in, not even with `hal restart`.
