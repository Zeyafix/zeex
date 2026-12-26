package com.zeex.app

import android.animation.ValueAnimator
import android.app.Activity
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Matrix
import android.graphics.Paint
import android.graphics.RectF
import android.os.Handler
import android.os.Looper
import android.util.AttributeSet
import android.view.GestureDetector
import android.view.MotionEvent
import android.view.ScaleGestureDetector
import android.view.View
import android.widget.Button
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import org.json.JSONArray
import org.json.JSONObject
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
    private val onTabs: () -> Unit,
    private val onRotateLeft: () -> Unit,
    private val onResetZoom: () -> Unit,
    private val onRotateRight: () -> Unit,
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

    private val backSlot: FrameLayout = activity.findViewById(R.id.viewer_back_slot)
    private val tabsSlot: FrameLayout = activity.findViewById(R.id.viewer_tabs_slot)
    private val actions: LinearLayout = activity.findViewById(R.id.viewer_actions)
    private var tabsButton: TabsIconButton? = null
    private var lastTabCount = 1
    private var rotateLeftBtn: ActionIconButton? = null
    private var resetZoomBtn: ActionIconButton? = null
    private var rotateRightBtn: ActionIconButton? = null
    private var actionGapPx = 0

    init {
        activity.findViewById<Button>(R.id.viewer_error_back).setOnClickListener { onBack() }
    }

    fun updateTabCount(count: Int) {
        lastTabCount = count
        tabsButton?.updateCount(count)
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

    private fun buildActionButtons(style: RowStyle) {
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

private const val MIN_PREVIEW_PX = 256
private const val MAX_PREVIEW_PX = 1600
private const val DEFAULT_FRAME_DELAY_MS = 100L
private const val MIN_FRAME_DELAY_MS = 20L

private data class AnimationFrameSlice(
    val offset: Int,
    val length: Int,
    val delayMs: Long,
)

private class AnimationPlayback(
    bytes: ByteArray,
    private val frames: List<AnimationFrameSlice>,
    loopCount: Int?,
    onFrame: (ByteArray, Int, Int) -> Unit,
) {
    private val handler = Handler(Looper.getMainLooper())
    private var frameIndex = 0
    private var completedLoops = 0
    private var running = false

    private val tick =
        object : Runnable {
            override fun run() {
                if (!running || frames.size <= 1) return
                val nextIndex = frameIndex + 1
                if (nextIndex >= frames.size) {
                    completedLoops++
                    if (loopCount != null && completedLoops >= loopCount) {
                        running = false
                        return
                    }
                    frameIndex = 0
                } else {
                    frameIndex = nextIndex
                }
                val slice = frames[frameIndex]
                onFrame(bytes, slice.offset, slice.length)
                handler.postDelayed(this, slice.delayMs)
            }
        }

    fun start() {
        if (running || frames.size <= 1) return
        running = true
        handler.postDelayed(tick, frames[frameIndex].delayMs)
    }

    fun pause() {
        running = false
        handler.removeCallbacks(tick)
    }

    fun stop() {
        running = false
        handler.removeCallbacks(tick)
        frameIndex = 0
        completedLoops = 0
    }
}

private fun parseAnimationSlices(
    framesArray: JSONArray?,
    baseOffset: Int,
    totalLength: Int,
    expectedFrameBytes: Int,
): List<AnimationFrameSlice> {
    if (framesArray == null || framesArray.length() == 0) return emptyList()
    val slices = ArrayList<AnimationFrameSlice>(framesArray.length())
    var cursor = baseOffset
    val limit = baseOffset + totalLength
    for (idx in 0 until framesArray.length()) {
        val item = framesArray.getJSONObject(idx)
        val byteLen = item.optInt("byteLength", expectedFrameBytes)
        val delayMs = item.optLong("delayMs", DEFAULT_FRAME_DELAY_MS).coerceAtLeast(MIN_FRAME_DELAY_MS)
        if (byteLen != expectedFrameBytes || cursor + byteLen > limit) break
        slices.add(AnimationFrameSlice(cursor, byteLen, delayMs))
        cursor += byteLen
    }
    return slices
}

private fun createAnimationPlayback(
    response: NativeBinaryResponse,
    expectedFrameBytes: Int,
    reducedMotion: Boolean,
    onFrame: (ByteArray, Int, Int) -> Unit,
): AnimationPlayback? {
    val bytes = response.bytes
    val slices =
        if (bytes != null && !reducedMotion && response.json.optBoolean("animated", false)) {
            parseAnimationSlices(
                framesArray = response.json.optJSONArray("frames"),
                baseOffset = response.offset,
                totalLength = response.length,
                expectedFrameBytes = expectedFrameBytes,
            )
        } else {
            emptyList()
        }
    val loopCount =
        if (response.json.isNull("loopCount")) {
            null
        } else {
            response.json.optInt("loopCount", 0).takeIf { it > 0 }
        }
    return if (bytes != null && slices.size > 1) {
        AnimationPlayback(bytes, slices, loopCount, onFrame)
    } else {
        null
    }
}

private fun formatImageStatusBanner(
    activity: Activity,
    response: NativeBinaryResponse,
    meta: JSONObject,
    statusRes: Int?,
    reducedMotion: Boolean,
): String {
    val readOnly = meta.optBoolean("readonly", false)
    val staticFallback = response.json.optBoolean("staticFallback", false)
    val truncated = response.json.optBoolean("truncated", false)
    val decodedFrames = response.json.optJSONArray("frames")?.length() ?: 0
    val totalFrames = response.json.optInt("totalFrameCount", decodedFrames)
    return when {
        statusRes != null -> activity.getString(statusRes)
        readOnly -> meta.optString("readOnlyBanner", "")
        staticFallback && reducedMotion -> activity.getString(R.string.image_animation_reduced_motion)
        staticFallback -> activity.getString(R.string.image_animation_static_fallback)
        truncated && decodedFrames > 1 ->
            activity.getString(R.string.image_animation_truncated, decodedFrames, totalFrames)
        else -> ""
    }
}

private fun previewBoundsPx(
    activity: Activity,
    canvas: View,
): Pair<Int, Int> {
    val metrics = activity.resources.displayMetrics
    val w = if (canvas.width > 0) canvas.width else metrics.widthPixels
    val h = if (canvas.height > 0) canvas.height else metrics.heightPixels
    return w.coerceIn(MIN_PREVIEW_PX, MAX_PREVIEW_PX) to h.coerceIn(MIN_PREVIEW_PX, MAX_PREVIEW_PX)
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
            onRotateLeft = { rotate("left90") },
            onResetZoom = { chrome.canvas.resetZoom() },
            onRotateRight = { rotate("right90") },
        )

    private var currentPath: String? = null
    private var baseSubtitle: String = ""
    private var readOnly = false
    private var canRotateFormat = false
    private var busy = false
    private var rotatedOnDisk = false
    private var generation = 0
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
        currentPath = path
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
        val (maxW, maxH) = previewBoundsPx(activity, chrome.canvas)
        val reducedMotion = !ValueAnimator.areAnimatorsEnabled()
        val payload =
            request("image_preview")
                .put("path", path)
                .put("maxWidth", maxW)
                .put("maxHeight", maxH)
                .put("reducedMotion", reducedMotion)
        activity.phone.submitBinary(payload) { response ->
            if (current != generation || !isOpen) return@submitBinary
            busy = false
            chrome.progress.show(false)
            response?.json?.optJSONObject("navigation")?.let(onNavigationUpdated)
            applyPreviewResponse(path, response, statusRes = null, reducedMotion = reducedMotion)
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
        generation++
        busy = false
        currentPath = null
        pendingRestore = null
        baseSubtitle = ""
        readOnly = false
        canRotateFormat = false
        rotatedOnDisk = false
        chrome.canvas.setBitmap(null)
        chrome.panel.show(false)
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
        generation++
        busy = false
        currentPath = null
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
        generation++
        busy = false
        currentPath = null
        chrome.canvas.setBitmap(null)
    }

    private fun rotate(direction: String) {
        val path = currentPath ?: return
        if (busy || readOnly || !canRotateFormat) return
        playback?.stop()
        playback = null
        val current = ++generation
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

        val player =
            createAnimationPlayback(response, expectedBytes, reducedMotion) { buf, off, len ->
                chrome.canvas.updateBitmapPixels(buf, off, len)
            }
        playback = player
        player?.start()

        val message = formatImageStatusBanner(activity, response, meta, statusRes, reducedMotion)
        chrome.status.text = message
        chrome.status.show(message.isNotEmpty())
        updateSubtitleAndDescription()
        chrome.setControlsEnabled(
            canRotate = allowRotate,
            canResetZoom = false,
            showRotate = allowRotate,
        )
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
        const val RGBA_BYTES_PER_PIXEL = 4
    }
}
