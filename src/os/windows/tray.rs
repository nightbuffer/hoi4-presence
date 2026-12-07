//! The notification area icon and its menu, with plain Shell and USER calls.

use super::wide;
use crate::icon::{self, Style};
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS, DeleteObject,
};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetSystemMetrics, HICON, ICONINFO,
    MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, PostMessageW, SM_CXSMICON, SM_MENUDROPALIGNMENT,
    SetForegroundWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTALIGN, TPM_RIGHTBUTTON,
    TrackPopupMenuEx, WM_APP, WM_NULL,
};

/// The message the icon sends to the window when clicked.
pub const WM_TRAY: u32 = WM_APP + 1;

pub const PERSONALIZE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

pub struct Tray {
    hwnd: HWND,
    icon: HICON,
    tip: String,
}

impl Tray {
    pub fn new(hwnd: HWND, tip: String) -> Tray {
        let mut t = Tray { hwnd, icon: make_icon(), tip };
        t.add();
        t
    }

    /// Adds the icon. Also needed after Explorer restarts, and at sign-in
    /// when the app may start before the taskbar exists.
    pub fn add(&mut self) {
        let mut d = self.data();
        // SAFETY: the struct is fully initialised and sized.
        unsafe {
            if Shell_NotifyIconW(NIM_ADD, &d) != 0 {
                d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                Shell_NotifyIconW(NIM_SETVERSION, &d);
            }
        }
    }

    pub fn set_tip(&mut self, tip: String) {
        self.tip = tip;
        // SAFETY: as in `add`.
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &self.data()) };
    }

    /// Redraws the icon for the current taskbar colour and size.
    pub fn refresh_icon(&mut self) {
        let old = std::mem::replace(&mut self.icon, make_icon());
        // SAFETY: as in `add`; the old icon is no longer referenced afterwards.
        unsafe {
            Shell_NotifyIconW(NIM_MODIFY, &self.data());
            DestroyIcon(old);
        }
    }

    fn data(&self) -> NOTIFYICONDATAW {
        // SAFETY: an all-zero NOTIFYICONDATAW is valid; fields are set below.
        let mut d: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        d.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        d.hWnd = self.hwnd;
        d.uID = 1;
        d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        d.uCallbackMessage = WM_TRAY;
        d.hIcon = self.icon;
        let tip: Vec<u16> = self.tip.encode_utf16().take(d.szTip.len() - 1).collect();
        d.szTip[..tip.len()].copy_from_slice(&tip);
        d
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // SAFETY: removes the icon this struct added; the handle is ours.
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &self.data());
            DestroyIcon(self.icon);
        }
    }
}

pub struct Item<'a> {
    pub id: usize,
    pub label: &'a str,
    pub checked: bool,
    pub enabled: bool,
}

/// Shows a menu at `at` and returns the chosen item's id. The menu is built
/// fresh each time, so it always shows the current state.
pub fn menu(hwnd: HWND, at: POINT, title: &str, groups: &[&[Item]]) -> Option<usize> {
    // SAFETY: the menu is created, shown and destroyed here; strings outlive the calls.
    unsafe {
        let m = CreatePopupMenu();
        AppendMenuW(m, MF_STRING | MF_GRAYED, 0, wide(title).as_ptr());
        for group in groups {
            AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
            for it in *group {
                let mut flags = MF_STRING;
                if it.checked {
                    flags |= MF_CHECKED;
                }
                if !it.enabled {
                    flags |= MF_GRAYED;
                }
                AppendMenuW(m, flags, it.id, wide(it.label).as_ptr());
            }
        }
        // Without this the menu doesn't close when clicking elsewhere.
        SetForegroundWindow(hwnd);
        let align = if GetSystemMetrics(SM_MENUDROPALIGNMENT) != 0 { TPM_RIGHTALIGN } else { TPM_LEFTALIGN };
        let flags = align | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY;
        let chosen = TrackPopupMenuEx(m, flags, at.x, at.y, hwnd, std::ptr::null());
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(m);
        (chosen > 0).then_some(chosen as usize)
    }
}

/// Lets menus follow the dark or light app setting. Windows has no public
/// switch for this; `SetPreferredAppMode` is uxtheme.dll's export #135, the
/// one Explorer itself uses, called here with "allow dark".
pub fn follow_dark_mode() {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    // SAFETY: loads a system library and calls two exports by ordinal with
    // the signatures they have had since Windows 10 1809. Missing exports
    // (older systems) are skipped.
    unsafe {
        let lib = LoadLibraryExW(wide("uxtheme.dll").as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if lib.is_null() {
            return;
        }
        if let Some(f) = GetProcAddress(lib, 135 as *const u8) {
            let set_preferred_app_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            set_preferred_app_mode(1);
        }
        flush_menu_themes(lib);
    }
}

/// Call after the app colour setting changes.
pub fn refresh_menu_theme() {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    // SAFETY: uxtheme.dll is already loaded by `follow_dark_mode` if it exists.
    unsafe {
        let lib = GetModuleHandleW(wide("uxtheme.dll").as_ptr());
        if !lib.is_null() {
            flush_menu_themes(lib);
        }
    }
}

/// SAFETY: `lib` must be a handle to uxtheme.dll.
unsafe fn flush_menu_themes(lib: windows_sys::Win32::Foundation::HMODULE) {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: export #136, `FlushMenuThemes`, takes and returns nothing.
    unsafe {
        if let Some(f) = GetProcAddress(lib, 136 as *const u8) {
            let flush: unsafe extern "system" fn() = std::mem::transmute(f);
            flush();
        }
    }
}

fn taskbar_is_light() -> bool {
    let mut v = 0u32;
    let mut len = 4u32;
    // SAFETY: strings are NUL-terminated; v is a 4-byte buffer.
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(PERSONALIZE_KEY).as_ptr(),
            wide("SystemUsesLightTheme").as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut v as *mut u32).cast(),
            &mut len,
        ) == 0
    };
    ok && v == 1
}

/// The flag in the taskbar's opposite colour, at the size the notification
/// area uses at the current display scale.
fn make_icon() -> HICON {
    let style = if taskbar_is_light() { Style::Dark } else { Style::Light };
    // SAFETY: plain metric query.
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 256) as u32;
    let rgba = icon::rgba(style, size);
    // SAFETY: a top-down 32-bit DIB of `size` squared pixels is created and
    // filled within its bounds; both bitmaps are deleted once the icon owns
    // copies of them.
    unsafe {
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size as i32,
            biHeight: -(size as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(std::ptr::null_mut(), &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if color.is_null() || bits.is_null() {
            return std::ptr::null_mut();
        }
        let out = std::slice::from_raw_parts_mut(bits.cast::<u8>(), rgba.len());
        for (o, &[r, g, b, a]) in out.as_chunks_mut::<4>().0.iter_mut().zip(rgba.as_chunks::<4>().0) {
            *o = [b, g, r, a];
        }
        // With a colour bitmap that has alpha, an all-zero mask is ignored.
        // Monochrome bitmap rows are padded to 16 bits.
        let mask_bits = vec![0u8; (size.div_ceil(16) * 2 * size) as usize];
        let mask = CreateBitmap(size as i32, size as i32, 1, 1, mask_bits.as_ptr().cast());
        let info = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&info);
        DeleteObject(color);
        DeleteObject(mask);
        icon
    }
}
