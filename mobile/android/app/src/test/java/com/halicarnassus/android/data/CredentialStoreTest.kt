package com.halicarnassus.android.data

import com.halicarnassus.core.MacPaths
import java.security.GeneralSecurityException
import javax.crypto.AEADBadTagException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class CredentialStoreTest {
    private class MapValues : KeyValues {
        val map = HashMap<String, String>()

        override fun get(key: String) = map[key]

        override fun write(changes: Map<String, String?>) {
            for ((key, value) in changes) if (value != null) map[key] = value else map.remove(key)
        }

        override fun clearAll() = map.clear()
    }

    /** Seals by prefixing the AAD: opening with another AAD fails as a bad tag would. */
    private class FakeSealer : TokenSealer {
        var key = true
        var hiccup = false
        /** What asking for the key throws, if anything. */
        var keyError: Exception? = null

        override fun hasKey(): Boolean {
            keyError?.let { throw it }
            return key
        }

        override fun seal(plain: ByteArray, aad: ByteArray): SealedToken {
            key = true
            return SealedToken(aad + 0 + plain, byteArrayOf(1, 2, 3))
        }

        override fun open(sealed: SealedToken, aad: ByteArray): ByteArray {
            if (hiccup) throw GeneralSecurityException("busy")
            val split = sealed.data.indexOf(0)
            if (split < 0 || !sealed.data.copyOfRange(0, split).contentEquals(aad)) throw AEADBadTagException()
            return sealed.data.copyOfRange(split + 1, sealed.data.size)
        }

        override fun deleteKey() {
            key = false
        }
    }

    private val values = MapValues()
    private val sealer = FakeSealer()
    private val store = CredentialStore(values, sealer)

    private fun pairing(id: String, name: String = "Mac $id", token: String = "token-$id") =
        Pairing(MacPaths(id, "$id.ts.net:7840", "10.0.0.2:7840"), "device-$id", token, name)

    private fun found(): Stored.Found = store.load() as Stored.Found

    @Test
    fun nothingStoredIsNoMacs() {
        assertEquals(Stored.Found(emptyList(), null), store.load())
    }

    @Test
    fun anEarlierVersionsPairingIsKept() {
        // What the single-Mac version wrote: flat keys, the token sealed to the same AAD.
        val old = pairing("abcd1234")
        val sealed = sealer.seal(old.token.toByteArray(), "hal-token/2\nabcd1234\ndevice-abcd1234".toByteArray())
        val b64 = java.util.Base64.getEncoder()
        values.map.putAll(
            mapOf(
                "mac_id" to "abcd1234",
                "tailnet" to "abcd1234.ts.net:7840",
                "lan" to "10.0.0.2:7840",
                "device_id" to "device-abcd1234",
                "host_name" to "Mac abcd1234",
                "token" to b64.encodeToString(sealed.data),
                "token_iv" to b64.encodeToString(sealed.iv),
            ),
        )
        assertEquals(Stored.Found(listOf(old), "abcd1234"), store.load())
        // Moved, not copied: the flat keys are gone, and it reads the same again.
        assertNull(values.map["mac_id"])
        assertNull(values.map["token"])
        assertEquals(Stored.Found(listOf(old), "abcd1234"), store.load())
    }

    @Test
    fun anOlderFormatStillIsDropped() {
        values.map["host"] = "mac.local:7840"
        assertEquals(Stored.Found(emptyList(), null), store.load())
        assertTrue(values.map.isEmpty())
    }

    @Test
    fun aNewMacIsAddedAndChosen() {
        store.save(pairing("aaaa"))
        store.save(pairing("bbbb"))
        val stored = found()
        assertEquals(listOf("aaaa", "bbbb"), stored.pairings.map { it.paths.macId })
        assertEquals("bbbb", stored.active)
        assertEquals("token-aaaa", stored.pairings[0].token)
    }

    @Test
    fun pairingTheSameMacAgainReplacesItInPlace() {
        store.save(pairing("aaaa"))
        store.save(pairing("bbbb"))
        store.save(pairing("aaaa", name = "Studio", token = "new"))
        val stored = found()
        assertEquals(listOf("aaaa", "bbbb"), stored.pairings.map { it.paths.macId })
        assertEquals("Studio", stored.pairings[0].hostName)
        assertEquals("new", stored.pairings[0].token)
        assertEquals("aaaa", stored.active)
    }

    @Test
    fun unpairingRemovesOnlyThatMac() {
        store.save(pairing("aaaa"))
        store.save(pairing("bbbb"))
        store.remove("bbbb")
        val stored = found()
        assertEquals(listOf("aaaa"), stored.pairings.map { it.paths.macId })
        assertEquals("aaaa", stored.active)
        assertTrue(values.map.keys.none { it.contains("bbbb") })
        assertTrue(sealer.key)
        // The last one clears everything, key included.
        store.remove("aaaa")
        assertEquals(Stored.Found(emptyList(), null), store.load())
        assertFalse(sealer.key)
    }

    @Test
    fun theChoiceIsKept() {
        store.save(pairing("aaaa"))
        store.save(pairing("bbbb"))
        store.setActive("aaaa")
        assertEquals("aaaa", found().active)
        store.setActive("nope")
        assertEquals("aaaa", found().active)
    }

    @Test
    fun pathsAreKeptPerMac() {
        store.save(pairing("aaaa"))
        store.save(pairing("bbbb"))
        store.savePaths(MacPaths("aaaa", null, "192.168.1.5:7840"))
        store.savePaths(MacPaths("cccc", null, "192.168.1.6:7840"))
        val stored = found()
        assertEquals(MacPaths("aaaa", null, "192.168.1.5:7840"), stored.pairings[0].paths)
        assertEquals("10.0.0.2:7840", stored.pairings[1].paths.lan)
        assertEquals(2, stored.pairings.size)
    }

    @Test
    fun aTokenSwappedToAnotherMacIsDroppedAlone() {
        store.save(pairing("aaaa"))
        store.save(pairing("bbbb"))
        values.map[CredentialStore.key("bbbb", "token")] = values.map[CredentialStore.key("aaaa", "token")]!!
        val stored = found()
        assertEquals(listOf("aaaa"), stored.pairings.map { it.paths.macId })
        assertEquals("aaaa", stored.active)
    }

    @Test
    fun aKeystoreHiccupKeepsEverything() {
        store.save(pairing("aaaa"))
        sealer.hiccup = true
        assertTrue(store.load() is Stored.Unreadable)
        sealer.hiccup = false
        assertEquals(1, found().pairings.size)
    }

    @Test
    fun aKeystoreHiccupAskingForTheKeyKeepsEverything() {
        store.save(pairing("aaaa"))
        sealer.keyError = java.security.KeyStoreException("busy")
        assertTrue(store.load() is Stored.Unreadable)
        sealer.keyError = null
        assertEquals(1, found().pairings.size)
    }

    @Test
    fun aKeyThatWillNeverOpenMeansPairingAgain() {
        store.save(pairing("aaaa"))
        sealer.keyError = java.security.UnrecoverableKeyException("gone")
        assertEquals(Stored.Found(emptyList(), null), store.load())
        assertTrue(values.map.isEmpty())
    }

    @Test
    fun forgettingTheChosenMacChoosesTheNextOne() {
        listOf("aaaa", "bbbb", "cccc").forEach { store.save(pairing(it)) }
        store.setActive("bbbb")
        store.remove("bbbb")
        assertEquals("cccc", found().active)
        store.remove("cccc")
        assertEquals("aaaa", found().active)
    }

    @Test
    fun aLostKeyMeansPairingAgain() {
        store.save(pairing("aaaa"))
        sealer.key = false
        assertEquals(Stored.Found(emptyList(), null), store.load())
        assertTrue(values.map.isEmpty())
    }

    @Test
    fun hasPairedMacsChecksPrefsCheaply() {
        assertFalse(CredentialStore.hasPairedMacs(values))
        store.save(pairing("aaaa"))
        assertTrue(CredentialStore.hasPairedMacs(values))
        store.clear()
        assertFalse(CredentialStore.hasPairedMacs(values))
        // Legacy single-Mac key is recognized too.
        values.map["mac_id"] = "abcd1234"
        assertTrue(CredentialStore.hasPairedMacs(values))
    }

    @Test
    fun loadUsesCachedKeyScopeOnceForMultipleMacs() {
        var keyLookups = 0
        val countingSealer = object : TokenSealer {
            override fun hasKey(): Boolean {
                keyLookups++
                return sealer.hasKey()
            }

            override fun seal(plain: ByteArray, aad: ByteArray): SealedToken = sealer.seal(plain, aad)

            override fun open(sealed: SealedToken, aad: ByteArray): ByteArray {
                keyLookups++
                return sealer.open(sealed, aad)
            }

            override fun deleteKey() = sealer.deleteKey()

            override fun <T> withCachedKey(block: (TokenSealer) -> T): T {
                var loaded = false
                var has = false
                fun ensureKey(): Boolean {
                    if (!loaded) {
                        keyLookups++
                        has = sealer.hasKey()
                        loaded = true
                    }
                    return has
                }
                val scoped = object : TokenSealer {
                    override fun hasKey(): Boolean = ensureKey()
                    override fun seal(plain: ByteArray, aad: ByteArray) = sealer.seal(plain, aad)
                    override fun open(sealed: SealedToken, aad: ByteArray): ByteArray {
                        ensureKey()
                        return sealer.open(sealed, aad)
                    }
                    override fun deleteKey() = sealer.deleteKey()
                }
                return block(scoped)
            }
        }

        val multiStore = CredentialStore(values, countingSealer)
        for (i in 1..5) {
            multiStore.save(pairing("mac$i"))
        }
        keyLookups = 0
        val loaded = multiStore.load() as Stored.Found
        assertEquals(5, loaded.pairings.size)
        // 1 key lookup for all 5 Macs (vs 1 + 5 = 6 without caching).
        assertEquals(1, keyLookups)
    }
}
