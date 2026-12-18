package com.local.micdroid

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.util.Log
import org.json.JSONObject
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.Inet4Address
import java.net.InetAddress
import java.net.SocketTimeoutException

/**
 * Finds the PC app on the local network: a UDP broadcast to the audio port
 * (`PMD2` + `{"t":"discover"}`), answered by each PC app with Wi-Fi on
 * (`PMD2` + `{"t":"here","pc_id","pc_name"}`). Uses the port the firewall
 * already allows for audio, so it needs no extra setup on the PC.
 *
 * Wi-Fi delivers broadcasts without acknowledgement or retries, and a PC on
 * Wi-Fi in power save can miss them, so if nobody answers, the same probe
 * goes to every address of the subnet as unicast (at most 1024 of them).
 */
object Discovery {
    private const val TAG = "MicDroid"
    private val MAGIC = "PMD2".toByteArray(Charsets.US_ASCII)
    private const val LISTEN_MS = 700
    private const val ROUNDS = 2
    internal const val MAX_SWEEP = 1024

    data class Found(val host: String, val pcId: String, val pcName: String)

    /**
     * Broadcast on [network] (the Wi-Fi network) and return the PCs that
     * answered, PCs this phone is paired with first.
     */
    fun find(context: Context, network: Network?): List<Found> {
        val found = LinkedHashMap<String, Found>()
        val query = MAGIC + JSONObject()
            .put("t", "discover")
            .put("device_id", Pairing.deviceId(context))
            .toString().toByteArray(Charsets.UTF_8)
        DatagramSocket().use { s ->
            network?.bindSocket(s)
            s.broadcast = true
            s.soTimeout = 100
            val subnets = subnets(context, network)
            val buf = ByteArray(1024)
            fun probe(targets: List<InetAddress>) {
                for (t in targets) {
                    runCatching { s.send(DatagramPacket(query, query.size, t, Protocol2.UDP_PORT)) }
                        .onFailure { Log.d(TAG, "discovery send to $t: $it") }
                }
                val until = System.nanoTime() + LISTEN_MS * 1_000_000L
                while (System.nanoTime() < until) {
                    val p = DatagramPacket(buf, buf.size)
                    try {
                        s.receive(p)
                    } catch (_: SocketTimeoutException) {
                        continue
                    }
                    parse(p)?.let { found[it.pcId] = it }
                }
            }
            val broadcasts = listOf(InetAddress.getByName("255.255.255.255")) + subnets.map { it.broadcast() }
            repeat(ROUNDS) {
                probe(broadcasts)
                if (found.isNotEmpty()) return@use
            }
            probe(subnets.flatMap { it.hosts() })
            if (found.isNotEmpty()) Log.i(TAG, "discovery: found by unicast sweep")
        }
        val paired = found.values.filter { Pairing.key(context, it.pcId) != null }
        Log.i(TAG, "discovery: ${found.values.map { "${it.pcName}@${it.host}" }}, paired: ${paired.size}")
        return paired + found.values.filter { it !in paired }
    }

    private fun parse(p: DatagramPacket): Found? {
        val d = p.data
        if (p.length <= MAGIC.size || !MAGIC.indices.all { d[p.offset + it] == MAGIC[it] }) return null
        return runCatching {
            val j = JSONObject(String(d, p.offset + MAGIC.size, p.length - MAGIC.size, Charsets.UTF_8))
            if (j.optString("t") != "here") return null
            Found(p.address.hostAddress ?: return null, j.getString("pc_id"), j.optString("pc_name", "PC"))
        }.getOrNull()
    }

    /** An IPv4 subnet of this phone: its own address and prefix length. */
    internal class Subnet(val ip: Int, val prefix: Int) {
        private val hostBits = 32 - prefix
        private val base = ip and (-1 shl hostBits)

        fun broadcast(): InetAddress = addr(base or ((1 shl hostBits) - 1))

        /** Host addresses except ours: the whole subnet, or [MAX_SWEEP] around ours if it is bigger. */
        fun hosts(): List<InetAddress> {
            val size = 1 shl hostBits
            val count = minOf(size - 2, MAX_SWEEP)
            val start = if (size - 2 <= MAX_SWEEP) base + 1
            else (ip - MAX_SWEEP / 2).coerceIn(base + 1, base + size - 1 - MAX_SWEEP)
            return (start until start + count).filter { it != ip }.map(::addr)
        }

        private fun addr(v: Int) = InetAddress.getByAddress(ByteArray(4) { i -> (v ushr (24 - 8 * i)).toByte() })
    }

    private fun subnets(context: Context, network: Network?): List<Subnet> {
        val cm = context.getSystemService(ConnectivityManager::class.java) ?: return emptyList()
        val lp = cm.getLinkProperties(network ?: cm.activeNetwork) ?: return emptyList()
        return lp.linkAddresses.mapNotNull { la ->
            val a = la.address as? Inet4Address ?: return@mapNotNull null
            if (la.prefixLength !in 8..30) return@mapNotNull null
            Subnet(a.address.fold(0) { acc, b -> (acc shl 8) or (b.toInt() and 0xFF) }, la.prefixLength)
        }
    }
}
