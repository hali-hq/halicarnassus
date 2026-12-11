package com.halicarnassus.android.data

import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.halicarnassus.android.ui.itemGroupKind
import com.halicarnassus.android.ui.itemImages
import com.halicarnassus.core.DetailPart
import com.halicarnassus.core.DetailState
import com.halicarnassus.core.DetailUpdate
import com.halicarnassus.core.ItemBody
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
 * Per-item Compose state holder so streaming text deltas invalidate only the
 * single `LazyColumn` row bound to this slot instead of every visible row.
 */
@Stable
class ItemSlot(initial: ItemView) {
    var item: ItemView by mutableStateOf(initial)
        internal set
}

/**
 * An open thread's transcript as Compose reads it. Patches from the core
 * update per-item [ItemSlot]s in place so a streaming reply recomposes one row
 * without invalidating other rows or recomputing tool-group structure.
 */
@Stable
class TranscriptState(val thread: String) {
    /** Oldest first; item `ix` is at `ix - earlier`. Mutated only on structural changes. */
    val slots = mutableStateListOf<ItemSlot>()

    /** Plain backing list kept in sync on the main thread for non-reactive reads. */
    private val rawItems = ArrayList<ItemView>()

    /**
     * Incremented only when row grouping, item ids, body variants, images, or item count
     * change. Pure streaming text/thinking deltas leave this unchanged.
     */
    var structureVersion by mutableIntStateOf(0)
        private set

    /** Index of the last [ItemBody.TurnEnd] in [slots], or `-1` when none. */
    var lastTurnEndIndex by mutableIntStateOf(-1)
        private set

    /** `(id, hasQuestions)` of the newest item, for auto-follow without reading streaming text. */
    var latestQuestionKey by mutableStateOf<Pair<Long, Boolean>?>(null)
        private set

    /** Items before the first one here, still on the Mac. */
    var earlier by mutableLongStateOf(0L)
        private set
    var loaded by mutableStateOf(false)
        private set
    var loadingEarlier by mutableStateOf(false)
        private set
    var error by mutableStateOf<String?>(null)
        private set

    /** Point-in-time copy of all items (does not subscribe to individual [ItemSlot]s). */
    fun itemsSnapshot(): List<ItemView> = rawItems.toList()

    /** Non-reactive read of the item at [index] (for keys/contentTypes keyed on [structureVersion]). */
    fun itemAt(index: Int): ItemView = rawItems[index]

    /** Non-reactive predicate scan over loaded items without allocating a copy. */
    internal fun noneItem(predicate: (ItemView) -> Boolean): Boolean = rawItems.none(predicate)

    /** Number of items currently loaded. */
    val itemCount: Int get() = slots.size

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
            rawItems.clear()
            rawItems.addAll(patch.items)
            slots.clear()
            patch.items.forEach { slots.add(ItemSlot(it)) }
            lastTurnEndIndex = rawItems.indexOfLast { it.body is ItemBody.TurnEnd }
            structureVersion++
        } else {
            var structuralChange = false
            var turnEndChanged = false
            for (item in patch.items) {
                val at = (item.ix - patch.earlier).toInt()
                if (at in 0 until slots.size) {
                    val old = rawItems[at]
                    rawItems[at] = item
                    slots[at].item = item
                    if (isStructuralItemChange(old, item)) structuralChange = true
                    if ((old.body is ItemBody.TurnEnd) != (item.body is ItemBody.TurnEnd)) {
                        turnEndChanged = true
                    }
                } else {
                    rawItems.add(item)
                    slots.add(ItemSlot(item))
                    structuralChange = true
                    if (item.body is ItemBody.TurnEnd) lastTurnEndIndex = rawItems.lastIndex
                }
            }
            val keep = (patch.len - patch.earlier).toInt().coerceAtLeast(0)
            if (slots.size > keep) {
                rawItems.subList(keep, rawItems.size).clear()
                slots.removeRange(keep, slots.size)
                structuralChange = true
                if (lastTurnEndIndex >= keep) turnEndChanged = true
            }
            if (turnEndChanged) {
                lastTurnEndIndex = rawItems.indexOfLast { it.body is ItemBody.TurnEnd }
            }
            if (structuralChange) {
                structureVersion++
            }
        }
        latestQuestionKey = rawItems.lastOrNull()?.let {
            it.id to ((it.body as? ItemBody.Tool)?.tool?.questions?.isNotEmpty() == true)
        }
        earlier = patch.earlier
        loaded = patch.loaded
        loadingEarlier = patch.loadingEarlier
        error = patch.error
    }
}

private fun isStructuralItemChange(old: ItemView, next: ItemView): Boolean {
    if (old.id != next.id) return true
    if (old.body::class != next.body::class) return true
    if (itemGroupKind(old) != itemGroupKind(next)) return true
    if (itemImages(old) != itemImages(next)) return true
    return false
}
