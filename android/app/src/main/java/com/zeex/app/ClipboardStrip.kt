package com.zeex.app

import android.app.Activity
import android.view.LayoutInflater
import android.view.View
import android.view.ViewGroup
import android.widget.BaseAdapter
import android.widget.Button
import android.widget.FrameLayout
import android.widget.ListView
import android.widget.TextView
import org.json.JSONObject

internal data class ClipboardItemRow(
    val path: String,
    val name: String,
    val sourceDir: String,
    val locationLabel: String,
) {
    companion object {
        fun from(data: JSONObject): ClipboardItemRow =
            ClipboardItemRow(
                path = data.getString("path"),
                name = data.getString("name"),
                sourceDir = data.optString("sourceDir", ""),
                locationLabel = data.optString("locationLabel", ""),
            )
    }
}

internal data class ClipboardQueueState(
    val mode: String,
    val volumeLabel: String,
    val count: Int,
    val summary: String,
    val accessibleSummary: String,
    val entries: List<ClipboardItemRow>,
) {
    val isCut: Boolean
        get() = mode == "cut"

    companion object {
        fun from(data: JSONObject): ClipboardQueueState {
            val array = data.getJSONArray("entries")
            val entries = ArrayList<ClipboardItemRow>(array.length())
            for (i in 0 until array.length()) {
                entries.add(ClipboardItemRow.from(array.getJSONObject(i)))
            }
            return ClipboardQueueState(
                mode = data.getString("mode"),
                volumeLabel = data.optString("volumeLabel", ""),
                count = data.getInt("count"),
                summary = data.getString("summary"),
                accessibleSummary = data.optString("accessibleSummary", data.getString("summary")),
                entries = entries,
            )
        }
    }
}

private class ClipboardQueueAdapter(
    private val onRemove: (ClipboardItemRow) -> Unit,
) : BaseAdapter() {
    private var items: List<ClipboardItemRow> = emptyList()

    fun update(next: List<ClipboardItemRow>) {
        items = next
        notifyDataSetChanged()
    }

    override fun getCount(): Int = items.size

    override fun getItem(position: Int): ClipboardItemRow = items[position]

    override fun getItemId(position: Int): Long = position.toLong()

    override fun getView(
        position: Int,
        convertView: View?,
        parent: ViewGroup,
    ): View {
        val context = parent.context
        val view =
            convertView ?: LayoutInflater.from(context).inflate(R.layout.clipboard_item, parent, false)
        val item = getItem(position)
        view.findViewById<TextView>(R.id.clipboard_item_name).text = item.name
        view.findViewById<TextView>(R.id.clipboard_item_location).text = item.locationLabel
        view.findViewById<Button>(R.id.clipboard_item_remove).apply {
            contentDescription = context.getString(R.string.clipboard_remove_item, item.name)
            tooltipText = contentDescription
            setOnClickListener { onRemove(item) }
        }
        return view
    }
}

internal class ClipboardController(
    private val activity: Activity,
    private val onPasteHere: () -> Unit,
    onRemoveItem: (String) -> Unit,
    private val onClear: () -> Unit,
    private val onOpenStateChanged: (Boolean) -> Unit,
) {
    private val folderContent = activity.findViewById<View>(R.id.folder_content)
    private val stripDivider = activity.findViewById<View>(R.id.clipboard_banner_divider)
    private val strip = activity.findViewById<View>(R.id.clipboard_banner)
    private val modeIconSlot = activity.findViewById<FrameLayout>(R.id.clipboard_mode_icon_slot)
    private val summaryText = activity.findViewById<TextView>(R.id.clipboard_summary)
    private val pasteSlot = activity.findViewById<FrameLayout>(R.id.clipboard_paste_slot)
    private val clearSlot = activity.findViewById<FrameLayout>(R.id.clipboard_clear_slot)

    private val panel = activity.findViewById<View>(R.id.clipboard_panel)
    private val backSlot = activity.findViewById<FrameLayout>(R.id.clipboard_back_slot)
    private val panelTitle = activity.findViewById<TextView>(R.id.clipboard_panel_title)
    private val panelPasteButton = activity.findViewById<Button>(R.id.clipboard_panel_paste)
    private val panelClearButton = activity.findViewById<Button>(R.id.clipboard_panel_clear)
    private val panelList = activity.findViewById<ListView>(R.id.clipboard_list)
    private val adapter = ClipboardQueueAdapter { item -> onRemoveItem(item.path) }

    private var style: RowStyle? = null
    private var currentState: ClipboardQueueState? = null
    private var currentReadOnly = false
    private var renderedMode: String? = null

    val isOpen: Boolean
        get() = panel.visibility == View.VISIBLE

    init {
        panelList.adapter = adapter
        summaryText.setOnClickListener { open() }
        panelPasteButton.setOnClickListener {
            close()
            onPasteHere()
        }
        panelClearButton.setOnClickListener {
            close()
            onClear()
        }
    }

    fun applyStyle(rowStyle: RowStyle) {
        style = rowStyle
        renderedMode = null
        backSlot.removeAllViews()
        backSlot.addView(
            ActionIconButton(
                context = activity,
                style = rowStyle,
                strokes = rowStyle.actionIcons["arrow_left"].orEmpty(),
                tintColor = rowStyle.ink,
                label = activity.getString(R.string.clipboard_back),
                onPress = { close() },
            ),
        )
        pasteSlot.removeAllViews()
        pasteSlot.addView(
            ActionIconButton(
                context = activity,
                style = rowStyle,
                strokes = rowStyle.actionIcons["clipboard_paste"].orEmpty(),
                tintColor = rowStyle.action,
                label = activity.getString(R.string.clipboard_paste_here),
                onPress = onPasteHere,
            ),
        )
        clearSlot.removeAllViews()
        clearSlot.addView(
            ActionIconButton(
                context = activity,
                style = rowStyle,
                strokes = rowStyle.actionIcons["clipboard_x"].orEmpty(),
                tintColor = rowStyle.muted,
                label = activity.getString(R.string.clipboard_clear_action),
                onPress = onClear,
            ),
        )
        syncModeIcon(currentState)
    }

    fun render(
        state: ClipboardQueueState?,
        readonly: Boolean,
    ) {
        currentState = state
        currentReadOnly = readonly
        if (state == null || state.entries.isEmpty()) {
            strip.show(false)
            stripDivider.show(false)
            adapter.update(emptyList())
            if (isOpen) close()
            return
        }
        stripDivider.show(true)
        strip.show(true)
        syncModeIcon(state)
        summaryText.text =
            if (readonly) {
                activity.getString(R.string.clipboard_readonly_suffix, state.summary)
            } else {
                state.summary
            }
        summaryText.contentDescription = state.accessibleSummary
        pasteSlot.show(!readonly)
        panelPasteButton.show(!readonly)
        panelTitle.text = formatPanelTitle(state)
        adapter.update(state.entries)
    }

    fun open() {
        val state = currentState
        if (state == null || state.entries.isEmpty()) return
        panelTitle.text = formatPanelTitle(state)
        panelPasteButton.show(!currentReadOnly)
        adapter.update(state.entries)
        panel.show(true)
        folderContent.visibility = View.INVISIBLE
        onOpenStateChanged(true)
    }

    fun close(): Boolean {
        if (!isOpen) return false
        panel.show(false)
        folderContent.visibility = View.VISIBLE
        onOpenStateChanged(false)
        return true
    }

    private fun syncModeIcon(state: ClipboardQueueState?) {
        val rowStyle = style
        if (rowStyle != null && state != null && renderedMode != state.mode) {
            renderedMode = state.mode
            val iconKey = if (state.isCut) "scissors" else "copy"
            val tint = if (state.isCut) rowStyle.muted else rowStyle.action
            modeIconSlot.removeAllViews()
            modeIconSlot.addView(
                ActionIconButton(
                    context = activity,
                    style = rowStyle,
                    strokes = rowStyle.actionIcons[iconKey].orEmpty(),
                    tintColor = tint,
                    label = state.accessibleSummary,
                    onPress = { open() },
                ),
            )
        }
    }

    private fun formatPanelTitle(state: ClipboardQueueState): String =
        when {
            state.isCut && state.count == 1 -> activity.getString(R.string.clipboard_title_cut_one)
            state.isCut -> activity.getString(R.string.clipboard_title_cut_many, state.count)
            state.count == 1 -> activity.getString(R.string.clipboard_title_copy_one)
            else -> activity.getString(R.string.clipboard_title_copy_many, state.count)
        }
}
