//! Reads the small header at the start of a HOI4 save.
//!
//! The header holds everything the presence needs (player tag, ruling
//! ideology, date, difficulty, ironman, cosmetic tag), so the rest of a
//! 40-70 MB save is never read.
//! Binary (`HOI4bin`, the default) and text (`HOI4txt`) saves are handled.

use std::fs::File;
use std::io::Read;
use std::path::Path;

/// How many bytes of a save are read. The header is well inside this.
const HEADER_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SaveHeader {
    /// Country tag of the player, e.g. `GER` or `D04`.
    pub player: String,
    /// Ruling ideology group, e.g. `fascism`.
    pub ideology: String,
    /// Cosmetic tag, set after forming a nation, e.g. `GER_greater_german_reich`.
    pub cosmetic_tag: Option<String>,
    pub date: Option<GameDate>,
    /// The game's internal name: `very_easy` to `very_hard`.
    pub difficulty: Option<String>,
    /// Ironman saves name their file in the header; other saves don't have the key.
    pub ironman: bool,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GameDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
}

impl GameDate {
    /// Binary saves store the date as hours since year -5000, with 365-day years.
    pub fn from_binary(v: i32) -> Option<GameDate> {
        if v <= 0 {
            return None;
        }
        let hour = (v % 24) as u8 + 1;
        let days = v / 24;
        let year = days / 365 - 5000;
        let mut doy = days % 365;
        const MONTH_DAYS: [i32; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        let mut month = 0;
        while doy >= MONTH_DAYS[month] {
            doy -= MONTH_DAYS[month];
            month += 1;
        }
        Some(GameDate { year, month: month as u8 + 1, day: doy as u8 + 1, hour })
    }

    /// Text saves store `"1936.1.1.12"`.
    pub fn parse_text(s: &str) -> Option<GameDate> {
        let mut it = s.trim_matches('"').split('.');
        let year = it.next()?.parse().ok()?;
        let month = it.next()?.parse().ok()?;
        let day = it.next()?.parse().ok()?;
        let hour = it.next().and_then(|h| h.parse().ok()).unwrap_or(1);
        Some(GameDate { year, month, day, hour })
    }

    pub fn month_name(&self) -> &'static str {
        const NAMES: [&str; 12] = [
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
        ];
        NAMES.get(self.month.saturating_sub(1) as usize).copied().unwrap_or("")
    }
}

#[derive(Debug)]
pub enum SaveError {
    Io(std::io::Error),
    UnknownFormat,
    MissingPlayer,
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SaveError::Io(e) => write!(f, "could not read save: {e}"),
            SaveError::UnknownFormat => write!(f, "not a HOI4 save"),
            SaveError::MissingPlayer => write!(f, "save header has no player country"),
        }
    }
}

impl From<std::io::Error> for SaveError {
    fn from(e: std::io::Error) -> Self {
        SaveError::Io(e)
    }
}

pub fn read_header_file(path: &Path) -> Result<SaveHeader, SaveError> {
    let mut buf = Vec::with_capacity(HEADER_BYTES);
    File::open(path)?.take(HEADER_BYTES as u64).read_to_end(&mut buf)?;
    parse_header(&buf)
}

pub fn parse_header(buf: &[u8]) -> Result<SaveHeader, SaveError> {
    if let Some(rest) = buf.strip_prefix(b"HOI4bin") {
        parse_binary(rest)
    } else if let Some(rest) = buf.strip_prefix(b"HOI4txt") {
        parse_text(rest)
    } else {
        Err(SaveError::UnknownFormat)
    }
}

// ---------------------------------------------------------------- binary

// Field ids, learned from real saves (game version 1.20.1).
const F_PLAYER: u16 = 0x2a35;
const F_IDEOLOGY: u16 = 0x2e3e;
const F_DATE: u16 = 0x284a;
const F_VERSION: u16 = 0x00ee;
const F_COSMETIC: u16 = 0x372f;
const F_MODS: u16 = 0x3769;
const F_DIFFICULTY: u16 = 0x299f;
const F_IRONMAN: u16 = 0x2d13;

// Clausewitz binary control and value tokens.
const T_EQUALS: u16 = 0x0001;
const T_OPEN: u16 = 0x0003;
const T_CLOSE: u16 = 0x0004;
const T_I32: u16 = 0x000c;
const T_F32: u16 = 0x000d;
const T_BOOL: u16 = 0x000e;
const T_QUOTED: u16 = 0x000f;
const T_U32: u16 = 0x0014;
const T_UNQUOTED: u16 = 0x0017;
const T_F64: u16 = 0x0167;
const T_U64: u16 = 0x029c;
const T_I64: u16 = 0x0317;

enum Value<'a> {
    Str(&'a [u8]),
    Int(i64),
    Other,
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn u16(&mut self) -> Option<u16> {
        let b = self.buf.get(self.pos..self.pos + 2)?;
        self.pos += 2;
        Some(u16::from_le_bytes([b[0], b[1]]))
    }

    fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let b = self.buf.get(self.pos..self.pos + n)?;
        self.pos += n;
        Some(b)
    }

    /// Reads the payload of a scalar token. `None` if `tok` is not a scalar.
    fn scalar(&mut self, tok: u16) -> Option<Option<Value<'a>>> {
        let v = match tok {
            T_I32 => Some(Value::Int(i32::from_le_bytes(self.bytes(4)?.try_into().ok()?) as i64)),
            T_U32 => Some(Value::Int(u32::from_le_bytes(self.bytes(4)?.try_into().ok()?) as i64)),
            T_F32 => self.bytes(4).map(|_| Value::Other),
            T_BOOL => Some(Value::Int(self.bytes(1)?[0] as i64)),
            T_F64 | T_U64 | T_I64 => self.bytes(8).map(|_| Value::Other),
            T_QUOTED | T_UNQUOTED => {
                let len = self.u16()? as usize;
                Some(Value::Str(self.bytes(len)?))
            }
            _ => return None,
        };
        Some(v)
    }
}

fn parse_binary(buf: &[u8]) -> Result<SaveHeader, SaveError> {
    let mut r = Reader { buf, pos: 0 };
    let mut h = SaveHeader::default();
    let mut depth = 0usize;
    let mut last_key: Option<u16> = None;
    let mut after_equals = false;
    let mut seen_mods = false;

    while let Some(tok) = r.u16() {
        match tok {
            T_EQUALS => {
                after_equals = true;
                continue;
            }
            T_OPEN => {
                if depth == 0 && last_key == Some(F_MODS) && after_equals {
                    seen_mods = true;
                }
                depth += 1;
            }
            T_CLOSE => {
                depth = depth.saturating_sub(1);
                // The header ends with the mod list; nothing after it is needed.
                if depth == 0 && seen_mods {
                    break;
                }
            }
            _ => {
                if let Some(v) = r.scalar(tok) {
                    let Some(v) = v else { break };
                    if depth == 0
                        && after_equals
                        && let Some(key) = last_key
                    {
                        store(&mut h, key, v);
                    }
                } else if depth == 0 {
                    last_key = Some(tok);
                }
            }
        }
        after_equals = false;
        if r.pos > 16 * 1024 && !h.player.is_empty() {
            break;
        }
    }

    if h.player.is_empty() {
        return Err(SaveError::MissingPlayer);
    }
    Ok(h)
}

fn store(h: &mut SaveHeader, key: u16, v: Value) {
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    match (key, v) {
        (F_PLAYER, Value::Str(s)) => h.player = text(s),
        (F_IDEOLOGY, Value::Str(s)) => h.ideology = text(s),
        (F_COSMETIC, Value::Str(s)) if !s.is_empty() => h.cosmetic_tag = Some(text(s)),
        (F_VERSION, Value::Str(s)) => h.version = Some(text(s)),
        (F_DATE, Value::Int(i)) => h.date = GameDate::from_binary(i as i32),
        (F_DIFFICULTY, Value::Str(s)) if !s.is_empty() => h.difficulty = Some(text(s)),
        (F_IRONMAN, Value::Str(s)) => h.ironman = !s.is_empty(),
        _ => {}
    }
}

// ------------------------------------------------------------------ text

fn parse_text(buf: &[u8]) -> Result<SaveHeader, SaveError> {
    let s = String::from_utf8_lossy(buf);
    let mut h = SaveHeader::default();
    let mut depth = 0i32;
    for line in s.lines() {
        let t = line.trim();
        if depth == 0
            && let Some((k, v)) = t.split_once('=')
        {
            let k = k.trim();
            let v = v.trim();
            let unq = v.trim_matches('"').to_string();
            match k {
                "player" => h.player = unq,
                "ideology" => h.ideology = unq,
                "date" => h.date = GameDate::parse_text(v),
                "version" => h.version = Some(unq),
                "difficulty" if !unq.is_empty() => h.difficulty = Some(unq),
                "ironman" => h.ironman = !unq.is_empty(),
                // Not yet confirmed on a real text save.
                "cosmetic_tag" | "player_cosmetic_tag" if !unq.is_empty() => h.cosmetic_tag = Some(unq),
                _ => {}
            }
        }
        depth += t.matches('{').count() as i32 - t.matches('}').count() as i32;
        if depth == 0 && t.starts_with("mods") && t.ends_with('}') {
            break;
        }
    }
    if h.player.is_empty() {
        return Err(SaveError::MissingPlayer);
    }
    Ok(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> SaveHeader {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
        parse_header(&std::fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn date_from_binary() {
        let d = GameDate::from_binary(0x039f1d4b).unwrap();
        assert_eq!(d, GameDate { year: 1936, month: 1, day: 1, hour: 12 });
    }

    #[test]
    fn before_forming_a_nation() {
        let h = fixture("ger_pre_formation.bin");
        assert_eq!(h.player, "GER");
        assert_eq!(h.ideology, "fascism");
        assert_eq!(h.cosmetic_tag, None);
        assert_eq!(h.date.unwrap().year, 1936);
        assert!(h.version.unwrap().contains("1.20"));
        assert_eq!(h.difficulty.as_deref(), Some("normal"));
        assert!(!h.ironman);
    }

    #[test]
    fn ironman() {
        let h = fixture("jap_ironman.bin");
        assert_eq!(h.player, "JAP");
        assert!(h.ironman);
        assert_eq!(h.difficulty.as_deref(), Some("normal"));
    }

    #[test]
    fn after_forming_a_nation() {
        let h = fixture("ger_post_formation.bin");
        assert_eq!(h.player, "GER");
        assert_eq!(h.cosmetic_tag.as_deref(), Some("GER_greater_german_reich"));
    }

    #[test]
    fn dynamic_tag() {
        let h = fixture("d04_dynamic.bin");
        assert_eq!(h.player, "D04");
        let d = h.date.unwrap();
        assert_eq!((d.year, d.month, d.day), (1943, 4, 8));
    }

    #[test]
    fn date_matches_file_name() {
        let h = fixture("eng_1940.bin");
        assert_eq!(h.player, "ENG");
        let d = h.date.unwrap();
        assert_eq!((d.year, d.month, d.day, d.hour), (1940, 6, 10, 11));
    }

    #[test]
    fn text_save() {
        let src = b"HOI4txt\nplayer=\"FRA\"\nideology=democratic\ndate=\"1938.3.12.5\"\ndifficulty=\"very_hard\"\n\
                    ironman=\"Ironman France 1.hoi4\"\nmods={ \"A\" }\n";
        let h = parse_header(src).unwrap();
        assert_eq!(h.player, "FRA");
        assert_eq!(h.ideology, "democratic");
        assert_eq!(h.date.unwrap().month, 3);
        assert_eq!(h.difficulty.as_deref(), Some("very_hard"));
        assert!(h.ironman);
    }

    /// Runs against every save in your own save folder: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn all_local_saves() {
        let dir = crate::paths::user_dir().unwrap().join("save games");
        let mut n = 0;
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "hoi4") {
                let h = read_header_file(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
                let name = p.file_stem().unwrap().to_string_lossy().to_string();
                // Saves the game names itself start with the player's tag.
                if name.len() > 4 && name.as_bytes()[3] == b'_' && name[4..].starts_with(|c: char| c.is_ascii_digit()) {
                    assert_eq!(&name[..3], h.player, "{name}");
                }
                // Ironman saves are named by the game too.
                assert_eq!(h.ironman, name.starts_with("Ironman "), "{name}");
                n += 1;
            }
        }
        println!("parsed {n} saves");
    }
}
