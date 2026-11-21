# Planned

How this file works is described in `AGENTS.md`. Finished items are removed from here and
logged in `docs/history/`.

## In progress

### `hal thread` commands: start, message and read threads
A thread can't start or message other threads in the app. `hal run hal.sidebar/new-thread`
only does what ⌘N does: an empty thread, with the window switched to it. The plugin interface
already has `new-thread`, `send` and `select-thread`; `hal` just doesn't expose them. Wanted:
- `hal thread new [--cwd DIR] [--model M] "prompt"`: create it in the background (without
  switching the window), send the prompt, and print the thread id.
- `hal thread send <id> "text"`: goes through the app like a typed message, so the transcript
  shows it.
- `hal thread show <id>`: status (running, idle, waiting on the user) and the latest messages.
- `hal thread list`.
- **Why not Claude Code's own messaging between sessions:** it found no app threads when tried,
  and it would bypass the app, so the transcript wouldn't match what Claude saw.
- **Code:** `src/plugins/cli.rs`, plus the ui-plugins skill docs.
- **Who:** thread "How flexible are layouts?…", worktree `../halicarnassus-hal-thread`, branch
  `hal-thread`.

## Next

### Model menu shows family aliases again ("Opus", not "Opus 5.5")
Found 2026-11-21 while testing UI driving. With the current CLI catalog each entry's display
name is just the family ("Opus", "Sonnet", "Haiku") and the version is only in its
description ("Opus 5.5 · Best for everyday…"). The composer's `family_version` parses the
display name, so `model_id` falls back to the alias: the menu lists "Opus" and picking it
sends `model:opus`. That breaks the decision that models are always named and pinned exactly.
Parse the version from the description too.

### The active thread is confusing, and selecting a thread doesn't switch
The user reports that the "active thread" behaves oddly: picking a thread doesn't switch to it.
To pin down with the user. Likely the tiling layout: panes follow the global active thread
only when set to "Active thread", while panes pinned to a thread don't change. So selecting a
thread in the sidebar or ⌘K can look like nothing happened. Related to "No focused tile in
practice" in the tiling follow-ups: an opened thread should land in the focused pane.

### Remove the legacy layouts and regions
Now that tiling exists, the user finds Classic, Focus and Split irrelevant, and regions
outdated. Make tiling the only layout, with presets if useful. Remove regions from the layouts
and from the Plugins panel (`REGIONS` in `plugins/plugin-manager`).
- **Needs a replacement:** plugins show themselves by putting their panel in the `aside` region
  (`hal.terminal`, and `hal new` scaffolds "show in the side region"). Tiling docks that as a
  pane today. Replace it with an explicit "show this panel" host call and a `hal` equivalent
  (`hal place` / `hal layout` go too).
- **WIT:** `region-panel` / `set-region-panel` and slots' `region` would go or change meaning;
  that's a contract change for every plugin.
- **Overlaps:** the Settings rework (its Layouts section) and the tiling follow-ups.

### Conversation forking
Branch a thread into a new one that shares its history up to that point, so you can try
another direction without losing the original.
- **The CLI supports it:** `--resume <session> --fork-session` starts a new session id from an
  existing session's transcript.
- **Open:** fork from the end only, or from any message (that needs the transcript cut at that
  point)? Where the action lives: thread menu, message hover, ⌘K. How a fork shows in the
  sidebar (nested under its parent?).

### Drag a thread from the sidebar into a pane
Dragging a conversation from the thread list onto a tiling pane opens it there: on a pane's
center it replaces what the pane shows, on an edge it splits that pane.
- **Needs cross-plugin drags:** the `drag`/`drop` events only reach drop targets of the plugin
  the drag started in (`NodeDrag.plugin` in `src/plugins/view.rs`). Here the sidebar
  (`hal.sidebar`) drags and the layout (`hal.layouts`) drops. Add a shared kind of payload,
  e.g. a drag with a type such as `thread` plus a value that any plugin's drop target can
  accept by type. That's a WIT change. Keep plugin-private drags as they are.
- **Layout side:** `tiling.rs` already handles drops by edge; it would accept a thread payload
  as `Content::Conversation(Some(id))`.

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

### Panes are boxes for plugins; plugins talk to each other with events
The user's direction for the layout system: a pane is just a box that holds a plugin. Plugins
in panes can emit events that other plugins listen to, and each knows where it is. Several
items get easier on top of this: ⌘K opening a thread in the focused pane, dragging a thread
into a pane, showing which thread is open where, and the focused tile.
- **Events:** a host call like `emit(topic, payload)`, delivered to plugins that subscribe
  (a manifest list or a `subscribe(topic)` call) as a new `host-event`. Topics are namespaced
  by convention (`thread.open`, `pane.focus`…), with a few standard ones documented in the SDK.
- **Where am I:** a mounted panel learns its pane (an id, and whether it has focus), e.g. the
  layout passes it in slot props or the host tracks it per view. The layout publishes what each
  pane shows, so others can ask "where is thread X open?".
- **Plugins announce what they can show:** besides the fixed panels in its manifest, a plugin
  publishes a live list of things a pane can display, each with a title, an icon and props.
  For example, one entry per terminal tab, per open file, or per thread. Panes pick from this
  catalog (the pane menu, ⌘K, drag and drop), and the plugin re-announces as things come and
  go. One plugin can then fill several panes with different things.
  - Views of the same plugin already share state, since one instance renders all of them.
  - Views of different plugins use the events above.
- **Contract change:** new WIT host calls and events, so every plugin is rebuilt.
- **Related:** "Remove the legacy layouts and regions" (an explicit "show this panel" call),
  "Drag a thread from the sidebar into a pane" (cross-plugin drags), and "The active thread is
  confusing". Design these together.

### Show where each thread is open in the thread list
In the sidebar, mark the threads that are open in a pane, e.g. a highlight or a small marker
per pane, and the focused pane's thread more strongly. Today only the global active thread is
highlighted. Needs the layout to publish what each pane shows (see the item above).

### Simplify the conversation header
The header (`header` in `plugins/conversation/src/lib.rs`) shows the title, project, model,
the first 8 characters of the session id, and the total cost. Keep the title and project, plus
running/needs-input status. Move the model, session id and cost into a "session details"
popover, opened by right-clicking the header or an info button.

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
- **No focused tile in practice.** `focused` exists, but only the grip, menu, split and close
  change it. Clicking inside a pane doesn't. Opening a conversation from ⌘K or the sidebar
  changes the global active thread, and the first pane following it (often the leftmost)
  shows it. Wanted: clicking in a pane focuses it, and an opened conversation lands in the
  focused pane. This needs a way to see a click anywhere in a pane without swallowing it
  (likely a new non-propagation-stopping `pointer-down` event kind). Then, on
  `active-thread-changed`, the layout points the focused pane at that thread. Mark the
  focused pane visibly.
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

### Send while a turn runs: steer or queue
Today you can't send while a turn is running. The composer's `submit` returns early, and
`Thread::send` refuses while `is_running()`. The user wants two ways to send mid-turn, each
with a shortcut:
- **Steer:** send now; Claude Code's stream-json input takes the message during the turn.
  Check how the CLI applies a mid-turn message before building on it.
- **Queue:** hold the message and send it when the turn ends. Show queued messages in the
  composer so they can be edited or cancelled.
- **Open:** the default for Enter while running (steer or queue), and the other shortcut
  (e.g. ⌘Enter). Both should be rebindable (next item).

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
  layout's side region. Let it be its own pane in tiling (see "Panes are boxes for plugins").
- **`hal ui` can't see it:** `src/plugins/drive.rs` lists text from plugin nodes, but a
  `file-view`'s lines are drawn natively, so tests can't read them.
- **Keys right after ⌘⇧E:** in scripted runs, keys typed within about 2 s of the toggle were
  sometimes lost, even though the filter showed focus. Check whether that also happens by hand.

## Ideas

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
