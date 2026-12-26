package com.zeex.app

import android.app.Activity
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.graphics.RectF
import android.graphics.Typeface
import android.os.Environment
import android.os.StatFs
import android.os.storage.StorageManager
import android.os.storage.StorageVolume
import android.text.TextPaint
import android.text.TextUtils
import android.view.View
import android.view.ViewGroup
import android.widget.BaseAdapter
import android.widget.FrameLayout
import android.widget.ListView
import android.widget.Toast
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import kotlin.math.roundToInt

private const val ASCII_LIMIT = 128
private const val MAX_PERMILLE = 1000f
private const val BAR_RADIUS_DIVISOR = 2f
private const val HALF_DIVISOR = 2f
private const val STROKE_WIDTH = 2f
private const val FOCUS_STROKE_DP = 2f
private const val TRIGGER_CORNER_DP = 10f
private const val TRIGGER_INSET_DP = 4f
private const val TRIGGER_PAD_X_DP = 10f
private const val TRIGGER_ICON_DP = 18f
private const val TRIGGER_GAP_DP = 6f
private const val TRIGGER_TEXT_SP = 12f
private const val TRIGGER_BAR_H_DP = 3f
private const val TRIGGER_BAR_GAP_DP = 4f
private const val TRIGGER_BAR_HEIGHT_FACTOR = 3f
private const val TRIGGER_MIN_BAR_W_DP = 52f
private const val TRIGGER_COMPACT_BAR_W_DP = 28f
private const val TRIGGER_COMPACT_ICON_OFFSET_DP = 4f
private const val TRIGGER_COMPACT_BAR_OFFSET_DP = 9f
private const val TRIGGER_EXPANDED_MIN_SCREEN_DP = 520
private const val TRIGGER_EXPANDED_MAX_FONT_SCALE = 1.3f
private const val CARD_PAD_X_DP = 16f
private const val CARD_PAD_Y_DP = 12f
private const val CARD_ICON_DP = 22f
private const val CARD_GAP_X_DP = 14f
private const val CARD_ROW_GAP_DP = 6f
private const val CARD_BAR_H_DP = 6f
private const val CARD_TITLE_SP = 16f
private const val CARD_BADGE_SP = 12f
private const val CARD_META_SP = 12f
private const val CARD_BADGE_GAP_DP = 8f
private const val CARD_MIN_HEIGHT_DP = 76f

private fun isForbiddenSystemRoot(dir: File): Boolean {
    val canonical = runCatching { dir.canonicalPath }.getOrElse { dir.absolutePath }
    return canonical == "/system" ||
        canonical.startsWith("/system/") ||
        canonical == "/data" ||
        canonical.startsWith("/data/")
}

private fun isVolumeIdChar(ch: Char): Boolean = ch.isLetterOrDigit() && ch.code < ASCII_LIMIT || ch == '-' || ch == '_'

private fun sanitizeVolumeId(
    raw: String?,
    fallbackIndex: Int,
): String {
    val cleaned =
        raw
            .orEmpty()
            .map { ch -> if (isVolumeIdChar(ch)) ch else '-' }
            .joinToString("")
            .trim('-')
    return cleaned.ifEmpty { "volume-$fallbackIndex" }
}

private fun statVolumeCapacity(dir: File): Pair<Long, Long>? =
    runCatching {
        val stat = StatFs(dir.absolutePath)
        val total = stat.totalBytes.coerceAtLeast(0L)
        val free = stat.availableBytes.coerceAtLeast(0L).coerceAtMost(total)
        total to free
    }.getOrNull()

private fun makeVolumeJson(
    volumeId: String,
    label: String,
    dir: File,
    isPrimary: Boolean,
    removable: Boolean,
): JSONObject {
    val capacity = statVolumeCapacity(dir)
    return JSONObject()
        .put("volumeId", volumeId)
        .put("label", label)
        .put("path", dir.absolutePath)
        .put("isPrimary", isPrimary)
        .put("removable", removable)
        .apply {
            if (capacity != null) {
                put("totalBytes", capacity.first)
                put("freeBytes", capacity.second)
            }
        }
}

private fun isMountedState(state: String?): Boolean =
    state == Environment.MEDIA_MOUNTED || state == Environment.MEDIA_MOUNTED_READ_ONLY

private fun resolveMountedDirectory(
    volume: StorageVolume,
    seenPaths: MutableSet<String>,
): File? {
    val allowed = (volume.isPrimary || volume.isRemovable) && isMountedState(volume.state)
    val dir = if (allowed) volume.directory else null
    val valid = dir?.takeIf { it.isDirectory && it.canRead() && !isForbiddenSystemRoot(it) } ?: return null
    val canonical = runCatching { valid.canonicalPath }.getOrElse { valid.absolutePath }
    return if (seenPaths.add(canonical)) valid else null
}

private fun allocateUniqueVolumeId(
    baseId: String,
    seenIds: MutableSet<String>,
): String {
    var uniqueId = baseId
    var suffix = 2
    while (!seenIds.add(uniqueId)) {
        uniqueId = "$baseId-$suffix"
        suffix++
    }
    return uniqueId
}

internal fun enumerateMountedStorageVolumes(context: Context): JSONArray {
    val result = JSONArray()
    val seenIds = HashSet<String>()
    val seenPaths = HashSet<String>()
    var hasPrimary = false
    val manager = context.getSystemService(StorageManager::class.java)
    val volumes = manager?.storageVolumes.orEmpty()

    for ((index, volume) in volumes.withIndex()) {
        val dir = resolveMountedDirectory(volume, seenPaths) ?: continue
        val isPrimary = volume.isPrimary && !hasPrimary
        val baseId = if (isPrimary) "primary" else sanitizeVolumeId(volume.uuid, index + 1)
        val uniqueId = allocateUniqueVolumeId(baseId, seenIds)
        if (isPrimary) {
            hasPrimary = true
        }
        val rawLabel = volume.getDescription(context)?.trim().orEmpty()
        val label =
            rawLabel.ifEmpty {
                if (isPrimary) context.getString(R.string.root) else uniqueId
            }
        result.put(makeVolumeJson(uniqueId, label, dir, isPrimary, volume.isRemovable))
    }

    if (!hasPrimary) {
        val fallbackDir = Environment.getExternalStorageDirectory()
        if (fallbackDir.isDirectory && !isForbiddenSystemRoot(fallbackDir)) {
            result.put(
                makeVolumeJson(
                    volumeId = "primary",
                    label = context.getString(R.string.root),
                    dir = fallbackDir,
                    isPrimary = true,
                    removable = false,
                ),
            )
        }
    }
    return result
}

internal data class StorageVolumeRow(
    val id: String,
    val label: String,
    val icon: String,
    val isPrimary: Boolean,
    val removable: Boolean,
    val readonly: Boolean,
    val active: Boolean,
    val usageKnown: Boolean,
    val usagePermille: Int,
    val highUsage: Boolean,
    val usageSummary: String,
    val compactSummary: String,
    val accessibleLabel: String,
) {
    companion object {
        fun from(data: JSONObject): StorageVolumeRow =
            StorageVolumeRow(
                id = data.getString("id"),
                label = data.getString("label"),
                icon = data.optString("icon", "hard_drive"),
                isPrimary = data.optBoolean("isPrimary", false),
                removable = data.optBoolean("removable", false),
                readonly = data.optBoolean("readonly", false),
                active = data.optBoolean("active", false),
                usageKnown = data.optBoolean("usageKnown", false),
                usagePermille = data.optInt("usagePermille", 0),
                highUsage = data.optBoolean("highUsage", false),
                usageSummary = data.optString("usageSummary", ""),
                compactSummary = data.optString("compactSummary", ""),
                accessibleLabel = data.optString("accessibleLabel", data.getString("label")),
            )

        fun listFrom(array: JSONArray?): List<StorageVolumeRow> {
            if (array == null) return emptyList()
            val out = ArrayList<StorageVolumeRow>(array.length())
            for (i in 0 until array.length()) {
                out.add(from(array.getJSONObject(i)))
            }
            return out
        }
    }
}

private data class VectorIconDraw(
    val strokes: List<Path>,
    val cx: Float,
    val cy: Float,
    val sizeDp: Float,
    val color: Int,
)

private fun drawVectorIcon(
    canvas: Canvas,
    style: RowStyle,
    paint: Paint,
    spec: VectorIconDraw,
) {
    if (spec.strokes.isEmpty()) return
    val scale = (spec.sizeDp / style.icon) * style.density
    val half = style.icon / HALF_DIVISOR
    canvas.save()
    canvas.translate(spec.cx, spec.cy)
    canvas.scale(scale, scale)
    canvas.translate(-half, -half)
    paint.style = Paint.Style.STROKE
    paint.strokeWidth = STROKE_WIDTH
    paint.color = spec.color
    for (stroke in spec.strokes) {
        canvas.drawPath(stroke, paint)
    }
    canvas.restore()
}

private fun drawUsageBar(
    canvas: Canvas,
    paint: Paint,
    rect: RectF,
    style: RowStyle,
    volume: StorageVolumeRow,
) {
    val radius = rect.height() / BAR_RADIUS_DIVISOR
    paint.style = Paint.Style.FILL
    paint.color = style.divider
    canvas.drawRoundRect(rect, radius, radius, paint)
    if (volume.usageKnown && volume.usagePermille > 0) {
        val ratio = (volume.usagePermille / MAX_PERMILLE).coerceIn(0f, 1f)
        val fillWidth = (rect.width() * ratio).coerceAtLeast(rect.height())
        val fillRight = (rect.left + fillWidth).coerceAtMost(rect.right)
        val fillRect = RectF(rect.left, rect.top, fillRight, rect.bottom)
        paint.color = if (volume.highUsage) style.danger else style.folderColor
        canvas.drawRoundRect(fillRect, radius, radius, paint)
    }
}

private class StorageTriggerView(
    context: Context,
    private val style: RowStyle,
    onPress: () -> Unit,
) : View(context) {
    private val paint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            strokeJoin = Paint.Join.ROUND
            strokeCap = Paint.Cap.ROUND
        }
    private val textPaint =
        TextPaint(Paint.ANTI_ALIAS_FLAG).apply {
            typeface = Typeface.MONOSPACE
            color = this@StorageTriggerView.style.muted
        }
    private val rect = RectF()
    private val barRect = RectF()
    private var active: StorageVolumeRow? = null

    init {
        isClickable = true
        isFocusable = true
        setOnClickListener { onPress() }
    }

    fun bind(
        volume: StorageVolumeRow?,
        panelOpen: Boolean,
    ) {
        active = volume
        isSelected = panelOpen
        val summary = volume?.accessibleLabel ?: context.getString(R.string.storage_title)
        val label = context.getString(R.string.storage_switcher_description, summary)
        contentDescription = label
        tooltipText = label
        requestLayout()
        invalidate()
    }

    override fun drawableStateChanged() {
        super.drawableStateChanged()
        invalidate()
    }

    private fun isCompactMode(): Boolean {
        val config = resources.configuration
        return config.screenWidthDp < TRIGGER_EXPANDED_MIN_SCREEN_DP ||
            config.fontScale > TRIGGER_EXPANDED_MAX_FONT_SCALE
    }

    override fun onMeasure(
        widthMeasureSpec: Int,
        heightMeasureSpec: Int,
    ) {
        if (isCompactMode()) {
            setMeasuredDimension(style.target, style.target)
            return
        }
        val density = style.density
        val fontScale = resources.configuration.fontScale
        textPaint.textSize = TRIGGER_TEXT_SP * density * fontScale
        val caption = triggerCaption()
        val textW = textPaint.measureText(caption).coerceAtLeast(TRIGGER_MIN_BAR_W_DP * density)
        val contentW = (TRIGGER_PAD_X_DP * 2f + TRIGGER_ICON_DP + TRIGGER_GAP_DP) * density + textW
        val desiredW = contentW.roundToInt().coerceAtLeast(style.target)
        val barExtra = TRIGGER_BAR_H_DP * density * TRIGGER_BAR_HEIGHT_FACTOR
        val desiredH = style.target.coerceAtLeast((textPaint.fontSpacing + barExtra).roundToInt())
        setMeasuredDimension(
            resolveSize(desiredW, widthMeasureSpec),
            resolveSize(desiredH, heightMeasureSpec),
        )
    }

    override fun onDraw(canvas: Canvas) {
        val volume = active ?: return
        val density = style.density
        val inset = TRIGGER_INSET_DP * density
        val radius = TRIGGER_CORNER_DP * density
        rect.set(inset, inset, width - inset, height - inset)
        if (isPressed || isSelected) {
            paint.style = Paint.Style.FILL
            paint.color = style.selected
            canvas.drawRoundRect(rect, radius, radius, paint)
        }
        if (isFocused && !isInTouchMode) {
            paint.style = Paint.Style.STROKE
            paint.strokeWidth = FOCUS_STROKE_DP * density
            paint.color = style.folderColor
            canvas.drawRoundRect(rect, radius, radius, paint)
        }
        if (isCompactMode()) {
            val iconSpec =
                VectorIconDraw(
                    strokes = style.actionIcons[volume.icon].orEmpty(),
                    cx = width / HALF_DIVISOR,
                    cy = height / HALF_DIVISOR - TRIGGER_COMPACT_ICON_OFFSET_DP * density,
                    sizeDp = TRIGGER_ICON_DP,
                    color = if (volume.highUsage) style.danger else style.folderColor,
                )
            drawVectorIcon(canvas, style, paint, iconSpec)
            val barW = TRIGGER_COMPACT_BAR_W_DP * density
            val barH = TRIGGER_BAR_H_DP * density
            val barLeft = (width - barW) / HALF_DIVISOR
            val barTop = height / HALF_DIVISOR + TRIGGER_COMPACT_BAR_OFFSET_DP * density
            barRect.set(barLeft, barTop, barLeft + barW, barTop + barH)
            drawUsageBar(canvas, paint, barRect, style, volume)
            return
        }
        val iconSpec =
            VectorIconDraw(
                strokes = style.actionIcons[volume.icon].orEmpty(),
                cx = (TRIGGER_PAD_X_DP + TRIGGER_ICON_DP / HALF_DIVISOR) * density,
                cy = height / HALF_DIVISOR,
                sizeDp = TRIGGER_ICON_DP,
                color = if (volume.highUsage) style.danger else style.folderColor,
            )
        drawVectorIcon(canvas, style, paint, iconSpec)
        val textLeft = (TRIGGER_PAD_X_DP + TRIGGER_ICON_DP + TRIGGER_GAP_DP) * density
        val textRight = width - TRIGGER_PAD_X_DP * density
        val availW = (textRight - textLeft).coerceAtLeast(1f)
        val fontScale = resources.configuration.fontScale
        textPaint.textSize = TRIGGER_TEXT_SP * density * fontScale
        textPaint.color = if (volume.highUsage) style.danger else style.ink
        val clipped = TextUtils.ellipsize(triggerCaption(), textPaint, availW, TextUtils.TruncateAt.END)
        val fm = textPaint.fontMetrics
        val textH = fm.descent - fm.ascent
        val barH = TRIGGER_BAR_H_DP * density
        val gap = TRIGGER_BAR_GAP_DP * density
        val topY = (height - (textH + gap + barH)) / HALF_DIVISOR
        canvas.drawText(clipped, 0, clipped.length, textLeft, topY - fm.ascent, textPaint)
        barRect.set(textLeft, topY + textH + gap, textRight, topY + textH + gap + barH)
        drawUsageBar(canvas, paint, barRect, style, volume)
    }

    private fun triggerCaption(): String {
        val volume = active ?: return context.getString(R.string.storage_title)
        return volume.compactSummary.ifEmpty { volume.label }
    }
}

private class VolumeCardView(
    context: Context,
    private val style: RowStyle,
) : View(context) {
    private val paint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            strokeJoin = Paint.Join.ROUND
            strokeCap = Paint.Cap.ROUND
        }
    private val titlePaint = TextPaint(Paint.ANTI_ALIAS_FLAG)
    private val badgePaint = TextPaint(Paint.ANTI_ALIAS_FLAG)
    private val metaPaint =
        TextPaint(Paint.ANTI_ALIAS_FLAG).apply {
            typeface = Typeface.MONOSPACE
        }
    private val barRect = RectF()
    private val focusRect = RectF()
    private var volume: StorageVolumeRow? = null

    init {
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_YES
    }

    fun bind(item: StorageVolumeRow) {
        volume = item
        isSelected = item.active
        contentDescription = item.accessibleLabel
        requestLayout()
        invalidate()
    }

    override fun onMeasure(
        widthMeasureSpec: Int,
        heightMeasureSpec: Int,
    ) {
        val density = style.density
        val fontScale = resources.configuration.fontScale
        titlePaint.textSize = CARD_TITLE_SP * density * fontScale
        metaPaint.textSize = CARD_META_SP * density * fontScale
        val contentH =
            (CARD_PAD_Y_DP * 2f + CARD_ROW_GAP_DP * 2f + CARD_BAR_H_DP) * density +
                titlePaint.fontSpacing +
                metaPaint.fontSpacing
        val desiredH = contentH.roundToInt().coerceAtLeast((CARD_MIN_HEIGHT_DP * density).roundToInt())
        val width = MeasureSpec.getSize(widthMeasureSpec)
        setMeasuredDimension(width, resolveSize(desiredH, heightMeasureSpec))
    }

    override fun onDraw(canvas: Canvas) {
        val item = volume ?: return
        val density = style.density
        canvas.drawColor(if (item.active) style.selected else style.surface)
        if (isFocused && !isInTouchMode) {
            focusRect.set(density, density, width - density, height - density)
            paint.style = Paint.Style.STROKE
            paint.strokeWidth = FOCUS_STROKE_DP * density
            paint.color = style.folderColor
            canvas.drawRect(focusRect, paint)
        }
        val padX = CARD_PAD_X_DP * density
        val iconColor =
            when {
                item.highUsage -> style.danger
                item.active -> style.folderColor
                else -> style.muted
            }
        val iconSpec =
            VectorIconDraw(
                strokes = style.actionIcons[item.icon].orEmpty(),
                cx = padX + (CARD_ICON_DP / HALF_DIVISOR) * density,
                cy = height / HALF_DIVISOR,
                sizeDp = CARD_ICON_DP,
                color = iconColor,
            )
        drawVectorIcon(canvas, style, paint, iconSpec)
        val contentLeft = padX + (CARD_ICON_DP + CARD_GAP_X_DP) * density
        val contentRight = (width - padX).coerceAtLeast(contentLeft + 1f)
        drawVolumeDetails(canvas, item, contentLeft, contentRight)
    }

    private fun drawVolumeDetails(
        canvas: Canvas,
        item: StorageVolumeRow,
        contentLeft: Float,
        contentRight: Float,
    ) {
        val density = style.density
        val fontScale = resources.configuration.fontScale
        val padY = CARD_PAD_Y_DP * density
        val badgeText = badgeLabel(item)
        badgePaint.textSize = CARD_BADGE_SP * density * fontScale
        badgePaint.typeface = if (item.active) Typeface.DEFAULT_BOLD else Typeface.DEFAULT
        badgePaint.color = if (item.active) style.action else style.muted
        val badgeW =
            if (badgeText.isEmpty()) 0f else badgePaint.measureText(badgeText) + CARD_BADGE_GAP_DP * density

        titlePaint.textSize = CARD_TITLE_SP * density * fontScale
        titlePaint.typeface = if (item.active) Typeface.DEFAULT_BOLD else Typeface.DEFAULT
        titlePaint.color = style.ink
        val titleFm = titlePaint.fontMetrics
        val titleBaseline = padY - titleFm.ascent
        val titleAvail = (contentRight - contentLeft - badgeW).coerceAtLeast(1f)
        val clippedTitle = TextUtils.ellipsize(item.label, titlePaint, titleAvail, TextUtils.TruncateAt.END)
        canvas.drawText(clippedTitle, 0, clippedTitle.length, contentLeft, titleBaseline, titlePaint)
        if (badgeText.isNotEmpty()) {
            val badgeX = contentRight - badgePaint.measureText(badgeText)
            canvas.drawText(badgeText, badgeX, titleBaseline, badgePaint)
        }

        val barTop = padY + (titleFm.descent - titleFm.ascent) + CARD_ROW_GAP_DP * density
        val barBottom = barTop + CARD_BAR_H_DP * density
        barRect.set(contentLeft, barTop, contentRight, barBottom)
        drawUsageBar(canvas, paint, barRect, style, item)

        metaPaint.textSize = CARD_META_SP * density * fontScale
        metaPaint.color = if (item.highUsage) style.danger else style.muted
        val metaFm = metaPaint.fontMetrics
        val metaBaseline = barBottom + CARD_ROW_GAP_DP * density - metaFm.ascent
        val metaAvail = (contentRight - contentLeft).coerceAtLeast(1f)
        val clippedMeta = TextUtils.ellipsize(item.usageSummary, metaPaint, metaAvail, TextUtils.TruncateAt.END)
        canvas.drawText(clippedMeta, 0, clippedMeta.length, contentLeft, metaBaseline, metaPaint)
    }

    private fun badgeLabel(item: StorageVolumeRow): String =
        when {
            item.active -> context.getString(R.string.volume_active_badge)
            item.readonly -> context.getString(R.string.volume_readonly_badge)
            item.removable -> context.getString(R.string.volume_removable_badge)
            else -> ""
        }
}

private class VolumeAdapter(
    private val style: RowStyle,
) : BaseAdapter() {
    private var items: List<StorageVolumeRow> = emptyList()

    fun update(next: List<StorageVolumeRow>) {
        items = next
        notifyDataSetChanged()
    }

    override fun getCount(): Int = items.size

    override fun getItem(position: Int): StorageVolumeRow = items[position]

    override fun getItemId(position: Int): Long = position.toLong()

    override fun getView(
        position: Int,
        convertView: View?,
        parent: ViewGroup,
    ): View =
        (convertView as? VolumeCardView ?: VolumeCardView(parent.context, style)).apply {
            bind(getItem(position))
        }
}

internal class VolumesPanel(
    private val activity: Activity,
    private val onSwitchVolume: (String) -> Unit,
    private val onOpenStateChanged: (Boolean) -> Unit,
) {
    private val triggerSlot = activity.findViewById<FrameLayout>(R.id.storage_trigger_slot)
    private val folderContent = activity.findViewById<View>(R.id.folder_content)
    private val panel = activity.findViewById<View>(R.id.volumes_panel)
    private val backSlot = activity.findViewById<FrameLayout>(R.id.volumes_back_slot)
    private val list = activity.findViewById<ListView>(R.id.volumes_list)
    private var trigger: StorageTriggerView? = null
    private var adapter: VolumeAdapter? = null
    private var latest: List<StorageVolumeRow> = emptyList()

    val isOpen: Boolean
        get() = panel.visibility == View.VISIBLE

    init {
        list.setOnItemClickListener { _, _, position, _ ->
            val selected = latest.getOrNull(position) ?: return@setOnItemClickListener
            close()
            onSwitchVolume(selected.id)
        }
    }

    fun applyStyle(style: RowStyle) {
        backSlot.removeAllViews()
        backSlot.addView(
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["arrow_left"].orEmpty(),
                tintColor = style.ink,
                label = activity.getString(R.string.storage_back),
                onPress = { close() },
            ),
        )
        val nextTrigger =
            StorageTriggerView(activity, style) {
                if (isOpen) close() else open()
            }
        trigger = nextTrigger
        triggerSlot.removeAllViews()
        triggerSlot.addView(nextTrigger)
        val nextAdapter = VolumeAdapter(style)
        adapter = nextAdapter
        list.adapter = nextAdapter
        syncViews()
    }

    fun render(volumesArray: JSONArray?) {
        latest = StorageVolumeRow.listFrom(volumesArray)
        syncViews()
    }

    fun sync(
        activeVolumeId: String?,
        onReload: () -> Unit,
    ) {
        activity.phone.syncVolumes { result ->
            if (result == null) return@syncVolumes
            render(result.optJSONArray("volumes"))
            val removed = result.optJSONArray("removedIds")
            val activeRemoved =
                activeVolumeId != null &&
                    removed != null &&
                    (0 until removed.length()).any { removed.getString(it) == activeVolumeId }
            if (activeRemoved) {
                Toast.makeText(activity, R.string.volume_unmounted_notice, Toast.LENGTH_SHORT).show()
            }
            if (result.optBoolean("changed", false) || activeRemoved) {
                onReload()
            }
        }
    }

    fun open() {
        if (latest.isEmpty()) return
        panel.show(true)
        folderContent.visibility = View.INVISIBLE
        onOpenStateChanged(true)
        syncViews()
    }

    fun close(): Boolean {
        if (!isOpen) return false
        panel.show(false)
        folderContent.visibility = View.VISIBLE
        onOpenStateChanged(false)
        syncViews()
        return true
    }

    private fun syncViews() {
        val activeVolume = latest.firstOrNull { it.active } ?: latest.firstOrNull()
        triggerSlot.show(activeVolume != null)
        trigger?.bind(activeVolume, isOpen)
        adapter?.update(latest)
    }
}

internal class StorageMediaReceiver(
    private val onStorageChanged: () -> Unit,
) : BroadcastReceiver() {
    private var registered = false

    fun register(context: Context) {
        if (registered) return
        context.registerReceiver(this, intentFilter(), Context.RECEIVER_EXPORTED)
        registered = true
    }

    fun unregister(context: Context) {
        if (!registered) return
        context.unregisterReceiver(this)
        registered = false
    }

    override fun onReceive(
        context: Context?,
        intent: Intent?,
    ) {
        onStorageChanged()
    }

    companion object {
        fun intentFilter(): IntentFilter =
            IntentFilter().apply {
                addAction(Intent.ACTION_MEDIA_MOUNTED)
                addAction(Intent.ACTION_MEDIA_UNMOUNTED)
                addAction(Intent.ACTION_MEDIA_EJECT)
                addAction(Intent.ACTION_MEDIA_REMOVED)
                addAction(Intent.ACTION_MEDIA_BAD_REMOVAL)
                addDataScheme("file")
            }
    }
}
