package com.zeex.app

import android.animation.ValueAnimator
import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.text.TextUtils
import android.view.View
import android.view.ViewGroup
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.BaseAdapter
import android.widget.LinearLayout
import android.widget.TextView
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

internal class RowStyle(
    context: Context,
    data: JSONObject,
) {
    private val palette = data.getJSONObject(if (context.resources.configuration.isNightModeActive) "dark" else "light")
    val density = context.resources.displayMetrics.density
    val ink = palette.color("ink")
    val folderColor = palette.color("folder")
    val action = palette.color("action")
    val muted = palette.color("muted")
    val surface = palette.color("surface")
    val selected = palette.color("selected")
    val folder = data.getJSONArray("folder").stroke()
    val file = data.getJSONArray("file").stroke()
    val check = data.getJSONArray("check").stroke()
    val dot = data.getInt("dot").toFloat()
    val target = (data.getInt("target") * density).roundToInt()
    val gutter = (data.getInt("gutter") * density).roundToInt()
    val icon = data.getInt("icon").toFloat()
    val text = data.getInt("text").toFloat()
    val duration = data.getLong("transition_ms")
}

private class Glyph(
    context: Context,
    private val style: RowStyle,
) : View(context) {
    private val paint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            strokeWidth = 2f
            strokeJoin = Paint.Join.ROUND
            strokeCap = Paint.Cap.ROUND
        }
    private var folder: Boolean? = null
    private var progress = 0f
    private var identity: String? = null
    private var animation: ValueAnimator? = null

    fun icon(directory: Boolean) {
        folder = directory
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        invalidate()
    }

    fun mark(
        path: String,
        selected: Boolean,
    ) {
        val target = if (selected) 1f else 0f
        val animate = path == identity && isSelected != selected && ValueAnimator.areAnimatorsEnabled()
        if (path != identity || isSelected != selected) {
            animation?.cancel()
            if (animate) {
                animation =
                    ValueAnimator.ofFloat(progress, target).apply {
                        duration = style.duration
                        addUpdateListener {
                            progress = it.animatedValue as Float
                            invalidate()
                        }
                        start()
                    }
            } else {
                progress = target
            }
        }
        identity = path
        isSelected = selected
        invalidate()
    }

    @Suppress("DEPRECATION")
    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        if (folder == null) {
            info.className = "android.widget.CheckBox"
            info.isCheckable = true
            info.isChecked = isSelected
        }
    }

    override fun onDraw(canvas: Canvas) {
        val half = style.icon / 2
        canvas.save()
        canvas.translate(width / 2f, height / 2f)
        canvas.scale(style.density, style.density)
        canvas.translate(-half, -half)
        paint.style = Paint.Style.STROKE
        when (folder) {
            true -> {
                paint.color = style.folderColor
                canvas.drawPath(style.folder, paint)
            }
            false -> {
                paint.color = style.muted
                canvas.drawPath(style.file, paint)
            }
            null -> {
                canvas.scale(progress, progress, half, half)
                paint.color = style.action
                canvas.drawPath(style.check, paint)
            }
        }
        canvas.restore()
        if (folder == null && progress < 1f) {
            paint.style = Paint.Style.FILL
            paint.color = style.muted
            canvas.drawCircle(width / 2f, height / 2f, style.dot * style.density * (1f - progress), paint)
        }
    }
}

private class EntryView(
    context: Context,
    private val style: RowStyle,
) : LinearLayout(context) {
    private val glyph = Glyph(context, style)
    private val label =
        TextView(context).apply {
            isSingleLine = true
            ellipsize = TextUtils.TruncateAt.MIDDLE
            textSize = style.text
            setTextColor(style.ink)
            gravity = android.view.Gravity.CENTER_VERTICAL
            minimumHeight = style.target
        }
    private val mark = Glyph(context, style)

    init {
        setPadding(style.gutter / 2, 0, style.gutter, 0)
        addView(glyph, style.target, LayoutParams.MATCH_PARENT)
        addView(label, LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f))
        addView(mark, style.target, LayoutParams.MATCH_PARENT)
        for (control in listOf(label, mark)) {
            control.isFocusable = true
            control.setBackgroundResource(android.R.drawable.list_selector_background)
        }
    }

    fun bind(
        row: JSONObject?,
        actions: JSONObject?,
        send: (JSONObject) -> Unit,
    ) {
        val selected = row?.getBoolean("selected") == true
        setBackgroundColor(if (selected) style.selected else style.surface)
        glyph.visibility = if (row == null) INVISIBLE else VISIBLE
        mark.visibility = glyph.visibility
        label.text = row?.getString("name")
        label.contentDescription = actions?.getString("label")
        label.isEnabled = row != null
        label.isSelected = selected
        if (row != null && actions != null) {
            glyph.icon(row.getBoolean("folder"))
            glyph.setOnClickListener { label.performClick() }
            label.setOnClickListener { send(actions.getJSONObject("activate")) }
            mark.contentDescription = actions.getString("toggleLabel")
            mark.mark(row.getString("path"), selected)
            mark.setOnClickListener { send(actions.getJSONObject("toggle")) }
        }
    }
}

internal class Entries(
    private val style: RowStyle,
    private val send: (JSONObject) -> Unit,
) : BaseAdapter() {
    private var rows = JSONArray()
    private var total = 0
    private var offset = 0

    fun update(window: JSONObject) {
        rows = window.getJSONArray("rows")
        total = window.getInt("total")
        offset = window.getInt("offset")
        notifyDataSetChanged()
    }

    fun covers(
        first: Int,
        visible: Int,
    ): Boolean = first >= offset && minOf(first + visible, total) <= offset + rows.length()

    override fun getCount() = total

    override fun getItem(position: Int): JSONObject? = rows.optJSONObject(position - offset)

    override fun getItemId(position: Int) = position.toLong()

    override fun getView(
        position: Int,
        convertView: View?,
        parent: ViewGroup,
    ): View =
        (convertView as? EntryView ?: EntryView(parent.context, style)).apply {
            val row = getItem(position)
            bind(row?.getJSONObject("entry"), row?.getJSONObject("actions"), send)
        }
}
