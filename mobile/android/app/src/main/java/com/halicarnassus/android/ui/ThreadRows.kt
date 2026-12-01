package com.halicarnassus.android.ui

import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.ThreadInfo

/**
 * A project's threads ordered by recent activity (including subthread
 * activity), each child indented under its parent.
 */
data class ThreadRow(val thread: ThreadInfo, val depth: Int)

fun threadRows(project: ProjectInfo, all: Map<String, ThreadInfo>): List<ThreadRow> {
    // Only what the Mac lists now (and their children): a summary left over
    // from before a reconnect, for a thread that's gone, doesn't show.
    val listed = project.threads.mapNotNull { all[it] }
    val children = all.values.filter { it.parent != null && it.project == project.path }
        .groupBy { it.parent }
    val activityCache = HashMap<String, Long>(listed.size)
    val visiting = HashSet<String>()
    fun subtreeActivity(thread: ThreadInfo): Long {
        activityCache[thread.id]?.let { return it }
        if (!visiting.add(thread.id)) return thread.updatedAt
        var latest = thread.updatedAt
        children[thread.id]?.forEach { child ->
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
        rows += ThreadRow(thread, depth)
        children[thread.id]?.sortedWith(byActivity)?.forEach { add(it, depth + 1) }
    }
    val ids = listed.map { it.id }.toSet()
    listed.filter { it.parent == null || it.parent !in ids }
        .sortedWith(byActivity)
        .forEach { add(it, 0) }
    // A listed child whose parent isn't listed, or a parent loop, still shows.
    listed.sortedWith(byActivity).forEach { add(it, 0) }
    return rows
}

/** A thread worth a look: waiting on the user, running, or with news they haven't seen. */
fun isActiveThread(thread: ThreadInfo): Boolean = thread.needsInput || thread.running || thread.unseen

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
 * The Project Hub's thread list: the Mac's order with children indented
 * under parents when nothing narrows or reorders it, else a flat list of the
 * threads matching [query] (and only active ones with [activeOnly]) in
 * [sort]'s order.
 */
fun hubThreadRows(
    project: ProjectInfo,
    all: Map<String, ThreadInfo>,
    query: String,
    sort: ThreadSort,
    activeOnly: Boolean,
): List<ThreadRow> {
    val tree = threadRows(project, all)
    if (query.isBlank() && !activeOnly && sort == ThreadSort.RECENT) return tree
    val flat = tree.map { it.thread }
        .filter { threadMatches(it, query) && (!activeOnly || isActiveThread(it)) }
    val recent = compareByDescending<ThreadInfo> { it.updatedAt }
    val sorted = when (sort) {
        ThreadSort.RECENT -> flat.sortedWith(recent)
        ThreadSort.NEEDS_INPUT -> flat.sortedWith(compareByDescending<ThreadInfo> { it.needsInput }.then(recent))
        ThreadSort.RUNNING_FIRST -> flat.sortedWith(
            compareByDescending<ThreadInfo> { it.running }.thenByDescending { it.needsInput }.then(recent),
        )
        ThreadSort.NAME -> flat.sortedWith(
            compareBy<ThreadInfo, String>(String.CASE_INSENSITIVE_ORDER) { it.title.orEmpty() }.then(recent),
        )
    }
    return sorted.map { ThreadRow(it, 0) }
}

/** The threads waiting on the user across [projects], newest first, with each one's project. */
fun needsInputThreads(projects: List<ProjectInfo>, all: Map<String, ThreadInfo>): List<Pair<ThreadInfo, ProjectInfo>> =
    projects.flatMap { project -> threadRows(project, all).map { it.thread to project } }
        .filter { it.first.needsInput }
        .distinctBy { it.first.id }
        .sortedByDescending { it.first.updatedAt }

/**
 * The listed project [thread] belongs to: its `project` when that's one of
 * [projects], else the project whose folder holds its `cwd` (the deepest, for
 * nested ones; a worktree under `.hal/worktrees` is inside its project).
 * `null` when it isn't known yet or matches none.
 */
fun resolveProjectForThread(thread: ThreadInfo?, projects: List<ProjectInfo>): String? {
    if (thread == null) return null
    projects.firstOrNull { it.path == thread.project }?.let { return it.path }
    val cwd = thread.cwd.trimEnd('/')
    if (cwd.isEmpty()) return null
    return projects
        .filter { p -> val path = p.path.trimEnd('/'); path.isNotEmpty() && (cwd == path || cwd.startsWith("$path/")) }
        .maxByOrNull { it.path.length }
        ?.path
}

/**
 * The new-thread drafts the Threads tab lists above the threads: none while
 * filtering to active threads (a draft isn't running), else those whose text
 * matches [query], newest first.
 */
fun hubDraftRows(drafts: List<NewThreadDraft>, query: String, activeOnly: Boolean): List<NewThreadDraft> {
    if (activeOnly) return emptyList()
    val q = query.trim()
    return drafts
        .filter { q.isEmpty() || it.text.contains(q, ignoreCase = true) }
        .sortedByDescending { it.updatedAt }
}

/** A draft's first non-blank line, trimmed, for a one-line preview. */
fun draftPreview(text: String): String =
    text.lineSequence().map { it.trim() }.firstOrNull { it.isNotEmpty() }.orEmpty()
