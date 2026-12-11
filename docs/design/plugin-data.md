# Plugin data on threads and projects (draft, 2026-12-10)

Status: **paused** (2026-12-10). Nothing is built. A design challenge found that none of its
first three migrations fits it as written (see "Review outcome" at the end), and that most of
the WIT churn has cheaper fixes: comment-only WIT edits no longer restart the app, the WIT stays
add-only, and Claude moves into its provider plugin (#646). Revisit a minimal, threads-only
version when a plugin truly needs it. The audit behind it is [wit-audit.md](wit-audit.md).

## The problem

A plugin that needs one more fact per thread or per project has no place to keep it. Examples:
the Claude account a thread runs on, where the user stopped reading, a linked issue, a label.
Today each such fact becomes a field on the host's `Thread`, a pair of WIT functions, a field on
`thread-info` and often a field in `remote-proto`. Each one changes the contract, rebuilds the
host and restarts the app. A third-party plugin cannot do it at all.

Plugin `kv` keyed by thread id almost works, but:

- a fork doesn't get the value;
- deleting the thread leaves the value behind;
- phones and paired computers never see it;
- the agent's launch never sees it (Claude's account sets `CLAUDE_CONFIG_DIR`);
- other plugins can't read it or hear that it changed.

## Who uses it, and how

Plugin authors, built-in and third-party.

1. The Claude plugin's model menu puts a thread on the "Work" account. The plugin calls
   `set-thread-data(thread, "account", "\"work\"")`.
2. The host saves the value with the thread. The composer reads
   `thread-data(thread, "hal.claude", "account")` to show the account, and draws again when the
   value changes.
3. The next launch of that thread's agent gets the value. The host's Claude launcher reads it
   and sets `CLAUDE_CONFIG_DIR`. A provider plugin finds it in its start request.
4. The user forks the thread. The fork has the same account.
5. A phone or a paired computer shows the thread with its account and can change it.
6. The user deletes the thread. Its data goes with it.

None of these steps adds a WIT function, a `Thread` field or a remote-protocol field.

## The contract (one change, made once)

```wit
/// The value plugin `plugin` keeps on thread `thread` under `key`, as JSON. Works for a
/// paired computer's threads (`remote:<server>:<id>`) as last heard.
thread-data: func(thread: string, plugin: string, key: string) -> option<string>;
/// Keep `value` (JSON) on `thread` under `key`, as yours; none removes it.
set-thread-data: func(thread: string, key: string, value: option<string>) -> result<_, string>;
/// The same for a project, by its folder (or qualified id).
project-data: func(project: string, plugin: string, key: string) -> option<string>;
set-project-data: func(project: string, key: string, value: option<string>) -> result<_, string>;
```

Plus one field on the `interest` record, `data: list<string>` (`"<plugin>/<key>"` entries), so
that a view draws again only when a value it reads changes. That is the same scheme as
`channels`.

## Rules

- **Writes go to your own namespace.** The host sets the plugin id, as for `publish`. This
  stops plugins from overwriting each other by accident. It is not a security check: anyone can
  read anything, and a plugin that needs another plugin's value changed calls that plugin
  (`call-plugin`).
- **Values are JSON**, at most 64 KiB each and 256 KiB per thread or project across all plugins,
  like channels. Keys follow the channel key rules.
- **Saved with the thread**, in the thread's saved metadata (a new map that older builds ignore).
  Project data goes where project settings are saved.
- **Lifecycle:** a fork copies the data. A handover to another provider, a move to another
  folder and archiving keep it. Deleting the thread removes it. A removed plugin's data stays
  until the thread goes, so installing the plugin again gets it back.
- **Launch:** `StartRequest` gets `data: { "<plugin>": { "<key>": <value> } }`. It is JSON, so
  the WIT doesn't change. The host's Claude launcher reads `hal.claude` / `account`.
- **Remote:** the thread record in `remote-proto` gets one `data` map, once. Phones and paired
  computers read it with the same `thread-data` call. `set-thread-data` on a remote thread goes
  to its computer, as other remote thread actions do.
- **Workers can't call it**, as for `publish`.

## What moves first (to prove it)

| Today | After |
|---|---|
| `Thread.account`, `set-account`, `thread-account`, `set-model-and-account`, `account-ref` fields, `remote-proto` `account` | The Claude plugin keeps `account` as thread data. The composer calls `set-model` and `call-plugin hal.claude set-account`. |
| `mark-read`, `thread-info.unread-from`, the `thread-read` event | The conversation plugin keeps `read` as thread data. Notifications reads it. |
| `set-project-icon` | The sidebar keeps `icon` as project data (if the host doesn't need the icon elsewhere). |

Net change: about 4 functions and 1 interest field added, about 5 functions, 1 record and 4
record fields removed, and less code in `src/thread.rs` and `remote-proto`.

## Thread organisation moves too

Ordering, pins and the project order are the sidebar's data, not the engine's. With project
data, the sidebar plugin keeps them, and these host functions go: `move-thread`, `pin-thread`,
`unpin-thread`, `move-project`, `remote-pinned` and `set-project-icon` (and the `pinned` list
on `project` and `projectless-group`). Phones and paired computers get them through the
remote `data` map, as with thread data.

## What stays in the host

Thread status (`thread-activity`), the outbox (`outgoing-unconfirmed`), projectless chats,
items and sessions: the host runs these, so they belong to it. `thread-env` stays too. The host
starts every agent process, so env is a process primitive. It could move to thread data later
if a provider plugin ever starts its own processes.

## Why the thread engine stays in the host

Moving all of threads into a plugin was considered and rejected for now:

- **Size.** The engine is about 22,000 lines (`thread.rs`, `app_state.rs`, `store`, `agent`,
  `claude`), and most of the 52,000 lines in `remote` and `computers` are built on it.
- **Performance.** Transcripts are large and tokens stream fast. Plugin-to-plugin calls pass
  strings, so every item read by the conversation view would be JSON-encoded and decoded on the
  main thread, inside an 8 ms frame.
- **Failure.** A trap or reload of a threads plugin would stop every conversation at once.
  Restart-in-place handover depends on host state.
- **The contract only moves.** A threads plugin needs a JSON contract with the conversation,
  composer, sidebar and remote plugins, which the compiler no longer checks.
- **Earlier decision.** `docs/design/agent-providers.md` kept the thread engine in the host and
  moved providers out. It also set the rule that the contract only grows by adding things (no
  new record fields or variant cases). Several commits last week broke that rule.

Instead, in order: (1) this design; (2) thread organisation as project data (above); (3) Claude
as a provider plugin; (4) enforce the add-only rule, with shapes that grow often (thread status)
as JSON like agent events; (5) measure the WIT churn again and extract the next part only if
thread functions still change every week.

## Not in this design

- Moving Claude into a provider plugin (audit pattern 2): a separate issue.
- Moving usage and pricing into the usage plugin (pattern 3).
- Importers on channels (pattern 4).
- Not restarting for comment-only WIT edits (pattern 6).
- `remote-accounts`: the composer needs a paired computer's account list, not one thread's
  value. A general fix is to read a paired computer's channel. That is a separate decision.

## Open questions

1. `agent-providers.md` already says the contract may only grow by adding things, no new
   record fields or variant cases. Does a new record field really stop plugins built against
   the old WIT from loading, and does a new function not? The add-only rule depends on it.
2. Should a fork copy every plugin's data, or should each plugin say whether its key is copied?
   The draft copies everything. That is simpler, and so far every case wants it.
3. Does the read cursor need to reach phones? It does today (`unread-from`), and with thread
   data it would too, through the `data` map.
4. Size limits: are 64 KiB per value and 256 KiB per thread right?

## Decided

- **Values stay JSON** (2026-12-10). The values are small and change rarely, and JSON keeps the
  design simple and the values readable when debugging. A binary format (CBOR, or a typed WIT
  property bag) is for hot paths only. Measure `agent-emit` during fast streaming before
  changing anything there.

## Review outcome (2026-12-10)

A design challenge (Gemini, checked against the code) found, and the code confirmed:

- **Adding `data` to the `interest` record breaks plugins built against older WIT.** Records
  are matched by structure (`loads_a_plugin_built_against_an_older_wit`, `src/plugins/runtime.rs`).
  A new subscribe function would be needed instead.
- **The Claude account is an action, not stored data.** `Thread::set_account` stops the
  session, copies its file to the other config folder and writes a divider; phones and remote
  drafts set it through `remote-proto`. #646 handles it instead.
- **The read cursor doesn't fit.** A fork resets it (`src/app_state.rs`), forking at an item
  would hide new items below a copied cursor, and neither notifications nor phones read
  `unread-from`.
- **Sidebar order and pins don't fit project data.** Project order is app-wide, projectless
  chats have no folder, and remote pins are local to each client.
- **Performance:** project settings are written synchronously on the main thread, a
  `"<plugin>/<key>"` interest has no thread dimension, and 256 KiB per thread in every remote
  thread summary would be resent on every change.

If this comes back: threads only; a fork policy per key; writes queued as effects and saved off
the main thread; small limits (a few KiB per value); no automatic remote sync; a new subscribe
function rather than a changed record.
