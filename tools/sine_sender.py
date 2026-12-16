#!/usr/bin/env python3
"""Fake phone: speaks protocol v1 and streams a sine wave to the desktop app.

Use it to test the desktop side without a phone:

    python tools/sine_sender.py                 # 440 Hz, 48 kHz, forever
    python tools/sine_sender.py --freq 1000 --seconds 10 --drift-ppm 300

--drift-ppm simulates a phone clock that runs fast (+) or slow (-) relative
to the PC, to exercise the drift controller.
"""
import argparse
import math
import socket
import struct
import sys
import time


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=5000)
    ap.add_argument("--rate", type=int, default=48000)
    ap.add_argument("--freq", type=float, default=440.0)
    ap.add_argument("--amp", type=float, default=0.3)
    ap.add_argument("--seconds", type=float, default=0, help="0 = forever")
    ap.add_argument("--drift-ppm", type=float, default=0.0)
    args = ap.parse_args()

    s = socket.create_connection((args.host, args.port), timeout=2)
    s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    s.sendall(b"PMIC" + struct.pack("<HHIHH", 1, 1, args.rate, 16, 0))
    reply = s.recv(4)
    if reply != b"PMOK":
        print(f"server rejected us: {reply!r}", file=sys.stderr)
        return 1
    print(f"connected, streaming {args.freq} Hz @ {args.rate} Hz", flush=True)

    chunk = args.rate // 100  # 10 ms
    real_rate = args.rate * (1 + args.drift_ppm / 1e6)
    phase = 0.0
    step = 2 * math.pi * args.freq / args.rate
    sent = 0
    start = time.perf_counter()
    while args.seconds == 0 or sent < args.seconds * args.rate:
        samples = []
        for _ in range(chunk):
            samples.append(int(args.amp * 32767 * math.sin(phase)))
            phase += step
        phase %= 2 * math.pi
        s.sendall(struct.pack(f"<{chunk}h", *samples))
        sent += chunk
        # pace to the (possibly drifting) "phone clock"
        due = start + sent / real_rate
        delay = due - time.perf_counter()
        if delay > 0:
            time.sleep(delay)
    s.close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
