package com.zeex.app

import android.app.Activity
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.graphics.Rect
import android.graphics.RectF
import android.os.Handler
import android.os.Looper
import android.util.LruCache
import java.io.File
import java.io.FileOutputStream
import java.nio.ByteBuffer
import java.security.MessageDigest
import java.util.ArrayDeque
import java.util.concurrent.Executors
import kotlin.math.min

internal data class ThumbnailKey(
    val path: String,
    val sizeBytes: Long,
    val modifiedUnixSecs: Long,
    val maxSize: Int,
    val isVideo: Boolean,
)

internal data class LoadedRowThumbnail(
    val bitmap: Bitmap,
    val isVideo: Boolean,
)

internal class RowThumbnailDiskCache(
    private val cacheDir: File,
    private val maxBytes: Long = DEFAULT_DISK_CAP_BYTES,
) {
    private val ioExecutor = Executors.newSingleThreadExecutor()

    fun readAsync(
        key: ThumbnailKey,
        onResult: (Bitmap?) -> Unit,
    ) {
        ioExecutor.execute {
            val file = fileFor(key)
            val bitmap =
                if (file.isFile) {
                    runCatching {
                        file.setLastModified(System.currentTimeMillis())
                        BitmapFactory.decodeFile(file.absolutePath)
                    }.getOrNull()
                } else {
                    null
                }
            onResult(bitmap)
        }
    }

    fun writeAsync(
        key: ThumbnailKey,
        bitmap: Bitmap,
    ) {
        if (bitmap.isRecycled) return
        val copy = bitmap.copy(Bitmap.Config.ARGB_8888, false) ?: return
        ioExecutor.execute {
            runCatching {
                if (!cacheDir.exists()) cacheDir.mkdirs()
                val target = fileFor(key)
                val temp = File(cacheDir, "${target.name}.tmp")
                FileOutputStream(temp).use { stream ->
                    copy.compress(Bitmap.CompressFormat.PNG, PNG_QUALITY, stream)
                }
                if (!temp.renameTo(target)) {
                    temp.delete()
                }
                trimIfNeeded()
            }
            copy.recycle()
        }
    }

    fun clearAsync() {
        ioExecutor.execute {
            runCatching {
                cacheDir.listFiles()?.forEach { it.delete() }
            }
        }
    }

    private fun fileFor(key: ThumbnailKey): File {
        val kind = if (key.isVideo) "v" else "i"
        val raw = "$kind|${key.path}|${key.sizeBytes}|${key.modifiedUnixSecs}|${key.maxSize}"
        val digest = MessageDigest.getInstance("SHA-256").digest(raw.toByteArray())
        val hex = digest.joinToString("") { byte -> "%02x".format(byte) }
        return File(cacheDir, "$hex.png")
    }

    private fun trimIfNeeded() {
        val files = cacheDir.listFiles()?.filter { it.isFile } ?: return
        var total = files.sumOf { it.length() }
        if (total <= maxBytes) return
        val oldestFirst = files.sortedBy { it.lastModified() }
        for (file in oldestFirst) {
            if (total <= maxBytes) break
            val length = file.length()
            if (file.delete()) {
                total -= length
            }
        }
    }

    private companion object {
        const val DEFAULT_DISK_CAP_BYTES = 16L * 1024L * 1024L
        const val PNG_QUALITY = 100
    }
}

internal class RowThumbnailLoader(
    private val activity: Activity,
) {
    private val main = Handler(Looper.getMainLooper())
    private val diskCache = RowThumbnailDiskCache(File(activity.cacheDir, CACHE_SUBDIR))
    private val memCache =
        object : LruCache<ThumbnailKey, LoadedRowThumbnail>(DEFAULT_MEM_CAP_BYTES) {
            override fun sizeOf(
                key: ThumbnailKey,
                value: LoadedRowThumbnail,
            ): Int = value.bitmap.allocationByteCount.coerceAtLeast(1)
        }
    private val pendingQueue = ArrayDeque<QueuedRequest>()
    private val queuedKeys = HashSet<ThumbnailKey>()
    private val inFlightKeys = HashSet<ThumbnailKey>()
    private val failedKeys = HashSet<ThumbnailKey>()
    private var generation = 0
    private var activeRevision: String? = null
    private var onUpdated: (() -> Unit)? = null

    fun setOnUpdated(callback: () -> Unit) {
        onUpdated = callback
    }

    fun get(row: BoundRow): LoadedRowThumbnail? {
        if (!row.hasThumbnail) return null
        val key = keyFor(row)
        return memCache[key]?.takeUnless { it.bitmap.isRecycled }
    }

    fun cancelInFlight() {
        generation++
        pendingQueue.clear()
        queuedKeys.clear()
        inFlightKeys.clear()
    }

    fun reset() {
        cancelInFlight()
        activeRevision = null
        failedKeys.clear()
        memCache.evictAll()
    }

    fun schedule(
        entries: Entries?,
        revision: String?,
        first: Int,
        visibleCount: Int,
    ) {
        if (entries == null || revision == null) return
        if (activeRevision != revision) {
            cancelInFlight()
            activeRevision = revision
            failedKeys.clear()
        } else {
            pendingQueue.clear()
            queuedKeys.clear()
        }
        val candidates = entries.sliceRows(first, visibleCount + LOOKAHEAD_ROWS)
        for (row in candidates) {
            if (!row.hasThumbnail) continue
            val key = keyFor(row)
            val alreadyCached = memCache[key]?.takeUnless { it.bitmap.isRecycled } != null
            val busy = key in inFlightKeys || key in queuedKeys
            if (!alreadyCached && !busy && key !in failedKeys) {
                queuedKeys.add(key)
                pendingQueue.addLast(QueuedRequest(row.path, key, revision, generation))
            }
        }
        drainQueue()
    }

    private fun drainQueue() {
        while (inFlightKeys.size < MAX_IN_FLIGHT && pendingQueue.isNotEmpty()) {
            val next = pendingQueue.removeFirst()
            queuedKeys.remove(next.key)
            if (next.generation != generation || next.revision != activeRevision) continue
            inFlightKeys.add(next.key)
            loadFromDiskOrNative(next)
        }
    }

    private fun loadFromDiskOrNative(req: QueuedRequest) {
        diskCache.readAsync(req.key) { diskBitmap ->
            main.post {
                if (req.generation != generation || req.revision != activeRevision) {
                    inFlightKeys.remove(req.key)
                    diskBitmap?.recycle()
                    return@post
                }
                if (diskBitmap != null) {
                    inFlightKeys.remove(req.key)
                    memCache.put(req.key, LoadedRowThumbnail(diskBitmap, isVideo = req.key.isVideo))
                    onUpdated?.invoke()
                    drainQueue()
                } else {
                    fetchFromNative(req)
                }
            }
        }
    }

    private fun fetchFromNative(req: QueuedRequest) {
        val query =
            request("entry_thumbnail")
                .put("path", req.path)
                .put("maxSize", req.key.maxSize)
        activity.phone.submitBinary(query) { response ->
            inFlightKeys.remove(req.key)
            val stale = req.generation != generation || req.revision != activeRevision
            if (!stale) {
                applyNativeResponse(req, response)
                drainQueue()
            }
        }
    }

    private fun applyNativeResponse(
        req: QueuedRequest,
        response: NativeBinaryResponse?,
    ) {
        val rawBytes = response?.bytes
        val bitmap =
            if (response != null && rawBytes != null && !response.json.has("error")) {
                val width = response.json.optInt("width", 0)
                val height = response.json.optInt("height", 0)
                ThumbnailSlotRenderer.decodeRgbaBitmap(width, height, rawBytes, response.offset, response.length)
            } else {
                null
            }
        if (bitmap == null) {
            if (failedKeys.size > MAX_FAILED_KEYS) failedKeys.clear()
            failedKeys.add(req.key)
            return
        }
        val isVideo = response?.json?.optString("mediaKind", "image") == "video"
        memCache.put(req.key, LoadedRowThumbnail(bitmap, isVideo))
        diskCache.writeAsync(req.key, bitmap)
        onUpdated?.invoke()
    }

    private fun keyFor(row: BoundRow): ThumbnailKey =
        ThumbnailKey(
            path = row.path,
            sizeBytes = row.sizeBytes,
            modifiedUnixSecs = row.modifiedUnixSecs ?: -1L,
            maxSize = THUMBNAIL_MAX_PX,
            isVideo = row.inspectableVideo,
        )

    private data class QueuedRequest(
        val path: String,
        val key: ThumbnailKey,
        val revision: String,
        val generation: Int,
    )

    private companion object {
        const val CACHE_SUBDIR = "row_thumbs"
        const val DEFAULT_MEM_CAP_BYTES = 8 * 1024 * 1024
        const val THUMBNAIL_MAX_PX = 96
        const val MAX_IN_FLIGHT = 2
        const val LOOKAHEAD_ROWS = 4
        const val MAX_FAILED_KEYS = 512
    }
}

internal class ThumbnailDrawScratch {
    val bitmapPaint =
        Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG).apply {
            isDither = true
        }
    val overlayPaint = Paint(Paint.ANTI_ALIAS_FLAG)
    val clipPath = Path()
    val slotRect = RectF()
    val srcRect = Rect()
}

internal object ThumbnailSlotRenderer {
    private const val CORNER_RADIUS_DP = 6f
    private const val TARGET_SLOT_DP = 36f
    private const val SLOT_MARGIN_DP = 6f
    private const val BORDER_STROKE_DP = 1f
    private const val BADGE_SIZE_RATIO = 0.42f
    private const val BADGE_BG_ALPHA = 170
    private const val HALF = 2f
    private const val TRI_LEFT_RATIO = 0.28f
    private const val TRI_RIGHT_RATIO = 0.34f
    private const val TRI_VERT_RATIO = 0.32f
    private const val RGBA_BYTES = 4
    private const val OPAQUE_ALPHA = 255

    fun decodeRgbaBitmap(
        width: Int,
        height: Int,
        bytes: ByteArray,
        offset: Int,
        length: Int,
    ): Bitmap? {
        val validDims = width > 0 && height > 0
        val expected = if (validDims) width * height * RGBA_BYTES else 0
        val validBuf = validDims && length >= expected && offset + expected <= bytes.size
        return if (validBuf) {
            Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888).also { bitmap ->
                bitmap.copyPixelsFromBuffer(ByteBuffer.wrap(bytes, offset, expected))
            }
        } else {
            null
        }
    }

    fun drawInSlot(
        canvas: Canvas,
        iconRect: RectDp,
        style: RowStyle,
        thumb: LoadedRowThumbnail,
        scratch: ThumbnailDrawScratch,
    ) {
        if (thumb.bitmap.isRecycled) return
        val density = style.density
        val maxSideDp = (min(iconRect.width, iconRect.height) - SLOT_MARGIN_DP * HALF).coerceAtLeast(0f)
        val sidePx = min(TARGET_SLOT_DP, maxSideDp) * density
        if (sidePx <= 1f) return
        val cx = iconRect.centerX(density)
        val cy = iconRect.centerY(density)
        val halfSide = sidePx / HALF
        scratch.slotRect.set(cx - halfSide, cy - halfSide, cx + halfSide, cy + halfSide)
        val radius = CORNER_RADIUS_DP * density
        scratch.clipPath.reset()
        scratch.clipPath.addRoundRect(scratch.slotRect, radius, radius, Path.Direction.CW)

        val bw = thumb.bitmap.width
        val bh = thumb.bitmap.height
        val cropSide = min(bw, bh)
        val cropX = (bw - cropSide) / 2
        val cropY = (bh - cropSide) / 2
        scratch.srcRect.set(cropX, cropY, cropX + cropSide, cropY + cropSide)

        canvas.save()
        canvas.clipPath(scratch.clipPath)
        canvas.drawBitmap(thumb.bitmap, scratch.srcRect, scratch.slotRect, scratch.bitmapPaint)
        if (thumb.isVideo) {
            drawVideoPlayBadge(canvas, cx, cy, sidePx, scratch)
        }
        canvas.restore()

        scratch.overlayPaint.style = Paint.Style.STROKE
        scratch.overlayPaint.strokeWidth = BORDER_STROKE_DP * density
        scratch.overlayPaint.color = style.divider
        canvas.drawRoundRect(scratch.slotRect, radius, radius, scratch.overlayPaint)
    }

    private fun drawVideoPlayBadge(
        canvas: Canvas,
        cx: Float,
        cy: Float,
        slotSidePx: Float,
        scratch: ThumbnailDrawScratch,
    ) {
        val badgeRadius = (slotSidePx * BADGE_SIZE_RATIO) / HALF
        scratch.overlayPaint.style = Paint.Style.FILL
        scratch.overlayPaint.color = Color.BLACK
        scratch.overlayPaint.alpha = BADGE_BG_ALPHA
        canvas.drawCircle(cx, cy, badgeRadius, scratch.overlayPaint)

        scratch.clipPath.reset()
        scratch.clipPath.moveTo(cx - badgeRadius * TRI_LEFT_RATIO, cy - badgeRadius * TRI_VERT_RATIO)
        scratch.clipPath.lineTo(cx + badgeRadius * TRI_RIGHT_RATIO, cy)
        scratch.clipPath.lineTo(cx - badgeRadius * TRI_LEFT_RATIO, cy + badgeRadius * TRI_VERT_RATIO)
        scratch.clipPath.close()
        scratch.overlayPaint.color = Color.WHITE
        scratch.overlayPaint.alpha = OPAQUE_ALPHA
        canvas.drawPath(scratch.clipPath, scratch.overlayPaint)
    }
}
