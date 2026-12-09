package com.halicarnassus.android.notifications

import android.app.NotificationManager
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import com.halicarnassus.android.HalApp
import com.halicarnassus.android.data.Startup
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.launch

/**
 * Foreground service (`remoteMessaging`) that keeps the process alive while
 * the app is closed so [com.halicarnassus.android.data.Hub] can maintain
 * lightweight `Mode::Notifications` connections to paired Macs over LAN or
 * Tailscale.
 */
class NotificationService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private var observing = false
    private var blockReceiverRegistered = false

    private val blockStateReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action == NotificationManager.ACTION_APP_BLOCK_STATE_CHANGED &&
                !HalNotifications.hasPermission(this@NotificationService)
            ) {
                stopSelf()
            }
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val app = application as HalApp
        val hub = app.hub
        val notifications = app.notifications

        // Always enter foreground immediately on startForegroundService so Android
        // never throws ForegroundServiceDidNotStartInTimeException, even if we stop right away.
        val initialStatus = hub.serviceStatus.value
        val initial = notifications.buildServiceNotification(initialStatus)
        try {
            val fgsType = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                ServiceInfo.FOREGROUND_SERVICE_TYPE_REMOTE_MESSAGING
            } else {
                0
            }
            ServiceCompat.startForeground(
                this,
                HalNotifications.SERVICE_NOTIFICATION_ID,
                initial,
                fgsType,
            )
        } catch (_: Exception) {
            stopSelf()
            return START_NOT_STICKY
        }

        if (!shouldKeepRunning(app.notificationPrefs.settings.value.enabled, hub.startup.value, hub.machines.value.isNotEmpty())) {
            stopSelf()
            return START_NOT_STICKY
        }

        hub.setNotificationServiceRunning(true)

        if (!blockReceiverRegistered) {
            blockReceiverRegistered = true
            ContextCompat.registerReceiver(
                this,
                blockStateReceiver,
                IntentFilter(NotificationManager.ACTION_APP_BLOCK_STATE_CHANGED),
                ContextCompat.RECEIVER_NOT_EXPORTED,
            )
        }

        if (!observing) {
            observing = true
            var lastPosted = initialStatus
            scope.launch {
                hub.serviceStatus.collect { status ->
                    if (status != lastPosted) {
                        lastPosted = status
                        notifications.updateServiceNotification(status)
                    }
                }
            }
            scope.launch {
                combine(
                    app.notificationPrefs.settings,
                    hub.startup,
                    hub.machines,
                ) { settings, startup, machines ->
                    shouldKeepRunning(settings.enabled, startup, machines.isNotEmpty())
                }.collect { shouldRun ->
                    if (!shouldRun) {
                        stopSelf()
                    }
                }
            }
        }

        return START_STICKY
    }

    private fun shouldKeepRunning(enabled: Boolean, startup: Startup, hasMacs: Boolean): Boolean =
        enabled &&
            HalNotifications.hasPermission(this) &&
            (startup is Startup.Loading || (startup is Startup.Ready && hasMacs))

    override fun onDestroy() {
        if (blockReceiverRegistered) {
            blockReceiverRegistered = false
            val _ = runCatching { unregisterReceiver(blockStateReceiver) }
        }
        scope.cancel()
        (application as? HalApp)?.hub?.setNotificationServiceRunning(false)
        super.onDestroy()
    }

    companion object {
        fun start(context: Context): Boolean = runCatching {
            ContextCompat.startForegroundService(
                context,
                Intent(context, NotificationService::class.java),
            )
        }.isSuccess

        fun stop(context: Context) {
            val _ = runCatching {
                context.stopService(Intent(context, NotificationService::class.java))
            }
        }
    }
}
