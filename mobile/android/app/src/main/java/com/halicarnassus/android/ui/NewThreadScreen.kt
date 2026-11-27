package com.halicarnassus.android.ui

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.input.InputTransformation
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.setTextAndPlaceCursorAtEnd
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.outlined.AddPhotoAlternate
import androidx.compose.material3.AssistChip
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExposedDropdownMenuAnchorType
import androidx.compose.material3.ExposedDropdownMenu
import androidx.compose.material3.ExposedDropdownMenuBox
import androidx.compose.material3.ExposedDropdownMenuDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Switch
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
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.input.KeyboardCapitalization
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
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.Job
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
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { focus.requestFocus() }
    val pickPhotos = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia(6)) {
        vm.attachments.add(it)
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(stringResource(R.string.new_thread_title)) },
                navigationIcon = {
                    IconButton(onClick = onClose) { Icon(Icons.Filled.Close, stringResource(R.string.action_close)) }
                },
                actions = {
                    Button(
                        onClick = { vm.start(onStarted) },
                        enabled = vm.canStart,
                        modifier = Modifier.padding(end = 8.dp),
                    ) {
                        if (vm.starting) {
                            CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
                        } else {
                            Text(stringResource(R.string.action_start))
                        }
                    }
                },
            )
        },
        snackbarHost = { SnackbarHost(snackbar) },
    ) { padding ->
        Column(
            Modifier
                .fillMaxSize()
                .padding(padding)
                .imePadding()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp, vertical = 8.dp)
                .navigationBarsPadding(),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            ConnectionBanner(hub)
            if (vm.starting && connection !is ConnectionState.Connected) {
                Text(
                    stringResource(R.string.new_thread_pending),
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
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
            OutlinedTextField(
                state = vm.prompt,
                label = { Text(stringResource(R.string.new_thread_prompt)) },
                lineLimits = TextFieldLineLimits.MultiLine(4, 12),
                keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
                modifier = Modifier.fillMaxWidth().focusRequester(focus),
            )
            if (vm.attachments.items.isNotEmpty()) {
                AttachmentRow(vm.attachments.items, vm.attachments::remove)
            }
            AssistChip(
                onClick = { pickPhotos.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly)) },
                label = { Text(stringResource(R.string.action_attach_photos)) },
                leadingIcon = { Icon(Icons.Outlined.AddPhotoAlternate, null, Modifier.size(18.dp)) },
            )
            Row(
                Modifier.fillMaxWidth().toggleable(
                    value = vm.useWorktree,
                    role = Role.Switch,
                    onValueChange = { vm.useWorktree = it },
                ),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(Modifier.weight(1f)) {
                    Text(stringResource(R.string.new_thread_worktree), style = MaterialTheme.typography.bodyLarge)
                    Text(
                        stringResource(R.string.new_thread_worktree_body),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                Switch(checked = vm.useWorktree, onCheckedChange = null)
            }
            if (vm.useWorktree) {
                OutlinedTextField(
                    state = vm.branch,
                    label = { Text(stringResource(R.string.new_thread_branch)) },
                    lineLimits = TextFieldLineLimits.SingleLine,
                    inputTransformation = InputTransformation { vm.branchEdited = true },
                    modifier = Modifier.fillMaxWidth(),
                )
            }
            val models = vm.models
            val modelsError = vm.modelsError
            if (models == null && modelsError != null) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    Text(
                        stringResource(R.string.new_thread_models_failed, modelsError),
                        color = MaterialTheme.colorScheme.error,
                        modifier = Modifier.weight(1f),
                    )
                    TextButton(onClick = vm::loadModels) { Text(stringResource(R.string.action_retry)) }
                }
            } else if (models == null) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                    Text(stringResource(R.string.new_thread_loading_models))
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

/** A labelled drop-down choice. */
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
    var open by remember { mutableStateOf(false) }
    ExposedDropdownMenuBox(expanded = open, onExpandedChange = { open = it }) {
        val shown = if (selected != null || options.firstOrNull() == null) {
            @Suppress("UNCHECKED_CAST")
            text(selected as T)
        } else {
            ""
        }
        OutlinedTextField(
            value = shown,
            onValueChange = {},
            readOnly = true,
            singleLine = true,
            label = { Text(label) },
            trailingIcon = { ExposedDropdownMenuDefaults.TrailingIcon(expanded = open) },
            modifier = Modifier.fillMaxWidth().menuAnchor(ExposedDropdownMenuAnchorType.PrimaryNotEditable),
        )
        ExposedDropdownMenu(expanded = open, onDismissRequest = { open = false }) {
            options.forEach { option ->
                DropdownMenuItem(
                    text = {
                        Column {
                            Text(text(option))
                            supporting?.let {
                                Text(
                                    it(option),
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        }
                    },
                    onClick = {
                        open = false
                        onSelect(option)
                    },
                    contentPadding = ExposedDropdownMenuDefaults.ItemContentPadding,
                )
            }
        }
    }
}
