package com.halicarnassus.android.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.outlined.LinkOff
import androidx.compose.material.icons.outlined.Palette
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.FloatingActionButtonDefaults
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Hub
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.ThreadInfo

/** A project's threads in the user's order, each child under its parent. */
data class ThreadRow(val thread: ThreadInfo, val depth: Int)

fun threadRows(project: ProjectInfo, all: Map<String, ThreadInfo>): List<ThreadRow> {
    // Only what the Mac lists now (and their children): a summary left over
    // from before a reconnect, for a thread that's gone, doesn't show.
    val listed = project.threads.mapNotNull { all[it] }
    val children = all.values.filter { it.parent != null && it.project == project.path }
        .sortedByDescending { it.updatedAt }
        .groupBy { it.parent }
    val rows = ArrayList<ThreadRow>(listed.size)
    val seen = HashSet<String>()
    fun add(thread: ThreadInfo, depth: Int) {
        if (!seen.add(thread.id)) return
        rows += ThreadRow(thread, depth)
        children[thread.id]?.forEach { add(it, depth + 1) }
    }
    val ids = listed.map { it.id }.toSet()
    listed.filter { it.parent == null || it.parent !in ids }.forEach { add(it, 0) }
    // A listed child whose parent isn't listed, or a parent loop, still shows.
    listed.forEach { add(it, 0) }
    return rows
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ProjectsScreen(
    hub: Hub,
    onOpenProject: (String) -> Unit,
    onOpenAppearance: () -> Unit,
) {
    val colors = HalTheme.colors
    val projects by hub.projects.collectAsStateWithLifecycle()
    val threads by hub.threads.collectAsStateWithLifecycle()
    val connection by hub.connection.collectAsStateWithLifecycle()
    val pairing by hub.pairing.collectAsStateWithLifecycle()
    var menu by remember { mutableStateOf(false) }
    var confirmUnpair by rememberSaveable { mutableStateOf(false) }
    val scroll = TopAppBarDefaults.enterAlwaysScrollBehavior()
    Box(Modifier.fillMaxSize().halCanvasBackground(colors)) {
        Scaffold(
            modifier = Modifier.nestedScroll(scroll.nestedScrollConnection),
            containerColor = Color.Transparent,
            contentColor = colors.text,
            topBar = {
                Column {
                    TopAppBar(
                        colors = halTopAppBarColors(),
                        title = {
                            Column {
                                Text(
                                    pairing?.hostName ?: stringResource(R.string.app_name),
                                    style = MaterialTheme.typography.titleLarge,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                Text(
                                    connectionLine(connection),
                                    style = MaterialTheme.typography.labelMedium,
                                    color = if (connection is ConnectionState.Connected) colors.textFaint else colors.warning,
                                )
                            }
                        },
                        actions = {
                            IconButton(onClick = { menu = true }) {
                                Icon(Icons.Filled.MoreVert, stringResource(R.string.action_more))
                            }
                            DropdownMenu(
                                expanded = menu,
                                onDismissRequest = { menu = false },
                                containerColor = colors.menuBg,
                                shape = RoundedCornerShape(10.dp),
                                border = BorderStroke(1.dp, colors.borderStrong),
                            ) {
                                DropdownMenuItem(
                                    leadingIcon = {
                                        Icon(
                                            Icons.Outlined.Palette,
                                            contentDescription = null,
                                            modifier = Modifier.size(18.dp),
                                            tint = colors.textMuted,
                                        )
                                    },
                                    text = { Text(stringResource(R.string.action_appearance), color = colors.text) },
                                    onClick = {
                                        menu = false
                                        onOpenAppearance()
                                    },
                                )
                                DropdownMenuItem(
                                    leadingIcon = {
                                        Icon(
                                            Icons.Outlined.LinkOff,
                                            contentDescription = null,
                                            modifier = Modifier.size(18.dp),
                                            tint = colors.danger,
                                        )
                                    },
                                    text = { Text(stringResource(R.string.action_unpair), color = colors.danger) },
                                    onClick = {
                                        menu = false
                                        confirmUnpair = true
                                    },
                                )
                            }
                        },
                        scrollBehavior = scroll,
                    )
                    HorizontalDivider(color = colors.border)
                }
            },
        ) { padding ->
            Column(Modifier.fillMaxSize().padding(padding)) {
                ConnectionBanner(hub)
                when {
                    projects.isEmpty() && connection !is ConnectionState.Connected -> Loading()
                    projects.isEmpty() -> EmptyState(stringResource(R.string.projects_empty))
                    else -> LazyColumn(Modifier.fillMaxSize()) {
                        items(projects, key = { it.path }) { project ->
                            ProjectRow(project, threads) { onOpenProject(project.path) }
                            HorizontalDivider(
                                color = colors.border.copy(alpha = colors.border.alpha * 0.6f),
                                modifier = Modifier.padding(start = 64.dp),
                            )
                        }
                    }
                }
            }
        }
    }
    if (confirmUnpair) {
        AlertDialog(
            onDismissRequest = { confirmUnpair = false },
            containerColor = colors.menuBg,
            titleContentColor = colors.text,
            textContentColor = colors.textMuted,
            shape = RoundedCornerShape(12.dp),
            title = { Text(stringResource(R.string.unpair_title)) },
            text = { Text(stringResource(R.string.unpair_body, pairing?.hostName ?: "")) },
            confirmButton = {
                TextButton(onClick = {
                    confirmUnpair = false
                    hub.unpair()
                }) { Text(stringResource(R.string.action_unpair), color = colors.danger) }
            },
            dismissButton = {
                TextButton(onClick = { confirmUnpair = false }) {
                    Text(stringResource(R.string.action_cancel), color = colors.textMuted)
                }
            },
        )
    }
}

@Composable
private fun Loading() {
    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
        PulsingDot(size = 10.dp)
    }
}

@Composable
private fun ProjectRow(project: ProjectInfo, threads: Map<String, ThreadInfo>, onClick: () -> Unit) {
    val colors = HalTheme.colors
    val mine = remember(project, threads) { threadRows(project, threads).map { it.thread } }
    val running = mine.count { it.running }
    val needInput = mine.count { it.needsInput }
    val unseen = mine.count { it.unseen }
    val count = pluralStringResource(R.plurals.thread_count, mine.size, mine.size)
    val summary = if (running > 0) pluralStringResource(R.plurals.project_running, running, count, running) else count
    Row(
        Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick)
            .heightIn(min = 58.dp)
            .padding(horizontal = 16.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        ProjectAvatar(project, size = 36.dp)
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(
                project.name,
                style = MaterialTheme.typography.titleSmall,
                color = colors.text,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                summary,
                style = MaterialTheme.typography.bodySmall,
                color = colors.textMuted,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        when {
            needInput > 0 -> HalPill(
                text = pluralStringResource(R.plurals.need_input_badge, needInput, needInput),
                fg = colors.warning,
                bg = colors.warningSoft,
            )
            unseen > 0 -> HalPill(
                text = "$unseen",
                fg = colors.success,
                bg = colors.success.copy(alpha = 0.16f),
            )
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ThreadsScreen(
    hub: Hub,
    projectPath: String,
    onBack: () -> Unit,
    onOpenThread: (String) -> Unit,
    onNewThread: () -> Unit,
) {
    val colors = HalTheme.colors
    val projects by hub.projects.collectAsStateWithLifecycle()
    val threads by hub.threads.collectAsStateWithLifecycle()
    val project = projects.firstOrNull { it.path == projectPath }
    val rows = remember(project, threads) { project?.let { threadRows(it, threads) }.orEmpty() }
    // Messages and new threads in this project still on their way, from any screen.
    val allPending by hub.pending.collectAsStateWithLifecycle()
    val pending = allPending.filter {
        it.project == projectPath || threads[it.thread]?.project == projectPath
    }
    val snackbar = remember { SnackbarHostState() }
    LaunchedEffect(hub) { hub.notices.collect { snackbar.showSnackbar(it) } }
    val listState = rememberLazyListState()
    val expanded by remember { derivedStateOf { listState.firstVisibleItemIndex == 0 } }
    val scroll = TopAppBarDefaults.enterAlwaysScrollBehavior()
    Box(Modifier.fillMaxSize().halCanvasBackground(colors)) {
        Scaffold(
            modifier = Modifier.nestedScroll(scroll.nestedScrollConnection),
            containerColor = Color.Transparent,
            contentColor = colors.text,
            topBar = {
                Column {
                    TopAppBar(
                        colors = halTopAppBarColors(),
                        title = {
                            Column {
                                Text(
                                    project?.name ?: projectPath.substringAfterLast('/'),
                                    style = MaterialTheme.typography.titleLarge,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                Text(
                                    projectPath,
                                    style = MaterialTheme.typography.labelMedium,
                                    color = colors.textFaint,
                                    maxLines = 1,
                                    overflow = TextOverflow.StartEllipsis,
                                )
                            }
                        },
                        navigationIcon = {
                            IconButton(onClick = onBack) {
                                Icon(Icons.AutoMirrored.Filled.ArrowBack, stringResource(R.string.action_back))
                            }
                        },
                        scrollBehavior = scroll,
                    )
                    HorizontalDivider(color = colors.border)
                }
            },
            snackbarHost = { SnackbarHost(snackbar) },
            floatingActionButton = {
                val label = stringResource(R.string.action_new_thread)
                ExtendedFloatingActionButton(
                    onClick = onNewThread,
                    expanded = expanded,
                    shape = RoundedCornerShape(16.dp),
                    containerColor = colors.accent,
                    contentColor = colors.appBg,
                    elevation = FloatingActionButtonDefaults.elevation(defaultElevation = 2.dp),
                    icon = { Icon(Icons.Filled.Add, null) },
                    text = { Text(label) },
                    // Its label isn't in the accessibility tree otherwise (nor when collapsed).
                    modifier = Modifier.semantics { contentDescription = label },
                )
            },
        ) { padding ->
            Column(Modifier.fillMaxSize().padding(padding)) {
                ConnectionBanner(hub)
                if (pending.isNotEmpty()) {
                    Column(Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) {
                        Text(
                            stringResource(R.string.pending_heading),
                            style = MaterialTheme.typography.labelLarge,
                            color = colors.accent,
                        )
                        pending.forEach { item ->
                            val text = if (item.thread == null) {
                                stringResource(R.string.pending_new_thread, item.text)
                            } else {
                                val title = threads[item.thread]?.title ?: stringResource(R.string.untitled_thread)
                                stringResource(R.string.pending_in_thread, title, item.text)
                            }
                            PendingRow(text, onCancel = { hub.cancel(item) })
                        }
                    }
                    HorizontalDivider(color = colors.border)
                }
                if (rows.isEmpty()) {
                    EmptyState(stringResource(R.string.threads_empty), body = stringResource(R.string.threads_empty_body))
                } else {
                    LazyColumn(state = listState, modifier = Modifier.fillMaxSize()) {
                        items(rows, key = { it.thread.id }) { row ->
                            ThreadListRow(row) { onOpenThread(row.thread.id) }
                            HorizontalDivider(
                                color = colors.border.copy(alpha = colors.border.alpha * 0.55f),
                                modifier = Modifier.padding(start = (46 + row.depth * 18).dp),
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun ThreadListRow(row: ThreadRow, onClick: () -> Unit) {
    val colors = HalTheme.colors
    val thread = row.thread
    Row(
        Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick)
            .heightIn(min = 52.dp)
            .padding(horizontal = 16.dp, vertical = 9.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (row.depth > 0) Spacer(Modifier.width((row.depth * 18).dp))
        ThreadStatusIcon(thread)
        Spacer(Modifier.width(10.dp))
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(
                thread.title ?: stringResource(R.string.untitled_thread),
                style = MaterialTheme.typography.titleSmall,
                color = colors.text,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                thread.branch?.let { branch ->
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
                val statusColor = when {
                    thread.needsInput -> colors.warning
                    thread.running -> colors.accent
                    else -> colors.textFaint
                }
                Text(
                    when {
                        thread.needsInput -> stringResource(R.string.thread_needs_input)
                        thread.running -> stringResource(R.string.thread_running)
                        else -> relativeTime(thread.updatedAt)
                    },
                    style = MaterialTheme.typography.bodySmall,
                    color = statusColor,
                    maxLines = 1,
                )
            }
        }
    }
}
