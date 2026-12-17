package com.local.usbmic

import android.content.Context
import android.media.MediaRecorder
import androidx.core.content.edit
import kotlinx.coroutines.flow.MutableStateFlow

/** Where the phone stands in the pipeline. */
enum class Link {
    /** Service not running. */
    STOPPED,
    /** Trying to reach the PC through the adb tunnel. */
    CONNECTING,
    /** Tunnel or PC app not available; retrying every second. */
    NO_PC,
    /** PC acknowledged the hello; audio is flowing. */
    STREAMING,
    /** Microphone could not be opened. */
    MIC_ERROR,
}

enum class SourceMode(val audioSource: Int) {
    /** Hardware noise suppression / echo cancellation (if the device has it). */
    VOICE(MediaRecorder.AudioSource.VOICE_COMMUNICATION),
    /** Plain microphone with the device's default tuning. */
    MIC(MediaRecorder.AudioSource.MIC),
    /** No processing at all (falls back to VOICE_RECOGNITION if unsupported). */
    RAW(MediaRecorder.AudioSource.UNPROCESSED),
}

/**
 * Process-wide state shared by the activity, the foreground service and the
 * audio thread. Controls (muted, source) are read by the audio thread on
 * every 10 ms chunk, so changes apply immediately.
 */
object UsbMicState {
    val link = MutableStateFlow(Link.STOPPED)
    val level = MutableStateFlow(0f)
    val muted = MutableStateFlow(false)
    val source = MutableStateFlow(SourceMode.VOICE)
    val errorMessage = MutableStateFlow<String?>(null)
    val bytesSent = MutableStateFlow(0L)

    /**
     * True between the user pressing Start and Stop. Persisted so that, if the
     * system kills the process mid-session, opening the app resumes streaming.
     */
    var wantStreaming = false
        private set

    private const val PREFS = "usbmic"

    fun load(context: Context) {
        val p = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        muted.value = p.getBoolean("muted", false)
        source.value = runCatching { SourceMode.valueOf(p.getString("source", null) ?: "") }
            .getOrDefault(SourceMode.VOICE)
        wantStreaming = p.getBoolean("want_streaming", false)
    }

    fun setWantStreaming(context: Context, want: Boolean) {
        wantStreaming = want
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit { putBoolean("want_streaming", want) }
    }

    fun save(context: Context) {
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit {
            putBoolean("muted", muted.value)
            putString("source", source.value.name)
        }
    }
}
