//! Fast buffer drain on Wi-Fi: drop quiet frames while the jitter buffer is
//! above its target.
//!
//! After a stall cluster (on the test phone: Google Play services' Wi-Fi
//! location scan every ~2 minutes) the target rises and the buffer fills up.
//! The drift correction can only drain it at ~5 ms/s, so each cluster left
//! ~40 s of extra latency. Dropping whole 10 ms frames during pauses (between
//! words, background noise) drains it in about a second of quiet without
//! touching speech. A 1 ms crossfade hides the joint.
//!
//! "Quiet" is relative to the tracked noise floor and capped at -40 dBFS, so
//! continuous sound (music, a steady voice) is never shortened; there only the
//! drift correction drains.

const XFADE: usize = 48;
/// Never treat a frame louder than this as quiet (-40 dBFS RMS).
const QUIET_CAP: f32 = 0.01;
/// Frames below this are always quiet (-70 dBFS RMS).
const QUIET_FLOOR: f32 = 3e-4;
/// The noise floor follows quieter frames at once (but not below
/// `QUIET_FLOOR`: faded concealment frames or a muted phone are near zero,
/// and the slow rise would then need ~25 s to get back to room noise) and
/// rises 0.2 % per frame (about 20 % per second), so it stays near the
/// level between words.
const FLOOR_RISE: f32 = 1.002;

pub struct QuietDrain {
    frame_len: usize,
    floor: f32,
    /// Start of the last dropped frame, blended into the next kept frame.
    xfade_from: Option<Vec<f32>>,
    pub dropped: u64,
}

impl QuietDrain {
    pub fn new(frame_len: usize) -> Self {
        Self { frame_len, floor: QUIET_CAP, xfade_from: None, dropped: 0 }
    }

    /// Filter the frames in `buf` (whole `frame_len` frames, in order).
    /// While `excess` (samples above target) covers a whole frame, quiet
    /// frames are dropped. Updates the noise floor for every frame.
    pub fn apply(&mut self, buf: &mut Vec<f32>, mut excess: usize) {
        let n = self.frame_len;
        let mut kept = 0;
        let mut i = 0;
        while i + n <= buf.len() {
            let rms = (buf[i..i + n].iter().map(|v| v * v).sum::<f32>() / n as f32).sqrt();
            self.floor = if rms < self.floor {
                rms.max(QUIET_FLOOR)
            } else {
                (self.floor * FLOOR_RISE).min(QUIET_CAP)
            };
            let quiet = rms < QUIET_CAP && rms <= (self.floor * 2.0).max(QUIET_FLOOR);
            if quiet && excess >= n {
                excess -= n;
                self.dropped += 1;
                self.xfade_from = Some(buf[i..i + XFADE.min(n)].to_vec());
            } else {
                if kept != i {
                    buf.copy_within(i..i + n, kept);
                }
                if let Some(from) = self.xfade_from.take() {
                    let m = from.len();
                    for (k, (o, f)) in buf[kept..kept + m].iter_mut().zip(from).enumerate() {
                        let w = (k + 1) as f32 / (m + 1) as f32;
                        *o = f * (1.0 - w) + *o * w;
                    }
                }
                kept += n;
            }
            i += n;
        }
        // A partial frame at the end (not expected) is kept as is.
        let tail = buf.len() - i;
        if tail > 0 {
            buf.copy_within(i.., kept);
            kept += tail;
        }
        buf.truncate(kept);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const N: usize = 480;

    fn frame(amp: f32, phase0: usize) -> Vec<f32> {
        (0..N).map(|i| amp * ((i + phase0) as f32 * 0.05).sin()).collect()
    }

    fn frames(amps: &[f32]) -> Vec<f32> {
        amps.iter().enumerate().flat_map(|(k, &a)| frame(a, k * N)).collect()
    }

    #[test]
    fn drops_quiet_frames_only_while_over_target() {
        let mut d = QuietDrain::new(N);
        // Quiet room noise around -60 dBFS, one loud frame in between.
        let mut buf = frames(&[0.001, 0.001, 0.3, 0.001, 0.001, 0.001]);
        d.apply(&mut buf, 3 * N);
        assert_eq!(buf.len(), 3 * N);
        assert_eq!(d.dropped, 3);
        // The loud frame survived.
        let peak = buf.iter().fold(0f32, |m, v| m.max(v.abs()));
        assert!(peak > 0.29);
        // Nothing dropped without excess.
        let mut buf = frames(&[0.001; 4]);
        d.apply(&mut buf, N - 1);
        assert_eq!(buf.len(), 4 * N);
    }

    #[test]
    fn near_silence_does_not_pin_the_floor() {
        // Faded concealment (near zero), then room noise at -69 dBFS RMS.
        let mut d = QuietDrain::new(N);
        let mut buf = frames(&[1e-6, 1e-6, 1e-6]);
        d.apply(&mut buf, 0);
        let mut buf = frames(&[0.0005, 0.0005]);
        d.apply(&mut buf, 2 * N);
        assert_eq!(d.dropped, 2);
    }

    #[test]
    fn continuous_sound_is_never_shortened() {
        let mut d = QuietDrain::new(N);
        // Several seconds of steady -20 dBFS: the floor rises but the cap holds.
        for _ in 0..1000 {
            let mut buf = frames(&[0.14]);
            d.apply(&mut buf, 100 * N);
            assert_eq!(buf.len(), N);
        }
        assert_eq!(d.dropped, 0);
    }

    #[test]
    fn crossfade_keeps_the_joint_smooth() {
        let mut d = QuietDrain::new(N);
        // A quiet but continuous sine; dropping a frame shifts the phase.
        let mut buf = frames(&[0.002, 0.002, 0.002]);
        d.apply(&mut buf, N);
        assert_eq!(buf.len(), 2 * N);
        let max_step = buf.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0f32, f32::max);
        // The sine's own step is 0.002 * 0.05 = 1e-4; a raw cut could jump up to 0.004.
        assert!(max_step < 0.0005, "step {max_step}");
    }
}
