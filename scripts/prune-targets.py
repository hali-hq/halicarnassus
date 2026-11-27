#!/usr/bin/env python3
"""Delete cargo build outputs nothing has used for a while.

Cargo never cleans up its target directories. Every dependency bump, toolchain
update or change of flags leaves a new copy of the affected crates beside the
old ones. Across main, its worktrees and the `/tmp` trees used to measure
"before" builds, that adds up to hundreds of gigabytes.

This walks the target directories of every worktree of this repository (both
`target/` and `plugins/target/`) and the cargo target directories under /tmp.
It deletes each compiled unit (`<profile>/build/<crate>/<hash>/`) and
incremental cache (`<profile>/incremental/<crate>-<hash>/`) that no file in
it was read or written for `--days` days. Cargo reads a unit's fingerprint on
every build that uses it, and rustc reads a dependency's rlib on every link,
so the access time says whether a unit is still in use. Something that reads
every file (a recursive grep, a backup) makes stale units look used: that
only keeps more. The cost of a wrong guess is a rebuild, never lost work:
only build outputs are deleted.

A profile directory a cargo build holds the lock on is skipped, and holding
its locks while deleting makes a build that starts meanwhile wait for us.

    scripts/prune-targets.py            # delete units unused for 3 days
    scripts/prune-targets.py -n         # show what would go, delete nothing
    scripts/prune-targets.py --days 1
"""

from __future__ import annotations

import argparse
import contextlib
import fcntl
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

LOCKS = (".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock")


def worktrees(repo: Path) -> list[Path]:
    out = subprocess.run(
        ["git", "-C", str(repo), "worktree", "list", "--porcelain"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    return [Path(line[len("worktree ") :]) for line in out.splitlines() if line.startswith("worktree ")]


def target_dirs(repo: Path) -> list[Path]:
    dirs = []
    for tree in worktrees(repo):
        dirs += [tree / "target", tree / "plugins" / "target"]
    tmp = Path("/private/tmp")
    if tmp.is_dir():
        dirs += [tag.parent for tag in tmp.glob("*/CACHEDIR.TAG")]
        dirs += [tag.parent for tag in tmp.glob("*/*/CACHEDIR.TAG")]
    seen, result = set(), []
    for d in dirs:
        if d.is_dir() and d.resolve() not in seen:
            seen.add(d.resolve())
            result.append(d)
    return result


def profile_dirs(target: Path) -> list[Path]:
    """Directories cargo builds a profile into: they hold its lock files.

    `debug`, `release`, `<triple>/release`, `clippy-host/debug` and so on.
    """
    found = set()
    for root, subdirs, files in os.walk(target):
        depth = len(Path(root).relative_to(target).parts)
        if any(lock in files for lock in LOCKS):
            found.add(Path(root))
            subdirs.clear()
        elif depth >= 3:
            subdirs.clear()
        else:
            # Never descend into a profile's own outputs looking for more.
            subdirs[:] = [s for s in subdirs if s not in ("build", "incremental", "deps", ".fingerprint")]
    return sorted(found)


@contextlib.contextmanager
def locked(profile: Path):
    """Take every cargo lock of `profile` without waiting; yield False if busy."""
    held = []
    try:
        for name in LOCKS:
            path = profile / name
            if not path.exists():
                continue
            fd = os.open(path, os.O_RDWR)
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                os.close(fd)
                yield False
                return
            held.append(fd)
        yield True
    finally:
        for fd in held:
            os.close(fd)


def units(profile: Path):
    build = profile / "build"
    if build.is_dir():
        for crate in build.iterdir():
            if crate.is_dir():
                yield from (unit for unit in crate.iterdir() if unit.is_dir())
    incremental = profile / "incremental"
    if incremental.is_dir():
        yield from (unit for unit in incremental.iterdir() if unit.is_dir())


def stale_size(unit: Path, cutoff: float) -> int | None:
    """The unit's size on disk if nothing in it was touched since `cutoff`."""
    size = 0
    for root, _, files in os.walk(unit):
        for name in files:
            try:
                st = os.lstat(os.path.join(root, name))
            except FileNotFoundError:
                continue
            if max(st.st_atime, st.st_mtime) >= cutoff:
                return None
            size += st.st_blocks * 512
    return size


def human(n: float) -> str:
    for unit in ("B", "K", "M", "G"):
        if n < 1024:
            return f"{n:.1f}{unit}"
        n /= 1024
    return f"{n:.1f}T"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--days", type=float, default=3, help="delete units unused for this many days (default 3)")
    parser.add_argument("-n", "--dry-run", action="store_true", help="report, delete nothing")
    parser.add_argument("-v", "--verbose", action="store_true", help="list every unit deleted")
    args = parser.parse_args()

    repo = Path(__file__).resolve().parent.parent
    cutoff = time.time() - args.days * 86400
    total = 0
    for target in target_dirs(repo):
        freed = 0
        for profile in profile_dirs(target):
            with locked(profile) as ok:
                if not ok:
                    print(f"skipped {profile}: a cargo build is using it")
                    continue
                for unit in units(profile):
                    size = stale_size(unit, cutoff)
                    if size is None:
                        continue
                    if args.verbose:
                        print(f"  {human(size):>7}  {unit}")
                    if not args.dry_run:
                        shutil.rmtree(unit, ignore_errors=True)
                    freed += size
        if freed:
            print(f"{human(freed):>7}  {target}")
        total += freed
    verb = "would free" if args.dry_run else "freed"
    print(f"{verb} {human(total)} (units unused for {args.days:g} days)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
