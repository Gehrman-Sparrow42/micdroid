package com.local.micdroid

import java.nio.ByteBuffer
import java.nio.ByteOrder

/** Wire protocol v1, see docs/PROTOCOL.md. */
object Protocol {
    const val PORT = 5000
    const val VERSION: Short = 1
    const val HELLO_LEN = 16
    val ACK_OK = "PMOK".toByteArray(Charsets.US_ASCII)
    val ACK_ERR = "PMER".toByteArray(Charsets.US_ASCII)

    /** Hello flag: on standby, waiting to hear whether the PC wants the microphone. */
    private const val FLAG_ON_STANDBY = 1

    fun hello(sampleRate: Int, channels: Int = 1, bits: Int = 16, onStandby: Boolean = false): ByteArray =
        ByteBuffer.allocate(HELLO_LEN).order(ByteOrder.LITTLE_ENDIAN).apply {
            put("PMIC".toByteArray(Charsets.US_ASCII))
            putShort(VERSION)
            putShort(channels.toShort())
            putInt(sampleRate)
            putShort(bits.toShort())
            putShort((if (onStandby) FLAG_ON_STANDBY else 0).toShort()) // flags
        }.array()

    /** Convert i16 samples to little-endian bytes into [out] (size >= 2*count). */
    fun pcmToLe(samples: ShortArray, count: Int, out: ByteArray) {
        for (i in 0 until count) {
            val s = samples[i].toInt()
            out[2 * i] = (s and 0xFF).toByte()
            out[2 * i + 1] = ((s shr 8) and 0xFF).toByte()
        }
    }

    /** Peak level 0..1 of the first [count] samples. */
    fun peak(samples: ShortArray, count: Int): Float {
        var m = 0
        for (i in 0 until count) {
            val a = kotlin.math.abs(samples[i].toInt())
            if (a > m) m = a
        }
        return (m / 32768f).coerceAtMost(1f)
    }
}
