package com.zeex.app

import android.app.Activity
import android.app.AlertDialog
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.view.LayoutInflater
import android.view.View
import android.view.ViewGroup
import android.webkit.MimeTypeMap
import android.widget.ArrayAdapter
import android.widget.ImageView
import android.widget.RadioButton
import android.widget.TextView
import android.widget.Toast
import org.json.JSONObject

private const val PREFS_NAME = "zeex_file_open_prefs"
private const val PREFS_KEY_ASSOCIATIONS = "associations"
private const val KIND_TEXT_EDITOR = "zeex_text_editor"
private const val KIND_EXTERNAL = "external_app"
private const val MAX_TYPE_KEY_LENGTH = 32
internal const val NO_EXTENSION_TYPE_KEY = "(no extension)"

private val MIME_OVERRIDES =
    mapOf(
        ".txt" to "text/plain",
        ".log" to "text/plain",
        ".ini" to "text/plain",
        ".cfg" to "text/plain",
        ".conf" to "text/plain",
        ".toml" to "text/plain",
        ".rs" to "text/plain",
        ".kt" to "text/plain",
        ".java" to "text/plain",
        ".py" to "text/plain",
        ".c" to "text/plain",
        ".h" to "text/plain",
        ".cpp" to "text/plain",
        ".sh" to "text/plain",
        ".ps1" to "text/plain",
        ".ts" to "text/plain",
        ".md" to "text/markdown",
        ".markdown" to "text/markdown",
        ".json" to "application/json",
        ".xml" to "application/xml",
        ".yaml" to "text/yaml",
        ".yml" to "text/yaml",
        ".csv" to "text/csv",
        ".html" to "text/html",
        ".htm" to "text/html",
        ".css" to "text/css",
        ".js" to "text/javascript",
        ".pdf" to "application/pdf",
        ".zip" to "application/zip",
        ".tar" to "application/x-tar",
        ".gz" to "application/gzip",
        ".7z" to "application/x-7z-compressed",
        ".mp3" to "audio/mpeg",
        ".wav" to "audio/wav",
        ".ogg" to "audio/ogg",
        ".flac" to "audio/flac",
        ".mp4" to "video/mp4",
        ".m4v" to "video/mp4",
        ".mkv" to "video/x-matroska",
        ".webm" to "video/webm",
        ".mov" to "video/quicktime",
        ".avi" to "video/x-msvideo",
        ".3gp" to "video/3gpp",
        ".wmv" to "video/x-ms-wmv",
        ".flv" to "video/x-flv",
        ".mpg" to "video/mpeg",
        ".mpeg" to "video/mpeg",
        ".mts" to "video/mp2t",
        ".m2ts" to "video/mp2t",
        ".apk" to "application/vnd.android.package-archive",
    )

internal fun androidFileTypeKey(name: String): String {
    val base = name.substringAfterLast('/').substringAfterLast('\\')
    val dot = base.lastIndexOf('.')
    val hasExt = dot > 0 && dot < base.length - 1
    return if (!hasExt) {
        NO_EXTENSION_TYPE_KEY
    } else {
        normalizeAndroidTypeKey(base.substring(dot))
    }
}

private fun isTypeKeyBodyChar(ch: Char): Boolean = ch in 'a'..'z' || ch in '0'..'9' || ch == '_' || ch == '-'

internal fun normalizeAndroidTypeKey(raw: String): String {
    val trimmed = raw.trim()
    val emptyOrNone = trimmed.isEmpty() || trimmed.equals(NO_EXTENSION_TYPE_KEY, ignoreCase = true)
    if (emptyOrNone) return NO_EXTENSION_TYPE_KEY
    val lowered = trimmed.lowercase()
    val candidate = if (lowered.startsWith('.')) lowered else ".$lowered"
    val valid =
        candidate.length in 2..MAX_TYPE_KEY_LENGTH &&
            candidate.substring(1).all(::isTypeKeyBodyChar)
    return if (valid) candidate else NO_EXTENSION_TYPE_KEY
}

internal fun detectAndroidMimeType(name: String): String {
    val key = androidFileTypeKey(name)
    val mapped = MIME_OVERRIDES[key]
    if (mapped != null) return mapped
    val ext = key.removePrefix(".")
    val fromMap =
        if (key != NO_EXTENSION_TYPE_KEY) {
            MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext)
        } else {
            null
        }
    return fromMap ?: "application/octet-stream"
}

internal sealed interface SavedOpenHandler {
    data object ZeexTextEditor : SavedOpenHandler

    data class ExternalApp(
        val component: String,
        val displayName: String,
    ) : SavedOpenHandler
}

internal data class SavedOpenAssociation(
    val typeKey: String,
    val handler: SavedOpenHandler,
)

internal data class ExternalHandlerOption(
    val component: String,
    val displayName: String,
)

internal fun queryExternalViewHandlers(
    context: Context,
    fileName: String,
    contentUri: Uri?,
): List<ExternalHandlerOption> {
    val mime = detectAndroidMimeType(fileName)
    val intent =
        Intent(Intent.ACTION_VIEW).apply {
            if (contentUri != null) {
                setDataAndType(contentUri, mime)
            } else {
                setType(mime)
            }
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
    val pm = context.packageManager
    val flags = PackageManager.ResolveInfoFlags.of(PackageManager.MATCH_DEFAULT_ONLY.toLong())
    val resolved = runCatching { pm.queryIntentActivities(intent, flags) }.getOrDefault(emptyList())
    val seen = LinkedHashMap<String, ExternalHandlerOption>()
    for (info in resolved) {
        val activityInfo = info.activityInfo
        if (activityInfo != null && activityInfo.packageName != context.packageName) {
            val comp = ComponentName(activityInfo.packageName, activityInfo.name).flattenToShortString()
            val label =
                info
                    .loadLabel(pm)
                    .toString()
                    .trim()
                    .ifEmpty { activityInfo.packageName }
            seen.putIfAbsent(comp, ExternalHandlerOption(component = comp, displayName = label))
        }
    }
    return seen.values.sortedBy { it.displayName.lowercase() }
}

internal class FileOpenPreferencesStore(
    context: Context,
) {
    private val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    fun getForFile(fileName: String): SavedOpenHandler? = getForKey(androidFileTypeKey(fileName))

    fun getForKey(typeKey: String): SavedOpenHandler? = readMap()[normalizeAndroidTypeKey(typeKey)]

    fun set(
        typeKey: String,
        handler: SavedOpenHandler,
    ) {
        val map = readMap()
        map[normalizeAndroidTypeKey(typeKey)] = handler
        writeMap(map)
    }

    fun remove(typeKey: String) {
        val map = readMap()
        if (map.remove(normalizeAndroidTypeKey(typeKey)) != null) {
            writeMap(map)
        }
    }

    fun clear() {
        prefs.edit().remove(PREFS_KEY_ASSOCIATIONS).apply()
    }

    fun listAll(): List<SavedOpenAssociation> =
        readMap()
            .entries
            .sortedBy { it.key }
            .map { SavedOpenAssociation(typeKey = it.key, handler = it.value) }

    private fun readMap(): MutableMap<String, SavedOpenHandler> {
        val raw = prefs.getString(PREFS_KEY_ASSOCIATIONS, null)
        val root = raw?.let { runCatching { JSONObject(it) }.getOrNull() }
        val result = LinkedHashMap<String, SavedOpenHandler>()
        if (root != null) {
            val keys = root.keys()
            while (keys.hasNext()) {
                val key = normalizeAndroidTypeKey(keys.next())
                val handler = root.optJSONObject(key)?.let(::parseHandler)
                if (handler != null) {
                    result[key] = handler
                }
            }
        }
        return result
    }

    private fun writeMap(map: Map<String, SavedOpenHandler>) {
        val root = JSONObject()
        for ((key, handler) in map) {
            val obj =
                when (handler) {
                    SavedOpenHandler.ZeexTextEditor -> JSONObject().put("kind", KIND_TEXT_EDITOR)
                    is SavedOpenHandler.ExternalApp ->
                        JSONObject()
                            .put("kind", KIND_EXTERNAL)
                            .put("component", handler.component)
                            .put("displayName", handler.displayName)
                }
            root.put(key, obj)
        }
        prefs.edit().putString(PREFS_KEY_ASSOCIATIONS, root.toString()).apply()
    }

    private fun parseHandler(obj: JSONObject): SavedOpenHandler? =
        when (obj.optString("kind", "")) {
            KIND_TEXT_EDITOR -> SavedOpenHandler.ZeexTextEditor
            KIND_EXTERNAL -> {
                val component = obj.optString("component", "").trim()
                val label = obj.optString("displayName", "").trim().ifEmpty { component }
                if (component.isNotEmpty()) SavedOpenHandler.ExternalApp(component, label) else null
            }
            else -> null
        }
}

private data class HandlerChoiceItem(
    val label: String,
    val handler: SavedOpenHandler,
)

private class HandlerOptionAdapter(
    context: Context,
    private val items: List<HandlerChoiceItem>,
    private val appIcons: AppIconCache,
    initialSelection: Int,
) : ArrayAdapter<HandlerChoiceItem>(context, R.layout.open_with_option_item, items) {
    private val inflater = LayoutInflater.from(context)
    private var selectedIndex = initialSelection

    fun select(index: Int) {
        selectedIndex = index
        notifyDataSetChanged()
    }

    override fun getView(
        position: Int,
        convertView: View?,
        parent: ViewGroup,
    ): View {
        val view = convertView ?: inflater.inflate(R.layout.open_with_option_item, parent, false)
        val item = items[position]
        view.findViewById<RadioButton>(R.id.open_with_option_radio).isChecked = position == selectedIndex
        view.findViewById<TextView>(R.id.open_with_option_label).text = item.label
        val iconView = view.findViewById<ImageView>(R.id.open_with_option_icon)
        val key = iconKeyForSavedHandler(item.handler)
        val bitmap = appIcons.getOrSchedule(key) { notifyDataSetChanged() }
        if (bitmap != null) {
            iconView.setImageBitmap(bitmap)
        } else {
            iconView.setImageResource(android.R.drawable.sym_def_app_icon)
        }
        return view
    }
}

internal class FileOpenCoordinator(
    private val activity: Activity,
    internal val appIcons: AppIconCache,
    private val onOpenTextEditor: (String) -> Unit,
    private val onAssociationsChanged: () -> Unit,
) {
    internal val store = FileOpenPreferencesStore(activity)
    private var dialog: AlertDialog? = null

    fun notifyAssociationsChanged() {
        onAssociationsChanged()
    }

    fun openUnknownFile(
        volumeId: String?,
        relativePath: String,
        fileName: String,
    ) {
        when (val saved = store.getForFile(fileName)) {
            SavedOpenHandler.ZeexTextEditor -> onOpenTextEditor(relativePath)
            is SavedOpenHandler.ExternalApp -> {
                val launched = launchExternal(volumeId, relativePath, fileName, saved.component)
                if (!launched) {
                    Toast.makeText(activity, R.string.external_handler_unavailable, Toast.LENGTH_SHORT).show()
                    showChooser(volumeId, relativePath, fileName)
                }
            }
            null -> showChooser(volumeId, relativePath, fileName)
        }
    }

    fun showChangeDialog(typeKey: String) {
        dismiss()
        val syntheticName = if (typeKey == NO_EXTENSION_TYPE_KEY) "file" else "file$typeKey"
        val external = queryExternalViewHandlers(activity, syntheticName, null)
        val options = buildHandlerOptions(external)
        val current = store.getForKey(typeKey)
        var selected = findSelectedIndex(options, current)
        val adapter = HandlerOptionAdapter(activity, options, appIcons, selected)
        dialog =
            AlertDialog
                .Builder(activity)
                .setTitle(activity.getString(R.string.change_association_title, typeKey))
                .setSingleChoiceItems(adapter, selected) { _, which ->
                    selected = which
                    adapter.select(which)
                }.setPositiveButton(R.string.save_association_action) { _, _ ->
                    val chosen = options.getOrNull(selected)?.handler ?: return@setPositiveButton
                    store.set(typeKey, chosen)
                    onAssociationsChanged()
                }.setNegativeButton(R.string.cancel_action, null)
                .show()
    }

    fun dismiss() {
        dialog?.dismiss()
        dialog = null
    }

    private fun showChooser(
        volumeId: String?,
        relativePath: String,
        fileName: String,
    ) {
        dismiss()
        val uri = ZeExFileProvider.buildUri(activity, volumeId, relativePath)
        val external = queryExternalViewHandlers(activity, fileName, uri)
        val options = buildHandlerOptions(external)
        val typeKey = androidFileTypeKey(fileName)
        var selected = 0
        val adapter = HandlerOptionAdapter(activity, options, appIcons, selected)
        dialog =
            AlertDialog
                .Builder(activity)
                .setTitle(activity.getString(R.string.open_with_title, fileName))
                .setSingleChoiceItems(adapter, selected) { _, which ->
                    selected = which
                    adapter.select(which)
                }.setPositiveButton(R.string.open_with_always) { _, _ ->
                    val chosen = options.getOrNull(selected)?.handler ?: return@setPositiveButton
                    store.set(typeKey, chosen)
                    onAssociationsChanged()
                    dispatchChosen(chosen, volumeId, relativePath, fileName)
                }.setNeutralButton(R.string.open_with_just_once) { _, _ ->
                    val chosen = options.getOrNull(selected)?.handler ?: return@setNeutralButton
                    dispatchChosen(chosen, volumeId, relativePath, fileName)
                }.setNegativeButton(R.string.cancel_action, null)
                .show()
    }

    private fun buildHandlerOptions(external: List<ExternalHandlerOption>): List<HandlerChoiceItem> {
        val options = ArrayList<HandlerChoiceItem>(external.size + 1)
        options.add(
            HandlerChoiceItem(
                label = activity.getString(R.string.zeex_text_editor_name),
                handler = SavedOpenHandler.ZeexTextEditor,
            ),
        )
        for (item in external) {
            options.add(
                HandlerChoiceItem(
                    label = item.displayName,
                    handler = SavedOpenHandler.ExternalApp(item.component, item.displayName),
                ),
            )
        }
        return options
    }

    private fun findSelectedIndex(
        options: List<HandlerChoiceItem>,
        current: SavedOpenHandler?,
    ): Int {
        val index = options.indexOfFirst { it.handler == current }
        return if (index >= 0) index else 0
    }

    private fun dispatchChosen(
        handler: SavedOpenHandler,
        volumeId: String?,
        relativePath: String,
        fileName: String,
    ) {
        when (handler) {
            SavedOpenHandler.ZeexTextEditor -> onOpenTextEditor(relativePath)
            is SavedOpenHandler.ExternalApp -> {
                if (!launchExternal(volumeId, relativePath, fileName, handler.component)) {
                    Toast.makeText(activity, R.string.external_handler_unavailable, Toast.LENGTH_SHORT).show()
                }
            }
        }
    }

    private fun launchExternal(
        volumeId: String?,
        relativePath: String,
        fileName: String,
        componentName: String,
    ): Boolean {
        val localFile = resolveSharedStorageFile(activity, volumeId, relativePath)
        val comp = ComponentName.unflattenFromString(componentName)
        if (localFile == null || comp == null) return false
        val uri = ZeExFileProvider.buildUri(activity, volumeId, relativePath)
        val mime = detectAndroidMimeType(localFile.name.ifEmpty { fileName })
        val intent =
            Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, mime)
                component = comp
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
        val pm = activity.packageManager
        val flags = PackageManager.ResolveInfoFlags.of(PackageManager.MATCH_DEFAULT_ONLY.toLong())
        val resolvable = runCatching { pm.resolveActivity(intent, flags) }.getOrNull() != null
        return resolvable &&
            runCatching {
                activity.grantUriPermission(comp.packageName, uri, Intent.FLAG_GRANT_READ_URI_PERMISSION)
                activity.startActivity(intent)
                true
            }.getOrDefault(false)
    }
}
