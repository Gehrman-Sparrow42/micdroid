package com.local.micdroid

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
            "5b537e89c9f3f6a2b688e384f96e208b6c30efde6815b30bcee92723bc543d96",
            hex(Crypto.mac(key, transcript, Crypto.ROLE_PHONE)),
        )
        val pc = Crypto.mac(key, transcript, Crypto.ROLE_PC)
        assertEquals("a9f110df05d228e085291929b46d43d9630c7a2099f1186c8d6c10d4c2c1469e", hex(pc))
        assertTrue(Crypto.verifyMac(key, transcript, Crypto.ROLE_PC, pc))
        assertFalse(Crypto.verifyMac(key, transcript, Crypto.ROLE_PHONE, pc))
        assertFalse(Crypto.verifyMac(ByteArray(32), transcript, Crypto.ROLE_PC, pc))
    }

    @Test
    fun audioKeyAndPacketMatchThePc() {
        val ak = Crypto.audioKey(key, nonceC, nonceS)
        assertEquals("1a2521112964de15df5c73b98b625a71", hex(ak))
        val header = byteArrayOf(2, 1, 4, 0, 1, 2, 3, 4, 5, 0, 0, 0, 0x60, 0x09, 0, 0)
        val packet = header + byteArrayOf(4, 0) + "abcd".toByteArray()
        val out = ByteArray(packet.size + Crypto.TAG_LEN)
        val n = AudioSealer(ak).seal(packet, packet.size, out, 0x04030201, 5)
        assertEquals(packet.size + Crypto.TAG_LEN, n)
        assertArrayEquals(header, out.copyOf(16))
        assertEquals("faa9ee0f61d10f6c25cedef40624ee0653ee30800714", hex(out.copyOfRange(16, n)))
    }
}
