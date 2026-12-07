//! One run of the game, from the moment it's found until it closes, on a
//! thread of its own. Polls the game's files at the rate the tracker asks
//! for, answers the tracker's questions from disk, and keeps Discord current.
//! When the game closes the thread ends and everything it held is freed.

use crate::discord::Presence;
use crate::flags;
use crate::gamedata::GameData;
use crate::json::Json;
use crate::os::{Files, Game, GamePaths};
use crate::save::{self, SaveHeader};
use crate::tracker::{Campaign, Env, Tracker};
use crate::{Shared, paths, view};
use std::cell::{OnceCell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A game that just started has a few hundred handles open; one that has been
/// running a while has thousands.
const FRESH_HANDLES: usize = 600;

/// Follows the game until it closes. `changed` is called whenever the status
/// line in `shared` changes.
pub fn run(game: Game, shared: &Shared, changed: &dyn Fn()) {
    crate::os::lower_thread_priority();
    let Some(mut s) = Session::start(game, shared.config().show_sub_ideology) else { return };
    let since_ms = s.game.started().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
    let mut presence = Presence::new();
    loop {
        let activity = s.tracker.activity();
        presence.update(Some(view::card(activity, since_ms, &shared.config())));
        if shared.set_status(view::status_line(Some(activity))) {
            changed();
        }
        std::thread::sleep(s.tracker.poll_interval());
        if !s.game.still_running() {
            crate::log!("game closed");
            break;
        }
        s.step(shared.config().show_sub_ideology);
    }
    presence.clear();
}

struct Session {
    game: Game,
    files: Files,
    tracker: Tracker,
    /// Loaded when a save first needs a name; overhauls ship a lot of text.
    data: OnceCell<GameData>,
    /// Where the player's politics were in the last save read.
    spot: RefCell<Option<save::Spot>>,
}

impl Session {
    fn start(game: Game, sub_ideology: bool) -> Option<Session> {
        let mut files = Files::new();
        let first = files.poll(&game)?;
        let fresh = first.total < FRESH_HANDLES;
        crate::log!("{} handles open, {}", first.total, if fresh { "starting up" } else { "already running" });
        let data = OnceCell::new();
        let spot = RefCell::new(None);
        let env = RealEnv { game: &game, files: &files, data: &data, spot: &spot, sub_ideology, user_dir: None };
        let tracker = Tracker::new(Instant::now(), fresh, paths::user_dir(), &first.opened, &env);
        Some(Session { game, files, tracker, data, spot })
    }

    fn step(&mut self, sub_ideology: bool) {
        let Some(diff) = self.files.poll(&self.game) else { return };
        let env = RealEnv {
            game: &self.game,
            files: &self.files,
            data: &self.data,
            spot: &self.spot,
            sub_ideology,
            user_dir: self.tracker.user_dir().map(Path::to_path_buf),
        };
        self.tracker.step(Instant::now(), &diff.opened, &diff.closed, &env);
    }
}

struct RealEnv<'a> {
    game: &'a Game,
    files: &'a Files,
    data: &'a OnceCell<GameData>,
    spot: &'a RefCell<Option<save::Spot>>,
    /// Whether to read the leader's ideology from saves.
    sub_ideology: bool,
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
            Some(d) => d.ideology_name(&h.ideology, None),
            None => h.ideology.clone(),
        };
        let sub_ideology = self
            .sub_ideology
            .then(|| save::read_leader_ideology(file, &h.player, &h.ideology, &mut self.spot.borrow_mut()))
            .flatten()
            .and_then(|l| Some(data?.ideology_name(&h.ideology, Some(&l))))
            .filter(|s| *s != ideology);
        let date = h.date.map(|d| {
            let month = data.and_then(|g| g.month_name(d.month)).unwrap_or_else(|| d.month_name().to_string());
            format!("{month} {}", d.year)
        });
        let difficulty = h
            .difficulty
            .as_deref()
            .map(|k| data.and_then(|g| g.difficulty_name(k)).unwrap_or_else(|| english_difficulty(k).to_string()));
        let ironman = h.ironman.then(|| data.and_then(|g| g.ironman_name()).unwrap_or_else(|| "Ironman".into()));
        Campaign {
            tag: h.player.clone(),
            country: country.unwrap_or_else(|| h.player.clone()),
            ideology,
            sub_ideology,
            date,
            difficulty,
            ironman,
            flag_url: flags::flag_url(&h.player, cosmetic, &h.ideology),
            ideology_icon: flags::ideology_icon(&h.ideology),
        }
    }

    /// `continue_game.json` names the last save and gives its title, e.g.
    /// `"Greater Germanic Reich 1936.1.1.12"`. Only trusted when it was
    /// written together with this save.
    fn continue_title(&self, file: &Path) -> Option<String> {
        let cf = self.user_dir.as_ref()?.join("continue_game.json");
        let v = Json::parse(&fs::read_to_string(&cf).ok()?)?;
        let same_file = file.file_name()?.to_str()? == v.get("filename")?.as_str()?;
        let (a, b) = (self.modified(&cf)?, self.modified(file)?);
        let gap = a.duration_since(b).or_else(|_| b.duration_since(a)).ok()?;
        (same_file && gap < Duration::from_secs(30))
            .then(|| strip_date(v.get("title").and_then(Json::as_str).unwrap_or_default()))
            .filter(|t| !t.is_empty())
    }
}

/// For when the game's own files can't be read.
fn english_difficulty(key: &str) -> &str {
    match key {
        "very_easy" => "Civilian",
        "easy" => "Recruit",
        "normal" => "Regular",
        "hard" => "Veteran",
        "very_hard" => "Elite",
        other => other,
    }
}

/// `"Greater Germanic Reich 1936.1.1.12"` -> `"Greater Germanic Reich"`.
fn strip_date(title: &str) -> String {
    match title.rsplit_once(' ') {
        Some((name, d)) if d.chars().all(|c| c.is_ascii_digit() || c == '.') => name.to_string(),
        _ => title.to_string(),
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
