package com.halicarnassus.android.ui

import android.view.HapticFeedbackConstants
import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandVertically
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.outlined.Check
import androidx.compose.material.icons.outlined.CheckCircle
import androidx.compose.material.icons.outlined.Folder
import androidx.compose.material.icons.outlined.GridView
import androidx.compose.material.icons.outlined.MoreVert
import androidx.compose.material.icons.outlined.Schedule
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material.icons.outlined.Tune
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.halicarnassus.android.HalApp
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Machine
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.PanelScope
import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.ThreadInfo
import kotlin.math.roundToInt
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.flowOf

/** The conversation on screen: a thread on one Mac. */
data class OpenThread(val hostId: String, val thread: String)

/**
 * A plugin panel open full screen for a tapped web link ([link], mounted with
 * [props] and, for a project panel, [project]).
 */
data class OpenAppPanel(
    val hostId: String,
    val show: String,
    val title: String,
    val props: String = "{}",
    val project: String? = null,
    val link: String? = null,
)

/** A project's hub on screen: a project on one Mac. */
data class OpenProject(val hostId: String, val path: String)

/**
 * The root Projects screen under the Project Hub: a header dropdown switcher
 * for paired Macs and Settings at the top right, the Projects list (with
 * threads waiting on the user and pending sends at the top), and the Mac's
 * app-wide panels switched with a floating capsule tab bar at the bottom
 * (hidden when the Mac has no app-wide panels).
 */
@Composable
fun MachinesDrawer(
    machines: List<Machine>,
    active: String?,
    currentProject: OpenProject?,
    tabPrefs: ProjectTabPrefs,
    panelsHost: PanelsHost?,
    onSelectMac: (String) -> Unit,
    onOpenProject: (OpenProject) -> Unit,
    /** A thread waiting on the user, opened over its project's hub. */
    onOpenThread: (OpenThread, project: String) -> Unit,
    onAddMac: () -> Unit,
    onOpenSettings: () -> Unit,
    /** This screen is what shows: say here what the Mac reports and handle Back. */
    showNotices: Boolean,
) {
    val colors = HalTheme.colors
    val density = LocalDensity.current
    val view = LocalView.current
    val machine = machines.firstOrNull { it.hostId == active }
    val appPanels = machine?.appPanels?.collectAsStateWithLifecycle()?.value.orEmpty()
    val connection = machine?.connection?.collectAsStateWithLifecycle()?.value ?: ConnectionState.NotPaired
    val pairing = machine?.pairing?.collectAsStateWithLifecycle()?.value
    val initialAppOrder = remember(tabPrefs, machine?.hostId) {
        machine?.let { tabPrefs.appOrder(tabPrefs.values.value, it.hostId) }.orEmpty()
    }
    val savedAppOrder by remember(tabPrefs, machine?.hostId) {
        machine?.let { tabPrefs.appOrderFlow(it.hostId) } ?: flowOf(emptyList())
    }.collectAsStateWhileVisible(initialValue = initialAppOrder)

    val panelsByKey = remember(appPanels) { appPanels.associateBy { it.show } }
    val defaultOrder = remember(appPanels) { listOf(PROJECTS_TAB) + appPanels.map { it.show } }
    val order = remember(savedAppOrder, defaultOrder) {
        resolveTabOrder(savedAppOrder, defaultOrder)
    }
    val split = remember(order) { splitTabs(order) }
    val barVisible = appPanels.isNotEmpty()
    val selectedTab = panelsHost?.selectedShow?.takeIf { it in order } ?: PROJECTS_TAB
    val selectedPanel = panelsByKey[selectedTab]
    val selectTab: (String) -> Unit = { tab ->
        HalHaptics.click(view)
        panelsHost?.selectedShow = tab
    }

    var showMore by rememberSaveable { mutableStateOf(false) }
    var showCustomize by rememberSaveable { mutableStateOf(false) }
    var showPanelCommands by rememberSaveable { mutableStateOf(false) }
    val selectedPanelHandle = selectedPanel?.let { panelsHost?.liveHandle(panelMountKey(it.show, PanelScope.APP, null)) }
    val panelCommandsFlow = remember(machine, selectedPanelHandle) {
        if (machine != null && selectedPanelHandle != null) machine.commandsFor(selectedPanelHandle) else null
    }
    val panelCommands = panelCommandsFlow?.collectAsStateWithLifecycle()?.value.orEmpty()
    var lastCommandHandle by remember { mutableStateOf(selectedPanelHandle) }
    LaunchedEffect(selectedPanelHandle) {
        if (selectedPanelHandle != lastCommandHandle) {
            lastCommandHandle = selectedPanelHandle
            showPanelCommands = false
        }
    }
    LaunchedEffect(panelCommands.isEmpty()) {
        if (panelCommands.isEmpty()) showPanelCommands = false
    }
    val imeInsets = WindowInsets.ime
    val imeVisible by remember(density, imeInsets) { derivedStateOf { imeInsets.getBottom(density) > 0 } }
    val openCustomize = {
        showMore = false
        showCustomize = true
    }

    // Only emit when the coarse attention bucket changes so transcript/status ticks
    // on the active Mac don't recompose this screen while it sits hidden under the hub.
    val dismissedQuestions = (LocalContext.current.applicationContext as HalApp).dismissedQuestions
    val initialAttention = remember(machine, dismissedQuestions) {
        if (machine == null) {
            TabAttention.NONE
        } else {
            val keys = dismissedQuestions.keys.value
            macAttention(machine.threads.value.values) { DismissedQuestions.isDismissed(keys, machine.hostId, it) }
        }
    }
    val attentionFlow = remember(machine, dismissedQuestions) {
        machine?.threads
            ?.combine(dismissedQuestions.keys) { map, keys ->
                macAttention(map.values) { DismissedQuestions.isDismissed(keys, machine.hostId, it) }
            }
            ?.distinctUntilChanged()
            ?: flowOf(TabAttention.NONE)
    }
    val projectsAttention by attentionFlow.collectAsStateWhileVisible(initialAttention)
    val projectsTabLabel = stringResource(R.string.drawer_projects)
    val projectsAttentionCd = when (projectsAttention) {
        TabAttention.NEEDS_INPUT -> stringResource(R.string.projects_needs_input)
        TabAttention.ASKED -> stringResource(R.string.projects_asked)
        TabAttention.UNSEEN -> stringResource(R.string.projects_unseen)
        TabAttention.NONE -> null
    }
    val tabItemsByKey: Map<String, FloatingTabItem> = remember(
        order,
        panelsByKey,
        machine,
        projectsTabLabel,
        projectsAttention,
        projectsAttentionCd,
    ) {
        order.associateWith { key ->
            val panel = panelsByKey[key]
            if (key == PROJECTS_TAB || panel == null || machine == null) {
                FloatingTabItem(
                    key = key,
                    label = projectsTabLabel,
                    attention = projectsAttention,
                    attentionDescription = projectsAttentionCd,
                    icon = { tint, size ->
                        Icon(Icons.Outlined.Folder, null, tint = tint, modifier = Modifier.size(size))
                    },
                )
            } else {
                FloatingTabItem(
                    key = key,
                    label = panel.title,
                    icon = { tint, size -> PanelIcon(machine, panel.icon, tint = tint, size = size) },
                )
            }
        }
    }
    val barTabs = remember(split, tabItemsByKey) { split.bar.mapNotNull { tabItemsByKey[it] } }
    val overflowTabs = remember(split, tabItemsByKey) { split.overflow.mapNotNull { tabItemsByKey[it] } }

    val snackbar = remember { SnackbarHostState() }
    LaunchedEffect(machine, showNotices) {
        if (machine != null && showNotices) machine.notices.collect { snackbar.showSnackbar(it) }
    }

    var widthDp by remember { mutableFloatStateOf(0f) }
    var heightDp by remember { mutableFloatStateOf(0f) }

    Box(Modifier.fillMaxSize().halCanvasBackground(colors)) {
        Column(Modifier.fillMaxSize()) {
            MacSwitcherHeader(
                machines = machines,
                active = machine,
                drawerOpen = showNotices,
                canCustomize = barVisible,
                hasPanelCommands = selectedPanel != null && panelCommands.isNotEmpty(),
                onSelectMac = onSelectMac,
                onAddMac = onAddMac,
                onOpenPanelCommands = {
                    HalHaptics.click(view)
                    showPanelCommands = true
                },
                onCustomize = {
                    HalHaptics.click(view)
                    showCustomize = true
                },
                onOpenSettings = onOpenSettings,
            )
            HorizontalDivider(color = colors.border)
            Box(Modifier.weight(1f).fillMaxWidth()) {
                if (machine != null) {
                    key(machine.hostId) {
                        CompositionLocalProvider(LocalHostId provides machine.hostId) {
                            if (selectedPanel == null || panelsHost == null) {
                                MachineProjectsBody(
                                    machine = machine,
                                    currentProject = currentProject?.path?.takeIf {
                                        currentProject.hostId == machine.hostId
                                    },
                                    bottomRoom = if (barVisible) FloatingBarPanelRoom else 12.dp,
                                    onOpenProject = { onOpenProject(OpenProject(machine.hostId, it)) },
                                    onOpenThread = { thread, project ->
                                        onOpenThread(OpenThread(machine.hostId, thread), project)
                                    },
                                )
                            } else {
                                Box(Modifier.fillMaxSize()) {
                                    Column(Modifier.fillMaxSize()) {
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
                                            CompositionLocalProvider(LocalPanelVisible provides showNotices) {
                                                MountedPanelView(
                                                    show = selectedPanel.show,
                                                    scope = PanelScope.APP,
                                                    threadId = null,
                                                    title = selectedPanel.title,
                                                    widthDp = widthDp,
                                                    heightDp = heightDp,
                                                    machine = machine,
                                                    host = panelsHost,
                                                    connection = connection,
                                                    bottomContentPadding = if (barVisible && !imeVisible) FloatingBarPanelRoom else 0.dp,
                                                    handleBack = showNotices,
                                                )
                                            }
                                        }
                                    }
                                    // Over the top, taking no room: it never moves what's under a finger (#592).
                                    ConnectionBanner(machine)
                                }
                            }
                        }
                    }
                }

                if (barVisible && (!imeVisible || selectedPanel == null)) {
                    BottomFade(Modifier.align(Alignment.BottomCenter))
                }
                Column(
                    Modifier
                        .align(Alignment.BottomCenter)
                        .fillMaxWidth()
                        .navigationBarsPadding()
                        .padding(bottom = if (barVisible) FloatingBarGap else 0.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                ) {
                    HalSnackbarHost(snackbar, Modifier.fillMaxWidth())
                    if (barVisible && (!imeVisible || selectedPanel == null)) {
                        FloatingTabBar(
                            tabs = barTabs,
                            hasMore = split.overflow.isNotEmpty(),
                            selectedKey = selectedTab,
                            moreSelected = selectedTab in split.overflow,
                            tabsLabel = stringResource(R.string.projects_tabs),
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

    if (showMore && machine != null) {
        val macName = pairing?.hostName ?: stringResource(R.string.app_name)
        MoreTabsSheet(
            title = stringResource(R.string.projects_more_title, macName),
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
    if (showCustomize && machine != null) {
        CustomizeTabsSheet(
            order = order,
            defaultOrder = defaultOrder,
            itemsByKey = tabItemsByKey,
            onChange = { tabPrefs.setAppOrder(machine.hostId, it, defaultOrder) },
            onDismiss = { showCustomize = false },
        )
    }
    if (showPanelCommands && machine != null && selectedPanel != null && selectedPanelHandle != null && panelCommands.isNotEmpty()) {
        PanelCommandsSheet(
            title = selectedPanel.title,
            commands = panelCommands,
            onRun = { cmd -> machine.runViewCommand(selectedPanelHandle, cmd.name) },
            onDismiss = { showPanelCommands = false },
        )
    }
    panelsHost?.expanded?.let { current ->
        VectorViewer(
            scene = current.scene,
            title = current.title,
            copySource = current.copySource,
            onHotspotAction = current.onHotspotAction,
            onDismiss = panelsHost::closeVector,
        )
    }
}

/** A connection's state as a dot: green connected, amber trying, red refused, grey offline. */
@Composable
fun connectionColor(state: ConnectionState): Color {
    val colors = HalTheme.colors
    return when (state) {
        is ConnectionState.Connected -> colors.success
        is ConnectionState.Connecting, is ConnectionState.Waiting, is ConnectionState.Pairing -> colors.warning
        is ConnectionState.Refused -> colors.danger
        else -> colors.textFaint
    }
}

@Composable
private fun MacSwitcherHeader(
    machines: List<Machine>,
    active: Machine?,
    drawerOpen: Boolean,
    canCustomize: Boolean,
    hasPanelCommands: Boolean,
    onSelectMac: (String) -> Unit,
    onAddMac: () -> Unit,
    onOpenPanelCommands: () -> Unit,
    onCustomize: () -> Unit,
    onOpenSettings: () -> Unit,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    var expanded by rememberSaveable { mutableStateOf(false) }

    LaunchedEffect(drawerOpen) {
        if (!drawerOpen) expanded = false
    }
    BackHandler(enabled = drawerOpen && expanded) { expanded = false }

    // Aggregate attention badge across non-active Macs so nothing is missed while collapsed.
    val dismissedQuestions = (LocalContext.current.applicationContext as HalApp).dismissedQuestions
    var otherAttention = TabAttention.NONE
    machines.forEach { m ->
        key(m.hostId) {
            if (m.hostId != active?.hostId) {
                val initialAttn = remember(m, dismissedQuestions) {
                    val keys = dismissedQuestions.keys.value
                    macAttention(m.threads.value.values) { DismissedQuestions.isDismissed(keys, m.hostId, it) }
                }
                val attentionFlow = remember(m, dismissedQuestions) {
                    m.threads
                        .combine(dismissedQuestions.keys) { map, keys ->
                            macAttention(map.values) { DismissedQuestions.isDismissed(keys, m.hostId, it) }
                        }
                        .distinctUntilChanged()
                }
                val attn by attentionFlow.collectAsStateWhileVisible(initialAttn)
                otherAttention = maxAttention(otherAttention, attn)
            }
        }
    }

    val activePairing = active?.pairing?.collectAsStateWithLifecycle()?.value
    val activeConnection = active?.connection?.collectAsStateWithLifecycle()?.value
    val activeName = activePairing?.hostName ?: stringResource(R.string.app_name)
    val switchCd = stringResource(R.string.cd_switch_mac, activeName)

    Column(
        Modifier
            .fillMaxWidth()
            .background(colors.sidebarBg)
            .statusBarsPadding(),
    ) {
        Row(
            Modifier
                .fillMaxWidth()
                .padding(start = 10.dp, end = 6.dp, top = 8.dp, bottom = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            Row(
                Modifier
                    .weight(1f)
                    .clip(HalTheme.shapes.control)
                    .clickable(role = Role.Button) {
                        HalHaptics.click(view)
                        expanded = !expanded
                    }
                    .padding(horizontal = 6.dp, vertical = 4.dp)
                    .semantics { contentDescription = switchCd },
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                MacBadge(
                    name = activeName,
                    connection = activeConnection ?: ConnectionState.NotPaired,
                    size = 32.dp,
                    cutoutBg = colors.sidebarBg,
                )
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(1.dp)) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(5.dp),
                    ) {
                        Text(
                            activeName,
                            style = MaterialTheme.typography.titleMedium,
                            color = colors.text,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f, fill = false),
                        )
                        if (!expanded && otherAttention != TabAttention.NONE) {
                            Box(
                                Modifier
                                    .size(7.dp)
                                    .clip(HalTheme.shapes.pill)
                                    .background(
                                        when (otherAttention) {
                                            TabAttention.NEEDS_INPUT -> colors.warning
                                            TabAttention.ASKED -> colors.asked
                                            else -> colors.success
                                        },
                                    ),
                            )
                        }
                        Icon(
                            Icons.Filled.KeyboardArrowDown,
                            contentDescription = null,
                            tint = colors.textMuted,
                            modifier = Modifier.size(18.dp).rotate(if (expanded) 180f else 0f),
                        )
                    }
                    if (activeConnection != null) {
                        val statusText = if (machines.size > 1) {
                            "${connectionLine(activeConnection)} · ${
                                pluralStringResource(R.plurals.drawer_mac_count, machines.size, machines.size)
                            }"
                        } else {
                            connectionLine(activeConnection)
                        }
                        Text(
                            statusText,
                            style = MaterialTheme.typography.labelSmall,
                            color = if (activeConnection is ConnectionState.Connected) colors.textFaint else colors.warning,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }
            if (hasPanelCommands) {
                IconButton(onClick = onOpenPanelCommands, modifier = Modifier.size(44.dp)) {
                    Icon(
                        Icons.Outlined.MoreVert,
                        contentDescription = stringResource(R.string.action_panel_commands),
                        tint = colors.textMuted,
                        modifier = Modifier.size(21.dp),
                    )
                }
            }
            if (canCustomize) {
                IconButton(onClick = onCustomize, modifier = Modifier.size(44.dp)) {
                    Icon(
                        Icons.Outlined.Tune,
                        contentDescription = stringResource(R.string.hub_customize_tabs),
                        tint = colors.textMuted,
                        modifier = Modifier.size(21.dp),
                    )
                }
            }
            IconButton(
                onClick = {
                    HalHaptics.click(view)
                    onOpenSettings()
                },
                modifier = Modifier.size(44.dp),
            ) {
                Icon(
                    Icons.Outlined.Settings,
                    contentDescription = stringResource(R.string.action_settings),
                    tint = colors.textMuted,
                    modifier = Modifier.size(21.dp),
                )
            }
        }

        AnimatedVisibility(
            visible = expanded,
            enter = expandVertically(),
            exit = shrinkVertically(),
        ) {
            Column(Modifier.fillMaxWidth().background(colors.sidebarBg)) {
                HorizontalDivider(color = colors.border)
                Column(
                    Modifier.fillMaxWidth().padding(horizontal = 8.dp, vertical = 6.dp),
                    verticalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    machines.forEach { m ->
                        key(m.hostId) {
                            DropdownMacRow(
                                machine = m,
                                selected = m.hostId == active?.hostId,
                                onClick = {
                                    HalHaptics.click(view)
                                    expanded = false
                                    onSelectMac(m.hostId)
                                },
                            )
                        }
                    }
                    HorizontalDivider(
                        Modifier.padding(horizontal = 6.dp, vertical = 4.dp),
                        color = colors.border,
                    )
                    Row(
                        Modifier
                            .fillMaxWidth()
                            .clip(HalTheme.shapes.control)
                            .clickable(role = Role.Button) {
                                HalHaptics.click(view)
                                expanded = false
                                onAddMac()
                            }
                            .heightIn(min = 44.dp)
                            .padding(horizontal = 10.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Box(
                            Modifier
                                .size(26.dp)
                                .clip(HalTheme.shapes.item)
                                .background(colors.surfaceHover),
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(
                                Icons.Filled.Add,
                                contentDescription = null,
                                tint = colors.success,
                                modifier = Modifier.size(16.dp),
                            )
                        }
                        Text(
                            stringResource(R.string.action_add_mac),
                            style = MaterialTheme.typography.labelLarge,
                            color = colors.textMuted,
                            maxLines = 1,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun DropdownMacRow(
    machine: Machine,
    selected: Boolean,
    onClick: () -> Unit,
) {
    val colors = HalTheme.colors
    val pairing by machine.pairing.collectAsStateWithLifecycle()
    val connection by machine.connection.collectAsStateWithLifecycle()
    val threads by machine.threads.collectAsStateWithLifecycle()
    val name = pairing?.hostName ?: machine.hostId
    val needsInput = remember(threads) { threads.values.count { it.needsInput } }
    val isDismissed = rememberIsDismissed(machine.hostId)
    val asked = remember(threads, isDismissed) { threads.values.count { isAsked(it, isDismissed) } }
    val unseen = remember(threads) { threads.values.count { it.unseen } }
    val news = when {
        needsInput > 0 -> stringResource(R.string.cd_mac_needs_input, name)
        asked > 0 -> stringResource(R.string.cd_mac_asked, name)
        unseen > 0 -> stringResource(R.string.cd_mac_unseen, name)
        else -> null
    }
    val rowBg = if (selected) colors.selection.compositeOver(colors.sidebarBg) else colors.sidebarBg
    Row(
        Modifier
            .fillMaxWidth()
            .clip(HalTheme.shapes.control)
            .background(if (selected) colors.selection else Color.Transparent)
            .clickable(role = Role.Button, onClick = onClick)
            .heightIn(min = 46.dp)
            .padding(horizontal = 10.dp, vertical = 6.dp)
            .semantics {
                contentDescription = listOfNotNull(name, news).joinToString(". ")
                this.selected = selected
            },
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        MacBadge(name = name, connection = connection, size = 28.dp, cutoutBg = rowBg)
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(1.dp)) {
            Text(
                name,
                style = MaterialTheme.typography.bodyMedium,
                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
                color = colors.text,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                connectionLine(connection),
                style = MaterialTheme.typography.labelSmall,
                color = if (connection is ConnectionState.Connected) colors.textFaint else colors.warning,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        when {
            needsInput > 0 -> AttentionCountPill(count = needsInput, color = colors.warning)
            asked > 0 -> AttentionCountPill(count = asked, color = colors.asked)
            unseen > 0 -> AttentionCountPill(count = unseen, color = colors.success)
        }
        if (selected) {
            Icon(
                Icons.Outlined.Check,
                contentDescription = null,
                tint = colors.accent,
                modifier = Modifier.size(18.dp),
            )
        }
    }
}

@Composable
private fun MacBadge(
    name: String,
    connection: ConnectionState,
    size: Dp,
    cutoutBg: Color,
) {
    val colors = HalTheme.colors
    val density = LocalDensity.current
    val series = colors.series[projectSeriesIndex(name)]
    val shape = HalTheme.shapes.iconFor(size)
    Box(Modifier.size(size)) {
        Box(
            Modifier
                .fillMaxSize()
                .clip(shape)
                .background(series.copy(alpha = 0.22f))
                .border(1.dp, series.copy(alpha = 0.45f), shape),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                remember(name) { projectInitials(name) },
                fontSize = with(density) { (size * 0.40f).toSp() },
                lineHeight = with(density) { (size * 0.42f).toSp() },
                fontWeight = FontWeight.Bold,
                color = series,
                maxLines = 1,
            )
        }
        Box(
            Modifier
                .align(Alignment.BottomEnd)
                .offset(x = 2.dp, y = 2.dp)
                .size(11.dp)
                .clip(HalTheme.shapes.pill)
                .background(cutoutBg)
                .padding(2.dp)
                .clip(HalTheme.shapes.pill)
                .background(connectionColor(connection)),
        )
    }
}

@Composable
internal fun AttentionCountPill(count: Int, color: Color, contentDescription: String? = null) {
    val colors = HalTheme.colors
    val density = LocalDensity.current
    Box(
        Modifier
            .then(if (contentDescription != null) Modifier.clearAndSetSemantics { this.contentDescription = contentDescription } else Modifier)
            .heightIn(min = 16.dp)
            .clip(HalTheme.shapes.pill)
            .background(color)
            .padding(horizontal = 5.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            "$count",
            fontSize = with(density) { 10.dp.toSp() },
            lineHeight = with(density) { 12.dp.toSp() },
            fontWeight = FontWeight.Bold,
            color = colors.appBg,
            maxLines = 1,
        )
    }
}

@Composable
private fun MachineProjectsBody(
    machine: Machine,
    currentProject: String?,
    bottomRoom: Dp,
    onOpenProject: (String) -> Unit,
    onOpenThread: (thread: String, project: String) -> Unit,
) {
    val colors = HalTheme.colors
    val connection by machine.connection.collectAsStateWithLifecycle()
    val projects by machine.projects.collectAsStateWithLifecycle()
    val threads by machine.threads.collectAsStateWhileVisible()
    val pending by machine.pending.collectAsStateWithLifecycle()
    val heldOps by machine.heldOps.collectAsStateWithLifecycle()
    val rows = remember(projects, threads) { threadRowsByProject(projects, threads) }
    val waiting = remember(projects, rows) { needsInputFromRows(projects, rows) }
    val isDismissed = rememberIsDismissed(machine.hostId)
    val navBottom = WindowInsets.navigationBars.asPaddingValues().calculateBottomPadding()
    // While the banner shows, it lists what waits to send under its own
    // words: drawn over the top of the list, it would cover a section there.
    val bannerShows = connectionProblem(connection) != null
    // The held rows' height in the banner: the list starts that much lower, so
    // they cover nothing. It changes as messages are held, sent or cancelled.
    // When the banner comes or goes with messages held, it takes the place of
    // the list's own "Waiting to send" section (a little shorter: no heading).
    var heldRoomPx by remember { mutableIntStateOf(0) }
    val heldRoom = if (bannerShows && pending.isNotEmpty()) with(LocalDensity.current) { heldRoomPx.toDp() } else 0.dp
    val pendingRows: @Composable () -> Unit = {
        pending.forEach { item ->
            // A photo sent on its own has no text.
            val said = item.text.ifEmpty { "\uD83D\uDCF7" }
            val text = if (item.thread == null) {
                stringResource(R.string.pending_new_thread, said)
            } else {
                val title = threads[item.thread]?.title ?: stringResource(R.string.untitled_thread)
                stringResource(R.string.pending_in_thread, title, said)
            }
            val cancellable = com.halicarnassus.android.data.isHeldUnsent(heldOps, item.op)
            PendingRow(
                text,
                onCancel = if (cancellable) ({ machine.cancel(item) }) else null,
                subtitle = stringResource(
                    if (cancellable) R.string.pending_waiting else R.string.pending_sending,
                ),
                icon = if (cancellable) Icons.Outlined.Schedule else Icons.Rounded.ArrowUpward,
            )
        }
    }
    Box(Modifier.fillMaxSize()) {
        Column(Modifier.fillMaxSize()) {
            Spacer(Modifier.height(heldRoom))
            if (pending.isNotEmpty() && !bannerShows) {
                Column(Modifier.padding(horizontal = 12.dp, vertical = 8.dp)) {
                    Text(
                        stringResource(R.string.pending_heading),
                        style = MaterialTheme.typography.labelLarge,
                        color = colors.accent,
                    )
                    pendingRows()
                }
                HorizontalDivider(color = colors.border)
            }
            when {
                projects.isEmpty() && connection !is ConnectionState.Connected -> Box(
                    Modifier.fillMaxSize(),
                    contentAlignment = Alignment.Center,
                ) { PulsingDot(size = 10.dp) }
                projects.isEmpty() -> EmptyState(stringResource(R.string.projects_empty))
                else -> LazyColumn(
                    Modifier.fillMaxSize(),
                    contentPadding = PaddingValues(bottom = navBottom + bottomRoom),
                ) {
                    // Gone entirely (no heading, divider or padding) once nothing waits.
                    if (waiting.isNotEmpty()) {
                        item(key = "waiting-heading", contentType = "heading") {
                            DrawerHeading(
                                "${stringResource(R.string.drawer_needs_input).uppercase()} · ${waiting.size}",
                                color = colors.warning,
                            )
                        }
                        items(waiting, key = { "w:${it.first.id}" }, contentType = { "waiting" }) { (thread, project) ->
                            NeedsInputRow(thread, project) { onOpenThread(thread.id, project.path) }
                        }
                        item(key = "waiting-divider", contentType = "divider") { DrawerDivider() }
                    }
                    item(key = "heading", contentType = "heading") {
                        DrawerHeading(stringResource(R.string.drawer_projects).uppercase())
                    }
                    items(projects, key = { "p:${it.path}" }, contentType = { "project" }) { project ->
                        DrawerProjectRow(
                            project = project,
                            rows = rows[project.path].orEmpty(),
                            selected = project.path == currentProject,
                            isDismissed = isDismissed,
                            onClick = { onOpenProject(project.path) },
                        )
                    }
                }
            }
        }
        // Over the top, taking no room: it never moves what's under a finger (#592).
        ConnectionBanner(
            machine,
            below = if (pending.isEmpty()) {
                null
            } else {
                {
                    Column(
                        Modifier
                            .onSizeChanged { heldRoomPx = it.height }
                            .padding(start = 17.dp, end = 8.dp, bottom = 8.dp),
                    ) { pendingRows() }
                }
            },
        )
    }
}

@Composable
private fun DrawerHeading(text: String, color: Color = HalTheme.colors.textFaint) {
    Text(
        text,
        style = MaterialTheme.typography.labelSmall,
        fontWeight = FontWeight.SemiBold,
        color = color,
        modifier = Modifier.padding(start = 16.dp, top = 12.dp, bottom = 6.dp).semantics { heading() },
    )
}

@Composable
private fun DrawerDivider() {
    HorizontalDivider(
        Modifier.padding(horizontal = 12.dp, vertical = 6.dp),
        color = HalTheme.colors.border,
    )
}

/** A thread waiting on the user, warm-tinted: its title, and its project and how long ago. */
@Composable
private fun NeedsInputRow(thread: ThreadInfo, project: ProjectInfo, onClick: () -> Unit) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val shape = HalTheme.shapes.control
    Row(
        Modifier
            .fillMaxWidth()
            .padding(horizontal = 8.dp, vertical = 3.dp)
            .clip(shape)
            .background(colors.warningSoft)
            .border(1.dp, colors.warning.copy(alpha = 0.30f), shape)
            .clickable(role = Role.Button) {
                HalHaptics.click(view)
                onClick()
            }
            .heightIn(min = 52.dp)
            .padding(horizontal = 12.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        ThreadStatusIcon(thread, size = 16.dp)
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(1.dp)) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                Text(
                    thread.title ?: stringResource(R.string.untitled_thread),
                    style = MaterialTheme.typography.bodyMedium,
                    fontWeight = FontWeight.SemiBold,
                    color = colors.text,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f, fill = false),
                )
                if (thread.background) {
                    BackgroundThreadIcon(size = 13.dp)
                }
            }
            Text(
                "${project.name} · ${shortRelativeTime(thread.updatedAt)}",
                style = MaterialTheme.typography.labelSmall,
                color = colors.textMuted,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

/**
 * A plugin panel's icon from the Mac (its built-in `icon` name), drawn in
 * [tint]; [fallback] (the grid icon) when it has none or it hasn't arrived.
 */
@Composable
internal fun PanelIcon(
    machine: Machine,
    iconName: String?,
    tint: Color,
    size: Dp,
    fallback: ImageVector = Icons.Outlined.GridView,
) {
    val name = iconName?.takeIf { it.isNotBlank() }
    val icons by machine.icons.collectAsStateWithLifecycle()
    val connection by machine.connection.collectAsStateWithLifecycle()
    val connected = connection is ConnectionState.Connected
    if (name != null && connected) {
        LaunchedEffect(machine, name) { machine.requestIcon(name) }
    }
    val scene = name?.let { icons[it] }
    if (scene != null) {
        VectorSceneCanvas(
            scene = scene,
            currentTint = tint,
            interactive = false,
            modifier = Modifier.size(size),
        )
    } else {
        Icon(
            fallback,
            contentDescription = null,
            tint = tint,
            modifier = Modifier.size(size),
        )
    }
}

/** A project as one row: avatar, name, how many threads (and running), and what needs a look. */
@Composable
private fun DrawerProjectRow(
    project: ProjectInfo,
    rows: List<ThreadRow>,
    selected: Boolean,
    isDismissed: (ThreadInfo) -> Boolean,
    onClick: () -> Unit,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val needsInput = remember(rows) { rows.count { it.thread.needsInput } }
    val asked = remember(rows, isDismissed) { rows.count { isAsked(it.thread, isDismissed) } }
    val unseen = remember(rows) { rows.count { it.thread.unseen } }
    val running = remember(rows) { rows.count { it.thread.running } }
    val count = pluralStringResource(R.plurals.project_thread_count, rows.size, rows.size)
    val subtitle = when {
        rows.isEmpty() -> stringResource(R.string.project_no_threads)
        running > 0 -> pluralStringResource(R.plurals.project_threads_running, running, count, running)
        else -> count
    }
    Row(
        Modifier
            .fillMaxWidth()
            .padding(horizontal = 8.dp, vertical = 2.dp)
            .clip(HalTheme.shapes.control)
            .background(if (selected) colors.selection else Color.Transparent)
            .clickable(role = Role.Button) {
                HalHaptics.click(view)
                onClick()
            }
            .heightIn(min = 54.dp)
            .padding(horizontal = 10.dp, vertical = 7.dp)
            .semantics { this.selected = selected },
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        ProjectAvatar(project, size = 32.dp)
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(1.dp)) {
            Text(
                project.name,
                style = MaterialTheme.typography.bodyLarge,
                fontWeight = FontWeight.SemiBold,
                color = colors.text,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                subtitle,
                style = MaterialTheme.typography.labelMedium,
                color = colors.textFaint,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (running > 0) DottedCircleIcon(color = colors.info, size = 13.dp)
            when {
                needsInput > 0 -> AttentionCountPill(
                    count = needsInput,
                    color = colors.warning,
                    contentDescription = pluralStringResource(R.plurals.cd_count_needs_input, needsInput, needsInput),
                )
                asked > 0 -> AttentionCountPill(
                    count = asked,
                    color = colors.asked,
                    contentDescription = pluralStringResource(R.plurals.cd_count_asked, asked, asked),
                )
                unseen > 0 -> Icon(
                    Icons.Outlined.CheckCircle,
                    contentDescription = null,
                    tint = colors.success,
                    modifier = Modifier.size(13.dp),
                )
            }
        }
    }
}

/** Coarse attention bucket for a Mac's threads: needs input > asked > unseen > none. */
internal fun macAttention(
    threads: Collection<ThreadInfo>,
    isDismissed: (ThreadInfo) -> Boolean,
): TabAttention = when {
    threads.any { it.needsInput } -> TabAttention.NEEDS_INPUT
    threads.any { isAsked(it, isDismissed) } -> TabAttention.ASKED
    threads.any { it.unseen } -> TabAttention.UNSEEN
    else -> TabAttention.NONE
}

internal fun maxAttention(a: TabAttention, b: TabAttention): TabAttention =
    if (attentionRank(b) > attentionRank(a)) b else a

private fun attentionRank(a: TabAttention): Int = when (a) {
    TabAttention.NONE -> 0
    TabAttention.UNSEEN -> 1
    TabAttention.ASKED -> 2
    TabAttention.NEEDS_INPUT -> 3
}
