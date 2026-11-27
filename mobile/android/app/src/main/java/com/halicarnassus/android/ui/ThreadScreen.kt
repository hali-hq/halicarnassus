package com.halicarnassus.android.ui

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleIn
import androidx.compose.animation.scaleOut
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.clearText
import androidx.compose.foundation.text.input.setTextAndPlaceCursorAtEnd
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material.icons.outlined.AddPhotoAlternate
import androidx.compose.material.icons.outlined.Schedule
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.FilledTonalIconButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SmallFloatingActionButton
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextField
import androidx.compose.material3.TextFieldDefaults
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import androidx.lifecycle.viewmodel.compose.viewModel
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Hub
import com.halicarnassus.android.data.PendingSend
import com.halicarnassus.android.data.ReturnedDraft
import com.halicarnassus.android.data.draftKey
import com.halicarnassus.core.AnswerInfo
import com.halicarnassus.core.ClientException
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.ItemBody
import com.halicarnassus.core.ItemView
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.launch

/** One open thread: follows its transcript for as long as the screen is on the back stack. */
class ThreadViewModel(private val hub: Hub, val thread: String) : ViewModel(), TranscriptActions {
    override var failures by mutableIntStateOf(0)
        private set
    val transcript = hub.openThread(thread)
    val draft = TextFieldState()
    var queue by mutableStateOf(false)
    private val _errors = Channel<String>(Channel.BUFFERED)
    val errors = _errors.receiveAsFlow()
    val attachments = Attachments(hub, viewModelScope) { _errors.trySend(it) }

    /** Where the transcript stood when the user tapped Stop: the turn end after it is theirs. */
    private var stoppedAt by mutableStateOf<Long?>(null)

    fun send() {
        val text = draft.text.toString().trim()
        if ((text.isEmpty() && attachments.items.isEmpty()) || attachments.uploading) return
        val photos = attachments.take()
        val queued = queue
        draft.clearText()
        queue = false
        warning = null
        // The Hub owns it from here: it waits for the connection, and comes
        // back as this thread's draft if it doesn't go, screen open or not.
        hub.send(thread, text, photos.mapNotNull { it.ref }, queued)
    }

    /** Shown above the composer: a returned draft may have been sent after all. */
    var warning by mutableStateOf<String?>(null)

    private fun restore(returned: ReturnedDraft) {
        val now = draft.text.toString()
        draft.setTextAndPlaceCursorAtEnd(if (now.isBlank()) returned.text else "${returned.text}\n$now")
        if (returned.warning != null) warning = returned.warning
    }

    init {
        hub.takeDraft(draftKey(thread))?.let(::restore)
        viewModelScope.launch {
            hub.draftReturned.collect { key ->
                if (key != draftKey(thread)) return@collect
                hub.takeDraft(key)?.let(::restore)
            }
        }
    }

    fun stop() {
        val at = transcript.earlier + transcript.items.size
        call {
            hub.stop(thread)
            // Only a Stop the Mac took: a failed one says nothing about the turn's end.
            stoppedAt = at
        }
    }

    /**
     * A turn that ended "error during execution" right after the user's own
     * Stop was stopped, not failed. (Hosts that say "interrupted" need no
     * guessing; this covers the ones that don't, for this screen's life.)
     */
    override fun stoppedByUser(item: ItemView): Boolean {
        val from = stoppedAt ?: return false
        val body = item.body as? ItemBody.TurnEnd ?: return false
        if (body.subtype != "error_during_execution" || item.ix < from) return false
        // The first turn end at or after the Stop, no later one.
        return transcript.items.none {
            it.ix in from until item.ix && it.body is ItemBody.TurnEnd
        }
    }

    fun loadEarlier() = hub.loadEarlier(thread)

    override fun answerPermission(item: Long, allow: Boolean, remember: Boolean) =
        call { hub.answerPermission(thread, item, allow, remember) }

    override fun answerQuestion(item: Long, answers: List<AnswerInfo>) =
        call { hub.answerQuestion(thread, item, answers) }

    private fun call(action: suspend () -> Unit) {
        viewModelScope.launch {
            try {
                action()
            } catch (e: ClientException) {
                failures++
                _errors.trySend(e.message.orEmpty())
            }
        }
    }

    override fun onCleared() = hub.closeThread(thread)
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ThreadScreen(hub: Hub, threadId: String, onBack: () -> Unit) {
    val vm = viewModel(key = threadId) { ThreadViewModel(hub, threadId) }
    val threads by hub.threads.collectAsStateWithLifecycle()
    val connection by hub.connection.collectAsStateWithLifecycle()
    val pending by hub.pending.collectAsStateWithLifecycle()
    val thread = threads[threadId]
    val running = thread?.running == true
    val transcript = vm.transcript
    val items = transcript.items
    val snackbar = remember { SnackbarHostState() }
    LaunchedEffect(vm) { vm.errors.collect { snackbar.showSnackbar(it) } }
    LaunchedEffect(hub) { hub.notices.collect { snackbar.showSnackbar(it) } }

    val listState = rememberLazyListState()
    val scope = rememberCoroutineScope()
    // The list is upside down: index 0 is the newest row, at the bottom.
    val atBottom by remember { derivedStateOf { listState.firstVisibleItemIndex <= 1 } }
    // Follow new items while at the bottom. Read in a flow, not here, so a
    // streaming reply doesn't recompose the whole screen.
    LaunchedEffect(transcript) {
        snapshotFlow { transcript.items.lastOrNull()?.id }.collect {
            if (atBottom) listState.scrollToItem(0)
        }
    }
    val empty by remember { derivedStateOf { transcript.items.isEmpty() } }

    val pickPhotos = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia(MAX_PHOTOS)) {
        vm.attachments.add(it)
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Column {
                        Text(
                            thread?.title ?: stringResource(R.string.untitled_thread),
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        val sub = listOfNotNull(
                            thread?.branch,
                            stringResource(if (running) R.string.thread_running else R.string.thread_idle),
                        ).joinToString(" · ")
                        Text(
                            sub,
                            style = MaterialTheme.typography.labelMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                },
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(Icons.AutoMirrored.Filled.ArrowBack, stringResource(R.string.action_back))
                    }
                },
            )
        },
        snackbarHost = { SnackbarHost(snackbar) },
        bottomBar = {
            Composer(
                draft = vm.draft,
                attachments = vm.attachments,
                running = running,
                queue = vm.queue,
                onQueueChange = { vm.queue = it },
                onAttach = {
                    pickPhotos.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly))
                },
                onSend = vm::send,
                onStop = vm::stop,
                pending = pending.filter { it.thread == threadId },
                offline = connection !is ConnectionState.Connected,
                onCancel = hub::cancel,
                warning = vm.warning,
            )
        },
        contentWindowInsets = WindowInsets(0),
    ) { padding ->
        Box(Modifier.fillMaxSize().padding(padding)) {
            Column(Modifier.fillMaxSize()) {
                ConnectionBanner(hub)
                when {
                    transcript.error != null && empty ->
                        EmptyState(stringResource(R.string.thread_cant_open), body = transcript.error)
                    !transcript.loaded -> Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                        CircularProgressIndicator()
                    }
                    empty -> EmptyState(stringResource(R.string.thread_empty))
                    else -> LazyColumn(
                        state = listState,
                        reverseLayout = true,
                        contentPadding = PaddingValues(vertical = 8.dp),
                        modifier = Modifier.fillMaxSize(),
                    ) {
                        item(key = "working", contentType = "working") {
                            if (running) Working()
                        }
                        items(
                            count = items.size,
                            key = { items[items.size - 1 - it].id },
                            contentType = { contentType(items[items.size - 1 - it]) },
                        ) {
                            TranscriptItem(items[items.size - 1 - it], vm)
                        }
                        if (transcript.earlier > 0) {
                            item(key = "earlier", contentType = "earlier") {
                                // Shown means scrolled up to it: read further back.
                                LaunchedEffect(transcript.earlier) { vm.loadEarlier() }
                                Box(Modifier.fillMaxWidth().padding(16.dp), contentAlignment = Alignment.Center) {
                                    CircularProgressIndicator(Modifier.size(24.dp), strokeWidth = 2.dp)
                                }
                            }
                        }
                    }
                }
            }
            AnimatedVisibility(
                visible = !atBottom && !empty,
                enter = scaleIn() + fadeIn(),
                exit = scaleOut() + fadeOut(),
                modifier = Modifier.align(Alignment.BottomEnd).padding(16.dp),
            ) {
                SmallFloatingActionButton(onClick = { scope.launch { listState.animateScrollToItem(0) } }) {
                    Icon(Icons.Filled.KeyboardArrowDown, stringResource(R.string.action_scroll_to_end))
                }
            }
        }
    }
}

private const val MAX_PHOTOS = 6

@Composable
private fun Working() {
    Row(
        Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
        Spacer(Modifier.width(10.dp))
        Text(
            stringResource(R.string.thread_working),
            style = MaterialTheme.typography.labelLarge,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

/**
 * The message box: photos, text, send. While a turn runs, a message steers it
 * unless "queue" is on, and a stop button ends the turn.
 */
@Composable
private fun Composer(
    draft: TextFieldState,
    attachments: Attachments,
    running: Boolean,
    queue: Boolean,
    onQueueChange: (Boolean) -> Unit,
    onAttach: () -> Unit,
    onSend: () -> Unit,
    onStop: () -> Unit,
    pending: List<PendingSend>,
    offline: Boolean,
    onCancel: (PendingSend) -> Unit,
    warning: String?,
) {
    Surface(color = MaterialTheme.colorScheme.surfaceContainer) {
        Column(
            Modifier.navigationBarsPadding().imePadding().padding(horizontal = 8.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            warning?.let {
                Text(
                    it,
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.error,
                    modifier = Modifier.padding(horizontal = 12.dp),
                )
            }
            // Sent but not yet with the Mac: say so while there's no connection.
            if (offline) {
                pending.forEach { item ->
                    PendingRow(
                        item.text.ifEmpty { "\uD83D\uDCF7" },
                        onCancel = { onCancel(item) },
                        modifier = Modifier.padding(start = 12.dp),
                    )
                }
            }
            if (attachments.items.isNotEmpty()) {
                AttachmentRow(attachments.items, attachments::remove, Modifier.padding(horizontal = 8.dp))
            }
            if (running) {
                FilterChip(
                    selected = queue,
                    onClick = { onQueueChange(!queue) },
                    label = { Text(stringResource(R.string.composer_queue)) },
                    leadingIcon = { Icon(Icons.Outlined.Schedule, null, Modifier.size(18.dp)) },
                    modifier = Modifier.padding(horizontal = 8.dp),
                )
            }
            Row(verticalAlignment = Alignment.Bottom) {
                IconButton(onClick = onAttach) {
                    Icon(Icons.Outlined.AddPhotoAlternate, stringResource(R.string.action_attach_photos))
                }
                TextField(
                    state = draft,
                    placeholder = {
                        Text(stringResource(if (running) R.string.composer_steer else R.string.composer_message))
                    },
                    lineLimits = TextFieldLineLimits.MultiLine(1, 6),
                    keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
                    shape = RoundedCornerShape(24.dp),
                    colors = TextFieldDefaults.colors(
                        focusedIndicatorColor = Color.Transparent,
                        unfocusedIndicatorColor = Color.Transparent,
                        disabledIndicatorColor = Color.Transparent,
                        focusedContainerColor = MaterialTheme.colorScheme.surfaceContainerHighest,
                        unfocusedContainerColor = MaterialTheme.colorScheme.surfaceContainerHighest,
                    ),
                    modifier = Modifier.weight(1f),
                )
                if (running) {
                    FilledTonalIconButton(
                        onClick = onStop,
                        colors = IconButtonDefaults.filledTonalIconButtonColors(
                            containerColor = MaterialTheme.colorScheme.errorContainer,
                            contentColor = MaterialTheme.colorScheme.onErrorContainer,
                        ),
                        modifier = Modifier.padding(start = 4.dp, bottom = 4.dp),
                    ) { Icon(Icons.Filled.Stop, stringResource(R.string.action_stop)) }
                }
                val canSend = (draft.text.isNotBlank() || attachments.items.isNotEmpty()) && !attachments.uploading
                FilledIconButton(
                    onClick = onSend,
                    enabled = canSend,
                    modifier = Modifier.padding(start = 4.dp, bottom = 4.dp),
                ) {
                    Icon(Icons.AutoMirrored.Filled.Send, stringResource(R.string.action_send))
                }
            }
        }
    }
}
