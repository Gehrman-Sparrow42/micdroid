//! User settings, persisted as JSON in %LOCALAPPDATA%\micdroid\settings.json.

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};

use crate::dsp::db_to_lin;
use crate::latency::Preset;
use crate::state::Shared;

pub const FPS_CHOICES: [u32; 4] = [10, 15, 30, 60];
/// Phone standby delays (minutes; 0 = never).
pub const STANDBY_CHOICES: [u32; 6] = [1, 2, 5, 10, 30, 0];

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// None = auto (VB-Cable "CABLE Input", else system default).
    pub device: Option<String>,
    pub gain_db: f32,
    pub muted: bool,
    pub latency_preset: Preset,
    /// Minimum jitter buffer for the Custom preset (ms).
    pub target_ms: f32,
    /// Send every frame twice (Custom preset only).
    pub redundancy: bool,
    /// Accept connections over the network (Wi-Fi). Off: USB only.
    pub wifi_enabled: bool,
    /// Start hidden in the tray when Windows starts.
    pub autostart: bool,

    pub gate_enabled: bool,
    pub gate_threshold_db: f32,

    pub limiter_enabled: bool,
    pub limiter_boost_db: f32,
    pub limiter_ceiling_db: f32,
    pub limiter_release_ms: f32,

    /// Upper bound for window redraws per second.
    pub fps_limit: u32,

    /// Put the phone on standby this many minutes after the last app stopped
    /// recording from the cable (0 = never).
    pub standby_after_min: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            device: None,
            gain_db: 0.0,
            muted: false,
            latency_preset: Preset::Balanced,
            target_ms: 30.0,
            redundancy: false,
            wifi_enabled: false,
            autostart: true,
            gate_enabled: false,
            gate_threshold_db: -50.0,
            limiter_enabled: false,
            limiter_boost_db: 0.0,
            limiter_ceiling_db: -1.0,
            limiter_release_ms: 100.0,
            fps_limit: 30,
            standby_after_min: 2,
        }
    }
}

/// %LOCALAPPDATA%\micdroid: settings, pairings and the log.
pub fn data_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("micdroid"))
}

/// The app was called "USB Mic" and kept its data in %LOCALAPPDATA%\\usbmic.
/// Move that folder (settings, paired phones) once, before anything opens it.
pub fn migrate_legacy_data_dir() {
    let Some(new) = data_dir() else { return };
    let old = new.with_file_name("usbmic");
    if old.is_dir() && !new.exists() {
        // Logging is not up yet; a failure just means starting fresh.
        let _ = std::fs::rename(&old, &new);
    }
}

fn path() -> Option<PathBuf> {
    data_dir().map(|d| d.join("settings.json"))
}

impl Settings {
    pub fn load() -> Self {
        let Some(p) = path() else { return Self::default() };
        match std::fs::read_to_string(&p) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                log::warn!("ignoring invalid {}: {e}", p.display());
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) {
        let Some(p) = path() else { return };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Write-then-rename so a crash mid-write cannot corrupt the file.
        let tmp = p.with_extension("json.tmp");
        let result = serde_json::to_string_pretty(self)
            .map_err(std::io::Error::other)
            .and_then(|text| std::fs::write(&tmp, text))
            .and_then(|_| std::fs::rename(&tmp, &p));
        if let Err(e) = result {
            log::warn!("cannot save settings to {}: {e}", p.display());
        }
    }

    /// Push the values the worker threads read into the shared atomics.
    pub fn apply(&self, shared: &Shared) {
        shared.gain.set(db_to_lin(self.gain_db));
        shared.muted.store(self.muted, Ordering::Relaxed);
        shared.target_ms.set(self.target_ms);
        shared.preset.store(self.latency_preset.to_u8(), Ordering::Relaxed);
        shared.redundancy_custom.store(self.redundancy, Ordering::Relaxed);
        shared.wifi_enabled.store(self.wifi_enabled, Ordering::Relaxed);
        shared.gate_enabled.store(self.gate_enabled, Ordering::Relaxed);
        shared.gate_threshold.set(db_to_lin(self.gate_threshold_db));
        shared.limiter_enabled.store(self.limiter_enabled, Ordering::Relaxed);
        shared.limiter_boost.set(db_to_lin(self.limiter_boost_db));
        shared.limiter_ceiling_db.set(self.limiter_ceiling_db);
        shared.limiter_release_ms.set(self.limiter_release_ms);
        shared.standby_after_min.store(self.standby_after_min, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processing_is_off_by_default() {
        let s = Settings::default();
        assert!(!s.gate_enabled);
        assert!(!s.limiter_enabled);
    }

    #[test]
    fn old_settings_files_still_load() {
        // A file written before the DSP options existed.
        let s: Settings = serde_json::from_str(r#"{"gain_db": 6.0, "muted": true}"#).unwrap();
        assert_eq!(s.gain_db, 6.0);
        assert!(s.muted);
        assert!(!s.limiter_enabled);
        assert_eq!(s.limiter_ceiling_db, -1.0);
        assert_eq!(s.fps_limit, 30);
        assert_eq!(s.latency_preset, Preset::Balanced);
        assert!(!s.wifi_enabled, "network access must stay opt-in");
    }
}
