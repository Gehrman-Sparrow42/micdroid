//! Protocol v2 (Wi-Fi): framed JSON control messages over TCP and a compact
//! binary audio packet over UDP. See docs/PROTOCOL.md.
//!
//! Control framing: `u32 LE length` + UTF-8 JSON object with a `"t"` tag.
//! The control connection starts with the 4-byte magic `PMC2` (v1 uses
//! `PMIC`) so both protocols share TCP port 5000.

use std::io::{Read, Write};

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

pub const MAGIC_V2: &[u8; 4] = b"PMC2";
/// Discovery datagrams on the UDP port: `PMD2` + JSON. The phone broadcasts
/// `{"t":"discover"}`, the PC answers `{"t":"here","pc_id","pc_name"}`.
pub const MAGIC_DISCOVER: &[u8; 4] = b"PMD2";
pub const UDP_PORT: u16 = 5001;
pub const VERSION: u8 = 2;
pub const HEADER_LEN: usize = 16;
pub const MAX_CONTROL_LEN: usize = 64 * 1024;

pub const TYPE_AUDIO: u8 = 1;
/// Reserved: empty packet to keep NAT/Wi-Fi state alive (not sent yet).
#[allow(dead_code)]
pub const TYPE_KEEPALIVE: u8 = 2;

pub const FLAG_REDUNDANT: u8 = 1 << 0;
/// The payload after the header is AES-GCM ciphertext + tag (see crypto.rs).
pub const FLAG_ENCRYPTED: u8 = 1 << 2;
/// Informational: the phone is muted (it still sends silence).
#[allow(dead_code)]
pub const FLAG_MUTED: u8 = 1 << 1;

pub const CODEC_PCM16: u8 = 0;

/// Stream parameters chosen by the PC and sent to the phone.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct StreamConfig {
    pub codec: String,
    pub frame_ms: u32,
    pub redundancy: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Msg {
    // phone -> PC
    Hello {
        v: u32,
        device_name: String,
        rate: u32,
        channels: u16,
        codecs: Vec<String>,
        /// Stable random id of the phone (pairing lookup). Missing: an app
        /// from before pairing, which is rejected with a hint to update.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_id: Option<String>,
        /// 16 random bytes, base64.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nonce_c: Option<String>,
        /// The phone is on standby: its microphone stays off if the PC
        /// answers the handshake with `standby`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        standby: bool,
    },
    /// Over the USB tunnel only: ask the PC for a pairing key.
    PairRequest {
        device_id: String,
        device_name: String,
    },
    /// HMAC proving the phone knows the pairing key (crypto.rs).
    Auth {
        mac: String,
    },
    Pong {
        /// Echo of `Ping::t_pc`.
        t_pc: u64,
        /// Phone monotonic clock (us) when it replied. Optional: older
        /// phones only echo `t_pc` (no clock offset, no latency estimate).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        t_ph: Option<u64>,
        /// Capture anchor: sample index `cap_s` was read from the microphone
        /// at phone time `cap_t` (us).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cap_s: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cap_t: Option<u64>,
        /// Frequency (MHz) of the phone's Wi-Fi link, for the UI.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        f_mhz: Option<u32>,
    },
    Bye,

    // PC -> phone
    /// Reply to `pair_request`: the new pairing key (base64, 32 bytes).
    Pair {
        pc_id: String,
        pc_name: String,
        key: String,
    },
    /// Reply to `hello` from a paired phone: the PC's nonce for the MACs.
    Challenge {
        pc_id: String,
        pc_name: String,
        nonce_s: String,
    },
    Welcome {
        v: u32,
        pc_name: String,
        udp_port: u16,
        session_id: u32,
        config: StreamConfig,
        /// HMAC proving the PC knows the pairing key.
        mac: String,
    },
    Reject {
        reason: String,
        /// Machine-readable reason: `not_paired`, `update_app`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
    },
    /// `t_pc`: PC clock in microseconds since the session started.
    Ping {
        t_pc: u64,
    },
    /// Receiver statistics for the phone's UI (sent every second).
    Report {
        loss_pct: f32,
        late: u64,
        concealed: u64,
        recovered: u64,
        jitter_ms: f32,
        target_ms: f32,
        rtt_ms: f32,
        /// Estimated capture-to-output latency (ms), 0 while unknown.
        latency_ms: f32,
        /// Largest gap between packet arrivals in the last 10 s (ms).
        gap_ms: f32,
    },
    Config {
        config: StreamConfig,
    },
    /// No app on the PC is recording: stop the microphone and audio, keep
    /// this connection, answer the (now rare) pings.
    Standby,
    /// An app is recording again: reconnect and stream (a fresh session).
    Resume,
}

pub fn write_msg<W: Write>(w: &mut W, msg: &Msg) -> Result<()> {
    let body = serde_json::to_vec(msg)?;
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(&body);
    w.write_all(&frame)?;
    w.flush()?;
    Ok(())
}

pub fn read_msg<R: Read>(r: &mut R) -> Result<Msg> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).context("reading frame length")?;
    let len = u32::from_le_bytes(len) as usize;
    ensure!(len <= MAX_CONTROL_LEN, "control frame too large ({len} bytes)");
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).context("reading frame body")?;
    serde_json::from_slice(&body).with_context(|| {
        format!("bad control message: {}", String::from_utf8_lossy(&body[..body.len().min(200)]))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioHeader {
    pub kind: u8,
    pub flags: u8,
    pub codec: u8,
    pub session_id: u32,
    pub seq: u32,
    /// Index of the first sample of the primary frame in the phone's capture
    /// sample counter.
    pub sample_index: u32,
}

impl AudioHeader {
    #[cfg(test)]
    pub fn write(&self, out: &mut Vec<u8>) {
        out.push(VERSION);
        out.push(self.kind);
        out.push(self.flags);
        out.push(self.codec);
        out.extend_from_slice(&self.session_id.to_le_bytes());
        out.extend_from_slice(&self.seq.to_le_bytes());
        out.extend_from_slice(&self.sample_index.to_le_bytes());
    }

    pub fn parse(b: &[u8]) -> Result<Self> {
        ensure!(b.len() >= HEADER_LEN, "packet too short ({} bytes)", b.len());
        ensure!(b[0] == VERSION, "unsupported packet version {}", b[0]);
        let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        Ok(Self {
            kind: b[1],
            flags: b[2],
            codec: b[3],
            session_id: u32_at(4),
            seq: u32_at(8),
            sample_index: u32_at(12),
        })
    }
}

/// A parsed audio datagram. `redundant` is the previous frame (`seq - 1`).
#[derive(Debug, PartialEq)]
pub struct AudioPacket<'a> {
    pub header: AudioHeader,
    pub primary: &'a [u8],
    pub redundant: Option<&'a [u8]>,
}

#[cfg(test)]
pub fn parse_audio(b: &[u8]) -> Result<AudioPacket<'_>> {
    let header = AudioHeader::parse(b)?;
    parse_audio_body(header, &b[HEADER_LEN..])
}

/// Parse the (decrypted) payload that follows `header`.
pub fn parse_audio_body(header: AudioHeader, body: &[u8]) -> Result<AudioPacket<'_>> {
    let mut rest = body;
    let mut take = |what: &str| -> Result<&[u8]> {
        ensure!(rest.len() >= 2, "truncated {what} length");
        let n = u16::from_le_bytes([rest[0], rest[1]]) as usize;
        ensure!(rest.len() >= 2 + n, "truncated {what} ({} of {n} bytes)", rest.len() - 2);
        let frame = &rest[2..2 + n];
        rest = &rest[2 + n..];
        Ok(frame)
    };
    let primary = take("frame")?;
    let redundant = if header.flags & FLAG_REDUNDANT != 0 { Some(take("redundant frame")?) } else { None };
    if !rest.is_empty() {
        bail!("{} trailing bytes", rest.len());
    }
    Ok(AudioPacket { header, primary, redundant })
}

/// Build an audio datagram (the phone does this in Kotlin).
#[cfg(test)]
pub fn build_audio(header: &AudioHeader, primary: &[u8], redundant: Option<&[u8]>) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + 4 + primary.len() + redundant.map_or(0, <[u8]>::len));
    let mut h = *header;
    if redundant.is_some() {
        h.flags |= FLAG_REDUNDANT;
    } else {
        h.flags &= !FLAG_REDUNDANT;
    }
    h.write(&mut out);
    for f in std::iter::once(primary).chain(redundant) {
        out.extend_from_slice(&(f.len() as u16).to_le_bytes());
        out.extend_from_slice(f);
    }
    out
}

/// Decode little-endian i16 PCM into f32 samples in -1.0..1.0.
pub fn pcm16_to_f32(bytes: &[u8], out: &mut Vec<f32>) {
    out.clear();
    out.extend(
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c) as f32 / 32768.0),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(seq: u32) -> AudioHeader {
        AudioHeader {
            kind: TYPE_AUDIO,
            flags: 0,
            codec: CODEC_PCM16,
            session_id: 0xDEADBEEF,
            seq,
            sample_index: seq * 480,
        }
    }

    #[test]
    fn audio_packet_roundtrip() {
        let p = build_audio(&header(7), &[1, 2, 3, 4], None);
        assert_eq!(p.len(), HEADER_LEN + 2 + 4);
        let a = parse_audio(&p).unwrap();
        assert_eq!(a.header, header(7));
        assert_eq!(a.primary, &[1, 2, 3, 4]);
        assert_eq!(a.redundant, None);
    }

    #[test]
    fn audio_packet_with_redundancy() {
        let p = build_audio(&header(8), &[1, 2], Some(&[3, 4, 5, 6]));
        let a = parse_audio(&p).unwrap();
        assert_eq!(a.header.flags & FLAG_REDUNDANT, FLAG_REDUNDANT);
        assert_eq!(a.primary, &[1, 2]);
        assert_eq!(a.redundant, Some(&[3u8, 4, 5, 6][..]));
    }

    #[test]
    fn rejects_malformed_packets() {
        let p = build_audio(&header(1), &[1, 2, 3, 4], None);
        assert!(parse_audio(&p[..10]).is_err());
        assert!(parse_audio(&p[..p.len() - 1]).is_err());
        let mut bad = p.clone();
        bad[0] = 9;
        assert!(parse_audio(&bad).is_err());
        let mut extra = p.clone();
        extra.push(0);
        assert!(parse_audio(&extra).is_err());
    }

    #[test]
    fn control_messages_roundtrip_and_use_t_tag() {
        let m = Msg::Hello {
            v: 2,
            device_name: "phone".into(),
            rate: 48000,
            channels: 1,
            codecs: vec!["pcm16".into()],
            device_id: Some("phone-0001".into()),
            nonce_c: None,
            standby: true,
        };
        let mut buf = Vec::new();
        write_msg(&mut buf, &m).unwrap();
        assert!(String::from_utf8_lossy(&buf[4..]).contains("\"t\":\"hello\""));
        assert_eq!(read_msg(&mut &buf[..]).unwrap(), m);

        // Phone apps from before the field exist.
        let old = r#"{"t":"hello","v":2,"device_name":"phone","rate":48000,"channels":1,"codecs":["pcm16"]}"#;
        assert!(matches!(serde_json::from_str(old).unwrap(), Msg::Hello { standby: false, .. }));

        // The phone matches these exact strings.
        for (m, json) in [(Msg::Standby, "{\"t\":\"standby\"}"), (Msg::Resume, "{\"t\":\"resume\"}")] {
            let mut buf = Vec::new();
            write_msg(&mut buf, &m).unwrap();
            assert_eq!(&buf[4..], json.as_bytes());
        }
    }

    #[test]
    fn rejects_oversized_control_frame() {
        let mut buf = ((MAX_CONTROL_LEN + 1) as u32).to_le_bytes().to_vec();
        buf.extend_from_slice(b"{}");
        assert!(read_msg(&mut &buf[..]).is_err());
    }

    #[test]
    fn pcm_decoding() {
        let mut out = Vec::new();
        pcm16_to_f32(&[0x00, 0x80, 0xFF, 0x7F, 0, 0], &mut out);
        assert_eq!(out[0], -1.0);
        assert!((out[1] - 32767.0 / 32768.0).abs() < 1e-6);
        assert_eq!(out[2], 0.0);
    }
}
