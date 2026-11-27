package com.halicarnassus.android.data

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import androidx.core.content.edit
import android.security.keystore.KeyPermanentlyInvalidatedException
import java.security.GeneralSecurityException
import java.security.KeyStore
import java.security.UnrecoverableKeyException
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import com.halicarnassus.core.MacPaths

/** What [CredentialStore.load] found. */
sealed interface Stored {
    data object Nothing : Stored

    data class Found(val pairing: Pairing) : Stored

    /** It's there but couldn't be read just now (a Keystore hiccup): kept, try again. */
    data class Unreadable(val error: Exception) : Stored
}

/** The Mac this device is paired with, and where it can be reached. */
data class Pairing(val paths: MacPaths, val deviceId: String, val token: String, val hostName: String) {
    /** Never the token: this may end up in a log or a crash report. */
    override fun toString() = "Pairing(paths=$paths, deviceId=$deviceId, hostName=$hostName)"
}

/**
 * Keeps the pairing. The device token is encrypted with an AES key that lives
 * in the Android Keystore (hardware-backed where the phone has it) and never
 * leaves it; the rest is plain preferences, excluded from backups.
 */
class CredentialStore(context: Context) {
    private val prefs = context.getSharedPreferences("pairing", Context.MODE_PRIVATE)

    /** Off the main thread: the Keystore can be slow. */
    fun load(): Stored {
        // Only this version's format: an older one (it kept a single host)
        // has no Mac id, so it's dropped and the phone pairs again.
        val macId = prefs.getString(MAC_ID, null) ?: return Stored.Nothing.also { clearOld() }
        val deviceId = prefs.getString(DEVICE_ID, null) ?: return Stored.Nothing
        val sealed = prefs.getString(TOKEN, null) ?: return Stored.Nothing
        val iv = prefs.getString(TOKEN_IV, null) ?: return Stored.Nothing
        val token = try {
            val key = existingKey()
            if (key == null) {
                // The key is gone (a restore onto another phone, a cleared Keystore): pair again.
                clear()
                return Stored.Nothing
            }
            decrypt(key, decode(sealed), decode(iv), aad(macId, deviceId))
        } catch (e: GeneralSecurityException) {
            if (e is AEADBadTagException || e is KeyPermanentlyInvalidatedException || e is UnrecoverableKeyException) {
                // It will never open: tampered, or the key was invalidated.
                clear()
                return Stored.Nothing
            }
            return Stored.Unreadable(e)
        } catch (e: IllegalArgumentException) {
            // Not base64: the stored blob is damaged.
            clear()
            return Stored.Nothing
        } catch (e: Exception) {
            // Anything else (an IOException, a ProviderException from a
            // Keystore that's busy or broken): keep it, let the user retry.
            return Stored.Unreadable(e)
        }
        val paths = MacPaths(macId, prefs.getString(TAILNET, null), prefs.getString(LAN, null))
        return Stored.Found(Pairing(paths, deviceId, token, prefs.getString(HOST_NAME, null) ?: macId))
    }

    fun save(pairing: Pairing) {
        val cipher = Cipher.getInstance(TRANSFORMATION).apply { init(Cipher.ENCRYPT_MODE, key()) }
        cipher.updateAAD(aad(pairing.paths.macId, pairing.deviceId))
        val sealed = cipher.doFinal(pairing.token.toByteArray(Charsets.UTF_8))
        prefs.edit(commit = true) {
            putPaths(pairing.paths)
            putString(DEVICE_ID, pairing.deviceId)
            putString(HOST_NAME, pairing.hostName)
            putString(TOKEN, encode(sealed))
            putString(TOKEN_IV, encode(cipher.iv))
        }
    }

    /** Where the paired Mac can be reached now (not secret, not in the AAD: it changes). */
    fun savePaths(paths: MacPaths) {
        if (prefs.getString(MAC_ID, null) != paths.macId) return
        prefs.edit(commit = true) { putPaths(paths) }
    }

    private fun android.content.SharedPreferences.Editor.putPaths(paths: MacPaths) {
        putString(MAC_ID, paths.macId)
        if (paths.tailnet != null) putString(TAILNET, paths.tailnet) else remove(TAILNET)
        if (paths.lan != null) putString(LAN, paths.lan) else remove(LAN)
    }

    /** An older version's pairing (no Mac id) can't be used: drop it. */
    private fun clearOld() {
        if (prefs.contains(OLD_HOST)) clear()
    }

    fun clear() {
        prefs.edit(commit = true) { clear() }
        runCatching { keyStore().deleteEntry(KEY_ALIAS) }
    }

    /**
     * The token is sealed to its Mac's id and the device id: swapping the
     * stored Mac (to use the token with another) makes it fail to open. The
     * paths aren't in it: they change, and the handshake proves the Mac.
     */
    private fun aad(macId: String, deviceId: String) = "hal-token/2\n$macId\n$deviceId".toByteArray(Charsets.UTF_8)

    private fun decrypt(key: SecretKey, sealed: ByteArray, iv: ByteArray, aad: ByteArray): String {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, iv))
        cipher.updateAAD(aad)
        return String(cipher.doFinal(sealed), Charsets.UTF_8)
    }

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

    private fun encode(bytes: ByteArray) = Base64.encodeToString(bytes, Base64.NO_WRAP)

    private fun decode(text: String) = Base64.decode(text, Base64.NO_WRAP)

    private companion object {
        const val KEYSTORE = "AndroidKeyStore"
        const val KEY_ALIAS = "hal-device-token"
        const val TRANSFORMATION = "AES/GCM/NoPadding"
        const val OLD_HOST = "host"
        const val MAC_ID = "mac_id"
        const val TAILNET = "tailnet"
        const val LAN = "lan"
        const val DEVICE_ID = "device_id"
        const val HOST_NAME = "host_name"
        const val TOKEN = "token"
        const val TOKEN_IV = "token_iv"
    }
}
