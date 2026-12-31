package com.zeex.app

import android.app.Activity
import android.app.AlertDialog
import android.content.Context
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.graphics.Typeface
import android.net.Uri
import android.provider.Settings
import android.view.View
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.TextView
import android.widget.Toast
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream
import java.net.HttpURLConnection
import java.net.URI
import java.net.URL
import java.security.MessageDigest
import java.util.Locale
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import javax.net.ssl.HttpsURLConnection

internal const val OFFICIAL_APPLICATION_ID = "com.zeex.app"
private const val DEFAULT_RELEASES_URL = "https://api.github.com/repos/Zeyafix/zeex/releases/latest"
private const val PUBLIC_GITHUB_API_HOST = "api.github.com"
private const val PUBLIC_GITHUB_API_PATH_PREFIX = "/repos/zeyafix/zeex/releases"
private const val PUBLIC_GITHUB_WEB_HOST = "github.com"
private const val PUBLIC_GITHUB_WEB_PATH_PREFIX = "/zeyafix/zeex/releases"
private const val EXTRA_UPDATES_URL = "zeex_updates_url"
private const val EXTRA_UPDATES_ALLOW_LOCAL_HTTP = "zeex_updates_allow_local_http"
private const val UPDATES_SUBDIR = "updates"
private const val APK_MIME = "application/vnd.android.package-archive"
private const val HTTP_TIMEOUT_MS = 20_000
private const val MAX_REDIRECTS = 5
private const val MAX_METADATA_BYTES = 512 * 1024
private const val MAX_CHECKSUM_BYTES = 4 * 1024
private const val MAX_ASSET_BYTES = 128L * 1024L * 1024L
private const val IO_BUFFER_BYTES = 16 * 1024
private const val KIB = 1024L
private const val MIB = 1024L * 1024L
private const val TENTHS_SCALE = 10L
private const val PERCENT_MAX = 100
private const val DATE_PREFIX_LEN = 10
private const val BYTE_MASK = 0xff
private const val HTTP_OK_START = 200
private const val HTTP_OK_END = 299
private const val HEADING_TEXT_SP = 13f
private const val BODY_TEXT_SP = 14f
private const val HEADING_TOP_PAD = 12
private const val HEADING_BOTTOM_PAD = 4
private const val LINE_VERTICAL_PAD = 2

private val REDIRECT_CODES = setOf(301, 302, 303, 307, 308)

internal data class ChangelogGroup(
    val title: String,
    val items: List<String>,
)

internal data class AndroidRelease(
    val version: String,
    val publishedAt: String,
    val assetName: String,
    val downloadUrl: String,
    val sizeBytes: Long,
    val sha256Url: String,
    val sections: List<ChangelogGroup>,
    val fallbackNotes: List<String>,
)

private sealed interface UpdateUiState {
    data object DebugWithoutFeed : UpdateUiState

    data object Idle : UpdateUiState

    data object Checking : UpdateUiState

    data class UpToDate(
        val message: String,
    ) : UpdateUiState

    data class Available(
        val release: AndroidRelease,
    ) : UpdateUiState

    data class Downloading(
        val release: AndroidRelease,
        val downloadedBytes: Long,
        val totalBytes: Long,
    ) : UpdateUiState

    data class ReadyToInstall(
        val release: AndroidRelease,
        val apkFile: File,
    ) : UpdateUiState

    data class Error(
        val message: String,
    ) : UpdateUiState
}

internal data class UpdateEndpointConfig(
    val releasesUrl: String,
    val allowLocalHttp: Boolean,
) {
    companion object {
        fun from(activity: Activity): UpdateEndpointConfig? {
            val debug =
                BuildConfig.DEBUG ||
                    (activity.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0
            val intent = if (debug) activity.intent else null
            return resolve(
                debug = debug,
                applicationId = activity.packageName,
                overrideUrl = intent?.getStringExtra(EXTRA_UPDATES_URL),
                allowLocalHttp = intent?.getBooleanExtra(EXTRA_UPDATES_ALLOW_LOCAL_HTTP, false) ?: false,
            )
        }

        fun isPublicReleaseFeedUrl(rawUrl: String): Boolean {
            val uri = runCatching { URI(rawUrl.trim()).normalize() }.getOrNull() ?: return false
            val host = uri.host?.lowercase(Locale.US).orEmpty()
            val path = uri.path?.lowercase(Locale.US).orEmpty()
            val isApiFeed = host == PUBLIC_GITHUB_API_HOST && matchesPathPrefix(path, PUBLIC_GITHUB_API_PATH_PREFIX)
            val isWebFeed = host == PUBLIC_GITHUB_WEB_HOST && matchesPathPrefix(path, PUBLIC_GITHUB_WEB_PATH_PREFIX)
            return isApiFeed || isWebFeed
        }

        fun resolve(
            debug: Boolean,
            applicationId: String,
            overrideUrl: String?,
            allowLocalHttp: Boolean,
        ): UpdateEndpointConfig? {
            val url = overrideUrl?.trim().orEmpty()
            return when {
                !debug && applicationId == OFFICIAL_APPLICATION_ID ->
                    UpdateEndpointConfig(DEFAULT_RELEASES_URL, allowLocalHttp = false)
                !debug -> null
                url.isEmpty() || isPublicReleaseFeedUrl(url) -> null
                else -> UpdateEndpointConfig(url, allowLocalHttp)
            }
        }

        private fun matchesPathPrefix(
            path: String,
            prefix: String,
        ): Boolean = path == prefix || path.startsWith("$prefix/")
    }
}

private data class ApkDownloadSpec(
    val release: AndroidRelease,
    val partFile: File,
    val userAgent: String,
    val allowLocalHttp: Boolean,
    val cancelled: AtomicBoolean,
)

private object UpdateFormatters {
    fun formatBytes(bytes: Long): String =
        when {
            bytes >= MIB -> {
                val whole = bytes / MIB
                val tenths = ((bytes % MIB) * TENTHS_SCALE) / MIB
                "$whole.$tenths MB"
            }
            bytes >= KIB -> {
                val whole = bytes / KIB
                val tenths = ((bytes % KIB) * TENTHS_SCALE) / KIB
                "$whole.$tenths KB"
            }
            else -> "$bytes B"
        }

    fun cleanupDownloads(
        context: Context,
        keepFile: File? = null,
    ) {
        val dir = File(context.noBackupFilesDir, UPDATES_SUBDIR)
        val children = dir.listFiles() ?: return
        val keepPath = keepFile?.absolutePath
        for (child in children) {
            if (child.isFile && child.absolutePath != keepPath) {
                child.delete()
            }
        }
    }

    fun parseRelease(releaseObj: JSONObject): AndroidRelease {
        val asset = releaseObj.getJSONObject("asset")
        val changelog = releaseObj.optJSONObject("changelog")
        val rawDate = releaseObj.optString("publishedAt", "").trim()
        val shortDate = if (rawDate.length >= DATE_PREFIX_LEN) rawDate.substring(0, DATE_PREFIX_LEN) else rawDate
        return AndroidRelease(
            version = releaseObj.getString("version"),
            publishedAt = shortDate,
            assetName = asset.getString("name"),
            downloadUrl = asset.getString("downloadUrl"),
            sizeBytes = asset.getLong("sizeBytes"),
            sha256Url = asset.getString("sha256Url"),
            sections = parseChangelogSections(changelog?.optJSONArray("sections")),
            fallbackNotes = parseStringList(changelog?.optJSONArray("fallbackNotes")),
        )
    }

    private fun parseStringList(array: JSONArray?): List<String> {
        if (array == null) return emptyList()
        val out = mutableListOf<String>()
        for (index in 0 until array.length()) {
            val line = array.optString(index, "").trim()
            if (line.isNotEmpty()) out.add(line)
        }
        return out
    }

    private fun parseChangelogSections(array: JSONArray?): List<ChangelogGroup> {
        if (array == null) return emptyList()
        val out = mutableListOf<ChangelogGroup>()
        for (index in 0 until array.length()) {
            val sec = array.getJSONObject(index)
            val items = parseStringList(sec.optJSONArray("items"))
            if (items.isNotEmpty()) {
                out.add(ChangelogGroup(sec.optString("title", ""), items))
            }
        }
        return out
    }
}

private object UpdateHttp {
    fun fetchBoundedText(
        url: String,
        accept: String,
        userAgent: String,
        allowLocalHttp: Boolean,
        maxBytes: Int,
    ): String {
        val conn = openFollowingRedirects(url, accept, userAgent, allowLocalHttp)
        try {
            val out = ByteArrayOutputStream()
            val buf = ByteArray(IO_BUFFER_BYTES)
            conn.inputStream.use { input ->
                while (true) {
                    val read = input.read(buf)
                    if (read < 0) break
                    if (out.size() + read > maxBytes) {
                        throw IOException("Response exceeds size limit")
                    }
                    out.write(buf, 0, read)
                }
            }
            return out.toString(Charsets.UTF_8.name())
        } finally {
            conn.disconnect()
        }
    }

    fun streamApkWithSha256(
        spec: ApkDownloadSpec,
        onProgress: (Long, Long) -> Unit,
    ): String {
        val conn =
            openFollowingRedirects(
                spec.release.downloadUrl,
                "application/octet-stream",
                spec.userAgent,
                spec.allowLocalHttp,
            )
        try {
            val headerLen = conn.contentLengthLong
            val total = if (headerLen > 0L) headerLen else spec.release.sizeBytes
            if (total > MAX_ASSET_BYTES) {
                throw IOException("Release APK exceeds size limit")
            }
            return conn.inputStream.use { input ->
                FileOutputStream(spec.partFile).use { output ->
                    copyStreamWithDigest(input, output, total, spec.cancelled, onProgress)
                }
            }
        } finally {
            conn.disconnect()
        }
    }

    private fun isAllowedUrl(
        rawUrl: String,
        allowLocalHttp: Boolean,
    ): Boolean {
        val uri = runCatching { Uri.parse(rawUrl.trim()) }.getOrNull()
        val scheme = uri?.scheme?.lowercase(Locale.US).orEmpty()
        val host = uri?.host?.lowercase(Locale.US).orEmpty()
        val loopback = host == "127.0.0.1" || host == "localhost" || host == "::1"
        return host.isNotEmpty() && (scheme == "https" || (allowLocalHttp && scheme == "http" && loopback))
    }

    private fun openSingleConnection(
        url: String,
        accept: String,
        userAgent: String,
        allowLocalHttp: Boolean,
    ): HttpURLConnection {
        if (!isAllowedUrl(url, allowLocalHttp)) {
            throw IOException("Blocked insecure update URL")
        }
        val conn = (URL(url).openConnection() as HttpURLConnection)
        conn.instanceFollowRedirects = false
        conn.connectTimeout = HTTP_TIMEOUT_MS
        conn.readTimeout = HTTP_TIMEOUT_MS
        conn.requestMethod = "GET"
        conn.setRequestProperty("User-Agent", userAgent)
        conn.setRequestProperty("Accept", accept)
        conn.setRequestProperty("X-GitHub-Api-Version", "2022-11-28")
        if (!allowLocalHttp && conn !is HttpsURLConnection) {
            conn.disconnect()
            throw IOException("HTTPS required for updates")
        }
        return conn
    }

    private fun openFollowingRedirects(
        initialUrl: String,
        accept: String,
        userAgent: String,
        allowLocalHttp: Boolean,
    ): HttpURLConnection {
        var current = initialUrl
        var failure: String? = null
        var hops = 0
        while (hops <= MAX_REDIRECTS) {
            val conn = openSingleConnection(current, accept, userAgent, allowLocalHttp)
            val code = conn.responseCode
            if (code in HTTP_OK_START..HTTP_OK_END) {
                return conn
            }
            val location = conn.getHeaderField("Location")
            conn.disconnect()
            if (code in REDIRECT_CODES && !location.isNullOrBlank()) {
                current = URL(URL(current), location).toString()
                hops += 1
            } else {
                failure = if (code in REDIRECT_CODES) "Redirect missing Location header" else "HTTP $code"
                break
            }
        }
        throw IOException(failure ?: "Too many redirects")
    }

    private fun copyStreamWithDigest(
        input: InputStream,
        output: FileOutputStream,
        total: Long,
        cancelled: AtomicBoolean,
        onProgress: (Long, Long) -> Unit,
    ): String {
        val digest = MessageDigest.getInstance("SHA-256")
        val buf = ByteArray(IO_BUFFER_BYTES)
        var downloaded = 0L
        var lastReported = -1L
        while (true) {
            if (cancelled.get()) {
                throw InterruptedException("Download cancelled")
            }
            val read = input.read(buf)
            if (read < 0) break
            downloaded += read.toLong()
            if (downloaded > MAX_ASSET_BYTES) {
                throw IOException("Downloaded APK exceeds size limit")
            }
            output.write(buf, 0, read)
            digest.update(buf, 0, read)
            if (downloaded - lastReported >= IO_BUFFER_BYTES * 2 || downloaded == total) {
                lastReported = downloaded
                onProgress(downloaded, total)
            }
        }
        output.fd.sync()
        return sha256HexOf(digest.digest())
    }

    private fun sha256HexOf(digestBytes: ByteArray): String {
        val sb = StringBuilder(digestBytes.size * 2)
        for (b in digestBytes) {
            sb.append(String.format(Locale.US, "%02x", b.toInt() and BYTE_MASK))
        }
        return sb.toString()
    }
}

private class UpdateCardRenderer(
    private val activity: Activity,
    private val onRendered: () -> Unit,
) {
    private val statusView: TextView = activity.findViewById(R.id.settings_update_status)
    private val checkButton: Button = activity.findViewById(R.id.settings_check_updates)
    private val cardView: View = activity.findViewById(R.id.settings_update_card)
    private val releaseMetaView: TextView = activity.findViewById(R.id.settings_update_meta)
    private val changelogContainer: LinearLayout = activity.findViewById(R.id.settings_update_changelog)
    private val progressBar: ProgressBar = activity.findViewById(R.id.settings_update_progress)
    private val progressLabel: TextView = activity.findViewById(R.id.settings_update_progress_label)
    private val primaryButton: Button = activity.findViewById(R.id.settings_update_primary)
    private val secondaryButton: Button = activity.findViewById(R.id.settings_update_secondary)

    fun render(state: UpdateUiState) {
        checkButton.show(state !is UpdateUiState.DebugWithoutFeed)
        checkButton.isEnabled = state !is UpdateUiState.Checking && state !is UpdateUiState.Downloading
        statusView.text = formatStatusMessage(state)
        statusView.setTextColor(
            activity.getColor(if (state is UpdateUiState.Error) R.color.danger else R.color.muted),
        )
        val release = activeRelease(state)
        cardView.show(release != null)
        if (release != null) {
            renderReleaseCard(release, state)
        }
        onRendered()
    }

    fun renderProgress(
        done: Long,
        total: Long,
    ) {
        val pct =
            if (total > 0L) {
                ((done * PERCENT_MAX) / total).toInt().coerceIn(0, PERCENT_MAX)
            } else {
                0
            }
        progressBar.max = PERCENT_MAX
        progressBar.progress = pct
        progressLabel.text =
            activity.getString(
                R.string.update_progress_format,
                pct,
                UpdateFormatters.formatBytes(done),
                UpdateFormatters.formatBytes(total),
            )
    }

    private fun formatStatusMessage(state: UpdateUiState): String =
        when (state) {
            UpdateUiState.DebugWithoutFeed -> activity.getString(R.string.update_debug_status)
            UpdateUiState.Idle -> activity.getString(R.string.update_idle_status)
            UpdateUiState.Checking -> activity.getString(R.string.update_checking_status)
            is UpdateUiState.UpToDate -> state.message
            is UpdateUiState.Available ->
                activity.getString(R.string.update_available_status, state.release.version)
            is UpdateUiState.Downloading ->
                activity.getString(R.string.update_downloading_status, state.release.version)
            is UpdateUiState.ReadyToInstall ->
                activity.getString(R.string.update_verified_ready_status, state.release.version)
            is UpdateUiState.Error -> state.message
        }

    private fun activeRelease(state: UpdateUiState): AndroidRelease? =
        when (state) {
            is UpdateUiState.Available -> state.release
            is UpdateUiState.Downloading -> state.release
            is UpdateUiState.ReadyToInstall -> state.release
            else -> null
        }

    private fun renderReleaseCard(
        release: AndroidRelease,
        state: UpdateUiState,
    ) {
        val size = UpdateFormatters.formatBytes(release.sizeBytes)
        releaseMetaView.text =
            if (release.publishedAt.isNotEmpty()) {
                activity.getString(
                    R.string.update_release_meta_dated,
                    release.version,
                    release.publishedAt,
                    size,
                )
            } else {
                activity.getString(R.string.update_release_meta_simple, release.version, size)
            }
        renderChangelog(release)
        val downloading = state is UpdateUiState.Downloading
        progressBar.show(downloading)
        progressLabel.show(downloading)
        if (state is UpdateUiState.Downloading) {
            renderProgress(state.downloadedBytes, state.totalBytes)
        }
        primaryButton.show(!downloading)
        primaryButton.setText(
            if (state is UpdateUiState.ReadyToInstall) {
                R.string.update_install_now
            } else {
                R.string.update_download_install
            },
        )
        secondaryButton.setText(
            if (downloading) R.string.cancel_action else R.string.update_later_action,
        )
    }

    private fun renderChangelog(release: AndroidRelease) {
        changelogContainer.removeAllViews()
        if (release.sections.isNotEmpty()) {
            for (section in release.sections) {
                addHeading(section.title)
                for (item in section.items) {
                    addLine("• $item")
                }
            }
        } else if (release.fallbackNotes.isNotEmpty()) {
            for (line in release.fallbackNotes) {
                addLine(line)
            }
        } else {
            addLine(activity.getString(R.string.update_no_changelog))
        }
    }

    private fun addHeading(title: String) {
        val tv =
            TextView(activity).apply {
                text = title
                setTextColor(activity.getColor(R.color.folder))
                textSize = HEADING_TEXT_SP
                setTypeface(typeface, Typeface.BOLD)
                setPadding(0, HEADING_TOP_PAD, 0, HEADING_BOTTOM_PAD)
            }
        changelogContainer.addView(tv)
    }

    private fun addLine(line: String) {
        val tv =
            TextView(activity).apply {
                text = line
                setTextColor(activity.getColor(R.color.ink))
                textSize = BODY_TEXT_SP
                setPadding(0, LINE_VERTICAL_PAD, 0, LINE_VERTICAL_PAD)
            }
        changelogContainer.addView(tv)
    }
}

private fun downloadAndVerifyApk(
    activity: Activity,
    spec: ApkDownloadSpec,
    finalFile: File,
    onProgress: (Long, Long) -> Unit,
): File {
    val shaText =
        UpdateHttp.fetchBoundedText(
            url = spec.release.sha256Url,
            accept = "text/plain",
            userAgent = spec.userAgent,
            allowLocalHttp = spec.allowLocalHttp,
            maxBytes = MAX_CHECKSUM_BYTES,
        )
    val actualSha = UpdateHttp.streamApkWithSha256(spec, onProgress)
    val verifyReq =
        request("verify_update_checksum")
            .put("sha256Text", shaText)
            .put("expectedFilename", spec.release.assetName)
            .put("actualSha256", actualSha)
    val verifyRes = NativeBridge.call(verifyReq)
    if (verifyRes.has("error")) {
        val msg = verifyRes.optJSONObject("error")?.optString("message")
        throw IOException(msg ?: "SHA-256 verification failed")
    }
    if (finalFile.exists()) finalFile.delete()
    if (!spec.partFile.renameTo(finalFile)) {
        throw IOException("Could not finalize verified APK")
    }
    UpdateFormatters.cleanupDownloads(activity, keepFile = finalFile)
    return finalFile
}

internal class AppUpdaterSection(
    private val activity: Activity,
    onSummaryChanged: () -> Unit = {},
) {
    private val currentVersion = BuildConfig.VERSION_NAME
    private val renderer = UpdateCardRenderer(activity, onSummaryChanged)
    private val executor = Executors.newSingleThreadExecutor()
    private val cancelled = AtomicBoolean(false)
    private var activeEndpoint: UpdateEndpointConfig? = UpdateEndpointConfig.from(activity)
    private val idleState: UpdateUiState
        get() = if (activeEndpoint == null) UpdateUiState.DebugWithoutFeed else UpdateUiState.Idle
    private var state: UpdateUiState = idleState
    private var activeDialog: AlertDialog? = null

    val summaryText: String
        get() =
            when (val current = state) {
                is UpdateUiState.Available ->
                    activity.getString(R.string.update_available_status, current.release.version)
                is UpdateUiState.ReadyToInstall ->
                    activity.getString(R.string.update_verified_ready_status, current.release.version)
                else ->
                    activity.getString(
                        R.string.settings_version_value,
                        activity.getString(R.string.app_name),
                        currentVersion,
                    )
            }

    init {
        UpdateFormatters.cleanupDownloads(activity)
        activity.findViewById<TextView>(R.id.settings_version_label).text =
            activity.getString(
                R.string.settings_version_value,
                activity.getString(R.string.app_name),
                currentVersion,
            )
        activity.findViewById<Button>(R.id.settings_check_updates).setOnClickListener {
            checkForUpdates()
        }
        activity.findViewById<Button>(R.id.settings_update_primary).setOnClickListener {
            handlePrimaryAction()
        }
        activity.findViewById<Button>(R.id.settings_update_secondary).setOnClickListener {
            handleSecondaryAction()
        }
        renderer.render(state)
    }

    fun dismissDialogs() {
        activeDialog?.dismiss()
        activeDialog = null
    }

    fun sync() {
        val nextEndpoint = UpdateEndpointConfig.from(activity)
        if (nextEndpoint != activeEndpoint) {
            cancelled.set(true)
            dismissDialogs()
            UpdateFormatters.cleanupDownloads(activity)
            activeEndpoint = nextEndpoint
            state = idleState
            renderer.render(state)
            return
        }
        val current = state
        if (current is UpdateUiState.ReadyToInstall && activity.packageManager.canRequestPackageInstalls()) {
            renderer.render(current)
        }
    }

    fun release() {
        cancelled.set(true)
        dismissDialogs()
        val keep = (state as? UpdateUiState.ReadyToInstall)?.apkFile
        UpdateFormatters.cleanupDownloads(activity, keepFile = keep)
        executor.shutdownNow()
    }

    private fun checkForUpdates() {
        sync()
        if (state is UpdateUiState.Checking || state is UpdateUiState.Downloading) return
        val endpoint = activeEndpoint ?: return
        state = UpdateUiState.Checking
        renderer.render(state)
        executor.execute {
            val userAgent = "ZeEx/$currentVersion"
            val result =
                runCatching {
                    val jsonText =
                        UpdateHttp.fetchBoundedText(
                            url = endpoint.releasesUrl,
                            accept = "application/vnd.github+json",
                            userAgent = userAgent,
                            allowLocalHttp = endpoint.allowLocalHttp,
                            maxBytes = MAX_METADATA_BYTES,
                        )
                    val bridgeReq =
                        request("evaluate_update_release")
                            .put("currentVersion", currentVersion)
                            .put("releaseJson", jsonText)
                            .put("allowLocalHttp", endpoint.allowLocalHttp)
                    val evaluated = NativeBridge.call(bridgeReq)
                    if (evaluated.has("error")) {
                        val msg = evaluated.optJSONObject("error")?.optString("message")
                        throw IOException(msg ?: "Could not read release information")
                    }
                    evaluated
                }
            activity.runOnUiThread { applyCheckResult(endpoint, result) }
        }
    }

    private fun applyCheckResult(
        endpoint: UpdateEndpointConfig,
        result: Result<JSONObject>,
    ) {
        if (endpoint != activeEndpoint) return
        result.fold(
            onSuccess = { report ->
                val status = report.optString("status", "")
                val message = report.optString("message", "")
                val releaseObj = report.optJSONObject("release")
                state =
                    if (status == "update_available" && releaseObj != null) {
                        UpdateUiState.Available(UpdateFormatters.parseRelease(releaseObj))
                    } else {
                        UpdateUiState.UpToDate(
                            message.ifBlank { activity.getString(R.string.update_up_to_date, currentVersion) },
                        )
                    }
                renderer.render(state)
            },
            onFailure = { error ->
                val detail = error.message?.takeIf { it.isNotBlank() } ?: error.javaClass.simpleName
                state = UpdateUiState.Error(activity.getString(R.string.update_check_failed, detail))
                renderer.render(state)
            },
        )
    }

    private fun handlePrimaryAction() {
        when (val current = state) {
            is UpdateUiState.Available -> startDownload(current.release)
            is UpdateUiState.ReadyToInstall -> triggerInstall(current.release, current.apkFile)
            else -> Unit
        }
    }

    private fun handleSecondaryAction() {
        when (state) {
            is UpdateUiState.Downloading -> cancelled.set(true)
            is UpdateUiState.Available, is UpdateUiState.ReadyToInstall -> {
                UpdateFormatters.cleanupDownloads(activity)
                state = idleState
                renderer.render(state)
            }
            else -> Unit
        }
    }

    private fun startDownload(release: AndroidRelease) {
        sync()
        val endpoint = activeEndpoint ?: return
        cancelled.set(false)
        state = UpdateUiState.Downloading(release, 0L, release.sizeBytes)
        renderer.render(state)
        executor.execute {
            val updatesDir = File(activity.noBackupFilesDir, UPDATES_SUBDIR).apply { mkdirs() }
            val partFile = File(updatesDir, "${release.assetName}.part")
            val finalFile = File(updatesDir, release.assetName)
            partFile.delete()
            val spec =
                ApkDownloadSpec(
                    release = release,
                    partFile = partFile,
                    userAgent = "ZeEx/$currentVersion",
                    allowLocalHttp = endpoint.allowLocalHttp,
                    cancelled = cancelled,
                )
            val result =
                runCatching {
                    downloadAndVerifyApk(activity, spec, finalFile) { done, total ->
                        activity.runOnUiThread {
                            if (state is UpdateUiState.Downloading) {
                                state = UpdateUiState.Downloading(release, done, total)
                                renderer.renderProgress(done, total)
                            }
                        }
                    }
                }
            activity.runOnUiThread { applyDownloadResult(endpoint, release, partFile, result) }
        }
    }

    private fun applyDownloadResult(
        endpoint: UpdateEndpointConfig,
        release: AndroidRelease,
        partFile: File,
        result: Result<File>,
    ) {
        if (endpoint != activeEndpoint) {
            partFile.delete()
            result.getOrNull()?.delete()
            return
        }
        result.fold(
            onSuccess = { apkFile ->
                state = UpdateUiState.ReadyToInstall(release, apkFile)
                renderer.render(state)
                triggerInstall(release, apkFile)
            },
            onFailure = { error ->
                partFile.delete()
                if (cancelled.get() || error is InterruptedException) {
                    state = UpdateUiState.Available(release)
                    Toast.makeText(activity, R.string.update_download_cancelled, Toast.LENGTH_SHORT).show()
                } else {
                    val detail = error.message?.takeIf { it.isNotBlank() } ?: error.javaClass.simpleName
                    state = UpdateUiState.Error(activity.getString(R.string.update_download_failed, detail))
                }
                renderer.render(state)
            },
        )
    }

    private fun triggerInstall(
        release: AndroidRelease,
        apkFile: File,
    ) {
        if (!apkFile.isFile) {
            state = UpdateUiState.Available(release)
            renderer.render(state)
            return
        }
        if (!activity.packageManager.canRequestPackageInstalls()) {
            promptUnknownSourcesPermission()
            return
        }
        val uri = ZeExFileProvider.buildUpdateApkUri(activity, apkFile.name)
        val intent =
            Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, APK_MIME)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
        runCatching { activity.startActivity(intent) }.onFailure { error ->
            val detail = error.message?.takeIf { it.isNotBlank() } ?: error.javaClass.simpleName
            Toast
                .makeText(
                    activity,
                    activity.getString(R.string.update_install_failed, detail),
                    Toast.LENGTH_LONG,
                ).show()
        }
    }

    private fun promptUnknownSourcesPermission() {
        activeDialog?.dismiss()
        activeDialog =
            AlertDialog
                .Builder(activity)
                .setTitle(R.string.update_install_permission_title)
                .setMessage(R.string.update_install_permission_body)
                .setPositiveButton(R.string.update_open_permission_settings) { _, _ ->
                    val intent =
                        Intent(
                            Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                            Uri.parse("package:${activity.packageName}"),
                        )
                    runCatching { activity.startActivity(intent) }
                }.setNegativeButton(R.string.cancel_action, null)
                .show()
    }
}
