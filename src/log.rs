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
    let line = format!("{} {msg}\n", utc(secs));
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

/// `2026-12-07 14:55:01Z`, from seconds since 1970. The calendar part is
/// Howard Hinnant's `civil_from_days`, which is exact for every date here.
fn utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}Z", rem / 3600, rem / 60 % 60, rem % 60)
}

#[macro_export]
macro_rules! log {
    ($($t:tt)*) => { $crate::log::write(&format!($($t)*)) };
}

#[cfg(test)]
mod tests {
    #[test]
    fn timestamps() {
        assert_eq!(super::utc(0), "1970-01-01 00:00:00Z");
        assert_eq!(super::utc(951_782_400), "2000-02-29 00:00:00Z");
        assert_eq!(super::utc(1_796_654_445), "2026-12-07 14:40:45Z");
    }
}
