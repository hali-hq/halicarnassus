package com.halicarnassus.android.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.animateContentSize
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.input.rememberTextFieldState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.HelpOutline
import androidx.compose.material.icons.automirrored.outlined.KeyboardArrowRight
import androidx.compose.material.icons.outlined.Build
import androidx.compose.material.icons.outlined.Check
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material.icons.outlined.Description
import androidx.compose.material.icons.outlined.Edit
import androidx.compose.material.icons.outlined.ErrorOutline
import androidx.compose.material.icons.outlined.Image
import androidx.compose.material.icons.outlined.Info
import androidx.compose.material.icons.outlined.KeyboardArrowDown
import androidx.compose.material.icons.outlined.KeyboardArrowUp
import androidx.compose.material.icons.outlined.Language
import androidx.compose.material.icons.outlined.Search
import androidx.compose.material.icons.outlined.Shield
import androidx.compose.material.icons.outlined.Terminal
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CheckboxDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.RadioButton
import androidx.compose.material3.RadioButtonDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.halicarnassus.android.R
import com.halicarnassus.android.data.TranscriptState
import com.halicarnassus.core.AnswerInfo
import com.halicarnassus.core.DetailPart
import com.halicarnassus.core.FolderGoneView
import com.halicarnassus.core.ItemBody
import com.halicarnassus.core.ItemView
import com.halicarnassus.core.PermissionState
import com.halicarnassus.core.QuestionView
import com.halicarnassus.core.ToolView
import java.util.Locale

/** What a transcript row can ask the thread to do. */
@Stable
interface TranscriptActions {
    /** Goes up each time an answer fails, so buttons disabled after a tap come back. */
    val failures: Int

    /** Whether this turn end is the one the user's own Stop caused. */
    fun stoppedByUser(item: ItemView): Boolean = false

    fun answerPermission(item: Long, allow: Boolean, remember: Boolean)
    fun answerQuestion(item: Long, answers: List<AnswerInfo>)

    /**
     * A folder-gone notice's choice: move the thread to [folder], or to its own folder
     * (null), which makes the worktree again.
     */
    fun moveToFolder(item: Long, folder: String?) = Unit

    /** Why notice [item]'s choice didn't go through, if it didn't. */
    fun folderError(item: Long): FolderError? = null

    /**
     * Nothing here can be answered (an archived thread's preview): prompts show
     * as they were left, without their buttons.
     */
    val readOnly: Boolean get() = false
}

/** Why a folder-gone notice's choice didn't go through. */
sealed interface FolderError {
    /** The Mac refused it, saying why. */
    data class Refused(val reason: String) : FolderError

    /** The thread isn't listed any more, so its own folder isn't known. */
    data object Unlisted : FolderError
}

const val CONTENT_TYPE_GROUP_HEADER = 7
private const val CONTENT_TYPE_PREVIEW = 8
private const val CONTENT_TYPE_DIVIDER = 9

/** Lazy list content types, so rows of a kind reuse each other's layout. */
fun contentType(item: ItemView): Int = when (val body = item.body) {
    is ItemBody.User -> 0
    is ItemBody.Assistant -> 1
    is ItemBody.Thinking -> 2
    is ItemBody.Tool -> if (body.tool.preview != null) CONTENT_TYPE_PREVIEW else 3
    is ItemBody.TurnEnd -> 4
    is ItemBody.Notice -> if (body.divider) CONTENT_TYPE_DIVIDER else 5
    ItemBody.Unknown -> 6
}

/**
 * Collapsible header for a run of back-to-back tool calls, matching desktop
 * `plugins/conversation`'s `tool_group`:
 * - Folded: chevron, call count, latest call icon/label, aggregate status,
 *   and the pictures its calls read or showed ([images]) below, so
 *   screenshots show without unfolding it.
 * - Unfolded: chevron and call count above the individual calls.
 */
@Composable
fun ToolGroupHeader(
    group: ToolGroup,
    lastTool: ToolView?,
    folded: Boolean,
    inRunningTurn: Boolean,
    onToggle: () -> Unit,
    modifier: Modifier = Modifier,
    images: List<String> = emptyList(),
) {
    Column(modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp)) {
        ToolGroupHeaderRow(group, lastTool, folded, inRunningTurn, onToggle)
        if (folded && images.isNotEmpty()) {
            ThumbnailStrip(images, Modifier.padding(start = 26.dp, top = 2.dp, bottom = 6.dp))
        }
    }
}

@Composable
private fun ToolGroupHeaderRow(
    group: ToolGroup,
    lastTool: ToolView?,
    folded: Boolean,
    inRunningTurn: Boolean,
    onToggle: () -> Unit,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val countLabel = pluralStringResource(R.plurals.tool_group_calls, group.count, group.count)
    Row(
        Modifier
            .fillMaxWidth()
            .clip(HalTheme.shapes.item)
            .clickable(
                onClickLabel = stringResource(
                    if (folded) R.string.action_expand_calls else R.string.action_collapse_calls,
                ),
            ) {
                HalHaptics.click(view)
                onToggle()
            }
            .heightIn(min = 44.dp)
            .padding(horizontal = 4.dp, vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Icon(
            if (folded) Icons.AutoMirrored.Outlined.KeyboardArrowRight else Icons.Outlined.KeyboardArrowDown,
            contentDescription = null,
            modifier = Modifier.size(18.dp),
            tint = colors.textFaint,
        )
        Text(
            countLabel,
            style = MaterialTheme.typography.labelLarge,
            color = colors.textMuted,
            maxLines = 1,
        )
        // The thoughts it hides: they're often what the agent planned (#593).
        if (folded && group.thoughts > 0) {
            Text(
                "·",
                style = MaterialTheme.typography.labelLarge,
                color = colors.textFaint,
                modifier = Modifier.clearAndSetSemantics {},
            )
            Text(
                pluralStringResource(R.plurals.tool_group_thoughts, group.thoughts, group.thoughts),
                style = MaterialTheme.typography.labelLarge,
                color = colors.textMuted,
                maxLines = 1,
            )
        }
        if (folded && lastTool != null) {
            Text(
                "·",
                style = MaterialTheme.typography.labelLarge,
                color = colors.textFaint,
                modifier = Modifier.clearAndSetSemantics {},
            )
            val labelStyle = MaterialTheme.typography.labelLarge
            val summaryStyle = MaterialTheme.typography.bodySmall.copy(fontFamily = CodeFont, fontSize = 14.sp)
            val halCall = lastTool.halCall
            if (halCall != null) {
                Icon(
                    painterResource(R.drawable.ic_hal_tool),
                    contentDescription = null,
                    modifier = Modifier.size(17.dp),
                    tint = Color.Unspecified,
                )
                Text(
                    buildAnnotatedString {
                        withStyle(labelStyle.toSpanStyle().copy(color = colors.textMuted)) {
                            append(halCall.title)
                        }
                        if (halCall.detail.isNotEmpty()) {
                            append("  ")
                            withStyle(summaryStyle.toSpanStyle().copy(color = colors.textFaint)) {
                                append(halCall.detail)
                            }
                        }
                    },
                    style = labelStyle,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
            } else {
                Icon(
                    toolIcon(lastTool.name),
                    contentDescription = null,
                    modifier = Modifier.size(17.dp),
                    tint = colors.textFaint,
                )
                Text(
                    buildAnnotatedString {
                        withStyle(labelStyle.toSpanStyle().copy(color = colors.textMuted)) {
                            append(lastTool.name)
                        }
                        if (lastTool.summary.isNotEmpty()) {
                            append("  ")
                            withStyle(summaryStyle.toSpanStyle().copy(color = colors.textFaint)) {
                                append(lastTool.summary)
                            }
                        }
                    },
                    style = labelStyle,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
            }
            when (group.status) {
                ToolCallStatus.Pending -> HalPill(
                    text = stringResource(R.string.tool_group_needs_approval),
                    fg = colors.warning,
                    bg = colors.warningSoft,
                )
                ToolCallStatus.Failed -> Icon(
                    Icons.Outlined.Close,
                    contentDescription = stringResource(R.string.cd_tool_failed),
                    modifier = Modifier.size(17.dp),
                    tint = colors.danger,
                )
                ToolCallStatus.Running -> if (inRunningTurn) {
                    PulsingDot(color = colors.accent, size = 8.dp)
                }
                ToolCallStatus.Ok -> Icon(
                    Icons.Outlined.Check,
                    contentDescription = stringResource(R.string.cd_tool_succeeded),
                    modifier = Modifier.size(17.dp),
                    tint = colors.success,
                )
            }
            // Align status icon with unfolded ToolRow's status icon (to the left of its chevron).
            Spacer(Modifier.width(18.dp))
        }
    }
}

@Composable
fun TranscriptItem(
    item: ItemView,
    actions: TranscriptActions,
    inRunningTurn: Boolean,
    modifier: Modifier = Modifier,
) {
    val padded = modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp)
    when (val body = item.body) {
        is ItemBody.User -> UserMessage(item.id, body, padded.padding(top = 6.dp))
        is ItemBody.Assistant -> Column(padded.padding(vertical = 2.dp)) {
            SelectionContainer { Markdown(body.blocks) }
            // The pictures it links to, so they show without tapping each link.
            if (body.images.isNotEmpty()) ThumbnailStrip(body.images, Modifier.padding(top = 8.dp))
        }
        is ItemBody.Thinking -> Thinking(body, padded)
        is ItemBody.Tool -> when (val card = body.tool.preview) {
            null -> ToolRow(item.id, body.tool, actions, inRunningTurn, padded)
            else -> PreviewCard(card, padded.padding(vertical = 2.dp))
        }
        is ItemBody.TurnEnd -> TurnEnd(body, item.at, actions.stoppedByUser(item), padded.padding(vertical = 4.dp))
        is ItemBody.Notice -> if (body.divider) {
            MoveDivider(body.text, padded.padding(vertical = 4.dp))
        } else {
            Notice(item.id, body, actions, padded)
        }
        ItemBody.Unknown -> UnknownItem(padded)
    }
}

/** An item kind this app is too old to draw (a newer Mac sent it): a quiet line, not a gap. */
@Composable
private fun UnknownItem(modifier: Modifier) {
    val colors = HalTheme.colors
    Row(
        modifier.padding(horizontal = 4.dp, vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Icon(
            Icons.Outlined.Info,
            contentDescription = null,
            modifier = Modifier.size(14.dp),
            tint = colors.textFaint,
        )
        Text(
            stringResource(R.string.item_unknown),
            style = MaterialTheme.typography.labelSmall,
            color = colors.textFaint,
        )
    }
}

/** Lines shown before a message from another thread, plugin or session folds. */
private const val FOLDED_MESSAGE_LINES = 6

@Composable
private fun UserMessage(itemId: Long, body: ItemBody.User, modifier: Modifier) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val message = sentText(body.text)
    val fromOther = body.fromOther
    var expanded by rememberSaveable(itemId) { mutableStateOf(false) }
    var overflows by remember(itemId, body.text) { mutableStateOf(false) }
    val folded = fromOther && !expanded
    val canToggle = fromOther && overflows
    val showAllLabel = stringResource(R.string.action_show_all)
    val collapseLabel = stringResource(R.string.action_collapse_message)

    Column(
        modifier
            .padding(
                start = if (fromOther) 0.dp else 48.dp,
                end = if (fromOther) 48.dp else 0.dp,
            )
            .animateContentSize(),
        horizontalAlignment = if (fromOther) Alignment.Start else Alignment.End,
    ) {
        body.sender?.let {
            Text(
                it,
                style = MaterialTheme.typography.labelMedium,
                color = colors.textMuted,
                modifier = Modifier.padding(
                    bottom = 4.dp,
                    start = if (fromOther) 4.dp else 0.dp,
                    end = if (fromOther) 0.dp else 4.dp,
                ),
            )
        }
        if (body.images.isNotEmpty()) ThumbnailStrip(body.images, Modifier.padding(bottom = 6.dp))
        if (message.isNotBlank()) {
            val bubbleBg = if (fromOther) colors.surface else colors.userBubble
            Surface(
                color = bubbleBg,
                contentColor = colors.text,
                shape = HalTheme.shapes.bubble,
                border = BorderStroke(1.dp, if (fromOther) colors.accentSoft else colors.border),
                modifier = if (folded && canToggle) {
                    Modifier
                        .clip(HalTheme.shapes.bubble)
                        .clickable(onClickLabel = showAllLabel) {
                            HalHaptics.click(view)
                            expanded = true
                        }
                } else {
                    Modifier
                },
            ) {
                Box {
                    val content: @Composable () -> Unit = {
                        Text(
                            message,
                            style = MaterialTheme.typography.bodyLarge,
                            maxLines = if (folded) FOLDED_MESSAGE_LINES else Int.MAX_VALUE,
                            overflow = TextOverflow.Clip,
                            onTextLayout = { result ->
                                if (!expanded) overflows = result.hasVisualOverflow
                            },
                            modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp),
                        )
                    }
                    if (folded && canToggle) {
                        content()
                    } else {
                        SelectionContainer { content() }
                    }
                    if (folded && canToggle) {
                        Box(
                            Modifier
                                .align(Alignment.BottomCenter)
                                .fillMaxWidth()
                                .height(44.dp)
                                .background(
                                    Brush.verticalGradient(listOf(Color.Transparent, bubbleBg)),
                                ),
                        )
                    }
                }
            }
            if (canToggle) {
                Row(
                    Modifier
                        .padding(top = 4.dp)
                        .clip(HalTheme.shapes.item)
                        .clickable(
                            role = Role.Button,
                            onClickLabel = if (folded) showAllLabel else collapseLabel,
                        ) {
                            HalHaptics.click(view)
                            expanded = !expanded
                        }
                        .padding(horizontal = 6.dp, vertical = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Icon(
                        if (folded) Icons.Outlined.KeyboardArrowDown else Icons.Outlined.KeyboardArrowUp,
                        contentDescription = null,
                        modifier = Modifier.size(16.dp),
                        tint = colors.textFaint,
                    )
                    Text(
                        if (folded) showAllLabel else collapseLabel,
                        style = MaterialTheme.typography.labelMedium,
                        color = colors.textFaint,
                    )
                }
            }
        }
    }
}

@Composable
private fun Thinking(body: ItemBody.Thinking, modifier: Modifier) {
    val colors = HalTheme.colors
    var open by rememberSaveable { mutableStateOf(false) }
    // Avoid 120 Hz spring storms while thinking grows line-by-line during streaming.
    Column(if (body.streaming) modifier else modifier.animateContentSize()) {
        Row(
            Modifier
                .clip(HalTheme.shapes.item)
                .clickable(
                    onClickLabel = stringResource(if (open) R.string.action_collapse else R.string.action_expand),
                ) { open = !open }
                .heightIn(min = 40.dp)
                .padding(horizontal = 4.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Icon(
                painterResource(R.drawable.ic_sparkle),
                contentDescription = null,
                modifier = Modifier.size(16.dp),
                tint = colors.textFaint,
            )
            Text(
                stringResource(if (body.streaming) R.string.thinking_now else R.string.thinking),
                style = MaterialTheme.typography.labelLarge,
                color = colors.textFaint,
            )
            Icon(
                if (open) Icons.Outlined.KeyboardArrowDown else Icons.AutoMirrored.Outlined.KeyboardArrowRight,
                contentDescription = null,
                modifier = Modifier.size(18.dp),
                tint = colors.textFaint,
            )
            if (body.streaming) {
                PulsingDot(color = colors.accent, size = 7.dp)
            }
        }
        if (open && body.text.isNotBlank()) {
            Row(Modifier.height(IntrinsicSize.Min).padding(start = 10.dp, top = 2.dp, bottom = 4.dp)) {
                Box(Modifier.width(1.dp).fillMaxHeight().background(colors.border))
                SelectionContainer {
                    Text(
                        body.text,
                        style = MaterialTheme.typography.bodyMedium,
                        color = colors.textMuted,
                        modifier = Modifier.padding(start = 12.dp),
                    )
                }
            }
        }
    }
}

private fun toolIcon(name: String): ImageVector = when (name.lowercase(Locale.ROOT)) {
    "bash", "shell", "exec" -> Icons.Outlined.Terminal
    "read" -> Icons.Outlined.Description
    "edit", "write", "multiedit", "notebookedit" -> Icons.Outlined.Edit
    "grep", "glob", "search" -> Icons.Outlined.Search
    "webfetch", "websearch" -> Icons.Outlined.Language
    "askuserquestion" -> Icons.AutoMirrored.Outlined.HelpOutline
    "screenshot" -> Icons.Outlined.Image
    else -> Icons.Outlined.Build
}

/**
 * A tool call, matching desktop `plugins/conversation`:
 * - Normal calls: flat borderless row with monospace summary and green/red/pulsing status.
 * - Pending permissions: amber-tinted bordered card.
 * - Pending questions: standalone sand-tinted bordered card; answered questions collapse to a compact Q/A summary.
 */
@Composable
private fun ToolRow(
    id: Long,
    tool: ToolView,
    actions: TranscriptActions,
    inRunningTurn: Boolean,
    modifier: Modifier,
) {
    val colors = HalTheme.colors
    if (tool.questions.isNotEmpty()) {
        if (tool.answers.isEmpty() && actions.readOnly) {
            AnsweredQuestions(tool, modifier, unanswered = true)
        } else if (tool.answers.isEmpty()) {
            QuestionCard(id, tool, actions.failures, modifier) {
                actions.answerQuestion(id, it)
            }
        } else {
            AnsweredQuestions(tool, modifier)
        }
        return
    }

    val permission = tool.permission
    val pending = permission is PermissionState.Pending
    // Open while it waits for an answer, as on the Mac: approve seeing what runs.
    // Closes again once it's answered, here or elsewhere.
    var open by rememberSaveable(pending) { mutableStateOf(pending) }
    val denied = permission == PermissionState.Denied
    val failed = tool.output?.error == true
    val succeeded = tool.output != null && !failed && !denied
    val inFlight = tool.output == null && inRunningTurn && !denied && !pending

    val toolContent: @Composable () -> Unit = {
        Column {
            Row(
                Modifier
                    .fillMaxWidth()
                    .clip(HalTheme.shapes.item)
                    .clickable(
                        onClickLabel = stringResource(if (open) R.string.action_collapse else R.string.action_expand),
                    ) { open = !open }
                    .heightIn(min = 44.dp)
                    .padding(horizontal = 4.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                val nameColor = if (pending) colors.text else colors.textMuted
                val summaryStyle = MaterialTheme.typography.bodySmall.copy(fontFamily = CodeFont, fontSize = 14.sp)
                val summaryColor = if (pending) colors.textMuted else colors.textFaint
                val halCall = tool.halCall
                if (halCall != null) {
                    // The Mac's own command, as its row reads: the app's icon (in its own
                    // colours), then what it does, then the words left over, dimmer.
                    Icon(
                        painterResource(R.drawable.ic_hal_tool),
                        contentDescription = null,
                        modifier = Modifier.size(17.dp),
                        tint = Color.Unspecified,
                    )
                    // One line, so a long title still leaves the title first.
                    val labelStyle = MaterialTheme.typography.labelLarge
                    Text(
                        buildAnnotatedString {
                            withStyle(labelStyle.toSpanStyle().copy(color = nameColor)) { append(halCall.title) }
                            if (halCall.detail.isNotEmpty()) {
                                append("  ")
                                withStyle(summaryStyle.toSpanStyle().copy(color = summaryColor)) {
                                    append(halCall.detail)
                                }
                            }
                        },
                        style = labelStyle,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                } else {
                    Icon(
                        toolIcon(tool.name),
                        contentDescription = null,
                        modifier = Modifier.size(17.dp),
                        tint = if (pending) colors.textMuted else colors.textFaint,
                    )
                    Text(
                        tool.name,
                        style = MaterialTheme.typography.labelLarge,
                        color = nameColor,
                        maxLines = 1,
                    )
                    Text(
                        tool.summary,
                        style = summaryStyle,
                        color = summaryColor,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                }
                when {
                    denied -> HalPill(
                        text = stringResource(R.string.permission_denied),
                        fg = colors.danger,
                        bg = colors.dangerSoft,
                    )
                    failed -> Icon(
                        Icons.Outlined.Close,
                        contentDescription = stringResource(R.string.cd_tool_failed),
                        modifier = Modifier.size(17.dp),
                        tint = colors.danger,
                    )
                    succeeded -> Icon(
                        Icons.Outlined.Check,
                        contentDescription = stringResource(R.string.cd_tool_succeeded),
                        modifier = Modifier.size(17.dp),
                        tint = colors.success,
                    )
                    inFlight -> PulsingDot(color = colors.accent, size = 8.dp)
                }
                Icon(
                    if (open) Icons.Outlined.KeyboardArrowDown else Icons.AutoMirrored.Outlined.KeyboardArrowRight,
                    contentDescription = null,
                    modifier = Modifier.size(18.dp),
                    tint = if (pending) colors.textMuted else colors.textFaint,
                )
            }
            if (tool.images.isNotEmpty()) {
                ThumbnailStrip(tool.images, Modifier.padding(start = 22.dp, top = 4.dp, bottom = 6.dp))
            }
            if (tool.steps > 0u && !open) {
                StepsLine(tool.steps, tool.lastStep, Modifier.padding(start = 26.dp, bottom = 4.dp))
            }
            AnimatedVisibility(open) {
                ToolDetails(tool, Modifier.padding(start = 22.dp, top = 4.dp, bottom = 4.dp), id, liveTranscript(actions))
            }
        }
    }

    if (permission is PermissionState.Pending && !actions.readOnly) {
        Surface(
            color = colors.warningCardBg,
            shape = HalTheme.shapes.menu,
            border = BorderStroke(1.dp, colors.warning.copy(alpha = 0.35f)),
            modifier = modifier,
        ) {
            Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Icon(
                        Icons.Outlined.Shield,
                        contentDescription = null,
                        modifier = Modifier.size(16.dp),
                        tint = colors.warning,
                    )
                    Text(
                        stringResource(R.string.permission_ask, tool.name),
                        style = MaterialTheme.typography.labelLarge,
                        color = colors.text,
                    )
                }
                permission.description?.takeIf { it.isNotBlank() }?.let { desc ->
                    Text(desc, style = MaterialTheme.typography.bodySmall, color = colors.textMuted)
                }
                toolContent()
                PermissionButtons(permission, actions.failures) { allow, remember ->
                    actions.answerPermission(id, allow, remember)
                }
            }
        }
    } else {
        Box(modifier) {
            toolContent()
        }
    }
}

/** Lines of a `hal` call's command line before it's cut, as on the Mac. */
private const val COMMAND_MAX_LINES = 40

@Composable
private fun ToolDetails(
    tool: ToolView,
    modifier: Modifier = Modifier,
    item: Long = 0,
    transcript: TranscriptState? = null,
) {
    val colors = HalTheme.colors
    // Input and output can be selected and copied, each on its own.
    Column(modifier, verticalArrangement = Arrangement.spacedBy(8.dp)) {
        val halCall = tool.halCall
        if (halCall != null) {
            // Blank only when an older Mac sent neither input nor summary.
            if (halCall.commandLine.isNotBlank()) {
                // Wrapped, as the Mac shows it: a message is often the most of it.
                SelectionContainer {
                    CodeBlock(
                        halCall.commandLine,
                        label = stringResource(R.string.tool_command),
                        wrap = true,
                        maxLines = COMMAND_MAX_LINES,
                    )
                }
            }
        } else if (tool.input.isNotBlank()) {
            SelectionContainer {
                ToolBox(
                    tool.input,
                    stringResource(R.string.tool_input),
                    DetailPart.TOOL_INPUT,
                    item,
                    tool.summary,
                    tool.inputTruncated,
                    transcript,
                    tool = tool.name,
                    view = tool.inputView,
                )
            }
        }
        if (tool.steps > 0u && transcript?.supportsDetail == true) {
            SubSteps(item, transcript)
        }
        tool.output?.let { output ->
            val report = output.report
            if (report != null) {
                SelectionContainer { AgentReport(report) }
            } else if (output.text.isNotBlank() || output.truncated) {
                SelectionContainer {
                    ToolBox(
                        output.text,
                        stringResource(if (output.error) R.string.tool_error else R.string.tool_output),
                        DetailPart.TOOL_OUTPUT,
                        item,
                        tool.summary,
                        output.truncated,
                        transcript,
                        output.error,
                    )
                }
            } else {
                // As on the Mac, so an open row doesn't look broken.
                Text(
                    stringResource(R.string.tool_no_output),
                    style = MaterialTheme.typography.labelSmall,
                    color = colors.textFaint,
                )
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun PermissionButtons(
    permission: PermissionState.Pending,
    failures: Int,
    onAnswer: (allow: Boolean, remember: Boolean) -> Unit,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    // Disabled once answered, until the Mac's update replaces this row.
    var answered by remember(permission, failures) { mutableStateOf(false) }
    val shape = HalTheme.shapes.control
    FlowRow(
        horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End),
        verticalArrangement = Arrangement.spacedBy(6.dp),
        modifier = Modifier.fillMaxWidth(),
    ) {
        TextButton(
            enabled = !answered,
            shape = shape,
            onClick = {
                HalHaptics.reject(view)
                answered = true
                onAnswer(false, false)
            },
        ) {
            Text(stringResource(R.string.permission_deny), color = colors.textMuted)
        }
        if (permission.canRemember) {
            OutlinedButton(
                enabled = !answered,
                shape = shape,
                border = BorderStroke(1.dp, colors.borderStrong),
                colors = ButtonDefaults.outlinedButtonColors(
                    containerColor = colors.menuBg,
                    contentColor = colors.text,
                ),
                onClick = {
                    HalHaptics.confirm(view)
                    answered = true
                    onAnswer(true, true)
                },
            ) {
                Text(stringResource(R.string.permission_always))
            }
        }
        Button(
            enabled = !answered,
            shape = shape,
            colors = ButtonDefaults.buttonColors(
                containerColor = colors.accent,
                contentColor = colors.appBg,
                disabledContainerColor = colors.surfaceHover,
                disabledContentColor = colors.textFaint,
            ),
            onClick = {
                HalHaptics.confirm(view)
                answered = true
                onAnswer(true, false)
            },
        ) {
            Text(stringResource(R.string.permission_allow))
        }
    }
}

/** The agent's questions: standalone sand-tinted card with bordered option cards. */
@Composable
private fun QuestionCard(
    id: Long,
    tool: ToolView,
    failures: Int,
    modifier: Modifier,
    onSubmit: (List<AnswerInfo>) -> Unit,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val questions = tool.questions
    val chosen = remember(id) { mutableStateMapOf<Int, Set<String>>() }
    val other = remember(id) { mutableStateMapOf<Int, Boolean>() }
    var sent by remember(id, failures) { mutableStateOf(false) }
    var openDetails by rememberSaveable(id) { mutableStateOf(false) }
    val hasDetails = tool.input.isNotBlank() || tool.output != null
    val otherTexts = questions.indices.map { rememberTextFieldState() }
    val otherHint = stringResource(R.string.question_other_hint)
    Surface(
        color = colors.accentCardBg,
        shape = HalTheme.shapes.menu,
        border = BorderStroke(1.dp, colors.accent.copy(alpha = 0.40f)),
        modifier = modifier,
    ) {
        Column(Modifier.animateContentSize().padding(12.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Row(
                Modifier
                    .fillMaxWidth()
                    .clip(HalTheme.shapes.item)
                    .let { base ->
                        if (hasDetails) {
                            base.clickable(
                                onClickLabel = stringResource(if (openDetails) R.string.action_collapse else R.string.action_expand),
                            ) { openDetails = !openDetails }
                        } else {
                            base
                        }
                    }
                    .padding(vertical = 2.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Icon(
                    Icons.AutoMirrored.Outlined.HelpOutline,
                    contentDescription = null,
                    modifier = Modifier.size(16.dp),
                    tint = colors.accent,
                )
                Text(
                    stringResource(if (questions.size == 1) R.string.question_title_one else R.string.question_title_many),
                    style = MaterialTheme.typography.labelLarge,
                    color = colors.text,
                    modifier = Modifier.weight(1f),
                )
                if (hasDetails) {
                    Icon(
                        if (openDetails) Icons.Outlined.KeyboardArrowDown else Icons.AutoMirrored.Outlined.KeyboardArrowRight,
                        contentDescription = null,
                        modifier = Modifier.size(16.dp),
                        tint = colors.textMuted,
                    )
                }
            }
            if (tool.images.isNotEmpty()) {
                Row(
                    Modifier.horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    tool.images.forEach { HalThumbnail(it, 120.dp) }
                }
            }
            AnimatedVisibility(openDetails && hasDetails) {
                ToolDetails(tool)
            }
            questions.forEachIndexed { q, question ->
                Column(Modifier.selectableGroup(), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    if (question.header.isNotBlank() || question.multiSelect) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            if (question.header.isNotBlank()) {
                                HalPill(
                                    text = question.header,
                                    fg = colors.textMuted,
                                    bg = colors.surfaceHover,
                                )
                            }
                            if (question.multiSelect) {
                                Text(
                                    stringResource(R.string.question_choose_any),
                                    style = MaterialTheme.typography.labelSmall,
                                    color = colors.textMuted,
                                )
                            }
                        }
                    }
                    Text(
                        question.question,
                        style = MaterialTheme.typography.titleSmall,
                        color = colors.text,
                    )
                    val picked = chosen[q].orEmpty()
                    question.options.forEach { option ->
                        val selected = option.label in picked
                        val pick = {
                            chosen[q] = if (question.multiSelect) {
                                if (selected) picked - option.label else picked + option.label
                            } else {
                                other[q] = false
                                setOf(option.label)
                            }
                        }
                        OptionRow(
                            label = option.label,
                            description = option.description,
                            selected = selected,
                            multi = question.multiSelect,
                            onClick = pick,
                        )
                    }
                    val writing = other[q] == true
                    OptionRow(
                        label = stringResource(R.string.question_other),
                        description = "",
                        selected = writing,
                        multi = question.multiSelect,
                        onClick = {
                            other[q] = !writing || !question.multiSelect
                            if (!question.multiSelect) chosen[q] = emptySet()
                        },
                    )
                    if (writing) {
                        Surface(
                            color = colors.appBg,
                            shape = HalTheme.shapes.control,
                            border = BorderStroke(1.dp, colors.borderStrong),
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            Box(Modifier.padding(horizontal = 12.dp, vertical = 10.dp)) {
                                if (otherTexts[q].text.isEmpty()) {
                                    Text(
                                        otherHint,
                                        style = MaterialTheme.typography.bodyMedium,
                                        color = colors.textFaint,
                                    )
                                }
                                BasicTextField(
                                    state = otherTexts[q],
                                    textStyle = MaterialTheme.typography.bodyMedium.copy(color = colors.text),
                                    cursorBrush = SolidColor(colors.accent),
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .semantics { contentDescription = otherHint },
                                )
                            }
                        }
                    }
                }
            }
            val answers = questions.mapIndexed { q, question ->
                val own = otherTexts[q].text.toString().trim().takeIf { other[q] == true && it.isNotEmpty() }
                val parts = question.options.map { it.label }.filter { it in chosen[q].orEmpty() } + listOfNotNull(own)
                AnswerInfo(question.question, parts.joinToString(", "))
            }
            Button(
                enabled = !sent && answers.all { it.answer.isNotEmpty() },
                shape = HalTheme.shapes.control,
                colors = ButtonDefaults.buttonColors(
                    containerColor = colors.accent,
                    contentColor = colors.appBg,
                    disabledContainerColor = colors.surfaceHover,
                    disabledContentColor = colors.textFaint,
                ),
                onClick = {
                    HalHaptics.confirm(view)
                    sent = true
                    onSubmit(answers)
                },
                modifier = Modifier.align(Alignment.End),
            ) { Text(stringResource(R.string.question_submit)) }
        }
    }
}

@Composable
private fun OptionRow(label: String, description: String, selected: Boolean, multi: Boolean, onClick: () -> Unit) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val shape = HalTheme.shapes.control
    val rowModifier = if (multi) {
        Modifier.toggleable(
            value = selected,
            role = Role.Checkbox,
            onValueChange = {
                HalHaptics.toggle(view, !selected)
                onClick()
            },
        )
    } else {
        Modifier.selectable(
            selected = selected,
            role = Role.RadioButton,
            onClick = {
                if (!selected) HalHaptics.click(view)
                onClick()
            },
        )
    }
    Surface(
        color = if (selected) colors.surfaceOpaque else colors.appBg,
        shape = shape,
        border = BorderStroke(1.dp, if (selected) colors.accent else colors.border),
        modifier = Modifier.fillMaxWidth().clip(shape).then(rowModifier),
    ) {
        Row(
            Modifier.heightIn(min = 48.dp).padding(horizontal = 10.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            if (multi) {
                Checkbox(
                    checked = selected,
                    onCheckedChange = null,
                    colors = CheckboxDefaults.colors(
                        checkedColor = colors.accent,
                        checkmarkColor = colors.appBg,
                        uncheckedColor = colors.borderStrong,
                    ),
                )
            } else {
                RadioButton(
                    selected = selected,
                    onClick = null,
                    colors = RadioButtonDefaults.colors(
                        selectedColor = colors.accent,
                        unselectedColor = colors.borderStrong,
                    ),
                )
            }
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(label, style = MaterialTheme.typography.bodyMedium, color = colors.text)
                if (description.isNotBlank()) {
                    Text(description, style = MaterialTheme.typography.bodySmall, color = colors.textMuted)
                }
            }
        }
    }
}

/** Answered questions collapse to a quiet Q → A summary matching desktop, with expandable details & images. */
@Composable
private fun AnsweredQuestions(tool: ToolView, modifier: Modifier, unanswered: Boolean = false) {
    val colors = HalTheme.colors
    var openDetails by rememberSaveable { mutableStateOf(false) }
    val hasDetails = tool.input.isNotBlank() || tool.output != null
    Column(modifier.animateContentSize().padding(horizontal = 4.dp, vertical = 4.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Row(
            Modifier
                .fillMaxWidth()
                .clip(HalTheme.shapes.item)
                .let { base ->
                    if (hasDetails) {
                        base.clickable(
                            onClickLabel = stringResource(if (openDetails) R.string.action_collapse else R.string.action_expand),
                        ) { openDetails = !openDetails }
                    } else {
                        base
                    }
                }
                .heightIn(min = 36.dp)
                .padding(vertical = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Icon(
                Icons.AutoMirrored.Outlined.HelpOutline,
                contentDescription = null,
                modifier = Modifier.size(14.dp),
                tint = colors.textFaint,
            )
            Text(
                stringResource(if (unanswered) R.string.question_unanswered else R.string.question_answered),
                style = MaterialTheme.typography.labelLarge,
                color = colors.textMuted,
                modifier = Modifier.weight(1f),
            )
            if (hasDetails) {
                Icon(
                    if (openDetails) Icons.Outlined.KeyboardArrowDown else Icons.AutoMirrored.Outlined.KeyboardArrowRight,
                    contentDescription = null,
                    modifier = Modifier.size(16.dp),
                    tint = colors.textFaint,
                )
            }
        }
        if (unanswered) {
            tool.questions.forEach { q ->
                Text(
                    q.question,
                    style = MaterialTheme.typography.bodyMedium,
                    color = colors.textMuted,
                    modifier = Modifier.padding(start = 22.dp),
                )
            }
        }
        tool.answers.forEach { answer ->
            Column(Modifier.padding(start = 22.dp)) {
                Text(answer.question, style = MaterialTheme.typography.bodySmall, color = colors.textFaint)
                Text(answer.answer, style = MaterialTheme.typography.bodyMedium, color = colors.text)
            }
        }
        if (tool.images.isNotEmpty()) {
            Row(
                Modifier.horizontalScroll(rememberScrollState()).padding(start = 22.dp, top = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                tool.images.forEach { HalThumbnail(it, 120.dp) }
            }
        }
        AnimatedVisibility(openDetails && hasDetails) {
            ToolDetails(tool, Modifier.padding(start = 22.dp, top = 4.dp))
        }
    }
}

@Composable
private fun TurnEnd(body: ItemBody.TurnEnd, at: Long?, stoppedByUser: Boolean, modifier: Modifier) {
    val colors = HalTheme.colors
    // Labels and colour as on the Mac: a stop (the user's, or an interrupted run)
    // isn't a failure, so only other errors are red.
    val stopped = body.subtype == "interrupted" || body.subtype == "error_during_execution" || stoppedByUser
    val failed = body.error && !stopped
    val label = stringResource(
        when {
            stopped -> R.string.turn_stopped
            failed && body.subtype == "error_max_turns" -> R.string.turn_max_turns
            failed -> R.string.turn_failed
            else -> R.string.turn_worked
        },
    )
    val lead = body.durationMs?.let { stringResource(R.string.turn_lasted, label, duration(it)) } ?: label
    val timeText = at?.takeIf { it > 0L }?.let { transcriptTime(it) }?.takeIf { it.isNotEmpty() }
    val summary = remember(lead, body.costUsd, timeText) {
        buildList {
            add(lead)
            body.costUsd?.takeIf { it > 0.0 }?.let { add(String.format(Locale.US, "$%.4f", it)) }
            timeText?.let(::add)
        }.joinToString(" · ")
    }
    Row(modifier, verticalAlignment = Alignment.CenterVertically) {
        Box(Modifier.width(16.dp).height(1.dp).background(colors.borderStrong))
        Spacer(Modifier.width(10.dp))
        Text(
            summary,
            style = MaterialTheme.typography.labelSmall,
            color = if (failed) colors.danger else colors.textFaint,
        )
        Spacer(Modifier.width(10.dp))
        Box(Modifier.weight(1f).height(1.dp).background(colors.border))
    }
}

private fun duration(ms: Long): String {
    if (ms < 10_000) {
        return String.format(Locale.US, "%.1fs", ms / 1000.0)
    }
    val seconds = ms / 1000
    return if (seconds < 60) "${seconds}s" else "${seconds / 60}m ${seconds % 60}s"
}

/** Where the thread moved to another account or provider, a line like a turn's end. */
@Composable
private fun MoveDivider(text: String, modifier: Modifier) {
    val colors = HalTheme.colors
    Row(modifier, verticalAlignment = Alignment.CenterVertically) {
        Box(Modifier.width(16.dp).height(1.dp).background(colors.borderStrong))
        Spacer(Modifier.width(10.dp))
        Text(text, style = MaterialTheme.typography.labelSmall, color = colors.textFaint)
        Spacer(Modifier.width(10.dp))
        Box(Modifier.weight(1f).height(1.dp).background(colors.border))
    }
}

@Composable
private fun Notice(id: Long, body: ItemBody.Notice, actions: TranscriptActions, modifier: Modifier) {
    val colors = HalTheme.colors
    val iconTint = if (body.error) colors.danger else colors.textMuted
    // With buttons it's a card, like a permission prompt's.
    val offer = body.folderGone?.takeUnless { actions.readOnly }
    Surface(
        color = if (body.error) colors.dangerCardBg else colors.surface,
        shape = if (offer != null) HalTheme.shapes.menu else HalTheme.shapes.card,
        border = BorderStroke(
            1.dp,
            if (body.error) colors.danger.copy(alpha = 0.30f) else colors.border,
        ),
        modifier = modifier,
    ) {
        Column(
            Modifier.padding(horizontal = 12.dp, vertical = if (offer != null) 12.dp else 8.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Row(
                verticalAlignment = Alignment.Top,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Icon(
                    if (body.error) Icons.Outlined.ErrorOutline else Icons.Outlined.Info,
                    contentDescription = null,
                    modifier = Modifier.padding(top = 3.dp).size(16.dp),
                    tint = iconTint,
                )
                SelectionContainer(Modifier.weight(1f)) {
                    Text(
                        body.text,
                        style = MaterialTheme.typography.bodyMedium,
                        color = colors.text,
                    )
                }
            }
            if (offer != null) {
                FolderGoneButtons(offer, actions.failures) { folder -> actions.moveToFolder(id, folder) }
                actions.folderError(id)?.let { err ->
                    Text(
                        when (err) {
                            is FolderError.Refused -> stringResource(R.string.folder_gone_refused, err.reason)
                            FolderError.Unlisted -> stringResource(R.string.folder_gone_unlisted)
                        },
                        style = MaterialTheme.typography.bodySmall,
                        color = colors.danger,
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
            }
        }
    }
}

/**
 * A folder-gone notice's choices, labelled as on the Mac: "Continue in …" secondary,
 * "Recreate worktree" primary. [onPick] gets the folder to move to, or null for the
 * thread's own (making the worktree again).
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun FolderGoneButtons(offer: FolderGoneView, failures: Int, onPick: (String?) -> Unit) {
    val colors = HalTheme.colors
    val view = LocalView.current
    // Disabled once picked, until the Mac's update replaces this row or says no.
    var picked by remember(offer, failures) { mutableStateOf(false) }
    val shape = HalTheme.shapes.control
    FlowRow(
        horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End),
        verticalArrangement = Arrangement.spacedBy(6.dp),
        modifier = Modifier.fillMaxWidth(),
    ) {
        val to = offer.continueIn
        val label = offer.continueLabel
        if (to != null && label != null) {
            // A folder's name may be cut short: TalkBack reads the whole path.
            val spoken = stringResource(R.string.folder_gone_continue_in, to)
            OutlinedButton(
                enabled = !picked,
                shape = shape,
                border = BorderStroke(1.dp, colors.borderStrong),
                colors = ButtonDefaults.outlinedButtonColors(
                    containerColor = colors.menuBg,
                    contentColor = colors.text,
                ),
                modifier = Modifier.heightIn(min = 44.dp).then(
                    if (offer.recreate == null) Modifier.semantics { contentDescription = spoken } else Modifier,
                ),
                onClick = {
                    HalHaptics.confirm(view)
                    picked = true
                    onPick(to)
                },
            ) {
                // A long folder name is cut short.
                Text(label, maxLines = 2, overflow = TextOverflow.Ellipsis, textAlign = TextAlign.Center)
            }
        }
        if (offer.recreate != null) {
            Button(
                enabled = !picked,
                shape = shape,
                colors = ButtonDefaults.buttonColors(
                    containerColor = colors.accent,
                    contentColor = colors.appBg,
                    disabledContainerColor = colors.surfaceHover,
                    disabledContentColor = colors.textFaint,
                ),
                modifier = Modifier.heightIn(min = 44.dp),
                onClick = {
                    HalHaptics.confirm(view)
                    picked = true
                    onPick(null)
                },
            ) {
                Text(stringResource(R.string.folder_gone_recreate), textAlign = TextAlign.Center)
            }
        }
    }
}
