package com.local.usbmic

import android.content.Context
import android.os.PowerManager
import android.os.Process
import android.os.SystemClock
import android.util.Log
import java.io.IOException

/**
 * Reads the microphone in 10 ms chunks on a high-priority thread and sends
 * them to the PC over the selected connection: USB (`adb reverse` tunnel,
 * protocol v1) or Wi-Fi (protocol v2).
 *
 * Connecting happens on a separate thread so an unreachable PC never stalls
 * the capture loop; the mic keeps running while disconnected so the level
 * meter stays live. Any failure reconnects after a second.
 */
class AudioStreamer(private val context: Context) {
    @Volatile private var running = false
    @Volatile private var link: PcLink? = null
    /** Set by the connector when a new link is up; the audio thread then drops queued audio. */
    @Volatile private var freshLink = false
    private var thread: Thread? = null
    private var connector: Thread? = null

    fun start() {
        if (running) return
        running = true
        thread = Thread(::run, "usbmic-audio").apply { start() }
        connector = Thread(::connectLoop, "usbmic-connect").apply { start() }
    }

    fun stop() {
        running = false
        connector?.interrupt()
        link?.close() // unblocks a pending write
        thread?.join(2000)
        connector?.join(2000)
        thread = null
        connector = null
        link = null
        UsbMicState.netReport.value = null
        UsbMicState.link.value = Link.STOPPED
    }

    /** Keeps [link] connected to the PC with the current settings. */
    private fun connectLoop() {
        var params: Pair<Connection, String>? = null
        var usbPairTried = false
        while (running) {
            val want = UsbMicState.connection.value to UsbMicState.pcHost.value.trim()
            val current = link
            if (current != null && current.alive && want == params) {
                if (!sleep(200)) break
                continue
            }
            if (current != null) {
                current.close()
                link = null
                if (!current.alive && want == params) Log.i(TAG, "PC connection lost")
            }
            if (UsbMicState.link.value != Link.MIC_ERROR) UsbMicState.link.value = Link.CONNECTING
            params = want
            try {
                val l = when (want.first) {
                    Connection.USB -> UsbLink.connect(SAMPLE_RATE).also {
                        // Pair on the side, so Wi-Fi works later without a cable.
                        if (!usbPairTried && Pairing.pcNames(context).isEmpty()) {
                            usbPairTried = true
                            tryPairOverUsb()
                        }
                    }
                    Connection.WIFI -> {
                        val (l, host) = connectWifi(want.second)
                        if (host != want.second) {
                            // Found by discovery: remember it as the address to try first.
                            UsbMicState.pcHost.value = host
                            UsbMicState.save(context)
                            params = Connection.WIFI to host
                        }
                        l
                    }
                }
                if (!running) {
                    l.close()
                    break
                }
                freshLink = true
                link = l
                UsbMicState.errorMessage.value = null
                if (UsbMicState.link.value != Link.MIC_ERROR) UsbMicState.link.value = Link.STREAMING
                Log.i(TAG, "connected to PC: ${l.description}")
            } catch (e: IOException) {
                if (UsbMicState.link.value != Link.MIC_ERROR) {
                    UsbMicState.link.value = Link.NO_PC
                    // Wi-Fi errors are worth showing (wrong address, firewall);
                    // USB "connection refused" just means no tunnel yet.
                    UsbMicState.errorMessage.value =
                        if (want.first == Connection.WIFI) e.message ?: e.toString() else null
                }
                if (!sleep(RETRY_MS)) break
            }
        }
    }

    /**
     * Connect over Wi-Fi: to [host] if set, otherwise (or if it does not
     * answer, e.g. the PC got a new address) to a PC found by [Discovery].
     * Returns the link and the address that worked.
     */
    private fun connectWifi(host: String): Pair<WifiLink, String> {
        var failure: IOException? = null
        if (host.isNotEmpty()) {
            try {
                return connectPaired(host) to host
            } catch (e: NotPairedException) {
                throw e
            } catch (e: IOException) {
                failure = e
            }
        }
        val found = Discovery.find(context, WifiLink.wifiNetwork(context))
        val other = found.firstOrNull { it.host != host }
            ?: throw failure ?: IOException(context.getString(R.string.err_no_pc_found))
        Log.i(TAG, "found ${other.pcName} at ${other.host}")
        return connectPaired(other.host) to other.host
    }

    /** [WifiLink.connect], pairing over the USB cable first if the PC asks for it. */
    private fun connectPaired(host: String): WifiLink = try {
        WifiLink.connect(context, host, SAMPLE_RATE, WifiLink.deviceName())
    } catch (e: NotPairedException) {
        Log.i(TAG, "not paired: ${e.message}")
        if (!tryPairOverUsb()) throw NotPairedException(context.getString(R.string.err_not_paired))
        WifiLink.connect(context, host, SAMPLE_RATE, WifiLink.deviceName())
    }

    private fun tryPairOverUsb(): Boolean = try {
        Pairing.pairOverUsb(context)
        true
    } catch (e: IOException) {
        Log.i(TAG, "pairing over USB failed: ${e.message}")
        false
    }

    private fun sleep(ms: Long): Boolean = try {
        Thread.sleep(ms)
        true
    } catch (_: InterruptedException) {
        false
    }

    private fun run() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        val frames = SAMPLE_RATE / 100 // 10 ms
        val pcm = ShortArray(frames)
        var capture: Capture? = null
        var captureSource: SourceMode? = null
        var levelPeak = 0f
        var lastLevelAt = 0L
        var sent = 0L
        var stats: StreamStats? = null
        var lastPosAt = 0L
        val power = context.getSystemService(Context.POWER_SERVICE) as PowerManager

        try {
            while (running) {
                val wantSource = UsbMicState.source.value
                if (capture == null || captureSource != wantSource) {
                    capture?.close()
                    capture = null
                    try {
                        val c = Capture.open(context, wantSource, SAMPLE_RATE, frames)
                        capture = c
                        captureSource = wantSource
                        stats = StreamStats(c.bufferFrames)
                        Log.i(TAG, "recording: ${c.description}")
                        if (UsbMicState.link.value == Link.MIC_ERROR) {
                            UsbMicState.errorMessage.value = null
                            UsbMicState.link.value = if (link?.alive == true) Link.STREAMING else Link.CONNECTING
                        }
                    } catch (e: Exception) {
                        Log.e(TAG, "cannot open mic", e)
                        UsbMicState.errorMessage.value = e.message ?: e.toString()
                        UsbMicState.link.value = Link.MIC_ERROR
                        SystemClock.sleep(RETRY_MS)
                        continue
                    }
                }
                val cap = capture

                if (freshLink) {
                    // Drop audio that piled up while we were connecting so it
                    // does not become extra latency on the PC side.
                    freshLink = false
                    cap.discardBuffered()
                }

                val n = cap.read(pcm, frames)
                if (n <= 0) {
                    Log.w(TAG, "capture read returned $n, reopening")
                    cap.close()
                    capture = null
                    SystemClock.sleep(100)
                    continue
                }

                val now = SystemClock.elapsedRealtime()
                stats?.let { st ->
                    st.onRead(now, n)
                    if (now - lastPosAt >= 100) {
                        val pos = cap.devicePosition()
                        if (pos >= 0) st.onHalPosition(pos)
                        lastPosAt = now
                    }
                    st.maybeReport(now)?.let { r ->
                        val screen = if (power.isInteractive) "on" else "OFF"
                        val xr = (cap as? AAudioCapture)?.let { ", xruns=${it.xRuns()}" } ?: ""
                        val via = link?.takeIf { it.alive }?.description ?: "none"
                        Log.i(TAG, "stats screen=$screen link=$via $r$xr")
                    }
                }

                // Level meter (published ~20x per second).
                levelPeak = maxOf(levelPeak, Protocol.peak(pcm, n))
                if (now - lastLevelAt >= 50) {
                    UsbMicState.level.value = levelPeak
                    UsbMicState.bytesSent.value = sent
                    levelPeak = 0f
                    lastLevelAt = now
                }

                val l = link ?: continue
                if (!l.alive) continue
                try {
                    val t0 = SystemClock.elapsedRealtime()
                    l.send(pcm, n, UsbMicState.muted.value)
                    stats?.onWrite(SystemClock.elapsedRealtime() - t0)
                    sent += n * 2
                } catch (e: IOException) {
                    Log.i(TAG, "send failed: ${e.message}")
                    // The connector notices !alive and reconnects.
                }
            }
        } finally {
            capture?.close()
            UsbMicState.level.value = 0f
            UsbMicState.netReport.value = null
            UsbMicState.link.value = Link.STOPPED
        }
    }

    companion object {
        const val SAMPLE_RATE = 48_000
        private const val TAG = "UsbMic"
        private const val RETRY_MS = 1000L
    }
}
