#!/usr/bin/env python3
"""Clippy and rustfmt for Halicarnassus, condensed for a code review.

Runs clippy on the host crate (native) and the plugins workspace
(wasm32-wasip2), then reports only what falls on the lines you changed,
grouped by lint. Everything else in the touched files gets a one-line count.

    lint.py                      changes vs main (or uncommitted changes on main)
    lint.py --base <ref>         changes vs <ref>
    lint.py --paths src/ui       everything under these paths
    lint.py --all                the whole repo
    lint.py --tier baseline|review|pedantic   (default: review)
    lint.py --only host|plugins
    lint.py --no-dylint          skip our own lints (lints/, Dylint)

Clippy builds into target/clippy-* so it never fights the app's own builds
for the cargo lock. The first run checks every dependency (a few minutes);
later runs take seconds. In the review and pedantic tiers our own lints run
too, through `cargo dylint` with the nightly lints/ pins (its own target dir,
and its own few minutes the first time).
"""

from __future__ import annotations

import argparse
import collections
import json
import os
import re
import subprocess
import sys
from pathlib import Path

# Lints on top of clippy's defaults that have earned their place in this repo.
# Each says why; lints.md has the longer story and the ones left out.
REVIEW = {
    # Swallowed failures and panics.
    "clippy::let_underscore_must_use": "a discarded Result/must_use value: is ignoring the failure deliberate?",
    "clippy::map_err_ignore": "map_err(|_| ..) throws the original error away",
    "clippy::unwrap_used": "unwrap outside tests: in the host a panic takes the window down, in a plugin it kills the panel",
    "clippy::expect_used": "expect outside tests: fine for real invariants, with a message that says which",
    "clippy::panic": "explicit panic outside tests",
    "clippy::todo": "todo!() left in",
    "clippy::unimplemented": "unimplemented!() left in",
    "clippy::dbg_macro": "dbg!() left in",
    "clippy::string_slice": "byte-index slicing of a str panics mid-character (user text is UTF-8)",
    # Numbers.
    "clippy::cast_possible_truncation": "`as` may truncate (pixel sizes, terminal rows/cols, pids, offsets)",
    "clippy::cast_sign_loss": "`as` turns a negative into a huge unsigned value",
    "clippy::cast_possible_wrap": "`as` may wrap into a negative",
    # Locks and drops.
    "clippy::significant_drop_tightening": "a lock guard lives longer than it's used",
    "clippy::significant_drop_in_scrutinee": "a lock guard lives for the whole match/if-let",
    # Unsafe hygiene.
    "clippy::undocumented_unsafe_blocks": "unsafe block without a `// SAFETY:` comment",
    "clippy::multiple_unsafe_ops_per_block": "one SAFETY comment covering several unsafe operations",
    "clippy::allow_attributes_without_reason": "#[allow] without reason = \"...\"",
    # Shape.
    "clippy::too_many_lines": "a function over 100 lines",
    "clippy::match_same_arms": "match arms with identical bodies",
    "clippy::match_wildcard_for_single_variants": "`_` stands for one variant; new variants will slip through silently",
    "clippy::needless_pass_by_value": "takes ownership but only borrows",
    "clippy::unused_self": "method doesn't use self",
    "clippy::unnecessary_wraps": "always returns Ok/Some",
    "clippy::option_option": "Option<Option<T>>: an enum would say what None and Some(None) mean",
    "clippy::struct_excessive_bools": "a struct of bools that is really a state enum",
    "clippy::fn_params_excessive_bools": "bool parameters: use an enum or two functions",
    "clippy::manual_let_else": "if-let/else that is a let-else",
    "clippy::redundant_clone": "clone of a value that isn't used again",
    "clippy::needless_collect": "collect only to iterate or count again",
    "clippy::format_push_string": "push_str(&format!(..)) allocates twice; use write!",
    "clippy::large_types_passed_by_value": "a large type copied on every call",
    "clippy::rc_buffer": "Rc<String>/Arc<Vec<_>>: Rc<str>/Arc<[T]> saves an indirection",
}

# Our own lints (lints/, a Dylint library): what clippy has no rule for. Performance
# patterns blaze's lints found, GPUI rules ported from Zed, and three of Trail of Bits'
# Dylint examples. Reported on changed lines in the review tier; existing
# hits on cold paths are left alone (lints.md).
OWN = {
    "hash_twice": "a map or set looked up, then changed with the same key: entry, or what insert/remove return, does it once",
    "push_without_reserve": "a Vec made empty, then pushed once per item of a loop of known length: with_capacity or collect",
    "vec_front_ops": "remove(0)/insert(0, ..) on a Vec that outlives the loop: quadratic, use a VecDeque",
    "stdout_lock_in_loop": "print!/println!/stdout() in a loop: lock once, write through a BufWriter",
    "dyn_fn_in_loop": "a dyn Fn parameter called in a for/while loop: vtable call per item, take impl Fn",
    # Ported from Zed's tooling/lints: GPUI rules from AGENTS.md "Performance".
    "blocking_io_on_foreground": "blocking I/O, sleep, join or a process on the main thread (a fn taking App/Context/Window, or render): move it to a background task",
    "notify_in_render": "cx.notify() in render schedules another render every frame",
    "entity_update_in_render": "an entity changed during render: render should only read state",
    "shared_string_from_str_literal": "a SharedString from a literal allocates: SharedString::new_static",
    "owned_string_into_shared": "an owned String made from a literal, then turned into SharedString/Arc<str>: two copies",
    # Ported from Trail of Bits' Dylint examples.
    "non_local_effect_before_unhandled_error": "a dropped Result from a call that changed outside state before failing: handle or report the error",
    "try_io_result": "`?` on an io::Result: the error won't say which file; add the path as context",
    "nonexistent_path_in_comment": "a comment names a file that isn't there (moved or renamed?)",
}

# Off even in the pedantic tier: GPUI conventions make these noise.
NOISE = [
    # GPUI passes `cx: &mut Context<_>` / `&mut App` by convention.
    "clippy::needless_pass_by_ref_mut",
    # GPUI foreground futures are !Send by design.
    "clippy::future_not_send",
]

GENERATED = ("plugins/sdk/src/bindings.rs", "plugins/sdk/gen/")


def sh(args, cwd, env=None, check=True):
    out = subprocess.run(args, cwd=cwd, env=env, capture_output=True, text=True)
    if check and out.returncode != 0:
        sys.exit(f"`{' '.join(args)}` failed:\n{out.stderr.strip()}")
    return out


def repo_root() -> Path:
    out = sh(["git", "rev-parse", "--show-toplevel"], cwd=os.getcwd())
    return Path(out.stdout.strip())


def default_base(root: Path) -> tuple[str, str]:
    branch = sh(["git", "branch", "--show-current"], root).stdout.strip()
    if branch and branch != "main":
        base = sh(["git", "merge-base", "main", "HEAD"], root).stdout.strip()
        return base, f"branch {branch} vs main ({base[:9]})"
    return "HEAD", "uncommitted changes"


def changed_lines(root: Path, base: str) -> dict[str, set[int] | None]:
    """Repo-relative .rs paths to their changed line numbers (None = whole file)."""
    diff = sh(["git", "diff", "-U0", "--no-color", base, "--", "*.rs"], root).stdout
    changed: dict[str, set[int] | None] = {}
    current = None
    for line in diff.splitlines():
        if line.startswith("+++ "):
            path = line[4:]
            current = None if path == "/dev/null" else path.removeprefix("b/")
            if current is not None:
                changed.setdefault(current, set())
        elif line.startswith("@@") and current is not None:
            m = re.search(r"\+(\d+)(?:,(\d+))?", line)
            start, count = int(m.group(1)), int(m.group(2) or 1)
            changed[current].update(range(start, start + max(count, 1)))
    untracked = sh(["git", "ls-files", "--others", "--exclude-standard", "--", "*.rs"], root).stdout
    for path in untracked.split():
        changed[path] = None
    return changed


class Scope:
    def __init__(self, label, files=None, prefixes=None):
        self.label = label
        self.files = files  # {path: set(lines) | None}; None = no restriction
        self.prefixes = prefixes

    def touches(self, path: str) -> bool:
        if self.prefixes is not None:
            return any(path == p or path.startswith(p.rstrip("/") + "/") for p in self.prefixes)
        return self.files is None or path in self.files

    def hits(self, path: str, lo: int, hi: int) -> bool:
        if not self.touches(path):
            return False
        if self.files is None or self.files.get(path) is None:
            return True
        return any(n in self.files[path] for n in range(lo, hi + 1))


def lint_flags(tier: str) -> list[str]:
    flags = []
    if tier in ("review", "pedantic"):
        flags += [f"-W{lint}" for lint in REVIEW]
    if tier == "pedantic":
        flags += ["-Wclippy::pedantic", "-Wclippy::nursery"]
    flags += [f"-A{lint}" for lint in NOISE]
    return flags


def run_clippy(root: Path, name: str, tier: str):
    if name == "host":
        cwd, target_dir = root, root / "target/clippy-host"
        cmd = ["cargo", "clippy", "--all-targets"]
    else:
        cwd, target_dir = root / "plugins", root / "target/clippy-plugins"
        cmd = ["cargo", "clippy", "--workspace", "--all-targets", "--target", "wasm32-wasip2"]
    # Clippy finds the root clippy.toml (banned methods; tests may unwrap, expect and panic)
    # from each crate's folder up, so it needs no CLIPPY_CONF_DIR.
    env = dict(os.environ, CARGO_TARGET_DIR=str(target_dir))
    print(f"[{name}] {' '.join(cmd)} ({tier} tier) …", file=sys.stderr, flush=True)
    cmd += ["--message-format=json", "--", *lint_flags(tier)]
    out = subprocess.run(cmd, cwd=cwd, env=env, capture_output=True, text=True)
    found, errors = parse_messages(out.stdout, cwd, root)
    if out.returncode != 0 and not errors:
        tail = "\n".join(out.stderr.strip().splitlines()[-15:])
        sys.exit(f"[{name}] clippy failed:\n{tail}")
    return found, errors


def run_dylint(root: Path, name: str):
    """Our own lints over one workspace; only their warnings (the nightly's compiler
    warns about other things clippy already covered)."""
    if subprocess.run(["cargo", "dylint", "--version"], capture_output=True).returncode != 0:
        print(f"[{name}] skipping our own lints: `cargo install cargo-dylint dylint-link`", file=sys.stderr)
        return [], []
    cmd = ["cargo", "dylint", "--path", str(root / "lints")]
    if name == "host":
        rest = ["--all-targets"]
    else:
        cmd += ["--manifest-path", str(root / "plugins/Cargo.toml"), "--workspace"]
        rest = ["--all-targets", "--target", "wasm32-wasip2"]
    print(f"[{name}] {' '.join(cmd)} (own lints) …", file=sys.stderr, flush=True)
    cwd = root if name == "host" else root / "plugins"
    out = subprocess.run([*cmd, "--", *rest, "--message-format=json"], cwd=root, capture_output=True, text=True)
    found, errors = parse_messages(out.stdout, cwd, root)
    if out.returncode != 0 and not errors:
        tail = "\n".join(out.stderr.strip().splitlines()[-15:])
        sys.exit(f"[{name}] cargo dylint failed:\n{tail}")
    if errors:
        # Clippy compiled this code, so the pinned nightly is what can't: say so, or the
        # report would read as "nothing in scope".
        _, path, lo, _, _, message = errors[0]
        print(
            f"ERROR [{name}] our own lints didn't run: {len(errors)} compile error(s) under the "
            f"lints/ nightly (first: {path}:{lo} {message}). Move its pin (lints/README.md)."
        )
    return [f for f in found if f[0] in OWN], errors


def parse_messages(stdout: str, cwd: Path, root: Path):
    """Cargo's JSON messages as (code, path, line, end line, column, message), warnings and
    errors apart. Paths are repo-relative; generated files and other crates are left out."""
    found, errors, seen = [], [], set()
    for line in stdout.splitlines():
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        if msg.get("reason") != "compiler-message":
            continue
        d = msg["message"]
        spans = [s for s in d["spans"] if s["is_primary"]]
        if not spans:
            continue
        span = spans[0]
        path = os.path.relpath((cwd / span["file_name"]).resolve(), root)
        if path.startswith(GENERATED) or path.startswith(".."):
            continue
        code = (d.get("code") or {}).get("code") or ""
        key = (code, path, span["line_start"], span["column_start"], d["message"])
        if key in seen:
            continue
        seen.add(key)
        item = (code, path, span["line_start"], span["line_end"], span["column_start"], d["message"])
        if d["level"] == "error":
            errors.append(item)
        elif d["level"] == "warning":
            found.append(item)
    return found, errors


def run_fmt(root: Path, name: str, scope: Scope):
    cwd = root if name == "host" else root / "plugins"
    out = subprocess.run(["cargo", "fmt", "--check"], cwd=cwd, capture_output=True, text=True)
    hunks = collections.defaultdict(list)
    current = None
    for line in out.stdout.splitlines():
        m = re.match(r"Diff in (.+?):(\d+):$", line)
        if m:
            path = os.path.relpath(m.group(1), root)
            current = [path, int(m.group(2)), 0]
            hunks[path].append(current)
        elif current and line.startswith("-"):
            current[2] += 1
    return sorted(
        path
        for path, hs in hunks.items()
        if not path.startswith(GENERATED)
        and any(scope.hits(path, start, start + max(n, 1) - 1) for _, start, n in hs)
    )


def report(title, found, errors, scope, per_lint):
    for code, path, lo, _, col, message in errors:
        print(f"ERROR {path}:{lo}:{col} {code} {message}")
    inside = [f for f in found if scope.hits(f[1], f[2], f[3])]
    around = [f for f in found if not scope.hits(f[1], f[2], f[3]) and scope.touches(f[1])]

    print(f"\n## {title}")
    if not inside:
        print("nothing in scope")
    by_lint = collections.defaultdict(list)
    for f in inside:
        by_lint[f[0] or "rustc"].append(f)
    for lint, items in sorted(by_lint.items(), key=lambda kv: (-len(kv[1]), kv[0])):
        why = REVIEW.get(lint) or OWN.get(lint, "")
        print(f"\n{lint} ({len(items)}){' - ' + why if why else ''}")
        for _, path, lo, _, col, message in sorted(items, key=lambda f: (f[1], f[2]))[:per_lint]:
            print(f"  {path}:{lo}:{col}  {message}")
        if len(items) > per_lint:
            print(f"  … {len(items) - per_lint} more (raise --per-lint)")
    if around and scope.files is not None:
        counts = collections.Counter(f[0] for f in around)
        top = ", ".join(f"{c} {lint.removeprefix('clippy::')}" for lint, c in counts.most_common(6))
        print(f"\n(outside the changed lines but in the same files: {len(around)}: {top})")
    return len(inside), len(errors)


AGENTS_MD_LIMIT = 16 * 1024


def check_agents_md(root: Path):
    """Warn when AGENTS.md outgrows what every provider reads in full.

    Codex reads only the first 32 KiB of it and Antigravity about 24 KB; the rest is dropped
    without a word. Procedures belong in docs/agents/ instead.
    """
    path = root / "AGENTS.md"
    if path.is_file() and (size := path.stat().st_size) > AGENTS_MD_LIMIT:
        print(
            f"warning: AGENTS.md is {size} bytes, over the {AGENTS_MD_LIMIT}-byte limit: "
            "move procedures to docs/agents/ (see the top of AGENTS.md)"
        )


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    where = ap.add_mutually_exclusive_group()
    where.add_argument("--base", help="diff against this ref instead of the default")
    where.add_argument("--paths", nargs="+", help="lint everything under these repo-relative paths")
    where.add_argument("--all", action="store_true", help="the whole repo")
    ap.add_argument("--tier", choices=["baseline", "review", "pedantic"], default="review")
    ap.add_argument("--only", choices=["host", "plugins"])
    ap.add_argument("--per-lint", type=int, default=15, help="locations listed per lint (default 15)")
    ap.add_argument("--no-fmt", action="store_true", help="skip the rustfmt check")
    ap.add_argument("--no-dylint", action="store_true", help="skip our own lints (lints/, Dylint)")
    args = ap.parse_args()

    root = repo_root()
    check_agents_md(root)
    if args.all:
        scope = Scope("whole repo")
    elif args.paths:
        scope = Scope("paths: " + " ".join(args.paths), prefixes=[p.rstrip("/") for p in args.paths])
    else:
        base, label = (args.base, f"changes vs {args.base}") if args.base else default_base(root)
        files = changed_lines(root, base)
        if not files:
            print(f"No Rust changes ({label}). Use --paths or --all to lint existing code.")
            return 0
        scope = Scope(f"{label}: {len(files)} file(s)", files=files)

    workspaces = [args.only] if args.only else ["host", "plugins"]
    if scope.files is not None:
        workspaces = [
            w for w in workspaces
            if any(p.startswith("plugins/") == (w == "plugins") for p in scope.files)
        ]

    print(f"# rust-lint: {scope.label}")
    if scope.files is not None:
        for path, lines in sorted(scope.files.items()):
            print(f"  {path}" + (" (new)" if lines is None else f" ({len(lines)} changed lines)"))

    total_hits = total_errors = 0
    for name in workspaces:
        found, errors = run_clippy(root, name, args.tier)
        hits, errs = report(f"clippy: {name} ({args.tier} tier)", found, errors, scope, args.per_lint)
        total_hits += hits
        total_errors += errs
        if args.tier != "baseline" and not args.no_dylint:
            found, errors = run_dylint(root, name)
            hits, _ = report(f"own lints: {name}", found, [], scope, args.per_lint)
            total_hits += hits
            total_errors += len(errors)
        if not args.no_fmt:
            unformatted = run_fmt(root, name, scope)
            print(f"\n## rustfmt: {name}")
            if unformatted:
                print("rustfmt would change lines in scope in: " + ", ".join(unformatted))
                print("(the repo is rustfmt-clean: run `cargo fmt`, and `cargo fmt --all` in plugins/)")
            else:
                print("clean in scope")

    print(f"\n# {total_errors} error(s), {total_hits} warning(s) in scope")
    return 1 if total_errors else 0


if __name__ == "__main__":
    sys.exit(main())
