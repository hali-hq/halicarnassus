package com.halicarnassus.android.ui

import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.joinAll
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class AttachmentsTest {
    @Test
    fun cancelStopsInFlightUploadImmediately() = runBlocking(Dispatchers.Default) {
        val coordinator = AttachmentUploadCoordinator<String>(this)
        val started = CompletableDeferred<Unit>()
        val cancelled = CompletableDeferred<Boolean>()

        val job = coordinator.launch("photo-1") {
            started.complete(Unit)
            try {
                delay(60_000)
                cancelled.complete(false)
            } catch (e: CancellationException) {
                cancelled.complete(true)
                throw e
            }
        }

        started.await()
        coordinator.cancel("photo-1")
        job.join()

        assertTrue(job.isCancelled)
        assertTrue(cancelled.await())
    }

    @Test
    fun sixSimultaneousUploadsNeverExceedConcurrencyTwo() = runBlocking(Dispatchers.Default) {
        val coordinator = AttachmentUploadCoordinator<String>(this)
        val active = AtomicInteger(0)
        val maxObserved = AtomicInteger(0)
        val completed = AtomicInteger(0)

        val jobs = (1..6).map { i ->
            coordinator.launch("photo-$i") {
                val now = active.incrementAndGet()
                maxObserved.updateAndGet { prev -> maxOf(prev, now) }
                try {
                    delay(40)
                    completed.incrementAndGet()
                } finally {
                    active.decrementAndGet()
                }
            }
        }

        jobs.joinAll()

        assertEquals(6, completed.get())
        assertEquals(AttachmentUploadCoordinator.MAX_CONCURRENT_UPLOADS, maxObserved.get())
    }

    @Test
    fun repickingSameKeyBeforeFirstCancellationFinishesPreservesNewJob() = runBlocking(Dispatchers.Default) {
        val coordinator = AttachmentUploadCoordinator<String>(this)
        val firstStarted = CompletableDeferred<Unit>()
        val allowFirstFinally = CompletableDeferred<Unit>()
        val secondStarted = CompletableDeferred<Unit>()

        val firstJob = coordinator.launch("photo-1") {
            firstStarted.complete(Unit)
            try {
                delay(60_000)
            } finally {
                kotlinx.coroutines.withContext(kotlinx.coroutines.NonCancellable) {
                    allowFirstFinally.await()
                }
            }
        }
        firstStarted.await()

        // Cancel first upload and immediately re-pick the same key before first's finally runs.
        coordinator.cancel("photo-1")
        val secondJob = coordinator.launch("photo-1") {
            secondStarted.complete(Unit)
            delay(60_000)
        }
        secondStarted.await()

        // Now let firstJob finish its finally block; it must NOT remove secondJob from the map.
        allowFirstFinally.complete(Unit)
        firstJob.join()

        coordinator.cancel("photo-1")
        secondJob.join()
        assertTrue(firstJob.isCancelled)
        assertTrue(secondJob.isCancelled)
    }

    @Test
    fun cancelAllCancelsEveryInFlightUpload() = runBlocking(Dispatchers.Default) {
        val coordinator = AttachmentUploadCoordinator<String>(this)
        val started = CompletableDeferred<Unit>()
        val jobs = (1..3).map { i ->
            coordinator.launch("photo-$i") {
                if (i == 1) started.complete(Unit)
                delay(60_000)
            }
        }
        started.await()

        coordinator.cancelAll()
        jobs.joinAll()

        assertTrue(jobs.all { it.isCancelled })
    }
}
