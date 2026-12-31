package com.zeex.app

import android.app.Activity
import android.text.InputType
import android.view.View
import android.view.WindowInsets
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView

internal data class ReadOnlyDisplay(
    val fileName: String,
    val metaSubtitle: String,
    val banner: String,
    val rangeLabel: String,
    val hasPrev: Boolean,
    val hasNext: Boolean,
)

internal data class TextEditorChromeCallbacks(
    val onBack: () -> Unit,
    val onSearch: () -> Unit,
    val onTabs: () -> Unit,
    val onUndo: () -> Unit,
    val onRedo: () -> Unit,
    val onSave: () -> Unit,
    val onImeInsetsChanged: () -> Unit,
)

internal class TextEditorChrome(
    private val activity: Activity,
    private val callbacks: TextEditorChromeCallbacks,
) {
    val panel: View = activity.findViewById(R.id.text_editor_panel)
    val bar: View = activity.findViewById(R.id.editor_bar)
    val title: TextView = activity.findViewById(R.id.editor_title)
    val dirty: TextView = activity.findViewById(R.id.editor_dirty)
    val dirtyCompact: TextView = activity.findViewById(R.id.editor_dirty_compact)
    val subtitle: TextView = activity.findViewById(R.id.editor_subtitle)
    val readonlyBanner: TextView = activity.findViewById(R.id.editor_readonly_banner)
    val input: InertialEditText = activity.findViewById(R.id.editor_input)
    val scrollbar: EditorScrollbarView = activity.findViewById(R.id.editor_scrollbar)
    val errorContainer: View = activity.findViewById(R.id.editor_error_container)
    val errorTitle: TextView = activity.findViewById(R.id.editor_error_title)
    val errorMessage: TextView = activity.findViewById(R.id.editor_error_message)
    val pagerDivider: View = activity.findViewById(R.id.editor_pager_divider)
    val pager: View = activity.findViewById(R.id.editor_pager)
    val prevWindow: Button = activity.findViewById(R.id.editor_prev_window)
    val nextWindow: Button = activity.findViewById(R.id.editor_next_window)
    val windowLabel: TextView = activity.findViewById(R.id.editor_window_label)

    private val backSlot: FrameLayout = activity.findViewById(R.id.editor_back_slot)
    private val searchSlot: FrameLayout = activity.findViewById(R.id.editor_search_slot)
    private val tabsSlot: FrameLayout = activity.findViewById(R.id.editor_tabs_slot)
    private val actions: LinearLayout = activity.findViewById(R.id.editor_actions)
    private val actionsDivider: View = activity.findViewById(R.id.editor_actions_divider)
    private val actionsRow: View = activity.findViewById(R.id.editor_actions_row)
    private val actionsCompact: LinearLayout = activity.findViewById(R.id.editor_actions_compact)
    private var tabsButton: TabsIconButton? = null
    private var searchButton: ActionIconButton? = null
    private var lastTabCount = 1
    var searchSelected: Boolean = false
        set(value) {
            field = value
            searchButton?.isSelected = value
        }
    private var compactEditHeader = false
    private var editableVisible = false
    private var undoButton: ActionIconButton? = null
    private var redoButton: ActionIconButton? = null
    private var saveButton: ActionIconButton? = null

    init {
        activity.findViewById<Button>(R.id.editor_error_back).setOnClickListener { callbacks.onBack() }
        scrollbar.attach(input)
        val baseInputPaddingEnd = input.paddingEnd
        panel.setOnApplyWindowInsetsListener { view, insets ->
            val imeBottom = insets.getInsets(WindowInsets.Type.ime()).bottom
            val navBottom = insets.getInsets(WindowInsets.Type.systemBars()).bottom
            val rightGesture = insets.getInsets(WindowInsets.Type.systemGestures()).right
            val bottom = (imeBottom - navBottom).coerceAtLeast(0)
            val desiredEnd = baseInputPaddingEnd + rightGesture
            if (input.paddingEnd != desiredEnd) {
                input.setPaddingRelative(
                    input.paddingStart,
                    input.paddingTop,
                    desiredEnd,
                    input.paddingBottom,
                )
            }
            if (view.paddingBottom != bottom) {
                view.setPadding(view.paddingLeft, view.paddingTop, view.paddingRight, bottom)
                input.post {
                    scrollbar.sync()
                    callbacks.onImeInsetsChanged()
                }
            }
            insets
        }
    }

    fun updateTabCount(count: Int) {
        lastTabCount = count
        tabsButton?.updateCount(count)
    }

    fun applyStyle(style: RowStyle) {
        scrollbar.applyStyle(style)
        val config = activity.resources.configuration
        compactEditHeader = shouldUseCompactEditorHeader(config.screenWidthDp, config.fontScale)
        bindNavigationIcons(style)
        bindEditActionIcons(style)
        syncEditActionsVisibility()
    }

    private fun bindNavigationIcons(style: RowStyle) {
        backSlot.removeAllViews()
        backSlot.addView(
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["arrow_left"].orEmpty(),
                tintColor = style.ink,
                label = activity.getString(R.string.back_to_folder),
                onPress = callbacks.onBack,
            ),
        )
        searchSlot.removeAllViews()
        val search =
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["search"].orEmpty(),
                tintColor = style.action,
                label = activity.getString(R.string.find_in_file),
                onPress = callbacks.onSearch,
            ).apply {
                isSelected = searchSelected
            }
        searchButton = search
        searchSlot.addView(search)
        tabsSlot.removeAllViews()
        val tabs =
            TabsIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["tabs"].orEmpty(),
                onPress = callbacks.onTabs,
            ).apply {
                updateCount(lastTabCount)
            }
        tabsButton = tabs
        tabsSlot.addView(tabs)
    }

    private fun bindEditActionIcons(style: RowStyle) {
        actions.removeAllViews()
        actionsCompact.removeAllViews()
        val undo =
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["undo"].orEmpty(),
                tintColor = style.action,
                label = activity.getString(R.string.undo_text_action),
                onPress = callbacks.onUndo,
            )
        val redo =
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["redo"].orEmpty(),
                tintColor = style.action,
                label = activity.getString(R.string.redo_text_action),
                onPress = callbacks.onRedo,
            )
        val save =
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["save"].orEmpty(),
                tintColor = style.action,
                label = activity.getString(R.string.save_file_action),
                onPress = callbacks.onSave,
            )
        undoButton = undo
        redoButton = redo
        saveButton = save
        val actionHost = if (compactEditHeader) actionsCompact else actions
        actionHost.addView(undo)
        actionHost.addView(redo)
        actionHost.addView(save)
    }

    private fun syncEditActionsVisibility() {
        actions.show(editableVisible && !compactEditHeader)
        actionsDivider.show(editableVisible && compactEditHeader)
        actionsRow.show(editableVisible && compactEditHeader)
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
        editableVisible = true
        syncEditActionsVisibility()
        searchSlot.show(true)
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
        input.post { scrollbar.sync() }
    }

    fun updateActionState(
        isDirty: Boolean,
        canUndo: Boolean,
        canRedo: Boolean,
    ) {
        dirty.show(isDirty && !compactEditHeader)
        dirtyCompact.show(isDirty && compactEditHeader)
        undoButton?.setActionEnabled(canUndo)
        redoButton?.setActionEnabled(canRedo)
        saveButton?.setActionEnabled(isDirty)
    }

    fun showReadOnly(display: ReadOnlyDisplay) {
        title.text = display.fileName
        subtitle.text = display.metaSubtitle
        editableVisible = false
        dirty.show(false)
        dirtyCompact.show(false)
        syncEditActionsVisibility()
        searchSlot.show(true)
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
        input.post { scrollbar.sync() }
    }

    fun showError(
        fileName: String,
        detail: String,
    ) {
        title.text = fileName
        subtitle.text = ""
        editableVisible = false
        dirty.show(false)
        dirtyCompact.show(false)
        syncEditActionsVisibility()
        searchSlot.show(false)
        readonlyBanner.show(false)
        pagerDivider.show(false)
        pager.show(false)
        input.abortFling()
        input.show(false)
        scrollbar.show(false)
        errorTitle.text = activity.getString(R.string.cannot_open_text, fileName)
        errorMessage.text = detail
        errorContainer.show(true)
    }

    fun showLoading(fileName: String) {
        title.text = fileName
        subtitle.text = ""
        editableVisible = false
        dirty.show(false)
        dirtyCompact.show(false)
        syncEditActionsVisibility()
        searchSlot.show(false)
        readonlyBanner.show(false)
        pagerDivider.show(false)
        pager.show(false)
        input.abortFling()
        input.show(false)
        scrollbar.show(false)
        errorContainer.show(false)
    }

    fun hideKeyboard() {
        val imm = activity.getSystemService(InputMethodManager::class.java)
        val token = activity.currentFocus?.windowToken ?: input.windowToken
        imm?.hideSoftInputFromWindow(token, 0)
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
