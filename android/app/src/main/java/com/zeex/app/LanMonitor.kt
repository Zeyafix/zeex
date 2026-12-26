package com.zeex.app

import android.content.Context
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import org.json.JSONArray
import org.json.JSONObject
import java.net.Inet4Address
import java.net.Inet6Address

internal class LanMonitor(
    context: Context,
    private val onNetwork: (JSONObject?) -> Unit,
) : ConnectivityManager.NetworkCallback() {
    private val appContext = context.applicationContext
    private val manager = checkNotNull(context.getSystemService(ConnectivityManager::class.java))
    private var current: Network? = null
    private var properties: LinkProperties? = null
    private var lan = false
    private var last: String? = null
    private var watching = false

    fun start() {
        if (!watching) {
            manager.registerDefaultNetworkCallback(this, Handler(Looper.getMainLooper()))
            watching = true
            if (manager.activeNetwork == null) onNetwork(null)
        }
    }

    fun stop() {
        if (watching) {
            watching = false
            manager.unregisterNetworkCallback(this)
            current = null
            properties = null
            lan = false
            last = null
        }
    }

    override fun onAvailable(network: Network) {
        current = network
        properties = null
        lan = false
    }

    override fun onLost(network: Network) {
        if (watching && current == network) onNetwork(null)
    }

    override fun onCapabilitiesChanged(
        network: Network,
        networkCapabilities: NetworkCapabilities,
    ) {
        if (watching && current == network) {
            val local =
                networkCapabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
                    networkCapabilities.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)
            lan = local && networkCapabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
            if (!lan) {
                onNetwork(null)
            } else {
                publish()
            }
        }
    }

    override fun onLinkPropertiesChanged(
        network: Network,
        linkProperties: LinkProperties,
    ) {
        if (watching && current == network) {
            properties = linkProperties
            if (lan) publish()
        }
    }

    private fun publish() {
        val network = current ?: return
        val linkProperties = properties ?: return
        val input = describe(network, linkProperties)
        val identity = input?.toString()
        if (identity == null || last != identity) {
            last = identity
            onNetwork(input)
        }
    }

    private fun describe(
        network: Network,
        properties: LinkProperties,
    ): JSONObject? {
        val addresses =
            properties.linkAddresses
                .map { it.address }
                .filter {
                    it is Inet4Address &&
                        (it.isSiteLocalAddress || it.isLinkLocalAddress) ||
                        it is Inet6Address &&
                        (it.address.first().toInt() and ULA_MASK) == ULA_PREFIX
                }.map { it.hostAddress }
                .distinct()
                .sorted()
        return addresses.takeIf { it.isNotEmpty() }?.let {
            request("network")
                .put("key", network.networkHandle.toString())
                .put("ips", JSONArray(it))
                .put("deviceName", deviceName())
        }
    }

    private fun deviceName(): String =
        runCatching {
            Settings.Global.getString(appContext.contentResolver, Settings.Global.DEVICE_NAME)
        }.getOrNull()
            ?.trim()
            ?.takeIf(String::isNotEmpty)
            ?: Build.MODEL
                .orEmpty()
                .trim()
                .ifEmpty { "Android" }

    private companion object {
        const val ULA_MASK = 254
        const val ULA_PREFIX = 252
    }
}
