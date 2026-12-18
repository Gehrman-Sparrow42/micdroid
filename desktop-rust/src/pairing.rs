//! Paired phones, persisted in %LOCALAPPDATA%\micdroid\pairings.json.
//!
//! Each phone pairs once over USB (a `pair_request` through the adb tunnel)
//! and gets a random 32-byte key; Wi-Fi sessions then authenticate with it
//! (see `crypto.rs`). Keys are stored encrypted with Windows DPAPI for the
//! current user, so copying the file to another account or PC is useless.

use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::crypto::{self, KEY_LEN};

#[derive(Serialize, Deserialize, Default)]
struct Stored {
    /// This PC's id, sent to phones so they know which key to use.
    pc_id: String,
    devices: Vec<StoredDevice>,
}

#[derive(Serialize, Deserialize, Clone)]
struct StoredDevice {
    id: String,
    name: String,
    /// Base64 of the DPAPI-protected key.
    key: String,
    paired_at: u64,
    #[serde(default)]
    last_seen: u64,
}

/// A paired phone as the UI lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct PairedDevice {
    pub id: String,
    pub name: String,
    /// Unix seconds, 0 if never connected over Wi-Fi.
    pub last_seen: u64,
}

pub struct Pairings {
    path: Option<PathBuf>,
    state: Mutex<Stored>,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn new_pc_id() -> String {
    crypto::random_bytes::<16>().iter().map(|b| format!("{b:02x}")).collect()
}

impl Pairings {
    /// Pairings that live only in memory.
    #[cfg(test)]
    pub fn in_memory() -> Self {
        Self { path: None, state: Mutex::new(Stored { pc_id: new_pc_id(), devices: Vec::new() }) }
    }

    /// Load from disk, creating the PC id on first use.
    pub fn load() -> Self {
        let path = crate::settings::data_dir().map(|d| d.join("pairings.json"));
        let mut stored: Stored = path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| match serde_json::from_slice(&b) {
                Ok(s) => Some(s),
                Err(e) => {
                    log::warn!("ignoring unreadable pairings.json: {e}");
                    None
                }
            })
            .unwrap_or_default();
        let fresh = !crypto::valid_id(&stored.pc_id);
        if fresh {
            stored.pc_id = new_pc_id();
        }
        let p = Self { path, state: Mutex::new(stored) };
        if fresh {
            p.save(&p.state.lock().unwrap());
        }
        p
    }

    fn save(&self, s: &Stored) {
        let Some(path) = &self.path else { return };
        let write = || -> Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = path.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_vec_pretty(s)?)?;
            std::fs::rename(&tmp, path)?;
            Ok(())
        };
        if let Err(e) = write() {
            log::error!("cannot save {}: {e:#}", path.display());
        }
    }

    pub fn pc_id(&self) -> String {
        self.state.lock().unwrap().pc_id.clone()
    }

    pub fn contains(&self, device_id: &str) -> bool {
        self.state.lock().unwrap().devices.iter().any(|d| d.id == device_id)
    }

    pub fn key_for(&self, device_id: &str) -> Option<[u8; KEY_LEN]> {
        let s = self.state.lock().unwrap();
        let d = s.devices.iter().find(|d| d.id == device_id)?;
        let blob = crypto::unb64(&d.key).ok()?;
        match unprotect(&blob) {
            Ok(k) if k.len() == KEY_LEN => {
                let mut out = [0u8; KEY_LEN];
                out.copy_from_slice(&k);
                Some(out)
            }
            Ok(_) => None,
            Err(e) => {
                log::warn!("cannot unlock the key of {:?}: {e:#}", d.name);
                None
            }
        }
    }

    /// Make a new key for `device_id` (replacing any old one) and save it.
    pub fn pair(&self, device_id: &str, name: &str) -> Result<[u8; KEY_LEN]> {
        let key = crypto::random_bytes::<KEY_LEN>();
        let blob = protect(&key).context("protecting the pairing key")?;
        let mut s = self.state.lock().unwrap();
        s.devices.retain(|d| d.id != device_id);
        s.devices.push(StoredDevice {
            id: device_id.to_string(),
            name: name.to_string(),
            key: crypto::b64(&blob),
            paired_at: now_secs(),
            last_seen: 0,
        });
        self.save(&s);
        Ok(key)
    }

    pub fn remove(&self, device_id: &str) {
        let mut s = self.state.lock().unwrap();
        s.devices.retain(|d| d.id != device_id);
        self.save(&s);
    }

    /// Record a successful Wi-Fi connection (and the phone's current name).
    pub fn touch(&self, device_id: &str, name: &str) {
        let mut s = self.state.lock().unwrap();
        if let Some(d) = s.devices.iter_mut().find(|d| d.id == device_id) {
            d.last_seen = now_secs();
            d.name = name.to_string();
            self.save(&s);
        }
    }

    pub fn list(&self) -> Vec<PairedDevice> {
        let s = self.state.lock().unwrap();
        s.devices
            .iter()
            .map(|d| PairedDevice { id: d.id.clone(), name: d.name.clone(), last_seen: d.last_seen })
            .collect()
    }
}

#[cfg(windows)]
fn dpapi(data: &[u8], protect: bool) -> Result<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    // SAFETY: input points at `data` for the call; on success output is a
    // LocalAlloc'd buffer that we copy and free.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            anyhow::bail!("DPAPI failed: {}", std::io::Error::last_os_error());
        }
        let out = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(out)
    }
}

#[cfg(windows)]
fn protect(data: &[u8]) -> Result<Vec<u8>> {
    dpapi(data, true)
}

#[cfg(windows)]
fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
    dpapi(data, false)
}

#[cfg(not(windows))]
fn protect(data: &[u8]) -> Result<Vec<u8>> {
    Ok(data.to_vec())
}

#[cfg(not(windows))]
fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
    Ok(data.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_lookup_remove() {
        let p = Pairings::in_memory();
        assert!(crypto::valid_id(&p.pc_id()));
        assert_eq!(p.key_for("phone-0001"), None);
        let k = p.pair("phone-0001", "Phone").unwrap();
        assert_eq!(p.key_for("phone-0001"), Some(k));
        let k2 = p.pair("phone-0001", "Phone").unwrap();
        assert_ne!(k, k2, "re-pairing makes a new key");
        assert_eq!(p.key_for("phone-0001"), Some(k2));
        assert_eq!(p.list().len(), 1);
        p.touch("phone-0001", "Renamed");
        assert_eq!(p.list()[0].name, "Renamed");
        assert!(p.list()[0].last_seen > 0);
        assert!(p.contains("phone-0001"));
        p.remove("phone-0001");
        assert!(!p.contains("phone-0001"));
        assert_eq!(p.key_for("phone-0001"), None);
    }

    #[test]
    fn stored_key_is_not_plaintext() {
        let p = Pairings::in_memory();
        let k = p.pair("phone-0001", "Phone").unwrap();
        let stored = crypto::unb64(&p.state.lock().unwrap().devices[0].key).unwrap();
        if cfg!(windows) {
            assert!(!stored.windows(KEY_LEN).any(|w| w == k));
        }
    }
}
