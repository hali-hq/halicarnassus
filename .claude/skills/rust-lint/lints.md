# Lint tiers and what they mean here

Calibrated on 2026-11-21 against `main` (clippy 0.1.100, Rust 1.100). Both workspaces were
nearly clean on clippy's defaults: one host warning, two in the plugins. All of pedantic plus
nursery produced about 560 host warnings, most of them noise for this codebase. The **review**
tier is the subset that pointed at something worth a look.

## Tiers

| Tier | What runs | Use it for |
| --- | --- | --- |
| `baseline` | clippy's defaults: correctness, suspicious, style, complexity, perf | a quick "is it clean" before committing |
| `review` (default) | baseline plus the lints below | reviews |
| `pedantic` | review plus all of `clippy::pedantic` and `clippy::nursery` | exploring one module; expect noise |

Every tier turns off `needless_pass_by_ref_mut` and `future_not_send`:

- **`needless_pass_by_ref_mut`:** GPUI functions take `cx: &mut Context<_>` or `&mut App` by
  convention, even when they only read. This produced 32 false positives.
- **`future_not_send`:** GPUI's foreground tasks are `!Send` by design.

## The review lints

### Swallowed failures and panics

- **`let_underscore_must_use`, `map_err_ignore`:** the biggest real signal, with about 50 sites
  on `main`. `let _ = std::fs::write(..)` in config or store code means a failed save goes
  unnoticed and the user loses state with no message.
  - **Fine:** `let _ = tx.send(..)` where the receiver may already be gone, and cleanup on a
    best-effort path (removing a temp file, killing a process that may have exited).
  - **Not fine:** dropping the error from anything that persists user data or reports status.
    Log it with the module's `log!("[tag] …: {err}")` (or `plugin_log!`), or return it.
- **`unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented`, `dbg_macro`:** tests are
  exempt (through this skill's `clippy.toml`).
  - **Host:** a panic takes down the whole window and every running thread.
  - **Plugin:** a panic kills the panel until it's reloaded. Cheaper, but still a bug.
  - **Accepted:** `mutex.lock().unwrap()`, since poisoning means a panic has already happened,
    and `expect("…")` on a genuine invariant whose message names it.
  - **Not accepted:** `unwrap()` on I/O, parsing, JSON from the CLI, anything from a plugin, or
    user input.
- **`string_slice`:** `&s[..n]` panics if `n` falls inside a multi-byte character. This app is
  all user text (transcripts, file names, terminal output, emoji), so a byte index taken from a
  length or a width is a crash waiting for a non-ASCII string. Use `char_indices`,
  `floor_char_boundary` or grapheme segmentation (`unicode-segmentation` is already a dependency).
  - **Fine:** an index that came from `find`/`match_indices` on the same string.

### Numbers

- **`cast_possible_truncation`, `cast_sign_loss`, `cast_possible_wrap`:** `as` silently truncates
  or wraps. These are real where the value comes from outside: terminal rows and cols, pixel
  sizes from layout math, pids (`u32` vs `i32` for `libc`), offsets from the WIT
  (`u32`/`u64` to `usize`). Prefer `try_from` with a fallback, or a clamp.
  - **Fine:** a cast whose range is obvious from the line above, such as a clamped value or a
    small enum.
- Left out: `cast_precision_loss` (f32 math in layout is fine) and `cast_lossless` (style).

### Locks and drops

- **`significant_drop_tightening`, `significant_drop_in_scrutinee`:** a `MutexGuard` held across
  more work than needed. In `src/processes` the registry lock is shared with reader threads, so
  holding it across I/O or a callback blocks them, or deadlocks if the callback locks again.
  This lint has false positives; check whether the guard really outlives its last use.

### Unsafe

- **`undocumented_unsafe_blocks`:** every `unsafe` block needs a `// SAFETY:` comment saying why
  it's sound.
- **`multiple_unsafe_ops_per_block`:** one SAFETY comment covering several operations usually
  justifies only the first. Split the block, or make the comment cover each operation.
- **`allow_attributes_without_reason`:** an `#[allow]` should say why.

For anything beyond hygiene, use the `rust-unsafe-audit` skill.

### Shape

These are review prompts, not rules. Mention them only when they make the code harder to read
or change.

- **`too_many_lines`:** a function over 100 lines. `thread.rs`, `view.rs` and `manager.rs` have
  long event handlers. Splitting is worth it when the parts have names.
- **`match_same_arms`:** often fine (grouped protocol variants). It's worth merging with `|`
  when the arms are identical by design.
- **`match_wildcard_for_single_variants`:** `_ =>` standing for exactly one variant. When a
  variant is added (protocol events, WIT enums), the wildcard silently swallows it. Name the
  variant.
- **`needless_pass_by_value`, `large_types_passed_by_value`:** ownership taken but not used.
- **`unused_self`:** maybe a free function (M-REGULAR-FN). Fine when it's a trait method or part
  of an entity's API.
- **`unnecessary_wraps`:** an `Option` or `Result` that's always `Some`/`Ok`.
- **`option_option`, `struct_excessive_bools`, `fn_params_excessive_bools`:** a state an enum
  would name.
- **`manual_let_else`, `redundant_clone`, `needless_collect`, `format_push_string`,
  `rc_buffer`:** small cleanups.

## Measured as noise here (pedantic tier)

These are the top pedantic and nursery counts on `main`, and why they aren't in the review tier:

| Lint | Count | Why it's left out |
| --- | --- | --- |
| `use_self` | 139 | Style. Writing the type name is fine. |
| `unreadable_literal` | 54 | Mostly `0xRRGGBB` colors, which read best unseparated. |
| `semicolon_if_nothing_returned` | 46 | Style. |
| `map_unwrap_or`, `option_if_let_else` | 38, 14 | Rewrites that aren't clearer. |
| `missing_const_for_fn` | 20 | No benefit in an app. |
| `redundant_closure_for_method_calls` | 15 | Style. |
| `doc_markdown`, `must_use_candidate` | | Doc and API polish for libraries. This is an app (but see the SDK in the rust-review skill's `project.md`). |

## Tools not installed (ask before installing)

| Tool | Adds | Worth it when |
| --- | --- | --- |
| `cargo-deny` | licenses, advisories, duplicate versions, banned crates | before distributing the app |
| `cargo-audit` | RustSec advisories against `Cargo.lock` | periodically, or when bumping wasmtime or GPUI |
| `cargo-machete` / `cargo-udeps` | unused dependencies (udeps needs nightly) | after removing features |
| `cargo-semver-checks` | breaking changes in a public API | changes to `plugins/sdk` that user plugins build against |
| Miri (`cargo miri test`, installed) | UB in pure-Rust unsafe | the SDK's `rt.rs` allocator glue. It can't run code that calls libc FFI, which rules out the host's process code. |
