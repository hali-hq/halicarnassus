package com.halicarnassus.android.data

import com.halicarnassus.android.ui.SceneData
import com.halicarnassus.android.ui.SceneFit
import java.net.Socket
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Tests for screen-off pause timing, MachineCaches pause/LRU behavior, and SocketTransport. */
class BatteryOptimizationsTest {
    private fun scene(key: String) = SceneData(key, 24f, 24f, SceneFit.Contain, emptyList())

    @Test
    fun screenOffPausesImmediatelyAndAppSwitchUsesShortGrace() {
        assertEquals(0L, pauseDelayMs(isInteractive = false))
        assertEquals(10_000L, pauseDelayMs(isInteractive = true))
    }

    @Test
    fun machineCachesCapsIconsAndClearsOnlyIconsOnPauseWhileKeepingScenes() {
        val caches = MachineCaches()
        caches.putScenes(listOf("diagram-1" to scene("diagram-1"), "diagram-2" to scene("diagram-2")))
        caches.loadingIcons.add("in-flight-icon")
        for (i in 1..500) {
            caches.putIcon("icon-$i", scene("icon-$i"))
        }

        // Icon cache stays bounded at MAX_CACHED_ICONS (256) with LRU eviction.
        assertEquals(Machine.MAX_CACHED_ICONS, caches.icons.value.size)
        assertFalse("icon-1" in caches.icons.value)
        assertFalse("icon-244" in caches.icons.value)
        assertTrue("icon-245" in caches.icons.value)
        assertTrue("icon-500" in caches.icons.value)

        // On pause: built-in icons & in-flight set are cleared, while plugin scenes remain intact
        // (Rust core skips resending already-emitted scenes after resume).
        caches.onPause()
        assertTrue(caches.icons.value.isEmpty())
        assertTrue(caches.loadingIcons.isEmpty())
        assertEquals(setOf("diagram-1", "diagram-2"), caches.scenes.value.keys)

        // On dispose: clearAll drops both scenes and icons.
        caches.clearAll()
        assertTrue(caches.scenes.value.isEmpty())
        assertTrue(caches.icons.value.isEmpty())
    }

    @Test
    fun onlyPluginIconsAreAskedForAgain() {
        val caches = MachineCaches()
        caches.putIcon("copy", scene("copy"))
        caches.putIcon("hal.pi/pi", scene("pi"))
        assertEquals(listOf("hal.pi/pi"), caches.pluginIconNames())
    }

    @Test
    fun theOldPluginIconStaysUntilTheAnswer() {
        val caches = MachineCaches()
        caches.putIcon("hal.pi/pi", scene("old"))
        assertTrue(caches.startIconFetch("hal.pi/pi", refetch = true))
        assertEquals("old", caches.icons.value["hal.pi/pi"]?.key)
        // No answer (the connection dropped): the old one stays.
        assertFalse(caches.finishIconFetch("hal.pi/pi", null))
        assertEquals("old", caches.icons.value["hal.pi/pi"]?.key)
        assertTrue(caches.startIconFetch("hal.pi/pi", refetch = true))
        assertFalse(caches.finishIconFetch("hal.pi/pi", scene("new")))
        assertEquals("new", caches.icons.value["hal.pi/pi"]?.key)
    }

    @Test
    fun aRefetchWhileInFlightAsksAgainWhenItLands() {
        val caches = MachineCaches()
        assertTrue(caches.startIconFetch("hal.pi/pi", refetch = false))
        // Plugins changed while that one was out: its answer may be from before.
        assertFalse(caches.startIconFetch("hal.pi/pi", refetch = true))
        assertTrue(caches.finishIconFetch("hal.pi/pi", scene("before")))
        assertTrue(caches.startIconFetch("hal.pi/pi", refetch = false))
        assertFalse(caches.finishIconFetch("hal.pi/pi", scene("after")))
        // A plain ask while in flight doesn't.
        assertTrue(caches.startIconFetch("copy", refetch = false))
        assertFalse(caches.startIconFetch("copy", refetch = false))
        assertFalse(caches.finishIconFetch("copy", scene("copy")))
        // A reconnect: nothing in flight, nothing stale.
        assertTrue(caches.startIconFetch("x/y", refetch = false))
        assertFalse(caches.startIconFetch("x/y", refetch = true))
        caches.onReconnect()
        assertTrue(caches.startIconFetch("x/y", refetch = false))
        assertFalse(caches.finishIconFetch("x/y", null))
    }

    @Test
    fun serialExecutorPreservesFifoOrderOnSharedPoolAndDropsAfterShutdown() {
        val pool = Executors.newFixedThreadPool(2)
        try {
            val serial = SerialExecutor(pool)
            val observed = ArrayList<Int>()
            val latch = CountDownLatch(100)
            for (i in 0 until 100) {
                assertTrue(
                    serial.execute {
                        observed.add(i)
                        latch.countDown()
                    },
                )
            }
            assertTrue(latch.await(5, TimeUnit.SECONDS))
            assertEquals((0 until 100).toList(), observed)

            serial.shutdown()
            assertFalse(serial.execute { })
        } finally {
            pool.shutdownNow()
        }
    }

    @Test
    fun closeSocketOffMainDispatchesOnMainThreadAndClosesInlineOffMain() {
        val dispatched = AtomicInteger(0)
        val inlineExecutor = java.util.concurrent.Executor { task ->
            dispatched.incrementAndGet()
            task.run()
        }

        val socket1 = Socket()
        closeSocketOffMain(socket1, inlineExecutor, isMainThread = { true })
        assertTrue(socket1.isClosed)
        assertEquals(1, dispatched.get())

        val socket2 = Socket()
        closeSocketOffMain(socket2, inlineExecutor, isMainThread = { false })
        assertTrue(socket2.isClosed)
        assertEquals(1, dispatched.get())
    }
}
