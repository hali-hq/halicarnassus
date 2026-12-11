package com.halicarnassus.android.ui

import android.view.HapticFeedbackConstants
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material.icons.outlined.CloudOff
import androidx.compose.material.icons.outlined.MoreVert
import androidx.compose.material.icons.outlined.Tune
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Machine
import com.halicarnassus.android.data.MountedViewState
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.PanelInfo
import com.halicarnassus.core.PanelScope
import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.UiKind
import com.halicarnassus.core.UiScroll
import com.halicarnassus.core.UiTree
import kotlin.math.roundToInt
import kotlinx.coroutines.flow.StateFlow

/** Known in-panel back action names across built-in and project phone plugins. */
private val PANEL_BACK_ACTIONS = setOf("back", "phone:back", "source:overview")

/**
 * Finds the in-panel back action of a mounted plugin detail view (e.g. Tasks'
 * `"back"`, Agents/Background's `"phone:back"`, Token usage's `"source:overview"`,
 * or any clickable control containing an `"arrow-left"` icon), so Android system
 * Back steps back to the panel's list instead of closing the screen or app.
 */
internal fun findPanelBackAction(tree: UiTree): String? {
    val nodes = tree.nodes
    if (nodes.isEmpty()) return null
    val visited = BooleanArray(nodes.size)
    // Prefer an explicit known back action in the reachable tree; otherwise fall
    // back to the innermost clickable non-`app:` control wrapping `arrow-left`.
    var arrowFallback: String? = null
    fun dfs(idx: Int): Pair<Boolean, String?> {
        if (idx !in nodes.indices || visited[idx]) return false to null
        visited[idx] = true
        val node = nodes[idx]
        val tap = node.onTap
        if (tap != null && tap in PANEL_BACK_ACTIONS) return true to tap
        var hasArrow = (node.kind as? UiKind.Icon)?.name == "arrow-left"
        for (child in node.children) {
            val childIdx = child.toInt()
            val (childArrow, known) = dfs(childIdx)
            if (known != null) return true to known
            if (childArrow) hasArrow = true
        }
        if (arrowFallback == null && hasArrow && tap != null && !tap.startsWith("app:")) {
            arrowFallback = tap
        }
        return hasArrow to null
    }
    val (_, known) = dfs(tree.root.toInt())
    return known ?: arrowFallback
}

/** Picks the active panel for a project: [selectedShow] if still present, else the first panel. */
internal fun resolveSelectedPanel(panels: List<PanelInfo>, selectedShow: String?): PanelInfo? {
    if (panels.isEmpty()) return null
    if (selectedShow != null) {
        panels.firstOrNull { it.show == selectedShow }?.let { return it }
    }
    return panels.first()
}

/**
 * Cache/mount key for a panel view: thread-scoped panels key per thread so
 * switching conversations within the same project keeps project panels mounted
 * while mounting each conversation's own thread panels separately.
 */
internal fun panelMountKey(show: String, scope: PanelScope, threadId: String?): String =
    if (scope == PanelScope.THREAD) "$show@${threadId.orEmpty()}" else show

/** `(project, thread)` context passed to `mountView` for [scope]. */
internal fun mountContextForScope(
    scope: PanelScope,
    project: String?,
    threadId: String?,
): Pair<String?, String?> = when (scope) {
    PanelScope.APP -> null to null
    PanelScope.PROJECT -> project to null
    PanelScope.THREAD -> project to threadId
}

private class LivePanel(
    val handle: ULong,
    val state: StateFlow<MountedViewState>,
    var widthDp: Float,
    var heightDp: Float,
)

/**
 * Owns mounted plugin panel views, last-rendered tree cache, selected tab, and
 * full-screen [VectorViewer] state for one `(machine, project)` scope (or one
 * full-screen app-wide panel when [project] is `null`). Lives on
 * [PanelsViewModel] so rotation and same-project thread switches keep views
 * alive without unmount/remount flicker, while capping live views at
 * [MAX_LIVE_PANELS] and unmounting all on [dispose].
 */
@Stable
class PanelsHost(
    val machine: Machine,
    val project: String? = null,
) {
    private val live = LinkedHashMap<String, LivePanel>(8, 0.75f, true)
    private val liveHandles = mutableStateMapOf<String, ULong>()
    private val liveStates = mutableStateMapOf<String, StateFlow<MountedViewState>>()
    private val cache = LinkedHashMap<String, UiTree>(8, 0.75f, true)

    /** Currently selected panel reference (`panel:<plugin>/<panel>`), remembered per project. */
    var selectedShow by mutableStateOf<String?>(null)

    /** Vector scene expanded full-screen from inside a panel. */
    var expanded by mutableStateOf<ExpandedVector?>(null)
        private set

    fun ensureMounted(
        show: String,
        scope: PanelScope,
        widthDp: Float,
        heightDp: Float,
        threadId: String? = null,
        props: String = "{}",
    ): StateFlow<MountedViewState>? {
        val key = panelMountKey(show, scope, threadId)
        val existing = live[key]
        if (existing != null) {
            if (existing.widthDp != widthDp || existing.heightDp != heightDp) {
                existing.widthDp = widthDp
                existing.heightDp = heightDp
                machine.resizeView(existing.handle, widthDp, heightDp)
            }
            return existing.state
        }
        val (mountProject, mountThread) = mountContextForScope(scope, project, threadId)
        val mounted = machine.mountView(
            show,
            props,
            widthDp,
            heightDp,
            project = mountProject,
            thread = mountThread,
        ) ?: return null
        val entry = LivePanel(mounted.first, mounted.second, widthDp, heightDp)
        live[key] = entry
        liveHandles[key] = entry.handle
        liveStates[key] = entry.state
        while (live.size > MAX_LIVE_PANELS) {
            val oldestKey = live.keys.firstOrNull() ?: break
            val oldest = live.remove(oldestKey) ?: break
            liveHandles.remove(oldestKey)
            liveStates.remove(oldestKey)
            machine.unmountView(oldest.handle)
        }
        return entry.state
    }

    /** Unmount and remount [show] from scratch (used by Retry after `ViewUpdate.Gone`). */
    fun remount(
        show: String,
        scope: PanelScope,
        widthDp: Float,
        heightDp: Float,
        threadId: String? = null,
        props: String = "{}",
    ) {
        val key = panelMountKey(show, scope, threadId)
        live.remove(key)?.let { machine.unmountView(it.handle) }
        liveHandles.remove(key)
        liveStates.remove(key)
        cache.remove(key)
        if (widthDp > 0f && heightDp > 0f) {
            ensureMounted(show, scope, widthDp, heightDp, threadId, props)
        }
    }

    /** Reactive mounted state flow for [key], or `null` before mount completes. */
    fun liveState(key: String): StateFlow<MountedViewState>? = liveStates[key]

    /** Reactive handle of the currently mounted view for [key], or `null` before mount. */
    fun liveHandle(key: String): ULong? = liveHandles[key]

    fun anyWaiting(): Boolean = live.values.any {
        val st = it.state.value
        st is MountedViewState.Gone && st.waiting
    }

    fun cached(key: String): UiTree? = cache[key]

    fun putCache(key: String, tree: UiTree) {
        cache[key] = tree
        while (cache.size > MAX_CACHED_PANELS) {
            val oldest = cache.keys.firstOrNull() ?: break
            cache.remove(oldest)
        }
    }

    fun removeCache(key: String) {
        cache.remove(key)
    }

    fun openVector(
        scene: SceneData,
        title: String?,
        onHotspotAction: ((String) -> Unit)? = null,
    ) {
        expanded = ExpandedVector(scene, title, copySource = null, onHotspotAction = onHotspotAction)
    }

    fun closeVector() {
        expanded = null
    }

    fun dispose() {
        live.values.forEach { machine.unmountView(it.handle) }
        live.clear()
        liveHandles.clear()
        liveStates.clear()
        cache.clear()
        expanded = null
    }

    private companion object {
        const val MAX_LIVE_PANELS = 6
        const val MAX_CACHED_PANELS = 12
    }
}

/** ViewModel keeping [PanelsHost] alive across rotation and same-project thread switches. */
class PanelsViewModel(machine: Machine, project: String? = null) : ViewModel() {
    val host = PanelsHost(machine, project)

    override fun onCleared() {
        host.dispose()
    }
}

/**
 * Conversation panels screen (full-page on compact phones, docked side-by-side
 * on wide screens): shows the active thread panel with a clean top bar and
 * switches panels via a floating capsule tab bar at the bottom (hidden when
 * there is only one panel), matching the Project Hub and Projects screens.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun PanelsPane(
    machine: Machine,
    projectPath: String,
    projectName: String,
    projectInfo: ProjectInfo?,
    threadId: String?,
    panels: List<PanelInfo>,
    catalogLoaded: Boolean,
    tabPrefs: ProjectTabPrefs,
    host: PanelsHost,
    onClose: () -> Unit,
    modifier: Modifier = Modifier,
    /** Docked beside the conversation on wide screens (top-right X) vs full-page (top-left Back). */
    docked: Boolean = false,
    /** Whether Android system Back should step back inside a detail view of this pane. */
    handleBack: Boolean = false,
    /** Whether this pane is currently visible on screen (used to pause off-screen terminal polling). */
    visible: Boolean = true,
) {
    val colors = HalTheme.colors
    val density = LocalDensity.current
    val view = LocalView.current
    val connection by machine.connection.collectAsStateWithLifecycle()
    val prefValues by tabPrefs.values.collectAsStateWithLifecycle()
    val panelsByKey = remember(panels) { panels.associateBy { it.show } }
    val defaultOrder = remember(panels) { panels.map { it.show } }
    val order = remember(prefValues, defaultOrder, machine.hostId, projectPath) {
        resolveTabOrder(tabPrefs.threadOrder(prefValues, machine.hostId, projectPath), defaultOrder)
    }
    val orderedPanels = remember(order, panelsByKey) { order.mapNotNull { panelsByKey[it] } }
    val split = remember(order) { splitTabs(order) }
    val barVisible = orderedPanels.size > 1
    val selected = remember(orderedPanels, host.selectedShow) { resolveSelectedPanel(orderedPanels, host.selectedShow) }
    val selectedMountKey = selected?.let { panelMountKey(it.show, it.scope, threadId) }
    val selectedHandle = selectedMountKey?.let { host.liveHandle(it) }
    val commandsFlow = remember(machine, selectedHandle) { selectedHandle?.let { machine.commandsFor(it) } }
    val commands = commandsFlow?.collectAsStateWithLifecycle()?.value.orEmpty()
    var showCommands by rememberSaveable { mutableStateOf(false) }
    var showMore by rememberSaveable { mutableStateOf(false) }
    var showCustomize by rememberSaveable { mutableStateOf(false) }
    val imeInsets = WindowInsets.ime
    val imeVisible by remember(density, imeInsets) { derivedStateOf { imeInsets.getBottom(density) > 0 } }
    val selectTab: (String) -> Unit = { show ->
        HalHaptics.click(view)
        host.selectedShow = show
    }
    val openCustomize = {
        showMore = false
        showCustomize = true
    }

    val tabItemsByKey: Map<String, FloatingTabItem> = remember(order, panelsByKey, machine) {
        order.associateWith { show ->
            val panel = panelsByKey[show]
            FloatingTabItem(
                key = show,
                label = panel?.title ?: show,
                icon = { tint, size -> PanelIcon(machine, panel?.icon, tint = tint, size = size) },
            )
        }
    }
    val barTabs = remember(split, tabItemsByKey) { split.bar.mapNotNull { tabItemsByKey[it] } }
    val overflowTabs = remember(split, tabItemsByKey) { split.overflow.mapNotNull { tabItemsByKey[it] } }

    // Keep host.selectedShow synced when the catalog drops the previously selected panel.
    LaunchedEffect(selected?.show) {
        if (selected != null && host.selectedShow != selected.show) {
            host.selectedShow = selected.show
        }
    }
    var lastCommandHandle by remember { mutableStateOf(selectedHandle) }
    LaunchedEffect(selectedHandle) {
        if (selectedHandle != lastCommandHandle) {
            lastCommandHandle = selectedHandle
            showCommands = false
        }
    }
    LaunchedEffect(commands.isEmpty()) {
        if (commands.isEmpty()) showCommands = false
    }

    var widthDp by remember { mutableFloatStateOf(0f) }
    var heightDp by remember { mutableFloatStateOf(0f) }

    Box(modifier.fillMaxSize().halCanvasBackground(colors)) {
        Scaffold(
            containerColor = Color.Transparent,
            contentColor = colors.text,
            topBar = {
                PanelsTopBar(
                    title = selected?.title ?: stringResource(R.string.panels_title),
                    projectName = projectName,
                    projectInfo = projectInfo,
                    docked = docked,
                    canCustomize = barVisible,
                    hasCommands = commands.isNotEmpty(),
                    onOpenCommands = {
                        HalHaptics.click(view)
                        showCommands = true
                    },
                    onCustomize = {
                        HalHaptics.click(view)
                        showCustomize = true
                    },
                    onClose = {
                        HalHaptics.click(view)
                        onClose()
                    },
                )
            },
            contentWindowInsets = WindowInsets(0),
        ) { padding ->
            Box(Modifier.fillMaxSize().padding(padding)) {
                // Panel body: measure outside IME insets so keyboard animations don't spam ResizeView.
                Box(
                    Modifier
                        .fillMaxSize()
                        .onSizeChanged { sz ->
                            if (sz.width > 0 && sz.height > 0) {
                                val w = (sz.width / density.density).roundToInt().toFloat()
                                val h = (sz.height / density.density).roundToInt().toFloat()
                                if (w != widthDp) widthDp = w
                                if (h != heightDp) heightDp = h
                            }
                        }
                        .windowInsetsPadding(WindowInsets.navigationBars.union(WindowInsets.ime)),
                ) {
                    when {
                        selected == null -> {
                            val selectedKey = host.selectedShow?.let { show ->
                                host.liveState(show) ?: threadId?.let { host.liveState("$show@$it") }
                            }
                            val waitingView = selectedKey
                                ?.collectAsStateWithLifecycle()
                                ?.value
                                ?.let { it is MountedViewState.Gone && it.waiting }
                                ?: host.anyWaiting()
                            when {
                                waitingView -> {
                                    PanelsLoadingState(label = stringResource(R.string.panels_loading))
                                }
                                !catalogLoaded && connection !is ConnectionState.Connected -> {
                                    PanelsOfflineState(
                                        body = stringResource(R.string.panels_offline_body),
                                        onRetry = machine::retry,
                                    )
                                }
                                !catalogLoaded -> {
                                    PanelsLoadingState(label = stringResource(R.string.panels_loading))
                                }
                                else -> {
                                    EmptyState(
                                        title = stringResource(R.string.panels_empty, projectName),
                                        body = stringResource(R.string.panels_empty_body),
                                    )
                                }
                            }
                        }
                        else -> CompositionLocalProvider(LocalPanelVisible provides visible) {
                            MountedPanelView(
                                show = selected.show,
                                scope = selected.scope,
                                threadId = threadId,
                                title = selected.title,
                                widthDp = widthDp,
                                heightDp = heightDp,
                                machine = machine,
                                host = host,
                                connection = connection,
                                bottomContentPadding = if (barVisible && !imeVisible) FloatingBarPanelRoom else 0.dp,
                                handleBack = handleBack,
                            )
                        }
                    }
                }

                if (barVisible && !imeVisible && selected != null) {
                    BottomFade(Modifier.align(Alignment.BottomCenter))
                    Box(
                        Modifier
                            .align(Alignment.BottomCenter)
                            .fillMaxWidth()
                            .navigationBarsPadding()
                            .padding(bottom = FloatingBarGap),
                        contentAlignment = Alignment.Center,
                    ) {
                        FloatingTabBar(
                            tabs = barTabs,
                            hasMore = split.overflow.isNotEmpty(),
                            selectedKey = selected.show,
                            moreSelected = selected.show in split.overflow,
                            tabsLabel = stringResource(R.string.thread_panels_tabs),
                            onSelect = selectTab,
                            onMore = {
                                HalHaptics.click(view)
                                showMore = true
                            },
                            onCustomize = {
                                view.performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
                                showCustomize = true
                            },
                            horizontalPadding = if (docked) 10.dp else 16.dp,
                        )
                    }
                }
            }
        }
    }

    if (showMore && selected != null) {
        MoreTabsSheet(
            title = stringResource(R.string.thread_panels_more_title),
            tabs = overflowTabs,
            selectedKey = selected.show,
            onSelect = { show ->
                selectTab(show)
                showMore = false
            },
            onCustomize = openCustomize,
            onDismiss = { showMore = false },
        )
    }
    if (showCustomize) {
        CustomizeTabsSheet(
            order = order,
            defaultOrder = defaultOrder,
            itemsByKey = tabItemsByKey,
            onChange = { tabPrefs.setThreadOrder(machine.hostId, projectPath, it, defaultOrder) },
            onDismiss = { showCustomize = false },
        )
    }
    if (showCommands && selected != null && selectedHandle != null && commands.isNotEmpty()) {
        PanelCommandsSheet(
            title = selected.title,
            commands = commands,
            onRun = { cmd -> machine.runViewCommand(selectedHandle, cmd.name) },
            onDismiss = { showCommands = false },
        )
    }

    host.expanded?.let { current ->
        VectorViewer(
            scene = current.scene,
            title = current.title,
            copySource = current.copySource,
            onHotspotAction = current.onHotspotAction,
            onDismiss = host::closeVector,
        )
    }
}

/**
 * Shared mounted-panel body used by both the right-hand [PanelsPane] and
 * full-screen [AppPanelScreen]: handles mounting/resizing, tree caching,
 * loading, offline, waiting (restart), and final gone states.
 */
@Composable
internal fun MountedPanelView(
    show: String,
    scope: PanelScope,
    threadId: String?,
    title: String,
    widthDp: Float,
    heightDp: Float,
    machine: Machine,
    host: PanelsHost,
    connection: ConnectionState,
    /** Room below the panel's scrolling content, to scroll clear of a bar floating over it. */
    bottomContentPadding: Dp = 0.dp,
    /** Intercept Android system Back when the rendered tree offers a detail back action. */
    handleBack: Boolean = false,
    /** The props to mount it with (a link panel's `{"link": …}`). */
    props: String = "{}",
) {
    val mountKey = remember(show, scope, threadId) { panelMountKey(show, scope, threadId) }
    var retryToken by remember(mountKey) { mutableIntStateOf(0) }
    val isPanelVisible = LocalPanelVisible.current
    key(mountKey, retryToken) {
        LaunchedEffect(mountKey, show, scope, threadId, widthDp, heightDp, retryToken, props) {
            if (widthDp > 0f && heightDp > 0f) {
                host.ensureMounted(show, scope, widthDp, heightDp, threadId, props)
            }
        }
        val mountedFlow = host.liveState(mountKey)
        // Pause collecting updates while this panel is covered in a background tab so
        // Mac pushes do not recompose hidden PluginViewTrees or re-scan findPanelBackAction.
        val viewState = if (isPanelVisible) {
            mountedFlow?.collectAsStateWithLifecycle()?.value ?: MountedViewState.Loading
        } else {
            remember(mountedFlow) { mountedFlow?.value ?: MountedViewState.Loading }
        }
        val cached = host.cached(mountKey)
        val isOffline = connection !is ConnectionState.Connected
        val readyTree = (viewState as? MountedViewState.Ready)?.tree
        val backAction = remember(readyTree) { readyTree?.let(::findPanelBackAction) }
        BackHandler(
            enabled = handleBack && !isOffline && readyTree != null && backAction != null && host.expanded == null,
        ) {
            if (readyTree != null && backAction != null) {
                machine.viewAction(readyTree.view, backAction)
            }
        }

        when (viewState) {
            is MountedViewState.Ready -> {
                LaunchedEffect(mountKey, viewState.tree) {
                    host.putCache(mountKey, viewState.tree)
                }
                PanelTreeContent(
                    tree = viewState.tree,
                    title = title,
                    machine = machine,
                    host = host,
                    showOfflineStrip = isOffline,
                    bottomContentPadding = bottomContentPadding,
                )
            }
            MountedViewState.Loading -> {
                when {
                    cached != null -> {
                        PanelTreeContent(
                            tree = cached,
                            title = title,
                            machine = machine,
                            host = host,
                            showOfflineStrip = isOffline,
                            bottomContentPadding = bottomContentPadding,
                        )
                    }
                    isOffline -> {
                        PanelsOfflineState(
                            body = stringResource(R.string.panels_offline_one, title),
                            onRetry = machine::retry,
                        )
                    }
                    else -> {
                        PanelsLoadingState(
                            label = stringResource(R.string.panels_loading_one, title),
                        )
                    }
                }
            }
            is MountedViewState.Gone -> {
                if (viewState.waiting) {
                    // Mac plugins are still loading (e.g. after a restart in place):
                    // keep the handle and cached tree intact while core waits to remount.
                    PanelsLoadingState(
                        label = stringResource(R.string.panels_loading_one, title),
                    )
                } else {
                    LaunchedEffect(mountKey) { host.removeCache(mountKey) }
                    PanelsGoneState(
                        title = stringResource(R.string.panels_unavailable, title),
                        reason = viewState.reason.takeIf { it.isNotBlank() },
                        onRetry = {
                            host.remount(show, scope, widthDp, heightDp, threadId, props)
                            retryToken++
                        },
                    )
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun PanelsTopBar(
    title: String,
    projectName: String,
    projectInfo: ProjectInfo?,
    docked: Boolean,
    canCustomize: Boolean,
    hasCommands: Boolean,
    onOpenCommands: () -> Unit,
    onCustomize: () -> Unit,
    onClose: () -> Unit,
) {
    val colors = HalTheme.colors
    Column {
        TopAppBar(
            colors = halTopAppBarColors(),
            navigationIcon = {
                if (!docked) {
                    IconButton(onClick = onClose, modifier = Modifier.size(48.dp)) {
                        Icon(
                            Icons.AutoMirrored.Filled.ArrowBack,
                            contentDescription = stringResource(R.string.action_back_to_thread),
                        )
                    }
                }
            },
            title = {
                Column(verticalArrangement = Arrangement.spacedBy(1.dp)) {
                    Text(
                        title,
                        style = MaterialTheme.typography.titleLarge,
                        color = colors.text,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    if (projectName.isNotBlank()) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(5.dp),
                        ) {
                            projectInfo?.let { ProjectAvatar(it, size = 14.dp) }
                            Text(
                                projectName,
                                style = MaterialTheme.typography.labelMedium,
                                color = colors.textFaint,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                }
            },
            actions = {
                if (hasCommands) {
                    IconButton(onClick = onOpenCommands) {
                        Icon(
                            Icons.Outlined.MoreVert,
                            contentDescription = stringResource(R.string.action_panel_commands),
                            tint = colors.textMuted,
                        )
                    }
                }
                if (canCustomize) {
                    IconButton(onClick = onCustomize) {
                        Icon(
                            Icons.Outlined.Tune,
                            contentDescription = stringResource(R.string.hub_customize_tabs),
                            tint = colors.textMuted,
                        )
                    }
                }
                if (docked) {
                    IconButton(onClick = onClose) {
                        Icon(
                            Icons.Outlined.Close,
                            contentDescription = stringResource(R.string.action_close_panels),
                            tint = colors.textMuted,
                        )
                    }
                }
            },
        )
        HorizontalDivider(color = colors.border)
    }
}

@Composable
private fun PanelTreeContent(
    tree: UiTree,
    title: String,
    machine: Machine,
    host: PanelsHost,
    showOfflineStrip: Boolean,
    bottomContentPadding: Dp,
) {
    val colors = HalTheme.colors
    val refused by remember(machine, tree.view) { machine.refusedFor(tree.view) }.collectAsStateWithLifecycle()
    // Panels with their own vertical scroller (scroll_y, LazyList, FileView, Split)
    // receive tight full-size bounds; simpler panels without get an outer vertical scroll
    // so tall content is never clipped.
    val managesVerticalScroll = remember(tree) {
        tree.nodes.any {
            it.style.scroll == UiScroll.Y ||
                it.kind is UiKind.LazyList ||
                it.kind is UiKind.FileView ||
                it.kind is UiKind.Split
        }
    }
    Column(Modifier.fillMaxSize()) {
        if (showOfflineStrip) {
            Row(
                Modifier
                    .fillMaxWidth()
                    .background(colors.surfaceOpaque)
                    .padding(horizontal = 14.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Icon(
                    Icons.Outlined.CloudOff,
                    contentDescription = null,
                    tint = colors.textFaint,
                    modifier = Modifier.size(14.dp),
                )
                Text(
                    stringResource(R.string.panels_offline_cached),
                    style = MaterialTheme.typography.labelSmall,
                    color = colors.textFaint,
                )
            }
            HorizontalDivider(color = colors.border)
        }
        CapabilityRefusedBanner(
            notice = refused,
            onDismiss = { machine.dismissRefused(tree.view) },
        )
        val treeModifier = if (managesVerticalScroll) {
            Modifier.weight(1f).fillMaxWidth()
        } else {
            Modifier.weight(1f).fillMaxWidth().verticalScroll(rememberScrollState())
                .padding(bottom = bottomContentPadding)
        }
        PluginViewTree(
            tree = tree,
            machine = machine,
            modifier = treeModifier,
            scrollEndPadding = if (managesVerticalScroll) bottomContentPadding else 0.dp,
            onExpandVector = { scene ->
                host.openVector(
                    scene = scene,
                    title = title,
                    onHotspotAction = { action -> machine.viewAction(tree.view, action) },
                )
            },
        )
    }
}

@Composable
private fun PanelsLoadingState(label: String) {
    val colors = HalTheme.colors
    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            PulsingDot(color = colors.accent, size = 10.dp)
            Text(
                label,
                style = MaterialTheme.typography.labelMedium,
                color = colors.textFaint,
            )
        }
    }
}

@Composable
private fun PanelsOfflineState(
    body: String,
    onRetry: () -> Unit,
) {
    val colors = HalTheme.colors
    Column(
        Modifier.fillMaxSize().padding(32.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterVertically),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Icon(
            Icons.Outlined.CloudOff,
            contentDescription = null,
            tint = colors.textFaint,
            modifier = Modifier.size(28.dp),
        )
        Spacer(Modifier.height(2.dp))
        Text(
            stringResource(R.string.panels_offline_title),
            style = MaterialTheme.typography.titleMedium,
            color = colors.textMuted,
        )
        Text(
            body,
            style = MaterialTheme.typography.bodyMedium,
            color = colors.textFaint,
        )
        TextButton(onClick = onRetry) {
            Text(stringResource(R.string.action_retry), color = colors.accent)
        }
    }
}

@Composable
private fun PanelsGoneState(
    title: String,
    reason: String?,
    onRetry: () -> Unit,
) {
    val colors = HalTheme.colors
    Column(
        Modifier.fillMaxSize().padding(32.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterVertically),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text(
            title,
            style = MaterialTheme.typography.titleMedium,
            color = colors.textMuted,
        )
        if (!reason.isNullOrBlank()) {
            Text(
                reason,
                style = MaterialTheme.typography.bodyMedium,
                color = colors.textFaint,
                maxLines = 4,
                overflow = TextOverflow.Ellipsis,
            )
        }
        TextButton(onClick = onRetry) {
            Text(stringResource(R.string.action_retry), color = colors.accent)
        }
    }
}
