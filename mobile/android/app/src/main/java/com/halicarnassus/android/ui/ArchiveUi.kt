package com.halicarnassus.android.ui

import androidx.compose.foundation.layout.size
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.LiveHelp
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material.icons.outlined.Archive
import androidx.compose.material.icons.outlined.DeleteOutline
import androidx.compose.material.icons.outlined.Unarchive
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import com.halicarnassus.android.R
import com.halicarnassus.android.data.ArchiveApi
import com.halicarnassus.android.data.ArchiveAttempt
import com.halicarnassus.android.data.archiveOrAsk
import com.halicarnassus.core.archiveBusyError
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch

/** What the Mac refuses a busy thread's archiving with, read from the core once. */
private val busyReason: String by lazy { archiveBusyError() }

/**
 * Archiving a live thread from the hub or its conversation: a busy thread
 * asks first ([askBusy]) and, confirmed, is stopped and archived. Main thread.
 */
@Stable
class ArchiveController(
    private val api: ArchiveApi,
    private val scope: CoroutineScope,
    private val busy: () -> String,
    private val onDone: (thread: String, ArchiveAttempt) -> Unit,
) {
    /** The thread whose stop-and-archive is being asked about. */
    var askBusy by mutableStateOf<String?>(null)
        private set

    /** Threads being archived: their actions wait. */
    var working by mutableStateOf<Set<String>>(emptySet())
        private set

    fun archive(thread: String, force: Boolean = false) {
        if (thread in working) return
        askBusy = null
        working = working + thread
        scope.launch {
            val result = try {
                archiveOrAsk(api, thread, force, busy())
            } finally {
                working = working - thread
            }
            if (result == ArchiveAttempt.Busy) askBusy = thread else onDone(thread, result)
        }
    }

    fun confirmBusy() {
        val thread = askBusy ?: return
        archive(thread, force = true)
    }

    fun dismissBusy() {
        askBusy = null
    }
}

/**
 * An [ArchiveController] for this screen, with its stop-and-archive question.
 * [onDone] hears every outcome but [ArchiveAttempt.Busy].
 */
@Composable
fun rememberArchiveController(api: ArchiveApi, onDone: (thread: String, ArchiveAttempt) -> Unit): ArchiveController {
    val scope = rememberCoroutineScope()
    val done by rememberUpdatedState(onDone)
    val controller = remember(api, scope) {
        ArchiveController(api, scope, busy = { busyReason }) { thread, result -> done(thread, result) }
    }
    if (controller.askBusy != null) {
        ConfirmDialog(
            title = stringResource(R.string.archive_busy_title),
            body = stringResource(R.string.archive_busy_body),
            confirm = stringResource(R.string.action_stop_and_archive),
            danger = true,
            onConfirm = controller::confirmBusy,
            onDismiss = controller::dismissBusy,
        )
    }
    return controller
}

/** A yes-or-no question in Hali's colors; [danger] paints the confirm button red. */
@Composable
fun ConfirmDialog(
    title: String,
    body: String,
    confirm: String,
    danger: Boolean,
    onConfirm: () -> Unit,
    onDismiss: () -> Unit,
) {
    val colors = HalTheme.colors
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = colors.menuBg,
        titleContentColor = colors.text,
        textContentColor = colors.textMuted,
        shape = HalTheme.shapes.menu,
        title = { Text(title) },
        text = { Text(body) },
        confirmButton = {
            TextButton(onClick = onConfirm) {
                Text(confirm, color = if (danger) colors.danger else colors.accent)
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text(stringResource(R.string.action_cancel), color = colors.textMuted)
            }
        },
    )
}

/** "Delete thread permanently?" before an archived thread goes for good. */
@Composable
fun DeleteArchivedDialog(onConfirm: () -> Unit, onDismiss: () -> Unit) {
    ConfirmDialog(
        title = stringResource(R.string.delete_archived_title),
        body = stringResource(R.string.delete_archived_body),
        confirm = stringResource(R.string.action_delete),
        danger = true,
        onConfirm = onConfirm,
        onDismiss = onDismiss,
    )
}

/** The question row of [LiveThreadActionsSheet]: dismiss the question, or show a [dismissed] one again. */
class QuestionAction(val dismissed: Boolean, val onClick: () -> Unit)

/**
 * A live thread's actions (long-press on its row, or its header's menu): its
 * [question]'s, when it asked one, then Archive.
 */
@Composable
fun LiveThreadActionsSheet(title: String, onArchive: () -> Unit, onDismiss: () -> Unit, question: QuestionAction? = null) {
    HalSheet(onDismiss, pinned = { SheetHeading(title) }) {
        question?.let { q ->
            SheetRow(
                title = stringResource(if (q.dismissed) R.string.action_mark_asked else R.string.action_dismiss_question),
                selected = false,
                icon = { tint ->
                    Icon(
                        if (q.dismissed) Icons.AutoMirrored.Outlined.LiveHelp else Icons.Outlined.Close,
                        null,
                        tint = tint,
                        modifier = Modifier.size(18.dp),
                    )
                },
                onClick = q.onClick,
            )
        }
        SheetRow(
            title = stringResource(R.string.action_archive_thread),
            selected = false,
            icon = { tint -> Icon(Icons.Outlined.Archive, null, tint = tint, modifier = Modifier.size(18.dp)) },
            onClick = onArchive,
        )
    }
}

/** An archived thread's actions in the list: Restore and Delete. */
@Composable
fun ArchivedThreadActionsSheet(title: String, onRestore: () -> Unit, onDelete: () -> Unit, onDismiss: () -> Unit) {
    HalSheet(onDismiss, pinned = { SheetHeading(title) }) {
        SheetRow(
            title = stringResource(R.string.action_restore),
            selected = false,
            icon = { tint -> Icon(Icons.Outlined.Unarchive, null, tint = tint, modifier = Modifier.size(18.dp)) },
            onClick = onRestore,
        )
        SheetRow(
            title = stringResource(R.string.action_delete),
            selected = false,
            icon = { tint -> Icon(Icons.Outlined.DeleteOutline, null, tint = tint, modifier = Modifier.size(18.dp)) },
            onClick = onDelete,
            danger = true,
        )
    }
}
