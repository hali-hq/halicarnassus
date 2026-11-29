package com.halicarnassus.android

import android.app.Application
import coil3.ImageLoader
import coil3.PlatformContext
import coil3.SingletonImageLoader
import coil3.disk.DiskCache
import coil3.disk.directory
import com.halicarnassus.android.data.HalImageFetcher
import com.halicarnassus.android.data.Hub
import com.halicarnassus.android.notifications.HalNotifications
import com.halicarnassus.android.notifications.NotificationPrefs
import com.halicarnassus.android.ui.AppIconStore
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

    override fun onCreate() {
        super.onCreate()
        notificationPrefs = NotificationPrefs.from(this)
        hub = Hub(this, notificationPrefs)
        notifications.ensureChannels()
        themes = ThemeStore(this)
        appIcons = AppIconStore(this)
        newThreadPrefs = NewThreadPrefs.from(this)
        projectTabPrefs = ProjectTabPrefs.from(this)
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
