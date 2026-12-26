package com.zeex.app

import android.app.Activity
import android.app.AlertDialog
import android.app.UiModeManager
import android.os.Environment
import android.view.LayoutInflater
import android.view.View
import android.widget.Button
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Switch
import android.widget.TextView
import android.widget.Toast
import org.json.JSONArray
import org.json.JSONObject
import java.text.DateFormat
import java.util.Date
import java.util.concurrent.TimeUnit

private data class ActivePcSession(
    val sessionId: String,
    val clientLabel: String,
    val isHttp: Boolean,
    val wsConnected: Boolean,
    val createdAtUnixSecs: Long,
) {
    val transportLabel: String
        get() = if (isHttp) "Trusted HTTP" else "TLS"

    val displayName: String
        get() = clientLabel.ifBlank { sessionId }

    companion object {
        fun from(data: JSONObject): ActivePcSession =
            ActivePcSession(
                sessionId = data.getString("sessionId"),
                clientLabel = data.optString("clientLabel", ""),
                isHttp = data.optString("transportMode", TransportSettings.MODE_TLS) == TransportSettings.MODE_HTTP,
                wsConnected = data.optBoolean("wsConnected", false),
                createdAtUnixSecs = data.optLong("createdAtUnixSecs", 0L),
            )
    }
}

private class SettingsDialogs(
    private val activity: Activity,
) {
    private var active: AlertDialog? = null

    fun dismissAll() {
        dismissDialog()
    }

    fun dismissDialog() {
        active?.dismiss()
        active = null
    }

    fun confirmAllowHttp(
        onConfirm: () -> Unit,
        onCancel: () -> Unit,
    ) {
        dismissDialog()
        var confirmed = false
        active =
            AlertDialog
                .Builder(activity)
                .setTitle(R.string.http_warning_title)
                .setMessage(R.string.http_warning_body)
                .setPositiveButton(R.string.http_warning_confirm) { _, _ ->
                    confirmed = true
                    onConfirm()
                }.setNegativeButton(R.string.cancel_action, null)
                .setOnDismissListener { if (!confirmed) onCancel() }
                .show()
    }

    fun confirmRevokeAll(
        count: Int,
        onConfirm: () -> Unit,
    ) {
        dismissDialog()
        active =
            AlertDialog
                .Builder(activity)
                .setTitle(R.string.revoke_all_sessions)
                .setMessage(activity.getString(R.string.revoke_all_confirm, count))
                .setPositiveButton(R.string.revoke_all_sessions) { _, _ -> onConfirm() }
                .setNegativeButton(R.string.cancel_action, null)
                .show()
    }

    fun confirmResetAllAssociations(
        count: Int,
        onConfirm: () -> Unit,
    ) {
        dismissDialog()
        active =
            AlertDialog
                .Builder(activity)
                .setTitle(R.string.reset_all_associations)
                .setMessage(activity.getString(R.string.reset_all_associations_confirm, count))
                .setPositiveButton(R.string.reset_all_associations) { _, _ -> onConfirm() }
                .setNegativeButton(R.string.cancel_action, null)
                .show()
    }
}

private class FileAssociationsSection(
    private val activity: Activity,
    private val dialogs: SettingsDialogs,
    private val coordinator: FileOpenCoordinator,
) {
    private val header: TextView = activity.findViewById(R.id.settings_associations_header)
    private val resetAllButton: Button = activity.findViewById(R.id.settings_associations_reset_all)
    private val listContainer: LinearLayout = activity.findViewById(R.id.settings_associations_list)
    private val emptyView: TextView = activity.findViewById(R.id.settings_associations_empty)

    init {
        resetAllButton.setOnClickListener {
            val count = coordinator.store.listAll().size
            if (count > 0) {
                dialogs.confirmResetAllAssociations(count) {
                    coordinator.store.clear()
                    Toast.makeText(activity, R.string.all_associations_reset_done, Toast.LENGTH_SHORT).show()
                    render()
                }
            }
        }
    }

    fun render() {
        val items = coordinator.store.listAll()
        header.text =
            if (items.isEmpty()) {
                activity.getString(R.string.settings_file_associations)
            } else {
                activity.getString(R.string.settings_file_associations_count, items.size)
            }
        resetAllButton.show(items.isNotEmpty())
        emptyView.show(items.isEmpty())
        listContainer.removeAllViews()
        val inflater = LayoutInflater.from(activity)
        for (item in items) {
            val row = inflater.inflate(R.layout.file_association_item, listContainer, false)
            bindRow(row, item)
            listContainer.addView(row)
        }
    }

    private fun bindRow(
        row: View,
        item: SavedOpenAssociation,
    ) {
        row.findViewById<TextView>(R.id.assoc_type_key).text = item.typeKey
        val handlerLabel =
            when (val handler = item.handler) {
                SavedOpenHandler.ZeexTextEditor -> activity.getString(R.string.zeex_text_editor_name)
                is SavedOpenHandler.ExternalApp -> handler.displayName
            }
        row.findViewById<TextView>(R.id.assoc_handler_label).text = handlerLabel
        row.findViewById<Button>(R.id.assoc_change).apply {
            contentDescription = activity.getString(R.string.change_association_for, item.typeKey)
            setOnClickListener { coordinator.showChangeDialog(item.typeKey) }
        }
        row.findViewById<Button>(R.id.assoc_reset).apply {
            contentDescription = activity.getString(R.string.reset_association_for, item.typeKey)
            setOnClickListener {
                coordinator.store.remove(item.typeKey)
                val msg = activity.getString(R.string.association_reset_done, item.typeKey)
                Toast.makeText(activity, msg, Toast.LENGTH_SHORT).show()
                render()
            }
        }
    }
}

private class PendingPairingsSection(
    private val activity: Activity,
    private val onChanged: () -> Unit,
) {
    private val section: View = activity.findViewById(R.id.settings_pending_section)
    private val header: TextView = activity.findViewById(R.id.settings_pending_header)
    private val listContainer: LinearLayout = activity.findViewById(R.id.settings_pending_list)
    private var lastRendered: List<PendingPairing>? = null

    fun clear() {
        lastRendered = null
        section.show(false)
        listContainer.removeAllViews()
    }

    fun render(
        allowed: Boolean,
        pending: List<PendingPairing>,
    ) {
        val visible = if (allowed) pending else emptyList()
        if (visible == lastRendered) return
        lastRendered = visible
        section.show(visible.isNotEmpty())
        listContainer.removeAllViews()
        if (visible.isEmpty()) return
        header.text = activity.getString(R.string.settings_pending_pairings_count, visible.size)
        val inflater = LayoutInflater.from(activity)
        for (item in visible) {
            val row = inflater.inflate(R.layout.pc_pairing_item, listContainer, false)
            bindRow(row, item)
            listContainer.addView(row)
        }
    }

    private fun bindRow(
        row: View,
        item: PendingPairing,
    ) {
        val clientLabel = item.clientLabel.ifBlank { activity.getString(R.string.qr_unknown_pc) }
        row.findViewById<TextView>(R.id.pairing_client_label).text = clientLabel
        row.findViewById<TextView>(R.id.pairing_transport).text = item.transportLabel
        val codeView = row.findViewById<TextView>(R.id.pairing_sas_code)
        val showCode = !item.isHttp && !item.verificationCode.isNullOrBlank()
        codeView.show(showCode)
        codeView.text = item.verificationCode.orEmpty()
        val hintView = row.findViewById<TextView>(R.id.pairing_hint)
        hintView.setText(if (item.isHttp) R.string.pairing_http_warning_hint else R.string.pairing_code_match_hint)
        hintView.setTextColor(activity.getColor(if (item.isHttp) R.color.danger else R.color.muted))
        val approveButton = row.findViewById<Button>(R.id.pairing_approve)
        val rejectButton = row.findViewById<Button>(R.id.pairing_reject)
        approveButton.setOnClickListener {
            approveButton.isEnabled = false
            rejectButton.isEnabled = false
            submitDecision(item.challengeId, approve = true)
        }
        rejectButton.setOnClickListener {
            approveButton.isEnabled = false
            rejectButton.isEnabled = false
            submitDecision(item.challengeId, approve = false)
        }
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
}

private class SessionListSection(
    private val activity: Activity,
    private val dialogs: SettingsDialogs,
    private val onChanged: () -> Unit,
) {
    private val header: TextView = activity.findViewById(R.id.settings_sessions_header)
    private val revokeAllButton: Button = activity.findViewById(R.id.settings_revoke_all)
    private val listContainer: LinearLayout = activity.findViewById(R.id.settings_sessions_list)
    private val emptyView: TextView = activity.findViewById(R.id.settings_sessions_empty)
    private val timeFormat: DateFormat = DateFormat.getTimeInstance(DateFormat.SHORT)
    private var currentSessions: List<ActivePcSession> = emptyList()
    private var generation = 0

    init {
        revokeAllButton.setOnClickListener { confirmRevokeAll() }
    }

    fun clear() {
        generation++
        render(emptyList())
    }

    fun refresh(allowed: Boolean) {
        if (!allowed) {
            clear()
            return
        }
        val current = ++generation
        activity.phone.submitRaw(command("list_pc_sessions")) { response ->
            if (current != generation) return@submitRaw
            if (response == null || response.has("error")) {
                render(emptyList())
            } else {
                render(parseSessions(response.optJSONArray("sessions")))
            }
        }
    }

    private fun parseSessions(array: JSONArray?): List<ActivePcSession> {
        if (array == null) return emptyList()
        val items = ArrayList<ActivePcSession>(array.length())
        for (i in 0 until array.length()) {
            items.add(ActivePcSession.from(array.getJSONObject(i)))
        }
        return items
    }

    private fun render(sessions: List<ActivePcSession>) {
        currentSessions = sessions
        header.text =
            if (sessions.isEmpty()) {
                activity.getString(R.string.settings_sessions_section)
            } else {
                activity.getString(R.string.settings_sessions_count, sessions.size)
            }
        revokeAllButton.show(sessions.isNotEmpty())
        emptyView.show(sessions.isEmpty())
        listContainer.removeAllViews()
        val inflater = LayoutInflater.from(activity)
        for (session in sessions) {
            val row = inflater.inflate(R.layout.pc_session_item, listContainer, false)
            bindSessionRow(row, session)
            listContainer.addView(row)
        }
    }

    private fun bindSessionRow(
        row: View,
        session: ActivePcSession,
    ) {
        val label = session.displayName
        row.findViewById<TextView>(R.id.session_label).text = label
        val connectedAt = timeFormat.format(Date(TimeUnit.SECONDS.toMillis(session.createdAtUnixSecs)))
        val metaRes = if (session.wsConnected) R.string.session_meta_live else R.string.session_meta_idle
        row.findViewById<TextView>(R.id.session_meta).text =
            activity.getString(metaRes, session.transportLabel, connectedAt)
        row.findViewById<Button>(R.id.session_revoke).apply {
            contentDescription = activity.getString(R.string.revoke_session_for, label)
            setOnClickListener { revokeOne(session.sessionId) }
        }
    }

    private fun revokeOne(targetSessionId: String) {
        val payload = command("revoke_pc_session") { put("targetSessionId", targetSessionId) }
        activity.phone.submitRaw(payload) { response ->
            if (response == null || response.has("error")) {
                Toast.makeText(activity, R.string.action_failed, Toast.LENGTH_SHORT).show()
            } else {
                Toast.makeText(activity, R.string.session_revoked, Toast.LENGTH_SHORT).show()
            }
            onChanged()
        }
    }

    private fun confirmRevokeAll() {
        val count = currentSessions.size
        if (count == 0) return
        dialogs.confirmRevokeAll(count) {
            activity.phone.submitRaw(command("revoke_all_pc_sessions")) { response ->
                if (response == null || response.has("error")) {
                    Toast.makeText(activity, R.string.action_failed, Toast.LENGTH_SHORT).show()
                } else {
                    Toast.makeText(activity, R.string.all_sessions_revoked, Toast.LENGTH_SHORT).show()
                }
                onChanged()
            }
        }
    }
}

private class TransportSection(
    private val activity: Activity,
    private val dialogs: SettingsDialogs,
    private val onUpdated: () -> Unit,
) {
    private val allowHttpSwitch: Switch = activity.findViewById(R.id.settings_allow_http)
    private val httpNote: TextView = activity.findViewById(R.id.settings_http_note)
    private val resetOnDisableSwitch: Switch = activity.findViewById(R.id.settings_reset_on_disable)
    private val resetOnNetworkSwitch: Switch = activity.findViewById(R.id.settings_reset_on_network)
    private val resetDefaultsButton: Button = activity.findViewById(R.id.settings_reset_tls)
    private var currentSettings: TransportSettings = activity.phone.transportSettings
    private var storageAllowed = false
    private var binding = false

    init {
        allowHttpSwitch.setOnCheckedChangeListener { view, checked ->
            if (!binding && view.isShown) onAllowHttpToggled(checked)
        }
        resetOnDisableSwitch.setOnCheckedChangeListener { view, checked ->
            if (!binding && view.isShown) {
                submitTransportUpdate(currentSettings.copy(autoResetHttpToTlsOnDisable = checked))
            }
        }
        resetOnNetworkSwitch.setOnCheckedChangeListener { view, checked ->
            if (!binding && view.isShown) {
                submitTransportUpdate(currentSettings.copy(autoResetHttpToTlsOnNetworkChange = checked))
            }
        }
        resetDefaultsButton.setOnClickListener { resetToDefaults() }
    }

    fun render(
        allowed: Boolean,
        settings: TransportSettings,
    ) {
        storageAllowed = allowed
        currentSettings = settings
        binding = true
        allowHttpSwitch.isEnabled = allowed
        resetOnDisableSwitch.isEnabled = allowed
        resetOnNetworkSwitch.isEnabled = allowed
        allowHttpSwitch.isChecked = settings.isHttp
        resetOnDisableSwitch.isChecked = settings.autoResetHttpToTlsOnDisable
        resetOnNetworkSwitch.isChecked = settings.autoResetHttpToTlsOnNetworkChange
        httpNote.setText(if (settings.isHttp) R.string.http_active_note else R.string.http_default_note)
        httpNote.setTextColor(activity.getColor(if (settings.isHttp) R.color.danger else R.color.muted))
        val canReset = allowed && !settings.isSecureDefault
        resetDefaultsButton.isEnabled = canReset
        resetDefaultsButton.alpha = if (canReset) 1f else DISABLED_ALPHA
        binding = false
    }

    private fun onAllowHttpToggled(checked: Boolean) {
        if (!storageAllowed) {
            render(false, currentSettings)
            return
        }
        if (checked) {
            binding = true
            allowHttpSwitch.isChecked = false
            binding = false
            dialogs.confirmAllowHttp(
                onConfirm = {
                    submitTransportUpdate(
                        currentSettings.copy(
                            securityMode = TransportSettings.MODE_HTTP,
                            allowHttpOverrideAcknowledged = true,
                        ),
                    )
                },
                onCancel = { render(storageAllowed, currentSettings) },
            )
        } else {
            submitTransportUpdate(
                currentSettings.copy(
                    securityMode = TransportSettings.MODE_TLS,
                    allowHttpOverrideAcknowledged = false,
                ),
            )
        }
    }

    private fun submitTransportUpdate(next: TransportSettings) {
        val payload = command("update_pc_access_transport") { put("settings", next.toJson()) }
        activity.phone.submitRaw(payload) { response ->
            if (response == null || response.has("error")) {
                Toast.makeText(activity, R.string.transport_update_failed, Toast.LENGTH_LONG).show()
                render(storageAllowed, currentSettings)
            } else {
                val updated = TransportSettings.from(response.optJSONObject("settings")) ?: next
                activity.phone.publishTransportSettings(updated)
            }
            onUpdated()
        }
    }

    private fun resetToDefaults() {
        activity.phone.submitRaw(command("reset_pc_access_transport")) { response ->
            if (response == null || response.has("error")) {
                Toast.makeText(activity, R.string.transport_update_failed, Toast.LENGTH_LONG).show()
            } else {
                val updated = TransportSettings.from(response.optJSONObject("settings")) ?: TransportSettings()
                activity.phone.publishTransportSettings(updated)
                Toast.makeText(activity, R.string.transport_reset_done, Toast.LENGTH_SHORT).show()
            }
            onUpdated()
        }
    }

    private companion object {
        const val DISABLED_ALPHA = 0.35f
    }
}

internal class SettingsPanel(
    private val activity: Activity,
    fileOpen: FileOpenCoordinator,
    private val onTogglePcAccess: () -> Unit,
    private val onOpenQrScanner: () -> Unit,
    private val onVisibilityChanged: (Boolean) -> Unit,
) {
    private val panel: View = activity.findViewById(R.id.settings_panel)
    private val scroll: ScrollView = activity.findViewById(R.id.settings_scroll)
    private val pcSection: View = activity.findViewById(R.id.settings_pc_section)
    private val backSlot: FrameLayout = activity.findViewById(R.id.settings_back_slot)
    private val darkThemeSwitch: Switch = activity.findViewById(R.id.settings_dark_theme)
    private val pcAccessSwitch: Switch = activity.findViewById(R.id.settings_pc_access)
    private val pcStatus: TextView = activity.findViewById(R.id.settings_pc_status)
    private val endpointGroup: View = activity.findViewById(R.id.settings_endpoint_group)
    private val pcUrl: TextView = activity.findViewById(R.id.settings_pc_url)
    private val fingerprintGroup: View = activity.findViewById(R.id.settings_fingerprint_group)
    private val pcFingerprint: TextView = activity.findViewById(R.id.settings_pc_fingerprint)
    private val scanQrButton: Button = activity.findViewById(R.id.settings_scan_qr)
    private val dialogs = SettingsDialogs(activity)
    private val updates = AppUpdaterSection(activity)
    private val associations = FileAssociationsSection(activity, dialogs, fileOpen)
    private val pendingPairings = PendingPairingsSection(activity, ::syncAfterMutation)
    private val sessions = SessionListSection(activity, dialogs, ::syncAfterMutation)
    private val transport = TransportSection(activity, dialogs, ::syncAfterMutation)

    private var binding = false
    private var storageAllowed = false
    private var openState = false
    private var lastSessionTrigger: Pair<Boolean, Int>? = null

    val isOpen: Boolean
        get() = openState

    var obscured: Boolean = false
        set(value) {
            if (field == value) return
            field = value
            panel.show(openState && !value)
        }

    init {
        bindThemeSwitch()
        pcAccessSwitch.setOnCheckedChangeListener { view, checked ->
            if (!binding && view.isShown) {
                val isCurrentlyOn = activity.phone.access != null
                if (checked != isCurrentlyOn) {
                    onTogglePcAccess()
                }
            }
        }
        scanQrButton.setOnClickListener { onOpenQrScanner() }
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
                onPress = { handleBack() },
            ),
        )
    }

    fun open(focusPcAccess: Boolean = false) {
        val wasOpen = openState
        openState = true
        obscured = false
        panel.show(true)
        if (!wasOpen) {
            onVisibilityChanged(true)
            lastSessionTrigger = null
            associations.render()
            renderAccess(
                allowed = Environment.isExternalStorageManager(),
                access = activity.phone.access,
                settings = activity.phone.transportSettings,
            )
            syncAfterMutation()
        }
        scroll.post {
            if (focusPcAccess) {
                scroll.smoothScrollTo(0, pcSection.top)
                pcAccessSwitch.requestFocus()
            } else {
                scroll.scrollTo(0, 0)
            }
        }
    }

    fun handleBack(): Boolean {
        if (!openState) return false
        dialogs.dismissAll()
        openState = false
        obscured = false
        panel.show(false)
        onVisibilityChanged(false)
        return true
    }

    fun onResume() {
        updates.onResume()
    }

    fun release() {
        dialogs.dismissAll()
        updates.release()
        pendingPairings.clear()
        sessions.clear()
        openState = false
        obscured = false
        panel.show(false)
    }

    fun refreshAssociations() {
        if (isOpen) associations.render()
    }

    fun refreshAfterPairing() = syncAfterMutation()

    fun renderAccess(
        allowed: Boolean,
        access: Access?,
        settings: TransportSettings,
    ) {
        storageAllowed = allowed
        binding = true
        pcAccessSwitch.isEnabled = allowed
        pcAccessSwitch.isChecked = allowed && access != null
        binding = false

        pcStatus.text =
            when {
                !allowed -> activity.getString(R.string.pc_access_storage_required)
                access == null -> activity.getString(R.string.pc_access_off_status)
                else -> activity.getString(R.string.pc_access_on_status, access.label, access.sessions)
            }
        val active = allowed && access != null
        endpointGroup.show(active)
        if (allowed && access != null) {
            pcUrl.text = access.url
            val fingerprint = access.fingerprint
            val showFingerprint = !access.isHttp && !fingerprint.isNullOrBlank()
            fingerprintGroup.show(showFingerprint)
            pcFingerprint.text = fingerprint.orEmpty()
        }
        pendingPairings.render(allowed, access?.pendingPairings.orEmpty())
        transport.render(allowed, settings)

        if (isOpen) {
            val trigger = active to (access?.sessions ?: 0)
            if (trigger != lastSessionTrigger) {
                lastSessionTrigger = trigger
                sessions.refresh(allowed)
            }
        }
    }

    private fun bindThemeSwitch() {
        val dark = activity.resources.configuration.isNightModeActive
        binding = true
        darkThemeSwitch.isChecked = dark
        binding = false
        darkThemeSwitch.setOnCheckedChangeListener { view, checked ->
            if (!binding && view.isShown) {
                val manager = activity.getSystemService(UiModeManager::class.java)
                manager.setApplicationNightMode(
                    if (checked) UiModeManager.MODE_NIGHT_YES else UiModeManager.MODE_NIGHT_NO,
                )
            }
        }
    }

    private fun syncAfterMutation() {
        activity.phone.refreshStatus {
            if (isOpen) {
                sessions.refresh(storageAllowed)
            }
        }
    }
}
