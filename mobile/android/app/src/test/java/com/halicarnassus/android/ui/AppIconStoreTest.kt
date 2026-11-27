package com.halicarnassus.android.ui

import org.junit.Assert.assertEquals
import org.junit.Test

class AppIconStoreTest {
    /** Mirrors PackageManager: null is the manifest default (only ORIGINAL on). */
    private class FakeAliases(vararg on: HalAppIcon) : LauncherAliases {
        val states = mutableMapOf<HalAppIcon, Boolean>().apply { on.forEach { put(it, true) } }
        val writes = mutableListOf<Pair<HalAppIcon, Boolean>>()

        override fun isEnabled(icon: HalAppIcon) = states[icon] ?: icon.isDefault
        override fun isExplicitlyEnabled(icon: HalAppIcon) = states[icon] == true
        override fun setEnabled(icon: HalAppIcon, enabled: Boolean) {
            check(enabled || HalAppIcon.entries.any { it != icon && isEnabled(it) }) {
                "disabling $icon would leave no launcher entry"
            }
            states[icon] = enabled
            writes += icon to enabled
        }

        fun enabled() = HalAppIcon.entries.filter { isEnabled(it) }
    }

    @Test
    fun freshInstallKeepsTheDefaultWithoutWriting() {
        val aliases = FakeAliases()
        val store = AppIconStore(aliases)
        assertEquals(HalAppIcon.ORIGINAL, store.icon.value)
        assertEquals(listOf(HalAppIcon.ORIGINAL), aliases.enabled())
        assertEquals(emptyList<Pair<HalAppIcon, Boolean>>(), aliases.writes)
    }

    @Test
    fun initRepairsTwoEnabledAliases() {
        // The process died after enabling NIGHT, before disabling the default.
        val aliases = FakeAliases(HalAppIcon.NIGHT)
        val store = AppIconStore(aliases)
        assertEquals(HalAppIcon.NIGHT, store.icon.value)
        assertEquals(listOf(HalAppIcon.NIGHT), aliases.enabled())
    }

    @Test
    fun setSwitchesEnablingBeforeDisabling() {
        val aliases = FakeAliases()
        val store = AppIconStore(aliases)
        store.set(HalAppIcon.STORM)
        assertEquals(HalAppIcon.STORM, store.icon.value)
        assertEquals(listOf(HalAppIcon.STORM), aliases.enabled())
        assertEquals(listOf(HalAppIcon.STORM to true, HalAppIcon.ORIGINAL to false), aliases.writes)
    }

    @Test
    fun setToTheCurrentIconStillRepairs() {
        val aliases = FakeAliases(HalAppIcon.MIDDAY)
        val store = AppIconStore(aliases)
        aliases.states[HalAppIcon.BLUEPRINT] = true // something enabled another one since
        store.set(HalAppIcon.MIDDAY)
        assertEquals(listOf(HalAppIcon.MIDDAY), aliases.enabled())
    }
}
