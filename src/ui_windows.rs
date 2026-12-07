//! The notification area icon and its menu on Windows.
//!
//! A plain Win32 message loop on the main thread. The watcher thread wakes it
//! by posting to a message-only window rather than to the thread: menus run
//! their own message loop while open, and that loop drops thread messages but
//! delivers window messages.

use crate::icon;
use crate::{Shared, autostart};
use std::cell::RefCell;
use std::sync::Arc;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET, RegNotifyChangeKeyValue, RegOpenKeyExW,
};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG, PostMessageW, RegisterClassW,
    TranslateMessage, WM_APP, WNDCLASSW,
};

const WM_STATUS: u32 = WM_APP + 1;
const WM_THEME: u32 = WM_APP + 2;

struct Ui {
    shared: Arc<Shared>,
    tray: Option<TrayIcon>,
    status: MenuItem,
    country: CheckMenuItem,
    flag: CheckMenuItem,
    ideology: CheckMenuItem,
    date: CheckMenuItem,
    start: CheckMenuItem,
    quit: MenuItem,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// Lets another thread wake the UI. A window handle is only a number.
#[derive(Clone, Copy)]
pub struct Waker(isize);

impl Waker {
    pub fn status_changed(self) {
        // SAFETY: posting to a window that lives as long as the process.
        unsafe { PostMessageW(self.0 as HWND, WM_STATUS, 0, 0) };
    }
}

/// Runs the tray until Quit. `start_worker` is handed a waker once the window exists.
pub fn run(shared: Arc<Shared>, start_worker: impl FnOnce(Waker)) {
    let hwnd = message_window();
    let waker = Waker(hwnd as isize);
    watch_theme(waker);

    let c = shared.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let ui = Ui {
        status: MenuItem::new(shared.status(), false, None),
        country: CheckMenuItem::new("Show country", true, c.show_country, None),
        flag: CheckMenuItem::new("Show flag", c.show_country, c.show_flag, None),
        ideology: CheckMenuItem::new("Show ideology", true, c.show_ideology, None),
        date: CheckMenuItem::new("Show date", true, c.show_date, None),
        start: CheckMenuItem::new("Start with Windows", true, autostart::is_enabled(), None),
        quit: MenuItem::new("Exit", true, None),
        tray: None,
        shared,
    };
    let menu = Menu::new();
    let _ = menu.append_items(&[
        &ui.status,
        &PredefinedMenuItem::separator(),
        &ui.country,
        &ui.flag,
        &ui.ideology,
        &ui.date,
        &PredefinedMenuItem::separator(),
        &ui.start,
        &ui.quit,
    ]);
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(true)
        .with_tooltip(ui.tooltip())
        .with_icon(tray_icon())
        .build();
    let mut ui = ui;
    match tray {
        Ok(t) => ui.tray = Some(t),
        Err(e) => crate::log!("tray icon: {e}"),
    }
    UI.with(|u| *u.borrow_mut() = Some(ui));
    start_worker(waker);

    let events = MenuEvent::receiver();
    // SAFETY: standard message loop on the thread that owns the windows.
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
            while let Ok(e) = events.try_recv() {
                if !UI.with(|u| u.borrow().as_ref().is_some_and(|ui| ui.on_menu(&e))) {
                    // Remove the icon before leaving, or it lingers until hovered.
                    UI.with(|u| u.borrow_mut().take());
                    return;
                }
            }
        }
    }
}

fn tray_icon() -> Icon {
    let style = icon::current();
    Icon::from_rgba(icon::rgba(style), icon::SIZE, icon::SIZE).expect("icon size matches its pixels")
}

impl Ui {
    fn tooltip(&self) -> String {
        format!("HOI4 Presence: {}", self.shared.status())
    }

    /// Returns false when the app should exit.
    fn on_menu(&self, e: &MenuEvent) -> bool {
        if e.id == self.quit.id() {
            return false;
        }
        if e.id == self.start.id() {
            autostart::set(self.start.is_checked());
            return true;
        }
        // The flag only shows next to the country name.
        self.flag.set_enabled(self.country.is_checked());
        let mut c = self.shared.cfg.lock().unwrap_or_else(|e| e.into_inner());
        c.show_country = self.country.is_checked();
        c.show_flag = self.flag.is_checked();
        c.show_ideology = self.ideology.is_checked();
        c.show_date = self.date.is_checked();
        c.save();
        true
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_STATUS => UI.with(|u| {
            if let Some(ui) = u.borrow().as_ref() {
                ui.status.set_text(ui.shared.status());
                if let Some(t) = &ui.tray {
                    let _ = t.set_tooltip(Some(ui.tooltip()));
                }
            }
        }),
        WM_THEME => UI.with(|u| {
            if let Some(t) = u.borrow().as_ref().and_then(|ui| ui.tray.as_ref()) {
                let _ = t.set_icon(Some(tray_icon()));
            }
        }),
        // SAFETY: forwarding the arguments the system passed in.
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    0
}

fn message_window() -> HWND {
    let class: Vec<u16> = "hoi4-presence\0".encode_utf16().collect();
    // SAFETY: the class name outlives the calls; a message-only window has no UI.
    unsafe {
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
        RegisterClassW(&wc);
        CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    }
}

/// Redraws the icon when the taskbar switches between light and dark. The
/// thread sleeps on a registry change notification, so it costs nothing.
fn watch_theme(waker: Waker) {
    let spawned = std::thread::Builder::new().name("theme".into()).stack_size(64 * 1024).spawn(move || {
        let path: Vec<u16> = format!("{}\0", icon::PERSONALIZE_KEY).encode_utf16().collect();
        // SAFETY: plain registry calls; key and event live for the thread's life.
        unsafe {
            let mut key: HKEY = std::ptr::null_mut();
            if RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, KEY_NOTIFY, &mut key) != 0 {
                return;
            }
            let event = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
            if event.is_null() {
                return;
            }
            let mut last = icon::current();
            loop {
                if RegNotifyChangeKeyValue(key, 0, REG_NOTIFY_CHANGE_LAST_SET, event, 1) != 0 {
                    return;
                }
                WaitForSingleObject(event, INFINITE);
                let now = icon::current();
                if now != last {
                    last = now;
                    PostMessageW(waker.0 as HWND, WM_THEME, 0, 0);
                }
            }
        }
    });
    if let Err(e) = spawned {
        crate::log!("theme watcher: {e}");
    }
}

/// A Yes/No question in a standard Windows message box.
pub fn ask(title: &str, text: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONQUESTION, MB_YESNO, MessageBoxW};
    let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    // SAFETY: NUL-terminated strings; no owner window.
    unsafe {
        MessageBoxW(std::ptr::null_mut(), w(text).as_ptr(), w(title).as_ptr(), MB_YESNO | MB_ICONQUESTION) == IDYES
    }
}

/// A plain information message box.
pub fn tell(title: &str, text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK, MessageBoxW};
    let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    // SAFETY: NUL-terminated strings; no owner window.
    unsafe { MessageBoxW(std::ptr::null_mut(), w(text).as_ptr(), w(title).as_ptr(), MB_OK | MB_ICONINFORMATION) };
}
