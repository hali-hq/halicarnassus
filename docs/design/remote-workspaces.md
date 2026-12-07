# A workspace about a paired computer's project (#392)

Status: design, 2026-12-05. It has the user's answers to its open questions (sections 10 and
11), and is revised after Astra's security challenge of `f38225f9` and its re-check of `f1fa8f7c`
(section 12). Not built.

Terms: **A** is the computer you sit at. **B** is the paired computer (a Mac or a headless Linux
server). Examples: B is "Ada's MacBook Pro", its project `/Users/me/app`.

## Decided already (#392, with the user, 2026-12-03)

- A workspace is tagged with a **remote project**, never with a computer on its own.
- The **existing tag menu** (`plugins/layouts/src/workspaces.rs`) lists paired computers'
  projects, each with the computer chip. A sidebar "Open in a new workspace" comes later.
- **B where it can, A otherwise.** New panes, the pane picker and ⌘K open B's panels for that
  project, drawn by B as in remote panels. What only exists on A (the browser, Settings,
  local-only plugins) opens as local panes. Panels that say `NOT_HERE` there hand over to B's.
- A **new thread** in that workspace starts on B, in that project.
- **Marks:** a remote workspace hides its own computer's marks; anything local there gets a
  small "this device" mark (decided 2026-12-05: the interface never says "Mac", since
  Windows and Linux are coming). Other workspaces keep remote marks as they are.

## What's built already

Most of the routing exists, because a workspace whose focused thread is on B already behaves
like this. The tag only adds a way to get there without a thread, and keeps it there.

- `workspace-context.project` is a plain string. A qualified project id
  (`remote:<server>:<path on B>`) already flows through `set-workspace-context`, and
  `Here::remote()` and `Here::project()` already read it.
- The pane picker uses `computer_place()`, which takes the tagged project when it's remote, and
  lists `host::computer_panels`/`computer_entries` in place of A's (`tiling/picker.rs:207`).
- "New thread" puts the tagged project first (`tiling/open.rs:309`), and
  `Effect::NewPaneThread(remote:…)` becomes a draft on B (`src/computers/routing.rs:698`). The
  composer already says "Message app on Ada's MacBook Pro…" for it.
- "New terminal on B" is a computer entry when B grants `TerminalCreate`, and its pane asks the
  user to confirm before anything is sent (`src/computers/terminals.rs`).

So the new code is: the tag menu, the label, the marks, the draft gate, the hand-over, ⌘K and
ctrl-`.

## 1. Tagging and what's persisted

**The menu.** It keeps "No project" and A's projects first. Then comes one group per paired
computer from `host::remote_servers()`, in Settings' order. Each group starts with a heading row
(the computer's mark and name, not selectable, skipped by the arrow keys), then that computer's
projects from `host::remote_threads(server).projects` (each with its name, and its path as the
detail). An offline computer's group lists what it shared last, greyed but pickable. A
computer that hasn't synced yet since launch shows its heading with "Connecting…". Computers
that need pairing again aren't listed. Each row's action value is the full qualified id, and
the ticked row compares it in full.

**Persisted, per workspace:**

- `project`: the qualified id, `remote:<server id>:<path on B>` (the existing field). That's
  the computer's id plus B's own project id. The server id never changes, so a rename only
  changes the label.
- `shell`, new and optional: the terminal this workspace created on B (section 4).

Nothing of B's display names is written. Old files hold local paths and no `shell`, and load as
before. A build from before remote clients would read a remote tag as a folder that doesn't
exist. Going back to such a build isn't supported. Every build since then refuses remote paths
in the host.

**The tag follows the server id, across pairings** (decided, section 11). Pairing again under the
same id, with or without forgetting first, brings the tag and its panes and shell record back as
they were. Only actions that were on their way under the old pairing are stopped (section 5).

**Rename:** a renamed computer or project changes only the label, which is read live from
`remote-servers` and `remote-threads`. **A project B no longer lists** (moved or removed on B,
confirmed on a synced connection) keeps the tag, and the tab says "not on Ada's MacBook Pro any
more". Its menu ticks nothing.

**Label** (the workspace tab): its name if the user gave one. Otherwise B's project name, or the
path's last part until B's list arrives (after a cold start with B offline). Beside it, the
project's initials icon (B's project icon file is on B, so none is drawn) and **B's computer
mark** with its connection dot. The tooltip says "app on Ada's MacBook Pro". `hal open
--workspace <name>` matches this label as it does a local one, and refuses an ambiguous one
(built).

**Look-alikes.** Two paired computers can share a name or initials, and one computer can have
two projects with the same name. When names collide, every place that names the computer adds a
stable disambiguator: the end of the server id, as in "Ada's MacBook Pro (…3f9a)". It starts at
four hex digits and grows a digit at a time until every rendered label is unique. Server ids are
distinct, so this always ends. That covers menu headings, tab tooltips, the composer placeholder, the terminal
confirmation and the mark's tooltip. When project names collide, the path goes in the tooltip and
the menu detail. Accessibility labels always include the computer's name (disambiguated) and the
project path.

## 2. Routing, per entry point

"Context-following" below means a panel that opens on what the workspace is about
(`workspace::here()`), rather than on something named in its reference. Everything in this
section applies while the computer is paired. A forgotten computer's tag routes nowhere
(section 5).

| Entry point | In a workspace tagged with a project on B |
|---|---|
| New pane / "New thread" (⌘⇧N, picker row) | Starts a thread on B, in the project (built; gated as in section 3) |
| Pane picker | B's panels and B's entries (built). Local launchers B also offers are hidden. Local *open items* (a local terminal, a local repo's history) stay listed with the "this device" mark (a change: today every local entry of a kind B offers is hidden) |
| ⌘K | The same lists and rule as the picker (new: the palette reads `computer_panels`/`computer_entries` for the tag). B's threads in that project are ranked like the current project's. Commands and Settings stay A's. The Files tab has no local folder, so it shows one row: "Open Files on <computer>" ("Open Files on Ada's MacBook Pro") |
| Sidebar | Unchanged: it's global and already grouped by computer. Clicking a thread opens what it names: a local thread stays local (marked) |
| Links | Unchanged: `http(s)` opens in A's browser or A's claiming plugin (marked), and file paths in B's transcripts stay inert. Following B's link claims is later |
| Files, Changes, Git history, Background, Agents, Tasks | Opened by a key, a command or a restored layout, the local panel **hands over** to B's (below) |
| Threads | A `thread:` reference opens the thread it names, wherever that thread is |
| Terminals | ctrl-` and "New terminal" go to B (section 4). B's other terminals are listed in the picker and ⌘K under their own titles, to open explicitly. A local terminal opened explicitly stays local, marked |
| App panels B doesn't offer (Settings, browser, Usage, local-only plugins) | Local, marked |

**The hand-over.** Whenever a context-following panel would say `NOT_HERE` because `here` is
remote, it calls a new SDK helper, `hal_sdk::remote::hand_over(view, reference)`. The helper is
thin: the layout decides the destination, never the plugin.

1. It does nothing for a view mounted elsewhere (`mounted_elsewhere(view)`: a phone's or
   another computer's), or when no tag is known (below).
2. It asks `hal.layouts` to `hand-over [slot, reference, view]`, a `call-plugin` method like
   `replace-in-pane`. **The layout derives B's reference itself**, from the tag of the
   workspace that owns `slot`, and finds the equivalent **exactly**:
   - for a panel, the same plugin and panel id in `host::computer_panels(tag, "")`;
   - for a launcher, the entry in `host::computer_entries(tag)` with the same owning plugin and
     the same inner reference (`hal.changes.pane:new`). Never just the first entry of that kind,
     which can be an item that's already open.
   - for another of that plugin's references that follows the workspace (`hal.changes.pane:follow`,
     from a restored layout), that computer's launcher of the same kind, `<kind>:new`, from the
     same plugin (stage 2).

   The owning plugin is the caller: `hand-over` comes only from `call-plugin`, and a plugin
   can hand over only a pane it draws on this device right now (`host::views()`: the asking
   view `view` is in that slot of the tiling layout's own view, not a slot of the same name
   nested in another panel, and shows `reference`, drawn by the caller), and only a `panel:` of its own or a `<kind>:new` or
   `<kind>:follow` reference. A pinned item (a checkout, a commit) stays this device's. Nothing
   a remote view leads to can reach the layout, however its id is spelled: the host checks the
   resolved plugin id.

   It applies only if the slot still shows `reference` (in front or in a hidden tab) and the
   workspace still has a remote tag. Then it replaces it **in place**: no focus change, no
   reveal, no pane opened beside, nothing if the slot is gone. It also keeps `reference` out of
   the pane's Back history, so ⌘[ can't return to a local panel that would hand over again.
3. `call-plugin` returns no reply, so the panel works out the reason to show while it waits by
   itself: the error from `host::computer_panels` (B offline before its first catalog, B older,
   B forgotten), or its own `computers: false`. It shows that reason instead of `NOT_HERE`.
   Reading `computer_panels` subscribes to `catalog`, so the panel asks again once B's catalog
   arrives, and the swap still doesn't take the focus. The panel goes by the workspace on
   screen and the layout by the pane's own, so they can disagree for a frame: the layout logs
   why it refused, and a render that finds nothing to ask forgets the ask, so it's asked again
   once it applies again. A mounted view can only take the keyboard on this device while its
   mount already has it.

**No tag known never means local.** Before the layout has published a context (at launch, or
with a layout that has no workspaces), `host::current_workspace()` is none. The hand-over then
waits, ⌘K and the picker show every computer's marks, and new threads go by the layout's own
saved tag. Nothing falls back to a local folder or a local panel because the snapshot is missing.

Which panels hand over (stage 2): Files (following the workspace), Changes (its launcher and
`follow`) and Git history's launcher. Background and Agents are drawer sections bound to the
thread named in their props, never panes about the workspace, so they never say `NOT_HERE` and
have nothing to hand over; the conversation's drawer already shows B's sections for B's threads.
Tasks is GitHub issues now, which aren't a panel. Git history showing a named repository, and
Files or Changes showing a named thread, aren't context-following: they keep saying `NOT_HERE`.

The hand-over lives in each plugin, not in the layout's `open`. Only the plugin knows whether
it follows the context: `panel:hal.usage/card` doesn't, `panel:hal.files/pane` does. A
following or unresolved pane restored from before the tag, or present when the tag is set,
hands over the same way.

**Decided (stage 2 review): retagging leaves resolved panes alone.** A pane that already shows
this device's project or thread (a Changes launcher that resolved to `hal.changes.pane:/path`
or `…:thread:<id>`, a Files pane pinned to the project or bound to a thread) stays as it is
when the workspace is tagged with B's project, marked "This device". Only new panels and
unresolved ones (launchers and `follow`) hand over. Telling "pinned by the workspace" from
"pinned by the user" would need the panels to remember which, and swapping what the user is
looking at on a retag is the surprise this avoids. The
`NOT_HERE` guard stays for everything else (untagged workspaces showing a remote thread through
an older B, phones).

Untagging, or tagging with a local project, leaves B's panes as they are: they carry B's context
in their references. They get their computer mark back, because the workspace is no longer B's.

**Layout repair** (`tiling/open.rs:220`) replaces a pane whose thread is removed or forgotten
with another conversation, local ones included. In a tagged workspace, it leaves an empty
picker pane instead, even when a local thread is the only candidate.

## 3. New threads

Built: the tagged project wins, and the draft is `remote:<B>:new-…` in that project. The composer
shows B's models, efforts and modes, and the placeholder "Message app on Ada's MacBook Pro…". It
keeps naming B even though the marks are hidden, because it says where the message goes, not
which computer a pane belongs to.

**The draft gate** applies to every remote draft, the sidebar's "+" included. A new thread's
first message, and its uploads, leave A only when **this connection** has B's project list and
that list has the draft's **exact** project id. "This connection" matters: the list counts only
once it has arrived on the current connection, and that resets on every connection. Today a
text-only new thread goes out as soon as the draft exists (`src/computers/sends.rs:438`).
Besides, the session replays a held `NewThread` at Welcome, before B's list arrives
(`crates/remote-client/src/session.rs:1735`), and the last upload's completion submits
directly (`sends.rs:508`). So the gate sits at every place a `NewThread` can reach the wire:

- **In the session** (`crates/remote-client`), which knows each connection's project list: a
  `NewThread` op is sent, first time or replayed, only once that connection's `Event::Projects`
  has arrived and lists its `cwd` exactly. That covers the first send, the replay at Welcome and
  the submission after the last upload, since all of them go through `call_made` or the resend
  list.
- **At each draft upload, on the link thread.** A check on the app thread isn't enough. The
  app thread can see the project offered and release a queued image, then a `Projects` update
  removing it arrives on the link, and the closure still builds the `Upload` and sends it
  (`src/computers/actions.rs:335`, `session.rs:1252`). So a draft's upload carries the draft's
  expected project into the link closure, as local metadata that never goes on the wire. The
  session checks that project against the current connection's list right before sending each
  `Upload`. If it's missing, the upload isn't sent, and the send stops, never sent, with the draft
  intact. Uploads for existing threads aren't changed. `sends.rs` keeps its own check before it
  queues uploads, so a project that's clearly gone doesn't queue anything.

**Where the guarantee sits: admission to the link, not the wire.** The check runs when each
request or upload is admitted to the link, that is, when the session hands it to its sealed
outbox. Frames already admitted, queued behind the write window, aren't recalled if a removal
is processed after them. They may still go out. The outbox carries no project metadata, and
that's accepted: the window is a few frames on one connection, and B's own check (#421) is the
backstop. A held request also never goes after the hold's limit (nine minutes from when it
was made), whatever the list says, because B forgets ops after ten. While connected and waiting
for the list, a hold check runs, and admission checks the age again.

What the user sees:

- Until then the send stays held: "Waiting for Ada's MacBook Pro…" while offline or not yet
  synced, and the placeholder adds "(offline)".
- If the list arrives without that project:
  - **Never sent:** the op stops with "app isn't on Ada's MacBook Pro any more", and the draft
    stays intact.
  - **Possibly sent earlier** (it went out on an earlier connection without an answer): it keeps
    its op and becomes unconfirmed, as built, and isn't sent again. B remembers ops, so a
    retry with the same op never starts a second thread.
- If the project disappears during an upload, no further `Upload` frame goes out, and the
  submission after it is gated in the same way.
- Replies to an earlier connection are already rejected.
- A send that was held when B is paired again is stopped instead (section 5).

**What B promises, explicitly kept as it is.** B's `NewThread` accepts any folder inside a project
it offers, worktrees included (`src/remote/mod.rs:3645`): phones and computers rely on that for
worktrees. So a nested project removed on B while its parent stays offered still passes B's
check. That's within what B's user offered, so B isn't changed. A's exact-project rule is A's
promise to its own user. A narrower rule on B would be its own issue, if ever wanted.

**The race after A's check isn't covered by B yet (#421).** B takes a snapshot of its project
paths before an asynchronous folder lookup, then checks only pairing and access before creating
the thread (`src/remote/mod.rs:3578`). So a project B removes during that lookup can still get
the thread. Once #421 lands, B checks again at creation. If the folder is then no longer inside
any offered project, B refuses and the draft stays intact. If it's inside a parent B still
offers, the thread starts there, and its row shows B's real path. #421 blocks stage 1.

The toast `new-thread:remote-project-unknown` stays only for an untagged workspace whose remote
thread's project isn't known yet.

## 4. Terminals

- **"New terminal" in a remote workspace** (the picker, ⌘K, the terminal plugin's own "New
  terminal" command) opens `remote:<B>:terminal:new` with the tag's context and a fresh create
  id. It goes through the **existing confirm-in-pane create**: the pane asks "Open a terminal on
  Ada's MacBook Pro?" (with the path when the name is ambiguous), and nothing is sent until the
  user confirms there. Without B's `TerminalCreate` grant, the pane says "Ada's MacBook Pro
  doesn't open terminals for this device". It never falls back to a terminal on A.
- **A terminal reference's context is presentation, not provenance.** A wraps every computer
  entry, B's existing terminals included, in the workspace's context
  (`src/computers/panels.rs:1828`). So a `remote:<B>:terminal:<id>` with this project's context
  says nothing about where that shell was started. Automatic reuse never goes by it, and never
  by `panes::KEPT_CHANNEL`, which merges every workspace's history.
- **The workspace's own shell, recorded only by the host.** Today a confirmed create puts its
  terminal in the pane with the generic `replace-in-pane`. Any plugin can call that, and it says
  nothing about an approved create (`plugins/layouts/src/lib.rs:697`). So a successful create
  instead calls a new, dedicated layouts method, `terminal-created [slot, create reference,
  terminal reference]`, and only the host may call it:
  - the registry refuses it from `hal call` and from other plugins' `call-plugin`, as it already
    refuses internal methods;
  - `hal.layouts` also requires an empty `caller.plugin` and `caller.thread`.

  It does two separate things, with separate checks:
  - **Placement, in every workspace, tagged or not, as today:** if the slot still shows exactly
    that create reference with its create id, the terminal replaces it in place
    (`src/computers/terminals.rs:678`). Otherwise nothing is placed.
  - **Recording, only in a tagged workspace,** after a successful placement, and only if all of
    these hold:
    - the reply is an existing terminal's reference. `TerminalCreated.reference` is free text,
      so it must parse as `terminal:<id>` with a non-empty id other than `new`;
    - both references are on the tag's server;
    - the create's context project is the workspace's tag;
    - this workspace was waiting for that create. Right after the user's click mints a create id
      and places it, the host calls another host-only method, `shell-pending [slot, create
      reference]`, and the layout notes the create on the workspace holding that pane. The note is
      never saved and goes with the workspace or a new tag. The host also remembers which layout
      took it, and calls `terminal-created` only while that layout is still shown; otherwise the
      terminal is only placed. So an id carried from elsewhere (recovered after a restart, or
      copied from a sibling), a workspace that closed while it waited (its id and pane ids are
      reused), or a layout change while B answers, places without recording.

    Then the layout records `shell = {project, reference}` on that workspace.

  Generic `replace-in-pane` never sets the record. A later create in the same workspace replaces
  the record, and retagging drops it.
- **ctrl-` (reuse this folder's shell)** in a remote workspace. `call-plugin` returns no reply
  (WIT `call-plugin`), so the terminal plugin's toggle doesn't ask for the record. It hands
  the action over: it calls `hal.layouts`' `toggle-workspace-shell [slot, tag]`, a
  `call-plugin` method.
  - **`slot`** is the slot of the view the key went to. Pane ids are unique across workspaces,
    and the layout maps any slot it placed, the sidebar's included, to the workspace whose tree
    holds it. That workspace is the one acted on, even if another workspace has come to the
    front since. Two workspaces with the same tag keep their own shells.
  - The layout acts only if that workspace still has `tag`. With no view (no focus anywhere),
    nothing happens.
  - Every focus, hide and placement stays inside that workspace.

  In that workspace:
  1. If there's a record whose project is the tag, toggle that reference: focus it where it's
     shown, hide it if it's focused, or open it again, which re-attaches to the shell parked on
     B.
  2. Otherwise it opens the create launcher from `host::computer_entries(tag)` ("New terminal on
     B", with the tag's context), focused, with the confirm. Tab then Enter confirms (the
     existing arming check: focus alone, which a thread can move, never confirms). Reuse never
     asks. While a create this workspace waits for (`shell-pending`) is still opening, that pane
     is toggled instead, so no second launcher asks again. A launcher showing a create id from
     elsewhere is never picked: confirming it again could bring back another workspace's shell.

  Hiding a remote terminal detaches it, and it stays parked on B (terminals stage 1). If the
  recorded shell has ended, its pane says so and offers "Open a new terminal", which goes
  through the confirm and replaces the record. B's other shells, and A's shells created from
  other workspaces, are never picked automatically: they're listed to open explicitly.
- **A terminal on A, picked explicitly** (This Mac's "Terminal" in the picker or ⌘K), opens on
  A in A's home folder (marked, in a tagged workspace). In a workspace about another computer
  that isn't a paired computer's tag (an untagged one on B's thread, or a forgotten computer's
  tag), ctrl-` and "New terminal" open nothing; ctrl-` still hides terminals on screen.

## 5. Offline, forgotten, paired again, renamed

| B is | Workspace tab | Panes | Afterwards |
|---|---|---|---|
| Connecting / offline | Label kept; B's mark shows the offline dot | B's panels keep their last tree, greyed and inert (built). Threads readable. A new thread is a held draft | On reconnect, mounts remount (built), held sends pass the gate, and the hand-over completes |
| Renamed (computer or project) | New name, live | Unchanged | — |
| Project gone on B | "not on Ada's MacBook Pro any more" | B's panes for that project say so (B refuses the mount) | Re-adding the folder on B brings it back |
| Forgotten | Label kept, marked "forgotten"; routes nowhere; its menu offers another project or "No project" | B's panes as remote panels already treat a forgotten computer. Local panes stay. The `shell` record stays with the tag | Pairing the same server id again brings the tag back by itself, and the record with it |
| Paired again (same server id, with or without forgetting) | Unchanged; the tag carries over | Carry over; they remount on the new link. The `shell` record carries over | In-flight actions from the old pairing are stopped (below) |

**In-flight actions don't cross pairings** (A's host, #420). When a pairing completes for a
server id that was already paired, or was paired before it was forgotten, A's host stops what
was on its way under the old pairing instead of sending it on the new link:

- sends never handed to the old link (new threads and messages alike, their images being read
  or uploaded, or waiting for that) stop with "Ada's MacBook Pro was paired again: not sent",
  and the draft or text stays intact to send again;
- sends already handed to the old link, held or gone out, become unconfirmed and keep their op,
  whatever the link last said: it may have written one before this side heard. They can't be
  retried on the new pairing, which is a new device to B, so their op could run twice. The
  same goes for a failed or unconfirmed send from the old pairing whose op went out, and it
  says so at once ("Ada's MacBook Pro was paired again: this may already have run there");
- uploads in progress are dropped, and what the old link still answers is ignored;
- terminal create approvals are retired, so a pane still creating asks for the confirm again.

Drafts stay intact when the computer is paired again without Forget. An explicit Forget keeps
its existing behaviour: it drops that computer's pending sends and drafts, so after Forget and
a new pairing nothing is left to go out.

All of these are in memory only. A completed pairing queues its server
(`Computers::take_repaired`, beside the relink hook `take_relinked`), and `stop_repaired`
(`src/computers/mod.rs`) handles it before anything can pump sends. So this needs no pairing
generation, no persisted field and no WIT field. A pairing can only complete while the app runs, and in-flight actions
don't outlive the app, so nothing needs remembering across a restart. Today `panels::relinked`
reopens the old pairing's mounts on the new link, and that stays: panes carry over by decision.
#420 covers the in-flight part.

## 6. Marks

The workspace's **own computer** is the server of its **explicit tag**: `ws.project` in
`hal.layouts`, and `host::current_workspace().project` elsewhere (a new SDK helper,
`workspace::tagged_computer()`). It's never `Here::project()`, which also resolves an untagged
workspace focused on a thread on B. Such a workspace keeps every remote mark.

- **Pane header and tabs** (`tiling/render.rs`): references on the own computer get no mark.
  Local references get the "this device" mark, except the sidebar, which is part of the window.
  References on a third computer keep theirs. When every tab in a pane is local, the pane
  header carries one "this device" mark (as one-computer panes do today).
- **Picker and ⌘K rows:** the own computer's rows have no mark and no group heading. Local
  panels, entries and threads get "this device", and their accessibility labels say "on this
  device". Commands and Settings get none: they're A's in every workspace.
- **Sidebar rows:** unchanged.
- **Workspace tab:** B's mark (section 1). That's where you see which computer you're on.
- **A forgotten computer's tag** puts its marks back everywhere, since the workspace routes
  nowhere then.
- **"This device" mark:** a new SDK helper, `remote::this_device_mark()`, in the computer
  mark's shape and size (`COMPUTER_MARK_SIZE`), with a neutral glyph (a monitor outline, not a
  laptop that reads as a Mac), no status dot, the label "This device" and the tooltip "On this
  device". No interface text names a Mac. When computer marks become initials (separate
  issue), it can use this device's initials once the host exposes its own name.

Normal workspaces don't change.

## 7. Contracts

- **WIT:** none. The context's project already takes a qualified id. `remote-servers`,
  `remote-threads`, `computer-panels`, `computer-entries` and `thread-presence` give the menu,
  the label, the hand-over and the offline states. The pairing-generation field proposed in
  `f1fa8f7c` is dropped: with tags following the server id (section 11), only A's host needs to
  know about a new pairing, and it already does.
- **A's host and `crates/remote-client`:** the draft gate in the session and in `sends.rs`
  (section 3), stopping in-flight actions on a new pairing (section 5, #420), and the create
  pane calling `terminal-created` (section 4).
- **SDK** (plugin-side): `remote::hand_over`, `remote::this_device_mark`,
  `workspace::tagged_computer`.
- **`hal.layouts` methods** (`call-plugin`, no WIT, none returns anything):
  - `hand-over [slot, reference, view]` derives B's reference itself (section 2);
  - `terminal-created`, host only, is the only way the `shell` record is set, and only for a
    create `shell-pending` (host only too) made that workspace wait for (section 4);
  - `toggle-workspace-shell [slot, tag]`, scoped to the workspace that holds `slot` (section 4).
- **Remote protocol:** none. Everything A asks of B already has a request and a check:
  `NewThread`, `MountView` and its follow-ups, `TerminalCreate`, `TerminalAttach`.
- **Persisted formats:** additive only: the optional `shell` per workspace, next to `project`.
  Older files load unchanged (section 1).
- **Behaviour change in a shared helper:** `with_computer_entries` hides only A's launchers of
  the kinds B offers, not A's open items (section 2).

## 8. Security

Threat model: B's user trusts A only as far as B's access settings allow. A compromised A must
not get past B's gates, reach projects B hasn't offered, or confuse B about the project or
thread. A's user mustn't be tricked into acting on the wrong computer, project or shell. Out of
scope: attacks that need write access to the user's own folders or to Hali's data dir.

**Nothing new reaches B's surface.** This feature adds no request, field or grant on the wire.
It makes A use the existing ones more often, and by default inside a tagged workspace. A
modified A could already send all of these. A tag grants nothing on B: every project-scoped
mount, attach and stream stays authorized by B. **What B promises** to a paired computer:
threads and project-scoped panels inside the projects B offers (subfolders and worktrees
included), B's own terminals as a whole (with the grant), and new terminals in an offered project
or, without one, in B's home. It doesn't promise a strict per-project boundary. A's narrower
rules (the exact project for a new thread, the workspace's own shell for ctrl-`) are A's promises
to its own user, enforced on A.

| A asks B to | B's gate (unchanged unless noted) |
|---|---|
| Start a thread | Remote access on, device still paired (`allowed`, checked again before acting); the folder must be inside one of B's projects, worktrees included (`project_folder`), not exactly a listed project; mode and model checked. **Gap (#421):** the project paths are a snapshot taken before an asynchronous lookup, and only pairing and access are checked again before the thread is created (`src/remote/mod.rs:3578`) |
| Open a panel for a project | `DesktopViews`, only for devices stored as computers; the per-connection computer catalog; `offers_desktop` per project; panels with `computers: false` never offered; launchers only with `resolves-in-place`, `terminal:new` always refused; rechecked on every action, input, row and resource |
| Use an existing terminal | `TerminalInput`, only for computers. It covers all of B's terminals, whoever started them and wherever. B checks the view and process attached (`src/remote/terminals.rs:84`), not the workspace A meant |
| Create a terminal | `TerminalCreate`, only with `TerminalInput`, only for computers. A project or thread must be one B sent this connection, and its folder must exist on B (never swapped for home). **With neither, it starts in B's home**, which is intended. 10 a minute, 32 live per device; B's Terminal needs its process capability. **Gap (#421):** membership is checked before the folder lookup, which runs off the main thread, and only pairing and access are checked again before dispatch (`src/remote/mod.rs:2825`) |

- **Both B-side gaps predate this feature (#421).** A project B stops offering during the
  folder lookup can still get a shell or a thread. The fix is small and on B: check that the
  target is still allowed in the same `cx.update` as the create. It blocks stage 1 (new threads)
  and stage 3 (terminals).
- **Confirm-in-pane protects A's user, not B.** It stops A's own agents, a restored layout, or a
  stray keypress from opening shells on B. A malicious A skips it. Against that, B relies on the
  computer pairing, which already allows as much as a shell (threads run as B's user with
  tools). That's the documented trust level, shown in B's pairing warning.
- **Wrong computer: an accepted risk.** The server id is public, random data. It's checked
  against the pairing's key at every Welcome, but a new pairing can take an existing entry's
  place under the same id (`src/computers/model.rs:714`), and authenticating that pairing
  doesn't show it's the computer the tag was made for. **The user chose that tags follow the
  server id (section 11). So a different device the user pairs under the same server id
  inherits the workspace:** its new threads, its panels, and its recorded shell, which ctrl-`
  will attach to. What doesn't carry over is anything already on its way under the old pairing
  (section 5): no held message, upload or approved create goes out on the new link. Getting
  there takes the user's own pairing approval, with its digit comparison, on both sides. Astra
  counts this as its original continuity finding coming back. It's recorded here as a risk the
  user accepted, not as resolved.
- **Wrong project or thread:** A only ever sends B's own ids: the path B listed and the thread
  ids B sent. B resolves them against its own lists, and a thread resolves to its own project on
  B. Malformed or unknown remote ids are refused, never taken as local (`ids::target`). New
  threads wait for an exact project match on the current connection, at every send and replay
  (section 3). ctrl-` reuses only the shell this workspace recorded, and only the host can record
  one (section 4). The layout picks the hand-over's destination itself (section 2).
- **A's side: nothing local goes to B unasked.** The hand-over sends only B's own reference and
  context: no local path or local thread id. It never moves the focus, so typing can't land on B
  unawares. Finder drops onto B's panels aren't sent (built). `@` file mentions and attachments
  by path are refused for B's threads (built). The marks, the disambiguated names and the
  composer's "on Ada's MacBook Pro" show where a message or terminal goes before anything is
  sent.
- **A hostile B** can only name projects. Their names are display text within the client's
  limits. The computer heading, the disambiguator and the path tell them from A's own and from
  another computer's. B can't trigger a hand-over or a local open: the swaps come from A's
  plugins, go only to references B's catalog listed, and are checked against the tag in the
  layout.

## 9. Stages

Each stage lands on `main` once reviewed. All are tested on a pair of instances, as remote panels
were: a headless B (`HAL_REMOTE_TCP`, `HAL_DATA_DIR=/tmp/rw-b`) and a background A
(`HAL_BACKGROUND=1`, `HAL_DATA_DIR=/tmp/rw-a`), paired through Settings with `hal click`/`hal
input`. Screenshots come from those instances.

0. **Separate issues, for gaps that predate this feature:**
   - **#420, A: a new pairing stops in-flight actions** (section 5). It blocks stage 1. Test:
     hold a message, a new thread with an image and an approved create while B is offline, then
     pair B again, with and without forgetting first. Nothing goes out on the new link. Without
     Forget, what was never handed to the link stops with its draft intact, and what was handed
     out is unconfirmed and can't be retried there; Forget drops them, as it already did.
   - **#421, B: recheck the target of `TerminalCreate` and `NewThread` right before acting.**
     It blocks stages 1 and 3.
1. **Tag, label, marks and the draft gate** (`plugins/layouts`, SDK `this_device_mark` and
   `tagged_computer`, A's `sends.rs`). The menu's computer groups and their keys; the qualified
   tag; the forgotten state; the label, tooltip, mark and look-alike disambiguators; the repair
   rule; the mark rule from the explicit tag; `with_computer_entries` keeping local open items;
   the exact, fresh project gate for new-thread sends and uploads.
   - **Unit tests:**
     - menu rows, label fallbacks, and disambiguators, including two computers with the same
       name and the same last four digits;
     - a persistence round-trip: a remote tag with and without `shell`, and an old file;
     - the mark rule in an untagged workspace focused on B, and with no layout snapshot yet;
     - the repair rule;
     - the gate in the session and in `sends.rs`: offline; a replay at Welcome before
       `Projects`; a list without the project, never sent and possibly sent (the same op, then
       unconfirmed); the connection lost after the hand-off; the project removed during an
       upload;
     - a `Projects` update that removes the project between the app thread releasing an image
       and the link sending it: zero `Upload` frames go out. Uploads for existing threads aren't
       affected.
   - **On the pair:**
     - Tag a workspace and check that the first thread lands on B. Check that the picker lists
       B's panels.
     - Stop B: the offline mark shows, panes go grey, and a held draft is sent only after the
       resync.
     - Remove the project on B while A is offline: the draft stops, intact.
     - Restart A in place: the tag is kept.
     - Rename B, then forget it: the tag is marked "forgotten" and routes nowhere.
     - Pair B again, with and without forgetting first, and across a restart: the tag, panes and
       shell record carry over.
     - Pair two computers with the same name.
   - **Screenshots:** the menu, the tab connected, offline and forgotten, and a pane with local
     and B's tabs.
2. **Hand-over and ⌘K** (SDK `hand_over`, `hal.layouts` `hand-over`; Files, Changes, Git
   history, Background, Agents, Tasks; the palette).
   - **Unit tests:** the layout's exact lookup (a panel, a launcher, an open item of the same
     kind that isn't picked, none), the reason the panel shows, and `hand-over`'s checks (an
     untagged workspace, a slot that moved on, the Back history).
   - **On the pair:** open Files by its key in a tagged workspace (it becomes B's, and the focus
     stays where it was); tag a workspace that already shows Changes (it swaps); start A with B
     offline while typing in another pane (the reason shows, and the swap on connect doesn't
     take the focus); check ⌘[ after a swap; check a view B mounts for a phone never hands
     over; check ⌘K's lists and the Files row.
3. **Terminals** (`plugins/terminal`; `hal.layouts` `terminal-created`,
   `toggle-workspace-shell` and the `shell` record; the create pane calling `terminal-created`).
   "New terminal" and ctrl-` as in section 4.
   - **Unit tests:**
     - the record: set only by `terminal-created`, never by `replace-in-pane` or by a plugin's
       or `hal call`'s `terminal-created`; refused for a slot that moved on, another server or
       another project; replaced by a later create; dropped on retagging;
     - `toggle-workspace-shell`'s order, its tag check, two workspaces with the same tag and
       different shells, and a workspace switch before the action arrives;
     - a create in an untagged workspace is still placed, and records nothing;
     - a reply that isn't `terminal:<id>`, or has the id `new`, records nothing.
   - **On the pair:**
     - ctrl-` asks first; confirm, and type with `HAL_TERMINAL_INPUT`.
     - ctrl-` hides, then brings back the same shell, also after restarting A in place.
     - A B-local shell in another folder, opened from the picker in this workspace, is never
       reused by ctrl-`.
     - A shell created in another workspace isn't reused either.
     - Without the grant, the pane shows the message. With B offline, it shows "Waiting for…".

Stage 1 comes first. Stages 2 and 3 touch separate plugins and can run in parallel after it.

## 10. Decided with the user (2026-12-05)

These were the note's open questions. The sections above follow them.

1. **Forgetting the computer** keeps the tag, marked "forgotten". Pairing the same computer
   again (same server id) brings it back (section 5). The tag isn't cleared.
2. **ctrl-` always confirms a new terminal.** Reusing a shell doesn't ask. A new one opens the
   create pane with its confirm, and Tab then Enter confirms, the existing arming check
   (section 4). There's no host "user gesture" flag.
3. **The picker keeps local items** of kinds B also offers (a local terminal, a local repo's
   history), with the local mark. Only A's launchers of those kinds are hidden (section 2). The
   mark says **"this device", never "this Mac"**: the interface never names a Mac, since
   Windows and Linux are coming. That covers the mark's label, its tooltip ("On this device")
   and its glyph (section 6).
4. **⌘K's Files tab** in a remote workspace shows one row, "Open Files on <computer>", which
   opens B's Files panel. Searching B's files from ⌘K would need a new remote request, so it's
   left for its own issue.

## 11. Decided with the user after the review (2026-12-05)

5. **After pairing again, a tag comes back automatically,** as decision 1 reads. There's no
   inactive state and no "Use with <computer>" step. The workspace's panes and shell record
   carry over to the new pairing. **The risk is accepted:** a different device paired under the
   same server id inherits the workspace (section 8). What still doesn't cross pairings is what
   was on its way under the old one: new-thread sends and messages, uploads and create
   approvals stop. Without Forget, the drafts stay intact, and sends already handed to the old
   link become unconfirmed and aren't retried on the new one; an explicit Forget still drops
   that computer's pending sends and drafts (section 5, #420). The rejected option was one
   click per workspace to rebind it after a new pairing, with a pairing generation in the WIT and in
   layouts' saved state.

## 12. Review changes (Astra, `f38225f9`)

- **Must, pairing continuity:** first handled in `f1fa8f7c` with a pairing generation and a
  one-click rebind. The user then chose automatic carry-over (decision 5), so the generation,
  the WIT field, the layouts `pairings` map and the rebind step are gone. Kept: in-flight
  actions from the old pairing don't go out on the new link: they stop with their drafts intact
  when paired again without Forget, and sends handed to the old link stay unconfirmed, never
  retried on the new one (an explicit Forget still drops them).
  That's done in A's host on its existing relink hook, as #420 (sections 5, 8). The inherited
  workspace is stated as an accepted risk.
- **Must, terminal context isn't provenance:** ctrl-` reuses only the shell a confirmed create in
  this workspace recorded, for the tagged project. It never goes by a reference's context or
  `KEPT_CHANNEL`. Other shells are opened explicitly, and the create confirmation stays (section
  4).
- **Must, offline drafts:** a new A-side gate holds new-thread sends and uploads until B is
  connected, synced on this connection, and lists the exact project, with the draft kept intact
  otherwise. B's broader "inside an offered project" rule is explicitly kept, and the race after
  the sync is covered (section 3).
- **Must, the hand-over took the focus:** it goes through a new `hand-over` layout method. That
  method replaces in place without focus or reveal, checks the slot and the tag, drops stale
  results and keeps the old reference out of Back. Launchers match the exact plugin and inner
  reference (section 2).
- **Should, repair and the mark's source:** in a tagged workspace, layout repair leaves an empty
  picker, never a local thread. The own computer comes from the explicit tag
  (`workspace::tagged_computer`), not `Here::project` (sections 2, 6).
- **Should, look-alikes:** action values are full qualified ids. Colliding names get a stable
  disambiguator (the server id's last four hex digits), and colliding project names show the
  path, everywhere the computer is named, accessibility labels included. Local open items keep
  an explicit local origin, and the one Files row stays (sections 1, 6).
- **Should, the trust table:** corrected. A create with no project starts in B's home, B's
  existing terminals are offered whatever created them, and NewThread accepts subfolders and
  worktrees. The table also says what B promises and that a tag grants nothing. The
  TerminalCreate recheck gap predates this feature and is #421, blocking stage 3 (section 8).

**Astra's re-check of `f1fa8f7c`.** Astra found these resolved: the focus-safe hand-over with an
exact launcher, the empty-picker repair, local open items, explicit remote destinations, the one
Files row, and the two gaps tracked separately.

- **Must 1, bind the generation to the credential:** moot. With decision 5 there's no pairing
  generation at all. In-flight actions are stopped by A's host when a pairing completes, in
  memory, on its existing relink hook, so there's nothing to persist or get out of step with the
  credential (section 5). Astra counts decision 5 as its original finding coming back: it's
  recorded as a risk the user accepted (sections 8, 11).
- **Must 2, gate every transport attempt:** the gate now sits in the session as well as in
  `sends.rs`. It covers the first send, the replay at Welcome, the submission after the last
  upload, and the uploads themselves, against the project list of the current connection only.
  A send that may have run keeps its op and becomes unconfirmed (section 3).
- **Must 3, live or inert:** moot, since there's no inert state. What still applies: a missing
  layout snapshot never means local, and marks come from the explicit tag (sections 2, 6).
- **Must 4, provenance of a confirmed create:** the `shell` record is set only by a host-only
  `terminal-created` method, after a conditional replacement (same slot, create reference,
  server and project), never by `replace-in-pane`. The hand-over's destination is derived by the
  layout, not taken from the plugin (sections 2, 4).
- **Must 5, B's NewThread race:** section 3 no longer promises a refusal. The gap is in #421 with
  TerminalCreate's, and #421 blocks stage 1 (sections 3, 8, 9).
- **Should 6, `call-plugin` returns nothing:** `workspace-shell` became the action
  `toggle-workspace-shell [tag]`, which layouts performs after checking the tag. The hand-over's
  reason comes from the panel's own `computer_panels` call (sections 2, 4).
- **Should 7, four hex digits can collide:** the suffix grows until the labels are unique, and a
  test pairs two same-name computers whose ids end alike (sections 1, 9).

**Astra's check of `1372ef4f`.** It found M4, M5, S6 and S7 resolved, and most of M2.

- **Must, M2, draft uploads on the link thread:** a draft's upload carries its expected project
  into the link closure as local metadata. The session checks it against the current
  connection's list when each `Upload` is admitted to the link, so a `Projects` update between
  the app thread's release and the link admits no bytes. Frames already admitted to the sealed
  outbox, behind the write window, aren't recalled (section 3). Uploads for existing threads
  aren't changed (section 3, with a test in stage 1).
- **Should, untagged creates:** `terminal-created` places the terminal under today's slot and
  create-id checks in every workspace. The tag checks apply only to recording the shell, which
  also requires the reply to parse as `terminal:<id>` with a non-empty id other than `new`
  (section 4).
- **Should, which workspace ctrl-` acts on:** `toggle-workspace-shell [slot, tag]` acts on the
  workspace whose tree holds the slot the key went to, not the one in front. Every focus, hide
  and placement stays in that workspace (section 4).
