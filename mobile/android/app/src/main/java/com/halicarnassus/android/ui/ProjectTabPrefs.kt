package com.halicarnassus.android.ui

import android.content.Context
import androidx.core.content.edit
import com.halicarnassus.core.ThreadInfo
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map

/** The Project Hub's Threads tab's key; a project panel's is its `show` (`panel:<plugin>/<panel>`). */
const val THREADS_TAB = "threads"

/** The Projects screen's Projects tab's key; an app panel's is its `show`. */
const val PROJECTS_TAB = "projects"

/** How many slots the Project Hub's bottom bar has, `More` included when it shows. */
const val TAB_BAR_SLOTS = 4

/**
 * The project a computer opens on (#591): [last] (the one opened last) while it's
 * listed in [paths], or before the list has come; else the first listed.
 */
fun defaultProject(last: String?, paths: List<String>): String? =
    last?.takeIf { paths.isEmpty() || it in paths } ?: paths.firstOrNull()

/** The order the Project Hub's Threads tab lists a project's threads in. */
enum class ThreadSort(val key: String) {
    /** The Mac's order, children under their parents. */
    RECENT("recent"),
    NEEDS_INPUT("needs-input"),
    RUNNING_FIRST("running-first"),
    NAME("name"),
    ;

    companion object {
        fun of(key: String?): ThreadSort = entries.firstOrNull { it.key == key } ?: RECENT
    }
}

/**
 * The tabs to show, in the user's order: the saved ones that still exist, in
 * their saved order, then any new ones in [available]'s (the catalog's) order.
 */
internal fun resolveTabOrder(saved: List<String>, available: List<String>): List<String> {
    val there = available.toSet()
    val kept = saved.filter { it in there }.distinct()
    return kept + available.filter { it !in kept }
}

/** The bottom bar's tabs and the `More` sheet's: all of them when they fit, else three and the rest. */
internal data class TabSplit(val bar: List<String>, val overflow: List<String>)

internal fun splitTabs(order: List<String>, slots: Int = TAB_BAR_SLOTS): TabSplit =
    if (order.size <= slots) {
        TabSplit(order, emptyList())
    } else {
        TabSplit(order.take(slots - 1), order.drop(slots - 1))
    }

/** [order] with the tab at [index] moved [by] places (clamped to the ends). */
internal fun moveTab(order: List<String>, index: Int, by: Int): List<String> {
    if (index !in order.indices) return order
    val to = (index + by).coerceIn(0, order.lastIndex)
    if (to == index) return order
    return order.toMutableList().apply { add(to, removeAt(index)) }
}

/**
 * The Project Hub's remembered choices, across restarts: each project's tab
 * order (per Mac), the Threads tab's sort, and the project last opened on
 * each Mac.
 *
 * `load` and `save` are the storage (SharedPreferences in the app, a map in
 * tests); `save` with `null` removes the key.
 */
class ProjectTabPrefs(
    load: () -> Map<String, String>,
    private val save: (key: String, value: String?) -> Unit,
    private val saveBatch: (Map<String, String?>) -> Unit = { batch ->
        batch.forEach { (k, v) -> save(k, v) }
    },
) {
    private val _values = MutableStateFlow(load())

    /** Every saved value, to collect in Compose; read it with the functions below. */
    val values: StateFlow<Map<String, String>> = _values.asStateFlow()

    /** Narrow slice flow for [order] on [hostId] / [project]. */
    fun orderFlow(hostId: String, project: String): Flow<List<String>> =
        values.map { order(it, hostId, project) }.distinctUntilChanged()

    /** Narrow slice flow for [appOrder] on [hostId]. */
    fun appOrderFlow(hostId: String): Flow<List<String>> =
        values.map { appOrder(it, hostId) }.distinctUntilChanged()

    /** Narrow slice flow for [threadOrder] on [hostId] / [project]. */
    fun threadOrderFlow(hostId: String, project: String): Flow<List<String>> =
        values.map { threadOrder(it, hostId, project) }.distinctUntilChanged()

    /** Narrow slice flow for [view] on [hostId] / [project]. */
    fun viewFlow(hostId: String, project: String): Flow<ThreadsView> =
        values.map { view(it, hostId, project) }.distinctUntilChanged()

    /** Narrow slice flow for [sort]. */
    fun sortFlow(): Flow<ThreadSort> =
        values.map { sort(it) }.distinctUntilChanged()

    /** Narrow slice flow for [showWorkers]. */
    fun showWorkersFlow(): Flow<Boolean> =
        values.map { showWorkers(it) }.distinctUntilChanged()

    /** Narrow slice flow for [expandedThreads] on [hostId]. */
    fun expandedThreadsFlow(hostId: String): Flow<Set<String>> =
        values.map { expandedThreads(it, hostId) }.distinctUntilChanged()

    /** The saved tab order for [project] on [hostId] (empty: the default). */
    fun order(values: Map<String, String>, hostId: String, project: String): List<String> =
        values[orderKey(hostId, project)]?.split('\n')?.filter { it.isNotEmpty() }.orEmpty()

    /** Save [order] for [project]; the default order (or `null`) forgets it. */
    fun setOrder(hostId: String, project: String, order: List<String>?, default: List<String>) {
        put(orderKey(hostId, project), order?.takeIf { it != default }?.joinToString("\n"))
    }

    /** The saved bottom-bar tab order for the Projects screen on [hostId] (empty: the default). */
    fun appOrder(values: Map<String, String>, hostId: String): List<String> =
        values[appOrderKey(hostId)]?.split('\n')?.filter { it.isNotEmpty() }.orEmpty()

    /** Save [order] for the Projects screen on [hostId]; the default order (or `null`) forgets it. */
    fun setAppOrder(hostId: String, order: List<String>?, default: List<String>) {
        put(appOrderKey(hostId), order?.takeIf { it != default }?.joinToString("\n"))
    }

    /** The saved bottom-bar tab order for Thread Panels in [project] on [hostId] (empty: the default). */
    fun threadOrder(values: Map<String, String>, hostId: String, project: String): List<String> =
        values[threadOrderKey(hostId, project)]?.split('\n')?.filter { it.isNotEmpty() }.orEmpty()

    /** Save [order] for Thread Panels in [project] on [hostId]; the default order (or `null`) forgets it. */
    fun setThreadOrder(hostId: String, project: String, order: List<String>?, default: List<String>) {
        put(threadOrderKey(hostId, project), order?.takeIf { it != default }?.joinToString("\n"))
    }

    /** The Threads tab's view for [project] on [hostId] (Now unless picked). */
    fun view(values: Map<String, String>, hostId: String, project: String): ThreadsView =
        ThreadsView.of(values[viewKey(hostId, project)])

    fun setView(hostId: String, project: String, view: ThreadsView) =
        put(viewKey(hostId, project), view.key.takeIf { view != ThreadsView.NOW })

    fun sort(values: Map<String, String>): ThreadSort = ThreadSort.of(values[KEY_SORT])

    fun setSort(sort: ThreadSort) = put(KEY_SORT, sort.key.takeIf { sort != ThreadSort.RECENT })

    /** Whether the Now view lists background workers (on this phone; hidden unless picked). */
    fun showWorkers(values: Map<String, String>): Boolean = values[KEY_SHOW_WORKERS] == "1"

    fun setShowWorkers(show: Boolean) = put(KEY_SHOW_WORKERS, "1".takeIf { show })

    fun lastProject(hostId: String): String? = _values.value[lastKey(hostId)]

    fun setLastProject(hostId: String, project: String?) = put(lastKey(hostId), project)

    /** Thread ids whose subthreads are expanded on [hostId] (subthreads default to collapsed). */
    fun expandedThreads(values: Map<String, String>, hostId: String): Set<String> =
        values[expandedKey(hostId)]?.split('\n')?.filterTo(LinkedHashSet()) { it.isNotEmpty() }.orEmpty()

    /** Expand or collapse [threadId]'s subthreads on [hostId], pruning ids not in [threads]. */
    fun setThreadExpanded(
        hostId: String,
        threadId: String,
        expand: Boolean,
        threads: Map<String, ThreadInfo>,
    ) {
        val current = expandedThreads(_values.value, hostId)
        val next = updateExpandedThreads(current, threadId, expand, threads)
        put(expandedKey(hostId), next.takeIf { it.isNotEmpty() }?.joinToString("\n"))
    }

    /** Forget what's saved for Macs that are no longer paired. */
    fun retainHosts(hostIds: Set<String>) {
        val cur = _values.value
        val removed = cur.keys.filter { key -> hostOf(key)?.let { it !in hostIds } == true }
        if (removed.isEmpty()) return
        _values.value = cur - removed.toSet()
        saveBatch(removed.associateWith { null })
    }

    private fun put(key: String, value: String?) {
        val cur = _values.value
        if (cur[key] == value) return
        _values.value = if (value == null) cur - key else cur + (key to value)
        save(key, value)
    }

    companion object {
        private const val PREFS = "hal_project_tabs"
        private const val KEY_SORT = "thread_sort"
        private const val KEY_SHOW_WORKERS = "show_workers"
        private const val ORDER = "order:"
        private const val APP_ORDER = "app_order:"
        private const val THREAD_ORDER = "thread_order:"
        private const val LAST = "last:"
        private const val EXPANDED = "expanded:"
        private const val VIEW = "view:"
        private const val OLD_FOLDED = "folded:"

        private fun orderKey(hostId: String, project: String) = "$ORDER$hostId:$project"
        private fun appOrderKey(hostId: String) = "$APP_ORDER$hostId"
        private fun threadOrderKey(hostId: String, project: String) = "$THREAD_ORDER$hostId:$project"
        private fun lastKey(hostId: String) = "$LAST$hostId"
        private fun expandedKey(hostId: String) = "$EXPANDED$hostId"
        private fun viewKey(hostId: String, project: String) = "$VIEW$hostId:$project"

        /** The Mac a per-Mac key belongs to; `null` for an app-wide one. */
        private fun hostOf(key: String): String? = when {
            key.startsWith(ORDER) -> key.removePrefix(ORDER).substringBefore(':')
            key.startsWith(APP_ORDER) -> key.removePrefix(APP_ORDER)
            key.startsWith(THREAD_ORDER) -> key.removePrefix(THREAD_ORDER).substringBefore(':')
            key.startsWith(LAST) -> key.removePrefix(LAST)
            key.startsWith(EXPANDED) -> key.removePrefix(EXPANDED)
            key.startsWith(VIEW) -> key.removePrefix(VIEW).substringBefore(':')
            else -> null
        }

        /** Where the drawer kept folded projects before the Project Hub (no longer read). */
        private const val OLD_DRAWER_PREFS = "hal_drawer"
        private const val KEY_MIGRATED_DRAWER = "migrated_old_drawer"

        fun from(context: Context): ProjectTabPrefs {
            val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            if (!prefs.getBoolean(KEY_MIGRATED_DRAWER, false)) {
                context.deleteSharedPreferences(OLD_DRAWER_PREFS)
                prefs.edit { putBoolean(KEY_MIGRATED_DRAWER, true) }
            }
            val staleFolded = prefs.all.keys.filter { it.startsWith(OLD_FOLDED) }
            if (staleFolded.isNotEmpty()) {
                prefs.edit { staleFolded.forEach(::remove) }
            }
            return ProjectTabPrefs(
                load = { prefs.all.mapNotNull { (k, v) -> (v as? String)?.let { k to it } }.toMap() },
                save = { key, value ->
                    // Commit synchronously so tap choices survive an immediate swipe-away from Recents.
                    prefs.edit(commit = true) { if (value == null) remove(key) else putString(key, value) }
                },
                saveBatch = { batch ->
                    prefs.edit {
                        for ((key, value) in batch) {
                            if (value == null) remove(key) else putString(key, value)
                        }
                    }
                },
            )
        }
    }
}
