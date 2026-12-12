package com.halicarnassus.android.ui

import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.ui.text.TextRange
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.runBlocking
import org.junit.Assert.*
import org.junit.Test

class MentionTest {
    @Test fun triggerOnlyAtWordStart() {
        assertTrue("@".startsMention(0))
        assertTrue("hello @".startsMention(6))
        assertTrue("(@".startsMention(1))
        assertFalse("mail@example.com".startsMention(4))
        assertFalse("@@".startsMention(1))
        assertFalse("".startsMention(-1))
    }

    @Test fun currentProjectFirstWithoutLosingDuplicateTitlesOrRecency() {
        val other = Mention.Thread("1", "Map", "Other")
        val recent = Mention.Thread("2", "Map", "Here")
        val older = Mention.Thread("3", "Map legend", "Here")
        val rows = listOf(other, recent, older)
        assertEquals(listOf(recent, older, other), rows.matching("Here", "map"))
        assertEquals(rows, rows.matching(null, ""))
        assertTrue(rows.matching("Here", "missing").isEmpty())
    }

    @Test fun displayRangesAccumulateExpansionAndContractionInUtf16() {
        val thread = Mention.Thread("1", "Map", "Here")
        val issue = Mention.Issue("demo/maps", 42, "Map", false, "")
        val spans = listOf(
            MentionSpan(TextRange(2, 3), thread),
            MentionSpan(TextRange(4, 14), issue),
            MentionSpan(TextRange(14, 15), thread.copy(id = "2")),
        )
        val display = spans.displayMentions()
        assertEquals(listOf(TextRange(2, 8), TextRange(9, 14), TextRange(14, 20)), display.map { it.display })
        assertEquals(spans, display.map { it.span })
    }

    @Test fun transformBothImeBuffersAfterInsertingBeforeRestoredChip() {
        val thread = Mention.Thread("1", "Audit", "Here")
        val issue = Mention.Issue("demo/maps", 7, "Map", false, "")
        val token = "<thread-0123456789012345>"
        val old = TextFieldState("Check $token")
        val updated = TextFieldState(old.text.toString())
        updated.insertMention(TextRange(0), "<issue>")
        fun parse(text: CharSequence) = buildList {
            if (text.startsWith("<issue>")) add(MentionSpan(TextRange(0, 7), issue))
            add(MentionSpan(TextRange(text.indexOf(token), text.length), thread))
        }
        fun transform(buffer: TextFieldState): String {
            buffer.edit { replaceMentions(::parse) { check(it.end <= length) } }
            return buffer.text.toString().replace('\u00a0', ' ').trim()
        }
        assertEquals("#7  Check  @Audit", transform(updated))
        assertEquals("Check  @Audit", transform(old))
    }

    @Test fun insertAtCaretReplaceTypedTriggerAndReversedSelection() {
        val draft = TextFieldState("🌍 @ end")
        draft.insertMention(TextRange(3, 4), "<a>")
        assertEquals("🌍 <a> end", draft.text.toString())
        assertEquals(TextRange(7), draft.selection)
        draft.insertMention(draft.selection, "<b>")
        assertEquals("🌍 <a> <b> end", draft.text.toString())
        assertEquals(TextRange(11), draft.selection)
        draft.insertMention(TextRange(6, 3), "<new>")
        assertEquals("🌍 <new> <b> end", draft.text.toString())
        assertEquals(TextRange(9), draft.selection)
    }

    @Test fun retryTransientFailureButKeepPermanentUnavailability() = runBlocking {
        var attempts = 0
        val issue = Mention.Issue("demo/maps", 42, "Map", true, "")
        suspend fun search(query: String): MentionIssues {
            assertEquals("42", query)
            if (++attempts == 1) error("offline")
            return MentionIssues(listOf(issue))
        }
        val failed = searchIssues("42", "Search failed", ::search)
        assertEquals("Search failed", failed.message)
        assertTrue(failed.retryable)
        assertEquals(listOf(issue), searchIssues("42", "Search failed", ::search).rows)
        val unavailable = searchIssues("", "Search failed") { MentionIssues(message = "No project") }
        assertEquals("No project", unavailable.message)
        assertFalse(unavailable.retryable)
    }

    @Test(expected = CancellationException::class)
    fun cancelledSearchDoesNotShowFailure() {
        runBlocking { searchIssues("", "Search failed") { throw CancellationException() } }
    }
}
