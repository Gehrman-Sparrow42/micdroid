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
| 14     | 2    | flags         | bit 0: the phone is on standby (section 4); the rest `0` |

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

## 4. Standby (PC -> phone), 4 bytes each

After `PMOK` the PC may send:

* `PSBY` — stand by: no app on the PC records from the cable. The phone stops
  the microphone and sends nothing, but keeps the connection.
* `PRSM` — resume: an app records again. The phone closes this connection and
  connects again at once, which starts a fresh stream.

A phone that is on standby when it connects sets hello flag bit 0. If no app
records, the PC then sends `PSBY` right after `PMOK`, and the phone waits up to
500 ms for it before it turns the microphone on. Without the flag the PC lets
the phone stream for 30 s first.

A phone that never reads after `PMOK` just keeps streaming; the PC ignores it.

## 5. Liveness

While streaming, the PC closes the connection if no bytes arrive for 3 s. On
standby it only ends when the connection closes (cable out, tunnel gone). The
phone reconnects 1 s after any I/O error. A new connection replaces an
existing one.


# v2 (Wi-Fi)

Status: phases 1-4 of docs/WIFI_PLAN.md: paired phones only, mutual
authentication, encrypted audio. The PC only listens on the network while
"Allow Wi-Fi connections" is on.

## 1. Control connection (TCP, PC port 5000)

The phone connects, sends the 4 bytes `PMC2`, then control frames:
`u32 length` + UTF-8 JSON object with a `"t"` tag. Frames are at most 64 KiB.

```
phone -> PC  {"t":"hello","v":2,"device_name":"POCO X6 Pro","rate":48000,"channels":1,"codecs":["pcm16"],
              "device_id":"<uuid>","nonce_c":"<16 bytes, base64>"}
PC -> phone  {"t":"challenge","pc_id":"<32 hex>","pc_name":"BERKAYPC","nonce_s":"<16 bytes, base64>"}
phone -> PC  {"t":"auth","mac":"<HMAC, base64>"}
PC -> phone  {"t":"welcome","v":2,"pc_name":"BERKAYPC","udp_port":5001,"session_id":123456789,
              "config":{"codec":"pcm16","frame_ms":10,"redundancy":false},"mac":"<HMAC, base64>"}
any step: PC -> phone  {"t":"reject","reason":"...","code":"not_paired"|"update_app"}
```

A phone on standby adds `"standby":true` to its hello. If no app records from
the cable, `standby` then follows right after `welcome`; the phone waits up to
500 ms for it before it turns the microphone on.

### Pairing and authentication

A phone pairs once over USB: through the adb tunnel it opens a control
connection, sends `PMC2` and `{"t":"pair_request","device_id","device_name"}`,
and gets `{"t":"pair","pc_id","pc_name","key":"<32 bytes, base64>"}`. The PC
accepts pairing requests only from loopback addresses (the adb tunnel or a
local tool) and replaces any older key of that device. It stores keys
encrypted with Windows DPAPI (`%LOCALAPPDATA%\micdroid\pairings.json`); the
phone encrypts them with a key in the Android Keystore.

With the pairing key `K` and
`transcript = "micdroid-v2\n" + device_id + "\n" + pc_id + "\n" + b64(nonce_c) + "\n" + b64(nonce_s)`:

- `auth.mac = HMAC-SHA256(K, transcript + "\ncli")`: the phone knows `K`.
- `welcome.mac = HMAC-SHA256(K, transcript + "\nsrv")`: the PC knows `K`.
  The phone sends no audio before checking it.
- Session audio key: `HKDF-SHA256(ikm = K, salt = nonce_c || nonce_s,
  info = "micdroid audio v2")`, 16 bytes.

A hello from an unknown device, or a wrong MAC, gets `reject` with code
`not_paired`; the phone then tries to pair over USB and otherwise tells the
user to connect the cable once. A hello without `device_id` (an app from
before pairing) gets code `update_app`. Control messages after the handshake
are not authenticated: someone on the network path could fake a `ping`
or `report`, but cannot inject, read or replay audio.

During the session:

| Message | Direction | When | Fields |
|---|---|---|---|
| `ping` | PC -> phone | every 1 s | `t_pc`: PC clock in us since the session started |
| `pong` | phone -> PC | reply to ping | `t_pc` echoed (gives the round-trip time); optional `t_ph`, `cap_s`, `cap_t` (below) |
| `report` | PC -> phone | every 1 s | `loss_pct`, `late`, `concealed`, `recovered`, `jitter_ms`, `target_ms`, `rtt_ms`, `latency_ms`, `gap_ms` |
| `config` | PC -> phone | when the latency preset changes | `config` (same shape as in `welcome`) |
| `bye` | either | on clean shutdown | |
| `reject` | PC -> phone | the phone was removed from the PC's paired list | `reason`, `code`: `not_paired`; the PC then closes the session |
| `standby` | PC -> phone | no app records from the cable: after the set time if one did in this session, else after 30 s, or at once if the hello said `standby` | none. The phone stops the microphone and audio; the PC now pings every 20 s and ends the session after 65 s of silence |
| `resume` | PC -> phone | an app records from the cable again | none. The phone closes the session and connects again at once; the PC closes it after 3 s if the phone doesn't |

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

### Discovery

The phone broadcasts `PMD2` + `{"t":"discover","device_id":"..."}` to UDP
port 5001 (255.255.255.255 and the subnet broadcast) and, without an answer,
sends the same datagram to each address of its subnet (at most 1024). Each PC
app with Wi-Fi on answers senders with a private, link-local or loopback
address: `PMD2` + `{"t":"here","pc_id":"...","pc_name":"..."}`. The phone
prefers PCs it is paired with and saves the address that worked.

## 2. Audio datagram (UDP, PC port from `welcome`)

| Offset | Size | Field | Value |
|---:|---:|---|---|
| 0 | 1 | version | `2` |
| 1 | 1 | type | `1` = audio |
| 2 | 1 | flags | bit 0: redundant frame follows, bit 1: phone muted, bit 2: encrypted (always set) |
| 3 | 1 | codec | `0` = pcm16 |
| 4 | 4 | session_id | from `welcome`; other values are dropped |
| 8 | 4 | seq | +1 per packet |
| 12 | 4 | sample_index | capture position of the first sample (wraps) |
| 16 | 2 | len | bytes in the frame |
| 18 | len | frame | 10 ms of mono i16 PCM (960 bytes at 48 kHz) |
| ... | 2 + n | redundant frame | only with flag bit 0: the previous packet's frame (`seq - 1`) |
| end | 16 | tag | AES-GCM tag |

Everything after the 16-byte header is AES-128-GCM ciphertext under the
session audio key, followed by the tag. The header is the associated data
(authenticated, not encrypted), and the 12-byte nonce is
`session_id (u32 LE) || seq (u32 LE) || 0 (u32)`; the key changes every
session, so a nonce never repeats under one key. The PC drops packets that
are not encrypted, fail authentication, or whose `seq` was already seen or
is 64 or more behind the newest (replay window).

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
