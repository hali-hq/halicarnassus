package com.halicarnassus.android.ui

import androidx.activity.compose.BackHandler
import androidx.compose.animation.core.animate
import androidx.compose.animation.core.spring
import androidx.compose.foundation.layout.offset
import androidx.compose.runtime.Stable
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.draw.drawWithContent
import kotlin.math.roundToInt
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.nestedscroll.NestedScrollConnection
import androidx.compose.ui.input.nestedscroll.NestedScrollSource
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.semantics.paneTitle
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.Velocity
import com.halicarnassus.core.PanelInfo
import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.ThreadInfo
import java.util.UUID
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.UriHandler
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
import org.json.JSONObject

/**
 * The Project Hub, with the open conversation or new-thread draft sliding
 * over it, the Projects drawer over both, or a full-screen app panel.
 */
@Serializable
data object HomeKey : NavKey

@Serializable
data object SettingsKey : NavKey

/** At a glance over every paired computer. */
@Serializable
data object GlanceKey : NavKey

@Serializable
private data class LinkedThread(val hostId: String, val threadId: String) : NavKey

@Serializable
internal data class LinkedIssue(val hostId: String, val project: String, val repo: String, val number: Int) : NavKey {
    val props get() = mapOf("repo" to repo, "issue" to number)
}

private const val ISSUES_PANEL = "panel:hal.github-pr/phone-issues"

/** Pairing another Mac. */
@Serializable
data object AddMacKey : NavKey

/** What slides over the Project Hub: a conversation, or a new thread being drafted. */
sealed interface OpenForeground {
    val hostId: String

    data class Thread(override val hostId: String, val threadId: String) : OpenForeground

    data class NewThread(override val hostId: String, val project: String, val draftId: String) : OpenForeground

    /** An archived thread, read only, at the archiving [archiveGen] it was listed with. */
    data class Archived(
        override val hostId: String,
        val threadId: String,
        val archiveGen: ULong,
        val title: String?,
        /** Unix seconds. */
        val archivedAt: Long?,
        val project: String,
    ) : OpenForeground
}

private const val SEP = '\u001F'

/** [OpenForeground] as one string, to save with the screen's state. */
internal fun encodeForeground(f: OpenForeground?): String? = when (f) {
    null -> null
    is OpenForeground.Thread -> listOf("t", f.hostId, f.threadId).joinToString(SEP.toString())
    is OpenForeground.NewThread -> listOf("n", f.hostId, f.project, f.draftId).joinToString(SEP.toString())
    is OpenForeground.Archived -> listOf(
        "a",
        f.hostId,
        f.threadId,
        f.archiveGen.toString(),
        f.archivedAt?.toString().orEmpty(),
        f.project,
        // Last, and never with the separator in it: a title is the user's text.
        f.title?.replace(SEP, ' ') ?: "\u0000",
    ).joinToString(SEP.toString())
}

internal fun decodeForeground(s: String?): OpenForeground? {
    val parts = s?.split(SEP) ?: return null
    return when {
        parts.size == 3 && parts[0] == "t" -> OpenForeground.Thread(parts[1], parts[2])
        parts.size == 4 && parts[0] == "n" -> OpenForeground.NewThread(parts[1], parts[2], parts[3])
        parts.size == 7 && parts[0] == "a" -> parts[3].toULongOrNull()?.let { gen ->
            OpenForeground.Archived(
                hostId = parts[1],
                threadId = parts[2],
                archiveGen = gen,
                title = parts[6].takeIf { it != "\u0000" },
                archivedAt = parts[4].toLongOrNull(),
                project = parts[5],
            )
        }
        else -> null
    }
}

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
 * Pairing until a Mac is paired, then a project's hub with the open thread
 * or new-thread draft sliding over it and the Projects drawer (Macs, threads
 * needing input, app panels, projects) over both, and Settings and pairing
 * another Mac pushed above them.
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
    val app = LocalContext.current.applicationContext as HalApp
    val tabPrefs = app.projectTabPrefs
    val draftStore = app.drafts
    val scope = rememberCoroutineScope()
    val backStack = rememberNavBackStack(HomeKey)
    val back: () -> Unit = { if (backStack.size > 1) backStack.removeAt(backStack.lastIndex) }
    // The Project Hub under everything: the project last opened on this Mac,
    // else nothing yet, so the Projects drawer starts open.
    val lastProject = remember { active?.let { host -> tabPrefs.lastProject(host)?.let { OpenProject(host, it) } } }
    var openHost by rememberSaveable { mutableStateOf(lastProject?.hostId) }
    var openProject by rememberSaveable { mutableStateOf(lastProject?.path) }
    // A full-screen app-wide panel over the hub, from the Projects drawer.
    var panelHost by rememberSaveable { mutableStateOf<String?>(null) }
    var panelShow by rememberSaveable { mutableStateOf<String?>(null) }
    var panelTitle by rememberSaveable { mutableStateOf<String?>(null) }
    // A link's panel (a pull request, say): its props, project and link.
    var panelProps by rememberSaveable { mutableStateOf<String?>(null) }
    var panelProject by rememberSaveable { mutableStateOf<String?>(null) }
    var panelLink by rememberSaveable { mutableStateOf<String?>(null) }
    // The conversation or new-thread draft sliding over the hub.
    var foregroundCode by rememberSaveable { mutableStateOf<String?>(null) }
    val foreground = remember(foregroundCode) { decodeForeground(foregroundCode) }
    var showProjects by rememberSaveable { mutableStateOf(lastProject == null) }
    val projectsReveal = remember(scope) { HubReveal(scope) { showProjects = it } }
    // Whether the open new-thread draft has nothing in it (`null`: not known yet).
    // Whether the open new thread holds what its saved draft can't (photos, a
    // start under way), so it stays open beside the hub (`null`: not known yet).
    var newThreadStaysOpen by remember { mutableStateOf<Boolean?>(null) }
    val currentProject = openHost?.let { host -> openProject?.let { OpenProject(host, it) } }
    val currentPanel = panelHost?.let { host ->
        panelShow?.let { show ->
            OpenAppPanel(host, show, panelTitle.orEmpty(), panelProps ?: "{}", panelProject, panelLink)
        }
    }
    // The drawer side is the hub: open (revealed) whenever nothing is in front of it.
    val pane = rememberPaneState(initiallyOpen = true)

    val setForeground: (OpenForeground?) -> Unit = {
        if (encodeForeground(it) != foregroundCode) newThreadStaysOpen = null
        foregroundCode = encodeForeground(it)
    }
    val setProject: (OpenProject) -> Unit = {
        openHost = it.hostId
        openProject = it.path
        tabPrefs.setLastProject(it.hostId, it.path)
    }
    val closePanel = {
        panelHost = null
        panelShow = null
        panelTitle = null
        panelProps = null
        panelProject = null
        panelLink = null
    }
    // Picked in the Projects screen: that project's hub slides in from the right.
    val showProject: (OpenProject) -> Unit = {
        showProjects = false
        closePanel()
        if (currentProject != it) {
            setProject(it)
            setForeground(null)
        } else if (!pane.drawerOpen) {
            pane.animateDrawer(true)
        }
    }
    val showPanel: (OpenAppPanel) -> Unit = {
        panelHost = it.hostId
        panelShow = it.show
        panelTitle = it.title
        panelProps = it.props
        panelProject = it.project
        panelLink = it.link
    }
    val openForeground: (OpenForeground) -> Unit = {
        val fromProjects = showProjects
        showProjects = false
        closePanel()
        if (!pane.sideBySide && pane.panelsOpen) pane.animatePanels(false)
        while (backStack.size > 1) backStack.removeAt(backStack.lastIndex)
        setForeground(it)
        when {
            fromProjects -> pane.snapToContent()
            // Wide/Fold screens keep the docked left Hub open beside the conversation so
            // switching threads from the list stays side-by-side.
            pane.sideBySide -> Unit
            else -> pane.showContent()
        }
    }
    // A thread over its project's hub. [project] is a listed project's path,
    // or `null` to leave the hub be until [ThreadForeground] knows it.
    val showThread: (OpenThread, String?) -> Unit = { open, project ->
        hub.select(open.hostId)
        if (project != null) setProject(OpenProject(open.hostId, project))
        openForeground(OpenForeground.Thread(open.hostId, open.thread))
    }
    // The hub under a thread follows the thread's project once it's known
    // (a notification can open a thread before its Mac has listed it).
    // Only when it changes: coming back to the hub (after pairing another Mac,
    // say) mustn't switch the drawer back to this thread's Mac.
    val syncProject: (OpenProject) -> Unit = {
        if (openHost != it.hostId || openProject != it.path) {
            hub.select(it.hostId)
            setProject(it)
        }
    }
    // Slide the foreground away to the hub, then let it go.
    val closeForeground: () -> Unit = {
        if (openProject == null || pane.drawerWidth == 0f) {
            setForeground(null)
            showProjects = true
        } else {
            val closing = foregroundCode
            pane.animateDrawer(true)
            scope.launch {
                snapshotFlow { !pane.drawerOpen || pane.drawerOffset >= pane.drawerWidth }.first { it }
                if (foregroundCode == closing && pane.drawerOpen) setForeground(null)
            }
        }
    }
    val discardDraft: (String) -> Unit = { id ->
        draftStore.deleteNewThreadDraft(id)
        val open = foreground as? OpenForeground.NewThread
        if (open?.draftId == id) closeForeground()
    }
    // On compact screens, a new thread slid away to the hub closes once it's out of
    // the way: its text is saved, and listed at the top of the threads to pick up again.
    // On wide screens the hub docks beside the draft, so keep the draft open.
    val openNew = foreground as? OpenForeground.NewThread
    LaunchedEffect(openNew, newThreadStaysOpen, pane.drawerOpen, pane.sideBySide) {
        if (openNew != null && newThreadStaysOpen == false && !pane.sideBySide && pane.drawerOpen) {
            snapshotFlow { !pane.sideBySide && pane.drawerOffset >= pane.drawerWidth }.first { it }
            if (!pane.sideBySide && pane.drawerOpen) setForeground(null)
        }
    }
    // A Mac unpaired: its hub, panels, threads, drafts and screens go with it.
    LaunchedEffect(machines) {
        val ids = machines.map { it.hostId }.toSet()
        // Its project goes; the filler below opens another computer's.
        if (openHost != null && openHost !in ids) {
            openHost = null
            openProject = null
        }
        if (panelHost != null && panelHost !in ids) closePanel()
        if (foreground != null && foreground.hostId !in ids) setForeground(null)
        // (The last Mac unpaired is handled by HalApp's unpair hook, as this goes with it.)
        if (ids.isNotEmpty()) {
            tabPrefs.retainHosts(ids)
            draftStore.retainHosts(ids)
        }
    }
    // The open project went from its Mac (or a remembered one no longer exists).
    val hubMachine = openHost?.let { host -> machines.firstOrNull { it.hostId == host } }
    val hubProjects = hubMachine?.projects?.collectAsStateWithLifecycle()?.value.orEmpty()
    LaunchedEffect(hubMachine, hubProjects, openProject) {
        val path = openProject ?: return@LaunchedEffect
        // The computer's list as it is now: just after a pick on another computer,
        // [hubProjects] still holds the old computer's for a frame, and the pick
        // would read as gone, so the first project opened instead.
        val listed = hubMachine?.projects?.value.orEmpty()
        if (listed.isNotEmpty() && listed.none { it.path == path }) {
            openHost?.let { tabPrefs.setLastProject(it, null) }
            openProject = null
            // The filler below opens the next project in its place.
            if (foreground == null || (!pane.sideBySide && pane.drawerOpen)) setForeground(null)
        }
    }
    // The project a computer opens on: its last one while it's still listed
    // (or before the list has come), else its first.
    val projectToOpen: (Machine) -> String? = { m ->
        defaultProject(tabPrefs.lastProject(m.hostId), m.projects.value.map { it.path })
    }
    // There's always a project open (#591): with none (a cold start, the
    // project removed, its computer forgotten), the chosen computer's opens.
    // Only a computer with no projects at all leaves the Projects screen empty.
    // A notice's computer whose projects hadn't come yet: its Projects screen
    // shows until the filler opens one of that computer's, then the hub.
    var leaveProjectsFor by remember { mutableStateOf<String?>(null) }
    val chosenMachine = machines.firstOrNull { it.hostId == active }
    val chosenProjects = chosenMachine?.projects?.collectAsStateWithLifecycle()?.value
    LaunchedEffect(chosenMachine, chosenProjects, openHost, openProject) {
        val m = chosenMachine ?: return@LaunchedEffect
        // Another computer picked since the notice: its Projects screen stays.
        if (leaveProjectsFor != m.hostId) leaveProjectsFor = null
        if (openProject != null && machines.any { it.hostId == openHost }) {
            leaveProjectsFor = null // a project picked meanwhile
            return@LaunchedEffect
        }
        projectToOpen(m)?.let {
            setProject(OpenProject(m.hostId, it))
            if (leaveProjectsFor == m.hostId) showProjects = false
            leaveProjectsFor = null
        }
    }
    // Tapping a notification opens its Mac and thread directly, or with no
    // thread (an approval waiting on that computer), that computer's project.
    val pendingOpen by hub.pendingOpenThread.collectAsStateWithLifecycle()
    LaunchedEffect(pendingOpen, machines) {
        val (hostId, threadId) = pendingOpen ?: return@LaunchedEffect
        val machine = machines.firstOrNull { it.hostId == hostId }
        if (machine != null) {
            if (threadId.isBlank()) {
                hub.select(hostId)
                closePanel()
                // Over Settings or pairing too, as a thread opens.
                while (backStack.size > 1) backStack.removeAt(backStack.lastIndex)
                // Its last project (else its first) in place of what was open (#591).
                setForeground(null)
                val project = projectToOpen(machine)
                if (project != null) {
                    setProject(OpenProject(hostId, project))
                    showProjects = false
                } else {
                    // Its projects haven't come yet: the filler opens one and leaves Projects.
                    openHost = null
                    openProject = null
                    showProjects = true
                    leaveProjectsFor = hostId
                }
            } else {
                val project = resolveProjectForThread(machine.threads.value[threadId], machine.projects.value)
                showThread(OpenThread(hostId, threadId), project)
            }
            hub.notifications.cancelThread(hostId, threadId)
            hub.consumeOpenThread()
        } else if (machines.isNotEmpty()) {
            hub.consumeOpenThread()
        }
    }
    // A tapped web link a Mac plugin shows itself (a pull request): its panel, full
    // screen over what's open, in the project on screen when the panel serves it.
    val pendingLink by hub.pendingLink.collectAsStateWithLifecycle()
    LaunchedEffect(pendingLink, machines) {
        val link = pendingLink ?: return@LaunchedEffect
        val machine = machines.firstOrNull { it.hostId == link.hostId }
        if (machine == null) {
            if (machines.isNotEmpty()) hub.consumeLink()
            return@LaunchedEffect
        }
        hub.consumeLink()
        val found = machine.linkPanel(link.url)
        val here = currentProject?.takeIf { it.hostId == machine.hostId }?.path
        val project = found?.let { linkPanelProject(it.panel, here, machine.projects.value.map { p -> p.path }) }
        if (found == null || (found.panel.scope == PanelScope.PROJECT && project == null)) {
            hub.openInBrowser(link.url)
        } else {
            showPanel(
                OpenAppPanel(
                    hostId = machine.hostId,
                    show = found.panel.show,
                    title = found.panel.title,
                    props = found.props,
                    project = project,
                    link = link.url,
                ),
            )
        }
    }
    // Keep the hub layer mounted whenever a project OR a foreground thread is open
    // (e.g. a notification tap before the Mac lists the project, or a removed project).
    val projectOpen = currentProject?.let { open -> hub.machine(open.hostId)?.let { it to open.path } }
    val fgMachine = foreground?.let { hub.machine(it.hostId) }
    val hasHub = projectOpen != null || fgMachine != null
    val projectsShowing = showProjects || !hasHub

    // Tell the Hub which thread is actually on screen so alerts for it are
    // suppressed: the foreground one, unless something covers it.
    val openThread = foreground as? OpenForeground.Thread
    val threadOnScreen = openThread?.takeIf {
        pendingOpen == null &&
            backStack.lastOrNull() == HomeKey && !projectsShowing && currentPanel == null &&
            (pane.sideBySide || (!pane.drawerOpen && !pane.panelsOpen))
    }
    val linked = backStack.lastOrNull() as? LinkedThread
    LaunchedEffect(threadOnScreen, linked) {
        hub.setOnScreenThread(linked?.hostId ?: threadOnScreen?.hostId, linked?.threadId ?: threadOnScreen?.threadId)
    }
    DisposableEffect(Unit) {
        onDispose { hub.setOnScreenThread(null, null) }
    }

    // Web links tapped anywhere (messages, panels) open in the panel of a Mac plugin
    // that shows such links itself, as on the Mac; others in the browser.
    val linkHost by rememberUpdatedState(
        currentPanel?.hostId ?: if (projectsShowing) active else (foreground?.hostId ?: openHost),
    )
    val browser = LocalUriHandler.current
    val uriHandler = remember(hub, browser) {
        object : UriHandler {
            override fun openUri(uri: String) {
                val web = uri.startsWith("https://", ignoreCase = true) || uri.startsWith("http://", ignoreCase = true)
                if (web) hub.openLink(linkHost, uri) else browser.openUri(uri)
            }
        }
    }
    // Keep the original screen and its ViewModels (including unsent photos)
    // on the navigation stack while following a mention, even across projects.
    fun openMention(machine: Machine, project: String?, target: Mention) {
        when (target) {
            is Mention.Thread -> {
                val key = LinkedThread(machine.hostId, target.id)
                val previous = if (key.hostId == openThread?.hostId && key.threadId == openThread.threadId) 0
                    else backStack.indexOf(key)
                when {
                    previous >= 0 -> while (backStack.lastIndex > previous) back()
                    target.id in machine.threads.value -> backStack.add(key)
                    else -> android.widget.Toast.makeText(app, R.string.mention_missing, android.widget.Toast.LENGTH_SHORT).show()
                }
            }
            is Mention.Issue -> {
                if (project != null && machine.hasPanel(project, ISSUES_PANEL)) {
                    backStack.add(LinkedIssue(machine.hostId, project, target.repo, target.number))
                } else {
                    hub.openInBrowser(target.url)
                }
            }
        }
    }
    CompositionLocalProvider(LocalUriHandler provides uriHandler) {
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
                    // The screens' ViewModels: the Projects screen's app panels,
                    // the hub's (with its mounted project panels), the foreground's
                    // and a link panel's, each emptied when what it shows changes.
                    // The Machine too: a Mac paired again gets a new one, and its
                    // screens new ViewModels.
                    val projectsPanelsStore: ScopedStore = viewModel(key = "projects-panels")
                    val hubStore: ScopedStore = viewModel(key = "pane")
                    val fgStore: ScopedStore = viewModel(key = "foreground")
                    val panelStore: ScopedStore = viewModel(key = "app-panel")
                    val activeMachine = active?.let { hub.machine(it) }
                    val appPanel = currentPanel?.let { open -> hub.machine(open.hostId)?.let { it to open } }
                    val projectsPanelsKey = activeMachine?.let { "projects-panels:${it.hostId}:${it.instanceId}" }
                    val hubKey = projectOpen?.let { (machine, path) -> "hub:${machine.hostId}:${machine.instanceId}:$path" }
                    val fgKey = fgMachine?.let { "${it.instanceId}:$foregroundCode" }
                    val panelKey = appPanel?.let { (machine, open) ->
                        "app-panel:${machine.hostId}:${machine.instanceId}:${open.show}:${open.project.orEmpty()}:${open.link.orEmpty()}"
                    }
                    projectsPanelsStore.use(projectsPanelsKey)
                    hubStore.use(hubKey)
                    fgStore.use(fgKey)
                    panelStore.use(panelKey)
                    val saveable = rememberSaveableStateHolder()
                    val canSwipeToHub = (projectOpen != null && currentProject.hostId == active) ||
                        (projectOpen == null && fgMachine != null && fgMachine.hostId == active)

                    Box(Modifier.fillMaxSize()) {
                        // Registered before HomePane so an in-panel detail back button in ProjectHubScreen
                        // wins over returning to Projects, and Projects itself has no BackHandler so Back exits.
                        BackHandler(
                            enabled = !projectsShowing && appPanel == null && hasHub &&
                                (pane.drawerOpen || (projectOpen == null && (pane.sideBySide || !pane.panelsOpen))),
                        ) {
                            showProjects = true
                        }
                        Box(Modifier.fillMaxSize().then(if (appPanel != null) Hidden else Modifier)) {
                            CompositionLocalProvider(
                                LocalSurfaceVisible provides (LocalSurfaceVisible.current && appPanel == null),
                                LocalOpenMention provides rememberMentionHandler { target ->
                                    if (fgMachine != null) {
                                        val project = when (foreground) {
                                            is OpenForeground.Thread -> fgMachine.threads.value[foreground.threadId]?.project
                                            is OpenForeground.NewThread -> foreground.project
                                            else -> currentProject?.path
                                        }
                                        openMention(fgMachine, project, target)
                                    }
                                },
                            ) {
                                ProjectsStack(
                                    visible = projectsShowing,
                                    hasHub = hasHub,
                                    canSwipeToHub = canSwipeToHub,
                                    reveal = projectsReveal,
                                    projects = {
                                        val appPanelsHost = activeMachine?.let { m ->
                                            viewModel(
                                                viewModelStoreOwner = projectsPanelsStore,
                                                key = projectsPanelsKey,
                                            ) { PanelsViewModel(m, project = null) }.host
                                        }
                                        MachinesDrawer(
                                            machines = machines,
                                            active = active,
                                            currentProject = currentProject,
                                            tabPrefs = tabPrefs,
                                            panelsHost = appPanelsHost,
                                            onSelectMac = hub::select,
                                            onOpenProject = showProject,
                                            onOpenThread = showThread,
                                            onAddMac = { backStack.add(AddMacKey) },
                                            onOpenSettings = { backStack.add(SettingsKey) },
                                            onOpenGlance = { backStack.add(GlanceKey) },
                                            showNotices = projectsShowing && appPanel == null,
                                        )
                                    },
                                    hub = {
                                        saveable.SaveableStateProvider("home") {
                                            HomePane(
                                                pane = pane,
                                                machines = machines,
                                                projectOpen = projectOpen,
                                                hubKey = hubKey,
                                                hubStore = hubStore,
                                                foreground = foreground.takeIf { fgMachine != null },
                                                fgMachine = fgMachine,
                                                fgKey = fgKey,
                                                fgStore = fgStore,
                                                showProjects = projectsShowing || appPanel != null,
                                                draftStore = draftStore,
                                                tabPrefs = tabPrefs,
                                                onOpenProjects = { showProjects = true },
                                                projectsPull = projectsReveal,
                                                onOpenThread = showThread,
                                                onOpenForeground = openForeground,
                                                onDiscardDraft = discardDraft,
                                                onCloseForeground = closeForeground,
                                                onStarted = { host, thread -> setForeground(OpenForeground.Thread(host, thread)) },
                                                onNewThreadStaysOpen = { newThreadStaysOpen = it },
                                                onProject = syncProject,
                                            )
                                        }
                                    },
                                )
                            }
                        }
                        if (appPanel != null) {
                            val (machine, open) = appPanel
                            // Registered before AppPanelScreen so an in-panel detail back
                            // button wins over closing the link panel.
                            BackHandler(onBack = closePanel)
                            key(panelKey) {
                                CompositionLocalProvider(
                                    LocalViewModelStoreOwner provides panelStore,
                                    LocalHostId provides machine.hostId,
                                ) {
                                    AppPanelScreen(
                                        machine = machine,
                                        show = open.show,
                                        fallbackTitle = open.title,
                                        showMacName = machines.size > 1,
                                        showNotices = true,
                                        props = open.props,
                                        project = open.project,
                                        onClose = closePanel,
                                    )
                                }
                            }
                        }
                    }
                }
                entry<LinkedThread> { link ->
                    val machine = hub.machine(link.hostId)
                    if (machine == null) {
                        LaunchedEffect(link) { back() }
                    } else {
                        val open = rememberMentionHandler {
                            openMention(machine, machine.threads.value[link.threadId]?.project, it)
                        }
                        CompositionLocalProvider(LocalHostId provides link.hostId, LocalOpenMention provides open) {
                            ThreadScreen(
                                machine, link.threadId, onBack = back, onArchived = back, backLabel = R.string.action_back,
                                onOpenThread = { open(Mention.Thread(it, "", "")) },
                            )
                        }
                    }
                }
                entry<LinkedIssue> { issue ->
                    val machine = hub.machine(issue.hostId)
                    if (machine == null) {
                        LaunchedEffect(issue) { back() }
                    } else {
                        CompositionLocalProvider(LocalHostId provides issue.hostId) {
                            AppPanelScreen(
                                machine, ISSUES_PANEL, stringResource(R.string.mention_issues), machines.size > 1,
                                project = issue.project,
                                props = JSONObject(issue.props).toString(),
                                onClose = back,
                            )
                        }
                    }
                }
                entry<GlanceKey> {
                    GlanceScreen(
                        machines = machines,
                        onBack = back,
                        onOpenThread = { open, project -> showThread(open, project) },
                    )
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
                            showProjects = true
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
            },
        )
    }
}

/**
 * The Project Hub, and over it (sliding, so a swipe right shows the hub
 * again with the foreground peeking at its edge) the open conversation with
 * its thread panels, or a new thread being drafted. With nothing open the hub
 * fills the screen.
 */
@Composable
private fun HomePane(
    pane: PaneState,
    machines: List<Machine>,
    projectOpen: Pair<Machine, String>?,
    hubKey: String?,
    hubStore: ScopedStore,
    foreground: OpenForeground?,
    fgMachine: Machine?,
    fgKey: String?,
    fgStore: ScopedStore,
    showProjects: Boolean,
    draftStore: DraftStore,
    tabPrefs: ProjectTabPrefs,
    onOpenProjects: () -> Unit,
    projectsPull: PastDrawer,
    onOpenThread: (OpenThread, String?) -> Unit,
    onOpenForeground: (OpenForeground) -> Unit,
    onDiscardDraft: (String) -> Unit,
    onCloseForeground: () -> Unit,
    onStarted: (hostId: String, thread: String) -> Unit,
    onNewThreadStaysOpen: (Boolean) -> Unit,
    onProject: (OpenProject) -> Unit,
) {
    // Tasks, Files and the hub's other tabs take the whole width: the open
    // conversation peeks beside the Threads tab only.
    var hubOnThreads by remember { mutableStateOf(true) }
    // The hub tab picked last (Threads or a panel), carried to the next project.
    var hubTab by rememberSaveable { mutableStateOf<String?>(null) }
    // The hub fully revealed (not mid-slide), so a conversation sliding away
    // over another tab finishes its slide before the tab takes the whole width.
    val hubSettledOpen by remember(pane) { derivedStateOf { pane.drawerOpen && pane.drawerOffset >= pane.drawerWidth } }
    // The foreground's saved state (a conversation's scroll), kept while another
    // hub tab hides it; let go when another thread or draft takes its place.
    val fgSaveable = rememberSaveableStateHolder()
    val shownFgKey = remember { arrayOfNulls<String>(1) }
    SideEffect {
        val before = shownFgKey[0]
        if (before != fgKey) {
            before?.let(fgSaveable::removeState)
            shownFgKey[0] = fgKey
        }
    }
    val hasContent = foreground != null && fgMachine != null &&
        (pane.sideBySide || !(hubSettledOpen && projectOpen != null && !hubOnThreads))
    // The foreground has slid fully in (or sits side-by-side): it may take focus.
    val settled by remember(pane) { derivedStateOf { pane.sideBySide || (!pane.drawerOpen && pane.drawerOffset == 0f) } }
    val threadPanels = if (foreground is OpenForeground.Thread && fgMachine != null) {
        key(fgKey) { rememberThreadPanels(fgMachine, foreground.threadId, onProject) }
    } else {
        null
    }
    SlidingPane(
        state = pane,
        backOpensDrawer = projectOpen != null,
        canOpenPanels = threadPanels?.panels?.isNotEmpty() == true,
        hasDrawer = projectOpen != null,
        hasContent = hasContent,
        fullWidthDrawer = true,
        handleBack = !showProjects,
        pastDrawer = projectsPull,
        showContentLabel = stringResource(
            if (foreground is OpenForeground.NewThread) R.string.action_back_to_draft else R.string.action_back_to_thread,
        ),
        drawer = {
            if (projectOpen != null) {
                val (machine, path) = projectOpen
                key(hubKey) {
                    CompositionLocalProvider(
                        LocalViewModelStoreOwner provides hubStore,
                        LocalHostId provides machine.hostId,
                    ) {
                        val hubVm = viewModel(key = hubKey) { PanelsViewModel(machine, path) }
                        val activeThreadId = (foreground as? OpenForeground.Thread)
                            ?.takeIf { it.hostId == machine.hostId }
                            ?.threadId
                        ProjectHubScreen(
                            machine = machine,
                            project = path,
                            showMacName = machines.size > 1,
                            tabPrefs = tabPrefs,
                            host = hubVm.host,
                            onOpenDrawer = onOpenProjects,
                            onOpenThread = { thread -> onOpenThread(OpenThread(machine.hostId, thread), path) },
                            onNewThread = {
                                onOpenForeground(OpenForeground.NewThread(machine.hostId, path, UUID.randomUUID().toString()))
                            },
                            activeThreadId = activeThreadId,
                            draftStore = draftStore,
                            onOpenDraft = { id -> onOpenForeground(OpenForeground.NewThread(machine.hostId, path, id)) },
                            onDiscardDraft = onDiscardDraft,
                            onRestoreDraft = { draftStore.setNewThreadDraft(it, revive = true) },
                            onThreadsTabShown = { hubOnThreads = it },
                            onOpenArchived = { thread ->
                                thread.archiveGen?.let { gen ->
                                    onOpenForeground(
                                        OpenForeground.Archived(machine.hostId, thread.id, gen, thread.title, thread.archivedAt, thread.project),
                                    )
                                }
                            },
                            onThreadArchived = { id ->
                                // The open conversation went to the archive: back to the hub.
                                if (activeThreadId == id) onCloseForeground()
                            },
                            carriedTab = hubTab,
                            onTabPicked = { hubTab = it },
                            docked = pane.sideBySide && hasContent,
                            visible = !showProjects && (!hasContent || pane.drawerOpen),
                            showNotices = !showProjects && (!hasContent || (!pane.sideBySide && pane.drawerOpen)),
                        )
                    }
                }
            }
        },
        panels = {
            val tp = threadPanels
            if (tp != null && fgMachine != null && foreground is OpenForeground.Thread && tp.projectPath.isNotEmpty()) {
                key(fgKey) {
                    CompositionLocalProvider(
                        LocalViewModelStoreOwner provides fgStore,
                        LocalHostId provides fgMachine.hostId,
                    ) {
                        val panelsVm = threadPanelsViewModel(fgMachine, tp.projectPath)
                        PanelsPane(
                            machine = fgMachine,
                            projectPath = tp.projectPath,
                            projectName = tp.projectName,
                            projectInfo = tp.projectInfo,
                            threadId = foreground.threadId,
                            panels = tp.panels,
                            catalogLoaded = tp.catalogLoaded,
                            tabPrefs = tabPrefs,
                            host = panelsVm.host,
                            onClose = { pane.animatePanels(false) },
                            docked = pane.sideBySide,
                            handleBack = !showProjects && !pane.sideBySide && pane.panelsOpen && !pane.drawerOpen,
                            visible = !showProjects && (pane.sideBySide || !pane.drawerOpen) && pane.panelsOpen,
                        )
                    }
                }
            }
        },
    ) {
        if (foreground != null && fgMachine != null && fgKey != null) {
            fgSaveable.SaveableStateProvider(fgKey) {
                CompositionLocalProvider(
                    LocalViewModelStoreOwner provides fgStore,
                    LocalHostId provides fgMachine.hostId,
                ) {
                    val dockedHub = pane.sideBySide && projectOpen != null
                    val fgBack: () -> Unit = when {
                        dockedHub -> pane::toggleDrawer
                        projectOpen != null -> ({ pane.animateDrawer(true) })
                        else -> onOpenProjects
                    }
                    when (foreground) {
                        is OpenForeground.Thread -> {
                            val tp = threadPanels
                            val available = tp?.panels?.isNotEmpty() == true
                            // The same per-project panels state the Panels pane draws from,
                            // so the header can pick its Subthreads tab.
                            val panelsHost = tp?.projectPath?.takeIf { it.isNotEmpty() }
                                ?.let { threadPanelsViewModel(fgMachine, it).host }
                            val hasSubthreadsTab = tp?.panels?.any { it.show == SUBTHREADS_PANEL } == true
                            ThreadScreen(
                                fgMachine,
                                foreground.threadId,
                                onBack = fgBack,
                                dockedHub = dockedHub,
                                hubOpen = pane.drawerOpen,
                                showNotices = !showProjects && (pane.sideBySide || !pane.drawerOpen),
                                panelsAvailable = available,
                                panelsOpen = pane.panelsOpen,
                                onTogglePanels = if (available) pane::togglePanels else null,
                                onOpenThread = { id ->
                                    val project = resolveProjectForThread(fgMachine.threads.value[id], fgMachine.projects.value)
                                    onOpenThread(OpenThread(fgMachine.hostId, id), project)
                                },
                                onArchived = onCloseForeground,
                                onOpenSubthreads = if (panelsHost != null && hasSubthreadsTab) {
                                    {
                                        panelsHost.selectedShow = SUBTHREADS_PANEL
                                        pane.animatePanels(true)
                                    }
                                } else {
                                    null
                                },
                            )
                        }
                        is OpenForeground.Archived -> ArchivedThreadScreen(
                            fgMachine,
                            threadId = foreground.threadId,
                            archiveGen = foreground.archiveGen,
                            title = foreground.title,
                            archivedAt = foreground.archivedAt,
                            project = foreground.project,
                            onBack = fgBack,
                            dockedHub = dockedHub,
                            hubOpen = pane.drawerOpen,
                            // Live again: the same thread, now followed, with its composer.
                            onRestored = { onStarted(fgMachine.hostId, foreground.threadId) },
                            onDeleted = onCloseForeground,
                            showNotices = !showProjects && (pane.sideBySide || !pane.drawerOpen),
                        )
                        is OpenForeground.NewThread -> NewThreadScreen(
                            fgMachine,
                            foreground.project,
                            draftId = foreground.draftId,
                            focusReady = settled,
                            onBack = fgBack,
                            dockedHub = dockedHub,
                            hubOpen = pane.drawerOpen,
                            onDiscard = { onDiscardDraft(foreground.draftId) },
                            onStarted = { thread -> onStarted(fgMachine.hostId, thread) },
                            onMustStayOpenChange = onNewThreadStaysOpen,
                        )
                    }
                }
            }
        }
    }
}

/**
 * The panels state (mounted views, selected tab) beside a conversation in
 * [projectPath]: one per Mac and project, in the foreground's store, shared by
 * the Panels pane and the thread header that picks its tab.
 */
@Composable
private fun threadPanelsViewModel(machine: Machine, projectPath: String): PanelsViewModel =
    viewModel(key = "panels:${machine.hostId}:${machine.instanceId}:$projectPath") { PanelsViewModel(machine, projectPath) }

/** A conversation's project and the thread panels (Agents, Background…) shown beside it. */
private data class ThreadPanels(
    val projectPath: String,
    val projectName: String,
    val projectInfo: ProjectInfo?,
    val panels: List<PanelInfo>,
    val catalogLoaded: Boolean,
)

/** Narrow slice of `machine.threads` that [rememberThreadPanels] actually depends on. */
internal data class ThreadPanelsSlice(
    val project: String?,
    val cwd: String?,
    val hasFamily: Boolean,
)

internal fun threadPanelsSliceFor(threads: Map<String, ThreadInfo>, threadId: String): ThreadPanelsSlice {
    val info = threads[threadId]
    return ThreadPanelsSlice(
        project = info?.project,
        cwd = info?.cwd,
        hasFamily = hasSubthreadFamily(threads, threadId),
    )
}

/**
 * The panels beside thread [threadId], of [all] its project's: those limited to other threads (the
 * Run section of one that isn't a coordinator) are left out, and Subthreads for a thread with no
 * parent or subthreads ([family]), which has nothing to show there. The limits themselves are
 * dropped, so a list changed for another thread's sake draws nothing here again.
 */
internal fun threadPanelsOf(all: List<PanelInfo>, threadId: String, family: Boolean): List<PanelInfo> =
    all.filter { it.scope == PanelScope.THREAD && (family || it.show != SUBTHREADS_PANEL) }
        .filter { panel -> panel.threads?.contains(threadId) ?: true }
        .map { it.copy(threads = null) }

@Composable
private fun rememberThreadPanels(machine: Machine, threadId: String, onProject: (OpenProject) -> Unit): ThreadPanels {
    val initialSlice = remember(machine, threadId) { threadPanelsSliceFor(machine.threads.value, threadId) }
    val slice by remember(machine, threadId) {
        machine.threads
            .map { threadPanelsSliceFor(it, threadId) }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = initialSlice)
    val projects by machine.projects.collectAsStateWithLifecycle()
    val catalogLoaded by machine.catalogLoaded.collectAsStateWithLifecycle()
    val family = slice.hasFamily
    val resolved = remember(slice.project, slice.cwd, projects) { resolveProjectPath(slice.project, slice.cwd, projects) }
    val onProjectNow by rememberUpdatedState(onProject)
    LaunchedEffect(resolved) { resolved?.let { onProjectNow(OpenProject(machine.hostId, it)) } }
    val projectPath = resolved ?: slice.project?.takeIf { it.isNotBlank() } ?: slice.cwd.orEmpty()
    val projectInfo = remember(projects, projectPath) { projects.firstOrNull { it.path == projectPath } }
    val projectName = projectInfo?.name
        ?: if (isProjectlessKey(projectPath)) {
            stringResource(R.string.no_project)
        } else {
            projectPath.trimEnd('/').substringAfterLast('/').ifBlank { projectPath }
        }
    val allPanels by remember(machine, projectPath) { machine.panelsFor(projectPath) }.collectAsStateWithLifecycle()
    val threadPanels = remember(allPanels, threadId, family) { threadPanelsOf(allPanels, threadId, family) }
    return ThreadPanels(projectPath, projectName, projectInfo, threadPanels, catalogLoaded)
}

/**
 * Full-page linear stack of the Projects root screen (left) underneath the
 * Project Hub + Thread shell (right). Dragging right on the Project Hub slides
 * it completely off to the right to reveal Projects; tapping a project or
 * dragging left on Projects slides the hub back in from the right edge.
 */
@Composable
private fun ProjectsStack(
    visible: Boolean,
    hasHub: Boolean,
    canSwipeToHub: Boolean,
    reveal: HubReveal,
    projects: @Composable () -> Unit,
    hub: @Composable () -> Unit,
) {
    val focusManager = LocalFocusManager.current
    val keyboard = LocalSoftwareKeyboardController.current
    val projectsRevealed by remember(reveal, hasHub) { derivedStateOf { !hasHub || reveal.offset > 0f } }
    val projectsFullyOpen by remember(reveal, hasHub) {
        derivedStateOf { !hasHub || (reveal.width > 0f && reveal.offset >= reveal.width) }
    }
    LaunchedEffect(projectsRevealed) {
        if (projectsRevealed) {
            focusManager.clearFocus()
            keyboard?.hide()
        }
    }
    val drawerTitle = stringResource(R.string.projects_drawer_title)
    val density = LocalDensity.current
    val canSwipeNow by rememberUpdatedState(canSwipeToHub)
    val projectsDragState = rememberDraggableState { delta ->
        if (canSwipeNow && (reveal.pulling || delta < 0f)) {
            reveal.pull(reveal.offset + delta)
        }
    }
    val projectsNested = remember(reveal) {
        object : NestedScrollConnection {
            override fun onPreScroll(available: Offset, source: NestedScrollSource): Offset {
                if (source != NestedScrollSource.UserInput || available.x == 0f) return Offset.Zero
                if (!reveal.pulling || reveal.offset >= reveal.width) return Offset.Zero
                val before = reveal.offset
                reveal.pull(before + available.x)
                return Offset(reveal.offset - before, 0f)
            }

            override fun onPostScroll(consumed: Offset, available: Offset, source: NestedScrollSource): Offset {
                if (source != NestedScrollSource.UserInput || available.x >= 0f) return Offset.Zero
                if (!canSwipeNow || reveal.offset <= 0f) return Offset.Zero
                val before = reveal.offset
                reveal.pull(before + available.x)
                return Offset(reveal.offset - before, 0f)
            }

            override suspend fun onPreFling(available: Velocity): Velocity {
                if (!reveal.pulling) return Velocity.Zero
                reveal.release(available.x)
                return Velocity(available.x, 0f)
            }
        }
    }
    BoxWithConstraints(Modifier.fillMaxSize()) {
        val widthPx = with(density) { maxWidth.toPx() }
        val flingPx = with(density) { STACK_FLING.toPx() }
        val targetOpen = visible || !hasHub
        SideEffect {
            reveal.flingPx = flingPx
            reveal.layout(widthPx, targetOpen)
        }
        LaunchedEffect(targetOpen) { reveal.animateTo(targetOpen, cancelPull = true) }

        // Root layer: Projects screen (full page, underneath the hub).
        Box(
            Modifier
                .fillMaxSize()
                .then(if (projectsRevealed) Modifier else Hidden)
                .drawWithContent { if (!hasHub || reveal.offset > 0f) drawContent() }
                .semantics { paneTitle = drawerTitle }
                .nestedScroll(projectsNested)
                .draggable(
                    state = projectsDragState,
                    orientation = Orientation.Horizontal,
                    enabled = canSwipeToHub && (visible || projectsRevealed || reveal.pulling),
                    onDragStopped = { velocity -> if (reveal.pulling) reveal.release(velocity) },
                ),
        ) {
            CompositionLocalProvider(LocalSurfaceVisible provides (LocalSurfaceVisible.current && projectsRevealed)) {
                projects()
            }
        }

        // Foreground layer: Project Hub (+ Thread + Thread Panels), sliding over Projects.
        if (hasHub) {
            Box(
                Modifier
                    .fillMaxSize()
                    .offset { IntOffset(reveal.offset.roundToInt(), 0) }
                    .then(if (projectsFullyOpen) Hidden else Modifier)
                    .drawWithContent { if (reveal.width == 0f || reveal.offset < reveal.width) drawContent() }
                    .drawBehind {
                        val edge = STACK_EDGE.toPx()
                        val shade = 0.28f * (reveal.fraction * 4f).coerceAtMost(1f)
                        if (shade > 0f && reveal.offset < reveal.width) {
                            drawRect(
                                Brush.horizontalGradient(
                                    listOf(Color.Transparent, Color.Black.copy(alpha = shade)),
                                    startX = -edge,
                                    endX = 0f,
                                ),
                                topLeft = Offset(-edge, 0f),
                                size = Size(edge, size.height),
                            )
                        }
                    },
            ) {
                CompositionLocalProvider(LocalSurfaceVisible provides (LocalSurfaceVisible.current && !projectsFullyOpen)) {
                    hub()
                }
            }
        }
    }
}

/**
 * Where the Project Hub sits over the Projects screen: [offset] px right of
 * resting (`0`: hub on screen, [width]: hub slid completely off to the right
 * revealing Projects underneath). Follows the finger on swipes in either
 * direction and springs to open or shut when let go.
 */
@Stable
internal class HubReveal(
    private val scope: CoroutineScope,
    /** A let-go pull decided whether Projects is revealed. */
    private val onSettle: (open: Boolean) -> Unit,
) : PastDrawer {
    override var width by mutableFloatStateOf(0f)
        private set
    var offset by mutableFloatStateOf(0f)
        private set
    override var pulling by mutableStateOf(false)
        private set
    var flingPx = 0f
    private var anim: Job? = null
    private var goal = 0f

    /** How far Projects is revealed: 0 hidden (hub showing), 1 fully revealed. */
    val fraction: Float get() = if (width > 0f) (offset / width).coerceIn(0f, 1f) else 0f

    fun layout(widthPx: Float, open: Boolean) {
        if (widthPx == width) return
        width = widthPx
        if (!pulling) {
            anim?.cancel()
            goal = if (open) widthPx else 0f
            offset = goal
        } else {
            anim?.cancel()
            offset = offset.coerceIn(0f, widthPx)
        }
    }

    override fun pull(px: Float) {
        anim?.cancel()
        pulling = true
        offset = px.coerceIn(0f, width)
    }

    override fun release(velocity: Float) {
        pulling = false
        val open = when {
            velocity > flingPx -> true
            velocity < -flingPx -> false
            else -> offset > width / 2f
        }
        animateTo(open, velocity)
        onSettle(open)
    }

    fun animateTo(open: Boolean, velocity: Float = 0f, cancelPull: Boolean = false) {
        if (cancelPull) pulling = false
        if (pulling) return
        val target = if (open) width else 0f
        // Already springing there (from a fling): keep its speed.
        if (anim?.isActive == true && goal == target) return
        anim?.cancel()
        goal = target
        if (offset == target) return
        anim = scope.launch {
            animate(offset, target, velocity, spring(dampingRatio = 1f, stiffness = 600f)) { value, _ ->
                offset = value
            }
        }
    }
}

private val STACK_EDGE = 14.dp
private val STACK_FLING = 400.dp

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
            shape = HalTheme.shapes.menu,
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
            Button(onClick = onRetry, shape = HalTheme.shapes.control) {
                Text(stringResource(R.string.action_retry))
            }
            TextButton(onClick = { confirm = true }) {
                Text(stringResource(R.string.action_pair_again), color = colors.textMuted)
            }
        }
    }
}

/**
 * The project a link's [panel] mounts with: none for an app panel; for a project
 * panel, the project on screen ([here]) when it serves it, else the first of the
 * Mac's [projects] it serves, else `null` (the link goes to the browser).
 */
internal fun linkPanelProject(panel: PanelInfo, here: String?, projects: List<String>): String? {
    if (panel.scope != PanelScope.PROJECT) return null
    val own = panel.project
    fun serves(path: String) = own == null || path == own || path.startsWith(own.trimEnd('/') + "/")
    return here?.takeIf(::serves) ?: projects.firstOrNull(::serves)
}
