//! Starting with Windows: a value under the current user's Run key, which
//! needs no admin rights and shows up in Task Manager's Startup apps.
//!
//! Task Manager and Settings can switch an entry off without removing it;
//! they record that under `StartupApproved\Run`. That counts as off here too,
//! and turning it on from the menu clears it.

use super::wide;
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const NAME: &str = "HOI4 Presence";

pub fn is_enabled() -> bool {
    run_value().is_some() && !disabled_in_task_manager()
}

pub fn set(enabled: bool) {
    // SAFETY: strings are NUL-terminated and sizes match the values.
    unsafe {
        if enabled {
            let Some(cmd) = command() else { return };
            let value = wide(&cmd);
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                wide(RUN).as_ptr(),
                wide(NAME).as_ptr(),
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            );
            RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(APPROVED).as_ptr(), wide(NAME).as_ptr());
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(RUN).as_ptr(), wide(NAME).as_ptr());
        }
    }
}

/// If starting with Windows is on, points it at this copy of the app, in case
/// the file was moved since. Writes only when something changed.
pub fn refresh() {
    if let Some(current) = run_value()
        && Some(current) != command()
    {
        set(true);
    }
}

fn command() -> Option<String> {
    Some(format!("\"{}\"", std::env::current_exe().ok()?.display()))
}

fn run_value() -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: strings are NUL-terminated; buf is `len` bytes.
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(RUN).as_ptr(),
            wide(NAME).as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut len,
        ) == 0
    };
    let chars = (len as usize / 2).saturating_sub(1);
    ok.then(|| String::from_utf16_lossy(&buf[..chars.min(buf.len())]))
}

/// Task Manager stores 12 bytes; an odd first byte means switched off.
fn disabled_in_task_manager() -> bool {
    let mut buf = [0u8; 12];
    let mut len = buf.len() as u32;
    // SAFETY: strings are NUL-terminated; buf is `len` bytes.
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(APPROVED).as_ptr(),
            wide(NAME).as_ptr(),
            RRF_RT_REG_BINARY,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut len,
        ) == 0
    };
    ok && len > 0 && buf[0] & 1 == 1
}
