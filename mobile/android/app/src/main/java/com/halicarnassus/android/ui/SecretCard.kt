package com.halicarnassus.android.ui

import android.text.InputType
import android.util.TypedValue
import android.view.Gravity
import android.view.inputmethod.EditorInfo
import android.widget.EditText
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.border
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.relocation.BringIntoViewRequester
import androidx.compose.foundation.relocation.bringIntoViewRequester
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.ErrorOutline
import androidx.compose.material.icons.outlined.Shield
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import com.halicarnassus.android.R
import com.halicarnassus.core.SecretRequestInfo
import kotlin.math.roundToInt
import kotlinx.coroutines.delay

/**
 * A secret the thread's agent asked for (`hal secret ask`): its name and why, a password
 * field, Decline and Submit, styled as [QuestionCard] and its buttons. The field keeps no
 * saved state and asks the keyboard not to learn from it; its text is cleared on submit,
 * decline, and when the card leaves. `onAnswer(id, value or null to decline, done)`: `done`
 * gets the error, if any.
 */
@OptIn(ExperimentalLayoutApi::class, ExperimentalFoundationApi::class)
@Composable
fun SecretCard(
    request: SecretRequestInfo,
    onAnswer: (String, String?, (String?) -> Unit) -> Unit,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    var field by remember(request.id) { mutableStateOf<EditText?>(null) }
    var focused by remember(request.id) { mutableStateOf(false) }
    var busy by remember(request.id) { mutableStateOf(false) }
    var error by remember(request.id) { mutableStateOf<String?>(null) }
    val pasteFirst = stringResource(R.string.secret_paste_first)
    val answer = { give: Boolean ->
        val value = if (give) field?.text?.toString().orEmpty() else null
        if (value == "") {
            error = pasteFirst
        } else {
            if (give) HalHaptics.confirm(view) else HalHaptics.reject(view)
            field?.text?.clear()
            busy = true
            error = null
            onAnswer(request.id, value) { failed ->
                busy = false
                error = failed
            }
        }
    }
    // Typing: the field and the buttons stay in sight as the keyboard comes up.
    val inSight = remember { BringIntoViewRequester() }
    val keyboard = WindowInsets.ime.getBottom(LocalDensity.current)
    LaunchedEffect(focused, keyboard) {
        if (focused) {
            delay(50)
            inSight.bringIntoView()
        }
    }
    val submit by rememberUpdatedState { if (!busy) answer(true) }
    val textSize = MaterialTheme.typography.bodyMedium.fontSize.value
    val hint = stringResource(R.string.secret_paste_hint)
    val label = stringResource(R.string.secret_field_label, request.name)
    Surface(
        color = colors.accentCardBg,
        shape = HalTheme.shapes.menu,
        border = BorderStroke(1.dp, colors.accent.copy(alpha = 0.40f)),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Row(horizontalArrangement = Arrangement.spacedBy(10.dp), verticalAlignment = Alignment.Top) {
                Box(
                    Modifier
                        .size(26.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .background(colors.accent.copy(alpha = 0.14f))
                        .border(1.dp, colors.accent.copy(alpha = 0.25f), RoundedCornerShape(6.dp)),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(Icons.Outlined.Shield, null, Modifier.size(14.dp), tint = colors.accent)
                }
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text(
                        stringResource(R.string.secret_requested_label),
                        style = MaterialTheme.typography.labelSmall,
                        color = colors.accent,
                    )
                    Text(
                        request.name,
                        style = MaterialTheme.typography.titleSmall,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.SemiBold,
                        color = colors.text,
                    )
                }
            }
            Text(request.why, style = MaterialTheme.typography.bodySmall, color = colors.textMuted)
            Column(Modifier.bringIntoViewRequester(inSight), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            AndroidView(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 48.dp)
                    .clip(HalTheme.shapes.control)
                    .background(colors.appBg)
                    .border(1.dp, if (focused) colors.accent.copy(alpha = 0.6f) else colors.border, HalTheme.shapes.control),
                factory = { context ->
                    EditText(context).apply {
                        inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
                        imeOptions = EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING or EditorInfo.IME_ACTION_DONE
                        // A password field's own typeface is monospace: keep the app's.
                        typeface = android.graphics.Typeface.DEFAULT
                        isSaveEnabled = false
                        background = null
                        gravity = Gravity.CENTER_VERTICAL
                        val density = context.resources.displayMetrics.density
                        minHeight = (48 * density).roundToInt()
                        val side = (12 * density).roundToInt()
                        setPadding(side, 0, side, 0)
                        setHint(hint)
                        contentDescription = label
                        setOnFocusChangeListener { _, has -> focused = has }
                        setOnEditorActionListener { _, action, _ ->
                            (action == EditorInfo.IME_ACTION_DONE).also { if (it) submit() }
                        }
                        field = this
                    }
                },
                update = {
                    it.setTextSize(TypedValue.COMPLEX_UNIT_SP, textSize)
                    it.setTextColor(colors.text.toArgb())
                    it.setHintTextColor(colors.textFaint.toArgb())
                },
                onRelease = { it.text.clear() },
            )
            error?.let {
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.CenterVertically) {
                    Icon(Icons.Outlined.ErrorOutline, null, Modifier.size(14.dp), tint = colors.danger)
                    Text(it, style = MaterialTheme.typography.bodySmall, color = colors.danger)
                }
            }
            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End),
                verticalArrangement = Arrangement.spacedBy(6.dp),
                modifier = Modifier.fillMaxWidth(),
            ) {
                TextButton(onClick = { answer(false) }, enabled = !busy, shape = HalTheme.shapes.control) {
                    Text(stringResource(R.string.secret_decline), color = if (busy) colors.textFaint else colors.textMuted)
                }
                Button(
                    onClick = { answer(true) },
                    enabled = !busy,
                    shape = HalTheme.shapes.control,
                    colors = ButtonDefaults.buttonColors(
                        containerColor = colors.accent,
                        contentColor = colors.appBg,
                        disabledContainerColor = colors.surfaceHover,
                        disabledContentColor = colors.textFaint,
                    ),
                ) {
                    Text(stringResource(R.string.secret_submit))
                }
            }
            }
        }
    }
}
