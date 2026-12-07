//! Where HOI4 and this app keep their files.
//!
//! The game's own folder is learned from the files it has open (see the
//! tracker); [`user_dirs`] are only the places it is looked for before that.

use std::path::PathBuf;

/// Folders that may hold the HOI4 user folder (saves, settings, logs), most
/// likely first. Not all of them exist.
pub fn user_dirs() -> Vec<PathBuf> {
    let mut docs = Vec::new();
    #[cfg(windows)]
    docs.extend(win::documents());
    #[cfg(not(windows))]
    {
        // Native build, then Steam's Flatpak, then Proton's Windows prefix.
        docs.extend(xdg("XDG_DATA_HOME", ".local/share"));
        if let Some(home) = home() {
            docs.push(home.join(".var/app/com.valvesoftware.Steam/.local/share"));
            for steam in [".steam/steam", ".local/share/Steam", ".var/app/com.valvesoftware.Steam/.local/share/Steam"] {
                docs.push(home.join(steam).join("steamapps/compatdata/394360/pfx/drive_c/users/steamuser/Documents"));
            }
        }
    }
    docs.into_iter().map(|d| d.join("Paradox Interactive").join("Hearts of Iron IV")).collect()
}

/// The HOI4 user folder, if the game has been run here.
pub fn user_dir() -> Option<PathBuf> {
    user_dirs().into_iter().find(|d| d.is_dir())
}

/// Settings: `%APPDATA%\hoi4-presence` or `$XDG_CONFIG_HOME/hoi4-presence`.
pub fn config_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let base = win::env("APPDATA");
    #[cfg(not(windows))]
    let base = xdg("XDG_CONFIG_HOME", ".config");
    ensure(base?.join("hoi4-presence"))
}

/// The log: `%LOCALAPPDATA%\hoi4-presence` or `$XDG_STATE_HOME/hoi4-presence`.
pub fn log_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let base = win::env("LOCALAPPDATA");
    #[cfg(not(windows))]
    let base = xdg("XDG_STATE_HOME", ".local/state");
    ensure(base?.join("hoi4-presence"))
}

fn ensure(d: PathBuf) -> Option<PathBuf> {
    std::fs::create_dir_all(&d).ok()?;
    Some(d)
}

#[cfg(not(windows))]
pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// An XDG base folder: the variable if it holds an absolute path (the spec
/// says to ignore relative ones), otherwise its default under `$HOME`.
#[cfg(not(windows))]
pub fn xdg(var: &str, default: &str) -> Option<PathBuf> {
    match std::env::var_os(var).map(PathBuf::from) {
        Some(p) if p.is_absolute() => Some(p),
        _ => Some(home()?.join(default)),
    }
}

/// Without the shell's folder calls: those load `windows.storage.dll`, COM
/// and RPC into the process, about a megabyte that would stay for its whole
/// life to answer three questions asked once.
#[cfg(windows)]
mod win {
    use crate::os::wide;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW};

    /// Windows sets these for every sign-in session.
    pub fn env(name: &str) -> Option<PathBuf> {
        std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute())
    }

    /// Where Documents really is, OneDrive or a moved folder included: the
    /// value Explorer keeps for it, which the known-folder API reads too.
    pub fn documents() -> Option<PathBuf> {
        let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders");
        let mut buf = [0u16; 1024];
        let mut len = (buf.len() * 2) as u32;
        // SAFETY: NUL-terminated strings; buf is `len` bytes. RegGetValueW
        // expands REG_EXPAND_SZ values (`%USERPROFILE%\Documents`) itself.
        let ok = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                wide("Personal").as_ptr(),
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut len,
            )
        } == 0;
        let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
        let from_registry = ok.then(|| PathBuf::from(std::ffi::OsString::from_wide(&buf[..n])));
        from_registry.filter(|p| p.is_absolute()).or_else(|| Some(env("USERPROFILE")?.join("Documents")))
    }
}
