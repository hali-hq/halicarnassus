package com.halicarnassus.android.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.animateContentSize
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.input.rememberTextFieldState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.HelpOutline
import androidx.compose.material.icons.outlined.Block
import androidx.compose.material.icons.outlined.Build
import androidx.compose.material.icons.outlined.CheckCircle
import androidx.compose.material.icons.outlined.Description
import androidx.compose.material.icons.outlined.Edit
import androidx.compose.material.icons.outlined.ErrorOutline
import androidx.compose.material.icons.outlined.ExpandLess
import androidx.compose.material.icons.outlined.ExpandMore
import androidx.compose.material.icons.outlined.Image
import androidx.compose.material.icons.outlined.Info
import androidx.compose.material.icons.outlined.Language
import androidx.compose.material.icons.outlined.Lightbulb
import androidx.compose.material.icons.outlined.Search
import androidx.compose.material.icons.outlined.Terminal
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.halicarnassus.android.R
import com.halicarnassus.core.AnswerInfo
import com.halicarnassus.core.ItemBody
import com.halicarnassus.core.ItemView
import com.halicarnassus.core.PermissionState
import com.halicarnassus.core.QuestionView
import com.halicarnassus.core.ToolView
import java.util.Locale

/** What a transcript row can ask the thread to do. */
interface TranscriptActions {
    /** Goes up each time an answer fails, so buttons disabled after a tap come back. */
    val failures: Int

    /** Whether this turn end is the one the user's own Stop caused. */
    fun stoppedByUser(item: ItemView): Boolean = false

    fun answerPermission(item: Long, allow: Boolean, remember: Boolean)
    fun answerQuestion(item: Long, answers: List<AnswerInfo>)
}

/** Lazy list content types, so rows of a kind reuse each other's layout. */
fun contentType(item: ItemView): Int = when (item.body) {
    is ItemBody.User -> 0
    is ItemBody.Assistant -> 1
    is ItemBody.Thinking -> 2
    is ItemBody.Tool -> 3
    is ItemBody.TurnEnd -> 4
    is ItemBody.Notice -> 5
    ItemBody.Unknown -> 6
}

@Composable
fun TranscriptItem(item: ItemView, actions: TranscriptActions, modifier: Modifier = Modifier) {
    val padded = modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 6.dp)
    when (val body = item.body) {
        is ItemBody.User -> UserMessage(body, padded)
        is ItemBody.Assistant -> SelectionContainer(padded) { Markdown(body.blocks) }
        is ItemBody.Thinking -> Thinking(body, padded)
        is ItemBody.Tool -> ToolRow(item.id, body.tool, actions, padded)
        is ItemBody.TurnEnd -> TurnEnd(body, actions.stoppedByUser(item), padded)
        is ItemBody.Notice -> Notice(body, padded)
        ItemBody.Unknown -> Unit
    }
}

@Composable
private fun UserMessage(body: ItemBody.User, modifier: Modifier) {
    Column(modifier.padding(start = 48.dp), horizontalAlignment = Alignment.End) {
        body.sender?.let {
            Text(
                it,
                style = MaterialTheme.typography.labelMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(bottom = 4.dp, end = 4.dp),
            )
        }
        if (body.images.isNotEmpty()) {
            Row(
                Modifier.horizontalScroll(rememberScrollState()).padding(bottom = 6.dp),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                body.images.forEach { HalThumbnail(it, 120.dp) }
            }
        }
        if (body.text.isNotBlank()) {
            Surface(
                color = MaterialTheme.colorScheme.primaryContainer,
                contentColor = MaterialTheme.colorScheme.onPrimaryContainer,
                shape = RoundedCornerShape(20.dp, 20.dp, 6.dp, 20.dp),
            ) {
                SelectionContainer {
                    Text(
                        body.text,
                        style = MaterialTheme.typography.bodyLarge,
                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp),
                    )
                }
            }
        }
    }
}

@Composable
private fun Thinking(body: ItemBody.Thinking, modifier: Modifier) {
    var open by rememberSaveable { mutableStateOf(false) }
    Column(modifier.animateContentSize()) {
        Row(
            Modifier.clickable(
                onClickLabel = stringResource(if (open) R.string.action_collapse else R.string.action_expand),
            ) { open = !open }.padding(vertical = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(
                Icons.Outlined.Lightbulb,
                contentDescription = null,
                modifier = Modifier.size(18.dp),
                tint = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Spacer(Modifier.width(8.dp))
            Text(
                stringResource(if (body.streaming) R.string.thinking_now else R.string.thinking),
                style = MaterialTheme.typography.labelLarge,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Icon(
                if (open) Icons.Outlined.ExpandLess else Icons.Outlined.ExpandMore,
                contentDescription = null,
                modifier = Modifier.size(18.dp),
                tint = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        if (open) {
            Text(
                body.text,
                style = MaterialTheme.typography.bodyMedium.copy(fontStyle = FontStyle.Italic),
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(start = 26.dp, top = 2.dp),
            )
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

/** A tool call: one line until tapped. Permission prompts and questions show at once. */
@Composable
private fun ToolRow(id: Long, tool: ToolView, actions: TranscriptActions, modifier: Modifier) {
    var open by rememberSaveable { mutableStateOf(false) }
    val failed = tool.output?.error == true
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerLow,
        shape = RoundedCornerShape(14.dp),
        modifier = modifier,
    ) {
        Column(Modifier.animateContentSize()) {
            Row(
                Modifier
                    .fillMaxWidth()
                    .clickable(
                        onClickLabel = stringResource(if (open) R.string.action_collapse else R.string.action_expand),
                    ) { open = !open }
                    .padding(horizontal = 12.dp, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(
                    toolIcon(tool.name),
                    contentDescription = null,
                    modifier = Modifier.size(18.dp),
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Spacer(Modifier.width(10.dp))
                Text(tool.name, style = MaterialTheme.typography.labelLarge)
                Spacer(Modifier.width(8.dp))
                Text(
                    tool.summary,
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                when {
                    tool.permission == PermissionState.Denied -> Icon(
                        Icons.Outlined.Block,
                        contentDescription = stringResource(R.string.permission_denied),
                        modifier = Modifier.size(18.dp),
                        tint = MaterialTheme.colorScheme.error,
                    )
                    failed -> Icon(
                        Icons.Outlined.ErrorOutline,
                        contentDescription = stringResource(R.string.cd_tool_failed),
                        modifier = Modifier.size(18.dp),
                        tint = MaterialTheme.colorScheme.error,
                    )
                }
                Icon(
                    if (open) Icons.Outlined.ExpandLess else Icons.Outlined.ExpandMore,
                    contentDescription = null,
                    modifier = Modifier.size(20.dp),
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            val permission = tool.permission
            if (permission is PermissionState.Pending) {
                PermissionPrompt(tool.name, permission, actions.failures, Modifier.padding(start = 12.dp, end = 12.dp, bottom = 12.dp)) {
                    allow, remember -> actions.answerPermission(id, allow, remember)
                }
            }
            if (tool.questions.isNotEmpty()) {
                if (tool.answers.isEmpty()) {
                    QuestionForm(id, tool.questions, actions.failures, Modifier.padding(start = 12.dp, end = 12.dp, bottom = 12.dp)) {
                        actions.answerQuestion(id, it)
                    }
                } else {
                    Answers(tool.answers, Modifier.padding(start = 40.dp, end = 12.dp, bottom = 12.dp))
                }
            }
            if (tool.images.isNotEmpty()) {
                Row(
                    Modifier.horizontalScroll(rememberScrollState()).padding(start = 12.dp, end = 12.dp, bottom = 12.dp),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    tool.images.forEach { HalThumbnail(it, 120.dp) }
                }
            }
            AnimatedVisibility(open) {
                Column(
                    Modifier.padding(start = 12.dp, end = 12.dp, bottom = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    CodeBlock(tool.input, label = stringResource(R.string.tool_input))
                    tool.output?.let { output ->
                        if (output.text.isNotEmpty()) {
                            CodeBlock(
                                output.text,
                                label = stringResource(if (output.error) R.string.tool_error else R.string.tool_output),
                                error = output.error,
                            )
                        }
                        if (output.truncated) {
                            Text(
                                stringResource(R.string.tool_truncated),
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                }
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun PermissionPrompt(
    tool: String,
    permission: PermissionState.Pending,
    failures: Int,
    modifier: Modifier,
    onAnswer: (allow: Boolean, remember: Boolean) -> Unit,
) {
    // Disabled once answered, until the Mac's update replaces this row.
    var answered by remember(permission, failures) { mutableStateOf(false) }
    Column(modifier, verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(
            permission.description?.let { stringResource(R.string.permission_ask_why, tool, it) }
                ?: stringResource(R.string.permission_ask, tool),
            style = MaterialTheme.typography.bodyMedium,
        )
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End), modifier = Modifier.fillMaxWidth()) {
            OutlinedButton(enabled = !answered, onClick = { answered = true; onAnswer(false, false) }) {
                Text(stringResource(R.string.permission_deny))
            }
            if (permission.canRemember) {
                FilledTonalButton(enabled = !answered, onClick = { answered = true; onAnswer(true, true) }) {
                    Text(stringResource(R.string.permission_always))
                }
            }
            Button(enabled = !answered, onClick = { answered = true; onAnswer(true, false) }) {
                Text(stringResource(R.string.permission_allow))
            }
        }
    }
}

/** The agent's questions: pick an option (or several), or write your own. */
@Composable
private fun QuestionForm(
    id: Long,
    questions: List<QuestionView>,
    failures: Int,
    modifier: Modifier,
    onSubmit: (List<AnswerInfo>) -> Unit,
) {
    val chosen = remember(id) { mutableStateMapOf<Int, Set<String>>() }
    val other = remember(id) { mutableStateMapOf<Int, Boolean>() }
    var sent by remember(id, failures) { mutableStateOf(false) }
    val otherTexts = questions.indices.map { rememberTextFieldState() }
    Column(modifier, verticalArrangement = Arrangement.spacedBy(12.dp)) {
        questions.forEachIndexed { q, question ->
            Column(Modifier.selectableGroup()) {
                if (question.header.isNotBlank()) {
                    Text(question.header, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.primary)
                }
                Text(question.question, style = MaterialTheme.typography.bodyLarge, modifier = Modifier.padding(bottom = 4.dp))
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
                    OutlinedTextField(
                        state = otherTexts[q],
                        placeholder = { Text(stringResource(R.string.question_other_hint)) },
                        modifier = Modifier.fillMaxWidth().padding(start = 48.dp),
                    )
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
            onClick = { sent = true; onSubmit(answers) },
            modifier = Modifier.align(Alignment.End),
        ) { Text(stringResource(R.string.question_submit)) }
    }
}

@Composable
private fun OptionRow(label: String, description: String, selected: Boolean, multi: Boolean, onClick: () -> Unit) {
    val rowModifier = if (multi) {
        Modifier.toggleable(value = selected, role = Role.Checkbox, onValueChange = { onClick() })
    } else {
        Modifier.selectable(selected = selected, role = Role.RadioButton, onClick = onClick)
    }
    Row(rowModifier.fillMaxWidth().padding(vertical = 2.dp), verticalAlignment = Alignment.CenterVertically) {
        if (multi) Checkbox(checked = selected, onCheckedChange = null, modifier = Modifier.padding(12.dp))
        else RadioButton(selected = selected, onClick = null, modifier = Modifier.padding(12.dp))
        Column(Modifier.weight(1f)) {
            Text(label, style = MaterialTheme.typography.bodyLarge)
            if (description.isNotBlank()) {
                Text(description, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
    }
}

@Composable
private fun Answers(answers: List<AnswerInfo>, modifier: Modifier) {
    Column(modifier, verticalArrangement = Arrangement.spacedBy(4.dp)) {
        answers.forEach { answer ->
            Text(answer.question, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Row(verticalAlignment = Alignment.CenterVertically) {
                Icon(
                    Icons.Outlined.CheckCircle,
                    contentDescription = null,
                    modifier = Modifier.size(16.dp),
                    tint = MaterialTheme.colorScheme.primary,
                )
                Spacer(Modifier.width(6.dp))
                Text(answer.answer, style = MaterialTheme.typography.bodyMedium)
            }
        }
    }
}

@Composable
private fun TurnEnd(body: ItemBody.TurnEnd, stoppedByUser: Boolean, modifier: Modifier) {
    // A stop the user asked for isn't a failure.
    val stopped = body.subtype == "interrupted" || stoppedByUser
    val failed = body.error && !stopped
    val parts = buildList {
        add(
            if (stopped) {
                stringResource(R.string.turn_stopped)
            } else if (failed) {
                stringResource(R.string.turn_failed, body.subtype.replace('_', ' '))
            } else {
                stringResource(R.string.turn_done)
            },
        )
        body.durationMs?.let { add(duration(it)) }
        body.costUsd?.let { add(String.format(Locale.US, "$%.2f", it)) }
    }
    Row(modifier, verticalAlignment = Alignment.CenterVertically) {
        HorizontalDivider(Modifier.weight(1f))
        Text(
            parts.joinToString(" · "),
            style = MaterialTheme.typography.labelSmall,
            color = if (failed) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(horizontal = 12.dp),
        )
        HorizontalDivider(Modifier.weight(1f))
    }
}

private fun duration(ms: Long): String {
    val seconds = ms / 1000
    return if (seconds < 60) "${seconds}s" else "${seconds / 60}m ${seconds % 60}s"
}

@Composable
private fun Notice(body: ItemBody.Notice, modifier: Modifier) {
    val color = if (body.error) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant
    Row(modifier, horizontalArrangement = Arrangement.Center, verticalAlignment = Alignment.CenterVertically) {
        Icon(
            if (body.error) Icons.Outlined.ErrorOutline else Icons.Outlined.Info,
            contentDescription = null,
            modifier = Modifier.size(16.dp),
            tint = color,
        )
        Spacer(Modifier.width(6.dp))
        Text(body.text, style = MaterialTheme.typography.labelMedium, color = color)
    }
}
