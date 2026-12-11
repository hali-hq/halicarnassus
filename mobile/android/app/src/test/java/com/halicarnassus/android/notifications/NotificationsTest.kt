package com.halicarnassus.android.notifications

import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.NotificationInfo
import com.halicarnassus.core.NotificationKind
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class NotificationsTest {
    @Test
    fun settingsFilterEachKindAndRespectMasterSwitch() {
        val off = NotificationSettings(enabled = false, needsInput = true, failed = true, finished = true)
        assertFalse(off.allows(NotificationKind.NEEDS_INPUT))
        assertFalse(off.allows(NotificationKind.FAILED))
        assertFalse(off.allows(NotificationKind.FINISHED))
        assertFalse(off.allows(NotificationKind.OTHER))

        val partial = NotificationSettings(enabled = true, needsInput = true, failed = false, finished = false)
        assertTrue(partial.allows(NotificationKind.NEEDS_INPUT))
        assertFalse(partial.allows(NotificationKind.FAILED))
        assertFalse(partial.allows(NotificationKind.FINISHED))
        assertTrue(partial.allows(NotificationKind.OTHER))
    }

    @Test
    fun questionsHaveTheirOwnSwitch() {
        val question = NotificationInfo("t1", NotificationKind.FINISHED, "Build", "Merge it?", asked = true)
        val done = NotificationInfo("t1", NotificationKind.FINISHED, "Build", "Done.")
        val noFinished = NotificationSettings(enabled = true, finished = false)
        assertTrue(noFinished.allows(question))
        assertFalse(noFinished.allows(done))
        assertFalse(NotificationSettings(enabled = true, asked = false).allows(question))
        assertFalse(NotificationSettings(enabled = false).allows(question))
        assertEquals(HalNotifications.CHANNEL_ASKED, pickRemainingChannel(listOf(HalNotifications.CHANNEL_FINISHED, HalNotifications.CHANNEL_ASKED)))
    }

    @Test
    fun prefsPersistEveryChange() {
        var stored = NotificationSettings()
        val prefs = NotificationPrefs(read = { stored }, write = { stored = it })
        assertFalse(prefs.settings.value.enabled)

        prefs.setEnabled(true)
        assertTrue(stored.enabled)
        prefs.setFinished(false)
        assertFalse(stored.finished)
        assertTrue(stored.needsInput)
        assertTrue(stored.failed)
        prefs.setNeedsInput(false)
        prefs.setFailed(false)
        assertEquals(NotificationSettings(enabled = true, needsInput = false, failed = false, finished = false), stored)
    }

    @Test
    fun deduperSuppressesIdenticalBurstAndResetsOnForget() {
        var clock = 1_000L
        val deduper = NotificationDeduper(nowMs = { clock }, windowMs = 5_000L)
        val alert = NotificationInfo("t1", NotificationKind.NEEDS_INPUT, "Build", "Allow Bash?")

        assertTrue(deduper.shouldPost("m1", alert))
        clock = 2_000L
        assertFalse(deduper.shouldPost("m1", alert))
        // Different Mac with same thread id is independent.
        assertTrue(deduper.shouldPost("m2", alert))
        // Different kind for same thread goes through.
        val done = NotificationInfo("t1", NotificationKind.FINISHED, "Build", "Done.")
        assertTrue(deduper.shouldPost("m1", done))
        // After window expires, same alert can post again.
        clock = 10_000L
        assertTrue(deduper.shouldPost("m1", done))
        // Forget resets dedup immediately.
        deduper.forget("m1", "t1")
        assertTrue(deduper.shouldPost("m1", done))
        // Forget host clears only that host.
        assertTrue(deduper.shouldPost("m2", alert))
        deduper.forgetHost("m1")
        assertTrue(deduper.shouldPost("m1", done))
        assertFalse(deduper.shouldPost("m2", alert))
    }

    @Test
    fun serviceStatusSummarizesSingleAndMultiMacStates() {
        val connected = ConnectionState.Connected("MacBook Pro", "0.1.0")
        val connecting = ConnectionState.Connecting(0u)
        val waiting = ConnectionState.Waiting(1u, 1000u, "offline", false)
        val unreachable = ConnectionState.Unreachable("no network")
        val refused = ConnectionState.Refused("revoked")

        assertEquals(ServiceStatus.Idle, summarizeServiceStatus(emptyList(), tailscaleOn = false))

        assertEquals(
            ServiceStatus.ConnectedOne("MacBook Pro"),
            summarizeServiceStatus(listOf(MacLinkState("MacBook Pro", true, connected)), tailscaleOn = true),
        )
        assertEquals(
            ServiceStatus.ConnectedAll(2),
            summarizeServiceStatus(
                listOf(
                    MacLinkState("Mac A", true, connected),
                    MacLinkState("Mac B", false, connected),
                ),
                tailscaleOn = true,
            ),
        )
        assertEquals(
            ServiceStatus.ConnectedSome(1, 2),
            summarizeServiceStatus(
                listOf(
                    MacLinkState("Mac A", true, connected),
                    MacLinkState("Mac B", true, waiting),
                ),
                tailscaleOn = true,
            ),
        )
        assertEquals(
            ServiceStatus.Connecting("MacBook Pro"),
            summarizeServiceStatus(listOf(MacLinkState("MacBook Pro", true, connecting)), tailscaleOn = false),
        )
        assertEquals(
            ServiceStatus.TurnOnTailscale,
            summarizeServiceStatus(listOf(MacLinkState("MacBook Pro", true, unreachable)), tailscaleOn = false),
        )
        assertEquals(
            ServiceStatus.Waiting,
            summarizeServiceStatus(listOf(MacLinkState("MacBook Pro", true, unreachable)), tailscaleOn = true),
        )
        assertEquals(
            ServiceStatus.Refused("MacBook Pro"),
            summarizeServiceStatus(listOf(MacLinkState("MacBook Pro", true, refused)), tailscaleOn = true),
        )
    }

    @Test
    fun adjustedActiveThreadCountAppliesPostAndCancelDeltas() {
        // Posting 2nd thread before activeNotifications reflects it -> count is 2.
        assertEquals(2, adjustedActiveThreadCount(listOf("m1:t1"), addedTag = "m1:t2"))
        // Replacing existing thread -> count stays 1.
        assertEquals(1, adjustedActiveThreadCount(listOf("m1:t1"), addedTag = "m1:t1"))
        // Cancelling 1 of 2 before activeNotifications reflects it -> count drops to 1.
        assertEquals(1, adjustedActiveThreadCount(listOf("m1:t1", "m1:t2"), removedTags = setOf("m1:t1")))
        // Cancelling host removes all its tags.
        assertEquals(0, adjustedActiveThreadCount(listOf("m1:t1", "m1:t2"), removedTags = setOf("m1:t1", "m1:t2")))
    }

    @Test
    fun summaryActionNeverCancelsSummaryWhileChildrenRemain() {
        // First thread arrives with no summary yet: no summary needed, and don't cancel.
        assertEquals(SummaryAction.LEAVE_ALONE, summaryAction(activeThreads = 1, summaryActive = false))
        // Second thread arrives: post the group summary.
        assertEquals(SummaryAction.POST_OR_UPDATE, summaryAction(activeThreads = 2, summaryActive = false))
        // Tapping one of two threads leaves 1 child while summary is active: update summary,
        // NEVER cancel it (cancelling the summary wipes all remaining children on Android).
        assertEquals(SummaryAction.POST_OR_UPDATE, summaryAction(activeThreads = 1, summaryActive = true))
        // Tapping one of three threads leaves 2 children: update summary.
        assertEquals(SummaryAction.POST_OR_UPDATE, summaryAction(activeThreads = 2, summaryActive = true))
        // Last thread cleared (0 children left): safe to cancel the summary.
        assertEquals(SummaryAction.CANCEL, summaryAction(activeThreads = 0, summaryActive = true))
        assertEquals(SummaryAction.CANCEL, summaryAction(activeThreads = 0, summaryActive = false))
    }

    @Test
    fun pickRemainingChannelPrefersHighestImportanceDeterministically() {
        assertEquals(null, pickRemainingChannel(emptyList()))
        assertEquals(
            HalNotifications.CHANNEL_FINISHED,
            pickRemainingChannel(listOf(HalNotifications.CHANNEL_FINISHED)),
        )
        assertEquals(
            HalNotifications.CHANNEL_FAILED,
            pickRemainingChannel(listOf(HalNotifications.CHANNEL_FINISHED, HalNotifications.CHANNEL_FAILED)),
        )
        assertEquals(
            HalNotifications.CHANNEL_NEEDS_INPUT,
            pickRemainingChannel(
                listOf(
                    HalNotifications.CHANNEL_FINISHED,
                    HalNotifications.CHANNEL_FAILED,
                    HalNotifications.CHANNEL_NEEDS_INPUT,
                ),
            ),
        )
    }
}
