package com.halicarnassus.android.data

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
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
}
