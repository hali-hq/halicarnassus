package com.halicarnassus.android.ui

import com.halicarnassus.android.data.MountedViewState
import com.halicarnassus.core.PanelInfo
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PanelsPaneTest {
    private val tasks = PanelInfo("panel:halicarnassus.tasks/tasks", "Tasks", "halicarnassus.tasks", "/repo/hali")
    private val notes = PanelInfo("panel:user.notes/main", "Notes", "user.notes", null)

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
}
