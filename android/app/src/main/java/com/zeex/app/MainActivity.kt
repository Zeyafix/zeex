package com.zeex.app

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import com.zeex.core.uniffi.ZeexCoreRuntime
import com.zeex.core.uniffi.contractVersion
import com.zeex.core.uniffi.contracts.ContractVersion
import com.zeex.core.uniffi.contracts.CoreCommand
import com.zeex.core.uniffi.contracts.CoreEvent
import com.zeex.core.uniffi.contracts.PcAccessTransportSettings
import com.zeex.core.uniffi.contracts.TabId
import com.zeex.core.uniffi.defaultPcAccessTransportSettings

private const val ANDROID_SESSION_ID = "android-main"
private const val DEFAULT_ROOT_PATH = ""

private val ZeExLightColors =
    lightColorScheme(
        primary = Color(0xFF1F5EFF),
        background = Color(0xFFF7F8FA),
        surface = Color(0xFFFFFFFF),
        onBackground = Color(0xFF15181E),
        onSurface = Color(0xFF15181E),
        outline = Color(0xFFDDE2EB),
    )

private val ZeExDarkColors =
    darkColorScheme(
        primary = Color(0xFF6693FF),
        background = Color(0xFF111419),
        surface = Color(0xFF181C23),
        onBackground = Color(0xFFEEF1F6),
        onSurface = Color(0xFFEEF1F6),
        outline = Color(0xFF2A313D),
    )

private data class NativeCoreSummary(
    val version: ContractVersion,
    val transport: PcAccessTransportSettings,
)

private fun loadNativeCoreSummary(): NativeCoreSummary =
    NativeCoreSummary(
        version = contractVersion(),
        transport = defaultPcAccessTransportSettings(),
    )

private fun openRuntimeTab(runtime: ZeexCoreRuntime): TabId? {
    val event =
        runtime.execute(
            CoreCommand.OpenTab(
                sessionId = ANDROID_SESSION_ID,
                path = DEFAULT_ROOT_PATH,
            ),
        )
    return if (event is CoreEvent.TabOpened) event.tabId else null
}

private fun closeRuntimeTab(
    runtime: ZeexCoreRuntime,
    tabId: TabId,
): Boolean {
    val event =
        runtime.execute(
            CoreCommand.CloseTab(
                sessionId = ANDROID_SESSION_ID,
                tabId = tabId,
            ),
        )
    return event is CoreEvent.TabClosed
}

class MainActivity : ComponentActivity() {
    private var coreRuntime: ZeexCoreRuntime? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val summary = loadNativeCoreSummary()
        val runtime = ZeexCoreRuntime.open(filesDir.absolutePath)
        coreRuntime = runtime
        setContent {
            val colors = if (isSystemInDarkTheme()) ZeExDarkColors else ZeExLightColors
            MaterialTheme(colorScheme = colors) {
                ZeExSeedScreen(
                    summary = summary,
                    onOpenTabCommand = { openRuntimeTab(runtime) },
                    onCloseTabCommand = { tabId -> closeRuntimeTab(runtime, tabId) },
                )
            }
        }
    }

    override fun onDestroy() {
        coreRuntime?.close()
        coreRuntime = null
        super.onDestroy()
    }
}

@Composable
private fun ZeExSeedScreen(
    summary: NativeCoreSummary,
    onOpenTabCommand: () -> TabId?,
    onCloseTabCommand: (TabId) -> Boolean,
) {
    var activeTabId by remember { mutableStateOf<TabId?>(null) }
    val versionLabel = "${summary.version.major}.${summary.version.minor}.${summary.version.patch}"
    val transportLabel =
        "${summary.transport.securityMode.name.lowercase()} ${summary.transport.bindHost}:${summary.transport.port}"

    Surface(
        modifier = Modifier.fillMaxSize(),
        color = MaterialTheme.colorScheme.background,
    ) {
        Column(
            modifier =
                Modifier
                    .fillMaxSize()
                    .safeDrawingPadding()
                    .padding(20.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text(
                text = "ZeEx",
                style = MaterialTheme.typography.headlineSmall,
            )
            Text(
                text = "contract v$versionLabel",
                fontFamily = FontFamily.Monospace,
                style = MaterialTheme.typography.bodyMedium,
            )
            HorizontalDivider()
            Text(
                text = "PC access: $transportLabel",
                fontFamily = FontFamily.Monospace,
                style = MaterialTheme.typography.bodyMedium,
            )
            Text(
                text = "Active tab: ${activeTabId ?: "None"}",
                fontFamily = FontFamily.Monospace,
                style = MaterialTheme.typography.bodyMedium,
            )
            Text(
                text = "Native core linked",
                style = MaterialTheme.typography.bodySmall,
            )
            ZeExSeedActions(
                activeTabId = activeTabId,
                onOpenTab = { activeTabId = onOpenTabCommand() },
                onCloseTab = {
                    val currentTabId = activeTabId
                    if (currentTabId != null && onCloseTabCommand(currentTabId)) {
                        activeTabId = null
                    }
                },
            )
        }
    }
}

@Composable
private fun ZeExSeedActions(
    activeTabId: TabId?,
    onOpenTab: () -> Unit,
    onCloseTab: () -> Unit,
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Button(
            onClick = onOpenTab,
            enabled = activeTabId == null,
        ) {
            Text(text = "Open tab")
        }
        OutlinedButton(
            onClick = onCloseTab,
            enabled = activeTabId != null,
        ) {
            Text(text = "Close tab")
        }
    }
}
