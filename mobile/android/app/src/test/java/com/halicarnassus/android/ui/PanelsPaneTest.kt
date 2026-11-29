package com.halicarnassus.android.ui

import com.halicarnassus.android.data.MountedViewState
import com.halicarnassus.core.PanelInfo
import com.halicarnassus.core.PanelScope
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PanelsPaneTest {
    private val tasks = PanelInfo(
        show = "panel:halicarnassus.tasks/tasks",
        title = "Tasks",
        plugin = "halicarnassus.tasks",
        project = "/repo/hali",
        scope = PanelScope.PROJECT,
        icon = "circle-check",
    )
    private val notes = PanelInfo(
        show = "panel:user.notes/main",
        title = "Notes",
        plugin = "user.notes",
        project = null,
        scope = PanelScope.PROJECT,
        icon = null,
    )

    @Test
    fun resolveSelectedPanelKeepsSelectionOrFallsBackToFirst() {
        assertNull(resolveSelectedPanel(emptyList(), tasks.show))
        assertEquals(tasks, resolveSelectedPanel(listOf(tasks, notes), null))
        assertEquals(notes, resolveSelectedPanel(listOf(tasks, notes), notes.show))
        // Previously selected panel disappeared from catalog: falls back cleanly to first.
        assertEquals(tasks, resolveSelectedPanel(listOf(tasks), notes.show))
    }

    @Test
    fun goneStateDistinguishesWaitingFromFinal() {
        val finalGone = MountedViewState.Gone("Plugin stopped")
        val waitingGone = MountedViewState.Gone("Not offered yet", waiting = true)
        assertFalse(finalGone.waiting)
        assertTrue(waitingGone.waiting)
    }

    @Test
    fun resolveAppPanelTitleUsesLiveCatalogTitleThenFallbackThenShow() {
        val usage = PanelInfo(
            show = "panel:hal.usage/pane",
            title = "Token usage",
            plugin = "hal.usage",
            project = null,
            scope = PanelScope.APP,
            icon = "columns",
        )
        val schedules = PanelInfo(
            show = "panel:hal.schedules/pane",
            title = "Schedules",
            plugin = "hal.schedules",
            project = null,
            scope = PanelScope.APP,
            icon = "clock",
        )
        assertEquals(
            "Token usage",
            resolveAppPanelTitle(listOf(usage, schedules), usage.show, "Old title"),
        )
        assertEquals(
            "Saved title",
            resolveAppPanelTitle(listOf(schedules), usage.show, "Saved title"),
        )
        assertEquals(
            usage.show,
            resolveAppPanelTitle(emptyList(), usage.show, "   "),
        )
    }

    @Test
    fun mountContextAndKeyMatchPanelScope() {
        assertEquals(null to null, mountContextForScope(PanelScope.APP, "/repo", "t-1"))
        assertEquals("/repo" to null, mountContextForScope(PanelScope.PROJECT, "/repo", "t-1"))
        assertEquals("/repo" to "t-1", mountContextForScope(PanelScope.THREAD, "/repo", "t-1"))

        assertEquals("panel:a/b", panelMountKey("panel:a/b", PanelScope.APP, "t-1"))
        assertEquals("panel:a/b", panelMountKey("panel:a/b", PanelScope.PROJECT, "t-1"))
        assertEquals("panel:a/b@t-1", panelMountKey("panel:a/b", PanelScope.THREAD, "t-1"))
        assertEquals("panel:a/b@t-2", panelMountKey("panel:a/b", PanelScope.THREAD, "t-2"))
    }
}
