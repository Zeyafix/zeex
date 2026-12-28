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
}
