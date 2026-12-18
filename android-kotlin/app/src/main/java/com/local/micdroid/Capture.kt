package com.local.micdroid

import android.annotation.SuppressLint
import android.content.Context
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioRecord
import android.media.AudioTimestamp
import android.media.MediaRecorder
import android.util.Log

/** A started 48 kHz mono 16-bit capture stream. */
interface Capture {
    /** Short human-readable description for logs. */
    val description: String

    /** Frames the stream can buffer before the device overruns. */
    val bufferFrames: Int

    /** Blocking read; returns frames read (> 0) or a negative error. */
    fun read(buf: ShortArray, frames: Int): Int

    /** Frames captured by the device so far, or -1 if unknown. */
    fun devicePosition(): Long

    /** Discard audio that is already buffered (used right after connecting). */
    fun discardBuffered()

    fun close()

    companion object {
        private const val TAG = "MicDroid"

        /**
         * Open the best capture path for [mode].
         *
         * VOICE uses AudioRecord: its VoIP path already delivers audio
         * smoothly with the screen off and keeps the device's echo / noise
         * processing. MIC and RAW go through AAudio low-latency (MMAP / fast
         * path) because the normal AudioRecord path is batched into ~200 ms
         * chunks while the screen is off on MediaTek/HyperOS devices. If
         * AAudio fails, fall back to AudioRecord.
         */
        fun open(context: Context, mode: SourceMode, sampleRate: Int, chunkFrames: Int): Capture {
            val source = resolveSource(context, mode)
            if (mode != SourceMode.VOICE) {
                try {
                    return AAudioCapture(source, sampleRate)
                } catch (e: Exception) {
                    Log.w(TAG, "AAudio unavailable (${e.message}), using AudioRecord")
                }
            }
            return AudioRecordCapture(source, sampleRate, chunkFrames)
        }

        private fun resolveSource(context: Context, mode: SourceMode): Int {
            if (mode != SourceMode.RAW) return mode.audioSource
            val am = context.getSystemService(Context.AUDIO_SERVICE) as AudioManager
            val unprocessed = am.getProperty(AudioManager.PROPERTY_SUPPORT_AUDIO_SOURCE_UNPROCESSED) == "true"
            return if (unprocessed) MediaRecorder.AudioSource.UNPROCESSED else MediaRecorder.AudioSource.VOICE_RECOGNITION
        }
    }
}

/** AAudio input stream in low-latency mode (native, see aaudio_capture.c). */
class AAudioCapture(source: Int, sampleRate: Int) : Capture {
    private val handle: Long
    override val description: String
    override val bufferFrames: Int
    private val preset = source // AAudio input presets use the AudioSource values
    private val rate = sampleRate

    init {
        val info = IntArray(6)
        handle = nativeOpen(preset, rate, info)
        if (handle == 0L) throw IllegalStateException("AAudio open failed: error ${info[0]}")
        val sharing = if (info[2] == 0) "exclusive" else "shared"
        val perf = when (info[3]) {
            12 -> "low-latency"
            11 -> "power-saving"
            else -> "none"
        }
        bufferFrames = info[5]
        description = "AAudio preset=$preset $sharing $perf burst=${info[4]} capacity=${info[5]}"
    }

    override fun read(buf: ShortArray, frames: Int): Int = nativeRead(handle, buf, frames)

    override fun devicePosition(): Long = nativeFramesWritten(handle)

    override fun discardBuffered() {
        // Non-blocking drain is not exposed; a short blocking read loop
        // would add latency, so simply skip what is queued right now.
        val scratch = ShortArray(bufferFrames.coerceAtLeast(1))
        var guard = 0
        while (guard++ < 8 && nativeReadNow(handle, scratch, scratch.size) > 0) { /* drop */ }
    }

    override fun close() = nativeClose(handle)

    fun xRuns(): Int = nativeXRuns(handle)

    companion object {
        init {
            System.loadLibrary("micdroid_native")
        }

        @JvmStatic private external fun nativeOpen(preset: Int, rate: Int, info: IntArray): Long
        @JvmStatic private external fun nativeRead(handle: Long, buf: ShortArray, frames: Int): Int
        @JvmStatic private external fun nativeReadNow(handle: Long, buf: ShortArray, frames: Int): Int
        @JvmStatic private external fun nativeFramesWritten(handle: Long): Long
        @JvmStatic private external fun nativeXRuns(handle: Long): Int
        @JvmStatic private external fun nativeClose(handle: Long)
    }
}

/** Classic AudioRecord capture. */
class AudioRecordCapture(source: Int, sampleRate: Int, chunkFrames: Int) : Capture {
    private val rec: AudioRecord
    private val ts = AudioTimestamp()
    override val description: String
    override val bufferFrames: Int

    init {
        val minBuf = AudioRecord.getMinBufferSize(
            sampleRate, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT,
        )
        require(minBuf > 0) { "48 kHz mono capture not supported ($minBuf)" }
        val bufBytes = maxOf(minBuf, chunkFrames * 2 * 4) // >= 4 chunks
        @SuppressLint("MissingPermission") // checked before the service starts
        val r = AudioRecord(source, sampleRate, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT, bufBytes)
        if (r.state != AudioRecord.STATE_INITIALIZED) {
            r.release()
            throw IllegalStateException("AudioRecord init failed (source $source)")
        }
        r.startRecording()
        if (r.recordingState != AudioRecord.RECORDSTATE_RECORDING) {
            r.release()
            throw IllegalStateException("microphone is busy (another app may be using it)")
        }
        rec = r
        bufferFrames = r.bufferSizeInFrames
        description = "AudioRecord source=$source buf=$bufBytes"
    }

    override fun read(buf: ShortArray, frames: Int): Int = rec.read(buf, 0, frames)

    override fun devicePosition(): Long =
        if (rec.getTimestamp(ts, AudioTimestamp.TIMEBASE_MONOTONIC) == AudioRecord.SUCCESS) ts.framePosition else -1

    override fun discardBuffered() {
        rec.stop()
        rec.startRecording()
    }

    override fun close() {
        runCatching { rec.stop() }
        rec.release()
    }
}
