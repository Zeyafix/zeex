package com.zeex.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ImageSiblingNavigatorTest {
    private fun queryAt(x: Float): EdgeTapQuery =
        EdgeTapQuery(
            x = x,
            width = VIEWPORT_WIDTH,
            leftInset = GESTURE_INSET,
            rightInset = GESTURE_INSET,
            minZonePx = MIN_ZONE_PX,
        )

    @Test
    fun edgeTapFiresImmediatelyOnUpAtBaseZoomAndSuppressesDragPinchAndZoomedState() {
        val recognizer = EdgeTapRecognizer()

        recognizer.onDown(x = RIGHT_EDGE_X, y = MID_Y)
        assertEquals(
            "next",
            recognizer.onUp(queryAt(RIGHT_EDGE_X), zoomFactor = BASE_ZOOM, isDraggingOrScaling = false),
        )

        recognizer.onDown(x = LEFT_EDGE_X, y = MID_Y)
        assertEquals(
            "previous",
            recognizer.onUp(queryAt(LEFT_EDGE_X), zoomFactor = BASE_ZOOM, isDraggingOrScaling = false),
        )

        recognizer.onDown(x = CENTER_X, y = MID_Y)
        assertNull(recognizer.onUp(queryAt(CENTER_X), zoomFactor = BASE_ZOOM, isDraggingOrScaling = false))

        recognizer.onDown(x = RIGHT_EDGE_X, y = MID_Y)
        assertNull(recognizer.onUp(queryAt(RIGHT_EDGE_X), zoomFactor = ZOOMED_FACTOR, isDraggingOrScaling = false))

        recognizer.onDown(x = RIGHT_EDGE_X, y = MID_Y)
        recognizer.onMove(x = DRAG_END_X, y = MID_Y, touchSlopPx = TOUCH_SLOP_PX)
        assertNull(recognizer.onUp(queryAt(DRAG_END_X), zoomFactor = BASE_ZOOM, isDraggingOrScaling = false))

        recognizer.onDown(x = RIGHT_EDGE_X, y = MID_Y)
        recognizer.onPointerDown()
        assertNull(recognizer.onUp(queryAt(RIGHT_EDGE_X), zoomFactor = BASE_ZOOM, isDraggingOrScaling = false))

        recognizer.onDown(x = INSET_EDGE_X, y = MID_Y)
        assertNull(recognizer.onUp(queryAt(INSET_EDGE_X), zoomFactor = BASE_ZOOM, isDraggingOrScaling = false))
    }

    @Test
    fun rapidStepCoalescerKeepsExactSignedOrderAcrossConsecutiveAndReversingTaps() {
        val coalescer = RapidStepCoalescer()

        assertEquals(CoalescedStep("Photos/01.jpg", STEP_ONE), coalescer.enqueue("Photos/01.jpg", "next"))
        assertEquals(CoalescedStep("Photos/01.jpg", STEP_TWO), coalescer.enqueue("Photos/01.jpg", "next"))
        assertEquals(CoalescedStep("Photos/01.jpg", STEP_THREE), coalescer.enqueue("Photos/01.jpg", "next"))
        assertEquals(CoalescedStep("Photos/01.jpg", STEP_TWO), coalescer.enqueue("Photos/01.jpg", "previous"))

        coalescer.reset()
        assertEquals(CoalescedStep("Photos/03.jpg", -STEP_ONE), coalescer.enqueue("Photos/03.jpg", "previous"))
        assertEquals(CoalescedStep("Photos/03.jpg", 0), coalescer.enqueue("Photos/03.jpg", "next"))
        assertNull(coalescer.enqueue(null, "next"))
    }

    @Test
    fun edgeFeedbackEvaluatesStepBoundaryReducedMotionAndGeometrySafely() {
        val tokens = EdgeTapFeedbackTokens()
        val controller = EdgeTapFeedbackController()

        controller.trigger(
            direction = "next",
            kind = EdgeTapFeedbackKind.STEP,
            startedAtMs = START_MS,
            tapY = MID_Y,
            reducedMotion = false,
        )
        val peak = controller.evaluate(START_MS + tokens.peakMs, tokens)
        assertNotNull(peak)
        assertEquals(tokens.stepWashAlphaPermille, peak?.washAlphaPermille)
        assertEquals(PERMILLE_FULL, peak?.badgeAlphaPermille)
        assertTrue((peak?.iconOffsetDpTenths ?: 0) > 0)
        assertNull(controller.evaluate(START_MS + tokens.durationMs, tokens))

        controller.trigger(
            direction = "previous",
            kind = EdgeTapFeedbackKind.BOUNDARY,
            startedAtMs = START_MS,
            tapY = MID_Y,
            reducedMotion = true,
        )
        val reduced = controller.evaluate(START_MS + REDUCED_MID_MS, tokens)
        assertNotNull(reduced)
        assertEquals(tokens.boundaryWashAlphaPermille, reduced?.washAlphaPermille)
        assertEquals(0, reduced?.iconOffsetDpTenths)
        assertNull(controller.evaluate(START_MS + tokens.reducedMotionDurationMs, tokens))

        val viewport =
            EdgeTapFeedbackViewport(
                width = VIEWPORT_WIDTH.toFloat(),
                height = VIEWPORT_HEIGHT,
                leftInset = GESTURE_INSET.toFloat(),
                rightInset = GESTURE_INSET.toFloat(),
                minZonePx = MIN_ZONE_PX,
                badgeSizePx = BADGE_SIZE_PX,
            )
        val leftGeom = computeEdgeTapFeedbackGeometry(viewport, "previous", CLAMP_TOP_Y)
        assertNotNull(leftGeom)
        assertTrue((leftGeom?.bandLeft ?: 0f) >= GESTURE_INSET.toFloat())
        assertTrue((leftGeom?.badgeCenterY ?: 0f) >= (leftGeom?.badgeRadius ?: 0f))

        val firstOnly =
            ImageSiblingState(
                currentPath = "a.png",
                previousPath = null,
                nextPath = "b.png",
                position = STEP_ONE,
                total = STEP_TWO,
            )
        assertEquals(
            EdgeTapFeedbackKind.BOUNDARY,
            resolveEdgeTapFeedbackKind(firstOnly, "previous", hasPendingSteps = false),
        )
        assertEquals(
            EdgeTapFeedbackKind.STEP,
            resolveEdgeTapFeedbackKind(firstOnly, "next", hasPendingSteps = false),
        )
        assertEquals(
            EdgeTapFeedbackKind.STEP,
            resolveEdgeTapFeedbackKind(firstOnly, "previous", hasPendingSteps = true),
        )
    }

    private companion object {
        const val VIEWPORT_WIDTH = 1080
        const val VIEWPORT_HEIGHT = 2000f
        const val GESTURE_INSET = 48
        const val MIN_ZONE_PX = 48f
        const val BADGE_SIZE_PX = 132f
        const val CLAMP_TOP_Y = 12f
        const val RIGHT_EDGE_X = 960f
        const val LEFT_EDGE_X = 120f
        const val CENTER_X = 540f
        const val DRAG_END_X = 900f
        const val INSET_EDGE_X = 10f
        const val MID_Y = 800f
        const val TOUCH_SLOP_PX = 24f
        const val BASE_ZOOM = 1f
        const val ZOOMED_FACTOR = 1.5f
        const val STEP_ONE = 1
        const val STEP_TWO = 2
        const val STEP_THREE = 3
        const val START_MS = 1000L
        const val REDUCED_MID_MS = 80L
        const val PERMILLE_FULL = 1000
    }
}
