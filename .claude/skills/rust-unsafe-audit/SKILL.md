---
name: rust-unsafe-audit
description: Audit unsafe Rust in Halicarnassus for soundness. Covers unsafe blocks and functions, `unsafe impl Send/Sync`, raw pointers, C and Objective-C FFI, fork/pre_exec, file descriptors, process-global state such as `std::env::set_var`, deserialized native code and allocator glue. Checks every SAFETY argument against what the code actually guarantees. Use when a change adds or touches unsafe code or FFI, when asked to audit unsafe, soundness or UB, or when rust-review finds unsafe in scope.
argument-hint: "[paths… | diff | all]"
---

# Unsafe audit

For each `unsafe` site in scope, the question isn't "is there a SAFETY comment". It's **does
the argument hold for every way safe code can reach this?** (M-UNSOUND: safe code must never
be able to cause UB.)

Target: `$ARGUMENTS` (default: the `unsafe` sites the current diff touches; `all` means every
site the search below finds).

## Find the sites

```sh
grep -rn --include='*.rs' -E '\bunsafe\b|pre_exec|from_raw_fd|set_var|remove_var|static mut|transmute|as \*(const|mut)' src plugins --exclude=bindings.rs --exclude-dir=target
```

For a diff, take the hits on changed lines, plus the unsafe code those lines call or are
called from.

## What to check, by kind of site

- **Raw pointers to borrowed values, and `unsafe impl Send/Sync` around them** (a `&mut` kept
  for a callback, say): can any path use the pointer after the borrow ends, through a callback
  kept after the call returns, a spawn, or a value moved to another thread? Are `&` and
  `&mut` ever live at once? Is `Send`/`Sync` true by construction, or only because of how
  the code happens to be called today, and is the reason written down?
- **fork and `pre_exec`:** everything between fork and exec is async-signal-safe: no
  allocation, locks, formatting, `Drop` of heap values or panics.
- **File descriptors:** each fd is owned exactly once (`from_raw_fd` only on a fresh one),
  never closed while borrowed, and has `CLOEXEC` before another thread can fork. When a call
  takes ownership of an fd (`fdopendir`), it closes it; close it yourself only when that call
  fails.
- **C FFI (libc, system libraries and frameworks):** `extern` signatures match the header,
  callbacks included. Integer casts into FFI types keep sign and width (`pid_t`, `time_t`,
  `c_int`, network byte order). Out-pointers and buffers are valid and big enough. Every
  object is freed or released exactly once, on every path. errno is cleared where a null
  return can mean end or error. Callbacks return first on an error status and never panic.
- **Objective-C (objc2):** method signatures match the selector's types (nullable →
  `Option`/`*mut`, `BOOL` → `Bool`). Main-thread calls hold a `MainThreadMarker`.
  Completion handlers are called exactly once (twice, or released uncalled, aborts), on the
  main thread, and not while a borrow the callback can reach is held. A weak delegate's
  strong reference lives somewhere that outlives it. A copied or created result is adopted
  once and released on every path.
- **Process-global state:** `set_var`/`remove_var` only before any other thread exists. GPUI,
  wasmtime and the logger start threads early. If that can't be shown, pass `env` to each
  `Command` instead.
- **Deserialized native code** (wasmtime `Component::deserialize`): untrusted bytes are UB, so
  only we ever write the file, keyed by engine and config, in a folder plugins can't write,
  and atomically (no truncated file).
- **Allocator and wasm glue:** `dealloc` gets the layout `alloc` got, zero-size layouts are
  handled, and hand-written expansions match upstream wit-bindgen.
- **Edition 2024 rules:** `unsafe extern`, `unsafe` attributes, no references to
  `static mut`, `set_var` is `unsafe`.

## For each site

1. **State the preconditions** of each unsafe operation, from the function's docs: libc man page,
   wasmtime or std docs. List them, not just "must be valid".
2. **Find what guarantees each one.** Point to the code (a type invariant, a check above, an
   ownership transfer), not to a comment or an intention. If the guarantee depends on a caller,
   is the function itself `unsafe`, or can a safe caller break it?
3. **Check the SAFETY comment** says the argument from step 2, one comment per operation
   (`clippy::multiple_unsafe_ops_per_block`). A comment that restates the call ("plain syscalls
   on a descriptor we own") is a finding when the real argument is subtler.
4. **Could it be safe code?** Is there a std or crate API, such as `rustix`, `nix`,
   `std::os::fd`, or `Command`'s own process-group options (`process_group`), that removes the
   unsafe? Only suggest a new dependency when it removes a real risk.

## Tools

- **The lint pass** reports `undocumented_unsafe_blocks` and `multiple_unsafe_ops_per_block`:
  `.claude/skills/rust-lint/scripts/lint.py --paths <files>`.
- **Miri** (`cargo +nightly miri test`, installed) can check pure-Rust unsafe such as the SDK
  allocator glue, if it's pulled out into a host-testable function. It can't execute FFI
  (`fork`, `openpty`, `ioctl`), so that code needs reasoning and its own integration tests.
- **The process tests** run with `cargo test processes` in the host crate. Run them after
  changing anything in that area.

## Report

Use the same format as the `rust-review` skill. Severity for unsafe:

- **must fix:** reachable UB or unsoundness, or a SAFETY argument that doesn't hold.
- **should fix:** an argument that holds but isn't written down, or relies on a non-local
  invariant that isn't enforced.
- **consider:** unsafe that could be safe code.

Say plainly which sites you checked and found sound. "Audited, sound because X" is a result
too.
