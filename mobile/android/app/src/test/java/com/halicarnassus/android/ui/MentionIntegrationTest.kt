package com.halicarnassus.android.ui

import com.halicarnassus.android.data.ReturnedDraft
import com.halicarnassus.android.data.restoreThread
import org.junit.Assert.*
import org.junit.Test

class MentionIntegrationTest {
    private val first = Mention.Thread("id-a", "Map 🌍", "/example:1")
    private val second = first.copy(id = "id-b")
    private val issue = Mention.Issue("demo/maps", 42, "A: B + 50% & C", true, "https://github.com/demo/maps/issues/42")
    private val draft = "  🌱 ${encodeMention(first)} ${encodeMention(issue)} ${encodeMention(second)}  "

    @Test fun trimmedOffsetsAndEditedDuplicateTitles() {
        val message = draftMessage(draft)
        assertEquals("🌱 @Map 🌍 #42 @Map 🌍", message.text)
        assertEquals(listOf("id-a", null, "id-b"), message.mentions.map { it.thread })
        assertEquals(issue, message.mentions[1].issue?.target())
        assertEquals(listOf("@Map 🌍", "#42", "@Map 🌍"), message.mentions.map { message.text.substring(it.start, it.end) })
        val edited = draft.replace(encodeMention(first), "hello @Map 🌍")
        assertEquals(listOf(issue, second), draftMentions(edited).map { it.target })
        assertEquals("id-b", draftMessage(edited).mentions.last().thread)
    }

    @Test fun draftsSurviveRestartAndReturnedTextIsNotExpandedTwice() {
        val saved = mutableMapOf<String, String>()
        fun restart() = DraftStore({ saved }, { key, value -> if (value == null) saved.remove(key) else saved[key] = value })
        val store = restart()
        store.setThreadDraft("host", "thread", draft)
        store.setNewThreadDraft(NewThreadDraft("id", "host", "project", draft, updatedAt = 1))
        val after = restart()
        val original = after.threadDraft("host", "thread")!!
        assertEquals(draft, original)
        assertEquals(draft, mergeReturned(original, draft.trim()))
        assertEquals(draftMessage(draft).mentions, draftMessage(mergeReturned("next", original)).mentions)
        after.setThreadDraft("host", "thread", "next")
        after.restoreThreadDraft("host", "thread", draft)
        assertEquals("$draft\nnext", restart().threadDraft("host", "thread"))
        after.deleteNewThreadDraft("id")
        assertTrue(after.reviveNewThreadDraft("id", draft))
        val again = restart().newThreadDraft("id")!!
        assertEquals(draftMessage(draft), draftMessage(again.text))
        assertEquals("🌱 @Map 🌍 #42 @Map 🌍", draftPreview(again.text))
        assertEquals(listOf(again), hubDraftRows(listOf(again), "#42"))
    }

    @Test fun onlyConfirmedFailuresWithNoViewerGoDirectlyToTheStore() {
        val failed = ReturnedDraft(draft, null)
        val unconfirmed = failed.copy(warning = "May have been sent")
        val saved = mutableListOf<String>()
        val kept = mutableListOf<ReturnedDraft>()
        for (open in listOf(true, false)) {
            failed.restoreThread(open, saved::add, kept::add)
            unconfirmed.restoreThread(open, saved::add, kept::add)
        }
        assertEquals(listOf(draft), saved)
        assertEquals(listOf(failed, unconfirmed, unconfirmed), kept)
    }

    @Test fun issuePanelUsesTheSelectedRepositoryAndNumericIssue() {
        val link = LinkedIssue("host", "/project", issue.repo, issue.number)
        assertEquals(mapOf("repo" to "demo/maps", "issue" to 42), link.props)
    }

    @Test fun oldPlainTextStaysPlainEvenWhenItLooksLikeAChip() {
        val plain = "mail@example.com @Map 🌍 #42"
        assertTrue(draftMessage(plain).mentions.isEmpty())
        assertEquals(plain, draftMessage(plain).text)
    }
}
