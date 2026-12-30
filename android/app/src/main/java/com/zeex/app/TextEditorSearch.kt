package com.zeex.app

import android.app.Activity
import android.graphics.drawable.GradientDrawable
import android.text.Editable
import android.text.Spanned
import android.text.TextWatcher
import android.text.style.BackgroundColorSpan
import android.text.style.ForegroundColorSpan
import android.view.KeyEvent
import android.view.View
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import org.json.JSONArray
import kotlin.math.roundToInt

private const val COMPACT_HEADER_MAX_WIDTH_DP = 480
private const val STACKED_FIND_BAR_MAX_WIDTH_DP = 600
private const val LARGE_FONT_SCALE_THRESHOLD = 1.45f
private const val INPUT_CORNER_RADIUS_DP = 10f
private const val INPUT_STROKE_WIDTH_DP = 1f
private const val MAX_PAINTED_SPANS = 300
private const val WINDOW_SUFFIX = " · Window"

internal data class SearchMatchSpan(
    val utf16Start: Int,
    val utf16End: Int,
)

internal fun shouldUseCompactEditorHeader(
    screenWidthDp: Int,
    fontScale: Float,
): Boolean = screenWidthDp < COMPACT_HEADER_MAX_WIDTH_DP || fontScale >= LARGE_FONT_SCALE_THRESHOLD

internal fun shouldUseStackedFindBar(
    screenWidthDp: Int,
    fontScale: Float,
): Boolean = screenWidthDp < STACKED_FIND_BAR_MAX_WIDTH_DP || fontScale >= LARGE_FONT_SCALE_THRESHOLD

internal fun stepSearchMatchIndex(
    current: Int?,
    total: Int,
    forward: Boolean,
): Int? =
    when {
        total <= 0 -> null
        current == null || current < 0 || current >= total -> if (forward) 0 else total - 1
        forward -> (current + 1) % total
        current == 0 -> total - 1
        else -> current - 1
    }

internal fun formatSearchCounter(
    query: String,
    total: Int,
    activeIndex: Int?,
    truncated: Boolean,
    windowScoped: Boolean,
): String {
    if (query.isEmpty()) return ""
    val base =
        if (total <= 0) {
            "0 / 0"
        } else {
            val idx = (activeIndex ?: 0).coerceIn(0, total - 1) + 1
            if (truncated) "$idx / $total+" else "$idx / $total"
        }
    return if (windowScoped) "$base$WINDOW_SUFFIX" else base
}

internal fun formatSearchAccessibleStatus(
    query: String,
    total: Int,
    activeIndex: Int?,
    truncated: Boolean,
    windowScoped: Boolean,
): String =
    when {
        query.isEmpty() -> ""
        total <= 0 -> if (windowScoped) "No matches in current window" else "No matches found"
        else -> {
            val idx = (activeIndex ?: 0).coerceIn(0, total - 1) + 1
            val totalLabel = if (truncated) "$total+" else "$total"
            val suffix = if (windowScoped) " in current window" else ""
            "Match $idx of $totalLabel$suffix"
        }
    }

internal fun computeSearchScrollY(
    lineTop: Int,
    lineBottom: Int,
    viewportHeight: Int,
): Int {
    val safeHeight = viewportHeight.coerceAtLeast(1)
    return ((lineTop + lineBottom) / 2 - safeHeight / 2).coerceAtLeast(0)
}

private class SearchMatchBgSpan(
    color: Int,
) : BackgroundColorSpan(color)

private class SearchMatchFgSpan(
    color: Int,
) : ForegroundColorSpan(color)

private fun parseSearchMatches(array: JSONArray?): List<SearchMatchSpan> {
    if (array == null) return emptyList()
    val result = ArrayList<SearchMatchSpan>(array.length())
    for (i in 0 until array.length()) {
        val item = array.getJSONObject(i)
        result.add(
            SearchMatchSpan(
                utf16Start = item.getInt("utf16Start"),
                utf16End = item.getInt("utf16End"),
            ),
        )
    }
    return result
}

private class EditorSearchHighlighter(
    private val editorInput: InertialEditText,
) {
    var style: RowStyle? = null

    fun clear() {
        val text = editorInput.text ?: return
        for (span in text.getSpans(0, text.length, SearchMatchBgSpan::class.java)) {
            text.removeSpan(span)
        }
        for (span in text.getSpans(0, text.length, SearchMatchFgSpan::class.java)) {
            text.removeSpan(span)
        }
    }

    fun apply(
        matches: List<SearchMatchSpan>,
        activeIndex: Int?,
        scrollToActive: Boolean,
    ) {
        clear()
        val text = editorInput.text
        val rowStyle = style
        if (text == null || rowStyle == null || matches.isEmpty()) return

        val (startIdx, endIdx) =
            if (matches.size <= MAX_PAINTED_SPANS) {
                0 to matches.size
            } else {
                val center = activeIndex ?: 0
                val half = MAX_PAINTED_SPANS / 2
                val s = (center - half).coerceIn(0, matches.size - MAX_PAINTED_SPANS)
                s to (s + MAX_PAINTED_SPANS)
            }

        for (i in startIdx until endIdx) {
            val item = matches[i]
            val start = item.utf16Start.coerceIn(0, text.length)
            val end = item.utf16End.coerceIn(start, text.length)
            if (start == end) continue
            val isActive = i == activeIndex
            val bg = if (isActive) rowStyle.searchActiveMatchBg else rowStyle.searchMatchBg
            val fg = if (isActive) rowStyle.searchActiveMatchFg else rowStyle.searchMatchFg
            text.setSpan(SearchMatchBgSpan(bg), start, end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
            text.setSpan(SearchMatchFgSpan(fg), start, end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        if (scrollToActive) {
            activeIndex?.let(matches::getOrNull)?.let(::scrollTo)
        }
    }

    fun scrollTo(target: SearchMatchSpan) {
        editorInput.post {
            val layout = editorInput.layout ?: return@post
            val textLen = editorInput.text?.length ?: 0
            val offset = target.utf16Start.coerceIn(0, textLen)
            val line = layout.getLineForOffset(offset)
            val visibleH =
                (editorInput.height - editorInput.totalPaddingTop - editorInput.totalPaddingBottom)
                    .coerceAtLeast(1)
            val desiredY =
                computeSearchScrollY(
                    lineTop = layout.getLineTop(line),
                    lineBottom = layout.getLineBottom(line),
                    viewportHeight = visibleH,
                )
            editorInput.scrollToClamped(desiredY)
        }
    }
}

private data class FindBarCallbacks(
    val onQueryChanged: (String) -> Unit,
    val onStep: (Boolean) -> Unit,
    val onClear: () -> Unit,
    val onClose: () -> Unit,
)

private class EditorFindBarView(
    private val activity: Activity,
    private val callbacks: FindBarCallbacks,
) {
    private val bar: LinearLayout = activity.findViewById(R.id.editor_find_bar)
    private val divider: View = activity.findViewById(R.id.editor_find_divider)
    private val inputRow: LinearLayout = activity.findViewById(R.id.editor_find_input_row)
    private val queryInput: EditText = activity.findViewById(R.id.editor_find_input)
    private val clearSlot: FrameLayout = activity.findViewById(R.id.editor_find_clear_slot)
    private val controlsRow: LinearLayout = activity.findViewById(R.id.editor_find_controls_row)
    private val counter: TextView = activity.findViewById(R.id.editor_find_counter)
    private val prevSlot: FrameLayout = activity.findViewById(R.id.editor_find_prev_slot)
    private val nextSlot: FrameLayout = activity.findViewById(R.id.editor_find_next_slot)
    private val closeSlot: FrameLayout = activity.findViewById(R.id.editor_find_close_slot)

    private var style: RowStyle? = null
    private var prevButton: ActionIconButton? = null
    private var nextButton: ActionIconButton? = null
    private var suppressWatch = false

    init {
        queryInput.addTextChangedListener(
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
                    if (suppressWatch) return
                    callbacks.onQueryChanged(s?.toString().orEmpty())
                }
            },
        )
        queryInput.setOnEditorActionListener { _, actionId, event ->
            val enterDown =
                event?.keyCode == KeyEvent.KEYCODE_ENTER && event.action == KeyEvent.ACTION_DOWN
            if (actionId == EditorInfo.IME_ACTION_SEARCH || actionId == EditorInfo.IME_ACTION_NEXT || enterDown) {
                callbacks.onStep(event?.isShiftPressed != true)
                true
            } else {
                false
            }
        }
        queryInput.setOnKeyListener { _, keyCode, event ->
            if (event.action != KeyEvent.ACTION_DOWN) return@setOnKeyListener false
            when (keyCode) {
                KeyEvent.KEYCODE_ENTER -> {
                    callbacks.onStep(!event.isShiftPressed)
                    true
                }
                KeyEvent.KEYCODE_ESCAPE -> {
                    callbacks.onClose()
                    true
                }
                else -> false
            }
        }
    }

    fun applyStyle(rowStyle: RowStyle) {
        style = rowStyle
        val strokePx = (INPUT_STROKE_WIDTH_DP * rowStyle.density).roundToInt().coerceAtLeast(1)
        inputRow.background =
            GradientDrawable().apply {
                shape = GradientDrawable.RECTANGLE
                cornerRadius = INPUT_CORNER_RADIUS_DP * rowStyle.density
                setColor(rowStyle.surface)
                setStroke(strokePx, rowStyle.divider)
            }
        queryInput.setTextColor(rowStyle.ink)
        queryInput.setHintTextColor(rowStyle.muted)
        rebuildIconButtons(rowStyle)
        applyResponsiveLayout()
    }

    fun applyResponsiveLayout() {
        val config = activity.resources.configuration
        val stacked = shouldUseStackedFindBar(config.screenWidthDp, config.fontScale)
        bar.orientation = if (stacked) LinearLayout.VERTICAL else LinearLayout.HORIZONTAL
        inputRow.layoutParams =
            if (stacked) {
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                )
            } else {
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
            }
        controlsRow.layoutParams =
            if (stacked) {
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                )
            } else {
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                )
            }
        counter.layoutParams =
            if (stacked) {
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
            } else {
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                )
            }
    }

    fun setVisible(
        visible: Boolean,
        hasQuery: Boolean,
    ) {
        bar.show(visible)
        divider.show(visible)
        clearSlot.show(visible && hasQuery)
    }

    fun setClearVisible(visible: Boolean) {
        clearSlot.show(visible)
    }

    fun setQuerySilently(value: String) {
        suppressWatch = true
        queryInput.setText(value)
        suppressWatch = false
    }

    fun focusInput(
        selectAll: Boolean,
        showKeyboard: Boolean,
    ) {
        queryInput.requestFocus()
        if (selectAll && queryInput.text.isNotEmpty()) {
            queryInput.setSelection(0, queryInput.text.length)
        }
        if (showKeyboard) {
            val imm = activity.getSystemService(InputMethodManager::class.java)
            queryInput.post {
                queryInput.requestFocus()
                imm?.showSoftInput(queryInput, 0)
            }
        }
    }

    fun releaseFocus(
        restoreEditor: Boolean,
        editorInput: InertialEditText,
    ) {
        val imm = activity.getSystemService(InputMethodManager::class.java)
        queryInput.clearFocus()
        if (restoreEditor) {
            editorInput.requestFocus()
        } else {
            imm?.hideSoftInputFromWindow(queryInput.windowToken, 0)
        }
    }

    fun updateCounter(
        query: String,
        total: Int,
        activeIndex: Int?,
        truncated: Boolean,
        windowScoped: Boolean,
    ) {
        counter.text = formatSearchCounter(query, total, activeIndex, truncated, windowScoped)
        counter.contentDescription =
            formatSearchAccessibleStatus(query, total, activeIndex, truncated, windowScoped)
        val noMatch = query.isNotEmpty() && total == 0
        style?.let { rowStyle ->
            counter.setTextColor(if (noMatch) rowStyle.searchNoMatchFg else rowStyle.muted)
        }
        val canStep = total > 0
        prevButton?.setActionEnabled(canStep)
        nextButton?.setActionEnabled(canStep)
    }

    private fun rebuildIconButtons(rowStyle: RowStyle) {
        clearSlot.removeAllViews()
        clearSlot.addView(
            ActionIconButton(
                context = activity,
                style = rowStyle,
                strokes = rowStyle.actionIcons["clear"].orEmpty(),
                tintColor = rowStyle.muted,
                label = activity.getString(R.string.clear_search_action),
                onPress = callbacks.onClear,
            ),
        )
        prevSlot.removeAllViews()
        val prev =
            ActionIconButton(
                context = activity,
                style = rowStyle,
                strokes = rowStyle.actionIcons["chevron_up"].orEmpty(),
                tintColor = rowStyle.action,
                label = activity.getString(R.string.previous_match_action),
                onPress = { callbacks.onStep(false) },
            )
        prevButton = prev
        prevSlot.addView(prev)

        nextSlot.removeAllViews()
        val next =
            ActionIconButton(
                context = activity,
                style = rowStyle,
                strokes = rowStyle.actionIcons["chevron_down"].orEmpty(),
                tintColor = rowStyle.action,
                label = activity.getString(R.string.next_match_action),
                onPress = { callbacks.onStep(true) },
            )
        nextButton = next
        nextSlot.addView(next)

        closeSlot.removeAllViews()
        closeSlot.addView(
            ActionIconButton(
                context = activity,
                style = rowStyle,
                strokes = rowStyle.actionIcons["clear"].orEmpty(),
                tintColor = rowStyle.ink,
                label = activity.getString(R.string.close_find_bar_action),
                onPress = callbacks.onClose,
            ),
        )
    }
}

internal class TextEditorSearchController(
    private val activity: Activity,
    private val editorInput: InertialEditText,
    private val isEditableMode: () -> Boolean,
    private val onToggleVisualChanged: (Boolean) -> Unit,
) {
    private val highlighter = EditorSearchHighlighter(editorInput)
    private val barView: EditorFindBarView =
        EditorFindBarView(
            activity = activity,
            callbacks =
                FindBarCallbacks(
                    onQueryChanged = { nextQuery ->
                        if (open) {
                            query = nextQuery
                            barView.setClearVisible(query.isNotEmpty())
                            runSearch(
                                scrollToActive = true,
                                anchorUtf16 = editorInput.selectionStart.coerceAtLeast(0),
                            )
                        }
                    },
                    onStep = ::step,
                    onClear = ::clearQuery,
                    onClose = { close(restoreEditorFocus = true) },
                ),
        )

    private var open = false
    private var query = ""
    private var matches: List<SearchMatchSpan> = emptyList()
    private var truncated = false
    private var activeIndex: Int? = null
    private var generation = 0

    var windowScoped: Boolean = false
        set(value) {
            field = value
            barView.updateCounter(query, matches.size, activeIndex, truncated, field)
        }

    val isOpen: Boolean
        get() = open

    fun applyStyle(rowStyle: RowStyle) {
        highlighter.style = rowStyle
        barView.applyStyle(rowStyle)
        barView.updateCounter(query, matches.size, activeIndex, truncated, windowScoped)
        if (open && matches.isNotEmpty()) {
            highlighter.apply(matches, activeIndex, scrollToActive = false)
        }
    }

    fun open() {
        barView.applyResponsiveLayout()
        val alreadyOpen = open
        open = true
        barView.setVisible(visible = true, hasQuery = query.isNotEmpty())
        onToggleVisualChanged(true)
        barView.updateCounter(query, matches.size, activeIndex, truncated, windowScoped)
        barView.focusInput(selectAll = alreadyOpen, showKeyboard = true)
    }

    fun toggle() {
        if (open) {
            close(restoreEditorFocus = true)
        } else {
            open()
        }
    }

    fun close(restoreEditorFocus: Boolean): Boolean {
        if (!open) return false
        generation++
        open = false
        query = ""
        matches = emptyList()
        truncated = false
        activeIndex = null
        barView.setQuerySilently("")
        barView.setVisible(visible = false, hasQuery = false)
        highlighter.clear()
        barView.updateCounter(query, 0, null, truncated = false, windowScoped = windowScoped)
        onToggleVisualChanged(false)
        barView.releaseFocus(restoreEditor = restoreEditorFocus && isEditableMode(), editorInput = editorInput)
        return true
    }

    fun reset() {
        generation++
        open = false
        windowScoped = false
        query = ""
        matches = emptyList()
        truncated = false
        activeIndex = null
        barView.setQuerySilently("")
        barView.setVisible(visible = false, hasQuery = false)
        highlighter.clear()
        barView.updateCounter(query, 0, null, truncated = false, windowScoped = false)
        onToggleVisualChanged(false)
    }

    fun refreshForEditorContent(scrollToActive: Boolean) {
        if (!open) return
        val anchor = activeIndex?.let(matches::getOrNull)?.utf16Start ?: editorInput.selectionStart.coerceAtLeast(0)
        runSearch(scrollToActive = scrollToActive, anchorUtf16 = anchor)
    }

    fun onEditorViewportResized() {
        if (open) {
            activeIndex?.let(matches::getOrNull)?.let(highlighter::scrollTo)
        }
    }

    fun step(forward: Boolean) {
        if (!open || matches.isEmpty()) return
        activeIndex = stepSearchMatchIndex(activeIndex, matches.size, forward)
        barView.updateCounter(query, matches.size, activeIndex, truncated, windowScoped)
        highlighter.apply(matches, activeIndex, scrollToActive = true)
    }

    fun clearQuery() {
        generation++
        query = ""
        matches = emptyList()
        truncated = false
        activeIndex = null
        barView.setQuerySilently("")
        barView.setClearVisible(false)
        highlighter.clear()
        barView.updateCounter(query, 0, null, truncated = false, windowScoped = windowScoped)
        barView.focusInput(selectAll = false, showKeyboard = false)
    }

    private fun runSearch(
        scrollToActive: Boolean,
        anchorUtf16: Int,
    ) {
        val current = ++generation
        val currentQuery = query
        if (currentQuery.isEmpty()) {
            matches = emptyList()
            truncated = false
            activeIndex = null
            highlighter.clear()
            barView.updateCounter(query, 0, null, truncated = false, windowScoped = windowScoped)
            return
        }
        val content = editorInput.text?.toString().orEmpty()
        val payload =
            request("search_text")
                .put("content", content)
                .put("query", currentQuery)
                .put("caretUtf16", anchorUtf16.coerceAtLeast(0))
                .put("windowScoped", windowScoped)
        activity.phone.submitRaw(payload) { response ->
            val stale = current != generation || !open
            if (stale || response == null || response.has("error")) return@submitRaw
            matches = parseSearchMatches(response.optJSONArray("matches"))
            truncated = response.optBoolean("truncated", false)
            activeIndex = if (response.isNull("activeIndex")) null else response.optInt("activeIndex")
            barView.updateCounter(query, matches.size, activeIndex, truncated, windowScoped)
            highlighter.apply(matches, activeIndex, scrollToActive = scrollToActive)
        }
    }
}
