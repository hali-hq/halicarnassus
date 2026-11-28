package com.halicarnassus.android.ui

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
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
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.input.InputTransformation
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.setTextAndPlaceCursorAtEnd
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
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
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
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
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/** A new thread in `project`, starting with the model, effort and mode the last one used. */
class NewThreadViewModel(
    private val machine: Machine,
    val project: String,
    private val prefs: NewThreadPrefs,
) : ViewModel() {
    val prompt = TextFieldState()
    var useWorktree by mutableStateOf(false)
    val branch = TextFieldState()
    /** The branch was typed, not made from the prompt. */
    var branchEdited by mutableStateOf(false)
    var models by mutableStateOf<List<ModelInfo>?>(null)
        private set
    var model by mutableStateOf<ModelInfo?>(null)
        private set
    /** The effort the user last asked for; [effort] is what the model takes of it. */
    private var wantedEffort: String? = prefs.effort
    var effort by mutableStateOf<String?>(null)
        private set
    var mode by mutableStateOf(prefs.mode)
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
                model = pickModel(list, prefs.model)
                effort = pickEffort(model, wantedEffort)
            } catch (e: ClientException) {
                modelsError = e.message.orEmpty()
            }
        }
    }

    fun chooseModel(choice: ModelInfo) {
        model = choice
        effort = pickEffort(choice, wantedEffort)
        prefs.model = choice.value
    }

    fun chooseEffort(level: String) {
        wantedEffort = level
        effort = level
        prefs.effort = level
    }

    fun chooseMode(choice: PermissionMode) {
        mode = choice
        prefs.mode = choice
    }

    // After every property above: Kotlin runs initializers in order, and
    // loadModels sets them.
    init {
        machine.takeDraft(newThreadDraftKey(project))?.let { prompt.setTextAndPlaceCursorAtEnd(it.text) }
        loadModels()
    }

    val canStart: Boolean
        get() = !starting && prompt.text.isNotBlank() && !attachments.uploading &&
            (!useWorktree || branch.text.isNotBlank())

    fun start() {
        if (!canStart) return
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
                model?.let { prefs.model = it.value }
                effort?.let { prefs.effort = it }
                prefs.mode = mode
                val options = NewThreadOptions(
                    cwd = project,
                    prompt = prompt.text.toString().trim(),
                    images = attachments.refs,
                    worktree = if (useWorktree) branch.text.toString().trim() else null,
                    model = model?.value,
                    effort = effort,
                    mode = mode,
                    op = "",
                )
                // The Machine owns it: it waits for the connection, says why it failed
                // (notices), and is listed (with Cancel) in the project's threads if
                // this screen is closed meanwhile.
                _started.send(machine.newThread(options).await())
            } catch (e: ClientException) {
                // The prompt is still in the composer: no need for the returned copy.
                machine.takeDraft(newThreadDraftKey(project))
            } finally {
                starting = false
            }
        }
    }

    private companion object {
        const val MODELS_WAIT_MS = 10_000L
    }
}

enum class NewThreadSheet { Model, Mode }

/** A branch name from the start of a prompt: "Fix the login bug" → "fix-the-login-bug". */
fun branchName(prompt: String): String =
    prompt.lowercase().split(Regex("[^a-z0-9]+")).filter { it.isNotEmpty() }.take(5)
        .joinToString("-").take(40).trimEnd('-')

/**
 * A new thread in a project, as the desktop's empty conversation: the project's
 * greeting, then the composer docked at the bottom with the model, effort,
 * permissions and worktree as chips, and the sand arrow to start it.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun NewThreadScreen(machine: Machine, projectPath: String, onClose: () -> Unit, onStarted: (String) -> Unit) {
    val colors = HalTheme.colors
    val app = LocalContext.current.applicationContext as HalApp
    val vm = viewModel(key = "new:${machine.hostId}:${machine.instanceId}:$projectPath") { NewThreadViewModel(machine, projectPath, app.newThreadPrefs) }
    val projects by machine.projects.collectAsStateWithLifecycle()
    val project = projects.firstOrNull { it.path == projectPath }
    val projectName = project?.name ?: projectPath.trimEnd('/').substringAfterLast('/')
    val snackbar = remember { SnackbarHostState() }
    LaunchedEffect(vm) { vm.errors.collect { snackbar.showSnackbar(it) } }
    // Why a start failed (a worktree, branch or mode the Mac refused).
    LaunchedEffect(machine) { machine.notices.collect { snackbar.showSnackbar(it) } }
    val onStartedNow by rememberUpdatedState(onStarted)
    LaunchedEffect(vm) { vm.started.collect { onStartedNow(it) } }
    // Keep the branch name following the prompt until it's edited.
    LaunchedEffect(vm) {
        snapshotFlow { vm.prompt.text.toString() }.collect { text ->
            if (!vm.branchEdited) vm.branch.setTextAndPlaceCursorAtEnd(branchName(text))
        }
    }
    // Read the models again once connected, if they failed before.
    val connection by machine.connection.collectAsStateWithLifecycle()
    LaunchedEffect(connection is ConnectionState.Connected) {
        if (connection is ConnectionState.Connected) vm.loadModels()
    }
    val view = LocalView.current
    val focus = remember { FocusRequester() }
    LaunchedEffect(vm) {
        // Wait for the modal slide-up transition so the keyboard doesn't jump mid-animation.
        delay(320)
        if (!vm.initialFocusDone && vm.sheet == null) focus.requestFocus()
        vm.initialFocusDone = true
    }
    val pickPhotos = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia(6)) {
        vm.attachments.add(it)
    }

    when (vm.sheet) {
        NewThreadSheet.Model -> ModelSheet(
            selected = { it.value == vm.model?.value },
            modelName = vm.model?.displayName,
            effortLevels = vm.model?.effortLevels.orEmpty(),
            effort = vm.effort,
            models = vm.models,
            error = vm.modelsError,
            onRetry = vm::loadModels,
            onModel = vm::chooseModel,
            onEffort = vm::chooseEffort,
            onDismiss = { vm.sheet = null },
        )
        NewThreadSheet.Mode -> PermissionModeSheet(
            mode = vm.mode,
            onMode = {
                vm.chooseMode(it)
                vm.sheet = null
            },
            onDismiss = { vm.sheet = null },
        )
        null -> {}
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
                            Text(
                                stringResource(R.string.new_thread_title),
                                style = MaterialTheme.typography.titleLarge,
                            )
                        },
                        navigationIcon = {
                            IconButton(onClick = onClose) {
                                Icon(Icons.Filled.Close, stringResource(R.string.action_close))
                            }
                        },
                    )
                    HorizontalDivider(color = colors.border)
                }
            },
            snackbarHost = { SnackbarHost(snackbar) },
            // The composer, above the keyboard and the navigation bar, so snackbars
            // show above it rather than behind them.
            bottomBar = {
                Column(
                    Modifier
                        .fillMaxWidth()
                        .navigationBarsPadding()
                        .imePadding()
                        .padding(horizontal = 12.dp)
                        .padding(bottom = 10.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Notes(vm, offline = connection !is ConnectionState.Connected)
                    WorktreeRow(vm)
                    NewThreadComposer(
                        vm = vm,
                        focus = focus,
                        onAttach = {
                            pickPhotos.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly))
                        },
                        onStart = {
                            HalHaptics.confirm(view)
                            vm.start()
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
            Column(
                Modifier
                    .fillMaxSize()
                    .padding(padding),
            ) {
                ConnectionBanner(machine)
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
                        project?.let { ProjectAvatar(it, size = 64.dp) }
                        Text(
                            stringResource(R.string.new_thread_greeting),
                            style = MaterialTheme.typography.headlineSmall,
                            fontWeight = FontWeight.SemiBold,
                            color = colors.text,
                        )
                        val workingIn = stringResource(R.string.new_thread_working_in, projectName)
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
        }
    }
}

/** What's in the way above the composer: models that didn't come, or a start waiting. */
@Composable
private fun Notes(vm: NewThreadViewModel, offline: Boolean) {
    val colors = HalTheme.colors
    val modelsError = vm.modelsError
    if (vm.models == null && modelsError != null) {
        Row(
            Modifier.padding(horizontal = 4.dp),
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
            modifier = Modifier.padding(horizontal = 4.dp),
        )
    }
}

/**
 * Where the thread works, as the desktop greeting's chip: the main checkout, or
 * (tapped) a new worktree, whose branch follows the prompt until it's edited.
 */
@Composable
private fun WorktreeRow(vm: NewThreadViewModel) {
    val colors = HalTheme.colors
    val view = LocalView.current
    Row(
        Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        val on = vm.useWorktree
        val shape = RoundedCornerShape(10.dp)
        val cd = stringResource(R.string.new_thread_worktree_cd)
        Surface(
            color = if (on) colors.accentSoft else Color.Transparent,
            shape = shape,
            border = BorderStroke(1.dp, if (on) colors.accent else colors.border),
            modifier = Modifier
                .clip(shape)
                .toggleable(value = on, role = Role.Switch) {
                    HalHaptics.toggle(view, it)
                    vm.useWorktree = it
                }
                .semantics { contentDescription = cd },
        ) {
            Row(
                Modifier.heightIn(min = 44.dp).padding(horizontal = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Icon(
                    Icons.Outlined.AccountTree,
                    contentDescription = null,
                    modifier = Modifier.size(16.dp),
                    tint = if (on) colors.accent else colors.textFaint,
                )
                Text(
                    stringResource(if (on) R.string.new_thread_new_worktree else R.string.new_thread_main_checkout),
                    style = MaterialTheme.typography.labelLarge,
                    color = if (on) colors.text else colors.textMuted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        if (vm.useWorktree) {
            val branchLabel = stringResource(R.string.new_thread_branch)
            val interactionSource = remember { MutableInteractionSource() }
            val focused by interactionSource.collectIsFocusedAsState()
            val shape2 = RoundedCornerShape(10.dp)
            Surface(
                color = colors.surfaceOpaque,
                shape = shape2,
                border = BorderStroke(1.dp, if (focused) colors.borderStrong else colors.border),
                modifier = Modifier.weight(1f),
            ) {
                val style = MaterialTheme.typography.bodyMedium.copy(color = colors.text, fontFamily = CodeFont)
                BasicTextField(
                    state = vm.branch,
                    interactionSource = interactionSource,
                    lineLimits = TextFieldLineLimits.SingleLine,
                    keyboardOptions = KeyboardOptions(
                        autoCorrectEnabled = false,
                        capitalization = KeyboardCapitalization.None,
                    ),
                    inputTransformation = InputTransformation { vm.branchEdited = true },
                    textStyle = style,
                    cursorBrush = SolidColor(colors.accent),
                    decorator = { inner ->
                        Box(contentAlignment = Alignment.CenterStart) {
                            if (vm.branch.text.isEmpty()) {
                                Text(branchLabel, style = style, color = colors.textFaint)
                            }
                            inner()
                        }
                    },
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 44.dp)
                        .padding(horizontal = 12.dp, vertical = 12.dp)
                        .semantics { contentDescription = branchLabel },
                )
            }
        }
    }
}

/** The composer card, as a thread's: the prompt, then attach, model, permissions and Start. */
@Composable
private fun NewThreadComposer(
    vm: NewThreadViewModel,
    focus: FocusRequester,
    onAttach: () -> Unit,
    onStart: () -> Unit,
    onSheet: (NewThreadSheet) -> Unit,
) {
    val colors = HalTheme.colors
    val interactionSource = remember { MutableInteractionSource() }
    val focused by interactionSource.collectIsFocusedAsState()
    Surface(
        color = colors.surfaceOpaque,
        shape = RoundedCornerShape(18.dp),
        border = BorderStroke(1.dp, if (focused) colors.borderStrong else colors.border),
        modifier = Modifier.fillMaxWidth(),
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
            val textStyle = MaterialTheme.typography.bodyLarge
            BasicTextField(
                state = vm.prompt,
                interactionSource = interactionSource,
                lineLimits = TextFieldLineLimits.MultiLine(2, 8),
                keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
                textStyle = textStyle.copy(color = colors.text),
                cursorBrush = SolidColor(colors.accent),
                decorator = { inner ->
                    Box(
                        Modifier.fillMaxWidth().padding(start = 16.dp, end = 14.dp, bottom = 4.dp),
                        contentAlignment = Alignment.TopStart,
                    ) {
                        if (vm.prompt.text.isEmpty()) {
                            Text(placeholder, style = textStyle, color = colors.textFaint)
                        }
                        inner()
                    }
                },
                modifier = Modifier
                    .fillMaxWidth()
                    .focusRequester(focus)
                    .semantics { contentDescription = placeholder },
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
                                ModelChip(modelLabel, vm.effort, onClick = { onSheet(NewThreadSheet.Model) })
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
            .clip(RoundedCornerShape(10.dp))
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
            .clip(CircleShape)
            .clickable(enabled = enabled, role = Role.Button, onClick = onClick)
            .semantics { contentDescription = cd },
        contentAlignment = Alignment.Center,
    ) {
        Box(
            Modifier
                .size(32.dp)
                .clip(CircleShape)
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
fun PermissionModeSheet(mode: PermissionMode, onMode: (PermissionMode) -> Unit, onDismiss: () -> Unit) {
    val colors = HalTheme.colors
    val view = LocalView.current
    HalSheet(onDismiss, pinned = { SheetHeading(stringResource(R.string.new_thread_mode)) }) {
        Column(Modifier.selectableGroup()) {
            PermissionMode.entries.forEach { m ->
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
