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
  exempt (through the root `clippy.toml`).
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
- **`manual_let_else`, `format_push_string`:** small cleanups. (`redundant_clone`,
  `needless_collect` and `rc_buffer` are on everywhere now: see below.)

## On everywhere: the `[lints]` tables

Since 2026-11-30 both workspaces turn on a few clippy lints for every `cargo clippy` and
editor (`[lints.clippy]` in `Cargo.toml`, `[workspace.lints.clippy]` in `plugins/Cargo.toml`,
which each plugin inherits). Both were brought to zero warnings when they went in; keep them
there. These are performance lints: blaze found the patterns of the first group in this code,
and the copy and allocation lints after `trivially_copy_pass_by_ref` joined them the same day.

| Lint | What it catches |
| --- | --- |
| `format_collect` | `format!` per item, then `collect` into a `String`: one allocation per item. Use `fold` with `write!`. |
| `or_fun_call` | `unwrap_or(x.clone())`, `map_or(String::new(), ..)`: the default is built even when unused. |
| `assigning_clones` | `a = b.clone()`: `a.clone_from(&b)` reuses `a`'s allocation. |
| `set_contains_or_insert` | `if !set.contains(&k) { set.insert(k) }`: `insert` returns whether it was new. |
| `collection_is_never_read` | a collection filled and never read. Has false positives; check before deleting. |
| `mutex_integer`, `mutex_atomic` | a `Mutex` around a number or bool. Fine when the lock guards more than the number (say, a file write it orders); keep it with an `#[expect]` saying so. |
| `stable_sort_primitive` | `sort()` on primitives: `sort_unstable()` is faster and the same for them. |
| `trivially_copy_pass_by_ref` | `&u64` and other small `Copy` types by reference. Serde's `skip_serializing_if` needs a reference: `#[expect]` it there. |
| `redundant_clone` | a clone of a value that's dropped right after: move it instead. |
| `needless_collect` | `collect` only to iterate, count or check emptiness again. Many false positives: a collect that ends a borrow before the map changes (`retain`, `remove`), or takes every item before something checks, is needed. `#[expect]` those. |
| `implicit_clone` | `to_string()`/`to_owned()`/`to_vec()` on what's already owned: it's a clone, so say `clone()` (or move it). |
| `cloned_instead_of_copied` | `cloned()` on `Copy` items: `copied()` can't turn into a deep clone when the type changes. |
| `iter_with_drain` | `v.drain(..)` on a `Vec` that's dropped after: `into_iter()`. Fine when the `Vec` is refilled (a buffer kept across a loop keeps its allocation). |
| `rc_buffer` | `Arc<Vec<T>>`, `Rc<String>`: two hops to the data. `Arc<[T]>`/`Arc<str>`, built with `Arc::from(vec)`, when it isn't changed after. |
| `verbose_file_reads` | `File::open` plus `read_to_end`: `fs::read` sizes the buffer once. Fine after a seek, or on a file opened with `open_regular_file` (`fs::read` would block on a FIFO). |
| `manual_string_new` | `"".to_string()`, `"".into()`: `String::new()` doesn't allocate or go through `From`. |
| `mem_forget` | `mem::forget` leaks: the destructor (lock, file, buffer) never runs. Only where ownership really passes elsewhere, with an `#[expect]` saying where. |

Plugin manifests inherit with `[lints] workspace = true`. A user's copy of a plugin has no
workspace to inherit from, so `upstream::inline_workspace_fields` drops that table when it
makes one. `plugins/sdk/hal-call`'s manifest is copied as it is, so it has an empty `[lints]`.

### Banned methods (`clippy.toml`)

The root `clippy.toml` lists `disallowed-methods`, warned about by clippy's
`disallowed_methods` (on by default). Clippy looks for the file from each crate's folder up,
so the plugins workspace reads it too.

| Method | Why |
| --- | --- |
| `serde_json::from_reader` | slower than reading into a buffer and `from_slice` (serde-rs/json#160). |
| `gpui::Window::request_animation_frame`, `gpui::AnimationExt::with_animation` and `with_animations` | redraw the window every frame while on screen (AGENTS.md, "Performance"). Use a GPU scene animation: `svg().with_timed_transformation(..)`, as `ui::spinner()` does. |

The two animation uses kept are bounded, each with an `#[expect]` saying how:
`src/plugins/glide.rs` asks for frames only while a glide moves, and `moving` in
`src/plugins/root.rs` runs one-shot modal open/close transitions. `clippy.toml` also holds
the test allowances (`allow-unwrap-in-tests` and the like), which only matter to the review
tier's lints.

## Our own lints (`lints/`, Dylint)

What clippy has no rule for, written as compiler lints (`lints/README.md` says how to run,
test and change them, and credits the ported ones). `lint.py` runs them in the review and
pedantic tiers and reports them on changed lines, like the review lints. They were first
calibrated on 2026-11-30. Since 2026-12-08 (commit 020a031c6) every one has 0 hits on `main`:
the worthwhile hits were fixed, and the deliberate ones (cold paths, one-shot startup I/O,
errors ignored on purpose) are kept with a narrow `expect` and a reason. Keep it at 0.

| Lint | Hits left on `main` | Real in new code when… |
| --- | --- | --- |
| `hash_twice` | 0 | the path is warm (per item, per frame, per event) and `entry`, or what `insert`/`remove` return, reads as clearly. The kept sites look up first on purpose: the `insert` clones the value or key, and a hit skips that. |
| `push_without_reserve` | 0 | almost always: `with_capacity`, or `collect` instead of the loop. |
| `vec_front_ops` | 0 | always: a `VecDeque`, or one `drain(..n)` after the loop. |
| `stdout_lock_in_loop` | 0 | the loop prints many lines (the `hal` CLI listing things). |
| `dyn_fn_in_loop` | 0 | the loop is long and the function isn't `dyn` on purpose (recursion, one copy instead of one per closure). Callbacks into layout and filter code are fine as they are. |
| `blocking_io_on_foreground` (Zed) | 0 | always on a path that repeats (every event, plugin change or host call): move the I/O to `cx.background_spawn`, as `plugins::skill::write` does. Startup, one-off user actions and the restart path (`handoff.rs`) were left. Brief locks aren't flagged. |
| `notify_in_render`, `entity_update_in_render` (Zed) | 0 | always: render reads state, it doesn't change it. |
| `shared_string_from_str_literal`, `owned_string_into_shared` (Zed) | 0 | always: `SharedString::new_static("..")` doesn't allocate. |
| `try_io_result` (Trail of Bits) | 0 | the error reaches the user or the log without its path. Kept sites are cold, or their caller adds the context. |
| `non_local_effect_before_unhandled_error` (Trail of Bits) | 0 | a dropped `Result` (`let _ =`, `Err(_) => {}`, `if let Ok` with no `else`) leaves state half-changed. Kept sites are fallbacks, or `let _ = registry::call(..)`, which reports failures elsewhere. |
| `nonexistent_path_in_comment` (Trail of Bits) | 0 | a comment names a file that moved: fix the comment. Hits that point into other repos or build output are kept with an `expect`. |

The lints already leave out the shapes where one lookup can't do the job: the key made owned
for the change, the map or its owner used in between (an `entry` held across it wouldn't
borrow-check), and `get_mut` then removing what it emptied. Keeping a hit on purpose:
`#[cfg_attr(dylint_lib = "hal_lints", expect(<lint>, reason = ".."))]`.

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
