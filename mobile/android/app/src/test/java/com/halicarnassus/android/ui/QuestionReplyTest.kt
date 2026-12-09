package com.halicarnassus.android.ui

import com.halicarnassus.core.AnswerInfo
import com.halicarnassus.core.ItemBody
import com.halicarnassus.core.ItemView
import com.halicarnassus.core.MdBlock
import com.halicarnassus.core.MdSpan
import com.halicarnassus.core.QuestionOptionView
import com.halicarnassus.core.QuestionView
import com.halicarnassus.core.ToolOutputView
import com.halicarnassus.core.ToolView
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/** The reply a pending question card scrolls into view (#593). */
class QuestionReplyTest {
    private val user = ItemBody.User("Plan the move", emptyList(), null, false)
    private val text = ItemBody.Assistant(
        blocks = listOf(MdBlock.Paragraph(listOf(MdSpan("1. Pack", false, false, false, false, false, null, null, null, null)))),
        streaming = false,
        images = emptyList(),
    )
    private val thought = ItemBody.Thinking("Steps 1 to 4: pack, load, drive, unpack.", false)
    private val empty = ItemBody.Thinking("", false)
    private val turnEnd = ItemBody.TurnEnd(false, "success", 1200, null)

    private fun tool(name: String = "Bash", questions: Boolean = false, answered: Boolean = false) = ItemBody.Tool(
        ToolView(
            name = name,
            summary = "",
            input = "{}",
            output = if (questions) null else ToolOutputView("ok", false, false),
            permission = null,
            questions = if (questions) {
                listOf(QuestionView("Are steps 1 to 4 correct?", "Steps", listOf(QuestionOptionView("Yes", "")), false))
            } else {
                emptyList()
            },
            answers = if (answered) listOf(AnswerInfo("Are steps 1 to 4 correct?", "Yes")) else emptyList(),
            images = emptyList(),
            imageCaptions = emptyList(),
            halCall = null,
            preview = null,
        ),
    )

    private fun question(answered: Boolean = false) = tool("AskUserQuestion", questions = true, answered = answered)

    private fun find(vararg bodies: ItemBody): QuestionReply? {
        val items = bodies.mapIndexed { i, body -> ItemView(100L + i, i.toLong(), null, body) }
        return pendingQuestionReply(items, transcriptRows(items, emptyMap()))
    }

    @Test
    fun theReplyAboveAPendingQuestionIsFound() {
        // Past the thought and the call after it, and past an empty thought after the card.
        assertEquals(QuestionReply(104, 1), find(user, text, thought, tool(), question(), empty))
    }

    @Test
    fun withoutAReplyTheThoughtWithTextIsFound() {
        assertEquals(QuestionReply(103, 2), find(user, empty, thought, question()))
    }

    @Test
    fun onlyThoughtsWithTextAreThoughts() {
        assertEquals(GroupItemKind.Thought, itemGroupKind(ItemView(1, 0, null, thought)))
        assertEquals(GroupItemKind.Quiet, itemGroupKind(ItemView(1, 0, null, empty)))
    }

    @Test
    fun nothingWhenThereIsNothingToShowOrNoQuestionWaits() {
        assertNull(find(user, empty, question()))
        assertNull(find(user, text, question(answered = true)))
        assertNull(find(user, text, question(), text))
        // A reply from an earlier turn doesn't count.
        assertNull(find(text, turnEnd, user, question()))
    }

    @Test
    fun theListShowsTheReplyOnceAndHoldsItUntilAnAnswer() {
        val asking = QuestionReply(7, 1)
        // Opened, or a question streamed in, at the end: show the reply.
        assertEquals(Follow.Reveal, follow(atBottom = true, following = false, revealed = null, question = asking))
        // An empty thought after the card: stay on the reply.
        assertEquals(Follow.Stay, follow(atBottom = false, following = true, revealed = 7, question = asking))
        // Answered, then more came: follow to the end again.
        assertEquals(Follow.End, follow(atBottom = false, following = true, revealed = 7, question = null))
        // The reader scrolled away (no longer following): leave them there.
        assertEquals(Follow.Stay, follow(atBottom = false, following = false, revealed = 7, question = null))
        // Back at the end, with the same question still waiting: just follow.
        assertEquals(Follow.End, follow(atBottom = true, following = false, revealed = 7, question = asking))
        // A new question: show its reply too.
        assertEquals(Follow.Reveal, follow(atBottom = true, following = false, revealed = 7, question = QuestionReply(9, 3)))
    }

    @Test
    fun aReplyBeforeFoldedCallsIsStillFound() {
        // The calls fold into a header row; the reply is the row before it.
        assertEquals(QuestionReply(105, 1), find(user, text, tool(), tool(), thought, question()))
    }
}
