package com.local.usbmic

import android.annotation.SuppressLint
import android.content.Context
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioRecord
import android.media.MediaRecorder
import android.os.Process
import android.os.SystemClock
import android.util.Log
import java.io.DataInputStream
import java.io.IOException
import java.io.OutputStream
import java.net.InetSocketAddress
import java.net.Socket

/**
 * Reads the microphone in 10 ms chunks on a high-priority thread and streams
 * raw PCM to the PC through the `adb reverse` tunnel (127.0.0.1:5000).
 * Reconnects 1 s after any failure. The mic keeps running while
 * disconnected so the level meter stays live.
 */
class AudioStreamer(private val context: Context) {
    @Volatile private var running = false
    @Volatile private var socket: Socket? = null
    private var thread: Thread? = null

    fun start() {
        if (running) return
        running = true
        thread = Thread(::run, "usbmic-audio").apply { start() }
    }

    fun stop() {
        running = false
        runCatching { socket?.close() } // unblock a pending write
        thread?.join(2000)
        thread = null
    }

    private fun run() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        val frames = SAMPLE_RATE / 100 // 10 ms
        val pcm = ShortArray(frames)
        val bytes = ByteArray(frames * 2)
        var record: AudioRecord? = null
        var recordSource: SourceMode? = null
        var out: OutputStream? = null
        var nextConnectAt = 0L
        var levelPeak = 0f
        var lastLevelAt = 0L
        var sent = 0L

        fun disconnect(link: Link) {
            runCatching { socket?.close() }
            socket = null
            out = null
            UsbMicState.link.value = link
            nextConnectAt = SystemClock.elapsedRealtime() + RETRY_MS
        }

        try {
            while (running) {
                val wantSource = UsbMicState.source.value
                if (record == null || recordSource != wantSource) {
                    record?.release()
                    record = null
                    try {
                        record = openRecorder(wantSource, frames)
                        recordSource = wantSource
                        UsbMicState.errorMessage.value = null
                        if (UsbMicState.link.value == Link.MIC_ERROR) {
                            UsbMicState.link.value = Link.CONNECTING
                        }
                    } catch (e: Exception) {
                        Log.e(TAG, "cannot open mic", e)
                        UsbMicState.errorMessage.value = e.message ?: e.toString()
                        disconnect(Link.MIC_ERROR)
                        SystemClock.sleep(RETRY_MS)
                        continue
                    }
                }
                val rec = record

                if (socket == null && SystemClock.elapsedRealtime() >= nextConnectAt) {
                    UsbMicState.link.value = Link.CONNECTING
                    try {
                        val s = connect()
                        socket = s
                        out = s.getOutputStream()
                        // Drop audio that piled up while we were connecting so
                        // it does not become extra latency on the PC side.
                        rec.stop()
                        rec.startRecording()
                        UsbMicState.link.value = Link.STREAMING
                        Log.i(TAG, "connected to PC")
                    } catch (e: IOException) {
                        disconnect(Link.NO_PC)
                    }
                }

                val n = rec.read(pcm, 0, frames)
                if (n <= 0) {
                    Log.w(TAG, "AudioRecord.read returned $n, reopening")
                    rec.release()
                    record = null
                    SystemClock.sleep(100)
                    continue
                }

                // Level meter (published ~20x per second).
                levelPeak = maxOf(levelPeak, Protocol.peak(pcm, n))
                val now = SystemClock.elapsedRealtime()
                if (now - lastLevelAt >= 50) {
                    UsbMicState.level.value = levelPeak
                    UsbMicState.bytesSent.value = sent
                    levelPeak = 0f
                    lastLevelAt = now
                }

                val o = out ?: continue
                if (UsbMicState.muted.value) pcm.fill(0, 0, n)
                Protocol.pcmToLe(pcm, n, bytes)
                try {
                    o.write(bytes, 0, n * 2)
                    sent += n * 2
                } catch (e: IOException) {
                    Log.i(TAG, "PC connection lost: ${e.message}")
                    disconnect(Link.NO_PC)
                }
            }
        } finally {
            runCatching { socket?.close() }
            socket = null
            record?.let { runCatching { it.stop() }; it.release() }
            UsbMicState.level.value = 0f
            UsbMicState.link.value = Link.STOPPED
        }
    }

    /** Opens the TCP link and performs the protocol v1 handshake. */
    private fun connect(): Socket {
        val s = Socket()
        try {
            s.tcpNoDelay = true
            s.connect(InetSocketAddress("127.0.0.1", Protocol.PORT), CONNECT_TIMEOUT_MS)
            // adb reverse accepts the connection even if nothing listens on
            // the PC, so only the PMOK reply proves the PC app is there.
            s.soTimeout = ACK_TIMEOUT_MS
            s.getOutputStream().apply {
                write(Protocol.hello(SAMPLE_RATE))
                flush()
            }
            val ack = ByteArray(4)
            DataInputStream(s.getInputStream()).readFully(ack)
            if (!ack.contentEquals(Protocol.ACK_OK)) {
                throw IOException("PC rejected stream: ${String(ack, Charsets.US_ASCII)}")
            }
            s.soTimeout = 0
            return s
        } catch (e: IOException) {
            runCatching { s.close() }
            throw e
        }
    }

    @SuppressLint("MissingPermission") // checked by MainActivity before starting the service
    private fun openRecorder(mode: SourceMode, frames: Int): AudioRecord {
        val source = if (mode == SourceMode.RAW && !supportsUnprocessed()) {
            MediaRecorder.AudioSource.VOICE_RECOGNITION
        } else {
            mode.audioSource
        }
        val minBuf = AudioRecord.getMinBufferSize(
            SAMPLE_RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT,
        )
        require(minBuf > 0) { "48 kHz mono capture not supported ($minBuf)" }
        val bufBytes = maxOf(minBuf, frames * 2 * 4) // >= 40 ms
        val rec = AudioRecord(
            source, SAMPLE_RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT, bufBytes,
        )
        if (rec.state != AudioRecord.STATE_INITIALIZED) {
            rec.release()
            throw IllegalStateException("AudioRecord init failed (source $source)")
        }
        rec.startRecording()
        if (rec.recordingState != AudioRecord.RECORDSTATE_RECORDING) {
            rec.release()
            throw IllegalStateException("microphone is busy (another app may be using it)")
        }
        Log.i(TAG, "recording: source=$source buf=$bufBytes min=$minBuf")
        return rec
    }

    private fun supportsUnprocessed(): Boolean {
        val am = context.getSystemService(Context.AUDIO_SERVICE) as AudioManager
        return am.getProperty(AudioManager.PROPERTY_SUPPORT_AUDIO_SOURCE_UNPROCESSED) == "true"
    }

    companion object {
        const val SAMPLE_RATE = 48_000
        private const val TAG = "UsbMic"
        private const val RETRY_MS = 1000L
        private const val CONNECT_TIMEOUT_MS = 1000
        private const val ACK_TIMEOUT_MS = 2000
    }
}
