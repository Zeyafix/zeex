package com.zeex.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SettingsNavigationTest {
    @Test
    fun generalSettingsOpensAndReturnsCleanly() {
        val router = SettingsOverlayRouter()
        assertFalse(router.anyOpen)

        router.open(SettingsDestination.General)
        assertTrue(router.settingsOpen)
        assertNull(router.settingsCategory)
        assertFalse(router.pcAccessOpen)
        assertFalse(router.qrScannerOpen)
        assertTrue(router.anyOpen)

        assertTrue(router.markClosed(SettingsScreenKind.Settings))
        assertFalse(router.anyOpen)
        assertNull(router.settingsCategory)
    }

    @Test
    fun categorySubScreensReturnToHubBeforeClosingSettings() {
        val router = SettingsOverlayRouter()
        router.open(SettingsDestination.General)

        for (category in SettingsCategory.entries) {
            router.openCategory(category)
            assertTrue(router.settingsOpen)
            assertEquals(category, router.settingsCategory)
            assertFalse(router.pcAccessOpen)

            assertEquals(SettingsBackResult.ReturnedToSettingsHub, router.handleBack())
            assertTrue(router.settingsOpen)
            assertNull(router.settingsCategory)
            assertTrue(router.anyOpen)
        }

        assertEquals(SettingsBackResult.ClosedToPrevious, router.handleBack())
        assertFalse(router.anyOpen)
        assertEquals(SettingsBackResult.NotHandled, router.handleBack())
    }

    @Test
    fun snapshotAndRestorePreserveActiveAppearanceSubScreenAcrossRecreation() {
        val router = SettingsOverlayRouter()
        router.open(SettingsDestination.General)
        router.openCategory(SettingsCategory.Appearance)

        val snap = router.snapshot()
        assertEquals(
            SettingsOverlaySnapshot(
                settingsOpen = true,
                settingsCategory = SettingsCategory.Appearance,
                pcAccessOpen = false,
                qrScannerOpen = false,
            ),
            snap,
        )

        val restored = SettingsOverlayRouter()
        restored.restore(snap)
        assertTrue(restored.settingsOpen)
        assertEquals(SettingsCategory.Appearance, restored.settingsCategory)
        assertEquals(SettingsBackResult.ReturnedToSettingsHub, restored.handleBack())
        assertTrue(restored.settingsOpen)
        assertNull(restored.settingsCategory)
        assertEquals(SettingsBackResult.ClosedToPrevious, restored.handleBack())
        assertFalse(restored.anyOpen)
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
    fun switchingBetweenSettingsSubScreensAndPcAccessIsMutuallyExclusive() {
        val router = SettingsOverlayRouter()
        router.open(SettingsDestination.General)
        router.openCategory(SettingsCategory.ThumbnailCache)
        assertTrue(router.settingsOpen)
        assertEquals(SettingsCategory.ThumbnailCache, router.settingsCategory)

        router.open(SettingsDestination.PcAccess)
        assertFalse(router.settingsOpen)
        assertNull(router.settingsCategory)
        assertTrue(router.pcAccessOpen)

        router.openQrScanner()
        assertTrue(router.qrScannerOpen)

        router.open(SettingsDestination.General)
        assertTrue(router.settingsOpen)
        assertNull(router.settingsCategory)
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
            SettingsOverlaySnapshot(
                settingsOpen = false,
                settingsCategory = null,
                pcAccessOpen = true,
                qrScannerOpen = true,
            ),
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
