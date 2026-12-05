# Remote panels: a paired computer's panels drawn by that computer (T-4e3o)

Status: design, revised 2026-12-02 after an adversarial review (`hal.codex:gpt-6.2-astra`,
thread 83808242, "Design review: remote panels drawn by the paired computer") and the
user's decisions on access, automatic panels and the first panel.

Terms: **A** is the Mac you sit at (the client). **B** is the paired computer whose threads A
shows (the server, a Mac or a headless Linux box).

## The problem

A already pairs with B (`docs/design/desktop-remote-client.md`) and shows B's projects and
threads in the sidebar, the conversation and the composer. Every other panel runs **on A**
against a remote id and finds nothing:

- Background and Agents are empty: `thread-tasks` and `task-report` return nothing for a
  remote thread (WIT, "remote threads" notes), and `stop-task` has no remote path.
- Files, Changes, Git history, Terminal and the viewer say `remote::NOT_HERE`, by the
  local-I/O boundary.
- Tasks, Usage, Schedules and B's project plugins aren't reachable.

The phone has none of these gaps: it **mounts B's own plugin views**
(`docs/design/phone-plugin-views.md`). The plugin renders on B against B's threads and disk,
and its node tree goes over the wire in the protocol's own schema (`ViewNode`,
`src/remote/view_nodes.rs`), not a phone-specific format.

## Decisions

- **B draws its own panels for A, with their desktop layout,** and A draws the tree with its
  own renderer (the user, 2026-12-02). Rejected: routing `thread-tasks`, `task-report` and
  `stop-task` over the protocol. That fixes only Background and Agents, and the file-backed
  panels can't work on A at all.
- **Pairing a computer gives it panels; no separate switch** (the user, later on 2026-12-02,
  reversing a per-device "Can use panels" switch built in 1a before it merged). A paired
  computer can already start threads on B and drive its agents, which run as the user with a
  shell, so a second gate in front of panels protected little. Pairing a computer shows a
  warning instead ("This computer will be able to use this Mac's threads and panels, as if
  you were sitting at it"), and unpairing takes it back. Phones never get desktop panels.
- **Every desktop panel is offered automatically, with an opt-out** (the user, after the
  review; this reverses an earlier opt-in decision the same day). Phones need opt-in because
  they need a separate layout; a computer uses the desktop layout the panel already has. The
  reasons that looked like they needed per-panel work don't:
  - **Context** (Files picks its project from `workspace::here()`, falling back to the active
    thread, `plugins/files/src/pane.rs:116`) is fixed once, in the host: see "Context".
  - **Shared presentation state** (Background's selection, Agents' open agent, kept per
    thread) is **mirrored** between B's window and A's view, as it already is between two
    panes of one panel on one Mac. Agents' requests during render follow that shared state
    (`plugins/agents/src/lib.rs:361`), so both sides agree. Per-view state is a later
    improvement, not a requirement.
  - **Plugin quirks** (Background caching B's key chords) are fixed in that plugin.

  A panel that can't work remotely opts out (WIT `surface-info.computers: bool`, true unless
  the SDK's `.not_on_computers(panel)` sets it false).
- **Background first, with the main built-ins checked in the same stage** (the user, after
  the review). Background is built end to end: pairing, two panes on the same thread,
  reconnect and idle behaviour. Agents, Changes, Files, Git history and Tasks are each checked
  against it in stage 1, and fixed or opted out, rather than assumed to work.
- **The local-I/O guard stays.** If B is older or offline, A keeps today's panels, which say
  why: "not supported by that computer" or "offline". A qualified path never resolves on A.

## Shape

```mermaid
sequenceDiagram
    participant D as A: drawer / pane picker
    participant V as A: PluginView, remote source
    participant M as A: mount store (crates/remote-client)
    participant R as B: src/remote/views.rs
    participant P as B: plugin (WASM)
    D->>V: open remote:<B>:panel:hal.background/x {thread: T on B}
    V->>M: mount (owner B, reference, context, size)
    M->>R: MountView {form_factor: Desktop, thread: T}
    R->>R: a paired computer? catalog for this connection offers it? scope?
    R->>P: render(view-info: desktop, view id, thread T)
    P-->>R: nodes
    R-->>M: Event::View {rev, nodes}
    M-->>V: checked tree (t::Node), resources scoped to the mount
    V->>M: ViewAction / ViewInput / ListRows / ViewCommand
    M->>R: … rechecked against the pairing and the tree
```

### Access (B)

- B records at pairing whether a device is a computer. A computer's connections get
  `Feature::DesktopViews`; a phone's never do, whatever it asks for. A device paired before
  this landed has no kind yet: it learns it once, from its next hello, and keeps it, so a
  known phone can't later become a computer.
- Pairing a computer warns, in Settings' pairing prompt and in `hal remote pair` on a headless
  B: the computer will be able to use B's threads and panels as if sitting at it. Unpairing
  ends its connections and mounts.
- B checks on every mount, slot child, action, input, row request, command and resource read
  that the connection is a paired computer's, not only at mount. The tree allowlist proves an
  action was drawn, not that the device may do it.
- Whatever the device, a remote view never reaches B's Settings, never calls a built-in-only
  host function, and never gets a capability prompt (declined, as for a phone).

### Catalogs per connection (B)

Today one catalog feeds Welcome, every connection's updates, mount checks and pruning
(`src/remote/mod.rs:704`, `src/remote/views.rs:214`). It splits:

- **The phone catalog** stays exactly as it is, with its fields and semantics.
- **The computer catalog** goes only to connections granted `DesktopViews`. It lists what
  B's own window would offer: every panel B's pane picker would list, and every extension of
  B's drawer and other extension points, with each extension's point, summary panel and
  order. It's built from the plugin registry (loaded plugins' surfaces and extensions), never
  from a window or layout, so a headless B serves the same catalog. A places them exactly as
  B's window would, so placement needs no new declaration. `PanelOffer` gains
  those as optional fields. Windows, layouts, `desktop: false` panels and panels with
  `computers: false` are never offered.
- The computer catalog also lists what B's plugins published for B's own pane picker
  (`publish-catalog`: open items, plus `<kind>:new` launchers whose entry sets
  `resolves-in-place: true`, such as Changes' and Git history's; `terminal:new` stays
  refused: A offers "New terminal on B" itself, see desktop-remote-terminals.md), as `entries` with their reference, title, icon, detail and a project plugin's
  project. B
  rebuilds it when they change, not per connection. A's picker lists them under B in place of
  A's own entries of the same kinds, opening `remote:<B>:<reference>` with the workspace's
  context (stage 1c). A mount of such a reference goes through B's check for references, as
  a file a remote view opened does. B's mount check applies the same launcher rule as its
  catalog.
- Every send, mount and prune picks the connection's own catalog. A test runs an old phone
  and a new desktop on one B at the same time, across a hot swap and a restart in place
  before plugins load.

### Mounts (A)

- **An explicit owner, not a props heuristic.** A remote panel is a reference of its own:
  `remote:<server>:panel:<plugin>/<panel>`. It carries a typed context (B's own thread and
  project ids, not A's qualified ones) and opaque props, and it's persisted that way in tabs
  and recents. The host resolves it **before** looking up a local plugin, so a plugin installed
  only on B works (the local lookup in `src/plugins/view.rs:2110` is never reached).
  Resource references B's panels open (a file, a terminal) get the same form.
- **Where they appear.** For a thread or project on B, A's conversation drawer and pane
  picker list what B's computer catalog places there, instead of A's local extensions
  (`plugins/conversation/src/drawer.rs:69`, `plugins/layouts/src/tiling/picker.rs:197`). App
  panels of B appear under B's section in the sidebar. The transcript and composer stay as
  they are, local, through the thread API.
- **Slot children** resolve through their parent mount and inherit its owner and context; B
  checks them against the parent's tree as it does for phones.
- **The mount store moves to `crates/remote-client`.** The protocol part of
  `mobile/core/src/mounted.rs` moves (remounts, `not_offered` waits, slots, row and input
  bookkeeping); the phone layer keeps its UniFFI model on top and its behaviour (phone form
  factor on remount, input replay). The store keys everything by server, connection generation
  and mount. A fresh Welcome remounts parents before children, revalidates slots, and drops old
  rows, commands and resources. Late replies to an older connection are rejected. Forgetting B
  clears its mounts, cached trees and persisted tabs.
- **Offline:** the view keeps its last tree, greyed. Every interaction is disabled, keys,
  drops and delayed callbacks included.

### The renderer: a source-aware `PluginView` (A)

Replacing `refresh` and `fire` isn't enough. Every operation that names a resource goes
through the view's source:

| What | Local view | Remote view |
|---|---|---|
| Tree | `render_view` | the mount's latest tree, checked with the same validator (`src/plugins/view.rs:320`) |
| Events | `registry::dispatch` | the mount's requests |
| List rows | `render-item` in local WASM | `ListRows` for visible rows, asynchronously; bounded retention |
| Terminals | the local PTY widget | a read-only adapter over `TerminalScreen` (stage 1) |
| Files | the local file viewer | a read-only adapter over `FileLines` |
| Vector scenes | the local registry | namespaced by connection and plugin |
| Images | local paths | B's image refs through `src/computers/images.rs` |

Local fallbacks are unreachable from a remote view. A test uses a server-only plugin and
deliberately identical plugin, process and file ids on A and B.

### Context (B)

While B renders a remote view, dispatches one of its events, or runs a timer or worker reply
whose origin is that view, the host answers the calls that mean "where am I" from the view's
mounted context, not from B's window. That covers `workspace::here()`, `active-thread`, and
the focused place. A Files pane A opened for project X on B shows X, whatever B's window is
looking at. No plugin changes for this.

### Shared state (plugins on B)

One plugin instance on B serves its own window and every remote view; there's no instance
per computer. Presentation state a plugin keeps per thread or per plugin is mirrored between
B's window and A's views of the same thread, as between two local panes. Unmount, disconnect
and a plugin swap release the view's interests, timers and pending work (the host does this
already for phone views, `src/remote/views.rs:610`). Per-view presentation state is a later
improvement. A test shows B's window and two of A's panes on the same thread, and checks that
they agree and that nothing loops.

### Effects and their origin (B)

Every dispatch from a remote view carries an origin: connection, generation and view. So do
renders, and the timers and worker replies they arm. Each effect has one disposition:

| Effect | From a remote view |
|---|---|
| Data on B (start a thread, stop a task, write storage) | as usual on B, after the pairing check |
| `copy-to-clipboard` | A's clipboard |
| `copy-image-to-clipboard` | A's clipboard, by a bounded image ref |
| `open` of `thread:<id>` | A opens the qualified remote thread |
| `open` of a panel or file on B | A opens it as a remote mount of B |
| `open-url` | A's browser, `http(s)` only |
| `scroll-to-node`, `scroll-to-child`, `focus` | that view on A, by mount and node |
| notifications, toasts | A shows them, naming B |
| `open-modal`, window moves, screenshot, reveal in Finder | dropped |
| capability prompts | declined, as for a phone ("allow it on that computer first") |

Effects are validated at delivery. If the view was unmounted or its connection replaced, the
effect is dropped. A flow that needs a confirmation keeps it, or is disabled. A test switches
panes and unmounts while a delayed `open` is on its way.

### Keys (A)

- A's keymap picks a **logical** key or command id (`<plugin>/<name>`); the remote view gets
  that id (`ViewCommand`, or a new `ViewKey` for view keys), never a chord. So a rebinding in
  A's `ui.json` works, and B's bindings don't matter. Background caches B's resolved chords
  today (`plugins/background/src/lib.rs:425`); it moves to logical keys in stage 1c.
- B's declarations come with the catalog and bind only while that remote view is focused,
  never globally.
- Text inputs keep A's input interception, IME, edit and reset ordering, and native editing
  shortcuts. Inputs are keyed by mount and input id, so a local and a remote copy of the same
  panel never share text, focus or typing (`src/plugins/inputs.rs:101`,
  `src/plugins/view.rs:2749`).

### Fidelity

- Hover **styles** paint on A from the tree. Each behaviour that carries a payload gets its
  own wire support or is suppressed with a fallback: hover callbacks, slider values, split
  commits, followed drags, intercepted keys, reference drops. B never accepts an arbitrary
  key or action suffix on the strength of a node id.
- Finder drops (`DropFiles`) aren't sent: A's paths mean nothing on B. Copying files between
  computers is a separate feature.
- Web views, backdrops and glides are local attachments: they're suppressed until a panel
  needs them.
- New wire fields are optional and granted per connection; an older phone ignores them.

### Performance

- Rows are bounded by what's visible plus a small margin, on both sides. A rebuild re-renders
  only the rows A holds, not every row ever sent (`src/remote/views.rs:1056`).
- Resizes and edits are coalesced. Off-screen mounts are released. A notifies only the view
  whose tree changed. Decoded trees and caches are bounded across all panes.
- Acceptance: idle A and B, with remote panels open, show no repeated flushes or redraws
  unless a timer is visible. Under load (a scrolled, large Changes list and an unrelated
  streaming thread), measure main-thread time, draws, rows rendered, bytes sent and
  reconnects on both sides, with release builds. A slow peer mustn't make B drop the
  connection on a burst.

## Stages

1. **Remote panels, Background end to end** (T-4e3o's first milestone). It splits into
   three parts:
   - **1a, B:** the computer pairing warning, `DesktopViews`, per-connection catalogs
     from B's own picker and extensions, desktop mounts, context from the mount, effect origin
     and dispositions, pairing rechecks, bounded rows, and the `computers` opt-out field.
   - **1b, A:** the mount store in `crates/remote-client`, the remote reference and its
     persistence, the source-aware `PluginView` with its read-only terminal and file adapters,
     drawer and picker listing from B's catalog, offline, forget, and logical keys.
   - **1c, built-in panels:** Background on logical keys and the acceptance tests above; then
     Agents, Changes, Files with the viewer (opening through the mount), Git history and
     Tasks checked on a real pair of instances, each fixed or opted out.

   1a and 1b meet at the protocol crate; 1c needs both.
2. **Per-view presentation state,** so A and B can select independently, if mirroring turns
   out to get in the way.
3. **Fidelity:** hover callbacks, sliders, split commits and drags within one computer.
4. **Interactive terminals:** input, resize and streaming, for paired computers. See
   [desktop-remote-terminals.md](desktop-remote-terminals.md): stage 1 is built.

The `NOT_HERE` guard stays at every stage, for older and offline servers.
