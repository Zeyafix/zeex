package com.zeex.app

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.util.AttributeSet
import android.view.View
import android.widget.FrameLayout
import kotlin.math.roundToInt

internal const val DEFAULT_TAB_PREVIEW_MAX_BYTES = 16 * 1024 * 1024
private const val PORTRAIT_ASPECT_NUM = 3
private const val PORTRAIT_ASPECT_DEN = 4
private const val MAX_CAPTURE_WIDTH_PX = 288
private const val MAX_CAPTURE_HEIGHT_PX = 384
private const val GRID_WIDE_5_DP = 1160
private const val GRID_WIDE_4_DP = 840
private const val GRID_WIDE_3_DP = 560
private const val COLS_PORTRAIT_PHONE = 2
private const val COLS_NARROW = 2
private const val COLS_MEDIUM = 3
private const val COLS_WIDE = 4
private const val COLS_XL = 5
private const val HALF = 0.5f

internal fun tabOverviewColumns(
    widthDp: Int,
    portraitPhone: Boolean,
): Int {
    if (portraitPhone) return COLS_PORTRAIT_PHONE
    return when {
        widthDp >= GRID_WIDE_5_DP -> COLS_XL
        widthDp >= GRID_WIDE_4_DP -> COLS_WIDE
        widthDp >= GRID_WIDE_3_DP -> COLS_MEDIUM
        else -> COLS_NARROW
    }
}

internal data class TabPreviewEntry<T>(
    val stamp: String,
    val payload: T,
    val byteSize: Int,
)

internal class TabPreviewStore<T>(
    private val maxBytes: Int = DEFAULT_TAB_PREVIEW_MAX_BYTES,
    private val onDispose: (T) -> Unit = {},
) {
    private val entries = LinkedHashMap<String, TabPreviewEntry<T>>(16, 0.75f, true)

    var usedBytes: Int = 0
        private set

    var evictions: Int = 0
        private set

    val size: Int
        get() = entries.size

    fun put(
        tabId: String,
        stamp: String,
        payload: T,
        byteSize: Int,
    ): Boolean {
        val keysValid = tabId.isNotEmpty() && stamp.isNotEmpty()
        val sizeValid = byteSize in 1..maxBytes
        if (!keysValid || !sizeValid) {
            onDispose(payload)
            return false
        }
        removeInternal(tabId)
        evictToFit(byteSize)
        val fits = usedBytes + byteSize <= maxBytes
        if (fits) {
            entries[tabId] = TabPreviewEntry(stamp = stamp, payload = payload, byteSize = byteSize)
            usedBytes += byteSize
        } else {
            onDispose(payload)
        }
        return fits
    }

    fun get(
        tabId: String,
        expectedStamp: String,
    ): T? {
        val entry = if (tabId.isNotEmpty() && expectedStamp.isNotEmpty()) entries[tabId] else null
        return if (entry == null) {
            null
        } else if (entry.stamp != expectedStamp) {
            removeInternal(tabId)
            null
        } else {
            entry.payload
        }
    }

    fun forget(tabId: String) {
        removeInternal(tabId)
    }

    fun reconcile(liveTabStamps: Map<String, String>) {
        val staleIds = ArrayList<String>()
        for ((tabId, entry) in entries) {
            val currentStamp = liveTabStamps[tabId]
            if (currentStamp == null || currentStamp != entry.stamp) {
                staleIds.add(tabId)
            }
        }
        for (tabId in staleIds) {
            removeInternal(tabId)
        }
    }

    fun clear() {
        if (entries.isEmpty()) return
        val payloads = entries.values.map { it.payload }
        entries.clear()
        usedBytes = 0
        for (payload in payloads) {
            onDispose(payload)
        }
    }

    private fun evictToFit(incomingBytes: Int) {
        val iterator = entries.entries.iterator()
        while (usedBytes + incomingBytes > maxBytes && iterator.hasNext()) {
            val oldest = iterator.next()
            usedBytes = (usedBytes - oldest.value.byteSize).coerceAtLeast(0)
            evictions += 1
            val disposed = oldest.value.payload
            iterator.remove()
            onDispose(disposed)
        }
    }

    private fun removeInternal(tabId: String) {
        val removed = entries.remove(tabId) ?: return
        usedBytes = (usedBytes - removed.byteSize).coerceAtLeast(0)
        onDispose(removed.payload)
    }
}

internal class TabPreviewCache(
    maxBytes: Int = DEFAULT_TAB_PREVIEW_MAX_BYTES,
) {
    private val store =
        TabPreviewStore<Bitmap>(maxBytes = maxBytes) { bitmap ->
            if (!bitmap.isRecycled) bitmap.recycle()
        }

    val usedBytes: Int
        get() = store.usedBytes

    val size: Int
        get() = store.size

    fun captureFromView(
        tabId: String,
        stamp: String,
        source: View,
        surfaceColor: Int,
        centerCrop: Boolean,
    ): Bitmap? {
        val bitmap = capturePortraitPreview(source, surfaceColor, centerCrop) ?: return null
        val bytes = bitmap.allocationByteCount.coerceAtLeast(1)
        val stored = store.put(tabId, stamp, bitmap, bytes)
        return if (stored) bitmap else null
    }

    fun get(
        tabId: String,
        expectedStamp: String,
    ): Bitmap? = store.get(tabId, expectedStamp)?.takeUnless(Bitmap::isRecycled)

    fun forget(tabId: String) {
        store.forget(tabId)
    }

    fun reconcile(liveTabStamps: Map<String, String>) {
        store.reconcile(liveTabStamps)
    }

    fun clear() {
        store.clear()
    }
}

internal fun capturePortraitPreview(
    source: View,
    surfaceColor: Int,
    centerCrop: Boolean,
): Bitmap? {
    val srcW = source.width
    val srcH = source.height
    if (srcW <= 0 || srcH <= 0 || source.visibility != View.VISIBLE) return null
    val targetW = srcW.coerceAtMost(MAX_CAPTURE_WIDTH_PX)
    val targetH =
        ((targetW * PORTRAIT_ASPECT_DEN) / PORTRAIT_ASPECT_NUM)
            .coerceAtMost(MAX_CAPTURE_HEIGHT_PX)
            .coerceAtLeast(1)
    return runCatching {
        val out = Bitmap.createBitmap(targetW, targetH, Bitmap.Config.ARGB_8888)
        val canvas = Canvas(out)
        canvas.drawColor(surfaceColor)
        val scale =
            if (centerCrop) {
                maxOf(targetW.toFloat() / srcW.toFloat(), targetH.toFloat() / srcH.toFloat())
            } else {
                targetW.toFloat() / srcW.toFloat()
            }
        val drawnW = srcW * scale
        val drawnH = srcH * scale
        val dx = (targetW - drawnW) * HALF
        val dy = if (centerCrop) (targetH - drawnH) * HALF else 0f
        canvas.save()
        canvas.translate(dx, dy)
        canvas.scale(scale, scale)
        source.draw(canvas)
        canvas.restore()
        out
    }.getOrNull()
}

class AspectRatioFrameLayout(
    context: Context,
    attrs: AttributeSet? = null,
) : FrameLayout(context, attrs) {
    override fun onMeasure(
        widthMeasureSpec: Int,
        heightMeasureSpec: Int,
    ) {
        val width = MeasureSpec.getSize(widthMeasureSpec)
        if (width > 0) {
            val height = (width.toFloat() * PORTRAIT_ASPECT_DEN / PORTRAIT_ASPECT_NUM).roundToInt()
            super.onMeasure(
                MeasureSpec.makeMeasureSpec(width, MeasureSpec.EXACTLY),
                MeasureSpec.makeMeasureSpec(height, MeasureSpec.EXACTLY),
            )
        } else {
            super.onMeasure(widthMeasureSpec, heightMeasureSpec)
        }
    }
}
