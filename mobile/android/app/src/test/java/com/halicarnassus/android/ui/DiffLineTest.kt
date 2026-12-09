package com.halicarnassus.android.ui

import org.junit.Assert.assertEquals
import org.junit.Test

class DiffLineTest {
    @Test
    fun addedAndRemovedLinesAreColouredAndHeadersAreNot() {
        assertEquals(DiffLine.Added, diffLine("+Restart after a merge."))
        assertEquals(DiffLine.Removed, diffLine("-| `all` | Ask first. |"))
        assertEquals(DiffLine.Added, diffLine("+"))
        assertEquals(DiffLine.Removed, diffLine("-- `db/legacy/`"))
        assertEquals(DiffLine.Other, diffLine("+++ b/AGENTS.md"))
        assertEquals(DiffLine.Other, diffLine("--- a/AGENTS.md"))
        assertEquals(DiffLine.Other, diffLine("@@ -1,3 +1,3 @@"))
        assertEquals(DiffLine.Other, diffLine("# Hunk 1"))
        assertEquals(DiffLine.Other, diffLine(" 2. Run the tests."))
        assertEquals(DiffLine.Other, diffLine(""))
    }
}
