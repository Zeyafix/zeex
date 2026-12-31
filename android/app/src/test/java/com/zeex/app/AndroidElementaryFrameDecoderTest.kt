package com.zeex.app

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.nio.ByteBuffer

class AndroidElementaryFrameDecoderTest {
    @Test
    fun computeScaledSizePreservesAspectRatioWithinBounds() {
        assertEquals(160 to 90, computeScaledThumbnailSize(640, 360, 160))
        assertEquals(90 to 160, computeScaledThumbnailSize(360, 640, 160))
        assertEquals(64 to 48, computeScaledThumbnailSize(64, 48, 160))
        assertNull(computeScaledThumbnailSize(0, 360, 160))
        assertNull(computeScaledThumbnailSize(640, -1, 160))
        assertNull(computeScaledThumbnailSize(640, 360, 0))
    }

    @Test
    fun splitAnnexBCsdSeparatesAvcSpsAndPpsAndKeepsOtherCodecsCombined() {
        val sps = byteArrayOf(0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1E)
        val ppsShort = byteArrayOf(0, 0, 1, 0x68, 0xEB.toByte(), 0xE3.toByte())
        val avcConfig = sps + ppsShort
        val split = splitAnnexBCsd(avcConfig, "video/avc")
        assertArrayEquals(sps, split.csd0)
        assertArrayEquals(byteArrayOf(0, 0, 0, 1, 0x68, 0xEB.toByte(), 0xE3.toByte()), split.csd1)

        val mpeg4Config = byteArrayOf(0, 0, 1, 0xB0.toByte(), 0x01, 0, 0, 1, 0x20, 0x00)
        val mpeg4Split = splitAnnexBCsd(mpeg4Config, "video/mp4v-es")
        assertArrayEquals(mpeg4Config, mpeg4Split.csd0)
        assertNull(mpeg4Split.csd1)

        val emptySplit = splitAnnexBCsd(ByteArray(0), "video/avc")
        assertNull(emptySplit.csd0)
        assertNull(emptySplit.csd1)
    }

    @Test
    fun packYuv420FrameHandlesPlanarAndSemiPlanarStridesAndCropRect() {
        val paddedW = 8
        val paddedH = 6
        val y = ByteArray(paddedW * paddedH) { 16.toByte() }
        for (row in 2 until 6) {
            for (col in 2 until 6) {
                y[row * paddedW + col] = 235.toByte()
            }
        }
        val u = ByteArray((paddedW / 2) * (paddedH / 2)) { 128.toByte() }
        val v = ByteArray((paddedW / 2) * (paddedH / 2)) { 128.toByte() }
        val planar =
            packYuv420Frame(
                YuvFrameSpec(
                    yBytes = y,
                    uBytes = u,
                    vBytes = v,
                    cropLeft = 2,
                    cropTop = 2,
                    cropWidth = 4,
                    cropHeight = 4,
                    yRowStride = paddedW,
                    yPixelStride = 1,
                    uvRowStride = paddedW / 2,
                    uvPixelStride = 1,
                    fullRange = false,
                    bt709 = false,
                ),
                boundPx = 64,
            )
        assertNotNull(planar)
        val buf = ByteBuffer.wrap(planar ?: ByteArray(0))
        assertEquals(4, buf.int)
        assertEquals(4, buf.int)
        val r = (planar?.get(8)?.toInt() ?: 0) and 0xFF
        val g = (planar?.get(9)?.toInt() ?: 0) and 0xFF
        val b = (planar?.get(10)?.toInt() ?: 0) and 0xFF
        val a = (planar?.get(11)?.toInt() ?: 0) and 0xFF
        assertTrue(r >= 250 && g >= 250 && b >= 250 && a == 255)

        val semiUv = ByteArray(8) { 128.toByte() }
        semiUv[0] = 90.toByte()
        semiUv[1] = 240.toByte()
        val semiV = semiUv.copyOfRange(1, semiUv.size)
        val redPacked =
            packYuv420Frame(
                YuvFrameSpec(
                    yBytes = ByteArray(16) { 81.toByte() },
                    uBytes = semiUv,
                    vBytes = semiV,
                    cropLeft = 0,
                    cropTop = 0,
                    cropWidth = 4,
                    cropHeight = 4,
                    yRowStride = 4,
                    yPixelStride = 1,
                    uvRowStride = 4,
                    uvPixelStride = 2,
                    fullRange = false,
                    bt709 = false,
                ),
                boundPx = 2,
            )
        assertNotNull(redPacked)
        val redHeader = ByteBuffer.wrap(redPacked ?: ByteArray(0))
        assertEquals(2, redHeader.int)
        assertEquals(2, redHeader.int)
        val rr = (redPacked?.get(8)?.toInt() ?: 0) and 0xFF
        val rg = (redPacked?.get(9)?.toInt() ?: 0) and 0xFF
        val rb = (redPacked?.get(10)?.toInt() ?: 0) and 0xFF
        assertTrue(rr > 200 && rg < 60 && rb < 60)
    }
}
