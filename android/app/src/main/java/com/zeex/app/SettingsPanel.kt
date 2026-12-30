package com.zeex.app

import android.app.Activity
import android.app.AlertDialog
import android.app.UiModeManager
import android.view.LayoutInflater
import android.view.View
import android.widget.Button
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Switch
import android.widget.TextView
import android.widget.Toast

private class GeneralSettingsDialogs(
    private val activity: Activity,
) {
    private var active: AlertDialog? = null

    fun dismiss() {
        active?.dismiss()
        active = null
    }

    fun confirmResetAllAssociations(
        count: Int,
        onConfirm: () -> Unit,
    ) {
        dismiss()
        active =
            AlertDialog
                .Builder(activity)
                .setTitle(R.string.reset_all_associations)
                .setMessage(activity.getString(R.string.reset_all_associations_confirm, count))
                .setPositiveButton(R.string.reset_all_associations) { _, _ -> onConfirm() }
                .setNegativeButton(R.string.cancel_action, null)
                .show()
    }
}

private class FileAssociationsSection(
    private val activity: Activity,
    private val dialogs: GeneralSettingsDialogs,
    private val coordinator: FileOpenCoordinator,
) {
    private val header: TextView = activity.findViewById(R.id.settings_associations_header)
    private val resetAllButton: Button = activity.findViewById(R.id.settings_associations_reset_all)
    private val listContainer: LinearLayout = activity.findViewById(R.id.settings_associations_list)
    private val emptyView: TextView = activity.findViewById(R.id.settings_associations_empty)

    init {
        resetAllButton.setOnClickListener {
            val count = coordinator.store.listAll().size
            if (count > 0) {
                dialogs.confirmResetAllAssociations(count) {
                    coordinator.store.clear()
                    Toast.makeText(activity, R.string.all_associations_reset_done, Toast.LENGTH_SHORT).show()
                    coordinator.notifyAssociationsChanged()
                    render()
                }
            }
        }
    }

    fun render() {
        val items = coordinator.store.listAll()
        header.text =
            if (items.isEmpty()) {
                activity.getString(R.string.settings_file_associations)
            } else {
                activity.getString(R.string.settings_file_associations_count, items.size)
            }
        resetAllButton.show(items.isNotEmpty())
        emptyView.show(items.isEmpty())
        listContainer.removeAllViews()
        val inflater = LayoutInflater.from(activity)
        for (item in items) {
            val row = inflater.inflate(R.layout.file_association_item, listContainer, false)
            bindRow(row, item)
            listContainer.addView(row)
        }
    }

    private fun bindRow(
        row: View,
        item: SavedOpenAssociation,
    ) {
        row.findViewById<TextView>(R.id.assoc_type_key).text = item.typeKey
        val handlerLabel =
            when (val handler = item.handler) {
                SavedOpenHandler.ZeexTextEditor -> activity.getString(R.string.zeex_text_editor_name)
                is SavedOpenHandler.ExternalApp -> handler.displayName
            }
        row.findViewById<TextView>(R.id.assoc_handler_label).text = handlerLabel
        val iconView = row.findViewById<ImageView>(R.id.assoc_handler_icon)
        val iconKey = iconKeyForSavedHandler(item.handler)
        val iconBitmap = coordinator.appIcons.getOrSchedule(iconKey) { render() }
        if (iconBitmap != null) {
            iconView.setImageBitmap(iconBitmap)
        } else {
            iconView.setImageResource(android.R.drawable.sym_def_app_icon)
        }
        row.findViewById<Button>(R.id.assoc_change).apply {
            contentDescription = activity.getString(R.string.change_association_for, item.typeKey)
            setOnClickListener { coordinator.showChangeDialog(item.typeKey) }
        }
        row.findViewById<Button>(R.id.assoc_reset).apply {
            contentDescription = activity.getString(R.string.reset_association_for, item.typeKey)
            setOnClickListener {
                coordinator.store.remove(item.typeKey)
                val msg = activity.getString(R.string.association_reset_done, item.typeKey)
                Toast.makeText(activity, msg, Toast.LENGTH_SHORT).show()
                coordinator.notifyAssociationsChanged()
                render()
            }
        }
    }
}

internal class SettingsPanel(
    private val activity: Activity,
    fileOpen: FileOpenCoordinator,
    private val onVisibilityChanged: (Boolean) -> Unit,
) {
    private val panel: View = activity.findViewById(R.id.settings_panel)
    private val scroll: ScrollView = activity.findViewById(R.id.settings_scroll)
    private val backSlot: FrameLayout = activity.findViewById(R.id.settings_back_slot)
    private val darkThemeSwitch: Switch = activity.findViewById(R.id.settings_dark_theme)
    private val dialogs = GeneralSettingsDialogs(activity)
    private val updates = AppUpdaterSection(activity)
    private val associations = FileAssociationsSection(activity, dialogs, fileOpen)
    private val thumbnailCache = ThumbnailCacheSection(activity)

    private var binding = false
    private var openState = false

    val isOpen: Boolean
        get() = openState

    init {
        bindThemeSwitch()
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
                onPress = { handleBack() },
            ),
        )
    }

    fun open() {
        val wasOpen = openState
        openState = true
        panel.show(true)
        if (!wasOpen) {
            onVisibilityChanged(true)
            associations.render()
        }
        updates.sync()
        thumbnailCache.refresh()
        scroll.post { scroll.scrollTo(0, 0) }
    }

    fun closeSilently() {
        if (!openState) return
        dialogs.dismiss()
        thumbnailCache.dismissDialogs()
        openState = false
        panel.show(false)
    }

    fun handleBack(): Boolean {
        if (!openState) return false
        dialogs.dismiss()
        thumbnailCache.dismissDialogs()
        openState = false
        panel.show(false)
        onVisibilityChanged(false)
        return true
    }

    fun onResume() {
        updates.sync()
        if (openState) {
            thumbnailCache.refresh()
        }
    }

    fun release() {
        dialogs.dismiss()
        thumbnailCache.dismissDialogs()
        updates.release()
        openState = false
        panel.show(false)
    }

    fun refreshAssociations() {
        if (isOpen) associations.render()
    }

    private fun bindThemeSwitch() {
        val dark = activity.resources.configuration.isNightModeActive
        binding = true
        darkThemeSwitch.isChecked = dark
        binding = false
        darkThemeSwitch.setOnCheckedChangeListener { view, checked ->
            if (!binding && view.isShown) {
                val manager = activity.getSystemService(UiModeManager::class.java)
                manager.setApplicationNightMode(
                    if (checked) UiModeManager.MODE_NIGHT_YES else UiModeManager.MODE_NIGHT_NO,
                )
            }
        }
    }
}
