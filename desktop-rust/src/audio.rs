//! Audio output: opens the selected WASAPI output device (default: VB-Cable
//! "CABLE Input") and feeds it from the ring buffer through the drift
//! resampler. The cpal stream lives on its own thread because it is !Send.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use ringbuf::traits::{Consumer, Observer};
use ringbuf::HeapCons;

use crate::latency;
use crate::resample::DriftResampler;
use crate::state::{OutputStatus, Shared};

pub const PREFERRED_DEVICE: &str = "CABLE Input";
const PREFERRED_RATE: u32 = 48_000;

pub enum AudioCmd {
    /// Open this device (None = auto: VB-Cable, else system default).
    Open(Option<String>),
}

struct Engine {
    cons: HeapCons<f32>,
    resampler: Option<DriftResampler>,
    generation: u32,
    scratch: Vec<f32>,
}

pub fn list_output_devices() -> Vec<String> {
    let host = cpal::default_host();
    match host.output_devices() {
        Ok(devs) => devs.filter_map(|d| device_name(&d)).collect(),
        Err(e) => {
            log::warn!("cannot enumerate output devices: {e}");
            Vec::new()
        }
    }
}

fn device_name(d: &cpal::Device) -> Option<String> {
    d.description().ok().map(|desc| desc.name().to_string())
}

fn find_device(want: Option<&str>) -> Result<cpal::Device> {
    let host = cpal::default_host();
    let devices: Vec<cpal::Device> = host.output_devices()?.collect();
    if let Some(name) = want {
        if let Some(d) = devices.iter().find(|d| device_name(d).as_deref() == Some(name)) {
            return Ok(d.clone());
        }
        log::warn!("device {name:?} not found, falling back to auto");
    }
    if let Some(d) = devices.iter().find(|d| {
        device_name(d)
            .map(|n| n.contains(PREFERRED_DEVICE))
            .unwrap_or(false)
    }) {
        return Ok(d.clone());
    }
    host.default_output_device()
        .ok_or_else(|| anyhow!("no output device available"))
}

pub fn spawn(shared: Arc<Shared>, cons: HeapCons<f32>, initial: Option<String>) -> Sender<AudioCmd> {
    let (tx, rx) = mpsc::channel();
    let engine = Arc::new(Mutex::new(Engine {
        cons,
        resampler: None,
        generation: u32::MAX,
        scratch: Vec::with_capacity(8192),
    }));
    std::thread::Builder::new()
        .name("audio-out".into())
        .spawn(move || audio_thread(shared, engine, rx, initial))
        .expect("spawn audio thread");
    tx
}

fn audio_thread(
    shared: Arc<Shared>,
    engine: Arc<Mutex<Engine>>,
    rx: Receiver<AudioCmd>,
    mut want: Option<String>,
) {
    let mut stream: Option<cpal::Stream> = None;
    let failed = Arc::new(AtomicBool::new(false));
    let mut retry_at = std::time::Instant::now();
    let mut next_stats = std::time::Instant::now();

    loop {
        if std::time::Instant::now() >= next_stats {
            next_stats += Duration::from_secs(5);
            if shared.input_rate.load(Ordering::Relaxed) != 0 {
                log::debug!(
                    "fill {:.1} ms, drift {:+.0} ppm, callback {}..{} frames, max gap {:.1} ms, period {:.1} ms, underruns {}, overfill skips {}, ring drops {}",
                    shared.fill_ms.get(),
                    shared.ratio_ppm.get(),
                    shared.cb_frames_min.swap(u32::MAX, Ordering::Relaxed),
                    shared.cb_frames_max.swap(0, Ordering::Relaxed),
                    shared.cb_gap_max_us.swap(0, Ordering::Relaxed) as f32 / 1000.0,
                    shared.cb_period_us.get() / 1000.0,
                    shared.underruns.load(Ordering::Relaxed),
                    shared.overfill_skips.load(Ordering::Relaxed),
                    shared.overflow_drops.load(Ordering::Relaxed),
                );
            }
        }
        if failed.swap(false, Ordering::Relaxed) {
            log::warn!("output stream failed, reopening");
            stream = None;
            retry_at = std::time::Instant::now() + Duration::from_secs(1);
        }
        if stream.is_none() && std::time::Instant::now() >= retry_at {
            match open_stream(&shared, &engine, want.as_deref(), failed.clone()) {
                Ok((s, status)) => {
                    log::info!("output: {status:?}");
                    *shared.output.lock().unwrap() = status;
                    stream = Some(s);
                }
                Err(e) => {
                    log::error!("cannot open output: {e:#}");
                    *shared.output.lock().unwrap() = OutputStatus::Error(format!("{e:#}"));
                    retry_at = std::time::Instant::now() + Duration::from_secs(2);
                }
            }
        }
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(AudioCmd::Open(name)) => {
                want = name;
                stream = None;
                *shared.output.lock().unwrap() = OutputStatus::Closed;
                retry_at = std::time::Instant::now();
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn open_stream(
    shared: &Arc<Shared>,
    engine: &Arc<Mutex<Engine>>,
    want: Option<&str>,
    failed: Arc<AtomicBool>,
) -> Result<(cpal::Stream, OutputStatus)> {
    let device = find_device(want)?;
    let name = device_name(&device).unwrap_or_else(|| "?".into());

    // Prefer 48 kHz (no resampling on VB-Cable's default), f32 if possible.
    let supported = device
        .supported_output_configs()
        .context("querying output configs")?
        .collect::<Vec<_>>();
    let pick = supported
        .iter()
        .filter(|c| c.min_sample_rate() <= PREFERRED_RATE && c.max_sample_rate() >= PREFERRED_RATE)
        .max_by_key(|c| {
            (
                c.sample_format() == SampleFormat::F32,
                c.channels() == 2,
                c.channels() <= 2,
            )
        })
        .map(|c| c.with_sample_rate(PREFERRED_RATE));
    let config = match pick {
        Some(c) => c,
        None => device.default_output_config().context("default output config")?,
    };
    let sample_format = config.sample_format();
    let stream_config: cpal::StreamConfig = config.into();
    let rate = stream_config.sample_rate;
    let channels = stream_config.channels;

    {
        // Force the engine to re-sync to the new output rate.
        let mut e = engine.lock().unwrap();
        e.resampler = None;
    }

    let stream = match sample_format {
        SampleFormat::F32 => build::<f32>(&device, &stream_config, shared, engine, failed)?,
        SampleFormat::I16 => build::<i16>(&device, &stream_config, shared, engine, failed)?,
        SampleFormat::I32 => build::<i32>(&device, &stream_config, shared, engine, failed)?,
        SampleFormat::U16 => build::<u16>(&device, &stream_config, shared, engine, failed)?,
        other => return Err(anyhow!("unsupported output sample format {other:?}")),
    };
    stream.play().context("starting output stream")?;
    Ok((
        stream,
        OutputStatus::Running {
            device: name,
            sample_rate: rate,
            channels,
        },
    ))
}

fn build<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    shared: &Arc<Shared>,
    engine: &Arc<Mutex<Engine>>,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let shared = shared.clone();
    let engine = engine.clone();
    let channels = config.channels as usize;
    let out_rate = config.sample_rate;

    let stream = device.build_output_stream(
        *config,
        move |data: &mut [T], _info: &cpal::OutputCallbackInfo| {
            let frames = data.len() / channels;
            let mut guard = match engine.try_lock() {
                Ok(g) => g,
                Err(_) => {
                    data.fill(T::from_sample(0.0f32));
                    return;
                }
            };
            let e = &mut *guard;
            e.scratch.resize(frames, 0.0);
            render(&shared, e, out_rate, frames);
            for (frame, &s) in data.chunks_exact_mut(channels).zip(e.scratch.iter()) {
                let v = T::from_sample(s);
                for out in frame.iter_mut() {
                    *out = v;
                }
            }
        },
        move |err| {
            log::error!("output stream error: {err}");
            failed.store(true, Ordering::Relaxed);
        },
        None,
    )?;
    Ok(stream)
}

/// Fill `e.scratch[..frames]` with mono samples at `out_rate`.
fn render(shared: &Shared, e: &mut Engine, out_rate: u32, frames: usize) {
    shared
        .callback_ms
        .fetch_max(frames as f32 * 1000.0 / out_rate as f32);
    let now = crate::state::mono_us();
    let prev = shared.cb_last_us.swap(now, Ordering::Relaxed);
    shared.cb_frames_min.fetch_min(frames as u32, Ordering::Relaxed);
    shared.cb_frames_max.fetch_max(frames as u32, Ordering::Relaxed);
    if prev != 0 {
        shared.cb_gap_max_us.fetch_max(now - prev, Ordering::Relaxed);
        let dt = (now - prev) as f32;
        let p = shared.cb_period_us.get();
        shared.cb_period_us.set(if p == 0.0 { dt } else { p * 0.9 + dt * 0.1 });
    }
    let in_rate = shared.input_rate.load(Ordering::Relaxed);
    let gen = shared.stream_generation.load(Ordering::Acquire);

    if gen != e.generation {
        // New connection: drop stale audio and start buffering again.
        e.generation = gen;
        e.cons.clear();
        if let Some(r) = e.resampler.as_mut() {
            r.reset();
        }
    }

    if in_rate == 0 {
        // No client. Drain anything left so a reconnect starts clean.
        e.cons.clear();
        e.scratch[..frames].fill(0.0);
        shared.fill_ms.set(0.0);
        shared.ratio_ppm.set(0.0);
        return;
    }

    let needs_new = e
        .resampler
        .as_ref()
        .map(|r| r.in_rate() != in_rate)
        .unwrap_or(true);
    if needs_new {
        let prev = e.resampler.as_ref().map(|r| (r.underruns, r.overfill_skips));
        let mut r = DriftResampler::new(in_rate, out_rate);
        if let Some((u, s)) = prev {
            r.underruns = u;
            r.overfill_skips = s;
        }
        e.resampler = Some(r);
    }
    let r = e.resampler.as_mut().unwrap();

    let target_ms = latency::current_target_ms(shared);
    shared.effective_target_ms.set(target_ms);
    let target = (target_ms as f64 * in_rate as f64 / 1000.0) as usize;
    r.process(&mut e.cons, &mut e.scratch[..frames], target);

    shared
        .fill_ms
        .set(e.cons.occupied_len() as f32 * 1000.0 / in_rate as f32);
    shared.ratio_ppm.set(r.adjust_ppm() as f32);
    shared.underruns.store(r.underruns, Ordering::Relaxed);
    shared
        .overfill_skips
        .store(r.overfill_skips, Ordering::Relaxed);
}
