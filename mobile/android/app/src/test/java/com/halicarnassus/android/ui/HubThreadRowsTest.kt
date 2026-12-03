package com.halicarnassus.android.ui

import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.ThreadInfo
import java.time.ZoneId
import java.time.ZoneOffset
import java.time.ZonedDateTime
import java.util.Locale
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class HubThreadRowsTest {
    private fun thread(
        id: String,
        title: String?,
        updatedAt: Long,
        project: String = "/p",
        parent: String? = null,
        running: Boolean = false,
        needsInput: Boolean = false,
        unseen: Boolean = false,
        branch: String? = null,
        modelName: String? = null,
    ) = ThreadInfo(
        id = id, title = title, project = project, cwd = project, branch = branch, running = running,
        needsInput = needsInput, pendingQuestion = false, bgAgents = 0, bgCommands = 0,
        unseen = unseen, background = false, updatedAt = updatedAt, parent = parent, model = null,
        modelId = null, modelName = modelName, effort = null, effortLevels = emptyList(),
        mode = null, context = null, outbox = emptyList(),
    )

    private fun project(path: String, vararg ids: String) =
        ProjectInfo(path = path, name = path.trimStart('/'), icon = null, threads = ids.toList(), git = null)

    private val all = listOf(
        thread("a", "Fix wake freeze", 50, needsInput = true, branch = "t-gz74"),
        thread("b", "Android notifications", 40, running = true, modelName = "Opus 5.5"),
        thread("c", "Child of b", 45, parent = "b"),
        thread("d", "background panel", 10, unseen = true),
        thread("e", "Old idea", 5),
    ).associateBy { it.id }
    private val p = project("/p", "a", "b", "d", "e")

    @Test
    fun theDefaultViewOrdersByRecentSubtreeActivityWithChildrenCollapsedByDefault() {
        // Default: subthreads are collapsed under their parent.
        val collapsed = hubThreadRows(p, all, "", ThreadSort.RECENT, activeOnly = false)
        assertEquals(listOf("a", "b", "d", "e"), collapsed.map { it.thread.id })
        assertEquals(1, collapsed[1].hidden)

        // Expanded: children appear indented under their parent.
        val rows = hubThreadRows(p, all, "", ThreadSort.RECENT, activeOnly = false, expanded = setOf("b"))
        assertEquals(listOf("a", "b", "c", "d", "e"), rows.map { it.thread.id })
        assertEquals(listOf(0, 0, 1, 0, 0), rows.map { it.depth })

        // New activity in a later thread or a subthread lifts it (and its parent) to the top, even when collapsed.
        val updated = all + mapOf(
            "d" to all.getValue("d").copy(updatedAt = 60),
            "c" to all.getValue("c").copy(updatedAt = 70),
        )
        val reorderedCollapsed = hubThreadRows(p, updated, "", ThreadSort.RECENT, activeOnly = false)
        assertEquals(listOf("b", "d", "a", "e"), reorderedCollapsed.map { it.thread.id })

        val reordered = hubThreadRows(p, updated, "", ThreadSort.RECENT, activeOnly = false, expanded = setOf("b"))
        assertEquals(listOf("b", "c", "d", "a", "e"), reordered.map { it.thread.id })
        assertEquals(listOf(0, 1, 0, 0, 0), reordered.map { it.depth })
    }

    @Test
    fun searchMatchesTitleBranchAndModelIgnoringCaseAndFlattens() {
        assertEquals(listOf("a"), hubThreadRows(p, all, "GZ74", ThreadSort.RECENT, false).map { it.thread.id })
        assertEquals(listOf("b"), hubThreadRows(p, all, "opus", ThreadSort.RECENT, false).map { it.thread.id })
        val child = hubThreadRows(p, all, "child", ThreadSort.RECENT, false)
        assertEquals(listOf("c" to 0), child.map { it.thread.id to it.depth })
    }

    @Test
    fun activeOnlyKeepsWaitingRunningAndUnseen() {
        val rows = hubThreadRows(p, all, "", ThreadSort.RECENT, activeOnly = true)
        assertEquals(listOf("a", "b", "d"), rows.map { it.thread.id })
    }

    @Test
    fun sortsOrderAsNamed() {
        fun ids(sort: ThreadSort) = hubThreadRows(p, all, "", sort, false).map { it.thread.id }
        assertEquals(listOf("a", "c", "b", "d", "e"), ids(ThreadSort.NEEDS_INPUT))
        assertEquals(listOf("b", "a", "c", "d", "e"), ids(ThreadSort.RUNNING_FIRST))
        assertEquals(listOf("b", "d", "c", "a", "e"), ids(ThreadSort.NAME))
    }

    @Test
    fun needsInputListsWaitingThreadsAcrossProjectsNewestFirst() {
        val more = all + listOf(
            thread("x", "Site copy", 70, project = "/w", needsInput = true),
            thread("y", "Quiet", 80, project = "/w"),
        ).associateBy { it.id }
        val w = project("/w", "x", "y")
        val waiting = needsInputThreads(listOf(p, w), more)
        assertEquals(listOf("x" to "/w", "a" to "/p"), waiting.map { it.first.id to it.second.path })
    }

    @Test
    fun hasBackgroundWorkShowsWhenIdleOrUnseenAndHidesWhileRunning() {
        val idle = thread("t1", "Idle", 10)
        assertFalse(hasBackgroundWork(idle))
        assertTrue(hasBackgroundWork(idle.copy(bgCommands = 1)))
        assertTrue(hasBackgroundWork(idle.copy(bgAgents = 1)))
        // Orthogonal to unseen: a finished turn with a running dev server still shows chips.
        assertTrue(hasBackgroundWork(idle.copy(unseen = true, bgCommands = 1)))
        // While an active turn runs, background chips are suppressed.
        assertFalse(hasBackgroundWork(idle.copy(running = true, bgCommands = 1, bgAgents = 1)))
    }

    @Test
    fun subthreadsDefaultToCollapsedExceptBusyOnesAndExpandSelectively() {
        val treeThreads = listOf(
            thread("a", "Parent A", 80),
            thread("a1", "Child A1", 70, parent = "a"),
            thread("a2", "Child A2", 60, parent = "a"),
            thread("a21", "Grandchild A21", 50, parent = "a2"),
            thread("a22", "Grandchild A22", 40, parent = "a2"),
            thread("b", "Parent B", 30),
            thread("b1", "Child B1", 20, parent = "b"),
        ).associateBy { it.id }
        val proj = project("/p", "a", "b")
        fun summary(rows: List<ThreadRow>) = rows.map { Triple(it.thread.id, it.subthreads, it.hidden) }

        // Default (nothing expanded): whole subtrees are collapsed and counted.
        val defaultCollapsed = hubThreadRows(proj, treeThreads, "", ThreadSort.RECENT, activeOnly = false)
        assertEquals(listOf(Triple("a", 4, 4), Triple("b", 1, 1)), summary(defaultCollapsed))
        assertTrue(defaultCollapsed[0].isFolded)

        // Expanding a shows its direct children while keeping nested a2 collapsed.
        val expandedA = hubThreadRows(
            proj,
            treeThreads,
            "",
            ThreadSort.RECENT,
            activeOnly = false,
            expanded = setOf("a"),
        )
        assertEquals(
            listOf(
                Triple("a", 4, 0),
                Triple("a1", 0, 0),
                Triple("a2", 2, 2),
                Triple("b", 1, 1),
            ),
            summary(expandedA),
        )
        assertFalse(expandedA[0].isFolded)
        assertTrue(expandedA[2].isFolded)

        // Expanding a, a2, and b shows every row with zero hidden.
        val expandedAll = hubThreadRows(
            proj,
            treeThreads,
            "",
            ThreadSort.RECENT,
            activeOnly = false,
            expanded = setOf("a", "a2", "b"),
        )
        assertEquals(Triple("a", 4, 0), summary(expandedAll)[0])
        assertEquals(Triple("a2", 2, 0), summary(expandedAll)[2])
        assertEquals(7, expandedAll.size)

        // A running or waiting grandchild stays visible under a collapsed parent along with
        // its ancestor, and each ancestor counts what is still hidden under it.
        val withRunning = treeThreads + ("a21" to treeThreads.getValue("a21").copy(running = true))
        val keptRunning = hubThreadRows(proj, withRunning, "", ThreadSort.RECENT, activeOnly = false)
        assertEquals(
            listOf(
                Triple("a", 4, 2),
                Triple("a2", 2, 1),
                Triple("a21", 0, 0),
                Triple("b", 1, 1),
            ),
            summary(keptRunning),
        )

        val withWaiting = treeThreads + ("a21" to treeThreads.getValue("a21").copy(needsInput = true))
        val keptWaiting = hubThreadRows(proj, withWaiting, "", ThreadSort.RECENT, activeOnly = false)
        assertEquals(summary(keptRunning), summary(keptWaiting))

        // Search, activeOnly, and other sorts ignore folds and flatten.
        val searched = hubThreadRows(proj, treeThreads, "Grandchild", ThreadSort.RECENT, activeOnly = false)
        assertEquals(listOf(Triple("a21", 0, 0), Triple("a22", 0, 0)), summary(searched))
    }

    @Test
    fun expandingAThreadAlsoExpandsItsAncestorsAndPrunesGoneThreads() {
        val treeThreads = listOf(
            thread("a", "Parent A", 80),
            thread("a2", "Child A2", 60, parent = "a"),
            thread("a21", "Grandchild A21", 50, parent = "a2"),
            thread("b", "Parent B", 30),
        ).associateBy { it.id }

        // Expanding a2 also expands its ancestor a, and prunes stale ids.
        val afterExpand = updateExpandedThreads(setOf("stale"), "a2", expand = true, threads = treeThreads)
        assertEquals(setOf("a", "a2"), afterExpand)

        // Collapsing a removes a while leaving a2's own expanded state intact.
        val afterCollapse = updateExpandedThreads(afterExpand, "a", expand = false, threads = treeThreads)
        assertEquals(setOf("a2"), afterCollapse)

        // A parent cycle doesn't loop.
        val cyclic = listOf(
            thread("x", "X", 10, parent = "y"),
            thread("y", "Y", 10, parent = "x"),
        ).associateBy { it.id }
        assertEquals(setOf("x", "y"), updateExpandedThreads(emptySet(), "x", expand = true, threads = cyclic))
    }
}

class ResolveProjectForThreadTest {
    private fun thread(project: String, cwd: String) = ThreadInfo(
        id = "t", title = null, project = project, cwd = cwd, branch = null, running = false,
        needsInput = false, pendingQuestion = false, bgAgents = 0, bgCommands = 0, unseen = false,
        background = false, updatedAt = 0, parent = null, model = null,
        modelId = null, modelName = null, effort = null, effortLevels = emptyList(),
        mode = null, context = null, outbox = emptyList(),
    )

    private fun project(path: String) = ProjectInfo(path = path, name = path, icon = null, threads = emptyList(), git = null)

    private val projects = listOf(project("/repo/hal"), project("/repo/hal/mobile"), project("/repo/site"))

    @Test
    fun aListedProjectWins() {
        assertEquals("/repo/site", resolveProjectForThread(thread("/repo/site", "/elsewhere"), projects))
    }

    @Test
    fun aBlankProjectFallsBackToTheFolderHoldingItsCwd() {
        assertEquals("/repo/hal", resolveProjectForThread(thread("", "/repo/hal/.hal/worktrees/x"), projects))
        assertEquals("/repo/hal/mobile", resolveProjectForThread(thread("", "/repo/hal/mobile/android"), projects))
        assertEquals("/repo/site", resolveProjectForThread(thread("", "/repo/site/"), projects))
    }

    @Test
    fun nothingMatchingOrNotLoadedIsNull() {
        assertEquals(null, resolveProjectForThread(null, projects))
        assertEquals(null, resolveProjectForThread(thread("", "/repo/halicarnassus"), projects))
        assertEquals(null, resolveProjectForThread(thread("/gone", ""), projects))
        assertEquals(null, resolveProjectForThread(thread("/repo/hal", "/repo/hal"), emptyList()))
    }
}

class ShortAgeTest {
    @Test
    fun agesShortenToTheLargestWholeUnitUntilAWeek() {
        val now = 1_000_000L
        assertEquals("now", shortAge(now - 5, now))
        assertEquals("now", shortAge(now + 30, now))
        assertEquals("12m", shortAge(now - 12 * 60, now))
        assertEquals("2h", shortAge(now - 2 * 3600 - 59, now))
        assertEquals("6d", shortAge(now - 6 * 86_400, now))
        assertEquals(null, shortAge(now - 7 * 86_400, now))
    }

    @Test
    fun transcriptTimeMatchesDesktopShortFormsAndRespectsClockFormat() {
        // 2026-11-23 14:32:00 UTC, a Monday.
        val now = 1_795_444_320L
        val utc = ZoneOffset.UTC
        assertEquals("14:31", formatTranscriptTime(now - 60, now, utc, is24Hour = true, locale = Locale.US))
        assertEquals("2:31 PM", formatTranscriptTime(now - 60, now, utc, is24Hour = false, locale = Locale.US))
        assertEquals("Yesterday 14:32", formatTranscriptTime(now - 86_400, now, utc, is24Hour = true, locale = Locale.US))
        assertEquals("Fri 14:32", formatTranscriptTime(now - 3 * 86_400, now, utc, is24Hour = true, locale = Locale.US))
        assertEquals("Oct 24, 14:32", formatTranscriptTime(now - 30 * 86_400, now, utc, is24Hour = true, locale = Locale.US))
        assertEquals("Nov 23 2025, 14:32", formatTranscriptTime(now - 365 * 86_400, now, utc, is24Hour = true, locale = Locale.US))

        // Local midnight decides the day: 14:32 UTC is 01:32 next day at UTC+11;
        // 23:00 UTC the day before is 10:00 there, so it's yesterday.
        val plus11 = ZoneOffset.ofHours(11)
        assertEquals("Yesterday 10:00", formatTranscriptTime(now - 15 * 3600 - 32 * 60, now, plus11, is24Hour = true, locale = Locale.US))
        assertEquals("01:32", formatTranscriptTime(now, now, plus11, is24Hour = true, locale = Locale.US))

        // Weekday/date boundaries (days == 2, 6, 7), future clock skew across midnight (days == -1),
        // year boundary within 6 days, midnight-less DST spring-forward, and out-of-range saturation.
        assertEquals("Sat 14:32", formatTranscriptTime(now - 2 * 86_400, now, utc, is24Hour = true, locale = Locale.US))
        assertEquals("Tue 14:32", formatTranscriptTime(now - 6 * 86_400, now, utc, is24Hour = true, locale = Locale.US))
        assertEquals("Nov 16, 14:32", formatTranscriptTime(now - 7 * 86_400, now, utc, is24Hour = true, locale = Locale.US))
        assertEquals("Nov 24, 00:32", formatTranscriptTime(now + 10 * 3600, now, utc, is24Hour = true, locale = Locale.US))

        val jan2 = ZonedDateTime.of(2027, 1, 2, 10, 0, 0, 0, utc).toEpochSecond()
        val dec30 = ZonedDateTime.of(2026, 12, 30, 14, 32, 0, 0, utc).toEpochSecond()
        assertEquals("Wed 14:32", formatTranscriptTime(dec30, jan2, utc, is24Hour = true, locale = Locale.US))

        // America/Havana springs forward at 00:00 -> 01:00 (2026-03-08).
        val havana = ZoneId.of("America/Havana")
        val dstDay = ZonedDateTime.of(2026, 3, 8, 12, 0, 0, 0, havana).toEpochSecond()
        val afterDst = ZonedDateTime.of(2026, 3, 9, 9, 0, 0, 0, havana).toEpochSecond()
        assertEquals("Yesterday 12:00", formatTranscriptTime(dstDay, afterDst, havana, is24Hour = true, locale = Locale.US))

        // Out-of-range saturated epoch seconds never throw.
        assertEquals("", formatTranscriptTime(Long.MAX_VALUE, now, utc, is24Hour = true, locale = Locale.US))
    }
}
