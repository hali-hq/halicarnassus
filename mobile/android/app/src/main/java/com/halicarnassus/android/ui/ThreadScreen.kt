package com.halicarnassus.android.ui

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleIn
import androidx.compose.animation.scaleOut
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.scrollBy
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsFocusedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.clearText
import androidx.compose.foundation.text.input.setTextAndPlaceCursorAtEnd
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.HelpOutline
import androidx.compose.material.icons.automirrored.outlined.ViewSidebar
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material.icons.outlined.AddPhotoAlternate
import androidx.compose.material.icons.outlined.MoreVert
import androidx.compose.material.icons.outlined.Schedule
import androidx.compose.material.icons.outlined.Shield
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SmallFloatingActionButton
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.input.nestedscroll.NestedScrollConnection
import androidx.compose.ui.input.nestedscroll.NestedScrollSource
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.input.KeyboardCapitalization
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
import com.halicarnassus.android.data.ArchiveAttempt
import com.halicarnassus.android.data.Machine
import com.halicarnassus.android.data.PendingSend
import com.halicarnassus.android.data.ReturnedDraft
import com.halicarnassus.android.data.draftKey
import com.halicarnassus.android.data.isHeldUnsent
import com.halicarnassus.core.AnswerInfo
import com.halicarnassus.core.ClientException
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.ItemBody
import com.halicarnassus.core.ItemView
import com.halicarnassus.core.ModelInfo
import com.halicarnassus.core.OutgoingMessage
import com.halicarnassus.core.OutgoingState
import com.halicarnassus.core.ThreadInfo
import kotlin.math.abs
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.launch

/** One open thread: follows its transcript for as long as the screen is on the back stack. */
class ThreadViewModel(
    private val machine: Machine,
    val thread: String,
    private val drafts: DraftStore,
) : ViewModel(), TranscriptActions {
    override var failures by mutableIntStateOf(0)
        private set
    val transcript = machine.openThread(thread)
    val draft = TextFieldState()
    /** User fold overrides keyed by each tool group's first item id. */
    val foldedGroups = mutableStateMapOf<Long, Boolean>()
    /** Where the thread's pictures open; read when it opens, so always the transcript's latest. */
    val gallery = GalleryState { threadImages(transcript.itemsSnapshot()) }
    /** Mounted plugin code blocks (`mermaid`, `vega-lite`, …) and their full-screen viewer. */
    val fences = FenceHost(machine)
    private val _errors = Channel<String>(Channel.BUFFERED)

    fun toggleGroup(firstItemId: Long, currentlyFolded: Boolean) {
        foldedGroups[firstItemId] = !currentlyFolded
    }
    val errors = _errors.receiveAsFlow()
    val attachments = Attachments(machine, viewModelScope) { _errors.trySend(it) }

    /** Where the transcript stood when the user tapped Stop: the turn end after it is theirs. */
    private var stoppedAt by mutableStateOf<Long?>(null)

    fun send() {
        val text = draft.text.toString().trim()
        if ((text.isEmpty() && attachments.items.isEmpty()) || attachments.uploading) return
        val photos = attachments.take()
        draft.clearText()
        // Gone from the store now: a send that fails comes back through [restore].
        drafts.clearThreadDraft(machine.hostId, thread)
        warning = null
        // The Machine owns it from here: it waits for the connection, and comes
        // back as this thread's draft if it doesn't go, screen open or not.
        // Mid-turn it steers: the composer has no Queue toggle.
        machine.send(thread, text, photos.mapNotNull { it.ref }, queue = false)
    }

    /** Shown above the composer: a returned draft may have been sent after all. */
    var warning by mutableStateOf<String?>(null)

    private fun restore(returned: ReturnedDraft) {
        val now = draft.text.toString()
        // Already there (kept as the saved draft): don't say it twice.
        val text = mergeReturned(now, returned.text)
        if (text != now) draft.setTextAndPlaceCursorAtEnd(text)
        if (returned.warning != null) warning = returned.warning
        saveDraft()
    }

    internal fun saveDraft() = drafts.setThreadDraft(machine.hostId, thread, draft.text.toString())

    init {
        drafts.threadDraft(machine.hostId, thread)?.let { draft.setTextAndPlaceCursorAtEnd(it) }
        machine.takeDraft(draftKey(thread))?.let(::restore)
        viewModelScope.launch {
            machine.draftReturned.collect { key ->
                if (key != draftKey(thread)) return@collect
                machine.takeDraft(key)?.let(::restore)
            }
        }
        // Typing saves the draft a moment after the last keystroke; closing saves it at once.
        viewModelScope.launch {
            snapshotFlow { draft.text.toString() }.collectLatest {
                delay(DRAFT_SAVE_MS)
                saveDraft()
            }
        }
    }

    fun stop() {
        val at = transcript.earlier + transcript.itemCount
        call {
            machine.stop(thread)
            // Only a Stop the Mac took: a failed one says nothing about the turn's end.
            stoppedAt = at
        }
    }

    fun unqueue(id: Long) = call { machine.unqueue(thread, id) }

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
        return transcript.noneItem {
            it.ix in from until item.ix && it.body is ItemBody.TurnEnd
        }
    }

    fun loadEarlier() = machine.loadEarlier(thread)

    /** Which of the composer's sheets is open. Kept here, so it survives rotation. */
    var sheet by mutableStateOf<ComposerSheet?>(null)
        private set

    /** Open the model sheet and read the Mac's models for the thread's folder (again). */
    fun openModelSheet(cwd: String) {
        modelError = null
        sheet = ComposerSheet.Model
        loadModels(cwd)
    }

    fun openContextSheet() {
        sheet = ComposerSheet.Context
    }

    /** Close either sheet; an error it showed goes with it. */
    fun closeSheet() {
        sheet = null
        modelError = null
        handover = null
        handingOver = false
        sheetSeq++
    }

    /** The Mac's models for the thread's folder, once read for the model sheet. */
    var models by mutableStateOf<List<ModelInfo>?>(null)
        private set

    /** Why the models couldn't be read, or a switch the Mac refused: shown in the sheet. */
    var modelError by mutableStateOf<String?>(null)
        private set

    private var loadingModels: Job? = null

    fun loadModels(cwd: String) {
        if (loadingModels?.isActive == true) return
        modelError = null
        loadingModels = viewModelScope.launch {
            try {
                models = machine.models(cwd)
            } catch (e: ClientException) {
                modelError = e.message.orEmpty()
            }
        }
    }

    /**
     * The model sheet's choice: another provider's model on a started thread asks
     * first ([handover]); anything else switches at once. `effort`: the thread's,
     * when the new model takes it.
     */
    fun chooseModel(current: ThreadInfo, model: ModelInfo, effort: String?) {
        if (asksFirst(current, model)) {
            sheetSeq++
            modelError = null
            handover = Handover(model, effort, accountChange(current, model))
        } else {
            sheetCall { machine.setModel(thread, model.value, effort, account = accountChange(current, model)) }
        }
    }

    /** The handover the model sheet asks about, in place of its list. */
    var handover by mutableStateOf<Handover?>(null)
        private set

    /** The confirmed handover is with the Mac: its button waits. */
    var handingOver by mutableStateOf(false)
        private set

    /** Hand over as asked; done, the sheet shows the list again, now on the new model. */
    fun confirmHandover() {
        val ask = handover ?: return
        if (handingOver) return
        handingOver = true
        sheetCall(onDone = { handingOver = false }) {
            machine.setModel(thread, ask.model.value, ask.effort, handover = true, account = ask.account)
            if (handover === ask) handover = null
        }
    }

    /**
     * Keep the question true to the thread: drop it once the choice no longer hands
     * over (handed over elsewhere, say).
     */
    fun threadChanged(current: ThreadInfo) {
        val ask = handover ?: return
        if (handingOver) return
        if (!asksFirst(current, ask.model)) cancelHandover()
    }

    /** Back to the list without handing over (Cancel, or system back). */
    fun cancelHandover() {
        handover = null
        handingOver = false
        modelError = null
        sheetSeq++
    }

    fun setEffort(effort: String) = sheetCall { machine.setEffort(thread, effort) }

    /** Counts the sheet's changes: only the latest one's outcome shows. */
    private var sheetSeq = 0

    /**
     * A change from the model sheet: its refusal shows there, where the user is looking,
     * unless a later change (or closing the sheet) came since.
     */
    private fun sheetCall(onDone: () -> Unit = {}, action: suspend () -> Unit) {
        val seq = ++sheetSeq
        modelError = null
        viewModelScope.launch {
            try {
                action()
            } catch (e: ClientException) {
                failures++
                if (seq == sheetSeq) modelError = e.message.orEmpty()
            } finally {
                if (seq == sheetSeq) onDone()
            }
        }
    }

    override fun answerPermission(item: Long, allow: Boolean, remember: Boolean) =
        call { machine.answerPermission(thread, item, allow, remember) }

    override fun answerQuestion(item: Long, answers: List<AnswerInfo>) =
        call { machine.answerQuestion(thread, item, answers) }

    /** Why a folder-gone notice's choice didn't go through, by notice. */
    private val folderErrors = mutableStateMapOf<Long, FolderError>()

    override fun folderError(item: Long): FolderError? = folderErrors[item]

    override fun moveToFolder(item: Long, folder: String?) {
        // No folder: its own, which makes the worktree again.
        val to = folder ?: machine.threads.value[thread]?.cwd
        if (to == null) {
            // Not listed (any more): say so, and the buttons come back.
            failures++
            folderErrors[item] = FolderError.Unlisted
            return
        }
        folderErrors.remove(item)
        viewModelScope.launch {
            try {
                machine.moveThreadToFolder(thread, to)
            } catch (e: ClientException) {
                failures++
                folderErrors[item] = FolderError.Refused(e.message.orEmpty())
            }
        }
    }

    /** Answer secret request `id` (`value` null: decline); `done` gets the error, if any. */
    fun answerSecret(id: String, value: String?, done: (String?) -> Unit) {
        viewModelScope.launch {
            try {
                machine.answerSecret(thread, id, value)
                done(null)
            } catch (e: ClientException) {
                failures++
                done(e.message.orEmpty())
            }
        }
    }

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

    override fun onCleared() {
        saveDraft()
        fences.dispose()
        machine.closeThread(thread)
    }
}

/** How long after the last keystroke a draft is saved. */
internal const val DRAFT_SAVE_MS = 1500L

enum class ComposerSheet { Model, Context }

/**
 * A handover the model sheet asks about: to `model`'s provider, at `effort`, or (with
 * `account`) a move to another Claude account.
 */
data class Handover(val model: ModelInfo, val effort: String?, val account: String? = null)

/** Narrow slice of `machine.threads` that [ThreadScreen] actually renders. */
internal data class ThreadSlice(
    val thread: ThreadInfo?,
    val subthreads: SubthreadCounts,
    val parentExists: Boolean,
    val parentTitle: String?,
)

/** Extracts only [threadId], its subthread counts, and its parent header metadata. */
internal fun threadSliceFor(threads: Map<String, ThreadInfo>, threadId: String): ThreadSlice {
    val thread = threads[threadId]
    val parentId = parentThreadId(thread)
    val parent = parentId?.let { threads[it] }
    return ThreadSlice(
        thread = thread,
        subthreads = subthreadCounts(threads, threadId),
        parentExists = parent != null,
        parentTitle = parent?.title,
    )
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ThreadScreen(
    machine: Machine,
    threadId: String,
    /** Back to the project's hub (or toggle the docked hub on wide screens). */
    onBack: () -> Unit,
    /** Docked left Project Hub is available on wide screens (top-left becomes a sidebar toggle). */
    dockedHub: Boolean = false,
    /** Whether the docked left Project Hub is currently open. */
    hubOpen: Boolean = false,
    /** The conversation is what shows (the drawer isn't over it): say here what the Mac reports. */
    showNotices: Boolean = true,
    /** Whether the current project has opted-in phone panels to show. */
    panelsAvailable: Boolean = false,
    /** Whether the Panels pane is currently open. */
    panelsOpen: Boolean = false,
    /** Toggle the right-hand Panels pane. */
    onTogglePanels: (() -> Unit)? = null,
    /** Open another thread of this Mac (the header's parent link). */
    onOpenThread: ((String) -> Unit)? = null,
    /** Open the Panels pane on the Subthreads tab, when this thread has one. */
    onOpenSubthreads: (() -> Unit)? = null,
    /** The thread went to the archive from its menu (or was dropped, being empty): leave it. */
    onArchived: (() -> Unit)? = null,
) {
    val colors = HalTheme.colors
    // One Mac's thread ids say nothing about another's, and a Mac paired
    // again is a new Machine.
    val drafts = (LocalContext.current.applicationContext as HalApp).drafts
    val vm = viewModel(key = "${machine.hostId}:${machine.instanceId}:$threadId") { ThreadViewModel(machine, threadId, drafts) }
    LifecycleEventEffect(Lifecycle.Event.ON_STOP) { vm.saveDraft() }
    val initialSlice = remember(machine, threadId) { threadSliceFor(machine.threads.value, threadId) }
    val threadSlice by remember(machine, threadId) {
        machine.threads.map { threadSliceFor(it, threadId) }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = initialSlice)
    val connection by machine.connection.collectAsStateWithLifecycle()
    val pending by machine.pending.collectAsStateWithLifecycle()
    val heldOps by machine.heldOps.collectAsStateWithLifecycle()
    val thread = threadSlice.thread
    val running = thread?.running == true
    val parentId = parentThreadId(thread)
    val subthreads = threadSlice.subthreads
    val threadPending = remember(pending, threadId) { pending.filter { it.thread == threadId } }
    val transcript = vm.transcript
    val snackbar = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()
    LaunchedEffect(vm) { vm.errors.collect { snackbar.showSnackbar(it) } }
    // Said once as it opens ("Thread restored", from its archived preview).
    LaunchedEffect(vm) { machine.takeThreadNote(threadId)?.let { snackbar.showSnackbar(it) } }
    FullOutputHost(vm.transcript)
    // Every thumbnail and image link opens the viewer among all the
    // thread's pictures, as on the Mac.
    GalleryViewer(vm.gallery)
    FenceVectorViewer(vm.fences)
    val supportsArchive by machine.supportsArchive.collectAsStateWithLifecycle()
    var showActions by rememberSaveable { mutableStateOf(false) }
    val archiver = rememberArchiveController(machine) { _, result ->
        when (result) {
            is ArchiveAttempt.Failed -> scope.launch { snackbar.showSnackbar(result.message) }
            // The hub, under it, offers Undo.
            else -> onArchived?.invoke()
        }
    }
    if (showActions && supportsArchive && onArchived != null) {
        LiveThreadActionsSheet(
            title = thread?.title ?: stringResource(R.string.untitled_thread),
            onArchive = {
                showActions = false
                archiver.archive(threadId)
            },
            onDismiss = { showActions = false },
            question = rememberQuestionAction(machine.hostId, thread) { showActions = false },
        )
    }
    LaunchedEffect(machine, showNotices) {
        if (showNotices) machine.notices.collect { snackbar.showSnackbar(it) }
    }

    val listState = rememberLazyListState()
    val density = LocalDensity.current
    // The floating composer's height (with the keyboard or navigation bar under it).
    var composerHeight by remember { mutableStateOf(0.dp) }
    val view = LocalView.current
    val focusManager = LocalFocusManager.current
    val keyboard = LocalSoftwareKeyboardController.current
    // The question whose reply was scrolled into view, and whether to follow
    // new items still (until the user scrolls): answering it goes on below.
    var revealed by remember { mutableStateOf<Long?>(null) }
    var following by remember { mutableStateOf(false) }
    // Dismiss the keyboard naturally when dragging the transcript to read.
    val dismissKeyboardOnDrag = remember(focusManager, keyboard) {
        object : NestedScrollConnection {
            override fun onPreScroll(available: Offset, source: NestedScrollSource): Offset {
                if (source == NestedScrollSource.UserInput && abs(available.y) > 4f) {
                    following = false
                    focusManager.clearFocus()
                    keyboard?.hide()
                }
                return Offset.Zero
            }
        }
    }
    // The list is upside down: index 0 is the newest row, at the bottom.
    val atBottom by remember { derivedStateOf { listState.firstVisibleItemIndex <= 1 } }
    val rows by remember(transcript, vm) {
        derivedStateOf {
            transcript.structureVersion
            transcriptRows(transcript.itemsSnapshot(), vm.foldedGroups)
        }
    }
    // Follow new items while at the bottom. Read in a flow, not here, so a
    // streaming reply doesn't recompose the whole screen.
    // A question card can be taller than the screen: when one comes in, show
    // the top of the reply above it, which the question is about (#593). A
    // call's questions come in after the call does, so that's a change too.
    LaunchedEffect(transcript) {
        snapshotFlow { transcript.latestQuestionKey }.collect {
            if (!atBottom && !following) return@collect
            val items = transcript.itemsSnapshot()
            val currentRows = rows
            val question = pendingQuestionReply(items, currentRows)
            when (follow(atBottom, following, revealed, question)) {
                Follow.Stay -> Unit
                Follow.End -> {
                    listState.scrollToItem(0)
                    following = false
                }
                Follow.Reveal -> if (question != null) {
                    listState.scrollToItem(0)
                    revealed = question.question
                    // Row r is list index rows.size - r: "working" is index 0.
                    listState.revealTop(currentRows.size - question.replyRow)
                    following = true
                }
            }
        }
    }
    // The list's bottom padding is the composer's height, measured after the list
    // (again after a theme or text size change): while the reply above a question
    // is held in view, keep its top there.
    LaunchedEffect(composerHeight) {
        if (!following || revealed == null) return@LaunchedEffect
        val items = transcript.itemsSnapshot()
        val currentRows = rows
        val question = pendingQuestionReply(items, currentRows) ?: return@LaunchedEffect
        if (question.question == revealed) listState.revealTop(currentRows.size - question.replyRow)
    }
    val empty by remember(transcript) { derivedStateOf { transcript.slots.isEmpty() } }

    val pickPhotos = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia(MAX_PHOTOS)) {
        vm.attachments.add(it)
    }

    // A breakdown with nothing to break down (a new session hasn't reported) closes,
    // rather than popping up again once it does.
    val hasContext = thread?.context != null
    LaunchedEffect(hasContext) {
        if (!hasContext && vm.sheet == ComposerSheet.Context) vm.closeSheet()
    }
    if (thread != null) {
        if (vm.handover != null) LaunchedEffect(thread, vm.handover) { vm.threadChanged(thread) }
        when (vm.sheet) {
            ComposerSheet.Model -> ModelSheet(
                thread = thread,
                models = vm.models,
                error = vm.modelError,
                onRetry = { vm.loadModels(thread.cwd) },
                onModel = { m ->
                    // Keep the effort if the new model takes it; the Mac picks otherwise.
                    vm.chooseModel(thread, m, thread.effort?.takeIf { it in m.effortLevels })
                },
                handover = vm.handover,
                handingOver = vm.handingOver,
                onHandover = vm::confirmHandover,
                onCancelHandover = vm::cancelHandover,
                onEffort = vm::setEffort,
                onDismiss = vm::closeSheet,
            )
            // Gone (a new session not reported yet): nothing to show, so no sheet.
            ComposerSheet.Context -> thread.context?.let { ContextSheet(it, onDismiss = vm::closeSheet) }
            null -> {}
        }
    }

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
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                                ) {
                                    Text(
                                        thread?.title ?: stringResource(R.string.untitled_thread),
                                        style = MaterialTheme.typography.titleLarge,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                        modifier = Modifier.weight(1f, fill = false),
                                    )
                                    if (thread?.background == true) {
                                        BackgroundThreadIcon(size = 15.dp)
                                    }
                                }
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(5.dp),
                                ) {
                                    if (parentId != null) {
                                        val open = if (threadSlice.parentExists) onOpenThread?.let { openThread -> { openThread(parentId) } } else onOpenSubthreads
                                        if (open != null) {
                                            ParentLink(
                                                title = if (threadSlice.parentExists) threadSlice.parentTitle.orEmpty() else null,
                                                modifier = Modifier.weight(1f, fill = false),
                                                onClick = open,
                                            )
                                            Text("·", style = MaterialTheme.typography.labelMedium, color = colors.textFaint)
                                        }
                                    }
                                    thread?.branch?.let { branch ->
                                        WorktreeBranch(
                                            branch,
                                            thread.worktreeStatus,
                                            style = MaterialTheme.typography.labelMedium.copy(fontFamily = CodeFont),
                                            // Nothing above merges the header, so the icon and
                                            // name are one TalkBack stop of their own.
                                            modifier = Modifier
                                                .weight(1f, fill = false)
                                                .semantics(mergeDescendants = true) {},
                                        )
                                        Text(
                                            "·",
                                            style = MaterialTheme.typography.labelMedium,
                                            color = colors.textFaint,
                                            modifier = Modifier.clearAndSetSemantics {},
                                        )
                                    }
                                    // An idle thread says what its subthreads are doing, as the Mac's header does.
                                    val idle = !running && thread?.needsInput != true
                                    val (status, statusColor) = when {
                                        running -> stringResource(R.string.thread_running) to colors.accent
                                        idle && subthreads.needsInput > 0 ->
                                            stringResource(R.string.hub_subthread_waiting) to colors.warning
                                        idle && subthreads.working > 0 -> pluralStringResource(
                                            R.plurals.hub_subthreads_working,
                                            subthreads.working,
                                            subthreads.working,
                                        ) to colors.info
                                        else -> stringResource(R.string.thread_idle) to colors.textFaint
                                    }
                                    when {
                                        !idle -> {}
                                        subthreads.needsInput > 0 -> Icon(
                                            if (subthreads.hasQuestion) Icons.AutoMirrored.Outlined.HelpOutline else Icons.Outlined.Shield,
                                            contentDescription = null,
                                            tint = colors.warning,
                                            modifier = Modifier.size(12.dp),
                                        )
                                        subthreads.working > 0 -> NestedRingIcon(colors.info, size = 12.dp)
                                    }
                                    // Weighted above the branch, so neither is squeezed to nothing.
                                    Text(
                                        status,
                                        style = MaterialTheme.typography.labelMedium,
                                        color = statusColor,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                        modifier = Modifier.weight(1.5f, fill = false),
                                    )
                                }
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
                            if (subthreads.live > 0 && onOpenSubthreads != null) {
                                SubthreadsPill(machine, subthreads, onClick = onOpenSubthreads)
                            }
                            if (onTogglePanels != null) {
                                IconButton(
                                    onClick = {
                                        HalHaptics.click(view)
                                        onTogglePanels()
                                    },
                                ) {
                                    Box(contentAlignment = Alignment.Center) {
                                        Icon(
                                            Icons.AutoMirrored.Outlined.ViewSidebar,
                                            contentDescription = stringResource(
                                                if (panelsOpen) R.string.action_close_panels else R.string.action_open_panels,
                                            ),
                                            tint = if (panelsOpen) colors.accent else colors.textMuted,
                                        )
                                        if (panelsAvailable && !panelsOpen) {
                                            Box(
                                                Modifier
                                                    .align(Alignment.TopEnd)
                                                    .offset(x = 3.dp, y = (-3).dp)
                                                    .size(9.dp)
                                                    .clip(HalTheme.shapes.pill)
                                                    .background(colors.sidebarBg)
                                                    .padding(1.5.dp)
                                                    .clip(HalTheme.shapes.pill)
                                                    .background(colors.accent),
                                            )
                                        }
                                    }
                                }
                            }
                            if (supportsArchive && onArchived != null && thread != null) {
                                IconButton(
                                    onClick = {
                                        HalHaptics.click(view)
                                        showActions = true
                                    },
                                    enabled = threadId !in archiver.working,
                                ) {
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
            contentWindowInsets = WindowInsets(0),
        ) { padding ->
            Box(Modifier.fillMaxSize().padding(padding)) {
                // The composer floats over the transcript, which scrolls behind it.
                val clearComposer = Modifier.padding(bottom = composerHeight)
                val overlayOpen = vm.gallery.open || vm.fences.expanded != null || transcript.fullOutput != null
                CompositionLocalProvider(
                    LocalSurfaceVisible provides (LocalSurfaceVisible.current && !overlayOpen),
                ) {
                    Box(Modifier.fillMaxSize()) {
                        Column(Modifier.fillMaxSize()) {
                            when {
                                transcript.error != null && empty ->
                                    EmptyState(
                                        stringResource(R.string.thread_cant_open),
                                        modifier = clearComposer,
                                        body = transcript.error,
                                    )
                                !transcript.loaded -> Box(Modifier.fillMaxSize().then(clearComposer), contentAlignment = Alignment.Center) {
                                    PulsingDot(size = 10.dp)
                                }
                                empty -> EmptyState(stringResource(R.string.thread_empty), modifier = clearComposer)
                                else -> {
                                    val lastTurnEnd = transcript.lastTurnEndIndex
                                    CompositionLocalProvider(
                                        LocalGallery provides vm.gallery,
                                        LocalFenceHost provides vm.fences,
                                    ) {
                                        LazyColumn(
                                            state = listState,
                                            reverseLayout = true,
                                            contentPadding = PaddingValues(top = 8.dp, bottom = composerHeight + 8.dp),
                                            modifier = Modifier
                                                .fillMaxSize()
                                                .nestedScroll(dismissKeyboardOnDrag),
                                        ) {
                                            item(key = "working", contentType = "working") {
                                                if (running) Working()
                                            }
                                            items(
                                                count = rows.size,
                                                key = { offset ->
                                                    when (val row = rows[rows.size - 1 - offset]) {
                                                        is TranscriptRow.Item -> transcript.itemAt(row.index).id
                                                        is TranscriptRow.Header -> "group:${transcript.itemAt(row.group.items.first).id}"
                                                    }
                                                },
                                                contentType = { offset ->
                                                    when (val row = rows[rows.size - 1 - offset]) {
                                                        is TranscriptRow.Item -> contentType(transcript.itemAt(row.index))
                                                        is TranscriptRow.Header -> CONTENT_TYPE_GROUP_HEADER
                                                    }
                                                },
                                            ) { offset ->
                                                when (val row = rows[rows.size - 1 - offset]) {
                                                    is TranscriptRow.Item -> {
                                                        val slot = transcript.slots[row.index]
                                                        TranscriptItem(
                                                            item = slot.item,
                                                            actions = vm,
                                                            inRunningTurn = running && row.index > lastTurnEnd,
                                                        )
                                                    }
                                                    is TranscriptRow.Header -> {
                                                        val firstId = transcript.itemAt(row.group.items.first).id
                                                        val lastTool = (transcript.slots[row.group.lastCall].item.body as? ItemBody.Tool)?.tool
                                                        ToolGroupHeader(
                                                            group = row.group,
                                                            lastTool = lastTool,
                                                            folded = row.folded,
                                                            inRunningTurn = running && row.group.items.first > lastTurnEnd,
                                                            onToggle = { vm.toggleGroup(firstId, row.folded) },
                                                            images = row.images,
                                                        )
                                                    }
                                                }
                                            }
                                            if (transcript.earlier > 0) {
                                                item(key = "earlier", contentType = "earlier") {
                                                    // Shown means scrolled up to it: read further back.
                                                    LaunchedEffect(transcript.earlier) { vm.loadEarlier() }
                                                    Box(Modifier.fillMaxWidth().padding(16.dp), contentAlignment = Alignment.Center) {
                                                        if (transcript.loadingEarlier) {
                                                            PulsingDot(size = 8.dp)
                                                        } else {
                                                            // Static cue that older history exists, at 0 frames/sec.
                                                            Box(
                                                                Modifier
                                                                    .size(8.dp)
                                                                    .clip(HalTheme.shapes.pill)
                                                                    .background(colors.accent.copy(alpha = 0.4f)),
                                                            )
                                                        }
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
                // Lines peeking out under the composer fade out at the screen's edge.
                BottomFade(Modifier.align(Alignment.BottomCenter))
                Composer(
                    modifier = Modifier
                        .align(Alignment.BottomCenter)
                        .onSizeChanged {
                            val h = with(density) { it.height.toDp() }
                            if (h != composerHeight) composerHeight = h
                        },
                    draft = vm.draft,
                    attachments = vm.attachments,
                    running = running,
                    onAttach = {
                        pickPhotos.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly))
                    },
                    onSend = {
                        HalHaptics.confirm(view)
                        vm.send()
                    },
                    onStop = {
                        HalHaptics.reject(view)
                        vm.stop()
                    },
                    pending = threadPending,
                    heldOps = heldOps,
                    offline = connection !is ConnectionState.Connected,
                    onCancel = machine::cancel,
                    onUnqueue = { id ->
                        HalHaptics.click(view)
                        vm.unqueue(id)
                    },
                    warning = vm.warning,
                    thread = thread,
                    onModel = {
                        HalHaptics.click(view)
                        thread?.let { vm.openModelSheet(it.cwd) }
                    },
                    onContext = {
                        HalHaptics.click(view)
                        vm.openContextSheet()
                    },
                    above = thread?.secretRequests?.takeIf { it.isNotEmpty() }?.let { requests ->
                        {
                            requests.forEach { request ->
                                key(request.id) { SecretCard(request, onAnswer = vm::answerSecret) }
                            }
                        }
                    },
                )
                HalSnackbarHost(
                    snackbar,
                    Modifier.align(Alignment.BottomCenter).padding(bottom = composerHeight),
                )
                AnimatedVisibility(
                    visible = !atBottom && !empty,
                    enter = scaleIn() + fadeIn(),
                    exit = scaleOut() + fadeOut(),
                    modifier = Modifier
                        .align(Alignment.BottomEnd)
                        .padding(end = 16.dp, bottom = composerHeight + 12.dp),
                ) {
                    SmallFloatingActionButton(
                        onClick = {
                            HalHaptics.click(view)
                            scope.launch { listState.animateScrollToItem(0) }
                        },
                        shape = HalTheme.shapes.pill,
                        containerColor = colors.menuBg,
                        contentColor = colors.text,
                        modifier = Modifier.border(1.dp, colors.borderStrong, HalTheme.shapes.pill),
                    ) {
                        Icon(Icons.Filled.KeyboardArrowDown, stringResource(R.string.action_scroll_to_end))
                    }
                }
            }
        }
    }
}

private const val MAX_PHOTOS = 6

/** How many steps [revealTop] takes at most to bring a row into view. */
private const val MAX_REVEAL_STEPS = 20

/**
 * Scroll up just enough that the top of the row at list [index] shows, or not at all when it
 * does. The list is upside down, so scrolling forward goes up. A row taller than the screen
 * shows its top.
 */
private suspend fun LazyListState.revealTop(index: Int) {
    snapshotFlow { layoutInfo.totalItemsCount }.first { it > index }
    repeat(MAX_REVEAL_STEPS) {
        val info = layoutInfo.visibleItemsInfo.firstOrNull { it.index == index }
        if (info == null) {
            scrollBy(layoutInfo.viewportSize.height / 2f)
            return@repeat
        }
        val above = info.offset + info.size - layoutInfo.viewportEndOffset
        if (above > 0) scrollBy(above.toFloat())
        return
    }
}

@Composable
private fun Working() {
    val colors = HalTheme.colors
    Row(
        Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        PulsingDot(color = colors.accent, size = 9.dp)
        Spacer(Modifier.width(10.dp))
        Text(
            stringResource(R.string.thread_working),
            style = MaterialTheme.typography.labelLarge,
            color = colors.textMuted,
        )
    }
}

/**
 * Inset bordered composer card matching desktop `plugins/composer`: text above, then
 * one quiet toolbar with attach, the model (and effort) to switch, the context ring,
 * a neutral circular Stop while running, and the sand circular arrow-up Send.
 */
@Composable
private fun Composer(
    draft: TextFieldState,
    attachments: Attachments,
    running: Boolean,
    onAttach: () -> Unit,
    onSend: () -> Unit,
    onStop: () -> Unit,
    pending: List<PendingSend>,
    heldOps: Map<String, Boolean>,
    offline: Boolean,
    onCancel: (PendingSend) -> Unit,
    onUnqueue: (Long) -> Unit,
    warning: String?,
    thread: ThreadInfo?,
    onModel: () -> Unit,
    onContext: () -> Unit,
    modifier: Modifier = Modifier,
    /** Cards above the composer's own (secret requests): they scroll when there's no room. */
    above: (@Composable () -> Unit)? = null,
) {
    val colors = HalTheme.colors
    val interactionSource = remember { MutableInteractionSource() }
    val focused by interactionSource.collectIsFocusedAsState()
    val canSendState = remember(draft, attachments) {
        derivedStateOf { (draft.text.isNotBlank() || attachments.items.isNotEmpty()) && !attachments.uploading }
    }
    val draftEmptyState = remember(draft) { derivedStateOf { draft.text.isEmpty() } }
    val outbox = thread?.outbox.orEmpty()
    val waiting = if (offline) pending else emptyList()
    val cardShape = HalTheme.shapes.composer
    Column(
        modifier
            .fillMaxWidth()
            .navigationBarsPadding()
            .imePadding()
            .padding(start = 14.dp, end = 14.dp, bottom = 10.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        if (above != null) {
            Column(
                Modifier.weight(1f, fill = false).verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) { above() }
        }
        // What's on its way (and any warning), in a floating card of its own above the composer.
        if (warning != null || outbox.isNotEmpty() || waiting.isNotEmpty()) {
            val shape = HalTheme.shapes.menu
            Column(
                Modifier
                    .fillMaxWidth()
                    .shadow(elevation = 6.dp, shape = shape)
                    .clip(shape)
                    .background(colors.menuBg)
                    .border(1.dp, colors.borderStrong, shape)
                    .padding(horizontal = 10.dp, vertical = 8.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                warning?.let {
                    Text(
                        it,
                        style = MaterialTheme.typography.bodySmall,
                        color = colors.danger,
                        modifier = Modifier.padding(horizontal = 4.dp),
                    )
                }
                // Messages waiting in the Mac's outbox (steered mid-turn or queued for after).
                outbox.forEach { item ->
                    OutboxRow(
                        item = item,
                        running = running,
                        onCancel = if (item.state == OutgoingState.QUEUED) ({ onUnqueue(item.id) }) else null,
                    )
                }
                // Held locally or waiting for an acknowledgement after a drop.
                waiting.forEach { item ->
                    val cancellable = isHeldUnsent(heldOps, item.op)
                    PendingRow(
                        item.text.ifEmpty { "\uD83D\uDCF7" },
                        onCancel = if (cancellable) ({ onCancel(item) }) else null,
                        subtitle = stringResource(
                            if (cancellable) R.string.pending_waiting else R.string.pending_sending,
                        ),
                        icon = if (cancellable) Icons.Outlined.Schedule else Icons.Rounded.ArrowUpward,
                    )
                }
            }
        }
        Surface(
            color = colors.menuBg,
            shape = cardShape,
            border = BorderStroke(1.dp, if (focused) colors.accent.copy(alpha = 0.6f) else colors.borderStrong),
            modifier = Modifier.fillMaxWidth().shadow(elevation = 10.dp, shape = cardShape),
        ) {
            Column(Modifier.padding(top = 12.dp, bottom = 6.dp)) {
                if (attachments.items.isNotEmpty()) {
                    AttachmentRow(
                        attachments.items,
                        attachments::remove,
                        Modifier.padding(start = 16.dp, end = 14.dp, bottom = 8.dp),
                    )
                }
                val placeholder = stringResource(if (running) R.string.composer_steer else R.string.composer_message)
                val composerTextStyle = MaterialTheme.typography.bodyLarge
                BasicTextField(
                    state = draft,
                    interactionSource = interactionSource,
                    lineLimits = TextFieldLineLimits.MultiLine(1, 6),
                    keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
                    textStyle = composerTextStyle.copy(color = colors.text),
                    cursorBrush = SolidColor(colors.accent),
                    decorator = { inner ->
                        Box(
                            Modifier
                                .fillMaxWidth()
                                .heightIn(min = 28.dp)
                                .padding(start = 16.dp, end = 14.dp, bottom = 4.dp),
                            contentAlignment = Alignment.CenterStart,
                        ) {
                            ComposerPlaceholder(draftEmptyState, placeholder, composerTextStyle)
                            inner()
                        }
                    },
                    modifier = Modifier
                        .fillMaxWidth()
                        .semantics { contentDescription = placeholder },
                )
                Row(
                    Modifier
                        .fillMaxWidth()
                        .padding(start = 6.dp, end = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    IconButton(
                        onClick = onAttach,
                        modifier = Modifier.size(40.dp),
                    ) {
                        Icon(
                            Icons.Outlined.AddPhotoAlternate,
                            contentDescription = stringResource(R.string.action_attach_photos),
                            modifier = Modifier.size(20.dp),
                            tint = colors.textMuted,
                        )
                    }
                    // The model takes what's left, starting right after Attach.
                    Box(Modifier.weight(1f), contentAlignment = Alignment.CenterStart) {
                        thread?.let { ModelChip(it, onModel) }
                    }
                    thread?.context?.let { ContextRing(it, onContext) }
                    if (running) {
                        val stopCd = stringResource(R.string.action_stop)
                        Box(
                            Modifier
                                .size(40.dp)
                                .clip(HalTheme.shapes.pill)
                                .clickable(role = Role.Button, onClick = onStop)
                                .semantics { contentDescription = stopCd },
                            contentAlignment = Alignment.Center,
                        ) {
                            Box(
                                Modifier
                                    .size(32.dp)
                                    .clip(HalTheme.shapes.pill)
                                    .background(colors.surfaceHover)
                                    .border(1.dp, colors.borderStrong, HalTheme.shapes.pill),
                                contentAlignment = Alignment.Center,
                            ) {
                                Icon(
                                    Icons.Filled.Stop,
                                    contentDescription = null,
                                    modifier = Modifier.size(16.dp),
                                    tint = colors.text,
                                )
                            }
                        }
                    }
                    ComposerSendButton(canSendState, onSend)
                }
            }
        }
    }
}

@Composable
private fun ComposerPlaceholder(
    draftEmptyState: State<Boolean>,
    placeholder: String,
    style: TextStyle,
) {
    if (draftEmptyState.value) {
        Text(
            placeholder,
            style = style,
            color = HalTheme.colors.textFaint,
        )
    }
}

@Composable
private fun ComposerSendButton(
    canSendState: State<Boolean>,
    onSend: () -> Unit,
) {
    val colors = HalTheme.colors
    val canSend = canSendState.value
    val sendCd = stringResource(R.string.action_send)
    Box(
        Modifier
            .size(40.dp)
            .clip(HalTheme.shapes.pill)
            .clickable(enabled = canSend, role = Role.Button, onClick = onSend)
            .semantics { contentDescription = sendCd },
        contentAlignment = Alignment.Center,
    ) {
        Box(
            Modifier
                .size(32.dp)
                .clip(HalTheme.shapes.pill)
                .background(if (canSend) colors.accent else colors.surfaceHover),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                Icons.Rounded.ArrowUpward,
                contentDescription = null,
                modifier = Modifier.size(18.dp),
                tint = if (canSend) colors.appBg else colors.textFaint,
            )
        }
    }
}

@Composable
private fun OutboxRow(
    item: OutgoingMessage,
    running: Boolean,
    onCancel: (() -> Unit)?,
    modifier: Modifier = Modifier,
) {
    val firstLine = item.text.lineSequence().firstOrNull { it.isNotBlank() }?.trim()
        ?: item.text.lineSequence().firstOrNull().orEmpty().trim()
    val base = firstLine.ifEmpty { "\uD83D\uDCF7" }
    val withSender = item.sender?.takeIf { it.isNotBlank() }
        ?.let { stringResource(R.string.outbox_from, it, base) }
        ?: base
    val preview = if (item.attachments > 0) {
        pluralStringResource(R.plurals.outbox_images, item.attachments, withSender, item.attachments)
    } else {
        withSender
    }
    val queued = item.state == OutgoingState.QUEUED
    PendingRow(
        text = preview,
        onCancel = onCancel,
        modifier = modifier,
        // With no turn running (the provider still starting, say), a queued
        // message waits to be sent, not for a turn.
        subtitle = stringResource(
            when {
                !queued -> R.string.outbox_steering
                running -> R.string.outbox_queued
                else -> R.string.outbox_queued_idle
            },
        ),
        icon = if (queued) Icons.Outlined.Schedule else Icons.Rounded.ArrowUpward,
    )
}
