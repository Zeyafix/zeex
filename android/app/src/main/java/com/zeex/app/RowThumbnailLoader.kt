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

internal const val DEFAULT_THUMBNAIL_SLOT_DP = 56
internal const val THUMBNAIL_SLOT_PAD_DP = 6
private const val THUMBNAIL_MIN_PX = 128
private const val THUMBNAIL_MAX_PX = 192
private const val THUMBNAIL_BUCKET_PX = 32
private const val MIN_DENSITY = 0.5f

internal fun requestedThumbnailPixels(
    slotDp: Int,
    density: Float,
): Int {
    val scaled = kotlin.math.ceil(slotDp.coerceAtLeast(1) * density.coerceAtLeast(MIN_DENSITY)).toInt()
    val floored = maxOf(scaled, THUMBNAIL_MIN_PX)
    val bucketed = ((floored + THUMBNAIL_BUCKET_PX - 1) / THUMBNAIL_BUCKET_PX) * THUMBNAIL_BUCKET_PX
    return bucketed.coerceIn(THUMBNAIL_MIN_PX, THUMBNAIL_MAX_PX)
}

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
    private var targetSlotDp = DEFAULT_THUMBNAIL_SLOT_DP
    private var onUpdated: (() -> Unit)? = null

    fun setOnUpdated(callback: () -> Unit) {
        onUpdated = callback
    }

    fun setTargetSlotDp(slotDp: Int) {
        if (slotDp > 0) {
            targetSlotDp = slotDp
        }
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
            maxSize = requestedThumbnailPixels(targetSlotDp, activity.resources.displayMetrics.density),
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
        const val MAX_IN_FLIGHT = 2
        const val LOOKAHEAD_ROWS = 4
        const val MAX_FAILED_KEYS = 512
    }
}

internal data class AspectFitBox(
    val left: Float,
    val top: Float,
    val width: Float,
    val height: Float,
)

internal data class ThumbnailDrawTarget(
    val iconRect: RectDp,
    val thumbnailSizeDp: Int,
    val isCut: Boolean,
    val badgeIcon: Bitmap? = null,
)

internal class ThumbnailDrawScratch {
    val bitmapPaint =
        Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG).apply {
            isDither = true
        }
    val overlayPaint = Paint(Paint.ANTI_ALIAS_FLAG)
    val clipPath = Path()
    val slotRect = RectF()
    val dstRect = RectF()
    val srcRect = Rect()
}

internal object ThumbnailSlotRenderer {
    private const val CORNER_RADIUS_DP = 8f
    private const val SLOT_MARGIN_DP = 6f
    private const val BORDER_STROKE_DP = 1f
    private const val BADGE_SIZE_RATIO = 0.36f
    private const val CORNER_BADGE_RATIO = 0.36f
    private const val CORNER_BADGE_MIN_DP = 18f
    private const val CORNER_BADGE_MAX_DP = 28f
    private const val CORNER_BADGE_MAX_SHARE = 0.48f
    private const val CORNER_BADGE_MIN_SLOT_DP = 24f
    private const val CORNER_BADGE_INSET_DP = 2f
    private const val CORNER_BADGE_RADIUS_DP = 5f
    private const val CORNER_BADGE_INNER_PAD_DP = 2.5f
    private const val FALLBACK_BOX_LEFT = 0.12f
    private const val FALLBACK_BOX_TOP = 0.24f
    private const val FALLBACK_BOX_RIGHT = 0.24f
    private const val FALLBACK_BOX_BOTTOM = 0.12f
    private const val FALLBACK_ARROW_START = 0.44f
    private const val FALLBACK_ARROW_END = 0.56f
    private const val FALLBACK_ARROW_WING = 0.42f
    private const val FALLBACK_STROKE_DP = 1.4f
    private const val FALLBACK_BOX_RADIUS_DP = 1.5f
    private const val BADGE_BG_ALPHA = 170
    private const val BACKDROP_DIVIDER_BLEND = 0.45f
    private const val CUT_ALPHA = 132
    private const val HALF = 2f
    private const val TRI_LEFT_RATIO = 0.28f
    private const val TRI_RIGHT_RATIO = 0.34f
    private const val TRI_VERT_RATIO = 0.32f
    private const val RGBA_BYTES = 4
    private const val OPAQUE_ALPHA = 255
    private const val CHANNEL_MASK = 0xFF
    private const val RED_SHIFT = 16
    private const val GREEN_SHIFT = 8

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

    fun computeSlotRect(
        iconRect: RectDp,
        thumbnailSizeDp: Int,
        density: Float,
        out: RectF,
    ): Boolean {
        val maxSideDp = (min(iconRect.width, iconRect.height) - SLOT_MARGIN_DP * HALF).coerceAtLeast(0f)
        val sidePx = min(thumbnailSizeDp.toFloat(), maxSideDp) * density
        if (sidePx <= 1f) return false
        val cx = iconRect.centerX(density)
        val cy = iconRect.centerY(density)
        val halfSide = sidePx / HALF
        out.set(cx - halfSide, cy - halfSide, cx + halfSide, cy + halfSide)
        return true
    }

    fun computeAspectFitBox(
        slot: AspectFitBox,
        imageWidth: Int,
        imageHeight: Int,
    ): AspectFitBox? {
        val valid = imageWidth > 0 && imageHeight > 0 && slot.width > 0f && slot.height > 0f
        if (!valid) return null
        val bw = imageWidth.toFloat()
        val bh = imageHeight.toFloat()
        val scale = min(slot.width / bw, slot.height / bh)
        val drawW = (bw * scale).coerceIn(1f, slot.width)
        val drawH = (bh * scale).coerceIn(1f, slot.height)
        val left = slot.left + (slot.width - drawW) / HALF
        val top = slot.top + (slot.height - drawH) / HALF
        return AspectFitBox(left = left, top = top, width = drawW, height = drawH)
    }

    fun computeAspectFitRect(
        slot: RectF,
        imageWidth: Int,
        imageHeight: Int,
        out: RectF,
    ): Boolean {
        val fit =
            computeAspectFitBox(
                AspectFitBox(slot.left, slot.top, slot.width(), slot.height()),
                imageWidth,
                imageHeight,
            ) ?: return false
        out.set(fit.left, fit.top, fit.left + fit.width, fit.top + fit.height)
        return true
    }

    fun computeCornerBadgeBox(slot: AspectFitBox): AspectFitBox? {
        val minSide = min(slot.width, slot.height)
        if (minSide < CORNER_BADGE_MIN_SLOT_DP) return null
        val size =
            (minSide * CORNER_BADGE_RATIO)
                .coerceIn(CORNER_BADGE_MIN_DP, CORNER_BADGE_MAX_DP)
                .coerceAtMost(minSide * CORNER_BADGE_MAX_SHARE)
        return AspectFitBox(
            left = slot.left + slot.width - size - CORNER_BADGE_INSET_DP,
            top = slot.top + slot.height - size - CORNER_BADGE_INSET_DP,
            width = size,
            height = size,
        )
    }

    fun blendBackdropColor(
        surface: Int,
        divider: Int,
    ): Int {
        val keep = 1f - BACKDROP_DIVIDER_BLEND
        val sr = (surface shr RED_SHIFT) and CHANNEL_MASK
        val sg = (surface shr GREEN_SHIFT) and CHANNEL_MASK
        val sb = surface and CHANNEL_MASK
        val dr = (divider shr RED_SHIFT) and CHANNEL_MASK
        val dg = (divider shr GREEN_SHIFT) and CHANNEL_MASK
        val db = divider and CHANNEL_MASK
        val r = (sr * keep + dr * BACKDROP_DIVIDER_BLEND).toInt().coerceIn(0, CHANNEL_MASK)
        val g = (sg * keep + dg * BACKDROP_DIVIDER_BLEND).toInt().coerceIn(0, CHANNEL_MASK)
        val b = (sb * keep + db * BACKDROP_DIVIDER_BLEND).toInt().coerceIn(0, CHANNEL_MASK)
        return Color.rgb(r, g, b)
    }

    fun drawInSlot(
        canvas: Canvas,
        target: ThumbnailDrawTarget,
        style: RowStyle,
        thumb: LoadedRowThumbnail,
        scratch: ThumbnailDrawScratch,
    ) {
        val density = style.density
        val ready =
            !thumb.bitmap.isRecycled &&
                computeSlotRect(target.iconRect, target.thumbnailSizeDp, density, scratch.slotRect) &&
                computeAspectFitRect(scratch.slotRect, thumb.bitmap.width, thumb.bitmap.height, scratch.dstRect)
        if (!ready) return
        val bw = thumb.bitmap.width
        val bh = thumb.bitmap.height

        val radius = CORNER_RADIUS_DP * density
        scratch.clipPath.reset()
        scratch.clipPath.addRoundRect(scratch.slotRect, radius, radius, Path.Direction.CW)
        scratch.srcRect.set(0, 0, bw, bh)

        val alpha = if (target.isCut) CUT_ALPHA else OPAQUE_ALPHA
        canvas.save()
        canvas.clipPath(scratch.clipPath)
        scratch.overlayPaint.style = Paint.Style.FILL
        scratch.overlayPaint.color = blendBackdropColor(style.surface, style.divider)
        scratch.overlayPaint.alpha = alpha
        canvas.drawRect(scratch.slotRect, scratch.overlayPaint)

        scratch.bitmapPaint.alpha = alpha
        canvas.drawBitmap(thumb.bitmap, scratch.srcRect, scratch.dstRect, scratch.bitmapPaint)
        scratch.bitmapPaint.alpha = OPAQUE_ALPHA
        if (thumb.isVideo) {
            drawVideoPlayBadge(canvas, scratch.slotRect, target.isCut, scratch)
        }
        canvas.restore()

        scratch.overlayPaint.style = Paint.Style.STROKE
        scratch.overlayPaint.strokeWidth = BORDER_STROKE_DP * density
        scratch.overlayPaint.color = style.divider
        scratch.overlayPaint.alpha = alpha
        canvas.drawRoundRect(scratch.slotRect, radius, radius, scratch.overlayPaint)
        scratch.overlayPaint.alpha = OPAQUE_ALPHA

        drawCornerHandlerBadge(canvas, target, style, scratch)
    }

    private fun drawCornerHandlerBadge(
        canvas: Canvas,
        target: ThumbnailDrawTarget,
        style: RowStyle,
        scratch: ThumbnailDrawScratch,
    ) {
        val density = style.density
        val slotDp =
            AspectFitBox(
                left = scratch.slotRect.left / density,
                top = scratch.slotRect.top / density,
                width = scratch.slotRect.width() / density,
                height = scratch.slotRect.height() / density,
            )
        val badgeDp = computeCornerBadgeBox(slotDp) ?: return
        val left = badgeDp.left * density
        val top = badgeDp.top * density
        val right = (badgeDp.left + badgeDp.width) * density
        val bottom = (badgeDp.top + badgeDp.height) * density
        scratch.dstRect.set(left, top, right, bottom)
        val alpha = if (target.isCut) CUT_ALPHA else OPAQUE_ALPHA
        val badgeRadius = CORNER_BADGE_RADIUS_DP * density

        scratch.overlayPaint.style = Paint.Style.FILL
        scratch.overlayPaint.color = style.surface
        scratch.overlayPaint.alpha = alpha
        canvas.drawRoundRect(scratch.dstRect, badgeRadius, badgeRadius, scratch.overlayPaint)

        val pad = CORNER_BADGE_INNER_PAD_DP * density
        val icon = target.badgeIcon?.takeUnless { it.isRecycled }
        if (icon != null) {
            scratch.dstRect.set(left + pad, top + pad, right - pad, bottom - pad)
            scratch.srcRect.set(0, 0, icon.width, icon.height)
            scratch.bitmapPaint.alpha = alpha
            canvas.drawBitmap(icon, scratch.srcRect, scratch.dstRect, scratch.bitmapPaint)
            scratch.bitmapPaint.alpha = OPAQUE_ALPHA
            scratch.dstRect.set(left, top, right, bottom)
        } else {
            drawCornerFallbackGlyph(canvas, style, alpha, scratch)
        }

        scratch.overlayPaint.style = Paint.Style.STROKE
        scratch.overlayPaint.strokeWidth = BORDER_STROKE_DP * density
        scratch.overlayPaint.color = style.divider
        scratch.overlayPaint.alpha = alpha
        canvas.drawRoundRect(scratch.dstRect, badgeRadius, badgeRadius, scratch.overlayPaint)
        scratch.overlayPaint.alpha = OPAQUE_ALPHA
    }

    private fun drawCornerFallbackGlyph(
        canvas: Canvas,
        style: RowStyle,
        alpha: Int,
        scratch: ThumbnailDrawScratch,
    ) {
        val density = style.density
        val pad = CORNER_BADGE_INNER_PAD_DP * density
        val il = scratch.dstRect.left + pad
        val itop = scratch.dstRect.top + pad
        val ir = scratch.dstRect.right - pad
        val ib = scratch.dstRect.bottom - pad
        val w = (ir - il).coerceAtLeast(1f)
        val h = (ib - itop).coerceAtLeast(1f)
        scratch.overlayPaint.style = Paint.Style.STROKE
        scratch.overlayPaint.strokeCap = Paint.Cap.ROUND
        scratch.overlayPaint.strokeJoin = Paint.Join.ROUND
        scratch.overlayPaint.strokeWidth = FALLBACK_STROKE_DP * density
        scratch.overlayPaint.color = style.muted
        scratch.overlayPaint.alpha = alpha
        val boxRadius = FALLBACK_BOX_RADIUS_DP * density
        canvas.drawRoundRect(
            il + w * FALLBACK_BOX_LEFT,
            itop + h * FALLBACK_BOX_TOP,
            ir - w * FALLBACK_BOX_RIGHT,
            ib - h * FALLBACK_BOX_BOTTOM,
            boxRadius,
            boxRadius,
            scratch.overlayPaint,
        )
        val tipX = ir - w * FALLBACK_BOX_LEFT
        val tipY = itop + h * FALLBACK_BOX_LEFT
        canvas.drawLine(il + w * FALLBACK_ARROW_START, itop + h * FALLBACK_ARROW_END, tipX, tipY, scratch.overlayPaint)
        canvas.drawLine(ir - w * FALLBACK_ARROW_WING, tipY, tipX, tipY, scratch.overlayPaint)
        canvas.drawLine(tipX, itop + h * FALLBACK_ARROW_WING, tipX, tipY, scratch.overlayPaint)
    }

    private fun drawVideoPlayBadge(
        canvas: Canvas,
        slotRect: RectF,
        isCut: Boolean,
        scratch: ThumbnailDrawScratch,
    ) {
        val cx = slotRect.centerX()
        val cy = slotRect.centerY()
        val badgeRadius = (slotRect.width() * BADGE_SIZE_RATIO) / HALF
        val bgAlpha = if (isCut) (BADGE_BG_ALPHA * CUT_ALPHA) / OPAQUE_ALPHA else BADGE_BG_ALPHA
        val fgAlpha = if (isCut) CUT_ALPHA else OPAQUE_ALPHA
        scratch.overlayPaint.style = Paint.Style.FILL
        scratch.overlayPaint.color = Color.BLACK
        scratch.overlayPaint.alpha = bgAlpha
        canvas.drawCircle(cx, cy, badgeRadius, scratch.overlayPaint)

        scratch.clipPath.reset()
        scratch.clipPath.moveTo(cx - badgeRadius * TRI_LEFT_RATIO, cy - badgeRadius * TRI_VERT_RATIO)
        scratch.clipPath.lineTo(cx + badgeRadius * TRI_RIGHT_RATIO, cy)
        scratch.clipPath.lineTo(cx - badgeRadius * TRI_LEFT_RATIO, cy + badgeRadius * TRI_VERT_RATIO)
        scratch.clipPath.close()
        scratch.overlayPaint.color = Color.WHITE
        scratch.overlayPaint.alpha = fgAlpha
        canvas.drawPath(scratch.clipPath, scratch.overlayPaint)
    }
}
