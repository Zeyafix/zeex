package com.zeex.app

import android.animation.ValueAnimator
import android.app.Activity
import android.content.Context
import android.graphics.Typeface
import android.util.AttributeSet
import android.view.LayoutInflater
import android.view.MotionEvent
import android.view.View
import android.view.ViewConfiguration
import android.view.ViewGroup
import android.view.WindowInsets
import android.widget.BaseAdapter
import android.widget.Button
import android.widget.FrameLayout
import android.widget.GridView
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.TextView
import org.json.JSONArray
import org.json.JSONObject
import kotlin.math.abs

class TabSurface(
    context: Context,
    attrs: AttributeSet,
) : FrameLayout(context, attrs) {
    internal var switchTab: ((String) -> Unit)? = null
    private val slop = ViewConfiguration.get(context).scaledTouchSlop
    private val target = resources.getDimensionPixelSize(R.dimen.target)
    private var tracking = false
    private var xStart = 0f
    private var yStart = 0f

    override fun onInterceptTouchEvent(event: MotionEvent): Boolean {
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                val edges = rootWindowInsets?.getInsets(WindowInsets.Type.systemGestures())
                xStart = event.x
                yStart = event.y
                tracking = switchTab != null &&
                    xStart > maxOf(target, edges?.left ?: 0) &&
                    xStart < width - maxOf(target, edges?.right ?: 0)
            }
            MotionEvent.ACTION_MOVE -> {
                val dx = abs(event.x - xStart)
                val dy = abs(event.y - yStart)
                if (dy > slop && dy >= dx) tracking = false
                if (tracking && dx > slop && dx > dy * 2) return true
            }
            MotionEvent.ACTION_CANCEL, MotionEvent.ACTION_POINTER_DOWN -> tracking = false
        }
        return false
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        when (event.actionMasked) {
            MotionEvent.ACTION_UP -> {
                val dx = event.x - xStart
                if (tracking && abs(dx) >= target && abs(dx) > abs(event.y - yStart) * 2) {
                    switchTab?.invoke(if (dx < 0) "next" else "previous")
                }
                tracking = false
            }
            MotionEvent.ACTION_CANCEL, MotionEvent.ACTION_POINTER_DOWN -> tracking = false
        }
        return true
    }
}

private fun action(type: String) = JSONObject().put("type", type)

private class Tiles(
    private val navigate: (JSONObject) -> Unit,
) : BaseAdapter() {
    var style: RowStyle? = null
    private var tabs = JSONArray()
    private var active = ""

    fun update(navigation: JSONObject) {
        tabs = navigation.getJSONArray("tabs")
        active = navigation.getString("active")
        notifyDataSetChanged()
    }

    override fun getCount() = tabs.length()

    override fun getItem(position: Int): JSONObject = tabs.getJSONObject(position)

    override fun getItemId(position: Int) = position.toLong()

    override fun getView(
        position: Int,
        convertView: View?,
        parent: ViewGroup,
    ): View {
        val context = parent.context
        val tile = convertView ?: LayoutInflater.from(context).inflate(R.layout.tab_tile, parent, false)
        val item = getItem(position)
        val id = item.getString("id")
        val title = item.getString("title")
        val count = item.getInt("selected")
        val current = id == active
        val label = context.getString(R.string.tab_name, position + 1, title)
        tile.findViewById<Button>(R.id.open_tab).apply {
            val name = context.getString(R.string.tile_title, position + 1, title.substringAfterLast('/'))
            val parentName = title.substringBeforeLast('/', "").substringAfterLast('/')
            text = if (parentName.isEmpty()) name else "$name\n‹ $parentName"
            contentDescription = if (count == 0) label else context.getString(R.string.tab_selection, label, count)
            isSelected = current
            setTypeface(null, if (current) Typeface.BOLD else Typeface.NORMAL)
            setOnClickListener { navigate(action("switch").put("id", id)) }
        }
        tile.findViewById<Button>(R.id.close_tab).apply {
            contentDescription = context.getString(R.string.close_tab, position + 1, title)
            setOnClickListener { navigate(action("close").put("id", id)) }
        }
        style?.let { tile.setBackgroundColor(if (current) it.selected else it.surface) }
        return tile
    }
}

internal class FolderLocation(
    private val activity: Activity,
    private val onBack: () -> Boolean,
    private val navigate: (JSONObject) -> Unit,
) {
    private val container = activity.findViewById<View>(R.id.location)
    private val upSlot = activity.findViewById<FrameLayout>(R.id.up_slot)
    private val trail = activity.findViewById<HorizontalScrollView>(R.id.trail)
    private val crumbs = activity.findViewById<LinearLayout>(R.id.crumbs)
    private val surface = activity.findViewById<TabSurface>(R.id.surface)
    private val content = activity.findViewById<View>(R.id.folder_content)
    private val overview = activity.findViewById<View>(R.id.overview)
    private val tabs = activity.findViewById<Button>(R.id.tabs)
    private val reopen = activity.findViewById<Button>(R.id.restore_tab)
    private val grid = activity.findViewById<GridView>(R.id.tiles)
    private val tiles = Tiles(navigate)
    private var currentStyle: RowStyle? = null
    private var lastUpSelected = -1
    private var previous: String? = null
    private var currentPath: String? = null
    private var currentVolumeId: String? = null
    private var swipeBlocked = false
    var canBack = false
        private set

    init {
        container.show(false)
        grid.adapter = tiles
        tabs.setOnClickListener { showTabs(overview.visibility != View.VISIBLE) }
        reopen.setOnClickListener { navigate(action("restore")) }
        activity.findViewById<Button>(R.id.new_tab).setOnClickListener { navigate(action("new")) }
        trail.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ -> scrollToEnd() }
    }

    fun applyStyle(style: RowStyle) {
        currentStyle = style
        tiles.style = style
        lastUpSelected = -1
        renderUpButton(0)
    }

    fun dismiss(): Boolean {
        val shown = overview.visibility == View.VISIBLE
        if (shown) showTabs(false)
        return shown
    }

    fun setSwipeBlocked(blocked: Boolean) {
        swipeBlocked = blocked
        bindSwipe()
    }

    private fun showTabs(visible: Boolean) {
        if (visible) {
            activity.findViewById<View>(R.id.trash_panel).show(false)
            activity.findViewById<View>(R.id.volumes_panel).show(false)
            swipeBlocked = false
        }
        overview.show(visible)
        tabs.isSelected = visible
        upSlot.show(canBack && !visible)
        content.visibility = if (visible) View.INVISIBLE else View.VISIBLE
        if (visible) {
            grid.setSelection((0 until tiles.count).firstOrNull { tiles.getItem(it).getString("id") == previous } ?: 0)
            reveal(overview)
        }
        bindSwipe()
    }

    private fun bindSwipe() {
        val visible = overview.visibility != View.VISIBLE && container.visibility == View.VISIBLE
        surface.switchTab =
            if (!swipeBlocked && tiles.count > 1 && visible) {
                { navigate(action(it)) }
            } else {
                null
            }
    }

    private fun reveal(view: View) {
        view.animate().cancel()
        view.alpha = 1f
        val duration = tiles.style?.duration ?: return
        if (ValueAnimator.areAnimatorsEnabled()) {
            view.alpha = 0f
            view.animate().alpha(1f).setDuration(duration)
        }
    }

    fun render(window: JSONObject?) {
        val navigation = window?.optJSONObject("navigation")
        container.show(navigation != null)
        canBack = false
        if (navigation == null) {
            dismiss()
            surface.switchTab = null
            previous = null
            currentPath = null
            currentVolumeId = null
            return
        }
        val current = window.getString("path")
        val volumeId = navigation.optString("volumeId", "primary")
        val selected = window.getInt("selected")
        canBack = current.isNotEmpty() || selected > 0
        upSlot.show(canBack && overview.visibility != View.VISIBLE)
        renderUpButton(selected)
        val active = navigation.getString("active")
        if (previous != null && previous != active && overview.visibility != View.VISIBLE) reveal(surface)
        if (current != currentPath || previous != active || volumeId != currentVolumeId) {
            renderTrail(navigation.getJSONArray("breadcrumbs"))
        }
        previous = active
        currentPath = current
        currentVolumeId = volumeId
        tiles.update(navigation)
        tabs.text = activity.getString(R.string.tab_count, tiles.count)
        reopen.show(navigation.getBoolean("canRestore"))
        bindSwipe()
    }

    private fun renderUpButton(selected: Int) {
        val style = currentStyle ?: return
        if (selected == lastUpSelected) return
        lastUpSelected = selected
        val iconName = if (selected > 0) "clear" else "arrow_up"
        val label =
            if (selected > 0) {
                activity.getString(R.string.clear_selection, selected)
            } else {
                activity.getString(R.string.parent)
            }
        upSlot.removeAllViews()
        upSlot.addView(
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons[iconName].orEmpty(),
                tintColor = style.action,
                label = label,
                onPress = { onBack() },
            ),
        )
    }

    private fun renderTrail(parts: JSONArray) {
        crumbs.removeAllViews()
        for (index in 0 until parts.length()) {
            if (index > 0) {
                crumbs.addView(TextView(activity).apply { setText(R.string.separator) })
            }
            val part = Button(activity, null, 0, R.style.Action)
            part.text = parts.getString(index)
            part.isSelected = index == parts.length() - 1
            if (part.isSelected) part.setTextColor(activity.getColor(R.color.folder))
            part.setOnClickListener { navigate(action("breadcrumb").put("index", index)) }
            crumbs.addView(part)
        }
        scrollToEnd()
    }

    private fun scrollToEnd() {
        trail.post { trail.scrollTo(crumbs.width, 0) }
    }
}
