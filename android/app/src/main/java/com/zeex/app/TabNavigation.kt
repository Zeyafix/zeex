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
    private val onAction: (JSONObject) -> Unit,
) : BaseAdapter() {
    var style: RowStyle? = null
    private var tabs = JSONArray()
    private var active = ""

    fun update(navigation: JSONObject) {
        tabs = navigation.getJSONArray("tabs")
        active = navigation.getString("active")
        notifyDataSetChanged()
    }

    fun isTabDirty(id: String): Boolean {
        for (i in 0 until tabs.length()) {
            val item = tabs.getJSONObject(i)
            if (item.getString("id") == id) {
                return item.optBoolean("dirty", false)
            }
        }
        return false
    }

    fun tabTitle(id: String): String {
        for (i in 0 until tabs.length()) {
            val item = tabs.getJSONObject(i)
            if (item.getString("id") == id) {
                return item.getString("title")
            }
        }
        return ""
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
        val viewKind = item.optString("viewKind", "folder")
        val dirty = item.optBoolean("dirty", false)
        val count = item.getInt("selected")
        val current = id == active
        val baseLabel =
            when {
                viewKind == "text" && dirty -> context.getString(R.string.tab_text_unsaved_name, position + 1, title)
                viewKind == "text" -> context.getString(R.string.tab_text_name, position + 1, title)
                viewKind == "image" -> context.getString(R.string.tab_image_name, position + 1, title)
                else -> context.getString(R.string.tab_name, position + 1, title)
            }
        tile.findViewById<Button>(R.id.open_tab).apply {
            text = formatTileText(context, position + 1, item)
            contentDescription =
                if (count == 0 || viewKind != "folder") {
                    baseLabel
                } else {
                    context.getString(R.string.tab_selection, baseLabel, count)
                }
            isSelected = current
            setTypeface(null, if (current) Typeface.BOLD else Typeface.NORMAL)
            setOnClickListener { onAction(action("switch").put("id", id)) }
        }
        tile.findViewById<Button>(R.id.close_tab).apply {
            contentDescription = context.getString(R.string.close_tab, position + 1, title)
            setOnClickListener { onAction(action("close").put("id", id)) }
        }
        style?.let { tile.setBackgroundColor(if (current) it.selected else it.surface) }
        return tile
    }

    private fun formatTileText(
        context: Context,
        number: Int,
        item: JSONObject,
    ): String {
        val title = item.getString("title")
        val subtitle = item.optString("subtitle", "")
        val viewKind = item.optString("viewKind", "folder")
        val dirty = item.optBoolean("dirty", false)
        if (viewKind != "folder") {
            val heading =
                if (dirty) {
                    context.getString(R.string.tile_title_unsaved, number, title)
                } else {
                    context.getString(R.string.tile_title, number, title)
                }
            return if (subtitle.isEmpty()) heading else "$heading\n$subtitle"
        }
        val name = context.getString(R.string.tile_title, number, title.substringAfterLast('/'))
        val parentName = title.substringBeforeLast('/', "").substringAfterLast('/')
        return if (parentName.isEmpty()) name else "$name\n‹ $parentName"
    }
}

private fun revealView(
    view: View,
    duration: Long?,
) {
    view.animate().cancel()
    view.alpha = 1f
    if (duration != null && ValueAnimator.areAnimatorsEnabled()) {
        view.alpha = 0f
        view.animate().alpha(1f).setDuration(duration)
    }
}

internal class FolderLocation(
    private val activity: Activity,
    private val navigate: (JSONObject) -> Unit,
) {
    private val trail = activity.findViewById<HorizontalScrollView>(R.id.trail)
    private val crumbs = activity.findViewById<LinearLayout>(R.id.crumbs)
    private val surface = activity.findViewById<TabSurface>(R.id.surface)
    private val overview = activity.findViewById<View>(R.id.overview)
    private val overviewBackSlot = activity.findViewById<FrameLayout>(R.id.overview_back_slot)
    private val tabsSlot = activity.findViewById<FrameLayout>(R.id.tabs_slot)
    private val reopen = activity.findViewById<Button>(R.id.restore_tab)
    private val grid = activity.findViewById<GridView>(R.id.tiles)
    private val tiles = Tiles(::dispatchTabAction)
    private var tabsButton: TabsIconButton? = null
    private var lastTabCount = 1
    private var hasNavigation = false
    private var previous: String? = null
    private var currentPath: String? = null
    private var currentVolumeId: String? = null
    var swipeBlocked: Boolean = false
        set(value) {
            field = value
            bindSwipe()
        }
    var canBack = false
        private set

    var onInterceptTabAction: ((JSONObject) -> Boolean)? = null
    var onBeforeOpenOverview: ((() -> Unit) -> Unit)? = null
    var onTabCountChanged: ((Int) -> Unit)? = null

    val isOverviewOpen: Boolean
        get() = overview.visibility == View.VISIBLE

    val activeTabId: String?
        get() = previous

    val tabCount: Int
        get() = lastTabCount

    init {
        trail.visibility = View.INVISIBLE
        tabsSlot.show(false)
        grid.adapter = tiles
        reopen.setOnClickListener { dispatchTabAction(action("restore")) }
        activity.findViewById<Button>(R.id.new_tab).setOnClickListener { dispatchTabAction(action("new")) }
        trail.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ ->
            trail.post { trail.scrollTo(crumbs.width, 0) }
        }
    }

    private fun dispatchTabAction(payload: JSONObject) {
        if (onInterceptTabAction?.invoke(payload) == true) return
        navigate(payload)
    }

    fun tabInfo(id: String): Pair<String, Boolean> = tiles.tabTitle(id) to tiles.isTabDirty(id)

    fun applyStyle(style: RowStyle) {
        tiles.style = style
        val button =
            TabsIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["tabs"].orEmpty(),
                onPress = { toggleOverview() },
            ).apply {
                updateCount(lastTabCount)
                isSelected = isOverviewOpen
            }
        tabsButton = button
        tabsSlot.removeAllViews()
        tabsSlot.addView(button)
        tabsSlot.show(hasNavigation)
        overviewBackSlot.removeAllViews()
        overviewBackSlot.addView(
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["arrow_left"].orEmpty(),
                tintColor = style.ink,
                label = activity.getString(R.string.back_to_folder),
                onPress = { showTabs(false) },
            ),
        )
    }

    fun toggleOverview() {
        if (isOverviewOpen) {
            showTabs(false)
            return
        }
        val prepare = onBeforeOpenOverview
        if (prepare != null) {
            prepare { showTabs(true) }
        } else {
            showTabs(true)
        }
    }

    fun dismiss(): Boolean {
        val shown = isOverviewOpen
        if (shown) showTabs(false)
        return shown
    }

    private fun showTabs(visible: Boolean) {
        if (visible) {
            activity.findViewById<View>(R.id.trash_panel).show(false)
            activity.findViewById<View>(R.id.clipboard_panel).show(false)
            activity.findViewById<View>(R.id.volumes_panel).show(false)
            swipeBlocked = false
        }
        overview.show(visible)
        tabsButton?.isSelected = visible
        if (visible) {
            grid.setSelection((0 until tiles.count).firstOrNull { tiles.getItem(it).getString("id") == previous } ?: 0)
            revealView(overview, tiles.style?.duration)
        }
        bindSwipe()
    }

    private fun bindSwipe() {
        val visible = !isOverviewOpen && hasNavigation
        surface.switchTab =
            if (!swipeBlocked && tiles.count > 1 && visible) {
                { dispatchTabAction(action(it)) }
            } else {
                null
            }
    }

    fun renderNavigationOnly(navigation: JSONObject) {
        hasNavigation = true
        previous = navigation.getString("active")
        currentVolumeId = navigation.optString("volumeId", "primary")
        tiles.update(navigation)
        lastTabCount = tiles.count
        tabsButton?.updateCount(lastTabCount)
        onTabCountChanged?.invoke(lastTabCount)
        reopen.show(navigation.getBoolean("canRestore"))
        bindSwipe()
    }

    fun render(window: JSONObject?) {
        val navigation = window?.optJSONObject("navigation")
        hasNavigation = navigation != null
        trail.visibility = if (hasNavigation) View.VISIBLE else View.INVISIBLE
        tabsSlot.show(hasNavigation && tabsButton != null)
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
        val active = navigation.getString("active")
        if (previous != null && previous != active && !isOverviewOpen) revealView(surface, tiles.style?.duration)
        if (current != currentPath || previous != active || volumeId != currentVolumeId) {
            renderTrail(navigation.getJSONArray("breadcrumbs"))
        }
        previous = active
        currentPath = current
        currentVolumeId = volumeId
        tiles.update(navigation)
        lastTabCount = tiles.count
        tabsButton?.updateCount(lastTabCount)
        onTabCountChanged?.invoke(lastTabCount)
        reopen.show(navigation.getBoolean("canRestore"))
        bindSwipe()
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
            part.setOnClickListener { dispatchTabAction(action("breadcrumb").put("index", index)) }
            crumbs.addView(part)
        }
        trail.post { trail.scrollTo(crumbs.width, 0) }
    }
}
