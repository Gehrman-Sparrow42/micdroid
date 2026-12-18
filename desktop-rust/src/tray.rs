//! Notification-area (tray) icon with its own thread and Win32 message loop,
//! so it keeps working while the window is closed.
//!
//! Left click opens the window; right click shows the menu. The icon colour
//! follows the stream state: grey = no phone, amber = waiting, green =
//! streaming, red = muted or error.

use std::cell::RefCell;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};

use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PostThreadMessageW, SetTimer, TranslateMessage, MSG, WM_APP,
    WM_TIMER,
};

use crate::controller::{Controller, Status};
use crate::icon_draw::render_icon;

const WM_QUIT_APP: u32 = WM_APP + 1;
const ICON_SIZE: u32 = 32;
const REFRESH_MS: u32 = 500;

struct Ids {
    open: MenuId,
    mute: MenuId,
    autostart: MenuId,
    quit: MenuId,
}
static IDS: OnceLock<Ids> = OnceLock::new();

struct TrayUi {
    icon: TrayIcon,
    mute: CheckMenuItem,
    autostart: CheckMenuItem,
    shown: Option<(Status, String)>,
}

thread_local! {
    // Tray objects are !Send; they live on (and are only touched from) the
    // tray thread. Event handlers run on this thread too, inside
    // DispatchMessage, so they can reach this.
    static TRAY: RefCell<Option<TrayUi>> = const { RefCell::new(None) };
}

fn status_color(s: Status) -> [u8; 3] {
    match s {
        Status::Idle => [0x6E, 0x76, 0x81],
        Status::Waiting => [0xD2, 0x99, 0x22],
        Status::Streaming => [0x2E, 0xA0, 0x43],
        Status::Muted | Status::Error => [0xDA, 0x36, 0x33],
    }
}

fn make_icon(s: Status) -> Option<Icon> {
    Icon::from_rgba(render_icon(ICON_SIZE, status_color(s)), ICON_SIZE, ICON_SIZE).ok()
}

/// Ask the tray thread to remove its icon and exit the process.
pub fn post_quit(tray_thread: u32) -> bool {
    unsafe { PostThreadMessageW(tray_thread, WM_QUIT_APP, 0, 0) != 0 }
}

pub fn spawn(ctl: Arc<Controller>) {
    std::thread::Builder::new()
        .name("tray".into())
        .spawn(move || {
            if let Err(e) = run(ctl.clone()) {
                log::error!("tray icon unavailable: {e:#}");
                ctl.tray_thread.store(0, Ordering::Release);
            }
        })
        .expect("spawn tray thread");
}

fn run(ctl: Arc<Controller>) -> anyhow::Result<()> {
    let settings = ctl.settings();
    let open = MenuItem::new("Open MicDroid", true, None);
    let mute = CheckMenuItem::new("Mute", true, settings.muted, None);
    let autostart = CheckMenuItem::new("Start with Windows", true, settings.autostart, None);
    let quit = MenuItem::new("Quit", true, None);
    let menu = Menu::new();
    menu.append_items(&[
        &open,
        &PredefinedMenuItem::separator(),
        &mute,
        &autostart,
        &PredefinedMenuItem::separator(),
        &quit,
    ])?;
    let _ = IDS.set(Ids {
        open: open.id().clone(),
        mute: mute.id().clone(),
        autostart: autostart.id().clone(),
        quit: quit.id().clone(),
    });

    let (status, text) = ctl.status();
    let icon = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip(tooltip(&text))
        .with_icon(make_icon(status).ok_or_else(|| anyhow::anyhow!("bad icon"))?)
        .build()?;
    TRAY.with(|t| {
        *t.borrow_mut() = Some(TrayUi { icon, mute, autostart, shown: Some((status, text)) })
    });

    {
        let ctl = ctl.clone();
        TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| match e {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
            | TrayIconEvent::DoubleClick { button: MouseButton::Left, .. } => ctl.request_open(),
            _ => {}
        }));
    }
    {
        let ctl = ctl.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| on_menu(&ctl, &e.id))));
    }

    ctl.tray_thread.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
    unsafe { SetTimer(std::ptr::null_mut(), 0, REFRESH_MS, None) };
    log::info!("tray icon ready");

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        let r = unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };
        if r <= 0 {
            break;
        }
        match msg.message {
            WM_TIMER if msg.hwnd.is_null() => refresh(&ctl),
            WM_QUIT_APP => exit_app(&ctl),
            _ => unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }
    }
    Ok(())
}

fn tooltip(text: &str) -> String {
    // Windows truncates tray tooltips at 127 characters.
    let mut t = format!("MicDroid - {text}");
    if t.chars().count() > 127 {
        t = t.chars().take(124).collect::<String>() + "...";
    }
    t
}

fn refresh(ctl: &Controller) {
    let (status, text) = ctl.status();
    let settings = ctl.settings();
    TRAY.with(|t| {
        let mut t = t.borrow_mut();
        let Some(ui) = t.as_mut() else { return };
        if ui.shown.as_ref() != Some(&(status, text.clone())) {
            if ui.shown.as_ref().map(|s| s.0) != Some(status) {
                let _ = ui.icon.set_icon(make_icon(status));
            }
            let _ = ui.icon.set_tooltip(Some(tooltip(&text)));
            ui.shown = Some((status, text));
        }
        // Keep check marks in sync with changes made in the window.
        if ui.mute.is_checked() != settings.muted {
            ui.mute.set_checked(settings.muted);
        }
        if ui.autostart.is_checked() != settings.autostart {
            ui.autostart.set_checked(settings.autostart);
        }
    });
}

fn on_menu(ctl: &Controller, id: &MenuId) {
    let Some(ids) = IDS.get() else { return };
    if *id == ids.open {
        ctl.request_open();
    } else if *id == ids.mute {
        ctl.set_muted(!ctl.settings().muted);
    } else if *id == ids.autostart {
        let want = !ctl.settings().autostart;
        if let Err(e) = ctl.set_autostart(want) {
            log::error!("autostart: {e:#}");
        }
    } else if *id == ids.quit {
        exit_app(ctl);
    }
    // The menu toggles check marks by itself; re-sync with the real state.
    refresh(ctl);
}

fn exit_app(ctl: &Controller) -> ! {
    ctl.save();
    // Dropping the TrayIcon removes it from the notification area right away
    // instead of leaving a ghost icon until the user hovers it.
    TRAY.with(|t| t.borrow_mut().take());
    log::info!("quit");
    std::process::exit(0);
}
