package com.zeex.app

import android.animation.ValueAnimator
import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.graphics.Rect
import android.graphics.RectF
import android.text.TextPaint
import android.text.TextUtils
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeProvider
import android.widget.BaseAdapter
import org.json.JSONArray
import org.json.JSONObject
import kotlin.math.roundToInt

private fun JSONObject.color(key: String) = getInt(key) or Color.BLACK

private fun JSONArray.stroke(): Path =
    Path().also { path ->
        for (i in 0 until length()) {
            val point = getJSONArray(i)
            val x = point.getInt(0).toFloat()
            val y = point.getInt(1).toFloat()
            if (i == 0) path.moveTo(x, y) else path.lineTo(x, y)
        }
    }

private fun JSONObject.iconStrokes(): Map<String, List<Path>> {
    val map = LinkedHashMap<String, List<Path>>()
    val keys = keys()
    while (keys.hasNext()) {
        val name = keys.next()
        val array = getJSONArray(name)
        val paths = ArrayList<Path>(array.length())
        for (i in 0 until array.length()) {
            paths.add(array.getJSONArray(i).stroke())
        }
        map[name] = paths
    }
    return map
}

internal data class RectDp(
    val x: Int,
    val y: Int,
    val width: Int,
    val height: Int,
) {
    fun contains(
        dipX: Float,
        dipY: Float,
    ): Boolean = width > 0 && height > 0 && dipX >= x && dipX < x + width && dipY >= y && dipY < y + height

    fun toPx(density: Float): Rect =
        Rect(
            (x * density).roundToInt(),
            (y * density).roundToInt(),
            ((x + width) * density).roundToInt(),
            ((y + height) * density).roundToInt(),
        )

    fun toPxF(
        density: Float,
        insetDp: Float = 0f,
    ): RectF =
        RectF(
            (x + insetDp) * density,
            (y + insetDp) * density,
            (x + width - insetDp) * density,
            (y + height - insetDp) * density,
        )

    fun centerX(density: Float): Float = (x + width / HALF_DIVISOR) * density

    fun centerY(density: Float): Float = (y + height / HALF_DIVISOR) * density

    companion object {
        private const val HALF_DIVISOR = 2f

        fun from(data: JSONObject): RectDp =
            RectDp(
                data.getInt("x"),
                data.getInt("y"),
                data.getInt("width"),
                data.getInt("height"),
            )
    }
}

internal data class RowGeometry(
    val rowRect: RectDp,
    val activateRect: RectDp,
    val iconRect: RectDp,
    val labelRect: RectDp,
    val primaryLabelRect: RectDp,
    val secondaryLabelRect: RectDp,
    val toggleRect: RectDp,
    val textSize: Float,
    val secondaryTextSize: Float,
    val focusStrokeWidth: Float,
) {
    fun hitTest(
        dipX: Float,
        dipY: Float,
    ): String? =
        when {
            toggleRect.contains(dipX, dipY) -> PART_TOGGLE
            activateRect.contains(dipX, dipY) -> PART_ROW
            else -> null
        }

    companion object {
        const val PART_ROW = "row"
        const val PART_TOGGLE = "toggle"

        fun from(data: JSONObject): RowGeometry {
            val labelRect = RectDp.from(data.getJSONObject("labelRect"))
            val primaryLabelRect =
                data.optJSONObject("primaryLabelRect")?.let(RectDp::from) ?: labelRect
            val secondaryLabelRect =
                data.optJSONObject("secondaryLabelRect")?.let(RectDp::from) ?: labelRect
            val textSize = data.getInt("textSize").toFloat()
            val secondaryTextSize = data.optInt("secondaryTextSize", textSize.roundToInt()).toFloat()
            return RowGeometry(
                rowRect = RectDp.from(data.getJSONObject("rowRect")),
                activateRect = RectDp.from(data.getJSONObject("activateRect")),
                iconRect = RectDp.from(data.getJSONObject("iconRect")),
                labelRect = labelRect,
                primaryLabelRect = primaryLabelRect,
                secondaryLabelRect = secondaryLabelRect,
                toggleRect = RectDp.from(data.getJSONObject("toggleRect")),
                textSize = textSize,
                secondaryTextSize = secondaryTextSize,
                focusStrokeWidth = data.getInt("focusStrokeWidth").toFloat(),
            )
        }
    }
}

internal data class RowFocus(
    val path: String,
    val fallbackIndex: Int,
    val part: String,
) {
    companion object {
        fun from(data: JSONObject?): RowFocus? =
            data?.let {
                RowFocus(
                    it.getString("path"),
                    it.getInt("fallbackIndex"),
                    it.getString("part"),
                )
            }
    }
}

internal class RowStyle(
    context: Context,
    data: JSONObject,
) {
    private val palette =
        data.getJSONObject(if (context.resources.configuration.isNightModeActive) "dark" else "light")
    val density = context.resources.displayMetrics.density
    val ink = palette.color("ink")
    val folderColor = palette.color("folder")
    val action = palette.color("action")
    val muted = palette.color("muted")
    val surface = palette.color("surface")
    val selected = palette.color("selected")
    val danger = palette.color("danger")
    val divider = palette.color("divider")
    val folder = data.getJSONArray("folder").stroke()
    val file = data.getJSONArray("file").stroke()
    val video = data.getJSONArray("video").stroke()
    val check = data.getJSONArray("check").stroke()
    val actionIcons = data.optJSONObject("actionIcons")?.iconStrokes().orEmpty()
    val edgeFeedback = EdgeTapFeedbackTokens.from(data.optJSONObject("edgeFeedback"))
    val dot = data.getInt("dot").toFloat()
    val target = (data.getInt("target") * density).roundToInt()
    val icon = data.getInt("icon").toFloat()
    val duration = data.getLong("transition_ms")
}

internal data class BoundRow(
    val index: Int,
    val path: String,
    val name: String,
    val folder: Boolean,
    val selected: Boolean,
    val readonly: Boolean,
    val protectedEntry: Boolean,
    val hidden: Boolean,
    val sizeBytes: Long,
    val modifiedUnixSecs: Long?,
    val imageWidth: Int?,
    val imageHeight: Int?,
    val videoWidth: Int?,
    val videoHeight: Int?,
    val videoDurationMs: Long?,
    val trailingTopMeta: String?,
    val trailingBottomMeta: String?,
    val folderCount: Long?,
    val fileCount: Long?,
    val subtitle: String?,
    val clipboardState: String?,
    val inspectableImage: Boolean,
    val inspectableVideo: Boolean,
    val viewerKind: String?,
    val label: String,
    val toggleLabel: String,
    val activate: JSONObject,
    val toggle: JSONObject,
    val rowStableId: String,
    val rowVirtualId: Int,
    val toggleStableId: String,
    val toggleVirtualId: Int,
) {
    val hasThumbnail: Boolean
        get() = inspectableImage || inspectableVideo

    companion object {
        fun from(
            index: Int,
            item: JSONObject,
        ): BoundRow {
            val entry = item.getJSONObject("entry")
            val actions = item.getJSONObject("actions")
            val rowId = item.getJSONObject("rowId")
            val toggleId = item.getJSONObject("toggleId")
            return BoundRow(
                index = index,
                path = entry.getString("path"),
                name = entry.getString("name"),
                folder = entry.getBoolean("folder"),
                selected = entry.getBoolean("selected"),
                readonly = entry.optBoolean("readonly", false),
                protectedEntry = entry.optBoolean("protected", false),
                hidden = entry.optBoolean("hidden", false),
                sizeBytes = entry.optLong("size_bytes", 0L),
                modifiedUnixSecs = entry.optNonNegativeLong("modified_unix_secs"),
                imageWidth = entry.optPositiveInt("image_width"),
                imageHeight = entry.optPositiveInt("image_height"),
                videoWidth = entry.optPositiveInt("video_width"),
                videoHeight = entry.optPositiveInt("video_height"),
                videoDurationMs = entry.optNonNegativeLong("video_duration_ms"),
                trailingTopMeta = entry.optNonEmptyString("trailing_top_meta"),
                trailingBottomMeta = entry.optNonEmptyString("trailing_bottom_meta"),
                folderCount = entry.optNonNegativeLong("folder_count"),
                fileCount = entry.optNonNegativeLong("file_count"),
                subtitle = entry.optNonEmptyString("subtitle"),
                clipboardState = entry.optNonEmptyString("clipboard_state"),
                inspectableImage = item.optBoolean("inspectableImage", false),
                inspectableVideo = item.optBoolean("inspectableVideo", false),
                viewerKind = item.optNonEmptyString("viewer"),
                label = actions.getString("label"),
                toggleLabel = actions.getString("toggleLabel"),
                activate = actions.getJSONObject("activate"),
                toggle = actions.getJSONObject("toggle"),
                rowStableId = rowId.getString("stableId"),
                rowVirtualId = rowId.getInt("virtualId"),
                toggleStableId = toggleId.getString("stableId"),
                toggleVirtualId = toggleId.getInt("virtualId"),
            )
        }
    }
}

private class EllipsizeCache(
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

private const val LOCK_ICON_DP = 14f
private const val LOCK_CENTER_INSET_DP = 9f
private const val BADGE_STEP_DP = 20f
private const val LOCK_STROKE_WIDTH = 2.2f
private const val LOCK_HALF_DIVISOR = 2f
private const val CUT_ALPHA = 132
private const val FULL_ALPHA = 255
private const val TRAILING_MIN_LABEL_DP = 96
private const val TRAILING_GAP_DP = 8f
private const val TRAILING_PAD_DP = 4f
private const val TRAILING_MAX_SHARE = 0.42f

private data class TrailingMetaSlot(
    val top: String?,
    val bottom: String?,
    val widthDp: Float,
)

private fun measureTrailingMeta(
    item: BoundRow,
    layout: RowGeometry,
    style: RowStyle,
    paint: TextPaint,
): TrailingMetaSlot {
    val top = item.trailingTopMeta?.takeIf { it.isNotEmpty() }
    val bottom = item.trailingBottomMeta?.takeIf { it.isNotEmpty() }
    val hasMeta = top != null || bottom != null
    if (!hasMeta || layout.labelRect.width < TRAILING_MIN_LABEL_DP) {
        return TrailingMetaSlot(top = null, bottom = null, widthDp = 0f)
    }
    val density = style.density
    paint.textSize = layout.secondaryTextSize * density
    val topW = top?.let { paint.measureText(it) / density } ?: 0f
    val bottomW = bottom?.let { paint.measureText(it) / density } ?: 0f
    val maxAllowed = layout.labelRect.width * TRAILING_MAX_SHARE
    val widthDp = minOf(maxOf(topW, bottomW) + TRAILING_PAD_DP, maxAllowed)
    return TrailingMetaSlot(top = top, bottom = bottom, widthDp = widthDp)
}

private fun drawTrailingMetaText(
    canvas: Canvas,
    slot: TrailingMetaSlot,
    layout: RowGeometry,
    style: RowStyle,
    paint: TextPaint,
) {
    if (slot.widthDp <= 0f) return
    val density = style.density
    val subSizePx = layout.secondaryTextSize * density
    paint.textSize = subSizePx
    paint.color = style.muted
    val metrics = paint.fontMetrics
    val maxPx = slot.widthDp * density
    val rightX = (layout.labelRect.x + layout.labelRect.width) * density
    val prevAlign = paint.textAlign
    paint.textAlign = Paint.Align.RIGHT
    if (slot.top != null) {
        val clipped = TextUtils.ellipsize(slot.top, paint, maxPx, TextUtils.TruncateAt.END)
        val baseline = layout.primaryLabelRect.centerY(density) - (metrics.ascent + metrics.descent) / LOCK_HALF_DIVISOR
        canvas.drawText(clipped, 0, clipped.length, rightX, baseline, paint)
    }
    if (slot.bottom != null) {
        val clipped = TextUtils.ellipsize(slot.bottom, paint, maxPx, TextUtils.TruncateAt.END)
        val baseline =
            layout.secondaryLabelRect.centerY(density) - (metrics.ascent + metrics.descent) / LOCK_HALF_DIVISOR
        canvas.drawText(clipped, 0, clipped.length, rightX, baseline, paint)
    }
    paint.textAlign = prevAlign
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
    val half = style.icon / LOCK_HALF_DIVISOR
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

private fun drawRowBadges(
    canvas: Canvas,
    style: RowStyle,
    paint: Paint,
    item: BoundRow,
    primaryBox: RectDp,
) {
    var nextCenterX = primaryBox.x + primaryBox.width - LOCK_CENTER_INSET_DP
    val centerY = primaryBox.centerY(style.density)
    if (item.readonly) {
        drawSmallRowBadge(canvas, style, paint, RowBadgeDraw("lock", style.muted, nextCenterX, centerY))
        nextCenterX -= BADGE_STEP_DP
    }
    when (item.clipboardState) {
        "cut" ->
            drawSmallRowBadge(canvas, style, paint, RowBadgeDraw("scissors", style.muted, nextCenterX, centerY))
        "copy" ->
            drawSmallRowBadge(canvas, style, paint, RowBadgeDraw("copy", style.action, nextCenterX, centerY))
    }
}

private data class SecondaryRowTextSpec(
    val subtitle: String,
    val rect: RectDp,
    val textSizeDp: Float,
)

private fun drawSecondaryRowText(
    canvas: Canvas,
    spec: SecondaryRowTextSpec,
    style: RowStyle,
    secondary: Pair<TextPaint, EllipsizeCache>,
) {
    val (paint, cache) = secondary
    val density = style.density
    val subSizePx = spec.textSizeDp * density
    paint.textSize = subSizePx
    paint.color = style.muted
    val subClipped = cache.format(spec.subtitle, paint, spec.rect.width * density, subSizePx)
    val subMetrics = paint.fontMetrics
    val subBaseline =
        spec.rect.centerY(density) - (subMetrics.ascent + subMetrics.descent) / LOCK_HALF_DIVISOR
    canvas.drawText(
        subClipped,
        0,
        subClipped.length,
        spec.rect.x * density,
        subBaseline,
        paint,
    )
}

private class EntryView(
    context: Context,
    private val style: RowStyle,
    private val thumbnailFor: (BoundRow) -> LoadedRowThumbnail?,
    private val onAction: (BoundRow, String, JSONObject) -> Unit,
    onFocusRequest: (String, String) -> Unit,
) : View(context) {
    private val paint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            strokeWidth = STROKE_WIDTH
            strokeJoin = Paint.Join.ROUND
            strokeCap = Paint.Cap.ROUND
        }
    private val textPaint =
        TextPaint(Paint.ANTI_ALIAS_FLAG).apply {
            color = this@EntryView.style.ink
        }
    private val secondaryPaint =
        TextPaint(Paint.ANTI_ALIAS_FLAG).apply {
            color = this@EntryView.style.muted
        }
    private var row: BoundRow? = null
    private var geometry: RowGeometry? = null
    private var focusedPart: String? = null
    private var progress = 0f
    private var pressedPart: String? = null
    private var animation: ValueAnimator? = null
    private val primaryCache = EllipsizeCache(TextUtils.TruncateAt.MIDDLE)
    private val secondaryCache = EllipsizeCache(TextUtils.TruncateAt.END)
    private val thumbScratch = ThumbnailDrawScratch()
    private val accessibilityProvider =
        EntryAccessibilityProvider(
            host = this,
            style = style,
            readState = {
                val item = row
                val layout = geometry
                if (item != null && layout != null) {
                    RowAccessibilityState(item, layout, focusedPart)
                } else {
                    null
                }
            },
            onAction = onAction,
            onFocusRequest = onFocusRequest,
        )

    init {
        isClickable = true
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_YES
    }

    fun bind(
        item: BoundRow?,
        layout: RowGeometry?,
        focused: String?,
        reducedMotion: Boolean,
    ) {
        val previousHeight = geometry?.rowRect?.height
        val accessibilityChanged =
            row?.path != item?.path || row?.label != item?.label || row?.selected != item?.selected
        if (row?.path != item?.path || geometry != layout) pressedPart = null
        updateSelectionProgress(item, reducedMotion)
        row = item
        geometry = layout
        focusedPart = focused
        if (previousHeight != layout?.rowRect?.height) {
            requestLayout()
        }
        invalidate()
        if (accessibilityChanged && isAttachedToWindow) {
            sendAccessibilityEvent(AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED)
        }
    }

    private fun updateSelectionProgress(
        item: BoundRow?,
        reducedMotion: Boolean,
    ) {
        val target = if (item?.selected == true) 1f else 0f
        val animate = !reducedMotion && ValueAnimator.areAnimatorsEnabled()
        if (item == null || item.path != row?.path || !animate) {
            animation?.cancel()
            animation = null
            progress = target
        } else if (item.selected != row?.selected) {
            animation?.cancel()
            animation =
                ValueAnimator.ofFloat(progress, target).apply {
                    duration = style.duration
                    addUpdateListener {
                        progress = it.animatedValue as Float
                        invalidate()
                    }
                    start()
                }
        }
    }

    override fun onMeasure(
        widthMeasureSpec: Int,
        heightMeasureSpec: Int,
    ) {
        val width = MeasureSpec.getSize(widthMeasureSpec)
        val heightDp = geometry?.rowRect?.height
        val height =
            if (heightDp != null && heightDp > 0) {
                (heightDp * style.density).roundToInt()
            } else {
                style.target
            }
        setMeasuredDimension(width, height)
    }

    override fun onDraw(canvas: Canvas) {
        val item = row
        val layout = geometry
        if (item != null && layout != null) {
            val density = style.density
            canvas.drawColor(if (item.selected) style.selected else style.surface)
            drawIconAndLabel(canvas, item, layout, density)
            drawToggleAndFocus(canvas, layout, density)
        }
    }

    private fun drawIcon(
        canvas: Canvas,
        item: BoundRow,
        layout: RowGeometry,
        density: Float,
    ) {
        if (layout.iconRect.width < style.icon) return
        val isCut = item.clipboardState == "cut"
        val thumb = if (!item.folder) thumbnailFor(item) else null
        if (thumb != null) {
            thumbScratch.bitmapPaint.alpha = if (isCut) CUT_ALPHA else FULL_ALPHA
            ThumbnailSlotRenderer.drawInSlot(canvas, layout.iconRect, style, thumb, thumbScratch)
            thumbScratch.bitmapPaint.alpha = FULL_ALPHA
            return
        }
        val half = style.icon / HALF_DIVISOR
        canvas.save()
        canvas.translate(layout.iconRect.centerX(density), layout.iconRect.centerY(density))
        canvas.scale(density, density)
        canvas.translate(-half, -half)
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = STROKE_WIDTH
        paint.color = if (item.folder) style.folderColor else style.muted
        paint.alpha = if (isCut) CUT_ALPHA else FULL_ALPHA
        val iconPath =
            when {
                item.folder -> style.folder
                item.inspectableVideo -> style.video
                else -> style.file
            }
        canvas.drawPath(iconPath, paint)
        paint.alpha = FULL_ALPHA
        canvas.restore()
    }

    private fun drawIconAndLabel(
        canvas: Canvas,
        item: BoundRow,
        layout: RowGeometry,
        density: Float,
    ) {
        drawIcon(canvas, item, layout, density)
        if (layout.labelRect.width > 0) {
            val subtitle = item.subtitle?.takeIf { it.isNotEmpty() }
            val trailing = measureTrailingMeta(item, layout, style, secondaryPaint)
            val contentWidthDp =
                if (trailing.widthDp > 0f) {
                    (layout.labelRect.width - trailing.widthDp - TRAILING_GAP_DP).roundToInt().coerceAtLeast(0)
                } else {
                    layout.labelRect.width
                }
            val primaryBase =
                if (subtitle != null || trailing.widthDp > 0f) {
                    layout.primaryLabelRect
                } else {
                    layout.labelRect
                }
            val primaryBox = primaryBase.copy(width = contentWidthDp)
            val badgeCount = (if (item.readonly) 1 else 0) + (if (item.clipboardState != null) 1 else 0)
            val showBadges = badgeCount > 0 && primaryBox.width > badgeCount * LOCK_BADGE_SPACE_DP + BADGE_GUARD_DP
            val textWidthDp =
                if (showBadges) {
                    primaryBox.width - badgeCount * LOCK_BADGE_SPACE_DP
                } else {
                    primaryBox.width.toFloat()
                }
            val textSizePx = layout.textSize * density
            textPaint.textSize = textSizePx
            textPaint.color = if (item.clipboardState == "cut") style.muted else style.ink
            val clipped = primaryCache.format(item.name, textPaint, textWidthDp * density, textSizePx)
            val metrics = textPaint.fontMetrics
            val baseline = primaryBox.centerY(density) - (metrics.ascent + metrics.descent) / HALF_DIVISOR
            canvas.drawText(clipped, 0, clipped.length, primaryBox.x * density, baseline, textPaint)
            if (showBadges) {
                drawRowBadges(canvas, style, paint, item, primaryBox)
            }
            if (subtitle != null) {
                val secondaryBox = layout.secondaryLabelRect.copy(width = contentWidthDp)
                drawSecondaryRowText(
                    canvas,
                    SecondaryRowTextSpec(subtitle, secondaryBox, layout.secondaryTextSize),
                    style,
                    secondaryPaint to secondaryCache,
                )
            }
            drawTrailingMetaText(canvas, trailing, layout, style, secondaryPaint)
        }
    }

    private fun drawToggleAndFocus(
        canvas: Canvas,
        layout: RowGeometry,
        density: Float,
    ) {
        val cx = layout.toggleRect.centerX(density)
        val cy = layout.toggleRect.centerY(density)
        val half = style.icon / HALF_DIVISOR
        if (progress > 0f) {
            canvas.save()
            canvas.translate(cx, cy)
            canvas.scale(density, density)
            canvas.translate(-half, -half)
            canvas.scale(progress, progress, half, half)
            paint.style = Paint.Style.STROKE
            paint.strokeWidth = STROKE_WIDTH
            paint.color = style.action
            canvas.drawPath(style.check, paint)
            canvas.restore()
        }
        if (progress < 1f) {
            paint.style = Paint.Style.FILL
            paint.color = style.muted
            canvas.drawCircle(cx, cy, style.dot * density * (1f - progress), paint)
        }
        val focusRect =
            if (isInTouchMode) {
                null
            } else {
                when (focusedPart) {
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

    override fun onTouchEvent(event: MotionEvent): Boolean {
        val part = geometry?.hitTest(event.x / style.density, event.y / style.density)
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> pressedPart = part.takeIf { row != null }
            MotionEvent.ACTION_MOVE -> if (part != pressedPart) pressedPart = null
            MotionEvent.ACTION_UP -> {
                val item = row
                val pressed = pressedPart
                pressedPart = null
                if (item != null && pressed != null && pressed == part) {
                    performClick()
                    val action = if (pressed == RowGeometry.PART_TOGGLE) item.toggle else item.activate
                    onAction(item, pressed, action)
                }
            }
            MotionEvent.ACTION_CANCEL, MotionEvent.ACTION_POINTER_DOWN -> pressedPart = null
        }
        return event.actionMasked != MotionEvent.ACTION_DOWN || pressedPart != null
    }

    override fun performClick(): Boolean = super.performClick()

    override fun dispatchHoverEvent(event: MotionEvent): Boolean =
        accessibilityProvider.dispatchHover(event) || super.dispatchHoverEvent(event)

    override fun getAccessibilityNodeProvider(): AccessibilityNodeProvider = accessibilityProvider

    private companion object {
        const val STROKE_WIDTH = 2f
        const val HALF_DIVISOR = 2f
        const val BADGE_GUARD_DP = 4
        const val LOCK_BADGE_SPACE_DP = 22f
    }
}

internal class Entries(
    private val style: RowStyle,
    private val thumbnailFor: (BoundRow) -> LoadedRowThumbnail?,
    private val onAction: (BoundRow, String, JSONObject) -> Unit,
    private val onFocusRequest: (String, String) -> Unit,
) : BaseAdapter() {
    private var rows: List<BoundRow> = emptyList()
    private var total = 0
    private var offset = 0
    private var geometry: RowGeometry? = null
    private var focus: RowFocus? = null
    private var reducedMotion = false

    val rowHeightPx: Int
        get() {
            val heightDp = geometry?.rowRect?.height
            return if (heightDp != null && heightDp > 0) {
                (heightDp * style.density).roundToInt()
            } else {
                style.target
            }
        }

    fun update(
        window: JSONObject,
        reduced: Boolean,
        inspector: RowMetadataInspector,
        revision: String,
    ) {
        val raw = window.getJSONArray("rows")
        val nextOffset = window.getInt("offset")
        val parsed = ArrayList<BoundRow>(raw.length())
        for (i in 0 until raw.length()) {
            var row = BoundRow.from(nextOffset + i, raw.getJSONObject(i))
            val missingMedia =
                row.imageWidth == null && row.videoWidth == null && row.videoDurationMs == null
            val missingMeta = missingMedia && row.folderCount == null
            if (missingMeta) {
                val cached = inspector.cachedFor(revision, row)
                if (cached != null) {
                    row =
                        row.copy(
                            imageWidth = cached.imageWidth,
                            imageHeight = cached.imageHeight,
                            videoWidth = cached.videoWidth,
                            videoHeight = cached.videoHeight,
                            videoDurationMs = cached.videoDurationMs,
                            trailingTopMeta = cached.trailingTopMeta,
                            trailingBottomMeta = cached.trailingBottomMeta,
                            folderCount = cached.folderCount,
                            fileCount = cached.fileCount,
                            subtitle = cached.subtitle ?: row.subtitle,
                            label = cached.label ?: row.label,
                        )
                }
            }
            parsed.add(row)
        }
        rows = parsed
        total = window.getInt("total")
        offset = nextOffset
        geometry = window.optJSONObject("geometry")?.let(RowGeometry::from)
        focus = RowFocus.from(window.optJSONObject("focus"))
        reducedMotion = reduced
        notifyDataSetChanged()
    }

    fun sliceRows(
        first: Int,
        count: Int,
    ): List<BoundRow> {
        val start = maxOf(first, offset)
        val end = minOf(first + count, offset + rows.size)
        return if (start < end && count > 0) {
            rows.subList(start - offset, end - offset)
        } else {
            emptyList()
        }
    }

    fun applyInspected(
        byPath: Map<String, CachedRowMeta>,
        onRecord: (BoundRow, CachedRowMeta) -> Unit,
    ) {
        var changed = false
        val updated =
            rows.map { row ->
                val meta = byPath[row.path]
                if (meta == null) {
                    row
                } else {
                    onRecord(row, meta)
                    val next =
                        row.copy(
                            imageWidth = meta.imageWidth,
                            imageHeight = meta.imageHeight,
                            videoWidth = meta.videoWidth,
                            videoHeight = meta.videoHeight,
                            videoDurationMs = meta.videoDurationMs,
                            trailingTopMeta = meta.trailingTopMeta,
                            trailingBottomMeta = meta.trailingBottomMeta,
                            folderCount = meta.folderCount,
                            fileCount = meta.fileCount,
                            subtitle = meta.subtitle ?: row.subtitle,
                            label = meta.label ?: row.label,
                        )
                    if (next != row) {
                        changed = true
                    }
                    next
                }
            }
        if (changed) {
            rows = updated
            notifyDataSetChanged()
        }
    }

    fun updateFocus(next: RowFocus?) {
        focus = next
        notifyDataSetChanged()
    }

    fun covers(
        first: Int,
        visible: Int,
    ): Boolean = first >= offset && minOf(first + visible, total) <= offset + rows.size

    override fun getCount() = total

    override fun getItem(position: Int): BoundRow? = rows.getOrNull(position - offset)

    override fun getItemId(position: Int) = position.toLong()

    override fun getView(
        position: Int,
        convertView: View?,
        parent: ViewGroup,
    ): View =
        (
            convertView as? EntryView
                ?: EntryView(parent.context, style, thumbnailFor, onAction, onFocusRequest)
        ).apply {
            val bound = getItem(position)
            val focusedPart =
                bound?.let { item ->
                    focus?.takeIf { it.path == item.path }?.part
                }
            bind(bound, geometry, focusedPart, reducedMotion)
        }
}
