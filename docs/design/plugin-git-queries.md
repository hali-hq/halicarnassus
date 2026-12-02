# Shared `hal.git` plugin over channels (T-xi2b)

Status: draft design, revised 2026-12-02 (shifted from WIT host queries to a zero-WIT
built-in plugin after deciding git belongs in plugins, not the host contract).

## The problem

With `T-llm6` landed (`2019e448`), the native host has zero read-only `git` subprocesses left.
Three built-in Wasm plugins still independently run overlapping `git` queries:

| Plugin | What it runs today | Cadence |
|---|---|---|
| `hal.composer` | `git worktree list --porcelain` (~43 ms) | Worktree dropdown open |
| `hal.files` | `git worktree list --porcelain` (~43 ms) + `sh -c CHANGES` | Pane open, `files-changed`, `git-changed`, turn end |
| `hal.changes` | `sh -c SCAN` (branch/working/edited diff + worktrees) | Drawer/pane open, 1.2 s after edits or turn end |

Three issues remain even after trimming duplicate subprocesses inside each plugin (Item #1):

1. **Duplicate work across plugins:** With Files and Changes open on a feature branch, each
   edit burst runs separate git scans for the exact same checkout, and all three plugins
   independently shell out to `git worktree list --porcelain`.
2. **Over-broad capability requirement:** `hal.composer` and `hal.files` declare `"process"`
   *solely* for these read-only git queries.
3. **Contract discipline:** Git is a domain tool, not a fundamental Halicarnassus host
   primitive. Baking `hal.changes`'s modes (`branch`/`working`/`edited`, `edited-paths`,
   `include-stats`) into `plugins/sdk/wit/halicarnassus.wit` would bloat the permanent WIT
   contract with tool-specific semantics.

## Decision: a built-in `hal.git` service plugin over `sdk::channels`

Keep `plugins/sdk/wit/halicarnassus.wit` **100% untouched**. Introduce a headless built-in
plugin **`hal.git`** (`plugins/git/`) that centralizes read-only worktree listing and
checkout change scans, publishing results on versioned channels (`sdk::channels`) for
`hal.composer`, `hal.files`, and `hal.changes` (and any future plugin) to read.

### Non-goals
- **`hal.git-history`** (`git log`, `git show`, commit diffs) stays independent (~34 ms
  on-demand, rich log/search/rename flags).
- **Single-file unified diffs** (`changes::DIFF`) stay in `hal.changes` (`"process"`).
- **Git mutations** stay on the `git` CLI.

## Architecture

```mermaid
flowchart LR
    C["hal.composer"] -- "call_plugin(worktrees)" --> G["hal.git (built-in)"]
    F["hal.files"] -- "call_plugin(worktrees / scan)" --> G
    H["hal.changes"] -- "call_plugin(scan)" --> G
    G -- "read_file / read_folder (worker)" --> FS[".git/worktrees/* & HEAD"]
    G -- "coalesced fast git scan" --> CLI["git CLI (1x per repo)"]
    G -- "channels::publish" --> CH1["hal.git.worktrees/v1"]
    G -- "channels::publish" --> CH2["hal.git.changes/v1"]
    CH1 -- "ChannelChanged" --> C
    CH1 -- "ChannelChanged" --> F
    CH1 -- "ChannelChanged" --> H
    CH2 -- "ChannelChanged" --> F
    CH2 -- "ChannelChanged" --> H
```

### 1. Zero-subprocess worktree listing (Wasm worker)

`hal.git` declares `"read-files"` and `"process"` (built-ins get both automatically; third-party
plugins never need `"process"` just to read git channels).

Worktree listing runs inside a **`hal_sdk::worker`** using `host::read_file` and
`host::read_folder` — **zero `git` subprocesses**, ~1–2 ms, works even without Xcode CLT:
1. Walk ancestors from `dir` looking for `.git` (via `read_folder` / `read_file`).
2. Resolve `gitdir` and `commondir`:
   - If `.git` is a directory: main checkout is `root`, `commondir = root/.git`.
   - If `.git` is a file (`gitdir: <p>`): resolve relative to `root`; read `<gitdir>/commondir`
     if present to locate `<main>/.git` (skipping bare repos whose `commondir` is not a `.git`
     subdir of a working tree, matching `src/git.rs::checkout`).
3. Read main checkout's `HEAD` (extract `refs/heads/<branch>`, or `None` when detached).
4. List `<commondir>/worktrees/` via `read_folder`; for each entry:
   - Read `<entry>/gitdir` (points to `<wt>/.git`); verify `<wt>` exists (skipping prunable
     worktrees whose checkout directory is gone).
   - Read `<entry>/HEAD` for its branch (`None` when detached).
5. Emit `[main, ...linked]` sorted deterministically.

### 2. Coalesced branch/working/edited change scans

`hal.git` runs **one** coalesced scan per `(checkout_root, query_key)` using the fast
single-pass CLI script from Item #1 (no duplicate `worktree list`, batched `wc -l`, single
`rev-parse`).

- **Cross-plugin sharing (`hal.files` + `hal.changes`):**
  - When `hal.files` and `hal.changes` both ask about a feature branch checkout `top`,
    `hal.git` runs the branch scan **once** (with line counts, which is nearly free once
    batched) and publishes it under `hal.git.changes/v1`:
    - `hal.changes` uses `files` (path, status, added, removed) + `base`/`base_name`/`top`/`branch`.
    - `hal.files` reads the exact same published `files` (ignoring `added`/`removed`) and
      strips its folder prefix to build `BTreeMap<String, Mark>`!
  - In-flight coalescing: if a scan for the same key is already running, a second `call_plugin`
    marks `rerun_if_dirty` only when `force` is set, otherwise joins the in-flight scan.
  - Short freshness window (~500 ms unless `force` is passed) prevents back-to-back triggers
    from `files` + `changes` on the same `FilesChanged` / `TurnFinished` event from running
    twice.

### 3. Request API (`call_plugin`) & versioned channels (`sdk::channels`)

#### Commands (`Plugin::call` on `hal.git`)
- `worktrees <dir> [force]`: refresh worktree list for `dir`'s repository and publish on
  `hal.git.worktrees/v1`.
- `scan <dir> <mode> [force] [edited_paths...]`:
  - `mode`: `"branch"` (for `hal.files` — branch-only marks; publishes empty files on main
    branch), `"working"` (`hal.changes` pane `--all`), or `"edited"` (`hal.changes` thread
    drawer with `edited_paths`).
  - Also refreshes `hal.git.worktrees/v1` for the same repo when needed (using the zero-subprocess
    worker, not `git worktree list`!).

#### Channel schemas & host limit safety (`src/plugins/channels.rs`)
Host channel limits are: `MAX_KEY = 256 B`, `MAX_VALUE = 64 KiB`, `MAX_TOTAL = 1 MiB`.
- **Keying:** Because absolute paths (plus mode/edited-path hash) can exceed 256 bytes, keys
  use a compact stable hash (e.g. `w:<16-hex>` for worktrees, `c:<16-hex>` / `c:<16-hex>:<i>`
  for change chunks), with the full canonical `top` / `root` / `mode` stored inside the JSON.
- **Chunking (`hal.git.changes/v1`):**
  - Compact JSON per file (`["path","M",3,1]`, ~30 B/file → ~2,000 files fit in one 64 KiB
    value).
  - If a scan exceeds ~56 KiB JSON, `hal.git` splits `files` across chunk keys
    (`c:<id>:0`, `c:<id>:1`, … with `chunks: N` in chunk `0`) and withdraws any stale extra
    chunks from a previous larger scan.
- **Bounded memory (`MAX_TOTAL = 1 MiB`):** `hal.git` keeps an LRU of the most recent 16
  repos / 24 scans and calls `channels::withdraw` when evicting old keys.
- **Anti-loop guarantee:** Readers (`composer`, `files`, `changes`) subscribe to
  `Interest::channels([WORKTREES_CH, CHANGES_CH])` and **only read** on `ChannelChanged` —
  never calling `hal.git` in response to `ChannelChanged` (only on pane/menu open,
  `FilesChanged`/`GitChanged`, turn end, or explicit Refresh).

### 4. Capability & consumer cleanup
- **`hal.composer`:** Drops `"process"` capability completely; removes `git worktree list`
  subprocess code (~80 lines) and reads `hal.git.worktrees/v1` (calling
  `host::call_plugin("hal.git", "worktrees", &[dir, "force"])` on menu open).
- **`hal.files`:** Drops `"process"` capability completely; removes `Job::Worktrees` /
  `Job::Marks` subprocess code and reads `hal.git.worktrees/v1` + `hal.git.changes/v1`.
- **`hal.changes`:** Replaces `SCAN` subprocess with `hal.git` channels (keeps `"process"`
  only for single-file `DIFF`).
- **Fallback when `hal.git` is unavailable/disabled:** Consumers render gracefully with empty
  worktree list / "Git service unavailable" note (no crash or retry loop).
- **Remote panels (`T-4e3o`):** `hal.git` runs on the same host (B) alongside `composer`,
  `files`, and `changes`, so channels work automatically on remote panels with zero remote
  protocol changes.

## Staging Plan

1. **Stage 1 (`hal.git` plugin):** Create `plugins/git/` (registered in `plugins/Cargo.toml`),
   implement worker-based `.git` worktree reader, coalesced fast CLI scanner, chunked LRU
   channel publisher, and unit + real-repo parity tests.
2. **Stage 2 (Consumers — parallelizable after Stage 1):**
   - **2a:** Migrate `hal.composer` and `hal.files` to `hal.git` channels; drop `"process"`
     from both manifests.
   - **2b:** Migrate `hal.changes` `SCAN` to `hal.git` channels (keeping single-file `DIFF`).

## Open questions for adversarial review (if requested)
1. **Path canonicalization & key matching:** Readers pass `dir` (which might be a subdir or
   symlink) while `hal.git` publishes keyed by checkout `top` — how should readers match
   their `dir` to the right published entry reliably without false matches across worktrees?
2. **Edited-mode churn:** In `hal.changes` edited mode on the main branch, each thread has
   its own `edited_paths` set. Should edited-mode scans key by `(thread_id)` (or stay
   per-thread inside `hal.git` with a small per-thread slot)?
3. **Channel size / chunking atomicity:** Could a reader observe chunk 0 before chunk 1
   during an update? (Note: all `publish` effects from one plugin turn commit together in the
   host before `ChannelChanged` is broadcast — verify this host guarantee!)
4. **Startup race:** If a consumer calls `call_plugin("hal.git", ...)` before `hal.git` has
   finished loading (or across hot reload of `hal.git`), how does the consumer recover without
   polling? (`PluginsChanged` triggers a retry!)
