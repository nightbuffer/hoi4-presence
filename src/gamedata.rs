//! Country and ideology names, read from the game's and the active mods' own
//! localisation files, the same files the game itself uses.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub struct GameData {
    /// Folders searched for files, highest priority first (last mod loaded first, vanilla last).
    roots: Vec<PathBuf>,
    /// e.g. `english`
    language: String,
    /// Keys looked up so far this session, found or not. Overhauls ship 70+ MB
    /// of localisation, so each key is searched for once, not on every autosave.
    cache: RefCell<HashMap<String, Option<String>>>,
}

impl GameData {
    pub fn load(game_dir: &Path, user_dir: &Path) -> GameData {
        let mut roots: Vec<PathBuf> = active_mod_descriptors(user_dir)
            .iter()
            .filter_map(|desc| read_descriptor(&user_dir.join(desc)))
            .filter(|path| path.is_dir())
            .collect();
        roots.reverse();
        roots.push(game_dir.to_path_buf());
        GameData { roots, language: language(user_dir), cache: RefCell::default() }
    }

    /// Looks up several keys, reading the files at most once for all of them.
    pub fn localise(&self, keys: &[String]) -> HashMap<String, String> {
        let missing: Vec<&str> =
            keys.iter().filter(|k| !self.cache.borrow().contains_key(*k)).map(String::as_str).collect();
        if !missing.is_empty() {
            let found = self.scan(&missing);
            let mut cache = self.cache.borrow_mut();
            for k in missing {
                cache.insert(k.to_string(), found.get(k).cloned());
            }
        }
        let cache = self.cache.borrow();
        keys.iter().filter_map(|k| Some((k.clone(), cache.get(k)?.clone()?))).collect()
    }

    fn scan(&self, keys: &[&str]) -> HashMap<String, String> {
        let mut found = HashMap::new();
        let suffix = format!("_l_{}.yml", self.language);
        for root in &self.roots {
            let mut files = Vec::new();
            collect_files(&root.join("localisation"), &suffix, &mut files);
            // Files under `replace` win over everything else in the same root.
            files.sort_by_key(|p| !p.components().any(|c| c.as_os_str() == "replace"));
            for f in files {
                let Ok(bytes) = fs::read(&f) else { continue };
                let text = String::from_utf8_lossy(&bytes);
                for line in text.lines() {
                    let Some(key) = loc_key(line) else { continue };
                    if found.contains_key(key) || !keys.contains(&key) {
                        continue;
                    }
                    if let Some((k, v)) = parse_loc_line(line) {
                        found.insert(k.to_string(), v);
                    }
                }
                if found.len() == keys.len() {
                    return found;
                }
            }
        }
        found
    }

    /// The country name the game would show, or `None` if no plain name exists.
    pub fn country_name(&self, tag: &str, cosmetic: Option<&str>, ideology: &str) -> Option<String> {
        let mut keys = Vec::new();
        if let Some(c) = cosmetic {
            keys.push(format!("{c}_{ideology}"));
            keys.push(c.to_string());
        }
        keys.push(format!("{tag}_{ideology}"));
        keys.push(tag.to_string());
        let found = self.localise(&keys);
        keys.iter().find_map(|k| found.get(k).cloned())
    }

    /// The leader's ideology if it has a name (`nazism` -> `Nazism`),
    /// otherwise the party's (`fascism` -> `Fascism`).
    pub fn ideology_name(&self, party: &str, leader: Option<&str>) -> String {
        let mut keys: Vec<String> = leader.into_iter().map(str::to_string).collect();
        keys.push(format!("{party}_noun"));
        keys.push(party.to_string());
        let found = self.localise(&keys);
        keys.iter().find_map(|k| found.get(k).filter(|v| !v.is_empty()).cloned()).unwrap_or_else(|| capitalise(party))
    }
}

/// Fixed words the card uses: the months (keyed by their English names),
/// the difficulty names and "Ironman". Looked up together so the localisation
/// files are read once for all of them.
const FIXED_KEYS: [&str; 18] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
    "FE_DIFFICULTY_VERY_EASY",
    "FE_DIFFICULTY_EASY",
    "FE_DIFFICULTY_NORMAL",
    "FE_DIFFICULTY_HARD",
    "FE_DIFFICULTY_VERY_HARD",
    "MENU_BAR_IRONMAN_PLAIN",
];

impl GameData {
    fn fixed(&self, key: &str) -> Option<String> {
        let all: Vec<String> = FIXED_KEYS.iter().map(|k| k.to_string()).collect();
        self.localise(&all).remove(key)
    }

    /// The month as the game writes it in its own language.
    pub fn month_name(&self, month: u8) -> Option<String> {
        self.fixed(FIXED_KEYS[..12].get(usize::from(month).checked_sub(1)?)?)
    }

    /// `very_hard` -> `Elite`, as the game's menu calls it.
    pub fn difficulty_name(&self, difficulty: &str) -> Option<String> {
        self.fixed(&format!("FE_DIFFICULTY_{}", difficulty.to_ascii_uppercase()))
    }

    pub fn ironman_name(&self) -> Option<String> {
        self.fixed("MENU_BAR_IRONMAN_PLAIN")
    }
}

/// The key of a localisation line, without allocating: `  GER:0 "x"` -> `GER`.
fn loc_key(line: &str) -> Option<&str> {
    let line = line.trim_start_matches('\u{feff}').trim_start();
    let (key, _) = line.split_once(':')?;
    (!key.is_empty() && !key.starts_with('#') && !key.contains(char::is_whitespace)).then_some(key)
}

/// `  GER_fascism:0 "German Reich" # comment` -> `("GER_fascism", "German Reich")`.
/// Values that need the game's scripting (`[...]`) are skipped, so a plainer
/// key is used instead.
fn parse_loc_line(line: &str) -> Option<(&str, String)> {
    let line = line.trim_start_matches('\u{feff}').trim();
    let key = loc_key(line)?;
    let rest = &line[key.len() + 1..];
    let rest = rest.trim_start_matches(|c: char| c.is_ascii_digit()).trim_start();
    let rest = rest.strip_prefix('"')?;
    // The closing quote is the first one followed by nothing or a comment.
    let end = rest.match_indices('"').map(|(i, _)| i).find(|&i| {
        let after = rest[i + 1..].trim_start();
        after.is_empty() || after.starts_with('#')
    })?;
    let value = &rest[..end];
    if value.contains('[') || value.contains('$') {
        return None;
    }
    Some((key, strip_formatting(value)))
}

/// Removes colour codes like `§Y...§!`.
fn strip_formatting(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '§' {
            chars.next();
        } else {
            out.push(c);
        }
    }
    out.trim().to_string()
}

/// For names the game has no text for: `social_conservative` -> `Social conservative`.
fn capitalise(s: &str) -> String {
    let s = s.replace('_', " ");
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

fn collect_files(dir: &Path, suffix: &str, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_files(&p, suffix, out);
        } else if p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(suffix)) {
            out.push(p);
        }
    }
}

/// `language="l_english"` in settings.txt -> `english`.
fn language(user_dir: &Path) -> String {
    fs::read_to_string(user_dir.join("settings.txt"))
        .ok()
        .and_then(|s| {
            s.lines().find_map(|l| {
                let v = l.trim().strip_prefix("language=")?;
                Some(v.trim_matches('"').trim_start_matches("l_").to_string())
            })
        })
        .unwrap_or_else(|| "english".to_string())
}

/// `mod/ugc_123.mod` entries from dlc_load.json, in load order.
fn active_mod_descriptors(user_dir: &Path) -> Vec<String> {
    let Ok(s) = fs::read_to_string(user_dir.join("dlc_load.json")) else { return vec![] };
    let Some(v) = crate::json::Json::parse(&s) else { return vec![] };
    v.get("enabled_mods")
        .and_then(|m| m.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default()
}

/// The mod's folder, from the `path="..."` line of its `.mod` file.
fn read_descriptor(file: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(file).ok()?;
    let value = text.lines().find_map(|l| {
        let v = l.trim().strip_prefix("path")?.trim_start().strip_prefix('=')?;
        Some(v.trim().trim_matches('"').to_string())
    })?;
    let path = PathBuf::from(value);
    if path.is_relative() {
        // Local mods give a path relative to the HOI4 user folder.
        return Some(file.parent()?.parent()?.join(path));
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loc_lines() {
        assert_eq!(
            parse_loc_line(" GER_fascism:0 \"German Reich\" # c"),
            Some(("GER_fascism", "German Reich".to_string()))
        );
        assert_eq!(parse_loc_line("GER: \"§YGermany§!\""), Some(("GER", "Germany".to_string())));
        assert_eq!(parse_loc_line("GER_x: \"[GER.GetName]\""), None);
        assert_eq!(parse_loc_line("# GER: \"x\""), None);
        assert_eq!(parse_loc_line("l_english:"), None);
        assert_eq!(parse_loc_line("\u{feff}l_english:"), None);
        assert_eq!(parse_loc_line("GER:0 \"\""), Some(("GER", String::new())));
        assert_eq!(parse_loc_line("GER:0 \"unterminated"), None);
        assert_eq!(parse_loc_line("GER_y: \"$GER$ Reich\""), None);
        assert_eq!(parse_loc_line("GER:0 \"Groß\" # \"note\""), Some(("GER", "Groß".to_string())));
    }

    #[test]
    fn lookups_are_cached_and_misses_too() {
        let dir = std::env::temp_dir().join(format!("hoi4p-loc-{}", std::process::id()));
        let loc = dir.join("localisation").join("english");
        fs::create_dir_all(loc.join("replace")).unwrap();
        fs::write(
            loc.join("a_l_english.yml"),
            "\u{feff}l_english:\n GER:0 \"Germany\"\n nazism:0 \"Nazism\"\n empty:0 \"\"\n",
        )
        .unwrap();
        fs::write(loc.join("replace").join("b_l_english.yml"), "l_english:\n GER:0 \"Reich\"\n").unwrap();
        let data = GameData { roots: vec![dir.clone()], language: "english".into(), cache: RefCell::default() };
        assert_eq!(data.country_name("GER", None, "fascism").as_deref(), Some("Reich"));
        assert_eq!(data.ideology_name("fascism", None), "Fascism");
        assert_eq!(data.ideology_name("fascism", Some("nazism")), "Nazism");
        assert_eq!(data.ideology_name("fascism", Some("no_such_key")), "Fascism");
        assert_eq!(data.ideology_name("fascism", Some("empty")), "Fascism");
        assert_eq!(data.ideology_name("social_conservative", None), "Social conservative");
        // Files gone: answers now come from the cache only.
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(data.country_name("GER", None, "fascism").as_deref(), Some("Reich"));
        assert_eq!(data.cache.borrow().get("GER_fascism"), Some(&None));
    }

    /// Uses your installed game: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn names_from_installed_game() {
        let game = PathBuf::from(r"C:\Program Files (x86)\Steam\steamapps\common\Hearts of Iron IV");
        let data = GameData::load(&game, &crate::paths::user_dir().unwrap());
        assert_eq!(
            data.country_name("GER", Some("GER_greater_german_reich"), "fascism").as_deref(),
            Some("Greater Germanic Reich")
        );
        assert_eq!(data.ideology_name("fascism", None), "Fascism");
        // "Nazism" in vanilla; active mods may rename it.
        assert_ne!(data.ideology_name("fascism", Some("nazism")), "Fascism");
        assert_eq!(data.ideology_name("fascism", Some("no_such_key")), "Fascism");
        assert_eq!(data.difficulty_name("very_hard").as_deref(), Some("Elite"));
        assert_eq!(data.ironman_name().as_deref(), Some("Ironman"));
        assert_eq!(data.month_name(3).as_deref(), Some("March"));
    }

    /// Worst case: a key no file has, so every file is read. Uses the active mods.
    #[test]
    #[ignore]
    fn full_scan_speed() {
        let game = PathBuf::from(r"C:\Program Files (x86)\Steam\steamapps\common\Hearts of Iron IV");
        let data = GameData::load(&game, &crate::paths::user_dir().unwrap());
        let t = std::time::Instant::now();
        let found = data.localise(&["NO_SUCH_KEY_xyz".to_string()]);
        eprintln!("full scan: {:?}, roots {:?}", t.elapsed(), data.roots);
        assert!(found.is_empty());
    }
}
