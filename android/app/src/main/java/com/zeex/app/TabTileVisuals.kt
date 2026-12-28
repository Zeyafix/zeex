package com.zeex.app

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Outline
import android.graphics.Paint
import android.graphics.Path
import android.graphics.Typeface
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.InsetDrawable
import android.graphics.drawable.StateListDrawable
import android.view.View
import android.view.ViewOutlineProvider
import android.widget.TextView
import org.json.JSONObject
import kotlin.math.roundToInt

private const val CARD_CORNER_DP = 12f
private const val PREVIEW_CORNER_DP = 10f
private const val CLOSE_PILL_CORNER_DP = 16f
private const val CLOSE_PILL_INSET_DP = 8f
private const val ACTIVE_STROKE_DP = 2.5f
private const val FOCUS_STROKE_DP = 2.5f
private const val INACTIVE_STROKE_DP = 1f
private const val CLOSE_BG_ALPHA = 224
private const val PLACEHOLDER_WELL_ALPHA = 180
private const val ICON_GRID_SIZE = 24f
private const val ICON_BITMAP_DP = 36f
private const val MIN_ICON_BITMAP_PX = 24
private const val ICON_STROKE_SCALE = 1.8f
private const val MIN_ICON_STROKE_PX = 1.5f
private const val MIN_STROKE_COORDS = 4
private const val IMAGE_SUN_X = 9f
private const val IMAGE_SUN_Y = 10f
private const val IMAGE_SUN_RADIUS = 1.5f

private val IMAGE_FRAME_POINTS = floatArrayOf(4f, 5f, 20f, 5f, 20f, 19f, 4f, 19f, 4f, 5f)
private val IMAGE_HILLS_POINTS = floatArrayOf(4.5f, 17f, 10f, 12.5f, 14f, 16f, 17f, 13.5f, 19.5f, 17f)

internal fun tileCardBackground(
    style: RowStyle,
    focusedRingColor: Int = style.folderColor,
): Drawable {
    val d = style.density
    val corner = CARD_CORNER_DP * d
    val focused =
        GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = corner
            setColor(Color.TRANSPARENT)
            setStroke((FOCUS_STROKE_DP * d).roundToInt().coerceAtLeast(2), focusedRingColor)
        }
    val normal =
        GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = corner
            setColor(Color.TRANSPARENT)
        }
    return StateListDrawable().apply {
        addState(intArrayOf(android.R.attr.state_focused), focused)
        addState(intArrayOf(), normal)
    }
}

internal fun previewFrameBackground(style: RowStyle): Drawable {
    val d = style.density
    val fill =
        Color.argb(
            PLACEHOLDER_WELL_ALPHA,
            Color.red(style.selected),
            Color.green(style.selected),
            Color.blue(style.selected),
        )
    return GradientDrawable().apply {
        shape = GradientDrawable.RECTANGLE
        cornerRadius = PREVIEW_CORNER_DP * d
        setColor(fill)
    }
}

internal fun previewFrameBorder(
    style: RowStyle,
    active: Boolean,
): Drawable {
    val d = style.density
    val strokeDp = if (active) ACTIVE_STROKE_DP else INACTIVE_STROKE_DP
    val strokePx = (strokeDp * d).roundToInt().coerceAtLeast(1)
    val strokeColor = if (active) style.action else style.divider
    return GradientDrawable().apply {
        shape = GradientDrawable.RECTANGLE
        cornerRadius = PREVIEW_CORNER_DP * d
        setColor(Color.TRANSPARENT)
        setStroke(strokePx, strokeColor)
    }
}

internal fun closePillBackground(style: RowStyle): Drawable {
    val d = style.density
    val insetPx = (CLOSE_PILL_INSET_DP * d).roundToInt()
    val fill =
        Color.argb(
            CLOSE_BG_ALPHA,
            Color.red(style.surface),
            Color.green(style.surface),
            Color.blue(style.surface),
        )
    val normal =
        GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = CLOSE_PILL_CORNER_DP * d
            setColor(fill)
            setStroke((INACTIVE_STROKE_DP * d).roundToInt().coerceAtLeast(1), style.divider)
        }
    val focused =
        GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = CLOSE_PILL_CORNER_DP * d
            setColor(fill)
            setStroke((FOCUS_STROKE_DP * d).roundToInt().coerceAtLeast(2), style.folderColor)
        }
    val states =
        StateListDrawable().apply {
            addState(intArrayOf(android.R.attr.state_focused), focused)
            addState(intArrayOf(), normal)
        }
    return InsetDrawable(states, insetPx)
}

internal fun roundedClipOutline(radiusPx: Float): ViewOutlineProvider =
    object : ViewOutlineProvider() {
        override fun getOutline(
            view: View,
            outline: Outline,
        ) {
            outline.setRoundRect(0, 0, view.width, view.height, radiusPx)
        }
    }

internal fun placeholderIconBitmap(
    viewKind: String,
    style: RowStyle,
): Bitmap {
    val size = (ICON_BITMAP_DP * style.density).roundToInt().coerceAtLeast(MIN_ICON_BITMAP_PX)
    val bmp = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
    val canvas = Canvas(bmp)
    val scale = size / ICON_GRID_SIZE
    val paint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            this.style = Paint.Style.STROKE
            strokeWidth = (ICON_STROKE_SCALE * scale).coerceAtLeast(MIN_ICON_STROKE_PX)
            strokeCap = Paint.Cap.ROUND
            strokeJoin = Paint.Join.ROUND
            color = if (viewKind == "folder") style.folderColor else style.muted
        }
    when (viewKind) {
        "image" -> {
            drawStrokePoints(canvas, IMAGE_FRAME_POINTS, scale, paint)
            canvas.drawCircle(IMAGE_SUN_X * scale, IMAGE_SUN_Y * scale, IMAGE_SUN_RADIUS * scale, paint)
            drawStrokePoints(canvas, IMAGE_HILLS_POINTS, scale, paint)
        }
        "text" -> {
            paint.strokeWidth = ICON_STROKE_SCALE
            canvas.scale(scale, scale)
            canvas.drawPath(style.file, paint)
        }
        else -> {
            paint.strokeWidth = ICON_STROKE_SCALE
            canvas.scale(scale, scale)
            canvas.drawPath(style.folder, paint)
        }
    }
    return bmp
}

private fun drawStrokePoints(
    canvas: Canvas,
    points: FloatArray,
    scale: Float,
    paint: Paint,
) {
    if (points.size < MIN_STROKE_COORDS) return
    val path = Path()
    path.moveTo(points[0] * scale, points[1] * scale)
    var idx = 2
    while (idx + 1 < points.size) {
        path.lineTo(points[idx] * scale, points[idx + 1] * scale)
        idx += 2
    }
    canvas.drawPath(path, paint)
}

internal fun bindTileCaptions(
    tile: View,
    item: JSONObject,
    style: RowStyle?,
) {
    val context = tile.context
    val folderNameView = tile.findViewById<TextView>(R.id.tile_folder_name)
    val parentContextView = tile.findViewById<TextView>(R.id.tile_parent_context)
    val fileMetaView = tile.findViewById<TextView>(R.id.tile_file_meta)
    val viewKind = item.optString("viewKind", "folder")
    val dirty = item.optBoolean("dirty", false)
    val folderName = item.optString("folderName").ifEmpty { item.optString("title", "") }
    val parentContext = item.optString("parentContext", "")
    val fileName = item.optString("fileName", "")
    val fileType = item.optString("fileTypeLabel", "")

    folderNameView.text = folderName
    folderNameView.setTypeface(null, Typeface.BOLD)
    style?.let {
        folderNameView.setTextColor(it.ink)
        parentContextView.setTextColor(it.muted)
    }

    if (parentContext.isNotEmpty()) {
        parentContextView.text = parentContext
        parentContextView.visibility = View.VISIBLE
    } else {
        parentContextView.visibility = View.GONE
    }

    if (viewKind != "folder" && fileName.isNotEmpty()) {
        val typeLabel = fileType.ifEmpty { if (viewKind == "image") "Image" else "Text" }
        fileMetaView.text =
            if (dirty) {
                context.getString(R.string.tab_file_meta_unsaved_format, fileName, typeLabel)
            } else {
                context.getString(R.string.tab_file_meta_format, fileName, typeLabel)
            }
        fileMetaView.setTypeface(Typeface.MONOSPACE, if (dirty) Typeface.BOLD else Typeface.NORMAL)
        style?.let { fileMetaView.setTextColor(if (dirty) it.danger else it.muted) }
        fileMetaView.visibility = View.VISIBLE
    } else {
        fileMetaView.visibility = View.GONE
    }
}

internal fun fallbackTileAccessibleName(
    context: Context,
    number: Int,
    item: JSONObject,
): String {
    val title = item.optString("title", "")
    val viewKind = item.optString("viewKind", "folder")
    val dirty = item.optBoolean("dirty", false)
    val count = item.optInt("selected", 0)
    val baseLabel =
        when {
            viewKind == "text" && dirty -> context.getString(R.string.tab_text_unsaved_name, number, title)
            viewKind == "text" -> context.getString(R.string.tab_text_name, number, title)
            viewKind == "image" -> context.getString(R.string.tab_image_name, number, title)
            else -> context.getString(R.string.tab_name, number, title)
        }
    return if (count == 0 || viewKind != "folder") {
        baseLabel
    } else {
        context.getString(R.string.tab_selection, baseLabel, count)
    }
}

internal fun tilePlaceholderLabel(
    context: Context,
    viewKind: String,
): String =
    when (viewKind) {
        "text" -> context.getString(R.string.tab_placeholder_text)
        "image" -> context.getString(R.string.tab_placeholder_image)
        else -> context.getString(R.string.tab_placeholder_folder)
    }
