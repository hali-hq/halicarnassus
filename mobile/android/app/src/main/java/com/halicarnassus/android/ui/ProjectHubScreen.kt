package com.halicarnassus.android.ui

import android.os.SystemClock
import android.view.HapticFeedbackConstants
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.tween
import androidx.compose.animation.expandHorizontally
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkHorizontally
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
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.navigationBarsPadding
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
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.clearText
import androidx.compose.foundation.text.input.rememberTextFieldState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.Sort
import androidx.compose.material.icons.automirrored.outlined.KeyboardArrowRight
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.ArrowDropDown
import androidx.compose.material.icons.outlined.ChatBubbleOutline
import androidx.compose.material.icons.outlined.Check
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material.icons.outlined.EditNote
import androidx.compose.material.icons.outlined.KeyboardArrowDown
import androidx.compose.material.icons.outlined.MoreVert
import androidx.compose.material.icons.outlined.Search
import androidx.compose.material.icons.outlined.Tune
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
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
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.collapse
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.expand
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.halicarnassus.android.HalApp
import com.halicarnassus.android.R
import com.halicarnassus.android.data.ARCHIVED_SEARCH_DEBOUNCE_MS
import com.halicarnassus.android.data.ArchiveAttempt
import com.halicarnassus.android.data.ArchivedList
import com.halicarnassus.android.data.Machine
import com.halicarnassus.android.data.PROJECT_ARCHIVE
import com.halicarnassus.android.data.ProjectArchive
import com.halicarnassus.core.ClientException
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.PanelScope
import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.ThreadInfo
import kotlin.math.roundToInt
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch

/** Room under the thread list for the New thread button (and the bar, when it shows). */
private val ThreadsBottomRoomWithBar = 148.dp
private val ThreadsBottomRoom = 88.dp

/** Scroll distance before the floating `+ New thread` pill collapses to a `+` circle. */
private val NewThreadCollapseThreshold = 48.dp

/** Show the full `+ New thread` label near the top of the list; collapse to `+` once scrolled down. */
internal fun isNewThreadButtonExpanded(
    firstVisibleItemIndex: Int,
    firstVisibleItemScrollOffsetPx: Int,
    thresholdPx: Int,
): Boolean = firstVisibleItemIndex == 0 && firstVisibleItemScrollOffsetPx < thresholdPx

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
    /** Draft store collected while visible so hidden hubs never recompose on typing. */
    draftStore: DraftStore,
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
    /** Docked side-by-side beside a conversation on wide screens. */
    docked: Boolean = false,
    /** Whether this hub is visible on screen (for mounted project panels and hub snackbars). */
    visible: Boolean = true,
    /** Show shared Mac notices here (false when a side-by-side conversation already shows them). */
    showNotices: Boolean = true,
    /** Open an archived thread read only (from the Threads tab). */
    onOpenArchived: (ThreadInfo) -> Unit = {},
    /** A thread went to the archive (or was dropped) from this hub. */
    onThreadArchived: (String) -> Unit = {},
) {
    val colors = HalTheme.colors
    val density = LocalDensity.current
    val view = LocalView.current
    val projects by machine.projects.collectAsStateWithLifecycle()
    val threads by machine.threads.collectAsStateWhileVisible()
    val connection by machine.connection.collectAsStateWithLifecycle()
    val pairing by machine.pairing.collectAsStateWithLifecycle()
    val allPanels by remember(machine, project) { machine.panelsFor(project) }.collectAsStateWithLifecycle()
    val initialOrder = remember(tabPrefs, machine.hostId, project) {
        tabPrefs.order(tabPrefs.values.value, machine.hostId, project)
    }
    val savedOrder by remember(tabPrefs, machine.hostId, project) {
        tabPrefs.orderFlow(machine.hostId, project)
    }.collectAsStateWhileVisible(initialValue = initialOrder)
    val initialSort = remember(tabPrefs) { tabPrefs.sort(tabPrefs.values.value) }
    val sort by remember(tabPrefs) { tabPrefs.sortFlow() }.collectAsStateWhileVisible(
        initialValue = initialSort,
    )
    val initialExpanded = remember(tabPrefs, machine.hostId) {
        tabPrefs.expandedThreads(tabPrefs.values.value, machine.hostId)
    }
    val expandedThreads by remember(tabPrefs, machine.hostId) {
        tabPrefs.expandedThreadsFlow(machine.hostId)
    }.collectAsStateWhileVisible(initialValue = initialExpanded)
    val showWorkers by remember(tabPrefs) { tabPrefs.showWorkersFlow() }
        .collectAsStateWhileVisible(initialValue = remember(tabPrefs) { tabPrefs.showWorkers(tabPrefs.values.value) })
    val initialView = remember(tabPrefs, machine.hostId, project) {
        tabPrefs.view(tabPrefs.values.value, machine.hostId, project)
    }
    val threadsView by remember(tabPrefs, machine.hostId, project) {
        tabPrefs.viewFlow(machine.hostId, project)
    }.collectAsStateWhileVisible(initialValue = initialView)
    val initialDrafts = remember(draftStore, machine.hostId, project) {
        draftStore.drafts.value.let {
            it.threadDrafts(machine.hostId) to it.newThreadDrafts(machine.hostId, project)
        }
    }
    val liveDrafts by remember(draftStore, machine.hostId, project) {
        draftStore.drafts
            .map { it.threadDrafts(machine.hostId) to it.newThreadDrafts(machine.hostId, project) }
            .distinctUntilChanged()
    }.collectAsStateWhileVisible(initialValue = initialDrafts)
    val activeThreadDrafts = liveDrafts.first
    val activeNewThreadDrafts = liveDrafts.second
    val projectInfo = remember(projects, project) { projects.firstOrNull { it.path == project } }
    val projectName = projectInfo?.name
        ?: if (isProjectlessKey(project)) stringResource(R.string.no_project) else project.trimEnd('/').substringAfterLast('/').ifBlank { project }

    // The project's own panels; thread ones go beside a conversation.
    val panels = remember(allPanels) { allPanels.filter { it.scope == PanelScope.PROJECT } }
    val panelsByKey = remember(panels) { panels.associateBy { it.show } }
    val defaultOrder = remember(panels) { listOf(THREADS_TAB) + panels.map { it.show } }
    val order = remember(savedOrder, defaultOrder) {
        resolveTabOrder(savedOrder, defaultOrder)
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
        val draft = activeNewThreadDrafts.firstOrNull { it.id == id }
        onDiscardDraft(id)
        if (draft != null) {
            scope.launch {
                snackbar.currentSnackbarData?.dismiss()
                val result = snackbar.showSnackbar(discardedLabel, actionLabel = undoLabel, duration = SnackbarDuration.Long)
                if (result == SnackbarResult.ActionPerformed) onRestoreDraft(draft)
            }
        }
    }
    // The archive: the end of the Threads tab's All view, and archiving from a row.
    val supportsArchive by machine.supportsArchive.collectAsStateWithLifecycle()
    val selectView: (ThreadsView) -> Unit = { tabPrefs.setView(machine.hostId, project, it) }
    val isDismissed = rememberIsDismissed(machine.hostId)
    val projectArchive = remember(machine, project, scope) { ProjectArchive(machine, project, scope) }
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
    LaunchedEffect(machine, visible) {
        if (!visible) return@LaunchedEffect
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
                    projectArchive.remove(thread.id)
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
                    projectArchive.remove(thread.id)
                    snackbar.currentSnackbarData?.dismiss()
                    snackbar.showSnackbar(deletedLabel)
                } catch (e: ClientException) {
                    snackbar.showSnackbar(e.message.orEmpty())
                }
            }
        }
    }
    val openArchived by rememberUpdatedState(onOpenArchived)
    val archiveView = remember(supportsArchive, projectArchive, machine) {
        if (supportsArchive) {
            ArchiveView(
                state = projectArchive,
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
    val collapseThresholdPx = with(density) { NewThreadCollapseThreshold.roundToPx() }
    val newThreadExpanded by remember(listState, collapseThresholdPx) {
        derivedStateOf {
            isNewThreadButtonExpanded(
                firstVisibleItemIndex = listState.firstVisibleItemIndex,
                firstVisibleItemScrollOffsetPx = listState.firstVisibleItemScrollOffset,
                thresholdPx = collapseThresholdPx,
            )
        }
    }
    val tree = remember(projectInfo, threads) {
        projectInfo?.let { threadRows(it, threads) }.orEmpty()
    }
    val threadsAttention = remember(tree, isDismissed) {
        when {
            tree.any { it.thread.needsInput } -> TabAttention.NEEDS_INPUT
            tree.any { isAsked(it.thread, isDismissed) } -> TabAttention.ASKED
            tree.any { it.thread.unseen } -> TabAttention.UNSEEN
            else -> TabAttention.NONE
        }
    }
    val onToggleExpand = remember(tabPrefs, machine) {
        { id: String, expand: Boolean ->
            tabPrefs.setThreadExpanded(machine.hostId, id, expand, machine.threads.value)
        }
    }
    val threadsTabLabel = stringResource(R.string.hub_tab_threads)
    val threadsAttentionCd = when (threadsAttention) {
        TabAttention.NEEDS_INPUT -> stringResource(R.string.hub_threads_needs_input)
        TabAttention.ASKED -> stringResource(R.string.hub_threads_asked)
        TabAttention.UNSEEN -> stringResource(R.string.hub_threads_unseen)
        TabAttention.NONE -> null
    }
    val tabItemsByKey: Map<String, FloatingTabItem> = remember(
        order,
        panelsByKey,
        machine,
        threadsTabLabel,
        threadsAttention,
        threadsAttentionCd,
    ) {
        order.associateWith { tab ->
            val panel = panelsByKey[tab]
            if (tab == THREADS_TAB || panel == null) {
                FloatingTabItem(
                    key = tab,
                    label = threadsTabLabel,
                    attention = threadsAttention,
                    attentionDescription = threadsAttentionCd,
                    icon = { tint, size ->
                        Icon(Icons.Outlined.ChatBubbleOutline, null, tint = tint, modifier = Modifier.size(size))
                    },
                )
            } else {
                FloatingTabItem(
                    key = tab,
                    label = panel.title,
                    icon = { tint, size -> PanelIcon(machine, panel.icon, tint = tint, size = size) },
                )
            }
        }
    }
    val barTabs = remember(split, tabItemsByKey) { split.bar.mapNotNull { tabItemsByKey[it] } }
    val overflowTabs = remember(split, tabItemsByKey) { split.overflow.mapNotNull { tabItemsByKey[it] } }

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
            Box(Modifier.fillMaxSize().padding(padding)) {
                Column(Modifier.fillMaxSize()) {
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
                                    allRows = tree,
                                    sort = sort,
                                    expandedThreads = expandedThreads,
                                    onToggleExpand = onToggleExpand,
                                    listState = listState,
                                    underBanner = connectionProblem(connection) != null,
                                    bottomRoom = if (barVisible) ThreadsBottomRoomWithBar else ThreadsBottomRoom,
                                    onOpenSort = {
                                        HalHaptics.click(view)
                                        showSort = true
                                    },
                                    onOpenThread = onOpenThread,
                                    activeThreadId = activeThreadId,
                                    threadDrafts = activeThreadDrafts,
                                    newThreadDrafts = activeNewThreadDrafts,
                                    onOpenDraft = onOpenDraft,
                                    onDiscardDraft = discardDraft,
                                    archive = archiveView,
                                    view = threadsView,
                                    onSelectView = selectView,
                                    isDismissed = isDismissed,
                                    showWorkers = showWorkers,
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
                                CompositionLocalProvider(LocalPanelVisible provides visible) {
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
                                        bottomContentPadding = if (barVisible && !imeVisible) FloatingBarPanelRoom else 0.dp,
                                        handleBack = visible,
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
                                .padding(bottom = if (barVisible) FloatingBarGap else 16.dp),
                            horizontalAlignment = Alignment.End,
                        ) {
                            HalSnackbarHost(snackbar, Modifier.fillMaxWidth())
                            if (selectedPanel == null && projectInfo != null) {
                                NewThreadButton(
                                    expanded = newThreadExpanded,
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
                                        tabs = barTabs,
                                        hasMore = split.overflow.isNotEmpty(),
                                        selectedKey = selectedTab,
                                        moreSelected = selectedTab in split.overflow,
                                        tabsLabel = stringResource(R.string.hub_tabs),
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
                // Over the top, taking no room: it never moves what's under a finger (#592).
                ConnectionBanner(machine)
            }
        }
    }

    if (showMore) {
        MoreTabsSheet(
            title = stringResource(R.string.hub_more_title, projectName),
            tabs = overflowTabs,
            selectedKey = selectedTab,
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
            itemsByKey = tabItemsByKey,
            onChange = { tabPrefs.setOrder(machine.hostId, project, it, defaultOrder) },
            onDismiss = { showCustomize = false },
            extra = { ShowWorkersRow(showWorkers, tabPrefs::setShowWorkers) },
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
        val thread = threads[id]
        LiveThreadActionsSheet(
            title = thread?.title ?: stringResource(R.string.untitled_thread),
            onArchive = {
                liveActionsFor = null
                archiver.archive(id)
            },
            onDismiss = { liveActionsFor = null },
            // A question it asked: dismiss it here, or bring a dismissed one back.
            question = rememberQuestionAction(machine.hostId, thread) { liveActionsFor = null },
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
                Row(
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
                }
            },
            navigationIcon = {
                IconButton(onClick = onOpenDrawer, modifier = Modifier.size(48.dp)) {
                    Icon(
                        Icons.AutoMirrored.Filled.ArrowBack,
                        stringResource(R.string.action_back_to_projects),
                    )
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
    allRows: List<ThreadRow>,
    sort: ThreadSort,
    expandedThreads: Set<String>,
    onToggleExpand: (String, Boolean) -> Unit,
    listState: LazyListState,
    /** Whether the connection banner lies over the top of the list. */
    underBanner: Boolean,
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
    view: ThreadsView,
    onSelectView: (ThreadsView) -> Unit,
    /** Whether a thread's question was dismissed on this phone. */
    isDismissed: (ThreadInfo) -> Boolean,
    /** Whether Now lists the background workers. */
    showWorkers: Boolean,
) {
    val colors = HalTheme.colors
    val search = rememberTextFieldState()
    val query = search.text.toString()
    val searching = query.isNotBlank()
    if (archive != null) {
        val state = archive.state
        LaunchedEffect(state) { archive.revision.collect { state.refresh() } }
        LaunchedEffect(state) {
            // Read as the user types (once they pause), and again whenever the archive changes.
            combine(snapshotFlow { search.text.toString().trim() }, archive.revision) { q, _ -> q }
                .collectLatest { q ->
                    if (q.isEmpty()) return@collectLatest
                    if (q != state.found.query) delay(ARCHIVED_SEARCH_DEBOUNCE_MS)
                    state.found.load(q)
                }
        }
    }
    // A search covers all of the project's threads, from either view.
    val now = view == ThreadsView.NOW && !searching
    val under = archive?.state?.under.orEmpty()
    val lines = remember(allRows, query, sort, now, expandedThreads, under) {
        val counts = if (searching) emptyMap() else under.mapValues { it.value.threads.toInt() }
        if (now) emptyList() else hubLines(hubThreadRows(allRows, query, sort, expandedThreads, counts))
    }
    val nowList = remember(allRows, now, isDismissed, showWorkers) {
        if (now) nowRows(allRows, startOfToday(), isDismissed, showWorkers) else null
    }
    val drafts = remember(newThreadDrafts, query) { hubDraftRows(newThreadDrafts, query) }
    // Under the navigation bar, or the keyboard while searching, whichever is taller.
    val navBottom = WindowInsets.navigationBars.union(WindowInsets.ime).asPaddingValues().calculateBottomPadding()
    LazyColumn(
        Modifier.fillMaxSize(),
        state = listState,
        contentPadding = PaddingValues(bottom = navBottom + bottomRoom),
    ) {
        item(key = "view", contentType = "view") {
            // Gone in a search, unless the banner would then cover the search field. Never quite
            // empty: the list keeps its place by its first item, so the switch comes back in view.
            if (searching && !underBanner) {
                Spacer(Modifier.size(1.dp))
            } else {
                ThreadsViewSwitch(view, onSelectView, Modifier.padding(start = 16.dp, end = 16.dp, top = 12.dp))
            }
        }
        item(key = "search", contentType = "search") {
            SearchField(
                state = search,
                placeholder = stringResource(R.string.hub_search_threads),
                modifier = Modifier.padding(start = 16.dp, end = 16.dp, top = 10.dp, bottom = if (now) 4.dp else 0.dp),
            )
        }
        if (nowList != null) {
            // Unsent new threads first, as in All.
            if (drafts.isNotEmpty()) {
                item(key = "drafts-top", contentType = "divider") {
                    HorizontalDivider(color = colors.border, modifier = Modifier.padding(top = 10.dp))
                }
            }
            items(drafts, key = { "draft:${it.id}" }, contentType = { "draft" }) { draft ->
                HubDraftRow(draft, onOpen = { onOpenDraft(draft.id) }, onDiscard = { onDiscardDraft(draft.id) })
                HorizontalDivider(color = colors.border)
            }
            // Nothing needs a look, but there are threads: say so above the older row.
            if (nowList.groups.isEmpty() && drafts.isEmpty()) {
                item(key = "empty", contentType = "empty") {
                    Text(
                        stringResource(
                            if (allRows.isEmpty()) R.string.threads_empty else R.string.hub_now_empty,
                        ),
                        style = MaterialTheme.typography.bodyMedium,
                        color = colors.textFaint,
                        modifier = Modifier.padding(horizontal = 20.dp, vertical = 24.dp),
                    )
                }
            }
            nowItems(nowList, isDismissed, threadDrafts, activeThreadId, archive, onOpenThread, onShowAll = { onSelectView(ThreadsView.ALL) })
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
            }
            HorizontalDivider(color = colors.border)
        }
        items(drafts, key = { "draft:${it.id}" }, contentType = { "draft" }) { draft ->
            HubDraftRow(draft, onOpen = { onOpenDraft(draft.id) }, onDiscard = { onDiscardDraft(draft.id) })
            HorizontalDivider(color = colors.border)
        }
        for (line in lines) {
            if (line is HubLine.Archived) {
                archivedFold(archive ?: continue, line.under, under[line.under]?.conversations?.toInt(), line.depth)
                continue
            }
            val row = (line as HubLine.Live).row
            item(key = row.thread.id, contentType = "thread") {
                HubThreadRow(
                    row = row,
                    draft = threadDrafts[row.thread.id],
                    selected = row.thread.id == activeThreadId,
                    asked = isAsked(row.thread, isDismissed),
                    onToggleFold = { onToggleExpand(row.thread.id, row.isFolded) },
                    onLongPress = archive?.let { a -> { a.onLiveActions(row.thread.id) } },
                ) { onOpenThread(row.thread.id) }
                HorizontalDivider(color = colors.border)
            }
        }
        val found = archive?.state?.found?.takeIf { searching }
        if (archive != null && found != null) {
            // What an older query found is out of date while this one waits.
            val pending = found.error == null && (!found.loaded || found.query != query.trim())
            if (found.rows.isNotEmpty() || found.error != null) {
                item(key = "archived-label", contentType = "archived-label") { ArchivedLabel() }
            }
            if (found.rows.isNotEmpty() || found.error != null || pending) {
                val liveTitles = allRows.associate { it.thread.id to it.thread.title }
                archivedItems(archive, found, "found", found.rows, 0, liveTitles)
                return@LazyColumn
            }
        } else if (archive != null && archive.state.any) {
            archivedFold(archive, PROJECT_ARCHIVE, archive.state.total, 0)
        }
        if (lines.isEmpty() && drafts.isEmpty() && (searching || archive?.state?.any != true)) {
            item(key = "empty", contentType = "empty") {
                Text(
                    stringResource(if (searching) R.string.hub_no_matches else R.string.threads_empty),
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
    /** It asked the user a question they haven't dismissed: the rose mark. */
    asked: Boolean = false,
    onToggleFold: () -> Unit = {},
    /** Its actions (Archive), on a long press. */
    onLongPress: (() -> Unit)? = null,
    onClick: () -> Unit,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val thread = row.thread
    val actionsLabel = stringResource(R.string.action_open_thread_actions)
    // Only the waiting thread itself gets the amber row; a parent shows its subthread's mark and pill.
    val rowBg = when {
        thread.needsInput -> colors.warningSoft
        selected -> colors.selection
        else -> Color.Transparent
    }
    // Background work alone shows as its chips, with no mark.
    val hasStatus = asked || thread.needsInput || thread.running || thread.unseen || row.subthreadsRollup.hasActivity
    val hasBg = hasBackgroundWork(thread)
    val hasMeta = asked || thread.needsInput || thread.running || row.subthreadsRollup.hasActivity ||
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
                fontWeight = if (thread.unseen || thread.needsInput || asked) FontWeight.SemiBold else FontWeight.Medium,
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
            if (hasMeta) HubThreadMeta(thread, row.subthreadsRollup, asked)
            Row(
                Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                DraftLine(draft, Modifier.weight(1f))
                if (row.subthreads > 0) SubthreadFoldButton(row, onToggleFold)
                if (hasBg) BackgroundStatusChips(thread)
                if (asked) AskedMark(size = 16.dp) else if (hasStatus) ThreadStatusIcon(thread, size = 16.dp, subthreads = row.subthreadsRollup)
            }
        } else if (hasMeta || hasStatus || hasBg || row.subthreads > 0) {
            Row(
                Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Box(Modifier.weight(1f)) {
                    if (hasMeta) HubThreadMeta(thread, row.subthreadsRollup, asked)
                }
                if (row.subthreads > 0) SubthreadFoldButton(row, onToggleFold)
                if (hasBg) BackgroundStatusChips(thread)
                if (asked) AskedMark(size = 16.dp) else if (hasStatus) ThreadStatusIcon(thread, size = 16.dp, subthreads = row.subthreadsRollup)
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
private fun HubThreadMeta(thread: ThreadInfo, subthreads: SubthreadCounts = SubthreadCounts(), asked: Boolean = false) {
    val colors = HalTheme.colors
    val status = when {
        thread.needsInput -> stringResource(R.string.hub_waiting) to colors.warning
        thread.running -> stringResource(R.string.hub_running) to colors.info
        asked -> stringResource(R.string.hub_asked) to colors.asked
        subthreads.needsInput > 0 -> stringResource(R.string.hub_subthread_waiting) to colors.warning
        subthreads.working > 0 ->
            pluralStringResource(R.plurals.hub_subthreads_working, subthreads.working, subthreads.working) to colors.info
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

/** The floating `+ New thread` button: full pill at the top of the list, a `+` circle once scrolled. */
@Composable
private fun NewThreadButton(
    expanded: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = HalTheme.colors
    val shape = HalTheme.shapes.pill
    val label = stringResource(R.string.hub_new_thread)
    val startPadding by animateDpAsState(
        targetValue = if (expanded) 18.dp else 17.dp,
        animationSpec = tween(durationMillis = 200),
        label = "newThreadStartPadding",
    )
    val endPadding by animateDpAsState(
        targetValue = if (expanded) 22.dp else 17.dp,
        animationSpec = tween(durationMillis = 200),
        label = "newThreadEndPadding",
    )
    Row(
        modifier
            .shadow(elevation = 10.dp, shape = shape)
            .clip(shape)
            .background(colors.accent)
            .clickable(role = Role.Button, onClick = onClick)
            .widthIn(min = 56.dp)
            .heightIn(min = 56.dp)
            .padding(start = startPadding, end = endPadding, top = 8.dp, bottom = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(
            Icons.Filled.Add,
            contentDescription = if (expanded) null else label,
            tint = colors.appBg,
            modifier = Modifier.size(22.dp),
        )
        AnimatedVisibility(
            visible = expanded,
            enter = fadeIn(animationSpec = tween(durationMillis = 150, delayMillis = 50)) +
                expandHorizontally(animationSpec = tween(durationMillis = 200), expandFrom = Alignment.Start),
            exit = fadeOut(animationSpec = tween(durationMillis = 100)) +
                shrinkHorizontally(animationSpec = tween(durationMillis = 200), shrinkTowards = Alignment.Start),
        ) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Spacer(Modifier.width(8.dp))
                Text(
                    label,
                    style = MaterialTheme.typography.titleSmall,
                    fontWeight = FontWeight.SemiBold,
                    color = colors.appBg,
                    maxLines = 1,
                    softWrap = false,
                )
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Sheets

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

/** The Customize sheet's switch: whether the Threads tab's Now view lists background workers. */
@Composable
private fun ShowWorkersRow(checked: Boolean, onChange: (Boolean) -> Unit) {
    val colors = HalTheme.colors
    val view = LocalView.current
    Text(
        stringResource(R.string.hub_threads_options).uppercase(),
        style = MaterialTheme.typography.labelSmall,
        fontWeight = FontWeight.SemiBold,
        color = colors.textFaint,
        modifier = Modifier.padding(start = 4.dp, top = 14.dp),
    )
    Row(
        Modifier
            .fillMaxWidth()
            .clip(HalTheme.shapes.control)
            .toggleable(value = checked, role = Role.Switch) {
                HalHaptics.click(view)
                onChange(it)
            }
            .heightIn(min = 56.dp)
            .padding(horizontal = 10.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(stringResource(R.string.hub_show_workers), style = MaterialTheme.typography.bodyLarge, color = colors.text)
            Text(
                stringResource(R.string.hub_show_workers_body),
                style = MaterialTheme.typography.bodySmall,
                color = colors.textMuted,
            )
        }
        Switch(
            checked = checked,
            onCheckedChange = null,
            colors = SwitchDefaults.colors(
                checkedThumbColor = colors.appBg,
                checkedTrackColor = colors.accent,
                uncheckedThumbColor = colors.textFaint,
                uncheckedTrackColor = colors.surfaceHover,
                uncheckedBorderColor = colors.border,
            ),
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

/** The Threads tab's archive, when the Mac keeps one. */
private class ArchiveView(
    val state: ProjectArchive,
    /** Moves when the Mac's archive changed (or the phone reconnected). */
    val revision: StateFlow<Long>,
    val onOpen: (ThreadInfo) -> Unit,
    val onActions: (ThreadInfo) -> Unit,
    /** A live thread's actions (Archive). */
    val onLiveActions: (String) -> Unit,
)

/** The "N archived" row [key] ([PROJECT_ARCHIVE], or a live thread's id), and what it unfolds. */
private fun LazyListScope.archivedFold(archive: ArchiveView, key: String, count: Int?, depth: Int) {
    val open = key in archive.state.open
    item(key = "archived-fold:$key", contentType = "archived-fold") {
        ArchivedFoldRow(count, open, depth) { archive.state.toggle(key) }
        HorizontalDivider(color = HalTheme.colors.border)
    }
    if (!open) return
    val list = archive.state.list(key)
    archivedItems(archive, list, key, foldThreadRows(list.rows, archive.state.unfolded) { false }, depth)
}

/**
 * Archived threads ([rows] of [list]), or why there are none, then more as it
 * scrolls. [liveTitles]: in a search, the live threads some are under.
 */
private fun LazyListScope.archivedItems(
    archive: ArchiveView,
    list: ArchivedList,
    key: String,
    rows: List<ThreadRow>,
    depth: Int,
    liveTitles: Map<String, String?> = emptyMap(),
) {
    items(rows, key = { "archived:$key:${it.thread.id}" }, contentType = { "archived" }) { row ->
        val thread = row.thread
        ArchivedThreadRow(
            row.copy(depth = row.depth + depth),
            under = thread.parent?.takeIf { it in liveTitles }?.let { liveTitles[it] ?: stringResource(R.string.untitled_thread) },
            onOpen = { archive.onOpen(thread) },
            onActions = { archive.onActions(thread) },
            onToggleFold = { archive.state.toggleThread(thread.id) },
        )
        HorizontalDivider(color = HalTheme.colors.border)
    }
    when {
        // A page or a refresh failed under what shows: say so, and try that again.
        list.error != null -> item(key = "archived-error:$key", contentType = "empty") {
            ArchivedRetry(
                list.error.orEmpty(),
                list::retry,
                Modifier.padding(start = (16 + depth * 18).dp, end = 16.dp, top = 12.dp, bottom = 12.dp),
            )
            HorizontalDivider(color = HalTheme.colors.border)
        }
        list.hasMore || !list.loaded -> item(key = "archived-more:$key", contentType = "more") {
            // Shown means scrolled down to it: read the next page (again, once a refresh that dropped it is in).
            LaunchedEffect(list.next, list.loading) { list.loadMore() }
            Box(Modifier.fillMaxWidth().padding(16.dp), contentAlignment = Alignment.Center) {
                PulsingDot(size = 8.dp)
            }
        }
    }
}

/** "N archived" (no number from an older Mac): unfolds what's archived in place. */
@Composable
private fun ArchivedFoldRow(count: Int?, open: Boolean, depth: Int, onToggle: () -> Unit) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val toggle = {
        HalHaptics.click(view)
        onToggle()
    }
    Row(
        Modifier
            .fillMaxWidth()
            .clickable(role = Role.Button, onClick = toggle)
            .semantics { if (open) collapse { toggle(); true } else expand { toggle(); true } }
            .heightIn(min = 56.dp)
            .padding(start = (16 + depth * 18).dp, end = 16.dp, top = 12.dp, bottom = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Icon(
            if (open) Icons.Outlined.KeyboardArrowDown else Icons.AutoMirrored.Outlined.KeyboardArrowRight,
            contentDescription = null,
            tint = colors.textMuted,
            modifier = Modifier.size(18.dp),
        )
        Text(
            if (count == null) stringResource(R.string.hub_archived) else stringResource(R.string.hub_archived_count, count),
            style = MaterialTheme.typography.bodyMedium,
            color = colors.textMuted,
        )
    }
}

/** Over what a search found in the archive. */
@Composable
private fun ArchivedLabel() {
    Text(
        stringResource(R.string.hub_archived),
        style = MaterialTheme.typography.bodyMedium,
        color = HalTheme.colors.textFaint,
        modifier = Modifier.padding(start = 16.dp, end = 16.dp, top = 18.dp, bottom = 6.dp).semantics { heading() },
    )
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

/** Now / All: which of the project's threads the tab lists. */
@Composable
private fun ThreadsViewSwitch(
    view: ThreadsView,
    onSelect: (ThreadsView) -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = HalTheme.colors
    val haptics = LocalView.current
    val shape = HalTheme.shapes.control
    val options = listOf(ThreadsView.NOW to R.string.hub_threads_now, ThreadsView.ALL to R.string.hub_threads_all)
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
        for ((value, label) in options) {
            val on = value == view
            Box(
                Modifier
                    .weight(1f)
                    .heightIn(min = 48.dp)
                    .clip(HalTheme.shapes.item)
                    .background(if (on) colors.accentSoft else Color.Transparent)
                    .selectable(selected = on, role = Role.Tab) {
                        if (!on) {
                            HalHaptics.click(haptics)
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
 * The Now view's rows: each group under a heading with its count, then one row
 * saying how many threads are older, which switches to All.
 */
private fun LazyListScope.nowItems(
    list: NowList,
    isDismissed: (ThreadInfo) -> Boolean,
    threadDrafts: Map<String, String>,
    activeThreadId: String?,
    archive: ArchiveView?,
    onOpenThread: (String) -> Unit,
    onShowAll: () -> Unit,
) {
    for ((group, rows) in list.groups) {
        item(key = "now:${group.name}", contentType = "now-heading") {
            NowHeading(group, rows.size)
        }
        for (row in rows) {
            val workers = list.workers[row.thread.id].orEmpty()
            item(key = row.thread.id, contentType = "thread") {
                HubThreadRow(
                    row = row,
                    draft = threadDrafts[row.thread.id],
                    selected = row.thread.id == activeThreadId,
                    asked = isAsked(row.thread, isDismissed),
                    onLongPress = archive?.let { a -> { a.onLiveActions(row.thread.id) } },
                ) { onOpenThread(row.thread.id) }
                if (workers.isEmpty()) HorizontalDivider(color = HalTheme.colors.border)
            }
            // Its live workers, one level under it. A waiting one also has its own
            // row in Needs you, so this copy has its own key.
            items(workers, key = { "now-worker:${it.id}" }, contentType = { "now-worker" }) { w ->
                NowWorkerRow(
                    thread = w,
                    selected = w.id == activeThreadId,
                    onLongPress = archive?.let { a -> { a.onLiveActions(w.id) } },
                ) { onOpenThread(w.id) }
                if (w === workers.last()) {
                    Spacer(Modifier.size(4.dp))
                    HorizontalDivider(color = HalTheme.colors.border)
                }
            }
        }
    }
    if (list.older > 0) {
        item(key = "now:older", contentType = "now-older") {
            NowOlderRow(list.older, onShowAll)
        }
    }
}

/**
 * A coordinator's live background worker, nested under its row in Now on a thin
 * line: its title and its mark (working, or what it waits for).
 */
@OptIn(ExperimentalFoundationApi::class)
@Composable
internal fun NowWorkerRow(thread: ThreadInfo, selected: Boolean, onLongPress: (() -> Unit)?, onClick: () -> Unit) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val actionsLabel = stringResource(R.string.action_open_thread_actions)
    val line = colors.border
    Row(
        Modifier
            .fillMaxWidth()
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
            // Compact, like the Mac's nested rows; the line sits under the coordinator's title.
            .heightIn(min = 36.dp)
            .padding(start = 16.dp)
            .drawBehind { drawLine(line, Offset.Zero, Offset(0f, size.height), strokeWidth = 1.dp.toPx()) }
            // The selection stays right of the line, as on the Mac.
            .padding(start = 1.dp)
            .background(if (selected) colors.selection else Color.Transparent)
            .padding(start = 11.dp, end = 16.dp, top = 6.dp, bottom = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Text(
            thread.title ?: stringResource(R.string.untitled_thread),
            style = MaterialTheme.typography.bodyMedium,
            color = if (selected) colors.text else colors.textMuted,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
        )
        if (thread.needsInput) {
            ThreadStatusIcon(thread, size = 16.dp)
        } else {
            Box(Modifier.size(16.dp), contentAlignment = Alignment.Center) {
                DottedCircleIcon(color = colors.info, size = 14.dp, contentDescription = stringResource(R.string.cd_working))
            }
        }
    }
}

@Composable
internal fun NowHeading(group: NowGroup, count: Int) {
    val colors = HalTheme.colors
    val (label, color) = when (group) {
        NowGroup.NEEDS_YOU -> R.string.hub_now_needs_you to colors.warning
        NowGroup.ASKED -> R.string.hub_now_asked to colors.asked
        NowGroup.WORKING -> R.string.hub_now_working to colors.info
        NowGroup.FINISHED -> R.string.hub_now_finished to colors.success
        NowGroup.TODAY -> R.string.hub_now_today to colors.textFaint
    }
    val title = stringResource(label)
    Row(
        Modifier
            .fillMaxWidth()
            .padding(start = 16.dp, end = 16.dp, top = 18.dp, bottom = 6.dp)
            .semantics(mergeDescendants = true) { heading() },
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Text(
            title.uppercase(),
            style = MaterialTheme.typography.labelMedium,
            fontWeight = FontWeight.SemiBold,
            letterSpacing = 0.6.sp,
            color = color,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f, fill = false).clearAndSetSemantics { contentDescription = title },
        )
        Text(count.toString(), style = MaterialTheme.typography.labelMedium, color = colors.textFaint, maxLines = 1)
    }
    HorizontalDivider(color = colors.border)
}

/** "N older threads · Show in All": the Now view's last row. */
@Composable
private fun NowOlderRow(count: Int, onShowAll: () -> Unit) {
    val colors = HalTheme.colors
    val haptics = LocalView.current
    val older = pluralStringResource(R.plurals.hub_now_older, count, count)
    val showAll = stringResource(R.string.hub_now_show_all)
    Row(
        Modifier
            .fillMaxWidth()
            .clickable(role = Role.Button, onClickLabel = showAll) {
                HalHaptics.click(haptics)
                onShowAll()
            }
            .heightIn(min = 56.dp)
            .padding(horizontal = 16.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Text(older, style = MaterialTheme.typography.bodyMedium, color = colors.textMuted, maxLines = 2, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f, fill = false))
        Text("·", style = MaterialTheme.typography.bodyMedium, color = colors.textFaint, modifier = Modifier.clearAndSetSemantics {})
        Text(showAll, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.SemiBold, color = colors.accent, maxLines = 1)
    }
}

/**
 * An archived thread: its title and when it was archived, with the fold of
 * those under it. A tap opens it; a long press offers Restore and Delete.
 * [under]: the live thread it's archived under, where that isn't the row above.
 */
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun ArchivedThreadRow(
    row: ThreadRow,
    under: String?,
    onOpen: () -> Unit,
    onActions: () -> Unit,
    onToggleFold: () -> Unit,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val thread = row.thread
    val title = thread.title ?: stringResource(R.string.untitled_thread)
    val archived = archivedWhen(thread.archivedAt ?: thread.updatedAt)
    Column(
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
                onLongClickLabel = stringResource(R.string.archived_actions_long_click, title),
            )
            .heightIn(min = 64.dp)
            .padding(start = (16 + row.depth * 18).dp, end = 16.dp, top = 12.dp, bottom = 12.dp),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(
                title,
                style = MaterialTheme.typography.bodyLarge,
                fontWeight = FontWeight.Medium,
                color = colors.textMuted,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            Text(
                shortRelativeTime(thread.updatedAt),
                style = MaterialTheme.typography.labelMedium,
                color = colors.textFaint,
                maxLines = 1,
                modifier = Modifier.padding(top = 2.dp),
            )
        }
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(
                if (under == null) archived else stringResource(R.string.archived_under, archived, under),
                style = MaterialTheme.typography.bodySmall,
                color = colors.textFaint,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            if (row.subthreads > 0) SubthreadFoldButton(row, onToggleFold)
        }
    }
}
