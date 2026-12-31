package com.zeex.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class TransferProgressBarTest {
    @Test
    fun parsesActiveRunningSnapshotAndShowsBanner() {
        val parsed =
            checkNotNull(
                TransferProgressSnapshot(
                    transferId = "transfer-7",
                    status = "running",
                    headline = "Copying video.mp4",
                    detail = "128 MB / 256 MB · 50%",
                    percent = 50,
                    indeterminate = false,
                    canCancel = true,
                    accessibleStatus = "Copying video.mp4. 128 MB / 256 MB · 50%",
                ).normalized(),
            )
        assertEquals("transfer-7", parsed.transferId)
        assertEquals(50, parsed.percent)
        assertTrue(parsed.isActive)
        assertFalse(parsed.isTerminal)
        assertTrue(TransferProgressPolicy.shouldShowBanner(parsed))
        assertFalse(
            TransferProgressPolicy.shouldConsumeTerminalResult(
                trackedTransferId = "transfer-7",
                snapshot = parsed,
                lastConsumedId = null,
            ),
        )
    }

    @Test
    fun clampsOutOfRangePercentAndHandlesScanningAndInvalidInput() {
        val scanning =
            checkNotNull(
                TransferProgressSnapshot(
                    transferId = "transfer-8",
                    status = "scanning",
                    headline = "Preparing copy...",
                    detail = "Calculating size...",
                    percent = null,
                    indeterminate = true,
                    canCancel = true,
                    accessibleStatus = "Preparing copy",
                ).normalized(),
            )
        assertNull(scanning.percent)
        assertTrue(scanning.indeterminate)
        assertTrue(scanning.isActive)
        assertTrue(TransferProgressPolicy.shouldShowBanner(scanning))

        val clamped =
            checkNotNull(
                TransferProgressSnapshot(
                    transferId = "transfer-8b",
                    status = "running",
                    headline = "Copying",
                    detail = "",
                    percent = 145,
                    indeterminate = false,
                    canCancel = true,
                    accessibleStatus = "",
                ).normalized(),
            )
        assertEquals(100, clamped.percent)
        assertNull(
            TransferProgressSnapshot(
                transferId = "",
                status = "running",
                headline = "",
                detail = "",
                percent = 0,
                indeterminate = false,
                canCancel = false,
                accessibleStatus = "",
            ).normalized(),
        )
    }

    @Test
    fun consumesTerminalAndConflictResultsOnceForTrackedTransfer() {
        val completed =
            TransferProgressSnapshot(
                transferId = "transfer-9",
                status = "completed",
                headline = "Copying done",
                detail = "10 MB / 10 MB · 100%",
                percent = 100,
                indeterminate = false,
                canCancel = false,
                accessibleStatus = "done",
            )
        assertFalse(TransferProgressPolicy.shouldShowBanner(completed))
        assertTrue(
            TransferProgressPolicy.shouldConsumeTerminalResult(
                trackedTransferId = "transfer-9",
                snapshot = completed,
                lastConsumedId = null,
            ),
        )
        assertFalse(
            TransferProgressPolicy.shouldConsumeTerminalResult(
                trackedTransferId = "transfer-9",
                snapshot = completed,
                lastConsumedId = "transfer-9",
            ),
        )
        assertFalse(
            TransferProgressPolicy.shouldConsumeTerminalResult(
                trackedTransferId = "transfer-10",
                snapshot = completed,
                lastConsumedId = null,
            ),
        )
        val paused = completed.copy(status = "paused_for_conflict")
        assertTrue(
            TransferProgressPolicy.shouldConsumeTerminalResult(
                trackedTransferId = "transfer-9",
                snapshot = paused,
                lastConsumedId = null,
            ),
        )
    }

    @Test
    fun classifiesCancelledRollbackNotice() {
        assertFalse(TransferProgressPolicy.describeCancelledNotice(0L, 0L))
        assertTrue(TransferProgressPolicy.describeCancelledNotice(2L, 0L))
        assertTrue(TransferProgressPolicy.describeCancelledNotice(0L, 1L))
    }
}
