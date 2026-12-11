package com.halicarnassus.android.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.os.Build
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.heightIn
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Check
import androidx.compose.material.icons.outlined.Close
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.width
import androidx.compose.material3.HorizontalDivider
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.material.icons.outlined.ContentCopy
import androidx.compose.material3.Icon
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import kotlinx.coroutines.delay
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.currentStateAsState
import com.halicarnassus.android.R
import com.halicarnassus.android.data.DetailKey
import com.halicarnassus.android.data.TranscriptState
import com.halicarnassus.core.DetailPart
import com.halicarnassus.core.DetailState
import com.halicarnassus.core.InputLine
import com.halicarnassus.core.InputView
import com.halicarnassus.core.LineKind
import com.halicarnassus.core.StepStatus
import com.halicarnassus.core.SubStepView
import com.halicarnassus.core.TodoStatus
import com.halicarnassus.core.TodoView
import com.halicarnassus.core.readSubSteps
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/** Lines or to-dos a row's box shows before "… N more", as the Mac's row does. */
private const val ROW_LINES = 40

/**
 * A tool's input read as the Mac's row reads it ([InputView]): a command, a
 * diff, a file's text, a checklist, a plan. Copy copies its [source].
 * [footnote]: why it ends early.
 */
@Composable
internal fun ReadableBox(
    view: InputView,
    label: String,
    source: String,
    modifier: Modifier = Modifier,
    footnote: String? = null,
) {
    val colors = HalTheme.colors
    val context = LocalContext.current
    val haptics = LocalView.current
    var copied by remember { mutableStateOf(false) }
    LaunchedEffect(copied) {
        if (copied) {
            delay(1500)
            copied = false
        }
    }
    Surface(
        color = colors.codeBg,
        contentColor = colors.text,
        shape = HalTheme.shapes.card,
        border = BorderStroke(1.dp, colors.border),
        modifier = modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(bottom = 8.dp)) {
            Row(
                Modifier.fillMaxWidth().padding(start = 12.dp, end = 6.dp, top = 4.dp, bottom = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    label,
                    style = MaterialTheme.typography.labelSmall,
                    color = colors.textFaint,
                    modifier = Modifier.weight(1f),
                )
                Row(
                    Modifier
                        .clip(HalTheme.shapes.item)
                        .clickable {
                            HalHaptics.confirm(haptics)
                            context.getSystemService(ClipboardManager::class.java)
                                ?.setPrimaryClip(ClipData.newPlainText(label, source))
                            // Android 13+ confirms a copy itself.
                            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) copied = true
                        }
                        .heightIn(min = 44.dp)
                        .padding(horizontal = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Icon(
                        if (copied) Icons.Outlined.Check else Icons.Outlined.ContentCopy,
                        contentDescription = null,
                        modifier = Modifier.size(15.dp),
                        tint = if (copied) colors.success else colors.textFaint,
                    )
                    Text(
                        stringResource(if (copied) R.string.action_copied else R.string.action_copy),
                        style = MaterialTheme.typography.labelSmall,
                        color = if (copied) colors.success else colors.textFaint,
                    )
                }
            }
            HorizontalDivider(color = colors.border)
            Spacer(Modifier.height(6.dp))
            when (view) {
                is InputView.Lines -> view.preview.forEach { InputLineText(it) }
                is InputView.Todos -> {
                    Column(Modifier.padding(horizontal = 12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        view.items.take(ROW_LINES).forEach { TodoRow(it) }
                    }
                    MoreLines(view.items.size)
                }
                is InputView.Plan -> Markdown(view.blocks, Modifier.padding(horizontal = 12.dp))
            }
            footnote?.let {
                Text(
                    it,
                    style = MaterialTheme.typography.bodySmall,
                    color = colors.textMuted,
                    modifier = Modifier.padding(horizontal = 12.dp).padding(top = 6.dp),
                )
            }
        }
    }
}

@Composable
private fun MoreLines(total: Int) {
    if (total <= ROW_LINES) return
    Text(
        stringResource(R.string.tool_more_lines, total - ROW_LINES),
        style = MaterialTheme.typography.bodySmall,
        color = HalTheme.colors.textFaint,
        modifier = Modifier.padding(horizontal = 12.dp, vertical = 2.dp),
    )
}

/** One line of a command, diff or file, coloured by its kind. */
@Composable
private fun InputLineText(line: InputLine) {
    val colors = HalTheme.colors
    if (line.kind == LineKind.GAP) {
        Spacer(Modifier.height(8.dp))
        return
    }
    if (line.kind == LineKind.MORE) {
        Text(
            stringResource(R.string.tool_more_lines, line.text.toIntOrNull() ?: 0),
            style = MaterialTheme.typography.bodySmall,
            color = colors.textFaint,
            modifier = Modifier.padding(horizontal = 12.dp, vertical = 2.dp),
        )
        return
    }
    val (fg, bg) = when (line.kind) {
        LineKind.ADDED -> colors.success to colors.diffAddBg
        LineKind.REMOVED -> colors.danger to colors.diffDelBg
        LineKind.HEADER -> colors.textFaint to Color.Transparent
        LineKind.COMMAND -> colors.text to Color.Transparent
        else -> colors.textMuted to Color.Transparent
    }
    Text(
        line.text,
        style = MaterialTheme.typography.bodySmall.copy(fontFamily = CodeFont),
        color = fg,
        modifier = Modifier.fillMaxWidth().background(bg).padding(horizontal = 12.dp),
    )
}

@Composable
private fun TodoRow(todo: TodoView) {
    val colors = HalTheme.colors
    val (mark, color, status) = when (todo.status) {
        TodoStatus.DONE -> Triple("☑", colors.textFaint, R.string.todo_done)
        TodoStatus.IN_PROGRESS -> Triple("◐", colors.accent, R.string.todo_in_progress)
        TodoStatus.PENDING -> Triple("☐", colors.textMuted, R.string.todo_pending)
    }
    val said = stringResource(status)
    Row(
        Modifier.semantics(mergeDescendants = true) { stateDescription = said },
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Text(
            mark,
            color = color,
            style = MaterialTheme.typography.bodyMedium,
            textAlign = TextAlign.Center,
            modifier = Modifier.width(20.dp).alignByBaseline().clearAndSetSemantics {},
        )
        Text(todo.text, color = color, style = MaterialTheme.typography.bodyMedium, modifier = Modifier.alignByBaseline())
    }
}

/** [view] full screen, in a lazy list for a long one, under [note] (why it ends early) if any. */
@Composable
internal fun ReadableViewer(view: InputView, note: String?) {
    val colors = HalTheme.colors
    note?.let {
        Text(
            it,
            style = MaterialTheme.typography.bodySmall,
            color = colors.textMuted,
            modifier = Modifier.fillMaxWidth().background(colors.warningSoft).padding(horizontal = 16.dp, vertical = 10.dp),
        )
    }
    val padding = PaddingValues(
        top = 10.dp,
        bottom = 10.dp + WindowInsets.navigationBars.asPaddingValues().calculateBottomPadding(),
    )
    SelectionContainer {
        when (view) {
            is InputView.Lines -> LazyColumn(Modifier.fillMaxSize().background(colors.codeBg), contentPadding = padding) {
                items(view.lines) { InputLineText(it) }
            }
            is InputView.Todos -> LazyColumn(
                Modifier.fillMaxSize().padding(horizontal = 16.dp),
                contentPadding = padding,
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                items(view.items) { TodoRow(it) }
            }
            is InputView.Plan -> Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp)) {
                Markdown(view.blocks)
                Spacer(Modifier.height(padding.calculateBottomPadding()))
            }
        }
    }
}

/** "7 steps · Read src/main.rs" under an Agent's row, from the item's meta. */
@Composable
internal fun StepsLine(steps: UInt, last: String?, modifier: Modifier = Modifier) {
    val count = pluralStringResource(R.plurals.tool_steps, steps.toInt(), steps.toInt())
    Text(
        if (last.isNullOrBlank()) count else "$count · $last",
        style = MaterialTheme.typography.bodySmall,
        color = HalTheme.colors.textFaint,
        maxLines = 1,
        overflow = TextOverflow.Ellipsis,
        modifier = modifier,
    )
}

/**
 * A subagent's steps, fetched when its row opens and let go when it closes.
 * While it runs, each new step outdates them and they load again; the list
 * already shown stays until the new one is in.
 */
@Composable
internal fun SubSteps(item: Long, transcript: TranscriptState) {
    val colors = HalTheme.colors
    val railColor = colors.borderStrong
    DisposableEffect(transcript, item) {
        transcript.requestDetail(item, DetailPart.SUB_STEPS)
        onDispose { transcript.releaseDetail(item, DetailPart.SUB_STEPS) }
    }
    val state = transcript.details[DetailKey(item, DetailPart.SUB_STEPS)]?.state
    LaunchedEffect(state) {
        if (state is DetailState.Outdated) {
            delay(400L)
            transcript.requestDetail(item, DetailPart.SUB_STEPS)
        }
    }
    var shown by remember(item) { mutableStateOf<Pair<List<SubStepView>?, String>?>(null) }
    LaunchedEffect(state) {
        if (state is DetailState.Ready) {
            val text = state.text
            shown = withContext(Dispatchers.Default) { readSubSteps(text) } to text
        }
    }
    val steps = shown
    Column(
        Modifier
            .height(IntrinsicSize.Min)
            .drawBehind { drawRect(railColor, size = Size(1.dp.toPx(), size.height)) }
            .padding(start = 12.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        when {
            state is DetailState.Failed -> Row(verticalAlignment = Alignment.CenterVertically) {
                Text(
                    stringResource(R.string.tool_steps_failed, state.reason),
                    style = MaterialTheme.typography.bodySmall,
                    color = colors.textMuted,
                    modifier = Modifier.weight(1f),
                )
                TextButton(onClick = { transcript.requestDetail(item, DetailPart.SUB_STEPS) }) {
                    Text(stringResource(R.string.action_retry))
                }
            }
            steps == null -> Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                val surfaceVisible = LocalSurfaceVisible.current
                val animationsOn = LocalAnimatorScaleEnabled.current
                val lifecycleState by LocalLifecycleOwner.current.lifecycle.currentStateAsState()
                val activeLoading = state == null || state is DetailState.Loading
                if (activeLoading && shouldAnimatePulse(surfaceVisible, animationsOn, lifecycleState)) {
                    CircularProgressIndicator(Modifier.size(14.dp), color = colors.accent, strokeWidth = 2.dp)
                } else {
                    Box(
                        Modifier
                            .size(8.dp)
                            .clip(HalTheme.shapes.pill)
                            .background(colors.accent.copy(alpha = 0.5f)),
                    )
                }
                Text(stringResource(R.string.tool_steps_loading), style = MaterialTheme.typography.bodySmall, color = colors.textMuted)
            }
            steps.first == null -> CodeBlock(
                steps.second,
                label = stringResource(R.string.tool_steps_heading),
                footnote = stringResource(R.string.full_output_rest_on_computer),
            )
            else -> steps.first.orEmpty().forEachIndexed { i, step -> key(i) { StepRow(step) } }
        }
    }
}

@Composable
private fun StepRow(step: SubStepView) {
    val colors = HalTheme.colors
    when (step) {
        is SubStepView.Text -> Markdown(step.blocks)
        is SubStepView.Tool -> Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(step.title, style = MaterialTheme.typography.labelMedium, color = colors.textMuted, maxLines = 1)
            Text(
                step.detail,
                style = MaterialTheme.typography.bodySmall.copy(fontFamily = CodeFont),
                color = colors.textFaint,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            when (step.status) {
                StepStatus.RUNNING -> PulsingDot(
                    color = colors.accent,
                    size = 8.dp,
                    contentDescription = stringResource(R.string.hub_running),
                )
                StepStatus.DONE -> Icon(
                    Icons.Outlined.Check,
                    contentDescription = stringResource(R.string.cd_tool_succeeded),
                    modifier = Modifier.size(14.dp),
                    tint = colors.success,
                )
                StepStatus.FAILED -> Icon(
                    Icons.Outlined.Close,
                    contentDescription = stringResource(R.string.cd_tool_failed),
                    modifier = Modifier.size(14.dp),
                    tint = colors.danger,
                )
            }
        }
    }
}

/** An Agent's report in a card, as the Mac's row draws it. */
@Composable
internal fun AgentReport(blocks: List<com.halicarnassus.core.MdBlock>) {
    val colors = HalTheme.colors
    Surface(
        color = colors.surface,
        shape = HalTheme.shapes.card,
        border = BorderStroke(1.dp, colors.border),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Markdown(blocks, Modifier.padding(horizontal = 12.dp, vertical = 8.dp))
    }
}
