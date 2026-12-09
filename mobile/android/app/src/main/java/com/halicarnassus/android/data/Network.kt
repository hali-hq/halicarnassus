package com.halicarnassus.android.data

import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Handler
import android.os.Build
import java.net.Inet6Address
import java.net.InetAddress

/**
 * What the phone's networks allow, for the core to pick a path: whether it's
 * on a local network (Wi-Fi or Ethernet) and whether Tailscale is up. Watches
 * every network, not just the default one: with Tailscale on, the default is
 * the VPN, and the Wi-Fi under it still reaches the Mac directly.
 */
class NetworkWatch(
    private val connectivity: ConnectivityManager,
    private val main: Handler,
    private val onChange: (onLan: Boolean, onTailnet: Boolean) -> Unit,
) {
    private val caps = HashMap<Network, NetworkCapabilities>()
    private val links = HashMap<Network, LinkProperties>()
    private var last: Pair<Boolean, Boolean>? = null

    fun start() {
        val all = NetworkRequest.Builder()
            .removeCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
            .build()
        connectivity.registerNetworkCallback(all, object : ConnectivityManager.NetworkCallback() {
            override fun onCapabilitiesChanged(network: Network, capabilities: NetworkCapabilities) =
                update { caps[network] = capabilities }

            override fun onLinkPropertiesChanged(network: Network, link: LinkProperties) =
                update { links[network] = link }

            override fun onLost(network: Network) = update {
                caps.remove(network)
                links.remove(network)
            }
        }, main)
        // Nothing reported until the first callbacks (they come at once for
        // the networks already up): reporting "none" first would flash the
        // Mac as unreachable at every start.
    }

    private fun update(change: () -> Unit) {
        change()
        report()
    }

    private fun report() {
        val onLan = caps.values.any {
            it.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
                it.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)
        }
        val onTailnet = links.values.any(::onTailnet)
        val now = onLan to onTailnet
        if (now != last) {
            last = now
            onChange(onLan, onTailnet)
        }
    }

    companion object {
        /**
         * Whether a network has a Tailscale address (100.64.0.0/10 or
         * fd7a:115c:a1e0::/48): any VPN won't do, the tailnet's names only
         * resolve, and its Macs only answer, on Tailscale's.
         */
        fun onTailnet(link: LinkProperties): Boolean = link.linkAddresses.any { linkAddress ->
            val bytes = linkAddress.address.address
            when (bytes.size) {
                4 -> bytes[0] == 100.toByte() && (bytes[1].toInt() and 0xC0) == 0x40
                16 -> bytes[0] == 0xfd.toByte() && bytes[1] == 0x7a.toByte() && bytes[2] == 0x11.toByte() &&
                    bytes[3] == 0x5c.toByte() && bytes[4] == 0xa1.toByte() && bytes[5] == 0xe0.toByte()
                else -> false
            }
        }
    }
}

/**
 * Finds the paired Macs on the local network with Bonjour (NsdManager): one
 * browse for every Mac (the Hub's), for [serviceType]; it resolves each
 * answer and reports those whose TXT [idKey] is a wanted Mac's id. The core checks the address
 * (`lan_addr_ok`), so a forged answer can't point the app elsewhere.
 *
 * Runs only while asked to (the app on screen): browsing costs battery.
 * Resolves one answer at a time, as older Androids require.
 */
class LanDiscovery(
    private val nsd: NsdManager,
    /** The core's `lan_addr_ok`. */
    private val lanAddrOk: (String) -> Boolean,
    private val main: Handler,
    private val serviceType: String,
    private val idKey: String,
    /** A wanted Mac (by id) answered at `addr`. */
    private val found: (macId: String, addr: String) -> Unit,
    /** The wanted Mac's answer went away. */
    private val lost: (macId: String) -> Unit,
) {
    private var wanted: Set<String> = emptySet()
    private var listener: NsdManager.DiscoveryListener? = null
    private val queue = ArrayDeque<NsdServiceInfo>()
    private var resolving = false

    /**
     * Every instance resolved while browsing, by service name: the Mac id it
     * gave and its usable address (if any), so a Mac wanted later is known at once.
     */
    private val seen = HashMap<String, Pair<String, String?>>()

    /**
     * Browse (when `browse`, for any of `macIds`) or stop. A Mac newly
     * wanted that already answered is reported at once.
     */
    fun update(browse: Boolean, macIds: Set<String>) {
        val added = macIds - wanted
        wanted = macIds
        if (!browse || macIds.isEmpty()) return stop()
        if (listener == null) start() else added.forEach { id -> addressOf(id)?.let { found(id, it) } }
    }

    /** Where the Mac `macId` last answered, if it has while browsing. */
    fun addressOf(macId: String): String? = seen.values.firstOrNull { it.first == macId && it.second != null }?.second

    private fun start() {
        val discovery = object : NsdManager.DiscoveryListener {
            override fun onServiceFound(info: NsdServiceInfo) = main.post { enqueue(info) }.let {}

            override fun onServiceLost(info: NsdServiceInfo) = main.post {
                val (id, addr) = seen.remove(info.serviceName) ?: return@post
                if (addr != null && id in wanted && addressOf(id) == null) lost(id)
            }.let {}

            override fun onDiscoveryStarted(serviceType: String) {}

            override fun onDiscoveryStopped(serviceType: String) {}

            override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {
                main.post { if (listener === this) listener = null }
            }

            override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {}
        }
        listener = discovery
        runCatching { nsd.discoverServices(serviceType, NsdManager.PROTOCOL_DNS_SD, discovery) }
            .onFailure { listener = null }
    }

    private fun stop() {
        listener?.let { val _ = runCatching { nsd.stopServiceDiscovery(it) } }
        listener = null
        queue.clear()
        seen.clear()
    }

    private fun enqueue(info: NsdServiceInfo) {
        if (listener == null) return
        queue.addLast(info)
        resolveNext()
    }

    /** One at a time: Android before 14 fails a second resolve while one is under way. */
    @Suppress("DEPRECATION") // resolveService: the one way that works back to API 29.
    private fun resolveNext() {
        if (resolving) return
        val info = queue.removeFirstOrNull() ?: return
        resolving = true
        nsd.resolveService(info, object : NsdManager.ResolveListener {
            override fun onResolveFailed(info: NsdServiceInfo, errorCode: Int) = main.post {
                resolving = false
                resolveNext()
            }.let {}

            override fun onServiceResolved(resolved: NsdServiceInfo) = main.post {
                resolving = false
                val id = resolved.attributes[idKey]?.toString(Charsets.UTF_8)
                if (listener != null && id != null) {
                    // A service may have several addresses, link-local ones
                    // among them, which the core refuses: the first it takes,
                    // IPv4 first.
                    val hosts = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                        resolved.hostAddresses
                    } else {
                        listOfNotNull(resolved.host)
                    }
                    val addr = hosts.sortedBy { it is Inet6Address }
                        .map { addrOf(it, resolved.port) }
                        .firstOrNull(lanAddrOk)
                    seen[resolved.serviceName] = id to addr
                    if (addr != null && id in wanted) found(id, addr)
                }
                resolveNext()
            }.let {}
        })
    }
}

/** Canonical `<ip>:<port>`, as the core checks it (IPv6 in brackets, RFC 5952). */
fun addrOf(host: InetAddress, port: Int): String =
    if (host is Inet6Address) "[${canonicalIpv6(host.address)}]:$port" else "${host.hostAddress}:$port"

/**
 * An IPv6 address as RFC 5952 writes it (and Rust's `Ipv6Addr` prints it):
 * lowercase, no leading zeros, the longest run of two or more zero groups as
 * `::`. Java's `hostAddress` doesn't compress, so the core would refuse it.
 */
fun canonicalIpv6(bytes: ByteArray): String {
    val groups = IntArray(8) { ((bytes[2 * it].toInt() and 0xff) shl 8) or (bytes[2 * it + 1].toInt() and 0xff) }
    var bestStart = -1
    var bestLen = 0
    var i = 0
    while (i < 8) {
        if (groups[i] == 0) {
            var j = i
            while (j < 8 && groups[j] == 0) j++
            if (j - i > bestLen) {
                bestStart = i
                bestLen = j - i
            }
            i = j
        } else {
            i++
        }
    }
    if (bestLen < 2) return groups.joinToString(":") { Integer.toHexString(it) }
    val head = (0 until bestStart).joinToString(":") { Integer.toHexString(groups[it]) }
    val tail = (bestStart + bestLen until 8).joinToString(":") { Integer.toHexString(groups[it]) }
    return "$head::$tail"
}
