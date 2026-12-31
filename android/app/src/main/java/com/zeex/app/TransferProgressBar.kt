package com.zeex.app

import android.app.Activity
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.provider.Settings
import android.view.View
import android.widget.Button
import android.widget.FrameLayout
import android.widget.TextView
import android.widget.Toast
import org.json.JSONObject

private const val MAX_PERCENT = 100
private const val MAX_PERCENT_F = 100f

internal data class TransferProgressSnapshot(
    val transferId: String,
    val status: String,
    val headline: String,
    val detail: String,
    val percent: Int?,
    val indeterminate: Boolean,
    val canCancel: Boolean,
    val accessibleStatus: String,
) {
    val isActive: Boolean
        get() = status == "scanning" || status == "running" || status == "cancelling"

    val isTerminal: Boolean
        get() = status == "completed" || status == "cancelled" || status == "failed"

    fun normalized(): TransferProgressSnapshot? =
        if (transferId.isEmpty() || status.isEmpty()) {
            null
        } else {
            copy(percent = percent?.coerceIn(0, MAX_PERCENT))
        }

    companion object {
        fun from(value: JSONObject?): TransferProgressSnapshot? =
            value
                ?.let {
                    TransferProgressSnapshot(
                        transferId = it.optString("transferId", ""),
                        status = it.optString("status", ""),
                        headline = it.optString("headline", ""),
                        detail = it.optString("detail", ""),
                        percent = if (it.isNull("percent")) null else it.optInt("percent", 0),
                        indeterminate = it.optBoolean("indeterminate", true),
                        canCancel = it.optBoolean("canCancel", false),
                        accessibleStatus = it.optString("accessibleStatus", ""),
                    )
                }?.normalized()
    }
}

internal object TransferProgressPolicy {
    fun buildStartClipboardCommand(destinationDir: String): JSONObject =
        command("start_transfer") {
            put("source", JSONObject().put("kind", "clipboard"))
            put("destinationDir", destinationDir)
            put("conflictResolution", JSONObject.NULL)
        }

    fun buildResumeConflictCommand(
        conflictId: String,
        policy: String,
        applyToAll: Boolean,
    ): JSONObject {
        val resolution = JSONObject().put("policy", policy).put("applyToAll", applyToAll)
        val source =
            JSONObject()
                .put("kind", "resume_conflict")
                .put("conflictId", conflictId)
                .put("resolution", resolution)
        return command("start_transfer") {
            put("source", source)
            put("destinationDir", "")
            put("conflictResolution", JSONObject.NULL)
        }
    }

    fun buildProgressRequest(transferId: String?): JSONObject {
        val payload = request("transfer_progress")
        if (transferId != null) payload.put("transferId", transferId)
        return payload
    }

    fun buildCancelRequest(transferId: String?): JSONObject {
        val payload = request("cancel_transfer")
        if (transferId != null) payload.put("transferId", transferId)
        return payload
    }

    fun shouldShowBanner(snapshot: TransferProgressSnapshot?): Boolean = snapshot?.isActive == true

    fun shouldConsumeTerminalResult(
        trackedTransferId: String?,
        snapshot: TransferProgressSnapshot?,
        lastConsumedId: String?,
    ): Boolean {
        val current = snapshot ?: return false
        val matchesTracked = trackedTransferId == null || current.transferId == trackedTransferId
        val isFinalOrConflict = current.isTerminal || current.status == "paused_for_conflict"
        return current.transferId != lastConsumedId && matchesTracked && isFinalOrConflict
    }

    fun describeCancelledNotice(
        rolledBackEntries: Long,
        restoredTrashEntries: Long,
    ): Boolean = rolledBackEntries > 0L || restoredTrashEntries > 0L
}

internal class TransferProgressTrackView(
    context: Context,
) : View(context) {
    private val trackPaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = context.getColor(R.color.divider)
        }
    private val fillPaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = context.getColor(R.color.folder)
        }
    private var percent: Int = 0
    private var indeterminate: Boolean = true
    private var pulseStartMs: Long = SystemClock.uptimeMillis()
    private val ticker =
        Runnable {
            if (indeterminate && isAttachedToWindow && visibility == VISIBLE) {
                invalidate()
                scheduleNextPulse()
            }
        }

    fun applyColors(
        dividerColor: Int,
        folderColor: Int,
    ) {
        trackPaint.color = dividerColor
        fillPaint.color = folderColor
        invalidate()
    }

    fun update(
        nextPercent: Int?,
        nextIndeterminate: Boolean,
    ) {
        percent = (nextPercent ?: 0).coerceIn(0, MAX_PERCENT)
        val started = nextIndeterminate && !indeterminate
        indeterminate = nextIndeterminate
        if (started) {
            pulseStartMs = SystemClock.uptimeMillis()
        }
        removeCallbacks(ticker)
        invalidate()
        if (indeterminate && isAttachedToWindow && visibility == VISIBLE) {
            scheduleNextPulse()
        }
    }

    override fun onDetachedFromWindow() {
        removeCallbacks(ticker)
        super.onDetachedFromWindow()
    }

    override fun onDraw(canvas: Canvas) {
        val w = width.toFloat()
        val h = height.toFloat()
        if (w <= 0f || h <= 0f) return
        val radius = h / 2f
        canvas.drawRoundRect(0f, 0f, w, h, radius, radius, trackPaint)
        if (indeterminate) {
            val reducedMotion =
                Settings.Global.getFloat(
                    context.contentResolver,
                    Settings.Global.ANIMATOR_DURATION_SCALE,
                    1f,
                ) == 0f
            val segmentW = w * INDETERMINATE_SEGMENT_RATIO
            val startX =
                if (reducedMotion) {
                    (w - segmentW) / 2f
                } else {
                    val elapsed = (SystemClock.uptimeMillis() - pulseStartMs) % PULSE_CYCLE_MS
                    val fraction = elapsed.toFloat() / PULSE_CYCLE_MS.toFloat()
                    -segmentW + (w + segmentW) * fraction
                }
            val left = startX.coerceIn(0f, w)
            val right = (startX + segmentW).coerceIn(0f, w)
            if (right > left) {
                canvas.drawRoundRect(left, 0f, right, h, radius, radius, fillPaint)
            }
        } else if (percent > 0) {
            val fillW = (w * percent / MAX_PERCENT_F).coerceAtLeast(h)
            canvas.drawRoundRect(0f, 0f, fillW.coerceAtMost(w), h, radius, radius, fillPaint)
        }
    }

    private fun scheduleNextPulse() {
        postDelayed(ticker, PULSE_FRAME_MS)
    }

    private companion object {
        const val INDETERMINATE_SEGMENT_RATIO = 0.34f
        const val PULSE_CYCLE_MS = 1_200L
        const val PULSE_FRAME_MS = 32L
    }
}

internal class TransferProgressController(
    private val activity: Activity,
    private val onTerminalEvent: (JSONObject) -> Unit,
    private val onConflictEvent: (JSONObject) -> Unit,
    private val onActiveChanged: (Boolean) -> Unit,
) {
    private val divider = activity.findViewById<View>(R.id.transfer_banner_divider)
    private val banner = activity.findViewById<View>(R.id.transfer_banner)
    private val headline = activity.findViewById<TextView>(R.id.transfer_headline)
    private val detail = activity.findViewById<TextView>(R.id.transfer_detail)
    private val cancelButton = activity.findViewById<Button>(R.id.transfer_cancel_button)
    private val trackSlot = activity.findViewById<FrameLayout>(R.id.transfer_track_slot)
    private val trackView = TransferProgressTrackView(activity)
    private val main = Handler(Looper.getMainLooper())
    private var activeTransferId: String? = null
    private var lastConsumedTransferId: String? = null
    private var bannerVisible = false
    private var polling = false
    private var pollInFlight = false
    private val pollRunnable = Runnable { pollOnce() }

    init {
        trackSlot.removeAllViews()
        trackSlot.addView(
            trackView,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
            ),
        )
        cancelButton.setOnClickListener { requestCancel() }
    }

    fun applyStyle(style: RowStyle) {
        trackView.applyColors(style.divider, style.folderColor)
    }

    fun startClipboardPaste(destinationDir: String) {
        startCommand(TransferProgressPolicy.buildStartClipboardCommand(destinationDir))
    }

    fun resumeConflict(
        conflictId: String,
        policy: String,
        applyToAll: Boolean,
    ) {
        startCommand(TransferProgressPolicy.buildResumeConflictCommand(conflictId, policy, applyToAll))
    }

    fun syncActiveTransfer() {
        if (!polling) pollOnce(syncOnly = true)
    }

    fun stop() {
        polling = false
        pollInFlight = false
        main.removeCallbacks(pollRunnable)
    }

    private fun startCommand(payload: JSONObject) {
        activity.phone.submitRaw(payload) { response ->
            if (response == null || response.has("error")) {
                val message =
                    response
                        ?.optString("message", "")
                        ?.ifEmpty { activity.getString(R.string.action_failed) }
                        ?: activity.getString(R.string.action_failed)
                Toast.makeText(activity, message, Toast.LENGTH_SHORT).show()
                return@submitRaw
            }
            val progressObj = response.optJSONObject("progress")
            activeTransferId = progressObj?.optString("transferId", "")?.ifEmpty { null }
            polling = true
            main.removeCallbacks(pollRunnable)
            pollOnce()
        }
    }

    private fun requestCancel() {
        val targetId = activeTransferId ?: return
        cancelButton.isEnabled = false
        cancelButton.alpha = DISABLED_ALPHA
        headline.setText(R.string.transfer_cancelling_headline)
        detail.setText(R.string.transfer_cancelling_detail)
        trackView.update(nextPercent = null, nextIndeterminate = true)
        activity.phone.submitTransferControl(TransferProgressPolicy.buildCancelRequest(targetId)) {
            if (!polling) {
                polling = true
                main.removeCallbacks(pollRunnable)
                pollOnce()
            }
        }
    }

    private fun pollOnce(syncOnly: Boolean = false) {
        if (pollInFlight) return
        pollInFlight = true
        val requestId = if (syncOnly) null else activeTransferId
        activity.phone.submitTransferControl(TransferProgressPolicy.buildProgressRequest(requestId)) { response ->
            pollInFlight = false
            handleProgressResponse(response, syncOnly)
        }
    }

    private fun handleProgressResponse(
        response: JSONObject?,
        syncOnly: Boolean,
    ) {
        val snapshot = TransferProgressSnapshot.from(response?.optJSONObject("progress"))
        val result = response?.optJSONObject("result")
        if (TransferProgressPolicy.shouldShowBanner(snapshot)) {
            activeTransferId = snapshot?.transferId
            renderBanner(checkNotNull(snapshot))
            polling = true
            main.removeCallbacks(pollRunnable)
            main.postDelayed(pollRunnable, POLL_INTERVAL_MS)
            return
        }
        divider.show(false)
        banner.show(false)
        if (bannerVisible) {
            bannerVisible = false
            onActiveChanged(false)
        }
        polling = false
        main.removeCallbacks(pollRunnable)
        if (!syncOnly &&
            result != null &&
            TransferProgressPolicy.shouldConsumeTerminalResult(
                trackedTransferId = activeTransferId,
                snapshot = snapshot,
                lastConsumedId = lastConsumedTransferId,
            )
        ) {
            lastConsumedTransferId = snapshot?.transferId
            activeTransferId = null
            if (result.optString("type") == "conflict_required") {
                onConflictEvent(result)
            } else {
                onTerminalEvent(result)
            }
        } else if (syncOnly && snapshot?.isActive != true) {
            activeTransferId = null
        }
    }

    private fun renderBanner(snapshot: TransferProgressSnapshot) {
        headline.text = snapshot.headline
        detail.text = snapshot.detail
        cancelButton.isEnabled = snapshot.canCancel
        cancelButton.alpha = if (snapshot.canCancel) 1f else DISABLED_ALPHA
        trackView.update(snapshot.percent, snapshot.indeterminate)
        trackView.contentDescription =
            if (snapshot.percent != null && !snapshot.indeterminate) {
                activity.getString(
                    R.string.transfer_progress_description,
                    snapshot.headline,
                    snapshot.percent,
                )
            } else {
                activity.getString(
                    R.string.transfer_progress_indeterminate_description,
                    snapshot.headline,
                )
            }
        divider.show(true)
        banner.show(true)
        if (!bannerVisible) {
            bannerVisible = true
            onActiveChanged(true)
        }
    }

    private companion object {
        const val POLL_INTERVAL_MS = 100L
        const val DISABLED_ALPHA = 0.4f
    }
}
