package com.halicarnassus.android.ui

import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithCache
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.AlignmentLine
import androidx.compose.ui.layout.FirstBaseline
import androidx.compose.ui.layout.IntrinsicMeasurable
import androidx.compose.ui.layout.IntrinsicMeasureScope
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.layout.Measurable
import androidx.compose.ui.layout.MeasurePolicy
import androidx.compose.ui.layout.MeasureResult
import androidx.compose.ui.layout.MeasureScope
import androidx.compose.ui.layout.ParentDataModifier
import androidx.compose.ui.layout.Placeable
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.cos
import kotlin.math.max
import kotlin.math.roundToInt
import kotlin.math.sin

enum class FlexDirection { Row, Column }

enum class FlexAlign { Start, Center, End, Stretch, Baseline }

enum class FlexJustify { Start, Center, End, Between, Around }

/** Absolute positioning insets in dp; null means unset on that edge. */
@Immutable
data class AbsoluteInsets(
    val top: Dp? = null,
    val right: Dp? = null,
    val bottom: Dp? = null,
    val left: Dp? = null,
)

/** Per-child flex & positioning metadata attached via [Modifier.flexChild]. */
@Immutable
data class FlexChildData(
    val grow: Float = 0f,
    val shrink: Float = 1f,
    val alignSelf: FlexAlign? = null,
    val absolute: AbsoluteInsets? = null,
    val stretchCross: Boolean = false,
)

private class FlexChildModifier(private val data: FlexChildData) : ParentDataModifier {
    override fun Density.modifyParentData(parentData: Any?): Any = data

    override fun equals(other: Any?): Boolean = other is FlexChildModifier && other.data == data
    override fun hashCode(): Int = data.hashCode()
}

fun Modifier.flexChild(data: FlexChildData): Modifier = this.then(FlexChildModifier(data))

/**
 * Single-pass flex container for plugin UI trees (`UiTree`): supports Row and
 * Column directions, `gap`, `grow`, `shrink` (keeping `flex_none` / `shrink=0`
 * children intact on overflow), `justify` (preserving `gap` as minimum spacing
 * for `Between`/`Around`), `alignItems`/`alignSelf` (including `Stretch` and
 * `Baseline`), and `position: absolute` overlay children in the same box.
 */
@Composable
fun UiFlexLayout(
    direction: FlexDirection,
    modifier: Modifier = Modifier,
    gap: Dp = 0.dp,
    alignItems: FlexAlign = FlexAlign.Stretch,
    justify: FlexJustify = FlexJustify.Start,
    content: @Composable () -> Unit,
) {
    val policy = remember(direction, gap, alignItems, justify) {
        FlexMeasurePolicy(direction, gap, alignItems, justify)
    }
    Layout(content = content, modifier = modifier, measurePolicy = policy)
}

private data class FlexMeasurePolicy(
    val direction: FlexDirection,
    val gap: Dp,
    val alignItems: FlexAlign,
    val justify: FlexJustify,
) : MeasurePolicy {
    private val isRow get() = direction == FlexDirection.Row

    override fun MeasureScope.measure(
        measurables: List<Measurable>,
        constraints: Constraints,
    ): MeasureResult {
        if (measurables.isEmpty()) {
            return layout(constraints.minWidth, constraints.minHeight) {}
        }

        val flowIndices = ArrayList<Int>(measurables.size)
        val absIndices = ArrayList<Int>()
        val datas = Array(measurables.size) { i ->
            (measurables[i].parentData as? FlexChildData) ?: FlexChildData()
        }
        for (i in measurables.indices) {
            if (datas[i].absolute != null) absIndices.add(i) else flowIndices.add(i)
        }

        val gapPx = gap.roundToPx().coerceAtLeast(0)
        val totalGap = if (flowIndices.size > 1) gapPx * (flowIndices.size - 1) else 0

        val mainMin = if (isRow) constraints.minWidth else constraints.minHeight
        val mainMax = if (isRow) constraints.maxWidth else constraints.maxHeight
        val crossMin = if (isRow) constraints.minHeight else constraints.minWidth
        val crossMax = if (isRow) constraints.maxHeight else constraints.maxWidth
        val hasFixedCross = crossMax != Constraints.Infinity && crossMin == crossMax

        val flowPlaceables = arrayOfNulls<Placeable>(flowIndices.size)

        fun childCrossMin(data: FlexChildData): Int {
            val align = data.alignSelf ?: alignItems
            return if (align == FlexAlign.Stretch && hasFixedCross && data.stretchCross) crossMax else 0
        }

        fun makeConstraints(minM: Int, maxM: Int, minC: Int, maxC: Int): Constraints {
            val cMinM = minM.coerceAtLeast(0)
            val cMaxM = maxM.coerceAtLeast(cMinM)
            val cMinC = minC.coerceAtLeast(0)
            val cMaxC = maxC.coerceAtLeast(cMinC)
            return if (isRow) {
                Constraints(cMinM, cMaxM, cMinC, cMaxC)
            } else {
                Constraints(cMinC, cMaxC, cMinM, cMaxM)
            }
        }

        fun Placeable.mainSize() = if (isRow) width else height
        fun Placeable.crossSize() = if (isRow) height else width

        // Split flow children into:
        // 1. Non-growing, non-shrinking (`grow == 0 && shrink == 0`, e.g. `flex_none` icons/buttons)
        // 2. Non-growing, shrinkable (`grow == 0 && shrink > 0`)
        // 3. Growing (`grow > 0`, e.g. `flex_1`)
        val rigidFlow = ArrayList<Int>()
        val shrinkableFlow = ArrayList<Int>()
        val weightedFlow = ArrayList<Int>()
        for (fi in flowIndices.indices) {
            val d = datas[flowIndices[fi]]
            when {
                d.grow > 0f -> weightedFlow.add(fi)
                d.shrink <= 0f -> rigidFlow.add(fi)
                else -> shrinkableFlow.add(fi)
            }
        }

        var usedMain = 0

        // 1. Rigid children measure first at their natural main size so they are never crushed.
        for (fi in rigidFlow) {
            val m = measurables[flowIndices[fi]]
            val d = datas[flowIndices[fi]]
            val p = m.measure(makeConstraints(0, mainMax, childCrossMin(d), crossMax))
            flowPlaceables[fi] = p
            usedMain += p.mainSize()
        }

        // 2. Shrinkable non-growing children: measure within remaining budget; if multiple
        //    shrinkable children would overflow, distribute available room proportionally.
        if (shrinkableFlow.isNotEmpty()) {
            if (mainMax == Constraints.Infinity) {
                for (fi in shrinkableFlow) {
                    val m = measurables[flowIndices[fi]]
                    val d = datas[flowIndices[fi]]
                    val p = m.measure(makeConstraints(0, Constraints.Infinity, childCrossMin(d), crossMax))
                    flowPlaceables[fi] = p
                    usedMain += p.mainSize()
                }
            } else if (shrinkableFlow.size == 1) {
                val fi = shrinkableFlow[0]
                val m = measurables[flowIndices[fi]]
                val d = datas[flowIndices[fi]]
                val avail = (mainMax - usedMain - totalGap).coerceAtLeast(0)
                val p = m.measure(makeConstraints(0, avail, childCrossMin(d), crossMax))
                flowPlaceables[fi] = p
                usedMain += p.mainSize()
            } else {
                val avail = (mainMax - usedMain - totalGap).coerceAtLeast(0)
                val crossHint = if (crossMax == Constraints.Infinity) Constraints.Infinity else crossMax
                val desired = IntArray(shrinkableFlow.size) { idx ->
                    val m = measurables[flowIndices[shrinkableFlow[idx]]]
                    if (isRow) m.maxIntrinsicWidth(crossHint) else m.maxIntrinsicHeight(crossHint)
                }
                val sumDesired = desired.sum()
                if (sumDesired <= avail) {
                    for (idx in shrinkableFlow.indices) {
                        val fi = shrinkableFlow[idx]
                        val m = measurables[flowIndices[fi]]
                        val d = datas[flowIndices[fi]]
                        val p = m.measure(makeConstraints(0, avail, childCrossMin(d), crossMax))
                        flowPlaceables[fi] = p
                        usedMain += p.mainSize()
                    }
                } else {
                    val overflow = sumDesired - avail
                    val totalShrinkWeight = shrinkableFlow.indices.sumOf { idx ->
                        (datas[flowIndices[shrinkableFlow[idx]]].shrink * desired[idx]).toDouble()
                    }.toFloat()
                    for (idx in shrinkableFlow.indices) {
                        val fi = shrinkableFlow[idx]
                        val m = measurables[flowIndices[fi]]
                        val d = datas[flowIndices[fi]]
                        val cut = if (totalShrinkWeight > 0f) {
                            (overflow * (d.shrink * desired[idx] / totalShrinkWeight)).roundToInt()
                        } else {
                            overflow / shrinkableFlow.size
                        }
                        val target = (desired[idx] - cut).coerceAtLeast(0)
                        val p = m.measure(makeConstraints(0, target, childCrossMin(d), crossMax))
                        flowPlaceables[fi] = p
                        usedMain += p.mainSize()
                    }
                }
            }
        }

        // 3. Growing children split remaining space according to `grow`.
        if (weightedFlow.isNotEmpty()) {
            val totalWeight = weightedFlow.sumOf { datas[flowIndices[it]].grow.toDouble() }.toFloat()
            if (mainMax == Constraints.Infinity) {
                for (fi in weightedFlow) {
                    val m = measurables[flowIndices[fi]]
                    val d = datas[flowIndices[fi]]
                    val p = m.measure(makeConstraints(0, Constraints.Infinity, childCrossMin(d), crossMax))
                    flowPlaceables[fi] = p
                    usedMain += p.mainSize()
                }
            } else {
                val freeMain = (mainMax - usedMain - totalGap).coerceAtLeast(0)
                var distributed = 0
                for (idx in weightedFlow.indices) {
                    val fi = weightedFlow[idx]
                    val m = measurables[flowIndices[fi]]
                    val d = datas[flowIndices[fi]]
                    val share = if (idx == weightedFlow.lastIndex) {
                        (freeMain - distributed).coerceAtLeast(0)
                    } else {
                        (freeMain * (d.grow / totalWeight)).roundToInt().coerceAtLeast(0)
                    }
                    distributed += share
                    val p = m.measure(makeConstraints(share, share, childCrossMin(d), crossMax))
                    flowPlaceables[fi] = p
                    usedMain += p.mainSize()
                }
            }
        }

        val placed = Array(flowIndices.size) { flowPlaceables[it]!! }
        val maxChildCross = placed.maxOfOrNull { it.crossSize() } ?: 0
        val contentMain = usedMain + totalGap

        val containerMain = when {
            mainMax != Constraints.Infinity &&
                (justify == FlexJustify.Between || justify == FlexJustify.Around || weightedFlow.isNotEmpty()) &&
                mainMin == mainMax -> mainMax
            else -> contentMain.coerceIn(mainMin, mainMax)
        }
        val containerCross = maxChildCross.coerceIn(crossMin, crossMax)

        val containerW = if (isRow) containerMain else containerCross
        val containerH = if (isRow) containerCross else containerMain

        // Baseline tracking for rows when any child uses Baseline alignment.
        var maxBaseline = 0
        if (isRow) {
            for (fi in placed.indices) {
                val align = datas[flowIndices[fi]].alignSelf ?: alignItems
                if (align == FlexAlign.Baseline) {
                    val bl = placed[fi][FirstBaseline]
                    if (bl != AlignmentLine.Unspecified) {
                        maxBaseline = max(maxBaseline, bl)
                    }
                }
            }
        }

        // 4. Measure absolute children against the resolved container box.
        val absPlaceables = Array(absIndices.size) { ai ->
            val idx = absIndices[ai]
            val m = measurables[idx]
            val ins = datas[idx].absolute!!
            val l = ins.left?.roundToPx()
            val r = ins.right?.roundToPx()
            val t = ins.top?.roundToPx()
            val b = ins.bottom?.roundToPx()
            val minW = if (l != null && r != null) (containerW - l - r).coerceAtLeast(0) else 0
            val maxW = if (l != null && r != null) minW else containerW
            val minH = if (t != null && b != null) (containerH - t - b).coerceAtLeast(0) else 0
            val maxH = if (t != null && b != null) minH else containerH
            m.measure(Constraints(minW, maxW, minH, maxH))
        }

        return layout(containerW, containerH) {
            val extraMain = (containerMain - contentMain).coerceAtLeast(0)
            var mainPos = when (justify) {
                FlexJustify.Start -> 0
                FlexJustify.Center -> extraMain / 2
                FlexJustify.End -> extraMain
                FlexJustify.Between -> 0
                FlexJustify.Around -> if (placed.isNotEmpty()) extraMain / (placed.size * 2) else 0
            }
            val stepExtra = when (justify) {
                FlexJustify.Between -> if (placed.size > 1) extraMain.toFloat() / (placed.size - 1) else 0f
                FlexJustify.Around -> if (placed.isNotEmpty()) extraMain.toFloat() / placed.size else 0f
                else -> 0f
            }

            var extraAccum = 0f
            for (fi in placed.indices) {
                val p = placed[fi]
                val align = datas[flowIndices[fi]].alignSelf ?: alignItems
                val crossPos = when (align) {
                    FlexAlign.Start, FlexAlign.Stretch -> 0
                    FlexAlign.Center -> (containerCross - p.crossSize()) / 2
                    FlexAlign.End -> containerCross - p.crossSize()
                    FlexAlign.Baseline -> {
                        if (isRow && maxBaseline > 0) {
                            val bl = p[FirstBaseline]
                            if (bl != AlignmentLine.Unspecified) {
                                (maxBaseline - bl).coerceAtLeast(0)
                            } else {
                                (containerCross - p.crossSize()) / 2
                            }
                        } else {
                            0
                        }
                    }
                }
                val mPos = mainPos + extraAccum.roundToInt()
                if (isRow) {
                    p.placeRelative(mPos, crossPos)
                } else {
                    p.placeRelative(crossPos, mPos)
                }
                mainPos += p.mainSize() + gapPx
                extraAccum += stepExtra
            }

            // Place absolute children on top of flow children.
            for (ai in absIndices.indices) {
                val p = absPlaceables[ai]
                val ins = datas[absIndices[ai]].absolute!!
                val l = ins.left?.roundToPx()
                val r = ins.right?.roundToPx()
                val t = ins.top?.roundToPx()
                val b = ins.bottom?.roundToPx()
                val x = when {
                    l != null -> l
                    r != null -> containerW - r - p.width
                    else -> 0
                }
                val y = when {
                    t != null -> t
                    b != null -> containerH - b - p.height
                    else -> 0
                }
                p.placeRelative(x, y)
            }
        }
    }

    override fun IntrinsicMeasureScope.minIntrinsicWidth(
        measurables: List<IntrinsicMeasurable>,
        height: Int,
    ): Int = intrinsicWidth(measurables, height, min = true)

    override fun IntrinsicMeasureScope.maxIntrinsicWidth(
        measurables: List<IntrinsicMeasurable>,
        height: Int,
    ): Int = intrinsicWidth(measurables, height, min = false)

    override fun IntrinsicMeasureScope.minIntrinsicHeight(
        measurables: List<IntrinsicMeasurable>,
        width: Int,
    ): Int = intrinsicHeight(measurables, width, min = true)

    override fun IntrinsicMeasureScope.maxIntrinsicHeight(
        measurables: List<IntrinsicMeasurable>,
        width: Int,
    ): Int = intrinsicHeight(measurables, width, min = false)

    private fun IntrinsicMeasureScope.intrinsicWidth(
        measurables: List<IntrinsicMeasurable>,
        height: Int,
        min: Boolean,
    ): Int {
        var flowCount = 0
        var total = 0
        var maxVal = 0
        for (i in measurables.indices) {
            val m = measurables[i]
            if ((m.parentData as? FlexChildData)?.absolute != null) continue
            flowCount++
            val w = if (min) m.minIntrinsicWidth(height) else m.maxIntrinsicWidth(height)
            if (isRow) {
                total += w
            } else if (w > maxVal) {
                maxVal = w
            }
        }
        if (flowCount == 0) return 0
        return if (isRow) {
            total + gap.roundToPx().coerceAtLeast(0) * (flowCount - 1)
        } else {
            maxVal
        }
    }

    private fun IntrinsicMeasureScope.intrinsicHeight(
        measurables: List<IntrinsicMeasurable>,
        width: Int,
        min: Boolean,
    ): Int {
        var flowCount = 0
        var total = 0
        var maxVal = 0
        for (i in measurables.indices) {
            val m = measurables[i]
            if ((m.parentData as? FlexChildData)?.absolute != null) continue
            flowCount++
            val h = if (min) m.minIntrinsicHeight(width) else m.maxIntrinsicHeight(width)
            if (isRow) {
                if (h > maxVal) maxVal = h
            } else {
                total += h
            }
        }
        if (flowCount == 0) return 0
        return if (isRow) {
            maxVal
        } else {
            total + gap.roundToPx().coerceAtLeast(0) * (flowCount - 1)
        }
    }
}

/**
 * Computes CSS linear-gradient endpoints for a box of [size] and CSS [angleDeg]
 * (`0°` = bottom→top, `90°` = left→right, `180°` = top→bottom).
 */
internal fun cssLinearGradientEndpoints(angleDeg: Float, size: Size): Pair<Offset, Offset> {
    val rad = angleDeg * (PI / 180.0)
    val dx = sin(rad).toFloat()
    val dy = -cos(rad).toFloat()
    val halfLen = (abs(dx) * size.width + abs(dy) * size.height) / 2f
    val cx = size.width / 2f
    val cy = size.height / 2f
    return Offset(cx - dx * halfLen, cy - dy * halfLen) to Offset(cx + dx * halfLen, cy + dy * halfLen)
}

/** Background linear gradient using CSS angle semantics (`Style::BgGradient`). */
fun Modifier.cssLinearGradientBackground(
    angleDeg: Float,
    startColor: Color,
    startAt: Float,
    endColor: Color,
    endAt: Float,
): Modifier {
    if (!angleDeg.isFinite() || !startAt.isFinite() || !endAt.isFinite()) return this
    val sAt = startAt.coerceIn(0f, 1f)
    val eAt = endAt.coerceIn(0f, 1f)
    return this.drawWithCache {
        val brush = if (size.width > 0f && size.height > 0f) {
            val (start, end) = cssLinearGradientEndpoints(angleDeg, size)
            Brush.linearGradient(
                colorStops = arrayOf(sAt to startColor, eAt to endColor),
                start = start,
                end = end,
            )
        } else {
            null
        }
        onDrawBehind {
            if (brush != null) {
                drawRect(brush = brush)
            }
        }
    }
}

/** Draws per-side borders (`border_t`, `border_r`, `border_b`, `border_l`). */
fun Modifier.sideBorders(
    top: Dp,
    right: Dp,
    bottom: Dp,
    left: Dp,
    color: Color,
): Modifier = this.drawWithContent {
    drawContent()
    val t = top.toPx()
    val r = right.toPx()
    val b = bottom.toPx()
    val l = left.toPx()
    if (t > 0f) {
        drawLine(color, Offset(0f, t / 2f), Offset(size.width, t / 2f), strokeWidth = t)
    }
    if (b > 0f) {
        val y = size.height - b / 2f
        drawLine(color, Offset(0f, y), Offset(size.width, y), strokeWidth = b)
    }
    if (l > 0f) {
        drawLine(color, Offset(l / 2f, 0f), Offset(l / 2f, size.height), strokeWidth = l)
    }
    if (r > 0f) {
        val x = size.width - r / 2f
        drawLine(color, Offset(x, 0f), Offset(x, size.height), strokeWidth = r)
    }
}
