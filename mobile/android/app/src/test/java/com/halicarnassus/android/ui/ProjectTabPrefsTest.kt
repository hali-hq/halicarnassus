package com.halicarnassus.android.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ProjectTabPrefsTest {
    private fun prefs(backing: MutableMap<String, String> = mutableMapOf()) = ProjectTabPrefs(
        load = { backing.toMap() },
        save = { key, value -> if (value == null) backing.remove(key) else backing[key] = value },
    )

    private val tasks = "panel:fake/tasks"
    private val notes = "panel:fake/notes"
    private val files = "panel:fake/files"
    private val git = "panel:fake.site/git"

    @Test
    fun withNothingSavedTheCatalogOrderIsKept() {
        val available = listOf(THREADS_TAB, tasks, notes)
        assertEquals(available, resolveTabOrder(emptyList(), available))
    }

    @Test
    fun savedTabsKeepTheirOrderAndNewOnesFollowInCatalogOrder() {
        val saved = listOf(notes, THREADS_TAB, tasks)
        val available = listOf(THREADS_TAB, files, tasks, notes, git)
        assertEquals(listOf(notes, THREADS_TAB, tasks, files, git), resolveTabOrder(saved, available))
    }

    @Test
    fun tabsThatAreGoneAreDroppedAndDuplicatesIgnored() {
        val saved = listOf(git, tasks, tasks, THREADS_TAB)
        assertEquals(listOf(tasks, THREADS_TAB, notes), resolveTabOrder(saved, listOf(THREADS_TAB, tasks, notes)))
    }

    @Test
    fun fourTabsFitTheBarAndFiveSpillIntoMore() {
        val four = listOf(THREADS_TAB, tasks, notes, files)
        assertEquals(TabSplit(four, emptyList()), splitTabs(four))
        val five = four + git
        assertEquals(TabSplit(listOf(THREADS_TAB, tasks, notes), listOf(files, git)), splitTabs(five))
    }

    @Test
    fun movingATabClampsAtTheEnds() {
        val order = listOf(THREADS_TAB, tasks, notes)
        assertEquals(listOf(tasks, THREADS_TAB, notes), moveTab(order, 1, -1))
        assertEquals(listOf(THREADS_TAB, notes, tasks), moveTab(order, 1, 1))
        assertEquals(order, moveTab(order, 0, -1))
        assertEquals(order, moveTab(order, 2, 1))
        assertEquals(order, moveTab(order, 7, 1))
    }

    @Test
    fun orderSortAndLastProjectSurviveARestart() {
        val backing = mutableMapOf<String, String>()
        val first = prefs(backing)
        val default = listOf(THREADS_TAB, tasks, notes)
        first.setOrder("mac-1", "/repo/a", listOf(notes, THREADS_TAB, tasks), default)
        first.setSort(ThreadSort.NAME)
        first.setLastProject("mac-1", "/repo/a")

        val again = prefs(backing)
        val values = again.values.value
        assertEquals(listOf(notes, THREADS_TAB, tasks), again.order(values, "mac-1", "/repo/a"))
        assertEquals(emptyList<String>(), again.order(values, "mac-1", "/repo/b"))
        assertEquals(emptyList<String>(), again.order(values, "mac-2", "/repo/a"))
        assertEquals(ThreadSort.NAME, again.sort(values))
        assertEquals("/repo/a", again.lastProject("mac-1"))
    }

    @Test
    fun theDefaultOrderAndRecentSortAreNotStored() {
        val backing = mutableMapOf<String, String>()
        val p = prefs(backing)
        val default = listOf(THREADS_TAB, tasks)
        p.setOrder("mac-1", "/repo/a", listOf(tasks, THREADS_TAB), default)
        p.setSort(ThreadSort.RUNNING_FIRST)
        p.setOrder("mac-1", "/repo/a", default, default)
        p.setSort(ThreadSort.RECENT)
        assertTrue(backing.isEmpty())
        assertEquals(ThreadSort.RECENT, p.sort(p.values.value))
    }

    @Test
    fun unpairingAMacForgetsItsOrdersAndLastProjectOnly() {
        val backing = mutableMapOf<String, String>()
        val p = prefs(backing)
        val default = listOf(THREADS_TAB, tasks)
        p.setOrder("mac-1", "/repo/a", listOf(tasks, THREADS_TAB), default)
        p.setOrder("mac-2", "/repo/a", listOf(tasks, THREADS_TAB), default)
        p.setLastProject("mac-1", "/repo/a")
        p.setSort(ThreadSort.NAME)
        p.retainHosts(setOf("mac-2"))
        assertNull(p.lastProject("mac-1"))
        assertEquals(emptyList<String>(), p.order(p.values.value, "mac-1", "/repo/a"))
        assertEquals(listOf(tasks, THREADS_TAB), p.order(p.values.value, "mac-2", "/repo/a"))
        assertEquals(ThreadSort.NAME, p.sort(p.values.value))
        assertFalse(backing.keys.any { "mac-1" in it })
    }

    @Test
    fun unknownSortKeysFallBackToRecent() {
        assertEquals(ThreadSort.RECENT, ThreadSort.of("bogus"))
        assertEquals(ThreadSort.RECENT, ThreadSort.of(null))
        assertEquals(ThreadSort.NEEDS_INPUT, ThreadSort.of("needs-input"))
    }
}
