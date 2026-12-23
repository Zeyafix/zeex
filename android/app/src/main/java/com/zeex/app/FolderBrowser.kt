package com.zeex.app

import android.animation.ValueAnimator
import android.app.Activity
import android.app.UiModeManager
import android.os.Handler
import android.os.Looper
import android.view.KeyEvent
import android.view.View
import android.widget.AbsListView
import android.widget.Button
import android.widget.ListView
import android.widget.TextView
import android.widget.Toast
import org.json.JSONObject
import kotlin.math.roundToInt

internal fun View.show(visible: Boolean) {
    visibility = if (visible) View.VISIBLE else View.GONE
}

private fun viewportDp(
    activity: Activity,
    files: ListView,
): Pair<Int, Int> {
    val metrics = activity.resources.displayMetrics
    val density = metrics.density.coerceAtLeast(1f)
    val widthPx = if (files.width > 0) files.width else metrics.widthPixels
    val heightPx = if (files.height > 0) files.height else metrics.heightPixels
    return (widthPx / density).roundToInt().coerceAtLeast(1) to
        (heightPx / density).roundToInt().coerceAtLeast(1)
}

internal data class FolderPosition(
    val path: String,
    val revision: String,
    val first: Int,
    val top: Int,
)

private class FolderKeyboard(
    private val activity: Activity,
    private val onMoveResult: (RowFocus?, Int?) -> Unit,
    private val onNavigate: (JSONObject) -> Unit,
    private val onBack: () -> Boolean,
) : View.OnKeyListener {
    override fun onKey(
        view: View,
        keyCode: Int,
        event: KeyEvent,
    ): Boolean =
        if (event.action != KeyEvent.ACTION_DOWN) {
            false
        } else {
            val direction = focusDirection(keyCode)
            if (direction != null) {
                moveFocus(direction)
                true
            } else {
                handleCommandKey(keyCode, event)
            }
        }

    private fun focusDirection(keyCode: Int): String? =
        when (keyCode) {
            KeyEvent.KEYCODE_DPAD_UP -> "up"
            KeyEvent.KEYCODE_DPAD_DOWN -> "down"
            KeyEvent.KEYCODE_DPAD_LEFT -> "left"
            KeyEvent.KEYCODE_DPAD_RIGHT -> "right"
            KeyEvent.KEYCODE_PAGE_UP -> "page_up"
            KeyEvent.KEYCODE_PAGE_DOWN -> "page_down"
            KeyEvent.KEYCODE_MOVE_HOME -> "home"
            KeyEvent.KEYCODE_MOVE_END -> "end"
            else -> null
        }

    private fun handleCommandKey(
        keyCode: Int,
        event: KeyEvent,
    ): Boolean =
        when (keyCode) {
            KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_DPAD_CENTER -> {
                triggerFocused("activateAction")
                true
            }
            KeyEvent.KEYCODE_SPACE -> {
                triggerFocused("toggleAction")
                true
            }
            KeyEvent.KEYCODE_ESCAPE -> {
                onNavigate(JSONObject().put("type", "clear_selection"))
                true
            }
            KeyEvent.KEYCODE_DEL -> onBack()
            KeyEvent.KEYCODE_A -> {
                if (event.isCtrlPressed) {
                    onNavigate(JSONObject().put("type", "select_all"))
                    true
                } else {
                    false
                }
            }
            else -> false
        }

    private fun moveFocus(direction: String) {
        activity.phone.submit(request("focus").put("key", direction)) { result ->
            val nextFocus = RowFocus.from(result?.optJSONObject("focus"))
            val scrollTo =
                if (result == null || result.isNull("scrollTo")) {
                    null
                } else {
                    result.optInt("scrollTo", -1).takeIf { it >= 0 }
                }
            onMoveResult(nextFocus, scrollTo)
        }
    }

    private fun triggerFocused(field: String) {
        activity.phone.submit(request("focus")) { result ->
            val action = result?.optJSONObject(field)
            if (action != null) onNavigate(action)
        }
    }
}

private class FolderLocation(
    private val activity: Activity,
    onBack: () -> Boolean,
) {
    private val container = activity.findViewById<View>(R.id.location)
    private val path = activity.findViewById<TextView>(R.id.path)
    private val up = activity.findViewById<Button>(R.id.up)
    var canBack = false
        private set

    init {
        up.setOnClickListener { onBack() }
        container.show(false)
    }

    fun render(window: JSONObject?) {
        container.show(window != null)
        val current = window?.getString("path").orEmpty()
        val selected = window?.getInt("selected") ?: 0
        canBack = current.isNotEmpty() || selected > 0
        up.show(canBack)
        up.text =
            if (selected > 0) {
                activity.getString(R.string.clear_selection, selected)
            } else {
                activity.getString(R.string.parent)
            }
        path.text = current.ifEmpty { activity.getString(R.string.root) }
    }
}

internal class FolderBrowser(
    private val activity: Activity,
    private var restore: FolderPosition?,
) : AbsListView.OnScrollListener {
    private val files = activity.findViewById<ListView>(R.id.files)
    private val location = FolderLocation(activity, ::back)
    private val theme = activity.findViewById<Button>(R.id.theme)
    private val main = Handler(Looper.getMainLooper())
    private var generation = 0
    private var observing = false
    private var loading = false
    private var revision: String? = null
    private var entries: Entries? = null
    private var folder: String? = null
    private var rowHeight = 1
    private var lastViewportDp: Pair<Int, Int>? = null

    init {
        files.itemsCanFocus = false
        files.isFocusable = true
        files.isFocusableInTouchMode = false
        files.setOnKeyListener(
            FolderKeyboard(
                activity = activity,
                onMoveResult = { nextFocus, scrollTo ->
                    entries?.updateFocus(nextFocus)
                    if (scrollTo != null) {
                        files.setSelection(scrollTo)
                        if (!loading && entries?.covers(scrollTo, MIN_ROWS) == false) {
                            fetch(scrollTo, revision, forceReload = false)
                        }
                    }
                },
                onNavigate = ::navigate,
                onBack = ::back,
            ),
        )
        files.setOnScrollListener(this)
        files.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ ->
            val current = viewportDp(activity, files)
            if (entries != null && current != lastViewportDp && !loading) {
                lastViewportDp = current
                fetch(files.firstVisiblePosition.coerceAtLeast(0), revision, forceReload = false)
            }
        }
        val dark = activity.resources.configuration.isNightModeActive
        theme.setText(if (dark) R.string.light_theme else R.string.dark_theme)
        theme.setOnClickListener {
            val manager = activity.getSystemService(UiModeManager::class.java)
            manager.setApplicationNightMode(
                if (dark) UiModeManager.MODE_NIGHT_NO else UiModeManager.MODE_NIGHT_YES,
            )
        }
    }

    val position: FolderPosition?
        get() {
            val first = files.getChildAt(0)
            val currentPath = folder
            val version = revision
            return if (first != null && currentPath != null && version != null) {
                FolderPosition(currentPath, version, files.firstVisiblePosition, first.top)
            } else {
                restore
            }
        }

    fun back(): Boolean {
        if (location.canBack) navigate(JSONObject().put("type", "back"))
        return location.canBack
    }

    fun stop() {
        generation++
        loading = false
        observe(false)
    }

    fun observe(enabled: Boolean) {
        observing = enabled
        main.removeCallbacksAndMessages(null)
        if (enabled) poll()
    }

    private fun poll() {
        activity.phone.submit(request("changed")) { result ->
            if (observing) {
                if (result?.optBoolean("changed") == true) {
                    load()
                }
                main.removeCallbacksAndMessages(null)
                main.postDelayed(::poll, REFRESH_INTERVAL)
            }
        }
    }

    private fun navigate(action: JSONObject) {
        val current = ++generation
        loading = true
        val kind = action.getString("type")
        activity.phone.submit(command("session") { put("action", action) }) { response ->
            if (current == generation) {
                if (entries == null) {
                    load()
                } else if (response == null) {
                    Toast.makeText(activity, R.string.action_failed, Toast.LENGTH_SHORT).show()
                    fetch(files.firstVisiblePosition.coerceAtLeast(0), null, forceReload = true)
                } else if (kind in SELECTION_ACTIONS) {
                    fetch(files.firstVisiblePosition.coerceAtLeast(0), revision, forceReload = false)
                } else {
                    fetch(0, null, forceReload = true)
                }
            }
        }
    }

    fun load() {
        if (entries == null) {
            val current = ++generation
            activity.phone.submit(request("style")) { data ->
                if (current == generation) {
                    if (data == null) {
                        message(R.string.failed, R.string.retry, ::load)
                    } else {
                        val style = RowStyle(activity, data)
                        rowHeight = style.target
                        entries =
                            Entries(
                                style = style,
                                onAction = { itemPath, part, action ->
                                    activity.phone.submit(request("focus").put("path", itemPath).put("part", part)) {
                                        entries?.updateFocus(RowFocus.from(it?.optJSONObject("focus")))
                                    }
                                    navigate(action)
                                },
                                onFocusRequest = { itemPath, part ->
                                    activity.phone.submit(request("focus").put("path", itemPath).put("part", part)) {
                                        entries?.updateFocus(RowFocus.from(it?.optJSONObject("focus")))
                                    }
                                },
                            )
                        files.adapter = entries
                        theme.show(true)
                        lastViewportDp = viewportDp(activity, files)
                        fetch(restore?.first ?: 0, restore?.revision, forceReload = false)
                    }
                }
            }
        } else {
            fetch(files.firstVisiblePosition.coerceAtLeast(0), null, forceReload = true)
        }
    }

    private fun fetch(
        first: Int,
        expected: String?,
        forceReload: Boolean,
    ) {
        val current = ++generation
        loading = true
        val (widthDp, heightDp) = viewportDp(activity, files)
        val visible = maxOf(files.height / rowHeight.coerceAtLeast(1) + 2, MIN_ROWS)
        val fontScalePct = (activity.resources.configuration.fontScale * SCALE_PERCENT).roundToInt()
        val reduced = !ValueAnimator.areAnimatorsEnabled()
        val query =
            request("folder")
                .put("first", first.coerceAtLeast(0))
                .put("visible", visible)
                .put("revision", expected)
                .put("width", widthDp)
                .put("height", heightDp)
                .put("fontScalePct", fontScalePct)
                .put("reducedMotion", reduced)
                .put("forceReload", forceReload)
        activity.phone.submit(query) { result ->
            if (current == generation) {
                loading = false
                when {
                    result != null && !result.has("error") -> render(result, reduced)
                    expected != null -> fetch(first, null, forceReload = true)
                    else -> message(R.string.failed, R.string.retry, ::load, result)
                }
            }
        }
    }

    private fun render(
        window: JSONObject,
        reduced: Boolean,
    ) {
        location.render(window)
        val current = window.getString("path")
        revision = window.getString("revision")
        entries?.update(window, reduced)
        entries?.rowHeightPx?.takeIf { it > 0 }?.let { rowHeight = it }
        val saved = restore
        restore = null
        val scrollTo = if (window.isNull("scrollTo")) null else window.optInt("scrollTo", -1).takeIf { it >= 0 }
        when {
            saved != null && saved.path == current && saved.revision == revision -> {
                files.setSelectionFromTop(saved.first, saved.top)
            }
            folder != current -> {
                files.setSelection(0)
            }
            scrollTo != null -> {
                files.setSelection(scrollTo)
            }
        }
        folder = current
        activity.findViewById<View>(R.id.message).show(window.getInt("total") == 0)
        activity.findViewById<TextView>(R.id.info).setText(R.string.empty)
        activity.findViewById<View>(R.id.resolve).show(false)
    }

    override fun onScroll(
        view: AbsListView,
        first: Int,
        visible: Int,
        total: Int,
    ) {
        val expected = revision ?: return
        if (!loading && visible > 0 && entries?.covers(first, visible + visible / 2) == false) {
            fetch(first, expected, forceReload = false)
        }
    }

    override fun onScrollStateChanged(
        view: AbsListView,
        state: Int,
    ) = Unit

    fun message(
        label: Int,
        action: Int,
        resolve: () -> Unit,
        window: JSONObject? = null,
    ) {
        location.render(window)
        revision = null
        restore = null
        entries = null
        files.adapter = null
        activity.findViewById<View>(R.id.message).show(true)
        activity.findViewById<TextView>(R.id.info).setText(label)
        activity.findViewById<Button>(R.id.resolve).apply {
            show(true)
            setText(action)
            setOnClickListener { resolve() }
        }
    }

    private companion object {
        const val REFRESH_INTERVAL = 1000L
        const val MIN_ROWS = 16
        const val SCALE_PERCENT = 100f
        val SELECTION_ACTIONS =
            setOf("toggle_selection", "select_only", "select_many", "select_all", "clear_selection")
    }
}
