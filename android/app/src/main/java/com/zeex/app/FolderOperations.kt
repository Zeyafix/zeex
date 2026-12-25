package com.zeex.app

import android.app.Activity
import android.app.AlertDialog
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.graphics.RectF
import android.text.InputType
import android.view.LayoutInflater
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.BaseAdapter
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ListView
import android.widget.TextView
import android.widget.Toast
import org.json.JSONArray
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

internal data class ToolbarState(
    val selectionMode: Boolean,
    val selectedPaths: List<String>,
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
            val primaryArray = data.getJSONArray("primary")
            val primary = ArrayList<ToolbarItem>(primaryArray.length())
            for (i in 0 until primaryArray.length()) {
                primary.add(ToolbarItem.from(primaryArray.getJSONObject(i)))
            }
            val danger = data.optJSONObject("danger")?.let(ToolbarItem::from)
            val trash = ToolbarItem.from(data.getJSONObject("trash"))
            return ToolbarState(
                selectionMode = data.getBoolean("selectionMode"),
                selectedPaths = paths,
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

    fun setActionEnabled(enabled: Boolean) {
        isEnabled = enabled
        isClickable = enabled
        alpha = if (enabled) 1f else DISABLED_ALPHA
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
        const val STROKE_WIDTH = 2f
        const val FOCUS_STROKE = 2f
        const val HALF_DIVISOR = 2f
        const val BG_INSET_DP = 4f
        const val CORNER_DP = 10f
        const val DISABLED_ALPHA = 0.35f
    }
}

internal class PcAccessToggleButton(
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
            color = this@PcAccessToggleButton.style.muted
        }
    private val bgPaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.FILL
            color = this@PcAccessToggleButton.style.selected
        }
    private val focusPaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            strokeWidth = FOCUS_STROKE * this@PcAccessToggleButton.style.density
            color = this@PcAccessToggleButton.style.folderColor
        }
    private val badgeFillPaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.FILL
            color = this@PcAccessToggleButton.style.action
        }
    private val badgeHaloPaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.FILL
            color = this@PcAccessToggleButton.style.surface
        }
    private val badgeStrokePaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            strokeWidth = BADGE_RING_DP * this@PcAccessToggleButton.style.density
            color = this@PcAccessToggleButton.style.muted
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
                context.getString(R.string.pc_access_toggle_off)
            } else {
                context.getString(R.string.pc_access_toggle_on, access.label, access.sessions)
            }
        contentDescription = description
        tooltipText = description
        invalidate()
    }

    @Suppress("DEPRECATION")
    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = ACCESSIBILITY_CLASS
        info.isCheckable = true
        info.isChecked = active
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
        const val ACCESSIBILITY_CLASS = "android.widget.Switch"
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
    private val onTogglePcAccess: () -> Unit,
    private val onSelect: (String) -> Unit,
) {
    private val container = activity.findViewById<LinearLayout>(R.id.right_toolbar)
    private val divider = activity.findViewById<View>(R.id.toolbar_divider)
    private val topSlot = activity.findViewById<ViewGroup>(R.id.toolbar_top)
    private val topSeparator = activity.findViewById<View>(R.id.toolbar_top_separator)
    private val primaryGroup = activity.findViewById<LinearLayout>(R.id.toolbar_primary)
    private val separator = activity.findViewById<View>(R.id.toolbar_separator)
    private val bottomGroup = activity.findViewById<LinearLayout>(R.id.toolbar_bottom)
    private var style: RowStyle? = null
    private var pcToggle: PcAccessToggleButton? = null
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
        val toggle =
            PcAccessToggleButton(
                context = activity,
                style = rowStyle,
                strokes = rowStyle.actionIcons["pc_access"].orEmpty(),
                onPress = onTogglePcAccess,
            )
        pcToggle = toggle
        topSlot.removeAllViews()
        topSlot.addView(toggle)
        toggle.updateState(latestAccess)
        updateVisibility()
    }

    fun renderPcAccess(
        allowed: Boolean,
        access: Access?,
    ) {
        pcAllowed = allowed
        latestAccess = access
        pcToggle?.updateState(access)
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
        for (item in state.primary) {
            primaryGroup.addView(makeButton(currentStyle, item, currentStyle.action))
        }
        bottomGroup.removeAllViews()
        val bottomTint = if (bottomItem.destructive) currentStyle.danger else currentStyle.muted
        separator.show(true)
        bottomGroup.addView(makeButton(currentStyle, bottomItem, bottomTint))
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
        for (item in state.primary) {
            builder.append('|')
            builder.append(item.id)
            builder.append(':')
            builder.append(item.icon)
        }
        builder.append("||")
        builder.append(bottomItem.id)
        builder.append(':')
        builder.append(bottomItem.destructive)
        return builder.toString()
    }

    private fun makeButton(
        rowStyle: RowStyle,
        item: ToolbarItem,
        tint: Int,
    ): View {
        val strokes = rowStyle.actionIcons[item.icon].orEmpty()
        val gapPx = (BUTTON_GAP_DP * rowStyle.density).roundToInt()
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
        const val BUTTON_GAP_DP = 4f
    }
}

private data class TrashItemRow(
    val id: String,
    val name: String,
    val subtitle: String,
) {
    companion object {
        fun from(data: JSONObject): TrashItemRow =
            TrashItemRow(
                id = data.getString("id"),
                name = data.getString("name"),
                subtitle = data.getString("subtitle"),
            )
    }
}

private class TrashAdapter(
    private val onRestore: (TrashItemRow) -> Unit,
    private val onDelete: (TrashItemRow) -> Unit,
) : BaseAdapter() {
    private var items: List<TrashItemRow> = emptyList()

    fun update(next: List<TrashItemRow>) {
        items = next
        notifyDataSetChanged()
    }

    override fun getCount(): Int = items.size

    override fun getItem(position: Int): TrashItemRow = items[position]

    override fun getItemId(position: Int): Long = position.toLong()

    override fun getView(
        position: Int,
        convertView: View?,
        parent: ViewGroup,
    ): View {
        val context = parent.context
        val view = convertView ?: LayoutInflater.from(context).inflate(R.layout.trash_item, parent, false)
        val item = getItem(position)
        view.findViewById<TextView>(R.id.trash_item_name).text = item.name
        view.findViewById<TextView>(R.id.trash_item_subtitle).text = item.subtitle
        view.findViewById<Button>(R.id.trash_item_restore).apply {
            contentDescription = context.getString(R.string.restore_item, item.name)
            setOnClickListener { onRestore(item) }
        }
        view.findViewById<Button>(R.id.trash_item_delete).apply {
            contentDescription = context.getString(R.string.delete_permanently_item, item.name)
            setOnClickListener { onDelete(item) }
        }
        return view
    }
}

private fun showCommandError(
    activity: Activity,
    response: JSONObject?,
): Boolean {
    val message =
        when {
            response == null -> activity.getString(R.string.action_failed)
            !response.has("error") -> null
            else ->
                when (response.optJSONObject("error")?.optString("code", "")) {
                    "already_exists" -> activity.getString(R.string.already_exists)
                    "invalid_path" -> activity.getString(R.string.invalid_name)
                    "read_only_path" ->
                        response
                            .optString("message", "")
                            .ifEmpty { activity.getString(R.string.read_only_action_blocked) }
                    else ->
                        response
                            .optString("message", "")
                            .ifEmpty { activity.getString(R.string.action_failed) }
                }
        }
    if (message != null) {
        Toast.makeText(activity, message, Toast.LENGTH_SHORT).show()
    }
    return message != null
}

private fun joinChildPath(
    parentDir: String,
    name: String,
): String = if (parentDir.isEmpty()) name else "$parentDir/$name"

private fun extractOverwrittenTrashIds(entries: JSONArray?): List<String> {
    if (entries == null) return emptyList()
    val ids = ArrayList<String>()
    for (i in 0 until entries.length()) {
        val entry = entries.getJSONObject(i)
        if (!entry.isNull("overwrittenTrashItemId")) {
            val id = entry.optString("overwrittenTrashItemId", "")
            if (id.isNotEmpty()) ids.add(id)
        }
    }
    return ids
}

private class OperationDialogs(
    private val activity: Activity,
) {
    private var active: AlertDialog? = null

    fun dismiss() {
        active?.dismiss()
        active = null
    }

    fun showNamePrompt(
        titleRes: Int,
        hintRes: Int,
        initial: String,
        confirmRes: Int,
        onConfirm: (String) -> Unit,
    ) {
        dismiss()
        val pad = activity.resources.getDimensionPixelSize(R.dimen.gutter)
        val input =
            EditText(activity).apply {
                inputType = InputType.TYPE_CLASS_TEXT
                setHint(hintRes)
                setText(initial)
                setSelection(initial.length)
                isSingleLine = true
            }
        val wrapper =
            LinearLayout(activity).apply {
                orientation = LinearLayout.VERTICAL
                setPadding(pad, pad / 2, pad, 0)
                addView(input)
            }
        active =
            AlertDialog
                .Builder(activity)
                .setTitle(titleRes)
                .setView(wrapper)
                .setPositiveButton(confirmRes) { _, _ ->
                    val name = input.text.toString().trim()
                    if (name.isEmpty() || name.contains('/') || name.contains('\\')) {
                        Toast.makeText(activity, R.string.invalid_name, Toast.LENGTH_SHORT).show()
                    } else {
                        onConfirm(name)
                    }
                }.setNegativeButton(R.string.cancel_action, null)
                .show()
    }

    fun showConfirm(
        titleRes: Int,
        message: String,
        confirmRes: Int,
        onConfirm: () -> Unit,
    ) {
        dismiss()
        active =
            AlertDialog
                .Builder(activity)
                .setTitle(titleRes)
                .setMessage(message)
                .setPositiveButton(confirmRes) { _, _ -> onConfirm() }
                .setNegativeButton(R.string.cancel_action, null)
                .show()
    }

    fun showConflict(
        event: JSONObject,
        onResolve: (String, String, Boolean) -> Unit,
        onCancel: (String) -> Unit,
    ) {
        dismiss()
        val conflictId = event.getString("conflictId")
        val prompt = event.getJSONObject("prompt")
        val destName = prompt.getString("destinationRelativePath").substringAfterLast('/')
        val suggested = prompt.getString("suggestedRenameRelativePath").substringAfterLast('/')
        val pad = activity.resources.getDimensionPixelSize(R.dimen.gutter)
        val body =
            TextView(activity).apply {
                text = activity.getString(R.string.conflict_body, destName, suggested)
                setTextColor(activity.getColor(R.color.ink))
            }
        val applyAll =
            CheckBox(activity).apply {
                setText(R.string.apply_to_all)
                setTextColor(activity.getColor(R.color.ink))
                minHeight = activity.resources.getDimensionPixelSize(R.dimen.target)
            }
        val root =
            LinearLayout(activity).apply {
                orientation = LinearLayout.VERTICAL
                setPadding(pad, pad, pad, pad / 2)
                addView(body)
                addView(applyAll)
            }
        var decided = false
        val choose: (String) -> Unit = { policy ->
            decided = true
            onResolve(conflictId, policy, applyAll.isChecked)
        }
        val dialog =
            AlertDialog
                .Builder(activity)
                .setTitle(R.string.name_conflict_title)
                .setView(root)
                .setPositiveButton(R.string.overwrite_action) { _, _ -> choose("overwrite") }
                .setNeutralButton(R.string.rename_conflict_action) { _, _ -> choose("rename") }
                .setNegativeButton(R.string.skip_action) { _, _ -> choose("skip") }
                .setOnDismissListener { if (!decided) onCancel(conflictId) }
                .create()
        active = dialog
        dialog.show()
    }
}

private class TrashPanel(
    private val activity: Activity,
    private val dialogs: OperationDialogs,
    private val onTransfer: (JSONObject, Boolean) -> Unit,
    private val onClearUndo: () -> Unit,
    private val onOpenStateChanged: (Boolean) -> Unit,
) {
    private val folderContent = activity.findViewById<View>(R.id.folder_content)
    private val panel = activity.findViewById<View>(R.id.trash_panel)
    private val backSlot = activity.findViewById<FrameLayout>(R.id.trash_back_slot)
    private val list = activity.findViewById<ListView>(R.id.trash_list)
    private val emptyView = activity.findViewById<View>(R.id.trash_empty_view)
    private val emptyButton = activity.findViewById<Button>(R.id.trash_empty_action)
    private val adapter = TrashAdapter(::restoreItem, ::confirmDeletePermanent)

    val isOpen: Boolean
        get() = panel.visibility == View.VISIBLE

    init {
        list.adapter = adapter
        emptyButton.setOnClickListener { confirmEmpty() }
    }

    fun applyStyle(style: RowStyle) {
        backSlot.removeAllViews()
        backSlot.addView(
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["arrow_left"].orEmpty(),
                tintColor = style.ink,
                label = activity.getString(R.string.trash_back),
                onPress = { close() },
            ),
        )
    }

    fun open() {
        panel.show(true)
        folderContent.visibility = View.INVISIBLE
        onOpenStateChanged(true)
        refresh()
    }

    fun close(): Boolean {
        if (!isOpen) return false
        panel.show(false)
        folderContent.visibility = View.VISIBLE
        onOpenStateChanged(false)
        return true
    }

    fun refresh() {
        activity.phone.submitRaw(request("trash")) { response ->
            if (!isOpen || showCommandError(activity, response)) return@submitRaw
            val array = response?.optJSONArray("items") ?: JSONArray()
            val items = ArrayList<TrashItemRow>(array.length())
            for (i in 0 until array.length()) {
                items.add(TrashItemRow.from(array.getJSONObject(i)))
            }
            adapter.update(items)
            emptyView.show(items.isEmpty())
            emptyButton.isEnabled = items.isNotEmpty()
            emptyButton.alpha = if (items.isEmpty()) DISABLED_ALPHA else 1f
        }
    }

    private fun restoreItem(item: TrashItemRow) {
        val payload =
            command("restore_from_trash") {
                put("itemIds", JSONArray().put(item.id))
                put("conflictResolution", JSONObject.NULL)
            }
        onTransfer(payload, true)
    }

    private fun confirmDeletePermanent(item: TrashItemRow) {
        dialogs.showConfirm(
            titleRes = R.string.delete_permanently,
            message = activity.getString(R.string.delete_permanent_confirm, item.name),
            confirmRes = R.string.delete_permanently,
        ) {
            val payload = command("delete_trash_item_permanently") { put("itemId", item.id) }
            activity.phone.submitRaw(payload) { response ->
                if (!showCommandError(activity, response)) refresh()
            }
        }
    }

    private fun confirmEmpty() {
        dialogs.showConfirm(
            titleRes = R.string.empty_trash,
            message = activity.getString(R.string.empty_trash_confirm),
            confirmRes = R.string.empty_trash,
        ) {
            activity.phone.submitRaw(command("empty_trash")) { response ->
                if (!showCommandError(activity, response)) {
                    onClearUndo()
                    Toast.makeText(activity, R.string.trash_emptied, Toast.LENGTH_SHORT).show()
                    refresh()
                }
            }
        }
    }

    private companion object {
        const val DISABLED_ALPHA = 0.4f
    }
}

private class UndoStrip(
    private val activity: Activity,
    private val onRestore: (JSONObject) -> Unit,
) {
    private val banner = activity.findViewById<View>(R.id.undo_banner)
    private val text = activity.findViewById<TextView>(R.id.undo_text)
    private val dismissSlot = activity.findViewById<FrameLayout>(R.id.undo_dismiss_slot)
    private var itemIds: List<String> = emptyList()

    init {
        activity.findViewById<Button>(R.id.undo_button).setOnClickListener { trigger() }
    }

    fun applyStyle(style: RowStyle) {
        dismissSlot.removeAllViews()
        dismissSlot.addView(
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["clear"].orEmpty(),
                tintColor = style.ink,
                label = activity.getString(R.string.dismiss_action),
                onPress = ::clear,
            ),
        )
    }

    fun show(
        ids: List<String>,
        message: String,
    ) {
        itemIds = ids
        text.text = message
        banner.show(true)
    }

    fun clear() {
        itemIds = emptyList()
        banner.show(false)
    }

    private fun trigger() {
        val ids = itemIds
        if (ids.isEmpty()) return
        clear()
        val array = JSONArray()
        for (id in ids) array.put(id)
        onRestore(
            command("restore_from_trash") {
                put("itemIds", array)
                put("conflictResolution", JSONObject.NULL)
            },
        )
    }
}

internal class FolderOperations(
    private val activity: Activity,
    private val onRefreshFolder: () -> Unit,
    private val onOpenFile: (String, String) -> Unit,
    onOpenStateChanged: (Boolean) -> Unit,
) {
    private val dialogs = OperationDialogs(activity)
    private val undo = UndoStrip(activity) { payload -> executeTransfer(payload, fromTrash = false) }
    private val trash =
        TrashPanel(
            activity = activity,
            dialogs = dialogs,
            onTransfer = ::executeTransfer,
            onClearUndo = undo::clear,
            onOpenStateChanged = { opened ->
                onOpenStateChanged(opened)
                if (!opened) onRefreshFolder()
            },
        )

    val isTrashOpen: Boolean
        get() = trash.isOpen

    fun applyStyle(style: RowStyle) {
        trash.applyStyle(style)
        undo.applyStyle(style)
    }

    fun dismissDialogs() = dialogs.dismiss()

    fun closeTrash(): Boolean = trash.close()

    fun dispatch(
        actionId: String,
        currentDir: String,
        selectedPaths: List<String>,
        onNavigate: (JSONObject) -> Unit,
    ) {
        if (dispatchSelection(actionId, selectedPaths, onNavigate)) return
        when (actionId) {
            "create_file" -> promptCreate(currentDir, isDirectory = false)
            "create_folder" -> promptCreate(currentDir, isDirectory = true)
            "paste" ->
                executeTransfer(
                    command("paste_clipboard") {
                        put("destinationDir", currentDir)
                        put("conflictResolution", JSONObject.NULL)
                    },
                    fromTrash = false,
                )
            "cancel_clipboard" -> clearClipboard()
            "open_trash" -> trash.open()
        }
    }

    private fun dispatchSelection(
        actionId: String,
        selectedPaths: List<String>,
        onNavigate: (JSONObject) -> Unit,
    ): Boolean =
        when (actionId) {
            "copy" -> copyOrCut(isCut = false, count = selectedPaths.size)
            "cut" -> copyOrCut(isCut = true, count = selectedPaths.size)
            "rename" -> selectedPaths.firstOrNull()?.let(::promptRename)
            "delete" -> moveToTrash(selectedPaths)
            "select_all" -> onNavigate(JSONObject().put("type", "select_all"))
            "clear_selection" -> onNavigate(JSONObject().put("type", "clear_selection"))
            "edit_text", "view_text" -> selectedPaths.firstOrNull()?.let { onOpenFile(it, "text") }
            "edit_image" -> selectedPaths.firstOrNull()?.let { onOpenFile(it, "image") }
            else -> null
        } != null

    private fun promptCreate(
        parentDir: String,
        isDirectory: Boolean,
    ) {
        val titleRes = if (isDirectory) R.string.create_folder_title else R.string.create_file_title
        val hintRes = if (isDirectory) R.string.folder_name_hint else R.string.file_name_hint
        val cmdType = if (isDirectory) "create_directory" else "create_file"
        dialogs.showNamePrompt(titleRes, hintRes, "", R.string.create_action) { name ->
            val payload = command(cmdType) { put("path", joinChildPath(parentDir, name)) }
            activity.phone.submitRaw(payload) { response ->
                if (!showCommandError(activity, response)) onRefreshFolder()
            }
        }
    }

    private fun promptRename(fromPath: String) {
        val currentName = fromPath.substringAfterLast('/')
        val parentDir = fromPath.substringBeforeLast('/', "")
        dialogs.showNamePrompt(R.string.rename_title, R.string.new_name_hint, currentName, R.string.rename_action) {
            if (it != currentName) {
                val payload =
                    command("rename_entry") {
                        put("fromPath", fromPath)
                        put("toPath", joinChildPath(parentDir, it))
                    }
                activity.phone.submitRaw(payload) { response ->
                    if (!showCommandError(activity, response)) onRefreshFolder()
                }
            }
        }
    }

    private fun copyOrCut(
        isCut: Boolean,
        count: Int,
    ) {
        val actionType = if (isCut) "cut_selected" else "copy_selected"
        val payload = command("session") { put("action", JSONObject().put("type", actionType)) }
        activity.phone.submitRaw(payload) { response ->
            if (!showCommandError(activity, response)) {
                val msgRes = if (isCut) R.string.clipboard_cut else R.string.clipboard_copied
                Toast.makeText(activity, activity.getString(msgRes, count), Toast.LENGTH_SHORT).show()
                onRefreshFolder()
            }
        }
    }

    private fun clearClipboard() {
        activity.phone.submitRaw(command("clear_clipboard")) { response ->
            if (!showCommandError(activity, response)) {
                Toast.makeText(activity, R.string.clipboard_cleared, Toast.LENGTH_SHORT).show()
                onRefreshFolder()
            }
        }
    }

    private fun moveToTrash(paths: List<String>) {
        if (paths.isEmpty()) return
        val array = JSONArray()
        for (path in paths) array.put(path)
        activity.phone.submitRaw(command("move_to_trash") { put("paths", array) }) { response ->
            if (!showCommandError(activity, response)) {
                val items = response?.optJSONArray("items")
                if (items != null && items.length() > 0) {
                    val ids = ArrayList<String>(items.length())
                    for (i in 0 until items.length()) ids.add(items.getJSONObject(i).getString("id"))
                    val firstName = items.getJSONObject(0).getString("originalName")
                    val label =
                        if (items.length() == 1) {
                            activity.getString(R.string.moved_to_trash_one, firstName)
                        } else {
                            activity.getString(R.string.moved_to_trash_many, items.length())
                        }
                    undo.show(ids, label)
                }
                onRefreshFolder()
            }
        }
    }

    private fun executeTransfer(
        payload: JSONObject,
        fromTrash: Boolean,
    ) {
        activity.phone.submitRaw(payload) { response ->
            if (showCommandError(activity, response)) return@submitRaw
            val result = response ?: return@submitRaw
            when (result.optString("type")) {
                "conflict_required" ->
                    dialogs.showConflict(
                        event = result,
                        onResolve = { conflictId, policy, applyAll ->
                            val resolution = JSONObject().put("policy", policy).put("applyToAll", applyAll)
                            executeTransfer(
                                command("resolve_conflict") {
                                    put("conflictId", conflictId)
                                    put("resolution", resolution)
                                },
                                fromTrash,
                            )
                        },
                        onCancel = { conflictId ->
                            activity.phone.submitRaw(command("cancel_conflict") { put("conflictId", conflictId) }) {
                                if (fromTrash) trash.refresh() else onRefreshFolder()
                            }
                        },
                    )
                "transfer_completed" -> {
                    val overwritten = extractOverwrittenTrashIds(result.optJSONArray("entries"))
                    if (overwritten.isNotEmpty()) {
                        undo.show(overwritten, activity.getString(R.string.overwritten_undo, overwritten.size))
                    }
                    onRefreshFolder()
                }
                "trash_restored" -> {
                    Toast.makeText(activity, R.string.restored_items, Toast.LENGTH_SHORT).show()
                    if (fromTrash) trash.refresh() else onRefreshFolder()
                }
                else -> if (fromTrash) trash.refresh() else onRefreshFolder()
            }
        }
    }
}
