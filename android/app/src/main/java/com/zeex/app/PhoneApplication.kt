package com.zeex.app

import android.app.Application
import android.content.Context
import android.os.Environment
import android.os.Handler
import android.os.Looper
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.nio.ByteBuffer
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicLong

internal class NativeBinaryResponse(
    val json: JSONObject,
    val bytes: ByteArray?,
    val offset: Int,
    val length: Int,
)

internal object NativeBridge {
    private const val VERSION = 4
    private const val BINARY_MAGIC: Byte = 0
    private const val HEADER_PREFIX_BYTES = 5

    init {
        System.loadLibrary("zeex_android")
    }

    private external fun exchange(
        version: Int,
        bytes: ByteArray,
    ): ByteArray?

    fun call(request: JSONObject): JSONObject {
        val response = checkNotNull(exchange(VERSION, request.toString().encodeToByteArray()))
        return JSONObject(response.decodeToString())
    }

    fun callBinary(request: JSONObject): NativeBinaryResponse {
        val raw = checkNotNull(exchange(VERSION, request.toString().encodeToByteArray()))
        if (raw.size >= HEADER_PREFIX_BYTES && raw[0] == BINARY_MAGIC) {
            val metaLen = ByteBuffer.wrap(raw, 1, HEADER_PREFIX_BYTES - 1).int
            val metaEnd = HEADER_PREFIX_BYTES + metaLen
            check(metaLen >= 0 && metaEnd <= raw.size)
            val meta = JSONObject(raw.decodeToString(HEADER_PREFIX_BYTES, metaEnd))
            return NativeBinaryResponse(meta, raw, metaEnd, raw.size - metaEnd)
        }
        return NativeBinaryResponse(JSONObject(raw.decodeToString()), null, 0, 0)
    }

    fun callWithBinary(
        header: JSONObject,
        payload: ByteArray,
        payloadLength: Int,
    ): JSONObject {
        val meta = header.toString().encodeToByteArray()
        val frame = ByteArray(HEADER_PREFIX_BYTES + meta.size + payloadLength)
        frame[0] = BINARY_MAGIC
        ByteBuffer.wrap(frame, 1, HEADER_PREFIX_BYTES - 1).putInt(meta.size)
        System.arraycopy(meta, 0, frame, HEADER_PREFIX_BYTES, meta.size)
        System.arraycopy(payload, 0, frame, HEADER_PREFIX_BYTES + meta.size, payloadLength)
        val response = checkNotNull(exchange(VERSION, frame))
        return JSONObject(response.decodeToString())
    }

    fun open(
        context: Context,
        state: String,
    ) {
        val storage = Environment.getExternalStorageDirectory().absolutePath
        val cacheDir = File(context.cacheDir, "row_thumbs").absolutePath
        val volumes = enumerateMountedStorageVolumes(context)
        val payload =
            request("open")
                .put("state", state)
                .put("storage", storage)
                .put("cacheDir", cacheDir)
        if (volumes.length() > 0) {
            payload.put("volumes", volumes)
        }
        val response = call(payload)
        check(response.optInt("version") == VERSION)
    }
}

internal fun request(operation: String): JSONObject = JSONObject().put("op", operation)

internal fun command(
    type: String,
    configure: JSONObject.() -> Unit = {},
): JSONObject {
    val body = JSONObject().put("sessionId", "android-main").put("type", type)
    return request("command").put("command", body.apply(configure))
}

internal data class TransportSettings(
    val securityMode: String = MODE_TLS,
    val bindHost: String = DEFAULT_BIND_HOST,
    val port: Int = DEFAULT_PORT,
    val allowHttpOverrideAcknowledged: Boolean = false,
    val autoResetHttpToTlsOnDisable: Boolean = true,
    val autoResetHttpToTlsOnNetworkChange: Boolean = true,
) {
    val isHttp: Boolean
        get() = securityMode == MODE_HTTP

    val isSecureDefault: Boolean
        get() =
            !isHttp &&
                !allowHttpOverrideAcknowledged &&
                autoResetHttpToTlsOnDisable &&
                autoResetHttpToTlsOnNetworkChange

    fun toJson(): JSONObject =
        JSONObject()
            .put("securityMode", securityMode)
            .put("bindHost", bindHost)
            .put("port", port)
            .put("allowHttpOverrideAcknowledged", allowHttpOverrideAcknowledged)
            .put("autoResetHttpToTlsOnDisable", autoResetHttpToTlsOnDisable)
            .put("autoResetHttpToTlsOnNetworkChange", autoResetHttpToTlsOnNetworkChange)

    companion object {
        const val MODE_TLS = "tls"
        const val MODE_HTTP = "http_trusted_network"
        private const val DEFAULT_BIND_HOST = "127.0.0.1"
        private const val DEFAULT_PORT = 8443

        fun from(value: JSONObject?): TransportSettings? =
            value?.let {
                TransportSettings(
                    securityMode = it.optString("securityMode", MODE_TLS),
                    bindHost = it.optString("bindHost", DEFAULT_BIND_HOST),
                    port = it.optInt("port", DEFAULT_PORT),
                    allowHttpOverrideAcknowledged = it.optBoolean("allowHttpOverrideAcknowledged", false),
                    autoResetHttpToTlsOnDisable = it.optBoolean("autoResetHttpToTlsOnDisable", true),
                    autoResetHttpToTlsOnNetworkChange = it.optBoolean("autoResetHttpToTlsOnNetworkChange", true),
                )
            }
    }
}

internal data class PendingPairing(
    val challengeId: String,
    val clientLabel: String,
    val isHttp: Boolean,
    val verificationCode: String?,
    val createdAtUnixSecs: Long,
    val expiresAtUnixSecs: Long,
) {
    val transportLabel: String
        get() = if (isHttp) "Trusted HTTP" else "TLS"

    companion object {
        fun from(value: JSONObject): PendingPairing =
            PendingPairing(
                challengeId = value.getString("challengeId"),
                clientLabel = value.optString("clientLabel", ""),
                isHttp = value.optString("transportMode", TransportSettings.MODE_TLS) == TransportSettings.MODE_HTTP,
                verificationCode = value.opt("verificationCode") as? String,
                createdAtUnixSecs = value.optLong("createdAtUnixSecs", 0L),
                expiresAtUnixSecs = value.optLong("expiresAtUnixSecs", 0L),
            )

        fun listFrom(array: JSONArray?): List<PendingPairing> {
            if (array == null) return emptyList()
            val items = ArrayList<PendingPairing>(array.length())
            for (i in 0 until array.length()) {
                items.add(from(array.getJSONObject(i)))
            }
            return items
        }
    }
}

internal data class Access(
    val url: String,
    val sessions: Int,
    val fingerprint: String?,
    val pendingPairings: List<PendingPairing> = emptyList(),
    val discoveryInstanceId: String? = null,
    val settings: TransportSettings = TransportSettings(),
) {
    val isHttp: Boolean
        get() = settings.isHttp || fingerprint == null

    val label: String
        get() = if (isHttp) "Trusted HTTP" else "TLS"

    val summary: String
        get() {
            val pending = pendingPairings.firstOrNull()
            return if (pending != null) {
                val client = pending.clientLabel.ifBlank { "PC" }
                val codeSuffix = pending.verificationCode?.let { " · Code $it" }.orEmpty()
                "Pairing request from $client$codeSuffix\n$label · $sessions connected"
            } else {
                "$label · $sessions connected\n$url"
            }
        }

    companion object {
        fun from(value: JSONObject?): Access? =
            value?.takeUnless { it.isNull("url") }?.let {
                Access(
                    url = it.getString("url"),
                    sessions = it.getInt("sessions"),
                    fingerprint = it.opt("fingerprint") as? String,
                    pendingPairings = PendingPairing.listFrom(it.optJSONArray("pendingPairings")),
                    discoveryInstanceId = it.opt("discoveryInstanceId") as? String,
                    settings = TransportSettings.from(it.optJSONObject("settings")) ?: TransportSettings(),
                )
            }
    }
}

private fun isStatelessOperation(operation: String): Boolean =
    operation == "style" ||
        operation == "evaluate_update_release" ||
        operation == "verify_update_checksum"

class PhoneApplication : Application() {
    private val worker = Executors.newSingleThreadExecutor()
    private val transferWorker = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())

    @Volatile
    private var opened = false

    internal var access: Access? = null
        private set

    internal var transportSettings: TransportSettings = TransportSettings()
        private set

    internal var observer: ((Access?) -> Unit)? = null
    internal var serviceObserver: ((Access?) -> Unit)? = null

    internal fun publish(value: Access?) {
        val nextSettings = value?.settings ?: transportSettings
        val changed = access != value || transportSettings != nextSettings
        access = value
        transportSettings = nextSettings
        if (changed) {
            observer?.invoke(value)
            serviceObserver?.invoke(value)
        }
    }

    internal fun publishStatus(result: JSONObject?) {
        val nextSettings = TransportSettings.from(result?.optJSONObject("settings")) ?: transportSettings
        val nextAccess = Access.from(result)
        val changed = access != nextAccess || transportSettings != nextSettings
        access = nextAccess
        transportSettings = nextSettings
        if (changed) {
            observer?.invoke(nextAccess)
            serviceObserver?.invoke(nextAccess)
        }
    }

    internal fun publishTransportSettings(settings: TransportSettings) {
        val updatedAccess = access?.copy(settings = settings)
        val changed = transportSettings != settings || access != updatedAccess
        transportSettings = settings
        access = updatedAccess
        if (changed) {
            observer?.invoke(updatedAccess)
            serviceObserver?.invoke(updatedAccess)
        }
    }

    internal fun refreshStatus(complete: (() -> Unit)? = null) {
        submit(request("status")) { result ->
            if (result != null) {
                publishStatus(result)
            }
            complete?.invoke()
        }
    }

    internal fun syncVolumes(complete: (JSONObject?) -> Unit = {}) {
        val volumes = enumerateMountedStorageVolumes(this)
        if (volumes.length() == 0) {
            complete(null)
            return
        }
        submit(request("sync_volumes").put("volumes", volumes), complete)
    }

    internal fun submit(
        input: JSONObject,
        complete: (JSONObject?) -> Unit = {},
    ) {
        worker.execute {
            val result = runCatching { execute(input, preserveErrors = false) }
            main.post { complete(result.getOrNull()) }
        }
    }

    internal fun submitRaw(
        input: JSONObject,
        complete: (JSONObject?) -> Unit = {},
    ) {
        worker.execute {
            val result = runCatching { execute(input, preserveErrors = true) }
            main.post { complete(result.getOrNull()) }
        }
    }

    internal fun submitTransferControl(
        input: JSONObject,
        complete: (JSONObject?) -> Unit = {},
    ) {
        transferWorker.execute {
            val result =
                runCatching {
                    if (!opened || !Environment.isExternalStorageManager()) {
                        null
                    } else {
                        NativeBridge.call(input)
                    }
                }
            main.post { complete(result.getOrNull()) }
        }
    }

    internal fun submitBinary(
        input: JSONObject,
        latestSeq: AtomicLong? = null,
        expectedSeq: Long = 0L,
        complete: (NativeBinaryResponse?) -> Unit = {},
    ) {
        worker.execute {
            if (latestSeq != null && latestSeq.get() != expectedSeq) {
                return@execute
            }
            val result =
                runCatching {
                    if (!Environment.isExternalStorageManager()) {
                        if (opened) NativeBridge.call(request("close"))
                        opened = false
                        null
                    } else {
                        if (!opened) {
                            NativeBridge.open(this, noBackupFilesDir.absolutePath)
                            opened = true
                        }
                        NativeBridge.callBinary(input)
                    }
                }
            if (latestSeq == null || latestSeq.get() == expectedSeq) {
                main.post { complete(result.getOrNull()) }
            }
        }
    }

    internal fun submitFrame(
        header: JSONObject,
        payload: ByteArray,
        payloadLength: Int,
        complete: (JSONObject?) -> Unit,
    ) {
        worker.execute {
            val result =
                runCatching {
                    if (!Environment.isExternalStorageManager()) {
                        null
                    } else {
                        if (!opened) {
                            NativeBridge.open(this, noBackupFilesDir.absolutePath)
                            opened = true
                        }
                        NativeBridge.callWithBinary(header, payload, payloadLength)
                    }
                }
            main.post { complete(result.getOrNull()) }
        }
    }

    private fun execute(
        input: JSONObject,
        preserveErrors: Boolean,
    ): JSONObject? {
        val operation = input.getString("op")
        return when {
            isStatelessOperation(operation) ->
                NativeBridge.call(input).takeUnless { !preserveErrors && it.has("error") }
            operation == "close" || !Environment.isExternalStorageManager() -> {
                if (opened) NativeBridge.call(request("close"))
                opened = false
                null
            }
            else -> {
                if (!opened && operation != "disable") {
                    NativeBridge.open(this, noBackupFilesDir.absolutePath)
                    opened = true
                }
                if (opened) {
                    val response = NativeBridge.call(input)
                    val folderFailure = operation == "folder" && response.has("path")
                    response.takeUnless { !preserveErrors && it.has("error") && !folderFailure }
                } else {
                    null
                }
            }
        }
    }
}
