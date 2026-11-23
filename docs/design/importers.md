# Importing conversations

Conversations started elsewhere (Claude Code in a terminal, Claude Desktop's Code tab, T3 Code)
come in as threads that carry on where they left off. You import on demand, from ⌘K →
*Import conversations…* or `hal call hal.import …`. Nothing is imported or synced in the
background.

## Decisions (2026-11-23)

- **Importers are plugins.** A plugin declares the `importer` capability. That needs no
  approval: reading another app's files takes "read-files", and running a tool takes "process",
  and both of those do. The host drives it through `call`, as it drives agent providers:
  `import.list` (answered with `import-offer`) and `import.load [id]` (answered with
  `import-deliver`). Both return at once and report back later, so an importer can read a big
  file over several timer ticks, or wait for `sqlite3`.
- **Sources and providers are separate.** An importer knows an *app's* store. The conversation
  it delivers names the *agent session* to carry on: Claude Code's (a session id and the config
  folder its transcript is in), or a provider plugin's (`provider` + `session`). It can also
  name no session at all: the transcript is then all there is, and the thread's first message
  starts a fresh session. Supporting a new app means writing a new importer. A new agent needs
  nothing here: its provider resumes the session id.
- **Transcripts are provider-neutral items** (`import::Item`: user, assistant, thinking, tool
  with output and subagent steps, notice, turn end). They're JSON on the wire, so new kinds
  can be added without breaking plugins. The host skips kinds it doesn't know.
- **The first message forks the session** (`--fork-session`). The other app's transcript is
  never written to, and it can go on using it. The app's own config folder can hold another
  app's sessions too (T3's "ClaudeHub" provider runs in `~/.claude-hub`), so resuming in place
  would have had two apps appending to one file.
- **An offer is listed once.** An offer whose session a thread already has is left out: the
  app's own sessions, and a fork made from an import. An offer that was imported shows its
  thread, and ↵ opens it.
- **Only requested offers become threads.** `import-deliver` is refused unless the host asked
  for that offer (`import-conversation`, which needs "threads"), so an importer can't create
  threads by itself. Session ids must look like ids, because they become file names.
- **One plugin covers Claude Code, Claude Desktop and T3 Code (`hal.import`).** All three
  write Claude Code sessions: Desktop's Code tab keeps one in `~/.claude`, and so does T3
  (each of its Claude providers runs in its own config folder). So one reader serves all
  three. Each session is labeled with the app that wrote it, from the transcript's
  `entrypoint`. Desktop's own session files (`claude-code-sessions/…/local_*.json`) and T3's
  database add titles, model and effort, and the project a worktree belonged to. T3's own
  "import:" threads (sessions it imported) keep the original app's label.
- **A listing reads only the start and end of each transcript** (64 KB each, through
  `read-file-range`), 24 files per tick, newest first. Importing reads the whole file in 4 MB
  chunks. A 39 MB transcript imports in about a second.
- **The plugin follows the transcript's own chain** (`parentUuid`, and `logicalParentUuid`
  across a compaction) back from the last record. Branches left by a rewind or an edit are
  dropped. Blocks of the same API message and the results of parallel tool calls sit beside
  that chain, and are put back in.

## Not done yet

- Claude Desktop's *chat* conversations (claude.ai) aren't on disk. They'd come from the data
  export ZIP, as transcripts without a session.
- Codex sessions (`~/.codex/sessions/…/rollout-*.jsonl`) need an importer that names
  `hal.codex` as the provider. T3 threads run on Codex or other agents would need the same.
- Subagent transcripts (`<session>/subagents/*.jsonl`) aren't nested under their Agent tool
  call yet. The call shows its prompt and its result.
- Images in messages come in as `[image]`.
