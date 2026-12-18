#!/usr/bin/env python3
"""Fake phone for protocol v2 (Wi-Fi): streams a sine wave over UDP and can
simulate a bad network.

    python tools/wifi_sender.py                          # clean network, forever
    python tools/wifi_sender.py --seconds 30 --loss 2 --jitter 40
    python tools/wifi_sender.py --burst-loss 0.5 --burst-len 4 --spike-ms 150 --spike-every 5

Impairments (all applied on the sending side, before the packet leaves):
  --loss P            drop P % of packets at random
  --burst-loss P      chance (%) per packet of starting a loss burst ...
  --burst-len N       ... whose mean length is N packets
  --jitter MS         add a random delay of 0..MS ms to each packet (reorders)
  --spike-ms MS       every --spike-every seconds, hold all packets for MS ms
                      (like a Wi-Fi stall) and then release them at once;
                      --spike-count N makes it N stalls --spike-spacing ms apart
  --duplicate P       send P % of packets twice
  --drift-ppm PPM     phone clock runs fast (+) or slow (-)

The PC's per-second report (loss, jitter, buffer target) is printed.
"""
import argparse
import heapq
import json
import math
import random
import socket
import struct
import sys
import threading
import time

HEADER = struct.Struct("<BBBBIII")  # version, type, flags, codec, session, seq, sample_index
FLAG_REDUNDANT = 1


def send_msg(sock: socket.socket, msg: dict) -> None:
    body = json.dumps(msg).encode()
    sock.sendall(struct.pack("<I", len(body)) + body)


def recv_exact(sock: socket.socket, n: int) -> bytes:
    buf = b""
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise ConnectionError("PC closed the control connection")
        buf += chunk
    return buf


def recv_msg(sock: socket.socket) -> dict:
    (n,) = struct.unpack("<I", recv_exact(sock, 4))
    return json.loads(recv_exact(sock, n))


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=5000)
    ap.add_argument("--rate", type=int, default=48000)
    ap.add_argument("--freq", type=float, default=440.0)
    ap.add_argument("--amp", type=float, default=0.3)
    ap.add_argument("--seconds", type=float, default=0, help="0 = forever")
    ap.add_argument("--loss", type=float, default=0.0)
    ap.add_argument("--burst-loss", type=float, default=0.0)
    ap.add_argument("--burst-len", type=float, default=3.0)
    ap.add_argument("--jitter", type=float, default=0.0)
    ap.add_argument("--spike-ms", type=float, default=0.0)
    ap.add_argument("--spike-every", type=float, default=5.0)
    ap.add_argument("--spike-count", type=int, default=1,
                    help="stalls per event, e.g. 13 to mimic a Wi-Fi scan cluster")
    ap.add_argument("--spike-spacing", type=float, default=200.0,
                    help="ms between the starts of stalls within one event")
    ap.add_argument("--duplicate", type=float, default=0.0)
    ap.add_argument("--drift-ppm", type=float, default=0.0)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--quiet", action="store_true", help="do not print PC reports")
    args = ap.parse_args()
    rng = random.Random(args.seed)

    ctl = socket.create_connection((args.host, args.port), timeout=3)
    ctl.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    ctl.sendall(b"PMC2")
    send_msg(ctl, {"t": "hello", "v": 2, "device_name": "wifi_sender.py", "rate": args.rate,
                   "channels": 1, "codecs": ["pcm16"]})
    welcome = recv_msg(ctl)
    if welcome.get("t") != "welcome":
        print(f"PC rejected us: {welcome}", file=sys.stderr)
        return 1
    ctl.settimeout(None)
    session = welcome["session_id"]
    config = dict(welcome["config"])
    print(f"session {session:08x}, config {config}", flush=True)

    udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    udp.connect((args.host, welcome["udp_port"]))

    stop = threading.Event()
    reports = []
    # (sample index after the last generated chunk, perf_counter when generated):
    # the capture anchor a real phone sends in its pongs.
    anchor = [None]

    def control_reader() -> None:
        try:
            while not stop.is_set():
                m = recv_msg(ctl)
                if m["t"] == "ping":
                    pong = {"t": "pong", "t_pc": m["t_pc"], "t_ph": int(time.perf_counter() * 1e6)}
                    if anchor[0] is not None:
                        s, t = anchor[0]
                        pong.update(cap_s=s & 0xFFFFFFFF, cap_t=int(t * 1e6))
                    send_msg(ctl, pong)
                elif m["t"] == "report":
                    reports.append(m)
                    if not args.quiet:
                        print("PC: loss {loss_pct:4.1f} %  jitter {jitter_ms:5.1f} ms  target {target_ms:5.1f} ms  "
                              "recovered {recovered}  concealed {concealed}  late {late}  rtt {rtt_ms:.1f} ms  "
                              "latency {latency_ms:.0f} ms  gap {gap_ms:.0f} ms"
                              .format(**m), flush=True)
                elif m["t"] == "config":
                    config.update(m["config"])
                    print(f"new config {config}", flush=True)
        except (ConnectionError, OSError, json.JSONDecodeError) as e:
            if not stop.is_set():
                print(f"control: {e}", file=sys.stderr)
                stop.set()

    threading.Thread(target=control_reader, daemon=True).start()

    # Outgoing packets wait in a heap until their (impaired) send time.
    queue: list = []
    qlock = threading.Condition()

    def sender() -> None:
        while not stop.is_set():
            with qlock:
                while not queue and not stop.is_set():
                    qlock.wait(0.1)
                if stop.is_set():
                    return
                due, _, data = queue[0]
                now = time.perf_counter()
                if due > now:
                    qlock.wait(due - now)
                    continue
                heapq.heappop(queue)
            udp.send(data)

    threading.Thread(target=sender, daemon=True).start()

    chunk = args.rate // 100
    real_rate = args.rate * (1 + args.drift_ppm / 1e6)
    step = 2 * math.pi * args.freq / args.rate
    phase = 0.0
    seq = 0
    sample_index = 0
    prev_frame = None
    in_burst = False
    dropped = sent = 0
    start = time.perf_counter()
    try:
        while not stop.is_set() and (args.seconds == 0 or sample_index < args.seconds * args.rate):
            samples = []
            for _ in range(chunk):
                samples.append(int(args.amp * 32767 * math.sin(phase)))
                phase += step
            phase %= 2 * math.pi
            frame = struct.pack(f"<{chunk}h", *samples)

            flags = 0
            payload = struct.pack("<H", len(frame)) + frame
            if config.get("redundancy") and prev_frame is not None:
                flags |= FLAG_REDUNDANT
                payload += struct.pack("<H", len(prev_frame)) + prev_frame
            data = HEADER.pack(2, 1, flags, 0, session, seq & 0xFFFFFFFF, sample_index & 0xFFFFFFFF) + payload
            prev_frame = frame

            now = time.perf_counter()
            # Loss model: independent loss + Gilbert-style bursts.
            if in_burst:
                in_burst = rng.random() >= 1.0 / max(args.burst_len, 1.0)
            elif rng.random() < args.burst_loss / 100:
                in_burst = True
            lost = in_burst or rng.random() < args.loss / 100
            if lost:
                dropped += 1
            else:
                delay = rng.uniform(0, args.jitter) / 1000 if args.jitter > 0 else 0.0
                if args.spike_ms > 0:
                    t = now - start
                    period = args.spike_every
                    into = t % period
                    for c in range(args.spike_count):
                        end = period - c * args.spike_spacing / 1000
                        if end - args.spike_ms / 1000 <= into < end:
                            delay += end - into  # held until this stall ends
                            break
                copies = 2 if rng.random() < args.duplicate / 100 else 1
                with qlock:
                    for _ in range(copies):
                        heapq.heappush(queue, (now + delay, seq + rng.random() / 10, data))
                    qlock.notify()
                sent += 1

            seq += 1
            sample_index += chunk
            anchor[0] = (sample_index, now)
            due = start + sample_index / real_rate
            pause = due - time.perf_counter()
            if pause > 0:
                time.sleep(pause)
    except KeyboardInterrupt:
        pass
    time.sleep(0.3)  # let delayed packets go out
    stop.set()
    try:
        send_msg(ctl, {"t": "bye"})
    except OSError:
        pass
    ctl.close()
    total = sent + dropped
    print(f"done: {total} packets, {dropped} dropped ({dropped * 100 / max(total, 1):.1f} %)")
    if reports:
        last = reports[-1]
        print(json.dumps({"final_report": last}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
