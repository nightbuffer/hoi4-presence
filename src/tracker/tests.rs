//! Replays recordings of real sessions through the tracker.
//!
//! The recordings (`tests/traces`) list every file the game opened and closed,
//! sampled about every 80 ms, plus the read position of open saves and changes
//! to the game's log files. The replay samples them again at the tracker's own
//! polling rate, so files that open and close between two looks are missed
//! exactly as they would be in the app.

use super::*;
use std::collections::HashMap;
use std::time::UNIX_EPOCH;

#[derive(Debug, Clone)]
enum Event {
    Start {
        fresh: bool,
    },
    Exit,
    Open(PathBuf),
    Close(PathBuf),
    /// Read position of the save currently open, and its size. A position
    /// of -1 means the handle was gone: the recorder missed a close because
    /// the handle number was reused at once.
    Pos(i64, u64),
    /// One of the `random*.log` files changed: the logs were rotated.
    Rotate,
}

fn parse_time(s: &str) -> Duration {
    let mut it = s.split(':');
    let h: u64 = it.next().unwrap().parse().unwrap();
    let m: u64 = it.next().unwrap().parse().unwrap();
    let sec: f64 = it.next().unwrap().parse().unwrap();
    Duration::from_secs(h * 3600 + m * 60) + Duration::from_secs_f64(sec)
}

fn parse(trace: &str) -> Vec<(Duration, Event)> {
    let mut out = Vec::new();
    let mut lines = trace.lines().peekable();
    while let Some(line) = lines.next() {
        let Some((t, rest)) = line.split_once(' ') else { continue };
        let t = parse_time(t);
        let rest = rest.trim_start();
        let ev = if rest.starts_with("GAME STARTED") {
            // The recorder logs how many handles the game had when it found it.
            let n: usize = lines
                .peek()
                .and_then(|l| l.split("initial handles: ").nth(1))
                .and_then(|n| n.trim().parse().ok())
                .unwrap_or(0);
            Event::Start { fresh: n < 600 }
        } else if rest.starts_with("GAME EXITED") {
            Event::Exit
        } else if let Some(p) = rest.strip_prefix("OPEN") {
            Event::Open(PathBuf::from(p.trim()))
        } else if let Some(p) = rest.strip_prefix("CLOSE") {
            let p = PathBuf::from(p.trim());
            if key(&p).ends_with("/logs/random.log") {
                // Older recordings show rotation as the log being reopened.
                out.push((t, Event::Rotate));
            }
            Event::Close(p)
        } else if let Some(p) = rest.strip_prefix("POS") {
            let (a, b) = p.split_once('/').unwrap();
            Event::Pos(a.trim().parse().unwrap_or(0), b.trim().parse().unwrap_or(1))
        } else if let Some(g) = rest.strip_prefix("GROW") {
            if !g.trim_start().starts_with("random") {
                continue;
            }
            Event::Rotate
        } else {
            continue;
        };
        out.push((t, ev));
    }
    out
}

const USER: &str = r"C:\Users\player\Documents\Paradox Interactive\Hearts of Iron IV";

/// One game process within a recording.
struct Run {
    start: Duration,
    end: Duration,
    fresh: bool,
    /// (handle, path, opened, closed)
    files: Vec<(usize, PathBuf, Duration, Duration)>,
    /// (time, handle, position, size)
    positions: Vec<(Duration, usize, u64, u64)>,
    /// Save folder changes: (time, file it now holds, when written)
    save_writes: Vec<(Duration, PathBuf)>,
    rotations: Vec<Duration>,
}

fn runs(events: &[(Duration, Event)]) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    let mut open: HashMap<PathBuf, Vec<usize>> = HashMap::new();
    let mut next_handle = 4;
    for (t, ev) in events {
        match ev {
            Event::Start { fresh } => {
                open.clear();
                out.push(Run {
                    start: *t,
                    end: Duration::MAX,
                    fresh: *fresh,
                    files: vec![],
                    positions: vec![],
                    save_writes: vec![],
                    rotations: vec![],
                });
            }
            _ if out.is_empty() => {}
            Event::Exit => {
                let run = out.last_mut().unwrap();
                run.end = *t;
                for f in &mut run.files {
                    f.3 = f.3.min(*t);
                }
            }
            Event::Open(p) => {
                let run = out.last_mut().unwrap();
                next_handle += 4;
                open.entry(p.clone()).or_default().push(next_handle);
                run.files.push((next_handle, p.clone(), *t, Duration::MAX));
            }
            Event::Close(p) => {
                let run = out.last_mut().unwrap();
                if let Some(h) = open.get_mut(p).and_then(|v| (!v.is_empty()).then(|| v.remove(0)))
                    && let Some(f) = run.files.iter_mut().find(|f| f.0 == h)
                {
                    f.3 = *t;
                }
                let k = key(p);
                if let Some(stem) = k.strip_suffix("_temp.hoi4") {
                    // The game renames the finished temp file over the real save.
                    let name = Path::new(stem).file_name().unwrap().to_string_lossy().to_string();
                    let target = Path::new(USER).join("save games").join(format!("{name}.hoi4"));
                    run.save_writes.push((*t, target));
                }
            }
            Event::Pos(pos, len) => {
                let run = out.last_mut().unwrap();
                // The position belongs to the save open at the time.
                let save = run.files.iter_mut().rev().find(|f| f.3 == Duration::MAX && is_save(&key(&f.1)));
                if let Some(f) = save {
                    if *pos < 0 {
                        f.3 = *t;
                    } else {
                        let h = f.0;
                        run.positions.push((*t, h, *pos as u64, *len));
                    }
                }
            }
            Event::Rotate => {
                if let Some(run) = out.last_mut() {
                    run.rotations.push(*t);
                }
            }
        }
    }
    out
}

/// Answers the tracker's questions as of `now` in the recording.
struct TraceEnv<'a> {
    run: &'a Run,
    now: Duration,
}

fn wall(d: Duration) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_800_000_000) + d
}

impl Env for TraceEnv<'_> {
    fn len(&self, path: &Path) -> Option<u64> {
        let handles: Vec<usize> = self.run.files.iter().filter(|f| f.1 == path).map(|f| f.0).collect();
        let len = self.run.positions.iter().rev().find(|p| handles.contains(&p.1)).map(|p| p.3);
        Some(len.unwrap_or(60 << 20))
    }
    fn modified(&self, path: &Path) -> Option<SystemTime> {
        let k = key(path);
        let times: Vec<Duration> = if k.ends_with("/save games") {
            // Creating the temp file and renaming it both change the folder.
            let creates = self.run.files.iter().filter(|f| key(&f.1).ends_with("_temp.hoi4")).map(|f| f.2);
            creates.chain(self.run.save_writes.iter().map(|w| w.0)).filter(|t| *t <= self.now).collect()
        } else if k.ends_with("/logs") {
            self.run.rotations.iter().copied().filter(|t| *t <= self.now).collect()
        } else {
            vec![]
        };
        Some(wall(times.into_iter().max().unwrap_or_default()))
    }
    fn position(&self, handle: usize) -> Option<u64> {
        let p = self.run.positions.iter().rev().find(|p| p.1 == handle && p.0 <= self.now);
        Some(p.map(|p| p.2).unwrap_or(0))
    }
    fn handle_path(&self, handle: usize) -> Option<PathBuf> {
        let f = self.run.files.iter().find(|f| f.0 == handle)?;
        (f.2 <= self.now && self.now < f.3).then(|| f.1.clone())
    }
    fn newest_save(&self, _dir: &Path) -> Option<(PathBuf, SystemTime)> {
        let w = self.run.save_writes.iter().rev().find(|w| w.0 <= self.now);
        Some(match w {
            Some((t, p)) => (p.clone(), wall(*t)),
            None => (PathBuf::from("old.hoi4"), wall(Duration::ZERO)),
        })
    }
    fn newest_rotation(&self, _logs: &Path) -> Option<SystemTime> {
        let t = self.run.rotations.iter().copied().filter(|t| *t <= self.now).max();
        Some(wall(t.unwrap_or_default()))
    }
    fn campaign(&self, save: &Path) -> Option<Campaign> {
        // The recordings hold Windows paths, which Path does not split on Linux.
        // Case is kept so preview names still match.
        let path = save.to_string_lossy().replace('\\', "/");
        let name = path.rsplit('/').next()?.trim_end_matches(".hoi4").to_string();
        Some(Campaign { tag: name.clone(), country: name, ideology: "x".into(), date: None, flag_url: None })
    }
}

/// What the tracker reported over a recording: (time, activity), on change.
fn replay(trace: &str) -> Vec<(Duration, Option<Activity>)> {
    let events = parse(trace);
    let base = Instant::now();
    let mut timeline = Vec::new();
    for run in runs(&events) {
        let env = TraceEnv { run: &run, now: run.start };
        let initial: Vec<Opened> =
            run.files.iter().filter(|f| f.2 <= run.start).map(|f| Opened { handle: f.0, path: f.1.clone() }).collect();
        let mut tracker = Tracker::new(base + run.start, run.fresh, Some(USER.into()), &initial, &env);
        let mut seen: Vec<usize> = initial.iter().map(|o| o.handle).collect();
        let mut now = run.start;
        let last = run.end.min(run.files.iter().map(|f| f.2).max().unwrap_or(run.start) + Duration::from_secs(60));
        timeline.push((now, Some(tracker.activity().clone())));
        while now < last {
            now += tracker.poll_interval();
            let env = TraceEnv { run: &run, now };
            let open_now: Vec<&(usize, PathBuf, Duration, Duration)> =
                run.files.iter().filter(|f| f.2 <= now && now < f.3).collect();
            let opened: Vec<Opened> = open_now
                .iter()
                .filter(|f| !seen.contains(&f.0))
                .map(|f| Opened { handle: f.0, path: f.1.clone() })
                .collect();
            let closed: Vec<PathBuf> = seen
                .iter()
                .filter(|h| !open_now.iter().any(|f| f.0 == **h))
                .filter_map(|h| run.files.iter().find(|f| f.0 == *h).map(|f| f.1.clone()))
                .collect();
            seen = open_now.iter().map(|f| f.0).collect();
            tracker.step(base + now, &opened, &closed, &env);
            if timeline.last().map(|l| l.1.as_ref()) != Some(Some(tracker.activity())) {
                timeline.push((now, Some(tracker.activity().clone())));
            }
        }
        if run.end != Duration::MAX {
            timeline.push((run.end, None));
        }
    }
    timeline
}

fn at(timeline: &[(Duration, Option<Activity>)], clock: &str) -> Option<Activity> {
    let t = parse_time(clock);
    timeline.iter().rev().find(|e| e.0 <= t).and_then(|e| e.1.clone())
}

fn name(a: &Option<Activity>) -> String {
    match a {
        None => "not running".into(),
        Some(Activity::Starting { .. }) => "starting".into(),
        Some(Activity::Loading { campaign, .. }) => {
            format!("loading {}", campaign.as_ref().map(|c| c.tag.as_str()).unwrap_or("?"))
        }
        Some(Activity::Playing(Some(c))) => format!("playing {}", c.tag),
        Some(Activity::Playing(None)) => "playing ?".into(),
        Some(a) => format!("{a:?}"),
    }
}

/// Checks the activity at each moment, with what the player was doing then.
fn expect(timeline: &[(Duration, Option<Activity>)], checks: &[(&str, &str)]) {
    let mut failed = Vec::new();
    for (clock, want) in checks {
        let got = name(&at(timeline, clock));
        if got != *want {
            failed.push(format!("{clock}: expected {want}, got {got}"));
        }
    }
    if !failed.is_empty() {
        let dump: Vec<String> =
            timeline.iter().map(|(t, a)| format!("{:>8.1}s {}", t.as_secs_f64(), name(a))).collect();
        panic!("{}\n\ntimeline:\n{}", failed.join("\n"), dump.join("\n"));
    }
}

/// The same activity may never come from a save that was only previewed.
fn no_preview_loads(timeline: &[(Duration, Option<Activity>)], previews: &[&str]) {
    for (t, a) in timeline {
        if let Some(Activity::Loading { campaign: Some(c), .. }) = a {
            assert!(!previews.contains(&c.tag.as_str()), "preview of {} taken for a load at {t:?}", c.tag);
        }
    }
}

#[test]
fn overhaul_session() {
    let tl = replay(include_str!("../../tests/traces/tno_overhaul.log"));
    expect(
        &tl,
        &[
            ("13:52:00", "starting"),
            // The map steps and save previews come around 13:53:54-58.
            ("13:54:05", "MainMenu"),
            ("13:54:50", "ChoosingCountry"),
            // Saved over `tno_test` at 13:56:10, before loading it.
            ("13:56:12", "playing tno_test"),
            ("13:56:20", "loading tno_test"),
            ("13:56:40", "playing tno_test"),
            ("14:01:40", "not running"),
            // Second launch: menu with a 0.16 s preview, multiplayer browser,
            // single player setup, back out, then a load.
            ("14:02:20", "starting"),
            ("14:02:45", "MainMenu"),
            ("14:02:57", "MultiplayerMenu"),
            ("14:03:10", "ChoosingCountry"),
            ("14:03:40", "MainMenu"),
            ("14:03:55", "loading tno_test"),
            ("14:04:10", "playing tno_test"),
            ("14:04:44", "playing tno_test"),
            ("14:04:58", "MainMenu"),
            ("14:05:45", "ChoosingCountry"),
            // The first autosave of a new campaign names it.
            ("14:06:40", "playing autosave"),
            ("14:06:55", "playing tno_test"),
            ("14:08:30", "not running"),
        ],
    );
    no_preview_loads(&tl, &["JAP_1942_09_30_03", "GER_1913_11_01_03", "ITA_1939_01_11_12", "AUS_1942_09_28_21"]);
}

#[test]
fn vanilla_with_mods() {
    let tl = replay(include_str!("../../tests/traces/vanilla_mods.log"));
    expect(
        &tl,
        &[
            // Recording began with the game already in the menu.
            ("13:11:10", "Unknown"),
            ("13:11:33", "loading pre-formation"),
            ("13:11:40", "playing pre-formation"),
            ("13:11:52", "MainMenu"),
            ("13:11:59", "MultiplayerMenu"),
            ("13:12:05", "MultiplayerLobby"),
            ("13:12:11", "MainMenu"),
            ("13:12:20", "not running"),
            ("13:12:40", "starting"),
            ("13:13:25", "MainMenu"),
            ("13:13:36", "loading post-formation"),
            ("13:13:46", "playing post-formation"),
            ("13:22:30", "MainMenu"),
            ("13:23:00", "ChoosingCountry"),
            ("13:25:00", "loading post-formation"),
            ("13:25:10", "playing post-formation"),
        ],
    );
    no_preview_loads(&tl, &["GER_1937_07_30_05", "GER_1941_09_11_22", "GER_1938_07_06_14"]);
}

#[test]
fn multiplayer_menus() {
    let tl = replay(include_str!("../../tests/traces/multiplayer.log"));
    expect(
        &tl,
        &[
            ("13:26:30", "starting"),
            ("13:26:55", "MainMenu"),
            ("13:27:25", "MultiplayerMenu"),
            ("13:27:29", "MainMenu"),
            ("13:27:45", "MultiplayerMenu"),
            ("13:27:50", "MultiplayerLobby"),
            ("13:29:12", "MainMenu"),
            ("13:29:30", "not running"),
            // A 0.43 s preview at 13:34:20 must not count as a load.
            ("13:34:30", "MainMenu"),
            ("13:35:05", "MultiplayerMenu"),
            ("13:35:12", "MultiplayerLobby"),
        ],
    );
    no_preview_loads(&tl, &["GER_1939_04_02_14", "GER_1942_12_19_01"]);
}

#[test]
fn startup_steps_match_folders_only() {
    assert_eq!(startup_step("c:/g/hearts of iron iv/events"), Some(71));
    assert_eq!(startup_step("c:/w/394360/3848543775/events"), Some(71));
    assert_eq!(startup_step("c:/g/hearts of iron iv/events/ttbe_romania.txt"), None);
    assert_eq!(startup_step("c:/g/gfx/interface/events/bg.dds"), None);
    assert_eq!(startup_step(&key(Path::new(r"C:\g\common\ideologies"))), Some(39));
    assert_eq!(startup_step("/home/x/hoi4/map/trees.bmp"), Some(97));
}

#[test]
fn saves_are_files_directly_in_save_games() {
    assert!(is_save("/d/hearts of iron iv/save games/ger.hoi4"));
    assert!(is_save("c:/u/documents/paradox interactive/hearts of iron iv/save games/a b.hoi4"));
    assert!(!is_save("/d/hearts of iron iv/save games/old/ger.hoi4"));
    assert!(!is_save("/d/hearts of iron iv/save games/ger.hoi4.bak"));
}

#[test]
fn user_folder_comes_from_the_game_log() {
    let run = Run {
        start: Duration::ZERO,
        end: Duration::MAX,
        fresh: true,
        files: vec![],
        positions: vec![],
        save_writes: vec![],
        rotations: vec![],
    };
    let env = TraceEnv { run: &run, now: Duration::ZERO };
    let proton = "/home/a/.steam/steam/steamapps/compatdata/394360/pfx/drive_c/users/steamuser/Documents/Paradox Interactive/Hearts of Iron IV";
    let initial = [Opened { handle: 3, path: PathBuf::from(format!("{proton}/logs/game.log")) }];
    let t = Tracker::new(Instant::now(), false, Some("/wrong".into()), &initial, &env);
    assert_eq!(t.user_dir(), Some(Path::new(proton)));
}

/// Startup with nothing but quiet after the folder steps still ends.
#[test]
fn silent_startup_ends_in_the_menu() {
    let run = Run {
        start: Duration::ZERO,
        end: Duration::MAX,
        fresh: true,
        files: vec![],
        positions: vec![],
        save_writes: vec![],
        rotations: vec![],
    };
    let env = TraceEnv { run: &run, now: Duration::ZERO };
    let t0 = Instant::now();
    let mut t = Tracker::new(t0, true, None, &[], &env);
    let events = Opened { handle: 8, path: PathBuf::from("/g/events") };
    t.step(t0, &[events], &[], &env);
    assert_eq!(t.activity(), &Activity::Starting { percent: 71 });
    t.step(t0 + Duration::from_secs(19), &[], &[], &env);
    assert_eq!(t.activity(), &Activity::Starting { percent: 71 });
    t.step(t0 + Duration::from_secs(21), &[], &[], &env);
    assert_eq!(t.activity(), &Activity::MainMenu);
}
