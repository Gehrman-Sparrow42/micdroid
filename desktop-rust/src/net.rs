//! Protocol v2 sessions (Wi-Fi): control over TCP, audio over UDP.
//!
//! The TCP listener in `server.rs` hands connections that start with `PMC2`
//! to `handle_session`. A single UDP thread receives all audio datagrams and
//! routes them to the active session by `session_id`.

use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, ensure, Context, Result};
use ringbuf::traits::Observer;
use ringbuf::HeapProd;

use crate::crypto::{self, AudioCipher, ReplayWindow, Role};
use crate::latency::{self, Preset, Transport};
use crate::drain::QuietDrain;
use crate::measure::{ClockSync, Histogram, Window};
use crate::pipeline::Pipeline;
use crate::playout::Playout;
use crate::proto::{self, AudioHeader, Msg, StreamConfig, CODEC_PCM16, FLAG_ENCRYPTED, HEADER_LEN, TYPE_AUDIO};
use crate::server::contain_panic;
use crate::state::{ClientInfo, SessionStart, Shared};

/// Control link is considered dead after this long without any message
/// (the phone answers a ping every second).
const CONTROL_TIMEOUT: Duration = Duration::from_secs(3);
/// On standby the phone sleeps: ping rarely, and allow a long silence.
const STANDBY_PING: Duration = Duration::from_secs(20);
const STANDBY_CONTROL_TIMEOUT: Duration = Duration::from_secs(65);
/// After `resume`, how long to wait for the phone to close the session.
const RESUME_GRACE: Duration = Duration::from_secs(3);
const TICK: Duration = Duration::from_secs(1);
/// How long before the next output callback the concealment decision is made.
const DECISION_LEAD_US: u64 = 2_000;
const MARGIN_SAMPLES: usize = 48;
/// The target may fall only as fast as the buffer can follow: it is held up
/// so the buffer stays within `FILL_PER_TARGET` x target, well under the
/// overfill limit (3 x target + 20 ms) whose skip is audible. The buffer
/// follows by dropping quiet frames (`QuietDrain`) or, during continuous
/// sound, through the drift correction (~5 ms/s).
const FILL_PER_TARGET: f32 = 2.5;
/// Quiet frames are dropped only while the buffer is this far above target.
const DRAIN_MARGIN_MS: f32 = 10.0;
/// How often the whole-session gap/latency summary is logged.
const SUMMARY_EVERY: Duration = Duration::from_secs(60);
/// Window for the live (UI) gap and latency values.
const LIVE_WINDOW_SECS: f64 = 10.0;

/// Packet gap and latency statistics of one Wi-Fi session: whole-session
/// histograms for the log (the acceptance test reads p99 / max from there)
/// and short windows for the UI.
struct NetMeter {
    clock: ClockSync,
    gaps: Histogram,
    delays: Histogram,
    /// End-to-end latency estimate, sampled once a second.
    latencies: Histogram,
    gap_live: Window,
    delay_live: Window,
    fill_live: Window,
    last_arrival: Option<Instant>,
    /// When the last ping was sent (to see whether long gaps follow it).
    last_ping: Option<Instant>,
}

impl NetMeter {
    fn new(rate: u32) -> Self {
        Self {
            clock: ClockSync::new(rate),
            gaps: Histogram::new(),
            delays: Histogram::new(),
            latencies: Histogram::new(),
            gap_live: Window::new(LIVE_WINDOW_SECS),
            delay_live: Window::new(LIVE_WINDOW_SECS),
            fill_live: Window::new(LIVE_WINDOW_SECS),
            last_arrival: None,
            last_ping: None,
        }
    }

    fn on_packet(&mut self, start: Instant, sample_index: u32, arrival: Instant, fill_ms: f32) {
        let t = arrival.saturating_duration_since(start);
        let t_s = t.as_secs_f64();
        if let Some(prev) = self.last_arrival {
            if arrival > prev {
                let gap = arrival.duration_since(prev).as_secs_f32() * 1000.0;
                self.gaps.add(gap);
                self.gap_live.add(t_s, gap);
                if gap > 40.0 {
                    let since_ping = self.last_ping.map(|p| prev.saturating_duration_since(p).as_millis());
                    log::debug!("wifi gap {gap:.0} ms, started {since_ping:?} ms after the last ping");
                }
            }
        }
        self.last_arrival = Some(self.last_arrival.map_or(arrival, |p| p.max(arrival)));
        if let Some(cap) = self.clock.capture_time_us(sample_index) {
            // From capture of the frame's first sample to its arrival here
            // (includes the 10 ms frame, the phone's send path and the network).
            let d = (t.as_micros() as i64 - cap) as f32 / 1000.0;
            self.delays.add(d);
            self.delay_live.add(t_s, d);
        }
        self.fill_live.add(t_s, fill_ms);
    }

    /// Estimated capture-to-output latency (ms): one-way delay, plus the
    /// time spent in the ring buffer (its level right after a callback plus
    /// half a period on average), plus one period in the output device.
    /// Excludes the phone's microphone path and VB-Cable's own buffer.
    fn latency_ms(&self, cb_period_ms: f32) -> Option<f32> {
        let delay = self.delay_live.median()?;
        let fill = self.fill_live.median().unwrap_or(0.0);
        Some(delay + fill + cb_period_ms * 1.5)
    }

    /// `frames`: 10 ms frames played so far (received + concealed).
    fn log_summary(&self, elapsed: Duration, what: &str, playout: &Playout, frames: u64, drained: u64, underruns: u64) {
        let s = &playout.stats;
        if self.gaps.count() == 0 {
            return;
        }
        let g = &self.gaps;
        let d = &self.delays;
        let delay = if d.count() > 0 {
            format!(
                "one-way delay median {:.0} / p95 {:.0} / p99 {:.0} / max {:.0} ms",
                d.percentile_ms(0.5),
                d.percentile_ms(0.95),
                d.percentile_ms(0.99),
                d.max_ms()
            )
        } else {
            "one-way delay unknown (phone sends no clock)".into()
        };
        let l = &self.latencies;
        let latency = if l.count() > 0 {
            format!(
                "latency estimate median {:.0} / p95 {:.0} / max {:.0} ms",
                l.percentile_ms(0.5),
                l.percentile_ms(0.95),
                l.max_ms()
            )
        } else {
            "latency estimate unknown".into()
        };
        log::info!(
            "wifi {what} after {:.0} s: packet gap p99 {:.0} ms, max {:.0} ms, {} gaps > 40 ms; {delay}; {latency}; \
             concealed {} of {frames} frames ({:.2} %, {} while stalled), recovered {}, late {}, stalls in the last minute {}, quiet frames dropped {drained}, output underruns since app start {underruns}",
            elapsed.as_secs_f32(),
            g.percentile_ms(0.99),
            g.max_ms(),
            g.count_above(40.0),
            s.concealed,
            s.concealed as f64 * 100.0 / frames.max(1) as f64,
            s.expanded,
            s.recovered,
            s.late,
            playout.jitter.recent_stalls(),
        );
    }
}

/// Time (`mono_us`) just before the next output callback, or None while
/// the output is not running.
fn decision_point_us(shared: &Shared) -> Option<u64> {
    let last = shared.cb_last_us.load(Ordering::Relaxed);
    let period = shared.cb_period_us.get() as u64;
    if last == 0 || period == 0 {
        return None;
    }
    let now = crate::state::mono_us();
    let mut next = last + period;
    while next + period / 2 < now {
        next += period; // callbacks are late or the clock read raced one
    }
    Some(next.saturating_sub(DECISION_LEAD_US))
}

pub enum Event {
    Packet {
        seq: u32,
        sample_index: u32,
        primary: Vec<u8>,
        redundant: Option<Vec<u8>>,
        arrival: Instant,
        from: SocketAddr,
    },
    Control(Msg),
    ControlClosed(String),
}

/// The active v2 session as the UDP thread sees it.
struct Route {
    id: u32,
    tx: Sender<Event>,
    cipher: AudioCipher,
    replay: ReplayWindow,
}

/// Where the UDP thread delivers packets: the active v2 session.
#[derive(Default)]
pub struct UdpRoute(Mutex<Option<Route>>);

impl UdpRoute {
    fn set(&self, id: u32, tx: Sender<Event>, cipher: AudioCipher) {
        *self.0.lock().unwrap() = Some(Route { id, tx, cipher, replay: ReplayWindow::default() });
    }

    fn clear(&self, id: u32) {
        let mut r = self.0.lock().unwrap();
        if r.as_ref().is_some_and(|r| r.id == id) {
            *r = None;
        }
    }

    /// Authenticate, decrypt and forward one datagram. Err says why it was
    /// dropped: wrong session, not encrypted, forged/corrupt, or replayed.
    fn deliver(&self, buf: &mut [u8], arrival: Instant, from: SocketAddr) -> Result<()> {
        let h = AudioHeader::parse(buf)?;
        let mut guard = self.0.lock().unwrap();
        let route = guard
            .as_mut()
            .filter(|r| r.id == h.session_id)
            .ok_or_else(|| anyhow!("no session {:08x}", h.session_id))?;
        ensure!(h.flags & FLAG_ENCRYPTED != 0, "unencrypted packet");
        let (head, body) = buf.split_at_mut(HEADER_LEN);
        let n = route.cipher.open(h.session_id, h.seq, head, body)?;
        // Only authentic packets may move the window.
        ensure!(route.replay.accept(h.seq), "replayed or too old (seq {})", h.seq);
        if h.kind != TYPE_AUDIO || h.codec != CODEC_PCM16 {
            return Ok(());
        }
        let pkt = proto::parse_audio_body(h, &body[..n])?;
        let ev = Event::Packet {
            seq: h.seq,
            sample_index: h.sample_index,
            primary: pkt.primary.to_vec(),
            redundant: pkt.redundant.map(<[u8]>::to_vec),
            arrival,
            from,
        };
        route.tx.send(ev).map_err(|_| anyhow!("session ended"))
    }
}

/// Bind address for the network-facing sockets: all interfaces when Wi-Fi
/// is allowed, loopback only otherwise (USB tunnel and local tests).
pub fn bind_ip(shared: &Shared) -> [u8; 4] {
    if shared.wifi_enabled.load(Ordering::Relaxed) {
        [0, 0, 0, 0]
    } else {
        [127, 0, 0, 1]
    }
}

/// Spawn the UDP receiver thread. It re-binds when the Wi-Fi setting changes.
pub fn spawn_udp(shared: Arc<Shared>, route: Arc<UdpRoute>) {
    std::thread::Builder::new()
        .name("udp-rx".into())
        .spawn(move || {
            let mut buf = vec![0u8; 2048];
            loop {
                let ip = bind_ip(&shared);
                let sock = match UdpSocket::bind((std::net::Ipv4Addr::from(ip), proto::UDP_PORT)) {
                    Ok(s) => s,
                    Err(e) => {
                        let msg = format!("cannot bind UDP {}:{}: {e}", fmt_ip(ip), proto::UDP_PORT);
                        log::error!("{msg}");
                        *shared.udp_error.lock().unwrap() = Some(msg);
                        std::thread::sleep(Duration::from_secs(2));
                        continue;
                    }
                };
                *shared.udp_error.lock().unwrap() = None;
                log::info!("UDP audio on {}:{}", fmt_ip(ip), proto::UDP_PORT);
                sock.set_read_timeout(Some(Duration::from_millis(200))).ok();
                while bind_ip(&shared) == ip {
                    let (n, from) = match sock.recv_from(&mut buf) {
                        Ok(x) => x,
                        Err(_) => continue, // timeout (or ICMP noise on Windows)
                    };
                    let arrival = Instant::now();
                    shared.bytes_received.fetch_add(n as u64, Ordering::Relaxed);
                    if buf[..n].starts_with(proto::MAGIC_DISCOVER) {
                        answer_discovery(&sock, &buf[4..n], from, &shared);
                        continue;
                    }
                    if let Err(e) = route.deliver(&mut buf[..n], arrival, from) {
                        log::debug!("dropped datagram from {from}: {e:#}");
                        shared.udp_rejected.fetch_add(1, Ordering::Relaxed);
                    }
                }
                log::info!("Wi-Fi setting changed, re-binding UDP");
            }
        })
        .expect("spawn udp thread");
}

/// Tell a phone looking for PC apps (a `PMD2` broadcast) who we are.
fn answer_discovery(sock: &UdpSocket, body: &[u8], from: SocketAddr, shared: &Shared) {
    // Local network only: never tell the internet (or act as a reflector).
    let local = match from.ip() {
        std::net::IpAddr::V4(ip) => ip.is_private() || ip.is_link_local() || ip.is_loopback(),
        std::net::IpAddr::V6(_) => false,
    };
    if !local {
        return;
    }
    let is_discover = serde_json::from_slice::<serde_json::Value>(body)
        .is_ok_and(|v| v.get("t").and_then(|t| t.as_str()) == Some("discover"));
    if !is_discover {
        return;
    }
    let reply = serde_json::json!({ "t": "here", "pc_id": shared.pairings.pc_id(), "pc_name": pc_name() });
    let mut out = proto::MAGIC_DISCOVER.to_vec();
    out.extend_from_slice(reply.to_string().as_bytes());
    match sock.send_to(&out, from) {
        Ok(_) => log::debug!("answered discovery from {from}"),
        Err(e) => log::debug!("cannot answer discovery from {from}: {e}"),
    }
}

/// The PC's LAN address (the interface of the default route). Connecting a
/// UDP socket only selects a route; nothing is sent.
pub fn primary_ipv4() -> Option<std::net::Ipv4Addr> {
    let s = UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    s.connect(("192.0.2.1", 9)).ok()?;
    match s.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) if !ip.is_unspecified() && !ip.is_loopback() => Some(ip),
        _ => None,
    }
}

/// Raise the Windows timer resolution to 1 ms while a Wi-Fi session runs, so
/// short waits (concealment decisions) are not rounded up to ~15.6 ms.
struct HighResTimer;

impl HighResTimer {
    fn new() -> Self {
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::Media::timeBeginPeriod(1);
        }
        HighResTimer
    }
}

impl Drop for HighResTimer {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::Media::timeEndPeriod(1);
        }
    }
}

pub fn fmt_ip(ip: [u8; 4]) -> String {
    format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

pub fn stream_config(shared: &Shared) -> StreamConfig {
    let preset = Preset::from_u8(shared.preset.load(Ordering::Relaxed));
    StreamConfig {
        codec: "pcm16".into(),
        frame_ms: 10,
        redundancy: latency::redundancy(preset, shared.redundancy_custom.load(Ordering::Relaxed)),
    }
}

/// Read and validate the phone's hello (the `PMC2` magic was already read).
/// A phone that passed the v2 handshake.
pub struct Accepted {
    device_id: String,
    device_name: String,
    rate: u32,
    audio_key: [u8; 16],
    /// The PC's MAC for the welcome message.
    pc_mac: String,
    on_standby: bool,
}

pub fn pc_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into())
}

/// Send a reject and return it as the error that ends the connection.
fn reject(stream: &mut TcpStream, code: Option<&str>, reason: impl Into<String>) -> anyhow::Error {
    let reason = reason.into();
    let _ = proto::write_msg(stream, &Msg::Reject { reason: reason.clone(), code: code.map(str::to_string) });
    anyhow!("rejected: {reason}")
}

/// Handle the first v2 message. A `hello` from a paired phone runs the
/// mutual authentication and returns the session to start; a `pair_request`
/// (USB tunnel only) is answered here and returns None.
pub fn handshake(stream: &mut TcpStream, peer: SocketAddr, shared: &Shared) -> Result<Option<Accepted>> {
    let (v, device_name, rate, channels, codecs, device_id, nonce_c, on_standby) =
        match proto::read_msg(stream).context("reading hello")? {
            Msg::PairRequest { device_id, device_name } => {
                pair(stream, peer, shared, &device_id, &device_name)?;
                return Ok(None);
            }
            Msg::Hello { v, device_name, rate, channels, codecs, device_id, nonce_c, standby } => {
                (v, device_name, rate, channels, codecs, device_id, nonce_c, standby)
            }
            other => return Err(reject(stream, None, format!("expected hello, got {other:?}"))),
        };
    if v != 2 {
        return Err(reject(stream, None, format!("unsupported protocol version {v}")));
    }
    if channels != 1 {
        return Err(reject(stream, None, format!("unsupported channel count {channels}")));
    }
    if !(8_000..=192_000).contains(&rate) {
        return Err(reject(stream, None, format!("unsupported sample rate {rate}")));
    }
    if !codecs.iter().any(|c| c == "pcm16") {
        return Err(reject(stream, None, format!("no common codec (phone offers {codecs:?})")));
    }
    let (Some(device_id), Some(nonce_c)) = (device_id, nonce_c) else {
        return Err(reject(stream, Some("update_app"), "the phone app is too old for this PC app: update it"));
    };
    if !crypto::valid_id(&device_id) {
        return Err(reject(stream, None, "bad device id"));
    }
    let nonce_c = match crypto::unb64_exact::<{ crypto::NONCE_LEN }>(&nonce_c, "nonce_c") {
        Ok(n) => n,
        Err(e) => return Err(reject(stream, None, format!("{e:#}"))),
    };
    let Some(key) = shared.pairings.key_for(&device_id) else {
        log::info!("{device_name:?} ({device_id}) at {peer} is not paired");
        return Err(reject(
            stream,
            Some("not_paired"),
            "this phone is not paired with this PC: connect it once with a USB cable to pair",
        ));
    };

    let pc_id = shared.pairings.pc_id();
    let nonce_s = crypto::random_bytes::<{ crypto::NONCE_LEN }>();
    proto::write_msg(
        stream,
        &Msg::Challenge { pc_id: pc_id.clone(), pc_name: pc_name(), nonce_s: crypto::b64(&nonce_s) },
    )?;
    let transcript = crypto::transcript(&device_id, &pc_id, &nonce_c, &nonce_s);
    let ok = match proto::read_msg(stream).context("reading auth")? {
        Msg::Auth { mac } => crypto::unb64(&mac).is_ok_and(|m| crypto::verify_mac(&key, &transcript, Role::Phone, &m)),
        _ => false,
    };
    if !ok {
        log::warn!("{device_name:?} ({device_id}) at {peer} failed authentication");
        return Err(reject(
            stream,
            Some("not_paired"),
            "authentication failed: pair the phone again by connecting it with a USB cable",
        ));
    }
    Ok(Some(Accepted {
        audio_key: crypto::audio_key(&key, &nonce_c, &nonce_s),
        pc_mac: crypto::b64(&crypto::mac(&key, &transcript, Role::Pc)),
        device_id,
        device_name,
        rate,
        on_standby,
    }))
}

/// Answer a pairing request. Only connections from this machine qualify:
/// the adb tunnel (a phone on a USB cable) or a local test tool.
fn pair(stream: &mut TcpStream, peer: SocketAddr, shared: &Shared, device_id: &str, device_name: &str) -> Result<()> {
    if !peer.ip().is_loopback() {
        return Err(reject(stream, None, "pairing is only possible over USB"));
    }
    if !crypto::valid_id(device_id) {
        return Err(reject(stream, None, "bad device id"));
    }
    let key = match shared.pairings.pair(device_id, device_name) {
        Ok(k) => k,
        Err(e) => return Err(reject(stream, None, format!("{e:#}"))),
    };
    proto::write_msg(
        stream,
        &Msg::Pair { pc_id: shared.pairings.pc_id(), pc_name: pc_name(), key: crypto::b64(&key) },
    )?;
    log::info!("paired {device_name:?} ({device_id})");
    Ok(())
}

/// Run one v2 session until the phone disconnects or is replaced.
/// The caller already validated the hello and owns the producer.
pub fn run_session(
    mut stream: TcpStream,
    peer: SocketAddr,
    accepted: Accepted,
    shared: &Shared,
    prod: &mut HeapProd<f32>,
    route: &UdpRoute,
) -> Result<()> {
    let Accepted { device_id, device_name, rate, audio_key, pc_mac, on_standby } = accepted;
    let session_id = u32::from_le_bytes(crypto::random_bytes());
    let (tx, rx) = mpsc::channel();
    route.set(session_id, tx.clone(), AudioCipher::new(&audio_key));
    let rejected_before = shared.udp_rejected.load(Ordering::Relaxed);
    let result = contain_panic(|| {
        let mut config = stream_config(shared);
        proto::write_msg(
            &mut stream,
            &Msg::Welcome {
                v: 2,
                pc_name: pc_name(),
                udp_port: proto::UDP_PORT,
                session_id,
                config: config.clone(),
                mac: pc_mac,
            },
        )?;
        shared.pairings.touch(&device_id, &device_name);
        log::info!(
            "Wi-Fi session {session_id:08x} with {device_name:?} at {peer}: {rate} Hz, redundancy {}",
            config.redundancy
        );

        shared.input_rate.store(rate, Ordering::Relaxed);
        shared.transport.store(Transport::Wifi as u8, Ordering::Relaxed);
        shared.stream_generation.fetch_add(1, Ordering::Release);
        *shared.client.lock().unwrap() = Some(ClientInfo {
            sample_rate: rate,
            channels: 1,
            transport: Transport::Wifi,
            name: device_name.clone(),
            addr: peer.ip().to_string(),
        });

        // Control reader: forwards messages into the session's event queue.
        let mut reader = stream.try_clone()?;
        reader.set_read_timeout(None)?;
        std::thread::Builder::new()
            .name("ctl-reader".into())
            .spawn(move || loop {
                match proto::read_msg(&mut reader) {
                    Ok(m) => {
                        if tx.send(Event::Control(m)).is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Event::ControlClosed(format!("{e:#}")));
                        return;
                    }
                }
            })?;

        let _timer = HighResTimer::new();
        let session = SessionStart::now(on_standby);
        session_loop(&mut stream, &rx, rate, &device_id, session, shared, prod, &mut config)
    });
    route.clear(session_id);
    let rejected = shared.udp_rejected.load(Ordering::Relaxed) - rejected_before;
    if rejected > 0 {
        log::info!("dropped {rejected} datagrams during the session (forged, replayed, or for another session)");
    }
    let _ = stream.shutdown(std::net::Shutdown::Both);
    shared.phone_standby.store(false, Ordering::Relaxed);
    *shared.client.lock().unwrap() = None;
    shared.input_rate.store(0, Ordering::Relaxed);
    shared.transport.store(Transport::None as u8, Ordering::Relaxed);
    shared.arrival_gap_ms.set(0.0);
    shared.net_latency_ms.set(0.0);
    shared.phone_wifi_mhz.store(0, Ordering::Relaxed);
    result
}

/// Nobody records from the cable: put the phone on standby (no microphone,
/// no audio, this connection kept). Ends the session once an app records
/// again, after telling the phone to resume (it reconnects at once), or when
/// the phone leaves.
fn standby(
    stream: &mut TcpStream,
    rx: &Receiver<Event>,
    session: SessionStart,
    device_id: &str,
    shared: &Shared,
) -> Result<()> {
    proto::write_msg(stream, &Msg::Standby)?;
    log::info!("no app is recording from the cable: phone on standby");
    shared.phone_standby.store(true, Ordering::Relaxed);
    let result = standby_loop(stream, rx, session, device_id, shared);
    shared.phone_standby.store(false, Ordering::Relaxed);
    result
}

fn standby_loop(
    stream: &mut TcpStream,
    rx: &Receiver<Event>,
    session: SessionStart,
    device_id: &str,
    shared: &Shared,
) -> Result<()> {
    let mut last_control = Instant::now();
    let mut next_ping = last_control + STANDBY_PING;
    let mut resumed: Option<Instant> = None;
    loop {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(Event::Control(Msg::Bye)) => {
                log::info!("phone said bye");
                return Ok(());
            }
            Ok(Event::Control(_)) => last_control = Instant::now(),
            // After `resume` the phone closing the connection is expected.
            Ok(Event::ControlClosed(_)) if resumed.is_some() => return Ok(()),
            Ok(Event::ControlClosed(e)) => bail!("control connection closed on standby: {e}"),
            Ok(Event::Packet { .. }) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => bail!("event queue closed"),
        }
        let now = Instant::now();
        if let Some(t) = resumed {
            if now - t > RESUME_GRACE {
                return Ok(());
            }
            continue;
        }
        if !shared.standby_wanted(&session) {
            log::info!("an app records from the cable again: resuming the phone");
            proto::write_msg(stream, &Msg::Resume)?;
            resumed = Some(now);
            continue;
        }
        if now - last_control > STANDBY_CONTROL_TIMEOUT {
            bail!("no reply from the phone on standby for {STANDBY_CONTROL_TIMEOUT:?}");
        }
        if !shared.pairings.contains(device_id) {
            return Err(reject(stream, Some("not_paired"), "this phone was removed from the PC's paired phones"));
        }
        if now >= next_ping {
            next_ping = now + STANDBY_PING;
            proto::write_msg(stream, &Msg::Ping { t_pc: session.at.elapsed().as_micros() as u64 })?;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn session_loop(
    stream: &mut TcpStream,
    rx: &Receiver<Event>,
    rate: u32,
    device_id: &str,
    session: SessionStart,
    shared: &Shared,
    prod: &mut HeapProd<f32>,
    config: &mut StreamConfig,
) -> Result<()> {
    if shared.standby_wanted(&session) {
        return standby(stream, rx, session, device_id, shared);
    }
    let start = session.at;
    let mut playout = Playout::new(rate);
    let mut pipeline = Pipeline::new(rate);
    let mut decoded: Vec<f32> = Vec::with_capacity(1024);
    let mut redundant: Vec<f32> = Vec::with_capacity(1024);
    let mut out: Vec<f32> = Vec::with_capacity(8192);
    let mut next_tick = start + TICK;
    let mut last_control = Instant::now();
    let mut last_peer: Option<SocketAddr> = None;
    let frame_len = (rate / 100) as u64;
    let per_ms = rate as f32 / 1000.0;
    let mut emitted: u64 = 0;
    let mut prev = (playout.stats, 0u64); // stats at the previous tick, emitted frames
    let mut rtt_ms = 0f32;
    let mut meter = NetMeter::new(rate);
    let mut drain = QuietDrain::new(frame_len as usize);
    let mut next_summary = start + SUMMARY_EVERY;
    // Concealment starts once the buffer has filled up to the target once.
    let mut primed = false;
    // Decision point already handled (us): one decision per output callback.
    let mut decided_at: Option<u64> = None;
    shared.net_jitter_ms.set(0.0);

    loop {
        let target_ms = shared.effective_target_ms.get().max(1.0);

        // Sleep until the next event, the next stats tick, or just before the
        // next output callback (the concealment decision point).
        let now = Instant::now();
        let mut wake = next_tick;
        // Once this callback's decision is made, the next one is a period
        // later; without this the loop spun (wait 0) from the decision point
        // until the callback ran, ~10-20 % of a core.
        let period_us = shared.cb_period_us.get() as u64;
        let decide_at = decision_point_us(shared).map(|at| match decided_at {
            Some(done) if at <= done => done + period_us,
            _ => at,
        });
        if primed && playout.waiting() {
            if let Some(at) = decide_at {
                let wait_us = at.saturating_sub(crate::state::mono_us());
                wake = wake.min(now + Duration::from_micros(wait_us));
            }
        }
        match rx.recv_timeout(wake.saturating_duration_since(now)) {
            Ok(Event::Packet { seq, sample_index, primary, redundant: red, arrival, from }) => {
                if last_peer != Some(from) {
                    log::info!("audio from {from}");
                    last_peer = Some(from);
                }
                proto::pcm16_to_f32(&primary, &mut decoded);
                let r = red.map(|b| {
                    proto::pcm16_to_f32(&b, &mut redundant);
                    redundant.clone()
                });
                meter.on_packet(start, sample_index, arrival, shared.fill_ms.get());
                playout.insert(seq, sample_index, decoded.clone(), r, arrival);
            }
            Ok(Event::Control(msg)) => {
                last_control = Instant::now();
                match msg {
                    Msg::Pong { t_pc, t_ph, cap_s, cap_t, f_mhz } => {
                        let mhz = f_mhz.unwrap_or(0);
                        if shared.phone_wifi_mhz.swap(mhz, Ordering::Relaxed) != mhz && mhz > 0 {
                            log::info!("phone Wi-Fi link at {mhz} MHz");
                        }
                        let now_us = start.elapsed().as_micros() as u64;
                        rtt_ms = now_us.saturating_sub(t_pc) as f32 / 1000.0;
                        shared.rtt_ms.set(rtt_ms);
                        meter.clock.on_pong(t_pc, now_us, t_ph, cap_s.zip(cap_t));
                    }
                    Msg::Bye => {
                        log::info!("phone said bye");
                        meter.log_summary(start.elapsed(), "session", &playout, emitted, drain.dropped, shared.underruns.load(Ordering::Relaxed));
                        return Ok(());
                    }
                    other => log::debug!("ignoring control message {other:?}"),
                }
            }
            Ok(Event::ControlClosed(e)) => {
                meter.log_summary(start.elapsed(), "session", &playout, emitted, drain.dropped, shared.underruns.load(Ordering::Relaxed));
                bail!("control connection closed: {e}")
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => bail!("event queue closed"),
        }

        playout.poll(&mut out);
        let fill = prod.occupied_len() + out.len();
        if !primed && fill as f32 >= target_ms * per_ms * 0.9 {
            primed = true;
        }
        if primed && decide_at.is_some_and(|at| crate::state::mono_us() >= at) {
            decided_at = decide_at;
            // The next callback is due in about DECISION_LEAD and the frame it
            // needs is late or lost: conceal it rather than let the output
            // underrun (an underrun re-buffers to the full target).
            // Use the largest callback seen: a late callback pulls two
            // periods at once (VB-Cable: 480 frames normally, up to 1056).
            let need = (shared.callback_ms.get() * per_ms) as usize + MARGIN_SAMPLES;
            while playout.waiting() && prod.occupied_len() + out.len() < need {
                playout.starve(&mut out);
            }
        }
        if !out.is_empty() {
            emitted += out.len() as u64 / frame_len;
            // Not during a stall cluster: the buffer that stretching just
            // built is what absorbs the cluster's next stall.
            if primed && !playout.jitter.stall_ongoing() {
                let keep = ((target_ms + DRAIN_MARGIN_MS) * per_ms) as usize;
                drain.apply(&mut out, prod.occupied_len().saturating_sub(keep));
            }
            pipeline.push(&out, shared, prod);
            out.clear();
        }

        let now = Instant::now();
        if now >= next_tick {
            next_tick += TICK;
            if next_tick < now {
                next_tick = now + TICK;
            }
            if now.duration_since(last_control) > CONTROL_TIMEOUT {
                meter.log_summary(start.elapsed(), "session", &playout, emitted, drain.dropped, shared.underruns.load(Ordering::Relaxed));
                bail!("no control messages for {CONTROL_TIMEOUT:?}");
            }
            if !shared.pairings.contains(device_id) {
                // Removed in the PC window: revoke now, not at the next connect.
                meter.log_summary(start.elapsed(), "session", &playout, emitted, drain.dropped, shared.underruns.load(Ordering::Relaxed));
                return Err(reject(stream, Some("not_paired"), "this phone was removed from the PC's paired phones"));
            }
            if shared.standby_wanted(&session) {
                meter.log_summary(start.elapsed(), "session", &playout, emitted, drain.dropped, shared.underruns.load(Ordering::Relaxed));
                return standby(stream, rx, session, device_id, shared);
            }
            if now >= next_summary {
                next_summary += SUMMARY_EVERY;
                meter.log_summary(start.elapsed(), "so far", &playout, emitted, drain.dropped, shared.underruns.load(Ordering::Relaxed));
            }
            let gap_ms = meter.gap_live.max();
            let latency_ms = meter.latency_ms(shared.cb_period_us.get() / 1000.0).unwrap_or(0.0);
            if latency_ms > 0.0 {
                meter.latencies.add(latency_ms);
            }
            shared.arrival_gap_ms.set(gap_ms);
            shared.net_latency_ms.set(latency_ms);
            let preset = Preset::from_u8(shared.preset.load(Ordering::Relaxed));
            let s = playout.stats;
            let measured = playout
                .jitter
                .percentile_ms(latency::jitter_percentile(preset), latency::cover_isolated_stalls(preset));
            // Rise at once; fall no further than the buffer can follow
            // (target = 1.2 x jitter + 10 ms, see latency::wifi_target_ms).
            let hold = ((shared.fill_ms.get() / FILL_PER_TARGET - 10.0) / 1.2).max(0.0);
            let jitter = measured.max(shared.net_jitter_ms.get().min(hold));
            shared.net_jitter_ms.set(jitter);
            shared.net_concealed.store(s.concealed, Ordering::Relaxed);
            shared.net_recovered.store(s.recovered, Ordering::Relaxed);
            shared.net_late.store(s.late, Ordering::Relaxed);
            let frames = emitted - prev.1;
            let lost = (s.concealed - prev.0.concealed) + (s.recovered - prev.0.recovered);
            let loss_pct = if frames > 0 { lost as f32 * 100.0 / frames as f32 } else { 0.0 };
            shared.net_loss_pct.set(loss_pct);
            if s.concealed > prev.0.concealed || s.late > prev.0.late {
                log::debug!(
                    "wifi: jitter {jitter:.1} ms, target {target_ms:.0} ms, fill {:.0} ms, +{} concealed ({} stretch), +{} recovered, +{} late",
                    prod.occupied_len() as f32 / per_ms,
                    s.concealed - prev.0.concealed,
                    s.expanded - prev.0.expanded,
                    s.recovered - prev.0.recovered,
                    s.late - prev.0.late
                );
            }
            prev = (s, emitted);

            meter.last_ping = Some(Instant::now());
            proto::write_msg(stream, &Msg::Ping { t_pc: start.elapsed().as_micros() as u64 })?;
            proto::write_msg(
                stream,
                &Msg::Report {
                    loss_pct,
                    late: s.late,
                    concealed: s.concealed,
                    recovered: s.recovered,
                    jitter_ms: jitter,
                    target_ms,
                    rtt_ms,
                    latency_ms,
                    gap_ms,
                },
            )?;
            let want = stream_config(shared);
            if want != *config {
                log::info!("sending new stream config: {want:?}");
                proto::write_msg(stream, &Msg::Config { config: want.clone() })?;
                *config = want;
            }
        }
    }
}
