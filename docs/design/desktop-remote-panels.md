# Remote panels: a paired computer's panels drawn by that computer (T-4e3o)

Status: draft, 2026-12-02, for an adversarial review before it's split into stages.

## The problem

The desktop already pairs with another Halicarnassus (`docs/design/desktop-remote-client.md`)
and shows its projects and threads in the sidebar, the conversation and the composer. Every
other panel runs **on this Mac** against a remote id and finds nothing:

- Background and Agents are empty: `thread-tasks` and `task-report` return nothing for a
  remote thread (WIT, "remote threads" notes), and `stop-task` has no remote path.
- Files, Changes, Git history, Terminal and the viewer say `remote::NOT_HERE` ("its files
  aren't on this one"), by the local-I/O boundary.
- Tasks, Usage, Schedules and any project plugin of the other computer aren't reachable.

The phone has none of these gaps. It doesn't get task data: it **mounts the server's own
plugin views** (`docs/design/phone-plugin-views.md`). The plugin renders on the server against
its own threads and disk, and its node tree goes over the wire in the protocol's own schema
(`ViewNode`, `src/remote/view_nodes.rs`). Inputs, lazy lists, overlays, splits, slots,
read-only terminals and files, commands, images and vector scenes all already work that way.

## Decision (with the user)

Do what the phone does: **a panel shown for a thread or project on another computer is drawn
by that computer**, with the plugin's **desktop** layout, and this Mac draws the tree it sends
with its own renderer. New panels then work remotely with no per-panel work, and the server's
plugins (its versions, its project plugins) are what draws.

Rejected: routing `thread-tasks`, `task-report` and `stop-task` over the protocol so the local
Background and Agents panels work. That fixes two panels; every other panel would need its own
routing, and the file-backed ones can't work locally at all.

## Shape

```mermaid
sequenceDiagram
    participant L as This Mac: layouts / drawer
    participant V as This Mac: PluginView (remote source)
    participant S as Session (crates/remote-client)
    participant R as Server: src/remote/views.rs
    participant P as Server: plugin (WASM)
    L->>V: mount panel:hal.background/x {thread: remote:S:T}
    V->>S: MountView {show, props, size, form_factor: Desktop, thread: T}
    S->>R: MountView
    R->>P: render(view-info: desktop, thread T)
    P-->>R: nodes
    R-->>S: Event::View {rev, nodes}
    S-->>V: nodes (wire → t::Node)
    V->>V: draw with the usual renderer
    V->>S: ViewAction / ViewInput / ListRows / ViewCommand / ViewKey
```

### Where the swap happens (this Mac)

- **One rule, in the host:** when a pane or slot mounts a `panel:` reference whose `thread` or
  project context is a qualified remote id (`remote:<server>:…`), and that server grants the
  new feature (below), the `PluginView` gets a **remote source** instead of the local plugin.
  Layouts, the conversation drawer and pane pickers don't change; the drawer's sections and the
  pane picker list what the **server's** catalog offers for that thread or project.
- `PluginView` today pulls nodes from `render_view` (`src/plugins/view.rs`, `refresh`) and
  pushes events through `registry::dispatch` (`fire`). The remote source replaces those two
  ends: nodes come from the session's last `Event::View` (converted back to `t::Node`), and
  every event the view fires goes out as the matching request. Everything between (layout,
  lists' scroll state, splits, overlays, hover, focus rings, theme tokens) stays the
  renderer's own.
- **The mount bookkeeping moves to the neutral crate.** Remounting after a reconnect, views
  waiting for a catalog (`not_offered`), slots and their children live in
  `mobile/core/src/mounted.rs` today, in the phone layer. Move the protocol part into
  `crates/remote-client`, as stage 1 of the remote client did for transcripts; the phone layer
  keeps its UniFFI model on top.
- Offline: the view keeps its last tree, greyed, inert (as a remote transcript does), and
  remounts on reconnect.
- An older server (no feature) keeps today's behaviour: the local panel with `NOT_HERE` or
  empty.

### The protocol (`crates/remote-proto`)

All additive; `PROTOCOL` stays 2.

- **`Feature::DesktopViews`**, asked for only by a `Feature::Computer` client. Granted, the
  server:
  - accepts `form_factor: Desktop` mounts (refused today: "a phone's view never gets the Mac
    window's layout"), top-level and in slots;
  - offers **every** panel with a desktop layout in the catalog for that connection (not only
    `form-factors` with `phone`), with its scope, except windows, layouts and `desktop: false`
    panels. A panel that never declared a scope needs one; see open question 3.
- **What the wire drops today and a desktop needs**, as optional fields an older phone
  ignores (`src/remote/view_nodes.rs`): a node's `hover` style, the `Cursor`, `FontFamily`
  and `Halo` styles (a halo node is sent as an empty container), the `Hover`, `Drag`, `Drop`,
  `DragReference`, `DropReference` and `DropFiles` events, and `intercept` keys on inputs.
  `WindowDrag` stays dropped. The review should list anything else `PluginView` draws that
  the wire can't carry (glides, backdrops, web views).
- **Keys.** Plugin keys are declared in manifests and bound by this Mac's keymap (`ui.json`
  rebinds them). A remote view sends its plugin's key and command declarations with the
  catalog; this Mac binds them while that view is focused, under the same ids, so a user's
  rebinding of `hal.background/stop` applies to remote Background too. A bound key goes out as
  `ViewCommand` / a new `ViewKey`. Unbound typing goes to the focused input as `ViewInput`.
- **Effects of a remote view's dispatch, on this Mac** (the phone table, extended):

| Effect | From this Mac's remote view |
|---|---|
| `copy-to-clipboard`, `copy-image` | this Mac's clipboard |
| `open` of `thread:<id>` | open the qualified remote thread here |
| `open` of `panel:`/`file:` on that computer | open it here as a remote panel (a remote viewer for a file) |
| `open-url` | this Mac's browser |
| `scroll-to-node`, `scroll-to-child`, `focus` | sent to the view; applied here |
| `open-modal`, window moves, screenshot | dropped |
| `notify`, toasts | this Mac shows them, naming the computer |
| capability prompts | declined, as from a phone ("allow it on that computer first") |

### The server (`src/remote/views.rs`)

- Mostly as is: mount, render on interest changes through `arm_flush` (50 ms at most), whole
  trees, 64 views per connection, the action allowlist, per-view input text, lazy rows,
  terminal screens and file lines read off the main thread.
- **Per-view plugin state.** See open question 1: this is the real cost.

## What isn't free

1. **Desktop layouts assume one window.** Plugins keep desktop state on `self`, shared by all
   desktop views (Background's selection, Agents' expanded rows). Phone views got per-view
   state on purpose (`remote: HashMap<u64, phone::RemotePane>`). A desktop-form-factor view
   from another computer would share, and fight over, the server window's state. Either
   plugins key desktop state by view id (a pass over every built-in, and a rule for third-party
   ones), or the host runs a separate plugin instance per remote computer.
2. **Terminals are read-only over the wire.** A desktop user expects to type into one.
   Interactive terminals (input, resize, streaming) are a separate stage.
3. **Latency.** Every click and every debounced edit is a round trip; hover and scrolling stay
   local. Fine on a LAN; filter-as-you-type over a slow Tailscale path will lag.
4. **Trust.** A paired phone reaches only opted-in panels. A paired computer would reach every
   panel: commit with Changes, delete with Files, run things from Tasks. Pairing a computer
   becomes as strong as sitting at it.
5. **Cost on the server.** Each remote view adds a plugin `render` when its interests change,
   and whole-tree sends. A Background panel streaming output, or Changes on a big diff, is the
   case to measure.

## Open questions for the review

1. Per-view state: plugin changes (view-keyed desktop state) or one plugin instance per remote
   computer? Memory, storage and worker sharing, timers, hot swap.
2. Is "remote context in props ⇒ remote source" the right switch, or should remote panels be
   explicit references (`remote:<server>:panel:<plugin>/<panel>`) that layouts persist?
3. Desktop panels with no declared scope (`app`/`project`/`thread`): how does the catalog
   place them for a computer?
4. Trust: should a computer pairing say what it allows (read-only panels, all panels), or
   ask on the server the first time a computer mounts a panel that acts?
5. Anything that breaks for an older phone or an older server, or for a client paired with
   both.
6. A simpler design that gets the same result.

## Stages (draft, after the review)

1. Neutral mount bookkeeping in `crates/remote-client`; wire → `t::Node`; the remote source in
   `PluginView`; read-only (no actions). Background and Agents visible.
2. Actions, inputs, lists, commands, keys, effects; the catalog for computers; per-view state.
3. The wire fields desktops need (hover, cursor, fonts, drag and drop).
4. Files, Changes, Git history, viewer: drop their `NOT_HERE` paths when the server draws them.
5. Interactive terminals.
