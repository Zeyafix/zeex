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
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.widget.Toast
import org.json.JSONObject

internal val Context.phone: PhoneApplication
    get() = checkNotNull(applicationContext as? PhoneApplication)

internal fun Context.permitted(permission: String): Boolean =
    checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED

class PcAccessService : Service() {
    private val main = Handler(Looper.getMainLooper())
    private val manager by lazy { checkNotNull(getSystemService(NotificationManager::class.java)) }
    private val monitor by lazy { LanMonitor(this, ::network) }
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
        if (!running || access == null) return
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
                main.postDelayed({ update(request("status"), current) }, STATUS_INTERVAL)
            }
        }
    }

    private fun notification(access: Access?): Notification {
        val open =
            PendingIntent.getActivity(
                this,
                0,
                Intent(this, MainActivity::class.java),
                PendingIntent.FLAG_IMMUTABLE,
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
        private const val STOP = "com.zeex.app.STOP"
        private const val NOTICE = 22
        private const val CHANNEL = "pc_access"
        private const val STATUS_INTERVAL = 2000L
    }
}
