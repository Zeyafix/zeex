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
import com.zeex.core.uniffi.ContractVersion
import com.zeex.core.uniffi.PcAccessTransportSettings
import com.zeex.core.uniffi.TransportSecurityMode
import com.zeex.core.uniffi.contractVersion
import com.zeex.core.uniffi.defaultPcAccessTransportSettings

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
    val nativeLoaded: Boolean,
)

private fun loadNativeCoreSummary(): NativeCoreSummary =
    try {
        NativeCoreSummary(
            version = contractVersion(),
            transport = defaultPcAccessTransportSettings(),
            nativeLoaded = true,
        )
    } catch (_: UnsatisfiedLinkError) {
        NativeCoreSummary(
            version = ContractVersion(major = 0u, minor = 1u, patch = 0u),
            transport =
                PcAccessTransportSettings(
                    securityMode = TransportSecurityMode.TLS,
                    bindHost = "127.0.0.1",
                    port = 8443u,
                    allowHttpOverrideAcknowledged = false,
                    autoResetHttpToTlsOnDisable = true,
                    autoResetHttpToTlsOnNetworkChange = true,
                ),
            nativeLoaded = false,
        )
    }

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val summary = loadNativeCoreSummary()
        setContent {
            val colors = if (isSystemInDarkTheme()) ZeExDarkColors else ZeExLightColors
            MaterialTheme(colorScheme = colors) {
                ZeExSeedScreen(summary = summary)
            }
        }
    }
}

@Composable
private fun ZeExSeedScreen(summary: NativeCoreSummary) {
    var activeTabId by remember { mutableStateOf<String?>(null) }
    val versionLabel = "${summary.version.major}.${summary.version.minor}.${summary.version.patch}"
    val transportLabel =
        "${summary.transport.securityMode.name.lowercase()} ${summary.transport.bindHost}:${summary.transport.port}"
    val coreStatus = if (summary.nativeLoaded) "Native core linked" else "Contract fallback active"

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
                text = coreStatus,
                style = MaterialTheme.typography.bodySmall,
            )
            ZeExSeedActions(
                activeTabId = activeTabId,
                onOpenTab = { activeTabId = "tab-1" },
                onCloseTab = { activeTabId = null },
            )
        }
    }
}

@Composable
private fun ZeExSeedActions(
    activeTabId: String?,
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
