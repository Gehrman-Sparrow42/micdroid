//! TCP receiver: accepts the phone connection (via `adb reverse`), validates
//! the hello, converts i16 PCM to f32 and pushes it into the ring buffer.

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use ringbuf::traits::{Observer, Producer};
use ringbuf::HeapProd;

use crate::dsp::{Gate, Limiter};
use crate::state::{ClientInfo, Shared};

pub const PORT: u16 = 5000;
const HELLO_LEN: usize = 16;
const READ_TIMEOUT: Duration = Duration::from_secs(3);

pub type SharedProducer = Arc<Mutex<HeapProd<f32>>>;
type ActiveConn = Mutex<Option<(u64, TcpStream)>>;

static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy)]
pub struct Hello {
    pub version: u16,
    pub channels: u16,
    pub sample_rate: u32,
    pub bits: u16,
}

pub fn parse_hello(b: &[u8; HELLO_LEN]) -> Result<Hello> {
    if &b[0..4] != b"PMIC" {
        bail!("bad magic {:?}", &b[0..4]);
    }
    let h = Hello {
        version: u16::from_le_bytes([b[4], b[5]]),
        channels: u16::from_le_bytes([b[6], b[7]]),
        sample_rate: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
        bits: u16::from_le_bytes([b[12], b[13]]),
    };
    if h.version != 1 {
        bail!("unsupported protocol version {}", h.version);
    }
    if h.bits != 16 {
        bail!("unsupported bit depth {}", h.bits);
    }
    if h.channels == 0 || h.channels > 2 {
        bail!("unsupported channel count {}", h.channels);
    }
    if !(8_000..=192_000).contains(&h.sample_rate) {
        bail!("unsupported sample rate {}", h.sample_rate);
    }
    Ok(h)
}

/// Spawn the listener thread. Returns immediately.
pub fn spawn(shared: Arc<Shared>, producer: SharedProducer) {
    std::thread::Builder::new()
        .name("tcp-listener".into())
        .spawn(move || {
            let listener = loop {
                match TcpListener::bind(("127.0.0.1", PORT)) {
                    Ok(l) => break l,
                    Err(e) => {
                        let msg = format!("cannot listen on 127.0.0.1:{PORT}: {e}");
                        log::error!("{msg}");
                        *shared.server_error.lock().unwrap() = Some(msg);
                        std::thread::sleep(Duration::from_secs(2));
                    }
                }
            };
            *shared.server_error.lock().unwrap() = None;
            log::info!("listening on 127.0.0.1:{PORT}");

            // Handle of the currently active connection so a newcomer can kick it.
            let active: Arc<ActiveConn> = Arc::new(Mutex::new(None));

            for conn in listener.incoming() {
                let stream = match conn {
                    Ok(s) => s,
                    Err(e) => {
                        log::warn!("accept failed: {e}");
                        continue;
                    }
                };
                let shared = shared.clone();
                let producer = producer.clone();
                let active = active.clone();
                std::thread::Builder::new()
                    .name("tcp-client".into())
                    .spawn(move || {
                        let peer = stream
                            .peer_addr()
                            .map(|a| a.to_string())
                            .unwrap_or_else(|_| "?".into());
                        if let Err(e) = handle_client(stream, &peer, &shared, &producer, &active) {
                            log::info!("client {peer} ended: {e:#}");
                        }
                    })
                    .expect("spawn client thread");
            }
        })
        .expect("spawn listener thread");
}

fn handle_client(
    mut stream: TcpStream,
    peer: &str,
    shared: &Shared,
    producer: &SharedProducer,
    active: &ActiveConn,
) -> Result<()> {
    stream.set_nodelay(true).ok();
    stream.set_read_timeout(Some(READ_TIMEOUT))?;

    let mut hello_buf = [0u8; HELLO_LEN];
    stream
        .read_exact(&mut hello_buf)
        .context("reading hello")?;
    let hello = match parse_hello(&hello_buf) {
        Ok(h) => h,
        Err(e) => {
            let _ = stream.write_all(b"PMER");
            return Err(e);
        }
    };

    // Kick the previous client (its read() fails, it drops the producer lock).
    let my_id = NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed);
    {
        let mut a = active.lock().unwrap();
        if let Some((_, old)) = a.take() {
            let _ = old.shutdown(Shutdown::Both);
        }
        *a = stream.try_clone().ok().map(|s| (my_id, s));
    }
    let mut prod = producer.lock().unwrap();

    stream.write_all(b"PMOK").context("sending ack")?;
    log::info!(
        "client {peer} connected: {} Hz, {} ch, {} bit",
        hello.sample_rate, hello.channels, hello.bits
    );

    shared.input_rate.store(hello.sample_rate, Ordering::Relaxed);
    shared.stream_generation.fetch_add(1, Ordering::Release);
    *shared.client.lock().unwrap() = Some(ClientInfo {
        sample_rate: hello.sample_rate,
        channels: hello.channels,
    });

    let result = receive_loop(&mut stream, hello, shared, &mut prod);

    *shared.client.lock().unwrap() = None;
    shared.input_rate.store(0, Ordering::Relaxed);
    {
        let mut a = active.lock().unwrap();
        if a.as_ref().is_some_and(|(id, _)| *id == my_id) {
            *a = None;
        }
    }
    result
}

fn receive_loop(
    stream: &mut TcpStream,
    hello: Hello,
    shared: &Shared,
    prod: &mut HeapProd<f32>,
) -> Result<()> {
    let ch = hello.channels as usize;
    let frame_bytes = 2 * ch;
    let mut buf = vec![0u8; 8192];
    let mut pending = 0usize; // bytes of a partial frame kept at buf[0..pending]
    let mut mono: Vec<f32> = Vec::with_capacity(4096);
    // Optional processors: allocated only while switched on.
    let mut gate: Option<Gate> = None;
    let mut limiter: Option<Limiter> = None;
    // Arrival-timing diagnostics (debug log every 5 s).
    let mut win_start = Instant::now();
    let mut last_rx: Option<Instant> = None;
    let mut max_gap = Duration::ZERO;
    let mut prev_window_gap = Duration::ZERO;
    let mut win_bytes = 0usize;
    shared.arrival_gap_ms.set(0.0);

    loop {
        let n = match stream.read(&mut buf[pending..]) {
            Ok(0) => bail!("peer closed"),
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                bail!("no data for {READ_TIMEOUT:?}")
            }
            Err(e) => return Err(e.into()),
        };
        shared
            .bytes_received
            .fetch_add(n as u64, Ordering::Relaxed);
        let now = Instant::now();
        if let Some(prev) = last_rx {
            max_gap = max_gap.max(now - prev);
        }
        last_rx = Some(now);
        win_bytes += n;
        shared
            .arrival_gap_ms
            .set(max_gap.max(prev_window_gap).as_secs_f32() * 1000.0);
        if now - win_start >= Duration::from_secs(5) {
            let secs = (now - win_start).as_secs_f64();
            log::debug!(
                "rx: {:.0} frames/s, max gap {} ms",
                win_bytes as f64 / frame_bytes as f64 / secs,
                max_gap.as_millis()
            );
            win_start = now;
            win_bytes = 0;
            prev_window_gap = max_gap;
            max_gap = Duration::ZERO;
        }
        let avail = pending + n;
        let whole = avail / frame_bytes * frame_bytes;

        let gain = shared.gain.get();
        let muted = shared.muted.load(Ordering::Relaxed);
        let rate = hello.sample_rate;

        let gate_threshold = shared.gate_threshold.get();
        if shared.gate_enabled.load(Ordering::Relaxed) {
            gate.get_or_insert_with(|| Gate::new(rate));
        } else {
            gate = None;
        }
        let boost = shared.limiter_boost.get();
        let ceiling_db = shared.limiter_ceiling_db.get();
        let release_ms = shared.limiter_release_ms.get();
        if shared.limiter_enabled.load(Ordering::Relaxed) {
            limiter
                .get_or_insert_with(|| Limiter::new(rate, ceiling_db, release_ms))
                .set_params(ceiling_db, release_ms);
        } else {
            limiter = None;
        }

        let mut in_peak = 0f32;
        let mut out_peak = 0f32;
        mono.clear();
        for frame in buf[..whole].chunks_exact(frame_bytes) {
            let mut s = 0f32;
            for c in 0..ch {
                s += i16::from_le_bytes([frame[2 * c], frame[2 * c + 1]]) as f32;
            }
            let mut v = s / ch as f32 / 32768.0 * gain;
            in_peak = in_peak.max(v.abs());
            if let Some(g) = gate.as_mut() {
                v = g.process(v, gate_threshold);
            }
            if let Some(l) = limiter.as_mut() {
                v = l.process(v * boost);
            }
            let v = v.clamp(-1.0, 1.0);
            out_peak = out_peak.max(v.abs());
            mono.push(if muted { 0.0 } else { v });
        }
        shared.level_peak.fetch_max(in_peak.min(1.0));
        shared.out_peak.fetch_max(out_peak);
        match limiter.as_mut() {
            Some(l) => shared.limiter_reduction_db.fetch_max(l.take_reduction_db().max(0.0)),
            None => shared.limiter_reduction_db.set(0.0),
        }
        shared
            .gate_open
            .store(gate.as_ref().is_some_and(Gate::is_open), Ordering::Relaxed);

        let free = prod.vacant_len();
        let take = mono.len().min(free);
        prod.push_slice(&mono[..take]);
        if take < mono.len() {
            shared
                .overflow_drops
                .fetch_add((mono.len() - take) as u64, Ordering::Relaxed);
        }

        // Move the partial frame tail to the front.
        buf.copy_within(whole..avail, 0);
        pending = avail - whole;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello(v: u16, ch: u16, rate: u32, bits: u16) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[0..4].copy_from_slice(b"PMIC");
        b[4..6].copy_from_slice(&v.to_le_bytes());
        b[6..8].copy_from_slice(&ch.to_le_bytes());
        b[8..12].copy_from_slice(&rate.to_le_bytes());
        b[12..14].copy_from_slice(&bits.to_le_bytes());
        b
    }

    #[test]
    fn parses_valid_hello() {
        let h = parse_hello(&hello(1, 1, 48000, 16)).unwrap();
        assert_eq!(h.sample_rate, 48000);
        assert_eq!(h.channels, 1);
    }

    #[test]
    fn rejects_bad_hello() {
        assert!(parse_hello(&hello(2, 1, 48000, 16)).is_err());
        assert!(parse_hello(&hello(1, 1, 48000, 24)).is_err());
        assert!(parse_hello(&hello(1, 0, 48000, 16)).is_err());
        let mut b = hello(1, 1, 48000, 16);
        b[0] = b'X';
        assert!(parse_hello(&b).is_err());
    }
}
