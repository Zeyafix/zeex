package com.zeex.app

import android.graphics.Canvas
import android.graphics.Paint
import android.text.Layout
import android.text.StaticLayout
import android.text.TextPaint
import android.text.TextUtils
import kotlin.math.ceil
import kotlin.math.roundToInt

private const val ROW_TOP_PAD_DP = 7
private const val ROW_BOTTOM_PAD_DP = 7
private const val ROW_SECTION_GAP_DP = 3
private const val ROW_LINE_GAP_DP = 2
private const val ROW_LABEL_GAP_DP = 8
private const val ROW_META_GAP_DP = 10f
private const val TRAILING_MIN_SPAN_DP = 96
private const val TRAILING_PAD_DP = 4f
private const val TRAILING_MAX_SHARE = 0.42f
private const val LOCK_ICON_DP = 14f
private const val BADGE_LEFT_OFFSET_DP = 7f
private const val BADGE_LEFT_STEP_DP = 18f
private const val BADGE_RIGHT_OFFSET_DP = 9f
private const val BADGE_RIGHT_STEP_DP = 20f
private const val LOCK_STROKE_WIDTH = 2.2f
private const val HALF_DIVISOR = 2f
private const val FULL_ALPHA = 255
private const val STROKE_WIDTH = 2f
private const val TOGGLE_HALO_DOT_DP = 4.2f
private const val TOGGLE_HALO_CHECK_DP = 10.8f

internal class EllipsizeCache(
    private val mode: TextUtils.TruncateAt,
) {
    private var lastText: String? = null
    private var lastWidthPx = -1f
    private var lastSizePx = -1f
    private var lastResult: CharSequence = ""

    fun format(
        text: String,
        paint: TextPaint,
        widthPx: Float,
        sizePx: Float,
    ): CharSequence {
        if (lastText != text || lastWidthPx != widthPx || lastSizePx != sizePx) {
            lastText = text
            lastWidthPx = widthPx
            lastSizePx = sizePx
            lastResult = TextUtils.ellipsize(text, paint, widthPx, mode)
        }
        return lastResult
    }
}

internal class RowTitleLayoutCache {
    private var lastText: String? = null
    private var lastWidthPx = -1
    private var lastSizePx = -1f
    private var lastLayout: StaticLayout? = null

    fun build(
        text: String,
        paint: TextPaint,
        widthPx: Int,
        sizePx: Float,
    ): StaticLayout {
        val safeWidth = widthPx.coerceAtLeast(1)
        val cached = lastLayout
        val matchesText = cached != null && lastText == text
        val matchesMetrics = lastWidthPx == safeWidth && lastSizePx == sizePx
        if (matchesText && matchesMetrics) {
            return cached
        }
        paint.textSize = sizePx
        val created =
            StaticLayout.Builder
                .obtain(text, 0, text.length, paint, safeWidth)
                .setAlignment(Layout.Alignment.ALIGN_NORMAL)
                .setIncludePad(false)
                .setBreakStrategy(Layout.BREAK_STRATEGY_SIMPLE)
                .setHyphenationFrequency(Layout.HYPHENATION_FREQUENCY_NONE)
                .build()
        lastText = text
        lastWidthPx = safeWidth
        lastSizePx = sizePx
        lastLayout = created
        return created
    }
}

internal data class TrailingMetaSlot(
    val top: String?,
    val bottom: String?,
    val widthDp: Float,
)

internal data class MeasuredRowLayout(
    val geometry: RowGeometry,
    val titleLayout: StaticLayout,
    val trailing: TrailingMetaSlot,
)

internal data class RowDrawPaints(
    val paint: Paint,
    val titlePaint: TextPaint,
    val secondaryPaint: TextPaint,
    val secondaryCache: EllipsizeCache,
)

internal data class RowToggleState(
    val selected: Boolean,
    val progress: Float,
    val focusedPart: String?,
    val inTouchMode: Boolean,
)

internal fun measureTrailingSlot(
    item: BoundRow,
    base: RowGeometry,
    style: RowStyle,
    secondaryPaint: TextPaint,
): TrailingMetaSlot {
    val top = item.trailingTopMeta?.takeIf { it.isNotEmpty() }
    val bottom = item.trailingBottomMeta?.takeIf { it.isNotEmpty() }
    val metaRight = base.toggleRect.x + base.toggleRect.width
    val metaSpan = (metaRight - base.labelRect.x).coerceAtLeast(0)
    if ((top == null && bottom == null) || metaSpan < TRAILING_MIN_SPAN_DP) {
        return TrailingMetaSlot(top = null, bottom = null, widthDp = 0f)
    }
    val density = style.density
    secondaryPaint.textSize = base.secondaryTextSize * density
    val topW = top?.let { secondaryPaint.measureText(it) / density } ?: 0f
    val bottomW = bottom?.let { secondaryPaint.measureText(it) / density } ?: 0f
    val maxAllowed = metaSpan * TRAILING_MAX_SHARE
    val widthDp = minOf(maxOf(topW, bottomW) + TRAILING_PAD_DP, maxAllowed)
    return TrailingMetaSlot(top = top, bottom = bottom, widthDp = widthDp)
}

internal fun measureRowLayout(
    base: RowGeometry,
    item: BoundRow,
    style: RowStyle,
    paints: RowDrawPaints,
    titleCache: RowTitleLayoutCache,
): MeasuredRowLayout {
    val density = style.density
    val trailing = measureTrailingSlot(item, base, style, paints.secondaryPaint)
    val metaRight = base.toggleRect.x + base.toggleRect.width
    val maxTitleRight = base.labelRect.x + base.labelRect.width
    val titleRight =
        if (trailing.widthDp > 0f) {
            val metaLeft = (metaRight - trailing.widthDp).toInt()
            val minRight = minOf(base.labelRect.x + base.labelRect.width / 2, maxTitleRight)
            minOf(maxTitleRight, metaLeft - ROW_LABEL_GAP_DP).coerceAtLeast(minRight)
        } else {
            maxTitleRight
        }
    val titleWidthDp = (titleRight - base.labelRect.x).coerceAtLeast(1)
    val titleWidthPx = (titleWidthDp * density).roundToInt().coerceAtLeast(1)
    val titleSizePx = base.textSize * density
    val titleLayout = titleCache.build(item.name, paints.titlePaint, titleWidthPx, titleSizePx)
    val measuredTitleH = ceil(titleLayout.height / density).toInt()
    val titleH = maxOf(measuredTitleH, base.primaryLabelRect.height)
    val subLineH = base.secondaryLabelRect.height.coerceAtLeast(1)
    val topMetaH =
        when {
            trailing.top != null && trailing.bottom != null -> subLineH * 2 + ROW_LINE_GAP_DP
            trailing.top != null || trailing.bottom != null -> subLineH
            else -> 0
        }
    val upperH = maxOf(titleH, topMetaH)
    val contentH = ROW_TOP_PAD_DP + upperH + ROW_SECTION_GAP_DP + subLineH + ROW_BOTTOM_PAD_DP
    val minThumbH = if (item.hasThumbnail) base.thumbnailSize + THUMBNAIL_SLOT_PAD_DP * 2 else 0
    val rowH = maxOf(base.rowRect.height, contentH, minThumbH)
    val primaryY = base.rowRect.y + ROW_TOP_PAD_DP
    val secondaryY = base.rowRect.y + rowH - ROW_BOTTOM_PAD_DP - subLineH
    val metaSpanW = (metaRight - base.labelRect.x).coerceAtLeast(0)
    val expanded =
        base.copy(
            rowRect = base.rowRect.copy(height = rowH),
            activateRect = base.activateRect.copy(height = rowH),
            iconRect = base.iconRect.copy(height = rowH),
            labelRect = base.labelRect.copy(height = rowH),
            primaryLabelRect = RectDp(base.labelRect.x, primaryY, titleWidthDp, titleH),
            secondaryLabelRect = RectDp(base.labelRect.x, secondaryY, metaSpanW, subLineH),
            toggleRect = base.toggleRect.copy(height = rowH),
        )
    return MeasuredRowLayout(expanded, titleLayout, trailing)
}

private data class RowBadgeDraw(
    val iconName: String,
    val tint: Int,
    val centerXDp: Float,
    val centerYPx: Float,
)

private fun drawSmallRowBadge(
    canvas: Canvas,
    style: RowStyle,
    paint: Paint,
    badge: RowBadgeDraw,
) {
    val strokes = style.actionIcons[badge.iconName].orEmpty()
    if (strokes.isEmpty()) return
    val density = style.density
    val scale = (LOCK_ICON_DP / style.icon) * density
    val half = style.icon / HALF_DIVISOR
    canvas.save()
    canvas.translate(badge.centerXDp * density, badge.centerYPx)
    canvas.scale(scale, scale)
    canvas.translate(-half, -half)
    paint.style = Paint.Style.STROKE
    paint.strokeWidth = LOCK_STROKE_WIDTH
    paint.color = badge.tint
    paint.alpha = FULL_ALPHA
    for (stroke in strokes) {
        canvas.drawPath(stroke, paint)
    }
    canvas.restore()
}

private data class RowBadgeStrip(
    val anchorXDp: Int,
    val centerYPx: Float,
)

private fun drawLeftRowBadges(
    canvas: Canvas,
    style: RowStyle,
    paint: Paint,
    item: BoundRow,
    strip: RowBadgeStrip,
): Float {
    var cursor = strip.anchorXDp + BADGE_LEFT_OFFSET_DP
    var used = 0f
    if (item.readonly) {
        drawSmallRowBadge(canvas, style, paint, RowBadgeDraw("lock", style.muted, cursor, strip.centerYPx))
        cursor += BADGE_LEFT_STEP_DP
        used += BADGE_LEFT_STEP_DP
    }
    when (item.clipboardState) {
        "cut" -> {
            drawSmallRowBadge(canvas, style, paint, RowBadgeDraw("scissors", style.muted, cursor, strip.centerYPx))
            used += BADGE_LEFT_STEP_DP
        }
        "copy" -> {
            drawSmallRowBadge(canvas, style, paint, RowBadgeDraw("copy", style.action, cursor, strip.centerYPx))
            used += BADGE_LEFT_STEP_DP
        }
    }
    return if (used > 0f) used + ROW_LABEL_GAP_DP else 0f
}

private fun drawRightRowBadges(
    canvas: Canvas,
    style: RowStyle,
    paint: Paint,
    item: BoundRow,
    strip: RowBadgeStrip,
): Float {
    var cursor = strip.anchorXDp - BADGE_RIGHT_OFFSET_DP
    var used = 0f
    if (item.readonly) {
        drawSmallRowBadge(canvas, style, paint, RowBadgeDraw("lock", style.muted, cursor, strip.centerYPx))
        cursor -= BADGE_RIGHT_STEP_DP
        used += BADGE_RIGHT_STEP_DP
    }
    when (item.clipboardState) {
        "cut" -> {
            drawSmallRowBadge(canvas, style, paint, RowBadgeDraw("scissors", style.muted, cursor, strip.centerYPx))
            used += BADGE_RIGHT_STEP_DP
        }
        "copy" -> {
            drawSmallRowBadge(canvas, style, paint, RowBadgeDraw("copy", style.action, cursor, strip.centerYPx))
            used += BADGE_RIGHT_STEP_DP
        }
    }
    return used
}

private fun drawTrailingMeta(
    canvas: Canvas,
    measured: MeasuredRowLayout,
    style: RowStyle,
    paint: TextPaint,
) {
    val slot = measured.trailing
    if (slot.widthDp <= 0f) return
    val layout = measured.geometry
    val density = style.density
    paint.textSize = layout.secondaryTextSize * density
    paint.color = style.muted
    val metrics = paint.fontMetrics
    val maxPx = slot.widthDp * density
    val rightX = (layout.toggleRect.x + layout.toggleRect.width) * density
    val lineH = layout.secondaryLabelRect.height.coerceAtLeast(1)
    val topRect = RectDp(layout.labelRect.x, layout.primaryLabelRect.y, 1, lineH)
    val prevAlign = paint.textAlign
    paint.textAlign = Paint.Align.RIGHT
    if (slot.top != null) {
        val clipped = TextUtils.ellipsize(slot.top, paint, maxPx, TextUtils.TruncateAt.END)
        val baseline = topRect.centerY(density) - (metrics.ascent + metrics.descent) / HALF_DIVISOR
        canvas.drawText(clipped, 0, clipped.length, rightX, baseline, paint)
    }
    if (slot.bottom != null) {
        val bottomY =
            if (slot.top != null) {
                layout.primaryLabelRect.y + lineH + ROW_LINE_GAP_DP
            } else {
                layout.primaryLabelRect.y
            }
        val bottomRect = RectDp(layout.labelRect.x, bottomY, 1, lineH)
        val clipped = TextUtils.ellipsize(slot.bottom, paint, maxPx, TextUtils.TruncateAt.END)
        val baseline = bottomRect.centerY(density) - (metrics.ascent + metrics.descent) / HALF_DIVISOR
        canvas.drawText(clipped, 0, clipped.length, rightX, baseline, paint)
    }
    paint.textAlign = prevAlign
}

private fun drawFileBottomMeta(
    canvas: Canvas,
    layout: RowGeometry,
    item: BoundRow,
    style: RowStyle,
    paints: RowDrawPaints,
) {
    val density = style.density
    val bottomRect = layout.secondaryLabelRect
    val centerYPx = bottomRect.centerY(density)
    val badgeSpace =
        drawLeftRowBadges(canvas, style, paints.paint, item, RowBadgeStrip(layout.labelRect.x, centerYPx))
    val minLeftPx = (layout.labelRect.x + badgeSpace) * density
    val rightPx = (layout.toggleRect.x + layout.toggleRect.width) * density
    val availTotal = (rightPx - minLeftPx).coerceAtLeast(0f)
    if (availTotal <= 1f) return
    val paint = paints.secondaryPaint
    paint.textSize = layout.secondaryTextSize * density
    paint.color = style.muted
    val metrics = paint.fontMetrics
    val baseline = centerYPx - (metrics.ascent + metrics.descent) / HALF_DIVISOR
    val prevAlign = paint.textAlign
    paint.textAlign = Paint.Align.RIGHT
    val sizeText = item.sizeMeta?.takeIf { it.isNotEmpty() }
    val sizeW =
        if (sizeText != null) {
            val clipped = TextUtils.ellipsize(sizeText, paint, availTotal, TextUtils.TruncateAt.END)
            canvas.drawText(clipped, 0, clipped.length, rightPx, baseline, paint)
            minOf(paint.measureText(clipped, 0, clipped.length), availTotal)
        } else {
            0f
        }
    val modText = item.modifiedMeta?.takeIf { it.isNotEmpty() }
    if (modText != null) {
        val modRightPx = if (sizeW > 0f) rightPx - sizeW - ROW_META_GAP_DP * density else rightPx
        val availMod = (modRightPx - minLeftPx).coerceAtLeast(0f)
        if (availMod > 1f) {
            val clipped = TextUtils.ellipsize(modText, paint, availMod, TextUtils.TruncateAt.END)
            canvas.drawText(clipped, 0, clipped.length, modRightPx, baseline, paint)
        }
    }
    paint.textAlign = prevAlign
}

private fun drawFolderBottomMeta(
    canvas: Canvas,
    layout: RowGeometry,
    item: BoundRow,
    style: RowStyle,
    paints: RowDrawPaints,
) {
    val density = style.density
    val bottomRect = layout.secondaryLabelRect
    val centerYPx = bottomRect.centerY(density)
    val rightDp = layout.labelRect.x + layout.labelRect.width
    val badgeSpace = drawRightRowBadges(canvas, style, paints.paint, item, RowBadgeStrip(rightDp, centerYPx))
    val subtitle = item.subtitle?.takeIf { it.isNotEmpty() } ?: return
    val availWidthDp = (layout.labelRect.width - badgeSpace).coerceAtLeast(0f)
    if (availWidthDp <= 1f) return
    val paint = paints.secondaryPaint
    val sizePx = layout.secondaryTextSize * density
    paint.textSize = sizePx
    paint.color = style.muted
    val clipped = paints.secondaryCache.format(subtitle, paint, availWidthDp * density, sizePx)
    val metrics = paint.fontMetrics
    val baseline = centerYPx - (metrics.ascent + metrics.descent) / HALF_DIVISOR
    canvas.drawText(clipped, 0, clipped.length, layout.labelRect.x * density, baseline, paint)
}

internal fun drawRowTextAndMeta(
    canvas: Canvas,
    measured: MeasuredRowLayout,
    item: BoundRow,
    style: RowStyle,
    paints: RowDrawPaints,
) {
    val layout = measured.geometry
    if (layout.labelRect.width <= 0) return
    drawTrailingMeta(canvas, measured, style, paints.secondaryPaint)
    val hasFileBottom =
        !item.folder && (!item.sizeMeta.isNullOrEmpty() || !item.modifiedMeta.isNullOrEmpty())
    if (hasFileBottom) {
        drawFileBottomMeta(canvas, layout, item, style, paints)
    } else {
        drawFolderBottomMeta(canvas, layout, item, style, paints)
    }
    val density = style.density
    paints.titlePaint.textSize = layout.textSize * density
    paints.titlePaint.color = if (item.clipboardState == "cut") style.muted else style.ink
    canvas.save()
    canvas.translate(layout.primaryLabelRect.x * density, layout.primaryLabelRect.y * density)
    measured.titleLayout.draw(canvas)
    canvas.restore()
}

internal fun drawRowToggleAndFocus(
    canvas: Canvas,
    layout: RowGeometry,
    style: RowStyle,
    paint: Paint,
    state: RowToggleState,
) {
    val density = style.density
    val cx = layout.toggleRect.centerX(density)
    val cy = layout.toggleRect.centerY(density)
    val half = style.icon / HALF_DIVISOR
    val haloRadiusDp = TOGGLE_HALO_DOT_DP + (TOGGLE_HALO_CHECK_DP - TOGGLE_HALO_DOT_DP) * state.progress
    paint.style = Paint.Style.FILL
    paint.color = if (state.selected) style.selected else style.surface
    paint.alpha = FULL_ALPHA
    canvas.drawCircle(cx, cy, haloRadiusDp * density, paint)

    if (state.progress > 0f) {
        canvas.save()
        canvas.translate(cx, cy)
        canvas.scale(density, density)
        canvas.translate(-half, -half)
        canvas.scale(state.progress, state.progress, half, half)
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = STROKE_WIDTH
        paint.color = style.action
        canvas.drawPath(style.check, paint)
        canvas.restore()
    }
    if (state.progress < 1f) {
        paint.style = Paint.Style.FILL
        paint.color = style.muted
        canvas.drawCircle(cx, cy, style.dot * density * (1f - state.progress), paint)
    }
    val focusRect =
        if (state.inTouchMode) {
            null
        } else {
            when (state.focusedPart) {
                RowGeometry.PART_ROW -> layout.activateRect
                RowGeometry.PART_TOGGLE -> layout.toggleRect
                else -> null
            }
        }
    if (focusRect != null) {
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = layout.focusStrokeWidth * density
        paint.color = style.folderColor
        canvas.drawRect(focusRect.toPxF(density, insetDp = 1f), paint)
    }
}
