package com.halicarnassus.android.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.os.Build
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.tappableElement
import androidx.compose.foundation.layout.windowInsetsBottomHeight
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.displayCutoutPadding
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Check
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material.icons.outlined.ContentCopy
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.runtime.key
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.DialogWindowProvider
import androidx.core.view.WindowCompat
import com.halicarnassus.android.R
import com.halicarnassus.android.data.DetailKey
import com.halicarnassus.android.data.FullOutputRequest
import com.halicarnassus.android.data.TranscriptState
import com.halicarnassus.core.DetailPart
import com.halicarnassus.core.DetailState
import com.halicarnassus.core.InputView
import com.halicarnassus.core.readToolInput
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext

/** The live thread's transcript a row of [actions] belongs to, or null (an archived thread). */
internal fun liveTranscript(actions: TranscriptActions): TranscriptState? = (actions as? ThreadViewModel)?.transcript

/**
 * A tool's Input or Output box. A tap anywhere on it (Copy aside) opens all
 * of it full screen ([FullOutputHost]); when it came cut short, a line at
 * its foot says so, and the viewer fetches the rest. Nothing loads before
 * the tap. In an archived thread ([transcript] null) it's a plain box.
 */
@Composable
internal fun ToolBox(
    text: String,
    label: String,
    part: DetailPart,
    item: Long,
    call: String,
    cut: Boolean,
    transcript: TranscriptState?,
    error: Boolean = false,
    tool: String = "",
    view: InputView? = null,
) {
    val hint = when {
        !cut -> null
        transcript?.supportsDetail == true -> stringResource(R.string.tool_cut_tap)
        else -> stringResource(R.string.tool_truncated)
    }
    val open = stringResource(
        if (part == DetailPart.TOOL_INPUT) R.string.full_output_open_input else R.string.full_output_open_output,
    )
    val modifier = if (transcript == null) {
        Modifier
    } else {
        Modifier
            .clip(HalTheme.shapes.card)
            .clickable(onClickLabel = open, role = Role.Button) {
                transcript.fullOutput = FullOutputRequest(item, part, label, call, error, text, cut, tool)
            }
    }
    if (view != null) {
        ReadableBox(view, label, text, modifier, hint)
    } else {
        CodeBlock(text, modifier, label = label, error = error, footnote = hint)
    }
}

/**
 * The box a row asked to show whole ([TranscriptState.fullOutput]), full
 * screen. On the thread screen, not in the row: new rows can push the row
 * out of the list, and the viewer stays open all the same.
 */
@Composable
fun FullOutputHost(transcript: TranscriptState) {
    val request = transcript.fullOutput ?: return
    key(request.item, request.part) {
        FullOutputViewer(transcript, request, onDismiss = { transcript.fullOutput = null })
    }
}

/**
 * The most characters the viewer's Copy puts on the clipboard: a clip goes
 * in one binder transaction (about 1 MB, two bytes a character), and a
 * bigger one throws.
 */
private const val MAX_COPY = 100_000

/** Longest piece of a line drawn as one text: a log on one line would stall a frame. */
private const val MAX_PIECE = 2_000

/**
 * A box whole, full screen. One that came cut short (from a Mac that sends
 * the rest) is fetched when it opens: loading, failed (with Retry), changed
 * since (with Load again), or its lines; its text is let go when it closes.
 * Any other shows what the phone has.
 */
@Composable
private fun FullOutputViewer(transcript: TranscriptState, request: FullOutputRequest, onDismiss: () -> Unit) {
    val colors = HalTheme.colors
    val item = request.item
    val part = request.part
    val fetch = request.cut && transcript.supportsDetail
    if (fetch) {
        DisposableEffect(transcript, item, part) {
            transcript.requestDetail(item, part)
            onDispose { transcript.releaseDetail(item, part) }
        }
    }
    val state = if (fetch) transcript.details[DetailKey(item, part)]?.state else null
    // What Copy copies: the whole once it's here, else what the phone has.
    val shown = when {
        !fetch -> request.inline
        state is DetailState.Ready -> state.text
        else -> null
    }
    // An input reads as its tool's does (a diff, a checklist), its source a tap away.
    val readable by produceState<InputView?>(null, shown, request.tool) {
        value = if (part == DetailPart.TOOL_INPUT && shown != null) {
            withContext(Dispatchers.Default) { readToolInput(request.tool, shown) }
        } else {
            null
        }
    }
    var source by remember { mutableStateOf(false) }
    val formatted = readable.takeIf { !source }
    val context = LocalContext.current
    val view = LocalView.current
    // Android 13+ confirms a copy itself; older ones get the check for a moment.
    var copied by remember { mutableStateOf(false) }
    // Why a copy was cut or failed, for a moment under the header (a toast
    // would sit under Android's own clipboard preview).
    var copyNote by remember { mutableStateOf<String?>(null) }
    LaunchedEffect(copyNote) {
        if (copyNote != null) {
            delay(3000)
            copyNote = null
        }
    }
    LaunchedEffect(copied) {
        if (copied) {
            delay(1500)
            copied = false
        }
    }
    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false),
    ) {
        val dialogView = LocalView.current
        SideEffect {
            val window = (dialogView.parent as? DialogWindowProvider)?.window ?: return@SideEffect
            val controller = WindowCompat.getInsetsController(window, dialogView)
            controller.isAppearanceLightStatusBars = colors.isLight
            controller.isAppearanceLightNavigationBars = colors.isLight
        }
        Surface(Modifier.fillMaxSize(), color = colors.appBg, contentColor = colors.text) {
          Box(Modifier.fillMaxSize()) {
            // The lines run under a bottom navigation bar (their list pads for it);
            // a side one (landscape) pads the whole of it.
            Column(
                Modifier
                    .fillMaxSize()
                    .statusBarsPadding()
                    .displayCutoutPadding()
                    .windowInsetsPadding(WindowInsets.navigationBars.only(WindowInsetsSides.Horizontal)),
            ) {
                Row(
                    Modifier
                        .fillMaxWidth()
                        .heightIn(min = 56.dp)
                        .padding(start = 16.dp, end = 4.dp, top = 8.dp, bottom = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(Modifier.weight(1f)) {
                        Text(
                            request.heading,
                            style = MaterialTheme.typography.titleMedium,
                            modifier = Modifier.semantics { heading() },
                        )
                        if (request.call.isNotBlank()) {
                            Text(
                                request.call,
                                style = MaterialTheme.typography.bodySmall,
                                color = colors.textMuted,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                    if (readable != null) {
                        TextButton(onClick = { source = !source }) {
                            Text(stringResource(if (source) R.string.tool_formatted else R.string.tool_source))
                        }
                    }
                    if (shown != null) {
                        IconButton(onClick = {
                            HalHaptics.confirm(view)
                            val (ok, note) = copyText(context, request.heading, shown)
                            copyNote = note
                            if (ok && Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) copied = true
                        }) {
                            if (copied) {
                                Icon(
                                    Icons.Outlined.Check,
                                    contentDescription = stringResource(R.string.action_copied),
                                    tint = colors.success,
                                )
                            } else {
                                Icon(Icons.Outlined.ContentCopy, contentDescription = stringResource(R.string.action_copy))
                            }
                        }
                    }
                    IconButton(onClick = onDismiss) {
                        Icon(Icons.Outlined.Close, contentDescription = stringResource(R.string.action_close))
                    }
                }
                HorizontalDivider(color = colors.border)
                copyNote?.let { note ->
                    Text(
                        note,
                        style = MaterialTheme.typography.bodySmall,
                        color = colors.text,
                        modifier = Modifier
                            .fillMaxWidth()
                            .background(colors.accentSoft)
                            .padding(horizontal = 16.dp, vertical = 10.dp)
                            .semantics { liveRegion = LiveRegionMode.Polite },
                    )
                }
                val retry = { transcript.requestDetail(item, part) }
                when {
                    !fetch && formatted != null -> ReadableViewer(formatted, null)
                    !fetch -> OutputLines(
                        request.inline,
                        if (request.cut) stringResource(R.string.tool_truncated) else null,
                        request.error,
                    )
                    state == null || state is DetailState.Loading -> Message {
                        CircularProgressIndicator(Modifier.size(28.dp), color = colors.accent)
                        Text(stringResource(R.string.full_output_loading), color = colors.textMuted)
                    }
                    state is DetailState.Failed -> Message {
                        Text(
                            stringResource(R.string.full_output_failed, state.reason),
                            color = colors.textMuted,
                            textAlign = TextAlign.Center,
                        )
                        OutlinedButton(onClick = retry) { Text(stringResource(R.string.action_retry)) }
                    }
                    state is DetailState.Outdated -> Message {
                        Text(
                            stringResource(R.string.full_output_changed),
                            color = colors.textMuted,
                            textAlign = TextAlign.Center,
                        )
                        OutlinedButton(onClick = retry) { Text(stringResource(R.string.full_output_load_again)) }
                    }
                    state is DetailState.Ready && formatted != null -> ReadableViewer(
                        formatted,
                        if (state.truncated) stringResource(R.string.full_output_rest_on_computer) else null,
                    )
                    state is DetailState.Ready -> OutputLines(
                        state.text,
                        if (state.truncated) stringResource(R.string.full_output_rest_on_computer) else null,
                        request.error,
                    )
                }
            }
            // A scrim behind 3-button navigation (gesture navigation has no
            // tappable bar, so the lines stay edge to edge there).
            Box(
                Modifier
                    .align(Alignment.BottomCenter)
                    .fillMaxWidth()
                    .windowInsetsBottomHeight(WindowInsets.tappableElement)
                    .background(colors.appBg.copy(alpha = 0.9f)),
            )
            }
        }
    }
}

/**
 * Puts [text] on the clipboard, its first [MAX_COPY] characters at most.
 * Whether it copied, and what to say when it was cut or failed.
 */
private fun copyText(context: Context, label: String, text: String): Pair<Boolean, String?> {
    var end = minOf(text.length, MAX_COPY)
    if (end < text.length && Character.isHighSurrogate(text[end - 1])) end--
    var ok = true
    val note = try {
        context.getSystemService(ClipboardManager::class.java)
            ?.setPrimaryClip(ClipData.newPlainText(label, text.substring(0, end)))
        if (end < text.length) context.getString(R.string.full_output_copied_first, "%,d".format(end)) else null
    } catch (e: RuntimeException) {
        ok = false
        context.getString(R.string.full_output_copy_failed, e.localizedMessage ?: e.javaClass.simpleName)
    }
    return ok to note
}

@Composable
private fun Message(content: @Composable () -> Unit) {
    Box(Modifier.fillMaxSize().navigationBarsPadding().padding(24.dp), contentAlignment = Alignment.Center) {
        Column(
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) { content() }
    }
}

/** [text] as lines in a lazy list, split off the main thread, under [note] (why it ends early) if any. */
@Composable
private fun OutputLines(text: String, note: String?, error: Boolean) {
    val colors = HalTheme.colors
    val lines by produceState<List<String>?>(null, text) {
        value = withContext(Dispatchers.Default) { outputPieces(text) }
    }
    val shown = lines
    if (shown == null) {
        Message { CircularProgressIndicator(Modifier.size(28.dp), color = colors.accent) }
        return
    }
    val style = MaterialTheme.typography.bodySmall.copy(fontFamily = CodeFont)
    if (note != null) {
        Text(
            note,
            style = MaterialTheme.typography.bodySmall,
            color = colors.textMuted,
            modifier = Modifier
                .fillMaxWidth()
                .background(colors.warningSoft)
                .padding(horizontal = 16.dp, vertical = 10.dp),
        )
    }
    SelectionContainer {
        LazyColumn(
            Modifier.fillMaxSize().background(colors.codeBg),
            contentPadding = PaddingValues(
                start = 12.dp,
                end = 12.dp,
                top = 10.dp,
                bottom = 10.dp + WindowInsets.navigationBars.asPaddingValues().calculateBottomPadding(),
            ),
        ) {
            items(shown) { line ->
                Text(line, style = style, color = if (error) colors.danger else colors.text)
            }
        }
    }
}

/**
 * [text]'s lines (split at \n, \r\n or \r), each long one cut into pieces of
 * [MAX_PIECE] at most (not inside a surrogate pair).
 */
internal fun outputPieces(text: String): List<String> {
    val out = ArrayList<String>()
    val lines = text.lines()
    for (line in if (lines.size > 1 && lines.last().isEmpty()) lines.dropLast(1) else lines) {
        var start = 0
        while (line.length - start > MAX_PIECE) {
            var end = start + MAX_PIECE
            if (Character.isHighSurrogate(line[end - 1])) end--
            out.add(line.substring(start, end))
            start = end
        }
        out.add(line.substring(start))
    }
    return out
}
