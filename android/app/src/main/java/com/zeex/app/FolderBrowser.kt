package com.zeex.app

import android.app.Activity
import android.app.UiModeManager
import android.os.Handler
import android.os.Looper
import android.view.View
import android.widget.AbsListView
import android.widget.Button
import android.widget.ListView
import android.widget.TextView
import android.widget.Toast
import org.json.JSONObject

internal fun View.show(visible: Boolean) {
    visibility = if (visible) View.VISIBLE else View.GONE
}

internal data class FolderPosition(
    val path: String,
    val revision: String,
    val first: Int,
    val top: Int,
)

internal class FolderBrowser(
    private val activity: Activity,
    private var restore: FolderPosition?,
) : AbsListView.OnScrollListener {
    private val files = activity.findViewById<ListView>(R.id.files)
    private val path = activity.findViewById<TextView>(R.id.path)
    private val up = activity.findViewById<Button>(R.id.up)
    private val theme = activity.findViewById<Button>(R.id.theme)
    private val main = Handler(Looper.getMainLooper())
    private var generation = 0
    private var observing = false
    private var loading = false
    private var canBack = false
    private var revision: String? = null
    private var entries: Entries? = null
    private var folder: String? = null
    private var rowHeight = 1

    init {
        up.setOnClickListener { back() }
        files.itemsCanFocus = true
        files.setOnScrollListener(this)
        val dark = activity.resources.configuration.isNightModeActive
        theme.setText(if (dark) R.string.light_theme else R.string.dark_theme)
        theme.setOnClickListener {
            val manager = activity.getSystemService(UiModeManager::class.java)
            manager.setApplicationNightMode(if (dark) UiModeManager.MODE_NIGHT_NO else UiModeManager.MODE_NIGHT_YES)
        }
    }

    val position: FolderPosition?
        get() {
            val first = files.getChildAt(0)
            val path = folder
            val version = revision
            return if (first != null && path != null && version != null) {
                FolderPosition(path, version, files.firstVisiblePosition, first.top)
            } else {
                restore
            }
        }

    fun back(): Boolean {
        if (canBack) navigate(JSONObject().put("type", "back"))
        return canBack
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
                if (result?.optBoolean("changed") == true) load()
                main.removeCallbacksAndMessages(null)
                main.postDelayed(::poll, REFRESH_INTERVAL)
            }
        }
    }

    private fun navigate(action: JSONObject) {
        val current = ++generation
        loading = true
        activity.phone.submit(command("session") { put("action", action) }) { response ->
            if (current == generation) {
                if (response == null) Toast.makeText(activity, R.string.action_failed, Toast.LENGTH_SHORT).show()
                if (action.getString("type") == "toggle_selection") {
                    fetch(files.firstVisiblePosition.coerceAtLeast(0), revision)
                } else {
                    load()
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
                        entries = Entries(style, ::navigate)
                        files.adapter = entries
                        theme.show(true)
                        fetch(restore?.first ?: 0, restore?.revision)
                    }
                }
            }
        } else {
            fetch(0, null)
        }
    }

    private fun fetch(
        first: Int,
        expected: String?,
    ) {
        val current = ++generation
        loading = true
        val visible = maxOf(files.height / rowHeight + 2, MIN_ROWS)
        val query = request("folder").put("first", first).put("visible", visible).put("revision", expected)
        activity.phone.submit(query) { result ->
            if (current == generation) {
                loading = false
                when {
                    result != null -> render(result)
                    expected != null -> load()
                    else -> message(R.string.failed, R.string.retry, ::load)
                }
            }
        }
    }

    private fun render(window: JSONObject) {
        val current = window.getString("path")
        val selected = window.getInt("selected")
        revision = window.getString("revision")
        canBack = current.isNotEmpty() || selected > 0
        activity.findViewById<View>(R.id.location).show(true)
        up.show(canBack)
        up.text =
            if (selected > 0) {
                activity.getString(R.string.clear_selection, selected)
            } else {
                activity.getString(R.string.parent)
            }
        path.text = current.ifEmpty { activity.getString(R.string.root) }
        entries?.update(window)
        val saved = restore
        restore = null
        if (saved != null && saved.path == current && saved.revision == revision) {
            files.setSelectionFromTop(saved.first, saved.top)
        } else if (folder != current) {
            files.setSelection(0)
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
        if (!loading && visible > 0 && entries?.covers(first, visible + MIN_ROWS / 2) == false) {
            fetch(first, expected)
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
    ) {
        canBack = false
        revision = null
        entries = null
        files.adapter = null
        activity.findViewById<View>(R.id.location).show(false)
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
    }
}
