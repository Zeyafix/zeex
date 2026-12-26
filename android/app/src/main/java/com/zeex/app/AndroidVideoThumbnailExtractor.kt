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
