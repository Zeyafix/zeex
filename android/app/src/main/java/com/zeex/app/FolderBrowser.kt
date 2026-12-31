package com.zeex.app

import android.animation.ValueAnimator
import android.app.Activity
import android.graphics.Bitmap
import android.os.Handler
import android.os.Looper
import android.view.KeyEvent
import android.view.View
import android.widget.AbsListView
import android.widget.Button
import android.widget.ListView
import android.widget.TextView
import android.widget.Toast
import org.json.JSONObject
import kotlin.math.roundToInt

internal fun View.show(visible: Boolean) {
    visibility = if (visible) View.VISIBLE else View.GONE
}

private fun viewportDp(
    activity: Activity,
    files: ListView,
): Pair<Int, Int> {
    val metrics = activity.resources.displayMetrics
    val density = metrics.density.coerceAtLeast(1f)
    val widthPx = if (files.width > 0) files.width else metrics.widthPixels
    val heightPx = if (files.height > 0) files.height else metrics.heightPixels
    return (widthPx / density).roundToInt().coerceAtLeast(1) to
        (heightPx / density).roundToInt().coerceAtLeast(1)
}

internal data class FolderPosition(
    val volumeId: String,
    val path: String,
    val revision: String,
    val first: Int,
    val top: Int,
)

internal data class FolderScrollTarget(
    val first: Int,
    val top: Int?,
)

internal data class FolderScrollContext(
    val volumeId: String,
    val currentPath: String,
    val revision: String,
    val total: Int,
    val windowFirst: Int,
    val windowTopPx: Int,
    val restoredScroll: Boolean,
    val scrollTo: Int?,
    val saved: FolderPosition?,
    val persistedScroll: Pair<Int, Int>?,
    val locationChanged: Boolean,
    val isInTouchMode: Boolean,
    val currentFirstVisible: Int,
)

internal fun resolveFolderScrollTarget(ctx: FolderScrollContext): FolderScrollTarget? {
    val maxIndex = (ctx.total - 1).coerceAtLeast(0)
    return when {
        ctx.saved != null &&
            ctx.saved.volumeId == ctx.volumeId &&
            ctx.saved.path == ctx.currentPath &&
            ctx.saved.revision == ctx.revision -> {
            FolderScrollTarget(ctx.saved.first.coerceIn(0, maxIndex), ctx.saved.top)
        }
        ctx.locationChanged && ctx.restoredScroll -> {
            FolderScrollTarget(ctx.windowFirst.coerceIn(0, maxIndex), ctx.windowTopPx)
        }
        ctx.persistedScroll != null -> {
            FolderScrollTarget(ctx.persistedScroll.first.coerceIn(0, maxIndex), ctx.persistedScroll.second)
        }
        ctx.locationChanged -> {
            FolderScrollTarget(ctx.windowFirst.coerceIn(0, maxIndex), ctx.windowTopPx)
        }
        ctx.scrollTo != null && (!ctx.isInTouchMode || ctx.currentFirstVisible >= ctx.total) -> {
            FolderScrollTarget(ctx.scrollTo.coerceIn(0, maxIndex), null)
        }
        else -> null
    }
}

private class FolderKeyboard(
    private val activity: Activity,
    private val onMoveResult: (RowFocus?, Int?) -> Unit,
    private val onNavigate: (JSONObject) -> Unit,
    private val onOpenFile: (String, String) -> Unit,
    private val onOpenUnknownFile: (String, String) -> Unit,
    private val onBack: () -> Boolean,
) : View.OnKeyListener {
    override fun onKey(
        view: View,
        keyCode: Int,
        event: KeyEvent,
    ): Boolean =
        if (event.action != KeyEvent.ACTION_DOWN) {
            false
        } else {
            val direction = focusDirection(keyCode)
            if (direction != null) {
                moveFocus(direction)
                true
            } else {
                handleCommandKey(keyCode, event)
            }
        }

    private fun focusDirection(keyCode: Int): String? =
        when (keyCode) {
            KeyEvent.KEYCODE_DPAD_UP -> "up"
            KeyEvent.KEYCODE_DPAD_DOWN -> "down"
            KeyEvent.KEYCODE_DPAD_LEFT -> "left"
            KeyEvent.KEYCODE_DPAD_RIGHT -> "right"
            KeyEvent.KEYCODE_PAGE_UP -> "page_up"
            KeyEvent.KEYCODE_PAGE_DOWN -> "page_down"
            KeyEvent.KEYCODE_MOVE_HOME -> "home"
            KeyEvent.KEYCODE_MOVE_END -> "end"
            else -> null
        }

    private fun handleCommandKey(
        keyCode: Int,
        event: KeyEvent,
    ): Boolean =
        when (keyCode) {
            KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_DPAD_CENTER -> {
                triggerFocused("activateAction")
                true
            }
            KeyEvent.KEYCODE_SPACE -> {
                triggerFocused("toggleAction")
                true
            }
            KeyEvent.KEYCODE_ESCAPE -> {
                onNavigate(JSONObject().put("type", "clear_selection"))
                true
            }
            KeyEvent.KEYCODE_DEL -> onBack()
            KeyEvent.KEYCODE_A -> {
                if (event.isCtrlPressed) {
                    onNavigate(JSONObject().put("type", "select_all"))
                    true
                } else {
                    false
                }
            }
            else -> false
        }

    private fun moveFocus(direction: String) {
        activity.phone.submit(request("focus").put("key", direction)) { result ->
            val nextFocus = RowFocus.from(result?.optJSONObject("focus"))
            val scrollTo =
                if (result == null || result.isNull("scrollTo")) {
                    null
                } else {
                    result.optInt("scrollTo", -1).takeIf { it >= 0 }
                }
            onMoveResult(nextFocus, scrollTo)
        }
    }

    private fun triggerFocused(field: String) {
        activity.phone.submit(request("focus")) { result ->
            val viewer =
                if (field == "activateAction" && result != null && !result.isNull("focusedViewer")) {
                    result.optString("focusedViewer", "").ifEmpty { null }
                } else {
                    null
                }
            val focusedPath = result?.optJSONObject("focus")?.optString("path", "").orEmpty()
            val action = result?.optJSONObject(field)
            val isFolderAction = action?.optString("type") == "navigate_to"
            if (viewer != null && focusedPath.isNotEmpty()) {
                onOpenFile(focusedPath, viewer)
            } else if (field == "activateAction" && focusedPath.isNotEmpty() && !isFolderAction) {
                onOpenUnknownFile(focusedPath, focusedPath.substringAfterLast('/'))
            } else if (action != null) {
                onNavigate(action)
            }
        }
    }
}

private data class EnrichmentWindow(
    val entries: Entries?,
    val revision: String,
    val first: Int,
    val visibleCount: Int,
)

private data class ListScrollRestore(
    val volumeId: String,
    val saved: FolderPosition?,
    val persistedScroll: Pair<Int, Int>?,
    val locationChanged: Boolean,
)

private fun applyListScrollSelection(
    files: ListView,
    window: JSONObject,
    restore: ListScrollRestore,
): FolderScrollTarget? {
    val scrollTo = if (window.isNull("scrollTo")) null else window.optInt("scrollTo", -1).takeIf { it >= 0 }
    val target =
        resolveFolderScrollTarget(
            FolderScrollContext(
                volumeId = restore.volumeId,
                currentPath = window.getString("path"),
                revision = window.getString("revision"),
                total = window.getInt("total"),
                windowFirst = window.getInt("first"),
                windowTopPx = window.optInt("topPx", 0),
                restoredScroll = window.optBoolean("restoredScroll", false),
                scrollTo = scrollTo,
                saved = restore.saved,
                persistedScroll = restore.persistedScroll,
                locationChanged = restore.locationChanged,
                isInTouchMode = files.isInTouchMode,
                currentFirstVisible = files.firstVisiblePosition,
            ),
        )
    if (target != null) {
        if (target.top != null) {
            files.setSelectionFromTop(target.first, target.top)
        } else {
            files.setSelection(target.first)
        }
    }
    return target
}

private fun scheduleEnrichment(
    inspector: RowMetadataInspector,
    thumbnails: RowThumbnailLoader,
    window: EnrichmentWindow,
    currentRevision: () -> String?,
) {
    inspector.schedule(
        entries = window.entries,
        revision = window.revision,
        first = window.first,
        visibleCount = window.visibleCount,
        currentRevision = currentRevision,
    )
    thumbnails.schedule(
        entries = window.entries,
        revision = window.revision,
        first = window.first,
        visibleCount = window.visibleCount,
    )
}

internal class FolderBrowser(
    private val activity: Activity,
    private var restore: FolderPosition?,
    onOpenPcAccessSettings: () -> Unit,
    private val onOpenFile: (String, String) -> Unit,
    private val onOpenUnknownFile: (String?, String, String) -> Unit,
    private val onStyleReady: (RowStyle) -> Unit,
) : AbsListView.OnScrollListener {
    private val files = activity.findViewById<ListView>(R.id.files)
    internal val location = FolderLocation(activity, ::navigate)
    internal val toolbar =
        RightToolbar(
            activity = activity,
            onOpenPcAccessSettings = onOpenPcAccessSettings,
        ) { actionId ->
            val state = currentToolbar
            if (state != null) {
                operations.dispatch(
                    actionId = actionId,
                    currentDir = folder.orEmpty(),
                    selectedPaths = state.selectedPaths,
                    renameSelection = state.renameSelection,
                    onNavigate = ::navigate,
                )
            }
        }
    private val operations: FolderOperations =
        FolderOperations(
            activity = activity,
            onRefreshFolder = { fetch(files.firstVisiblePosition.coerceAtLeast(0), null, forceReload = true) },
            onOpenFile = onOpenFile,
            onOpenStateChanged = { trashOpen ->
                if (trashOpen) {
                    location.dismiss()
                    volumesPanel.close()
                }
                location.swipeBlocked = trashOpen || volumesPanel.isOpen
            },
        )
    internal val volumesPanel: VolumesPanel =
        VolumesPanel(
            activity = activity,
            onSwitchVolume = { volumeId ->
                navigate(JSONObject().put("type", "switch_volume").put("id", volumeId))
            },
            onOpenStateChanged = { open ->
                if (open) {
                    location.dismiss()
                    operations.closeOverlays()
                }
                location.swipeBlocked = open || operations.isOverlayOpen
            },
        )
    private val main = Handler(Looper.getMainLooper())
    private val metadataInspector = RowMetadataInspector(activity)
    private val thumbnailLoader = RowThumbnailLoader(activity)
    private var generation = 0
    private var observing = false
    private var loading = false
    private var revision: String? = null
    private var entries: Entries? = null
    private var folder: String? = null
    private var activeTab: String? = null
    internal var activeVolume: String? = null
        private set
    private var lastLocationSignature: String? = null
    private var currentToolbar: ToolbarState? = null
    private var rowHeight = 1
    private var lastViewportDp: Pair<Int, Int>? = null
    internal var onInitialNavigation: ((JSONObject) -> Unit)? = null
    internal var onFolderScrollSettled: ((String, ScopedFolderScroll) -> Unit)? = null
    internal var savedFolderScrollFor: ((String, String, String) -> Pair<Int, Int>?)? = null
    internal var rowAppIconFor: ((BoundRow, () -> Unit) -> Bitmap?)? = null
    internal val refreshRowIcons: () -> Unit = { entries?.notifyDataSetChanged() }

    init {
        files.itemsCanFocus = false
        files.isFocusable = true
        files.isFocusableInTouchMode = false
        files.setOnKeyListener(
            FolderKeyboard(
                activity = activity,
                onMoveResult = { nextFocus, scrollTo ->
                    entries?.updateFocus(nextFocus)
                    if (scrollTo != null) {
                        files.setSelection(scrollTo)
                        if (!loading && entries?.covers(scrollTo, MIN_ROWS) == false) {
                            fetch(scrollTo, revision, forceReload = false)
                        }
                    }
                },
                onNavigate = ::navigate,
                onOpenFile = onOpenFile,
                onOpenUnknownFile = { path, name -> onOpenUnknownFile(activeVolume, path, name) },
                onBack = ::back,
            ),
        )
        files.setOnScrollListener(this)
        files.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ ->
            val current = viewportDp(activity, files)
            if (entries != null && current != lastViewportDp && !loading) {
                lastViewportDp = current
                fetch(files.firstVisiblePosition.coerceAtLeast(0), revision, forceReload = false)
            }
        }
    }

    val position: FolderPosition?
        get() {
            val first = files.getChildAt(0) ?: return restore
            val currentPath = folder ?: return restore
            val currentVolume = activeVolume ?: return restore
            val version = revision ?: return restore
            return FolderPosition(currentVolume, currentPath, version, files.firstVisiblePosition, first.top)
        }

    val currentScroll: ScopedFolderScroll?
        get() {
            val currentPath = folder ?: return null
            val currentVolume = activeVolume ?: return null
            val first = files.firstVisiblePosition.coerceAtLeast(0)
            val top = files.getChildAt(0)?.top ?: 0
            return ScopedFolderScroll(currentVolume, currentPath, first, top)
        }

    fun back(): Boolean =
        when {
            volumesPanel.close() -> true
            operations.closeOverlays() -> true
            location.dismiss() -> true
            else -> {
                if (location.canBack) navigate(JSONObject().put("type", "back"))
                location.canBack
            }
        }

    fun stop() {
        generation++
        metadataInspector.cancelInFlight()
        loading = false
        operations.stop()
        observe(false)
    }

    fun observe(
        enabled: Boolean,
        immediate: Boolean = true,
    ) {
        if (!enabled) {
            observing = false
            main.removeCallbacksAndMessages(null)
            return
        }
        val wasObserving = observing
        observing = true
        if (!wasObserving) {
            main.removeCallbacksAndMessages(null)
            if (immediate) {
                poll()
            } else {
                main.postDelayed(::poll, REFRESH_INTERVAL)
            }
        } else if (!immediate) {
            main.removeCallbacksAndMessages(null)
            main.postDelayed(::poll, REFRESH_INTERVAL)
        }
    }

    private fun poll() {
        activity.phone.submit(request("changed")) { result ->
            if (observing) {
                if (result?.optBoolean("changed") == true) {
                    load()
                }
                main.removeCallbacksAndMessages(null)
                main.postDelayed(::poll, REFRESH_INTERVAL)
            }
        }
    }

    private fun navigate(action: JSONObject) {
        if (volumesPanel.isOpen) {
            volumesPanel.close()
        }
        if (operations.isOverlayOpen) {
            operations.closeOverlays()
        }
        val current = ++generation
        metadataInspector.cancelInFlight()
        thumbnailLoader.cancelInFlight()
        loading = true
        val kind = action.getString("type")
        val first = files.firstVisiblePosition.coerceAtLeast(0)
        val top = files.getChildAt(0)?.top ?: 0
        val input =
            if (kind in NAVIGATION) {
                request("navigate")
                    .put("action", action)
                    .put("first", first)
                    .put("top", top)
            } else {
                command("session") { put("action", action) }
            }
        activity.phone.submit(input) { response ->
            if (current == generation) {
                if (response != null && kind != "close") location.dismiss()
                if (entries == null) {
                    load()
                } else if (response == null) {
                    Toast.makeText(activity, R.string.action_failed, Toast.LENGTH_SHORT).show()
                    fetch(files.firstVisiblePosition.coerceAtLeast(0), null, forceReload = true)
                } else if (kind in SELECTION_ACTIONS) {
                    fetch(files.firstVisiblePosition.coerceAtLeast(0), revision, forceReload = false)
                } else {
                    fetch(if (kind == "close") first else 0, null, forceReload = true)
                }
            }
        }
    }

    fun load() {
        if (entries == null) {
            val current = ++generation
            activity.phone.submit(request("style")) { data ->
                if (current == generation) {
                    if (data == null) {
                        message(R.string.failed, R.string.retry, ::load)
                    } else {
                        val style = RowStyle(activity, data)
                        onStyleReady(style)
                        location.applyStyle(style)
                        toolbar.applyStyle(style)
                        operations.applyStyle(style)
                        volumesPanel.applyStyle(style)
                        rowHeight = style.target
                        thumbnailLoader.setOnUpdated { entries?.notifyDataSetChanged() }
                        entries =
                            Entries(
                                style = style,
                                media =
                                    RowMediaProviders(
                                        thumbnailFor = thumbnailLoader::get,
                                        appIconFor = { row ->
                                            rowAppIconFor?.invoke(row) { entries?.notifyDataSetChanged() }
                                        },
                                    ),
                                onAction = { item, part, action ->
                                    activity.phone.submit(request("focus").put("path", item.path).put("part", part)) {
                                        entries?.updateFocus(RowFocus.from(it?.optJSONObject("focus")))
                                    }
                                    if (part == RowGeometry.PART_ROW && item.viewerKind != null) {
                                        onOpenFile(item.path, item.viewerKind)
                                    } else if (part == RowGeometry.PART_ROW && !item.folder) {
                                        onOpenUnknownFile(activeVolume, item.path, item.name)
                                    } else {
                                        navigate(action)
                                    }
                                },
                                onFocusRequest = { itemPath, part ->
                                    activity.phone.submit(request("focus").put("path", itemPath).put("part", part)) {
                                        entries?.updateFocus(RowFocus.from(it?.optJSONObject("focus")))
                                    }
                                },
                            )
                        files.adapter = entries
                        lastViewportDp = viewportDp(activity, files)
                        fetch(restore?.first ?: 0, restore?.revision, forceReload = false)
                        operations.syncActiveTransfer()
                    }
                }
            }
        } else {
            fetch(files.firstVisiblePosition.coerceAtLeast(0), null, forceReload = true)
            operations.syncActiveTransfer()
        }
    }

    private fun fetch(
        first: Int,
        expected: String?,
        forceReload: Boolean,
    ) {
        val current = ++generation
        if (forceReload) {
            metadataInspector.reset()
            thumbnailLoader.reset()
        } else {
            metadataInspector.cancelInFlight()
            thumbnailLoader.cancelInFlight()
        }
        loading = true
        val (widthDp, heightDp) = viewportDp(activity, files)
        val visible = maxOf(files.height / rowHeight.coerceAtLeast(1) + 2, MIN_ROWS)
        val fontScalePct = (activity.resources.configuration.fontScale * SCALE_PERCENT).roundToInt()
        val reduced = !ValueAnimator.areAnimatorsEnabled()
        val query =
            request("folder")
                .put("first", first.coerceAtLeast(0))
                .put("visible", visible)
                .put("revision", expected)
                .put("width", widthDp)
                .put("height", heightDp)
                .put("fontScalePct", fontScalePct)
                .put("reducedMotion", reduced)
                .put("forceReload", forceReload)
                .put("tzOffsetSecs", localTzOffsetSecs())
        activity.phone.submit(query) { result ->
            if (current == generation) {
                loading = false
                when {
                    result != null && !result.has("error") -> render(result, reduced)
                    expected != null -> fetch(first, null, forceReload = true)
                    else -> message(R.string.failed, R.string.retry, ::load, result)
                }
            }
        }
    }

    private fun render(
        window: JSONObject,
        reduced: Boolean,
    ) {
        val current = window.getString("path")
        val nav = window.getJSONObject("navigation")
        val tab = nav.getString("active")
        val volumeId = nav.optString("volumeId", "primary")
        val locationSig = "$volumeId|$current|$nav"
        if (locationSig != lastLocationSignature) {
            lastLocationSignature = locationSig
            location.render(window)
        }
        volumesPanel.render(window.optJSONArray("volumes"))
        val nextToolbar = window.optJSONObject("toolbar")?.let(ToolbarState::from)
        currentToolbar = nextToolbar
        toolbar.render(nextToolbar)
        operations.renderClipboard(current, nextToolbar)
        val nextRevision = window.getString("revision")
        val locationChanged = folder != current || activeTab != tab || activeVolume != volumeId
        if (nextRevision != revision || locationChanged) {
            metadataInspector.reset()
            thumbnailLoader.reset()
        }
        revision = nextRevision
        thumbnailLoader.setActiveVolume(volumeId)
        entries?.update(window, reduced, metadataInspector, nextRevision)
        entries?.rowHeightPx?.takeIf { it > 0 }?.let { rowHeight = it }
        entries?.thumbnailSizeDp?.let { thumbnailLoader.setTargetSlotDp(it) }
        val saved = restore
        restore = null
        val persistedScroll = if (locationChanged) savedFolderScrollFor?.invoke(tab, volumeId, current) else null
        val applied =
            applyListScrollSelection(
                files,
                window,
                ListScrollRestore(volumeId, saved, persistedScroll, locationChanged),
            )
        if (locationChanged && applied != null) {
            onFolderScrollSettled?.invoke(
                tab,
                ScopedFolderScroll(volumeId, current, applied.first, applied.top ?: 0),
            )
        }
        folder = current
        activeTab = tab
        activeVolume = volumeId
        onInitialNavigation?.invoke(nav)
        val isReadOnly = window.optBoolean("readonly", false)
        activity.findViewById<View>(R.id.readonly_banner).show(isReadOnly)
        activity.findViewById<View>(R.id.readonly_banner_divider).show(isReadOnly)
        activity.findViewById<View>(R.id.message).show(window.getInt("total") == 0)
        activity.findViewById<TextView>(R.id.info).setText(R.string.empty)
        activity.findViewById<View>(R.id.resolve).show(false)
        val visibleCount = maxOf(files.height / rowHeight.coerceAtLeast(1) + 2, MIN_ROWS)
        scheduleEnrichment(
            metadataInspector,
            thumbnailLoader,
            EnrichmentWindow(entries, nextRevision, files.firstVisiblePosition.coerceAtLeast(0), visibleCount),
        ) { revision }
    }

    override fun onScroll(
        view: AbsListView,
        first: Int,
        visible: Int,
        total: Int,
    ) {
        val expected = revision ?: return
        if (!loading && visible > 0) {
            if (entries?.covers(first, visible + visible / 2) == false) {
                fetch(first, expected, forceReload = false)
            } else {
                metadataInspector.schedule(entries, expected, first, visible) { revision }
                thumbnailLoader.schedule(entries, expected, first, visible)
            }
        }
    }

    override fun onScrollStateChanged(
        view: AbsListView,
        state: Int,
    ) {
        if (state == AbsListView.OnScrollListener.SCROLL_STATE_IDLE) {
            val tabId = activeTab ?: return
            val scroll = currentScroll ?: return
            onFolderScrollSettled?.invoke(tabId, scroll)
        }
    }

    fun message(
        label: Int,
        action: Int,
        resolve: () -> Unit,
        window: JSONObject? = null,
    ) {
        lastLocationSignature = null
        location.render(window)
        volumesPanel.render(window?.optJSONArray("volumes"))
        val nextToolbar = window?.optJSONObject("toolbar")?.let(ToolbarState::from)
        currentToolbar = nextToolbar
        toolbar.render(nextToolbar)
        operations.renderClipboard("", nextToolbar)
        revision = null
        metadataInspector.reset()
        thumbnailLoader.reset()
        restore = null
        entries = null
        files.adapter = null
        activity.findViewById<View>(R.id.readonly_banner).show(false)
        activity.findViewById<View>(R.id.readonly_banner_divider).show(false)
        activity.findViewById<View>(R.id.message).show(true)
        activity.findViewById<TextView>(R.id.info).setText(label)
        activity.findViewById<Button>(R.id.resolve).apply {
            show(true)
            setText(action)
            setOnClickListener { resolve() }
        }
    }

    private companion object {
        const val REFRESH_INTERVAL = 1000L
        const val MIN_ROWS = 16
        const val SCALE_PERCENT = 100f
        val NAVIGATION =
            setOf(
                "new",
                "switch",
                "switch_volume",
                "close",
                "restore",
                "next",
                "previous",
                "navigate_to",
                "back",
                "navigate_up",
                "breadcrumb",
                "return_to_folder",
            )
        val SELECTION_ACTIONS =
            setOf("toggle_selection", "select_only", "select_many", "select_all", "clear_selection")
    }
}
