---
name: rust-unsafe-audit
description: Audit unsafe Rust in Halicarnassus for soundness. Covers unsafe blocks and functions, `unsafe impl Send/Sync`, raw pointers, libc/objc2 FFI, fork/pre_exec, file descriptors, `std::env::set_var`, wasmtime `Component::deserialize` and the plugin SDK's allocator glue. Checks every SAFETY argument against what the code actually guarantees. Use when a change adds or touches unsafe code or FFI, when asked to audit unsafe, soundness or UB, or when rust-review finds unsafe in scope.
argument-hint: "[paths… | diff]"
---

# Unsafe audit

For each `unsafe` site in scope, the question isn't "is there a SAFETY comment". It's **does
the argument hold for every way safe code can reach this?** (M-UNSOUND: safe code must never
be able to cause UB.)

Target: `$ARGUMENTS` (default: the `unsafe` sites the current diff touches; `all` means every
site below).

## Find the sites

```sh
grep -rn --include='*.rs' -E '\bunsafe\b|pre_exec|from_raw_fd|set_var|remove_var|static mut|transmute|as \*(const|mut)' src plugins --exclude=bindings.rs --exclude-dir=target
```

As of 2026-11-21 these were:

| Site | What it does | What to check |
| --- | --- | --- |
| `src/plugins/runtime.rs`, `AppPtr` with `unsafe impl Send` and the `&*self.app.0` deref | wasmtime needs `Send` store data; the pointer is a `&mut App` that is live only during a plugin call | Can any path reach `app()` outside a call: a host function kept after the call returns, a `spawn`, a callback after the store moves? Is the pointer reset or invalidated after each call? Could wasmtime move the store across threads (async, a parallel-compilation callback)? Is the aliasing sound, with `&App` handed out while the caller holds `&mut App`? |
| `src/plugins/runtime.rs`, `Component::deserialize[_file]` | loads native code from the precompiled cache | Deserializing untrusted bytes is UB. Is the cache file only ever written by us, with the engine and config hash in its key, in a folder a plugin can't write to? What about a truncated or partially written file (atomic rename)? |
| `src/processes/registry.rs`, `pre_exec`, `openpty`, `from_raw_fd`, `fcntl`, `ioctl`, `killpg`, `tcgetpgrp` | PTY processes | Every call between fork and exec is async-signal-safe: no allocation, locks, formatting or `Drop` of heap values. Each fd is owned exactly once, with no double close (`OwnedFd` from a raw fd that something else also owns). `CLOEXEC` is set before any other thread can fork. `killpg` gets the right pgid: a reused pid, or a pgid ≤ 1 (`killpg(0)` signals our own group). Out-pointers are valid and initialized. |
| `src/claude/session.rs`, `std::env::set_var("PATH", …)` | sets the login-shell PATH | Is it really called before *any* other thread exists? GPUI, wasmtime's epoch ticker, a logger or `dx` may already have started threads. If that can't be shown, pass `env` to each `Command` instead. |
| `src/plugins/host_api.rs`, `localtime_r` with `mem::zeroed::<tm>()` | local time offset for plugins | An all-zero `tm` is a valid value (its `tm_zone` pointer is null until `localtime_r` fills it in). `localtime_r` is the thread-safe variant. Check the casts `u64 → time_t` and `tm_gmtoff → i32`. |
| `src/main.rs`, `setApplicationIconImage` | objc2 call | Runs on the main thread (`MainThreadMarker` held); the image outlives the call. |
| `plugins/sdk/src/rt.rs`, `static mut RUN`, `__wasm_call_ctors`, `Cleanup` alloc/dealloc, `unsafe impl Send/Sync for Cleanup` | wasm component runtime glue | Single-threaded wasm makes `static mut` benign, but is it still accessed without a reference to `static mut` (edition 2024 denies those)? Is the layout passed to `dealloc` the same one passed to `alloc`? Zero-size layouts? Is `Send`/`Sync` justified by "wasm32 has no threads", and is that written down? |
| `src/ui/webview.rs` and `src/ui/webview/downloads.rs`: `define_class!` delegates (`#[unsafe(method(…))]`), WebKit getters, completion-handler blocks kept and called later (`FilesReply`, `DialogReply`), `WKDownload.setDelegate`/`cancel` | WebKit pages, open panels, JS dialogs, downloads (added 2026-11-23) | Each `method(…)` signature matches the selector's types (nullable → `Option`/`*mut`, `BOOL` → `Bool`). Each handler is called exactly once (twice, or released uncalled, is an Objective-C exception, which aborts), on the main thread, and outside the `PAGES`/`DOWNLOADS` borrows, since WebKit may call back. Weak delegates outlive nothing: the strong reference is kept in the page or download entry. |
| `src/remote/lan.rs`: `getifaddrs` walk; `dns_sd` (`DNSServiceRegister`, `RefSockFD`, `ProcessResult`, `RefDeallocate`) with `unsafe impl Send` for the service ref (added 2026-11-27) | the Mac's local address; its Bonjour advertisement | The list is freed once, nodes read only while it lives, each `sockaddr` cast by its family. The `extern` signatures match `<dns_sd.h>` (the callback's too); the port is network order. The ref is used by one thread at a time and deallocated exactly once (its `Drop`), never while `ProcessResult` runs; `ProcessResult` is called only when its socket is readable. |
| `src/remote/lan.rs` `Browser`: `DNSServiceCreateConnection` with `Browse`, `Resolve` and `GetAddrInfo` as subordinate refs (`Child`), contexts `Box::into_raw`'d (`Browsing`, `Instance`) (added 2026-11-30) | finding paired computers' local addresses (`src/computers/`) | Every `Child` is dropped before the connection `Ref` (deallocating the connection frees its subordinates). Each context is freed exactly once and only after its queries are gone; no `&mut` to `Browsing` and an `Instance` at once. Callbacks return first on an error (the library calls back every subordinate then; freeing one there is a use-after-free). `report` doesn't panic. |
| `src/computers/network.rs`: `nw_path_monitor_*`, `dispatch_queue_create`/`release`, a `block2` handler, `unsafe impl Send` (added 2026-11-30) | network changes for the remote clients | Each object is released once; the monitor copies the block, so its captures live as long as the monitor; cancel is asynchronous, so the handler may run once after `Drop` (it only sends to a channel) and mustn't panic. |
| `src/computers/secrets.rs` `keychain`: `SecItemCopyMatching`/`Add`/`Update`/`Delete` (objc2-security), `CFRetained::from_raw` of the copied result (added 2026-11-30) | paired computers' keys in the login keychain | The result is adopted once under the Copy rule, after a null check, and released on every path; the extern statics are only read. |
| `src/remote/server.rs` `wait_for` and `src/remote/lan.rs` `wait`: `libc::poll` on a listener (or the daemon's socket) and a `std::io::pipe` (added 2026-11-27) | the accept loop and Bonjour's thread wait without polling, and stop when the pipe closes | The `pollfd`s point at descriptors that outlive the call (the listener and pipe are borrowed for it); `EINTR` retries; a negative fd is ignored by `poll`. |
| `src/skill_stage.rs` (the `hal` CLI): `openat`/`fstatat`/`fstat`/`mkdirat`/`renameat`, `OwnedFd::from_raw_fd`, `fdopendir`/`readdir`/`closedir`, `errno`, `fcntl(F_GETPATH)`, `umask` (added 2026-12-05) | copying skill packages without following links (`hal skills stage`) | Each new descriptor is owned once (`from_raw_fd` only on a fresh one; the fd handed to `fdopendir` closed by `closedir`, or by us when `fdopendir` fails). `d_name` is reached with `addr_of!`, never a reference to the declared array (Darwin entries are shorter). errno is cleared before `readdir` so a null tells end from error. `openat` with `O_CREAT` gets its mode as `c_uint`. `F_GETPATH` gets a `PATH_MAX` buffer. |

New sites are audited the same way. Add them to this table when they land.

## For each site

1. **State the preconditions** of each unsafe operation, from the function's docs: libc man page,
   wasmtime or std docs. List them, not just "must be valid".
2. **Find what guarantees each one.** Point to the code (a type invariant, a check above, an
   ownership transfer), not to a comment or an intention. If the guarantee depends on a caller,
   is the function itself `unsafe`, or can a safe caller break it?
3. **Look for the usual failures:**
   - **Aliasing:** `&mut` and `&` live at once through a raw pointer.
   - **Lifetimes:** a pointer used after the borrow it came from ended.
   - **fds:** a raw fd adopted twice, or closed while borrowed.
   - **`Send`/`Sync` claims:** true today only because of how the code happens to be called.
   - **fork:** anything that allocates or locks between fork and exec.
   - **Integer casts into FFI types:** sign and width (`pid_t`, `time_t`, `c_int`, `u16` window
     sizes).
   - **Panics across FFI or inside `pre_exec`:** these abort, or worse.
   - **Edition 2024 rules:** `unsafe extern`, `unsafe` attributes, no references to
     `static mut`, `set_var` is `unsafe`.
4. **Check the SAFETY comment** says the argument from step 2, one comment per operation
   (`clippy::multiple_unsafe_ops_per_block`). A comment that restates the call ("plain syscalls
   on a descriptor we own") is a finding when the real argument is subtler.
5. **Could it be safe code?** Is there a std or crate API, such as `rustix`, `nix`,
   `std::os::fd`, or `Command`'s own process-group options (`process_group`), that removes the
   unsafe? Only suggest a new dependency when it removes a real risk.

## Tools

- **The lint pass** reports `undocumented_unsafe_blocks` and `multiple_unsafe_ops_per_block`:
  `.claude/skills/rust-lint/scripts/lint.py --paths <files>`.
- **Miri** (`cargo +nightly miri test`, installed) can check pure-Rust unsafe such as the SDK
  allocator glue, if it's pulled out into a host-testable function. It can't execute libc FFI
  (`fork`, `openpty`, `ioctl`), so the process code needs reasoning and its own integration
  tests (`src/processes/registry.rs` has some).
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
