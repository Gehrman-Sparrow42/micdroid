package com.local.micdroid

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
    /** Tunnel or PC app not available; retrying every second, microphone off after a few seconds. */
    NO_PC,
    /** PC acknowledged the hello; audio is flowing. */
    STREAMING,
    /** Microphone could not be opened. */
    MIC_ERROR,
    /** Microphone off and no wake lock until needed again ([MicDroidState.standbyReason]). */
    STANDBY,
}

enum class StandbyReason {
    /** The PC says no app records from it (Discord, OBS, ... closed). */
    NO_LISTENER,
    /** The PC has not been reachable for a long time. */
    NO_PC,
}

/** How the phone reaches the PC. */
enum class Connection {
    /** USB while the cable's tunnel works, otherwise Wi-Fi; switches on plug/unplug. */
    AUTO,
    /** `adb reverse` tunnel over the USB cable (protocol v1). */
    USB,
    /** Directly over the local network (protocol v2: TCP control + UDP audio). */
    WIFI,
}

/** Receiver statistics the PC sends every second over Wi-Fi. */
data class NetReport(
    val lossPct: Float,
    val concealed: Long,
    val recovered: Long,
    val jitterMs: Float,
    val targetMs: Float,
    val rttMs: Float,
    /** Estimated capture-to-output latency, 0 if the PC does not know it yet. */
    val latencyMs: Float = 0f,
    /** Largest gap between packets at the PC in the last 10 s. */
    val gapMs: Float = 0f,
)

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
object MicDroidState {
    val link = MutableStateFlow(Link.STOPPED)
    val level = MutableStateFlow(0f)
    val muted = MutableStateFlow(false)
    val source = MutableStateFlow(SourceMode.RAW)
    val errorMessage = MutableStateFlow<String?>(null)
    val bytesSent = MutableStateFlow(0L)
    val connection = MutableStateFlow(Connection.USB)
    /** PC address for Wi-Fi mode (IP or host name). */
    val pcHost = MutableStateFlow("")
    /** Latest PC report while streaming over Wi-Fi, else null. */
    val netReport = MutableStateFlow<NetReport?>(null)

    /** The link in use (USB or WIFI), null while not connected. */
    val transport = MutableStateFlow<Connection?>(null)

    /** Why the link is [Link.STANDBY], null otherwise. */
    val standbyReason = MutableStateFlow<StandbyReason?>(null)

    /** Frequency (MHz) of the Wi-Fi link while streaming over Wi-Fi, 0 if unknown. */
    val wifiMhz = MutableStateFlow(0)

    /**
     * True between the user pressing Start and Stop. Persisted so that, if the
     * system kills the process mid-session, opening the app resumes streaming.
     */
    var wantStreaming = false
        private set

    private const val PREFS = "micdroid"

    fun load(context: Context) {
        val p = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        muted.value = p.getBoolean("muted", false)
        source.value = runCatching { SourceMode.valueOf(p.getString("source", null) ?: "") }
            .getOrDefault(SourceMode.RAW)
        wantStreaming = p.getBoolean("want_streaming", false)
        connection.value = runCatching { Connection.valueOf(p.getString("connection", null) ?: "") }
            .getOrDefault(Connection.AUTO)
        pcHost.value = p.getString("pc_host", "") ?: ""
    }

    fun setWantStreaming(context: Context, want: Boolean) {
        wantStreaming = want
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit { putBoolean("want_streaming", want) }
    }

    fun save(context: Context) {
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit {
            putBoolean("muted", muted.value)
            putString("source", source.value.name)
            putString("connection", connection.value.name)
            putString("pc_host", pcHost.value.trim())
        }
    }
}
