package com.halicarnassus.android.ui

import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.buildAnnotatedString
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Machine
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.parseSentMessage

internal val LocalOpenMention = staticCompositionLocalOf<(Mention) -> Unit> { {} }

// The static local covers the full conversation. Keep the callback stable
// while letting taps see the latest navigation state.
@Composable
internal fun rememberMentionHandler(open: (Mention) -> Unit): (Mention) -> Unit {
    val current by rememberUpdatedState(open)
    return remember { { target -> current(target) } }
}

@Composable
internal fun MentionEditor.MessageField(
    machine: Machine,
    project: String?,
    placeholder: String,
    interactionSource: MutableInteractionSource,
    modifier: Modifier = Modifier,
    lines: TextFieldLineLimits = TextFieldLineLimits.MultiLine(1, 6),
) {
    Field(placeholder, ::draftMentions, ::encodeMention, LocalOpenMention.current, modifier, interactionSource, lines) { pick, dismiss ->
        val connection by machine.connection.collectAsStateWithLifecycle()
        if (connection is ConnectionState.Connected && !machine.supportsMentions()) {
            AlertDialog(
                onDismissRequest = dismiss,
                containerColor = HalTheme.colors.menuBg,
                text = { Text(stringResource(R.string.mention_upgrade), color = HalTheme.colors.text) },
                confirmButton = {
                    TextButton(onClick = dismiss) { Text(stringResource(R.string.action_close), color = HalTheme.colors.accent) }
                },
            )
            return@Field
        }
        val threads by machine.threads.collectAsStateWithLifecycle()
        val untitled = stringResource(R.string.untitled_thread)
        val rows = remember(threads, untitled) {
            threads.values.sortedByDescending { it.updatedAt }.map {
                Mention.Thread(it.id, it.title ?: untitled, it.project)
            }
        }
        val missing = stringResource(R.string.mention_project_required)
        val offline = stringResource(R.string.mention_offline)
        MentionPicker(rows, project, search = { query ->
            when {
                project.isNullOrEmpty() || isProjectlessKey(project) -> MentionIssues(message = missing)
                machine.connection.value !is ConnectionState.Connected -> MentionIssues(message = offline, retryable = true)
                else -> MentionIssues(machine.searchIssues(project, query).map { it.target() })
            }
        }, onPick = pick, onDismiss = dismiss)
    }
}

@Composable
internal fun sentText(raw: String): AnnotatedString {
    if ("-context" !in raw) return remember(raw) { AnnotatedString(raw) }
    val message = remember(raw) { parseSentMessage(raw) }
    val colors = HalTheme.colors
    val open = LocalOpenMention.current
    return remember(message, colors, open) {
        val style = TextLinkStyles(SpanStyle(color = colors.accent, background = colors.accentSoft))
        buildAnnotatedString {
            append(message.text)
            for (ref in message.mentions) {
                val target = ref.issue?.target() ?: Mention.Thread(ref.thread ?: continue, "", "")
                addLink(LinkAnnotation.Clickable("mention:${ref.start}", style) { open(target) }, ref.start, ref.end)
            }
        }
    }
}
