# Contributing to Halicarnassus

This guide covers how Halicarnassus is built, how its host and WebAssembly plugin architecture fit together, how to test changes, and how releases work. For workflow conventions, issue tracking (GitHub Issues, through `hal call github-pr`), performance rules, and history logs, see [`AGENTS.md`](AGENTS.md).

## Architecture

**Everything in the window is a plugin.** The layout, sidebar, conversation, composer, ⌘K palette, Settings, themes, and agent providers are WebAssembly components (`wasm32-wasip2`) that the native host loads at runtime, rebuilds on publish, and hot-swaps into the open window with state intact.

```
┌──────────────────────── native host (Rust + GPUI) ────────────────────────┐
│  Provider sessions, threads, permissions,                                 │
│  persistence, file index · primitives: text editing (IME), selectable     │
│  markdown, virtual lists, overlays · wasmtime + the plugin manager        │
└──────────────▲──────────────────────────────────────────▲─────────────────┘
               │ host API (read state, act)               │ nodes to draw
┌──────────────┴──────────────── plugins (wasm32-wasip2) ─┴─────────────────┐
│  hal.layouts       tiling panes, tabs, workspaces, drag & drop            │
│  hal.sidebar       projects and threads                      (panel)      │
│  hal.conversation  header + transcript                       (panels)     │
│  hal.composer      input, @/ completion, pickers             (panel, ⌘L)  │
│  hal.palette       ⌘K command palette & file switcher        (window)     │
│  hal.settings      ⌘, Settings: sections contributed by plugins           │
│  hal.plugins       Settings → Plugins (customize, create) and Layout      │
│  hal.files         file tree                                 (panel, ⌘⇧E) │
│  hal.viewer        file viewer for any size                  (panes)      │
│  hal.changes       git diff and changed files                (⌥⌘D)        │
│  hal.git-history   commit graph, messages, files, diffs      (⌥⌘G)        │
│  hal.github-pr     GitHub pull requests and review updates   (⌥⌘P)        │
│  hal.browser       web pages in panes (system WebKit)                     │
│  hal.preview       full-size image, video, audio, and PDF viewer          │
│  hal.terminal      integrated PTY terminals                  (⌃`)         │
│  hal.diagrams      native ```mermaid and ```vega-lite rendering           │
│  hal.themes        Dark, Light, OLED Black, Glass, fonts, icons           │
│  hal.key-helper    hold ⌘, ⌥, ⌃ or ⇧ to preview shortcuts                 │
│  hal.claude        Claude Code agent provider                             │
│  hal.codex         OpenAI Codex agent provider (`codex app-server`)       │
│  hal.antigravity   Google Antigravity provider (`agy acp`)                │
│  hal.local         local models (Ollama / OpenAI-compatible)              │
│  hal.schedules     cron-scheduled background runs                         │
│  hal.notifications toasts and notification history           (⇧⌘H)        │
│  hal.task-manager  memory and CPU per thread, plugin, process             │
│  hal.usage         token usage and cost charts               (⌥⌘U)        │
│  hal.idle-compact  /compact idle Claude threads before cache expiry       │
│  hal.import        import conversations (Claude Code/Desktop, T3 Code)    │
│  hal.menu-bar      native macOS menu bar                                  │
│  hal.mini-agent    ⌘⇧K quick assistant about Halicarnassus                │
│  hal.about         About card, updater, data folder switch                │
│  …your own                                                                │
└───────────────────────────────────────────────────────────────────────────┘
```

- **Plugins** declare a manifest (panels, layouts, commands with keybindings, theme tokens, settings sections), return a tree of *nodes* to render (Tailwind-like boxes, text, markdown, icons, images, inputs, virtualized lists, overlays, **slots**), and handle events (actions, input edits, commands, timers). They read state and act through the host API.
- **Windows.** A panel declared with `.window(name, title, size)` opens over the app in a host-drawn frame — *compact* (like ⌘K) or *dialog* (like Settings). ⌘K lists windows; pane pickers omit them.
- **References & screen model.** Things are addressed as `thread:<id>`, `file:<path>`, `terminal:<id>`, `https://…`, or `panel:<plugin>/<panel>`. Any plugin can call `open(ref)` and the active layout decides where it lands. The host tracks what is shown where (`views()`, `focused-view()`), plugins publish a *catalog* of openable items with status badges, and recent visits (`visit`/`recent`) drive pickers and ⌘K.
- **Layouts** are plugins too. The built-in `hal.layouts` provides tiling splits, tabs, workspaces, keyboard placement (`⌘P`), edge/corner resizing (`⌃⌘` + arrows), and live drag previews using host primitives (`split()`, `draggable()`, `drop_target()`, `host::watch_drags`, `host::drag_cards`, `host::glide_nodes`).
- **Publish, then hot reload.** Saving source files does not reload a running plugin. Publishing via `hal build <id>` or **Load changes** in Settings → Plugins compiles with `cargo build --target wasm32-wasip2` and hot-swaps the new module while carrying state across `save_state` → `init`. Failed builds leave the previous version running. **Live reload** on a plugin card opts into rebuild-on-save.
- **Isolation.** Each plugin runs in a wasmtime sandbox with a per-call time limit. Panics or runaway loops show an error box with a **Reload** button in that panel only; if no layout works, a native rescue screen appears.

The WIT contract lives in [`plugins/sdk/wit/halicarnassus.wit`](plugins/sdk/wit/halicarnassus.wit) and the Rust SDK in [`plugins/sdk/src/lib.rs`](plugins/sdk/src/lib.rs).

## Repository layout

```
src/
  main.rs              app bootstrap and window
  app_state.rs         projects, threads, active thread, persistence (no UI)
  thread.rs            conversation model: transcript items, streaming, permissions
  agent/               provider protocol and session abstraction
  claude/              stream-json protocol and the CLI child process
  store.rs             Turso/SQLite conversation store (`conversations.sqlite`) & migration
  project.rs, attachments.rs
  log.rs               in-memory app and plugin logs (`hal log`); optional disk logging
  textfiles.rs         background line-indexed file reader for large files
  http.rs              streaming local-network HTTP(S) for plugins
  highlight.rs         syntect syntax highlighting for file views and code blocks
  plugins/
    runtime.rs         wasmtime, WIT bindings, epoch-interrupted calls
    output.rs          plugin stdout/stderr capture
    host_api.rs        functions imported by plugins
    registry.rs        loaded plugins, events, effects, keybindings, theme
    manager.rs         discover · build · watch · hot-swap · customize · create
    view.rs            plugin nodes → GPUI elements (lists, slots, overlays, selection)
    vector.rs          vector scenes drawn as GPUI paths (`image("vector:…")`)
    inputs.rs          native text inputs owned by plugins
    root.rs            window root: layout, modal, build splash, rescue screen
    config.rs          layout / disabled choices (`ui.json`), plugin KV storage
    screen.rs          what's shown where, focus, catalog
    recent.rs          recent visits for ⌘K and pickers
    toolchain.rs       finding, installing, and removing the plugin Rust toolchain
    upstream.rs        three-way merges of built-in updates into customized copies
    skill.rs           `halicarnassus:ui-plugins` skill injected into sessions
    cli.rs, cli_log.rs local socket server for the `hal` CLI
  bin/hal/             thin `hal` CLI client and session hooks
  locations.rs         data folder and socket paths (shared with `bin/hal/`)
  ui/                  primitives: text_input, markdown, selection, icons, theme,
                       terminal, file_view, backdrop (glass), webview (WKWebView)
  dev.rs               environment-driven test hooks
  handoff.rs           in-place restart (`hal restart`, ⌘⌥⇧R)
  updater.rs           GitHub Releases self-updater for release builds
  data_folder.rs       switching between Halicarnassus and Halicarnassium data folders
plugins/
  sdk/                 dependency-free `hal-sdk` crate + WIT; `gen/` regenerates bindings
  layouts/ sidebar/ conversation/ composer/ palette/ plugin-manager/ terminal/
  files/ viewer/ changes/ git-history/ github-pr/ browser/ preview/ diagrams/
  themes/ settings/ claude/ codex/ antigravity/ local/ schedules/ notifications/
  task-manager/ usage/ mini-agent/ ...
```

## Building and running from source

### Requirements

- macOS (Apple Silicon) with Xcode and its Metal Toolchain installed (`xcodebuild -downloadComponent MetalToolchain`; or pass `--features runtime-shaders` to compile Metal shaders at launch)
- Rust 1.100+ with the WebAssembly target (`rustup target add wasm32-wasip2`)
- At least one agent provider (e.g., Claude Code on `PATH` or `CLAUDE_BIN=/path/to/claude`, Codex, Antigravity, or Ollama)

### Run & bundle

```sh
cargo run --release -- /path/to/project   # defaults to the current directory
```

The first launch builds all built-in plugins (a second or two); subsequent launches load from a compiled cache. To build an app bundle (`Halicarnassium.app`) in `target/release/`:

```sh
./scripts/bundle.sh && open target/release/Halicarnassium.app
```

To install into `/Applications/Halicarnassium.app` and restart an existing copy in place (or hot-swap changed plugins when the host hasn't changed):

```sh
./scripts/install.sh
```

### Signing local builds

`scripts/bundle.sh` signs the bundle it builds. macOS ties its Local Network, Camera and Microphone grants to the signing identity. With an ad-hoc signature every rebuild looks like a new app, so it asks again, and wireless ADB or the phone's LAN connection stops working until you allow it. With a stable certificate the grants survive `scripts/install.sh` rebuilds. Unless `HAL_SIGN_IDENTITY` is set, it picks the first of these that `security find-identity -v -p codesigning` lists:

1. a certificate named exactly **`Halicarnassus Dev`**
2. an **`Apple Development:`** certificate (the first one, by SHA-1). Xcode creates one when you sign in with an Apple ID under Settings → Accounts.
3. otherwise ad hoc (`-`), which works anywhere but forgets the grants

Without an Apple Development certificate, you can make a self-signed one in **Keychain Access** once:

1. **Keychain Access → Certificate Assistant → Create a Certificate…**
2. Name `Halicarnassus Dev`, Identity Type **Self Signed Root**, Certificate Type **Code Signing**. Click **Create**, and it goes in the login keychain.
3. Run `security find-identity -v -p codesigning` and check that `"Halicarnassus Dev"` is listed. The next `scripts/bundle.sh` prints `signed … (Halicarnassus Dev)`. The first time, macOS may ask to let `codesign` use the key: choose **Always Allow**.

`HAL_SIGN_IDENTITY` overrides the choice: `-` for ad hoc, or a certificate's name or SHA-1, and `HAL_KEYCHAIN` optionally pins the keychain for `codesign`. Signing runs inside-out (`Contents/MacOS/hal`, then the `.app` bundle, without `--deep`). Release builds (`HAL_RELEASE_VERSION`) sign ad hoc unless `HAL_SIGN_IDENTITY` is set.

Signing with a `Developer ID Application:` identity (or setting `HAL_HARDENED_RUNTIME=1`) enables the Hardened Runtime (`--options runtime`), adds a secure timestamp (`--timestamp` for CA-issued certificates), and applies [`assets/entitlements.plist`](assets/entitlements.plist) (`com.apple.security.cs.allow-unsigned-executable-memory` for Wasmtime's JIT plus camera/microphone for the WebKit browser pane; cached plugins are read into memory before `Component::deserialize` so `disable-library-validation` is not needed). To notarize and staple a Developer ID bundle locally (and optionally write a distributable zip):

```sh
HAL_RELEASE_VERSION=0.2.0 HAL_SIGN_IDENTITY="<SHA-1 or name>" ./scripts/bundle.sh
HAL_NOTARY_PROFILE=hal-notary ./scripts/notarize.sh target/release/Halicarnassus.app /tmp/Halicarnassus.zip
```

`scripts/bundle.sh --build-only` builds and bundles without signing (or looking at the keychain), and `scripts/bundle.sh --sign-only` signs the bundle such a run left, with the same `HAL_RELEASE_VERSION` and the same identity choice as above. With neither it does both, as before.

### Halicarnassus vs. Halicarnassium

Builds from source are named **Halicarnassium** (pale-blue icon `assets/AppIcon-pale-blue.icns`, bundle ID `dev.halicarnassus.source`, data folder `~/Library/Application Support/Halicarnassium`), so they run side by side with a release **Halicarnassus** build without colliding on threads, settings, or sockets. `build.rs` switches to Halicarnassus when `HAL_RELEASE_VERSION` is set.

**Settings → About → Data folder** lets either copy point at the other's data folder (`~/Library/Application Support/<app name>.data-folder`). Switching relaunches the app cleanly, and `refuse_if_data_folder_in_use` prevents two instances from opening the same folder simultaneously (`HAL_SUPPORT_DIR` redirects both folders for testing).

### Faster builds with kache (optional)

If you work across many worktrees, each one builds every dependency again and keeps about 5 GB of build output. [kache](https://github.com/kunobi-ninja/kache) is a compiler cache that serves those builds from one shared cache. It restores the files as APFS clones, so they share disk blocks with the cache instead of taking more space. Once the cache is filled, a full debug build in a new worktree takes seconds and a few hundred MB, instead of minutes and gigabytes.

It's a per-machine setting, not part of the repo, because a build on a machine without kache would fail. Each machine fills its own cache, so its first build is a normal one. To set it up:

```sh
cargo install kache --locked
```

Then add the wrapper to `~/.cargo/config.toml`, using an absolute path so the app's own plugin builds find it even without `~/.cargo/bin` on their `PATH`:

```toml
[build]
rustc-wrapper = "/Users/<you>/.cargo/bin/kache"
```

`kache init` isn't needed. It also edits your shell config, adds shims, runs `cargo test` through kache and installs a login service, none of which speeds up this repo's builds.

Things to know:

- `du` and Finder count every cloned file at full size, so a `target/` still looks like several GB. Measure disk with `df`.
- A build that misses the cache can be slower while other builds run, because kache shares the CPU between them. It also halves how many compiles may run whenever macOS reports memory pressure, which once made a cold build take twice as long. To keep the CPU sharing but drop that check, run `kache config set --global cache.scheduler_memory_pressure false` (`cache.scheduler = false` turns the sharing off too).
- `kache stats` shows hit rates and cache size. `kache explain` says why a build missed.
- To turn it off, delete the `rustc-wrapper` line.

`scripts/prune-targets.py` deletes build outputs no build has used for a few days, across every worktree (`-n` previews). With kache on, the space comes back once kache has also evicted its copy.

### Notes

- GPUI is pinned to a Zed `main` commit in `Cargo.toml`; bump `rev` deliberately.
- `gpui_platform` requires `font-kit` on macOS; Metal shaders pre-compile at build time by default (use `--features runtime-shaders` to compile at launch without Xcode's Metal Toolchain).
- After editing `plugins/sdk/wit/halicarnassus.wit`, regenerate SDK bindings with:
  ```sh
  cargo run --manifest-path plugins/sdk/gen/Cargo.toml
  ```
  Then rebuild the host; the app rebuilds plugins automatically.

## Restarting in place

Plugin edits hot-reload without restarting, while host changes (`src/`, `build.rs`, `Cargo.*`, `assets/`, the WIT, `scripts/bundle.sh`) require a restart (`hal whoami`'s `host:` line reports whether the running host is behind its source tree).

`hal restart` (or `⌘⌥⇧R`) `exec`s the new binary in the same process (`src/handoff.rs`): child agent processes and plugin terminals keep their file descriptors and running turns intact, in-memory state passes through a handoff file in the data dir, and the window reopens in place. If restart fails, the running app continues undisturbed.

## Writing and customizing plugins

```rust
use hal_sdk::*;

#[derive(Default)]
struct Counter { n: u32 }

impl Plugin for Counter {
    fn manifest(&self) -> Manifest {
        manifest("me.counter", "Counter").panel("main", "Counter").build()
    }
    fn render(&mut self, _view: &ViewInfo) -> El {
        div().p(16.).gap(8.).flex_row().items_center()
            .child(text(format!("Clicked {} times", self.n)))
            .child(button("Click").on_click("inc"))
    }
    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        if let UiEvent::Action(a) = event && a == "inc" { self.n += 1 }
    }
}

export_plugin!(Counter);
```

- **Built-in references:** see `plugins/` for virtual lists with row caching (`conversation`), intercepted-key inputs (`composer`), splits and drag previews (`layouts`), modals (`palette`), dynamic Settings sections (`settings`), `VectorScene` charts (`diagrams`, `usage`), and runtime theme overrides (`themes`).
- **In-app skills:** sessions receive a session-only plugin (`<data>/agent-skills`) providing `halicarnassus:ui-plugins` so any agent can customize or scaffold plugins on request.
- **Settings grouping:** `.settings(panel, title, icon)` adds a Settings section, `.setting(id, title, keywords)` indexes items for search, and `host::extend` with `settings_subsection` groups tabs (e.g., under **Providers**).
- **Plugin toolchain:** release bundles need no compiler until a user customizes or creates a plugin, when **Settings → Plugins → Install toolchain** installs a self-contained minimal Rust + `wasm32-wasip2` copy (~425 MB) into the data folder. Because `hal-sdk` has zero dependencies, build scripts, or proc macros (using pre-generated bindings and `hal_sdk::json` + `persist!`), Xcode CLT is not required for standard plugins.
- **Upgrading customized built-ins:** customizing a built-in from an installed app copies it to `<data>/plugins/` and records its common ancestor in `<data>/plugin-bases/<crate>/`. On launch after an app update, the host performs a three-way merge: clean builds hot-swap silently; conflicts or build errors keep your copy running and offer **Merge with agent** (backing up both versions in `<data>/plugin-backups/`).
- **Persistence & logs:** threads live in `conversations.sqlite` (embedded Turso; legacy `index.json` + `threads/*.json` import once with a verified recovery copy at `conversations.imported.sqlite`). Logs stay in memory (2000 app lines, 1000 per plugin, preserved across restarts) unless disk logging is explicitly approved (`~/Library/Logs/<app name>/app.log`); panics log to `panic.log`.

## The `hal` CLI

`hal` (bundled at `Halicarnassus.app/Contents/MacOS/hal`) talks to the running app over its data-dir socket. Agents invoke it through the `hal` MCP tool; developers can also run it directly from a terminal (or target another instance with `HAL_DATA_DIR`).

```
hal whoami                         version, build, app path, data dir, host staleness
hal restart                        restart in place on the current binary
hal query [--format json|csv] '<SELECT …>'  query saved conversation history
hal thread new|send|interrupt|show|wait|list  start, message, stop and inspect threads
hal status [id]                    plugin state, source, build commit/worktree, errors
hal panels                         layouts, panels, and reference kinds
hal new <name> [idea…]             scaffold a plugin and open it in a pane
hal customize <id>                 return/create editable folder for a plugin
hal build <id>                     compile, hot-swap, and wait; prints compiler errors
hal layout <layout>                switch active layout
hal open <ref> [--beside|--replace|--tab] [--workspace <n|name|new>] [--pane <pane>] [--focus]
hal browser list|read|eval|screenshot  inspect and drive in-app WebKit panes
hal views                          workspace/pane tree and focused view
hal commands / hal run <command>   list and invoke plugin commands
hal screenshot <file.png>          capture the rendered window directly (no Screen Recording prompt)
hal merge <id>                     hand a pending built-in update to a thread
hal reset <id>                     drop a customized built-in copy (backed up)
hal processes [id]                 plugin-spawned processes (pid, pty/pipe, exit code)
hal log [id] [-n …] [--follow]     read app or plugin logs
hal log --disk [minutes|off]       temporarily mirror logs to disk (user-approved)
hal notify <title> [--body …] [--level …] [--open <ref>]  post a toast notification
hal notifications [click|dismiss <id>]  list or act on active notifications
hal grant|revoke <id> [capability] allow or decline plugin capabilities
```

## Scripted testing

`src/dev.rs` exposes environment-driven hooks for automated testing and window capture (`window-capture` feature, enabled by default):

```sh
cargo build
HAL_DATA_DIR=/tmp/hal-test HAL_BACKGROUND=1 HAL_MODEL=haiku HAL_AUTOSEND='Run ls' \
HAL_RUN="10:hal.palette/open" HAL_SCREENSHOTS="8:/tmp/a.png,12:/tmp/b.png" HAL_EXIT_AFTER=13 \
  ./target/debug/halicarnassus /path/to/project
```

Key hooks (see the top of [`src/dev.rs`](src/dev.rs) for the full list):
- `HAL_DATA_DIR`, `HAL_SUPPORT_DIR`, `HAL_DOWNLOADS_DIR` — isolate storage for test runs
- `HAL_BACKGROUND=1` — open behind other windows without stealing focus; `HAL_FLOAT=1` — float above windows for live frame measurement; `HAL_PUMP_FRAMES=1` — advance animations before screenshots
- `HAL_NO_VIEW_CACHE=1`, `HAL_NO_INTERESTS=1`, `HAL_NO_VIEW_INTERESTS=1`, `HAL_TRACE_EPOCH=1`, `HAL_SLOW_CALLS=<ms>` — invalidation and frame-time profiling
- `HAL_AS_INSTALLED=1` — simulate a downloaded release bundle for testing built-in customization and three-way merges
- `HAL_RESTART_AT`, `HAL_CRASH`, `HAL_RELOAD`, `HAL_INSTALL_TOOLCHAIN_AT`, `HAL_NO_SYSTEM_RUST=1`, `HAL_GRANT_ALL=1`

### Testing on Windows

`scripts/windows-vm/` runs a Windows 11 IoT Enterprise LTSC 2024 (ARM64, evaluation) VM on an
Apple Silicon Mac under QEMU with HVF, headless, with no human steps. Builds are cross-compiled
on the Mac and copied in; x86_64 builds run under Windows' x64 emulation.

```sh
brew install qemu xorriso
scripts/windows-vm/create            # downloads and installs unattended (~50 min, once)
scripts/windows-vm/start             # boots headless, returns when SSH answers
RUSTFLAGS="-C target-feature=+crt-static" cargo xwin build --target x86_64-pc-windows-msvc
scripts/windows-vm/deploy target/x86_64-pc-windows-msvc/debug/app.exe   # to C:\hal\deploy
scripts/windows-vm/ssh 'C:\hal\deploy\app.exe --version'
scripts/windows-vm/run-gui app.exe   # on the desktop; output in C:\hal\logs\app.log
scripts/windows-vm/ssh 'taskkill /im app.exe /f'   # stops it
scripts/windows-vm/screenshot /tmp/win.png
scripts/windows-vm/stop
```

- **Cross-compiling** needs `cargo install cargo-xwin`, `rustup target add
  x86_64-pc-windows-msvc` and `brew install llvm lld`, with an `rc.exe` on the `PATH` for build
  scripts that compile resources: `mkdir -p /tmp/xwin-bin && ln -sf
  /opt/homebrew/opt/llvm/bin/llvm-rc /tmp/xwin-bin/rc.exe` and
  `PATH="/tmp/xwin-bin:/opt/homebrew/opt/llvm/bin:/opt/homebrew/opt/lld/bin:$PATH"`.
- **Static CRT:** link with `-C target-feature=+crt-static`. `cargo xwin` links the MSVC runtime
  dynamically by default, and LTSC has no VC++ runtime installed, so such an exe exits with
  0xC0000135 (a DLL is missing).
- **GPUI shaders:** `gpui_d3d11` embeds shaders that `fxc.exe` compiles, which only runs on
  Windows. A Mac debug build gets empty ones, so its window can't open. For a build that runs,
  compile the 16 `.cso` files once in the VM and set `GPUI_SHADERS_DIR` to a folder holding
  them. The VM has no SDK, but Windows has `d3dcompiler_47.dll`: call its `D3DCompileFromFile`
  from PowerShell (`Add-Type`) on the crate's `src/shaders.hlsl`, with the entry points,
  `vs_4_1`/`ps_4_1` profiles and `/O3` that its `build.rs` passes `fxc`.
- **Where it lives:** `${HAL_WINVM_DIR:-~/.local/share/hal-windows-vm}` holds the downloads, the
  sparse 80 GB disk, the SSH key and the VM user's generated password; nothing is in the repo.
  Delete `disk.qcow2` and `created` there to install again (the downloads are kept).
- **Inside:** user `hal` (an administrator, logged on automatically), OpenSSH Server with
  key-only logins (the remote shell is `cmd.exe`), Git for Windows, no Windows Update, no sleep
  or screen lock. The display is QEMU's `ramfb` (800×600, no GPU), so GPUI draws with WARP.
- **Settings** (environment variables, defaults in brackets): `HAL_WINVM_DIR`
  [`~/.local/share/hal-windows-vm`], `HAL_WINVM_SSH_PORT` [2222, on 127.0.0.1], `HAL_WINVM_VNC`
  [5, the VNC display number, so port 5905 on 127.0.0.1; empty turns VNC off],
  `HAL_WINVM_CPUS` [6], `HAL_WINVM_MEM` [8G], `HAL_WINVM_DISK` [80G, read by `create`],
  `HAL_WINVM_INSTALL_TIMEOUT` [7200 s], `HAL_WINVM_BOOT_TIMEOUT` [300 s],
  `HAL_WINVM_STOP_TIMEOUT` [120 s], `HAL_WINVM_EDK2` [Homebrew QEMU's `edk2-aarch64-code.fd`].
- **`run-gui`** goes through a scheduled task in the logged-on user's session: a program started
  over SSH gets no desktop and draws nowhere. It refuses while the same program is still
  running; stop it with `scripts/windows-vm/ssh 'taskkill /im <name>.exe /f'`. Arguments are
  joined with spaces, so one that contains a space is split in two.

## Releases and updates

Releases are built by GitHub Actions:
- Every push to `main` refreshes a **Next release** draft (`.github/workflows/release-notes.yml`), preserving its handwritten summary and updating the commit list since the last `v*` tag (`scripts/release-notes.sh` reads and updates the draft).
- Cutting a release runs `.github/workflows/release.yml` on `main` (`gh workflow run release.yml --ref main -f version=X.Y.Z`), builds on macOS with `HAL_RELEASE_VERSION`, signs with Developer ID + Hardened Runtime (`scripts/bundle.sh`) and notarizes/staples (`scripts/notarize.sh`) when signing secrets (`APPLE_CERT_P12_BASE64`, `APPLE_CERT_PASSWORD`, `APPLE_NOTARY_KEY_BASE64`, `APPLE_NOTARY_KEY_ID`, `APPLE_NOTARY_ISSUER_ID`) are set (falling back to ad-hoc signing in forks without them), also builds the Linux tarballs (`Halicarnassus-linux-x86_64.tar.gz`, `Halicarnassus-linux-arm64.tar.gz`, `scripts/package-linux.sh`) and the Windows zip (`Halicarnassus-windows-x86_64.zip`, `scripts/package-windows.sh`) and installer (`Halicarnassus-windows-x86_64-Setup.exe`, packed by Velopack's `vpk`, with its update feed `releases.win.json` and `HalicarnassusApp-X.Y.Z-full.nupkg`; installs update through Velopack, `src/update_velopack.rs`), and only once every build has succeeded tags `vX.Y.Z` and publishes the draft with all of them attached.
- The signing key never shares a runner with the build. The macOS job builds with no secrets and a read-only token (`bundle.sh --build-only`) and uploads the unsigned bundle. A separate macOS signing job, on a fresh runner that compiles and runs nothing from the build, imports the Developer ID certificate into a throwaway keychain (usable only by `codesign`, key not exportable), runs `bundle.sh --sign-only` and deletes the keychain, with an `if: always()` step as a backstop. It then notarizes, which needs only the App Store Connect API key. Only the publish job gets a write token. Third-party actions are pinned by commit SHA (the tag in a comment), and `.github/dependabot.yml` proposes updates weekly (not for `dtolnay/rust-toolchain`, bumped by hand with `rust-version`).
- Release builds check for updates (`src/updater.rs`) one minute after startup and every 4 hours against GitHub Releases (no token needed, since the repository is public). By default a newer release is only offered: a button at the right end of the title row (`hal.layouts`, `plugins/layouts/src/update_button.rs`) opens a card with its summary, and Install there downloads it and restarts in place; no toast offers it. Settings → About → Install → "When idle" (`hal update install-mode automatic`, and the default for a headless server, which has no window) downloads it at once, stages it next to the app, and puts it in (swap + restart in place) at the first idle moment: no input for 10 minutes (2 with the app in the background), nothing asking the user, or right away under the first-run welcome. The replaced app is kept as `.Halicarnassus.app.old` until the new build has run for 15 s; if it's launched again before then, `updater::guard_boot` puts the old one back, runs it, and won't install that version by itself again (`update.json` in the data folder). Source builds never self-update. Linux release builds update the same way: the `halicarnassus/` folder they unpack to is replaced (`.halicarnassus.new`, `.halicarnassus.old`), but only when its `VERSION` file (written by `scripts/package-linux.sh`) names the running build; restarting in place runs the binary path noted at launch (`handoff::launched_from`), since `/proc/self/exe` follows the old folder when it's moved aside.
- App icons (Original, Pale blue, Blueprint) are generated from one render via `scripts/make-icons.sh` (`scripts/render-icon.swift`, `scripts/blueprint-icon.swift`).
