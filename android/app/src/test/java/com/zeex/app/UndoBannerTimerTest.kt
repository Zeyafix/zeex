package com.zeex.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class UndoBannerTimerTest {
    private data class ScheduledTask(
        val task: Runnable,
        val runAtMs: Long,
    )

    private var nowMs = 0L
    private val scheduled = mutableListOf<ScheduledTask>()
    private var visible = false
    private var lastMessage = ""
    private var hideCount = 0

    private val timer =
        UndoBannerTimer(
            postDelayed = { task, delayMs ->
                scheduled.add(ScheduledTask(task, nowMs + delayMs))
            },
            removeCallbacks = { task ->
                scheduled.removeAll { it.task === task }
            },
            onShow = { message ->
                visible = true
                lastMessage = message
            },
            onHide = {
                visible = false
                hideCount++
            },
        )

    private fun advanceTo(targetMs: Long) {
        nowMs = targetMs
        while (true) {
            val due = scheduled.firstOrNull { it.runAtMs <= nowMs } ?: break
            scheduled.remove(due)
            due.task.run()
        }
    }

    @Test
    fun bannerRemainsVisibleBeforeFiveSecondsAndAutoDismissesAtBoundary() {
        timer.show(listOf("trash-1"), "Moved a.txt to Trash")
        assertTrue(visible)
        assertEquals(listOf("trash-1"), timer.currentItemIds)

        advanceTo(4_999L)
        assertTrue(visible)
        assertEquals(listOf("trash-1"), timer.currentItemIds)

        advanceTo(5_000L)
        assertFalse(visible)
        assertTrue(timer.currentItemIds.isEmpty())
        assertEquals(1, hideCount)
    }

    @Test
    fun consecutiveShowResetsFullTimeoutAndReplacesMessageAndItems() {
        timer.show(listOf("trash-1"), "Moved a.txt to Trash")
        advanceTo(3_000L)

        timer.show(listOf("trash-2", "trash-3"), "Moved 2 items to Trash")
        assertTrue(visible)
        assertEquals("Moved 2 items to Trash", lastMessage)
        assertEquals(listOf("trash-2", "trash-3"), timer.currentItemIds)
        assertEquals(1, scheduled.size)

        advanceTo(5_000L)
        assertTrue(visible)
        assertEquals(listOf("trash-2", "trash-3"), timer.currentItemIds)

        advanceTo(7_999L)
        assertTrue(visible)

        advanceTo(8_000L)
        assertFalse(visible)
        assertTrue(timer.currentItemIds.isEmpty())
        assertEquals(1, hideCount)
    }

    @Test
    fun undoDismissAndStopCancelPendingTimerWithoutStaleCallback() {
        timer.show(listOf("trash-1"), "Moved a.txt to Trash")
        advanceTo(1_500L)
        assertEquals(listOf("trash-1"), timer.takeForUndo())
        assertFalse(visible)
        assertTrue(timer.currentItemIds.isEmpty())
        assertTrue(scheduled.isEmpty())
        advanceTo(10_000L)
        assertEquals(1, hideCount)

        timer.show(listOf("trash-2"), "Moved b.txt to Trash")
        advanceTo(12_000L)
        timer.clear()
        assertFalse(visible)
        assertTrue(timer.currentItemIds.isEmpty())
        assertTrue(scheduled.isEmpty())
        advanceTo(20_000L)
        assertEquals(2, hideCount)
    }

    @Test
    fun customTimeoutFromStyleIsRespectedAndNonPositiveValuesIgnored() {
        timer.timeoutMs = 0L
        assertEquals(5_000L, timer.timeoutMs)
        timer.timeoutMs = -100L
        assertEquals(5_000L, timer.timeoutMs)
        timer.timeoutMs = 7_500L
        timer.show(listOf("trash-1"), "Moved a.txt to Trash")
        advanceTo(7_499L)
        assertTrue(visible)
        advanceTo(7_500L)
        assertFalse(visible)
    }
}
