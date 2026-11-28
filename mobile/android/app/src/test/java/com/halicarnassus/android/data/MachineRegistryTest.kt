package com.halicarnassus.android.data

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class MachineRegistryTest {
    /** A stand-in for a Machine: an id, and which object it is. */
    private class Mac(val id: String)

    private val registry = MachineRegistry<Mac> { it.id }

    private fun ids() = registry.items.map { it.id }

    @Test
    fun pairedMacsGoLastAndAreChosen() {
        registry.put(Mac("a"))
        registry.put(Mac("b"))
        assertEquals(listOf("a", "b"), ids())
        assertEquals("b", registry.active)
    }

    @Test
    fun theSameMacAgainTakesItsPlaceAndHandsBackTheOld() {
        val old = Mac("a")
        registry.put(old)
        registry.put(Mac("b"))
        val again = Mac("a")
        assertSame(old, registry.put(again))
        assertEquals(listOf("a", "b"), ids())
        assertSame(again, registry["a"])
        assertEquals("a", registry.active)
        // Itself again replaces nothing.
        assertNull(registry.put(again))
    }

    @Test
    fun choosingOnlyTakesPairedMacs() {
        registry.put(Mac("a"))
        registry.put(Mac("b"))
        assertTrue(registry.select("a"))
        assertEquals("a", registry.active)
        assertEquals(false, registry.select("z"))
        assertEquals("a", registry.active)
    }

    @Test
    fun removingTheChosenMacChoosesTheNextOne() {
        listOf("a", "b", "c").forEach { registry.put(Mac(it)) }
        registry.select("b")
        registry.remove("b")
        assertEquals(listOf("a", "c"), ids())
        assertEquals("c", registry.active)
        registry.remove("c")
        assertEquals("a", registry.active)
        registry.remove("a")
        assertNull(registry.active)
        assertTrue(registry.items.isEmpty())
    }

    @Test
    fun removingAnotherKeepsTheChoice() {
        listOf("a", "b").forEach { registry.put(Mac(it)) }
        registry.remove("a")
        assertEquals("b", registry.active)
        assertNull(registry.remove("a"))
    }

    @Test
    fun resetFallsBackToTheFirst() {
        registry.reset(listOf(Mac("a"), Mac("b")), "b")
        assertEquals("b", registry.active)
        registry.reset(listOf(Mac("a"), Mac("b")), "gone")
        assertEquals("a", registry.active)
        registry.reset(emptyList(), "a")
        assertNull(registry.active)
    }

    @Test
    fun imagesAreCachedPerMac() {
        // Two Macs can hand out the same ref for different pictures.
        val one = HalImageFetcher.diskKey(HalImage("i:1", "aaaa"))
        val two = HalImageFetcher.diskKey(HalImage("i:1", "bbbb"))
        assertNotEquals(one, two)
        assertTrue(one.contains("aaaa") && one.contains("i:1"))
    }
}
