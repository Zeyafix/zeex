package com.zeex.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class TextEditorSearchTest {
    @Test
    fun stepsMatchIndexWithWrapAroundAndEmptyGuard() {
        assertNull(stepSearchMatchIndex(null, 0, forward = true))
        assertNull(stepSearchMatchIndex(0, 0, forward = false))
        assertEquals(0, stepSearchMatchIndex(null, 4, forward = true))
        assertEquals(3, stepSearchMatchIndex(null, 4, forward = false))
        assertEquals(1, stepSearchMatchIndex(0, 4, forward = true))
        assertEquals(0, stepSearchMatchIndex(3, 4, forward = true))
        assertEquals(3, stepSearchMatchIndex(0, 4, forward = false))
        assertEquals(2, stepSearchMatchIndex(3, 4, forward = false))
    }

    @Test
    fun formatsCounterAndAccessibleStatusAcrossStates() {
        assertEquals("", formatSearchCounter("", 0, null, truncated = false, windowScoped = false))
        assertEquals("", formatSearchAccessibleStatus("", 0, null, truncated = false, windowScoped = false))

        assertEquals("0 / 0", formatSearchCounter("missing", 0, null, truncated = false, windowScoped = false))
        assertEquals(
            "No matches found",
            formatSearchAccessibleStatus("missing", 0, null, truncated = false, windowScoped = false),
        )
        assertEquals(
            "0 / 0 · Window",
            formatSearchCounter("missing", 0, null, truncated = false, windowScoped = true),
        )
        assertEquals(
            "No matches in current window",
            formatSearchAccessibleStatus("missing", 0, null, truncated = false, windowScoped = true),
        )

        assertEquals("2 / 5", formatSearchCounter("hi", 5, 1, truncated = false, windowScoped = false))
        assertEquals(
            "Match 2 of 5",
            formatSearchAccessibleStatus("hi", 5, 1, truncated = false, windowScoped = false),
        )
        assertEquals(
            "1 / 1000+ · Window",
            formatSearchCounter("a", 1000, 0, truncated = true, windowScoped = true),
        )
        assertEquals(
            "Match 1 of 1000+ in current window",
            formatSearchAccessibleStatus("a", 1000, 0, truncated = true, windowScoped = true),
        )
    }

    @Test
    fun adaptsHeaderAndFindBarForNarrowPhonesAndHighFontScales() {
        assertTrue(shouldUseCompactEditorHeader(screenWidthDp = 360, fontScale = 1.0f))
        assertTrue(shouldUseCompactEditorHeader(screenWidthDp = 640, fontScale = 2.0f))
        assertFalse(shouldUseCompactEditorHeader(screenWidthDp = 600, fontScale = 1.0f))

        assertTrue(shouldUseStackedFindBar(screenWidthDp = 360, fontScale = 1.0f))
        assertTrue(shouldUseStackedFindBar(screenWidthDp = 720, fontScale = 2.0f))
        assertFalse(shouldUseStackedFindBar(screenWidthDp = 720, fontScale = 1.0f))
    }

    @Test
    fun centersActiveMatchWithinVisibleViewport() {
        assertEquals(0, computeSearchScrollY(lineTop = 0, lineBottom = 40, viewportHeight = 400))
        assertEquals(320, computeSearchScrollY(lineTop = 500, lineBottom = 540, viewportHeight = 400))
    }
}
