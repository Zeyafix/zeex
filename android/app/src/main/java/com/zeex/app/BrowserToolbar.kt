package com.zeex.app

import android.app.Activity
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.graphics.RectF
import android.graphics.Typeface
import android.text.TextPaint
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.LinearLayout
import android.widget.ScrollView
import org.json.JSONObject
import kotlin.math.roundToInt

internal data class ToolbarItem(
    val id: String,
    val label: String,
    val icon: String,
    val destructive: Boolean,
) {
    companion object {
        fun from(data: JSONObject): ToolbarItem =
            ToolbarItem(
                id = data.getString("id"),
                label = data.getString("label"),
                icon = data.getString("icon"),
                destructive = data.optBoolean("destructive", false),
            )
    }
}

internal data class ToolbarGroup(
    val kind: String,
    val controls: List<ToolbarItem>,
) {
    companion object {
        fun from(data: JSONObject): ToolbarGroup {
            val array = data.getJSONArray("controls")
            val controls = ArrayList<ToolbarItem>(array.length())
            for (i in 0 until array.length()) {
                controls.add(ToolbarItem.from(array.getJSONObject(i)))
            }
            return ToolbarGroup(
                kind = data.getString("kind"),
                controls = controls,
            )
        }
    }
}

internal data class ToolbarState(
    val selectionMode: Boolean,
    val readonly: Boolean,
    val selectedPaths: List<String>,
    val renameSelection: Pair<Int, Int>?,
    val clipboard: ClipboardQueueState?,
    val primaryGroups: List<ToolbarGroup>,
    val primary: List<ToolbarItem>,
    val danger: ToolbarItem?,
    val trash: ToolbarItem,
) {
    companion object {
        fun from(data: JSONObject): ToolbarState {
            val pathsArray = data.getJSONArray("selectedPaths")
            val paths = ArrayList<String>(pathsArray.length())
            for (i in 0 until pathsArray.length()) {
                paths.add(pathsArray.getString(i))
            }
            val renameSelection =
                data.optJSONObject("renameSelection")?.let { range ->
                    range.optInt("start", 0) to range.optInt("end", 0)
                }
            val primaryArray = data.getJSONArray("primary")
            val primary = ArrayList<ToolbarItem>(primaryArray.length())
            for (i in 0 until primaryArray.length()) {
                primary.add(ToolbarItem.from(primaryArray.getJSONObject(i)))
            }
            val groupsArray = data.optJSONArray("primaryGroups")
            val groups = ArrayList<ToolbarGroup>()
            if (groupsArray != null) {
                for (i in 0 until groupsArray.length()) {
                    val group = ToolbarGroup.from(groupsArray.getJSONObject(i))
                    if (group.controls.isNotEmpty()) {
                        groups.add(group)
                    }
                }
            } else if (primary.isNotEmpty()) {
                groups.add(ToolbarGroup(kind = "primary", controls = primary))
            }
            val danger = data.optJSONObject("danger")?.let(ToolbarItem::from)
            val trash = ToolbarItem.from(data.getJSONObject("trash"))
            val clipboard = data.optJSONObject("clipboard")?.let(ClipboardQueueState::from)
            return ToolbarState(
                selectionMode = data.getBoolean("selectionMode"),
                readonly = data.optBoolean("readonly", false),
                selectedPaths = paths,
                renameSelection = renameSelection,
                clipboard = clipboard,
                primaryGroups = groups,
                primary = primary,
                danger = danger,
                trash = trash,
            )
        }
    }
}

internal class ActionIconButton(
    context: Context,
    private val style: RowStyle,
    private val strokes: List<Path>,
    private val tintColor: Int,
    label: String,
    onPress: () -> Unit,
) : View(context) {
    private val paint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            strokeWidth = STROKE_WIDTH
            strokeJoin = Paint.Join.ROUND
            strokeCap = Paint.Cap.ROUND
            color = tintColor
        }
    private val bgPaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.FILL
            color = this@ActionIconButton.style.selected
        }
    private val focusPaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            strokeWidth = FOCUS_STROKE * this@ActionIconButton.style.density
            color = this@ActionIconButton.style.folderColor
        }
    private val rect = RectF()

    init {
        contentDescription = label
        tooltipText = label
        isClickable = true
        isFocusable = true
        setOnClickListener { onPress() }
    }

    fun setLabel(label: String) {
        contentDescription = label
        tooltipText = label
    }

    fun setActionEnabled(enabled: Boolean) {
        isEnabled = enabled
        isClickable = enabled
        alpha = if (enabled) 1f else DISABLED_ALPHA
    }

    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = BUTTON_CLASS
    }

    override fun onMeasure(
        widthMeasureSpec: Int,
        heightMeasureSpec: Int,
    ) {
        setMeasuredDimension(style.target, style.target)
    }

    override fun drawableStateChanged() {
        super.drawableStateChanged()
        invalidate()
    }

    override fun onDraw(canvas: Canvas) {
        val density = style.density
        val pad = BG_INSET_DP * density
        rect.set(pad, pad, width - pad, height - pad)
        if (isPressed || isSelected) {
            val radius = CORNER_DP * density
            canvas.drawRoundRect(rect, radius, radius, bgPaint)
        }
        if (isFocused && !isInTouchMode) {
            val radius = CORNER_DP * density
            canvas.drawRoundRect(rect, radius, radius, focusPaint)
        }
        val half = style.icon / HALF_DIVISOR
        canvas.save()
        canvas.translate(width / HALF_DIVISOR, height / HALF_DIVISOR)
        canvas.scale(density, density)
        canvas.translate(-half, -half)
        paint.color = tintColor
        for (path in strokes) {
            canvas.drawPath(path, paint)
        }
        canvas.restore()
    }

    private companion object {
        const val BUTTON_CLASS = "android.widget.Button"
        const val STROKE_WIDTH = 2f
        const val FOCUS_STROKE = 2f
        const val HALF_DIVISOR = 2f
        const val BG_INSET_DP = 4f
        const val CORNER_DP = 10f
        const val DISABLED_ALPHA = 0.35f
    }
}

internal class TabsIconButton(
    context: Context,
    private val style: RowStyle,
    private val strokes: List<Path>,
    onPress: () -> Unit,
) : View(context) {
    private val iconPaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            strokeWidth = STROKE_WIDTH
            strokeJoin = Paint.Join.ROUND
            strokeCap = Paint.Cap.ROUND
            color = this@TabsIconButton.style.action
        }
    private val countPaint =
        TextPaint(Paint.ANTI_ALIAS_FLAG).apply {
            typeface = Typeface.DEFAULT_BOLD
            textAlign = Paint.Align.CENTER
            color = this@TabsIconButton.style.action
        }
    private val bgPaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.FILL
            color = this@TabsIconButton.style.selected
        }
    private val focusPaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            strokeWidth = FOCUS_STROKE * this@TabsIconButton.style.density
            color = this@TabsIconButton.style.folderColor
        }
    private val rect = RectF()
    private var badgeText = "1"

    init {
        isClickable = true
        isFocusable = true
        updateCount(1)
        setOnClickListener { onPress() }
    }

    fun updateCount(count: Int) {
        val safeCount = count.coerceAtLeast(0)
        badgeText = if (safeCount > MAX_BADGE_COUNT) MAX_BADGE_LABEL else safeCount.toString()
        val label = context.getString(R.string.tab_count, safeCount)
        contentDescription = label
        tooltipText = label
        invalidate()
    }

    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = BUTTON_CLASS
    }

    override fun onMeasure(
        widthMeasureSpec: Int,
        heightMeasureSpec: Int,
    ) {
        setMeasuredDimension(style.target, style.target)
    }

    override fun drawableStateChanged() {
        super.drawableStateChanged()
        invalidate()
    }

    override fun onDraw(canvas: Canvas) {
        val density = style.density
        val pad = BG_INSET_DP * density
        rect.set(pad, pad, width - pad, height - pad)
        if (isPressed || isSelected) {
            val radius = CORNER_DP * density
            canvas.drawRoundRect(rect, radius, radius, bgPaint)
        }
        if (isFocused && !isInTouchMode) {
            val radius = CORNER_DP * density
            canvas.drawRoundRect(rect, radius, radius, focusPaint)
        }
        val tint = if (isSelected) style.folderColor else style.action
        val half = style.icon / HALF_DIVISOR
        canvas.save()
        canvas.translate(width / HALF_DIVISOR, height / HALF_DIVISOR)
        canvas.scale(density, density)
        canvas.translate(-half, -half)
        iconPaint.color = tint
        for (path in strokes) {
            canvas.drawPath(path, iconPaint)
        }
        canvas.restore()

        val textSizeDp =
            if (badgeText.length > TWO_DIGIT_LIMIT) COMPACT_COUNT_DP else STANDARD_COUNT_DP
        countPaint.color = tint
        countPaint.textSize = textSizeDp * density
        val fm = countPaint.fontMetrics
        val boxCenterY = height / HALF_DIVISOR + FRAME_CENTER_OFFSET_Y_DP * density
        val baseline = boxCenterY - (fm.ascent + fm.descent) / HALF_DIVISOR
        canvas.drawText(badgeText, width / HALF_DIVISOR, baseline, countPaint)
    }

    private companion object {
        const val BUTTON_CLASS = "android.widget.Button"
        const val STROKE_WIDTH = 2f
        const val FOCUS_STROKE = 2f
        const val HALF_DIVISOR = 2f
        const val BG_INSET_DP = 4f
        const val CORNER_DP = 10f
        const val MAX_BADGE_COUNT = 99
        const val MAX_BADGE_LABEL = "99+"
        const val TWO_DIGIT_LIMIT = 2
        const val STANDARD_COUNT_DP = 10f
        const val COMPACT_COUNT_DP = 7.5f
        const val FRAME_CENTER_OFFSET_Y_DP = 2f
    }
}

internal class PcAccessStatusButton(
    context: Context,
    private val style: RowStyle,
    private val strokes: List<Path>,
    onPress: () -> Unit,
) : View(context) {
    private val iconPaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            strokeWidth = STROKE_WIDTH
            strokeJoin = Paint.Join.ROUND
            strokeCap = Paint.Cap.ROUND
            color = this@PcAccessStatusButton.style.muted
        }
    private val bgPaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.FILL
            color = this@PcAccessStatusButton.style.selected
        }
    private val focusPaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            strokeWidth = FOCUS_STROKE * this@PcAccessStatusButton.style.density
            color = this@PcAccessStatusButton.style.folderColor
        }
    private val badgeFillPaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.FILL
            color = this@PcAccessStatusButton.style.action
        }
    private val badgeHaloPaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.FILL
            color = this@PcAccessStatusButton.style.surface
        }
    private val badgeStrokePaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            strokeWidth = BADGE_RING_DP * this@PcAccessStatusButton.style.density
            color = this@PcAccessStatusButton.style.muted
        }
    private val rect = RectF()
    private var active = false
    private var insecureHttp = false

    init {
        isClickable = true
        isFocusable = true
        updateState(null)
        setOnClickListener { onPress() }
    }

    fun updateState(access: Access?) {
        active = access != null
        insecureHttp = access?.isHttp == true
        isSelected = active
        val description =
            if (access == null) {
                context.getString(R.string.pc_access_button_off)
            } else {
                context.getString(R.string.pc_access_button_on, access.label, access.sessions)
            }
        contentDescription = description
        tooltipText = description
        invalidate()
    }

    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = BUTTON_CLASS
    }

    override fun onMeasure(
        widthMeasureSpec: Int,
        heightMeasureSpec: Int,
    ) {
        setMeasuredDimension(style.target, style.target)
    }

    override fun drawableStateChanged() {
        super.drawableStateChanged()
        invalidate()
    }

    override fun onDraw(canvas: Canvas) {
        val density = style.density
        val pad = BG_INSET_DP * density
        rect.set(pad, pad, width - pad, height - pad)
        if (isPressed || active) {
            val radius = CORNER_DP * density
            canvas.drawRoundRect(rect, radius, radius, bgPaint)
        }
        if (isFocused && !isInTouchMode) {
            val radius = CORNER_DP * density
            canvas.drawRoundRect(rect, radius, radius, focusPaint)
        }
        val half = style.icon / HALF_DIVISOR
        canvas.save()
        canvas.translate(width / HALF_DIVISOR, height / HALF_DIVISOR)
        canvas.scale(density, density)
        canvas.translate(-half, -half)
        iconPaint.color =
            when {
                !active -> style.muted
                insecureHttp -> style.danger
                else -> style.action
            }
        for (path in strokes) {
            canvas.drawPath(path, iconPaint)
        }
        canvas.restore()
        drawStatusIndicator(canvas, density)
    }

    private fun drawStatusIndicator(
        canvas: Canvas,
        density: Float,
    ) {
        val cx = width - BADGE_OFFSET_DP * density
        val cy = BADGE_OFFSET_DP * density
        val radius = BADGE_RADIUS_DP * density
        if (active) {
            badgeHaloPaint.color = style.surface
            canvas.drawCircle(cx, cy, radius + BADGE_HALO_DP * density, badgeHaloPaint)
            badgeFillPaint.color = if (insecureHttp) style.danger else style.action
            canvas.drawCircle(cx, cy, radius, badgeFillPaint)
        } else {
            canvas.drawCircle(cx, cy, radius - BADGE_RING_INSET_DP * density, badgeStrokePaint)
        }
    }

    private companion object {
        const val BUTTON_CLASS = "android.widget.Button"
        const val STROKE_WIDTH = 2f
        const val FOCUS_STROKE = 2f
        const val HALF_DIVISOR = 2f
        const val BG_INSET_DP = 4f
        const val CORNER_DP = 10f
        const val BADGE_OFFSET_DP = 11f
        const val BADGE_RADIUS_DP = 3.5f
        const val BADGE_HALO_DP = 1.5f
        const val BADGE_RING_DP = 1.5f
        const val BADGE_RING_INSET_DP = 0.5f
    }
}

internal class RightToolbar(
    private val activity: Activity,
    private val onOpenPcAccessSettings: () -> Unit,
    private val onSelect: (String) -> Unit,
) {
    private val container = activity.findViewById<LinearLayout>(R.id.right_toolbar)
    private val divider = activity.findViewById<View>(R.id.toolbar_divider)
    private val topSlot = activity.findViewById<ViewGroup>(R.id.toolbar_top)
    private val topSeparator = activity.findViewById<View>(R.id.toolbar_top_separator)
    private val primaryScroll = activity.findViewById<ScrollView>(R.id.toolbar_scroll)
    private val primaryGroup = activity.findViewById<LinearLayout>(R.id.toolbar_primary)
    private val separator = activity.findViewById<View>(R.id.toolbar_separator)
    private val bottomGroup = activity.findViewById<LinearLayout>(R.id.toolbar_bottom)
    private var style: RowStyle? = null
    private var pcButton: PcAccessStatusButton? = null
    private var pcAllowed = false
    private var latestAccess: Access? = null
    private var lastState: ToolbarState? = null
    private var lastSignature: String? = null
    private val minRightPad = activity.resources.getDimensionPixelSize(R.dimen.edge_safe)

    init {
        container.setOnApplyWindowInsetsListener { view, insets ->
            val gestureRight = insets.getInsets(WindowInsets.Type.systemGestures()).right
            val safeEnd = maxOf(minRightPad, gestureRight)
            if (view.paddingEnd != safeEnd) {
                view.setPaddingRelative(view.paddingStart, view.paddingTop, safeEnd, view.paddingBottom)
            }
            insets
        }
    }

    fun applyStyle(rowStyle: RowStyle) {
        style = rowStyle
        lastSignature = null
        val button =
            PcAccessStatusButton(
                context = activity,
                style = rowStyle,
                strokes = rowStyle.actionIcons["pc_access"].orEmpty(),
                onPress = onOpenPcAccessSettings,
            )
        pcButton = button
        topSlot.removeAllViews()
        topSlot.addView(button)
        button.updateState(latestAccess)
        updateVisibility()
    }

    fun renderPcAccess(
        allowed: Boolean,
        access: Access?,
    ) {
        pcAllowed = allowed
        latestAccess = access
        pcButton?.updateState(access)
        updateVisibility()
    }

    fun hide() {
        lastState = null
        lastSignature = null
        primaryGroup.removeAllViews()
        bottomGroup.removeAllViews()
        updateVisibility()
    }

    fun render(state: ToolbarState?) {
        lastState = state
        val currentStyle = style
        if (state == null || currentStyle == null) {
            lastSignature = null
            primaryGroup.removeAllViews()
            bottomGroup.removeAllViews()
            updateVisibility()
            return
        }
        updateVisibility()
        val bottomItem = state.danger ?: state.trash
        val signature = buildSignature(state, bottomItem)
        if (signature == lastSignature) return
        lastSignature = signature

        primaryGroup.removeAllViews()
        for ((groupIndex, group) in state.primaryGroups.withIndex()) {
            if (groupIndex > 0) {
                primaryGroup.addView(makeGroupDivider(currentStyle))
            }
            for ((itemIndex, item) in group.controls.withIndex()) {
                val isLastInGroup = itemIndex == group.controls.lastIndex
                primaryGroup.addView(
                    makeButton(
                        rowStyle = currentStyle,
                        item = item,
                        tint = currentStyle.action,
                        bottomGapDp = if (isLastInGroup) 0f else IN_GROUP_GAP_DP,
                    ),
                )
            }
        }
        primaryScroll.scrollTo(0, 0)
        bottomGroup.removeAllViews()
        val bottomTint = if (bottomItem.destructive) currentStyle.danger else currentStyle.muted
        separator.show(true)
        bottomGroup.addView(makeButton(currentStyle, bottomItem, bottomTint, bottomGapDp = 0f))
    }

    private fun updateVisibility() {
        val hasStyle = style != null
        val showPc = hasStyle && pcAllowed
        val showFolderActions = hasStyle && lastState != null
        val visible = showPc || showFolderActions
        container.show(visible)
        divider.show(visible)
        topSlot.show(showPc)
        topSeparator.show(showPc && showFolderActions)
        separator.show(showFolderActions)
    }

    private fun buildSignature(
        state: ToolbarState,
        bottomItem: ToolbarItem,
    ): String {
        val builder = StringBuilder()
        builder.append(state.selectionMode)
        for (group in state.primaryGroups) {
            builder.append('#')
            builder.append(group.kind)
            for (item in group.controls) {
                builder.append('|')
                builder.append(item.id)
                builder.append(':')
                builder.append(item.icon)
            }
        }
        builder.append("||")
        builder.append(bottomItem.id)
        builder.append(':')
        builder.append(bottomItem.destructive)
        return builder.toString()
    }

    private fun makeGroupDivider(rowStyle: RowStyle): View {
        val widthPx = (GROUP_DIVIDER_WIDTH_DP * rowStyle.density).roundToInt().coerceAtLeast(1)
        val heightPx = (GROUP_DIVIDER_HEIGHT_DP * rowStyle.density).roundToInt().coerceAtLeast(1)
        val marginPx = (GROUP_DIVIDER_MARGIN_DP * rowStyle.density).roundToInt()
        return View(activity).apply {
            setBackgroundColor(rowStyle.divider)
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
            layoutParams =
                LinearLayout.LayoutParams(widthPx, heightPx).apply {
                    topMargin = marginPx
                    bottomMargin = marginPx
                }
        }
    }

    private fun makeButton(
        rowStyle: RowStyle,
        item: ToolbarItem,
        tint: Int,
        bottomGapDp: Float,
    ): View {
        val strokes = rowStyle.actionIcons[item.icon].orEmpty()
        val gapPx = (bottomGapDp * rowStyle.density).roundToInt()
        return ActionIconButton(activity, rowStyle, strokes, tint, item.label) {
            onSelect(item.id)
        }.apply {
            layoutParams =
                LinearLayout.LayoutParams(rowStyle.target, rowStyle.target).apply {
                    bottomMargin = gapPx
                }
        }
    }

    private companion object {
        const val IN_GROUP_GAP_DP = 2f
        const val GROUP_DIVIDER_WIDTH_DP = 20f
        const val GROUP_DIVIDER_HEIGHT_DP = 1f
        const val GROUP_DIVIDER_MARGIN_DP = 6f
    }
}
