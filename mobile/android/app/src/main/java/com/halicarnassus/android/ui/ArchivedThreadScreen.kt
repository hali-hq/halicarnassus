package com.halicarnassus.android.ui

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.clearText
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Archive
import androidx.compose.material.icons.outlined.MoreVert
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarDuration
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.SnackbarResult
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.LifecycleEventEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import androidx.lifecycle.viewmodel.compose.viewModel
import com.halicarnassus.android.HalApp
import com.halicarnassus.android.R
import com.halicarnassus.android.data.ArchivedPreview
import com.halicarnassus.android.data.Machine
import com.halicarnassus.core.AnswerInfo
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.ItemBody
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.launch

/**
 * An archived thread: its transcript as it was left, read on demand (nothing
 * follows it), with no prompt buttons, and a message that restores it.
 */
class ArchivedThreadViewModel(
    private val machine: Machine,
    private val thread: String,
    private val archiveGen: ULong,
    private val drafts: DraftStore,
) : ViewModel(), TranscriptActions {
    val preview = ArchivedPreview(machine, thread, archiveGen, viewModelScope)

    /** User fold overrides keyed by each tool group's first item id. */
    val foldedGroups = mutableStateMapOf<Long, Boolean>()
    val gallery = GalleryState { threadImages(preview.items) }
    val fences = FenceHost(machine)

    /** A message, Restore or Delete is with the Mac: the others wait. */
    var working by mutableStateOf(false)

    val draft = TextFieldState(drafts.threadDraft(machine.hostId, thread).orEmpty())
    private val _errors = Channel<String>(Channel.BUFFERED)
    val errors = _errors.receiveAsFlow()
    val attachments = Attachments(machine, viewModelScope) { _errors.trySend(it) }

    /** The draft went out as a message. One that comes back goes to the live conversation's draft. */
    private var sent = false

    /** Restore the thread, then send. What's typed stays, and stays saved, until it's restored. */
    fun send() {
        if (working || attachments.uploading || (draft.text.isBlank() && attachments.items.isEmpty())) return
        working = true
        saveDraft()
        val restored = machine.restoreThenSend(thread, archiveGen) {
            val text = draft.text.toString()
            sent = true
            draft.clearText()
            drafts.clearThreadDraft(machine.hostId, thread)
            machine.send(
                thread, text, draftMessage(text), attachments.take().mapNotNull { it.ref },
                queue = false, restoreClosed = drafts::restoreThreadDraft,
            )
        }
        viewModelScope.launch {
            restored.join()
            working = false
        }
    }

    internal fun saveDraft() {
        val text = draft.text.toString()
        // Typed since it went out: the live conversation's draft.
        if (!sent || text.isNotBlank()) drafts.setThreadDraft(machine.hostId, thread, text)
    }

    override val failures: Int get() = 0
    override val readOnly: Boolean get() = true

    override fun answerPermission(item: Long, allow: Boolean, remember: Boolean) = Unit

    override fun answerQuestion(item: Long, answers: List<AnswerInfo>) = Unit

    init {
        preview.open()
        viewModelScope.launch {
            snapshotFlow { draft.text.toString() }.collectLatest {
                delay(DRAFT_SAVE_MS)
                saveDraft()
            }
        }
    }

    override fun onCleared() {
        saveDraft()
        fences.dispose()
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ArchivedThreadScreen(
    machine: Machine,
    threadId: String,
    archiveGen: ULong,
    title: String?,
    /** Unix seconds, when known. */
    archivedAt: Long?,
    /** The project it goes back to, whose files a message can mention. */
    project: String,
    onBack: () -> Unit,
    /** Docked left Project Hub is available on wide screens (top-left becomes a sidebar toggle). */
    dockedHub: Boolean = false,
    /** Whether the docked left Project Hub is currently open. */
    hubOpen: Boolean = false,
    /** It's live again: show it as an ordinary conversation. */
    onRestored: () -> Unit,
    /** It's gone for good. */
    onDeleted: () -> Unit,
    showNotices: Boolean = true,
) {
    val colors = HalTheme.colors
    val drafts = (LocalContext.current.applicationContext as HalApp).drafts
    val vm = viewModel(key = "archived:${machine.hostId}:${machine.instanceId}:$threadId:$archiveGen") {
        ArchivedThreadViewModel(machine, threadId, archiveGen, drafts)
    }
    LifecycleEventEffect(Lifecycle.Event.ON_STOP) { vm.saveDraft() }
    val preview = vm.preview
    val items = preview.items
    val connection by machine.connection.collectAsStateWithLifecycle()
    val pending by machine.pending.collectAsStateWithLifecycle()
    val snackbar = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()
    val listState = rememberLazyListState()
    var confirmDelete by rememberSaveable { mutableStateOf(false) }
    var showActions by rememberSaveable { mutableStateOf(false) }
    val view = LocalView.current
    val goBack = stringResource(R.string.action_go_back)
    val restoredLabel = stringResource(R.string.thread_restored)
    val deletedLabel = stringResource(R.string.thread_deleted)
    LaunchedEffect(machine, showNotices) {
        if (showNotices) machine.notices.collect { snackbar.showSnackbar(it) }
    }
    LaunchedEffect(vm) { vm.errors.collect { snackbar.showSnackbar(it) } }
    // Live again, by a message or Restore here or anywhere else: the ordinary
    // conversation takes over, with what's typed as its draft.
    val live by remember(machine, threadId) {
        machine.threads.map { threadId in it }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = false)
    LaunchedEffect(live, vm.working) {
        if (!live || vm.working) return@LaunchedEffect
        vm.saveDraft()
        onRestored()
    }
    val pickPhotos = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia(MAX_PHOTOS)) {
        vm.attachments.add(it)
    }
    // A Restore or Delete the Mac refused (restored or deleted elsewhere, say):
    // say why, and offer the way out.
    val refused: (String) -> Unit = { why ->
        scope.launch {
            snackbar.currentSnackbarData?.dismiss()
            val result = snackbar.showSnackbar(why, actionLabel = goBack, duration = SnackbarDuration.Long)
            if (result == SnackbarResult.ActionPerformed) onBack()
        }
    }
    val restore: () -> Unit = {
        if (!vm.working) {
            vm.working = true
            scope.launch {
                try {
                    val why = preview.restore()
                    // Said on the live conversation it turns into, once the Mac lists it.
                    if (why == null) machine.noteForThread(threadId, restoredLabel) else refused(why)
                } finally {
                    vm.working = false // Also when a rotation cancels it.
                }
            }
        }
    }
    val delete: () -> Unit = {
        confirmDelete = false
        if (!vm.working) {
            vm.working = true
            scope.launch {
                val why = try {
                    preview.delete()
                } finally {
                    vm.working = false
                }
                if (why == null) {
                    // Said on the hub it closes to, as deleting from the list does.
                    machine.noticeForHub(deletedLabel)
                    onDeleted()
                } else {
                    refused(why)
                }
            }
        }
    }
    if (confirmDelete) {
        DeleteArchivedDialog(onConfirm = delete, onDismiss = { confirmDelete = false })
    }
    if (showActions) {
        ArchivedThreadActionsSheet(
            title = title ?: stringResource(R.string.untitled_thread),
            onRestore = {
                showActions = false
                restore()
            },
            onDelete = {
                showActions = false
                confirmDelete = true
            },
            onDismiss = { showActions = false },
        )
    }
    val empty by remember { derivedStateOf { preview.items.isEmpty() } }
    // Nothing to restore, delete or write to once it's known to be gone.
    val gone = preview.error != null && empty

    Box(Modifier.fillMaxSize().halCanvasBackground(colors)) {
        Scaffold(
            containerColor = Color.Transparent,
            contentColor = colors.text,
            topBar = {
                Column {
                    TopAppBar(
                        colors = halTopAppBarColors(),
                        title = {
                            Column {
                                Text(
                                    title ?: stringResource(R.string.untitled_thread),
                                    style = MaterialTheme.typography.titleLarge,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                Text(
                                    archivedAt?.let { archivedWhen(it) } ?: stringResource(R.string.archived_preview_label),
                                    style = MaterialTheme.typography.labelMedium,
                                    color = colors.textFaint,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        },
                        navigationIcon = {
                            ForegroundNavIcon(
                                onClick = onBack,
                                dockedHub = dockedHub,
                                hubOpen = hubOpen,
                            )
                        },
                        actions = {
                            if (!gone) {
                                IconButton(onClick = { HalHaptics.click(view); showActions = true }, enabled = !vm.working) {
                                    Icon(
                                        Icons.Outlined.MoreVert,
                                        contentDescription = stringResource(R.string.action_thread_menu),
                                        tint = colors.textMuted,
                                    )
                                }
                            }
                        },
                    )
                    HorizontalDivider(color = colors.border)
                }
            },
            bottomBar = {
                if (!gone) {
                    Composer(
                        machine = machine,
                        draft = vm.draft,
                        attachments = vm.attachments,
                        running = false,
                        onAttach = {
                            pickPhotos.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly))
                        },
                        onSend = {
                            HalHaptics.confirm(view)
                            vm.send()
                        },
                        // The model and what's queued come with the live thread.
                        thread = null,
                        project = project,
                        // Sent, but the connection dropped before the live thread came.
                        pending = pending.filter { it.thread == threadId },
                        offline = connection !is ConnectionState.Connected,
                        above = { ArchivedNote() },
                    )
                }
            },
            snackbarHost = { HalSnackbarHost(snackbar) },
            contentWindowInsets = WindowInsets(0),
        ) { padding ->
            Box(Modifier.fillMaxSize().padding(padding)) {
                Column(Modifier.fillMaxSize()) {
                    when {
                        gone -> Column(
                            Modifier.fillMaxSize().padding(32.dp),
                            verticalArrangement = Arrangement.spacedBy(12.dp, Alignment.CenterVertically),
                            horizontalAlignment = Alignment.CenterHorizontally,
                        ) {
                            Text(
                                stringResource(R.string.archived_preview_cant_open),
                                style = MaterialTheme.typography.titleMedium,
                                color = colors.textMuted,
                            )
                            Text(
                                preview.error.orEmpty().ifBlank { stringResource(R.string.archived_preview_gone) },
                                style = MaterialTheme.typography.bodyMedium,
                                color = colors.textFaint,
                            )
                            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                OutlinedButton(onClick = onBack, shape = HalTheme.shapes.control) {
                                    Text(goBack, color = colors.text)
                                }
                                Button(onClick = preview::open, shape = HalTheme.shapes.control) {
                                    Text(stringResource(R.string.action_retry))
                                }
                            }
                        }
                        !preview.loaded -> Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                            PulsingDot(size = 10.dp)
                        }
                        empty -> EmptyState(stringResource(R.string.thread_empty))
                        else -> {
                            val rows by remember(preview, vm) {
                                derivedStateOf { transcriptRows(preview.items, vm.foldedGroups) }
                            }
                            GalleryViewer(vm.gallery)
                            FenceVectorViewer(vm.fences)
                            CompositionLocalProvider(
                                LocalGallery provides vm.gallery,
                                LocalFenceHost provides vm.fences,
                            ) {
                                // Upside down, as a live conversation: it opens at its end.
                                LazyColumn(
                                    state = listState,
                                    reverseLayout = true,
                                    contentPadding = PaddingValues(vertical = 8.dp),
                                    modifier = Modifier.fillMaxSize(),
                                ) {
                                    items(
                                        count = rows.size,
                                        key = { offset ->
                                            when (val row = rows[rows.size - 1 - offset]) {
                                                is TranscriptRow.Item -> items[row.index].id
                                                is TranscriptRow.Header -> "group:${items[row.group.items.first].id}"
                                            }
                                        },
                                        contentType = { offset ->
                                            when (val row = rows[rows.size - 1 - offset]) {
                                                is TranscriptRow.Item -> contentType(items[row.index])
                                                is TranscriptRow.Header -> CONTENT_TYPE_GROUP_HEADER
                                            }
                                        },
                                    ) { offset ->
                                        when (val row = rows[rows.size - 1 - offset]) {
                                            is TranscriptRow.Item -> TranscriptItem(
                                                item = items[row.index],
                                                actions = vm,
                                                inRunningTurn = false,
                                            )
                                            is TranscriptRow.Header -> {
                                                val firstId = items[row.group.items.first].id
                                                val lastTool = (items[row.group.lastCall].body as? ItemBody.Tool)?.tool
                                                ToolGroupHeader(
                                                    group = row.group,
                                                    lastTool = lastTool,
                                                    folded = row.folded,
                                                    inRunningTurn = false,
                                                    onToggle = { vm.foldedGroups[firstId] = !row.folded },
                                                    images = row.images,
                                                )
                                            }
                                        }
                                    }
                                    if (preview.earlier > 0) {
                                        item(key = "earlier", contentType = "earlier") {
                                            // Shown means scrolled up to it: read further back.
                                            LaunchedEffect(preview.earlier) { preview.loadEarlier() }
                                            Box(Modifier.fillMaxWidth().padding(16.dp), contentAlignment = Alignment.Center) {
                                                PulsingDot(size = 8.dp)
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                // Over the top, taking no room: it never moves what's under a finger (#592).
                ConnectionBanner(machine)
            }
        }
    }
}

/** Over the composer: writing here brings the thread back. */
@Composable
private fun ArchivedNote() {
    val colors = HalTheme.colors
    Row(
        Modifier.padding(horizontal = 6.dp).semantics(mergeDescendants = true) {},
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Icon(Icons.Outlined.Archive, null, tint = colors.textMuted, modifier = Modifier.size(18.dp))
        Text(
            stringResource(R.string.archived_note),
            style = MaterialTheme.typography.bodyMedium,
            color = colors.textMuted,
        )
    }
}
