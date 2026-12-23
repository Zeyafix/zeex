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

class MainActivity : Activity() {
    private val permissions = Permissions(this)
    private lateinit var browser: FolderBrowser
    private val service by lazy { Intent(this, PcAccessService::class.java) }
    private val access by lazy { findViewById<Button>(R.id.access) }
    private var pairing: AlertDialog? = null
    private var pairingEndpoint: Pair<String, String?>? = null
    private var visible = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.main)
        browser = FolderBrowser(this, lastNonConfigurationInstance as? FolderPosition)
        onBackInvokedDispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT) {
            if (!browser.back()) moveTaskToBack(true)
        }
        access.setOnClickListener { toggleAccess() }
        findViewById<Button>(R.id.pair).setOnClickListener { pair() }
    }

    override fun onRetainNonConfigurationInstance(): Any? = browser.position

    override fun onResume() {
        super.onResume()
        visible = true
        phone.observer = ::renderAccess
        if (Environment.isExternalStorageManager()) {
            browser.load()
        } else {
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
        browser.observe(allowed && value != null)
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
