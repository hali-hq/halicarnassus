package com.halicarnassus.android.ui

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Machine
import com.halicarnassus.android.data.MountedViewState
import com.halicarnassus.core.UiKind
import kotlinx.coroutines.flow.StateFlow
import kotlin.math.roundToInt

/**
 * Tracks the last size sent to the Mac for a mounted [UiKind.Slot] so the
 * initial `LaunchedEffect` right after `mountSlot` skips a redundant `resizeView`.
 */
internal class SlotResizeTracker {
    private var hasMounted = false
    private var lastWidthDp = 0f
    private var lastHeightDp = 0f

    fun onMounted(widthDp: Float, heightDp: Float) {
        hasMounted = true
        lastWidthDp = widthDp
        lastHeightDp = heightDp
    }

    fun shouldResize(widthDp: Float, heightDp: Float): Boolean {
        if (hasMounted && lastWidthDp == widthDp && lastHeightDp == heightDp) return false
        hasMounted = true
        lastWidthDp = widthDp
        lastHeightDp = heightDp
        return true
    }

    fun onDisposed() {
        hasMounted = false
        lastWidthDp = 0f
        lastHeightDp = 0f
    }
}

/**
 * A panel another panel mounts (`UiKind.Slot`): a view of its own on the Mac,
 * mounted for [parentView]'s slot once this box has a width, and drawn inside
 * it. Its size comes from the box's constraints, not from what it draws: the
 * box's width, and its height unless [UiKind.Slot.fit] or the height is
 * unbounded (a slot in a scrolling column), where it's as tall as it draws
 * (height 0). Its taps go to its own view. It's unmounted when the slot leaves
 * the tree or shows something else, and the core drops it with its parent.
 */
@Composable
internal fun PluginSlotNode(
    parentView: ULong,
    kind: UiKind.Slot,
    machine: Machine,
    modifier: Modifier,
    onExpandVector: ((SceneData) -> Unit)?,
) {
    val density = LocalDensity.current
    // Only for a box of unbounded width (in a sideways scroller): what it measured.
    var measuredWidthDp by remember { mutableFloatStateOf(0f) }
    var handle by remember { mutableStateOf<ULong?>(null) }
    var flow by remember { mutableStateOf<StateFlow<MountedViewState>?>(null) }

    BoxWithConstraints(
        modifier.onSizeChanged { size ->
            if (size.width > 0) measuredWidthDp = (size.width / density.density).roundToInt().toFloat()
        },
    ) {
        val fit = kind.fit || !constraints.hasBoundedHeight
        // Whole dp, so sub-pixel jitter doesn't resize the view on the Mac.
        val widthDp = if (constraints.hasBoundedWidth) maxWidth.value.roundToInt().toFloat() else measuredWidthDp
        val heightDp = if (fit) 0f else maxHeight.value.roundToInt().toFloat()

        val ready = widthDp > 0f
        val resizeTracker = remember(machine, parentView, kind.id, kind.show, kind.props) {
            SlotResizeTracker()
        }
        DisposableEffect(machine, parentView, kind.id, kind.show, kind.props, ready) {
            if (ready) {
                machine.mountSlot(parentView, kind.id, kind.show, kind.props, widthDp, heightDp)?.let {
                    resizeTracker.onMounted(widthDp, heightDp)
                    handle = it.first
                    flow = it.second
                }
            }
            onDispose {
                handle?.let(machine::unmountView)
                handle = null
                flow = null
                resizeTracker.onDisposed()
            }
        }
        LaunchedEffect(handle, widthDp, heightDp) {
            val h = handle ?: return@LaunchedEffect
            if (resizeTracker.shouldResize(widthDp, heightDp)) {
                machine.resizeView(h, widthDp, heightDp)
            }
        }

        val state = flow?.collectAsStateWithLifecycle()?.value ?: MountedViewState.Loading
        val fill = if (fit) Modifier.fillMaxWidth() else Modifier.fillMaxSize()
        when (state) {
            is MountedViewState.Ready -> PluginViewTree(
                tree = state.tree,
                machine = machine,
                modifier = fill,
                onExpandVector = onExpandVector,
            )
            is MountedViewState.Gone -> if (state.waiting) {
                SlotLoading(fill)
            } else {
                Text(
                    text = stringResource(R.string.plugin_slot_gone, state.reason),
                    style = MaterialTheme.typography.labelSmall,
                    color = HalTheme.colors.textFaint,
                    modifier = Modifier.padding(vertical = 6.dp),
                )
            }
            MountedViewState.Loading -> SlotLoading(fill)
        }
    }
}

@Composable
private fun SlotLoading(fill: Modifier) {
    Box(fill.height(48.dp), contentAlignment = Alignment.Center) {
        PulsingDot(size = 8.dp)
    }
}
