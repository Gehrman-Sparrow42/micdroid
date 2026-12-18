package com.local.micdroid

import java.security.MessageDigest
import java.security.SecureRandom
import java.util.Base64
import javax.crypto.Cipher
import javax.crypto.Mac
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec

/**
 * The v2 handshake MACs and audio encryption; the PC side is
 * `desktop-rust/src/crypto.rs`, which documents the scheme.
 */
object Crypto {
    const val KEY_LEN = 32
    const val NONCE_LEN = 16
    const val TAG_LEN = 16
    const val ROLE_PHONE = "cli"
    const val ROLE_PC = "srv"

    private val rng = SecureRandom()

    fun randomBytes(n: Int) = ByteArray(n).also { rng.nextBytes(it) }

    fun b64(b: ByteArray): String = Base64.getEncoder().encodeToString(b)

    fun unb64(s: String): ByteArray = Base64.getDecoder().decode(s.trim())

    fun transcript(deviceId: String, pcId: String, nonceC: ByteArray, nonceS: ByteArray) =
        "micdroid-v2\n$deviceId\n$pcId\n${b64(nonceC)}\n${b64(nonceS)}"

    fun mac(key: ByteArray, transcript: String, role: String): ByteArray =
        hmac(key, "$transcript\n$role".toByteArray(Charsets.UTF_8))

    /** Constant-time check of the other side's MAC. */
    fun verifyMac(key: ByteArray, transcript: String, role: String, tag: ByteArray) =
        MessageDigest.isEqual(mac(key, transcript, role), tag)

    /** HKDF-SHA256(ikm = key, salt = nonceC || nonceS, info = "micdroid audio v2"), 16 bytes. */
    fun audioKey(key: ByteArray, nonceC: ByteArray, nonceS: ByteArray): ByteArray {
        val prk = hmac(nonceC + nonceS, key)
        return hmac(prk, "micdroid audio v2".toByteArray(Charsets.US_ASCII) + byteArrayOf(1)).copyOf(16)
    }

    private fun hmac(key: ByteArray, data: ByteArray): ByteArray =
        Mac.getInstance("HmacSHA256").run {
            init(SecretKeySpec(key, "HmacSHA256"))
            doFinal(data)
        }
}

/** AES-128-GCM for one session's audio packets (header authenticated, payload encrypted). */
class AudioSealer(key: ByteArray) {
    private val spec = SecretKeySpec(key, "AES")
    private val cipher = Cipher.getInstance("AES/GCM/NoPadding")
    private val nonce = ByteArray(12)

    /**
     * Encrypt the payload of the [len]-byte packet in [packet] into [out]
     * (header copied, ciphertext and tag after it) and return the length.
     * The header must already carry [Protocol2.FLAG_ENCRYPTED].
     */
    fun seal(packet: ByteArray, len: Int, out: ByteArray, sessionId: Int, seq: Int): Int {
        putIntLe(nonce, 0, sessionId)
        putIntLe(nonce, 4, seq)
        cipher.init(Cipher.ENCRYPT_MODE, spec, GCMParameterSpec(Crypto.TAG_LEN * 8, nonce))
        cipher.updateAAD(packet, 0, Protocol2.HEADER_LEN)
        System.arraycopy(packet, 0, out, 0, Protocol2.HEADER_LEN)
        val n = cipher.doFinal(packet, Protocol2.HEADER_LEN, len - Protocol2.HEADER_LEN, out, Protocol2.HEADER_LEN)
        return Protocol2.HEADER_LEN + n
    }

    private fun putIntLe(b: ByteArray, at: Int, v: Int) {
        for (i in 0 until 4) b[at + i] = (v ushr (8 * i)).toByte()
    }
}
