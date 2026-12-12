package com.halicarnassus.android.ui

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material.icons.outlined.Search
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.halicarnassus.android.R
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay

internal sealed interface Mention {
    val title: String

    data class Thread(val id: String, override val title: String, val project: String) : Mention
    data class Issue(
        val repo: String, val number: Int, override val title: String, val closed: Boolean, val url: String,
    ) : Mention
}

internal data class MentionIssues(
    val rows: List<Mention.Issue> = emptyList(),
    val message: String? = null,
    val retryable: Boolean = false,
)

@Composable
internal fun Mention.detail(): String = when (this) {
    is Mention.Thread -> stringResource(R.string.mention_thread, project, id.take(8))
    is Mention.Issue -> stringResource(
        if (closed) R.string.mention_issue_closed else R.string.mention_issue_open, repo, number,
    )
}

private enum class Filter(val label: Int) {
    All(R.string.hub_threads_all), Threads(R.string.hub_tab_threads), Issues(R.string.mention_issues),
}

internal suspend fun searchIssues(
    query: String,
    failure: String,
    search: suspend (String) -> MentionIssues,
): MentionIssues = try {
    search(query)
} catch (e: CancellationException) {
    throw e
} catch (_: Exception) {
    MentionIssues(message = failure, retryable = true)
}

// The caller supplies this computer's threads, most recent first.
internal fun List<Mention.Thread>.matching(project: String?, query: String) =
    filter { it.title.contains(query, ignoreCase = true) }.sortedByDescending { it.project == project }

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun MentionPicker(
    threads: List<Mention.Thread>,
    project: String?,
    search: suspend (String) -> MentionIssues,
    onPick: (Mention) -> Unit,
    onDismiss: () -> Unit,
) {
    val colors = HalTheme.colors
    var text by remember { mutableStateOf("") }
    var filter by remember { mutableStateOf(Filter.All) }
    val query = text.trim()
    val focus = remember { FocusRequester() }
    val list = rememberLazyListState()
    val matches = remember(threads, project, query) { threads.matching(project, query) }
    val failure = stringResource(R.string.mention_failure)
    var retry by remember { mutableIntStateOf(0) }
    var issues by remember(query, retry) { mutableStateOf<MentionIssues?>(null) }
    LaunchedEffect(filter, query) { list.scrollToItem(0) }
    LaunchedEffect(query, retry, filter == Filter.Threads) {
        if (filter == Filter.Threads || issues != null) return@LaunchedEffect
        if (query.isNotEmpty()) delay(350)
        issues = searchIssues(query, failure, search)
    }

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberBottomSheetState(
            initialValue = SheetValue.Hidden, enabledValues = setOf(SheetValue.Hidden, SheetValue.Expanded),
        ),
        containerColor = colors.menuBg,
        contentColor = colors.text,
        shape = HalTheme.shapes.sheetTop,
        dragHandle = { BottomSheetDefaults.DragHandle(color = colors.borderStrong) },
    ) {
        LaunchedEffect(Unit) { focus.requestFocus() }
        OutlinedTextField(
            value = text, onValueChange = { text = it }, singleLine = true,
            modifier = Modifier.padding(horizontal = 16.dp).fillMaxWidth().focusRequester(focus),
            leadingIcon = { Icon(Icons.Outlined.Search, null) },
            trailingIcon = {
                val clear = text.isNotEmpty()
                IconButton(onClick = { if (clear) text = "" else onDismiss() }) {
                    Icon(Icons.Outlined.Close, stringResource(if (clear) R.string.hub_clear_search else R.string.action_dismiss))
                }
            },
            label = { Text(stringResource(R.string.mention_search)) },
            shape = HalTheme.shapes.control,
        )
        PrimaryTabRow(selectedTabIndex = filter.ordinal, containerColor = colors.menuBg) {
            Filter.entries.forEach { tab ->
                Tab(selected = filter == tab, onClick = { filter = tab }, modifier = Modifier.heightIn(min = 48.dp)) {
                    Text(stringResource(tab.label), style = MaterialTheme.typography.labelMedium)
                }
            }
        }
        val result = issues
        LazyColumn(Modifier.fillMaxWidth().weight(1f), state = list) {
            if (filter != Filter.Issues) {
                if (matches.isEmpty()) item { Status(stringResource(R.string.mention_no_threads)) }
                items(if (filter == Filter.All) matches.take(3) else matches) { ResultRow(it, onPick) }
            }
            if (filter != Filter.Threads) {
                when {
                    result == null -> item { Status(stringResource(R.string.mention_loading)) }
                    result.message != null -> item {
                        Status(result.message) {
                            if (result.retryable) {
                                TextButton(onClick = { retry++ }) { Text(stringResource(R.string.action_retry)) }
                            }
                        }
                    }
                    result.rows.isEmpty() -> item { Status(stringResource(R.string.mention_no_issues)) }
                    else -> items(result.rows) { ResultRow(it, onPick) }
                }
            }
            if (filter == Filter.All) items(matches.drop(3)) { ResultRow(it, onPick) }
        }
    }
}

@Composable
private fun Status(message: String, action: @Composable () -> Unit = {}) {
    Row(Modifier.padding(16.dp), verticalAlignment = Alignment.CenterVertically) {
        Text(message, Modifier.weight(1f), color = HalTheme.colors.textMuted)
        action()
    }
}

@Composable
private fun ResultRow(row: Mention, onPick: (Mention) -> Unit) {
    Column(Modifier.fillMaxWidth().clickable { onPick(row) }.padding(horizontal = 20.dp, vertical = 10.dp)) {
        Text(row.title, maxLines = 2, overflow = TextOverflow.Ellipsis)
        Text(row.detail(), style = MaterialTheme.typography.bodySmall, color = HalTheme.colors.textMuted)
    }
}
