package com.zeex.app

import android.app.Activity
import android.app.AlertDialog
import android.os.Environment
import android.widget.Button
import android.widget.Switch
import android.widget.TextView
import android.widget.Toast
import org.json.JSONObject
import java.util.Locale

internal data class ThumbnailDiskCacheStatus(
    val enabled: Boolean,
    val usedBytes: Long,
    val maxBytes: Long,
    val entryCount: Long,
) {
    companion object {
        const val DEFAULT_MAX_BYTES = 128L * 1024L * 1024L

        fun from(json: JSONObject?): ThumbnailDiskCacheStatus? {
            val status = json?.optJSONObject("status") ?: return null
            return normalized(
                enabled = status.optBoolean("enabled", true),
                usedBytes = status.optLong("usedBytes", 0L),
                maxBytes = status.optLong("maxBytes", DEFAULT_MAX_BYTES),
                entryCount = status.optLong("entryCount", 0L),
            )
        }

        fun normalized(
            enabled: Boolean,
            usedBytes: Long,
            maxBytes: Long,
            entryCount: Long,
        ): ThumbnailDiskCacheStatus =
            ThumbnailDiskCacheStatus(
                enabled = enabled,
                usedBytes = usedBytes.coerceAtLeast(0L),
                maxBytes = maxBytes.coerceAtLeast(1L),
                entryCount = entryCount.coerceAtLeast(0L),
            )
    }
}

internal fun formatCacheBytes(bytes: Long): String {
    val safe = bytes.coerceAtLeast(0L)
    return when {
        safe >= BYTES_PER_GIB -> String.format(Locale.US, "%.1f GiB", safe.toDouble() / BYTES_PER_GIB)
        safe >= BYTES_PER_MIB -> String.format(Locale.US, "%.1f MiB", safe.toDouble() / BYTES_PER_MIB)
        safe >= BYTES_PER_KIB -> String.format(Locale.US, "%.1f KiB", safe.toDouble() / BYTES_PER_KIB)
        else -> "$safe B"
    }
}

internal fun formatCacheLimit(bytes: Long): String =
    when {
        bytes >= BYTES_PER_GIB && bytes % BYTES_PER_GIB == 0L -> "${bytes / BYTES_PER_GIB} GiB"
        bytes >= BYTES_PER_MIB && bytes % BYTES_PER_MIB == 0L -> "${bytes / BYTES_PER_MIB} MiB"
        else -> formatCacheBytes(bytes)
    }

private const val BYTES_PER_KIB = 1024L
private const val BYTES_PER_MIB = 1024L * 1024L
private const val BYTES_PER_GIB = 1024L * 1024L * 1024L
private const val PRESET_16_MIB = 16L
private const val PRESET_32_MIB = 32L
private const val PRESET_64_MIB = 64L
private const val PRESET_128_MIB = 128L
private const val PRESET_256_MIB = 256L
private const val PRESET_512_MIB = 512L
private const val PRESET_1024_MIB = 1024L

internal val THUMBNAIL_CACHE_PRESETS_BYTES: LongArray =
    longArrayOf(
        PRESET_16_MIB * BYTES_PER_MIB,
        PRESET_32_MIB * BYTES_PER_MIB,
        PRESET_64_MIB * BYTES_PER_MIB,
        PRESET_128_MIB * BYTES_PER_MIB,
        PRESET_256_MIB * BYTES_PER_MIB,
        PRESET_512_MIB * BYTES_PER_MIB,
        PRESET_1024_MIB * BYTES_PER_MIB,
    )

internal class ThumbnailCacheSection(
    private val activity: Activity,
    private val onSummaryChanged: () -> Unit = {},
) {
    private val enabledSwitch: Switch = activity.findViewById(R.id.settings_thumb_cache_enabled)
    private val usageView: TextView = activity.findViewById(R.id.settings_thumb_cache_usage)
    private val hintView: TextView = activity.findViewById(R.id.settings_thumb_cache_hint)
    private val limitButton: Button = activity.findViewById(R.id.settings_thumb_cache_limit)
    private val clearButton: Button = activity.findViewById(R.id.settings_thumb_cache_clear)

    private var current =
        ThumbnailDiskCacheStatus(
            enabled = true,
            usedBytes = 0L,
            maxBytes = ThumbnailDiskCacheStatus.DEFAULT_MAX_BYTES,
            entryCount = 0L,
        )
    private var binding = false
    private var busy = false
    private var limitDialog: AlertDialog? = null

    init {
        enabledSwitch.setOnCheckedChangeListener { view, checked ->
            if (!binding && view.isShown) {
                updateSettings(enabled = checked, maxBytes = current.maxBytes)
            }
        }
        limitButton.setOnClickListener { showLimitDialog() }
        clearButton.setOnClickListener { clearCache() }
        render()
    }

    fun refresh() {
        if (!Environment.isExternalStorageManager()) {
            renderUnavailable()
            return
        }
        busy = true
        render()
        activity.phone.submitRaw(command("get_thumbnail_disk_cache_status")) { response ->
            busy = false
            val parsed = response?.takeUnless { it.has("error") }?.let(ThumbnailDiskCacheStatus::from)
            if (parsed != null) {
                current = parsed
            }
            render()
        }
    }

    fun dismissDialogs() {
        limitDialog?.dismiss()
        limitDialog = null
    }

    fun summaryText(): String =
        if (!Environment.isExternalStorageManager()) {
            activity.getString(R.string.thumbnail_cache_storage_required)
        } else {
            val usedText = formatCacheBytes(current.usedBytes)
            val limitText = formatCacheLimit(current.maxBytes)
            if (!current.enabled) {
                activity.getString(R.string.thumbnail_cache_summary_off, usedText, limitText)
            } else {
                val countLabel =
                    if (current.entryCount == 1L) {
                        activity.getString(R.string.thumbnail_cache_count_one)
                    } else {
                        activity.getString(R.string.thumbnail_cache_count_many, current.entryCount)
                    }
                activity.getString(R.string.thumbnail_cache_usage_format, usedText, limitText, countLabel)
            }
        }

    private fun updateSettings(
        enabled: Boolean,
        maxBytes: Long,
    ) {
        if (!Environment.isExternalStorageManager()) {
            renderUnavailable()
            return
        }
        busy = true
        render()
        val settingsObj = JSONObject().put("enabled", enabled).put("maxBytes", maxBytes)
        val payload = command("update_thumbnail_disk_cache_settings") { put("settings", settingsObj) }
        activity.phone.submitRaw(payload) { response ->
            busy = false
            val parsed = response?.takeUnless { it.has("error") }?.let(ThumbnailDiskCacheStatus::from)
            if (parsed != null) {
                current = parsed
            } else {
                Toast.makeText(activity, R.string.thumbnail_cache_update_failed, Toast.LENGTH_SHORT).show()
            }
            render()
        }
    }

    private fun clearCache() {
        if (!Environment.isExternalStorageManager()) {
            renderUnavailable()
            return
        }
        busy = true
        render()
        activity.phone.submitRaw(command("clear_thumbnail_disk_cache")) { response ->
            busy = false
            val parsed = response?.takeUnless { it.has("error") }?.let(ThumbnailDiskCacheStatus::from)
            if (parsed != null) {
                current = parsed
                Toast.makeText(activity, R.string.thumbnail_cache_cleared, Toast.LENGTH_SHORT).show()
            } else {
                Toast.makeText(activity, R.string.thumbnail_cache_update_failed, Toast.LENGTH_SHORT).show()
            }
            render()
        }
    }

    private fun showLimitDialog() {
        dismissDialogs()
        val labels = THUMBNAIL_CACHE_PRESETS_BYTES.map(::formatCacheLimit).toTypedArray()
        val selectedIndex = THUMBNAIL_CACHE_PRESETS_BYTES.indexOf(current.maxBytes)
        limitDialog =
            AlertDialog
                .Builder(activity)
                .setTitle(R.string.thumbnail_cache_limit_title)
                .setSingleChoiceItems(labels, selectedIndex) { dialog, which ->
                    val chosen = THUMBNAIL_CACHE_PRESETS_BYTES.getOrNull(which)
                    dialog.dismiss()
                    if (chosen != null && chosen != current.maxBytes) {
                        updateSettings(enabled = current.enabled, maxBytes = chosen)
                    }
                }.setNegativeButton(R.string.cancel_action, null)
                .setOnDismissListener { limitDialog = null }
                .show()
    }

    private fun renderUnavailable() {
        binding = true
        enabledSwitch.isChecked = current.enabled
        binding = false
        enabledSwitch.isEnabled = false
        limitButton.isEnabled = false
        clearButton.isEnabled = false
        usageView.text = activity.getString(R.string.thumbnail_cache_storage_required)
        hintView.text = activity.getString(R.string.thumbnail_cache_enabled_hint)
        onSummaryChanged()
    }

    private fun render() {
        val allowed = Environment.isExternalStorageManager()
        if (!allowed) {
            renderUnavailable()
            return
        }
        binding = true
        enabledSwitch.isChecked = current.enabled
        binding = false
        enabledSwitch.isEnabled = !busy
        limitButton.isEnabled = !busy
        clearButton.isEnabled = !busy && (current.usedBytes > 0L || current.entryCount > 0L)
        val usedText = formatCacheBytes(current.usedBytes)
        val limitText = formatCacheLimit(current.maxBytes)
        val countLabel =
            if (current.entryCount == 1L) {
                activity.getString(R.string.thumbnail_cache_count_one)
            } else {
                activity.getString(R.string.thumbnail_cache_count_many, current.entryCount)
            }
        usageView.text =
            activity.getString(R.string.thumbnail_cache_usage_format, usedText, limitText, countLabel)
        hintView.text =
            activity.getString(
                if (current.enabled) {
                    R.string.thumbnail_cache_enabled_hint
                } else {
                    R.string.thumbnail_cache_disabled_hint
                },
            )
        limitButton.text = activity.getString(R.string.thumbnail_cache_limit_button, limitText)
        onSummaryChanged()
    }
}
