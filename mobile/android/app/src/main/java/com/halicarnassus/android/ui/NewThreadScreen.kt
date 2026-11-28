package com.halicarnassus.android.ui

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsFocusedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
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
import androidx.compose.material.icons.outlined.AddPhotoAlternate
import androidx.compose.material.icons.outlined.Check
import androidx.compose.material.icons.outlined.KeyboardArrowDown
import androidx.compose.material.icons.outlined.KeyboardArrowUp
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExposedDropdownMenu
import androidx.compose.material3.ExposedDropdownMenuAnchorType
import androidx.compose.material3.ExposedDropdownMenuBox
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import androidx.lifecycle.viewmodel.compose.viewModel
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Hub
import com.halicarnassus.android.data.newThreadDraftKey
import com.halicarnassus.core.ClientException
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.ModelInfo
import com.halicarnassus.core.NewThreadOptions
import com.halicarnassus.core.PermissionMode
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.launch

class NewThreadViewModel(private val hub: Hub, project: String) : ViewModel() {
    /** The folder: changing it reads the models again (its default may differ). */
    var project by mutableStateOf(project)
        private set
    val prompt = TextFieldState()
    var useWorktree by mutableStateOf(false)
    val branch = TextFieldState()
    /** The branch was typed, not made from the prompt. */
    var branchEdited by mutableStateOf(false)
    var models by mutableStateOf<List<ModelInfo>?>(null)
        private set
    var model by mutableStateOf<ModelInfo?>(null)
        private set
    /** The model the user picked, by value; otherwise the folder's default is used. */
    private var picked: String? = null
    var effort by mutableStateOf<String?>(null)
    var mode by mutableStateOf<PermissionMode?>(null)
    var starting by mutableStateOf(false)
        private set
    private val _errors = Channel<String>(Channel.BUFFERED)
    val errors = _errors.receiveAsFlow()
    val attachments = Attachments(hub, viewModelScope) { _errors.trySend(it) }

    /** Why the models couldn't be read (the user can retry, or it retries on reconnect). */
    var modelsError by mutableStateOf<String?>(null)
        private set
    private var loading: Job? = null

    fun loadModels() {
        if (loading?.isActive == true || models != null) return
        modelsError = null
        val folder = project
        loading = viewModelScope.launch {
            try {
                val list = hub.models(folder)
                if (folder != project) return@launch
                models = list
                // The user's pick if it's still offered (values are opaque and
                // may change between versions), else the folder's default.
                model = list.firstOrNull { it.value == picked }
                    ?: list.firstOrNull { it.default }
                    ?: list.firstOrNull()
                if (effort !in model?.effortLevels.orEmpty()) effort = null
            } catch (e: ClientException) {
                modelsError = e.message.orEmpty()
            }
        }
    }

    fun chooseProject(path: String) {
        if (path == project) return
        project = path
        // Not the old folder's default: the new folder's comes with its models.
        if (picked == null) model = null
        loading?.cancel()
        models = null
        loadModels()
    }

    fun chooseModel(choice: ModelInfo) {
        picked = choice.value
        model = choice
        if (effort !in choice.effortLevels) effort = null
    }

    // After every property above: Kotlin runs initializers in order, and
    // loadModels sets them.
    init {
        hub.takeDraft(newThreadDraftKey(project))?.let { prompt.setTextAndPlaceCursorAtEnd(it.text) }
        loadModels()
    }

    val canStart: Boolean
        get() = !starting && prompt.text.isNotBlank() && !attachments.uploading &&
            (!useWorktree || branch.text.isNotBlank())

    fun start(onStarted: (String) -> Unit) {
        if (!canStart) return
        starting = true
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
        // The Hub owns it: it waits for the connection, and is listed (with
        // Cancel) in the project's threads if this form is closed meanwhile.
        val started = hub.newThread(options)
        viewModelScope.launch {
            try {
                onStarted(started.await())
            } catch (e: ClientException) {
                // The prompt is still in the form: no need for the returned copy.
                hub.takeDraft(newThreadDraftKey(project))
            } finally {
                starting = false
            }
        }
    }
}

/** A branch name from the start of a prompt: "Fix the login bug" → "fix-the-login-bug". */
fun branchName(prompt: String): String =
    prompt.lowercase().split(Regex("[^a-z0-9]+")).filter { it.isNotEmpty() }.take(5)
        .joinToString("-").take(40).trimEnd('-')

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun NewThreadScreen(hub: Hub, projectPath: String, onClose: () -> Unit, onStarted: (String) -> Unit) {
    val colors = HalTheme.colors
    val vm = viewModel(key = "new:$projectPath") { NewThreadViewModel(hub, projectPath) }
    val projects by hub.projects.collectAsStateWithLifecycle()
    val snackbar = remember { SnackbarHostState() }
    LaunchedEffect(vm) { vm.errors.collect { snackbar.showSnackbar(it) } }
    // Keep the branch name following the prompt until it's edited.
    LaunchedEffect(vm) {
        snapshotFlow { vm.prompt.text.toString() }.collect { text ->
            if (!vm.branchEdited) vm.branch.setTextAndPlaceCursorAtEnd(branchName(text))
        }
    }
    // Read the models again once connected, if they failed before.
    val connection by hub.connection.collectAsStateWithLifecycle()
    LaunchedEffect(connection is ConnectionState.Connected) {
        if (connection is ConnectionState.Connected) vm.loadModels()
    }
    val view = LocalView.current
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) {
        // Wait for the modal slide-up transition so the keyboard doesn't jump mid-animation.
        delay(320)
        focus.requestFocus()
    }
    val pickPhotos = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia(6)) {
        vm.attachments.add(it)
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
                        actions = {
                            Button(
                                onClick = {
                                    HalHaptics.confirm(view)
                                    vm.start(onStarted)
                                },
                                enabled = vm.canStart,
                                shape = RoundedCornerShape(8.dp),
                                colors = ButtonDefaults.buttonColors(
                                    containerColor = colors.accent,
                                    contentColor = colors.appBg,
                                    disabledContainerColor = colors.surfaceHover,
                                    disabledContentColor = colors.textFaint,
                                ),
                                modifier = Modifier.padding(end = 10.dp),
                            ) {
                                if (vm.starting) {
                                    PulsingDot(color = colors.appBg, size = 8.dp)
                                } else {
                                    Text(stringResource(R.string.action_start))
                                }
                            }
                        },
                    )
                    HorizontalDivider(color = colors.border)
                }
            },
            snackbarHost = { SnackbarHost(snackbar) },
        ) { padding ->
            Column(
                Modifier
                    .fillMaxSize()
                    .padding(padding)
                    .imePadding()
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 16.dp, vertical = 14.dp)
                    .navigationBarsPadding(),
                verticalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                ConnectionBanner(hub)
                if (vm.starting && connection !is ConnectionState.Connected) {
                    Text(
                        stringResource(R.string.new_thread_pending),
                        style = MaterialTheme.typography.bodyMedium,
                        color = colors.textMuted,
                    )
                }
                Picker(
                    label = stringResource(R.string.new_thread_project),
                    options = projects,
                    selected = projects.firstOrNull { it.path == vm.project },
                    text = { it.name },
                    supporting = { it.path },
                    onSelect = { vm.chooseProject(it.path) },
                )
                val promptLabel = stringResource(R.string.new_thread_prompt)
                HalLabeledField(label = promptLabel) {
                    val interactionSource = remember { MutableInteractionSource() }
                    val focused by interactionSource.collectIsFocusedAsState()
                    Surface(
                        color = colors.surface,
                        shape = RoundedCornerShape(8.dp),
                        border = BorderStroke(1.dp, if (focused) colors.borderStrong else colors.border),
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        BasicTextField(
                            state = vm.prompt,
                            interactionSource = interactionSource,
                            lineLimits = TextFieldLineLimits.MultiLine(4, 12),
                            keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
                            textStyle = MaterialTheme.typography.bodyLarge.copy(color = colors.text),
                            cursorBrush = SolidColor(colors.accent),
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 12.dp, vertical = 10.dp)
                                .focusRequester(focus)
                                .semantics { contentDescription = promptLabel },
                        )
                    }
                }
                if (vm.attachments.items.isNotEmpty()) {
                    AttachmentRow(vm.attachments.items, vm.attachments::remove)
                }
                val attachShape = RoundedCornerShape(8.dp)
                Surface(
                    color = colors.surface,
                    shape = attachShape,
                    border = BorderStroke(1.dp, colors.border),
                    modifier = Modifier
                        .clip(attachShape)
                        .clickable(role = Role.Button) {
                            pickPhotos.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly))
                        },
                ) {
                    Row(
                        Modifier.heightIn(min = 40.dp).padding(horizontal = 12.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Icon(
                            Icons.Outlined.AddPhotoAlternate,
                            contentDescription = null,
                            modifier = Modifier.size(18.dp),
                            tint = colors.textMuted,
                        )
                        Text(
                            stringResource(R.string.action_attach_photos),
                            style = MaterialTheme.typography.labelLarge,
                            color = colors.text,
                        )
                    }
                }
                Row(
                    Modifier
                        .fillMaxWidth()
                        .heightIn(min = 48.dp)
                        .toggleable(
                            value = vm.useWorktree,
                            role = Role.Switch,
                            onValueChange = {
                                HalHaptics.toggle(view, it)
                                vm.useWorktree = it
                            },
                        ),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        Text(
                            stringResource(R.string.new_thread_worktree),
                            style = MaterialTheme.typography.titleSmall,
                            color = colors.text,
                        )
                        Text(
                            stringResource(R.string.new_thread_worktree_body),
                            style = MaterialTheme.typography.bodySmall,
                            color = colors.textMuted,
                        )
                    }
                    Switch(
                        checked = vm.useWorktree,
                        onCheckedChange = null,
                        colors = SwitchDefaults.colors(
                            checkedThumbColor = colors.appBg,
                            checkedTrackColor = colors.accent,
                            uncheckedThumbColor = colors.textFaint,
                            uncheckedTrackColor = colors.surfaceHover,
                            uncheckedBorderColor = colors.borderStrong,
                        ),
                    )
                }
                if (vm.useWorktree) {
                    val branchLabel = stringResource(R.string.new_thread_branch)
                    HalLabeledField(label = branchLabel) {
                        val interactionSource = remember { MutableInteractionSource() }
                        val focused by interactionSource.collectIsFocusedAsState()
                        Surface(
                            color = colors.surface,
                            shape = RoundedCornerShape(8.dp),
                            border = BorderStroke(1.dp, if (focused) colors.borderStrong else colors.border),
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            BasicTextField(
                                state = vm.branch,
                                interactionSource = interactionSource,
                                lineLimits = TextFieldLineLimits.SingleLine,
                                inputTransformation = InputTransformation { vm.branchEdited = true },
                                textStyle = MaterialTheme.typography.bodyMedium.copy(
                                    color = colors.text,
                                    fontFamily = CodeFont,
                                ),
                                cursorBrush = SolidColor(colors.accent),
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .heightIn(min = 48.dp)
                                    .padding(horizontal = 12.dp, vertical = 14.dp)
                                    .semantics { contentDescription = branchLabel },
                            )
                        }
                    }
                }
                val models = vm.models
                val modelsError = vm.modelsError
                if (models == null && modelsError != null) {
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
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
                } else if (models == null) {
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                        PulsingDot(color = colors.accent, size = 8.dp)
                        Text(
                            stringResource(R.string.new_thread_loading_models),
                            style = MaterialTheme.typography.bodyMedium,
                            color = colors.textMuted,
                        )
                    }
                } else {
                    Picker(
                        label = stringResource(R.string.new_thread_model),
                        options = models,
                        selected = vm.model,
                        text = { it.displayName },
                        supporting = { it.provider },
                        onSelect = vm::chooseModel,
                    )
                    val levels = vm.model?.effortLevels.orEmpty()
                    if (levels.isNotEmpty()) {
                        Picker(
                            label = stringResource(R.string.new_thread_effort),
                            options = listOf<String?>(null) + levels,
                            selected = vm.effort,
                            text = { it?.replaceFirstChar(Char::uppercase) ?: stringResource(R.string.option_default) },
                            onSelect = { vm.effort = it },
                        )
                    }
                }
                Picker(
                    label = stringResource(R.string.new_thread_mode),
                    options = listOf<PermissionMode?>(null) + PermissionMode.entries,
                    selected = vm.mode,
                    text = { modeName(it) },
                    supporting = { modeDescription(it) },
                    onSelect = { vm.mode = it },
                )
            }
        }
    }
}

@Composable
private fun HalLabeledField(label: String, content: @Composable () -> Unit) {
    val colors = HalTheme.colors
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Text(label, style = MaterialTheme.typography.labelMedium, color = colors.textMuted)
        content()
    }
}

@Composable
private fun modeName(mode: PermissionMode?): String = stringResource(
    when (mode) {
        null -> R.string.option_default
        PermissionMode.AUTO -> R.string.mode_auto
        PermissionMode.ASK -> R.string.mode_ask
        PermissionMode.ACCEPT_EDITS -> R.string.mode_accept_edits
        PermissionMode.PLAN -> R.string.mode_plan
        PermissionMode.FULL_ACCESS -> R.string.mode_full_access
    },
)

@Composable
private fun modeDescription(mode: PermissionMode?): String = stringResource(
    when (mode) {
        null -> R.string.mode_default_body
        PermissionMode.AUTO -> R.string.mode_auto_body
        PermissionMode.ASK -> R.string.mode_ask_body
        PermissionMode.ACCEPT_EDITS -> R.string.mode_accept_edits_body
        PermissionMode.PLAN -> R.string.mode_plan_body
        PermissionMode.FULL_ACCESS -> R.string.mode_full_access_body
    },
)

/** A labelled drop-down choice styled like desktop Settings fields. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun <T> Picker(
    label: String,
    options: List<T>,
    selected: T?,
    text: @Composable (T) -> String,
    onSelect: (T) -> Unit,
    supporting: (@Composable (T) -> String)? = null,
) {
    val colors = HalTheme.colors
    var open by remember { mutableStateOf(false) }
    HalLabeledField(label = label) {
        ExposedDropdownMenuBox(expanded = open, onExpandedChange = { open = it }) {
            val shown = if (selected != null || options.firstOrNull() == null) {
                @Suppress("UNCHECKED_CAST")
                text(selected as T)
            } else {
                ""
            }
            val shape = RoundedCornerShape(8.dp)
            Surface(
                color = colors.surface,
                shape = shape,
                border = BorderStroke(1.dp, if (open) colors.borderStrong else colors.border),
                modifier = Modifier
                    .fillMaxWidth()
                    .menuAnchor(ExposedDropdownMenuAnchorType.PrimaryNotEditable)
                    .semantics {
                        contentDescription = if (shown.isNotEmpty()) "$label: $shown" else label
                    },
            ) {
                Row(
                    Modifier
                        .fillMaxWidth()
                        .heightIn(min = 48.dp)
                        .padding(horizontal = 12.dp, vertical = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        shown,
                        style = MaterialTheme.typography.bodyLarge,
                        color = colors.text,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    Icon(
                        if (open) Icons.Outlined.KeyboardArrowUp else Icons.Outlined.KeyboardArrowDown,
                        contentDescription = null,
                        modifier = Modifier.size(18.dp),
                        tint = colors.textFaint,
                    )
                }
            }
            ExposedDropdownMenu(
                expanded = open,
                onDismissRequest = { open = false },
                containerColor = colors.menuBg,
                shape = RoundedCornerShape(10.dp),
                border = BorderStroke(1.dp, colors.borderStrong),
            ) {
                options.forEach { option ->
                    val isSelected = option == selected
                    DropdownMenuItem(
                        text = {
                            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                Text(text(option), style = MaterialTheme.typography.bodyLarge, color = colors.text)
                                supporting?.let {
                                    Text(
                                        it(option),
                                        style = MaterialTheme.typography.bodySmall,
                                        color = colors.textFaint,
                                    )
                                }
                            }
                        },
                        trailingIcon = if (isSelected) {
                            {
                                Icon(
                                    Icons.Outlined.Check,
                                    contentDescription = null,
                                    modifier = Modifier.size(16.dp),
                                    tint = colors.accent,
                                )
                            }
                        } else {
                            null
                        },
                        onClick = {
                            open = false
                            onSelect(option)
                        },
                    )
                }
            }
        }
    }
}
