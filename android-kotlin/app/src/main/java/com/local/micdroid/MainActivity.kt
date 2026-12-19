package com.local.micdroid

import android.Manifest
import android.annotation.SuppressLint
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.os.PowerManager
import android.provider.Settings
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.systemBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import androidx.core.net.toUri
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlin.math.log10

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        MicDroidState.load(this)
        // Only for a fresh launch: when the system recreates the activity
        // (e.g. after the process was killed) the original launch intent is
        // replayed and must not act again.
        if (savedInstanceState == null) handleIntent(intent)
        // Light status/navigation bar icons on the black background, whatever
        // the system theme is.
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
        )
        setContent { MicDroidTheme { MicDroidScreen() } }
    }

    override fun onResume() {
        super.onResume()
        // The process was killed while streaming (system backup, low memory,
        // vendor task killer): pick up where the user left off. A microphone
        // foreground service may only start while the app is visible, which
        // is why this happens here rather than in the background.
        if (MicDroidState.wantStreaming && MicDroidState.link.value == Link.STOPPED &&
            ContextCompat.checkSelfPermission(this, Manifest.permission.RECORD_AUDIO) ==
            PackageManager.PERMISSION_GRANTED
        ) {
            Log.i("MicDroid", "resuming stream after the process was restarted")
            MicForegroundService.start(this)
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handleIntent(intent)
    }

    /**
     * Optional extras, handy from a PC shortcut or adb:
     *   adb shell am start -n com.local.micdroid/.MainActivity --es source VOICE --ez start true
     *   adb shell am start -n com.local.micdroid/.MainActivity --es connection WIFI --es host 192.168.1.20
     * `source` = VOICE | MIC | RAW, `connection` = AUTO | USB | WIFI, `host` = PC
     * address for Wi-Fi, `start` = true to start streaming (only if the
     * microphone permission was already granted).
     */
    private fun handleIntent(intent: Intent?) {
        intent ?: return
        intent.getStringExtra(EXTRA_CONNECTION)?.let { name ->
            Connection.entries.firstOrNull { it.name.equals(name, ignoreCase = true) }?.let {
                MicDroidState.connection.value = it
                MicDroidState.save(this)
            }
        }
        intent.getStringExtra(EXTRA_HOST)?.let {
            MicDroidState.pcHost.value = it.trim()
            MicDroidState.save(this)
        }
        intent.getStringExtra(EXTRA_SOURCE)?.let { name ->
            SourceMode.entries.firstOrNull { it.name.equals(name, ignoreCase = true) }?.let {
                MicDroidState.source.value = it
                MicDroidState.save(this)
            }
        }
        if (intent.getBooleanExtra(EXTRA_START, false) &&
            ContextCompat.checkSelfPermission(this, Manifest.permission.RECORD_AUDIO) ==
            PackageManager.PERMISSION_GRANTED
        ) {
            MicForegroundService.start(this)
        }
        if (intent.getBooleanExtra(EXTRA_STOP, false)) MicForegroundService.stop(this)
    }

    companion object {
        const val EXTRA_SOURCE = "source"
        const val EXTRA_START = "start"
        const val EXTRA_STOP = "stop"
        const val EXTRA_CONNECTION = "connection"
        const val EXTRA_HOST = "host"

        /** Android 17 (API 37) runtime permission for LAN access. */
        const val PERMISSION_LOCAL_NETWORK = "android.permission.ACCESS_LOCAL_NETWORK"
    }
}

/**
 * Always dark, on true black so OLED pixels stay off, with dimmed text and
 * accents: the app is mostly glanced at in the dark, next to a PC screen.
 */
private val OledColors = darkColorScheme(
    primary = Color(0xFF4A6694),
    onPrimary = Color(0xFFD2D2D2),
    primaryContainer = Color(0xFF18223A),
    onPrimaryContainer = Color(0xFFAEBBD2),
    secondary = Color(0xFF6C7889),
    onSecondary = Color(0xFF0A0A0A),
    secondaryContainer = Color(0xFF1A212C),
    onSecondaryContainer = Color(0xFFB2BBC8),
    background = Color.Black,
    onBackground = Color(0xFFB9B9B9),
    surface = Color.Black,
    onSurface = Color(0xFFB9B9B9),
    surfaceVariant = Color(0xFF161616),
    onSurfaceVariant = Color(0xFF8A8A8A),
    surfaceDim = Color.Black,
    surfaceBright = Color(0xFF1C1C1C),
    surfaceContainerLowest = Color.Black,
    surfaceContainerLow = Color(0xFF0A0A0A),
    surfaceContainer = Color(0xFF0E0E0E),
    surfaceContainerHigh = Color(0xFF121212),
    surfaceContainerHighest = Color(0xFF151515),
    outline = Color(0xFF3A3A3A),
    outlineVariant = Color(0xFF242424),
    error = Color(0xFFB8635A),
    onError = Color.Black,
    errorContainer = Color(0xFF2A1210),
    onErrorContainer = Color(0xFFD8B0AA),
)

@Composable
private fun MicDroidTheme(content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = OledColors, content = content)
}

// Status colours, dimmed to match the theme.
private val GREEN = Color(0xFF2F9447)
private val AMBER = Color(0xFFB08A2C)
private val RED = Color(0xFFB0463C)

@SuppressLint("BatteryLife")
@Composable
private fun MicDroidScreen() {
    val ctx = LocalContext.current
    val link by MicDroidState.link.collectAsStateWithLifecycle()
    val level by MicDroidState.level.collectAsStateWithLifecycle()
    val muted by MicDroidState.muted.collectAsStateWithLifecycle()
    val source by MicDroidState.source.collectAsStateWithLifecycle()
    val error by MicDroidState.errorMessage.collectAsStateWithLifecycle()
    val connection by MicDroidState.connection.collectAsStateWithLifecycle()
    val pcHost by MicDroidState.pcHost.collectAsStateWithLifecycle()
    val report by MicDroidState.netReport.collectAsStateWithLifecycle()
    val wifiMhz by MicDroidState.wifiMhz.collectAsStateWithLifecycle()
    val transport by MicDroidState.transport.collectAsStateWithLifecycle()
    val standbyReason by MicDroidState.standbyReason.collectAsStateWithLifecycle()
    val running = link != Link.STOPPED
    var localNetworkDenied by remember { mutableStateOf(false) }

    var permissionDenied by remember { mutableStateOf(false) }
    var batteryOptimized by remember { mutableStateOf(false) }
    LifecycleResumeEffect(Unit) {
        val pm = ctx.getSystemService(PowerManager::class.java)
        batteryOptimized = !pm.isIgnoringBatteryOptimizations(ctx.packageName)
        onPauseOrDispose { }
    }

    val permLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestMultiplePermissions(),
    ) { result ->
        localNetworkDenied = result[MainActivity.PERMISSION_LOCAL_NETWORK] == false
        if (result[Manifest.permission.RECORD_AUDIO] == true) {
            permissionDenied = false
            MicForegroundService.start(ctx)
        } else {
            permissionDenied = true
        }
    }

    fun onStartStop() {
        if (running) {
            MicForegroundService.stop(ctx)
            return
        }
        val needed = buildList {
            add(Manifest.permission.RECORD_AUDIO)
            if (Build.VERSION.SDK_INT >= 33) add(Manifest.permission.POST_NOTIFICATIONS)
            if (Build.VERSION.SDK_INT >= 37 && MicDroidState.connection.value != Connection.USB) {
                add(MainActivity.PERMISSION_LOCAL_NETWORK)
            }
        }.filter { ContextCompat.checkSelfPermission(ctx, it) != PackageManager.PERMISSION_GRANTED }
        if (needed.isEmpty()) MicForegroundService.start(ctx) else permLauncher.launch(needed.toTypedArray())
    }

    Surface(modifier = Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
        Column(
            modifier = Modifier
                .fillMaxSize()
                // Scroll below the status bar, not under it (edge-to-edge).
                .systemBarsPadding()
                .padding(horizontal = 24.dp)
                .verticalScroll(rememberScrollState())
                .padding(top = 40.dp, bottom = 24.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(20.dp),
        ) {
            Text(stringResource(R.string.app_name), fontSize = 28.sp, fontWeight = FontWeight.SemiBold)

            StatusCard(link, error, connection, transport, report, wifiMhz, standbyReason)

            Button(
                onClick = ::onStartStop,
                shape = CircleShape,
                modifier = Modifier.size(168.dp),
                colors = if (running) {
                    ButtonDefaults.buttonColors(containerColor = MaterialTheme.colorScheme.error)
                } else {
                    ButtonDefaults.buttonColors()
                },
            ) {
                Text(
                    stringResource(if (running) R.string.stop else R.string.start),
                    fontSize = 24.sp, fontWeight = FontWeight.Bold,
                )
            }

            if (permissionDenied) {
                Text(stringResource(R.string.permission_denied), color = MaterialTheme.colorScheme.error)
            }
            if (localNetworkDenied && connection != Connection.USB) {
                Text(stringResource(R.string.local_network_denied), color = MaterialTheme.colorScheme.error)
            }

            LevelMeter(level = if (running) level else 0f, muted = muted)

            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text(stringResource(R.string.mute), fontSize = 18.sp)
                Switch(checked = muted, onCheckedChange = {
                    MicDroidState.muted.value = it
                    MicDroidState.save(ctx)
                })
            }

            Column(modifier = Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(stringResource(R.string.connection_title), fontSize = 18.sp)
                val modes = Connection.entries
                SingleChoiceSegmentedButtonRow(modifier = Modifier.fillMaxWidth()) {
                    modes.forEachIndexed { i, mode ->
                        SegmentedButton(
                            selected = connection == mode,
                            onClick = {
                                MicDroidState.connection.value = mode
                                MicDroidState.save(ctx)
                            },
                            shape = SegmentedButtonDefaults.itemShape(i, modes.size),
                        ) {
                            Text(
                                stringResource(
                                    when (mode) {
                                        Connection.AUTO -> R.string.connection_auto
                                        Connection.USB -> R.string.connection_usb
                                        Connection.WIFI -> R.string.connection_wifi
                                    },
                                ),
                            )
                        }
                    }
                }
                if (connection == Connection.AUTO) {
                    Text(
                        stringResource(R.string.connection_auto_hint),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                if (connection != Connection.USB) {
                    OutlinedTextField(
                        value = pcHost,
                        onValueChange = {
                            MicDroidState.pcHost.value = it.trim()
                            MicDroidState.save(ctx)
                        },
                        label = { Text(stringResource(R.string.pc_address)) },
                        supportingText = { Text(stringResource(R.string.pc_address_hint)) },
                        singleLine = true,
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri),
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
            }

            Column(modifier = Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(stringResource(R.string.source_title), fontSize = 18.sp)
                val modes = SourceMode.entries
                SingleChoiceSegmentedButtonRow(modifier = Modifier.fillMaxWidth()) {
                    modes.forEachIndexed { i, mode ->
                        SegmentedButton(
                            selected = source == mode,
                            onClick = {
                                MicDroidState.source.value = mode
                                MicDroidState.save(ctx)
                            },
                            shape = SegmentedButtonDefaults.itemShape(i, modes.size),
                        ) { Text(stringResource(sourceLabel(mode))) }
                    }
                }
                Text(
                    stringResource(sourceHint(source)),
                    fontSize = 13.sp,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }

            if (batteryOptimized) {
                Card(modifier = Modifier.fillMaxWidth()) {
                    Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        Text(stringResource(R.string.battery_title), fontWeight = FontWeight.SemiBold)
                        Text(stringResource(R.string.battery_body), fontSize = 13.sp)
                        TextButton(onClick = {
                            ctx.startActivity(
                                Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS)
                                    .setData("package:${ctx.packageName}".toUri()),
                            )
                        }) { Text(stringResource(R.string.battery_action)) }
                    }
                }
            }
        }
    }
}

@Composable
private fun StatusCard(
    link: Link,
    error: String?,
    connection: Connection,
    transport: Connection?,
    report: NetReport?,
    wifiMhz: Int,
    standbyReason: StandbyReason?,
) {
    val color = when (link) {
        Link.STREAMING -> GREEN
        Link.CONNECTING, Link.NO_PC -> AMBER
        Link.MIC_ERROR -> RED
        Link.STANDBY -> MaterialTheme.colorScheme.secondary
        Link.STOPPED -> MaterialTheme.colorScheme.outline
    }
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    Card(modifier = Modifier.fillMaxWidth()) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Canvas(Modifier.size(12.dp)) { drawCircle(color) }
                Spacer(Modifier.width(10.dp))
                Text(
                    stringResource(MicForegroundService.linkLabel(link)),
                    style = MaterialTheme.typography.titleMedium,
                    modifier = Modifier.weight(1f),
                )
                if (link == Link.STREAMING) {
                    when {
                        transport == Connection.WIFI && wifiMhz > 0 -> BandLabel(wifiMhz)
                        transport == Connection.USB -> Text(
                            stringResource(R.string.connection_usb),
                            style = MaterialTheme.typography.labelLarge,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
            }
            val hint = when (link) {
                Link.NO_PC, Link.CONNECTING -> stringResource(
                    when (connection) {
                        Connection.AUTO -> R.string.hint_no_pc_auto
                        Connection.USB -> R.string.hint_no_pc
                        Connection.WIFI -> R.string.hint_no_pc_wifi
                    },
                )
                Link.MIC_ERROR -> error ?: ""
                Link.STREAMING -> stringResource(R.string.hint_streaming)
                Link.STANDBY -> stringResource(
                    if (standbyReason == StandbyReason.NO_PC) R.string.hint_standby_no_pc else R.string.hint_standby_idle,
                )
                Link.STOPPED -> stringResource(
                    when (connection) {
                        Connection.AUTO -> R.string.hint_stopped_auto
                        Connection.USB -> R.string.hint_stopped
                        Connection.WIFI -> R.string.hint_stopped_wifi
                    },
                )
            }
            if (hint.isNotEmpty()) {
                Text(hint, style = MaterialTheme.typography.bodySmall, color = secondary)
            }
            if (connection != Connection.USB && link == Link.NO_PC && !error.isNullOrEmpty()) {
                Text(error, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
            }
            if (transport == Connection.WIFI && link == Link.STREAMING) {
                if (wifiMhz in 1..2999) {
                    Text(
                        stringResource(R.string.band_24_hint),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.error,
                    )
                }
                if (report != null) {
                    Spacer(Modifier.height(4.dp))
                    NetStats(report)
                }
            }
        }
    }
}

/** "5 GHz" / "2.4 GHz" with a dot: green on 5 or 6 GHz, amber on 2.4 GHz. */
@Composable
private fun BandLabel(mhz: Int) {
    val (label, dot) = when {
        mhz < 3000 -> R.string.band_24 to AMBER
        mhz < 5925 -> R.string.band_5 to GREEN
        else -> R.string.band_6 to GREEN
    }
    Row(verticalAlignment = Alignment.CenterVertically) {
        Canvas(Modifier.size(8.dp)) { drawCircle(dot) }
        Spacer(Modifier.width(6.dp))
        Text(
            stringResource(label),
            style = MaterialTheme.typography.labelLarge,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

/** The PC's once-a-second report as a two-column grid of labelled values. */
@Composable
private fun NetStats(r: NetReport) {
    val latency = if (r.latencyMs > 0f) {
        stringResource(R.string.stat_ms_approx, r.latencyMs)
    } else {
        stringResource(R.string.stat_unknown)
    }
    val cells = listOf(
        R.string.stat_latency to latency,
        R.string.stat_buffer to stringResource(R.string.stat_ms, r.targetMs),
        R.string.stat_loss to stringResource(R.string.stat_pct, r.lossPct),
        R.string.stat_rtt to stringResource(R.string.stat_ms, r.rttMs),
    )
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        cells.chunked(2).forEach { row ->
            Row(Modifier.fillMaxWidth()) {
                row.forEach { (label, value) ->
                    Column(Modifier.weight(1f)) {
                        Text(
                            stringResource(label),
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        Text(
                            value,
                            style = MaterialTheme.typography.bodyLarge.copy(fontFeatureSettings = "tnum"),
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun LevelMeter(level: Float, muted: Boolean) {
    val track = MaterialTheme.colorScheme.surfaceVariant
    // -60 dBFS .. 0 dBFS mapped to 0..1
    val db = if (level <= 1e-5f) -100f else 20f * log10(level)
    val frac = ((db + 60f) / 60f).coerceIn(0f, 1f)
    val fill = when {
        muted -> Color(0xFF555555)
        level > 0.89f -> RED
        level > 0.5f -> AMBER
        else -> GREEN
    }
    Box(Modifier.fillMaxWidth().height(20.dp)) {
        Canvas(Modifier.fillMaxSize()) {
            val r = CornerRadius(6.dp.toPx())
            drawRoundRect(track, cornerRadius = r)
            if (frac > 0f) {
                drawRoundRect(fill, topLeft = Offset.Zero, size = Size(size.width * frac, size.height), cornerRadius = r)
            }
        }
    }
}

private fun sourceLabel(m: SourceMode) = when (m) {
    SourceMode.VOICE -> R.string.source_voice
    SourceMode.MIC -> R.string.source_mic
    SourceMode.RAW -> R.string.source_raw
}

private fun sourceHint(m: SourceMode) = when (m) {
    SourceMode.VOICE -> R.string.source_voice_hint
    SourceMode.MIC -> R.string.source_mic_hint
    SourceMode.RAW -> R.string.source_raw_hint
}
