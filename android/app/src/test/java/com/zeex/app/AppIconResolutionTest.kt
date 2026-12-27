package com.zeex.app

import org.junit.Assert.assertEquals
import org.junit.Test

class AppIconResolutionTest {
    @Test
    fun resolvesBuiltInSavedAlwaysOverrideAndReversibleReset() {
        assertEquals(
            AppIconKey.ZeexApp,
            resolveAndroidRowIconKey("notes.txt", "text", null),
        )
        assertEquals(
            AppIconKey.ZeexApp,
            resolveAndroidRowIconKey("photo.jpg", "image", null),
        )
        assertEquals(
            AppIconKey.MimeDefault("application/pdf"),
            resolveAndroidRowIconKey("handbook.pdf", null, null),
        )
        assertEquals(
            AppIconKey.MimeDefault("audio/mpeg"),
            resolveAndroidRowIconKey("track.mp3", null, null),
        )

        val external = SavedOpenHandler.ExternalApp("com.example.music/.PlayerActivity", "Music")
        assertEquals(
            AppIconKey.Component("com.example.music/.PlayerActivity"),
            resolveAndroidRowIconKey("track.mp3", null, external),
        )
        assertEquals(
            AppIconKey.ZeexApp,
            resolveAndroidRowIconKey("handbook.pdf", null, SavedOpenHandler.ZeexTextEditor),
        )
        assertEquals(
            AppIconKey.MimeDefault("application/pdf"),
            resolveAndroidRowIconKey("handbook.pdf", null, null),
        )
        assertEquals(
            AppIconKey.ZeexApp,
            iconKeyForSavedHandler(SavedOpenHandler.ZeexTextEditor),
        )
        assertEquals(
            AppIconKey.Component("com.example.music/.PlayerActivity"),
            iconKeyForSavedHandler(external),
        )
    }
}
