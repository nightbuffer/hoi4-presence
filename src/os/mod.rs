//! Everything that differs between Windows and Linux. The rest of the app is
//! the same on both and does no platform calls of its own.
//!
//! Each platform provides: finding the game and reading its open files
//! (`Finder`, `Game`, `Files`), the main loop with the panel icon (`run`),
//! starting with the system (`autostart`), and a few process settings.
//!
//! Nothing here reads the game's memory, injects anything or changes the game
//! process. It asks the operating system the same question Process Explorer
//! or `ls /proc/<pid>/fd` answer: which files does this process have open,
//! and how far has it read into them.

use crate::tracker::Opened;
use std::path::PathBuf;
use std::time::SystemTime;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;

/// Files the game opened and closed since the last look.
#[derive(Default)]
pub struct Diff {
    pub opened: Vec<Opened>,
    pub closed: Vec<PathBuf>,
    /// Handles (or descriptors) the game has in total.
    pub total: usize,
}

/// The running game as seen from this app. On Linux the game may run in a
/// container (Flatpak Steam, Steam's runtime) with its own view of the file
/// system, so paths go through the game.
pub trait GamePaths {
    fn started(&self) -> SystemTime;
    fn install_dir(&self) -> Option<PathBuf>;
    fn still_running(&self) -> bool;
}
