# The desktop as a remote client (T-km5m, with T-pgrz and T-5myc)

The desktop app pairs with another Halicarnassus, usually a headless Linux server
(`halicarnassus --headless`, docs/linux-server.md), and shows that server's projects and
threads beside its own: in the sidebar, in the conversation view, with notifications. It's
what the phone app does, inside the desktop. Local projects and threads don't change.

Status: proposal, for review before implementation.

## Decisions (with the user, 2026-11-30)

- **One task.** T-km5m (pairing and state), T-pgrz (sidebar section) and T-5myc (remote
  threads in the conversation view) land together, on one branch.
- **Pairing:** Settings → Computers → **Add a computer**: paste the link the server's `hal
  remote pair` prints (or Settings → Mobile's link, for a Mac), then compare the six digits
  both sides show, as the phone does. No QR scanning, no `hal` command for it.
- **The token goes in the macOS Keychain.** A first for the host. Elsewhere (a Linux desktop
  is unlikely) a 0600 file in the data folder.
- **Always connected while the app runs:** connect at launch, reconnect on network changes,
  with backoff.
- **Plugins see remote threads through the existing thread API.** Remote threads get ids that
  say where they live; the thread calls and events work for them. A small new WIT addition
  lists servers and their projects.
- **The protocol grows** to carry what the desktop's conversation view shows for a local
  thread (full tool output, sub-steps, diffs…), as optional fields an older phone ignores.
  Remote threads should look like local ones.
- **Panels that need the project's files** (file tree, changes/git, terminals, file diffs,
  `@` file mentions, attachments from local paths) say "not available" for a remote project,
  or leave remote projects out of their pickers. Mounting the server's own plugin views, as
  the phone does for Tasks, is a later task.
- **Notifications like local threads:** a remote thread that finishes, fails or needs input
  gets the same toast and unseen dot, naming the server; clicking opens it.
- **Sidebar:** a section per server **below** the local projects: its name, a status dot,
  collapsible; its projects and threads in the same rows as local ones, by activity, pins
  working.
- **Offline:** the section keeps what it last had, greyed and marked offline; a thread that
  was loaded stays readable, read-only, until the server is back. Memory only, nothing
  written to disk.
- **Network:** Tailscale, plus the direct local-network path found over Bonjour, as the phone.
- **Agents can't reach remote threads in this task:** `hal thread …` refuses a remote id
  with a note. Letting agents drive another machine's threads is filed for later.

## What exists to build on

- **`crates/remote-proto`**: the wire protocol (requests, responses, events, the encrypted
  channel, pairing). Versioned; new optional fields don't break older clients.
- **`mobile/core`** (`hal-mobile-core`): the phone's client, plain Rust and sans-IO: the app
  supplies sockets and timers (`Platform`), the core does WebSocket framing, the handshake,
  pairing, reconnects, and keeps projects, threads and open transcripts; changes come out of
  `take_changes()`. Android drives it through UniFFI; the host can link it directly (it's
  its own workspace today, with a `uniffi` dependency and `cdylib` crate type to sort out).
- **The server** (`src/remote/`): answers all of that today, and pairs devices by name.
  `hal remote pair` / Settings → Mobile let a device in.
- **Plugins read threads by id**: `threads()`, `thread(id)`, `thread-items`, `thread-item`,
  `thread-status-changed`, `thread-items-changed`, `send`, `interrupt`, `set-model`,
  `answer-permission`… in `plugins/sdk/wit/halicarnassus.wit`. The sidebar, conversation and
  composer are plugins.

## Proposed shape

### Host: a client per paired server

A `remote_client` module in the host (not `src/remote/`, which is the server):

- **Servers:** a list in settings (`remote_servers`: id, name, paths), tokens in the
  Keychain under the server's id. Settings → Computers adds, renames and forgets them.
- **One `HalClient` per server**, driven by the host: sockets on background threads (as the
  server's connections are), timers on the GPUI executor, `take_changes()` once per frame at
  most when the core says something changed (`Platform::wake`). Its state stays in the
  client; the host keeps a mirror shaped for the WIT.
- **Device name** sent when pairing: the computer's name. The server lists it with the phones.
- **Network:** `network_changed` from the macOS path monitor; Bonjour browsing for the local
  path (the server already advertises; the phone's discovery logic is in the Android app, so
  the Mac needs its own browser, `NSNetServiceBrowser` or `dns_sd`).

### Thread ids

A remote thread's id is `remote:<server id>:<thread id>`. Local ids are UUIDs, so they can't
clash. The host's WIT implementations route each call by id: local ids to `AppState` and
`Thread` as now, remote ids to the server's client, which sends the matching request (`Send`,
`Stop`, `AnswerPermission`, `SetModel`…). Thread events (`thread-items-changed`,
`thread-status-changed`, `thread-input`) fire for remote threads from the client's changes.

Calls with no remote meaning (fork, move to folder, worktree threads, pins on the server…)
fail with a clear error for remote ids, or act locally where that makes sense (pins and
collapsed state are the desktop's own; see Open questions).

**Considered:** making a remote thread a `Thread` whose agent session is a proxy to the
server, so the host's thread engine stays the one source of items. Rejected for now: the
server sends finished items and patches, not agent events, and the engine would replay a
turn the server already ran. The router keeps the two apart; the reviewer should weigh this.

### Items

`thread-items` / `thread-item` for a remote thread come from the client's transcript, turned
into WIT `item`s. Today's protocol items lose detail the conversation view shows (tool
input and full output, sub-steps of agents, diffs, thinking, attachments, turn usage). The
protocol gains optional fields for these; the server fills them from its `Item`s
(`src/remote/convert.rs`); the phone ignores them until it uses them. Big outputs stay on the
server and are fetched on demand, as images are (`Request::Image`), so a long tool output
doesn't stream to a client that doesn't open it.

### The WIT

- `remote-servers: func() -> list<remote-server>`: id, name, state (connected, connecting,
  offline, unpaired), and its projects (path, name, thread ids, as `projects()` has them).
- `thread-summary` and `thread-info` gain `server: option<string>` (none: local).
- A host event when servers or their state change.
- `threads()` keeps returning local threads only, so plugins that list threads don't
  suddenly show remote ones; the sidebar gets remote ones per server from `remote-servers`
  and reads them with `thread(id)`. (Open question.)

### Plugins

- **Sidebar:** a section per server under local projects, collapsible, with a status dot
  and offline greying; rows as local, sorted by activity; new thread in a remote project.
- **Conversation and composer:** work for remote ids as for local. The composer offers the
  server's models (`Request::Models`), efforts and modes, images (uploaded,
  `Request::Upload`); no `@` file mentions or local file attachments; slash commands come
  from the server if the protocol has them, else none.
- **Panels needing files** (files, changes, git-history, terminal, viewer for project
  files…) check `server` and say "not available on <server>" instead of reading this Mac's
  disk at the server's path.
- **Settings:** a **Computers** section: paired servers with state and counts, Add a
  computer (paste link, compare digits), Rename, Forget.

### Notifications

The client gets `Event::Notify` (finished, failed, needs input) and withdrawals; the host
turns them into the same notifications local threads raise, naming the server, opening
`thread:remote:<server>:<id>`.

## Open questions for the review

1. Routing by id in every WIT thread call, or a `Thread`-like trait both local and remote
   implement? How many call sites does each touch?
2. Should `threads()` include remote threads (with `server`), or stay local-only as
   proposed? Plugins that list threads (palette, mini-agent, usage) would show remote ones
   if it does.
3. Pins, collapsed subthreads and unseen state for remote threads: the desktop's own (saved
   locally, by remote id) or the server's?
4. Linking `hal-mobile-core` into the host: depend on it as a path crate (making `uniffi`
   optional behind a feature), or move the sans-IO core into `crates/` and keep the UniFFI
   wrapper in `mobile/core`?
5. Which detail must the protocol carry for the conversation view, and which can be fetched
   on demand?
6. Anything in the host or plugins that assumes a thread's `cwd` exists on this machine
   (git lookups, project icons, file watchers) and would touch the disk for a remote one.

## Testing

- Unit tests: id routing, the mirror from `take_changes()`, protocol additions both ways
  (old phone ignores new fields).
- Two test instances: one `--headless` server (`HAL_REMOTE_TCP`), one desktop client
  (`HAL_BACKGROUND=1`), pairing through Settings with `hal click`/`hal input`, then sending
  a message to a remote thread with a fake provider, and checking the sidebar, the
  conversation and a notification. Screenshots of the sidebar section (connected and
  offline) and of a remote thread, shown to the user before merging.
- Measure: the client idle (no CPU while nothing changes) and while a remote reply streams
  (one update per frame at most).
