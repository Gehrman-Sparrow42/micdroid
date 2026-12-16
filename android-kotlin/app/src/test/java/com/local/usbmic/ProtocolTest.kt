package com.local.usbmic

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
    }

    @Test
    fun pcmIsLittleEndian() {
        val out = ByteArray(6)
        Protocol.pcmToLe(shortArrayOf(1, -2, 0x1234), 3, out)
        assertArrayEquals(byteArrayOf(1, 0, 0xFE.toByte(), 0xFF.toByte(), 0x34, 0x12), out)
    }

    @Test
    fun peakHandlesExtremes() {
        assertEquals(1f, Protocol.peak(shortArrayOf(0, Short.MIN_VALUE), 2), 1e-6f)
        assertEquals(0.5f, Protocol.peak(shortArrayOf(16384, -100), 2), 1e-4f)
        assertEquals(0f, Protocol.peak(shortArrayOf(), 0), 0f)
    }
}
