package com.halicarnassus.android.ui

import android.graphics.Paint
import android.graphics.Typeface
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.calculateCentroid
import androidx.compose.foundation.gestures.calculateCentroidSize
import androidx.compose.foundation.gestures.calculatePan
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Fill
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.nativeCanvas
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChanged
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay
import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/**
 * Immutable Compose-side representation of a `VectorScene` (diagrams, charts,
 * and built-in icons). Mirrors `mobile/core`'s `UiScene` and `src/plugins/vector.rs`.
 */
@Immutable
data class SceneData(
    val key: String,
    val width: Float,
    val height: Float,
    val fit: SceneFit,
    val shapes: List<SceneShape>,
)

enum class SceneFit { Stretch, Contain }

enum class SceneAlign { Start, Center, End }

enum class SceneWeight(val androidWeight: Int) {
    Light(300),
    Normal(400),
    Medium(500),
    Semibold(600),
    Bold(700),
}

@Immutable
sealed interface SceneColor {
    /** Literal resolved color in Compose [Color]. */
    @Immutable
    data class Fixed(val color: Color) : SceneColor

    /** `Color::Token("current")`: inherits the node's current text color multiplied by [alpha]. */
    @Immutable
    data class Current(val alpha: Float = 1f) : SceneColor
}

@Immutable
data class ScenePaint(
    val fill: SceneColor? = null,
    val stroke: SceneColor? = null,
    val strokeWidth: Float = 0f,
    val dashOn: Float? = null,
    val dashOff: Float? = null,
)

@Immutable
sealed interface SceneSegment {
    @Immutable
    data class LineTo(val x: Float, val y: Float) : SceneSegment

    @Immutable
    data class CubicTo(
        val c1x: Float,
        val c1y: Float,
        val c2x: Float,
        val c2y: Float,
        val x: Float,
        val y: Float,
    ) : SceneSegment
}

@Immutable
sealed interface SceneShape {
    @Immutable
    data class PathShape(
        val startX: Float,
        val startY: Float,
        val segments: List<SceneSegment>,
        val closed: Boolean,
        val arrow: Boolean,
        val paint: ScenePaint,
    ) : SceneShape

    @Immutable
    data class RectShape(
        val x: Float,
        val y: Float,
        val w: Float,
        val h: Float,
        val radius: Float,
        val paint: ScenePaint,
    ) : SceneShape

    @Immutable
    data class CircleShape(
        val x: Float,
        val y: Float,
        val radius: Float,
        val paint: ScenePaint,
    ) : SceneShape

    @Immutable
    data class TextShape(
        val x: Float,
        val y: Float,
        val content: String,
        val size: Float,
        val color: SceneColor,
        val weight: SceneWeight,
        val mono: Boolean,
        val align: SceneAlign,
    ) : SceneShape

    @Immutable
    data class HotspotShape(
        val x: Float,
        val y: Float,
        val w: Float,
        val h: Float,
        val radius: Float,
        val action: String,
        val tooltip: String,
    ) : SceneShape
}

// ---------------------------------------------------------------------------
// Geometry & coordinate transforms (pure math, unit-tested without Android UI)

const val VECTOR_MIN_ZOOM = 1f
const val VECTOR_MAX_ZOOM = 8f
const val VECTOR_DOUBLE_TAP_ZOOM = 2.5f
private const val VECTOR_LINE_HEIGHT = 1.25f

/** Pan/zoom transform applied on top of a fitted [VectorFrame]. */
@Immutable
data class VectorView(
    val zoom: Float = 1f,
    val panX: Float = 0f,
    val panY: Float = 0f,
) {
    val isDefault: Boolean
        get() = abs(zoom - 1f) < 0.01f && abs(panX) < 1f && abs(panY) < 1f

    /**
     * Zoom by [factor] around screen point ([atX], [atY]), keeping that point
     * stationary relative to the fitted scene [originX], [originY].
     */
    fun zoomAt(
        factor: Float,
        atX: Float,
        atY: Float,
        originX: Float,
        originY: Float,
        minZoom: Float = VECTOR_MIN_ZOOM,
        maxZoom: Float = VECTOR_MAX_ZOOM,
    ): VectorView {
        if (!factor.isFinite() || factor <= 0f || !atX.isFinite() || !atY.isFinite()) return this
        val nextZoom = (zoom * factor).coerceIn(minZoom, maxZoom)
        val k = nextZoom / zoom
        val relX = atX - originX
        val relY = atY - originY
        return VectorView(
            zoom = nextZoom,
            panX = relX - (relX - panX) * k,
            panY = relY - (relY - panY) * k,
        )
    }

    fun panBy(dx: Float, dy: Float): VectorView {
        if (!dx.isFinite() || !dy.isFinite()) return this
        return copy(panX = panX + dx, panY = panY + dy)
    }

    /** Clamps pan so the scene cannot be dragged completely off screen. */
    fun clampedTo(boxW: Float, boxH: Float, fitted: VectorFrame, sceneW: Float, sceneH: Float): VectorView {
        if (zoom <= 1.001f) return VectorView()
        val drawnW = sceneW * fitted.sx * zoom
        val drawnH = sceneH * fitted.sy * zoom
        val marginX = boxW * 0.25f
        val marginY = boxH * 0.25f
        // Origin of the zoomed scene is fitted.origin + pan.
        val minPanX = marginX - fitted.originX - drawnW
        val maxPanX = boxW - marginX - fitted.originX
        val minPanY = marginY - fitted.originY - drawnH
        val maxPanY = boxH - marginY - fitted.originY
        return copy(
            panX = panX.coerceIn(min(minPanX, maxPanX), max(minPanX, maxPanX)),
            panY = panY.coerceIn(min(minPanY, maxPanY), max(minPanY, maxPanY)),
        )
    }
}

/**
 * Maps scene coordinates into physical canvas pixels, matching `src/plugins/vector.rs::Frame`.
 * [unit] is pixels per size unit: `density` in `Stretch` scenes (where strokes/radii/text are
 * in dp), and `s` (fitted scale) in `Contain` scenes (where everything scales uniformly).
 */
@Immutable
data class VectorFrame(
    val originX: Float,
    val originY: Float,
    val sx: Float,
    val sy: Float,
    val unit: Float,
    val contain: Boolean,
) {
    fun mapX(x: Float): Float = originX + x * sx
    fun mapY(y: Float): Float = originY + y * sy

    fun viewed(view: VectorView): VectorFrame = VectorFrame(
        originX = originX + view.panX,
        originY = originY + view.panY,
        sx = sx * view.zoom,
        sy = sy * view.zoom,
        unit = if (contain) unit * view.zoom else unit,
        contain = contain,
    )

    companion object {
        fun fit(
            sceneWidth: Float,
            sceneHeight: Float,
            fit: SceneFit,
            boxWidthPx: Float,
            boxHeightPx: Float,
            density: Float,
        ): VectorFrame? {
            if (!sceneWidth.isFinite() || sceneWidth <= 0f ||
                !sceneHeight.isFinite() || sceneHeight <= 0f ||
                !boxWidthPx.isFinite() || boxWidthPx <= 0f ||
                !boxHeightPx.isFinite() || boxHeightPx <= 0f
            ) {
                return null
            }
            val sx = boxWidthPx / sceneWidth
            val sy = boxHeightPx / sceneHeight
            return when (fit) {
                SceneFit.Stretch -> VectorFrame(
                    originX = 0f,
                    originY = 0f,
                    sx = sx,
                    sy = sy,
                    unit = density,
                    contain = false,
                )
                SceneFit.Contain -> {
                    val s = min(sx, sy)
                    VectorFrame(
                        originX = (boxWidthPx - sceneWidth * s) / 2f,
                        originY = (boxHeightPx - sceneHeight * s) / 2f,
                        sx = s,
                        sy = s,
                        unit = s,
                        contain = true,
                    )
                }
            }
        }
    }
}

/** Computed filled arrowhead triangle and pullback vector for an open path. */
internal data class ArrowGeometry(
    val tipX: Float,
    val tipY: Float,
    val leftX: Float,
    val leftY: Float,
    val rightX: Float,
    val rightY: Float,
    val pullX: Float,
    val pullY: Float,
)

/**
 * Arrowhead dimensions matching `src/plugins/vector.rs::arrow_size`, scaled to
 * physical pixels via [density] (px per dp).
 */
internal fun arrowSizePx(strokeWidthPx: Float, density: Float): Pair<Float, Float> =
    (4.5f * strokeWidthPx + 3f * density) to (2f * strokeWidthPx + 1.5f * density)

/**
 * Computes the filled arrowhead triangle and segment pullback along the last
 * segment's end tangent, matching `src/plugins/vector.rs::arrowhead`.
 */
internal fun computeArrowhead(
    startX: Float,
    startY: Float,
    segments: List<SceneSegment>,
    frame: VectorFrame,
    strokeWidthPx: Float,
    density: Float,
): ArrowGeometry? {
    if (segments.isEmpty()) return null
    val prev = if (segments.size == 1) {
        frame.mapX(startX) to frame.mapY(startY)
    } else {
        when (val s = segments[segments.size - 2]) {
            is SceneSegment.LineTo -> frame.mapX(s.x) to frame.mapY(s.y)
            is SceneSegment.CubicTo -> frame.mapX(s.x) to frame.mapY(s.y)
        }
    }
    val tip: Pair<Float, Float>
    val candidates: List<Pair<Float, Float>>
    when (val last = segments.last()) {
        is SceneSegment.LineTo -> {
            tip = frame.mapX(last.x) to frame.mapY(last.y)
            candidates = listOf(prev)
        }
        is SceneSegment.CubicTo -> {
            tip = frame.mapX(last.x) to frame.mapY(last.y)
            candidates = listOf(
                frame.mapX(last.c2x) to frame.mapY(last.c2y),
                frame.mapX(last.c1x) to frame.mapY(last.c1y),
                prev,
            )
        }
    }
    var backX = 0f
    var backY = 0f
    var backLen = 0f
    for ((qx, qy) in candidates) {
        val dx = tip.first - qx
        val dy = tip.second - qy
        val d = hypot(dx, dy)
        if (d > 1e-3f) {
            backX = dx
            backY = dy
            backLen = d
            break
        }
    }
    if (backLen <= 1e-3f) return null
    val dirX = backX / backLen
    val dirY = backY / backLen
    val (length, half) = arrowSizePx(strokeWidthPx, density)
    val baseX = tip.first - dirX * length
    val baseY = tip.second - dirY * length
    val normX = -dirY * half
    val normY = dirX * half
    return ArrowGeometry(
        tipX = tip.first,
        tipY = tip.second,
        leftX = baseX + normX,
        leftY = baseY + normY,
        rightX = baseX - normX,
        rightY = baseY - normY,
        pullX = dirX * length * 0.6f,
        pullY = dirY * length * 0.6f,
    )
}

internal data class PlacedHotspot(
    val shapeIndex: Int,
    val minX: Float,
    val minY: Float,
    val maxX: Float,
    val maxY: Float,
    val radiusPx: Float,
    val action: String,
    val tooltip: String,
)

internal fun placeHotspot(
    index: Int,
    h: SceneShape.HotspotShape,
    frame: VectorFrame,
): PlacedHotspot? {
    val ax = frame.mapX(h.x)
    val ay = frame.mapY(h.y)
    val bx = frame.mapX(h.x + h.w)
    val by = frame.mapY(h.y + h.h)
    if (!ax.isFinite() || !ay.isFinite() || !bx.isFinite() || !by.isFinite()) return null
    return PlacedHotspot(
        shapeIndex = index,
        minX = min(ax, bx),
        minY = min(ay, by),
        maxX = max(ax, bx),
        maxY = max(ay, by),
        radiusPx = (h.radius * frame.unit).coerceAtLeast(0f),
        action = h.action,
        tooltip = h.tooltip,
    )
}

/**
 * Finds the topmost hotspot at ([px], [py]). If no hotspot contains the point
 * directly, checks boxes expanded by [touchPadPx] (e.g. 6 dp) and picks the
 * nearest centroid so small scatter-plot points remain tappable on touchscreens.
 */
internal fun hitTestHotspot(
    shapes: List<SceneShape>,
    frame: VectorFrame,
    px: Float,
    py: Float,
    touchPadPx: Float,
): PlacedHotspot? {
    for (i in shapes.lastIndex downTo 0) {
        val h = shapes[i] as? SceneShape.HotspotShape ?: continue
        val spot = placeHotspot(i, h, frame) ?: continue
        if (px in spot.minX..spot.maxX && py in spot.minY..spot.maxY) {
            return spot
        }
    }
    if (touchPadPx <= 0f) return null
    var best: PlacedHotspot? = null
    var bestDist = Float.POSITIVE_INFINITY
    for (i in shapes.lastIndex downTo 0) {
        val h = shapes[i] as? SceneShape.HotspotShape ?: continue
        val spot = placeHotspot(i, h, frame) ?: continue
        if (px >= spot.minX - touchPadPx && px <= spot.maxX + touchPadPx &&
            py >= spot.minY - touchPadPx && py <= spot.maxY + touchPadPx
        ) {
            val cx = (spot.minX + spot.maxX) / 2f
            val cy = (spot.minY + spot.maxY) / 2f
            val dist = hypot(px - cx, py - cy)
            if (dist < bestDist) {
                bestDist = dist
                best = spot
            }
        }
    }
    return best
}

// ---------------------------------------------------------------------------
// Composable Canvas painter

private fun SceneColor.resolve(currentTint: Color): Color = when (this) {
    is SceneColor.Fixed -> color
    is SceneColor.Current -> currentTint.copy(alpha = (currentTint.alpha * alpha).coerceIn(0f, 1f))
}

/**
 * Draws a [SceneData] on a Compose [Canvas] with optional hotspot hit-testing,
 * active tooltip callouts, and optional interactive pan/zoom (`panZoom`).
 * Used for Mermaid diagrams, Vega-Lite charts, and built-in stroke icons.
 */
@Composable
fun VectorSceneCanvas(
    scene: SceneData,
    modifier: Modifier = Modifier,
    currentTint: Color = HalTheme.colors.text,
    view: VectorView = VectorView(),
    panZoom: Boolean = false,
    onViewChange: ((VectorView) -> Unit)? = null,
    onHotspotAction: ((String) -> Unit)? = null,
    onTapBackground: (() -> Unit)? = null,
    interactive: Boolean = true,
) {
    val colors = HalTheme.colors
    val density = LocalDensity.current
    val hostView = LocalView.current

    var boxSize by remember { mutableStateOf(IntSize.Zero) }
    var activeTooltipSpot by remember(scene.key) { mutableStateOf<PlacedHotspot?>(null) }
    var flashSpotIndex by remember(scene.key) { mutableIntStateOf(-1) }

    LaunchedEffect(flashSpotIndex) {
        if (flashSpotIndex >= 0) {
            delay(220)
            flashSpotIndex = -1
        }
    }

    val hasHotspots = remember(scene) { scene.shapes.any { it is SceneShape.HotspotShape } }
    val needsPointer = interactive && (panZoom || hasHotspots || onTapBackground != null)

    val touchPadPx = with(density) { 6.dp.toPx() }
    val textPaint = remember {
        Paint(Paint.ANTI_ALIAS_FLAG or Paint.SUBPIXEL_TEXT_FLAG)
    }
    val scratchPath = remember { Path() }
    val fontMetrics = remember { Paint.FontMetrics() }
    val typefaceCache = remember { HashMap<Pair<Boolean, Int>, Typeface>(8) }
    val textLinesByShape = remember(scene) { preSplitTextLines(scene) }

    val fitted = remember(scene.width, scene.height, scene.fit, boxSize, density.density) {
        if (boxSize.width > 0 && boxSize.height > 0) {
            VectorFrame.fit(
                sceneWidth = scene.width,
                sceneHeight = scene.height,
                fit = scene.fit,
                boxWidthPx = boxSize.width.toFloat(),
                boxHeightPx = boxSize.height.toFloat(),
                density = density.density,
            )
        } else {
            null
        }
    }
    val activeFrame = remember(fitted, view) { fitted?.viewed(view) }

    val latestScene by rememberUpdatedState(scene)
    val latestView by rememberUpdatedState(view)
    val latestFitted by rememberUpdatedState(fitted)
    val latestActiveFrame by rememberUpdatedState(activeFrame)
    val latestBoxSize by rememberUpdatedState(boxSize)
    val latestOnViewChange by rememberUpdatedState(onViewChange)
    val latestOnHotspotAction by rememberUpdatedState(onHotspotAction)
    val latestOnTapBackground by rememberUpdatedState(onTapBackground)

    // Keep pinned tooltip bounds in sync while zooming/panning.
    val pinnedSpot = activeTooltipSpot?.let { prev ->
        val shape = scene.shapes.getOrNull(prev.shapeIndex) as? SceneShape.HotspotShape
        if (shape != null && activeFrame != null) placeHotspot(prev.shapeIndex, shape, activeFrame) else null
    }

    val hasOnViewChange = onViewChange != null
    val pointerModifier = if (needsPointer) {
        val zoomMod = if (panZoom && hasOnViewChange) {
            Modifier.pointerInput(scene.key, panZoom) {
                val slop = viewConfiguration.touchSlop
                awaitEachGesture {
                    awaitFirstDown(requireUnconsumed = false)
                    var moving = false
                    var zoomAccum = 1f
                    var panAccum = Offset.Zero
                    var currentView = latestView
                    do {
                        val event = awaitPointerEvent()
                        val fingers = event.changes.count { it.pressed }
                        if (fingers > 1 || currentView.zoom > 1.001f) {
                            val z = event.calculateZoom()
                            val p = event.calculatePan()
                            if (!moving) {
                                zoomAccum *= z
                                panAccum += p
                                val spread = abs(1f - zoomAccum) * event.calculateCentroidSize(useCurrent = false)
                                moving = spread > slop || panAccum.getDistance() > slop
                            }
                            val f = latestFitted
                            val sz = latestBoxSize
                            val sc = latestScene
                            if (moving && f != null) {
                                val centroid = event.calculateCentroid(useCurrent = false)
                                val atX = if (centroid == Offset.Unspecified) sz.width / 2f else centroid.x
                                val atY = if (centroid == Offset.Unspecified) sz.height / 2f else centroid.y
                                currentView = currentView
                                    .zoomAt(z, atX, atY, f.originX, f.originY)
                                    .panBy(p.x, p.y)
                                    .clampedTo(sz.width.toFloat(), sz.height.toFloat(), f, sc.width, sc.height)
                                latestOnViewChange?.invoke(currentView)
                                event.changes.forEach { if (it.positionChanged()) it.consume() }
                            }
                        }
                    } while (event.changes.any { it.pressed })
                }
            }
        } else {
            Modifier
        }

        val tapMod = Modifier.pointerInput(scene.key, panZoom, hasOnViewChange, hasHotspots) {
            detectTapGestures(
                onTap = { pos ->
                    val frame = latestActiveFrame
                    val sc = latestScene
                    val spot = frame?.let { hitTestHotspot(sc.shapes, it, pos.x, pos.y, touchPadPx) }
                    when {
                        spot != null && spot.action.isNotEmpty() -> {
                            HalHaptics.click(hostView)
                            activeTooltipSpot = null
                            flashSpotIndex = spot.shapeIndex
                            latestOnHotspotAction?.invoke(spot.action)
                        }
                        spot != null && spot.tooltip.isNotEmpty() -> {
                            HalHaptics.click(hostView)
                            activeTooltipSpot = if (activeTooltipSpot?.shapeIndex == spot.shapeIndex) null else spot
                        }
                        activeTooltipSpot != null -> {
                            activeTooltipSpot = null
                        }
                        else -> {
                            latestOnTapBackground?.invoke()
                        }
                    }
                },
                onDoubleTap = if (panZoom && hasOnViewChange) {
                    { pos ->
                        val f = latestFitted
                        val sz = latestBoxSize
                        val sc = latestScene
                        if (f != null) {
                            val next = if (latestView.zoom > 1.05f) {
                                VectorView()
                            } else {
                                VectorView()
                                    .zoomAt(VECTOR_DOUBLE_TAP_ZOOM, pos.x, pos.y, f.originX, f.originY)
                                    .clampedTo(sz.width.toFloat(), sz.height.toFloat(), f, sc.width, sc.height)
                            }
                            latestOnViewChange?.invoke(next)
                        }
                    }
                } else {
                    null
                },
                onLongPress = if (hasHotspots) {
                    { pos ->
                        val frame = latestActiveFrame
                        val sc = latestScene
                        val spot = frame?.let { hitTestHotspot(sc.shapes, it, pos.x, pos.y, touchPadPx) }
                        if (spot != null && spot.tooltip.isNotEmpty()) {
                            HalHaptics.click(hostView)
                            activeTooltipSpot = spot
                        }
                    }
                } else {
                    null
                },
            )
        }
        zoomMod.then(tapMod)
    } else {
        Modifier
    }

    Box(
        modifier
            .onSizeChanged { boxSize = it }
            .then(pointerModifier),
    ) {
        val highlightIndex = when {
            flashSpotIndex >= 0 -> flashSpotIndex
            pinnedSpot != null -> pinnedSpot.shapeIndex
            else -> -1
        }
        Canvas(Modifier.fillMaxSize().clipToBounds()) {
            val f = VectorFrame.fit(
                sceneWidth = scene.width,
                sceneHeight = scene.height,
                fit = scene.fit,
                boxWidthPx = size.width,
                boxHeightPx = size.height,
                density = density.density,
            )?.viewed(view) ?: return@Canvas

            // 1. Geometric shapes in paint order.
            for (shape in scene.shapes) {
                when (shape) {
                    is SceneShape.PathShape -> drawScenePath(shape, f, currentTint, density.density, scratchPath)
                    is SceneShape.RectShape -> drawSceneRect(shape, f, currentTint)
                    is SceneShape.CircleShape -> drawSceneCircle(shape, f, currentTint)
                    is SceneShape.TextShape, is SceneShape.HotspotShape -> Unit
                }
            }

            // 2. Text shapes painted over geometry (in text order).
            for (i in scene.shapes.indices) {
                val shape = scene.shapes[i]
                if (shape is SceneShape.TextShape) {
                    drawSceneText(shape, textLinesByShape[i], f, currentTint, textPaint, fontMetrics, typefaceCache)
                }
            }

            // 3. Highlighted hotspot (while tapped or showing tooltip).
            if (highlightIndex >= 0) {
                val hs = scene.shapes.getOrNull(highlightIndex) as? SceneShape.HotspotShape
                val spot = hs?.let { placeHotspot(highlightIndex, it, f) }
                if (spot != null) {
                    val w = spot.maxX - spot.minX
                    val h = spot.maxY - spot.minY
                    val r = spot.radiusPx.coerceAtMost(min(w, h) / 2f)
                    drawRoundRect(
                        color = colors.accent.copy(alpha = 0.12f),
                        topLeft = Offset(spot.minX, spot.minY),
                        size = Size(w, h),
                        cornerRadius = CornerRadius(r, r),
                        style = Fill,
                    )
                    drawRoundRect(
                        color = colors.accent,
                        topLeft = Offset(spot.minX, spot.minY),
                        size = Size(w, h),
                        cornerRadius = CornerRadius(r, r),
                        style = Stroke(width = 1.5.dp.toPx()),
                    )
                }
            }
        }

        // 4. Floating tooltip callout for tapped/long-pressed hotspot.
        if (pinnedSpot != null && pinnedSpot.tooltip.isNotEmpty() && boxSize.width > 0 && boxSize.height > 0) {
            HotspotTooltipCallout(
                spot = pinnedSpot,
                boxSize = boxSize,
            )
        }
    }
}

@Composable
private fun HotspotTooltipCallout(
    spot: PlacedHotspot,
    boxSize: IntSize,
) {
    val colors = HalTheme.colors
    val density = LocalDensity.current
    val marginPx = with(density) { 8.dp.toPx() }
    var tipSize by remember { mutableStateOf(IntSize.Zero) }

    val preferredX = ((spot.minX + spot.maxX) / 2f - tipSize.width / 2f).roundToInt()
    val maxX = (boxSize.width - tipSize.width - marginPx.roundToInt()).coerceAtLeast(0)
    val x = preferredX.coerceIn(marginPx.roundToInt().coerceAtMost(maxX), maxX)

    val aboveY = (spot.minY - tipSize.height - marginPx).roundToInt()
    val belowY = (spot.maxY + marginPx).roundToInt()
    val maxY = (boxSize.height - tipSize.height - marginPx.roundToInt()).coerceAtLeast(0)
    val y = if (aboveY >= marginPx) aboveY else belowY.coerceIn(0, maxY)

    val shape = HalTheme.shapes.item
    Box(
        Modifier
            .offset { IntOffset(x, y) }
            .onSizeChanged { tipSize = it }
            .widthIn(max = 260.dp)
            .background(colors.menuBg, shape)
            .border(1.dp, colors.borderStrong, shape)
            .padding(horizontal = 10.dp, vertical = 6.dp),
    ) {
        Text(
            text = spot.tooltip,
            style = MaterialTheme.typography.labelSmall,
            color = colors.text,
        )
    }
}

private fun DrawScope.drawSceneRect(
    rect: SceneShape.RectShape,
    frame: VectorFrame,
    currentTint: Color,
) {
    val x0 = frame.mapX(rect.x)
    val y0 = frame.mapY(rect.y)
    val x1 = frame.mapX(rect.x + rect.w)
    val y1 = frame.mapY(rect.y + rect.h)
    if (!x0.isFinite() || !y0.isFinite() || !x1.isFinite() || !y1.isFinite()) return
    val left = min(x0, x1)
    val top = min(y0, y1)
    val w = abs(x1 - x0)
    val h = abs(y1 - y0)
    val r = (rect.radius * frame.unit).coerceIn(0f, min(w, h) / 2f)
    val cr = CornerRadius(r, r)

    rect.paint.fill?.let { fill ->
        drawRoundRect(
            color = fill.resolve(currentTint),
            topLeft = Offset(left, top),
            size = Size(w, h),
            cornerRadius = cr,
            style = Fill,
        )
    }
    rect.paint.toStrokeStyle(frame.unit, roundOpen = false)?.let { (color, stroke) ->
        drawRoundRect(
            color = color.resolve(currentTint),
            topLeft = Offset(left, top),
            size = Size(w, h),
            cornerRadius = cr,
            style = stroke,
        )
    }
}

private fun DrawScope.drawSceneCircle(
    circle: SceneShape.CircleShape,
    frame: VectorFrame,
    currentTint: Color,
) {
    val cx = frame.mapX(circle.x)
    val cy = frame.mapY(circle.y)
    val r = circle.radius * frame.unit
    if (!cx.isFinite() || !cy.isFinite() || !r.isFinite() || r <= 0f) return
    val center = Offset(cx, cy)

    circle.paint.fill?.let { fill ->
        drawCircle(color = fill.resolve(currentTint), radius = r, center = center, style = Fill)
    }
    circle.paint.toStrokeStyle(frame.unit, roundOpen = false)?.let { (color, stroke) ->
        drawCircle(color = color.resolve(currentTint), radius = r, center = center, style = stroke)
    }
}

private fun DrawScope.drawScenePath(
    shape: SceneShape.PathShape,
    frame: VectorFrame,
    currentTint: Color,
    density: Float,
    path: Path,
) {
    val sx = frame.mapX(shape.startX)
    val sy = frame.mapY(shape.startY)
    if (!sx.isFinite() || !sy.isFinite()) return

    val strokeInfo = shape.paint.toStrokeStyle(
        unit = frame.unit,
        roundOpen = !shape.closed && shape.paint.dashOn == null,
    )

    val arrow = if (!shape.closed && shape.arrow && strokeInfo != null) {
        computeArrowhead(shape.startX, shape.startY, shape.segments, frame, strokeInfo.second.width, density)
    } else {
        null
    }

    path.rewind()
    path.moveTo(sx, sy)
    val lastIdx = shape.segments.lastIndex
    for (i in shape.segments.indices) {
        val seg = shape.segments[i]
        val pull = if (i == lastIdx) arrow else null
        when (seg) {
            is SceneSegment.LineTo -> {
                val x = frame.mapX(seg.x) - (pull?.pullX ?: 0f)
                val y = frame.mapY(seg.y) - (pull?.pullY ?: 0f)
                if (!x.isFinite() || !y.isFinite()) return
                path.lineTo(x, y)
            }
            is SceneSegment.CubicTo -> {
                val c1x = frame.mapX(seg.c1x)
                val c1y = frame.mapY(seg.c1y)
                val c2x = frame.mapX(seg.c2x) - (pull?.pullX ?: 0f)
                val c2y = frame.mapY(seg.c2y) - (pull?.pullY ?: 0f)
                val x = frame.mapX(seg.x) - (pull?.pullX ?: 0f)
                val y = frame.mapY(seg.y) - (pull?.pullY ?: 0f)
                if (!c1x.isFinite() || !c1y.isFinite() || !c2x.isFinite() || !c2y.isFinite() ||
                    !x.isFinite() || !y.isFinite()
                ) {
                    return
                }
                path.cubicTo(c1x, c1y, c2x, c2y, x, y)
            }
        }
    }
    if (shape.closed) {
        path.close()
        shape.paint.fill?.let { fill ->
            drawPath(path = path, color = fill.resolve(currentTint), style = Fill)
        }
    }
    strokeInfo?.let { (strokeColor, stroke) ->
        val resolved = strokeColor.resolve(currentTint)
        drawPath(path = path, color = resolved, style = stroke)
        if (arrow != null) {
            path.rewind()
            path.moveTo(arrow.tipX, arrow.tipY)
            path.lineTo(arrow.leftX, arrow.leftY)
            path.lineTo(arrow.rightX, arrow.rightY)
            path.close()
            drawPath(path = path, color = resolved, style = Fill)
        }
    }
}

private fun ScenePaint.toStrokeStyle(unit: Float, roundOpen: Boolean): Pair<SceneColor, Stroke>? {
    val color = stroke ?: return null
    val width = strokeWidth * unit
    if (!width.isFinite() || width <= 0f) return null
    val effect = if (dashOn != null && dashOff != null) {
        val on = dashOn * unit
        val off = dashOff * unit
        if (on.isFinite() && off.isFinite() && on > 0f && off > 0f) {
            PathEffect.dashPathEffect(floatArrayOf(on, off))
        } else {
            null
        }
    } else {
        null
    }
    val cap = if (roundOpen && effect == null) StrokeCap.Round else StrokeCap.Butt
    val join = if (roundOpen && effect == null) StrokeJoin.Round else StrokeJoin.Miter
    return color to Stroke(width = width, cap = cap, join = join, pathEffect = effect)
}

/** Pre-splits [SceneShape.TextShape.content] lines once per [scene] so drawing does not split every frame. */
internal fun preSplitTextLines(scene: SceneData): List<List<String>> =
    scene.shapes.map { shape ->
        if (shape is SceneShape.TextShape && shape.content.isNotBlank()) {
            shape.content.split('\n')
        } else {
            emptyList()
        }
    }

private fun DrawScope.drawSceneText(
    shape: SceneShape.TextShape,
    lines: List<String>,
    frame: VectorFrame,
    currentTint: Color,
    paint: Paint,
    fontMetrics: Paint.FontMetrics,
    typefaceCache: MutableMap<Pair<Boolean, Int>, Typeface>,
) {
    if (lines.isEmpty()) return
    val sizePx = shape.size * frame.unit
    if (!sizePx.isFinite() || sizePx < 2f) return
    val ax = frame.mapX(shape.x)
    val ay = frame.mapY(shape.y)
    if (!ax.isFinite() || !ay.isFinite()) return

    val lineH = sizePx * VECTOR_LINE_HEIGHT
    val blockH = lineH * lines.size
    val top = ay - blockH / 2f
    if (top > size.height || top + blockH < 0f) return

    paint.typeface = typefaceCache.getOrPut(shape.mono to shape.weight.androidWeight) {
        val baseFamily = if (shape.mono) Typeface.MONOSPACE else Typeface.DEFAULT
        Typeface.create(baseFamily, shape.weight.androidWeight, false)
    }
    paint.textSize = sizePx.coerceAtMost(256f * frame.unit.coerceAtLeast(1f))
    paint.color = shape.color.resolve(currentTint).toArgb()
    paint.textAlign = when (shape.align) {
        SceneAlign.Start -> Paint.Align.LEFT
        SceneAlign.Center -> Paint.Align.CENTER
        SceneAlign.End -> Paint.Align.RIGHT
    }

    paint.getFontMetrics(fontMetrics)
    val baselineOffset = -(fontMetrics.ascent + fontMetrics.descent) / 2f
    val native = drawContext.canvas.nativeCanvas
    for (i in lines.indices) {
        val line = lines[i]
        if (line.isEmpty()) continue
        val rowCenterY = top + (i + 0.5f) * lineH
        native.drawText(line, ax, rowCenterY + baselineOffset, paint)
    }
}
