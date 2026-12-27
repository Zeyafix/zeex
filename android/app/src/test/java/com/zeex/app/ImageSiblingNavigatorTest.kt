package com.zeex.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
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

    private companion object {
        const val VIEWPORT_WIDTH = 1080
        const val GESTURE_INSET = 48
        const val MIN_ZONE_PX = 48f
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
    }
}
