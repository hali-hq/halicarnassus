package com.halicarnassus.android.ui

import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.input.*
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.AlternateEmail
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.*
import androidx.compose.ui.text.*
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.unit.dp
import com.halicarnassus.android.R
import kotlinx.coroutines.launch

/** Half-open UTF-16 offsets into the caller's draft, in document order. */
internal data class MentionSpan(val range: TextRange, val target: Mention) {
    val label = " " + when (target) {
        is Mention.Thread -> "@" + target.title.take(32)
        is Mention.Issue -> "#${target.number}"
    } + " "
}

internal data class DisplayMention(val span: MentionSpan, val display: TextRange)

// Earlier token replacements shift both the next replacement and its tap target.
internal fun List<MentionSpan>.displayMentions(): List<DisplayMention> {
    var shift = 0
    return map { span ->
        val start = span.range.start + shift
        shift += span.label.length - span.range.length
        DisplayMention(span, TextRange(start, start + span.label.length))
    }
}

// Compose transforms both sides of an IME edit. Each buffer needs its own token ranges.
internal fun TextFieldBuffer.replaceMentions(
    parse: (CharSequence) -> List<MentionSpan>,
    style: (TextRange) -> Unit,
) {
    for ((span, display) in parse(asCharSequence()).displayMentions()) {
        replace(display.start, display.start + span.range.length, span.label)
        style(display)
    }
}

internal fun TextFieldState.insertMention(range: TextRange, token: String) {
    edit {
        // Reuse the following separator when replacing a selection or a typed @.
        val hasSpace = asCharSequence().getOrNull(range.max) == ' '
        replace(range.min, range.max, if (hasSpace) token else "$token ")
        selection = TextRange(range.min + token.length + 1)
    }
}

internal fun CharSequence.startsMention(at: Int) =
    getOrNull(at) == '@' && (at == 0 || this[at - 1].isWhitespace() || this[at - 1] in "([{")

/** Remember one per draft. The caller owns token encoding and recognition. */
internal class MentionEditor(val draft: TextFieldState) {
    private var insertion by mutableStateOf<TextRange?>(null)

    @Composable
    fun Button() {
        IconButton(onClick = { insertion = draft.selection }, modifier = Modifier.size(40.dp)) {
            Icon(
                Icons.Outlined.AlternateEmail, stringResource(R.string.mention_button),
                modifier = Modifier.size(20.dp), tint = HalTheme.colors.textMuted,
            )
        }
    }

    @Composable
    fun Field(
        placeholder: String,
        parse: (CharSequence) -> List<MentionSpan>,
        encode: (Mention) -> String,
        open: (Mention) -> Unit,
        modifier: Modifier = Modifier,
        interactionSource: MutableInteractionSource? = null,
        lines: TextFieldLineLimits = TextFieldLineLimits.MultiLine(1, 6),
        picker: @Composable (pick: (Mention) -> Unit, dismiss: () -> Unit) -> Unit,
    ) {
        val focus = remember { FocusRequester() }
        val scope = rememberCoroutineScope()
        val scroll = rememberScrollState()
        val colors = HalTheme.colors
        val style = MaterialTheme.typography.bodyLarge
        val chip = SpanStyle(color = colors.accent, background = colors.accentSoft)
        var layout by remember { mutableStateOf<(() -> TextLayoutResult?)?>(null) }
        val latestParse by rememberUpdatedState(parse)
        val mentions by remember(draft) { derivedStateOf { latestParse(draft.text).displayMentions() } }
        val empty by remember(draft) { derivedStateOf { draft.text.isEmpty() } }
        val compact = lines is TextFieldLineLimits.MultiLine && lines.minHeightInLines == 1
        val actions = mentions.flatMap { (span, _) ->
            val detail = span.target.detail()
            listOf(
                CustomAccessibilityAction(stringResource(R.string.mention_open, span.target.title, detail)) { open(span.target); true },
                CustomAccessibilityAction(stringResource(R.string.mention_remove, span.target.title, detail)) {
                    draft.edit { replace(span.range.start, span.range.end, "") }
                    true
                },
            )
        }

        BasicTextField(
            state = draft, scrollState = scroll, interactionSource = interactionSource,
            lineLimits = lines, keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
            textStyle = style.copy(color = colors.text), cursorBrush = SolidColor(colors.accent),
            modifier = modifier.fillMaxWidth().focusRequester(focus).semantics {
                contentDescription = placeholder
                customActions = actions
            },
            inputTransformation = {
                val at = selection.start - 1
                if (selection.collapsed && asCharSequence().startsMention(at) &&
                    changes.changeCount == 1 && changes.getRange(0) == TextRange(at, at + 1)
                ) scope.launch { insertion = TextRange(at, at + 1) }
            },
            outputTransformation = {
                replaceMentions(latestParse) { addStyle(chip, it.start, it.end) }
            },
            onTextLayout = { layout = it },
            decorator = { inner ->
                Box(
                    Modifier.fillMaxWidth().heightIn(min = if (compact) 28.dp else 0.dp)
                        .padding(start = 16.dp, end = 14.dp, bottom = 4.dp),
                    contentAlignment = if (compact) Alignment.CenterStart else Alignment.TopStart,
                ) {
                    if (empty) Text(placeholder, style = style, color = colors.textFaint)
                    Box(Modifier.fillMaxWidth().pointerInput(mentions, open) {
                        awaitEachGesture {
                            val down = awaitFirstDown(false, PointerEventPass.Initial)
                            val result = layout?.invoke() ?: return@awaitEachGesture
                            val point = down.position + Offset(0f, scroll.value.toFloat())
                            val hit = mentions.firstOrNull { (_, display) ->
                                (display.start until display.end).any { result.getBoundingBox(it).contains(point) }
                            } ?: return@awaitEachGesture
                            // Leave long presses and drags to the text field for selection.
                            do {
                                val change = awaitPointerEvent(PointerEventPass.Initial).changes.first()
                                if (change.uptimeMillis - down.uptimeMillis >= viewConfiguration.longPressTimeoutMillis) break
                                if ((change.position - down.position).getDistance() > viewConfiguration.touchSlop) break
                                if (!change.pressed) open(hit.span.target)
                            } while (change.pressed)
                        }
                    }) { inner() }
                }
            },
        )
        insertion?.let { range ->
            val dismiss: () -> Unit = {
                insertion = null
                focus.requestFocus()
            }
            picker({ target ->
                draft.insertMention(range, encode(target))
                dismiss()
            }, dismiss)
        }
    }
}
