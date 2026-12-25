package com.local.micdroid

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.wifi.WifiInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.SystemClock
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

    /**
     * The PC asked us to stand by (no app records from it): stop the
     * microphone and audio, keep this link to hear when to resume.
     */
    val standby: Boolean

    /** The PC asked us to resume: this link is then closed and a new one made. */
    val resumed: Boolean

    /** Send [n] samples. Throws IOException if the link is gone. */
    fun send(pcm: ShortArray, n: Int, muted: Boolean)

    fun close()
}

private const val TAG = "MicDroid"
private const val CONNECT_TIMEOUT_MS = 2000
private const val HANDSHAKE_TIMEOUT_MS = 2000

/** The PC pings every second; this long without any message means it is gone. */
private const val CONTROL_SILENCE_MS = 4000

/** On standby the PC pings every 20 s. */
private const val CONTROL_SILENCE_STANDBY_MS = 70_000

/**
 * A USB write blocked for this long means the PC stopped reading (e.g. it went
 * to sleep with the cable in). Protocol v1 has no ping that would notice.
 */
private const val USB_STALL_MS = 3000

/** Protocol v1: raw PCM over TCP through the `adb reverse` tunnel. */
class UsbLink private constructor(private val socket: Socket) : PcLink {
    private val out: OutputStream = socket.getOutputStream()
    private var bytes = ByteArray(0)
    @Volatile private var failed = false
    /** When the write in progress started, 0 between writes. */
    @Volatile private var writingSince = 0L

    override val alive: Boolean
        get() {
            val since = writingSince
            return !failed && (since == 0L || SystemClock.elapsedRealtime() - since < USB_STALL_MS)
        }
    override val description = "USB"
    @Volatile override var standby = false
        private set
    @Volatile override var resumed = false
        private set

    init {
        Thread(::readPc, "micdroid-usb-ctl").apply { isDaemon = true; start() }
    }

    /**
     * After PMOK the PC may send 4-byte messages: PSBY (stand by) and PRSM
     * (resume). The connection closing also ends up here.
     */
    private fun readPc() {
        val input = DataInputStream(socket.getInputStream())
        val msg = ByteArray(4)
        try {
            while (!failed) {
                input.readFully(msg)
                when (String(msg, Charsets.US_ASCII)) {
                    "PSBY" -> standby = true
                    "PRSM" -> {
                        resumed = true
                        close()
                    }
                }
            }
        } catch (_: IOException) {
            failed = true
        }
    }

    override fun send(pcm: ShortArray, n: Int, muted: Boolean) {
        if (bytes.size < n * 2) bytes = ByteArray(n * 2)
        if (muted) bytes.fill(0, 0, n * 2) else Protocol.pcmToLe(pcm, n, bytes)
        writingSince = SystemClock.elapsedRealtime()
        try {
            out.write(bytes, 0, n * 2)
        } catch (e: IOException) {
            failed = true
            throw e
        } finally {
            writingSince = 0L
        }
    }

    override fun close() {
        failed = true
        runCatching { socket.close() }
    }

    companion object {
        /** [onStandby]: the PC then answers at once with [standby] if no app wants the microphone. */
        fun connect(sampleRate: Int, onStandby: Boolean = false): UsbLink {
            val s = Socket()
            try {
                s.tcpNoDelay = true
                s.connect(InetSocketAddress("127.0.0.1", Protocol.PORT), 1000)
                // adb reverse accepts the connection even if nothing listens on
                // the PC, so only the PMOK reply proves the PC app is there.
                s.soTimeout = HANDSHAKE_TIMEOUT_MS
                s.getOutputStream().apply {
                    write(Protocol.hello(sampleRate, onStandby = onStandby))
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
    private val context: Context,
    private val network: Network?,
    private val ctl: Socket,
    private val udp: DatagramSocket,
    private val sessionId: Int,
    private val sealer: AudioSealer,
    redundancy: Boolean,
    pcName: String,
    frameSamples: Int,
) : PcLink {
    @Volatile private var failure: String? = null
    @Volatile private var redundancy = redundancy
    @Volatile override var standby = false
        private set
    @Volatile override var resumed = false
        private set
    private val ctlOut = ctl.getOutputStream()
    private val packet = ByteArray(Protocol2.maxPacketLen(frameSamples))
    private val wire = ByteArray(packet.size + Crypto.TAG_LEN)
    private val datagram = DatagramPacket(wire, wire.size)
    private val prev = ByteArray(frameSamples * 2)
    private var prevBytes = 0
    private var seq = 0
    private var sampleIndex = 0
    private val clock = CaptureClock(frameSamples * 100)

    override val alive get() = failure == null
    override val description = "Wi-Fi ($pcName)"

    init {
        Thread(::readControl, "micdroid-ctl").apply { isDaemon = true; start() }
    }

    private fun readControl() {
        try {
            val input = DataInputStream(ctl.getInputStream())
            ctl.soTimeout = CONTROL_SILENCE_MS
            while (failure == null) {
                val m = JSONObject(Protocol2.readFrame(input))
                when (m.optString("t")) {
                    "ping" -> {
                        val pong = JSONObject().put("t", "pong").put("t_pc", m.getLong("t_pc"))
                        clock.anchor()?.let { (s, t) -> pong.put("cap_s", s).put("cap_t", t) }
                        pong.put("t_ph", CaptureClock.nowUs())
                        val mhz = wifiMhz(context, network)
                        MicDroidState.wifiMhz.value = mhz
                        if (mhz > 0) pong.put("f_mhz", mhz)
                        writeControl(pong)
                    }
                    "report" -> MicDroidState.netReport.value = NetReport(
                        lossPct = m.optDouble("loss_pct").toFloat(),
                        concealed = m.optLong("concealed"),
                        recovered = m.optLong("recovered"),
                        jitterMs = m.optDouble("jitter_ms").toFloat(),
                        targetMs = m.optDouble("target_ms").toFloat(),
                        rttMs = m.optDouble("rtt_ms").toFloat(),
                        latencyMs = m.optDouble("latency_ms", 0.0).toFloat(),
                        gapMs = m.optDouble("gap_ms", 0.0).toFloat(),
                    )
                    "config" -> {
                        redundancy = m.getJSONObject("config").optBoolean("redundancy")
                        Log.i(TAG, "PC changed config: redundancy=$redundancy")
                    }
                    // E.g. this phone was removed from the PC's paired list.
                    "reject" -> failure = "PC ended the session: ${m.optString("reason")}"
                    "standby" -> {
                        ctl.soTimeout = CONTROL_SILENCE_STANDBY_MS
                        standby = true
                    }
                    "resume" -> {
                        resumed = true
                        failure = "PC asked to resume"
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
        packet[2] = (packet[2].toInt() or Protocol2.FLAG_ENCRYPTED).toByte()
        val wireLen = sealer.seal(packet, len, wire, sessionId, seq)
        datagram.setData(wire, 0, wireLen)
        try {
            udp.send(datagram)
        } catch (e: IOException) {
            failure = "udp: ${e.message ?: e}"
            throw e
        }
        seq++
        sampleIndex += n
        clock.onSent(sampleIndex, CaptureClock.nowUs())
    }

    override fun close() {
        if (failure == null) {
            runCatching { writeControl(JSONObject().put("t", "bye")) }
        }
        failure = failure ?: "closed"
        runCatching { udp.close() }
        runCatching { ctl.close() }
        MicDroidState.netReport.value = null
        MicDroidState.wifiMhz.value = 0
    }

    companion object {
        /**
         * Connect to the PC app at [host] and perform the v2 handshake (mutual
         * authentication with the pairing key, see [Crypto]). Throws
         * [NotPairedException] if the PC does not know this phone.
         * [onStandby]: the PC then answers at once with [standby] if no app
         * wants the microphone.
         */
        fun connect(
            context: Context, host: String, sampleRate: Int, deviceName: String, onStandby: Boolean = false,
        ): WifiLink {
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
                val input = DataInputStream(s.getInputStream())
                val deviceId = Pairing.deviceId(context)
                val nonceC = Crypto.randomBytes(Crypto.NONCE_LEN)
                val hello = JSONObject()
                    .put("t", "hello")
                    .put("v", Protocol2.VERSION)
                    .put("device_name", deviceName)
                    .put("rate", sampleRate)
                    .put("channels", 1)
                    .put("codecs", JSONArray().put("pcm16"))
                    .put("device_id", deviceId)
                    .put("nonce_c", Crypto.b64(nonceC))
                if (onStandby) hello.put("standby", true)
                Protocol2.writeFrame(out, hello.toString())
                val challenge = expect(input, "challenge")
                val pcId = challenge.getString("pc_id")
                val pcName = challenge.optString("pc_name", host)
                val key = Pairing.key(context, pcId)
                    ?: throw NotPairedException("not paired with $pcName")
                val nonceS = Crypto.unb64(challenge.getString("nonce_s"))
                if (nonceS.size != Crypto.NONCE_LEN) throw IOException("bad challenge")
                val transcript = Crypto.transcript(deviceId, pcId, nonceC, nonceS)
                val mac = Crypto.mac(key, transcript, Crypto.ROLE_PHONE)
                Protocol2.writeFrame(out, JSONObject().put("t", "auth").put("mac", Crypto.b64(mac)).toString())
                val reply = expect(input, "welcome")
                val pcMac = runCatching { Crypto.unb64(reply.getString("mac")) }.getOrNull()
                if (pcMac == null || !Crypto.verifyMac(key, transcript, Crypto.ROLE_PC, pcMac)) {
                    throw IOException("$pcName failed authentication: it is not the paired PC")
                }
                val sealer = AudioSealer(Crypto.audioKey(key, nonceC, nonceS))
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
                    context.applicationContext, net, s, udp, reply.getLong("session_id").toInt(), sealer,
                    cfg.optBoolean("redundancy"), reply.optString("pc_name", pcName), sampleRate / 100,
                )
            } catch (e: Exception) {
                runCatching { s.close() }
                throw if (e is IOException) e else IOException(e.message ?: e.toString(), e)
            }
        }

        /** Read the next control message, which must be [type] (or a reject). */
        private fun expect(input: DataInputStream, type: String): JSONObject {
            val m = JSONObject(Protocol2.readFrame(input))
            return when (m.optString("t")) {
                type -> m
                "reject" -> {
                    val reason = m.optString("reason")
                    throw if (m.optString("code") == "not_paired") NotPairedException(reason)
                    else IOException("PC rejected: $reason")
                }
                // A PC app from before pairing answers hello with welcome.
                "welcome" -> throw IOException("the PC app is too old for this phone app: update it")
                else -> throw IOException("unexpected reply: ${m.optString("t")}")
            }
        }

        /** The Wi-Fi network if it is the active one, so sockets never go over mobile data. */
        fun wifiNetwork(context: Context): Network? {
            val cm = context.getSystemService(ConnectivityManager::class.java) ?: return null
            val n = cm.activeNetwork ?: return null
            val caps = cm.getNetworkCapabilities(n) ?: return null
            return if (caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
                caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)
            ) n else null
        }

        /** Frequency (MHz) of the Wi-Fi connection on [network], 0 if unknown. */
        @Suppress("DEPRECATION") // connectionInfo: fallback for API 28 and redacted transportInfo
        fun wifiMhz(context: Context, network: Network?): Int {
            if (Build.VERSION.SDK_INT >= 29 && network != null) {
                val cm = context.getSystemService(ConnectivityManager::class.java)
                val info = cm?.getNetworkCapabilities(network)?.transportInfo as? WifiInfo
                val f = info?.frequency ?: -1
                if (f > 0) return f
            }
            val wm = context.getSystemService(WifiManager::class.java) ?: return 0
            return wm.connectionInfo?.frequency?.takeIf { it > 0 } ?: 0
        }

        fun deviceName(): String =
            listOf(Build.MANUFACTURER, Build.MODEL).joinToString(" ").trim().ifEmpty { "Android" }
    }
}

/**
 * Maps sample indexes to the phone clock for the PC's latency estimate
 * (protocol v2 `pong`: `cap_s`, `cap_t`).
 *
 * Every send gives a bound: the chunk was read at [nowUs], so its last
 * sample was captured no later than that. Reads can be delayed but never
 * early, so the earliest estimate over the last two windows (a window ends
 * at each pong, about a second) is the tightest. The microphone's own
 * hardware path (a few ms) is not included.
 */
class CaptureClock(private val rate: Int) {
    private val lock = Any()
    private var total = 0L // samples sent so far
    private var index = 0 // the same as a wrapping u32 (protocol sample_index)
    private var curMin = Double.POSITIVE_INFINITY
    private var prevMin = Double.POSITIVE_INFINITY

    /** [endIndex] = sample index after the chunk just sent, read at [nowUs]. */
    fun onSent(endIndex: Int, nowUs: Long) = synchronized(lock) {
        total += (endIndex - index).toLong() and 0xffffffffL
        index = endIndex
        // Phone time of sample 0 implied by this chunk.
        val base = nowUs - total * 1e6 / rate
        if (base < curMin) curMin = base
    }

    /** (sample index as u32, phone time in us it was captured), or null before any audio. */
    fun anchor(): Pair<Long, Long>? = synchronized(lock) {
        val base = minOf(curMin, prevMin)
        prevMin = curMin
        curMin = Double.POSITIVE_INFINITY
        if (base.isInfinite()) return null
        (index.toLong() and 0xffffffffL) to (base + total * 1e6 / rate).toLong()
    }

    companion object {
        fun nowUs(): Long = SystemClock.elapsedRealtimeNanos() / 1000
    }
}
