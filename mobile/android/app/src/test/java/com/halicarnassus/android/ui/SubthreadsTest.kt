package com.halicarnassus.android.ui

import com.halicarnassus.core.ThreadInfo
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SubthreadsTest {
    private fun thread(
        id: String,
        parent: String? = null,
        running: Boolean = false,
        needsInput: Boolean = false,
        question: Boolean = false,
        unseen: Boolean = false,
        background: Boolean = false,
    ) = ThreadInfo(
        id = id, title = "Thread $id", project = "/p", cwd = "/p", branch = null, running = running,
        needsInput = needsInput, pendingQuestion = question, bgAgents = 0, bgCommands = 0,
        unseen = unseen, background = background, updatedAt = 1, parent = parent, model = null,
        modelId = null, modelName = null, effort = null, effortLevels = emptyList(),
        mode = null, context = null, outbox = emptyList(),
    )

    private fun map(vararg t: ThreadInfo) = t.associateBy { it.id }

    @Test
    fun countsNestedDescendantsByAttention() {
        val threads = map(
            thread("root"),
            thread("a", parent = "root", needsInput = true, question = true),
            thread("b", parent = "root", running = true),
            thread("c", parent = "b", unseen = true),
            thread("d", parent = "c"),
            thread("bg", parent = "root", unseen = true, background = true),
            thread("other", parent = "elsewhere", running = true),
        )
        assertEquals(
            SubthreadCounts(live = 5, needsInput = 1, hasQuestion = true, working = 1, unseen = 1),
            subthreadCounts(threads, "root"),
        )
        // A child counts only its own subtree.
        assertEquals(SubthreadCounts(live = 2, unseen = 1), subthreadCounts(threads, "b"))
        assertEquals(SubthreadCounts(), subthreadCounts(threads, "d"))
    }

    @Test
    fun needsInputWinsOverRunning() {
        val threads = map(thread("root"), thread("a", parent = "root", running = true, needsInput = true))
        assertEquals(SubthreadCounts(live = 1, needsInput = 1), subthreadCounts(threads, "root"))
    }

    @Test
    fun parentLoopsDoNotHang() {
        val threads = map(thread("a", parent = "b"), thread("b", parent = "a"), thread("self", parent = "self"))
        assertEquals(1, subthreadCounts(threads, "a").live)
        assertEquals(0, subthreadCounts(threads, "self").live)
    }

    @Test
    fun familyNeedsAParentOrAChild() {
        val threads = map(
            thread("root"),
            thread("child", parent = "root"),
            thread("orphan", parent = "archived-parent"),
            thread("alone"),
            thread("self", parent = "self"),
        )
        assertTrue(hasSubthreadFamily(threads, "root"))
        assertTrue(hasSubthreadFamily(threads, "child"))
        // An archived parent isn't listed, but the tab offers to restore it.
        assertTrue(hasSubthreadFamily(threads, "orphan"))
        assertFalse(hasSubthreadFamily(threads, "alone"))
        assertFalse(hasSubthreadFamily(threads, "self"))
        assertFalse(hasSubthreadFamily(threads, "unknown"))
    }

    @Test
    fun parentIdIgnoresEmptyAndSelf() {
        assertEquals("p", parentThreadId(thread("a", parent = "p")))
        assertNull(parentThreadId(thread("a", parent = "")))
        assertNull(parentThreadId(thread("a", parent = "a")))
        assertNull(parentThreadId(null))
    }
}
