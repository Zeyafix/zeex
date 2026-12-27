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
import android.widget.Toast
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
    internal lateinit var coordinator: TabViewCoordinator
    private val textEditor =
        TextEditorPanel(
            activity = activity,
            onVisibilityChanged = ::onChanged,
            onTabsRequested = { coordinator.toggleOverview() },
            onNavigationUpdated = { coordinator.syncNavigation(it) },
            onTabSwipe = { coordinator.handleHeaderSwipe(it) },
        )
    private val imageViewer =
        ImageViewerPanel(
            activity = activity,
            onVisibilityChanged = ::onChanged,
            onTabsRequested = { coordinator.toggleOverview() },
            onNavigationUpdated = { coordinator.syncNavigation(it) },
            onTabSwipe = { coordinator.handleHeaderSwipe(it) },
        )
    private lateinit var settings: SettingsPanel
    private lateinit var qrScanner: QrScannerPanel
    internal val fileOpen =
        FileOpenCoordinator(
            activity = activity,
            onOpenTextEditor = textEditor::open,
            onAssociationsChanged = {
                if (::settings.isInitialized) settings.refreshAssociations()
            },
        )
    private var pendingText: OpenTextState? = retained?.openText
    private var pendingImage: String? = retained?.openImagePath
    private var pendingSettings: Boolean = retained?.settingsOpen == true
    private var pendingQrScanner: Boolean = retained?.qrScannerOpen == true

    init {
        coordinator = TabViewCoordinator(activity, textEditor, imageViewer, ::onChanged)
        settings =
            SettingsPanel(
                activity = activity,
                fileOpen = fileOpen,
                onTogglePcAccess = onTogglePcAccess,
                onOpenQrScanner = { qrScanner.open() },
                onVisibilityChanged = { visible -> onChanged(isOpen, !visible) },
            )
        qrScanner =
            QrScannerPanel(
                activity = activity,
                onRequestCameraPermission = permissions::camera,
                onOpenAppSettings = permissions::settings,
                onPairingChanged = { settings.refreshAfterPairing() },
                onVisibilityChanged = { visible -> onChanged(isOpen, !visible) },
            )
    }

    val isOpen: Boolean
        get() = textEditor.isOpen || imageViewer.isOpen || settings.isOpen || qrScanner.isOpen

    val isQrScannerOpen: Boolean
        get() = qrScanner.isOpen

    fun bindLocation(target: FolderLocation) {
        coordinator.bind(target)
    }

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

    fun openSettings(focusPcAccess: Boolean = false) {
        settings.open(focusPcAccess = focusPcAccess)
    }

    fun renderAccess(
        allowed: Boolean,
        access: Access?,
        transportSettings: TransportSettings,
    ) {
        qrScanner.renderAccess(allowed, access)
        settings.renderAccess(allowed, access, transportSettings)
    }

    fun setLifecycleActive(active: Boolean) {
        if (active) {
            qrScanner.onResume()
            settings.onResume()
        } else {
            qrScanner.onPause()
        }
        imageViewer.setLifecycleActive(active)
    }

    fun onCameraPermissionResult(granted: Boolean) {
        qrScanner.onPermissionResult(granted)
    }

    fun handleBack(): Boolean =
        qrScanner.handleBack() || settings.handleBack() || textEditor.handleBack() || imageViewer.handleBack()

    fun capture(folder: FolderPosition?): RetainedState =
        RetainedState(
            folder = folder,
            openText = textEditor.retainedState,
            openImagePath = imageViewer.activePath,
            settingsOpen = settings.isOpen,
            qrScannerOpen = qrScanner.isOpen,
        )

    fun release(closeNativeDocument: Boolean) {
        fileOpen.dismiss()
        coordinator.tabCache.clear()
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
        settings.obscured = qrScanner.isOpen
        onVisibility(open, refreshFolder)
    }
}

private class PendingPairingPrompter(
    private val activity: Activity,
    private val onChanged: () -> Unit,
) {
    private var dialog: AlertDialog? = null
    private var activeChallengeId: String? = null
    private val dismissedChallenges = HashSet<String>()
    private var resumed = false

    fun onResume() {
        resumed = true
    }

    fun onPause() {
        resumed = false
        dismiss()
    }

    fun release() {
        resumed = false
        dismissedChallenges.clear()
        dismiss()
    }

    fun sync(
        allowed: Boolean,
        access: Access?,
        suppressed: Boolean,
    ) {
        val pending = if (allowed) access?.pendingPairings.orEmpty() else emptyList()
        val liveIds = pending.mapTo(HashSet()) { it.challengeId }
        dismissedChallenges.retainAll(liveIds)
        val activeAccess = allowed && access != null
        if (!resumed || !activeAccess || suppressed) {
            dismiss()
            return
        }
        val currentId = activeChallengeId
        if (currentId != null && !liveIds.contains(currentId)) {
            dismiss()
        }
        if (dialog == null) {
            val next = pending.firstOrNull { !dismissedChallenges.contains(it.challengeId) }
            if (next != null) {
                showPrompt(next)
            }
        }
    }

    private fun showPrompt(item: PendingPairing) {
        dismiss()
        val clientLabel = item.clientLabel.ifBlank { activity.getString(R.string.qr_unknown_pc) }
        val transportLabel =
            activity.getString(if (item.isHttp) R.string.transport_trusted_http else R.string.transport_tls)
        val message =
            if (item.isHttp) {
                activity.getString(R.string.pairing_confirm_body_http, clientLabel, transportLabel)
            } else {
                activity.getString(
                    R.string.pairing_confirm_body_tls,
                    clientLabel,
                    transportLabel,
                    item.verificationCode.orEmpty(),
                )
            }
        var decided = false
        activeChallengeId = item.challengeId
        dialog =
            AlertDialog
                .Builder(activity)
                .setTitle(R.string.qr_confirm_title)
                .setMessage(message)
                .setPositiveButton(R.string.qr_approve_action) { _, _ ->
                    decided = true
                    submitDecision(item.challengeId, approve = true)
                }.setNegativeButton(R.string.qr_reject_action) { _, _ ->
                    decided = true
                    submitDecision(item.challengeId, approve = false)
                }.setOnDismissListener {
                    dialog = null
                    activeChallengeId = null
                    if (!decided) {
                        dismissedChallenges.add(item.challengeId)
                    }
                }.show()
    }

    private fun submitDecision(
        challengeId: String,
        approve: Boolean,
    ) {
        val op = if (approve) "approve_pc_pairing" else "reject_pc_pairing"
        val payload = command(op) { put("challengeId", challengeId) }
        activity.phone.submitRaw(payload) { response ->
            val ok = response != null && !response.has("error")
            val toastRes =
                when {
                    ok && approve -> R.string.qr_pairing_approved
                    ok -> R.string.qr_pairing_rejected
                    else -> R.string.action_failed
                }
            Toast.makeText(activity, toastRes, Toast.LENGTH_SHORT).show()
            onChanged()
        }
    }

    private fun dismiss() {
        dialog?.setOnDismissListener(null)
        dialog?.dismiss()
        dialog = null
        activeChallengeId = null
    }
}

class MainActivity : Activity() {
    private val permissions = Permissions(this)
    private val refreshCoordinator = FolderRefreshCoordinator()
    private lateinit var browser: FolderBrowser
    private lateinit var overlays: FileOverlays
    private lateinit var pairingPrompter: PendingPairingPrompter
    private val service by lazy { Intent(this, PcAccessService::class.java) }
    private val topBar by lazy { findViewById<View>(R.id.top_bar) }
    private val settingsSlot by lazy { findViewById<FrameLayout>(R.id.settings_slot) }
    private val mediaReceiver by lazy {
        StorageMediaReceiver { browser.volumesPanel.sync(browser.activeVolume, browser::load) }
    }
    private var styleApplied = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.main)
        val minRightPad = resources.getDimensionPixelSize(R.dimen.edge_safe)
        topBar.setOnApplyWindowInsetsListener { view, insets ->
            val gestureRight = insets.getInsets(WindowInsets.Type.systemGestures()).right
            val safeEnd = maxOf(minRightPad, gestureRight)
            if (view.paddingEnd != safeEnd) {
                view.setPaddingRelative(view.paddingStart, view.paddingTop, safeEnd, view.paddingBottom)
            }
            insets
        }
        val retained = lastNonConfigurationInstance as? RetainedState
        pairingPrompter = PendingPairingPrompter(this) { phone.refreshStatus() }
        overlays =
            FileOverlays(
                activity = this,
                browserRoot = findViewById(R.id.browser_root),
                retained = retained,
                permissions = permissions,
                onTogglePcAccess = ::toggleAccess,
            ) { open, refreshFolder ->
                applyFolderRefresh(
                    activity = this,
                    browser = browser,
                    transition =
                        refreshCoordinator.onOverlayChanged(
                            open = open,
                            refreshFolder = refreshFolder,
                            storageAllowed = Environment.isExternalStorageManager(),
                            pcAccessEnabled = phone.access != null,
                        ),
                )
            }
        browser =
            FolderBrowser(
                activity = this,
                restore = retained?.folder,
                onOpenPcAccessSettings = { overlays.openSettings(focusPcAccess = true) },
                onOpenFile = overlays::open,
                onOpenUnknownFile = overlays.fileOpen::openUnknownFile,
                onStyleReady = ::applyStyle,
            )
        overlays.bindLocation(browser.location)
        browser.savedFolderScrollFor = overlays.coordinator.tabCache::getFolderScroll
        browser.onFolderScrollSettled = { tabId, first, top ->
            overlays.coordinator.tabCache.saveFolderScroll(tabId, first, top)
            persistCacheToBridge(this, overlays.coordinator.tabCache)
        }
        browser.onInitialNavigation = overlays.coordinator::restoreInitialActiveView
        if (Environment.isExternalStorageManager()) {
            phone.submitRaw(request("load_ui_state")) { raw ->
                applyDecodedUiState(overlays.coordinator.tabCache, raw)
            }
        }
        onBackInvokedDispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT) {
            if (!browser.location.dismiss() && !overlays.handleBack() && !browser.back()) moveTaskToBack(true)
        }
    }

    override fun onRetainNonConfigurationInstance(): Any = overlays.capture(browser.position)

    override fun onDestroy() {
        pairingPrompter.release()
        overlays.release(closeNativeDocument = false)
        super.onDestroy()
    }

    override fun onResume() {
        super.onResume()
        pairingPrompter.onResume()
        phone.observer = ::renderAccess
        if (Environment.isExternalStorageManager()) {
            mediaReceiver.register(this)
            phone.refreshStatus()
            if (!overlays.isOpen) {
                browser.load()
                browser.volumesPanel.sync(browser.activeVolume, browser::load)
            } else {
                overlays.setLifecycleActive(true)
            }
        } else {
            mediaReceiver.unregister(this)
            refreshCoordinator.reset()
            overlays.release(closeNativeDocument = true)
            stopService(service)
            phone.submit(request("close"))
            browser.message(R.string.storage_info, R.string.allow, permissions::storage)
            ensureHeaderStyle()
        }
        renderAccess(phone.access)
    }

    override fun onPause() {
        mediaReceiver.unregister(this)
        phone.observer = null
        pairingPrompter.onPause()
        if (Environment.isExternalStorageManager()) {
            overlays.coordinator.persistLifecycleSnapshot(browser.position)
        }
        overlays.setLifecycleActive(false)
        browser.stop()
        super.onPause()
    }

    override fun onStop() {
        if (Environment.isExternalStorageManager()) {
            overlays.coordinator.persistLifecycleSnapshot(browser.position)
        }
        super.onStop()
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
                onPress = { overlays.openSettings() },
            ),
        )
        overlays.applyStyle(style)
        renderAccess(phone.access)
    }

    private fun renderAccess(value: Access?) {
        val allowed = Environment.isExternalStorageManager()
        browser.toolbar.renderPcAccess(allowed, value)
        overlays.renderAccess(allowed, value, phone.transportSettings)
        pairingPrompter.sync(allowed, value, overlays.isQrScannerOpen)
        applyFolderRefresh(
            activity = this,
            browser = browser,
            transition =
                refreshCoordinator.onAccessChanged(
                    overlayOpen = overlays.isOpen,
                    storageAllowed = allowed,
                    pcAccessEnabled = value != null,
                ),
        )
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
