//! TCP listener on port 5000. Dispatches on the first four bytes:
//! `PMIC` = protocol v1 (USB, raw PCM over this TCP connection),
//! `PMC2` = protocol v2 (Wi-Fi, control over TCP and audio over UDP, see
//! `net.rs`).
//!
//! The listener binds to 127.0.0.1 (USB tunnel only) unless Wi-Fi is
//! enabled, in which case it binds to all interfaces. It re-binds when that
//! setting changes.

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use ringbuf::HeapProd;

use crate::latency::Transport;
use crate::net::{self, UdpRoute};
use crate::pipeline::Pipeline;
use crate::proto;
use crate::state::{ClientInfo, SessionStart, Shared};

pub const PORT: u16 = 5000;
const HELLO_LEN: usize = 16;
const READ_TIMEOUT: Duration = Duration::from_secs(3);
/// v1 messages to the phone (4 bytes each, after `PMOK`): stand by (stop the
/// microphone, keep the connection) and resume (reconnect and stream).
const STANDBY: &[u8; 4] = b"PSBY";
const RESUME: &[u8; 4] = b"PRSM";
/// Hello flag: the phone is on standby and waits for `STANDBY` before
/// turning its microphone on.
const FLAG_ON_STANDBY: u16 = 1 << 0;
/// Longest wait at startup for the first look at the recording apps.
const LISTENERS_WAIT: Duration = Duration::from_secs(3);
/// How often a v1 session checks whether to stand by or resume.
const CHECK_EVERY: Duration = Duration::from_millis(500);

pub type SharedProducer = Arc<Mutex<HeapProd<f32>>>;
type ActiveConn = Mutex<Option<(u64, TcpStream)>>;

static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy)]
pub struct Hello {
    pub version: u16,
    pub channels: u16,
    pub sample_rate: u32,
    pub bits: u16,
    pub on_standby: bool,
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
        on_standby: u16::from_le_bytes([b[14], b[15]]) & FLAG_ON_STANDBY != 0,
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

/// Spawn the listener thread (and the UDP receiver). Returns immediately.
pub fn spawn(shared: Arc<Shared>, producer: SharedProducer) {
    let route = Arc::new(UdpRoute::default());
    net::spawn_udp(shared.clone(), route.clone());
    std::thread::Builder::new()
        .name("tcp-listener".into())
        .spawn(move || {
            // Handle of the currently active connection so a newcomer can kick it.
            let active: Arc<ActiveConn> = Arc::new(Mutex::new(None));
            wait_for_listeners(&shared);
            loop {
                let ip = net::bind_ip(&shared);
                let listener = match TcpListener::bind((std::net::Ipv4Addr::from(ip), PORT)) {
                    Ok(l) => l,
                    Err(e) => {
                        let msg = format!("cannot listen on {}:{PORT}: {e}", net::fmt_ip(ip));
                        log::error!("{msg}");
                        *shared.server_error.lock().unwrap() = Some(msg);
                        std::thread::sleep(Duration::from_secs(2));
                        continue;
                    }
                };
                // Non-blocking accept so the setting can be re-checked.
                listener.set_nonblocking(true).ok();
                *shared.server_error.lock().unwrap() = None;
                *shared.listen_addr.lock().unwrap() = format!("{}:{PORT}", net::fmt_ip(ip));
                log::info!("listening on {}:{PORT}", net::fmt_ip(ip));

                while net::bind_ip(&shared) == ip {
                    let (stream, peer) = match listener.accept() {
                        Ok(c) => c,
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(100));
                            continue;
                        }
                        Err(e) => {
                            log::warn!("accept failed: {e}");
                            std::thread::sleep(Duration::from_millis(100));
                            continue;
                        }
                    };
                    // Accepted sockets inherit non-blocking mode on Windows.
                    stream.set_nonblocking(false).ok();
                    let shared = shared.clone();
                    let producer = producer.clone();
                    let active = active.clone();
                    let route = route.clone();
                    std::thread::Builder::new()
                        .name("tcp-client".into())
                        .spawn(move || {
                            if let Err(e) = handle_client(stream, peer, &shared, &producer, &active, &route) {
                                log::info!("client {peer} ended: {e:#}");
                            }
                        })
                        .expect("spawn client thread");
                }
                log::info!("Wi-Fi setting changed, re-binding TCP");
            }
        })
        .expect("spawn listener thread");
}

/// A phone reconnects within a second of the app starting; accept it only
/// once it is known whether an app records, or its microphone would turn on
/// for nothing. Bounded, in case the output device takes long to open.
fn wait_for_listeners(shared: &Shared) {
    let start = Instant::now();
    while !shared.listeners_checked.load(Ordering::Acquire) && start.elapsed() < LISTENERS_WAIT {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Make this connection the active one: shut the previous one down (its
/// thread then releases the producer) and remember ours.
fn take_over(active: &ActiveConn, stream: &TcpStream) -> u64 {
    let my_id = NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed);
    let mut a = active.lock().unwrap();
    if let Some((_, old)) = a.take() {
        let _ = old.shutdown(Shutdown::Both);
    }
    *a = stream.try_clone().ok().map(|s| (my_id, s));
    my_id
}

/// Run the body of a session so that a panic ends only this session. The
/// caller's cleanup still runs, which closes the connection (the phone then
/// reconnects) and keeps the producer lock usable for the next session.
pub fn contain_panic(session: impl FnOnce() -> Result<()>) -> Result<()> {
    catch_unwind(AssertUnwindSafe(session)).unwrap_or_else(|_| Err(anyhow!("the session crashed")))
}

fn release(active: &ActiveConn, my_id: u64) {
    let mut a = active.lock().unwrap();
    if a.as_ref().is_some_and(|(id, _)| *id == my_id) {
        *a = None;
    }
}

fn handle_client(
    mut stream: TcpStream,
    peer: SocketAddr,
    shared: &Shared,
    producer: &SharedProducer,
    active: &ActiveConn,
    route: &UdpRoute,
) -> Result<()> {
    stream.set_nodelay(true).ok();
    stream.set_read_timeout(Some(READ_TIMEOUT))?;

    let mut magic = [0u8; 4];
    stream.read_exact(&mut magic).context("reading hello")?;
    match &magic {
        b"PMIC" => handle_v1(stream, peer, magic, shared, producer, active),
        m if m == proto::MAGIC_V2 => {
            let Some(accepted) = net::handshake(&mut stream, peer, shared)? else {
                return Ok(()); // a pairing request, answered
            };
            let my_id = take_over(active, &stream);
            let result = {
                let mut prod = producer.lock().unwrap();
                net::run_session(stream, peer, accepted, shared, &mut prod, route)
            };
            release(active, my_id);
            result
        }
        other => bail!("unknown protocol magic {other:?}"),
    }
}

fn handle_v1(
    mut stream: TcpStream,
    peer: SocketAddr,
    magic: [u8; 4],
    shared: &Shared,
    producer: &SharedProducer,
    active: &ActiveConn,
) -> Result<()> {
    let mut hello_buf = [0u8; HELLO_LEN];
    hello_buf[..4].copy_from_slice(&magic);
    stream.read_exact(&mut hello_buf[4..]).context("reading hello")?;
    let hello = match parse_hello(&hello_buf) {
        Ok(h) if peer.ip().is_loopback() => h,
        Ok(_) => {
            // v1 is unauthenticated raw PCM: only accept it through the
            // USB tunnel, never from the network.
            let _ = stream.write_all(b"PMER");
            bail!("protocol v1 is only accepted from the USB tunnel");
        }
        Err(e) => {
            let _ = stream.write_all(b"PMER");
            return Err(e);
        }
    };

    let my_id = take_over(active, &stream);
    let mut prod = producer.lock().unwrap();

    stream.write_all(b"PMOK").context("sending ack")?;
    log::info!(
        "client {peer} connected: {} Hz, {} ch, {} bit",
        hello.sample_rate, hello.channels, hello.bits
    );

    shared.input_rate.store(hello.sample_rate, Ordering::Relaxed);
    shared.transport.store(Transport::Usb as u8, Ordering::Relaxed);
    shared.stream_generation.fetch_add(1, Ordering::Release);
    *shared.client.lock().unwrap() = Some(ClientInfo {
        sample_rate: hello.sample_rate,
        channels: hello.channels,
        transport: Transport::Usb,
        name: "USB".into(),
        addr: peer.ip().to_string(),
    });

    let result = contain_panic(|| receive_loop(&mut stream, hello, shared, &mut prod));
    shared.phone_standby.store(false, Ordering::Relaxed);

    *shared.client.lock().unwrap() = None;
    shared.input_rate.store(0, Ordering::Relaxed);
    shared.transport.store(Transport::None as u8, Ordering::Relaxed);
    release(active, my_id);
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
    let mut pipeline = Pipeline::new(hello.sample_rate);
    // Arrival-timing diagnostics (debug log every 5 s).
    let mut win_start = Instant::now();
    let mut last_rx: Option<Instant> = None;
    let mut max_gap = Duration::ZERO;
    let mut prev_window_gap = Duration::ZERO;
    let mut win_bytes = 0usize;
    shared.arrival_gap_ms.set(0.0);
    // Wake up regularly to check for standby; READ_TIMEOUT still applies to
    // the audio while streaming.
    stream.set_read_timeout(Some(CHECK_EVERY))?;
    let session = SessionStart::now(hello.on_standby);
    let mut last_data = session.at;
    let mut standby = false;

    loop {
        let wanted = shared.standby_wanted(&session);
        if wanted && !standby {
            log::info!("no app is recording from the cable: phone on standby");
            stream.write_all(STANDBY).context("sending standby")?;
            standby = true;
            shared.phone_standby.store(true, Ordering::Relaxed);
        } else if standby && !wanted {
            // The phone closes this connection and connects again.
            log::info!("an app records from the cable again: resuming the phone");
            stream.write_all(RESUME).context("sending resume")?;
            standby = false;
            shared.phone_standby.store(false, Ordering::Relaxed);
            last_data = Instant::now();
        }
        let n = match stream.read(&mut buf[pending..]) {
            Ok(0) => bail!("peer closed"),
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                // On standby the phone sends nothing; the tunnel closing
                // (cable out, app gone) still ends the session.
                if !standby && last_data.elapsed() > READ_TIMEOUT {
                    bail!("no data for {READ_TIMEOUT:?}");
                }
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        last_data = Instant::now();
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

        mono.clear();
        for frame in buf[..whole].chunks_exact(frame_bytes) {
            let mut s = 0f32;
            for c in 0..ch {
                s += i16::from_le_bytes([frame[2 * c], frame[2 * c + 1]]) as f32;
            }
            mono.push(s / ch as f32 / 32768.0);
        }
        pipeline.push(&mono, shared, prod);

        // Move the partial frame tail to the front.
        buf.copy_within(whole..avail, 0);
        pending = avail - whole;
    }
}

#[cfg(test)]
mod tests {
    use ringbuf::traits::Split;

    use super::*;
    use crate::state::Listeners;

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
    fn a_crashed_session_leaves_the_producer_usable() {
        let producer = Mutex::new(0);
        {
            let mut prod = producer.lock().unwrap();
            let result = contain_panic(|| {
                *prod = 1;
                panic!("test panic");
            });
            assert!(result.is_err());
        }
        assert_eq!(*producer.lock().unwrap(), 1);
        assert!(contain_panic(|| Ok(())).is_ok());
    }

    /// A phone connected to `handle_client` over loopback, with no app
    /// recording from the cable. Reads time out after 5 s.
    fn connect_phone() -> (TcpStream, Arc<Shared>) {
        let shared = Arc::new(Shared::new(crate::pairing::Pairings::in_memory()));
        shared.standby_after_min.store(10, Ordering::Relaxed);
        set_recording(&shared, &[]);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let phone = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        phone.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (stream, peer) = listener.accept().unwrap();
        let sh = shared.clone();
        std::thread::spawn(move || {
            let (prod, _cons) = ringbuf::HeapRb::<f32>::new(48_000).split();
            let producer = Arc::new(Mutex::new(prod));
            handle_client(stream, peer, &sh, &producer, &Mutex::new(None), &UdpRoute::default())
        });
        (phone, shared)
    }

    fn set_recording(shared: &Shared, apps: &[&str]) {
        *shared.listeners.lock().unwrap() =
            Listeners::Known { apps: apps.iter().map(|a| a.to_string()).collect(), idle_since: None };
    }

    fn read4(s: &mut TcpStream) -> [u8; 4] {
        let mut b = [0u8; 4];
        s.read_exact(&mut b).unwrap();
        b
    }

    #[test]
    fn a_usb_phone_on_standby_streams_only_when_an_app_records() {
        let (mut phone, shared) = connect_phone();
        let mut h = hello(1, 1, 48000, 16);
        h[14] = FLAG_ON_STANDBY as u8;
        phone.write_all(&h).unwrap();
        assert_eq!(&read4(&mut phone), b"PMOK");
        // The phone waits 500 ms for this before it opens the microphone.
        phone.set_read_timeout(Some(Duration::from_millis(400))).unwrap();
        assert_eq!(&read4(&mut phone), STANDBY);
        phone.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        set_recording(&shared, &["Discord.exe"]);
        assert_eq!(&read4(&mut phone), RESUME);
    }

    #[test]
    fn a_wifi_phone_on_standby_streams_only_when_an_app_records() {
        use crate::crypto::{self, Role};
        use crate::proto::Msg;

        let (mut phone, shared) = connect_phone();
        let id = "phone-0001";
        let key = shared.pairings.pair(id, "phone").unwrap();
        let nonce_c = crypto::random_bytes::<{ crypto::NONCE_LEN }>();
        phone.write_all(proto::MAGIC_V2).unwrap();
        let hello = Msg::Hello {
            v: 2,
            device_name: "phone".into(),
            rate: 48000,
            channels: 1,
            codecs: vec!["pcm16".into()],
            device_id: Some(id.into()),
            nonce_c: Some(crypto::b64(&nonce_c)),
            standby: true,
        };
        proto::write_msg(&mut phone, &hello).unwrap();
        let Msg::Challenge { pc_id, nonce_s, .. } = proto::read_msg(&mut phone).unwrap() else { panic!() };
        let nonce_s = crypto::unb64_exact::<{ crypto::NONCE_LEN }>(&nonce_s, "nonce_s").unwrap();
        let transcript = crypto::transcript(id, &pc_id, &nonce_c, &nonce_s);
        let mac = crypto::b64(&crypto::mac(&key, &transcript, Role::Phone));
        proto::write_msg(&mut phone, &Msg::Auth { mac }).unwrap();
        assert!(matches!(proto::read_msg(&mut phone).unwrap(), Msg::Welcome { .. }));
        phone.set_read_timeout(Some(Duration::from_millis(400))).unwrap();
        assert_eq!(proto::read_msg(&mut phone).unwrap(), Msg::Standby);
        phone.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        set_recording(&shared, &["Discord.exe"]);
        assert_eq!(proto::read_msg(&mut phone).unwrap(), Msg::Resume);
    }

    #[test]
    fn parses_valid_hello() {
        let h = parse_hello(&hello(1, 1, 48000, 16)).unwrap();
        assert_eq!(h.sample_rate, 48000);
        assert_eq!(h.channels, 1);
        assert!(!h.on_standby);
        let mut b = hello(1, 1, 48000, 16);
        b[14] = 1;
        assert!(parse_hello(&b).unwrap().on_standby);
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
