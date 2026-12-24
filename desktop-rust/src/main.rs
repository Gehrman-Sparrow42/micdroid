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

/// Start a new log and keep the one of the previous run, which may hold the
/// reason why the app had to be restarted.
fn create_log(dir: &std::path::Path) -> std::io::Result<std::fs::File> {
    std::fs::create_dir_all(dir)?;
    let log = dir.join("micdroid.log");
    if log.exists() {
        let _ = std::fs::rename(&log, dir.join("micdroid.previous.log"));
    }
    std::fs::File::create(log)
}

/// Write panics to the log too: a release build has no console to show them.
fn log_panics() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        log::error!("thread {:?}: {info}", thread.name().unwrap_or("unnamed"));
        default_hook(info);
    }));
}

fn init_logging() {
    let mut b = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    // Release builds have no console (windows_subsystem), so log to a file
    // that users can attach to bug reports.
    if !cfg!(debug_assertions) {
        if let Some(dir) = settings::data_dir() {
            if let Ok(f) = create_log(&dir) {
                b.target(env_logger::Target::Pipe(Box::new(f)));
            }
        }
    }
    b.init();
    log_panics();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_log_of_the_previous_run() {
        let dir = std::env::temp_dir().join(format!("micdroid-log-test-{}", std::process::id()));
        for run in ["first", "second", "third"] {
            std::io::Write::write_all(&mut create_log(&dir).unwrap(), run.as_bytes()).unwrap();
        }
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        assert_eq!(read("micdroid.log"), "third");
        assert_eq!(read("micdroid.previous.log"), "second");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
