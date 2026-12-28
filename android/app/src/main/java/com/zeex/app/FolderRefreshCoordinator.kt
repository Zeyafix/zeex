package com.zeex.app

import android.app.Activity

internal enum class FolderRefreshAction {
    NONE,
    RELOAD,
    CHECK_CHANGED,
}

internal data class FolderVisibilityTransition(
    val observePcAccess: Boolean,
    val pollImmediately: Boolean,
    val refresh: FolderRefreshAction,
)

internal class FolderRefreshCoordinator {
    private var overlayOpen = false
    private var pcAccessActive = false

    fun onOverlayChanged(
        open: Boolean,
        refreshFolder: Boolean,
        storageAllowed: Boolean,
        pcAccessEnabled: Boolean,
    ): FolderVisibilityTransition {
        val wasOpen = overlayOpen
        overlayOpen = open
        pcAccessActive = pcAccessEnabled
        val observe = !open && storageAllowed && pcAccessEnabled
        val refresh =
            when {
                open || !storageAllowed -> FolderRefreshAction.NONE
                refreshFolder -> FolderRefreshAction.RELOAD
                wasOpen -> FolderRefreshAction.CHECK_CHANGED
                else -> FolderRefreshAction.NONE
            }
        return FolderVisibilityTransition(
            observePcAccess = observe,
            pollImmediately = observe && refresh == FolderRefreshAction.NONE,
            refresh = refresh,
        )
    }

    fun onAccessChanged(
        overlayOpen: Boolean,
        storageAllowed: Boolean,
        pcAccessEnabled: Boolean,
    ): FolderVisibilityTransition {
        val wasActive = pcAccessActive
        this.overlayOpen = overlayOpen
        pcAccessActive = pcAccessEnabled
        val visibleWithStorage = !overlayOpen && storageAllowed
        val observe = visibleWithStorage && pcAccessEnabled
        val stoppedWhileVisible = visibleWithStorage && wasActive && !pcAccessEnabled
        val refresh = if (stoppedWhileVisible) FolderRefreshAction.CHECK_CHANGED else FolderRefreshAction.NONE
        return FolderVisibilityTransition(
            observePcAccess = observe,
            pollImmediately = observe,
            refresh = refresh,
        )
    }

    fun reset() {
        overlayOpen = false
        pcAccessActive = false
    }
}

internal fun applyFolderRefresh(
    activity: Activity,
    browser: FolderBrowser,
    transition: FolderVisibilityTransition,
) {
    browser.observe(transition.observePcAccess, immediate = transition.pollImmediately)
    when (transition.refresh) {
        FolderRefreshAction.RELOAD -> browser.load()
        FolderRefreshAction.CHECK_CHANGED ->
            activity.phone.submit(request("changed")) { result ->
                if (result?.optBoolean("changed") == true) {
                    browser.load()
                }
            }
        FolderRefreshAction.NONE -> Unit
    }
}
