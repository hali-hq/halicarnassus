# Our own lints

Lints clippy has no rule for, as compiler lints with full type information: performance
patterns [blaze](https://github.com/indexable-inc/blaze)'s lints found in this code on
2026-11-30 (clippy's own equivalents are on in the `[lints]` tables of both workspaces
instead), GPUI lints from [Zed](https://github.com/zed-industries/zed), and a few of
Trail of Bits' [Dylint](https://github.com/trailofbits/dylint) examples. See Credits
below for where each ported one came from.

### Our own

| Lint | Flags |
| --- | --- |
| `hash_twice` | a `HashMap`/`HashSet`/`BTreeMap`/`BTreeSet` looked up, then changed with the same key |
| `push_without_reserve` | a `Vec` made empty, then pushed once per item of a loop of known length |
| `vec_front_ops` | `remove(0)`/`insert(0, ..)` on a `Vec` that outlives the loop it's in |
| `stdout_lock_in_loop` | `print!`, `println!` or `io::stdout()` in a loop |
| `dyn_fn_in_loop` | a `dyn Fn` parameter called in a `for` or `while` loop |

### From Zed

| Lint | Flags |
| --- | --- |
| `blocking_io_on_foreground` | a blocking call (`std::fs`, `Path::exists`/`metadata`/.., `File::sync_all`/`sync_data`, `thread::sleep`, `JoinHandle::join`, `process::Command`, `std::net`, `Condvar`/`Barrier` waits, channel `recv`) in a function that takes `&App`, `&mut App`, `Context<T>` or `Window`, or in `Render::render`/`RenderOnce::render`; not inside a closure. Unlike Zed's, not `Mutex::lock` or `RwLock::read`/`write`: brief locks on statics are normal here |
| `notify_in_render` | `cx.notify()` directly in `Render::render` |
| `entity_update_in_render` | `Entity::update`/`WeakEntity::update` returning `()` directly in `render` |
| `shared_string_from_str_literal` | `SharedString::from("..")`, `SharedString::new("..")` or `"..".into()` where `SharedString::new_static` would do |
| `owned_string_into_shared` | `String::from("..").into()` / `"..".to_string().into()` into `SharedString`, `Arc<str>`, `Rc<str>` or `Cow<str>` |

### From Trail of Bits' Dylint examples

| Lint | Flags |
| --- | --- |
| `non_local_effect_before_unhandled_error` | a `Result` whose error is dropped (not returned, unwrapped, passed on, checked with `is_ok`/`is_err`/`matches!`, or taken out by an `Err(e)` arm; `Err(_) => {}` and an `if let Ok` without `else` drop it), from a function of this crate that changes state it doesn't own (writes through `&mut`, calls with one) before returning the error |
| `try_io_result` | `?` on an `io::Result` in a function that doesn't return one, so the error loses which file or path failed |
| `nonexistent_path_in_comment` | a path in a comment (two or more `/`; starting `./` or `../`, or naming a file with an extension) found neither beside the file nor under the workspace or repository root |

Each lint's doc comment in `src/` says what it leaves out on purpose (the cases where
one lookup can't do the job, a vector made fresh each iteration, retry loops, a call
inside a closure that may run on another thread). All but
`blocking_io_on_foreground`, the two render lints and `nonexistent_path_in_comment`
leave test code alone. The ported lints' changes from upstream are listed at the top of
each file.

## Running them

The rust-lint skill's `lint.py` runs them in its review tier and reports them on the
lines a branch changes. By hand:

```sh
cargo dylint --path lints -- --all-targets                     # the host
cargo dylint --path lints --manifest-path plugins/Cargo.toml --workspace \
  -- --all-targets --target wasm32-wasip2                       # the plugins
```

That needs `cargo install cargo-dylint dylint-link`, and rustup installs the nightly
from `rust-toolchain.toml` (with `rustc-dev`) the first time. Dylint checks the code
with that nightly in its own target directory, so the first run builds every
dependency again.

Existing hits on cold paths are left alone: fix them in code you're changing anyway.
To keep one on purpose, say why at the site:

```rust
#[cfg_attr(dylint_lib = "hal_lints", expect(hash_twice, reason = "the lookup avoids a clone"))]
```

`nonexistent_path_in_comment` is the exception: it reads every comment once for the
whole crate and reports at crate level, so an `expect` at the site doesn't silence it.
Fix the comment instead (name the file from the repository's root, or drop the slashes).

## Changing them

`cargo test` in this folder runs the UI tests in `ui/`: each `.rs` file is compiled
with the lints and its output compared with the `.stderr` beside it. The failure
output names where the new output was saved; read it, then copy it over the
`.stderr` file. The GPUI lints' tests compile against small stand-ins for `gpui` and
`gpui_shared_string` in `test_fixture/` (the lints know GPUI's types by crate and
type name), which the test builds first.

Lints link against the compiler's own crates, so the nightly in `rust-toolchain.toml`
and the `clippy_utils` commit in `Cargo.toml` move together. Take both from Dylint's
`examples/general` (its CI tests that pair), and keep the nightly at or after the
Rust version our crates require (`rust-version` in `Cargo.toml`).

`non_local_effect_before_unhandled_error` reads `work_limit` (default 500000) from a
`[non_local_effect_before_unhandled_error]` table in `dylint.toml`, as it does upstream.

## Credits

- The GPUI lints and `test_fixture/` are ported from Zed's `tooling/lints` (commit
  `ca2b5741bc838ba14553e7e212aff01742c855a1`), Copyright 2022 - 2025 Zed Industries,
  Inc., under the Apache License 2.0: `third_party/zed-LICENSE-APACHE`.
  `shared_string_from_str_literal` lived in their `lib.rs`. We left out their
  `map_lookup_then_insert` (`hash_twice` covers it) and `async_block_without_await`.
- `non_local_effect_before_unhandled_error`, `try_io_result` and
  `nonexistent_path_in_comment` are ported from Trail of Bits' Dylint examples (commit
  `98e6dcd89af4811246a4952d122cfc1f879e9a06`), Copyright (c) 2021-2022 Trail of Bits,
  under Apache-2.0 OR MIT: `third_party/dylint-LICENSE-APACHE`,
  `third_party/dylint-LICENSE-MIT`. `util::match_def_path` comes from their
  `dylint_internal`.

Each ported file starts with a comment naming its source and what we changed.
