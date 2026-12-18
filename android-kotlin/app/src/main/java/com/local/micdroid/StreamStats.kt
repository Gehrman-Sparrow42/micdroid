package com.local.micdroid

/**
 * Timing statistics for the capture loop, reported every [windowMs].
 *
 * Used to diagnose OS throttling: if the capture thread is starved (e.g.
 * when the screen is off), read gaps grow beyond the 10 ms chunk size and,
 * once they exceed the AudioRecord buffer, the HAL drops audio. That shows
 * up as `lost` (HAL frames that were never delivered to us).
 */
class StreamStats(private val bufferFrames: Int, private val windowMs: Long = 5000) {
    private var windowStart = -1L
    private var lastReadAt = -1L
    private var framesRead = 0L
    private var maxReadGapMs = 0L
    private var lateReads = 0
    private var maxWriteMs = 0L
    private var halStartPos = -1L
    private var framesAtHalStart = 0L

    data class Report(
        val seconds: Double,
        val effectiveRate: Double,
        val maxReadGapMs: Long,
        val lateReads: Int,
        val maxWriteMs: Long,
        /** Frames the HAL captured but we never got (overrun). -1 if unknown. */
        val lostFrames: Long,
    ) {
        override fun toString() =
            "rate=%.0f Hz, maxReadGap=%d ms, lateReads(>30ms)=%d, maxWrite=%d ms, lost=%s".format(
                effectiveRate, maxReadGapMs, lateReads, maxWriteMs,
                if (lostFrames < 0) "?" else "$lostFrames frames",
            )
    }

    fun onRead(nowMs: Long, frames: Int) {
        if (windowStart < 0) windowStart = nowMs
        if (lastReadAt >= 0) {
            val gap = nowMs - lastReadAt
            if (gap > maxReadGapMs) maxReadGapMs = gap
            if (gap > 30) lateReads++
        }
        lastReadAt = nowMs
        framesRead += frames
    }

    fun onWrite(durationMs: Long) {
        if (durationMs > maxWriteMs) maxWriteMs = durationMs
    }

    /** HAL capture position (AudioRecord.getTimestamp), if available. */
    fun onHalPosition(position: Long) {
        if (halStartPos < 0) {
            halStartPos = position
            framesAtHalStart = framesRead
        }
        lastHalPos = position
    }

    private var lastHalPos = -1L

    /** Returns a report and starts a new window once [windowMs] has passed. */
    fun maybeReport(nowMs: Long): Report? {
        if (windowStart < 0 || nowMs - windowStart < windowMs) return null
        val secs = (nowMs - windowStart) / 1000.0
        val lost = if (halStartPos >= 0 && lastHalPos >= halStartPos) {
            // The HAL advanced by halDelta while we consumed readDelta; any
            // difference larger than the AudioRecord buffer was dropped.
            val halDelta = lastHalPos - halStartPos
            val readDelta = framesRead - framesAtHalStart
            maxOf(0L, halDelta - readDelta - bufferFrames)
        } else {
            -1L
        }
        val r = Report(secs, framesRead / secs, maxReadGapMs, lateReads, maxWriteMs, lost)
        windowStart = nowMs
        framesRead = 0
        maxReadGapMs = 0
        lateReads = 0
        maxWriteMs = 0
        halStartPos = -1
        lastHalPos = -1
        return r
    }
}
