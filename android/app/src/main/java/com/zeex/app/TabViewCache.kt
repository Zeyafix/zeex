package com.zeex.app

import android.app.Activity
import android.view.MotionEvent
import android.view.View
import android.view.ViewConfiguration
import android.widget.Toast
import org.json.JSONObject
import kotlin.math.abs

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

internal data class SavedImageViewport(
    val path: String,
    val zoomFactor: Float,
    val transX: Float,
    val transY: Float,
    val rotatedOnDisk: Boolean,
)

internal class TabViewCache {
    private val textViewports = HashMap<String, SavedTextViewport>()
    private val imageViewports = HashMap<String, SavedImageViewport>()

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

    fun forgetTab(tabId: String) {
        textViewports.remove(tabId)
        imageViewports.remove(tabId)
    }

    fun clear() {
        textViewports.clear()
        imageViewports.clear()
    }
}

internal class TabViewCoordinator(
    private val activity: Activity,
    private val textEditor: TextEditorPanel,
    private val imageViewer: ImageViewerPanel,
    private val onVisibilityChanged: (Boolean, Boolean) -> Unit,
) {
    private val tabCache = TabViewCache()
    private var location: FolderLocation? = null
    private var pendingDirtyCloseTabId: String? = null

    fun bind(target: FolderLocation) {
        location = target
        target.onTabCountChanged = { count ->
            textEditor.tabCount = count
            imageViewer.tabCount = count
        }
        target.onBeforeOpenOverview = { showOverview ->
            textEditor.flushForTabAction {
                activity.phone.submitRaw(request("folder").put("first", 0).put("visible", 1)) { window ->
                    window?.optJSONObject("navigation")?.let { nav -> target.renderNavigationOnly(nav) }
                    showOverview()
                }
            }
        }
        target.onInterceptTabAction = { action -> interceptTabAction(target, action) }
    }

    fun toggleOverview() {
        location?.toggleOverview()
    }

    fun syncNavigation(navigation: JSONObject) {
        location?.renderNavigationOnly(navigation)
    }

    fun handleHeaderSwipe(direction: String) {
        val target = location ?: return
        interceptTabAction(target, JSONObject().put("type", direction))
    }

    fun clear() {
        tabCache.clear()
    }

    private fun interceptTabAction(
        target: FolderLocation,
        action: JSONObject,
    ): Boolean {
        val kind = action.optString("type")
        if (kind !in TAB_SWITCH_ACTIONS) return false
        if (kind == "close") {
            handleTabCloseAction(target, action.getString("id"))
        } else {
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
                    executeTabNavigation(target, closeAction)
                }
            else -> {
                tabCache.forgetTab(tabId)
                executeTabNavigation(target, closeAction)
            }
        }
    }

    private fun detachActiveViewToCache(
        tabId: String?,
        onDone: () -> Unit,
    ) {
        when {
            textEditor.isOpen ->
                textEditor.detachForTabSwitch { saved ->
                    if (tabId != null && saved != null) tabCache.saveText(tabId, saved)
                    onDone()
                }
            imageViewer.isOpen -> {
                val saved = imageViewer.detachForTabSwitch()
                if (tabId != null && saved != null) tabCache.saveImage(tabId, saved)
                onDone()
            }
            else -> onDone()
        }
    }

    private fun executeTabNavigation(
        target: FolderLocation,
        action: JSONObject,
    ) {
        val kind = action.optString("type")
        val previousActive = target.activeTabId
        val payload = request("navigate").put("action", action).put("first", 0)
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
