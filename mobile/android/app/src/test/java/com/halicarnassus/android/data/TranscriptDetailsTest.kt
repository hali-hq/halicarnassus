package com.halicarnassus.android.data

import com.halicarnassus.core.DetailPart
import com.halicarnassus.core.DetailState
import com.halicarnassus.core.DetailUpdate
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class TranscriptDetailsTest {
    private val part = DetailPart.TOOL_OUTPUT

    private fun update(item: Long, state: DetailState, rev: Long = 3) = DetailUpdate("t", item, part, rev, state)

    private fun transcript(asked: MutableList<Long> = mutableListOf()) = TranscriptState("t").apply {
        supportsDetail = true
        fetchDetail = { item, _ -> asked.add(item) }
    }

    @Test
    fun onlyDetailsShownAreKept() {
        val asked = mutableListOf<Long>()
        val t = transcript(asked)
        // Not asked for here (another screen's, or late): dropped.
        t.apply(update(1, DetailState.Ready("old", false)))
        assertTrue(t.details.isEmpty())
        t.requestDetail(1, part)
        assertEquals(listOf(1L), asked)
        t.apply(update(1, DetailState.Loading))
        t.apply(update(1, DetailState.Ready("whole", true)))
        assertEquals(Detail(3, DetailState.Ready("whole", true)), t.details[DetailKey(1, part)])
        // Closed: its text goes, and a late update doesn't bring it back.
        t.releaseDetail(1, part)
        t.apply(update(1, DetailState.Ready("whole", true)))
        assertNull(t.details[DetailKey(1, part)])
    }

    @Test
    fun outdatedAndFailedStayForTheirButtons() {
        val asked = mutableListOf<Long>()
        val t = transcript(asked)
        t.requestDetail(1, part)
        t.apply(update(1, DetailState.Failed("Gone")))
        assertEquals(DetailState.Failed("Gone"), t.details[DetailKey(1, part)]?.state)
        // Retry asks again.
        t.requestDetail(1, part)
        assertEquals(listOf(1L, 1L), asked)
        t.apply(update(1, DetailState.Ready("text", false)))
        t.apply(update(1, DetailState.Outdated, rev = 4))
        assertEquals(Detail(4, DetailState.Outdated), t.details[DetailKey(1, part)])
    }

    @Test
    fun anArchivedTranscriptAsksNothing() {
        val t = TranscriptState("t")
        t.requestDetail(1, part)
        t.apply(update(1, DetailState.Loading))
        assertTrue(t.details.isEmpty())
    }
}
