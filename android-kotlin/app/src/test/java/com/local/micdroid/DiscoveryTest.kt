package com.local.micdroid

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.InetAddress

class DiscoveryTest {
    private fun ip(s: String) = InetAddress.getByName(s).address.fold(0) { acc, b -> (acc shl 8) or (b.toInt() and 0xFF) }

    @Test
    fun slash24() {
        val n = Discovery.Subnet(ip("192.168.1.141"), 24)
        assertEquals("192.168.1.255", n.broadcast().hostAddress)
        val hosts = n.hosts().map { it.hostAddress }
        assertEquals(253, hosts.size)
        assertEquals("192.168.1.1", hosts.first())
        assertEquals("192.168.1.254", hosts.last())
        assertFalse("192.168.1.141" in hosts)
    }

    @Test
    fun bigSubnetIsCappedAroundUs() {
        val n = Discovery.Subnet(ip("10.0.200.7"), 16)
        assertEquals("10.0.255.255", n.broadcast().hostAddress)
        val hosts = n.hosts().map { it.hostAddress }
        assertTrue(hosts.size <= Discovery.MAX_SWEEP)
        assertTrue("10.0.199.250" in hosts)
        assertTrue("10.0.201.250" in hosts)
        assertFalse("10.0.200.7" in hosts)
    }
}
