"""Per-second quality analysis of a mono 48 kHz WAV recorded from CABLE Output.

Usage: python tools/analyze_wav.py file.wav [--mark-off SECONDS] [--mark-on SECONDS]

Columns: level, longest digital-silence run (dropouts), share of energy above
4 kHz / 8 kHz (bandwidth), 99 % roll-off frequency and a click count
(sample-to-sample jumps far above the local level).
"""
import argparse
import wave

import numpy as np


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("wav")
    ap.add_argument("--mark-off", type=float, default=None)
    ap.add_argument("--mark-on", type=float, default=None)
    a = ap.parse_args()

    w = wave.open(a.wav)
    sr = w.getframerate()
    x = np.frombuffer(w.readframes(w.getnframes()), dtype=np.int16).astype(np.float32) / 32768
    print(f"{len(x) / sr:.1f} s @ {sr} Hz")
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


if __name__ == "__main__":
    main()
