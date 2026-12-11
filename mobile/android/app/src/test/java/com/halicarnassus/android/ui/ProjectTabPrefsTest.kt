package com.halicarnassus.android.ui

import com.halicarnassus.core.ThreadInfo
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
    fun aComputerOpensOnItsLastProjectElseItsFirst() {
        val paths = listOf("/w/alpha", "/w/beta")
        assertEquals("/w/beta", defaultProject("/w/beta", paths))
        // The last one went (removed or archived): the first listed.
        assertEquals("/w/alpha", defaultProject("/w/gone", paths))
        // Nothing remembered: the first listed.
        assertEquals("/w/alpha", defaultProject(null, paths))
        // The list hasn't come yet: the last one, else none.
        assertEquals("/w/beta", defaultProject("/w/beta", emptyList()))
        assertNull(defaultProject(null, emptyList()))
    }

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
    fun backgroundWorkersAreHiddenUntilShownAndThatSurvivesARestart() {
        val backing = mutableMapOf<String, String>()
        val first = prefs(backing)
        assertFalse(first.showWorkers(first.values.value))
        first.setShowWorkers(true)
        assertTrue(prefs(backing).let { it.showWorkers(it.values.value) })
        first.setShowWorkers(false)
        assertTrue("hidden is the default: nothing stored", backing.isEmpty())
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

    @Test
    fun expandedThreadsPersistPerMacAndAreCleanedUpWhenUnpaired() {
        fun t(id: String, parent: String? = null) = ThreadInfo(
            id = id, title = id, project = "/p", cwd = "/p", branch = null, running = false,
            needsInput = false, pendingQuestion = false, bgAgents = 0, bgCommands = 0,
            unseen = false, background = false, updatedAt = 0, parent = parent, model = null,
            modelId = null, modelName = null, effort = null, effortLevels = emptyList(),
            mode = null, context = null, outbox = emptyList(),
        )
        val threads = listOf(t("a"), t("a1", parent = "a"), t("b")).associateBy { it.id }
        val backing = mutableMapOf<String, String>()
        val first = prefs(backing)
        first.setThreadExpanded("mac-1", "a1", expand = true, threads = threads)
        first.setThreadExpanded("mac-2", "b", expand = true, threads = threads)

        val again = prefs(backing)
        assertEquals(setOf("a", "a1"), again.expandedThreads(again.values.value, "mac-1"))
        assertEquals(setOf("b"), again.expandedThreads(again.values.value, "mac-2"))

        // Collapsing a and a1 removes the empty key.
        again.setThreadExpanded("mac-1", "a", expand = false, threads = threads)
        again.setThreadExpanded("mac-1", "a1", expand = false, threads = threads)
        assertEquals(emptySet<String>(), again.expandedThreads(again.values.value, "mac-1"))
        assertFalse(backing.keys.any { "mac-1" in it })

        // Unpairing mac-2 drops its expanded threads too.
        again.retainHosts(setOf("mac-1"))
        assertEquals(emptySet<String>(), again.expandedThreads(again.values.value, "mac-2"))
        assertTrue(backing.isEmpty())
    }

    @Test
    fun appAndThreadTabOrdersPersistAndClearOnUnpair() {
        val backing = mutableMapOf<String, String>()
        val first = prefs(backing)
        val appDefault = listOf(PROJECTS_TAB, tasks, notes)
        val threadDefault = listOf(files, git)
        first.setAppOrder("mac-1", listOf(notes, PROJECTS_TAB, tasks), appDefault)
        first.setThreadOrder("mac-1", "/repo/a", listOf(git, files), threadDefault)
        first.setAppOrder("mac-2", listOf(tasks, PROJECTS_TAB, notes), appDefault)
        first.setThreadOrder("mac-2", "/repo/a", listOf(git, files), threadDefault)

        val again = prefs(backing)
        val values = again.values.value
        assertEquals(listOf(notes, PROJECTS_TAB, tasks), again.appOrder(values, "mac-1"))
        assertEquals(listOf(git, files), again.threadOrder(values, "mac-1", "/repo/a"))
        assertEquals(emptyList<String>(), again.threadOrder(values, "mac-1", "/repo/b"))

        // Resetting to default removes the stored keys.
        again.setAppOrder("mac-1", appDefault, appDefault)
        again.setThreadOrder("mac-1", "/repo/a", threadDefault, threadDefault)
        assertEquals(emptyList<String>(), again.appOrder(again.values.value, "mac-1"))
        assertEquals(emptyList<String>(), again.threadOrder(again.values.value, "mac-1", "/repo/a"))
        assertFalse(backing.keys.any { "mac-1" in it })

        // Unpairing mac-2 removes both its app and thread orders.
        again.retainHosts(setOf("mac-1"))
        assertEquals(emptyList<String>(), again.appOrder(again.values.value, "mac-2"))
        assertEquals(emptyList<String>(), again.threadOrder(again.values.value, "mac-2", "/repo/a"))
        assertTrue(backing.isEmpty())
    }
}
