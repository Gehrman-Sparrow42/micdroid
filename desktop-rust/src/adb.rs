//! ADB watcher: finds adb.exe, follows device changes with
//! `adb track-devices` and makes sure `adb reverse tcp:5000 tcp:5000` is
//! active on each connected device.

use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};

use crate::server::PORT;
use crate::state::{AdbStatus, Shared};

/// With no device change, re-check the tunnels this often, in case something
/// else removed them (e.g. `adb reverse --remove-all`).
const RECHECK: Duration = Duration::from_secs(30);
/// Retry interval while a device has no working tunnel yet.
const RETRY: Duration = Duration::from_secs(2);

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
        if let Err(e) = track(&shared, exe) {
            set(&shared, AdbStatus::Error(format!("{e:#}")));
        }
        // The adb server went away (or could not start); follow it again.
        std::thread::sleep(RETRY);
    }
}

/// Follow `adb track-devices`: one long-lived adb process that the server
/// tells about every device change. Polling `adb devices` + `reverse --list`
/// every 2 s instead cost ~2.7 % of a core in short-lived adb processes.
/// Returns when the stream ends (adb server stopped or restarted).
fn track(shared: &Shared, adb: &Path) -> Result<()> {
    let mut child = command(adb, &["track-devices"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running adb track-devices")?;
    let stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::Builder::new()
        .name("adb-track".into())
        .spawn(move || {
            let mut r = BufReader::new(stdout);
            while let Ok(Some(devices)) = read_track_message(&mut r) {
                if tx.send(devices).is_err() {
                    break;
                }
            }
        })
        .context("spawning the adb-track thread")?;

    let mut devices = None;
    let mut wait = RECHECK;
    loop {
        match rx.recv_timeout(wait) {
            Ok(d) => devices = Some(d),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        let Some(d) = &devices else { continue };
        let status = tunnel(adb, d).unwrap_or_else(|e| AdbStatus::Error(format!("{e:#}")));
        let healthy = matches!(status, AdbStatus::Tunneled(_) | AdbStatus::NoDevice);
        wait = if healthy { RECHECK } else { RETRY };
        set(shared, status);
    }

    let _ = child.kill();
    let mut err = String::new();
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut err);
    }
    let _ = child.wait();
    let _ = reader.join();
    let err = without_startup_notices(&err);
    if !err.is_empty() {
        bail!("{err}");
    }
    Ok(())
}

/// Drop the lines adb prints when it starts its own server, such as
/// `* daemon not running; starting now at tcp:5037`. They are not errors.
fn without_startup_notices(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("* daemon not running") && !l.starts_with("* daemon started"))
        .collect();
    lines.join("\n")
}

/// Read one `track-devices` message: 4 hex digits of length, then that many
/// bytes of `serial<TAB>state` lines. `None` at the end of the stream.
fn read_track_message(r: &mut impl Read) -> std::io::Result<Option<Vec<(String, String)>>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = std::str::from_utf8(&len)
        .ok()
        .and_then(|h| usize::from_str_radix(h, 16).ok())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "bad track-devices length"))?;
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    Ok(Some(parse_device_lines(&String::from_utf8_lossy(&body))))
}

/// Make sure every connected device has the reverse tunnel.
fn tunnel(adb: &Path, devices: &[(String, String)]) -> Result<AdbStatus> {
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
        let list = run(adb, &["-s", serial, "reverse", "--list"])?;
        let present = reverse_present(&String::from_utf8_lossy(&list.stdout), &spec);
        if !present {
            let r = run(adb, &["-s", serial, "reverse", &spec, &spec])?;
            if !r.status.success() {
                problems.push(format!(
                    "{serial}: reverse failed: {}",
                    String::from_utf8_lossy(&r.stderr).trim()
                ));
                continue;
            }
            log::info!("adb reverse {spec} {spec} set up on {serial}");
        }
        tunneled.push(serial.clone());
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

/// Parse `serial<whitespace>state` lines into (serial, state) pairs.
fn parse_device_lines(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some((it.next()?.to_string(), it.next()?.to_string()))
        })
        .collect()
}

/// An adb command that opens no console window.
fn command(adb: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(adb);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn run(adb: &Path, args: &[&str]) -> Result<Output> {
    command(adb, args)
        .output()
        .with_context(|| format!("running adb {}", args.join(" ")))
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
    fn reads_track_devices_messages() {
        // As printed by `adb track-devices`: a change, then "no devices".
        let mut stream: &[u8] = b"0033AQFAW8DEJNNRYLAY\tdevice\nemulator-5554\tunauthorized\n0000";
        let first = read_track_message(&mut stream).unwrap().unwrap();
        assert_eq!(
            first,
            vec![
                ("AQFAW8DEJNNRYLAY".into(), "device".into()),
                ("emulator-5554".into(), "unauthorized".into())
            ]
        );
        assert!(read_track_message(&mut stream).unwrap().unwrap().is_empty());
        assert!(read_track_message(&mut stream).unwrap().is_none());
        assert!(read_track_message(&mut &b"zz"[..]).unwrap().is_none());
        assert!(read_track_message(&mut &b"00zz"[..]).is_err());
    }

    #[test]
    fn startup_notices_are_not_errors() {
        let notices = "* daemon not running; starting now at tcp:5037\r\n* daemon started successfully\r\n";
        assert_eq!(without_startup_notices(notices), "");
        let failed = format!("{notices}adb.exe: failed to check server version: cannot connect to daemon\r\n");
        assert_eq!(without_startup_notices(&failed), "adb.exe: failed to check server version: cannot connect to daemon");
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
