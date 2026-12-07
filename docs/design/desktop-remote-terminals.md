# Interactive terminals on a paired computer (T-w0ki)

Status: stage 1 built (2026-12-05). Stage 2 built (2026-12-06), then rebuilt plain (2026-12-07).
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

## Stage 2: closing (built plain, 2026-12-07)

When you close a remote terminal's last pane on A, its shell on B ends unless something on B
still shows it, just as when you close a local terminal's last pane. This needs
`Feature::TerminalClose` on both sides; without it, closing detaches as in stage 1.

The first build (#380 stage 2, b0d8df0e) put a trust layer on top of this: a provenance
context on every queue, authorized close signals, holds with generations, decided records,
host-only methods. Under the threat model in `AGENTS.md` (paired devices and plugins are
trusted; only the transport is defended), that was rebuilt plain (#476). The behaviour is
the same.

### What closing means

- **Local terminals** (`plugins/terminal`): a shell ends once no pane shows it, on screen or
  off, and no pane's Back/Forward keeps it, checked again 1.5 s later (`REAP`). ctrl-` hides
  a shell without ending it: it's parked. Terminals no computer has shown keep working
  exactly this way.
- **Pins.** A paired computer that shows a terminal in a desktop view pins it (`computer-pin`,
  from the host when it renders the view). A pinned shell parks rather than ends when nothing
  shows it, so a tab on a computer that's offline, asleep or only has it in Back/Forward
  keeps it. The pin goes when that computer closes it, is unpaired (`computer-devices`), or
  B's user ends the terminal. Stage 1's `computer_seen` becomes pins of device `""`.
- **`retained`** marks a shell a close kept running: it parks whenever it stops being shown,
  until it ends.

### The close signal

`hal.layouts`' close branches (a tab, a pane, a workspace) publish the terminal references
that close removed on the channel `hal.layout-close/v1`, key `closed`. Navigation, evicting
history, clearing Forward and `close_reference` (another plugin's close, ctrl-`) publish
nothing, so what they let go of parks. The host takes that publish as the signal
(`src/plugins/layout_close.rs`) and never keeps it as channel state: A's terminals of a
paired computer go to `computers::term_close`, B's own to `remote::closing::local_closed`.

### Membership

The layout's `has-terminals [server₁, process₁, …]` answers `yes`, `no` or `unsure` for
each terminal: whether a reference to it, in any context, is in any workspace's panes, tabs
or Back/Forward (`plugins/layouts/src/membership.rs`). It's a bounded scan: at most 128
identities a call (`MAX_ASKED`), and past 8,192 references examined (`WORK_LIMIT`) what
isn't found is `unsure`. The host asks it at most 8 times a turn of the run loop
(`MAX_SCANS`); past that, `unsure`. Anything but `no` keeps the shell running. A headless
app has no layout: `no`.

### On A

1. A close of a paired computer's terminal is recorded if that computer grants
   `TerminalClose` and A's last frame didn't say the shell exited.
2. It settles for 1.5 s. Then, and before every send, `has-terminals` must say `no`;
   otherwise the close is dropped and the shell keeps running there.
3. `TerminalClose { process }` goes once the computer is connected, and again every 2 s
   while no answer comes, for up to 10 minutes from the close. Sending it again is harmless:
   a terminal that's gone answers `closed`.
4. The answer:
   - `closed`: the layout's `terminal-closed [server, process]` drops any workspace's shell
     record naming it.
   - `kept`: "Still running on <B>: it's open elsewhere."
   - anything else: "Couldn't confirm whether the terminal on <B> closed."
   - Never sent in 10 minutes: "Couldn't reach <B> to close its terminal: it keeps running
     there." Sent but unanswered: "Couldn't confirm…".

Nothing is saved on A: a restart forgets closes under way, and B's terminal list shows what
became of them.

### On B

`TerminalClose { process }` from a connection: the host asks `has-terminals ["", process]`
and whether another connection's view shows the terminal (the closing connection's own
don't count: the pane it closed may stay mounted a while), then calls the terminal
plugin's `computer-close [device, process, membership, remote]`. The plugin drops that
device's pin, and keeps the shell (adding a `retained` mark) if the layout has it, another
view shows it, B's window shows it or left it less than a reap round ago, another device
pins it, or B's user parked it. Otherwise it ends it: the kill is saved with the removal
and sent again after a reload until the exit is seen. It answers `closed` or `kept`.

B's own close of a pinned or retained terminal (`local-closed`) settles 1.5 s, then the same
rules apply, except that a `retained` mark doesn't keep it.

### Archived threads

An archive that closes a thread's tabs lets their terminals go from the layout's history,
which isn't the user closing them: the layout asks `hal.terminal` to park them
(`park-released`, `plugins/layouts/src/workspaces/released.rs`), so they're listed "Not open
anywhere" rather than reaped.

### Parked shells in A's picker

B's catalog lists every terminal, and A's pane picker and ⌘K list B's entries under B. A
running terminal no view shows has status "Not open anywhere", keyword "parked" (decision
14). A device's created terminals are capped at 32 running ones; the `full` refusal says
"<B> already runs 32 terminals opened from this device. Close some: they're listed under
<B>."

### Contracts

- **WIT:** no change.
- **Protocol:** `Feature::TerminalClose` (granted only with `TerminalInput`),
  `Request::TerminalClose { process }`, `Response::TerminalClosed { outcome: closed | kept }`;
  an unknown outcome reads as `Unknown`, which A treats as unconfirmed. A peer from before
  stage 2 never grants the feature, so neither side sends anything. Main builds from
  2026-12-06 and 07 (the first stage 2) grant it but speak the old shape (`close`, `gen` and
  `boot` on the request, `retained` and `why` on the answer). A mismatch only ends a close
  unconfirmed: this A's request fails to decode on such a B, which answers with an error, so
  A toasts "Couldn't confirm" once and stops. Such an A gets no `hold` from this B's
  attach, so it never sends a close here.
- **Persisted:** `hal.terminal`'s session has `pins`, `retained` and `kills`, and still writes
  `computer_seen` (the pinned and retained terminals) for an older build. Sessions from the
  first build, with `holds`, `decided` and `next_generation`, load with those ignored.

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
15. **Who may close:** any paired device granted `TerminalClose` may end a shell by closing
    its last view of it. Such a device can already type `exit`, so the rules guard against
    accidents (a close while something else still shows the shell), not against the device.
    (Revised 2026-12-07, #473/#476: the first build bound the right to an attach, with
    generations; that went with the rest of the trust layer.)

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
