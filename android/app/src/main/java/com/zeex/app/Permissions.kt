package com.zeex.app

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.provider.Settings

internal class Permissions(
    private val activity: Activity,
) {
    private val packageUri get() = Uri.fromParts("package", activity.packageName, null)

    fun storage() {
        val intent = Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, packageUri)
        val fallback = Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION)
        activity.startActivity(if (intent.resolveActivity(activity.packageManager) != null) intent else fallback)
    }

    fun notifications() = request(Manifest.permission.POST_NOTIFICATIONS, NOTIFICATIONS)

    fun camera() = request(Manifest.permission.CAMERA, CAMERA)

    private fun request(
        permission: String,
        code: Int,
    ) {
        activity.requestPermissions(arrayOf(permission), code)
    }

    fun settings() {
        activity.startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, packageUri))
    }

    companion object {
        const val NOTIFICATIONS = 22
        const val CAMERA = 25
    }
}
