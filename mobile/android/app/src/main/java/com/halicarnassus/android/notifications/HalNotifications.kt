package com.halicarnassus.android.notifications

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.SystemClock
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import androidx.core.net.toUri
import com.halicarnassus.android.MainActivity
import com.halicarnassus.android.R
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.NotificationInfo
import com.halicarnassus.core.NotificationKind

/** Connection snapshot of one paired Mac, for the persistent foreground-service status line. */
data class MacLinkState(
    val hostName: String,
    val hasTailnet: Boolean,
    val connection: ConnectionState,
)

/** Summary of background notification connectivity across paired Macs. */
sealed interface ServiceStatus {
    data object Idle : ServiceStatus
    data class ConnectedOne(val hostName: String) : ServiceStatus
    data class ConnectedAll(val count: Int) : ServiceStatus
    data class ConnectedSome(val connected: Int, val total: Int) : ServiceStatus
    data class Connecting(val hostName: String?) : ServiceStatus
    data object TurnOnTailscale : ServiceStatus
    data class Refused(val hostName: String?) : ServiceStatus
    data object Waiting : ServiceStatus
}

/** Pure summary logic for the persistent foreground-service notification status. */
fun summarizeServiceStatus(macs: List<MacLinkState>, tailscaleOn: Boolean): ServiceStatus {
    if (macs.isEmpty()) return ServiceStatus.Idle
    val connected = macs.filter { it.connection is ConnectionState.Connected }
    if (connected.isNotEmpty()) {
        return when {
            macs.size == 1 -> ServiceStatus.ConnectedOne(connected[0].hostName)
            connected.size == macs.size -> ServiceStatus.ConnectedAll(macs.size)
            else -> ServiceStatus.ConnectedSome(connected.size, macs.size)
        }
    }
    // Only show "Connecting" on the initial attempt (attempt == 0). Automatic background
    // reconnect retries (attempt > 0) stay in Waiting so the service notification doesn't
    // flip-flop twice per backoff cycle.
    val connecting = macs.firstOrNull {
        val conn = it.connection
        conn is ConnectionState.Connecting && conn.attempt == 0u
    }
    if (connecting != null) {
        return ServiceStatus.Connecting(if (macs.size == 1) connecting.hostName else null)
    }
    if (!tailscaleOn && macs.any { it.hasTailnet && it.connection is ConnectionState.Unreachable }) {
        return ServiceStatus.TurnOnTailscale
    }
    if (macs.all { it.connection is ConnectionState.Refused }) {
        return ServiceStatus.Refused(if (macs.size == 1) macs[0].hostName else null)
    }
    return ServiceStatus.Waiting
}

/**
 * Suppresses duplicate thread notifications within a short window (e.g. during
 * handoff between full and background connections). Not thread-safe; call on
 * the main thread.
 */
internal class NotificationDeduper(
    private val nowMs: () -> Long = SystemClock::elapsedRealtime,
    private val windowMs: Long = 5_000L,
    private val maxEntries: Int = 64,
) {
    private data class Stamp(
        val kind: NotificationKind,
        val title: String,
        val body: String,
        val atMs: Long,
    )

    private val recent = LinkedHashMap<String, Stamp>()

    fun shouldPost(hostId: String, info: NotificationInfo): Boolean {
        val now = nowMs()
        val key = threadTag(hostId, info.thread)
        val prev = recent[key]
        if (prev != null &&
            now - prev.atMs in 0..windowMs &&
            prev.kind == info.kind &&
            prev.title == info.title &&
            prev.body == info.body
        ) {
            return false
        }
        recent.remove(key)
        recent[key] = Stamp(info.kind, info.title, info.body, now)
        while (recent.size > maxEntries) {
            val oldest = recent.keys.firstOrNull() ?: break
            recent.remove(oldest)
        }
        return true
    }

    fun forget(hostId: String, threadId: String) {
        recent.remove(threadTag(hostId, threadId))
    }

    fun forgetHost(hostId: String) {
        val prefix = "$hostId:"
        recent.keys.removeAll { it.startsWith(prefix) }
    }
}

/** Unique notification tag for one thread on one Mac. */
internal fun threadTag(hostId: String, threadId: String): String = "$hostId:$threadId"

/** Action to take on the Android notification group summary after a thread post or cancel. */
internal enum class SummaryAction {
    POST_OR_UPDATE,
    CANCEL,
    LEAVE_ALONE,
}

/**
 * Decide how to update [HalNotifications.SUMMARY_NOTIFICATION_ID] after a post or cancel.
 *
 * Never cancel the group summary while any child notification remains active: on Android,
 * cancelling a summary notification cancels every remaining child in that group
 * (`NotificationManagerService.cancelGroupChildrenLocked`).
 */
internal fun summaryAction(activeThreads: Int, summaryActive: Boolean): SummaryAction = when {
    activeThreads <= 0 -> SummaryAction.CANCEL
    activeThreads >= 2 || summaryActive -> SummaryAction.POST_OR_UPDATE
    else -> SummaryAction.LEAVE_ALONE
}

/**
 * Pick the highest-priority notification channel among remaining thread notifications
 * so summary updates after a cancel stay deterministic instead of depending on
 * `NotificationManager.activeNotifications` order.
 */
internal fun pickRemainingChannel(channels: Collection<String>): String? {
    val priority = listOf(
        HalNotifications.CHANNEL_NEEDS_INPUT,
        HalNotifications.CHANNEL_FAILED,
        HalNotifications.CHANNEL_ASKED,
        HalNotifications.CHANNEL_FINISHED,
    )
    return priority.firstOrNull { it in channels } ?: channels.firstOrNull { it.isNotBlank() }
}

/**
 * Compute how many thread notifications are active after applying a local
 * post or cancel delta, avoiding Android's async Binder IPC lag when reading
 * `NotificationManager.activeNotifications` right after `notify`/`cancel`.
 */
internal fun adjustedActiveThreadCount(
    existingTags: Collection<String>,
    addedTag: String? = null,
    removedTags: Set<String> = emptySet(),
): Int {
    val tags = LinkedHashSet<String>(existingTags)
    tags.removeAll(removedTags)
    if (addedTag != null) tags.add(addedTag)
    return tags.size
}

/**
 * Tracks active thread notification tags in memory so [HalNotifications.cancelThread]
 * and [HalNotifications.cancelHost] skip `NotificationManager` Binder IPCs when no
 * alert is active for that thread or host.
 *
 * Lazily seeds once from [readActiveTags] on the first lookup so notifications that
 * survived a process restart are still found and cancelled. Not thread-safe; call on
 * the main thread.
 */
internal class ActiveThreadTracker(
    private val readActiveTags: () -> Set<String>?,
) {
    private var seeded = false
    private val activeTags = HashSet<String>()

    fun onPosted(tag: String) {
        activeTags.add(tag)
    }

    fun hasActive(tag: String): Boolean {
        if (!ensureSeeded()) return true
        return tag in activeTags
    }

    fun onCancelled(tag: String) {
        activeTags.remove(tag)
    }

    fun activeForHost(hostId: String): Set<String>? {
        if (!ensureSeeded()) return null
        val prefix = "$hostId:"
        return activeTags.filterTo(HashSet()) { it.startsWith(prefix) }
    }

    fun onCancelledAll(tags: Collection<String>) {
        activeTags.removeAll(tags.toSet())
    }

    fun sync(
        existingTags: Collection<String>,
        addedTag: String? = null,
        removedTags: Set<String> = emptySet(),
    ) {
        // Additive: never drop tracked tags missing from a lagging activeNotifications snapshot.
        activeTags.addAll(existingTags)
        activeTags.removeAll(removedTags)
        if (addedTag != null) activeTags.add(addedTag)
        seeded = true
    }

    private fun ensureSeeded(): Boolean {
        if (seeded) return true
        val tags = readActiveTags() ?: return false
        activeTags.addAll(tags)
        seeded = true
        return true
    }
}

/**
 * Creates Android notification channels, posts/updates/cancels thread
 * notifications, and builds the persistent foreground-service notification.
 */
class HalNotifications(
    private val context: Context,
    private val prefs: NotificationPrefs,
    private val isThreadOnScreen: (hostId: String, threadId: String) -> Boolean,
) {
    private val manager = context.getSystemService(NotificationManager::class.java)
    private val deduper = NotificationDeduper()
    @Volatile
    private var channelsEnsured = false
    private val activeTracker = ActiveThreadTracker {
        runCatching {
            manager.activeNotifications
                .filter { it.id == THREAD_NOTIFICATION_ID }
                .mapNotNullTo(HashSet()) { it.tag }
        }.getOrNull()
    }

    fun ensureChannels() {
        if (channelsEnsured) return
        val channels = listOf(
            NotificationChannel(
                CHANNEL_SERVICE,
                context.getString(R.string.notif_channel_service),
                NotificationManager.IMPORTANCE_LOW,
            ).apply {
                description = context.getString(R.string.notif_channel_service_desc)
                setShowBadge(false)
                enableVibration(false)
                setSound(null, null)
            },
            NotificationChannel(
                CHANNEL_NEEDS_INPUT,
                context.getString(R.string.notif_channel_needs_input),
                NotificationManager.IMPORTANCE_HIGH,
            ).apply {
                description = context.getString(R.string.notif_channel_needs_input_desc)
            },
            NotificationChannel(
                CHANNEL_FAILED,
                context.getString(R.string.notif_channel_failed),
                NotificationManager.IMPORTANCE_HIGH,
            ).apply {
                description = context.getString(R.string.notif_channel_failed_desc)
            },
            NotificationChannel(
                CHANNEL_ASKED,
                context.getString(R.string.notif_channel_asked),
                NotificationManager.IMPORTANCE_DEFAULT,
            ).apply {
                description = context.getString(R.string.notif_channel_asked_desc)
            },
            NotificationChannel(
                CHANNEL_FINISHED,
                context.getString(R.string.notif_channel_finished),
                NotificationManager.IMPORTANCE_DEFAULT,
            ).apply {
                description = context.getString(R.string.notif_channel_finished_desc)
            },
        )
        manager.createNotificationChannels(channels)
        channelsEnsured = true
    }

    /** Post or replace the notification for `info.thread` on `hostId`. */
    fun post(hostId: String, hostName: String, multiMac: Boolean, info: NotificationInfo) {
        if (!prefs.settings.value.allows(info)) return
        if (!hasPermission(context)) return
        if (isThreadOnScreen(hostId, info.thread)) return
        if (!deduper.shouldPost(hostId, info)) return

        val channel = if (info.asked) CHANNEL_ASKED else channelFor(info.kind)
        val kindLabel = if (info.asked) context.getString(R.string.notif_kind_asked) else kindLabel(info.kind)
        val subText = if (multiMac && hostName.isNotBlank()) "$kindLabel · $hostName" else kindLabel
        val title = info.title.ifBlank { hostName.ifBlank { context.getString(R.string.app_name) } }
        val body = info.body.ifBlank { kindLabel }

        val tag = threadTag(hostId, info.thread)
        val openIntent = Intent(context, NotificationOpenActivity::class.java).apply {
            action = ACTION_OPEN_THREAD
            data = "hal-notify://open/${Uri.encode(hostId)}/${Uri.encode(info.thread)}".toUri()
            putExtra(EXTRA_HOST_ID, hostId)
            putExtra(EXTRA_THREAD_ID, info.thread)
            flags = Intent.FLAG_ACTIVITY_NEW_TASK
        }
        val openPending = PendingIntent.getActivity(
            context,
            0,
            openIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val notification = NotificationCompat.Builder(context, channel)
            .setSmallIcon(R.drawable.ic_notification)
            .setColor(BRAND_COLOR)
            .setContentTitle(title)
            .setContentText(body)
            .setSubText(subText)
            .setStyle(NotificationCompat.BigTextStyle().bigText(body))
            .setAutoCancel(true)
            .setOnlyAlertOnce(false)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setCategory(
                if (info.kind == NotificationKind.NEEDS_INPUT || info.asked) {
                    NotificationCompat.CATEGORY_MESSAGE
                } else {
                    NotificationCompat.CATEGORY_STATUS
                },
            )
            .setPriority(priorityFor(info.kind))
            .setGroup(GROUP_THREADS)
            .setContentIntent(openPending)
            .build()

        manager.notify(tag, THREAD_NOTIFICATION_ID, notification)
        activeTracker.onPosted(tag)
        updateSummary(addedTag = tag, preferredChannel = channel)
    }

    /** Cancel any active notification for one thread (withdrawn by Mac, or opened on phone). */
    fun cancelThread(hostId: String, threadId: String) {
        deduper.forget(hostId, threadId)
        val tag = threadTag(hostId, threadId)
        if (!activeTracker.hasActive(tag)) return
        activeTracker.onCancelled(tag)
        manager.cancel(tag, THREAD_NOTIFICATION_ID)
        updateSummary(removedTags = setOf(tag))
    }

    /** Cancel all active thread notifications for an unpaired Mac. */
    fun cancelHost(hostId: String) {
        deduper.forgetHost(hostId)
        val tracked = activeTracker.activeForHost(hostId)
        val removed = if (tracked != null) {
            if (tracked.isEmpty()) return
            for (tag in tracked) {
                manager.cancel(tag, THREAD_NOTIFICATION_ID)
            }
            activeTracker.onCancelledAll(tracked)
            tracked
        } else {
            val prefix = "$hostId:"
            val found = HashSet<String>()
            val active = runCatching { manager.activeNotifications }.getOrNull() ?: return
            for (sbn in active) {
                val tag = sbn.tag
                if (sbn.id == THREAD_NOTIFICATION_ID && tag != null && tag.startsWith(prefix)) {
                    manager.cancel(tag, THREAD_NOTIFICATION_ID)
                    found.add(tag)
                }
            }
            activeTracker.onCancelledAll(found)
            found
        }
        if (removed.isNotEmpty()) {
            updateSummary(removedTags = removed)
        }
    }

    /** Build the quiet persistent notification shown while [NotificationService] runs. */
    fun buildServiceNotification(status: ServiceStatus): Notification {
        val openApp = Intent(context, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or
                Intent.FLAG_ACTIVITY_CLEAR_TOP or
                Intent.FLAG_ACTIVITY_NEW_TASK
        }
        val openPending = PendingIntent.getActivity(
            context,
            SERVICE_REQUEST_CODE,
            openApp,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val pauseIntent = Intent(context, NotificationActionReceiver::class.java).apply {
            action = ACTION_PAUSE
        }
        val pausePending = PendingIntent.getBroadcast(
            context,
            PAUSE_REQUEST_CODE,
            pauseIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        return NotificationCompat.Builder(context, CHANNEL_SERVICE)
            .setSmallIcon(R.drawable.ic_notification)
            .setColor(BRAND_COLOR)
            .setContentTitle(context.getString(R.string.app_name))
            .setContentText(serviceStatusText(status))
            .setOngoing(true)
            .setSilent(true)
            .setOnlyAlertOnce(true)
            .setShowWhen(false)
            .setCategory(NotificationCompat.CATEGORY_SERVICE)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .setPriority(NotificationCompat.PRIORITY_LOW)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_DEFERRED)
            .setContentIntent(openPending)
            .addAction(0, context.getString(R.string.notif_action_pause), pausePending)
            .build()
    }

    fun updateServiceNotification(status: ServiceStatus) {
        if (!hasPermission(context)) return
        manager.notify(SERVICE_NOTIFICATION_ID, buildServiceNotification(status))
    }

    private fun updateSummary(
        addedTag: String? = null,
        removedTags: Set<String> = emptySet(),
        preferredChannel: String? = null,
    ) {
        // If reading activeNotifications fails transiently, skip touching the summary:
        // treating failure as 0 children would cancel the summary and wipe every child.
        val active = runCatching { manager.activeNotifications }.getOrNull() ?: return
        val existingTags = active
            .filter { it.id == THREAD_NOTIFICATION_ID }
            .mapNotNull { it.tag }
        activeTracker.sync(existingTags, addedTag, removedTags)
        val summaryActive = active.any { it.id == SUMMARY_NOTIFICATION_ID && it.tag == null }
        val activeThreads = adjustedActiveThreadCount(existingTags, addedTag, removedTags)
        when (summaryAction(activeThreads, summaryActive)) {
            SummaryAction.POST_OR_UPDATE -> {
                val remainingChannel = pickRemainingChannel(
                    active.mapNotNull { sbn ->
                        val tag = sbn.tag
                        if (sbn.id == THREAD_NOTIFICATION_ID && tag != null && tag !in removedTags) {
                            sbn.notification.channelId
                        } else {
                            null
                        }
                    },
                )
                val openApp = Intent(context, MainActivity::class.java).apply {
                    flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or
                        Intent.FLAG_ACTIVITY_CLEAR_TOP or
                        Intent.FLAG_ACTIVITY_NEW_TASK
                }
                val openPending = PendingIntent.getActivity(
                    context,
                    SUMMARY_REQUEST_CODE,
                    openApp,
                    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
                )
                val summary = NotificationCompat.Builder(
                    context,
                    pickSummaryChannel(preferredChannel ?: remainingChannel),
                )
                    .setSmallIcon(R.drawable.ic_notification)
                    .setColor(BRAND_COLOR)
                    .setContentTitle(context.getString(R.string.app_name))
                    .setContentText(
                        context.resources.getQuantityString(
                            R.plurals.notif_summary_count,
                            activeThreads,
                            activeThreads,
                        ),
                    )
                    .setGroup(GROUP_THREADS)
                    .setGroupSummary(true)
                    .setGroupAlertBehavior(NotificationCompat.GROUP_ALERT_CHILDREN)
                    .setAutoCancel(false)
                    .setSilent(true)
                    .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
                    .setContentIntent(openPending)
                    .build()
                manager.notify(SUMMARY_NOTIFICATION_ID, summary)
            }
            SummaryAction.CANCEL -> manager.cancel(SUMMARY_NOTIFICATION_ID)
            SummaryAction.LEAVE_ALONE -> Unit
        }
    }

    /** Pick an enabled thread notification channel for the group summary. */
    private fun pickSummaryChannel(preferred: String?): String {
        val candidates = buildList {
            if (preferred != null) add(preferred)
            add(CHANNEL_NEEDS_INPUT)
            add(CHANNEL_FAILED)
            add(CHANNEL_ASKED)
            add(CHANNEL_FINISHED)
        }
        return candidates.firstOrNull { id ->
            val ch = manager.getNotificationChannel(id)
            ch != null && ch.importance != NotificationManager.IMPORTANCE_NONE
        } ?: CHANNEL_FINISHED
    }

    private fun channelFor(kind: NotificationKind): String = when (kind) {
        NotificationKind.NEEDS_INPUT -> CHANNEL_NEEDS_INPUT
        NotificationKind.FAILED -> CHANNEL_FAILED
        NotificationKind.FINISHED, NotificationKind.OTHER -> CHANNEL_FINISHED
    }

    private fun priorityFor(kind: NotificationKind): Int = when (kind) {
        NotificationKind.NEEDS_INPUT, NotificationKind.FAILED -> NotificationCompat.PRIORITY_HIGH
        NotificationKind.FINISHED, NotificationKind.OTHER -> NotificationCompat.PRIORITY_DEFAULT
    }

    private fun kindLabel(kind: NotificationKind): String = when (kind) {
        NotificationKind.NEEDS_INPUT -> context.getString(R.string.notif_kind_needs_input)
        NotificationKind.FAILED -> context.getString(R.string.notif_kind_failed)
        NotificationKind.FINISHED -> context.getString(R.string.notif_kind_finished)
        NotificationKind.OTHER -> context.getString(R.string.app_name)
    }

    private fun serviceStatusText(status: ServiceStatus): String = when (status) {
        ServiceStatus.Idle -> context.getString(R.string.notif_service_listening)
        is ServiceStatus.ConnectedOne -> context.getString(R.string.notif_service_connected_one, status.hostName)
        is ServiceStatus.ConnectedAll -> context.resources.getQuantityString(
            R.plurals.notif_service_connected_all,
            status.count,
            status.count,
        )
        is ServiceStatus.ConnectedSome -> context.resources.getQuantityString(
            R.plurals.notif_service_connected_some,
            status.total,
            status.connected,
            status.total,
        )
        is ServiceStatus.Connecting -> if (status.hostName != null) {
            context.getString(R.string.notif_service_connecting_one, status.hostName)
        } else {
            context.getString(R.string.notif_service_connecting)
        }
        ServiceStatus.TurnOnTailscale -> context.getString(R.string.notif_service_tailscale)
        is ServiceStatus.Refused -> if (status.hostName != null) {
            context.getString(R.string.notif_service_refused_one, status.hostName)
        } else {
            context.getString(R.string.notif_service_refused)
        }
        ServiceStatus.Waiting -> context.getString(R.string.notif_service_waiting)
    }

    companion object {
        const val CHANNEL_SERVICE = "hal_background"
        const val CHANNEL_NEEDS_INPUT = "hal_needs_input"
        const val CHANNEL_FAILED = "hal_failed"
        const val CHANNEL_FINISHED = "hal_finished"
        const val CHANNEL_ASKED = "hal_asked"

        const val GROUP_THREADS = "com.halicarnassus.android.THREADS"

        const val SERVICE_NOTIFICATION_ID = 100
        const val SUMMARY_NOTIFICATION_ID = 1000
        const val THREAD_NOTIFICATION_ID = 1001

        /** Warm bronze-sand brand accent for Android notification badges (matches LightHalColors.accent). */
        private const val BRAND_COLOR = 0xFF8B6B3D.toInt()

        private const val SERVICE_REQUEST_CODE = 100
        private const val PAUSE_REQUEST_CODE = 101
        private const val SUMMARY_REQUEST_CODE = 102

        const val ACTION_OPEN_THREAD = "com.halicarnassus.android.action.OPEN_THREAD"
        const val ACTION_PAUSE = "com.halicarnassus.android.action.PAUSE_NOTIFICATIONS"
        const val EXTRA_HOST_ID = "hal_host_id"
        const val EXTRA_THREAD_ID = "hal_thread_id"

        /** Whether Android allows this app to post notifications right now. */
        fun hasPermission(context: Context): Boolean {
            val runtimeGranted = Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
                ContextCompat.checkSelfPermission(
                    context,
                    Manifest.permission.POST_NOTIFICATIONS,
                ) == PackageManager.PERMISSION_GRANTED
            return runtimeGranted && NotificationManagerCompat.from(context).areNotificationsEnabled()
        }
    }
}
