package com.halicarnassus.android.ui

import android.content.Context
import androidx.core.content.edit
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * Remembers which projects the user folded in the drawer, keyed by `"hostId:path"`,
 * across app restarts, Mac switches and configuration changes. Projects start open
 * until folded.
 *
 * `read` and `write` are the storage (SharedPreferences in the app, a set in tests).
 */
class DrawerPrefs(
    read: () -> Set<String>,
    private val write: (Set<String>) -> Unit,
) {
    private val _folded = MutableStateFlow(read())
    val folded: StateFlow<Set<String>> = _folded.asStateFlow()

    fun toggle(hostId: String, projectPath: String) {
        val key = key(hostId, projectPath)
        val cur = _folded.value
        val next = if (key in cur) cur - key else cur + key
        _folded.value = next
        write(next)
    }

    /** Drop folded entries for Macs that are no longer paired. */
    fun retainHosts(activeHostIds: Set<String>) {
        val cur = _folded.value
        val next = cur.filterTo(mutableSetOf()) { entry ->
            val host = entry.substringBefore(':', missingDelimiterValue = "")
            host in activeHostIds
        }
        if (next != cur) {
            _folded.value = next
            write(next)
        }
    }

    companion object {
        private const val PREFS = "hal_drawer"
        private const val KEY_FOLDED = "folded_projects"

        fun key(hostId: String, projectPath: String): String = "$hostId:$projectPath"

        fun from(context: Context): DrawerPrefs {
            val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            return DrawerPrefs(
                read = { prefs.getStringSet(KEY_FOLDED, null)?.toSet().orEmpty() },
                write = { next -> prefs.edit { putStringSet(KEY_FOLDED, next.toSet()) } },
            )
        }
    }
}
