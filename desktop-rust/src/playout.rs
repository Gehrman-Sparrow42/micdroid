//! Packet playout for UDP streams: puts packets back in order, recovers lost
//! frames from redundant copies, conceals what cannot be recovered, and
//! measures delay jitter for the adaptive buffer target.
//!
//! The output is a continuous sample stream that goes through the normal
//! pipeline into the ring buffer; the ring + drift resampler then provide the
//! actual jitter buffering and clock-drift correction, exactly as for USB.
//!
//! Concealment is pull-driven: the session calls `starve` only right before
//! an output callback that would otherwise underrun. A late or missing
//! packet is therefore waited for exactly as long as the buffer allows.
//!
//! - If a later packet has already arrived, the missing one is lost: conceal
//!   it and move on (latency unchanged).
//! - If nothing newer has arrived, the network is stalling: insert
//!   concealment but keep waiting for the packet ("expand"). When the held
//!   packets arrive they are played, so the buffer grows by the stall. This
//!   is how the buffer actually reaches a larger target after jitter rises
//!   (the drift correction alone would need tens of seconds), and it avoids
//!   the underrun + re-buffer + skip cycle a stall would otherwise cause.
//!   If the packet turns out to be lost, the inserted concealment already
//!   covered its slot.

use std::collections::{BTreeMap, VecDeque};
use std::time::Instant;

/// A packet that is this far ahead of the expected one means the sender
/// restarted or we lost a lot; start over from it.
const MAX_AHEAD: i32 = 100; // 1 s of 10 ms packets
/// Concealment fades the repeated frame by this factor per frame.
const PLC_DECAY: f32 = 0.5;
/// After this many consecutive concealed frames output silence.
const PLC_MAX_REPEATS: u32 = 4;
/// Fade-in after concealment, in samples (2 ms at 48 kHz).
const RESUME_FADE: usize = 96;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub received: u64,
    /// Frames that were missing and replaced by concealment.
    pub concealed: u64,
    /// Lost frames restored from the redundant copy in the next packet.
    pub recovered: u64,
    /// Packets that arrived after their frame was already played/concealed.
    pub late: u64,
    pub duplicates: u64,
    pub resyncs: u64,
    /// Concealment frames inserted while waiting out a stall (they grow the
    /// buffer instead of replacing a lost frame).
    pub expanded: u64,
}

pub struct Playout {
    next_seq: Option<u32>,
    pending: BTreeMap<u32, Vec<f32>>,
    spare: BTreeMap<u32, Vec<f32>>,
    last_frame: Vec<f32>,
    concealed_run: u32,
    /// Concealment frames inserted while waiting for `next_seq` (stall).
    expanded: u32,
    pub stats: Stats,
    pub jitter: JitterEstimator,
}

/// Signed distance from `b` to `a` on the wrapping u32 sequence space.
fn seq_diff(a: u32, b: u32) -> i32 {
    a.wrapping_sub(b) as i32
}

impl Playout {
    pub fn new(rate: u32) -> Self {
        Self {
            next_seq: None,
            pending: BTreeMap::new(),
            spare: BTreeMap::new(),
            last_frame: Vec::new(),
            concealed_run: 0,
            expanded: 0,
            stats: Stats::default(),
            jitter: JitterEstimator::new(rate),
        }
    }

    /// Add a received packet. `redundant` is the previous frame (`seq - 1`).
    pub fn insert(
        &mut self,
        seq: u32,
        sample_index: u32,
        primary: Vec<f32>,
        redundant: Option<Vec<f32>>,
        arrival: Instant,
    ) {
        self.stats.received += 1;
        self.jitter.on_packet(sample_index, arrival);
        let next = *self.next_seq.get_or_insert(seq);
        let d = seq_diff(seq, next);
        if d < 0 {
            self.stats.late += 1;
            return;
        }
        if d > MAX_AHEAD {
            self.stats.resyncs += 1;
            self.pending.clear();
            self.spare.clear();
            self.expanded = 0;
            self.next_seq = Some(seq);
        }
        match self.pending.entry(seq) {
            std::collections::btree_map::Entry::Occupied(_) => self.stats.duplicates += 1,
            std::collections::btree_map::Entry::Vacant(v) => {
                v.insert(primary);
            }
        }
        if let Some(r) = redundant {
            let rseq = seq.wrapping_sub(1);
            let next = self.next_seq.unwrap_or(seq);
            if seq_diff(rseq, next) >= 0 && !self.pending.contains_key(&rseq) {
                self.spare.entry(rseq).or_insert(r);
            }
        }
    }

    /// Append every frame that is ready (in order, or restored from a
    /// redundant copy) to `out`. Stops at the first missing frame.
    pub fn poll(&mut self, out: &mut Vec<f32>) {
        while let Some(next) = self.next_seq {
            if let Some(frame) = self.pending.remove(&next) {
                self.emit(frame, out);
            } else if let Some(frame) = self.spare.remove(&next) {
                self.stats.recovered += 1;
                self.emit(frame, out);
            } else if self.expanded > 0 && self.has_later(next) {
                // The frame we were stretching for is lost after all; the
                // concealment already played covers its slot.
                self.expanded -= 1;
            } else {
                break;
            }
            self.next_seq = Some(next.wrapping_add(1));
        }
        if let Some(next) = self.next_seq {
            // Drop redundant copies for frames that are already behind us.
            self.spare.retain(|&s, _| seq_diff(s, next) >= 0);
        }
    }

    /// True while the next frame is missing (lost, late, or not sent yet).
    pub fn waiting(&self) -> bool {
        self.next_seq.is_some()
    }

    /// The output is about to run dry and the next frame is not here: add
    /// 10 ms of concealment. Skips the frame if it is known lost, otherwise
    /// keeps waiting for it (see the module docs).
    pub fn starve(&mut self, out: &mut Vec<f32>) {
        let Some(next) = self.next_seq else { return };
        self.conceal_frame(out);
        if self.has_later(next) {
            self.next_seq = Some(next.wrapping_add(1));
        } else {
            self.expanded += 1;
            self.stats.expanded += 1;
        }
        self.poll(out);
    }

    fn has_later(&self, next: u32) -> bool {
        self.pending.keys().any(|&s| seq_diff(s, next) > 0)
    }

    fn emit(&mut self, mut frame: Vec<f32>, out: &mut Vec<f32>) {
        if self.concealed_run > 0 {
            for (i, s) in frame.iter_mut().take(RESUME_FADE).enumerate() {
                *s *= i as f32 / RESUME_FADE as f32;
            }
        }
        out.extend_from_slice(&frame);
        self.last_frame = frame;
        self.concealed_run = 0;
        self.expanded = 0;
    }

    /// Repeat the last frame with a decaying gain; silence after a few frames.
    fn conceal_frame(&mut self, out: &mut Vec<f32>) {
        self.stats.concealed += 1;
        self.concealed_run += 1;
        let len = if self.last_frame.is_empty() { 480 } else { self.last_frame.len() };
        if self.concealed_run > PLC_MAX_REPEATS || self.last_frame.is_empty() {
            out.extend(std::iter::repeat_n(0.0, len));
            return;
        }
        let g0 = PLC_DECAY.powi(self.concealed_run as i32 - 1);
        let g1 = g0 * PLC_DECAY;
        let n = len as f32;
        out.extend(
            self.last_frame
                .iter()
                .enumerate()
                .map(|(i, &s)| s * (g0 + (g1 - g0) * i as f32 / n)),
        );
    }
}

/// Packet delay variation: how much later than the earliest packet in the
/// window each packet arrived, relative to when it was captured. The 95th
/// percentile is what the jitter buffer has to cover.
///
/// Stalls (the network holds packets for ~100 ms, then releases them at
/// once) are tracked as events. An isolated stall is left to the playout's
/// stretching and kept out of the percentile: covering it would raise the
/// target for the whole window plus the decay. When stalls come often
/// (`FREQUENT_STALLS` within `STALL_MEMORY_SECS`) and are still going on
/// (one within `STALL_ONGOING_SECS`) they are included, so the buffer grows
/// to absorb them. A cluster that ended (on the test phone: a ~2.6 s Wi-Fi
/// location scan every ~2 minutes) stops counting a few seconds later
/// instead of holding the target up for the whole window.
pub struct JitterEstimator {
    rate: f64,
    base: Option<Instant>,
    last_index: u32,
    index: i64,
    /// (arrival time s, transit s, part of a stall) for the last WINDOW seconds.
    samples: VecDeque<(f64, f64, bool)>,
    /// Arrival times (s) of stall starts within STALL_MEMORY_SECS.
    stalls: VecDeque<f64>,
    /// Transit (s) above which a packet counts as stalled; set from the
    /// window once a second by `percentile_ms`.
    stall_above: Option<f64>,
    in_stall: bool,
    /// Arrival time (s) of the last stalled packet.
    last_stalled: Option<f64>,
}

impl JitterEstimator {
    const WINDOW_SECS: f64 = 10.0;
    const STALL_MEMORY_SECS: f64 = 60.0;
    /// A packet is stalled when it is this much later than the p95 delay.
    const STALL_MARGIN_S: f64 = 0.020;
    pub const FREQUENT_STALLS: usize = 3;
    const STALL_ONGOING_SECS: f64 = 3.0;

    pub fn new(rate: u32) -> Self {
        Self {
            rate: rate as f64,
            base: None,
            last_index: 0,
            index: 0,
            samples: VecDeque::new(),
            stalls: VecDeque::new(),
            stall_above: None,
            in_stall: false,
            last_stalled: None,
        }
    }

    pub fn on_packet(&mut self, sample_index: u32, arrival: Instant) {
        let base = *self.base.get_or_insert(arrival);
        if self.samples.is_empty() {
            self.index = sample_index as i64;
        } else {
            self.index += sample_index.wrapping_sub(self.last_index) as i32 as i64;
        }
        self.last_index = sample_index;
        let t = arrival.duration_since(base).as_secs_f64();
        let transit = t - self.index as f64 / self.rate;
        let stalled = self.stall_above.is_some_and(|above| transit > above);
        if stalled && !self.in_stall {
            self.stalls.push_back(t);
        }
        if stalled {
            self.last_stalled = Some(t);
        }
        self.in_stall = stalled;
        self.samples.push_back((t, transit, stalled));
        while self.samples.front().is_some_and(|&(t0, _, _)| t - t0 > Self::WINDOW_SECS) {
            self.samples.pop_front();
        }
        while self.stalls.front().is_some_and(|&t0| t - t0 > Self::STALL_MEMORY_SECS) {
            self.stalls.pop_front();
        }
    }

    /// Stall events in the last minute.
    pub fn recent_stalls(&self) -> usize {
        self.stalls.len()
    }

    /// Whether a packet was stalled within the last `STALL_ONGOING_SECS`.
    pub fn stall_ongoing(&self) -> bool {
        let now = self.samples.back().map_or(0.0, |&(t, _, _)| t);
        self.last_stalled.is_some_and(|t| now - t < Self::STALL_ONGOING_SECS)
    }

    /// Percentile `q` (0..=1) of the delay variation in ms (0 with too few
    /// samples). `q = 1.0` is the largest delay in the window. Stalled
    /// packets count only if `with_stalls`, or stalls are frequent and still
    /// going on.
    /// Also refreshes the stall threshold (call about once a second).
    pub fn percentile_ms(&mut self, q: f64, with_stalls: bool) -> f32 {
        if self.samples.len() < 20 {
            return 0.0;
        }
        let min = self.samples.iter().map(|&(_, d, _)| d).fold(f64::INFINITY, f64::min);
        let mut all: Vec<f64> = self.samples.iter().map(|&(_, d, _)| d - min).collect();
        let mut calm: Vec<f64> =
            self.samples.iter().filter(|&&(_, _, stalled)| !stalled).map(|&(_, d, _)| d - min).collect();
        // The stall threshold comes from the calm packets only, so it does
        // not climb while a long cluster fills the window.
        let base = if calm.is_empty() { nth(&mut all, 0.95) } else { nth(&mut calm, 0.95) };
        self.stall_above = Some(min + base + Self::STALL_MARGIN_S);
        let ongoing = self.stall_ongoing();
        if calm.is_empty() || with_stalls || (ongoing && self.stalls.len() >= Self::FREQUENT_STALLS) {
            return (nth(&mut all, q) * 1000.0) as f32;
        }
        (nth(&mut calm, q) * 1000.0) as f32
    }
}

/// Value at quantile `q` of `v` (reorders `v`; `v` must not be empty).
fn nth(v: &mut [f64], q: f64) -> f64 {
    let k = ((v.len() as f64 * q) as usize).min(v.len() - 1);
    let (_, p, _) = v.select_nth_unstable_by(k, |a, b| a.total_cmp(b));
    *p
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const N: usize = 480;

    fn frame(seq: u32) -> Vec<f32> {
        vec![seq as f32 / 1000.0; N]
    }

    struct Sim {
        p: Playout,
        t0: Instant,
        out: Vec<f32>,
    }

    impl Sim {
        fn new() -> Self {
            Self { p: Playout::new(48000), t0: Instant::now(), out: Vec::new() }
        }
        fn send(&mut self, seq: u32, ms: u64, redundant: bool) {
            let r = (redundant && seq > 0).then(|| frame(seq - 1));
            let at = self.t0 + Duration::from_millis(ms);
            self.p.insert(seq, seq * N as u32, frame(seq), r, at);
            self.p.poll(&mut self.out);
        }
        /// Value of each output frame (middle sample).
        fn frames(&self) -> Vec<f32> {
            self.out.chunks(N).map(|c| c[N / 2]).collect()
        }
    }

    #[test]
    fn in_order_stream_passes_through() {
        let mut s = Sim::new();
        for i in 0..50 {
            s.send(i, i as u64 * 10, false);
        }
        assert_eq!(s.out.len(), 50 * N);
        assert_eq!(s.p.stats.concealed, 0);
        assert_eq!(s.frames()[49], 0.049);
    }

    #[test]
    fn reordered_packets_are_put_back_in_order() {
        let mut s = Sim::new();
        for (seq, ms) in [(0, 0), (2, 20), (1, 25), (3, 30)] {
            s.send(seq, ms, false);
        }
        assert_eq!(s.frames(), vec![0.0, 0.001, 0.002, 0.003]);
        assert_eq!(s.p.stats.concealed, 0);
    }

    #[test]
    fn lost_frame_is_concealed_and_skipped() {
        let mut s = Sim::new();
        s.send(0, 0, false);
        s.send(2, 20, false);
        assert_eq!(s.out.len(), N, "holds 2 until 1 arrives or the output needs it");
        s.p.starve(&mut s.out);
        assert_eq!(s.out.len(), 3 * N, "concealed 1, then released 2");
        assert_eq!(s.p.stats.concealed, 1);
        assert_eq!(s.p.stats.expanded, 0);
        // The late packet is counted and dropped.
        s.send(1, 45, false);
        assert_eq!(s.p.stats.late, 1);
        assert_eq!(s.out.len(), 3 * N);
    }

    #[test]
    fn loss_noticed_after_expanding_does_not_add_latency() {
        let mut s = Sim::new();
        s.send(0, 0, false);
        s.p.starve(&mut s.out); // 1 is missing and nothing newer yet: expand
        assert_eq!(s.p.stats.expanded, 1);
        s.send(2, 20, false); // now 1 is known lost; its slot was already covered
        assert_eq!(s.out.len(), 3 * N);
        assert_eq!(s.frames()[2], 0.002);
        assert_eq!(s.p.stats.concealed, 1);
    }

    #[test]
    fn redundancy_recovers_single_losses_without_waiting() {
        let mut s = Sim::new();
        s.send(0, 0, true);
        s.send(2, 20, true); // carries a copy of 1
        assert_eq!(s.frames(), vec![0.0, 0.001, 0.002]);
        assert_eq!(s.p.stats.recovered, 1);
        assert_eq!(s.p.stats.concealed, 0);
    }

    #[test]
    fn stall_is_bridged_and_held_packets_still_play() {
        let mut s = Sim::new();
        s.send(0, 0, false);
        s.send(1, 10, false);
        // Network stall: nothing arrives, the output runs dry 8 times.
        for _ in 0..8 {
            s.p.starve(&mut s.out);
        }
        assert_eq!(s.p.stats.concealed, 8);
        assert_eq!(s.p.stats.expanded, 8);
        // The held packets arrive in a burst and are played (buffer grew).
        for seq in 2..=10 {
            s.send(seq, 100, false);
        }
        assert_eq!(s.p.stats.late, 0);
        let f = s.frames();
        assert_eq!(f.len(), 2 + 8 + 9);
        assert!(f[2] > 0.0 && f[2] < 0.001, "first concealed frame is a faded copy");
        assert_eq!(f[9], 0.0, "silence after {PLC_MAX_REPEATS} repeats");
        // Resumed audio fades in, then plays at full level.
        assert_eq!(s.out[10 * N], 0.0);
        assert_eq!(s.out[11 * N - 1], 0.002);
        assert_eq!(*f.last().unwrap(), 0.010);
    }

    #[test]
    fn large_jump_resyncs() {
        let mut s = Sim::new();
        s.send(0, 0, false);
        s.send(5000, 10, false);
        assert_eq!(s.p.stats.resyncs, 1);
        assert_eq!(s.p.stats.concealed, 0);
        assert_eq!(s.out.len(), 2 * N);
    }

    #[test]
    fn sequence_numbers_wrap() {
        let mut s = Sim::new();
        let start = u32::MAX - 2;
        for i in 0..6u32 {
            let seq = start.wrapping_add(i);
            s.p.insert(seq, 0, frame(i), None, s.t0);
            s.p.poll(&mut s.out);
        }
        assert_eq!(s.out.len(), 6 * N);
        assert_eq!(s.p.stats.concealed, 0);
    }

    #[test]
    fn jitter_estimate() {
        let t0 = Instant::now();
        let mut steady = JitterEstimator::new(48000);
        let mut bumpy = JitterEstimator::new(48000);
        let mut spiky = JitterEstimator::new(48000);
        for i in 0..500u32 {
            let t = t0 + Duration::from_millis(i as u64 * 10 + 3);
            steady.on_packet(i * 480, t);
            // every 4th packet 30 ms late
            let extra = if i % 4 == 0 { 30 } else { 0 };
            bumpy.on_packet(i * 480, t + Duration::from_millis(extra));
            // one 150 ms stall: 15 packets held and released together
            let held = if (200..215).contains(&i) { (215 - i) as u64 * 10 } else { 0 };
            spiky.on_packet(i * 480, t + Duration::from_millis(held));
            if i % 100 == 99 {
                steady.percentile_ms(0.99, false);
                bumpy.percentile_ms(0.99, false);
                spiky.percentile_ms(0.99, false);
            }
        }
        assert!(steady.percentile_ms(0.95, false) < 1.0);
        let b = bumpy.percentile_ms(0.95, false);
        assert!((29.0..31.0).contains(&b), "bumpy {b}");
        // Regular lateness is jitter, not a stall: p99 still covers it.
        assert!(bumpy.percentile_ms(0.99, false) > 29.0);
        assert_eq!(bumpy.recent_stalls(), 0);
        // One stall: kept out of the target, but counted and in the maximum.
        assert_eq!(spiky.recent_stalls(), 1);
        assert!(spiky.percentile_ms(0.99, false) < 1.0);
        assert!(spiky.percentile_ms(1.0, true) > 140.0);
    }

    #[test]
    fn frequent_stalls_raise_the_estimate() {
        let t0 = Instant::now();
        let mut j = JitterEstimator::new(48000);
        // A 100 ms stall once a second (as seen on 2.4 GHz).
        for i in 0..1000u32 {
            let t = t0 + Duration::from_millis(i as u64 * 10 + 3);
            let k = i % 100;
            let held = if (50..60).contains(&k) { (60 - k) as u64 * 10 } else { 0 };
            j.on_packet(i * 480, t + Duration::from_millis(held));
            if i % 100 == 99 {
                j.percentile_ms(0.99, false);
            }
        }
        assert!(j.recent_stalls() >= JitterEstimator::FREQUENT_STALLS);
        let p = j.percentile_ms(0.99, false);
        assert!(p > 80.0, "p99 {p}");
    }

    #[test]
    fn a_finished_stall_cluster_stops_counting() {
        let t0 = Instant::now();
        let mut j = JitterEstimator::new(48000);
        let mut during = 0.0;
        // 13 stalls of 100 ms, 200 ms apart (a Wi-Fi scan), then calm.
        for i in 0..900u32 {
            let ms = i as u64 * 10;
            let t = t0 + Duration::from_millis(ms + 3);
            let in_scan = (2000..4600).contains(&ms);
            let k = (ms % 200) / 10;
            let held = if in_scan && k < 10 { (10 - k) * 10 } else { 0 };
            j.on_packet(i * 480, t + Duration::from_millis(held));
            if i % 50 == 49 {
                let p = j.percentile_ms(0.99, false);
                if ms == 4490 {
                    during = p;
                }
            }
        }
        assert!(during > 80.0, "during the scan {during}");
        // 4.4 s after the last stall: still in the 10 s window, but no longer
        // counted. Only the short tails of the stalls (10-20 ms, under the
        // stall threshold) remain.
        let after = j.percentile_ms(0.99, false);
        assert!(after <= 25.0, "after the scan {after}");
        assert!(j.percentile_ms(1.0, true) > 90.0);
    }
}
