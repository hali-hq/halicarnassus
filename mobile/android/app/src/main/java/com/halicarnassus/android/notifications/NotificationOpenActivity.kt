package com.halicarnassus.android.notifications

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import com.halicarnassus.android.HalApp
import com.halicarnassus.android.MainActivity

/**
 * Unexported trampoline activity targeted only by this app's own notification
 * [android.app.PendingIntent]s. Records the requested thread in [com.halicarnassus.android.data.Hub]
 * and brings [MainActivity] forward without attaching replayable extras to [MainActivity]'s intent.
 */
class NotificationOpenActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (intent?.action == HalNotifications.ACTION_OPEN_THREAD) {
            val hostId = intent.getStringExtra(HalNotifications.EXTRA_HOST_ID)
            val threadId = intent.getStringExtra(HalNotifications.EXTRA_THREAD_ID)
            // A blank thread (an approval waiting on the computer) opens its projects.
            if (!hostId.isNullOrBlank()) {
                (application as HalApp).hub.requestOpenThread(hostId, threadId.orEmpty())
            }
        }
        startActivity(
            Intent(this, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or
                    Intent.FLAG_ACTIVITY_CLEAR_TOP or
                    Intent.FLAG_ACTIVITY_NEW_TASK
            },
        )
        finish()
    }
}
