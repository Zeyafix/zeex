package com.zeex.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class FolderScrollRestoreTest {
    @Test
    fun tabViewCacheScopesFolderScrollByVolumeAndPathAndIsolatesTabs() {
        val cache = TabViewCache()
        assertTrue(cache.saveFolderScroll("tab-1", ScopedFolderScroll("primary", "", 15, -8)))
        assertFalse(cache.saveFolderScroll("tab-1", ScopedFolderScroll("primary", "", 15, -8)))
        assertEquals(15 to -8, cache.getFolderScroll("tab-1", "primary", ""))
        assertNull(cache.getFolderScroll("tab-1", "primary", "Sub"))
        assertNull(cache.getFolderScroll("tab-1", "sd-card", ""))

        assertTrue(cache.saveFolderScroll("tab-2", ScopedFolderScroll("sd-card", "Videos/2026", 44, -12)))
        assertEquals(44 to -12, cache.getFolderScroll("tab-2", "sd-card", "Videos/2026"))
        assertNull(cache.getFolderScroll("tab-2", "primary", "Videos/2026"))
        assertEquals(15 to -8, cache.getFolderScroll("tab-1", "primary", ""))

        assertTrue(cache.saveFolderScroll("tab-1", ScopedFolderScroll("primary", "", 0, 0)))
        assertNull(cache.getFolderScroll("tab-1", "primary", ""))

        cache.retainTabs(setOf("tab-2"))
        assertEquals(44 to -12, cache.getFolderScroll("tab-2", "sd-card", "Videos/2026"))
        cache.forgetTab("tab-2")
        assertNull(cache.getFolderScroll("tab-2", "sd-card", "Videos/2026"))
    }

    @Test
    fun decodeScopedFolderScrollAcceptsRootAndSubfoldersAndSkipsLegacyUnscopedEntries() {
        assertEquals(
            ScopedFolderScroll("primary", "", 12, -6),
            decodeScopedFolderScroll("primary", "", 12, -6),
        )
        assertEquals(
            ScopedFolderScroll("sd-card", "Photos/Trip", 30, 0),
            decodeScopedFolderScroll("sd-card", "Photos/Trip", 30, 0),
        )
        assertNull(decodeScopedFolderScroll(null, "Sub", 77, -20))
        assertNull(decodeScopedFolderScroll("", "Sub", 77, -20))
        assertNull(decodeScopedFolderScroll("primary", null, 77, -20))
        assertNull(decodeScopedFolderScroll("primary", "", 0, 0))
    }

    @Test
    fun exitingScrolledSubfolderRestoresParentPositionEvenAtZero() {
        val atZero =
            resolveFolderScrollTarget(
                FolderScrollContext(
                    volumeId = "primary",
                    currentPath = "",
                    revision = "rev-root",
                    total = 40,
                    windowFirst = 0,
                    windowTopPx = 0,
                    restoredScroll = true,
                    scrollTo = null,
                    saved = null,
                    persistedScroll = 35 to -16,
                    locationChanged = true,
                    isInTouchMode = true,
                    currentFirstVisible = 35,
                ),
            )
        assertEquals(FolderScrollTarget(0, 0), atZero)

        val atMid =
            resolveFolderScrollTarget(
                FolderScrollContext(
                    volumeId = "primary",
                    currentPath = "Parent",
                    revision = "rev-parent",
                    total = 60,
                    windowFirst = 22,
                    windowTopPx = -14,
                    restoredScroll = true,
                    scrollTo = null,
                    saved = null,
                    persistedScroll = null,
                    locationChanged = true,
                    isInTouchMode = true,
                    currentFirstVisible = 59,
                ),
            )
        assertEquals(FolderScrollTarget(22, -14), atMid)
    }

    @Test
    fun enteringSubfolderStartsAtTopAndShrunkParentClampsSafely() {
        val enteringChild =
            resolveFolderScrollTarget(
                FolderScrollContext(
                    volumeId = "primary",
                    currentPath = "Parent/Child",
                    revision = "rev-child",
                    total = 50,
                    windowFirst = 0,
                    windowTopPx = 0,
                    restoredScroll = false,
                    scrollTo = null,
                    saved = null,
                    persistedScroll = null,
                    locationChanged = true,
                    isInTouchMode = true,
                    currentFirstVisible = 30,
                ),
            )
        assertEquals(FolderScrollTarget(0, 0), enteringChild)

        val shrunkParent =
            resolveFolderScrollTarget(
                FolderScrollContext(
                    volumeId = "primary",
                    currentPath = "Parent",
                    revision = "rev-parent-shrunk",
                    total = 5,
                    windowFirst = 40,
                    windowTopPx = 0,
                    restoredScroll = true,
                    scrollTo = null,
                    saved = null,
                    persistedScroll = null,
                    locationChanged = true,
                    isInTouchMode = true,
                    currentFirstVisible = 49,
                ),
            )
        assertEquals(FolderScrollTarget(4, 0), shrunkParent)

        val coldRestart =
            resolveFolderScrollTarget(
                FolderScrollContext(
                    volumeId = "primary",
                    currentPath = "Docs",
                    revision = "rev-docs",
                    total = 100,
                    windowFirst = 0,
                    windowTopPx = 0,
                    restoredScroll = false,
                    scrollTo = null,
                    saved = null,
                    persistedScroll = 28 to -10,
                    locationChanged = true,
                    isInTouchMode = true,
                    currentFirstVisible = 0,
                ),
            )
        assertEquals(FolderScrollTarget(28, -10), coldRestart)

        val configChange =
            resolveFolderScrollTarget(
                FolderScrollContext(
                    volumeId = "primary",
                    currentPath = "Docs",
                    revision = "rev-docs",
                    total = 100,
                    windowFirst = 0,
                    windowTopPx = 0,
                    restoredScroll = false,
                    scrollTo = null,
                    saved = FolderPosition("primary", "Docs", "rev-docs", 19, -5),
                    persistedScroll = 28 to -10,
                    locationChanged = true,
                    isInTouchMode = true,
                    currentFirstVisible = 0,
                ),
            )
        assertEquals(FolderScrollTarget(19, -5), configChange)
    }
}
