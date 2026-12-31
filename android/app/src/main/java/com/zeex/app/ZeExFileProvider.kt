package com.zeex.app

import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.content.res.AssetFileDescriptor
import android.database.Cursor
import android.database.MatrixCursor
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.MediaStore
import android.provider.OpenableColumns
import java.io.File
import java.io.FileNotFoundException

private const val PROVIDER_SEGMENT_VOLUME = "volume"
private const val PROVIDER_SEGMENT_UPDATES = "updates"
private const val DEFAULT_PRIMARY_VOLUME_ID = "primary"
private const val APK_MIME_TYPE = "application/vnd.android.package-archive"
private const val OCTET_STREAM_MIME_TYPE = "application/octet-stream"
private const val READ_ONLY_MODE = "r"
private const val MIN_URI_SEGMENTS = 3
private const val UPDATE_URI_SEGMENTS = 2
private const val MILLIS_PER_SECOND = 1_000L

internal data class MountedVolumeEntry(
    val volumeId: String,
    val path: String,
    val isPrimary: Boolean,
)

internal data class ResolvedProviderFile(
    val file: File,
    val isSharedStorage: Boolean,
    val mimeType: String,
)

internal fun selectVolumeRoot(
    volumes: List<MountedVolumeEntry>,
    volumeId: String?,
): File? {
    val targetId = volumeId?.takeIf { it.isNotBlank() }
    val explicitNonPrimary = targetId != null && targetId != DEFAULT_PRIMARY_VOLUME_ID
    var primaryPath: String? = null
    for (volume in volumes) {
        if (volume.path.isEmpty()) continue
        if (targetId != null && volume.volumeId == targetId) {
            return File(volume.path)
        }
        if (volume.isPrimary && primaryPath == null) {
            primaryPath = volume.path
        }
    }
    return if (explicitNonPrimary) null else primaryPath?.let(::File)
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

internal fun resolveSharedStorageFileInRoot(
    root: File,
    relativePath: String,
): File? {
    val segments = relativePath.split('/').filter { it.isNotEmpty() }
    val validSegments = segments.isNotEmpty() && segments.all(::isSafeRelativeSegment)
    val rootCanonical = if (validSegments) runCatching { root.canonicalPath }.getOrNull() else null
    if (rootCanonical == null) return null
    var target = root
    for (segment in segments) {
        target = File(target, segment)
    }
    val targetCanonical = runCatching { target.canonicalPath }.getOrNull()
    val prefix = if (rootCanonical.endsWith(File.separator)) rootCanonical else rootCanonical + File.separator
    val confined = targetCanonical != null && targetCanonical.startsWith(prefix) && target.isFile
    return if (confined) target else null
}

internal fun resolveSharedStorageFile(
    context: Context,
    volumeId: String?,
    relativePath: String,
): File? {
    val volumes = enumerateMountedStorageVolumes(context)
    val entries = ArrayList<MountedVolumeEntry>(volumes.length())
    for (i in 0 until volumes.length()) {
        val obj = volumes.getJSONObject(i)
        entries.add(
            MountedVolumeEntry(
                volumeId = obj.optString("volumeId", ""),
                path = obj.optString("path", ""),
                isPrimary = obj.optBoolean("isPrimary", false),
            ),
        )
    }
    val root = selectVolumeRoot(entries, volumeId) ?: return null
    return resolveSharedStorageFileInRoot(root, relativePath)
}

internal fun resolveUpdateApkFileInDir(
    updatesDir: File,
    fileName: String,
): File? {
    val validName =
        isSafeRelativeSegment(fileName) &&
            !fileName.contains('/') &&
            fileName.endsWith(".apk", ignoreCase = true)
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

internal fun resolveUpdateApkFile(
    context: Context,
    fileName: String,
): File? = resolveUpdateApkFileInDir(File(context.noBackupFilesDir, PROVIDER_SEGMENT_UPDATES), fileName)

internal object ZeExFileProviderPolicy {
    fun buildVolumePathSegments(
        volumeId: String?,
        relativePath: String,
    ): List<String> {
        val resolvedVolume = volumeId?.takeIf { it.isNotBlank() } ?: DEFAULT_PRIMARY_VOLUME_ID
        val segments = ArrayList<String>()
        segments.add(PROVIDER_SEGMENT_VOLUME)
        segments.add(resolvedVolume)
        for (segment in relativePath.split('/').filter { it.isNotEmpty() }) {
            segments.add(segment)
        }
        return segments
    }

    fun resolvePathSegments(
        segments: List<String>,
        resolveUpdate: (String) -> File?,
        resolveVolume: (String, String) -> File?,
    ): ResolvedProviderFile? =
        when {
            segments.size == UPDATE_URI_SEGMENTS && segments[0] == PROVIDER_SEGMENT_UPDATES ->
                resolveUpdate(segments[1])?.let {
                    ResolvedProviderFile(file = it, isSharedStorage = false, mimeType = APK_MIME_TYPE)
                }
            segments.size >= MIN_URI_SEGMENTS && segments[0] == PROVIDER_SEGMENT_VOLUME -> {
                val volumeId = segments[1]
                val relativePath = segments.subList(2, segments.size).joinToString("/")
                resolveVolume(volumeId, relativePath)?.let {
                    ResolvedProviderFile(
                        file = it,
                        isSharedStorage = true,
                        mimeType = detectAndroidMimeType(it.name),
                    )
                }
            }
            else -> null
        }

    fun resolveMimeType(
        segments: List<String>,
        resolveUpdate: (String) -> File?,
        resolveVolume: (String, String) -> File?,
    ): String {
        if (segments.size == UPDATE_URI_SEGMENTS && segments[0] == PROVIDER_SEGMENT_UPDATES) {
            return APK_MIME_TYPE
        }
        return resolvePathSegments(segments, resolveUpdate, resolveVolume)?.mimeType
            ?: OCTET_STREAM_MIME_TYPE
    }

    fun defaultProjection(isSharedStorage: Boolean): Array<String> =
        if (isSharedStorage) {
            arrayOf(
                OpenableColumns.DISPLAY_NAME,
                OpenableColumns.SIZE,
                MediaStore.MediaColumns.MIME_TYPE,
                MediaStore.MediaColumns.DATE_MODIFIED,
                MediaStore.MediaColumns.DATA,
            )
        } else {
            arrayOf(
                OpenableColumns.DISPLAY_NAME,
                OpenableColumns.SIZE,
                MediaStore.MediaColumns.MIME_TYPE,
            )
        }

    fun buildQueryRow(
        columns: Array<out String>,
        resolved: ResolvedProviderFile,
    ): Array<Any?> =
        Array(columns.size) { index ->
            when (columns[index]) {
                OpenableColumns.DISPLAY_NAME -> resolved.file.name
                OpenableColumns.SIZE -> resolved.file.length()
                MediaStore.MediaColumns.MIME_TYPE -> resolved.mimeType
                MediaStore.MediaColumns.DATE_MODIFIED ->
                    resolved.file
                        .lastModified()
                        .takeIf { it > 0L }
                        ?.div(MILLIS_PER_SECOND)
                MediaStore.MediaColumns.DATA ->
                    if (resolved.isSharedStorage) {
                        runCatching { resolved.file.canonicalPath }.getOrNull()
                    } else {
                        null
                    }
                else -> null
            }
        }

    fun requireReadOnlyMode(mode: String) {
        if (mode != READ_ONLY_MODE) {
            throw SecurityException("ZeExFileProvider grants read-only access")
        }
    }

    fun assetLength(file: File): Long = file.length().coerceAtLeast(0L)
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
        val resolved = resolveUri(uri) ?: return null
        val columns = projection ?: ZeExFileProviderPolicy.defaultProjection(resolved.isSharedStorage)
        val cursor = MatrixCursor(columns, 1)
        cursor.addRow(ZeExFileProviderPolicy.buildQueryRow(columns, resolved))
        return cursor
    }

    override fun getType(uri: Uri): String {
        val ctx = context
        return ZeExFileProviderPolicy.resolveMimeType(
            segments = uri.pathSegments,
            resolveUpdate = { name -> ctx?.let { resolveUpdateApkFile(it, name) } },
            resolveVolume = { volumeId, relativePath ->
                ctx?.let { resolveSharedStorageFile(it, volumeId, relativePath) }
            },
        )
    }

    override fun openFile(
        uri: Uri,
        mode: String,
    ): ParcelFileDescriptor {
        ZeExFileProviderPolicy.requireReadOnlyMode(mode)
        val resolved = resolveUri(uri) ?: throw FileNotFoundException("File not found: $uri")
        return ParcelFileDescriptor.open(resolved.file, ParcelFileDescriptor.MODE_READ_ONLY)
    }

    override fun openAssetFile(
        uri: Uri,
        mode: String,
    ): AssetFileDescriptor {
        ZeExFileProviderPolicy.requireReadOnlyMode(mode)
        val resolved = resolveUri(uri) ?: throw FileNotFoundException("File not found: $uri")
        val pfd = ParcelFileDescriptor.open(resolved.file, ParcelFileDescriptor.MODE_READ_ONLY)
        return AssetFileDescriptor(pfd, 0L, ZeExFileProviderPolicy.assetLength(resolved.file))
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

    private fun resolveUri(uri: Uri): ResolvedProviderFile? {
        val ctx = context ?: return null
        return ZeExFileProviderPolicy.resolvePathSegments(
            segments = uri.pathSegments,
            resolveUpdate = { name -> resolveUpdateApkFile(ctx, name) },
            resolveVolume = { volumeId, relativePath -> resolveSharedStorageFile(ctx, volumeId, relativePath) },
        )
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
            val builder =
                Uri
                    .Builder()
                    .scheme("content")
                    .authority(authority(context))
            for (segment in ZeExFileProviderPolicy.buildVolumePathSegments(volumeId, relativePath)) {
                builder.appendPath(segment)
            }
            return builder.build()
        }
    }
}
