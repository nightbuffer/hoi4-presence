use crate::os::{Diff, GamePaths};
use crate::tracker::Opened;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub struct Game {
    pub pid: u32,
    /// `/proc/<pid>/stat` start time, to notice the pid being reused.
    start_ticks: u64,
    started: SystemTime,
    /// `/proc/<pid>/root`, through which the game's own view of the file
    /// system is reachable, containers included. `None` if not allowed.
    root: Option<PathBuf>,
    cwd: Option<PathBuf>,
}

impl Game {
    fn open(pid: u32) -> Option<Game> {
        let start_ticks = start_ticks(pid)?;
        let root = PathBuf::from(format!("/proc/{pid}/root"));
        let root = fs::read_dir(&root).is_ok().then_some(root);
        let cwd = fs::read_link(format!("/proc/{pid}/cwd")).ok();
        Some(Game { pid, start_ticks, started: started_at(start_ticks), root, cwd })
    }

    /// A path the game sees, as this app can reach it.
    pub fn outside(&self, inside: &Path) -> PathBuf {
        match (&self.root, inside.strip_prefix("/")) {
            (Some(root), Ok(rel)) => root.join(rel),
            _ => inside.to_path_buf(),
        }
    }
}

impl GamePaths for Game {
    fn started(&self) -> SystemTime {
        self.started
    }
    /// Steam starts games in their install folder, native or Proton.
    fn install_dir(&self) -> Option<PathBuf> {
        self.cwd.as_deref().map(|c| self.outside(c))
    }
    fn still_running(&self) -> bool {
        start_ticks(self.pid) == Some(self.start_ticks)
    }
}

/// Field 22 of `/proc/<pid>/stat`: clock ticks after boot when it started.
fn start_ticks(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name in field 2 may contain spaces; fields after `)` are fixed.
    let after = &stat[stat.rfind(')')? + 2..];
    after.split(' ').nth(19)?.parse().ok()
}

fn started_at(ticks: u64) -> SystemTime {
    let boot = fs::read_to_string("/proc/stat")
        .ok()
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("btime ")?.trim().parse::<u64>().ok()));
    // SAFETY: sysconf has no preconditions.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
    match boot {
        Some(b) => UNIX_EPOCH + Duration::from_secs(b) + Duration::from_millis(ticks * 1000 / hz),
        None => SystemTime::now(),
    }
}

/// Native builds run as `hoi4`; under Proton, Wine names the process after the exe.
fn is_hoi4(pid: u32) -> bool {
    let Ok(comm) = fs::read_to_string(format!("/proc/{pid}/comm")) else { return false };
    let comm = comm.trim_end();
    if comm == "hoi4" || comm.eq_ignore_ascii_case("hoi4.exe") {
        return true;
    }
    if comm.starts_with("wine") || comm.ends_with("preloader") {
        let cmd = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let first = cmd.split(|&b| b == 0).next().unwrap_or_default();
        return String::from_utf8_lossy(first).to_lowercase().replace('\\', "/").ends_with("/hoi4.exe");
    }
    false
}

/// Looks for the game when asked. Only processes that appeared since the
/// last look are examined, so a look is a single directory read.
pub struct Finder {
    seen: HashSet<u32>,
}

impl Finder {
    pub fn new() -> Finder {
        Finder { seen: HashSet::new() }
    }

    pub fn find(&mut self) -> Option<Game> {
        let Ok(rd) = fs::read_dir("/proc") else { return None };
        let live: HashSet<u32> = rd.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).collect();
        self.seen.retain(|p| live.contains(p));
        for pid in live {
            if !self.seen.insert(pid) || !is_hoi4(pid) {
                continue;
            }
            if let Some(g) = Game::open(pid) {
                crate::log!("game found: pid {pid}, folder {:?}", g.cwd);
                self.seen.remove(&pid);
                return Some(g);
            }
        }
        None
    }
}

/// The game's open files, from `/proc/<pid>/fd`.
pub struct Files {
    fds: HashMap<usize, PathBuf>,
}

impl Files {
    pub fn new() -> Files {
        Files { fds: HashMap::new() }
    }

    /// Descriptor numbers are reused right away on Linux, so every link is
    /// read again each time: a number pointing at a new file is a close
    /// and an open.
    pub fn poll(&mut self, game: &Game) -> Option<Diff> {
        let rd = fs::read_dir(format!("/proc/{}/fd", game.pid)).ok()?;
        let mut now = HashMap::with_capacity(self.fds.len());
        let mut total = 0;
        for e in rd.flatten() {
            total += 1;
            let Some(fd) = e.file_name().to_str().and_then(|s| s.parse::<usize>().ok()) else { continue };
            let Ok(target) = fs::read_link(e.path()) else { continue };
            if is_real_file(&target) {
                now.insert(fd, game.outside(&target));
            }
        }
        let mut diff = Diff { total, ..Diff::default() };
        for (fd, p) in &self.fds {
            if now.get(fd) != Some(p) {
                diff.closed.push(p.clone());
            }
        }
        for (fd, p) in &now {
            if self.fds.get(fd) != Some(p) {
                diff.opened.push(Opened { handle: *fd, path: p.clone() });
            }
        }
        self.fds = now;
        Some(diff)
    }

    pub fn position(&self, game: &Game, fd: usize) -> Option<u64> {
        let info = fs::read_to_string(format!("/proc/{}/fdinfo/{fd}", game.pid)).ok()?;
        info.lines().find_map(|l| l.strip_prefix("pos:")?.trim().parse().ok())
    }

    pub fn path_of(&self, game: &Game, fd: usize) -> Option<PathBuf> {
        let target = fs::read_link(format!("/proc/{}/fd/{fd}", game.pid)).ok()?;
        is_real_file(&target).then(|| game.outside(&target))
    }
}

/// Sockets, pipes and devices show up as descriptors too.
fn is_real_file(p: &Path) -> bool {
    let s = p.to_string_lossy();
    s.starts_with('/') && !["/dev/", "/proc/", "/sys/", "/memfd:"].iter().any(|x| s.starts_with(x))
}
