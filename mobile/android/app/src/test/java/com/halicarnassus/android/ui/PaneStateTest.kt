package com.halicarnassus.android.ui

import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PaneStateTest {
    private fun state(
        drawerOpen: Boolean = false,
        panelsOpen: Boolean = false,
        drawerPx: Float = 360f,
        panelsPx: Float = 360f,
        sideBySide: Boolean = false,
        canOpenPanels: Boolean = true,
    ): PaneState {
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Unconfined)
        return PaneState(drawerOpen, panelsOpen, scope).apply {
            setGeometry(drawerPx, panelsPx, sideBySide, canOpenPanels)
        }
    }

    @Test
    fun dragRightOpensDrawerAndClampsWithoutCrossingIntoPanels() {
        val s = state(drawerOpen = false, panelsOpen = false)
        s.beginDrag()
        assertEquals(120f, s.dragBy(120f), 0.01f)
        assertEquals(120f, s.drawerOffset, 0.01f)
        assertEquals(0f, s.panelsOffset, 0.01f)
        // Pulling back past zero clamps cleanly at 0 instead of crossing into Panels.
        assertEquals(-120f, s.dragBy(-250f), 0.01f)
        assertEquals(0f, s.drawerOffset, 0.01f)
        assertEquals(0f, s.panelsOffset, 0.01f)
    }

    @Test
    fun dragLeftOpensPanelsAndClampsWithoutCrossingIntoDrawer() {
        val s = state(drawerOpen = false, panelsOpen = false, canOpenPanels = true)
        s.beginDrag()
        // Negative screen delta drags conversation left, increasing panelsOffset.
        assertEquals(-140f, s.dragBy(-140f), 0.01f)
        assertEquals(140f, s.panelsOffset, 0.01f)
        assertEquals(-140f, s.offset, 0.01f)
        assertEquals(0f, s.drawerOffset, 0.01f)
        // Pulling back right past zero clamps cleanly at 0 instead of crossing into Drawer.
        assertEquals(140f, s.dragBy(300f), 0.01f)
        assertEquals(0f, s.panelsOffset, 0.01f)
        assertEquals(0f, s.drawerOffset, 0.01f)
    }

    @Test
    fun dragLeftDoesNothingWhenNoThreadIsOpen() {
        val s = state(drawerOpen = false, panelsOpen = false, canOpenPanels = false)
        s.beginDrag()
        assertEquals(0f, s.dragBy(-120f), 0.01f)
        assertEquals(0f, s.panelsOffset, 0.01f)
        assertEquals(0f, s.drawerOffset, 0.01f)
    }

    @Test
    fun closingDrawerNeverOvershootsIntoPanels() {
        val s = state(drawerOpen = true, panelsOpen = false)
        assertEquals(360f, s.drawerOffset, 0.01f)
        s.beginDrag()
        assertEquals(-360f, s.dragBy(-500f), 0.01f)
        assertEquals(0f, s.drawerOffset, 0.01f)
        assertEquals(0f, s.panelsOffset, 0.01f)
    }

    @Test
    fun closingPanelsNeverOvershootsIntoDrawer() {
        val s = state(drawerOpen = false, panelsOpen = true)
        assertEquals(360f, s.panelsOffset, 0.01f)
        s.beginDrag()
        assertEquals(360f, s.dragBy(500f), 0.01f)
        assertEquals(0f, s.panelsOffset, 0.01f)
        assertEquals(0f, s.drawerOffset, 0.01f)
    }

    @Test
    fun flingLeftOpensPanelsAndFlingRightClosesPanels() {
        val s = state(drawerOpen = false, panelsOpen = false)
        s.beginDrag()
        s.dragBy(-40f)
        // Fling left (negative velocity exceeds fling threshold) commits to panelsOpen = true.
        s.settle(velocity = -900f, flingPx = 400f)
        assertTrue(s.panelsOpen)
        assertFalse(s.drawerOpen)

        // From panels open, fling right closes panels.
        s.beginDrag(DragAxis.Panels)
        s.dragPanelsBy(40f)
        s.settle(velocity = 900f, flingPx = 400f)
        assertFalse(s.panelsOpen)
        assertFalse(s.drawerOpen)
    }

    @Test
    fun foldUnfoldKeepsPanelsOpenAndAllowsDrawerSimultaneouslyInSideBySide() {
        // Start on Fold cover screen (compact) with Panels open.
        val s = state(drawerOpen = false, panelsOpen = true, drawerPx = 310f, panelsPx = 310f, sideBySide = false)
        assertTrue(s.panelsOpen)
        assertEquals(-310f, s.offset, 0.01f)

        // Unfold to Fold inner screen (side-by-side): Panels stays open, conversation offset is 0 (no scrim).
        s.setGeometry(drawerPx = 440f, panelsPx = 320f, sideBySide = true, canOpenPanels = true)
        assertTrue(s.panelsOpen)
        assertEquals(320f, s.panelsOffset, 0.01f)
        assertEquals(0f, s.offset, 0.01f)

        // Opening drawer in side-by-side keeps panelsOpen true.
        s.animateDrawer(true)
        assertTrue(s.drawerOpen)
        assertTrue(s.panelsOpen)

        // Folding back to compact resolves mutual exclusion in favor of Drawer.
        s.setGeometry(drawerPx = 310f, panelsPx = 310f, sideBySide = false, canOpenPanels = true)
        assertTrue(s.drawerOpen)
        assertFalse(s.panelsOpen)
        assertEquals(0f, s.panelsOffset, 0.01f)
    }

    @Test
    fun responsiveBreakpointsMatchPhoneAndFoldWidths() {
        // Phone & Fold cover screen stay compact overlay.
        assertFalse(isSideBySideWidth(360.dp))
        assertFalse(isSideBySideWidth(412.dp))
        assertFalse(isSideBySideWidth(659.dp))
        // Fold inner screen (portrait ~707 dp, landscape ~823 dp) & tablets dock side-by-side.
        assertTrue(isSideBySideWidth(660.dp))
        assertTrue(isSideBySideWidth(707.dp))
        assertTrue(isSideBySideWidth(823.dp))
        assertEquals(300.dp, dockedPanelsWidth(660.dp))
        assertEquals(311.08.dp.value, dockedPanelsWidth(707.dp).value, 0.1f)
        assertEquals(420.dp, dockedPanelsWidth(1200.dp))
    }

    @Test
    fun withNothingInFrontTheDrawerFillsAndStaysOpen() {
        val s = state(drawerOpen = false, canOpenPanels = true)
        s.setGeometry(drawerPx = 412f, panelsPx = 360f, sideBySide = false, canOpenPanels = true, hasContent = false)
        assertTrue(s.drawerOpen)
        assertFalse(s.panelsOpen)
        assertFalse(s.canOpenPanels)
        assertEquals(412f, s.drawerOffset, 0.01f)
        // Nothing to drag over the hub, and nothing to close it to.
        s.beginDrag()
        assertEquals(0f, s.dragBy(-100f), 0.01f)
        s.animateDrawer(false)
        assertTrue(s.drawerOpen)
    }

    @Test
    fun contentAppearingSlidesInFromTheRightEdge() {
        val s = state(drawerOpen = true)
        s.setGeometry(drawerPx = 412f, panelsPx = 360f, sideBySide = false, canOpenPanels = false, hasContent = false)
        s.showContent()
        assertFalse(s.drawerOpen)
        s.setGeometry(drawerPx = 360f, panelsPx = 360f, sideBySide = false, canOpenPanels = false, hasContent = true, fullPx = 412f)
        assertFalse(s.drawerOpen)
        // Starts off screen at the right edge (the spring has no frame clock here).
        assertEquals(412f, s.drawerOffset, 0.01f)
        assertEquals(360f, s.drawerWidth, 0.01f)
    }

    @Test
    fun hubTabsWithoutAPeekKeepTheHubOpenWhenThreadsComesBack() {
        // A conversation open, the hub revealed beside it (Threads tab).
        val s = state(drawerOpen = true)
        s.setGeometry(drawerPx = 360f, panelsPx = 360f, sideBySide = false, canOpenPanels = true, hasContent = true, fullPx = 412f)
        assertTrue(s.drawerOpen)
        // Tasks: full width, no peeking conversation.
        s.setGeometry(drawerPx = 412f, panelsPx = 360f, sideBySide = false, canOpenPanels = true, hasContent = false, fullPx = 412f)
        assertTrue(s.drawerOpen)
        assertEquals(412f, s.drawerOffset, 0.01f)
        // Threads again: the conversation peeks at the edge, it doesn't snap back over the hub.
        s.setGeometry(drawerPx = 360f, panelsPx = 360f, sideBySide = false, canOpenPanels = true, hasContent = true, fullPx = 412f)
        assertTrue(s.drawerOpen)
        assertEquals(360f, s.drawerOffset, 0.01f)
    }

    @Test
    fun contentRestoredWithTheHubRevealedPeeksAtItsEdge() {
        val s = state(drawerOpen = true)
        s.setGeometry(drawerPx = 360f, panelsPx = 360f, sideBySide = false, canOpenPanels = false, hasContent = true, fullPx = 412f)
        assertTrue(s.drawerOpen)
        assertEquals(360f, s.drawerOffset, 0.01f)
    }

    @Test
    fun hubIsRoomierBesideAConversationOnFoldInnerScreens() {
        assertEquals(308.dp, drawerWidthFor(360.dp))
        assertEquals(440.dp, drawerWidthFor(600.dp))
        assertEquals(520.dp, drawerWidthFor(707.dp))
        assertEquals(520.dp, drawerWidthFor(660.dp))
        assertEquals(520.dp, drawerWidthFor(1200.dp))
    }

    @Test
    fun foregroundRoundTrips() {
        val t = OpenForeground.Thread("mac", "thread-1")
        val n = OpenForeground.NewThread("mac", "/Users/me/my project", "abc-123")
        assertEquals(t, decodeForeground(encodeForeground(t)))
        assertEquals(n, decodeForeground(encodeForeground(n)))
        assertEquals(null, encodeForeground(null))
        assertEquals(null, decodeForeground(null))
        assertEquals(null, decodeForeground("garbage"))
    }

    @Test
    fun pullingRightPastTheOpenDrawerCountsAsOverswipe() {
        val s = state(drawerOpen = true)
        s.beginDrag()
        assertEquals(0f, s.dragBy(50f), 0.01f)
        assertFalse(s.overswiped(velocity = 0f, thresholdPx = 72f, flingPx = 400f))
        assertTrue(s.overswiped(velocity = 500f, thresholdPx = 72f, flingPx = 400f))
        s.dragBy(30f)
        assertTrue(s.overswiped(velocity = 0f, thresholdPx = 72f, flingPx = 400f))
        assertEquals(360f, s.drawerOffset, 0.01f)
    }

    @Test
    fun overswipeCountsWhenTheDrawerFillsTheScreen() {
        val s = PaneState(true, false, CoroutineScope(SupervisorJob() + Dispatchers.Unconfined))
        s.setGeometry(360f, 360f, sideBySide = false, canOpenPanels = false, hasContent = false)
        s.beginDrag()
        assertEquals(0f, s.dragBy(100f), 0.01f)
        assertTrue(s.overswiped(velocity = 0f, thresholdPx = 72f, flingPx = 400f))
    }

    @Test
    fun noOverswipeWhenTheDragOpensTheDrawer() {
        val s = state(drawerOpen = false)
        s.beginDrag()
        s.dragBy(300f)
        assertFalse(s.overswiped(velocity = 1000f, thresholdPx = 72f, flingPx = 400f))
        // Started closed: pulling past the edge still doesn't count.
        s.dragBy(200f)
        assertFalse(s.overswiped(velocity = 1000f, thresholdPx = 72f, flingPx = 400f))
    }

    @Test
    fun closingTheDrawerIsNotAnOverswipe() {
        val s = state(drawerOpen = true)
        s.beginDrag()
        s.dragBy(-100f)
        s.dragBy(40f)
        assertFalse(s.overswiped(velocity = 1000f, thresholdPx = 72f, flingPx = 400f))
    }
}
