package com.zeex.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class TabPreviewStoreTest {
    @Test
    fun enforcesMemoryBoundWithLruEvictionAndDisposesEvictedPayloads() {
        val disposed = ArrayList<String>()
        val store = TabPreviewStore<String>(maxBytes = 1000) { disposed.add(it) }

        assertTrue(store.put("tab-1", "p|a|folder", "bmp-1", 400))
        assertTrue(store.put("tab-2", "p|b|folder", "bmp-2", 400))
        assertEquals(800, store.usedBytes)
        assertEquals("bmp-1", store.get("tab-1", "p|a|folder"))

        assertTrue(store.put("tab-3", "p|c|folder", "bmp-3", 400))
        assertEquals(800, store.usedBytes)
        assertEquals(1, store.evictions)
        assertEquals(listOf("bmp-2"), disposed)
        assertNull(store.get("tab-2", "p|b|folder"))
        assertEquals("bmp-1", store.get("tab-1", "p|a|folder"))
        assertEquals("bmp-3", store.get("tab-3", "p|c|folder"))

        assertFalse(store.put("tab-4", "p|d|folder", "too-big", 1500))
        assertTrue(disposed.contains("too-big"))
    }

    @Test
    fun neverReturnsPreviewForWrongStampAndDropsObsoleteOnReconcileOrClear() {
        val disposed = ArrayList<String>()
        val store = TabPreviewStore<String>(maxBytes = 2000) { disposed.add(it) }

        val dirtyStamp = "primary|Trip/Materials|text|Trip/Materials/notes.txt|rw|dirty"
        val cleanStamp = "primary|Trip/Materials|text|Trip/Materials/notes.txt|rw|clean"
        assertTrue(store.put("tab-1", "primary|Work/Materials|folder", "bmp-work", 300))
        assertTrue(store.put("tab-2", dirtyStamp, "bmp-notes", 300))
        assertTrue(store.put("tab-3", "primary|Photos|image|Photos/sunset.png", "bmp-img", 300))

        assertNull(store.get("tab-1", "primary|Trip/Materials|folder"))
        assertEquals(600, store.usedBytes)
        assertTrue(disposed.contains("bmp-work"))

        store.reconcile(
            mapOf(
                "tab-2" to cleanStamp,
                "tab-3" to "primary|Photos|image|Photos/sunset.png",
            ),
        )
        assertNull(store.get("tab-2", dirtyStamp))
        assertEquals("bmp-img", store.get("tab-3", "primary|Photos|image|Photos/sunset.png"))
        assertEquals(300, store.usedBytes)

        store.clear()
        assertEquals(0, store.size)
        assertEquals(0, store.usedBytes)
        assertTrue(disposed.contains("bmp-img"))
    }

    @Test
    fun adaptiveColumnCountMatchesPortraitPhoneAndWideWidths() {
        assertEquals(2, tabOverviewColumns(widthDp = 360, portraitPhone = true))
        assertEquals(2, tabOverviewColumns(widthDp = 412, portraitPhone = true))
        assertEquals(2, tabOverviewColumns(widthDp = 480, portraitPhone = false))
        assertEquals(3, tabOverviewColumns(widthDp = 640, portraitPhone = false))
        assertEquals(4, tabOverviewColumns(widthDp = 900, portraitPhone = false))
        assertEquals(5, tabOverviewColumns(widthDp = 1280, portraitPhone = false))
    }

    @Test
    fun selectingActiveTabClosesOverviewWithoutSwitchDetachOrRecapture() {
        assertEquals(
            OverviewTileSelectionPlan(
                closeOverviewImmediately = true,
                runExpandTransition = true,
                dispatchSwitchAction = false,
            ),
            planOverviewTileSelection(
                selectedTabId = "tab-1",
                activeTabId = "tab-1",
                canAnimateExpand = true,
            ),
        )
        assertEquals(
            OverviewTileSelectionPlan(
                closeOverviewImmediately = true,
                runExpandTransition = false,
                dispatchSwitchAction = false,
            ),
            planOverviewTileSelection(
                selectedTabId = "tab-1",
                activeTabId = "tab-1",
                canAnimateExpand = false,
            ),
        )
        assertEquals(
            OverviewTileSelectionPlan(
                closeOverviewImmediately = true,
                runExpandTransition = true,
                dispatchSwitchAction = true,
            ),
            planOverviewTileSelection(
                selectedTabId = "tab-2",
                activeTabId = "tab-1",
                canAnimateExpand = true,
            ),
        )
        assertEquals(
            OverviewTileSelectionPlan(
                closeOverviewImmediately = true,
                runExpandTransition = false,
                dispatchSwitchAction = true,
            ),
            planOverviewTileSelection(
                selectedTabId = "tab-2",
                activeTabId = "tab-1",
                canAnimateExpand = false,
            ),
        )
        assertTrue(shouldBypassActiveTabSwitch("switch", "tab-1", "tab-1"))
        assertFalse(shouldBypassActiveTabSwitch("switch", "tab-2", "tab-1"))
        assertFalse(shouldBypassActiveTabSwitch("close", "tab-1", "tab-1"))
        assertFalse(shouldBypassActiveTabSwitch("new", "tab-1", "tab-1"))
        assertFalse(shouldBypassActiveTabSwitch("restore", "tab-1", "tab-1"))
        assertFalse(shouldBypassActiveTabSwitch("switch", "tab-1", null))
    }

    @Test
    fun defaultStoreLifecycleNeverRecyclesInUsePreviewDuringReplacementEvictionOrReconcile() {
        class TrackedPreview(
            var recycled: Boolean = false,
        )

        val store = TabPreviewStore<TrackedPreview>(maxBytes = 1000)
        val activeTransition = TrackedPreview()
        assertTrue(store.put("tab-1", "primary|Docs|folder", activeTransition, 400))

        val replacement = TrackedPreview()
        assertTrue(store.put("tab-1", "primary|Docs|folder", replacement, 400))
        assertFalse(activeTransition.recycled)
        assertEquals(400, store.usedBytes)

        val targetTransition = TrackedPreview()
        assertTrue(store.put("tab-2", "primary|Notes|text|Notes/todo.txt|rw|dirty", targetTransition, 400))
        assertTrue(store.put("tab-3", "primary|Photos|image|Photos/a.png", TrackedPreview(), 400))
        assertEquals(1, store.evictions)
        assertEquals(800, store.usedBytes)
        assertFalse(replacement.recycled)
        assertFalse(targetTransition.recycled)

        store.reconcile(mapOf("tab-3" to "primary|Photos|image|Photos/b.png"))
        assertEquals(0, store.size)
        assertEquals(0, store.usedBytes)
        assertFalse(targetTransition.recycled)

        val boundOnClear = TrackedPreview()
        assertTrue(store.put("tab-4", "primary|Videos|folder", boundOnClear, 300))
        store.forget("tab-4")
        assertFalse(boundOnClear.recycled)
        assertTrue(store.put("tab-4", "primary|Videos|folder", boundOnClear, 300))
        store.clear()
        assertFalse(boundOnClear.recycled)
        assertEquals(0, store.size)
        assertEquals(0, store.usedBytes)
        assertEquals(16 * 1024 * 1024, DEFAULT_TAB_PREVIEW_MAX_BYTES)
    }
}
