package com.zeex.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Test

class UpdateEndpointConfigTest {
    private val testFeed = "http://127.0.0.1:8080/latest"
    private val localMirrorFeed = "http://localhost:8080/repos/Zeyafix/zeex/releases/latest"
    private val httpsTestFeed = "https://example.test/releases/latest"
    private val stableFeed = "https://api.github.com/repos/Zeyafix/zeex/releases/latest"
    private val debugPackage = "com.zeex.app.debug"

    @Test
    fun buildConfigSeparatesDebugAndReleaseIdentitiesAndAuthorities() {
        val expectedPackage = if (BuildConfig.DEBUG) debugPackage else OFFICIAL_APPLICATION_ID
        val expectedAuthority = if (BuildConfig.DEBUG) "$debugPackage.fileprovider" else "com.zeex.app.fileprovider"
        assertEquals(expectedPackage, BuildConfig.APPLICATION_ID)
        assertEquals(expectedAuthority, ZeExFileProvider.authorityForPackage(BuildConfig.APPLICATION_ID))
        assertNotEquals(
            ZeExFileProvider.authorityForPackage(OFFICIAL_APPLICATION_ID),
            ZeExFileProvider.authorityForPackage(debugPackage),
        )
    }

    @Test
    fun debugDoesNotOfferPublicReleaseFeeds() {
        val blockedFeeds =
            listOf(
                null,
                "",
                "  ",
                stableFeed,
                "HTTPS://API.GITHUB.COM/repos/Zeyafix/zeex/releases/latest/",
                "https://api.github.com/repos/zeyafix/zeex/releases?per_page=1",
                "https://api.github.com/repos/Zeyafix/zeex/releases/tags/v0.2.1",
                "https://api.github.com/other/../repos/Zeyafix/zeex/releases/latest",
                "https://github.com/Zeyafix/zeex/releases/latest",
            )
        for (url in blockedFeeds) {
            assertNull(
                UpdateEndpointConfig.resolve(
                    debug = true,
                    applicationId = debugPackage,
                    overrideUrl = url,
                    allowLocalHttp = true,
                ),
            )
        }
    }

    @Test
    fun debugHonorsExplicitTestFeedAndTransportChoice() {
        for (allowHttp in listOf(false, true)) {
            assertEquals(
                UpdateEndpointConfig(testFeed, allowHttp),
                UpdateEndpointConfig.resolve(
                    debug = true,
                    applicationId = debugPackage,
                    overrideUrl = " $testFeed ",
                    allowLocalHttp = allowHttp,
                ),
            )
        }
        assertEquals(
            UpdateEndpointConfig(localMirrorFeed, allowLocalHttp = true),
            UpdateEndpointConfig.resolve(
                debug = true,
                applicationId = debugPackage,
                overrideUrl = localMirrorFeed,
                allowLocalHttp = true,
            ),
        )
        assertEquals(
            UpdateEndpointConfig(httpsTestFeed, allowLocalHttp = false),
            UpdateEndpointConfig.resolve(
                debug = true,
                applicationId = debugPackage,
                overrideUrl = httpsTestFeed,
                allowLocalHttp = false,
            ),
        )
    }

    @Test
    fun releaseUsesOfficialFeedAndIgnoresTestFeedOverrides() {
        assertEquals(
            UpdateEndpointConfig(stableFeed, allowLocalHttp = false),
            UpdateEndpointConfig.resolve(
                debug = false,
                applicationId = OFFICIAL_APPLICATION_ID,
                overrideUrl = testFeed,
                allowLocalHttp = true,
            ),
        )
    }

    @Test
    fun nonOfficialReleasePackageDoesNotOfferPublicReleaseFeed() {
        assertNull(
            UpdateEndpointConfig.resolve(
                debug = false,
                applicationId = debugPackage,
                overrideUrl = testFeed,
                allowLocalHttp = true,
            ),
        )
    }
}
