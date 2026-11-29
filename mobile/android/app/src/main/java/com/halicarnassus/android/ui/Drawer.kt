package com.halicarnassus.android.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandVertically
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.Menu
import androidx.compose.material.icons.outlined.Check
import androidx.compose.material.icons.outlined.GridView
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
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
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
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
import com.halicarnassus.android.data.Machine
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.PanelInfo
import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.ThreadInfo

/** The conversation on screen: a thread on one Mac. */
data class OpenThread(val hostId: String, val thread: String)

/** An app-wide plugin panel open full screen in the conversation's place. */
data class OpenAppPanel(val hostId: String, val show: String, val title: String)

/**
 * The drawer under the conversation: full-width app-wide panels (when any),
 * projects and threads with a header dropdown switcher for paired Macs and
 * Settings at the top right.
 */
@Composable
fun MachinesDrawer(
    machines: List<Machine>,
    active: String?,
    current: OpenThread?,
    currentPanel: OpenAppPanel?,
    onSelectMac: (String) -> Unit,
    onOpenThread: (OpenThread) -> Unit,
    onOpenPanel: (OpenAppPanel) -> Unit,
    onNewThread: (hostId: String, project: String) -> Unit,
    onAddMac: () -> Unit,
    onOpenSettings: () -> Unit,
    /** The drawer is what shows: say here what the Mac reports (a send that failed). */
    showNotices: Boolean,
) {
    val colors = HalTheme.colors
    // Folded projects, as "host:path", kept across switching Macs and rotation.
    var folded by rememberSaveable { mutableStateOf(listOf<String>()) }
    val machine = machines.firstOrNull { it.hostId == active }
    val snackbar = remember { SnackbarHostState() }
    LaunchedEffect(machine, showNotices) {
        if (machine != null && showNotices) machine.notices.collect { snackbar.showSnackbar(it) }
    }
    Box(Modifier.fillMaxSize().background(colors.appBg)) {
        Column(Modifier.fillMaxSize().statusBarsPadding()) {
            MacSwitcherHeader(
                machines = machines,
                active = machine,
                drawerOpen = showNotices,
                onSelectMac = onSelectMac,
                onAddMac = onAddMac,
                onOpenSettings = onOpenSettings,
            )
            HorizontalDivider(color = colors.border)
            Box(Modifier.weight(1f).fillMaxWidth()) {
                if (machine != null) {
                    key(machine.hostId) {
                        CompositionLocalProvider(LocalHostId provides machine.hostId) {
                            MachineProjectsBody(
                                machine = machine,
                                current = current?.thread?.takeIf { current.hostId == machine.hostId },
                                currentPanelShow = currentPanel?.show?.takeIf { currentPanel.hostId == machine.hostId },
                                onOpenThread = { onOpenThread(OpenThread(machine.hostId, it)) },
                                onOpenPanel = { panel ->
                                    onOpenPanel(OpenAppPanel(machine.hostId, panel.show, panel.title))
                                },
                                onNewThread = { onNewThread(machine.hostId, it) },
                                folded = { "${machine.hostId}:$it" in folded },
                                onToggleFold = {
                                    val key = "${machine.hostId}:$it"
                                    folded = if (key in folded) folded - key else folded + key
                                },
                            )
                        }
                    }
                }
            }
        }
        SnackbarHost(snackbar, Modifier.align(Alignment.BottomCenter).navigationBarsPadding())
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
    onSelectMac: (String) -> Unit,
    onAddMac: () -> Unit,
    onOpenSettings: () -> Unit,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    var expanded by rememberSaveable { mutableStateOf(false) }

    LaunchedEffect(drawerOpen) {
        if (!drawerOpen) expanded = false
    }

    // Aggregate attention badge across non-active Macs so nothing is missed while collapsed.
    var otherNeedsInput = false
    var otherUnseen = false
    machines.forEach { m ->
        key(m.hostId) {
            if (m.hostId != active?.hostId) {
                val threads by m.threads.collectAsStateWithLifecycle()
                if (threads.values.any { it.needsInput }) otherNeedsInput = true
                if (threads.values.any { it.unseen }) otherUnseen = true
            }
        }
    }

    val activePairing = active?.pairing?.collectAsStateWithLifecycle()?.value
    val activeConnection = active?.connection?.collectAsStateWithLifecycle()?.value
    val activeName = activePairing?.hostName ?: stringResource(R.string.app_name)
    val switchCd = stringResource(R.string.cd_switch_mac, activeName)

    Column(Modifier.fillMaxWidth()) {
        Row(
            Modifier
                .fillMaxWidth()
                .padding(start = 10.dp, end = 6.dp, top = 8.dp, bottom = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Row(
                Modifier
                    .weight(1f)
                    .clip(RoundedCornerShape(10.dp))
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
                    cutoutBg = colors.appBg,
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
                        if (!expanded && (otherNeedsInput || otherUnseen)) {
                            Box(
                                Modifier
                                    .size(7.dp)
                                    .clip(CircleShape)
                                    .background(if (otherNeedsInput) colors.warning else colors.success),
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
            IconButton(
                onClick = {
                    HalHaptics.click(view)
                    onOpenSettings()
                },
                modifier = Modifier.size(40.dp),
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
                            .clip(RoundedCornerShape(8.dp))
                            .clickable(role = Role.Button) {
                                HalHaptics.click(view)
                                expanded = false
                                onAddMac()
                            }
                            .heightIn(min = 40.dp)
                            .padding(horizontal = 10.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Box(
                            Modifier
                                .size(26.dp)
                                .clip(RoundedCornerShape(7.dp))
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
    val unseen = remember(threads) { threads.values.count { it.unseen } }
    val news = when {
        needsInput > 0 -> stringResource(R.string.cd_mac_needs_input, name)
        unseen > 0 -> stringResource(R.string.cd_mac_unseen, name)
        else -> null
    }
    val rowBg = if (selected) colors.selection.compositeOver(colors.sidebarBg) else colors.sidebarBg
    Row(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(8.dp))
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
        if (needsInput > 0 || unseen > 0) {
            AttentionCountPill(
                count = if (needsInput > 0) needsInput else unseen,
                color = if (needsInput > 0) colors.warning else colors.success,
            )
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
    val shape = RoundedCornerShape(size * 0.28f)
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
                .clip(CircleShape)
                .background(cutoutBg)
                .padding(2.dp)
                .clip(CircleShape)
                .background(connectionColor(connection)),
        )
    }
}

@Composable
private fun AttentionCountPill(count: Int, color: Color) {
    val colors = HalTheme.colors
    val density = LocalDensity.current
    Box(
        Modifier
            .heightIn(min = 16.dp)
            .clip(CircleShape)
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
    current: String?,
    currentPanelShow: String?,
    onOpenThread: (String) -> Unit,
    onOpenPanel: (PanelInfo) -> Unit,
    onNewThread: (String) -> Unit,
    folded: (String) -> Boolean,
    onToggleFold: (String) -> Unit,
) {
    val colors = HalTheme.colors
    val connection by machine.connection.collectAsStateWithLifecycle()
    val appPanels by machine.appPanels.collectAsStateWithLifecycle()
    val projects by machine.projects.collectAsStateWithLifecycle()
    val threads by machine.threads.collectAsStateWithLifecycle()
    val pending by machine.pending.collectAsStateWithLifecycle()
    val rows = remember(projects, threads) { projects.associate { it.path to threadRows(it, threads) } }
    Column(Modifier.fillMaxSize()) {
        ConnectionBanner(machine)
        if (pending.isNotEmpty()) {
            Column(Modifier.padding(horizontal = 12.dp, vertical = 8.dp)) {
                Text(
                    stringResource(R.string.pending_heading),
                    style = MaterialTheme.typography.labelLarge,
                    color = colors.accent,
                )
                pending.forEach { item ->
                    // A photo sent on its own has no text.
                    val said = item.text.ifEmpty { "\uD83D\uDCF7" }
                    val text = if (item.thread == null) {
                        stringResource(R.string.pending_new_thread, said)
                    } else {
                        val title = threads[item.thread]?.title ?: stringResource(R.string.untitled_thread)
                        stringResource(R.string.pending_in_thread, title, said)
                    }
                    PendingRow(text, onCancel = { machine.cancel(item) })
                }
            }
            HorizontalDivider(color = colors.border)
        }
        when {
            projects.isEmpty() && appPanels.isEmpty() && connection !is ConnectionState.Connected -> Box(
                Modifier.fillMaxSize(),
                contentAlignment = Alignment.Center,
            ) { PulsingDot(size = 10.dp) }
            projects.isEmpty() && appPanels.isEmpty() -> EmptyState(stringResource(R.string.projects_empty))
            else -> LazyColumn(
                Modifier.fillMaxSize(),
                contentPadding = WindowInsets.navigationBars.asPaddingValues(),
            ) {
                if (appPanels.isNotEmpty()) {
                    item(key = "panels-heading", contentType = "heading") {
                        Text(
                            stringResource(R.string.drawer_panels).uppercase(),
                            style = MaterialTheme.typography.labelSmall,
                            color = colors.textFaint,
                            modifier = Modifier.padding(start = 16.dp, top = 10.dp, bottom = 4.dp),
                        )
                    }
                    items(appPanels, key = { "panel:${it.show}" }, contentType = { "app-panel" }) { panel ->
                        DrawerPanelRow(
                            machine = machine,
                            panel = panel,
                            iconName = panel.icon,
                            selected = panel.show == currentPanelShow,
                            onClick = { onOpenPanel(panel) },
                        )
                    }
                    item(key = "panels-divider", contentType = "divider") {
                        HorizontalDivider(
                            Modifier.padding(horizontal = 12.dp, vertical = 6.dp),
                            color = colors.border,
                        )
                    }
                }
                if (projects.isNotEmpty()) {
                    item(key = "heading", contentType = "heading") {
                        Text(
                            stringResource(R.string.drawer_projects).uppercase(),
                            style = MaterialTheme.typography.labelSmall,
                            color = colors.textFaint,
                            modifier = Modifier.padding(start = 16.dp, top = 10.dp, bottom = 2.dp),
                        )
                    }
                    for (project in projects) {
                        val mine = rows[project.path].orEmpty()
                        val open = !folded(project.path)
                        item(key = "p:${project.path}", contentType = "project") {
                            ProjectHeader(
                                project = project,
                                rows = mine,
                                open = open,
                                onToggle = { onToggleFold(project.path) },
                                onNewThread = { onNewThread(project.path) },
                            )
                        }
                        if (open) {
                            items(mine, key = { "t:${it.thread.id}" }, contentType = { "thread" }) { row ->
                                DrawerThreadRow(row, selected = row.thread.id == current) { onOpenThread(row.thread.id) }
                            }
                            if (mine.isEmpty()) {
                                item(key = "e:${project.path}", contentType = "empty") {
                                    Text(
                                        stringResource(R.string.threads_empty),
                                        style = MaterialTheme.typography.bodySmall,
                                        color = colors.textFaint,
                                        modifier = Modifier.padding(start = 42.dp, top = 2.dp, bottom = 6.dp),
                                    )
                                }
                            }
                        }
                    }
                } else if (connection is ConnectionState.Connected) {
                    item(key = "projects-empty", contentType = "empty") {
                        Text(
                            stringResource(R.string.projects_empty),
                            style = MaterialTheme.typography.bodySmall,
                            color = colors.textFaint,
                            modifier = Modifier.padding(horizontal = 16.dp, vertical = 10.dp),
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun DrawerPanelRow(
    machine: Machine,
    panel: PanelInfo,
    iconName: String?,
    selected: Boolean,
    onClick: () -> Unit,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    Row(
        Modifier
            .fillMaxWidth()
            .padding(horizontal = 8.dp, vertical = 1.dp)
            .clip(RoundedCornerShape(8.dp))
            .background(if (selected) colors.selection else Color.Transparent)
            .clickable(role = Role.Button) {
                HalHaptics.click(view)
                onClick()
            }
            .heightIn(min = 44.dp)
            .padding(horizontal = 8.dp, vertical = 6.dp)
            .semantics { this.selected = selected },
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        PanelIconBadge(machine = machine, iconName = iconName, selected = selected)
        Text(
            panel.title,
            style = MaterialTheme.typography.bodyMedium,
            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
            color = if (selected) colors.text else colors.text.copy(alpha = 0.92f),
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
        )
    }
}

@Composable
private fun PanelIconBadge(
    machine: Machine,
    iconName: String?,
    selected: Boolean,
) {
    val colors = HalTheme.colors
    val tint = if (selected) colors.accent else colors.textMuted
    val bg = if (selected) colors.accentSoft else colors.surfaceHover
    val name = iconName?.takeIf { it.isNotBlank() }
    val icons by machine.icons.collectAsStateWithLifecycle()
    val connection by machine.connection.collectAsStateWithLifecycle()
    val connected = connection is ConnectionState.Connected
    if (name != null && connected) {
        LaunchedEffect(machine, name) { machine.requestIcon(name) }
    }
    val scene = name?.let { icons[it] }
    Box(
        Modifier
            .size(28.dp)
            .clip(RoundedCornerShape(7.dp))
            .background(bg),
        contentAlignment = Alignment.Center,
    ) {
        if (scene != null) {
            VectorSceneCanvas(
                scene = scene,
                currentTint = tint,
                interactive = false,
                modifier = Modifier.size(16.dp),
            )
        } else {
            Icon(
                Icons.Outlined.GridView,
                contentDescription = null,
                tint = tint,
                modifier = Modifier.size(16.dp),
            )
        }
    }
}

@Composable
private fun ProjectHeader(
    project: ProjectInfo,
    rows: List<ThreadRow>,
    open: Boolean,
    onToggle: () -> Unit,
    onNewThread: () -> Unit,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val needsInput = remember(rows) { rows.count { it.thread.needsInput } }
    val unseen = remember(rows) { rows.count { it.thread.unseen } }
    val running = remember(rows) { rows.count { it.thread.running } }
    val toggleLabel = stringResource(
        if (open) R.string.action_collapse_project else R.string.action_expand_project,
        project.name,
    )
    Row(
        Modifier
            .fillMaxWidth()
            .padding(horizontal = 8.dp)
            .clip(RoundedCornerShape(8.dp))
            .clickable(onClickLabel = toggleLabel, onClick = onToggle)
            .heightIn(min = 38.dp)
            .padding(start = 8.dp, end = 0.dp, top = 3.dp, bottom = 3.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        ProjectAvatar(project, size = 22.dp)
        // The name takes what it needs, its state and the fold arrow follow it,
        // and New thread stays at the end.
        Row(
            Modifier.weight(1f),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            Text(
                project.name,
                style = MaterialTheme.typography.titleSmall,
                color = colors.text,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f, fill = false),
            )
            when {
                needsInput > 0 -> Box(Modifier.size(7.dp).clip(CircleShape).background(colors.warning))
                running > 0 -> PulsingDot(size = 7.dp)
                unseen > 0 -> Box(Modifier.size(7.dp).clip(CircleShape).background(colors.success))
            }
            Icon(
                Icons.Filled.KeyboardArrowDown,
                contentDescription = null,
                tint = colors.textFaint,
                modifier = Modifier.size(17.dp).rotate(if (open) 0f else -90f),
            )
        }
        IconButton(
            onClick = {
                HalHaptics.click(view)
                onNewThread()
            },
            modifier = Modifier.size(36.dp),
        ) {
            Icon(
                Icons.Filled.Add,
                contentDescription = stringResource(R.string.action_new_thread_in, project.name),
                tint = colors.textMuted,
                modifier = Modifier.size(19.dp),
            )
        }
    }
}

@Composable
private fun DrawerThreadRow(row: ThreadRow, selected: Boolean, onClick: () -> Unit) {
    val colors = HalTheme.colors
    val thread = row.thread
    Row(
        Modifier
            .fillMaxWidth()
            .padding(horizontal = 8.dp, vertical = 1.dp)
            .clip(RoundedCornerShape(8.dp))
            .background(if (selected) colors.selection else Color.Transparent)
            .clickable(onClick = onClick)
            .heightIn(min = 38.dp)
            .padding(start = (11 + row.depth * 14).dp, end = 10.dp, top = 5.dp, bottom = 5.dp)
            .semantics { this.selected = selected },
        verticalAlignment = Alignment.CenterVertically,
    ) {
        ThreadStatusIcon(thread, size = 16.dp)
        Spacer(Modifier.width(7.dp))
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(1.dp)) {
            Text(
                thread.title ?: stringResource(R.string.untitled_thread),
                style = MaterialTheme.typography.bodyMedium,
                fontWeight = if (selected || thread.unseen || thread.needsInput) FontWeight.SemiBold else FontWeight.Normal,
                color = if (selected) colors.text else colors.text.copy(alpha = 0.92f),
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            ThreadMeta(thread)
        }
    }
}

@Composable
private fun ThreadMeta(thread: ThreadInfo) {
    val colors = HalTheme.colors
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
        // "Needs your input" says more than the branch, and leaves it no room in the drawer.
        thread.branch?.takeUnless { thread.needsInput }?.let { branch ->
            Icon(
                painterResource(R.drawable.ic_git_branch),
                contentDescription = null,
                modifier = Modifier.size(12.dp),
                tint = colors.textFaint,
            )
            Text(
                branch,
                style = MaterialTheme.typography.bodySmall.copy(fontFamily = CodeFont, fontSize = 12.sp),
                color = colors.textFaint,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f, fill = false),
            )
            Text("·", style = MaterialTheme.typography.bodySmall, color = colors.textFaint)
        }
        Text(
            when {
                thread.needsInput -> stringResource(R.string.thread_needs_input)
                thread.running -> stringResource(R.string.thread_running)
                else -> relativeTime(thread.updatedAt)
            },
            style = MaterialTheme.typography.bodySmall,
            color = when {
                thread.needsInput -> colors.warning
                thread.running -> colors.accent
                else -> colors.textFaint
            },
            maxLines = 1,
        )
    }
}

/** The conversation pane with no thread chosen yet: a calm pointer to the drawer. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun NoThreadPane(onOpenDrawer: () -> Unit) {
    val colors = HalTheme.colors
    Box(Modifier.fillMaxSize().halCanvasBackground(colors)) {
        Scaffold(
            containerColor = Color.Transparent,
            contentColor = colors.text,
            topBar = {
                Column {
                    TopAppBar(
                        colors = halTopAppBarColors(),
                        title = {},
                        navigationIcon = {
                            IconButton(onClick = onOpenDrawer) {
                                Icon(Icons.Filled.Menu, stringResource(R.string.action_open_drawer))
                            }
                        },
                    )
                    HorizontalDivider(color = colors.border)
                }
            },
        ) { padding ->
            EmptyState(
                stringResource(R.string.drawer_no_thread),
                modifier = Modifier.padding(padding),
                body = stringResource(R.string.drawer_no_thread_body),
            )
        }
    }
}
