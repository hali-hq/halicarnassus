package com.halicarnassus.android.notifications

import android.content.Context
import androidx.core.content.edit
import com.halicarnassus.core.NotificationInfo
import com.halicarnassus.core.NotificationKind
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * User preferences for phone notifications. Opt-in master toggle ([enabled])
 * controls both Android notifications and the background foreground service;
 * per-kind switches filter which thread events alert.
 */
data class NotificationSettings(
    val enabled: Boolean = false,
    val needsInput: Boolean = true,
    val failed: Boolean = true,
    val finished: Boolean = true,
    /** A turn that ended on a question ([NotificationInfo.asked]). */
    val asked: Boolean = true,
) {
    /** Whether [info] alerts: a question by [asked], the rest by their kind. */
    fun allows(info: NotificationInfo): Boolean =
        if (info.asked) enabled && asked else allows(info.kind)

    fun allows(kind: NotificationKind): Boolean =
        enabled && when (kind) {
            NotificationKind.NEEDS_INPUT -> needsInput
            NotificationKind.FAILED -> failed
            NotificationKind.FINISHED -> finished
            NotificationKind.OTHER -> true
        }
}

/**
 * Persists [NotificationSettings] across app restarts and phone reboots.
 * `read` and `write` are injected so unit tests run without SharedPreferences.
 */
class NotificationPrefs(
    read: () -> NotificationSettings,
    private val write: (NotificationSettings) -> Unit,
) {
    private val _settings = MutableStateFlow(read())
    val settings: StateFlow<NotificationSettings> = _settings.asStateFlow()

    fun setEnabled(enabled: Boolean) = update { it.copy(enabled = enabled) }

    fun setNeedsInput(enabled: Boolean) = update { it.copy(needsInput = enabled) }

    fun setFailed(enabled: Boolean) = update { it.copy(failed = enabled) }

    fun setFinished(enabled: Boolean) = update { it.copy(finished = enabled) }

    fun setAsked(enabled: Boolean) = update { it.copy(asked = enabled) }

    private fun update(transform: (NotificationSettings) -> NotificationSettings) {
        val next = transform(_settings.value)
        if (next != _settings.value) {
            _settings.value = next
            write(next)
        }
    }

    companion object {
        private const val PREFS = "hal_notifications"
        private const val KEY_ENABLED = "enabled"
        private const val KEY_NEEDS_INPUT = "needs_input"
        private const val KEY_FAILED = "failed"
        private const val KEY_FINISHED = "finished"
        private const val KEY_ASKED = "asked"

        fun from(context: Context): NotificationPrefs {
            val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            return NotificationPrefs(
                read = {
                    NotificationSettings(
                        enabled = prefs.getBoolean(KEY_ENABLED, false),
                        needsInput = prefs.getBoolean(KEY_NEEDS_INPUT, true),
                        failed = prefs.getBoolean(KEY_FAILED, true),
                        finished = prefs.getBoolean(KEY_FINISHED, true),
                        asked = prefs.getBoolean(KEY_ASKED, true),
                    )
                },
                write = { next ->
                    prefs.edit {
                        putBoolean(KEY_ENABLED, next.enabled)
                        putBoolean(KEY_NEEDS_INPUT, next.needsInput)
                        putBoolean(KEY_FAILED, next.failed)
                        putBoolean(KEY_FINISHED, next.finished)
                        putBoolean(KEY_ASKED, next.asked)
                    }
                },
            )
        }
    }
}
