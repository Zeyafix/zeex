package com.zeex.app

import android.content.Context
import org.json.JSONObject
import kotlin.math.abs

internal data class ImageSiblingState(
    val currentPath: String,
    val previousPath: String?,
    val nextPath: String?,
    val position: Int,
    val total: Int,
) {
    companion object {
        fun from(raw: JSONObject?): ImageSiblingState? =
            raw
                ?.optString("currentPath", "")
                ?.takeIf { it.isNotEmpty() }
                ?.let { currentPath ->
                    val prev =
                        if (raw.isNull("previousPath")) {
                            null
                        } else {
                            raw.optString("previousPath", "").ifEmpty { null }
                        }
                    val next =
                        if (raw.isNull("nextPath")) {
                            null
                        } else {
                            raw.optString("nextPath", "").ifEmpty { null }
                        }
                    ImageSiblingState(
                        currentPath = currentPath,
                        previousPath = prev,
                        nextPath = next,
                        position = raw.optInt("position", 0),
                        total = raw.optInt("total", 0),
                    )
                }
    }
}

internal data class EdgeTapQuery(
    val x: Float,
    val width: Int,
    val leftInset: Int,
    val rightInset: Int,
    val minZonePx: Float,
)

private const val EDGE_ZONE_FRACTION = 0.22f
private const val EDGE_ZONE_MAX_FRACTION = 0.33f
private const val EDGE_ZOOM_EPSILON = 1.02f

internal fun classifyEdgeTap(
    query: EdgeTapQuery,
    zoomFactor: Float,
    isDragging: Boolean,
): String? {
    val leftSafe = query.leftInset.coerceAtLeast(0).toFloat()
    val rightSafe = query.rightInset.coerceAtLeast(0).toFloat()
    val width = query.width.toFloat()
    val usable = width - leftSafe - rightSafe
    val zoneWidth =
        if (usable > 0f) {
            (usable * EDGE_ZONE_FRACTION)
                .coerceAtLeast(query.minZonePx.coerceAtLeast(0f))
                .coerceAtMost(usable * EDGE_ZONE_MAX_FRACTION)
        } else {
            0f
        }
    return when {
        zoomFactor > EDGE_ZOOM_EPSILON || isDragging || query.width <= 0 || zoneWidth <= 0f -> null
        query.x < leftSafe || query.x > width - rightSafe -> null
        query.x < leftSafe + zoneWidth -> "previous"
        query.x > width - rightSafe - zoneWidth -> "next"
        else -> null
    }
}

internal class EdgeTapRecognizer {
    private var downX = 0f
    private var downY = 0f
    private var moved = false
    private var multiTouch = false
    private var active = false

    fun onDown(
        x: Float,
        y: Float,
    ) {
        downX = x
        downY = y
        moved = false
        multiTouch = false
        active = true
    }

    fun onPointerDown() {
        multiTouch = true
    }

    fun onMove(
        x: Float,
        y: Float,
        touchSlopPx: Float,
    ) {
        if (active && (abs(x - downX) > touchSlopPx || abs(y - downY) > touchSlopPx)) {
            moved = true
        }
    }

    fun onCancel() {
        active = false
        moved = false
        multiTouch = false
    }

    fun onUp(
        query: EdgeTapQuery,
        zoomFactor: Float,
        isDraggingOrScaling: Boolean,
    ): String? {
        val eligible = active && !moved && !multiTouch
        active = false
        moved = false
        multiTouch = false
        return if (eligible) {
            classifyEdgeTap(query, zoomFactor, isDraggingOrScaling)
        } else {
            null
        }
    }
}

internal data class CoalescedStep(
    val anchorPath: String,
    val delta: Int,
)

internal class RapidStepCoalescer {
    private var anchorPath: String? = null
    private var pendingDelta = 0

    val hasPending: Boolean
        get() = pendingDelta != 0

    fun enqueue(
        currentPath: String?,
        direction: String,
    ): CoalescedStep? {
        val anchor = anchorPath ?: currentPath ?: return null
        anchorPath = anchor
        pendingDelta += if (direction == "previous") -1 else 1
        val result = CoalescedStep(anchorPath = anchor, delta = pendingDelta)
        if (pendingDelta == 0) {
            anchorPath = null
        }
        return result
    }

    fun reset() {
        anchorPath = null
        pendingDelta = 0
    }
}

internal fun formatImageSubtitle(
    context: Context,
    siblings: ImageSiblingState?,
    rawSubtitle: String,
): String =
    if (siblings != null && siblings.total > 1 && siblings.position > 0) {
        context.getString(R.string.image_position_subtitle, siblings.position, siblings.total, rawSubtitle)
    } else {
        rawSubtitle
    }

internal fun formatNavLabel(
    context: Context,
    direction: String,
    siblings: ImageSiblingState?,
): String =
    if (direction == "previous") {
        val prev = siblings?.previousPath
        if (prev != null) {
            context.getString(R.string.previous_image_named, prev.substringAfterLast('/'))
        } else {
            context.getString(R.string.previous_image_first)
        }
    } else {
        val next = siblings?.nextPath
        if (next != null) {
            context.getString(R.string.next_image_named, next.substringAfterLast('/'))
        } else {
            context.getString(R.string.next_image_last)
        }
    }

internal fun formatBoundaryMessage(
    context: Context,
    direction: String,
    siblings: ImageSiblingState,
): String =
    when {
        siblings.total <= 1 -> context.getString(R.string.image_single_boundary)
        direction == "previous" ->
            context.getString(R.string.image_first_boundary, siblings.position.coerceAtLeast(1), siblings.total)
        else ->
            context.getString(R.string.image_last_boundary, siblings.position.coerceAtLeast(1), siblings.total)
    }
