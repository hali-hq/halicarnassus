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
  <a href="#remote">Remote access</a> ·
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
- **Your agents, from anywhere** — Run Halicarnassus on a Linux server or leave it open on a Mac. Work with its threads and panels from another computer or your phone over an end-to-end encrypted connection. See [Remote access](#remote).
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

<h2 id="remote">Remote access</h2>

Keep your agents running on a server and drive them from wherever you are. On Linux, Halicarnassus runs without a window (`halicarnassus --headless`) with the same threads, agents, plugins, and `hal` CLI as the Mac app. A Mac with the app open can share its sessions the same way.

<p align="center">
  <img src="assets/screenshots/remote-dark.png" alt="A paired Linux server named build-box in the sidebar, one of its threads in the middle pane, and its Changes and Git history panes on the right, each marked with the server's initials" />
  <br />
  <sub><strong>A paired server in your window</strong> — its threads, projects and panels beside your own, each marked with its initials</sub>
</p>

Once paired, a remote machine works alongside your local sessions:

- **Threads and projects** — Paired machines appear in their own sidebar section. Start, read, steer, and reply to threads as if they were local.
- **Offline queue** — Messages sent while disconnected wait and go through as soon as you reconnect.
- **Remote panels** — Open panels like Files, Changes, Git history, Tasks, Agents, and Schedules in your own panes, using your Mac's theme and key bindings.
- **Marked by machine** — Every remote pane is marked with the server's initials, so you always know which computer it belongs to.
- **Phone apps** — Android and iOS apps show the same threads and many of the same panels.

### Start a headless server

```sh
# On your Linux server, after unpacking a release:
halicarnassus --headless                 # run without a window (or use systemd)
hal project add ~/code/my-app            # add a project to share
hal remote on                            # allow paired devices to connect
hal remote pair                          # print a QR code and pairing link
```

Scan the QR code in the phone app, or paste the link into **Settings → Remote → Add a computer** on another computer. Confirm that both screens show the same six digits to finish pairing.

To share from a Mac instead, use **Settings → Remote**. See [`docs/linux-server.md`](docs/linux-server.md) for the full Linux setup (install, systemd, Tailscale, and projects).

### Secure by design

- **Verified pairing** — Pair a device once with a one-time QR code or link, then match a six-digit code on both screens to block interception. Pairing a computer also warns you up front that it can use the server's threads and panels as if you were sitting at it.
- **Per-device tokens** — Each paired device gets its own secret token in secure storage (such as macOS Keychain). Unpair any device anytime with `hal remote forget` or in **Settings → Remote**.
- **End-to-end encrypted** — Every connection uses fresh session keys mixed with the device's token, keeping traffic private across any network with forward secrecy (Noise `NNpsk0`: X25519, ChaCha20-Poly1305, SHA-256).
- **Private networks only** — Devices connect over your private [Tailscale](https://tailscale.com) network, or over your local network if you turn that on (off by default). No port needs to be open to the internet.
- **You decide, not your agents** — Remote access is turned on and paired from a terminal on the server (or **Settings** on a Mac), never by an agent's `hal` call.

## Install

### Download for macOS

1. Download the latest **`Halicarnassus-macos-arm64.zip`** from [Releases](https://github.com/hali-hq/halicarnassus/releases).
2. Unzip and drag **Halicarnassus.app** into `/Applications`.
3. Open **Halicarnassus** — macOS releases are Developer ID signed and notarized by Apple.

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
