package com.zeex.app

import android.graphics.Bitmap
import android.media.MediaMetadataRetriever
import android.media.ThumbnailUtils
import android.util.Size
import java.io.File
import java.nio.ByteBuffer
import kotlin.math.max
import kotlin.math.roundToInt

object AndroidVideoThumbnailExtractor {
    private const val HEADER_BYTES = 8
    private const val RGBA_BYTES_PER_PIXEL = 4
    private const val MIN_DIM_PX = 32
    private const val MAX_DIM_PX = 192
    private const val REPRESENTATIVE_TIME_US = -1L
    private const val RIGHT_ANGLE_DEG = 90
    private const val STRAIGHT_ANGLE_DEG = 180
    private const val BITS_PER_KILOBIT = 1000L
    private const val BITRATE_ROUND_HALF = 500L

    @JvmStatic
    fun extractAudioBitrateKbps(path: String): Long {
        val file = File(path)
        if (!file.isFile || file.length() <= 0L) return -1L
        return runCatching {
            MediaMetadataRetriever().use { retriever ->
                retriever.setDataSource(file.absolutePath)
                val rawBps =
                    retriever
                        .extractMetadata(MediaMetadataRetriever.METADATA_KEY_BITRATE)
                        ?.toLongOrNull()
                        ?.takeIf { it > 0L }
                if (rawBps != null) {
                    ((rawBps + BITRATE_ROUND_HALF) / BITS_PER_KILOBIT).coerceAtLeast(1L)
                } else {
                    -1L
                }
            }
        }.getOrDefault(-1L)
    }

    @JvmStatic
    fun extractMetadata(path: String): LongArray? {
        val file = File(path)
        if (!file.isFile || file.length() <= 0L) return null
        return runCatching {
            MediaMetadataRetriever().use { retriever ->
                retriever.setDataSource(file.absolutePath)
                readRetrieverMetadata(retriever)
            }
        }.getOrNull()
    }

    private fun readRetrieverMetadata(retriever: MediaMetadataRetriever): LongArray? {
        val rawWidth = retrieverLong(retriever, MediaMetadataRetriever.METADATA_KEY_VIDEO_WIDTH)
        val rawHeight = retrieverLong(retriever, MediaMetadataRetriever.METADATA_KEY_VIDEO_HEIGHT)
        val rotation = retrieverLong(retriever, MediaMetadataRetriever.METADATA_KEY_VIDEO_ROTATION).toInt()
        val rawDuration = retriever.extractMetadata(MediaMetadataRetriever.METADATA_KEY_DURATION)?.toLongOrNull()
        val durationMs = rawDuration?.takeIf { it >= 0L } ?: -1L
        val normalizedRotation = ((rotation % STRAIGHT_ANGLE_DEG) + STRAIGHT_ANGLE_DEG) % STRAIGHT_ANGLE_DEG
        val rotated = normalizedRotation == RIGHT_ANGLE_DEG
        val width = if (rotated) rawHeight else rawWidth
        val height = if (rotated) rawWidth else rawHeight
        val hasDims = width > 0L && height > 0L
        return if (!hasDims && durationMs < 0L) {
            null
        } else {
            longArrayOf(
                if (hasDims) width else 0L,
                if (hasDims) height else 0L,
                durationMs,
            )
        }
    }

    private fun retrieverLong(
        retriever: MediaMetadataRetriever,
        key: Int,
    ): Long = retriever.extractMetadata(key)?.toLongOrNull() ?: 0L

    @JvmStatic
    fun extractPacked(
        path: String,
        maxDimensionPx: Int,
    ): ByteArray? {
        val file = File(path)
        val bound = maxDimensionPx.coerceIn(MIN_DIM_PX, MAX_DIM_PX)
        val raw =
            if (file.isFile && file.length() > 0L) {
                decodeFrame(file, bound)
            } else {
                null
            }
        return raw?.let { packRgba(it, bound) }
    }

    private fun decodeFrame(
        file: File,
        bound: Int,
    ): Bitmap? {
        val viaUtils =
            runCatching {
                ThumbnailUtils.createVideoThumbnail(file, Size(bound, bound), null)
            }.getOrNull()
        return viaUtils ?: decodeWithRetriever(file.absolutePath, bound)
    }

    private fun decodeWithRetriever(
        path: String,
        bound: Int,
    ): Bitmap? =
        runCatching {
            MediaMetadataRetriever().use { retriever ->
                retriever.setDataSource(path)
                retriever.getScaledFrameAtTime(
                    REPRESENTATIVE_TIME_US,
                    MediaMetadataRetriever.OPTION_CLOSEST_SYNC,
                    bound,
                    bound,
                ) ?: retriever.getScaledFrameAtTime(
                    0L,
                    MediaMetadataRetriever.OPTION_CLOSEST_SYNC,
                    bound,
                    bound,
                )
            }
        }.getOrNull()

    private fun packRgba(
        source: Bitmap,
        bound: Int,
    ): ByteArray? {
        var scaled: Bitmap? = null
        var argb: Bitmap? = null
        return try {
            val working = scaleDownIfNeeded(source, bound).also { if (it !== source) scaled = it }
            val rgbaBitmap =
                if (working.config == Bitmap.Config.ARGB_8888) {
                    working
                } else {
                    working.copy(Bitmap.Config.ARGB_8888, false)?.also { argb = it }
                }
            if (rgbaBitmap == null || rgbaBitmap.width <= 0 || rgbaBitmap.height <= 0) {
                null
            } else {
                val width = rgbaBitmap.width
                val height = rgbaBitmap.height
                val pixelBytes = width * height * RGBA_BYTES_PER_PIXEL
                val out = ByteArray(HEADER_BYTES + pixelBytes)
                val header = ByteBuffer.wrap(out, 0, HEADER_BYTES)
                header.putInt(width)
                header.putInt(height)
                rgbaBitmap.copyPixelsToBuffer(ByteBuffer.wrap(out, HEADER_BYTES, pixelBytes))
                out
            }
        } finally {
            argb?.recycle()
            scaled?.recycle()
            source.recycle()
        }
    }

    private fun scaleDownIfNeeded(
        bitmap: Bitmap,
        bound: Int,
    ): Bitmap {
        val maxSide = max(bitmap.width, bitmap.height)
        if (maxSide <= bound || maxSide <= 0) return bitmap
        val scale = bound.toFloat() / maxSide.toFloat()
        val targetW = (bitmap.width * scale).roundToInt().coerceIn(1, bound)
        val targetH = (bitmap.height * scale).roundToInt().coerceIn(1, bound)
        return Bitmap.createScaledBitmap(bitmap, targetW, targetH, true)
    }
}
