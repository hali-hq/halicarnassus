package com.halicarnassus.android.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class DraftStoreTest {
    private val disk = HashMap<String, String>()
    private fun store() = DraftStore(load = { HashMap(disk) }, save = { k, v -> if (v == null) disk.remove(k) else disk[k] = v })

    private fun draft(id: String, host: String = "mac", project: String = "/p", text: String = "hi", at: Long = 1L) =
        NewThreadDraft(id, host, project, text, model = "opus", effort = "high", mode = "AUTO", newWorktree = true, updatedAt = at)

    @Test
    fun threadDraftSavesAndClears() {
        val s = store()
        s.setThreadDraft("mac", "t1", "hello")
        assertEquals("hello", s.threadDraft("mac", "t1"))
        assertEquals(mapOf("t1" to "hello"), s.drafts.value.threadDrafts("mac"))
        s.clearThreadDraft("mac", "t1")
        assertNull(s.threadDraft("mac", "t1"))
        assertTrue(disk.isEmpty())
    }

    @Test
    fun blankThreadDraftRemovesIt() {
        val s = store()
        s.setThreadDraft("mac", "t1", "hello")
        s.setThreadDraft("mac", "t1", "   \n")
        assertNull(s.threadDraft("mac", "t1"))
        assertTrue(disk.isEmpty())
    }

    @Test
    fun threadDraftsPersistWithOddIds() {
        store().setThreadDraft("mac:1", "thr/a:b&c", "line one\nline two = 50% & more")
        assertEquals("line one\nline two = 50% & more", store().threadDraft("mac:1", "thr/a:b&c"))
    }

    @Test
    fun newThreadDraftsCreateUpdateDelete() {
        val s = store()
        s.setNewThreadDraft(draft("a", text = "first"))
        s.setNewThreadDraft(draft("a", text = "first, longer", at = 5))
        assertEquals("first, longer", s.newThreadDraft("a")?.text)
        s.deleteNewThreadDraft("a")
        assertNull(s.newThreadDraft("a"))
        assertTrue(disk.isEmpty())
    }

    @Test
    fun blankNewThreadDraftIsRemoved() {
        val s = store()
        s.setNewThreadDraft(draft("a"))
        s.setNewThreadDraft(draft("a", text = " "))
        assertNull(s.newThreadDraft("a"))
        assertTrue(disk.isEmpty())
    }

    @Test
    fun deletedDraftIsNotSavedAgainUnlessRevived() {
        val s = store()
        s.setNewThreadDraft(draft("a"))
        s.deleteNewThreadDraft("a")
        // A screen closing afterwards flushes what it still holds.
        s.setNewThreadDraft(draft("a", text = "late flush"))
        assertNull(s.newThreadDraft("a"))
        s.setNewThreadDraft(draft("a", text = "start failed"), revive = true)
        assertEquals("start failed", s.newThreadDraft("a")?.text)
    }

    @Test
    fun severalDraftsPerProjectNewestFirst() {
        val s = store()
        s.setNewThreadDraft(draft("old", at = 1))
        s.setNewThreadDraft(draft("new", at = 9))
        s.setNewThreadDraft(draft("other", project = "/q", at = 5))
        s.setNewThreadDraft(draft("elsewhere", host = "mac2", at = 7))
        assertEquals(listOf("new", "old"), s.drafts.value.newThreadDrafts("mac", "/p").map { it.id })
    }

    @Test
    fun newThreadDraftsPersistEveryField() {
        val d = draft("a", text = "Fix the bug & add tests = done?\nSecond line", at = 1234)
        store().setNewThreadDraft(d)
        assertEquals(d, store().newThreadDraft("a"))
        val bare = NewThreadDraft("b", "mac", "/p", "x", updatedAt = 3)
        store().setNewThreadDraft(bare)
        assertEquals(bare, store().newThreadDraft("b"))
    }

    @Test
    fun theOrchestrateChoiceIsKeptWithItsDraft() {
        val s = store()
        for (choice in listOf(true, false, null)) {
            s.setNewThreadDraft(draft("a").copy(orchestrate = choice))
            assertEquals(choice, store().newThreadDraft("a")?.orchestrate)
        }
        // A start that was refused brings it back.
        s.setNewThreadDraft(draft("a").copy(orchestrate = true))
        s.deleteNewThreadDraft("a")
        assertTrue(s.reviveNewThreadDraft("a", "start me"))
        assertEquals(true, s.newThreadDraft("a")?.orchestrate)
        // The project's own setting is kept apart from it.
        s.setNewThreadDraft(draft("b").copy(orchestrateDefault = true))
        assertEquals(true, store().newThreadDraft("b")?.orchestrateDefault)
        assertNull(store().newThreadDraft("b")?.orchestrate)
        // Saved by the app before this choice: as the project's setting says.
        disk["n:old"] = "v=1&id=old&host=mac&project=%2Fp&text=hi&worktree=true&at=1"
        val old = store().newThreadDraft("old")!!
        assertEquals("hi", old.text)
        assertNull(old.orchestrate)
    }

    @Test
    fun corruptValuesAreSkipped() {
        disk["n:x"] = "garbage"
        disk["n:y"] = "v=1&id=y&host=mac&project=%2Fp&text=%ZZ&at=1"
        disk["n:z"] = "text=no-id"
        disk["t:bad"] = "no separator"
        disk["unrelated"] = "value"
        store().setNewThreadDraft(draft("ok"))
        val s = store()
        assertEquals(setOf("ok"), s.drafts.value.newThreads.keys)
        assertTrue(s.drafts.value.threads.isEmpty())
    }

    @Test
    fun emojiAndPlusSignsRoundTrip() {
        val text = "Ship it 🚀 + 1+1=2, literally %2B and %ZZ & ok"
        store().setNewThreadDraft(draft("e", text = text))
        store().setThreadDraft("mac", "t+1", text)
        assertEquals(text, store().newThreadDraft("e")?.text)
        assertEquals(text, store().threadDraft("mac", "t+1"))
    }

    @Test
    fun deletedDraftReturnsAndRevivesWithItsChoices() {
        val s = store()
        val d = draft("a", text = "start me")
        s.setNewThreadDraft(d)
        assertEquals(d, s.deleteNewThreadDraft("a"))
        assertNull(s.newThreadDraft("a"))
        // The start failed: its prompt comes back with the choices it had.
        assertTrue(s.reviveNewThreadDraft("a", "start me"))
        assertEquals("opus", s.newThreadDraft("a")?.model)
        assertEquals("start me", s.newThreadDraft("a")?.text)
        // Unknown drafts can't be revived.
        assertFalse(s.reviveNewThreadDraft("never", "x"))
    }

    @Test
    fun forgottenMacSavesNothingUntilPairedAgain() {
        val s = store()
        s.setThreadDraft("gone", "t", "a")
        s.setNewThreadDraft(draft("g", host = "gone"))
        s.forgetHost("gone")
        assertNull(s.threadDraft("gone", "t"))
        assertNull(s.newThreadDraft("g"))
        // A closing screen's flush for it is ignored.
        s.setThreadDraft("gone", "t", "late")
        s.setNewThreadDraft(draft("g2", host = "gone"))
        assertNull(s.threadDraft("gone", "t"))
        assertNull(s.newThreadDraft("g2"))
        assertTrue(disk.isEmpty())
        // Paired again: it saves again.
        s.retainHosts(setOf("gone"))
        s.setThreadDraft("gone", "t", "back")
        assertEquals("back", s.threadDraft("gone", "t"))
    }

    @Test
    fun retainHostsForgetsUnpairedMacs() {
        val s = store()
        s.setThreadDraft("keep", "t", "a")
        s.setThreadDraft("gone", "t", "b")
        s.setNewThreadDraft(draft("k", host = "keep"))
        s.setNewThreadDraft(draft("g", host = "gone"))
        s.retainHosts(setOf("keep"))
        assertEquals("a", s.threadDraft("keep", "t"))
        assertNull(s.threadDraft("gone", "t"))
        assertEquals(setOf("k"), s.drafts.value.newThreads.keys)
        assertEquals(setOf("k"), store().drafts.value.newThreads.keys)
    }
}

class HubDraftRowsTest {
    private fun d(id: String, text: String, at: Long) = NewThreadDraft(id, "mac", "/p", text, updatedAt = at)

    @Test
    fun newestFirstAndFilteredByQuery() {
        val drafts = listOf(d("a", "Fix the login bug", 1), d("b", "Add dark mode", 3), d("c", "fix tests", 2))
        assertEquals(listOf("b", "c", "a"), hubDraftRows(drafts, "").map { it.id })
        assertEquals(listOf("c", "a"), hubDraftRows(drafts, " FIX ").map { it.id })
    }

    @Test
    fun previewIsTheFirstNonBlankLine() {
        assertEquals("Second", draftPreview("\n   \n  Second  \nThird"))
        assertEquals("", draftPreview("  \n"))
    }
}

class MergeReturnedTest {
    @Test
    fun returnedTextIsKeptOnceAndNeverDropped() {
        assertEquals("sent", mergeReturned("", "sent"))
        assertEquals(" sent \n", mergeReturned(" sent \n", "sent"))
        // A prefix isn't the same text: both are kept.
        assertEquals("fix\nfix the bug", mergeReturned("fix the bug", "fix"))
        assertEquals("typed", mergeReturned("typed", " "))
    }
}
