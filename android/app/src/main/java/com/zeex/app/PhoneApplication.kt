package com.zeex.app

import android.app.Application
import android.os.Environment
import android.os.Handler
import android.os.Looper
import org.json.JSONObject
import java.nio.ByteBuffer
import java.util.concurrent.Executors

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

    fun open(state: String) {
        val storage = Environment.getExternalStorageDirectory().absolutePath
        val response = call(request("open").put("state", state).put("storage", storage))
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

class PhoneApplication : Application() {
    private val worker = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())
    private var opened = false

    internal var access: Access? = null
        private set

    internal var observer: ((Access?) -> Unit)? = null

    internal fun publish(value: Access?) {
        if (access != value) {
            access = value
            observer?.invoke(value)
        }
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

    internal fun submitBinary(
        input: JSONObject,
        complete: (NativeBinaryResponse?) -> Unit = {},
    ) {
        worker.execute {
            val result = runCatching { executeBinary(input) }
            main.post { complete(result.getOrNull()) }
        }
    }

    private fun executeBinary(input: JSONObject): NativeBinaryResponse? {
        if (!Environment.isExternalStorageManager()) {
            if (opened) NativeBridge.call(request("close"))
            opened = false
            return null
        }
        if (!opened) {
            NativeBridge.open(noBackupFilesDir.absolutePath)
            opened = true
        }
        return NativeBridge.callBinary(input)
    }

    private fun execute(
        input: JSONObject,
        preserveErrors: Boolean,
    ): JSONObject? {
        val operation = input.getString("op")
        if (operation == "close" || !Environment.isExternalStorageManager()) {
            if (opened) NativeBridge.call(request("close"))
            opened = false
            return null
        }
        if (!opened && operation != "disable") {
            NativeBridge.open(noBackupFilesDir.absolutePath)
            opened = true
        }
        return if (opened) {
            val response = NativeBridge.call(input)
            val folderFailure = operation == "folder" && response.has("path")
            response.takeUnless { !preserveErrors && it.has("error") && !folderFailure }
        } else {
            null
        }
    }
}

internal data class Access(
    val url: String,
    val sessions: Int,
    val fingerprint: String?,
    val pairingCodeActive: Boolean = false,
) {
    val label: String
        get() = if (fingerprint == null) "Trusted HTTP" else "TLS"

    val summary: String
        get() = "$label · $sessions connected\n$url"

    companion object {
        fun from(value: JSONObject?): Access? =
            value?.takeUnless { it.isNull("url") }?.let {
                Access(
                    it.getString("url"),
                    it.getInt("sessions"),
                    it.opt("fingerprint") as? String,
                    it.optBoolean("pairingCodeActive", false),
                )
            }
    }
}
