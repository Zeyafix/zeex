package com.zeex.app

import android.animation.ValueAnimator
import android.app.Activity
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Rect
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
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import org.json.JSONArray
import org.json.JSONObject
import kotlin.math.abs

private const val PREVIEW_CLIP_RADIUS_DP = 10f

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

internal data class OverviewTileSelectionPlan(
    val closeOverviewImmediately: Boolean,
    val runExpandTransition: Boolean,
    val dispatchSwitchAction: Boolean,
)

internal fun planOverviewTileSelection(
    selectedTabId: String,
    activeTabId: String?,
    canAnimateExpand: Boolean,
): OverviewTileSelectionPlan {
    val isAlreadyActive = activeTabId != null && selectedTabId == activeTabId
    return OverviewTileSelectionPlan(
        closeOverviewImmediately = true,
        runExpandTransition = canAnimateExpand,
        dispatchSwitchAction = !isAlreadyActive,
    )
}

private fun action(type: String) = JSONObject().put("type", type)

private class Tiles(
    private val onSwitch: (String, String, View?, Bitmap?) -> Unit,
    private val onClose: (String) -> Unit,
) : BaseAdapter() {
    var style: RowStyle? = null
    var previewCache: TabPreviewCache? = null
    private var tabs = JSONArray()
    private var active = ""
    private val placeholderIcons = HashMap<String, Bitmap>()

    fun update(navigation: JSONObject) {
        tabs = navigation.getJSONArray("tabs")
        active = navigation.getString("active")
        notifyDataSetChanged()
    }

    fun clearIcons() {
        placeholderIcons.clear()
    }

    fun previewMetaFor(id: String): Pair<String, String> {
        val item = (0 until tabs.length()).map(tabs::getJSONObject).firstOrNull { it.getString("id") == id }
        val stamp = item?.optString("previewStamp", "").orEmpty()
        val viewKind = item?.optString("viewKind", "folder").orEmpty().ifEmpty { "folder" }
        return stamp to viewKind
    }

    fun liveStamps(): Map<String, String> {
        val result = HashMap<String, String>(tabs.length())
        for (i in 0 until tabs.length()) {
            val item = tabs.getJSONObject(i)
            val id = item.optString("id", "")
            val stamp = item.optString("previewStamp", "")
            if (id.isNotEmpty() && stamp.isNotEmpty()) {
                result[id] = stamp
            }
        }
        return result
    }

    fun tabInfo(id: String): Pair<String, Boolean> {
        val item = (0 until tabs.length()).map(tabs::getJSONObject).firstOrNull { it.getString("id") == id }
        return (item?.optString("title", "").orEmpty()) to (item?.optBoolean("dirty", false) ?: false)
    }

    fun positionOf(id: String?): Int =
        (0 until tabs.length()).firstOrNull { index ->
            tabs.getJSONObject(index).getString("id") == id
        } ?: 0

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
        val viewKind = item.optString("viewKind", "folder")
        val current = item.optBoolean("active", id == active)
        val preview = previewCache?.get(id, item.optString("previewStamp", ""))
        val currentStyle = style

        val openTab = tile.findViewById<View>(R.id.open_tab)
        val previewFrame = tile.findViewById<View>(R.id.tile_preview_frame)
        val closeButton = tile.findViewById<Button>(R.id.close_tab)

        if (currentStyle != null) {
            openTab.background = tileCardBackground(currentStyle)
            previewFrame.background = previewFrameBackground(currentStyle)
            previewFrame.foreground = previewFrameBorder(currentStyle, current)
            previewFrame.outlineProvider = roundedClipOutline(PREVIEW_CLIP_RADIUS_DP * currentStyle.density)
            previewFrame.clipToOutline = true
            closeButton.background = closePillBackground(currentStyle)
            closeButton.setTextColor(currentStyle.ink)
        }
        bindPreviewSurface(tile, viewKind, preview, currentStyle)
        bindTileCaptions(tile, item, currentStyle)

        openTab.isSelected = current
        openTab.contentDescription =
            item.optString("accessibleName").ifEmpty { fallbackTileAccessibleName(context, position + 1, item) }
        openTab.setOnClickListener { onSwitch(id, viewKind, previewFrame, preview) }

        closeButton.contentDescription =
            item.optString("closeAccessibleName").ifEmpty {
                context.getString(R.string.close_tab, position + 1, item.optString("title", ""))
            }
        closeButton.setOnClickListener { onClose(id) }
        tile.tag = id
        return tile
    }

    private fun bindPreviewSurface(
        tile: View,
        viewKind: String,
        preview: Bitmap?,
        currentStyle: RowStyle?,
    ) {
        val previewImage = tile.findViewById<ImageView>(R.id.tile_preview)
        val placeholder = tile.findViewById<View>(R.id.tile_placeholder)
        val placeholderIcon = tile.findViewById<ImageView>(R.id.tile_placeholder_icon)
        val placeholderLabel = tile.findViewById<TextView>(R.id.tile_placeholder_label)
        currentStyle?.let { placeholderLabel.setTextColor(it.muted) }
        if (preview != null) {
            previewImage.setImageBitmap(preview)
            previewImage.visibility = View.VISIBLE
            placeholder.visibility = View.GONE
        } else {
            previewImage.setImageBitmap(null)
            previewImage.visibility = View.GONE
            placeholder.visibility = View.VISIBLE
            placeholderLabel.text = tilePlaceholderLabel(tile.context, viewKind)
            if (currentStyle != null) {
                val icon = placeholderIcons.getOrPut(viewKind) { placeholderIconBitmap(viewKind, currentStyle) }
                placeholderIcon.setImageBitmap(icon)
            }
        }
    }
}

private data class TileExpandInputs(
    val overlayView: TabTransitionOverlayView,
    val bitmap: Bitmap?,
    val fromRect: Rect?,
    val toRect: Rect?,
    val viewKind: String,
    val style: RowStyle?,
    val fallbackSurfaceColor: Int,
)

private fun buildTileExpandSpec(inputs: TileExpandInputs): TabTransitionSpec? {
    val liveBitmap = inputs.bitmap?.takeUnless(Bitmap::isRecycled)
    val hasBounds = inputs.fromRect != null && inputs.toRect != null
    return if (liveBitmap != null && hasBounds && ValueAnimator.areAnimatorsEnabled()) {
        TabTransitionSpec(
            overlayView = inputs.overlayView,
            bitmap = liveBitmap,
            fromRect = requireNotNull(inputs.fromRect),
            toRect = requireNotNull(inputs.toRect),
            durationMs = inputs.style?.duration ?: DEFAULT_TAB_TRANSITION_MS,
            startCornerRadiusPx = PREVIEW_CLIP_RADIUS_DP * (inputs.style?.density ?: 1f),
            endCornerRadiusPx = 0f,
            surfaceColor = inputs.style?.surface ?: inputs.fallbackSurfaceColor,
            anchor = previewAnchorForViewKind(inputs.viewKind),
        )
    } else {
        null
    }
}

private fun unbindTileGridPreviews(grid: GridView) {
    for (idx in 0 until grid.childCount) {
        val child = grid.getChildAt(idx)
        child.findViewById<ImageView>(R.id.tile_preview)?.setImageBitmap(null)
        child.findViewById<ImageView>(R.id.tile_placeholder_icon)?.setImageBitmap(null)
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
    private val transitionSnapshot = activity.findViewById<TabTransitionOverlayView>(R.id.tab_transition_snapshot)
    internal val transitionOverlayParent: View =
        (transitionSnapshot.parent as? View) ?: activity.findViewById(android.R.id.content)
    private val tiles =
        Tiles(
            onSwitch = { id, viewKind, previewFrame, bitmap ->
                handleTileSelected(id, viewKind, previewFrame, bitmap)
            },
            onClose = { id -> dispatchTabAction(action("close").put("id", id)) },
        )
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
    var contentRectProvider: ((String) -> Rect?)? = null

    val isOverviewOpen: Boolean
        get() = overview.visibility == View.VISIBLE

    val activeTabId: String?
        get() = previous

    val tabCount: Int
        get() = lastTabCount

    val activePreviewStamp: String
        get() = previous?.let { tiles.previewMetaFor(it).first }.orEmpty()

    init {
        trail.visibility = View.INVISIBLE
        tabsSlot.show(false)
        grid.adapter = tiles
        reopen.setOnClickListener { dispatchTabAction(action("restore")) }
        activity.findViewById<Button>(R.id.new_tab).setOnClickListener { dispatchTabAction(action("new")) }
        trail.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ ->
            trail.post { trail.scrollTo(crumbs.width, 0) }
        }
        grid.addOnLayoutChangeListener { _, left, _, right, _, oldLeft, _, oldRight, _ ->
            if (right - left != oldRight - oldLeft) {
                syncOverviewGridColumns(activity, grid, right - left)
            }
        }
    }

    var previewCache: TabPreviewCache?
        get() = tiles.previewCache
        set(value) {
            tiles.previewCache = value
        }

    fun tabInfo(id: String): Pair<String, Boolean> = tiles.tabInfo(id)

    fun applyStyle(style: RowStyle) {
        tiles.clearIcons()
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
        tiles.notifyDataSetChanged()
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

    fun renderNavigationOnly(navigation: JSONObject) {
        hasNavigation = true
        previous = navigation.getString("active")
        currentVolumeId = navigation.optString("volumeId", "primary")
        tiles.update(navigation)
        tiles.previewCache?.reconcile(tiles.liveStamps())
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
        canBack = current.isNotEmpty()
        val active = navigation.getString("active")
        if (previous != null && previous != active && !isOverviewOpen) revealView(surface, tiles.style?.duration)
        if (current != currentPath || previous != active || volumeId != currentVolumeId) {
            renderTrail(navigation.getJSONArray("breadcrumbs"))
        }
        previous = active
        currentPath = current
        currentVolumeId = volumeId
        tiles.update(navigation)
        tiles.previewCache?.reconcile(tiles.liveStamps())
        lastTabCount = tiles.count
        tabsButton?.updateCount(lastTabCount)
        onTabCountChanged?.invoke(lastTabCount)
        reopen.show(navigation.getBoolean("canRestore"))
        bindSwipe()
    }

    private fun dispatchTabAction(payload: JSONObject) {
        if (onInterceptTabAction?.invoke(payload) == true) return
        navigate(payload)
    }

    private fun handleTileSelected(
        id: String,
        viewKind: String,
        previewFrame: View?,
        bitmap: Bitmap?,
    ) {
        val spec =
            buildTileExpandSpec(
                TileExpandInputs(
                    overlayView = transitionSnapshot,
                    bitmap = bitmap,
                    fromRect = previewFrame?.let { rectInOverlaySpace(it, transitionOverlayParent) },
                    toRect =
                        contentRectProvider?.invoke(viewKind)
                            ?: rectInOverlaySpace(surface, transitionOverlayParent),
                    viewKind = viewKind,
                    style = tiles.style,
                    fallbackSurfaceColor = activity.getColor(R.color.surface),
                ),
            )
        val plan = planOverviewTileSelection(id, previous, spec != null)
        if (plan.closeOverviewImmediately) {
            overview.show(false)
            unbindTileGridPreviews(grid)
            tabsButton?.isSelected = false
            if (!plan.runExpandTransition) transitionSnapshot.clear()
            bindSwipe()
        }
        if (plan.runExpandTransition && spec != null) {
            transitionSnapshot.start(spec)
        }
        if (plan.dispatchSwitchAction) {
            dispatchTabAction(action("switch").put("id", id))
        }
    }

    private fun showTabs(visible: Boolean) {
        if (!visible) {
            overview.show(false)
            unbindTileGridPreviews(grid)
            tabsButton?.isSelected = false
            transitionSnapshot.clear()
            bindSwipe()
            return
        }
        val activeId = previous
        val (activeStamp, activeViewKind) = activeId?.let(tiles::previewMetaFor) ?: ("" to "folder")
        val fromContentRect =
            contentRectProvider?.invoke(activeViewKind)
                ?: rectInOverlaySpace(surface, transitionOverlayParent)
        val shrinkBitmap = activeId?.let { tiles.previewCache?.get(it, activeStamp) }
        activity.findViewById<View>(R.id.trash_panel).show(false)
        activity.findViewById<View>(R.id.clipboard_panel).show(false)
        activity.findViewById<View>(R.id.volumes_panel).show(false)
        swipeBlocked = false
        syncOverviewGridColumns(activity, grid, grid.width)
        tiles.notifyDataSetChanged()
        overview.show(true)
        tabsButton?.isSelected = true
        grid.setSelection(tiles.positionOf(activeId))
        if (shrinkBitmap != null && fromContentRect != null && ValueAnimator.areAnimatorsEnabled()) {
            val radiusPx = PREVIEW_CLIP_RADIUS_DP * (tiles.style?.density ?: 1f)
            val duration = tiles.style?.duration ?: DEFAULT_TAB_TRANSITION_MS
            val surfaceColor = tiles.style?.surface ?: activity.getColor(R.color.surface)
            val anchor = previewAnchorForViewKind(activeViewKind)
            scheduleShrinkIntoTile(grid, transitionOverlayParent, activeId) { toRect ->
                TabTransitionSpec(
                    overlayView = transitionSnapshot,
                    bitmap = shrinkBitmap,
                    fromRect = fromContentRect,
                    toRect = toRect,
                    durationMs = duration,
                    startCornerRadiusPx = 0f,
                    endCornerRadiusPx = radiusPx,
                    surfaceColor = surfaceColor,
                    anchor = anchor,
                )
            }
        } else {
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
