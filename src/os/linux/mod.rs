//! Linux: the panel icon over D-Bus, the idle wait, and `/proc` access.
//! Works on any distribution: it needs only the kernel and, for the icon, a
//! session bus. Built against musl it has no library dependencies at all.

mod app;
pub mod autostart;
mod dbus;
mod process;
mod tray;

pub use app::run;
pub use process::{Files, Finder, Game};

use std::process::{Command, Stdio};

/// Lets the kernel batch this process's timer wakeups with others', up to
/// 50 ms late. Nothing here needs better timing, and fewer separate wakeups
/// let the CPU stay in deep sleep longer. Threads started later inherit it.
pub fn prepare_process() {
    // SAFETY: PR_SET_TIMERSLACK takes a plain number and affects only this thread.
    unsafe { libc::prctl(libc::PR_SET_TIMERSLACK, 50_000_000 as libc::c_ulong, 0, 0, 0) };
}

/// The session thread gives way to everything else, the game first of all.
/// On Linux, priority (niceness) is per thread when given a thread id.
pub fn lower_thread_priority() {
    // SAFETY: gettid has no preconditions; setpriority changes only this thread.
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        libc::setpriority(libc::PRIO_PROCESS as _, tid, 10);
    }
}

/// Hands back the memory a game session used. glibc keeps freed memory for
/// reuse unless asked; musl's allocator returns it on its own.
pub fn trim_memory() {
    #[cfg(target_env = "gnu")]
    // SAFETY: malloc_trim only releases free memory.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// An abstract Unix socket: it lives only as long as this process, so a crash
/// can't leave a stale lock behind. Named per user, since the abstract
/// namespace is shared by everyone on the machine.
pub fn single_instance() -> bool {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixListener};
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let Ok(addr) = SocketAddr::from_abstract_name(format!("hoi4-presence-{uid}")) else { return true };
    match UnixListener::bind_addr(&addr) {
        Ok(l) => {
            // Kept open for the life of the process on purpose.
            std::mem::forget(l);
            true
        }
        Err(_) => false,
    }
}

/// A Yes/No question through the desktop's own dialog tool. With neither
/// kdialog nor zenity installed the answer is No, which the menu can change.
pub fn ask(title: &str, text: &str) -> bool {
    let kde = || Command::new("kdialog").args(["--title", title, "--yesno", text]).stderr(Stdio::null()).status();
    let gtk = || {
        Command::new("zenity")
            .args(["--question", "--title", title, "--text", text, "--no-wrap"])
            .stderr(Stdio::null())
            .status()
    };
    let first = if prefers_kde() { kde().or_else(|_| gtk()) } else { gtk().or_else(|_| kde()) };
    first.is_ok_and(|s| s.success())
}

/// A plain message through the desktop's own dialog tool, or the terminal.
pub fn tell(title: &str, text: &str) {
    let kde = || Command::new("kdialog").args(["--title", title, "--msgbox", text]).stderr(Stdio::null()).status();
    let gtk = || {
        Command::new("zenity")
            .args(["--info", "--title", title, "--text", text, "--no-wrap"])
            .stderr(Stdio::null())
            .status()
    };
    let shown = if prefers_kde() { kde().or_else(|_| gtk()) } else { gtk().or_else(|_| kde()) };
    if shown.is_err() {
        eprintln!("{text}");
    }
}

fn prefers_kde() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.split(':').any(|d| d.eq_ignore_ascii_case("KDE")))
}
