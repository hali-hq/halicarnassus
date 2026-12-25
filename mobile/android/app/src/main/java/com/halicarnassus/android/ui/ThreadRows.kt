package com.halicarnassus.android.ui

import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.ThreadInfo

/**
 * A project's threads ordered by recent activity (including subthread
 * activity), each child indented under its parent.
 *
 * [subthreads] is how many threads sit under this row in the tree; [hidden] is
 * how many of those are currently folded away (by this row's own fold or an
 * ancestor's). [subthreadsRollup] counts its live descendants, at every depth,
 * whether or not they're listed, for the mark an idle parent shows.
 */
data class ThreadRow(
    val thread: ThreadInfo,
    val depth: Int,
    val subthreads: Int = 0,
    val hidden: Int = 0,
    val subthreadsRollup: SubthreadCounts = SubthreadCounts(),
    /** It started some that are archived, and no fold hides their row. */
    val archived: Boolean = false,
) {
    /** Some of this row's subthreads are folded away. */
    val isFolded: Boolean get() = hidden > 0
}

fun threadRows(
    project: ProjectInfo,
    all: Map<String, ThreadInfo>,
    descendants: Map<String, List<ThreadInfo>> = childrenByParent(all.values),
): List<ThreadRow> {
    // Only what the Mac lists now (and their children): a summary left over
    // from before a reconnect, for a thread that's gone, doesn't show.
    val listed = project.threads.mapNotNull { all[it] }
    fun projectChildren(parentId: String): List<ThreadInfo>? =
        descendants[parentId]?.filter { it.project == project.path }?.takeIf { it.isNotEmpty() }
    val activityCache = HashMap<String, Long>(listed.size)
    val visiting = HashSet<String>()
    fun subtreeActivity(thread: ThreadInfo): Long {
        activityCache[thread.id]?.let { return it }
        if (!visiting.add(thread.id)) return thread.updatedAt
        var latest = thread.updatedAt
        projectChildren(thread.id)?.forEach { child ->
            val childLatest = subtreeActivity(child)
            if (childLatest > latest) latest = childLatest
        }
        visiting.remove(thread.id)
        activityCache[thread.id] = latest
        return latest
    }
    val byActivity = compareByDescending<ThreadInfo> { subtreeActivity(it) }
    val rows = ArrayList<ThreadRow>(listed.size)
    val seen = HashSet<String>()
    fun add(thread: ThreadInfo, depth: Int) {
        if (!seen.add(thread.id)) return
        val rollup = if (thread.id in descendants) descendantCounts(descendants, thread.id) else SubthreadCounts()
        rows += ThreadRow(thread, depth, subthreadsRollup = rollup)
        projectChildren(thread.id)?.sortedWith(byActivity)?.forEach { add(it, depth + 1) }
    }
    val ids = listed.map { it.id }.toSet()
    listed.filter { it.parent == null || it.parent !in ids }
        .sortedWith(byActivity)
        .forEach { add(it, 0) }
    // A listed child whose parent isn't listed, or a parent loop, still shows.
    listed.sortedWith(byActivity).forEach { add(it, 0) }
    return rows
}

/** Compute [threadRows] for every project in [projects] with a single [childrenByParent] pass. */
fun threadRowsByProject(
    projects: List<ProjectInfo>,
    all: Map<String, ThreadInfo>,
): Map<String, List<ThreadRow>> {
    val descendants = childrenByParent(all.values)
    return projects.associate { it.path to threadRows(it, all, descendants) }
}

/** Whether an idle thread still has running background subagents or shell commands. */
fun hasBackgroundWork(thread: ThreadInfo): Boolean =
    !thread.running && (thread.bgAgents > 0 || thread.bgCommands > 0)

/** Whether [thread] matches a search: its title, branch or model name, ignoring case. */
fun threadMatches(thread: ThreadInfo, query: String): Boolean {
    val q = query.trim()
    if (q.isEmpty()) return true
    return listOfNotNull(thread.title, thread.branch, thread.modelName).any { it.contains(q, ignoreCase = true) }
}

/**
 * [rows] (from [threadRows]) with subtrees collapsed by default unless their
 * parent's id is in [expanded], except for threads where [keep] holds and the
 * ancestors they're under.
 *
 * Each returned row records how many [ThreadRow.subthreads] sit under it and
 * how many of them are [ThreadRow.hidden] by its own fold or one above it. Both
 * take in the [archived] threads each row started (how many, by its id), which
 * have no row here.
 */
fun foldThreadRows(
    rows: List<ThreadRow>,
    expanded: Set<String>,
    archived: Map<String, Int> = emptyMap(),
    keep: (ThreadInfo) -> Boolean,
): List<ThreadRow> {
    val n = rows.size
    if (n == 0) return emptyList()
    // Where each row's subtree ends: at the next row no deeper than it.
    val ends = IntArray(n) { n }
    val open = ArrayList<Int>(n)
    for (i in 0 until n) {
        val depth = rows[i].depth
        while (open.isNotEmpty() && rows[open.last()].depth >= depth) {
            ends[open.removeAt(open.lastIndex)] = i
        }
        open.add(i)
    }
    // Prefix sum of kept rows: a subtree contains one when the count grows across it.
    val kept = IntArray(n + 1)
    for (i in 0 until n) {
        kept[i + 1] = kept[i] + if (keep(rows[i].thread)) 1 else 0
    }
    val show = BooleanArray(n) { true }
    // The fold that hid each row: always an ancestor of it.
    val hiddenBy = IntArray(n) { Int.MAX_VALUE }
    // The one that hides what's archived under each row, which is never kept
    // in sight: its own fold or the first above it.
    val archivedBy = IntArray(n) { Int.MAX_VALUE }
    for (i in 0 until n) {
        if (rows[i].thread.id in expanded) continue
        for (k in i until ends[i]) archivedBy[k] = minOf(archivedBy[k], i)
        if (show[i]) {
            for (k in i + 1 until ends[i]) {
                val shown = kept[ends[k]] > kept[k]
                if (!shown && show[k]) {
                    hiddenBy[k] = i
                }
                show[k] = shown
            }
        }
    }
    val out = ArrayList<ThreadRow>(n)
    val counts = IntArray(n) { archived[rows[it].thread.id] ?: 0 }
    for (i in 0 until n) {
        if (!show[i]) continue
        var subthreads = ends[i] - i - 1
        var hidden = 0
        for (k in i until ends[i]) {
            subthreads += counts[k]
            if (!show[k] && hiddenBy[k] <= i) hidden++
            if (archivedBy[k] <= i) hidden += counts[k]
        }
        val open = counts[i] > 0 && archivedBy[i] == Int.MAX_VALUE
        out.add(rows[i].copy(subthreads = subthreads, hidden = hidden, archived = open))
    }
    return out
}

/** A row of the hub's All list: a live thread, or where what's archived [Archived.under] one goes. */
sealed interface HubLine {
    data class Live(val row: ThreadRow) : HubLine
    data class Archived(val under: String, val depth: Int) : HubLine
}

/** [rows] with the place of each one's archived threads: after everything live that's nested under it. */
fun hubLines(rows: List<ThreadRow>): List<HubLine> {
    val out = ArrayList<HubLine>(rows.size)
    val open = ArrayDeque<ThreadRow>()
    fun closeTo(depth: Int) {
        while (open.isNotEmpty() && open.last().depth >= depth) {
            val above = open.removeLast()
            out += HubLine.Archived(above.thread.id, above.depth + 1)
        }
    }
    for (row in rows) {
        closeTo(row.depth)
        if (row.archived) open += row
        out += HubLine.Live(row)
    }
    closeTo(0)
    return out
}

/** Archived [threads], each conversation's top one first, with the others nested under it in the same order. */
fun archivedTree(threads: List<ThreadInfo>): List<ThreadRow> {
    val children = childrenByParent(threads)
    val rows = ArrayList<ThreadRow>(threads.size)
    val seen = HashSet<String>()
    fun add(thread: ThreadInfo, depth: Int) {
        if (!seen.add(thread.id)) return
        rows += ThreadRow(thread, depth)
        children[thread.id]?.forEach { add(it, depth + 1) }
    }
    threads.forEach { add(it, 0) }
    return rows
}

/**
 * Expand [id]'s subthreads, or collapse them again: expanding it also expands
 * any ancestors it's under, since a collapsed ancestor hides its subthreads as
 * well. Drops ids that are no longer in [threads] when [threads] is loaded.
 */
fun updateExpandedThreads(
    expanded: Set<String>,
    id: String,
    expand: Boolean,
    threads: Map<String, ThreadInfo>,
): Set<String> {
    val next = expanded.toMutableSet()
    if (expand) {
        var at: String? = id
        // Guard against parent cycles.
        repeat(threads.size + 1) {
            val cur = at ?: return@repeat
            next.add(cur)
            at = threads[cur]?.parent
        }
    } else {
        next.remove(id)
    }
    if (threads.isNotEmpty()) {
        next.retainAll(threads.keys)
    }
    return next
}

/**
 * The Project Hub's thread list: the Mac's order with children indented
 * under parents (collapsed by default unless in [expanded], keeping busy
 * threads visible) when nothing narrows or reorders it, else a flat list of
 * the threads matching [query] in [sort]'s order. [archived]: how many
 * archived threads each one started, by its id, for the folds' counts.
 */
fun hubThreadRows(
    project: ProjectInfo,
    all: Map<String, ThreadInfo>,
    query: String,
    sort: ThreadSort,
    expanded: Set<String> = emptySet(),
): List<ThreadRow> = hubThreadRows(threadRows(project, all), query, sort, expanded)

/** [hubThreadRows] over an already-computed [tree] (from [threadRows]). */
fun hubThreadRows(
    tree: List<ThreadRow>,
    query: String,
    sort: ThreadSort,
    expanded: Set<String> = emptySet(),
    archived: Map<String, Int> = emptyMap(),
): List<ThreadRow> {
    if (query.isBlank() && sort == ThreadSort.RECENT) {
        return foldThreadRows(tree, expanded, archived) { t ->
            t.needsInput || t.running
        }
    }
    val flat = tree.filter { threadMatches(it.thread, query) }
    val recent = compareByDescending<ThreadRow> { it.thread.updatedAt }
    // A thread's own wait or turn first, then one of its subthreads'.
    val sorted = when (sort) {
        ThreadSort.RECENT -> flat.sortedWith(recent)
        ThreadSort.NEEDS_INPUT -> flat.sortedWith(
            compareByDescending<ThreadRow> { it.thread.needsInput }
                .thenByDescending { it.subthreadsRollup.needsInput > 0 }
                .then(recent),
        )
        ThreadSort.RUNNING_FIRST -> flat.sortedWith(
            compareByDescending<ThreadRow> { it.thread.running }
                .thenByDescending { it.thread.needsInput }
                .thenByDescending { it.subthreadsRollup.working > 0 }
                .thenByDescending { it.subthreadsRollup.needsInput > 0 }
                .then(recent),
        )
        ThreadSort.NAME -> flat.sortedWith(
            compareBy<ThreadRow, String>(String.CASE_INSENSITIVE_ORDER) { it.thread.title.orEmpty() }.then(recent),
        )
    }
    return foldThreadRows(sorted.map { it.copy(depth = 0) }, expanded, archived) { true }
}

/** Derive the threads waiting on the user across [projects] from already-computed [rows], newest first. */
fun needsInputFromRows(
    projects: List<ProjectInfo>,
    rows: Map<String, List<ThreadRow>>,
): List<Pair<ThreadInfo, ProjectInfo>> =
    projects.flatMap { project ->
        rows[project.path].orEmpty()
            .asSequence()
            .filter { it.thread.needsInput }
            .map { it.thread to project }
    }
        .distinctBy { it.first.id }
        .sortedByDescending { it.first.updatedAt }

/** The threads waiting on the user across [projects], newest first, with each one's project. */
fun needsInputThreads(projects: List<ProjectInfo>, all: Map<String, ThreadInfo>): List<Pair<ThreadInfo, ProjectInfo>> =
    needsInputFromRows(projects, threadRowsByProject(projects, all))

/**
 * The listed project [thread] belongs to: its `project` when that's one of
 * [projects], else the project whose folder holds its `cwd` (the deepest, for
 * nested ones; a worktree under `.hal/worktrees` is inside its project).
 * `null` when it isn't known yet or matches none.
 */
fun resolveProjectForThread(thread: ThreadInfo?, projects: List<ProjectInfo>): String? {
    if (thread == null) return null
    return resolveProjectPath(thread.project, thread.cwd, projects)
}

/** Resolve the listed project path from a thread's `project` and `cwd` fields. */
fun resolveProjectPath(project: String?, cwd: String?, projects: List<ProjectInfo>): String? {
    if (project != null) {
        projects.firstOrNull { it.path == project }?.let { return it.path }
    }
    val trimmed = cwd?.trimEnd('/').orEmpty()
    if (trimmed.isEmpty()) return null
    return projects
        .filter { p -> val path = p.path.trimEnd('/'); path.isNotEmpty() && (trimmed == path || trimmed.startsWith("$path/")) }
        .maxByOrNull { it.path.length }
        ?.path
}

/**
 * The new-thread drafts the Threads tab lists above the threads (in Now and
 * All alike): those whose text matches [query], newest first.
 */
fun hubDraftRows(drafts: List<NewThreadDraft>, query: String): List<NewThreadDraft> {
    val q = query.trim()
    return drafts
        .filter { q.isEmpty() || draftMessage(it.text).text.contains(q, ignoreCase = true) }
        .sortedByDescending { it.updatedAt }
}

/** A draft's first non-blank line, trimmed, for a one-line preview. */
fun draftPreview(text: String): String =
    draftMessage(text).text.lineSequence().map { it.trim() }.firstOrNull { it.isNotEmpty() }.orEmpty()
