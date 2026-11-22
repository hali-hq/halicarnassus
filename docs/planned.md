# Planned

How this file works is described in `AGENTS.md`. Finished items are removed from here and
logged in `docs/history/`.

## In progress

### More Settings sections: Composer, Terminal, Files
Owner: thread "Plugin window and settings redesign", worktree `.claude/worktrees/settings-more`
(branch `settings-more`).
- **Terminal:** shell and font size (plugin only).
- **Composer:** default model, effort and permission mode for new threads, or carry over
  (today's behaviour). Stored by the host in `settings.json`, since it creates threads.
- **Files:** show ignored files; needs the read-folder host call (below).

### Files panel: a read-folder host function
`hal.files` builds its tree from the project index (`host::search_files` with an empty query),
since plugins can't read the disk. So gitignored files and empty folders don't show, and it
stops at 30,000 files. A host call that lists one folder (name, kind, size, modified time) would
fix all three and let the tree load folders lazily as they're opened. Needs a WIT function and
an implementation in `src/plugins/host_api.rs`. Decide whether it's limited to project folders
or needs a capability.
Owner: thread "Plugin window and settings redesign", worktree `.claude/worktrees/settings-more`
(branch `settings-more`).
Decided: needs the `read-files` capability.

### Task tracker plugin, and the host features it needs
Owner: thread "Local JSON Task Tracker Plugin", worktree `.claude/worktrees/tasks`, branch
`tasks`. A lightweight Linear in git that agents pick up and complete. It's also the first
plugin loaded from a project. Decided (history 2026-11-21, "Task tracker: design"):
- **Host:** project plugins from `<repo>/.halicarnassus/plugins/`, trusted per repo, scoped to
  that project by default (a manifest flag makes one app-wide); a `write-files` capability
  (atomic writes, copying files, listing a folder); a file-changed event; `hal call <plugin>
  <method> [args…]` plus a plugin `call` export, with the calling thread and cwd; skills
  declared in plugin manifests, written into the session-only Claude plugin; `new-thread`
  returns the new thread's id; a window screenshot host call.
- **Plugin** (`.halicarnassus/plugins/tasks`, app-wide): one file per issue,
  `.tasks/T-xxxx.json` (random base-36 IDs); fields id, title, markdown description, status
  (Backlog/Todo/In progress/Done/Canceled), priority, labels, timestamps, comments. No
  assignee. Claims go to the main checkout at once; Done and the closing comment land with the
  branch. Screenshots of the Hali window attach to comments, saved under `.tasks/files/<id>/`,
  downscaled to about 1600 px. Pick-up: you name the issue, or Start in the panel opens a
  thread. List grouped by status, keyboard-first.
- **Then:** move `planned.md`'s items into `.tasks/` and point AGENTS.md at the tracker.

### Threads API for plugins (orchestrator groundwork)
Owner: thread "Threads API build plan", worktree `.claude/worktrees/threads-api`, branch
`threads-api` (from `tasks`). The first three items of the Ideas entry "Orchestrator plugin":
- **A gate on driving threads.** Any plugin can send messages, answer permission prompts and
  switch to full access, and a trusted project's plugins are code from that repo. A
  `threads` capability for `send`, `queue-message`, `start-thread`, `answer-permission`,
  `answer-question` and `set-mode`, with the same approval card and grants as `process`.
- **Thread options and lineage.** `start-thread` with model, mode, effort, title, extra
  instructions and permission rules (a worker that can't push or merge), and a parent or
  owner on the thread, so the sidebar nests workers under the orchestrator rather than
  listing each worktree as a project (`ensure_project` matches exact paths today).
- **Events.** A thread needs input (permission prompt, question), its status changed, and
  items added. Today only turn started/finished, so a plugin polls `threads()`.

### Settings: customizable keybindings
A **Keybindings** section in Settings: every shortcut customizable, including plugin commands,
the host's base keys, and the composer's (send, steer, queue). Today plugin keys are only the
manifest's defaults (`registry::rebind_keys`) and there are no user overrides. Store the
overrides in `ui.json` and apply them in `rebind_keys`. Split out of the Settings rework.
Owner: thread "Plugin window and settings redesign", worktree `.claude/worktrees/settings-more`
(branch `settings-more`).

## Next

### ⌘K: open in a new pane
The palette always opens with the open rules (reveal, else the pane used last). The sidebar
has ⌘-click and a right-click menu for "open in a new pane"; ⌘K should match, e.g. ⌘Enter
opens the picked conversation, panel or file with `open(…, beside)`. The palette's input
already intercepts Enter, so it needs the modifier on the key event (`input-key` gets plain
key names today).

### One terminal surface instead of two
Terminals can show in two ways now: the tabbed Terminal panel (`hal.terminal/terminal`) and
single-terminal panes (`terminal:<id>`, `hal.terminal/single`). They overlap. The tabbed
panel shows a placeholder for a tab that's in its own pane, and ctrl-` opens a new terminal
as its own pane. Decide whether the tabbed panel becomes a list of terminals (open, close,
restart), or goes away in favour of panes plus the catalog and ⌘K.

### Fork from any message
Forking (⌘K "Fork thread", the sidebar's fork button) copies the whole conversation and needs the
thread idle. Forking from an earlier message would need the Claude session cut at that point:
`--fork-session` forks from the session's end. Options: resume with a cut-down session file, or
`--resume-session-at`, if the CLI grows one. Also open: showing forks nested under their
parent in the sidebar.

### Compact before the prompt cache expires (setting)
Claude's prompt cache expires 1 hour after the last request now that sessions use the long
TTL by default (5 minutes if that setting is off). The next message after that pays to write the whole context again. A per-thread or
app setting could run `/compact` shortly before the cache expires on an idle thread, so a long
conversation stays cheap to come back to. Mostly unnecessary with the 1-hour default. Builds on the cache expiry the app now tracks (see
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

### Clickable @-mentions in the composer
An @-mentioned file or thread in the composer should be a chip or link: clicking it opens the
file (or switches to the thread). The composer's text is the native `text-input`, which only
holds plain text. The composer tracks mentions itself (`mentions` in
`plugins/composer/src/lib.rs`), but the input can't style or hit-test ranges. Likely needs
the input spec to take styled, clickable spans (a WIT change), or chips drawn by the composer
outside the text. The conversation view could render mentions in sent messages as links too.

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

### Full-text search over archived threads
Archive search (sidebar and `hal thread list --archived`) only matches the title, the first
400 characters of the first message and the project, so a thread that drifted from its opening
message is hard to find. Scan the archived thread files in the background instead (a few
hundred files, tens of MB: well under a second, no index needed). Host function for plugins,
`--full` (or default) in `hal thread list --archived`, and a matching snippet in the results.
Decided: plain scanning, no index, until there are thousands of threads.

### Thread summaries by Haiku, on idle
A short summary per thread (what was done, decisions, files and branches touched), made by
Haiku like titles are. Generate when a thread has been idle ~10 min and changed since its last
summary; archiving makes sure it's current. Record how far into the transcript the summary goes
and summarize only what's new. Stored in the thread file, copied into the archive index so
search never loads transcripts. A setting turns it off (background model calls cost money);
on by default. Also useful for archive and sidebar previews, `@thread` mentions and handoffs
(pass the summary, not the transcript), and cheap context via `hal`.

### Thread-to-thread messages: cover first contact by name
`hal hook send-message` lets threads in the app message each other without auto mode's check,
but only when the recipient is given by `uds:` address (pid in the socket name). Replies use
the address; first messages usually go by session name (ListAgents shows names), which the
app can't map to a thread, so those still get the usual check and can be blocked. Options: the
app learns each thread's session name (if Claude Code exposes it, e.g. in the stream or via
the socket), or the skill tells threads to address app threads by `uds:` address. Background:
history 2026-11-21, "Reworked: threads in the app may message each other".

### Thread-to-thread messages: confirm a hook "allow" beats an auto-mode denial
The hook relies on two undocumented Claude Code behaviours: local addresses look like
`uds:<dir>/<pid>.sock` with the `claude` pid, and a `PreToolUse` "allow" skips auto mode's
check. The second was never seen against an actual denial (the test replies were allowed
anyway). Reproduce a blocked reply (like the "go, commit my work" one) with the hook installed;
if it's still blocked, the approach needs rethinking. A Claude Code update changing either
detail makes the hook silently fall back to the usual check.

## Ideas

### Orchestrator plugin, and what the plugin system lacks for it
Raised 2026-11-21 (thread "Local JSON Task Tracker Plugin"). One orchestrator Claude thread reads
the task tracker, starts worker threads in worktrees, hears back from them, tells them what's
next, and merges finished work in order; a panel draws agents, tasks and their links as a graph.
Builds on the `tasks` branch (`hal call`, plugin skills, `start-thread`, file writing).
Missing, most important first:
- The `threads` capability, thread options and lineage, and thread events moved to In
  progress ("Threads API for plugins").
- **Deferred `call` replies.** `call` must answer within the 1.5 s budget; a worker asking
  "what's next?" and waiting for the orchestrator needs the plugin to answer later
  (`call-reply(token, result)`, with `hal` waiting). Report-and-stop works without it.
- **Plugin-to-plugin calls** (orchestrator → tasks) instead of reading another plugin's files.
  Also wanted by "Files panel: mention a file in the composer".
- **Graphs.** A vector node (lines, polylines, béziers with arrowheads, rects, circles,
  theme colors) and a pan/zoom canvas (scrolls both ways, scales). Boxes can be placed with
  `absolute`, but nothing draws the edges. The usage plugin idea needs the same node.
- **Notifications:** a toast or system notification when the orchestrator needs the user.
- Not host work: `blocked-by` on tasks, git worktree and merge steps through the `process`
  capability, layout (a layered DAG) in the plugin.

### Real glass behind the ⌘K palette and menus
`backdrop-blur` frosts what's behind a node, but anything GPUI draws ends up under the native
glass, so a palette or menu on it would be blurred too. That's why ⌘P's legend is drawn
natively. Options: draw small surfaces like menus natively, or give GPUI a backdrop-blur
primitive (a renderer change in the vendored GPUI). With see-through on, they already float
over the blurred desktop, just not over a blurred app.

### Semantic thread search: Haiku ranks the summaries
Once threads have summaries (see *Thread summaries by Haiku, on idle*), search by meaning by
sending the query and every summary to Haiku and having it rank them (500 threads ≈ 40k
tokens, a fraction of a cent). Decided against embeddings for now: Anthropic has no embeddings
API, a local model is a heavy native dependency (against keeping the host minimal), and a third-party
service means sending transcripts out. Revisit embeddings, of the summaries, at thousands of
threads or frequent searches.

### Layout presets
With tiling the only layout, a few starting arrangements could help: one conversation, two
side by side, a conversation with a terminal below, a conversation with Files beside. Pick one
from ⌘K or the pane menu ("Layout: Reset panes" only restores the default today). The old
"remove the legacy layouts" item suggested this.

### Remove the `slot()` alias from the SDK
`hal_sdk::slot(id, panel, props)` was kept when regions went, so older plugin code still
builds. It's `mount(panel:<panel>, id, props)` now. Remove it once no plugin (the user's
included) uses it, or mark it deprecated first.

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
