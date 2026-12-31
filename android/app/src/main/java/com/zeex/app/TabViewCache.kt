package com.zeex.app

import android.app.Activity
import android.graphics.Rect
import android.view.MotionEvent
import android.view.View
import android.view.ViewConfiguration
import android.widget.Toast
import org.json.JSONArray
import org.json.JSONObject
import kotlin.math.abs
import kotlin.math.roundToInt

private const val WORKSPACE_SCHEMA_VERSION = 1
private const val ZOOM_PERMILLE_SCALE = 1000f
private const val PAN_MILLI_SCALE = 1000f
private const val MIN_ZOOM_PERMILLE = 1000
private const val MAX_ZOOM_PERMILLE = 8000

internal sealed interface TabActiveViewData {
    data object Folder : TabActiveViewData

    data class TextEditor(
        val path: String,
        val documentId: String?,
        val readOnly: Boolean,
        val windowOffsetBytes: Long,
        val isDirty: Boolean,
    ) : TabActiveViewData

    data class ImageViewer(
        val path: String,
    ) : TabActiveViewData

    companion object {
        fun from(raw: JSONObject?): TabActiveViewData {
            if (raw == null) return Folder
            return when (raw.optString("kind", "folder")) {
                "text_editor" ->
                    TextEditor(
                        path = raw.optString("path", ""),
                        documentId =
                            if (raw.isNull("documentId")) {
                                null
                            } else {
                                raw.optString("documentId", "").ifEmpty { null }
                            },
                        readOnly = raw.optBoolean("readOnly", false),
                        windowOffsetBytes = raw.optLong("windowOffsetBytes", 0L),
                        isDirty = raw.optBoolean("isDirty", false),
                    )
                "image_viewer" -> ImageViewer(path = raw.optString("path", ""))
                else -> Folder
            }
        }
    }
}

internal data class SavedTextViewport(
    val selectionStart: Int,
    val selectionEnd: Int,
    val scrollY: Int,
    val readOnlyHistory: List<Long>,
    val modifiedOnDisk: Boolean,
)

internal class EditorScrollSaver(
    private val postDelayed: (Runnable, Long) -> Unit,
    private val removeCallbacks: (Runnable) -> Unit,
    private val viewport: () -> SavedTextViewport?,
) {
    var onSettled: (SavedTextViewport) -> Unit = {}
    private val save = Runnable { viewport()?.let(onSettled) }

    fun onScroll() {
        cancel()
        postDelayed(save, SCROLL_IDLE_MS)
    }

    fun captureNow(): SavedTextViewport? {
        cancel()
        return viewport()
    }

    fun cancel() = removeCallbacks(save)

    private companion object {
        const val SCROLL_IDLE_MS = 250L
    }
}

internal data class SavedImageViewport(
    val path: String,
    val zoomFactor: Float,
    val transX: Float,
    val transY: Float,
    val rotatedOnDisk: Boolean,
)

internal data class ScopedFolderScroll(
    val volumeId: String,
    val path: String,
    val first: Int,
    val top: Int,
)

internal class TabViewCache {
    internal val folderScrolls = HashMap<String, ScopedFolderScroll>()
    internal val textViewports = HashMap<String, SavedTextViewport>()
    internal val imageViewports = HashMap<String, SavedImageViewport>()

    fun saveFolderScroll(
        tabId: String,
        scroll: ScopedFolderScroll,
    ): Boolean {
        val normalized =
            if (scroll.first <= 0 && scroll.top == 0) {
                null
            } else {
                scroll.copy(first = scroll.first.coerceAtLeast(0))
            }
        val previous = folderScrolls[tabId]
        if (previous == normalized) return false
        if (normalized == null) {
            folderScrolls.remove(tabId)
        } else {
            folderScrolls[tabId] = normalized
        }
        return true
    }

    fun getFolderScroll(
        tabId: String,
        volumeId: String,
        path: String,
    ): Pair<Int, Int>? {
        val saved = folderScrolls[tabId] ?: return null
        return if (saved.volumeId == volumeId && saved.path == path) {
            saved.first to saved.top
        } else {
            null
        }
    }

    fun saveText(
        tabId: String,
        viewport: SavedTextViewport,
    ) {
        textViewports[tabId] = viewport
    }

    fun getText(tabId: String): SavedTextViewport? = textViewports[tabId]

    fun saveImage(
        tabId: String,
        viewport: SavedImageViewport,
    ) {
        imageViewports[tabId] = viewport
    }

    fun getImage(tabId: String): SavedImageViewport? = imageViewports[tabId]

    fun clearActiveViewports(tabId: String) {
        textViewports.remove(tabId)
        imageViewports.remove(tabId)
    }

    fun forgetTab(tabId: String) {
        folderScrolls.remove(tabId)
        textViewports.remove(tabId)
        imageViewports.remove(tabId)
    }

    fun retainTabs(liveIds: Set<String>) {
        folderScrolls.keys.retainAll(liveIds)
        textViewports.keys.retainAll(liveIds)
        imageViewports.keys.retainAll(liveIds)
    }

    fun clear() {
        folderScrolls.clear()
        textViewports.clear()
        imageViewports.clear()
    }
}

private fun decodeTextViewport(raw: JSONObject): SavedTextViewport {
    val histArr = raw.optJSONArray("readOnlyHistory")
    val history = ArrayList<Long>()
    if (histArr != null) {
        for (i in 0 until histArr.length()) {
            history.add(histArr.optLong(i, 0L))
        }
    }
    return SavedTextViewport(
        selectionStart = raw.optInt("selectionStart", 0).coerceAtLeast(0),
        selectionEnd = raw.optInt("selectionEnd", 0).coerceAtLeast(0),
        scrollY = raw.optInt("scrollPos", 0).coerceAtLeast(0),
        readOnlyHistory = history,
        modifiedOnDisk = false,
    )
}

private fun decodeImageViewport(raw: JSONObject): SavedImageViewport? {
    val path = raw.optString("path", "").trim()
    return if (path.isEmpty()) {
        null
    } else {
        val zoomPermille = raw.optInt("zoomPermille", MIN_ZOOM_PERMILLE).coerceIn(MIN_ZOOM_PERMILLE, MAX_ZOOM_PERMILLE)
        SavedImageViewport(
            path = path,
            zoomFactor = zoomPermille.toFloat() / ZOOM_PERMILLE_SCALE,
            transX = raw.optInt("panXMilli", 0).toFloat() / PAN_MILLI_SCALE,
            transY = raw.optInt("panYMilli", 0).toFloat() / PAN_MILLI_SCALE,
            rotatedOnDisk = false,
        )
    }
}

internal fun decodeScopedFolderScroll(
    volumeId: String?,
    path: String?,
    first: Int,
    top: Int,
): ScopedFolderScroll? {
    val cleanVolume = volumeId?.trim().orEmpty()
    val hasOffset = first > 0 || top != 0
    return if (cleanVolume.isNotEmpty() && path != null && hasOffset) {
        ScopedFolderScroll(
            volumeId = cleanVolume,
            path = path,
            first = first.coerceAtLeast(0),
            top = top,
        )
    } else {
        null
    }
}

internal fun applyDecodedUiState(
    cache: TabViewCache,
    raw: JSONObject?,
) {
    val tabsObj = raw?.optJSONObject("tabs") ?: return
    val keys = tabsObj.keys()
    while (keys.hasNext()) {
        val tabId = keys.next()
        val entry = tabsObj.optJSONObject(tabId)
        if (entry != null) {
            val rawPath =
                if (entry.has("folderPath") && !entry.isNull("folderPath")) {
                    entry.optString("folderPath", "")
                } else {
                    null
                }
            decodeScopedFolderScroll(
                volumeId = entry.optString("folderVolumeId", ""),
                path = rawPath,
                first = entry.optInt("folderFirstVisible", 0),
                top = entry.optInt("folderTopPx", 0),
            )?.let { cache.saveFolderScroll(tabId, it) }
            entry.optJSONObject("text")?.let { cache.saveText(tabId, decodeTextViewport(it)) }
            entry.optJSONObject("image")?.let(::decodeImageViewport)?.let { cache.saveImage(tabId, it) }
        }
    }
}

internal fun encodeTabViewCache(cache: TabViewCache): JSONObject {
    val allIds = LinkedHashSet<String>()
    allIds.addAll(cache.folderScrolls.keys)
    allIds.addAll(cache.textViewports.keys)
    allIds.addAll(cache.imageViewports.keys)
    val tabsObj = JSONObject()
    for (tabId in allIds) {
        val entry = JSONObject()
        val scroll = cache.folderScrolls[tabId]
        if (scroll != null) {
            entry.put("folderVolumeId", scroll.volumeId)
            entry.put("folderPath", scroll.path)
            entry.put("folderFirstVisible", scroll.first.coerceAtLeast(0))
            entry.put("folderTopPx", scroll.top)
        }
        val text = cache.textViewports[tabId]
        if (text != null) {
            val hist = JSONArray()
            for (offset in text.readOnlyHistory) hist.put(offset)
            entry.put(
                "text",
                JSONObject()
                    .put("selectionStart", text.selectionStart.coerceAtLeast(0))
                    .put("selectionEnd", text.selectionEnd.coerceAtLeast(0))
                    .put("scrollPos", text.scrollY.coerceAtLeast(0))
                    .put("readOnlyHistory", hist),
            )
        }
        val image = cache.imageViewports[tabId]
        if (image != null) {
            val zoomP =
                (image.zoomFactor * ZOOM_PERMILLE_SCALE)
                    .roundToInt()
                    .coerceIn(MIN_ZOOM_PERMILLE, MAX_ZOOM_PERMILLE)
            entry.put(
                "image",
                JSONObject()
                    .put("path", image.path)
                    .put("zoomPermille", zoomP)
                    .put("panXMilli", (image.transX * PAN_MILLI_SCALE).roundToInt())
                    .put("panYMilli", (image.transY * PAN_MILLI_SCALE).roundToInt()),
            )
        }
        tabsObj.put(tabId, entry)
    }
    return JSONObject()
        .put("schemaVersion", WORKSPACE_SCHEMA_VERSION)
        .put("tabs", tabsObj)
}

internal fun persistCacheToBridge(
    activity: Activity,
    cache: TabViewCache,
    alsoPersistRuntime: Boolean = false,
) {
    activity.phone.submitRaw(request("save_ui_state").put("state", encodeTabViewCache(cache)))
    if (alsoPersistRuntime) {
        activity.phone.submitRaw(request("persist_state"))
    }
}

private fun resolveTargetContentRect(
    activity: Activity,
    overlayParent: View,
    memory: TabContentRectMemory<Rect>,
    targetViewKind: String,
    activeView: View?,
): Rect? {
    val overlayW = overlayParent.width
    val overlayH = overlayParent.height
    val directViewId =
        when (targetViewKind) {
            "text" -> R.id.editor_stage
            "image" -> R.id.viewer_stage
            else -> R.id.list_area
        }
    val directRect =
        activity.findViewById<View>(directViewId)?.takeIf { it.isShown }?.let { rectInOverlaySpace(it, overlayParent) }
    val fallbackView =
        if (targetViewKind == "text" || targetViewKind == "image") {
            activity.findViewById<View>(R.id.surface)?.takeIf { it.isShown } ?: activeView
        } else {
            activeView
        }
    return if (directRect != null) {
        memory.record(targetViewKind, directRect, overlayW, overlayH)
        directRect
    } else {
        memory.get(targetViewKind, overlayW, overlayH)
            ?: fallbackView?.takeIf { it.isShown }?.let { rectInOverlaySpace(it, overlayParent) }
    }
}

private fun activePreviewSourceView(
    activity: Activity,
    textEditor: TextEditorPanel,
    imageViewer: ImageViewerPanel,
): Pair<View?, Boolean> =
    when {
        textEditor.isOpen -> activity.findViewById<View>(R.id.editor_stage) to false
        imageViewer.isOpen -> activity.findViewById<View>(R.id.viewer_stage) to true
        else -> activity.findViewById<View>(R.id.list_area) to false
    }

private fun captureActivePreview(
    activity: Activity,
    previewCache: TabPreviewCache,
    location: FolderLocation?,
    sourceAndCrop: Pair<View?, Boolean>,
) {
    val activeId = location?.activeTabId
    val stamp = location?.activePreviewStamp.orEmpty()
    val (source, centerCrop) = sourceAndCrop
    val visibleSource = source?.takeIf { it.visibility == View.VISIBLE }
    if (activeId != null && stamp.isNotEmpty() && visibleSource != null) {
        previewCache.captureFromView(
            tabId = activeId,
            stamp = stamp,
            source = visibleSource,
            surfaceColor = activity.getColor(R.color.surface),
            centerCrop = centerCrop,
        )
    }
}

internal fun shouldBypassActiveTabSwitch(
    actionType: String,
    targetTabId: String?,
    activeTabId: String?,
): Boolean = actionType == "switch" && activeTabId != null && targetTabId == activeTabId

internal class TabViewCoordinator(
    private val activity: Activity,
    private val textEditor: TextEditorPanel,
    private val imageViewer: ImageViewerPanel,
    private val onVisibilityChanged: (Boolean, Boolean) -> Unit,
) {
    internal val tabCache = TabViewCache()
    internal val previewCache = TabPreviewCache()
    private val contentRectMemory = TabContentRectMemory<Rect>()
    private var location: FolderLocation? = null
    private var pendingDirtyCloseTabId: String? = null
    private var restoredInitialView = false
    internal var currentFolderScrollProvider: (() -> ScopedFolderScroll?)? = null

    fun bind(target: FolderLocation) {
        location = target
        target.previewCache = previewCache
        target.contentRectProvider = { targetViewKind ->
            resolveTargetContentRect(
                activity = activity,
                overlayParent = target.transitionOverlayParent,
                memory = contentRectMemory,
                targetViewKind = targetViewKind,
                activeView = activePreviewSourceView(activity, textEditor, imageViewer).first,
            )
        }
        textEditor.scrollSaver.onSettled = { viewport ->
            val activeId = target.activeTabId
            if (activeId != null && tabCache.getText(activeId) != viewport) {
                tabCache.saveText(activeId, viewport)
                persistCacheToBridge(activity, tabCache)
            }
        }
        target.onTabCountChanged = { count ->
            textEditor.tabCount = count
            imageViewer.tabCount = count
        }
        target.onBeforeOpenOverview = { showOverview ->
            val source = activePreviewSourceView(activity, textEditor, imageViewer)
            val activeKind =
                when {
                    textEditor.isOpen -> "text"
                    imageViewer.isOpen -> "image"
                    else -> "folder"
                }
            resolveTargetContentRect(
                activity = activity,
                overlayParent = target.transitionOverlayParent,
                memory = contentRectMemory,
                targetViewKind = activeKind,
                activeView = source.first,
            )
            captureActivePreview(activity, previewCache, target, source)
            textEditor.flushForTabAction {
                activity.phone.submitRaw(request("folder").put("first", 0).put("visible", 1)) { window ->
                    window?.optJSONObject("navigation")?.let { nav -> target.renderNavigationOnly(nav) }
                    captureActivePreview(activity, previewCache, target, source)
                    showOverview()
                }
            }
        }
        target.onInterceptTabAction = { action -> interceptTabAction(target, action) }
    }

    fun restoreInitialActiveView(navigation: JSONObject) {
        val target = location ?: return
        val liveIds = HashSet<String>()
        val tabsArr = navigation.optJSONArray("tabs")
        if (tabsArr != null) {
            for (i in 0 until tabsArr.length()) {
                val id = tabsArr.optJSONObject(i)?.optString("id").orEmpty()
                if (id.isNotEmpty()) liveIds.add(id)
            }
        }
        if (liveIds.isNotEmpty()) {
            tabCache.retainTabs(liveIds)
        }
        val shouldRestore = !restoredInitialView && !textEditor.isOpen && !imageViewer.isOpen
        restoredInitialView = true
        if (shouldRestore) {
            val activeId = navigation.optString("active", "")
            val view = TabActiveViewData.from(navigation.optJSONObject("activeView"))
            if (activeId.isNotEmpty() && view !is TabActiveViewData.Folder) {
                applyActiveView(target, activeId, view)
            }
        }
    }

    fun persistLifecycleSnapshot(folderPos: FolderPosition?) {
        val activeId = location?.activeTabId
        if (activeId != null && folderPos != null) {
            tabCache.saveFolderScroll(
                activeId,
                ScopedFolderScroll(
                    volumeId = folderPos.volumeId,
                    path = folderPos.path,
                    first = folderPos.first,
                    top = folderPos.top,
                ),
            )
        }
        if (textEditor.isOpen) {
            val viewport = textEditor.scrollSaver.captureNow()
            if (activeId != null && viewport != null) tabCache.saveText(activeId, viewport)
            textEditor.flushForTabAction {
                persistCacheToBridge(activity, tabCache, alsoPersistRuntime = true)
            }
        } else {
            if (activeId != null && imageViewer.isOpen) {
                imageViewer.currentViewport?.let { tabCache.saveImage(activeId, it) }
            }
            persistCacheToBridge(activity, tabCache, alsoPersistRuntime = true)
        }
    }

    fun toggleOverview() {
        location?.toggleOverview()
    }

    fun syncNavigation(navigation: JSONObject) {
        location?.renderNavigationOnly(navigation)
        val activeId = navigation.optString("active", "")
        val view = TabActiveViewData.from(navigation.optJSONObject("activeView"))
        if (activeId.isNotEmpty() && view is TabActiveViewData.Folder) {
            tabCache.clearActiveViewports(activeId)
            persistCacheToBridge(activity, tabCache)
        }
    }

    fun handleHeaderSwipe(direction: String) {
        val target = location ?: return
        interceptTabAction(target, JSONObject().put("type", direction))
    }

    private fun interceptTabAction(
        target: FolderLocation,
        action: JSONObject,
    ): Boolean {
        val kind = action.optString("type")
        if (kind !in TAB_SWITCH_ACTIONS) return false
        when {
            kind == "close" -> handleTabCloseAction(target, action.getString("id"))
            shouldBypassActiveTabSwitch(kind, action.optString("id", ""), target.activeTabId) -> target.dismiss()
            else ->
                detachActiveViewToCache(target.activeTabId) {
                    executeTabNavigation(target, action)
                }
        }
        return true
    }

    private fun handleTabCloseAction(
        target: FolderLocation,
        tabId: String,
    ) {
        val isActive = target.activeTabId == tabId
        val (title, tabDirty) = target.tabInfo(tabId)
        val isDirty = (isActive && textEditor.hasUnsavedChanges) || tabDirty
        val closeAction = JSONObject().put("type", "close").put("id", tabId)
        when {
            isDirty && isActive -> {
                target.dismiss()
                textEditor.promptCloseDirtyTab(title) {
                    tabCache.forgetTab(tabId)
                    previewCache.forget(tabId)
                    persistCacheToBridge(activity, tabCache)
                    executeTabNavigation(target, closeAction)
                }
            }
            isDirty -> {
                pendingDirtyCloseTabId = tabId
                detachActiveViewToCache(target.activeTabId) {
                    executeTabNavigation(target, JSONObject().put("type", "switch").put("id", tabId))
                }
            }
            isActive ->
                detachActiveViewToCache(target.activeTabId) {
                    tabCache.forgetTab(tabId)
                    previewCache.forget(tabId)
                    persistCacheToBridge(activity, tabCache)
                    executeTabNavigation(target, closeAction)
                }
            else -> {
                tabCache.forgetTab(tabId)
                previewCache.forget(tabId)
                persistCacheToBridge(activity, tabCache)
                executeTabNavigation(target, closeAction)
            }
        }
    }

    private fun detachActiveViewToCache(
        tabId: String?,
        onDone: () -> Unit,
    ) {
        captureActivePreview(
            activity,
            previewCache,
            location,
            activePreviewSourceView(activity, textEditor, imageViewer),
        )
        when {
            textEditor.isOpen ->
                textEditor.detachForTabSwitch { saved ->
                    if (tabId != null && saved != null) {
                        tabCache.saveText(tabId, saved)
                        persistCacheToBridge(activity, tabCache)
                    }
                    onDone()
                }
            imageViewer.isOpen -> {
                val saved = imageViewer.detachForTabSwitch()
                if (tabId != null && saved != null) {
                    tabCache.saveImage(tabId, saved)
                    persistCacheToBridge(activity, tabCache)
                }
                onDone()
            }
            else -> {
                val departing = currentFolderScrollProvider?.invoke()
                if (tabId != null && departing != null && tabCache.saveFolderScroll(tabId, departing)) {
                    persistCacheToBridge(activity, tabCache)
                }
                onDone()
            }
        }
    }

    private fun executeTabNavigation(
        target: FolderLocation,
        action: JSONObject,
    ) {
        val kind = action.optString("type")
        val previousActive = target.activeTabId
        val departing =
            if (!textEditor.isOpen && !imageViewer.isOpen) {
                currentFolderScrollProvider?.invoke()
            } else {
                null
            }
        val payload =
            request("navigate")
                .put("action", action)
                .put("first", departing?.first ?: 0)
                .put("top", departing?.top ?: 0)
        activity.phone.submitRaw(payload) { response ->
            val navigation = response?.optJSONObject("navigation")
            if (navigation == null) {
                Toast.makeText(activity, R.string.action_failed, Toast.LENGTH_SHORT).show()
                return@submitRaw
            }
            target.renderNavigationOnly(navigation)
            val activeId = navigation.getString("active")
            if (kind == "close" && previousActive == activeId) return@submitRaw
            if (kind != "close") target.dismiss()
            applyActiveView(target, activeId, TabActiveViewData.from(navigation.optJSONObject("activeView")))
        }
    }

    private fun applyActiveView(
        target: FolderLocation,
        activeId: String,
        view: TabActiveViewData,
    ) {
        when (view) {
            is TabActiveViewData.Folder -> onVisibilityChanged(false, true)
            is TabActiveViewData.TextEditor -> {
                val pendingClose = pendingDirtyCloseTabId == activeId
                if (pendingClose) pendingDirtyCloseTabId = null
                textEditor.open(view.path, tabView = view, saved = tabCache.getText(activeId)) {
                    if (pendingClose) {
                        val (title, _) = target.tabInfo(activeId)
                        textEditor.promptCloseDirtyTab(title) {
                            tabCache.forgetTab(activeId)
                            previewCache.forget(activeId)
                            persistCacheToBridge(activity, tabCache)
                            executeTabNavigation(target, JSONObject().put("type", "close").put("id", activeId))
                        }
                    }
                }
            }
            is TabActiveViewData.ImageViewer -> imageViewer.open(view.path, tabCache.getImage(activeId))
        }
    }

    private companion object {
        val TAB_SWITCH_ACTIONS = setOf("switch", "new", "restore", "next", "previous", "close")
    }
}

internal fun attachHeaderTabSwipe(
    bar: View,
    canSwipe: () -> Boolean,
    onSwipeDirection: (String) -> Unit,
) {
    val slop = ViewConfiguration.get(bar.context).scaledTouchSlop
    val minDistance = bar.resources.getDimensionPixelSize(R.dimen.target)
    var downX = 0f
    var downY = 0f
    var active = false
    bar.setOnTouchListener { _, event ->
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                downX = event.x
                downY = event.y
                active = canSwipe()
                false
            }
            MotionEvent.ACTION_UP -> {
                if (active) {
                    val dx = event.x - downX
                    val dy = event.y - downY
                    active = false
                    if (abs(dx) >= maxOf(minDistance, slop * 2) && abs(dx) > abs(dy) * 2) {
                        onSwipeDirection(if (dx < 0) "next" else "previous")
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
            MotionEvent.ACTION_CANCEL -> {
                active = false
                false
            }
            else -> false
        }
    }
}
