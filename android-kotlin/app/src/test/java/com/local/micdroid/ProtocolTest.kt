package com.local.micdroid

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Test

class ProtocolTest {
    @Test
    fun helloMatchesSpec() {
        val h = Protocol.hello(48000)
        assertEquals(16, h.size)
        assertArrayEquals("PMIC".toByteArray(), h.copyOfRange(0, 4))
        // version 1, channels 1
        assertArrayEquals(byteArrayOf(1, 0, 1, 0), h.copyOfRange(4, 8))
        // 48000 = 0x0000BB80 LE
        assertArrayEquals(byteArrayOf(0x80.toByte(), 0xBB.toByte(), 0, 0), h.copyOfRange(8, 12))
        // 16 bits, flags 0
        assertArrayEquals(byteArrayOf(16, 0, 0, 0), h.copyOfRange(12, 16))
        // flag bit 0: on standby
        assertArrayEquals(byteArrayOf(16, 0, 1, 0), Protocol.hello(48000, onStandby = true).copyOfRange(12, 16))
    }

    @Test
    fun pcmIsLittleEndian() {
        val out = ByteArray(6)
        Protocol.pcmToLe(shortArrayOf(1, -2, 0x1234), 3, out)
        assertArrayEquals(byteArrayOf(1, 0, 0xFE.toByte(), 0xFF.toByte(), 0x34, 0x12), out)
    }

    @Test
    fun wifiAudioPacketMatchesSpec() {
        val buf = ByteArray(Protocol2.maxPacketLen(2))
        val len = Protocol2.buildAudio(
            buf, sessionId = 0x11223344, seq = 7, sampleIndex = 0x0102,
            muted = false, pcm = shortArrayOf(1, -2), n = 2, prev = null, prevBytes = 0,
        )
        assertEquals(16 + 2 + 4, len)
        // version 2, type audio, flags 0, codec pcm16
        assertArrayEquals(byteArrayOf(2, 1, 0, 0), buf.copyOfRange(0, 4))
        assertArrayEquals(byteArrayOf(0x44, 0x33, 0x22, 0x11), buf.copyOfRange(4, 8))
        assertArrayEquals(byteArrayOf(7, 0, 0, 0), buf.copyOfRange(8, 12))
        assertArrayEquals(byteArrayOf(2, 1, 0, 0), buf.copyOfRange(12, 16))
        // u16 length 4, then samples LE
        assertArrayEquals(byteArrayOf(4, 0, 1, 0, 0xFE.toByte(), 0xFF.toByte()), buf.copyOfRange(16, 22))
    }

    @Test
    fun wifiPacketCarriesRedundantFrame() {
        val buf = ByteArray(Protocol2.maxPacketLen(2))
        val prev = byteArrayOf(9, 8, 7, 6)
        val len = Protocol2.buildAudio(buf, 1, 2, 3, muted = true, pcm = shortArrayOf(5, 5), n = 2, prev = prev, prevBytes = 4)
        assertEquals(16 + 2 + 4 + 2 + 4, len)
        assertEquals((Protocol2.FLAG_REDUNDANT or Protocol2.FLAG_MUTED).toByte(), buf[2])
        // muted: zeros in the primary frame
        assertArrayEquals(byteArrayOf(4, 0, 0, 0, 0, 0), buf.copyOfRange(16, 22))
        assertArrayEquals(byteArrayOf(4, 0, 9, 8, 7, 6), buf.copyOfRange(22, 28))
    }

    @Test
    fun controlFrameIsLengthPrefixed() {
        val f = Protocol2.frame("{\"t\":\"bye\"}")
        assertArrayEquals(byteArrayOf(11, 0, 0, 0), f.copyOfRange(0, 4))
        assertEquals("{\"t\":\"bye\"}", String(f, 4, f.size - 4))
    }

    @Test
    fun peakHandlesExtremes() {
        assertEquals(1f, Protocol.peak(shortArrayOf(0, Short.MIN_VALUE), 2), 1e-6f)
        assertEquals(0.5f, Protocol.peak(shortArrayOf(16384, -100), 2), 1e-4f)
        assertEquals(0f, Protocol.peak(shortArrayOf(), 0), 0f)
    }
}
