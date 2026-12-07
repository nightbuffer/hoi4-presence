//! The main thread: one `poll` for everything.
//!
//! While the game isn't running, the app is a single thread asleep in `poll`
//! on three descriptors: the D-Bus connection (the panel icon and its menu),
//! an inotify watch on the HOI4 user folder, and an eventfd the session
//! thread writes to. The game writes its logs into that folder the moment it
//! starts, which wakes the thread to look for it. If no folder can be watched
//! yet (the game never run), it looks once a minute instead.
//!
//! When the game is found, the folder watch is dropped (the game keeps it
//! busy) and a session thread follows the game (see `session.rs`). The
//! thread wakes this one through the eventfd when the status line changes
//! and once more when it ends.

use super::tray::{self, MenuState, Tray};
use super::{Finder, autostart, trim_memory};
use crate::{Shared, paths, view};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

const FALLBACK_LOOK_MS: i32 = 60_000;

pub fn run(shared: Arc<Shared>) {
    // SAFETY: eventfd returns a new descriptor or -1.
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if fd < 0 {
        crate::log!("could not create an eventfd: {}", std::io::Error::last_os_error());
        return;
    }
    // SAFETY: fd was just created and is owned only here.
    let wake = Arc::new(unsafe { OwnedFd::from_raw_fd(fd) });
    let tray = match Tray::new() {
        Ok(t) => Some(t),
        Err(e) => {
            crate::log!("no session bus, running without a panel icon: {e}");
            None
        }
    };
    let mut app = App {
        shared,
        tray,
        finder: Finder::new(),
        session: None,
        ended: Arc::new(AtomicBool::new(false)),
        wake,
        folder: None,
    };
    app.look_for_game();
    app.wait_loop();
}

struct App {
    shared: Arc<Shared>,
    tray: Option<Tray>,
    finder: Finder,
    session: Option<JoinHandle<()>>,
    /// Set by the session thread as it ends, before it writes to `wake`.
    ended: Arc<AtomicBool>,
    wake: Arc<OwnedFd>,
    folder: Option<FolderWatch>,
}

impl App {
    fn wait_loop(&mut self) {
        loop {
            let mut fds = Vec::with_capacity(3);
            let mut add = |fd: RawFd| {
                fds.push(libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
                fds.len() - 1
            };
            let wake = add(self.wake.as_raw_fd());
            let bus = self.tray.as_ref().map(|t| add(t.fd()));
            let folder = self.folder.as_ref().filter(|_| self.session.is_none()).map(|f| add(f.fd.as_raw_fd()));
            let queued = self.tray.as_ref().is_some_and(Tray::pending);
            let timeout = if queued {
                0
            } else if self.session.is_some() || folder.is_some() {
                -1
            } else {
                FALLBACK_LOOK_MS
            };

            // SAFETY: fds is a live array of fds.len() entries.
            let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
            if n < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                crate::log!("poll failed: {}", std::io::Error::last_os_error());
                return;
            }
            let ready = |i: Option<usize>| i.is_some_and(|i| fds[i].revents != 0);

            if ready(Some(wake)) {
                drain(self.wake.as_raw_fd());
                if self.ended.swap(false, Ordering::AcqRel) {
                    self.session_ended();
                } else if let Some(t) = &mut self.tray {
                    t.changed();
                }
            }
            if (queued || ready(bus)) && !self.handle_bus() {
                return;
            }
            if ready(folder) {
                if let Some(f) = &self.folder {
                    drain(f.fd.as_raw_fd());
                }
                self.look_for_game();
            }
            if n == 0 && !queued {
                self.look_for_game();
            }
        }
    }

    /// Returns false if Quit was chosen.
    fn handle_bus(&mut self) -> bool {
        let state = self.menu_state();
        let Some(tray) = &mut self.tray else { return true };
        let clicked = match tray.process(&state) {
            Ok(c) => c,
            Err(e) => {
                crate::log!("lost the session bus, carrying on without a panel icon: {e}");
                self.tray = None;
                return true;
            }
        };
        for id in &clicked {
            match *id {
                tray::ID_QUIT => return false,
                tray::ID_START => autostart::set(!autostart::is_enabled()),
                id => self.shared.update_config(|c| match id {
                    tray::ID_COUNTRY => c.show_country = !c.show_country,
                    tray::ID_FLAG => c.show_flag = !c.show_flag,
                    tray::ID_IDEOLOGY => c.show_ideology = !c.show_ideology,
                    tray::ID_DATE => c.show_date = !c.show_date,
                    tray::ID_DIFFICULTY => c.show_difficulty = !c.show_difficulty,
                    tray::ID_SUB_IDEOLOGY => c.show_sub_ideology = !c.show_sub_ideology,
                    _ => {}
                }),
            }
        }
        if !clicked.is_empty() {
            tray.changed();
        }
        true
    }

    fn menu_state(&self) -> MenuState {
        let c = self.shared.config();
        MenuState {
            status: self.shared.status(),
            show_country: c.show_country,
            show_flag: c.show_flag,
            show_ideology: c.show_ideology,
            show_date: c.show_date,
            show_difficulty: c.show_difficulty,
            show_sub_ideology: c.show_sub_ideology,
            start_on_login: autostart::is_enabled(),
        }
    }

    fn look_for_game(&mut self) {
        if self.session.is_some() {
            return;
        }
        if self.folder.is_none() {
            self.folder = FolderWatch::new();
        }
        let Some(game) = self.finder.find() else { return };
        // The folder will be busy while the game runs; it's watched again afterwards.
        self.folder = None;
        let (wake, ended) = (self.wake.clone(), self.ended.clone());
        let changed = move |end: bool| {
            if end {
                ended.store(true, Ordering::Release);
            }
            let one: u64 = 1;
            // SAFETY: an eventfd takes an 8-byte counter increment.
            unsafe { libc::write(wake.as_raw_fd(), (&one as *const u64).cast(), 8) };
        };
        self.session = crate::start_session(game, self.shared.clone(), changed);
    }

    fn session_ended(&mut self) {
        if let Some(t) = self.session.take() {
            let _ = t.join();
        }
        self.shared.set_status(view::status_line(None));
        if let Some(t) = &mut self.tray {
            t.changed();
        }
        trim_memory();
        self.look_for_game();
    }
}

/// Reads whatever is waiting so the descriptor stops being ready.
fn drain(fd: RawFd) {
    let mut buf = [0u8; 4096];
    // SAFETY: reads into a live buffer of the given size; the fd is non-blocking.
    while unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
}

/// inotify watches on every HOI4 user folder that exists, and their `logs`.
/// The game opens files there as soon as it starts.
struct FolderWatch {
    fd: OwnedFd,
}

impl FolderWatch {
    fn new() -> Option<FolderWatch> {
        // SAFETY: inotify_init1 returns a new descriptor or -1.
        let raw = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if raw < 0 {
            return None;
        }
        // SAFETY: raw was just created and is owned only here.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let mask = libc::IN_OPEN | libc::IN_CREATE | libc::IN_MODIFY | libc::IN_MOVED_TO;
        let mut watched = 0;
        for dir in paths::user_dirs() {
            for d in [dir.join("logs"), dir] {
                let Ok(c) = std::ffi::CString::new(d.as_os_str().as_encoded_bytes()) else { continue };
                // SAFETY: NUL-terminated path; the watch goes when fd closes.
                if unsafe { libc::inotify_add_watch(raw, c.as_ptr(), mask) } >= 0 {
                    watched += 1;
                }
            }
        }
        (watched > 0).then_some(FolderWatch { fd })
    }
}
