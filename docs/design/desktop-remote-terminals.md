# Interactive terminals on a paired computer (T-w0ki)

Status: stage 1 built (2026-12-05). Stage 2 designed and revised (2026-12-06), not built.
Stages 3 and 4 are still to design. This note is the design the build followed, with what the
build changed marked **As built**. Stage 4 of
[desktop-remote-panels.md](desktop-remote-panels.md) points here.

Terms: **A** is the Mac you sit at. **B** is the paired computer (a Mac or a headless Linux
server).

## The problem

B's terminals already reach A, but only as plain-text snapshots. B re-emulates up to 4 MiB of
output each time A asks (`src/remote/views.rs:1059`). There's no colour, no cursor and no
input, and `terminal:new` is refused for computers (`views.rs:533`). A headless server you
pair with should feel like a machine you're sitting at, and terminals are the biggest gap.
Phones don't change.

## Decided with the user (2026-12-04)

1. **PTY size:** the last active side wins (last input or focus). Other views draw the
   terminal clipped or padded.
2. **Shells left without closing** (disconnect, lid closed, pane hidden) keep running,
   listed on B for any paired computer to reattach.
3. **Closing A's tab ends the shell, like a local tab** (from stage 2; see question 1).
4. **Capability prompts:** a paired computer answers B's prompts, shown on A and naming B.
   Phones never (stage 3).
5. **Closing A's tab while another view still shows the terminal** keeps the shell running.
   Only closing the last view ends it.
6. **Scrollback during a flood (stage 1):** A keeps up to one screenful of the rows that
   scroll by between updates, and marks a gap beyond that. Filling the gap comes in stage 3.

## The output model (settled)

**B's single authoritative emulator, whose screen A draws read-only.** B sends a full grid as
the baseline, then frames of replacement rows with explicit metadata. A never runs a second
parser and never feeds itself synthetic control sequences. No visual
scroll-copy is sent: a moved row is just a replaced row. History rows are carried separately,
from B's real history.

Rejected:
- **A replica over raw bytes:** no exact baseline exists once the ring has wrapped, and floods
  cost A bandwidth and main-thread parsing.
- **A grid baseline followed by raw bytes:** it carries the same baseline problem.

**Estimates, not measurements of the wire**. The table below comes from
recordings at 50×180 run through alacritty 0.26 in release. Raw bytes and
parse times are measured. The "rows" column is an estimate: 4 B per row, the trimmed text, and
10 B per attribute run. It leaves out history rows, metadata, framing and acks. Benchmarking
the real encoder is a stage-1 task.

| Trace | Raw PTY bytes | Estimated changed rows | B parse |
|---|---|---|---|
| vim, 13.7 s | 80 KB | 396 KB | 0.4 ms |
| Steady shell, 8.6 s | 29 KB | 18 KB | 0.6 ms |
| Log flood, 3 s | 61 MB | 1.2 MB | 232 ms |
| `seq 1 2000000`, 6.2 s | 21 MB | 0.4 MB | 176 ms |

These estimates are enough to choose the model. A flood can't outrun a frame rate. An editor
costs a few times raw (tens of KB/s), and scroll-copy can recover that later if the real
encoder says it's worth it (stage 4).

## Stage 1: interactive existing terminals (settled)

Scope:
- Terminals B already has, shown in a B panel's **main tree** (not in list rows), become
  interactive on A: keys, IME text, paste, mouse, resize, live screen.
- Also in: a program's OSC 52 clipboard writes reach the active side, A included
  .
- Also in: **opening a new terminal on B from A** , so a headless server works
  in one go. See "Creating a terminal from A" below.
- **Out of scope:** closing (closing A's tab detaches, decision 7), capability questions
  (on a fresh B, `hal grant hal.terminal process` once), history paging, and moving B's own
  panes onto the core.

### B: the terminal core, one per PTY

- **Ownership:** created at spawn for every PTY process, **owned by its reader thread**, which
  holds the only mutable parser. It's a new Send type: a Send event sink, with no `Rc` and no
  GPUI. The theme's colours are injected as a palette snapshot, swapped on theme change, so
  the reader never reads thread-local theme state. B answers colour queries in B's theme.
- **Order at spawn:** the reply lane exists before the reader starts. `registry.rs:695`
  starts the reader first today; that's reordered.
- **Feeding:** bytes go to the parser in slices of at most 128 B. After each slice the reader:
  - answers queries onto the process's **reply lane**: 64 KiB, bounded, and drained before
    user input, so a full input queue never loses a query reply;
  - stores the input-relevant mode bits in an atomic, for input encoding on the main thread;
  - moves history out (below).
- **Publishing:** when a subscriber exists and something changed, the reader publishes an
  **immutable screen**: `Arc` rows, with rows that alacritty's damage tracking marks unchanged
  shared with the previous screen. It publishes at most every 8 ms, and always when nothing
  more is readable at once, so the final state of a burst is always published. Without
  subscribers it only parses and answers.
- **Locks:** none is held while answering, calling GPUI or doing I/O.
- **History, exact and with identity:**
  - The core's alacritty scrollback is capped at 256 rows. Whenever it passes 128 (checked
    after each slice), the reader moves the rows out into the core's **history store** and
    clears alacritty's history.
  - Every row gets an absolute, monotonic history number. The count is exact, because no
    slice can add more than 128 lines.
  - The store keeps the newest `rows` rows, one screen. Older ones are counted, not copied.
  - The alternate screen has no history in alacritty, so it never adds rows.
  - A drop in history size that wasn't ours is a clear (CSI 3J). B bumps the history epoch,
    and A clears its history.
  - On a resize the reader moves the history out first. Rows already moved keep their old
    width and are never reflowed.
- **B's own window:** the local view keeps its own parser in stage 1, with `respond = false`
  (the core is the one answerer).
  - Its prepaint records its size preference with the size arbiter instead of resizing the
    PTY (`element.rs:315`, `terminal.rs:332`).
  - It sizes its own parser to the PTY's actual size, and draws clipped or padded while a
    computer is active.
  - Local keys and focus make it the active side.
  - Its own parser's OSC 52 stores are ignored; the core's clipboard routing (below) is the
    only one.
- **Restart in place:** the handoff adds the core's input-mode bits, the keyboard-protocol
  flags and which buffer is active.
  - The new build rebuilds the core from the ring with no effects: no answers, no clipboard.
    Then it applies the saved input modes. It never re-applies the buffer, which would
    swap and clear the grid.
  - If the saved buffer and the rebuilt one disagree, the core is **uncertain**. Frames say
    so, A shows a notice, and B refuses paste and mouse input (both depend on modes) until
    the program next switches buffer.
  - Remote input stops being admitted before the handoff. The stdin writer drains for up to
    300 ms, and whatever is left is dropped and logged, never sent twice.

### OSC 52: copy to the active side 

- **Source:** only the core, and only while it feeds live output. A rebuild after a restart
  in place, and B's local view's own parser, never produce one.
  - The payload is decoded on the reader thread, and must be valid UTF-8 text of at most
    64 KiB. A larger one is dropped whole, never truncated.
  - At most 4 per second per PTY, newest wins.
  - Clipboard reads (`OSC 52 ;?`) stay unanswered, as today (`state.rs:115`).
- **Owner at the moment of the write:** the reader reads the size arbiter's owner, which it
  holds as an atomic, in the same step as the parse. It posts
  `{pty, owner, owner generation, text}` to the main thread. The main thread delivers to that
  owner only:
  - **B's window:** B's clipboard.
  - **A handle:** if the handle is still valid with the same generation, the **existing**
    `Event::CopyText { text, view }` is sent on that connection, with `view` = the handle's
    mount. A's existing path applies it (`src/computers/panels.rs:350`: only for a mounted
    view), as the "copy to clipboard" effect does today.
- **Never redirected:** if the owner is gone or changed before delivery, the write is dropped,
  never sent elsewhere. No owner yet (a parked shell on a headless B): dropped.
- **No wire change:** phones never get it, since `CopyText` for a terminal goes only to
  handles, and handles exist only with `TerminalInput`.

### Creating a terminal from A

**Shape: a dedicated request plus a host-to-plugin call.** A never mounts `terminal:new` on
B: `views.rs:533` keeps refusing that for computers. So the create id needs no carrier through
`MountView` or `ViewInfo`, and there's **no WIT change**.

```mermaid
sequenceDiagram
    participant A as A (pane "New terminal on B")
    participant H as B host (src/remote/terminals.rs)
    participant T as B hal.terminal
    A->>A: pane ref = remote:B:terminal:new, props {create, project, at}
    A->>H: TerminalCreate {create, project?, thread?}
    H->>H: TerminalCreate granted? project B sent? cwd exists? rate and cap
    H->>T: call "computer-create" [device, create, cwd, project] (host caller)
    T->>T: write-ahead {device, create, id, cwd} in session, spawn id, save
    T-->>H: terminal id (or "ended", "mismatch", "full", "not allowed")
    H-->>A: TerminalCreated {reference: terminal:<id>}
    A->>A: pane ref = remote:B:terminal:<id>, then attach as usual
```

**On A:**
- **Where it's offered:** the pane picker and ⌘K list **New terminal on B** under B, only
  when the session granted `Feature::TerminalCreate`. It opens in the workspace's context:
  the project or thread on B the pane belongs to.
- **The create id is fixed before the first send:** A sets the pane's reference to
  `remote:<B>:terminal:new` with props `{"create": <128-bit random, hex>, "project": …,
  "at": <A's ms clock>}`. The layout persists that, so a restart in place, a reconnect or a
  crash of A retries with **the same id**.
- **Retries:** after a lost reply or a reconnect, for at most **10 minutes** from `at`. After
  that the pane says "Couldn't confirm a new terminal on B. It may be running there: B's
  terminals are listed under B", with a button that opens a fresh create, with a new id.
- **On success:** the pane's reference becomes `remote:<B>:terminal:<id>`, and attaching
  works as for any terminal.
- **Agents can't create:** a `hal`-driven open of `remote:…:terminal:new` from an agent
  thread is refused on A, as input is. `hal open` from a plain shell, as tests do, works.

**On B (host, `src/remote/terminals.rs`):**
- **Checks:**
  - the grant: `TerminalCreate`, given only with `TerminalInput`, so only to a device stored
    as a computer;
  - `project` or `thread` must be ones B sent this connection (as mounts check), and a thread
    resolves to its project;
  - the cwd is that project's folder **if it is a directory on B**. With no project, it's B's
    home. A project B never sent, or whose folder is gone, is refused: never silently
    swapped for home.
  - at most 10 creates per minute per device.
- **The call:** to `hal.terminal`'s new `computer-create` method, with `[device id, create
  id, cwd, project]`. The device id comes from the authenticated connection, never from A's
  props.
- **The carrier is trusted:**
  - `registry::call_method` refuses `computer-create` from `hal call`, as it already refuses
    internal provider methods (`registry.rs:2230`). Only the host can make this call.
  - The plugin also requires `caller.plugin` and `caller.thread` to be empty.

**In the terminal plugin (`plugins/terminal/src/lib.rs`):**
- **The mapping lives with the shell.** `Term` gains `created_by: Option<Created { device,
  create, project, cwd }>`. It's saved with the tabs, and it goes when the terminal goes.
- **Spawning recoverably,** in `computer_create(device, create, cwd, project)`:
  1. Look up `(device, create)` in the tabs, then in the tombstones.
     - **Live:** return its id. The same id comes back for a lost reply or a lost
       resolution.
     - **Tombstoned:** refuse with `ended`.
     - **Same id, different project or cwd:** refuse with `mismatch`.
  2. Count this device's live created terminals (parked ones included). At 32, refuse with
     `full`.
  3. **Write ahead:** choose the process id (`term-<next>`), record `PendingCreate { device,
     create, id, cwd, project }` in the session, and save. Then spawn with B's shell setting
     (`SHELL_KEY`, else the login shell) in `cwd`, push the `Term` with `created_by`, drop
     the pending record, and save.
  4. **After a crash or reload:** a pending record whose process exists becomes a `Term`, so
     the spawn did happen. One whose process doesn't exist is dropped, so the retry spawns.
- **Tombstones:** when a created terminal ends, `{device, create, ended_at}` is kept in the
  session. The plugin keeps 256 of them, for at most 1 hour. A retries for 10 minutes and B
  allows 10 creates per minute, so a retry always finds its tombstone, even after 65 or more
  creates in between.
- **A cold restart of B:** every process is gone. On load, the plugin turns created terminals
  without a process into tombstones. A's retry gets `ended`, never a second shell.
- **The capability:** a spawn the "process" capability refuses gets `not allowed`. A says
  "Terminal isn't allowed to run programs on B yet: on B, run `hal grant hal.terminal
  process`". Stage 3 turns that into a question on A.
- **Parking:** a created terminal counts as shown on a computer from the start, so leaving
  without closing parks it.
- **B's own lists:** created terminals appear in B's terminal list and ⌘K like any other.
  B's window opens no pane for them.
- The phone path is unchanged: a phone's `terminal:new` view still shows "Open a terminal on
  that computer".

**Wire:**
- `Feature::TerminalCreate`;
- `Request::TerminalCreate { create, project?, thread? }` →
  `Response::TerminalCreated { reference }`, or the errors `ended`, `mismatch`, `full`,
  `not allowed`, `rate`, `no such project`.

A stage-1 A never offers "New terminal on B" without the grant, so an older B never sees
the request.

### Size arbiter

Per PTY, in the host:
- the preferences: B's window and each handle, each with rows, cols and cell pixels;
- the owner;
- a sequence number.

How it works:
- A preference never changes the owner. Focus or input from a side does, and B applies the
  new owner's preference (the ioctl, and a resize message to the reader) before writing that
  side's input.
- If the owner goes, the most recently active remaining side takes over. If no side remains,
  the size stays.
- Remote preferences are clamped to 1–200 rows and 2–500 columns.
- Text-area size replies use the owner's cell pixels, else 8×16.

On A, one pane per handle is **elected**: the most recently focused pane showing it, else the
most recently shown. Only the elected pane sends preferences, and on election it sends its
complete preference.

### Protocol

**`Feature::TerminalInput`:**
- granted only with `DesktopViews`, by the stored device kind (`server.rs:1641`);
- never sends `terminal:new`;
- old peers never receive its events.

Stages 2 and 3 get their own bits.

**Requests from A,** each answered `Done`, or with an error: `gone`, `exited`, `busy`,
`stale`, `uncertain`.

| Request | Meaning |
|---|---|
| `TerminalAttach {view, process}` → `TerminalAttached {handle}` | The process must be a PTY named in the view's **current published main tree**. B records a tree's names only after it passes the size check (fixes `views.rs:1475`). |
| `TerminalDetach {handle}` | |
| `TerminalAck {handle, rev}` | Cumulative, after A applied that revision. An ack for a revision not sent, or older than the last ack, is ignored. |
| `TerminalSize {handle, seq, rows, cols, cell_w, cell_h, claim}` | `claim` on focus. An old `seq` is ignored. |
| `TerminalKey {handle, key, modifiers}` | |
| `TerminalText {handle, text}` | Typed or committed text, at most 4 KiB. |
| `TerminalPaste {handle, paste, part, last, text}` | Parts of at most 32 KiB, 256 KiB in all. |
| `TerminalMouse {handle, size_seq, kind, button, row, col, modifiers}` | |

**Events from B:**
- `TerminalFrame {handle, rev, base, part, parts, …}`;
- `TerminalGone {handle, reason}`.

**Handles:**
- one per connection, bound to:
  - the connection's generation;
  - the mount;
  - the plugin instance's generation;
  - the process id and serial.
- **Validated on B's main thread at every dispatch,** queued input included.
- **Invalidated** when the process leaves the view's current tree, on unmount, a plugin swap
  or crash, the process being forgotten, revocation (the device record is updated first,
  `mod.rs:1218`), or the connection being replaced.
- Never reused.
- **On A,** a replaced handle drops all its unsent input, coalesced keys included.

**Frames:**
- **Full or delta:** `base: None` is a full frame (the baseline). Otherwise `base` is the
  revision of the previous frame sent on that handle: frames form a chain, and a sent frame is
  never replaced. Only work not yet sent is conflated: B diffs the latest published screen
  against the last screen it committed to sending.
- **Parts:**
  - Numbered `0..parts`, sent in order, each self-contained (its own style and link tables).
  - A applies a frame atomically once its last part arrives, then acks.
  - A missing part, a part out of order or an unknown base makes A detach and re-attach,
    which brings a fresh full frame.
  - Assembly is scoped to handle and connection generation.
- **Content:** the size and its sequence number, the active buffer, mode bits, cursor
  (absolute row and column, visible, shape), and palette overrides (changed indices only;
  OSC 4/10/11/12, so a palette-only change makes a frame). Then replaced rows, appended
  history rows, a gap, a history epoch, `uncertain`, and `exit`.
- **Rows:** exact cells, never widths inferred from UTF-8.
  - `{line, wrapped, text, styles, extras, links}`, where `text` has exactly `cols`
    characters, one per column.
  - `styles` are `(start column, style id)` runs into the part's table. A style is fg, bg,
    underline colour and flags, wide-character and spacer flags included, which is where
    widths come from.
  - `extras` hold zero-width characters by column: at most 4 per cell and 2 KiB per row,
    with anything beyond dropped.
  - `links` are column ranges into a link table: at most 2 KiB of URI each, shown as inert
    text, never opened by a hover.
  - Bounded this way, a row of 500 columns is at most 16 KiB encoded, so it never spans parts.
- **Appended history:** rows numbered `(last sent, now]`. If there are more than `rows` of
  them, only the newest `rows` are sent, and `gap {from, to}` gives the exact skipped range
  (decision 6).
- **Exit:**
  - From exit on, every input request is refused with `exited`, but the handle stays valid
    for acks and detach. Frames keep coming while the reader drains (a descendant may hold
    the PTY), with `exit` sticky.
  - The status is `exited {code}` or `ended`: killed or unknown, since the registry doesn't
    keep the signal (`registry.rs:729`, `:814`).
  - Attaching to an exited process the plugin hasn't forgotten yet gets the final frame. Once
    it's forgotten: `TerminalGone`.

**Pacing and budgets:**

| Limit | Value |
|---|---|
| Frames per handle | at most 1 per 16 ms, at most 2 unacknowledged; a change during a pacing interval schedules exactly one trailing frame |
| Parts | at most 48 KiB encoded; a test asserts the whole message ≤ 65,518 B with the largest ids |
| B's encoded, unwritten terminal bytes per connection | 1 MiB |
| A's incomplete assemblies per connection | 2 MiB; past it, A re-attaches |
| Attached handles per connection | 8 |
| A's outstanding terminal requests per connection | 6 of the 16 `MAX_IN_FLIGHT` slots; one ack per handle, coalesced |

How the writer schedules:
- It pulls terminal parts **lazily at write time,** one per handle in turn, after any control
  messages waiting. A whole frame is never queued ahead of replies.
- The published screen a frame is cut from stays pinned until its last part is written.

### Input

- **A sends what the user did. B turns it into bytes,** from the core's current modes: keys
  with `keys::to_esc`, paste with `paste_bytes`, mouse with `mouse_report`. Being one frame
  behind on A can't send the wrong encoding.
- **A uses its displayed modes only to decide:**
  - whether a key is the terminal's;
  - whether a drag selects or reports.
  ⌘C, ⌘V and the ⌘↑ ⌘↓ scrolls stay on A, as locally.
- **Mouse:** carries the `size_seq` A drew. B refuses it as `stale` if the size changed since
  or mouse reporting is off. Mouse in the padded area is ignored on A.
- **IME:** each A pane keeps a focus token that changes on every focus change. A commit whose
  token isn't current is dropped before it's sent.
- **Order:** one ordered queue per handle on A (keys, text, paste, mouse, focus). Nothing
  reorders, and while requests are outstanding A merges adjacent text.
- **Stdin on B: two lanes, drained replies-first.**
  - The **reply lane** (64 KiB) for query replies.
  - The **user lane** (512 KiB), counted until the writer has written it.
  - A key or text that doesn't fit gets `busy`.
- **Paste:**
  - One assembly per handle at a time, at most 512 KiB of assemblies per connection, released
    on detach, failure, or 30 s without a part.
  - Encoded on B at its last part, with the current modes.
  - Admitted to the user lane only if the whole paste fits, brackets included, else `busy`.
    So no other input lands inside its brackets, and the limits agree.
- **`hal`-driven input** (keys, text, paste, mouse, IME) is refused on A where it comes in,
  before anything is queued.
- **Offline or greyed:** input is disabled, and nothing is queued for later.

### A: the display model

- **A read-only `ScreenModel` per (server, plugin, process):** cells, metadata, palette
  overrides, and history rows (each with its number, gap markers included). At most 1,000
  history rows per terminal, and 64 MB across all remote terminals, oldest history dropped
  first and marked as a gap.
- **Painting:** `layout_grid` (`element.rs:146`) reads through a small grid-source trait.
  Local terminals implement it with alacritty's `Term`, unchanged. Remote ones implement it
  with the `ScreenModel`, A's theme supplying the default colours.
- **Per pane:** selection, viewport offset, metrics, IME composition and drag state, all
  anchored to row identity (screen line or history number). They're clamped or cleared on a
  gap overrun, a buffer switch, a resize or a history clear.
- **Copy** is a function over the model that honours wrap flags and spacers.
- **IME:** candidate bounds come from the focused pane's metrics and the model's cursor.
- **Uncertain or greyed:** a notice, and the matching input disabled.

### B's terminal plugin: parking in stage 1

Stage 1 is where remote views start to disappear while someone types. The plugin records, in
its saved session, every terminal it has rendered for a view that is `mounted_elsewhere`
with the desktop form factor. That's the mount's provenance plus a stored identity that
survives a reload. A reap round parks those terminals instead of ending them, when no view
shows them any more. That covers reconciliation after a reload (`lib.rs:1098`, `:1196`).

There's no remote close in stage 1, so closing A's tab detaches (question 1). B's existing
"close hidden terminals" command still works.

### Memory and CPU envelope

- **B, per PTY:**
  - its screen;
  - up to 256 rows of alacritty scrollback (transient);
  - a one-screen history store;
  - the existing 4 MiB ring.

  At 50×180 that's about 3 MB beside the ring. At the 200×500 clamp it's about 8 MB.
  Subscribers share published screens and pin, not copy, them.
- **A:** the limits above.
- **CPU:**
  - B parses every PTY once more, on its reader thread. A terminal shown in B's window is
    parsed twice until stage 4.
  - A parses nothing.

  The stage-1 benchmark checks B's idle and typing CPU with no subscriber against today's
  numbers.

### Stage-1 tasks beyond the build

- **Benchmark the real encoder:** serialized frames over the recorded traces, plus new ones:
  identical repeated lines, a one-row scroll then a repaint, reverse and partial-margin
  scrolling, alternate-screen enter and leave between frames, CSI 3J with an unchanged
  screen, and palette-only and cursor-only changes. Report:
  - bytes, parts and frames;
  - publish time and the writer's diff time, p95 and p99;
  - paint time for two panes at 200×500.
- **Invariants:**
  - At quiescence, A's model equals B's core: cells, modes, palette and cursor.
  - History numbers and contents equal B's store, checked apart from the screen.
- **OSC 52 tests:**
  - a live write reaches the owner;
  - nothing comes from a rebuild replay or from B's local parser;
  - over 64 KiB or invalid UTF-8 is dropped;
  - the rate cap holds;
  - an owner change between write and delivery drops it;
  - a dead handle drops it;
  - a phone connection never gets one;
  - `OSC 52 ;?` gets no answer;
  - A ignores `CopyText` for an unmounted view (existing).
- **Cell tests:** accented text, a wide glyph at the right margin, a narrow overwrite of a
  wide one, emoji with variation selectors, and copying wrapped lines.
- **Latency:** a `HAL_*` test hook on A. With tty echo off, it writes uniquely tagged
  strings. It reports p50, p95 and max from send to painted, and counts echoes never seen or
  timed out. Each interval is timed on one machine's clock. It runs over loopback and the
  LAN, against a local baseline, with release builds.
- **Load:** a log flood in the same terminal and in another while typing; a paste at the
  limit into a stopped reader; a restart in place of B mid-sequence, after the ring has
  wrapped in an alternate-screen program, and with a paste still draining.
- **Idle:** five minutes with an open, idle remote terminal should show zero frames and zero
  requests.

Shippable alone: yes. B's existing terminals become interactive. Older peers and phones are
unchanged, and A falls back to today's snapshot.

## Stage 2: closing (designed 2026-12-06, revised five times after review; to build)

When you close a remote terminal's pane on A, its shell on B ends if nothing else needs it,
just as when you close a local terminal's last pane. Any case that's uncertain or unsupported
parks the shell instead. This needs `Feature::TerminalClose`. If either side lacks it,
closing detaches as in stage 1.

The design follows the review's simpler cut:
- an explicit close signal from the trusted built-in layout, on both A and B;
- ordinary unmounts;
- the right to close owned by B and consumed by generation;
- park pins kept apart from that right;
- one serialized, recorded decision per close.

There's no WIT change. Decisions 11 to 15 apply.

### What closing means

How local terminals behave today (`plugins/terminal`):
- A shell ends once no pane shows it and no pane's Back/Forward keeps it.
- "Shows" means on screen or off.
- The check runs again after 1.5 s (`REAP`) before the shell ends.
- ⌘Z keeps nothing.
- ctrl-` hides a shell without ending it: the shell is parked.

Stage 2 leaves terminals that no computer has shown working exactly that way.

A terminal on B, identified by its process id, has two kinds of record there:

- **Pins (protection).** A paired computer pins a terminal by showing it in a desktop view.
  It keeps the pin until it closes the terminal, is unpaired, or B's user ends the terminal
  (decision 11). A pin keeps the shell parked; it never lets anyone close it.
- **Holds (the right to close).** A computer gets a hold by attaching to the terminal through
  `hal.terminal`'s own pane. It can use the hold only while it still has terminal access on
  B (decision 15). There's no creator or owner authority. A device that only watched can
  protect a shell but never close it. Every decided close uses the hold up.

**Identity.** On A, a remote terminal is `(pairing, server, process)`, whatever context a
reference string carries. `RemoteRef::qualified` puts the project, thread and props in
`#ctx`, so one terminal can appear under several strings. Every comparison below uses that
identity, parsed from every reference in every context:
- the before and after snapshots;
- the 1.5 s settle;
- noticing that the terminal reappeared;
- choosing the hold;
- deduplicating the queue.

If a reference won't parse, or the layout's state is missing or incomplete, the shell parks.

**When A asks B to close it.** All of these must hold:
- The trusted built-in layout's close branch, running on the user's direct input, reported
  that it removed the terminal.
- No reference to the same identity, in any context, is left in the layout's panes, tabs or
  Back/Forward, then or 1.5 s later.
- A holds an unspent generation for it from an attach in this run.
- A's last frame of it didn't say the shell exited.

**These only park it:**
- A disconnects, its lid closes, or B goes offline.
- A quits or restarts.
- The layout reloads or changes.
- Navigation, evicting history, or clearing Forward.
- ctrl-` hides a workspace's shell.
- `hal` input, under any grants.
- Another plugin's `host::close`.
- A forwarded command.
- A non-built-in layout.
- An unresolved create.

**B ends the shell on A's close only if all of these hold:**
- **B's layout doesn't have it.** B's trusted layout must answer, authoritatively, that the
  terminal is nowhere in its panes, tabs or Back/Forward, in any workspace (see "Membership"
  below). Any other answer parks the shell.
- **No live view shows it:** no connection's mount (the closing device's own other
  connections included) and nothing B's window drew.
- **No other device pins it,** and no pin migrated from stage 1 does.
- **B's own ctrl-` hasn't parked it.** B's user keeping it for later counts like Back.

**Does another computer's off-screen tab count? Yes, two ways.**
- While that computer is connected, its off-screen tab is mounted, so it's a live view.
- When it isn't connected, its pin still protects the shell.

**What a pin doesn't cover:**
- A phone protects a shell only while its view is live: phones don't pin.
- A tab A restored after restarting is mounted on B only once A draws it
  (`src/plugins/view.rs:1053`). Until then, only A's pin from an earlier run protects the
  shell.

### The close signal: a reserved publish, captured from the call's own effects

The same mechanism serves A and B. On both, it's only how the trusted layout says the user
closed something.

**What the layout does.** Its close branches publish one bounded list, with the existing
`host::publish`, on a reserved channel `hal.layout-close/v1`, key `closed`:
- the branches are closing a tab, a pane and a workspace;
- the list holds exactly the references that close removed;
- navigation, eviction, clearing Forward and `close_reference` (how `host::close` and ctrl-`
  close panes) publish nothing.

**What the host does with it:**
- It captures that `Effect::Publish` only from the effects returned by an authorized
  invocation (below). It reads them straight from the returned effect list
  (`src/plugins/host_api.rs:1018`, `registry.rs:2192`), before any effect is applied or
  deferred.
- It strips the marker from every invocation's effects, authorized or not, and from any
  plugin. So it never reaches the channel store, never becomes state, and is never delivered
  later.
- A list over the channel's value bound (`MAX_VALUE`, 64 KiB) parks everything it names.

**The authorization.** It's private and single-use. The host issues it at the direct native
root-layout entry, which is one of two things:
- the window's key handler resolving a key to a `hal.layouts` command;
- a mouse or keyboard event on the layout's own root view.

It's bound to:
- the window and the view;
- the layout instance's serial;
- that invocation;
- the before snapshot: every reference the layout had in root pane views, `offscreen` and its
  kept list, parsed to identities.

**When the host never issues one:**
- the layout isn't `hal.layouts` loaded with `Origin::Builtin` exactly (`is_builtin` also
  accepts user copies, `host_api.rs:2585`);
- remote views;
- commands forwarded through `registry::run_command`;
- popup callbacks that belong to another plugin;
- replays, timers and worker replies;
- `CloseRequested`, `call-plugin` and `open`;
- any `drive::synthetic()` input, under any grants.

**Its lifetime:**
- It's used up in that one invocation.
- It's discarded on a trap or a failed close.
- It's cleared before effects are applied or any other exported call runs.

**What's accepted:** references from the captured list whose identity was in the before
snapshot. Anything else is dropped and logged. The before snapshot is views, `offscreen` and
kept, so it can miss a reference opened since the last draw. That errs only toward parking.

**On B,** a captured close of a local `terminal:<process>` is B's explicit close. B's host
calls `hal.terminal`'s host-only `local-closed [process]`. That's the only way B's own side
can end a protected shell (see "B's explicit close" below).

**Testing the positive path.** A test hook for it exists only in the disposable test
instance: it's compiled into debug builds only, and honoured only with a fresh `HAL_DATA_DIR`.
No production `hal` command or plugin operation can fabricate trusted input. In-process tests
drive the real root entry through GPUI's test context.

### Membership: asking the trusted layout

B's decision can't rest on frames. Say B opens the terminal into an empty pane: only the
visible reference changes (`plugins/layouts/src/tiling/tabs.rs:198`), and `offscreen` and
the kept list are published only when they change (`plugins/layouts/src/workspaces.rs:516`).
Until B's next draw, nothing B has seen shows the terminal there, and a covered window never
draws. So the answer comes from the layout's logical state.

**The query.** `hal.layouts` gets a read-only, host-only method, `has-terminals [server₁,
process₁, server₂, process₂, …]`.
- It takes one mixed batch of at most 128 `(server, process)` identities, and answers `yes`,
  `no` or `unsure` for each, in order.
- A result whose length doesn't match the request makes every identity `unsure`.
- `yes` means a reference to that terminal, in any context, is in any workspace's panes,
  tabs or Back/Forward.
- `server` is empty for B's own `terminal:<process>`, or names the computer for A's
  `remote:<server>:terminal:<process>`.

**In the layout, it's a pure, bounded, in-memory read:**
- It makes no host calls and allocates nothing for the scan.
- It walks the borrowed reference strings of every workspace's panes, tabs, Back and Forward
  once. It matches each by its prefix against the asked set, without parsing the `#ctx` JSON,
  because the identity is in the prefix. A match needs the whole identity followed by the end
  of the string or exactly `#ctx=`, so `term-run-1` never matches `term-run-10`.
- It doesn't use `references()` or `kept_references()` (`plugins/layouts/src/tiling.rs:790`),
  which allocate and dedup with linear searches.
- **The work limit:** past 8,192 references examined, every identity not yet found answers
  `unsure`.
- **The worst batch is measured before it's built:** 128 identities over a layout that's past
  the work limit, on a release host. The limit is lowered if that's slow, and the number goes
  in the history entry.
- An indexed lookup would have to be kept up to date on every mutation of the tiling, so the
  bounded scan is the simpler of the two.

**The host's own quiet call path,** `registry::query_layout`, not `call_as_host`. That one
bumps interests, and `registry::call` applies the returned effects through `after_call`
before its caller sees them (`src/plugins/registry.rs:2192`, `:2347`). The quiet path:
1. **Picks the exact instance.** It takes the *selected* active layout entry, the one the
   screen uses. It requires that entry to be `hal.layouts` with `Origin::Builtin` and to have
   the serial it had when selected. Only then does it call that exact instance. A built-in
   copy installed elsewhere in the registry doesn't qualify a selected user copy. Without a
   qualifying entry it doesn't call at all: every process is `unsure`.
2. **Borrows it with `try_borrow_mut`.** If the instance is busy (a re-entrant call),
   everything is `unsure`.
3. **Calls the `call` export as the host caller.** It collects the returned effects and
   discards them *before* anything like `after_call` runs, so none is applied, deferred or
   delivered. Any effect at all makes the whole answer `unsure`.
4. **Doesn't bump interests** on success. So a completed query wakes nothing and triggers no
   further query.
5. **On a trap,** runs the normal crash handling once, and answers `unsure`.
6. **Accepts only** the `yes`, `no` or `unsure` list. Anything else is `unsure`.

**Who can call it.** The method is reserved as host-only, so the registry refuses it from
`hal call`, from agents (with or without a thread) and from `call-plugin`
(`registry::call_method`, which `call_from_plugin` converges on).

**Headless and windowless:**
- A real headless server, started without a window and never given one, answers `no`
  without calling anything.
- A windowed server whose window or layout is briefly missing (starting, reloading, swapping
  layouts) answers `unsure`.

**When it runs, on one shared budget:**
- **For B's decisions on remote closes:** one query for that one identity, on the main
  thread, right before the decision. So nothing interleaves between the answer and the
  decision.
- **For everything that's waiting,** on A and on B alike: A's intents (all its computers),
  and B's own pending local closes during their settle (below). These are checked:
  - after every completed invocation of the selected layout instance (an input dispatch, a
    command, a host event it hears, a call), each state the invocation left checked once;
  - at each settle;
  - right before each send.

  It never polls. The query itself doesn't count as a completed invocation, and it causes
  none, since it has no effects and bumps nothing. (As built: the state a call leaves is
  checked right before the layout's next call starts, or once the effect cycle ends,
  whichever comes first, so a terminal put back and lost again within one batch of effects
  is still seen back. Renders (`render`, `render-item`) aren't invocations: they ask
  nothing, but a check still owed runs before one, since a render can drop a removed
  thread's tabs with their history. Nothing waiting: no query.)
- **One call per completed invocation, at most 8 per turn of the run loop:** each call examines at
  most 8,192 references, shared across every computer and B's local closes; about 300 µs at
  worst on a release build (9,300 references, 128 identities), so at most about 2.4 ms per
  turn, and only while a close waits. (A turn, not the effect cycle: GPUI runs what a
  cycle queues, effects queued by those included, before it yields.) Past 8 in one turn, every decision still
  pending is cancelled instead (logged), which only detaches. The host fills each call's
  mixed batch of up to 128 identities in this order:
  1. B's own pending local closes;
  2. A's intents, oldest first.

  Whatever isn't asked, or comes back `unsure`, is treated as reappeared:
  - A's unsent intents are dropped, and their shells park.
  - A's sent intents go status-only.
  - B's local closes are cancelled, and keep their park protection.
- Because it triggers on completed invocations rather than frames, a reappearance (⌘Z) is
  caught at the end of that dispatch, even with no frame drawn since, offline or covered. A
  later hide can't undo the invalidation.

**Revisions instead?** A revision scheme also works: a transaction published on every
logical reference change, visible-only ones included, with a matching complete snapshot. But
it would mean a new publish on every pane change, and the host keeping a second copy of the
layout's state. The query reads the one copy only when a decision needs it.

Live views are still counted beside the query on both sides.

### On A

**Holds.**
- A keeps, in memory, one hold generation per identity, taken from the reply to its
  *newest* attach request for that identity.
  - A reply to an older attach is ignored for holds.
  - A newest reply with no `hold` clears the cached generation.
  - So a superseded reply never brings back an earlier generation.
- Any decided answer for a generation spends it.

**An accepted close of identity *t*:**
1. **Checks there's something to close.** With no unspent generation for *t*, or with a last
   frame that said the shell exited, A sends nothing.
2. **Records an intent:**
   - a fresh close id (128 random bits, 32 hex characters);
   - the pairing;
   - B's boot (`TerminalBoot`);
   - *t*'s process;
   - the generation;
   - the layout instance's serial.

   Deciding intents are deduplicated per (identity, generation): a second close with the
   same generation joins the first. A close with a newer generation is its own intent, even
   while an older one is still recovering (below). Each reply spends only its own
   generation.
3. **Drops only the slot instances the close removed** (that slot's view of that exact
   reference). Their release sends the ordinary `UnmountView`.
4. **Settles:** 1.5 s later, the same layout instance must still be shown and
   `has-terminals` must answer `no` for *t*. `yes` or `unsure` drops the intent, and the shell
   parks.
5. **Sends** `TerminalClose` after those unmounts, on the same connection. B handles both on
   its main thread in arrival order.

**Deciding versus recovering.**
- **Before it's sent:** if *t* reappears on A (in any context), or the pairing or the layout
  instance changes, the intent is dropped silently. `has-terminals` answering anything but
  `no`, after a completed layout invocation or before a send, counts as reappearing. If B's
  boot changes first, the shell ended with B's old run, so the intent counts as closed.
- **A new close in the same generation as an invalidated sent intent** waits for that
  intent's status before it's sent. A generation has only one decision, and if it was
  already decided, the generation is spent and the new close parks.
- **Unsent intents** (decision 13: B is unreachable) wait for up to 10 minutes with the same
  invalidations, then end with "Couldn't reach <B> to close its terminal: it keeps running
  there."
- **When all 64 slots per computer are full**, a new intent is refused at once, whether those
  64 are sent or not: "Couldn't close the terminal on <B>: too many closes are waiting. It
  keeps running there." The shell parks. Recovering intents count among the 64.
- **After it's sent, with no reply** (a lost reply or a disconnect), A resends the same
  request on the same pairing every 2 s, up to 10 minutes from the intent. It does this only
  while the intent is still valid.
- **Once *t* reappears,** or the pairing or the layout instance changes, A stops resending.
  It asks only `TerminalCloseStatus { close }`. That's read-only: it returns the stored
  outcome or `unknown`, and never decides. Its answer spends only the generation of its own
  close.
- **Resending a deciding request is safe.** Every answer to a valid request for the current
  generation, refusals included, is recorded and spends that generation (below). So a resend
  either gets the recorded answer, or reaches B for the first time.
- **A reply that never comes,** or `unknown`, ends with "Couldn't confirm whether the
  terminal on <B> closed."
- **B's decision is the ordering point.**
  - If A reopens *t* and its attach reaches B first, the close is `stale` and the shell runs
    on.
  - If the close reaches B first, the reopened pane shows "This terminal was closed".
- **Every other answer is final.** Nothing else is retried.

### On B: one recorded decision

**Records in `hal.terminal`'s session,** kept across a reload, a crash and a restart in
place:
- `pins: [{process, device}]`. A device of `""` is a pin migrated from stage 1's
  `computer_seen`.
- `holds: [{process, device, gen, context}]`. `context` is the root mount's B-validated
  context: the plugin, the surface, `terminal:<process>`, and the project or thread B checked
  at mount.
- `retained: [process]`: a park pin for a terminal a remote close kept.
- `closes`, the outcome store: `{device, close, process, gen, boot, outcome, why, at}`.
  Each record is reserved when its hold is issued (below), so a valid close always has
  somewhere to record its answer.
- `kills: [{process, close}]`: pending kills.

**How the records are made.** Only the host makes them, through host-only methods. The
registry refuses these from `hal call` and from `call-plugin`, and the plugin also requires
an empty caller.
- **`computer-pin [device, process]`:** called when a computer's desktop mount, root or child
  slot, shows `terminal:<process>` through `hal.terminal`/`single`. An older A's mounts pin
  too, attached or not.
- **`computer-hold [device, process, context]` → generation:** called when `TerminalAttach`
  succeeds and all of these hold:
  - the connection was granted `TerminalClose`;
  - the view is a root `MountView` (no `slot`) of `terminal:<process>`;
  - the view resolves to the built-in `hal.terminal`/`single`.

  Each new attach mints a new generation, which replaces the device's earlier one.
  `TerminalAttached.hold` returns it. Child slots and other plugins' panels get no hold, but
  still count as live views.

  **Issuing a hold reserves its decision record.**
  - **The bound.** A device's records are its reserved ones (one per unspent hold) plus its
    decided ones. A decided record is deleted exactly 15 minutes after its decision, which
    covers A's 10-minute retry window with margin. So at any moment a device has at most 256
    records, and B at most 1,024 in all. Nothing is kept longer: once a decided record goes,
    the spent generation alone answers a replay with `stale`.
  - **Rotation before capacity.** If the device already has an unspent hold on this
    terminal, the new attach reuses that hold's reservation. In one session save, the old
    generation is invalidated, the new one is minted, and the reserved record moves to it.
    The count doesn't change, so no capacity check is needed. A close for the old generation
    is `stale`.
  - **Capacity.** Only an attach without an unspent hold on this terminal checks the bound.
    At 256 (or 1,024 in all), the attach still succeeds, but with no `hold`. Since there was
    no unspent generation on that terminal to keep alive, nothing old can be spent later. A,
    seeing its newest reply without a hold, clears what it had cached and parks its closes.
  - **Deciding never needs room,** so no answer to a valid request is lost.
- **`computer-devices [ids…]`:** called on load and after every pairing change. It drops the
  pins and holds of devices that are no longer paired, never migrated pins.
- **`local-closed [process]`:** called on B's explicit close, captured as above.

**The host's steps for `TerminalClose { close, process, gen, boot }`,** on the main thread,
in order with the connection's other requests:
1. **Bounds:** `close` is exactly 32 hex characters and `process` at most 128 bytes. Else
   it's refused as malformed.
2. **The connection:** the device is still paired and `TerminalClose` was granted. Else
   `not granted`.
3. **Dedup, read-only:**
   - If an outcome is stored for (device, close) with the same process, generation and boot,
     B answers it. It does this even if the device's access has since been revoked: that
     answer retrieves history and acts on nothing.
   - The same close id with any other body gets `mismatch`.
4. **Boot:** `boot` must be B's run. Else `restarted`.
5. **The generation:** the device's current, unspent hold for `process` must have generation
   `gen`. If not, the answer is `stale`, and nothing is spent: a newer generation is never
   touched.

   Requests that stop at steps 1 to 5 change nothing. They're rate-limited to 60 a minute per
   device (`rate`), and so is `TerminalCloseStatus`. Losing any of those answers is harmless.
6. **From here the request decides, using the hold's reserved record.** Every answer from now
   on is recorded and spends `gen`, in one session save. A valid request is never
   rate-limited: holds and their attaches bound it.
7. **Live access to the exact resource:**
   - The hold's stored context must re-resolve now to the built-in `hal.terminal`/`single`.
   - A root desktop mount of it from this connection must pass B's mount checks (the computer
     catalog's offer, the resolver, panel policy, the context's project or thread still
     offered).
   - `TerminalInput` must be granted and panels allowed for computers.
   - If B can't establish all of that: `not offered`, recorded. That's the only way a
     revoked-access request spends a generation, and only a matching one.
8. **Membership:** run `has-terminals ["", process]` on B's layout, through the quiet path.
9. **Decide:** call `computer-close [device, close, process, gen, membership]` as the host.

**How `computer-close` decides,** atomically: the outcome is stored, and the generation is
spent, in the same session save as any change to a hold or pin. The first rule that applies
wins:
1. **`stale`:** the generation isn't the device's current one.
2. **`retained`, why `unsure`:** membership is `unsure`, or a terminal of this process left
   B's window within 1.5 s and that reap round hasn't settled. The device's pin stays, and
   the terminal is parked with a `retained` pin. It fails closed, and is final.
3. **`retained`, why `shown`:** membership is `yes`, or a live view shows it.
   - The device's pin stays if one of its own mounts, on any connection, is among those
     views; otherwise it goes.
   - The terminal gets a `retained` pin.
4. **`retained`, why `held`:** another device pins it, a migrated pin does, or B's own ctrl-`
   parked it. The device's pin goes, and the terminal is parked with a `retained` pin.
5. **`closed`:** none of the above.
   - The device's pin goes.
   - B records the pending kill in `kills`, in the same save as the outcome.
   - Then it calls `process_kill`.

**After any decision,** the device can close again only after a fresh attach, which mints a
new generation. A replay of any decided close id, even one expired from the store, finds the
generation spent and gets `stale`.

**Pending kills:**
- A kill is a request: `process_kill` returns at once and escalates in the background
  (`src/processes/registry.rs:707`).
- So `kills` holds the exact process id until its exit, or its absence, is seen. A created
  terminal's tombstone is written then.
- After a reload, a crash or a restart in place, the plugin finds the entry still there and
  kills that exact id again.
- Pending kills are never evicted, and don't count against the outcome store. They're
  bounded by the terminals there are.

**The answer** is `Response::TerminalClosed { outcome: closed | retained, why }`. The other
answers:
- **`not offered`** is decided and recorded.
- **`stale`, `rate`, `not granted`, `mismatch` and `restarted`** come from steps 1 to 5 and
  change nothing.
- **`TerminalCloseStatus`** answers a stored outcome or `unknown`.

**The reaper on B** only infers from what disappears, so it never ends a protected shell:
- **A terminal with any pin or a `retained` pin parks** whenever it stops being shown,
  whatever the cause: navigation, eviction, a plugin's close, a layout change, a viewer
  leaving.
- **A `retained` pin goes only when its terminal ends,** whatever ends it: a kill this design
  decided, the shell exiting, or "Close hidden terminals". Nothing else releases it, so a
  viewer that disappears later still finds the shell parked.

**B's explicit close.** `local-closed [process]` is captured from B's own trusted close,
like A's, and decided the same way:
1. **Settle.** B records the close and waits the local 1.5 s.
   - **Watched throughout.** The terminal is checked after every completed layout invocation
     during the settle, on the shared budget above. If it answers `yes` or `unsure` even once,
     the close is cancelled for good.
   - **What cancelling keeps:** the shell stays parked, with its `retained` pin kept, or added
     if it had none.
   - **Why it's watched throughout:** Undo, then a plugin closing the restored pane, all
     before any frame, leaves the end-of-settle check saying `no`. Watching catches the Undo.
2. **Decide,** on the main thread, with `has-terminals ["", process]`:
   - **It ends** only if membership is `no` and nothing else blocks it: no live view, no
     other device's pin, no migrated pin, no ctrl-` park. A `retained` pin doesn't block an
     explicit close: it exists only to stop passive losses.
   - **Otherwise it parks.** That includes `unsure`, and a phone or another computer still
     showing it. The `retained` pin stays, or is added if the terminal had none, so a later
     passive loss (that phone disconnecting) parks it too.
3. **Example:** A closed first, kept running because B's window showed it. Then B's user
   closes B's last pane with nothing else showing it, and the shell ends. If a phone still
   shows it, it parks and stays parked after the phone leaves.

**Terminals that no computer has shown**, with no pin of any kind, keep today's local reaper.

**"Close hidden terminals"** ends hidden terminals and their records, as today. **An exited
terminal** goes when no view shows it, as today.

**Restart on B** gives the shell a new id. Pins move to the new id, as `computer_seen` does
today. Holds don't, so a close for the old id gets `not offered`. (As built: with its hold
gone, the old id's close is answered `stale` and not recorded. A shows the same "Couldn't
close…" for both.)

### Outcomes and races

What A shows for each answer:
- **`closed`, or `restarted` for the boot pinned at the intent:** nothing; the tab is already
  gone. The #425 records for (server, process) are dropped, if the pairing is still the
  intent's.
- **`retained`:** a toast that depends on `why`:
  - `shown`: "Still running on <B>: it's open elsewhere." (decision 12).
  - `held`: "Still running on <B>: another device hasn't closed it."
  - `unsure`: "Still running on <B>: it couldn't be closed just now."
- **`stale`, `not offered` or `rate`:** nothing if A shows the terminal again. Otherwise
  "Couldn't close the terminal on <B>: it keeps running there."
- **A sent close with no answer, `unknown`, `mismatch`, `not granted` or an unknown
  outcome:** "Couldn't confirm whether the terminal on <B> closed."
- **A restarted while a close was pending:** nothing can be shown. B's list shows the result.

| Case | On B | A shows |
|---|---|---|
| ⌘W; no live view, no other pin | `closed` | Nothing |
| ⌘W; B's window has it (any tab, or kept) | `retained`, `shown` | The toast for `shown` |
| ⌘W; another computer shows it, or a phone does | `retained`, `shown`, `retained` pin | The toast for `shown`. Parked when the viewer goes |
| ⌘W; another computer pins it but is offline | `retained`, `held` | The toast for `held` |
| ⌘W; the same terminal is in this layout's Back under another context | Not sent | Nothing |
| ⌘W while B is unreachable | Sent later and decided then, unless invalidated first | The result, or after 10 min "Couldn't reach…" |
| ⌘W; A's own other connection still shows it | `retained`, `shown`; the generation is spent | The toast. A closes it later only after a fresh attach |
| Navigation evicts it, a plugin closes it, `hal keys`, a forwarded command, a custom layout | Parked | Nothing; listed under B |
| A disconnects, its lid closes, or A quits or restarts | Parked | The tabs reattach later |
| ctrl-` hides the workspace's shell | Parked | Hidden; ctrl-` brings it back |
| Reopened before sending | Not sent | Nothing |
| Reopened after sending, attach first | `stale` | Nothing (it's shown again) |
| Reopened after sending, close first | `closed` | "This terminal was closed" in the reopened pane |
| Lost reply, then reopened | Status query only | The stored outcome, or "Couldn't confirm…" |
| Replay after the outcome expired | `stale` | As for `stale` |
| B just opened it in an empty pane, before any draw | `has-terminals` says `yes`: `retained`, `shown` | The toast for `shown` |
| B's layout reloading, crashed, or a custom layout | `retained`, `unsure`, parked | The toast for `unsure` |
| B passively loses its view after a `retained` (navigation, a plugin's close) | Parked | — |
| B's user then closes B's last pane, nothing else showing it | `local-closed`, settled: ends | — |
| …while a phone still shows it | Parked, `retained` kept; still parked after the phone leaves | — |
| B's user closes, then undoes within 1.5 s | Cancelled | — |
| B restarted in place | The stored outcome or decided now; pending kills resume | As above |
| B started cold | `restarted` | Nothing; counted as closed |
| B's user restarted it (a new id) | `not offered` for the old id (as built: `stale`) | "Couldn't close…"; the new shell runs on |
| A and another computer close at once | The first sees the other's mount: `retained`. The second: `closed` | The toast on the first |
| A device at its 256 records attaches to a terminal it holds | The reservation rotates to the new generation | As usual |
| …to a terminal it doesn't hold | Attached without a hold; A clears its cache | Its closes park, with "Couldn't close…" |
| A `stale` or `rate` answer is lost | Nothing changed; a resend gets the same answer | As for that answer |
| Close gen 1, reply lost; reopen (gen 2), close again | Gen 1 recovers by status query; gen 2 is its own decision | Each answer spends only its own generation |

### Parked shells in A's picker

**They're already listed.** B's catalog lists every terminal, and A's pane picker and ⌘K
list B's entries under B (#424, #425).
- Stage 2 marks a running terminal that no view shows: status "Not open anywhere", keyword
  "parked" (decision 14).
- A row shows the title as B numbers it, the folder, and "Not open anywhere" or the exit
  status.
- Opening a row attaches, which gives A a fresh hold.

**How many.** A device's created terminals are capped at 32 running ones. The `full` create
refusal's wording becomes: "<B> already runs 32 terminals opened from this device. Close
some: they're listed under <B>."

**#425's `shell` record and ctrl-`:**
- ctrl-` hides the recorded shell through `close_reference`, which publishes no close, so
  the shell parks.
- ⌘W on the recorded shell closes it.
  - On `closed` (or `restarted` for the pinned boot), with the intent's pairing still
    current, A's host calls the host-only layouts method `terminal-closed [server, process]`.
    It drops every workspace's record naming that terminal, whatever its context.
  - Any other answer leaves the record.

### Contracts

**WIT:** no change.

**The reserved channel.** The close signal is `host::publish` on the reserved channel
`hal.layout-close/v1`. The host captures it from an authorized invocation's own effects and
strips it from every other invocation, so it never reaches the channel store.

**Protocol** (`crates/remote-proto`). Every change is additive:
- `Feature::TerminalClose`: B grants it only with `TerminalInput`.
- `Response::TerminalAttached.hold: Option<u64>`.
- `Request::TerminalClose { close, process, gen, boot }`.
- `Response::TerminalClosed { outcome, why }`.
- `Request::TerminalCloseStatus { close }` → `TerminalClosed` or `unknown`.
- Unknown enum values decode as `Unknown`, which A treats as unconfirmed.
- `Event::TerminalBoot` is sent when create or close is granted.

**Older peers:**
- **An older A:** B pins what it mounts and mints no holds for it, so its terminals park as in
  stage 1.
- **An older B:** A sends nothing and makes no assumption about boot.

**Persisted:**
- `hal.terminal`'s session gains `pins`, `holds`, `retained`, `closes`, `kills` and the
  generation counter.
- `computer_seen` is read once and turned into migrated pins (device `""`). Only B's user
  ends those, with "Close hidden terminals" or by ending the terminal.
- Nothing is persisted on A. The layouts' `shell` record keeps its format.

**Host-only methods:**
- `hal.terminal`: `computer-pin`, `computer-hold`, `computer-close`, `computer-devices` and
  `local-closed`.
- `hal.layouts`: `terminal-closed`, and the read-only `has-terminals`, called only through
  `registry::query_layout`.

### Security

**The trust boundary (decision 15).**
- Any paired device that has attached to a shell, and still has terminal access on B, may
  end it by closing its tab. Such a device can already type `exit`.
- Closing protects against accidents, meaning a close while someone else still uses the
  shell. It doesn't protect against a hostile device that has access.
- A hold doesn't prove a person meant to close. The trusted layout's authorization is the
  intent check, on A and B alike.

**On B:**
- A device can end only a shell for which all of these hold:
  - it holds the current, unspent generation;
  - its stored context still resolves to the built-in terminal pane;
  - it passes B's live mount checks;
  - no live view shows it;
  - B's trusted layout answers, authoritatively, that it doesn't have the terminal;
  - no other device or migrated pin protects it.
- The device always comes from the connection.
- Every decision spends the generation. A replay, of any age, is `stale`.
- A request that fails steps 1 to 5 changes nothing. From step 6 on, every answer is
  recorded in the record its hold reserved, so a lost answer can never be decided again
  differently. Uncertainty parks.
- What B's layout has comes from the trusted layout's own logical state, not from frames.
- Unmounts are ordinary `UnmountView`s.
- Records come only from host-only methods.
- A kill is tracked until the exact process is seen to exit, and is resumed after any
  restart.
- The reaper never ends a protected shell. Only B's explicit, trusted close does.

**On A:**
- Only the trusted built-in layout's close branch produces a close: under a single-use
  authorization issued at the direct native root input, and only for identities in its
  before snapshot.
- These all park:
  - `hal` input, under any grants;
  - forwarded commands;
  - other plugins;
  - custom layouts and user copies of the built-in layout;
  - deferred effects;
  - navigation;
  - restarts;
  - unresolved creates.
- The close marker never becomes channel state.
- Intents live in memory only, and are bound to the pairing, the boot and the layout
  instance. Once one is invalidated, A only asks for its status.
- An agent can open one of B's terminals in a pane. If the user closes that pane, it closes,
  within the boundary above.

**Remote views never end B's shells.** Nothing a paired device sends into a view it has
mounted on B (actions, commands, keys, input, drops, or what B's plugins do in answer, at
once or from a timer it set) ends a shell on B. Other plugins may still stop their own
processes from their panels where those offer it (Local's model server, say), as B's access
settings allow. In detail:
- hal.terminal's `new-terminal`, `new-here`, `toggle`, `close`, `close-hidden`, `restart`
  and `retry`, and its shell field, are refused at the view, at every remote event and
  inside hal.terminal itself.
- Another plugin's view can't pass those commands on (`RunCommand`), call hal.terminal's
  `run`, or reach the layout.
- hal.terminal's own `process-kill` and `process-forget` leave a running shell alone while
  anything a remote view set off is handled: its input, its render, or a timer either armed
  (even one delivered as B's own, as a render's poll is). Only the built-in's reaper rounds
  run as B's own, and only from the exact built-in instance that set them, while it runs.
- A layout command passed on for a remote view isn't run, nor is a call to the layout.
- `end-process` (the task manager's) is refused for a remote view.
- So is disabling or resetting a plugin that has processes running, and declining any
  plugin's process capability.
- Nothing that changes B's own layout goes for a remote view's work, even when it's
  delivered as B's own (a render's timer). That covers `SetLayout`, `Open`, `OpenChoosing`,
  `OpenNavigate`, `OpenInTab` and `Close`, gated at the one boundary they all pass
  (`registry::changes_local_layout` in `apply_effects_for`). A remote view's own opens never
  get there: `phone_effects` sends them back to its device, or drops them, first.
- The close authorization is issued only for input that is affirmatively Local, besides
  being the user's own (not `hal` input, not another plugin's, no remote origin). Input
  that's remote by provenance, or from nowhere known, gets none.
- After a reload or a restart in place, the host resumes hal.terminal's decided kills itself,
  with the host-only `resume-kills`, once the instance loads. `attach()` only hides those
  terminals; it never kills, so a remote view's render reaching the new instance first
  can't block the resume.

**The provenance rule (Astra round 5).** Every decision above reads one provenance context,
`plugins::provenance`: Local, Remote or Unknown, kept in a thread-local the registry owns.
None reads the delivery origin (`registry::remote_origin`), which only says where effects go.
- **Unknown counts as Remote.** A refusal for Unknown logs a warning naming the plugin and
  the queue it came through, so a capture site that was missed shows rather than a plugin
  quietly losing a function.
- **Local is set affirmatively** by the host's own pipeline (`call_as_host`,
  `call_as_host_quiet`, `remote::closing`'s calls and its local settle), `hal` and agent
  calls, the verified reaper round, plugin loads and their `init` effects, and the host's
  own events. Window input, keybindings, menus, the palette and local renders set Local
  only where nothing is set yet, so a queue's restored provenance stays.
- **Remote** is set by a remote view's event (`as_remote`) and render
  (`rendering_for_phone`), and wins over everything it's joined with.
- **Capture at enqueue, restore at delivery.** Every queue records the context with its
  work (`provenance::capture`, `defer`, `defer_local`, `Captured::within` for tasks) and sets
  it again when the work runs, through a drop guard. Coalesced work joins: a channel's
  changes, an HTTP callback shared by several requests, a host event held again by the storm
  guard. Any Remote part makes the whole Remote.
- **The queues**, each with its test:
  - Deferred effects (`registry::defer_effects`), and so `after_call`. Tested by the closing
    tests' render and event timers.
  - Plugin timers (`Effect::SetTimer`), with the reaper exception. Tested by
    `a_tainted_but_locally_delivered_callback_reaches_no_shell_and_no_layout` and the round
    3 and 4 tests.
  - Channel flushes (`channels::changed`/`flush`, joined per name). Tested by
    `a_remote_publication_reaches_subscribers_as_a_remote_views`.
  - Storm holds and requeues (`storm::hold`/`turned`). Tested by
    `a_held_event_keeps_its_provenance`.
  - Worker posts, replies and errors (`worker::Job`, `WorkerSide`, `Delivery`). Tested by
    `a_tainted_only_round_trip_keeps_its_provenance`.
  - HTTP requests and on-change callbacks (`http::Request`, joined per target). Tested by
    `a_callback_keeps_where_its_request_came_from`.
  - Storage commit answers (`kv_writer`). Tested by
    `an_answer_keeps_where_its_commit_came_from` and
    `answers_are_delivered_on_the_main_thread`.
  - Followed files (`textfiles::follow`). Captured, with no test of its own: it needs the
    watcher running.
  - `hal` and agent calls (`cli`, as Local) and plugin loads (`manager::swap_in`,
    `release_held_effects`, reload and publish tasks).
  - Every `cx.defer` in `src/plugins` goes through `provenance::defer` or `defer_local`, and
    every other `cx.spawn` there that leads to a plugin captures. The `defer` helpers are
    tested by `deferred_work_runs_with_what_was_set_when_it_was_queued`.
  - `every_queue_captures_or_says_why_not` (`plugins/provenance_queues_tests.rs`) scans all
    of `src/` but tests. It looks for `cx.defer`, `cx.spawn`, `window.defer`, `defer_in`,
    `cx.observe…`, `cx.subscribe…` and `on_next_frame`. A site passes if a capture form
    appears in the code (not comments) within a few lines of it: `provenance::capture`,
    `defer`, `defer_local`, `enter_local`, `local(`, `Captured::`, `.within(` or a restore.
    Otherwise it must be excused, with a reason, in one of two ways:
    - Files whose queues reach plugins only as host events, or not at all, are excused
      whole: `app_state`, `thread`, `updater`, `handoff`, `src/ui/` (webview aside) and so
      on. A new queue there needs nothing.
    - Files that do reach plugins can't be excused whole: `src/plugins/`, `src/remote/`,
      `src/computers/`, `processes`, `http`, `textfiles`, `watcher`, webview and
      `agent/plugins`. Their uncaptured queues are counted per (file, kind). A rename or an
      extraction within a file changes nothing, but a new uncaptured queue fails until it
      captures or its count goes up with a reason.
    An excuse or a count that no longer matches fails too. The test checks the source text
    only, not what a queue's work reaches: the reasons are reviewed by hand.
  - Host events (decision 2): process output and exit (`processes::deliver_local`, tested by
    `process_events_are_this_computers_own`), the file watcher, OS and app events,
    `NotificationsChanged`, `PhoneViewsChanged` and plugin reloads. These are Local by
    construction, since nothing remote enqueues them. `broadcast` sets Local only where
    nothing is set, so a channel's or a held event's restored provenance stays.
- **Delivery doesn't change.** A remote render's polling timer still fires as B's own, so
  its effects land on B. Other plugins' own Stop keeps working from a remote panel and from
  its callbacks. Only shells, the layout and ending processes app-wide are restricted.

**Documented limits:**
- Write access to B's data dir, or to A's, is out of scope.
- Host events are Local (decision 2 of Astra round 5). A paired device that can type into
  B's shell gets that shell's output back as a Local event. A customized terminal plugin
  reacting to that output could end the shell. The device can already type `exit`.
- A GPUI observer or subscription restores nothing of its own. It runs with what is set
  where GPUI fires it. Inside a `Captured::within` task, the scope spans the whole poll, so
  an observer fired in that update's effect flush inherits the task's provenance. Fired
  between callbacks, nothing is set: work it runs reads Unknown, so a decision it reaches is
  refused and logged, unless it first passes an entry that marks Local where nothing is set
  (`broadcast`, `run_command`, a view's input or render), where it counts as this
  computer's own. The structural test lists each such site with its reason.
- **Trust rule (decided with the user, Astra round 6).** Plugins the user installed or
  customized themselves are trusted, as write access to the user's own folders is.
  Built-ins stay fully guarded. Provenance protects against a remote device steering a
  built-in, and is defence in depth for the rest. Under this rule these are documented
  limits, not bugs:
  - A customized hal.terminal gets the host's own calls (`computer-*`, `local-closed`,
    `resume-kills`) and acts on them however it's written. The host no longer raises such a
    call to Local for a plugin that isn't the active built-in (`call_as_host`,
    `remote::closing::call_terminal`). What the copy does with the call keeps whatever
    provenance was set, Unknown if nothing was.
  - `PhoneViewsChanged` reaches a subscribed panel as Local (a host event). A user's
    plugin reacting to it could act as this computer's own.
- **Another device's requests are Remote.** The inbound loop (`remote::inbound`) runs each
  request's whole handling, reply included, inside `Captured::REMOTE.within`. Whatever it
  reaches is remote-caused: a thread action's host events reach `broadcast` and the other
  "Local unless set" entries as Remote
  (`a_remote_thread_action_reaches_local_unless_set_entries_as_remote`). No legitimate
  remote flow needs this computer's authority for a gated decision. Terminal create and
  close both reach hal.terminal through `remote::closing::call_terminal`, which marks the
  active built-in Local and leaves a customized copy at Remote
  (`a_remote_requests_close_reaches_the_builtin_as_local`).
  - Deferred work the built-in queues from such a Local call is applied Remote. Its capture
    says Local, but `Within` spans each poll's effect flush, and entering a capture joins it
    with the outer Remote. That's safe today because the terminal's kills are synchronous
    host calls made within the Local scope. A future closing step that needs a gated
    effect from that call would be refused, and would need to run outside the request's
    scope.
  Views were Remote already. Work a request starts that outlives it through a queue that
  doesn't capture (an agent's turn streaming later) is still Local or Unknown, as decision 2
  describes.
- **A remote archive and the built-in layout (Astra round 6, MUST 3).** A paired device
  archiving a thread makes the app emit `ThreadDeleted`. The GPUI subscriber broadcasts it
  as Remote now (see above), and the built-in layout handles it. Its pane changes are
  saved through its storage and its channel, not through gated effects, so they still
  apply. That handling can't end a shell or touch a
  pending close:
  - `close_thread` and `blank_offscreen` close or blank only panes and tabs whose reference
    is exactly `thread:<id>`. A terminal pane shows `hal.terminal/single`, so it stays, and
    so does every other tab of a pane it closes.
  - No workspace is removed (the last stays), so no workspace's shell goes with it.
  - A host event isn't an authorized invocation, so it can't report a close signal.
  - This computer's settling closes are cancelled only by a change of layout identity.
  - Removing a thread pane can change terminal membership: the panes and hidden tabs it
    closes take their Back and Forward with them, and that history may be all that keeps a
    terminal (Astra's review of b57b5d8f). What the archive drops is *released*
    (`layouts/src/workspaces/released.rs`). That covers three things:
    - Its own closes: `close_thread` and `blank_offscreen`. The layout compares the
      terminal references it holds before and after.
    - The host's pick of the next thread, when the archived thread was the active one. In
      the last content pane, that activation navigates the pane and clears its Forward
      (Astra round 7). The layout notes it's replacing an archived thread, and releases
      what that one activation drops. The note survives unrelated deletions until the
      replacement arrives: the host may make one first, such as a new chat's folder.
    - The render-time prune of a gone thread's hidden tabs in `fix_threads`. The only
      history it discards is those tabs, so it collects what they held as it closes them.
      An ordinary render walks nothing extra.
    The user's own navigation and closes keep stage 1's rule: what they drop is let go.
    - Each released reference stays in the published kept list, and `has-terminals`
      answers yes for it, until hal.terminal has parked it, or until a workspace holds it
      again. Then the layout's own membership takes over.
    - The layout asks with hal.terminal's `park-released` from host events only, never
      from a render. What a render released waits for the next event. Only the layout may
      call it. A list asked already isn't asked again, so a terminal that never answers
      gets no call per event. It is asked again when the list changes, when plugins
      change (hal.terminal may have reloaded), and once per list on the user's own input
      on this computer (a focus change). That last ask is this computer's, so its answer
      passes the layout-call gate that refused the answer to a remote archive's ask. The terminal parks each one that runs and isn't on this
      computer's screen, then saves and reads the save back, as pins are, even if the
      terminal was parked already. Only then does it answer `parked-released`, naming the
      references whose park is stored plus those that need none (ended, gone, another
      computer's). Only hal.terminal may call `parked-released`.
    - A refused save rolls back and answers no park. A terminal on screen in the last
      frame isn't answered at all: a later frame may drop its view, and the next ask parks
      it then.
    - Only the answer drops a reference from the kept list. A parked shell runs on, listed
      as not open anywhere (ctrl-`), and the reaper never makes it due.
    - A failed, refused or lost answer only keeps the references published, so the shells
      stay alive. Nothing is held back that the layout adds meanwhile: a terminal opened
      while an answer is pending is published at once.
    - The list is persisted with the workspaces, deduplicated, and limited to terminal
      references on load. Past 256 it logs once and drops nothing, and `park-released`
      names at most 256 at a time. It's bounded by what archives took from the layout:
      each entry is a terminal reference a workspace held. It shrinks as answers come,
      and when a workspace holds a reference again. With a terminal that never answers it
      only grows by further archives, and it keeps those shells alive, which is the safe
      side.
  - The answer is a call to the layout, so after a remote archive (Remote) the host's
    layout-call gate refuses it. The reference then stays published until the user's next
    input here asks again and its answer passes. That only keeps the shell running
    longer.
- **Remote-caused redraws.** A remote view's dispatch bumps interests, the render epoch
  moves, and B's window renders as Local (`render_view` marks Local where nothing's set). A
  render draws B's own state; a remote view changed that state only through the checks
  it passed when it changed it. The built-in layout and terminal render nothing that ends a
  shell or closes a pane. A render-armed timer of the built-in terminal is Local from a
  local render, but only its reaper rounds end shells, and those end only what nothing
  protects.
- B's own agents and plugins can end B's shells. Anything on B with process access already
  can (`kill`, a plugin's own `process-kill`, "Close hidden terminals" run from B's
  palette or from `hal` input). Stage 2 protects a shell from other devices' closes, not
  from what runs on B itself.
- A pin whose computer never comes back keeps its shell parked. One of these ends it:
  - "Close hidden terminals";
  - the shell exiting;
  - unpairing that computer.
- A device that only watched can never release its own pin.
- **A trusts B's answer about B's own process.** A enforces correlation and scope: an answer
  counts only for the close id, pairing, boot and generation it asked about, and only on
  the connection it went on. It can't prove a remote process died. A malicious B can always
  report `closed` for its own pending request and keep the shell running, but it can
  already do anything with its own processes, so that claim protects nothing it doesn't
  already control.

### Build plan and tests

**Two builders, split at the protocol.**

**Builder B** (branch `remote-terminals-close-b`):
- Its first commit is the protocol, reported by commit id.
- Then:
  - B's host: pins at mount, holds with their context at attach, the close pipeline and the
    status query, the live access re-resolution, the membership query call, the rate limit and
    reserved records, and the boot event (`src/remote/terminals.rs`, `views.rs`, `mod.rs`);
  - the registry's host-only list, all seven methods;
  - `hal.terminal`: the records and their migration, `computer-close`, `local-closed`, the
    reaper rules, pending kills and the catalog status.

**Builder A** (branch `remote-terminals-close-a`), after merging that commit:
- The authorization at the root input entry, and capturing and stripping the marker. Both
  are in the host and used on A and B, so this builder lands them before B wires up
  `local-closed`.
- The layouts' close branches publishing the marker, `terminal-closed`, `has-terminals` and
  `registry::query_layout`.
- `src/computers/term_close.rs`, with its identity, settle, queue and status recovery.
- Slot eviction.
- The test hook, in debug builds only.

**Tests:**
- **Authorization:**
  - the real root key or click on the built-in layout passes;
  - `registry::run_command`, `hal keys` (with `HAL_GRANT_ALL`), a user copy of the layout, a
    remote view, a timer, a popup callback, a trap and a marker published outside an
    authorized call are all refused, and none reaches the channel store.
- **Identity:** the same terminal under different `#ctx` values, with one kept only in Back
  for over 60 s, sends no close.
- **Generations:**
  - the own-device, second-connection case spends the generation, and a later replay is
    `stale`;
  - a replay after a reattach, and after the outcome expired.
- **Membership:**
  - a deterministic large layout past the work limit answers `unsure`;
  - intents on two or more computers, plus B's local closes, past the cutoff: one call per
    event, and the total references examined stay within 8,192;
  - `term-run-1` doesn't match `term-run-10`;
  - a result of the wrong length is `unsure`;
  - a completed query causes no further wakeups and no interest bump;
  - a query that returns an effect: the effect is never applied, and the answer is `unsure`;
  - an agent call with no thread, a `hal call`, a plugin's call, and a selected user copy of
    the layout never invoke the query;
  - a reappearance, then another hide, while offline and before any frame, still
    invalidates the old intent;
  - the empty-picker case: opened into an empty pane, before any frame, with `offscreen` and
    the kept list unchanged, it gives `yes`;
  - an unchanged kept list after a new frame;
  - a covered window;
  - a custom or reloading layout, and a query that returns an effect, give `unsure`;
  - A's settle and reappearance use the same query.
- **B's explicit close:**
  - a passive B-side loss after `retained` parks;
  - B's genuine close, settled, ends the shell;
  - remote `retained`, then B's explicit close while a phone shows it, then the phone
    disconnecting: still parked;
  - B undoing within the settle;
  - close, Undo, then a plugin's passive close of the restored pane, with no frame, then the
    settle: cancelled, and the shell keeps running.
- **Recovery:**
  - a lost reply, then a reappearance: status only;
  - a lost `not offered` or `retained`, then the viewer disconnecting, then a resend: the
    same recorded answer;
  - a lost `stale` or `rate`: nothing spent, the newer generation untouched;
  - exactly 255 other reserved or recent records plus *T*'s gen 1, then a fresh attach, a
    passive hide and a delayed gen 1 close: `stale`, and the shell keeps running;
  - a late reply to an older attach doesn't bring back its generation;
  - a device at its record limit;
  - gen 1 recovering while gen 2 is closed;
  - 64 intents in flight, then a 65th.
- **Durability:** a crash before and after each durable step, and a process still running
  across a restart in place with its kill pending.
- **Mixed versions:**
  - an old A with a new B, including a view that never sent `TerminalAttach`;
  - a new A with an old B.
- **End to end,** on two background test instances, using the debug-only hook for the
  positive path: the outcomes table's rows, plus a `hal keys cmd-w` that stays negative.

**Reviews:** each branch gets `rust-review` (Opus, high) and an Astra security review before
merge.

### Decided

The first design's four open questions were decided as decisions 11 to 14. The trust boundary
is decision 15.

## Stage 3: capability questions, history paging, Tailscale (to design before building)

Capability questions get their own `CapabilityQuestions` bit, gated by stored device kind,
the Computer feature and a desktop origin, apart from the terminal bits.

- **Semantics:** the same persistent yes and no as local cards. No new allow-once.
- **The question:** frozen and versioned when shown. Its capability list can grow after it's
  shown (`grants.rs:593`).
- **Checks on answer:** the connection, the mount that started it, the credential, the plugin
  and grantee, and the capability set.
- **Stale and competing answers:** a stale answer is rejected, and answers on B or another
  computer close every copy.
- **Probes and asking:** probes never ask (`:292`), and `gate` asks only with `ask`.
- **After an answer:** apply the grant and notify. Never replay the plugin's action; retry only
  a live, idempotent operation such as a create.
- **Synthetic answers** are refused where they come in.
- **History paging:** B's store keeps more (a budget per PTY), and gaps are filled on demand.
  Pages carry the epoch and an absolute range. A page that expired while the ring moved says
  so. Resize and history-clear rules carry over from stage 1.
- **Latency numbers over Tailscale,** direct and relayed.

## Stage 4: one parse on B, optional scroll-copy (to design before building)

- B's window panes paint from the core, like A, so B parses once. Local selection and scroll
  move per pane.
- A scroll-copy optimization, only if the stage-1 encoder benchmark shows editors cost
  enough: a screen move with zero effect on history.
- Colour-query answers in the active side's theme.

## Decided with the user (2026-12-04, round 3)


7. **Stage 1 ships with detach:** closing a remote terminal's tab on A detaches it; the shell stays parked on B until `exit` or B's "close hidden terminals". Closing that ends the shell comes with stage 2.
8. **OSC 52 copy reaches A in stage 1:** a program's live, bounded OSC 52 clipboard write goes to the clipboard of the side that is active on B at that moment, A included (via the existing remote copy-to-clipboard effect path), never replayed, clipboard reads stay disabled.
9. **Stage 1 as settled:** no further design review before building it.
10. **Opening a terminal on B from A is in stage 1,** so a headless server gets
    interactive terminals in one go. Closing still detaches until stage 2.


## Decided with the user (2026-12-06, round 4)

11. **A computer that showed a terminal and didn't close it holds it** (offline, lid closed,
    or the terminal only in its Back/Forward) until it closes it or is unpaired. A's close
    keeps the shell running then, parked.
12. **When B keeps the shell running after A's close,** A shows a toast: "Still running on
    <computer>: it's open elsewhere."
13. **A close made while B is unreachable** is retried for 10 minutes, then given up with a
    toast.
14. **Parked shells are listed in B's terminal list** in A's picker and ⌘K, marked "Not open
    anywhere". There's no separate group.
15. **Who may close (the trust boundary):** any paired device that has attached to the shell,
    and still has terminal access on B (checked live), may end it by closing its tab. Such a
    device can already type `exit`, so this guards against accidents (a close while someone
    else still uses the shell), not against a hostile device that has access. There's no
    creator or owner authority. Watching (a read-only or passive view) protects a shell but
    never grants a close.

## As built (stage 1)

Where the build differs from, or adds to, the design above:

- **Clearing the scrollback.** Once the core has moved its history out, alacritty's history
  is empty, so `CSI 3 J` can't show as a drop in its size. The core also spots `CSI 3 J` in
  the bytes (a small scanner that survives split reads) and feeds up to it separately, so
  the epoch goes up exactly when the program cleared (`src/processes/term_core.rs`).
- **The first preference.** A terminal no side has claimed yet takes the first preference
  stated, so B's window alone sizes a terminal as it always did, and a terminal created on a
  headless B takes A's size (`src/processes/size.rs`).
- **The user lane's bound is a paired computer's.** Only remote input is bounded and can be
  refused as busy; this computer's own input (and piped processes) queue as before
  (`src/processes/stdin.rs`). OSC 52's 64 KiB cap and 4-a-second rate apply to a paired
  computer's clipboard only.
- **Kitty keyboard flags** aren't handed over: alacritty runs with the kitty protocol off
  here (as B's local terminals always have), so programs never set them.
- **Frame parts travel as text.** `Event::TerminalFrame` carries a part as JSON text
  (`TermFramePart`): A checks its size against `MAX_PART` before decoding it, so no part
  expands into memory first. A frame is at most `MAX_FRAME_BYTES` of parts; B drops its
  history (as a gap), then its rows' styles and links, to stay under it.
- **A taller terminal** pulls rows back from history onto the screen, as B's window does: B
  keeps the newest screenful of moved rows in alacritty's scrollback for that, about 0.6 to
  2.4 MB a PTY. A frame says which numbered rows went back (`FrameMeta::history_retract`)
  and A drops just those; numbers keep going up. A width change still drops the kept copy
  first (moved rows never reflow), so after a resize that is wider and taller at once, or a
  widen with wrapped rows, B's cursor answers can differ from its window's by the rows its
  window pulled back. A resize on the alternate screen starts a new history epoch on the way
  back, so A's copy of the scrollback goes after a resize while vim or htop is up. B keeps
  the numbers of the kept rows in runs, so any sequence of grows, shrinks and scrolls
  retracts exactly the rows that came back; more than 16 grows between two frames retract
  from the epoch's start.
- **Frames past the limit** go without styles; the rows go again, styled, once a frame fits.
  History rows sent without styles stay so on A.
- **Local sizes are clamped to 200 × 500** like a paired computer's: a follower couldn't take
  a bigger screen.
- **Lifecycle refusals cover what a remote view leads to while its event is handled**,
  forwarded commands and plugin calls included. An effect deferred past that (a timer or a
  worker reply the view set up) runs without the remote origin, so it isn't refused there.
- **One model per handle.** A keeps a `ScreenModel` per attach handle (a mount and its
  process), not per (server, plugin, process): each handle has its own frame chain. Two A
  panes showing one terminal are two mounts, so two handles, and B's size arbiter decides
  between them by last activity.
- **Rows that can't fit a part on their own** (hundreds of distinct colours and links on one
  row) lose their links, then their underline colours, then their styles, in that order
  (`src/remote/term_stream.rs`).
- **Where things are:** B's core `src/processes/term_core.rs`, reader integration
  `src/processes/term_link.rs`, lanes `src/processes/stdin.rs`, arbiter
  `src/processes/size.rs`; B's handles and input `src/remote/terminals.rs`, frames and
  pacing `src/remote/term_stream.rs`; A's pure model, assembly and input queue
  `crates/remote-client/src/terminals.rs`, its worker side `src/computers/term_worker.rs`,
  main side and the create pane `src/computers/terminals.rs`, the pane
  `src/ui/terminal/remote.rs`; the terminal plugin's parking and `computer-create`
  `plugins/terminal/src/lib.rs`.
- **Test hooks** (`src/dev.rs`, `src/dev_terminals.rs`): `HAL_TERMINAL_INPUT`,
  `HAL_CLIPBOARD_FILE`, `HAL_TERMINAL_DUMP`, `HAL_TERMINAL_PROBE` and `HAL_DROP_REPLY`.
  `scripts/terminal-traces.py` writes synthetic traces for the encoder benchmark
  (`src/remote/terminals_bench.rs`).

## Existing libraries

Checked before building (2026-12-04): `vt100`, `termwiz`, `wezterm-term` with wezterm's mux
codec, mosh's state sync, tmux control mode, zellij, an SSH terminal on A, VS Code's remote
terminals, Zed and Warp, `avt` and `shpool`. None replaces more than the emulator, the row
encoding and history numbering, about a sixth of stage 1, and each would cost fidelity
(`vt100`, `avt`: no kitty keyboard, palette or hyperlinks), a second emulator and an
unreleased git dependency (`wezterm-term`), a GPL licence (mosh), or an external dependency
and a replica over raw bytes (tmux). Stage 1 keeps `alacritty_terminal` on both sides of the
comparison, so remote and local terminals behave alike. wezterm's mux codec (stable row
numbers, dirty line ranges) was the reference for the frame encoder. An "Open an SSH terminal
on B" launcher for Tailscale hosts with sshd would be a cheap stopgap for new shells, apart
from this.
