package com.zeex.app

import android.graphics.Rect
import android.os.Bundle
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityManager
import android.view.accessibility.AccessibilityNodeInfo
import android.view.accessibility.AccessibilityNodeProvider
import org.json.JSONObject

internal data class RowAccessibilityState(
    val row: BoundRow,
    val geometry: RowGeometry,
    val focusedPart: String?,
)

internal class EntryAccessibilityProvider(
    private val host: View,
    private val style: RowStyle,
    private val readState: () -> RowAccessibilityState?,
    private val onAction: (String, String, JSONObject) -> Unit,
    private val onFocusRequest: (String, String) -> Unit,
) : AccessibilityNodeProvider() {
    private var hoveredVirtualId = HOST_VIEW_ID
    private var accessibilityFocusedId = HOST_VIEW_ID

    fun dispatchHover(event: MotionEvent): Boolean {
        val manager = host.context.getSystemService(AccessibilityManager::class.java)
        val state = readState()
        return if (!manager.isTouchExplorationEnabled || state == null) {
            false
        } else {
            val virtualId = resolveHoverVirtualId(event, state.row, state.geometry)
            if (virtualId != hoveredVirtualId) {
                val previous = hoveredVirtualId
                hoveredVirtualId = virtualId
                sendVirtualEvent(virtualId, AccessibilityEvent.TYPE_VIEW_HOVER_ENTER)
                sendVirtualEvent(previous, AccessibilityEvent.TYPE_VIEW_HOVER_EXIT)
            }
            virtualId != HOST_VIEW_ID
        }
    }

    private fun resolveHoverVirtualId(
        event: MotionEvent,
        item: BoundRow,
        layout: RowGeometry,
    ): Int =
        if (event.actionMasked == MotionEvent.ACTION_HOVER_EXIT) {
            HOST_VIEW_ID
        } else {
            when (layout.hitTest(event.x / style.density, event.y / style.density)) {
                RowGeometry.PART_TOGGLE -> item.toggleVirtualId
                RowGeometry.PART_ROW -> item.rowVirtualId
                else -> HOST_VIEW_ID
            }
        }

    private fun sendVirtualEvent(
        virtualId: Int,
        eventType: Int,
    ) {
        val parentGroup = host.parent as? ViewGroup
        if (virtualId != HOST_VIEW_ID && parentGroup != null) {
            val event = AccessibilityEvent(eventType)
            event.packageName = host.context.packageName
            event.setSource(host, virtualId)
            parentGroup.requestSendAccessibilityEvent(host, event)
        }
    }

    override fun createAccessibilityNodeInfo(virtualViewId: Int): AccessibilityNodeInfo? {
        val state = readState()
        return when {
            state == null -> null
            virtualViewId == HOST_VIEW_ID -> buildHostNode(state.row)
            virtualViewId == state.row.rowVirtualId -> buildVirtualNode(state, isToggle = false)
            virtualViewId == state.row.toggleVirtualId -> buildVirtualNode(state, isToggle = true)
            else -> null
        }
    }

    private fun buildHostNode(item: BoundRow): AccessibilityNodeInfo =
        AccessibilityNodeInfo(host).apply {
            host.onInitializeAccessibilityNodeInfo(this)
            addChild(host, item.rowVirtualId)
            addChild(host, item.toggleVirtualId)
        }

    private fun buildVirtualNode(
        state: RowAccessibilityState,
        isToggle: Boolean,
    ): AccessibilityNodeInfo {
        val item = state.row
        val virtualId = if (isToggle) item.toggleVirtualId else item.rowVirtualId
        val rectDp = if (isToggle) state.geometry.toggleRect else state.geometry.activateRect
        val parentRect = rectDp.toPx(style.density)
        val screenOrigin = IntArray(2)
        host.getLocationOnScreen(screenOrigin)
        val screenRect = Rect(parentRect).apply { offset(screenOrigin[0], screenOrigin[1]) }
        val part = if (isToggle) RowGeometry.PART_TOGGLE else RowGeometry.PART_ROW
        return AccessibilityNodeInfo(host, virtualId).apply {
            packageName = host.context.packageName
            setParent(host)
            uniqueId = if (isToggle) item.toggleStableId else item.rowStableId
            contentDescription = if (isToggle) item.toggleLabel else item.label
            className = if (isToggle) CHECKBOX_CLASS else ROW_CLASS
            isEnabled = true
            isVisibleToUser = true
            isClickable = true
            isFocusable = true
            isFocused = state.focusedPart == part
            isAccessibilityFocused = accessibilityFocusedId == virtualId
            isSelected = item.selected
            applyRoleInfo(this, item, isToggle)
            @Suppress("DEPRECATION")
            setBoundsInParent(parentRect)
            setBoundsInScreen(screenRect)
            addVirtualActions(this, virtualId)
        }
    }

    @Suppress("DEPRECATION")
    private fun applyRoleInfo(
        info: AccessibilityNodeInfo,
        item: BoundRow,
        isToggle: Boolean,
    ) {
        if (isToggle) {
            info.isCheckable = true
            info.isChecked = item.selected
        } else {
            info.collectionItemInfo =
                AccessibilityNodeInfo.CollectionItemInfo
                    .Builder()
                    .setRowIndex(item.index)
                    .setRowSpan(1)
                    .setColumnIndex(0)
                    .setColumnSpan(1)
                    .setSelected(item.selected)
                    .build()
        }
    }

    private fun addVirtualActions(
        info: AccessibilityNodeInfo,
        virtualId: Int,
    ) {
        info.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_CLICK)
        info.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_FOCUS)
        info.addAction(
            if (accessibilityFocusedId == virtualId) {
                AccessibilityNodeInfo.AccessibilityAction.ACTION_CLEAR_ACCESSIBILITY_FOCUS
            } else {
                AccessibilityNodeInfo.AccessibilityAction.ACTION_ACCESSIBILITY_FOCUS
            },
        )
    }

    override fun performAction(
        virtualViewId: Int,
        action: Int,
        arguments: Bundle?,
    ): Boolean {
        val item = readState()?.row
        val part =
            when {
                item == null -> null
                virtualViewId == item.rowVirtualId -> RowGeometry.PART_ROW
                virtualViewId == item.toggleVirtualId -> RowGeometry.PART_TOGGLE
                else -> null
            }
        return when {
            virtualViewId == HOST_VIEW_ID -> host.performAccessibilityAction(action, arguments)
            item == null || part == null -> false
            else -> dispatchVirtualAction(item, part, virtualViewId, action)
        }
    }

    private fun dispatchVirtualAction(
        item: BoundRow,
        part: String,
        virtualViewId: Int,
        action: Int,
    ): Boolean =
        when (action) {
            AccessibilityNodeInfo.ACTION_CLICK -> {
                val payload = if (part == RowGeometry.PART_TOGGLE) item.toggle else item.activate
                onAction(item.path, part, payload)
                sendVirtualEvent(virtualViewId, AccessibilityEvent.TYPE_VIEW_CLICKED)
                true
            }
            AccessibilityNodeInfo.ACTION_FOCUS -> {
                onFocusRequest(item.path, part)
                sendVirtualEvent(virtualViewId, AccessibilityEvent.TYPE_VIEW_FOCUSED)
                true
            }
            AccessibilityNodeInfo.ACTION_ACCESSIBILITY_FOCUS -> {
                accessibilityFocusedId = virtualViewId
                host.invalidate()
                sendVirtualEvent(virtualViewId, AccessibilityEvent.TYPE_VIEW_ACCESSIBILITY_FOCUSED)
                true
            }
            AccessibilityNodeInfo.ACTION_CLEAR_ACCESSIBILITY_FOCUS -> {
                clearAccessibilityFocus(virtualViewId)
                true
            }
            else -> false
        }

    private fun clearAccessibilityFocus(virtualViewId: Int) {
        if (accessibilityFocusedId == virtualViewId) {
            accessibilityFocusedId = HOST_VIEW_ID
            host.invalidate()
            sendVirtualEvent(
                virtualViewId,
                AccessibilityEvent.TYPE_VIEW_ACCESSIBILITY_FOCUS_CLEARED,
            )
        }
    }

    private companion object {
        const val CHECKBOX_CLASS = "android.widget.CheckBox"
        const val ROW_CLASS = "android.view.View"
    }
}
