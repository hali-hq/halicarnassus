package com.halicarnassus.android.ui

import androidx.activity.compose.BackHandler
import androidx.compose.animation.core.animate
import androidx.compose.animation.core.spring
import androidx.compose.foundation.background
import androidx.compose.foundation.focusGroup
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.Saver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.focus.focusProperties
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
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.Velocity
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.min
import com.halicarnassus.android.R
import kotlin.math.roundToInt
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

/**
 * Where the conversation pane is: over the drawer (closed, offset 0) or
 * slid right to show it (open, offset [width]), or anywhere between while a
 * finger drags it. Only [open] is saved: the offset follows from it.
 */
@Stable
class PaneState internal constructor(initiallyOpen: Boolean, private val scope: CoroutineScope) {
    /** How far right the pane is, in px. Read it in layout or draw, not composition. */
    var offset by mutableFloatStateOf(0f)
        private set

    /** The offset when open: the drawer's width. */
    private var width by mutableFloatStateOf(0f)

    /** Open, or going there. */
    var open by mutableStateOf(initiallyOpen)
        private set

    private var animation: Job? = null

    /** 0 closed, 1 open. */
    val fraction: Float get() = if (width > 0f) (offset / width).coerceIn(0f, 1f) else if (open) 1f else 0f

    /** The drawer's width changed (rotation, a fold): stop any slide and sit where it was going. */
    internal fun setWidth(px: Float) {
        val clamped = px.coerceAtLeast(0f)
        if (clamped == width) return
        animation?.cancel()
        width = clamped
        offset = if (open) clamped else 0f
    }

    /** Follow a finger: `delta` px right (negative: left). Returns how much it moved. */
    fun dragBy(delta: Float): Float {
        animation?.cancel()
        val before = offset
        offset = (offset + delta).coerceIn(0f, width)
        return offset - before
    }

    fun stop() {
        animation?.cancel()
    }

    /** Let go at `velocity` px/s: a fling goes its way, else to the nearer side. */
    fun settle(velocity: Float, flingPx: Float) {
        animateTo(
            when {
                velocity > flingPx -> true
                velocity < -flingPx -> false
                else -> offset > width / 2
            },
            velocity,
        )
    }

    fun animateTo(toOpen: Boolean, velocity: Float = 0f) {
        open = toOpen
        animation?.cancel()
        val target = if (toOpen) width else 0f
        if (offset == target) return
        animation = scope.launch {
            animate(offset, target, velocity, spring(dampingRatio = 1f, stiffness = 600f)) { value, _ ->
                offset = value
            }
        }
    }

    companion object {
        fun saver(scope: CoroutineScope) = Saver<PaneState, Boolean>(
            save = { it.open },
            restore = { PaneState(it, scope) },
        )
    }
}

@Composable
fun rememberPaneState(initiallyOpen: Boolean): PaneState {
    val scope = rememberCoroutineScope()
    return rememberSaveable(saver = PaneState.saver(scope)) { PaneState(initiallyOpen, scope) }
}

/**
 * The conversation as a pane over the drawer, as in chat apps: drag it right
 * anywhere (or tap the menu) to slide it away and show the drawer, drag it
 * back or tap its edge to return. Horizontal scrollers inside it (code,
 * tables, thumbnails) scroll first; once one is at its start, dragging on
 * moves the pane. Back from the conversation opens the drawer.
 */
@Composable
fun SlidingPane(
    state: PaneState,
    /** Back opens the drawer (there's a conversation to go back from). */
    backOpensDrawer: Boolean,
    drawer: @Composable () -> Unit,
    content: @Composable () -> Unit,
) {
    val colors = HalTheme.colors
    val density = LocalDensity.current
    val flingPx = with(density) { FLING_SPEED.toPx() }
    val focusManager = LocalFocusManager.current
    val keyboard = LocalSoftwareKeyboardController.current
    // Only whether it shows, so dragging doesn't recompose.
    val revealed by remember(state) { derivedStateOf { state.offset > 0f || state.open } }
    val closed by remember(state) { derivedStateOf { state.offset == 0f && !state.open } }
    LaunchedEffect(revealed) {
        if (revealed) {
            focusManager.clearFocus()
            keyboard?.hide()
        }
    }
    BackHandler(enabled = backOpensDrawer && !state.open) { state.animateTo(true) }
    // A horizontal scroller in the conversation hands on what it can't scroll:
    // dragging right past its start moves the pane, and so does what follows.
    val nested = remember(state, flingPx) {
        object : NestedScrollConnection {
            override fun onPreScroll(available: Offset, source: NestedScrollSource): Offset {
                if (source != NestedScrollSource.UserInput || available.x == 0f || state.offset == 0f) return Offset.Zero
                return Offset(state.dragBy(available.x), 0f)
            }

            override fun onPostScroll(consumed: Offset, available: Offset, source: NestedScrollSource): Offset {
                if (source != NestedScrollSource.UserInput || available.x <= 0f) return Offset.Zero
                return Offset(state.dragBy(available.x), 0f)
            }

            override suspend fun onPreFling(available: Velocity): Velocity {
                if (state.offset == 0f) return Velocity.Zero
                state.settle(available.x, flingPx)
                return Velocity(available.x, 0f)
            }
        }
    }
    val dragState = rememberDraggableState { state.dragBy(it) }
    BoxWithConstraints(
        Modifier
            .fillMaxSize()
            .background(colors.sidebarBg)
            .draggable(
                state = dragState,
                orientation = Orientation.Horizontal,
                onDragStarted = { state.stop() },
                onDragStopped = { velocity -> state.settle(velocity, flingPx) },
            ),
    ) {
        val drawerWidth = min((maxWidth - PEEK).coerceAtLeast(0.dp), MAX_DRAWER)
        val widthPx = with(density) { drawerWidth.toPx() }
        SideEffect { state.setWidth(widthPx) }
        Box(
            Modifier
                .width(drawerWidth)
                .fillMaxHeight()
                // Hidden under the conversation: not there for accessibility,
                // keyboard focus (or tests).
                .then(if (closed) Hidden else Modifier),
        ) { drawer() }
        val closeLabel = stringResource(R.string.action_close_drawer)
        Box(
            Modifier
                .fillMaxSize()
                .offset { IntOffset(state.offset.roundToInt(), 0) }
                .drawBehind {
                    // A soft edge where the pane meets the drawer.
                    val shade = 0.28f * (state.fraction * 4f).coerceAtMost(1f)
                    if (shade > 0f) {
                        val edge = EDGE.toPx()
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
                .nestedScroll(nested),
        ) {
            Box(
                Modifier
                    .fillMaxSize()
                    .then(if (revealed) Hidden else Modifier),
            ) { content() }
            if (revealed) {
                Box(
                    Modifier
                        .fillMaxSize()
                        .drawBehind { drawRect(Color.Black.copy(alpha = SCRIM * state.fraction)) }
                        .clickable(
                            interactionSource = remember { MutableInteractionSource() },
                            indication = null,
                        ) { state.animateTo(false) }
                        .clearAndSetSemantics {
                            contentDescription = closeLabel
                            role = Role.Button
                            onClick {
                                state.animateTo(false)
                                true
                            }
                        },
                )
            }
        }
    }
}

/** The side out of sight: focus can't move into it, and it has no semantics. */
private val Hidden = Modifier
    .focusProperties { onEnter = { cancelFocusChange() } }
    .focusGroup()
    .clearAndSetSemantics {}

/** How much of the conversation shows beside the open drawer. */
private val PEEK = 52.dp
private val MAX_DRAWER = 440.dp
private val EDGE = 14.dp
private val FLING_SPEED = 400.dp
private const val SCRIM = 0.45f
