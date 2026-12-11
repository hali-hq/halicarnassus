package com.halicarnassus.android.ui

import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.ThreadInfo
import java.time.ZoneOffset
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class NowRowsTest {
    private fun thread(
        id: String,
        updatedAt: Long = 10,
        parent: String? = null,
        running: Boolean = false,
        needsInput: Boolean = false,
        unseen: Boolean = false,
        asked: ULong? = null,
        background: Boolean = false,
        bgCommands: Int = 0,
        title: String = id,
    ) = ThreadInfo(
        id = id, title = title, project = "/p", cwd = "/p", branch = null, running = running,
        needsInput = needsInput, pendingQuestion = false, bgAgents = 0, bgCommands = bgCommands,
        unseen = unseen, asked = asked, background = background, updatedAt = updatedAt, parent = parent,
        model = null, modelId = null, modelName = null, effort = null, effortLevels = emptyList(),
        mode = null, context = null, outbox = emptyList(),
    )

    private fun now(
        vararg threads: ThreadInfo,
        query: String = "",
        today: Long = 100,
        dismissed: (ThreadInfo) -> Boolean = { false },
        showWorkers: Boolean = true,
    ): NowList {
        val all = threads.associateBy { it.id }
        val project = ProjectInfo(path = "/p", name = "p", icon = null, threads = threads.map { it.id }, git = null)
        return nowRows(project, all, query, today, dismissed, showWorkers)
    }

    private fun NowList.ids(): List<Pair<NowGroup, List<String>>> = groups.map { (g, rows) -> g to rows.map { it.thread.id } }

    @Test
    fun threadsGoInTheFirstGroupThatFitsInTheMacsOrder() {
        val list = now(
            thread("wait", needsInput = true, asked = 3u),
            thread("ask", asked = 4u, unseen = true, bgCommands = 1),
            thread("run", running = true, unseen = true),
            thread("tasks", bgCommands = 2),
            thread("done", unseen = true),
            thread("today", updatedAt = 150),
            thread("old", updatedAt = 50),
            thread("older", updatedAt = 40),
        )
        assertEquals(
            listOf(
                NowGroup.NEEDS_YOU to listOf("wait"),
                NowGroup.ASKED to listOf("ask"),
                NowGroup.WORKING to listOf("run", "tasks"),
                NowGroup.FINISHED to listOf("done"),
                NowGroup.TODAY to listOf("today"),
            ),
            list.ids(),
        )
        assertEquals(2, list.older)
    }

    @Test
    fun aDismissedQuestionFallsThroughAndANewOneShowsAgain() {
        val asked = thread("ask", asked = 4u, unseen = true)
        val dismissed: (ThreadInfo) -> Boolean = { it.asked == 4uL }
        assertEquals(listOf(NowGroup.FINISHED to listOf("ask")), now(asked, dismissed = dismissed).ids())
        assertEquals(listOf(NowGroup.ASKED to listOf("ask")), now(asked.copy(asked = 9u), dismissed = dismissed).ids())
        // A new turn clears the question: it's working again.
        assertEquals(listOf(NowGroup.WORKING to listOf("ask")), now(asked.copy(asked = null, running = true)).ids())
    }

    @Test
    fun anOlderMacWithoutQuestionsHasNoAskedGroup() {
        val list = now(thread("a", unseen = true), thread("b", running = true))
        assertTrue(list.groups.none { it.first == NowGroup.ASKED })
    }

    @Test
    fun backgroundWorkersRollUpIntoTheirCoordinator() {
        val list = now(
            thread("coord", updatedAt = 20),
            thread("w1", parent = "coord", background = true, running = true),
            thread("w2", parent = "w1", background = true, unseen = true),
            thread("ask-w", parent = "coord", background = true, needsInput = true),
            thread("fork", parent = "coord", unseen = true),
        )
        // The coordinator works for its running worker; a waiting worker keeps its own row;
        // a finished background worker tells its coordinator, not the user; a fork has its own row.
        assertEquals(
            listOf(
                NowGroup.NEEDS_YOU to listOf("ask-w"),
                NowGroup.WORKING to listOf("coord"),
                NowGroup.FINISHED to listOf("fork"),
            ),
            list.ids(),
        )
        assertEquals(0, list.older)
    }

    @Test
    fun hiddenWorkersLeaveOnlyTheWaitingOnesAndTheCoordinatorWorking() {
        val threads = arrayOf(
            thread("coord", updatedAt = 150),
            thread("run", parent = "coord", running = true, background = true),
            thread("ask", parent = "coord", needsInput = true, background = true),
            thread("done", parent = "coord", unseen = true, background = true, updatedAt = 150),
            // Its coordinator isn't listed: it would keep a row of its own.
            thread("orphan", parent = "gone", running = true, background = true),
            thread("fork", parent = "coord", unseen = true),
        )
        val hidden = now(*threads, showWorkers = false)
        assertEquals(
            listOf(
                NowGroup.NEEDS_YOU to listOf("ask"),
                NowGroup.WORKING to listOf("coord"),
                NowGroup.FINISHED to listOf("fork"),
            ),
            hidden.ids(),
        )
        assertEquals(emptyMap<String, List<ThreadInfo>>(), hidden.workers)
        // Shown again: nested under the coordinator, and the orphan has its row back.
        val shown = now(*threads)
        assertEquals(listOf("run", "ask"), shown.workers["coord"]?.map { it.id })
        assertTrue(shown.ids().any { (g, ids) -> g == NowGroup.WORKING && "orphan" in ids })
    }

    @Test
    fun aCoordinatorListsItsLiveWorkersUnderIt() {
        val list = now(
            thread("coord", updatedAt = 20),
            thread("run", parent = "coord", background = true, running = true, updatedAt = 12),
            thread("tasks", parent = "coord", background = true, bgCommands = 1, updatedAt = 15),
            thread("deep", parent = "run", background = true, running = true, updatedAt = 11),
            thread("ask-w", parent = "coord", background = true, needsInput = true, updatedAt = 13),
            thread("done", parent = "coord", background = true, unseen = true, updatedAt = 30),
            thread("fork", parent = "coord", running = true),
        )
        // A finished worker isn't listed; a waiting one is in Needs you and under its
        // coordinator; a worker's own worker goes under the coordinator; a fork isn't nested.
        assertEquals(
            listOf(NowGroup.NEEDS_YOU to listOf("ask-w"), NowGroup.WORKING to listOf("coord", "fork")),
            list.ids(),
        )
        assertEquals(mapOf("coord" to listOf("tasks", "ask-w", "run", "deep")), list.workers.mapValues { (_, w) -> w.map { it.id } })
    }

    @Test
    fun anAskedCoordinatorNestsNothingUntilItsQuestionIsDismissed() {
        val threads = arrayOf(
            thread("coord", asked = 5u),
            thread("w", parent = "coord", background = true, running = true),
        )
        val asked = now(*threads)
        assertEquals(listOf(NowGroup.ASKED to listOf("coord")), asked.ids())
        assertEquals(emptyMap<String, List<ThreadInfo>>(), asked.workers)
        val dismissed = now(*threads, dismissed = { it.id == "coord" })
        assertEquals(listOf(NowGroup.WORKING to listOf("coord")), dismissed.ids())
        assertEquals(mapOf("coord" to listOf("w")), dismissed.workers.mapValues { (_, w) -> w.map { it.id } })
    }

    @Test
    fun aWorkerWhoseCoordinatorIsntListedKeepsItsOwnRow() {
        val list = now(thread("w", parent = "gone", background = true, running = true))
        assertEquals(listOf(NowGroup.WORKING to listOf("w")), list.ids())
        assertEquals(emptyMap<String, List<ThreadInfo>>(), list.workers)
    }

    @Test
    fun nestedWorkersGoThroughTheSearchToo() {
        val threads = arrayOf(
            thread("coord", title = "Build feature"),
            thread("a", title = "Build stage one", parent = "coord", background = true, running = true),
            thread("b", title = "Review", parent = "coord", background = true, running = true),
        )
        assertEquals(mapOf("coord" to listOf("a")), now(*threads, query = "build").workers.mapValues { (_, w) -> w.map { it.id } })
        // Not under a coordinator the search hides.
        assertEquals(emptyMap<String, List<ThreadInfo>>(), now(*threads, query = "review").workers)
    }

    @Test
    fun searchFiltersWithinNowAndTheOlderCount() {
        val list = now(
            thread("a", title = "Fix login", unseen = true),
            thread("b", title = "Write docs", unseen = true),
            thread("c", title = "Fix old bug", updatedAt = 1),
            thread("d", title = "Old docs", updatedAt = 1),
            query = "fix",
        )
        assertEquals(listOf(NowGroup.FINISHED to listOf("a")), list.ids())
        assertEquals(1, list.older)
        assertEquals(NowList(emptyList(), 0), now(thread("a"), query = "zzz"))
    }

    @Test
    fun askedNeedsAnUndismissedQuestionAndNoTurn() {
        assertTrue(isAsked(thread("a", asked = 1u)) { false })
        assertFalse(isAsked(thread("a", asked = 1u)) { true })
        assertFalse(isAsked(thread("a", asked = 1u, running = true)) { false })
        assertFalse(isAsked(thread("idle")) { false })
    }

    @Test
    fun dismissalsAreKeptPerMacThreadAndQuestionAndPrunedOnlyWhenTold() {
        var saved: Set<String> = emptySet()
        val store = DismissedQuestions(load = { emptySet() }, save = { saved = it })
        val t = thread("t", asked = 5u)
        store.dismiss("mac1", t)
        assertTrue(DismissedQuestions.isDismissed(store.keys.value, "mac1", t))
        assertFalse(DismissedQuestions.isDismissed(store.keys.value, "mac2", t))
        assertFalse(DismissedQuestions.isDismissed(store.keys.value, "mac1", t.copy(asked = 6u)))
        assertEquals(store.keys.value, saved)
        // A thread the Mac no longer lists, or a Mac that's gone, takes it along; others stay.
        store.dismiss("mac1", thread("u", asked = 1u))
        store.forgetThreads("mac1", listOf("gone", "t"))
        assertFalse(DismissedQuestions.isDismissed(store.keys.value, "mac1", t))
        assertTrue(DismissedQuestions.isDismissed(store.keys.value, "mac1", thread("u", asked = 1u)))
        store.retainHosts(setOf("mac2"))
        assertTrue(store.keys.value.isEmpty())
        // Mark as asked brings it back.
        store.dismiss("mac1", t)
        store.restore("mac1", "t")
        assertFalse(DismissedQuestions.isDismissed(store.keys.value, "mac1", t))
    }

    @Test
    fun todayStartsAtLocalMidnight() {
        // 2026-12-10 15:00 UTC.
        assertEquals(1_796_860_800L, startOfToday(1_796_914_800_000L, ZoneOffset.UTC))
    }

    @Test
    fun theViewIsRememberedPerProjectAndNowIsTheDefault() {
        val prefs = ProjectTabPrefs(load = { emptyMap() }, save = { _, _ -> })
        assertEquals(ThreadsView.NOW, prefs.view(prefs.values.value, "mac", "/p"))
        prefs.setView("mac", "/p", ThreadsView.ALL)
        assertEquals(ThreadsView.ALL, prefs.view(prefs.values.value, "mac", "/p"))
        assertEquals(ThreadsView.NOW, prefs.view(prefs.values.value, "mac", "/q"))
        prefs.retainHosts(emptySet())
        assertEquals(ThreadsView.NOW, prefs.view(prefs.values.value, "mac", "/p"))
    }
}
