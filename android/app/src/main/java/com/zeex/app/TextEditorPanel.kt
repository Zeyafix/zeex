package com.zeex.app

import android.app.Activity
import android.os.Handler
import android.os.Looper
import android.text.Editable
import android.text.TextWatcher
import android.view.KeyEvent
import android.view.View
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

private class ReadOnlyPager(
    private val activity: Activity,
    private val chrome: TextEditorChrome,
    private val setText: (String) -> Unit,
    private val isActive: () -> Boolean,
    private val onWindowRendered: (Boolean) -> Unit,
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

    fun captureHistory(): List<Long> = history.toList()

    fun restoreHistory(items: List<Long>) {
        history.clear()
        history.addAll(items)
    }

    fun loadOffset(
        targetOffset: Long,
        onRendered: () -> Unit = {},
    ) {
        val filePath = path ?: return
        val current = ++generation
        activity.phone.submitRaw(
            request("text_window").put("path", filePath).put("offsetBytes", targetOffset),
        ) { response ->
            if (current != generation || !isActive()) return@submitRaw
            if (response != null && !response.has("error")) {
                render(response.getJSONObject("window"), response.optString("windowLabel", ""))
                onRendered()
            }
        }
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
        val showPager = history.isNotEmpty() || hasMore || currentOffset > 0L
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
        onWindowRendered(showPager)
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
    private val onContentChanged: (Boolean) -> Unit,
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

    val isEditableActive: Boolean
        get() = documentId != null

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
                    onContentChanged(false)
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
        chrome.input.post { chrome.scrollbar.sync() }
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
        closeAfter: Boolean = false,
        forceOverwrite: Boolean = false,
        onSaved: (() -> Unit)? = null,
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
                handleSaveResponse(response, closeAfter, onSaved)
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

    fun flush(after: (Boolean) -> Unit) {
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
        onSaved: (() -> Unit)? = null,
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
                onSaved?.invoke()
                if (closeAfter) onClose(true)
            }
            "text_document_external_conflict" -> {
                val fileName = path?.substringAfterLast('/').orEmpty()
                val actualKind = response.optJSONObject("actualState")?.optString("kind", "")
                dialogs.showExternalConflict(
                    fileName = fileName,
                    deleted = actualKind == "deleted",
                    onOverwrite = { save(closeAfter, forceOverwrite = true, onSaved = onSaved) },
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
            onContentChanged(false)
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

private fun restoreInputViewport(
    input: InertialEditText,
    saved: SavedTextViewport,
) {
    val len = input.text?.length ?: 0
    val start = saved.selectionStart.coerceIn(0, len)
    val end = saved.selectionEnd.coerceIn(start, len)
    input.setSelection(start, end)
    input.post { input.scrollToClamped(saved.scrollY) }
}

internal class TextEditorPanel(
    private val activity: Activity,
    private val onVisibilityChanged: (Boolean, Boolean) -> Unit,
    onTabsRequested: () -> Unit,
    private val onNavigationUpdated: (JSONObject) -> Unit,
    onTabSwipe: (String) -> Unit,
) {
    private val dialogs = TextEditorDialogs(activity)
    private lateinit var editable: EditableDocumentSession
    private lateinit var pager: ReadOnlyPager
    private lateinit var search: TextEditorSearchController
    private val chrome =
        TextEditorChrome(
            activity = activity,
            callbacks =
                TextEditorChromeCallbacks(
                    onBack = { handleBack() },
                    onSearch = { search.toggle() },
                    onTabs = onTabsRequested,
                    onUndo = { editable.undoOrRedo("undo_text_document") },
                    onRedo = { editable.undoOrRedo("redo_text_document") },
                    onSave = { editable.save(closeAfter = false) },
                    onImeInsetsChanged = { if (::search.isInitialized) search.onEditorViewportResized() },
                ),
        )

    private var currentPath: String? = null
    private var generation = 0
    private val main = Handler(Looper.getMainLooper())
    internal val scrollSaver =
        EditorScrollSaver(
            postDelayed = main::postDelayed,
            removeCallbacks = main::removeCallbacks,
            viewport = { currentViewport },
        )
    var tabCount: Int = 1
        set(value) {
            field = value
            chrome.updateTabCount(value)
        }

    val isOpen: Boolean
        get() = chrome.panel.visibility == View.VISIBLE

    val hasUnsavedChanges: Boolean
        get() = isOpen && editable.hasUnsavedChanges

    val retainedState: OpenTextState?
        get() = currentPath?.takeIf { isOpen }?.let(editable::captureState)

    private val currentViewport: SavedTextViewport?
        get() =
            if (!isOpen || chrome.input.visibility != View.VISIBLE) {
                null
            } else {
                SavedTextViewport(
                    selectionStart = chrome.input.selectionStart.coerceAtLeast(0),
                    selectionEnd = chrome.input.selectionEnd.coerceAtLeast(0),
                    scrollY = chrome.input.scrollY.coerceAtLeast(0),
                    readOnlyHistory = pager.captureHistory(),
                    modifiedOnDisk = editable.wasModifiedOnDisk,
                )
            }

    init {
        attachHeaderTabSwipe(chrome.bar, { tabCount > 1 }, onTabSwipe)
        chrome.input.setOnScrollChangeListener { _, _, y, _, oldY ->
            if (y != oldY && chrome.input.isShown) scrollSaver.onScroll()
        }
        editable =
            EditableDocumentSession(
                activity = activity,
                chrome = chrome,
                dialogs = dialogs,
                onReload = { currentPath?.let(::open) },
                onClose = { refresh -> closeImmediately(refresh) },
                onContentChanged = { scrollToActive -> search.refreshForEditorContent(scrollToActive) },
            )
        search =
            TextEditorSearchController(
                activity = activity,
                editorInput = chrome.input,
                isEditableMode = { editable.isEditableActive },
                onToggleVisualChanged = { selected -> chrome.searchSelected = selected },
            )
        pager =
            ReadOnlyPager(
                activity = activity,
                chrome = chrome,
                setText = { text -> editable.setEditorText(text, preserveCursor = false) },
                isActive = { isOpen },
                onWindowRendered = { paginated ->
                    search.windowScoped = paginated
                    search.refreshForEditorContent(scrollToActive = true)
                },
            )
    }

    fun applyStyle(style: RowStyle) {
        chrome.applyStyle(style)
        search.applyStyle(style)
    }

    fun open(
        path: String,
        tabView: TabActiveViewData.TextEditor? = null,
        saved: SavedTextViewport? = null,
        onReady: () -> Unit = {},
    ) {
        scrollSaver.cancel()
        val current = ++generation
        dialogs.dismiss()
        search.reset()
        editable.reset(closeRemote = false)
        pager.reset()
        currentPath = path
        chrome.panel.show(true)
        onVisibilityChanged(true, false)
        chrome.showLoading(path.substringAfterLast('/'))
        val payload =
            if (tabView?.documentId != null) {
                request("get_text").put("documentId", tabView.documentId)
            } else {
                request("open_text").put("path", path)
            }
        activity.phone.submitRaw(payload) { response ->
            if (current != generation || !isOpen) return@submitRaw
            response?.optJSONObject("navigation")?.let(onNavigationUpdated)
            applyOpenResponse(path, response, saved = saved, targetOffset = tabView?.windowOffsetBytes ?: 0L)
            onReady()
        }
    }

    fun flushForTabAction(onDone: () -> Unit) {
        if (!isOpen) {
            onDone()
            return
        }
        editable.flush { onDone() }
    }

    fun detachForTabSwitch(onDone: (SavedTextViewport?) -> Unit) {
        if (!isOpen) {
            onDone(null)
            return
        }
        editable.flush {
            val saved = currentViewport
            release(closeNativeDocument = false, hideKeyboard = true)
            onDone(saved)
        }
    }

    fun promptCloseDirtyTab(
        fileName: String,
        onComplete: () -> Unit,
    ) {
        dialogs.confirmUnsaved(
            fileName = fileName,
            onSave = {
                editable.save(closeAfter = false) {
                    release(closeNativeDocument = false, hideKeyboard = true)
                    onComplete()
                }
            },
            onDiscard = {
                release(closeNativeDocument = false, hideKeyboard = true)
                onComplete()
            },
        )
    }

    fun restore(state: OpenTextState) {
        scrollSaver.cancel()
        ++generation
        dialogs.dismiss()
        search.reset()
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

    fun handleKeyEvent(event: KeyEvent): Boolean {
        if (!isOpen || event.action != KeyEvent.ACTION_DOWN || chrome.input.visibility != View.VISIBLE) {
            return false
        }
        return when {
            event.keyCode == KeyEvent.KEYCODE_F && event.isCtrlPressed && !event.isAltPressed -> {
                search.open()
                true
            }
            event.keyCode == KeyEvent.KEYCODE_F3 && search.isOpen -> {
                search.step(forward = !event.isShiftPressed)
                true
            }
            event.keyCode == KeyEvent.KEYCODE_ESCAPE && search.isOpen -> {
                search.close(restoreEditorFocus = true)
                true
            }
            else -> false
        }
    }

    fun handleBack(): Boolean =
        when {
            !isOpen -> false
            search.close(restoreEditorFocus = true) -> true
            else -> {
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
                true
            }
        }

    fun release(
        closeNativeDocument: Boolean,
        hideKeyboard: Boolean = false,
    ) {
        if (hideKeyboard) chrome.hideKeyboard()
        scrollSaver.cancel()
        search.reset()
        chrome.input.abortFling()
        chrome.panel.show(false)
        generation++
        dialogs.dismiss()
        editable.reset(closeRemote = closeNativeDocument)
        pager.reset()
        currentPath = null
    }

    private fun applyOpenResponse(
        path: String,
        response: JSONObject?,
        saved: SavedTextViewport?,
        targetOffset: Long,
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
                if (saved != null) restoreInputViewport(chrome.input, saved)
                val conflict = response.optJSONObject("externalConflict")
                if (conflict != null) {
                    dialogs.showExternalConflict(
                        fileName = fileName,
                        deleted = conflict.optBoolean("deleted", false),
                        onOverwrite = { editable.save(closeAfter = false, forceOverwrite = true) },
                        onReload = { open(path) },
                    )
                }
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
                if (saved != null && saved.readOnlyHistory.isNotEmpty()) {
                    pager.restoreHistory(saved.readOnlyHistory)
                }
                if (targetOffset > 0L) {
                    pager.loadOffset(targetOffset) {
                        if (saved != null) restoreInputViewport(chrome.input, saved)
                    }
                } else if (saved != null) {
                    restoreInputViewport(chrome.input, saved)
                }
            }
            else -> chrome.showError(fileName, activity.getString(R.string.action_failed))
        }
    }

    private fun closeImmediately(refreshFolder: Boolean): Boolean {
        release(closeNativeDocument = true, hideKeyboard = true)
        val returnReq = request("navigate").put("action", JSONObject().put("type", "return_to_folder")).put("first", 0)
        activity.phone.submitRaw(returnReq) { response ->
            response?.optJSONObject("navigation")?.let(onNavigationUpdated)
            onVisibilityChanged(false, refreshFolder)
        }
        return true
    }
}
