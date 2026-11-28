package com.halicarnassus.android.ui

import androidx.compose.animation.core.animateDpAsState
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
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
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
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.Menu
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
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Machine
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.ThreadInfo

/** The conversation on screen: a thread on one Mac. */
data class OpenThread(val hostId: String, val thread: String)

/**
 * The drawer under the conversation, in two columns as in Discord: a rail
 * of paired Macs ("servers") with pairing another and Settings at its foot,
 * and the chosen Mac's projects ("channels"), each with its threads.
 */
@Composable
fun MachinesDrawer(
    machines: List<Machine>,
    active: String?,
    current: OpenThread?,
    onSelectMac: (String) -> Unit,
    onOpenThread: (OpenThread) -> Unit,
    onNewThread: (hostId: String, project: String) -> Unit,
    onAddMac: () -> Unit,
    onOpenSettings: () -> Unit,
    /** The drawer is what shows: say here what the Mac reports (a send that failed). */
    showNotices: Boolean,
) {
    // Folded projects, as "host:path", kept across switching Macs and rotation.
    var folded by rememberSaveable { mutableStateOf(listOf<String>()) }
    Row(Modifier.fillMaxSize()) {
        MachineRail(machines, active, onSelectMac, onAddMac, onOpenSettings)
        val machine = machines.firstOrNull { it.hostId == active }
        Box(Modifier.weight(1f).fillMaxHeight()) {
            if (machine != null) {
                key(machine.hostId) {
                    CompositionLocalProvider(LocalHostId provides machine.hostId) {
                        MachinePanel(
                            machine = machine,
                            current = current?.thread?.takeIf { current.hostId == machine.hostId },
                            onOpenThread = { onOpenThread(OpenThread(machine.hostId, it)) },
                            onNewThread = { onNewThread(machine.hostId, it) },
                            folded = { "${machine.hostId}:$it" in folded },
                            onToggleFold = {
                                val key = "${machine.hostId}:$it"
                                folded = if (key in folded) folded - key else folded + key
                            },
                            showNotices = showNotices,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun MachineRail(
    machines: List<Machine>,
    active: String?,
    onSelect: (String) -> Unit,
    onAddMac: () -> Unit,
    onOpenSettings: () -> Unit,
) {
    val colors = HalTheme.colors
    Column(
        Modifier
            .width(RAIL_WIDTH)
            .fillMaxHeight()
            .background(colors.sidebarBg)
            .statusBarsPadding()
            .navigationBarsPadding()
            .padding(vertical = 12.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Column(
            Modifier.weight(1f).fillMaxWidth().verticalScroll(rememberScrollState()),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            machines.forEach { machine ->
                key(machine.hostId) {
                    MachineTile(machine, selected = machine.hostId == active) { onSelect(machine.hostId) }
                }
            }
        }
        HorizontalDivider(Modifier.width(32.dp).padding(vertical = 8.dp), color = colors.border)
        RailButton(stringResource(R.string.action_add_mac), onAddMac) {
            Icon(Icons.Filled.Add, null, tint = colors.success, modifier = Modifier.size(24.dp))
        }
        Spacer(Modifier.height(8.dp))
        RailButton(stringResource(R.string.action_settings), onOpenSettings) {
            Icon(Icons.Outlined.Settings, null, tint = colors.textMuted, modifier = Modifier.size(22.dp))
        }
    }
}

@Composable
private fun RailButton(label: String, onClick: () -> Unit, icon: @Composable () -> Unit) {
    val colors = HalTheme.colors
    val view = LocalView.current
    Box(
        Modifier
            .size(TILE)
            .clip(RoundedCornerShape(TILE / 2))
            .background(colors.surfaceHover)
            .clickable(role = Role.Button) {
                HalHaptics.click(view)
                onClick()
            }
            .semantics { contentDescription = label },
        contentAlignment = Alignment.Center,
    ) { icon() }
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

/**
 * A Mac in the rail: its initials on its series color, rounder when not
 * chosen; a pill at the left edge for the chosen one (a dot for one with
 * news); its connection in the corner; a badge when a thread needs input
 * or finished unseen.
 */
@Composable
private fun MachineTile(machine: Machine, selected: Boolean, onClick: () -> Unit) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val pairing by machine.pairing.collectAsStateWithLifecycle()
    val connection by machine.connection.collectAsStateWithLifecycle()
    val threads by machine.threads.collectAsStateWithLifecycle()
    val name = pairing?.hostName ?: machine.hostId
    val needsInput = remember(threads) { threads.values.count { it.needsInput } }
    val unseen = remember(threads) { threads.values.count { it.unseen } }
    val series = colors.series[projectSeriesIndex(name)]
    val corner by animateDpAsState(if (selected) 16.dp else TILE / 2, label = "tile corner")
    val pill by animateDpAsState(
        when {
            selected -> 36.dp
            needsInput > 0 || unseen > 0 -> 8.dp
            else -> 0.dp
        },
        label = "tile pill",
    )
    val news = when {
        needsInput > 0 -> stringResource(R.string.cd_mac_needs_input, name)
        unseen > 0 -> stringResource(R.string.cd_mac_unseen, name)
        else -> null
    }
    Box(Modifier.fillMaxWidth().height(TILE)) {
        Box(
            Modifier
                .align(Alignment.CenterStart)
                .width(4.dp)
                .height(pill)
                .clip(RoundedCornerShape(topEnd = 4.dp, bottomEnd = 4.dp))
                .background(colors.text),
        )
        Box(
            Modifier
                .align(Alignment.Center)
                .size(TILE)
                .clip(RoundedCornerShape(corner))
                .background(if (selected) series.copy(alpha = 0.32f) else series.copy(alpha = 0.18f))
                .then(if (selected) Modifier.border(1.5.dp, series.copy(alpha = 0.7f), RoundedCornerShape(corner)) else Modifier)
                .clickable(role = Role.Button) {
                    HalHaptics.click(view)
                    onClick()
                }
                .semantics {
                    contentDescription = listOfNotNull(name, news).joinToString(". ")
                    this.selected = selected
                },
            contentAlignment = Alignment.Center,
        ) {
            Text(
                remember(name) { projectInitials(name) },
                fontSize = 17.sp,
                fontWeight = FontWeight.Bold,
                color = series,
                maxLines = 1,
            )
        }
        // Connection, bottom right, cut out of the rail's color.
        Box(
            Modifier
                .align(Alignment.Center)
                .offset(TILE / 2 - 6.dp, TILE / 2 - 6.dp)
                .size(14.dp)
                .clip(CircleShape)
                .background(colors.sidebarBg)
                .padding(2.5.dp)
                .clip(CircleShape)
                .background(connectionColor(connection)),
        )
        if (needsInput > 0 || unseen > 0) {
            Box(
                Modifier
                    .align(Alignment.Center)
                    .offset(TILE / 2 - 6.dp, -(TILE / 2 - 6.dp))
                    .heightIn(min = 16.dp)
                    .clip(CircleShape)
                    .background(colors.sidebarBg)
                    .padding(2.dp)
                    .clip(CircleShape)
                    .background(if (needsInput > 0) colors.warning else colors.success)
                    .padding(horizontal = 4.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    "${if (needsInput > 0) needsInput else unseen}",
                    fontSize = 9.sp,
                    lineHeight = 11.sp,
                    fontWeight = FontWeight.Bold,
                    color = colors.appBg,
                )
            }
        }
    }
}

/** One Mac's side of the drawer: its name and connection, then projects with their threads. */
@Composable
private fun MachinePanel(
    machine: Machine,
    current: String?,
    onOpenThread: (String) -> Unit,
    onNewThread: (String) -> Unit,
    folded: (String) -> Boolean,
    onToggleFold: (String) -> Unit,
    showNotices: Boolean,
) {
    val colors = HalTheme.colors
    val snackbar = remember { SnackbarHostState() }
    LaunchedEffect(machine, showNotices) {
        if (showNotices) machine.notices.collect { snackbar.showSnackbar(it) }
    }
    Box(Modifier.fillMaxSize()) {
        MachinePanelContent(machine, current, onOpenThread, onNewThread, folded, onToggleFold)
        SnackbarHost(snackbar, Modifier.align(Alignment.BottomCenter).navigationBarsPadding())
    }
}

@Composable
private fun MachinePanelContent(
    machine: Machine,
    current: String?,
    onOpenThread: (String) -> Unit,
    onNewThread: (String) -> Unit,
    folded: (String) -> Boolean,
    onToggleFold: (String) -> Unit,
) {
    val colors = HalTheme.colors
    val pairing by machine.pairing.collectAsStateWithLifecycle()
    val connection by machine.connection.collectAsStateWithLifecycle()
    val projects by machine.projects.collectAsStateWithLifecycle()
    val threads by machine.threads.collectAsStateWithLifecycle()
    val pending by machine.pending.collectAsStateWithLifecycle()
    val rows = remember(projects, threads) { projects.associate { it.path to threadRows(it, threads) } }
    Column(Modifier.fillMaxSize().background(colors.appBg).statusBarsPadding()) {
        Column(Modifier.fillMaxWidth().padding(start = 16.dp, end = 12.dp, top = 14.dp, bottom = 12.dp)) {
            Text(
                pairing?.hostName ?: stringResource(R.string.app_name),
                style = MaterialTheme.typography.titleLarge,
                color = colors.text,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                Box(Modifier.size(7.dp).clip(CircleShape).background(connectionColor(connection)))
                Text(
                    connectionLine(connection),
                    style = MaterialTheme.typography.labelMedium,
                    color = if (connection is ConnectionState.Connected) colors.textFaint else colors.warning,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        HorizontalDivider(color = colors.border)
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
            projects.isEmpty() && connection !is ConnectionState.Connected -> Box(
                Modifier.fillMaxSize(),
                contentAlignment = Alignment.Center,
            ) { PulsingDot(size = 10.dp) }
            projects.isEmpty() -> EmptyState(stringResource(R.string.projects_empty))
            else -> LazyColumn(
                Modifier.fillMaxSize(),
                contentPadding = WindowInsets.navigationBars.asPaddingValues(),
            ) {
                item(key = "heading", contentType = "heading") {
                    Text(
                        stringResource(R.string.drawer_projects).uppercase(),
                        style = MaterialTheme.typography.labelSmall,
                        color = colors.textFaint,
                        modifier = Modifier.padding(start = 16.dp, top = 12.dp, bottom = 4.dp),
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
                            onToggle = {
                                onToggleFold(project.path)
                            },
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
                                    modifier = Modifier.padding(start = 52.dp, top = 2.dp, bottom = 8.dp),
                                )
                            }
                        }
                    }
                }
            }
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
            .padding(horizontal = 6.dp)
            .clip(RoundedCornerShape(8.dp))
            .clickable(onClickLabel = toggleLabel, onClick = onToggle)
            .heightIn(min = 44.dp)
            .padding(start = 10.dp, end = 0.dp, top = 4.dp, bottom = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        ProjectAvatar(project, size = 26.dp)
        // The name takes what it needs, its state and the fold arrow follow it,
        // and New thread stays at the end.
        Row(
            Modifier.weight(1f),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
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
                needsInput > 0 -> Box(Modifier.size(8.dp).clip(CircleShape).background(colors.warning))
                running > 0 -> PulsingDot(size = 7.dp)
                unseen > 0 -> Box(Modifier.size(8.dp).clip(CircleShape).background(colors.success))
            }
            Icon(
                Icons.Filled.KeyboardArrowDown,
                contentDescription = null,
                tint = colors.textFaint,
                modifier = Modifier.size(18.dp).rotate(if (open) 0f else -90f),
            )
        }
        IconButton(
            onClick = {
                HalHaptics.click(view)
                onNewThread()
            },
            modifier = Modifier.size(40.dp),
        ) {
            Icon(
                Icons.Filled.Add,
                contentDescription = stringResource(R.string.action_new_thread_in, project.name),
                tint = colors.textMuted,
                modifier = Modifier.size(20.dp),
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
            .padding(start = 6.dp, end = 8.dp, top = 1.dp, bottom = 1.dp)
            .clip(RoundedCornerShape(8.dp))
            .background(if (selected) colors.selection else Color.Transparent)
            .clickable(onClick = onClick)
            .heightIn(min = 44.dp)
            .padding(start = (40 + row.depth * 14).dp, end = 8.dp, top = 7.dp, bottom = 7.dp)
            .semantics { this.selected = selected },
        verticalAlignment = Alignment.CenterVertically,
    ) {
        ThreadStatusIcon(thread)
        Spacer(Modifier.width(8.dp))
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

private val RAIL_WIDTH = 72.dp
private val TILE = 48.dp
