package com.zeex.app

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.drawable.Drawable
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.util.LruCache
import java.util.concurrent.Executors
import kotlin.math.ceil

internal sealed interface AppIconKey {
    data object ZeexApp : AppIconKey

    data class Component(
        val flattened: String,
    ) : AppIconKey

    data class MimeDefault(
        val mimeType: String,
    ) : AppIconKey
}

internal fun resolveAndroidRowIconKey(
    fileName: String,
    viewerKind: String?,
    saved: SavedOpenHandler?,
): AppIconKey =
    when {
        saved is SavedOpenHandler.ZeexTextEditor -> AppIconKey.ZeexApp
        saved is SavedOpenHandler.ExternalApp -> AppIconKey.Component(saved.component)
        viewerKind != null -> AppIconKey.ZeexApp
        else -> AppIconKey.MimeDefault(detectAndroidMimeType(fileName))
    }

internal fun iconKeyForSavedHandler(handler: SavedOpenHandler): AppIconKey =
    when (handler) {
        SavedOpenHandler.ZeexTextEditor -> AppIconKey.ZeexApp
        is SavedOpenHandler.ExternalApp -> AppIconKey.Component(handler.component)
    }

private sealed interface CachedAppIcon {
    data class Ready(
        val bitmap: Bitmap,
    ) : CachedAppIcon

    data object Missing : CachedAppIcon
}

internal class AppIconCache(
    context: Context,
) {
    private val appContext = context.applicationContext
    private val main = Handler(Looper.getMainLooper())
    private val executor = Executors.newSingleThreadExecutor()
    private val iconPx =
        ceil(ICON_TARGET_DP * appContext.resources.displayMetrics.density)
            .toInt()
            .coerceIn(MIN_ICON_PX, MAX_ICON_PX)
    private val memCache =
        object : LruCache<AppIconKey, CachedAppIcon>(DEFAULT_MEM_CAP_BYTES) {
            override fun sizeOf(
                key: AppIconKey,
                value: CachedAppIcon,
            ): Int =
                when (value) {
                    is CachedAppIcon.Ready -> value.bitmap.allocationByteCount.coerceAtLeast(1)
                    CachedAppIcon.Missing -> MISSING_ENTRY_BYTES
                }
        }
    private val inFlight = HashSet<AppIconKey>()
    private val waiters = HashMap<AppIconKey, MutableList<() -> Unit>>()

    fun getOrSchedule(
        key: AppIconKey,
        onReady: () -> Unit,
    ): Bitmap? {
        val cached = memCache[key]
        if (cached != null) {
            return (cached as? CachedAppIcon.Ready)?.bitmap?.takeUnless { it.isRecycled }
        }
        waiters.getOrPut(key) { ArrayList(2) }.add(onReady)
        if (inFlight.add(key)) {
            executor.execute {
                val resolved = loadIconBitmap(key)
                main.post {
                    inFlight.remove(key)
                    memCache.put(
                        key,
                        if (resolved != null) CachedAppIcon.Ready(resolved) else CachedAppIcon.Missing,
                    )
                    val callbacks = waiters.remove(key).orEmpty()
                    for (cb in callbacks) {
                        cb()
                    }
                }
            }
        }
        return null
    }

    fun clearExternal() {
        val snapshot = memCache.snapshot()
        for (key in snapshot.keys) {
            if (key != AppIconKey.ZeexApp) {
                memCache.remove(key)
            }
        }
    }

    private fun loadIconBitmap(key: AppIconKey): Bitmap? {
        val pm = appContext.packageManager
        val drawable =
            when (key) {
                AppIconKey.ZeexApp -> runCatching { appContext.applicationInfo.loadIcon(pm) }.getOrNull()
                is AppIconKey.Component -> loadComponentDrawable(pm, key.flattened)
                is AppIconKey.MimeDefault -> loadDefaultMimeDrawable(pm, key.mimeType)
            }
        return drawable?.let { rasterizeDrawable(it, iconPx) }
    }

    private fun loadComponentDrawable(
        pm: PackageManager,
        flattened: String,
    ): Drawable? {
        val component = ComponentName.unflattenFromString(flattened) ?: return null
        return runCatching {
            val info = pm.getActivityInfo(component, PackageManager.ComponentInfoFlags.of(0L))
            info.loadIcon(pm)
        }.getOrNull()
    }

    private fun loadDefaultMimeDrawable(
        pm: PackageManager,
        mimeType: String,
    ): Drawable? {
        val probeUri = Uri.parse("content://${ZeExFileProvider.authority(appContext)}/probe")
        val contentIntent =
            Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(probeUri, mimeType)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
        val typeOnlyIntent =
            Intent(Intent.ACTION_VIEW).apply {
                setType(mimeType)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
        return resolveSingleExternalDrawable(pm, contentIntent)
            ?: resolveSingleExternalDrawable(pm, typeOnlyIntent)
    }

    private fun resolveSingleExternalDrawable(
        pm: PackageManager,
        intent: Intent,
    ): Drawable? {
        val flags = PackageManager.ResolveInfoFlags.of(PackageManager.MATCH_DEFAULT_ONLY.toLong())
        val resolved = runCatching { pm.resolveActivity(intent, flags) }.getOrNull()
        val resolvedInfo = resolved?.activityInfo
        val resolvedPkg = resolvedInfo?.packageName
        val externalPkg =
            resolvedPkg != null && resolvedPkg != ANDROID_SYSTEM_PKG && resolvedPkg != appContext.packageName
        val isSpecificDefault =
            externalPkg && !resolvedInfo.name.contains(RESOLVER_CLASS_TOKEN, ignoreCase = true)
        if (isSpecificDefault) {
            return runCatching { resolved.loadIcon(pm) }.getOrNull()
        }
        val candidates =
            runCatching { pm.queryIntentActivities(intent, flags) }
                .getOrDefault(emptyList())
                .filter { info ->
                    val pkg = info.activityInfo?.packageName
                    pkg != null && pkg != ANDROID_SYSTEM_PKG && pkg != appContext.packageName
                }
        val distinctPackages = candidates.mapNotNull { it.activityInfo?.packageName }.distinct()
        return if (distinctPackages.size == 1) {
            runCatching { candidates.first().loadIcon(pm) }.getOrNull()
        } else {
            null
        }
    }

    private fun rasterizeDrawable(
        drawable: Drawable,
        sizePx: Int,
    ): Bitmap? =
        runCatching {
            val bitmap = Bitmap.createBitmap(sizePx, sizePx, Bitmap.Config.ARGB_8888)
            val canvas = Canvas(bitmap)
            drawable.setBounds(0, 0, sizePx, sizePx)
            drawable.draw(canvas)
            bitmap
        }.getOrNull()

    private companion object {
        const val ICON_TARGET_DP = 36f
        const val MIN_ICON_PX = 48
        const val MAX_ICON_PX = 144
        const val DEFAULT_MEM_CAP_BYTES = 4 * 1024 * 1024
        const val MISSING_ENTRY_BYTES = 64
        const val ANDROID_SYSTEM_PKG = "android"
        const val RESOLVER_CLASS_TOKEN = "ResolverActivity"
    }
}
