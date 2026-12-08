package com.halicarnassus.android.ui

import com.halicarnassus.core.ItemBody
import com.halicarnassus.core.ItemView
import org.junit.Assert.assertNotEquals
import org.junit.Test

class TranscriptRowsTest {
    private fun notice(divider: Boolean) =
        ItemView(id = 1, ix = 0, at = null, body = ItemBody.Notice("Moved to Claude Code · Work", false, divider, null))

    /** A move's divider is drawn as a line, not a notice box, so it doesn't reuse one's layout. */
    @Test
    fun aDividerIsNotLaidOutAsANotice() {
        assertNotEquals(contentType(notice(divider = false)), contentType(notice(divider = true)))
    }
}
