package com.halicarnassus.android.ui

import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.ui.graphics.RectangleShape
import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class ThemeRadiiTest {
    @Test
    fun radiiScaleMatchesDesktopRelationships() {
        assertEquals(4.dp, HalRadii.badge)
        assertEquals(6.dp, HalRadii.item)
        assertEquals(8.dp, HalRadii.control)
        assertEquals(8.dp, HalRadii.card)
        assertEquals(10.dp, HalRadii.menu)
        assertEquals(16.dp, HalRadii.sheet)

        // Concentric nesting invariants: 10 - 4 = 6 (popovers), 8 - 2 = 6 (segmented tracks).
        assertEquals(HalRadii.item, HalRadii.menu - 4.dp)
        assertEquals(HalRadii.item, HalRadii.control - 2.dp)
        assertTrue(HalRadii.badge < HalRadii.item)
        assertTrue(HalRadii.item < HalRadii.control)
        assertTrue(HalRadii.control < HalRadii.menu)
        assertTrue(HalRadii.menu < HalRadii.sheet)
    }

    @Test
    fun iconForSnapsEveryAvatarSizeAndBoundaryToTheScale() {
        val cases = listOf(
            14.dp to (HalRadii.badge to HalShapeTokens.badge),
            20.dp to (HalRadii.badge to HalShapeTokens.badge),
            21.dp to (HalRadii.item to HalShapeTokens.item),
            26.dp to (HalRadii.item to HalShapeTokens.item),
            28.dp to (HalRadii.item to HalShapeTokens.item),
            32.dp to (HalRadii.item to HalShapeTokens.item),
            36.dp to (HalRadii.item to HalShapeTokens.item),
            37.dp to (HalRadii.control to HalShapeTokens.control),
            50.dp to (HalRadii.control to HalShapeTokens.control),
            56.dp to (HalRadii.control to HalShapeTokens.control),
            57.dp to (HalRadii.sheet to HalShapeTokens.composer),
            64.dp to (HalRadii.sheet to HalShapeTokens.composer),
            92.dp to (HalRadii.sheet to HalShapeTokens.composer),
        )
        for ((size, expected) in cases) {
            assertEquals("radius for $size", expected.first, HalRadii.iconFor(size))
            assertSame("shape for $size", expected.second, HalShapeTokens.iconFor(size))
        }
    }

    @Test
    fun materialShapesAndAliasesMatchTokens() {
        assertSame(HalShapeTokens.control, HalShapeTokens.card)
        assertSame(HalShapeTokens.composer, HalShapeTokens.bubble)
        assertSame(HalShapeTokens.badge, HalShapes.extraSmall)
        assertSame(HalShapeTokens.item, HalShapes.small)
        assertSame(HalShapeTokens.control, HalShapes.medium)
        assertSame(HalShapeTokens.menu, HalShapes.large)
        assertSame(HalShapeTokens.composer, HalShapes.extraLarge)
        assertEquals(CircleShape, HalShapeTokens.pill)
    }

    @Test
    fun uiNodeShapeReusesCanonicalTokensAndHandlesExtremes() {
        assertSame(RectangleShape, uiNodeShape(0f))
        assertSame(RectangleShape, uiNodeShape(-2f))
        assertSame(HalShapeTokens.badge, uiNodeShape(4f))
        assertSame(HalShapeTokens.item, uiNodeShape(6f))
        assertSame(HalShapeTokens.control, uiNodeShape(8f))
        assertSame(HalShapeTokens.menu, uiNodeShape(10f))
        assertSame(HalShapeTokens.composer, uiNodeShape(16f))
        assertSame(HalShapeTokens.pill, uiNodeShape(9999f))
        assertSame(HalShapeTokens.pill, uiNodeShape(100000f))
        assertEquals(RoundedCornerShape(12.dp), uiNodeShape(12f))
    }
}
