package com.zeex.app

import android.animation.ValueAnimator
import android.content.Context
import android.graphics.Bitmap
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
    val thumbnailSize: Int,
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
                thumbnailSize = data.optInt("thumbnailSize", DEFAULT_THUMBNAIL_SLOT_DP),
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
    private val searchPalette =
        data
            .optJSONObject("editorSearch")
            ?.optJSONObject(if (context.resources.configuration.isNightModeActive) "dark" else "light")
    val density = context.resources.displayMetrics.density
    val ink = palette.color("ink")
    val folderColor = palette.color("folder")
    val action = palette.color("action")
    val muted = palette.color("muted")
    val surface = palette.color("surface")
    val selected = palette.color("selected")
    val danger = palette.color("danger")
    val divider = palette.color("divider")
    val searchMatchBg = searchPalette?.color("matchBg") ?: selected
    val searchMatchFg = searchPalette?.color("matchFg") ?: ink
    val searchActiveMatchBg = searchPalette?.color("activeMatchBg") ?: action
    val searchActiveMatchFg = searchPalette?.color("activeMatchFg") ?: surface
    val searchNoMatchFg = searchPalette?.color("noMatchFg") ?: danger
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
    val undoBannerTimeoutMs =
        data
            .optLong("undoBannerTimeoutMs", UndoBannerTimer.DEFAULT_TIMEOUT_MS)
            .takeIf { it > 0L }
            ?: UndoBannerTimer.DEFAULT_TIMEOUT_MS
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
    val audioBitrateKbps: Int?,
    val sizeMeta: String?,
    val modifiedMeta: String?,
    val trailingTopMeta: String?,
    val trailingBottomMeta: String?,
    val folderCount: Long?,
    val fileCount: Long?,
    val subtitle: String?,
    val clipboardState: String?,
    val inspectableImage: Boolean,
    val inspectableVideo: Boolean,
    val inspectableAudio: Boolean,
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
                audioBitrateKbps = entry.optPositiveInt("audio_bitrate_kbps"),
                sizeMeta = entry.optNonEmptyString("size_meta"),
                modifiedMeta = entry.optNonEmptyString("modified_meta"),
                trailingTopMeta = entry.optNonEmptyString("trailing_top_meta"),
                trailingBottomMeta = entry.optNonEmptyString("trailing_bottom_meta"),
                folderCount = entry.optNonNegativeLong("folder_count"),
                fileCount = entry.optNonNegativeLong("file_count"),
                subtitle = entry.optNonEmptyString("subtitle"),
                clipboardState = entry.optNonEmptyString("clipboard_state"),
                inspectableImage = item.optBoolean("inspectableImage", false),
                inspectableVideo = item.optBoolean("inspectableVideo", false),
                inspectableAudio = item.optBoolean("inspectableAudio", false),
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

private const val CUT_ALPHA = 132
private const val FULL_ALPHA = 255
private const val APP_ICON_NUM = 4
private const val APP_ICON_DEN = 7
private const val APP_ICON_MIN_DP = 24
private const val APP_ICON_MAX_DP = 44
private const val APP_ICON_MARGIN_DP = 12
private const val APP_ICON_MIN_DRAW_PX = 4f
private const val FALLBACK_STROKE_WIDTH = 2f
private const val ROW_ICON_HALF = 2f

private fun drawRowAppIconBitmap(
    canvas: Canvas,
    target: ThumbnailDrawTarget,
    style: RowStyle,
    bitmap: Bitmap,
    scratch: ThumbnailDrawScratch,
) {
    val density = style.density
    val targetDp = ((target.thumbnailSizeDp * APP_ICON_NUM) / APP_ICON_DEN).coerceIn(APP_ICON_MIN_DP, APP_ICON_MAX_DP)
    val availDp = (minOf(target.iconRect.width, target.iconRect.height) - APP_ICON_MARGIN_DP).coerceAtLeast(0)
    val sidePx = minOf(targetDp, availDp) * density
    if (sidePx <= APP_ICON_MIN_DRAW_PX) return
    val cx = target.iconRect.centerX(density)
    val cy = target.iconRect.centerY(density)
    val half = sidePx / ROW_ICON_HALF
    scratch.dstRect.set(cx - half, cy - half, cx + half, cy + half)
    scratch.srcRect.set(0, 0, bitmap.width, bitmap.height)
    scratch.bitmapPaint.alpha = if (target.isCut) CUT_ALPHA else FULL_ALPHA
    canvas.drawBitmap(bitmap, scratch.srcRect, scratch.dstRect, scratch.bitmapPaint)
    scratch.bitmapPaint.alpha = FULL_ALPHA
}

private fun drawFallbackRowIcon(
    canvas: Canvas,
    item: BoundRow,
    layout: RowGeometry,
    style: RowStyle,
    paint: Paint,
) {
    val density = style.density
    val isCut = item.clipboardState == "cut"
    val half = style.icon / ROW_ICON_HALF
    canvas.save()
    canvas.translate(layout.iconRect.centerX(density), layout.iconRect.centerY(density))
    canvas.scale(density, density)
    canvas.translate(-half, -half)
    paint.style = Paint.Style.STROKE
    paint.strokeWidth = FALLBACK_STROKE_WIDTH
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

internal data class RowMediaProviders(
    val thumbnailFor: (BoundRow) -> LoadedRowThumbnail?,
    val appIconFor: (BoundRow) -> Bitmap?,
)

private class EntryView(
    context: Context,
    private val style: RowStyle,
    private val media: RowMediaProviders,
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
    private val secondaryCache = EllipsizeCache(TextUtils.TruncateAt.END)
    private val titleCache = RowTitleLayoutCache()
    private val drawPaints = RowDrawPaints(paint, textPaint, secondaryPaint, secondaryCache)
    private var row: BoundRow? = null
    private var baseGeometry: RowGeometry? = null
    private var measuredLayout: MeasuredRowLayout? = null
    private var focusedPart: String? = null
    private var progress = 0f
    private var pressedPart: String? = null
    private var animation: ValueAnimator? = null
    private val thumbScratch = ThumbnailDrawScratch()
    private val accessibilityProvider =
        EntryAccessibilityProvider(
            host = this,
            style = style,
            readState = {
                val item = row
                val layout = activeGeometry()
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

    private fun activeGeometry(): RowGeometry? = measuredLayout?.geometry ?: baseGeometry

    private fun ensureMeasured(): MeasuredRowLayout? {
        val existing = measuredLayout
        val item = row
        val base = baseGeometry
        return when {
            existing != null -> existing
            item == null || base == null -> null
            else -> measureRowLayout(base, item, style, drawPaints, titleCache).also { measuredLayout = it }
        }
    }

    fun bind(
        item: BoundRow?,
        layout: RowGeometry?,
        focused: String?,
        reducedMotion: Boolean,
    ) {
        val previousHeight = activeGeometry()?.rowRect?.height
        val accessibilityChanged =
            row?.path != item?.path || row?.label != item?.label || row?.selected != item?.selected
        if (row?.path != item?.path || baseGeometry != layout) pressedPart = null
        updateSelectionProgress(item, reducedMotion)
        row = item
        baseGeometry = layout
        measuredLayout =
            if (item != null && layout != null) {
                measureRowLayout(layout, item, style, drawPaints, titleCache)
            } else {
                null
            }
        focusedPart = focused
        val nextHeight = activeGeometry()?.rowRect?.height
        if (previousHeight != nextHeight) {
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
        val heightDp = ensureMeasured()?.geometry?.rowRect?.height ?: baseGeometry?.rowRect?.height
        val height =
            if (heightDp != null && heightDp > 0) {
                (heightDp * style.density).roundToInt()
            } else {
                style.target
            }
        setMeasuredDimension(width, height)
    }

    override fun onDraw(canvas: Canvas) {
        val item = row ?: return
        val measured = ensureMeasured() ?: return
        val layout = measured.geometry
        canvas.drawColor(if (item.selected) style.selected else style.surface)
        drawIcon(canvas, item, layout)
        drawRowTextAndMeta(canvas, measured, item, style, drawPaints)
        drawRowToggleAndFocus(
            canvas = canvas,
            layout = layout,
            style = style,
            paint = paint,
            state = RowToggleState(item.selected, progress, focusedPart, isInTouchMode),
        )
    }

    private fun drawIcon(
        canvas: Canvas,
        item: BoundRow,
        layout: RowGeometry,
    ) {
        if (layout.iconRect.width < style.icon) return
        val isCut = item.clipboardState == "cut"
        val thumb = if (!item.folder) media.thumbnailFor(item) else null
        val resolvedAppIcon = if (!item.folder) media.appIconFor(item)?.takeUnless { it.isRecycled } else null
        val rowIcon = if (thumb == null && !item.hasThumbnail) resolvedAppIcon else null
        val target = ThumbnailDrawTarget(layout.iconRect, layout.thumbnailSize, isCut, badgeIcon = resolvedAppIcon)
        when {
            thumb != null -> ThumbnailSlotRenderer.drawInSlot(canvas, target, style, thumb, thumbScratch)
            rowIcon != null -> drawRowAppIconBitmap(canvas, target, style, rowIcon, thumbScratch)
            else -> drawFallbackRowIcon(canvas, item, layout, style, paint)
        }
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        val part = activeGeometry()?.hitTest(event.x / style.density, event.y / style.density)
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
    }
}

private fun applyMediaMeta(
    row: BoundRow,
    meta: CachedRowMeta,
): BoundRow =
    row.copy(
        imageWidth = meta.imageWidth ?: row.imageWidth,
        imageHeight = meta.imageHeight ?: row.imageHeight,
        videoWidth = meta.videoWidth ?: row.videoWidth,
        videoHeight = meta.videoHeight ?: row.videoHeight,
        videoDurationMs = meta.videoDurationMs ?: row.videoDurationMs,
        audioBitrateKbps = meta.audioBitrateKbps ?: row.audioBitrateKbps,
        folderCount = meta.folderCount ?: row.folderCount,
        fileCount = meta.fileCount ?: row.fileCount,
    )

private fun applyTextMeta(
    row: BoundRow,
    meta: CachedRowMeta,
): BoundRow =
    row.copy(
        sizeMeta = meta.sizeMeta ?: row.sizeMeta,
        modifiedMeta = meta.modifiedMeta ?: row.modifiedMeta,
        trailingTopMeta = meta.trailingTopMeta ?: row.trailingTopMeta,
        trailingBottomMeta = meta.trailingBottomMeta ?: row.trailingBottomMeta,
        subtitle = meta.subtitle ?: row.subtitle,
        label = meta.label ?: row.label,
    )

private fun applyCachedRowMeta(
    row: BoundRow,
    meta: CachedRowMeta,
): BoundRow = applyTextMeta(applyMediaMeta(row, meta), meta)

internal class Entries(
    private val style: RowStyle,
    private val media: RowMediaProviders,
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

    val thumbnailSizeDp: Int
        get() = geometry?.thumbnailSize ?: DEFAULT_THUMBNAIL_SLOT_DP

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
                row.imageWidth == null &&
                    row.videoWidth == null &&
                    row.videoDurationMs == null &&
                    row.audioBitrateKbps == null
            val missingMeta = missingMedia && row.folderCount == null
            if (missingMeta) {
                val cached = inspector.cachedFor(revision, row)
                if (cached != null) {
                    row = applyCachedRowMeta(row, cached)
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
                    val next = applyCachedRowMeta(row, meta)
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
                ?: EntryView(parent.context, style, media, onAction, onFocusRequest)
        ).apply {
            val bound = getItem(position)
            val focusedPart =
                bound?.let { item ->
                    focus?.takeIf { it.path == item.path }?.part
                }
            bind(bound, geometry, focusedPart, reducedMotion)
        }
}
