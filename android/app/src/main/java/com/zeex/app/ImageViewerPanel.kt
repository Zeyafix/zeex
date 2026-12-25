package com.zeex.app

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
import android.widget.Button
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import java.nio.ByteBuffer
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

class ImageCanvasView(
    context: Context,
    attrs: AttributeSet,
) : View(context, attrs) {
    internal var onZoomChanged: ((Int) -> Unit)? = null

    private val bitmapPaint = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG)
    private val transform = CanvasTransform()
    private var bitmap: Bitmap? = null
    private var lastTouchX = 0f
    private var lastTouchY = 0f
    private var dragging = false

    private val scaleDetector =
        ScaleGestureDetector(
            context,
            object : ScaleGestureDetector.SimpleOnScaleGestureListener() {
                override fun onScale(detector: ScaleGestureDetector): Boolean {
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
        if (previous != null && previous !== next && !previous.isRecycled) {
            previous.recycle()
        }
        transform.reset(bitmap)
        notifyZoom()
        invalidate()
    }

    internal fun resetZoom() {
        transform.reset(bitmap)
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
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (bitmap == null) return false
        var handled = scaleDetector.onTouchEvent(event)
        handled = gestureDetector.onTouchEvent(event) || handled
        handled = handleTouchAction(event) || handled
        return handled || super.onTouchEvent(event)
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
    private val onRotateLeft: () -> Unit,
    private val onResetZoom: () -> Unit,
    private val onRotateRight: () -> Unit,
) {
    val panel: View = activity.findViewById(R.id.image_viewer_panel)
    val title: TextView = activity.findViewById(R.id.viewer_title)
    val subtitle: TextView = activity.findViewById(R.id.viewer_subtitle)
    val canvas: ImageCanvasView = activity.findViewById(R.id.viewer_canvas)
    val progress: View = activity.findViewById(R.id.viewer_progress)
    val errorContainer: View = activity.findViewById(R.id.viewer_error_container)
    val errorTitle: TextView = activity.findViewById(R.id.viewer_error_title)
    val errorMessage: TextView = activity.findViewById(R.id.viewer_error_message)
    val status: TextView = activity.findViewById(R.id.viewer_status)

    private val backSlot: FrameLayout = activity.findViewById(R.id.viewer_back_slot)
    private val actions: LinearLayout = activity.findViewById(R.id.viewer_actions)
    private var rotateLeftBtn: ActionIconButton? = null
    private var resetZoomBtn: ActionIconButton? = null
    private var rotateRightBtn: ActionIconButton? = null
    private var actionGapPx = 0

    init {
        activity.findViewById<Button>(R.id.viewer_error_back).setOnClickListener { onBack() }
    }

    fun applyStyle(style: RowStyle) {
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
        actions.removeAllViews()
        val gap = (ACTION_GAP_DP * style.density).roundToInt()
        actionGapPx = gap
        val left =
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["rotate_ccw"].orEmpty(),
                tintColor = style.action,
                label = activity.getString(R.string.rotate_left_action),
                onPress = onRotateLeft,
            ).apply {
                layoutParams = LinearLayout.LayoutParams(style.target, style.target).apply { marginEnd = gap }
            }
        val reset =
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["zoom_reset"].orEmpty(),
                tintColor = style.folderColor,
                label = activity.getString(R.string.reset_zoom_action),
                onPress = onResetZoom,
            ).apply {
                layoutParams = LinearLayout.LayoutParams(style.target, style.target).apply { marginEnd = gap }
            }
        val right =
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["rotate_cw"].orEmpty(),
                tintColor = style.action,
                label = activity.getString(R.string.rotate_right_action),
                onPress = onRotateRight,
            ).apply {
                layoutParams = LinearLayout.LayoutParams(style.target, style.target)
            }
        rotateLeftBtn = left
        resetZoomBtn = reset
        rotateRightBtn = right
        actions.addView(left)
        actions.addView(reset)
        actions.addView(right)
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
                val desiredMargin = if (showRotate) actionGapPx else 0
                if (params.marginEnd != desiredMargin) {
                    params.marginEnd = desiredMargin
                    layoutParams = params
                }
            }
            setActionEnabled(canResetZoom)
        }
    }

    private companion object {
        const val ACTION_GAP_DP = 24f
    }
}

internal class ImageViewerPanel(
    private val activity: Activity,
    private val onVisibilityChanged: (Boolean, Boolean) -> Unit,
) {
    private val chrome: ImageViewerChrome =
        ImageViewerChrome(
            activity = activity,
            onBack = { handleBack() },
            onRotateLeft = { rotate("left90") },
            onResetZoom = { chrome.canvas.resetZoom() },
            onRotateRight = { rotate("right90") },
        )

    private var currentPath: String? = null
    private var baseSubtitle: String = ""
    private var readOnly = false
    private var busy = false
    private var rotatedOnDisk = false
    private var generation = 0
    private var zoomPercent = DEFAULT_ZOOM_PERCENT

    val isOpen: Boolean
        get() = chrome.panel.visibility == View.VISIBLE

    init {
        chrome.canvas.onZoomChanged = { percent ->
            zoomPercent = percent
            updateSubtitleAndDescription()
            chrome.setControlsEnabled(
                canRotate = !busy && !readOnly && baseSubtitle.isNotEmpty(),
                canResetZoom = percent > DEFAULT_ZOOM_PERCENT,
                showRotate = !readOnly,
            )
        }
    }

    fun applyStyle(style: RowStyle) = chrome.applyStyle(style)

    fun open(path: String) {
        val current = ++generation
        currentPath = path
        baseSubtitle = ""
        readOnly = false
        rotatedOnDisk = false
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
        chrome.setControlsEnabled(canRotate = false, canResetZoom = false, showRotate = true)
        val (maxW, maxH) = previewBoundsPx()
        val payload =
            request("image_preview")
                .put("path", path)
                .put("maxWidth", maxW)
                .put("maxHeight", maxH)
        activity.phone.submitBinary(payload) { response ->
            if (current != generation || !isOpen) return@submitBinary
            busy = false
            chrome.progress.show(false)
            applyPreviewResponse(path, response, statusRes = null)
        }
    }

    fun capturePath(): String? = if (isOpen) currentPath else null

    fun handleBack(): Boolean {
        if (!isOpen) return false
        val refresh = rotatedOnDisk
        generation++
        busy = false
        currentPath = null
        baseSubtitle = ""
        readOnly = false
        rotatedOnDisk = false
        chrome.canvas.setBitmap(null)
        chrome.panel.show(false)
        onVisibilityChanged(false, refresh)
        return true
    }

    fun release() {
        generation++
        busy = false
        currentPath = null
        chrome.canvas.setBitmap(null)
    }

    private fun rotate(direction: String) {
        val path = currentPath ?: return
        if (busy || readOnly) return
        val current = ++generation
        busy = true
        chrome.progress.show(true)
        chrome.setControlsEnabled(canRotate = false, canResetZoom = false)
        val (maxW, maxH) = previewBoundsPx()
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
                    canRotate = baseSubtitle.isNotEmpty(),
                    canResetZoom = zoomPercent > DEFAULT_ZOOM_PERCENT,
                )
            } else {
                rotatedOnDisk = true
                applyPreviewResponse(path, response, statusRes = statusRes)
            }
        }
    }

    private fun applyPreviewResponse(
        path: String,
        response: NativeBinaryResponse?,
        statusRes: Int?,
    ) {
        val fileName = path.substringAfterLast('/')
        if (response == null || response.json.has("error") || response.bytes == null) {
            val detail =
                response
                    ?.json
                    ?.optString("message", "")
                    .orEmpty()
                    .ifEmpty { activity.getString(R.string.image_load_failed) }
            showError(fileName, detail)
            return
        }
        val width = response.json.optInt("width", 0)
        val height = response.json.optInt("height", 0)
        val expectedBytes = width * height * RGBA_BYTES_PER_PIXEL
        if (width <= 0 || height <= 0 || response.length < expectedBytes) {
            showError(fileName, activity.getString(R.string.image_load_failed))
            return
        }
        val bitmap = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888)
        bitmap.copyPixelsFromBuffer(ByteBuffer.wrap(response.bytes, response.offset, expectedBytes))
        val meta = response.json.getJSONObject("meta")
        chrome.title.text = meta.getString("fileName")
        baseSubtitle = meta.getString("subtitle")
        readOnly = meta.optBoolean("readonly", false)
        chrome.errorContainer.show(false)
        chrome.canvas.show(true)
        chrome.canvas.setBitmap(bitmap)
        if (statusRes != null) {
            chrome.status.setText(statusRes)
            chrome.status.show(true)
        } else if (readOnly) {
            val banner = meta.optString("readOnlyBanner", "")
            chrome.status.text = banner
            chrome.status.show(banner.isNotEmpty())
        } else {
            chrome.status.show(false)
        }
        updateSubtitleAndDescription()
        chrome.setControlsEnabled(
            canRotate = !readOnly,
            canResetZoom = false,
            showRotate = !readOnly,
        )
    }

    private fun showError(
        fileName: String,
        detail: String,
    ) {
        baseSubtitle = ""
        chrome.canvas.setBitmap(null)
        chrome.canvas.show(false)
        chrome.status.show(false)
        chrome.subtitle.text = ""
        chrome.errorTitle.text = activity.getString(R.string.cannot_open_image, fileName)
        chrome.errorMessage.text = detail
        chrome.errorContainer.show(true)
        chrome.setControlsEnabled(canRotate = false, canResetZoom = false)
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

    private fun previewBoundsPx(): Pair<Int, Int> {
        val metrics = activity.resources.displayMetrics
        val w = if (chrome.canvas.width > 0) chrome.canvas.width else metrics.widthPixels
        val h = if (chrome.canvas.height > 0) chrome.canvas.height else metrics.heightPixels
        return w.coerceIn(MIN_PREVIEW_PX, MAX_PREVIEW_PX) to h.coerceIn(MIN_PREVIEW_PX, MAX_PREVIEW_PX)
    }

    private companion object {
        const val DEFAULT_ZOOM_PERCENT = 100
        const val RGBA_BYTES_PER_PIXEL = 4
        const val MIN_PREVIEW_PX = 256
        const val MAX_PREVIEW_PX = 1600
    }
}
