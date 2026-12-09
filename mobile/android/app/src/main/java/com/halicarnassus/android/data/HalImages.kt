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
 * `hostId`: the Mac it's from; two Macs may use the same ref for different images. [maxPx]: for a
 * thumbnail, the longest side to ask the Mac for ([thumbnailPx]); a Mac shrinks a bigger picture to
 * it, an older one sends it whole. Null: the picture as it is (the viewer). Each size is cached on
 * its own.
 */
data class HalImage(val ref: String, val hostId: String, val maxPx: Int? = null)

/** The sizes thumbnails are asked for in, so tiles of about the same size share one. */
private val THUMBNAIL_SIZES = intArrayOf(256, 512, 1024)

/** The size to ask for a thumbnail `px` pixels across in; null (the whole picture) past the largest. */
fun thumbnailPx(px: Float): Int? = THUMBNAIL_SIZES.firstOrNull { it >= px }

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
        val data = hub.image(image.hostId, image.ref, image.maxPx)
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
        /** Coil's memory and disk key: the Mac, the ref and the size asked for. */
        fun diskKey(image: HalImage) =
            "hal-image:${image.hostId}:${image.ref}" + (image.maxPx?.let { "@$it" } ?: "")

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
