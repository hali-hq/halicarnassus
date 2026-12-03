# Shared `hal.git` worktree service with typed Rust client (T-xi2b)

Status: revised design (v2), 2026-12-02 — rewritten after the first adversarial review
(`hal.codex:gpt-6.2-astra`, thread `0f728bc9`) found 5 blockers in the v1 channel-based
broadcast design.

## Summary of what changed from v1

The v1 design published worktrees and branch-change scans over app-wide `sdk::channels` and
hand-read `.git` files via `read_folder`. The adversarial review showed why that breaks:
- Channels are scoped by publisher (built-in = app-wide), leaking repo paths/branches/files to
  unrelated project plugins and phone views.
- `ChannelChanged` is not a completion signal (cache hits emit nothing; disabled/missing
  services silently drop `call_plugin`).
- Channel chunking (`MAX_VALUE = 64 KiB`, `MAX_TOTAL = 1 MiB`) is not atomic on refusal and
  clones every entry across Wasm on every read.
- `hal.files` (5,000 untracked cap after subdir scope) and `hal.changes` (500 untracked cap after
  edited-paths + line counts) have incompatible projections.
- Hand-reading `.git` via `read_folder` misses `.git` in >5,000-entry dirs and diverges from
  `git worktree list` on symlinks, bare repos, and locked vs prunable entries.

**v2 fixes every blocker by simplifying drastically:**
1. **No public channels for repo data.** Use **directed request/reply** authenticated by the
   host-stamped `caller.plugin` field (`plugins/sdk/wit/halicarnassus.wit:1254`).
2. **Stage 1 scope = shared coalesced worktree discovery only** (`git worktree list --porcelain -z`),
   shared across `hal.composer`, `hal.files`, and `hal.changes`. Keep `files`'s scoped marks
   and `changes`'s edited/working scans and single-file diffs local (already sped up ~23–40%
   and 6.7× on 100 untracked files by Item #1 on branch `plugin-git-cli-fast`).
3. **Compile-time type safety via a shared Rust client crate (`plugins/git-api`)** — zero Wasm
   Component Model cross-linking fragility (hot-reloading `hal.git` never disturbs consumers).
4. **Explicit decision point on transport (for this review):** compare **Option A (zero WIT
   changes, directed `call_plugin` replies)** vs **Option B (one tiny domain-agnostic WIT
   primitive: `call-plugin-async` with host-guaranteed reply/unavailable error)**.

## Goals & Non-goals

### Goals
- Eliminate duplicate `git worktree list --porcelain` subprocesses across `hal.composer`,
  `hal.files`, and `hal.changes` (coalesced per repository in `hal.git`).
- Let **`hal.composer` drop `"process"` capability** completely (today it declares `"process"`
  solely for `git worktree list`).
- Preserve 100% parity with `git worktree list --porcelain -z`: bare repos, detached main,
  locked vs prunable worktrees, submodules, symlinked subdirs, non-ASCII / tab / newline paths.
- Keep private repository paths strictly confined to authorized callers (never app-wide).
- Keep the WIT **git-free** (per `AGENTS.md`: *Keep the WIT small and domain-agnostic*).

### Non-goals
- Moving `hal.files` scoped marks, `hal.changes` edited/working scans or single-file diffs,
  or `hal.git-history` into `hal.git` (defer until measured overlap justifies it).
- Wasm Component Model cross-plugin WIT linking / WASI 0.3 async streams (tracked separately
  as a platform epic).

## Architecture

### 1. Shared typed Rust crate (`plugins/git-api`, workspace member, no host dependency)

A tiny `no-proc-macro` library crate in `plugins/` (depends only on `hal-sdk`) defines the
strongly typed wire contract shared by `hal.git`, `hal.composer`, `hal.files`, and `hal.changes`:

```rust
pub const SERVICE_PLUGIN: &str = "hal.git";
pub const METHOD_WORKTREES: &str = "worktrees";
pub const METHOD_WORKTREES_REPLY: &str = "git-worktrees-reply";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    pub path: String,
    pub branch: Option<String>,
    /// True only for the repository's main checkout (never set on linked
    /// worktrees, even if the repo is bare and a linked worktree comes first).
    pub main: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorktreesOutcome {
    /// Directory is not inside a git work tree.
    NoGit,
    /// Worktrees in `git worktree list --porcelain -z` order (bare and
    /// prunable omitted). `main_branch` is the main checkout's branch if non-bare
    /// and attached; `None` if bare or detached.
    Ready {
        worktrees: Vec<Worktree>,
        main_branch: Option<String>,
    },
    /// Git failed or capability declined/unavailable.
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreesRequest {
    pub req_id: u64,
    /// Absolute local folder to inspect (never inferred from `caller.cwd`).
    pub dir: String,
    /// Bypass cached result and ensure a fresh `git worktree list` runs after
    /// this request arrives (e.g. user opened dropdown or hit Refresh).
    pub force: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreesReply {
    pub req_id: u64,
    pub outcome: WorktreesOutcome,
}
```

Serialization uses `hal_sdk::json` (cleanly escaping any UTF-8 path including tabs/newlines;
parses ~15 KiB in < 0.2 ms). All callers encode/decode through `git_api` functions — no raw
string-array juggling in consumers.

### 2. Transport: Option A (zero WIT) vs Option B (domain-agnostic `call-plugin-async`)

#### Option A (Recommended default — zero WIT changes)
- Caller sends: `host::call_plugin("hal.git", "worktrees", &[req_json])`.
- `hal.git` inspects `caller.plugin`:
  - Must be `Some(id)` in an explicit allowlist of built-in callers (`["hal.composer", "hal.files", "hal.changes"]`, extensible later via capability/policy). Unknown or CLI callers (`None`) are rejected with `Err("not authorized")` without leaking paths.
  - Validates `req.dir` is a local absolute path (`!dir.starts_with("remote:")`, `dir.starts_with('/')`, no NUL bytes).
- When the worktree list is ready (immediately on a clean generation hit, or when `git worktree list --porcelain -z` exits), `hal.git` replies directly to that caller only:
  `host::call_plugin(&caller_id, "git-worktrees-reply", &[reply_json])`.
- Consumer's `call("git-worktrees-reply", args, caller)` verifies
  `caller.plugin.as_deref() == Some("hal.git")` before accepting the reply, and matches
  `reply.req_id` against its active request map (dropping stale replies for closed/repinned
  panes or superseded requests).
- **Unavailable / disabled / startup-race recovery (critical for Option A):**
  - Before sending, consumer checks `host::plugins()` (or tracks whether `"hal.git"` is loaded
    and enabled). If `"hal.git"` is not loaded/enabled, consumer does not spin: `Composer`
    keeps its immediate `WorkLocation` fallback; `Files` / `Changes` show empty worktree menu
    (or fall back cleanly) and retry once when `HostEvent::PluginsChanged` reports `"hal.git"`
    became active (tracking `service_serial` / enabled transition so unrelated `PluginsChanged`
    events never trigger retries!).
  - Bounded per-request timeout (e.g. 5 s timer only while a request is in-flight, armed on
    send and cleared on reply) marks the request failed/timed-out if `hal.git` crashes mid-job,
    recovering cleanly when `PluginsChanged` fires on reload.

#### Option B (Alternative — one tiny domain-agnostic WIT primitive)
Add a generic request/reply call to `interface host` (purely additive, zero breaking WIT types,
using the existing `on-reply: string` → `ui-event::action` pattern from `kv-commit`/`http`):
```wit
call-plugin-async: func(plugin: string, method: string, args: list<string>, on-reply: string) -> u64;
take-plugin-reply: func(id: u64) -> option<result<string, string>>;
```
Wait — notice a subtlety: `Plugin::call` in the callee (`hal.git`) is *synchronous*! A callee
that spawns a background subprocess (`git worktree list`) cannot return the process output
synchronously from `Plugin::call` — it still has to reply asynchronously when `ProcessExited`
fires! So a synchronous-return `call-plugin-async` only tells you "did `hal.git` accept the
request or is `hal.git` missing/disabled" — it still needs a callback for the actual async
result (unless the host also introduces a generic `reply(req_id, payload)` host call or WASI
0.3 `async func`). That makes Option A + `host::plugins()` readiness check much simpler for now,
while WASI 0.3 async interfaces (filed separately) is the real long-term upgrade.

### 3. `hal.git` service internals (`plugins/git/`)

- **Manifest:** `id: "hal.git"`, capabilities: `["process"]` only (no `"read-files"` needed
  since `git worktree list --porcelain -z` handles discovery, symlinks, bare repos, locked,
  and prunable worktrees natively!). No UI panels.
- **Process execution:**
  - Runs `git -c core.quotePath=false worktree list --porcelain -z` with `.cwd(&req.dir)`.
  - `-z` NUL-terminates every record and path, handling spaces, tabs, newlines, and non-ASCII
    cleanly without C-quoting.
  - Checks `Output.missed > 0` (4 MiB process ring overflow) and returns `Failed("output truncated")`
    rather than parsing partial records.
  - Parses porcelain blocks:
    - First block is `main` ONLY if it does not have `bare` (if the first block is `bare`,
      drop it and mark `main = false` on all subsequent linked worktrees, matching
      `composer::worktree::parse_worktrees`).
    - Drop blocks with `prunable` (deleted checkout folder). Keep `locked` blocks (unless also
      `prunable`).
    - Extract `branch` (`refs/heads/` stripped) or `None` when `detached`.
    - `main_branch`: the `branch` of the `main == true` entry, if any.
    - Non-git exit (`fatal: not a git repository` / exit code 128 on non-repo) → `NoGit`;
      other failures (missing git / capability denied / signal / truncated) → `Failed(...)`.
- **Dirty-generation coalescing (no TTL!):**
  - Track per-`dir` (and once discovered, per-`repo_key` = main worktree path or first worktree
    root) state:
    - `generation: u64`: bumped whenever `FilesChanged`/`GitChanged` fires for any known checkout
      of that repo (or when a `force: true` request arrives!).
    - **In-flight coalescing:** If a `git worktree list` is already running for the same key:
      - A non-`force` waiter joins the in-flight job's waiter list (`(caller_plugin, req_id)`).
      - A `force` waiter bumps `generation` and joins the *next* trailing run (`pending_waiters`),
        so it is guaranteed to receive a snapshot sampled *after* its request arrived (never a
        stale in-flight result!).
    - **Warm cache hit:** Only served to non-`force` callers when `cached.generation == generation`
      AND the repo is being watched / has not received `GitChanged` since `cached` was computed.
      Even better: because `Composer` only queries on menu open (`force: true`) and `Files`/`Changes`
      query on open or `GitChanged`/`FilesChanged`, **pure in-flight coalescing + `GitChanged`-invalidated
      cache (no wall-clock TTL)** means:
      - Simultaneous open / `GitChanged` across `Files` + `Changes` + `Composer` → **1** subprocess!
      - Explicit Refresh or dropdown open (`force: true`) → always fresh, coalesced with any
        other `force` request arriving before the trailing run starts!
      - Never serves stale data after a branch switch or worktree add/remove!
  - **Bounded memory & concurrency:**
    - Cap concurrent `git worktree list` processes at 4 (FIFO queue for overflow).
    - Cap cached repos at 32 (LRU eviction — harmless because eviction only affects cache hits,
      never drops an active request or an open pane's UI state!).
    - On `init`, clean up any leftover exited `wt-*` processes from a prior reload (`process::list`
      + `kill`/`forget`).
  - **Capability handling:** If `process` is `Waiting`/`Unasked`, queue pending requests until
    `PluginsChanged` resolves the prompt (or return `Failed` if `Declined`). Never retry in a
    tight loop.

### 4. Consumer changes (Stage 2)

- **`hal.composer` (`plugins/composer/`):**
  - Removes `"process"` capability from manifest (`plugins/composer/src/lib.rs`).
  - Replaces `Spawn::new(["git", ...])` in `plugins/composer/src/worktree.rs` with
    `git_api::request_worktrees(req_id, dir, true)` and handles `git-worktrees-reply` in
    `Plugin::call`.
  - Retains its immediate `WorkLocation`/project fallback while waiting or if `hal.git` is
    unavailable; resyncs `FilterMenu` only if the menu is still open for that thread and `req_id`
    matches.
- **`hal.files` (`plugins/files/`):**
  - Replaces `Job::Worktrees` (`Spawn::new(git::WORKTREES)`) with `git_api::request_worktrees`.
  - Keeps `Job::Marks` (`CHANGES` with cached `$1` main branch from Item #1) local on `"process"`
    for now — `files` immediately benefits from shared coalesced worktree discovery and gets
    the exact `main_branch` cleanly without duplicating `git worktree list`.
- **`hal.changes` (`plugins/changes/`):**
  - Keeps `SCAN` (already fast after Item #1) and `DIFF` local for now, OR optionally consumes
    `hal.git` for worktree list (note: `changes::SCAN` currently needs `main` inside the shell
    script too, so if `changes` passes cached `main_branch` into `SCAN` just like `files` does,
    `changes::SCAN` can drop `git worktree list` completely too — saving another ~43 ms per scan!).

### 5. Remote panels (`T-4e3o`) & multi-pane safety
- `dir` is ALWAYS passed explicitly from the pane's local folder (never read from `caller.cwd`).
- On remote panels (mounted on server B), `composer`/`files`/`changes` and `hal.git` all run
  together on B; local panes on A following a remote thread already refuse remote paths before
  calling `hal.git`.
- Multiple panes / remote mounts in different checkouts each carry their own `req_id`, so late
  replies for unmounted or repinned views are silently discarded by `req_id` mismatch.

## Questions for adversarial review (v2)

1. **Directed `call_plugin` reliability & reload/disable races:** Does `host::plugins()` exist
   and expose whether `"hal.git"` is loaded/enabled/reloaded, or how should consumers detect
   `"hal.git"` unavailability and reload recovery cleanly without polling or false retries on
   unrelated `PluginsChanged`?
2. **Cache invalidation without a watcher inside `hal.git`:** Does `hal.git` receive
   `FilesChanged`/`GitChanged` for folders it didn't call `search_files` on? (CRITICAL CHECK:
   look at `halicarnassus.wit:951-959` — `GitChanged` is only sent for folders the host indexes!
   If `hal.git` doesn't reliably receive `GitChanged` for every queried repo, should `hal.git`
   drop cross-request caching entirely and do **pure in-flight coalescing only**, or how should
   invalidation work?)
3. **Option A vs Option B:** Is zero-WIT Option A (`call_plugin` both ways + `git-api` crate)
   strictly better than adding a host `call-plugin-async`, or is there a subtle failure mode in
   `call_plugin` queuing/ordering/payload size limits (`src/plugins/host_api.rs` / `registry.rs`)
   that breaks Option A?
4. **Parsing `git worktree list --porcelain -z` edge cases:** Any subtle differences between
   line-delimited `--porcelain` and NUL-delimited `--porcelain -z` (e.g. blank lines become
   empty NUL fields `\0\0`, `prunable <reason>`, `locked <reason>`, `bare`, `detached`,
   non-UTF-8 paths)?
5. **Is `hal.changes` worth wiring in Stage 2 or keep `hal.changes` untouched for now?**
   If `hal.changes` passes cached `main_branch` into `SCAN` (dropping `git worktree list` from
   `SCAN`), does it risk stale `main_branch` or complicate `SCAN` more than the ~43 ms saved?
