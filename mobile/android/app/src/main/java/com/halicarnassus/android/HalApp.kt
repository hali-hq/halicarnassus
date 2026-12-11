package com.halicarnassus.android

import android.app.Application
import coil3.ImageLoader
import coil3.PlatformContext
import coil3.SingletonImageLoader
import coil3.disk.DiskCache
import coil3.disk.directory
import com.halicarnassus.android.data.HalImageFetcher
import com.halicarnassus.android.data.Hub
import com.halicarnassus.android.data.newThreadDraftKey
import com.halicarnassus.android.notifications.HalNotifications
import com.halicarnassus.android.notifications.NotificationPrefs
import com.halicarnassus.android.ui.AppIconStore
import com.halicarnassus.android.ui.DismissedQuestions
import com.halicarnassus.android.ui.DraftStore
import com.halicarnassus.android.ui.NewThreadPrefs
import com.halicarnassus.android.ui.ProjectTabPrefs
import com.halicarnassus.android.ui.ThemeStore

class HalApp : Application(), SingletonImageLoader.Factory {
    lateinit var notificationPrefs: NotificationPrefs
        private set
    lateinit var hub: Hub
        private set
    val notifications: HalNotifications
        get() = hub.notifications
    lateinit var themes: ThemeStore
        private set
    lateinit var appIcons: AppIconStore
        private set
    lateinit var newThreadPrefs: NewThreadPrefs
        private set
    lateinit var projectTabPrefs: ProjectTabPrefs
        private set
    /** Unsent composer text and new threads, kept across restarts. */
    lateinit var drafts: DraftStore
        private set
    /** Questions dismissed on this phone (the Threads tab's "Asked you"). */
    lateinit var dismissedQuestions: DismissedQuestions
        private set

    override fun onCreate() {
        super.onCreate()
        notificationPrefs = NotificationPrefs.from(this)
        hub = Hub(this, notificationPrefs)
        notifications.ensureChannels()
        themes = ThemeStore(this)
        appIcons = AppIconStore(this)
        newThreadPrefs = NewThreadPrefs.from(this)
        projectTabPrefs = ProjectTabPrefs.from(this)
        drafts = DraftStore.from(this)
        dismissedQuestions = DismissedQuestions.from(this)
        // A thread the Mac no longer lists takes its dismissal with it.
        hub.onThreadsGone = { hostId, ids -> dismissedQuestions.forgetThreads(hostId, ids) }
        // A new thread that didn't start is its draft again, with its choices.
        hub.onNewThreadDraftReturned = { machine, draftId ->
            machine.takeDraft(newThreadDraftKey(draftId))?.let { drafts.reviveNewThreadDraft(draftId, it.text) }
        }
        // An unpaired Mac's drafts and hub choices go with it (the last one's too).
        hub.onUnpaired = { hostId ->
            drafts.forgetHost(hostId)
            val hosts = hub.machines.value.map { it.hostId }.toSet()
            projectTabPrefs.retainHosts(hosts)
            dismissedQuestions.retainHosts(hosts)
        }
    }

    override fun newImageLoader(context: PlatformContext): ImageLoader =
        ImageLoader.Builder(context)
            .components {
                add(HalImageFetcher.Factory(hub))
                add(HalImageFetcher.Key())
            }
            .diskCache {
                DiskCache.Builder()
                    .directory(context.cacheDir.resolve("hal-images"))
                    .maxSizeBytes(64L * 1024 * 1024)
                    .build()
            }
            .build()
}
