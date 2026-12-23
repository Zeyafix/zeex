package com.zeex.app

import android.app.Activity
import android.os.Handler
import android.os.Looper
import android.view.View
import android.view.ViewGroup
import android.widget.BaseAdapter
import android.widget.Button
import android.widget.ListView
import android.widget.TextView
import org.json.JSONArray
import org.json.JSONObject

internal fun View.show(visible: Boolean) {
    visibility = if (visible) View.VISIBLE else View.GONE
}

private class Entries(
    private val activity: Activity,
    private val entries: JSONArray,
) : BaseAdapter() {
    override fun getCount() = entries.length()

    override fun getItem(position: Int): JSONObject = entries.getJSONObject(position)

    override fun getItemId(position: Int) = position.toLong()

    override fun areAllItemsEnabled() = false

    override fun isEnabled(position: Int) = getItem(position).getString("kind") == "directory"

    override fun getView(
        position: Int,
        convertView: View?,
        parent: ViewGroup,
    ): View {
        val row =
            convertView as? TextView ?: checkNotNull(
                activity.layoutInflater.inflate(R.layout.entry, parent, false) as? TextView,
            )
        val folder = isEnabled(position)
        val icon = if (folder) R.drawable.ic_folder else R.drawable.ic_file
        val label = if (folder) R.string.folder_label else R.string.file_label
        row.text = getItem(position).getString("name")
        row.contentDescription = activity.getString(label, row.text)
        row.setCompoundDrawablesRelativeWithIntrinsicBounds(icon, 0, 0, 0)
        return row
    }
}

internal class FolderBrowser(
    private val activity: Activity,
) {
    private val files = activity.findViewById<ListView>(R.id.files)
    private val path = activity.findViewById<TextView>(R.id.path)
    private val up = activity.findViewById<Button>(R.id.up)
    private val previous = activity.findViewById<Button>(R.id.previous)
    private val next = activity.findViewById<Button>(R.id.next)
    private val main = Handler(Looper.getMainLooper())
    private var generation = 0
    private var observing = false
    private var inFolder = false

    init {
        up.setOnClickListener { back() }
        files.setOnItemClickListener { _, _, index, _ ->
            val entry = files.getItemAtPosition(index) as? JSONObject
            entry?.let { navigate(JSONObject().put("type", "navigate_to").put("path", it.getString("relativePath"))) }
        }
    }

    fun back(): Boolean {
        if (inFolder) navigate(JSONObject().put("type", "back"))
        return inFolder
    }

    fun stop() {
        generation++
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
        activity.phone.submit(command("session") { put("action", action) }) {
            if (current == generation) load()
        }
    }

    fun load(
        offset: Int = 0,
        revision: String? = null,
    ) {
        val current = ++generation
        activity.phone.submit(request("folder").put("offset", offset).put("revision", revision)) { result ->
            if (current == generation) {
                when {
                    result != null -> render(result)
                    revision != null -> load()
                    else -> message(R.string.failed, R.string.retry) { load() }
                }
            }
        }
    }

    private fun render(result: JSONObject) {
        val page = result.getJSONObject("page")
        val entries = page.getJSONArray("entries")
        val folder = result.getString("path")
        inFolder = folder.isNotEmpty()
        activity.findViewById<View>(R.id.location).show(true)
        up.show(inFolder)
        path.text = folder.ifEmpty { activity.getString(R.string.root) }
        files.adapter = Entries(activity, entries)
        activity.findViewById<View>(R.id.message).show(entries.length() == 0)
        activity.findViewById<TextView>(R.id.info).setText(R.string.empty)
        activity.findViewById<View>(R.id.resolve).show(false)
        paging(page, entries.length(), result.getInt("previous"))
    }

    private fun paging(
        page: JSONObject,
        size: Int,
        previousOffset: Int,
    ) {
        val offset = page.getInt("offset")
        val total = page.getInt("total")
        val revision = page.getString("revision")
        activity.findViewById<View>(R.id.paging).show(total > size)
        previous.show(offset > 0)
        previous.setOnClickListener { load(previousOffset, revision) }
        next.show(!page.isNull("nextOffset"))
        next.setOnClickListener { load(page.getInt("nextOffset"), revision) }
        activity.findViewById<TextView>(R.id.range).text =
            activity.getString(R.string.range, offset + 1, offset + size, total)
    }

    fun message(
        label: Int,
        action: Int,
        resolve: () -> Unit,
    ) {
        inFolder = false
        files.adapter = null
        activity.findViewById<View>(R.id.location).show(false)
        activity.findViewById<View>(R.id.paging).show(false)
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
    }
}
