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
import com.halicarnassus.android.data.Startup
import kotlinx.serialization.Serializable

/** The drawer with the conversation over it. */
@Serializable
data object HomeKey : NavKey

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
 * Pairing until a Mac is paired, then the drawer (Macs, projects, threads)
 * with the conversation over it, plus New thread, Settings and pairing
 * another Mac above them.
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
    val drawerPrefs = (LocalContext.current.applicationContext as HalApp).drawerPrefs
    val backStack = rememberNavBackStack(HomeKey)
    val back: () -> Unit = { if (backStack.size > 1) backStack.removeAt(backStack.lastIndex) }
    // The conversation or full-screen app-wide panel on screen: nothing yet, so
    // the drawer starts open.
    var openHost by rememberSaveable { mutableStateOf<String?>(null) }
    var openThread by rememberSaveable { mutableStateOf<String?>(null) }
    var openPanelShow by rememberSaveable { mutableStateOf<String?>(null) }
    var openPanelTitle by rememberSaveable { mutableStateOf<String?>(null) }
    val current = openHost?.let { host -> openThread?.let { OpenThread(host, it) } }
    val currentPanel = openHost?.let { host ->
        openPanelShow?.let { show -> OpenAppPanel(host, show, openPanelTitle.orEmpty()) }
    }
    val pane = rememberPaneState(initiallyOpen = true)
    val show: (OpenThread) -> Unit = {
        openHost = it.hostId
        openThread = it.thread
        openPanelShow = null
        openPanelTitle = null
        pane.animateDrawer(false)
        if (!pane.sideBySide) pane.animatePanels(false)
    }
    val showPanel: (OpenAppPanel) -> Unit = {
        openHost = it.hostId
        openThread = null
        openPanelShow = it.show
        openPanelTitle = it.title
        pane.animateDrawer(false)
        pane.animatePanels(false)
    }
    // A Mac unpaired: its conversation, panels and screens go with it.
    LaunchedEffect(machines) {
        val ids = machines.map { it.hostId }.toSet()
        if (openHost != null && openHost !in ids) {
            openHost = null
            openThread = null
            openPanelShow = null
            openPanelTitle = null
            pane.animatePanels(false)
            pane.animateDrawer(true)
        }
        backStack.removeAll { it is NewThreadKey && it.hostId !in ids }
        drawerPrefs.retainHosts(ids)
    }
    // Tapping a notification opens its Mac and thread directly.
    val pendingOpen by hub.pendingOpenThread.collectAsStateWithLifecycle()
    LaunchedEffect(pendingOpen, machines) {
        val (hostId, threadId) = pendingOpen ?: return@LaunchedEffect
        if (machines.any { it.hostId == hostId }) {
            while (backStack.size > 1) backStack.removeAt(backStack.lastIndex)
            hub.select(hostId)
            show(OpenThread(hostId, threadId))
            hub.notifications.cancelThread(hostId, threadId)
            hub.consumeOpenThread()
        } else if (machines.isNotEmpty()) {
            hub.consumeOpenThread()
        }
    }
    // Tell the Hub which thread is actually on screen so alerts for it are suppressed.
    val threadCovered = pane.open || (!pane.sideBySide && pane.panelsOpen)
    val visibleOnScreen = if (backStack.lastOrNull() == HomeKey && !threadCovered) current else null
    LaunchedEffect(visibleOnScreen) {
        hub.setOnScreenThread(visibleOnScreen?.hostId, visibleOnScreen?.thread)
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
                val shown = current?.takeIf { machines.any { m -> m.hostId == it.hostId } }
                val shownPanel = currentPanel?.takeIf { machines.any { m -> m.hostId == it.hostId } }
                val thread = shown?.let { open -> hub.machine(open.hostId)?.let { it to open.thread } }
                val appPanel = shownPanel?.let { open -> hub.machine(open.hostId)?.let { it to open } }
                // Resolve the open thread's project so the Panels pane and top-bar dot match it.
                val threadMachine = thread?.first
                val threadId = thread?.second
                val threadMap = threadMachine?.threads?.collectAsStateWithLifecycle()?.value.orEmpty()
                val projectList = threadMachine?.projects?.collectAsStateWithLifecycle()?.value.orEmpty()
                val catalogLoaded = threadMachine?.catalogLoaded?.collectAsStateWithLifecycle()?.value ?: false
                val activeThreadInfo = threadId?.let { threadMap[it] }
                val projectPath = activeThreadInfo?.project?.takeIf { it.isNotBlank() }
                    ?: activeThreadInfo?.cwd.orEmpty()
                val projectInfo = remember(projectList, projectPath) {
                    projectList.firstOrNull { it.path == projectPath }
                }
                val projectName = projectInfo?.name
                    ?: projectPath.trimEnd('/').substringAfterLast('/').ifBlank { projectPath }
                val projectPanels = remember(threadMachine, projectPath) {
                    threadMachine?.panelsFor(projectPath)
                }?.collectAsStateWithLifecycle()?.value.orEmpty()
                // The foreground screen's ViewModels (open thread or full-screen app panel).
                val paneStore: ScopedStore = viewModel(key = "pane")
                // The Panels pane's ViewModels, kept across rotation and same-project thread switches.
                val panelsStore: ScopedStore = viewModel(key = "panels")
                val panelsKey = threadMachine?.let { m ->
                    if (projectPath.isNotEmpty()) "${m.hostId}:${m.instanceId}:$projectPath" else null
                }
                panelsStore.use(panelsKey)

                SlidingPane(
                    state = pane,
                    backOpensDrawer = shown != null || shownPanel != null,
                    canOpenPanels = thread != null,
                    drawer = {
                        MachinesDrawer(
                            machines = machines,
                            active = active,
                            current = current,
                            currentPanel = currentPanel,
                            drawerPrefs = drawerPrefs,
                            onSelectMac = hub::select,
                            onOpenThread = show,
                            onOpenPanel = showPanel,
                            onNewThread = { host, project -> backStack.add(NewThreadKey(host, project)) },
                            onAddMac = { backStack.add(AddMacKey) },
                            onOpenSettings = { backStack.add(SettingsKey) },
                            showNotices = pane.open,
                        )
                    },
                    panels = {
                        if (threadMachine != null && panelsKey != null) {
                            key(panelsKey) {
                                CompositionLocalProvider(
                                    LocalViewModelStoreOwner provides panelsStore,
                                    LocalHostId provides threadMachine.hostId,
                                ) {
                                    val panelsVm = viewModel(key = panelsKey) {
                                        PanelsViewModel(threadMachine, projectPath)
                                    }
                                    PanelsPane(
                                        machine = threadMachine,
                                        projectName = projectName,
                                        projectInfo = projectInfo,
                                        threadId = threadId,
                                        panels = projectPanels,
                                        catalogLoaded = catalogLoaded,
                                        host = panelsVm.host,
                                        onClose = { pane.animatePanels(false) },
                                    )
                                }
                            }
                        }
                    },
                ) {
                    // The Machine too: a Mac paired again gets a new one, and its
                    // foreground screen new ViewModels.
                    val key = when {
                        thread != null -> {
                            val (machine, id) = thread
                            "thread:${machine.hostId}:${machine.instanceId}:$id"
                        }
                        appPanel != null -> {
                            val (machine, open) = appPanel
                            "app-panel:${machine.hostId}:${machine.instanceId}:${open.show}"
                        }
                        else -> null
                    }
                    paneStore.use(key)
                    when {
                        thread != null -> {
                            val (machine, id) = thread
                            key(key) {
                                CompositionLocalProvider(
                                    LocalViewModelStoreOwner provides paneStore,
                                    LocalHostId provides machine.hostId,
                                ) {
                                    ThreadScreen(
                                        machine,
                                        id,
                                        onOpenDrawer = { pane.animateDrawer(true) },
                                        showNotices = !pane.open,
                                        panelsAvailable = projectPanels.isNotEmpty(),
                                        panelsOpen = pane.panelsOpen,
                                        onTogglePanels = { pane.togglePanels() },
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
                        else -> NoThreadPane(onOpenDrawer = { pane.animateDrawer(true) })
                    }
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
                                // The new thread shows in the pane; back goes to the drawer.
                                back()
                                show(OpenThread(key.hostId, thread))
                            },
                        )
                    }
                }
            }
        },
    )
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
