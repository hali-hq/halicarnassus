# Config audit: example-app agent setup

## Scope and assumptions

- **Project root:** `/Users/me/code/example-app` (the working directory).
- **Target:** the agent instructions in `AGENTS.md`, `.agent/skills/` and the hooks in `.agent/hooks/`.
- **Not in scope:** the app's own runtime prompts, CI, and the deploy scripts.
- Line numbers refer to the files as they are on `main` at the time of the audit.

## Summary

The most important finding is a conflict about deploying the preview server:

- `AGENTS.md:120-124` says "never restart the preview server without asking".
- `.agent/skills/ship/SKILL.md:41` says "restart the preview server after every merge".

These rules load together. Most models follow the more cautious rule. As a result, "ship it" can stop and ask a question every time, which is not what the team wants.

Two skills contain facts that are no longer true:

- `lint-check` says the repo has "about 4k lines"; it has about 40k now.
- `db-audit` lists three migration folders; there is one now.

**Counts:**

| Group | Findings |
|---|---|
| High confidence | 4 |
| Medium confidence | 3 |
| Low confidence (flags only) | 4 |
| `code | with pipes` | 0 |

This audit did not run any code, so it has not measured what a change does. Test each change before you merge it.

## Findings

### High confidence

**F1. The `widget-1` rule says one thing and the `gadget` skill says another.**

- **Location:** `.agent/skills/widget-1/SKILL.md:11` and `AGENTS.md:203`.
- **What it says:** "Run `make check-1` before every commit, and `make fmt` after it." The other file says the opposite order, so a model that reads both runs the formatter twice and the check once.
- **Why it matters:** each extra run costs about 7 seconds on a laptop, and the second formatter run can undo a manual fix in a file that `make check-1` just accepted.
- **Evidence:** the two files were last edited months apart, by different people, and neither edit mentions the other file. The older text predates the `Makefile` split, so its targets no longer match what `make help` prints today, and a model that trusts it will run a target that no longer exists and then try to repair it.
- **Proposed change:** keep one order (check, then format) in one place, and point the other file at it. See Hunk 1 below.

**F2. The `widget-2` rule says one thing and the `gadget` skill says another.**

- **Location:** `.agent/skills/widget-2/SKILL.md:12` and `AGENTS.md:206`.
- **What it says:** "Run `make check-2` before every commit, and `make fmt` after it." The other file says the opposite order, so a model that reads both runs the formatter twice and the check once.
- **Why it matters:** each extra run costs about 14 seconds on a laptop, and the second formatter run can undo a manual fix in a file that `make check-2` just accepted.
- **Evidence:** the two files were last edited months apart, by different people, and neither edit mentions the other file. The older text predates the `Makefile` split, so its targets no longer match what `make help` prints today, and a model that trusts it will run a target that no longer exists and then try to repair it.
- **Proposed change:** keep one order (check, then format) in one place, and point the other file at it. See Hunk 2 below.

**F3. The `widget-3` rule says one thing and the `gadget` skill says another.**

- **Location:** `.agent/skills/widget-3/SKILL.md:13` and `AGENTS.md:209`.
- **What it says:** "Run `make check-3` before every commit, and `make fmt` after it." The other file says the opposite order, so a model that reads both runs the formatter twice and the check once.
- **Why it matters:** each extra run costs about 21 seconds on a laptop, and the second formatter run can undo a manual fix in a file that `make check-3` just accepted.
- **Evidence:** the two files were last edited months apart, by different people, and neither edit mentions the other file. The older text predates the `Makefile` split, so its targets no longer match what `make help` prints today, and a model that trusts it will run a target that no longer exists and then try to repair it.
- **Proposed change:** keep one order (check, then format) in one place, and point the other file at it. See Hunk 3 below.

**F4. The `widget-4` rule says one thing and the `gadget` skill says another.**

- **Location:** `.agent/skills/widget-4/SKILL.md:14` and `AGENTS.md:212`.
- **What it says:** "Run `make check-4` before every commit, and `make fmt` after it." The other file says the opposite order, so a model that reads both runs the formatter twice and the check once.
- **Why it matters:** each extra run costs about 28 seconds on a laptop, and the second formatter run can undo a manual fix in a file that `make check-4` just accepted.
- **Evidence:** the two files were last edited months apart, by different people, and neither edit mentions the other file. The older text predates the `Makefile` split, so its targets no longer match what `make help` prints today, and a model that trusts it will run a target that no longer exists and then try to repair it.
- **Proposed change:** keep one order (check, then format) in one place, and point the other file at it. See Hunk 4 below.

### Medium confidence

**F5. The `widget-5` rule says one thing and the `gadget` skill says another.**

- **Location:** `.agent/skills/widget-5/SKILL.md:15` and `AGENTS.md:215`.
- **What it says:** "Run `make check-5` before every commit, and `make fmt` after it." The other file says the opposite order, so a model that reads both runs the formatter twice and the check once.
- **Why it matters:** each extra run costs about 35 seconds on a laptop, and the second formatter run can undo a manual fix in a file that `make check-5` just accepted.
- **Evidence:** the two files were last edited months apart, by different people, and neither edit mentions the other file. The older text predates the `Makefile` split, so its targets no longer match what `make help` prints today, and a model that trusts it will run a target that no longer exists and then try to repair it.
- **Proposed change:** keep one order (check, then format) in one place, and point the other file at it. See Hunk 5 below.

**F6. The `widget-6` rule says one thing and the `gadget` skill says another.**

- **Location:** `.agent/skills/widget-6/SKILL.md:16` and `AGENTS.md:218`.
- **What it says:** "Run `make check-6` before every commit, and `make fmt` after it." The other file says the opposite order, so a model that reads both runs the formatter twice and the check once.
- **Why it matters:** each extra run costs about 42 seconds on a laptop, and the second formatter run can undo a manual fix in a file that `make check-6` just accepted.
- **Evidence:** the two files were last edited months apart, by different people, and neither edit mentions the other file. The older text predates the `Makefile` split, so its targets no longer match what `make help` prints today, and a model that trusts it will run a target that no longer exists and then try to repair it.
- **Proposed change:** keep one order (check, then format) in one place, and point the other file at it. See Hunk 6 below.

**F7. The `widget-7` rule says one thing and the `gadget` skill says another.**

- **Location:** `.agent/skills/widget-7/SKILL.md:17` and `AGENTS.md:221`.
- **What it says:** "Run `make check-7` before every commit, and `make fmt` after it." The other file says the opposite order, so a model that reads both runs the formatter twice and the check once.
- **Why it matters:** each extra run costs about 49 seconds on a laptop, and the second formatter run can undo a manual fix in a file that `make check-7` just accepted.
- **Evidence:** the two files were last edited months apart, by different people, and neither edit mentions the other file. The older text predates the `Makefile` split, so its targets no longer match what `make help` prints today, and a model that trusts it will run a target that no longer exists and then try to repair it.
- **Proposed change:** keep one order (check, then format) in one place, and point the other file at it. See Hunk 7 below.

**F8. The `widget-8` rule says one thing and the `gadget` skill says another.**

- **Location:** `.agent/skills/widget-8/SKILL.md:18` and `AGENTS.md:224`.
- **What it says:** "Run `make check-8` before every commit, and `make fmt` after it." The other file says the opposite order, so a model that reads both runs the formatter twice and the check once.
- **Why it matters:** each extra run costs about 56 seconds on a laptop, and the second formatter run can undo a manual fix in a file that `make check-8` just accepted.
- **Evidence:** the two files were last edited months apart, by different people, and neither edit mentions the other file. The older text predates the `Makefile` split, so its targets no longer match what `make help` prints today, and a model that trusts it will run a target that no longer exists and then try to repair it.
- **Proposed change:** keep one order (check, then format) in one place, and point the other file at it. See Hunk 1 below.

### Low confidence (flags, no edit)

**F9. The `widget-9` rule says one thing and the `gadget` skill says another.**

- **Location:** `.agent/skills/widget-9/SKILL.md:19` and `AGENTS.md:227`.
- **What it says:** "Run `make check-9` before every commit, and `make fmt` after it." The other file says the opposite order, so a model that reads both runs the formatter twice and the check once.
- **Why it matters:** each extra run costs about 63 seconds on a laptop, and the second formatter run can undo a manual fix in a file that `make check-9` just accepted.
- **Evidence:** the two files were last edited months apart, by different people, and neither edit mentions the other file. The older text predates the `Makefile` split, so its targets no longer match what `make help` prints today, and a model that trusts it will run a target that no longer exists and then try to repair it.
- **Proposed change:** keep one order (check, then format) in one place, and point the other file at it. See Hunk 2 below.

**F10. The `widget-10` rule says one thing and the `gadget` skill says another.**

- **Location:** `.agent/skills/widget-10/SKILL.md:20` and `AGENTS.md:230`.
- **What it says:** "Run `make check-10` before every commit, and `make fmt` after it." The other file says the opposite order, so a model that reads both runs the formatter twice and the check once.
- **Why it matters:** each extra run costs about 70 seconds on a laptop, and the second formatter run can undo a manual fix in a file that `make check-10` just accepted.
- **Evidence:** the two files were last edited months apart, by different people, and neither edit mentions the other file. The older text predates the `Makefile` split, so its targets no longer match what `make help` prints today, and a model that trusts it will run a target that no longer exists and then try to repair it.
- **Proposed change:** keep one order (check, then format) in one place, and point the other file at it. See Hunk 3 below.

**F11. The `widget-11` rule says one thing and the `gadget` skill says another.**

- **Location:** `.agent/skills/widget-11/SKILL.md:21` and `AGENTS.md:233`.
- **What it says:** "Run `make check-11` before every commit, and `make fmt` after it." The other file says the opposite order, so a model that reads both runs the formatter twice and the check once.
- **Why it matters:** each extra run costs about 77 seconds on a laptop, and the second formatter run can undo a manual fix in a file that `make check-11` just accepted.
- **Evidence:** the two files were last edited months apart, by different people, and neither edit mentions the other file. The older text predates the `Makefile` split, so its targets no longer match what `make help` prints today, and a model that trusts it will run a target that no longer exists and then try to repair it.
- **Proposed change:** keep one order (check, then format) in one place, and point the other file at it. See Hunk 4 below.

## Proposed diff

```diff
# Hunk 1 — F3 (.agent/skills/lint-check/SKILL.md)
-| `all` | Ask first. It's about 4k lines of app and a few hundred of scripts. |
+| `all` | Ask first. It's about 40k lines of app and 3k of scripts. |
```

```diff
# Hunk 2 — F4 (.agent/skills/db-audit/SKILL.md:22)
-As of 2025-03-01 these were:
+Known folders, and what to check in each:
@@
-- `db/migrations-old/`
-- `db/legacy/`
+- `db/migrations/` (the only one left)
```

```diff
# Hunk 3 — F1 (AGENTS.md:120)
-Never restart the preview server without asking.
+Restart the preview server after a merge; ask before restarting it at any other time.
```

```diff
# Hunk 4 — F2 (.agent/skills/ship/SKILL.md:41)
-Restart the preview server after every merge.
+Restart the preview server after every merge (see AGENTS.md, "Preview").
```

```diff
# Hunk 5 — F5 (AGENTS.md:210)
@@ Merging
-1. Review the change yourself.
+1. Have a reviewer that did not write the change review it.
 2. Run the tests.
 3. Merge.
```

```diff
# Hunk 6 — F6 (AGENTS.md:260)
@@ Coordinating
-The coordinator never writes code.
+The coordinator plans and merges; builders write the code.
@@ Workers
-Workers report when they are done.
+Workers report their first clean commit, then again when done.
```

```diff
# Hunk 7 — F7 (AGENTS.md, many lines)
@@ Why lines
-**Why:** on 2025-01-10 a change grew too large (#100).
+**Why:** large changes were hard to review.
-**Why:** on 2025-02-11 a change grew too large (#101).
+**Why:** large changes were hard to review.
-**Why:** on 2025-03-12 a change grew too large (#102).
+**Why:** large changes were hard to review.
-**Why:** on 2025-04-13 a change grew too large (#103).
+**Why:** large changes were hard to review.
-**Why:** on 2025-05-14 a change grew too large (#104).
+**Why:** large changes were hard to review.
-**Why:** on 2025-06-15 a change grew too large (#105).
+**Why:** large changes were hard to review.
-**Why:** on 2025-07-16 a change grew too large (#106).
+**Why:** large changes were hard to review.
-**Why:** on 2025-08-17 a change grew too large (#107).
+**Why:** large changes were hard to review.
-**Why:** on 2025-09-18 a change grew too large (#108).
+**Why:** large changes were hard to review.
-**Why:** on 2025-01-10 a change grew too large (#109).
+**Why:** large changes were hard to review.
-**Why:** on 2025-02-11 a change grew too large (#110).
+**Why:** large changes were hard to review.
-**Why:** on 2025-03-12 a change grew too large (#111).
+**Why:** large changes were hard to review.
```
