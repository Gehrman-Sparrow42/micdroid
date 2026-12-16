# Wire protocol (v1)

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
