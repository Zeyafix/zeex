package com.zeex.app

import android.app.Activity
import android.graphics.Bitmap
import android.os.Handler
import android.os.Looper
import android.view.View
import org.json.JSONArray
import org.json.JSONObject
import java.nio.ByteBuffer

private const val MIN_PREVIEW_PX = 256
private const val MAX_PREVIEW_PX = 1600
private const val DEFAULT_FRAME_DELAY_MS = 100L
private const val MIN_FRAME_DELAY_MS = 20L
private const val RGBA_BYTES_PER_PIXEL = 4

internal data class AnimationFrameSlice(
    val offset: Int,
    val length: Int,
    val delayMs: Long,
)

internal class AnimationPlayback(
    bytes: ByteArray,
    private val frames: List<AnimationFrameSlice>,
    loopCount: Int?,
    onFrame: (ByteArray, Int, Int) -> Unit,
) {
    private val handler = Handler(Looper.getMainLooper())
    private var frameIndex = 0
    private var completedLoops = 0
    private var running = false

    private val tick =
        object : Runnable {
            override fun run() {
                if (!running || frames.size <= 1) return
                val nextIndex = frameIndex + 1
                if (nextIndex >= frames.size) {
                    completedLoops++
                    if (loopCount != null && completedLoops >= loopCount) {
                        running = false
                        return
                    }
                    frameIndex = 0
                } else {
                    frameIndex = nextIndex
                }
                val slice = frames[frameIndex]
                onFrame(bytes, slice.offset, slice.length)
                handler.postDelayed(this, slice.delayMs)
            }
        }

    fun start() {
        if (running || frames.size <= 1) return
        running = true
        handler.postDelayed(tick, frames[frameIndex].delayMs)
    }

    fun pause() {
        running = false
        handler.removeCallbacks(tick)
    }

    fun stop() {
        running = false
        handler.removeCallbacks(tick)
        frameIndex = 0
        completedLoops = 0
    }
}

private fun parseAnimationSlices(
    framesArray: JSONArray?,
    baseOffset: Int,
    totalLength: Int,
    expectedFrameBytes: Int,
): List<AnimationFrameSlice> {
    if (framesArray == null || framesArray.length() == 0) return emptyList()
    val slices = ArrayList<AnimationFrameSlice>(framesArray.length())
    var cursor = baseOffset
    val limit = baseOffset + totalLength
    for (idx in 0 until framesArray.length()) {
        val item = framesArray.getJSONObject(idx)
        val byteLen = item.optInt("byteLength", expectedFrameBytes)
        val delayMs = item.optLong("delayMs", DEFAULT_FRAME_DELAY_MS).coerceAtLeast(MIN_FRAME_DELAY_MS)
        if (byteLen != expectedFrameBytes || cursor + byteLen > limit) break
        slices.add(AnimationFrameSlice(cursor, byteLen, delayMs))
        cursor += byteLen
    }
    return slices
}

internal fun createAnimationPlayback(
    response: NativeBinaryResponse,
    expectedFrameBytes: Int,
    reducedMotion: Boolean,
    onFrame: (ByteArray, Int, Int) -> Unit,
): AnimationPlayback? {
    val bytes = response.bytes
    val slices =
        if (bytes != null && !reducedMotion && response.json.optBoolean("animated", false)) {
            parseAnimationSlices(
                framesArray = response.json.optJSONArray("frames"),
                baseOffset = response.offset,
                totalLength = response.length,
                expectedFrameBytes = expectedFrameBytes,
            )
        } else {
            emptyList()
        }
    val loopCount =
        if (response.json.isNull("loopCount")) {
            null
        } else {
            response.json.optInt("loopCount", 0).takeIf { it > 0 }
        }
    return if (bytes != null && slices.size > 1) {
        AnimationPlayback(bytes, slices, loopCount, onFrame)
    } else {
        null
    }
}

internal fun formatImageStatusBanner(
    activity: Activity,
    response: NativeBinaryResponse,
    meta: JSONObject,
    statusRes: Int?,
    reducedMotion: Boolean,
): String {
    val readOnly = meta.optBoolean("readonly", false)
    val staticFallback = response.json.optBoolean("staticFallback", false)
    val truncated = response.json.optBoolean("truncated", false)
    val decodedFrames = response.json.optJSONArray("frames")?.length() ?: 0
    val totalFrames = response.json.optInt("totalFrameCount", decodedFrames)
    return when {
        statusRes != null -> activity.getString(statusRes)
        readOnly -> meta.optString("readOnlyBanner", "")
        staticFallback && reducedMotion -> activity.getString(R.string.image_animation_reduced_motion)
        staticFallback -> activity.getString(R.string.image_animation_static_fallback)
        truncated && decodedFrames > 1 ->
            activity.getString(R.string.image_animation_truncated, decodedFrames, totalFrames)
        else -> ""
    }
}

internal fun previewBoundsPx(
    activity: Activity,
    canvas: View,
): Pair<Int, Int> {
    val metrics = activity.resources.displayMetrics
    val w = if (canvas.width > 0) canvas.width else metrics.widthPixels
    val h = if (canvas.height > 0) canvas.height else metrics.heightPixels
    return w.coerceIn(MIN_PREVIEW_PX, MAX_PREVIEW_PX) to h.coerceIn(MIN_PREVIEW_PX, MAX_PREVIEW_PX)
}

internal fun decodePreviewBitmap(response: NativeBinaryResponse): Pair<Bitmap, Int>? {
    val bytes = response.bytes
    val width = response.json.optInt("width", 0)
    val height = response.json.optInt("height", 0)
    val expectedBytes = width * height * RGBA_BYTES_PER_PIXEL
    val validDims = width > 0 && height > 0
    return if (bytes != null && validDims && response.length >= expectedBytes) {
        val bitmap = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888)
        bitmap.copyPixelsFromBuffer(ByteBuffer.wrap(bytes, response.offset, expectedBytes))
        bitmap to expectedBytes
    } else {
        null
    }
}
