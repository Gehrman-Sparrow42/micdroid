package com.local.micdroid

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.PowerManager
import android.os.Process
import android.os.SystemClock
import android.util.Log
import androidx.core.content.ContextCompat
import java.io.IOException
import java.util.concurrent.Semaphore
import java.util.concurrent.TimeUnit

/**
 * Decides whether the microphone may be open: while a PC is connected and for
 * [graceMs] after losing it (or after the start), so a short reconnect does
 * not close and reopen it. Nobody hears the audio beyond that.
 */
internal class MicGate(startedAt: Long, private val graceMs: Long = 5000) {
    private var lastConnected = startedAt

    fun open(now: Long, connected: Boolean): Boolean {
        if (connected) lastConnected = now
        return now - lastConnected < graceMs
    }
}

/**
 * Reads the microphone in 10 ms chunks on a high-priority thread and sends
 * them to the PC over the selected connection: USB (`adb reverse` tunnel,
 * protocol v1) or Wi-Fi (protocol v2).
 *
 * Connecting happens on a separate thread so an unreachable PC never stalls
 * the capture loop. Any failure reconnects after a second. Without a PC the
 * microphone is only kept open for a few seconds ([MicGate]), enough to move
 * from USB to Wi-Fi without a gap.
 *
 * Standby lets the service drop its wake locks as well: when the PC says no
 * app records from it (microphone off), or when no PC has been reachable for
 * [NO_PC_STANDBY_MS] (slow retries); see [StandbyReason]. Reconnecting on
 * standby does not open the microphone unless an app on the PC wants it.
 */
class AudioStreamer(private val context: Context) {
    @Volatile private var running = false
    @Volatile private var link: PcLink? = null
    /** Set by the connector when a new link is up; the audio thread then drops queued audio. */
    @Volatile private var freshLink = false
    /** Set (by the connector) while the microphone should be off. */
    @Volatile private var standby: StandbyReason? = null
    /** Released to cut a slow standby retry short. */
    private val nudge = Semaphore(0)
    private var thread: Thread? = null
    private var connector: Thread? = null

    /**
     * Cable unplugged: drop the USB link right away so [Connection.AUTO] moves
     * to Wi-Fi now, instead of when a write finally fails. Plugged in: retry
     * now if waiting slowly for the PC.
     */
    private val usbState = object : BroadcastReceiver() {
        override fun onReceive(c: Context, intent: Intent) {
            if (intent.getBooleanExtra("connected", true)) {
                nudge.release()
                return
            }
            val l = link
            if (l is UsbLink && l.alive) {
                Log.i(TAG, "USB cable unplugged")
                l.close()
            }
        }
    }

    /** Screen on: the user may be about to talk; retry now if waiting slowly for the PC. */
    private val screenOn = object : BroadcastReceiver() {
        override fun onReceive(c: Context, intent: Intent) {
            nudge.release()
        }
    }

    fun start() {
        if (running) return
        running = true
        ContextCompat.registerReceiver(context, usbState, IntentFilter(ACTION_USB_STATE), ContextCompat.RECEIVER_NOT_EXPORTED)
        ContextCompat.registerReceiver(context, screenOn, IntentFilter(Intent.ACTION_SCREEN_ON), ContextCompat.RECEIVER_NOT_EXPORTED)
        thread = Thread(::run, "micdroid-audio").apply { start() }
        connector = Thread(::connectLoop, "micdroid-connect").apply { start() }
    }

    fun stop() {
        running = false
        runCatching { context.unregisterReceiver(usbState) }
        runCatching { context.unregisterReceiver(screenOn) }
        connector?.interrupt()
        link?.close() // unblocks a pending write
        thread?.join(2000)
        connector?.join(2000)
        thread = null
        connector = null
        link = null
        MicDroidState.netReport.value = null
        MicDroidState.standbyReason.value = null
        MicDroidState.link.value = Link.STOPPED
    }

    /** Microphone off for [r], or back on (null). Connector thread only. */
    private fun setStandby(r: StandbyReason?) {
        if (standby == r) return
        standby = r
        MicDroidState.standbyReason.value = r
        if (r != null) {
            Log.i(TAG, "standby: $r")
            MicDroidState.netReport.value = null
            MicDroidState.link.value = Link.STANDBY
        } else {
            Log.i(TAG, "standby over")
            if (MicDroidState.link.value == Link.STANDBY) MicDroidState.link.value = Link.CONNECTING
        }
    }

    /**
     * Keeps [link] connected to the PC with the current settings. In
     * [Connection.AUTO] the cable wins: USB when the adb tunnel answers,
     * otherwise Wi-Fi, and a Wi-Fi link moves to USB as soon as the cable is
     * plugged in (the PC hands the stream over to the newer connection).
     *
     * The PC may put the link on standby; a link lost on standby keeps the
     * microphone off while reconnecting. With no PC for [NO_PC_STANDBY_MS]
     * retries slow down to [NO_PC_RETRY_MS].
     */
    private fun connectLoop() {
        var params: Pair<Connection, String>? = null
        var usbPairTried = false
        var lastUsbProbe = 0L
        var wifiFailures = 0
        var nextWifiTry = 0L
        var lastAlive = SystemClock.elapsedRealtime()
        while (running) {
            val want = MicDroidState.connection.value to MicDroidState.pcHost.value.trim()
            val current = link
            if (current != null && current.alive && want == params) {
                val now = SystemClock.elapsedRealtime()
                lastAlive = now
                if (current.standby) {
                    // Nothing to stream; the cable is used once the PC asks to resume.
                    setStandby(StandbyReason.NO_LISTENER)
                    if (!sleep(STANDBY_POLL_MS)) break
                    continue
                }
                if (want.first == Connection.AUTO && current is WifiLink && now - lastUsbProbe >= USB_PROBE_MS) {
                    lastUsbProbe = now
                    val usb = runCatching { UsbLink.connect(SAMPLE_RATE) }.getOrNull()
                    if (usb != null) {
                        use(usb)
                        current.close()
                        Log.i(TAG, "cable plugged in: switched to USB")
                        continue
                    }
                }
                if (!sleep(200)) break
                continue
            }
            if (current != null) {
                current.close()
                link = null
                MicDroidState.transport.value = null
                when {
                    current.resumed -> {
                        Log.i(TAG, "PC asked to resume")
                        setStandby(null)
                    }
                    !current.alive && want == params -> Log.i(TAG, "PC connection lost")
                }
            }
            if (want != params && standby != null) setStandby(null)
            if (SystemClock.elapsedRealtime() - lastAlive >= NO_PC_STANDBY_MS) setStandby(StandbyReason.NO_PC)
            if (standby == null && MicDroidState.link.value != Link.MIC_ERROR) MicDroidState.link.value = Link.CONNECTING
            if (want != params) {
                wifiFailures = 0
                nextWifiTry = 0L
            }
            params = want
            try {
                val usbFirst = want.first == Connection.AUTO
                val l = if (want.first == Connection.USB) {
                    connectUsb(usbPairTried).also { usbPairTried = true }
                } else {
                    val usb = if (usbFirst) runCatching { connectUsb(usbPairTried) }.getOrNull() else null
                    if (usb != null) {
                        usbPairTried = true
                        usb
                    } else {
                        // Each failed Wi-Fi attempt may include a discovery sweep:
                        // back off (1, 2, 4, 8 s) while USB is still tried every second.
                        if (SystemClock.elapsedRealtime() < nextWifiTry) throw IOException(MicDroidState.errorMessage.value ?: "")
                        try {
                            val (w, host) = connectWifi(want.second)
                            wifiFailures = 0
                            if (host != want.second) {
                                // Found by discovery: remember it as the address to try first.
                                MicDroidState.pcHost.value = host
                                MicDroidState.save(context)
                                params = want.first to host
                            }
                            w
                        } catch (e: IOException) {
                            wifiFailures++
                            nextWifiTry = SystemClock.elapsedRealtime() + (1000L shl minOf(wifiFailures - 1, 3))
                            throw e
                        }
                    }
                }
                if (!running) {
                    l.close()
                    break
                }
                use(l)
                // After an unplug, Wi-Fi gets an immediate first try.
                wifiFailures = 0
                nextWifiTry = 0L
                Log.i(TAG, "connected to PC: ${l.description}")
            } catch (e: IOException) {
                if (standby == StandbyReason.NO_PC) {
                    // Cut short by the screen turning on or the cable going in.
                    nudge.drainPermits()
                    val woken = try {
                        nudge.tryAcquire(NO_PC_RETRY_MS, TimeUnit.MILLISECONDS)
                    } catch (_: InterruptedException) {
                        break
                    }
                    if (woken) Log.i(TAG, "retrying now")
                    continue
                }
                if (standby == null && MicDroidState.link.value != Link.MIC_ERROR) {
                    MicDroidState.link.value = Link.NO_PC
                    // Wi-Fi errors are worth showing (wrong address, firewall);
                    // USB "connection refused" just means no tunnel yet.
                    MicDroidState.errorMessage.value =
                        if (want.first != Connection.USB) e.message?.ifEmpty { null } else null
                }
                if (!sleep(RETRY_MS)) break
            }
        }
        link?.close() // stop() may have run before the last link was in place
        MicDroidState.transport.value = null
    }

    /**
     * Make [l] the link the audio thread sends to. On standby the microphone
     * stays off if the PC still has no use for it.
     */
    private fun use(l: PcLink) {
        val idle = standby != null && staysOnStandby(l)
        setStandby(if (idle) StandbyReason.NO_LISTENER else null)
        freshLink = true
        link = l
        MicDroidState.transport.value = if (l is WifiLink) Connection.WIFI else Connection.USB
        MicDroidState.errorMessage.value = null
        if (!idle && MicDroidState.link.value != Link.MIC_ERROR) MicDroidState.link.value = Link.STREAMING
    }

    /** Give the PC a moment to answer our "on standby" hello with standby. */
    private fun staysOnStandby(l: PcLink): Boolean {
        val until = SystemClock.elapsedRealtime() + STANDBY_ANSWER_MS
        while (!l.standby && l.alive && SystemClock.elapsedRealtime() < until) {
            if (!sleep(10)) break
        }
        return l.standby
    }

    /** USB link; pairs on the side once if the phone has no pairing, so Wi-Fi works later without a cable. */
    private fun connectUsb(pairTried: Boolean): UsbLink {
        val l = UsbLink.connect(SAMPLE_RATE, onStandby = standby != null)
        if (!pairTried && Pairing.pcNames(context).isEmpty()) tryPairOverUsb()
        return l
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
        WifiLink.connect(context, host, SAMPLE_RATE, WifiLink.deviceName(), onStandby = standby != null)
    } catch (e: NotPairedException) {
        Log.i(TAG, "not paired: ${e.message}")
        if (!tryPairOverUsb()) throw NotPairedException(context.getString(R.string.err_not_paired))
        WifiLink.connect(context, host, SAMPLE_RATE, WifiLink.deviceName(), onStandby = standby != null)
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
        val gate = MicGate(SystemClock.elapsedRealtime())
        val power = context.getSystemService(Context.POWER_SERVICE) as PowerManager

        try {
            while (running) {
                val wanted = gate.open(SystemClock.elapsedRealtime(), link?.alive == true)
                if (standby != null || !wanted) {
                    if (capture != null) {
                        capture.close()
                        capture = null
                        Log.i(TAG, if (standby != null) "microphone off (standby)" else "microphone off (no PC)")
                        MicDroidState.level.value = 0f
                    }
                    if (MicDroidState.link.value == Link.MIC_ERROR) {
                        // Not trying the microphone any more: show the missing PC instead.
                        MicDroidState.errorMessage.value = null
                        MicDroidState.link.value = Link.CONNECTING
                    }
                    SystemClock.sleep(STANDBY_POLL_MS)
                    continue
                }
                val wantSource = MicDroidState.source.value
                if (capture == null || captureSource != wantSource) {
                    capture?.close()
                    capture = null
                    try {
                        val c = Capture.open(context, wantSource, SAMPLE_RATE, frames)
                        capture = c
                        captureSource = wantSource
                        stats = StreamStats(c.bufferFrames)
                        Log.i(TAG, "recording: ${c.description}")
                        if (MicDroidState.link.value == Link.MIC_ERROR) {
                            MicDroidState.errorMessage.value = null
                            MicDroidState.link.value = if (link?.alive == true) Link.STREAMING else Link.CONNECTING
                        }
                    } catch (e: Exception) {
                        Log.e(TAG, "cannot open mic", e)
                        MicDroidState.errorMessage.value = e.message ?: e.toString()
                        MicDroidState.link.value = Link.MIC_ERROR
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
                    MicDroidState.level.value = levelPeak
                    MicDroidState.bytesSent.value = sent
                    levelPeak = 0f
                    lastLevelAt = now
                }

                val l = link ?: continue
                if (!l.alive) continue
                try {
                    val t0 = SystemClock.elapsedRealtime()
                    l.send(pcm, n, MicDroidState.muted.value)
                    stats?.onWrite(SystemClock.elapsedRealtime() - t0)
                    sent += n * 2
                } catch (e: IOException) {
                    Log.i(TAG, "send failed: ${e.message}")
                    // The connector notices !alive and reconnects.
                }
            }
        } finally {
            capture?.close()
            MicDroidState.level.value = 0f
            MicDroidState.netReport.value = null
            MicDroidState.link.value = Link.STOPPED
        }
    }

    companion object {
        const val SAMPLE_RATE = 48_000
        private const val TAG = "MicDroid"
        private const val RETRY_MS = 1000L
        /** How often [Connection.AUTO] checks for the cable while on Wi-Fi. */
        private const val USB_PROBE_MS = 3000L
        /** How often standby is checked; also bounds how long resuming takes. */
        private const val STANDBY_POLL_MS = 200L
        /** How long a PC has to answer a hello sent on standby with standby. */
        private const val STANDBY_ANSWER_MS = 500L
        /** No PC reachable for this long: wake locks off, slow retries. */
        private const val NO_PC_STANDBY_MS = 10 * 60_000L
        private const val NO_PC_RETRY_MS = 60_000L
        /** Sticky system broadcast with the cable state (extra `connected`); not in the public SDK constants. */
        private const val ACTION_USB_STATE = "android.hardware.usb.action.USB_STATE"
    }
}
