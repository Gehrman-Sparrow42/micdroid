//! State shared between the UI, the TCP receiver, the ADB watcher and the
//! audio callback. Hot-path values are atomics; rarely-changing strings sit
//! behind a mutex that is never touched from the audio callback.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::Mutex;

use crate::latency::Transport;

/// Monotonic microseconds since the process started (shared time base for
/// the audio callback and the network threads).
pub fn mono_us() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

/// f32 stored in an AtomicU32.
#[derive(Default)]
pub struct AtomicF32(AtomicU32);

impl AtomicF32 {
    pub fn new(v: f32) -> Self {
        Self(AtomicU32::new(v.to_bits()))
    }
    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
    pub fn set(&self, v: f32) {
        self.0.store(v.to_bits(), Ordering::Relaxed)
    }
    pub fn swap(&self, v: f32) -> f32 {
        f32::from_bits(self.0.swap(v.to_bits(), Ordering::Relaxed))
    }
    /// Store max(current, v). Only valid for non-negative values, whose
    /// IEEE-754 bit patterns order the same as the floats.
    pub fn fetch_max(&self, v: f32) {
        debug_assert!(v >= 0.0);
        self.0.fetch_max(v.to_bits(), Ordering::Relaxed);
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum AdbStatus {
    #[default]
    Starting,
    NotFound,
    NoDevice,
    /// Device(s) present but not authorized / offline.
    Unauthorized(String),
    /// Reverse tunnel active for these serials.
    Tunneled(Vec<String>),
    Error(String),
}

#[derive(Clone, Debug)]
pub struct ClientInfo {
    pub sample_rate: u32,
    pub channels: u16,
    pub transport: Transport,
    /// Device name sent by the phone ("USB" for protocol v1).
    pub name: String,
    pub addr: String,
}

#[derive(Clone, Debug, Default)]
pub enum OutputStatus {
    #[default]
    Closed,
    Running {
        device: String,
        sample_rate: u32,
        channels: u16,
    },
    Error(String),
}

pub struct Shared {
    /// Paired phones and their keys (Wi-Fi authentication).
    pub pairings: crate::pairing::Pairings,
    // --- controls (UI -> workers)
    pub gain: AtomicF32, // linear
    pub muted: AtomicBool,
    /// Custom-preset minimum buffer (ms).
    pub target_ms: AtomicF32,
    /// `latency::Preset` as u8.
    pub preset: AtomicU8,
    /// Redundancy for the Custom preset.
    pub redundancy_custom: AtomicBool,
    /// Listen on all interfaces (Wi-Fi) instead of loopback only.
    pub wifi_enabled: AtomicBool,
    pub gate_enabled: AtomicBool,
    pub gate_threshold: AtomicF32, // linear
    pub limiter_enabled: AtomicBool,
    pub limiter_boost: AtomicF32, // linear
    pub limiter_ceiling_db: AtomicF32,
    pub limiter_release_ms: AtomicF32,

    // --- telemetry (workers -> UI)
    /// Peak after the gain stage, before gate/limiter (linear, reset by UI).
    pub level_peak: AtomicF32,
    /// Peak of what is actually sent to the output (linear, reset by UI).
    pub out_peak: AtomicF32,
    /// Largest limiter gain reduction in dB since the UI last read it.
    pub limiter_reduction_db: AtomicF32,
    pub gate_open: AtomicBool,
    pub fill_ms: AtomicF32,
    /// Largest gap between TCP reads over the last 5-10 s (ms). Used to grow
    /// the jitter buffer when the phone delivers audio in bursts.
    pub arrival_gap_ms: AtomicF32,
    /// Jitter target actually in use (user target or larger).
    pub effective_target_ms: AtomicF32,
    pub ratio_ppm: AtomicF32,
    /// Largest output callback seen (ms of audio pulled at once).
    pub callback_ms: AtomicF32,
    /// When the last output callback ran (`mono_us`) and its average period
    /// (us). The Wi-Fi session uses these to decide concealment right before
    /// the next callback.
    pub cb_last_us: AtomicU64,
    pub cb_period_us: AtomicF32,
    /// Debug: callback size range (frames) and longest interval (us) since
    /// the last 5 s log line.
    pub cb_frames_min: AtomicU32,
    pub cb_frames_max: AtomicU32,
    pub cb_gap_max_us: AtomicU64,
    /// `latency::Transport` of the connected stream, as u8.
    pub transport: AtomicU8,
    /// Wi-Fi: 95th percentile packet delay variation (ms).
    pub net_jitter_ms: AtomicF32,
    /// Wi-Fi: frames lost on the network in the last second (%), before recovery.
    pub net_loss_pct: AtomicF32,
    pub net_concealed: AtomicU64,
    pub net_recovered: AtomicU64,
    pub net_late: AtomicU64,
    pub rtt_ms: AtomicF32,
    /// Wi-Fi: estimated capture-to-output latency (ms), 0 while unknown.
    pub net_latency_ms: AtomicF32,
    /// Wi-Fi: frequency (MHz) of the phone's Wi-Fi link, 0 if unknown.
    pub phone_wifi_mhz: AtomicU32,
    /// Datagrams that were malformed or for no active session.
    pub udp_rejected: AtomicU64,
    pub underruns: AtomicU64,
    /// Samples dropped because the ring buffer was full.
    pub overflow_drops: AtomicU64,
    /// Times the consumer skipped ahead due to gross overfill.
    pub overfill_skips: AtomicU64,
    pub bytes_received: AtomicU64,
    /// Sample rate of the currently connected client (0 = none).
    pub input_rate: AtomicU32,
    /// Bumped on every new connection so the consumer resets its state.
    pub stream_generation: AtomicU32,

    pub client: Mutex<Option<ClientInfo>>,
    pub adb: Mutex<AdbStatus>,
    pub output: Mutex<OutputStatus>,
    pub server_error: Mutex<Option<String>>,
    pub udp_error: Mutex<Option<String>>,
    /// Address the TCP listener is bound to, for the UI.
    pub listen_addr: Mutex<String>,
}

impl Shared {
    /// Controls start at neutral values; call `Settings::apply` afterwards.
    pub fn new(pairings: crate::pairing::Pairings) -> Self {
        Self {
            pairings,
            gain: AtomicF32::new(1.0),
            muted: AtomicBool::new(false),
            target_ms: AtomicF32::new(30.0),
            preset: AtomicU8::new(0),
            redundancy_custom: AtomicBool::new(false),
            wifi_enabled: AtomicBool::new(false),
            gate_enabled: AtomicBool::new(false),
            gate_threshold: AtomicF32::new(0.0),
            limiter_enabled: AtomicBool::new(false),
            limiter_boost: AtomicF32::new(1.0),
            limiter_ceiling_db: AtomicF32::new(-1.0),
            limiter_release_ms: AtomicF32::new(100.0),
            level_peak: AtomicF32::new(0.0),
            out_peak: AtomicF32::new(0.0),
            limiter_reduction_db: AtomicF32::new(0.0),
            gate_open: AtomicBool::new(false),
            fill_ms: AtomicF32::new(0.0),
            arrival_gap_ms: AtomicF32::new(0.0),
            effective_target_ms: AtomicF32::new(0.0),
            ratio_ppm: AtomicF32::new(0.0),
            callback_ms: AtomicF32::new(0.0),
            cb_last_us: AtomicU64::new(0),
            cb_period_us: AtomicF32::new(0.0),
            cb_frames_min: AtomicU32::new(u32::MAX),
            cb_frames_max: AtomicU32::new(0),
            cb_gap_max_us: AtomicU64::new(0),
            transport: AtomicU8::new(0),
            net_jitter_ms: AtomicF32::new(0.0),
            net_loss_pct: AtomicF32::new(0.0),
            net_concealed: AtomicU64::new(0),
            net_recovered: AtomicU64::new(0),
            net_late: AtomicU64::new(0),
            rtt_ms: AtomicF32::new(0.0),
            net_latency_ms: AtomicF32::new(0.0),
            phone_wifi_mhz: AtomicU32::new(0),
            udp_rejected: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            overflow_drops: AtomicU64::new(0),
            overfill_skips: AtomicU64::new(0),
            bytes_received: AtomicU64::new(0),
            input_rate: AtomicU32::new(0),
            stream_generation: AtomicU32::new(0),
            client: Mutex::new(None),
            adb: Mutex::new(AdbStatus::Starting),
            output: Mutex::new(OutputStatus::Closed),
            server_error: Mutex::new(None),
            udp_error: Mutex::new(None),
            listen_addr: Mutex::new(String::new()),
        }
    }
}
