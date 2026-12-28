package com.zeex.app

import android.animation.ValueAnimator
import android.app.Activity
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Matrix
import android.graphics.Paint
import android.graphics.RectF
import android.util.AttributeSet
import android.view.GestureDetector
import android.view.MotionEvent
import android.view.ScaleGestureDetector
import android.view.View
import android.view.ViewConfiguration
import android.view.WindowInsets
import android.widget.Button
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import org.json.JSONObject
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.abs
import kotlin.math.roundToInt

private class CanvasTransform {
    private val baseMatrix = Matrix()
    private val userMatrix = Matrix()
    val drawMatrix = Matrix()
    private val mappedBounds = RectF()
    private val matrixValues = FloatArray(MATRIX_VALUES_COUNT)
    private var viewportW = 0
    private var viewportH = 0

    var zoomFactor = 1f
        private set

    fun setViewport(
        width: Int,
        height: Int,
        bitmap: Bitmap?,
    ) {
        viewportW = width
        viewportH = height
        recomputeBase(bitmap)
    }

    fun reset(bitmap: Bitmap?) {
        userMatrix.reset()
        zoomFactor = 1f
        recomputeBase(bitmap)
    }

    fun captureUserTransform(): Triple<Float, Float, Float> {
        userMatrix.getValues(matrixValues)
        return Triple(
            zoomFactor,
            matrixValues[Matrix.MTRANS_X],
            matrixValues[Matrix.MTRANS_Y],
        )
    }

    fun restoreUserTransform(
        zoom: Float,
        transX: Float,
        transY: Float,
        bitmap: Bitmap?,
    ) {
        userMatrix.reset()
        val clamped = zoom.coerceIn(MIN_ZOOM, MAX_ZOOM)
        if (clamped > MIN_ZOOM) {
            userMatrix.postScale(clamped, clamped)
            userMatrix.postTranslate(transX, transY)
        }
        zoomFactor = clamped
        clampAndCompose(bitmap)
    }

    fun scale(
        factor: Float,
        focusX: Float,
        focusY: Float,
        bitmap: Bitmap?,
    ) {
        val target = (zoomFactor * factor).coerceIn(MIN_ZOOM, MAX_ZOOM)
        val delta = target / zoomFactor
        zoomFactor = target
        userMatrix.postScale(delta, delta, focusX, focusY)
        clampAndCompose(bitmap)
    }

    fun translate(
        dx: Float,
        dy: Float,
        bitmap: Bitmap?,
    ) {
        userMatrix.postTranslate(dx, dy)
        clampAndCompose(bitmap)
    }

    private fun recomputeBase(bitmap: Bitmap?) {
        baseMatrix.reset()
        if (bitmap != null && viewportW > 0 && viewportH > 0) {
            val fit = minOf(viewportW.toFloat() / bitmap.width, viewportH.toFloat() / bitmap.height)
            val dx = (viewportW - bitmap.width * fit) / HALF_DIVISOR
            val dy = (viewportH - bitmap.height * fit) / HALF_DIVISOR
            baseMatrix.postScale(fit, fit)
            baseMatrix.postTranslate(dx, dy)
        }
        clampAndCompose(bitmap)
    }

    private fun clampAndCompose(bitmap: Bitmap?) {
        if (bitmap == null || viewportW <= 0 || viewportH <= 0) {
            drawMatrix.set(baseMatrix)
            return
        }
        drawMatrix.set(baseMatrix)
        drawMatrix.postConcat(userMatrix)
        mappedBounds.set(0f, 0f, bitmap.width.toFloat(), bitmap.height.toFloat())
        drawMatrix.mapRect(mappedBounds)
        val adjustX = clampAxis(mappedBounds.left, mappedBounds.right, viewportW.toFloat())
        val adjustY = clampAxis(mappedBounds.top, mappedBounds.bottom, viewportH.toFloat())
        if (adjustX != 0f || adjustY != 0f) {
            userMatrix.postTranslate(adjustX, adjustY)
            drawMatrix.set(baseMatrix)
            drawMatrix.postConcat(userMatrix)
        }
        userMatrix.getValues(matrixValues)
        zoomFactor = matrixValues[Matrix.MSCALE_X].coerceIn(MIN_ZOOM, MAX_ZOOM)
    }

    private fun clampAxis(
        start: Float,
        end: Float,
        viewport: Float,
    ): Float {
        val contentSize = end - start
        return when {
            contentSize <= viewport -> (viewport - contentSize) / HALF_DIVISOR - start
            start > 0f -> -start
            end < viewport -> viewport - end
            else -> 0f
        }
    }

    private companion object {
        const val MIN_ZOOM = 1f
        const val MAX_ZOOM = 8f
        const val HALF_DIVISOR = 2f
        const val MATRIX_VALUES_COUNT = 9
    }
}

private fun cancelGestureDetector(
    detector: GestureDetector,
    source: MotionEvent,
) {
    val cancelEvent = MotionEvent.obtain(source)
    cancelEvent.action = MotionEvent.ACTION_CANCEL
    detector.onTouchEvent(cancelEvent)
    cancelEvent.recycle()
}

private fun buildEdgeTapQuery(
    view: View,
    x: Float,
    insets: Pair<Int, Int>,
): EdgeTapQuery =
    EdgeTapQuery(
        x = x,
        width = view.width,
        leftInset = insets.first,
        rightInset = insets.second,
        minZonePx = view.resources.getDimensionPixelSize(R.dimen.target).toFloat(),
    )

class ImageCanvasView(
    context: Context,
    attrs: AttributeSet,
) : View(context, attrs) {
    internal var onZoomChanged: ((Int) -> Unit)? = null
    internal var onEdgeTap: ((String, Float) -> Unit)? = null
    internal var gestureInsets: Pair<Int, Int> = 0 to 0
    internal val edgeFeedback = EdgeTapFeedbackHost(this)

    private val bitmapPaint = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG)
    private val transform = CanvasTransform()
    private val edgeTapRecognizer = EdgeTapRecognizer()
    private val touchSlopPx = ViewConfiguration.get(context).scaledTouchSlop.toFloat()
    private var bitmap: Bitmap? = null
    private var lastTouchX = 0f
    private var lastTouchY = 0f
    private var dragging = false

    private val scaleDetector =
        ScaleGestureDetector(
            context,
            object : ScaleGestureDetector.SimpleOnScaleGestureListener() {
                override fun onScale(detector: ScaleGestureDetector): Boolean {
                    edgeFeedback.clear()
                    transform.scale(detector.scaleFactor, detector.focusX, detector.focusY, bitmap)
                    notifyZoom()
                    invalidate()
                    return true
                }
            },
        )

    private val gestureDetector =
        GestureDetector(
            context,
            object : GestureDetector.SimpleOnGestureListener() {
                override fun onDoubleTap(event: MotionEvent): Boolean {
                    val isUnzoomedEdge =
                        classifyEdgeTap(
                            query = buildEdgeTapQuery(this@ImageCanvasView, event.x, gestureInsets),
                            zoomFactor = transform.zoomFactor,
                            isDragging = dragging || scaleDetector.isInProgress,
                        ) != null
                    if (isUnzoomedEdge) {
                        return false
                    }
                    if (transform.zoomFactor > ZOOM_EPSILON) {
                        resetZoom()
                    } else {
                        transform.scale(
                            DOUBLE_TAP_ZOOM / transform.zoomFactor,
                            event.x,
                            event.y,
                            bitmap,
                        )
                        notifyZoom()
                        invalidate()
                    }
                    return true
                }
            },
        )

    init {
        isFocusable = true
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_YES
    }

    internal fun setBitmap(next: Bitmap?) {
        val previous = bitmap
        bitmap = next
        if (next == null) {
            edgeFeedback.clear()
        }
        if (previous != null && previous !== next && !previous.isRecycled) {
            previous.recycle()
        }
        transform.reset(bitmap)
        notifyZoom()
        invalidate()
    }

    internal fun updateBitmapPixels(
        bytes: ByteArray,
        offset: Int,
        length: Int,
    ) {
        val current = bitmap ?: return
        if (current.isRecycled) return
        current.copyPixelsFromBuffer(ByteBuffer.wrap(bytes, offset, length))
        invalidate()
    }

    internal fun resetZoom() {
        edgeFeedback.clear()
        transform.reset(bitmap)
        notifyZoom()
        invalidate()
    }

    internal var userTransform: Triple<Float, Float, Float>
        get() = transform.captureUserTransform()
        set(value) {
            transform.restoreUserTransform(value.first, value.second, value.third, bitmap)
            notifyZoom()
            invalidate()
        }

    override fun onSizeChanged(
        w: Int,
        h: Int,
        oldw: Int,
        oldh: Int,
    ) {
        super.onSizeChanged(w, h, oldw, oldh)
        transform.setViewport(w, h, bitmap)
        invalidate()
    }

    override fun onDraw(canvas: Canvas) {
        val current = bitmap ?: return
        if (current.isRecycled) return
        canvas.drawBitmap(current, transform.drawMatrix, bitmapPaint)
        edgeFeedback.draw(canvas, gestureInsets)
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (bitmap == null) return false
        val scaleHandled = scaleDetector.onTouchEvent(event)
        val edgeDirection = dispatchEdgeTracking(event)
        return if (edgeDirection != null) {
            cancelGestureDetector(gestureDetector, event)
            dragging = false
            performClick()
            onEdgeTap?.invoke(edgeDirection, event.y)
            true
        } else {
            val gestureHandled = gestureDetector.onTouchEvent(event)
            val actionHandled = handleTouchAction(event)
            scaleHandled || gestureHandled || actionHandled || super.onTouchEvent(event)
        }
    }

    private fun dispatchEdgeTracking(event: MotionEvent): String? =
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                edgeTapRecognizer.onDown(event.x, event.y)
                null
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                edgeTapRecognizer.onPointerDown()
                null
            }
            MotionEvent.ACTION_MOVE -> {
                edgeTapRecognizer.onMove(event.x, event.y, touchSlopPx)
                null
            }
            MotionEvent.ACTION_CANCEL -> {
                edgeTapRecognizer.onCancel()
                null
            }
            MotionEvent.ACTION_UP ->
                edgeTapRecognizer.onUp(
                    query = buildEdgeTapQuery(this, event.x, gestureInsets),
                    zoomFactor = transform.zoomFactor,
                    isDraggingOrScaling = dragging || scaleDetector.isInProgress,
                )
            else -> null
        }

    private fun handleTouchAction(event: MotionEvent): Boolean =
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                lastTouchX = event.x
                lastTouchY = event.y
                dragging = transform.zoomFactor > ZOOM_EPSILON
                true
            }
            MotionEvent.ACTION_MOVE -> handleDragMove(event)
            MotionEvent.ACTION_POINTER_UP -> {
                val remaining = if (event.actionIndex == 0) 1 else 0
                if (remaining < event.pointerCount) {
                    lastTouchX = event.getX(remaining)
                    lastTouchY = event.getY(remaining)
                }
                false
            }
            MotionEvent.ACTION_UP -> {
                if (!dragging) performClick()
                dragging = false
                false
            }
            MotionEvent.ACTION_CANCEL -> {
                dragging = false
                false
            }
            else -> false
        }

    private fun handleDragMove(event: MotionEvent): Boolean {
        if (scaleDetector.isInProgress || !dragging || event.pointerCount != 1) return false
        edgeFeedback.clear()
        transform.translate(event.x - lastTouchX, event.y - lastTouchY, bitmap)
        invalidate()
        lastTouchX = event.x
        lastTouchY = event.y
        return true
    }

    override fun performClick(): Boolean = super.performClick()

    private fun notifyZoom() {
        onZoomChanged?.invoke((transform.zoomFactor * PERCENT_SCALE).roundToInt())
    }

    private companion object {
        const val DOUBLE_TAP_ZOOM = 2.5f
        const val ZOOM_EPSILON = 1.02f
        const val PERCENT_SCALE = 100f
    }
}

private class ImageViewerChrome(
    private val activity: Activity,
    private val onBack: () -> Unit,
    private val onTabs: () -> Unit,
    private val onStep: (String) -> Unit,
    private val onRotate: (String) -> Unit,
    private val onResetZoom: () -> Unit,
) {
    val panel: View = activity.findViewById(R.id.image_viewer_panel)
    val bar: View = activity.findViewById(R.id.viewer_bar)
    val title: TextView = activity.findViewById(R.id.viewer_title)
    val subtitle: TextView = activity.findViewById(R.id.viewer_subtitle)
    val canvas: ImageCanvasView = activity.findViewById(R.id.viewer_canvas)
    val progress: View = activity.findViewById(R.id.viewer_progress)
    val errorContainer: View = activity.findViewById(R.id.viewer_error_container)
    val errorTitle: TextView = activity.findViewById(R.id.viewer_error_title)
    val errorMessage: TextView = activity.findViewById(R.id.viewer_error_message)
    val status: TextView = activity.findViewById(R.id.viewer_status)

    private val stage: View = activity.findViewById(R.id.viewer_stage)
    private val backSlot: FrameLayout = activity.findViewById(R.id.viewer_back_slot)
    private val tabsSlot: FrameLayout = activity.findViewById(R.id.viewer_tabs_slot)
    private val actions: LinearLayout = activity.findViewById(R.id.viewer_actions)
    private var tabsButton: TabsIconButton? = null
    private var lastTabCount = 1
    private var prevBtn: ActionIconButton? = null
    private var nextBtn: ActionIconButton? = null
    private var rotateLeftBtn: ActionIconButton? = null
    private var resetZoomBtn: ActionIconButton? = null
    private var rotateRightBtn: ActionIconButton? = null
    private var actionGapPx = 0

    init {
        activity.findViewById<Button>(R.id.viewer_error_back).setOnClickListener { onBack() }
        stage.setOnApplyWindowInsetsListener { _, insets ->
            val gestures = insets.getInsets(WindowInsets.Type.systemGestures())
            canvas.gestureInsets = gestures.left to gestures.right
            insets
        }
    }

    fun updateTabCount(count: Int) {
        lastTabCount = count
        tabsButton?.updateCount(count)
    }

    fun applyStyle(style: RowStyle) {
        canvas.edgeFeedback.style = style
        backSlot.removeAllViews()
        backSlot.addView(
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["arrow_left"].orEmpty(),
                tintColor = style.ink,
                label = activity.getString(R.string.back_to_folder),
                onPress = onBack,
            ),
        )
        tabsSlot.removeAllViews()
        val tabs =
            TabsIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["tabs"].orEmpty(),
                onPress = onTabs,
            ).apply {
                updateCount(lastTabCount)
            }
        tabsButton = tabs
        tabsSlot.addView(tabs)
        buildActionButtons(style)
    }

    private fun makeActionButton(
        style: RowStyle,
        iconKey: String,
        tintColor: Int,
        label: String,
        onPress: () -> Unit,
    ): ActionIconButton =
        ActionIconButton(
            context = activity,
            style = style,
            strokes = style.actionIcons[iconKey].orEmpty(),
            tintColor = tintColor,
            label = label,
            onPress = onPress,
        )

    private fun buildActionButtons(style: RowStyle) {
        actions.removeAllViews()
        val gap = (ACTION_GAP_DP * style.density).roundToInt()
        actionGapPx = gap
        val params: (Int) -> LinearLayout.LayoutParams = { end ->
            LinearLayout.LayoutParams(style.target, style.target).apply { marginEnd = end }
        }
        val prev =
            makeActionButton(
                style = style,
                iconKey = "chevron_left",
                tintColor = style.ink,
                label = activity.getString(R.string.previous_image_action),
                onPress = { onStep("previous") },
            ).apply { layoutParams = params(gap) }
        val left =
            makeActionButton(
                style = style,
                iconKey = "rotate_ccw",
                tintColor = style.action,
                label = activity.getString(R.string.rotate_left_action),
                onPress = { onRotate("left90") },
            ).apply { layoutParams = params(gap) }
        val reset =
            makeActionButton(
                style = style,
                iconKey = "zoom_reset",
                tintColor = style.folderColor,
                label = activity.getString(R.string.reset_zoom_action),
                onPress = onResetZoom,
            ).apply { layoutParams = params(gap) }
        val right =
            makeActionButton(
                style = style,
                iconKey = "rotate_cw",
                tintColor = style.action,
                label = activity.getString(R.string.rotate_right_action),
                onPress = { onRotate("right90") },
            ).apply { layoutParams = params(gap) }
        val next =
            makeActionButton(
                style = style,
                iconKey = "chevron_right",
                tintColor = style.ink,
                label = activity.getString(R.string.next_image_action),
                onPress = { onStep("next") },
            ).apply { layoutParams = params(0) }
        prevBtn = prev
        rotateLeftBtn = left
        resetZoomBtn = reset
        rotateRightBtn = right
        nextBtn = next
        actions.addView(prev)
        actions.addView(left)
        actions.addView(reset)
        actions.addView(right)
        actions.addView(next)
    }

    fun updateSiblings(
        siblings: ImageSiblingState?,
        enabled: Boolean,
    ) {
        prevBtn?.apply {
            contentDescription = formatNavLabel(activity, "previous", siblings)
            setActionEnabled(enabled && siblings?.previousPath != null)
        }
        nextBtn?.apply {
            contentDescription = formatNavLabel(activity, "next", siblings)
            setActionEnabled(enabled && siblings?.nextPath != null)
        }
    }

    fun setControlsEnabled(
        canRotate: Boolean,
        canResetZoom: Boolean,
        showRotate: Boolean = true,
    ) {
        rotateLeftBtn?.show(showRotate)
        rotateRightBtn?.show(showRotate)
        rotateLeftBtn?.setActionEnabled(canRotate && showRotate)
        rotateRightBtn?.setActionEnabled(canRotate && showRotate)
        resetZoomBtn?.apply {
            (layoutParams as? LinearLayout.LayoutParams)?.let { params ->
                if (params.marginEnd != actionGapPx) {
                    params.marginEnd = actionGapPx
                    layoutParams = params
                }
            }
            setActionEnabled(canResetZoom)
        }
    }

    private companion object {
        const val ACTION_GAP_DP = 12f
    }
}

internal class ImageViewerPanel(
    private val activity: Activity,
    private val onVisibilityChanged: (Boolean, Boolean) -> Unit,
    onTabsRequested: () -> Unit,
    private val onNavigationUpdated: (JSONObject) -> Unit,
    onTabSwipe: (String) -> Unit,
) {
    private val chrome: ImageViewerChrome =
        ImageViewerChrome(
            activity = activity,
            onBack = { handleBack() },
            onTabs = onTabsRequested,
            onStep = { direction -> step(direction) },
            onRotate = { direction -> rotate(direction) },
            onResetZoom = { chrome.canvas.resetZoom() },
        )

    private var currentPath: String? = null
    private val stepCoalescer = RapidStepCoalescer()
    private val latestRequestSeq = AtomicLong(0L)
    private var siblings: ImageSiblingState? = null
    private var baseSubtitle: String = ""
    private var readOnly = false
    private var canRotateFormat = false
    private var busy = false
    private var rotatedOnDisk = false
    private var generation = 0L
    private var zoomPercent = DEFAULT_ZOOM_PERCENT
    private var playback: AnimationPlayback? = null
    private var pendingRestore: SavedImageViewport? = null
    var tabCount: Int = 1
        set(value) {
            field = value
            chrome.updateTabCount(value)
        }

    val isOpen: Boolean
        get() = chrome.panel.visibility == View.VISIBLE

    val activePath: String?
        get() = if (isOpen) currentPath else null

    init {
        attachHeaderTabSwipe(chrome.bar, { tabCount > 1 }, onTabSwipe)
        chrome.canvas.onEdgeTap = { direction, tapY ->
            val kind = resolveEdgeTapFeedbackKind(siblings, direction, stepCoalescer.hasPending)
            chrome.canvas.edgeFeedback.show(direction, kind, tapY)
            step(direction)
        }
        chrome.canvas.onZoomChanged = { percent ->
            zoomPercent = percent
            updateSubtitleAndDescription()
            chrome.setControlsEnabled(
                canRotate = !busy && canRotateFormat && !readOnly && baseSubtitle.isNotEmpty(),
                canResetZoom = percent > DEFAULT_ZOOM_PERCENT,
                showRotate = canRotateFormat && !readOnly,
            )
        }
    }

    fun applyStyle(style: RowStyle) = chrome.applyStyle(style)

    fun open(
        path: String,
        saved: SavedImageViewport? = null,
    ) {
        playback?.stop()
        playback = null
        val current = ++generation
        latestRequestSeq.set(current)
        currentPath = path
        stepCoalescer.reset()
        siblings = null
        pendingRestore = saved?.takeIf { it.path == path }
        baseSubtitle = ""
        readOnly = false
        canRotateFormat = false
        rotatedOnDisk = saved?.rotatedOnDisk == true
        zoomPercent = DEFAULT_ZOOM_PERCENT
        busy = true
        chrome.panel.show(true)
        onVisibilityChanged(true, false)
        chrome.title.text = path.substringAfterLast('/')
        chrome.subtitle.text = ""
        chrome.status.show(false)
        chrome.errorContainer.show(false)
        chrome.canvas.setBitmap(null)
        chrome.canvas.show(true)
        chrome.progress.show(true)
        chrome.setControlsEnabled(canRotate = false, canResetZoom = false, showRotate = false)
        chrome.updateSiblings(null, enabled = false)
        val (maxW, maxH) = previewBoundsPx(activity, chrome.canvas)
        val reducedMotion = !ValueAnimator.areAnimatorsEnabled()
        val payload =
            request("image_preview")
                .put("path", path)
                .put("maxWidth", maxW)
                .put("maxHeight", maxH)
                .put("reducedMotion", reducedMotion)
        activity.phone.submitBinary(payload, latestRequestSeq, current) { response ->
            if (current != generation || !isOpen) return@submitBinary
            busy = false
            chrome.progress.show(false)
            response?.json?.optJSONObject("navigation")?.let(onNavigationUpdated)
            applyPreviewResponse(path, response, statusRes = null, reducedMotion = reducedMotion)
        }
    }

    private fun step(direction: String) {
        val coalesced = stepCoalescer.enqueue(currentPath, direction) ?: return
        val current = ++generation
        latestRequestSeq.set(current)
        pendingRestore = null
        if (coalesced.delta == 0) {
            stepCoalescer.reset()
            busy = false
            chrome.progress.show(false)
            chrome.updateSiblings(siblings, enabled = true)
            return
        }
        val effectiveDirection = if (coalesced.delta > 0) "next" else "previous"
        val steps = abs(coalesced.delta)
        busy = true
        val (maxW, maxH) = previewBoundsPx(activity, chrome.canvas)
        val reducedMotion = !ValueAnimator.areAnimatorsEnabled()
        val payload =
            request("step_image")
                .put("path", coalesced.anchorPath)
                .put("direction", effectiveDirection)
                .put("steps", steps)
                .put("maxWidth", maxW)
                .put("maxHeight", maxH)
                .put("reducedMotion", reducedMotion)
        activity.phone.submitBinary(payload, latestRequestSeq, current) { response ->
            if (current != generation || !isOpen) return@submitBinary
            stepCoalescer.reset()
            busy = false
            chrome.progress.show(false)
            val json = response?.json
            if (json != null && json.optBoolean("boundary", false)) {
                val latest = ImageSiblingState.from(json.optJSONObject("siblings"))
                siblings = latest
                chrome.updateSiblings(latest, enabled = true)
                chrome.canvas.edgeFeedback.show(effectiveDirection, EdgeTapFeedbackKind.BOUNDARY, null)
                if (latest != null) {
                    chrome.status.text = formatBoundaryMessage(activity, effectiveDirection, latest)
                    chrome.status.show(true)
                }
                return@submitBinary
            }
            json?.optJSONObject("navigation")?.let(onNavigationUpdated)
            val loadedPath =
                json
                    ?.optJSONObject("meta")
                    ?.optString("relativePath", "")
                    .orEmpty()
                    .ifEmpty { coalesced.anchorPath }
            currentPath = loadedPath
            applyPreviewResponse(loadedPath, response, statusRes = null, reducedMotion = reducedMotion)
        }
    }

    val currentViewport: SavedImageViewport?
        get() {
            val path = currentPath
            return if (!isOpen || path == null) {
                null
            } else {
                val (zoom, tx, ty) = chrome.canvas.userTransform
                SavedImageViewport(
                    path = path,
                    zoomFactor = zoom,
                    transX = tx,
                    transY = ty,
                    rotatedOnDisk = rotatedOnDisk,
                )
            }
        }

    fun detachForTabSwitch(): SavedImageViewport? {
        if (!isOpen) return null
        val path = currentPath
        val (zoom, tx, ty) = chrome.canvas.userTransform
        val saved =
            path?.let {
                SavedImageViewport(
                    path = it,
                    zoomFactor = zoom,
                    transX = tx,
                    transY = ty,
                    rotatedOnDisk = rotatedOnDisk,
                )
            }
        playback?.stop()
        playback = null
        latestRequestSeq.set(++generation)
        busy = false
        currentPath = null
        stepCoalescer.reset()
        siblings = null
        pendingRestore = null
        baseSubtitle = ""
        readOnly = false
        canRotateFormat = false
        rotatedOnDisk = false
        chrome.canvas.setBitmap(null)
        chrome.panel.show(false)
        activity.phone.submit(request("cancel_image_prefetch"))
        return saved
    }

    fun setLifecycleActive(active: Boolean) {
        if (active) {
            if (isOpen && ValueAnimator.areAnimatorsEnabled()) {
                playback?.start()
            }
        } else {
            playback?.pause()
        }
    }

    fun handleBack(): Boolean {
        if (!isOpen) return false
        val refresh = rotatedOnDisk
        playback?.stop()
        playback = null
        latestRequestSeq.set(++generation)
        busy = false
        currentPath = null
        stepCoalescer.reset()
        siblings = null
        pendingRestore = null
        baseSubtitle = ""
        readOnly = false
        canRotateFormat = false
        rotatedOnDisk = false
        chrome.canvas.setBitmap(null)
        chrome.panel.show(false)
        val returnReq = request("navigate").put("action", JSONObject().put("type", "return_to_folder")).put("first", 0)
        activity.phone.submitRaw(returnReq) { response ->
            response?.optJSONObject("navigation")?.let(onNavigationUpdated)
            onVisibilityChanged(false, refresh)
        }
        return true
    }

    fun release() {
        playback?.stop()
        playback = null
        latestRequestSeq.set(++generation)
        busy = false
        currentPath = null
        stepCoalescer.reset()
        siblings = null
        chrome.canvas.setBitmap(null)
        activity.phone.submit(request("cancel_image_prefetch"))
    }

    private fun rotate(direction: String) {
        val path = currentPath ?: return
        if (busy || readOnly || !canRotateFormat) return
        playback?.stop()
        playback = null
        val current = ++generation
        latestRequestSeq.set(current)
        stepCoalescer.reset()
        busy = true
        chrome.progress.show(true)
        chrome.setControlsEnabled(canRotate = false, canResetZoom = false, showRotate = true)
        val (maxW, maxH) = previewBoundsPx(activity, chrome.canvas)
        val payload =
            request("rotate_image")
                .put("path", path)
                .put("direction", direction)
                .put("maxWidth", maxW)
                .put("maxHeight", maxH)
        activity.phone.submitBinary(payload) { response ->
            if (current != generation || !isOpen) return@submitBinary
            busy = false
            chrome.progress.show(false)
            val statusRes =
                if (direction == "left90") R.string.rotated_left_saved else R.string.rotated_right_saved
            if (response == null || response.json.has("error") || response.bytes == null) {
                val detail =
                    response
                        ?.json
                        ?.optString("message", "")
                        .orEmpty()
                        .ifEmpty { activity.getString(R.string.image_rotate_failed) }
                chrome.status.text = detail
                chrome.status.show(true)
                chrome.setControlsEnabled(
                    canRotate = canRotateFormat && !readOnly && baseSubtitle.isNotEmpty(),
                    canResetZoom = zoomPercent > DEFAULT_ZOOM_PERCENT,
                    showRotate = canRotateFormat && !readOnly,
                )
            } else {
                rotatedOnDisk = true
                applyPreviewResponse(path, response, statusRes = statusRes, reducedMotion = false)
            }
        }
    }

    private fun applyPreviewResponse(
        path: String,
        response: NativeBinaryResponse?,
        statusRes: Int?,
        reducedMotion: Boolean,
    ) {
        playback?.stop()
        playback = null
        val fileName = path.substringAfterLast('/')
        val decoded = response?.takeIf { !it.json.has("error") }?.let(::decodePreviewBitmap)
        if (response == null || decoded == null) {
            val detail =
                response
                    ?.json
                    ?.optString("message", "")
                    .orEmpty()
                    .ifEmpty { activity.getString(R.string.image_load_failed) }
            showError(fileName, detail)
            return
        }
        val (bitmap, expectedBytes) = decoded
        val meta = response.json.getJSONObject("meta")
        val nextSiblings = ImageSiblingState.from(response.json.optJSONObject("siblings"))
        siblings = nextSiblings
        chrome.title.text = meta.getString("fileName")
        baseSubtitle = formatImageSubtitle(activity, nextSiblings, meta.getString("subtitle"))
        readOnly = meta.optBoolean("readonly", false)
        canRotateFormat = meta.optBoolean("supportsLosslessRotation", !readOnly)
        val allowRotate = meta.optBoolean("canRotate", canRotateFormat && !readOnly)
        chrome.errorContainer.show(false)
        chrome.canvas.show(true)
        chrome.canvas.setBitmap(bitmap)
        val restore = pendingRestore
        pendingRestore = null
        if (restore != null && restore.path == path && restore.zoomFactor > 1f) {
            chrome.canvas.post {
                if (currentPath == path && isOpen) {
                    chrome.canvas.userTransform = Triple(restore.zoomFactor, restore.transX, restore.transY)
                }
            }
        }
        playback =
            createAnimationPlayback(response, expectedBytes, reducedMotion) { buf, off, len ->
                chrome.canvas.updateBitmapPixels(buf, off, len)
            }?.also { it.start() }
        val message = formatImageStatusBanner(activity, response, meta, statusRes, reducedMotion)
        chrome.status.text = message
        chrome.status.show(message.isNotEmpty())
        updateSubtitleAndDescription()
        chrome.updateSiblings(nextSiblings, enabled = true)
        chrome.setControlsEnabled(canRotate = allowRotate, canResetZoom = false, showRotate = allowRotate)
    }

    private fun showError(
        fileName: String,
        detail: String,
    ) {
        playback?.stop()
        playback = null
        baseSubtitle = ""
        canRotateFormat = false
        chrome.canvas.setBitmap(null)
        chrome.canvas.show(false)
        chrome.status.show(false)
        chrome.subtitle.text = ""
        chrome.errorTitle.text = activity.getString(R.string.cannot_open_image, fileName)
        chrome.errorMessage.text = detail
        chrome.errorContainer.show(true)
        chrome.setControlsEnabled(canRotate = false, canResetZoom = false, showRotate = false)
    }

    private fun updateSubtitleAndDescription() {
        val fileName = currentPath?.substringAfterLast('/').orEmpty()
        if (baseSubtitle.isNotEmpty()) {
            chrome.subtitle.text =
                activity.getString(R.string.viewer_subtitle_zoom, baseSubtitle, zoomPercent)
        }
        chrome.canvas.contentDescription =
            activity.getString(R.string.image_canvas_description, fileName, zoomPercent)
    }

    private companion object {
        const val DEFAULT_ZOOM_PERCENT = 100
    }
}
