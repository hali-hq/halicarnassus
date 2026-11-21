# Planned

How this file works is described in `AGENTS.md`. Finished items are removed from here and
logged in `docs/history/`.

## In progress

### Plugin processes, session store and native terminal
Plugins get host-owned processes that keep running across hot reloads, with piped and PTY
modes and a `process` capability. They also get an in-memory session store that survives
crashes, and an `alacritty_terminal`-backed `terminal` node, which together make a
`hal.terminal` plugin possible. The contract was committed in `a1f0d04`.
- **Who:** thread "It seems like building a terminal plugin right now…". It runs three
  subagent worktrees:
  - session store: done in `bf92843`
  - processes: in progress
  - terminal: in progress
- **After merging:** that thread runs UI tests and sends fixes back to the agents.

### Flexible layouts (tiling / infinite splits)
Panels should be easy to move around and split in many ways, rather than only having the
fixed side region.
- **Who:** thread "How flexible are layouts?…", worktree `../halicarnassus-tiling`, branch
  `tiling-layouts`. It changes the WIT.

### `@`-mention threads in the composer
Uncommitted on `main` in `plugins/composer` and `plugins/conversation`; builds but hasn't been
tested in the app.
- **Popup:** typing `@` lists other threads before files; `@thread:` shows threads only.
- **Sending:** on send, the composer appends a `<thread-context>` block with the mentioned
  thread's transcript (messages plus one line per tool call, capped at about 40k characters).
- **Display:** the conversation view shows that block as a chip.
- **Who:** thread "I made changes in the conversation and composer…".
- **Left to do:** test end to end once UI driving exists, then commit.

### Focus the composer when a new thread is created
Uncommitted on `main` in `plugins/composer`. On `thread-created` it focuses the input after
the first render, with a 50 ms timer because the input doesn't exist before then. Not tested
in the app yet.
- **Who:** same thread as the `@`-mention work.

## Next

### Let agents drive the UI through `hal`
Add live `hal` commands that send synthetic input to plugins:
- `hal input <plugin> <input-id> <text>`
- key presses
- `hal click <plugin> <action>`

They go through the existing `UiEvent` paths, so an agent can run a flow end to end on an
isolated instance (`HAL_DATA_DIR=…`) and check it with `hal screenshot`. The startup-only
`HAL_INPUT` / `HAL_RUN` hooks in `src/dev.rs` are the starting point. Document the commands
in the ui-plugins skill.
- **Overlap:** touches `src/plugins/cli.rs`, `view.rs`, `dev.rs` and `skill.rs`, the same
  files as the processes and terminal agents.
- **Waiting on:** the terminal work merging into `main`. A worktree will be branched from
  `main` once it has.
- **Owner when it starts:** thread "I made changes in the conversation and composer…".

### Rebuild and restart the app
The running binary dates from before `a1f0d04`, so every plugin fails to load with
`expected record of 8 fields, found 9 fields`. The user needs to rebuild and restart; agents
must not.

### Move the pinned-effort change into its own commit (optional)
The composer's "no Auto effort, pin `high`" change ended up inside `a1f0d04` (the plugin
contract commit) by accident.

## Ideas

### MoonBit as a second plugin language
Asked 2026-11-21 what MoonBit would buy us. Assessment: not worth it now. The gains would be a
smaller toolchain (well under Rust's ~425 MB), smaller `.wasm` files (ours are 165–350 KB), and
builds fast enough to preview a plugin as you type. The costs: a second SDK to write and maintain
(El builder, styles, json/persist, manifest), every WIT change regenerated twice, a young language
that Claude writes far less reliably than Rust, and an extra `wasm-tools` step to make components.
The host needs no changes, so it can be added later. Worth revisiting if people who don't write
Rust start making plugins, or if live-as-you-type plugin editing becomes a feature.
