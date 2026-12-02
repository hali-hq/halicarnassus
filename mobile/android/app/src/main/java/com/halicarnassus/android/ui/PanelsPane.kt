package com.halicarnassus.android.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.relocation.BringIntoViewRequester
import androidx.compose.foundation.relocation.bringIntoViewRequester
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material.icons.outlined.CloudOff
import androidx.compose.material.icons.outlined.MoreVert
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.Stable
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
import androidx.compose.ui.draw.clip
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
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
 * Right-hand project panels pane: shows the current project's opted-in phone
 * panels as tabs (or a single clean header when there is only one panel), and
 * draws the selected panel below through the shared [PluginViewTree] interpreter.
 */
@Composable
fun PanelsPane(
    machine: Machine,
    projectName: String,
    projectInfo: ProjectInfo?,
    threadId: String?,
    panels: List<PanelInfo>,
    catalogLoaded: Boolean,
    host: PanelsHost,
    onClose: () -> Unit,
    modifier: Modifier = Modifier,
    /** Whether Android system Back should step back inside a detail view of this pane. */
    handleBack: Boolean = false,
    /** Whether this pane is currently visible on screen (used to pause off-screen terminal polling). */
    visible: Boolean = true,
) {
    val colors = HalTheme.colors
    val density = LocalDensity.current
    val view = LocalView.current
    val connection by machine.connection.collectAsStateWithLifecycle()
    val selected = remember(panels, host.selectedShow) { resolveSelectedPanel(panels, host.selectedShow) }
    val selectedMountKey = selected?.let { panelMountKey(it.show, it.scope, threadId) }
    val selectedHandle = selectedMountKey?.let { host.liveHandle(it) }
    val commandsFlow = remember(machine, selectedHandle) { selectedHandle?.let { machine.commandsFor(it) } }
    val commands = commandsFlow?.collectAsStateWithLifecycle()?.value.orEmpty()
    var showCommands by rememberSaveable { mutableStateOf(false) }

    // Keep host.selectedShow synced when the catalog drops the previously selected panel.
    LaunchedEffect(selected?.show) {
        if (selected != null && host.selectedShow != selected.show) {
            host.selectedShow = selected.show
        }
    }
    LaunchedEffect(selectedHandle) { showCommands = false }
    LaunchedEffect(commands.isEmpty()) {
        if (commands.isEmpty()) showCommands = false
    }

    var widthDp by remember { mutableFloatStateOf(0f) }
    var heightDp by remember { mutableFloatStateOf(0f) }

    Column(
        modifier
            .fillMaxSize()
            .halCanvasBackground(colors),
    ) {
        // Top chrome
        Column(
            Modifier
                .fillMaxWidth()
                .background(colors.sidebarBg)
                .statusBarsPadding(),
        ) {
            if (panels.size <= 1) {
                SinglePanelHeader(
                    title = selected?.title ?: stringResource(R.string.panels_title),
                    projectName = projectName,
                    hasCommands = commands.isNotEmpty(),
                    onOpenCommands = {
                        HalHaptics.click(view)
                        showCommands = true
                    },
                    onClose = {
                        HalHaptics.click(view)
                        onClose()
                    },
                )
            } else {
                MultiPanelHeader(
                    projectName = projectName,
                    projectInfo = projectInfo,
                    panels = panels,
                    selectedShow = selected?.show,
                    hasCommands = commands.isNotEmpty(),
                    onSelect = { panel ->
                        HalHaptics.click(view)
                        host.selectedShow = panel.show
                    },
                    onOpenCommands = {
                        HalHaptics.click(view)
                        showCommands = true
                    },
                    onClose = {
                        HalHaptics.click(view)
                        onClose()
                    },
                )
            }
            HorizontalDivider(color = colors.border)
        }

        // Panel body: measure outside IME insets so keyboard animations don't spam ResizeView.
        Box(
            Modifier
                .weight(1f)
                .fillMaxWidth()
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
                        handleBack = handleBack,
                    )
                }
            }
        }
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
    key(mountKey, retryToken) {
        LaunchedEffect(mountKey, show, scope, threadId, widthDp, heightDp, retryToken, props) {
            if (widthDp > 0f && heightDp > 0f) {
                host.ensureMounted(show, scope, widthDp, heightDp, threadId, props)
            }
        }
        val mountedFlow = host.liveState(mountKey)
        val viewState = mountedFlow?.collectAsStateWithLifecycle()?.value ?: MountedViewState.Loading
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

@Composable
private fun SinglePanelHeader(
    title: String,
    projectName: String,
    hasCommands: Boolean,
    onOpenCommands: () -> Unit,
    onClose: () -> Unit,
) {
    val colors = HalTheme.colors
    Row(
        Modifier
            .fillMaxWidth()
            .height(64.dp)
            .padding(start = 16.dp, end = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(1.dp)) {
            Text(
                title,
                style = MaterialTheme.typography.titleMedium,
                color = colors.text,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (projectName.isNotBlank()) {
                Text(
                    projectName,
                    style = MaterialTheme.typography.labelSmall,
                    color = colors.textFaint,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        if (hasCommands) {
            IconButton(onClick = onOpenCommands, modifier = Modifier.size(44.dp)) {
                Icon(
                    Icons.Outlined.MoreVert,
                    contentDescription = stringResource(R.string.action_panel_commands),
                    tint = colors.textMuted,
                    modifier = Modifier.size(20.dp),
                )
            }
        }
        IconButton(onClick = onClose, modifier = Modifier.size(44.dp)) {
            Icon(
                Icons.Outlined.Close,
                contentDescription = stringResource(R.string.action_close_panels),
                tint = colors.textMuted,
                modifier = Modifier.size(20.dp),
            )
        }
    }
}

@Composable
private fun MultiPanelHeader(
    projectName: String,
    projectInfo: ProjectInfo?,
    panels: List<PanelInfo>,
    selectedShow: String?,
    hasCommands: Boolean,
    onSelect: (PanelInfo) -> Unit,
    onOpenCommands: () -> Unit,
    onClose: () -> Unit,
) {
    val colors = HalTheme.colors
    Column(
        Modifier
            .fillMaxWidth()
            .height(64.dp),
        verticalArrangement = Arrangement.Bottom,
    ) {
        if (projectName.isNotBlank()) {
            Row(
                Modifier
                    .fillMaxWidth()
                    .padding(start = 14.dp, end = 12.dp, top = 2.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                projectInfo?.let { ProjectAvatar(it, size = 14.dp) }
                Text(
                    projectName,
                    style = MaterialTheme.typography.labelSmall,
                    color = colors.textFaint,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        Row(
            Modifier
                .fillMaxWidth()
                .height(44.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Row(
                Modifier
                    .weight(1f)
                    .horizontalScroll(rememberScrollState())
                    .padding(start = 8.dp, end = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(4.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                for (panel in panels) {
                    // Keyed by panel: the Subthreads tab comes and goes, shifting positions.
                    key(panel.show) {
                        val isSelected = panel.show == selectedShow
                        // A tab picked from elsewhere (the header's Subthreads pill) may sit past
                        // the strip's edge: scroll it into view.
                        val bringIntoView = remember { BringIntoViewRequester() }
                        LaunchedEffect(isSelected) { if (isSelected) bringIntoView.bringIntoView() }
                        Box(
                            Modifier
                                .bringIntoViewRequester(bringIntoView)
                                .width(IntrinsicSize.Max)
                                .heightIn(min = 44.dp)
                                .clip(HalTheme.shapes.tabTop)
                                .clickable(role = Role.Tab) { onSelect(panel) }
                                .semantics { selected = isSelected },
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = panel.title,
                                style = MaterialTheme.typography.labelLarge,
                                fontWeight = if (isSelected) FontWeight.SemiBold else FontWeight.Normal,
                                color = if (isSelected) colors.text else colors.textMuted,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                            )
                            if (isSelected) {
                                Box(
                                    Modifier
                                        .align(Alignment.BottomCenter)
                                        .fillMaxWidth()
                                        .padding(horizontal = 10.dp)
                                        .height(2.dp)
                                        .clip(HalTheme.shapes.pill)
                                        .background(colors.accent),
                                )
                            }
                        }
                    }
                }
            }
            if (hasCommands) {
                IconButton(onClick = onOpenCommands, modifier = Modifier.size(44.dp)) {
                    Icon(
                        Icons.Outlined.MoreVert,
                        contentDescription = stringResource(R.string.action_panel_commands),
                        tint = colors.textMuted,
                        modifier = Modifier.size(20.dp),
                    )
                }
            }
            IconButton(onClick = onClose, modifier = Modifier.size(44.dp)) {
                Icon(
                    Icons.Outlined.Close,
                    contentDescription = stringResource(R.string.action_close_panels),
                    tint = colors.textMuted,
                    modifier = Modifier.size(20.dp),
                )
            }
        }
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
