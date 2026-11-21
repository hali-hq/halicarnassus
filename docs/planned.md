# Planned

How this file works is described in `AGENTS.md`. Finished items are removed from here and
logged in `docs/history/`.

## In progress

### Panes hold references: plugins open, list and drag what they show
- **Who:** thread "Rework Halicarnassus's plugin interface so panes…", worktree
  `.claude/worktrees/panes-refs`, branch `panes-refs`. Direction settled with the user in the
  thread "How flexible are layouts?…".
- **Status:** stages 1–2 built on the branch (not merged). The host side of stages 3–4 (the
  catalog store, reference drags) is in too; no plugin publishes or drags references yet.
- **Known gap:** after switching from a legacy layout back to tiling, the active thread may
  not be in any pane until something is opened. This goes away with the legacy layouts in
  stage 5.
- **Principle:** what's on screen is *state* the host keeps and exposes, not fire-and-forget
  events between plugins. A plugin that reloads, crashes or comes back after `hal restart` reads
  the current picture. The layout plugin keeps owning the arrangement; the host only indexes
  what's shown and where focus is.
- **Folds in** (removed from this file): "Panes are boxes for plugins; plugins talk to each
  other with events", "Show where each thread is open in the thread list", "Drag a thread from
  the sidebar into a pane", "Remove the legacy layouts and regions", "The active thread is
  confusing…", and the tiling follow-up "No focused tile in practice".
- **Related, kept separate:** "Clickable @-mentions in the composer" (a click becomes
  `open("file:…")` / `open("thread:…")`), "Files panel: mention a file in the composer", the
  rest of "Tiling layout follow-ups" (⌘W needs stage 2's focused pane).

**Contract sketch** (`plugins/sdk/wit/halicarnassus.wit`). One WIT change declares stages 1–4,
with later parts stubbed on the host until built, so every plugin is rebuilt once. Stage 5 is
the removal.
- **References:** `type reference = string`, `"<kind>:<id>"`, split at the first `:`. Built-in
  kinds: `thread:<id>`, `file:<absolute path>`, `terminal:<id>`, and `panel:<plugin-id>/<panel>`
  for a fixed panel. A plugin's own kinds are prefixed with its id (`me.todo:42`). The SDK gets
  a `Ref` type (parse/format, `Ref::thread(id)`…) so plugins don't build strings by hand.
- **Plugins declare what they show:** `manifest.viewers: list<viewer-info { kind, panel }>`.
  Conversation: `thread` → a new `hal.conversation/thread` panel (transcript plus the composer
  in a nested slot). Files: `file`. Terminal: `terminal` (one terminal per view). The host
  resolves `panel:` itself.
- **Slots mount references:** `slot-spec { show: reference, id: string, props, region:
  option<string> }`. `id` names the slot within its view (tiling uses `pane-<n>`); `region` is
  legacy and goes in stage 5. The SDK keeps `slot(region, fallback, props)` working and adds
  `mount(reference)`. `view-info` gains `reference`; `hal_sdk::view_thread` reads it.
- **`open(reference, placement)`**, `enum placement { auto, replace, beside }`: a request. The
  host passes it to the current layout as `ui-event::open-requested(open-request)`, and the
  layout decides where it goes (rules under Decisions). `hal open <ref> [--beside]`.
- **What's shown (stage 2):** `views() -> list<view-entry { id, plugin, surface, reference,
  props, parent: option<u64>, slot: string }>` as of the last frame, `focused-view() ->
  option<u64>`, and `host-event::views-changed` / `host-event::focus-changed`. Focus is the
  innermost view the user last pressed the mouse in, or whose input got keyboard focus. A
  layout maps the focused view to a pane by walking `parent` up to its own slot.
- **Active thread follows focus (stage 2):** the first `thread:` reference on the focused view
  or its ancestors becomes the app's active thread. `select-thread` stays for now.
- **Catalog (stage 3):** `publish-catalog(list<catalog-entry { reference, title, icon,
  detail }>)` replaces the caller's list; `catalog()` returns everyone's (with plugin id);
  `host-event::catalog-changed`. The host lists `thread:` and `panel:` entries itself, since it
  owns them. Terminal publishes its terminals, files its open files.
- **Dragging references (stage 4):** `event-kind::drag-reference` (the action is the reference)
  and `event-kind::drop-reference`, which accepts references from any plugin and delivers
  `ui-event::reference-dropped(drop-info)`. Plugin-private `drag`/`drop` stay as they are (tiling
  still uses them to move panes).
- **Plugin-to-plugin events:** `emit(topic, payload)` plus subscriptions only once a concrete
  need appears that the above doesn't cover. Not in this contract.

**Stages**
1. References, viewer declarations, slots that mount references, `open()` and `hal open`.
   Tiling panes hold a reference (saved `conversation`/`panel` tiles migrate). Palette and
   sidebar call `open`.
2. View index and focus: clicking in a pane focuses it; ⌘K, sidebar and `hal open` land in
   the focused pane; the active thread follows focus; the sidebar marks threads that are open,
   and the focused one more strongly; the focused pane is marked.
3. The catalog: the pane menu and ⌘K list catalog entries; one plugin can fill several panes.
4. Drag references: a sidebar thread dropped on a pane's center replaces what it shows; on an
   edge it splits. Cross-plugin drags need `NodeDrag` in `src/plugins/view.rs` to stop checking
   the plugin for reference drags.
5. Off regions: the terminal opens `terminal:<n>` instead of claiming `aside`; `hal new`
   scaffolds open `panel:<id>/main`; `hal place`/`hal layout` give way to `hal open`;
   `region-panel`, `set-region-panel`, `slot-spec.region` and the Plugins panel's Regions go;
   Classic, Focus and Split are removed and tiling is the only built-in layout (presets if
   useful). Layouts stay plugins, so someone can still write their own.

**Decisions** (confirmed by the user, 2026-11-21)
- References are plain `kind:id` strings, not a WIT record: they go through props, drag
  payloads, persistence and the CLI unchanged.
- `open` with `auto`: if a pane already shows the reference, focus it. Otherwise replace what
  the most recently focused pane shows, skipping panes that show a fixed panel (`panel:`, such
  as the sidebar), so opening a thread never replaces the sidebar. If there's no such pane,
  split beside the focused one. `replace` skips the "already shown" check; `beside` always
  splits.
- No "follow the active thread" panes: every pane shows something specific. Saved follow
  panes are pinned to the active thread when the layout loads.

## Next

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
- **"Toggle sidebar" (⌘B) does nothing in tiling.** The command only flips `sidebar_hidden`,
  which only Classic and Split read. In tiling it should hide or show the pane holding
  `hal.sidebar/threads`, and put it back on the left with its old width.
- **No focused tile in practice:** moved into "Panes hold references…" (stage 2).
- **Every tile can show anything, but it's hidden and busy.** The only way is the small
  chevron menu, which lists every thread. Ideas: open the switcher from the pane title, make
  it searchable (recent threads first, then panels), and show the picker in a newly split
  pane instead of guessing a thread.
- **⌘W closes the focused pane, after a confirmation.** Today `hal.layouts/close-pane` has no
  key, and nothing binds ⌘W. Use the app's in-app confirm card (like the capability prompt),
  not a native sheet: sheets block quitting and don't show in test screenshots. Closing only
  takes the pane away; the thread or terminal it showed keeps running. On the last pane ⌘W
  does nothing, or maybe offers to close the window. Use the focused pane, so it depends on
  the focused-tile fix above.
- **Small layout issues** (screenshot: the top-left of the tiling layout). The grip and the
  pane title sit tight against the traffic lights. The sidebar pane's header repeats
  "Threads" above the sidebar's own content. In narrow sidebar panes the folder button
  touches the pane edge. Give the top-left header more room, and consider hiding the title
  for panels that have their own.

### Settings panel: sections, and customizable shortcuts
The ⌘, panel is the plugin manager (`plugins/plugin-manager`), and it's organised around
plugins and layouts (Claude config folder, Layout, Regions, new plugin…), which is confusing as
the app's settings. Rework it into **Settings** with sections: **Plugins**, **Layouts** (pick a
layout, place panels), **Claude** (config folder, models, defaults), and **Keybindings**.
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
- **Room:** the viewer is a split inside the Files panel, which is cramped in the classic
  layout's side region. Let it be its own pane in tiling (see "Panes hold references…").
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
