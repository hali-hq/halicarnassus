package com.halicarnassus.android.data

import com.halicarnassus.core.HeldOp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class HeldOpsTest {
    @Test
    fun applyHeldOpsFollowsNilUnchangedAndEmptyClearConventions() {
        val initial = applyHeldOps(
            emptyMap(),
            listOf(HeldOp(op = "a", sent = false), HeldOp(op = "b", sent = true)),
        )
        assertEquals(mapOf("a" to false, "b" to true), initial)
        assertTrue(isHeldUnsent(initial, "a"))
        assertFalse(isHeldUnsent(initial, "b"))
        assertFalse(isHeldUnsent(initial, "unknown"))

        // null means no change from core.
        val unchanged = applyHeldOps(initial, null)
        assertEquals(initial, unchanged)

        // Empty list clears all held ops.
        val cleared = applyHeldOps(unchanged, emptyList())
        assertTrue(cleared.isEmpty())
        assertFalse(isHeldUnsent(cleared, "a"))
    }
}
