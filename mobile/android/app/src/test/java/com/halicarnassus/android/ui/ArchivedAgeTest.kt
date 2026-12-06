package com.halicarnassus.android.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class ArchivedAgeTest {
    @Test
    fun underAMinuteIsJustNowNeverZeroMinutes() {
        assertNull(archivedAge(1_000, 1_000))
        assertNull(archivedAge(1_000, 1_059))
        assertEquals(ArchivedAge("1m"), archivedAge(1_000, 1_060))
        assertEquals(ArchivedAge("2h"), archivedAge(0, 2 * 3600 + 5))
        // From a week on, the date reads better than an age.
        assertEquals(ArchivedAge(null), archivedAge(0, 8 * 86_400))
    }
}
