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
 * Tracks active LAN (Wi-Fi/Ethernet) and Tailscale VPN networks and emits
 * `(onLan, onTailnet)` only when the summary changes.
 */
internal class NetworkStateTracker(
    private val onChange: (onLan: Boolean, onTailnet: Boolean) -> Unit,
) {
    private val lanNetworks = HashMap<Any, Boolean>()
    private val tailnetNetworks = HashMap<Any, Boolean>()
    private var last: Pair<Boolean, Boolean>? = null

    fun onCapabilitiesChanged(network: Any, isLan: Boolean) {
        lanNetworks[network] = isLan
        report()
    }

    fun onLinkPropertiesChanged(network: Any, isTailnet: Boolean) {
        tailnetNetworks[network] = isTailnet
        report()
    }

    fun onLost(network: Any) {
        lanNetworks.remove(network)
        tailnetNetworks.remove(network)
        report()
    }

    fun reset() {
        lanNetworks.clear()
        tailnetNetworks.clear()
        last = null
    }

    private fun report() {
        val onLan = lanNetworks.values.any { it }
        val onTailnet = tailnetNetworks.values.any { it }
        val now = onLan to onTailnet
        if (now != last) {
            last = now
            onChange(onLan, onTailnet)
        }
    }
}

/**
 * What the phone's networks allow, for the core to pick a path: whether it's
 * on a local network (Wi-Fi or Ethernet) and whether Tailscale is up. Watches
 * only Wi-Fi, Ethernet, and VPN networks (never cellular) so 5G/LTE signal
 * changes do not wake the app; with Tailscale on, the default is the VPN and
 * the Wi-Fi under it still reaches the Mac directly.
 */
class NetworkWatch(
    private val connectivity: ConnectivityManager,
    private val main: Handler,
    onChange: (onLan: Boolean, onTailnet: Boolean) -> Unit,
) {
    private val tracker = NetworkStateTracker(onChange)
    private var callback: ConnectivityManager.NetworkCallback? = null

    fun start() {
        if (callback != null) return
        // Multiple addTransportType() calls on one NetworkRequest.Builder OR together,
        // so one callback watches Wi-Fi, Ethernet, and VPN without waking on cellular
        // and without cross-callback onLost() interference when a VPN moves off Wi-Fi.
        val request = NetworkRequest.Builder()
            .removeCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
            .apply {
                for (transport in WATCHED_TRANSPORTS) {
                    addTransportType(transport)
                }
            }
            .build()
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onCapabilitiesChanged(network: Network, capabilities: NetworkCapabilities) {
                if (callback !== this) return
                val isLan = capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
                    capabilities.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)
                tracker.onCapabilitiesChanged(network, isLan)
            }

            override fun onLinkPropertiesChanged(network: Network, link: LinkProperties) {
                if (callback !== this) return
                tracker.onLinkPropertiesChanged(network, onTailnet(link))
            }

            override fun onLost(network: Network) {
                if (callback !== this) return
                tracker.onLost(network)
            }
        }
        callback = cb
        connectivity.registerNetworkCallback(request, cb, main)
        // Nothing reported until the first callbacks (they come at once for
        // the networks already up): reporting "none" first would flash the
        // Mac as unreachable at every start.
    }

    fun stop() {
        val cb = callback ?: return
        callback = null
        val _ = runCatching { connectivity.unregisterNetworkCallback(cb) }
        tracker.reset()
    }

    companion object {
        internal val WATCHED_TRANSPORTS = intArrayOf(
            NetworkCapabilities.TRANSPORT_WIFI,
            NetworkCapabilities.TRANSPORT_ETHERNET,
            NetworkCapabilities.TRANSPORT_VPN,
        )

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
 * Abstraction over [NsdManager] so [LanDiscovery] queueing and deduplication
 * can be unit-tested on the JVM.
 */
internal interface NsdBackend {
    fun discover(
        serviceType: String,
        onFound: (serviceName: String?, token: Any) -> Unit,
        onLost: (serviceName: String?) -> Unit,
        onStartFailed: () -> Unit,
    ): Any?

    fun stop(token: Any)

    fun resolve(
        service: Any,
        idKey: String,
        onResolved: (serviceName: String?, id: String?, hosts: List<InetAddress>, port: Int) -> Unit,
        onFailed: () -> Unit,
    )
}

private class AndroidNsdBackend(private val nsd: NsdManager) : NsdBackend {
    override fun discover(
        serviceType: String,
        onFound: (serviceName: String?, token: Any) -> Unit,
        onLost: (serviceName: String?) -> Unit,
        onStartFailed: () -> Unit,
    ): Any? {
        val discovery = object : NsdManager.DiscoveryListener {
            override fun onServiceFound(info: NsdServiceInfo) = onFound(info.serviceName, info)

            override fun onServiceLost(info: NsdServiceInfo) = onLost(info.serviceName)

            override fun onDiscoveryStarted(serviceType: String) {}

            override fun onDiscoveryStopped(serviceType: String) {}

            override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) = onStartFailed()

            override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {}
        }
        return runCatching {
            nsd.discoverServices(serviceType, NsdManager.PROTOCOL_DNS_SD, discovery)
            discovery
        }.getOrNull()
    }

    override fun stop(token: Any) {
        val _ = runCatching { nsd.stopServiceDiscovery(token as NsdManager.DiscoveryListener) }
    }

    @Suppress("DEPRECATION") // resolveService: the one way that works back to API 29.
    override fun resolve(
        service: Any,
        idKey: String,
        onResolved: (serviceName: String?, id: String?, hosts: List<InetAddress>, port: Int) -> Unit,
        onFailed: () -> Unit,
    ) {
        nsd.resolveService(
            service as NsdServiceInfo,
            object : NsdManager.ResolveListener {
                override fun onResolveFailed(info: NsdServiceInfo, errorCode: Int) = onFailed()

                override fun onServiceResolved(resolved: NsdServiceInfo) {
                    val id = resolved.attributes[idKey]?.toString(Charsets.UTF_8)
                    val hosts = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                        resolved.hostAddresses
                    } else {
                        listOfNotNull(resolved.host)
                    }
                    onResolved(resolved.serviceName, id, hosts, resolved.port)
                }
            },
        )
    }
}

/**
 * Finds the paired Macs on the local network with Bonjour (NsdManager): one
 * browse for every Mac (the Hub's), for [serviceType]; it resolves each
 * answer and reports those whose TXT [idKey] is a wanted Mac's id. The core checks the address
 * (`lan_addr_ok`), so a forged answer can't point the app elsewhere.
 *
 * Runs only while asked to (the app on screen, on LAN, and needing discovery): browsing costs battery.
 * Resolves one answer at a time, as older Androids require.
 */
class LanDiscovery internal constructor(
    private val backend: NsdBackend,
    /** The core's `lan_addr_ok`. */
    private val lanAddrOk: (String) -> Boolean,
    private val post: (() -> Unit) -> Unit,
    private val serviceType: String,
    private val idKey: String,
    /** A wanted Mac (by id) answered at `addr`. */
    private val found: (macId: String, addr: String) -> Unit,
    /** The wanted Mac's answer went away. */
    private val lost: (macId: String) -> Unit,
) {
    constructor(
        nsd: NsdManager,
        lanAddrOk: (String) -> Boolean,
        main: Handler,
        serviceType: String,
        idKey: String,
        found: (macId: String, addr: String) -> Unit,
        lost: (macId: String) -> Unit,
    ) : this(
        backend = AndroidNsdBackend(nsd),
        lanAddrOk = lanAddrOk,
        post = { main.post(it) },
        serviceType = serviceType,
        idKey = idKey,
        found = found,
        lost = lost,
    )

    private var wanted: Set<String> = emptySet()
    private var listenerToken: Any? = null
    private val queue = ArrayDeque<Pair<String?, Any>>()
    private var resolving = false
    private var resolvingName: String? = null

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
        if (listenerToken == null) start() else added.forEach { id -> addressOf(id)?.let { found(id, it) } }
    }

    /** Where the Mac `macId` last answered, if it has while browsing. */
    fun addressOf(macId: String): String? = seen.values.firstOrNull { it.first == macId && it.second != null }?.second

    private fun start() {
        var tokenRef: Any? = null
        val token = backend.discover(
            serviceType = serviceType,
            onFound = { serviceName, service -> post { enqueue(serviceName, service) } },
            onLost = { serviceName ->
                post {
                    if (serviceName != null) {
                        queue.removeAll { it.first == serviceName }
                    }
                    val (id, addr) = seen.remove(serviceName) ?: return@post
                    if (addr != null && id in wanted && addressOf(id) == null) lost(id)
                }
            },
            onStartFailed = {
                post { if (listenerToken != null && listenerToken === tokenRef) listenerToken = null }
            },
        )
        tokenRef = token
        listenerToken = token
    }

    private fun stop() {
        listenerToken?.let(backend::stop)
        listenerToken = null
        queue.clear()
        seen.clear()
        resolvingName = null
    }

    private fun enqueue(serviceName: String?, service: Any) {
        if (listenerToken == null) return
        if (serviceName != null &&
            (seen[serviceName]?.second != null || serviceName == resolvingName || queue.any { it.first == serviceName })
        ) {
            return
        }
        queue.addLast(serviceName to service)
        resolveNext()
    }

    /** One at a time: Android before 14 fails a second resolve while one is under way. */
    private fun resolveNext() {
        if (resolving) return
        val (serviceName, service) = queue.removeFirstOrNull() ?: return
        resolving = true
        resolvingName = serviceName
        backend.resolve(
            service = service,
            idKey = idKey,
            onFailed = {
                post {
                    resolving = false
                    resolvingName = null
                    resolveNext()
                }
            },
            onResolved = { resolvedName, id, hosts, port ->
                post {
                    resolving = false
                    resolvingName = null
                    val key = resolvedName ?: serviceName
                    if (listenerToken != null && id != null && key != null) {
                        // A service may have several addresses, link-local ones
                        // among them, which the core refuses: the first it takes,
                        // IPv4 first.
                        val addr = hosts.sortedBy { it is Inet6Address }
                            .map { addrOf(it, port) }
                            .firstOrNull(lanAddrOk)
                        seen[key] = id to addr
                        if (addr != null && id in wanted) found(id, addr)
                    }
                    resolveNext()
                }
            },
        )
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
