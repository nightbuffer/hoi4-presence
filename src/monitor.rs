//! Connects the tracker to the real game: finds it, polls its files at the
//! rate the tracker asks for, and answers the tracker's questions from disk.

use crate::flags;
use crate::gamedata::GameData;
use crate::paths;
use crate::process::{Files, Finder, Game, GamePaths};
use crate::save::{self, SaveHeader};
use crate::tracker::{Activity, Campaign, Env, Tracker};
use std::cell::OnceCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    NotRunning,
    /// `since_ms`: when the game process started, in Unix milliseconds.
    Running {
        since_ms: i64,
        activity: Activity,
    },
}

/// A game that just started has a few hundred handles open; one that has been
/// running a while has thousands.
const FRESH_HANDLES: usize = 600;

pub struct Monitor {
    finder: Finder,
    session: Option<Session>,
}

struct Session {
    game: Game,
    files: Files,
    tracker: Tracker,
    /// Loaded when a save first needs a name; overhauls ship a lot of text.
    data: OnceCell<GameData>,
}

impl Monitor {
    pub fn new() -> Monitor {
        Monitor { finder: Finder::new(), session: None }
    }

    pub fn state(&self) -> State {
        match &self.session {
            None => State::NotRunning,
            Some(s) => State::Running { since_ms: unix_ms(s.game.started()), activity: s.tracker.activity().clone() },
        }
    }

    /// Waits until there may be something new, then looks. `max_wait` bounds
    /// the wait while the game isn't running.
    pub fn next(&mut self, max_wait: Duration) {
        match &mut self.session {
            None => {
                if let Some(game) = self.finder.wait(max_wait) {
                    self.session = Session::start(game);
                }
            }
            Some(s) => {
                std::thread::sleep(s.tracker.poll_interval());
                if !s.game.still_running() {
                    crate::log!("game closed");
                    self.session = None;
                    trim_memory();
                    return;
                }
                s.step();
            }
        }
    }
}

impl Session {
    fn start(game: Game) -> Option<Session> {
        let mut files = Files::new();
        let first = files.poll(&game)?;
        let fresh = first.total < FRESH_HANDLES;
        crate::log!("{} handles open, {}", first.total, if fresh { "starting up" } else { "already running" });
        let data = OnceCell::new();
        let env = RealEnv { game: &game, files: &files, data: &data, user_dir: None };
        let tracker = Tracker::new(Instant::now(), fresh, paths::user_dir(), &first.opened, &env);
        Some(Session { game, files, tracker, data })
    }

    fn step(&mut self) {
        let Some(diff) = self.files.poll(&self.game) else { return };
        let env = RealEnv {
            game: &self.game,
            files: &self.files,
            data: &self.data,
            user_dir: self.tracker.user_dir().map(Path::to_path_buf),
        };
        self.tracker.step(Instant::now(), &diff.opened, &diff.closed, &env);
    }
}

struct RealEnv<'a> {
    game: &'a Game,
    files: &'a Files,
    data: &'a OnceCell<GameData>,
    user_dir: Option<PathBuf>,
}

impl Env for RealEnv<'_> {
    fn len(&self, path: &Path) -> Option<u64> {
        fs::metadata(path).ok().map(|m| m.len())
    }

    fn modified(&self, path: &Path) -> Option<SystemTime> {
        fs::metadata(path).and_then(|m| m.modified()).ok()
    }

    fn position(&self, handle: usize) -> Option<u64> {
        self.files.position(self.game, handle)
    }

    fn handle_path(&self, handle: usize) -> Option<PathBuf> {
        self.files.path_of(self.game, handle)
    }

    fn newest_save(&self, dir: &Path) -> Option<(PathBuf, SystemTime)> {
        fs::read_dir(dir)
            .ok()?
            .flatten()
            .filter(|e| {
                let n = e.file_name().to_string_lossy().to_lowercase();
                n.ends_with(".hoi4") && !n.ends_with("_temp.hoi4")
            })
            .filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?)))
            .max_by_key(|(_, t)| *t)
    }

    fn newest_rotation(&self, logs: &Path) -> Option<SystemTime> {
        fs::read_dir(logs)
            .ok()?
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("random"))
            .filter_map(|e| e.metadata().ok()?.modified().ok())
            .max()
    }

    fn campaign(&self, save: &Path) -> Option<Campaign> {
        // A save the game is still finishing can fail to parse; try briefly.
        let mut tries = 0;
        let header = loop {
            match save::read_header_file(save) {
                Ok(h) => break h,
                Err(_) if tries < 4 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(200));
                }
                Err(e) => {
                    crate::log!("{}: {e}", save.display());
                    return None;
                }
            }
        };
        Some(self.describe(save, &header))
    }
}

impl RealEnv<'_> {
    fn data(&self) -> Option<&GameData> {
        let dir = self.game.install_dir()?;
        let user = self.user_dir.clone().or_else(paths::user_dir)?;
        Some(self.data.get_or_init(|| GameData::load(&dir, &user)))
    }

    fn describe(&self, file: &Path, h: &SaveHeader) -> Campaign {
        let cosmetic = h.cosmetic_tag.as_deref();
        // The game's own title for a save includes names mods build at
        // runtime, so it wins when it belongs to this save.
        let from_title = self.continue_title(file);
        let data = self.data();
        let country = from_title.or_else(|| data?.country_name(&h.player, cosmetic, &h.ideology));
        let ideology = match data {
            Some(d) => d.ideology_name(&h.ideology),
            None => h.ideology.clone(),
        };
        Campaign {
            tag: h.player.clone(),
            country: country.unwrap_or_else(|| h.player.clone()),
            ideology,
            date: h.date,
            flag_url: flags::flag_url(&h.player, cosmetic, &h.ideology),
        }
    }

    /// `continue_game.json` names the last save and gives its title, e.g.
    /// `"Greater Germanic Reich 1936.1.1.12"`. Only trusted when it was
    /// written together with this save.
    fn continue_title(&self, file: &Path) -> Option<String> {
        let cf = self.user_dir.as_ref()?.join("continue_game.json");
        let v: serde_json::Value = serde_json::from_slice(&fs::read(&cf).ok()?).ok()?;
        let same_file = file.file_name()?.to_str()? == v["filename"].as_str()?;
        let (a, b) = (self.modified(&cf)?, self.modified(file)?);
        let gap = a.duration_since(b).or_else(|_| b.duration_since(a)).ok()?;
        (same_file && gap < Duration::from_secs(30))
            .then(|| strip_date(v["title"].as_str().unwrap_or_default()))
            .filter(|t| !t.is_empty())
    }
}

/// `"Greater Germanic Reich 1936.1.1.12"` -> `"Greater Germanic Reich"`.
fn strip_date(title: &str) -> String {
    match title.rsplit_once(' ') {
        Some((name, d)) if d.chars().all(|c| c.is_ascii_digit() || c == '.') => name.to_string(),
        _ => title.to_string(),
    }
}

fn unix_ms(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Hands memory the game session used back to the system. Everything the
/// session allocated is already freed; this returns the pages themselves.
pub fn trim_memory() {
    #[cfg(windows)]
    // SAFETY: affects only this process's own working set.
    unsafe {
        use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        K32EmptyWorkingSet(GetCurrentProcess());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_date_from_title() {
        assert_eq!(strip_date("Greater Germanic Reich 1936.1.1.12"), "Greater Germanic Reich");
        assert_eq!(strip_date("France"), "France");
        assert_eq!(strip_date("Großgermanisches Reich 1962.1.1.1"), "Großgermanisches Reich");
    }
}
