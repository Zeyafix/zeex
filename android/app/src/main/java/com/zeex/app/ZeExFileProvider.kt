package com.zeex.app

import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.database.Cursor
import android.database.MatrixCursor
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.OpenableColumns
import java.io.File
import java.io.FileNotFoundException

private const val PROVIDER_SEGMENT_VOLUME = "volume"
private const val PROVIDER_SEGMENT_UPDATES = "updates"
private const val APK_MIME_TYPE = "application/vnd.android.package-archive"
private const val READ_ONLY_MODE = "r"
private const val MIN_URI_SEGMENTS = 3
private const val UPDATE_URI_SEGMENTS = 2

private fun resolveVolumeRoot(
    context: Context,
    volumeId: String?,
): File? {
    val volumes = enumerateMountedStorageVolumes(context)
    var primaryPath: String? = null
    for (i in 0 until volumes.length()) {
        val obj = volumes.getJSONObject(i)
        val id = obj.optString("volumeId", "")
        val path = obj.optString("path", "")
        if (volumeId != null && id == volumeId && path.isNotEmpty()) {
            return File(path)
        }
        if (obj.optBoolean("isPrimary", false) && path.isNotEmpty()) {
            primaryPath = path
        }
    }
    return primaryPath?.let(::File)
}

private fun isSafeRelativeSegment(segment: String): Boolean {
    val invalid =
        segment.isEmpty() ||
            segment == "." ||
            segment == ".." ||
            segment.contains('\u0000') ||
            segment.contains('\\')
    return !invalid
}

internal fun resolveSharedStorageFile(
    context: Context,
    volumeId: String?,
    relativePath: String,
): File? {
    val root = resolveVolumeRoot(context, volumeId)
    val segments = relativePath.split('/').filter { it.isNotEmpty() }
    val validSegments = root != null && segments.isNotEmpty() && segments.all(::isSafeRelativeSegment)
    val rootCanonical = if (validSegments) runCatching { root.canonicalPath }.getOrNull() else null
    if (root == null || rootCanonical == null) return null
    var target = root
    for (segment in segments) {
        target = File(target, segment)
    }
    val targetCanonical = runCatching { target.canonicalPath }.getOrNull()
    val prefix = if (rootCanonical.endsWith(File.separator)) rootCanonical else rootCanonical + File.separator
    val confined = targetCanonical != null && targetCanonical.startsWith(prefix) && target.isFile
    return if (confined) target else null
}

internal fun resolveUpdateApkFile(
    context: Context,
    fileName: String,
): File? {
    val validName =
        isSafeRelativeSegment(fileName) &&
            !fileName.contains('/') &&
            fileName.endsWith(".apk", ignoreCase = true)
    val updatesDir = File(context.noBackupFilesDir, PROVIDER_SEGMENT_UPDATES)
    val dirCanonical = if (validName) runCatching { updatesDir.canonicalPath }.getOrNull() else null
    val target = dirCanonical?.let { File(updatesDir, fileName) }
    val targetCanonical = target?.let { runCatching { it.canonicalPath }.getOrNull() }
    val prefix =
        dirCanonical?.let { if (it.endsWith(File.separator)) it else it + File.separator }
    val confined =
        prefix != null &&
            target != null &&
            targetCanonical != null &&
            targetCanonical.startsWith(prefix) &&
            target.isFile
    return if (confined) target else null
}

class ZeExFileProvider : ContentProvider() {
    override fun onCreate(): Boolean = true

    override fun query(
        uri: Uri,
        projection: Array<out String>?,
        selection: String?,
        selectionArgs: Array<out String>?,
        sortOrder: String?,
    ): Cursor? {
        val file = resolveUri(uri) ?: return null
        val columns = projection ?: arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE)
        val cursor = MatrixCursor(columns, 1)
        val values =
            Array<Any?>(columns.size) { index ->
                when (columns[index]) {
                    OpenableColumns.DISPLAY_NAME -> file.name
                    OpenableColumns.SIZE -> file.length()
                    else -> null
                }
            }
        cursor.addRow(values)
        return cursor
    }

    override fun getType(uri: Uri): String {
        val segments = uri.pathSegments
        if (segments.size == UPDATE_URI_SEGMENTS && segments[0] == PROVIDER_SEGMENT_UPDATES) {
            return APK_MIME_TYPE
        }
        val file = resolveUri(uri)
        return if (file != null) detectAndroidMimeType(file.name) else "application/octet-stream"
    }

    override fun openFile(
        uri: Uri,
        mode: String,
    ): ParcelFileDescriptor {
        if (mode != READ_ONLY_MODE) {
            throw SecurityException("ZeExFileProvider grants read-only access")
        }
        val file = resolveUri(uri) ?: throw FileNotFoundException("File not found: $uri")
        return ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)
    }

    override fun insert(
        uri: Uri,
        values: ContentValues?,
    ): Uri? = throw UnsupportedOperationException("Read-only provider")

    override fun delete(
        uri: Uri,
        selection: String?,
        selectionArgs: Array<out String>?,
    ): Int = throw UnsupportedOperationException("Read-only provider")

    override fun update(
        uri: Uri,
        values: ContentValues?,
        selection: String?,
        selectionArgs: Array<out String>?,
    ): Int = throw UnsupportedOperationException("Read-only provider")

    private fun resolveUri(uri: Uri): File? {
        val ctx = context ?: return null
        val segments = uri.pathSegments
        return when {
            segments.size == UPDATE_URI_SEGMENTS && segments[0] == PROVIDER_SEGMENT_UPDATES ->
                resolveUpdateApkFile(ctx, segments[1])
            segments.size >= MIN_URI_SEGMENTS && segments[0] == PROVIDER_SEGMENT_VOLUME -> {
                val volumeId = segments[1]
                val relativePath = segments.subList(2, segments.size).joinToString("/")
                resolveSharedStorageFile(ctx, volumeId, relativePath)
            }
            else -> null
        }
    }

    companion object {
        fun authorityForPackage(packageName: String): String = "$packageName.fileprovider"

        fun authority(context: Context): String = authorityForPackage(context.packageName)

        fun buildUpdateApkUri(
            context: Context,
            fileName: String,
        ): Uri =
            Uri
                .Builder()
                .scheme("content")
                .authority(authority(context))
                .appendPath(PROVIDER_SEGMENT_UPDATES)
                .appendPath(fileName)
                .build()

        fun buildUri(
            context: Context,
            volumeId: String?,
            relativePath: String,
        ): Uri {
            val resolvedVolume = volumeId?.takeIf { it.isNotBlank() } ?: "primary"
            val builder =
                Uri
                    .Builder()
                    .scheme("content")
                    .authority(authority(context))
                    .appendPath(PROVIDER_SEGMENT_VOLUME)
                    .appendPath(resolvedVolume)
            for (segment in relativePath.split('/').filter { it.isNotEmpty() }) {
                builder.appendPath(segment)
            }
            return builder.build()
        }
    }
}
