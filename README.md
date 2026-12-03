<p align="center">
  <img src="assets/icon.png" width="128" alt="Halicarnassus" />
</p>

<h1 align="center">Halicarnassus</h1>

<p align="center">
  <strong>A native macOS workspace for coding agents.</strong><br />
  Built in Rust with <a href="https://gpui.rs">GPUI</a> — as simple as a single chat, or as dense as a full tiled cockpit.
</p>

<p align="center">
  <a href="https://github.com/hali-hq/halicarnassus/releases">Download</a> ·
  <a href="#features">Features</a> ·
  <a href="#simple-or-complex">Layouts &amp; Workspaces</a> ·
  <a href="#install">Install</a> ·
  <a href="#shortcuts">Shortcuts</a> ·
  <a href="CONTRIBUTOR.md">Contributing</a>
</p>

<p align="center">
  <img src="assets/screenshots/workspace-dark.png" alt="Halicarnassus workspace in dark mode showing sidebar, conversation with Mermaid diagram, and tabbed Rust file viewer" />
</p>

## Features

- **All your coding agents in one place** — Run conversations with **Claude Code**, **OpenAI Codex**, **Google Antigravity**, and **local models** (Ollama or any OpenAI-compatible server), complete with model and effort pickers, permission controls, context meters, and inline approval cards.
- **Simple when you want it, powerhouse when you need it** — Stay in a single distraction-free pane with Focus mode (`⇧⌘F`), or split horizontally and vertically into nested tiling layouts, tabs, and **project-tagged workspaces** (`⌘1`–`⌘9`) that each remember their own panes, sidebar visibility, and default project.
- **Built-in developer tools** — Work beside your agents with a fast file viewer, file tree, git diffs and commit history, GitHub pull requests, integrated terminals, a native WebKit browser, full-size media previews, and native Mermaid & Vega-Lite charts.
- **Everything you see is a live plugin** — Every panel, layout, theme, and provider is a sandboxed WebAssembly plugin. Open **Settings → Plugins** — or just ask an agent in any thread to tweak a panel or build a new one — and watch the window hot-swap while you keep working.
- **Native speed, tailored to you** — GPU-accelerated rendering, `⌘K` command palette, rebindable shortcuts, **Dark**, **Light**, **OLED Black**, and **Glass** themes with custom fonts and blur, desktop notifications, and scheduled background runs.

<h2 id="simple-or-complex">Simple or complex — your call</h2>

Start with one quiet thread, or arrange arbitrary horizontal and vertical splits across multiple project workspaces — each with its own layout, tabs, and sidebar state.

<p align="center">
  <img src="assets/screenshots/tiling-complex.png" alt="Complex nested horizontal and vertical tiling with conversation, Git history, code viewer, file tree, and live git diff across project-tagged workspaces" />
  <br />
  <sub><strong>Nested horizontal &amp; vertical tiling</strong> — conversation, Git history, Rust code, live diff, and file tree side by side inside a project-tagged workspace</sub>
</p>

<table>
  <tr>
    <td width="50%" align="center">
      <img src="assets/screenshots/focus-mode.png" alt="Focus mode showing a single centered conversation with zero chrome" />
      <br />
      <sub><strong>Focus mode (<code>⇧⌘F</code>)</strong> — strip everything away down to a single centered conversation</sub>
    </td>
    <td width="50%" align="center">
      <img src="assets/screenshots/workspaces-project.png" alt="Project-tagged workspaces in the title bar with the project assignment popover open" />
      <br />
      <sub><strong>Project workspaces (<code>⌘1</code>–<code>9</code>)</strong> — tag each workspace with a project to scope tabs, layouts, and new threads</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="assets/screenshots/palette-light.png" alt="Warm light theme with the Command Palette open" />
      <br />
      <sub><strong>Light theme &amp; <code>⌘K</code> Command Palette</strong> — jump to threads, files, layouts, and commands</sub>
    </td>
    <td width="50%" align="center">
      <img src="assets/screenshots/appearance.png" alt="Appearance settings showing Dark, Light, OLED Black, and Glass themes" />
      <br />
      <sub><strong>Themes &amp; Appearance</strong> — Dark, Light, OLED Black, and frosted Glass with custom fonts</sub>
    </td>
  </tr>
</table>

## Install

### Download for macOS

1. Download the latest **`Halicarnassus-macos-arm64.zip`** from [Releases](https://github.com/hali-hq/halicarnassus/releases).
2. Unzip and drag **Halicarnassus.app** into `/Applications`.
3. The builds are ad-hoc signed, so macOS blocks the first launch. Open the app once, then go to
   **System Settings → Privacy & Security** and click **Open Anyway**.

Release builds check for updates automatically and can install and restart in place from **Settings → About** without interrupting active conversations.

> **Requirements:** macOS (Apple Silicon) and at least one agent provider — e.g. [Claude Code](https://docs.anthropic.com/en/docs/claude-code), Codex, Antigravity, or a local Ollama server.

<details>
<summary><strong>Build from source</strong></summary>

Requires Xcode and Rust 1.100+ with the `wasm32-wasip2` target (`rustup target add wasm32-wasip2`).

```sh
cargo run --release -- /path/to/project
```

Or build an app bundle (`Halicarnassium.app`, which runs side-by-side with release builds using its own data folder):

```sh
./scripts/bundle.sh && open target/release/Halicarnassium.app
```

See [`CONTRIBUTOR.md`](CONTRIBUTOR.md) for architecture, the plugin SDK, the `hal` CLI, testing hooks, and release details.

</details>

## Shortcuts

Every keybinding can be customized in **Settings → Keybindings** — and holding `⌘`, `⌥`, `⌃`, or `⇧` shows a live shortcut cheat sheet.

| Shortcut | Action |
| :--- | :--- |
| `⌘K` | Open command palette |
| `⌘,` | Open Settings |
| `⌘B` | Toggle sidebar (per workspace) |
| `⇧⌘F` | Toggle focus mode (single centered pane) |
| `⌘D` / `⇧⌘D` | Split pane right / down |
| `⌘T` / `⌘W` | New / close tab (or pane) |
| `⌘Z` | Reopen closed pane or tab |
| `⌘⇧T` / `⌘1`–`9` | New workspace / switch workspace |
| `⌘⇧E` | Toggle Files panel |
| `⌘L` | Focus composer |
| `Esc` | Interrupt active agent |

---

<p align="center">
  Interested in hacking on Halicarnassus or writing plugins? Read <a href="CONTRIBUTOR.md"><strong>CONTRIBUTOR.md</strong></a>.
</p>
