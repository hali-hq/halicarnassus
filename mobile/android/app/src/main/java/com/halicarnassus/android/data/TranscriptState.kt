package com.halicarnassus.android.data

import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.halicarnassus.core.DetailPart
import com.halicarnassus.core.DetailState
import com.halicarnassus.core.DetailUpdate
import com.halicarnassus.core.ItemView
import com.halicarnassus.core.TranscriptPatch

/** Which detail of a transcript: an item's part. */
data class DetailKey(val item: Long, val part: DetailPart)

/** The latest state of a detail asked for, for the item's revision [rev]. */
data class Detail(val rev: Long, val state: DetailState)

/**
 * A tool box the thread screen shows whole, full screen: the [part] of
 * [item] under [heading] ("Input", "Output") and its [call], whether it
 * failed, the text the phone has ([inline]) and whether that was [cut] short.
 */
data class FullOutputRequest(
    val item: Long,
    val part: DetailPart,
    val heading: String,
    val call: String,
    val error: Boolean,
    val inline: String,
    val cut: Boolean,
    /** The tool's name, to read its input by ([com.halicarnassus.core.readToolInput]). */
    val tool: String = "",
)

/**
 * An open thread's transcript as Compose reads it. Patches from the core
 * replace only the items that changed, so a streaming reply recomposes one row.
 */
@Stable
class TranscriptState(val thread: String) {
    /** Oldest first; item `ix` is at `ix - earlier`. */
    val items = mutableStateListOf<ItemView>()

    /** Items before the first one here, still on the Mac. */
    var earlier by mutableLongStateOf(0L)
        private set
    var loaded by mutableStateOf(false)
        private set
    var loadingEarlier by mutableStateOf(false)
        private set
    var error by mutableStateOf<String?>(null)
        private set

    internal var viewers = 0

    /**
     * The whole of items that came cut short, while they're shown
     * ([requestDetail] to [releaseDetail]). Out of date ([DetailState.Outdated])
     * when the item changed, the connection was made again or the core let
     * the text go: ask again to load it as it is now.
     */
    val details = mutableStateMapOf<DetailKey, Detail>()

    /** The output the thread screen shows whole, if any: set by a row's "Show full output". */
    var fullOutput by mutableStateOf<FullOutputRequest?>(null)

    /** Whether the Mac sends those (never for an archived thread). */
    var supportsDetail by mutableStateOf(false)
        internal set

    /** Asks the core for a detail; set by the [Machine] that opened this. */
    internal var fetchDetail: ((item: Long, part: DetailPart) -> Unit)? = null

    /** The details shown: only their updates are kept. */
    private val wanted = HashSet<DetailKey>()

    /** Load the whole of [part] of [item] (again, after a failure or a change). */
    fun requestDetail(item: Long, part: DetailPart) {
        val fetch = fetchDetail ?: return
        wanted.add(DetailKey(item, part))
        fetch(item, part)
    }

    /** No longer shown: let its text go (the core keeps it a while, so showing it again is quick). */
    fun releaseDetail(item: Long, part: DetailPart) {
        val key = DetailKey(item, part)
        wanted.remove(key)
        details.remove(key)
    }

    /** Call on the main thread, after the patches of the same take. */
    internal fun apply(update: DetailUpdate) {
        val key = DetailKey(update.item, update.part)
        if (key in wanted) details[key] = Detail(update.rev, update.state)
    }

    /** Call on the main thread. */
    internal fun apply(patch: TranscriptPatch) {
        if (patch.reset) {
            items.clear()
            items.addAll(patch.items)
        } else {
            for (item in patch.items) {
                val at = (item.ix - patch.earlier).toInt()
                if (at < items.size) items[at] = item else items.add(item)
            }
            val keep = (patch.len - patch.earlier).toInt().coerceAtLeast(0)
            if (items.size > keep) items.removeRange(keep, items.size)
        }
        earlier = patch.earlier
        loaded = patch.loaded
        loadingEarlier = patch.loadingEarlier
        error = patch.error
    }
}
