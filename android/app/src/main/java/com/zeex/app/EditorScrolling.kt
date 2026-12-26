package com.zeex.app

import android.animation.ValueAnimator
import android.app.Activity
import android.app.AlertDialog
import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Rect
import android.graphics.RectF
import android.os.Bundle
import android.util.AttributeSet
import android.view.MotionEvent
import android.view.VelocityTracker
import android.view.View
import android.view.ViewConfiguration
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.EditText
import android.widget.OverScroller
import kotlin.math.abs
import kotlin.math.roundToInt

private const val MIN_THUMB_DP = 40f
private const val TRACK_PADDING_DP = 6f
private const val IDLE_THUMB_WIDTH_DP = 4f
private const val ACTIVE_THUMB_WIDTH_DP = 8f
private const val END_MARGIN_DP = 4f
private const val IDLE_ALPHA = 135
private const val ACTIVE_ALPHA = 245
private const val VELOCITY_UNITS_MS = 1000
private const val PERCENT_MAX = 100
private const val PAGE_SCROLL_FRACTION = 0.8f
private const val MAX_EXCLUSION_HEIGHT_DP = 180f

internal data class ScrollbarTrack(
    val top: Float,
    val height: Float,
    val minThumbPx: Float,
)

internal data class EditorThumbGeometry(
    val visible: Boolean,
    val thumbTop: Float,
    val thumbHeight: Float,
    val maxScroll: Int,
)

internal fun computeEditorThumbGeometry(
    scrollY: Int,
    viewportHeight: Int,
    contentHeight: Int,
    track: ScrollbarTrack,
): EditorThumbGeometry {
    val maxScroll = (contentHeight - viewportHeight).coerceAtLeast(0)
    val canShow = maxScroll > 0 && viewportHeight > 0 && track.height > 0f
    return if (!canShow) {
        EditorThumbGeometry(visible = false, thumbTop = track.top, thumbHeight = 0f, maxScroll = 0)
    } else {
        val ratio = (viewportHeight.toFloat() / contentHeight.toFloat()).coerceIn(0f, 1f)
        val clampedMin = track.minThumbPx.coerceAtLeast(1f).coerceAtMost(track.height)
        val thumbHeight = (track.height * ratio).coerceIn(clampedMin, track.height)
        val travel = (track.height - thumbHeight).coerceAtLeast(0f)
        val fraction = (scrollY.coerceIn(0, maxScroll).toFloat() / maxScroll.toFloat()).coerceIn(0f, 1f)
        EditorThumbGeometry(
            visible = true,
            thumbTop = track.top + fraction * travel,
            thumbHeight = thumbHeight,
            maxScroll = maxScroll,
        )
    }
}

internal fun mapDragYToScrollY(
    touchY: Float,
    track: ScrollbarTrack,
    thumbHeight: Float,
    grabOffset: Float,
    maxScroll: Int,
): Int {
    val travel = (track.height - thumbHeight).coerceAtLeast(0f)
    return if (travel <= 0f || maxScroll <= 0) {
        0
    } else {
        val desiredTop = (touchY - track.top - grabOffset).coerceIn(0f, travel)
        ((desiredTop / travel) * maxScroll.toFloat()).roundToInt().coerceIn(0, maxScroll)
    }
}

private fun colorWithAlpha(
    color: Int,
    alpha: Int,
): Int = Color.argb(alpha, Color.red(color), Color.green(color), Color.blue(color))

class InertialEditText(
    context: Context,
    attrs: AttributeSet,
) : EditText(context, attrs) {
    internal var onViewportChanged: (() -> Unit)? = null

    internal val contentHeightPx: Int
        get() = (layout?.height ?: 0) + totalPaddingTop + totalPaddingBottom

    internal val maxScrollY: Int
        get() = (contentHeightPx - height).coerceAtLeast(0)

    private val scroller = OverScroller(context)
    private val config = ViewConfiguration.get(context)
    private val touchSlop = config.scaledTouchSlop
    private val minFlingVelocity = config.scaledMinimumFlingVelocity
    private val maxFlingVelocity = config.scaledMaximumFlingVelocity
    private var velocityTracker: VelocityTracker? = null
    private var downX = 0f
    private var downY = 0f
    private var draggingVertically = false

    internal fun abortFling() {
        if (!scroller.isFinished) {
            scroller.abortAnimation()
        }
    }

    internal fun scrollToClamped(targetY: Int) {
        abortFling()
        val clamped = targetY.coerceIn(0, maxScrollY)
        if (clamped != scrollY) {
            scrollTo(scrollX, clamped)
        }
        onViewportChanged?.invoke()
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        trackVelocity(event)
        val handled = super.onTouchEvent(event)
        if (event.actionMasked == MotionEvent.ACTION_UP) {
            triggerFlingIfEligible()
        } else if (event.actionMasked == MotionEvent.ACTION_CANCEL) {
            releaseVelocityTracker()
        }
        return handled
    }

    override fun computeScroll() {
        super.computeScroll()
        if (scroller.computeScrollOffset()) {
            val targetY = scroller.currY.coerceIn(0, maxScrollY)
            if (targetY != scrollY) {
                scrollTo(scrollX, targetY)
            }
            if (!scroller.isFinished) {
                postInvalidateOnAnimation()
            }
        }
    }

    override fun onScrollChanged(
        horiz: Int,
        vert: Int,
        oldHoriz: Int,
        oldVert: Int,
    ) {
        super.onScrollChanged(horiz, vert, oldHoriz, oldVert)
        onViewportChanged?.invoke()
    }

    override fun onSizeChanged(
        w: Int,
        h: Int,
        oldw: Int,
        oldh: Int,
    ) {
        super.onSizeChanged(w, h, oldw, oldh)
        post {
            val max = maxScrollY
            if (scrollY > max) scrollTo(scrollX, max)
            onViewportChanged?.invoke()
        }
    }

    private fun trackVelocity(event: MotionEvent) {
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                abortFling()
                downX = event.x
                downY = event.y
                draggingVertically = false
                velocityTracker?.recycle()
                velocityTracker = VelocityTracker.obtain().also { it.addMovement(event) }
            }
            MotionEvent.ACTION_MOVE -> {
                velocityTracker?.addMovement(event)
                val dy = abs(event.y - downY)
                val dx = abs(event.x - downX)
                if (dy > touchSlop && dy > dx) {
                    draggingVertically = true
                }
            }
            MotionEvent.ACTION_UP -> velocityTracker?.addMovement(event)
        }
    }

    private fun triggerFlingIfEligible() {
        val tracker = velocityTracker
        velocityTracker = null
        val wasDragging = draggingVertically
        draggingVertically = false
        if (tracker == null) return
        tracker.computeCurrentVelocity(VELOCITY_UNITS_MS, maxFlingVelocity.toFloat())
        val velocityY = -tracker.yVelocity
        tracker.recycle()
        val maxScroll = maxScrollY
        val canFling = wasDragging && maxScroll > 0 && ValueAnimator.areAnimatorsEnabled()
        if (canFling && abs(velocityY) >= minFlingVelocity) {
            scroller.fling(scrollX, scrollY, 0, velocityY.roundToInt(), 0, 0, 0, maxScroll)
            postInvalidateOnAnimation()
        }
    }

    private fun releaseVelocityTracker() {
        draggingVertically = false
        velocityTracker?.recycle()
        velocityTracker = null
    }
}

class EditorScrollbarView(
    context: Context,
    attrs: AttributeSet,
) : View(context, attrs) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val thumbRect = RectF()
    private val exclusionRect = Rect()
    private var editor: InertialEditText? = null
    private var idleColor = Color.GRAY
    private var activeColor = Color.DKGRAY
    private var dragging = false
    private var grabOffset = 0f
    private var geometry = EditorThumbGeometry(false, 0f, 0f, 0)

    init {
        isFocusable = true
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_YES
        setOnApplyWindowInsetsListener { view, insets ->
            val rightInset = insets.getInsets(WindowInsets.Type.systemGestures()).right
            val params = view.layoutParams as? ViewGroup.MarginLayoutParams
            if (params != null && params.marginEnd != rightInset) {
                params.marginEnd = rightInset
                view.layoutParams = params
            }
            insets
        }
    }

    private val currentTrack: ScrollbarTrack
        get() {
            val density = resources.displayMetrics.density
            val pad = TRACK_PADDING_DP * density
            val effectiveHeight = if (height > 0) height else editor?.height ?: 0
            val trackHeight = (effectiveHeight.toFloat() - pad * 2f).coerceAtLeast(0f)
            return ScrollbarTrack(top = pad, height = trackHeight, minThumbPx = MIN_THUMB_DP * density)
        }

    internal fun attach(target: InertialEditText) {
        editor = target
        target.onViewportChanged = { sync() }
        sync()
    }

    internal fun applyStyle(style: RowStyle) {
        idleColor = colorWithAlpha(style.muted, IDLE_ALPHA)
        activeColor = colorWithAlpha(style.action, ACTIVE_ALPHA)
        invalidate()
    }

    internal fun sync() {
        val target = editor ?: return
        geometry =
            computeEditorThumbGeometry(
                scrollY = target.scrollY,
                viewportHeight = target.height,
                contentHeight = target.contentHeightPx,
                track = currentTrack,
            )
        val wasVisible = visibility == VISIBLE
        val shouldShow = geometry.visible && target.visibility == VISIBLE
        show(shouldShow)
        if (shouldShow && !wasVisible) {
            requestApplyInsets()
        }
        if (shouldShow) {
            val pct =
                if (geometry.maxScroll > 0) {
                    ((target.scrollY.toFloat() / geometry.maxScroll.toFloat()) * PERCENT_MAX)
                        .roundToInt()
                        .coerceIn(0, PERCENT_MAX)
                } else {
                    0
                }
            contentDescription = context.getString(R.string.editor_scrollbar_description, pct)
            updateGestureExclusion()
            invalidate()
        } else {
            systemGestureExclusionRects = emptyList()
        }
    }

    override fun onSizeChanged(
        w: Int,
        h: Int,
        oldw: Int,
        oldh: Int,
    ) {
        super.onSizeChanged(w, h, oldw, oldh)
        sync()
    }

    override fun onDraw(canvas: Canvas) {
        if (!geometry.visible) return
        val density = resources.displayMetrics.density
        val thumbW = (if (dragging) ACTIVE_THUMB_WIDTH_DP else IDLE_THUMB_WIDTH_DP) * density
        val right = (width.toFloat() - END_MARGIN_DP * density).coerceAtLeast(thumbW)
        val left = (right - thumbW).coerceAtLeast(0f)
        thumbRect.set(left, geometry.thumbTop, right, geometry.thumbTop + geometry.thumbHeight)
        paint.color = if (dragging) activeColor else idleColor
        val radius = thumbW / 2f
        canvas.drawRoundRect(thumbRect, radius, radius, paint)
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        val target = editor
        return if (target == null || !geometry.visible) {
            false
        } else {
            handleThumbTouch(target, event)
        }
    }

    override fun performClick(): Boolean = super.performClick()

    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        val target = editor
        if (geometry.visible && target != null) {
            if (target.scrollY > 0) {
                info.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_SCROLL_BACKWARD)
            }
            if (target.scrollY < geometry.maxScroll) {
                info.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_SCROLL_FORWARD)
            }
        }
    }

    override fun performAccessibilityAction(
        action: Int,
        arguments: Bundle?,
    ): Boolean {
        val target = editor
        val step =
            if (target != null) {
                (target.height * PAGE_SCROLL_FRACTION).roundToInt().coerceAtLeast(1)
            } else {
                0
            }
        return when {
            target != null && action == AccessibilityNodeInfo.ACTION_SCROLL_FORWARD -> {
                target.scrollToClamped(target.scrollY + step)
                true
            }
            target != null && action == AccessibilityNodeInfo.ACTION_SCROLL_BACKWARD -> {
                target.scrollToClamped(target.scrollY - step)
                true
            }
            else -> super.performAccessibilityAction(action, arguments)
        }
    }

    private fun handleThumbTouch(
        target: InertialEditText,
        event: MotionEvent,
    ): Boolean {
        val track = currentTrack
        return when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                parent?.requestDisallowInterceptTouchEvent(true)
                target.abortFling()
                dragging = true
                val thumbBottom = geometry.thumbTop + geometry.thumbHeight
                val hitThumb = event.y >= geometry.thumbTop && event.y <= thumbBottom
                grabOffset = if (hitThumb) event.y - geometry.thumbTop else geometry.thumbHeight / 2f
                val nextY = mapDragYToScrollY(event.y, track, geometry.thumbHeight, grabOffset, geometry.maxScroll)
                target.scrollToClamped(nextY)
                invalidate()
                true
            }
            MotionEvent.ACTION_MOVE -> {
                val nextY = mapDragYToScrollY(event.y, track, geometry.thumbHeight, grabOffset, geometry.maxScroll)
                target.scrollToClamped(nextY)
                true
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                dragging = false
                parent?.requestDisallowInterceptTouchEvent(false)
                performClick()
                invalidate()
                true
            }
            else -> false
        }
    }

    private fun updateGestureExclusion() {
        val maxHeight = (MAX_EXCLUSION_HEIGHT_DP * resources.displayMetrics.density).roundToInt()
        val halfHeight = (geometry.thumbHeight.roundToInt().coerceAtMost(maxHeight) / 2).coerceAtLeast(1)
        val centerY = (geometry.thumbTop + geometry.thumbHeight / 2f).roundToInt()
        val top = (centerY - halfHeight).coerceIn(0, height)
        val bottom = (centerY + halfHeight).coerceIn(top, height)
        exclusionRect.set(0, top, width, bottom)
        systemGestureExclusionRects = listOf(exclusionRect)
    }
}

internal class TextEditorDialogs(
    private val activity: Activity,
) {
    private var active: AlertDialog? = null

    fun dismiss() {
        active?.dismiss()
        active = null
    }

    fun confirmUnsaved(
        fileName: String,
        onSave: () -> Unit,
        onDiscard: () -> Unit,
    ) {
        dismiss()
        active =
            AlertDialog
                .Builder(activity)
                .setTitle(R.string.unsaved_changes_title)
                .setMessage(activity.getString(R.string.unsaved_changes_body, fileName))
                .setPositiveButton(R.string.save_file_action) { _, _ -> onSave() }
                .setNeutralButton(R.string.discard_action) { _, _ -> onDiscard() }
                .setNegativeButton(R.string.cancel_action, null)
                .show()
    }

    fun showExternalConflict(
        fileName: String,
        deleted: Boolean,
        onOverwrite: () -> Unit,
        onReload: () -> Unit,
    ) {
        dismiss()
        val messageRes =
            if (deleted) R.string.external_conflict_deleted else R.string.external_conflict_modified
        val builder =
            AlertDialog
                .Builder(activity)
                .setTitle(R.string.external_conflict_title)
                .setMessage(activity.getString(messageRes, fileName))
                .setPositiveButton(R.string.overwrite_file_action) { _, _ -> onOverwrite() }
                .setNegativeButton(R.string.cancel_action, null)
        if (!deleted) {
            builder.setNeutralButton(R.string.reload_file_action) { _, _ -> onReload() }
        }
        active = builder.show()
    }
}
