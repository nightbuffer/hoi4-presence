//! The main thread: one wait for everything.
//!
//! While the game isn't running, the app is a single thread asleep in
//! `MsgWaitForMultipleObjectsEx` on three things: window messages (the icon
//! and its menu), a change notification on the HOI4 user folder, and one on
//! the taskbar colour setting. The game writes its logs into that folder the
//! moment it starts, which wakes the thread to look for it. A slow timeout
//! covers the rare case the folder can't be watched (the game never run yet,
//! or Documents on a network share), and a very slow one a missed change.
//! Nothing else runs until then.
//!
//! When the game is found, a session thread follows it (see `session.rs`) and
//! the wait swaps the folder for that thread's handle, which is signalled
//! when the game closes and the thread ends.

use super::tray::{self, Item, PERSONALIZE_KEY, Tray, WM_TRAY};
use super::{Finder, OwnedHandle, autostart, trim_memory, wide};
use crate::{Shared, paths, view};
use std::cell::RefCell;
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::JoinHandle;
use windows_sys::Win32::Foundation::{
    HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, LRESULT, POINT, WAIT_OBJECT_0, WPARAM,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FindCloseChangeNotification,
    FindFirstChangeNotificationW, FindNextChangeNotification,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET, RegNotifyChangeKeyValue, RegOpenKeyExW,
};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE};
use windows_sys::Win32::UI::Shell::{NIN_SELECT, NINF_KEY};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
    PM_REMOVE, PeekMessageW, PostMessageW, QS_ALLINPUT, RegisterClassW, RegisterWindowMessageW, TranslateMessage,
    WM_APP, WM_CONTEXTMENU, WM_QUIT, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};

/// Enter or Space on the focused icon; the bindings lack this name.
const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;
/// Posted by the session thread when the status line changes.
const WM_STATUS: u32 = WM_APP + 2;
/// How often to look for the game when no folder can be watched.
const FALLBACK_LOOK_MS: u32 = 60_000;
/// A look now and then even while the folder is watched: Windows may report
/// writes to cached files late, and a missed game is worse than one wakeup
/// every ten minutes.
const SAFETY_LOOK_MS: u32 = 600_000;

const ID_COUNTRY: usize = 1;
const ID_FLAG: usize = 2;
const ID_IDEOLOGY: usize = 3;
const ID_DATE: usize = 4;
const ID_START: usize = 5;
const ID_EXIT: usize = 6;
const ID_DIFFICULTY: usize = 7;
const ID_SUB_IDEOLOGY: usize = 8;

/// What the window procedure saw, handled by the loop afterwards. Keeping the
/// procedure this simple means no state is borrowed while a menu's own
/// message loop runs.
enum Event {
    Menu(POINT),
    Status,
    TaskbarCreated,
}

thread_local! {
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    static TASKBAR_CREATED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

pub fn run(shared: Arc<Shared>) {
    // Nothing here takes typed text, so the input method and text services
    // (IMM32, MSCTF) needn't attach to the window and stay loaded.
    // SAFETY: u32::MAX means every thread of this process; no other effect.
    unsafe { windows_sys::Win32::UI::Input::Ime::ImmDisableIME(u32::MAX) };
    tray::follow_dark_mode();
    let hwnd = window();
    if hwnd.is_null() {
        crate::log!("could not create the window");
        return;
    }
    let mut app = App {
        tray: Tray::new(hwnd, tip(&shared)),
        hwnd,
        shared,
        finder: Finder::new(),
        session: None,
        folder: None,
        theme: Theme::watch(),
    };
    app.look_for_game();
    // Start-up touched pages it won't need again (DLL set-up, the config,
    // the first look); let them go now rather than when memory runs short.
    if app.session.is_none() {
        trim_memory();
    }
    app.wait_loop();
}

struct App {
    hwnd: HWND,
    shared: Arc<Shared>,
    tray: Tray,
    finder: Finder,
    session: Option<JoinHandle<()>>,
    folder: Option<FolderWatch>,
    theme: Option<Theme>,
}

impl App {
    fn wait_loop(&mut self) {
        loop {
            // Rebuilt each time: which handles matter depends on whether a session runs.
            let mut handles: Vec<HANDLE> = Vec::with_capacity(3);
            let theme = self.theme.as_ref().map(|t| push(&mut handles, t.event.0));
            let session = self.session.as_ref().map(|s| push(&mut handles, s.as_raw_handle()));
            let folder = self.folder.as_ref().filter(|_| self.session.is_none()).map(|f| push(&mut handles, f.0));
            let timeout = match (&self.session, folder) {
                (Some(_), _) => INFINITE,
                (None, Some(_)) => SAFETY_LOOK_MS,
                (None, None) => FALLBACK_LOOK_MS,
            };

            // SAFETY: every handle in the list stays open until the call returns.
            let r = unsafe {
                MsgWaitForMultipleObjectsEx(
                    handles.len() as u32,
                    handles.as_ptr(),
                    timeout,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                )
            };
            let signalled = r.wrapping_sub(WAIT_OBJECT_0) as usize;
            if signalled == handles.len() {
                if !self.pump_messages() {
                    return;
                }
            } else if Some(signalled) == theme {
                if let Some(t) = &self.theme {
                    t.arm();
                }
                self.tray.refresh_icon();
                tray::refresh_menu_theme();
            } else if Some(signalled) == session {
                self.session_ended();
            } else if Some(signalled) == folder {
                if let Some(f) = &self.folder {
                    f.arm();
                }
                self.look_for_game();
            } else {
                // Timed out (or a handle failed): look, and try watching again.
                self.look_for_game();
            }
        }
    }

    /// Returns false on quit.
    fn pump_messages(&mut self) -> bool {
        // SAFETY: standard message loop on the thread that owns the window.
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                if msg.message == WM_QUIT {
                    return false;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        while let Some(e) = EVENTS.with(|q| q.borrow_mut().pop()) {
            match e {
                Event::Status => self.tray.set_tip(tip(&self.shared)),
                Event::TaskbarCreated => {
                    self.tray.refresh_icon();
                    self.tray.add();
                }
                Event::Menu(at) => {
                    if !self.show_menu(at) {
                        return false;
                    }
                    // Clicks made while the menu was open are already handled.
                    EVENTS.with(|q| q.borrow_mut().retain(|e| !matches!(e, Event::Menu(_))));
                }
            }
        }
        true
    }

    fn look_for_game(&mut self) {
        if self.session.is_some() {
            return;
        }
        if self.folder.is_none() {
            self.folder = FolderWatch::new();
        }
        let Some(game) = self.finder.find() else { return };
        // The folder will be busy while the game runs; it's watched again afterwards.
        self.folder = None;
        let hwnd = self.hwnd as isize;
        // The end is seen from the thread handle; only status changes need a message.
        let changed = move |_ended: bool| {
            // SAFETY: posting to a window that lives as long as the process.
            unsafe { PostMessageW(hwnd as HWND, WM_STATUS, 0, 0) };
        };
        self.session = crate::start_session(game, self.shared.clone(), changed);
    }

    fn session_ended(&mut self) {
        if let Some(t) = self.session.take() {
            let _ = t.join();
        }
        self.shared.set_status(view::status_line(None));
        self.tray.set_tip(tip(&self.shared));
        trim_memory();
        self.look_for_game();
    }

    /// Returns false if Exit was chosen.
    fn show_menu(&mut self, at: POINT) -> bool {
        let c = self.shared.config();
        let shows = [
            Item { id: ID_COUNTRY, label: "Show country", checked: c.show_country, enabled: true },
            // The flag only shows next to the country name.
            Item { id: ID_FLAG, label: "Show flag", checked: c.show_flag, enabled: c.show_country },
            Item { id: ID_IDEOLOGY, label: "Show ideology", checked: c.show_ideology, enabled: true },
            Item {
                id: ID_SUB_IDEOLOGY,
                label: "Leader's ideology",
                checked: c.show_sub_ideology,
                enabled: c.show_ideology,
            },
            Item { id: ID_DATE, label: "Show date", checked: c.show_date, enabled: true },
            Item { id: ID_DIFFICULTY, label: "Show difficulty", checked: c.show_difficulty, enabled: true },
        ];
        let app = [
            Item { id: ID_START, label: "Start with Windows", checked: autostart::is_enabled(), enabled: true },
            Item { id: ID_EXIT, label: "Exit", checked: false, enabled: true },
        ];
        match tray::menu(self.hwnd, at, &self.shared.status(), &[&shows, &app]) {
            Some(ID_EXIT) => return false,
            Some(ID_START) => autostart::set(!autostart::is_enabled()),
            Some(id) => self.shared.update_config(|c| match id {
                ID_COUNTRY => c.show_country = !c.show_country,
                ID_FLAG => c.show_flag = !c.show_flag,
                ID_IDEOLOGY => c.show_ideology = !c.show_ideology,
                ID_DATE => c.show_date = !c.show_date,
                ID_DIFFICULTY => c.show_difficulty = !c.show_difficulty,
                ID_SUB_IDEOLOGY => c.show_sub_ideology = !c.show_sub_ideology,
                _ => {}
            }),
            None => {}
        }
        true
    }
}

fn push(handles: &mut Vec<HANDLE>, h: HANDLE) -> usize {
    handles.push(h);
    handles.len() - 1
}

fn tip(shared: &Shared) -> String {
    format!("{}: {}", crate::TITLE, shared.status())
}

/// A change notification on the HOI4 user folder and everything in it.
struct FolderWatch(HANDLE);

impl FolderWatch {
    fn new() -> Option<FolderWatch> {
        let dir: PathBuf = paths::user_dir()?;
        let path = wide(&dir.to_string_lossy());
        // SAFETY: NUL-terminated path; the handle is closed on drop.
        let h = unsafe {
            FindFirstChangeNotificationW(
                path.as_ptr(),
                1,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE,
            )
        };
        (h != INVALID_HANDLE_VALUE && !h.is_null()).then_some(FolderWatch(h))
    }

    fn arm(&self) {
        // SAFETY: valid change notification handle.
        unsafe { FindNextChangeNotification(self.0) };
    }
}

impl Drop for FolderWatch {
    fn drop(&mut self) {
        // SAFETY: closed once, here.
        unsafe { FindCloseChangeNotification(self.0) };
    }
}

/// A change notification on the taskbar colour setting.
struct Theme {
    key: HKEY,
    event: OwnedHandle,
}

impl Theme {
    fn watch() -> Option<Theme> {
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: NUL-terminated path, live out-pointer, default event attributes.
        unsafe {
            if RegOpenKeyExW(HKEY_CURRENT_USER, wide(PERSONALIZE_KEY).as_ptr(), 0, KEY_NOTIFY, &mut key) != 0 {
                return None;
            }
            let event = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
            if event.is_null() {
                return None;
            }
            let t = Theme { key, event: OwnedHandle(event) };
            t.arm();
            Some(t)
        }
    }

    /// Notifications fire once; this asks for the next one. Registered from
    /// the main thread, which lives as long as the registration must.
    fn arm(&self) {
        // SAFETY: key and event are valid for the life of self.
        unsafe { RegNotifyChangeKeyValue(self.key, 0, REG_NOTIFY_CHANGE_LAST_SET, self.event.0, 1) };
    }
}

/// A hidden top-level window. Not a message-only window: those don't get
/// the broadcast that tells apps Explorer has restarted.
fn window() -> HWND {
    let class = wide("hoi4-presence");
    // SAFETY: the class name outlives the calls; the window is never shown.
    unsafe {
        TASKBAR_CREATED.set(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()));
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
        RegisterClassW(&wc);
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let event = match msg {
        WM_TRAY => match (lp & 0xffff) as u32 {
            // Left click, keyboard selection, right click: the coordinates
            // of the icon come in `wp` with version 4 notifications.
            NIN_SELECT | NIN_KEYSELECT | WM_CONTEXTMENU => {
                Some(Event::Menu(POINT { x: (wp & 0xffff) as i16 as i32, y: ((wp >> 16) & 0xffff) as i16 as i32 }))
            }
            _ => None,
        },
        WM_STATUS => Some(Event::Status),
        m if m != 0 && m == TASKBAR_CREATED.get() => Some(Event::TaskbarCreated),
        // SAFETY: forwarding the arguments the system passed in.
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    };
    if let Some(e) = event {
        EVENTS.with(|q| q.borrow_mut().insert(0, e));
    }
    0
}
