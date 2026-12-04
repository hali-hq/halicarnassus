# Moving the tracker from `.tasks/` to GitHub Issues

Status: agreed 2026-12-04, after a design challenge. Stages: service, import, cutover.

## Why

The repo is public on GitHub (hali-hq/halicarnassus). The tracker moves to its Issues, where
anyone can see and file them, and the repo-local tracker (`.tasks/` plus the Tasks plugin,
`.halicarnassus/plugins/tasks/`) goes away.

## Decisions

- **Everything migrates:** all 398 tasks, the 272 done or canceled ones as closed issues
  (`completed` and `not_planned`). T-mdkz is retitled "Show provider errors as errors and alert
  on mobile", with the original request in its body.
- **Fields become labels:** `priority: urgent|high|medium|low`, `size: xs|s|m|l|xl`, `backlog`
  (open, not wanted yet), `in progress` (shown while a thread holds it). Existing labels carry
  over. `blocked-by` becomes GitHub's native issue dependency.
- **Comments are folded into the body** as a clearly labelled history: date and author for each,
  in order, no thread titles. Posting them as comments would show them all as written by the
  maintainer today.
- **Attachments** are linked at a pinned commit
  (`https://github.com/hali-hq/halicarnassus/blob/<sha>/.tasks/files/…`), in the place the
  comment referred to them. The commit must be on GitHub before it's linked.
- **The issue UI lives in the GitHub PR plugin** (`plugins/github-pr/`), with its own issue
  model, keys and views, sharing gh execution, project discovery and auth diagnostics with PRs.
- **Agents write through Hal, not `gh`**, so each write is checked and Antigravity's sandbox
  (which can't run `gh`) can still file issues.

## Stage 1: the issue service

Flat call methods on the GitHub PR plugin, one per operation, so permission rules can tell a
read from a write (`plugins/mini-agent/src/policy.rs` only looks at the method name):
`issue-list`, `issue-show`, `issue-ready`, `issue-create`, `issue-comment`, `issue-edit`,
`issue-claim`, `issue-unclaim`, `issue-close`, `issue-reopen`. Update the mini-agent's and the
Local provider's (`plugins/local/src/tools.rs`) read-only lists and approval rules to match.

- **Confirmed results.** A call returns what GitHub confirmed (the issue number, its state) or
  the error, never "looking up". Today's PR calls (`lib.rs` `call`) start a job and return at
  once; issue calls must not: a worker would carry on after a failed create, or retry one that
  succeeded. If the plugin API can't block a call on a job, return an operation handle and a
  method that reads its result. No network work on the render path.
- **Pinned target.** Writes go only to the repository of the trusted checkout (resolved from
  the caller's working directory to the git common directory, not from which pane has focus),
  and only when that repository is the configured one. Reads may work on any repo `gh` can see.
- **Private-terms check, fail-closed.** Before any write, every outgoing field (title, body,
  comment, labels, closing comment, file names and URLs) is checked against the term list in the
  checkout's `.git/hooks/private-terms.txt`, case-insensitively. For a protected repository, a
  missing, empty or unreadable list is an error, not a pass. The error says that a private
  term matched and in which field, never the term or the matching text. This guards writes made
  through Hal only; `gh`, other clients and the website bypass it.
- **Claims are local and per thread.** Every agent writes as the same GitHub account, so an
  assignee can't say which thread holds an issue. The plugin keeps claims in its own store
  (thread id, issue number, time), makes claim and unclaim atomic per issue, and sets or clears
  the `in progress` label to match. A second claim fails and names the holder. A claim whose
  label update failed is reconciled on the next call.
- **Ready work:** open, not `backlog`, not claimed, no open blockers; a blocker that can't be
  read counts as open. Ordered by priority, then oldest first.
- **Closing waits for `main`.** `issue-close` from a worktree branch records "finished on
  branch" and leaves the issue open. It closes when the coordinator (or the thread, from the
  main checkout) closes it after the squash-merge lands, as `done` works today.
- **Views:** an Issues tab next to PRs on desktop and on the phone's project panel (list with
  label, state and ready filters; issue detail with history, blockers and claim). Cached data
  is shown as stale when `gh` fails, with the auth or network error.
- **Reads respect GitHub:** paginate, filter pull requests out of issue listings, honour
  `Retry-After` and rate-limit headers.
- **New screenshots:** `issue-comment --file <png>` commits nothing; it uploads through `gh`'s
  attachment support where available, otherwise says how to attach by hand.

## Stage 2: the import

A one-shot script, run by the coordinator, using stage 1's check for every field it sends.

1. **Dry run:** render all 398 issues (title, labels, state, body) to local files for the user to
   skim. Nothing is sent.
2. **Freeze:** threads stop writing `.tasks/` (an AGENTS.md note on `main`). Take an inventory:
   the committed tasks at a named commit, plus anything dirty, untracked or branch-only in every
   worktree and branch, plus claims from the Tasks plugin's store. Resolve every extra with its
   owner. The frozen manifest is the source.
3. **Import** in original creation order. Every body starts with a marker,
   `Migrated from T-xxxx`. Before creating an issue, and on every retry, search open *and*
   closed issues for that marker; one match is reused, more than one stops the run. Record each
   issue's number and database id. Then apply labels, close states and the 99 blocked-by edges
   (the dependency API takes the blocked issue's number in the URL and the blocker's database id
   in the body). Pace writes well under GitHub's secondary limits and back off on any
   rate-limit response.
4. **Verify:** every manifest entry maps to exactly one issue and back, contents match, every
   dependency edge exists and no extra ones. Compare the manifest with `.tasks/` again just
   before stage 3.

## Stage 3: cutover

One commit on `main`:

- Remove `.halicarnassus/plugins/tasks/` and `.tasks/` (history keeps both).
- Add `docs/tasks-to-issues.md`, generated from the verified import: every T-id and its issue.
  Saved Tasks panes and `T-xxxx` mentions resolve through it.
- Composer mentions (the Tasks plugin supplies `@task` ones), the phone project view, the
  mini-agent's attachment guidance (`plugins/mini-agent/src/files.rs`) and the Local provider's
  task commands move to the issue methods.
- AGENTS.md's tracker section and the skills are rewritten around the issue methods, keeping
  the public-repo rules. Test fixtures that only use "tasks" as an example plugin id stay.
- The WIT and the remote protocol don't change.

Test a resumed old conversation, switching projects on the phone, and each provider's way of
reaching issues.

## Revision: operation ids and waiting (2026-12-04)

A second design challenge, on letting `hal call` wait, changed stage 1's write contract:

- **Every issue write takes a caller-known operation id** (`--op <id>`), bound to the pinned
  repository, the calling thread and the exact request. The same id with the same input
  returns the existing operation and never writes again; with different input it fails.
- **Operation state is saved** in the plugin's store, so it survives hot-swaps and restarts.
- **An uncertain write is "outcome unknown"** and is never retried automatically. Creates carry
  a hidden `<!-- hal-op: <id> -->` marker in the body, so `issue-result <id>` can settle one by
  searching GitHub; other writes reconcile by reading the issue's state.
- **A started write answers `hal-pending/1 issue-result <op-id>`** on its first line, and so
  does `issue-result` while the operation runs. `hal call` waits on that line by polling the
  result method for up to about 45 s (T-c2ti; no WIT change), so agents usually get the
  confirmed result in one call. On the deadline it says how to check later.
- The import no longer waits for T-c2ti: the script reads results itself.
