//! Wi-Fi latency measurement.
//!
//! - `ClockSync`: phone <-> PC clock offset from ping/pong (NTP style: the
//!   reply with the smallest round trip gives the tightest offset), plus the
//!   phone's capture anchor (a sample index and the phone time it was read
//!   from the microphone).
//! - `Histogram`: 1 ms buckets for whole-session percentiles (packet gaps,
//!   one-way delay) that the 30-minute acceptance test reports.
//! - `Window`: the same values over the last few seconds for the UI.
//!
//! All times are microseconds on the session clock (`Instant` since the
//! session started); phone times are converted with the offset.

use std::collections::VecDeque;

/// Pongs kept for the offset estimate (one per second).
const OFFSET_SAMPLES: usize = 16;

#[derive(Default)]
pub struct ClockSync {
    /// (round trip us, phone clock - PC clock us)
    samples: VecDeque<(u64, i64)>,
    /// (sample index, PC time when it was captured, us)
    anchor: Option<(u32, i64)>,
    rate: f64,
}

impl ClockSync {
    pub fn new(rate: u32) -> Self {
        Self { rate: rate as f64, ..Default::default() }
    }

    /// A pong arrived at `t_recv` for the ping sent at `t_send` (PC session
    /// clock). `t_ph` is the phone clock when it replied; `cap` is the
    /// phone's capture anchor (sample index, phone time of capture).
    pub fn on_pong(&mut self, t_send: u64, t_recv: u64, t_ph: Option<u64>, cap: Option<(u32, u64)>) {
        let Some(t_ph) = t_ph else { return };
        let rtt = t_recv.saturating_sub(t_send);
        let offset = t_ph as i64 - ((t_send + t_recv) / 2) as i64;
        self.samples.push_back((rtt, offset));
        while self.samples.len() > OFFSET_SAMPLES {
            self.samples.pop_front();
        }
        if let (Some((s, t)), Some(off)) = (cap, self.offset_us()) {
            self.anchor = Some((s, t as i64 - off));
        }
    }

    /// Phone clock minus PC clock, from the lowest-RTT pong kept.
    pub fn offset_us(&self) -> Option<i64> {
        self.samples.iter().min_by_key(|&&(rtt, _)| rtt).map(|&(_, off)| off)
    }

    /// PC session time (us) when the sample `sample_index` was captured.
    pub fn capture_time_us(&self, sample_index: u32) -> Option<i64> {
        let (s, t) = self.anchor?;
        let ds = sample_index.wrapping_sub(s) as i32 as f64;
        Some(t + (ds * 1e6 / self.rate) as i64)
    }
}

/// Histogram with 1 ms buckets up to `MAX_MS`; larger values land in the
/// last bucket (the exact maximum is kept separately).
pub struct Histogram {
    buckets: Vec<u64>,
    count: u64,
    max_ms: f32,
}

impl Histogram {
    const MAX_MS: usize = 2000;

    pub fn new() -> Self {
        Self { buckets: vec![0; Self::MAX_MS + 1], count: 0, max_ms: 0.0 }
    }

    pub fn add(&mut self, ms: f32) {
        let ms = ms.max(0.0);
        self.buckets[(ms as usize).min(Self::MAX_MS)] += 1;
        self.count += 1;
        self.max_ms = self.max_ms.max(ms);
    }

    pub fn count(&self) -> u64 {
        self.count
    }

    pub fn max_ms(&self) -> f32 {
        self.max_ms
    }

    /// Upper edge of the bucket holding percentile `q` (0..=1), in ms.
    pub fn percentile_ms(&self, q: f64) -> f32 {
        if self.count == 0 {
            return 0.0;
        }
        let rank = ((self.count as f64 * q).ceil() as u64).clamp(1, self.count);
        let mut seen = 0;
        for (ms, &n) in self.buckets.iter().enumerate() {
            seen += n;
            if seen >= rank {
                return ((ms + 1) as f32).min(self.max_ms.max(ms as f32));
            }
        }
        self.max_ms
    }

    /// Number of values above `ms`.
    pub fn count_above(&self, ms: f32) -> u64 {
        let from = (ms as usize + 1).min(self.buckets.len());
        self.buckets[from..].iter().sum()
    }
}

/// Values from the last `secs` seconds (for the UI).
pub struct Window {
    secs: f64,
    values: VecDeque<(f64, f32)>,
}

impl Window {
    pub fn new(secs: f64) -> Self {
        Self { secs, values: VecDeque::new() }
    }

    pub fn add(&mut self, t: f64, v: f32) {
        self.values.push_back((t, v));
        while self.values.front().is_some_and(|&(t0, _)| t - t0 > self.secs) {
            self.values.pop_front();
        }
    }

    pub fn max(&self) -> f32 {
        self.values.iter().map(|&(_, v)| v).fold(0.0, f32::max)
    }

    pub fn median(&self) -> Option<f32> {
        if self.values.is_empty() {
            return None;
        }
        let mut v: Vec<f32> = self.values.iter().map(|&(_, v)| v).collect();
        let k = v.len() / 2;
        let (_, m, _) = v.select_nth_unstable_by(k, |a, b| a.total_cmp(b));
        Some(*m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offset_uses_lowest_rtt_pong() {
        // Phone clock = PC clock + 5 s. Symmetric 2 ms path, then a pong
        // delayed 40 ms on the way back (offset estimate off by 20 ms).
        let mut c = ClockSync::new(48_000);
        c.on_pong(1_000_000, 1_002_000, Some(6_001_000), None);
        c.on_pong(2_000_000, 2_042_000, Some(7_001_000), None);
        assert_eq!(c.offset_us(), Some(5_000_000));
    }

    #[test]
    fn capture_time_from_anchor() {
        let mut c = ClockSync::new(48_000);
        // Offset 5 s; sample 96_000 was captured at phone time 6.0 s = PC 1.0 s.
        c.on_pong(1_500_000, 1_502_000, Some(6_501_000), Some((96_000, 6_000_000)));
        assert_eq!(c.capture_time_us(96_000), Some(1_000_000));
        assert_eq!(c.capture_time_us(96_480), Some(1_010_000));
        assert_eq!(c.capture_time_us(95_520), Some(990_000));
        // Across the u32 wrap.
        let mut w = ClockSync::new(48_000);
        w.on_pong(0, 0, Some(0), Some((u32::MAX - 239, 0)));
        assert_eq!(w.capture_time_us(240), Some(10_000));
    }

    #[test]
    fn old_phone_without_clock_is_ignored() {
        let mut c = ClockSync::new(48_000);
        c.on_pong(0, 1000, None, None);
        assert_eq!(c.offset_us(), None);
        assert_eq!(c.capture_time_us(0), None);
    }

    #[test]
    fn histogram_percentiles() {
        let mut h = Histogram::new();
        for _ in 0..990 {
            h.add(10.2);
        }
        for _ in 0..10 {
            h.add(55.0);
        }
        assert_eq!(h.count(), 1000);
        assert_eq!(h.percentile_ms(0.5), 11.0);
        assert_eq!(h.percentile_ms(0.99), 11.0);
        assert_eq!(h.percentile_ms(0.995), 55.0);
        assert_eq!(h.max_ms(), 55.0);
        assert_eq!(h.count_above(40.0), 10);
        h.add(5000.0);
        assert_eq!(h.max_ms(), 5000.0);
        assert_eq!(h.percentile_ms(1.0), 2001.0);
    }

    #[test]
    fn window_drops_old_values() {
        let mut w = Window::new(5.0);
        w.add(0.0, 100.0);
        w.add(1.0, 10.0);
        w.add(2.0, 20.0);
        assert_eq!(w.max(), 100.0);
        w.add(6.0, 30.0);
        assert_eq!(w.max(), 30.0);
        assert_eq!(w.median(), Some(20.0));
    }
}
