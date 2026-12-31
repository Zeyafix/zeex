package com.zeex.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Test

class TabOverviewTransitionTest {
    @Test
    fun portraitExpandPreservesThreeByFourAspectRatioWithTopStartAnchoring() {
        val tile = TransitionBox(left = 24f, top = 160f, right = 174f, bottom = 360f)
        val viewport = TransitionBox(left = 0f, top = 120f, right = 360f, bottom = 880f)
        val geometry =
            TabTransitionGeometry(
                fromBox = tile,
                toBox = viewport,
                bitmapWidth = 288,
                bitmapHeight = 384,
                anchor = PreviewContentAnchor.TOP_START,
                startCornerRadiusPx = 20f,
                endCornerRadiusPx = 0f,
            )

        for (progress in listOf(0f, 0.25f, 0.5f, 0.85f, 0.99f, 1f)) {
            val frame = requireNotNull(computeTabTransitionFrame(geometry, progress))
            assertEquals(THREE_BY_FOUR, frame.bitmapBox.width / frame.bitmapBox.height, ASPECT_EPSILON)
            assertEquals(frame.clipBox.left, frame.bitmapBox.left, COORD_EPSILON)
            assertEquals(frame.clipBox.top, frame.bitmapBox.top, COORD_EPSILON)
            assertEquals(frame.clipBox.width, frame.bitmapBox.width, COORD_EPSILON)
        }

        val startFrame = requireNotNull(computeTabTransitionFrame(geometry, 0f))
        assertEquals(tile, startFrame.clipBox)
        assertEquals(tile, startFrame.bitmapBox)
        assertEquals(20f, startFrame.cornerRadiusPx, COORD_EPSILON)

        val endFrame = requireNotNull(computeTabTransitionFrame(geometry, 1f))
        assertEquals(viewport, endFrame.clipBox)
        assertEquals(360f, endFrame.bitmapBox.width, COORD_EPSILON)
        assertEquals(480f, endFrame.bitmapBox.height, COORD_EPSILON)
        assertEquals(0f, endFrame.cornerRadiusPx, COORD_EPSILON)
    }

    @Test
    fun portraitShrinkAndImageCenterAnchorPreserveAspectRatio() {
        val viewport = TransitionBox(left = 0f, top = 120f, right = 360f, bottom = 880f)
        val tile = TransitionBox(left = 24f, top = 160f, right = 174f, bottom = 360f)
        val shrinkGeometry =
            TabTransitionGeometry(
                fromBox = viewport,
                toBox = tile,
                bitmapWidth = 288,
                bitmapHeight = 384,
                anchor = PreviewContentAnchor.CENTER,
                startCornerRadiusPx = 0f,
                endCornerRadiusPx = 20f,
            )

        val start = requireNotNull(computeTabTransitionFrame(shrinkGeometry, 0f))
        assertEquals(THREE_BY_FOUR, start.bitmapBox.width / start.bitmapBox.height, ASPECT_EPSILON)
        assertEquals(0f, start.bitmapBox.left, COORD_EPSILON)
        assertEquals(260f, start.bitmapBox.top, COORD_EPSILON)
        assertEquals(740f, start.bitmapBox.bottom, COORD_EPSILON)
        assertEquals(0f, start.cornerRadiusPx, COORD_EPSILON)

        val mid = requireNotNull(computeTabTransitionFrame(shrinkGeometry, 0.5f))
        assertEquals(THREE_BY_FOUR, mid.bitmapBox.width / mid.bitmapBox.height, ASPECT_EPSILON)
        assertEquals(10f, mid.cornerRadiusPx, COORD_EPSILON)

        val end = requireNotNull(computeTabTransitionFrame(shrinkGeometry, 1f))
        assertEquals(tile, end.clipBox)
        assertEquals(tile, end.bitmapBox)
        assertEquals(20f, end.cornerRadiusPx, COORD_EPSILON)
    }

    @Test
    fun landscapeViewportPreservesAspectRatioForFolderAndImageAnchors() {
        val landscape = TransitionBox(left = 0f, top = 64f, right = 1200f, bottom = 764f)

        val folderBox =
            requireNotNull(
                fitPreviewBitmapBox(landscape, 288, 384, previewAnchorForViewKind("folder")),
            )
        assertEquals(THREE_BY_FOUR, folderBox.width / folderBox.height, ASPECT_EPSILON)
        assertEquals(0f, folderBox.left, COORD_EPSILON)
        assertEquals(64f, folderBox.top, COORD_EPSILON)
        assertEquals(525f, folderBox.width, COORD_EPSILON)
        assertEquals(700f, folderBox.height, COORD_EPSILON)

        val imageBox =
            requireNotNull(
                fitPreviewBitmapBox(landscape, 288, 384, previewAnchorForViewKind("image")),
            )
        assertEquals(THREE_BY_FOUR, imageBox.width / imageBox.height, ASPECT_EPSILON)
        assertEquals(337.5f, imageBox.left, COORD_EPSILON)
        assertEquals(64f, imageBox.top, COORD_EPSILON)
        assertEquals(525f, imageBox.width, COORD_EPSILON)
        assertEquals(700f, imageBox.height, COORD_EPSILON)

        assertNull(fitPreviewBitmapBox(TransitionBox(0f, 0f, 0f, 100f), 288, 384, PreviewContentAnchor.TOP_START))
        assertNull(fitPreviewBitmapBox(landscape, 0, 384, PreviewContentAnchor.TOP_START))
    }

    @Test
    fun overlayCoordinateOriginSubtractsFitsSystemWindowsPaddingInsets() {
        val viewInWindow = TransitionBox(left = 12f, top = 240f, right = 936f, bottom = 2274f)
        val local =
            offsetBoxToContentOrigin(
                viewWindowBox = viewInWindow,
                parentWindowX = 0,
                parentWindowY = 0,
                parentPaddingLeft = 12,
                parentPaddingTop = 96,
            )
        assertEquals(TransitionBox(left = 0f, top = 144f, right = 924f, bottom = 2178f), local)
    }

    @Test
    fun contentRectMemoryTracksEachViewKindAndResetsWhenOverlayResizes() {
        val memory = TabContentRectMemory<TransitionBox>()
        val folderBox = TransitionBox(0f, 144f, 924f, 2178f)
        val editorBox = TransitionBox(0f, 144f, 1080f, 2178f)
        val viewerBox = TransitionBox(0f, 144f, 1080f, 1980f)

        memory.record("folder", folderBox, 1080, 2178)
        memory.record("text", editorBox, 1080, 2178)
        memory.record("image", viewerBox, 1080, 2178)

        assertEquals(folderBox, memory.get("folder", 1080, 2178))
        assertEquals(editorBox, memory.get("text", 1080, 2178))
        assertEquals(viewerBox, memory.get("image", 1080, 2178))

        assertNull(memory.get("folder", 2178, 1080))
        assertNull(memory.get("text", 2178, 1080))
        memory.record("text", editorBox, 2178, 1080)
        assertNotNull(memory.get("text", 2178, 1080))

        memory.clear()
        assertNull(memory.get("text", 2178, 1080))
    }

    private companion object {
        const val THREE_BY_FOUR = 0.75f
        const val ASPECT_EPSILON = 0.002f
        const val COORD_EPSILON = 0.1f
    }
}
