//! Starting with the system: a value under the current user's Run key on
//! Windows, an XDG autostart entry on Linux. Neither needs admin rights.

/// If starting with the system is on, points it at this copy of the app, in
/// case the file was moved since it was turned on.
pub fn refresh() {
    if is_enabled() {
        set(true);
    }
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
    };

    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const NAME: &str = "HOI4 Presence";

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    pub fn is_enabled() -> bool {
        let mut len = 0u32;
        // SAFETY: strings are NUL-terminated; only the size is asked for.
        unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w(KEY).as_ptr(),
                w(NAME).as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut len,
            ) == 0
        }
    }

    pub fn set(enabled: bool) {
        // SAFETY: strings are NUL-terminated and the size matches the value.
        unsafe {
            if enabled {
                let Ok(exe) = std::env::current_exe() else { return };
                let value = w(&format!("\"{}\"", exe.display()));
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    w(KEY).as_ptr(),
                    w(NAME).as_ptr(),
                    REG_SZ,
                    value.as_ptr().cast(),
                    (value.len() * 2) as u32,
                );
            } else {
                RegDeleteKeyValueW(HKEY_CURRENT_USER, w(KEY).as_ptr(), w(NAME).as_ptr());
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::{Path, PathBuf};

    fn entry() -> Option<PathBuf> {
        Some(dirs::config_dir()?.join("autostart").join("hoi4-presence.desktop"))
    }

    pub fn is_enabled() -> bool {
        entry().is_some_and(|p| p.exists())
    }

    pub fn set(enabled: bool) {
        let Some(p) = entry() else { return };
        if !enabled {
            let _ = std::fs::remove_file(p);
            return;
        }
        // An AppImage runs from a new mount each time; `APPIMAGE` is the file itself.
        let exe = std::env::var_os("APPIMAGE").map(PathBuf::from).or_else(|| std::env::current_exe().ok());
        let Some(exe) = exe else { return };
        let _ = std::fs::create_dir_all(p.parent().unwrap_or(Path::new(".")));
        let _ = std::fs::write(&p, desktop_entry(&exe));
    }

    pub(super) fn desktop_entry(exe: &Path) -> String {
        format!(
            "[Desktop Entry]\nType=Application\nName=HOI4 Presence\n\
             Comment=Shows your Hearts of Iron IV campaign on Discord\nExec={}\n\
             Terminal=false\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n",
            quote_exec(&exe.to_string_lossy())
        )
    }

    /// Quoting for the `Exec` key, per the Desktop Entry spec: inside double
    /// quotes, `"`, `` ` ``, `$` and `\` are escaped with a backslash, and the
    /// backslash itself is escaped again because the value is a string.
    fn quote_exec(s: &str) -> String {
        let mut out = String::from("\"");
        for c in s.chars() {
            match c {
                '"' | '`' | '$' => {
                    out.push_str("\\\\");
                    out.push(c);
                }
                '\\' => out.push_str("\\\\\\\\"),
                '%' => out.push_str("%%"),
                _ => out.push(c),
            }
        }
        out.push('"');
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn exec_line_is_quoted() {
            let e = desktop_entry(Path::new("/home/a b/$x/hoi4-presence"));
            assert!(e.contains("Exec=\"/home/a b/\\\\$x/hoi4-presence\"\n"), "{e}");
            assert!(desktop_entry(Path::new("/opt/100%")).contains("Exec=\"/opt/100%%\""));
        }
    }
}

pub use imp::{is_enabled, set};
