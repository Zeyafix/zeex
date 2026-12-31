package com.zeex.app

internal enum class SettingsCategory {
    Appearance,
    FilesAndAssociations,
    ThumbnailCache,
    UpdatesAndAbout,
}

internal enum class SettingsDestination {
    General,
    PcAccess,
}

internal data class SettingsOverlaySnapshot(
    val settingsOpen: Boolean = false,
    val settingsCategory: SettingsCategory? = null,
    val pcAccessOpen: Boolean = false,
    val qrScannerOpen: Boolean = false,
)

internal enum class SettingsBackResult {
    NotHandled,
    ReturnedToSettingsHub,
    ReturnedToPcAccess,
    ClosedToPrevious,
}

internal class SettingsOverlayRouter {
    var settingsOpen: Boolean = false
        private set

    var settingsCategory: SettingsCategory? = null
        private set

    var pcAccessOpen: Boolean = false
        private set

    var qrScannerOpen: Boolean = false
        private set

    val anyOpen: Boolean
        get() = settingsOpen || pcAccessOpen || qrScannerOpen

    val pcAccessObscured: Boolean
        get() = pcAccessOpen && qrScannerOpen

    fun open(destination: SettingsDestination) {
        when (destination) {
            SettingsDestination.General -> {
                settingsOpen = true
                settingsCategory = null
                pcAccessOpen = false
                qrScannerOpen = false
            }
            SettingsDestination.PcAccess -> {
                settingsOpen = false
                settingsCategory = null
                pcAccessOpen = true
                qrScannerOpen = false
            }
        }
    }

    fun openCategory(category: SettingsCategory?) {
        settingsOpen = true
        settingsCategory = category
        pcAccessOpen = false
        qrScannerOpen = false
    }

    fun openQrScanner() {
        settingsOpen = false
        settingsCategory = null
        pcAccessOpen = true
        qrScannerOpen = true
    }

    fun markClosed(screen: SettingsScreenKind): Boolean {
        when (screen) {
            SettingsScreenKind.Settings -> {
                settingsOpen = false
                settingsCategory = null
            }
            SettingsScreenKind.PcAccess -> {
                pcAccessOpen = false
                qrScannerOpen = false
            }
            SettingsScreenKind.QrScanner -> qrScannerOpen = false
        }
        return !anyOpen
    }

    fun handleBack(): SettingsBackResult =
        when {
            qrScannerOpen -> {
                qrScannerOpen = false
                SettingsBackResult.ReturnedToPcAccess
            }
            pcAccessOpen -> {
                pcAccessOpen = false
                SettingsBackResult.ClosedToPrevious
            }
            settingsOpen && settingsCategory != null -> {
                settingsCategory = null
                SettingsBackResult.ReturnedToSettingsHub
            }
            settingsOpen -> {
                settingsOpen = false
                SettingsBackResult.ClosedToPrevious
            }
            else -> SettingsBackResult.NotHandled
        }

    fun restore(snapshot: SettingsOverlaySnapshot) {
        when {
            snapshot.pcAccessOpen || snapshot.qrScannerOpen -> {
                settingsOpen = false
                settingsCategory = null
                pcAccessOpen = true
                qrScannerOpen = snapshot.qrScannerOpen
            }
            snapshot.settingsOpen -> {
                settingsOpen = true
                settingsCategory = snapshot.settingsCategory
                pcAccessOpen = false
                qrScannerOpen = false
            }
            else -> clear()
        }
    }

    fun clear() {
        settingsOpen = false
        settingsCategory = null
        pcAccessOpen = false
        qrScannerOpen = false
    }

    fun snapshot(): SettingsOverlaySnapshot =
        SettingsOverlaySnapshot(
            settingsOpen = settingsOpen,
            settingsCategory = if (settingsOpen) settingsCategory else null,
            pcAccessOpen = pcAccessOpen,
            qrScannerOpen = qrScannerOpen,
        )
}

internal enum class SettingsScreenKind {
    Settings,
    PcAccess,
    QrScanner,
}
