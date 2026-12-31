package com.zeex.app

import android.provider.MediaStore
import android.provider.OpenableColumns
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.io.File
import java.nio.file.Files

class ZeExFileProviderTest {
    @Test
    fun sharedStorageVideoQueryExposesCanonicalPathMetadataAndAssetLength() {
        val tempRoot = Files.createTempDirectory("zeex-provider-video").toFile()
        try {
            val sharedRoot = File(tempRoot, "shared")
            val videoFile =
                File(sharedRoot, "Movies/clip sample.mp4").apply {
                    parentFile?.mkdirs()
                    writeBytes(ByteArray(4096) { 1 })
                }
            val segments = ZeExFileProviderPolicy.buildVolumePathSegments("509D-0BB1", "Movies/clip sample.mp4")
            val resolved =
                ZeExFileProviderPolicy.resolvePathSegments(
                    segments = segments,
                    resolveUpdate = { null },
                    resolveVolume = { volumeId, relativePath ->
                        if (volumeId == "509D-0BB1") {
                            resolveSharedStorageFileInRoot(sharedRoot, relativePath)
                        } else {
                            null
                        }
                    },
                )
            assertNotNull(resolved)
            val sharedVideo = requireNotNull(resolved)
            assertTrue(sharedVideo.isSharedStorage)
            assertEquals("video/mp4", sharedVideo.mimeType)
            assertEquals(4096L, ZeExFileProviderPolicy.assetLength(sharedVideo.file))

            val projection =
                arrayOf(
                    OpenableColumns.DISPLAY_NAME,
                    OpenableColumns.SIZE,
                    MediaStore.MediaColumns.MIME_TYPE,
                    MediaStore.MediaColumns.DATE_MODIFIED,
                    MediaStore.MediaColumns.DATA,
                    "unknown_column",
                )
            val row = ZeExFileProviderPolicy.buildQueryRow(projection, sharedVideo)
            assertEquals("clip sample.mp4", row[0])
            assertEquals(4096L, row[1])
            assertEquals("video/mp4", row[2])
            assertEquals(videoFile.lastModified() / 1_000L, row[3])
            assertEquals(videoFile.canonicalPath, row[4])
            assertNull(row[5])
            assertTrue(
                ZeExFileProviderPolicy.defaultProjection(isSharedStorage = true).contains(MediaStore.MediaColumns.DATA),
            )
        } finally {
            tempRoot.deleteRecursively()
        }
    }

    @Test
    fun updateApkQueryNeverLeaksAppPrivateDataPath() {
        val tempRoot = Files.createTempDirectory("zeex-provider-apk").toFile()
        try {
            val updatesDir = File(tempRoot, "app-private/updates").apply { mkdirs() }
            val apkFile = File(updatesDir, "zeex-0.2.2.apk").apply { writeBytes(ByteArray(2048) { 2 }) }
            val resolved =
                ZeExFileProviderPolicy.resolvePathSegments(
                    segments = listOf("updates", "zeex-0.2.2.apk"),
                    resolveUpdate = { fileName -> resolveUpdateApkFileInDir(updatesDir, fileName) },
                    resolveVolume = { _, _ -> null },
                )
            assertNotNull(resolved)
            val updateApk = requireNotNull(resolved)
            assertFalse(updateApk.isSharedStorage)
            assertEquals("application/vnd.android.package-archive", updateApk.mimeType)
            assertEquals(2048L, ZeExFileProviderPolicy.assetLength(updateApk.file))

            val projection =
                arrayOf(
                    OpenableColumns.DISPLAY_NAME,
                    OpenableColumns.SIZE,
                    MediaStore.MediaColumns.MIME_TYPE,
                    MediaStore.MediaColumns.DATE_MODIFIED,
                    MediaStore.MediaColumns.DATA,
                )
            val row = ZeExFileProviderPolicy.buildQueryRow(projection, updateApk)
            assertEquals("zeex-0.2.2.apk", row[0])
            assertEquals(2048L, row[1])
            assertEquals("application/vnd.android.package-archive", row[2])
            assertEquals(apkFile.lastModified() / 1_000L, row[3])
            assertNull(row[4])
            assertFalse(
                ZeExFileProviderPolicy
                    .defaultProjection(isSharedStorage = false)
                    .contains(MediaStore.MediaColumns.DATA),
            )
        } finally {
            tempRoot.deleteRecursively()
        }
    }

    @Test
    fun enforcesSharedStorageAndVolumeConfinement() {
        val tempRoot = Files.createTempDirectory("zeex-confinement").toFile()
        try {
            val primaryRoot = File(tempRoot, "primary").apply { mkdirs() }
            val sdRoot = File(tempRoot, "sd").apply { mkdirs() }
            val outsideFile = File(tempRoot, "secret.mp4").apply { writeBytes(ByteArray(32)) }
            val primaryFile =
                File(primaryRoot, "Download/video.mkv").apply {
                    parentFile?.mkdirs()
                    writeBytes(ByteArray(64))
                }
            val updatesDir = File(tempRoot, "no_backup/updates").apply { mkdirs() }
            val validApk = File(updatesDir, "release.apk").apply { writeBytes(ByteArray(16)) }
            val nonApk = File(updatesDir, "notes.txt").apply { writeBytes(ByteArray(16)) }

            val resolvedPrimary = resolveSharedStorageFileInRoot(primaryRoot, "Download/video.mkv")
            assertEquals(primaryFile.canonicalFile, resolvedPrimary?.canonicalFile)
            assertNull(resolveSharedStorageFileInRoot(primaryRoot, "../secret.mp4"))
            assertNull(resolveSharedStorageFileInRoot(primaryRoot, "Download/..\\..\\secret.mp4"))
            assertNull(resolveSharedStorageFileInRoot(primaryRoot, "Download/video\u0000.mkv"))
            assertNull(resolveSharedStorageFileInRoot(primaryRoot, ""))
            assertNull(resolveSharedStorageFileInRoot(primaryRoot, "Download"))

            val volumes =
                listOf(
                    MountedVolumeEntry("primary", primaryRoot.absolutePath, isPrimary = true),
                    MountedVolumeEntry("509D-0BB1", sdRoot.absolutePath, isPrimary = false),
                )
            assertEquals(primaryRoot.canonicalFile, selectVolumeRoot(volumes, null)?.canonicalFile)
            assertEquals(primaryRoot.canonicalFile, selectVolumeRoot(volumes, "primary")?.canonicalFile)
            assertEquals(sdRoot.canonicalFile, selectVolumeRoot(volumes, "509D-0BB1")?.canonicalFile)
            assertNull(selectVolumeRoot(volumes, "UNMOUNTED-SD"))

            assertEquals(validApk.canonicalFile, resolveUpdateApkFileInDir(updatesDir, "release.apk")?.canonicalFile)
            assertNull(resolveUpdateApkFileInDir(updatesDir, nonApk.name))
            assertNull(resolveUpdateApkFileInDir(updatesDir, "../secret.apk"))
            assertNull(resolveUpdateApkFileInDir(updatesDir, "sub/release.apk"))
            assertTrue(outsideFile.isFile)
        } finally {
            tempRoot.deleteRecursively()
        }
    }

    @Test
    fun resolvesVideoMimeTypesAndEnforcesReadOnlyOpenModes() {
        val tempRoot = Files.createTempDirectory("zeex-provider-mime").toFile()
        try {
            val sdRoot = File(tempRoot, "sd").apply { mkdirs() }
            File(sdRoot, "Movies/clip.mov").apply {
                parentFile?.mkdirs()
                writeBytes(ByteArray(128))
            }
            val sdSegments = ZeExFileProviderPolicy.buildVolumePathSegments("509D-0BB1", "Movies/clip.mov")
            val mimeForSd =
                ZeExFileProviderPolicy.resolveMimeType(
                    segments = sdSegments,
                    resolveUpdate = { null },
                    resolveVolume = { volumeId, relativePath ->
                        if (volumeId == "509D-0BB1") {
                            resolveSharedStorageFileInRoot(sdRoot, relativePath)
                        } else {
                            null
                        }
                    },
                )
            assertEquals("video/quicktime", mimeForSd)
            assertEquals(
                "application/vnd.android.package-archive",
                ZeExFileProviderPolicy.resolveMimeType(listOf("updates", "missing.apk"), { null }, { _, _ -> null }),
            )
            assertEquals(
                "application/octet-stream",
                ZeExFileProviderPolicy.resolveMimeType(listOf("invalid"), { null }, { _, _ -> null }),
            )
            assertEquals(
                listOf("volume", "primary", "Download", "clip.mp4"),
                ZeExFileProviderPolicy.buildVolumePathSegments(null, "/Download//clip.mp4"),
            )
            assertEquals("video/x-msvideo", detectAndroidMimeType("demo.avi"))
            assertEquals("video/x-matroska", detectAndroidMimeType("movie.mkv"))
            assertEquals("text/plain", detectAndroidMimeType("app.ts"))

            ZeExFileProviderPolicy.requireReadOnlyMode("r")
            for (forbiddenMode in listOf("w", "rw", "wt", "rwt", "")) {
                try {
                    ZeExFileProviderPolicy.requireReadOnlyMode(forbiddenMode)
                    fail("Expected SecurityException for mode '$forbiddenMode'")
                } catch (_: SecurityException) {
                    assertTrue(true)
                }
            }
        } finally {
            tempRoot.deleteRecursively()
        }
    }
}
