package com.zeex.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ThumbnailSlotFitTest {
    @Test
    fun aspectFitPreservesFullExtentAcrossAspectRatiosWithoutCropping() {
        val slot = AspectFitBox(10f, 20f, 56f, 56f)

        val square = requireNotNull(ThumbnailSlotRenderer.computeAspectFitBox(slot, 400, 400))
        assertEquals(56f, square.width, EPSILON)
        assertEquals(56f, square.height, EPSILON)
        assertEquals(10f, square.left, EPSILON)
        assertEquals(20f, square.top, EPSILON)

        val wide = requireNotNull(ThumbnailSlotRenderer.computeAspectFitBox(slot, 1600, 900))
        assertEquals(56f, wide.width, EPSILON)
        assertEquals(31.5f, wide.height, EPSILON)
        assertEquals(10f, wide.left, EPSILON)
        assertTrue(wide.top > slot.top && wide.top + wide.height < slot.top + slot.height)

        val tall = requireNotNull(ThumbnailSlotRenderer.computeAspectFitBox(slot, 600, 1400))
        assertEquals(24f, tall.width, EPSILON)
        assertEquals(56f, tall.height, EPSILON)
        assertEquals(20f, tall.top, EPSILON)
        assertTrue(tall.left > slot.left && tall.left + tall.width < slot.left + slot.width)

        val banner = requireNotNull(ThumbnailSlotRenderer.computeAspectFitBox(slot, 4000, 400))
        assertEquals(56f, banner.width, EPSILON)
        assertEquals(5.6f, banner.height, EPSILON)

        assertNull(ThumbnailSlotRenderer.computeAspectFitBox(slot, 0, 100))
        assertNull(ThumbnailSlotRenderer.computeAspectFitBox(slot, 100, 0))
    }

    @Test
    fun requestedPixelsScaleWithDensityAndStayBoundedInBuckets() {
        assertEquals(128, requestedThumbnailPixels(56, 1.0f))
        assertEquals(128, requestedThumbnailPixels(56, 2.0f))
        assertEquals(160, requestedThumbnailPixels(56, 2.625f))
        assertEquals(192, requestedThumbnailPixels(56, 3.0f))
        assertEquals(192, requestedThumbnailPixels(84, 3.0f))
    }

    @Test
    fun cornerBadgeFitsBottomRightWithoutObscuringCenterFrame() {
        val slot = AspectFitBox(10f, 20f, 56f, 56f)
        val badge = requireNotNull(ThumbnailSlotRenderer.computeCornerBadgeBox(slot))
        assertTrue(badge.left >= slot.left && badge.left + badge.width <= slot.left + slot.width)
        assertTrue(badge.top >= slot.top && badge.top + badge.height <= slot.top + slot.height)
        assertTrue(badge.left > slot.left + slot.width / 2f)
        assertTrue(badge.top > slot.top + slot.height / 2f)
        assertTrue(badge.width in 18f..28f)
        assertTrue((badge.width * badge.height) / (slot.width * slot.height) < 0.20f)
        assertNull(ThumbnailSlotRenderer.computeCornerBadgeBox(AspectFitBox(0f, 0f, 16f, 16f)))
    }

    private companion object {
        const val EPSILON = 0.05f
    }
}
