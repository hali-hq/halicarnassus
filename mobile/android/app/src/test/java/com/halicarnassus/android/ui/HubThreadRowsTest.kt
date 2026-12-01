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
