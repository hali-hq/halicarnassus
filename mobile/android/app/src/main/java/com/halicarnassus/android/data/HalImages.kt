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
import java.util.concurrent.ConcurrentHashMap

/**
 * An image a Mac hands out by ref (an attachment, a project's icon, a web picture a view shows).
 * `hostId`: the Mac it's from; two Macs may use the same ref for different images.
 */
data class HalImage(val ref: String, val hostId: String)

/**
 * Loads [HalImage]s through their Mac's core (`Request::Image`), keeping them in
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
            runCatching {
                cache.fileSystem.read(snapshot.metadata) { readUtf8().toFloatOrNull() }
            }.getOrNull()?.let { remember(key, it) }
            return SourceFetchResult(
                source = ImageSource(snapshot.data, cache.fileSystem),
                mimeType = null,
                dataSource = DataSource.DISK,
            )
        }
        val data = hub.image(image.hostId, image.ref)
        remember(key, data.scale)
        cache?.openEditor(key)?.let { editor ->
            runCatching {
                cache.fileSystem.write(editor.data) { write(data.bytes) }
                cache.fileSystem.write(editor.metadata) { writeUtf8(data.scale.toString()) }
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

    internal companion object {
        /** Coil's memory and disk key: the Mac and the ref. */
        fun diskKey(image: HalImage) = "hal-image:${image.hostId}:${image.ref}"

        /** The pixels per dp of the images fetched (or read from the disk cache) this run, when not 1. */
        private val scales = ConcurrentHashMap<String, Float>()

        private fun remember(key: String, scale: Float) {
            if (scale.isFinite() && scale > 0f && scale != 1f) scales[key] = scale else scales.remove(key)
        }

        /**
         * How many of [image]'s pixels make a dp: a web picture the Mac drew from SVG is sharper
         * than 1. Known once Coil has loaded it (memory hits were fetched earlier in the run).
         */
        fun scale(image: HalImage): Float = scales[diskKey(image)] ?: 1f
    }
}
