package com.halicarnassus.android.ui

import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.ThreadInfo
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
    fun theDefaultViewOrdersByRecentSubtreeActivityWithChildrenIndented() {
        val rows = hubThreadRows(p, all, "", ThreadSort.RECENT, activeOnly = false)
        assertEquals(listOf("a", "b", "c", "d", "e"), rows.map { it.thread.id })
        assertEquals(listOf(0, 0, 1, 0, 0), rows.map { it.depth })

        // New activity in a later thread or a subthread lifts it (and its parent) to the top.
        val updated = all + mapOf(
            "d" to all.getValue("d").copy(updatedAt = 60),
            "c" to all.getValue("c").copy(updatedAt = 70),
        )
        val reordered = hubThreadRows(p, updated, "", ThreadSort.RECENT, activeOnly = false)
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
    fun foldedThreadsHideTheirSubthreadsButBusyAndActiveOnes() {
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

        // Nothing folded: every row appears, each knowing how many subthreads sit under it.
        val expanded = hubThreadRows(proj, treeThreads, "", ThreadSort.RECENT, activeOnly = false)
        assertEquals(Triple("a", 4, 0), summary(expanded)[0])
        assertEquals(Triple("a2", 2, 0), summary(expanded)[2])
        assertFalse(expanded[0].isFolded)

        // Folded: whole subtrees hide and are counted.
        val foldedBoth = hubThreadRows(
            proj,
            treeThreads,
            "",
            ThreadSort.RECENT,
            activeOnly = false,
            folded = setOf("a", "b"),
        )
        assertEquals(listOf(Triple("a", 4, 4), Triple("b", 1, 1)), summary(foldedBoth))
        assertTrue(foldedBoth[0].isFolded)

        // Folded further down: only that thread reports hidden subthreads, not its parent.
        val foldedNested = hubThreadRows(
            proj,
            treeThreads,
            "",
            ThreadSort.RECENT,
            activeOnly = false,
            folded = setOf("a2"),
        )
        assertEquals(Triple("a", 4, 0), summary(foldedNested)[0])
        assertEquals(Triple("a2", 2, 2), summary(foldedNested)[2])

        // A running, waiting, or currently open grandchild stays visible along with its parent,
        // and each ancestor counts what the fold above it hid under it.
        val withRunning = treeThreads + ("a21" to treeThreads.getValue("a21").copy(running = true))
        val keptRunning = hubThreadRows(
            proj,
            withRunning,
            "",
            ThreadSort.RECENT,
            activeOnly = false,
            folded = setOf("a"),
        )
        assertEquals(
            listOf(
                Triple("a", 4, 2),
                Triple("a2", 2, 1),
                Triple("a21", 0, 0),
                Triple("b", 1, 0),
                Triple("b1", 0, 0),
            ),
            summary(keptRunning),
        )

        val keptActive = hubThreadRows(
            proj,
            treeThreads,
            "",
            ThreadSort.RECENT,
            activeOnly = false,
            folded = setOf("a"),
            activeThreadId = "a21",
        )
        assertEquals(summary(keptRunning), summary(keptActive))

        // Search, activeOnly, and other sorts ignore folds and flatten.
        val searched = hubThreadRows(
            proj,
            treeThreads,
            "Grandchild",
            ThreadSort.RECENT,
            activeOnly = false,
            folded = setOf("a"),
        )
        assertEquals(listOf(Triple("a21", 0, 0), Triple("a22", 0, 0)), summary(searched))
    }

    @Test
    fun unfoldingAThreadAlsoUnfoldsItsAncestorsAndPrunesGoneThreads() {
        val treeThreads = listOf(
            thread("a", "Parent A", 80),
            thread("a2", "Child A2", 60, parent = "a"),
            thread("a21", "Grandchild A21", 50, parent = "a2"),
            thread("b", "Parent B", 30),
        ).associateBy { it.id }

        val afterFold = updateFoldedThreads(setOf("stale"), "a", fold = true, threads = treeThreads)
        assertEquals(setOf("a"), afterFold)

        val withBoth = updateFoldedThreads(afterFold, "b", fold = true, threads = treeThreads)
        assertEquals(setOf("a", "b"), withBoth)

        // Unfolding a2 also clears its folded ancestor a, leaving b alone.
        val afterUnfold = updateFoldedThreads(withBoth, "a2", fold = false, threads = treeThreads)
        assertEquals(setOf("b"), afterUnfold)

        // A parent cycle doesn't loop.
        val cyclic = listOf(
            thread("x", "X", 10, parent = "y"),
            thread("y", "Y", 10, parent = "x"),
        ).associateBy { it.id }
        assertEquals(emptySet<String>(), updateFoldedThreads(setOf("x", "y"), "x", fold = false, threads = cyclic))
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
}
