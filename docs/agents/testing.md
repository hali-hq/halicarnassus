# Test instances, emulators and the phone

Read this before you launch a test instance of the app, an emulator or a phone build.
`AGENTS.md` ("Testing changes") has the rules that apply every time.

## When to launch one

Only when a change can't be checked another way: unit tests first, and for plugin-only work,
tests and `hal build <id>`. Host changes are tested on a separate instance before they're
merged.

## Launching

- **Use the worktree's own build.** `./target/debug/halicarnassus` in a worktree loads that
  worktree's `plugins/`, so it's how you try a branch's plugins too. The installed app (and
  `hal build`) builds from the main checkout. Don't copy wasm or sources into a data dir, and
  don't merge just to test.
- **Give it its own data dir and keep it behind the user's work:**

  ```sh
  HAL_DATA_DIR=/tmp/<name> HAL_BACKGROUND=1 HAL_SKIP_ONBOARDING=1 HAL_EXIT_AFTER=1800 \
    ./target/debug/halicarnassus /tmp/<name>/project
  ```

  - `HAL_BACKGROUND=1` opens the window behind every other window, and it never takes the
    keyboard. `hal screenshot`, `hal ui`, `click`, `keys` and `mouse` still work on it.
    Never open one in front (`HAL_FLOAT`, a plain launch) unless the user agrees.
  - `HAL_SKIP_ONBOARDING=1` skips the welcome screen. A folder passed as the argument opens as
    a project with a thread, so the composer is up.
  - `HAL_GRANT_ALL=1` skips capability prompts.
  - `HAL_EXIT_AFTER=<seconds>` makes one you forget quit on its own.
  - The other `HAL_*` test hooks are documented at the top of `src/dev.rs`;
    `HAL_RESTART_AT` tests restarting in place.
- **Start it as a background command** with its output in a log, and wait until `whoami`
  answers on its data dir (not until a socket file appears).
- **Reach it with the CLI,** `HAL_DATA_DIR=/tmp/<name> "$HAL_CLI" …` in a shell. The `hal`
  tool only reaches the app you run in; `HAL_DATA_DIR` wins over the `HAL_SOCKET` your thread
  inherits from it.
- **Don't hand-write** plugin data, `index.json` or sqlite rows to set one up.

## Seeding real conversations

Clone the database and its WAL together into a fresh folder, then check the copy:

```sh
cp -c <data>/conversations.sqlite <data>/conversations.sqlite-wal /tmp/<name>/
sqlite3 /tmp/<name>/conversations.sqlite 'pragma quick_check'
```

The running app keeps the file locked, so `sqlite3 ".backup"` fails with "database is locked".
Screenshots for issues and the user still come from demo data, never the user's threads.

## Shutting down

- Shut down every instance you started before you report back, and stop the old one before
  relaunching after a rebuild: a leftover instance on the same data dir keeps the socket, so
  `hal` keeps talking to the old build.
- Get its pid from `HAL_DATA_DIR=/tmp/<name> "$HAL_CLI" whoami` (check that the app path and
  data dir are yours), then `kill <pid>`. Or note `$!` when you launch it.
- Don't `pkill -f` on the worktree path: the command line is only
  `./target/debug/halicarnassus`, so the pattern matches nothing and the instance lives on.
- Kill only instances you started; other threads' test copies aren't yours to stop.
- Remove the data dirs, target dirs and copies you made.

## Two paired test instances

For a change that crosses the link between two computers. **Pairing test instances needs the
user's OK each time:** the pairing commands of `hal` refuse a call from an agent's thread, and
going around that (running them without `HAL_THREAD`) is the user's decision, not yours. Ask
first, with `AskUserQuestion`. Loopback only, demo data only. Never pair with the real data
dir, the user's app, their computers or their phone. Every pairing command names its
`HAL_DATA_DIR=/tmp/<name>` on its own line.

1. Start B without a window, with a TCP port:
   `HAL_DATA_DIR=/tmp/<b> HAL_REMOTE_TCP=47791 HAL_SECRETS_FILE=1 HAL_SKIP_ONBOARDING=1
   HAL_GRANT_ALL=1 HAL_EXIT_AFTER=5400 ./target/debug/halicarnassus --headless /tmp/<b>/demo-app`
2. Start A in the background:
   `HAL_DATA_DIR=/tmp/<a> HAL_BACKGROUND=1 HAL_DEV_COMPUTERS=1 HAL_SECRETS_FILE=1
   HAL_SKIP_ONBOARDING=1 HAL_GRANT_ALL=1 HAL_EXIT_AFTER=5400 ./target/debug/halicarnassus
   /tmp/<a>/project`
3. On B (the `hal` CLI with B's `HAL_DATA_DIR`): `hal remote on`, then `hal remote
   pair-offer`, which writes a link file.
4. On A: `hal computers add <link file>`. Compare the digits both sides show.
5. On B: `hal remote pair-wait`, then `hal remote pair-answer <id> allow`.
6. On A: `hal computers confirm <id> "<the digits, with the space>" yes`.
7. Give B a demo name ("Demo server"). The pairing stays across a restart of either instance.
8. After the trial, shut both instances down and remove both data dirs.

What it can't drive: `hal focus` doesn't reach an input in a mounted remote view, and a mouse
click in a background instance doesn't move the keyboard there. Check typed input on a local
view of the same plugin, and the remote side through `hal`.

## An Android emulator paired with a test instance

For a change to what a phone shows. The same rule as above: the user's OK each time, loopback
and demo data only, and adb only ever on the emulator (`ANDROID_SERIAL=emulator-<port>`), never
on the user's phone. `mobile/android/README.md` has the emulator itself.

1. Start the test instance with `HAL_REMOTE_TCP=<port> HAL_REMOTE_LINK_HOST=10.0.2.2` next to
   the usual variables: the emulator reaches the Mac's loopback as `10.0.2.2`.
2. `hal run hal.remote/pair` on that data dir. It turns remote access on too (`hal remote on`
   refuses on an instance with a window).
3. Take the link from `hal log` (the line with `test pairing link`) and type it into the
   app's paste field with adb.
4. Compare the digits, tap "Codes match" on the emulator, then on the instance:
   `hal click pair-allow:<id> hal.remote`.

A read-only emulator loses its pairing when it restarts. The iOS simulator takes the same link
with `lan=127.0.0.1:<port>`, but only a UI test can type it there.

## Flaky tests

Find the race first, then make it happen on purpose (a delay or a held reply in the code or
the fake host for a while), and show the old test failing and the fixed one passing with it.
That takes minutes. Load runs come after, at moderate load only (a few CPU hogs, or two or three
parallel test processes): at extreme load unrelated steps fail and prove nothing. Rerun only
the affected test classes, not the whole suite. (On 2026-12-10 #629 took two hours of load runs;
the forced repro showed the bug and the fix in 12 minutes.)

## The app you run in

`hal whoami` says which instance you're talking to and, on its `host:` line, whether the host
is behind its source tree. Plugin changes need no restart: `hal build <id>` rebuilds the
plugin from the tree the app runs from (the main checkout, for the installed app) and
hot-swaps it. A host change goes live with `scripts/install.sh` after a merge, or
`scripts/bundle.sh` then `hal restart`; every conversation and terminal keeps running.

## The user's phone

Always run `mobile/android/install-phone.sh`, outside the sandbox. It builds the debug APK,
finds the phone over wireless debugging, installs it and opens the app. Don't call adb on the
phone yourself: the default adb server can't reach it ("No route to host"). `--find` only
checks that the phone is reachable, and an `ip:port` argument skips the search. If it finds no
phone, ask the user to turn on Wireless debugging.
