package com.halicarnassus.android.ui

import android.content.Context
import androidx.core.content.edit
import com.halicarnassus.core.ModelInfo
import com.halicarnassus.core.PermissionMode

/**
 * What the last new thread was started with (model, effort, permission mode,
 * worktree), so the next one starts the same way. There's no "Default": a
 * choice made once sticks.
 *
 * `read` and `write` are the storage (SharedPreferences in the app, a map in tests).
 */
class NewThreadPrefs(
    private val read: (String) -> String?,
    private val write: (String, String?) -> Unit,
    private val writeBatch: (Map<String, String?>) -> Unit = { batch ->
        batch.forEach { (k, v) -> write(k, v) }
    },
) {
    /** The model's value as the Mac lists it (opaque; it may stop being offered). */
    var model: String?
        get() = read(KEY_MODEL)
        set(value) {
            if (read(KEY_MODEL) == value) return
            write(KEY_MODEL, value)
        }

    var effort: String?
        get() = read(KEY_EFFORT)
        set(value) {
            if (read(KEY_EFFORT) == value) return
            write(KEY_EFFORT, value)
        }

    /** Auto until one is chosen, as on the desktop. */
    var mode: PermissionMode
        get() = permissionModeOf(read(KEY_MODE))
        set(value) {
            if (mode == value) return
            write(KEY_MODE, value.name)
        }

    /** New worktree until Main checkout is chosen, as on the desktop. */
    var newWorktree: Boolean
        get() = read(KEY_WORKTREE) != WORKTREE_MAIN
        set(value) {
            if (newWorktree == value) return
            write(KEY_WORKTREE, if (value) WORKTREE_NEW else WORKTREE_MAIN)
        }

    /** Persist only the choices that changed, in a single storage transaction. */
    fun saveDefaults(
        model: String? = null,
        effort: String? = null,
        mode: PermissionMode,
        newWorktree: Boolean? = null,
    ) {
        val changes = LinkedHashMap<String, String?>(4)
        if (model != null && this.model != model) changes[KEY_MODEL] = model
        if (effort != null && this.effort != effort) changes[KEY_EFFORT] = effort
        if (this.mode != mode) changes[KEY_MODE] = mode.name
        if (newWorktree != null && this.newWorktree != newWorktree) {
            changes[KEY_WORKTREE] = if (newWorktree) WORKTREE_NEW else WORKTREE_MAIN
        }
        if (changes.isNotEmpty()) writeBatch(changes)
    }

    companion object {
        private const val PREFS = "hal_new_thread"
        private const val KEY_MODEL = "model"
        private const val KEY_EFFORT = "effort"
        private const val KEY_MODE = "mode"
        private const val KEY_WORKTREE = "worktree"
        private const val WORKTREE_NEW = "new"
        private const val WORKTREE_MAIN = "main"

        fun from(context: Context): NewThreadPrefs {
            val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            return NewThreadPrefs(
                read = { prefs.getString(it, null) },
                write = { key, value -> prefs.edit { if (value == null) remove(key) else putString(key, value) } },
                writeBatch = { batch ->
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

/** A saved permission mode, or Auto when there's none (or it's from another version). */
fun permissionModeOf(saved: String?): PermissionMode =
    PermissionMode.entries.firstOrNull { it.name == saved } ?: PermissionMode.AUTO

/** The modes a thread on `model` may use: its provider's, or every mode when it names none. */
fun permissionModes(model: ModelInfo?): List<PermissionMode> =
    model?.modes.orEmpty().ifEmpty { PermissionMode.entries }

/** `mode` if a thread on `model` may use it, else its provider's first mode. */
fun modeAllowed(mode: PermissionMode, model: ModelInfo?): PermissionMode =
    permissionModes(model).let { if (mode in it) mode else it.first() }

/**
 * The model a new thread starts on: `wanted` (the user's last) if the Mac still offers
 * it, else the folder's default, else the first.
 */
fun pickModel(models: List<ModelInfo>, wanted: String?): ModelInfo? =
    models.firstOrNull { it.value == wanted }
        ?: models.firstOrNull { it.default }
        ?: models.firstOrNull()

/**
 * The effort for `model`: `wanted` if it takes it, else medium, else its first level;
 * `null` only for a model without effort levels.
 */
fun pickEffort(model: ModelInfo?, wanted: String?): String? {
    val levels = model?.effortLevels.orEmpty()
    return when {
        levels.isEmpty() -> null
        wanted in levels -> wanted
        "medium" in levels -> "medium"
        else -> levels.first()
    }
}
