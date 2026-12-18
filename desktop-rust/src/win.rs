//! Small Win32 helpers: autostart registry entry, single-instance guard and
//! bringing an existing window to the front.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::Arc;

use anyhow::{Context, Result};
use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
    INFINITE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, IsIconic, SetForegroundWindow, ShowWindow, ASFW_ANY, SW_RESTORE,
    SW_SHOW,
};
use winreg::enums::HKEY_CURRENT_USER;
use winreg::RegKey;

use crate::controller::Controller;

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

// ---------------------------------------------------------------- autostart

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "MicDroid";
/// Entry written by versions released as "USB Mic".
const LEGACY_RUN_VALUE: &str = "USB Mic";

fn autostart_command() -> Result<String> {
    let exe = std::env::current_exe().context("locating micdroid.exe")?;
    Ok(format!("\"{}\" --background", exe.display()))
}

/// Add or remove the per-user "run at logon" entry (no admin rights needed).
pub fn set_autostart(enabled: bool) -> Result<()> {
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(RUN_KEY)
        .context("opening the Run registry key")?;
    let _ = key.delete_value(LEGACY_RUN_VALUE);
    if enabled {
        key.set_value(RUN_VALUE, &autostart_command()?)
            .context("writing the Run registry value")?;
    } else {
        match key.delete_value(RUN_VALUE) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).context("deleting the Run registry value"),
        }
    }
    Ok(())
}

// ---------------------------------------------------------- single instance

const MUTEX_NAME: &str = "Local\\MicDroid.SingleInstance";
const SHOW_EVENT_NAME: &str = "Local\\MicDroid.ShowWindow";

/// Held for the lifetime of the process.
pub struct InstanceGuard {
    _mutex: HANDLE,
    show_event: HANDLE,
}

// The raw handles are only used for kernel calls that are thread-safe.
unsafe impl Send for InstanceGuard {}
unsafe impl Sync for InstanceGuard {}

/// Returns None if another MicDroid process is already running.
pub fn acquire_instance() -> Option<InstanceGuard> {
    unsafe {
        let mutex = CreateMutexW(std::ptr::null(), 0, wide(MUTEX_NAME).as_ptr());
        if mutex.is_null() || GetLastError() == ERROR_ALREADY_EXISTS {
            return None;
        }
        // auto-reset event, initially unsignalled
        let show_event = CreateEventW(std::ptr::null(), 0, 0, wide(SHOW_EVENT_NAME).as_ptr());
        Some(InstanceGuard { _mutex: mutex, show_event })
    }
}

/// Ask the already-running instance to show its window.
pub fn signal_existing_instance() {
    unsafe {
        // Let the other process take the foreground (we have it right now).
        AllowSetForegroundWindow(ASFW_ANY);
        let ev = OpenEventW(EVENT_MODIFY_STATE, 0, wide(SHOW_EVENT_NAME).as_ptr());
        if !ev.is_null() {
            SetEvent(ev);
        }
    }
}

/// Wait for "show" requests from later launches and open the window.
pub fn listen_for_show_requests(guard: Arc<InstanceGuard>, ctl: Arc<Controller>) {
    if guard.show_event.is_null() {
        return;
    }
    std::thread::Builder::new()
        .name("instance-listener".into())
        .spawn(move || loop {
            let r = unsafe { WaitForSingleObject(guard.show_event, INFINITE) };
            if r != 0 {
                return; // WAIT_OBJECT_0 == 0; anything else means the handle is gone
            }
            ctl.request_open();
        })
        .expect("spawn instance listener");
}

// ------------------------------------------------------------------ windows

pub fn bring_to_front(hwnd: isize) {
    let h = hwnd as windows_sys::Win32::Foundation::HWND;
    unsafe {
        if IsIconic(h) != 0 {
            ShowWindow(h, SW_RESTORE);
        } else {
            ShowWindow(h, SW_SHOW);
        }
        SetForegroundWindow(h);
    }
}
