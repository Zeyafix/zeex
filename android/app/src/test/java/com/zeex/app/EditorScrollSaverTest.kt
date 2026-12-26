package com.zeex.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class EditorScrollSaverTest {
    private val pending = mutableListOf<Runnable>()
    private val writes = mutableListOf<SavedTextViewport>()
    private var current: SavedTextViewport? = SavedTextViewport(2, 4, 0, emptyList(), false)
    private val saver =
        EditorScrollSaver(
            postDelayed = { task, delay ->
                assertEquals(250L, delay)
                pending.add(task)
            },
            removeCallbacks = { task -> pending.remove(task) },
            viewport = { current },
        ).apply {
            onSettled = { writes.add(it) }
        }

    private fun settle() {
        val tasks = pending.toList()
        pending.clear()
        tasks.forEach(Runnable::run)
    }

    @Test
    fun rapidForegroundScrollWritesOnlyTheLastViewportWithoutPausing() {
        repeat(120) { frame ->
            current = current?.copy(scrollY = frame * 10)
            saver.onScroll()
        }
        assertTrue(writes.isEmpty())
        assertEquals(1, pending.size)
        settle()
        assertEquals(1190, writes.single().scrollY)
    }

    @Test
    fun backgroundSnapshotTakesTheLatestPositionImmediatelyAndCancelsTheTimer() {
        current = current?.copy(scrollY = 680)
        saver.onScroll()
        assertEquals(current, saver.captureNow())
        settle()
        assertTrue(writes.isEmpty())
        current = current?.copy(scrollY = 320)
        saver.onScroll()
        settle()
        assertEquals(320, writes.single().scrollY)
    }

    @Test
    fun closingAnEditorCancelsItsWriteBeforeAnotherTabOpens() {
        saver.onScroll()
        saver.cancel()
        current = current?.copy(scrollY = 900)
        settle()
        assertTrue(writes.isEmpty())
    }

    @Test
    fun unavailableEditorDoesNotOverwriteTheLastSavedPosition() {
        saver.onScroll()
        current = null
        settle()
        assertTrue(writes.isEmpty())
    }
}
