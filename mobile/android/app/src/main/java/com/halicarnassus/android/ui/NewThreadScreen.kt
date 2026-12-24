package com.halicarnassus.android.ui

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsFocusedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.setTextAndPlaceCursorAtEnd
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.DeleteOutline
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.outlined.AccountTree
import androidx.compose.material.icons.outlined.AddPhotoAlternate
import androidx.compose.material.icons.outlined.Shield
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.painter.Painter
import androidx.compose.ui.graphics.vector.rememberVectorPainter
import androidx.compose.ui.layout.layout
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.LifecycleEventEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import androidx.lifecycle.viewmodel.compose.viewModel
import com.halicarnassus.android.HalApp
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Machine
import com.halicarnassus.android.data.newThreadDraftKey
import com.halicarnassus.core.ClientException
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.ModelInfo
import com.halicarnassus.core.NewThreadOptions
import com.halicarnassus.core.PermissionMode
import com.halicarnassus.core.ProjectInfo
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/**
 * A new thread in `project`, starting with the model, effort, mode and worktree
 * the last one used, or with what draft [draftId] saved. The prompt and those
 * choices are saved as the draft while there's text, so it's listed in the
 * project's threads and survives the app closing.
 */
class NewThreadViewModel(
    private val machine: Machine,
    val project: String,
    private val prefs: NewThreadPrefs,
    private val drafts: DraftStore,
    val draftId: String,
) : ViewModel() {
    private val saved = drafts.newThreadDraft(draftId)
    val prompt = TextFieldState()
    var useWorktree by mutableStateOf(saved?.newWorktree ?: prefs.newWorktree)
        private set
    /**
     * Orchestrate as the user chose it for this thread; `null`: as the project's setting says.
     * While a start is under way: what it was sent with.
     */
    var orchestrate by mutableStateOf(saved?.orchestrate)
        private set
    /** The project's own setting ([orchestrateDefault]); the draft's until the computer says it. */
    var projectOrchestrates by mutableStateOf(saved?.orchestrateDefault)
        private set
    var models by mutableStateOf<List<ModelInfo>?>(null)
        private set
    var model by mutableStateOf<ModelInfo?>(null)
        private set
    /** The model and effort the user last asked for; [model] and [effort] are what's offered of them. */
    private var wantedModel: String? = saved?.model ?: prefs.model
    private var wantedEffort: String? = saved?.effort ?: prefs.effort
    var effort by mutableStateOf<String?>(null)
        private set
    var mode by mutableStateOf(saved?.mode?.let { m -> PermissionMode.entries.firstOrNull { it.name == m } } ?: prefs.mode)
        private set
    var starting by mutableStateOf(false)
        private set
    var sheet by mutableStateOf<NewThreadSheet?>(null)
    /** The prompt took focus once: rotation doesn't take it again (from a sheet or the branch). */
    var initialFocusDone = false
    private val _started = Channel<String>(Channel.BUFFERED)
    /** The started thread's id, for the screen showing then (not the one that tapped Start). */
    val started = _started.receiveAsFlow()
    private val _errors = Channel<String>(Channel.BUFFERED)
    val errors = _errors.receiveAsFlow()
    val attachments = Attachments(machine, viewModelScope) { _errors.trySend(it) }

    /** Why the models couldn't be read (the user can retry, or it retries on reconnect). */
    var modelsError by mutableStateOf<String?>(null)
        private set
    private var loading: Job? = null

    fun loadModels() {
        if (loading?.isActive == true || models != null) return
        modelsError = null
        loading = viewModelScope.launch {
            try {
                val list = machine.models(project)
                models = list
                model = pickModel(list, wantedModel)
                effort = pickEffort(model, wantedEffort)
                mode = modeAllowed(mode, model)
            } catch (e: ClientException) {
                modelsError = e.message.orEmpty()
            }
        }
    }

    fun chooseModel(choice: ModelInfo) {
        model = choice
        wantedModel = choice.value
        effort = pickEffort(choice, wantedEffort)
        // A provider that runs only some modes (Pi: Full access) switches to its first.
        mode = modeAllowed(mode, choice)
        prefs.model = choice.value
        saveDraft()
    }

    fun chooseEffort(level: String) {
        wantedEffort = level
        effort = level
        prefs.effort = level
        saveDraft()
    }

    fun chooseMode(choice: PermissionMode) {
        mode = choice
        prefs.mode = choice
        saveDraft()
    }

    fun chooseWorktree(on: Boolean) {
        useWorktree = on
        prefs.newWorktree = on
        saveDraft()
    }

    /** Kept with this thread's draft only: neither the project's setting nor the next thread's. */
    fun chooseOrchestrate(on: Boolean) {
        orchestrate = on
        saveDraft()
    }

    /** Started: the draft is the thread now, so nothing saves it again. */
    private var startedOk = false

    /** Nothing typed or attached: closing it loses nothing. */
    val isEmpty: Boolean
        get() = prompt.text.isBlank() && attachments.items.isEmpty() && !starting

    /**
     * Something the saved draft can't keep (photos, a start under way): the
     * screen stays open beside the hub rather than closing to the draft.
     */
    val mustStayOpen: Boolean
        get() = attachments.items.isNotEmpty() || starting

    internal fun saveDraft(revive: Boolean = false) {
        if (startedOk || starting) return
        drafts.setNewThreadDraft(
            NewThreadDraft(
                id = draftId,
                hostId = machine.hostId,
                project = project,
                text = prompt.text.toString(),
                model = wantedModel,
                effort = wantedEffort,
                mode = mode.name,
                newWorktree = useWorktree,
                orchestrate = orchestrate,
                orchestrateDefault = projectOrchestrates,
                updatedAt = System.currentTimeMillis(),
            ),
            revive = revive,
        )
    }

    // After every property above: Kotlin runs initializers in order, and
    // loadModels sets them.
    init {
        saved?.let { prompt.setTextAndPlaceCursorAtEnd(it.text) }
        // A start that failed while no screen showed this draft: its prompt, kept with what's here.
        machine.takeDraft(newThreadDraftKey(draftId))?.let { returned ->
            prompt.setTextAndPlaceCursorAtEnd(mergeReturned(prompt.text.toString(), returned.text))
        }
        loadModels()
        viewModelScope.launch {
            machine.projects.collect { projectOrchestrates = orchestrateDefault(it, project, projectOrchestrates) }
        }
        // Typing saves the draft a moment after the last keystroke; closing saves it at once.
        viewModelScope.launch {
            snapshotFlow { prompt.text.toString() }.drop(1).collectLatest {
                delay(DRAFT_SAVE_MS)
                saveDraft()
            }
        }
    }

    override fun onCleared() = saveDraft()

    val canStart: Boolean
        get() = !starting && prompt.text.isNotBlank() && !attachments.uploading

    /** The "No project" group: the Mac makes the chat's folder; never a worktree. */
    val projectless: Boolean = isProjectlessKey(project)

    /** [orchestrated]: Orchestrate is on, by the user or by the project's setting. */
    fun start(isGit: Boolean, orchestrated: Boolean) {
        if (!canStart) return
        val choice = orchestrate
        orchestrate = orchestrateAfter(choice, sent = orchestrated, cancelled = false)
        // Saved as it is now (typing may not have been saved yet), so a start
        // that fails comes back as this draft even if this screen is gone by then.
        saveDraft()
        // What goes, however long it waits and whatever the setting says meanwhile.
        orchestrate = orchestrated
        starting = true
        viewModelScope.launch {
            try {
                // A fast Start while the models are still coming would go without the
                // remembered model and effort: wait for them, while connected (offline,
                // the start waits in the Machine, listed with Cancel).
                if (machine.connection.value is ConnectionState.Connected) {
                    withTimeoutOrNull(MODELS_WAIT_MS) { loading?.join() }
                }
                // What this thread starts with is what the next one will.
                val git = isGit && !projectless
                prefs.saveDefaults(
                    model = model?.value,
                    effort = effort,
                    mode = mode,
                    newWorktree = if (git) useWorktree else null,
                )
                val original = prompt.text.toString()
                val message = draftMessage(original)
                val options = NewThreadOptions(
                    cwd = project,
                    prompt = message.text,
                    images = attachments.refs,
                    worktree = null,
                    newWorktree = git && useWorktree,
                    model = model?.value,
                    account = model?.account?.id,
                    effort = effort,
                    mode = mode,
                    op = "",
                    projectless = projectless,
                    orchestrate = orchestrated,
                )
                // It's a thread now (or held by the Machine): no longer a draft.
                drafts.deleteNewThreadDraft(draftId)
                // The Machine owns it: it waits for the connection, says why it failed
                // (notices), and is listed (with Cancel) in the project's threads if
                // this screen is closed meanwhile.
                val id = machine.newThread(options, draftId, original, message.mentions).await()
                startedOk = true
                _started.send(id)
            } catch (e: ClientException) {
                // The prompt is still in the composer, and it's a draft again (the
                // returned copy revives the same draft, so either way it's listed).
                starting = false
                orchestrate = orchestrateAfter(choice, sent = orchestrated, cancelled = e is ClientException.Cancelled)
                saveDraft(revive = true)
            } finally {
                starting = false
            }
        }
    }

    private companion object {
        const val MODELS_WAIT_MS = 10_000L
    }
}

/** The Orchestrate chip: whether it's on, so the thread starts as the coordinator, and whether it shows. */
internal data class OrchestrateState(val on: Boolean, val shown: Boolean)

/**
 * As the Mac's composer has it: on by the user's [choice], else by the project's setting
 * ([offered]; `null`: that computer can't give the role now). It shows where it can be given, and
 * while it's on, so it can be turned off.
 */
internal fun orchestrateState(choice: Boolean?, offered: Boolean?): OrchestrateState {
    val on = choice ?: offered ?: false
    return OrchestrateState(on, shown = on || offered != null)
}

/**
 * [project]'s own Orchestrate setting, as its computer's [projects] say it; before they come (offline
 * after the app restarted), the [last] one known. `null`: that computer can't give the role.
 */
internal fun orchestrateDefault(projects: List<ProjectInfo>, project: String, last: Boolean?): Boolean? =
    if (projects.isEmpty()) last else projects.firstOrNull { it.path == project }?.orchestrate

/**
 * Orchestrate after a start that didn't go through. On as it was [sent], so the next one asks for the
 * same whatever the setting says by then; off, or taken back by the user, their own [choice] again.
 */
internal fun orchestrateAfter(choice: Boolean?, sent: Boolean, cancelled: Boolean): Boolean? =
    if (sent && !cancelled) true else choice

enum class NewThreadSheet { Model, Mode }

/** [now] with a returned prompt put back: just it when [now] is blank or already the same, else both. */
internal fun mergeReturned(now: String, returned: String): String = when {
    now.isBlank() -> returned
    returned.isBlank() || now.trim() == returned.trim() -> now
    else -> "$returned\n$now"
}

/**
 * A new thread in a project, as the desktop's empty conversation: the project's
 * greeting, then the composer docked at the bottom with the model, effort,
 * permissions and worktree as chips, and the sand arrow to start it. It slides
 * over the project's hub like a conversation, and is kept as draft [draftId].
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun NewThreadScreen(
    machine: Machine,
    projectPath: String,
    draftId: String,
    /** It's on screen, slid fully in: the prompt may take the keyboard. */
    focusReady: Boolean,
    /** Back to the project's hub (or toggle the docked hub on wide screens), the draft kept. */
    onBack: () -> Unit,
    /** Docked left Project Hub is available on wide screens (top-left becomes a sidebar toggle). */
    dockedHub: Boolean = false,
    /** Whether the docked left Project Hub is currently open. */
    hubOpen: Boolean = false,
    /** Throw the draft away. */
    onDiscard: () -> Unit,
    onStarted: (String) -> Unit,
    /** Whether it holds what the saved draft can't (photos, a start under way), as it changes. */
    onMustStayOpenChange: (Boolean) -> Unit = {},
) {
    val colors = HalTheme.colors
    val app = LocalContext.current.applicationContext as HalApp
    val vm = viewModel(key = "new:${machine.hostId}:${machine.instanceId}:$draftId") {
        NewThreadViewModel(machine, projectPath, app.newThreadPrefs, app.drafts, draftId)
    }
    LifecycleEventEffect(Lifecycle.Event.ON_STOP) { vm.saveDraft() }
    val onStayOpenNow by rememberUpdatedState(onMustStayOpenChange)
    LaunchedEffect(vm) { snapshotFlow { vm.mustStayOpen }.collect { onStayOpenNow(it) } }
    val projects by machine.projects.collectAsStateWithLifecycle()
    val project = projects.firstOrNull { it.path == projectPath }
    val projectless = isProjectlessKey(projectPath)
    // Never for the "No project" group, even before (or without) the list.
    val isGit = project?.git != false && !projectless
    val projectName = project?.name
        ?: if (projectless) stringResource(R.string.no_project) else projectPath.trimEnd('/').substringAfterLast('/')
    val snackbar = remember { SnackbarHostState() }
    LaunchedEffect(vm) { vm.errors.collect { snackbar.showSnackbar(it) } }
    // Why a start failed (a worktree, branch or mode the Mac refused).
    LaunchedEffect(machine) { machine.notices.collect { snackbar.showSnackbar(it) } }
    val onStartedNow by rememberUpdatedState(onStarted)
    LaunchedEffect(vm) { vm.started.collect { onStartedNow(it) } }
    // Read the models again once connected, if they failed before.
    val connection by machine.connection.collectAsStateWithLifecycle()
    LaunchedEffect(connection is ConnectionState.Connected) {
        if (connection is ConnectionState.Connected) vm.loadModels()
    }
    val view = LocalView.current
    val focus = remember { FocusRequester() }
    LaunchedEffect(vm, focusReady) {
        // Once slid in, so the keyboard doesn't jump mid-animation.
        if (!focusReady || vm.initialFocusDone) return@LaunchedEffect
        if (vm.sheet == null && vm.prompt.text.isEmpty()) focus.requestFocus()
        vm.initialFocusDone = true
    }
    val pickPhotos = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia(6)) {
        vm.attachments.add(it)
    }

    when (vm.sheet) {
        NewThreadSheet.Model -> ModelSheet(
            selected = { it.value == vm.model?.value && it.account?.id == vm.model?.account?.id },
            modelName = vm.model?.displayName,
            effortLevels = vm.model?.effortLevels.orEmpty(),
            effort = vm.effort,
            models = vm.models,
            error = vm.modelsError,
            onRetry = vm::loadModels,
            onModel = vm::chooseModel,
            onEffort = vm::chooseEffort,
            onDismiss = { vm.sheet = null },
            machine = machine,
        )
        NewThreadSheet.Mode -> PermissionModeSheet(
            mode = vm.mode,
            modes = permissionModes(vm.model),
            onMode = {
                vm.chooseMode(it)
                vm.sheet = null
            },
            onDismiss = { vm.sheet = null },
        )
        null -> {}
    }

    var topBarHeight by remember { mutableIntStateOf(0) }
    Box(Modifier.fillMaxSize().halCanvasBackground(colors)) {
        Scaffold(
            containerColor = Color.Transparent,
            contentColor = colors.text,
            topBar = {
                Column(Modifier.onSizeChanged { topBarHeight = it.height }) {
                    TopAppBar(
                        colors = halTopAppBarColors(),
                        title = {
                            Text(
                                stringResource(R.string.new_thread_title),
                                style = MaterialTheme.typography.titleLarge,
                            )
                        },
                        navigationIcon = {
                            ForegroundNavIcon(
                                onClick = onBack,
                                dockedHub = dockedHub,
                                hubOpen = hubOpen,
                            )
                        },
                        actions = {
                            if (!vm.isEmpty) {
                                IconButton(
                                    onClick = {
                                        HalHaptics.reject(view)
                                        onDiscard()
                                    },
                                ) {
                                    Icon(
                                        Icons.Outlined.DeleteOutline,
                                        contentDescription = stringResource(R.string.action_discard_draft),
                                        tint = colors.textMuted,
                                    )
                                }
                            }
                        },
                    )
                    HorizontalDivider(color = colors.border)
                }
            },
            snackbarHost = { SnackbarHost(snackbar) },
            // The composer, above the keyboard and the navigation bar, so snackbars
            // show above it rather than behind them. Never over the title: with the
            // keyboard up on a small screen the prompt gets shorter instead.
            bottomBar = {
                Column(
                    Modifier
                        .leavingAbove(topBarHeight)
                        .fillMaxWidth()
                        .navigationBarsPadding()
                        .imePadding()
                        .padding(horizontal = 12.dp)
                        .padding(bottom = 10.dp),
                ) {
                    Notes(vm, offline = connection !is ConnectionState.Connected)
                    val orchestrate = orchestrateState(vm.orchestrate, vm.projectOrchestrates)
                    if (orchestrate.on) {
                        // In what the chips and the composer leave.
                        Text(
                            stringResource(R.string.new_thread_orchestrate_model),
                            style = MaterialTheme.typography.bodySmall,
                            color = colors.textMuted,
                            modifier = Modifier
                                .weight(1f, fill = false)
                                .goneIfCut()
                                .semantics { liveRegion = LiveRegionMode.Polite }
                                .noteSpacing(),
                        )
                    }
                    if (isGit || orchestrate.shown) StartChips(vm, isGit, orchestrate)
                    NewThreadComposer(
                        machine = machine,
                        vm = vm,
                        focus = focus,
                        onAttach = {
                            pickPhotos.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly))
                        },
                        onStart = {
                            HalHaptics.confirm(view)
                            vm.start(isGit, orchestrate.on)
                        },
                        onSheet = {
                            HalHaptics.click(view)
                            vm.sheet = it
                            if (it == NewThreadSheet.Model) vm.loadModels()
                        },
                    )
                }
            },
            contentWindowInsets = WindowInsets(0),
        ) { padding ->
            Box(
                Modifier
                    .fillMaxSize()
                    .padding(padding),
            ) {
                Column(Modifier.fillMaxSize()) {
                    // The greeting, centred in what the composer leaves (scrolling when the
                    // keyboard leaves little).
                    BoxWithConstraints(Modifier.weight(1f).fillMaxWidth()) {
                        val room = maxHeight
                        Column(
                            Modifier
                                .fillMaxWidth()
                                .verticalScroll(rememberScrollState())
                                .heightIn(min = room)
                                .padding(horizontal = 24.dp, vertical = 16.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(10.dp, Alignment.CenterVertically),
                        ) {
                            if (projectless) NoProjectIcon(size = 64.dp) else project?.let { ProjectAvatar(it, size = 64.dp) }
                            Text(
                                stringResource(R.string.new_thread_greeting),
                                style = MaterialTheme.typography.headlineSmall,
                                fontWeight = FontWeight.SemiBold,
                                color = colors.text,
                            )
                            // No folder to name: the group, as the Mac's greeting says it.
                            val workingIn = if (projectless) {
                                stringResource(R.string.new_thread_no_project, projectName)
                            } else {
                                stringResource(R.string.new_thread_working_in, projectName)
                            }
                            val at = workingIn.lastIndexOf(projectName)
                            Text(
                                buildAnnotatedString {
                                    append(workingIn)
                                    if (at >= 0) {
                                        addStyle(SpanStyle(color = colors.text, fontWeight = FontWeight.Medium), at, at + projectName.length)
                                    }
                                },
                                style = MaterialTheme.typography.bodyLarge,
                                color = colors.textMuted,
                                textAlign = TextAlign.Center,
                                maxLines = 2,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                }
                // Over the top, taking no room: it never moves what's under a finger (#592).
                ConnectionBanner(machine)
            }
        }
    }
}

private fun Modifier.noteSpacing() = padding(start = 4.dp, end = 4.dp, bottom = 8.dp)

/** At most as tall as what [top] pixels above it leave. */
private fun Modifier.leavingAbove(top: Int) = layout { measurable, constraints ->
    val most = (constraints.maxHeight - top).coerceAtLeast(constraints.minHeight)
    val placeable = measurable.measure(constraints.copy(maxHeight = most))
    layout(placeable.width, placeable.height) { placeable.place(0, 0) }
}

/** Left out, rather than cut short, where the height left is too little for it. */
private fun Modifier.goneIfCut() = layout { measurable, constraints ->
    val placeable = measurable.measure(constraints.copy(maxHeight = Constraints.Infinity))
    if (placeable.height > constraints.maxHeight) {
        layout(0, 0) {}
    } else {
        layout(placeable.width, placeable.height) { placeable.place(0, 0) }
    }
}

/** What's in the way above the composer: models that didn't come, or a start waiting. */
@Composable
private fun Notes(vm: NewThreadViewModel, offline: Boolean) {
    val colors = HalTheme.colors
    val modelsError = vm.modelsError
    if (vm.models == null && modelsError != null) {
        Row(
            Modifier.noteSpacing(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(
                stringResource(R.string.new_thread_models_failed, modelsError),
                style = MaterialTheme.typography.bodySmall,
                color = colors.danger,
                modifier = Modifier.weight(1f),
            )
            TextButton(onClick = vm::loadModels) {
                Text(stringResource(R.string.action_retry), color = colors.accent)
            }
        }
    }
    if (vm.starting && offline) {
        Text(
            stringResource(R.string.new_thread_pending),
            style = MaterialTheme.typography.bodySmall,
            color = colors.textMuted,
            modifier = Modifier.noteSpacing(),
        )
    }
}

/**
 * How the thread starts: where it works, as the desktop greeting's chip (a new worktree, named
 * automatically from the thread's title on the Mac, or the main checkout; with `isGit`), and
 * whether as the coordinator. One row, scrolled sideways where they don't fit. Off while a start is
 * under way: they show what it was sent with.
 */
@Composable
private fun StartChips(vm: NewThreadViewModel, isGit: Boolean, orchestrate: OrchestrateState) {
    Row(
        Modifier.fillMaxWidth().padding(bottom = 8.dp).horizontalScroll(rememberScrollState()),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        if (isGit) {
            val on = vm.useWorktree
            ToggleChip(
                on = on,
                enabled = !vm.starting,
                icon = rememberVectorPainter(Icons.Outlined.AccountTree),
                label = stringResource(if (on) R.string.new_thread_new_worktree else R.string.new_thread_main_checkout),
                description = stringResource(R.string.new_thread_worktree_cd),
                onToggle = vm::chooseWorktree,
            )
        }
        if (orchestrate.shown) {
            ToggleChip(
                on = orchestrate.on,
                enabled = !vm.starting,
                icon = painterResource(R.drawable.ic_orchestra),
                label = stringResource(R.string.new_thread_orchestrate),
                description = stringResource(R.string.new_thread_orchestrate_cd),
                onToggle = vm::chooseOrchestrate,
            )
        }
    }
}

@Composable
private fun ToggleChip(
    on: Boolean,
    enabled: Boolean,
    icon: Painter,
    label: String,
    description: String,
    onToggle: (Boolean) -> Unit,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val shape = HalTheme.shapes.control
    Surface(
        color = if (on) colors.accentSoft else Color.Transparent,
        shape = shape,
        border = BorderStroke(1.dp, if (on) colors.accent else colors.border),
        modifier = Modifier
            .alpha(if (enabled) 1f else 0.5f)
            .clip(shape)
            .toggleable(value = on, enabled = enabled, role = Role.Switch) {
                HalHaptics.toggle(view, it)
                onToggle(it)
            }
            .semantics { contentDescription = description },
    ) {
        Row(
            Modifier.heightIn(min = 44.dp).padding(horizontal = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Icon(
                icon,
                contentDescription = null,
                modifier = Modifier.size(16.dp),
                tint = if (on) colors.accent else colors.textFaint,
            )
            Text(
                label,
                style = MaterialTheme.typography.labelLarge,
                color = if (on) colors.text else colors.textMuted,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

/** The composer card, as a thread's: the prompt, then attach, model, permissions and Start. */
@Composable
private fun NewThreadComposer(
    machine: Machine,
    vm: NewThreadViewModel,
    focus: FocusRequester,
    onAttach: () -> Unit,
    onStart: () -> Unit,
    onSheet: (NewThreadSheet) -> Unit,
) {
    val colors = HalTheme.colors
    val interactionSource = remember { MutableInteractionSource() }
    val focused by interactionSource.collectIsFocusedAsState()
    val cardShape = HalTheme.shapes.composer
    Surface(
        color = colors.menuBg,
        shape = cardShape,
        border = BorderStroke(1.dp, if (focused) colors.accent.copy(alpha = 0.6f) else colors.borderStrong),
        modifier = Modifier.fillMaxWidth().shadow(elevation = 10.dp, shape = cardShape),
    ) {
        Column(Modifier.padding(top = 12.dp, bottom = 6.dp)) {
            if (vm.attachments.items.isNotEmpty()) {
                AttachmentRow(
                    vm.attachments.items,
                    vm.attachments::remove,
                    Modifier.padding(start = 16.dp, end = 14.dp, bottom = 8.dp),
                )
            }
            val placeholder = stringResource(R.string.new_thread_prompt)
            val editor = remember(vm) { MentionEditor(vm.prompt) }
            editor.MessageField(
                machine, vm.project, placeholder, interactionSource,
                // Shorter, and scrolling, where the keyboard leaves less: never the row under it.
                Modifier.weight(1f, fill = false).focusRequester(focus), TextFieldLineLimits.MultiLine(2, 8),
            )
            Row(
                Modifier
                    .fillMaxWidth()
                    .padding(start = 6.dp, end = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                IconButton(onClick = onAttach, modifier = Modifier.size(40.dp)) {
                    Icon(
                        Icons.Outlined.AddPhotoAlternate,
                        contentDescription = stringResource(R.string.action_attach_photos),
                        modifier = Modifier.size(20.dp),
                        tint = colors.textMuted,
                    )
                }
                editor.Button()
                // Between Attach and Start: the model first; where the mode's name
                // would squeeze the model's, the mode shows as its shield alone.
                val style = MaterialTheme.typography.labelLarge
                val measurer = rememberTextMeasurer()
                val modeLabel = modeName(vm.mode)
                val loadingModels = vm.models == null && vm.modelsError == null
                // Never "Default": the models are coming, or (failed) the chip just says Model.
                val modelLabel = vm.model?.displayName ?: stringResource(
                    if (loadingModels) R.string.new_thread_loading_models else R.string.model_sheet_title,
                )
                BoxWithConstraints(Modifier.weight(1f)) {
                    val density = LocalDensity.current
                    val modeWidth = measurer.measure(modeLabel, style).size.width + with(density) { 48.dp.roundToPx() }
                    val modelWidth = measurer.measure(modelLabel, style).size.width + with(density) { 30.dp.roundToPx() }
                    val compact = constraints.maxWidth - modeWidth < modelWidth
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Box(Modifier.weight(1f), contentAlignment = Alignment.CenterStart) {
                            if (loadingModels) {
                                Row(
                                    Modifier.heightIn(min = 40.dp).padding(start = 8.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                                ) {
                                    PulsingDot(size = 6.dp)
                                    Text(
                                        stringResource(R.string.new_thread_loading_models),
                                        style = MaterialTheme.typography.labelLarge,
                                        color = colors.textFaint,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                            } else {
                                ModelChip(modelLabel, vm.effort, onClick = { onSheet(NewThreadSheet.Model) }, account = vm.model?.account)
                            }
                        }
                        ModeChip(vm.mode, compact = compact, onClick = { onSheet(NewThreadSheet.Mode) })
                    }
                }
                StartButton(enabled = vm.canStart, starting = vm.starting, onClick = onStart)
            }
        }
    }
}

/** The permission mode in the composer's toolbar; tap for the sheet. Full access shows amber. */
@Composable
private fun ModeChip(mode: PermissionMode, compact: Boolean, onClick: () -> Unit) {
    val colors = HalTheme.colors
    val name = modeName(mode)
    val cd = stringResource(R.string.composer_mode_cd, name)
    val tint = if (mode == PermissionMode.FULL_ACCESS) colors.warning else colors.textMuted
    Row(
        Modifier
            .clip(HalTheme.shapes.item)
            .clickable(role = Role.Button, onClick = onClick)
            .semantics(mergeDescendants = true) { contentDescription = cd }
            .heightIn(min = 40.dp)
            .padding(start = 6.dp, end = 2.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Icon(Icons.Outlined.Shield, contentDescription = null, modifier = Modifier.size(16.dp), tint = tint)
        if (!compact) Text(name, style = MaterialTheme.typography.labelLarge, color = tint, maxLines = 1)
        Icon(
            Icons.Filled.KeyboardArrowDown,
            contentDescription = null,
            modifier = Modifier.size(16.dp),
            tint = colors.textFaint,
        )
    }
}

/** The sand circular arrow, as a thread's Send; a pulse while the thread starts. */
@Composable
private fun StartButton(enabled: Boolean, starting: Boolean, onClick: () -> Unit) {
    val colors = HalTheme.colors
    val cd = stringResource(R.string.action_start)
    Box(
        Modifier
            .size(40.dp)
            .clip(HalTheme.shapes.pill)
            .clickable(enabled = enabled, role = Role.Button, onClick = onClick)
            .semantics { contentDescription = cd },
        contentAlignment = Alignment.Center,
    ) {
        Box(
            Modifier
                .size(32.dp)
                .clip(HalTheme.shapes.pill)
                .background(if (enabled || starting) colors.accent else colors.surfaceHover),
            contentAlignment = Alignment.Center,
        ) {
            if (starting) {
                PulsingDot(color = colors.appBg, size = 7.dp)
            } else {
                Icon(
                    Icons.Rounded.ArrowUpward,
                    contentDescription = null,
                    modifier = Modifier.size(18.dp),
                    tint = if (enabled) colors.appBg else colors.textFaint,
                )
            }
        }
    }
}

/** Pick how much the new thread may do unasked, as the desktop's permission menu. */
@Composable
fun PermissionModeSheet(
    mode: PermissionMode,
    onMode: (PermissionMode) -> Unit,
    onDismiss: () -> Unit,
    modes: List<PermissionMode> = PermissionMode.entries,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    HalSheet(onDismiss, pinned = { SheetHeading(stringResource(R.string.new_thread_mode)) }) {
        Column(Modifier.selectableGroup()) {
            modes.forEach { m ->
                SheetOptionRow(
                    title = modeName(m),
                    description = modeDescription(m),
                    selected = m == mode,
                    titleColor = if (m == PermissionMode.FULL_ACCESS) colors.warning else colors.text,
                    onClick = {
                        HalHaptics.click(view)
                        onMode(m)
                    },
                )
            }
        }
    }
}

@Composable
private fun modeName(mode: PermissionMode): String = stringResource(
    when (mode) {
        PermissionMode.AUTO -> R.string.mode_auto
        PermissionMode.ASK -> R.string.mode_ask
        PermissionMode.ACCEPT_EDITS -> R.string.mode_accept_edits
        PermissionMode.PLAN -> R.string.mode_plan
        PermissionMode.FULL_ACCESS -> R.string.mode_full_access
    },
)

@Composable
private fun modeDescription(mode: PermissionMode): String = stringResource(
    when (mode) {
        PermissionMode.AUTO -> R.string.mode_auto_body
        PermissionMode.ASK -> R.string.mode_ask_body
        PermissionMode.ACCEPT_EDITS -> R.string.mode_accept_edits_body
        PermissionMode.PLAN -> R.string.mode_plan_body
        PermissionMode.FULL_ACCESS -> R.string.mode_full_access_body
    },
)
