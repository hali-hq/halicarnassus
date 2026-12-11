package com.halicarnassus.android.data

import android.content.Context
import android.content.SharedPreferences
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import androidx.core.content.edit
import com.halicarnassus.core.MacPaths
import java.security.GeneralSecurityException
import java.security.KeyStore
import java.security.UnrecoverableKeyException
import java.util.Base64
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/** What [CredentialStore.load] found. */
sealed interface Stored {
    /** Every paired Mac, in the order they were paired, and the one last chosen. */
    data class Found(val pairings: List<Pairing>, val active: String?) : Stored

    /** It's there but couldn't be read just now (a Keystore hiccup): kept, try again. */
    data class Unreadable(val error: Exception) : Stored
}

/** A Mac this device is paired with, and where it can be reached. */
data class Pairing(val paths: MacPaths, val deviceId: String, val token: String, val hostName: String) {
    /** Never the token: this may end up in a log or a crash report. */
    override fun toString() = "Pairing(paths=$paths, deviceId=$deviceId, hostName=$hostName)"
}

/** Plain key/value storage: the app's preferences, or a map in tests. */
interface KeyValues {
    fun get(key: String): String?

    /** Sets (or, for null, removes) every key at once, durably. */
    fun write(changes: Map<String, String?>)

    fun clearAll()
}

/** A token sealed with [TokenSealer.seal]. */
class SealedToken(val data: ByteArray, val iv: ByteArray)

/** Seals tokens to a key that never leaves the device. */
interface TokenSealer {
    /** There's a key to open tokens with (reading never makes one). */
    fun hasKey(): Boolean

    fun seal(plain: ByteArray, aad: ByteArray): SealedToken

    /** Throws [GeneralSecurityException] (or anything) when it can't open. */
    fun open(sealed: SealedToken, aad: ByteArray): ByteArray

    fun deleteKey()

    /**
     * Run [block] with a sealer that reuses any key looked up during this batch
     * (e.g. [CredentialStore.load]), avoiding repeated Android Keystore IPCs.
     */
    fun <T> withCachedKey(block: (TokenSealer) -> T): T = block(this)
}

/**
 * Keeps the pairings, one per Mac (by its id), plus which one was last
 * chosen. Each device token is encrypted with an AES key that lives in the
 * Android Keystore (hardware-backed where the phone has it) and never leaves
 * it; the rest is plain preferences, excluded from backups. One key seals
 * every token: each is bound to its own Mac and device id.
 *
 * An earlier version kept one Mac under flat keys (`mac_id`, `token`, ...):
 * the first [load] moves it into the list, so upgrading keeps the pairing.
 */
class CredentialStore(private val prefs: KeyValues, private val sealer: TokenSealer) {
    constructor(context: Context) : this(
        PrefsKeyValues(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)),
        KeystoreSealer(),
    )

    /** Off the main thread: the Keystore can be slow. */
    fun load(): Stored {
        migrate()
        val ids = hostIds()
        if (ids.isEmpty()) return Stored.Found(emptyList(), null)
        return sealer.withCachedKey { activeSealer ->
            val hasKey = try {
                activeSealer.hasKey()
            } catch (e: Exception) {
                // It will never open, as when it's gone; anything else is a hiccup: keep it.
                if (e is KeyPermanentlyInvalidatedException || e is UnrecoverableKeyException) false
                else return@withCachedKey Stored.Unreadable(e)
            }
            if (!hasKey) {
                // The key is gone (a restore onto another phone, a cleared Keystore): pair again.
                clear()
                return@withCachedKey Stored.Found(emptyList(), null)
            }
            val found = ArrayList<Pairing>(ids.size)
            val broken = ArrayList<String>()
            for (id in ids) {
                when (val read = read(id, activeSealer)) {
                    is Read.Ok -> found += read.pairing
                    Read.Broken -> broken += id
                    is Read.Later -> return@withCachedKey Stored.Unreadable(read.error)
                }
            }
            broken.forEach(::remove)
            val active = prefs.get(ACTIVE)?.takeIf { id -> found.any { it.paths.macId == id } }
                ?: found.firstOrNull()?.paths?.macId
            Stored.Found(found, active)
        }
    }

    private sealed interface Read {
        data class Ok(val pairing: Pairing) : Read

        /** It will never open: dropped. */
        data object Broken : Read

        /** A hiccup: keep it, try again. */
        data class Later(val error: Exception) : Read
    }

    private fun read(macId: String, activeSealer: TokenSealer): Read {
        val deviceId = prefs.get(key(macId, DEVICE_ID)) ?: return Read.Broken
        val sealed = prefs.get(key(macId, TOKEN)) ?: return Read.Broken
        val iv = prefs.get(key(macId, TOKEN_IV)) ?: return Read.Broken
        val token = try {
            String(activeSealer.open(SealedToken(decode(sealed), decode(iv)), aad(macId, deviceId)), Charsets.UTF_8)
        } catch (e: GeneralSecurityException) {
            // Tampered, or the key was invalidated: it will never open.
            if (e is AEADBadTagException || e is KeyPermanentlyInvalidatedException || e is UnrecoverableKeyException) {
                return Read.Broken
            }
            return Read.Later(e)
        } catch (_: IllegalArgumentException) {
            // Not base64: the stored blob is damaged.
            return Read.Broken
        } catch (e: Exception) {
            // Anything else (an IOException, a ProviderException from a
            // Keystore that's busy or broken): keep it, let the user retry.
            return Read.Later(e)
        }
        val paths = MacPaths(macId, prefs.get(key(macId, TAILNET)), prefs.get(key(macId, LAN)))
        return Read.Ok(Pairing(paths, deviceId, token, prefs.get(key(macId, HOST_NAME)) ?: macId))
    }

    /**
     * Keep `pairing`: the same Mac again replaces its entry where it is, a
     * new one goes last. Either way it becomes the chosen one.
     */
    fun save(pairing: Pairing) {
        val macId = pairing.paths.macId
        require(validId(macId)) { "not a computer id" }
        val sealed = sealer.seal(pairing.token.toByteArray(Charsets.UTF_8), aad(macId, pairing.deviceId))
        val ids = hostIds()
        val changes = paths(pairing.paths) + mapOf(
            key(macId, DEVICE_ID) to pairing.deviceId,
            key(macId, HOST_NAME) to pairing.hostName,
            key(macId, TOKEN) to encode(sealed.data),
            key(macId, TOKEN_IV) to encode(sealed.iv),
            HOSTS to (if (macId in ids) ids else ids + macId).joinToString(SEPARATOR),
            ACTIVE to macId,
        )
        prefs.write(changes)
    }

    /** Where a paired Mac can be reached now (not secret, not in the AAD: it changes). */
    fun savePaths(paths: MacPaths) {
        if (paths.macId !in hostIds()) return
        prefs.write(paths(paths))
    }

    /** Remember which Mac the user chose (if it's paired). */
    fun setActive(macId: String) {
        if (macId in hostIds()) prefs.write(mapOf(ACTIVE to macId))
    }

    /**
     * Forget one Mac; the others stay, and if it was the chosen one the next
     * along is (as [MachineRegistry.remove] does). Forgetting the last clears everything.
     */
    fun remove(macId: String) {
        val ids = hostIds()
        if (macId !in ids) return
        val rest = ids - macId
        if (rest.isEmpty()) return clear()
        val changes = HashMap<String, String?>()
        FIELDS.forEach { changes[key(macId, it)] = null }
        changes[HOSTS] = rest.joinToString(SEPARATOR)
        if (prefs.get(ACTIVE) == macId) changes[ACTIVE] = rest.getOrNull(ids.indexOf(macId)) ?: rest.last()
        prefs.write(changes)
    }

    /** Forget every Mac. */
    fun clear() {
        prefs.clearAll()
        val _ = runCatching { sealer.deleteKey() }
    }

    private fun hostIds(): List<String> =
        prefs.get(HOSTS)?.split(SEPARATOR)?.filter { it.isNotEmpty() }?.distinct().orEmpty()

    /** Move an earlier version's one pairing into the list, keeping its sealed token as it is. */
    private fun migrate() {
        if (prefs.get(HOSTS) != null) return
        val macId = prefs.get(OLD_MAC_ID)
        if (macId == null || !validId(macId)) {
            // Nothing, or a format older still (no Mac id): it can't be used.
            if (prefs.get(OLDEST_HOST) != null || macId != null) clear()
            return
        }
        val changes = HashMap<String, String?>()
        for (field in FIELDS) {
            changes[key(macId, field)] = prefs.get(field)
            changes[field] = null
        }
        changes[OLD_MAC_ID] = null
        changes[HOSTS] = macId
        changes[ACTIVE] = macId
        prefs.write(changes)
    }

    private fun paths(paths: MacPaths) = mapOf(
        key(paths.macId, TAILNET) to paths.tailnet,
        key(paths.macId, LAN) to paths.lan,
    )

    /**
     * The token is sealed to its Mac's id and the device id: swapping the
     * stored Mac (to use the token with another) makes it fail to open. The
     * paths aren't in it: they change, and the handshake proves the Mac.
     */
    private fun aad(macId: String, deviceId: String) = "hal-token/2\n$macId\n$deviceId".toByteArray(Charsets.UTF_8)

    private fun encode(bytes: ByteArray) = Base64.getEncoder().encodeToString(bytes)

    private fun decode(text: String) = Base64.getDecoder().decode(text)

    companion object {
        internal const val PREFS_NAME = "pairing"
        internal const val HOSTS = "hosts"
        internal const val ACTIVE = "active"
        internal const val SEPARATOR = ","
        internal const val OLDEST_HOST = "host"
        internal const val OLD_MAC_ID = "mac_id"
        internal const val TAILNET = "tailnet"
        internal const val LAN = "lan"
        internal const val DEVICE_ID = "device_id"
        internal const val HOST_NAME = "host_name"
        internal const val TOKEN = "token"
        internal const val TOKEN_IV = "token_iv"
        internal val FIELDS = listOf(TAILNET, LAN, DEVICE_ID, HOST_NAME, TOKEN, TOKEN_IV)

        internal fun key(macId: String, field: String) = "mac/$macId/$field"

        /** Ids are what the core checked (hex); nothing that could break the list or the keys. */
        internal fun validId(macId: String) = macId.isNotEmpty() && macId.all { it.isLetterOrDigit() || it == '-' || it == '_' }

        /** Cheap check for boot receivers: true if any paired Mac record exists in preferences. */
        fun hasPairedMacs(context: Context): Boolean =
            hasPairedMacs(PrefsKeyValues(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)))

        internal fun hasPairedMacs(prefs: KeyValues): Boolean {
            val hosts = prefs.get(HOSTS)
            if (!hosts.isNullOrBlank()) {
                return hosts.split(SEPARATOR).any { it.isNotEmpty() }
            }
            val oldMacId = prefs.get(OLD_MAC_ID)
            return oldMacId != null && validId(oldMacId)
        }
    }
}

/** [KeyValues] in the app's preferences, committed at once. */
class PrefsKeyValues(private val prefs: SharedPreferences) : KeyValues {
    override fun get(key: String): String? = prefs.getString(key, null)

    override fun write(changes: Map<String, String?>) = prefs.edit(commit = true) {
        for ((key, value) in changes) if (value != null) putString(key, value) else remove(key)
    }

    override fun clearAll() = prefs.edit(commit = true) { clear() }
}

/** [TokenSealer] with an AES-GCM key in the Android Keystore. */
class KeystoreSealer : TokenSealer {
    override fun hasKey() = existingKey() != null

    override fun seal(plain: ByteArray, aad: ByteArray): SealedToken {
        val cipher = Cipher.getInstance(TRANSFORMATION).apply { init(Cipher.ENCRYPT_MODE, key()) }
        cipher.updateAAD(aad)
        return SealedToken(cipher.doFinal(plain), cipher.iv)
    }

    override fun open(sealed: SealedToken, aad: ByteArray): ByteArray =
        openWithKey(existingKey(), sealed, aad)

    override fun <T> withCachedKey(block: (TokenSealer) -> T): T {
        var loaded = false
        var cached: SecretKey? = null
        fun lookup(): SecretKey? {
            if (!loaded) {
                cached = existingKey()
                loaded = true
            }
            return cached
        }
        val scoped = object : TokenSealer {
            override fun hasKey(): Boolean = lookup() != null
            override fun seal(plain: ByteArray, aad: ByteArray): SealedToken =
                this@KeystoreSealer.seal(plain, aad)
            override fun open(sealed: SealedToken, aad: ByteArray): ByteArray =
                openWithKey(lookup(), sealed, aad)
            override fun deleteKey() {
                loaded = true
                cached = null
                this@KeystoreSealer.deleteKey()
            }
        }
        return block(scoped)
    }

    private fun openWithKey(key: SecretKey?, sealed: SealedToken, aad: ByteArray): ByteArray {
        val secretKey = key ?: throw UnrecoverableKeyException("no key")
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.DECRYPT_MODE, secretKey, GCMParameterSpec(128, sealed.iv))
        cipher.updateAAD(aad)
        return cipher.doFinal(sealed.data)
    }

    override fun deleteKey() = keyStore().deleteEntry(KEY_ALIAS)

    private fun keyStore(): KeyStore = KeyStore.getInstance(KEYSTORE).apply { load(null) }

    /** The key, if there is one: reading never makes a new one. */
    private fun existingKey(): SecretKey? =
        (keyStore().getEntry(KEY_ALIAS, null) as? KeyStore.SecretKeyEntry)?.secretKey

    /** The key, made on first use (when saving). */
    private fun key(): SecretKey {
        existingKey()?.let { return it }
        val spec = KeyGenParameterSpec.Builder(
            KEY_ALIAS,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
        )
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .build()
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE)
            .apply { init(spec) }
            .generateKey()
    }

    private companion object {
        const val KEYSTORE = "AndroidKeyStore"
        const val KEY_ALIAS = "hal-device-token"
        const val TRANSFORMATION = "AES/GCM/NoPadding"
    }
}
