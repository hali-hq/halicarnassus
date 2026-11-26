# Halicarnassus

A native desktop harness for [Claude Code](https://claude.com/claude-code), built in Rust with
[GPUI](https://gpui.rs) (Zed's GPU-accelerated UI framework). Inspired by T3 Code.

**Everything you see in the window is a plugin.** The layout, the sidebar, the conversation,
the composer, the ⌘K palette and Settings are WebAssembly components that the app
loads at runtime, rebuilds when you publish a change to their source, and hot-swaps into the
open window with their state intact. Ask Claude to change any part of the UI — or build a new panel from an idea —
and watch the window update while you keep working.

## How it fits together

```
┌──────────────────────── native host (Rust + GPUI) ────────────────────────┐
│  Claude Code engine: sessions over stream-json, threads, permissions,     │
│  persistence, file index · primitives: text editing (IME), selectable     │
│  markdown, virtual lists, overlays · wasmtime + the plugin manager        │
└──────────────▲──────────────────────────────────────────▲─────────────────┘
               │ host API (read state, act)               │ nodes to draw
┌──────────────┴──────────────── plugins (wasm32-wasip2) ─┴─────────────────┐
│  hal.layouts   tiling: panes that show any reference, as rounded islands  │
│                with gaps between them                                     │
│  hal.sidebar   projects and threads             (panel)                   │
│  hal.conversation  header + transcript          (panels, Esc)             │
│  hal.composer  input, @/ completion, pickers    (panel, ⌘L)               │
│  hal.palette   ⌘K over every plugin's commands  (window, compact)         │
│  hal.settings  ⌘, Settings: sections any plugin adds; Claude section      │
│  hal.plugins   Settings → Plugins (customize, create) and Layout          │
│  hal.files     file tree                        (panel, ⌘⇧E)              │
│  hal.viewer    shows file: references, any size (panes, ctrl-G)           │
│  hal.browser   web pages in panes (system WebKit), links from threads     │
│  hal.preview   images, video, audio, PDFs full size over the window       │
│  hal.themes    Dark, Light, OLED Black, Glass   (Settings → Appearance)   │
│  hal.key-helper  hold ⌘, ⌥, ⌃ or ⇧ to see the shortcuts they start        │
│  hal.claude    runs threads on Claude Code (an agent provider)            │
│  hal.codex     runs threads on OpenAI's Codex (`codex app-server`)        │
│  hal.antigravity  runs threads on Google's Antigravity (`agy acp`)        │
│  hal.local     runs threads on small models on this Mac (Ollama, …),      │
│                handing real work to Claude                                │
│  hal.diagrams  ```mermaid / ```vega-lite blocks drawn natively wherever   │
│                markdown shows them; expand to pan and zoom   (window)     │
│  hal.idle-compact  /compact idle Claude threads before the cache expires  │
│  hal.task-manager  memory and CPU per thread, plugin, process  (panel)    │
│  hal.schedules  run a prompt on a cron, a new thread each run  (panel)    │
│  hal.notifications  toasts and their history (⇧⌘H): threads, plugins      │
│  hal.import    import conversations: Claude Code, Claude Desktop, T3 Code │
│  hal.git-history  commit graph, messages, files, diffs  (panes, ⌥⌘G)      │
│  hal.menu-bar  the menu bar: File, Edit, View, Window, Help (set-menus)   │
│  hal.about     About: version, build, Claude Code  (window, Settings)     │
│  hal.mini-agent  ⌘⇧K: a small model answers about Hal  (window): local    │
│                first, Claude for what it hands over                       │
│  …your own                                                                │
└───────────────────────────────────────────────────────────────────────────┘
```

- **A plugin** describes itself in a manifest (panels, layouts, commands with keybindings, theme
  colors, which it can also change while running with `set-theme`), returns a tree of *nodes* to render (boxes with Tailwind-like styles, text, markdown,
  icons, images, inputs, virtualized lists, overlays, **slots**), and handles events (clicks
  arrive as action strings it chose, input edits, commands, timers). It reads app state and acts
  through the host API: threads and their items, sending messages, permissions, models, what's
  on screen, other plugins' commands, per-plugin storage.
- **Windows.** A panel can be declared as a window (`.window(name, title, size)`) instead of
  living in a pane: opening it shows it over the app in a frame the host draws, *compact*
  (near the top and as tall as its content, like ⌘K) or *dialog* (large, with a title bar and
  ✕, like Settings). ⌘K lists windows, and pane pickers leave them out.
- **Panes show references.** Things are named `thread:<id>`, `file:<path>`, `terminal:<id>` or
  `panel:<plugin>/<panel>`, and plugins declare which kinds they can show. Any plugin can ask
  for something to be shown with `open(ref)`. The layout decides where: a pane that already
  shows it, else the pane you used last, else a new one. The host keeps the picture of what's
  shown where and which view has focus (`views()`, `focused-view()`), so the sidebar marks the
  threads that are open and the active thread follows the pane you're in. Plugins publish a
  *catalog* of what they can show (each terminal, each open file), with a status where
  something's going on ("Working", "Waiting for you"), which a new pane's picker and ⌘K
  list, and anything carrying a reference can be dragged onto a pane. The host also keeps
  where you went lately (`visit`/`recent`), so both list the same things first.
- **Layouts are plugins too.** The built-in one, *tiling*, splits panes any way you like (⌘D
  right, ⇧⌘D down, or the pane's buttons). ⌘P adds a ghost pane that the arrow keys move
  about, like a tiling window manager; Enter puts it there and opens its picker, Esc cancels.
  Drag a pane by its header, like a window, onto another pane's edge to move it, or its center to swap: a small window follows the pointer, and the panes glide to make room as you go, with the pane under glass where it would land (back where it started, nothing moves). Drag a tab out the same way to give it a pane of its own, onto a pane's center or another strip to move it there. Drag dividers to resize, or resize from the keyboard: ⌃⌘ + arrow (or a click on a divider) selects an edge of the focused pane, then the arrows move it, ↑/↓ along it reach a corner that moves every way, Tab goes round the pane's edges and corners, Enter keeps and Esc undoes; ⌘B hides and brings back the sidebar.
  Each pane remembers what it showed, like a browser tab: ⌘[ goes back, ⌘] forward.
  Closed a pane or tab by mistake? ⌘Z reopens it where it was, showing what it did (⇧⌘Z
  closes it again); in a text field, ⌘Z undoes typing first.
  A pane can hold **tabs** (⌘T, ⌃Tab to cycle, ⌘W closes one), each with its own history;
  drop something on the tab strip to open it in a new tab. Right-click a tab (or ⌘K, *Pane:
  Rename tab*) to name it; a tab with a working thread shows its mark even when selected.
  **Workspaces** (⌘⇧T, ⌘⇧W closes one) each hold their own panes, as tabs in the title bar (⌘1…9, ⌘⇧[ / ⌘⇧]);
  one can be tagged with a project. Each shows the sidebar or not (⌘B hides it in that one
  only); clicking a thread another workspace shows goes there, ⌥-click opens it here.
  To move a pane to another workspace, drag it by its name onto that workspace's tab (or the +
  for a new one), or use ⌘K, *Pane: Move to another workspace…* (also in the pane's menu), and
  pick one. You go there and ⌘P's ghost carries the pane for the arrow keys to place: Enter
  puts it there with its tabs and history, Esc comes back with nothing moved. A workspace
  left without panes closes.
  Projects and their threads stay in the order you put them: drag a project's header or a
  thread's row (⌃⌥↑/↓ moves the thread you're in, ⌃⌥⇧↑/↓ its project). New threads go on top.
  A thread's project is its folder. Started one in the wrong place? Drag it onto another
  project, or use *Move to project…* (its right-click menu, `m` in the list, or ⌘K, *Thread:
  Move to another project…*) to pick a project or any folder. It must be idle, and its next
  message resumes the conversation there.
  A project shows its first 10 threads and a "Show more" row for the rest (Settings → Sidebar
  sets how many); the thread you're in, and any working or waiting for you, always show.
  Plugins get the same pieces: `split()` nodes with draggable dividers (and, with
  `host::divider_clicks`, an action when one is clicked), and
  `draggable()`/`drop_target()` for moving things around (`host::watch_drags` follows a drag
  as it moves, to preview where it lands; `host::drag_cards` draws one as a small window;
  `host::glide_nodes` makes nodes glide to where it moves them rather than jump).
- **Publish, then hot reload**: saving a plugin's source changes nothing that runs, so
  half-done edits neither load nor pop up errors. Publishing does: `hal build <id>` (what Claude
  runs after a round of edits; compiler errors go back to it), or **Load changes** on the
  plugin's card in Settings → Plugins, which marks plugins with unpublished changes. Either runs
  `cargo build --target wasm32-wasip2` (well under a second for a small change), then swaps the
  new build in, carrying state over (`save_state` → `init`). A failed build leaves the previous
  version running. Launch builds whatever is on disk. Turn on **Live reload** on a plugin's
  card to rebuild it on every save instead, for hand-tweaking a theme or layout.
- **Isolation**: each plugin runs in its own sandbox with a time limit per call. A panic or a
  runaway loop shows an error box with a **Reload** button where that plugin's panel was; the rest
  of the app carries on. If no layout works at all, a native rescue screen lists what's wrong.

The contract is [`plugins/sdk/wit/halicarnassus.wit`](plugins/sdk/wit/halicarnassus.wit); the
Rust SDK is [`plugins/sdk`](plugins/sdk/src/lib.rs).

## Customizing from inside the app

- **Just ask, in any thread.** Every Claude session gets a session-only Claude Code plugin
  (`--plugin-dir <data>/claude-plugin`) with one skill, `halicarnassus:ui-plugins`. Until a
  conversation turns to changing the app, only its one-line description is in context, so threads
  in your other projects don't pay for it. Ask "add a panel that shows today's cost" in any
  project and Claude loads the skill, which explains the SDK, the reload loop, and the `hal`
  command. The app writes the skill at launch with this install's real paths.
- **Settings** (⌘, or the sidebar footer) has a section list that plugins add to: a manifest's
  `.settings(panel, title, icon)` puts that panel in Settings, and `.setting(id, title,
  keywords)` lists what's in it for Settings' search box. Built in: **Appearance** (themes,
  see-through and blur over the Mac’s wallpaper anchored to each display, and motion for windows
  like ⌘K and panes you drag, respecting macOS Reduce Motion), **Providers › Claude** (config folder, prompt cache, and compacting an idle
  Claude thread just before its cache expires, off by default), **Providers › Codex** (off by
  default: turning it on adds Codex's models to the picker, and it says whether Codex was
  found), **Providers › Local models** (a model server on this Mac at any OpenAI-compatible
  URL, Ollama's by default, and whether it answers; whether handing over to Claude asks first,
  and on which Claude model). Each provider's tab also lists its models to tick or untick for the model picker
  (the composer's `models` panel, mounted there; unticked ones are kept in its `host::kv`).
  Claude's models are named by version ("Opus 5.5"). A model the app hasn't seen before
  raises a notification that stays until dismissed; clicking it opens that list.
  **Composer** (model, effort and
  permission mode for new threads), **Terminal** (shell, font size), **Files** (show ignored
  files), **Plugins** and **Layout**.
  Sections can be grouped: one joins another as a tab (`host::extend` with
  `settings_subsection`), and the list shows only the group. **Providers** is one: Claude's
  section is a tab in it, and other agent providers (Codex, …) add theirs there. Ctrl-Tab and
  Ctrl-Shift-Tab move between a group's tabs.
- **Settings → Plugins** (or *Plugins…* in ⌘K) lists every plugin with its status and errors,
  and which build is running: its version, when it was built, the git branch and commit of its
  source (and its worktree, if it's in one) and uncommitted changes. A banner warns when the
  built-ins come from anywhere but the main checkout's default branch, since fixes on `main`
  won't reach the app then.
  **Customize** opens a Claude thread on that plugin's source. When running from this repo,
  built-in plugins are edited in place under `plugins/`; from the installed app they're first
  copied to your plugin folder, where your copy replaces the built-in.
- **New plugin** takes a name and an idea, scaffolds a crate in
  the data folder's `plugins/`, opens its panel in a pane, and
  starts a Claude thread that builds it.
- Any crate dropped into that folder (or a prebuilt `.wasm`) is picked up automatically.

### The `hal` command

`hal` (next to the app's binary: `Halicarnassus.app/Contents/MacOS/hal`) drives the running app
over a socket in its data folder. Claude uses it from the skill; it works from your terminal too.

```
hal whoami                         this instance: version, build, app path, data dir, host behind its source?
hal restart                        restart in place on the current binary (keeps conversations running)
hal query [--format json|csv] '<SELECT …>'  query saved conversation history for summaries and charts
hal thread new|send|show|wait|list  start Claude threads in the app, message them, read their replies
hal status [id]                    plugins: state, source, which build (when, git commit, worktree), errors
hal panels                         layouts, panels, and the kinds of reference plugins show
hal new <name> [idea…]             scaffold a plugin (opened in a pane)
hal customize <id>                 the folder to edit (copies a built-in if needed)
hal build <id>                     publish: build, load and wait; prints compiler errors, fails if it fails
hal layout <layout>                switch layout
hal open <ref> [--beside|--replace|--tab]  show thread:<id>, file:<path>, https://…, panel:<plugin>/<panel>…
         [--workspace <n|name|new>] [--pane <pane>] [--focus]  …there, without moving you unless --focus
hal browser list|read|eval|screenshot  the app's web pages: list them, read their text, run JS, take a picture
hal views                          what's on screen, where, which view has focus; every workspace's panes
hal commands / hal run <command>   list and run plugin commands
hal screenshot <file.png>          capture the window (macOS asks for Screen Recording once)
hal merge <id>                     hand a pending update to a new Claude thread
hal reset <id>                     drop your copy of a built-in (moved to a backup folder)
hal processes [id]                 processes plugins started (pid, pty/pipe, exit code)
hal log [id] [-n …] [--follow]     the app's log, or a plugin's: what it printed and what the app said about it
hal log --disk [minutes|off]       also write every log to a file for a while (the user approves it in the window)
hal notify <title> [--body …] [--level …] [--open <ref>]  a toast in the window's corner
hal notifications [click|dismiss <id>]  the notifications not yet dismissed
hal grant|revoke <id> [capability]  allow or decline a plugin's capability (process, read-files, local-network, …)
```

### When the app updates a plugin you customized

Your copy of a built-in replaces it, so app updates to that built-in have to be merged into it.
When you customize one, the app keeps the built-in's source as it was in
`<data>/plugin-bases/<crate>/`: the common ancestor. On launch, if a built-in no longer matches
that base, the new version is merged into your copy, three-way:

- **Clean, and it builds** (checked in a scratch folder first): applied silently and hot-swapped.
- **Conflicts, or it doesn't build:** your copy is left alone and keeps running. The Plugins panel
  shows the update with **Merge with Claude**. That writes the merge into your copy (diff3
  conflict markers included), backs up your version and the old built-in under
  `<data>/plugin-backups/`, and opens a Claude thread to finish the merge and make it build.
- **Your copy doesn't load at all** (say the plugin contract changed): the built-in runs in its
  place and the panel marks the plugin *paused*, until you fix the copy or **Reset** it.

User plugins build against a copy of the SDK in `<data>/sdk`, refreshed from the app on launch,
so they don't depend on where the app is installed. New plugins never conflict; they only need
attention when the plugin contract itself changes.

### The plugin toolchain

Running Halicarnassus needs no compiler: built-in plugins ship prebuilt. Customizing or creating
plugins needs Rust with its `wasm32-wasip2` target, and the app takes care of that:

- If your Rust has the target, it's used.
- Otherwise **Plugins → Install toolchain** installs a private copy into the app's data folder
  (rustup's minimal profile plus the WebAssembly target, about 425 MB on disk). No Docker, no
  admin password, no Xcode, and nothing outside that folder changes. **Remove** deletes it.

No Xcode is needed because the SDK has **no dependencies, build scripts or proc macros**:
bindings are pre-generated (`plugins/sdk/gen`), and `hal_sdk::json` with `persist!` replaces
serde. Nothing is ever compiled for the Mac itself, so a plugin builds with only the wasm target —
a clean build of all six built-ins takes about a second. Plugins that add crates with build
scripts or derive macros still work if Apple's command-line tools are installed; otherwise the
build error says so.

## Writing a plugin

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

The built-in plugins in [`plugins/`](plugins) cover every feature: virtual lists with
key-based row caching (`conversation`), inputs with intercepted keys and popups (`composer`),
overlays, splits and drops (`layouts`), modals (`palette`), plugin management
(`plugin-manager`), Settings sections from other plugins (`settings`), viewers and the catalog (`terminal`, `viewer`), switching the theme at
runtime (`themes`).

Charts and edges between boxes are vector scenes: `vector(name, &scene)` sets a
`VectorScene` (paths with Béziers, arrowheads and dashes, rects, circles, in theme colors)
and returns the node drawing it, stretched to fill its box with strokes and radii kept in px.

## Features

- A **browser** in panes: the system's WebKit (no bundled engine), so it opens fast and costs
  little. Links in conversations open in it (⌥-click: the default browser), and threads drive
  it with `hal open https://…` and `hal browser read|screenshot|eval`, to look at what they
  build. One profile (cookies, logins) per app data folder; pages come back after a restart.
- Streaming Markdown, a selectable transcript (drag, double/triple-click, ⌘C), tool calls as a
  compact work log with diffs, todo lists, plans and nested **subagent** activity
- Inline permission prompts, **AskUserQuestion** as a real question card
- **Notifications**: a toast in the corner when a thread needs you (a permission prompt or a
  question) or finishes a turn you started, unless you're looking at it. Warnings and errors
  stay until handled; the rest fade. Any plugin can send them (`host::notify`), and so can
  scripts and threads (`hal notify`). A click opens what it's about; ⇧⌘J opens the newest,
  ⇧⌘X dismisses them all. **Notification history** (⇧⌘H, or any pane's picker) lists them all,
  newest first, with what's unread, so a toast that faded isn't lost
- **Schedules** (⌘K › Schedules): run a prompt on a timer (`every 30m`, `weekdays 9:00`, or a
  cron expression), each run in a new background thread nested in the sidebar under the
  schedule, with its own model, mode, permission rules and optionally a new git worktree. Runs
  are unattended; you get a toast only when one fails, waits on you, or starts its reply with
  `ALERT:`. Runs missed while the app was closed or the Mac asleep run once when it's back.
  Claude can manage them too (`hal call schedules …`, the `halicarnassus:schedules` skill)
- Composer with `@` file mentions, `/` slash commands, image attachments (paste or drop),
  model / effort / permission-mode pickers and a context-window meter
- **Previews**: click an image in a conversation (one you attached, or one Claude read) or in
  the composer to see it full size over the window; ← and → step through a message's images,
  Space or Esc closes. Video, audio, PDFs, SVG and HEIC play in WebKit inside the preview.
  Any plugin opens one (`call_plugin("hal.preview", "show", paths)`), and so can Claude:
  `hal call preview show <path>…`
- Threads persist in the data folder (`~/Library/Application Support/Halicarnassus`, or
  `Halicarnassium` for a copy built from source) and resume their Claude Code
  session (`--resume`). The host stores the project index, thread metadata and ordered transcript
  items in `conversations.sqlite` using embedded Turso. The first launch imports `index.json`
  and every `threads/*.json` together, checks the reconstructed documents and retains the originals.
  It also saves the verified import as `conversations.imported.sqlite` before opening the UI.
  This recovery copy reflects the moment of migration. Later saves go to `conversations.sqlite`.
  Subsequent launches use the database. Stop the app before copying its database and WAL together
  for independent SQLite inspection. Attachments remain separate files.
- **Settings → Providers → Claude → Claude config folder** picks the
  `CLAUDE_CONFIG_DIR` sessions run against, e.g. `~/.claude-work` for another account. It's
  saved in `settings.json` in the data folder. With none chosen, the app's own
  `$CLAUDE_CONFIG_DIR` is used, else `~/.claude`. Threads survive a switch: each one records the
  folder its session ran in, and when it resumes under another, the session (transcript,
  subagents, file history) is copied over. The old folder keeps its copy.
- **Logs**: what each plugin prints (stdout, stderr, `host::log`) goes to its log, with the app's
  lines about it (builds and compiler errors, loads, crashes, refused calls); the app's own lines
  (everything it used to print to stderr) make the app log. They're kept in memory while the app
  runs (2000 lines of the app's, 1000 of each plugin's, carried over a restart in place), so
  Claude can read them with `hal log [id]` even when the app was opened from Finder. Settings ›
  Plugins shows them: **App log**, and a **Log** button on each plugin's card, in a pane that
  follows new lines (c copies, x clears the pane). Nothing is written to disk unless asked for:
  **Write them to disk** there, or `hal log --disk [minutes]` once you allow it on the card it
  puts up, writes every log to `~/Library/Logs/<app name>/app.log` (`logs/` in the data folder
  for an instance with `HAL_DATA_DIR`) for 30 minutes or so, at most 8 hours, then stops by itself;
  the file is kept under about 40 MB.
- Panics are logged to `~/Library/Logs/<app name>/panic.log` (Halicarnassus or Halicarnassium)

## Requirements

- macOS with Xcode installed
- Rust 1.100+ with the WebAssembly target (`rustup target add wasm32-wasip2`) to build the
  app from source; a bundled app can install its own toolchain (see above)
- Claude Code CLI on `PATH` (or set `CLAUDE_BIN=/path/to/claude`)

## Run

```sh
cargo run --release -- /path/to/project   # defaults to the current directory
```

The first launch builds all plugins (a second or two); after that they load from a compiled cache
instantly. To build `Halicarnassium.app` (icon and prebuilt plugins
included) in `target/release/`:

```sh
./scripts/bundle.sh && open target/release/Halicarnassium.app
```

Keys: `⌘K` palette · `⌘,` settings · `⌘B` sidebar · `⌘D`/`⇧⌘D` split the pane ·
`⌘⇧E` files · `⌘Z` reopen a closed pane · `⌘⇧T`/`⌘⇧W` new/close workspace · `⌘N` the pane shows its picker instead (Enter: a new thread there; Esc goes back) · `⌘O` open folder · `⌘L` composer · `Esc` interrupt · `⌘⌥R` reload all plugins.
Change any of them, the composer's send/queue/newline keys included, in **Settings →
Keybindings**: press the new shortcut (chords too); a command can have several. Your choices are
saved in `ui.json` in the data folder. Plugins add their own with commands' default keys.

## Releases and updates

Releases are built by GitHub Actions. Every push to `main` refreshes a **Next release** draft on
GitHub (`.github/workflows/release-notes.yml`): a summary kept between pushes, then the commits
since the last `v*` tag. A release is started on `main` with a version
(`gh workflow run release.yml -f version=X.Y.Z`, or Run workflow on GitHub). It builds the app
on macOS for that version (`.github/workflows/release.yml`), signs it ad hoc, tags the commit
`vX.Y.Z` and publishes the draft as that release, with `Halicarnassus-macos-arm64.zip`
attached. It runs on `main` rather than on a pushed tag so it shares `main`'s cargo cache: GitHub
won't let one tag's run restore another tag's cache. `scripts/release-notes.sh` reads and edits
the draft.

A copy built that way updates itself (`src/updater.rs`). It looks for a newer release a minute
after starting and every 4 hours after that, using the token `gh auth token` gives it (the repo
is private). When it finds one it shows a toast, and the About card offers to install it:
install downloads the zip, puts the app in place of the running one and restarts in place.
Settings → About → Updates turns checking off. `hal update` shows the same state. A copy built
from source (`cargo run`, `scripts/bundle.sh`, `scripts/install.sh`) never updates itself.
Unzip a first download, then right-click → Open: an ad-hoc signature only satisfies Gatekeeper
for files that weren't downloaded by a browser.

A copy built from source is **Halicarnassium**, like Chromium next to Chrome. It has the icon
lit in a pale blue light (`assets/AppIcon-pale-blue.icns`), its own bundle ID
(`dev.halicarnassus.source`), its own data folder
(`~/Library/Application Support/Halicarnassium`) and its own logs. So it can be installed
(`scripts/install.sh` puts it in `/Applications/Halicarnassium.app`) and run beside a release
without either touching the other's threads, settings or `hal` socket. `build.rs` picks the
name: a build with `HAL_RELEASE_VERSION` set is Halicarnassus, any other is Halicarnassium.
Plugins read it with `host::app_name()`.

**Settings → Appearance → App icon** picks the icon either copy shows: Original (warm light),
Pale blue or Blueprint. Each can also be picked from ⌘K ("App icon: …"). The choice shows in
the Dock and ⌘Tab while the app runs, and in the app (`icon("halicarnassus")`). Finder and
Spotlight keep the bundle's own icon. All three come from one render (`scripts/make-icons.sh`,
with `scripts/render-icon.swift` and `scripts/blueprint-icon.swift`). In-app icons are resized
for the size they're drawn at, because GPUI shrinks images without mipmaps and fine lines
alias.

**Settings → About → Data folder** lets either copy use the other's data folder instead of its
own, to carry on its threads. For example, Halicarnassium can use Halicarnassus's threads,
settings and plugins. The choice is a file beside the folders
(`~/Library/Application Support/<app name>.data-folder`, read by the `hal` CLI too). Switching
relaunches the app for real, because live sessions belong to the folder they started in: turns
in progress and terminals stop, and threads resume when messaged. Two copies never run on one
folder at once. The copy answering on the folder's socket has it, so a switch to a folder in use
is refused, and a launch onto one shows an alert and quits before touching anything
(`src/data_folder.rs`, `refuse_if_data_folder_in_use` in `main.rs`). `HAL_SUPPORT_DIR` moves
both folders somewhere else, for testing the switch.

## Layout

```
src/
  main.rs              app bootstrap and window
  app_state.rs         projects, threads, active thread, persistence (no UI)
  thread.rs            conversation model: transcript items, streaming, permissions
  claude/              stream-json protocol and the CLI child process
  store.rs, project.rs, attachments.rs
  log.rs               the app's and plugins' logs (`hal log`), in memory; to disk only when allowed
  textfiles.rs         files plugins open: background line index, reads by line range, search, follows growth
  http.rs              plugins' HTTP(S) to local servers ("local-network"): a thread per request, streamed
  highlight.rs         syntax highlighting (syntect grammars) for file views and code blocks
  plugins/
    runtime.rs         wasmtime, WIT bindings, time-limited calls
    output.rs          a plugin's stdout and stderr, on their way to its log
    host_api.rs        the functions plugins import
    registry.rs        loaded plugins, events, effects, keybindings, theme
    manager.rs         discover · build · watch · hot-swap · customize · create
    view.rs            plugin nodes → GPUI elements (lists, slots, overlays, selection)
    vector.rs          vector scenes plugins set, drawn as GPUI paths by `image("vector:…")`
    inputs.rs          native text inputs owned by plugins
    root.rs            window root: layout, modal, build splash, rescue screen
    config.rs          layout / disabled choices (ui.json), plugin storage
    screen.rs          what's shown where, focus, the catalog
    recent.rs          where the user went lately (visit / recent), for ⌘K and pickers
    toolchain.rs       finding, installing and removing the Rust used to build plugins
    upstream.rs        merging app updates into your copies of built-ins; the user SDK copy
    skill.rs           the halicarnassus:ui-plugins skill every session can load
    cli.rs             the socket `hal` talks to, and its commands
    cli_log.rs         `hal log`
  bin/hal/             the `hal` CLI (a thin client of cli.rs; also the sessions' hooks)
  locations.rs         data folder and socket path (shared with bin/hal/)
  ui/                  primitives: text_input, markdown, selection, icons, theme,
                       terminal, file_view (the huge-file viewer), backdrop (glass),
                       webview (web pages: WKWebView over a plugin's node)
  dev.rs               env-driven test hooks
  handoff.rs           restarting in place (hal restart, ⌘⌥⇧R)
plugins/
  sdk/                 hal-sdk crate (no dependencies) + wit/halicarnassus.wit;
                       gen/ regenerates src/bindings.rs after WIT changes
  layouts/ sidebar/ conversation/ composer/ palette/ plugin-manager/ terminal/ files/ themes/
  settings/
```

## Restarting in place

Published changes to plugins hot-reload, but changes to the native host (`src/`) need the app restarted.
`hal whoami`'s `host:` line says which applies: it lists the host files (`src/`, `build.rs`,
`Cargo.*`, `assets/`, the WIT, `bundle.sh`) changed between the commit the app was built from
and its source tree, uncommitted changes included.
`hal restart` (or ⌘⌥⇧R) does that without stopping anything. The app `exec`s whatever binary is
at its path now, in the same process. Conversations' `claude` processes and plugin terminals keep
running, including turns in progress and pending permission prompts, and the window comes back
where it was. So the loop for host work is `scripts/bundle.sh` and then `hal restart`.

The pid stays the same, so the processes remain the app's children, and their pipes stay open
across the `exec`. Everything that lived only in memory goes through a handoff file in the data
dir (`src/handoff.rs`): each process's descriptors and unread output, mid-turn streaming state,
plugins' `save_state` and session store, and the window bounds. Output readers are paused
between reads first, so nothing is lost or seen twice. If the restart fails, the app carries on
as it was.

## Scripted testing

`src/dev.rs` drives the app from environment variables, and `HAL_SCREENSHOTS` writes rendered
frames to PNG. Like `hal screenshot`, the app renders these itself (the default `window-capture`
feature): no Screen Recording permission, which macOS would tie to each ad-hoc signed build anyway.

```sh
cargo build
HAL_DATA_DIR=/tmp/hal-test HAL_MODEL=haiku HAL_AUTOSEND='Run ls' \
HAL_RUN="10:hal.palette/open" HAL_SCREENSHOTS="8:/tmp/a.png,12:/tmp/b.png" HAL_EXIT_AFTER=13 \
  ./target/debug/halicarnassus /path/to/project
```

Also `HAL_INSTALL_TOOLCHAIN_AT` (with `HAL_NO_SYSTEM_RUST=1` to ignore your own Rust), `HAL_EFFORT`, `HAL_MODE`, `HAL_LAYOUT`, `HAL_INPUT` (set a plugin input's text),
`HAL_CUSTOMIZE`, `HAL_CREATE`, `HAL_APPROVE_AT`, `HAL_EXPAND_TOOLS_AT`, `HAL_INTERRUPT_AT`, `HAL_TRACE_VIEWS`,
`HAL_FLOAT` (the window floats in a corner without taking the keyboard, so it keeps drawing
while you work elsewhere) and `HAL_NO_VIEW_CACHE` (draw every view on every frame, to tell
a missing invalidation from other bugs). Set
`HAL_DATA_DIR` to keep test runs (and their plugin folder) away from your real data.
`HAL_AS_INSTALLED=1` makes a bundle built on this machine behave like a downloaded one (built-ins
come from the bundle and Customize copies them), for testing updates: run a copy of the bundle,
customize a plugin, then edit the copy's `Contents/Resources/plugins/` and relaunch.

## Notes

- GPUI is pinned to a Zed `main` commit; bump `rev` in `Cargo.toml` deliberately.
- `gpui_platform` needs `font-kit` on macOS or no text renders; `runtime_shaders` avoids needing
  Xcode's separately downloaded Metal toolchain.
- Changing the WIT file means regenerating the SDK bindings
  (`cargo run --manifest-path plugins/sdk/gen/Cargo.toml`), then rebuilding the host; the app
  rebuilds plugins itself. A plugin built against a different contract fails to load with a link
  error rather than misbehaving.
