package com.halicarnassus.android.data

import android.net.NetworkCapabilities
import com.halicarnassus.core.ConnectionState
import java.net.InetAddress
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Network helpers: RFC 5952 IPv6, LanDiscovery deduplication/gating, and filtered NetworkWatch. */
class NetworkTest {
    private fun canonical(text: String) = canonicalIpv6(InetAddress.getByName(text).address)

    @Test
    fun ipv6IsWrittenAsRfc5952() {
        assertEquals("fd00::1", canonical("fd00:0:0:0:0:0:0:1"))
        assertEquals("fd12:3456:789a:1::42", canonical("FD12:3456:789A:0001:0000:0000:0000:0042"))
        // The longest zero run is compressed, the first if tied; a single zero isn't.
        assertEquals("fd00:0:1::1", canonical("fd00:0:1:0:0:0:0:1"))
        assertEquals("fd00:0:0:1::1", canonical("fd00:0:0:1:0:0:0:1"))
        assertEquals("fd00::1:0:0:1:1", canonical("fd00:0:0:1:0:0:1:1"))
        assertEquals("fd00:1:2:3:4:5:6:7", canonical("fd00:1:2:3:4:5:6:7"))
        assertEquals("fd00:0:2:3:4:5:6:7", canonical("fd00:0:2:3:4:5:6:7"))
    }

    @Test
    fun lanDiscoveryDeduplicatesQueuedResolvingAndSeenServices() {
        var onFoundCb: ((String?, Any) -> Unit)? = null
        var onLostCb: ((String?) -> Unit)? = null
        val pendingResolves = ArrayDeque<Pair<String, (String?, String?, List<InetAddress>, Int) -> Unit>>()
        var resolveCalls = 0
        var stopCalls = 0

        val backend = object : NsdBackend {
            override fun discover(
                serviceType: String,
                onFound: (String?, Any) -> Unit,
                onLost: (String?) -> Unit,
                onStartFailed: () -> Unit,
            ): Any {
                onFoundCb = onFound
                onLostCb = onLost
                return Any()
            }

            override fun stop(token: Any) {
                stopCalls++
            }

            override fun resolve(
                service: Any,
                idKey: String,
                onResolved: (String?, String?, List<InetAddress>, Int) -> Unit,
                onFailed: () -> Unit,
            ) {
                resolveCalls++
                pendingResolves.addLast(service as String to onResolved)
            }
        }

        val found = ArrayList<Pair<String, String>>()
        val lost = ArrayList<String>()
        val discovery = LanDiscovery(
            backend = backend,
            lanAddrOk = { true },
            post = { it() },
            serviceType = "_hal._tcp.",
            idKey = "id",
            found = { id, addr -> found += id to addr },
            lost = { id -> lost += id },
        )

        discovery.update(browse = true, macIds = setOf("mac-1", "mac-2"))

        // Fire 10 duplicate events while mac-1 is currently resolving and mac-2 is queued.
        for (i in 1..10) {
            onFoundCb?.invoke("svc-mac-1", "svc-mac-1")
            onFoundCb?.invoke("svc-mac-2", "svc-mac-2")
        }
        // Only mac-1 started resolving; mac-2 is queued once.
        assertEquals(1, resolveCalls)

        // Complete mac-1 resolve -> starts mac-2 resolve.
        val (name1, cb1) = pendingResolves.removeFirst()
        assertEquals("svc-mac-1", name1)
        cb1("svc-mac-1", "mac-1", listOf(InetAddress.getByName("192.168.1.10")), 7840)
        assertEquals(2, resolveCalls)

        // Complete mac-2 resolve.
        val (name2, cb2) = pendingResolves.removeFirst()
        assertEquals("svc-mac-2", name2)
        cb2("svc-mac-2", "mac-2", listOf(InetAddress.getByName("192.168.1.11")), 7840)
        assertEquals(2, resolveCalls)
        assertEquals(listOf("mac-1" to "192.168.1.10:7840", "mac-2" to "192.168.1.11:7840"), found)

        // 10 more duplicate events for already-resolved services trigger 0 resolves.
        for (i in 1..10) {
            onFoundCb?.invoke("svc-mac-1", "svc-mac-1")
            onFoundCb?.invoke("svc-mac-2", "svc-mac-2")
        }
        assertEquals(2, resolveCalls)

        // After onServiceLost, a subsequent onServiceFound DOES re-resolve.
        onLostCb?.invoke("svc-mac-1")
        assertEquals(listOf("mac-1"), lost)
        onFoundCb?.invoke("svc-mac-1", "svc-mac-1")
        assertEquals(3, resolveCalls)

        discovery.update(browse = false, macIds = setOf("mac-1", "mac-2"))
        assertEquals(1, stopCalls)
    }

    @Test
    fun lanDiscoveryRetriesServiceWhenPreviousResolveHadNoUsableAddress() {
        var onFoundCb: ((String?, Any) -> Unit)? = null
        val pendingResolves = ArrayDeque<Pair<String, (String?, String?, List<InetAddress>, Int) -> Unit>>()
        var resolveCalls = 0

        val backend = object : NsdBackend {
            override fun discover(
                serviceType: String,
                onFound: (String?, Any) -> Unit,
                onLost: (String?) -> Unit,
                onStartFailed: () -> Unit,
            ): Any {
                onFoundCb = onFound
                return Any()
            }

            override fun stop(token: Any) {}

            override fun resolve(
                service: Any,
                idKey: String,
                onResolved: (String?, String?, List<InetAddress>, Int) -> Unit,
                onFailed: () -> Unit,
            ) {
                resolveCalls++
                pendingResolves.addLast(service as String to onResolved)
            }
        }

        val found = ArrayList<Pair<String, String>>()
        val discovery = LanDiscovery(
            backend = backend,
            lanAddrOk = { !it.startsWith("169.254.") },
            post = { it() },
            serviceType = "_hal._tcp.",
            idKey = "id",
            found = { id, addr -> found += id to addr },
            lost = {},
        )

        discovery.update(browse = true, macIds = setOf("mac-1"))
        onFoundCb?.invoke("svc-mac-1", "svc-mac-1")
        assertEquals(1, resolveCalls)

        // First resolve yields only a link-local address (rejected by lanAddrOk).
        val (_, cb1) = pendingResolves.removeFirst()
        cb1("svc-mac-1", "mac-1", listOf(InetAddress.getByName("169.254.1.2")), 7840)
        assertTrue(found.isEmpty())

        // A later onServiceFound retries because no usable address was recorded yet.
        onFoundCb?.invoke("svc-mac-1", "svc-mac-1")
        assertEquals(2, resolveCalls)
        val (_, cb2) = pendingResolves.removeFirst()
        cb2("svc-mac-1", "mac-1", listOf(InetAddress.getByName("192.168.1.10")), 7840)
        assertEquals(listOf("mac-1" to "192.168.1.10:7840"), found)

        // Once a usable address is known, further duplicates are skipped.
        onFoundCb?.invoke("svc-mac-1", "svc-mac-1")
        assertEquals(2, resolveCalls)
    }

    @Test
    fun lanDiscoveryGatingRequiresVisibleLanAndNeed() {
        val connected = ConnectionState.Connected("Ada's MacBook Pro", "0.1.0")
        val waiting = ConnectionState.Waiting(1u, 1_000u, "offline", false)

        // Hidden or off LAN (5G): never browse.
        assertFalse(shouldBrowseLan(visible = false, onLan = true, onTailnet = true, isPairing = false, connections = listOf(waiting)))
        assertFalse(shouldBrowseLan(visible = true, onLan = false, onTailnet = true, isPairing = false, connections = listOf(waiting)))
        assertFalse(shouldBrowseLan(visible = true, onLan = false, onTailnet = false, isPairing = true, connections = emptyList()))

        // All paired Macs connected on LAN (Tailscale off) and not pairing: stop browsing.
        assertFalse(shouldBrowseLan(visible = true, onLan = true, onTailnet = false, isPairing = false, connections = listOf(connected)))
        // No paired Macs and not pairing: stop browsing even if Tailscale is on.
        assertFalse(shouldBrowseLan(visible = true, onLan = true, onTailnet = true, isPairing = false, connections = emptyList()))

        // Tailscale is on while on LAN: keep browsing so Tailscale-connected Macs can upgrade to LAN.
        assertTrue(shouldBrowseLan(visible = true, onLan = true, onTailnet = true, isPairing = false, connections = listOf(connected)))
        // Pairing or at least one Mac not connected: browse.
        assertTrue(shouldBrowseLan(visible = true, onLan = true, onTailnet = false, isPairing = true, connections = listOf(connected)))
        assertTrue(shouldBrowseLan(visible = true, onLan = true, onTailnet = false, isPairing = false, connections = listOf(connected, waiting)))
    }

    @Test
    fun networkWatchFiltersToWifiEthernetVpnAndKeepsTailnetOnWifiToCellularHandoff() {
        assertEquals(
            listOf(
                NetworkCapabilities.TRANSPORT_WIFI,
                NetworkCapabilities.TRANSPORT_ETHERNET,
                NetworkCapabilities.TRANSPORT_VPN,
            ),
            NetworkWatch.WATCHED_TRANSPORTS.toList(),
        )
        assertFalse(NetworkCapabilities.TRANSPORT_CELLULAR in NetworkWatch.WATCHED_TRANSPORTS)

        val reports = ArrayList<Pair<Boolean, Boolean>>()
        val tracker = NetworkStateTracker { onLan, onTailnet -> reports += onLan to onTailnet }

        val wifiNet = "wifi-1"
        val vpnNet = "vpn-1"

        // Wi-Fi comes up -> onLan=true, onTailnet=false.
        tracker.onCapabilitiesChanged(wifiNet, isLan = true)
        assertEquals(listOf(true to false), reports)

        // Tailscale VPN comes up over Wi-Fi (Android reports underlying WIFI transport on the VPN too).
        tracker.onCapabilitiesChanged(vpnNet, isLan = true)
        tracker.onLinkPropertiesChanged(vpnNet, isTailnet = true)
        assertEquals(listOf(true to false, true to true), reports)

        // Wi-Fi drops and Tailscale moves onto 5G: Wi-Fi is lost and VPN capabilities no longer include WIFI,
        // while the VPN network itself remains up on the single NetworkCallback -> onLan=false, onTailnet=true.
        tracker.onLost(wifiNet)
        tracker.onCapabilitiesChanged(vpnNet, isLan = false)
        assertEquals(listOf(true to false, true to true, false to true), reports)

        // Reset clears tracked networks (used by NetworkWatch.stop()).
        tracker.reset()
        tracker.onCapabilitiesChanged(wifiNet, isLan = true)
        assertEquals(listOf(true to false, true to true, false to true, true to false), reports)
    }

    @Test
    fun networkWatchGatingStopsWhenIdleInBackground() {
        assertFalse(shouldWatchNetwork(visible = false, fullPaused = true, notificationServiceRunning = false, hasBgClients = false))
        assertTrue(shouldWatchNetwork(visible = true, fullPaused = false, notificationServiceRunning = false, hasBgClients = false))
        assertTrue(shouldWatchNetwork(visible = false, fullPaused = false, notificationServiceRunning = false, hasBgClients = false))
        assertTrue(shouldWatchNetwork(visible = false, fullPaused = true, notificationServiceRunning = true, hasBgClients = false))
        assertTrue(shouldWatchNetwork(visible = false, fullPaused = true, notificationServiceRunning = false, hasBgClients = true))
    }
}
