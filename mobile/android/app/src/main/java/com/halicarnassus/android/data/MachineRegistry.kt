package com.halicarnassus.android.data

/**
 * The paired Macs in the order they were paired, and the one chosen: the
 * [Hub]'s bookkeeping, apart from Android so it can be tested.
 */
class MachineRegistry<T>(private val idOf: (T) -> String) {
    var items: List<T> = emptyList()
        private set

    /** The chosen Mac's id; null only when there are none. */
    var active: String? = null
        private set

    operator fun get(id: String): T? = items.firstOrNull { idOf(it) == id }

    /**
     * Add `item` (last) or, for a Mac already here, put it in the old one's
     * place, and choose it. Returns the one it replaced, if it's another.
     */
    fun put(item: T): T? {
        val id = idOf(item)
        val at = items.indexOfFirst { idOf(it) == id }
        val old = if (at >= 0) items[at] else null
        items = if (at >= 0) items.toMutableList().also { it[at] = item } else items + item
        active = id
        return old?.takeIf { it !== item }
    }

    /** Choose `id`, if it's here. */
    fun select(id: String): Boolean {
        if (get(id) == null) return false
        active = id
        return true
    }

    /**
     * Remove `id`. If it was the chosen one, the next one along is chosen
     * (else the one before it; none when it was the last). Returns it.
     */
    fun remove(id: String): T? {
        val at = items.indexOfFirst { idOf(it) == id }
        if (at < 0) return null
        val old = items[at]
        items = items.toMutableList().also { it.removeAt(at) }
        if (active == id) active = items.getOrNull(at)?.let(idOf) ?: items.lastOrNull()?.let(idOf)
        return old
    }

    /** Start over with `all`, choosing `chosen` if it's among them (else the first). */
    fun reset(all: List<T>, chosen: String?) {
        items = all.distinctBy(idOf)
        active = chosen?.takeIf { get(it) != null } ?: items.firstOrNull()?.let(idOf)
    }
}
