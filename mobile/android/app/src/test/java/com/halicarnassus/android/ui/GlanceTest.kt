package com.halicarnassus.android.ui

import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.ThreadInfo
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class GlanceTest {
    private fun thread(
        id: String,
        project: String = "/p",
        updatedAt: Long = 10,
        parent: String? = null,
        running: Boolean = false,
        needsInput: Boolean = false,
        unseen: Boolean = false,
        asked: ULong? = null,
        background: Boolean = false,
        statusLine: String? = null,
        turnStartedAt: Long? = null,
    ) = ThreadInfo(
        id = id, title = id, project = project, cwd = project, branch = null, running = running,
        needsInput = needsInput, pendingQuestion = false, bgAgents = 0, bgCommands = 0,
        unseen = unseen, asked = asked, background = background, updatedAt = updatedAt, parent = parent,
        model = null, modelId = null, modelName = null, effort = null, effortLevels = emptyList(),
        mode = null, context = null, outbox = emptyList(), statusLine = statusLine, turnStartedAt = turnStartedAt,
    )

    private fun source(host: String, vararg threads: ThreadInfo): GlanceSource {
        val projects = threads.groupBy { it.project }.map { (path, ts) ->
            ProjectInfo(path = path, name = path.removePrefix("/"), icon = null, threads = ts.map { it.id }, git = null)
        }
        return GlanceSource(host, "Mac $host", projects, threads.associateBy { it.id })
    }

    private fun GlanceList.ids() = groups.map { (g, rows) -> g to rows.map { "${it.hostId}:${it.thread.id}" } }

    @Test
    fun activeThreadsOfEveryProjectAndComputerGoInNowsGroupsAndNothingElse() {
        val list = glanceList(
            listOf(
                source("a", thread("wait", needsInput = true), thread("run", project = "/q", running = true, updatedAt = 30), thread("idle")),
                source("b", thread("done", unseen = true), thread("ask", asked = 4u), thread("run2", running = true, updatedAt = 20)),
            ),
        )
        assertEquals(
            listOf(
                NowGroup.NEEDS_YOU to listOf("a:wait"),
                NowGroup.ASKED to listOf("b:ask"),
                NowGroup.WORKING to listOf("a:run", "b:run2"),
                NowGroup.FINISHED to listOf("b:done"),
            ),
            list.ids(),
        )
        // Rows name their computer only when there's more than one.
        assertEquals("Mac a", list.groups[0].second[0].computer)
        assertEquals("q", list.groups[2].second[0].projectName)
        assertNull(glanceList(listOf(source("a", thread("w", needsInput = true)))).groups[0].second[0].computer)
    }

    @Test
    fun aDismissedQuestionLeavesAskedYouOnThatComputerOnly() {
        val list = glanceList(
            listOf(source("a", thread("ask", asked = 4u)), source("b", thread("ask", asked = 4u))),
            dismissed = { host, _ -> host == "a" },
        )
        assertEquals(listOf(NowGroup.ASKED to listOf("b:ask")), list.ids())
    }

    @Test
    fun workersShowOnlyWhenAskedAndAWaitingOneAlways() {
        val threads = arrayOf(
            thread("boss", running = true),
            thread("w1", parent = "boss", background = true, running = true),
            thread("w2", parent = "boss", background = true, needsInput = true),
        )
        val hidden = glanceList(listOf(source("a", *threads)))
        assertEquals(
            listOf(NowGroup.NEEDS_YOU to listOf("a:w2"), NowGroup.WORKING to listOf("a:boss")),
            hidden.ids(),
        )
        assertTrue(hidden.groups[1].second[0].workers.isEmpty())
        val shown = glanceList(listOf(source("a", *threads)), showWorkers = true)
        assertEquals(listOf("w1", "w2"), shown.groups[1].second[0].workers.map { it.id }.sorted())
    }

    @Test
    fun aRunningTurnShowsItsTimeAndAnIdleRowItsAge() {
        val nowMs = 1_000_000_000L
        val running = thread("r", running = true, updatedAt = 999_990, turnStartedAt = nowMs - 5 * 60_000)
        assertEquals("5m", glanceTime(running, nowMs))
        assertEquals("now", glanceTime(thread("i", updatedAt = nowMs / 1000 - 10), nowMs))
        assertEquals("2h", glanceTime(thread("i", updatedAt = nowMs / 1000 - 2 * 3600), nowMs))
    }

    @Test
    fun aRowWithoutALineSaysWhatItsGroupMeans() {
        assertEquals(com.halicarnassus.android.R.string.glance_line_permission, glanceFallback(NowGroup.NEEDS_YOU, thread("w", needsInput = true)))
        assertEquals(com.halicarnassus.android.R.string.glance_line_working, glanceFallback(NowGroup.WORKING, thread("r")))
        assertEquals(com.halicarnassus.android.R.string.glance_line_finished, glanceFallback(NowGroup.FINISHED, thread("d")))
    }
}
