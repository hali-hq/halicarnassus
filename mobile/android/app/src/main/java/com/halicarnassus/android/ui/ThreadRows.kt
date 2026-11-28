package com.halicarnassus.android.ui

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
