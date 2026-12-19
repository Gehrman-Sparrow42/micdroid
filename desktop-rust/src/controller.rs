//! Glue between the UI window, the tray icon and the audio engine.

use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use crate::audio::{self, AudioCmd};
use crate::settings::Settings;
use crate::state::{AdbStatus, OutputStatus, Shared};

/// Overall state shown by the tray icon colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// No phone attached.
    Idle,
    /// Phone attached, app not streaming yet.
    Waiting,
    Streaming,
    Muted,
    Error,
}

pub struct Controller {
    pub shared: Arc<Shared>,
    settings: Mutex<Settings>,
    audio_tx: Sender<AudioCmd>,
    open_tx: Sender<()>,
    /// HWND of the open window (0 = window closed).
    pub window: AtomicIsize,
    /// Win32 thread id of the tray thread (0 = no tray).
    pub tray_thread: AtomicU32,
}

impl Controller {
    pub fn new(
        shared: Arc<Shared>,
        settings: Settings,
        audio_tx: Sender<AudioCmd>,
        open_tx: Sender<()>,
    ) -> Self {
        settings.apply(&shared);
        Self {
            shared,
            settings: Mutex::new(settings),
            audio_tx,
            open_tx,
            window: AtomicIsize::new(0),
            tray_thread: AtomicU32::new(0),
        }
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    /// Replace the settings and apply them to the engine (not yet saved).
    pub fn set_settings(&self, new: Settings) {
        let mut s = self.settings.lock().unwrap();
        if new.device != s.device {
            let _ = self.audio_tx.send(AudioCmd::Open(new.device.clone()));
        }
        new.apply(&self.shared);
        *s = new;
    }

    pub fn save(&self) {
        self.settings.lock().unwrap().save();
    }

    pub fn set_muted(&self, muted: bool) {
        let mut s = self.settings();
        s.muted = muted;
        self.set_settings(s);
        self.save();
    }

    /// Toggle "start with Windows". Writes the registry first so the setting
    /// only flips when that actually worked.
    pub fn set_autostart(&self, enabled: bool) -> anyhow::Result<()> {
        #[cfg(windows)]
        crate::win::set_autostart(enabled)?;
        let mut s = self.settings();
        s.autostart = enabled;
        self.set_settings(s);
        self.save();
        Ok(())
    }

    /// Make the registry match the saved setting (e.g. after the exe moved).
    pub fn sync_autostart(&self) {
        let enabled = self.settings().autostart;
        #[cfg(windows)]
        if let Err(e) = crate::win::set_autostart(enabled) {
            log::warn!("autostart: {e:#}");
        }
    }

    /// Show the window: focus it if open, otherwise ask the main thread to
    /// create it.
    pub fn request_open(&self) {
        let hwnd = self.window.load(Ordering::Acquire);
        if hwnd != 0 {
            #[cfg(windows)]
            crate::win::bring_to_front(hwnd);
        } else {
            let _ = self.open_tx.send(());
        }
    }

    /// Exit the whole app (engine + tray), not just the window.
    pub fn quit(&self) {
        self.save();
        let tray = self.tray_thread.load(Ordering::Acquire);
        #[cfg(windows)]
        if tray != 0 && crate::tray::post_quit(tray) {
            return; // the tray thread removes its icon and exits the process
        }
        let _ = tray;
        std::process::exit(0);
    }

    pub fn status(&self) -> (Status, String) {
        let sh = &self.shared;
        if let Some(e) = sh.server_error.lock().unwrap().clone() {
            return (Status::Error, e);
        }
        if let OutputStatus::Error(e) = &*sh.output.lock().unwrap() {
            return (Status::Error, format!("Audio output: {e}"));
        }
        let muted = sh.muted.load(Ordering::Relaxed);
        if sh.phone_standby.load(Ordering::Relaxed) {
            return (Status::Idle, "Phone on standby - no app is using the mic".into());
        }
        if let Some(c) = sh.client.lock().unwrap().clone() {
            let via = match c.transport {
                crate::latency::Transport::Wifi => "Wi-Fi",
                _ => "USB",
            };
            let text = format!("Streaming over {via}, {} kHz", c.sample_rate / 1000);
            return if muted {
                (Status::Muted, format!("Muted ({text})"))
            } else {
                (Status::Streaming, text)
            };
        }
        if muted {
            return (Status::Muted, "Muted".into());
        }
        match &*sh.adb.lock().unwrap() {
            AdbStatus::Tunneled(_) => (Status::Waiting, "Phone connected - press Start in the app".into()),
            AdbStatus::Unauthorized(_) => (Status::Waiting, "Allow USB debugging on the phone".into()),
            AdbStatus::NotFound => (Status::Error, "adb.exe not found".into()),
            AdbStatus::Error(e) => (Status::Error, format!("adb: {e}")),
            AdbStatus::NoDevice | AdbStatus::Starting => (Status::Idle, "No phone connected".into()),
        }
    }

    pub fn output_devices(&self) -> Vec<String> {
        audio::list_output_devices()
    }
}
