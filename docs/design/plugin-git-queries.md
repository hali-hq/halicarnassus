# Typed async host git queries for Wasm plugins (T-xi2b)

Status: draft design, 2026-12-02 (pre-challenge).

## The problem

With `T-llm6` landed (`2019e448`), the native host has zero read-only `git` subprocesses left.
Three built-in Wasm plugins still shell out to `git` on hot paths because the WIT offers no
read-only git inspection API:

| Plugin | Command | Measured median (Halicarnassus repo) | Cadence |
|---|---|---:|---|
| `hal.composer` | `git worktree list --porcelain` | 42.5 ms | Worktree dropdown open |
| `hal.files` | `git worktree list --porcelain` + `sh -c CHANGES` (7–8 procs) | 42.5 ms + 194.8 ms | Pane open, `files-changed`, `git-changed`, turn end |
| `hal.changes` | `sh -c SCAN` (10+ procs) | 278.9 ms | Drawer/pane open, 1.2 s after edits or turn end |

Three problems fall out of this:

1. **Repeated subprocess work across plugins:** While editing on a feature branch with Files
   and Changes open, a single edit burst triggers both `files::CHANGES` and `changes::SCAN`,
   each independently running `worktree list`, `merge-base`, `diff`, and `ls-files` — ~475 ms
   of subprocess work across ~18 processes for the same checkout.
2. **Over-broad capability requirement:** `hal.composer` and `hal.files` declare `"process"`
   *solely* for these read-only git queries. Migrating them lets both drop `"process"` (keeping
   `"read-files"` only).
3. **Xcode Command Line Tools dependency:** On macOS without Xcode CLT installed, `/usr/bin/git`
   is a stub, so worktree menus, file marks, and change summaries silently break.

## Non-goals

- **`hal.git-history` (`git log`, `git show`, commit diffs):** ~34 ms on-demand; depends on
  `--topo-order`, `--all`, `--grep`/`--author`, `-M` rename similarity, and unified diff
  formatting. Keep on `git` CLI.
- **Single-file unified diff text (`changes::DIFF`, `git-history::DIFF`):** On-demand per
  clicked file; `git diff` handles binary/rename/textconv cleanly. `hal.changes` keeps
  `"process"` for single-file diffs only.
- **Git mutations:** Worktree creation, commits, merges, pushes stay on `git` CLI.

## Decisions & API shape

### Capability & security

- Gated by **`"read-files"`** (same gate as `read-folder`, `read-file`, and `file-open`):
  - Paths must be absolute and pass `computers::ids::refuse_path` and `!remote::is_secret`
    (the same guard `src/plugins/fs.rs::absolute` applies).
  - Read-only `gix` (`crate::git::open_repo_result`): never writes `.git/index` or `.git/objects`,
    ignores inherited `GIT_*`/`GIT_OBJECT_*` env vars, and never invokes external git filters
    or hooks.
  - `hal.composer` adds `"read-files"` and drops `"process"`. `hal.files` already has
    `"read-files"` and drops `"process"`. `hal.changes` adds `"read-files"` and keeps
    `"process"` for single-file `DIFF` only.
  - Built-ins get `"read-files"` automatically; third-party plugins go through the existing
    once-per-plugin capability prompt.

### Async model: cached snapshot + coalesced background `gix` (no main-thread I/O)

Plugins execute on the GPUI main thread (8 ms budget at 120 Hz). Both queries MUST return
immediately without doing git I/O on the main thread, following the same handle/event pattern
as `http` and `file-open` — paired with a host-side shared cache so concurrent or repeat
requests across `composer`, `files`, and `changes` coalesce into **one** `gix` run.

Proposed WIT additions (`plugins/sdk/wit/halicarnassus.wit`):

```wit
    /// One checkout in a repository's worktree list (main checkout first).
    /// Bare repositories and prunable (missing on disk) worktrees are omitted.
    record git-worktree {
        /// Absolute path to the checkout's top folder.
        path: string,
        /// Branch name (`refs/heads/` stripped); none when HEAD is detached.
        branch: option<string>,
        /// True for the repository's main checkout.
        main: bool,
    }

    /// How `git-changes` scoped the diff.
    enum git-changes-mode {
        /// Branch of its own: everything since `merge-base(HEAD, main_branch)`.
        branch,
        /// On main checkout's branch: all uncommitted changes against HEAD.
        working,
        /// On main checkout's branch: only the requested `paths`, against HEAD.
        edited,
    }

    /// Kind of change for one file in `git-changes`.
    enum git-change-kind {
        added,
        modified,
        deleted,
        untracked,
        type-changed,
    }

    /// One changed or untracked file reported by `git-changes`.
    record git-file-change {
        /// Path relative to `git-changes.top` (`/`-separated).
        path: string,
        kind: git-change-kind,
        /// Added/removed line counts when `include-stats` was requested;
        /// none when not requested, binary, or skipped for size.
        added: option<u32>,
        removed: option<u32>,
    }

    /// Summary of a checkout's changes, worktrees, and base commit.
    record git-changes {
        mode: git-changes-mode,
        /// Base revision passed to `git diff` (commit SHA, `"HEAD"`, or empty tree SHA).
        base: string,
        /// Display name of `base` (main checkout's branch name, or `"HEAD"`).
        base-name: string,
        /// Checkout's top folder (absolute).
        top: string,
        /// Checked-out branch name, or `"HEAD"` when detached.
        branch: string,
        files: list<git-file-change>,
        worktrees: list<git-worktree>,
    }

    /// Options for `git-changes-query`.
    record git-changes-options {
        /// On the main checkout's branch, include all uncommitted changes
        /// instead of scoping to `edited-paths`.
        all: bool,
        /// Absolute paths the thread edited (ignored in `branch` or `all` mode).
        edited-paths: list<string>,
        /// Compute added/removed line counts (`hal.changes`: true; `hal.files`: false).
        include-stats: bool,
        /// Cap on untracked files returned (e.g. 500 for `changes`, 5000 for `files`).
        max-untracked: u32,
        /// Bypass any short-TTL host cache and re-walk now (for explicit Refresh).
        force: bool,
    }

    /// Outcome of a completed `git-worktrees` query.
    variant git-worktrees-result {
        not-a-repo,
        ready(list<git-worktree>),
        failed(string),
    }

    /// Outcome of a completed `git-changes` query.
    variant git-changes-result {
        not-a-repo,
        ready(git-changes),
        failed(string),
    }
```

Host functions & event:

```wit
    // In `variant host-event`:
    /// One of YOUR async git queries completed: request id. Read with
    /// `take-git-worktrees` or `take-git-changes`.
    git-query-done(u64),

    // In `interface host`:
    /// List a repository's non-bare, non-prunable worktrees off the main thread.
    /// Returns a request id; completion arrives as `host-event::git-query-done(id)`.
    /// Needs "read-files".
    query-git-worktrees: func(path: string, force: bool) -> result<u64, string>;

    /// Take the result of a completed `query-git-worktrees` request (removes it
    /// from host memory; returns none if still running or unknown).
    take-git-worktrees: func(id: u64) -> option<git-worktrees-result>;

    /// Scan a checkout's changes off the main thread (branch diff vs main's
    /// branch, working-tree diff vs HEAD, or edited-paths diff vs HEAD).
    /// Returns a request id; completion arrives as `host-event::git-query-done(id)`.
    /// Needs "read-files".
    query-git-changes: func(path: string, options: git-changes-options) -> result<u64, string>;

    /// Take the result of a completed `query-git-changes` request (removes it
    /// from host memory; returns none if still running or unknown).
    take-git-changes: func(id: u64) -> option<git-changes-result>;
```

Why request-id + `take-*` + host-side shared cache (over `usage-overview`-style pull):
- Plugins already manage async requests cleanly (`Job::Scan`, `Job::Marks`, `Job::Worktrees`),
  so swapping `Spawn::new(...)` → `host::query_git_*` and `ProcessExited` → `GitQueryDone` is
  a minimal, mechanical change with no polling or `render()` side effects.
- Each request belongs to the calling plugin (`plugin_id`), so `GitQueryDone(id)` is delivered
  *only* to the plugin that asked (no broadcast wakeups across unrelated plugins).
- Unconsumed completed results are bounded (e.g., evicted on plugin reload/unload and capped at
  64 per plugin) so a crashed or buggy plugin cannot leak host memory.
- Works seamlessly on remote panels (`T-4e3o`): plugins run on the server (B) where the repo
  lives, so host `gix` queries run locally on B with zero remote-protocol changes.

### Host implementation (`src/git/query.rs` + `src/plugins/git_query.rs`)

1. **Shared cache & in-flight coalescing (`GitQueryService`):**
   - Keyed by normalized query key:
     - Worktrees: `(common_dir)`
     - Changes: `(checkout_root, mode_key, include_stats, max_untracked, sorted_edited_paths)`
   - **Short-TTL + git fingerprint cache** (e.g. 2 s TTL or invalidated by `HEAD`/`index`/`logs/HEAD`
     mtime+size check? Wait: even simpler — a **coalescing in-flight map** + **short ~1 s cache**
     validated against checkout fingerprint; `force: true` bypasses cache).
   - **Cross-plugin sharing between `files` and `changes`:**
     - `changes` asks with `include_stats: true` and `files` asks with `include_stats: false`.
     - If an in-flight or fresh cached `include_stats: true` result already covers `files`'s
       `max_untracked` (or vice versa for worktrees), the host can satisfy both from the cached
       worktree list (and coalesce identical keys).
   - **Concurrency bound:** Dedicated bounded queue / semaphore (e.g. max 4 concurrent `gix` jobs
     on `cx.background_spawn`), so a burst of panes cannot starve background threads.

2. **`gix` implementation details & parity:**
   - **Worktree listing (`list_worktrees`):**
     - Open via `crate::git::open_repo_result(path)` (inherits `GIT_*` env isolation).
     - Main checkout: `repo.main_repo()` → check `!is_bare()` and `workdir().is_some_and(Path::is_dir)`;
       read `HEAD` branch (`refs/heads/` stripped, `None` when detached).
     - Linked worktrees: `repo.worktrees()` → for each proxy, skip if `!proxy.base().is_dir()`
       (matches `prunable` filtering in `git worktree list --porcelain`); open proxy repo to
       read branch (`None` when detached).
     - Order: main checkout first, then linked worktrees in deterministic order.
   - **Main checkout branch determination:**
     - Matches `changes::SCAN` and `files::CHANGES`: the branch checked out in the main checkout
       (first non-bare worktree), *not* `origin/HEAD`, so working directly on the main checkout's
       current branch uses `Working`/`Edited` mode, while any other branch uses `Branch` mode
       against `merge-base(HEAD, main_branch)`.
   - **Diff & status (`scan_changes`):**
     - **Branch mode** (`main_branch` exists and `head_branch != main_branch` and
       `merge_base(HEAD, main_branch)` succeeds):
       - Base is `merge_base` commit id (tree `base_tree`); `base_name` is `main_branch`.
       - Compare `base_tree` against working tree (same two-pass `repo.status().head_tree(base_tree)`
         pattern proven in `src/instance.rs`, plus `UntrackedFiles::Files` capped at
         `max_untracked`, using `:(top,literal)` pathspecs when `edited-paths` applies).
       - Map each changed path to `Added`/`Modified`/`Deleted`/`TypeChanged`/`Untracked`
         (reconciling overlap paths modified in both `base_tree → index` and `index → worktree`,
         and skipping renames to match `--no-renames`).
     - **Working / Edited mode** (on main checkout's branch, detached HEAD, or no merge-base):
       - Base is `"HEAD"` (or empty tree SHA `4b825dc642cb6eb9a060e54bf8d69288fbee4904` if HEAD
         is unborn); `base_name` is `"HEAD"`.
       - In `Edited` mode (`!all`), resolve each path in `edited-paths` against `top` (including
         symlink-resolved parent dir, matching `changes::SCAN` lines 49–58); if none sit inside
         `top`, return empty `files` immediately without walking the repo!
     - **Line stats (`include_stats: true`):**
       - For tracked changed files: compare base blob bytes vs working-tree bytes using
         `gix::diff::blob` (`imara-diff`, already compiled in `gix-diff`!), treating files with
         a NUL byte in the first 8 KiB (git's `buffer_is_binary` rule) or larger than a safety
         cap (e.g. 4 MiB) as binary (`added: None, removed: None`) so a huge generated file never
         stalls or OOMs the host.
       - For untracked files (capped at `max_untracked`): read up to the 4 MiB cap; if binary
         (NUL in first 8 KiB) → `added: None, removed: None`; else count `\n` bytes (matching
         `wc -l`, `removed: Some(0)`).

## Staging Plan (after design review)

1. **Stage 1 (Host + WIT + SDK):**
   - WIT contract + regenerate `plugins/sdk/src/bindings.rs` + ergonomic `hal_sdk::git` wrapper.
   - Host `gix` query engine (`src/git/query.rs`) with comprehensive `git`-CLI parity tests
     (worktrees, branch/working/edited modes, unborn repos, detached HEAD, symlinks, binary
     files, overlap reverts, `:(top,literal)` pathspecs, non-ASCII paths, prunable worktrees).
   - Host async runner, cache/coalescing, capability gate (`"read-files"`), and `GitQueryDone`
     dispatch (`src/plugins/git_query.rs`, `src/plugins/host_api.rs`, `src/plugins/runtime.rs`).
2. **Stage 2 (Plugins — parallelizable once Stage 1 lands):**
   - **2a (`hal.composer` + `hal.files`):** Switch to `hal_sdk::git`, drop `"process"` capability.
   - **2b (`hal.changes`):** Switch `SCAN` to `hal_sdk::git` (keep `DIFF` on `"process"`), add
     `"read-files"` capability.

## Questions for adversarial review

1. **WIT contract & lifecycle:** Is request-id + `GitQueryDone(u64)` + `take-*` the right
   contract, or is there a simpler/safer pattern (e.g. cancellation on stale pane navigation,
   hot-reload cleanup, or avoiding unbounded result accumulation)?
2. **Cache correctness & invalidation:** Could short-TTL caching or cross-plugin sharing serve
   stale results after a rapid file write or commit (especially when `changes` and `files` use
   different `include_stats` / `max_untracked` values)? Should we cache at all, or only coalesce
   in-flight identical queries?
3. **Edge-case parity:** Where could `gix` diverge from `git diff <base>` / `git ls-files` /
   `git worktree list` (e.g. submodules, typechanges file↔symlink, `core.autocrlf`/filters,
   untracked files inside submodules, case-insensitive macOS APFS, large binary files, symlinks
   in checkout paths)?
4. **Capability & security boundary:** Is `"read-files"` sufficient, and are there any symlink
   or `.git` traversal holes when a plugin passes an arbitrary `path` or `edited-paths`?
5. **Simpler alternative:** Would exposing only `query-git-worktrees` + `query-git-changes`
   without `include-stats` (or keeping `edited` mode separate) be meaningfully simpler?
