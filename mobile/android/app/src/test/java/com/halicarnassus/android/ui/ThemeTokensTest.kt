package com.halicarnassus.android.ui

import androidx.compose.ui.graphics.Color
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class ThemeTokensTest {
    @Test
    fun rgbaRoundTripPreservesAllChannels() {
        val cases = listOf(
            Color(0xFF0E0E10) to 0x0e0e10ffu,
            Color(0x2AD8BC8C) to 0xd8bc8c2au,
            Color(0x00000000) to 0x00000000u,
            Color(0xE6353845) to 0x353845e6u,
            Color(0xFFF6F1E4) to 0xf6f1e4ffu,
        )
        for ((compose, rgba) in cases) {
            assertEquals(rgba, compose.toRgbaUInt())
            assertEquals(compose, rgba.rgbaToComposeColor())
        }
    }

    @Test
    fun allPalettesPopulateAllSixtyDesktopTokens() {
        val palettes = listOf(DarkHalColors, LightHalColors, OledHalColors, GlassHalColors)
        val expectedKeys = DarkHalColors.toPluginThemeTokens().keys
        assertEquals(60, expectedKeys.size)
        for (palette in palettes) {
            val tokens = palette.toPluginThemeTokens()
            assertEquals(expectedKeys, tokens.keys)
        }
    }

    @Test
    fun paletteSpecificOverridesMatchDesktopThemes() {
        val dark = DarkHalColors.toPluginThemeTokens()
        val light = LightHalColors.toPluginThemeTokens()
        val oled = OledHalColors.toPluginThemeTokens()
        val glass = GlassHalColors.toPluginThemeTokens()

        assertEquals(0x0e0e10ffu, dark["app-bg"])
        assertEquals(0xd8bc8cffu, dark["accent"])
        assertEquals(dark["border"], dark["divider"])
        assertEquals(0x1f1f23ffu, dark["ansi-0"])

        assertEquals(0xf6f1e4ffu, light["app-bg"])
        assertEquals(0x8b6b3dffu, light["accent"])
        assertEquals(0x2e2a22ffu, light["text"])
        assertEquals(0x7c3aedffu, light["syntax-keyword"])

        assertEquals(0x000000ffu, oled["app-bg"])
        assertEquals(0x000000ffu, oled["code-bg"])

        assertEquals(0x23252fffu, glass["app-bg"])
        assertEquals(0x00000021u, glass["code-bg"])
        assertEquals(0x00000047u, glass["ansi-0"])
        assertTrue(glass.containsKey("series-8"))
    }
}
