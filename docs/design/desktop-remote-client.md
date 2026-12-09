# The desktop as a remote client (T-km5m, with T-pgrz and T-5myc)

The desktop app pairs with another Halicarnassus, usually a headless Linux server
(`halicarnassus --headless`, docs/linux-server.md), and shows that server's projects and
threads beside its own: in the sidebar, in the conversation view, with notifications. It's
what the phone app does, inside the desktop. Local projects and threads don't change.

Status: built. All five stages landed on `main` by 2026-12-01 (T-4iwo, T-3q0j, T-inue, T-fv8y,
T-iwvq, T-zdxw, T-nj2q, T-vd01; see the history files). Revised after a design review
(2026-11-30, `hal.codex:gpt-6.2-astra`, thread "Design review: desktop as a remote client").
Stage 5 added `Feature::Computer` (a client says it's another Halicarnassus computer) and
keeps pictures attached to remote threads in memory only (`src/computers/outgoing.rs`).

## Decisions (with the user, 2026-11-30)

- **One feature, five stages.** T-km5m (pairing and state), T-pgrz (sidebar section) and
  T-5myc (remote threads in the conversation view) are one feature. It's built in the
  dependency order below; **each stage lands on `main` when reviewed, with a fresh worker
  per stage.** The early stages change nothing users see.
- **Pairing:** Settings → Computers → **Add a computer**: paste the link the server's `hal
  remote pair` prints (or Settings → Mobile's link, for a Mac), then compare the six digits
  both sides show, as the phone does. No QR scanning, no `hal` command for it.
- **Credentials go in the macOS Keychain.** A first for the host. Elsewhere (a Linux desktop
  is unlikely) a 0600 file in the data folder.
- **Always connected while the app runs:** connect at launch, reconnect on network changes,
  with backoff.
- **Plugins see remote threads through the thread API they already use**, with qualified ids
  and additive calls (see The WIT). Existing calls keep their meaning for local threads.
- **The protocol grows** to carry what the desktop's conversation view shows for a local
  thread, as optional fields an older phone ignores; heavy detail loads on demand. Remote
  threads should look like local ones.
- **Nothing remote touches this Mac's disk.** Panels that need the project's files (file
  tree, changes/git, terminals, file viewer, `@` file mentions, local attachments) say "not
  available" for a remote project. Mounting the server's own plugin views, as the phone does
  for Tasks, is a later task.
- **Notifications like local threads:** a remote thread that finishes, fails or needs input
  gets the same toast and unseen dot, naming the server; clicking opens it.
- **Sidebar:** a section per server **below** the local projects: its name, a status dot,
  collapsible; its projects and threads in the same rows as local ones, by activity, pins
  working.
- **Offline:** the section keeps what it last had, greyed and marked offline, and a loaded
  thread stays readable. **Sending while offline is held and goes on reconnect**, as on the
  phone: a held message (or new thread) shows as waiting, can be cancelled, and says whether
  it was sent, is waiting, or failed. What a computer sends stays in memory: nothing of it is
  written to disk. The user's own drafts, half-written answers and a new thread's settings
  (project, model, worktree choice) are saved like a local thread's (#577).
- **Network:** Tailscale, plus the direct local-network path found over Bonjour/mDNS. **Linux
  servers advertise over mDNS too** (today the Linux side is a no-op), so the phone and the
  desktop find a Linux server on the LAN after its address changes.
- **Agents can't reach remote threads:** `hal thread …` refuses a remote id with a note.
  Letting agents drive another machine's threads is T-gfek.

## What exists to build on

- **`crates/remote-proto`**: the wire protocol (requests, responses, events, the encrypted
  channel, pairing, the authenticated digit comparison, address validation). Versioned; new
  optional fields don't break older clients.
- **`mobile/core`** (`hal-mobile-core`): the phone's client, sans-IO: the app supplies sockets
  and timers (`Platform`), the core does WebSocket framing, the handshake, pairing,
  reconnects, and keeps projects, threads and open transcripts. Its public API is phone-shaped
  and lossy (signed item ids, markdown already parsed into phone blocks, UniFFI types): the
  desktop must not consume that layer.
- **The server** (`src/remote/`): answers all of that today; `src/remote/convert.rs` turns
  host items into protocol items.
- **Plugins read threads by id** (`plugins/sdk/wit/halicarnassus.wit`): `threads()`,
  `thread(id)`, `thread-items`, `thread-item`, `send`, `interrupt`, `answer-permission`… The
  sidebar, conversation, composer, layouts, notifications and idle-compact are plugins.

## Shape

### A neutral client crate (stage 1)

Move the wire, session and raw-delta machinery out of `mobile/core` into a new
`crates/remote-client`: connections, framing, handshake, pairing, reconnects, request and
reply bookkeeping, and the raw transcript state (stable `u64` item ids, order, patches). Keep
the phone layer (view conversion, markdown parsing, UniFFI bindings) in `mobile/core`, on top
of it. The desktop consumes raw patches.

The protocol gains, as optional and capability-negotiated fields (old phone with new server,
new desktop with old server, both covered by fixtures):

- **Eager on every item:** stable id, order, a monotonic content revision, row kind,
  collapsed label, status, short preview, streaming flags, display sender, timestamps,
  pending prompt and question with their answers; typed info for grouping and permissions;
  parent links; turn-end message and token count. (Thinking text, tool summary and input
  preview, duration and cost already travel.)
- **On demand:** full tool input and output, sub-steps, diffs, usage breakdowns, image bytes.
  Fetched by server/thread/item/revision, chunked and capped by bytes; a superseded reply is
  dropped; server-computed summaries are kept for truncated JSON. The detail has a loading,
  error and ready state.
- **Seen is separate from subscribing:** opening a thread doesn't mark it seen (today
  `OpenThread` does, including the automatic re-subscribe on reconnect); only a focused visit
  by the user does, through its own request.
- Older phones keep small payloads: the new fields come only to clients that ask for them.

### Transport and credentials (stage 2)

- **One client per paired server**, driven by the host: sockets on background threads with
  read limits, ordered write acknowledgments and cancellable timers on the GPUI executor; one
  background drain per dirty client and one coalesced delivery per affected thread, no idle
  frame clock. Full mode has a 20 s liveness ping: measure idle redraws apart from the
  network wakes it needs.
- **Credentials:** device id and token in the Keychain, keyed by the local profile (data
  folder) and the server's immutable id, never its name. Handle a locked Keychain, a partial
  write, re-pairing, forgetting during a callback, and the server revoking the device. An
  unauthenticated "unknown device" refusal must not erase a valid credential. Pairing links
  and codes never land in settings, saved input, logs or command transcripts. Tests use a
  fake secret store.
- **Pairing** reuses the protocol's authenticated digit comparison, validated addresses and
  the Welcome's server-id check.
- **Discovery:** Bonjour browsing on the Mac; mDNS advertising added on Linux.
- **Hostile servers:** authenticated payloads are still untrusted: limits on total bytes, ids
  and decoded image dimensions; clipboard, open-URL and view effects a server sends are
  ignored outside what this feature uses.
- **Loopback guard:** the server export stays local-only: a desktop never re-exports threads
  it gets from another server, including when two desktops pair with each other.

### Identity and routing (stage 3)

- **Qualified ids:** a remote thread is `remote:<server id>:<thread id>`; a remote project is
  qualified the same way. Local ids are UUIDs and local paths, so nothing clashes; two
  servers with the same thread ids or paths don't clash either.
- **Two seams, not a trait.** Synchronous host reads and the effect dispatcher route by a typed
  target (`Local` or `Remote(server, id)`); local `Thread` and agent sessions stay concrete.
  (A `Thread` trait would still need every WIT adapter and effect arm, and would pull provider
  lifecycle, persistence and history into a client that only receives finished items.)
- **An unknown target is never treated as local.** Remote refs are rejected before the CLI's
  prefix and title matching.
- **Active selection:** today the active thread is an `Entity<Thread>`, so selecting a remote
  id does nothing and the composer can keep targeting the previous local thread. Model the
  displayed and focused target separately from the last local thread, including when there's
  no local project, on restore and with several panes.
- **Existing permission and caller checks** stay in place on routed effects, including
  automated plugin and `hal` input paths.

### The local-I/O boundary (stage 3)

A server's paths are display text, never local file handles. Guarding six panels isn't
enough: plugins read `cwd` and paths in many places. The boundary covers at least:

- files (root from cwd), changes (location and tool items), git-history (indexes the
  directory), terminal (falls back to home), viewer (reads path bytes);
- conversation: attachment images, `Read` tool images, the gallery's local preview;
  markdown's local links;
- composer: thread and plugin mention context expanded on submit, paste, drop and attach;
- layouts and workspace contexts, file watchers, project icon lookup, fallback-to-home paths;
- uploads: an attachment path a server supplies never picks bytes to upload.

Remote images get server-scoped, memory-backed handles (thumbnails too). Internal thread
links and sender/parent ids are qualified; unsupported file and plugin references are inert.
**A test** uses identical local and remote paths and ids and asserts no local reads,
watches, process starts, or unintended context in the outgoing message.

### The WIT

- `threads()` and `projects()` stay **local-only**. (Widening them would let idle-compact send
  `/compact` to remote threads, local mention pickers read remote history, and layout repair
  swap a still-connecting remote pane for a local thread.)
- New, additive: **`remote-servers()`** (id, name, state: connected, connecting, offline,
  unpaired) and **`remote-threads(server)`**, a batch of summaries per project, for the
  sidebar. Identity and existence get their own lookup, which says whether a remote thread is
  removed, offline, pending sync or forgotten.
- **Capabilities:** each thread operation is supported, local presentation only, or
  unavailable for remote threads, and plugins can ask. (Many mutators return unit and can't
  report an error.)
- A host event when servers, their state or their project lists change; streaming updates
  don't go through it.
- Existing records and events don't change shape. A compatibility test loads an
  already-compiled external plugin.
- **As built (stage 3, T-fv8y):** a new `host-event` case would change the event's shape
  (old plugins fail to load, the compatibility test shows), so server changes are
  `channel-changed("hal.remote/servers")`. A remote thread's `thread-info.cwd` is the
  qualified folder `remote:<server>:<path>`, which every folder-taking host call refuses;
  the display path is `remote-thread-info(id).path`. Operations for `thread-support` are
  strings, so new ones add no WIT type. Existence is `thread-presence`.

### Composer and actions (stage 4)

- **New threads:** a server/project-scoped draft until the first submit, which sends
  `NewThread` (it creates and sends in one go); the pane binds to the acknowledged qualified
  id. The draft survives an upload or send failure.
- **Models, efforts and modes** come from that server and project, not `host::models()`.
- **Permission answers** bind to server, thread and numeric item id; stale answers are
  rejected. Unsupported resets (model or effort back to default), outbox actions and slash
  commands are specified, or hidden.
- **Admission at dispatch:** held while offline, with distinct states for already sent but
  unconfirmed and never admitted; recovery reuses the same op; the result shows.
- **Lazy details:** rendering `thread-item` is synchronous and also classifies rows, so it
  never starts unbounded loads; expanding an item requests its detail.

### Transcripts, memory and offline (stage 3 and 4)

- Reference-count visible consumers per qualified thread (today a second open resets the
  core's transcript, and close discards it). Separate the live subscription from a
  byte-bounded read cache; say what can be evicted.
- Earlier pages: loading and end states, and the scroll anchor kept on prepend.
- After reconnect, reconcile deletes missed offline against the project lists (the first
  sync is projects, then separate thread events).
- Memory only for remote content (what a computer sends): it stays out of session saves, and
  pictures held for another computer aren't saved; notification, history and layout caches
  are audited, including forgetting a server while it's offline. The user's own drafts,
  half-written answers and a new thread's settings are saved (#577).

### Pins, unseen and notifications (stage 4)

- Pins, order and collapsed state are the desktop's own, keyed by server/project/thread
  (opaque ids only).
- Unseen is the server's, so it matches across devices.
- **One producer** of notifications for remote threads, with keyed withdrawals and local
  focus suppression. The notifications plugin already turns `thread-input` and turn-finished
  events into toasts, so emitting those and translating the server's `Notify` would alert
  twice. Snapshots after reconnect set dots without replaying old toasts. (The server
  suppresses some turns when the server Mac had input in the last 120 s; the desktop needs
  its own audience policy.)

## Stages

Each stage is one task, lands on `main` once reviewed, and gets a fresh worker:

1. **Neutral client crate and protocol capabilities.** `crates/remote-client` out of
   `mobile/core` (Android keeps working on top of it), the additive protocol fields and
   capability negotiation, seen apart from subscribe; fixtures for old phone/new server and
   new client/old server. Nothing user-visible.
2. **Transport, credentials and discovery.** The host's client per server, Keychain
   credentials and their lifecycle, Settings → Computers (add by link with digit comparison,
   state, rename, forget), Bonjour browsing, mDNS advertising on Linux, payload limits.
   Visible: Settings → Computers.
3. **Qualified routing and the local-I/O boundary, read-only.** Qualified ids, the two seams,
   active-pane targeting, the boundary and its test, `remote-servers`/`remote-threads`, the
   sidebar section, read-only remote transcripts.
4. **Acting on remote threads.** Drafts and first send, uploads, held sends, permission and
   question answers, models and modes, lazy details, seen and notifications.
5. **End-to-end hardening.** Two instances end to end plus an Android regression pass; two
   servers with colliding ids and paths; multi-pane reconnect; revoked credentials; cold
   restore; pending permissions; no remote content persisted; draw and heap measurements.

## Acceptance notes from the second review pass

Each stage's task carries these in a comment, with file references:

- **Stage 1:** old clients keep today's seen behaviour (an old phone's `OpenThread` still marks
  seen); only a negotiating client gets subscribe-without-seen and an explicit mark-seen. A
  new client on an old server opens a thread only on a focused visit. Rich fields and detail
  requests are gated per connection, live deltas included. Test an old phone and a new client
  connected at once, with a reconnect, for side effects and payload size.
- **Stage 3:** layout repair uses the existence lookup, not `threads()`, for visible panes and
  hidden tabs, and repairs only on a confirmed removal. Say what `thread-info.cwd` holds for a
  remote id and where the display path comes from. Test a previously compiled plugin, an empty
  remote project and a cold restore before the first sync.
- **Stage 4:** held sends follow the core's contract (nine minutes, cancellable only before
  the first transmission; after that, unconfirmed). Offline images keep bounded bytes in RAM
  and upload on reconnect without sending a message twice. The server picks the desktop's
  notification audience before the phone's filtering.
- **Every stage** enforces eviction and non-persistence for the content it first exposes;
  stage 5 verifies them.

## Testing (every stage)

- Unit tests for what the stage adds; protocol fixtures both ways from stage 1.
- From stage 2: a `--headless` test server (`HAL_REMOTE_TCP`) and a desktop test instance
  (`HAL_BACKGROUND=1`), paired through Settings with `hal click`/`hal input`.
- Screenshots of what users see (Settings → Computers; the sidebar section connected and
  offline; a remote thread), shown to the user before merging.
- Measure idle CPU and draws with the feature on, and while a remote reply streams with a
  second, idle server and a hidden pane: one update per frame at most, nothing while idle
  beyond the network's own wakes.
