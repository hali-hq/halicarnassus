#!/usr/bin/env python3
"""Move the repo's `.tasks/` tracker to GitHub Issues, once.

Stage 2 of docs/design/tasks-to-github-issues.md. Four modes, run in order:

    inventory  list every task in the main checkout's .tasks/, report anything
               dirty, untracked or branch-only in every worktree and local
               branch, read the Tasks plugin's claims, and write a manifest
               (T-id -> file hash).
    dry-run    render every issue as it would be sent to a folder, with an
               index, and run the private-terms check over every field.
    import     create the issues through the GitHub PR plugin's issue service
               (`hal call github-pr issue-...`), then labels, close states,
               blocked-by edges and claims. Refuses if .tasks/ changed since
               the manifest. Safe to interrupt and run again.
    verify     read GitHub back and check it matches the manifest exactly,
               then write docs/tasks-to-issues.md (T-id -> issue).

Every write goes through `hal call github-pr`, so the pinned repository
(`hal.issues-repo` of the checkout given with --checkout), the private-terms
check and operation ids apply. Reads (finding issues by their marker,
verifying) use `gh api` directly: they change nothing.

Python 3 standard library only.
"""

from __future__ import annotations

import argparse
import datetime
import fcntl
import hashlib
import json
import os
import re
import subprocess
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path

HAL_DEFAULT = "/Applications/Halicarnassium.app/Contents/MacOS/hal"
SOURCE_REPO = "hali-hq/halicarnassus"
TITLE_LIMIT = 256
BODY_LIMIT = 65536
# The service appends `\n\n<!-- hal-op: <id> -->` (an id is at most 64).
MARKER_ROOM = 90
MARKER_RE = re.compile(r"\AMigrated from (T-[a-z0-9]{4}) \(created ")
TASK_FILE_RE = re.compile(r"\AT-[a-z0-9]{4}\.json\Z")
IMAGE_EXT = {".png", ".jpg", ".jpeg", ".gif", ".webp"}

PRIORITY = {1: "urgent", 2: "high", 3: "medium", 4: "low"}
SIZES = ("xs", "s", "m", "l", "xl")
BACKLOG = "backlog"
IN_PROGRESS = "in progress"
# Colours for the labels the import makes (existing ones are left alone).
COLOURS = {
    "priority: urgent": "b60205",
    "priority: high": "d93f0b",
    "priority: medium": "fbca04",
    "priority: low": "0e8a16",
    "size: xs": "e4f0fb",
    "size: s": "c5def5",
    "size: m": "9cc3ec",
    "size: l": "5d9ad9",
    "size: xl": "1d5fa8",
    BACKLOG: "ededed",
    IN_PROGRESS: "1d76db",
}
OTHER_COLOUR = "bfdadc"


class Stop(Exception):
    """The run stops here; the message says why and what to do."""


# ---- Tasks and how they become issues ---------------------------------------------------


@dataclass
class Spec:
    """One issue as it will be sent."""

    tid: str
    created: int
    title: str
    body: str
    labels: list[str]
    state: str  # "open" or "closed"
    reason: str | None  # "completed", "not_planned" or None
    blocked_by: list[str]  # T-ids
    claim: dict | None
    attachments: list[str] = field(default_factory=list)  # URLs
    notes: list[str] = field(default_factory=list)


def date(secs: int) -> str:
    return datetime.datetime.fromtimestamp(secs, datetime.timezone.utc).strftime("%Y-%m-%d")


# ---- Keeping posted text inside the repo -------------------------------------------------
#
# Hal's own syntax looks like GitHub's in places: `@thread` would notify a
# real account, `owner/repo#N` (or a link to another repo's issue) puts a
# "mentioned this" event on someone else's issue, and a bare `#N` links to
# whichever new issue gets that number. Outside code, each is wrapped in
# backticks, which GitHub leaves alone and which still reads as written.

ISSUE_URL_RE = re.compile(
    r"https?://(?:www\.)?github\.com/([\w.-]+/[\w.-]+)/(?:issues|pull|pulls|discussions)/\d+",
    re.I,
)
# GitHub finds mentions and references in the rendered text, so emphasis
# (`_@bob_`, `_#1_`) and punctuation (`x.@bob`, `npm/@bob`) don't stop them:
# the lookarounds only spare what's glued to a letter or digit (`a@b.com`,
# `foo#3`, `#8B6B3D`).
REFERENCE_RE = re.compile(
    r"(?P<mdlink>\[(?P<text>[^\]\n]*)\]\((?P<href>https?://(?:www\.)?github\.com/[^\s)]+)\))"
    r"|(?P<url>https?://(?:www\.)?github\.com/[^\s)<>\]`]+)"
    r"|(?P<xref>(?<![A-Za-z0-9.@/-])[A-Za-z0-9][\w.-]*/[\w.-]+#\d+(?![A-Za-z0-9]))"
    r"|(?P<gh>(?<![A-Za-z0-9-])GH-\d+(?![A-Za-z0-9]))"
    r"|(?P<mention>(?<![A-Za-z0-9`@])@[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?"
    r"(?:/[A-Za-z0-9][\w.-]*)?)"
    r"|(?P<num>(?<![A-Za-z0-9&/#`])#\d+(?![A-Za-z0-9]))",
    re.I,
)
FENCE_RE = re.compile(r"^ {0,3}(`{3,}|~{3,})")
# Lines that start a new block (a list item, a quote) or are one (a
# heading): a code span never runs across them.
BLOCK_START_RE = re.compile(r"^\s*(?:[-*+]|\d{1,9}[.)])(?:\s|$)|^\s*>")
HEADING_RE = re.compile(r"^ {0,3}#{1,6}(?:\s|$)")
# A code span: a run of backticks to the next run of the same length, which
# may be on a later line of the same paragraph.
CODE_SPAN_RE = re.compile(r"(?<!`)(`+)(?!`).+?(?<!`)\1(?!`)", re.S)


def outside_issue(url: str, own: str = SOURCE_REPO) -> bool:
    """A link to an issue, pull request or discussion of another repository."""
    m = ISSUE_URL_RE.match(url)
    return bool(m) and m.group(1).lower() != own.lower()


KINDS = ("mdlink", "url", "xref", "gh", "mention", "num")


def neutralize_prose(text: str, kinds: list[str]) -> str:
    def fix(m: re.Match) -> str:
        kind = next(k for k in KINDS if m.group(k))
        if kind == "mdlink":
            if not outside_issue(m.group("href")):
                # The link stays; what it says is prose like any other.
                inner = neutralize_prose(m.group("text"), kinds)
                return f"[{inner}]({m.group('href')})"
            kinds.append(kind)
            return f"{neutralize_prose(m.group('text'), kinds)} (`{m.group('href')}`)"
        if kind == "url" and not outside_issue(m.group("url")):
            return m.group(0)
        kinds.append(kind)
        return f"`{m.group(0)}`"

    return REFERENCE_RE.sub(fix, text)


def neutralize_paragraph(text: str, kinds: list[str]) -> str:
    pieces, last = [], 0
    for span in CODE_SPAN_RE.finditer(text):
        pieces += [neutralize_prose(text[last : span.start()], kinds), span.group(0)]
        last = span.end()
    return "".join(pieces) + neutralize_prose(text[last:], kinds)


def neutralize(text: str, kinds: list[str] | None = None) -> tuple[str, int]:
    """`text` with mentions and references outside code put in backticks,
    and how many there were (their kinds go on `kinds`). Fenced blocks and
    code spans (which can run across the lines of a paragraph) are left
    alone."""
    kinds = [] if kinds is None else kinds
    before = len(kinds)
    out: list[str] = []
    para: list[str] = []

    def flush() -> None:
        if para:
            out.append(neutralize_paragraph("\n".join(para), kinds))
            para.clear()

    fence: str | None = None
    for line in text.split("\n"):
        m = FENCE_RE.match(line)
        if fence is not None:
            if m and m.group(1)[0] == fence[0] and len(m.group(1)) >= len(fence):
                fence = None
            out.append(line)
        elif m:
            flush()
            fence = m.group(1)
            out.append(line)
        elif not line.strip():
            flush()
            out.append(line)
        elif HEADING_RE.match(line):
            flush()
            para.append(line)
            flush()
        else:
            if BLOCK_START_RE.match(line):
                flush()
            para.append(line)
    flush()
    return "\n".join(out), len(kinds) - before


def author(comment: dict, maintainer: str) -> str:
    """Who wrote a comment: an agent when a thread did, never its title."""
    by = str(comment.get("by", "")).strip()
    if "thread" in comment or by.startswith("thread:"):
        return "an agent"
    if by in ("", "you"):
        return maintainer
    return by


def attachment_url(repo: str, sha: str, path: str) -> str:
    return f"https://github.com/{repo}/blob/{sha}/.tasks/{path}"


def attachment_md(repo: str, sha: str, path: str) -> tuple[str, str]:
    url = attachment_url(repo, sha, path)
    name = path.rsplit("/", 1)[-1]
    if Path(name).suffix.lower() in IMAGE_EXT:
        return f"![{name}]({url}?raw=true)", url
    return f"[{name}]({url})", url


def render_body(task: dict, maintainer: str, repo: str, sha: str) -> tuple[str, list[str]]:
    """The issue body (trimmed, as the service sends it) and its attachment URLs."""
    parts = [f"Migrated from {task['id']} (created {date(task['created'])})"]
    description = neutralize(str(task.get("description") or "").strip())[0]
    if description:
        parts.append(description)
    urls: list[str] = []
    comments = task.get("comments") or []
    if comments:
        history = ["## History"]
        for c in comments:
            entry = [f"**{date(int(c['at']))}, {author(c, maintainer)}:**"]
            text = neutralize(str(c.get("text") or "").strip())[0]
            if text:
                entry.append(text)
            files = c.get("files") or []
            if files:
                links = []
                for f in files:
                    md, url = attachment_md(repo, sha, f)
                    links.append(md)
                    urls.append(url)
                entry.append("\n".join(links))
            history.append("\n\n".join(entry))
        parts.append("\n\n".join(history))
    return "\n\n".join(parts).strip(), urls


def labels_for(task: dict, claimed: bool) -> list[str]:
    out: list[str] = []
    for label in task.get("labels") or []:
        label = str(label).strip()
        if label and not any(label.lower() == x.lower() for x in out):
            out.append(label)
    p = PRIORITY.get(int(task.get("priority") or 0))
    if p:
        out.append(f"priority: {p}")
    size = task.get("size")
    if size in SIZES:
        out.append(f"size: {size}")
    if task["status"] == BACKLOG:
        out.append(BACKLOG)
    if claimed:
        out.append(IN_PROGRESS)
    return out


def build_specs(
    tasks: dict[str, dict], claims: dict, maintainer: str, repo: str, sha: str
) -> list[Spec]:
    """Every task as an issue, in creation order (oldest first, then by id)."""
    specs = []
    # GitHub's labels ignore case: one spelling each, the first one used.
    spelling: dict[str, str] = {}
    for tid, task in sorted(tasks.items(), key=lambda kv: (int(kv[1]["created"]), kv[0])):
        status = task["status"]
        state, reason = "open", None
        if status == "done":
            state, reason = "closed", "completed"
        elif status == "canceled":
            state, reason = "closed", "not_planned"
        claim = claims.get(tid) if state == "open" else None
        body, urls = render_body(task, maintainer, repo, sha)
        spec = Spec(
            tid=tid,
            created=int(task["created"]),
            title=neutralize(str(task["title"]).strip())[0],
            body=body,
            labels=[spelling.setdefault(x.lower(), x) for x in labels_for(task, claim is not None)],
            state=state,
            reason=reason,
            blocked_by=[b for b in task.get("blocked-by") or []],
            claim=claim,
            attachments=urls,
        )
        if status == "in-progress" and claim is None:
            spec.notes.append("status in-progress without a claim: imported as open")
        if claims.get(tid) and state == "closed":
            spec.notes.append(f"claimed but {status}: imported closed, no claim")
        specs.append(spec)
    return specs


def limits(spec: Spec) -> list[str]:
    out = []
    if len(spec.title) > TITLE_LIMIT:
        out.append(f"title is {len(spec.title)} characters (limit {TITLE_LIMIT})")
    if not spec.title:
        out.append("title is empty")
    if len(spec.body) + MARKER_ROOM > BODY_LIMIT:
        out.append(f"body is {len(spec.body)} characters (limit {BODY_LIMIT} with the marker)")
    return out


# ---- Git and files ------------------------------------------------------------------------


def git(repo: Path, *args: str, check: bool = True) -> str:
    r = subprocess.run(["git", "-C", str(repo), *args], capture_output=True, text=True)
    if check and r.returncode != 0:
        raise Stop(f"git {' '.join(args)} failed in {repo}: {r.stderr.strip()}")
    return r.stdout


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def task_files(tasks_repo: Path) -> dict[str, Path]:
    d = tasks_repo / ".tasks"
    if not d.is_dir():
        raise Stop(f"{d} isn't a folder.")
    return {p.stem: p for p in sorted(d.iterdir()) if TASK_FILE_RE.match(p.name)}


def load_tasks(tasks_repo: Path, manifest: dict, only: set[str] | None = None) -> dict[str, dict]:
    """The manifest's tasks, refusing if any file changed, appeared or went."""
    files = task_files(tasks_repo)
    want = manifest["tasks"]
    changed = sorted(
        set(files) ^ set(want) | {t for t in set(files) & set(want) if sha256(files[t]) != want[t]}
    )
    if changed:
        shown = ", ".join(changed[:10]) + (" …" if len(changed) > 10 else "")
        raise Stop(
            f".tasks/ changed since the manifest was taken ({len(changed)} files: {shown}). "
            "Take a new inventory."
        )
    out = {}
    for tid in want:
        if only is not None and tid not in only:
            continue
        task = json.loads(files[tid].read_bytes())
        if task.get("id") != tid:
            raise Stop(f"{files[tid]} says its id is {task.get('id')!r}.")
        out[tid] = task
    if only is not None and set(only) - set(out):
        raise Stop(f"Not in the manifest: {', '.join(sorted(set(only) - set(out)))}")
    return out


def maintainer_name(tasks_repo: Path) -> str:
    name = git(tasks_repo, "config", "user.name", check=False).strip()
    if not name:
        raise Stop("git user.name isn't set: it names the maintainer in old comments.")
    return name


def pinned_commit(tasks_repo: Path, sha: str | None) -> str:
    """The commit attachment links point at: given, or origin/main's tip."""
    if sha is None:
        git(tasks_repo, "fetch", "--quiet", "origin", "main")
        sha = git(tasks_repo, "rev-parse", "origin/main").strip()
    else:
        sha = git(tasks_repo, "rev-parse", "--verify", f"{sha}^{{commit}}").strip()
    r = subprocess.run(
        ["git", "-C", str(tasks_repo), "merge-base", "--is-ancestor", sha, "origin/main"],
        capture_output=True,
    )
    if r.returncode != 0:
        raise Stop(f"{sha} isn't on origin/main, so attachment links to it may not resolve.")
    return sha


def check_attachments(tasks_repo: Path, sha: str, specs: list[Spec], repo: str) -> list[str]:
    """Attachments missing at the pinned commit, locally and on GitHub."""
    missing = []
    gh_ok = gh(["api", f"repos/{repo}/commits/{sha}", "--jq", ".sha"], check=False)
    if gh_ok.strip() != sha:
        missing.append(f"commit {sha} isn't on GitHub ({repo})")
    prefix = f"https://github.com/{repo}/blob/{sha}/"
    for spec in specs:
        for url in spec.attachments:
            path = url[len(prefix) :]
            r = subprocess.run(
                ["git", "-C", str(tasks_repo), "cat-file", "-e", f"{sha}:{path}"],
                capture_output=True,
            )
            if r.returncode != 0:
                missing.append(f"{spec.tid}: {path} isn't in {sha}")
    return missing


# ---- Inventory ----------------------------------------------------------------------------


def hal_cmd(args: argparse.Namespace) -> str:
    return args.hal or os.environ.get("HAL_CLI") or HAL_DEFAULT


def read_claims(hal: str, tasks_repo: Path) -> dict:
    r = subprocess.run(
        # --project: the Tasks plugin reads the calling thread's project, not the cwd.
        [hal, "call", "tasks", "list", "--all", "--json", "--project", str(tasks_repo)],
        cwd=tasks_repo,
        capture_output=True,
        text=True,
    )
    if r.returncode != 0:
        raise Stop(f"Couldn't read the Tasks plugin's claims: {(r.stderr or r.stdout).strip()}")
    data = json.loads(r.stdout)
    if data.get("errors"):
        raise Stop(f"The Tasks plugin couldn't read some issue files: {data['errors']}")
    claims = {}
    for issue in data["issues"]:
        c = issue.get("claim")
        if c:
            claims[issue["id"]] = {
                "thread": c["thread"],
                "at": c["at"],
                "finished": bool(c.get("finished")),
            }
    return claims


def porcelain(repo: Path) -> list[str]:
    out = git(repo, "status", "--porcelain=v1", "--untracked-files=all", "--", ".tasks")
    return [line for line in out.splitlines() if line.strip()]


def inventory(args: argparse.Namespace) -> int:
    repo = Path(args.tasks_repo).resolve()
    branch = git(repo, "rev-parse", "--abbrev-ref", "HEAD").strip()
    if branch != "main":
        raise Stop(f"{repo} is on {branch}, not main: run the inventory on the main checkout.")
    head = git(repo, "rev-parse", "HEAD").strip()
    files = task_files(repo)
    extras: list[str] = []

    for line in porcelain(repo):
        extras.append(f"main checkout: {line}")

    # Every blob .tasks/ files have had on main: a branch's version that's
    # among them landed (or is stale), not branch-only.
    seen: set[str] = set()
    raw = git(repo, "log", "main", "--no-abbrev", "--raw", "--format=", "--", ".tasks")
    for line in raw.splitlines():
        if line.startswith(":"):
            meta = line.split("\t", 1)[0].split()
            seen.update(meta[2:4])

    worktrees = []
    # Commits to check besides main: every local branch, and the HEAD of
    # each worktree on no branch (its commits may be on no branch at all).
    heads: list[tuple[str, str]] = []
    for block in git(repo, "worktree", "list", "--porcelain").split("\n\n"):
        lines = dict(
            (ln.split(" ", 1) + [""])[:2] for ln in block.splitlines() if ln.strip()
        )
        if "worktree" in lines and Path(lines["worktree"]).resolve() != repo:
            worktrees.append(Path(lines["worktree"]))
            if "detached" in lines and lines.get("HEAD"):
                heads.append((f"detached worktree {lines['worktree']}", lines["HEAD"]))
    for wt in worktrees:
        if not wt.is_dir():
            extras.append(f"worktree {wt}: missing on disk (git worktree prune?)")
            continue
        for line in porcelain(wt):
            extras.append(f"worktree {wt}: {line}")

    branches = git(repo, "for-each-ref", "--format=%(refname:short)", "refs/heads").split()
    heads = [(f"branch {b}", b) for b in branches if b != "main"] + heads
    for name, rev in heads:
        diff = git(repo, "diff", "--name-status", "--no-renames", f"main...{rev}", "--", ".tasks")
        for line in diff.splitlines():
            status, path = line.split("\t", 1)
            if status == "D":
                if git(repo, "cat-file", "-t", f"main:{path}", check=False).strip():
                    extras.append(f"{name}: deletes {path}")
                continue
            blob = git(repo, "rev-parse", f"{rev}:{path}").strip()
            if blob not in seen:
                extras.append(f"{name}: {status} {path} (not on main)")

    attachments_at = pinned_commit(repo, args.attachments_at)
    claims = read_claims(hal_cmd(args), repo)
    for tid in sorted(claims):
        if tid not in files:
            extras.append(f"claim on {tid}, which isn't in the main checkout's .tasks/")

    manifest = {
        "version": 2,
        "taken": int(time.time()),
        "tasks_repo": str(repo),
        "commit": head,
        "attachments_at": attachments_at,
        "tasks": {tid: sha256(p) for tid, p in files.items()},
        "claims": claims,
        "extras": extras,
    }
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n")
    edges = 0
    for p in files.values():
        edges += len(json.loads(p.read_bytes()).get("blocked-by") or [])
    print(f"Manifest: {out}; attachments linked at {attachments_at[:10]}")
    print(f"{len(files)} tasks at {head[:10]} (main), {edges} blocked-by edges, {len(claims)} claims")
    for tid, c in sorted(claims.items()):
        fin = " (finished on a branch)" if c["finished"] else ""
        print(f"  claim {tid}: thread {c['thread']}{fin}")
    if extras:
        print(f"\nNot frozen: {len(extras)} things to resolve with their owners:")
        for e in extras:
            print(f"  {e}")
        return 1
    print("\nFrozen: nothing dirty, untracked or branch-only.")
    return 0


# ---- hal and gh ---------------------------------------------------------------------------


def gh(argv: list[str], check: bool = True) -> str:
    r = subprocess.run(["gh", *argv], capture_output=True, text=True)
    if check and r.returncode != 0:
        raise Stop(f"gh {' '.join(argv[:3])} failed: {(r.stderr or r.stdout).strip()}")
    return r.stdout


@dataclass
class Answer:
    status: str  # "done", "failed", "unknown", "refused"
    text: str


RATE_WORDS = ("rate limit", "secondary rate", "retry-after", "slow down", "abuse")


class Hal:
    """`hal call github-pr …` from a checkout, with writes paced."""

    def __init__(self, cli: str, checkout: Path, pace: float):
        self.cli = cli
        self.checkout = checkout
        self.pace = pace
        self.last_write = 0.0
        self.writes = 0

    def call(self, words: list[str], env: dict | None = None) -> tuple[int, str]:
        r = subprocess.run(
            [self.cli, "call", "github-pr", *words],
            cwd=self.checkout,
            capture_output=True,
            text=True,
            env={**os.environ, **(env or {})},
        )
        return r.returncode, (r.stdout + ("\n" + r.stderr if r.stderr.strip() else "")).strip()

    def check(self, fields: list[tuple[str, str]]) -> str | None:
        """None if the private-terms check passed, else the field it named."""
        words = ["issue-check"]
        for option, value in fields:
            words += [f"--{option}", value]
        rc, text = self.call(words)
        if rc == 0 and text.startswith("Passed"):
            return None
        m = re.search(r"the (.+?) contains a private term", text)
        if m:
            return m.group(1)
        raise Stop(f"The private-terms check couldn't run: {text}")

    def write(self, method: str, words: list[str], op: str, env: dict | None = None) -> Answer:
        wait = self.last_write + self.pace - time.monotonic()
        if wait > 0:
            time.sleep(wait)
        self.last_write = time.monotonic()
        self.writes += 1
        rc, text = self.call([method, *words, "--op", op], env)
        deadline = time.monotonic() + 600
        while text.startswith("hal-pending/1"):
            if time.monotonic() > deadline:
                raise Stop(f"{op} is still running after 10 minutes; run again later.")
            time.sleep(3)
            rc, text = self.call(["issue-result", op])
        first = text.splitlines()[0] if text else ""
        m = re.match(r"op \S+ (done|failed|unknown)\b", first)
        if m:
            return Answer(m.group(1), text)
        return Answer("refused", text)


def is_rate_limited(text: str) -> bool:
    lower = text.lower()
    return any(w in lower for w in RATE_WORDS)


# ---- Reading GitHub -----------------------------------------------------------------------

LIST_QUERY = """
query($owner: String!, $name: String!, $after: String) {
  repository(owner: $owner, name: $name) {
    issues(first: 50, after: $after, states: [OPEN, CLOSED],
           orderBy: {field: CREATED_AT, direction: ASC}) {
      pageInfo { hasNextPage endCursor }
      nodes {
        number databaseId title body state stateReason
        labels(first: 50) { nodes { name } }
        blockedBy(first: 100) { totalCount nodes { number repository { nameWithOwner } } }
      }
    }
  }
}
"""


@dataclass
class Remote:
    number: int
    title: str
    body: str
    state: str  # "open" / "closed"
    reason: str | None
    labels: list[str]
    blocked_by: list[int]
    # Blockers in other repositories (the import never makes any).
    foreign: int = 0


def strip_markers(body: str) -> str:
    kept = [
        ln
        for ln in body.splitlines()
        if not (ln.lstrip().startswith("<!-- hal-op: ") and ln.rstrip().endswith("-->"))
    ]
    return "\n".join(kept).rstrip()


def read_issues(repo: str) -> list[Remote]:
    owner, name = repo.split("/", 1)
    out: list[Remote] = []
    after = None
    while True:
        argv = ["api", "graphql", "-f", f"query={LIST_QUERY}", "-F", f"owner={owner}", "-F", f"name={name}"]
        if after:
            argv += ["-f", f"after={after}"]
        data = json.loads(gh(argv))
        if data.get("errors"):
            raise Stop(f"GitHub's issue list failed: {data['errors']}")
        page = data["data"]["repository"]["issues"]
        for n in page["nodes"]:
            deps = n["blockedBy"]
            if deps["totalCount"] > len(deps["nodes"]):
                raise Stop(f"#{n['number']} has more than {len(deps['nodes'])} blockers.")
            reason = (n.get("stateReason") or "").lower() or None
            out.append(
                Remote(
                    number=n["number"],
                    title=n["title"],
                    body=n["body"] or "",
                    state=n["state"].lower(),
                    reason=reason if n["state"] == "CLOSED" else None,
                    labels=[x["name"] for x in n["labels"]["nodes"]],
                    blocked_by=[
                        d["number"]
                        for d in deps["nodes"]
                        if d["repository"]["nameWithOwner"].lower() == repo.lower()
                    ],
                    foreign=sum(
                        1
                        for d in deps["nodes"]
                        if d["repository"]["nameWithOwner"].lower() != repo.lower()
                    ),
                )
            )
        if not page["pageInfo"]["hasNextPage"]:
            return out
        after = page["pageInfo"]["endCursor"]


def by_marker(issues: list[Remote]) -> dict[str, list[Remote]]:
    found: dict[str, list[Remote]] = {}
    for i in issues:
        m = MARKER_RE.match(i.body)
        if m:
            found.setdefault(m.group(1), []).append(i)
    return found


# ---- Shared setup -------------------------------------------------------------------------


def load_manifest(path: str) -> dict:
    m = json.loads(Path(path).read_text())
    if m.get("version") != 2:
        raise Stop(f"{path} isn't a version 2 manifest: take a new inventory.")
    return m


def only_set(args: argparse.Namespace) -> set[str] | None:
    if not args.only:
        return None
    text = Path(args.only).read_text() if os.path.isfile(args.only) else args.only
    return {t for t in re.split(r"[\s,]+", text) if t}


def specs_for(args: argparse.Namespace, manifest: dict) -> tuple[Path, list[Spec], str]:
    tasks_repo = Path(manifest["tasks_repo"])
    only = only_set(args)
    tasks = load_tasks(tasks_repo, manifest, only)
    # Pinned at inventory, so bodies (and with them op fingerprints) don't
    # change when main moves.
    sha = manifest["attachments_at"]
    specs = build_specs(tasks, manifest["claims"], maintainer_name(tasks_repo), SOURCE_REPO, sha)
    if only is not None:
        # Edges to tasks outside the subset aren't part of it.
        for s in specs:
            s.blocked_by = [b for b in s.blocked_by if b in only]
    return tasks_repo, specs, sha


def check_fields(spec: Spec) -> list[tuple[str, str]]:
    fields = [("title", spec.title), ("body", spec.body)]
    fields += [("label", label) for label in spec.labels]
    fields += [("url", url) for url in spec.attachments]
    return fields


# ---- Dry run ------------------------------------------------------------------------------


def render_file(spec: Spec, n_of: dict[str, int] | None = None) -> str:
    close = f" ({spec.reason})" if spec.reason else ""
    lines = [
        f"# {spec.title}",
        "",
        f"- Task: {spec.tid}",
        f"- State: {spec.state}{close}",
        f"- Labels: {', '.join(spec.labels) or '(none)'}",
        f"- Blocked by: {', '.join(spec.blocked_by) or '(none)'}",
        f"- Claim: {'thread ' + spec.claim['thread'] if spec.claim else '(none)'}",
    ]
    for note in spec.notes:
        lines.append(f"- Note: {note}")
    lines += ["", "---", "", spec.body, ""]
    return "\n".join(lines)


def neutralized_counts(tasks: dict[str, dict]) -> dict[str, int]:
    """How many of each kind the renderer put in backticks, over every
    title, description and comment."""
    kinds: list[str] = []
    for task in tasks.values():
        texts = [task.get("title"), task.get("description")]
        texts += [c.get("text") for c in task.get("comments") or []]
        for text in texts:
            neutralize(str(text or "").strip(), kinds)
    names = {
        "mdlink": "links to other repos' issues",
        "url": "URLs of other repos' issues",
        "xref": "owner/repo#N",
        "gh": "GH-N",
        "mention": "@mentions",
        "num": "bare #N",
    }
    counts: dict[str, int] = {}
    for k in kinds:
        counts[names[k]] = counts.get(names[k], 0) + 1
    return counts


def leftovers(spec: Spec) -> list[str]:
    """Fields that still hold a mention or reference outside code."""
    return [f for f, text in (("title", spec.title), ("body", spec.body)) if neutralize(text)[1]]


def rendered_problems(spec: Spec) -> list[str]:
    """What GitHub's own markdown renderer (read-only) links in the title and
    body: no mentions, no issue links, no links to other repos' issues."""
    html = gh(
        [
            "api", "markdown", "-f", f"text={spec.title}\n\n{spec.body}",
            "-f", "mode=gfm", "-f", f"context={SOURCE_REPO}",
        ]
    )
    problems = []
    if "user-mention" in html:
        problems.append("renders a user mention")
    if "issue-link" in html:
        problems.append("renders an issue link")
    for href in re.findall(r'href="([^"]+)"', html):
        if outside_issue(href):
            problems.append(f"links another repository's issue ({href})")
    return problems


def dry_run(args: argparse.Namespace) -> int:
    manifest = load_manifest(args.manifest)
    tasks_repo, specs, sha = specs_for(args, manifest)
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    for old in out.glob("*.md"):
        old.unlink()
    ids = {s.tid for s in specs}
    for s in specs:
        (out / f"{s.tid}.md").write_text(render_file(s))

    hal = Hal(hal_cmd(args), tasks_repo, 0)
    failed_terms = []
    if not args.skip_terms:
        for s in specs:
            where = hal.check(check_fields(s))
            if where:
                failed_terms.append(f"{s.tid}: {where}")
    missing = check_attachments(tasks_repo, sha, specs, SOURCE_REPO)
    over = [f"{s.tid}: {why}" for s in specs for why in limits(s)]
    dangling = [f"{s.tid} blocked by {b} (no such task)" for s in specs for b in s.blocked_by if b not in ids]
    left = [f"{s.tid}: {f}" for s in specs for f in leftovers(s)]
    rendered: list[str] = []
    if not args.skip_render:
        for s in specs:
            rendered += [f"{s.tid}: {p}" for p in rendered_problems(s)]
    counts = neutralized_counts(load_tasks(tasks_repo, manifest, {s.tid for s in specs}))

    by_state: dict[str, int] = {}
    by_label: dict[str, int] = {}
    for s in specs:
        key = s.state + (f" ({s.reason})" if s.reason else "")
        by_state[key] = by_state.get(key, 0) + 1
        for label in s.labels:
            by_label[label] = by_label.get(label, 0) + 1
    edges = sum(len(s.blocked_by) for s in specs)
    longest = sorted(specs, key=lambda s: len(s.body), reverse=True)[:10]

    idx = [
        "# Dry run: .tasks/ to GitHub issues",
        "",
        f"Manifest taken at {manifest['commit'][:10]}; attachments linked at {sha[:10]}.",
        f"{len(specs)} issues, in creation order (oldest first). Nothing was sent.",
        "",
        "## By state",
        "",
        *[f"- {k}: {v}" for k, v in sorted(by_state.items())],
        "",
        "## By label",
        "",
        *[f"- {k}: {v}" for k, v in sorted(by_label.items(), key=lambda kv: (-kv[1], kv[0]))],
        "",
        f"## Dependencies\n\n{edges} blocked-by edges.",
        *([""] + [f"- {d}" for d in dangling] if dangling else []),
        "",
        "## Ten longest bodies",
        "",
        *[f"- {s.tid}: {len(s.body)} characters, {s.title}" for s in longest],
        "",
        "## Over GitHub's limits",
        "",
        *([f"- {o}" for o in over] or ["None."]),
        "",
        "## Attachment links",
        "",
        *([f"- {s.tid}: {u}" for s in specs for u in s.attachments] or ["None."]),
        *(["", "Missing:", *[f"- {m}" for m in missing]] if missing else []),
        "",
        "## Mentions and references",
        "",
        "Put in backticks so they don't notify anyone, mention other repositories' issues or "
        "link to unrelated new issues: "
        + (", ".join(f"{k} {v}" for k, v in sorted(counts.items())) or "none") + ".",
        "",
        "Left outside code: " + (", ".join(left) or "none") + ".",
        "",
        "GitHub's markdown render of every title and body: "
        + (
            "skipped."
            if args.skip_render
            else "no user mentions, issue links or other repositories' issues."
            if not rendered
            else "\n\n" + "\n".join(f"- {r}" for r in rendered)
        ),
        "",
        "## Private-terms check",
        "",
        "Skipped." if args.skip_terms else (
            "Passed: every title, body, label and attachment link."
            if not failed_terms
            else "Failed:\n\n" + "\n".join(f"- {f}" for f in failed_terms)
        ),
        "",
        "## Notes",
        "",
        *([f"- {s.tid}: {n}" for s in specs for n in s.notes] or ["None."]),
        "",
        "## Issues",
        "",
        *[f"- [{s.tid}]({s.tid}.md) {s.state}: {s.title}" for s in specs],
        "",
    ]
    (out / "index.md").write_text("\n".join(idx))
    print(f"Wrote {len(specs)} issues and index.md to {out}")
    print(f"States: {by_state}; {edges} edges")
    print("Private terms: " + ("skipped" if args.skip_terms else "passed" if not failed_terms else f"FAILED {failed_terms}"))
    print(f"Neutralized: {counts}; left outside code: {len(left)}; render problems: "
          + ("skipped" if args.skip_render else str(len(rendered))))
    if over or missing or failed_terms or dangling or left or rendered:
        print(
            f"Problems: {len(over)} over limits, {len(missing)} missing attachments, "
            f"{len(dangling)} dangling edges, {len(left)} references left, "
            f"{len(rendered)} render problems"
        )
        for p in left + rendered:
            print(f"  {p}")
        return 1
    return 0


# ---- Import -------------------------------------------------------------------------------


# GitHub's secondary limits for content-creating requests: 80 a minute and
# 500 an hour. Stay well under both.
HOURLY_WRITES = 420
# GitHub requests each write call makes (a close also takes `in progress` off).
WRITE_COST = {"issue-close": 2}


class Journal:
    """The import's state between runs, locked for one run at a time:
    which attempt each operation id is on, and when writes were sent (for
    the hourly budget). A failed attempt moves its step to a new id next
    run; a done or unknown one keeps its id, so asking again never writes
    twice."""

    def __init__(self, path: Path):
        self.path = path
        path.parent.mkdir(parents=True, exist_ok=True)
        self.lock = open(path.with_suffix(".lock"), "w")
        try:
            fcntl.flock(self.lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise Stop(f"Another import holds {self.lock.name}: wait for it to finish.") from None
        data = json.loads(path.read_text()) if path.exists() else {}
        self.attempts: dict[str, int] = data.get("attempts", {})
        self.sent: list[float] = data.get("sent", [])

    def save(self) -> None:
        tmp = self.path.with_suffix(".tmp")
        data = {"attempts": self.attempts, "sent": self.sent}
        tmp.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n")
        tmp.replace(self.path)

    def op(self, base: str) -> str:
        n = self.attempts.get(base, 1)
        return base if n == 1 else f"{base}-a{n}"

    def next_attempt(self, base: str) -> None:
        self.attempts[base] = self.attempts.get(base, 1) + 1
        self.save()

    def budget(self, cost: int, now: float, limit: int = HOURLY_WRITES) -> float:
        """Seconds to wait before `cost` more writes fit in the last hour."""
        self.sent = [t for t in self.sent if t > now - 3600]
        if len(self.sent) + cost <= limit:
            return 0.0
        return self.sent[len(self.sent) + cost - limit - 1] + 3600 - now

    def record(self, cost: int, now: float) -> None:
        self.sent += [now] * cost
        self.save()


def slug(text: str) -> str:
    return re.sub(r"[^A-Za-z0-9]+", "-", text).strip("-").lower()


class Importer:
    def __init__(self, args: argparse.Namespace, specs: list[Spec], repo: str):
        self.args = args
        self.specs = specs
        self.repo = repo
        self.hal = Hal(hal_cmd(args), Path(args.checkout).resolve(), args.pace)
        state_dir = Path(args.state or Path(args.manifest).parent)
        self.journal = Journal(state_dir / f"journal-{slug(repo)}.json")
        # Op ids are bound to a repository: a rehearsal elsewhere in the same
        # app doesn't take the real import's ids.
        self.prefix = "import-" + hashlib.sha1(repo.lower().encode()).hexdigest()[:6]
        for op in args.retry or []:
            base = re.sub(r"-a\d+\Z", "", op)
            if not base.startswith(self.prefix + "-"):
                raise Stop(f"--retry {op} isn't one of this import's operation ids.")
            if self.journal.op(base) != op:
                raise Stop(f"--retry {op}: that step is on {self.journal.op(base)} now.")
            self.journal.next_attempt(base)
        self.numbers: dict[str, int] = {}
        self.dry = args.plan

    def write(self, method: str, words: list[str], base: str, env: dict | None = None) -> str:
        op = self.journal.op(f"{self.prefix}-{base}")
        if self.dry:
            shown = " ".join(w if len(w) < 60 else w[:57] + "…" for w in words)
            print(f"  would {method} {shown} --op {op}")
            return ""
        cost = WRITE_COST.get(method, 1)
        wait = self.journal.budget(cost, time.time())
        if wait > 0:
            print(f"  {HOURLY_WRITES} writes in the last hour: waiting {wait / 60:.0f} min")
            time.sleep(wait)
        self.journal.record(cost, time.time())
        a = self.hal.write(method, words, op, env)
        if a.status == "done":
            return a.text
        if a.status == "failed":
            # Every step is worked out again from GitHub before it's sent,
            # so a failed one (even partly written) is safe to try under a
            # new id next run.
            self.journal.next_attempt(f"{self.prefix}-{base}")
            if is_rate_limited(a.text):
                raise Stop(f"GitHub is rate-limiting ({op}): wait as it says, then run again.\n{a.text}")
            raise Stop(f"{op} failed. Fix the cause and run again.\n{a.text}")
        if a.status == "refused":
            if is_rate_limited(a.text):
                raise Stop(f"GitHub is rate-limiting: wait as it says, then run again.\n{a.text}")
            raise Stop(f"{op} was refused before anything was sent:\n{a.text}")
        raise Stop(
            f"{op}'s outcome is unknown. Ask for it again with `hal call github-pr issue-result "
            f"{op}` (from {self.hal.checkout}), which checks GitHub, and run again once it's "
            f"settled. If it can't settle (edits and labels can't be told apart), run again "
            f"with `--retry {op}`: the step is then worked out again from GitHub.\n{a.text}"
        )

    def remote(self) -> dict[str, Remote]:
        found = by_marker(read_issues(self.repo))
        dupes = {t: [i.number for i in v] for t, v in found.items() if len(v) > 1}
        if dupes:
            raise Stop(f"More than one issue per task, stop and resolve by hand: {dupes}")
        return {t: v[0] for t, v in found.items()}

    def labels(self) -> None:
        wanted: list[str] = []
        for s in self.specs:
            for label in s.labels:
                if label.lower() not in {w.lower() for w in wanted}:
                    wanted.append(label)
        print(f"Labels: {len(wanted)}")
        for label in wanted:
            self.write(
                "issue-label-create",
                [label, "--color", COLOURS.get(label, OTHER_COLOUR)],
                f"label-{slug(label)}",
            )

    def create(self) -> None:
        have = self.remote()
        made = 0
        for s in self.specs:
            if s.tid in have:
                r = have[s.tid]
                self.numbers[s.tid] = r.number
                if r.title != s.title or strip_markers(r.body) != s.body:
                    print(f"  warning: #{r.number} ({s.tid}) differs from the manifest; verify will say how")
                continue
            # Labels go on at create, except the claim's (the claim sets it).
            words = [s.title, "--body", s.body]
            for label in s.labels:
                if label != IN_PROGRESS:
                    words += ["--label", label]
            text = self.write("issue-create", words, s.tid)
            if self.dry:
                continue
            m = re.search(r"Created #(\d+)", text)
            if not m:
                raise Stop(f"Couldn't read the issue number for {s.tid}:\n{text}")
            self.numbers[s.tid] = int(m.group(1))
            made += 1
            print(f"  {s.tid} -> #{self.numbers[s.tid]}")
        print(f"Created {made}, reused {len(self.specs) - made}")

    def finish(self) -> None:
        """Labels, edges, claims and close states, from what GitHub has now."""
        have = self.remote()
        missing = [s.tid for s in self.specs if s.tid not in have]
        if missing and not self.dry:
            raise Stop(f"No issue yet for {', '.join(missing[:10])}: run the import again.")
        num = {t: r.number for t, r in have.items()}
        for s in self.specs:
            r = have.get(s.tid)
            if r is None:
                continue
            want = [x for x in s.labels if x != IN_PROGRESS]
            lacking = [x for x in want if x.lower() not in {y.lower() for y in r.labels}]
            if lacking:
                words = [str(r.number)]
                for x in lacking:
                    words += ["--label", x]
                self.write("issue-edit", words, f"{s.tid}-labels")
            for b in s.blocked_by:
                if b not in num:
                    continue  # only in --plan, before the issues exist
                if num[b] not in r.blocked_by:
                    self.write(
                        "issue-edit",
                        [str(r.number), "--blocked-by", str(num[b])],
                        f"{s.tid}-dep-{b}",
                    )
            if s.claim and r.state == "open" and IN_PROGRESS not in [y.lower() for y in r.labels]:
                # The claim belongs to the thread that held the task.
                self.write(
                    "issue-claim",
                    [str(r.number)],
                    f"{s.tid}-claim",
                    env={"HAL_THREAD": s.claim["thread"]},
                )
            if s.state == "closed" and r.state != "closed":
                reason = "not-planned" if s.reason == "not_planned" else "completed"
                self.write(
                    "issue-close",
                    [str(r.number), "--no-comment", "--reason", reason],
                    f"{s.tid}-close",
                )


def configured_repo(checkout: Path) -> str:
    repo = git(checkout, "config", "hal.issues-repo", check=False).strip()
    if not repo:
        raise Stop(f"{checkout} has no hal.issues-repo: writes from it are off.")
    return repo


def do_import(args: argparse.Namespace) -> int:
    manifest = load_manifest(args.manifest)
    if manifest["extras"] and not args.allow_extras:
        raise Stop(
            f"The manifest isn't frozen ({len(manifest['extras'])} extras). Resolve them and take "
            "a new inventory, or pass --allow-extras once they're settled."
        )
    repo = configured_repo(Path(args.checkout))
    if repo != args.repo:
        raise Stop(f"--repo is {args.repo}, but {args.checkout}'s hal.issues-repo is {repo}.")
    _, specs, _ = specs_for(args, manifest)
    bad = [f"{s.tid}: {why}" for s in specs for why in limits(s)]
    if bad:
        raise Stop("Over GitHub's limits: " + "; ".join(bad))
    left = [f"{s.tid}: {f}" for s in specs for f in leftovers(s)]
    if left:
        raise Stop("Mentions or references left outside code: " + "; ".join(left))
    imp = Importer(args, specs, repo)
    if not args.plan:
        # The service checks every write too; this fails before the first one.
        for s in specs:
            where = imp.hal.check(check_fields(s))
            if where:
                raise Stop(f"{s.tid}: the {where} has a private term. Nothing was sent.")
    if args.limit is not None:
        imp.specs = specs[: args.limit]
    print(f"Importing {len(imp.specs)} tasks into {repo}")
    estimate = len(imp.specs) + sum(len(s.blocked_by) for s in imp.specs)
    estimate += sum(WRITE_COST["issue-close"] for s in imp.specs if s.state == "closed")
    print(
        f"About {estimate} writes; at most {HOURLY_WRITES} an hour, so about "
        f"{estimate / HOURLY_WRITES:.1f} hours (GitHub's secondary limit is 500 an hour)."
    )
    imp.labels()
    imp.create()
    if args.limit is None:
        imp.finish()
    print(f"Done: {imp.hal.writes} write calls.")
    if not args.plan and args.limit is None:
        print(f"Now verify: {Path(sys.argv[0]).name} verify --manifest {args.manifest} --repo {repo}")
    return 0


# ---- Verify -------------------------------------------------------------------------------


def compare(
    specs: list[Spec], issues: list[Remote], partial: bool
) -> tuple[list[str], dict[str, int], int, int]:
    """What differs between the specs and GitHub's issues: problems, each
    task's issue number, and the edges expected and found. `partial`: the
    specs are a subset, so other marked issues are fine."""
    found = by_marker(issues)
    problems: list[str] = []
    num: dict[str, int] = {}
    for s in specs:
        got = found.get(s.tid, [])
        if len(got) != 1:
            problems.append(f"{s.tid}: {len(got)} issues ({[i.number for i in got]})")
            continue
        num[s.tid] = got[0].number
    ids = {s.tid for s in specs}
    for tid, got in found.items():
        if tid not in ids and not partial:
            problems.append(f"{tid}: issue {[i.number for i in got]} isn't in the manifest")
    back = {n: t for t, n in num.items()}
    expected_edges = actual_edges = 0
    for s in specs:
        if s.tid not in num:
            continue
        r = found[s.tid][0]
        where = f"{s.tid} (#{r.number})"
        if r.title != s.title:
            problems.append(f"{where}: title differs")
        if strip_markers(r.body).strip() != s.body:
            problems.append(f"{where}: body differs")
        if sorted(x.lower() for x in r.labels) != sorted(x.lower() for x in s.labels):
            problems.append(f"{where}: labels {sorted(r.labels)}, want {sorted(s.labels)}")
        if r.state != s.state or (s.state == "closed" and r.reason != s.reason):
            problems.append(f"{where}: {r.state}/{r.reason}, want {s.state}/{s.reason}")
        want = sorted(num[b] for b in s.blocked_by if b in num)
        expected_edges += len(s.blocked_by)
        actual_edges += len(r.blocked_by) + r.foreign
        if r.foreign:
            problems.append(f"{where}: blocked by {r.foreign} issues in other repositories")
        if sorted(r.blocked_by) != want:
            have = [f"#{n} ({back.get(n, '?')})" for n in sorted(r.blocked_by)]
            problems.append(f"{where}: blocked by {have}, want {want}")
    return problems, num, expected_edges, actual_edges


def verify(args: argparse.Namespace) -> int:
    manifest = load_manifest(args.manifest)
    _, specs, _ = specs_for(args, manifest)
    problems, num, expected_edges, actual_edges = compare(
        specs, read_issues(args.repo), bool(args.only)
    )
    print(f"{len(num)} of {len(specs)} tasks map to one issue each; {actual_edges} of {expected_edges} edges")
    if problems:
        print(f"\nFAILED: {len(problems)} problems")
        for p in problems:
            print(f"  {p}")
        return 1
    print("Verified: every task maps to exactly one issue and back, contents and edges match.")
    if args.map_out:
        rows = [
            "# Tasks to GitHub issues",
            "",
            f"Generated by `scripts/tasks-to-issues/` after the verified import into {args.repo}.",
            "Every task id the old `.tasks/` tracker used, and the issue it became.",
            "",
            "| Task | Issue |",
            "|---|---|",
            *[f"| {s.tid} | [#{num[s.tid]}](https://github.com/{args.repo}/issues/{num[s.tid]}) |" for s in sorted(specs, key=lambda s: s.tid)],
            "",
        ]
        Path(args.map_out).write_text("\n".join(rows))
        print(f"Wrote {args.map_out}")
    return 0


# ---- Command line -------------------------------------------------------------------------


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--hal", help=f"the hal CLI (default $HAL_CLI or {HAL_DEFAULT})")
    sub = p.add_subparsers(dest="mode", required=True)

    inv = sub.add_parser("inventory", help="freeze check and manifest")
    inv.add_argument("--tasks-repo", required=True, help="the main checkout")
    inv.add_argument("--out", required=True, help="where to write the manifest")
    inv.add_argument(
        "--attachments-at", help="commit attachment links point at (default origin/main's tip)"
    )

    def common(sp: argparse.ArgumentParser) -> None:
        sp.add_argument("--manifest", required=True)
        sp.add_argument("--only", help="T-ids (comma or space separated, or a file): a subset")

    dr = sub.add_parser("dry-run", help="render every issue, check terms")
    common(dr)
    dr.add_argument("--out", default="/tmp/issues-dry-run")
    dr.add_argument("--skip-terms", action="store_true")
    dr.add_argument("--skip-render", action="store_true", help="don't ask GitHub to render bodies")

    im = sub.add_parser("import", help="create the issues")
    common(im)
    im.add_argument("--repo", required=True, help="owner/repo, as the checkout's hal.issues-repo says")
    im.add_argument("--checkout", required=True, help="checkout whose hal.issues-repo writes go to")
    im.add_argument("--pace", type=float, default=2.0, help="seconds between write calls")
    im.add_argument("--state", help="folder for the journal (default the manifest's)")
    im.add_argument("--allow-extras", action="store_true")
    im.add_argument("--plan", action="store_true", help="print the writes, send none")
    im.add_argument(
        "--retry",
        action="append",
        help="an operation id whose outcome stayed unknown: work its step out again",
    )
    im.add_argument("--limit", type=int, help="create only the first N, then stop (rehearsing)")

    ve = sub.add_parser("verify", help="check GitHub against the manifest")
    common(ve)
    ve.add_argument("--repo", required=True)
    ve.add_argument("--map-out", help="write the T-id to issue table here")

    args = p.parse_args(argv)
    try:
        return {"inventory": inventory, "dry-run": dry_run, "import": do_import, "verify": verify}[
            args.mode
        ](args)
    except Stop as e:
        print(f"Stopped: {e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
