# Planned

How this file works is described in `AGENTS.md`. Finished items are removed from here and
logged in `docs/history/`.

## In progress

### `@`-mention threads in the composer
Committed to `main` in `2ab3bce` (at the user's request to merge everything); builds but hasn't
been tested in the app.
- **Popup:** typing `@` lists other threads before files; `@thread:` shows threads only.
- **Sending:** on send, the composer appends a `<thread-context>` block with the mentioned
  thread's transcript (messages plus one line per tool call, capped at about 40k characters).
- **Display:** the conversation view shows that block as a chip.
- **Who:** thread "I made changes in the conversation and composer…".
- **Left to do:** test end to end once UI driving exists, then commit.

### Focus the composer when a new thread is created
Committed to `main` in `2ab3bce`. On `thread-created` it focuses the input after
the first render, with a 50 ms timer because the input doesn't exist before then. Not tested
in the app yet.
- **Who:** same thread as the `@`-mention work.

### Let agents drive the UI through `hal`
Add live `hal` commands that send synthetic input to plugins:
- `hal input <plugin> <input-id> <text>`
- key presses
- `hal click <plugin> <action>`

They go through the existing `UiEvent` paths, so an agent can run a flow end to end on an
isolated instance (`HAL_DATA_DIR=…`) and check it with `hal screenshot`. The startup-only
`HAL_INPUT` / `HAL_RUN` hooks in `src/dev.rs` are the starting point. Document the commands
in the ui-plugins skill.
- **Builds on:** the startup hooks `HAL_KEYS` (keystrokes), `HAL_CRASH` and `HAL_RELOAD`
  from `432a9cc`.
- **Who:** thread "I made changes in the conversation and composer…", worktree
  `../halicarnassus-ui-driving`, branch `ui-driving`.

### Project Rust code-quality review skills
Add Claude Code skills under `.claude/skills/` for reviewing the quality of this repo's Rust
(host and plugins), based on research into existing Rust guidelines and review skills.
- **Who:** thread "We need to add some local Rust skills for review…", on `main` (new files
  only).

### Tell threads which Halicarnassus instance they run in
A thread didn't know it was running inside the dev bundle (`target/release/Halicarnassus.app`).
It checked only `/Applications` and then ran `scripts/install.sh`, which rebuilt the bundle the
app was running from.
- **Decided:** every thread gets a short note in its system prompt saying which instance it is
  in, plus `HAL_APP`, `HAL_APP_DATA`, `HAL_CLI`, `HAL_VERSION` and `HAL_BUILD` env vars, plus
  `hal whoami`. The build is stamped by a new `build.rs` (commit, `-dirty`, time).
  `HAL_DATA_DIR` now wins over an inherited `HAL_SOCKET` in `hal`.
- **Who:** thread "How flexible are layouts?…", worktree `../halicarnassus-instance`, branch
  `instance-info`. Built and tested on an isolated instance; not committed yet.

## Next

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

## Ideas

### MoonBit as a second plugin language
Asked 2026-11-21 what MoonBit would buy us. Assessment: not worth it now. The gains would be a
smaller toolchain (well under Rust's ~425 MB), smaller `.wasm` files (ours are 165–350 KB), and
builds fast enough to preview a plugin as you type. The costs: a second SDK to write and maintain
(El builder, styles, json/persist, manifest), every WIT change regenerated twice, a young language
that Claude writes far less reliably than Rust, and an extra `wasm-tools` step to make components.
The host needs no changes, so it can be added later. Worth revisiting if people who don't write
Rust start making plugins, or if live-as-you-type plugin editing becomes a feature.
