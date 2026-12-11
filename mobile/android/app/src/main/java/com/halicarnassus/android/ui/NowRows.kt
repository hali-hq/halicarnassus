package com.halicarnassus.android.ui

import android.content.Context
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.platform.LocalContext
import androidx.core.content.edit
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.halicarnassus.android.HalApp
import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.ThreadInfo
import java.time.Instant
import java.time.ZoneId
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/** Which of a project's threads the Threads tab lists. */
enum class ThreadsView(val key: String) {
    /** What needs a look, grouped as the Mac's sidebar Now tab groups it. */
    NOW("now"),
    ALL("all"),
    ARCHIVED("archived"),
    ;

    companion object {
        fun of(key: String?): ThreadsView = entries.firstOrNull { it.key == key } ?: NOW
    }
}

/**
 * Its last turn ended on a question ([ThreadInfo.asked]) that the user hasn't
 * dismissed on this phone ([dismissed]), and no turn runs.
 */
fun isAsked(thread: ThreadInfo, dismissed: (ThreadInfo) -> Boolean): Boolean =
    thread.asked != null && !thread.running && !dismissed(thread)

/** The Now view's groups, in the order they show (and win: a thread goes in the first that fits). */
enum class NowGroup { NEEDS_YOU, ASKED, WORKING, FINISHED, TODAY }

/**
 * The Now view: each non-empty group's rows, most recent first, and how many
 * threads are older. [workers] are the live (working or waiting) background
 * workers of each coordinator in Working, by its id, most recent first: they
 * show one level under it, as the Mac's sidebar shows them.
 */
data class NowList(
    val groups: List<Pair<NowGroup, List<ThreadRow>>>,
    val older: Int,
    val workers: Map<String, List<ThreadInfo>> = emptyMap(),
)

/**
 * [project]'s threads matching [query], grouped for the Now view as the Mac's
 * sidebar groups them: waiting on the user, then asked a question (even with
 * background work), working (a turn or background work, or a background
 * worker under it working), finished and not seen, and touched since [today]
 * (Unix seconds). The rest only count as [NowList.older].
 *
 * A background subthread gets no row of its own unless it waits on the user:
 * it rolls up into the nearest thread above it that isn't one (its coordinator).
 * With [showWorkers] off, no worker shows at all, nested or on its own, but for
 * one that waits on the user; its coordinator still counts as working.
 */
fun nowRows(
    project: ProjectInfo,
    all: Map<String, ThreadInfo>,
    query: String,
    today: Long,
    dismissed: (ThreadInfo) -> Boolean = { false },
    showWorkers: Boolean = true,
): NowList = nowRows(threadRows(project, all), query, today, dismissed, showWorkers)

/** [nowRows] over an already-computed [tree] (from [threadRows]). */
fun nowRows(
    tree: List<ThreadRow>,
    query: String,
    today: Long,
    dismissed: (ThreadInfo) -> Boolean = { false },
    showWorkers: Boolean = true,
): NowList {
    val byId = tree.associateBy { it.thread.id }
    fun rollsUpTo(thread: ThreadInfo): String? {
        if (!thread.background) return null
        var parent = parentThreadId(thread) ?: return null
        var reached: String? = null
        // Bounded, in case the parents ever loop.
        repeat(byId.size) {
            val up = byId[parent]?.thread ?: return reached
            reached = up.id
            parent = (if (up.background) parentThreadId(up) else null) ?: return up.id
        }
        return null
    }
    val rolled = HashSet<String>()
    val workersRun = HashSet<String>()
    val live = HashMap<String, ArrayList<ThreadInfo>>()
    for (row in tree) {
        val t = row.thread
        val to = rollsUpTo(t) ?: continue
        if (!t.needsInput) rolled += t.id
        val works = t.running || hasBackgroundWork(t)
        if (works) workersRun += to
        // A waiting one keeps its own row in Needs you too. Unlike the Mac, an idle
        // worker with background work is nested too, on purpose: it still works.
        if ((works || t.needsInput) && threadMatches(t, query)) live.getOrPut(to) { ArrayList() } += t
    }
    val groups = NowGroup.entries.associateWith { ArrayList<ThreadRow>() }
    var older = 0
    for (row in tree) {
        val t = row.thread
        if (t.id in rolled || !threadMatches(t, query)) continue
        if (!showWorkers && t.background && parentThreadId(t) != null && !t.needsInput) continue
        val group = when {
            t.needsInput -> NowGroup.NEEDS_YOU
            isAsked(t, dismissed) -> NowGroup.ASKED
            t.running || hasBackgroundWork(t) || t.id in workersRun -> NowGroup.WORKING
            // A background worker's result goes to its coordinator, not the user.
            t.unseen && !(t.background && parentThreadId(t) != null) -> NowGroup.FINISHED
            t.updatedAt >= today -> NowGroup.TODAY
            else -> null
        }
        if (group == null) older++ else groups.getValue(group) += row.copy(depth = 0)
    }
    return NowList(
        groups = NowGroup.entries.mapNotNull { g ->
            groups.getValue(g).takeIf { it.isNotEmpty() }?.let { rows -> g to rows.sortedByDescending { it.thread.updatedAt } }
        },
        older = older,
        workers = if (!showWorkers) emptyMap() else groups.getValue(NowGroup.WORKING).mapNotNull { row ->
            live[row.thread.id]?.let { w -> row.thread.id to w.sortedByDescending { it.updatedAt } }
        }.toMap(),
    )
}

/** Whether a thread's current question on [hostId] was dismissed on this phone, as dismissals change. */
@Composable
fun rememberIsDismissed(hostId: String): (ThreadInfo) -> Boolean {
    val keys by (LocalContext.current.applicationContext as HalApp).dismissedQuestions.keys.collectAsStateWithLifecycle()
    return remember(keys, hostId) { { t -> DismissedQuestions.isDismissed(keys, hostId, t) } }
}

/**
 * The question row of a thread's actions sheet: dismiss the question [thread]
 * asked, or bring back a dismissed one. `null` when it asked none or a turn runs.
 * [onDone] closes the sheet.
 */
@Composable
fun rememberQuestionAction(hostId: String, thread: ThreadInfo?, onDone: () -> Unit): QuestionAction? {
    val store = (LocalContext.current.applicationContext as HalApp).dismissedQuestions
    val isDismissed = rememberIsDismissed(hostId)
    val t = thread?.takeIf { it.asked != null && !it.running } ?: return null
    val dismissed = isDismissed(t)
    return QuestionAction(dismissed) {
        onDone()
        if (dismissed) store.restore(hostId, t.id) else store.dismiss(hostId, t)
    }
}

/** When the local day that [nowMs] is in began, in Unix seconds. */
fun startOfToday(nowMs: Long = System.currentTimeMillis(), zone: ZoneId = ZoneId.systemDefault()): Long =
    Instant.ofEpochMilli(nowMs).atZone(zone).toLocalDate().atStartOfDay(zone).toEpochSecond()

/**
 * Questions the user dismissed on this phone, kept across restarts. Each is
 * one question of one thread on one Mac, so a new question shows again.
 * Forgotten once the Mac no longer lists the thread ([forgetThreads]) or is
 * unpaired ([retainHosts]).
 *
 * `load` and `save` are the storage (SharedPreferences in the app, a set in tests).
 */
class DismissedQuestions(load: () -> Set<String>, private val save: (Set<String>) -> Unit) {
    private val _keys = MutableStateFlow(load())

    /** Every dismissal, to collect in Compose; test one with [isDismissed]. */
    val keys: StateFlow<Set<String>> = _keys.asStateFlow()

    /** Dismiss the question [thread] asked last. */
    fun dismiss(hostId: String, thread: ThreadInfo) {
        val asked = thread.asked ?: return
        put(_keys.value + key(hostId, thread.id, asked))
    }

    /** Show [thread]'s question again. */
    fun restore(hostId: String, threadId: String) {
        val prefix = key(hostId, threadId, "")
        put(_keys.value.filterTo(HashSet()) { !it.startsWith(prefix) })
    }

    /** [hostId] no longer lists [threadIds] (it's connected and said so). */
    fun forgetThreads(hostId: String, threadIds: Collection<String>) {
        val prefixes = threadIds.map { key(hostId, it, "") }
        put(_keys.value.filterTo(HashSet()) { k -> prefixes.none { k.startsWith(it) } })
    }

    /** Forget the dismissals of Macs that are no longer paired. */
    fun retainHosts(hostIds: Set<String>) {
        put(_keys.value.filterTo(HashSet()) { it.substringBefore(SEP) in hostIds })
    }

    private fun put(next: Set<String>) {
        if (next == _keys.value) return
        _keys.value = next
        save(next)
    }

    companion object {
        private const val PREFS = "hal_dismissed_questions"
        private const val KEY = "keys"
        private const val SEP = '\n'

        private fun key(hostId: String, threadId: String, item: Any) = "$hostId$SEP$threadId$SEP$item"

        /** Whether [thread]'s current question on [hostId] is among [keys]. */
        fun isDismissed(keys: Set<String>, hostId: String, thread: ThreadInfo): Boolean =
            thread.asked?.let { key(hostId, thread.id, it) in keys } == true

        fun from(context: Context): DismissedQuestions {
            val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            return DismissedQuestions(
                load = { prefs.getStringSet(KEY, null)?.toSet().orEmpty() },
                save = { next -> prefs.edit { putStringSet(KEY, next) } },
            )
        }
    }
}
