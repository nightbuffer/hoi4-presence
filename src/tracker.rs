//! Works out what the player is doing from what the game does with its files.
//!
//! This is a state machine with no I/O and no clock of its own. The monitor
//! tells it which files the game opened and closed since the last look and
//! what time it is, and answers its questions about files through [`Env`].
//! That keeps every rule testable: the tests replay recordings of real
//! sessions (`tests/traces`) through it.
//!
//! What the game does (HOI4 1.16, Windows and Linux):
//! - starting up: opens its folders in a fixed order and keeps them open,
//!   then reads the map; the main menu then previews a few saves
//! - previewing a save (menus, load screen): reads its first 1 MB, under 0.5 s
//! - loading a save: reads all of it over 3-8 s, then opens `common/scripted_guis`
//! - country selection: opens `common/scripted_guis` with no save read first
//! - saving: writes `name_temp.hoi4`, then renames it over `name.hoi4`
//! - multiplayer: Steam's `logs/connection_log_*.txt` is open the whole time
//! - leaving a session: rotates `logs/random*.log` (renames, so the folder changes)
//! - settings, and a lobby or country selection turning into a running game,
//!   touch no files, so they can't be seen

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Previews read the first 1 MB of a save. Reading past this means a load.
const PREVIEW_BYTES: u64 = 1536 * 1024;
/// Where the read position can't be seen, holding a save this long means a
/// load. The longest preview recorded took 0.43 s, the shortest load 2.9 s.
const LOAD_HOLD: Duration = Duration::from_secs(2);
/// After a load the session normally announces itself through `scripted_guis`;
/// if a mod removed that folder, this much quiet after the read means it's up.
const LOAD_SETTLE: Duration = Duration::from_secs(4);
/// The game renames its logs on its way back to the menu; a load right after
/// does the same, so wait this long before calling it the menu.
const LEAVE_SETTLE: Duration = Duration::from_secs(2);

/// Folders the game opens (and keeps open) while starting, and how far along
/// startup each one is, as a share of the time on a modded install.
/// Matched on the end of the path only: files inside them are read at other times.
const STARTUP_STEPS: &[(&str, u8)] = &[
    ("/music", 7),
    ("/common/strategic_locations", 36),
    ("/common/scripted_effects", 38),
    ("/common/ideologies", 39),
    ("/common/equipment_groups", 41),
    ("/common/doctrines/tracks", 43),
    ("/common/raids", 51),
    ("/common/operations", 55),
    ("/common/factions/member_upgrades", 56),
    ("/common/focus_inlay_windows", 58),
    ("/common/scripted_localisation", 67),
    ("/events", 71),
    ("/map/cities.bmp", 90),
    ("/map/trees.bmp", 97),
];
/// Read once mid-startup and again as the very last step, after the trees.
const STARTUP_LAST: &str = "/map/unitstacks.txt";
/// Past this step only short-lived files are left to see.
const STARTUP_FOLDERS_DONE: u8 = 71;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Campaign {
    pub tag: String,
    pub country: String,
    /// The ruling party's ideology, e.g. `Fascism`.
    pub ideology: String,
    /// The leader's, e.g. `Nazism`. Only read from the save when it's shown.
    pub sub_ideology: Option<String>,
    /// In the game's language, e.g. `January 1936`.
    pub date: Option<String>,
    /// In the game's language, e.g. `Elite`.
    pub difficulty: Option<String>,
    /// The game's word for it, set only on an ironman run.
    pub ironman: Option<String>,
    pub flag_url: Option<String>,
    /// The ideology's icon, for the corner of the flag.
    pub ideology_icon: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Activity {
    /// The app was started while the game was already running and has seen nothing yet.
    Unknown,
    Starting {
        percent: u8,
    },
    MainMenu,
    /// The multiplayer game browser or hosting screen, before a lobby.
    MultiplayerMenu,
    /// Country selection; it can't be told apart from the first days of play until a save.
    ChoosingCountry,
    /// A multiplayer lobby, or the game it turned into before its first save.
    MultiplayerLobby,
    Loading {
        percent: u8,
        campaign: Option<Campaign>,
    },
    /// `None` when the session is up but no save has said which country it is.
    Playing(Option<Campaign>),
}

impl Activity {
    /// In a game session, where saves describe what is being played.
    fn in_session(&self) -> bool {
        matches!(
            self,
            Activity::Playing(_) | Activity::ChoosingCountry | Activity::MultiplayerLobby | Activity::Unknown
        )
    }
}

/// A file the game opened. `handle` is the game's handle value (Windows) or
/// file descriptor (Linux).
#[derive(Debug, Clone)]
pub struct Opened {
    pub handle: usize,
    pub path: PathBuf,
}

/// What the tracker needs to know about files. The real one asks the
/// operating system; the tests answer from a recording.
pub trait Env {
    fn len(&self, path: &Path) -> Option<u64>;
    fn modified(&self, path: &Path) -> Option<SystemTime>;
    /// How far the game has read into a file it has open.
    fn position(&self, handle: usize) -> Option<u64>;
    /// The file behind a handle right now. Handle values are reused after a
    /// close, so a handle seen earlier may point somewhere else by now.
    fn handle_path(&self, handle: usize) -> Option<PathBuf>;
    /// The most recently written save in a folder, ignoring `_temp` files.
    fn newest_save(&self, dir: &Path) -> Option<(PathBuf, SystemTime)>;
    /// Newest modified time among `random*.log` in the logs folder.
    fn newest_rotation(&self, logs: &Path) -> Option<SystemTime>;
    fn campaign(&self, save: &Path) -> Option<Campaign>;
}

struct OpenSave {
    handle: usize,
    path: PathBuf,
    since: Instant,
    /// Furthest read position seen.
    peak: u64,
}

/// Modified times of the folders the game changes by creating or renaming
/// files. Checking a folder's time is one cheap call; it changes on renames
/// but not on writes inside files, which is exactly what's needed here.
#[derive(Default)]
struct Folders {
    /// False until the first look, which only records how things are.
    ready: bool,
    saves: Option<SystemTime>,
    newest_save: Option<SystemTime>,
    logs: Option<SystemTime>,
    rotation: Option<SystemTime>,
}

pub struct Tracker {
    activity: Activity,
    /// The game's folder in Documents (or the Linux/Proton equivalent).
    user_dir: Option<PathBuf>,
    saves: Vec<OpenSave>,
    /// The campaign whose save is being loaded; it's what the session will be.
    loaded: Option<Campaign>,
    /// What the player was doing before a load started, in case it was only a slow preview.
    before_load: Option<Activity>,
    /// Steam's connection log is open while the game is in multiplayer.
    multiplayer: bool,
    /// When the game last opened a file.
    last_busy: Instant,
    /// A session ended; becomes the menu unless a load follows straight away.
    leaving: Option<Instant>,
    folders: Folders,
}

impl Tracker {
    /// `fresh`: the process just started. `initial`: what it already had open.
    pub fn new(now: Instant, fresh: bool, user_dir: Option<PathBuf>, initial: &[Opened], env: &dyn Env) -> Tracker {
        let mut t = Tracker {
            activity: if fresh { Activity::Starting { percent: 0 } } else { Activity::Unknown },
            user_dir: None,
            saves: Vec::new(),
            loaded: None,
            before_load: None,
            multiplayer: false,
            last_busy: now,
            leaving: None,
            folders: Folders::default(),
        };
        for o in initial {
            t.learn_user_dir(&o.path);
            if is_connection_log(&key(&o.path)) {
                t.multiplayer = true;
            }
        }
        if t.user_dir.is_none() {
            t.user_dir = user_dir;
        }
        t.snapshot_folders(env);
        t
    }

    pub fn activity(&self) -> &Activity {
        &self.activity
    }

    pub fn user_dir(&self) -> Option<&Path> {
        self.user_dir.as_deref()
    }

    /// How soon to look again. Startup's last steps are files open for under
    /// 100 ms; everything else either stays open or is seen another way.
    pub fn poll_interval(&self) -> Duration {
        match self.activity {
            Activity::Starting { percent } if percent >= STARTUP_FOLDERS_DONE => Duration::from_millis(50),
            Activity::Starting { .. } | Activity::Loading { .. } => Duration::from_millis(250),
            _ if !self.saves.is_empty() => Duration::from_millis(250),
            _ => Duration::from_millis(500),
        }
    }

    pub fn step(&mut self, now: Instant, opened: &[Opened], closed: &[PathBuf], env: &dyn Env) {
        if !opened.is_empty() {
            self.last_busy = now;
        } else {
            self.on_quiet(now);
        }
        for o in opened {
            self.on_open(now, o);
        }
        for p in closed {
            self.on_close(p);
        }
        self.watch_saves(now, env);
        self.watch_folders(now, env);
    }

    fn on_quiet(&mut self, now: Instant) {
        let quiet = now.saturating_duration_since(self.last_busy);
        match self.activity {
            // Big overhauls pause for up to ~12 s while building the map, so
            // before the map steps are seen it takes a much longer silence.
            Activity::Starting { percent }
                if (percent >= 85 && quiet > Duration::from_millis(2500))
                    || (percent >= STARTUP_FOLDERS_DONE && quiet > Duration::from_secs(20)) =>
            {
                self.set(Activity::MainMenu)
            }
            Activity::Loading { percent, .. } if self.saves.is_empty() && quiet > LOAD_SETTLE => {
                if percent >= 40 {
                    let c = self.loaded.take();
                    self.set(Activity::Playing(c));
                } else {
                    // Closed early and nothing followed: it was a slow preview.
                    self.loaded = None;
                    let back = self.before_load.take().unwrap_or(Activity::MainMenu);
                    self.set(back);
                }
            }
            _ => {}
        }
    }

    fn on_open(&mut self, now: Instant, o: &Opened) {
        let k = key(&o.path);
        self.learn_user_dir(&o.path);

        let save = is_save(&k);
        // Anything only the menus do means startup is over, even if its last
        // steps were too quick to see.
        let menu_only = save || is_session_start(&k) || is_connection_log(&k) || k.ends_with("/naval_dist.cache");
        if menu_only && matches!(self.activity, Activity::Starting { .. }) {
            self.set(Activity::MainMenu);
        }

        if save {
            if !k.ends_with("_temp.hoi4") {
                self.saves.push(OpenSave { handle: o.handle, path: o.path.clone(), since: now, peak: 0 });
            }
            return;
        }

        if is_connection_log(&k) {
            self.multiplayer = true;
            if self.activity == Activity::MainMenu {
                self.set(Activity::MultiplayerMenu);
            }
            return;
        }

        if let Activity::Starting { percent } = self.activity {
            if k.ends_with(STARTUP_LAST) {
                if percent >= 97 {
                    self.set(Activity::MainMenu);
                } else {
                    self.activity = Activity::Starting { percent: percent.max(88) };
                }
            } else if let Some(p) = startup_step(&k) {
                self.activity = Activity::Starting { percent: percent.max(p) };
            }
            return;
        }

        // After the save is read the game sets the session up in these steps.
        if let Activity::Loading { percent, campaign } = &self.activity {
            let step = if k.ends_with("/gameplaysettings.txt") {
                65
            } else if k.contains("/gfx/3dviewenv") {
                80
            } else {
                0
            };
            if step > *percent {
                self.activity = Activity::Loading { percent: step, campaign: campaign.clone() };
            }
        }

        if is_session_start(&k) {
            self.leaving = None;
            match self.activity {
                Activity::Loading { .. } => {
                    let c = self.loaded.take();
                    self.set(Activity::Playing(c));
                }
                Activity::Playing(_) | Activity::ChoosingCountry | Activity::MultiplayerLobby => {}
                _ if self.multiplayer => self.set(Activity::MultiplayerLobby),
                _ => self.set(Activity::ChoosingCountry),
            }
        }
    }

    fn on_close(&mut self, p: &Path) {
        if is_connection_log(&key(p)) {
            // The game drops its Steam connection only when leaving multiplayer
            // for good, so whatever multiplayer screen this was, it is over.
            self.multiplayer = false;
            if !matches!(self.activity, Activity::Loading { .. } | Activity::Starting { .. }) {
                self.leaving = None;
                self.loaded = None;
                self.set(Activity::MainMenu);
            }
        }
        self.saves.retain(|s| s.path != p);
    }

    /// A save read past its first megabyte, or held for long, is being loaded.
    fn watch_saves(&mut self, now: Instant, env: &dyn Env) {
        // A handle that now points elsewhere was closed and reused between looks.
        self.saves.retain(|s| env.handle_path(s.handle).is_some_and(|p| p == s.path));
        let mut loading = None;
        for s in &mut self.saves {
            let len = env.len(&s.path).unwrap_or(0).max(1);
            let pos = env.position(s.handle);
            // Loads start by asking for the size, which puts the position at the end.
            if let Some(p) = pos.filter(|&p| p < len) {
                s.peak = s.peak.max(p);
            }
            let read_far = pos.is_some_and(|p| p > PREVIEW_BYTES);
            if read_far || now.saturating_duration_since(s.since) >= LOAD_HOLD {
                loading = Some((s.path.clone(), (s.peak.min(len) * 50 / len) as u8));
            }
        }
        if let Some((path, percent)) = loading {
            self.leaving = None;
            let percent = match &self.activity {
                Activity::Loading { percent: was, .. } => percent.max(*was),
                other => {
                    self.before_load = Some(other.clone());
                    self.loaded = env.campaign(&path);
                    percent
                }
            };
            if !matches!(&self.activity, Activity::Loading { percent: p, .. } if *p == percent) {
                if !matches!(self.activity, Activity::Loading { .. }) {
                    crate::log!("Loading {}", path.display());
                }
                self.activity = Activity::Loading { percent, campaign: self.loaded.clone() };
            }
        }
    }

    fn watch_folders(&mut self, now: Instant, env: &dyn Env) {
        let Some(user) = self.user_dir.clone() else { return };
        if !self.folders.ready {
            self.snapshot_folders(env);
            return;
        }

        let saves_dir = user.join("save games");
        let m = env.modified(&saves_dir);
        if m != self.folders.saves {
            self.folders.saves = m;
            if let Some((path, written)) = env.newest_save(&saves_dir)
                && self.folders.newest_save.is_none_or(|t| written > t)
            {
                self.folders.newest_save = Some(written);
                // The game saved (or autosaved): this is the campaign being played.
                if self.activity.in_session()
                    && let Some(c) = env.campaign(&path)
                {
                    self.set(Activity::Playing(Some(c)));
                }
            }
        }

        let logs = user.join("logs");
        let m = env.modified(&logs);
        if m != self.folders.logs {
            self.folders.logs = m;
            let r = env.newest_rotation(&logs);
            if r != self.folders.rotation {
                if self.folders.rotation.is_some() && self.activity.in_session() {
                    self.leaving = Some(now);
                }
                self.folders.rotation = r;
            }
        }
        if self.leaving.is_some_and(|t| now.saturating_duration_since(t) > LEAVE_SETTLE) {
            self.leaving = None;
            if !matches!(self.activity, Activity::Loading { .. }) {
                self.loaded = None;
                self.set(if self.multiplayer { Activity::MultiplayerMenu } else { Activity::MainMenu });
            }
        }
    }

    fn snapshot_folders(&mut self, env: &dyn Env) {
        let Some(user) = &self.user_dir else { return };
        let saves = user.join("save games");
        let logs = user.join("logs");
        self.folders = Folders {
            ready: true,
            saves: env.modified(&saves),
            newest_save: env.newest_save(&saves).map(|(_, t)| t),
            logs: env.modified(&logs),
            rotation: env.newest_rotation(&logs),
        };
    }

    /// The game keeps its own log open from the start, which says where its
    /// user folder is: more reliable than guessing at Documents, OneDrive,
    /// Proton prefixes and Flatpak homes.
    fn learn_user_dir(&mut self, p: &Path) {
        let k = key(p);
        if !(k.ends_with("/logs/game.log") || k.ends_with("/logs/random.log")) {
            return;
        }
        let Some(dir) = p.parent().and_then(Path::parent) else { return };
        if self.user_dir.as_deref() != Some(dir) {
            crate::log!("user folder: {}", dir.display());
            self.user_dir = Some(dir.to_path_buf());
            self.folders = Folders::default();
        }
    }

    fn set(&mut self, a: Activity) {
        if self.activity != a {
            crate::log!("{a:?}");
            self.activity = a;
        }
    }
}

/// Lowercase with `/` separators, for matching on any platform.
fn key(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/").to_lowercase()
}

fn startup_step(k: &str) -> Option<u8> {
    STARTUP_STEPS.iter().find(|(m, _)| k.ends_with(m)).map(|&(_, pct)| pct)
}

fn is_save(k: &str) -> bool {
    k.ends_with(".hoi4") && k.rsplit('/').nth(1) == Some("save games")
}

fn is_session_start(k: &str) -> bool {
    k.ends_with("/common/scripted_guis")
}

fn is_connection_log(k: &str) -> bool {
    k.contains("/logs/connection_log")
}

#[cfg(test)]
mod tests;
