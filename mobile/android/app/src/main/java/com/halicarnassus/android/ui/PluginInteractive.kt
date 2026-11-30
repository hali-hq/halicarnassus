package com.halicarnassus.android.ui

import android.os.SystemClock
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandVertically
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.rememberScrollableState
import androidx.compose.foundation.gestures.scrollable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.relocation.BringIntoViewRequester
import androidx.compose.foundation.relocation.bringIntoViewRequester
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.input.KeyboardActionHandler
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.foundation.text.input.rememberTextFieldState
import androidx.compose.foundation.text.input.setTextAndPlaceCursorAtEnd
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Check
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material.icons.outlined.Lock
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.VerticalDivider
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Popup
import androidx.compose.ui.window.PopupPositionProvider
import androidx.compose.ui.window.PopupProperties
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Machine
import com.halicarnassus.core.CapabilityNotice
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.InputEvent
import com.halicarnassus.core.TerminalScreen
import com.halicarnassus.core.UiCommand
import com.halicarnassus.core.UiDirection
import com.halicarnassus.core.UiKind
import com.halicarnassus.core.UiNode
import com.halicarnassus.core.UiOverlayAnchor
import com.halicarnassus.core.UiRow
import com.halicarnassus.core.UiScroll
import com.halicarnassus.core.UiStyle
import com.halicarnassus.core.UiTextAlign
import com.halicarnassus.core.UiTree
import com.halicarnassus.core.UiWeight
import kotlin.math.roundToInt
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.launch

/** Breakpoint separating compact phones / Fold cover from Fold inner / tablets. */
internal val INTERACTIVE_WIDE_MIN_WIDTH = 660.dp

/** Whether the hosting panel surface is currently visible to the user (not covered in `SlidingPane`). */
internal val LocalPanelVisible = compositionLocalOf { true }

/** Whether composition is already inside an unbounded `verticalScroll` ancestor (e.g. `HalSheet` or outer `scroll_y`). */
internal val LocalInsideVerticalScroll = compositionLocalOf { false }

private const val INPUT_DEBOUNCE_MS = 300L
private const val TERMINAL_MIN_REFETCH_MS = 1_000L
private const val FILE_PAGE_SIZE = 100
private const val FILE_MAX_CACHED_PAGES = 30
private const val LAZY_OVERSCAN_BEFORE = 5
private const val LAZY_OVERSCAN_AFTER = 10
private const val LAZY_INITIAL_WINDOW = 16

// ---------------------------------------------------------------------------
// Pure helpers (unit-tested in PluginInteractiveTest)

/**
 * Convert a Kotlin UTF-16 string offset into the UTF-8 byte offset expected by `HalClient.viewInput`,
 * backing up 1 UTF-16 code unit if [utf16Index] lands between a surrogate pair.
 */
internal fun utf8ByteOffset(text: String, utf16Index: Int): UInt {
    var clamped = utf16Index.coerceIn(0, text.length)
    if (clamped in 1 until text.length && text[clamped].isLowSurrogate() && text[clamped - 1].isHighSurrogate()) {
        clamped -= 1
    }
    return text.substring(0, clamped).toByteArray(Charsets.UTF_8).size.toUInt()
}

/**
 * Decide whether a text input should adopt [coreValue] from a newly arrived tree at [treeRev].
 *
 * `mobile/core` (`mounted.rs`) synchronously keeps `local.text` equal to the last `CHANGED`/`SUBMIT`
 * sent from Android and echoes it in subsequent trees unless the Mac reset (`reset > local.reset`) or
 * replaced an unfocused field (`!focused && edit >= seq`). Therefore:
 * 1. If [coreValue] changed from [lastCoreValue]: adopt when unfocused, or when focused and
 *    [coreValue] differs from [lastSentText] (meaning the plugin replaced the field).
 * 2. If [sentAtRev] is set and [treeRev] advanced past it while [coreValue] differs from
 *    [lastSentText]: adopt — even when `coreValue == lastCoreValue` (e.g. fast submit within 300ms
 *    where `"" -> typed -> SUBMIT -> plugin resets to ""`).
 * 3. Otherwise (including first composition after rotation with unsent local typing while
 *    `coreValue == lastCoreValue`): preserve [localText].
 */
internal fun shouldAdoptCoreInputValue(
    focused: Boolean,
    localText: String,
    lastCoreValue: String,
    lastSentText: String,
    coreValue: String,
    treeRev: ULong = 0uL,
    sentAtRev: Long? = null,
): Boolean {
    if (coreValue == localText) return false
    if (sentAtRev != null && treeRev.toLong() > sentAtRev && coreValue != lastSentText) {
        return true
    }
    if (coreValue == lastCoreValue) return false
    return !focused || coreValue != lastSentText
}

/** Disambiguate duplicate lazy-list item keys so `LazyColumn` never crashes on duplicate keys. */
internal fun disambiguateLazyKeys(items: List<String>): List<String> {
    if (items.size <= 1) return items
    val seen = HashMap<String, Int>(items.size)
    return items.map { key ->
        val count = seen.getOrDefault(key, 0)
        seen[key] = count + 1
        if (count == 0) key else "$key\u0000#$count"
    }
}

/**
 * Clamp a shared horizontal scroll offset given a drag [delta], returning `(newOffset, consumedDelta)`.
 */
internal fun clampHorizontalOffset(
    current: Float,
    delta: Float,
    contentWidth: Float,
    viewportWidth: Float,
): Pair<Float, Float> {
    val maxScroll = (contentWidth - viewportWidth).coerceAtLeast(0f)
    val clampedCurrent = current.coerceIn(0f, maxScroll)
    val next = (clampedCurrent + delta).coerceIn(0f, maxScroll)
    return next to (next - clampedCurrent)
}

/**
 * Update an LRU page recency list for [page] and evict the least-recently-used pages outside
 * [protectedPages] whenever size exceeds [maxPages]. Returns evicted page indices.
 */
internal fun touchFilePageLru(
    order: MutableList<Int>,
    page: Int,
    protectedPages: IntRange,
    maxPages: Int,
): List<Int> {
    order.remove(page)
    order.add(page)
    if (order.size <= maxPages) return emptyList()
    val evicted = ArrayList<Int>()
    val iter = order.iterator()
    while (order.size > maxPages && iter.hasNext()) {
        val candidate = iter.next()
        if (candidate != page && candidate !in protectedPages) {
            iter.remove()
            evicted.add(candidate)
        }
    }
    return evicted
}

/** Whether any node reachable from [roots] inside [tree] manages its own vertical scrolling. */
internal fun hasInternalVerticalScroller(tree: UiTree, roots: List<Int>): Boolean {
    val stack = ArrayDeque<Int>(roots)
    val seen = HashSet<Int>()
    while (stack.isNotEmpty()) {
        val idx = stack.removeLast()
        if (!seen.add(idx)) continue
        val node = tree.nodes.getOrNull(idx) ?: continue
        if (node.style.scroll == UiScroll.Y ||
            node.kind is UiKind.LazyList ||
            node.kind is UiKind.FileView ||
            node.kind is UiKind.Terminal ||
            node.kind is UiKind.Split
        ) {
            return true
        }
        for (child in node.children) {
            stack.addLast(child.toInt())
        }
    }
    return false
}

/** Normalize split child shares: positive finite weights from [sizes], falling back to 1f per child. */
internal fun normalizeSplitWeights(childCount: Int, sizes: List<Float>): List<Float> {
    if (childCount <= 0) return emptyList()
    return List(childCount) { idx ->
        val raw = sizes.getOrNull(idx)
        if (raw != null && raw.isFinite() && raw > 0f) raw else 1f
    }
}

/**
 * Compute the `[start, count)` row range to request for a lazy list given visible item indices.
 */
internal fun visibleRowRequestRange(
    totalItems: Int,
    firstVisible: Int?,
    visibleCount: Int,
    overscanBefore: Int = LAZY_OVERSCAN_BEFORE,
    overscanAfter: Int = LAZY_OVERSCAN_AFTER,
): Pair<Int, Int> {
    if (totalItems <= 0) return 0 to 0
    val first = (firstVisible ?: 0).coerceIn(0, totalItems - 1)
    val span = if (visibleCount > 0) visibleCount else LAZY_INITIAL_WINDOW
    val start = (first - overscanBefore).coerceAtLeast(0)
    val end = (first + span + overscanAfter).coerceAtMost(totalItems)
    return start to (end - start).coerceAtLeast(0)
}

/**
 * Position a popover of [popupSize] against [anchorBounds] inside [windowSize] according to
 * [anchor], flipping vertically when space runs out and clamping inside [marginPx].
 */
internal fun computePopoverOffset(
    anchorBounds: IntRect,
    windowSize: IntSize,
    popupSize: IntSize,
    anchor: UiOverlayAnchor,
    gapPx: Int,
    marginPx: Int,
): IntOffset {
    val preferAbove = anchor == UiOverlayAnchor.ABOVE_LEFT || anchor == UiOverlayAnchor.ABOVE_RIGHT
    val alignRight = anchor == UiOverlayAnchor.BELOW_RIGHT || anchor == UiOverlayAnchor.ABOVE_RIGHT

    val rawX = if (alignRight) {
        anchorBounds.right - popupSize.width
    } else {
        anchorBounds.left
    }
    val maxX = (windowSize.width - popupSize.width - marginPx).coerceAtLeast(marginPx)
    val x = rawX.coerceIn(marginPx, maxX)

    val belowY = anchorBounds.bottom + gapPx
    val aboveY = anchorBounds.top - popupSize.height - gapPx
    val fitsBelow = belowY + popupSize.height + marginPx <= windowSize.height
    val fitsAbove = aboveY >= marginPx

    val chosenY = when {
        preferAbove && fitsAbove -> aboveY
        preferAbove && fitsBelow -> belowY
        !preferAbove && fitsBelow -> belowY
        !preferAbove && fitsAbove -> aboveY
        else -> if (preferAbove) aboveY else belowY
    }
    val maxY = (windowSize.height - popupSize.height - marginPx).coerceAtLeast(marginPx)
    val y = chosenY.coerceIn(marginPx, maxY)
    return IntOffset(x, y)
}

// ---------------------------------------------------------------------------
// TextInput

@Composable
internal fun PluginTextInputNode(
    treeView: ULong,
    treeRev: ULong,
    kind: UiKind.TextInput,
    style: UiStyle,
    machine: Machine,
    modifier: Modifier,
) {
    val colors = HalTheme.colors
    val scope = rememberCoroutineScope()
    val bringIntoView = remember { BringIntoViewRequester() }

    val textState = key(treeView, kind.id) { rememberTextFieldState(initialText = kind.value) }
    var focused by remember(treeView, kind.id) { mutableStateOf(false) }
    var lastCoreValue by rememberSaveable(treeView, kind.id) { mutableStateOf(kind.value) }
    var lastSentText by rememberSaveable(treeView, kind.id) { mutableStateOf(kind.value) }
    var sentAtRev by rememberSaveable(treeView, kind.id) { mutableStateOf<Long?>(null) }
    var debounceJob by remember(treeView, kind.id) { mutableStateOf<Job?>(null) }
    val latestTreeRev by rememberUpdatedState(treeRev)
    val latestMachine by rememberUpdatedState(machine)

    fun flushChangedNow() {
        debounceJob?.cancel()
        debounceJob = null
        val currentText = textState.text.toString()
        if (currentText != lastSentText) {
            lastSentText = currentText
            sentAtRev = latestTreeRev.toLong()
            latestMachine.viewInput(
                treeView,
                kind.id,
                currentText,
                utf8ByteOffset(currentText, textState.selection.end),
                InputEvent.CHANGED,
            )
        }
    }

    fun submitNow() {
        debounceJob?.cancel()
        debounceJob = null
        val currentText = textState.text.toString()
        lastSentText = currentText
        sentAtRev = latestTreeRev.toLong()
        latestMachine.viewInput(
            treeView,
            kind.id,
            currentText,
            utf8ByteOffset(currentText, textState.selection.end),
            InputEvent.SUBMIT,
        )
    }

    // Adopt plugin-driven updates (e.g. clear after submit) while preserving in-progress typing & unsent rotation drafts.
    LaunchedEffect(treeRev, kind.value) {
        val localText = textState.text.toString()
        val adopted = shouldAdoptCoreInputValue(
            focused = focused,
            localText = localText,
            lastCoreValue = lastCoreValue,
            lastSentText = lastSentText,
            coreValue = kind.value,
            treeRev = treeRev,
            sentAtRev = sentAtRev,
        )
        if (adopted) {
            debounceJob?.cancel()
            debounceJob = null
            lastSentText = kind.value
            sentAtRev = null
            textState.setTextAndPlaceCursorAtEnd(kind.value)
        } else if (sentAtRev != null && treeRev.toLong() > sentAtRev!! && kind.value == lastSentText) {
            sentAtRev = null
        }
        lastCoreValue = kind.value
    }

    // Observe local text edits and send debounced InputEvent.CHANGED.
    LaunchedEffect(treeView, kind.id, textState) {
        snapshotFlow { textState.text.toString() }
            .distinctUntilChanged()
            .collect { currentText ->
                debounceJob?.cancel()
                debounceJob = null
                if (currentText != lastSentText) {
                    sentAtRev = null
                    debounceJob = scope.launch {
                        delay(INPUT_DEBOUNCE_MS)
                        val latest = textState.text.toString()
                        lastSentText = latest
                        sentAtRev = latestTreeRev.toLong()
                        latestMachine.viewInput(
                            treeView,
                            kind.id,
                            latest,
                            utf8ByteOffset(latest, textState.selection.end),
                            InputEvent.CHANGED,
                        )
                    }
                    if (focused) {
                        scope.launch { bringIntoView.bringIntoView() }
                    }
                }
            }
    }

    // Register synchronous flusher so action taps / ⋮ commands flush edits first, and blur on dispose.
    DisposableEffect(machine, treeView, kind.id, textState) {
        val flusher: () -> Unit = { flushChangedNow() }
        machine.registerInputFlusher(treeView, kind.id, flusher)
        onDispose {
            machine.unregisterInputFlusher(treeView, kind.id, flusher)
            flushChangedNow()
            if (focused) {
                focused = false
                val currentText = textState.text.toString()
                latestMachine.viewInput(
                    treeView,
                    kind.id,
                    currentText,
                    utf8ByteOffset(currentText, textState.selection.end),
                    InputEvent.BLUR,
                )
            }
        }
    }

    val t = style.text
    val fontSize = (t.size ?: 15f).sp
    val lineHeight = ((t.size ?: 15f) * (t.lineHeight ?: 1.4f)).sp
    val textStyle = TextStyle(
        color = t.color.rgbaToComposeColor(),
        fontSize = fontSize,
        lineHeight = lineHeight,
        fontWeight = when (t.weight) {
            UiWeight.LIGHT -> FontWeight.Light
            UiWeight.NORMAL -> FontWeight.Normal
            UiWeight.MEDIUM -> FontWeight.Medium
            UiWeight.SEMIBOLD -> FontWeight.SemiBold
            UiWeight.BOLD -> FontWeight.Bold
        },
        fontFamily = if (t.mono) CodeFont else FontFamily.Default,
        fontStyle = if (t.italic) FontStyle.Italic else FontStyle.Normal,
        textAlign = when (t.align) {
            UiTextAlign.START -> TextAlign.Start
            UiTextAlign.CENTER -> TextAlign.Center
            UiTextAlign.END -> TextAlign.End
        },
    )

    val hasExplicitChrome = style.background != null || style.border.top > 0f ||
        style.border.right > 0f || style.border.bottom > 0f || style.border.left > 0f
    val hasExplicitPadding = style.padding.top > 0f || style.padding.right > 0f ||
        style.padding.bottom > 0f || style.padding.left > 0f
    val defaultShape = RoundedCornerShape(10.dp)

    val fieldModifier = modifier
        .heightIn(min = 44.dp)
        .then(
            if (!hasExplicitChrome) {
                Modifier
                    .clip(defaultShape)
                    .background(colors.surfaceOpaque, defaultShape)
                    .border(
                        width = 1.dp,
                        color = if (focused) colors.accent else colors.border,
                        shape = defaultShape,
                    )
            } else if (focused) {
                val r = when {
                    style.radius >= 9999f -> CircleShape
                    style.radius > 0f -> RoundedCornerShape(style.radius.dp)
                    else -> defaultShape
                }
                Modifier.border(1.5.dp, colors.accent, r)
            } else {
                Modifier
            },
        )
        .then(
            if (hasExplicitPadding) {
                Modifier.padding(
                    start = style.padding.left.coerceAtLeast(0f).dp,
                    top = style.padding.top.coerceAtLeast(0f).dp,
                    end = style.padding.right.coerceAtLeast(0f).dp,
                    bottom = style.padding.bottom.coerceAtLeast(0f).dp,
                )
            } else {
                Modifier.padding(horizontal = 12.dp, vertical = 10.dp)
            },
        )
        .bringIntoViewRequester(bringIntoView)

    val maxLines = if (kind.multiline) kind.maxLines.toInt().coerceAtLeast(2) else 1
    val lineLimits = if (kind.multiline) {
        TextFieldLineLimits.MultiLine(minHeightInLines = 1, maxHeightInLines = maxLines)
    } else {
        TextFieldLineLimits.SingleLine
    }

    Box(
        modifier = fieldModifier,
        contentAlignment = if (kind.multiline) Alignment.TopStart else Alignment.CenterStart,
    ) {
        if (textState.text.isEmpty() && kind.placeholder.isNotEmpty()) {
            Text(
                text = kind.placeholder,
                style = textStyle.copy(color = colors.textFaint),
                maxLines = if (kind.multiline) maxLines else 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        BasicTextField(
            state = textState,
            textStyle = textStyle,
            lineLimits = lineLimits,
            cursorBrush = SolidColor(colors.accent),
            keyboardOptions = KeyboardOptions(
                imeAction = if (kind.multiline) ImeAction.Default else ImeAction.Send,
            ),
            onKeyboardAction = if (kind.multiline) {
                null
            } else {
                KeyboardActionHandler { submitNow() }
            },
            modifier = Modifier
                .fillMaxWidth()
                .then(
                    if (kind.placeholder.isNotEmpty()) {
                        Modifier.semantics { contentDescription = kind.placeholder }
                    } else {
                        Modifier
                    },
                )
                .onFocusChanged { state ->
                    val isNowFocused = state.isFocused
                    if (isNowFocused != focused) {
                        focused = isNowFocused
                        val currentText = textState.text.toString()
                        val cursor = utf8ByteOffset(currentText, textState.selection.end)
                        if (isNowFocused) {
                            latestMachine.viewInput(treeView, kind.id, currentText, cursor, InputEvent.FOCUS)
                            scope.launch { bringIntoView.bringIntoView() }
                        } else {
                            flushChangedNow()
                            latestMachine.viewInput(treeView, kind.id, currentText, cursor, InputEvent.BLUR)
                        }
                    }
                },
        )
    }
}

// ---------------------------------------------------------------------------
// Overlay (bottom sheet < 660dp, anchored popover >= 660dp)

@Composable
internal fun PluginOverlayNode(
    tree: UiTree,
    node: UiNode,
    kind: UiKind.Overlay,
    targetAnchorBounds: IntRect?,
    machine: Machine,
    renderChild: @Composable (Int, Boolean) -> Unit,
) {
    val colors = HalTheme.colors
    val density = LocalDensity.current
    val screenWidthDp = LocalConfiguration.current.screenWidthDp.dp
    val wide = screenWidthDp >= INTERACTIVE_WIDE_MIN_WIDTH

    // Local dismiss ensures offline / no-dismiss overlays never trap focus on wide Popup.
    var dismissedLocally by remember(tree.view, tree.rev, node.key) { mutableStateOf(false) }
    if (dismissedLocally) return

    val onDismiss: () -> Unit = {
        dismissedLocally = true
        kind.dismiss?.let { action -> machine.viewAction(tree.view, action) }
    }

    // Unwrap a single vertical desktop-popover container child (e.g. tracker.rs's shadowed
    // surface-raised box) so options span full width without double borders, keeping rows/wraps intact.
    val contentIndices: List<Int> = remember(tree, node) {
        if (node.children.size == 1) {
            val onlyIdx = node.children[0].toInt()
            val only = tree.nodes.getOrNull(onlyIdx)
            if (only != null &&
                only.kind is UiKind.Container &&
                only.children.isNotEmpty() &&
                only.onTap == null &&
                only.style.direction != UiDirection.ROW &&
                !only.style.wrap
            ) {
                only.children.map { it.toInt() }
            } else {
                listOf(onlyIdx)
            }
        } else {
            node.children.map { it.toInt() }
        }
    }
    val hasInternalScroll = remember(tree, contentIndices) {
        hasInternalVerticalScroller(tree, contentIndices)
    }

    if (!wide) {
        HalSheet(onDismiss = onDismiss) {
            CompositionLocalProvider(LocalInsideVerticalScroll provides true) {
                Column(
                    Modifier.fillMaxWidth(),
                    verticalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    for (childIdx in contentIndices) {
                        val child = tree.nodes.getOrNull(childIdx) ?: continue
                        key(child.key) {
                            Box(Modifier.fillMaxWidth()) {
                                renderChild(childIdx, true)
                            }
                        }
                    }
                }
            }
        }
    } else {
        val gapPx = with(density) { 6.dp.roundToPx() }
        val marginPx = with(density) { 12.dp.roundToPx() }
        val positionProvider = remember(targetAnchorBounds, kind.anchor, gapPx, marginPx) {
            object : PopupPositionProvider {
                override fun calculatePosition(
                    anchorBounds: IntRect,
                    windowSize: IntSize,
                    layoutDirection: LayoutDirection,
                    popupContentSize: IntSize,
                ): IntOffset {
                    val target = targetAnchorBounds ?: anchorBounds
                    return computePopoverOffset(
                        anchorBounds = target,
                        windowSize = windowSize,
                        popupSize = popupContentSize,
                        anchor = kind.anchor,
                        gapPx = gapPx,
                        marginPx = marginPx,
                    )
                }
            }
        }
        Popup(
            popupPositionProvider = positionProvider,
            onDismissRequest = onDismiss,
            properties = PopupProperties(focusable = true),
        ) {
            Surface(
                color = colors.menuBg,
                shape = RoundedCornerShape(10.dp),
                border = BorderStroke(1.dp, colors.borderStrong),
                shadowElevation = 8.dp,
                modifier = Modifier
                    .widthIn(min = 180.dp, max = 320.dp)
                    .heightIn(max = 420.dp),
            ) {
                val popupColumnMod = Modifier
                    .then(if (!hasInternalScroll) Modifier.verticalScroll(rememberScrollState()) else Modifier)
                    .padding(vertical = 4.dp, horizontal = 4.dp)
                CompositionLocalProvider(LocalInsideVerticalScroll provides !hasInternalScroll) {
                    Column(
                        popupColumnMod,
                        verticalArrangement = Arrangement.spacedBy(2.dp),
                    ) {
                        for (childIdx in contentIndices) {
                            val child = tree.nodes.getOrNull(childIdx) ?: continue
                            key(child.key) {
                                Box(Modifier.fillMaxWidth()) {
                                    renderChild(childIdx, true)
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// LazyList

@Composable
internal fun PluginLazyListNode(
    tree: UiTree,
    node: UiNode,
    kind: UiKind.LazyList,
    machine: Machine,
    rowsByList: Map<String, Map<String, UiRow>>,
    scrollEndPadding: Dp,
    modifier: Modifier,
    renderRowTree: @Composable (String, UiTree) -> Unit,
) {
    val colors = HalTheme.colors
    val connection by machine.connection.collectAsStateWithLifecycle()
    val connected = connection is ConnectionState.Connected
    val listState = rememberLazyListState()
    val rows = rowsByList[kind.id].orEmpty()
    val disambiguatedKeys = remember(kind.items) { disambiguateLazyKeys(kind.items) }

    // Request visible + overscan row keys from core whenever scroll, item list, revision, or connectivity changes.
    LaunchedEffect(tree.view, tree.rev, kind.id, kind.items, connected) {
        if (!connected || kind.items.isEmpty()) return@LaunchedEffect
        snapshotFlow {
            val info = listState.layoutInfo.visibleItemsInfo
            (info.firstOrNull()?.index) to info.size
        }
            .distinctUntilChanged()
            .collect { (first, count) ->
                val (start, requestCount) = visibleRowRequestRange(kind.items.size, first, count)
                if (requestCount > 0) {
                    machine.listRows(tree.view, kind.id, start.toUInt(), requestCount.toUInt())
                }
            }
    }

    // Follow tail when enabled: jump on enable, new items, or fixed-size ring-buffer tail shift.
    var prevCount by remember(tree.view, kind.id) { mutableIntStateOf(0) }
    var prevLastKey by remember(tree.view, kind.id) { mutableStateOf<String?>(null) }
    var prevFollowTail by remember(tree.view, kind.id) { mutableStateOf(kind.followTail) }
    val lastKey = kind.items.lastOrNull()
    LaunchedEffect(kind.items.size, lastKey, kind.followTail) {
        val size = kind.items.size
        val enabledNow = kind.followTail && !prevFollowTail
        val tailChanged = size > prevCount || (size > 0 && lastKey != prevLastKey)
        if (kind.followTail && size > 0 && (enabledNow || tailChanged)) {
            val lastVisible = listState.layoutInfo.visibleItemsInfo.lastOrNull()?.index ?: 0
            if (enabledNow || prevCount == 0 || lastVisible >= prevCount - 3) {
                listState.scrollToItem(size - 1)
            }
        }
        prevCount = size
        prevLastKey = lastKey
        prevFollowTail = kind.followTail
    }

    BoxWithConstraints(modifier) {
        // Guard against an outer verticalScroll giving infinite maxHeight.
        val boundedMod = if (constraints.hasBoundedHeight) {
            Modifier.fillMaxSize()
        } else {
            Modifier.fillMaxWidth().height(360.dp)
        }
        LazyColumn(
            state = listState,
            contentPadding = PaddingValues(bottom = scrollEndPadding),
            modifier = boundedMod,
        ) {
            itemsIndexed(items = kind.items, key = { idx, _ -> disambiguatedKeys[idx] }) { idx, itemKey ->
                val row = rows[itemKey]
                if (row != null) {
                    val rowTree = remember(tree.view, tree.rev, row) {
                        UiTree(view = tree.view, rev = tree.rev, root = row.root, nodes = row.nodes)
                    }
                    renderRowTree(disambiguatedKeys[idx], rowTree)
                } else {
                    Box(
                        Modifier
                            .fillMaxWidth()
                            .height(44.dp)
                            .padding(horizontal = 12.dp, vertical = 10.dp),
                        contentAlignment = Alignment.CenterStart,
                    ) {
                        Box(
                            Modifier
                                .fillMaxWidth(0.55f)
                                .height(12.dp)
                                .clip(RoundedCornerShape(4.dp))
                                .background(colors.surfaceHover),
                        )
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Split (tabs < 660dp, side-by-side / stacked >= 660dp)

@Composable
internal fun PluginSplitNode(
    tree: UiTree,
    node: UiNode,
    kind: UiKind.Split,
    modifier: Modifier,
    renderChild: @Composable (Int) -> Unit,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val childIndices = remember(tree, node) {
        node.children.map { it.toInt() }.filter { it in tree.nodes.indices }
    }
    if (childIndices.isEmpty()) return
    if (childIndices.size == 1) {
        Box(modifier, propagateMinConstraints = true) {
            renderChild(childIndices[0])
        }
        return
    }

    var selectedTab by rememberSaveable(tree.view, kind.id) { mutableIntStateOf(0) }
    val tabStateHolder = rememberSaveableStateHolder()
    val safeSelected = selectedTab.coerceIn(0, childIndices.lastIndex)
    val weights = remember(childIndices.size, kind.sizes) {
        normalizeSplitWeights(childIndices.size, kind.sizes)
    }

    BoxWithConstraints(modifier) {
        val wide = maxWidth >= INTERACTIVE_WIDE_MIN_WIDTH
        val containerMod = if (constraints.hasBoundedHeight) {
            Modifier.fillMaxSize()
        } else {
            Modifier.fillMaxWidth().height(360.dp)
        }
        if (!wide) {
            Column(containerMod) {
                Row(
                    Modifier
                        .fillMaxWidth()
                        .height(44.dp)
                        .background(colors.surfaceOpaque)
                        .horizontalScroll(rememberScrollState())
                        .padding(horizontal = 6.dp),
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    childIndices.forEachIndexed { idx, _ ->
                        val title = kind.titles.getOrNull(idx)?.takeIf { it.isNotBlank() } ?: "${idx + 1}"
                        val isSelected = idx == safeSelected
                        Box(
                            Modifier
                                .width(IntrinsicSize.Max)
                                .heightIn(min = 44.dp)
                                .clip(RoundedCornerShape(topStart = 8.dp, topEnd = 8.dp))
                                .clickable(role = Role.Tab) {
                                    HalHaptics.click(view)
                                    selectedTab = idx
                                }
                                .semantics { selected = isSelected },
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = title,
                                style = MaterialTheme.typography.labelLarge,
                                fontWeight = if (isSelected) FontWeight.SemiBold else FontWeight.Normal,
                                color = if (isSelected) colors.text else colors.textMuted,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp),
                            )
                            if (isSelected) {
                                Box(
                                    Modifier
                                        .align(Alignment.BottomCenter)
                                        .fillMaxWidth()
                                        .padding(horizontal = 10.dp)
                                        .height(2.dp)
                                        .clip(RoundedCornerShape(1.dp))
                                        .background(colors.accent),
                                )
                            }
                        }
                    }
                }
                HorizontalDivider(color = colors.border)
                Box(
                    Modifier.weight(1f).fillMaxWidth().padding(top = 8.dp),
                    propagateMinConstraints = true,
                ) {
                    val activeChildIdx = childIndices[safeSelected]
                    val activeChild = tree.nodes[activeChildIdx]
                    tabStateHolder.SaveableStateProvider("${kind.id}:$safeSelected:${activeChild.key}") {
                        key(activeChild.key) {
                            renderChild(activeChildIdx)
                        }
                    }
                }
            }
        } else if (kind.horizontal) {
            Row(containerMod) {
                childIndices.forEachIndexed { idx, childIdx ->
                    if (idx > 0) {
                        VerticalDivider(color = colors.border)
                    }
                    val child = tree.nodes[childIdx]
                    Box(
                        Modifier
                            .weight(weights[idx])
                            .fillMaxHeight()
                            .padding(horizontal = 4.dp),
                        propagateMinConstraints = true,
                    ) {
                        key(child.key) {
                            renderChild(childIdx)
                        }
                    }
                }
            }
        } else {
            Column(containerMod) {
                childIndices.forEachIndexed { idx, childIdx ->
                    if (idx > 0) {
                        HorizontalDivider(color = colors.border)
                    }
                    val child = tree.nodes[childIdx]
                    Box(
                        Modifier
                            .weight(weights[idx])
                            .fillMaxWidth()
                            .padding(vertical = 4.dp),
                        propagateMinConstraints = true,
                    ) {
                        key(child.key) {
                            renderChild(childIdx)
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Terminal (read-only, paced <= 1/s refetch while shown)

@Composable
internal fun PluginTerminalNode(
    treeView: ULong,
    process: String,
    style: UiStyle,
    machine: Machine,
    modifier: Modifier,
) {
    val colors = HalTheme.colors
    val connection by machine.connection.collectAsStateWithLifecycle()
    val ticks by remember(machine, treeView) { machine.terminalTicksFor(treeView) }.collectAsStateWithLifecycle()
    val processTick = ticks[process] ?: 0L
    val isPanelVisible = LocalPanelVisible.current

    var screen by remember(treeView, process) { mutableStateOf<TerminalScreen?>(null) }
    var error by remember(treeView, process) { mutableStateOf<String?>(null) }
    var lastFetchMs by remember(treeView, process) { mutableLongStateOf(0L) }
    var retryNonce by remember(treeView, process) { mutableIntStateOf(0) }

    val connected = connection is ConnectionState.Connected
    LaunchedEffect(treeView, process, connected, isPanelVisible, processTick, retryNonce) {
        if (!connected || !isPanelVisible) return@LaunchedEffect
        val elapsed = SystemClock.uptimeMillis() - lastFetchMs
        if (lastFetchMs > 0L && elapsed < TERMINAL_MIN_REFETCH_MS) {
            delay(TERMINAL_MIN_REFETCH_MS - elapsed)
        }
        lastFetchMs = SystemClock.uptimeMillis()
        try {
            screen = machine.terminalScreen(treeView, process)
            error = null
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            if (screen == null) error = e.message
        }
    }

    val hasExplicitChrome = style.background != null || style.border.top > 0f ||
        style.border.right > 0f || style.border.bottom > 0f || style.border.left > 0f
    val frameShape = RoundedCornerShape(8.dp)
    val frameBg = colors.codeBg.compositeOver(colors.appBg)
    val vScroll = rememberScrollState()
    val hScroll = rememberScrollState()

    val boxMod = modifier
        .then(
            if (!hasExplicitChrome) {
                Modifier
                    .clip(frameShape)
                    .background(frameBg, frameShape)
                    .border(1.dp, colors.border, frameShape)
            } else {
                Modifier
            },
        )

    BoxWithConstraints(boxMod) {
        val innerMod = if (constraints.hasBoundedHeight) {
            Modifier.fillMaxSize()
        } else {
            Modifier.fillMaxWidth().heightIn(min = 120.dp, max = 260.dp)
        }
        val current = screen
        when {
            current == null && error != null -> {
                Column(
                    innerMod.padding(12.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.Center,
                ) {
                    Text(
                        text = stringResource(R.string.terminal_failed),
                        style = MaterialTheme.typography.bodySmall,
                        color = colors.textFaint,
                    )
                    TextButton(onClick = {
                        error = null
                        lastFetchMs = 0L
                        retryNonce += 1
                    }) {
                        Text(stringResource(R.string.action_retry))
                    }
                }
            }
            current == null -> {
                Box(innerMod.padding(12.dp), contentAlignment = Alignment.Center) {
                    PulsingDot(color = colors.accent, size = 8.dp)
                }
            }
            current.lines.isEmpty() || current.lines.all { it.isEmpty() } -> {
                Box(innerMod.padding(12.dp), contentAlignment = Alignment.Center) {
                    Text(
                        text = stringResource(R.string.terminal_empty),
                        style = MaterialTheme.typography.bodySmall,
                        color = colors.textFaint,
                    )
                }
            }
            else -> {
                val content = remember(current.lines) { current.lines.joinToString("\n") }
                Box(
                    innerMod
                        .verticalScroll(vScroll)
                        .horizontalScroll(hScroll)
                        .padding(10.dp),
                ) {
                    SelectionContainer {
                        Text(
                            text = content,
                            fontFamily = CodeFont,
                            fontSize = 12.5.sp,
                            lineHeight = 18.sp,
                            color = colors.text,
                            softWrap = false,
                        )
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// FileView (read-only paged LazyColumn with optional line numbers)

@Composable
internal fun PluginFileViewNode(
    treeView: ULong,
    file: UInt,
    lineNumbers: Boolean,
    style: UiStyle,
    machine: Machine,
    scrollEndPadding: Dp,
    modifier: Modifier,
) {
    val colors = HalTheme.colors
    val density = LocalDensity.current
    val connection by machine.connection.collectAsStateWithLifecycle()
    val connected = connection is ConnectionState.Connected
    val listState = rememberLazyListState()

    val pages = remember(treeView, file) { mutableStateMapOf<Int, List<String>>() }
    val pageOrder = remember(treeView, file) { ArrayList<Int>() }
    val inFlight = remember(treeView, file) { HashSet<Int>() }
    var visiblePageRange by remember(treeView, file) { mutableStateOf(0..0) }
    var totalLines by remember(treeView, file) { mutableLongStateOf(0L) }
    var loadedOnce by remember(treeView, file) { mutableStateOf(false) }
    var error by remember(treeView, file) { mutableStateOf<String?>(null) }
    var retryNonce by remember(treeView, file) { mutableIntStateOf(0) }

    // Shared horizontal offset across all virtualized rows (avoids Compose ScrollState maxValue fights).
    var hOffsetPx by remember(treeView, file) { mutableFloatStateOf(0f) }
    val maxLineWidthRef = remember(treeView, file) { FloatArray(1) }

    suspend fun fetchPage(page: Int) {
        if (page < 0 || pages.containsKey(page) || !inFlight.add(page)) return
        try {
            val start = page.toLong() * FILE_PAGE_SIZE
            val resp = machine.fileLines(treeView, file, start.toULong(), FILE_PAGE_SIZE.toUInt())
            pages[page] = resp.lines
            val evicted = touchFilePageLru(pageOrder, page, visiblePageRange, FILE_MAX_CACHED_PAGES)
            for (old in evicted) {
                pages.remove(old)
            }
            totalLines = maxOf(resp.total.toLong(), start + resp.lines.size)
            loadedOnce = true
            error = null
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            if (!loadedOnce) error = e.message
        } finally {
            inFlight.remove(page)
        }
    }

    // Fetch page 0 once connected (or on retry).
    LaunchedEffect(treeView, file, connected, retryNonce) {
        if (connected) fetchPage(0)
    }

    // Fetch visible pages + 1 prefetch page ahead/behind concurrently, updating LRU recency on hits too.
    LaunchedEffect(treeView, file, connected, totalLines) {
        if (!connected || totalLines <= 0L) return@LaunchedEffect
        snapshotFlow {
            val info = listState.layoutInfo.visibleItemsInfo
            (info.firstOrNull()?.index ?: 0) to (info.lastOrNull()?.index ?: 0)
        }
            .distinctUntilChanged()
            .collectLatest { (first, last) ->
                val maxPage = ((totalLines - 1) / FILE_PAGE_SIZE).toInt().coerceAtLeast(0)
                val firstPage = (first / FILE_PAGE_SIZE).coerceIn(0, maxPage)
                val lastPage = (last / FILE_PAGE_SIZE).coerceIn(firstPage, maxPage)
                visiblePageRange = firstPage..lastPage
                val startPage = (firstPage - 1).coerceAtLeast(0)
                val endPage = (lastPage + 1).coerceAtMost(maxPage)
                val missing = ArrayList<Int>()
                for (p in startPage..endPage) {
                    if (pages.containsKey(p)) {
                        touchFilePageLru(pageOrder, p, visiblePageRange, FILE_MAX_CACHED_PAGES)
                    } else {
                        missing.add(p)
                    }
                }
                if (missing.isNotEmpty()) {
                    coroutineScope {
                        for (p in missing) {
                            launch { fetchPage(p) }
                        }
                    }
                }
            }
    }

    val hasExplicitChrome = style.background != null || style.border.top > 0f ||
        style.border.right > 0f || style.border.bottom > 0f || style.border.left > 0f
    val frameShape = RoundedCornerShape(8.dp)
    val frameBg = colors.codeBg.compositeOver(colors.appBg)
    val gutterDigits = remember(totalLines) { totalLines.coerceAtLeast(1L).toString().length.coerceAtLeast(3) }
    val gutterWidth = remember(gutterDigits) { (gutterDigits * 8 + 14).dp }

    val frameMod = modifier.then(
        if (!hasExplicitChrome) {
            Modifier
                .clip(frameShape)
                .background(frameBg, frameShape)
                .border(1.dp, colors.border, frameShape)
        } else {
            Modifier
        },
    )

    BoxWithConstraints(frameMod) {
        val innerMod = if (constraints.hasBoundedHeight) {
            Modifier.fillMaxSize()
        } else {
            Modifier.fillMaxWidth().height(320.dp)
        }
        val gutterPx = if (lineNumbers) with(density) { gutterWidth.roundToPx() } else 0
        val codeViewportPx = (constraints.maxWidth - gutterPx).coerceAtLeast(0).toFloat()
        LaunchedEffect(codeViewportPx) {
            val maxScroll = (maxLineWidthRef[0] - codeViewportPx).coerceAtLeast(0f)
            if (hOffsetPx > maxScroll) hOffsetPx = maxScroll
        }
        val hScrollableState = rememberScrollableState { delta ->
            val (next, consumed) = clampHorizontalOffset(
                current = hOffsetPx,
                delta = delta,
                contentWidth = maxLineWidthRef[0],
                viewportWidth = codeViewportPx,
            )
            hOffsetPx = next
            consumed
        }
        when {
            !loadedOnce && error != null -> {
                Column(
                    innerMod.padding(12.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.Center,
                ) {
                    Text(
                        text = stringResource(R.string.file_view_failed),
                        style = MaterialTheme.typography.bodySmall,
                        color = colors.textFaint,
                    )
                    TextButton(onClick = {
                        error = null
                        retryNonce += 1
                    }) {
                        Text(stringResource(R.string.action_retry))
                    }
                }
            }
            !loadedOnce -> {
                Box(innerMod.padding(12.dp), contentAlignment = Alignment.Center) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        PulsingDot(color = colors.accent, size = 8.dp)
                        Text(
                            text = stringResource(R.string.file_view_loading),
                            style = MaterialTheme.typography.labelMedium,
                            color = colors.textFaint,
                        )
                    }
                }
            }
            totalLines == 0L -> {
                Box(innerMod.padding(12.dp), contentAlignment = Alignment.Center) {
                    Text(
                        text = stringResource(R.string.file_view_empty),
                        style = MaterialTheme.typography.bodySmall,
                        color = colors.textFaint,
                    )
                }
            }
            else -> {
                val countInt = totalLines.coerceAtMost(Int.MAX_VALUE.toLong()).toInt()
                val startPadPx = with(density) { (if (lineNumbers) 0.dp else 10.dp).roundToPx() }
                val endPadPx = with(density) { 12.dp.roundToPx() }
                LazyColumn(
                    state = listState,
                    contentPadding = PaddingValues(top = 6.dp, bottom = 6.dp + scrollEndPadding),
                    modifier = innerMod.scrollable(
                        state = hScrollableState,
                        orientation = Orientation.Horizontal,
                        reverseDirection = true,
                    ),
                ) {
                    items(count = countInt, key = { it }) { index ->
                        val page = index / FILE_PAGE_SIZE
                        val line = pages[page]?.getOrNull(index % FILE_PAGE_SIZE)
                        Row(
                            Modifier
                                .fillMaxWidth()
                                .padding(vertical = 1.dp),
                            verticalAlignment = Alignment.Top,
                        ) {
                            if (lineNumbers) {
                                Text(
                                    text = "${index + 1}",
                                    fontFamily = CodeFont,
                                    fontSize = 12.sp,
                                    lineHeight = 18.sp,
                                    color = colors.textFaint,
                                    textAlign = TextAlign.End,
                                    maxLines = 1,
                                    modifier = Modifier
                                        .width(gutterWidth)
                                        .padding(end = 10.dp),
                                )
                            }
                            Layout(
                                content = {
                                    if (line != null) {
                                        Text(
                                            text = line,
                                            fontFamily = CodeFont,
                                            fontSize = 12.5.sp,
                                            lineHeight = 18.sp,
                                            color = colors.text,
                                            softWrap = false,
                                        )
                                    } else {
                                        Spacer(Modifier.height(18.dp))
                                    }
                                },
                                modifier = Modifier
                                    .weight(1f)
                                    .clipToBounds(),
                            ) { measurables, lineConstraints ->
                                val placeable = measurables.first().measure(
                                    lineConstraints.copy(minWidth = 0, maxWidth = Constraints.Infinity),
                                )
                                val fullWidth = (placeable.width + startPadPx + endPadPx).toFloat()
                                if (fullWidth > maxLineWidthRef[0]) {
                                    maxLineWidthRef[0] = fullWidth
                                }
                                val width = lineConstraints.maxWidth.coerceAtLeast(0)
                                layout(width, placeable.height) {
                                    placeable.placeRelative(startPadPx - hOffsetPx.roundToInt(), 0)
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Panel commands sheet (⋮ menu) & capability refused banner

/** Bottom sheet listing a mounted panel's phone-enabled commands (`view_commands`). */
@Composable
internal fun PanelCommandsSheet(
    title: String,
    commands: List<UiCommand>,
    onRun: (UiCommand) -> Unit,
    onDismiss: () -> Unit,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    HalSheet(
        onDismiss = onDismiss,
        pinned = { SheetHeading(title) },
    ) {
        for (command in commands) {
            val isOn = command.on == true
            val prefix = "$title: "
            val displayTitle = command.title
                .takeIf { it.startsWith(prefix, ignoreCase = true) && it.length > prefix.length }
                ?.substring(prefix.length)
                ?: command.title
            Row(
                Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(12.dp))
                    .background(if (isOn) colors.selection else Color.Transparent)
                    .clickable(role = Role.Button) {
                        HalHaptics.click(view)
                        onRun(command)
                        onDismiss()
                    }
                    .heightIn(min = 52.dp)
                    .padding(horizontal = 12.dp, vertical = 8.dp)
                    .semantics {
                        if (command.on != null) selected = isOn
                    },
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Text(
                    text = displayTitle,
                    style = MaterialTheme.typography.bodyLarge,
                    fontWeight = if (isOn) FontWeight.SemiBold else FontWeight.Normal,
                    color = colors.text,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                if (command.on != null) {
                    if (isOn) {
                        Icon(
                            Icons.Outlined.Check,
                            contentDescription = null,
                            tint = colors.accent,
                            modifier = Modifier.size(20.dp),
                        )
                    } else {
                        Spacer(Modifier.size(20.dp))
                    }
                }
            }
        }
    }
}

/** Calm, dismissible banner shown on a panel when a phone tap needed an ungranted Mac capability. */
@Composable
internal fun CapabilityRefusedBanner(
    notice: CapabilityNotice?,
    onDismiss: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    var shownNotice by remember { mutableStateOf(notice) }
    if (notice != null) shownNotice = notice
    AnimatedVisibility(
        visible = notice != null,
        enter = expandVertically(),
        exit = shrinkVertically(),
        modifier = modifier,
    ) {
        val current = shownNotice ?: return@AnimatedVisibility
        Surface(color = colors.warningCardBg, modifier = Modifier.fillMaxWidth()) {
            Column(Modifier.fillMaxWidth()) {
                Row(
                    Modifier
                        .fillMaxWidth()
                        .padding(start = 14.dp, end = 4.dp, top = 8.dp, bottom = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Icon(
                        Icons.Outlined.Lock,
                        contentDescription = null,
                        tint = colors.warning,
                        modifier = Modifier.size(18.dp),
                    )
                    Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        Text(
                            text = stringResource(
                                R.string.capability_refused_title,
                                current.capability,
                                current.plugin,
                            ),
                            style = MaterialTheme.typography.titleSmall,
                            color = colors.text,
                        )
                        Text(
                            text = current.reason.ifBlank {
                                stringResource(R.string.capability_refused_hint)
                            },
                            style = MaterialTheme.typography.bodySmall,
                            color = colors.textMuted,
                        )
                    }
                    IconButton(
                        onClick = {
                            HalHaptics.click(view)
                            onDismiss()
                        },
                        modifier = Modifier.size(44.dp),
                    ) {
                        Icon(
                            Icons.Outlined.Close,
                            contentDescription = stringResource(R.string.action_dismiss),
                            tint = colors.textMuted,
                            modifier = Modifier.size(18.dp),
                        )
                    }
                }
                HorizontalDivider(color = colors.warning.copy(alpha = 0.35f))
            }
        }
    }
}
