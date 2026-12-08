# Agents on remote threads (#330)

Agents on this Mac can drive threads on a paired computer through `hal thread …`, as they drive
local ones, and a remote thread can reply to the local thread that wrote to it. So a
coordinator here can start workers on a server and get their reports back.

Status: revised after the first design challenge (thread "Design challenge: agents on remote
threads", 2026-12-07), for a second look before building.

## Decisions (with the user, 2026-12-07)

- **Full access.** Agents get every `hal thread` command on a paired computer's threads.
- **Forward the command, don't map it.** This Mac sends the `hal` command itself over the
  link; the other computer runs its own `hal` and sends the text output back. The request is
  generic (`Hal { args, from }`) and accepts only `thread` for now. Other command groups are
  added later, one at a time, each with the user's OK. Chosen over mapping each command onto
  the existing requests, which the first challenge showed needs its own fix for nearly every
  command (wait, show, new, background, attribution) and more code for each command added.
- **Replies go back over the same link.** The connection stays one way (this Mac is the
  client). The other computer addresses only local threads that wrote to it.
- **This Mac accepts a reply for local thread X from computer Y only if X wrote to Y**,
  remembered across restarts.

## Shape

### The request

`Request::Hal { args: Vec<String>, from: Option<FromThread>, op: String }`, answered with
`Response::HalOutput { ok: bool, output: String }`. `FromThread { id, title, background }`
is the local thread running `hal`. Granted only to a computer connection with a new
`Feature::HalCommands`; an older server doesn't grant it, and `hal` on this Mac says the other
computer needs updating.

The server runs it through the same dispatcher as its own socket (`plugins/cli.rs`, the
`thread` arm into `cli_thread::run`), refusing anything whose first arg isn't `thread`. The
caller is a **remote caller** rather than a local thread id:

- **Its address** on the server is `reply:<device>:<thread id>` (`device`: the paired
  device's id, 32 hex digits; the thread's full UUID). `reply:` is distinct from the client's
  `remote:<16-hex server>:<id>`, so neither parser takes the other's ids.
- **Attribution:** `caller_sender` gives `Sender::Thread { id: "reply:<device>:<id>", title:
  "<title> on <device name>" }`. No new `Sender` variant (an older build reading one fails to
  load the transcript). `Sender::Thread` isn't the user: it doesn't promote a background
  thread, isn't trusted for bare slash commands, and the agent reads the header it reads for
  any thread's message.
- **`new`:** `reports_to` is the reply address, so the worker note says `hal thread send
  reply:<device>:<id>` and the worker's reports come back. No sidebar `parent` (it isn't a
  thread there). `background` comes from `--background` or `from.background`, as a local
  background caller passes it down. The caller's deny/ask rules don't travel.
- **Everything else** (`wait`'s completion check, `show`'s formatting, `--queue`, prompts)
  is the server's own code, unchanged.

### On this Mac

- `hal thread` finds the target computer from a `remote:<server>:…` thread id or `--cwd`, or
  from a new `--on <computer>` (a computer's name or server id, for `list` and anything else
  without an id). All must agree. It strips the `remote:<server>:` prefixes and sends
  `Request::Hal` with the calling thread as `from`.
- **Ids in the output** come back as the other computer's own. The client turns each thread
  id the mirror knows for that server (full UUIDs, and the short ids `list` prints) into
  `remote:<server>:<id>`, so the agent can paste them back. *(Open: or the server qualifies
  them itself when the command came over the link.)*
- **Long commands** (`wait`, `send --wait`, `new --wait`) are a request with no timeout. A
  disconnect before the answer is an unknown outcome: `hal` says so and doesn't resend.
- **Offline:** fails at once ("Ada's MacBook Pro isn't connected"). Nothing is held.
- Through the existing `Session::request` and the oneshot pattern `actions::ask` uses
  (`src/computers/actions.rs`); `cli_thread::run` already has an `AsyncApp`.

### Replies (the other direction)

- On the server, `hal thread send reply:<device>:<id> [--queue] <text>` (by a worker, or an
  agent answering a message) finds that device's live computer connection and sends it
  `Event::ThreadMessage { op, thread, text, queue, from: FromThread }`. Not connected: it
  fails ("Ada's MacBook Pro isn't connected"), and the worker's report stays in its own
  transcript, where the coordinator finds it with `show`/`wait` after reconnecting. `--wait`
  isn't offered this way.
- On this Mac, the client checks the allowance, then delivers it as the local `send` does
  (history load, pending prompt, queue) with `Sender::Thread { id: "remote:<server>:<id>",
  title: "<title> on <server name>" }`, which the local agent answers through the forward
  path. It answers `Request::ThreadMessageResult { op, error }`, and the server's `hal` prints
  that. A disconnect before the result is an unknown outcome: not resent.
- **The allowance:** when a forwarded command from local thread X goes out to server Y, Y's id
  is added to X's metadata (`reply_from: [server]`, in `threads.metadata`), before any reply
  can arrive. It's added when the request is sent, not when answered: once sent, Y knows X's
  address. Never removed by a later failure. Survives restarts; goes when X is deleted.

### Not changed

Pairing, the encrypted channel, authentication. The server learns a local thread's address
only from that thread's own forwarded commands.

## Settled in round 2 (these override the sections above)

- **Ids: the server qualifies them, the client doesn't rewrite.** When a command came over the
  link, the server prints its own thread ids as `remote:<its server id>:<full id>` wherever
  the command generates them: headers, `list` columns, errors, suggested commands. Message
  bodies, titles and reply addresses stay literal. On input, the client unwraps the
  `remote:<server>:` prefix only from parsed target operands (the thread id, `--cwd`,
  `--parent`, a move destination), never from message text or anything after `--`. The
  mirror isn't used for this: a new worker or an archived thread may not be in it.
- **Working directory:** `new` on another computer requires an explicit absolute `--cwd`
  there. The request carries it as the dispatcher's cwd, and relative file operands
  (`--instructions-file`, move destinations) resolve against it. Without `--cwd`, commands
  that need one fail; the local process's cwd is never sent.
- **The allowance is granted when the request is admitted to the transport** (the session has
  taken it to send), ordered before any inbound reply is handled, and persisted in X's
  metadata. A request refused before sending grants nothing. **A fork clears `reply_from`**
  along with `reports_to`.
- **Remote caller vs local thread:** only a local caller takes part in the "that's this
  thread" check, the default parent, rule inheritance and placing a tab near it. A remote
  caller gives attribution and `reports_to` only. An explicit server-local `--parent` keeps
  its model, rules and background. `--focus`, `--workspace` and `--pane` act on the server's
  window; on a headless server they're refused before a worker is created.
- **Waits:** the server runs with a plain `Progress` (no waiting ids relayed). `wait`'s 600 s
  default and `--timeout 0` stay. A wait ends when its connection closes (the worker isn't
  interrupted). Long waits are capped below the server's 16 outstanding requests per
  connection, so they can't block an interrupt or a `ThreadMessageResult`.
- **Offline reports:** the worker note says that when a report to the coordinator fails or
  its outcome is unknown, the worker puts the full report in its final reply, which `wait`
  and `show` return after reconnecting.
- **No `op` on `Request::Hal`:** answers are matched by request id, and it's never retried.
  The reverse `ThreadMessage`/`ThreadMessageResult` keeps its op.

## Discovering what the other computer offers (with the user, 2026-12-07)

To start a worker there, an agent needs that computer's models, accounts and project folders.
The server also accepts, besides `thread`:

- **`models`:** its providers, models, effort levels and Claude accounts (with the models each
  account offers). `hal models --on <computer>`; `new --model … --account …` are checked
  there.
- **`project` with no arguments:** its projects (name, folder, thread count), for `new`'s
  absolute `--cwd`. `project add` and `project remove` stay refused.

Without `--model`, a remote worker gets the other computer's default for new threads, not the
coordinator's model (which that computer may not have).

## `--on` takes ids only (with the user, 2026-12-07)

- `--on <computer>` takes a paired computer's 16-hex id or a unique prefix of 4+ characters
  (as thread ids do), never its name, so nothing an agent saves breaks on a rename. Too short,
  ambiguous or unknown prefixes are refused, pointing to `hal computers` for the ids.
  `remote:<server>:<id>` qualified ids stay full.

## Rules and nesting travel (with the user, 2026-12-08)

- A worker started from another computer inherits the calling thread's deny and ask rules, as
  a local worker does (overrides "The caller's deny/ask rules don't travel" above). They ride
  in `FromThread` (`deny`, `ask`, left out when empty); allow rules don't travel.
- Such a worker nests under its coordinator on the coordinator's computer (#541):
  `ThreadSummary.reports_to` carries its reply address, and the client makes a local thread
  whose reply address it is the remote thread's parent there.

## Size

About 500–800 lines: the request and event in `crates/remote-proto` (with fixtures), the
remote caller in `cli_thread.rs` and `cli.rs`, the server's handling and reply routing in
`src/remote/`, the client side in `src/computers/` and `cli_thread.rs`, the allowance, tests.
One stage: attribution and replies ship with the forwarding, since agent sends without them
would read as the user.

## For the challenger (round 2)

- Does the remote caller hold up in `cli_thread::run`: every place that uses `caller` as a
  local thread id (`find(caller)`, "that's this thread" checks, `--parent` defaults, rules
  inheritance)?
- Ids in the output: client-side rewrite from the mirror, or server-side qualification?
- Anything in the server's `hal thread` that misbehaves when run for a remote caller
  (`--focus`, `--workspace`, `--pane`, `progress` rows, `wait`'s timeout)?
- Is granting the allowance at send time right, given a reply can arrive before the answer?
