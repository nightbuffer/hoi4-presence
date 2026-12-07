//! Finds the running game and sees which files it has open.
//!
//! Nothing here reads the game's memory, injects anything or changes the game
//! process. It asks the operating system the same question Process Explorer
//! or `ls /proc/<pid>/fd` answer: which files does this process have open,
//! and how far has it read into them.

use crate::tracker::Opened;
use std::path::PathBuf;
use std::time::SystemTime;

/// Files the game opened and closed since the last look.
#[derive(Default)]
pub struct Diff {
    pub opened: Vec<Opened>,
    pub closed: Vec<PathBuf>,
    /// Handles (or descriptors) the game has in total.
    pub total: usize,
}

#[cfg(windows)]
pub use win::{Files, Finder, Game};

#[cfg(target_os = "linux")]
pub use linux::{Files, Finder, Game};

/// Game files as seen from this app. On Linux the game may run in a container
/// (Flatpak Steam, Steam's runtime) with its own view of the file system.
pub trait GamePaths {
    fn started(&self) -> SystemTime;
    fn install_dir(&self) -> Option<PathBuf>;
    fn still_running(&self) -> bool;
}

#[cfg(windows)]
mod win {
    use super::{Diff, GamePaths};
    use crate::tracker::Opened;
    use std::collections::{HashMap, HashSet};
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use windows_sys::Win32::Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_SUCCESS, FILETIME, HANDLE, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_DISK, GetFileType, GetFinalPathNameByHandleW};
    use windows_sys::Win32::System::ProcessStatus::K32EnumProcesses;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, KEY_QUERY_VALUE, REG_NOTIFY_CHANGE_LAST_SET, RegCloseKey,
        RegNotifyChangeKeyValue, RegOpenKeyExW, RegQueryValueExW,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_DUP_HANDLE, PROCESS_QUERY_INFORMATION,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, WaitForSingleObject,
    };

    /// HOI4's Steam app id.
    const APP_ID: u32 = 394360;

    pub struct OwnedHandle(HANDLE);
    // SAFETY: a kernel handle is just a number; it may be used from any thread.
    unsafe impl Send for OwnedHandle {}
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: the handle is owned and closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationProcess(process: HANDLE, class: u32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
        fn NtQueryInformationFile(file: HANDLE, iosb: *mut c_void, info: *mut c_void, len: u32, class: u32) -> i32;
    }
    /// `ProcessHandleInformation`: the handle table, without admin rights (Windows 8+).
    const PROCESS_HANDLE_INFORMATION: u32 = 51;
    const FILE_POSITION_INFORMATION: u32 = 14;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;

    pub struct Game {
        pub exe: PathBuf,
        started: SystemTime,
        handle: OwnedHandle,
    }

    impl GamePaths for Game {
        fn started(&self) -> SystemTime {
            self.started
        }
        fn install_dir(&self) -> Option<PathBuf> {
            self.exe.parent().map(PathBuf::from)
        }
        fn still_running(&self) -> bool {
            // SAFETY: valid process handle opened with SYNCHRONIZE.
            unsafe { WaitForSingleObject(self.handle.0, 0) == WAIT_TIMEOUT }
        }
    }

    impl Game {
        fn open(pid: u32) -> Option<Game> {
            let access = PROCESS_QUERY_INFORMATION
                | PROCESS_QUERY_LIMITED_INFORMATION
                | PROCESS_DUP_HANDLE
                | PROCESS_SYNCHRONIZE;
            // SAFETY: plain Win32 calls; every out-pointer is a live local.
            unsafe {
                let h = OpenProcess(access, 0, pid);
                if h.is_null() {
                    return None;
                }
                let handle = OwnedHandle(h);
                let exe = image_name(h)?;
                let (mut created, mut a, mut b, mut c) = (zero_ft(), zero_ft(), zero_ft(), zero_ft());
                let started = if GetProcessTimes(h, &mut created, &mut a, &mut b, &mut c) != 0 {
                    filetime_to_system(created)
                } else {
                    SystemTime::now()
                };
                Some(Game { exe, started, handle })
            }
        }
    }

    fn zero_ft() -> FILETIME {
        FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }
    }

    /// FILETIME counts 100 ns steps since 1601.
    fn filetime_to_system(ft: FILETIME) -> SystemTime {
        let ticks = ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64;
        const EPOCH_DIFF: u64 = 11_644_473_600; // seconds from 1601 to 1970
        let secs = (ticks / 10_000_000).saturating_sub(EPOCH_DIFF);
        UNIX_EPOCH + Duration::from_secs(secs) + Duration::from_nanos((ticks % 10_000_000) * 100)
    }

    /// SAFETY: `h` must be a process handle with query rights.
    unsafe fn image_name(h: HANDLE) -> Option<PathBuf> {
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        if unsafe { QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) } == 0 {
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }

    /// Waits for the game to start without polling every process all the time.
    ///
    /// Steam writes `RunningAppID` under its registry key when it launches a
    /// game, so the wait sleeps on a registry change notification and costs
    /// nothing until something happens there. A slow look every few seconds
    /// covers copies of the game that don't come from Steam.
    pub struct Finder {
        steam: Option<SteamKey>,
        pids: Vec<u32>,
        /// Processes already looked at, so each one is checked once.
        seen: HashSet<u32>,
        looked: bool,
    }

    struct SteamKey {
        key: HKEY,
        event: OwnedHandle,
    }

    impl SteamKey {
        fn open() -> Option<SteamKey> {
            let path: Vec<u16> = "Software\\Valve\\Steam\0".encode_utf16().collect();
            let mut key: HKEY = std::ptr::null_mut();
            // SAFETY: path is NUL-terminated; key is a live out-pointer.
            unsafe {
                if RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, KEY_NOTIFY | KEY_QUERY_VALUE, &mut key)
                    != ERROR_SUCCESS
                {
                    return None;
                }
                let event = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
                if event.is_null() {
                    RegCloseKey(key);
                    return None;
                }
                let k = SteamKey { key, event: OwnedHandle(event) };
                k.arm();
                Some(k)
            }
        }

        /// Notifications fire once; this asks for the next one. It must be
        /// called from the thread that waits, which owns the registration.
        fn arm(&self) {
            // SAFETY: key and event are valid for the life of self.
            unsafe { RegNotifyChangeKeyValue(self.key, 0, REG_NOTIFY_CHANGE_LAST_SET, self.event.0, 1) };
        }

        fn running_app(&self) -> u32 {
            let name: Vec<u16> = "RunningAppID\0".encode_utf16().collect();
            let mut value = 0u32;
            let mut size = 4u32;
            // SAFETY: value is a 4-byte buffer and size says so.
            let ok = unsafe {
                RegQueryValueExW(
                    self.key,
                    name.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    (&mut value as *mut u32).cast(),
                    &mut size,
                )
            };
            if ok == ERROR_SUCCESS { value } else { 0 }
        }
    }

    impl Drop for SteamKey {
        fn drop(&mut self) {
            // SAFETY: opened in `open` and closed once.
            unsafe { RegCloseKey(self.key) };
        }
    }

    impl Finder {
        pub fn new() -> Finder {
            Finder { steam: SteamKey::open(), pids: Vec::new(), seen: HashSet::new(), looked: false }
        }

        /// Returns the game once it is running, or `None` after at most `max`.
        pub fn wait(&mut self, max: Duration) -> Option<Game> {
            if !self.looked {
                self.looked = true;
                if let Some(g) = self.scan() {
                    return Some(g);
                }
            }
            // While Steam says HOI4 is running (its launcher is up), look often.
            let launching = self.steam.as_ref().is_some_and(|s| s.running_app() == APP_ID);
            let wait = max.min(if launching { Duration::from_secs(2) } else { Duration::from_secs(10) });
            match &self.steam {
                Some(s) => {
                    // SAFETY: valid event handle.
                    let r = unsafe { WaitForSingleObject(s.event.0, wait.as_millis() as u32) };
                    if r == WAIT_OBJECT_0 {
                        s.arm();
                    }
                }
                None => std::thread::sleep(wait),
            }
            self.scan()
        }

        /// Checks processes that appeared since the last look.
        fn scan(&mut self) -> Option<Game> {
            let mut needed = 0u32;
            loop {
                if self.pids.len() < 256 {
                    self.pids.resize(1024, 0);
                }
                let bytes = (self.pids.len() * 4) as u32;
                // SAFETY: the buffer holds `bytes` bytes.
                if unsafe { K32EnumProcesses(self.pids.as_mut_ptr(), bytes, &mut needed) } == 0 {
                    return None;
                }
                if needed < bytes {
                    break;
                }
                self.pids.resize(self.pids.len() * 2, 0);
            }
            let live = &self.pids[..needed as usize / 4];
            self.seen.retain(|p| live.contains(p));
            for &pid in live {
                if pid == 0 || !self.seen.insert(pid) {
                    continue;
                }
                if is_hoi4(pid)
                    && let Some(g) = Game::open(pid)
                {
                    crate::log!("game found: {}", g.exe.display());
                    self.seen.remove(&pid);
                    return Some(g);
                }
            }
            None
        }
    }

    fn is_hoi4(pid: u32) -> bool {
        // SAFETY: plain Win32 calls on a handle owned here.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return false;
            }
            let h = OwnedHandle(h);
            image_name(h.0).and_then(|p| p.file_name().map(|n| n.eq_ignore_ascii_case("hoi4.exe"))).unwrap_or(false)
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    struct Entry {
        value: usize,
        access: u32,
        kind: u32,
    }

    /// The game's open files, kept up to date by comparing handle tables.
    pub struct Files {
        buf: Vec<u8>,
        prev: Vec<Entry>,
        cur: Vec<Entry>,
        /// Handles known to be files on disk, and their paths.
        paths: HashMap<usize, PathBuf>,
        /// Kernel object type number of files, learned from the first file seen.
        /// Other kinds of handle (threads, events, keys) are then skipped
        /// without any further system calls.
        file_kind: Option<u32>,
    }

    impl Files {
        pub fn new() -> Files {
            Files { buf: vec![0; 64 * 1024], prev: vec![], cur: vec![], paths: HashMap::new(), file_kind: None }
        }

        pub fn poll(&mut self, game: &Game) -> Option<Diff> {
            self.read_table(game)?;
            let mut diff = Diff { total: self.cur.len(), ..Diff::default() };
            let (prev, cur) = (std::mem::take(&mut self.prev), std::mem::take(&mut self.cur));
            // Both lists are sorted by handle value: one pass finds the changes.
            let (mut i, mut j) = (0, 0);
            while i < prev.len() || j < cur.len() {
                let (a, b) = (prev.get(i), cur.get(j));
                match (a, b) {
                    (Some(a), Some(b)) if a.value == b.value => {
                        if a != b {
                            // Same number, different object: closed and reused.
                            self.removed(a, &mut diff);
                            self.added(game, b, &mut diff);
                        }
                        i += 1;
                        j += 1;
                    }
                    (Some(a), Some(b)) if a.value < b.value => {
                        self.removed(a, &mut diff);
                        i += 1;
                    }
                    (Some(a), None) => {
                        self.removed(a, &mut diff);
                        i += 1;
                    }
                    (_, Some(b)) => {
                        self.added(game, b, &mut diff);
                        j += 1;
                    }
                    (None, None) => break,
                }
            }
            self.prev = cur;
            self.cur = prev;
            Some(diff)
        }

        fn removed(&mut self, e: &Entry, diff: &mut Diff) {
            if let Some(p) = self.paths.remove(&e.value) {
                diff.closed.push(p);
            }
        }

        fn added(&mut self, game: &Game, e: &Entry, diff: &mut Diff) {
            if self.file_kind.is_some_and(|k| k != e.kind) {
                return;
            }
            if let Some(path) = resolve(game, e.value) {
                self.file_kind = Some(e.kind);
                self.paths.insert(e.value, path.clone());
                diff.opened.push(Opened { handle: e.value, path });
            }
        }

        /// Reads the game's handle table into `self.cur`, sorted by value.
        fn read_table(&mut self, game: &Game) -> Option<()> {
            let mut status = 0;
            for _ in 0..4 {
                let mut ret = 0u32;
                // SAFETY: the buffer is `len` bytes long.
                status = unsafe {
                    NtQueryInformationProcess(
                        game.handle.0,
                        PROCESS_HANDLE_INFORMATION,
                        self.buf.as_mut_ptr().cast(),
                        self.buf.len() as u32,
                        &mut ret,
                    )
                };
                if status != STATUS_INFO_LENGTH_MISMATCH {
                    break;
                }
                let want = (ret as usize).max(self.buf.len() * 2) + 16 * 1024;
                self.buf.resize(want, 0);
            }
            if status != 0 {
                return None;
            }
            // PROCESS_HANDLE_SNAPSHOT_INFORMATION: count, reserved, then 40-byte
            // entries of value, counts, access mask and object type number.
            let word = |off: usize| usize::from_ne_bytes(self.buf[off..off + 8].try_into().unwrap());
            let dword = |off: usize| u32::from_ne_bytes(self.buf[off..off + 4].try_into().unwrap());
            let count = word(0).min((self.buf.len() - 16) / 40);
            self.cur.clear();
            self.cur.extend((0..count).map(|i| {
                let off = 16 + i * 40;
                Entry { value: word(off), access: dword(off + 24), kind: dword(off + 28) }
            }));
            if !self.cur.is_sorted_by_key(|e| e.value) {
                self.cur.sort_unstable_by_key(|e| e.value);
            }
            Some(())
        }

        /// How far the game has read into one of its open files. A duplicated
        /// handle shares the file object, so this is the game's own position.
        pub fn position(&self, game: &Game, handle: usize) -> Option<u64> {
            let dup = duplicate(game, handle)?;
            let mut iosb = [0u64; 2];
            let mut pos = 0i64;
            // SAFETY: buffers are sized for IO_STATUS_BLOCK and an i64.
            let status = unsafe {
                NtQueryInformationFile(
                    dup.0,
                    iosb.as_mut_ptr().cast(),
                    (&mut pos as *mut i64).cast(),
                    8,
                    FILE_POSITION_INFORMATION,
                )
            };
            (status == 0 && pos >= 0).then_some(pos as u64)
        }

        /// The file behind a handle right now, asked fresh.
        pub fn path_of(&self, game: &Game, handle: usize) -> Option<PathBuf> {
            resolve(game, handle)
        }
    }

    fn duplicate(game: &Game, value: usize) -> Option<OwnedHandle> {
        let mut dup: HANDLE = std::ptr::null_mut();
        // SAFETY: duplicating into this process; dup is a live out-pointer.
        let ok = unsafe {
            DuplicateHandle(game.handle.0, value as HANDLE, GetCurrentProcess(), &mut dup, 0, 0, DUPLICATE_SAME_ACCESS)
        };
        (ok != 0).then(|| OwnedHandle(dup))
    }

    /// Path of a handle if it's a file or folder on disk.
    fn resolve(game: &Game, value: usize) -> Option<PathBuf> {
        let dup = duplicate(game, value)?;
        // SAFETY: valid handle; buffers are sized as passed.
        unsafe {
            // Only disk files: asking pipes for a name can block.
            if GetFileType(dup.0) != FILE_TYPE_DISK {
                return None;
            }
            let mut name = vec![0u16; 512];
            loop {
                let n = GetFinalPathNameByHandleW(dup.0, name.as_mut_ptr(), name.len() as u32, 0) as usize;
                if n == 0 {
                    return None;
                }
                if n < name.len() {
                    let s = String::from_utf16_lossy(&name[..n]);
                    let s = match s.strip_prefix(r"\\?\UNC\") {
                        Some(rest) => format!(r"\\{rest}"),
                        None => s.trim_start_matches(r"\\?\").to_string(),
                    };
                    return Some(PathBuf::from(s));
                }
                name.resize(n + 1, 0);
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{Diff, GamePaths};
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

    /// Looks for the game every few seconds. There's no unprivileged way to be
    /// told about new processes on Linux, but only processes that appeared
    /// since the last look are examined, so a look is a single directory read.
    pub struct Finder {
        seen: HashSet<u32>,
        looked: bool,
    }

    impl Finder {
        pub fn new() -> Finder {
            Finder { seen: HashSet::new(), looked: false }
        }

        pub fn wait(&mut self, max: Duration) -> Option<Game> {
            if self.looked {
                std::thread::sleep(max.min(Duration::from_secs(5)));
            }
            self.looked = true;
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
}
