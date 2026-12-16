#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod adb;
mod audio;
mod resample;
mod server;
mod state;

use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use ringbuf::traits::Split;
use ringbuf::HeapRb;
use serde::{Deserialize, Serialize};

use audio::AudioCmd;
use state::{AdbStatus, OutputStatus, Shared};

/// Ring capacity in seconds at the max supported input rate.
const RING_SECONDS: f32 = 0.5;
const MAX_INPUT_RATE: usize = 192_000;

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
struct Settings {
    /// None = auto (VB-Cable "CABLE Input", else system default).
    device: Option<String>,
    gain_db: f32,
    muted: bool,
    target_ms: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            device: None,
            gain_db: 0.0,
            muted: false,
            target_ms: 30.0,
        }
    }
}

const SETTINGS_KEY: &str = "usbmic-settings";

fn db_to_lin(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

struct App {
    shared: Arc<Shared>,
    audio_tx: Sender<AudioCmd>,
    settings: Settings,
    devices: Vec<String>,
    meter: f32,      // smoothed peak (linear)
    meter_hold: f32, // peak hold
    hold_until: Instant,
    last_bytes: u64,
    last_rate_check: Instant,
    kbps: f32,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let settings: Settings = cc
            .storage
            .and_then(|s| eframe::get_value(s, SETTINGS_KEY))
            .unwrap_or_default();

        let shared = Arc::new(Shared::new(
            db_to_lin(settings.gain_db),
            settings.muted,
            settings.target_ms,
        ));

        let rb = HeapRb::<f32>::new((MAX_INPUT_RATE as f32 * RING_SECONDS) as usize);
        let (prod, cons) = rb.split();

        server::spawn(shared.clone(), Arc::new(Mutex::new(prod)));
        adb::spawn(shared.clone());
        let audio_tx = audio::spawn(shared.clone(), cons, settings.device.clone());

        Self {
            shared,
            audio_tx,
            settings,
            devices: audio::list_output_devices(),
            meter: 0.0,
            meter_hold: 0.0,
            hold_until: Instant::now(),
            last_bytes: 0,
            last_rate_check: Instant::now(),
            kbps: 0.0,
        }
    }

    fn update_meter(&mut self) {
        let peak = self.shared.level_peak.swap(0.0);
        self.meter = if peak > self.meter {
            peak
        } else {
            self.meter * 0.85
        };
        let now = Instant::now();
        if peak >= self.meter_hold || now > self.hold_until {
            self.meter_hold = peak.max(self.meter);
            self.hold_until = now + Duration::from_millis(1200);
        }
        if now.duration_since(self.last_rate_check) >= Duration::from_secs(1) {
            let b = self.shared.bytes_received.load(Ordering::Relaxed);
            let dt = now.duration_since(self.last_rate_check).as_secs_f32();
            self.kbps = (b - self.last_bytes) as f32 / 1024.0 / dt;
            self.last_bytes = b;
            self.last_rate_check = now;
        }
    }
}

fn status_dot(ui: &mut egui::Ui, ok: Option<bool>) {
    let color = match ok {
        Some(true) => egui::Color32::from_rgb(60, 200, 90),
        Some(false) => egui::Color32::from_rgb(220, 70, 60),
        None => egui::Color32::from_rgb(230, 180, 40),
    };
    let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 5.0, color);
}

fn level_meter(ui: &mut egui::Ui, level: f32, hold: f32, muted: bool) {
    let to_x = |lin: f32| {
        let db = 20.0 * lin.max(1e-5).log10();
        ((db + 60.0) / 60.0).clamp(0.0, 1.0)
    };
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 18.0), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 3.0, ui.visuals().extreme_bg_color);
    let x = to_x(level);
    let fill = rect.with_max_x(rect.min.x + rect.width() * x);
    let color = if muted {
        egui::Color32::GRAY
    } else if level > 0.89 {
        egui::Color32::from_rgb(220, 70, 60)
    } else if level > 0.5 {
        egui::Color32::from_rgb(230, 180, 40)
    } else {
        egui::Color32::from_rgb(60, 200, 90)
    };
    p.rect_filled(fill, 3.0, color);
    let hx = rect.min.x + rect.width() * to_x(hold);
    p.line_segment(
        [egui::pos2(hx, rect.min.y), egui::pos2(hx, rect.max.y)],
        egui::Stroke::new(2.0, ui.visuals().text_color()),
    );
    let db = 20.0 * level.max(1e-5).log10();
    p.text(
        rect.right_center() - egui::vec2(6.0, 0.0),
        egui::Align2::RIGHT_CENTER,
        if level < 1e-4 { "-∞ dB".to_string() } else { format!("{db:.0} dB") },
        egui::FontId::monospace(11.0),
        ui.visuals().text_color(),
    );
}

impl eframe::App for App {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, SETTINGS_KEY, &self.settings);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.update_meter();
        ui.ctx().request_repaint_after(Duration::from_millis(33));

        let adb = self.shared.adb.lock().unwrap().clone();
        let client = self.shared.client.lock().unwrap().clone();
        let output = self.shared.output.lock().unwrap().clone();
        let server_err = self.shared.server_error.lock().unwrap().clone();

        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("USB Mic");
            ui.add_space(6.0);

            egui::Grid::new("status").num_columns(3).spacing([8.0, 6.0]).show(ui, |ui| {
                // ADB
                let (ok, text) = match &adb {
                    AdbStatus::Starting => (None, "starting…".to_string()),
                    AdbStatus::NotFound => (Some(false), "adb.exe not found".to_string()),
                    AdbStatus::NoDevice => (Some(false), "no device — plug in phone, enable USB debugging".to_string()),
                    AdbStatus::Unauthorized(s) => (None, format!("accept the prompt on the phone ({s})")),
                    AdbStatus::Tunneled(d) => (Some(true), format!("tunnel ready ({})", d.join(", "))),
                    AdbStatus::Error(e) => (Some(false), e.clone()),
                };
                status_dot(ui, ok);
                ui.label("ADB");
                ui.label(text);
                ui.end_row();

                // Phone stream
                let (ok, text) = if let Some(e) = &server_err {
                    (Some(false), e.clone())
                } else if let Some(c) = &client {
                    (
                        Some(true),
                        format!(
                            "streaming {} Hz {} · {:.0} KB/s",
                            c.sample_rate,
                            if c.channels == 1 { "mono" } else { "stereo" },
                            self.kbps
                        ),
                    )
                } else {
                    (None, format!("waiting on 127.0.0.1:{} — press Start in the app", server::PORT))
                };
                status_dot(ui, ok);
                ui.label("Phone");
                ui.label(text);
                ui.end_row();

                // Output
                let (ok, text) = match &output {
                    OutputStatus::Closed => (None, "opening…".to_string()),
                    OutputStatus::Running { device, sample_rate, channels } => {
                        let is_cable = device.contains(audio::PREFERRED_DEVICE);
                        (
                            if is_cable { Some(true) } else { None },
                            format!("{device} · {sample_rate} Hz · {channels} ch"),
                        )
                    }
                    OutputStatus::Error(e) => (Some(false), e.clone()),
                };
                status_dot(ui, ok);
                ui.label("Output");
                ui.label(text);
                ui.end_row();
            });

            if let OutputStatus::Running { device, .. } = &output {
                if !device.contains(audio::PREFERRED_DEVICE) {
                    ui.colored_label(
                        egui::Color32::from_rgb(230, 180, 40),
                        "VB-Cable \"CABLE Input\" not selected — other apps won't see this as a mic.",
                    );
                } else {
                    ui.weak("In Discord/OBS/etc. pick \"CABLE Output (VB-Audio Virtual Cable)\" as the microphone.");
                }
            }

            ui.separator();

            // Output device picker
            ui.horizontal(|ui| {
                ui.label("Output device");
                let current = self
                    .settings
                    .device
                    .clone()
                    .unwrap_or_else(|| "Auto (VB-Cable)".into());
                let mut changed = false;
                egui::ComboBox::from_id_salt("device")
                    .selected_text(current)
                    .width(320.0)
                    .show_ui(ui, |ui| {
                        changed |= ui
                            .selectable_value(&mut self.settings.device, None, "Auto (VB-Cable)")
                            .changed();
                        for d in &self.devices {
                            changed |= ui
                                .selectable_value(&mut self.settings.device, Some(d.clone()), d)
                                .changed();
                        }
                    });
                if ui.button("Refresh").on_hover_text("Re-scan output devices").clicked() {
                    self.devices = audio::list_output_devices();
                }
                if changed {
                    let _ = self.audio_tx.send(AudioCmd::Open(self.settings.device.clone()));
                }
            });

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("Gain");
                if ui
                    .add(egui::Slider::new(&mut self.settings.gain_db, -20.0..=30.0).suffix(" dB"))
                    .changed()
                {
                    self.shared.gain.set(db_to_lin(self.settings.gain_db));
                }
                let label = if self.settings.muted { "Muted" } else { "Mute" };
                if ui.toggle_value(&mut self.settings.muted, label).changed() {
                    self.shared.muted.store(self.settings.muted, Ordering::Relaxed);
                }
            });

            ui.add_space(4.0);
            level_meter(ui, self.meter, self.meter_hold, self.settings.muted);

            ui.separator();
            ui.collapsing("Latency & diagnostics", |ui| {
                ui.horizontal(|ui| {
                    ui.label("Jitter buffer target");
                    if ui
                        .add(egui::Slider::new(&mut self.settings.target_ms, 10.0..=150.0).suffix(" ms"))
                        .changed()
                    {
                        self.shared.target_ms.set(self.settings.target_ms);
                    }
                });
                egui::Grid::new("diag").num_columns(2).show(ui, |ui| {
                    ui.label("Buffer fill");
                    ui.label(format!("{:.1} ms", self.shared.fill_ms.get()));
                    ui.end_row();
                    ui.label("Drift correction");
                    ui.label(format!("{:+.0} ppm", self.shared.ratio_ppm.get()));
                    ui.end_row();
                    ui.label("Underruns");
                    ui.label(self.shared.underruns.load(Ordering::Relaxed).to_string());
                    ui.end_row();
                    ui.label("Overfill skips");
                    ui.label(self.shared.overfill_skips.load(Ordering::Relaxed).to_string());
                    ui.end_row();
                    ui.label("Dropped (ring full)");
                    ui.label(self.shared.overflow_drops.load(Ordering::Relaxed).to_string());
                    ui.end_row();
                });
            });
        });
    }
}

fn init_logging() {
    let mut b = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    // Release builds have no console (windows_subsystem), so log to a file
    // that users can attach to bug reports.
    if !cfg!(debug_assertions) {
        if let Some(dir) = std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("usbmic")) {
            let _ = std::fs::create_dir_all(&dir);
            if let Ok(f) = std::fs::File::create(dir.join("usbmic.log")) {
                b.target(env_logger::Target::Pipe(Box::new(f)));
            }
        }
    }
    b.init();
}

fn main() -> eframe::Result {
    init_logging();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("USB Mic")
            .with_inner_size([560.0, 400.0])
            .with_min_inner_size([460.0, 320.0]),
        ..Default::default()
    };
    eframe::run_native("usbmic", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}
