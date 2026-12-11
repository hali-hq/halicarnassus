package com.halicarnassus.android.ui

import com.halicarnassus.core.UiDirection
import com.halicarnassus.core.UiKind
import com.halicarnassus.core.UiNode
import com.halicarnassus.core.UiPosition
import com.halicarnassus.core.UiScroll
import com.halicarnassus.core.UiSides
import com.halicarnassus.core.UiStyle
import com.halicarnassus.core.UiText
import com.halicarnassus.core.UiTextAlign
import com.halicarnassus.core.UiWeight
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PluginBatteryOptimizationsTest {
    @Test
    fun slotResizeTrackerSkipsRedundantInitialResizeAndFiresOnSizeChange() {
        val tracker = SlotResizeTracker()
        tracker.onMounted(widthDp = 360f, heightDp = 240f)

        // Immediately-firing LaunchedEffect with identical dimensions skips duplicate resizeView.
        assertFalse(tracker.shouldResize(360f, 240f))
        assertFalse(tracker.shouldResize(360f, 240f))

        // Width or height change triggers resizeView once per distinct size.
        assertTrue(tracker.shouldResize(400f, 240f))
        assertFalse(tracker.shouldResize(400f, 240f))
        assertTrue(tracker.shouldResize(400f, 300f))

        // After dispose + remount, identical initial size is again skipped.
        tracker.onDisposed()
        tracker.onMounted(widthDp = 360f, heightDp = 240f)
        assertFalse(tracker.shouldResize(360f, 240f))
    }

    @Test
    fun nonInteractiveNodesSkipInteractionSourceAndPressedStateCoroutines() {
        val nodes = (0 until 200).map { i ->
            when {
                i < 15 -> testNode(key = "tap-$i", onTap = "action:$i")
                i < 20 -> testNode(key = "lp-$i", onLongPress = "long:$i")
                i < 25 -> testNode(key = "tip-$i", tooltip = "Hint $i")
                else -> testNode(key = "plain-$i")
            }
        }

        val interactionSources = nodes.count(::nodeNeedsInteractionSource)
        val pressedCollectors = nodes.count(::nodeNeedsPressedState)

        // Before: 200 interaction sources + 200 collectIsPressedAsState coroutines.
        // After: 25 interaction sources (interactive + tooltip) and 20 pressed-state coroutines.
        assertEquals(25, interactionSources)
        assertEquals(20, pressedCollectors)
    }

    private fun testNode(
        key: String,
        onTap: String? = null,
        onLongPress: String? = null,
        tooltip: String? = null,
    ): UiNode {
        val zero = UiSides(0f, 0f, 0f, 0f)
        val style = UiStyle(
            direction = UiDirection.COLUMN,
            wrap = false,
            gap = 0f,
            alignItems = null,
            alignSelf = null,
            justify = null,
            grow = 0f,
            shrink = 1f,
            width = null,
            height = null,
            minWidth = null,
            maxWidth = null,
            minHeight = null,
            maxHeight = null,
            aspectRatio = null,
            padding = zero,
            margin = zero,
            background = null,
            border = zero,
            borderColor = null,
            radius = 0f,
            shadow = false,
            opacity = 1f,
            overflowHidden = false,
            objectCover = false,
            panZoom = false,
            position = UiPosition.RELATIVE,
            top = null,
            right = null,
            bottom = null,
            left = null,
            scroll = UiScroll.NONE,
            text = UiText(
                color = 0xFFFFFFFFu,
                size = null,
                lineHeight = null,
                weight = UiWeight.NORMAL,
                mono = false,
                italic = false,
                underline = false,
                strikethrough = false,
                align = UiTextAlign.START,
                truncate = false,
                nowrap = false,
            ),
        )
        return UiNode(
            key = key,
            kind = UiKind.Text(content = key, selectable = false),
            style = style,
            onTap = onTap,
            onLongPress = onLongPress,
            tooltip = tooltip,
            children = emptyList(),
        )
    }
}
