package com.halicarnassus.android.data

import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.halicarnassus.core.ItemView
import com.halicarnassus.core.TranscriptPatch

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
