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
        canDockBoth: Boolean = false,
    ): PaneState {
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Unconfined)
        return PaneState(drawerOpen, panelsOpen, scope).apply {
            setGeometry(drawerPx, panelsPx, sideBySide, canOpenPanels, canDockBoth = canDockBoth)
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
        // Negative screen delta pulls Panels in from the right over the conversation.
        assertEquals(-140f, s.dragBy(-140f), 0.01f)
        assertEquals(140f, s.panelsOffset, 0.01f)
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
    fun foldMutuallyExcludesSidebarsAndFoldingShutKeepsConversation() {
        // Start on Fold cover screen (compact) with Panels open full-page over the conversation.
        val s = state(drawerOpen = false, panelsOpen = true, drawerPx = 310f, panelsPx = 310f, sideBySide = false)
        assertTrue(s.panelsOpen)
        assertEquals(310f, s.panelsOffset, 0.01f)
        assertEquals(0f, s.drawerOffset, 0.01f)

        // Unfold to Fold inner screen (side-by-side, !canDockBoth): Panels stays open.
        s.setGeometry(drawerPx = 300f, panelsPx = 320f, sideBySide = true, canOpenPanels = true, canDockBoth = false)
        assertTrue(s.panelsOpen)
        assertEquals(320f, s.panelsOffset, 0.01f)
        assertEquals(0f, s.drawerOffset, 0.01f)

        // Opening the docked left Hub on Fold widths collapses docked Panels.
        s.animateDrawer(true)
        assertTrue(s.drawerOpen)
        assertFalse(s.panelsOpen)

        // Folding shut from docked Hub | Thread keeps the active conversation on screen.
        s.setGeometry(drawerPx = 310f, panelsPx = 310f, sideBySide = false, canOpenPanels = true, canDockBoth = false)
        assertFalse(s.drawerOpen)
        assertEquals(0f, s.drawerOffset, 0.01f)
        assertFalse(s.panelsOpen)
        assertEquals(0f, s.panelsOffset, 0.01f)
    }

    @Test
    fun tabletThreePaneAllowsBothSidebarsSimultaneously() {
        val s = state(
            drawerOpen = false,
            panelsOpen = true,
            drawerPx = 380f,
            panelsPx = 420f,
            sideBySide = true,
            canOpenPanels = true,
            canDockBoth = true,
        )
        s.animateDrawer(true)
        assertTrue(s.drawerOpen)
        assertTrue(s.panelsOpen)

        // Shrinking to Fold width resolves mutual exclusion in favor of the docked Hub.
        s.setGeometry(drawerPx = 300f, panelsPx = 311f, sideBySide = true, canOpenPanels = true, canDockBoth = false)
        assertTrue(s.drawerOpen)
        assertFalse(s.panelsOpen)
        assertEquals(0f, s.panelsOffset, 0.01f)
    }

    @Test
    fun responsiveBreakpointsMatchPhoneFoldAndTabletWidths() {
        // Phone & Fold cover screen stay compact overlay.
        assertFalse(isSideBySideWidth(360.dp))
        assertFalse(isSideBySideWidth(412.dp))
        assertFalse(isSideBySideWidth(659.dp))
        // Fold inner screen (portrait ~707 dp, landscape ~823 dp) & tablets dock side-by-side.
        assertTrue(isSideBySideWidth(660.dp))
        assertTrue(isSideBySideWidth(707.dp))
        assertTrue(isSideBySideWidth(823.dp))
        assertFalse(isThreePaneWidth(707.dp))
        assertFalse(isThreePaneWidth(1199.dp))
        assertTrue(isThreePaneWidth(1200.dp))
        assertEquals(300.dp, dockedDrawerWidth(660.dp))
        assertEquals(300.dp, dockedDrawerWidth(707.dp))
        assertEquals(345.66.dp.value, dockedDrawerWidth(823.dp).value, 0.1f)
        assertEquals(380.dp, dockedDrawerWidth(1200.dp))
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
    fun pullingRightPastTheOpenDrawerFollowsTheFinger() {
        val s = state(drawerOpen = true)
        s.beginDrag()
        s.dragBy(50f, overswipeMax = 300f)
        assertEquals(50f, s.overswipe, 0.01f)
        s.dragBy(400f, overswipeMax = 300f)
        assertEquals(300f, s.overswipe, 0.01f)
        assertEquals(360f, s.drawerOffset, 0.01f)
        // Back left: the pull gives way first, then the drawer closes.
        s.dragBy(-350f, overswipeMax = 300f)
        assertEquals(0f, s.overswipe, 0.01f)
        assertEquals(310f, s.drawerOffset, 0.01f)
        s.settle(0f, 400f)
        assertEquals(0f, s.overswipe, 0.01f)
    }

    @Test
    fun pullingWorksWhenTheDrawerFillsTheScreen() {
        val s = PaneState(true, false, CoroutineScope(SupervisorJob() + Dispatchers.Unconfined))
        s.setGeometry(360f, 360f, sideBySide = false, canOpenPanels = false, hasContent = false)
        s.beginDrag()
        s.dragBy(100f, overswipeMax = 300f)
        assertEquals(100f, s.overswipe, 0.01f)
    }

    @Test
    fun noPullWhenTheDragOpensTheDrawer() {
        val s = state(drawerOpen = false)
        s.beginDrag()
        s.dragBy(500f, overswipeMax = 300f)
        assertEquals(360f, s.drawerOffset, 0.01f)
        assertEquals(0f, s.overswipe, 0.01f)
    }

    @Test
    fun noPullWithoutASheetLeftOfTheDrawer() {
        val s = state(drawerOpen = true)
        s.beginDrag()
        s.dragBy(100f)
        assertEquals(0f, s.overswipe, 0.01f)
    }

    @Test
    fun snapToContentSkipsAppearSlideWhenContentAppears() {
        val s = state(drawerOpen = true)
        s.setGeometry(drawerPx = 412f, panelsPx = 412f, sideBySide = false, canOpenPanels = false, hasContent = false)
        s.snapToContent()
        assertFalse(s.drawerOpen)
        s.setGeometry(drawerPx = 412f, panelsPx = 412f, sideBySide = false, canOpenPanels = false, hasContent = true, fullPx = 412f)
        assertFalse(s.drawerOpen)
        assertEquals(0f, s.drawerOffset, 0.01f)
    }

    @Test
    fun dragPastDrawerWorksOnlyWhenDrawerIsFullyOpen() {
        val s = state(drawerOpen = false)
        assertEquals(0f, s.dragPastDrawer(80f, overswipeMax = 412f), 0.01f)
        assertEquals(0f, s.overswipe, 0.01f)

        val open = state(drawerOpen = true)
        assertEquals(120f, open.dragPastDrawer(120f, overswipeMax = 412f), 0.01f)
        assertEquals(120f, open.overswipe, 0.01f)
        assertEquals(-120f, open.dragPastDrawer(-200f, overswipeMax = 412f), 0.01f)
        assertEquals(0f, open.overswipe, 0.01f)
    }

    @Test
    fun snapToContentKeepsDockedPanelsOnWideScreensAndClosesOnCompact() {
        val wide = state(drawerOpen = true, panelsOpen = false, sideBySide = true, canOpenPanels = true)
        wide.animatePanels(true)
        assertTrue(wide.panelsOpen)
        wide.snapToContent()
        assertFalse(wide.drawerOpen)
        assertEquals(0f, wide.drawerOffset, 0.01f)
        assertTrue(wide.panelsOpen)

        val compact = state(drawerOpen = false, panelsOpen = true, sideBySide = false, canOpenPanels = true)
        compact.snapToContent()
        assertFalse(compact.panelsOpen)
        assertEquals(0f, compact.panelsOffset, 0.01f)
    }

    @Test
    fun draggingDrawerAllTheWayToZeroStillLocksAxisForSettle() {
        val s = state(drawerOpen = true, drawerPx = 360f)
        assertEquals(-360f, s.dragBy(-400f), 0.01f)
        assertEquals(0f, s.drawerOffset, 0.01f)
        assertEquals(DragAxis.Drawer, s.dragAxis)
        s.settle(velocity = 0f, flingPx = 400f)
        assertFalse(s.drawerOpen)
        assertEquals(DragAxis.None, s.dragAxis)
    }

    @Test
    fun pullingRightWithNoDrawerDelegatesDirectlyToPastDrawer() {
        val s = state(drawerOpen = false, panelsOpen = false, drawerPx = 0f, panelsPx = 360f)
        s.beginDrag()
        s.dragBy(120f, overswipeMax = 360f)
        assertEquals(120f, s.overswipe, 0.01f)
        // With compact Panels open, dragging right closes Panels instead of pulling pastDrawer.
        val withPanels = state(drawerOpen = false, panelsOpen = true, drawerPx = 0f, panelsPx = 360f)
        withPanels.beginDrag()
        withPanels.dragBy(120f, overswipeMax = 360f)
        assertEquals(0f, withPanels.overswipe, 0.01f)
        assertEquals(240f, withPanels.panelsOffset, 0.01f)
    }

    @Test
    fun sideBySideDockedHubPullsProjectsRightAndCollapsesLeft() {
        val s = state(
            drawerOpen = true,
            panelsOpen = false,
            drawerPx = 300f,
            panelsPx = 311f,
            sideBySide = true,
            canDockBoth = true,
        )
        s.animatePanels(true)
        assertTrue(s.drawerOpen)
        assertTrue(s.panelsOpen)

        // Dragging right inside the docked Hub pulls Projects via pastDrawer.
        s.beginDrag()
        s.dragDrawerBy(140f, overswipeMax = 707f)
        assertEquals(140f, s.overswipe, 0.01f)
        // Reversing left gives back overswipe first, then collapses the docked Hub.
        s.dragDrawerBy(-200f, overswipeMax = 707f)
        assertEquals(0f, s.overswipe, 0.01f)
        assertEquals(240f, s.drawerOffset, 0.01f)
        s.clearOverswipe()

        // Dragging left inside the docked Hub collapses it without opening Panels on the opposite side.
        val hubDrag = state(drawerOpen = true, panelsOpen = false, drawerPx = 300f, panelsPx = 311f, sideBySide = true)
        assertEquals(-120f, hubDrag.dragDrawerBy(-120f), 0.01f)
        assertEquals(180f, hubDrag.drawerOffset, 0.01f)
        assertEquals(0f, hubDrag.panelsOffset, 0.01f)
        assertEquals(DragAxis.Drawer, hubDrag.dragAxis)

        // Dragging right inside the conversation when docked Hub is open does not pull Projects.
        val docked = state(drawerOpen = true, panelsOpen = false, drawerPx = 300f, panelsPx = 311f, sideBySide = true)
        docked.beginDrag(allowPastDrawer = false)
        assertEquals(0f, docked.dragBy(120f, overswipeMax = 707f), 0.01f)
        assertEquals(0f, docked.overswipe, 0.01f)
    }

    @Test
    fun removingDrawerWhileOpenForcesDrawerClosed() {
        val s = state(drawerOpen = true, drawerPx = 360f)
        assertTrue(s.drawerOpen)
        s.setGeometry(drawerPx = 0f, panelsPx = 360f, sideBySide = false, canOpenPanels = false, hasContent = true)
        assertFalse(s.drawerOpen)
        assertEquals(0f, s.drawerOffset, 0.01f)
    }

    @Test
    fun hubRevealLayoutResetsToTargetWidthAndCancelPullUnsticksAnimateTo() {
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Unconfined)
        var settled: Boolean? = null
        val reveal = HubReveal(scope) { settled = it }
        reveal.flingPx = 400f
        reveal.layout(400f, open = true)
        assertEquals(400f, reveal.offset, 0.01f)

        // Rotation / unfold while open snaps cleanly to the new width.
        reveal.layout(700f, open = true)
        assertEquals(700f, reveal.offset, 0.01f)

        // If a nested-scroll pull is orphaned without release, animateTo(cancelPull = true) clears it.
        reveal.pull(500f)
        assertTrue(reveal.pulling)
        reveal.animateTo(false, cancelPull = true)
        assertFalse(reveal.pulling)
        assertEquals(null, settled)
    }

    @Test
    fun hubRevealFollowsPullAndSettlesByVelocityOrHalfway() {
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Unconfined)
        var settled: Boolean? = null
        val reveal = HubReveal(scope) { settled = it }
        reveal.flingPx = 400f
        reveal.layout(400f, open = false)
        assertEquals(0f, reveal.offset, 0.01f)

        // Pulling right past halfway settles open (Projects revealed).
        reveal.pull(250f)
        assertTrue(reveal.pulling)
        assertEquals(250f, reveal.offset, 0.01f)
        reveal.release(velocity = 0f)
        assertFalse(reveal.pulling)
        assertEquals(true, settled)

        // From Projects open, flinging left settles closed (Project Hub shown).
        reveal.pull(360f)
        reveal.release(velocity = -900f)
        assertEquals(false, settled)
    }
}
