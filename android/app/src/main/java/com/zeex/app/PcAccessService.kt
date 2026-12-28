package com.zeex.app

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.widget.Toast
import org.json.JSONObject
import java.net.URI

internal val Context.phone: PhoneApplication
    get() = checkNotNull(applicationContext as? PhoneApplication)

internal fun Context.permitted(permission: String): Boolean =
    checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED

private data class DiscoveryAdvertisementKey(
    val instanceId: String,
    val port: Int,
    val isHttp: Boolean,
    val deviceName: String,
)

private class LanDiscoveryAdvertiser(
    context: Context,
) {
    private val appContext = context.applicationContext
    private val nsdManager: NsdManager? = appContext.getSystemService(NsdManager::class.java)
    private val wifiManager: WifiManager? = appContext.getSystemService(WifiManager::class.java)
    private var multicastLock: WifiManager.MulticastLock? = null
    private var registrationListener: NsdManager.RegistrationListener? = null
    private var currentKey: DiscoveryAdvertisementKey? = null

    fun sync(access: Access?) {
        if (access == null) {
            stop()
            return
        }
        acquireMulticastLock()
        val key = buildKey(access)
        if (key != null && (key != currentKey || registrationListener == null)) {
            unregisterService()
            registerService(key)
        }
    }

    private fun buildKey(access: Access): DiscoveryAdvertisementKey? {
        val instanceId = access.discoveryInstanceId?.takeIf(String::isNotBlank)
        val port = runCatching { URI(access.url).port }.getOrNull()?.takeIf { it > 0 }
        return if (instanceId != null && port != null) {
            DiscoveryAdvertisementKey(
                instanceId = instanceId,
                port = port,
                isHttp = access.isHttp,
                deviceName = deviceName(),
            )
        } else {
            null
        }
    }

    fun stop() {
        unregisterService()
        releaseMulticastLock()
    }

    private fun acquireMulticastLock() {
        val existing = multicastLock
        if (existing != null && existing.isHeld) return
        val lock =
            existing
                ?: wifiManager?.createMulticastLock(MULTICAST_LOCK_TAG)?.apply {
                    setReferenceCounted(false)
                }
        multicastLock = lock
        runCatching { lock?.acquire() }
    }

    private fun releaseMulticastLock() {
        val lock = multicastLock
        if (lock != null && lock.isHeld) {
            runCatching { lock.release() }
        }
        multicastLock = null
    }

    private fun registerService(key: DiscoveryAdvertisementKey) {
        val manager = nsdManager ?: return
        val serviceInfo =
            NsdServiceInfo().apply {
                serviceName = "ZeEx-${key.instanceId.take(INSTANCE_PREFIX_LENGTH)}"
                serviceType = SERVICE_TYPE
                port = key.port
                setAttribute("v", PROTOCOL_VERSION)
                setAttribute("id", key.instanceId)
                setAttribute("name", key.deviceName)
                setAttribute("mode", if (key.isHttp) "http" else "tls")
            }
        val listener =
            object : NsdManager.RegistrationListener {
                override fun onServiceRegistered(info: NsdServiceInfo) = Unit

                override fun onRegistrationFailed(
                    info: NsdServiceInfo,
                    errorCode: Int,
                ) {
                    if (registrationListener === this) {
                        registrationListener = null
                        currentKey = null
                    }
                }

                override fun onServiceUnregistered(info: NsdServiceInfo) = Unit

                override fun onUnregistrationFailed(
                    info: NsdServiceInfo,
                    errorCode: Int,
                ) = Unit
            }
        val registered =
            runCatching {
                manager.registerService(serviceInfo, NsdManager.PROTOCOL_DNS_SD, listener)
            }
        if (registered.isSuccess) {
            registrationListener = listener
            currentKey = key
        } else {
            registrationListener = null
            currentKey = null
        }
    }

    private fun unregisterService() {
        val listener = registrationListener
        registrationListener = null
        currentKey = null
        if (listener != null) {
            runCatching { nsdManager?.unregisterService(listener) }
        }
    }

    private fun deviceName(): String =
        runCatching {
            Settings.Global.getString(appContext.contentResolver, Settings.Global.DEVICE_NAME)
        }.getOrNull()
            ?.trim()
            ?.takeIf(String::isNotEmpty)
            ?: Build.MODEL
                .orEmpty()
                .trim()
                .ifEmpty { "Android" }

    private companion object {
        const val MULTICAST_LOCK_TAG = "zeex-lan-discovery"
        const val SERVICE_TYPE = "_zeex._tcp."
        const val PROTOCOL_VERSION = "2"
        const val INSTANCE_PREFIX_LENGTH = 8
    }
}

class PcAccessService : Service() {
    private val main = Handler(Looper.getMainLooper())
    private val manager by lazy { checkNotNull(getSystemService(NotificationManager::class.java)) }
    private val monitor by lazy { LanMonitor(this, ::network) }
    private val advertiser by lazy { LanDiscoveryAdvertiser(this) }
    private var generation = 0
    private var running = false
    private var lastNotificationSummary: String? = null

    override fun onBind(intent: Intent) = null

    override fun onStartCommand(
        intent: Intent?,
        flags: Int,
        startId: Int,
    ): Int {
        if (intent?.action == START && allowed()) {
            manager.createNotificationChannel(
                NotificationChannel(CHANNEL, getString(R.string.access), NotificationManager.IMPORTANCE_LOW),
            )
            lastNotificationSummary = phone.access?.summary
            startForeground(NOTICE, notification(phone.access))
            running = true
            phone.serviceObserver = ::onAccessUpdated
            monitor.start()
        } else {
            stopAccess()
        }
        return START_NOT_STICKY
    }

    private fun onAccessUpdated(access: Access?) {
        if (!running) return
        advertiser.sync(access)
        if (access == null) return
        if (lastNotificationSummary != access.summary) {
            lastNotificationSummary = access.summary
            manager.notify(NOTICE, notification(access))
        }
    }

    private fun allowed(): Boolean =
        Environment.isExternalStorageManager() &&
            permitted(Manifest.permission.POST_NOTIFICATIONS) &&
            manager.areNotificationsEnabled() &&
            manager.getNotificationChannel(CHANNEL)?.importance != NotificationManager.IMPORTANCE_NONE

    override fun onDestroy() {
        shutdown()
        super.onDestroy()
    }

    private fun shutdown() {
        if (running) {
            running = false
            generation++
            lastNotificationSummary = null
            phone.serviceObserver = null
            advertiser.stop()
            monitor.stop()
            main.removeCallbacksAndMessages(null)
            phone.publish(null)
            phone.submit(request("disable")) { result ->
                if (result != null) {
                    phone.publishStatus(result)
                }
            }
        }
    }

    private fun stopAccess() {
        shutdown()
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    private fun network(input: JSONObject?) {
        if (input == null) {
            Toast.makeText(this, R.string.no_network, Toast.LENGTH_LONG).show()
            stopAccess()
        } else {
            generation++
            main.removeCallbacksAndMessages(null)
            update(input, generation)
        }
    }

    private fun update(
        input: JSONObject,
        current: Int,
    ) {
        phone.submit(input) { result ->
            if (!running || current != generation) return@submit
            val access = Access.from(result)
            if (access == null || !allowed()) {
                Toast.makeText(this, R.string.access_failed, Toast.LENGTH_LONG).show()
                stopAccess()
            } else {
                phone.publishStatus(result)
                advertiser.sync(access)
                main.postDelayed({ update(request("status"), current) }, STATUS_INTERVAL)
            }
        }
    }

    private fun notification(access: Access?): Notification {
        val openIntent =
            Intent(this, MainActivity::class.java)
                .putExtra(EXTRA_OPEN_PC_ACCESS, true)
        val open =
            PendingIntent.getActivity(
                this,
                0,
                openIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
        val disable =
            PendingIntent.getService(
                this,
                0,
                Intent(this, PcAccessService::class.java).setAction(STOP),
                PendingIntent.FLAG_IMMUTABLE,
            )
        val summary = access?.summary ?: getString(R.string.connecting)
        val action = Notification.Action.Builder(null, getString(R.string.stop), disable).build()
        return Notification
            .Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_folder)
            .setContentTitle(getString(R.string.access))
            .setContentText(summary.replace('\n', ' '))
            .setStyle(Notification.BigTextStyle().bigText(summary))
            .setContentIntent(open)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setVisibility(Notification.VISIBILITY_PRIVATE)
            .addAction(action)
            .build()
    }

    companion object {
        internal const val START = "com.zeex.app.START"
        internal const val EXTRA_OPEN_PC_ACCESS = "com.zeex.app.OPEN_PC_ACCESS"
        private const val STOP = "com.zeex.app.STOP"
        private const val NOTICE = 22
        private const val CHANNEL = "pc_access"
        private const val STATUS_INTERVAL = 1000L
    }
}
