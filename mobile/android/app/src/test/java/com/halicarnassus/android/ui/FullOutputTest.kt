package com.halicarnassus.android.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class FullOutputTest {
    @Test
    fun linesSplitAtEveryLineEnd() {
        assertEquals(listOf("a", "b", "", "c"), outputPieces("a\r\nb\n\nc\n"))
        assertEquals(listOf(""), outputPieces(""))
    }

    @Test
    fun anEightMegabyteLineComesInPieces() {
        val line = "x".repeat(8 * 1024 * 1024)
        val pieces = outputPieces(line)
        assertTrue(pieces.all { it.length <= 2_000 })
        assertEquals(line.length, pieces.sumOf { it.length })
    }
}
