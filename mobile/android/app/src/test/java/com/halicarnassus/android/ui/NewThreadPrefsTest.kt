package com.halicarnassus.android.ui

import com.halicarnassus.core.ModelInfo
import com.halicarnassus.core.PermissionMode
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class NewThreadPrefsTest {
    private fun prefs(map: MutableMap<String, String> = mutableMapOf()) = NewThreadPrefs(
        read = { map[it] },
        write = { key, value -> if (value == null) map.remove(key) else map[key] = value },
    )

    private fun model(value: String, efforts: List<String> = emptyList(), default: Boolean = false) =
        ModelInfo(value, value, "Claude Code", efforts, default)

    private val opus = model("claude:opus", listOf("low", "medium", "high", "xhigh", "max"), default = true)
    private val sonnet = model("claude:sonnet", listOf("low", "medium", "high"))
    private val haiku = model("claude:haiku")
    private val models = listOf(opus, sonnet, haiku)

    @Test
    fun nothingSavedStartsOnAutoAndNewWorktree() {
        val p = prefs()
        assertNull(p.model)
        assertNull(p.effort)
        assertEquals(PermissionMode.AUTO, p.mode)
        assertTrue(p.newWorktree)
    }

    @Test
    fun choicesAreRemembered() {
        val map = mutableMapOf<String, String>()
        prefs(map).apply {
            model = "claude:sonnet"
            effort = "high"
            mode = PermissionMode.PLAN
            newWorktree = false
        }
        // A new store over the same storage, as after a restart.
        val again = prefs(map)
        assertEquals("claude:sonnet", again.model)
        assertEquals("high", again.effort)
        assertEquals(PermissionMode.PLAN, again.mode)
        assertFalse(again.newWorktree)

        again.newWorktree = true
        assertTrue(prefs(map).newWorktree)
    }

    @Test
    fun anUnknownSavedModeFallsBackToAuto() {
        assertEquals(PermissionMode.AUTO, permissionModeOf("SOMETHING_NEWER"))
        assertEquals(PermissionMode.AUTO, permissionModeOf(null))
        assertEquals(PermissionMode.FULL_ACCESS, permissionModeOf("FULL_ACCESS"))
    }

    @Test
    fun theRememberedModelWinsWhileOffered() {
        assertEquals(sonnet, pickModel(models, "claude:sonnet"))
    }

    @Test
    fun aModelNoLongerOfferedFallsBackToTheFoldersDefault() {
        assertEquals(opus, pickModel(models, "claude:gone"))
        assertEquals(opus, pickModel(models, null))
        // No default: the first.
        assertEquals(sonnet, pickModel(listOf(sonnet, haiku), "claude:gone"))
        assertNull(pickModel(emptyList(), "claude:sonnet"))
    }

    @Test
    fun aProviderThatNamesModesOffersOnlyThoseAndSwitchesToItsFirst() {
        val pi = ModelInfo("hal.pi:openai-codex/gpt", "GPT", "Pi", emptyList(), false, modes = listOf(PermissionMode.FULL_ACCESS))
        assertEquals(listOf(PermissionMode.FULL_ACCESS), permissionModes(pi))
        assertEquals(PermissionMode.FULL_ACCESS, modeAllowed(PermissionMode.AUTO, pi))
        // A provider that names none (an older Mac too) keeps every mode.
        assertEquals(PermissionMode.entries, permissionModes(sonnet))
        assertEquals(PermissionMode.PLAN, modeAllowed(PermissionMode.PLAN, sonnet))
        assertEquals(PermissionMode.entries, permissionModes(null))
    }

    @Test
    fun theRememberedEffortWinsWhenTheModelTakesIt() {
        assertEquals("high", pickEffort(sonnet, "high"))
        assertEquals("xhigh", pickEffort(opus, "xhigh"))
    }

    @Test
    fun anEffortTheModelDoesntTakeFallsBackToMediumOrTheFirst() {
        assertEquals("medium", pickEffort(sonnet, "xhigh"))
        assertEquals("medium", pickEffort(sonnet, null))
        assertEquals("low", pickEffort(model("m", listOf("low", "high")), "max"))
    }

    @Test
    fun aModelWithoutEffortHasNone() {
        assertNull(pickEffort(haiku, "high"))
        assertNull(pickEffort(null, "high"))
    }
}
