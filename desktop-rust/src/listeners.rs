//! Watches which apps record from the capture side of the output device (for
//! VB-Cable: "CABLE Output"), so the phone can stand by while nobody uses the
//! microphone (`Shared::standby_wanted`).

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{Interface, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, RPC_E_CHANGED_MODE};
use windows::Win32::Media::Audio::{
    eCapture, AudioSessionStateActive, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator,
    MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::state::{Listeners, OutputStatus, Shared};

/// How often the sessions are checked; also the delay before a phone in
/// standby is told to resume once an app starts recording.
const POLL: Duration = Duration::from_secs(1);
/// The same until the output device has been opened after the app started.
const STARTUP_POLL: Duration = Duration::from_millis(50);

pub fn spawn(shared: Arc<Shared>) {
    std::thread::Builder::new()
        .name("listeners".into())
        .spawn(move || run(&shared))
        .expect("spawn listeners thread");
}

fn run(shared: &Shared) {
    let watcher = match Watcher::new() {
        Ok(w) => w,
        Err(e) => {
            log::warn!("cannot watch recording apps (standby disabled): {e}");
            shared.listeners_checked.store(true, Ordering::Release);
            return;
        }
    };
    loop {
        let output = shared.output.lock().unwrap().clone();
        let device = match &output {
            OutputStatus::Running { device, .. } => Some(device),
            _ => None,
        };
        let apps = device
            .and_then(|d| capture_twin(d))
            .and_then(|twin| watcher.recording_apps(&twin));
        update(shared, apps);
        if !matches!(output, OutputStatus::Closed) {
            shared.listeners_checked.store(true, Ordering::Release);
        }
        let checked = shared.listeners_checked.load(Ordering::Relaxed);
        std::thread::sleep(if checked { POLL } else { STARTUP_POLL });
    }
}

/// Name of the capture endpoint that receives what is played into `render`:
/// "CABLE Input (VB-Audio Virtual Cable)" -> "CABLE Output (VB-Audio Virtual
/// Cable)". None for devices that are not a virtual cable.
pub fn capture_twin(render: &str) -> Option<String> {
    render.contains("Input").then(|| render.replacen("Input", "Output", 1))
}

/// The state after a check that found `apps` (None: not a virtual cable).
fn next_state(cur: &Listeners, apps: Option<Vec<String>>, now: Instant) -> Listeners {
    let Some(apps) = apps else { return Listeners::Unknown };
    let idle_since = match cur {
        _ if !apps.is_empty() => None,
        Listeners::Known { apps: before, .. } if !before.is_empty() => Some(now),
        Listeners::Known { idle_since, .. } => *idle_since,
        Listeners::Unknown => None,
    };
    Listeners::Known { apps, idle_since }
}

fn update(shared: &Shared, apps: Option<Vec<String>>) {
    let mut cur = shared.listeners.lock().unwrap();
    let next = next_state(&cur, apps, Instant::now());
    let apps_of = |l: &Listeners| match l {
        Listeners::Known { apps, .. } => Some(apps.clone()),
        Listeners::Unknown => None,
    };
    if apps_of(&cur) != apps_of(&next) {
        match apps_of(&next) {
            Some(a) if a.is_empty() => log::info!("no app is recording from the cable"),
            Some(a) => log::info!("recording from the cable: {}", a.join(", ")),
            None => log::info!("output is not a virtual cable: recording apps unknown"),
        }
    }
    *cur = next;
}

struct Watcher {
    enumerator: IMMDeviceEnumerator,
    own_pid: u32,
}

impl Watcher {
    fn new() -> windows::core::Result<Self> {
        unsafe {
            // Already initialized in another mode (e.g. by cpal) is fine too.
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            if hr != RPC_E_CHANGED_MODE {
                hr.ok()?;
            }
            let enumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            Ok(Self { enumerator, own_pid: std::process::id() })
        }
    }

    /// Process names of the apps with an active recording session on the
    /// capture endpoint called `name`, or None if there is no such endpoint.
    fn recording_apps(&self, name: &str) -> Option<Vec<String>> {
        unsafe {
            let devices = self.enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE).ok()?;
            for i in 0..devices.GetCount().ok()? {
                let Ok(device) = devices.Item(i) else { continue };
                let Ok(props) = device.OpenPropertyStore(STGM_READ) else { continue };
                let Ok(friendly) = props.GetValue(&PKEY_Device_FriendlyName) else { continue };
                if friendly.to_string() != name {
                    continue;
                }
                let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None).ok()?;
                let sessions = manager.GetSessionEnumerator().ok()?;
                let mut apps = Vec::new();
                for j in 0..sessions.GetCount().ok()? {
                    let Ok(session) = sessions.GetSession(j) else { continue };
                    if session.GetState().ok() != Some(AudioSessionStateActive) {
                        continue;
                    }
                    let pid = session
                        .cast::<IAudioSessionControl2>()
                        .and_then(|s| s.GetProcessId())
                        .unwrap_or(0);
                    if pid != self.own_pid {
                        apps.push(process_name(pid));
                    }
                }
                apps.sort();
                apps.dedup();
                return Some(apps);
            }
            None
        }
    }
}

/// "Discord.exe" for a process id, or "pid N" if it cannot be read.
fn process_name(pid: u32) -> String {
    if pid == 0 {
        return "system".into();
    }
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return format!("pid {pid}");
        };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        match r {
            Ok(()) => {
                let path = String::from_utf16_lossy(&buf[..len as usize]);
                path.rsplit('\\').next().unwrap_or(&path).to_string()
            }
            Err(_) => format!("pid {pid}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_capture_side_of_a_cable() {
        assert_eq!(
            capture_twin("CABLE Input (VB-Audio Virtual Cable)").as_deref(),
            Some("CABLE Output (VB-Audio Virtual Cable)")
        );
        assert_eq!(capture_twin("Speakers (Realtek(R) Audio)"), None);
    }

    #[test]
    fn idle_time_starts_when_an_app_stops_recording() {
        let idle = |l: &Listeners| match l {
            Listeners::Known { idle_since, .. } => *idle_since,
            Listeners::Unknown => panic!("unknown"),
        };
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        // Nothing has recorded since the PC app started: no idle time to wait for.
        let l = next_state(&Listeners::Unknown, Some(vec![]), at(0));
        assert_eq!(idle(&l), None);
        let l = next_state(&l, Some(vec!["Discord.exe".into()]), at(1));
        assert_eq!(idle(&l), None);
        let l = next_state(&l, Some(vec![]), at(2));
        assert_eq!(idle(&l), Some(at(2)));
        let l = next_state(&l, Some(vec![]), at(3));
        assert_eq!(idle(&l), Some(at(2)));
        assert!(matches!(next_state(&l, None, at(4)), Listeners::Unknown));
    }

    /// Prints who records from the cable right now (`cargo test -- --ignored --nocapture`).
    #[test]
    #[ignore = "needs VB-Cable"]
    fn prints_recording_apps() {
        let twin = capture_twin("CABLE Input (VB-Audio Virtual Cable)").unwrap();
        println!("{twin}: {:?}", Watcher::new().unwrap().recording_apps(&twin));
    }

    /// Records from the cable briefly and checks that this process shows up.
    #[test]
    #[ignore = "needs VB-Cable"]
    fn sees_a_recording_app() {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        let twin = capture_twin("CABLE Input (VB-Audio Virtual Cable)").unwrap();
        let device = cpal::default_host()
            .input_devices()
            .unwrap()
            .find(|d| d.description().is_ok_and(|n| n.name() == twin))
            .expect("CABLE Output");
        let config = device.default_input_config().unwrap().config();
        let stream = device
            .build_input_stream(config, |_: &[f32], _: &cpal::InputCallbackInfo| {}, |e| panic!("{e}"), None)
            .unwrap();
        stream.play().unwrap();
        std::thread::sleep(Duration::from_millis(500));
        // Count this process too.
        let watcher = Watcher { own_pid: 0, ..Watcher::new().unwrap() };
        let apps = watcher.recording_apps(&twin).unwrap();
        println!("while recording: {apps:?}");
        assert!(apps.iter().any(|a| a.starts_with("micdroid")), "{apps:?}");
        drop(stream);
        std::thread::sleep(Duration::from_millis(500));
        println!("after: {:?}", watcher.recording_apps(&twin));
    }
}
