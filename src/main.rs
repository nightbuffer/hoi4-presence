#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Layout: `tracker` works out what the player is doing from file events and
//! does no I/O; `save`, `gamedata`, `flags` and `view` turn that into text;
//! `session` feeds the tracker from the real game and `discord` sends the
//! result; `os` holds everything platform-specific, including the main loop.

mod config;
mod discord;
mod flags;
mod gamedata;
mod icon;
mod json;
mod log;
mod os;
mod paths;
mod save;
mod session;
mod tracker;
mod view;

use config::Config;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

const TITLE: &str = "HOI4 Presence";

/// What the main thread and a session thread share.
pub struct Shared {
    cfg: Mutex<Config>,
    status: Mutex<String>,
}

/// A panic elsewhere must not lock everyone out, so poisoning is ignored.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    pub fn config(&self) -> Config {
        lock(&self.cfg).clone()
    }

    pub fn update_config(&self, change: impl FnOnce(&mut Config)) {
        let mut c = lock(&self.cfg);
        change(&mut c);
        c.save();
    }

    pub fn status(&self) -> String {
        lock(&self.status).clone()
    }

    /// Returns whether it changed.
    pub fn set_status(&self, text: String) -> bool {
        let mut s = lock(&self.status);
        let changed = *s != text;
        *s = text;
        changed
    }
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("--version" | "-V") => {
            println!("hoi4-presence {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Some(other) => {
            eprintln!("unknown argument: {other}\nusage: hoi4-presence [--version]");
            std::process::exit(2);
        }
        None => {}
    }

    os::prepare_process();
    if !os::single_instance() {
        os::tell(TITLE, "HOI4 Presence is already running. Its icon is in the notification area.");
        return;
    }
    log::init();
    os::autostart::refresh();

    let mut cfg = Config::load();
    if !cfg.first_run_done {
        let system = if cfg!(windows) { "Windows" } else { "your computer" };
        let yes = os::ask(
            TITLE,
            &format!(
                "Start HOI4 Presence when you sign in to {system}?\n\n\
                 It stays in the notification area and only does something while Hearts of Iron IV \
                 is open. Country and date update each time the game saves, so leave autosave on. \
                 You can change this later from its icon."
            ),
        );
        os::autostart::set(yes);
        cfg.first_run_done = true;
        cfg.save();
    }

    let shared = Arc::new(Shared { cfg: Mutex::new(cfg), status: Mutex::new(view::status_line(None)) });
    os::run(shared);
}

/// Follows a game that was just found on a thread of its own. The thread ends
/// when the game closes; a panic in it is logged and ends only that session.
/// `changed(false)` is called when the status line changes and `changed(true)`
/// once, last, as the thread finishes.
pub fn start_session(
    game: os::Game,
    shared: Arc<Shared>,
    changed: impl Fn(bool) + Send + 'static,
) -> Option<JoinHandle<()>> {
    let spawned = std::thread::Builder::new()
        .name("session".into())
        // Plenty for this code; the default reserves 2 MB per thread.
        .stack_size(256 * 1024)
        .spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                session::run(game, &shared, &|| changed(false))
            }));
            changed(true);
        });
    match spawned {
        Ok(t) => Some(t),
        Err(e) => {
            crate::log!("could not start the session thread: {e}");
            None
        }
    }
}
