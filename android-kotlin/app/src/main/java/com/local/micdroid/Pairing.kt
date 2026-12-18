package com.local.micdroid

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Log
import androidx.core.content.edit
import org.json.JSONObject
import java.io.DataInputStream
import java.io.IOException
import java.net.InetSocketAddress
import java.net.Socket
import java.security.KeyStore
import java.util.UUID
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/** The PC refused the session because this phone has no (valid) pairing key for it. */
class NotPairedException(message: String) : IOException(message)

/**
 * Pairing keys shared with PCs, one per PC id. A phone pairs over USB: it
 * asks the PC at the end of the adb tunnel for a key (`pair_request`), which
 * then authenticates its Wi-Fi sessions.
 *
 * Keys are kept in SharedPreferences, encrypted with an AES key that lives
 * in the Android Keystore and never leaves it.
 */
object Pairing {
    private const val TAG = "MicDroid"
    private const val PREFS = "pairing"
    private const val ALIAS = "micdroid-pairing"
    private const val PC_PREFIX = "pc."

    fun deviceId(context: Context): String {
        val p = prefs(context)
        p.getString("device_id", null)?.let { return it }
        val id = UUID.randomUUID().toString()
        p.edit { putString("device_id", id) }
        return id
    }

    /** The pairing key for [pcId], or null if not paired (or the Keystore lost its key). */
    fun key(context: Context, pcId: String): ByteArray? {
        val s = prefs(context).getString(PC_PREFIX + pcId, null) ?: return null
        return try {
            val j = JSONObject(s)
            val c = Cipher.getInstance("AES/GCM/NoPadding")
            c.init(Cipher.DECRYPT_MODE, wrapKey(), GCMParameterSpec(128, Crypto.unb64(j.getString("iv"))))
            c.doFinal(Crypto.unb64(j.getString("key")))
        } catch (e: Exception) {
            Log.w(TAG, "cannot unlock the pairing key for $pcId: $e")
            null
        }
    }

    /** Names of the PCs this phone is paired with. */
    fun pcNames(context: Context): List<String> =
        prefs(context).all.filterKeys { it.startsWith(PC_PREFIX) }.values.mapNotNull {
            runCatching { JSONObject(it as String).getString("name") }.getOrNull()
        }

    private fun save(context: Context, pcId: String, pcName: String, key: ByteArray) {
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.ENCRYPT_MODE, wrapKey())
        val j = JSONObject()
            .put("name", pcName)
            .put("iv", Crypto.b64(c.iv))
            .put("key", Crypto.b64(c.doFinal(key)))
        prefs(context).edit { putString(PC_PREFIX + pcId, j.toString()) }
    }

    /**
     * Ask the PC at the end of the USB tunnel for a pairing key and store it.
     * Returns the PC's name. Fails quickly when there is no tunnel or no PC app.
     */
    fun pairOverUsb(context: Context): String {
        Socket().use { s ->
            s.tcpNoDelay = true
            s.connect(InetSocketAddress("127.0.0.1", Protocol.PORT), 1000)
            s.soTimeout = 2000
            val out = s.getOutputStream()
            out.write(Protocol2.MAGIC)
            val req = JSONObject()
                .put("t", "pair_request")
                .put("device_id", deviceId(context))
                .put("device_name", WifiLink.deviceName())
            Protocol2.writeFrame(out, req.toString())
            val reply = JSONObject(Protocol2.readFrame(DataInputStream(s.getInputStream())))
            when (reply.optString("t")) {
                "pair" -> {
                    val key = Crypto.unb64(reply.getString("key"))
                    if (key.size != Crypto.KEY_LEN) throw IOException("bad pairing key")
                    val name = reply.optString("pc_name", "PC")
                    save(context, reply.getString("pc_id"), name, key)
                    Log.i(TAG, "paired with $name over USB")
                    return name
                }
                "reject" -> throw IOException("PC refused pairing: ${reply.optString("reason")}")
                else -> throw IOException("unexpected reply: ${reply.optString("t")}")
            }
        }
    }

    private fun prefs(context: Context) =
        context.applicationContext.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    private fun wrapKey(): SecretKey {
        val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (ks.getEntry(ALIAS, null) as? KeyStore.SecretKeyEntry)?.let { return it.secretKey }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        gen.init(
            KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return gen.generateKey()
    }
}
