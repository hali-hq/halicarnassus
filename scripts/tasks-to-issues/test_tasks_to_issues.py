"""Tests for tasks_to_issues.py: `python3 -m unittest` in this folder."""

import argparse
import json
import subprocess
import tempfile
import unittest
from pathlib import Path

import tasks_to_issues as t

SHA = "0123456789abcdef0123456789abcdef01234567"


def task(**kw):
    base = {
        "id": "T-ab12",
        "title": "Fix the sidebar",
        "description": "It flickers.",
        "status": "todo",
        "priority": 2,
        "size": "s",
        "labels": ["layout"],
        "created": 1795310495,
        "updated": 1795310495,
        "comments": [],
    }
    base.update(kw)
    return base


class Render(unittest.TestCase):
    def test_body_has_marker_description_and_history_without_thread_titles(self):
        tk = task(
            comments=[
                {"at": 1795310500, "by": "Ada Example", "text": "Seen on resize."},
                {"at": 1795400000, "by": "Ada Example", "thread": "Secret thread title", "text": "Fixed."},
                {"at": 1795500000, "by": "thread:abc", "text": "Old agent note."},
                {"at": 1795600000, "by": "you", "text": "Mine."},
                {"at": 1795700000, "by": "Ada Example", "thread": "x", "text": "",
                 "files": ["files/T-ab12/1-shot.png", "files/T-ab12/2-bench.py"]},
            ]
        )
        body, urls = t.render_body(tk, "Maintainer Name", "example-org/example-app", SHA)
        self.assertTrue(body.startswith("Migrated from T-ab12 (created 2026-11-22)\n\nIt flickers."))
        self.assertTrue(t.MARKER_RE.match(body))
        self.assertIn("## History", body)
        self.assertIn("**2026-11-22, Ada Example:**\n\nSeen on resize.", body)
        self.assertIn("**2026-11-23, an agent:**\n\nFixed.", body)
        self.assertIn("an agent:**\n\nOld agent note.", body)
        self.assertIn("Maintainer Name:**\n\nMine.", body)
        self.assertNotIn("Secret thread title", body)
        self.assertNotIn("thread:abc", body)
        url = f"https://github.com/example-org/example-app/blob/{SHA}/.tasks/files/T-ab12/1-shot.png"
        self.assertIn(f"![1-shot.png]({url}?raw=true)", body)
        self.assertIn("[2-bench.py](", body)
        self.assertEqual(len(urls), 2)
        # History is in order.
        self.assertLess(body.index("Seen on resize"), body.index("Mine."))

    def test_no_description_or_comments(self):
        body, urls = t.render_body(task(description="  ", comments=[]), "M", "o/r", SHA)
        self.assertEqual(body, "Migrated from T-ab12 (created 2026-11-22)")
        self.assertEqual(urls, [])

    def test_states_labels_and_claims(self):
        tasks = {
            "T-0001": task(id="T-0001", status="done", created=3, labels=["ui", "UI"]),
            "T-0002": task(id="T-0002", status="canceled", created=2, priority=0, size=None),
            "T-0003": task(id="T-0003", status="backlog", created=1, priority=4, size="xl"),
            "T-0004": task(id="T-0004", status="todo", created=1, **{"blocked-by": ["T-0003"]}),
        }
        claims = {"T-0004": {"thread": "t1"}, "T-0001": {"thread": "t2"}}
        specs = t.build_specs(tasks, claims, "M", "o/r", SHA)
        self.assertEqual([s.tid for s in specs], ["T-0003", "T-0004", "T-0002", "T-0001"])
        by = {s.tid: s for s in specs}
        self.assertEqual((by["T-0001"].state, by["T-0001"].reason), ("closed", "completed"))
        self.assertEqual(by["T-0001"].labels, ["ui", "priority: high", "size: s"])
        self.assertIsNone(by["T-0001"].claim)
        self.assertTrue(by["T-0001"].notes)
        self.assertEqual((by["T-0002"].state, by["T-0002"].reason), ("closed", "not_planned"))
        self.assertEqual(by["T-0002"].labels, ["layout"])
        self.assertEqual(by["T-0003"].labels, ["layout", "priority: low", "size: xl", "backlog"])
        self.assertEqual(by["T-0004"].labels[-1], "in progress")
        self.assertEqual(by["T-0004"].blocked_by, ["T-0003"])
        # One spelling per label, whatever case a later task used.
        more = dict(tasks, **{"T-0005": task(id="T-0005", created=9, labels=["LAYOUT"])})
        self.assertEqual(t.build_specs(more, {}, "M", "o/r", SHA)[-1].labels[0], "layout")

    def test_limits(self):
        spec = t.build_specs({"T-0001": task(id="T-0001", title="x" * 257)}, {}, "M", "o/r", SHA)[0]
        self.assertIn("title is 257", t.limits(spec)[0])
        spec.title, spec.body = "ok", "y" * 65500
        self.assertIn("body is", t.limits(spec)[0])

    def test_markers(self):
        self.assertEqual(t.strip_markers("Body\n\n<!-- hal-op: import-T-ab12 -->"), "Body")
        r = t.Remote(1, "x", "Migrated from T-ab12 (created 2026-01-01)\n", "open", None, [], [])
        r2 = t.Remote(2, "x", "Not migrated. Migrated from T-cd34 (created", "open", None, [], [])
        self.assertEqual(list(t.by_marker([r, r2])), ["T-ab12"])


class Manifest(unittest.TestCase):
    def test_changed_tasks_refuse(self):
        with tempfile.TemporaryDirectory() as d:
            repo = Path(d)
            (repo / ".tasks").mkdir()
            f = repo / ".tasks" / "T-ab12.json"
            f.write_text(json.dumps(task()))
            manifest = {"tasks": {"T-ab12": t.sha256(f)}}
            self.assertEqual(list(t.load_tasks(repo, manifest)), ["T-ab12"])
            f.write_text(json.dumps(task(title="Changed")))
            with self.assertRaises(t.Stop):
                t.load_tasks(repo, manifest)
            f.write_text(json.dumps(task()))
            (repo / ".tasks" / "T-new1.json").write_text("{}")
            with self.assertRaises(t.Stop):
                t.load_tasks(repo, manifest)

    def test_journal_moves_a_step_to_its_next_attempt(self):
        with tempfile.TemporaryDirectory() as d:
            j = t.Journal(Path(d) / "j.json")
            self.assertEqual(j.op("import-T-ab12"), "import-T-ab12")
            j.next_attempt("import-T-ab12")
            j.lock.close()
            j2 = t.Journal(Path(d) / "j.json")
            self.assertEqual(j2.op("import-T-ab12"), "import-T-ab12-a2")
            j2.lock.close()


class Inventory(unittest.TestCase):
    def test_branch_only_and_dirty_tasks_are_reported(self):
        with tempfile.TemporaryDirectory() as d:
            repo = Path(d) / "repo"
            repo.mkdir()
            g = lambda *a: subprocess.run(["git", "-C", str(repo), *a], check=True, capture_output=True)
            g("init", "-q", "-b", "main")
            g("config", "user.name", "Test")
            g("config", "user.email", "test@example.com")
            (repo / ".tasks").mkdir()
            (repo / ".tasks" / "T-aaaa.json").write_text(json.dumps(task(id="T-aaaa")))
            g("add", ".")
            g("commit", "-qm", "one")
            # A branch that changed a task later merged to main (stale), and
            # one with a change main never saw.
            g("checkout", "-qb", "landed")
            (repo / ".tasks" / "T-aaaa.json").write_text(json.dumps(task(id="T-aaaa", title="v2")))
            g("commit", "-qam", "v2")
            g("checkout", "-q", "main")
            g("merge", "-q", "--squash", "landed")
            g("commit", "-qm", "squash")
            (repo / ".tasks" / "T-aaaa.json").write_text(json.dumps(task(id="T-aaaa", title="v3")))
            g("commit", "-qam", "v3")
            g("checkout", "-qb", "pending")
            (repo / ".tasks" / "T-bbbb.json").write_text(json.dumps(task(id="T-bbbb")))
            g("add", ".")
            g("commit", "-qm", "new task")
            g("checkout", "-q", "main")
            g("update-ref", "refs/remotes/origin/main", "main")
            # A worktree on no branch, with a commit no branch has.
            wt = Path(d) / "wt"
            g("worktree", "add", "-q", "--detach", str(wt))
            (wt / ".tasks" / "T-dddd.json").write_text(json.dumps(task(id="T-dddd")))
            w = lambda *a: subprocess.run(["git", "-C", str(wt), *a], check=True, capture_output=True)
            w("add", ".")
            w("commit", "-qm", "detached")
            (repo / ".tasks" / "T-cccc.json").write_text("{}")
            fake = Path(d) / "hal"
            fake.write_text('#!/bin/sh\necho \'{"issues": [{"id": "T-aaaa", "claim": {"thread": "t1", "at": 1}}], "errors": []}\'\n')
            fake.chmod(0o755)
            out = Path(d) / "m.json"
            ns = type("A", (), {"tasks_repo": str(repo), "out": str(out), "hal": str(fake), "attachments_at": "main"})()
            self.assertEqual(t.inventory(ns), 1)
            m = json.loads(out.read_text())
            extras = "\n".join(m["extras"])
            self.assertIn("T-cccc.json", extras)
            self.assertIn("branch pending: A .tasks/T-bbbb.json", extras)
            self.assertNotIn("landed", extras)
            self.assertIn("detached worktree", extras)
            self.assertIn("T-dddd.json (not on main)", extras)
            self.assertEqual(m["claims"], {"T-aaaa": {"thread": "t1", "at": 1, "finished": False}})
            self.assertEqual(sorted(m["tasks"]), ["T-aaaa", "T-cccc"])
            self.assertEqual(len(m["attachments_at"]), 40)


class FakeGitHub:
    """Issues as GitHub would hold them, and a `Hal` that writes to them."""

    def __init__(self):
        self.issues: list[t.Remote] = []
        self.calls: list[tuple[str, list[str], str]] = []
        self.ops: dict[str, str] = {}  # op id -> status, as the service keeps them
        self.answer: dict[str, t.Answer] = {}  # method -> a forced answer
        self.checkout = Path("/nowhere")

    def check(self, fields):
        return None

    def write(self, method, words, op, env=None):
        if op in self.ops:  # the same request again: its old result
            return t.Answer(self.ops[op], f"op {op} {self.ops[op]}")
        self.calls.append((method, words, op))
        if method in self.answer:
            a = self.answer.pop(method)
            self.ops[op] = a.status
            return a
        self.ops[op] = "done"
        if method == "issue-create":
            n = len(self.issues) + 1
            labels = [words[i + 1] for i, w in enumerate(words) if w == "--label"]
            body = words[2] + f"\n\n<!-- hal-op: {op} -->"
            self.issues.append(t.Remote(n, words[0], body, "open", None, labels, []))
            return t.Answer("done", f"op {op} done\nWritten: yes.\n\nCreated #{n} in o/r (open): url")
        issue = self.issues[int(words[0]) - 1]
        if method == "issue-edit" and "--blocked-by" in words:
            issue.blocked_by.append(int(words[words.index("--blocked-by") + 1]))
        elif method == "issue-edit":
            issue.labels += [words[i + 1] for i, w in enumerate(words) if w == "--label"]
        elif method == "issue-close":
            issue.state = "closed"
            issue.reason = "not_planned" if "not-planned" in words else "completed"
        elif method == "issue-claim":
            issue.labels.append("in progress")
        return t.Answer("done", f"op {op} done\nWritten: yes.")


def specs():
    tasks = {
        "T-0001": task(id="T-0001", created=1, status="done"),
        "T-0002": task(id="T-0002", created=2, status="canceled"),
        "T-0003": task(id="T-0003", created=3, **{"blocked-by": ["T-0001", "T-0002"]}),
        "T-0004": task(id="T-0004", created=4),
    }
    return t.build_specs(tasks, {"T-0004": {"thread": "t9"}}, "M", "o/r", SHA)


class Import(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.gh = FakeGitHub()
        self.saved = t.read_issues
        t.read_issues = lambda repo: [
            t.Remote(i.number, i.title, i.body, i.state, i.reason, list(i.labels), list(i.blocked_by), i.foreign)
            for i in self.gh.issues
        ]

    def tearDown(self):
        t.read_issues = self.saved
        self.dir.cleanup()

    def importer(self, retry=None):
        args = argparse.Namespace(
            hal=None, checkout="/nowhere", pace=0, state=self.dir.name,
            manifest=self.dir.name + "/m.json", plan=False, retry=retry,
        )
        imp = t.Importer(args, specs(), "o/r")
        imp.hal = self.gh
        return imp

    def run_all(self, retry=None):
        imp = self.importer(retry)
        try:
            imp.create()
            imp.finish()
        finally:
            imp.journal.lock.close()

    def test_a_full_import_verifies(self):
        self.run_all()
        problems, num, want, have = t.compare(specs(), t.read_issues("o/r"), False)
        self.assertEqual(problems, [])
        self.assertEqual((want, have), (2, 2))
        self.assertEqual(num, {"T-0001": 1, "T-0002": 2, "T-0003": 3, "T-0004": 4})
        methods = [c[0] for c in self.gh.calls]
        self.assertEqual(methods.count("issue-create"), 4)
        self.assertEqual(methods.count("issue-close"), 2)
        self.assertEqual(methods.count("issue-claim"), 1)
        # Op ids carry the repository's hash.
        self.assertTrue(all(c[2].startswith("import-") and c[2].count("-") >= 3 for c in self.gh.calls))

    def test_a_rerun_after_a_kill_creates_nothing_twice_and_adds_only_whats_lacking(self):
        self.run_all()
        n = len(self.gh.calls)
        self.gh.ops.clear()  # even with every op evicted from the service
        self.run_all()
        self.assertEqual(len(self.gh.calls), n)
        self.assertEqual(len(self.gh.issues), 4)

    def test_issues_made_before_a_kill_are_reused(self):
        self.gh.issues.append(
            t.Remote(1, specs()[0].title, specs()[0].body, "open", None, [], [])
        )
        self.run_all()
        creates = [c for c in self.gh.calls if c[0] == "issue-create"]
        self.assertEqual(len(creates), 3)
        # The reused one still gets its labels and close.
        self.assertIn(("issue-edit", "1"), [(c[0], c[1][0]) for c in self.gh.calls])
        self.assertEqual(t.compare(specs(), t.read_issues("o/r"), False)[0], [])

    def test_two_issues_for_one_task_stop_the_run(self):
        for n in (1, 2):
            self.gh.issues.append(t.Remote(n, "x", specs()[0].body, "open", None, [], []))
        with self.assertRaises(t.Stop):
            self.run_all()
        self.assertEqual(self.gh.calls, [])

    def test_a_rate_limited_failure_moves_to_a_new_op_id(self):
        self.gh.answer["issue-create"] = t.Answer(
            "failed", "op x failed\nWritten: no.\n\nYou have exceeded a secondary rate limit"
        )
        with self.assertRaises(t.Stop) as e:
            self.run_all()
        self.assertIn("rate-limiting", str(e.exception))
        first = self.gh.calls[0][2]
        self.run_all()
        self.assertEqual(self.gh.calls[1][2], first + "-a2")
        self.assertEqual(t.compare(specs(), t.read_issues("o/r"), False)[0], [])

    def test_an_unknown_outcome_keeps_its_id_until_retried(self):
        self.gh.answer["issue-close"] = t.Answer("unknown", "op x unknown\nWritten: unknown")
        with self.assertRaises(t.Stop) as e:
            self.run_all()
        self.assertIn("--retry", str(e.exception))
        op = self.gh.calls[-1][2]
        with self.assertRaises(t.Stop):
            self.run_all()  # the service answers unknown again for the same id
        self.run_all(retry=[op])
        self.assertIn(op + "-a2", [c[2] for c in self.gh.calls])
        self.assertEqual(t.compare(specs(), t.read_issues("o/r"), False)[0], [])
        with self.assertRaises(t.Stop):
            self.importer(retry=["import-zzzzzz-T-0001"])

    def test_one_import_at_a_time(self):
        imp = self.importer()
        with self.assertRaises(t.Stop):
            self.importer()
        imp.journal.lock.close()

    def test_the_hourly_budget(self):
        j = t.Journal(Path(self.dir.name) / "j.json")
        now = 10_000.0
        self.assertEqual(j.budget(2, now, limit=3), 0.0)
        j.record(2, now - 3000)
        j.record(1, now - 1000)
        self.assertAlmostEqual(j.budget(1, now, limit=3), 600.0)
        self.assertEqual(j.budget(1, now + 601, limit=3), 0.0)
        j.lock.close()


class Verify(unittest.TestCase):
    def remote(self, s, n, **kw):
        r = t.Remote(n, s.title, s.body + "\n\n<!-- hal-op: x -->", s.state, s.reason, list(s.labels), [])
        for k, v in kw.items():
            setattr(r, k, v)
        return r

    def issues(self):
        sp = specs()
        out = [self.remote(s, i + 1) for i, s in enumerate(sp)]
        out[2].blocked_by = [1, 2]
        return sp, out

    def test_clean(self):
        sp, issues = self.issues()
        self.assertEqual(t.compare(sp, issues, False)[0], [])

    def test_catches_each_kind_of_difference(self):
        cases = {
            "extra edge": lambda i: i[3].blocked_by.append(1),
            "foreign edge": lambda i: setattr(i[3], "foreign", 1),
            "close reason": lambda i: setattr(i[1], "reason", "completed"),
            "label": lambda i: i[0].labels.append("bug"),
            "body": lambda i: setattr(i[0], "body", i[0].body + "!"),
            "duplicate": lambda i: i.append(self.remote(specs()[0], 9)),
            "not in manifest": lambda i: i.append(
                t.Remote(9, "x", "Migrated from T-zzzz (created 2026-01-01)", "open", None, [], [])
            ),
        }
        for name, change in cases.items():
            sp, issues = self.issues()
            change(issues)
            self.assertTrue(t.compare(sp, issues, False)[0], name)


class Neutralize(unittest.TestCase):
    def check(self, text, want, n):
        self.assertEqual(t.neutralize(text), (want, n))
        # Done once is done: nothing is left to wrap.
        self.assertEqual(t.neutralize(want)[1], 0)

    def test_mentions_cross_references_and_bare_numbers(self):
        self.check("Plugin mentions (@task:x) show", "Plugin mentions (`@task`:x) show", 1)
        self.check("ask @thread or @org/team", "ask `@thread` or `@org/team`", 2)
        self.check("see example-org/example-app#12 and GH-3", "see `example-org/example-app#12` and `GH-3`", 2)
        self.check("fixed in #10 (#123).", "fixed in `#10` (`#123`).", 2)

    def test_links_to_other_repos_issues_lose_their_link(self):
        self.check(
            "[the fix](https://github.com/example-org/example-app/pull/9) and "
            "https://github.com/example-org/example-app/issues/4",
            "the fix (`https://github.com/example-org/example-app/pull/9`) and "
            "`https://github.com/example-org/example-app/issues/4`",
            2,
        )

    def test_what_stays(self):
        for text in [
            "mail ada@example.com, git@github.com:example-org/example-app",
            "colour #8B6B3D, anchor foo#3, entity &#123;, heading\n# Title",
            "https://github.com/example-org/example-app (a repo, not an issue)",
            f"https://github.com/{t.SOURCE_REPO}/commit/abc and /pull/3 of this repo",
            "`@thread` and ``a `#1` b`` are code",
            "```\n@thread #4 example-org/example-app#1\n```",
            "~~~~\n@thread\n~~~\nstill code\n~~~~",
        ]:
            self.assertEqual(t.neutralize(text), (text, 0), text)

    def test_after_a_fence_closes_prose_is_checked_again(self):
        self.check("```\n@a\n```\n@thread", "```\n@a\n```\n`@thread`", 1)

    def test_emphasis_and_punctuation_dont_hide_references(self):
        for text, want in [
            ("_@octocat_", "_`@octocat`_"),
            ("x.@octocat", "x.`@octocat`"),
            ("a-@octocat", "a-`@octocat`"),
            ("npm/@octocat", "npm/`@octocat`"),
            ("_#1_", "_`#1`_"),
            ("_cli/cli#1_", "_`cli/cli#1`_"),
            ("**@bob** (@bob)", "**`@bob`** (`@bob`)"),
        ]:
            self.assertEqual(t.neutralize(text)[0], want, text)
        for text in ["a@b.com", "#fff", "##12", "T-ab12#3"]:
            self.assertEqual(t.neutralize(text), (text, 0), text)

    def test_code_spans_across_lines_stay_code(self):
        self.check("`foo\n@bar` baz @qux", "`foo\n@bar` baz `@qux`", 1)
        # A stray backtick in one list item doesn't pair with the next one's.
        self.check("- a ` b\n- @bob `c`", "- a ` b\n- `@bob` `c`", 1)
        self.check("# Title `x\n@bob `y`", "# Title `x\n`@bob` `y`", 1)

    def test_link_text_is_prose(self):
        self.check(
            "[ping @bob](https://github.com/example-org/example-app/issues/4)",
            "ping `@bob` (`https://github.com/example-org/example-app/issues/4`)",
            2,
        )
        self.check(
            f"[see #3](https://github.com/{t.SOURCE_REPO}/commit/abc)",
            f"[see `#3`](https://github.com/{t.SOURCE_REPO}/commit/abc)",
            1,
        )
        self.assertTrue(t.outside_issue("https://www.github.com/Example-Org/x/pull/1"))

    def test_kinds_are_counted(self):
        kinds = []
        t.neutralize("@a o/r#1 #2 #3", kinds)
        self.assertEqual(kinds, ["mention", "xref", "num", "num"])

    def test_bodies_and_titles_are_neutralized(self):
        tk = task(
            title="Mention a plugin (@plugin:<id>)",
            description="Like o/r#5.",
            comments=[{"at": 1795310500, "by": "Ada Example", "text": "Done in #41."}],
        )
        spec = t.build_specs({"T-ab12": tk}, {}, "M", "o/r", SHA)[0]
        self.assertEqual(spec.title, "Mention a plugin (`@plugin`:<id>)")
        self.assertIn("Like `o/r#5`.", spec.body)
        self.assertIn("Done in `#41`.", spec.body)
        self.assertEqual(t.leftovers(spec), [])


if __name__ == "__main__":
    unittest.main()
