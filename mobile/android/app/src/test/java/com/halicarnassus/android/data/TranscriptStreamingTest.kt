package com.halicarnassus.android.data

import com.halicarnassus.core.ItemBody
import com.halicarnassus.core.ItemView
import com.halicarnassus.core.MdBlock
import com.halicarnassus.core.MdSpan
import com.halicarnassus.core.QuestionOptionView
import com.halicarnassus.core.QuestionView
import com.halicarnassus.core.ToolOutputView
import com.halicarnassus.core.ToolView
import com.halicarnassus.core.TranscriptPatch
import org.junit.Assert.assertEquals
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class TranscriptStreamingTest {
    private fun assistant(ix: Long, text: String, streaming: Boolean = true, images: List<String> = emptyList()) =
        ItemView(
            id = 1000L + ix,
            ix = ix,
            at = null,
            body = ItemBody.Assistant(
                blocks = if (text.isEmpty()) {
                    emptyList()
                } else {
                    listOf(MdBlock.Paragraph(listOf(MdSpan(text, false, false, false, false, false, null, null, null, null))))
                },
                streaming = streaming,
                images = images,
            ),
        )

    private fun turnEnd(ix: Long) = ItemView(
        id = 1000L + ix,
        ix = ix,
        at = 1_700_000_000L,
        body = ItemBody.TurnEnd(error = false, subtype = "success", durationMs = 1200L, costUsd = 0.01),
    )

    private fun tool(
        ix: Long,
        running: Boolean,
        images: List<String> = emptyList(),
        questions: List<QuestionView> = emptyList(),
        id: Long = 1000L + ix,
    ) = ItemView(
        id = id,
        ix = ix,
        at = null,
        body = ItemBody.Tool(
            ToolView(
                name = "Read",
                summary = "file.kt",
                input = "{}",
                output = if (running) null else ToolOutputView("ok", error = false, truncated = false),
                permission = null,
                questions = questions,
                answers = emptyList(),
                images = images,
                imageCaptions = images.map { "" },
                halCall = null,
                preview = null,
            ),
        ),
    )

    private fun patch(
        items: List<ItemView>,
        len: Long,
        reset: Boolean = false,
        earlier: Long = 0L,
    ) = TranscriptPatch(
        thread = "t1",
        reset = reset,
        earlier = earlier,
        len = len,
        items = items,
        loaded = true,
        loadingEarlier = false,
        error = null,
    )

    @Test
    fun hundredStreamingTextDeltasCauseZeroStructuralBumpsAndMutateOnlyOneSlot() {
        val state = TranscriptState("t1")
        val initial = (0L until 200L).map { ix ->
            when {
                ix == 198L -> turnEnd(ix)
                ix == 199L -> assistant(ix, "Hello", streaming = true)
                else -> assistant(ix, "Message $ix", streaming = false)
            }
        }
        state.apply(patch(initial, len = 200L, reset = true))

        val initialVersion = state.structureVersion
        val initialSlots = state.slots.toList()
        val initialOtherItems = initialSlots.take(199).map { it.item }
        assertEquals(198, state.lastTurnEndIndex)

        var rowRecomputations = 0
        var lastSeenVersion = state.structureVersion

        val builder = StringBuilder("Hello")
        for (chunk in 1..100) {
            builder.append(" token$chunk")
            state.apply(patch(listOf(assistant(199L, builder.toString(), streaming = true)), len = 200L))
            if (state.structureVersion != lastSeenVersion) {
                rowRecomputations++
                lastSeenVersion = state.structureVersion
            }
        }

        assertEquals(initialVersion, state.structureVersion)
        assertEquals(0, rowRecomputations)
        assertEquals(200, state.slots.size)
        // Slot instances are preserved; only the last slot's item changed.
        for (i in 0 until 199) {
            assertSame(initialSlots[i], state.slots[i])
            assertSame(initialOtherItems[i], state.slots[i].item)
        }
        assertSame(initialSlots[199], state.slots[199])
        val finalBody = state.slots[199].item.body as ItemBody.Assistant
        val finalSpan = (finalBody.blocks.single() as MdBlock.Paragraph).spans.single()
        assertTrue(finalSpan.text.endsWith("token100"))
        assertEquals(198, state.lastTurnEndIndex)
    }

    @Test
    fun structuralChangesBumpStructureVersion() {
        val state = TranscriptState("t1")
        state.apply(patch(listOf(assistant(0L, "Hi", streaming = false)), len = 1L, reset = true))
        var v = state.structureVersion

        // 1. Appending a new running tool bumps structureVersion.
        state.apply(patch(listOf(tool(1L, running = true)), len = 2L))
        assertEquals(v + 1, state.structureVersion)
        v = state.structureVersion

        // 2. Tool finishing (Running -> Ok) changes itemGroupKind and bumps structureVersion.
        state.apply(patch(listOf(tool(1L, running = false)), len = 2L))
        assertEquals(v + 1, state.structureVersion)
        v = state.structureVersion

        // 3. Adding an image to an item bumps structureVersion (folded group images).
        state.apply(patch(listOf(tool(1L, running = false, images = listOf("img://1"))), len = 2L))
        assertEquals(v + 1, state.structureVersion)
        v = state.structureVersion

        // 4. Blank thinking -> non-blank thinking (Quiet -> Thought) bumps structureVersion.
        state.apply(patch(listOf(ItemView(1002L, 2L, null, ItemBody.Thinking("", streaming = true))), len = 3L))
        assertEquals(v + 1, state.structureVersion)
        v = state.structureVersion
        state.apply(patch(listOf(ItemView(1002L, 2L, null, ItemBody.Thinking("Plan", streaming = true))), len = 3L))
        assertEquals(v + 1, state.structureVersion)
        v = state.structureVersion

        // Subsequent non-blank thinking deltas do NOT bump structureVersion.
        state.apply(patch(listOf(ItemView(1002L, 2L, null, ItemBody.Thinking("Plan step 2", streaming = true))), len = 3L))
        assertEquals(v, state.structureVersion)

        // 5. Appending TurnEnd updates lastTurnEndIndex and bumps structureVersion.
        state.apply(patch(listOf(turnEnd(3L)), len = 4L))
        assertEquals(v + 1, state.structureVersion)
        assertEquals(3, state.lastTurnEndIndex)
        v = state.structureVersion

        // 6. Reset bumps structureVersion and recalculates lastTurnEndIndex.
        state.apply(patch(listOf(assistant(0L, "Fresh", streaming = false)), len = 1L, reset = true))
        assertEquals(v + 1, state.structureVersion)
        assertEquals(-1, state.lastTurnEndIndex)
    }

    @Test
    fun truncationRescansLastTurnEndIndexCleanly() {
        val state = TranscriptState("t1")
        state.apply(
            patch(
                listOf(
                    assistant(0L, "Turn 1", streaming = false),
                    turnEnd(1L),
                    assistant(2L, "Turn 2", streaming = false),
                    turnEnd(3L),
                ),
                len = 4L,
                reset = true,
            ),
        )
        assertEquals(3, state.lastTurnEndIndex)
        var v = state.structureVersion

        // Non-reset patch with smaller len drops the trailing TurnEnd; lastTurnEndIndex rescans to index 1.
        state.apply(patch(emptyList(), len = 3L))
        assertEquals(v + 1, state.structureVersion)
        assertEquals(1, state.lastTurnEndIndex)
        v = state.structureVersion

        // Truncating past the remaining TurnEnd rescans to -1.
        state.apply(patch(emptyList(), len = 1L))
        assertEquals(v + 1, state.structureVersion)
        assertEquals(-1, state.lastTurnEndIndex)
    }

    @Test
    fun inPlaceIdChangeAndToolQuestionsBumpStructureVersion() {
        val state = TranscriptState("t1")
        state.apply(patch(listOf(tool(0L, running = true, id = 100L)), len = 1L, reset = true))
        var v = state.structureVersion

        // In-place item id replacement bumps structureVersion so LazyColumn keys refresh.
        state.apply(patch(listOf(tool(0L, running = true, id = 200L)), len = 1L))
        assertEquals(v + 1, state.structureVersion)
        assertEquals(200L, state.itemAt(0).id)
        v = state.structureVersion

        // Questions arriving on a tool call change its group kind (Call -> Other) and bump structureVersion.
        val q = listOf(QuestionView("Proceed?", "Confirm", listOf(QuestionOptionView("Yes", "")), false))
        state.apply(patch(listOf(tool(0L, running = true, questions = q, id = 200L)), len = 1L))
        assertEquals(v + 1, state.structureVersion)
        assertEquals(200L to true, state.latestQuestionKey)
    }
}
