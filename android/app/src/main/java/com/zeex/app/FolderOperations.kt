package com.zeex.app

import android.app.Activity
import android.app.AlertDialog
import android.os.Handler
import android.os.Looper
import android.text.InputType
import android.view.LayoutInflater
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.WindowManager
import android.view.inputmethod.InputMethodManager
import android.widget.BaseAdapter
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ListView
import android.widget.TextView
import android.widget.Toast
import org.json.JSONArray
import org.json.JSONObject

private data class TrashItemRow(
    val id: String,
    val name: String,
    val subtitle: String,
) {
    companion object {
        fun from(data: JSONObject): TrashItemRow =
            TrashItemRow(
                id = data.getString("id"),
                name = data.getString("name"),
                subtitle = data.getString("subtitle"),
            )
    }
}

private class TrashAdapter(
    private val onRestore: (TrashItemRow) -> Unit,
    private val onDelete: (TrashItemRow) -> Unit,
) : BaseAdapter() {
    private var items: List<TrashItemRow> = emptyList()

    fun update(next: List<TrashItemRow>) {
        items = next
        notifyDataSetChanged()
    }

    override fun getCount(): Int = items.size

    override fun getItem(position: Int): TrashItemRow = items[position]

    override fun getItemId(position: Int): Long = position.toLong()

    override fun getView(
        position: Int,
        convertView: View?,
        parent: ViewGroup,
    ): View {
        val context = parent.context
        val view = convertView ?: LayoutInflater.from(context).inflate(R.layout.trash_item, parent, false)
        val item = getItem(position)
        view.findViewById<TextView>(R.id.trash_item_name).text = item.name
        view.findViewById<TextView>(R.id.trash_item_subtitle).text = item.subtitle
        view.findViewById<Button>(R.id.trash_item_restore).apply {
            contentDescription = context.getString(R.string.restore_item, item.name)
            setOnClickListener { onRestore(item) }
        }
        view.findViewById<Button>(R.id.trash_item_delete).apply {
            contentDescription = context.getString(R.string.delete_permanently_item, item.name)
            setOnClickListener { onDelete(item) }
        }
        return view
    }
}

private fun showCommandError(
    activity: Activity,
    response: JSONObject?,
): Boolean {
    val message =
        when {
            response == null -> activity.getString(R.string.action_failed)
            !response.has("error") -> null
            else ->
                when (response.optJSONObject("error")?.optString("code", "")) {
                    "already_exists" -> activity.getString(R.string.already_exists)
                    "invalid_path" -> activity.getString(R.string.invalid_name)
                    "read_only_path" ->
                        response
                            .optString("message", "")
                            .ifEmpty { activity.getString(R.string.read_only_action_blocked) }
                    else ->
                        response
                            .optString("message", "")
                            .ifEmpty { activity.getString(R.string.action_failed) }
                }
        }
    if (message != null) {
        Toast.makeText(activity, message, Toast.LENGTH_SHORT).show()
    }
    return message != null
}

private fun joinChildPath(
    parentDir: String,
    name: String,
): String = if (parentDir.isEmpty()) name else "$parentDir/$name"

private fun extractOverwrittenTrashIds(entries: JSONArray?): List<String> {
    if (entries == null) return emptyList()
    val ids = ArrayList<String>()
    for (i in 0 until entries.length()) {
        val entry = entries.getJSONObject(i)
        if (!entry.isNull("overwrittenTrashItemId")) {
            val id = entry.optString("overwrittenTrashItemId", "")
            if (id.isNotEmpty()) ids.add(id)
        }
    }
    return ids
}

private data class NamePromptSpec(
    val titleRes: Int,
    val hintRes: Int,
    val initial: String,
    val selection: Pair<Int, Int>,
    val confirmRes: Int,
)

private class OperationDialogs(
    private val activity: Activity,
) {
    private var active: AlertDialog? = null

    fun dismiss() {
        active?.dismiss()
        active = null
    }

    fun showNamePrompt(
        spec: NamePromptSpec,
        onConfirm: (String) -> Unit,
    ) {
        dismiss()
        val pad = activity.resources.getDimensionPixelSize(R.dimen.gutter)
        val start = spec.selection.first.coerceIn(0, spec.initial.length)
        val end = spec.selection.second.coerceIn(start, spec.initial.length)
        val input =
            EditText(activity).apply {
                inputType = InputType.TYPE_CLASS_TEXT
                setHint(spec.hintRes)
                setText(spec.initial)
                setSelection(start, end)
                isSingleLine = true
                isFocusable = true
                isFocusableInTouchMode = true
            }
        val wrapper =
            LinearLayout(activity).apply {
                orientation = LinearLayout.VERTICAL
                setPadding(pad, pad / 2, pad, 0)
                addView(input)
            }
        val dialog =
            AlertDialog
                .Builder(activity)
                .setTitle(spec.titleRes)
                .setView(wrapper)
                .setPositiveButton(spec.confirmRes) { _, _ ->
                    val name = input.text.toString().trim()
                    if (name.isEmpty() || name.contains('/') || name.contains('\\')) {
                        Toast.makeText(activity, R.string.invalid_name, Toast.LENGTH_SHORT).show()
                    } else {
                        onConfirm(name)
                    }
                }.setNegativeButton(R.string.cancel_action, null)
                .create()
        dialog.window?.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_VISIBLE)
        dialog.setOnShowListener {
            input.requestFocus()
            input.setSelection(start, end)
            input.post {
                if (!dialog.isShowing || !input.isAttachedToWindow) return@post
                input.requestFocus()
                input.setSelection(start, end)
                input.windowInsetsController?.show(WindowInsets.Type.ime())
                activity
                    .getSystemService(InputMethodManager::class.java)
                    ?.showSoftInput(input, 0)
            }
        }
        active = dialog
        dialog.show()
    }

    fun showConfirm(
        titleRes: Int,
        message: String,
        confirmRes: Int,
        onConfirm: () -> Unit,
    ) {
        dismiss()
        active =
            AlertDialog
                .Builder(activity)
                .setTitle(titleRes)
                .setMessage(message)
                .setPositiveButton(confirmRes) { _, _ -> onConfirm() }
                .setNegativeButton(R.string.cancel_action, null)
                .show()
    }

    fun showConflict(
        event: JSONObject,
        onResolve: (String, String, Boolean) -> Unit,
        onCancel: (String) -> Unit,
    ) {
        dismiss()
        val conflictId = event.getString("conflictId")
        val prompt = event.getJSONObject("prompt")
        val destName = prompt.getString("destinationRelativePath").substringAfterLast('/')
        val suggested = prompt.getString("suggestedRenameRelativePath").substringAfterLast('/')
        val pad = activity.resources.getDimensionPixelSize(R.dimen.gutter)
        val body =
            TextView(activity).apply {
                text = activity.getString(R.string.conflict_body, destName, suggested)
                setTextColor(activity.getColor(R.color.ink))
            }
        val applyAll =
            CheckBox(activity).apply {
                setText(R.string.apply_to_all)
                setTextColor(activity.getColor(R.color.ink))
                minHeight = activity.resources.getDimensionPixelSize(R.dimen.target)
            }
        val root =
            LinearLayout(activity).apply {
                orientation = LinearLayout.VERTICAL
                setPadding(pad, pad, pad, pad / 2)
                addView(body)
                addView(applyAll)
            }
        var decided = false
        val choose: (String) -> Unit = { policy ->
            decided = true
            onResolve(conflictId, policy, applyAll.isChecked)
        }
        val dialog =
            AlertDialog
                .Builder(activity)
                .setTitle(R.string.name_conflict_title)
                .setView(root)
                .setPositiveButton(R.string.overwrite_action) { _, _ -> choose("overwrite") }
                .setNeutralButton(R.string.rename_conflict_action) { _, _ -> choose("rename") }
                .setNegativeButton(R.string.skip_action) { _, _ -> choose("skip") }
                .setOnDismissListener { if (!decided) onCancel(conflictId) }
                .create()
        active = dialog
        dialog.show()
    }
}

internal enum class TrashPanelViewMode {
    EMPTYING,
    EMPTY,
    ITEMS,
}

internal data class TrashPanelRenderState(
    val mode: TrashPanelViewMode,
    val emptyButtonEnabled: Boolean,
    val rowsVisible: Boolean,
    val emptyingVisible: Boolean,
    val emptyViewVisible: Boolean,
)

internal class TrashPanelState {
    var isEmptying: Boolean = false
        private set
    var itemCount: Int = 0
        private set
    var listGeneration: Long = 0L
        private set

    fun beginRefresh(): Long? = if (isEmptying) null else ++listGeneration

    fun applyListResult(
        generation: Long,
        count: Int,
    ): Boolean {
        val accepted = !isEmptying && generation == listGeneration
        if (accepted) {
            itemCount = count.coerceAtLeast(0)
        }
        return accepted
    }

    fun beginEmpty(): Boolean {
        val allowed = !isEmptying && itemCount > 0
        if (allowed) {
            isEmptying = true
            listGeneration++
        }
        return allowed
    }

    fun finishEmpty(succeeded: Boolean) {
        isEmptying = false
        if (succeeded) {
            itemCount = 0
        }
    }

    fun renderState(): TrashPanelRenderState =
        when {
            isEmptying ->
                TrashPanelRenderState(
                    mode = TrashPanelViewMode.EMPTYING,
                    emptyButtonEnabled = false,
                    rowsVisible = false,
                    emptyingVisible = true,
                    emptyViewVisible = false,
                )
            itemCount == 0 ->
                TrashPanelRenderState(
                    mode = TrashPanelViewMode.EMPTY,
                    emptyButtonEnabled = false,
                    rowsVisible = false,
                    emptyingVisible = false,
                    emptyViewVisible = true,
                )
            else ->
                TrashPanelRenderState(
                    mode = TrashPanelViewMode.ITEMS,
                    emptyButtonEnabled = true,
                    rowsVisible = true,
                    emptyingVisible = false,
                    emptyViewVisible = false,
                )
        }
}

private class TrashPanel(
    private val activity: Activity,
    private val dialogs: OperationDialogs,
    private val onTransfer: (JSONObject, Boolean) -> Unit,
    private val onClearUndo: () -> Unit,
    private val onOpenStateChanged: (Boolean) -> Unit,
) {
    private val folderContent = activity.findViewById<View>(R.id.folder_content)
    private val panel = activity.findViewById<View>(R.id.trash_panel)
    private val backSlot = activity.findViewById<FrameLayout>(R.id.trash_back_slot)
    private val list = activity.findViewById<ListView>(R.id.trash_list)
    private val emptyView = activity.findViewById<View>(R.id.trash_empty_view)
    private val emptyingView = activity.findViewById<View>(R.id.trash_emptying_view)
    private val emptyButton = activity.findViewById<Button>(R.id.trash_empty_action)
    private val state = TrashPanelState()
    private val adapter = TrashAdapter(::restoreItem, ::confirmDeletePermanent)

    val isOpen: Boolean
        get() = panel.visibility == View.VISIBLE

    init {
        list.adapter = adapter
        emptyButton.setOnClickListener { confirmEmpty() }
        renderState()
    }

    fun applyStyle(style: RowStyle) {
        backSlot.removeAllViews()
        backSlot.addView(
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["arrow_left"].orEmpty(),
                tintColor = style.ink,
                label = activity.getString(R.string.trash_back),
                onPress = { close() },
            ),
        )
    }

    fun open() {
        panel.show(true)
        folderContent.visibility = View.INVISIBLE
        onOpenStateChanged(true)
        renderState()
        if (!state.isEmptying) {
            refresh()
        }
    }

    fun close(): Boolean {
        if (!isOpen) return false
        panel.show(false)
        folderContent.visibility = View.VISIBLE
        onOpenStateChanged(false)
        return true
    }

    fun refresh() {
        val generation = state.beginRefresh() ?: return
        activity.phone.submitRaw(request("trash")) { response ->
            if (!isOpen || state.isEmptying || showCommandError(activity, response)) return@submitRaw
            val array = response?.optJSONArray("items") ?: JSONArray()
            val items = ArrayList<TrashItemRow>(array.length())
            for (i in 0 until array.length()) {
                items.add(TrashItemRow.from(array.getJSONObject(i)))
            }
            if (state.applyListResult(generation, items.size)) {
                adapter.update(items)
                renderState()
            }
        }
    }

    private fun renderState() {
        val render = state.renderState()
        list.show(render.rowsVisible)
        emptyView.show(render.emptyViewVisible)
        emptyingView.show(render.emptyingVisible)
        emptyButton.isEnabled = render.emptyButtonEnabled
        emptyButton.alpha = if (render.emptyButtonEnabled) 1f else DISABLED_ALPHA
    }

    private fun restoreItem(item: TrashItemRow) {
        if (state.isEmptying) return
        val payload =
            command("restore_from_trash") {
                put("itemIds", JSONArray().put(item.id))
                put("conflictResolution", JSONObject.NULL)
            }
        onTransfer(payload, true)
    }

    private fun confirmDeletePermanent(item: TrashItemRow) {
        if (state.isEmptying) return
        dialogs.showConfirm(
            titleRes = R.string.delete_permanently,
            message = activity.getString(R.string.delete_permanent_confirm, item.name),
            confirmRes = R.string.delete_permanently,
        ) {
            val payload = command("delete_trash_item_permanently") { put("itemId", item.id) }
            activity.phone.submitRaw(payload) { response ->
                if (!showCommandError(activity, response)) refresh()
            }
        }
    }

    private fun confirmEmpty() {
        if (state.isEmptying || state.itemCount <= 0) return
        dialogs.showConfirm(
            titleRes = R.string.empty_trash,
            message = activity.getString(R.string.empty_trash_confirm),
            confirmRes = R.string.empty_trash,
        ) {
            if (!state.beginEmpty()) return@showConfirm
            renderState()
            activity.phone.submitRaw(command("empty_trash")) { response ->
                val failed = showCommandError(activity, response)
                state.finishEmpty(succeeded = !failed)
                if (!failed) {
                    adapter.update(emptyList())
                    onClearUndo()
                    Toast.makeText(activity, R.string.trash_emptied, Toast.LENGTH_SHORT).show()
                }
                renderState()
                if (isOpen) {
                    refresh()
                }
            }
        }
    }

    private companion object {
        const val DISABLED_ALPHA = 0.4f
    }
}

internal class UndoBannerTimer(
    private val postDelayed: (Runnable, Long) -> Unit,
    private val removeCallbacks: (Runnable) -> Unit,
    private val onShow: (String) -> Unit,
    private val onHide: () -> Unit,
) {
    var timeoutMs: Long = DEFAULT_TIMEOUT_MS
        set(value) {
            if (value > 0L) field = value
        }
    private var itemIds: List<String> = emptyList()
    private val expire = Runnable { clear() }

    val currentItemIds: List<String>
        get() = itemIds

    fun show(
        ids: List<String>,
        message: String,
    ) {
        removeCallbacks(expire)
        if (ids.isEmpty()) {
            clear()
            return
        }
        itemIds = ids
        onShow(message)
        postDelayed(expire, timeoutMs)
    }

    fun takeForUndo(): List<String> {
        val ids = itemIds
        if (ids.isEmpty()) return emptyList()
        clear()
        return ids
    }

    fun clear() {
        removeCallbacks(expire)
        if (itemIds.isEmpty()) return
        itemIds = emptyList()
        onHide()
    }

    companion object {
        const val DEFAULT_TIMEOUT_MS = 5_000L
    }
}

private class UndoStrip(
    private val activity: Activity,
    private val onRestore: (JSONObject) -> Unit,
) {
    private val banner = activity.findViewById<View>(R.id.undo_banner)
    private val text = activity.findViewById<TextView>(R.id.undo_text)
    private val dismissSlot = activity.findViewById<FrameLayout>(R.id.undo_dismiss_slot)
    private val main = Handler(Looper.getMainLooper())
    private val timer =
        UndoBannerTimer(
            postDelayed = main::postDelayed,
            removeCallbacks = main::removeCallbacks,
            onShow = { message ->
                text.text = message
                banner.show(true)
            },
            onHide = { banner.show(false) },
        )

    init {
        activity.findViewById<Button>(R.id.undo_button).setOnClickListener { trigger() }
    }

    fun applyStyle(style: RowStyle) {
        timer.timeoutMs = style.undoBannerTimeoutMs
        dismissSlot.removeAllViews()
        dismissSlot.addView(
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["clear"].orEmpty(),
                tintColor = style.ink,
                label = activity.getString(R.string.dismiss_action),
                onPress = ::clear,
            ),
        )
    }

    fun show(
        ids: List<String>,
        message: String,
    ) {
        timer.show(ids, message)
    }

    fun clear() {
        timer.clear()
    }

    private fun trigger() {
        val ids = timer.takeForUndo()
        if (ids.isEmpty()) return
        val array = JSONArray()
        for (id in ids) array.put(id)
        onRestore(
            command("restore_from_trash") {
                put("itemIds", array)
                put("conflictResolution", JSONObject.NULL)
            },
        )
    }
}

private fun submitClearClipboard(
    activity: Activity,
    onRefresh: () -> Unit,
) {
    activity.phone.submitRaw(command("clear_clipboard")) { response ->
        if (!showCommandError(activity, response)) {
            Toast.makeText(activity, R.string.clipboard_cleared, Toast.LENGTH_SHORT).show()
            onRefresh()
        }
    }
}

private fun submitRemoveClipboardEntry(
    activity: Activity,
    path: String,
    onRefresh: () -> Unit,
) {
    val payload = command("remove_clipboard_entry") { put("path", path) }
    activity.phone.submitRaw(payload) { response ->
        if (!showCommandError(activity, response)) {
            onRefresh()
        }
    }
}

private fun submitMoveToTrash(
    activity: Activity,
    paths: List<String>,
    undo: UndoStrip,
    onRefreshFolder: () -> Unit,
) {
    if (paths.isEmpty()) return
    val array = JSONArray()
    for (path in paths) array.put(path)
    activity.phone.submitRaw(command("move_to_trash") { put("paths", array) }) { response ->
        if (!showCommandError(activity, response)) {
            val items = response?.optJSONArray("items")
            if (items != null && items.length() > 0) {
                val ids = ArrayList<String>(items.length())
                for (i in 0 until items.length()) ids.add(items.getJSONObject(i).getString("id"))
                val firstName = items.getJSONObject(0).getString("originalName")
                val label =
                    if (items.length() == 1) {
                        activity.getString(R.string.moved_to_trash_one, firstName)
                    } else {
                        activity.getString(R.string.moved_to_trash_many, items.length())
                    }
                undo.show(ids, label)
            }
            onRefreshFolder()
        }
    }
}

private fun submitCopyOrCut(
    activity: Activity,
    isCut: Boolean,
    count: Int,
    onRefreshFolder: () -> Unit,
) {
    val actionType = if (isCut) "cut_selected" else "copy_selected"
    val payload = command("session") { put("action", JSONObject().put("type", actionType)) }
    activity.phone.submitRaw(payload) { response ->
        if (!showCommandError(activity, response)) {
            val msgRes = if (isCut) R.string.clipboard_cut else R.string.clipboard_copied
            Toast.makeText(activity, activity.getString(msgRes, count), Toast.LENGTH_SHORT).show()
            onRefreshFolder()
        }
    }
}

private fun handleTransferCompletionEvent(
    activity: Activity,
    result: JSONObject,
    undo: UndoStrip,
    onRefreshFolder: () -> Unit,
) {
    when (result.optString("type")) {
        "transfer_completed" -> {
            val overwritten = extractOverwrittenTrashIds(result.optJSONArray("entries"))
            if (overwritten.isNotEmpty()) {
                undo.show(overwritten, activity.getString(R.string.overwritten_undo, overwritten.size))
            }
            onRefreshFolder()
        }
        "transfer_cancelled" -> {
            val restored =
                TransferProgressPolicy.describeCancelledNotice(
                    rolledBackEntries = result.optLong("rolledBackEntries", 0L),
                    restoredTrashEntries = result.optLong("restoredTrashEntries", 0L),
                )
            val noticeRes =
                if (restored) R.string.transfer_cancelled_restored else R.string.transfer_cancelled_notice
            Toast.makeText(activity, noticeRes, Toast.LENGTH_SHORT).show()
            onRefreshFolder()
        }
        "command_failed" -> {
            showCommandError(activity, result)
            onRefreshFolder()
        }
        else -> onRefreshFolder()
    }
}

internal class FolderOperations(
    private val activity: Activity,
    private val onRefreshFolder: () -> Unit,
    private val onOpenFile: (String, String) -> Unit,
    onOpenStateChanged: (Boolean) -> Unit,
) {
    private val dialogs = OperationDialogs(activity)
    private val undo = UndoStrip(activity) { payload -> executeTransfer(payload, fromTrash = false) }
    private val transferProgress =
        TransferProgressController(
            activity = activity,
            onTerminalEvent = { result -> handleTransferCompletionEvent(activity, result, undo, onRefreshFolder) },
            onConflictEvent = { event -> showTransferConflict(event, fromTrash = false) },
            onActiveChanged = { active ->
                transferActive = active
                clipboard.render(if (active) null else lastClipboard, lastReadonly)
            },
        )
    private var currentDir = ""
    private var lastClipboard: ClipboardQueueState? = null
    private var lastReadonly = false
    private var transferActive = false
    private val trash =
        TrashPanel(
            activity = activity,
            dialogs = dialogs,
            onTransfer = ::executeTransfer,
            onClearUndo = undo::clear,
            onOpenStateChanged = { opened ->
                if (opened) clipboard.close()
                onOpenStateChanged(opened || clipboard.isOpen)
                if (!opened) onRefreshFolder()
            },
        )
    private val clipboard: ClipboardController =
        ClipboardController(
            activity = activity,
            onPasteHere = { transferProgress.startClipboardPaste(currentDir) },
            onRemoveItem = { path -> submitRemoveClipboardEntry(activity, path, onRefreshFolder) },
            onClear = { submitClearClipboard(activity, onRefreshFolder) },
            onOpenStateChanged = { opened ->
                if (opened) trash.close()
                onOpenStateChanged(opened || trash.isOpen)
            },
        )

    val isOverlayOpen: Boolean
        get() = trash.isOpen || clipboard.isOpen

    fun applyStyle(style: RowStyle) {
        trash.applyStyle(style)
        clipboard.applyStyle(style)
        undo.applyStyle(style)
        transferProgress.applyStyle(style)
    }

    fun syncActiveTransfer() {
        transferProgress.syncActiveTransfer()
    }

    fun renderClipboard(
        dir: String,
        toolbar: ToolbarState?,
    ) {
        currentDir = dir
        lastClipboard = toolbar?.clipboard
        lastReadonly = toolbar?.readonly == true
        clipboard.render(if (transferActive) null else lastClipboard, lastReadonly)
    }

    fun stop() {
        transferProgress.stop()
        dialogs.dismiss()
        undo.clear()
    }

    fun closeOverlays(): Boolean = trash.close() || clipboard.close()

    fun dispatch(
        actionId: String,
        currentDir: String,
        selectedPaths: List<String>,
        renameSelection: Pair<Int, Int>?,
        onNavigate: (JSONObject) -> Unit,
    ) {
        if (dispatchSelection(actionId, selectedPaths, renameSelection, onNavigate)) return
        when (actionId) {
            "create_file" -> promptCreate(currentDir, isDirectory = false)
            "create_folder" -> promptCreate(currentDir, isDirectory = true)
            "paste" -> transferProgress.startClipboardPaste(currentDir)
            "cancel_clipboard" -> submitClearClipboard(activity, onRefreshFolder)
            "open_trash" -> trash.open()
        }
    }

    private fun dispatchSelection(
        actionId: String,
        selectedPaths: List<String>,
        renameSelection: Pair<Int, Int>?,
        onNavigate: (JSONObject) -> Unit,
    ): Boolean =
        when (actionId) {
            "copy" -> submitCopyOrCut(activity, isCut = false, count = selectedPaths.size, onRefreshFolder)
            "cut" -> submitCopyOrCut(activity, isCut = true, count = selectedPaths.size, onRefreshFolder)
            "rename" -> selectedPaths.firstOrNull()?.let { promptRename(it, renameSelection) }
            "delete" -> submitMoveToTrash(activity, selectedPaths, undo, onRefreshFolder)
            "select_all" -> onNavigate(JSONObject().put("type", "select_all"))
            "clear_selection" -> onNavigate(JSONObject().put("type", "clear_selection"))
            "edit_text", "view_text" -> selectedPaths.firstOrNull()?.let { onOpenFile(it, "text") }
            "edit_image" -> selectedPaths.firstOrNull()?.let { onOpenFile(it, "image") }
            else -> null
        } != null

    private fun promptCreate(
        parentDir: String,
        isDirectory: Boolean,
    ) {
        val titleRes = if (isDirectory) R.string.create_folder_title else R.string.create_file_title
        val hintRes = if (isDirectory) R.string.folder_name_hint else R.string.file_name_hint
        val cmdType = if (isDirectory) "create_directory" else "create_file"
        dialogs.showNamePrompt(
            NamePromptSpec(
                titleRes = titleRes,
                hintRes = hintRes,
                initial = "",
                selection = 0 to 0,
                confirmRes = R.string.create_action,
            ),
        ) { name ->
            val payload = command(cmdType) { put("path", joinChildPath(parentDir, name)) }
            activity.phone.submitRaw(payload) { response ->
                if (!showCommandError(activity, response)) onRefreshFolder()
            }
        }
    }

    private fun promptRename(
        fromPath: String,
        renameSelection: Pair<Int, Int>?,
    ) {
        val currentName = fromPath.substringAfterLast('/')
        val parentDir = fromPath.substringBeforeLast('/', "")
        val selection = renameSelection ?: (0 to currentName.length)
        dialogs.showNamePrompt(
            NamePromptSpec(
                titleRes = R.string.rename_title,
                hintRes = R.string.new_name_hint,
                initial = currentName,
                selection = selection,
                confirmRes = R.string.rename_action,
            ),
        ) {
            if (it != currentName) {
                val payload =
                    command("rename_entry") {
                        put("fromPath", fromPath)
                        put("toPath", joinChildPath(parentDir, it))
                    }
                activity.phone.submitRaw(payload) { response ->
                    if (!showCommandError(activity, response)) onRefreshFolder()
                }
            }
        }
    }

    private fun showTransferConflict(
        event: JSONObject,
        fromTrash: Boolean,
    ) {
        dialogs.showConflict(
            event = event,
            onResolve = { conflictId, policy, applyAll ->
                if (fromTrash) {
                    val resolution = JSONObject().put("policy", policy).put("applyToAll", applyAll)
                    executeTransfer(
                        command("resolve_conflict") {
                            put("conflictId", conflictId)
                            put("resolution", resolution)
                        },
                        fromTrash = true,
                    )
                } else {
                    transferProgress.resumeConflict(conflictId, policy, applyAll)
                }
            },
            onCancel = { conflictId ->
                activity.phone.submitRaw(command("cancel_conflict") { put("conflictId", conflictId) }) {
                    if (fromTrash) trash.refresh() else onRefreshFolder()
                }
            },
        )
    }

    private fun executeTransfer(
        payload: JSONObject,
        fromTrash: Boolean,
    ) {
        activity.phone.submitRaw(payload) { response ->
            if (showCommandError(activity, response)) return@submitRaw
            val result = response ?: return@submitRaw
            when (result.optString("type")) {
                "conflict_required" -> showTransferConflict(result, fromTrash)
                "transfer_completed" -> handleTransferCompletionEvent(activity, result, undo, onRefreshFolder)
                "trash_restored" -> {
                    Toast.makeText(activity, R.string.restored_items, Toast.LENGTH_SHORT).show()
                    if (fromTrash) trash.refresh() else onRefreshFolder()
                }
                else -> if (fromTrash) trash.refresh() else onRefreshFolder()
            }
        }
    }
}
