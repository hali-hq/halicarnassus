package com.halicarnassus.android.ui

import android.os.SystemClock
import android.view.HapticFeedbackConstants
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.clearText
import androidx.compose.foundation.text.input.rememberTextFieldState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.Sort
import androidx.compose.material.icons.automirrored.outlined.KeyboardArrowRight
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.ArrowDropDown
import androidx.compose.material.icons.filled.Menu
import androidx.compose.material.icons.outlined.ChatBubbleOutline
import androidx.compose.material.icons.outlined.Check
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material.icons.outlined.EditNote
import androidx.compose.material.icons.outlined.KeyboardArrowDown
import androidx.compose.material.icons.outlined.KeyboardArrowUp
import androidx.compose.material.icons.outlined.MoreHoriz
import androidx.compose.material.icons.outlined.MoreVert
import androidx.compose.material.icons.outlined.Search
import androidx.compose.material.icons.outlined.Tune
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarDuration
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.SnackbarResult
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.halicarnassus.android.R
import com.halicarnassus.android.data.ARCHIVED_SEARCH_DEBOUNCE_MS
import com.halicarnassus.android.data.ArchiveAttempt
import com.halicarnassus.android.data.ArchivedList
import com.halicarnassus.android.data.Machine
import com.halicarnassus.core.ClientException
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.PanelInfo
import com.halicarnassus.core.PanelScope
import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.ThreadInfo
import kotlin.math.roundToInt
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.launch

/** The floating tab bar's height, its gap above the navigation bar, and the room a panel leaves for it. */
private val BarHeight = 60.dp
private val BarGap = 12.dp
private val PanelBottomRoom = 92.dp

/** Room under the thread list for the New thread button (and the bar, when it shows). */
private val ThreadsBottomRoomWithBar = 148.dp
private val ThreadsBottomRoom = 88.dp

/**
 * A project's home: its threads (searchable, sortable, with unsent drafts) and
 * its project-wide plugin panels, switched with a floating capsule tab bar at
 * the bottom (hidden when the project has no panels). It sits under the open
 * conversation or new-thread draft in [SlidingPane]; the menu button and the
 * project's name open the Projects drawer over it.
 *
 * [host] keeps the panels mounted while switching tabs or rotating; its
 * `selectedShow` is the open tab ([THREADS_TAB] or a panel's `show`).
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ProjectHubScreen(
    machine: Machine,
    project: String,
    showMacName: Boolean,
    tabPrefs: ProjectTabPrefs,
    host: PanelsHost,
    onOpenDrawer: () -> Unit,
    onOpenThread: (String) -> Unit,
    onNewThread: () -> Unit,
    /** Currently open conversation on this Mac, lightly highlighted in Threads. */
    activeThreadId: String? = null,
    /** Unsent composer text by thread id, for the threads that have some. */
    threadDrafts: Map<String, String> = emptyMap(),
    /** New threads typed but not started in this project, newest first. */
    newThreadDrafts: List<NewThreadDraft> = emptyList(),
    onOpenDraft: (String) -> Unit = {},
    onDiscardDraft: (String) -> Unit = {},
    /** Put a discarded draft back (the snackbar's Undo). */
    onRestoreDraft: (NewThreadDraft) -> Unit = {},
    /** Whether the Threads tab is the one showing, as it changes. */
    onThreadsTabShown: (Boolean) -> Unit = {},
    /**
     * The tab the last project's hub was on ([THREADS_TAB] or a panel's `show`):
     * switching projects opens the same tab here, once this project offers it.
     */
    carriedTab: String? = null,
    /** The user picked a tab: the next project's hub opens on it too. */
    onTabPicked: (String) -> Unit = {},
    showNotices: Boolean = true,
    /** Open an archived thread read only (from the Threads tab's Archived view). */
    onOpenArchived: (ThreadInfo) -> Unit = {},
    /** A thread went to the archive (or was dropped) from this hub. */
    onThreadArchived: (String) -> Unit = {},
) {
    val colors = HalTheme.colors
    val density = LocalDensity.current
    val view = LocalView.current
    val projects by machine.projects.collectAsStateWithLifecycle()
    val threads by machine.threads.collectAsStateWithLifecycle()
    val connection by machine.connection.collectAsStateWithLifecycle()
    val pairing by machine.pairing.collectAsStateWithLifecycle()
    val allPanels by remember(machine, project) { machine.panelsFor(project) }.collectAsStateWithLifecycle()
    val prefValues by tabPrefs.values.collectAsStateWithLifecycle()
    val projectInfo = remember(projects, project) { projects.firstOrNull { it.path == project } }
    val projectName = projectInfo?.name
        ?: if (isProjectlessKey(project)) stringResource(R.string.no_project) else project.trimEnd('/').substringAfterLast('/').ifBlank { project }

    // The project's own panels; thread ones go beside a conversation.
    val panels = remember(allPanels) { allPanels.filter { it.scope == PanelScope.PROJECT } }
    val panelsByKey = remember(panels) { panels.associateBy { it.show } }
    val defaultOrder = remember(panels) { listOf(THREADS_TAB) + panels.map { it.show } }
    val order = remember(prefValues, defaultOrder, machine.hostId, project) {
        resolveTabOrder(tabPrefs.order(prefValues, machine.hostId, project), defaultOrder)
    }
    val split = remember(order) { splitTabs(order) }
    val barVisible = panels.isNotEmpty()
    // Arriving from another project: its tab, not this hub's last one, set
    // before the first frame so Threads doesn't flash (the hub is keyed by
    // project, so this runs once per arrival). A panel that isn't listed yet
    // shows once the catalog offers it; one this project never offers leaves
    // it on Threads.
    // Returns the tab only because lint rejects a remember that returns Unit
    // (RememberReturnType); the write itself must land before the first frame.
    remember(project) {
        carriedTab?.also { host.selectedShow = it }
    }
    val selectedTab = host.selectedShow?.takeIf { it in order } ?: THREADS_TAB
    val selectedPanel = panelsByKey[selectedTab]
    val selectTab: (String) -> Unit = { tab ->
        HalHaptics.click(view)
        host.selectedShow = tab
        onTabPicked(tab)
    }
    val sort = tabPrefs.sort(prefValues)
    val expandedThreads = remember(prefValues, machine.hostId) { tabPrefs.expandedThreads(prefValues, machine.hostId) }

    var showMore by rememberSaveable { mutableStateOf(false) }
    var showCustomize by rememberSaveable { mutableStateOf(false) }
    var showSort by rememberSaveable { mutableStateOf(false) }
    var showPanelCommands by rememberSaveable { mutableStateOf(false) }
    val selectedPanelHandle = selectedPanel?.let { host.liveHandle(panelMountKey(it.show, PanelScope.PROJECT, null)) }
    val panelCommandsFlow = remember(machine, selectedPanelHandle) {
        selectedPanelHandle?.let { machine.commandsFor(it) }
    }
    val panelCommands = panelCommandsFlow?.collectAsStateWithLifecycle()?.value.orEmpty()
    LaunchedEffect(selectedPanelHandle) { showPanelCommands = false }
    LaunchedEffect(panelCommands.isEmpty()) {
        if (panelCommands.isEmpty()) showPanelCommands = false
    }
    val imeInsets = WindowInsets.ime
    val imeVisible by remember(density, imeInsets) { derivedStateOf { imeInsets.getBottom(density) > 0 } }
    val openCustomize = {
        showMore = false
        showCustomize = true
    }

    val snackbar = remember { SnackbarHostState() }
    LaunchedEffect(machine, showNotices) {
        if (showNotices) machine.notices.collect { snackbar.showSnackbar(it) }
    }
    val onThreadsNow by rememberUpdatedState(onThreadsTabShown)
    LaunchedEffect(selectedPanel == null) { onThreadsNow(selectedPanel == null) }
    val scope = rememberCoroutineScope()
    val discardedLabel = stringResource(R.string.draft_discarded)
    val undoLabel = stringResource(R.string.action_undo)
    // Discarding from the list is one tap: the snackbar offers it back.
    val discardDraft: (String) -> Unit = { id ->
        val draft = newThreadDrafts.firstOrNull { it.id == id }
        onDiscardDraft(id)
        if (draft != null) {
            scope.launch {
                snackbar.currentSnackbarData?.dismiss()
                val result = snackbar.showSnackbar(discardedLabel, actionLabel = undoLabel, duration = SnackbarDuration.Long)
                if (result == SnackbarResult.ActionPerformed) onRestoreDraft(draft)
            }
        }
    }
    // The archive: the Threads tab's Archived view, and archiving from a row.
    val supportsArchive by machine.supportsArchive.collectAsStateWithLifecycle()
    var archivedView by rememberSaveable { mutableStateOf(false) }
    val showArchived = archivedView && supportsArchive
    val archivedList = remember(machine, project, scope) { ArchivedList(machine, project, scope) }
    var liveActionsFor by rememberSaveable { mutableStateOf<String?>(null) }
    var archivedActionsFor by remember { mutableStateOf<ThreadInfo?>(null) }
    var confirmDeleteFor by remember { mutableStateOf<ThreadInfo?>(null) }
    val restoredLabel = stringResource(R.string.thread_restored)
    val deletedLabel = stringResource(R.string.thread_deleted)
    val archivedLabel = stringResource(R.string.thread_archived)
    val discardedThreadLabel = stringResource(R.string.thread_discarded)
    val archiver = rememberArchiveController(machine) { id, result ->
        if (result is ArchiveAttempt.Failed) {
            scope.launch { snackbar.showSnackbar(result.message) }
        } else {
            onThreadArchived(id)
        }
    }
    // Archived here or from the conversation over this hub: offer it back, while
    // that's still news. The restore itself runs on the Machine, so it isn't
    // dropped if the hub is covered while it's under way.
    LaunchedEffect(machine, showNotices) {
        if (!showNotices) return@LaunchedEffect
        launch { machine.hubNotices.collect { snackbar.showSnackbar(it) } }
        machine.archived.collect { notice ->
            if (!notice.fresh(SystemClock.elapsedRealtime())) return@collect
            val gen = notice.archiveGen
            snackbar.currentSnackbarData?.dismiss()
            if (gen == null) {
                launch { snackbar.showSnackbar(discardedThreadLabel) }
                return@collect
            }
            launch {
                val result = snackbar.showSnackbar(archivedLabel, actionLabel = undoLabel, duration = SnackbarDuration.Long)
                if (result == SnackbarResult.ActionPerformed) machine.undoArchive(notice.thread, gen)
            }
        }
    }
    val restoreArchived: (ThreadInfo) -> Unit = { thread ->
        thread.archiveGen?.let { gen ->
            scope.launch {
                try {
                    machine.unarchiveThread(thread.id, gen)
                    archivedList.remove(thread.id)
                    snackbar.currentSnackbarData?.dismiss()
                    snackbar.showSnackbar(restoredLabel)
                } catch (e: ClientException) {
                    snackbar.showSnackbar(e.message.orEmpty())
                }
            }
        }
    }
    val deleteArchived: (ThreadInfo) -> Unit = { thread ->
        thread.archiveGen?.let { gen ->
            scope.launch {
                try {
                    machine.deleteArchivedThread(thread.id, gen)
                    archivedList.remove(thread.id)
                    snackbar.currentSnackbarData?.dismiss()
                    snackbar.showSnackbar(deletedLabel)
                } catch (e: ClientException) {
                    snackbar.showSnackbar(e.message.orEmpty())
                }
            }
        }
    }
    val openArchived by rememberUpdatedState(onOpenArchived)
    val archiveView = remember(supportsArchive, showArchived, archivedList, machine) {
        if (supportsArchive) {
            ArchiveView(
                showArchived = showArchived,
                onShowArchived = { archivedView = it },
                list = archivedList,
                revision = machine.archiveRevision,
                onOpen = { openArchived(it) },
                onActions = { archivedActionsFor = it },
                onLiveActions = { liveActionsFor = it },
            )
        } else {
            null
        }
    }
    val listState = rememberLazyListState()
    val threadsAttention = remember(projectInfo, threads) {
        val mine = projectInfo?.let { threadRows(it, threads) }.orEmpty()
        when {
            mine.any { it.thread.needsInput } -> Attention.NEEDS_INPUT
            mine.any { it.thread.unseen } -> Attention.UNSEEN
            else -> Attention.NONE
        }
    }

    var widthDp by remember { mutableFloatStateOf(0f) }
    var heightDp by remember { mutableFloatStateOf(0f) }

    Box(Modifier.fillMaxSize().halCanvasBackground(colors)) {
        Scaffold(
            containerColor = Color.Transparent,
            contentColor = colors.text,
            topBar = {
                HubTopBar(
                    projectInfo = projectInfo,
                    projectless = isProjectlessKey(project),
                    projectName = projectName,
                    subtitle = selectedPanel?.title ?: pairing?.hostName?.takeIf { showMacName },
                    canCustomize = barVisible,
                    hasPanelCommands = selectedPanel != null && panelCommands.isNotEmpty(),
                    onOpenDrawer = onOpenDrawer,
                    onOpenPanelCommands = {
                        HalHaptics.click(view)
                        showPanelCommands = true
                    },
                    onCustomize = {
                        HalHaptics.click(view)
                        showCustomize = true
                    },
                )
            },
            contentWindowInsets = WindowInsets(0),
        ) { padding ->
            Column(Modifier.fillMaxSize().padding(padding)) {
                ConnectionBanner(machine)
                Box(Modifier.weight(1f).fillMaxWidth()) {
                    if (selectedPanel == null) {
                        if (projectInfo == null) {
                            if (projects.isEmpty() && connection !is ConnectionState.Connected) {
                                Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) { PulsingDot(size = 10.dp) }
                            } else {
                                EmptyState(stringResource(R.string.threads_empty))
                            }
                        } else {
                            ThreadsTab(
                                project = projectInfo,
                                threads = threads,
                                sort = sort,
                                expandedThreads = expandedThreads,
                                onToggleExpand = { id, expand ->
                                    tabPrefs.setThreadExpanded(machine.hostId, id, expand, threads)
                                },
                                listState = listState,
                                bottomRoom = if (barVisible) ThreadsBottomRoomWithBar else ThreadsBottomRoom,
                                onOpenSort = {
                                    HalHaptics.click(view)
                                    showSort = true
                                },
                                onOpenThread = onOpenThread,
                                activeThreadId = activeThreadId,
                                threadDrafts = threadDrafts,
                                newThreadDrafts = newThreadDrafts,
                                onOpenDraft = onOpenDraft,
                                onDiscardDraft = discardDraft,
                                archive = archiveView,
                            )
                        }
                    } else {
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
                            CompositionLocalProvider(LocalPanelVisible provides showNotices) {
                                MountedPanelView(
                                    show = selectedPanel.show,
                                    scope = PanelScope.PROJECT,
                                    threadId = null,
                                    title = selectedPanel.title,
                                    widthDp = widthDp,
                                    heightDp = heightDp,
                                    machine = machine,
                                    host = host,
                                    connection = connection,
                                    bottomContentPadding = if (barVisible && !imeVisible) PanelBottomRoom else 0.dp,
                                    handleBack = showNotices,
                                )
                            }
                        }
                    }

                    // Lines peeking out under the floating controls fade out at the screen's edge.
                    if (!imeVisible || selectedPanel == null) {
                        BottomFade(Modifier.align(Alignment.BottomCenter))
                    }
                    // Floating controls over the content.
                    Column(
                        Modifier
                            .align(Alignment.BottomCenter)
                            .fillMaxWidth()
                            .navigationBarsPadding()
                            .padding(bottom = if (barVisible) BarGap else 16.dp),
                        horizontalAlignment = Alignment.End,
                    ) {
                        HalSnackbarHost(snackbar, Modifier.fillMaxWidth())
                        // The Archived view starts nothing: no New thread over it.
                        if (selectedPanel == null && projectInfo != null && !showArchived) {
                            NewThreadButton(
                                onClick = {
                                    HalHaptics.click(view)
                                    onNewThread()
                                },
                                modifier = Modifier.padding(end = 16.dp, bottom = if (barVisible) 12.dp else 0.dp),
                            )
                        }
                        if (barVisible && (!imeVisible || selectedPanel == null)) {
                            Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
                                FloatingTabBar(
                                    tabs = split.bar,
                                    hasMore = split.overflow.isNotEmpty(),
                                    selected = selectedTab,
                                    moreSelected = selectedTab in split.overflow,
                                    panels = panelsByKey,
                                    machine = machine,
                                    threadsAttention = threadsAttention,
                                    onSelect = selectTab,
                                    onMore = {
                                        HalHaptics.click(view)
                                        showMore = true
                                    },
                                    onCustomize = {
                                        view.performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
                                        showCustomize = true
                                    },
                                )
                            }
                        }
                    }
                }
            }
        }
    }

    if (showMore) {
        MoreTabsSheet(
            projectName = projectName,
            tabs = split.overflow,
            panels = panelsByKey,
            machine = machine,
            selected = selectedTab,
            onSelect = { tab ->
                selectTab(tab)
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
            panels = panelsByKey,
            machine = machine,
            onChange = { tabPrefs.setOrder(machine.hostId, project, it, defaultOrder) },
            onDismiss = { showCustomize = false },
        )
    }
    if (showSort) {
        SortSheet(
            sort = sort,
            onSelect = {
                tabPrefs.setSort(it)
                showSort = false
            },
            onDismiss = { showSort = false },
        )
    }
    if (showPanelCommands && selectedPanel != null && selectedPanelHandle != null && panelCommands.isNotEmpty()) {
        PanelCommandsSheet(
            title = selectedPanel.title,
            commands = panelCommands,
            onRun = { cmd -> machine.runViewCommand(selectedPanelHandle, cmd.name) },
            onDismiss = { showPanelCommands = false },
        )
    }
    liveActionsFor?.takeIf { supportsArchive }?.let { id ->
        LiveThreadActionsSheet(
            title = threads[id]?.title ?: stringResource(R.string.untitled_thread),
            onArchive = {
                liveActionsFor = null
                archiver.archive(id)
            },
            onDismiss = { liveActionsFor = null },
        )
    }
    archivedActionsFor?.let { thread ->
        ArchivedThreadActionsSheet(
            title = thread.title ?: stringResource(R.string.untitled_thread),
            onRestore = {
                archivedActionsFor = null
                restoreArchived(thread)
            },
            onDelete = {
                archivedActionsFor = null
                confirmDeleteFor = thread
            },
            onDismiss = { archivedActionsFor = null },
        )
    }
    confirmDeleteFor?.let { thread ->
        DeleteArchivedDialog(
            onConfirm = {
                confirmDeleteFor = null
                deleteArchived(thread)
            },
            onDismiss = { confirmDeleteFor = null },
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

private enum class Attention { NONE, NEEDS_INPUT, UNSEEN }

/**
 * A fade from clear to the canvas over the bottom edge (the navigation bar
 * and a little above it), behind floating controls, so content scrolling
 * under them doesn't end in a hard line at the screen's edge.
 */
@Composable
internal fun BottomFade(modifier: Modifier = Modifier) {
    val colors = HalTheme.colors
    val nav = WindowInsets.navigationBars.asPaddingValues().calculateBottomPadding()
    Box(
        modifier
            .fillMaxWidth()
            .height(nav + 40.dp)
            .background(Brush.verticalGradient(listOf(Color.Transparent, colors.appBg.copy(alpha = 0.78f)))),
    )
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun HubTopBar(
    projectInfo: ProjectInfo?,
    projectless: Boolean,
    projectName: String,
    subtitle: String?,
    canCustomize: Boolean,
    hasPanelCommands: Boolean,
    onOpenDrawer: () -> Unit,
    onOpenPanelCommands: () -> Unit,
    onCustomize: () -> Unit,
) {
    val colors = HalTheme.colors
    Column {
        TopAppBar(
            colors = halTopAppBarColors(),
            title = {
                val switchLabel = stringResource(R.string.hub_switch_project)
                Row(
                    Modifier
                        .clip(HalTheme.shapes.control)
                        .clickable(role = Role.Button, onClickLabel = switchLabel, onClick = onOpenDrawer)
                        .padding(vertical = 4.dp, horizontal = 2.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    if (projectless) {
                        NoProjectIcon(size = 26.dp)
                    } else {
                        projectInfo?.let { ProjectAvatar(it, size = 26.dp) }
                    }
                    Column(Modifier.weight(1f, fill = false)) {
                        Text(
                            projectName,
                            style = MaterialTheme.typography.titleLarge,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        if (!subtitle.isNullOrBlank()) {
                            Text(
                                subtitle,
                                style = MaterialTheme.typography.labelMedium,
                                color = colors.textFaint,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                    Icon(
                        Icons.Outlined.KeyboardArrowDown,
                        contentDescription = null,
                        tint = colors.textFaint,
                        modifier = Modifier.size(20.dp).offset(x = (-4).dp),
                    )
                }
            },
            navigationIcon = {
                IconButton(onClick = onOpenDrawer, modifier = Modifier.size(48.dp)) {
                    Icon(Icons.Filled.Menu, stringResource(R.string.action_open_navigation))
                }
            },
            actions = {
                if (hasPanelCommands) {
                    IconButton(onClick = onOpenPanelCommands) {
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
            },
        )
        HorizontalDivider(color = colors.border)
    }
}

// ---------------------------------------------------------------------------
// Threads tab

@Composable
private fun ThreadsTab(
    project: ProjectInfo,
    threads: Map<String, ThreadInfo>,
    sort: ThreadSort,
    expandedThreads: Set<String>,
    onToggleExpand: (String, Boolean) -> Unit,
    listState: LazyListState,
    bottomRoom: Dp,
    onOpenSort: () -> Unit,
    onOpenThread: (String) -> Unit,
    activeThreadId: String?,
    threadDrafts: Map<String, String>,
    newThreadDrafts: List<NewThreadDraft>,
    onOpenDraft: (String) -> Unit,
    onDiscardDraft: (String) -> Unit,
    /** The Mac's archive, when it offers one. */
    archive: ArchiveView?,
) {
    val colors = HalTheme.colors
    val search = rememberTextFieldState()
    val query = search.text.toString()
    val showArchived = archive?.showArchived == true
    if (archive != null && showArchived) {
        // Read as the user types (once they pause), and again whenever the archive changes.
        val list = archive.list
        LaunchedEffect(list) {
            var first = true
            combine(snapshotFlow { search.text.toString().trim() }, archive.revision) { q, _ -> q }
                .collectLatest { q ->
                    if (!first && q != list.query) delay(ARCHIVED_SEARCH_DEBOUNCE_MS)
                    first = false
                    list.load(q)
                }
        }
    }
    var activeOnly by rememberSaveable { mutableStateOf(false) }
    val all = remember(project, threads) { threadRows(project, threads) }
    val activeCount = remember(all) { all.count { isActiveThread(it.thread) } }
    // Nothing left to filter to: show everything again.
    LaunchedEffect(all, activeCount) { if (all.isNotEmpty() && activeCount == 0) activeOnly = false }
    val rows = remember(project, threads, query, sort, activeOnly, expandedThreads) {
        hubThreadRows(project, threads, query, sort, activeOnly, expandedThreads)
    }
    val drafts = remember(newThreadDrafts, query, activeOnly) { hubDraftRows(newThreadDrafts, query, activeOnly) }
    // Under the navigation bar, or the keyboard while searching, whichever is taller.
    val navBottom = WindowInsets.navigationBars.union(WindowInsets.ime).asPaddingValues().calculateBottomPadding()
    LazyColumn(
        Modifier.fillMaxSize(),
        state = listState,
        contentPadding = PaddingValues(bottom = navBottom + bottomRoom),
    ) {
        if (archive != null) {
            item(key = "view", contentType = "view") {
                ThreadsViewSwitch(
                    archived = showArchived,
                    onSelect = archive.onShowArchived,
                    modifier = Modifier.padding(start = 16.dp, end = 16.dp, top = 12.dp),
                )
            }
        }
        item(key = "search", contentType = "search") {
            SearchField(
                state = search,
                placeholder = stringResource(if (showArchived) R.string.hub_search_archived else R.string.hub_search_threads),
                modifier = Modifier.padding(start = 16.dp, end = 16.dp, top = if (archive != null) 10.dp else 12.dp),
            )
        }
        if (archive != null && showArchived) {
            archivedItems(archive, query)
            return@LazyColumn
        }
        item(key = "chips", contentType = "chips") {
            Row(
                Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState())
                    .padding(horizontal = 16.dp, vertical = 10.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                val sortLabel = sortLabel(sort)
                val sortCd = stringResource(R.string.hub_sort_cd, sortLabel)
                HubChip(
                    label = sortLabel,
                    selected = true,
                    leading = { tint ->
                        Icon(Icons.AutoMirrored.Filled.Sort, null, tint = tint, modifier = Modifier.size(16.dp))
                    },
                    trailing = { tint ->
                        Icon(Icons.Filled.ArrowDropDown, null, tint = tint, modifier = Modifier.size(18.dp))
                    },
                    modifier = Modifier.semantics { contentDescription = sortCd },
                    onClick = onOpenSort,
                )
                if (activeCount > 0) {
                    HubChip(
                        label = stringResource(R.string.hub_active_filter, activeCount),
                        selected = activeOnly,
                        onClick = { activeOnly = !activeOnly },
                    )
                }
            }
            HorizontalDivider(color = colors.border)
        }
        items(drafts, key = { "draft:${it.id}" }, contentType = { "draft" }) { draft ->
            HubDraftRow(draft, onOpen = { onOpenDraft(draft.id) }, onDiscard = { onDiscardDraft(draft.id) })
            HorizontalDivider(color = colors.border)
        }
        items(rows, key = { it.thread.id }, contentType = { "thread" }) { row ->
            HubThreadRow(
                row = row,
                draft = threadDrafts[row.thread.id],
                selected = row.thread.id == activeThreadId,
                onToggleFold = { onToggleExpand(row.thread.id, row.isFolded) },
                onLongPress = archive?.let { a -> { a.onLiveActions(row.thread.id) } },
            ) { onOpenThread(row.thread.id) }
            HorizontalDivider(color = colors.border)
        }
        if (rows.isEmpty() && drafts.isEmpty()) {
            item(key = "empty", contentType = "empty") {
                Text(
                    stringResource(if (all.isEmpty()) R.string.threads_empty else R.string.hub_no_matches),
                    style = MaterialTheme.typography.bodyMedium,
                    color = colors.textFaint,
                    modifier = Modifier.padding(horizontal = 20.dp, vertical = 24.dp),
                )
            }
        }
    }
}

@Composable
private fun sortLabel(sort: ThreadSort): String = stringResource(
    when (sort) {
        ThreadSort.RECENT -> R.string.hub_sort_recent
        ThreadSort.NEEDS_INPUT -> R.string.hub_sort_needs_input
        ThreadSort.RUNNING_FIRST -> R.string.hub_sort_running
        ThreadSort.NAME -> R.string.hub_sort_name
    },
)

@Composable
private fun SearchField(state: TextFieldState, placeholder: String, modifier: Modifier = Modifier) {
    val query = state.text
    val colors = HalTheme.colors
    val shape = HalTheme.shapes.control
    Row(
        modifier
            .fillMaxWidth()
            .heightIn(min = 48.dp)
            .clip(shape)
            .background(colors.surfaceOpaque)
            .border(1.dp, colors.border, shape)
            .padding(start = 14.dp, end = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Icon(Icons.Outlined.Search, null, tint = colors.textFaint, modifier = Modifier.size(20.dp))
        Box(Modifier.weight(1f), contentAlignment = Alignment.CenterStart) {
            if (query.isEmpty()) {
                Text(
                    placeholder,
                    style = MaterialTheme.typography.bodyLarge,
                    color = colors.textFaint,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            BasicTextField(
                state = state,
                lineLimits = TextFieldLineLimits.SingleLine,
                textStyle = MaterialTheme.typography.bodyLarge.copy(color = colors.text),
                cursorBrush = SolidColor(colors.accent),
                modifier = Modifier.fillMaxWidth().semantics { contentDescription = placeholder },
            )
        }
        if (query.isNotEmpty()) {
            IconButton(onClick = { state.clearText() }, modifier = Modifier.size(40.dp)) {
                Icon(
                    Icons.Outlined.Close,
                    contentDescription = stringResource(R.string.hub_clear_search),
                    tint = colors.textMuted,
                    modifier = Modifier.size(18.dp),
                )
            }
        } else {
            Spacer(Modifier.width(10.dp))
        }
    }
}

@Composable
private fun HubChip(
    label: String,
    selected: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    leading: (@Composable (Color) -> Unit)? = null,
    trailing: (@Composable (Color) -> Unit)? = null,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val shape = HalTheme.shapes.control
    val tint = if (selected) (if (colors.isLight) colors.text else colors.accent) else colors.textMuted
    Row(
        modifier
            .heightIn(min = 36.dp)
            .clip(shape)
            .background(if (selected) colors.accentSoft else Color.Transparent)
            .border(1.dp, if (selected) colors.accent.copy(alpha = 0.45f) else colors.border, shape)
            .clickable(role = Role.Button) {
                HalHaptics.click(view)
                onClick()
            }
            .semantics { this.selected = selected }
            .padding(start = if (leading != null) 10.dp else 14.dp, end = if (trailing != null) 6.dp else 14.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        leading?.invoke(tint)
        Text(
            label,
            style = MaterialTheme.typography.labelLarge,
            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
            color = tint,
            maxLines = 1,
        )
        trailing?.invoke(tint)
    }
}

/**
 * A thread in the Project Hub: title and how long ago, then a status pill,
 * branch and model, the unsent [draft] under them when there is one, and
 * background chips plus the turn-state icon at the bottom right when active.
 */
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun HubThreadRow(
    row: ThreadRow,
    draft: String?,
    selected: Boolean = false,
    onToggleFold: () -> Unit = {},
    /** Its actions (Archive), on a long press. */
    onLongPress: (() -> Unit)? = null,
    onClick: () -> Unit,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val thread = row.thread
    val actionsLabel = stringResource(R.string.action_open_thread_actions)
    val rowBg = when {
        thread.needsInput -> colors.warningSoft
        selected -> colors.selection
        else -> Color.Transparent
    }
    val hasStatus = isActiveThread(thread)
    val hasBg = hasBackgroundWork(thread)
    val hasMeta = thread.needsInput || thread.running ||
        !thread.branch.isNullOrBlank() || !thread.modelName.isNullOrBlank()
    Column(
        Modifier
            .fillMaxWidth()
            .background(rowBg)
            .combinedClickable(
                onClick = {
                    HalHaptics.click(view)
                    onClick()
                },
                onLongClick = onLongPress?.let { press ->
                    {
                        view.performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
                        press()
                    }
                },
                onLongClickLabel = if (onLongPress != null) actionsLabel else null,
            )
            .semantics { this.selected = selected }
            .heightIn(min = 64.dp)
            .padding(start = (16 + row.depth * 18).dp, end = 16.dp, top = 12.dp, bottom = 12.dp),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(
                thread.title ?: stringResource(R.string.untitled_thread),
                style = MaterialTheme.typography.bodyLarge,
                fontWeight = if (thread.unseen || thread.needsInput) FontWeight.SemiBold else FontWeight.Medium,
                color = colors.text,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            if (thread.background) {
                BackgroundThreadIcon(Modifier.padding(top = 3.dp), size = 14.dp)
            }
            Text(
                shortRelativeTime(thread.updatedAt),
                style = MaterialTheme.typography.labelMedium,
                color = colors.textFaint,
                maxLines = 1,
                modifier = Modifier.padding(top = 2.dp),
            )
        }
        if (draft != null) {
            if (hasMeta) HubThreadMeta(thread)
            Row(
                Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                DraftLine(draft, Modifier.weight(1f))
                if (row.subthreads > 0) SubthreadFoldButton(row, onToggleFold)
                if (hasBg) BackgroundStatusChips(thread)
                if (hasStatus) ThreadStatusIcon(thread, size = 16.dp)
            }
        } else if (hasMeta || hasStatus || hasBg || row.subthreads > 0) {
            Row(
                Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Box(Modifier.weight(1f)) {
                    if (hasMeta) HubThreadMeta(thread)
                }
                if (row.subthreads > 0) SubthreadFoldButton(row, onToggleFold)
                if (hasBg) BackgroundStatusChips(thread)
                if (hasStatus) ThreadStatusIcon(thread, size = 16.dp)
            }
        }
    }
}

/** Pill toggle on a parent thread row: collapses its subthreads, or shows how many are hidden. */
@Composable
private fun SubthreadFoldButton(
    row: ThreadRow,
    onToggleFold: () -> Unit,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val folded = row.isFolded
    val cd = if (folded) {
        pluralStringResource(R.plurals.hub_expand_subthreads, row.hidden, row.hidden)
    } else {
        stringResource(R.string.hub_collapse_subthreads)
    }
    Row(
        Modifier
            .clip(HalTheme.shapes.pill)
            .background(colors.surfaceRaised)
            .border(1.dp, colors.border, HalTheme.shapes.pill)
            .clickable(role = Role.Button, onClickLabel = cd) {
                HalHaptics.click(view)
                onToggleFold()
            }
            .semantics { contentDescription = cd }
            .heightIn(min = 28.dp)
            .widthIn(min = 34.dp)
            .padding(horizontal = 8.dp, vertical = 3.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(2.dp, Alignment.CenterHorizontally),
    ) {
        Icon(
            if (folded) Icons.AutoMirrored.Outlined.KeyboardArrowRight else Icons.Outlined.KeyboardArrowDown,
            contentDescription = null,
            tint = colors.textMuted,
            modifier = Modifier.size(16.dp),
        )
        if (folded) {
            Text(
                row.hidden.toString(),
                style = MaterialTheme.typography.labelMedium,
                color = colors.textMuted,
                maxLines = 1,
            )
        }
    }
}

/** `Draft` and the draft's first line, under a thread with unsent composer text. */
@Composable
private fun DraftLine(text: String, modifier: Modifier = Modifier) {
    val colors = HalTheme.colors
    Row(
        modifier,
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        DraftBadge()
        Text(
            draftPreview(text),
            style = MaterialTheme.typography.bodySmall,
            color = colors.textMuted,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

@Composable
private fun DraftBadge() {
    val colors = HalTheme.colors
    Text(
        stringResource(R.string.draft_badge),
        style = MaterialTheme.typography.labelMedium,
        fontWeight = FontWeight.SemiBold,
        color = if (colors.isLight) colors.text else colors.accent,
        maxLines = 1,
        modifier = Modifier
            .clip(HalTheme.shapes.badge)
            .background(colors.accentSoft)
            .padding(horizontal = 7.dp, vertical = 2.dp),
    )
}

/**
 * A new thread typed but not started, at the top of the threads: its prompt,
 * how long ago, a `Draft` badge and the model, and a button to throw it away.
 */
@Composable
private fun HubDraftRow(draft: NewThreadDraft, onOpen: () -> Unit, onDiscard: () -> Unit) {
    val colors = HalTheme.colors
    val view = LocalView.current
    Row(
        Modifier
            .fillMaxWidth()
            .clickable {
                HalHaptics.click(view)
                onOpen()
            }
            .heightIn(min = 64.dp)
            .padding(start = 16.dp, end = 4.dp, top = 12.dp, bottom = 12.dp),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Icon(
            Icons.Outlined.EditNote,
            contentDescription = null,
            tint = if (colors.isLight) colors.text else colors.accent,
            modifier = Modifier.padding(top = 1.dp).size(20.dp),
        )
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                Text(
                    draftPreview(draft.text),
                    style = MaterialTheme.typography.bodyLarge,
                    fontWeight = FontWeight.Medium,
                    color = colors.text,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                Text(
                    shortRelativeTime(draft.updatedAt / 1000),
                    style = MaterialTheme.typography.labelMedium,
                    color = colors.textFaint,
                    maxLines = 1,
                    modifier = Modifier.padding(top = 2.dp),
                )
            }
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                DraftBadge()
                Text(
                    stringResource(R.string.draft_new_thread),
                    style = MaterialTheme.typography.bodySmall,
                    color = colors.textFaint,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        IconButton(
            onClick = {
                HalHaptics.reject(view)
                onDiscard()
            },
            modifier = Modifier.size(44.dp),
        ) {
            Icon(
                Icons.Outlined.Close,
                contentDescription = stringResource(R.string.action_discard_draft),
                tint = colors.textMuted,
                modifier = Modifier.size(20.dp),
            )
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun HubThreadMeta(thread: ThreadInfo) {
    val colors = HalTheme.colors
    val status = when {
        thread.needsInput -> stringResource(R.string.hub_waiting) to colors.warning
        thread.running -> stringResource(R.string.hub_running) to colors.info
        else -> null
    }
    val branch = thread.branch?.takeIf { it.isNotBlank() }
    val model = thread.modelName?.takeIf { it.isNotBlank() }
    if (status == null && branch == null && model == null) return
    // Wraps rather than squeezing: at large text or on a narrow phone, branch and
    // model move under the status pill instead of shrinking to nothing.
    FlowRow(
        horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalArrangement = Arrangement.spacedBy(4.dp),
        itemVerticalAlignment = Alignment.CenterVertically,
    ) {
        status?.let { (label, color) ->
            Text(
                label,
                style = MaterialTheme.typography.labelMedium,
                fontWeight = FontWeight.SemiBold,
                color = color,
                maxLines = 1,
                modifier = Modifier
                    .clip(HalTheme.shapes.badge)
                    .background(color.copy(alpha = 0.16f))
                    .padding(horizontal = 7.dp, vertical = 2.dp),
            )
        }
        if (branch != null || model != null) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                branch?.let {
                    WorktreeBranch(
                        it,
                        thread.worktreeStatus,
                        style = MaterialTheme.typography.bodySmall.copy(fontFamily = CodeFont, fontSize = 12.sp),
                        modifier = Modifier.weight(1f, fill = false),
                    )
                }
                model?.let {
                    if (branch != null) {
                        Text(
                            "·",
                            style = MaterialTheme.typography.bodySmall,
                            color = colors.textFaint,
                            modifier = Modifier.clearAndSetSemantics {},
                        )
                    }
                    Text(
                        it,
                        style = MaterialTheme.typography.bodySmall,
                        color = colors.textFaint,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }
}

/** The floating stadium `+ New thread` button. */
@Composable
private fun NewThreadButton(onClick: () -> Unit, modifier: Modifier = Modifier) {
    val colors = HalTheme.colors
    val shape = HalTheme.shapes.pill
    Row(
        modifier
            .shadow(elevation = 10.dp, shape = shape)
            .clip(shape)
            .background(colors.accent)
            .clickable(role = Role.Button, onClick = onClick)
            .height(56.dp)
            .padding(start = 18.dp, end = 22.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Icon(Icons.Filled.Add, contentDescription = null, tint = colors.appBg, modifier = Modifier.size(22.dp))
        Text(
            stringResource(R.string.hub_new_thread),
            style = MaterialTheme.typography.titleSmall,
            fontWeight = FontWeight.SemiBold,
            color = colors.appBg,
        )
    }
}

// ---------------------------------------------------------------------------
// The floating tab bar

/**
 * The floating capsule: up to [TAB_BAR_SLOTS] tabs, `More` taking the last
 * when they don't all fit, the open one on a full-height pill. A long press
 * on any tab opens Customize tabs.
 */
@Composable
private fun FloatingTabBar(
    tabs: List<String>,
    hasMore: Boolean,
    selected: String,
    moreSelected: Boolean,
    panels: Map<String, PanelInfo>,
    machine: Machine,
    threadsAttention: Attention,
    onSelect: (String) -> Unit,
    onMore: () -> Unit,
    onCustomize: () -> Unit,
) {
    val colors = HalTheme.colors
    val shape = HalTheme.shapes.pill
    val tabsLabel = stringResource(R.string.hub_tabs)
    Row(
        Modifier
            .padding(horizontal = 16.dp)
            .widthIn(max = 460.dp)
            .fillMaxWidth()
            .shadow(elevation = 10.dp, shape = shape)
            .clip(shape)
            .background(colors.menuBg)
            .border(1.dp, if (colors.isLight) colors.border else colors.borderStrong, shape)
            .height(BarHeight)
            .padding(4.dp)
            .semantics { contentDescription = tabsLabel },
    ) {
        for (tab in tabs) {
            val panel = panels[tab]
            val title = panel?.title ?: stringResource(R.string.hub_tab_threads)
            val attention = if (tab == THREADS_TAB) threadsAttention else Attention.NONE
            TabSlot(
                label = title,
                selected = tab == selected,
                attention = attention,
                onClick = { onSelect(tab) },
                onLongClick = onCustomize,
                icon = { tint -> TabIcon(tab, panel, machine, tint, 22.dp) },
            )
        }
        if (hasMore) {
            TabSlot(
                label = stringResource(R.string.hub_tab_more),
                selected = moreSelected,
                attention = Attention.NONE,
                onClick = onMore,
                onLongClick = onCustomize,
                icon = { tint ->
                    Icon(Icons.Outlined.MoreHoriz, null, tint = tint, modifier = Modifier.size(22.dp))
                },
            )
        }
    }
}

@Composable
private fun TabIcon(tab: String, panel: PanelInfo?, machine: Machine, tint: Color, size: Dp) {
    if (tab == THREADS_TAB || panel == null) {
        Icon(Icons.Outlined.ChatBubbleOutline, null, tint = tint, modifier = Modifier.size(size))
    } else {
        PanelIcon(machine, panel.icon, tint = tint, size = size)
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun androidx.compose.foundation.layout.RowScope.TabSlot(
    label: String,
    selected: Boolean,
    attention: Attention,
    onClick: () -> Unit,
    onLongClick: () -> Unit,
    icon: @Composable (Color) -> Unit,
) {
    val colors = HalTheme.colors
    val light = colors.isLight
    val tint = when {
        !selected -> colors.textMuted
        light -> colors.text
        else -> colors.accent
    }
    val news = when (attention) {
        Attention.NEEDS_INPUT -> stringResource(R.string.hub_threads_needs_input)
        Attention.UNSEEN -> stringResource(R.string.hub_threads_unseen)
        Attention.NONE -> null
    }
    Column(
        Modifier
            .weight(1f)
            .fillMaxHeight()
            .clip(HalTheme.shapes.pill)
            .background(if (selected) colors.accentSoft else Color.Transparent)
            .combinedClickable(
                role = Role.Tab,
                onClick = onClick,
                onLongClick = onLongClick,
                onLongClickLabel = stringResource(R.string.hub_customize_tabs),
            )
            .semantics {
                this.selected = selected
                if (news != null) contentDescription = news
            },
        verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Box {
            icon(tint)
            if (attention != Attention.NONE) {
                // A cutout ring in the slot's colour separates it from the icon.
                val behind = if (selected) colors.accentSoft.compositeOver(colors.menuBg) else colors.menuBg
                Box(
                    Modifier
                        .align(Alignment.TopEnd)
                        .offset(x = 5.5.dp, y = (-3.5).dp)
                        .size(11.dp)
                        .clip(HalTheme.shapes.pill)
                        .background(behind)
                        .padding(1.5.dp)
                        .clip(HalTheme.shapes.pill)
                        .background(if (attention == Attention.NEEDS_INPUT) colors.warning else colors.success),
                )
            }
        }
        Text(
            label,
            style = MaterialTheme.typography.labelSmall,
            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
            color = tint,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.padding(horizontal = 6.dp),
        )
    }
}

// ---------------------------------------------------------------------------
// Sheets

@Composable
private fun MoreTabsSheet(
    projectName: String,
    tabs: List<String>,
    panels: Map<String, PanelInfo>,
    machine: Machine,
    selected: String,
    onSelect: (String) -> Unit,
    onCustomize: () -> Unit,
    onDismiss: () -> Unit,
) {
    val colors = HalTheme.colors
    HalSheet(
        onDismiss,
        pinned = {
            Text(
                stringResource(R.string.hub_more_title, projectName).uppercase(),
                style = MaterialTheme.typography.labelMedium,
                fontWeight = FontWeight.SemiBold,
                color = colors.textFaint,
                modifier = Modifier.padding(start = 4.dp, bottom = 4.dp),
            )
        },
        footer = {
            HorizontalDivider(color = colors.border)
            SheetRow(
                title = stringResource(R.string.hub_customize_tabs),
                selected = false,
                icon = { tint -> Icon(Icons.Outlined.Tune, null, tint = tint, modifier = Modifier.size(18.dp)) },
                onClick = onCustomize,
            )
        },
    ) {
        for (tab in tabs) {
            val panel = panels[tab]
            SheetRow(
                title = panel?.title ?: stringResource(R.string.hub_tab_threads),
                selected = tab == selected,
                icon = { tint -> TabIcon(tab, panel, machine, tint, 18.dp) },
                onClick = { onSelect(tab) },
            )
        }
    }
}

@Composable
internal fun SheetRow(
    title: String,
    selected: Boolean,
    icon: @Composable (Color) -> Unit,
    onClick: () -> Unit,
    trailing: (@Composable () -> Unit)? = null,
    /** A destructive action (Delete): red text and icon on a red-tinted tile. */
    danger: Boolean = false,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val tint = when {
        danger -> colors.danger
        selected -> colors.accent
        else -> colors.textMuted
    }
    Row(
        Modifier
            .fillMaxWidth()
            .clip(HalTheme.shapes.control)
            .background(if (selected) colors.selection else Color.Transparent)
            .clickable(role = Role.Button) {
                HalHaptics.click(view)
                onClick()
            }
            .heightIn(min = 52.dp)
            .padding(horizontal = 10.dp, vertical = 6.dp)
            .semantics { this.selected = selected },
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Box(
            Modifier
                .size(34.dp)
                .clip(HalTheme.shapes.item)
                .background(
                    when {
                        danger -> colors.dangerSoft
                        selected -> colors.accentSoft
                        else -> colors.surfaceHover
                    },
                ),
            contentAlignment = Alignment.Center,
        ) { icon(tint) }
        Text(
            title,
            style = MaterialTheme.typography.bodyLarge,
            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
            color = if (danger) colors.danger else colors.text,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
        )
        trailing?.invoke()
    }
}

/** Reorder the Project Hub's tabs with Move up / Move down, or reset them to the catalog's order. */
@Composable
private fun CustomizeTabsSheet(
    order: List<String>,
    defaultOrder: List<String>,
    panels: Map<String, PanelInfo>,
    machine: Machine,
    onChange: (List<String>) -> Unit,
    onDismiss: () -> Unit,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val overflows = order.size > TAB_BAR_SLOTS
    val inBar = if (overflows) TAB_BAR_SLOTS - 1 else order.size
    HalSheet(
        onDismiss,
        pinned = {
            Row(verticalAlignment = Alignment.CenterVertically) {
                SheetHeading(stringResource(R.string.hub_customize_tabs), Modifier.weight(1f))
                TextButton(
                    onClick = {
                        HalHaptics.click(view)
                        onChange(defaultOrder)
                    },
                    enabled = order != defaultOrder,
                ) {
                    Text(
                        stringResource(R.string.hub_reset_tabs),
                        color = if (order != defaultOrder) colors.accent else colors.textFaint,
                    )
                }
            }
            Text(
                stringResource(if (overflows) R.string.hub_customize_body_more else R.string.hub_customize_body),
                style = MaterialTheme.typography.bodyMedium,
                color = colors.textMuted,
            )
        },
    ) {
        order.forEachIndexed { index, tab ->
            if (overflows && (index == 0 || index == inBar)) {
                Text(
                    stringResource(if (index == 0) R.string.hub_in_bar else R.string.hub_in_more).uppercase(),
                    style = MaterialTheme.typography.labelSmall,
                    fontWeight = FontWeight.SemiBold,
                    color = colors.textFaint,
                    modifier = Modifier.padding(start = 4.dp, top = if (index == 0) 4.dp else 10.dp),
                )
            }
            val panel = panels[tab]
            val title = panel?.title ?: stringResource(R.string.hub_tab_threads)
            Row(
                Modifier
                    .fillMaxWidth()
                    .clip(HalTheme.shapes.control)
                    .background(colors.surfaceHover.copy(alpha = 0.5f))
                    .heightIn(min = 52.dp)
                    .padding(start = 10.dp, end = 2.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Box(
                    Modifier.size(34.dp).clip(HalTheme.shapes.item).background(colors.surfaceHover),
                    contentAlignment = Alignment.Center,
                ) { TabIcon(tab, panel, machine, colors.textMuted, 18.dp) }
                Text(
                    title,
                    style = MaterialTheme.typography.bodyLarge,
                    color = colors.text,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                MoveButton(
                    up = true,
                    title = title,
                    enabled = index > 0,
                    onClick = { onChange(moveTab(order, index, -1)) },
                )
                MoveButton(
                    up = false,
                    title = title,
                    enabled = index < order.lastIndex,
                    onClick = { onChange(moveTab(order, index, 1)) },
                )
            }
        }
    }
}

@Composable
private fun MoveButton(up: Boolean, title: String, enabled: Boolean, onClick: () -> Unit) {
    val colors = HalTheme.colors
    val view = LocalView.current
    IconButton(
        onClick = {
            HalHaptics.click(view)
            onClick()
        },
        enabled = enabled,
        modifier = Modifier.size(44.dp),
    ) {
        Icon(
            if (up) Icons.Outlined.KeyboardArrowUp else Icons.Outlined.KeyboardArrowDown,
            contentDescription = stringResource(if (up) R.string.hub_move_up else R.string.hub_move_down, title),
            tint = if (enabled) colors.textMuted else colors.textFaint.copy(alpha = 0.4f),
        )
    }
}

@Composable
private fun SortSheet(sort: ThreadSort, onSelect: (ThreadSort) -> Unit, onDismiss: () -> Unit) {
    val colors = HalTheme.colors
    HalSheet(onDismiss, pinned = { SheetHeading(stringResource(R.string.hub_sort_title)) }) {
        for (option in ThreadSort.entries) {
            val selected = option == sort
            SheetRow(
                title = sortLabel(option),
                selected = selected,
                icon = { tint ->
                    Icon(Icons.AutoMirrored.Filled.Sort, null, tint = tint, modifier = Modifier.size(18.dp))
                },
                onClick = { onSelect(option) },
                trailing = if (selected) {
                    { Icon(Icons.Outlined.Check, null, tint = colors.accent, modifier = Modifier.size(20.dp)) }
                } else {
                    null
                },
            )
        }
    }
}

// ---------------------------------------------------------------------------
// Archived threads

/** The Threads tab's archive: the Active / Archived switch and what the Archived view needs. */
private class ArchiveView(
    val showArchived: Boolean,
    val onShowArchived: (Boolean) -> Unit,
    val list: ArchivedList,
    /** Moves when the Mac's archive changed (or the phone reconnected). */
    val revision: StateFlow<Long>,
    val onOpen: (ThreadInfo) -> Unit,
    val onActions: (ThreadInfo) -> Unit,
    /** A live thread's actions (Archive). */
    val onLiveActions: (String) -> Unit,
)

/** The Archived view's rows: the list, or why there's none, then more as it scrolls. */
private fun LazyListScope.archivedItems(archive: ArchiveView, query: String) {
    val list = archive.list
    item(key = "archived-top", contentType = "divider") {
        HorizontalDivider(color = HalTheme.colors.border, modifier = Modifier.padding(top = 12.dp))
    }
    items(list.threads, key = { "archived:${it.id}" }, contentType = { "archived" }) { thread ->
        ArchivedThreadRow(thread, onOpen = { archive.onOpen(thread) }, onActions = { archive.onActions(thread) })
        HorizontalDivider(color = HalTheme.colors.border)
    }
    when {
        // A page or a refresh failed under what shows: say so, and try that again.
        list.error != null -> item(key = "archived-error", contentType = "empty") {
            ArchivedRetry(list.error.orEmpty(), list::retry, Modifier.padding(horizontal = 20.dp, vertical = 24.dp))
        }
        list.threads.isNotEmpty() && list.hasMore -> item(key = "archived-more", contentType = "more") {
            // Shown means scrolled down to it: read the next page.
            LaunchedEffect(list.threads.size) { list.loadMore() }
            Box(Modifier.fillMaxWidth().padding(16.dp), contentAlignment = Alignment.Center) {
                PulsingDot(size = 8.dp)
            }
        }
        list.threads.isNotEmpty() -> {}
        !list.loaded || list.loading -> item(key = "archived-loading", contentType = "empty") {
            Box(Modifier.fillMaxWidth().padding(24.dp), contentAlignment = Alignment.Center) { PulsingDot(size = 10.dp) }
        }
        else -> item(key = "archived-empty", contentType = "empty") {
            Text(
                stringResource(if (query.isBlank()) R.string.archived_empty else R.string.archived_no_matches),
                style = MaterialTheme.typography.bodyMedium,
                color = HalTheme.colors.textFaint,
                modifier = Modifier.padding(horizontal = 20.dp, vertical = 24.dp),
            )
        }
    }
}

/** The archived list couldn't be read: why, and Retry. */
@Composable
private fun ArchivedRetry(why: String, onRetry: () -> Unit, modifier: Modifier = Modifier) {
    val colors = HalTheme.colors
    Column(modifier, verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text(
            stringResource(R.string.archived_load_failed),
            style = MaterialTheme.typography.bodyMedium,
            color = colors.textMuted,
        )
        if (why.isNotBlank()) {
            Text(why, style = MaterialTheme.typography.bodySmall, color = colors.textFaint)
        }
        TextButton(onClick = onRetry, modifier = Modifier.heightIn(min = 48.dp)) {
            Text(stringResource(R.string.action_retry), color = colors.accent)
        }
    }
}

/** Active / Archived: which of the project's threads the tab lists. */
@Composable
private fun ThreadsViewSwitch(archived: Boolean, onSelect: (Boolean) -> Unit, modifier: Modifier = Modifier) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val shape = HalTheme.shapes.control
    Row(
        modifier
            .fillMaxWidth()
            .heightIn(min = 54.dp)
            .clip(shape)
            .background(colors.surfaceOpaque)
            .border(1.dp, colors.border, shape)
            .padding(3.dp)
            .selectableGroup(),
        horizontalArrangement = Arrangement.spacedBy(3.dp),
    ) {
        for ((value, label) in listOf(false to R.string.hub_threads_active, true to R.string.hub_threads_archived)) {
            val on = value == archived
            Box(
                Modifier
                    .weight(1f)
                    .heightIn(min = 48.dp)
                    .clip(HalTheme.shapes.item)
                    .background(if (on) colors.accentSoft else Color.Transparent)
                    .selectable(selected = on, role = Role.Tab) {
                        if (!on) {
                            HalHaptics.click(view)
                            onSelect(value)
                        }
                    },
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    stringResource(label),
                    style = MaterialTheme.typography.labelLarge,
                    fontWeight = if (on) FontWeight.SemiBold else FontWeight.Medium,
                    color = if (on) (if (colors.isLight) colors.text else colors.accent) else colors.textMuted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.padding(horizontal = 8.dp),
                )
            }
        }
    }
}

/**
 * An archived thread: its title and when it was archived. A tap opens it read
 * only; the ⋯ button (or a long press) offers Restore and Delete.
 */
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun ArchivedThreadRow(thread: ThreadInfo, onOpen: () -> Unit, onActions: () -> Unit) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val title = thread.title ?: stringResource(R.string.untitled_thread)
    val actionsCd = stringResource(R.string.archived_actions_cd, title)
    val longClickLabel = stringResource(R.string.archived_actions_long_click, title)
    Row(
        Modifier
            .fillMaxWidth()
            .combinedClickable(
                onClick = {
                    HalHaptics.click(view)
                    onOpen()
                },
                onLongClick = {
                    view.performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
                    onActions()
                },
                onLongClickLabel = longClickLabel,
            )
            .heightIn(min = 64.dp)
            .padding(start = 16.dp, end = 4.dp, top = 10.dp, bottom = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Text(
                title,
                style = MaterialTheme.typography.bodyLarge,
                fontWeight = FontWeight.Medium,
                color = colors.textMuted,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                archivedWhen(thread.archivedAt ?: thread.updatedAt),
                style = MaterialTheme.typography.bodySmall,
                color = colors.textFaint,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        IconButton(
            onClick = {
                HalHaptics.click(view)
                onActions()
            },
            modifier = Modifier.size(48.dp),
        ) {
            Icon(Icons.Outlined.MoreVert, contentDescription = actionsCd, tint = colors.textMuted)
        }
    }
}
