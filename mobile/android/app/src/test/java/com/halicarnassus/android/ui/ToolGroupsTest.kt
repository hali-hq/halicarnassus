package com.halicarnassus.android.ui

import com.halicarnassus.core.ItemBody
import com.halicarnassus.core.ItemView
import com.halicarnassus.core.ToolOutputView
import com.halicarnassus.core.ToolView
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class ToolGroupsTest {
    private val ok = GroupItemKind.Call(ToolCallStatus.Ok)
    private val run = GroupItemKind.Call(ToolCallStatus.Running)
    private val bad = GroupItemKind.Call(ToolCallStatus.Failed)
    private val ask = GroupItemKind.Call(ToolCallStatus.Pending)
    private val quiet = GroupItemKind.Quiet
    private val text = GroupItemKind.Other

    private fun defaultRows(kinds: List<GroupItemKind>): List<TranscriptRow> =
        buildTranscriptRows(kinds.size, findToolGroups(kinds)) { _, defaultFolded -> defaultFolded }

    @Test
    fun groupsIncludeLeadingInterveningAndTrailingThoughts() {
        val kinds = listOf(text, quiet, ok, quiet, ok, ok, quiet, text, ok, text)
        assertEquals(
            listOf(ToolGroup(items = 1..6, lastCall = 5, count = 3, status = ToolCallStatus.Ok)),
            findToolGroups(kinds),
        )
    }

    @Test
    fun anUnknownItemDoesntSplitAGroup() {
        fun item(id: Long, body: ItemBody) = ItemView(id = id, ix = id, at = null, body = body)
        fun call(id: Long) = item(
            id,
            ItemBody.Tool(
                ToolView(
                    name = "Bash",
                    summary = "ls",
                    input = "",
                    output = ToolOutputView(text = "ok", error = false, truncated = false),
                    permission = null,
                    questions = emptyList(),
                    answers = emptyList(),
                    images = emptyList(),
                    imageCaptions = emptyList(),
                    halCall = null,
                    preview = null,
                ),
            ),
        )
        val rows = transcriptRows(listOf(call(0), item(1, ItemBody.Unknown), call(2)), emptyMap())
        val group = ToolGroup(items = 0..2, lastCall = 2, count = 2, status = ToolCallStatus.Ok)
        assertEquals(listOf(TranscriptRow.Header(group, folded = true)), rows)
    }

    @Test
    fun aGroupCountsTheThoughtsWithTextInIt() {
        val thought = GroupItemKind.Thought
        val groups = findToolGroups(listOf(thought, ok, quiet, ok, thought, text, quiet, ok, ok))
        assertEquals(listOf(2, 0), groups.map { it.thoughts })
        // A thought groups as a quiet item does.
        assertEquals(groups.map { it.items }, findToolGroups(listOf(quiet, ok, quiet, ok, quiet, text, quiet, ok, ok)).map { it.items })
    }

    @Test
    fun aLoneCallIsNoGroup() {
        assertTrue(findToolGroups(listOf(quiet, ok, quiet, text, quiet, ok, quiet)).isEmpty())
    }

    @Test
    fun liveAndFailedGroupsStartFolded() {
        val cases = listOf(
            listOf(ok, quiet, run) to ToolCallStatus.Running,
            listOf(bad, quiet, ok) to ToolCallStatus.Failed,
        )
        for ((kinds, status) in cases) {
            val group = ToolGroup(items = 0..2, lastCall = 2, count = 2, status = status)
            assertEquals(listOf(TranscriptRow.Header(group, folded = true)), defaultRows(kinds))
        }
    }

    @Test
    fun pendingApprovalStartsOpenEvenAfterAFailure() {
        val group = ToolGroup(items = 0..1, lastCall = 1, count = 2, status = ToolCallStatus.Pending)
        assertEquals(
            listOf(
                TranscriptRow.Header(group, folded = false),
                TranscriptRow.Item(0),
                TranscriptRow.Item(1),
            ),
            defaultRows(listOf(bad, ask)),
        )
    }

    @Test
    fun expandedGroupStaysOpenAsItGrows() {
        val snapshots = listOf(
            listOf(quiet, ok, run),
            listOf(quiet, ok, ok, quiet),
            listOf(quiet, ok, ok, quiet, bad, run),
        )
        for (kinds in snapshots) {
            val groups = findToolGroups(kinds)
            val open = buildTranscriptRows(kinds.size, groups) { first, defaultFolded ->
                first != 0 && defaultFolded
            }
            val header = open.first() as TranscriptRow.Header
            assertEquals(false, header.folded)
            assertEquals(kinds.size + 1, open.size)
        }
    }

    @Test
    fun userCanManuallyFoldAPendingGroup() {
        val kinds = listOf(ok, ask)
        val groups = findToolGroups(kinds)
        val folded = buildTranscriptRows(kinds.size, groups) { _, _ -> true }
        assertEquals(
            listOf(TranscriptRow.Header(groups.single(), folded = true)),
            folded,
        )
    }

    @Test
    fun multipleGroupsSeparatedByMessagesStayIndependent() {
        val kinds = listOf(ok, ok, text, ok, bad, ok)
        val groups = findToolGroups(kinds)
        assertEquals(2, groups.size)
        assertEquals(ToolGroup(0..1, lastCall = 1, count = 2, status = ToolCallStatus.Ok), groups[0])
        assertEquals(ToolGroup(3..5, lastCall = 5, count = 3, status = ToolCallStatus.Failed), groups[1])
        // Expand only the first group; second stays folded.
        val rows = buildTranscriptRows(kinds.size, groups) { first, defaultFolded ->
            if (first == 0) false else defaultFolded
        }
        assertEquals(
            listOf(
                TranscriptRow.Header(groups[0], folded = false),
                TranscriptRow.Item(0),
                TranscriptRow.Item(1),
                TranscriptRow.Item(2),
                TranscriptRow.Header(groups[1], folded = true),
            ),
            rows,
        )
    }
}
