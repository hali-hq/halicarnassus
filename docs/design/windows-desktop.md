# Windows desktop support

Status: simplified 2026-12-07 to follow AGENTS.md's "Build the simplest thing
that works". An earlier draft, hardened by an adversarial review, had an
authenticated named pipe, ACLs, DPAPI and a restart handshake. Under the
current threat model (only the remote transport is defended) none of that was
asked for, so it's gone.

## Goal

Halicarnassus runs on Windows 11 x86_64: the window, plugins, threads on Claude
Code, Codex and Antigravity, terminals and `hal`. Not Windows on ARM. Linux
desktop comes after and reuses the keys, wording and window-control work.

Left out of the first version: the browser pane (WKWebView only), frosted
glass, serving remote access *from* Windows, skill staging (Antigravity skill
import), code signing, keeping turns alive across a restart.

## Where it stands

- GPUI's pinned rev has a Windows backend (DirectX 11) and `render_to_image`.
- `cargo xwin check --target x86_64-pc-windows-msvc --bins` on the Mac: every
  dependency compiles; our code has 155 errors, mostly in `processes/`,
  `skill_stage.rs`, `remote/server.rs`, `handoff.rs` and the `hal` socket.
- Plugins assume `/` paths, `⌘` in hints, `cmd-` bindings, and POSIX
  launchers (Antigravity, Changes' git scan, `/tmp`).

## The plain version

1. **It builds.** `#[cfg]` gates and stubs for what's Unix-only; stubs return
   "not supported on Windows yet". `scripts/check-windows.sh` (`cargo xwin`)
   and a Windows CI build job.
2. **Processes.** Each spawned process goes in a Job Object with
   kill-on-close, so stopping it (or the app dying) ends its whole tree.
   Agents use pipes; terminals use ConPTY. Turn interrupts already go through
   the provider protocol. Ctrl+C in a terminal writes `\x03`; a stop
   terminates the job.
3. **Programs and shells.** Git for Windows is required (Claude Code needs it
   too); `sh` means its `sh.exe`. Program names are looked up on `PATH` with
   `PATHEXT`, so `codex.cmd` shims work (std's `Command` runs `.cmd` files
   safely). The terminal's default shell is PowerShell. No login-shell PATH
   capture on Windows.
4. **Paths.** The host gives plugins local paths with forward slashes
   (`C:/Users/me/code/app`), which Windows accepts back as they are. Plugin
   path helpers learn that `C:/` is absolute and compare case-insensitively.
   Commands and arguments are never rewritten.
5. **Folders.** Profile in `%LOCALAPPDATA%\<APP_NAME>`; `HOME` reads
   `USERPROFILE`; temp files in `std::env::temp_dir()`.
6. **`hal`.** The same Unix socket protocol over Windows' AF_UNIX sockets, in
   the profile folder (a short path in the temp folder when that's too long).
   No extra checks, as on the Mac (the user's call, 2026-12-07).
7. **Secrets.** The JSON file Linux uses, encrypted with user-scoped DPAPI
   (the user chose this guard, 2026-12-07).
8. **Keys and wording.** The host reads `cmd-` bindings as GPUI's `secondary`
   (Ctrl off the Mac). A `host-os()` host function lets the SDK's key
   formatter write `Ctrl+Shift+P`; the literal `⌘`s move to it. "this Mac" →
   "this computer" (#328).
9. **Window controls.** Minimise, maximise and close drawn by the root with
   GPUI's `WindowControlArea`, so Windows gives snap layouts and resize edges.
10. **Restart.** `hal restart` and updates quit and relaunch. Running turns
    and terminals end and resume from their transcripts; if any are running,
    it says so and asks first.
11. **Shipping.** A zip with both `.exe`s and the prebuilt plugins, and a
    Windows job in `release.yml`. The updater unpacks the new zip beside the
    old one and relaunches.

## Testing

- The Mac: `scripts/check-windows.sh`.
- CI: Windows build and host tests.
- Day to day: a Windows 11 IoT LTSC ARM64 VM under QEMU on the Mac (#501),
  driven over SSH, running x64 builds under emulation.
- Before a release: the user's own Windows PC, with a zip and a short check
  list.

## Stages

| Issue | Stage | Landed |
|---|---|---|
| #501 | A Windows VM on the Mac for agents | `610b29533` |
| #502 | It builds and opens a window | `c2ec715ff` |
| #503 | Folders and `hal` over AF_UNIX | with #502 and #505 |
| #504 | Processes: pipes, jobs, programs, Git's `sh` | `cbdf93a64` |
| #505 | Paths for plugins, DPAPI secrets | `222fd6eb1` |
| #506 | Terminals on ConPTY | `4bed33b9e` |
| #507 | Keys and hints | `c3ef52634` |
| #515, #517 | Window buttons, title row, wording | `b67047e3d`, `ebd96bc6c` |
| #508 | A turn on each provider | `f50e7a3c2` |
| #509 | Restart by relaunch | `ec5167005` |
| #510 | Zip, release job, updater | `6ccd3cb2e`, `dcb4a401e` |
| — | Installer (`Setup.exe`, Velopack), its updates, exe icon | branch `windows-installer-signing-setup` |

Fixes found on the way: full screen (#526), Restart and Reload in a terminal (#527), plain
canonical paths (#533, #534), restart staying behind on the Mac (#536). Left for later: the
browser pane, Windows on ARM, Codex and Antigravity turns checked on a real PC, and the
follow-ups filed as issues (#525, #529, #530, #531, #535, #537, #553).

Each stays a few hundred lines; one that grows past that stops and asks.
