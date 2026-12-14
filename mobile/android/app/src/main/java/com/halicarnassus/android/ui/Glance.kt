package com.halicarnassus.android.ui

import android.view.HapticFeedbackConstants
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.outlined.CheckCircle
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.halicarnassus.android.HalApp
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Machine
import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.ThreadInfo
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.launch

/*
 * At a glance, as the Mac's ⌘J window has it: every active thread, grouped as
 * Now groups them (Needs you, Asked you, Working, Finished not seen), each
 * with one line on what it does or waits on and its time. The Projects
 * drawer lists the chosen computer's; [GlanceScreen] lists every computer's.
 * A tap opens the thread; a long press dismisses a question or marks a
 * finished thread seen.
 */

/** One computer's threads, for [glanceList]. */
data class GlanceSource(
    val hostId: String,
    /** What to call the computer. */
    val computer: String,
    val projects: List<ProjectInfo>,
    val threads: Map<String, ThreadInfo>,
)

/** A row of At a glance. */
@Immutable
data class GlanceItem(
    val hostId: String,
    val thread: ThreadInfo,
    /** Its project's path and name. */
    val projectPath: String,
    val projectName: String,
    /** Its computer's name, when the list has more than one computer. */
    val computer: String?,
    val subthreads: SubthreadCounts,
    /** Its live background workers, nested under it (only while they're shown). */
    val workers: List<ThreadInfo>,
)

/** At a glance's groups, in order, each with its rows, most recent first. */
@Immutable
data class GlanceList(val groups: List<Pair<NowGroup, List<GlanceItem>>>)

/**
 * The active threads of [sources]: each project's Now rows ([nowRows]) but
 * for Earlier today and older, merged across projects and computers.
 * [dismissed]: whether a thread's question on a computer was dismissed.
 */
fun glanceList(
    sources: List<GlanceSource>,
    dismissed: (hostId: String, thread: ThreadInfo) -> Boolean = { _, _ -> false },
    showWorkers: Boolean = false,
): GlanceList {
    val nameComputers = sources.size > 1
    val groups = HashMap<NowGroup, ArrayList<GlanceItem>>()
    for (source in sources) {
        val trees = threadRowsByProject(source.projects, source.threads)
        for (project in source.projects) {
            val tree = trees[project.path].orEmpty()
            // No day counts as today: nothing goes in Earlier today.
            val now = nowRows(tree, "", Long.MAX_VALUE, { dismissed(source.hostId, it) }, showWorkers)
            for ((group, rows) in now.groups) {
                if (group == NowGroup.TODAY) continue
                groups.getOrPut(group) { ArrayList() } += rows.map { row ->
                    GlanceItem(
                        hostId = source.hostId,
                        thread = row.thread,
                        projectPath = project.path,
                        projectName = project.name,
                        computer = source.computer.takeIf { nameComputers },
                        subthreads = row.subthreadsRollup,
                        workers = now.workers[row.thread.id].orEmpty(),
                    )
                }
            }
        }
    }
    return GlanceList(
        NowGroup.entries.mapNotNull { g ->
            groups[g]?.let { rows -> g to rows.sortedByDescending { it.thread.updatedAt } }
        },
    )
}

/** What a row says when its thread has no line (an older Mac, or nothing yet). */
internal fun glanceFallback(group: NowGroup, thread: ThreadInfo): Int = when (group) {
    NowGroup.NEEDS_YOU -> if (thread.pendingQuestion) R.string.glance_line_question else R.string.glance_line_permission
    NowGroup.ASKED -> R.string.glance_line_asked
    NowGroup.WORKING -> R.string.glance_line_working
    else -> R.string.glance_line_finished
}

/** The time a row shows at [nowMs]: its running turn's time, else how long ago it changed. */
internal fun glanceTime(thread: ThreadInfo, nowMs: Long): String {
    val nowS = nowMs / 1000
    val since = thread.turnStartedAt?.let { it / 1000 } ?: thread.updatedAt
    return shortAge(since, nowS) ?: shortRelativeTime(thread.updatedAt)
}

/** The wall clock, again each minute while [ticking]: running times and ages stay current. */
@Composable
internal fun rememberMinuteClock(ticking: Boolean): Long {
    val ticks = remember(ticking) {
        if (!ticking) {
            flowOf(System.currentTimeMillis())
        } else {
            flow {
                while (true) {
                    emit(System.currentTimeMillis())
                    delay(60_000)
                }
            }
        }
    }
    val now by ticks.collectAsStateWhileVisible(System.currentTimeMillis())
    return now
}

/** The At a glance list of [sources], kept up as their threads and dismissals change. */
@Composable
internal fun rememberGlanceList(machines: List<Machine>): GlanceList {
    val app = LocalContext.current.applicationContext as HalApp
    val tabPrefs = app.projectTabPrefs
    val dismissedQuestions = app.dismissedQuestions
    val showWorkers by remember(tabPrefs) { tabPrefs.showWorkersFlow() }
        .collectAsStateWhileVisible(initialValue = remember(tabPrefs) { tabPrefs.showWorkers(tabPrefs.values.value) })
    val sources: Flow<List<GlanceSource>> = remember(machines) {
        val each = machines.map { m ->
            combine(m.pairing, m.projects, m.threads) { pairing, projects, threads ->
                GlanceSource(m.hostId, pairing?.hostName.orEmpty(), projects, threads)
            }
        }
        if (each.isEmpty()) flowOf(emptyList()) else combine(each) { it.toList() }
    }
    val initial = remember(machines) {
        machines.map { m -> GlanceSource(m.hostId, m.pairing.value?.hostName.orEmpty(), m.projects.value, m.threads.value) }
    }
    val current by sources.collectAsStateWhileVisible(initial)
    val keys by dismissedQuestions.keys.collectAsStateWithLifecycle()
    return remember(current, keys, showWorkers) {
        glanceList(current, { host, t -> DismissedQuestions.isDismissed(keys, host, t) }, showWorkers)
    }
}

/** What a long press on a row can do, if anything. */
private enum class GlanceAction { DISMISS, MARK_SEEN }

private fun glanceAction(group: NowGroup): GlanceAction? = when (group) {
    NowGroup.ASKED -> GlanceAction.DISMISS
    NowGroup.FINISHED -> GlanceAction.MARK_SEEN
    else -> null
}

/**
 * The rows of [list]: each group under its heading, a coordinator's live
 * workers nested under it. [onOpen] opens a thread; [onLongPress] offers a
 * row's action (only Asked you and Finished rows have one).
 */
internal fun LazyListScope.glanceItems(
    list: GlanceList,
    nowMs: Long,
    onOpen: (GlanceItem) -> Unit,
    onLongPress: (GlanceItem, NowGroup) -> Unit,
    onOpenWorker: (GlanceItem, ThreadInfo) -> Unit,
) {
    for ((group, rows) in list.groups) {
        item(key = "glance:${group.name}", contentType = "glance-heading") { NowHeading(group, rows.size) }
        for (item in rows) {
            item(key = "glance:${item.hostId}:${item.thread.id}", contentType = "glance-row") {
                GlanceRow(
                    item,
                    group,
                    nowMs,
                    onLongPress = glanceAction(group)?.let { { onLongPress(item, group) } },
                ) { onOpen(item) }
                if (item.workers.isEmpty()) HorizontalDivider(color = HalTheme.colors.border)
            }
            items(item.workers, key = { "glance-worker:${item.hostId}:${it.id}" }, contentType = { "now-worker" }) { w ->
                NowWorkerRow(thread = w, selected = false, onLongPress = null) { onOpenWorker(item, w) }
                if (w === item.workers.last()) {
                    Spacer(Modifier.size(4.dp))
                    HorizontalDivider(color = HalTheme.colors.border)
                }
            }
        }
    }
}

/** A row: its mark, title, place, line and time. */
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun GlanceRow(item: GlanceItem, group: NowGroup, nowMs: Long, onLongPress: (() -> Unit)?, onClick: () -> Unit) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val thread = item.thread
    val actionsLabel = stringResource(R.string.action_open_thread_actions)
    val place = listOfNotNull(item.computer, item.projectName, thread.branch?.takeIf { it.isNotBlank() }).joinToString(" · ")
    val line = thread.statusLine?.takeIf { it.isNotBlank() } ?: stringResource(glanceFallback(group, thread))
    Row(
        Modifier
            .fillMaxWidth()
            .background(if (group == NowGroup.NEEDS_YOU) colors.warningSoft else Color.Transparent)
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
            .heightIn(min = 64.dp)
            .padding(start = 16.dp, end = 16.dp, top = 10.dp, bottom = 10.dp),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Box(Modifier.padding(top = 2.dp)) { GlanceMark(item, group, 18.dp) }
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(
                    thread.title ?: stringResource(R.string.untitled_thread),
                    style = MaterialTheme.typography.bodyLarge,
                    fontWeight = FontWeight.SemiBold,
                    color = colors.text,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                Text(
                    glanceTime(thread, nowMs),
                    style = MaterialTheme.typography.labelMedium,
                    color = colors.textFaint,
                    maxLines = 1,
                )
            }
            Text(
                place,
                style = MaterialTheme.typography.labelMedium,
                color = colors.textFaint,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                line,
                style = MaterialTheme.typography.bodyMedium,
                color = if (group == NowGroup.NEEDS_YOU) colors.warning else colors.textMuted,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

/** A row's mark: what waits, the question, working, or finished. */
@Composable
private fun GlanceMark(item: GlanceItem, group: NowGroup, size: Dp) {
    val colors = HalTheme.colors
    when (group) {
        NowGroup.ASKED -> AskedMark(size = size)
        NowGroup.WORKING -> Box(Modifier.size(size), contentAlignment = Alignment.Center) {
            if (item.thread.running || item.subthreads.working == 0) {
                DottedCircleIcon(color = colors.info, size = 14.dp, contentDescription = stringResource(R.string.cd_working))
            } else {
                NestedRingIcon(color = colors.info, size = 14.dp)
            }
        }
        NowGroup.FINISHED -> Box(Modifier.size(size), contentAlignment = Alignment.Center) {
            Icon(Icons.Outlined.CheckCircle, stringResource(R.string.cd_unseen), tint = colors.success, modifier = Modifier.size(14.dp))
        }
        else -> ThreadStatusIcon(item.thread, size = size, subthreads = item.subthreads)
    }
}

/**
 * The sheet a long press opens: Dismiss question (Asked you) or Mark seen
 * (Finished). [onDone] closes it.
 */
@Composable
internal fun GlanceActionsSheet(item: GlanceItem, group: NowGroup, machine: Machine?, onDone: () -> Unit) {
    val store = (LocalContext.current.applicationContext as HalApp).dismissedQuestions
    val action = glanceAction(group) ?: return
    HalSheet(onDone, pinned = { SheetHeading(item.thread.title ?: stringResource(R.string.untitled_thread)) }) {
        when (action) {
            GlanceAction.DISMISS -> SheetRow(
                title = stringResource(R.string.action_dismiss_question),
                selected = false,
                icon = { tint -> Icon(Icons.Outlined.Close, null, tint = tint, modifier = Modifier.size(18.dp)) },
                onClick = {
                    onDone()
                    store.dismiss(item.hostId, item.thread)
                },
            )
            GlanceAction.MARK_SEEN -> SheetRow(
                title = stringResource(R.string.action_mark_seen),
                selected = false,
                icon = { tint -> Icon(Icons.Outlined.CheckCircle, null, tint = tint, modifier = Modifier.size(18.dp)) },
                onClick = {
                    onDone()
                    machine?.markSeen(item.thread.id)
                },
            )
        }
    }
}

/** "2 need you · 1 working": how many rows each group has. */
@Composable
internal fun glanceCounts(list: GlanceList): String = list.groups.map { (group, rows) ->
    val n = rows.size
    when (group) {
        NowGroup.NEEDS_YOU -> pluralStringResource(R.plurals.glance_count_needs_you, n, n)
        NowGroup.ASKED -> pluralStringResource(R.plurals.glance_count_asked, n, n)
        NowGroup.WORKING -> pluralStringResource(R.plurals.glance_count_working, n, n)
        else -> pluralStringResource(R.plurals.glance_count_finished, n, n)
    }
}.joinToString(" · ")

/**
 * At a glance over every paired computer: a full screen opened from the
 * Projects drawer's header. [onOpenThread] opens a thread over its project.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun GlanceScreen(
    machines: List<Machine>,
    onBack: () -> Unit,
    onOpenThread: (OpenThread, project: String) -> Unit,
) {
    val colors = HalTheme.colors
    val list = rememberGlanceList(machines)
    val nowMs = rememberMinuteClock(list.groups.isNotEmpty())
    var actionsFor by remember { mutableStateOf<Pair<GlanceItem, NowGroup>?>(null) }
    // What a computer reports (a Mark seen it refused, say): the Projects
    // drawer that shows them otherwise is under this screen.
    val snackbar = remember { SnackbarHostState() }
    LaunchedEffect(machines) {
        machines.forEach { m -> launch { m.notices.collect { snackbar.showSnackbar(it) } } }
    }
    val navBottom = WindowInsets.navigationBars.asPaddingValues().calculateBottomPadding()
    Box(Modifier.fillMaxSize().halCanvasBackground(colors)) {
        Scaffold(
            containerColor = Color.Transparent,
            contentColor = colors.text,
            snackbarHost = { HalSnackbarHost(snackbar, Modifier.fillMaxWidth().navigationBarsPadding()) },
            topBar = {
                Column {
                    TopAppBar(
                        colors = halTopAppBarColors(),
                        title = {
                            Column {
                                Text(
                                    stringResource(R.string.glance_title),
                                    style = MaterialTheme.typography.titleLarge,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                if (list.groups.isNotEmpty()) {
                                    Text(
                                        glanceCounts(list),
                                        style = MaterialTheme.typography.labelMedium,
                                        color = colors.textFaint,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                            }
                        },
                        navigationIcon = {
                            IconButton(onClick = onBack) {
                                Icon(Icons.AutoMirrored.Filled.ArrowBack, stringResource(R.string.action_back))
                            }
                        },
                    )
                    HorizontalDivider(color = colors.border)
                }
            },
        ) { padding ->
            if (list.groups.isEmpty()) {
                EmptyState(stringResource(R.string.glance_empty), Modifier.padding(padding))
            } else {
                LazyColumn(
                    Modifier.fillMaxSize().padding(padding),
                    contentPadding = PaddingValues(bottom = navBottom + 12.dp),
                ) {
                    glanceItems(
                        list,
                        nowMs,
                        onOpen = { onOpenThread(OpenThread(it.hostId, it.thread.id), it.projectPath) },
                        onLongPress = { item, group -> actionsFor = item to group },
                        onOpenWorker = { item, w -> onOpenThread(OpenThread(item.hostId, w.id), item.projectPath) },
                    )
                }
            }
        }
    }
    actionsFor?.let { (item, group) ->
        GlanceActionsSheet(item, group, machines.firstOrNull { it.hostId == item.hostId }) { actionsFor = null }
    }
}
