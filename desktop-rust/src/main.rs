#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod adb;
mod audio;
mod controller;
mod crypto;
mod drain;
mod dsp;
mod icon_draw;
mod latency;
#[cfg(windows)]
mod listeners;
mod measure;
mod net;
mod pairing;
mod pipeline;
mod playout;
mod proto;
mod resample;
mod server;
mod settings;
mod state;
#[cfg(windows)]
mod tray;
mod ui;
#[cfg(windows)]
mod win;

use std::sync::{mpsc, Arc, Mutex};

use ringbuf::traits::Split;
use ringbuf::HeapRb;

use controller::Controller;
use settings::Settings;
use state::Shared;

/// Ring capacity in seconds at the max supported input rate.
const RING_SECONDS: f32 = 0.5;
const MAX_INPUT_RATE: usize = 192_000;

fn init_logging() {
    let mut b = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    // Release builds have no console (windows_subsystem), so log to a file
    // that users can attach to bug reports.
    if !cfg!(debug_assertions) {
        if let Some(dir) = settings::data_dir() {
            let _ = std::fs::create_dir_all(&dir);
            if let Ok(f) = std::fs::File::create(dir.join("micdroid.log")) {
                b.target(env_logger::Target::Pipe(Box::new(f)));
            }
        }
    }
    b.init();
}

fn main() {
    // `--background`: started by Windows at logon; stay in the tray.
    let background = std::env::args().any(|a| a == "--background");

    #[cfg(windows)]
    let instance = match win::acquire_instance() {
        Some(g) => Arc::new(g),
        None => {
            // Already running: bring that one up instead (unless this is the
            // logon autostart, which should just go away quietly).
            if !background {
                win::signal_existing_instance();
            }
            return;
        }
    };

    settings::migrate_legacy_data_dir();
    init_logging();
    log::info!("MicDroid {} starting (background: {background})", env!("CARGO_PKG_VERSION"));

    // --- audio engine: runs for the whole lifetime of the process
    let settings = Settings::load();
    let shared = Arc::new(Shared::new(pairing::Pairings::load()));
    settings.apply(&shared);
    let rb = HeapRb::<f32>::new((MAX_INPUT_RATE as f32 * RING_SECONDS) as usize);
    let (prod, cons) = rb.split();
    server::spawn(shared.clone(), Arc::new(Mutex::new(prod)));
    adb::spawn(shared.clone());
    #[cfg(windows)]
    listeners::spawn(shared.clone());
    let audio_tx = audio::spawn(shared.clone(), cons, settings.device.clone());

    let (open_tx, open_rx) = mpsc::channel::<()>();
    let ctl = Arc::new(Controller::new(shared, settings, audio_tx, open_tx));

    // Debug builds live in target\debug; don't point the logon entry there.
    if !cfg!(debug_assertions) {
        ctl.sync_autostart();
    }

    #[cfg(windows)]
    {
        tray::spawn(ctl.clone());
        win::listen_for_show_requests(instance, ctl.clone());
    }

    if !background {
        ctl.request_open();
    }

    // The main thread owns the on-demand window. eframe reuses its event
    // loop, so the window can be opened and closed any number of times.
    while open_rx.recv().is_ok() {
        while open_rx.try_recv().is_ok() {} // coalesce repeated clicks
        if let Err(e) = ui::run(ctl.clone()) {
            log::error!("window error: {e}");
        }
        ctl.window.store(0, std::sync::atomic::Ordering::Release);
        ctl.save();
        log::info!("window closed, still running in the tray");
        #[cfg(not(windows))]
        break; // no tray: closing the window quits
    }
}
