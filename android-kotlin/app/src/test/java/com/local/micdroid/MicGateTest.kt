package com.local.micdroid

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class MicGateTest {
    @Test
    fun closesSoonAfterThePcIsGone() {
        val g = MicGate(startedAt = 0, graceMs = 5000)
        assertTrue(g.open(3_600_000, connected = true))
        assertTrue(g.open(3_604_999, connected = false))
        assertFalse(g.open(3_605_000, connected = false))
    }

    @Test
    fun staysOpenAcrossAShortReconnect() {
        val g = MicGate(startedAt = 0, graceMs = 5000)
        assertTrue(g.open(10_000, connected = true))
        assertTrue(g.open(13_000, connected = false))
        assertTrue(g.open(14_000, connected = true))
        assertTrue(g.open(18_000, connected = false))
    }

    @Test
    fun startingWithoutAPcClosesToo() {
        val g = MicGate(startedAt = 1000, graceMs = 5000)
        assertTrue(g.open(5_999, connected = false))
        assertFalse(g.open(6_000, connected = false))
    }

    @Test
    fun reopensWhenThePcComesBack() {
        val g = MicGate(startedAt = 0, graceMs = 5000)
        assertFalse(g.open(600_000, connected = false))
        assertTrue(g.open(600_010, connected = true))
    }
}
