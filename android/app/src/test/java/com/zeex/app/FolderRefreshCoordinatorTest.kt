package com.zeex.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class FolderRefreshCoordinatorTest {
    @Test
    fun returningFromSettingsAfterDisablingPcAccessReloadsFolder() {
        val coordinator = FolderRefreshCoordinator()

        val opened =
            coordinator.onOverlayChanged(
                open = true,
                refreshFolder = false,
                storageAllowed = true,
                pcAccessEnabled = false,
            )
        assertFalse(opened.observePcAccess)
        assertEquals(FolderRefreshAction.NONE, opened.refresh)

        val enabled =
            coordinator.onAccessChanged(
                overlayOpen = true,
                storageAllowed = true,
                pcAccessEnabled = true,
            )
        assertFalse(enabled.observePcAccess)
        assertEquals(FolderRefreshAction.NONE, enabled.refresh)

        val disabled =
            coordinator.onAccessChanged(
                overlayOpen = true,
                storageAllowed = true,
                pcAccessEnabled = false,
            )
        assertFalse(disabled.observePcAccess)
        assertEquals(FolderRefreshAction.NONE, disabled.refresh)

        val returned =
            coordinator.onOverlayChanged(
                open = false,
                refreshFolder = true,
                storageAllowed = true,
                pcAccessEnabled = false,
            )
        assertFalse(returned.observePcAccess)
        assertFalse(returned.pollImmediately)
        assertEquals(FolderRefreshAction.RELOAD, returned.refresh)
    }

    @Test
    fun returningFromSettingsWithPcAccessEnabledReloadsWithoutDuplicateImmediatePoll() {
        val coordinator = FolderRefreshCoordinator()
        coordinator.onOverlayChanged(
            open = true,
            refreshFolder = false,
            storageAllowed = true,
            pcAccessEnabled = true,
        )

        val returned =
            coordinator.onOverlayChanged(
                open = false,
                refreshFolder = true,
                storageAllowed = true,
                pcAccessEnabled = true,
            )
        assertTrue(returned.observePcAccess)
        assertFalse(returned.pollImmediately)
        assertEquals(FolderRefreshAction.RELOAD, returned.refresh)
    }

    @Test
    fun closingNestedQrOverlayWhileSettingsRemainsOpenDefersFolderReload() {
        val coordinator = FolderRefreshCoordinator()
        coordinator.onOverlayChanged(
            open = true,
            refreshFolder = false,
            storageAllowed = true,
            pcAccessEnabled = true,
        )

        val qrClosed =
            coordinator.onOverlayChanged(
                open = true,
                refreshFolder = true,
                storageAllowed = true,
                pcAccessEnabled = true,
            )
        assertFalse(qrClosed.observePcAccess)
        assertEquals(FolderRefreshAction.NONE, qrClosed.refresh)

        val settingsClosed =
            coordinator.onOverlayChanged(
                open = false,
                refreshFolder = true,
                storageAllowed = true,
                pcAccessEnabled = false,
            )
        assertEquals(FolderRefreshAction.RELOAD, settingsClosed.refresh)
    }

    @Test
    fun closingUnmodifiedViewerChecksPendingRemoteChanges() {
        val coordinator = FolderRefreshCoordinator()
        coordinator.onOverlayChanged(
            open = true,
            refreshFolder = false,
            storageAllowed = true,
            pcAccessEnabled = false,
        )

        val returned =
            coordinator.onOverlayChanged(
                open = false,
                refreshFolder = false,
                storageAllowed = true,
                pcAccessEnabled = false,
            )
        assertFalse(returned.observePcAccess)
        assertEquals(FolderRefreshAction.CHECK_CHANGED, returned.refresh)
    }

    @Test
    fun disablingPcAccessWhileFolderVisibleDrainsFinalPendingChanges() {
        val coordinator = FolderRefreshCoordinator()

        val started =
            coordinator.onAccessChanged(
                overlayOpen = false,
                storageAllowed = true,
                pcAccessEnabled = true,
            )
        assertTrue(started.observePcAccess)
        assertTrue(started.pollImmediately)
        assertEquals(FolderRefreshAction.NONE, started.refresh)

        val stopped =
            coordinator.onAccessChanged(
                overlayOpen = false,
                storageAllowed = true,
                pcAccessEnabled = false,
            )
        assertFalse(stopped.observePcAccess)
        assertFalse(stopped.pollImmediately)
        assertEquals(FolderRefreshAction.CHECK_CHANGED, stopped.refresh)
    }

    @Test
    fun deniedStorageSuppressesObservationAndRefresh() {
        val coordinator = FolderRefreshCoordinator()
        coordinator.onOverlayChanged(
            open = true,
            refreshFolder = false,
            storageAllowed = true,
            pcAccessEnabled = true,
        )

        val returned =
            coordinator.onOverlayChanged(
                open = false,
                refreshFolder = true,
                storageAllowed = false,
                pcAccessEnabled = false,
            )
        assertFalse(returned.observePcAccess)
        assertEquals(FolderRefreshAction.NONE, returned.refresh)
    }
}
