package com.halicarnassus.android.data

import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.halicarnassus.core.ArchiveOutcome
import com.halicarnassus.core.ArchivedPage
import com.halicarnassus.core.ArchivedTranscript
import com.halicarnassus.core.ClientException
import com.halicarnassus.core.ItemView
import com.halicarnassus.core.ThreadInfo
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

/** The Mac's archive, as [Machine] offers it (and tests fake it). */
interface ArchiveApi {
    suspend fun archivedThreads(project: String?, query: String?, limit: UInt, offset: UInt): ArchivedPage
    suspend fun openArchived(thread: String, archiveGen: ULong, last: UInt): ArchivedTranscript
    suspend fun earlierArchived(thread: String, archiveGen: ULong, before: Long, count: UInt): ArchivedTranscript
    suspend fun archiveThread(thread: String, force: Boolean): ArchiveOutcome
    suspend fun unarchiveThread(thread: String, archiveGen: ULong)
    suspend fun deleteArchivedThread(thread: String, archiveGen: ULong)
}

/**
 * This phone archived [thread]: in the archive at [archiveGen], or dropped
 * (an untouched empty thread) when it's `null`, so there's nothing to undo.
 * [atMs]: when, on the uptime clock (`SystemClock.elapsedRealtime`).
 */
data class ArchivedNotice(val thread: String, val archiveGen: ULong?, val atMs: Long) {
    /** Still worth offering Undo for at [nowMs]: one left waiting (the hub was covered) goes stale. */
    fun fresh(nowMs: Long): Boolean = nowMs - atMs in 0..ARCHIVED_UNDO_FRESH_MS
}

/** How long after archiving the hub still offers Undo. */
const val ARCHIVED_UNDO_FRESH_MS = 15_000L

/** What asking to archive a thread came to. */
sealed interface ArchiveAttempt {
    /** In the archive at [archiveGen]: Undo restores it. */
    data class Archived(val archiveGen: ULong) : ArchiveAttempt

    /** An untouched empty thread the Mac dropped: no Undo. */
    data object Discarded : ArchiveAttempt

    /** It's running or waiting on the user: ask before stopping it. */
    data object Busy : ArchiveAttempt

    data class Failed(val message: String) : ArchiveAttempt
}

/**
 * Archive [thread]. Without [force], a busy thread comes back as
 * [ArchiveAttempt.Busy] (the Mac refused with [busyReason]) for the caller to
 * confirm and call again with it.
 */
suspend fun archiveOrAsk(api: ArchiveApi, thread: String, force: Boolean, busyReason: String): ArchiveAttempt =
    try {
        val outcome = api.archiveThread(thread, force)
        val gen = outcome.archiveGen
        if (outcome.archived && gen != null) ArchiveAttempt.Archived(gen) else ArchiveAttempt.Discarded
    } catch (e: ClientException) {
        if (!force && e is ClientException.Host && e.message == busyReason) {
            ArchiveAttempt.Busy
        } else {
            ArchiveAttempt.Failed(e.message.orEmpty())
        }
    }

/** One page of the archived list, and the most a refresh reads at once. */
const val ARCHIVED_PAGE = 50
const val ARCHIVED_MAX_PAGE = 200

/** How long the archived search waits after the last keystroke. */
const val ARCHIVED_SEARCH_DEBOUNCE_MS = 250L

/**
 * One project's archived threads, most recently archived first, matching
 * [query]. Each [load] supersedes the last: an answer to an older one (or to
 * a page asked for before it) is dropped, so a slow reply never shows
 * results for a query no longer typed. Main thread only.
 */
@Stable
class ArchivedList(
    private val api: ArchiveApi,
    private val project: String,
    private val scope: CoroutineScope,
) {
    var threads by mutableStateOf<List<ThreadInfo>>(emptyList())
        private set
    var hasMore by mutableStateOf(false)
        private set

    /** The first page for [query] is on its way (shown only before anything is). */
    var loading by mutableStateOf(false)
        private set
    var loadingMore by mutableStateOf(false)
        private set

    /** Why the last load failed, until the next one. */
    var error by mutableStateOf<String?>(null)
        private set

    /** The failed load was a next page (else the first page, or a refresh): what [retry] does again. */
    private var failedMore = false

    /** A page for [query] has arrived. */
    var loaded by mutableStateOf(false)
        private set

    /** What the list is (or is being) read for. */
    var query by mutableStateOf("")
        private set

    private var generation = 0L
    private var job: Job? = null

    /**
     * Read the first page for [query] again. The same query keeps what shows
     * until the answer comes, and reads as many as already show (a refresh);
     * another starts over.
     */
    fun load(query: String) {
        val q = query.trim()
        val same = q == this.query && loaded
        val limit = if (same) threads.size.coerceIn(ARCHIVED_PAGE, ARCHIVED_MAX_PAGE) else ARCHIVED_PAGE
        val gen = ++generation
        job?.cancel()
        this.query = q
        if (!same) {
            threads = emptyList()
            hasMore = false
            loaded = false
        }
        loading = true
        loadingMore = false
        error = null
        failedMore = false
        job = scope.launch {
            try {
                val page = api.archivedThreads(project, q.ifEmpty { null }, limit.toUInt(), 0u)
                if (gen != generation) return@launch
                threads = page.threads
                hasMore = page.hasMore
                loaded = true
            } catch (e: ClientException) {
                if (gen == generation) error = e.message.orEmpty()
            } finally {
                if (gen == generation) loading = false
            }
        }
    }

    /** Read the same query again (the archive changed). */
    fun refresh() = load(query)

    /** Do again what failed: the next page, or else the first page. */
    fun retry() = if (failedMore) loadMore() else refresh()

    /** The next page, when there is one and nothing else is being read. */
    fun loadMore() {
        if (!hasMore || loading || loadingMore || !loaded) return
        val gen = generation
        val offset = threads.size
        loadingMore = true
        error = null
        failedMore = false
        job = scope.launch {
            try {
                val page = api.archivedThreads(project, query.ifEmpty { null }, ARCHIVED_PAGE.toUInt(), offset.toUInt())
                if (gen != generation) return@launch
                val have = threads.mapTo(HashSet()) { it.id }
                threads = threads + page.threads.filter { it.id !in have }
                hasMore = page.hasMore
            } catch (e: ClientException) {
                if (gen == generation) {
                    error = e.message.orEmpty()
                    failedMore = true
                }
            } finally {
                if (gen == generation) loadingMore = false
            }
        }
    }

    /** Take a restored or deleted thread out at once, before the refresh. */
    fun remove(thread: String) {
        threads = threads.filterNot { it.id == thread }
    }
}

/**
 * An archived thread's transcript, read only: the last [ARCHIVED_PAGE] items,
 * then older ones as the user scrolls up. It never changes, so nothing
 * follows it. Main thread only.
 */
@Stable
class ArchivedPreview(
    private val api: ArchiveApi,
    val thread: String,
    val archiveGen: ULong,
    private val scope: CoroutineScope,
) {
    /** Oldest first. */
    val items = mutableStateListOf<ItemView>()

    /** Items before the first one here, still on the Mac. */
    var earlier by mutableLongStateOf(0L)
        private set
    var loaded by mutableStateOf(false)
        private set
    var loadingEarlier by mutableStateOf(false)
        private set

    /** It couldn't be opened (restored or deleted elsewhere, say). */
    var error by mutableStateOf<String?>(null)
        private set

    private var job: Job? = null

    fun open() {
        job?.cancel()
        error = null
        job = scope.launch {
            try {
                val part = api.openArchived(thread, archiveGen, ARCHIVED_PAGE.toUInt())
                items.clear()
                items.addAll(part.items)
                earlier = part.earlier
                loaded = true
            } catch (e: ClientException) {
                error = e.message.orEmpty()
            }
        }
    }

    /** Read the items before the first one here. */
    fun loadEarlier() {
        val first = items.firstOrNull() ?: return
        if (earlier <= 0 || loadingEarlier) return
        loadingEarlier = true
        scope.launch {
            try {
                val part = api.earlierArchived(thread, archiveGen, first.id, ARCHIVED_PAGE.toUInt())
                // Only what's older than what shows, should the Mac send more.
                val older = part.items.filter { it.id < first.id }
                items.addAll(0, older)
                earlier = if (older.isEmpty()) 0 else part.earlier
            } catch (_: ClientException) {
                // Left unread: scrolling back up to it tries again.
            } finally {
                loadingEarlier = false
            }
        }
    }

    /** Put it back among the project's threads. Null on success, else why not. */
    suspend fun restore(): String? = attempt { api.unarchiveThread(thread, archiveGen) }

    /** Delete it for good. Null on success, else why not. */
    suspend fun delete(): String? = attempt { api.deleteArchivedThread(thread, archiveGen) }

    private inline fun attempt(call: () -> Unit): String? =
        try {
            call()
            null
        } catch (e: ClientException) {
            e.message.orEmpty()
        }
}
