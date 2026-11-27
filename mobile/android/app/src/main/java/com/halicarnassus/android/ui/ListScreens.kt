package com.halicarnassus.android.ui

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.outlined.AccountTree
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Badge
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.derivedStateOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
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
fun ProjectsScreen(hub: Hub, onOpenProject: (String) -> Unit) {
    val projects by hub.projects.collectAsStateWithLifecycle()
    val threads by hub.threads.collectAsStateWithLifecycle()
    val connection by hub.connection.collectAsStateWithLifecycle()
    val pairing by hub.pairing.collectAsStateWithLifecycle()
    var menu by remember { mutableStateOf(false) }
    var confirmUnpair by rememberSaveable { mutableStateOf(false) }
    val scroll = TopAppBarDefaults.enterAlwaysScrollBehavior()
    Scaffold(
        modifier = Modifier.nestedScroll(scroll.nestedScrollConnection),
        topBar = {
            TopAppBar(
                title = {
                    Column {
                        Text(pairing?.hostName ?: stringResource(R.string.app_name), maxLines = 1, overflow = TextOverflow.Ellipsis)
                        Text(
                            connectionLine(connection),
                            style = MaterialTheme.typography.labelMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                },
                actions = {
                    IconButton(onClick = { menu = true }) {
                        Icon(Icons.Filled.MoreVert, stringResource(R.string.action_more))
                    }
                    DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                        DropdownMenuItem(
                            text = { Text(stringResource(R.string.action_unpair)) },
                            onClick = {
                                menu = false
                                confirmUnpair = true
                            },
                        )
                    }
                },
                scrollBehavior = scroll,
            )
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
                    }
                }
            }
        }
    }
    if (confirmUnpair) {
        AlertDialog(
            onDismissRequest = { confirmUnpair = false },
            title = { Text(stringResource(R.string.unpair_title)) },
            text = { Text(stringResource(R.string.unpair_body, pairing?.hostName ?: "")) },
            confirmButton = {
                TextButton(onClick = {
                    confirmUnpair = false
                    hub.unpair()
                }) { Text(stringResource(R.string.action_unpair)) }
            },
            dismissButton = {
                TextButton(onClick = { confirmUnpair = false }) { Text(stringResource(R.string.action_cancel)) }
            },
        )
    }
}

@Composable
private fun Loading() {
    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) { CircularProgressIndicator() }
}

@Composable
private fun ProjectRow(project: ProjectInfo, threads: Map<String, ThreadInfo>, onClick: () -> Unit) {
    val mine = remember(project, threads) { threadRows(project, threads).map { it.thread } }
    val running = mine.count { it.running }
    val needInput = mine.count { it.needsInput }
    val unseen = mine.count { it.unseen }
    val count = pluralStringResource(R.plurals.thread_count, mine.size, mine.size)
    val summary = if (running > 0) pluralStringResource(R.plurals.project_running, running, count, running) else count
    ListItem(
        supportingContent = { Text(summary) },
        leadingContent = { ProjectAvatar(project) },
        trailingContent = {
            when {
                needInput > 0 -> Badge(containerColor = MaterialTheme.colorScheme.error) {
                    Text(pluralStringResource(R.plurals.need_input_badge, needInput, needInput))
                }
                unseen > 0 -> Badge(containerColor = MaterialTheme.colorScheme.primary) { Text("$unseen") }
            }
        },
        modifier = Modifier.clickable(onClick = onClick),
    ) { Text(project.name) }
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
    Scaffold(
        modifier = Modifier.nestedScroll(scroll.nestedScrollConnection),
        topBar = {
            TopAppBar(
                title = {
                    Column {
                        Text(project?.name ?: projectPath.substringAfterLast('/'))
                        Text(
                            projectPath,
                            style = MaterialTheme.typography.labelMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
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
        },
        snackbarHost = { SnackbarHost(snackbar) },
        floatingActionButton = {
            val label = stringResource(R.string.action_new_thread)
            ExtendedFloatingActionButton(
                onClick = onNewThread,
                expanded = expanded,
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
                        color = MaterialTheme.colorScheme.primary,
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
            }
            if (rows.isEmpty()) {
                EmptyState(stringResource(R.string.threads_empty), body = stringResource(R.string.threads_empty_body))
            } else {
                LazyColumn(state = listState, modifier = Modifier.fillMaxSize()) {
                    items(rows, key = { it.thread.id }) { row ->
                        ThreadListRow(row) { onOpenThread(row.thread.id) }
                    }
                }
            }
        }
    }
}

@Composable
private fun ThreadListRow(row: ThreadRow, onClick: () -> Unit) {
    val thread = row.thread
    ListItem(
        supportingContent = {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                thread.branch?.let { branch ->
                    Icon(Icons.Outlined.AccountTree, null, Modifier.size(14.dp))
                    Text(branch, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f, fill = false))
                    Text("·")
                }
                Text(
                    when {
                        thread.needsInput -> stringResource(R.string.thread_needs_input)
                        thread.running -> stringResource(R.string.thread_running)
                        else -> relativeTime(thread.updatedAt)
                    },
                    color = if (thread.needsInput) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                )
            }
        },
        leadingContent = {
            Row {
                if (row.depth > 0) Spacer(Modifier.width((row.depth * 20).dp))
                ThreadStatusIcon(thread)
            }
        },
        modifier = Modifier.clickable(onClick = onClick),
    ) {
        Text(
            thread.title ?: stringResource(R.string.untitled_thread),
            maxLines = 2,
            overflow = TextOverflow.Ellipsis,
        )
    }
}
