//! Starting on login: a desktop entry in `~/.config/autostart`, which every
//! desktop that follows the XDG autostart spec runs (and systemd's
//! xdg-autostart generator, for the rest).
//!
//! Desktops can switch an entry off without deleting it, with `Hidden=true`
//! or GNOME's `X-GNOME-Autostart-enabled=false`. That counts as off here too,
//! and turning it on from the menu writes the entry afresh.

use std::path::{Path, PathBuf};

fn entry() -> Option<PathBuf> {
    Some(crate::paths::xdg("XDG_CONFIG_HOME", ".config")?.join("autostart").join("hoi4-presence.desktop"))
}

pub fn is_enabled() -> bool {
    entry().and_then(|p| std::fs::read_to_string(p).ok()).is_some_and(|e| !switched_off(&e))
}

pub fn set(enabled: bool) {
    let Some(p) = entry() else { return };
    if !enabled {
        let _ = std::fs::remove_file(p);
        return;
    }
    let Some(text) = wanted() else { return };
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&p, text);
}

/// If starting on login is on, points it at this copy of the app, in case
/// the file was moved since. Writes only when something changed.
pub fn refresh() {
    let Some(current) = entry().and_then(|p| std::fs::read_to_string(p).ok()) else { return };
    if !switched_off(&current) && Some(current) != wanted() {
        set(true);
    }
}

fn wanted() -> Option<String> {
    // An AppImage runs from a new mount each time; `APPIMAGE` is the file itself.
    let exe = std::env::var_os("APPIMAGE").map(PathBuf::from).or_else(|| std::env::current_exe().ok())?;
    Some(desktop_entry(&exe))
}

fn switched_off(entry: &str) -> bool {
    entry.lines().any(|l| {
        let l = l.replace(' ', "");
        l.eq_ignore_ascii_case("Hidden=true") || l.eq_ignore_ascii_case("X-GNOME-Autostart-enabled=false")
    })
}

fn desktop_entry(exe: &Path) -> String {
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

    #[test]
    fn entries_switched_off_by_the_desktop_count_as_off() {
        let e = desktop_entry(Path::new("/opt/hoi4-presence"));
        assert!(!switched_off(&e));
        assert!(switched_off(&format!("{e}Hidden=true\n")));
        assert!(switched_off(&e.replace("X-GNOME-Autostart-enabled=true", "X-GNOME-Autostart-enabled=false")));
    }
}
