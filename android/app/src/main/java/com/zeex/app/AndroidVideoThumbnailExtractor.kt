package com.zeex.app

import android.graphics.Bitmap
import android.media.MediaMetadataRetriever
import android.media.ThumbnailUtils
import android.util.Size
import java.io.ByteArrayOutputStream
import java.io.File
import java.nio.ByteBuffer
import kotlin.math.max
import kotlin.math.roundToInt

object AndroidVideoThumbnailExtractor {
    private const val HEADER_BYTES = 8
    private const val RGBA_BYTES_PER_PIXEL = 4
    private const val MIN_DIM_PX = 32
    private const val MAX_DIM_PX = 192
    private const val MAX_WEBP_QUALITY = 100
    private const val OPAQUE_ALPHA = 255
    private const val HALF_ALPHA = 127
    private const val BYTE_MASK = 0xFF
    private const val ALPHA_OFFSET = 3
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
    fun encodeWebpLossy(
        width: Int,
        height: Int,
        rgba: ByteArray,
        quality: Int,
    ): ByteArray? {
        val validDims = width in 1..MAX_DIM_PX && height in 1..MAX_DIM_PX
        val expected = if (validDims) width * height * RGBA_BYTES_PER_PIXEL else 0
        if (!validDims || rgba.size != expected) return null
        val clampedQuality = quality.coerceIn(1, MAX_WEBP_QUALITY)
        val pixels = premultiplyIfTransparent(rgba)
        return runCatching {
            val bitmap = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888)
            try {
                bitmap.copyPixelsFromBuffer(ByteBuffer.wrap(pixels))
                val out = ByteArrayOutputStream()
                val ok = bitmap.compress(Bitmap.CompressFormat.WEBP_LOSSY, clampedQuality, out)
                if (ok) out.toByteArray() else null
            } finally {
                bitmap.recycle()
            }
        }.getOrNull()
    }

    internal fun premultiplyIfTransparent(rgba: ByteArray): ByteArray {
        var hasAlpha = false
        var idx = ALPHA_OFFSET
        while (idx < rgba.size) {
            if ((rgba[idx].toInt() and BYTE_MASK) < OPAQUE_ALPHA) {
                hasAlpha = true
                break
            }
            idx += RGBA_BYTES_PER_PIXEL
        }
        if (!hasAlpha) return rgba
        val out = ByteArray(rgba.size)
        var i = 0
        while (i < rgba.size) {
            val a = rgba[i + ALPHA_OFFSET].toInt() and BYTE_MASK
            if (a == OPAQUE_ALPHA) {
                out[i] = rgba[i]
                out[i + 1] = rgba[i + 1]
                out[i + 2] = rgba[i + 2]
                out[i + ALPHA_OFFSET] = rgba[i + ALPHA_OFFSET]
            } else if (a > 0) {
                val r = rgba[i].toInt() and BYTE_MASK
                val g = rgba[i + 1].toInt() and BYTE_MASK
                val b = rgba[i + 2].toInt() and BYTE_MASK
                out[i] = ((r * a + HALF_ALPHA) / OPAQUE_ALPHA).toByte()
                out[i + 1] = ((g * a + HALF_ALPHA) / OPAQUE_ALPHA).toByte()
                out[i + 2] = ((b * a + HALF_ALPHA) / OPAQUE_ALPHA).toByte()
                out[i + ALPHA_OFFSET] = a.toByte()
            }
            i += RGBA_BYTES_PER_PIXEL
        }
        return out
    }

    private const val DIMS_ARRAY_LEN = 3

    @JvmStatic
    fun decodeElementaryFramePacked(
        mimeType: String,
        dims: IntArray,
        codecConfig: ByteArray?,
        frameData: ByteArray,
    ): ByteArray? {
        if (dims.size < DIMS_ARRAY_LEN) return null
        val bound = dims[2].coerceIn(MIN_DIM_PX, MAX_DIM_PX)
        return AndroidElementaryFrameDecoder.decodePacked(
            ElementaryDecodeRequest(
                mimeType = mimeType,
                width = dims[0],
                height = dims[1],
                codecConfig = codecConfig,
                frameData = frameData,
                boundPx = bound,
            ),
        )
    }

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
                extractBestRetrieverFrame(retriever, path, bound)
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

private const val RETRIEVER_REPRESENTATIVE_TIME_US = -1L

private fun extractBestRetrieverFrame(
    retriever: MediaMetadataRetriever,
    path: String,
    bound: Int,
): Bitmap? {
    retriever.setDataSource(path)
    return tryRetrieverFrame {
        retriever.getScaledFrameAtTime(
            RETRIEVER_REPRESENTATIVE_TIME_US,
            MediaMetadataRetriever.OPTION_CLOSEST_SYNC,
            bound,
            bound,
        )
    } ?: tryRetrieverFrame {
        retriever.getScaledFrameAtTime(
            0L,
            MediaMetadataRetriever.OPTION_CLOSEST_SYNC,
            bound,
            bound,
        )
    } ?: tryRetrieverFrame {
        retriever.getScaledFrameAtTime(
            0L,
            MediaMetadataRetriever.OPTION_NEXT_SYNC,
            bound,
            bound,
        )
    } ?: tryRetrieverFrame {
        retriever.getFrameAtTime(
            RETRIEVER_REPRESENTATIVE_TIME_US,
            MediaMetadataRetriever.OPTION_CLOSEST_SYNC,
        )
    } ?: tryRetrieverFrame {
        retriever.getFrameAtTime(0L, MediaMetadataRetriever.OPTION_CLOSEST)
    } ?: tryRetrieverFrame {
        retriever.getFrameAtIndex(0)
    }
}

private fun tryRetrieverFrame(block: () -> Bitmap?): Bitmap? = runCatching(block).getOrNull()
