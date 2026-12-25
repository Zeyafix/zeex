package com.zeex.app

import android.app.Activity
import android.app.AlertDialog
import android.os.Handler
import android.os.Looper
import android.text.Editable
import android.text.InputType
import android.text.TextWatcher
import android.view.View
import android.view.WindowInsets
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import org.json.JSONObject

internal data class OpenTextState(
    val path: String,
    val documentId: String?,
    val content: String,
    val dirty: Boolean,
    val canUndo: Boolean,
    val canRedo: Boolean,
    val subtitle: String,
)

private class TextEditorDialogs(
    private val activity: Activity,
) {
    private var active: AlertDialog? = null

    fun dismiss() {
        active?.dismiss()
        active = null
    }

    fun confirmUnsaved(
        fileName: String,
        onSave: () -> Unit,
        onDiscard: () -> Unit,
    ) {
        dismiss()
        active =
            AlertDialog
                .Builder(activity)
                .setTitle(R.string.unsaved_changes_title)
                .setMessage(activity.getString(R.string.unsaved_changes_body, fileName))
                .setPositiveButton(R.string.save_file_action) { _, _ -> onSave() }
                .setNeutralButton(R.string.discard_action) { _, _ -> onDiscard() }
                .setNegativeButton(R.string.cancel_action, null)
                .show()
    }

    fun showExternalConflict(
        fileName: String,
        deleted: Boolean,
        onOverwrite: () -> Unit,
        onReload: () -> Unit,
    ) {
        dismiss()
        val messageRes =
            if (deleted) R.string.external_conflict_deleted else R.string.external_conflict_modified
        val builder =
            AlertDialog
                .Builder(activity)
                .setTitle(R.string.external_conflict_title)
                .setMessage(activity.getString(messageRes, fileName))
                .setPositiveButton(R.string.overwrite_file_action) { _, _ -> onOverwrite() }
                .setNegativeButton(R.string.cancel_action, null)
        if (!deleted) {
            builder.setNeutralButton(R.string.reload_file_action) { _, _ -> onReload() }
        }
        active = builder.show()
    }
}

private data class ReadOnlyDisplay(
    val fileName: String,
    val metaSubtitle: String,
    val banner: String,
    val rangeLabel: String,
    val hasPrev: Boolean,
    val hasNext: Boolean,
)

private class TextEditorChrome(
    private val activity: Activity,
    private val onBack: () -> Unit,
    private val onUndo: () -> Unit,
    private val onRedo: () -> Unit,
    private val onSave: () -> Unit,
) {
    val panel: View = activity.findViewById(R.id.text_editor_panel)
    val title: TextView = activity.findViewById(R.id.editor_title)
    val dirty: TextView = activity.findViewById(R.id.editor_dirty)
    val subtitle: TextView = activity.findViewById(R.id.editor_subtitle)
    val readonlyBanner: TextView = activity.findViewById(R.id.editor_readonly_banner)
    val input: EditText = activity.findViewById(R.id.editor_input)
    val errorContainer: View = activity.findViewById(R.id.editor_error_container)
    val errorTitle: TextView = activity.findViewById(R.id.editor_error_title)
    val errorMessage: TextView = activity.findViewById(R.id.editor_error_message)
    val pagerDivider: View = activity.findViewById(R.id.editor_pager_divider)
    val pager: View = activity.findViewById(R.id.editor_pager)
    val prevWindow: Button = activity.findViewById(R.id.editor_prev_window)
    val nextWindow: Button = activity.findViewById(R.id.editor_next_window)
    val windowLabel: TextView = activity.findViewById(R.id.editor_window_label)

    private val backSlot: FrameLayout = activity.findViewById(R.id.editor_back_slot)
    private val actions: LinearLayout = activity.findViewById(R.id.editor_actions)
    private var undoButton: ActionIconButton? = null
    private var redoButton: ActionIconButton? = null
    private var saveButton: ActionIconButton? = null

    init {
        activity.findViewById<Button>(R.id.editor_error_back).setOnClickListener { onBack() }
        panel.setOnApplyWindowInsetsListener { view, insets ->
            val imeBottom = insets.getInsets(WindowInsets.Type.ime()).bottom
            val navBottom = insets.getInsets(WindowInsets.Type.systemBars()).bottom
            val bottom = (imeBottom - navBottom).coerceAtLeast(0)
            if (view.paddingBottom != bottom) {
                view.setPadding(view.paddingLeft, view.paddingTop, view.paddingRight, bottom)
            }
            insets
        }
    }

    fun applyStyle(style: RowStyle) {
        backSlot.removeAllViews()
        backSlot.addView(
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["arrow_left"].orEmpty(),
                tintColor = style.ink,
                label = activity.getString(R.string.back_to_folder),
                onPress = onBack,
            ),
        )
        actions.removeAllViews()
        val undo =
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["undo"].orEmpty(),
                tintColor = style.action,
                label = activity.getString(R.string.undo_text_action),
                onPress = onUndo,
            )
        val redo =
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["redo"].orEmpty(),
                tintColor = style.action,
                label = activity.getString(R.string.redo_text_action),
                onPress = onRedo,
            )
        val save =
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["save"].orEmpty(),
                tintColor = style.action,
                label = activity.getString(R.string.save_file_action),
                onPress = onSave,
            )
        undoButton = undo
        redoButton = redo
        saveButton = save
        actions.addView(undo)
        actions.addView(redo)
        actions.addView(save)
    }

    fun showEditable(
        fileName: String,
        metaSubtitle: String,
        isDirty: Boolean,
        canUndo: Boolean,
        canRedo: Boolean,
    ) {
        title.text = fileName
        subtitle.text = metaSubtitle
        dirty.show(isDirty)
        actions.show(true)
        readonlyBanner.show(false)
        pagerDivider.show(false)
        pager.show(false)
        errorContainer.show(false)
        input.show(true)
        input.isFocusable = true
        input.isFocusableInTouchMode = true
        input.isCursorVisible = true
        input.inputType = EDITABLE_INPUT_TYPE
        input.setTextIsSelectable(true)
        updateActionState(isDirty, canUndo, canRedo)
    }

    fun updateActionState(
        isDirty: Boolean,
        canUndo: Boolean,
        canRedo: Boolean,
    ) {
        dirty.show(isDirty)
        undoButton?.setActionEnabled(canUndo)
        redoButton?.setActionEnabled(canRedo)
        saveButton?.setActionEnabled(isDirty)
    }

    fun showReadOnly(display: ReadOnlyDisplay) {
        title.text = display.fileName
        subtitle.text = display.metaSubtitle
        dirty.show(false)
        actions.show(false)
        readonlyBanner.text = display.banner
        readonlyBanner.show(true)
        errorContainer.show(false)
        input.show(true)
        input.isFocusable = false
        input.isFocusableInTouchMode = false
        input.isCursorVisible = false
        input.inputType = READ_ONLY_INPUT_TYPE
        input.setTextIsSelectable(true)
        val showPager = display.hasPrev || display.hasNext
        pagerDivider.show(showPager)
        pager.show(showPager)
        windowLabel.text = display.rangeLabel
        prevWindow.isEnabled = display.hasPrev
        prevWindow.alpha = if (display.hasPrev) 1f else DISABLED_ALPHA
        nextWindow.isEnabled = display.hasNext
        nextWindow.alpha = if (display.hasNext) 1f else DISABLED_ALPHA
    }

    fun showError(
        fileName: String,
        detail: String,
    ) {
        title.text = fileName
        subtitle.text = ""
        dirty.show(false)
        actions.show(false)
        readonlyBanner.show(false)
        pagerDivider.show(false)
        pager.show(false)
        input.show(false)
        errorTitle.text = activity.getString(R.string.cannot_open_text, fileName)
        errorMessage.text = detail
        errorContainer.show(true)
    }

    fun showLoading(fileName: String) {
        title.text = fileName
        subtitle.text = ""
        dirty.show(false)
        actions.show(false)
        readonlyBanner.show(false)
        pagerDivider.show(false)
        pager.show(false)
        input.show(false)
        errorContainer.show(false)
    }

    fun hideKeyboard() {
        val imm = activity.getSystemService(InputMethodManager::class.java)
        imm?.hideSoftInputFromWindow(input.windowToken, 0)
    }

    private companion object {
        const val DISABLED_ALPHA = 0.35f
        const val EDITABLE_INPUT_TYPE =
            InputType.TYPE_CLASS_TEXT or
                InputType.TYPE_TEXT_FLAG_MULTI_LINE or
                InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
        const val READ_ONLY_INPUT_TYPE =
            InputType.TYPE_CLASS_TEXT or
                InputType.TYPE_TEXT_FLAG_MULTI_LINE or
                InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
    }
}

private class ReadOnlyPager(
    private val activity: Activity,
    private val chrome: TextEditorChrome,
    private val setText: (String) -> Unit,
    private val isActive: () -> Boolean,
) {
    private var path: String? = null
    private var subtitle = ""
    private var banner = ""
    private val history = ArrayDeque<Long>()
    private var currentOffset = 0L
    private var nextOffset = 0L
    private var hasMore = false
    private var generation = 0

    init {
        chrome.prevWindow.setOnClickListener { loadPrevious() }
        chrome.nextWindow.setOnClickListener { loadNext() }
    }

    fun reset() {
        generation++
        path = null
        subtitle = ""
        banner = ""
        history.clear()
        currentOffset = 0L
        nextOffset = 0L
        hasMore = false
    }

    fun bind(
        filePath: String,
        metaSubtitle: String,
        bannerText: String,
        window: JSONObject,
        rangeLabel: String,
    ) {
        reset()
        path = filePath
        subtitle = metaSubtitle
        banner = bannerText
        render(window, rangeLabel)
    }

    private fun render(
        window: JSONObject,
        rangeLabel: String,
    ) {
        val fileName = path?.substringAfterLast('/').orEmpty()
        setText(window.getString("content"))
        currentOffset = window.getLong("byteOffset")
        nextOffset = window.getLong("nextByteOffset")
        hasMore = window.getBoolean("hasMore")
        chrome.showReadOnly(
            ReadOnlyDisplay(
                fileName = fileName,
                metaSubtitle = subtitle,
                banner = banner,
                rangeLabel = rangeLabel,
                hasPrev = history.isNotEmpty(),
                hasNext = hasMore,
            ),
        )
    }

    private fun loadNext() {
        val filePath = path ?: return
        if (!hasMore) return
        val previous = currentOffset
        val target = nextOffset
        val current = ++generation
        activity.phone.submitRaw(
            request("text_window").put("path", filePath).put("offsetBytes", target),
        ) { response ->
            if (current != generation || !isActive()) return@submitRaw
            if (response == null || response.has("error")) {
                Toast.makeText(activity, R.string.action_failed, Toast.LENGTH_SHORT).show()
            } else {
                history.addLast(previous)
                render(response.getJSONObject("window"), response.optString("windowLabel", ""))
            }
        }
    }

    private fun loadPrevious() {
        val filePath = path ?: return
        val target = history.removeLastOrNull() ?: return
        val current = ++generation
        activity.phone.submitRaw(
            request("text_window").put("path", filePath).put("offsetBytes", target),
        ) { response ->
            if (current != generation || !isActive()) return@submitRaw
            if (response == null || response.has("error")) {
                history.addLast(target)
                Toast.makeText(activity, R.string.action_failed, Toast.LENGTH_SHORT).show()
            } else {
                render(response.getJSONObject("window"), response.optString("windowLabel", ""))
            }
        }
    }
}

private class EditableDocumentSession(
    private val activity: Activity,
    private val chrome: TextEditorChrome,
    private val dialogs: TextEditorDialogs,
    private val onReload: () -> Unit,
    private val onClose: (Boolean) -> Unit,
) {
    private val main = Handler(Looper.getMainLooper())
    private var path: String? = null
    private var documentId: String? = null
    private var subtitle = ""
    private var coreDirty = false
    private var canUndo = false
    private var canRedo = false
    private var pendingSync = false
    private var suppressWatch = false
    private var modifiedOnDisk = false
    private var generation = 0
    private val syncRunnable = Runnable { flush {} }

    val hasUnsavedChanges: Boolean
        get() = documentId != null && (coreDirty || pendingSync)

    val wasModifiedOnDisk: Boolean
        get() = modifiedOnDisk

    init {
        chrome.input.addTextChangedListener(
            object : TextWatcher {
                override fun beforeTextChanged(
                    s: CharSequence?,
                    start: Int,
                    count: Int,
                    after: Int,
                ) = Unit

                override fun onTextChanged(
                    s: CharSequence?,
                    start: Int,
                    before: Int,
                    count: Int,
                ) = Unit

                override fun afterTextChanged(s: Editable?) {
                    if (suppressWatch || documentId == null) return
                    pendingSync = true
                    chrome.updateActionState(isDirty = true, canUndo = true, canRedo = false)
                    main.removeCallbacks(syncRunnable)
                    main.postDelayed(syncRunnable, EDIT_DEBOUNCE_MS)
                }
            },
        )
    }

    fun bind(
        filePath: String,
        id: String,
        metaSubtitle: String,
        snapshot: JSONObject,
    ) {
        reset(closeRemote = false)
        path = filePath
        documentId = id
        subtitle = metaSubtitle
        applySnapshot(snapshot, updateText = true)
        chrome.showEditable(
            fileName = filePath.substringAfterLast('/'),
            metaSubtitle = subtitle,
            isDirty = coreDirty,
            canUndo = canUndo,
            canRedo = canRedo,
        )
    }

    fun restore(state: OpenTextState) {
        reset(closeRemote = false)
        path = state.path
        documentId = state.documentId
        subtitle = state.subtitle
        coreDirty = state.dirty
        canUndo = state.canUndo
        canRedo = state.canRedo
        setEditorText(state.content, preserveCursor = false)
        chrome.showEditable(
            fileName = state.path.substringAfterLast('/'),
            metaSubtitle = state.subtitle,
            isDirty = state.dirty,
            canUndo = state.canUndo,
            canRedo = state.canRedo,
        )
    }

    fun captureState(openPath: String): OpenTextState =
        OpenTextState(
            path = openPath,
            documentId = documentId,
            content =
                chrome.input.text
                    ?.toString()
                    .orEmpty(),
            dirty = coreDirty || pendingSync,
            canUndo = canUndo || pendingSync,
            canRedo = canRedo && !pendingSync,
            subtitle = subtitle,
        )

    fun setEditorText(
        content: String,
        preserveCursor: Boolean,
    ) {
        suppressWatch = true
        val prevCursor = chrome.input.selectionStart.coerceAtLeast(0)
        chrome.input.setText(content)
        val cursor = if (preserveCursor) prevCursor.coerceAtMost(content.length) else 0
        chrome.input.setSelection(cursor)
        suppressWatch = false
    }

    fun undoOrRedo(commandType: String) {
        val id = documentId ?: return
        flush { ok ->
            if (!ok) return@flush
            val current = generation
            activity.phone.submitRaw(command(commandType) { put("documentId", id) }) { response ->
                if (current != generation || chrome.panel.visibility != View.VISIBLE) return@submitRaw
                if (response != null && !response.has("error")) {
                    applySnapshot(response.getJSONObject("snapshot"), updateText = true)
                }
            }
        }
    }

    fun save(
        closeAfter: Boolean,
        forceOverwrite: Boolean = false,
    ) {
        val id = documentId ?: return
        flush { ok ->
            if (!ok) return@flush
            val mode = if (forceOverwrite) "force_overwrite" else "strict_revision"
            val payload =
                command("save_text_document") {
                    put("documentId", id)
                    put("mode", mode)
                }
            val current = generation
            activity.phone.submitRaw(payload) { response ->
                if (current != generation || chrome.panel.visibility != View.VISIBLE) return@submitRaw
                handleSaveResponse(response, closeAfter)
            }
        }
    }

    fun reset(closeRemote: Boolean) {
        generation++
        main.removeCallbacks(syncRunnable)
        val id = documentId
        path = null
        documentId = null
        subtitle = ""
        coreDirty = false
        canUndo = false
        canRedo = false
        pendingSync = false
        modifiedOnDisk = false
        if (closeRemote && id != null) {
            activity.phone.submitRaw(command("close_text_document") { put("documentId", id) })
        }
    }

    private fun flush(after: (Boolean) -> Unit) {
        main.removeCallbacks(syncRunnable)
        val id = documentId
        if (!pendingSync || id == null) {
            after(true)
            return
        }
        val text =
            chrome.input.text
                ?.toString()
                .orEmpty()
        pendingSync = false
        val current = generation
        val payload =
            command("update_text_document") {
                put("documentId", id)
                put("content", text)
            }
        activity.phone.submitRaw(payload) { response ->
            if (current != generation || chrome.panel.visibility != View.VISIBLE) return@submitRaw
            if (response == null || response.has("error")) {
                pendingSync = true
                val msg = response?.optString("message", "").orEmpty()
                Toast
                    .makeText(
                        activity,
                        msg.ifEmpty { activity.getString(R.string.action_failed) },
                        Toast.LENGTH_LONG,
                    ).show()
                after(false)
            } else {
                applySnapshot(response.getJSONObject("snapshot"), updateText = false)
                after(true)
            }
        }
    }

    private fun handleSaveResponse(
        response: JSONObject?,
        closeAfter: Boolean,
    ) {
        if (response == null || response.has("error")) {
            val msg = response?.optString("message", "").orEmpty()
            Toast
                .makeText(
                    activity,
                    msg.ifEmpty { activity.getString(R.string.action_failed) },
                    Toast.LENGTH_LONG,
                ).show()
            return
        }
        when (response.optString("type")) {
            "text_document_saved" -> {
                modifiedOnDisk = true
                applySnapshot(response.getJSONObject("snapshot"), updateText = false)
                Toast.makeText(activity, R.string.file_saved, Toast.LENGTH_SHORT).show()
                if (closeAfter) onClose(true)
            }
            "text_document_external_conflict" -> {
                val fileName = path?.substringAfterLast('/').orEmpty()
                val actualKind = response.optJSONObject("actualState")?.optString("kind", "")
                dialogs.showExternalConflict(
                    fileName = fileName,
                    deleted = actualKind == "deleted",
                    onOverwrite = { save(closeAfter, forceOverwrite = true) },
                    onReload = {
                        reset(closeRemote = true)
                        onReload()
                    },
                )
            }
        }
    }

    private fun applySnapshot(
        snapshot: JSONObject,
        updateText: Boolean,
    ) {
        coreDirty = snapshot.getBoolean("isDirty")
        canUndo = snapshot.getBoolean("canUndo")
        canRedo = snapshot.getBoolean("canRedo")
        if (updateText) {
            setEditorText(snapshot.getString("content"), preserveCursor = true)
        }
        chrome.updateActionState(
            isDirty = coreDirty || pendingSync,
            canUndo = canUndo || pendingSync,
            canRedo = canRedo && !pendingSync,
        )
    }

    private companion object {
        const val EDIT_DEBOUNCE_MS = 350L
    }
}

internal class TextEditorPanel(
    private val activity: Activity,
    private val onVisibilityChanged: (Boolean, Boolean) -> Unit,
) {
    private val dialogs = TextEditorDialogs(activity)
    private lateinit var editable: EditableDocumentSession
    private lateinit var pager: ReadOnlyPager
    private val chrome =
        TextEditorChrome(
            activity = activity,
            onBack = { handleBack() },
            onUndo = { editable.undoOrRedo("undo_text_document") },
            onRedo = { editable.undoOrRedo("redo_text_document") },
            onSave = { editable.save(closeAfter = false) },
        )

    private var currentPath: String? = null
    private var generation = 0

    val isOpen: Boolean
        get() = chrome.panel.visibility == View.VISIBLE

    init {
        editable =
            EditableDocumentSession(
                activity = activity,
                chrome = chrome,
                dialogs = dialogs,
                onReload = { currentPath?.let(::open) },
                onClose = { refresh -> closeImmediately(refresh) },
            )
        pager =
            ReadOnlyPager(
                activity = activity,
                chrome = chrome,
                setText = { text -> editable.setEditorText(text, preserveCursor = false) },
                isActive = { isOpen },
            )
    }

    fun applyStyle(style: RowStyle) = chrome.applyStyle(style)

    fun open(path: String) {
        val current = ++generation
        dialogs.dismiss()
        editable.reset(closeRemote = true)
        pager.reset()
        currentPath = path
        chrome.panel.show(true)
        onVisibilityChanged(true, false)
        chrome.showLoading(path.substringAfterLast('/'))
        activity.phone.submitRaw(request("open_text").put("path", path)) { response ->
            if (current != generation || !isOpen) return@submitRaw
            applyOpenResponse(path, response)
        }
    }

    fun restore(state: OpenTextState) {
        ++generation
        dialogs.dismiss()
        pager.reset()
        currentPath = state.path
        chrome.panel.show(true)
        onVisibilityChanged(true, false)
        if (state.documentId != null) {
            editable.restore(state)
        } else {
            open(state.path)
        }
    }

    fun captureState(): OpenTextState? {
        val path = currentPath
        return if (isOpen && path != null) editable.captureState(path) else null
    }

    fun handleBack(): Boolean {
        if (!isOpen) return false
        val path = currentPath
        if (path != null && editable.hasUnsavedChanges) {
            dialogs.confirmUnsaved(
                fileName = path.substringAfterLast('/'),
                onSave = { editable.save(closeAfter = true) },
                onDiscard = { closeImmediately(editable.wasModifiedOnDisk) },
            )
        } else {
            closeImmediately(editable.wasModifiedOnDisk)
        }
        return true
    }

    fun release(closeNativeDocument: Boolean) {
        generation++
        dialogs.dismiss()
        editable.reset(closeRemote = closeNativeDocument)
        pager.reset()
        currentPath = null
    }

    private fun applyOpenResponse(
        path: String,
        response: JSONObject?,
    ) {
        val fileName = path.substringAfterLast('/')
        if (response == null || response.has("error")) {
            val raw = response?.optString("message", "").orEmpty()
            val detail = raw.ifEmpty { activity.getString(R.string.action_failed) }
            chrome.showError(fileName, detail)
            return
        }
        when (response.optString("mode")) {
            "editable" -> {
                val meta = response.getJSONObject("meta")
                editable.bind(
                    filePath = path,
                    id = response.getString("documentId"),
                    metaSubtitle = meta.getString("subtitle"),
                    snapshot = response.getJSONObject("snapshot"),
                )
            }
            "read_only_too_large", "read_only_protected" -> {
                val meta = response.getJSONObject("meta")
                pager.bind(
                    filePath = path,
                    metaSubtitle = meta.getString("subtitle"),
                    bannerText = meta.optString("readOnlyBanner", ""),
                    window = response.getJSONObject("window"),
                    rangeLabel = meta.optString("windowLabel", ""),
                )
            }
            else -> chrome.showError(fileName, activity.getString(R.string.action_failed))
        }
    }

    private fun closeImmediately(refreshFolder: Boolean): Boolean {
        chrome.hideKeyboard()
        generation++
        dialogs.dismiss()
        editable.reset(closeRemote = true)
        pager.reset()
        currentPath = null
        chrome.panel.show(false)
        onVisibilityChanged(false, refreshFolder)
        return true
    }
}
