package com.zeex.app

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ThumbnailCacheSectionTest {
    @Test
    fun formatCacheBytesCoversAllMagnitudeRanges() {
        assertEquals("0 B", formatCacheBytes(0L))
        assertEquals("0 B", formatCacheBytes(-42L))
        assertEquals("512 B", formatCacheBytes(512L))
        assertEquals("1.5 KiB", formatCacheBytes(1536L))
        assertEquals("12.5 MiB", formatCacheBytes(13_107_200L))
        assertEquals("1.5 GiB", formatCacheBytes(1_610_612_736L))
    }

    @Test
    fun formatCacheLimitUsesWholeUnitsForPresets() {
        assertEquals("16 MiB", formatCacheLimit(16L * 1024L * 1024L))
        assertEquals("128 MiB", formatCacheLimit(128L * 1024L * 1024L))
        assertEquals("1 GiB", formatCacheLimit(1024L * 1024L * 1024L))
        assertEquals("1.5 MiB", formatCacheLimit(1_572_864L))
        assertEquals(7, THUMBNAIL_CACHE_PRESETS_BYTES.size)
        assertTrue(THUMBNAIL_CACHE_PRESETS_BYTES.contains(ThumbnailDiskCacheStatus.DEFAULT_MAX_BYTES))
    }

    @Test
    fun normalizesStatusBoundsAndHandlesNullJson() {
        val parsed =
            ThumbnailDiskCacheStatus.normalized(
                enabled = false,
                usedBytes = -10L,
                maxBytes = 0L,
                entryCount = -3L,
            )
        assertEquals(
            ThumbnailDiskCacheStatus(
                enabled = false,
                usedBytes = 0L,
                maxBytes = 1L,
                entryCount = 0L,
            ),
            parsed,
        )
        assertFalse(parsed.enabled)
        assertNull(ThumbnailDiskCacheStatus.from(null))
    }

    @Test
    fun premultiplyIfTransparentLeavesOpaqueUnchangedAndScalesPartialAlpha() {
        val opaque = byteArrayOf(100, 150.toByte(), 200.toByte(), 255.toByte())
        assertArrayEquals(opaque, AndroidVideoThumbnailExtractor.premultiplyIfTransparent(opaque))

        val mixed =
            byteArrayOf(
                200.toByte(),
                100,
                50,
                0,
                200.toByte(),
                100,
                50,
                128.toByte(),
                200.toByte(),
                100,
                50,
                255.toByte(),
            )
        val premultiplied = AndroidVideoThumbnailExtractor.premultiplyIfTransparent(mixed)
        assertEquals(0, premultiplied[0].toInt() and 0xFF)
        assertEquals(0, premultiplied[3].toInt() and 0xFF)
        assertEquals(100, premultiplied[4].toInt() and 0xFF)
        assertEquals(50, premultiplied[5].toInt() and 0xFF)
        assertEquals(25, premultiplied[6].toInt() and 0xFF)
        assertEquals(128, premultiplied[7].toInt() and 0xFF)
        assertEquals(200, premultiplied[8].toInt() and 0xFF)
        assertEquals(100, premultiplied[9].toInt() and 0xFF)
        assertEquals(50, premultiplied[10].toInt() and 0xFF)
        assertEquals(255, premultiplied[11].toInt() and 0xFF)
    }
}
