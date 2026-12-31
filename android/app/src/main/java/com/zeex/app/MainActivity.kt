package com.zeex.app

import android.Manifest
import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.os.Bundle
import android.os.Environment
import android.view.KeyEvent
import android.view.View
import android.view.WindowInsets
import android.widget.FrameLayout
import android.widget.Toast
import android.window.OnBackInvokedDispatcher

private data class RetainedState(
    val folder: FolderPosition?,
    val openText: OpenTextState?,
    val openImagePath: String?,
    val settings: SettingsOverlaySnapshot,
)

private fun consumeOpenPcAccessIntent(intent: Intent?): Boolean {
    if (intent == null) return false
    val open = intent.getBooleanExtra(PcAccessService.EXTRA_OPEN_PC_ACCESS, false)
    if (open) {
        intent.removeExtra(PcAccessService.EXTRA_OPEN_PC_ACCESS)
    }
    return open
}

private fun togglePcAccessService(
    activity: Activity,
    service: Intent,
    permissions: Permissions,
) {
    when {
        activity.phone.access != null -> activity.stopService(service)
        !activity.permitted(Manifest.permission.POST_NOTIFICATIONS) -> permissions.notifications()
        else -> activity.startForegroundService(service.setAction(PcAccessService.START))
    }
}

private class FileOverlays(
    activity: Activity,
    private val browserRoot: View,
    retained: RetainedState?,
    permissions: Permissions,
    onTogglePcAccess: () -> Unit,
    private val onVisibility: (Boolean, Boolean) -> Unit,
) {
    internal lateinit var coordinator: TabViewCoordinator
    internal val appIcons = AppIconCache(activity)
    internal var onFileAssociationsUpdated: (() -> Unit)? = null
    private val router = SettingsOverlayRouter()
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
    private lateinit var pcAccess: PcAccessPanel
    private lateinit var qrScanner: QrScannerPanel
    internal val fileOpen =
        FileOpenCoordinator(
            activity = activity,
            appIcons = appIcons,
            onOpenTextEditor = textEditor::open,
            onAssociationsChanged = {
                if (::settings.isInitialized) settings.refreshAssociations()
                onFileAssociationsUpdated?.invoke()
            },
        )
    private var pendingText: OpenTextState? = retained?.openText
    private var pendingImage: String? = retained?.openImagePath
    private var pendingOverlay: SettingsOverlaySnapshot = retained?.settings ?: SettingsOverlaySnapshot()

    init {
        coordinator = TabViewCoordinator(activity, textEditor, imageViewer, ::onChanged)
        settings =
            SettingsPanel(
                activity = activity,
                fileOpen = fileOpen,
                onCategoryChanged = { category ->
                    if (router.settingsOpen) {
                        router.openCategory(category)
                    }
                },
                onVisibilityChanged = { visible ->
                    val closedAll = if (visible) false else router.markClosed(SettingsScreenKind.Settings)
                    onChanged(isOpen, closedAll)
                },
            )
        pcAccess =
            PcAccessPanel(
                activity = activity,
                onTogglePcAccess = onTogglePcAccess,
                onOpenQrScanner = {
                    router.openQrScanner()
                    qrScanner.open()
                },
                onVisibilityChanged = { visible ->
                    val closedAll = if (visible) false else router.markClosed(SettingsScreenKind.PcAccess)
                    onChanged(isOpen, closedAll)
                },
            )
        qrScanner =
            QrScannerPanel(
                activity = activity,
                onRequestCameraPermission = permissions::camera,
                onOpenAppSettings = permissions::settings,
                onPairingChanged = { pcAccess.refreshAfterPairing() },
                onVisibilityChanged = { visible ->
                    val closedAll = if (visible) false else router.markClosed(SettingsScreenKind.QrScanner)
                    onChanged(isOpen, closedAll)
                },
            )
    }

    val isOpen: Boolean
        get() = textEditor.isOpen || imageViewer.isOpen || router.anyOpen

    val isQrScannerOpen: Boolean
        get() = qrScanner.isOpen

    fun applyStyle(style: RowStyle) {
        textEditor.applyStyle(style)
        imageViewer.applyStyle(style)
        settings.applyStyle(style)
        pcAccess.applyStyle(style)
        qrScanner.applyStyle(style)
        val savedText = pendingText
        val savedImage = pendingImage
        val savedOverlay = pendingOverlay
        pendingText = null
        pendingImage = null
        pendingOverlay = SettingsOverlaySnapshot()
        when {
            savedOverlay.pcAccessOpen || savedOverlay.qrScannerOpen -> {
                router.restore(savedOverlay)
                pcAccess.open()
                if (savedOverlay.qrScannerOpen) qrScanner.open()
            }
            savedOverlay.settingsOpen -> {
                router.restore(savedOverlay)
                settings.open(savedOverlay.settingsCategory)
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

    fun openSettings(destination: SettingsDestination = SettingsDestination.General) {
        router.open(destination)
        when (destination) {
            SettingsDestination.General -> {
                if (qrScanner.isOpen) qrScanner.release()
                pcAccess.closeSilently()
                settings.open(null)
            }
            SettingsDestination.PcAccess -> {
                if (qrScanner.isOpen) qrScanner.release()
                settings.closeSilently()
                pcAccess.open()
            }
        }
    }

    fun renderAccess(
        allowed: Boolean,
        access: Access?,
        transportSettings: TransportSettings,
    ) {
        qrScanner.renderAccess(allowed, access)
        pcAccess.renderAccess(allowed, access, transportSettings)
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

    fun handleKeyEvent(event: KeyEvent): Boolean = !router.anyOpen && textEditor.handleKeyEvent(event)

    fun handleBack(): Boolean =
        qrScanner.handleBack() ||
            pcAccess.handleBack() ||
            settings.handleBack() ||
            textEditor.handleBack() ||
            imageViewer.handleBack()

    fun capture(folder: FolderPosition?): RetainedState =
        RetainedState(
            folder = folder,
            openText = textEditor.retainedState,
            openImagePath = imageViewer.activePath,
            settings = router.snapshot(),
        )

    fun release(closeNativeDocument: Boolean) {
        fileOpen.dismiss()
        coordinator.tabCache.clear()
        coordinator.previewCache.clear()
        router.clear()
        qrScanner.release()
        pcAccess.release()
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
        pcAccess.obscured = router.pcAccessObscured || qrScanner.isOpen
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

private fun bindBrowserCallbacks(
    activity: Activity,
    browser: FolderBrowser,
    overlays: FileOverlays,
) {
    overlays.coordinator.bind(browser.location)
    overlays.coordinator.currentFolderScrollProvider = { browser.currentScroll }
    browser.savedFolderScrollFor = overlays.coordinator.tabCache::getFolderScroll
    browser.onFolderScrollSettled = { tabId, scroll ->
        if (overlays.coordinator.tabCache.saveFolderScroll(tabId, scroll)) {
            persistCacheToBridge(activity, overlays.coordinator.tabCache)
        }
    }
    browser.onInitialNavigation = overlays.coordinator::restoreInitialActiveView
    browser.rowAppIconFor = { row, onReady ->
        val saved = overlays.fileOpen.store.getForFile(row.name)
        val key = resolveAndroidRowIconKey(row.name, row.viewerKind, saved)
        overlays.appIcons.getOrSchedule(key, onReady)
    }
    overlays.onFileAssociationsUpdated = browser.refreshRowIcons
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
    private var pendingOpenPcAccess = false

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
        pendingOpenPcAccess = retained == null && consumeOpenPcAccessIntent(intent)
        pairingPrompter = PendingPairingPrompter(this) { phone.refreshStatus() }
        overlays =
            FileOverlays(
                activity = this,
                browserRoot = findViewById(R.id.browser_root),
                retained = retained,
                permissions = permissions,
                onTogglePcAccess = { togglePcAccessService(this, service, permissions) },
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
                onOpenPcAccessSettings = { overlays.openSettings(SettingsDestination.PcAccess) },
                onOpenFile = overlays::open,
                onOpenUnknownFile = overlays.fileOpen::openUnknownFile,
                onStyleReady = ::applyStyle,
            )
        bindBrowserCallbacks(this, browser, overlays)
        if (Environment.isExternalStorageManager()) {
            phone.submitRaw(request("load_ui_state")) { raw ->
                applyDecodedUiState(overlays.coordinator.tabCache, raw)
            }
        }
        onBackInvokedDispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT) {
            if (!browser.location.dismiss() && !overlays.handleBack() && !browser.back()) moveTaskToBack(true)
        }
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (::overlays.isInitialized && overlays.handleKeyEvent(event)) {
            return true
        }
        return super.dispatchKeyEvent(event)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        if (consumeOpenPcAccessIntent(intent)) {
            if (styleApplied) {
                overlays.openSettings(SettingsDestination.PcAccess)
            } else {
                pendingOpenPcAccess = true
            }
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
        overlays.appIcons.clearExternal()
        pairingPrompter.onResume()
        phone.observer = ::renderAccess
        if (Environment.isExternalStorageManager()) {
            mediaReceiver.register(this)
            phone.refreshStatus()
            phone.submit(request("trigger_thumbnail_orphan_check"))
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
            if (!styleApplied) {
                phone.submit(request("style")) { data ->
                    if (!styleApplied && data != null) {
                        applyStyle(RowStyle(this, data))
                    }
                }
            }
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
                onPress = { overlays.openSettings(SettingsDestination.General) },
            ),
        )
        overlays.applyStyle(style)
        if (pendingOpenPcAccess) {
            pendingOpenPcAccess = false
            overlays.openSettings(SettingsDestination.PcAccess)
        }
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

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        when (requestCode) {
            Permissions.NOTIFICATIONS ->
                if (permitted(Manifest.permission.POST_NOTIFICATIONS)) {
                    togglePcAccessService(this, service, this.permissions)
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
