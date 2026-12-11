package com.halicarnassus.android.ui

import androidx.compose.ui.geometry.Size
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class VectorGeometryTest {
    @Test
    fun frameFitContainCentersAndScalesUniformly() {
        // 200x100 scene inside 400x400 box -> scale 2, centered vertically at y = 100.
        val frame = VectorFrame.fit(200f, 100f, SceneFit.Contain, 400f, 400f, density = 3f)
        assertNotNull(frame)
        frame!!
        assertEquals(0f, frame.originX, 1e-4f)
        assertEquals(100f, frame.originY, 1e-4f)
        assertEquals(2f, frame.sx, 1e-4f)
        assertEquals(2f, frame.sy, 1e-4f)
        assertEquals(2f, frame.unit, 1e-4f)
        assertEquals(200f, frame.mapX(100f), 1e-4f)
        assertEquals(200f, frame.mapY(50f), 1e-4f)
    }

    @Test
    fun frameFitStretchUsesDensityForUnit() {
        val frame = VectorFrame.fit(100f, 10f, SceneFit.Stretch, 300f, 90f, density = 2.5f)
        assertNotNull(frame)
        frame!!
        assertEquals(3f, frame.sx, 1e-4f)
        assertEquals(9f, frame.sy, 1e-4f)
        assertEquals(2.5f, frame.unit, 1e-4f)
    }

    @Test
    fun frameFitRejectsInvalidDimensions() {
        assertNull(VectorFrame.fit(0f, 100f, SceneFit.Contain, 200f, 200f, 1f))
        assertNull(VectorFrame.fit(Float.NaN, 100f, SceneFit.Contain, 200f, 200f, 1f))
        assertNull(VectorFrame.fit(100f, 100f, SceneFit.Contain, 0f, 200f, 1f))
    }

    @Test
    fun zoomAtKeepsPivotPointStationary() {
        val fitted = VectorFrame.fit(100f, 100f, SceneFit.Contain, 400f, 200f, density = 2f)!!
        // Scene point (50, 50) maps to screen (200, 100). Pivot at screen (150, 80).
        val pivotX = 150f
        val pivotY = 80f
        val sceneAtPivotX = (pivotX - fitted.originX) / fitted.sx
        val sceneAtPivotY = (pivotY - fitted.originY) / fitted.sy

        val zoomed = VectorView().zoomAt(2.5f, pivotX, pivotY, fitted.originX, fitted.originY)
        val after = fitted.viewed(zoomed)

        assertEquals(pivotX, after.mapX(sceneAtPivotX), 1e-3f)
        assertEquals(pivotY, after.mapY(sceneAtPivotY), 1e-3f)
        assertEquals(fitted.unit * 2.5f, after.unit, 1e-3f)
    }

    @Test
    fun arrowheadPointsAlongSegmentAndPullsBack() {
        val frame = VectorFrame.fit(100f, 100f, SceneFit.Contain, 100f, 100f, density = 1f)!!
        val arrow = computeArrowhead(
            startX = 0f,
            startY = 50f,
            segments = listOf(SceneSegment.LineTo(100f, 50f)),
            frame = frame,
            strokeWidthPx = 2f,
            density = 1f,
        )
        assertNotNull(arrow)
        arrow!!
        // length = 4.5*2 + 3 = 12, half = 2*2 + 1.5 = 5.5
        assertEquals(100f, arrow.tipX, 1e-4f)
        assertEquals(50f, arrow.tipY, 1e-4f)
        assertEquals(88f, arrow.leftX, 1e-4f)
        assertEquals(55.5f, arrow.leftY, 1e-4f)
        assertEquals(88f, arrow.rightX, 1e-4f)
        assertEquals(44.5f, arrow.rightY, 1e-4f)
        assertEquals(7.2f, arrow.pullX, 1e-4f)
        assertEquals(0f, arrow.pullY, 1e-4f)
    }

    @Test
    fun hitTestHotspotPrefersTopmostAndFallsBackToExpandedTouchPad() {
        val frame = VectorFrame.fit(100f, 100f, SceneFit.Contain, 100f, 100f, density = 1f)!!
        val shapes = listOf(
            SceneShape.HotspotShape(10f, 10f, 20f, 20f, 4f, "back", "Back"),
            SceneShape.HotspotShape(15f, 15f, 20f, 20f, 4f, "front", "Front"),
            SceneShape.HotspotShape(80f, 80f, 4f, 4f, 2f, "", "Dot"),
        )
        // Inside overlap -> topmost ("front") wins.
        val overlap = hitTestHotspot(shapes, frame, 20f, 20f, touchPadPx = 6f)
        assertEquals("front", overlap?.action)

        // 4 px outside small dot -> caught by 6 px touch expansion.
        val nearDot = hitTestHotspot(shapes, frame, 87f, 82f, touchPadPx = 6f)
        assertEquals("Dot", nearDot?.tooltip)

        // Far away -> null.
        assertNull(hitTestHotspot(shapes, frame, 50f, 50f, touchPadPx = 6f))
    }

    @Test
    fun cssLinearGradientEndpointsMatchStandardAngles() {
        val box = Size(100f, 200f)
        // 180 deg = top -> bottom.
        val (s180, e180) = cssLinearGradientEndpoints(180f, box)
        assertEquals(50f, s180.x, 1e-3f)
        assertEquals(0f, s180.y, 1e-3f)
        assertEquals(50f, e180.x, 1e-3f)
        assertEquals(200f, e180.y, 1e-3f)

        // 90 deg = left -> right.
        val (s90, e90) = cssLinearGradientEndpoints(90f, box)
        assertEquals(0f, s90.x, 1e-3f)
        assertEquals(100f, s90.y, 1e-3f)
        assertEquals(100f, e90.x, 1e-3f)
        assertEquals(100f, e90.y, 1e-3f)
        assertTrue(e90.x > s90.x)
    }

    @Test
    fun preSplitTextLinesAlignsWithSceneShapesAndSkipsNonTextOrBlank() {
        val color = SceneColor.Current(1f)
        val scene = SceneData(
            key = "test/scene@1",
            width = 100f,
            height = 100f,
            fit = SceneFit.Contain,
            shapes = listOf(
                SceneShape.RectShape(0f, 0f, 50f, 50f, 4f, ScenePaint(fill = color)),
                SceneShape.TextShape(10f, 10f, "single", 12f, color, SceneWeight.Normal, false, SceneAlign.Start),
                SceneShape.TextShape(10f, 30f, "line1\nline2\nline3", 12f, color, SceneWeight.Bold, true, SceneAlign.Center),
                SceneShape.TextShape(10f, 50f, "   ", 12f, color, SceneWeight.Normal, false, SceneAlign.End),
            ),
        )
        val split = preSplitTextLines(scene)
        assertEquals(4, split.size)
        assertEquals(emptyList<String>(), split[0])
        assertEquals(listOf("single"), split[1])
        assertEquals(listOf("line1", "line2", "line3"), split[2])
        assertEquals(emptyList<String>(), split[3])
    }
}
