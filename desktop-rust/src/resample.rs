//! Adaptive resampler that also absorbs clock drift between phone and PC.
//!
//! The phone's ADC clock and the PC's DAC clock are never exactly equal, so a
//! fixed-size jitter buffer slowly fills up or drains. Instead of dropping
//! samples when it gets too full (audible clicks), we nudge the playback ratio
//! by up to ±0.5% based on how far the (smoothed) buffer fill is from the
//! target. Linear interpolation is plenty for speech at ratios ~1.0.
//!
//! Safety nets: underrun -> silence + re-buffer to target; gross overfill
//! (e.g. after a hiccup) -> skip back to target.

/// Minimal FIFO interface so the resampler can be unit-tested without ringbuf.
pub trait Source {
    fn pop(&mut self) -> Option<f32>;
    fn len(&self) -> usize;
    fn skip(&mut self, n: usize) -> usize;
}

impl Source for ringbuf::HeapCons<f32> {
    fn pop(&mut self) -> Option<f32> {
        ringbuf::traits::Consumer::try_pop(self)
    }
    fn len(&self) -> usize {
        ringbuf::traits::Observer::occupied_len(self)
    }
    fn skip(&mut self, n: usize) -> usize {
        ringbuf::traits::Consumer::skip(self, n)
    }
}

/// Jitter target to use: the user's setting, raised automatically when audio
/// arrives in bursts (e.g. a phone OS batching capture while the screen is
/// off) so bursts are absorbed instead of causing underrun/skip cycles.
pub fn effective_target_ms(user_ms: f32, arrival_gap_ms: f32) -> f32 {
    // Normal 10 ms packets with scheduler noise stay well under 40 ms.
    if arrival_gap_ms <= 40.0 {
        return user_ms;
    }
    user_ms.max((arrival_gap_ms * 1.25 + 10.0).min(400.0))
}

const MAX_ADJUST: f64 = 0.005; // ±0.5 %
const KP: f64 = 0.003; // ratio change per unit of relative fill error
const SMOOTH_SECS: f64 = 1.0; // EMA time constant for fill level
const FADE_SAMPLES: f32 = 64.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Buffering,
    Playing,
}

pub struct DriftResampler {
    in_rate: u32,
    out_rate: u32,
    mode: Mode,
    /// Fractional read position between s0 and s1.
    t: f64,
    s0: f32,
    s1: f32,
    smoothed_fill: f64,
    adjust: f64,
    /// Fade-in gain after (re)start to avoid clicks.
    fade: f32,
    pub underruns: u64,
    pub overfill_skips: u64,
}

impl DriftResampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        Self {
            in_rate,
            out_rate,
            mode: Mode::Buffering,
            t: 0.0,
            s0: 0.0,
            s1: 0.0,
            smoothed_fill: 0.0,
            adjust: 0.0,
            fade: 0.0,
            underruns: 0,
            overfill_skips: 0,
        }
    }

    pub fn in_rate(&self) -> u32 {
        self.in_rate
    }

    pub fn reset(&mut self) {
        let (i, o) = (self.in_rate, self.out_rate);
        let (u, s) = (self.underruns, self.overfill_skips);
        *self = Self::new(i, o);
        self.underruns = u;
        self.overfill_skips = s;
    }

    /// Current drift correction in parts per million (positive = consuming faster).
    pub fn adjust_ppm(&self) -> f64 {
        self.adjust * 1e6
    }

    #[cfg(test)]
    pub fn is_playing(&self) -> bool {
        self.mode == Mode::Playing
    }

    /// Fill `out` (mono, at out_rate) from `src` (mono, at in_rate).
    /// `target` is the desired buffer fill in input samples.
    pub fn process<S: Source>(&mut self, src: &mut S, out: &mut [f32], target: usize) {
        let target = target.max(1);
        let fill = src.len();

        // Gross overfill: jump back to target (one audible skip beats
        // ever-growing latency).
        let hard_limit = target * 3 + self.in_rate as usize / 50; // 3x target + 20 ms
        if fill > hard_limit {
            src.skip(fill - target);
            self.smoothed_fill = target as f64;
            self.overfill_skips += 1;
        }

        if self.mode == Mode::Buffering {
            if src.len() >= target {
                // Start (or resume) at exactly the target latency: a burst
                // that arrived while we were silent would otherwise only drain
                // slowly through the ±0.5 % drift correction.
                let excess = src.len() - target;
                if excess > 0 {
                    src.skip(excess);
                }
                self.mode = Mode::Playing;
                self.smoothed_fill = src.len() as f64;
                self.t = 0.0;
                self.s0 = src.pop().unwrap_or(0.0);
                self.s1 = src.pop().unwrap_or(self.s0);
                self.fade = 0.0;
            } else {
                out.fill(0.0);
                return;
            }
        }

        // Drift controller (per callback).
        let dt = out.len() as f64 / self.out_rate as f64;
        let alpha = (dt / SMOOTH_SECS).min(1.0);
        self.smoothed_fill += alpha * (src.len() as f64 - self.smoothed_fill);
        let err = (self.smoothed_fill - target as f64) / target as f64;
        self.adjust = (KP * err).clamp(-MAX_ADJUST, MAX_ADJUST);
        let step = self.in_rate as f64 / self.out_rate as f64 * (1.0 + self.adjust);

        for (i, o) in out.iter_mut().enumerate() {
            while self.t >= 1.0 {
                match src.pop() {
                    Some(s) => {
                        self.s0 = self.s1;
                        self.s1 = s;
                        self.t -= 1.0;
                    }
                    None => {
                        // Underrun: fade out the remainder, re-buffer.
                        self.underruns += 1;
                        self.mode = Mode::Buffering;
                        let mut g = 1.0f32;
                        for o in out[i..].iter_mut() {
                            g = (g - 1.0 / FADE_SAMPLES).max(0.0);
                            *o = self.s1 * g;
                        }
                        return;
                    }
                }
            }
            let v = self.s0 + (self.s1 - self.s0) * self.t as f32;
            if self.fade < 1.0 {
                self.fade = (self.fade + 1.0 / FADE_SAMPLES).min(1.0);
            }
            *o = v * self.fade;
            self.t += step;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct Q(VecDeque<f32>);
    impl Source for Q {
        fn pop(&mut self) -> Option<f32> {
            self.0.pop_front()
        }
        fn len(&self) -> usize {
            self.0.len()
        }
        fn skip(&mut self, n: usize) -> usize {
            let n = n.min(self.0.len());
            self.0.drain(..n);
            n
        }
    }

    #[test]
    fn buffers_until_target_then_plays() {
        let mut r = DriftResampler::new(48000, 48000);
        let mut q = Q(VecDeque::from(vec![0.5; 100]));
        let mut out = vec![1.0; 10];
        r.process(&mut q, &mut out, 200);
        assert!(out.iter().all(|&v| v == 0.0));
        assert!(!r.is_playing());
        q.0.extend(std::iter::repeat_n(0.5, 200));
        r.process(&mut q, &mut out, 200);
        assert!(r.is_playing());
        assert!((out[9] - 0.5 * 10.0 / FADE_SAMPLES).abs() < 1e-3); // fading in
    }

    #[test]
    fn target_grows_only_for_bursty_input() {
        assert_eq!(effective_target_ms(30.0, 12.0), 30.0);
        assert_eq!(effective_target_ms(30.0, 40.0), 30.0);
        assert_eq!(effective_target_ms(30.0, 200.0), 260.0);
        assert_eq!(effective_target_ms(300.0, 200.0), 300.0);
        assert_eq!(effective_target_ms(30.0, 2000.0), 400.0);
    }

    /// Phone delivers 200 ms bursts: with the adaptive target there must be
    /// no underruns or skips once settled.
    #[test]
    fn bursty_input_is_absorbed_with_adaptive_target() {
        let mut r = DriftResampler::new(48000, 48000);
        let mut q = Q(VecDeque::new());
        let target = (effective_target_ms(30.0, 200.0) / 1000.0 * 48000.0) as usize;
        let mut out = vec![0.0; 480];
        for block in 0..3000 {
            if block % 20 == 0 {
                q.0.extend(std::iter::repeat_n(0.1, 9600)); // 200 ms burst
            }
            r.process(&mut q, &mut out, target);
        }
        assert_eq!(r.underruns, 0, "underruns");
        assert_eq!(r.overfill_skips, 0, "skips");
    }

    #[test]
    fn starts_at_target_latency_after_burst() {
        let mut r = DriftResampler::new(48000, 48000);
        let mut q = Q(VecDeque::from(vec![0.5; 3000]));
        let mut out = vec![0.0; 480];
        r.process(&mut q, &mut out, 1440);
        // 1440 target - 2 primed samples - ~480 consumed
        assert!((950..=1000).contains(&q.len()), "fill {}", q.len());
        assert_eq!(r.overfill_skips, 0);
    }

    #[test]
    fn underrun_goes_back_to_buffering() {
        let mut r = DriftResampler::new(48000, 48000);
        let mut q = Q(VecDeque::from(vec![0.25; 50]));
        let mut out = vec![0.0; 100];
        r.process(&mut q, &mut out, 50);
        assert_eq!(r.underruns, 1);
        assert!(!r.is_playing());
    }

    #[test]
    fn overfill_is_trimmed() {
        let mut r = DriftResampler::new(48000, 48000);
        let mut q = Q(VecDeque::from(vec![0.0; 48000]));
        let mut out = vec![0.0; 480];
        r.process(&mut q, &mut out, 1200);
        assert_eq!(r.overfill_skips, 1);
        assert!(q.len() < 1200);
    }

    /// Simulate a phone clock 300 ppm fast for 60 s: the buffer must stay
    /// bounded near target without any overfill skips or underruns.
    #[test]
    fn absorbs_clock_drift() {
        let in_rate = 48000.0 * (1.0 + 300e-6);
        let mut r = DriftResampler::new(48000, 48000);
        let mut q = Q(VecDeque::new());
        let target = 1440; // 30 ms
        let mut out = vec![0.0; 480];
        let mut produced = 0.0f64;
        let mut max_fill = 0;
        for block in 0..6000 {
            // producer: 10 ms worth at the fast rate
            let due = ((block + 1) as f64 * in_rate / 100.0) as usize;
            while (produced as usize) < due + target {
                q.0.push_back(0.1);
                produced += 1.0;
            }
            r.process(&mut q, &mut out, target);
            if block > 1000 {
                max_fill = max_fill.max(q.len());
            }
        }
        assert_eq!(r.underruns, 0);
        assert_eq!(r.overfill_skips, 0);
        assert!(max_fill < target * 2, "max fill {max_fill}");
        assert!(r.adjust_ppm() > 100.0, "adjust {}", r.adjust_ppm());
    }

    #[test]
    fn resamples_44k_to_48k() {
        let mut r = DriftResampler::new(44100, 48000);
        let mut q = Q((0..44100).map(|i| i as f32).collect());
        let mut out = vec![0.0; 4800];
        r.process(&mut q, &mut out, 44100);
        // after 4800 output samples ~4410 input samples consumed (fill is at
        // target, so the drift correction is ~0)
        let consumed = 44100 - q.len();
        assert!((4380..4460).contains(&consumed), "consumed {consumed}");
    }
}
