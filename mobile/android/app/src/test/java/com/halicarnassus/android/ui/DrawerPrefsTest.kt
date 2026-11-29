package com.halicarnassus.android.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class DrawerPrefsTest {
    private fun prefs(backing: MutableSet<String> = mutableSetOf()) = DrawerPrefs(
        read = { backing.toSet() },
        write = { next ->
            backing.clear()
            backing.addAll(next)
        },
    )

    @Test
    fun projectsStartOpenWhenNothingSaved() {
        val p = prefs()
        assertTrue(p.folded.value.isEmpty())
    }

    @Test
    fun foldingPersistsAcrossRestartsAndTogglesBackOpen() {
        val backing = mutableSetOf<String>()
        val first = prefs(backing)
        first.toggle("mac-1", "/repo/a")
        first.toggle("mac-1", "/repo/b")
        assertTrue(DrawerPrefs.key("mac-1", "/repo/a") in first.folded.value)
        assertTrue(DrawerPrefs.key("mac-1", "/repo/b") in first.folded.value)

        // New instance over the same storage, as after a cold restart.
        val restarted = prefs(backing)
        assertEquals(
            setOf("mac-1:/repo/a", "mac-1:/repo/b"),
            restarted.folded.value,
        )

        restarted.toggle("mac-1", "/repo/a")
        assertFalse(DrawerPrefs.key("mac-1", "/repo/a") in restarted.folded.value)
        assertTrue(DrawerPrefs.key("mac-1", "/repo/b") in restarted.folded.value)

        val again = prefs(backing)
        assertEquals(setOf("mac-1:/repo/b"), again.folded.value)
    }

    @Test
    fun samePathOnDifferentMacsIsTrackedIndependently() {
        val backing = mutableSetOf<String>()
        val p = prefs(backing)
        p.toggle("mac-1", "/repo")
        assertTrue(DrawerPrefs.key("mac-1", "/repo") in p.folded.value)
        assertFalse(DrawerPrefs.key("mac-2", "/repo") in p.folded.value)
    }

    @Test
    fun retainHostsDropsEntriesForUnpairedMacs() {
        val backing = mutableSetOf<String>()
        val p = prefs(backing)
        p.toggle("mac-1", "/repo/a")
        p.toggle("mac-2", "/repo/b")
        p.retainHosts(setOf("mac-2"))
        assertEquals(setOf("mac-2:/repo/b"), p.folded.value)
        assertEquals(setOf("mac-2:/repo/b"), prefs(backing).folded.value)
    }
}
