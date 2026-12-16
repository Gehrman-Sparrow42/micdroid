//! ADB watcher: finds adb.exe, polls connected devices every 2 s and makes
//! sure `adb reverse tcp:5000 tcp:5000` is active on each of them.

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};

use crate::server::PORT;
use crate::state::{AdbStatus, Shared};

const POLL: Duration = Duration::from_secs(2);

pub fn spawn(shared: Arc<Shared>) {
    std::thread::Builder::new()
        .name("adb-watcher".into())
        .spawn(move || watcher(shared))
        .expect("spawn adb thread");
}

fn set(shared: &Shared, s: AdbStatus) {
    let mut cur = shared.adb.lock().unwrap();
    if *cur != s {
        log::info!("adb: {s:?}");
        *cur = s;
    }
}

fn watcher(shared: Arc<Shared>) {
    let mut adb: Option<PathBuf> = None;
    loop {
        if adb.is_none() {
            adb = find_adb();
            if adb.is_none() {
                set(&shared, AdbStatus::NotFound);
                std::thread::sleep(Duration::from_secs(5));
                continue;
            }
            log::info!("using adb at {}", adb.as_ref().unwrap().display());
        }
        let exe = adb.as_ref().unwrap();
        match poll_once(exe) {
            Ok(s) => set(&shared, s),
            Err(e) => set(&shared, AdbStatus::Error(format!("{e:#}"))),
        }
        std::thread::sleep(POLL);
    }
}

fn poll_once(adb: &PathBuf) -> Result<AdbStatus> {
    let out = run(adb, &["devices"])?;
    let text = String::from_utf8_lossy(&out.stdout);
    let devices = parse_devices(&text);
    if devices.is_empty() {
        return Ok(AdbStatus::NoDevice);
    }
    let mut tunneled = Vec::new();
    let mut problems = Vec::new();
    let spec = format!("tcp:{PORT}");
    for (serial, state) in devices {
        if state != "device" {
            problems.push(format!("{serial}: {state}"));
            continue;
        }
        let list = run(adb, &["-s", &serial, "reverse", "--list"])?;
        let present = reverse_present(&String::from_utf8_lossy(&list.stdout), &spec);
        if !present {
            let r = run(adb, &["-s", &serial, "reverse", &spec, &spec])?;
            if !r.status.success() {
                problems.push(format!(
                    "{serial}: reverse failed: {}",
                    String::from_utf8_lossy(&r.stderr).trim()
                ));
                continue;
            }
            log::info!("adb reverse {spec} {spec} set up on {serial}");
        }
        tunneled.push(serial);
    }
    if tunneled.is_empty() {
        Ok(AdbStatus::Unauthorized(problems.join(", ")))
    } else {
        Ok(AdbStatus::Tunneled(tunneled))
    }
}

/// True if `adb reverse --list` output contains `<transport> <spec> <spec>`.
pub fn reverse_present(list: &str, spec: &str) -> bool {
    list.lines().any(|l| {
        let words: Vec<&str> = l.split_whitespace().collect();
        words.len() >= 3 && words[1] == spec && words[2] == spec
    })
}

/// Parse `adb devices` output into (serial, state) pairs.
pub fn parse_devices(text: &str) -> Vec<(String, String)> {
    text.lines()
        .skip_while(|l| !l.starts_with("List of devices"))
        .skip(1)
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some((it.next()?.to_string(), it.next()?.to_string()))
        })
        .collect()
}

fn run(adb: &PathBuf, args: &[&str]) -> Result<Output> {
    let mut cmd = Command::new(adb);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd
        .output()
        .with_context(|| format!("running adb {}", args.join(" ")))?;
    if !out.status.success() && args.first() == Some(&"devices") {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out)
}

/// Look for adb.exe: next to our exe (portable bundle), then PATH, then the
/// usual SDK / winget install locations.
pub fn find_adb() -> Option<PathBuf> {
    let exe_name = if cfg!(windows) { "adb.exe" } else { "adb" };
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Ok(me) = std::env::current_exe() {
        if let Some(dir) = me.parent() {
            candidates.push(dir.join(exe_name));
            candidates.push(dir.join("bin").join(exe_name));
            candidates.push(dir.join("platform-tools").join(exe_name));
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|p| p.join(exe_name)));
    }
    for var in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Some(v) = std::env::var_os(var) {
            candidates.push(PathBuf::from(v).join("platform-tools").join(exe_name));
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let local = PathBuf::from(local);
        candidates.push(local.join("Android/Sdk/platform-tools").join(exe_name));
        let winget = local.join("Microsoft/WinGet/Packages");
        if let Ok(rd) = std::fs::read_dir(&winget) {
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().starts_with("Google.PlatformTools") {
                    candidates.push(e.path().join("platform-tools").join(exe_name));
                }
            }
        }
        candidates.push(local.join("Microsoft/WinGet/Links").join(exe_name));
    }
    candidates.into_iter().find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_devices() {
        let out = "* daemon started successfully\r\nList of devices attached\r\nAQFAW8DE\tdevice\r\nemulator-5554\tunauthorized\r\n\r\n";
        let d = parse_devices(out);
        assert_eq!(
            d,
            vec![
                ("AQFAW8DE".into(), "device".into()),
                ("emulator-5554".into(), "unauthorized".into())
            ]
        );
        assert!(parse_devices("List of devices attached\n\n").is_empty());
    }

    #[test]
    fn detects_reverse_entries() {
        assert!(reverse_present("UsbFfs tcp:5000 tcp:5000\r\n\r\n", "tcp:5000"));
        // Regression: blank lines in an empty list must not count as present.
        assert!(!reverse_present("", "tcp:5000"));
        assert!(!reverse_present("\r\n", "tcp:5000"));
        assert!(!reverse_present("\n\n", "tcp:5000"));
        assert!(!reverse_present("UsbFfs tcp:5001 tcp:5001\n", "tcp:5000"));
    }
}
