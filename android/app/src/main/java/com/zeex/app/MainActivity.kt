package com.zeex.app

import android.Manifest
import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.os.Bundle
import android.os.Environment
import android.view.View
import android.view.WindowManager
import android.widget.Button
import android.widget.TextView
import android.widget.Toast
import android.window.OnBackInvokedDispatcher
import java.util.concurrent.TimeUnit

private data class RetainedState(
    val folder: FolderPosition?,
    val openText: OpenTextState?,
    val openImagePath: String?,
)

private class FileOverlays(
    activity: Activity,
    private val browserRoot: View,
    retained: RetainedState?,
    private val onVisibility: (Boolean, Boolean) -> Unit,
) {
    private val textEditor = TextEditorPanel(activity, ::onChanged)
    private val imageViewer = ImageViewerPanel(activity, ::onChanged)
    private var pendingText: OpenTextState? = retained?.openText
    private var pendingImage: String? = retained?.openImagePath

    val isOpen: Boolean
        get() = textEditor.isOpen || imageViewer.isOpen

    fun applyStyle(style: RowStyle) {
        textEditor.applyStyle(style)
        imageViewer.applyStyle(style)
        val savedText = pendingText
        val savedImage = pendingImage
        pendingText = null
        pendingImage = null
        when {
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

    fun handleBack(): Boolean = textEditor.handleBack() || imageViewer.handleBack()

    fun capture(folder: FolderPosition?): RetainedState =
        RetainedState(
            folder = folder,
            openText = textEditor.captureState(),
            openImagePath = imageViewer.capturePath(),
        )

    fun release(closeNativeDocument: Boolean) {
        textEditor.release(closeNativeDocument)
        imageViewer.release()
        browserRoot.show(true)
    }

    private fun onChanged(
        open: Boolean,
        refreshFolder: Boolean,
    ) {
        browserRoot.show(!open)
        onVisibility(open, refreshFolder)
    }
}

class MainActivity : Activity() {
    private val permissions = Permissions(this)
    private lateinit var browser: FolderBrowser
    private lateinit var overlays: FileOverlays
    private val service by lazy { Intent(this, PcAccessService::class.java) }
    private val access by lazy { findViewById<Button>(R.id.access) }
    private var pairing: AlertDialog? = null
    private var pairingEndpoint: Pair<String, String?>? = null
    private var visible = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.main)
        val retained = lastNonConfigurationInstance as? RetainedState
        overlays =
            FileOverlays(
                activity = this,
                browserRoot = findViewById(R.id.browser_root),
                retained = retained,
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
                onOpenFile = overlays::open,
                onStyleReady = overlays::applyStyle,
            )
        onBackInvokedDispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT) {
            if (!overlays.handleBack() && !browser.back()) moveTaskToBack(true)
        }
        access.setOnClickListener { toggleAccess() }
        findViewById<Button>(R.id.pair).setOnClickListener { pair() }
    }

    override fun onRetainNonConfigurationInstance(): Any = overlays.capture(browser.position)

    override fun onDestroy() {
        overlays.release(closeNativeDocument = !isChangingConfigurations)
        super.onDestroy()
    }

    override fun onResume() {
        super.onResume()
        visible = true
        phone.observer = ::renderAccess
        if (Environment.isExternalStorageManager()) {
            if (!overlays.isOpen) {
                browser.load()
            }
        } else {
            overlays.release(closeNativeDocument = true)
            stopService(service)
            phone.submit(request("close"))
            browser.message(R.string.storage_info, R.string.allow, permissions::storage)
        }
        renderAccess(phone.access)
    }

    override fun onPause() {
        visible = false
        phone.observer = null
        dismissPairing()
        browser.stop()
        super.onPause()
    }

    private fun dismissPairing() {
        pairing?.dismiss()
        pairing = null
        pairingEndpoint = null
    }

    private fun renderAccess(value: Access?) {
        val allowed = Environment.isExternalStorageManager()
        access.show(allowed)
        access.setText(if (value == null) R.string.access else R.string.stop)
        findViewById<View>(R.id.connection).show(allowed && value != null)
        findViewById<TextView>(R.id.address).text = value?.summary
        browser.observe(allowed && value != null && !overlays.isOpen)
        val activePairing = allowed && value?.pairingCodeActive == true
        val sameEndpoint = value != null && pairingEndpoint == (value.url to value.fingerprint)
        if (!activePairing || !sameEndpoint) {
            dismissPairing()
        }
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
        if (requestCode == Permissions.NOTIFICATIONS) {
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
        }
    }

    private fun pair() {
        val current = phone.access ?: return
        phone.submit(command("issue_pc_pairing_code")) { result ->
            val issued = result?.optJSONObject("pairingCode")
            val active = phone.access
            val sameEndpoint =
                active != null && active.url == current.url && active.fingerprint == current.fingerprint
            if (visible && sameEndpoint) {
                if (issued != null) {
                    showCode(active, issued.getString("code"), issued.getLong("expiresAtUnixSecs"))
                } else {
                    Toast.makeText(this, R.string.code_failed, Toast.LENGTH_LONG).show()
                }
            }
        }
    }

    private fun showCode(
        current: Access,
        code: String,
        expiresAt: Long,
    ) {
        dismissPairing()
        pairingEndpoint = current.url to current.fingerprint
        phone.publish(current.copy(pairingCodeActive = true))
        val details = listOfNotNull(current.url, current.fingerprint).joinToString("\n\n")
        pairing =
            AlertDialog
                .Builder(this)
                .setTitle(R.string.pairing_code)
                .setMessage("$code\n\n$details")
                .setPositiveButton(android.R.string.ok, null)
                .create()
                .apply {
                    window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
                    show()
                    val remaining = TimeUnit.SECONDS.toMillis(expiresAt) - System.currentTimeMillis()
                    window?.decorView?.postDelayed({ dismiss() }, remaining.coerceAtLeast(0))
                }
    }
}
