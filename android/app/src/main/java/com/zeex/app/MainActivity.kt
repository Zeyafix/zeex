package com.zeex.app

import android.Manifest
import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.os.Bundle
import android.os.Environment
import android.view.View
import android.view.WindowInsets
import android.widget.FrameLayout
import android.window.OnBackInvokedDispatcher

private data class RetainedState(
    val folder: FolderPosition?,
    val openText: OpenTextState?,
    val openImagePath: String?,
    val settingsOpen: Boolean,
    val qrScannerOpen: Boolean,
)

private class FileOverlays(
    activity: Activity,
    private val browserRoot: View,
    retained: RetainedState?,
    permissions: Permissions,
    onTogglePcAccess: () -> Unit,
    private val onVisibility: (Boolean, Boolean) -> Unit,
) {
    private val textEditor = TextEditorPanel(activity, ::onChanged)
    private val imageViewer = ImageViewerPanel(activity, ::onChanged)
    private lateinit var settings: SettingsPanel
    private lateinit var qrScanner: QrScannerPanel
    private var pendingText: OpenTextState? = retained?.openText
    private var pendingImage: String? = retained?.openImagePath
    private var pendingSettings: Boolean = retained?.settingsOpen == true
    private var pendingQrScanner: Boolean = retained?.qrScannerOpen == true

    init {
        settings =
            SettingsPanel(
                activity = activity,
                onTogglePcAccess = onTogglePcAccess,
                onOpenQrScanner = { qrScanner.open() },
                onVisibilityChanged = { onChanged(isOpen, false) },
            )
        qrScanner =
            QrScannerPanel(
                activity = activity,
                onRequestCameraPermission = permissions::camera,
                onOpenAppSettings = permissions::settings,
                onUseOneTimeCode = { settings.triggerOneTimeCode() },
                onPairingChanged = { settings.refreshAfterPairing() },
                onVisibilityChanged = { onChanged(isOpen, false) },
            )
    }

    val isOpen: Boolean
        get() = textEditor.isOpen || imageViewer.isOpen || settings.isOpen || qrScanner.isOpen

    fun applyStyle(style: RowStyle) {
        textEditor.applyStyle(style)
        imageViewer.applyStyle(style)
        settings.applyStyle(style)
        qrScanner.applyStyle(style)
        val savedText = pendingText
        val savedImage = pendingImage
        val reopenSettings = pendingSettings
        val reopenQr = pendingQrScanner
        pendingText = null
        pendingImage = null
        pendingSettings = false
        pendingQrScanner = false
        when {
            reopenSettings -> {
                settings.open()
                if (reopenQr) qrScanner.open()
            }
            savedText != null -> textEditor.restore(savedText)
            savedImage != null -> imageViewer.open(savedImage)
        }
    }

    fun open(
        path: String,
        kind: String,
    ) {
        when (kind) {
            "text" -> textEditor.open(path)
            "image" -> imageViewer.open(path)
        }
    }

    fun openSettings() {
        settings.open()
    }

    fun renderAccess(
        allowed: Boolean,
        access: Access?,
        transportSettings: TransportSettings,
    ) {
        qrScanner.renderAccess(allowed, access)
        settings.renderAccess(allowed, access, transportSettings)
    }

    fun onResume() {
        qrScanner.onResume()
    }

    fun onPause() {
        qrScanner.onPause()
        settings.onPause()
    }

    fun onCameraPermissionResult(granted: Boolean) {
        qrScanner.onPermissionResult(granted)
    }

    fun handleBack(): Boolean =
        qrScanner.handleBack() || settings.handleBack() || textEditor.handleBack() || imageViewer.handleBack()

    fun capture(folder: FolderPosition?): RetainedState =
        RetainedState(
            folder = folder,
            openText = textEditor.captureState(),
            openImagePath = imageViewer.capturePath(),
            settingsOpen = settings.isOpen,
            qrScannerOpen = qrScanner.isOpen,
        )

    fun release(closeNativeDocument: Boolean) {
        qrScanner.release()
        settings.release()
        textEditor.release(closeNativeDocument)
        imageViewer.release()
        browserRoot.show(true)
    }

    private fun onChanged(
        open: Boolean,
        refreshFolder: Boolean,
    ) {
        browserRoot.show(!open)
        settings.panel.importantForAccessibility =
            if (qrScanner.isOpen) {
                View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
            } else {
                View.IMPORTANT_FOR_ACCESSIBILITY_AUTO
            }
        onVisibility(open, refreshFolder)
    }
}

class MainActivity : Activity() {
    private val permissions = Permissions(this)
    private lateinit var browser: FolderBrowser
    private lateinit var overlays: FileOverlays
    private val service by lazy { Intent(this, PcAccessService::class.java) }
    private val header by lazy { findViewById<View>(R.id.header) }
    private val settingsSlot by lazy { findViewById<FrameLayout>(R.id.settings_slot) }
    private var styleApplied = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.main)
        val minRightPad = resources.getDimensionPixelSize(R.dimen.edge_safe)
        header.setOnApplyWindowInsetsListener { view, insets ->
            val gestureRight = insets.getInsets(WindowInsets.Type.systemGestures()).right
            val safeEnd = maxOf(minRightPad, gestureRight)
            if (view.paddingEnd != safeEnd) {
                view.setPaddingRelative(view.paddingStart, view.paddingTop, safeEnd, view.paddingBottom)
            }
            insets
        }
        val retained = lastNonConfigurationInstance as? RetainedState
        overlays =
            FileOverlays(
                activity = this,
                browserRoot = findViewById(R.id.browser_root),
                retained = retained,
                permissions = permissions,
                onTogglePcAccess = ::toggleAccess,
            ) { open, refreshFolder ->
                browser.observe(!open && Environment.isExternalStorageManager() && phone.access != null)
                if (!open && refreshFolder && Environment.isExternalStorageManager()) {
                    browser.load()
                }
            }
        browser =
            FolderBrowser(
                activity = this,
                restore = retained?.folder,
                onTogglePcAccess = ::toggleAccess,
                onOpenFile = overlays::open,
                onStyleReady = ::applyStyle,
            )
        onBackInvokedDispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT) {
            if (!overlays.handleBack() && !browser.back()) moveTaskToBack(true)
        }
    }

    override fun onRetainNonConfigurationInstance(): Any = overlays.capture(browser.position)

    override fun onDestroy() {
        overlays.release(closeNativeDocument = !isChangingConfigurations)
        super.onDestroy()
    }

    override fun onResume() {
        super.onResume()
        phone.observer = ::renderAccess
        if (Environment.isExternalStorageManager()) {
            phone.refreshStatus()
            if (!overlays.isOpen) {
                browser.load()
            } else {
                overlays.onResume()
            }
        } else {
            overlays.release(closeNativeDocument = true)
            stopService(service)
            phone.submit(request("close"))
            browser.message(R.string.storage_info, R.string.allow, permissions::storage)
            ensureHeaderStyle()
        }
        renderAccess(phone.access)
    }

    override fun onPause() {
        phone.observer = null
        overlays.onPause()
        browser.stop()
        super.onPause()
    }

    private fun ensureHeaderStyle() {
        if (styleApplied) return
        phone.submit(request("style")) { data ->
            if (!styleApplied && data != null) {
                applyStyle(RowStyle(this, data))
            }
        }
    }

    private fun applyStyle(style: RowStyle) {
        styleApplied = true
        settingsSlot.removeAllViews()
        settingsSlot.addView(
            ActionIconButton(
                context = this,
                style = style,
                strokes = style.actionIcons["settings"].orEmpty(),
                tintColor = style.ink,
                label = getString(R.string.settings_title),
                onPress = overlays::openSettings,
            ),
        )
        overlays.applyStyle(style)
        renderAccess(phone.access)
    }

    private fun renderAccess(value: Access?) {
        val allowed = Environment.isExternalStorageManager()
        browser.toolbar.renderPcAccess(allowed, value)
        overlays.renderAccess(allowed, value, phone.transportSettings)
        browser.observe(allowed && value != null && !overlays.isOpen)
    }

    private fun toggleAccess() {
        when {
            phone.access != null -> stopService(service)
            !permitted(Manifest.permission.POST_NOTIFICATIONS) -> permissions.notifications()
            else -> startForegroundService(service.setAction(PcAccessService.START))
        }
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        when (requestCode) {
            Permissions.NOTIFICATIONS ->
                if (permitted(Manifest.permission.POST_NOTIFICATIONS)) {
                    toggleAccess()
                } else {
                    AlertDialog
                        .Builder(this)
                        .setMessage(R.string.notifications_info)
                        .setPositiveButton(R.string.open_settings) { _, _ -> this.permissions.settings() }
                        .setNegativeButton(android.R.string.cancel, null)
                        .show()
                }
            Permissions.CAMERA -> overlays.onCameraPermissionResult(permitted(Manifest.permission.CAMERA))
        }
    }
}
