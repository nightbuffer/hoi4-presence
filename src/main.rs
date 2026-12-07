#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod config;
mod flags;
mod gamedata;
mod icon;
mod log;
mod monitor;
mod paths;
mod presence;
mod process;
mod save;
mod tracker;
#[cfg(target_os = "linux")]
mod ui_linux;
#[cfg(windows)]
mod ui_windows;

#[cfg(target_os = "linux")]
use ui_linux as ui;
#[cfg(windows)]
use ui_windows as ui;

use config::Config;
use monitor::{Monitor, State};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracker::Activity;

const TITLE: &str = "HOI4 Presence";

/// What the tray and the watcher thread share.
pub struct Shared {
    pub cfg: Mutex<Config>,
    status: Mutex<String>,
}

impl Shared {
    pub fn status(&self) -> String {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--version" | "-V") => {
            println!("hoi4-presence {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        #[cfg(feature = "export")]
        Some("export-flags") => return export_flags(&args),
        Some(other) => {
            eprintln!("unknown argument: {other}\nusage: hoi4-presence [--version]");
            std::process::exit(2);
        }
        None => {}
    }

    if !single_instance() {
        ui::tell(TITLE, "HOI4 Presence is already running. Its icon is in the notification area.");
        return;
    }
    log::init();
    autostart::refresh();
    run_efficiently();

    let mut cfg = Config::load();
    if !cfg.first_run_done {
        let system = if cfg!(windows) { "Windows" } else { "your computer" };
        let yes = ui::ask(
            TITLE,
            &format!(
                "Start HOI4 Presence when you sign in to {system}?\n\n\
                 It stays in the notification area and only does something while Hearts of Iron IV \
                 is open. You can change this later from its icon."
            ),
        );
        autostart::set(yes);
        cfg.first_run_done = true;
        cfg.save();
    }

    let shared = Arc::new(Shared { cfg: Mutex::new(cfg), status: Mutex::new(status_text(&State::NotRunning)) });
    let for_worker = shared.clone();
    ui::run(shared, move |waker| {
        let spawned = std::thread::Builder::new().name("watcher".into()).spawn(move || watcher(for_worker, waker));
        if let Err(e) = spawned {
            crate::log!("could not start the watcher: {e}");
        }
    });
}

/// Watches the game and keeps Discord and the tray up to date.
fn watcher(shared: Arc<Shared>, waker: ui::Waker) {
    lower_thread_priority();
    let mut monitor = Monitor::new();
    let mut presence = presence::Presence::new();
    loop {
        let cfg = shared.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
        // A bug in one look must not stop the app; start the next look fresh.
        let looked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let max_wait = if presence.pending(&monitor.state(), &cfg) { 1 } else { 30 };
            monitor.next(Duration::from_secs(max_wait));
            let state = monitor.state();
            presence.update(&state, &cfg);
            state
        }));
        let state = match looked {
            Ok(s) => s,
            Err(_) => {
                monitor = Monitor::new();
                std::thread::sleep(Duration::from_secs(5));
                continue;
            }
        };
        let text = status_text(&state);
        let mut status = shared.status.lock().unwrap_or_else(|e| e.into_inner());
        if *status != text {
            *status = text;
            drop(status);
            waker.status_changed();
        }
    }
}

/// The first line of the tray menu.
fn status_text(state: &State) -> String {
    let State::Running { activity, .. } = state else {
        return "Hearts of Iron IV isn't running".to_string();
    };
    match activity {
        Activity::Unknown => "Hearts of Iron IV is running".to_string(),
        Activity::Starting { percent } | Activity::Loading { percent, .. } => format!("Loading, {percent}%"),
        Activity::MainMenu => "In the main menu".to_string(),
        Activity::ChoosingCountry => "Starting a new campaign".to_string(),
        Activity::MultiplayerMenu => "In the multiplayer menu".to_string(),
        Activity::MultiplayerLobby => "In a multiplayer game".to_string(),
        Activity::Playing(None) => "In a campaign".to_string(),
        Activity::Playing(Some(c)) => match c.date {
            Some(d) => format!("{}, {} {}", c.country, d.month_name(), d.year),
            None => c.country.clone(),
        },
    }
}

/// Marks the whole process as background work: Windows then schedules it on
/// efficient cores at low clock speeds (EcoQoS). The game is never slowed down
/// for it.
fn run_efficiently() {
    #[cfg(windows)]
    // SAFETY: passes a correctly sized, initialised struct about this process.
    unsafe {
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetProcessInformation,
        };
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        };
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&state as *const PROCESS_POWER_THROTTLING_STATE).cast(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
    }
}

/// The watcher gives way to everything else, the game first of all.
fn lower_thread_priority() {
    #[cfg(windows)]
    // SAFETY: changes only the calling thread's priority.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST};
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
    }
    #[cfg(target_os = "linux")]
    // SAFETY: on Linux, PRIO_PROCESS with a thread id sets that thread's nice value.
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        libc::setpriority(libc::PRIO_PROCESS, tid, 10);
    }
}

#[cfg(windows)]
fn single_instance() -> bool {
    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    let name: Vec<u16> = "Local\\hoi4-presence\0".encode_utf16().collect();
    // SAFETY: NUL-terminated name. The handle is kept open for the life of
    // the process on purpose: it is what marks this instance as running.
    unsafe {
        let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        !h.is_null() && GetLastError() != ERROR_ALREADY_EXISTS
    }
}

/// An abstract Unix socket: it lives only as long as this process, so a crash
/// can't leave a stale lock behind. Named per user, since the abstract
/// namespace is shared by everyone on the machine.
#[cfg(target_os = "linux")]
fn single_instance() -> bool {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixListener};
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let Ok(addr) = SocketAddr::from_abstract_name(format!("hoi4-presence-{uid}")) else { return true };
    match UnixListener::bind_addr(&addr) {
        Ok(l) => {
            std::mem::forget(l);
            true
        }
        Err(_) => false,
    }
}

#[cfg(feature = "export")]
fn export_flags(args: &[String]) {
    let (Some(game), Some(out)) = (args.get(1), args.get(2)) else {
        eprintln!("usage: hoi4-presence export-flags <game folder> <output folder>");
        std::process::exit(2);
    };
    match flags::export(game.as_ref(), out.as_ref()) {
        Ok(n) => println!("exported {n} flags"),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_lines() {
        assert_eq!(status_text(&State::NotRunning), "Hearts of Iron IV isn't running");
        let s = State::Running { since_ms: 0, activity: Activity::Starting { percent: 40 } };
        assert_eq!(status_text(&s), "Loading, 40%");
    }
}
