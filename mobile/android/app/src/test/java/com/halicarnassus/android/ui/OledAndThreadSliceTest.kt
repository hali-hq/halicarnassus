package com.halicarnassus.android.ui

import androidx.lifecycle.Lifecycle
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

class OledAndThreadSliceTest {
    private fun thread(
        id: String,
        title: String = "Thread $id",
        parent: String? = null,
        running: Boolean = false,
        updatedAt: Long = 1L,
    ) = ThreadInfo(
        id = id,
        title = title,
        project = "/p",
        cwd = "/p",
        branch = null,
        running = running,
        needsInput = false,
        pendingQuestion = false,
        bgAgents = 0,
        bgCommands = 0,
        unseen = false,
        background = false,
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
    )

    @Test
    fun shouldAnimatePulseRequiresVisibleAnimatorEnabledAndResumed() {
        assertTrue(shouldAnimatePulse(surfaceVisible = true, animatorScaleEnabled = true, lifecycleState = Lifecycle.State.RESUMED))

        // Occluded by drawer, stack layer, or full-screen viewer.
        assertFalse(shouldAnimatePulse(surfaceVisible = false, animatorScaleEnabled = true, lifecycleState = Lifecycle.State.RESUMED))
        // Reduced motion (ANIMATOR_DURATION_SCALE == 0).
        assertFalse(shouldAnimatePulse(surfaceVisible = true, animatorScaleEnabled = false, lifecycleState = Lifecycle.State.RESUMED))
        // Non-resumed lifecycle states (covered by Dialog, split-screen paused, or backgrounded).
        assertFalse(shouldAnimatePulse(surfaceVisible = true, animatorScaleEnabled = true, lifecycleState = Lifecycle.State.STARTED))
        assertFalse(shouldAnimatePulse(surfaceVisible = true, animatorScaleEnabled = true, lifecycleState = Lifecycle.State.CREATED))
        assertFalse(shouldAnimatePulse(surfaceVisible = true, animatorScaleEnabled = true, lifecycleState = Lifecycle.State.INITIALIZED))
        assertFalse(shouldAnimatePulse(surfaceVisible = true, animatorScaleEnabled = true, lifecycleState = Lifecycle.State.DESTROYED))
    }

    @Test
    fun pulseAlphaSteppedWaveIsBoundedAndPeriodic() {
        val alphas = (0 until PULSE_STEPS_PER_CYCLE).map(::pulseAlphaForStep)
        assertEquals(0.25f, alphas.first(), 1e-4f)
        assertEquals(1.0f, alphas[PULSE_STEPS_PER_CYCLE / 2], 1e-4f)
        assertTrue(alphas.all { it in 0.25f..1.0f })
        assertEquals(alphas.first(), pulseAlphaForStep(PULSE_STEPS_PER_CYCLE), 1e-4f)
    }

    @Test
    fun unrelatedThreadUpdatesEmitZeroTimesToThreadScreenSlice() = runBlocking {
        val parent = thread("parent", title = "Parent")
        val active = thread("active", title = "Active", parent = "parent")
        val child = thread("child", title = "Child", parent = "active", running = false)
        val other = thread("other", title = "Other", running = false)

        val allThreads = MutableStateFlow(
            mapOf(
                parent.id to parent,
                active.id to active,
                child.id to child,
                other.id to other,
            ),
        )

        val emitted = mutableListOf<ThreadSlice>()
        val job = launch(start = CoroutineStart.UNDISPATCHED) {
            allThreads
                .map { threadSliceFor(it, "active") }
                .distinctUntilChanged()
                .collect { emitted.add(it) }
        }

        // Initial emission.
        assertEquals(1, emitted.size)

        // 50 updates to unrelated threads produce 0 emissions.
        for (i in 1..50) {
            val updatedOther = other.copy(title = "Other $i", running = i % 2 == 0, updatedAt = i.toLong())
            allThreads.value = allThreads.value + (other.id to updatedOther) + ("extra-$i" to thread("extra-$i"))
            yield()
        }
        assertEquals(1, emitted.size)

        // Updating the active thread emits.
        allThreads.value = allThreads.value + (active.id to active.copy(running = true))
        yield()
        assertEquals(2, emitted.size)
        assertEquals(true, emitted.last().thread?.running)

        // Updating a subthread of the active thread emits.
        allThreads.value = allThreads.value + (child.id to child.copy(running = true))
        yield()
        assertEquals(3, emitted.size)
        assertEquals(1, emitted.last().subthreads.working)

        // Updating the parent's title emits.
        allThreads.value = allThreads.value + (parent.id to parent.copy(title = "Parent Renamed"))
        yield()
        assertEquals(4, emitted.size)
        assertEquals("Parent Renamed", emitted.last().parentTitle)

        job.cancel()
    }
}
