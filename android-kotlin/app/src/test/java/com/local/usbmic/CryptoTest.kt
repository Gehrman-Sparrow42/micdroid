package com.local.usbmic

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Same vectors as `known_answers` in desktop-rust/src/crypto.rs (computed with Python). */
class CryptoTest {
    private val key = ByteArray(32) { it.toByte() }
    private val nonceC = ByteArray(16) { 1 }
    private val nonceS = ByteArray(16) { 2 }
    private val transcript = Crypto.transcript("phone-0001", "pc-00000001", nonceC, nonceS)

    private fun hex(b: ByteArray) = b.joinToString("") { "%02x".format(it) }

    @Test
    fun macsMatchThePc() {
        assertEquals(
            "c78070f3b50ef096f60fac28cf78ea839b5ca4b3ae16d95232d84521539c0533",
            hex(Crypto.mac(key, transcript, Crypto.ROLE_PHONE)),
        )
        val pc = Crypto.mac(key, transcript, Crypto.ROLE_PC)
        assertEquals("5f0178a5b7ee4ba5ae7df8c452e6bd9c79ef4be8b3699a260c99502ce01d89dc", hex(pc))
        assertTrue(Crypto.verifyMac(key, transcript, Crypto.ROLE_PC, pc))
        assertFalse(Crypto.verifyMac(key, transcript, Crypto.ROLE_PHONE, pc))
        assertFalse(Crypto.verifyMac(ByteArray(32), transcript, Crypto.ROLE_PC, pc))
    }

    @Test
    fun audioKeyAndPacketMatchThePc() {
        val ak = Crypto.audioKey(key, nonceC, nonceS)
        assertEquals("dce2c7392313cba990408d05c63fdfbb", hex(ak))
        val header = byteArrayOf(2, 1, 4, 0, 1, 2, 3, 4, 5, 0, 0, 0, 0x60, 0x09, 0, 0)
        val packet = header + byteArrayOf(4, 0) + "abcd".toByteArray()
        val out = ByteArray(packet.size + Crypto.TAG_LEN)
        val n = AudioSealer(ak).seal(packet, packet.size, out, 0x04030201, 5)
        assertEquals(packet.size + Crypto.TAG_LEN, n)
        assertArrayEquals(header, out.copyOf(16))
        assertEquals("f30305581e68f789ffb4f1061802a71eebf1487acf58", hex(out.copyOfRange(16, n)))
    }
}
