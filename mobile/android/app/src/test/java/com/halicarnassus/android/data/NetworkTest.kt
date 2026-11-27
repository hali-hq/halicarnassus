package com.halicarnassus.android.data

import java.net.InetAddress
import org.junit.Assert.assertEquals
import org.junit.Test

/** IPv6 addresses from Bonjour must reach the core in the form it checks (RFC 5952). */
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
}
