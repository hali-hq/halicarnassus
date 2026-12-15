package com.halicarnassus.android.ui

import com.halicarnassus.core.AccountInfo
import com.halicarnassus.core.ModelInfo
import com.halicarnassus.core.ThreadInfo
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ComposerMetaTest {
    @Test
    fun tokensReadAsTheDesktopWritesThem() {
        assertEquals("0", formatTokens(0))
        assertEquals("980", formatTokens(980))
        assertEquals("1k", formatTokens(1_000))
        assertEquals("21.1k", formatTokens(21_140))
        assertEquals("99.9k", formatTokens(99_900))
        assertEquals("967k", formatTokens(967_400))
        assertEquals("1M", formatTokens(1_000_000))
        assertEquals("1.5M", formatTokens(1_500_000))
    }

    @Test
    fun effortsHaveTheDesktopsNames() {
        assertEquals("Medium", effortLabel("medium"))
        assertEquals("Extra high", effortLabel("xhigh"))
        assertEquals("Max", effortLabel("max"))
    }

    @Test
    fun theModelChipNamesTheModelAndItsEffort() {
        assertEquals("Opus 5.5 · Medium", modelChipLabel("Opus 5.5", "medium", "Default"))
        assertEquals("Haiku 5.5", modelChipLabel("Haiku 5.5", null, "Default"))
        assertEquals("Default · High", modelChipLabel(null, "high", "Default"))
        assertEquals("Default", modelChipLabel(" ", "", "Default"))
    }

    @Test
    fun contextSharesRoundAndShowSlivers() {
        assertEquals(26, contextPercent(0.26f))
        assertEquals(0, contextPercent(-1f))
        assertEquals(100, contextPercent(1.4f))
        assertEquals("<1%", shareLabel(900, 200_000))
        assertEquals("0%", shareLabel(0, 200_000))
        assertEquals("26%", shareLabel(52_000, 200_000))
        // No window to share: nothing to divide by.
        assertEquals("0%", shareLabel(1, 0))
        assertEquals("0%", shareLabel(5, -1))
    }

    private fun model(value: String, provider: String = "Claude Code") =
        ModelInfo(value, value, provider, emptyList(), false)

    private fun thread(model: String?, modelId: String?) = ThreadInfo(
        id = "t", title = null, project = "/p", cwd = "/p", branch = null, running = false,
        needsInput = false, pendingQuestion = false, bgAgents = 0, bgCommands = 0, unseen = false,
        background = false, updatedAt = 0, parent = null, model = model,
        modelId = modelId, modelName = null, effort = null, effortLevels = emptyList(),
        mode = null, context = null, outbox = emptyList(),
    )

    @Test
    fun theCurrentModelIsMatchedByItsListedId() {
        val opus = model("hal.claude:claude-opus-5-5")
        // The Mac stores an alias; it lists the exact id.
        assertTrue(isCurrentModel(thread("hal.claude:opus", "hal.claude:claude-opus-5-5"), opus))
        assertFalse(isCurrentModel(thread("hal.claude:opus", "hal.claude:claude-sonnet-5-5"), opus))
        // An older Mac sends no id: the stored value has to do.
        assertTrue(isCurrentModel(thread("hal.claude:claude-opus-5-5", null), opus))
    }

    @Test
    fun modelsGroupByProviderInTheMacsOrder() {
        val list = listOf(model("a"), model("x", "Codex"), model("b"))
        val groups = byProvider(list)
        assertEquals(listOf("Claude Code", "Codex"), groups.map { it.first })
        assertEquals(listOf("a", "b"), groups[0].second.map { it.value })
    }

    private fun started(provider: String?, started: Boolean = true) =
        thread("hal.claude:claude-opus-5-5", "hal.claude:claude-opus-5-5").copy(provider = provider, started = started)

    @Test
    fun anotherProvidersModelOnAStartedThreadAsksFirst() {
        val codex = model("hal.codex:gpt-6.2", "Codex")
        assertTrue(needsHandover(started("Claude Code"), codex))
    }

    @Test
    fun theSameProviderOrAFreshThreadSwitchesAtOnce() {
        val sonnet = model("hal.claude:claude-sonnet-5-5")
        val codex = model("hal.codex:gpt-6.2", "Codex")
        assertFalse(needsHandover(started("Claude Code"), sonnet))
        assertFalse(needsHandover(started("Claude Code", started = false), codex))
    }

    @Test
    fun anOlderMacNamingNoProviderIsNotAsked() {
        // Its refusal shows in the sheet instead.
        assertFalse(needsHandover(started(null), model("hal.codex:gpt-6.2", "Codex")))
    }

    private val work = AccountInfo("work", "Work", "W")
    private val home = AccountInfo("home", "Personal", "P")

    @Test
    fun anotherAccountMovesAStartedThreadAfterAsking() {
        val opus = "hal.claude:claude-opus-5-5"
        val onWork = started("Claude Code").copy(account = work)
        val opusHome = model(opus).copy(account = home)
        val opusWork = model(opus).copy(account = work)
        assertTrue(isCurrentModel(onWork, opusWork))
        assertFalse(isCurrentModel(onWork, opusHome))
        assertTrue(movesAccount(onWork, opusHome))
        assertTrue(asksFirst(onWork, opusHome))
        assertEquals("home", accountChange(onWork, opusHome))
        assertEquals(null, accountChange(onWork, opusWork))
        // The same id on another provider is another account: it goes with
        // the handover, which asks as one.
        val codexWork = model("hal.codex:gpt-6.2", "Codex").copy(account = work)
        assertEquals("work", accountChange(onWork, codexWork))
        assertFalse(movesAccount(onWork, codexWork))
        assertTrue(asksFirst(onWork, codexWork))
        // A thread that hasn't started just takes the account.
        assertFalse(asksFirst(onWork.copy(started = false), opusHome))
        // Grouped by account, in the Mac's order.
        val groups = byProvider(listOf(opusWork, opusHome, model("x", "Codex")))
        assertEquals(listOf("Claude Code · Work", "Claude Code · Personal", "Codex"), groups.map { it.first })
    }

    @Test
    fun aModelsGroupJoinsItsHeadingAfterTheAccount() {
        val routed = model("hal.pi:openrouter/m", "Pi").copy(group = "OpenRouter")
        val onWork = model("hal.pi:local/m", "Pi").copy(account = work, group = "Local")
        val groups = byProvider(listOf(routed, onWork, model("x", "Codex")))
        assertEquals(listOf("Pi · OpenRouter", "Pi · Work · Local", "Codex"), groups.map { it.first })
    }

    @Test
    fun aProviderHeadingShowsItsIconElseBot() {
        val pi = model("hal.pi:openrouter/m", "Pi").copy(icon = "hal.pi/pi")
        assertEquals("hal.pi/pi", providerIcon(listOf(pi)))
        // An older Mac names none.
        assertEquals("bot", providerIcon(listOf(model("x", "Codex"))))
    }
}
