package com.halicarnassus.android.ui

import android.view.HapticFeedbackConstants
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowColumn
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.sizeIn
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.DisableSelection
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.ripple
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshots.SnapshotStateMap
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.RectangleShape
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.layout
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.layout.positionInWindow
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.DialogWindowProvider
import androidx.compose.ui.window.Popup
import androidx.compose.ui.window.PopupProperties
import androidx.core.view.WindowCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import coil3.compose.AsyncImage
import com.halicarnassus.android.R
import com.halicarnassus.android.data.HalImage
import com.halicarnassus.android.data.Machine
import com.halicarnassus.android.data.MountedViewState
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.FenceMount
import com.halicarnassus.core.MdBlock
import com.halicarnassus.core.UiAlign
import com.halicarnassus.core.UiBackground
import com.halicarnassus.core.UiColor
import com.halicarnassus.core.UiDirection
import com.halicarnassus.core.UiFit
import com.halicarnassus.core.UiJustify
import com.halicarnassus.core.UiKind
import com.halicarnassus.core.UiLength
import com.halicarnassus.core.UiNode
import com.halicarnassus.core.UiPosition
import com.halicarnassus.core.UiRow
import com.halicarnassus.core.UiScene
import com.halicarnassus.core.UiScroll
import com.halicarnassus.core.UiSegment
import com.halicarnassus.core.UiShape
import com.halicarnassus.core.UiStyle
import com.halicarnassus.core.UiTextAlign
import com.halicarnassus.core.UiTree
import com.halicarnassus.core.UiWeight
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.flow.map
import kotlin.math.roundToInt

// ---------------------------------------------------------------------------
// Core UiScene -> Compose SceneData conversion

fun UiScene.toSceneData(): SceneData = SceneData(
    key = key,
    width = width,
    height = height,
    fit = when (fit) {
        UiFit.STRETCH -> SceneFit.Stretch
        UiFit.CONTAIN -> SceneFit.Contain
    },
    shapes = shapes.map { it.toSceneShape() },
)

private fun UiColor.toSceneColor(): SceneColor = when (this) {
    is UiColor.Rgba -> SceneColor.Fixed(rgba.rgbaToComposeColor())
    is UiColor.Current -> SceneColor.Current(alpha)
}

private fun com.halicarnassus.core.UiPaint.toScenePaint(): ScenePaint = ScenePaint(
    fill = fill?.toSceneColor(),
    stroke = stroke?.toSceneColor(),
    strokeWidth = strokeWidth,
    dashOn = dash?.on,
    dashOff = dash?.off,
)

private fun UiWeight.toSceneWeight(): SceneWeight = when (this) {
    UiWeight.LIGHT -> SceneWeight.Light
    UiWeight.NORMAL -> SceneWeight.Normal
    UiWeight.MEDIUM -> SceneWeight.Medium
    UiWeight.SEMIBOLD -> SceneWeight.Semibold
    UiWeight.BOLD -> SceneWeight.Bold
}

private fun UiTextAlign.toSceneAlign(): SceneAlign = when (this) {
    UiTextAlign.START -> SceneAlign.Start
    UiTextAlign.CENTER -> SceneAlign.Center
    UiTextAlign.END -> SceneAlign.End
}

private fun UiShape.toSceneShape(): SceneShape = when (this) {
    is UiShape.Path -> SceneShape.PathShape(
        startX = x,
        startY = y,
        segments = segments.map { seg ->
            when (seg) {
                is UiSegment.LineTo -> SceneSegment.LineTo(seg.x, seg.y)
                is UiSegment.CubicTo -> SceneSegment.CubicTo(seg.x1, seg.y1, seg.x2, seg.y2, seg.x, seg.y)
            }
        },
        closed = closed,
        arrow = arrow,
        paint = paint.toScenePaint(),
    )
    is UiShape.Rect -> SceneShape.RectShape(x, y, w, h, radius, paint.toScenePaint())
    is UiShape.Circle -> SceneShape.CircleShape(x, y, radius, paint.toScenePaint())
    is UiShape.Text -> SceneShape.TextShape(
        x = x,
        y = y,
        content = content,
        size = size,
        color = color.toSceneColor(),
        weight = weight.toSceneWeight(),
        mono = mono,
        align = align.toSceneAlign(),
    )
    is UiShape.Hotspot -> SceneShape.HotspotShape(x, y, w, h, radius, action, tooltip)
}

// ---------------------------------------------------------------------------
// Thread-scoped host & LRU cache for mounted fence blocks

/** An expanded vector scene currently shown in full-screen [VectorViewer]. */
data class ExpandedVector(
    val scene: SceneData,
    val title: String?,
    val copySource: String?,
    val onHotspotAction: ((String) -> Unit)? = null,
)

data class CachedFence(
    val tree: UiTree,
    val heightDp: Float,
)

/** A live mounted fence view owned by [FenceHost], surviving rotation and theme changes. */
private class LiveFence(
    val handle: ULong,
    val state: StateFlow<MountedViewState>,
    var widthDp: Float,
)

/**
 * Owns the mounted fence views, LRU height/tree cache, and full-screen
 * [VectorViewer] state for one open thread. Lives on [ThreadViewModel] so
 * rotation, Dark/Light theme changes, and `LazyColumn` scroll recycling keep
 * views live without unmount/remount flicker, while capping mounted views at
 * [MAX_LIVE_FENCES] (well under the Mac's 64-view limit) and unmounting all on
 * [dispose].
 */
@Stable
class FenceHost(val machine: Machine) {
    private val live = LinkedHashMap<String, LiveFence>(16, 0.75f, true)
    private val cache = LinkedHashMap<String, CachedFence>(32, 0.75f, true)

    var expanded by mutableStateOf<ExpandedVector?>(null)
        private set

    fun ensureMounted(
        key: String,
        show: String,
        props: String,
        widthDp: Float,
    ): StateFlow<MountedViewState>? {
        val existing = live[key]
        if (existing != null) {
            if (existing.widthDp != widthDp) {
                existing.widthDp = widthDp
                machine.resizeView(existing.handle, widthDp, 0f)
            }
            return existing.state
        }
        val mounted = machine.mountView(show, props, widthDp, 0f) ?: return null
        val entry = LiveFence(mounted.first, mounted.second, widthDp)
        live[key] = entry
        while (live.size > MAX_LIVE_FENCES) {
            val oldestKey = live.keys.firstOrNull() ?: break
            val oldest = live.remove(oldestKey) ?: break
            machine.unmountView(oldest.handle)
        }
        return entry.state
    }

    fun cached(key: String): CachedFence? = cache[key]

    fun putCache(key: String, tree: UiTree, heightDp: Float) {
        cache[key] = CachedFence(tree, heightDp)
        while (cache.size > MAX_CACHED_FENCES) {
            val oldest = cache.keys.firstOrNull() ?: break
            cache.remove(oldest)
        }
    }

    fun removeCache(key: String) {
        cache.remove(key)
    }

    fun openVector(
        scene: SceneData,
        title: String?,
        copySource: String?,
        onHotspotAction: ((String) -> Unit)? = null,
    ) {
        expanded = ExpandedVector(scene, title, copySource, onHotspotAction)
    }

    fun closeVector() {
        expanded = null
    }

    fun dispose() {
        live.values.forEach { machine.unmountView(it.handle) }
        live.clear()
        cache.clear()
    }

    private companion object {
        const val MAX_LIVE_FENCES = 32
        const val MAX_CACHED_FENCES = 48
    }
}

/** Provided by [ThreadScreen] so [Markdown] can mount claimed code blocks. */
val LocalFenceHost = compositionLocalOf<FenceHost?> { null }

/** Provided inside [UiKind.Markdown] nodes so custom plugin links fire `view_action`. */
val LocalPluginAction = compositionLocalOf<((String) -> Unit)?> { null }

/** Full-screen [VectorViewer] for whichever diagram the user tapped in [host]. */
@Composable
fun FenceVectorViewer(host: FenceHost) {
    val current = host.expanded ?: return
    VectorViewer(
        scene = current.scene,
        title = current.title,
        copySource = current.copySource,
        onHotspotAction = current.onHotspotAction,
        onDismiss = host::closeVector,
    )
}

/**
 * A closed code block claimed by a Mac plugin (`MdBlock.Code.fence != null`).
 * Handles offline fallback, reserved-height loading card, cached recycling,
 * live mounting/resizing, `ViewGone` fallback to plain [CodeBlock], and
 * full-screen [VectorViewer] expansion.
 */
@Composable
fun FenceBlock(
    block: MdBlock.Code,
    fence: FenceMount,
    host: FenceHost,
    modifier: Modifier = Modifier,
) {
    val density = LocalDensity.current
    val connected by remember(host.machine) {
        host.machine.connection.map { it is ConnectionState.Connected }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(
        initialValue = remember(host.machine) { host.machine.connection.value is ConnectionState.Connected },
    )
    val cacheKey = remember(fence.show, block.language, block.code) {
        "${fence.show}:${block.language.orEmpty()}:${block.code.hashCode()}:${block.code.length}"
    }

    var widthDp by remember { mutableFloatStateOf(0f) }
    val mountedFlow = if (widthDp > 0f) {
        host.ensureMounted(cacheKey, fence.show, fence.props, widthDp)
    } else {
        null
    }

    val state: MountedViewState = mountedFlow?.collectAsStateWithLifecycle()?.value ?: MountedViewState.Loading
    val cached = host.cached(cacheKey)

    Box(
        modifier
            .fillMaxWidth()
            .onSizeChanged { sz ->
                if (sz.width > 0) {
                    val w = (sz.width / density.density).roundToInt().toFloat()
                    if (w != widthDp) widthDp = w
                }
                if (sz.height > 0 && state is MountedViewState.Ready) {
                    val h = sz.height / density.density
                    host.putCache(cacheKey, state.tree, h)
                }
            }
            .animateContentSize(animationSpec = tween(durationMillis = 180)),
    ) {
        when (state) {
            is MountedViewState.Ready -> {
                LaunchedEffect(state.tree) {
                    val prevH = host.cached(cacheKey)?.heightDp ?: FENCE_LOADING_HEIGHT.value
                    host.putCache(cacheKey, state.tree, prevH)
                }
                val openExpanded: (SceneData) -> Unit = { scene ->
                    val title = extractHeaderTitle(state.tree) ?: block.language
                    host.openVector(
                        scene = scene,
                        title = title,
                        copySource = block.code,
                        onHotspotAction = { action ->
                            host.machine.viewAction(state.tree.view, action)
                        },
                    )
                }
                val firstInlineSceneKey = remember(state.tree) {
                    if (hasAppExpandVector(state.tree)) null else findFirstInlineVectorSceneKey(state.tree)
                }
                val expandableScene by remember(host.machine, firstInlineSceneKey) {
                    if (firstInlineSceneKey == null) {
                        flowOf(null)
                    } else {
                        host.machine.scenes.map { it[firstInlineSceneKey] }.distinctUntilChanged()
                    }
                }.collectAsStateWithLifecycle(
                    initialValue = remember(host.machine, firstInlineSceneKey) {
                        firstInlineSceneKey?.let { host.machine.scenes.value[it] }
                    },
                )
                Column(Modifier.fillMaxWidth()) {
                    PluginViewTree(
                        tree = state.tree,
                        machine = host.machine,
                        modifier = Modifier.fillMaxWidth(),
                        onExpandVector = openExpanded,
                    )
                    expandableScene?.let { scene ->
                        ExpandVectorFooter(onClick = { openExpanded(scene) })
                    }
                }
            }
            MountedViewState.Loading -> {
                when {
                    cached != null -> {
                        PluginViewTree(
                            tree = cached.tree,
                            machine = host.machine,
                            modifier = Modifier.fillMaxWidth(),
                            onExpandVector = { scene ->
                                val title = extractHeaderTitle(cached.tree) ?: block.language
                                host.openVector(
                                    scene = scene,
                                    title = title,
                                    copySource = block.code,
                                )
                            },
                        )
                    }
                    !connected -> {
                        CodeBlock(
                            code = block.code,
                            label = block.language,
                            footnote = stringResource(R.string.diagram_offline),
                        )
                    }
                    else -> {
                        FenceLoadingCard(
                            language = block.language,
                            code = block.code,
                            reservedHeight = FENCE_LOADING_HEIGHT,
                        )
                    }
                }
            }
            is MountedViewState.Gone -> {
                if (state.waiting) {
                    // Mac plugins are still loading (e.g. after a restart in place): keep the
                    // handle and cache intact so the core remounts it when the catalog offers it.
                    CodeBlock(
                        code = block.code,
                        label = block.language,
                        footnote = null,
                    )
                } else {
                    LaunchedEffect(cacheKey) { host.removeCache(cacheKey) }
                    CodeBlock(
                        code = block.code,
                        label = block.language,
                        footnote = if (state.reason.isNotBlank()) stringResource(R.string.diagram_unavailable) else null,
                    )
                }
            }
        }
    }
}

private const val APP_ACTION_PREFIX = "app:"
private const val APP_EXPAND_VECTOR_PREFIX = "app:expand-vector:"

internal sealed interface AppAction {
    data class ExpandVector(val sceneName: String) : AppAction
    data object Unhandled : AppAction
}

internal fun parseAppAction(action: String): AppAction? {
    if (!action.startsWith(APP_ACTION_PREFIX)) return null
    if (action.startsWith(APP_EXPAND_VECTOR_PREFIX)) {
        val name = action.removePrefix(APP_EXPAND_VECTOR_PREFIX)
        if (name.isNotEmpty()) return AppAction.ExpandVector(name)
    }
    return AppAction.Unhandled
}

internal fun sceneNameFromKey(key: String): String? {
    val slash = key.indexOf('/')
    val at = key.lastIndexOf('@')
    if (slash < 0 || at <= slash + 1) return null
    return key.substring(slash + 1, at)
}

private fun hasAppExpandVector(tree: UiTree): Boolean =
    tree.nodes.any { node ->
        node.onTap?.let(::parseAppAction) is AppAction.ExpandVector
    }

private fun findFirstInlineVectorSceneKey(tree: UiTree): String? =
    tree.nodes.firstNotNullOfOrNull { node ->
        if (node.style.panZoom) return@firstNotNullOfOrNull null
        (node.kind as? UiKind.Vector)?.scene
    }

/** Picks the first short text label in [tree] (typically the diagram header title) for [VectorViewer]. */
private fun extractHeaderTitle(tree: UiTree): String? =
    tree.nodes.firstNotNullOfOrNull { node ->
        val txt = node.kind as? UiKind.Text ?: return@firstNotNullOfOrNull null
        txt.content.trim().takeIf { it.isNotEmpty() && it.length <= 64 && !it.contains('\n') }
    }

// ---------------------------------------------------------------------------
// Compose UiTree interpreter

private const val DEFAULT_TEXT_SIZE_SP = 14f
private const val DEFAULT_LINE_HEIGHT_MULT = 1.4f
private const val PENDING_DIM_DELAY_MS = 180L
private const val PENDING_TIMEOUT_MS = 2_000L
private const val DOUBLE_TAP_DEBOUNCE_MS = 250L
private const val TOOLTIP_AUTO_DISMISS_MS = 2_500L

@Stable
private class TreeUiState(
    val machine: Machine,
) {
    /** Latest expand-vector callback, updated each composition without resetting [TreeUiState]. */
    var onExpandVector: ((SceneData) -> Unit)? = null

    /** Node key + tree rev for an in-flight tap, for immediate debounce & Tailscale pending dim. */
    var pendingNodeKey by mutableStateOf<String?>(null)
    var pendingRev by mutableStateOf<ULong?>(null)
    var pendingDimmed by mutableStateOf(false)
    var lastTapMs by mutableLongStateOf(0L)

    /** Transient tooltip popover shown on long press. */
    var tooltipText by mutableStateOf<String?>(null)
    var tooltipKey by mutableStateOf<String?>(null)

    /** Window-coordinate bounds for nodes referenced as an [UiKind.Overlay.anchorNode]. */
    val anchorBounds = mutableStateMapOf<Int, IntRect>()
}

/** The vertical scrollers (by node key) that get room below their content, and how much. */
private data class ScrollEnd(val keys: Set<String>, val padding: Dp)

private val LocalScrollEnd = compositionLocalOf { ScrollEnd(emptySet(), 0.dp) }

/** Whether [node] scrolls vertically on its own (scroll_y, LazyList, or FileView). */
private fun isVerticalScroller(node: UiNode): Boolean =
    node.style.scroll == UiScroll.Y || node.kind is UiKind.LazyList || node.kind is UiKind.FileView

/**
 * The keys of the shallowest vertical scroller(s) in [tree]: walks from the root, stopping
 * along each branch once a vertical scroller is found so every pane of a [UiKind.Split]
 * receives bottom scroll clearance (overlays are excluded).
 */
internal fun outermostScrollY(tree: UiTree): Set<String> {
    val result = LinkedHashSet<String>()
    val seen = HashSet<Int>()
    fun walk(index: Int) {
        if (!seen.add(index)) return
        val node = tree.nodes.getOrNull(index) ?: return
        if (node.kind is UiKind.Overlay) return
        if (isVerticalScroller(node)) {
            result.add(node.key)
            return
        }
        for (child in node.children) {
            walk(child.toInt())
        }
    }
    walk(tree.root.toInt())
    return result
}

/** Collect all reachable [UiKind.Overlay] node indices in [tree] so they can be hosted outside flex flows. */
private fun collectOverlayIndices(tree: UiTree): List<Int> {
    val result = ArrayList<Int>()
    val seen = HashSet<Int>()
    fun walk(index: Int) {
        if (!seen.add(index)) return
        val node = tree.nodes.getOrNull(index) ?: return
        if (node.kind is UiKind.Overlay) {
            result.add(index)
            return
        }
        for (child in node.children) {
            walk(child.toInt())
        }
    }
    walk(tree.root.toInt())
    return result
}

/** Collect all node indices referenced as [UiKind.Overlay.anchorNode] in [tree]. */
private fun collectOverlayAnchors(tree: UiTree): Set<Int> = buildSet {
    for (node in tree.nodes) {
        val anchor = (node.kind as? UiKind.Overlay)?.anchorNode ?: continue
        add(anchor.toInt())
    }
}

/**
 * Interprets a folded [UiTree] from `mobile/core` into native Jetpack Compose
 * elements, handling all styles, node kinds, vector scenes, icons, touch
 * feedback, tooltips, and markdown links.
 */
@Composable
fun PluginViewTree(
    tree: UiTree,
    machine: Machine,
    modifier: Modifier = Modifier,
    onExpandVector: ((SceneData) -> Unit)? = null,
    /** Room below the outermost vertical scroller's content (to scroll clear of something floating over it). */
    scrollEndPadding: Dp = 0.dp,
) {
    val connected by remember(machine) {
        machine.connection.map { it is ConnectionState.Connected }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(
        initialValue = remember(machine) { machine.connection.value is ConnectionState.Connected },
    )
    val state = remember(machine, tree.view) { TreeUiState(machine) }
    state.onExpandVector = onExpandVector
    val padsEnd = scrollEndPadding > 0.dp
    val scrollEndKeys = remember(tree, padsEnd) { if (padsEnd) outermostScrollY(tree) else emptySet() }
    val overlayAnchors = remember(tree) { collectOverlayAnchors(tree) }
    val overlayIndices = remember(tree) { collectOverlayIndices(tree) }

    // Clear pending tap indicator and prune stale anchor bounds on every new tree revision.
    LaunchedEffect(tree.rev, overlayAnchors) {
        state.anchorBounds.keys.retainAll(overlayAnchors)
        if (state.pendingRev != null && tree.rev != state.pendingRev) {
            state.pendingNodeKey = null
            state.pendingRev = null
            state.pendingDimmed = false
        }
    }

    // Show subtle dim only when a round-trip takes longer than 180ms (Tailscale/cellular).
    LaunchedEffect(state.pendingNodeKey, state.pendingRev) {
        if (state.pendingNodeKey != null) {
            state.pendingDimmed = false
            delay(PENDING_DIM_DELAY_MS)
            state.pendingDimmed = true
            delay(PENDING_TIMEOUT_MS)
            state.pendingNodeKey = null
            state.pendingRev = null
            state.pendingDimmed = false
        }
    }

    // Auto-dismiss long-press tooltips after 2.5 seconds.
    LaunchedEffect(state.tooltipKey, state.tooltipText) {
        if (state.tooltipText != null) {
            delay(TOOLTIP_AUTO_DISMISS_MS)
            state.tooltipText = null
            state.tooltipKey = null
        }
    }

    val rootIdx = tree.root.toInt()
    if (rootIdx !in tree.nodes.indices) return

    // Disable outer transcript SelectionContainer so taps, long presses and
    // diagram gestures never trigger text-selection handles. Selectable text
    // nodes (`UiKind.Text(selectable = true)`) opt back in locally.
    // `propagateMinConstraints = true` ensures a `fillMaxWidth()` modifier on
    // the view root gives the root container a tight cross-axis width so CSS
    // `align-items: stretch` children fill the card width properly.
    DisableSelection {
        Box(modifier, propagateMinConstraints = true) {
            CompositionLocalProvider(LocalScrollEnd provides ScrollEnd(scrollEndKeys, scrollEndPadding)) {
                RenderUiNode(
                    tree = tree,
                    index = rootIdx,
                    connected = connected,
                    overlayAnchors = overlayAnchors,
                    anchorBounds = state.anchorBounds,
                    keyScope = "",
                    state = state,
                    parentDirection = null,
                )
            }
            // Hoist all overlays to the root Box so Popup's 0x0 LayoutNode never enters any UiFlexLayout.
            for (overlayIdx in overlayIndices) {
                val overlayNode = tree.nodes.getOrNull(overlayIdx) ?: continue
                val overlayKind = overlayNode.kind as? UiKind.Overlay ?: continue
                key(overlayNode.key) {
                    PluginOverlayNode(
                        tree = tree,
                        node = overlayNode,
                        kind = overlayKind,
                        targetAnchorBounds = overlayKind.anchorNode?.toInt()?.let { state.anchorBounds[it] },
                        machine = state.machine,
                    ) { childIdx, insideOverlay ->
                        RenderUiNode(
                            tree = tree,
                            index = childIdx,
                            connected = connected,
                            overlayAnchors = overlayAnchors,
                            anchorBounds = state.anchorBounds,
                            keyScope = "",
                            state = state,
                            parentDirection = null,
                            inOverlay = insideOverlay,
                        )
                    }
                }
            }
        }
    }
}

/**
 * Maps a plugin node's `style.radius` (in dp) to a Compose [Shape], reusing the
 * pre-allocated [HalTheme.shapes] tokens for canonical scale values and pills.
 */
internal fun uiNodeShape(radius: Float): Shape = when {
    radius >= 9999f -> HalTheme.shapes.pill
    radius <= 0f -> RectangleShape
    radius == 4f -> HalTheme.shapes.badge
    radius == 6f -> HalTheme.shapes.item
    radius == 8f -> HalTheme.shapes.control
    radius == 10f -> HalTheme.shapes.menu
    radius == 16f -> HalTheme.shapes.composer
    else -> RoundedCornerShape(radius.dp)
}

/** Whether a node needs a [MutableInteractionSource] (interactive or tooltip-bearing). */
internal fun nodeNeedsInteractionSource(isInteractive: Boolean, hasTooltip: Boolean): Boolean =
    isInteractive || hasTooltip

/** Whether [node] needs a [MutableInteractionSource] (interactive or tooltip-bearing). */
internal fun nodeNeedsInteractionSource(node: UiNode): Boolean =
    nodeNeedsInteractionSource(nodeNeedsPressedState(node), !node.tooltip.isNullOrBlank())

/** Whether [node] needs a pressed-state collector coroutine (`collectIsPressedAsState`). */
internal fun nodeNeedsPressedState(node: UiNode): Boolean =
    node.onTap != null || node.onLongPress != null

@OptIn(ExperimentalFoundationApi::class, ExperimentalLayoutApi::class)
@Composable
private fun RenderUiNode(
    tree: UiTree,
    index: Int,
    connected: Boolean,
    overlayAnchors: Set<Int>,
    anchorBounds: SnapshotStateMap<Int, IntRect>,
    keyScope: String,
    state: TreeUiState,
    parentDirection: FlexDirection?,
    inOverlay: Boolean = false,
) {
    val node = tree.nodes.getOrNull(index) ?: return
    // Overlays are hoisted to the tree's root Box so they never occupy a flow slot or add flex gaps.
    if (node.kind is UiKind.Overlay) return
    val style = node.style
    val colors = HalTheme.colors
    val hostView = LocalView.current
    val uriHandler = LocalUriHandler.current
    val scopedKey = if (keyScope.isEmpty()) node.key else "$keyScope${node.key}"

    val shape = remember(style.radius) { uiNodeShape(style.radius) }

    val isInteractive = nodeNeedsPressedState(node)
    val hasTooltip = !node.tooltip.isNullOrBlank()
    val needsInteraction = nodeNeedsInteractionSource(isInteractive, hasTooltip)
    val interactionSource = if (needsInteraction) {
        remember(scopedKey) { MutableInteractionSource() }
    } else {
        null
    }
    val pressed = if (isInteractive) interactionSource!!.collectIsPressedAsState().value else false
    val isPendingDimmed = state.pendingDimmed && state.pendingNodeKey == scopedKey

    // Build modifier chain in box-model order (outside -> inside):
    // 1. Parent flex data
    var mod: Modifier = Modifier
    if (parentDirection != null) {
        val abs = if (style.position == UiPosition.ABSOLUTE) {
            AbsoluteInsets(
                top = style.top?.dp,
                right = style.right?.dp,
                bottom = style.bottom?.dp,
                left = style.left?.dp,
            )
        } else {
            null
        }
        val childCrossAuto = when (parentDirection) {
            FlexDirection.Row -> style.height == null || style.height == UiLength.Auto
            FlexDirection.Column -> style.width == null || style.width == UiLength.Auto
        }
        mod = mod.flexChild(
            FlexChildData(
                grow = style.grow,
                shrink = style.shrink,
                alignSelf = style.alignSelf?.toFlexAlign(),
                absolute = abs,
                stretchCross = childCrossAuto,
            ),
        )
    }

    // 2. Margin (outside border/background)
    if (style.margin.hasAny()) {
        mod = mod.padding(
            start = style.margin.left.coerceAtLeast(0f).dp,
            top = style.margin.top.coerceAtLeast(0f).dp,
            end = style.margin.right.coerceAtLeast(0f).dp,
            bottom = style.margin.bottom.coerceAtLeast(0f).dp,
        )
    }

    // 3. Opacity & immediate press scale feedback
    val effectiveAlpha = (style.opacity.coerceIn(0f, 1f)) * (if (isPendingDimmed) 0.6f else 1f)
    if (effectiveAlpha < 0.999f || (isInteractive && pressed)) {
        mod = mod.graphicsLayer {
            alpha = effectiveAlpha
            if (isInteractive && pressed) {
                scaleX = 0.96f
                scaleY = 0.96f
            }
        }
    }

    // 4. Shadow
    if (style.shadow) {
        mod = mod.shadow(elevation = 8.dp, shape = shape, clip = false)
    }

    // 5. Size constraints: min/max FIRST, then explicit width/height/fraction, then aspectRatio!
    mod = mod.applyMinMaxConstraints(style)
    mod = mod.applyExplicitSize(style, isIcon = node.kind is UiKind.Icon, isInteractive = isInteractive)
    if (inOverlay && style.width == null) {
        mod = mod.fillMaxWidth()
    }
    style.aspectRatio?.let { ratio ->
        if (ratio.isFinite() && ratio > 0f) {
            mod = mod.aspectRatioCompat(ratio)
        }
    }
    if (index in overlayAnchors) {
        mod = mod.onGloballyPositioned { coords ->
            val pos = coords.positionInWindow()
            val sz = coords.size
            val rect = IntRect(
                left = pos.x.roundToInt(),
                top = pos.y.roundToInt(),
                right = (pos.x + sz.width).roundToInt(),
                bottom = (pos.y + sz.height).roundToInt(),
            )
            if (anchorBounds[index] != rect) {
                anchorBounds[index] = rect
            }
        }
    }

    // 6. Clip
    val needsClip = style.overflowHidden ||
        (style.radius > 0f && (style.background != null || style.border.hasAny() || isInteractive || node.kind is UiKind.Image))
    if (needsClip) {
        mod = mod.clip(shape)
    }

    // 7. Background (solid or CSS-angle linear gradient)
    when (val bg = style.background) {
        is UiBackground.Color -> mod = mod.background(bg.rgba.rgbaToComposeColor(), shape)
        is UiBackground.Gradient -> mod = mod.cssLinearGradientBackground(
            angleDeg = bg.angle,
            startColor = bg.start.rgbaToComposeColor(),
            startAt = bg.startAt,
            endColor = bg.end.rgbaToComposeColor(),
            endAt = bg.endAt,
        )
        null -> Unit
    }

    // 8. Border (uniform or per-side)
    if (style.border.hasAny()) {
        val borderColor = style.borderColor?.rgbaToComposeColor() ?: colors.border
        val b = style.border
        if (b.top == b.right && b.right == b.bottom && b.bottom == b.left && b.top > 0f) {
            mod = mod.border(b.top.dp, borderColor, shape)
        } else {
            mod = mod.sideBorders(
                top = b.top.coerceAtLeast(0f).dp,
                right = b.right.coerceAtLeast(0f).dp,
                bottom = b.bottom.coerceAtLeast(0f).dp,
                left = b.left.coerceAtLeast(0f).dp,
                color = borderColor,
            )
        }
    }

    // 9. Touch interaction (tap, long press, tooltip)
    if (needsInteraction) {
        val onClickAction: () -> Unit = {
            val tap = node.onTap
            if (tap != null) {
                val now = android.os.SystemClock.uptimeMillis()
                val duplicate = state.pendingNodeKey == scopedKey &&
                    state.pendingRev == tree.rev &&
                    now - state.lastTapMs < DOUBLE_TAP_DEBOUNCE_MS
                if (!duplicate) {
                    HalHaptics.click(hostView)
                    state.lastTapMs = now
                    val appAction = parseAppAction(tap)
                    if (appAction != null) {
                        if (appAction is AppAction.ExpandVector) {
                            val expandScene = findVectorSceneByName(tree, state.machine.scenes.value, appAction.sceneName)
                            if (expandScene != null) {
                                state.onExpandVector?.invoke(expandScene)
                            }
                        }
                    } else {
                        state.pendingNodeKey = scopedKey
                        state.pendingRev = tree.rev
                        state.machine.viewAction(tree.view, tap)
                    }
                }
            }
        }
        val longPressAction = node.onLongPress
        val onLongClickAction: (() -> Unit)? = when {
            longPressAction != null -> {
                {
                    hostView.performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
                    state.machine.viewAction(tree.view, longPressAction)
                }
            }
            hasTooltip -> {
                {
                    HalHaptics.click(hostView)
                    state.tooltipKey = scopedKey
                    state.tooltipText = node.tooltip
                }
            }
            else -> null
        }
        mod = mod.combinedClickable(
            interactionSource = interactionSource,
            indication = if (isInteractive) ripple(color = colors.accent) else null,
            role = if (node.onTap != null) Role.Button else null,
            onClick = onClickAction,
            onLongClick = onLongClickAction,
        )
    }

    // 10. Scroll (keyed by node.key via caller's `key(node.key)`).
    // Bound max height when already inside an outer verticalScroll (e.g. HalSheet) so Compose never crashes.
    val insideVerticalScroll = LocalInsideVerticalScroll.current
    val childInsideVerticalScroll = insideVerticalScroll || style.scroll == UiScroll.Y
    when (style.scroll) {
        UiScroll.Y -> {
            if (insideVerticalScroll && style.height !is UiLength.Points && style.maxHeight !is UiLength.Points) {
                mod = mod.heightIn(max = 320.dp)
            }
            mod = mod.verticalScroll(rememberScrollState())
            val end = LocalScrollEnd.current
            if (keyScope.isEmpty() && node.key in end.keys) mod = mod.padding(bottom = end.padding)
        }
        UiScroll.X, UiScroll.X_ONLY -> mod = mod.horizontalScroll(rememberScrollState())
        UiScroll.NONE -> Unit
    }

    // 11. Inner padding (TextInput applies padding inside its focus border)
    if (style.padding.hasAny() && node.kind !is UiKind.TextInput) {
        mod = mod.padding(
            start = style.padding.left.coerceAtLeast(0f).dp,
            top = style.padding.top.coerceAtLeast(0f).dp,
            end = style.padding.right.coerceAtLeast(0f).dp,
            bottom = style.padding.bottom.coerceAtLeast(0f).dp,
        )
    }

    // Show anchored tooltip popup if this node was long-pressed.
    if (state.tooltipKey == scopedKey && !state.tooltipText.isNullOrBlank()) {
        NodeTooltipPopup(
            text = state.tooltipText!!,
            onDismiss = {
                state.tooltipKey = null
                state.tooltipText = null
            },
        )
    }

    val scrollEnd = LocalScrollEnd.current
    val myScrollEndPadding = if (keyScope.isEmpty() && node.key in scrollEnd.keys) scrollEnd.padding else 0.dp

    when (val kind = node.kind) {
        UiKind.Container -> {
            val isRow = style.direction == UiDirection.ROW
            val flexDir = if (isRow) FlexDirection.Row else FlexDirection.Column
            // Exclude hoisted overlays from flex/flow children so they take zero layout space and zero gap.
            val flowChildren = ArrayList<Int>(node.children.size)
            for (childIdx in node.children) {
                val idx = childIdx.toInt()
                val child = tree.nodes.getOrNull(idx) ?: continue
                if (child.kind !is UiKind.Overlay) {
                    flowChildren.add(idx)
                }
            }
            CompositionLocalProvider(LocalInsideVerticalScroll provides childInsideVerticalScroll) {
                if (style.wrap) {
                    if (isRow) {
                        FlowRow(
                            modifier = mod,
                            horizontalArrangement = flowHorizontalArrangement(style.justify, style.gap),
                            verticalArrangement = Arrangement.spacedBy(style.gap.coerceAtLeast(0f).dp),
                            itemVerticalAlignment = when (style.alignItems) {
                                UiAlign.CENTER -> Alignment.CenterVertically
                                UiAlign.END -> Alignment.Bottom
                                else -> Alignment.Top
                            },
                        ) {
                            for (idx in flowChildren) {
                                val child = tree.nodes[idx]
                                key(child.key) {
                                    RenderUiNode(
                                        tree = tree,
                                        index = idx,
                                        connected = connected,
                                        overlayAnchors = overlayAnchors,
                                        anchorBounds = anchorBounds,
                                        keyScope = keyScope,
                                        state = state,
                                        parentDirection = null,
                                    )
                                }
                            }
                        }
                    } else {
                        FlowColumn(
                            modifier = mod,
                            verticalArrangement = flowVerticalArrangement(style.justify, style.gap),
                            horizontalArrangement = Arrangement.spacedBy(style.gap.coerceAtLeast(0f).dp),
                            itemHorizontalAlignment = when (style.alignItems) {
                                UiAlign.CENTER -> Alignment.CenterHorizontally
                                UiAlign.END -> Alignment.End
                                else -> Alignment.Start
                            },
                        ) {
                            for (idx in flowChildren) {
                                val child = tree.nodes[idx]
                                key(child.key) {
                                    RenderUiNode(
                                        tree = tree,
                                        index = idx,
                                        connected = connected,
                                        overlayAnchors = overlayAnchors,
                                        anchorBounds = anchorBounds,
                                        keyScope = keyScope,
                                        state = state,
                                        parentDirection = null,
                                    )
                                }
                            }
                        }
                    }
                } else {
                    val defaultAlign = when (style.direction) {
                        UiDirection.NONE -> FlexAlign.Start
                        UiDirection.ROW, UiDirection.COLUMN -> FlexAlign.Stretch
                    }
                    UiFlexLayout(
                        direction = flexDir,
                        modifier = mod,
                        gap = style.gap.coerceAtLeast(0f).dp,
                        alignItems = style.alignItems?.toFlexAlign() ?: defaultAlign,
                        justify = style.justify?.toFlexJustify() ?: FlexJustify.Start,
                    ) {
                        for (idx in flowChildren) {
                            val child = tree.nodes[idx]
                            key(child.key) {
                                RenderUiNode(
                                    tree = tree,
                                    index = idx,
                                    connected = connected,
                                    overlayAnchors = overlayAnchors,
                                    anchorBounds = anchorBounds,
                                    keyScope = keyScope,
                                    state = state,
                                    parentDirection = flexDir,
                                )
                            }
                        }
                    }
                }
            }
        }

        is UiKind.Text -> {
            val t = style.text
            val fontSize = (t.size ?: DEFAULT_TEXT_SIZE_SP).sp
            val lineHeight = ((t.size ?: DEFAULT_TEXT_SIZE_SP) * (t.lineHeight ?: DEFAULT_LINE_HEIGHT_MULT)).sp
            val decorations = buildList {
                if (t.underline) add(TextDecoration.Underline)
                if (t.strikethrough) add(TextDecoration.LineThrough)
            }
            val textStyle = TextStyle(
                color = t.color.rgbaToComposeColor(),
                fontSize = fontSize,
                lineHeight = lineHeight,
                fontWeight = t.weight.toComposeWeight(),
                fontFamily = if (t.mono) CodeFont else FontFamily.Default,
                fontStyle = if (t.italic) FontStyle.Italic else FontStyle.Normal,
                textDecoration = if (decorations.isEmpty()) TextDecoration.None else TextDecoration.combine(decorations),
                textAlign = when (t.align) {
                    UiTextAlign.START -> TextAlign.Start
                    UiTextAlign.CENTER -> TextAlign.Center
                    UiTextAlign.END -> TextAlign.End
                },
            )
            val content: @Composable () -> Unit = {
                Text(
                    text = kind.content,
                    style = textStyle,
                    softWrap = !t.nowrap,
                    maxLines = if (t.truncate) 1 else Int.MAX_VALUE,
                    overflow = if (t.truncate) TextOverflow.Ellipsis else TextOverflow.Clip,
                    modifier = mod,
                )
            }
            if (kind.selectable) SelectionContainer { content() } else content()
        }

        is UiKind.Markdown -> {
            CompositionLocalProvider(
                LocalPluginAction provides { action ->
                    state.machine.viewAction(tree.view, action)
                },
            ) {
                Box(mod) {
                    SelectionContainer {
                        Markdown(kind.blocks)
                    }
                }
            }
        }

        is UiKind.Icon -> {
            if (connected) {
                LaunchedEffect(state.machine, kind.name) {
                    state.machine.requestIcon(kind.name)
                }
            }
            val iconScene by remember(state.machine, kind.name) {
                state.machine.icons.map { it[kind.name] }.distinctUntilChanged()
            }.collectAsStateWithLifecycle(
                initialValue = remember(state.machine, kind.name) { state.machine.icons.value[kind.name] },
            )
            val tint = style.text.color.rgbaToComposeColor()
            val resolvedIcon = iconScene
            if (resolvedIcon != null) {
                VectorSceneCanvas(
                    scene = resolvedIcon,
                    currentTint = tint,
                    interactive = false,
                    modifier = mod,
                )
            } else {
                Box(mod)
            }
        }

        is UiKind.Image -> {
            AsyncImage(
                model = HalImage(kind.image, LocalHostId.current),
                contentDescription = node.tooltip ?: stringResource(R.string.cd_image),
                contentScale = if (style.objectCover) ContentScale.Crop else ContentScale.Fit,
                modifier = mod,
            )
        }

        is UiKind.Vector -> {
            val scene by remember(state.machine, kind.scene) {
                state.machine.scenes.map { it[kind.scene] }.distinctUntilChanged()
            }.collectAsStateWithLifecycle(
                initialValue = remember(state.machine, kind.scene) { state.machine.scenes.value[kind.scene] },
            )
            val currentScene = scene
            if (currentScene == null) {
                Box(mod, contentAlignment = Alignment.Center) {
                    PulsingDot(color = colors.accent, size = 6.dp)
                }
            } else {
                var inlineView by remember(currentScene.key) { mutableStateOf(VectorView()) }
                val handleHotspot: (String) -> Unit = { action ->
                    if (action.startsWith("http://", true) || action.startsWith("https://", true)) {
                        val _ = runCatching { uriHandler.openUri(action) }
                    } else {
                        state.machine.viewAction(tree.view, action)
                    }
                }
                val expandHandler = state.onExpandVector
                val canExpand = !style.panZoom && expandHandler != null
                Box(mod) {
                    VectorSceneCanvas(
                        scene = currentScene,
                        currentTint = style.text.color.rgbaToComposeColor(),
                        view = if (style.panZoom) inlineView else VectorView(),
                        panZoom = style.panZoom,
                        onViewChange = if (style.panZoom) { { inlineView = it } } else null,
                        onHotspotAction = handleHotspot,
                        onTapBackground = if (canExpand) { { expandHandler(currentScene) } } else null,
                        modifier = Modifier.fillMaxSize(),
                    )
                }
            }
        }

        UiKind.Spinner -> {
            Box(mod, contentAlignment = Alignment.Center) {
                PulsingDot(color = colors.accent, size = 8.dp)
            }
        }

        is UiKind.TextInput -> {
            PluginTextInputNode(
                treeView = tree.view,
                treeRev = tree.rev,
                kind = kind,
                style = style,
                machine = state.machine,
                modifier = mod,
            )
        }

        is UiKind.Overlay -> {
            // Hoisted out of flex flow before modifier chain; kept here so `when (kind)` stays exhaustive.
        }

        is UiKind.LazyList -> {
            PluginLazyListNode(
                tree = tree,
                node = node,
                kind = kind,
                machine = state.machine,
                connected = connected,
                scrollEndPadding = myScrollEndPadding,
                modifier = mod,
            ) { rowKey, rowTree ->
                val rowRoot = rowTree.root.toInt()
                if (rowRoot in rowTree.nodes.indices) {
                    val rowAnchors = remember(rowTree) { collectOverlayAnchors(rowTree) }
                    val rowOverlays = remember(rowTree) { collectOverlayIndices(rowTree) }
                    val rowAnchorBounds = remember(kind.id, rowKey) { mutableStateMapOf<Int, IntRect>() }
                    LaunchedEffect(rowTree.rev, rowAnchors) {
                        rowAnchorBounds.keys.retainAll(rowAnchors)
                    }
                    val rowScope = "${keyScope}row:${kind.id}:$rowKey/"
                    Box(Modifier.fillMaxWidth()) {
                        RenderUiNode(
                            tree = rowTree,
                            index = rowRoot,
                            connected = connected,
                            overlayAnchors = rowAnchors,
                            anchorBounds = rowAnchorBounds,
                            keyScope = rowScope,
                            state = state,
                            parentDirection = null,
                        )
                        for (overlayIdx in rowOverlays) {
                            val overlayNode = rowTree.nodes.getOrNull(overlayIdx) ?: continue
                            val overlayKind = overlayNode.kind as? UiKind.Overlay ?: continue
                            key(overlayNode.key) {
                                PluginOverlayNode(
                                    tree = rowTree,
                                    node = overlayNode,
                                    kind = overlayKind,
                                    targetAnchorBounds = overlayKind.anchorNode?.toInt()?.let { rowAnchorBounds[it] },
                                    machine = state.machine,
                                ) { childIdx, insideOverlay ->
                                    RenderUiNode(
                                        tree = rowTree,
                                        index = childIdx,
                                        connected = connected,
                                        overlayAnchors = rowAnchors,
                                        anchorBounds = rowAnchorBounds,
                                        keyScope = rowScope,
                                        state = state,
                                        parentDirection = null,
                                        inOverlay = insideOverlay,
                                    )
                                }
                            }
                        }
                    }
                }
            }
        }

        is UiKind.Split -> {
            PluginSplitNode(
                tree = tree,
                node = node,
                kind = kind,
                modifier = mod,
            ) { childIdx ->
                RenderUiNode(
                    tree = tree,
                    index = childIdx,
                    connected = connected,
                    overlayAnchors = overlayAnchors,
                    anchorBounds = anchorBounds,
                    keyScope = keyScope,
                    state = state,
                    parentDirection = null,
                )
            }
        }

        is UiKind.Slot -> {
            PluginSlotNode(
                parentView = tree.view,
                kind = kind,
                machine = state.machine,
                modifier = mod,
                onExpandVector = state.onExpandVector,
            )
        }

        is UiKind.Terminal -> {
            PluginTerminalNode(
                treeView = tree.view,
                process = kind.process,
                style = style,
                machine = state.machine,
                modifier = mod,
            )
        }

        is UiKind.FileView -> {
            PluginFileViewNode(
                treeView = tree.view,
                file = kind.file,
                lineNumbers = kind.lineNumbers,
                style = style,
                machine = state.machine,
                scrollEndPadding = myScrollEndPadding,
                modifier = mod,
            )
        }

        is UiKind.Unsupported -> {
            Surface(
                color = colors.surfaceOpaque,
                shape = HalTheme.shapes.item,
                border = BorderStroke(1.dp, colors.border),
                modifier = mod,
            ) {
                Text(
                    text = stringResource(R.string.plugin_unsupported, kind.what),
                    style = MaterialTheme.typography.labelSmall,
                    color = colors.textFaint,
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                )
            }
        }
    }
}

@Composable
private fun NodeTooltipPopup(text: String, onDismiss: () -> Unit) {
    val colors = HalTheme.colors
    val density = LocalDensity.current
    val yOffset = with(density) { (-36).dp.roundToPx() }
    val shape = HalTheme.shapes.item
    Popup(
        alignment = Alignment.TopCenter,
        offset = IntOffset(0, yOffset),
        onDismissRequest = onDismiss,
        properties = PopupProperties(focusable = false),
    ) {
        Box(
            Modifier
                .widthIn(max = 260.dp)
                .background(colors.menuBg, shape)
                .border(1.dp, colors.borderStrong, shape)
                .padding(horizontal = 10.dp, vertical = 6.dp),
        ) {
            Text(
                text = text,
                style = MaterialTheme.typography.labelSmall,
                color = colors.text,
            )
        }
    }
}

/**
 * Resolves an unqualified scene [name] (from `app:expand-vector:<name>`)
 * against the vector nodes in [tree], returning this view's scene from
 * [scenes] at its current version.
 */
private fun findVectorSceneByName(
    tree: UiTree,
    scenes: Map<String, SceneData>,
    name: String,
): SceneData? =
    tree.nodes.firstNotNullOfOrNull { node ->
        val vec = node.kind as? UiKind.Vector ?: return@firstNotNullOfOrNull null
        if (sceneNameFromKey(vec.scene) == name) scenes[vec.scene] else null
    }

// ---------------------------------------------------------------------------
// Modifier helpers

private fun com.halicarnassus.core.UiSides.hasAny(): Boolean =
    top > 0f || right > 0f || bottom > 0f || left > 0f

private fun UiAlign.toFlexAlign(): FlexAlign = when (this) {
    UiAlign.START -> FlexAlign.Start
    UiAlign.CENTER -> FlexAlign.Center
    UiAlign.END -> FlexAlign.End
    UiAlign.STRETCH -> FlexAlign.Stretch
    UiAlign.BASELINE -> FlexAlign.Baseline
}

private fun UiJustify.toFlexJustify(): FlexJustify = when (this) {
    UiJustify.START -> FlexJustify.Start
    UiJustify.CENTER -> FlexJustify.Center
    UiJustify.END -> FlexJustify.End
    UiJustify.BETWEEN -> FlexJustify.Between
    UiJustify.AROUND -> FlexJustify.Around
}

private fun UiWeight.toComposeWeight(): FontWeight = when (this) {
    UiWeight.LIGHT -> FontWeight.Light
    UiWeight.NORMAL -> FontWeight.Normal
    UiWeight.MEDIUM -> FontWeight.Medium
    UiWeight.SEMIBOLD -> FontWeight.SemiBold
    UiWeight.BOLD -> FontWeight.Bold
}

private fun flowHorizontalArrangement(justify: UiJustify?, gap: Float): Arrangement.Horizontal {
    val g = gap.coerceAtLeast(0f).dp
    return when (justify) {
        UiJustify.CENTER -> Arrangement.spacedBy(g, Alignment.CenterHorizontally)
        UiJustify.END -> Arrangement.spacedBy(g, Alignment.End)
        UiJustify.BETWEEN -> if (g > 0.dp) Arrangement.spacedBy(g) else Arrangement.SpaceBetween
        UiJustify.AROUND -> if (g > 0.dp) Arrangement.spacedBy(g) else Arrangement.SpaceAround
        UiJustify.START, null -> Arrangement.spacedBy(g)
    }
}

private fun flowVerticalArrangement(justify: UiJustify?, gap: Float): Arrangement.Vertical {
    val g = gap.coerceAtLeast(0f).dp
    return when (justify) {
        UiJustify.CENTER -> Arrangement.spacedBy(g, Alignment.CenterVertically)
        UiJustify.END -> Arrangement.spacedBy(g, Alignment.Bottom)
        UiJustify.BETWEEN -> if (g > 0.dp) Arrangement.spacedBy(g) else Arrangement.SpaceBetween
        UiJustify.AROUND -> if (g > 0.dp) Arrangement.spacedBy(g) else Arrangement.SpaceAround
        UiJustify.START, null -> Arrangement.spacedBy(g)
    }
}

private fun Modifier.applyMinMaxConstraints(style: UiStyle): Modifier {
    var m = this
    val minW = (style.minWidth as? UiLength.Points)?.value?.coerceAtLeast(0f)?.dp
    val maxW = (style.maxWidth as? UiLength.Points)?.value?.coerceAtLeast(0f)?.dp
    val minH = (style.minHeight as? UiLength.Points)?.value?.coerceAtLeast(0f)?.dp
    val maxH = (style.maxHeight as? UiLength.Points)?.value?.coerceAtLeast(0f)?.dp
    if (minW != null || maxW != null) {
        m = m.widthIn(min = minW ?: androidx.compose.ui.unit.Dp.Unspecified, max = maxW ?: androidx.compose.ui.unit.Dp.Unspecified)
    }
    if (minH != null || maxH != null) {
        m = m.heightIn(min = minH ?: androidx.compose.ui.unit.Dp.Unspecified, max = maxH ?: androidx.compose.ui.unit.Dp.Unspecified)
    }
    val minWFrac = (style.minWidth as? UiLength.Fraction)?.value?.coerceIn(0f, 1f)
    val maxWFrac = (style.maxWidth as? UiLength.Fraction)?.value?.coerceIn(0f, 1f)
    val minHFrac = (style.minHeight as? UiLength.Fraction)?.value?.coerceIn(0f, 1f)
    val maxHFrac = (style.maxHeight as? UiLength.Fraction)?.value?.coerceIn(0f, 1f)
    if (minWFrac != null || maxWFrac != null || minHFrac != null || maxHFrac != null) {
        m = m.layout { measurable, constraints ->
            val nextMinW = if (minWFrac != null && constraints.hasBoundedWidth) {
                maxOf(constraints.minWidth, (constraints.maxWidth * minWFrac).roundToInt())
            } else {
                constraints.minWidth
            }
            val nextMaxW = if (maxWFrac != null && constraints.hasBoundedWidth) {
                minOf(constraints.maxWidth, (constraints.maxWidth * maxWFrac).roundToInt()).coerceAtLeast(nextMinW)
            } else {
                constraints.maxWidth
            }
            val nextMinH = if (minHFrac != null && constraints.hasBoundedHeight) {
                maxOf(constraints.minHeight, (constraints.maxHeight * minHFrac).roundToInt())
            } else {
                constraints.minHeight
            }
            val nextMaxH = if (maxHFrac != null && constraints.hasBoundedHeight) {
                minOf(constraints.maxHeight, (constraints.maxHeight * maxHFrac).roundToInt()).coerceAtLeast(nextMinH)
            } else {
                constraints.maxHeight
            }
            val p = measurable.measure(Constraints(nextMinW, nextMaxW, nextMinH, nextMaxH))
            layout(p.width, p.height) { p.placeRelative(0, 0) }
        }
    }
    return m
}

private fun Modifier.applyExplicitSize(style: UiStyle, isIcon: Boolean, isInteractive: Boolean): Modifier {
    var m = this
    when (val w = style.width) {
        is UiLength.Points -> {
            val dpVal = if (isInteractive) w.value.coerceAtLeast(40f) else w.value.coerceAtLeast(0f)
            m = m.width(dpVal.dp)
        }
        is UiLength.Fraction -> m = m.fillMaxWidth(w.value.coerceIn(0f, 1f))
        UiLength.Auto, null -> if (isIcon && style.height == null) m = m.width(16.dp)
    }
    when (val h = style.height) {
        is UiLength.Points -> {
            val dpVal = if (isInteractive) h.value.coerceAtLeast(40f) else h.value.coerceAtLeast(0f)
            m = m.height(dpVal.dp)
        }
        is UiLength.Fraction -> m = m.fillMaxHeight(h.value.coerceIn(0f, 1f))
        UiLength.Auto, null -> if (isIcon && style.width == null) m = m.height(16.dp)
    }
    if (isInteractive && style.width == null && style.height == null) {
        m = m.sizeIn(minWidth = 44.dp, minHeight = 44.dp)
    }
    return m
}

/**
 * Keeps `width / height == ratio`, deriving height from width when width is
 * bounded (CSS `aspect-ratio` inside scrolling columns, as `hal.diagrams` uses).
 */
private fun Modifier.aspectRatioCompat(ratio: Float): Modifier = this.layout { measurable, constraints ->
    val targetConstraints = when {
        constraints.hasBoundedWidth && !constraints.hasFixedHeight -> {
            val w = constraints.maxWidth
            val h = (w / ratio).roundToInt().coerceIn(constraints.minHeight, constraints.maxHeight)
            Constraints.fixed(w, h)
        }
        constraints.hasBoundedHeight && !constraints.hasFixedWidth -> {
            val h = constraints.maxHeight
            val w = (h * ratio).roundToInt().coerceIn(constraints.minWidth, constraints.maxWidth)
            Constraints.fixed(w, h)
        }
        else -> constraints
    }
    val placeable = measurable.measure(targetConstraints)
    layout(placeable.width, placeable.height) {
        placeable.placeRelative(0, 0)
    }
}

// ---------------------------------------------------------------------------
// Debug-only standalone panel viewer (for verifying `panel:fake/kitchen-sink`)

@Composable
fun DebugPluginPanelDialog(
    machine: Machine,
    show: String,
    props: String = "{}",
    onDismiss: () -> Unit,
) {
    val colors = HalTheme.colors
    val density = LocalDensity.current
    var widthDp by remember { mutableFloatStateOf(0f) }
    var mountedHandle by remember { mutableStateOf<ULong?>(null) }
    var mountedFlow by remember { mutableStateOf<StateFlow<MountedViewState>?>(null) }
    var expanded by remember { mutableStateOf<ExpandedVector?>(null) }

    val ready = widthDp > 0f
    DisposableEffect(machine, show, props, ready) {
        if (!ready) {
            onDispose {}
        } else {
            val m = machine.mountView(show, props, widthDp, 0f)
            if (m != null) {
                mountedHandle = m.first
                mountedFlow = m.second
            }
            onDispose {
                mountedHandle?.let(machine::unmountView)
                mountedHandle = null
                mountedFlow = null
            }
        }
    }

    val viewState = mountedFlow?.collectAsStateWithLifecycle()?.value ?: MountedViewState.Loading

    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false),
    ) {
        val dialogView = LocalView.current
        androidx.compose.runtime.SideEffect {
            val window = (dialogView.parent as? DialogWindowProvider)?.window ?: return@SideEffect
            val controller = WindowCompat.getInsetsController(window, dialogView)
            controller.isAppearanceLightStatusBars = colors.isLight
            controller.isAppearanceLightNavigationBars = colors.isLight
        }
        CompositionLocalProvider(LocalHostId provides machine.hostId) {
            Box(Modifier.fillMaxSize().halCanvasBackground(colors).safeDrawingPadding()) {
                Column(Modifier.fillMaxSize()) {
                    Row(
                        Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            show,
                            style = MaterialTheme.typography.titleMedium,
                            color = colors.text,
                            modifier = Modifier.weight(1f),
                        )
                        IconButton(onClick = onDismiss) {
                            Icon(Icons.Outlined.Close, stringResource(R.string.action_close), tint = colors.textMuted)
                        }
                    }
                    HorizontalDivider(color = colors.border)
                    Box(
                        Modifier
                            .fillMaxSize()
                            .verticalScroll(rememberScrollState())
                            .padding(16.dp)
                            .onSizeChanged { sz ->
                                if (sz.width > 0) widthDp = (sz.width / density.density).roundToInt().toFloat()
                            },
                    ) {
                        when (viewState) {
                            MountedViewState.Loading -> Box(Modifier.fillMaxWidth().height(160.dp), contentAlignment = Alignment.Center) {
                                PulsingDot(size = 10.dp)
                            }
                            is MountedViewState.Gone -> if (viewState.waiting) {
                                Box(Modifier.fillMaxWidth().height(160.dp), contentAlignment = Alignment.Center) {
                                    PulsingDot(size = 10.dp)
                                }
                            } else {
                                Text(viewState.reason, color = colors.danger)
                            }
                            is MountedViewState.Ready -> PluginViewTree(
                                tree = viewState.tree,
                                machine = machine,
                                modifier = Modifier.fillMaxWidth(),
                                onExpandVector = { scene ->
                                    expanded = ExpandedVector(scene, show, null)
                                },
                            )
                        }
                    }
                }
                expanded?.let { exp ->
                    VectorViewer(
                        scene = exp.scene,
                        title = exp.title,
                        copySource = exp.copySource,
                        onDismiss = { expanded = null },
                    )
                }
            }
        }
    }
}
