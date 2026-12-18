package com.local.micdroid

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class CaptureClockTest {
    @Test
    fun noAnchorBeforeAudio() {
        assertNull(CaptureClock(48_000).anchor())
    }

    @Test
    fun earliestReadWins() {
        val c = CaptureClock(48_000)
        // 10 ms chunks read on time at 1.010 s, 1.020 s; one read 15 ms late.
        c.onSent(480, 1_010_000)
        c.onSent(960, 1_020_000)
        c.onSent(1440, 1_045_000)
        // Sample 1440 was captured at 1.030 s (the late read does not count).
        assertEquals(1440L to 1_030_000L, c.anchor())
        // The previous window still counts once.
        c.onSent(1920, 1_060_000) // 20 ms late
        assertEquals(1920L to 1_040_000L, c.anchor())
        // Now only the late window is left.
        assertEquals(1920L to 1_060_000L, c.anchor())
    }

    @Test
    fun indexPastIntMaxIsSentUnsigned() {
        // After 2^31 samples (~12 h) the Int index turns negative; the
        // protocol field is a u32 and the time keeps counting forward.
        val c = CaptureClock(48_000)
        val half = 1L shl 31
        c.onSent(Int.MIN_VALUE, half * 1_000_000 / 48_000)
        c.onSent(Int.MIN_VALUE + 480, half * 1_000_000 / 48_000 + 10_000)
        val (s, t) = c.anchor()!!
        assertEquals(half + 480, s)
        assertEquals(half * 1_000_000 / 48_000 + 10_000, t)
    }
}
