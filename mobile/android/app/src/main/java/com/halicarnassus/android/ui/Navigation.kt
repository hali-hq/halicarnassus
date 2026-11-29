package com.halicarnassus.android.ui

import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.slideOutVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelStore
import androidx.lifecycle.ViewModelStoreOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.LocalViewModelStoreOwner
import androidx.lifecycle.viewmodel.compose.viewModel
import androidx.lifecycle.viewmodel.navigation3.rememberViewModelStoreNavEntryDecorator
import androidx.navigation3.runtime.NavKey
import androidx.navigation3.runtime.entryProvider
import androidx.navigation3.runtime.rememberNavBackStack
import androidx.navigation3.runtime.rememberSaveableStateHolderNavEntryDecorator
import androidx.navigation3.ui.NavDisplay
import com.halicarnassus.android.HalApp
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Hub
import com.halicarnassus.android.data.Machine
import com.halicarnassus.android.data.Startup
import com.halicarnassus.core.PanelScope
import kotlinx.serialization.Serializable

/** The drawer with the Project Hub (or a full-screen app panel) over it. */
@Serializable
data object HomeKey : NavKey

/** A conversation, pushed over its project's hub. */
@Serializable
data class ThreadKey(val hostId: String, val threadId: String) : NavKey

@Serializable
data class NewThreadKey(val hostId: String, val project: String) : NavKey

@Serializable
data object SettingsKey : NavKey

/** Pairing another Mac. */
@Serializable
data object AddMacKey : NavKey

/** Material 3 emphasized decelerate curve for native screen transitions. */
private val NavEasing = CubicBezierEasing(0.05f, 0.7f, 0.1f, 1.0f)
private const val PUSH_MS = 320
private const val POP_MS = 280
private const val SWIPE_EDGE_RIGHT = 1

private fun slideSpec(ms: Int) = tween<IntOffset>(durationMillis = ms, easing = NavEasing)
private fun linearSlideSpec(ms: Int) = tween<IntOffset>(durationMillis = ms, easing = LinearEasing)

/**
 * A store of ViewModels for one thing at a time (a key), living in the
 * enclosing store (so it survives rotation) and emptied when the key changes.
 * The app's paired screens use one keyed on being paired at all, so nothing
 * from before an unpair is handed back after the next pairing; the
 * conversation pane uses one keyed on its thread, so a thread switched away
 * from stops being followed.
 */
class ScopedStore : ViewModel(), ViewModelStoreOwner {
    override val viewModelStore = ViewModelStore()
    var key: String? = null
        private set

    /** Empty the store if `key` isn't the one it holds ViewModels for. */
    fun use(key: String?) {
        if (this.key != key) {
            viewModelStore.clear()
            this.key = key
        }
    }

    override fun onCleared() = viewModelStore.clear()
}

/**
 * Pairing until a Mac is paired, then the drawer (Macs, threads needing
 * input, app panels, projects) with a project's hub over it, and a thread,
 * New thread, Settings and pairing another Mac pushed above them.
 */
@Composable
fun HalAppUi(
    hub: Hub,
    themeChoice: HalThemeChoice,
    onChooseTheme: (HalThemeChoice) -> Unit,
    fontScale: HalFontScale,
    onChooseFontScale: (HalFontScale) -> Unit,
    appIcon: HalAppIcon,
    onChooseAppIcon: (HalAppIcon) -> Unit,
) {
    val startup by hub.startup.collectAsStateWithLifecycle()
    val machines by hub.machines.collectAsStateWithLifecycle()
    val scope: ScopedStore = viewModel()
    var showAppearance by rememberSaveable { mutableStateOf(false) }

    when (val s = startup) {
        Startup.Loading -> return Box(
            Modifier.fillMaxSize().halCanvasBackground(HalTheme.colors),
            contentAlignment = Alignment.Center,
        ) {
            PulsingDot(size = 10.dp)
        }
        is Startup.KeyProblem -> return KeyProblem(s.message, hub::loadPairing, hub::forgetStored)
        Startup.Ready -> {}
    }

    val paired = machines.isNotEmpty()
    scope.use(if (paired) "paired" else null)
    val openAppearance = { showAppearance = true }
    if (!paired) {
        LaunchedEffect(Unit) { hub.consumeOpenThread() }
        PairScreen(hub, appIcon = appIcon, onOpenAppearance = openAppearance)
    } else {
        CompositionLocalProvider(LocalViewModelStoreOwner provides scope) {
            PairedNav(
                hub = hub,
                themeChoice = themeChoice,
                onChooseTheme = onChooseTheme,
                fontScale = fontScale,
                onChooseFontScale = onChooseFontScale,
                appIcon = appIcon,
                onChooseAppIcon = onChooseAppIcon,
            )
        }
    }
    if (showAppearance) {
        AppearanceSheet(
            choice = themeChoice,
            onSelect = onChooseTheme,
            fontScale = fontScale,
            onSelectFontScale = onChooseFontScale,
            appIcon = appIcon,
            onSelectAppIcon = onChooseAppIcon,
            onDismiss = { showAppearance = false },
        )
    }
}

@Composable
private fun PairedNav(
    hub: Hub,
    themeChoice: HalThemeChoice,
    onChooseTheme: (HalThemeChoice) -> Unit,
    fontScale: HalFontScale,
    onChooseFontScale: (HalFontScale) -> Unit,
    appIcon: HalAppIcon,
    onChooseAppIcon: (HalAppIcon) -> Unit,
) {
    val machines by hub.machines.collectAsStateWithLifecycle()
    val active by hub.active.collectAsStateWithLifecycle()
    val tabPrefs = (LocalContext.current.applicationContext as HalApp).projectTabPrefs
    val backStack = rememberNavBackStack(HomeKey)
    val back: () -> Unit = { if (backStack.size > 1) backStack.removeAt(backStack.lastIndex) }
    // The Project Hub or full-screen app-wide panel under everything: the
    // project last opened on this Mac, else nothing yet, so the drawer starts open.
    val lastProject = remember { active?.let { host -> tabPrefs.lastProject(host)?.let { OpenProject(host, it) } } }
    var openHost by rememberSaveable { mutableStateOf(lastProject?.hostId) }
    var openProject by rememberSaveable { mutableStateOf(lastProject?.path) }
    var openPanelShow by rememberSaveable { mutableStateOf<String?>(null) }
    var openPanelTitle by rememberSaveable { mutableStateOf<String?>(null) }
    val currentProject = openHost?.let { host -> openProject?.let { OpenProject(host, it) } }
    val currentPanel = openHost?.let { host ->
        openPanelShow?.let { show -> OpenAppPanel(host, show, openPanelTitle.orEmpty()) }
    }
    val pane = rememberPaneState(initiallyOpen = lastProject == null)
    val setProject: (OpenProject) -> Unit = {
        openHost = it.hostId
        openProject = it.path
        openPanelShow = null
        openPanelTitle = null
        tabPrefs.setLastProject(it.hostId, it.path)
    }
    val showProject: (OpenProject) -> Unit = {
        setProject(it)
        pane.animateDrawer(false)
    }
    val showPanel: (OpenAppPanel) -> Unit = {
        openHost = it.hostId
        openProject = null
        openPanelShow = it.show
        openPanelTitle = it.title
        pane.animateDrawer(false)
    }
    // The hub under a thread follows the thread's project once it's known
    // (a notification can open a thread before its Mac has listed it).
    val syncProject: (OpenProject) -> Unit = {
        hub.select(it.hostId)
        if (openHost != it.hostId || openProject != it.path) setProject(it)
    }
    // A thread over its project's hub, so Back lands there; anything already
    // over the hub goes first, so the stack stays Home, then the thread.
    // [project] is a listed project's path, or `null` to leave the hub be
    // until [ThreadEntry] knows it.
    val showThread: (OpenThread, String?) -> Unit = { open, project ->
        hub.select(open.hostId)
        if (project != null) setProject(OpenProject(open.hostId, project))
        pane.animateDrawer(false)
        while (backStack.size > 1) backStack.removeAt(backStack.lastIndex)
        backStack.add(ThreadKey(open.hostId, open.thread))
    }
    /** Push [key] unless it's already on top (a double tap). */
    val push: (NavKey) -> Unit = { key -> if (backStack.lastOrNull() != key) backStack.add(key) }
    // A Mac unpaired: its hub, panels, threads and screens go with it.
    LaunchedEffect(machines) {
        val ids = machines.map { it.hostId }.toSet()
        if (openHost != null && openHost !in ids) {
            openHost = null
            openProject = null
            openPanelShow = null
            openPanelTitle = null
            pane.animateDrawer(true)
        }
        backStack.removeAll {
            (it is NewThreadKey && it.hostId !in ids) || (it is ThreadKey && it.hostId !in ids)
        }
        tabPrefs.retainHosts(ids)
    }
    // The open project went from its Mac (or a remembered one no longer exists).
    val hubMachine = openHost?.let { host -> machines.firstOrNull { it.hostId == host } }
    val hubProjects = hubMachine?.projects?.collectAsStateWithLifecycle()?.value.orEmpty()
    LaunchedEffect(hubProjects, openProject) {
        val path = openProject ?: return@LaunchedEffect
        if (hubProjects.isNotEmpty() && hubProjects.none { it.path == path }) {
            openHost?.let { tabPrefs.setLastProject(it, null) }
            openProject = null
            pane.animateDrawer(true)
        }
    }
    // Tapping a notification opens its Mac and thread directly.
    val pendingOpen by hub.pendingOpenThread.collectAsStateWithLifecycle()
    LaunchedEffect(pendingOpen, machines) {
        val (hostId, threadId) = pendingOpen ?: return@LaunchedEffect
        val machine = machines.firstOrNull { it.hostId == hostId }
        if (machine != null) {
            val project = resolveProjectForThread(machine.threads.value[threadId], machine.projects.value)
            showThread(OpenThread(hostId, threadId), project)
            hub.notifications.cancelThread(hostId, threadId)
            hub.consumeOpenThread()
        } else if (machines.isNotEmpty()) {
            hub.consumeOpenThread()
        }
    }
    // Tell the Hub which thread is actually on screen so alerts for it are
    // suppressed: the top one, unless its compact Panels pane covers it.
    var threadCovered by remember { mutableStateOf(false) }
    val topThread = backStack.lastOrNull() as? ThreadKey
    val visibleOnScreen = topThread?.takeIf { !threadCovered }
    LaunchedEffect(visibleOnScreen) {
        hub.setOnScreenThread(visibleOnScreen?.hostId, visibleOnScreen?.threadId)
    }
    DisposableEffect(Unit) {
        onDispose { hub.setOnScreenThread(null, null) }
    }
    val modalMetadata =
        NavDisplay.transitionSpec {
            (slideInVertically(slideSpec(PUSH_MS)) { it } togetherWith ExitTransition.KeepUntilTransitionsFinished)
                .apply { targetContentZIndex = 1f }
        } +
            NavDisplay.popTransitionSpec {
                (EnterTransition.None togetherWith slideOutVertically(slideSpec(POP_MS)) { it })
                    .apply { targetContentZIndex = -1f }
            } +
            NavDisplay.predictivePopTransitionSpec {
                (EnterTransition.None togetherWith slideOutVertically(linearSlideSpec(POP_MS)) { it })
                    .apply { targetContentZIndex = -1f }
            }

    NavDisplay(
        backStack = backStack,
        onBack = back,
        entryDecorators = listOf(
            rememberSaveableStateHolderNavEntryDecorator(),
            rememberViewModelStoreNavEntryDecorator(),
        ),
        transitionSpec = {
            (
                slideInHorizontally(slideSpec(PUSH_MS)) { it } togetherWith
                    (slideOutHorizontally(slideSpec(PUSH_MS)) { -it / 5 } + fadeOut(tween(240), targetAlpha = 0.85f))
                ).apply { targetContentZIndex = 1f }
        },
        popTransitionSpec = {
            (
                (slideInHorizontally(slideSpec(POP_MS)) { -it / 5 } + fadeIn(tween(220), initialAlpha = 0.85f)) togetherWith
                    slideOutHorizontally(slideSpec(POP_MS)) { it }
                ).apply { targetContentZIndex = -1f }
        },
        predictivePopTransitionSpec = { edge ->
            // Horizontal slide tracking the back swipe without shrinking/zooming the screen.
            val dir = if (edge == SWIPE_EDGE_RIGHT) -1 else 1
            (
                (slideInHorizontally(linearSlideSpec(POP_MS)) { -dir * (it / 5) } + fadeIn(tween(POP_MS, easing = LinearEasing), initialAlpha = 0.85f)) togetherWith
                    slideOutHorizontally(linearSlideSpec(POP_MS)) { dir * it }
                ).apply { targetContentZIndex = -1f }
        },
        entryProvider = entryProvider {
            entry<HomeKey> {
                // Its Mac still paired (an unpair clears it just after).
                val projectOpen = currentProject?.let { open -> hub.machine(open.hostId)?.let { it to open.path } }
                val appPanel = currentPanel?.let { open -> hub.machine(open.hostId)?.let { it to open } }
                // The foreground screen's ViewModels (a project's hub, with its
                // mounted panels, or a full-screen app panel). The Machine too: a
                // Mac paired again gets a new one, and its screen new ViewModels.
                val paneStore: ScopedStore = viewModel(key = "pane")
                val key = when {
                    projectOpen != null -> {
                        val (machine, path) = projectOpen
                        "hub:${machine.hostId}:${machine.instanceId}:$path"
                    }
                    appPanel != null -> {
                        val (machine, open) = appPanel
                        "app-panel:${machine.hostId}:${machine.instanceId}:${open.show}"
                    }
                    else -> null
                }
                paneStore.use(key)

                SlidingPane(
                    state = pane,
                    backOpensDrawer = projectOpen != null || appPanel != null,
                    canOpenPanels = false,
                    drawer = {
                        MachinesDrawer(
                            machines = machines,
                            active = active,
                            currentProject = currentProject,
                            currentPanel = currentPanel,
                            onSelectMac = hub::select,
                            onOpenProject = showProject,
                            onOpenThread = showThread,
                            onOpenPanel = showPanel,
                            onAddMac = { backStack.add(AddMacKey) },
                            onOpenSettings = { backStack.add(SettingsKey) },
                            showNotices = pane.open,
                        )
                    },
                ) {
                    when {
                        projectOpen != null -> {
                            val (machine, path) = projectOpen
                            key(key) {
                                CompositionLocalProvider(
                                    LocalViewModelStoreOwner provides paneStore,
                                    LocalHostId provides machine.hostId,
                                ) {
                                    val hubVm = viewModel(key = key) { PanelsViewModel(machine, path) }
                                    ProjectHubScreen(
                                        machine = machine,
                                        project = path,
                                        showMacName = machines.size > 1,
                                        tabPrefs = tabPrefs,
                                        host = hubVm.host,
                                        onOpenDrawer = { pane.animateDrawer(true) },
                                        onOpenThread = { thread -> push(ThreadKey(machine.hostId, thread)) },
                                        onNewThread = { push(NewThreadKey(machine.hostId, path)) },
                                        showNotices = !pane.open,
                                    )
                                }
                            }
                        }
                        appPanel != null -> {
                            val (machine, open) = appPanel
                            key(key) {
                                CompositionLocalProvider(
                                    LocalViewModelStoreOwner provides paneStore,
                                    LocalHostId provides machine.hostId,
                                ) {
                                    AppPanelScreen(
                                        machine = machine,
                                        show = open.show,
                                        fallbackTitle = open.title,
                                        showMacName = machines.size > 1,
                                        onOpenDrawer = { pane.animateDrawer(true) },
                                        showNotices = !pane.open,
                                    )
                                }
                            }
                        }
                        else -> NoProjectPane(onOpenDrawer = { pane.animateDrawer(true) })
                    }
                }
            }
            entry<ThreadKey> { key ->
                val machine = hub.machine(key.hostId)
                if (machine != null) {
                    ThreadEntry(
                        machine = machine,
                        threadId = key.threadId,
                        onBack = back,
                        onCovered = { threadCovered = it },
                        onProject = syncProject,
                    )
                }
            }
            entry<SettingsKey> {
                SettingsScreen(
                    hub = hub,
                    themeChoice = themeChoice,
                    onChooseTheme = onChooseTheme,
                    fontScale = fontScale,
                    onChooseFontScale = onChooseFontScale,
                    appIcon = appIcon,
                    onChooseAppIcon = onChooseAppIcon,
                    onBack = back,
                )
            }
            entry<AddMacKey> {
                // Paired (even while rotated away): back to the drawer, showing the new Mac.
                val startedAt = rememberSaveable { hub.pairedSeq.value }
                val pairedSeq by hub.pairedSeq.collectAsStateWithLifecycle()
                LaunchedEffect(pairedSeq > startedAt) {
                    if (pairedSeq > startedAt) {
                        if (backStack.lastOrNull() == AddMacKey) back()
                        pane.animateTo(true)
                    }
                }
                PairScreen(
                    hub,
                    appIcon = appIcon,
                    onClose = {
                        hub.cancelPairing()
                        back()
                    },
                )
            }
            entry<NewThreadKey>(metadata = modalMetadata) { key ->
                val machine = hub.machine(key.hostId)
                if (machine != null) {
                    CompositionLocalProvider(LocalHostId provides key.hostId) {
                        NewThreadScreen(
                            machine,
                            key.project,
                            onClose = back,
                            onStarted = { thread ->
                                // The new thread opens over its project's hub.
                                if (backStack.lastOrNull() == key) back()
                                push(ThreadKey(key.hostId, thread))
                            },
                        )
                    }
                }
            }
        },
    )
}

/**
 * A conversation pushed over its project's hub, with the thread's own panels
 * (Agents, Background…) in a right-hand pane when it has any: beside it on
 * wide screens, over it on phones. No drawer: Back returns to the hub.
 */
@Composable
private fun ThreadEntry(
    machine: Machine,
    threadId: String,
    onBack: () -> Unit,
    /** Whether the compact Panels pane covers the conversation (for notification suppression). */
    onCovered: (Boolean) -> Unit,
    /** The listed project the thread belongs to, once known: the hub under it shows that. */
    onProject: (OpenProject) -> Unit,
) {
    val threads by machine.threads.collectAsStateWithLifecycle()
    val projects by machine.projects.collectAsStateWithLifecycle()
    val catalogLoaded by machine.catalogLoaded.collectAsStateWithLifecycle()
    val info = threads[threadId]
    val resolved = remember(info, projects) { resolveProjectForThread(info, projects) }
    LaunchedEffect(resolved) { resolved?.let { onProject(OpenProject(machine.hostId, it)) } }
    val projectPath = resolved ?: info?.project?.takeIf { it.isNotBlank() } ?: info?.cwd.orEmpty()
    val projectInfo = remember(projects, projectPath) { projects.firstOrNull { it.path == projectPath } }
    val projectName = projectInfo?.name
        ?: projectPath.trimEnd('/').substringAfterLast('/').ifBlank { projectPath }
    val allPanels by remember(machine, projectPath) { machine.panelsFor(projectPath) }.collectAsStateWithLifecycle()
    val threadPanels = remember(allPanels) { allPanels.filter { it.scope == PanelScope.THREAD } }
    val pane = rememberPaneState(initiallyOpen = false)
    val covered = !pane.sideBySide && pane.panelsOpen
    LaunchedEffect(covered) { onCovered(covered) }
    DisposableEffect(Unit) { onDispose { onCovered(false) } }
    CompositionLocalProvider(LocalHostId provides machine.hostId) {
        SlidingPane(
            state = pane,
            backOpensDrawer = false,
            canOpenPanels = threadPanels.isNotEmpty(),
            hasDrawer = false,
            panels = {
                if (projectPath.isNotEmpty()) {
                    val panelsKey = "${machine.hostId}:${machine.instanceId}:$projectPath"
                    key(panelsKey) {
                        val panelsVm = viewModel(key = "panels:$panelsKey") { PanelsViewModel(machine, projectPath) }
                        PanelsPane(
                            machine = machine,
                            projectName = projectName,
                            projectInfo = projectInfo,
                            threadId = threadId,
                            panels = threadPanels,
                            catalogLoaded = catalogLoaded,
                            host = panelsVm.host,
                            onClose = { pane.animatePanels(false) },
                        )
                    }
                }
            },
        ) {
            ThreadScreen(
                machine,
                threadId,
                onBack = onBack,
                showNotices = true,
                panelsAvailable = threadPanels.isNotEmpty(),
                panelsOpen = pane.panelsOpen,
                onTogglePanels = if (threadPanels.isNotEmpty()) pane::togglePanels else null,
            )
        }
    }
}

/** The Keystore didn't answer at start: the pairing is kept, try again. */
@Composable
private fun KeyProblem(message: String, onRetry: () -> Unit, onForget: () -> Unit) {
    val colors = HalTheme.colors
    var confirm by remember { mutableStateOf(false) }
    if (confirm) {
        AlertDialog(
            onDismissRequest = { confirm = false },
            containerColor = colors.menuBg,
            titleContentColor = colors.text,
            textContentColor = colors.textMuted,
            shape = RoundedCornerShape(12.dp),
            title = { Text(stringResource(R.string.key_problem_forget_title)) },
            text = { Text(stringResource(R.string.key_problem_forget_body)) },
            confirmButton = {
                TextButton(onClick = {
                    confirm = false
                    onForget()
                }) { Text(stringResource(R.string.action_pair_again), color = colors.danger) }
            },
            dismissButton = {
                TextButton(onClick = { confirm = false }) {
                    Text(stringResource(R.string.action_cancel), color = colors.textMuted)
                }
            },
        )
    }
    Box(Modifier.fillMaxSize().halCanvasBackground(colors)) {
        Column(
            Modifier.fillMaxSize().padding(32.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp, Alignment.CenterVertically),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Text(
                stringResource(R.string.key_problem_title),
                style = MaterialTheme.typography.titleLarge,
                color = colors.text,
            )
            Text(
                stringResource(R.string.key_problem_body, message),
                style = MaterialTheme.typography.bodyMedium,
                color = colors.textMuted,
                textAlign = TextAlign.Center,
            )
            Button(onClick = onRetry, shape = RoundedCornerShape(8.dp)) {
                Text(stringResource(R.string.action_retry))
            }
            TextButton(onClick = { confirm = true }) {
                Text(stringResource(R.string.action_pair_again), color = colors.textMuted)
            }
        }
    }
}
