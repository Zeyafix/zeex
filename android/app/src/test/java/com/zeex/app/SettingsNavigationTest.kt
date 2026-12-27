package com.zeex.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class SettingsNavigationTest {
    @Test
    fun generalSettingsOpensAndReturnsCleanly() {
        val router = SettingsOverlayRouter()
        assertFalse(router.anyOpen)

        router.open(SettingsDestination.General)
        assertTrue(router.settingsOpen)
        assertFalse(router.pcAccessOpen)
        assertFalse(router.qrScannerOpen)
        assertTrue(router.anyOpen)

        assertTrue(router.markClosed(SettingsScreenKind.Settings))
        assertFalse(router.anyOpen)
    }

    @Test
    fun pcAccessAndQrScannerReturnInOrderWithoutPrematureFolderRefresh() {
        val router = SettingsOverlayRouter()
        router.open(SettingsDestination.PcAccess)
        assertTrue(router.pcAccessOpen)
        assertFalse(router.settingsOpen)
        assertFalse(router.pcAccessObscured)

        router.openQrScanner()
        assertTrue(router.pcAccessOpen)
        assertTrue(router.qrScannerOpen)
        assertTrue(router.pcAccessObscured)

        assertFalse(router.markClosed(SettingsScreenKind.QrScanner))
        assertTrue(router.pcAccessOpen)
        assertFalse(router.qrScannerOpen)
        assertFalse(router.pcAccessObscured)

        assertTrue(router.markClosed(SettingsScreenKind.PcAccess))
        assertFalse(router.anyOpen)
    }

    @Test
    fun switchingBetweenSettingsAndPcAccessIsMutuallyExclusive() {
        val router = SettingsOverlayRouter()
        router.open(SettingsDestination.General)
        assertTrue(router.settingsOpen)

        router.open(SettingsDestination.PcAccess)
        assertFalse(router.settingsOpen)
        assertTrue(router.pcAccessOpen)

        router.openQrScanner()
        assertTrue(router.qrScannerOpen)

        router.open(SettingsDestination.General)
        assertTrue(router.settingsOpen)
        assertFalse(router.pcAccessOpen)
        assertFalse(router.qrScannerOpen)
    }

    @Test
    fun handleBackAndSnapshotRestorePreserveSeparateScreens() {
        val router = SettingsOverlayRouter()
        router.open(SettingsDestination.PcAccess)
        router.openQrScanner()
        val snap = router.snapshot()
        assertEquals(
            SettingsOverlaySnapshot(settingsOpen = false, pcAccessOpen = true, qrScannerOpen = true),
            snap,
        )

        val restored = SettingsOverlayRouter()
        restored.restore(snap)
        assertEquals(SettingsBackResult.ReturnedToPcAccess, restored.handleBack())
        assertTrue(restored.pcAccessOpen)
        assertFalse(restored.qrScannerOpen)
        assertEquals(SettingsBackResult.ClosedToPrevious, restored.handleBack())
        assertFalse(restored.anyOpen)
        assertEquals(SettingsBackResult.NotHandled, restored.handleBack())
    }
}
