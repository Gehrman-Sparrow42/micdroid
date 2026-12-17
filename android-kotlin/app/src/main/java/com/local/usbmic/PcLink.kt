package com.local.usbmic

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.os.Build
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.io.DataInputStream
import java.io.IOException
import java.io.OutputStream
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetSocketAddress
import java.net.Socket

/** A connection to the PC app that accepts 10 ms PCM frames. */
interface PcLink {
    /** False once the link failed; the streamer then reconnects. */
    val alive: Boolean

    /** Short description for logs and the UI. */
    val description: String

    /** Send [n] samples. Throws IOException if the link is gone. */
    fun send(pcm: ShortArray, n: Int, muted: Boolean)

    fun close()
}

private const val TAG = "UsbMic"
private const val CONNECT_TIMEOUT_MS = 2000
private const val HANDSHAKE_TIMEOUT_MS = 2000

/** The PC pings every second; this long without any message means it is gone. */
private const val CONTROL_SILENCE_MS = 4000

/** Protocol v1: raw PCM over TCP through the `adb reverse` tunnel. */
class UsbLink private constructor(private val socket: Socket) : PcLink {
    private val out: OutputStream = socket.getOutputStream()
    private var bytes = ByteArray(0)
    @Volatile private var failed = false

    override val alive get() = !failed
    override val description = "USB"

    override fun send(pcm: ShortArray, n: Int, muted: Boolean) {
        if (bytes.size < n * 2) bytes = ByteArray(n * 2)
        if (muted) bytes.fill(0, 0, n * 2) else Protocol.pcmToLe(pcm, n, bytes)
        try {
            out.write(bytes, 0, n * 2)
        } catch (e: IOException) {
            failed = true
            throw e
        }
    }

    override fun close() {
        failed = true
        runCatching { socket.close() }
    }

    companion object {
        fun connect(sampleRate: Int): UsbLink {
            val s = Socket()
            try {
                s.tcpNoDelay = true
                s.connect(InetSocketAddress("127.0.0.1", Protocol.PORT), 1000)
                // adb reverse accepts the connection even if nothing listens on
                // the PC, so only the PMOK reply proves the PC app is there.
                s.soTimeout = HANDSHAKE_TIMEOUT_MS
                s.getOutputStream().apply {
                    write(Protocol.hello(sampleRate))
                    flush()
                }
                val ack = ByteArray(4)
                DataInputStream(s.getInputStream()).readFully(ack)
                if (!ack.contentEquals(Protocol.ACK_OK)) {
                    throw IOException("PC rejected stream: ${String(ack, Charsets.US_ASCII)}")
                }
                s.soTimeout = 0
                return UsbLink(s)
            } catch (e: IOException) {
                runCatching { s.close() }
                throw e
            }
        }
    }
}

/**
 * Protocol v2 over the local network: a TCP control connection (handshake,
 * ping/pong, PC reports, config changes) and UDP audio datagrams.
 */
class WifiLink private constructor(
    private val ctl: Socket,
    private val udp: DatagramSocket,
    private val sessionId: Int,
    redundancy: Boolean,
    pcName: String,
    frameSamples: Int,
) : PcLink {
    @Volatile private var failure: String? = null
    @Volatile private var redundancy = redundancy
    private val ctlOut = ctl.getOutputStream()
    private val packet = ByteArray(Protocol2.maxPacketLen(frameSamples))
    private val datagram = DatagramPacket(packet, packet.size)
    private val prev = ByteArray(frameSamples * 2)
    private var prevBytes = 0
    private var seq = 0
    private var sampleIndex = 0

    override val alive get() = failure == null
    override val description = "Wi-Fi ($pcName)"

    init {
        Thread(::readControl, "usbmic-ctl").apply { isDaemon = true; start() }
    }

    private fun readControl() {
        try {
            val input = DataInputStream(ctl.getInputStream())
            ctl.soTimeout = CONTROL_SILENCE_MS
            while (failure == null) {
                val m = JSONObject(Protocol2.readFrame(input))
                when (m.optString("t")) {
                    "ping" -> writeControl(JSONObject().put("t", "pong").put("t_pc", m.getLong("t_pc")))
                    "report" -> UsbMicState.netReport.value = NetReport(
                        lossPct = m.optDouble("loss_pct").toFloat(),
                        concealed = m.optLong("concealed"),
                        recovered = m.optLong("recovered"),
                        jitterMs = m.optDouble("jitter_ms").toFloat(),
                        targetMs = m.optDouble("target_ms").toFloat(),
                        rttMs = m.optDouble("rtt_ms").toFloat(),
                    )
                    "config" -> {
                        redundancy = m.getJSONObject("config").optBoolean("redundancy")
                        Log.i(TAG, "PC changed config: redundancy=$redundancy")
                    }
                }
            }
        } catch (e: Exception) {
            if (failure == null) failure = "control: ${e.message ?: e}"
        }
    }

    private fun writeControl(msg: JSONObject) {
        synchronized(ctlOut) { Protocol2.writeFrame(ctlOut, msg.toString()) }
    }

    override fun send(pcm: ShortArray, n: Int, muted: Boolean) {
        failure?.let { throw IOException(it) }
        val withPrev = redundancy && prevBytes > 0
        val len = Protocol2.buildAudio(
            packet, sessionId, seq, sampleIndex, muted, pcm, n,
            if (withPrev) prev else null, prevBytes,
        )
        // Keep this frame as the redundant copy for the next packet.
        System.arraycopy(packet, Protocol2.HEADER_LEN + 2, prev, 0, n * 2)
        prevBytes = n * 2
        datagram.setData(packet, 0, len)
        try {
            udp.send(datagram)
        } catch (e: IOException) {
            failure = "udp: ${e.message ?: e}"
            throw e
        }
        seq++
        sampleIndex += n
    }

    override fun close() {
        if (failure == null) {
            runCatching { writeControl(JSONObject().put("t", "bye")) }
        }
        failure = failure ?: "closed"
        runCatching { udp.close() }
        runCatching { ctl.close() }
        UsbMicState.netReport.value = null
    }

    companion object {
        /** Connect to the PC app at [host] and perform the v2 handshake. */
        fun connect(context: Context, host: String, sampleRate: Int, deviceName: String): WifiLink {
            if (host.isBlank()) throw IOException("no PC address set")
            val net = wifiNetwork(context)
            val s = Socket()
            try {
                net?.bindSocket(s)
                s.tcpNoDelay = true
                s.connect(InetSocketAddress(host.trim(), Protocol.PORT), CONNECT_TIMEOUT_MS)
                s.soTimeout = HANDSHAKE_TIMEOUT_MS
                val out = s.getOutputStream()
                out.write(Protocol2.MAGIC)
                val hello = JSONObject()
                    .put("t", "hello")
                    .put("v", Protocol2.VERSION)
                    .put("device_name", deviceName)
                    .put("rate", sampleRate)
                    .put("channels", 1)
                    .put("codecs", JSONArray().put("pcm16"))
                Protocol2.writeFrame(out, hello.toString())
                val reply = JSONObject(Protocol2.readFrame(DataInputStream(s.getInputStream())))
                when (reply.optString("t")) {
                    "welcome" -> {}
                    "reject" -> throw IOException("PC rejected: ${reply.optString("reason")}")
                    else -> throw IOException("unexpected reply: ${reply.optString("t")}")
                }
                val cfg = reply.getJSONObject("config")
                if (cfg.optString("codec") != "pcm16") throw IOException("unsupported codec ${cfg.optString("codec")}")
                val udp = DatagramSocket()
                try {
                    net?.bindSocket(udp)
                    udp.trafficClass = Protocol2.TRAFFIC_CLASS_EF
                    udp.connect(InetSocketAddress(s.inetAddress, reply.getInt("udp_port")))
                } catch (e: Exception) {
                    udp.close()
                    throw e
                }
                return WifiLink(
                    s, udp, reply.getLong("session_id").toInt(), cfg.optBoolean("redundancy"),
                    reply.optString("pc_name", host), sampleRate / 100,
                )
            } catch (e: Exception) {
                runCatching { s.close() }
                throw if (e is IOException) e else IOException(e.message ?: e.toString(), e)
            }
        }

        /** The Wi-Fi network if it is the active one, so sockets never go over mobile data. */
        private fun wifiNetwork(context: Context): Network? {
            val cm = context.getSystemService(ConnectivityManager::class.java) ?: return null
            val n = cm.activeNetwork ?: return null
            val caps = cm.getNetworkCapabilities(n) ?: return null
            return if (caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
                caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)
            ) n else null
        }

        fun deviceName(): String =
            listOf(Build.MANUFACTURER, Build.MODEL).joinToString(" ").trim().ifEmpty { "Android" }
    }
}
