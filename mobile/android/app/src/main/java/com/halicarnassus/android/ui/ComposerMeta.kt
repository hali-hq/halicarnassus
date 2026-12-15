package com.halicarnassus.android.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.outlined.Check
import androidx.compose.material.icons.outlined.SmartToy
import androidx.compose.material3.BottomSheetDefaults
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Machine
import com.halicarnassus.core.ContextInfo
import com.halicarnassus.core.AccountInfo
import com.halicarnassus.core.ContextLevel
import com.halicarnassus.core.ModelInfo
import com.halicarnassus.core.ThreadInfo
import kotlin.math.roundToInt

// ---- Labels (as the desktop composer writes them; unit-tested) ---------------------

/** Compact token count, as the desktop's: 980, 21.1k, 967k, 1M, 1.5M. */
fun formatTokens(tokens: Long): String {
    fun oneDecimal(n: Double): String = String.format(java.util.Locale.ROOT, "%.1f", n).removeSuffix(".0")
    return when {
        tokens < 1_000 -> tokens.coerceAtLeast(0).toString()
        tokens < 100_000 -> "${oneDecimal(tokens / 1e3)}k"
        tokens < 1_000_000 -> "${tokens / 1_000}k"
        else -> "${oneDecimal(tokens / 1e6)}M"
    }
}

/** "xhigh" → "Extra high", "medium" → "Medium". */
fun effortLabel(effort: String): String = when (effort) {
    "xhigh" -> "Extra high"
    "max" -> "Max"
    else -> effort.replaceFirstChar { it.uppercase() }
}

/** The model chip's text: "Opus 5.5 · Medium", or the name alone for a model without effort. */
fun modelChipLabel(name: String?, effort: String?, fallback: String): String {
    val model = name?.takeIf { it.isNotBlank() } ?: fallback
    return if (effort.isNullOrBlank()) model else "$model · ${effortLabel(effort)}"
}

/** A whole percentage of the window, 0 to 100. */
fun contextPercent(fraction: Float): Int = (fraction.coerceIn(0f, 1f) * 100).roundToInt()

/** One slice's share of the window: "12%", or "<1%" for a sliver; "0%" without a window. */
fun shareLabel(tokens: Long, max: Long): String {
    if (max <= 0) return "0%"
    val p = tokens.toDouble() / max * 100
    return if (tokens > 0 && p < 1) "<1%" else "${p.roundToInt()}%"
}

/** Whether `model` is the one the thread runs (by the id the Mac lists it under), on its account. */
fun isCurrentModel(thread: ThreadInfo, model: ModelInfo): Boolean =
    model.value == (thread.modelId ?: thread.model) &&
        (model.account == null || model.account.id == thread.account?.id)

/**
 * The account choosing `model` moves the thread to, if another than its own. On
 * another provider the same id is another account, so it goes along.
 */
fun accountChange(thread: ThreadInfo, model: ModelInfo): String? =
    model.account?.id?.takeIf { it != thread.account?.id || model.provider != thread.provider }

/**
 * Whether choosing `model` moves a started thread to another account, so the
 * user is asked first, as on the desktop.
 */
fun movesAccount(thread: ThreadInfo, model: ModelInfo): Boolean =
    thread.started && thread.account != null && model.provider == thread.provider &&
        accountChange(thread, model) != null

/** Whether choosing `model` asks first: a handover, or a move to another account. */
fun asksFirst(thread: ThreadInfo, model: ModelInfo): Boolean =
    needsHandover(thread, model) || movesAccount(thread, model)

/**
 * Whether choosing `model` hands the thread over to another provider, so the user is
 * asked first: the thread has had a session, and the model is another provider's
 * (so never the one it runs). An older Mac names no provider: no question, and its
 * refusal shows instead.
 */
fun needsHandover(thread: ThreadInfo, model: ModelInfo): Boolean {
    val from = thread.provider ?: return false
    return thread.started && model.provider != from
}

/**
 * The models by provider, then account and group where they have them, under one heading each
 * ("Claude Code · Work", "Pi · OpenRouter"), keeping the Mac's order.
 */
fun byProvider(models: List<ModelInfo>): List<Pair<String, List<ModelInfo>>> =
    models.groupBy { m -> listOfNotNull(m.provider, m.account?.name, m.group).joinToString(" · ") }.toList()

/** The icon a provider heading shows: its models' provider's, else the neutral `bot` (an older Mac). */
fun providerIcon(models: List<ModelInfo>): String = models.firstNotNullOfOrNull { it.icon } ?: "bot"

// ---- Colors -----------------------------------------------------------------------

/** Calm until auto-compaction (or the limit) gets close, as on the desktop. */
@Composable
private fun levelColor(level: ContextLevel): Color {
    val colors = HalTheme.colors
    return when (level) {
        ContextLevel.CALM -> colors.textMuted
        ContextLevel.WARNING -> colors.warning
        ContextLevel.DANGER -> colors.danger
    }
}

/**
 * A stable color per context category, from the theme's chart series as the desktop
 * picks them (`context_category_color`); unknown ones take the rest by position.
 */
@Composable
private fun categoryColor(id: String, ix: Int): Color {
    val series = HalTheme.colors.series
    val slot = when (id) {
        "messages" -> 0
        "system_tools" -> 1
        "mcp_tools" -> 6
        "custom_agents" -> 2
        "memory_files" -> 3
        "skills" -> 5
        "system_prompt" -> 7
        else -> listOf(4, 2, 3, 6)[ix % 4]
    }
    return series[slot % series.size]
}

// ---- Toolbar controls ---------------------------------------------------------------

/**
 * The model (and effort) in the composer's toolbar; tap to switch. Where "Opus 5.5 ·
 * Medium" doesn't fit (a narrow phone mid-turn), the model's name alone: the effort
 * gives way before the name is cut.
 */
@Composable
fun ModelChip(thread: ThreadInfo, onClick: () -> Unit, modifier: Modifier = Modifier) =
    ModelChip(thread.modelName, thread.effort, onClick, modifier, thread.account)

/**
 * [ModelChip] for a model by name and effort (a new thread's, before it has one).
 * `account`: the Claude account it runs on, whose initials follow the arrow.
 */
@Composable
fun ModelChip(
    name: String?,
    effort: String?,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    account: AccountInfo? = null,
) {
    val colors = HalTheme.colors
    val fallback = stringResource(R.string.model_default)
    val full = modelChipLabel(name, effort, fallback)
    val short = modelChipLabel(name, null, fallback)
    val cd = stringResource(R.string.composer_model_cd, full) +
        (account?.let { ". " + stringResource(R.string.account_cd, it.name) } ?: "")
    val shape = HalTheme.shapes.item
    val style = MaterialTheme.typography.labelLarge
    val measurer = rememberTextMeasurer()
    BoxWithConstraints(modifier) {
        // Padding and the arrow: 6 + 2 + 2 + 16, and the badge's 2 + 22 (or more) + 4.
        val badge = if (account == null) 0.dp else (28 + 6 * (account.initials.length - 1).coerceAtLeast(0)).dp
        val room = constraints.maxWidth - with(LocalDensity.current) { (26.dp + badge).roundToPx() }
        val label = if (full == short || measurer.measure(full, style).size.width <= room) full else short
        ModelChipBody(label, cd, shape, style, colors.textMuted, colors.textFaint, onClick, account)
    }
}

@Composable
private fun ModelChipBody(
    label: String,
    cd: String,
    shape: Shape,
    style: TextStyle,
    textColor: Color,
    arrowColor: Color,
    onClick: () -> Unit,
    account: AccountInfo?,
) {
    Row(
        Modifier
            .clip(shape)
            .clickable(role = Role.Button, onClick = onClick)
            .semantics(mergeDescendants = true) { contentDescription = cd }
            .heightIn(min = 40.dp)
            .padding(start = 6.dp, end = 2.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        Text(
            label,
            style = style,
            color = textColor,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f, fill = false),
        )
        Icon(
            Icons.Filled.KeyboardArrowDown,
            contentDescription = null,
            modifier = Modifier.size(16.dp),
            tint = arrowColor,
        )
        account?.let { AccountBadge(it.initials, Modifier.padding(start = 2.dp, end = 4.dp)) }
    }
}

/** A Claude account's initials in a small chip, as the desktop's composer draws them. */
@Composable
fun AccountBadge(initials: String, modifier: Modifier = Modifier) {
    val colors = HalTheme.colors
    Box(
        modifier
            .widthIn(min = 22.dp)
            .clip(RoundedCornerShape(5.dp))
            .background(colors.accentSoft)
            .padding(horizontal = 5.dp, vertical = 1.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(initials, style = MaterialTheme.typography.labelSmall, color = colors.accent, maxLines = 1)
    }
}

/**
 * How full the context window is, as a ring that fills clockwise from 12 o'clock;
 * neutral, then amber and red near auto-compaction (as the desktop's meter). Tap for
 * the breakdown.
 */
@Composable
fun ContextRing(context: ContextInfo, onClick: () -> Unit) {
    val colors = HalTheme.colors
    val percent = contextPercent(context.fraction)
    val cd = stringResource(R.string.composer_context_cd, percent)
    val fill = levelColor(context.level)
    val track = colors.border
    val sweep = context.fraction.coerceIn(0f, 1f) * 360f
    Box(
        Modifier
            .size(40.dp)
            .clip(HalTheme.shapes.pill)
            .clickable(role = Role.Button, onClick = onClick)
            .semantics { contentDescription = cd },
        contentAlignment = Alignment.Center,
    ) {
        Canvas(Modifier.size(32.dp)) {
            val stroke = 2.5.dp.toPx()
            val inset = stroke / 2
            val arcSize = Size(size.width - stroke, size.height - stroke)
            val topLeft = Offset(inset, inset)
            drawArc(track, 0f, 360f, useCenter = false, topLeft = topLeft, size = arcSize, style = Stroke(stroke))
            if (sweep > 0f) {
                drawArc(
                    fill, -90f, sweep.coerceAtLeast(6f), useCenter = false,
                    topLeft = topLeft, size = arcSize, style = Stroke(stroke, cap = StrokeCap.Round),
                )
            }
        }
        // The number inside: a gauge, not a spinner. Fixed dp-derived size so large font scales don't clip the ring.
        val density = LocalDensity.current
        Text(
            "$percent",
            style = MaterialTheme.typography.labelSmall.copy(
                fontSize = with(density) { 11.dp.toSp() },
                lineHeight = with(density) { 11.dp.toSp() },
            ),
            color = if (context.level == ContextLevel.CALM) colors.textMuted else fill,
            maxLines = 1,
        )
    }
}

// ---- Sheets -----------------------------------------------------------------------

/**
 * A bottom sheet in Hali's colors. `pinned` stays in view above the scrolling
 * `content` (an error the user must see whatever they've scrolled to); `footer`,
 * when given, stays pinned below it (so controls like effort never need scrolling).
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun HalSheet(
    onDismiss: () -> Unit,
    pinned: @Composable ColumnScope.() -> Unit = {},
    footer: (@Composable ColumnScope.() -> Unit)? = null,
    scrollState: ScrollState = rememberScrollState(),
    content: @Composable ColumnScope.() -> Unit,
) {
    val colors = HalTheme.colors
    @Suppress("DEPRECATION")
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = colors.menuBg,
        contentColor = colors.text,
        shape = HalTheme.shapes.sheetTop,
        dragHandle = { BottomSheetDefaults.DragHandle(color = colors.borderStrong) },
    ) {
        Column(
            Modifier.fillMaxWidth().padding(horizontal = 16.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
            content = pinned,
        )
        Column(
            Modifier
                .fillMaxWidth()
                .weight(1f, fill = false)
                .verticalScroll(scrollState)
                .padding(horizontal = 16.dp)
                .padding(top = 8.dp, bottom = if (footer == null) 20.dp else 8.dp)
                .then(if (footer == null) Modifier.navigationBarsPadding() else Modifier),
            verticalArrangement = Arrangement.spacedBy(8.dp),
            content = content,
        )
        if (footer != null) {
            Column(
                Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp)
                    .padding(bottom = 20.dp)
                    .navigationBarsPadding(),
                verticalArrangement = Arrangement.spacedBy(8.dp),
                content = footer,
            )
        }
    }
}

@Composable
internal fun SheetHeading(text: String, modifier: Modifier = Modifier) {
    Text(
        text,
        style = MaterialTheme.typography.titleLarge,
        color = HalTheme.colors.text,
        modifier = modifier.semantics { heading() },
    )
}

/**
 * Switch the thread's model and effort, as the desktop composer's model menu does.
 * `models`: the Mac's for the thread's folder, `null` while they're read (the view
 * model reads them when it opens the sheet; Retry reads them again).
 */
@Composable
fun ModelSheet(
    thread: ThreadInfo,
    models: List<ModelInfo>?,
    error: String?,
    onRetry: () -> Unit,
    onModel: (ModelInfo) -> Unit,
    onEffort: (String) -> Unit,
    onDismiss: () -> Unit,
    handover: Handover? = null,
    handingOver: Boolean = false,
    onHandover: () -> Unit = {},
    onCancelHandover: () -> Unit = {},
    machine: Machine? = null,
) = ModelSheet(
    selected = { isCurrentModel(thread, it) },
    moving = handover?.takeIf { movesAccount(thread, it.model) }?.let { if (thread.running) Moving.Running else Moving.Idle },
    modelName = thread.modelName,
    effortLevels = thread.effortLevels,
    effort = thread.effort,
    models = models,
    error = error,
    onRetry = onRetry,
    onModel = onModel,
    onEffort = onEffort,
    onDismiss = onDismiss,
    handover = handover,
    handingOver = handingOver,
    onHandover = onHandover,
    onCancelHandover = onCancelHandover,
    machine = machine,
)

/**
 * [ModelSheet] for any model choice: `selected` says which of `models` is chosen,
 * `effortLevels` and `effort` are the chosen model's (a new thread's, say).
 * With a `handover` to ask about, the sheet asks it in place of the list:
 * `onHandover` confirms, `onCancelHandover` (or system back) returns to the list.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun ModelSheet(
    selected: (ModelInfo) -> Boolean,
    modelName: String?,
    effortLevels: List<String>,
    effort: String?,
    models: List<ModelInfo>?,
    error: String?,
    onRetry: () -> Unit,
    onModel: (ModelInfo) -> Unit,
    onEffort: (String) -> Unit,
    onDismiss: () -> Unit,
    handover: Handover? = null,
    handingOver: Boolean = false,
    onHandover: () -> Unit = {},
    onCancelHandover: () -> Unit = {},
    moving: Moving? = null,
    /** Draws each provider heading's icon; none: no icons. */
    machine: Machine? = null,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    // The list and the question share the sheet's scroll: each starts at its top.
    val scroll = rememberScrollState()
    val asking = handover != null
    LaunchedEffect(asking) { scroll.scrollTo(0) }
    // No model yet (they're coming, or didn't): no effort to speak of.
    val showEffort = handover == null && !(models == null && modelName == null && effortLevels.isEmpty())
    HalSheet(
        onDismiss,
        pinned = {
            val to = handover?.model?.account?.name.orEmpty()
            SheetHeading(
                if (handover != null && moving != null) {
                    stringResource(if (moving == Moving.Running) R.string.move_title_running else R.string.move_title, to)
                } else if (handover != null) {
                    stringResource(R.string.handover_title, handover.model.provider)
                } else {
                    stringResource(R.string.model_sheet_title)
                },
                // TalkBack hears the sheet turn into the question; "Model" stays quiet.
                if (asking) Modifier.semantics { liveRegion = LiveRegionMode.Polite } else Modifier,
            )
            error?.let {
                Text(
                    if (models == null) stringResource(R.string.model_sheet_failed, it) else it,
                    style = MaterialTheme.typography.bodyMedium,
                    color = colors.danger,
                    modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                )
            }
        },
        footer = if (showEffort) {
            {
                HorizontalDivider(color = colors.border, modifier = Modifier.padding(vertical = 4.dp))
                Text(
                    stringResource(R.string.model_sheet_effort),
                    style = MaterialTheme.typography.titleMedium,
                    color = colors.text,
                    modifier = Modifier.semantics { heading() },
                )
                if (effortLevels.isEmpty()) {
                    Text(
                        stringResource(
                            R.string.model_sheet_no_effort,
                            modelName?.takeIf { it.isNotBlank() } ?: stringResource(R.string.model_default),
                        ),
                        style = MaterialTheme.typography.bodyMedium,
                        color = colors.textMuted,
                    )
                } else {
                    FlowRow(
                        Modifier.selectableGroup(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        effortLevels.forEach { level ->
                            val isSelected = level == effort
                            EffortChip(effortLabel(level), isSelected) {
                                HalHaptics.click(view)
                                if (!isSelected) onEffort(level)
                            }
                        }
                    }
                }
            }
        } else {
            null
        },
        scrollState = scroll,
    ) {
        when {
            handover != null -> HandoverQuestion(handover, moving != null, handingOver, onHandover, onCancelHandover)
            models == null && error != null -> TextButton(onClick = onRetry) {
                Text(stringResource(R.string.model_sheet_retry), color = colors.accent)
            }
            models == null -> Row(
                Modifier.padding(vertical = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                PulsingDot(size = 8.dp)
                Text(
                    stringResource(R.string.model_sheet_loading),
                    style = MaterialTheme.typography.bodyMedium,
                    color = colors.textMuted,
                )
            }
            else -> {
                val groups = remember(models) { byProvider(models) }
                Column(Modifier.selectableGroup()) {
                    groups.forEach { (provider, list) ->
                        if (groups.size > 1) {
                            Row(
                                Modifier.padding(start = 4.dp, top = 8.dp, bottom = 4.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                if (machine != null) {
                                    PanelIcon(
                                        machine,
                                        providerIcon(list),
                                        tint = colors.textFaint,
                                        size = 14.dp,
                                        fallback = Icons.Outlined.SmartToy,
                                    )
                                }
                                Text(
                                    provider,
                                    style = MaterialTheme.typography.labelLarge,
                                    color = colors.textFaint,
                                )
                            }
                        }
                        list.forEach { m ->
                            val isSelected = selected(m)
                            ModelRow(m, isSelected) {
                                HalHaptics.click(view)
                                // Already on it: nothing to ask the Mac.
                                if (!isSelected) onModel(m)
                            }
                        }
                    }
                }
            }
        }
    }
}

/** A move to another account the model sheet asks about, and whether it stops a reply. */
enum class Moving { Idle, Running }

/** Asks before handing the thread over (or moving it to another account): Hand over or Cancel. */
@Composable
private fun HandoverQuestion(
    handover: Handover,
    move: Boolean,
    busy: Boolean,
    onHandover: () -> Unit,
    onCancel: () -> Unit,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val shape = HalTheme.shapes.control
    // In the sheet's own window, so back reaches it before the sheet closes. While the
    // handover is out it does nothing: back must neither close the sheet nor return to
    // the list, or the handover lands behind it with its refusal unseen.
    BackHandler { if (!busy) onCancel() }
    val busyLabel = stringResource(if (move) R.string.move_busy else R.string.handover_busy)
    Button(
        onClick = {
            HalHaptics.confirm(view)
            onHandover()
        },
        enabled = !busy,
        shape = shape,
        colors = ButtonDefaults.buttonColors(
            containerColor = colors.accent,
            contentColor = colors.appBg,
            disabledContainerColor = colors.surfaceHover,
            disabledContentColor = colors.textFaint,
        ),
        modifier = Modifier
            .padding(top = 8.dp)
            .fillMaxWidth()
            .heightIn(min = 48.dp)
            .semantics { if (busy) stateDescription = busyLabel },
    ) {
        if (busy) {
            PulsingDot(size = 8.dp)
            Spacer(Modifier.width(10.dp))
        }
        Text(
            if (move) {
                stringResource(R.string.move_confirm, handover.model.account?.name.orEmpty())
            } else {
                stringResource(R.string.handover_confirm, handover.model.displayName)
            },
            textAlign = TextAlign.Center,
        )
    }
    TextButton(
        onClick = onCancel,
        enabled = !busy,
        shape = shape,
        modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
    ) {
        Text(stringResource(R.string.action_cancel), color = if (busy) colors.textFaint else colors.textMuted)
    }
}

@Composable
private fun ModelRow(model: ModelInfo, selected: Boolean, onClick: () -> Unit) =
    SheetOptionRow(model.displayName, "", selected, onClick)

/** A choice in a sheet: its name, a line or two on what it does, and a check when chosen. */
@Composable
internal fun SheetOptionRow(
    title: String,
    description: String,
    selected: Boolean,
    onClick: () -> Unit,
    titleColor: Color = HalTheme.colors.text,
) {
    val colors = HalTheme.colors
    val shape = HalTheme.shapes.control
    Row(
        Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(if (selected) colors.accentSoft else Color.Transparent)
            .selectable(selected = selected, role = Role.RadioButton, onClick = onClick)
            .heightIn(min = 56.dp)
            .padding(horizontal = 12.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Column(Modifier.weight(1f)) {
            Text(
                title,
                style = MaterialTheme.typography.bodyLarge,
                color = titleColor,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (description.isNotBlank()) {
                Text(
                    description,
                    style = MaterialTheme.typography.bodySmall,
                    color = colors.textFaint,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        if (selected) {
            Icon(Icons.Outlined.Check, contentDescription = null, tint = colors.accent, modifier = Modifier.size(22.dp))
        }
    }
}

@Composable
private fun EffortChip(label: String, selected: Boolean, onClick: () -> Unit) {
    val colors = HalTheme.colors
    val shape = HalTheme.shapes.control
    Surface(
        color = if (selected) colors.accentSoft else Color.Transparent,
        shape = shape,
        border = BorderStroke(1.dp, if (selected) colors.accent else colors.border),
        modifier = Modifier
            .clip(shape)
            .selectable(selected = selected, role = Role.RadioButton, onClick = onClick),
    ) {
        Box(
            Modifier.heightIn(min = 44.dp).padding(horizontal = 14.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                label,
                style = MaterialTheme.typography.labelLarge,
                color = if (selected) colors.text else colors.textMuted,
            )
        }
    }
}

/** The `/context` breakdown: a stacked bar, then a row per category, as on the desktop. */
@Composable
fun ContextSheet(context: ContextInfo, onDismiss: () -> Unit) {
    val colors = HalTheme.colors
    val max = context.maxTokens
    HalSheet(onDismiss) {
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.Bottom) {
            SheetHeading(stringResource(R.string.context_sheet_title), Modifier.weight(1f))
            Text(
                stringResource(R.string.context_sheet_used, formatTokens(context.totalTokens), formatTokens(max)),
                style = MaterialTheme.typography.labelLarge,
                color = colors.textMuted,
                modifier = Modifier.padding(bottom = 3.dp),
            )
        }
        val used = context.used.mapIndexed { ix, slice -> slice to categoryColor(slice.id, ix) }
        val share = { tokens: Long -> (tokens.toFloat() / max.coerceAtLeast(1)).coerceIn(0f, 1f) }
        // Full but not broken down (an agent that only says the total): the total alone.
        val parts = used.map { (slice, color) -> share(slice.tokens) to color }
            .ifEmpty { if (context.totalTokens > 0) listOf(context.fraction to colors.accent) else emptyList() }
            .filter { it.first > 0f }
        val buffer = share(context.bufferTokens)
        Row(
            Modifier
                .fillMaxWidth()
                .height(10.dp)
                .clip(HalTheme.shapes.pill)
                .background(colors.surfaceHover),
        ) {
            parts.forEach { (w, color) -> Box(Modifier.fillMaxHeight().weight(w).background(color)) }
            val rest = 1f - parts.sumOf { it.first.toDouble() }.toFloat() - buffer
            if (rest > 0f) Spacer(Modifier.weight(rest))
            if (buffer > 0f) Box(Modifier.fillMaxHeight().weight(buffer).background(colors.borderStrong))
        }
        val percent = shareLabel(context.totalTokens, max)
        Text(
            context.autoCompactAt?.let {
                stringResource(R.string.context_sheet_compacts_at, percent, formatTokens(it))
            } ?: stringResource(R.string.context_sheet_compact_off, percent),
            style = MaterialTheme.typography.bodySmall,
            color = colors.textFaint,
        )
        HorizontalDivider(color = colors.border)
        Column {
            used.forEach { (slice, color) ->
                ContextRow(color, slice.name, slice.tokens, max)
                if (slice.id == "messages") {
                    context.messageParts.forEach { part -> ContextRow(null, part.name, part.tokens, max, nested = true) }
                }
            }
            if (context.bufferTokens > 0) {
                ContextRow(colors.borderStrong, stringResource(R.string.context_buffer), context.bufferTokens, max)
            }
            context.freeTokens?.let { free ->
                ContextRow(colors.surfaceHover, stringResource(R.string.context_free), free, max, outlined = true)
            }
        }
    }
}

@Composable
private fun ContextRow(
    swatch: Color?,
    name: String,
    tokens: Long,
    max: Long,
    nested: Boolean = false,
    outlined: Boolean = false,
) {
    val colors = HalTheme.colors
    Row(
        Modifier
            .fillMaxWidth()
            .semantics(mergeDescendants = true) {}
            .heightIn(min = if (nested) 32.dp else 40.dp)
            .padding(start = if (nested) 22.dp else 0.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        if (swatch != null) {
            val shape = HalTheme.shapes.badge
            Box(
                Modifier
                    .size(12.dp)
                    .clip(shape)
                    .background(swatch)
                    // A swatch as pale as the sheet still reads as one.
                    .then(if (outlined) Modifier.border(1.dp, colors.border, shape) else Modifier),
            )
        }
        Text(
            name,
            style = if (nested) MaterialTheme.typography.bodySmall else MaterialTheme.typography.bodyMedium,
            color = if (nested) colors.textFaint else colors.textMuted,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
        )
        Text(
            formatTokens(tokens),
            style = MaterialTheme.typography.bodyMedium,
            color = if (nested) colors.textMuted else colors.text,
        )
        Text(
            shareLabel(tokens, max),
            style = MaterialTheme.typography.bodySmall,
            color = colors.textFaint,
            textAlign = TextAlign.End,
            modifier = Modifier.width(44.dp),
        )
    }
}
