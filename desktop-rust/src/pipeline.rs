//! Processing stage shared by every transport: gain, mute, optional noise
//! gate and limiter, level metering, then the ring buffer that feeds the
//! audio output.

use std::sync::atomic::Ordering;

use ringbuf::traits::{Observer, Producer};
use ringbuf::HeapProd;

use crate::dsp::{Gate, Limiter};
use crate::state::Shared;

pub struct Pipeline {
    rate: u32,
    // Optional processors: allocated only while switched on.
    gate: Option<Gate>,
    limiter: Option<Limiter>,
    out: Vec<f32>,
}

impl Pipeline {
    pub fn new(rate: u32) -> Self {
        Self { rate, gate: None, limiter: None, out: Vec::with_capacity(4096) }
    }

    /// Process mono samples in -1.0..1.0 and append them to the ring.
    pub fn push(&mut self, input: &[f32], shared: &Shared, prod: &mut HeapProd<f32>) {
        let gain = shared.gain.get();
        let muted = shared.muted.load(Ordering::Relaxed);

        let gate_threshold = shared.gate_threshold.get();
        if shared.gate_enabled.load(Ordering::Relaxed) {
            self.gate.get_or_insert_with(|| Gate::new(self.rate));
        } else {
            self.gate = None;
        }
        let boost = shared.limiter_boost.get();
        let ceiling_db = shared.limiter_ceiling_db.get();
        let release_ms = shared.limiter_release_ms.get();
        if shared.limiter_enabled.load(Ordering::Relaxed) {
            let rate = self.rate;
            self.limiter
                .get_or_insert_with(|| Limiter::new(rate, ceiling_db, release_ms))
                .set_params(ceiling_db, release_ms);
        } else {
            self.limiter = None;
        }

        let mut in_peak = 0f32;
        let mut out_peak = 0f32;
        self.out.clear();
        for &x in input {
            let mut v = x * gain;
            in_peak = in_peak.max(v.abs());
            if let Some(g) = self.gate.as_mut() {
                v = g.process(v, gate_threshold);
            }
            if let Some(l) = self.limiter.as_mut() {
                v = l.process(v * boost);
            }
            let v = v.clamp(-1.0, 1.0);
            out_peak = out_peak.max(v.abs());
            self.out.push(if muted { 0.0 } else { v });
        }
        shared.level_peak.fetch_max(in_peak.min(1.0));
        shared.out_peak.fetch_max(out_peak);
        match self.limiter.as_mut() {
            Some(l) => shared.limiter_reduction_db.fetch_max(l.take_reduction_db().max(0.0)),
            None => shared.limiter_reduction_db.set(0.0),
        }
        shared
            .gate_open
            .store(self.gate.as_ref().is_some_and(Gate::is_open), Ordering::Relaxed);

        let free = prod.vacant_len();
        let take = self.out.len().min(free);
        prod.push_slice(&self.out[..take]);
        if take < self.out.len() {
            shared
                .overflow_drops
                .fetch_add((self.out.len() - take) as u64, Ordering::Relaxed);
        }
    }
}
