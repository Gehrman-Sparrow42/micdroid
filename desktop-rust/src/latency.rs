//! Latency presets and the jitter-buffer target derived from them.
//!
//! The user picks a preset (or Custom). The target actually used depends on
//! the transport: USB delivers packets with almost no jitter, so it can run
//! a smaller buffer than Wi-Fi. On top of the preset's lower bound the
//! target grows automatically with measured jitter, up to the preset's upper
//! bound.

use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};

use crate::state::Shared;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    LowLatency,
    #[default]
    Balanced,
    Stable,
    Custom,
}

impl Preset {
    pub const ALL: [Preset; 4] = [Preset::LowLatency, Preset::Balanced, Preset::Stable, Preset::Custom];

    pub fn label(self) -> &'static str {
        match self {
            Preset::LowLatency => "Low latency",
            Preset::Balanced => "Balanced",
            Preset::Stable => "Stable",
            Preset::Custom => "Custom",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Preset::LowLatency => "Smallest buffer. For USB or a clean 5 GHz network.",
            Preset::Balanced => "Grows the buffer with measured jitter. Good for most setups.",
            Preset::Stable => "Large buffer and redundant packets. For 2.4 GHz or busy networks.",
            Preset::Custom => "Your own minimum buffer and redundancy setting.",
        }
    }

    pub fn to_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(v: u8) -> Self {
        Self::ALL.get(v as usize).copied().unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Transport {
    None = 0,
    Usb = 1,
    Wifi = 2,
}

impl Transport {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Transport::Usb,
            2 => Transport::Wifi,
            _ => Transport::None,
        }
    }
}

/// Hard upper bound for any automatic raise.
pub const MAX_TARGET_MS: f32 = 400.0;

/// (minimum, maximum) jitter-buffer target in ms.
pub fn bounds(preset: Preset, transport: Transport, custom_ms: f32) -> (f32, f32) {
    match (preset, transport) {
        (Preset::Custom, _) => (custom_ms, MAX_TARGET_MS.max(custom_ms)),
        (Preset::LowLatency, Transport::Wifi) => (20.0, 80.0),
        (Preset::Balanced, Transport::Wifi) => (40.0, 150.0),
        (Preset::Stable, Transport::Wifi) => (80.0, 300.0),
        (Preset::LowLatency, _) => (15.0, MAX_TARGET_MS),
        (Preset::Balanced, _) => (30.0, MAX_TARGET_MS),
        (Preset::Stable, _) => (60.0, MAX_TARGET_MS),
    }
}

/// USB: the user's minimum, raised when audio arrives in bursts (e.g. a
/// phone OS batching capture while the screen is off) so bursts are
/// absorbed instead of causing underrun/skip cycles.
pub fn usb_target_ms(min_ms: f32, arrival_gap_ms: f32) -> f32 {
    // Normal 10 ms packets with scheduler noise stay well under 40 ms.
    if arrival_gap_ms <= 40.0 {
        return min_ms;
    }
    min_ms.max((arrival_gap_ms * 1.25 + 10.0).min(MAX_TARGET_MS))
}

/// Wi-Fi: enough to cover the 95th percentile of packet delay variation,
/// within the preset's bounds.
pub fn wifi_target_ms(min_ms: f32, max_ms: f32, jitter_p95_ms: f32) -> f32 {
    (jitter_p95_ms * 1.2 + 10.0).clamp(min_ms, max_ms)
}

/// Target for the stream that is currently connected.
pub fn current_target_ms(shared: &Shared) -> f32 {
    let preset = Preset::from_u8(shared.preset.load(Ordering::Relaxed));
    let transport = Transport::from_u8(shared.transport.load(Ordering::Relaxed));
    let (min, max) = bounds(preset, transport, shared.target_ms.get());
    match transport {
        Transport::Wifi => {
            let floor = wifi_floor_ms(shared.callback_ms.get());
            wifi_target_ms(min.max(floor), max.max(floor), shared.net_jitter_ms.get())
        }
        _ => usb_target_ms(min, shared.arrival_gap_ms.get()),
    }
}

/// Which delay percentile the Wi-Fi buffer target has to cover. Rare
/// stalls (a few packets in ten seconds) are below p95 but within p99/max.
pub fn jitter_percentile(preset: Preset) -> f64 {
    match preset {
        Preset::LowLatency => 0.95,
        Preset::Balanced | Preset::Custom => 0.99,
        Preset::Stable => 1.0,
    }
}

/// Whether an isolated stall raises the Wi-Fi target. Only Stable covers
/// every stall; the others leave a lone stall to stretching (a short
/// concealment) and grow the buffer once stalls become frequent.
pub fn cover_isolated_stalls(preset: Preset) -> bool {
    preset == Preset::Stable
}

/// Smallest Wi-Fi target: the largest output callback (VB-Cable pulls up to
/// ~22 ms at once when a callback runs late), one 10 ms packet interval and
/// a margin. Below that the buffer cannot absorb even normal packet timing.
pub fn wifi_floor_ms(callback_ms: f32) -> f32 {
    callback_ms.max(10.0) + 20.0
}

/// Whether the phone should send each frame twice (current + previous).
pub fn redundancy(preset: Preset, custom: bool) -> bool {
    match preset {
        Preset::Stable => true,
        Preset::Custom => custom,
        Preset::LowLatency | Preset::Balanced => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usb_target_grows_only_for_bursty_input() {
        assert_eq!(usb_target_ms(30.0, 12.0), 30.0);
        assert_eq!(usb_target_ms(30.0, 40.0), 30.0);
        assert_eq!(usb_target_ms(30.0, 200.0), 260.0);
        assert_eq!(usb_target_ms(300.0, 200.0), 300.0);
        assert_eq!(usb_target_ms(30.0, 2000.0), 400.0);
    }

    #[test]
    fn wifi_target_follows_jitter_within_bounds() {
        let (min, max) = bounds(Preset::Balanced, Transport::Wifi, 0.0);
        assert_eq!(wifi_target_ms(min, max, 0.0), 40.0);
        assert_eq!(wifi_target_ms(min, max, 50.0), 70.0);
        assert_eq!(wifi_target_ms(min, max, 500.0), 150.0);
        let (min, max) = bounds(Preset::LowLatency, Transport::Wifi, 0.0);
        assert_eq!(wifi_target_ms(min, max, 5.0), 20.0);
    }

    #[test]
    fn usb_presets_are_smaller_than_wifi() {
        for p in [Preset::LowLatency, Preset::Balanced, Preset::Stable] {
            assert!(bounds(p, Transport::Usb, 0.0).0 < bounds(p, Transport::Wifi, 0.0).0);
        }
        assert_eq!(bounds(Preset::Custom, Transport::Wifi, 55.0).0, 55.0);
    }

    #[test]
    fn wifi_floor_covers_one_callback_and_one_packet() {
        assert_eq!(wifi_floor_ms(22.0), 42.0);
        assert_eq!(wifi_floor_ms(3.0), 30.0);
    }

    #[test]
    fn preset_roundtrips_through_u8() {
        for p in Preset::ALL {
            assert_eq!(Preset::from_u8(p.to_u8()), p);
        }
    }
}
