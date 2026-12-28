package com.zeex.app

internal enum class SettingsDestination {
    General,
    PcAccess,
}

internal data class SettingsOverlaySnapshot(
    val settingsOpen: Boolean = false,
    val pcAccessOpen: Boolean = false,
    val qrScannerOpen: Boolean = false,
)

internal enum class SettingsBackResult {
    NotHandled,
    ReturnedToPcAccess,
    ClosedToPrevious,
}

internal class SettingsOverlayRouter {
    var settingsOpen: Boolean = false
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
                pcAccessOpen = false
                qrScannerOpen = false
            }
            SettingsDestination.PcAccess -> {
                settingsOpen = false
                pcAccessOpen = true
                qrScannerOpen = false
            }
        }
    }

    fun openQrScanner() {
        settingsOpen = false
        pcAccessOpen = true
        qrScannerOpen = true
    }

    fun markClosed(screen: SettingsScreenKind): Boolean {
        when (screen) {
            SettingsScreenKind.Settings -> settingsOpen = false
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
                pcAccessOpen = true
                qrScannerOpen = snapshot.qrScannerOpen
            }
            snapshot.settingsOpen -> {
                settingsOpen = true
                pcAccessOpen = false
                qrScannerOpen = false
            }
            else -> clear()
        }
    }

    fun clear() {
        settingsOpen = false
        pcAccessOpen = false
        qrScannerOpen = false
    }

    fun snapshot(): SettingsOverlaySnapshot =
        SettingsOverlaySnapshot(
            settingsOpen = settingsOpen,
            pcAccessOpen = pcAccessOpen,
            qrScannerOpen = qrScannerOpen,
        )
}

internal enum class SettingsScreenKind {
    Settings,
    PcAccess,
    QrScanner,
}
