package com.local.micdroid

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch

/**
 * Keeps the microphone alive with the screen off: microphone-type foreground
 * service + persistent notification + partial wake lock.
 */
class MicForegroundService : Service() {
    private var streamer: AudioStreamer? = null
    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null
    private val scope = MainScope()

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                MicDroidState.setWantStreaming(this, false)
                stopEverything()
                return START_NOT_STICKY
            }
            ACTION_TOGGLE_MUTE -> {
                MicDroidState.muted.value = !MicDroidState.muted.value
                MicDroidState.save(this)
                if (streamer == null) stopSelf()
                return START_NOT_STICKY
            }
        }
        if (streamer != null) return START_NOT_STICKY

        createChannel()
        val fgsType = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
        } else {
            0
        }
        ServiceCompat.startForeground(
            this, NOTIFICATION_ID, buildNotification(MicDroidState.link.value, MicDroidState.muted.value), fgsType,
        )
        setWakeLock(true)
        streamer = AudioStreamer(applicationContext).also { it.start() }
        scope.launch {
            // Held while streaming; released on standby so the phone can sleep.
            MicDroidState.link.map { it != Link.STANDBY }.distinctUntilChanged().collect { setWakeLock(it && streamer != null) }
        }
        scope.launch {
            // Keep the Wi-Fi radio out of power save while streaming over
            // Wi-Fi; otherwise packets leave in bursts with the screen off.
            combine(MicDroidState.connection, MicDroidState.transport, MicDroidState.link) { c, t, l ->
                (c == Connection.WIFI || t == Connection.WIFI) && l != Link.STANDBY
            }
                .distinctUntilChanged()
                .collect { setWifiLock(it && streamer != null) }
        }
        MicDroidState.setWantStreaming(this, true)

        scope.launch {
            combine(MicDroidState.link, MicDroidState.muted) { l, m -> l to m }
                .distinctUntilChanged()
                .collect { (link, muted) ->
                    if (link == Link.STOPPED) return@collect
                    getSystemService(NotificationManager::class.java)
                        .notify(NOTIFICATION_ID, buildNotification(link, muted))
                }
        }
        // Mic foreground services cannot be restarted from the background on
        // Android 14+, so do not ask the system to recreate us.
        return START_NOT_STICKY
    }

    /** The timeout is only a safety net in case the service is somehow leaked. */
    private fun setWakeLock(on: Boolean) {
        if (on && wakeLock?.isHeld != true) {
            wakeLock = (getSystemService(Context.POWER_SERVICE) as PowerManager)
                .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "MicDroid::stream")
                .apply { setReferenceCounted(false); acquire(WAKELOCK_TIMEOUT_MS) }
        } else if (!on) {
            wakeLock?.let { if (it.isHeld) it.release() }
            wakeLock = null
        }
    }

    private fun setWifiLock(on: Boolean) {
        if (on && wifiLock == null) {
            @Suppress("DEPRECATION") // HIGH_PERF is the pre-Android 10 fallback
            val mode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                WifiManager.WIFI_MODE_FULL_LOW_LATENCY
            } else {
                WifiManager.WIFI_MODE_FULL_HIGH_PERF
            }
            wifiLock = getSystemService(WifiManager::class.java)
                ?.createWifiLock(mode, "MicDroid::wifi")
                ?.apply { setReferenceCounted(false); acquire() }
        } else if (!on) {
            wifiLock?.let { if (it.isHeld) it.release() }
            wifiLock = null
        }
    }

    private fun stopEverything() {
        streamer?.stop()
        streamer = null
        wakeLock?.let { if (it.isHeld) it.release() }
        wakeLock = null
        setWifiLock(false)
        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    override fun onDestroy() {
        scope.cancel()
        streamer?.stop()
        streamer = null
        setWifiLock(false)
        wakeLock?.let { if (it.isHeld) it.release() }
        super.onDestroy()
    }

    private fun createChannel() {
        val nm = getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(
            NotificationChannel(CHANNEL_ID, getString(R.string.channel_name), NotificationManager.IMPORTANCE_LOW)
                .apply { setShowBadge(false) },
        )
    }

    private fun buildNotification(link: Link, muted: Boolean): Notification {
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val stop = PendingIntent.getService(
            this, 1, Intent(this, MicForegroundService::class.java).setAction(ACTION_STOP),
            PendingIntent.FLAG_IMMUTABLE,
        )
        val mute = PendingIntent.getService(
            this, 2, Intent(this, MicForegroundService::class.java).setAction(ACTION_TOGGLE_MUTE),
            PendingIntent.FLAG_IMMUTABLE,
        )
        val text = getString(linkLabel(link)) + if (muted) " · " + getString(R.string.muted) else ""
        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_stat_mic)
            .setContentTitle(getString(R.string.app_name))
            .setContentText(text)
            .setContentIntent(open)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setSilent(true)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            .addAction(0, getString(if (muted) R.string.unmute else R.string.mute), mute)
            .addAction(0, getString(R.string.stop), stop)
            .build()
    }

    companion object {
        private const val CHANNEL_ID = "micdroid"
        private const val NOTIFICATION_ID = 1
        private const val WAKELOCK_TIMEOUT_MS = 12 * 60 * 60 * 1000L
        const val ACTION_START = "com.local.micdroid.START"
        const val ACTION_STOP = "com.local.micdroid.STOP"
        const val ACTION_TOGGLE_MUTE = "com.local.micdroid.TOGGLE_MUTE"

        fun start(context: Context) {
            ContextCompat.startForegroundService(
                context, Intent(context, MicForegroundService::class.java).setAction(ACTION_START),
            )
        }

        fun stop(context: Context) {
            context.startService(Intent(context, MicForegroundService::class.java).setAction(ACTION_STOP))
        }

        fun linkLabel(link: Link): Int = when (link) {
            Link.STOPPED -> R.string.link_stopped
            Link.CONNECTING -> R.string.link_connecting
            Link.NO_PC -> R.string.link_no_pc
            Link.STREAMING -> R.string.link_streaming
            Link.MIC_ERROR -> R.string.link_mic_error
            Link.STANDBY -> R.string.link_standby
        }
    }
}
