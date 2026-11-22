# Working on Halicarnassus

Start with `README.md` to see how the app fits together. The `halicarnassus:ui-plugins` skill
covers plugin work. This file is about how we track work.

## Plans: `docs/planned.md`

`docs/planned.md` holds work for later, so any thread can pick it up.

- **Asked to do it now:** just do it. Don't add it to `planned.md`. Log it in history once it
  lands.
- **Mentioned for later** (a fix, feature or idea that isn't the current task): add it to
  `planned.md` the moment it comes up.
- **Not clear which:** ask the user rather than guessing.
- File it under the right section: **In progress**, **Next** or **Ideas**. Write it as a
  `###` heading followed by a few lines: what, why, and anything already decided.
- An item someone is working on says who: the thread title, plus the worktree/branch if there
  is one. Change it to In progress when you start, and back to Next if you stop partway.
- When it's finished (merged or committed to `main`), delete it from `planned.md` and write it
  up in today's history file.
- Looking for something to do? Take the first unowned item in **Next**.

## History: `docs/history/`

- **One file per day:** `docs/history/YYYY-MM-DD.md`, using the local date. Create it the first
  time you write to it that day.
- **What to log:** an entry for every change that lands and every decision made, with the
  reason. A rejected approach counts as a decision. Entries are short: a `###` heading, then
  what changed or was decided, why, and where (files, commits, branches). Never rewrite an
  earlier entry. If things changed, add a new one that says so.
- **Closing a day:** before your first history entry on a new day, check earlier day files for
  a `## Summary`. Any file without one gets a 3–6 line summary at the top, plus a one-line entry
  in `docs/history/README.md`. That index is the place to look things up first; open a day file
  only for detail.

## Parallel work

The user usually has several threads working on this repo at once.

- **See what others are doing** before touching host code (`src/`, the WIT, the SDK):
  - `git worktree list`
  - `git -C <worktree> status`
  - the thread files in `~/Library/Application Support/Halicarnassus/threads/<id>.json`, which
    hold each thread's title, cwd and items; if the last item is a `TurnEnd`, the thread is idle.
- **Do non-trivial or host-side work in a new worktree.** Wait for overlapping work to land
  first when the user asks you to.
- **Docs edits in worktrees:** `planned.md` and history files get edited on several branches,
  so only append or edit your own entries. When merging, keep both sides.

## Testing changes

- **Plugins:** `hal build <id>` builds and hot-swaps the plugin into the running app.
- **Host changes:** test them on a separate instance first. Build the worktree and launch it
  with `HAL_DATA_DIR=/tmp/<name>`, which gets its own data and its own `hal` socket. Reach it
  with `HAL_DATA_DIR=/tmp/<name> hal …`, which wins over the `HAL_SOCKET` your thread inherits
  from the app you run in. The other `HAL_*` test hooks are documented at the top of
  `src/dev.rs`; `HAL_RESTART_AT` tests restarting in place.
- **Updating the app you're running in:** never quit, kill or relaunch it; other threads run
  in it. When the user asks for a host change to go live, rebuild with `scripts/bundle.sh`,
  then run `hal restart`. The app restarts in place on the new build. Every conversation keeps
  running, turns in progress included (yours too), and so do terminals. Run `hal whoami` first
  to check which instance you're talking to.

## "Merge and install"

When the user says **merge and install**, do all of these:

1. Review the Rust changes with the `rust-review` skill (it runs `rust-lint` too), over the
   branch's diff from where it left `main`. Fix the "must fix" and "should fix" findings, or
   tell the user why one stays, then run the tests again. Sloppy code shouldn't reach `main`.
   While the work is still on its branch and changing, the review can wait.
2. Commit the work on its branch.
3. Merge it into `main` with `--no-ff`.
4. Close out the docs: take the item out of `planned.md` and log it in today's history file.
5. Run `scripts/install.sh`. It builds the bundle and puts it in `/Applications`, where
   Spotlight finds it. If the app is running (from `/Applications` or `target/release`), it
   swaps the bundle and restarts that app in place, so every conversation keeps running. Never
   quit the app yourself: other threads may be running in it. Run it from the main checkout on
   `main`, after merging; it refuses from a worktree or another branch, because the installed
   app keeps building plugins from the tree it came from.
6. Remove the worktree and delete the merged branch.

"Merge" on its own means steps 1–4 and 6.
