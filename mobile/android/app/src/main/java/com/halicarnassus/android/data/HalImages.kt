package com.halicarnassus.android.data

import coil3.ImageLoader
import coil3.decode.DataSource
import coil3.decode.ImageSource
import coil3.disk.DiskCache
import coil3.fetch.FetchResult
import coil3.fetch.Fetcher
import coil3.fetch.SourceFetchResult
import coil3.key.Keyer
import coil3.request.Options
import okio.Buffer

/** An image the Mac hands out by ref (an attachment, a project's icon). */
data class HalImage(val ref: String)

/**
 * Loads [HalImage]s through the core's `Request::Image`, keeping them in
 * Coil's disk cache so a transcript's screenshots load once.
 */
class HalImageFetcher(
    private val hub: Hub,
    private val image: HalImage,
    private val options: Options,
    private val diskCache: Lazy<DiskCache?>,
) : Fetcher {
    override suspend fun fetch(): FetchResult {
        val key = diskKey(image)
        val cache = diskCache.value
        cache?.openSnapshot(key)?.use { snapshot ->
            return SourceFetchResult(
                source = ImageSource(snapshot.data, cache.fileSystem),
                mimeType = null,
                dataSource = DataSource.DISK,
            )
        }
        val data = hub.image(image.ref)
        cache?.openEditor(key)?.let { editor ->
            runCatching {
                cache.fileSystem.write(editor.data) { write(data.bytes) }
                editor.commit()
            }.onFailure { editor.abort() }
        }
        return SourceFetchResult(
            source = ImageSource(Buffer().write(data.bytes), options.fileSystem),
            mimeType = data.mediaType,
            dataSource = DataSource.NETWORK,
        )
    }

    class Factory(private val hub: Hub) : Fetcher.Factory<HalImage> {
        override fun create(data: HalImage, options: Options, imageLoader: ImageLoader): Fetcher =
            HalImageFetcher(hub, data, options, lazy { imageLoader.diskCache })
    }

    class Key : Keyer<HalImage> {
        override fun key(data: HalImage, options: Options) = diskKey(data)
    }

    private companion object {
        fun diskKey(image: HalImage) = "hal-image:${image.ref}"
    }
}
