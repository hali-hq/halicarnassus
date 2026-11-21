# Planned

How this file works is described in `AGENTS.md`. Finished items are removed from here and
logged in `docs/history/`.

## In progress

### Drag and drop between plugins doesn't work; clicks sometimes need a second try
Reported by the user after the `panes-refs` merge (2026-11-21).
- **Who:** thread "Rework Halicarnassus's plugin interface so panes…", worktree
  `.claude/worktrees/pointer-fixes`, branch `pointer-fixes`.
- **Suspect:** elements without an explicit id are keyed by their index in the view's flat
  node list, which puts the root last. Any change in node count shifts the ids of every
  ancestor, so GPUI loses the pending press between mouse down and up. That loses the click
  and stops a drag from starting.
- **Status:** reproduced and fixed on the branch (sibling-position ids), verified with
  `hal mouse`; waiting for the user to try it and say merge.

## Next

### Use the 1-hour prompt cache for sessions
Halicarnassus starts `claude -p`, which writes the prompt cache with the 5-minute lifetime.
With `ENABLE_PROMPT_CACHING_1H=1` in the environment, the same CLI writes 1-hour entries
(tested 2026-11-21). T3 Code evidently sets it: the "How flexible are layouts?…" session used 1h
until it moved into Halicarnassus.
- **Why:** on Opus 5.5, input costs $4/MTok, cache writes 1.25× (5m) or 2× (1h), and reads
  $0.20/MTok on either; a read refreshes the timer. Each request only writes its new tokens,
  so the 1h premium is about half a cent per request at around 2k new tokens. A single 5-60
  minute break on a 220k-token conversation costs about $1.10 to re-write the expired cache.
  For a chat app, where people step away, 1h pays for itself quickly.
- **Plan:** add the variable to the environment sessions get (`crate::instance::env()`),
  probably behind a setting that is on by default. It only applies to sessions started after
  the change.
- **Related:** "Compact before the prompt cache expires", which this mostly makes unnecessary.
  The composer's cache countdown already reads the lifetime from usage. Known gap: the
  countdown runs a few seconds optimistic, because it starts at the streamed response rather
  than at the request.

### Fork from any message
Forking (⌘K "Fork thread", the sidebar's fork button) copies the whole conversation and needs the
thread idle. Forking from an earlier message would need the Claude session cut at that point:
`--fork-session` forks from the session's end. Options: resume with a cut-down session file, or
`--resume-session-at`, if the CLI grows one. Also open: showing forks nested under their
parent in the sidebar.

### Compact before the prompt cache expires (setting)
Claude's prompt cache expires 5 minutes after the last request (1 hour when the CLI uses the
long TTL). The next message after that pays to write the whole context again. A per-thread or
app setting could run `/compact` shortly before the cache expires on an idle thread, so a long
conversation stays cheap to come back to. Builds on the cache expiry the app now tracks (see
today's history). Open: whether compacting is worth it (a compact also costs a request), and
how close to expiry to do it.

### Model menu shows family aliases again ("Opus", not "Opus 5.5")
Found 2026-11-21 while testing UI driving. With the current CLI catalog each entry's display
name is just the family ("Opus", "Sonnet", "Haiku") and the version is only in its
description ("Opus 5.5 · Best for everyday…"). The composer's `family_version` parses the
display name, so `model_id` falls back to the alias: the menu lists "Opus" and picking it
sends `model:opus`. That breaks the decision that models are always named and pinned exactly.
Parse the version from the description too.

### Reorder projects and threads in the thread list
Drag projects, and threads within a project, into the order you want.
- **Today:** projects follow the app's saved order, and threads are sorted most recent first
  in `plugins/sidebar/src/lib.rs` (`sort_by_key(updated_at)`), so a manual order would fight
  that sort. Decide: manual order replaces recency, or pinned threads stay on top in your
  order and the rest stay by recency.
- **Where the order lives:** either the sidebar keeps it in its own plugin storage (no host
  change), or the host gets `move-project` / `move-thread` calls, so the order is the app's
  and other plugins (⌘K) see it too. The second is the more consistent choice.
- **Drag and drop within the sidebar** works with today's `draggable`/`drop_target` (same plugin).

### Panes and references: follow-ups
Left over from the merge of `panes-refs` (2026-11-21).
- **Check drag and drop by hand:** sidebar threads, terminal tabs and file rows onto a pane's
  center or edge. `hal` can't drive a mouse drag, so only the plugin side is unit-tested.
- **Fixed panels take focus:** `open` never replaces the sidebar, but ⌘D splits whichever
  pane was clicked last, the sidebar included.
- **Pane titles fall back to raw ids:** a terminal pane whose terminal is gone is titled
  "term-2". Show the kind and a friendlier name.
- **Unshown views are never freed:** `PluginView.slots` (`src/plugins/view.rs`) keeps every
  view a slot has mounted. Prune what a frame didn't show (older than this work).
- **One terminal can be drawn twice for a frame** right after it moves into its own pane,
  before the tabbed panel sees the new view index. Harmless so far.

### Clickable @-mentions in the composer
An @-mentioned file or thread in the composer should be a chip or link: clicking it opens the
file (or switches to the thread). The composer's text is the native `text-input`, which only
holds plain text. The composer tracks mentions itself (`mentions` in
`plugins/composer/src/lib.rs`), but the input can't style or hit-test ranges. Likely needs
the input spec to take styled, clickable spans (a WIT change), or chips drawn by the composer
outside the text. The conversation view could render mentions in sent messages as links too.

### Tiling layout follow-ups
The user tried the tiling layout (`plugins/layouts/src/tiling.rs`) and reported these. They're
next for this thread, once the Rust review skills work lands.
- **Who:** thread "How flexible are layouts?…" (not started).
- **Every tile can show anything, but it's hidden and busy.** The only way is the small
  chevron menu, which lists every thread. Ideas: open the switcher from the pane title, make
  it searchable (recent threads first, then panels), and show the picker in a newly split
  pane instead of guessing a thread.
- **⌘W closes the focused pane, after a confirmation.** Today `hal.layouts/close-pane` has no
  key, and nothing binds ⌘W. Use the app's in-app confirm card (like the capability prompt),
  not a native sheet: sheets block quitting and don't show in test screenshots. Closing only
  takes the pane away; the thread or terminal it showed keeps running. On the last pane ⌘W
  does nothing, or maybe offers to close the window. Tiling now tracks the focused pane
  (`focused` in `tiling.rs`), so this is ready to build.
- **Small layout issues** (screenshot: the top-left of the tiling layout). The grip and the
  pane title sit tight against the traffic lights. The sidebar pane's header repeats
  "Threads" above the sidebar's own content. In narrow sidebar panes the folder button
  touches the pane edge. Give the top-left header more room, and consider hiding the title
  for panels that have their own.

### Settings panel: sections, and customizable shortcuts
The ⌘, panel is the plugin manager (`plugins/plugin-manager`), and it's organised around
plugins and layouts (Claude config folder, Layout, Panels, new plugin…), which is confusing as
the app's settings. Rework it into **Settings** with sections: **Plugins**, **Layouts** (pick a
layout, open panels), **Claude** (config folder, models, defaults), and **Keybindings**.
- **Keybindings:** every shortcut should be customizable there: plugin commands, the host's
  base keys, and the composer's (send, steer, queue). Today plugin keys are only the
  manifest's defaults (`registry::rebind_keys`) and there are no user overrides. Store the
  overrides in `ui.json` and apply them in `rebind_keys`.

### `install.sh` deletes the bundle the dev app runs from
`scripts/bundle.sh` does `rm -rf target/release/Halicarnassus.app` and rebuilds it. The user's
everyday app runs from there, so installing swaps the running app's bundle out from under it.
`install.sh` only refuses while the `/Applications` copy runs. Either refuse while any instance
runs from `target/release` too, or build into a staging folder that the running app doesn't use.

### Click through a live Claude folder switch
Merged in `ba24705`, but switching from the Settings tab with threads open hasn't been
clicked through. In that path, idle threads drop their process, running turns finish first,
and models and commands are probed again. Do it once UI driving (`hal click`) exists, or by
hand.

### Move the pinned-effort change into its own commit (optional)
The composer's "no Auto effort, pin `high`" change ended up inside `a1f0d04` (the plugin
contract commit) by accident.

### A user plugin can be mistaken for a customized built-in
Plugins are matched to built-ins by crate folder name, not manifest id. The user's own
`plugins/terminal` scaffold (`user.terminal`) was treated as a customized `hal.terminal` once
that built-in shipped. It hid the built-in, and at launch the app set up merge state for it
(`plugin-bases/terminal`). Match on manifest id, or treat a differing id as a separate plugin.

### Typed capability errors
`hal.terminal` tells "waiting for approval" from "declined" by matching the host's error text.
A typed result (an error variant in the WIT) would be sturdier.

### Capabilities in the Plugins panel
`plugin-status` has no capabilities field, so the Plugins panel can't show or change approvals.
Today it's only possible through `hal grant` / `hal revoke`. Needs a WIT field plus a
`set-capability` host call.

### Clean up when a plugin is removed
There's no "plugin removed" path in the manager. Deleting a plugin's folder doesn't kill its
processes or clear its session state; only disable, reset, revoke and quit do.

### Files panel: a read-folder host function
`hal.files` builds its tree from the project index (`host::search_files` with an empty query),
since plugins can't read the disk. So gitignored files and empty folders don't show, and it
stops at 30,000 files. A host call that lists one folder (name, kind, size, modified time) would
fix all three and let the tree load folders lazily as they're opened. Needs a WIT function and
an implementation in `src/plugins/host_api.rs`. Decide whether it's limited to project folders
or needs a capability.

### Files panel: mention a file in the composer
Clicking a file in `hal.files` should insert `@path` into the composer. A plugin can only set
its own inputs (`inputs::set_text` is keyed by plugin id), so this needs a host route. Options:
a host call to insert text into the active composer, or a cross-plugin message that the composer
handles.

### File viewer follow-ups
The huge-file viewer (`src/textfiles.rs`, `src/ui/file_view.rs`, used by `hal.files`) shipped
read-only and minimal. Gaps, roughly in order of value:
- **Search:** find text and jump between matches. Do it on the host, scanning in chunks off the
  main thread with `memchr::memmem`, and report matches as line numbers. A multi-GB file can't be
  scanned in one plugin call.
- **Selection:** only a single clicked line can be copied (⌘C). Select ranges by dragging, and
  copy them.
- **Follow a growing file:** the size is fixed when the file opens, so a log being written isn't
  followed until it's reopened. Watch for growth, extend the index, and offer a "follow the end"
  mode (like `tail -f`). If the file shrinks or is replaced, reopen it.
- **Room:** a file can now open in a pane of its own (`hal.files/file`, "Open in a pane"). That
  viewer has no "Go to line" yet: the input id is plugin-wide, so two viewers would share it.
- **`hal ui` can't see it:** `src/plugins/drive.rs` lists text from plugin nodes, but a
  `file-view`'s lines are drawn natively, so tests can't read them.
- **Keys right after ⌘⇧E:** in scripted runs, keys typed within about 2 s of the toggle were
  sometimes lost, even though the filter showed focus. Check whether that also happens by hand.

## Ideas

### Cost and token tracking over time (a usage plugin)
Raised 2026-11-21 while simplifying the conversation header. The idea is a separate plugin with
graphs of how cost and tokens change over time: per thread, per project, per day or per model.
Fun extras: cache hit rate, and what the cache saved. A per-thread sparkline could also sit in
the header's session details popover.
- **Already exposed:** every `turn-end` item has that turn's cost (the host takes the
  difference of the CLI's running total), its output tokens and its duration. A plugin can
  walk `thread-items` across all threads today. Threads have `created-at`/`updated-at`.
- **Missing:**
  - **Timestamps:** items have none, so the plugin can plot cost per turn but not by time.
    Record when each turn ends.
  - **Full usage:** the per-request cache read/written figures are parsed in
    `src/claude/protocol.rs` (for the cache expiry), but nothing keeps them per turn.
  - **Per-turn model and input tokens:** not stored either.

  All of this needs host and WIT changes. Turns saved before the change won't have it.
  Claude Code's own session `.jsonl` files do have per-request usage and timestamps, but they
  have no cost, and plugins can't read the disk.
- **Drawing:** bar charts work with today's `div`s (`h`, `w_frac`). Line or area charts need
  a vector node (a polyline or path) in the WIT, which other plugins could use too.
- **Suggested first step:** start recording the turn timestamp and full usage on the host
  now, before the plugin exists, so there's history to graph when it's built.

### Adopt rustfmt and a clippy lint policy
Neither workspace is rustfmt-clean (most files would change), and there's no `[lints]` table or
`clippy.toml`. Clippy's defaults are almost clean, with 1 host warning and 2 in the plugins.
If the user wants it:
- one formatting commit per workspace, landed when no other branches are open, since it
  conflicts with everything;
- a `[workspace.lints]` table built from the `rust-lint` skill's review tier (see its
  `lints.md`), with `needless_pass_by_ref_mut` and `future_not_send` allowed for GPUI.
Until then the lint skill reports only on changed lines and never reformats whole files.

### MoonBit as a second plugin language
Asked 2026-11-21 what MoonBit would buy us. Assessment: not worth it now. The gains would be a
smaller toolchain (well under Rust's ~425 MB), smaller `.wasm` files (ours are 165–350 KB), and
builds fast enough to preview a plugin as you type. The costs: a second SDK to write and maintain
(El builder, styles, json/persist, manifest), every WIT change regenerated twice, a young language
that Claude writes far less reliably than Rust, and an extra `wasm-tools` step to make components.
The host needs no changes, so it can be added later. Worth revisiting if people who don't write
Rust start making plugins, or if live-as-you-type plugin editing becomes a feature.
