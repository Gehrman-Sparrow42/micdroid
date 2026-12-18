package com.local.micdroid

import java.io.DataInputStream
import java.io.IOException
import java.io.OutputStream

/**
 * Protocol v2 (Wi-Fi), see docs/PROTOCOL.md.
 *
 * Control: TCP to the PC's port 5000, starting with the magic `PMC2`, then
 * frames of `u32 LE length` + UTF-8 JSON (`{"t": "...", ...}`).
 * Audio: UDP datagrams with a 16-byte header followed by length-prefixed
 * PCM frames (the current one, plus the previous one when redundancy is on),
 * encrypted with the session key ([AudioSealer]).
 */
object Protocol2 {
    val MAGIC = "PMC2".toByteArray(Charsets.US_ASCII)
    const val VERSION = 2
    const val HEADER_LEN = 16
    /** The PC's audio port; also where [Discovery] broadcasts. */
    const val UDP_PORT = 5001
    const val TYPE_AUDIO = 1
    const val FLAG_REDUNDANT = 1
    const val FLAG_MUTED = 2
    /** Payload is AES-GCM ciphertext + tag ([AudioSealer]). */
    const val FLAG_ENCRYPTED = 4
    const val CODEC_PCM16 = 0
    const val MAX_CONTROL_LEN = 64 * 1024

    /** Per-hop priority: DSCP EF (46) -> Wi-Fi WMM "voice" access class. */
    const val TRAFFIC_CLASS_EF = 0xB8

    /** Largest datagram we build: header + two 10 ms frames at 48 kHz. */
    fun maxPacketLen(frameSamples: Int) = HEADER_LEN + 2 * (2 + 2 * frameSamples)

    /**
     * Write an audio datagram into [out] and return its length. [pcm] holds
     * the current frame ([n] samples); [prev]/[prevBytes] the previous frame
     * as little-endian bytes when redundancy is on.
     */
    fun buildAudio(
        out: ByteArray,
        sessionId: Int,
        seq: Int,
        sampleIndex: Int,
        muted: Boolean,
        pcm: ShortArray,
        n: Int,
        prev: ByteArray?,
        prevBytes: Int,
    ): Int {
        var flags = if (muted) FLAG_MUTED else 0
        if (prev != null) flags = flags or FLAG_REDUNDANT
        out[0] = VERSION.toByte()
        out[1] = TYPE_AUDIO.toByte()
        out[2] = flags.toByte()
        out[3] = CODEC_PCM16.toByte()
        putIntLe(out, 4, sessionId)
        putIntLe(out, 8, seq)
        putIntLe(out, 12, sampleIndex)
        var p = HEADER_LEN
        putShortLe(out, p, n * 2)
        p += 2
        for (i in 0 until n) {
            val s = if (muted) 0 else pcm[i].toInt()
            out[p++] = (s and 0xFF).toByte()
            out[p++] = ((s shr 8) and 0xFF).toByte()
        }
        if (prev != null) {
            putShortLe(out, p, prevBytes)
            p += 2
            System.arraycopy(prev, 0, out, p, prevBytes)
            p += prevBytes
        }
        return p
    }

    /** Length-prefixed control frame. */
    fun frame(json: String): ByteArray {
        val body = json.toByteArray(Charsets.UTF_8)
        val out = ByteArray(4 + body.size)
        putIntLe(out, 0, body.size)
        System.arraycopy(body, 0, out, 4, body.size)
        return out
    }

    fun writeFrame(out: OutputStream, json: String) {
        out.write(frame(json))
        out.flush()
    }

    fun readFrame(input: DataInputStream): String {
        val b = ByteArray(4)
        input.readFully(b)
        val len = (b[0].toInt() and 0xFF) or ((b[1].toInt() and 0xFF) shl 8) or
            ((b[2].toInt() and 0xFF) shl 16) or ((b[3].toInt() and 0xFF) shl 24)
        if (len < 0 || len > MAX_CONTROL_LEN) throw IOException("control frame too large ($len)")
        val body = ByteArray(len)
        input.readFully(body)
        return String(body, Charsets.UTF_8)
    }

    private fun putIntLe(b: ByteArray, at: Int, v: Int) {
        b[at] = (v and 0xFF).toByte()
        b[at + 1] = ((v ushr 8) and 0xFF).toByte()
        b[at + 2] = ((v ushr 16) and 0xFF).toByte()
        b[at + 3] = ((v ushr 24) and 0xFF).toByte()
    }

    private fun putShortLe(b: ByteArray, at: Int, v: Int) {
        b[at] = (v and 0xFF).toByte()
        b[at + 1] = ((v ushr 8) and 0xFF).toByte()
    }
}
