use super::OwnedHandle;
use crate::os::{Diff, GamePaths};
use crate::tracker::Opened;
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, FILETIME, HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_DISK, GetFileType, GetFinalPathNameByHandleW};
use windows_sys::Win32::System::ProcessStatus::K32EnumProcesses;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_DUP_HANDLE, PROCESS_QUERY_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, WaitForSingleObject,
};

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
        let access =
            PROCESS_QUERY_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_DUP_HANDLE | PROCESS_SYNCHRONIZE;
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

/// Looks through running processes for the game. Each process is examined
/// once: later looks only check the ones that appeared since.
pub struct Finder {
    pids: Vec<u32>,
    /// Processes already looked at, sorted.
    seen: Vec<u32>,
}

impl Finder {
    pub fn new() -> Finder {
        Finder { pids: Vec::new(), seen: Vec::new() }
    }

    pub fn find(&mut self) -> Option<Game> {
        let mut needed = 0u32;
        loop {
            if self.pids.len() < 1024 {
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
        let live = &mut self.pids[..needed as usize / 4];
        live.sort_unstable();
        let mut found = None;
        for &pid in live.iter() {
            if pid == 0 || self.seen.binary_search(&pid).is_ok() {
                continue;
            }
            if is_hoi4(pid)
                && let Some(g) = Game::open(pid)
            {
                crate::log!("game found: {}", g.exe.display());
                found = Some((pid, g));
                break;
            }
        }
        // The game itself stays unseen, so it is found again if its session ends early.
        self.seen.clear();
        self.seen.extend(live.iter().copied().filter(|&p| found.as_ref().is_none_or(|(g, _)| *g != p)));
        found.map(|(_, g)| g)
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
