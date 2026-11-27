# How Halicarnassus does things

Read this before judging code here. Where it disagrees with general Rust advice, it wins. Some
of it is deliberate design, some is just the codebase's habit. If you think a convention itself
is wrong, raise that as its own point rather than as a finding against the code that follows it.

Layout (details in `CONTRIBUTOR.md`):

- **`src/`:** the native host: GPUI, Claude sessions, threads, the store, wasmtime, processes.
- **`plugins/sdk`:** the plugin SDK and the WIT contract (`plugins/sdk/wit/halicarnassus.wit`).
- **`plugins/*`:** the built-in plugins, built for `wasm32-wasip2`.

## The host is an app, the SDK is a library

- **Host and built-in plugins:** application code. `anyhow` errors (no `thiserror`),
  `pub`/`pub(crate)` used loosely, and no doc requirement on every item.
- **`plugins/sdk` and the WIT:** a public API. User plugins in `<data>/plugins/` build against a
  copy of the SDK, and customized built-ins are merged three-way when the app updates. Hold
  changes here to library standards:
  - **Naming and docs:** C-* naming, docs on public items.
  - **Additive-only WIT ABI (`hal:plugin@0.1.0`):** Prebuilt `.wasm` plugins are structurally
    type-checked against the WIT at load time. Adding a field to an existing `record`, adding a
    case to an existing `variant`/`enum`, changing/removing an existing `host` function, or
    adding/changing a `world plugin` export breaks prebuilt binaries and is a **must fix**. Add
    new types and new `host` functions alongside the existing ones instead (`tests/wit_abi.rs`
    enforces this against `tests/fixtures/hal-plugin-0.1.0.wit`).
  - **Call out breakage:** any unavoidable contract break pauses every user plugin until it's
    rebuilt or fixed. The review should say so explicitly.

## GPUI and the main thread

- **UI state lives in GPUI entities** and is updated through `cx`. Functions take
  `cx: &mut Context<Self>` or `&mut App` even when they only read; that's the convention, so
  don't flag it.
- **The main thread draws the window.** Anything slow on it freezes the app: directory walks,
  large file reads, process spawning, parsing a big transcript, blocking `recv`.
  - **Where slow work goes:** the background executor, or a thread, as the session and process
    code do.
  - **What's fine:** small config writes on the main thread are tolerated today.
- **Tasks are owned.** A `Task` that's dropped is cancelled. Long-lived ones are kept in a field
  (`_events: Option<Task<()>>` in `thread.rs`, `save_task` in `app_state.rs`); fire-and-forget
  ones call `.detach()`. A `Task` stored in a local that goes out of scope is a bug.
- **After an `.await` the entity may be gone.** Updates through `AsyncApp` or `WeakEntity`
  return a `Result` that must be handled, not unwrapped.
- **Render code runs every frame that changes.** Keep allocation and cloning out of it where
  it's easy. Use `SharedString` for text that's cloned into elements.
- **Frames cost main-thread time, and input waits behind them.** A change to rendering,
  `notify`/`refresh`, animations, timers, the render epoch or host-event broadcasts gets
  checked against [gpui-performance.md](gpui-performance.md). Something that redraws at frame
  rate while nothing changes (a `with_animation` spinner, for one) is a must-fix.

## The plugin runtime

- **Plugins run on the main thread inside wasmtime,** with a time limit per call (epoch
  interruption in `src/plugins/runtime.rs`). So:
  - **Host API functions** (`src/plugins/host_api.rs`) run synchronously during a plugin call.
    They must be quick and must not block.
  - **Plugin code must not loop unboundedly** in `render` or event handlers. Long work goes in
    a worker (`hal_sdk::worker`, `src/plugins/worker.rs`): a second instance of the plugin
    on its own thread, which may read files and process output but not app state. A
    worker pays when the main thread would wait on I/O, or when its answer is much smaller
    than the work. It doesn't pay when the answer is the same data reshaped: decoding a
    parsed 3 MB diff on the main thread costs about half of parsing it (JSON costs more
    than the parse). Programs the plugin runs go in host-owned processes.
- **Errors from plugins are expected.** Plugin input is untrusted: ids, sizes, JSON and
  actions. The host validates it and returns errors; it never panics on it. A plugin panic or
  timeout shows an error box for that panel only, and the host must keep that isolation.
  Seen in review: ranges passed in reverse order (`replace-input-range`), byte offsets that
  split a UTF-8 character, NaN or infinite floats, empty ids or ids with `/`.
- **Host functions that widen what a thread may do need a capability check:** changing the
  permission mode, sending as the user, deleting, resetting or installing. Built-ins get their
  rights implicitly, except while `hal` drives the UI (`grants::driven_by_hal`), so a thread
  can't act through them. A new pre-approved `hal` command, or an alias of one, mustn't
  reach a privileged path (`hal_rules`; aliases come from `cli_thread::subcommand`).
- **Effects re-render every plugin view.** An effect that doesn't change what's drawn mustn't
  bump the epoch (see `apply_effects`), or a plugin that repeats it in `render` loops forever.
  Timers outlive hot reloads: a plugin that re-arms on render needs its own token per arm.
  - **A new `Effect` gets its `reach` on purpose.** If its handler notifies what it changes
    itself, or only stores state, it's `Reach::Nothing`. Anything a plugin may call from
    `render` must be. `FileViewWrap` was `Own` though its handler redraws the file view, and
    the viewer, setting it from `render`, rendered 30 times a second.
- **Replacing a poll with events:** list what the poll read and name the event that says
  each value changed. One that changes with no event (a thread's context size arrives after
  `turn-finished`, with none) is read when it matters, or the poll stays for it.
- **Logic two plugins need goes in the SDK.** Copies drift (mention parsing and model names
  did), and the drifted copy is the bug.
- **Hot reload carries state:** `save_state` hands it to `init(previous)`. `init` must accept an
  older state shape, or none, and start fresh if parsing fails. Never `unwrap` the previous
  state.
- **Plugin release builds use `panic = "abort"`** and `opt-level = "s"`, so a panic can't be
  caught inside the plugin.

## Asynchronous requests from plugins

When a plugin asks for something whose answer comes later (a worker message, a process's
output, an HTTP request, a timer), a synchronous call has become a conversation. Check:

- **Nothing re-asks from the redraw its own answer causes.** An answer that arrives redraws
  the plugin's views. If `render`, or a poll it runs, can post the request again, the plugin
  and its worker (or process) talk to each other at frame rate. Nothing logs it: the host's
  loop guard only sees one pass. It shows up only in a state where the poll keeps running,
  such as a folder still being indexed or one that can't be read, so ask what makes the
  poll stop. Requests come from events and real changes; a failure isn't retried on every
  poll. **must fix.**
- **An answer is matched to the request and state it was for.** Tag requests and drop
  answers that are out of date, or that are for something no longer shown. **should fix.**
- **Requests are bounded.** One in flight per thing; asks made meanwhile are coalesced into
  one more; one that never answers is given up after a while (disabling a plugin stops its
  workers without telling it). **should fix.**
- **Failure paths leave nothing behind.** Flags are reset, and nothing already queued
  answers later from a fresh start (on `WorkerError`, stop the worker). **should fix.**
- **What crosses as text round-trips every value it can hold.** Separators and line endings
  a value may contain are escaped or survive the split (`lines()` drops a trailing `\r`).
  Test the encoding with such values. **should fix.**
- **Workers:** a worker can't ask for a capability, so the synchronous path that asks must
  still run while it isn't granted, and after the worker fails. And a worker must pay: ask
  for numbers (`HAL_SLOW_CALLS`, release build) showing that decoding its answer costs well
  under the work it moved (see The plugin runtime).

## Persisted state and outside formats

- **Data on disk outlives the code.** Threads (`src/store.rs`), plugin config, the session
  store and plugin `save_state` are all JSON written by older versions.
  - **New fields:** `#[serde(default)]`.
  - **Renames:** `#[serde(alias = "…")]`.
  - **Old data:** stays readable. A parse failure on one item doesn't lose the others.
  - **A file that won't parse is set aside** (`store::load_json`) and logged, never replaced by
    defaults on the next save. Writes go through `store::write_atomic`, and a failed write is
    logged and retried (with backoff), not ignored.
- **Restart in place hands state to the next build** (`src/handoff.rs`), which may be older or
  newer. The handoff JSON follows the rules above, and `VERSION` changes only when nothing else
  works. Anything that decides the app is quiet enough to `exec` (readers parked, events sent vs
  handled, writers idle, provider commands delivered) must count every source and treat a
  finished reader as done. A descriptor handed over must stay open, and ours, until `exec`.
- **Plugins that parse git output:** `-c core.quotePath=false` (or `-z`), stderr kept out of
  what's parsed (except where `fatal:` is read), only pathspecs inside the checkout, and an
  empty pathspec list handled (it means everything).
- **The Claude CLI's stream-json protocol** (`src/claude/protocol.rs`) changes under us. Parse
  it leniently: unknown events and fields are ignored, mostly by returning `None` from a `_` arm.
  The `_` arms there are correct; don't flag them. Inside our own enums, name every variant.

## Processes and the OS

- **`src/processes`** spawns plugin processes with PTYs. Between `fork` and `exec` (`pre_exec`)
  only async-signal-safe calls are allowed: no allocation, no locks, no `println!`. Every fd is
  `CLOEXEC`. Processes run in their own process group, killed with `killpg`.
- **The registry lock is shared with reader threads.** Hold it briefly; never across I/O.
- **`std::env::set_var` is `unsafe`** in edition 2024. It's only sound before other threads
  exist, and the comment has to show that they don't.
- **The app targets macOS, but the code is Unix-portable.** `libc` is used directly. Code
  that is only for macOS (`objc2`, macOS-specific ioctls and paths) sits behind
  `cfg(target_os = "macos")` with a `not(...)` fallback; keep that pattern.

## Logging and errors

- **Diagnostics use `log!("[tag] what happened: {err}")`,** where the tag names the module
  (`[store]`, `[skill]`, `[dev]`); `plugin_log!(id, …)` when the line is about a plugin, so it
  shows in that plugin's log too (`src/log.rs`; `hal log`). Both still print to stderr. Print
  anyhow chains with `{err:#}`. A bare `eprintln!` is a finding, except for trace output
  behind a dev flag (`HAL_TRACE_VIEWS`). There's no `log` or `tracing` crate in the host, so
  don't suggest adding one in a review.
- **The user sees little of the log.** It's for Claude (`hal log`) and the Plugins panel's Log
  panes. A failure the user needs to know about (a save
  failed, a plugin didn't build) has to reach the UI as well, through the plugin manager's
  error state or the thread.

## Comments and docs

- **Module docs (`//!`) explain what the module is for and why it's shaped that way,** in plain
  prose; see `src/plugins/skill.rs` or `src/thread.rs`. New modules should have one.
- **Comments explain why:** a constraint, a GPUI or macOS quirk, an ordering. History and
  rejected approaches go in `docs/history/`, not in comments.
- **Comments and docs follow the repo's writing style:** short, plain sentences, no
  marketing words.

## Dev hooks and features

- **Test hooks live in `src/dev.rs`:** `HAL_DATA_DIR`, `HAL_SCREENSHOTS`, `HAL_KEYS` and others,
  documented at the top of the file. New ones go there too, and are inert unless their variable
  is set.
- **`dev-screenshot` and `hot-reload` are dev-only features.** Code behind them must not leak
  into release behavior.

## Things that are fine here

- **`anyhow::Result` everywhere in the host.**
- **`lock().unwrap()`.**
- **Long `match` blocks over protocol events,** when each arm is simple.
- **`let _ = tx.send(..)`** where the receiver may be gone, and best-effort cleanup that
  ignores errors.
- **`u32` ↔ `usize` casts of values that come from our own small collections.**
