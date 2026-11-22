# Planned

How this file works is described in `AGENTS.md`. Finished items are removed from here and
logged in `docs/history/`.

New work goes in the task tracker (`.tasks/`, see AGENTS.md "Plans"). Everything that was
here moved there on 2026-11-21. This file only keeps the item below, started before the move;
it goes once that lands.

## In progress

### Threads API for plugins (orchestrator groundwork)
Owner: thread "Threads API build plan", worktree `.claude/worktrees/threads-api`, branch
`threads-api` (from `tasks`). The first three items of the Ideas entry "Orchestrator plugin":
- **A gate on driving threads.** Any plugin can send messages, answer permission prompts and
  switch to full access, and a trusted project's plugins are code from that repo. A
  `threads` capability for `send`, `queue-message`, `start-thread`, `answer-permission`,
  `answer-question` and `set-mode`, with the same approval card and grants as `process`.
- **Thread options and lineage.** `start-thread` with model, mode, effort, title, extra
  instructions and permission rules (a worker that can't push or merge), and a parent or
  owner on the thread, so the sidebar nests workers under the orchestrator rather than
  listing each worktree as a project (`ensure_project` matches exact paths today).
- **Events.** A thread needs input (permission prompt, question), its status changed, and
  items added. Today only turn started/finished, so a plugin polls `threads()`.
