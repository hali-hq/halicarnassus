# WIT audit (2026-12-10)

What `plugins/sdk/wit/halicarnassus.wit` holds, what changed in it, and what could leave it.
Data: the file at `ff8c49446`, `git log` on the file, and a search for each function's callers
in `plugins/*/src` (`plugins/sdk/src/bindings.rs` left out).

## Summary

- The contract is 5,028 lines: 336 host functions, 9 plugin exports and 168 types. It is about
  20 days old (its oldest function dates from 2026-11-21), so every function in it is recent.
- In the 7 days to 2026-12-10, 30 commits changed it and 23 functions were added.
- Every function has at least one caller. Nothing is dead.
- Most of the contract is what AGENTS.md says belongs there: platform primitives, the UI toolkit,
  the host's own threads and cross-plugin plumbing (307 of 336).
- 29 functions keep a feature's data or rules in the host: Claude accounts and settings, the read
  cursor, token usage and pricing, importers and the mini-agent's model. These could be plugin
  data or plugin-to-plugin calls instead.
- **Main finding: the contract is not missing primitives.** It changes because a feature that
  needs one more fact about a thread or a project has nowhere to keep it outside the host. The
  fact becomes a `Thread` field, a WIT function and often a remote-protocol field.
  [plugin-data.md](plugin-data.md) designs that missing place.

## Categories

| Category | Functions | Added in the last 7 days |
|---|---|---|
| A. Platform and OS primitives (processes, files, web, HTTP, workers, windows, updates, capabilities, logs) | 115 | 2 (`host-os`, `window-fullscreen`) |
| B. UI toolkit (inputs, focus, scrolling, drag, vector scenes, the file view, keys, theme) | 73 | 4 |
| C. Threads, projects and sessions (the host's own model) | 94 | 11 |
| D. Cross-plugin plumbing (channels, `call-plugin`, extensions, catalog, interests) | 25 | 1 |
| E. Feature data kept in the host | 29 | 5 |

## The 30 commits of the last 7 days

| Kind | Commits | What they added |
|---|---|---|
| Feature data the host owns | 13 | Claude accounts (5 commits), the read cursor (2), thread status (2), thread env, projectless chats, `outgoing-unconfirmed`, computer initials |
| UI toolkit and data access | 8 | `set-list-marks`, `scroll-child-to-bottom`, `hint-keys-for`, `resolves-in-place`, `thread-items-tail`, `thread-items-of` |
| Platform | 2 | `window-fullscreen`, `host-os` |
| Comments or removals only | 7 | No API change, but the app still rebuilds and restarts |

With plugin data on threads (the design), the 5 account commits and the 2 read-cursor commits
would not have changed the WIT. Thread status, projectless chats and the outbox are the host's
own model and would still change it.

## Patterns

1. **No place for plugin data on a thread or project.** A plugin can keep `kv` keyed by thread
   id. But that data isn't copied to forks, isn't deleted with the thread, doesn't reach phones
   or paired computers and isn't given to the agent at launch. So features go into the host.
   Claude accounts is the clearest case: a `Thread.account` field, 6 WIT functions, an
   `account-ref` record, fields on `thread-info` and `thread-summary`, and `account` in
   `remote-proto`.
2. **Claude is only partly a plugin.** New Claude sessions already run through the `hal.claude`
   provider plugin, but accounts, config-folder session copying, the legacy session kept for
   restarts and Claude's settings are still in the host (`src/claude`, `Thread`). So its
   settings and accounts are host functions (#646):
   `claude-config`, `legacy-claude-settings`, `prompt-cache-1h`, `set-prompt-cache-1h`,
   `set-claude-enabled`, `cli-version` and the account functions. Moving Claude into a provider
   plugin would remove them, but it is a large change.
3. **Usage and pricing live in the host** (6 functions: `token-usage`, `token-usage-revision`,
   `thread-turns`, `pricing-revision`, `thread-model-prices`, `usage-overview`). AGENTS.md
   names usage as a plugin domain. The host could keep only the per-item metadata and let the
   usage plugin aggregate it and price it.
4. **Importers use typed host functions** (5) for what channels and `call-plugin` already do:
   offers on a channel, delivery by a call.
5. **Records grow fields.** `thread-info`, `thread-summary` and `thread-state` gained fields
   in 6 of the 30 commits. A new function leaves old plugins alone. A new record field may stop
   plugins built against the old WIT from loading: to be checked (see open questions in the
   design).
6. **Comment-only edits restart the app.** `plugins/sdk/wit` is a host path in
   `src/instance.rs`, so a doc fix in the WIT rebuilds and restarts the app.

## Every function by category

### A. Platform and OS primitives (115)

- *Processes*: `log`
- *Reading app state (always current)*: `now`, `utc-offset`
- *Acting on threads (applied right after your call returns)*: `pick-files`, `pick-folder`
- *UI*: `copy-to-clipboard`, `copy-image-to-clipboard`, `open-url`, `set-timer`
- *Notifications*: `notify`, `withdraw-notification`, `notifications`, `dismiss-notification`, `activate-notification`
- *Keybindings*: `reload-plugin`, `set-plugin-enabled`, `recheck-requirements`, `plugin-sources`, `set-plugin-live-reload`, `customize-plugin`, `create-plugin`, `merge-plugin-update`, `reset-plugin`, `toolchain`, `install-toolchain`, `remove-toolchain`
- *Storage (per plugin, persisted)*: `kv-get`, `kv-set`, `kv-commit`, `kv-commit-result`
- *Session state (per plugin, in memory)*: `state-get`, `state-set`, `state-keys`
- *Capabilities*: `capability`, `set-capability`, `permissions`, `project-trusts`, `set-project-trust`, `refuse-hal-input`
- *Processes (needs the "process" capability)*: `process-spawn`, `processes`, `process`, `process-pid`, `process-read`, `process-write`, `process-close-stdin`, `process-resize`, `process-kill`, `process-forget`
- *Workers*: `worker-post`, `worker-stop`, `worker-emit`
- *Importing conversations*: `home-dir`, `host-os`, `window-fullscreen`, `read-file-range`
- *Resource usage (a task manager)*: `resource-usage`, `end-process`
- *Reading files (needs the "read-files" capability)*: `read-folder`, `file-open`, `file`, `file-lines`, `file-close`
- *Small files: reading needs "read-files", writing "write-files"*: `read-file`, `watch`, `write-file`, `copy-file`, `remove-file`, `screenshot`
- *Web pages (needs "web")*: `webview-open`, `webview-show`, `webview-navigate`, `webview-back`, `webview-forward`, `webview-reload`, `webview-stop`, `webview-state`, `webview-focus`, `webview-set-zoom`, `webview-find`, `webview-close`, `webview-dialog`, `webview-answer-dialog`, `webview-downloads`, `webview-download-cancel`, `webview-download-reveal`, `webview-download-forget`
- *HTTP to local servers (needs "local-network")*: `http-request`, `http-state`, `http-read`, `http-cancel`, `http-forget`, `log-lines`, `log-to-disk`, `log-file`, `set-log-to-disk`
- *The menu bar*: `set-menus`
- *About the app*: `app-info`, `app-name`, `app-icon`, `set-app-icon`, `data-folders`, `set-data-folder`, `request-profile-reset`
- *Updates*: `update-status`, `check-for-updates`, `install-update`, `set-update-channel`, `update-install-mode`, `set-update-install-mode`
- *Remote access (the mobile apps)*: `remote-status`, `remote`, `remote-access`
- *Computers this one is a client of (Settings → Remote)*: `remote-computers`, `remote-computers-act`

### B. UI toolkit (73)

- *UI*: `focus-input`, `set-input-text`, `replace-input-range`, `set-input-spans`, `set-input-chips`, `request-render`, `set-vector-scene`, `clear-vector-scene`, `vector-zoom`, `measure-text`, `rasterize-vector-scene`, `open-modal`, `open-fullscreen`, `open-blocking`, `close-modal`, `set-modifier-hint`, `watch-modifiers`, `held-modifiers`
- *Notifications*: `set-toast-panel`
- *What's shown*: `open`, `open-choosing`, `open-in-tab`, `open-navigate`, `close`, `views`, `phone-views`, `focused-view`, `set-offscreen`, `offscreen`, `set-workspace-context`, `current-workspace`, `click-modifiers`, `user-input-age`, `focus-view`, `focus-view-itself`, `set-view-keys`, `list-drops`, `watch-drags`, `current-drag`, `watch-reference-drops`, `hovered-reference`, `drag-cards`, `glide-nodes`, `divider-clicks`, `sliders`
- *Layout & plugins*: `current-layout`, `set-layout`
- *Keybindings*: `keybindings`, `set-keybinding`, `keys-for`, `hint-keys-for`, `capture-keys`
- *Theme*: `set-theme`
- *Reading files (needs the "read-files" capability)*: `file-view-scroll`, `file-view-state`, `file-view-keys`, `file-find`, `file-view-language`, `set-file-view-language`, `set-file-view-wrap`, `languages`, `file-find-state`, `file-find-next`, `scroll-to-child`, `scroll-child-to-bottom`, `scroll-to-node`, `set-list-marks`, `backdrop-blur`, `set-blur`, `set-motion`, `set-fonts`, `set-text-size`
- *Web pages (needs "web")*: `select-input`

### C. Threads, projects and sessions (the host's own model) (94)

- *Reading app state (always current)*: `projects`, `projectless`, `threads`, `active-thread`, `thread`, `thread-location`, `thread-tasks`, `thread-activity`, `task-report`, `thread-items`, `thread-item`, `thread-item-count`, `thread-items-of`, `thread-items-tail`, `item-sender`, `item-meta`, `item-time`, `models`, `providers`, `first-run`, `thread-provider`, `skills`, `thread-commands`, `search-files`
- *Acting on threads (applied right after your call returns)*: `select-thread`, `new-thread`, `new-pane-thread`, `new-projectless-thread`, `delete-thread`, `archive-thread`, `unarchive-thread`, `archived-threads`, `move-project`, `remove-project`, `add-project`, `move-thread`, `pin-thread`, `unpin-thread`, `move-thread-to-folder`, `open-folder`, `new-worktree-thread`, `move-to-new-worktree`, `send`, `send-with`, `queue-message`, `unqueue-message`, `send-queued`, `outgoing-sender`, `outgoing-unconfirmed`, `fork-thread`, `item-forkable`, `fork-thread-at`, `interrupt`, `stop-task`, `set-model`, `set-effort`, `set-thread-env`, `thread-env`, `rename-thread`, `set-thread-background`, `set-mode`, `answer-permission`, `answer-question`, `toggle-expanded`, `import-attachment`, `import-attachments`, `import-attachments-for`
- *Settings*: `idle-session-minutes`, `set-idle-session-minutes`, `get-auto-archive`, `set-auto-archive`, `new-thread-defaults`, `set-new-thread-defaults`, `get-project-settings`, `all-project-settings`, `set-project-settings`
- *Agent providers (needs the "agent-provider" capability)*: `agent-provide`, `agent-emit`
- *Starting work (needs "threads")*: `start-thread`, `start-thread-with`, `start-projectless-thread`
- *Threads on other computers (remote threads)*: `remote-servers`, `remote-threads`, `remote-thread-info`, `thread-presence`, `thread-support`, `remote-transcript`, `load-earlier`
- *Acting on remote threads*: `remote-sends`, `remote-send-act`, `remote-draft`, `remote-models`, `remote-item-detail`, `remote-pinned`

### D. Cross-plugin plumbing (25)

- *UI*: `set-mentionables`, `mentionables`, `extend`, `extensions`, `computer-panels`, `computer-entries`, `computer-titles`, `publish`, `published`, `mention-context`
- *What's shown*: `scope-commands`, `set-command-state`, `scoped-commands`, `publish-catalog`, `catalog`, `visit`, `recent`
- *Layout & plugins*: `surfaces`, `settings-sections`
- *Keybindings*: `commands`, `run-command`, `call-plugin`, `plugins`
- *Interests: what you care about*: `subscribe`, `subscribe-view`

### E. Feature data kept in the host (29)

| Function | Callers | Added | Could become |
|---|---|---|---|
| `thread-finished-unseen` | conversation, mini-agent | 2026-11-24 | conversation plugin, with the read cursor |
| `mark-read` | conversation, notifications | 2026-12-08 | conversation plugin: thread data `read` |
| `token-usage` | usage | 2026-11-24 | usage plugin (host keeps item metadata) |
| `token-usage-revision` | usage | 2026-11-24 | usage plugin |
| `thread-turns` | notifications, usage | 2026-11-26 | usage plugin |
| `pricing-revision` | usage | 2026-11-27 | usage plugin |
| `thread-model-prices` | usage | 2026-11-27 | usage plugin |
| `usage-overview` | usage | 2026-11-27 | usage plugin |
| `provider-fast-model` | local | 2026-11-26 | provider catalog field (JSON, `agent-provide`) |
| `set-claude-enabled` | SDK only | 2026-11-25 | generic provider enable (same) |
| `cli-version` | SDK only | 2026-11-21 | Claude provider (same) |
| `slash-commands` | SDK only | 2026-11-21 | `thread-commands` covers it (only the SDK calls it) |
| `agent-project-commands` | antigravity, codex, claude | 2026-11-26 | provider channel |
| `set-project-icon` | sidebar, settings | 2026-11-26 | sidebar plugin: project data `icon` |
| `set-account` | SDK only | 2026-12-07 | Claude plugin: thread data `account` |
| `set-model-and-account` | composer | 2026-12-08 | `set-model` plus `call-plugin hal.claude set-account` |
| `thread-account` | composer | 2026-12-07 | Claude plugin: thread data `account` |
| `claude-config` | import, claude | 2026-11-21 | Claude provider (same) |
| `legacy-claude-settings` | claude | 2026-11-26 | Claude provider (same) |
| `prompt-cache-1h` | claude | 2026-11-21 | Claude provider (only if Claude leaves the host) |
| `set-prompt-cache-1h` | claude | 2026-11-21 | Claude provider (same) |
| `mini-agent-model` | mini-agent | 2026-11-26 | mini-agent plugin kv (check the host background jobs that read it) |
| `set-mini-agent-model` | mini-agent | 2026-11-26 | mini-agent plugin kv |
| `import-offer` | import | 2026-11-23 | channels + `call-plugin` |
| `import-deliver` | import | 2026-11-23 | channels + `call-plugin` |
| `importable` | import, antigravity | 2026-11-23 | channels |
| `import-refresh` | SDK only | 2026-11-23 | `call-plugin` |
| `import-conversation` | SDK only | 2026-11-23 | stays (creates a thread) or becomes `start-thread-with` + items |
| `remote-accounts` | composer | 2026-12-08 | open question: read a paired computer's channel |
