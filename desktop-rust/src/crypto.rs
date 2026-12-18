//! Pairing keys, the v2 handshake MACs and audio encryption.
//!
//! A phone and the PC share a 32-byte pairing key `K` (made by the PC when
//! the phone pairs over USB). Each Wi-Fi session:
//!
//! - both sides send a fresh 16-byte nonce; the transcript is
//!   `micdroid-v2\n<device_id>\n<pc_id>\n<nonce_c b64>\n<nonce_s b64>`;
//! - the phone proves it knows `K` with `HMAC-SHA256(K, transcript + "\ncli")`,
//!   the PC with `HMAC-SHA256(K, transcript + "\nsrv")`;
//! - audio is AES-128-GCM with the session key
//!   `HKDF-SHA256(ikm = K, salt = nonce_c || nonce_s, info = "micdroid audio v2")`,
//!   the 16-byte packet header as associated data, and the nonce
//!   `session_id LE || seq LE || 0u32`. The key is new every session, so a
//!   sequence number is never reused under one key.
//!
//! Replayed or reordered-beyond-the-window packets are dropped by
//! [`ReplayWindow`] after they authenticate.

use aes_gcm::aead::{AeadInPlace, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce, Tag};
use anyhow::{anyhow, ensure, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use hmac::{Hmac, Mac};
use sha2::Sha256;

pub const KEY_LEN: usize = 32;
pub const NONCE_LEN: usize = 16;
pub const TAG_LEN: usize = 16;

type HmacSha256 = Hmac<Sha256>;

/// `N` bytes from the operating system's CSPRNG.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).expect("OS random number generator");
    b
}

pub fn b64(bytes: &[u8]) -> String {
    B64.encode(bytes)
}

pub fn unb64(s: &str) -> Result<Vec<u8>> {
    B64.decode(s.trim()).map_err(|e| anyhow!("bad base64: {e}"))
}

/// Base64 that must decode to exactly `N` bytes.
pub fn unb64_exact<const N: usize>(s: &str, what: &str) -> Result<[u8; N]> {
    let v = unb64(s)?;
    ensure!(v.len() == N, "{what}: expected {N} bytes, got {}", v.len());
    let mut out = [0u8; N];
    out.copy_from_slice(&v);
    Ok(out)
}

/// Device and PC ids go into the transcript separated by newlines, so they
/// must not contain any; keep them to a short, plain alphabet.
pub fn valid_id(id: &str) -> bool {
    (8..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub fn transcript(device_id: &str, pc_id: &str, nonce_c: &[u8], nonce_s: &[u8]) -> String {
    format!("micdroid-v2\n{device_id}\n{pc_id}\n{}\n{}", b64(nonce_c), b64(nonce_s))
}

/// Who is proving it knows the key: different labels, so a MAC can never be
/// reflected back to its sender.
#[derive(Clone, Copy)]
pub enum Role {
    Phone,
    Pc,
}

impl Role {
    fn label(self) -> &'static str {
        match self {
            Role::Phone => "\ncli",
            Role::Pc => "\nsrv",
        }
    }
}

fn hmac(key: &[u8], transcript: &str, role: Role) -> HmacSha256 {
    let mut m = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC takes any key length");
    m.update(transcript.as_bytes());
    m.update(role.label().as_bytes());
    m
}

pub fn mac(key: &[u8; KEY_LEN], transcript: &str, role: Role) -> [u8; 32] {
    hmac(key, transcript, role).finalize().into_bytes().into()
}

/// Constant-time check of a MAC from the other side.
pub fn verify_mac(key: &[u8; KEY_LEN], transcript: &str, role: Role, tag: &[u8]) -> bool {
    hmac(key, transcript, role).verify_slice(tag).is_ok()
}

pub fn audio_key(key: &[u8; KEY_LEN], nonce_c: &[u8], nonce_s: &[u8]) -> [u8; 16] {
    let mut salt = Vec::with_capacity(nonce_c.len() + nonce_s.len());
    salt.extend_from_slice(nonce_c);
    salt.extend_from_slice(nonce_s);
    let hk = hkdf::Hkdf::<Sha256>::new(Some(&salt), key);
    let mut out = [0u8; 16];
    hk.expand(b"micdroid audio v2", &mut out).expect("16 bytes is a valid HKDF length");
    out
}

fn packet_nonce(session_id: u32, seq: u32) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[..4].copy_from_slice(&session_id.to_le_bytes());
    n[4..8].copy_from_slice(&seq.to_le_bytes());
    n
}

/// AES-128-GCM for one session's audio packets.
pub struct AudioCipher(Aes128Gcm);

impl AudioCipher {
    pub fn new(key: &[u8; 16]) -> Self {
        Self(Aes128Gcm::new(key.into()))
    }

    /// Decrypt `body` (ciphertext followed by the 16-byte tag) in place and
    /// return the plaintext length. `header` is authenticated, not encrypted.
    pub fn open(&self, session_id: u32, seq: u32, header: &[u8], body: &mut [u8]) -> Result<usize> {
        ensure!(body.len() >= TAG_LEN, "encrypted packet too short");
        let n = body.len() - TAG_LEN;
        let (data, tag) = body.split_at_mut(n);
        let tag = Tag::clone_from_slice(tag);
        self.0
            .decrypt_in_place_detached(Nonce::from_slice(&packet_nonce(session_id, seq)), header, data, &tag)
            .map_err(|_| anyhow!("authentication failed"))?;
        Ok(n)
    }

    /// Encrypt `body` in place and return the tag (the phone does this; used
    /// by tests and the loopback sender's Rust twin).
    #[cfg(test)]
    pub fn seal(&self, session_id: u32, seq: u32, header: &[u8], body: &mut [u8]) -> [u8; TAG_LEN] {
        self.0
            .encrypt_in_place_detached(Nonce::from_slice(&packet_nonce(session_id, seq)), header, body)
            .expect("AES-GCM encryption")
            .into()
    }
}

/// Accepts each sequence number once, within 64 of the newest seen.
#[derive(Default)]
pub struct ReplayWindow {
    top: Option<u32>,
    /// Bit `i` set: `top - i` was seen.
    seen: u64,
}

impl ReplayWindow {
    pub const SIZE: u32 = 64;

    /// True (and remembered) the first time `seq` shows up inside the window.
    pub fn accept(&mut self, seq: u32) -> bool {
        let Some(top) = self.top else {
            self.top = Some(seq);
            self.seen = 1;
            return true;
        };
        if seq > top {
            let shift = seq - top;
            self.seen = if shift >= Self::SIZE { 0 } else { self.seen << shift };
            self.seen |= 1;
            self.top = Some(seq);
            return true;
        }
        let age = top - seq;
        if age >= Self::SIZE {
            return false;
        }
        let bit = 1u64 << age;
        if self.seen & bit != 0 {
            return false;
        }
        self.seen |= bit;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macs_verify_only_with_the_right_key_and_role() {
        let k = [7u8; KEY_LEN];
        let t = transcript("phone-0001", "pc-00000001", &[1; 16], &[2; 16]);
        let m = mac(&k, &t, Role::Phone);
        assert!(verify_mac(&k, &t, Role::Phone, &m));
        assert!(!verify_mac(&k, &t, Role::Pc, &m), "reflected MAC must fail");
        assert!(!verify_mac(&[8u8; KEY_LEN], &t, Role::Phone, &m));
        let other = transcript("phone-0001", "pc-00000001", &[1; 16], &[3; 16]);
        assert!(!verify_mac(&k, &other, Role::Phone, &m), "MAC is bound to the nonces");
    }

    /// Vectors computed independently (Python `hmac`/`cryptography`);
    /// `CryptoTest.kt` checks the phone against the same values.
    #[test]
    fn known_answers() {
        let k: [u8; KEY_LEN] = std::array::from_fn(|i| i as u8);
        let t = transcript("phone-0001", "pc-00000001", &[1; 16], &[2; 16]);
        assert_eq!(hex(&mac(&k, &t, Role::Phone)), "5b537e89c9f3f6a2b688e384f96e208b6c30efde6815b30bcee92723bc543d96");
        assert_eq!(hex(&mac(&k, &t, Role::Pc)), "a9f110df05d228e085291929b46d43d9630c7a2099f1186c8d6c10d4c2c1469e");
        let ak = audio_key(&k, &[1; 16], &[2; 16]);
        assert_eq!(hex(&ak), "1a2521112964de15df5c73b98b625a71");
        let mut header = vec![2u8, 1, 4, 0];
        for v in [0x04030201u32, 5, 2400] {
            header.extend_from_slice(&v.to_le_bytes());
        }
        let mut body = b"\x04\x00abcd".to_vec();
        let tag = AudioCipher::new(&ak).seal(0x04030201, 5, &header, &mut body);
        body.extend_from_slice(&tag);
        assert_eq!(hex(&body), "faa9ee0f61d10f6c25cedef40624ee0653ee30800714");
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn audio_roundtrip_and_tamper_detection() {
        let c = AudioCipher::new(&audio_key(&[9; KEY_LEN], &[1; 16], &[2; 16]));
        let header = [2u8, 1, 4, 0, 1, 2, 3, 4, 5, 0, 0, 0, 0, 0, 0, 0];
        let plain = b"\x04\x00abcd".to_vec();
        let mut body = plain.clone();
        let tag = c.seal(0x04030201, 5, &header, &mut body);
        assert_ne!(body, plain);
        body.extend_from_slice(&tag);

        let mut ok = body.clone();
        let n = c.open(0x04030201, 5, &header, &mut ok).unwrap();
        assert_eq!(&ok[..n], &plain[..]);

        let mut flipped = body.clone();
        flipped[2] ^= 1;
        assert!(c.open(0x04030201, 5, &header, &mut flipped).is_err());
        let mut h2 = header;
        h2[12] ^= 1; // sample index is authenticated
        assert!(c.open(0x04030201, 5, &h2, &mut body.clone()).is_err());
        assert!(c.open(0x04030201, 6, &header, &mut body.clone()).is_err(), "seq is in the nonce");
        let other = AudioCipher::new(&audio_key(&[9; KEY_LEN], &[1; 16], &[3; 16]));
        assert!(other.open(0x04030201, 5, &header, &mut body.clone()).is_err(), "new session, new key");
    }

    #[test]
    fn replay_window() {
        let mut w = ReplayWindow::default();
        assert!(w.accept(100));
        assert!(!w.accept(100), "duplicate");
        assert!(w.accept(102));
        assert!(w.accept(101), "reordered inside the window");
        assert!(!w.accept(101));
        assert!(w.accept(200));
        assert!(!w.accept(102), "too old");
        assert!(w.accept(137), "200 - 63");
        assert!(!w.accept(136), "200 - 64");
        assert!(w.accept(1_000_000), "big jumps are fine");
        assert!(!w.accept(200));
    }

    #[test]
    fn ids() {
        assert!(valid_id("3f2a9c1e-77aa-4c1b-9d0e-1234567890ab"));
        assert!(!valid_id("short"));
        assert!(!valid_id("has\nnewline-1234"));
        assert!(!valid_id(&"x".repeat(65)));
    }
}
