# Our own lints

Performance patterns clippy has no rule for, as compiler lints with full type
information. [blaze](https://github.com/indexable-inc/blaze)'s lints found them in this
code on 2026-11-30; clippy's own equivalents are on in the `[lints]` tables of both
workspaces instead.

| Lint | Flags |
| --- | --- |
| `hash_twice` | a `HashMap`/`HashSet`/`BTreeMap`/`BTreeSet` looked up, then changed with the same key |
| `push_without_reserve` | a `Vec` made empty, then pushed once per item of a loop of known length |
| `vec_front_ops` | `remove(0)`/`insert(0, ..)` on a `Vec` that outlives the loop it's in |
| `stdout_lock_in_loop` | `print!`, `println!` or `io::stdout()` in a loop |
| `dyn_fn_in_loop` | a `dyn Fn` parameter called in a `for` or `while` loop |

Each lint's doc comment in `src/` says what it leaves out on purpose (the cases where
one lookup can't do the job, a vector made fresh each iteration, retry loops).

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

## Changing them

`cargo test` in this folder runs the UI tests in `ui/`: each `.rs` file is compiled
with the lints and its output compared with the `.stderr` beside it. The failure
output names where the new output was saved; read it, then copy it over the
`.stderr` file.

Lints link against the compiler's own crates, so the nightly in `rust-toolchain.toml`
and the `clippy_utils` commit in `Cargo.toml` move together. Take both from Dylint's
`examples/general` (its CI tests that pair), and keep the nightly at or after the
Rust version our crates require (`rust-version` in `Cargo.toml`).
