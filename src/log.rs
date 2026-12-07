//! A small log of what the app saw and sent, for bug reports. It holds no
//! more than the current run and the one before (`log.txt`, `log.old.txt`),
//! and each is capped in size.

use std::fs::File;
use std::io::Write;
use std::sync::Mutex;

const MAX_BYTES: u64 = 512 * 1024;

struct Log {
    file: File,
    written: u64,
}

static LOG: Mutex<Option<Log>> = Mutex::new(None);

pub fn init() {
    let Some(dir) = crate::paths::log_dir() else { return };
    let path = dir.join("log.txt");
    let _ = std::fs::rename(&path, dir.join("log.old.txt"));
    if let Ok(file) = File::create(path) {
        *lock() = Some(Log { file, written: 0 });
    }
    // Panics end up in the log instead of nowhere (there's no console).
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        write(&format!("panic: {info}"));
        default(info);
    }));
    write(&format!("hoi4-presence {} on {}", env!("CARGO_PKG_VERSION"), std::env::consts::OS));
}

fn lock() -> std::sync::MutexGuard<'static, Option<Log>> {
    // A panic while logging must not stop all later logging.
    LOG.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn write(msg: &str) {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let line = format!("{secs} {msg}\n");
    if cfg!(debug_assertions) {
        eprint!("{line}");
    }
    let mut guard = lock();
    let Some(log) = guard.as_mut() else { return };
    if log.written >= MAX_BYTES {
        return;
    }
    if log.file.write_all(line.as_bytes()).is_ok() {
        log.written += line.len() as u64;
        if log.written >= MAX_BYTES {
            let _ = log.file.write_all(b"(log full; later lines are dropped)\n");
        }
    }
}

#[macro_export]
macro_rules! log {
    ($($t:tt)*) => { $crate::log::write(&format!($($t)*)) };
}
