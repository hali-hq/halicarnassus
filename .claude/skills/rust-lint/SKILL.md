---
name: rust-lint
description: Run clippy, our own Dylint lints and rustfmt over Halicarnassus's Rust (the host crate and the wasm32 plugins workspace) and report only what falls on the changed lines, grouped by lint, with a curated set of extra lints that catch swallowed errors, panics, lossy casts, held locks, undocumented unsafe and performance patterns. Use after writing or changing Rust code, when asked to lint or run clippy, before committing or merging Rust changes, or as the mechanical first pass of a Rust review (rust-review runs it).
argument-hint: "[--base <ref> | --paths <path>… | --all] [--tier baseline|review|pedantic]"
allowed-tools: Bash(${CLAUDE_SKILL_DIR}/scripts/lint.py) Bash(${CLAUDE_SKILL_DIR}/scripts/lint.py *)
---

# Rust lint pass

`${CLAUDE_SKILL_DIR}/scripts/lint.py` runs clippy on both workspaces, then our own lints
(`lints/`, through `cargo dylint`), and condenses the result for review:

- **The host** (`Cargo.toml` at the root) is built natively.
- **The plugins** (`plugins/Cargo.toml`) are built for `wasm32-wasip2`.
- Only findings on changed lines are listed, grouped by lint, each with a one-line reason. Other
  findings in the same files get a single count line.
- The generated `plugins/sdk/src/bindings.rs` is skipped.

```sh
${CLAUDE_SKILL_DIR}/scripts/lint.py                     # changes vs main; on main, uncommitted changes
${CLAUDE_SKILL_DIR}/scripts/lint.py --base <ref>        # changes vs a ref
${CLAUDE_SKILL_DIR}/scripts/lint.py --paths src/processes plugins/layouts
${CLAUDE_SKILL_DIR}/scripts/lint.py --all               # the whole repo (long)
  --tier baseline|review|pedantic   # default review; see lints.md
  --only host|plugins  --per-lint N  --no-fmt  --no-dylint
```

It builds into `target/clippy-host` and `target/clippy-plugins`, so it never waits on the cargo
lock of the running app's builds or another thread's. In a fresh checkout or worktree the first
run checks every dependency, GPUI and wasmtime included, which takes a few minutes. Run it in
the background, or with a long timeout. Later runs take well under a minute. Our own lints
check the code again with the nightly `lints/rust-toolchain.toml` pins, in their own target
directory, so their first run takes a few minutes too. They need `cargo-dylint` and
`dylint-link`; without them the script says so and skips them.

## Reading the result

Treat every finding as a lead, not a verdict. For each one in scope:

1. Open the code and decide: **fix it**, **keep it with a reason**, or **it's noise here**.
   [lints.md](lints.md) says, lint by lint, what's real in this codebase and what's an accepted
   idiom (for example `lock().unwrap()`, or `let _ = tx.send(..)` when the receiver may be gone).
2. Fix every finding in the code you wrote or changed. Leave one only for a good reason, such
   as a false positive or an accepted idiom, and keep it as step 3 says. For findings in code
   you didn't touch, see AGENTS.md, "Keep `main` clean".
3. Keeping a lint deliberately means a narrow `#[expect(clippy::x, reason = "...")]` on the item.
   Not `#[allow]`: `expect` warns once it's no longer needed. Never a crate-wide allow. For
   one of our own lints: `#[cfg_attr(dylint_lib = "hal_lints", expect(<lint>, reason = "..."))]`.

An `ERROR` line means the code doesn't compile under clippy. Fix that first; nothing else is
reliable until it does.

## Don't

- **Leave code unformatted.** The repo is rustfmt-clean (`rustfmt.toml` at the root). When the
  script lists files, run `cargo fmt` at the root and `cargo fmt --all` in `plugins/`; for a
  project plugin outside both workspaces, `rustfmt --edition 2024 <file>`. Don't change
  `rustfmt.toml` unless the user asks: a new style reformats every branch in flight.
- **Add lints to the `[lints]` tables, or to the root `clippy.toml`,** unless the user asks.
  The tables hold the performance lints in lints.md, at zero warnings; the review tier's lints
  stay out of them (issue #52). The root `clippy.toml` holds the banned methods
  (`disallowed-methods`) and the test allowances that let the review tier's tests unwrap,
  expect and panic; both workspaces read it.
- **Run `cargo clippy --fix`** over the tree. It touches code outside the change.
- **Install extra cargo tools** (cargo-deny, cargo-udeps, cargo-machete, cargo-audit) without
  asking. lints.md says what each would add.
