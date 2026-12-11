package com.halicarnassus.android.data

import coil3.decode.DataSource
import coil3.disk.DiskCache
import coil3.fetch.SourceFetchResult
import com.halicarnassus.core.ImageData
import java.io.File
import kotlinx.coroutines.runBlocking
import okio.FileSystem
import okio.Path
import okio.Path.Companion.toOkioPath
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class HalImagesTest {
    @Test
    fun thumbnailsAreAskedForInAFewSizes() {
        assertEquals(256, thumbnailPx(120f))
        assertEquals(512, thumbnailPx(420f))
        assertEquals(1024, thumbnailPx(1024f))
        // Past the largest: the whole picture.
        assertNull(thumbnailPx(1500f))
    }

    @Test
    fun aThumbnailIsCachedApartFromTheWholePicture() {
        val whole = HalImage("f:1", "mac")
        // The whole picture keeps the key it always had, so its cache stays.
        assertEquals("hal-image:mac:f:1", HalImageFetcher.diskKey(whole))
        assertNotEquals(HalImageFetcher.diskKey(whole), HalImageFetcher.diskKey(HalImage("f:1", "mac", 512)))
    }

    @Test
    fun diskCacheHitLeavesSnapshotOpenUntilImageSourceCloses() = runBlocking {
        val dir = kotlin.io.path.createTempDirectory("hal-images-test").toFile()
        try {
            val cache = FakeDiskCache(dir)
            val image = HalImage("att:1", "mac-1", 512)
            val key = HalImageFetcher.diskKey(image)
            val dataFile = File(dir, "entry.data").apply { writeBytes(byteArrayOf(1, 2, 3, 4)) }
            val metaFile = File(dir, "entry.meta").apply { writeText("2.0") }
            val snapshot = FakeSnapshot(dataFile.toOkioPath(), metaFile.toOkioPath())
            cache.snapshots[key] = snapshot

            val fetcher = HalImageFetcher(
                fetchImage = { error("network fetch should not run on disk hit") },
                image = image,
                fallbackFileSystem = FileSystem.SYSTEM,
                diskCache = lazyOf(cache),
            )
            val result = fetcher.fetch() as SourceFetchResult
            assertEquals(DataSource.DISK, result.dataSource)
            assertEquals(2.0f, HalImageFetcher.scale(image), 1e-4f)
            // Snapshot must stay open while Coil decodes from ImageSource.
            assertFalse(snapshot.closed)
            result.source.close()
            assertTrue(snapshot.closed)
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun networkFetchCommitsSnapshotAndLeavesItOpenUntilSourceCloses() = runBlocking {
        val dir = kotlin.io.path.createTempDirectory("hal-images-net-test").toFile()
        try {
            val cache = FakeDiskCache(dir)
            val image = HalImage("att:2", "mac-1", 256)
            val payload = byteArrayOf(9, 8, 7, 6)
            val fetcher = HalImageFetcher(
                fetchImage = { ImageData(bytes = payload, mediaType = "image/jpeg", scale = 1.5f) },
                image = image,
                fallbackFileSystem = FileSystem.SYSTEM,
                diskCache = lazyOf(cache),
            )
            val result = fetcher.fetch() as SourceFetchResult
            assertEquals(DataSource.NETWORK, result.dataSource)
            assertEquals("image/jpeg", result.mimeType)
            assertEquals(1.5f, HalImageFetcher.scale(image), 1e-4f)
            val committed = cache.lastCommittedSnapshot!!
            assertFalse(committed.closed)
            result.source.close()
            assertTrue(committed.closed)
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun scalesMapStaysBoundedAt256After500Entries() {
        HalImageFetcher.clearScales()
        for (i in 1..500) {
            HalImageFetcher.rememberScale("hal-image:mac:img-$i", 2.0f)
        }
        assertEquals(HalImageFetcher.MAX_SCALES_ENTRIES, HalImageFetcher.scalesCount())
        // Oldest entries (1..244) evicted, newest entries (245..500) retained.
        assertEquals(1f, HalImageFetcher.scale(HalImage("img-1", "mac")), 1e-4f)
        assertEquals(1f, HalImageFetcher.scale(HalImage("img-244", "mac")), 1e-4f)
        assertEquals(2f, HalImageFetcher.scale(HalImage("img-245", "mac")), 1e-4f)
        assertEquals(2f, HalImageFetcher.scale(HalImage("img-500", "mac")), 1e-4f)
    }

    private class FakeSnapshot(
        override val data: Path,
        override val metadata: Path,
    ) : DiskCache.Snapshot {
        var closed = false
            private set

        override fun close() {
            closed = true
        }

        override fun closeAndOpenEditor(): DiskCache.Editor? = null
    }

    private class FakeDiskCache(private val dir: File) : DiskCache {
        override val maxSize: Long = 1024L * 1024L
        override val size: Long = 0L
        override val directory: Path = dir.toOkioPath()
        override val fileSystem: FileSystem = FileSystem.SYSTEM
        val snapshots = HashMap<String, FakeSnapshot>()
        var lastCommittedSnapshot: FakeSnapshot? = null

        override fun openSnapshot(key: String): DiskCache.Snapshot? = snapshots[key]

        override fun openEditor(key: String): DiskCache.Editor {
            val safe = key.replace(':', '_').replace('@', '_')
            val dataPath = File(dir, "$safe.data").toOkioPath()
            val metaPath = File(dir, "$safe.meta").toOkioPath()
            return object : DiskCache.Editor {
                override val data: Path = dataPath
                override val metadata: Path = metaPath

                override fun commit() {
                    snapshots[key] = FakeSnapshot(dataPath, metaPath)
                }

                override fun commitAndOpenSnapshot(): DiskCache.Snapshot {
                    val snap = FakeSnapshot(dataPath, metaPath)
                    snapshots[key] = snap
                    lastCommittedSnapshot = snap
                    return snap
                }

                override fun abort() = Unit
            }
        }

        override fun remove(key: String): Boolean = snapshots.remove(key) != null
        override fun clear() = snapshots.clear()
        override fun shutdown() = Unit
    }
}
