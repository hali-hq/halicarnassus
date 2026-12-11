# Merging, installing and releasing

Read this before you merge. "Merge" and "merge and install" mean every step below, install
included; skip the install only when the user says so. Once work is finished and tested, go
through these steps yourself without waiting for those words.

## 1. Finish the branch

1. Run the tests. Format with `cargo fmt` at the root and `cargo fmt --all` in `plugins/`.
2. Run the lint on the Rust the branch changes:
   `.claude/skills/rust-lint/scripts/lint.py --base <commit the branch left main at>`.
   - Fix every baseline clippy and rustfmt finding.
   - Fix each finding from our own lints and the review tier, or keep it with a narrow
     `#[expect(.., reason = "..")]` (`.claude/skills/rust-lint/lints.md` lists accepted idioms).
   - If it says Dylint was skipped (no `cargo-dylint`), the lint hasn't run: install it or stop.
3. Append today's history entry (`docs/history/`), with the lint's final count, and commit it
   with the code and tests so they land together.
4. Record the issue as finished from the branch:
   `hal call github-pr issue-close <n> "<what changed and where>" --op <id>`. The issue stays
   open until the branch is on `main`.

## 2. Get the sign-offs

- **Rust review:** another agent reviews the branch (`AGENTS.md`, "Rust: review and lint").
  Fix every must-fix and should-fix finding; one stays only if the user agrees. After fixing,
  run the tests, formatting and lint again, and get the reviewer's sign-off on the new commit.
  The sign-off must cover the exact code you merge: any code change after it, a resolved
  conflict included, needs a new one. A history-only commit doesn't.
- **Visible changes:** the user has approved the screenshots of this exact round in words, in
  this thread (`AGENTS.md`, "Show visible changes before merging them"). A worker reading its
  own PNGs, or a reviewer's sign-off, isn't approval.
- **Lint on the merged commit:** whoever merges runs the lint from step 1 on the exact commit
  being merged and reads the result, even if the reviewer ran it.

## 3. Squash-merge

1. In the main checkout, check `git status`: nothing staged, and no uncommitted edits in the
   files the branch touches. Other threads' edits elsewhere are theirs: leave them alone.
2. Check for conflicts first: `git merge-tree --write-tree main <branch>`. Any `CONFLICT` line
   means it conflicts: stop, and don't chain the merge after it. Merge `main` into the branch,
   resolve it there, and get the reviewer's sign-off on the resolution.
3. `git merge --squash <branch>`, read `git diff --cached` (for the change and for anything
   private), then `git commit` with a message describing the completed change. `main` gets one
   commit per branch: never `git merge --no-ff`, and never apply the branch's diff by hand.
   A Claude Code session in a worktree can use `ExitWorktree` with `keep` to get back to the
   main checkout.
4. If the squash merge stops with conflicts anyway, undo it with `git reset --merge` (`git
   merge --abort` doesn't work after `--squash`: there is no `MERGE_HEAD`), check `git status`,
   and go back to step 2. Never leave `main` conflicted.
5. After merging branches that touched the same crate, run that workspace's tests again: tests
   can disagree when git merges cleanly.
6. Close the branch's issues from the main checkout:
   `hal call github-pr issue-close <n> --op <new id>`. It posts the comment recorded on the
   branch. Coordinators do this for their workers' branches.

## 4. Push

`git push origin main` right away. If the remote advanced, fetch it, rebase the unpublished
squash commit onto `origin/main`, check the result, then push. Never rewrite published history.

After a push users would notice, update the release summary (below).

## 5. Install

Run `scripts/install.sh` from the main checkout on `main` (it refuses from a worktree or
another branch, because the installed app builds plugins from the tree it came from).

- If only plugins changed, it publishes the built-ins with unpublished changes (`hal build`,
  which hot-swaps them) and stops: no restart.
- If the host changed (`hal whoami`'s `host:` line says "behind"), it builds the bundle, puts
  it in `/Applications`, and restarts the running app in place. Every conversation and
  terminal keeps running, so this needs no permission. `--rebuild` installs even when nothing
  host-side changed.
- Never quit the app yourself: other threads run in it.

## 6. Clean up

- Stop the test instances you started, and the emulators, simulators and VMs you booted.
- Coordinators also clean up after their workers: archive the branch's finished subthreads
  (`hal thread archive <id>`), check that their test devices are stopped, and remove their
  worktrees as below. Leftover emulators and VMs slow the Mac down.
- **Before removing a merged worktree,** check that no active thread still uses it. With
  `hal query`, join `threads` (`id`, `metadata`) to `thread_stats` (`id`, title, `archived`).
  Among threads with `archived = 0`, check both `json_extract(metadata,'$.cwd')` and
  `json_extract(metadata,'$.work_dir')` for the worktree's path or a folder beneath it. Keep
  the worktree if one matches (an idle thread can resume there later), if your own session
  runs there, or if you can't check. Archived threads don't count.
- Once it's unused, check that the branch tip is the commit you squash-merged, then remove the
  worktree and delete the branch with `git branch -D <branch>` (git can't see that a squashed
  branch was merged).

## Release summary

Each push to `main` regenerates the list of changes in the "Next release" draft on GitHub, but
its summary is written by hand. After a push users would notice:

1. Wait for the "Release notes" workflow, then read the draft: `scripts/release-notes.sh show`.
2. Rewrite the summary to cover everything since the last release: an opening paragraph, then
   a bullet for each change worth knowing about, in terms of what someone using the app sees,
   not commit titles. Keep the summaries other threads wrote; only add to them or reword them.
3. Put it back: `scripts/release-notes.sh set-summary <file>`.

## Cutting a release

Only the user cuts a release. When they ask:

1. Push `main`.
2. `gh workflow run release.yml --ref main -f version=X.Y.Z`: the next version after the last
   `v*` tag, unless they name one. `Cargo.toml`'s version doesn't need a bump.
3. Don't push a tag yourself: the workflow builds, then tags the commit and publishes the draft,
   so a failed build leaves no tag.
4. Watch the run (`gh run watch`) and report the release, or the failure.

`CONTRIBUTOR.md` ("Releases and updates") explains how releases are built.
