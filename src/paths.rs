//! Where HOI4 and this app keep their files.
//!
//! The game's own folder is learned from the files it has open (see the
//! tracker); these are only the places it is looked for before that.

use std::path::PathBuf;

/// The HOI4 user folder: saves, settings, logs, mod descriptors.
pub fn user_dir() -> Option<PathBuf> {
    candidates().into_iter().map(|d| d.join("Paradox Interactive").join("Hearts of Iron IV")).find(|d| d.is_dir())
}

fn candidates() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if cfg!(windows) {
        // Asks Windows for the Documents folder, so a OneDrive-moved one works too.
        v.extend(dirs::document_dir());
    } else {
        // Native build, then Steam's Flatpak, then Proton's Windows prefix.
        v.extend(dirs::data_local_dir());
        if let Some(home) = dirs::home_dir() {
            v.push(home.join(".var/app/com.valvesoftware.Steam/.local/share"));
            for steam in [".steam/steam", ".local/share/Steam", ".var/app/com.valvesoftware.Steam/.local/share/Steam"] {
                v.push(home.join(steam).join("steamapps/compatdata/394360/pfx/drive_c/users/steamuser/Documents"));
            }
        }
    }
    v
}

/// Settings: `%APPDATA%\hoi4-presence` or `$XDG_CONFIG_HOME/hoi4-presence`.
pub fn config_dir() -> Option<PathBuf> {
    ensure(dirs::config_dir()?.join("hoi4-presence"))
}

/// The log: `%LOCALAPPDATA%\hoi4-presence` or `$XDG_STATE_HOME/hoi4-presence`.
pub fn log_dir() -> Option<PathBuf> {
    ensure(dirs::state_dir().or_else(dirs::data_local_dir)?.join("hoi4-presence"))
}

fn ensure(d: PathBuf) -> Option<PathBuf> {
    std::fs::create_dir_all(&d).ok()?;
    Some(d)
}
