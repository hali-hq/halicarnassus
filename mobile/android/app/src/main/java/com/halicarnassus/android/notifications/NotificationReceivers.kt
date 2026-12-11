package com.halicarnassus.android.notifications

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import com.halicarnassus.android.HalApp
import com.halicarnassus.android.data.CredentialStore

/**
 * Restarts [NotificationService] after phone reboot or app update if the user
 * has background notifications turned on.
 */
class NotificationBootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val action = intent.action ?: return
        if (action != Intent.ACTION_BOOT_COMPLETED && action != Intent.ACTION_MY_PACKAGE_REPLACED) {
            return
        }
        val app = context.applicationContext as? HalApp ?: return
        if (app.notificationPrefs.settings.value.enabled &&
            HalNotifications.hasPermission(context) &&
            CredentialStore.hasPairedMacs(context)
        ) {
            NotificationService.start(context)
        }
    }
}

/** Handles quick actions on notifications (e.g. Pause on the persistent service notification). */
class NotificationActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != HalNotifications.ACTION_PAUSE) return
        val app = context.applicationContext as? HalApp ?: return
        app.notificationPrefs.setEnabled(false)
        NotificationService.stop(context)
    }
}
