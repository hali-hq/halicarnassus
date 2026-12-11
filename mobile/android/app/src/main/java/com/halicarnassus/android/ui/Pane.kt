package com.halicarnassus.android.ui

import androidx.activity.compose.BackHandler
import androidx.compose.animation.core.animate
import androidx.compose.animation.core.spring
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.focusGroup
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.width
import androidx.compose.ui.layout.layout
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.State
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.movableContentOf
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.focus.focusProperties
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.nestedscroll.NestedScrollConnection
import androidx.compose.ui.input.nestedscroll.NestedScrollSource
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.role
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.Velocity
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.min
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import com.halicarnassus.android.R
import kotlin.math.roundToInt
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.launch

/**
 * A sheet left of [SlidingPane]'s drawer (the Projects drawer), pulled out
 * by dragging right on the fully shown drawer. It follows the finger.
 */
interface PastDrawer {
    /** The sheet's width in px: how far it can be pulled. */
    val width: Float

    /** A pull is moving it ([pull] since the drag began). */
    val pulling: Boolean

    /** The drag has pulled the sheet [px] out (`0`: back in). */
    fun pull(px: Float)

    /** The pulling drag let go at [velocity] px/s (positive: right). */
    fun release(velocity: Float)
}

/** Which pane a drag gesture in progress is moving; locked per drag to prevent cross-over. */
internal enum class DragAxis { None, Drawer, Panels }

/**
 * Where the conversation pane and its flanking panes sit:
 * - Left: the drawer (`drawerOffset` in `[0, drawerWidth]`), the Project Hub
 *   under an open conversation or new-thread draft. With nothing open
 *   ([hasContent] false) it fills the screen and counts as open.
 * - Right: the project's Panels pane (`panelsOffset` in `[0, panelsWidth]`)
 *
 * In compact mode (`sideBySide == false`), the conversation translates by
 * `drawerOffset - panelsOffset` and the two sides are mutually exclusive
 * (with per-drag clamping so a swipe never overshoots from Drawer straight
 * into Panels or back).
 *
 * In expanded / Fold inner screen mode (`sideBySide == true`), both Drawer
 * (on the left) and Panels (on the right) dock beside the conversation with no
 * scrim, mutually exclusive on Fold widths (`< 1200 dp`) and simultaneously
 * allowed on wide tablets (`>= 1200 dp`).
 * Only [drawerOpen] and [panelsOpen] are saved; pixel offsets follow geometry.
 */
@Stable
class PaneState internal constructor(
    initiallyDrawerOpen: Boolean,
    initiallyPanelsOpen: Boolean = false,
    private val scope: CoroutineScope,
) {
    /** How far right the conversation slid to reveal the drawer, in px. Read in layout/draw. */
    var drawerOffset by mutableFloatStateOf(0f)
        private set

    /** How far the Panels pane is revealed, in px (`0` closed, `panelsWidth` open). Read in layout/draw. */
    var panelsOffset by mutableFloatStateOf(0f)
        private set

    /** The drawer's width in px. */
    var drawerWidth by mutableFloatStateOf(0f)
        private set

    /** The Panels pane's width in px. */
    var panelsWidth by mutableFloatStateOf(0f)
        private set

    /** True on Fold inner screens / tablets where Drawer and Panels dock beside the conversation. */
    var sideBySide by mutableStateOf(false)
        private set

    /** True on wide tablets where Drawer and Panels can stay docked simultaneously. */
    var canDockBoth by mutableStateOf(false)
        private set

    /** True when a conversation is open so the Panels pane can be revealed. */
    var canOpenPanels by mutableStateOf(false)
        private set

    /**
     * Whether there's a foreground pane at all; without one the drawer fills
     * the screen. `null` until the first layout, so a restored pane doesn't
     * slide in again.
     */
    var hasContent by mutableStateOf<Boolean?>(null)
        private set

    /** Drawer open, or animating there. */
    var drawerOpen by mutableStateOf(initiallyDrawerOpen)
        private set

    /** Panels pane open, or animating there. */
    var panelsOpen by mutableStateOf(initiallyPanelsOpen && !initiallyDrawerOpen)
        private set

    /** Alias for [drawerOpen]. */
    val open: Boolean get() = drawerOpen

    private var drawerAnim: Job? = null
    private var panelsAnim: Job? = null
    internal var dragAxis: DragAxis = DragAxis.None
        private set

    /** This drag began with the drawer fully shown (or filling the screen). */
    private var dragFromOpenDrawer = false

    /** Set by [snapToContent] so the next content appearance lands at 0 without sliding in. */
    private var skipNextAppearSlide = false

    /** How far this drag has pulled right past the fully shown drawer, in px (see [PastDrawer]). */
    internal var overswipe = 0f
        private set

    /** Drawer reveal fraction: 0 closed, 1 open. */
    val drawerFraction: Float
        get() = if (drawerWidth > 0f) (drawerOffset / drawerWidth).coerceIn(0f, 1f) else if (drawerOpen) 1f else 0f

    /** Panels reveal fraction: 0 closed, 1 open. */
    val panelsFraction: Float
        get() = if (panelsWidth > 0f) (panelsOffset / panelsWidth).coerceIn(0f, 1f) else if (panelsOpen) 1f else 0f

    /**
     * Update layout dimensions (rotation, fold/unfold, or opening/closing a thread).
     * [hasContent] false: nothing in the foreground, the drawer is [drawerPx] wide
     * (the whole screen) and open. When content appears with the drawer not open
     * (see [showContent]), it slides in from [fullPx], the right edge.
     */
    internal fun setGeometry(
        drawerPx: Float,
        panelsPx: Float,
        sideBySide: Boolean,
        canOpenPanels: Boolean,
        hasContent: Boolean = true,
        fullPx: Float = drawerPx,
        canDockBoth: Boolean = false,
    ) {
        val dClamped = drawerPx.coerceAtLeast(0f)
        val pClamped = panelsPx.coerceAtLeast(0f)
        val wasSideBySide = this.sideBySide
        val appeared = hasContent && this.hasContent == false
        this.hasContent = hasContent
        if (!hasContent) {
            drawerAnim?.cancel()
            panelsAnim?.cancel()
            dragAxis = DragAxis.None
            drawerOpen = true
            panelsOpen = false
            this.canOpenPanels = false
            this.sideBySide = sideBySide
            this.canDockBoth = canDockBoth
            drawerWidth = dClamped
            panelsWidth = pClamped
            drawerOffset = dClamped
            panelsOffset = 0f
            return
        }
        val geometryChanged = dClamped != drawerWidth || pClamped != panelsWidth ||
            wasSideBySide != sideBySide || this.canDockBoth != canDockBoth || appeared

        this.canOpenPanels = canOpenPanels
        this.sideBySide = sideBySide
        this.canDockBoth = canDockBoth

        // Folding shut from a docked Hub | Thread split keeps the active conversation on screen.
        if (wasSideBySide && !sideBySide && drawerOpen) {
            drawerAnim?.cancel()
            drawerOpen = false
            drawerOffset = 0f
            if (dragAxis == DragAxis.Drawer) dragAxis = DragAxis.None
        }

        if (!canOpenPanels) {
            panelsAnim?.cancel()
            panelsOpen = false
            panelsOffset = 0f
            if (dragAxis == DragAxis.Panels) dragAxis = DragAxis.None
        }

        // With no drawer (`drawerPx == 0`), it cannot remain logically open.
        if (dClamped == 0f && drawerOpen) {
            drawerAnim?.cancel()
            drawerOpen = false
            drawerOffset = 0f
            if (dragAxis == DragAxis.Drawer) dragAxis = DragAxis.None
        }

        // Compact and Fold widths cannot show Drawer and Panels simultaneously.
        if (!canDockBoth && drawerOpen && panelsOpen) {
            panelsAnim?.cancel()
            panelsOpen = false
            panelsOffset = 0f
        }

        if (geometryChanged) {
            drawerAnim?.cancel()
            panelsAnim?.cancel()
            dragAxis = DragAxis.None
            drawerWidth = dClamped
            panelsWidth = pClamped
            drawerOffset = if (drawerOpen) dClamped else 0f
            panelsOffset = if (panelsOpen && canOpenPanels) pClamped else 0f
            if (appeared && !drawerOpen && !sideBySide) {
                if (skipNextAppearSlide) {
                    skipNextAppearSlide = false
                    drawerOffset = 0f
                } else {
                    // Slide the new foreground in from the right edge.
                    drawerOffset = maxOf(fullPx, dClamped)
                    drawerAnim = scope.launch {
                        animate(drawerOffset, 0f, 0f, spring(dampingRatio = 1f, stiffness = 500f)) { value, _ ->
                            drawerOffset = value
                        }
                    }
                }
            } else if (appeared) {
                skipNextAppearSlide = false
            }
        }
    }

    /**
     * Bring the foreground over the drawer: slide it closed if there's content
     * already, else (it's about to be set) let [setGeometry] slide it in.
     */
    fun showContent() {
        skipNextAppearSlide = false
        if (hasContent == true) animateDrawer(false) else drawerOpen = false
    }

    /**
     * Show the foreground immediately without animating (e.g. when the enclosing
     * hub stack itself is already sliding in from the right). Keeps docked
     * side-by-side panels open on wide screens.
     */
    fun snapToContent() {
        drawerAnim?.cancel()
        dragAxis = DragAxis.None
        drawerOpen = false
        drawerOffset = 0f
        if (!sideBySide) {
            panelsAnim?.cancel()
            panelsOpen = false
            panelsOffset = 0f
        }
        skipNextAppearSlide = hasContent != true
    }

    /** Pull right past a fully open drawer (or when no drawer exists). */
    internal fun dragPastDrawer(delta: Float, overswipeMax: Float): Float {
        if (overswipeMax <= 0f || (!sideBySide && panelsOffset > 0f) || drawerOffset < drawerWidth) return 0f
        val before = overswipe
        overswipe = (overswipe + delta).coerceIn(0f, overswipeMax)
        return overswipe - before
    }

    /** Clear any in-flight past-drawer overswipe after a nested-scroll fling settles it. */
    internal fun clearOverswipe() {
        overswipe = 0f
        dragFromOpenDrawer = false
    }

    /** Start a horizontal drag; locks axis if a side is already partly/fully revealed. */
    internal fun beginDrag(preferred: DragAxis? = null, allowPastDrawer: Boolean = true) {
        drawerAnim?.cancel()
        panelsAnim?.cancel()
        dragFromOpenDrawer = allowPastDrawer && preferred == null &&
            (sideBySide || panelsOffset == 0f) && drawerOffset >= drawerWidth
        overswipe = 0f
        dragAxis = when {
            preferred != null -> preferred
            !sideBySide && drawerOffset > 0f -> DragAxis.Drawer
            !sideBySide && panelsOffset > 0f -> DragAxis.Panels
            sideBySide && drawerOffset > 0f && drawerOffset < drawerWidth -> DragAxis.Drawer
            sideBySide && panelsOffset > 0f && panelsOffset < panelsWidth -> DragAxis.Panels
            else -> DragAxis.None
        }
    }

    /**
     * Follow a finger across the conversation: `delta` px right (negative: left).
     * Returns how much horizontal movement was consumed.
     */
    fun dragBy(delta: Float, overswipeMax: Float = 0f): Float {
        if (!dragFromOpenDrawer || overswipeMax <= 0f) return moveBy(delta)
        // Pulled past the drawer: the pull gives way first, then the drawer moves.
        if (overswipe > 0f || (delta > 0f && drawerOffset >= drawerWidth)) {
            val before = overswipe
            overswipe = (overswipe + delta).coerceIn(0f, overswipeMax)
            val taken = overswipe - before
            val rest = delta - taken
            return taken + if (rest < 0f && overswipe == 0f) moveBy(rest) else 0f
        }
        return moveBy(delta)
    }

    private fun moveBy(delta: Float): Float {
        if (delta == 0f || hasContent == false) return 0f
        if (dragAxis == DragAxis.None) {
            dragAxis = when {
                !sideBySide && drawerOffset > 0f -> DragAxis.Drawer
                !sideBySide && panelsOffset > 0f -> DragAxis.Panels
                sideBySide && delta > 0f && drawerOffset < drawerWidth -> DragAxis.Drawer
                sideBySide && delta < 0f && canOpenPanels && !panelsOpen -> DragAxis.Panels
                sideBySide && delta < 0f && drawerOffset > 0f -> DragAxis.Drawer
                !sideBySide && delta > 0f -> DragAxis.Drawer
                !sideBySide && delta < 0f && canOpenPanels -> DragAxis.Panels
                else -> return 0f
            }
        }
        return when (dragAxis) {
            DragAxis.Drawer -> {
                if (sideBySide && !canDockBoth && delta > 0f && panelsOpen) {
                    animatePanels(false)
                }
                drawerAnim?.cancel()
                val before = drawerOffset
                drawerOffset = (drawerOffset + delta).coerceIn(0f, drawerWidth)
                drawerOffset - before
            }
            DragAxis.Panels -> {
                if (!canOpenPanels) return 0f
                if (sideBySide && !canDockBoth && delta < 0f && drawerOpen) {
                    animateDrawer(false)
                }
                panelsAnim?.cancel()
                val before = panelsOffset
                // Dragging left (negative delta) increases panelsOffset.
                panelsOffset = (panelsOffset - delta).coerceIn(0f, panelsWidth)
                before - panelsOffset
            }
            DragAxis.None -> 0f
        }
    }

    /**
     * Follow a finger dragging inside the docked left drawer (dragging left collapses it,
     * dragging right pulls [PastDrawer] once at full width).
     */
    fun dragDrawerBy(delta: Float, overswipeMax: Float = 0f): Float {
        if (delta == 0f) return 0f
        if (overswipeMax > 0f && (overswipe > 0f || (delta > 0f && drawerOffset >= drawerWidth))) {
            val before = overswipe
            overswipe = (overswipe + delta).coerceIn(0f, overswipeMax)
            val taken = overswipe - before
            val rest = delta - taken
            return taken + if (rest < 0f && overswipe == 0f) dragDrawerBy(rest, 0f) else 0f
        }
        if (hasContent == false) return 0f
        drawerAnim?.cancel()
        dragAxis = DragAxis.Drawer
        val before = drawerOffset
        drawerOffset = (drawerOffset + delta).coerceIn(0f, drawerWidth)
        return drawerOffset - before
    }

    /**
     * Follow a finger dragging inside the Panels pane (e.g. dragging right to close it).
     * Returns consumed screen-space horizontal delta.
     */
    fun dragPanelsBy(delta: Float): Float {
        if (delta == 0f || !canOpenPanels) return 0f
        panelsAnim?.cancel()
        dragAxis = DragAxis.Panels
        val before = panelsOffset
        panelsOffset = (panelsOffset - delta).coerceIn(0f, panelsWidth)
        return before - panelsOffset
    }

    /** Stop any running animation without locking a drag axis. */
    fun stop() {
        drawerAnim?.cancel()
        panelsAnim?.cancel()
    }

    /** Release a drag at `velocity` px/s (positive: right, negative: left). */
    fun settle(velocity: Float, flingPx: Float) {
        val axis = when {
            dragAxis != DragAxis.None -> dragAxis
            drawerOffset > 0f && drawerOffset < drawerWidth -> DragAxis.Drawer
            panelsOffset > 0f && panelsOffset < panelsWidth -> DragAxis.Panels
            drawerOffset > 0f -> DragAxis.Drawer
            panelsOffset > 0f -> DragAxis.Panels
            else -> DragAxis.None
        }
        dragAxis = DragAxis.None
        dragFromOpenDrawer = false
        overswipe = 0f
        when (axis) {
            DragAxis.Drawer -> {
                val targetOpen = when {
                    velocity > flingPx -> true
                    velocity < -flingPx -> false
                    else -> drawerOffset > drawerWidth / 2f
                }
                animateDrawer(targetOpen, velocity)
            }
            DragAxis.Panels -> {
                val targetOpen = when {
                    !canOpenPanels -> false
                    velocity < -flingPx -> true
                    velocity > flingPx -> false
                    else -> panelsOffset > panelsWidth / 2f
                }
                // Screen-space left velocity (< 0) increases panelsOffset (> 0).
                animatePanels(targetOpen, -velocity)
            }
            DragAxis.None -> Unit
        }
    }

    /** Open or close the left drawer. */
    fun animateDrawer(toOpen: Boolean, velocity: Float = 0f) {
        if (!toOpen && hasContent == false) return
        if (toOpen && drawerWidth <= 0f) return
        if (toOpen && !canDockBoth && (panelsOpen || panelsOffset > 0f)) {
            animatePanels(false)
        }
        drawerOpen = toOpen
        drawerAnim?.cancel()
        val target = if (toOpen) drawerWidth else 0f
        if (drawerOffset == target) return
        drawerAnim = scope.launch {
            animate(drawerOffset, target, velocity, spring(dampingRatio = 1f, stiffness = 600f)) { value, _ ->
                drawerOffset = value
            }
        }
    }

    /** Toggle the left drawer. */
    fun toggleDrawer() = animateDrawer(!drawerOpen)

    /** Open or close the right Panels pane. */
    fun animatePanels(toOpen: Boolean, velocity: Float = 0f) {
        val allowed = toOpen && canOpenPanels
        if (allowed && !canDockBoth && (drawerOpen || drawerOffset > 0f)) {
            animateDrawer(false)
        }
        panelsOpen = allowed
        panelsAnim?.cancel()
        val target = if (allowed) panelsWidth else 0f
        if (panelsOffset == target) return
        panelsAnim = scope.launch {
            animate(panelsOffset, target, velocity, spring(dampingRatio = 1f, stiffness = 600f)) { value, _ ->
                panelsOffset = value
            }
        }
    }

    /** Toggle the right Panels pane. */
    fun togglePanels() = animatePanels(!panelsOpen)

    companion object {
        fun saver(scope: CoroutineScope) = listSaver<PaneState, Boolean>(
            save = { listOf(it.drawerOpen, it.panelsOpen) },
            restore = { saved ->
                PaneState(
                    initiallyDrawerOpen = saved.getOrElse(0) { true },
                    initiallyPanelsOpen = saved.getOrElse(1) { false },
                    scope = scope,
                )
            },
        )
    }
}

@Composable
fun rememberPaneState(initiallyOpen: Boolean): PaneState {
    val scope = rememberCoroutineScope()
    return rememberSaveable(saver = PaneState.saver(scope)) {
        PaneState(initiallyDrawerOpen = initiallyOpen, scope = scope)
    }
}

/** Responsive width for the docked left drawer (Project Hub) on Fold inner screens / tablets. */
internal fun dockedDrawerWidth(totalWidth: Dp): Dp =
    (totalWidth * DOCKED_DRAWER_FRACTION).coerceIn(MIN_DOCKED_DRAWER, MAX_DOCKED_DRAWER)

/** Responsive width for the docked Panels pane on Fold inner screens / tablets. */
internal fun dockedPanelsWidth(totalWidth: Dp): Dp =
    (totalWidth * DOCKED_PANELS_FRACTION).coerceIn(MIN_DOCKED_PANELS, MAX_DOCKED_PANELS)

/**
 * How wide the drawer is beside an open foreground: all but a peeking strip,
 * up to [MAX_DRAWER] on phones and [MAX_WIDE_DRAWER] on Fold inner screens and tablets.
 */
internal fun drawerWidthFor(totalWidth: Dp): Dp {
    val cap = if (isSideBySideWidth(totalWidth)) MAX_WIDE_DRAWER else MAX_DRAWER
    return min((totalWidth - PEEK).coerceAtLeast(0.dp), cap)
}

/** Whether [totalWidth] has room to dock sidebars beside the conversation without a scrim. */
internal fun isSideBySideWidth(totalWidth: Dp): Boolean = totalWidth >= SIDE_BY_SIDE_MIN_WIDTH

/** Whether [totalWidth] has room to dock both the left Project Hub and right Panels at once. */
internal fun isThreePaneWidth(totalWidth: Dp): Boolean = totalWidth >= THREE_PANE_MIN_WIDTH

/**
 * Three-pane conversation shell:
 * - On compact screens (`< 660 dp`): dragging right reveals [drawer] underneath
 *   on the left; dragging left (when [canOpenPanels]) slides [panels] full-page
 *   in from the right over the conversation.
 * - On wide / Fold inner screens (`>= 660 dp`): both [drawer] (left) and [panels]
 *   (right) dock side-by-side beside the conversation with no scrim (mutually
 *   exclusive below `1200 dp`, both allowed on wide tablets `>= 1200 dp`).
 *
 * Horizontal scrollers inside the conversation and panels scroll first; once
 * one hits its boundary, continuing the drag moves the pane smoothly.
 */
@Composable
fun SlidingPane(
    state: PaneState,
    /** Back opens the drawer (there's a conversation to go back from). */
    backOpensDrawer: Boolean,
    /** Whether a thread is open so the right-hand Panels pane can be shown. */
    canOpenPanels: Boolean = false,
    /** Whether there's a drawer at all. */
    hasDrawer: Boolean = true,
    /** Whether there's a foreground at all; without one [drawer] fills the screen. */
    hasContent: Boolean = true,
    /**
     * Draw [drawer] at full screen width even when [hasContent] is true, sliding
     * the foreground completely off the right edge instead of leaving a peeking
     * strip. Keeps the drawer (e.g. the Project Hub and its floating bottom bar)
     * rock-solid across tabs without resizing.
     */
    fullWidthDrawer: Boolean = false,
    /** Whether Android system Back should close Panels or open Drawer in this pane. */
    handleBack: Boolean = true,
    /** What tapping the foreground's peeking edge does, for the screen reader. */
    showContentLabel: String? = null,
    /** What a swipe right on the fully shown drawer pulls out from the left. `null`: nothing. */
    pastDrawer: PastDrawer? = null,
    drawer: @Composable () -> Unit = {},
    panels: @Composable () -> Unit = {},
    content: @Composable () -> Unit,
) {
    val colors = HalTheme.colors
    val density = LocalDensity.current
    val flingPx = with(density) { FLING_SPEED.toPx() }
    val past by rememberUpdatedState(pastDrawer)
    val focusManager = LocalFocusManager.current
    val keyboard = LocalSoftwareKeyboardController.current

    // Read coarse visibility flags only so dragging doesn't recompose.
    val drawerRevealed by remember(state) { derivedStateOf { state.drawerOffset > 0f || state.drawerOpen } }
    val drawerFullyOpen by remember(state) {
        derivedStateOf { state.drawerWidth > 0f && state.drawerOffset >= state.drawerWidth }
    }
    val drawerClosed by remember(state) { derivedStateOf { state.drawerOffset == 0f && !state.drawerOpen } }
    val panelsRevealed by remember(state) { derivedStateOf { state.panelsOffset > 0f || state.panelsOpen } }
    val panelsClosed by remember(state) { derivedStateOf { state.panelsOffset == 0f && !state.panelsOpen } }
    val overlayRevealed by remember(state) {
        derivedStateOf {
            !state.sideBySide && (drawerRevealed || panelsRevealed)
        }
    }
    var drawerHasFocus by remember { mutableStateOf(false) }
    var panelsHasFocus by remember { mutableStateOf(false) }

    LaunchedEffect(overlayRevealed) {
        if (overlayRevealed) {
            focusManager.clearFocus()
            keyboard?.hide()
        }
    }
    LaunchedEffect(state.sideBySide, drawerClosed) {
        if (state.sideBySide && drawerClosed && drawerHasFocus) {
            focusManager.clearFocus()
            keyboard?.hide()
        }
    }
    LaunchedEffect(state.sideBySide, panelsClosed) {
        if (state.sideBySide && panelsClosed && panelsHasFocus) {
            focusManager.clearFocus()
            keyboard?.hide()
        }
    }

    // Preserve Project Hub state (scroll position, search, mounted panels) when
    // moving between full-screen, docked left pane, and compact underlay.
    val currentDrawer by rememberUpdatedState(drawer)
    val drawerSlot = remember { movableContentOf { currentDrawer() } }

    // Back priority: in compact mode, close Panels first; otherwise Back opens the Drawer.
    BackHandler(enabled = handleBack && !state.sideBySide && state.panelsOpen) {
        state.animatePanels(false)
    }
    BackHandler(enabled = handleBack && hasContent && backOpensDrawer && !state.drawerOpen && (state.sideBySide || !state.panelsOpen)) {
        state.animateDrawer(true)
    }

    // Nested scroll inside the drawer (Project Hub): horizontal scrollers
    // (filter chips, diffs, tables) consume first; leftover drag right pulls
    // the enclosing Projects page, and leftover drag left pulls an open thread back.
    val drawerNested = remember(state, flingPx) {
        object : NestedScrollConnection {
            override fun onPreScroll(available: Offset, source: NestedScrollSource): Offset {
                if (source != NestedScrollSource.UserInput || available.x == 0f) return Offset.Zero
                val pull = past
                if (pull != null && (state.overswipe > 0f || pull.pulling)) {
                    val consumed = state.dragPastDrawer(available.x, pull.width)
                    pull.pull(state.overswipe)
                    return Offset(consumed, 0f)
                }
                if (state.drawerOffset > 0f && state.drawerOffset < state.drawerWidth) {
                    return Offset(state.dragDrawerBy(available.x), 0f)
                }
                return Offset.Zero
            }

            override fun onPostScroll(consumed: Offset, available: Offset, source: NestedScrollSource): Offset {
                if (source != NestedScrollSource.UserInput || available.x == 0f) return Offset.Zero
                val pull = past
                if (available.x > 0f && pull != null && state.drawerOffset >= state.drawerWidth) {
                    val taken = state.dragPastDrawer(available.x, pull.width)
                    if (taken != 0f) {
                        pull.pull(state.overswipe)
                        return Offset(taken, 0f)
                    }
                }
                if (available.x < 0f && state.hasContent == true && state.overswipe == 0f && state.drawerOffset > 0f) {
                    return Offset(state.dragDrawerBy(available.x), 0f)
                }
                return Offset.Zero
            }

            override suspend fun onPreFling(available: Velocity): Velocity {
                val pull = past
                if (pull != null && (state.overswipe > 0f || pull.pulling)) {
                    val pulled = state.overswipe > 0f
                    state.clearOverswipe()
                    pull.release(if (pulled) available.x else 0f)
                    return Velocity(available.x, 0f)
                }
                val active = state.dragAxis != DragAxis.None ||
                    (state.drawerOffset > 0f && state.drawerOffset < state.drawerWidth)
                if (active) {
                    state.settle(available.x, flingPx)
                    return Velocity(available.x, 0f)
                }
                return Velocity.Zero
            }
        }
    }

    // Nested scroll inside the conversation: horizontal scrollers (code blocks,
    // tables, thumbnails) consume first; leftover right opens Drawer (or pulls
    // pastDrawer directly when there is no drawer) and leftover left opens Panels.
    val contentNested = remember(state, flingPx) {
        object : NestedScrollConnection {
            override fun onPreScroll(available: Offset, source: NestedScrollSource): Offset {
                if (source != NestedScrollSource.UserInput || available.x == 0f) return Offset.Zero
                val pull = past
                if (pull != null && state.drawerWidth == 0f && (state.overswipe > 0f || pull.pulling)) {
                    val consumed = state.dragPastDrawer(available.x, pull.width)
                    pull.pull(state.overswipe)
                    return Offset(consumed, 0f)
                }
                val slidingDrawer = state.drawerOffset > 0f &&
                    (!state.sideBySide || state.drawerOffset < state.drawerWidth)
                val slidingPanels = state.panelsOffset > 0f &&
                    (!state.sideBySide || state.panelsOffset < state.panelsWidth)
                if (!slidingDrawer && !slidingPanels) return Offset.Zero
                return Offset(state.dragBy(available.x), 0f)
            }

            override fun onPostScroll(consumed: Offset, available: Offset, source: NestedScrollSource): Offset {
                if (source != NestedScrollSource.UserInput || available.x == 0f) return Offset.Zero
                if (available.x > 0f) {
                    val pull = past
                    if (pull != null && state.drawerWidth == 0f && (state.sideBySide || state.panelsOffset == 0f)) {
                        val taken = state.dragPastDrawer(available.x, pull.width)
                        if (taken != 0f) {
                            pull.pull(state.overswipe)
                            return Offset(taken, 0f)
                        }
                    }
                    if (!state.sideBySide || state.drawerOffset < state.drawerWidth) {
                        return Offset(state.dragBy(available.x), 0f)
                    }
                    return Offset.Zero
                }
                if (available.x < 0f && state.canOpenPanels && (!state.sideBySide || !state.panelsOpen)) {
                    return Offset(state.dragBy(available.x), 0f)
                }
                if (available.x < 0f && state.sideBySide && !state.canOpenPanels && state.drawerOffset > 0f) {
                    return Offset(state.dragBy(available.x), 0f)
                }
                return Offset.Zero
            }

            override suspend fun onPreFling(available: Velocity): Velocity {
                val pull = past
                if (pull != null && state.drawerWidth == 0f && (state.overswipe > 0f || pull.pulling)) {
                    val pulled = state.overswipe > 0f
                    state.clearOverswipe()
                    pull.release(if (pulled) available.x else 0f)
                    return Velocity(available.x, 0f)
                }
                val active = state.dragAxis != DragAxis.None ||
                    (state.drawerOffset > 0f && state.drawerOffset < state.drawerWidth) ||
                    (state.panelsOffset > 0f && state.panelsOffset < state.panelsWidth)
                if (!active) return Velocity.Zero
                state.settle(available.x, flingPx)
                return Velocity(available.x, 0f)
            }
        }
    }

    // Nested scroll inside the Panels pane: horizontal scrollers (tabs, code blocks
    // in descriptions) scroll first; leftover drag right closes the Panels pane.
    val panelsNested = remember(state, flingPx) {
        object : NestedScrollConnection {
            override fun onPreScroll(available: Offset, source: NestedScrollSource): Offset {
                if (source != NestedScrollSource.UserInput || available.x == 0f) return Offset.Zero
                if (state.panelsOffset <= 0f || state.panelsOffset >= state.panelsWidth) return Offset.Zero
                return Offset(state.dragPanelsBy(available.x), 0f)
            }

            override fun onPostScroll(consumed: Offset, available: Offset, source: NestedScrollSource): Offset {
                if (source != NestedScrollSource.UserInput || available.x <= 0f) return Offset.Zero
                if (state.panelsOffset <= 0f) return Offset.Zero
                return Offset(state.dragPanelsBy(available.x), 0f)
            }

            override suspend fun onPreFling(available: Velocity): Velocity {
                if (state.panelsOffset <= 0f || state.panelsOffset >= state.panelsWidth) return Velocity.Zero
                state.settle(available.x, flingPx)
                return Velocity(available.x, 0f)
            }
        }
    }

    val rootDragState = rememberDraggableState { delta ->
        val pull = past
        state.dragBy(delta, pull?.width ?: 0f)
        if (pull != null && (state.overswipe > 0f || pull.pulling)) pull.pull(state.overswipe)
    }
    val dockedDrawerDragState = rememberDraggableState { delta ->
        val pull = past
        state.dragDrawerBy(delta, pull?.width ?: 0f)
        if (pull != null && (state.overswipe > 0f || pull.pulling)) pull.pull(state.overswipe)
    }
    val panelsDragState = rememberDraggableState { state.dragPanelsBy(it) }

    BoxWithConstraints(
        Modifier
            .fillMaxSize()
            .background(colors.sidebarBg)
            .draggable(
                state = rootDragState,
                orientation = Orientation.Horizontal,
                enabled = hasContent || pastDrawer != null,
                onDragStarted = {
                    // On wide screens with a docked drawer, dragging on the conversation itself
                    // toggles the docked sidebars rather than pulling Projects; dragging on the
                    // docked drawer uses `dockedDrawerDragState` (which does pull Projects).
                    state.beginDrag(allowPastDrawer = !state.sideBySide || !hasContent || state.drawerWidth == 0f)
                },
                onDragStopped = { velocity ->
                    // Still pulled out: the drawer stays put and the sheet takes the fling.
                    val pulled = state.overswipe > 0f
                    state.settle(if (pulled) 0f else velocity, flingPx)
                    past?.takeIf { it.pulling }?.release(if (pulled) velocity else 0f)
                },
            ),
    ) {
        val sideBySide = isSideBySideWidth(maxWidth)
        val canDockBoth = isThreePaneWidth(maxWidth)
        val dockDrawer = sideBySide && hasContent && hasDrawer
        val drawerWidth = when {
            !hasDrawer -> 0.dp
            dockDrawer -> dockedDrawerWidth(maxWidth)
            fullWidthDrawer || !hasContent -> maxWidth
            else -> drawerWidthFor(maxWidth)
        }
        val panelsWidth = if (sideBySide) {
            dockedPanelsWidth(maxWidth)
        } else {
            maxWidth
        }
        val drawerPx = with(density) { drawerWidth.toPx() }
        val panelsPx = with(density) { panelsWidth.toPx() }
        val fullPx = with(density) { maxWidth.toPx() }
        SideEffect {
            state.setGeometry(drawerPx, panelsPx, sideBySide, canOpenPanels && hasContent, hasContent, fullPx, canDockBoth)
        }

        // Compact mode (or wide with no conversation open): drawer fills the base layer.
        if (hasDrawer && !dockDrawer) {
            Box(
                Modifier
                    .width(drawerWidth)
                    .fillMaxHeight()
                    .nestedScroll(drawerNested)
                    .drawWithContent { if (!drawerClosed) drawContent() }
                    .then(if (drawerClosed) Hidden else Modifier),
            ) {
                CompositionLocalProvider(LocalSurfaceVisible provides (LocalSurfaceVisible.current && !drawerClosed)) {
                    drawerSlot()
                }
            }
        }

        if (!hasContent) return@BoxWithConstraints

        val closeDrawerLabel = showContentLabel ?: stringResource(R.string.action_close_drawer)

        // Foreground sheet: on compact, conversation sliding over the drawer;
        // on wide/Fold, docked left Hub + conversation + docked right Panels in one Row.
        Box(
            Modifier
                .fillMaxSize()
                .offset { IntOffset(if (dockDrawer) 0 else state.drawerOffset.roundToInt(), 0) }
                .drawBehind {
                    if (dockDrawer) return@drawBehind
                    val edge = EDGE.toPx()
                    // Soft edge shadow where the conversation meets the left drawer.
                    val leftShade = 0.28f * (state.drawerFraction * 4f).coerceAtMost(1f)
                    if (leftShade > 0f) {
                        drawRect(
                            Brush.horizontalGradient(
                                listOf(Color.Transparent, Color.Black.copy(alpha = leftShade)),
                                startX = -edge,
                                endX = 0f,
                            ),
                            topLeft = Offset(-edge, 0f),
                            size = Size(edge, size.height),
                        )
                    }
                },
        ) {
            Row(Modifier.fillMaxSize()) {
                // Expanded / Fold mode: Project Hub docks on the left beside the conversation.
                if (dockDrawer) {
                    // Kept composed at 0 visible width when collapsed so scroll/search/panels stay live.
                    Box(
                        Modifier
                            .fillMaxHeight()
                            .layout { measurable, constraints ->
                                val visibleWidth = state.drawerOffset.roundToInt().coerceIn(0, constraints.maxWidth)
                                val fullDrawerPx = drawerWidth.roundToPx().coerceAtLeast(0)
                                val p = measurable.measure(
                                    constraints.copy(minWidth = fullDrawerPx, maxWidth = fullDrawerPx),
                                )
                                layout(visibleWidth, p.height) {
                                    if (visibleWidth > 0) p.placeRelative(visibleWidth - fullDrawerPx, 0)
                                }
                            }
                            .clipToBounds()
                            .onFocusChanged { drawerHasFocus = it.hasFocus }
                            .nestedScroll(drawerNested)
                            .draggable(
                                state = dockedDrawerDragState,
                                orientation = Orientation.Horizontal,
                                onDragStarted = { state.beginDrag() },
                                onDragStopped = { velocity ->
                                    val pulled = state.overswipe > 0f
                                    state.settle(if (pulled) 0f else velocity, flingPx)
                                    past?.takeIf { it.pulling }?.release(if (pulled) velocity else 0f)
                                },
                            )
                            .then(if (drawerClosed) Hidden else Modifier),
                    ) {
                        CompositionLocalProvider(LocalSurfaceVisible provides (LocalSurfaceVisible.current && !drawerClosed)) {
                            drawerSlot()
                        }
                    }
                    if (drawerRevealed) {
                        Box(
                            Modifier
                                .width(1.dp)
                                .fillMaxHeight()
                                .background(colors.border),
                        )
                    }
                }

                Box(
                    Modifier
                        .weight(1f)
                        .fillMaxHeight()
                        .nestedScroll(contentNested)
                        .then(if (overlayRevealed) Hidden else Modifier),
                ) {
                    CompositionLocalProvider(LocalSurfaceVisible provides (LocalSurfaceVisible.current && !overlayRevealed)) {
                        content()
                    }
                }

                // Expanded / Fold mode: Panels pane docks beside the conversation with no scrim.
                if (sideBySide && canOpenPanels && panelsRevealed) {
                    Box(
                        Modifier
                            .width(1.dp)
                            .fillMaxHeight()
                            .background(colors.border),
                    )
                    // Reveal animated width in the layout phase (no recomposition per frame,
                    // and inner panel measures at fixed `panelsWidth` so it never spams resize).
                    Box(
                        Modifier
                            .fillMaxHeight()
                            .layout { measurable, constraints ->
                                val visibleWidth = state.panelsOffset.roundToInt().coerceIn(0, constraints.maxWidth)
                                val fullPx = panelsWidth.roundToPx().coerceAtLeast(0)
                                val p = measurable.measure(
                                    constraints.copy(minWidth = fullPx, maxWidth = fullPx),
                                )
                                layout(visibleWidth, p.height) {
                                    p.placeRelative(0, 0)
                                }
                            }
                            .clipToBounds()
                            .onFocusChanged { panelsHasFocus = it.hasFocus }
                            .nestedScroll(panelsNested)
                            .draggable(
                                state = panelsDragState,
                                orientation = Orientation.Horizontal,
                                onDragStarted = { state.beginDrag(DragAxis.Panels) },
                                onDragStopped = { velocity -> state.settle(velocity, flingPx) },
                            ),
                    ) {
                        panels()
                    }
                }
            }

            // Visual depth dimming while full-page Panels slides over the conversation on compact.
            if (!sideBySide && canOpenPanels && panelsRevealed && !drawerRevealed) {
                Box(
                    Modifier
                        .fillMaxSize()
                        .drawBehind { drawRect(Color.Black.copy(alpha = 0.28f * state.panelsFraction)) },
                )
            }

            // On compact when the drawer isn't full-width and is revealed, tapping the peeking conversation closes it.
            if (!sideBySide && drawerRevealed && !(fullWidthDrawer && drawerFullyOpen)) {
                Box(
                    Modifier
                        .fillMaxSize()
                        .drawBehind { drawRect(Color.Black.copy(alpha = SCRIM * state.drawerFraction)) }
                        .clickable(
                            interactionSource = remember { MutableInteractionSource() },
                            indication = null,
                            onClick = { state.animateDrawer(false) },
                        )
                        .clearAndSetSemantics {
                            contentDescription = closeDrawerLabel
                            role = Role.Button
                            onClick {
                                state.animateDrawer(false)
                                true
                            }
                        },
                )
            }
        }

        // Compact mode: Panels slides in full-page from the right OVER the conversation.
        if (!sideBySide && canOpenPanels && panelsRevealed) {
            Box(
                Modifier
                    .fillMaxSize()
                    .offset { IntOffset((state.panelsWidth - state.panelsOffset).roundToInt(), 0) }
                    .drawBehind {
                        val edge = EDGE.toPx()
                        val shade = 0.28f * (state.panelsFraction * 4f).coerceAtMost(1f)
                        if (shade > 0f && state.panelsOffset < state.panelsWidth) {
                            drawRect(
                                Brush.horizontalGradient(
                                    listOf(Color.Transparent, Color.Black.copy(alpha = shade)),
                                    startX = -edge,
                                    endX = 0f,
                                ),
                                topLeft = Offset(-edge, 0f),
                                size = Size(edge, size.height),
                            )
                        }
                    }
                    .nestedScroll(panelsNested)
                    .draggable(
                        state = panelsDragState,
                        orientation = Orientation.Horizontal,
                        onDragStarted = { state.beginDrag(DragAxis.Panels) },
                        onDragStopped = { velocity -> state.settle(velocity, flingPx) },
                    ),
            ) {
                panels()
            }
        }
    }
}

/** The side out of sight: focus can't move into it, and it has no semantics. */
internal val Hidden = Modifier
    .focusProperties { onEnter = { cancelFocusChange() } }
    .focusGroup()
    .clearAndSetSemantics {}

/**
 * Collect [this] only while [visible] is true and the lifecycle is at least STARTED.
 * While [visible] is false, the last collected snapshot is held without collecting
 * upstream emissions so occluded surfaces do not recompose; the moment [visible]
 * becomes true again, collection resumes and catches up immediately.
 */
@Composable
internal fun <T> Flow<T>.collectAsStateWhileVisible(
    initialValue: T,
    visible: Boolean = LocalSurfaceVisible.current,
): State<T> {
    val state = remember(this) { mutableStateOf(initialValue) }
    val lifecycleOwner = LocalLifecycleOwner.current
    LaunchedEffect(this, visible, lifecycleOwner) {
        if (!visible) return@LaunchedEffect
        lifecycleOwner.lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            collect { state.value = it }
        }
    }
    return state
}

/** [StateFlow] overload of [collectAsStateWhileVisible] seeded with [StateFlow.value]. */
@Composable
internal fun <T> StateFlow<T>.collectAsStateWhileVisible(
    visible: Boolean = LocalSurfaceVisible.current,
): State<T> {
    val initial = remember(this) { value }
    val held = (this as Flow<T>).collectAsStateWhileVisible(initial, visible)
    return remember(this, visible, held) {
        object : State<T> {
            override val value: T
                get() {
                    val snap = held.value
                    return if (visible) this@collectAsStateWhileVisible.value else snap
                }
        }
    }
}

/** How much of the conversation shows beside an open overlay drawer. */
private val PEEK = 52.dp
private val MAX_DRAWER = 440.dp
private val MAX_WIDE_DRAWER = 520.dp
private val SIDE_BY_SIDE_MIN_WIDTH = 660.dp
private val THREE_PANE_MIN_WIDTH = 1200.dp
private const val DOCKED_DRAWER_FRACTION = 0.42f
private val MIN_DOCKED_DRAWER = 300.dp
private val MAX_DOCKED_DRAWER = 380.dp
private const val DOCKED_PANELS_FRACTION = 0.44f
private val MIN_DOCKED_PANELS = 300.dp
private val MAX_DOCKED_PANELS = 420.dp
private val EDGE = 14.dp
private val FLING_SPEED = 400.dp
private const val SCRIM = 0.45f
