package com.halicarnassus.android.ui

import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.IntSize
import com.halicarnassus.core.UiDirection
import com.halicarnassus.core.UiKind
import com.halicarnassus.core.UiNode
import com.halicarnassus.core.UiOverlayAnchor
import com.halicarnassus.core.UiPosition
import com.halicarnassus.core.UiScroll
import com.halicarnassus.core.UiSides
import com.halicarnassus.core.UiStyle
import com.halicarnassus.core.UiText
import com.halicarnassus.core.UiTextAlign
import com.halicarnassus.core.UiTree
import com.halicarnassus.core.UiWeight
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PluginInteractiveTest {

    @Test
    fun utf8ByteOffsetHandlesAsciiMultiByteAndEmoji() {
        assertEquals(0u, utf8ByteOffset("hello", 0))
        assertEquals(5u, utf8ByteOffset("hello", 5))
        // Clamped out-of-bounds indices never throw.
        assertEquals(0u, utf8ByteOffset("hello", -3))
        assertEquals(5u, utf8ByteOffset("hello", 99))
        // "café": 'é' is 2 bytes in UTF-8, 1 char in UTF-16.
        assertEquals(5u, utf8ByteOffset("café", 4))
        // "a🚀b": '🚀' is 4 bytes in UTF-8, 2 chars (surrogate pair) in UTF-16.
        val rocket = "a\uD83D\uDE80b"
        assertEquals(1u, utf8ByteOffset(rocket, 1))
        // Mid-surrogate index backs up cleanly to before the surrogate pair instead of slicing a lone surrogate.
        assertEquals(1u, utf8ByteOffset(rocket, 2))
        assertEquals(5u, utf8ByteOffset(rocket, 3))
        assertEquals(6u, utf8ByteOffset(rocket, 4))
    }

    @Test
    fun shouldAdoptCoreInputValueRespectsFocusResetsFastSubmitAndRotation() {
        // Focused: keep local typing when core hasn't changed.
        assertFalse(
            shouldAdoptCoreInputValue(
                focused = true,
                localText = "hello world",
                lastCoreValue = "",
                lastSentText = "",
                coreValue = "",
                treeRev = 1uL,
                sentAtRev = null,
            ),
        )
        // Focused: ignore our own debounced echo while user kept typing.
        assertFalse(
            shouldAdoptCoreInputValue(
                focused = true,
                localText = "hello world",
                lastCoreValue = "",
                lastSentText = "hello",
                coreValue = "hello",
                treeRev = 2uL,
                sentAtRev = 1L,
            ),
        )
        // Focused: adopt plugin reset (e.g. cleared after submit when echo had already arrived).
        assertTrue(
            shouldAdoptCoreInputValue(
                focused = true,
                localText = "new task",
                lastCoreValue = "new task",
                lastSentText = "new task",
                coreValue = "",
                treeRev = 3uL,
                sentAtRev = null,
            ),
        )
        // Fast submit within 300ms: lastCoreValue == "" == coreValue, sentAtRev = 1, treeRev = 2 -> must adopt "".
        assertTrue(
            shouldAdoptCoreInputValue(
                focused = true,
                localText = "new task",
                lastCoreValue = "",
                lastSentText = "new task",
                coreValue = "",
                treeRev = 2uL,
                sentAtRev = 1L,
            ),
        )
        // Fast submit where plugin kept the submitted text -> do not overwrite.
        assertFalse(
            shouldAdoptCoreInputValue(
                focused = true,
                localText = "new task",
                lastCoreValue = "",
                lastSentText = "new task",
                coreValue = "new task",
                treeRev = 2uL,
                sentAtRev = 1L,
            ),
        )
        // Rotation with unsent local typing: focused resets to false, coreValue == lastCoreValue == "" -> keep draft!
        assertFalse(
            shouldAdoptCoreInputValue(
                focused = false,
                localText = "unsent draft",
                lastCoreValue = "",
                lastSentText = "",
                coreValue = "",
                treeRev = 1uL,
                sentAtRev = null,
            ),
        )
        // Unfocused: adopt when core value genuinely changes from lastCoreValue.
        assertTrue(
            shouldAdoptCoreInputValue(
                focused = false,
                localText = "stale",
                lastCoreValue = "stale",
                lastSentText = "stale",
                coreValue = "updated",
                treeRev = 2uL,
                sentAtRev = null,
            ),
        )
        assertFalse(
            shouldAdoptCoreInputValue(
                focused = false,
                localText = "same",
                lastCoreValue = "same",
                lastSentText = "same",
                coreValue = "same",
                treeRev = 2uL,
                sentAtRev = null,
            ),
        )
    }

    @Test
    fun disambiguateLazyKeysPreservesUniqueAndDisambiguatesDuplicates() {
        assertEquals(listOf("a", "b", "c"), disambiguateLazyKeys(listOf("a", "b", "c")))
        val result = disambiguateLazyKeys(listOf("x", "y", "x", "x"))
        assertEquals(4, result.toSet().size)
        assertEquals("x", result[0])
        assertEquals("y", result[1])
    }

    @Test
    fun clampHorizontalOffsetBoundsAndConsumesCleanly() {
        // Content narrower than viewport -> cannot scroll.
        assertEquals(0f to 0f, clampHorizontalOffset(0f, 50f, contentWidth = 200f, viewportWidth = 300f))
        // Scroll right into wider content.
        assertEquals(120f to 120f, clampHorizontalOffset(0f, 120f, contentWidth = 500f, viewportWidth = 300f))
        // Clamp at maxScroll (200f).
        assertEquals(200f to 80f, clampHorizontalOffset(120f, 150f, contentWidth = 500f, viewportWidth = 300f))
        // Scroll back left to 0.
        assertEquals(0f to -200f, clampHorizontalOffset(200f, -400f, contentWidth = 500f, viewportWidth = 300f))
    }

    @Test
    fun touchFilePageLruRefreshesRecencyAndProtectsVisiblePages() {
        val order = mutableListOf(0, 1, 2)
        // Touch page 0 so it becomes most recently used; order becomes [1, 2, 0].
        assertEquals(emptyList<Int>(), touchFilePageLru(order, page = 0, protectedPages = 0..0, maxPages = 3))
        assertEquals(listOf(1, 2, 0), order)

        // Adding page 3 evicts page 1 (LRU, not protected).
        assertEquals(listOf(1), touchFilePageLru(order, page = 3, protectedPages = 0..0, maxPages = 3))
        assertEquals(listOf(2, 0, 3), order)

        // Protected page 2 is skipped during eviction in favor of unprotected page 0.
        assertEquals(listOf(0), touchFilePageLru(order, page = 4, protectedPages = 2..2, maxPages = 3))
        assertEquals(listOf(2, 3, 4), order)
    }

    @Test
    fun normalizeSplitWeightsFallsBackForMissingOrInvalidShares() {
        assertEquals(emptyList<Float>(), normalizeSplitWeights(0, listOf(1f)))
        assertEquals(listOf(0.4f, 0.6f), normalizeSplitWeights(2, listOf(0.4f, 0.6f)))
        assertEquals(
            listOf(2f, 1f, 1f),
            normalizeSplitWeights(3, listOf(2f, -1f, Float.NaN)),
        )
        assertEquals(listOf(1f, 1f), normalizeSplitWeights(2, emptyList()))
    }

    @Test
    fun visibleRowRequestRangeAppliesOverscanAndClamps() {
        assertEquals(0 to 0, visibleRowRequestRange(0, null, 0))
        assertEquals(0 to 26, visibleRowRequestRange(60, null, 0, overscanBefore = 5, overscanAfter = 10))
        assertEquals(15 to 25, visibleRowRequestRange(60, firstVisible = 20, visibleCount = 10, overscanBefore = 5, overscanAfter = 10))
        assertEquals(50 to 10, visibleRowRequestRange(60, firstVisible = 55, visibleCount = 10, overscanBefore = 5, overscanAfter = 10))
    }

    @Test
    fun computePopoverOffsetAnchorsFlipsAndClamps() {
        val window = IntSize(800, 1000)
        val popup = IntSize(200, 180)

        // BelowLeft with plenty of space.
        val anchor = IntRect(left = 100, top = 200, right = 260, bottom = 244)
        assertEquals(
            IntOffset(100, 250),
            computePopoverOffset(anchor, window, popup, UiOverlayAnchor.BELOW_LEFT, gapPx = 6, marginPx = 12),
        )

        // BelowRight aligns popup's right edge with anchor's right edge.
        assertEquals(
            IntOffset(60, 250),
            computePopoverOffset(anchor, window, popup, UiOverlayAnchor.BELOW_RIGHT, gapPx = 6, marginPx = 12),
        )

        // Near bottom edge: BelowLeft flips cleanly above the anchor.
        val nearBottom = IntRect(left = 100, top = 880, right = 260, bottom = 924)
        assertEquals(
            IntOffset(100, 694),
            computePopoverOffset(nearBottom, window, popup, UiOverlayAnchor.BELOW_LEFT, gapPx = 6, marginPx = 12),
        )

        // Near right edge: clamps inside margin.
        val nearRight = IntRect(left = 700, top = 200, right = 790, bottom = 244)
        assertEquals(
            IntOffset(588, 250),
            computePopoverOffset(nearRight, window, popup, UiOverlayAnchor.BELOW_LEFT, gapPx = 6, marginPx = 12),
        )
    }

    @Test
    fun outermostScrollYDetectsLazyListFileViewAndAllSplitPanes() {
        val lazyTree = UiTree(
            view = 1uL,
            rev = 1uL,
            root = 0u,
            nodes = listOf(
                node(UiKind.Container, "at:0", children = listOf(1u)),
                node(UiKind.LazyList("issues", listOf("a", "b"), followTail = false), "id:issues"),
            ),
        )
        assertEquals(setOf("id:issues"), outermostScrollY(lazyTree))

        val fileTree = UiTree(
            view = 1uL,
            rev = 1uL,
            root = 0u,
            nodes = listOf(
                node(UiKind.Container, "at:0", children = listOf(1u)),
                node(UiKind.FileView(file = 1u, lineNumbers = true), "at:0.0"),
            ),
        )
        assertEquals(setOf("at:0.0"), outermostScrollY(fileTree))

        // Split with two scrollable panes pads both branches while skipping overlays.
        val splitTree = UiTree(
            view = 1uL,
            rev = 1uL,
            root = 0u,
            nodes = listOf(
                node(
                    UiKind.Split("main", horizontal = true, sizes = listOf(0.4f, 0.6f), titles = listOf("List", "Detail")),
                    "id:main",
                    children = listOf(1u, 2u, 3u),
                ),
                node(UiKind.LazyList("issues", listOf("a"), followTail = false), "id:issues"),
                node(UiKind.FileView(file = 1u, lineNumbers = true), "id:file"),
                node(UiKind.Overlay(UiOverlayAnchor.BELOW_LEFT, null, null), "id:menu", children = listOf(4u)),
                node(UiKind.LazyList("menu-rows", listOf("m"), followTail = false), "id:menu-rows"),
            ),
        )
        assertEquals(setOf("id:issues", "id:file"), outermostScrollY(splitTree))
        assertTrue(hasInternalVerticalScroller(splitTree, listOf(1)))
        assertTrue(hasInternalVerticalScroller(lazyTree, listOf(0)))
        val plainTree = UiTree(1uL, 1uL, 0u, listOf(node(UiKind.Container, "at:0")))
        assertFalse(hasInternalVerticalScroller(plainTree, listOf(0)))
    }

    private fun node(kind: UiKind, key: String, children: List<UInt> = emptyList()): UiNode = UiNode(
        kind = kind,
        key = key,
        style = UiStyle(
            direction = UiDirection.COLUMN,
            wrap = false,
            grow = 0f,
            shrink = 1f,
            gap = 0f,
            alignItems = null,
            justify = null,
            alignSelf = null,
            width = null,
            height = null,
            minWidth = null,
            minHeight = null,
            maxWidth = null,
            maxHeight = null,
            aspectRatio = null,
            padding = UiSides(0f, 0f, 0f, 0f),
            margin = UiSides(0f, 0f, 0f, 0f),
            position = UiPosition.RELATIVE,
            top = null,
            right = null,
            bottom = null,
            left = null,
            overflowHidden = false,
            scroll = UiScroll.NONE,
            background = null,
            border = UiSides(0f, 0f, 0f, 0f),
            borderColor = null,
            radius = 0f,
            shadow = false,
            opacity = 1f,
            objectCover = false,
            panZoom = false,
            text = UiText(
                color = 0xFFFFFFFFu,
                size = null,
                weight = UiWeight.NORMAL,
                mono = false,
                italic = false,
                lineHeight = null,
                truncate = false,
                align = UiTextAlign.START,
                nowrap = false,
                underline = false,
                strikethrough = false,
            ),
        ),
        children = children,
        onTap = null,
        onLongPress = null,
        tooltip = null,
    )
}
