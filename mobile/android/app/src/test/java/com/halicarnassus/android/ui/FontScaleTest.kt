package com.halicarnassus.android.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class FontScaleTest {
    @Test
    fun fromIdResolvesAllPresetsAndFallsBackToMedium() {
        for (preset in HalFontScale.entries) {
            assertEquals(preset, HalFontScale.fromId(preset.id))
        }
        assertEquals(HalFontScale.MEDIUM, HalFontScale.fromId(null))
        assertEquals(HalFontScale.MEDIUM, HalFontScale.fromId("unknown"))
    }

    @Test
    fun scalesIncreaseStrictlyInOrder() {
        val scales = HalFontScale.entries.map { it.scale }
        for (i in 1 until scales.size) {
            assertTrue("expected ${scales[i]} > ${scales[i - 1]}", scales[i] > scales[i - 1])
        }
    }
}
