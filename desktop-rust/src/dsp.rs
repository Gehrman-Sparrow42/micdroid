//! Optional voice processing: noise gate and look-ahead hard limiter.
//!
//! Both run on the TCP receiver thread at the phone's sample rate, between
//! the gain stage and the jitter buffer. They are created only when enabled
//! and dropped when disabled, so they cost nothing while switched off.

use std::collections::VecDeque;

pub fn db_to_lin(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

pub fn lin_to_db(lin: f32) -> f32 {
    20.0 * lin.max(1e-9).log10()
}

/// Brick-wall limiter in the style of Premiere's "Hard Limiter":
/// input boost, maximum amplitude (ceiling), release, fixed look-ahead.
///
/// Gain computation: for every sample the required gain `r = min(1, ceil/|x|)`
/// is computed; the gain applied to the sample leaving the delay line is the
/// box-average (over the look-ahead window) of the sliding minimum of `r`.
/// Every term of that average is <= the `r` of the outgoing sample, so the
/// output never exceeds the ceiling, and the gain ramps down smoothly over
/// the look-ahead instead of jumping (no clicks). Recovery uses an
/// exponential release.
pub struct Limiter {
    window: usize,
    delay: VecDeque<f32>,
    min_q: VecDeque<(u64, f32)>,
    avg: Vec<f32>,
    avg_pos: usize,
    avg_sum: f64,
    idx: u64,
    gain: f32,
    ceiling: f32,
    release_coef: f32,
    rate: f32,
    release_ms: f32,
    min_gain: f32,
}

pub const LIMITER_LOOKAHEAD_MS: f32 = 5.0;

impl Limiter {
    pub fn new(rate: u32, ceiling_db: f32, release_ms: f32) -> Self {
        let la = ((LIMITER_LOOKAHEAD_MS / 1000.0) * rate as f32).round().max(1.0) as usize;
        let window = la + 1;
        let mut l = Self {
            window,
            delay: VecDeque::from(vec![0.0; la]),
            min_q: VecDeque::with_capacity(window + 1),
            avg: vec![1.0; window],
            avg_pos: 0,
            avg_sum: window as f64,
            idx: 0,
            gain: 1.0,
            ceiling: 1.0,
            release_coef: 0.0,
            rate: rate as f32,
            release_ms: -1.0,
            min_gain: 1.0,
        };
        l.set_params(ceiling_db, release_ms);
        l
    }

    pub fn set_params(&mut self, ceiling_db: f32, release_ms: f32) {
        self.ceiling = db_to_lin(ceiling_db).min(1.0);
        if release_ms != self.release_ms {
            self.release_ms = release_ms;
            let samples = (release_ms.max(1.0) / 1000.0) * self.rate;
            self.release_coef = (-1.0 / samples).exp();
        }
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let a = x.abs();
        let r = if a > self.ceiling { self.ceiling / a } else { 1.0 };

        // Sliding minimum of r over the last `window` samples.
        while self.min_q.back().is_some_and(|&(_, v)| v >= r) {
            self.min_q.pop_back();
        }
        self.min_q.push_back((self.idx, r));
        while self
            .min_q
            .front()
            .is_some_and(|&(i, _)| i + self.window as u64 <= self.idx)
        {
            self.min_q.pop_front();
        }
        let m = self.min_q.front().map(|&(_, v)| v).unwrap_or(1.0);

        // Box average of the sliding minimum.
        self.avg_sum += m as f64 - self.avg[self.avg_pos] as f64;
        self.avg[self.avg_pos] = m;
        self.avg_pos += 1;
        if self.avg_pos == self.window {
            self.avg_pos = 0;
            // Re-sum once per window so floating-point error cannot build up.
            self.avg_sum = self.avg.iter().map(|&v| v as f64).sum();
        }
        let target = (self.avg_sum / self.window as f64) as f32;

        self.gain = if target < self.gain {
            target
        } else {
            target + (self.gain - target) * self.release_coef
        };
        self.min_gain = self.min_gain.min(self.gain);

        self.delay.push_back(x);
        let delayed = self.delay.pop_front().unwrap_or(0.0);
        self.idx += 1;
        // Guard against rounding: the ceiling is a hard guarantee.
        (delayed * self.gain).clamp(-self.ceiling, self.ceiling)
    }

    /// Largest gain reduction (dB, positive) since the last call.
    pub fn take_reduction_db(&mut self) -> f32 {
        let g = std::mem::replace(&mut self.min_gain, self.gain);
        -lin_to_db(g)
    }
}

/// Noise gate: mutes the signal while its level stays below the threshold.
/// Fast attack (1 ms), 150 ms hold, 80 ms release, 3 dB hysteresis so it
/// does not chatter around the threshold.
pub struct Gate {
    env: f32,
    env_decay: f32,
    gain: f32,
    attack: f32,
    release: f32,
    hold_samples: u32,
    hold_left: u32,
    open: bool,
}

impl Gate {
    pub fn new(rate: u32) -> Self {
        let r = rate as f32;
        let coef = |ms: f32| 1.0 - (-1.0 / (ms / 1000.0 * r)).exp();
        Self {
            env: 0.0,
            env_decay: (-1.0 / (0.010 * r)).exp(), // 10 ms peak decay
            gain: 0.0,
            attack: coef(1.0),
            release: coef(80.0),
            hold_samples: (0.150 * r) as u32,
            hold_left: 0,
            open: false,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    #[inline]
    pub fn process(&mut self, x: f32, threshold: f32) -> f32 {
        let a = x.abs();
        self.env = if a > self.env { a } else { self.env * self.env_decay };
        if self.env >= threshold {
            self.open = true;
            self.hold_left = self.hold_samples;
        } else if self.env < threshold * 0.708 {
            // -3 dB hysteresis
            if self.hold_left > 0 {
                self.hold_left -= 1;
            } else {
                self.open = false;
            }
        }
        let target = if self.open { 1.0 } else { 0.0 };
        let coef = if target > self.gain { self.attack } else { self.release };
        self.gain += (target - self.gain) * coef;
        x * self.gain
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic pseudo-random noise in -1..1.
    fn noise(n: usize) -> Vec<f32> {
        let mut s: u32 = 0x1234_5678;
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                (s as f32 / u32::MAX as f32) * 2.0 - 1.0
            })
            .collect()
    }

    #[test]
    fn limiter_never_exceeds_ceiling_with_heavy_boost() {
        let ceil_db = -1.0;
        let ceil = db_to_lin(ceil_db);
        let mut l = Limiter::new(48000, ceil_db, 100.0);
        let boost = db_to_lin(24.0);
        let mut peak = 0f32;
        for (i, x) in noise(48000 * 2).into_iter().enumerate() {
            // bursts of loud and quiet sections
            let env = if (i / 4800) % 2 == 0 { 0.8 } else { 0.05 };
            let y = l.process(x * env * boost);
            peak = peak.max(y.abs());
        }
        assert!(peak <= ceil + 1e-6, "peak {peak} > ceiling {ceil}");
        assert!(peak > ceil * 0.9, "limiter should drive close to the ceiling, got {peak}");
        assert!(l.take_reduction_db() > 6.0);
    }

    #[test]
    fn limiter_is_transparent_below_ceiling() {
        let mut l = Limiter::new(48000, -1.0, 100.0);
        let la = (LIMITER_LOOKAHEAD_MS / 1000.0 * 48000.0) as usize;
        let input: Vec<f32> = noise(10_000).iter().map(|v| v * 0.5).collect();
        let out: Vec<f32> = input.iter().map(|&x| l.process(x)).collect();
        for i in la..input.len() {
            assert!((out[i] - input[i - la]).abs() < 1e-6, "sample {i}");
        }
        assert!(l.take_reduction_db() < 1e-3);
    }

    #[test]
    fn limiter_gain_changes_smoothly() {
        // A sudden loud step must not produce a gain jump larger than the
        // box filter allows (1/window per sample).
        let mut l = Limiter::new(48000, -6.0, 50.0);
        let mut prev_gain = 1.0f32;
        for i in 0..4800 {
            let x = if i < 1000 { 0.1 } else { 1.0 };
            l.process(x);
            let step = (prev_gain - l.gain).abs();
            assert!(step <= 1.0 / l.window as f32 + 1e-4, "gain jump {step} at {i}");
            prev_gain = l.gain;
        }
    }

    #[test]
    fn gate_closes_on_quiet_and_opens_on_loud() {
        let thr = db_to_lin(-40.0);
        let mut g = Gate::new(48000);
        // quiet hiss at -60 dB for 0.5 s: must be (almost) silenced
        let hiss: Vec<f32> = noise(24000).iter().map(|v| v * 0.001).collect();
        let mut last = 0.0;
        for &x in &hiss {
            last = g.process(x, thr).abs();
        }
        assert!(!g.is_open());
        assert!(last < 1e-5);
        // speech-level signal at -12 dB: passes after the 1 ms attack
        let mut out = 0.0;
        for x in noise(4800) {
            out = g.process(x * 0.25, thr);
        }
        assert!(g.is_open());
        assert!(out.abs() > 0.0);
        assert!((g.gain - 1.0).abs() < 1e-3);
    }

    #[test]
    fn gate_holds_through_short_pauses() {
        let thr = db_to_lin(-40.0);
        let mut g = Gate::new(48000);
        for x in noise(4800) {
            g.process(x * 0.25, thr);
        }
        // 50 ms of silence is shorter than the 150 ms hold
        for _ in 0..2400 {
            g.process(0.0, thr);
        }
        assert!(g.is_open());
    }
}
