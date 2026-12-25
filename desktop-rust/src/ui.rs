//! The settings / status window. It only exists while open: closing it
//! destroys the window (no GPU or CPU cost) while the engine and the tray
//! icon keep running.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32};

use crate::audio;
use crate::controller::Controller;
use crate::dsp::{db_to_lin, LIMITER_LOOKAHEAD_MS};
use crate::icon_draw::{render_icon, ICON_BLUE};
use crate::latency::{self, Preset, Transport};
use crate::net;
use crate::settings::{Settings, FPS_CHOICES, STANDBY_CHOICES};
use crate::state::{AdbStatus, Listeners, OutputStatus};

// Status colours, dimmed for the black theme.
const GREEN: Color32 = Color32::from_rgb(46, 148, 70);
const AMBER: Color32 = Color32::from_rgb(176, 138, 44);
const RED: Color32 = Color32::from_rgb(176, 70, 60);
const GREY: Color32 = Color32::from_rgb(85, 85, 85);
const MARKER_BLUE: Color32 = Color32::from_rgb(70, 105, 160);

/// Always dark, on true black so OLED pixels stay off, with dimmed text and
/// controls (the window usually sits next to a game or a call at night).
fn oled_visuals() -> egui::Visuals {
    use egui::{Shadow, Stroke};
    let grey = Color32::from_gray;
    let mut v = egui::Visuals::dark();
    v.panel_fill = Color32::BLACK;
    v.window_fill = Color32::BLACK;
    v.window_stroke = Stroke::new(1.0, grey(34));
    v.window_shadow = Shadow::NONE;
    v.popup_shadow = Shadow::NONE;
    v.extreme_bg_color = grey(14);
    v.faint_bg_color = grey(8);
    v.hyperlink_color = Color32::from_rgb(95, 130, 185);
    v.warn_fg_color = AMBER;
    v.error_fg_color = RED;
    v.selection.bg_fill = Color32::from_rgb(28, 48, 80);
    v.selection.stroke = Stroke::new(1.0, Color32::from_rgb(110, 145, 200));

    let w = &mut v.widgets;
    // (background, weak background, border, text) for each widget state.
    for (state, bg, weak, border, text) in [
        (&mut w.noninteractive, 10, 10, 30, 165),
        (&mut w.inactive, 24, 20, 40, 175),
        (&mut w.hovered, 36, 32, 70, 195),
        (&mut w.active, 48, 44, 90, 200),
        (&mut w.open, 28, 28, 50, 190),
    ] {
        state.bg_fill = grey(bg);
        state.weak_bg_fill = grey(weak);
        state.bg_stroke.color = grey(border);
        state.fg_stroke.color = grey(text);
    }
    v
}

/// A peak meter with smoothing and peak hold.
#[derive(Default)]
struct Meter {
    level: f32,
    hold: f32,
    hold_until: Option<Instant>,
}

impl Meter {
    /// `decay` is the fall factor for this frame (frame-rate independent).
    fn feed(&mut self, peak: f32, decay: f32) {
        self.level = if peak > self.level { peak } else { self.level * decay };
        let now = Instant::now();
        if peak >= self.hold || self.hold_until.is_none_or(|t| now > t) {
            self.hold = peak.max(self.level);
            self.hold_until = Some(now + Duration::from_millis(1200));
        }
    }
}

pub struct App {
    ctl: Arc<Controller>,
    devices: Vec<String>,
    input: Meter,
    output: Meter,
    reduction_db: f32,
    last_bytes: u64,
    last_rate_check: Instant,
    kbps: f32,
    /// Settings changed but not yet written to disk (waiting for the slider
    /// drag to end).
    dirty: bool,
    autostart_error: Option<String>,
    /// PC address to type into the phone (refreshed every few seconds).
    lan_ip: Option<std::net::Ipv4Addr>,
    lan_ip_checked: Instant,
    /// Start of the previous frame, for the FPS limit and meter decay.
    last_frame: Instant,
    frame_dt: f32,
}

/// Open the window and block until the user closes it.
pub fn run(ctl: Arc<Controller>) -> eframe::Result {
    let icon = egui::IconData { rgba: render_icon(64, ICON_BLUE), width: 64, height: 64 };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("MicDroid")
            .with_icon(Arc::new(icon))
            .with_inner_size([600.0, 640.0])
            .with_min_inner_size([480.0, 420.0]),
        centered: true,
        ..Default::default()
    };
    eframe::run_native("micdroid", options, Box::new(move |cc| Ok(Box::new(App::new(cc, ctl)))))
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, ctl: Arc<Controller>) -> Self {
        #[cfg(windows)]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(h) = cc.window_handle() {
                if let RawWindowHandle::Win32(w) = h.as_raw() {
                    ctl.window.store(w.hwnd.get(), Ordering::Release);
                }
            }
        }
        cc.egui_ctx.set_theme(egui::ThemePreference::Dark);
        cc.egui_ctx.set_visuals_of(egui::Theme::Dark, oled_visuals());
        let last_bytes = ctl.shared.bytes_received.load(Ordering::Relaxed);
        Self {
            devices: ctl.output_devices(),
            ctl,
            input: Meter::default(),
            output: Meter::default(),
            reduction_db: 0.0,
            last_bytes,
            last_rate_check: Instant::now(),
            kbps: 0.0,
            dirty: false,
            autostart_error: None,
            lan_ip: net::primary_ipv4(),
            lan_ip_checked: Instant::now(),
            last_frame: Instant::now(),
            frame_dt: 0.0,
        }
    }

    /// Hard frame cap: sleep away the rest of the frame budget. Input-driven
    /// redraws (mouse movement) are capped too, not only the timed ones.
    fn pace(&mut self, fps: u32) -> Duration {
        let budget = Duration::from_secs_f32(1.0 / fps.clamp(1, 240) as f32);
        let elapsed = self.last_frame.elapsed();
        if elapsed < budget {
            std::thread::sleep(budget - elapsed);
        }
        let now = Instant::now();
        // Cap dt so meters don't jump after a long pause.
        self.frame_dt = now.duration_since(self.last_frame).as_secs_f32().min(0.5);
        self.last_frame = now;
        budget
    }

    fn update_telemetry(&mut self) {
        let sh = &self.ctl.shared;
        // Same visual fall speed at any frame rate (tuned at 30 fps).
        let decay = 0.85f32.powf(self.frame_dt * 30.0);
        self.input.feed(sh.level_peak.swap(0.0), decay);
        self.output.feed(sh.out_peak.swap(0.0), decay);
        let gr = sh.limiter_reduction_db.swap(0.0);
        let gr_decay = 0.9f32.powf(self.frame_dt * 30.0);
        self.reduction_db = if gr > self.reduction_db { gr } else { self.reduction_db * gr_decay };
        let now = Instant::now();
        if now.duration_since(self.last_rate_check) >= Duration::from_secs(1) {
            let b = sh.bytes_received.load(Ordering::Relaxed);
            let dt = now.duration_since(self.last_rate_check).as_secs_f32();
            self.kbps = b.saturating_sub(self.last_bytes) as f32 / 1024.0 / dt;
            self.last_bytes = b;
            self.last_rate_check = now;
        }
    }
}

fn status_dot(ui: &mut egui::Ui, ok: Option<bool>) {
    let color = match ok {
        Some(true) => GREEN,
        Some(false) => RED,
        None => AMBER,
    };
    let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 5.0, color);
}

/// Horizontal -60..0 dBFS meter with an optional marker line (threshold or
/// ceiling).
fn level_meter(ui: &mut egui::Ui, label: &str, m: &Meter, grey: bool, marker: Option<f32>) {
    let to_x = |lin: f32| {
        let db = 20.0 * lin.max(1e-5).log10();
        ((db + 60.0) / 60.0).clamp(0.0, 1.0)
    };
    ui.horizontal(|ui| {
        ui.add_sized([52.0, 18.0], egui::Label::new(label));
        let width = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 18.0), egui::Sense::hover());
        let p = ui.painter();
        p.rect_filled(rect, 3.0, ui.visuals().extreme_bg_color);
        let fill = rect.with_max_x(rect.min.x + rect.width() * to_x(m.level));
        let color = if grey {
            GREY
        } else if m.level > 0.89 {
            RED
        } else if m.level > 0.5 {
            AMBER
        } else {
            GREEN
        };
        p.rect_filled(fill, 3.0, color);
        let hx = rect.min.x + rect.width() * to_x(m.hold);
        p.line_segment(
            [egui::pos2(hx, rect.min.y), egui::pos2(hx, rect.max.y)],
            egui::Stroke::new(2.0, ui.visuals().text_color()),
        );
        if let Some(lin) = marker {
            let mx = rect.min.x + rect.width() * to_x(lin);
            p.line_segment(
                [egui::pos2(mx, rect.min.y - 2.0), egui::pos2(mx, rect.max.y + 2.0)],
                egui::Stroke::new(2.0, MARKER_BLUE),
            );
        }
        let db = 20.0 * m.level.max(1e-5).log10();
        p.text(
            rect.right_center() - egui::vec2(6.0, 0.0),
            egui::Align2::RIGHT_CENTER,
            if m.level < 1e-4 { "-inf dB".to_string() } else { format!("{db:.0} dB") },
            egui::FontId::monospace(11.0),
            ui.visuals().text_color(),
        );
    });
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // Note: eframe does not call ui() at all while the window is
        // minimized, so a minimized window costs no rendering.
        let cfg = self.ctl.settings();
        let budget = self.pace(cfg.fps_limit);
        self.update_telemetry();

        // Timed redraw for the live meters, at most `fps_limit` per second.
        ui.ctx().request_repaint_after(budget);

        let sh = self.ctl.shared.clone();
        let adb = sh.adb.lock().unwrap().clone();
        let client = sh.client.lock().unwrap().clone();
        let output = sh.output.lock().unwrap().clone();
        let server_err = sh.server_error.lock().unwrap().clone();
        let listen = sh.listen_addr.lock().unwrap().clone();
        let listeners = sh.listeners.lock().unwrap().clone();
        let standby = sh.phone_standby.load(Ordering::Relaxed);
        if self.lan_ip_checked.elapsed() > Duration::from_secs(5) {
            self.lan_ip = net::primary_ipv4();
            self.lan_ip_checked = Instant::now();
        }

        // Work on a copy; anything changed is pushed back below.
        let before = self.ctl.settings();
        let mut s = before.clone();

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.heading("MicDroid");
                ui.add_space(6.0);
                let wifi_mhz = sh.phone_wifi_mhz.load(Ordering::Relaxed);
                let phone = PhoneStatus { client: &client, kbps: self.kbps, wifi_mhz, standby };
                status_grid(ui, &adb, &phone, &output, &server_err, &listen, &listeners);
                if client.as_ref().is_some_and(|c| c.transport == Transport::Wifi) && (1..3000).contains(&wifi_mhz) {
                    ui.colored_label(
                        AMBER,
                        "The phone is on 2.4 GHz Wi-Fi: expect more delay and short dropouts. \
                         Connect it to a 5 GHz network if you can.",
                    );
                }

                if let OutputStatus::Running { device, .. } = &output {
                    if !device.contains(audio::PREFERRED_DEVICE) {
                        ui.colored_label(
                            AMBER,
                            "VB-Cable \"CABLE Input\" not selected - other apps won't see this as a mic.",
                        );
                    } else {
                        ui.weak("In Discord/OBS/etc. pick \"CABLE Output (VB-Audio Virtual Cable)\" as the microphone.");
                    }
                }

                ui.separator();
                self.connection_section(ui, &mut s);

                ui.separator();
                self.device_row(ui, &mut s);

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("Gain");
                    ui.add(egui::Slider::new(&mut s.gain_db, -20.0..=30.0).suffix(" dB"));
                    let label = if s.muted { "Muted" } else { "Mute" };
                    ui.toggle_value(&mut s.muted, label);
                });

                ui.add_space(4.0);
                let gate_marker = s.gate_enabled.then(|| db_to_lin(s.gate_threshold_db));
                level_meter(ui, "Input", &self.input, s.muted, gate_marker);
                let ceil_marker = s.limiter_enabled.then(|| db_to_lin(s.limiter_ceiling_db));
                level_meter(ui, "Output", &self.output, s.muted, ceil_marker);

                ui.separator();
                processing_section(ui, &mut s, sh.gate_open.load(Ordering::Relaxed), self.reduction_db);

                ui.separator();
                latency_section(ui, &mut s);
                ui.collapsing("Diagnostics", |ui| {
                    let transport = Transport::from_u8(sh.transport.load(Ordering::Relaxed));
                    egui::Grid::new("diag").num_columns(2).show(ui, |ui| {
                        ui.label("Buffer fill");
                        ui.label(format!("{:.1} ms", sh.fill_ms.get()));
                        ui.end_row();
                        ui.label("Target in use");
                        let eff = sh.effective_target_ms.get();
                        let preset = s.latency_preset;
                        let (min, _) = latency::bounds(preset, transport, s.target_ms);
                        if transport != Transport::None && eff > min + 0.5 {
                            let why = if transport == Transport::Wifi {
                                "raised for network jitter"
                            } else {
                                "raised: phone sends audio in bursts"
                            };
                            ui.colored_label(AMBER, format!("{eff:.0} ms ({why})"));
                        } else {
                            ui.label(format!("{eff:.0} ms"));
                        }
                        ui.end_row();
                        if transport == Transport::Wifi {
                            ui.label("Network jitter (p95)");
                            ui.label(format!("{:.1} ms", sh.net_jitter_ms.get()));
                            ui.end_row();
                            ui.label("Packet loss");
                            ui.label(format!("{:.1} %", sh.net_loss_pct.get()));
                            ui.end_row();
                            ui.label("Recovered / concealed");
                            ui.label(format!(
                                "{} / {}",
                                sh.net_recovered.load(Ordering::Relaxed),
                                sh.net_concealed.load(Ordering::Relaxed)
                            ));
                            ui.end_row();
                            ui.label("Late packets");
                            ui.label(sh.net_late.load(Ordering::Relaxed).to_string());
                            ui.end_row();
                            ui.label("Round trip");
                            ui.label(format!("{:.0} ms", sh.rtt_ms.get()));
                            ui.end_row();
                            ui.label("Max packet gap (10 s)");
                            ui.label(format!("{:.0} ms", sh.arrival_gap_ms.get()));
                            ui.end_row();
                            ui.label("Latency (estimate)");
                            let l = sh.net_latency_ms.get();
                            if l > 0.0 {
                                ui.label(format!("{l:.0} ms"))
                                    .on_hover_text("Microphone capture on the phone to the VB-Cable input; excludes the phone's mic path and VB-Cable's own buffer.");
                            } else {
                                ui.weak("unknown (update the phone app)");
                            }
                            ui.end_row();
                        } else {
                            ui.label("Max packet gap");
                            ui.label(format!("{:.0} ms", sh.arrival_gap_ms.get()));
                            ui.end_row();
                        }
                        ui.label("Drift correction");
                        ui.label(format!("{:+.0} ppm", sh.ratio_ppm.get()));
                        ui.end_row();
                        ui.label("Underruns");
                        ui.label(sh.underruns.load(Ordering::Relaxed).to_string());
                        ui.end_row();
                        ui.label("Overfill skips");
                        ui.label(sh.overfill_skips.load(Ordering::Relaxed).to_string());
                        ui.end_row();
                        ui.label("Dropped (ring full)");
                        ui.label(sh.overflow_drops.load(Ordering::Relaxed).to_string());
                        ui.end_row();
                    });
                });

                ui.separator();
                self.standby_section(ui, &mut s);
                self.window_section(ui, &mut s);
                self.app_section(ui, &before);
            });
        });

        // Apply edits immediately; write to disk once the mouse is released
        // so dragging a slider doesn't rewrite the file 60 times a second.
        if s != before {
            // "Start with Windows" is applied directly by app_section; take
            // its current value so this write doesn't revert it.
            s.autostart = self.ctl.settings().autostart;
            self.ctl.set_settings(s);
            self.dirty = true;
        }
        if self.dirty && !ui.ctx().input(|i| i.pointer.any_down()) {
            self.ctl.save();
            self.dirty = false;
        }
    }
}

impl App {
    fn connection_section(&mut self, ui: &mut egui::Ui, s: &mut Settings) {
        ui.horizontal(|ui| {
            ui.checkbox(&mut s.wifi_enabled, "Allow Wi-Fi connections").on_hover_text(
                "Listen on the local network (TCP 5000, UDP 5001) as well as the USB tunnel. Off: USB only.",
            );
        });
        if !s.wifi_enabled {
            ui.weak("USB only. Turn this on to connect the phone over Wi-Fi.");
            return;
        }
        ui.horizontal(|ui| {
            ui.label("PC address:").on_hover_text(
                "The phone finds this PC by itself when its address field is empty; \
                 type this address there only if that fails.",
            );
            match self.lan_ip {
                Some(ip) => {
                    let text = ip.to_string();
                    ui.monospace(egui::RichText::new(&text).strong());
                    if ui.small_button("Copy").clicked() {
                        ui.ctx().copy_text(text);
                    }
                }
                None => {
                    ui.colored_label(AMBER, "no network connection");
                }
            }
        });
        if let Some(e) = self.ctl.shared.udp_error.lock().unwrap().clone() {
            ui.colored_label(RED, e);
        }
        ui.weak(
            "Phone and PC must be on the same network. If the phone cannot connect, set this network \
             to Private in Windows settings or allow MicDroid in Windows Firewall.",
        );
        ui.add_space(6.0);
        paired_phones(ui, &self.ctl.shared.pairings);
    }

    fn device_row(&mut self, ui: &mut egui::Ui, s: &mut Settings) {
        ui.horizontal(|ui| {
            ui.label("Output device");
            let current = s.device.clone().unwrap_or_else(|| "Auto (VB-Cable)".into());
            egui::ComboBox::from_id_salt("device")
                .selected_text(current)
                .width(320.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut s.device, None, "Auto (VB-Cable)");
                    for d in &self.devices {
                        ui.selectable_value(&mut s.device, Some(d.clone()), d);
                    }
                });
            if ui.button("Refresh").on_hover_text("Re-scan output devices").clicked() {
                self.devices = self.ctl.output_devices();
            }
        });
    }

    fn window_section(&mut self, ui: &mut egui::Ui, s: &mut Settings) {
        ui.horizontal(|ui| {
            ui.label("FPS limit");
            egui::ComboBox::from_id_salt("fps")
                .selected_text(format!("{} fps", s.fps_limit))
                .show_ui(ui, |ui| {
                    for f in FPS_CHOICES {
                        ui.selectable_value(&mut s.fps_limit, f, format!("{f} fps"));
                    }
                })
                .response
                .on_hover_text("Upper bound for window redraws. Audio is not affected.");
            ui.weak("Minimized: not rendered at all.");
        });
    }

    fn standby_section(&mut self, ui: &mut egui::Ui, s: &mut Settings) {
        let label = |m: u32| if m == 0 { "Never".to_string() } else { format!("after {m} min") };
        ui.horizontal(|ui| {
            ui.label("Phone standby");
            egui::ComboBox::from_id_salt("standby")
                .selected_text(label(s.standby_after_min))
                .show_ui(ui, |ui| {
                    for m in STANDBY_CHOICES {
                        ui.selectable_value(&mut s.standby_after_min, m, label(m));
                    }
                })
                .response
                .on_hover_text(
                    "This long after the last app stops recording from the cable, the phone turns \
                     its microphone off and sleeps. It resumes within about a second when an app \
                     starts recording.",
                );
        });
    }

    fn app_section(&mut self, ui: &mut egui::Ui, s: &Settings) {
        ui.horizontal(|ui| {
            let mut autostart = s.autostart;
            if ui
                .checkbox(&mut autostart, "Start with Windows (in the tray)")
                .changed()
            {
                self.autostart_error = self
                    .ctl
                    .set_autostart(autostart)
                    .err()
                    .map(|e| format!("{e:#}"));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button("Quit MicDroid")
                    .on_hover_text("Stop streaming and remove the tray icon")
                    .clicked()
                {
                    self.ctl.quit();
                }
            });
        });
        if let Some(e) = &self.autostart_error {
            ui.colored_label(RED, e);
        }
        ui.weak("Closing this window keeps MicDroid running in the tray (bottom-right). Use Quit to stop it.");
    }
}

fn status_grid(
    ui: &mut egui::Ui,
    adb: &AdbStatus,
    phone: &PhoneStatus,
    output: &OutputStatus,
    server_err: &Option<String>,
    listen: &str,
    listeners: &Listeners,
) {
    let PhoneStatus { client, kbps, wifi_mhz, standby } = *phone;
    egui::Grid::new("status").num_columns(3).spacing([8.0, 6.0]).show(ui, |ui| {
        let (ok, text) = match adb {
            AdbStatus::Starting => (None, "starting...".to_string()),
            AdbStatus::NotFound => (Some(false), "adb.exe not found".to_string()),
            AdbStatus::NoDevice => {
                (Some(false), "no device - plug in phone, enable USB debugging".to_string())
            }
            AdbStatus::Unauthorized(s) => (None, format!("accept the prompt on the phone ({s})")),
            AdbStatus::Tunneled(d) => (Some(true), format!("tunnel ready ({})", d.join(", "))),
            AdbStatus::Error(e) => (Some(false), e.clone()),
        };
        status_dot(ui, ok);
        ui.label("ADB");
        ui.label(text);
        ui.end_row();

        let (ok, text) = if let Some(e) = server_err {
            (Some(false), e.clone())
        } else if let (true, Some(c)) = (standby, client) {
            let via = if c.transport == Transport::Wifi { "Wi-Fi" } else { "USB" };
            (None, format!("on standby ({via}): resumes when an app records from the cable"))
        } else if let Some(c) = client {
            let ch = if c.channels == 1 { "mono" } else { "stereo" };
            let via = match c.transport {
                Transport::Wifi => match band_label(wifi_mhz) {
                    Some(band) => format!("Wi-Fi {band} ({}, {})", c.name, c.addr),
                    None => format!("Wi-Fi ({}, {})", c.name, c.addr),
                },
                _ => "USB".to_string(),
            };
            (Some(true), format!("{via} - {} Hz {ch} - {kbps:.0} KB/s", c.sample_rate))
        } else {
            (None, format!("waiting on {listen} - press Start in the app"))
        };
        status_dot(ui, ok);
        ui.label("Phone");
        ui.label(text);
        ui.end_row();

        let (ok, text) = match output {
            OutputStatus::Closed => (None, "opening...".to_string()),
            OutputStatus::Running { device, sample_rate, channels } => {
                let ok = if device.contains(audio::PREFERRED_DEVICE) { Some(true) } else { None };
                (ok, format!("{device} - {sample_rate} Hz - {channels} ch"))
            }
            OutputStatus::Error(e) => (Some(false), e.clone()),
        };
        status_dot(ui, ok);
        ui.label("Output");
        ui.label(text);
        if let Listeners::Known { apps, .. } = listeners {
            ui.end_row();
            let text = if apps.is_empty() { "no app".to_string() } else { apps.join(", ") };
            status_dot(ui, Some(!apps.is_empty()));
            ui.label("Recording")
                .on_hover_text("Apps recording from the cable's output (e.g. Discord, OBS). With none for a while, the phone goes on standby.");
            ui.label(text);
        }
        ui.end_row();
    });
}

/// Phones allowed to connect over Wi-Fi, with a Remove button each.
fn paired_phones(ui: &mut egui::Ui, pairings: &crate::pairing::Pairings) {
    ui.label(egui::RichText::new("Paired phones").strong());
    let list = pairings.list();
    if list.is_empty() {
        ui.weak(
            "None yet. Connect the phone once with a USB cable and press Start in the app: it pairs \
             automatically. Only paired phones can connect over Wi-Fi, and their audio is encrypted.",
        );
        return;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    egui::Grid::new("paired").num_columns(3).spacing([12.0, 4.0]).show(ui, |ui| {
        for d in &list {
            ui.label(&d.name);
            ui.weak(last_seen_text(d.last_seen, now));
            if ui
                .small_button("Remove")
                .on_hover_text("This phone can no longer connect over Wi-Fi until it pairs again over USB.")
                .clicked()
            {
                pairings.remove(&d.id);
            }
            ui.end_row();
        }
    });
    ui.weak("To pair another phone, connect it once with a USB cable and press Start in the app.");
}

fn last_seen_text(last_seen: u64, now: u64) -> String {
    if last_seen == 0 {
        return "not used over Wi-Fi yet".into();
    }
    let ago = now.saturating_sub(last_seen);
    match ago {
        0..=119 => "on Wi-Fi just now".into(),
        120..=7199 => format!("on Wi-Fi {} min ago", ago / 60),
        7200..=172_799 => format!("on Wi-Fi {} h ago", ago / 3600),
        _ => format!("on Wi-Fi {} days ago", ago / 86_400),
    }
}

/// The connected phone as shown in the status grid.
#[derive(Clone, Copy)]
struct PhoneStatus<'a> {
    client: &'a Option<crate::state::ClientInfo>,
    kbps: f32,
    /// Frequency (MHz) of the phone's Wi-Fi link, 0 if unknown.
    wifi_mhz: u32,
    /// The phone was put on standby.
    standby: bool,
}

/// "2.4 GHz" / "5 GHz" / "6 GHz" for a Wi-Fi channel frequency.
fn band_label(mhz: u32) -> Option<&'static str> {
    match mhz {
        0 => None,
        1..=2999 => Some("2.4 GHz"),
        3000..=5924 => Some("5 GHz"),
        _ => Some("6 GHz"),
    }
}

fn processing_section(ui: &mut egui::Ui, s: &mut Settings, gate_open: bool, reduction_db: f32) {
    ui.label(egui::RichText::new("Processing").strong());
    ui.weak("Both are off by default and use no CPU or memory while off.");
    ui.add_space(4.0);

    // Noise gate
    ui.horizontal(|ui| {
        ui.checkbox(&mut s.gate_enabled, "Noise gate")
            .on_hover_text("Silences the mic while your level stays below the threshold (background hum, keyboard, fans).");
        if s.gate_enabled {
            let (c, t) = if gate_open { (GREEN, "open") } else { (GREY, "closed") };
            ui.colored_label(c, t);
        }
    });
    ui.add_enabled_ui(s.gate_enabled, |ui| {
        egui::Grid::new("gate").num_columns(2).show(ui, |ui| {
            ui.label("    Threshold");
            ui.add(egui::Slider::new(&mut s.gate_threshold_db, -80.0..=-10.0).suffix(" dB"))
                .on_hover_text("Blue line on the Input meter. Set it just above your background noise.");
            ui.end_row();
        });
    });

    ui.add_space(6.0);

    // Hard limiter
    ui.horizontal(|ui| {
        ui.checkbox(&mut s.limiter_enabled, "Hard limiter").on_hover_text(format!(
            "Boosts quiet speech and never lets the output exceed Maximum amplitude. Adds {LIMITER_LOOKAHEAD_MS:.0} ms of latency while on."
        ));
        if s.limiter_enabled {
            let c = if reduction_db > 6.0 { AMBER } else { ui.visuals().text_color() };
            ui.colored_label(c, format!("reduction {reduction_db:.1} dB"));
        }
    });
    ui.add_enabled_ui(s.limiter_enabled, |ui| {
        egui::Grid::new("limiter").num_columns(2).show(ui, |ui| {
            ui.label("    Input boost");
            ui.add(egui::Slider::new(&mut s.limiter_boost_db, 0.0..=24.0).suffix(" dB"));
            ui.end_row();
            ui.label("    Maximum amplitude");
            ui.add(egui::Slider::new(&mut s.limiter_ceiling_db, -20.0..=0.0).suffix(" dB"))
                .on_hover_text("Blue line on the Output meter.");
            ui.end_row();
            ui.label("    Release");
            ui.add(
                egui::Slider::new(&mut s.limiter_release_ms, 10.0..=500.0)
                    .suffix(" ms")
                    .logarithmic(true),
            );
            ui.end_row();
        });
    });
}

fn latency_section(ui: &mut egui::Ui, s: &mut Settings) {
    ui.horizontal(|ui| {
        ui.label("Latency");
        egui::ComboBox::from_id_salt("preset")
            .selected_text(s.latency_preset.label())
            .show_ui(ui, |ui| {
                for p in Preset::ALL {
                    ui.selectable_value(&mut s.latency_preset, p, p.label())
                        .on_hover_text(p.hint());
                }
            });
        ui.weak(s.latency_preset.hint());
    });
    if s.latency_preset == Preset::Custom {
        egui::Grid::new("custom_latency").num_columns(2).show(ui, |ui| {
            ui.label("    Minimum buffer");
            ui.add(egui::Slider::new(&mut s.target_ms, 10.0..=300.0).suffix(" ms"));
            ui.end_row();
            ui.label("    Redundant packets");
            ui.checkbox(&mut s.redundancy, "send every frame twice (Wi-Fi)")
                .on_hover_text("Doubles the bandwidth; a single lost packet is then fully restored.");
            ui.end_row();
        });
    }
}
