package com.zeex.app

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.app.AlertDialog
import android.content.Context
import android.graphics.Canvas
import android.graphics.ImageFormat
import android.graphics.Matrix
import android.graphics.Paint
import android.graphics.RectF
import android.graphics.SurfaceTexture
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.hardware.camera2.params.OutputConfiguration
import android.hardware.camera2.params.SessionConfiguration
import android.media.ImageReader
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import android.util.AttributeSet
import android.util.Size
import android.view.Surface
import android.view.TextureView
import android.view.View
import android.widget.Button
import android.widget.FrameLayout
import android.widget.TextView
import android.widget.Toast
import org.json.JSONObject
import java.util.concurrent.Executor
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.math.abs

private class GrayFrame(
    val width: Int,
    val height: Int,
    val rowStride: Int,
    val bytes: ByteArray,
    val length: Int,
)

class QrOverlayView(
    context: Context,
    attrs: AttributeSet,
) : View(context, attrs) {
    private val scrimPaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.FILL
            color = SCRIM_COLOR
        }
    private val haloPaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            strokeCap = Paint.Cap.ROUND
            strokeJoin = Paint.Join.ROUND
            color = HALO_COLOR
        }
    private val bracketPaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            strokeCap = Paint.Cap.ROUND
            strokeJoin = Paint.Join.ROUND
            color = SCAN_COLOR
        }
    private val frameRect = RectF()
    private var locked = false

    internal fun applyStyle(style: RowStyle) {
        val stroke = BRACKET_STROKE_DP * style.density
        bracketPaint.strokeWidth = stroke
        haloPaint.strokeWidth = stroke + HALO_EXTRA_DP * style.density
        bracketPaint.color = if (locked) LOCKED_COLOR else SCAN_COLOR
        invalidate()
    }

    internal fun setLocked(isLocked: Boolean) {
        if (locked == isLocked) return
        locked = isLocked
        bracketPaint.color = if (locked) LOCKED_COLOR else SCAN_COLOR
        invalidate()
    }

    override fun onDraw(canvas: Canvas) {
        val w = width.toFloat()
        val h = height.toFloat()
        if (w <= 0f || h <= 0f) return
        val side = minOf(w, h) * FRAME_RATIO
        val left = (w - side) / HALF
        val top = (h - side) / HALF
        frameRect.set(left, top, left + side, top + side)

        canvas.drawRect(0f, 0f, w, frameRect.top, scrimPaint)
        canvas.drawRect(0f, frameRect.bottom, w, h, scrimPaint)
        canvas.drawRect(0f, frameRect.top, frameRect.left, frameRect.bottom, scrimPaint)
        canvas.drawRect(frameRect.right, frameRect.top, w, frameRect.bottom, scrimPaint)

        val leg = side * CORNER_RATIO
        drawCorner(canvas, frameRect.left, frameRect.top, leg, leg)
        drawCorner(canvas, frameRect.right, frameRect.top, -leg, leg)
        drawCorner(canvas, frameRect.left, frameRect.bottom, leg, -leg)
        drawCorner(canvas, frameRect.right, frameRect.bottom, -leg, -leg)
    }

    private fun drawCorner(
        canvas: Canvas,
        cx: Float,
        cy: Float,
        dx: Float,
        dy: Float,
    ) {
        canvas.drawLine(cx, cy, cx + dx, cy, haloPaint)
        canvas.drawLine(cx, cy, cx, cy + dy, haloPaint)
        canvas.drawLine(cx, cy, cx + dx, cy, bracketPaint)
        canvas.drawLine(cx, cy, cx, cy + dy, bracketPaint)
    }

    private companion object {
        const val SCRIM_COLOR = 0x73000000
        const val HALO_COLOR = 0x80000000.toInt()
        const val SCAN_COLOR = 0xFFF4F4F6.toInt()
        const val LOCKED_COLOR = 0xFF8FA45A.toInt()
        const val BRACKET_STROKE_DP = 3.5f
        const val HALO_EXTRA_DP = 2.5f
        const val FRAME_RATIO = 0.68f
        const val CORNER_RATIO = 0.14f
        const val HALF = 2f
    }
}

private class CameraController(
    private val activity: Activity,
    private val textureView: TextureView,
    private val onFrame: (GrayFrame, () -> Unit) -> Unit,
    private val onError: () -> Unit,
) {
    private val manager: CameraManager? = activity.getSystemService(CameraManager::class.java)
    private val inFlight = AtomicBoolean(false)
    private var thread: HandlerThread? = null
    private var handler: Handler? = null
    private var cameraDevice: CameraDevice? = null
    private var captureSession: CameraCaptureSession? = null
    private var imageReader: ImageReader? = null
    private var previewSurface: Surface? = null
    private var previewSize: Size = Size(TARGET_WIDTH, TARGET_HEIGHT)
    private var sensorOrientation = 0
    private var yBuffer = ByteArray(0)
    private var lastScanUptimeMs = 0L

    @Volatile
    private var paused = false

    @Volatile
    private var active = false

    private val surfaceListener =
        object : TextureView.SurfaceTextureListener {
            override fun onSurfaceTextureAvailable(
                surface: SurfaceTexture,
                width: Int,
                height: Int,
            ) {
                if (active) {
                    openSelectedCamera()
                }
            }

            override fun onSurfaceTextureSizeChanged(
                surface: SurfaceTexture,
                width: Int,
                height: Int,
            ) {
                configureTransform(width, height)
            }

            override fun onSurfaceTextureDestroyed(surface: SurfaceTexture): Boolean {
                stop()
                return true
            }

            override fun onSurfaceTextureUpdated(surface: SurfaceTexture) = Unit
        }

    init {
        textureView.surfaceTextureListener = surfaceListener
    }

    fun selectCameraId(): String? {
        val mgr = manager ?: return null
        val ids = runCatching { mgr.cameraIdList }.getOrNull().orEmpty()
        val rear =
            ids.firstOrNull { id ->
                runCatching {
                    mgr.getCameraCharacteristics(id).get(CameraCharacteristics.LENS_FACING)
                }.getOrNull() == CameraCharacteristics.LENS_FACING_BACK
            }
        return rear ?: ids.firstOrNull()
    }

    fun start() {
        if (active) return
        active = true
        paused = false
        inFlight.set(false)
        if (textureView.isAvailable) {
            openSelectedCamera()
        }
    }

    fun setPaused(isPaused: Boolean) {
        paused = isPaused
    }

    fun stop() {
        active = false
        paused = true
        runCatching { captureSession?.close() }
        captureSession = null
        runCatching { cameraDevice?.close() }
        cameraDevice = null
        runCatching { imageReader?.close() }
        imageReader = null
        runCatching { previewSurface?.release() }
        previewSurface = null
        thread?.quitSafely()
        thread = null
        handler = null
        inFlight.set(false)
    }

    @SuppressLint("MissingPermission")
    private fun openSelectedCamera() {
        val mgr = manager
        val cameraId = selectCameraId()
        if (mgr == null || cameraId == null) {
            onError()
            return
        }
        val bgThread = HandlerThread("zeex-camera").apply { start() }
        val bgHandler = Handler(bgThread.looper)
        thread = bgThread
        handler = bgHandler
        val characteristics = runCatching { mgr.getCameraCharacteristics(cameraId) }.getOrNull()
        val streamMap = characteristics?.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
        if (characteristics == null || streamMap == null) {
            stop()
            onError()
            return
        }
        sensorOrientation = characteristics.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 0
        val yuvSize = chooseSize(streamMap.getOutputSizes(ImageFormat.YUV_420_888))
        previewSize = chooseSize(streamMap.getOutputSizes(SurfaceTexture::class.java))
        val supportsContinuousAf =
            characteristics
                .get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES)
                ?.contains(CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE) == true
        activity.runOnUiThread { configureTransform(textureView.width, textureView.height) }

        val reader =
            ImageReader.newInstance(yuvSize.width, yuvSize.height, ImageFormat.YUV_420_888, MAX_IMAGES)
        reader.setOnImageAvailableListener(::handleImage, bgHandler)
        imageReader = reader

        val opened =
            runCatching {
                mgr.openCamera(
                    cameraId,
                    object : CameraDevice.StateCallback() {
                        override fun onOpened(camera: CameraDevice) {
                            if (!active) {
                                camera.close()
                                return
                            }
                            cameraDevice = camera
                            startSession(camera, reader.surface, supportsContinuousAf, bgHandler)
                        }

                        override fun onDisconnected(camera: CameraDevice) {
                            camera.close()
                            cameraDevice = null
                        }

                        override fun onError(
                            camera: CameraDevice,
                            error: Int,
                        ) {
                            camera.close()
                            cameraDevice = null
                            activity.runOnUiThread {
                                stop()
                                onError()
                            }
                        }
                    },
                    bgHandler,
                )
            }
        if (opened.isFailure) {
            stop()
            onError()
        }
    }

    private fun startSession(
        camera: CameraDevice,
        readerSurface: Surface,
        supportsContinuousAf: Boolean,
        bgHandler: Handler,
    ) {
        val surfaceTexture = textureView.surfaceTexture
        if (surfaceTexture == null) {
            activity.runOnUiThread {
                stop()
                onError()
            }
            return
        }
        surfaceTexture.setDefaultBufferSize(previewSize.width, previewSize.height)
        val preview = Surface(surfaceTexture)
        previewSurface = preview
        val executor = Executor { command -> bgHandler.post(command) }
        val config =
            SessionConfiguration(
                SessionConfiguration.SESSION_REGULAR,
                listOf(OutputConfiguration(preview), OutputConfiguration(readerSurface)),
                executor,
                object : CameraCaptureSession.StateCallback() {
                    override fun onConfigured(session: CameraCaptureSession) {
                        if (!active || cameraDevice == null) {
                            session.close()
                            return
                        }
                        captureSession = session
                        val request =
                            camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW).apply {
                                addTarget(preview)
                                addTarget(readerSurface)
                                if (supportsContinuousAf) {
                                    set(
                                        CaptureRequest.CONTROL_AF_MODE,
                                        CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE,
                                    )
                                }
                            }
                        runCatching { session.setRepeatingRequest(request.build(), null, bgHandler) }
                            .onFailure {
                                activity.runOnUiThread {
                                    stop()
                                    onError()
                                }
                            }
                    }

                    override fun onConfigureFailed(session: CameraCaptureSession) {
                        activity.runOnUiThread {
                            stop()
                            onError()
                        }
                    }
                },
            )
        runCatching { camera.createCaptureSession(config) }
            .onFailure {
                activity.runOnUiThread {
                    stop()
                    onError()
                }
            }
    }

    private fun handleImage(reader: ImageReader) {
        val image = runCatching { reader.acquireLatestImage() }.getOrNull() ?: return
        try {
            val now = SystemClock.uptimeMillis()
            val shouldSkip =
                !active || paused || now - lastScanUptimeMs < SCAN_INTERVAL_MS || !inFlight.compareAndSet(false, true)
            if (!shouldSkip) {
                lastScanUptimeMs = now
                val plane = image.planes[0]
                val buffer = plane.buffer
                val length = buffer.remaining()
                if (yBuffer.size < length) {
                    yBuffer = ByteArray(length)
                }
                buffer.get(yBuffer, 0, length)
                val frame = GrayFrame(image.width, image.height, plane.rowStride, yBuffer.copyOf(length), length)
                onFrame(frame) { inFlight.set(false) }
            }
        } finally {
            image.close()
        }
    }

    private fun chooseSize(sizes: Array<Size>?): Size {
        val candidates = sizes.orEmpty()
        var best: Size? = null
        var bestScore = Int.MAX_VALUE
        for (size in candidates) {
            if (size.width <= MAX_ANALYSIS_WIDTH && size.height <= MAX_ANALYSIS_HEIGHT) {
                val score = abs(size.width - TARGET_WIDTH) + abs(size.height - TARGET_HEIGHT)
                if (score < bestScore) {
                    bestScore = score
                    best = size
                }
            }
        }
        return best ?: candidates.minByOrNull { it.width * it.height } ?: Size(TARGET_WIDTH, TARGET_HEIGHT)
    }

    private fun configureTransform(
        viewWidth: Int,
        viewHeight: Int,
    ) {
        if (viewWidth <= 0 || viewHeight <= 0) return
        val displayRotation = activity.display?.rotation ?: Surface.ROTATION_0
        val matrix = Matrix()
        val viewRect = RectF(0f, 0f, viewWidth.toFloat(), viewHeight.toFloat())
        val rotated =
            displayRotation == Surface.ROTATION_90 || displayRotation == Surface.ROTATION_270
        val sensorRotated = sensorOrientation == RIGHT_ANGLE || sensorOrientation == THREE_RIGHT_ANGLES
        val swapped = rotated xor sensorRotated
        val bufW = if (swapped) previewSize.height.toFloat() else previewSize.width.toFloat()
        val bufH = if (swapped) previewSize.width.toFloat() else previewSize.height.toFloat()
        val scale = maxOf(viewWidth / bufW, viewHeight / bufH)
        val sx = (bufW * scale) / viewWidth
        val sy = (bufH * scale) / viewHeight
        val cx = viewRect.centerX()
        val cy = viewRect.centerY()
        if (rotated) {
            val angle =
                if (displayRotation == Surface.ROTATION_90) -RIGHT_ANGLE.toFloat() else RIGHT_ANGLE.toFloat()
            matrix.postRotate(angle, cx, cy)
            matrix.postScale(sy, sx, cx, cy)
        } else {
            if (displayRotation == Surface.ROTATION_180) {
                matrix.postRotate(STRAIGHT_ANGLE.toFloat(), cx, cy)
            }
            matrix.postScale(sx, sy, cx, cy)
        }
        textureView.setTransform(matrix)
    }

    private companion object {
        const val TARGET_WIDTH = 640
        const val TARGET_HEIGHT = 480
        const val MAX_ANALYSIS_WIDTH = 960
        const val MAX_ANALYSIS_HEIGHT = 720
        const val MAX_IMAGES = 2
        const val SCAN_INTERVAL_MS = 250L
        const val RIGHT_ANGLE = 90
        const val STRAIGHT_ANGLE = 180
        const val THREE_RIGHT_ANGLES = 270
    }
}

private class QrScannerChrome(
    private val activity: Activity,
    private val onBack: () -> Unit,
    private val onSwitchToCode: () -> Unit,
) {
    val panel: View = activity.findViewById(R.id.qr_scanner_panel)
    val preview: TextureView = activity.findViewById(R.id.qr_preview)
    val overlay: QrOverlayView = activity.findViewById(R.id.qr_overlay)
    private val backSlot: FrameLayout = activity.findViewById(R.id.qr_back_slot)
    private val statusBar: View = activity.findViewById(R.id.qr_status_bar)
    private val statusText: TextView = activity.findViewById(R.id.qr_status_text)
    private val fallback: View = activity.findViewById(R.id.qr_fallback)
    private val fallbackTitle: TextView = activity.findViewById(R.id.qr_fallback_title)
    private val fallbackBody: TextView = activity.findViewById(R.id.qr_fallback_body)
    private val fallbackPrimary: Button = activity.findViewById(R.id.qr_fallback_primary)
    private var activeDialog: AlertDialog? = null

    init {
        activity.findViewById<Button>(R.id.qr_fallback_code).setOnClickListener { onSwitchToCode() }
        activity.findViewById<Button>(R.id.qr_use_code).setOnClickListener { onSwitchToCode() }
    }

    fun applyStyle(style: RowStyle) {
        overlay.applyStyle(style)
        backSlot.removeAllViews()
        backSlot.addView(
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["arrow_left"].orEmpty(),
                tintColor = style.ink,
                label = activity.getString(R.string.qr_scanner_back),
                onPress = onBack,
            ),
        )
    }

    fun showLiveCamera() {
        fallback.show(false)
        preview.show(true)
        overlay.show(true)
        statusBar.show(true)
        statusText.setText(R.string.qr_status_point)
    }

    fun setStatus(messageRes: Int) {
        statusText.setText(messageRes)
    }

    fun showFallback(
        titleRes: Int,
        bodyRes: Int,
        actionRes: Int?,
        action: (() -> Unit)?,
    ) {
        preview.show(false)
        overlay.show(false)
        statusBar.show(false)
        fallbackTitle.setText(titleRes)
        fallbackBody.setText(bodyRes)
        if (actionRes != null && action != null) {
            fallbackPrimary.setText(actionRes)
            fallbackPrimary.setOnClickListener { action() }
            fallbackPrimary.show(true)
        } else {
            fallbackPrimary.setOnClickListener(null)
            fallbackPrimary.show(false)
        }
        fallback.show(true)
    }

    fun showPermissionRationale(onAllow: () -> Unit) {
        dismissDialog()
        activeDialog =
            AlertDialog
                .Builder(activity)
                .setTitle(R.string.qr_camera_rationale_title)
                .setMessage(R.string.qr_camera_rationale_body)
                .setPositiveButton(R.string.qr_allow_camera) { _, _ -> onAllow() }
                .setNeutralButton(R.string.issue_one_time_code) { _, _ -> onSwitchToCode() }
                .setNegativeButton(R.string.cancel_action, null)
                .setOnDismissListener { activeDialog = null }
                .show()
    }

    fun showApprovalDialog(
        clientLabel: String,
        isHttp: Boolean,
        onDecision: (Boolean) -> Unit,
    ) {
        dismissDialog()
        val transportLabel =
            activity.getString(if (isHttp) R.string.transport_trusted_http else R.string.transport_tls)
        val messageRes = if (isHttp) R.string.qr_confirm_body_http else R.string.qr_confirm_body_tls
        var decided = false
        activeDialog =
            AlertDialog
                .Builder(activity)
                .setTitle(R.string.qr_confirm_title)
                .setMessage(activity.getString(messageRes, clientLabel, transportLabel))
                .setPositiveButton(R.string.qr_approve_action) { _, _ ->
                    decided = true
                    onDecision(true)
                }.setNegativeButton(R.string.qr_reject_action) { _, _ ->
                    decided = true
                    onDecision(false)
                }.setOnDismissListener {
                    activeDialog = null
                    if (!decided) {
                        onDecision(false)
                    }
                }.show()
    }

    fun dismissDialog() {
        activeDialog?.setOnDismissListener(null)
        activeDialog?.dismiss()
        activeDialog = null
    }
}

private class QrPairingBridge(
    private val activity: Activity,
) {
    fun scan(
        frame: GrayFrame,
        complete: (JSONObject?) -> Unit,
    ) {
        val header =
            request("scan_qr_frame")
                .put("width", frame.width)
                .put("height", frame.height)
                .put("rowStride", frame.rowStride)
        activity.phone.submitFrame(header, frame.bytes, frame.length, complete)
    }

    fun confirm(
        challengeId: String,
        approve: Boolean,
        complete: (JSONObject?) -> Unit,
    ) {
        val payload =
            request("confirm_qr_pairing")
                .put("challengeId", challengeId)
                .put("approve", approve)
        activity.phone.submitRaw(payload, complete)
    }
}

internal class QrScannerPanel(
    private val activity: Activity,
    private val onRequestCameraPermission: () -> Unit,
    private val onOpenAppSettings: () -> Unit,
    onUseOneTimeCode: () -> Unit,
    private val onPairingChanged: () -> Unit,
    private val onVisibilityChanged: (Boolean) -> Unit,
) {
    private val bridge = QrPairingBridge(activity)
    private val chrome =
        QrScannerChrome(
            activity = activity,
            onBack = { handleBack() },
            onSwitchToCode = {
                handleBack()
                onUseOneTimeCode()
            },
        )
    private val camera: CameraController =
        CameraController(
            activity = activity,
            textureView = chrome.preview,
            onFrame = { frame, releaseFrame ->
                val current = generation
                bridge.scan(frame) { response ->
                    releaseFrame()
                    if (current == generation && isOpen && !pendingDecision) {
                        handleScanResponse(response)
                    }
                }
            },
            onError = {
                chrome.showFallback(
                    titleRes = R.string.qr_camera_unavailable_title,
                    bodyRes = R.string.qr_camera_unavailable_body,
                    actionRes = null,
                    action = null,
                )
            },
        )

    private var pendingDecision = false
    private var permissionDenied = false
    private var generation = 0

    val isOpen: Boolean
        get() = chrome.panel.visibility == View.VISIBLE

    fun applyStyle(style: RowStyle) = chrome.applyStyle(style)

    fun open() {
        if (isOpen || activity.phone.access == null) return
        generation++
        pendingDecision = false
        permissionDenied = false
        chrome.overlay.setLocked(false)
        chrome.panel.show(true)
        onVisibilityChanged(true)
        startOrPrompt(showRationale = true)
    }

    fun onResume() {
        if (!isOpen || pendingDecision) return
        if (activity.phone.access == null) {
            handleBack()
            return
        }
        startOrPrompt(showRationale = false)
    }

    fun onPause() = camera.stop()

    fun onPermissionResult(granted: Boolean) {
        if (!isOpen) return
        permissionDenied = !granted
        startOrPrompt(showRationale = false)
    }

    fun renderAccess(
        allowed: Boolean,
        access: Access?,
    ) {
        if (isOpen && (!allowed || access == null)) {
            handleBack()
        }
    }

    fun handleBack(): Boolean {
        if (!isOpen) return false
        generation++
        chrome.dismissDialog()
        camera.stop()
        pendingDecision = false
        permissionDenied = false
        chrome.overlay.setLocked(false)
        chrome.panel.show(false)
        onVisibilityChanged(false)
        return true
    }

    fun release() {
        generation++
        chrome.dismissDialog()
        camera.stop()
        pendingDecision = false
        permissionDenied = false
        chrome.panel.show(false)
    }

    private fun startOrPrompt(showRationale: Boolean) {
        when {
            camera.selectCameraId() == null -> {
                camera.stop()
                chrome.showFallback(
                    titleRes = R.string.qr_no_camera_title,
                    bodyRes = R.string.qr_no_camera_body,
                    actionRes = null,
                    action = null,
                )
            }
            activity.permitted(Manifest.permission.CAMERA) -> {
                permissionDenied = false
                chrome.showLiveCamera()
                camera.start()
            }
            permissionDenied -> {
                val canRetry = activity.shouldShowRequestPermissionRationale(Manifest.permission.CAMERA)
                camera.stop()
                chrome.showFallback(
                    titleRes = R.string.qr_camera_denied_title,
                    bodyRes = R.string.qr_camera_denied_body,
                    actionRes = if (canRetry) R.string.qr_allow_camera else R.string.open_settings,
                    action = if (canRetry) onRequestCameraPermission else onOpenAppSettings,
                )
            }
            else -> {
                camera.stop()
                chrome.showFallback(
                    titleRes = R.string.qr_camera_permission_title,
                    bodyRes = R.string.qr_camera_permission_body,
                    actionRes = R.string.qr_allow_camera,
                    action = onRequestCameraPermission,
                )
                if (showRationale) {
                    chrome.showPermissionRationale(onRequestCameraPermission)
                }
            }
        }
    }

    private fun handleScanResponse(response: JSONObject?) {
        when (response?.optString("status")) {
            "pending_challenge" -> {
                val challengeId = response.optString("challengeId", "")
                if (challengeId.isNotEmpty()) {
                    val fallbackLabel = activity.getString(R.string.qr_unknown_pc)
                    val label = response.optString("clientLabel", "").ifBlank { fallbackLabel }
                    val mode = response.optString("transportMode", TransportSettings.MODE_TLS)
                    val isHttp = mode == TransportSettings.MODE_HTTP
                    pendingDecision = true
                    camera.setPaused(true)
                    chrome.overlay.setLocked(true)
                    chrome.setStatus(R.string.qr_status_detected)
                    chrome.showApprovalDialog(label, isHttp) { approve ->
                        if (pendingDecision) {
                            finishDecision(challengeId, approve)
                        }
                    }
                }
            }
            "invalid_qr" -> chrome.setStatus(R.string.qr_status_invalid)
            "challenge_expired" -> chrome.setStatus(R.string.qr_status_expired)
            "challenge_not_found", "challenge_invalid", "challenge_already_finalized" ->
                chrome.setStatus(R.string.qr_status_unmatched)
            "pc_access_disabled" -> handleBack()
        }
    }

    private fun finishDecision(
        challengeId: String,
        approve: Boolean,
    ) {
        val current = generation
        bridge.confirm(challengeId, approve) { response ->
            pendingDecision = false
            chrome.overlay.setLocked(false)
            val ok = response != null && !response.has("error")
            if (approve && ok) {
                Toast.makeText(activity, R.string.qr_pairing_approved, Toast.LENGTH_SHORT).show()
                onPairingChanged()
                if (current == generation) {
                    handleBack()
                }
            } else {
                val toastRes = if (approve) R.string.qr_pairing_failed else R.string.qr_pairing_rejected
                Toast.makeText(activity, toastRes, Toast.LENGTH_SHORT).show()
                if (!approve) onPairingChanged()
                if (current == generation && isOpen) {
                    chrome.setStatus(R.string.qr_status_point)
                    camera.setPaused(false)
                }
            }
        }
    }
}
