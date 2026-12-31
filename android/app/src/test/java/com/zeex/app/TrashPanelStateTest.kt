package com.zeex.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class TrashPanelStateTest {
    @Test
    fun confirmingEmptyEntersPlaceholderBlocksDuplicatesAndExitsCleanlyOnSuccess() {
        val state = TrashPanelState()
        assertEquals(TrashPanelViewMode.EMPTY, state.renderState().mode)
        assertFalse(state.beginEmpty())

        val gen1 = requireNotNull(state.beginRefresh())
        assertTrue(state.applyListResult(gen1, 42))
        val populated = state.renderState()
        assertEquals(TrashPanelViewMode.ITEMS, populated.mode)
        assertTrue(populated.emptyButtonEnabled)
        assertTrue(populated.rowsVisible)
        assertFalse(populated.emptyingVisible)

        val staleGen = requireNotNull(state.beginRefresh())
        assertTrue(state.beginEmpty())
        assertTrue(state.isEmptying)
        assertFalse(state.beginEmpty())
        assertNull(state.beginRefresh())
        assertFalse(state.applyListResult(staleGen, 42))

        val emptying = state.renderState()
        assertEquals(TrashPanelViewMode.EMPTYING, emptying.mode)
        assertFalse(emptying.emptyButtonEnabled)
        assertFalse(emptying.rowsVisible)
        assertTrue(emptying.emptyingVisible)
        assertFalse(emptying.emptyViewVisible)

        state.finishEmpty(succeeded = true)
        assertFalse(state.isEmptying)
        val afterSuccess = state.renderState()
        assertEquals(TrashPanelViewMode.EMPTY, afterSuccess.mode)
        assertFalse(afterSuccess.emptyButtonEnabled)
        assertFalse(afterSuccess.rowsVisible)
        assertFalse(afterSuccess.emptyingVisible)
        assertTrue(afterSuccess.emptyViewVisible)

        val postGen = requireNotNull(state.beginRefresh())
        assertTrue(state.applyListResult(postGen, 0))
        assertEquals(TrashPanelViewMode.EMPTY, state.renderState().mode)
    }

    @Test
    fun failedEmptyExitsPlaceholderAndAllowsRefreshingRemainingRestorableItems() {
        val state = TrashPanelState()
        val initialGen = requireNotNull(state.beginRefresh())
        assertTrue(state.applyListResult(initialGen, 5))
        assertTrue(state.beginEmpty())
        assertEquals(TrashPanelViewMode.EMPTYING, state.renderState().mode)

        state.finishEmpty(succeeded = false)
        assertFalse(state.isEmptying)
        val recovered = state.renderState()
        assertEquals(TrashPanelViewMode.ITEMS, recovered.mode)
        assertTrue(recovered.emptyButtonEnabled)
        assertTrue(recovered.rowsVisible)
        assertFalse(recovered.emptyingVisible)

        val refreshGen = state.beginRefresh()
        assertNotNull(refreshGen)
        assertTrue(state.applyListResult(requireNotNull(refreshGen), 3))
        assertEquals(3, state.itemCount)
        assertEquals(TrashPanelViewMode.ITEMS, state.renderState().mode)
    }
}
