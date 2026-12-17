"""Per-second quality analysis of a mono 48 kHz WAV recorded from CABLE Output.

Usage: python tools/analyze_wav.py file.wav [--mark-off SECONDS] [--mark-on SECONDS]

Columns: level, longest digital-silence run (dropouts), share of energy above
4 kHz / 8 kHz (bandwidth), 99 % roll-off frequency and a click count
(sample-to-sample jumps far above the local level).

--tone: the recording is a steady test tone (tools/sine_sender.py,
tools/wifi_sender.py). Prints a summary instead: the share of 10 ms blocks
whose level deviates more than 1 dB from the median (dropouts, concealment,
skips) and the longest such run.
"""
import argparse
import wave

import numpy as np


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("wav")
    ap.add_argument("--mark-off", type=float, default=None)
    ap.add_argument("--mark-on", type=float, default=None)
    ap.add_argument("--tone", action="store_true")
    ap.add_argument("--skip", type=float, default=1.0, help="--tone: ignore the first N seconds")
    a = ap.parse_args()

    w = wave.open(a.wav)
    sr = w.getframerate()
    x = np.frombuffer(w.readframes(w.getnframes()), dtype=np.int16).astype(np.float32) / 32768
    print(f"{len(x) / sr:.1f} s @ {sr} Hz")
    if a.tone:
        tone_summary(x, sr, a.skip)
        return
    for s in range(len(x) // sr):
        seg = x[s * sr:(s + 1) * sr]
        rms = np.sqrt(np.mean(seg**2))
        z = np.concatenate(([0], (seg == 0).astype(np.int8), [0]))
        edges = np.flatnonzero(np.diff(z))
        longest = (edges[1::2] - edges[::2]).max() if len(edges) else 0
        sp = np.abs(np.fft.rfft(seg * np.hanning(len(seg)))) ** 2
        f = np.fft.rfftfreq(len(seg), 1 / sr)
        tot = sp.sum() + 1e-20
        hf4 = 10 * np.log10(sp[f > 4000].sum() / tot + 1e-20)
        hf8 = 10 * np.log10(sp[f > 8000].sum() / tot + 1e-20)
        rolloff = f[np.searchsorted(np.cumsum(sp) / tot, 0.99)]
        clicks = int((np.abs(np.diff(seg)) > 8 * rms + 0.02).sum())
        mark = ""
        if a.mark_off is not None and a.mark_on is not None:
            mark = "OFF" if a.mark_off <= s < a.mark_on else "on "
        print(
            f"{s:3d}s {mark} rms {20 * np.log10(rms + 1e-9):6.1f} dB  "
            f"zero-run {longest / sr * 1000:6.1f} ms  >4k {hf4:6.1f} dB  >8k {hf8:6.1f} dB  "
            f"rolloff99 {rolloff:6.0f} Hz  clicks {clicks}"
        )


def tone_summary(x: np.ndarray, sr: int, skip: float) -> None:
    blk = sr // 100
    x = x[int(skip * sr):]
    n = len(x) // blk
    if n == 0:
        print("too short")
        return
    rms = np.sqrt(np.mean(x[: n * blk].reshape(n, blk) ** 2, axis=1))
    db = 20 * np.log10(rms + 1e-9)
    # Ignore leading/trailing silence (before the stream started / after it ended).
    active = np.flatnonzero(db > -60)
    if len(active) == 0:
        print("no signal")
        return
    db = db[active[0]: active[-1] + 1]
    med = np.median(db)
    bad = np.abs(db - med) > 1.0
    runs, cur = [], 0
    for b in bad:
        cur = cur + 1 if b else 0
        runs.append(cur)
    print(f"signal {len(db) / 100:.1f} s, level {med:.1f} dBFS, "
          f"affected 10 ms blocks {bad.sum()} ({bad.mean() * 100:.2f} %), "
          f"longest affected run {max(runs) * 10} ms")


if __name__ == "__main__":
    main()
