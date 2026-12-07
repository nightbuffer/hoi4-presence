//! Reads the small header at the start of a HOI4 save.
//!
//! The header holds the player tag, ruling party, date, difficulty, ironman
//! and cosmetic tag. Binary (`HOI4bin`, the default) and text (`HOI4txt`)
//! saves are handled. The leader's ideology is further in; see
//! [`read_leader_ideology`].

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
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
            T_BOOL => Some(Value::Int(self.bytes(1)?[0] as i64)),
            // HOI4 writes 0x000d with 8 bytes, not 4.
            T_F32 | T_F64 | T_U64 | T_I64 => self.bytes(8).map(|_| Value::Other),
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

// ------------------------------------------------------------ leader

// The ruling party's sub-ideology (`social_democracy` rather than
// `democratic`) is not in the header. It sits in the player's country, in
// `politics = { parties = { <party> = { country_leader = { { ideology = ...`.
// Countries are far into the file (up to 95% of it in a big modded save), so
// the file is streamed in small chunks and searched for byte patterns
// instead of being parsed.
//
// The first save is searched from the top: the player's country, then its
// politics block. After that, [`Spot`] remembers where the block was and
// which characters lead its parties. The next save is searched outward from
// there. A politics block is taken as the player's when it names one of the
// same party leaders and the player's country starts about as far before it
// as last time. Ids alone aren't enough: they are handed out in order at game
// start, so in another campaign the same numbers can belong to someone else.
// So an autosave usually costs two small reads.

/// `TAG = { <first field of a country> =`, minus the leading string token.
const COUNTRY: [u8; 8] = [0x01, 0x00, 0x03, 0x00, 0xb0, 0x30, 0x01, 0x00];
/// `politics = { parties = {`
const POLITICS: [u8; 12] = [0xfa, 0x2f, 0x01, 0x00, 0x03, 0x00, 0xf8, 0x2f, 0x01, 0x00, 0x03, 0x00];
const F_LEADERS: u16 = 0x3035;
const F_CHARACTER: u16 = 0x4c16;
const F_ID: u16 = 0x000b;
const CHUNK: usize = 64 * 1024;
/// How far from the last spot to look before searching the whole file.
const WINDOWS: [u64; 3] = [64 * 1024, 1024 * 1024, 8 * 1024 * 1024];
/// How far the country's start may have moved relative to its politics.
const COUNTRY_WINDOWS: [u64; 2] = [64 * 1024, 1024 * 1024];

/// Where the player's politics block was in the last save read.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Spot {
    tag: String,
    /// Offset of the politics block.
    at: u64,
    /// How far before it the country starts.
    back: u64,
    leaders: Vec<u32>,
}

struct Found {
    country: u64,
    at: u64,
    politics: Politics,
}

enum Hit<'a> {
    Country(&'a [u8]),
    Politics,
}

/// The tag of a country block starting at `w`, if one does.
fn country_at(w: &[u8]) -> Option<&[u8]> {
    match w {
        [0x0f | 0x17, 0x00, 0x03, 0x00, tag @ ..] if tag.len() >= 11 && tag[3..11] == COUNTRY => Some(&tag[..3]),
        _ => None,
    }
}

/// The current leader's ideology for `party` in `tag`'s politics, e.g.
/// `nazism`. `spot` carries what was learned from the last save to the next.
pub fn read_leader_ideology(path: &Path, tag: &str, party: &str, spot: &mut Option<Spot>) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut head = [0u8; 7];
    file.read_exact(&mut head).ok()?;
    if &head != b"HOI4bin" || tag.len() != 3 {
        return None;
    }
    let near = spot.as_ref().filter(|s| s.tag == tag && !s.leaders.is_empty());
    let found = near
        .and_then(|s| near_last(&mut file, s, party.as_bytes()))
        .or_else(|| from_top(&mut file, tag.as_bytes(), party.as_bytes()));
    let Some(Found { country, at, politics }) = found else {
        *spot = None;
        return None;
    };
    *spot = Some(Spot { tag: tag.to_string(), at, back: at - country, leaders: politics.leaders });
    politics.leader
}

/// Looks around the last spot for a politics block led by the same people,
/// in the same country.
fn near_last(file: &mut File, last: &Spot, party: &[u8]) -> Option<Found> {
    for w in WINDOWS {
        let mut found = None;
        scan(file, last.at.saturating_sub(w), last.at + w, |file, at, hit| {
            if let Hit::Politics = hit
                && let Some(politics) = politics_at(file, at, party)
                && politics.leaders.iter().any(|id| last.leaders.contains(id))
                && let Some(country) = country_before(file, at, last)
            {
                found = Some(Found { country, at, politics });
                return true;
            }
            false
        })?;
        if found.is_some() {
            return found;
        }
    }
    None
}

/// Where `last.tag` starts, if it is the last country to start before the
/// politics block at `at`, looking around where it started last time.
fn country_before(file: &mut File, at: u64, last: &Spot) -> Option<u64> {
    let expect = at.checked_sub(last.back)?;
    for w in COUNTRY_WINDOWS {
        let mut ours = None;
        scan(file, expect.saturating_sub(w), (expect + w).min(at), |_, c, hit| {
            if let Hit::Country(t) = hit {
                ours = (t == last.tag.as_bytes()).then_some(c);
            }
            false
        })?;
        if ours.is_some() {
            return ours;
        }
    }
    None
}

/// Finds the country `tag`, then the first politics block after it.
fn from_top(file: &mut File, tag: &[u8], party: &[u8]) -> Option<Found> {
    let mut country = None;
    let mut found = None;
    scan(file, 0, u64::MAX, |file, at, hit| match hit {
        Hit::Country(t) => {
            // Another country starting first means ours has no politics.
            let stop = country.is_some();
            country = (t == tag).then_some(at);
            stop
        }
        Hit::Politics => match country {
            Some(c) => {
                found = politics_at(file, at, party).map(|politics| Found { country: c, at, politics });
                true
            }
            None => false,
        },
    })?;
    found
}

/// Streams `from..to` in chunks and calls `on` for every pattern, with the
/// file offset where it starts, until `on` returns true. The file is handed
/// back so `on` can read around; the scan seeks back afterwards.
fn scan(file: &mut File, from: u64, to: u64, mut on: impl FnMut(&mut File, u64, Hit) -> bool) -> Option<()> {
    const KEEP: usize = 15; // longest pattern, so matches across chunks aren't missed
    let mut buf = vec![0u8; CHUNK + KEEP];
    let mut len = 0;
    let mut base = from; // file offset of buf[0]
    file.seek(SeekFrom::Start(from)).ok()?;
    while base < to {
        let n = file.read(&mut buf[len..]).ok()?;
        let eof = n == 0;
        len += n;
        // Only start a match where the whole pattern is in the buffer, unless the file ended.
        let end = if eof { len } else { len.saturating_sub(KEEP) };
        let end = end.min(usize::try_from(to - base).unwrap_or(usize::MAX));
        for i in 0..end {
            let w = &buf[i..len];
            let hit = match w[0] {
                0x0f | 0x17 => country_at(w).map(Hit::Country),
                0xfa if w.starts_with(&POLITICS) => Some(Hit::Politics),
                _ => None,
            };
            if let Some(hit) = hit {
                let resume = file.stream_position().ok()?;
                if on(file, base + i as u64, hit) {
                    return Some(());
                }
                file.seek(SeekFrom::Start(resume)).ok()?;
            }
        }
        if eof {
            break;
        }
        buf.copy_within(end..len, 0);
        base += end as u64;
        len -= end;
    }
    Some(())
}

fn politics_at(file: &mut File, at: u64, party: &[u8]) -> Option<Politics> {
    file.seek(SeekFrom::Start(at)).ok()?;
    let mut buf = Vec::with_capacity(CHUNK);
    file.take(CHUNK as u64).read_to_end(&mut buf).ok()?;
    read_politics(&buf, party)
}

#[derive(Debug, Default, PartialEq)]
struct Politics {
    /// `party`'s current leader's ideology.
    leader: Option<String>,
    /// Ids of every party's leaders.
    leaders: Vec<u32>,
}

/// `buf` starts with [`POLITICS`]. Reads up to the end of `parties`.
fn read_politics(buf: &[u8], party: &[u8]) -> Option<Politics> {
    #[derive(Clone, Copy, PartialEq)]
    enum Key<'a> {
        Tok(u16),
        Str(&'a [u8]),
        None,
    }
    let mut r = Reader { buf, pos: POLITICS.len() };
    let mut out = Politics::default();
    let mut path: Vec<Key> = Vec::new(); // inside `parties`
    let mut key = Key::None;
    let mut after_equals = false;
    while let Some(tok) = r.u16() {
        match tok {
            T_EQUALS => {
                after_equals = true;
                continue;
            }
            T_OPEN => {
                path.push(if after_equals { key } else { Key::None });
                key = Key::None;
            }
            T_CLOSE => {
                if path.pop().is_none() {
                    return Some(out); // end of `parties`
                }
                key = Key::None;
            }
            _ => {
                let v = match r.scalar(tok) {
                    Some(v) => v?,
                    None => {
                        if !after_equals {
                            key = Key::Tok(tok);
                        }
                        Value::Other
                    }
                };
                if after_equals {
                    match (path.as_slice(), key, v) {
                        ([Key::Str(p), Key::Tok(F_LEADERS), Key::None], Key::Tok(F_IDEOLOGY), Value::Str(s))
                            if *p == party && out.leader.is_none() && !s.is_empty() =>
                        {
                            out.leader = Some(String::from_utf8_lossy(s).into_owned());
                        }
                        ([.., Key::Tok(F_CHARACTER)], Key::Tok(F_ID), Value::Int(id)) => {
                            out.leaders.extend(u32::try_from(id).ok());
                        }
                        _ => {}
                    }
                    key = Key::None;
                } else if let Value::Str(s) = v {
                    key = Key::Str(s);
                }
            }
        }
        after_equals = false;
    }
    None // cut off before the end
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

    /// Writes a binary token stream: `#hex` ids, `=`, `{`, `}`, `u:N` numbers and strings.
    fn binary(parts: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for p in parts {
            let tok = match *p {
                "=" => Some(T_EQUALS),
                "{" => Some(T_OPEN),
                "}" => Some(T_CLOSE),
                _ => p.strip_prefix('#').map(|h| u16::from_str_radix(h, 16).unwrap()),
            };
            if let Some(n) = p.strip_prefix("u:") {
                out.extend(T_U32.to_le_bytes());
                out.extend(n.parse::<u32>().unwrap().to_le_bytes());
                continue;
            }
            match tok {
                Some(t) => out.extend(t.to_le_bytes()),
                None => {
                    out.extend(T_UNQUOTED.to_le_bytes());
                    out.extend((p.len() as u16).to_le_bytes());
                    out.extend(p.as_bytes());
                }
            }
        }
        out
    }

    /// A politics block whose `fascism` party is led by `leader` (character `id`).
    fn politics(leader: &str, id: u32) -> Vec<u8> {
        let id = format!("u:{id}");
        let mut p = POLITICS.to_vec();
        p.extend(binary(&[
            "fascism", "=", "{", "#3035", "=", "{", "{", "#2e3e", "=", leader, "#4c16", "=", "{", "#000b", "=", &id,
            "#00e1", "=", "u:73", "}", "}", "}", "}", "}", "#3008", "=", "fascism", "}",
        ]));
        p
    }

    fn country(tag: &str) -> Vec<u8> {
        let mut c = binary(&[tag]);
        c.extend(COUNTRY);
        c.extend(T_I32.to_le_bytes());
        c.extend(5i32.to_le_bytes());
        c
    }

    #[test]
    fn leader_of_the_ruling_party() {
        let mut buf = POLITICS.to_vec();
        buf.extend(binary(&[
            "democratic",
            "=",
            "{",
            "#3035",
            "=",
            "{",
            "{",
            "#2e3e",
            "=",
            "conservatism",
            "#4c16",
            "=",
            "{",
            "#000b",
            "=",
            "u:10",
            "#00e1",
            "=",
            "u:73",
            "}",
            "}",
            "}",
            "}",
            "fascism",
            "=",
            "{",
            "#2c8d",
            "=",
            "{",
            "#2e3e",
            "=",
            "decoy",
            "}",
            "#3035",
            "=",
            "{",
            "{",
            "#4c16",
            "=",
            "{",
            "#000b",
            "=",
            "u:11",
            "}",
            "#2e3e",
            "=",
            "nazism",
            "}",
            "{",
            "#2e3e",
            "=",
            "second",
            "}",
            "}",
            "}",
            "neutrality",
            "=",
            "{",
            "}",
            "}",
            "#3008",
            "=",
            "fascism",
            "}",
        ]));
        let p = read_politics(&buf, b"fascism").unwrap();
        assert_eq!(p, Politics { leader: Some("nazism".into()), leaders: vec![10, 11] });
        assert_eq!(read_politics(&buf, b"democratic").unwrap().leader.as_deref(), Some("conservatism"));
        assert_eq!(read_politics(&buf, b"neutrality").unwrap().leader, None);
        assert_eq!(read_politics(&buf, b"communism").unwrap().leader, None);
        assert_eq!(read_politics(&buf[..buf.len() / 2], b"fascism"), None);
    }

    #[test]
    fn found_from_the_top_then_near_the_last_spot() {
        let dir = std::env::temp_dir().join(format!("hoi4p-leader-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, save: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, save).unwrap();
            path
        };

        // First save: three countries, ITA's start and politics across chunk boundaries.
        let mut save = b"HOI4bin".to_vec();
        save.extend(country("GER"));
        save.extend(politics("nazism", 1));
        save.resize(CHUNK * 3 - 9, 0);
        save.extend(country("ITA"));
        save.resize(CHUNK * 5 - 5, 0);
        let ita_at = save.len() as u64;
        save.extend(politics("fascism_ideology", 7));
        save.extend(country("JAP"));
        let first = write("a.hoi4", &save);

        let mut spot = None;
        assert_eq!(read_leader_ideology(&first, "ITA", "fascism", &mut spot).as_deref(), Some("fascism_ideology"));
        let ita_starts = CHUNK as u64 * 3 - 9;
        assert_eq!(spot, Some(Spot { tag: "ITA".into(), at: ita_at, back: ita_at - ita_starts, leaders: vec![7] }));

        // Next save: everything moved 300 KB on and ITA has a new leader
        // (same character). Another country's politics sits right on the old
        // spot and shares a leader id; it is skipped because it isn't ITA's.
        let shift = 300 * 1024;
        let mut next = b"HOI4bin".to_vec();
        next.resize(ita_at as usize, 0);
        next.extend(politics("nazism", 7));
        next.resize((ita_starts + shift) as usize, 0);
        next.extend(country("ITA"));
        next.resize((ita_at + shift) as usize, 0);
        next.extend(politics("integralism", 7));
        next.extend(country("JAP"));
        let next = write("b.hoi4", &next);
        let mut s = spot.clone();
        assert_eq!(read_leader_ideology(&next, "ITA", "fascism", &mut s).as_deref(), Some("integralism"));
        assert_eq!(s.as_ref().unwrap().at, ita_at + shift);
        // Found by the search near the spot, not from the top.
        let last = spot.clone().unwrap();
        let mut f = File::open(&next).unwrap();
        let near = near_last(&mut f, &last, b"fascism").unwrap();
        assert_eq!((near.country, near.at), (ita_starts + shift, ita_at + shift));
        // Ids match GER's politics, but the country before it is GER, not
        // ITA (the case of a spot left over from another campaign).
        let ger_at = 7 + country("GER").len() as u64;
        let stale = Spot { tag: "ITA".into(), at: ger_at, back: ger_at - 7, leaders: vec![1] };
        let mut f = File::open(&first).unwrap();
        assert!(near_last(&mut f, &stale, b"fascism").is_none());
        let ger = Spot { tag: "GER".into(), ..stale };
        assert_eq!(near_last(&mut f, &ger, b"fascism").unwrap().politics.leader.as_deref(), Some("nazism"));

        // Spot for another campaign or country: searched from the top.
        let mut other = Some(Spot { tag: "ITA".into(), at: 50, back: 10, leaders: vec![99] });
        assert_eq!(read_leader_ideology(&first, "ITA", "fascism", &mut other).as_deref(), Some("fascism_ideology"));
        let mut ger = spot.clone();
        assert_eq!(read_leader_ideology(&first, "GER", "fascism", &mut ger).as_deref(), Some("nazism"));
        assert_eq!(ger.unwrap().tag, "GER");

        // JAP has no politics before the file ends; SOV doesn't exist.
        let mut s = spot.clone();
        assert_eq!(read_leader_ideology(&first, "JAP", "fascism", &mut s), None);
        assert_eq!(s, None);
        assert_eq!(read_leader_ideology(&first, "SOV", "fascism", &mut None), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Every binary save in your own save folder: `cargo test --release -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn leader_in_all_local_saves() {
        use std::time::{Duration, Instant};
        let dir = crate::paths::user_dir().unwrap().join("save games");
        let mut saves: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "hoi4"))
            .collect();
        saves.sort_by_key(|p| std::fs::metadata(p).unwrap().modified().unwrap());
        let (mut top, mut again, mut chained) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
        let mut slowest = (Duration::ZERO, String::new());
        let mut carried = None;
        for p in &saves {
            let h = read_header_file(p).unwrap();
            let time = |spot: &mut Option<Spot>| {
                let t = Instant::now();
                let l = read_leader_ideology(p, &h.player, &h.ideology, spot);
                (l.unwrap_or_else(|| panic!("{}: no leader for {} {}", p.display(), h.player, h.ideology)), t.elapsed())
            };
            let mut spot = None;
            let (leader, t) = time(&mut spot);
            top += t;
            // The same save again with its own spot: an autosave where nothing moved.
            let (l, t) = time(&mut spot);
            assert_eq!(l, leader);
            again += t;
            // Carrying the spot over from the previous save, as one session does.
            let before = carried.clone();
            let (l, t) = time(&mut carried);
            assert_eq!(l, leader, "{} after {before:?}", p.display());
            chained += t;
            if t > slowest.0 {
                slowest = (t, format!("{} ({} {leader})", p.display(), h.player));
            }
        }
        let n = saves.len() as u32;
        println!(
            "{n} saves; average from the top {:?}, same spot {:?}, carried from the previous save {:?}; slowest carried {:?} {}",
            top / n,
            again / n,
            chained / n,
            slowest.0,
            slowest.1
        );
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
