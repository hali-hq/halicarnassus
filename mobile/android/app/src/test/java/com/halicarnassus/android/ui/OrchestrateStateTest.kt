package com.halicarnassus.android.ui

import com.halicarnassus.core.ProjectInfo
import org.junit.Assert.assertEquals
import org.junit.Test

/** The Orchestrate chip, as the Mac's composer has it (`orchestrate_state` there). */
class OrchestrateStateTest {
    private fun state(on: Boolean, shown: Boolean) = OrchestrateState(on, shown)

    @Test
    fun withNoChoiceItFollowsTheProjectsSettingAsItChanges() {
        assertEquals(state(on = false, shown = true), orchestrateState(null, offered = false))
        assertEquals(state(on = true, shown = true), orchestrateState(null, offered = true))
    }

    @Test
    fun theUsersChoiceWinsOverTheSetting() {
        for (offered in listOf(true, false)) {
            assertEquals(state(on = true, shown = true), orchestrateState(true, offered))
            assertEquals(state(on = false, shown = true), orchestrateState(false, offered))
        }
    }

    @Test
    fun aComputerThatCantGiveTheRoleShowsNoChip() {
        // An older one, or its Orchestrator plugin off: no chip, and nothing asked for.
        assertEquals(state(on = false, shown = false), orchestrateState(null, offered = null))
        assertEquals(state(on = false, shown = false), orchestrateState(false, offered = null))
        // Turned on by the user before the plugin went off: still there, to turn off.
        assertEquals(state(on = true, shown = true), orchestrateState(true, offered = null))
    }

    @Test
    fun theDraftsLastKnownSettingCountsOnlyUntilTheComputerSaysIt() {
        fun project(path: String, orchestrate: Boolean?) =
            ProjectInfo(path = path, name = path, icon = null, threads = emptyList(), git = true, orchestrate = orchestrate)
        for (last in listOf(true, false, null)) {
            assertEquals("offline after a restart", last, orchestrateDefault(emptyList(), "/p", last))
        }
        val said = listOf(project("/other", true), project("/p", false))
        assertEquals(false, orchestrateDefault(said, "/p", last = true))
        // Its Orchestrator went off meanwhile: no chip, as on any draft.
        assertEquals(null, orchestrateDefault(listOf(project("/p", null)), "/p", last = true))
        assertEquals(null, orchestrateDefault(listOf(project("/other", true)), "/p", last = true))
    }

    @Test
    fun aStartThatDidntGoKeepsOrchestrateOnUnlessTheUserTookItBack() {
        // On by the project's setting alone: refused, it stays on; cancelled, the setting decides again.
        assertEquals(true, orchestrateAfter(choice = null, sent = true, cancelled = false))
        assertEquals(null, orchestrateAfter(choice = null, sent = true, cancelled = true))
        assertEquals(true, orchestrateAfter(choice = true, sent = true, cancelled = true))
        // Off: never the user's choice unless they made it.
        assertEquals(null, orchestrateAfter(choice = null, sent = false, cancelled = false))
        assertEquals(false, orchestrateAfter(choice = false, sent = false, cancelled = false))
    }
}
