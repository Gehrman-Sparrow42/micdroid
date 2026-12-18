# Wire protocols

Two protocols share TCP port 5000; the first four bytes tell them apart
(`PMIC` = v1, `PMC2` = v2). All integers are little-endian.

- **v1 (USB)**: raw PCM over TCP through `adb reverse`. Accepted only from
  127.0.0.1.
- **v2 (Wi-Fi)**: JSON control messages over TCP, audio over UDP port 5001.

# v1 (USB)

Transport: TCP. The phone connects to `127.0.0.1:5000` on the phone, which
`adb reverse tcp:5000 tcp:5000` tunnels to `127.0.0.1:5000` on the PC.
Both sides set `TCP_NODELAY`.

All integers are little-endian.

## 1. Client hello (phone -> PC), 16 bytes

| Offset | Size | Field         | Value                         |
|-------:|-----:|---------------|-------------------------------|
| 0      | 4    | magic         | ASCII `PMIC`                  |
| 4      | 2    | version       | `1`                           |
| 6      | 2    | channels      | `1` (mono)                    |
| 8      | 4    | sample_rate   | e.g. `48000`                  |
| 12     | 2    | bits          | `16` (signed PCM)             |
| 14     | 2    | flags         | reserved, `0`                 |

## 2. Server reply (PC -> phone), 4 bytes

* `PMOK` — accepted, PCM may follow.
* `PMER` — rejected (unsupported version/format); the server closes the socket.

Why a reply at all: `adb reverse` accepts the TCP connection on the phone even
when nothing listens on the PC, then closes it a moment later. Without a reply
the phone would believe it is connected. The client waits up to 2 s for the
reply and treats a timeout / EOF as "PC app not running", then retries.

## 3. Audio stream (phone -> PC)

Raw interleaved PCM, `bits`-bit signed LE, no framing. The phone writes in
10 ms chunks (480 frames @ 48 kHz = 960 bytes mono) but the receiver must not
rely on chunk boundaries.

When the phone is muted it keeps sending zeros, so the PC-side clock-drift
controller keeps a steady input rate.

## 4. Liveness

The PC closes the connection if no bytes arrive for 3 s. The phone reconnects
1 s after any I/O error. A new connection replaces an existing one.


# v2 (Wi-Fi)

Status: phase 1 of docs/WIFI_PLAN.md. No authentication or encryption yet
(planned for phase 4); the PC only listens on the network while
"Allow Wi-Fi connections" is on.

## 1. Control connection (TCP, PC port 5000)

The phone connects, sends the 4 bytes `PMC2`, then control frames:
`u32 length` + UTF-8 JSON object with a `"t"` tag. Frames are at most 64 KiB.

```
phone -> PC  {"t":"hello","v":2,"device_name":"POCO X6 Pro","rate":48000,"channels":1,"codecs":["pcm16"]}
PC -> phone  {"t":"welcome","v":2,"pc_name":"BERKAYPC","udp_port":5001,"session_id":123456789,
              "config":{"codec":"pcm16","frame_ms":10,"redundancy":false}}
         or  {"t":"reject","reason":"..."}
```

During the session:

| Message | Direction | When | Fields |
|---|---|---|---|
| `ping` | PC -> phone | every 1 s | `t_pc`: PC clock in us since the session started |
| `pong` | phone -> PC | reply to ping | `t_pc` echoed (gives the round-trip time); optional `t_ph`, `cap_s`, `cap_t` (below) |
| `report` | PC -> phone | every 1 s | `loss_pct`, `late`, `concealed`, `recovered`, `jitter_ms`, `target_ms`, `rtt_ms`, `latency_ms`, `gap_ms` |
| `config` | PC -> phone | when the latency preset changes | `config` (same shape as in `welcome`) |
| `bye` | either | on clean shutdown | |

Latency measurement fields in `pong` (all optional; a phone without them
gets no latency estimate):

- `t_ph`: the phone's monotonic clock (us) when it replied. With the ping's
  send and receive times the PC estimates the clock offset NTP-style, using
  the lowest round trip of the last 16 pongs.
- `f_mhz`: frequency of the phone's Wi-Fi link (for the PC UI: 2.4 / 5 / 6 GHz).
- `cap_s`, `cap_t`: capture anchor. Sample index `cap_s` (u32, the index
  after the last chunk sent) was read from the microphone at phone time
  `cap_t` (us). The phone takes the earliest estimate over the last two
  seconds, since reads can be late but never early. The microphone's own
  hardware path is not included.

In `report`, `latency_ms` is the PC's estimate from capture to the VB-Cable
input (median one-way delay + ring buffer + output period; 0 while
unknown) and `gap_ms` the largest gap between packet arrivals in the last
10 s.

Either side treats 3-4 s without any control message as a dead link. The
phone reconnects 1 s after any failure; a new session replaces the old one.

## 2. Audio datagram (UDP, PC port from `welcome`)

| Offset | Size | Field | Value |
|---:|---:|---|---|
| 0 | 1 | version | `2` |
| 1 | 1 | type | `1` = audio |
| 2 | 1 | flags | bit 0: redundant frame follows, bit 1: phone muted |
| 3 | 1 | codec | `0` = pcm16 |
| 4 | 4 | session_id | from `welcome`; other values are dropped |
| 8 | 4 | seq | +1 per packet |
| 12 | 4 | sample_index | capture position of the first sample (wraps) |
| 16 | 2 | len | bytes in the frame |
| 18 | len | frame | 10 ms of mono i16 PCM (960 bytes at 48 kHz) |
| ... | 2 + n | redundant frame | only with flag bit 0: the previous packet's frame (`seq - 1`) |

The phone marks the socket with DSCP EF (traffic class `0xB8`) so Wi-Fi
sends it in the WMM voice access class, binds it to the Wi-Fi network, and
holds a low-latency Wi-Fi lock while streaming.

## 3. Receiver behaviour (PC)

- Packets are re-ordered by `seq`. A missing frame is restored from the
  redundant copy in the next packet when available.
- Concealment is decided right before each output callback: if the frame the
  callback needs has not arrived, the receiver either skips it (a later packet
  already arrived, so it is lost) or stretches with concealment and keeps
  waiting (nothing newer arrived, so the network is stalling; the held
  packets are played when they come, which grows the buffer).
- The buffer target follows the measured delay variation (p95/p99/max by
  latency preset) within the preset's bounds, and never goes below one output
  callback + 20 ms.
