package com.zeex.app

import android.app.Activity
import android.app.AlertDialog
import android.app.UiModeManager
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.view.LayoutInflater
import android.view.View
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.Button
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Switch
import android.widget.TextView
import android.widget.Toast

private const val GLYPH_STROKE_WIDTH = 2f
private const val HALF_DIVISOR = 2f
private const val BUTTON_CLASS_NAME = "android.widget.Button"

private fun settingsTitleRes(category: SettingsCategory?): Int =
    when (category) {
        null -> R.string.settings_title
        SettingsCategory.Appearance -> R.string.settings_appearance
        SettingsCategory.FilesAndAssociations -> R.string.settings_files_section
        SettingsCategory.ThumbnailCache -> R.string.settings_thumbnail_cache_section
        SettingsCategory.UpdatesAndAbout -> R.string.settings_updates_section
    }

private fun settingsBackLabel(
    activity: Activity,
    category: SettingsCategory?,
): String = activity.getString(if (category == null) R.string.back_to_folder else R.string.back_to_settings)

private class SettingsGlyphView(
    context: Context,
    private val style: RowStyle,
    private val strokes: List<Path>,
    tintColor: Int,
) : View(context) {
    private val paint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = tintColor
            this.style = Paint.Style.STROKE
            strokeWidth = GLYPH_STROKE_WIDTH
            strokeJoin = Paint.Join.ROUND
            strokeCap = Paint.Cap.ROUND
        }

    init {
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    override fun onDraw(canvas: Canvas) {
        if (strokes.isEmpty() || width <= 0 || height <= 0) return
        val iconSize = style.icon.coerceAtLeast(1f)
        val drawScale = minOf(width.toFloat(), height.toFloat()) / iconSize
        val half = iconSize / HALF_DIVISOR
        canvas.save()
        canvas.translate(width / HALF_DIVISOR, height / HALF_DIVISOR)
        canvas.scale(drawScale, drawScale)
        canvas.translate(-half, -half)
        for (path in strokes) {
            canvas.drawPath(path, paint)
        }
        canvas.restore()
    }
}

private data class SettingsCategoryRow(
    val category: SettingsCategory,
    val titleRes: Int,
    val iconKey: String,
    val container: View,
    val iconSlot: FrameLayout,
    val summaryView: TextView,
    val chevronSlot: FrameLayout,
)

private class SettingsHubView(
    private val activity: Activity,
    onSelectCategory: (SettingsCategory) -> Unit,
) {
    private val buttonDelegate =
        object : View.AccessibilityDelegate() {
            override fun onInitializeAccessibilityNodeInfo(
                host: View,
                info: AccessibilityNodeInfo,
            ) {
                super.onInitializeAccessibilityNodeInfo(host, info)
                info.className = BUTTON_CLASS_NAME
            }
        }

    private val rows: List<SettingsCategoryRow> =
        listOf(
            buildRow(
                category = SettingsCategory.Appearance,
                titleRes = R.string.settings_appearance,
                iconKey = if (activity.resources.configuration.isNightModeActive) "sun" else "moon",
                containerId = R.id.settings_nav_appearance,
                iconId = R.id.settings_nav_appearance_icon,
                summaryId = R.id.settings_nav_appearance_summary,
                chevronId = R.id.settings_nav_appearance_chevron,
            ),
            buildRow(
                category = SettingsCategory.FilesAndAssociations,
                titleRes = R.string.settings_files_section,
                iconKey = "file_text",
                containerId = R.id.settings_nav_files,
                iconId = R.id.settings_nav_files_icon,
                summaryId = R.id.settings_nav_files_summary,
                chevronId = R.id.settings_nav_files_chevron,
            ),
            buildRow(
                category = SettingsCategory.ThumbnailCache,
                titleRes = R.string.settings_thumbnail_cache_section,
                iconKey = "image",
                containerId = R.id.settings_nav_thumb_cache,
                iconId = R.id.settings_nav_thumb_cache_icon,
                summaryId = R.id.settings_nav_thumb_cache_summary,
                chevronId = R.id.settings_nav_thumb_cache_chevron,
            ),
            buildRow(
                category = SettingsCategory.UpdatesAndAbout,
                titleRes = R.string.settings_updates_section,
                iconKey = "download",
                containerId = R.id.settings_nav_updates,
                iconId = R.id.settings_nav_updates_icon,
                summaryId = R.id.settings_nav_updates_summary,
                chevronId = R.id.settings_nav_updates_chevron,
            ),
        )

    init {
        for (row in rows) {
            row.container.accessibilityDelegate = buttonDelegate
            row.container.setOnClickListener { onSelectCategory(row.category) }
        }
    }

    fun applyStyle(style: RowStyle) {
        val chevronStrokes = style.actionIcons["chevron_right"].orEmpty()
        for (row in rows) {
            row.iconSlot.removeAllViews()
            row.iconSlot.addView(
                SettingsGlyphView(
                    context = activity,
                    style = style,
                    strokes = style.actionIcons[row.iconKey].orEmpty(),
                    tintColor = style.folderColor,
                ),
            )
            row.chevronSlot.removeAllViews()
            row.chevronSlot.addView(
                SettingsGlyphView(
                    context = activity,
                    style = style,
                    strokes = chevronStrokes,
                    tintColor = style.muted,
                ),
            )
        }
    }

    fun updateSummaries(
        appearanceSummary: String,
        filesSummary: String,
        thumbCacheSummary: String,
        updatesSummary: String,
    ) {
        for (row in rows) {
            val summary =
                when (row.category) {
                    SettingsCategory.Appearance -> appearanceSummary
                    SettingsCategory.FilesAndAssociations -> filesSummary
                    SettingsCategory.ThumbnailCache -> thumbCacheSummary
                    SettingsCategory.UpdatesAndAbout -> updatesSummary
                }
            row.summaryView.text = summary
            val title = activity.getString(row.titleRes)
            row.container.contentDescription = "$title. $summary"
        }
    }

    @Suppress("LongParameterList")
    private fun buildRow(
        category: SettingsCategory,
        titleRes: Int,
        iconKey: String,
        containerId: Int,
        iconId: Int,
        summaryId: Int,
        chevronId: Int,
    ): SettingsCategoryRow =
        SettingsCategoryRow(
            category = category,
            titleRes = titleRes,
            iconKey = iconKey,
            container = activity.findViewById(containerId),
            iconSlot = activity.findViewById(iconId),
            summaryView = activity.findViewById(summaryId),
            chevronSlot = activity.findViewById(chevronId),
        )
}

private class AppearanceSection(
    private val activity: Activity,
) {
    private val darkThemeSwitch: Switch = activity.findViewById(R.id.settings_dark_theme)
    private var binding = false

    init {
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

    fun summaryText(): String =
        activity.getString(
            if (activity.resources.configuration.isNightModeActive) {
                R.string.dark_theme
            } else {
                R.string.light_theme
            },
        )
}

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
    private val onSummaryChanged: () -> Unit,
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

    fun summaryText(): String =
        when (val count = coordinator.store.listAll().size) {
            0 -> activity.getString(R.string.no_saved_file_associations)
            1 -> activity.getString(R.string.settings_file_associations_summary_one)
            else -> activity.getString(R.string.settings_file_associations_summary_many, count)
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
        onSummaryChanged()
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
    private val onCategoryChanged: (SettingsCategory?) -> Unit,
    private val onVisibilityChanged: (Boolean) -> Unit,
) {
    private val panel: View = activity.findViewById(R.id.settings_panel)
    private val scroll: ScrollView = activity.findViewById(R.id.settings_scroll)
    private val backSlot: FrameLayout = activity.findViewById(R.id.settings_back_slot)
    private val headingView: TextView = activity.findViewById(R.id.settings_heading)
    private val hubPage: View = activity.findViewById(R.id.settings_hub_page)
    private val appearancePage: View = activity.findViewById(R.id.settings_appearance_page)
    private val filesPage: View = activity.findViewById(R.id.settings_files_page)
    private val thumbCachePage: View = activity.findViewById(R.id.settings_thumb_cache_page)
    private val updatesPage: View = activity.findViewById(R.id.settings_updates_page)
    private val dialogs = GeneralSettingsDialogs(activity)
    private val appearance = AppearanceSection(activity)
    private val hub = SettingsHubView(activity) { category -> showCategory(category, notifyRouter = true) }
    private lateinit var updates: AppUpdaterSection
    private lateinit var associations: FileAssociationsSection
    private lateinit var thumbnailCache: ThumbnailCacheSection
    private var backButton: ActionIconButton? = null

    private var openState = false
    private var activeCategory: SettingsCategory? = null

    val isOpen: Boolean
        get() = openState

    init {
        updates = AppUpdaterSection(activity, ::refreshHubSummaries)
        associations = FileAssociationsSection(activity, dialogs, fileOpen, ::refreshHubSummaries)
        thumbnailCache = ThumbnailCacheSection(activity, ::refreshHubSummaries)
        renderPage()
    }

    fun applyStyle(style: RowStyle) {
        val button =
            ActionIconButton(
                context = activity,
                style = style,
                strokes = style.actionIcons["arrow_left"].orEmpty(),
                tintColor = style.ink,
                label = settingsBackLabel(activity, activeCategory),
                onPress = { handleBack() },
            )
        backButton = button
        backSlot.removeAllViews()
        backSlot.addView(button)
        hub.applyStyle(style)
        refreshHubSummaries()
    }

    fun open(category: SettingsCategory? = null) {
        val wasOpen = openState
        openState = true
        activeCategory = category
        panel.show(true)
        if (!wasOpen) {
            onVisibilityChanged(true)
        }
        associations.render()
        updates.sync()
        thumbnailCache.refresh()
        renderPage()
        scroll.post { scroll.scrollTo(0, 0) }
    }

    fun closeSilently() {
        if (!openState) return
        dismissAllDialogs()
        openState = false
        activeCategory = null
        panel.show(false)
    }

    fun handleBack(): Boolean {
        if (!openState) return false
        dismissAllDialogs()
        if (activeCategory != null) {
            showCategory(null, notifyRouter = true)
        } else {
            openState = false
            panel.show(false)
            onVisibilityChanged(false)
        }
        return true
    }

    fun onResume() {
        updates.sync()
        if (openState) {
            thumbnailCache.refresh()
            refreshHubSummaries()
        }
    }

    fun release() {
        dismissAllDialogs()
        updates.release()
        openState = false
        activeCategory = null
        panel.show(false)
    }

    fun refreshAssociations() {
        if (isOpen) associations.render()
    }

    private fun showCategory(
        category: SettingsCategory?,
        notifyRouter: Boolean,
    ) {
        dismissAllDialogs()
        activeCategory = category
        if (notifyRouter) {
            onCategoryChanged(category)
        }
        when (category) {
            SettingsCategory.FilesAndAssociations -> associations.render()
            SettingsCategory.ThumbnailCache -> thumbnailCache.refresh()
            SettingsCategory.UpdatesAndAbout -> updates.sync()
            SettingsCategory.Appearance, null -> Unit
        }
        renderPage()
        scroll.post { scroll.scrollTo(0, 0) }
    }

    private fun renderPage() {
        val category = activeCategory
        headingView.setText(settingsTitleRes(category))
        backButton?.setLabel(settingsBackLabel(activity, category))
        hubPage.show(category == null)
        appearancePage.show(category == SettingsCategory.Appearance)
        filesPage.show(category == SettingsCategory.FilesAndAssociations)
        thumbCachePage.show(category == SettingsCategory.ThumbnailCache)
        updatesPage.show(category == SettingsCategory.UpdatesAndAbout)
        refreshHubSummaries()
    }

    private fun refreshHubSummaries() {
        if (!::updates.isInitialized || !::associations.isInitialized || !::thumbnailCache.isInitialized) return
        hub.updateSummaries(
            appearanceSummary = appearance.summaryText(),
            filesSummary = associations.summaryText(),
            thumbCacheSummary = thumbnailCache.summaryText(),
            updatesSummary = updates.summaryText,
        )
    }

    private fun dismissAllDialogs() {
        dialogs.dismiss()
        thumbnailCache.dismissDialogs()
        updates.dismissDialogs()
    }
}
