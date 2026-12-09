package com.halicarnassus.android.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Archive
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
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
import androidx.compose.material3.Surface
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
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import androidx.lifecycle.viewmodel.compose.viewModel
import com.halicarnassus.android.R
import com.halicarnassus.android.data.ArchivedPreview
import com.halicarnassus.android.data.Machine
import com.halicarnassus.core.AnswerInfo
import com.halicarnassus.core.ItemBody
import kotlinx.coroutines.launch

/**
 * An archived thread opened read only: its transcript as it was left, read
 * on demand (nothing follows it), with no composer and no prompt buttons.
 */
class ArchivedThreadViewModel(
    machine: Machine,
    thread: String,
    archiveGen: ULong,
) : ViewModel(), TranscriptActions {
    val preview = ArchivedPreview(machine, thread, archiveGen, viewModelScope)

    /** User fold overrides keyed by each tool group's first item id. */
    val foldedGroups = mutableStateMapOf<Long, Boolean>()
    val gallery = GalleryState { threadImages(preview.items) }
    val fences = FenceHost(machine)

    /** Restore or Delete is with the Mac: both wait. */
    var working by mutableStateOf(false)

    override val failures: Int get() = 0
    override val readOnly: Boolean get() = true

    override fun answerPermission(item: Long, allow: Boolean, remember: Boolean) = Unit

    override fun answerQuestion(item: Long, answers: List<AnswerInfo>) = Unit

    init {
        preview.open()
    }

    override fun onCleared() {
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
    val vm = viewModel(key = "archived:${machine.hostId}:${machine.instanceId}:$threadId:$archiveGen") {
        ArchivedThreadViewModel(machine, threadId, archiveGen)
    }
    val preview = vm.preview
    val items = preview.items
    val snackbar = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()
    val listState = rememberLazyListState()
    var confirmDelete by rememberSaveable { mutableStateOf(false) }
    val goBack = stringResource(R.string.action_go_back)
    val restoredLabel = stringResource(R.string.thread_restored)
    val deletedLabel = stringResource(R.string.thread_deleted)
    LaunchedEffect(machine, showNotices) {
        if (showNotices) machine.notices.collect { snackbar.showSnackbar(it) }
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
                val why = preview.restore()
                vm.working = false
                if (why == null) {
                    // Said on the live conversation it turns into.
                    machine.noteForThread(threadId, restoredLabel)
                    onRestored()
                } else {
                    refused(why)
                }
            }
        }
    }
    val delete: () -> Unit = {
        confirmDelete = false
        if (!vm.working) {
            vm.working = true
            scope.launch {
                val why = preview.delete()
                vm.working = false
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
    val empty by remember { derivedStateOf { preview.items.isEmpty() } }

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
                    )
                    HorizontalDivider(color = colors.border)
                }
            },
            bottomBar = {
                ArchivedBar(
                    working = vm.working,
                    // Nothing to restore or delete once it's known to be gone.
                    enabled = preview.error == null || !empty,
                    onRestore = restore,
                    onDelete = { confirmDelete = true },
                )
            },
            snackbarHost = { HalSnackbarHost(snackbar) },
            contentWindowInsets = WindowInsets(0),
        ) { padding ->
            Box(Modifier.fillMaxSize().padding(padding)) {
                Column(Modifier.fillMaxSize()) {
                    when {
                        preview.error != null && empty -> Column(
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

/**
 * In place of the composer: says the thread is archived, with Restore (it
 * comes back as a live conversation) and Delete (asked first). On a narrow
 * screen or at large text the label takes a row of its own above the buttons.
 */
@Composable
private fun ArchivedBar(working: Boolean, enabled: Boolean, onRestore: () -> Unit, onDelete: () -> Unit) {
    val colors = HalTheme.colors
    val active = enabled && !working
    val fontScale = LocalDensity.current.fontScale
    val label: @Composable (Modifier) -> Unit = { modifier ->
        Row(
            modifier.semantics(mergeDescendants = true) {},
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Icon(Icons.Outlined.Archive, null, tint = colors.textFaint, modifier = Modifier.size(18.dp))
            Text(
                stringResource(R.string.archived_preview_label),
                style = MaterialTheme.typography.labelLarge,
                color = colors.textMuted,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
    val delete: @Composable (Modifier) -> Unit = { modifier ->
        OutlinedButton(
            onClick = onDelete,
            enabled = active,
            shape = HalTheme.shapes.control,
            border = BorderStroke(1.dp, if (active) colors.danger.copy(alpha = 0.5f) else colors.border),
            contentPadding = ArchivedButtonPadding,
            modifier = modifier.heightIn(min = 48.dp),
        ) {
            ButtonLabel(stringResource(R.string.action_delete), if (active) colors.danger else colors.textFaint)
        }
    }
    val restore: @Composable (Modifier) -> Unit = { modifier ->
        Button(
            onClick = onRestore,
            enabled = active,
            shape = HalTheme.shapes.control,
            colors = ButtonDefaults.buttonColors(containerColor = colors.accent, contentColor = colors.appBg),
            contentPadding = ArchivedButtonPadding,
            modifier = modifier.heightIn(min = 48.dp),
        ) {
            ButtonLabel(stringResource(R.string.action_restore), Color.Unspecified)
        }
    }
    Surface(color = colors.sidebarBg, contentColor = colors.text) {
        Column(Modifier.fillMaxWidth().navigationBarsPadding()) {
            HorizontalDivider(color = colors.border)
            BoxWithConstraints(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp)) {
                if (maxWidth < 360.dp || fontScale >= 1.3f) {
                    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        label(Modifier.fillMaxWidth())
                        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            delete(Modifier.weight(1f))
                            restore(Modifier.weight(1f))
                        }
                    }
                } else {
                    Row(
                        Modifier.fillMaxWidth().heightIn(min = 48.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        label(Modifier.weight(1f))
                        delete(Modifier)
                        restore(Modifier)
                    }
                }
            }
        }
    }
}

private val ArchivedButtonPadding = PaddingValues(horizontal = 16.dp, vertical = 10.dp)

/** A button's word on one line: cut short, never broken mid-word. */
@Composable
private fun ButtonLabel(text: String, color: Color) {
    Text(text, color = color, maxLines = 1, softWrap = false, overflow = TextOverflow.Ellipsis)
}
