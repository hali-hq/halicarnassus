package com.halicarnassus.android.ui

import com.halicarnassus.core.PermissionMode
import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.ThreadInfo
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.yield
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class HubAndPrefsBatteryTest {
    private fun thread(
        id: String,
        project: String = "/repo/p0",
        title: String = "Thread $id",
        parent: String? = null,
        running: Boolean = false,
        needsInput: Boolean = false,
        pendingQuestion: Boolean = false,
        unseen: Boolean = false,
        background: Boolean = false,
        asked: ULong? = null,
        updatedAt: Long = 100L,
    ) = ThreadInfo(
        id = id,
        title = title,
        project = project,
        cwd = project,
        branch = null,
        running = running,
        needsInput = needsInput,
        pendingQuestion = pendingQuestion,
        bgAgents = 0,
        bgCommands = 0,
        unseen = unseen,
        background = background,
        updatedAt = updatedAt,
        parent = parent,
        model = null,
        modelId = null,
        modelName = null,
        effort = null,
        effortLevels = emptyList(),
        mode = null,
        context = null,
        outbox = emptyList(),
        asked = asked,
    )

    @Test
    fun singlePassThreadRowsByProjectAndNeedsInputMatchReference() {
        val projects = (0 until 10).map { p ->
            val path = "/repo/p$p"
            val ids = (0 until 10).map { t -> "p${p}_t$t" }
            ProjectInfo(path = path, name = "p$p", icon = null, git = true, threads = ids)
        }
        val all = LinkedHashMap<String, ThreadInfo>()
        for (p in 0 until 10) {
            val path = "/repo/p$p"
            for (t in 0 until 10) {
                val id = "p${p}_t$t"
                val parent = if (t >= 7) "p${p}_t0" else null
                all[id] = thread(
                    id = id,
                    project = path,
                    parent = parent,
                    running = t == 1 || t == 8,
                    needsInput = t == 2 || t == 9,
                    pendingQuestion = t == 9,
                    unseen = t == 3,
                    background = t == 8,
                    updatedAt = (p * 100 + t).toLong(),
                )
            }
        }

        val byProject = threadRowsByProject(projects, all)
        for (project in projects) {
            assertEquals(threadRows(project, all), byProject[project.path])
        }

        val waiting = needsInputFromRows(projects, byProject)
        assertEquals(needsInputThreads(projects, all), waiting)
        assertEquals(20, waiting.size)
        // Newest first.
        assertTrue(waiting.zipWithNext().all { (a, b) -> a.first.updatedAt >= b.first.updatedAt })

        // Precomputed tree overloads match project+all entry points.
        val p0 = projects[0]
        val tree0 = byProject.getValue(p0.path)
        for (sort in ThreadSort.entries) {
            assertEquals(
                hubThreadRows(p0, all, query = "", sort = sort, expanded = setOf("p0_t0")),
                hubThreadRows(tree0, query = "", sort = sort, expanded = setOf("p0_t0")),
            )
            assertEquals(
                hubThreadRows(p0, all, query = "t", sort = sort),
                hubThreadRows(tree0, query = "t", sort = sort),
            )
        }
        assertEquals(
            nowRows(p0, all, query = "", today = 50L),
            nowRows(tree0, query = "", today = 50L),
        )
    }

    @Test
    fun threadRowsFiltersCrossProjectChildrenExplicitly() {
        val projectA = ProjectInfo(path = "/repo/a", name = "a", icon = null, git = true, threads = listOf("a1"))
        val projectB = ProjectInfo(path = "/repo/b", name = "b", icon = null, git = true, threads = listOf("b1"))
        val all = mapOf(
            "a1" to thread("a1", project = "/repo/a", updatedAt = 10L),
            "a_child" to thread("a_child", project = "/repo/a", parent = "a1", updatedAt = 20L),
            // Child whose parent is in /repo/a, but itself belongs to /repo/b:
            // must NOT appear indented under a1 in projectA's rows.
            "b_cross" to thread("b_cross", project = "/repo/b", parent = "a1", updatedAt = 30L),
            "b1" to thread("b1", project = "/repo/b", updatedAt = 5L),
        )

        val rows = threadRowsByProject(listOf(projectA, projectB), all)
        assertEquals(listOf("a1", "a_child"), rows.getValue("/repo/a").map { it.thread.id })
        assertEquals(listOf(0, 1), rows.getValue("/repo/a").map { it.depth })
        assertEquals(listOf("b1"), rows.getValue("/repo/b").map { it.thread.id })
    }

    @Test
    fun descendantCountsHandlesDeepTreeBackgroundUnseenAndCycles() {
        val threads = listOf(
            thread("root"),
            thread("c1", parent = "root", needsInput = true, pendingQuestion = false),
            thread("c2", parent = "root", running = true),
            thread("c3", parent = "c1", needsInput = true, pendingQuestion = true),
            thread("c4", parent = "c2", unseen = true, background = false),
            thread("c5", parent = "c2", unseen = true, background = true),
            // Cycle back to root must not infinite-loop or double-count.
            thread("c6", parent = "c3"),
        ).associateBy { it.id }

        val counts = descendantCounts(childrenByParent(threads.values), "root")
        assertEquals(
            SubthreadCounts(
                live = 6,
                needsInput = 2,
                hasQuestion = true,
                working = 1,
                unseen = 1,
            ),
            counts,
        )
    }

    @Test
    fun threadPanelsSliceIgnoresUnrelatedThreadUpdates() = runBlocking {
        val target = thread("target", title = "Target")
        val other = thread("other", title = "Other")
        val flow = MutableStateFlow(mapOf(target.id to target, other.id to other))

        val emitted = mutableListOf<ThreadPanelsSlice>()
        val job = launch(start = CoroutineStart.UNDISPATCHED) {
            flow.map { threadPanelsSliceFor(it, "target") }
                .distinctUntilChanged()
                .collect { emitted.add(it) }
        }

        assertEquals(1, emitted.size)
        assertFalse(emitted.last().hasFamily)

        // 25 unrelated thread updates AND streaming updates on target itself produce 0 emissions.
        for (i in 1..25) {
            flow.value = flow.value +
                (other.id to other.copy(running = i % 2 == 0, updatedAt = i.toLong())) +
                (target.id to target.copy(running = i % 2 == 1, title = "Streaming $i", updatedAt = i.toLong()))
            yield()
        }
        assertEquals(1, emitted.size)

        // Adding a child of target flips hasFamily to true and emits once.
        val child = thread("child", parent = "target")
        flow.value = flow.value + (child.id to child)
        yield()
        assertEquals(2, emitted.size)
        assertTrue(emitted.last().hasFamily)

        // Changing target's project emits once.
        flow.value = flow.value + (target.id to target.copy(project = "/repo/other"))
        yield()
        assertEquals(3, emitted.size)
        assertEquals("/repo/other", emitted.last().project)

        job.cancel()
    }

    @Test
    fun macAttentionPrioritizesNeedsInputOverAskedOverUnseen() {
        val none = listOf(thread("a"))
        assertEquals(TabAttention.NONE, macAttention(none) { false })

        val unseen = listOf(thread("a", unseen = true))
        assertEquals(TabAttention.UNSEEN, macAttention(unseen) { false })

        val asked = listOf(thread("a", unseen = true), thread("b", asked = 1uL))
        assertEquals(TabAttention.ASKED, macAttention(asked) { false })
        // Dismissed question falls back to unseen.
        assertEquals(TabAttention.UNSEEN, macAttention(asked) { it.id == "b" })

        val waiting = asked + thread("c", needsInput = true)
        assertEquals(TabAttention.NEEDS_INPUT, macAttention(waiting) { false })

        assertEquals(TabAttention.NEEDS_INPUT, maxAttention(TabAttention.UNSEEN, TabAttention.NEEDS_INPUT))
        assertEquals(TabAttention.ASKED, maxAttention(TabAttention.ASKED, TabAttention.UNSEEN))
    }

    @Test
    fun projectTabPrefsBatchesRetainHostsAndIsolatesNarrowSlices() = runBlocking {
        val backing = mutableMapOf<String, String>()
        var singleWrites = 0
        var batchWrites = 0
        val prefs = ProjectTabPrefs(
            load = { backing.toMap() },
            save = { k, v ->
                singleWrites++
                if (v == null) backing.remove(k) else backing[k] = v
            },
            saveBatch = { batch ->
                batchWrites++
                for ((k, v) in batch) {
                    if (v == null) backing.remove(k) else backing[k] = v
                }
            },
        )

        val defaultOrder = listOf(THREADS_TAB, "panel:a", "panel:b")
        prefs.setOrder("mac-1", "/repo/a", listOf("panel:a", THREADS_TAB, "panel:b"), defaultOrder)
        prefs.setOrder("mac-1", "/repo/b", listOf("panel:b", THREADS_TAB, "panel:a"), defaultOrder)
        prefs.setAppOrder("mac-1", listOf("panel:a", PROJECTS_TAB), listOf(PROJECTS_TAB, "panel:a"))
        prefs.setLastProject("mac-1", "/repo/a")
        prefs.setView("mac-1", "/repo/a", ThreadsView.ALL)
        prefs.setOrder("mac-2", "/repo/a", listOf("panel:a", THREADS_TAB, "panel:b"), defaultOrder)

        // Subscribe to project B's order slice and mac-2's appOrder slice.
        val projectBOrders = mutableListOf<List<String>>()
        val mac2AppOrders = mutableListOf<List<String>>()
        val jobB = launch(start = CoroutineStart.UNDISPATCHED) {
            prefs.orderFlow("mac-1", "/repo/b").collect { projectBOrders.add(it) }
        }
        val jobMac2 = launch(start = CoroutineStart.UNDISPATCHED) {
            prefs.appOrderFlow("mac-2").collect { mac2AppOrders.add(it) }
        }
        assertEquals(1, projectBOrders.size)
        assertEquals(1, mac2AppOrders.size)

        // Updating project A's view and order must NOT emit on project B or mac-2 slices.
        prefs.setView("mac-1", "/repo/a", ThreadsView.ARCHIVED)
        prefs.setOrder("mac-1", "/repo/a", listOf("panel:b", "panel:a", THREADS_TAB), defaultOrder)
        yield()
        assertEquals(1, projectBOrders.size)
        assertEquals(1, mac2AppOrders.size)

        // retainHosts removes all 5 keys for mac-1 in a single batch transaction (0 extra singleWrites).
        val writesBefore = singleWrites
        val valuesEmissions = mutableListOf<Map<String, String>>()
        val jobValues = launch(start = CoroutineStart.UNDISPATCHED) {
            prefs.values.collect { valuesEmissions.add(it) }
        }
        prefs.retainHosts(setOf("mac-2"))
        yield()

        assertEquals(writesBefore, singleWrites)
        assertEquals(1, batchWrites)
        // Initial + 1 batched removal emission (not 5).
        assertEquals(2, valuesEmissions.size)
        assertFalse(backing.keys.any { "mac-1" in it })
        assertTrue(backing.keys.any { "mac-2" in it })

        jobB.cancel()
        jobMac2.cancel()
        jobValues.cancel()
    }

    @Test
    fun draftStoreRemoveHostsBatchesWritesAndEmissions() = runBlocking {
        val backing = mutableMapOf<String, String>()
        var singleWrites = 0
        var batchWrites = 0
        val store = DraftStore(
            load = { backing.toMap() },
            save = { k, v ->
                singleWrites++
                if (v == null) backing.remove(k) else backing[k] = v
            },
            saveBatch = { batch ->
                batchWrites++
                for ((k, v) in batch) {
                    if (v == null) backing.remove(k) else backing[k] = v
                }
            },
        )

        store.setThreadDraft("gone", "t1", "hello")
        store.setThreadDraft("gone", "t2", "world")
        store.setNewThreadDraft(NewThreadDraft("n1", "gone", "/p", "draft 1", updatedAt = 1L))
        store.setNewThreadDraft(NewThreadDraft("n2", "gone", "/p", "draft 2", updatedAt = 2L))
        store.setThreadDraft("keep", "t3", "stay")

        val writesBefore = singleWrites
        val emissions = mutableListOf<DraftsSnapshot>()
        val job = launch(start = CoroutineStart.UNDISPATCHED) {
            store.drafts.collect { emissions.add(it) }
        }

        store.retainHosts(setOf("keep"))
        yield()

        assertEquals(writesBefore, singleWrites)
        assertEquals(1, batchWrites)
        // Initial + 1 batched emission for 4 removed drafts.
        assertEquals(2, emissions.size)
        assertEquals("stay", store.threadDraft("keep", "t3"))
        assertTrue(store.drafts.value.newThreads.isEmpty())
        assertEquals(1, backing.size)

        job.cancel()
    }

    @Test
    fun newThreadPrefsSkipsUnchangedWritesAndBatchesSaveDefaults() {
        val backing = mutableMapOf<String, String>()
        var singleWrites = 0
        var batchWrites = 0
        val prefs = NewThreadPrefs(
            read = { backing[it] },
            write = { k, v ->
                singleWrites++
                if (v == null) backing.remove(k) else backing[k] = v
            },
            writeBatch = { batch ->
                batchWrites++
                for ((k, v) in batch) {
                    if (v == null) backing.remove(k) else backing[k] = v
                }
            },
        )

        // Setting default values when nothing is stored triggers 0 writes.
        prefs.mode = PermissionMode.AUTO
        prefs.newWorktree = true
        assertEquals(0, singleWrites)

        // saveDefaults batches all 3 changed fields into 1 writeBatch call.
        prefs.saveDefaults(
            model = "claude:opus",
            effort = "high",
            mode = PermissionMode.PLAN,
            newWorktree = false,
        )
        assertEquals(0, singleWrites)
        assertEquals(1, batchWrites)
        assertEquals("claude:opus", prefs.model)
        assertEquals("high", prefs.effort)
        assertEquals(PermissionMode.PLAN, prefs.mode)
        assertFalse(prefs.newWorktree)

        // Calling saveDefaults again with identical values triggers 0 writes.
        prefs.saveDefaults(
            model = "claude:opus",
            effort = "high",
            mode = PermissionMode.PLAN,
            newWorktree = false,
        )
        assertEquals(0, singleWrites)
        assertEquals(1, batchWrites)

        // Individual setters skip identical values.
        prefs.model = "claude:opus"
        prefs.effort = "high"
        prefs.mode = PermissionMode.PLAN
        prefs.newWorktree = false
        assertEquals(0, singleWrites)

        // Changing one field writes once.
        prefs.effort = "medium"
        assertEquals(1, singleWrites)
        assertEquals("medium", prefs.effort)
    }

    @Test
    fun dismissedQuestionsSkipsUnchangedWritesAndPersistsChanges() {
        var stored = emptySet<String>()
        var saves = 0
        val dq = DismissedQuestions(
            load = { stored },
            save = {
                saves++
                stored = it
            },
        )
        val t = thread("t1", asked = 42uL)
        dq.dismiss("mac-1", t)
        assertEquals(1, saves)
        assertTrue(DismissedQuestions.isDismissed(dq.keys.value, "mac-1", t))

        // Dismissing the same question again is a no-op.
        dq.dismiss("mac-1", t)
        assertEquals(1, saves)

        // Restoring removes it and saves once.
        dq.restore("mac-1", "t1")
        assertEquals(2, saves)
        assertFalse(DismissedQuestions.isDismissed(dq.keys.value, "mac-1", t))

        // Restoring again is a no-op.
        dq.restore("mac-1", "t1")
        assertEquals(2, saves)
    }
}
