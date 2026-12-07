//! Talks to the Discord app on this computer over its local IPC pipe.
//!
//! The protocol is small: each frame is an opcode and a length (both 32-bit
//! little-endian) followed by that much JSON. After a handshake naming the
//! application, `SET_ACTIVITY` commands set or clear the card, and Discord
//! answers each one. Nothing here touches the network.

use crate::json::{Json, quote};
use crate::view::Card;
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

const APPLICATION_ID: &str = "1579475049268646008";
/// Discord allows five activity updates per 20 seconds.
const MIN_GAP: Duration = Duration::from_secs(4);
const RETRY: Duration = Duration::from_secs(10);
/// Discord forgets the activity when it restarts, and a dead pipe only shows
/// up when written to, so the current card is sent again this often.
const REFRESH: Duration = Duration::from_secs(60);
/// How long to wait for Discord to answer before giving up on the connection.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);
/// Discord's answers are a few hundred bytes; anything far bigger is garbage.
const MAX_FRAME: u32 = 64 * 1024;

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;
const OP_PING: u32 = 3;
const OP_PONG: u32 = 4;

/// Keeps Discord showing the right card, within its rate limit.
pub struct Presence {
    ipc: Option<Ipc>,
    last_try: Option<Instant>,
    last_sent: Option<Instant>,
    /// What Discord shows now, as far as is known. `None` before anything was sent.
    shown: Option<Option<Card>>,
}

impl Presence {
    pub fn new() -> Presence {
        Presence { ipc: None, last_try: None, last_sent: None, shown: None }
    }

    /// Sends `want` if it differs from what Discord shows (or is due for a
    /// refresh) and the rate limit allows. Call again later if it didn't.
    pub fn update(&mut self, want: Option<Card>) {
        let stale = want.is_some() && self.last_sent.is_some_and(|t| t.elapsed() > REFRESH);
        if self.shown.as_ref() == Some(&want) && !stale {
            return;
        }
        if want.is_none() && self.ipc.is_none() {
            self.shown = Some(None);
            return;
        }
        if self.last_sent.is_some_and(|t| t.elapsed() < MIN_GAP) || !self.connect() {
            return;
        }
        let Some(ipc) = self.ipc.as_mut() else { return };
        self.last_sent = Some(Instant::now());
        match ipc.set_activity(want.as_ref()) {
            Ok(()) => {
                if self.shown.as_ref() != Some(&want) {
                    crate::log!("presence: {want:?}");
                }
                self.shown = Some(want);
            }
            Err(e) => {
                crate::log!("discord: {e}");
                self.ipc = None;
            }
        }
    }

    /// Clears the card and lets go of Discord, ignoring the rate limit: this
    /// runs once, when the game has closed.
    pub fn clear(&mut self) {
        if let Some(mut ipc) = self.ipc.take()
            && self.shown != Some(None)
        {
            let _ = ipc.set_activity(None);
            crate::log!("presence: cleared");
        }
    }

    fn connect(&mut self) -> bool {
        if self.ipc.is_some() {
            return true;
        }
        if self.last_try.is_some_and(|t| t.elapsed() < RETRY) {
            return false;
        }
        self.last_try = Some(Instant::now());
        // Not connecting just means Discord isn't running; try again later.
        self.ipc = Ipc::connect().ok();
        // A new connection starts with an empty card.
        self.shown = None;
        self.ipc.is_some()
    }
}

struct Ipc {
    pipe: Pipe,
    nonce: u64,
}

impl Ipc {
    fn connect() -> io::Result<Ipc> {
        let mut last = io::Error::from(io::ErrorKind::NotFound);
        for pipe in Pipe::candidates() {
            match pipe {
                Ok(pipe) => {
                    let mut ipc = Ipc { pipe, nonce: 0 };
                    ipc.send(OP_HANDSHAKE, &format!(r#"{{"v":1,"client_id":"{APPLICATION_ID}"}}"#))?;
                    // Discord answers with a READY event, or closes with a reason.
                    let (op, body) = ipc.receive(Instant::now() + ANSWER_TIMEOUT)?;
                    if op == OP_CLOSE {
                        return Err(io::Error::other(format!("refused: {body}")));
                    }
                    return Ok(ipc);
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn set_activity(&mut self, card: Option<&Card>) -> io::Result<()> {
        self.nonce += 1;
        let activity = card.map(activity_json).map(|a| format!(r#","activity":{a}"#)).unwrap_or_default();
        let msg = format!(
            r#"{{"cmd":"SET_ACTIVITY","args":{{"pid":{}{activity}}},"nonce":"{}"}}"#,
            std::process::id(),
            self.nonce
        );
        self.send(OP_FRAME, &msg)?;
        let deadline = Instant::now() + ANSWER_TIMEOUT;
        loop {
            let (op, body) = self.receive(deadline)?;
            match op {
                OP_PING => self.send(OP_PONG, &body)?,
                OP_CLOSE => return Err(io::Error::other(format!("closed: {body}"))),
                OP_FRAME => {
                    let Some(v) = Json::parse(&body) else { continue };
                    if v.get("nonce").and_then(Json::as_str) != Some(&self.nonce.to_string()) {
                        continue;
                    }
                    if v.get("evt").and_then(Json::as_str) == Some("ERROR") {
                        let why = v.get("data").and_then(|d| d.get("message")).and_then(Json::as_str);
                        return Err(io::Error::other(why.unwrap_or("error").to_string()));
                    }
                    return Ok(());
                }
                _ => {}
            }
        }
    }

    fn send(&mut self, op: u32, json: &str) -> io::Result<()> {
        let mut frame = Vec::with_capacity(8 + json.len());
        frame.extend_from_slice(&op.to_le_bytes());
        frame.extend_from_slice(&(json.len() as u32).to_le_bytes());
        frame.extend_from_slice(json.as_bytes());
        self.pipe.write_all(&frame)
    }

    fn receive(&mut self, deadline: Instant) -> io::Result<(u32, String)> {
        let mut head = [0u8; 8];
        self.pipe.read_until(&mut head, deadline)?;
        let op = u32::from_le_bytes(head[..4].try_into().unwrap());
        let len = u32::from_le_bytes(head[4..].try_into().unwrap());
        if len > MAX_FRAME {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "oversized frame"));
        }
        let mut body = vec![0u8; len as usize];
        self.pipe.read_until(&mut body, deadline)?;
        Ok((op, String::from_utf8_lossy(&body).into_owned()))
    }
}

/// Discord keeps text fields to 128 characters.
fn field(s: &str) -> String {
    quote(&s.chars().take(128).collect::<String>())
}

fn activity_json(c: &Card) -> String {
    let mut parts = vec![format!(r#""timestamps":{{"start":{}}}"#, c.since_ms)];
    if let Some(d) = &c.details {
        parts.push(format!(r#""details":{}"#, field(d)));
    }
    if let Some(s) = &c.state {
        parts.push(format!(r#""state":{}"#, field(s)));
    }
    if let Some(img) = &c.image {
        let mut assets = format!(r#""large_image":{}"#, quote(img));
        if let Some(t) = &c.image_text {
            assets += &format!(r#","large_text":{}"#, field(t));
        }
        if let Some(b) = &c.badge {
            assets += &format!(r#","small_image":{}"#, quote(b));
            if let Some(t) = &c.badge_text {
                assets += &format!(r#","small_text":{}"#, field(t));
            }
        }
        parts.push(format!(r#""assets":{{{assets}}}"#));
    }
    format!("{{{}}}", parts.join(","))
}

#[cfg(windows)]
struct Pipe(std::fs::File);

#[cfg(windows)]
impl Pipe {
    fn candidates() -> impl Iterator<Item = io::Result<Pipe>> {
        (0..10).map(|i| {
            std::fs::OpenOptions::new().read(true).write(true).open(format!(r"\\.\pipe\discord-ipc-{i}")).map(Pipe)
        })
    }

    fn write_all(&mut self, b: &[u8]) -> io::Result<()> {
        self.0.write_all(b)
    }

    /// Pipe reads can't time out, so this waits until the bytes are there.
    fn read_until(&mut self, buf: &mut [u8], deadline: Instant) -> io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Pipes::PeekNamedPipe;
        let mut done = 0;
        while done < buf.len() {
            let mut avail = 0u32;
            let h = self.0.as_raw_handle();
            // SAFETY: valid pipe handle; only the count of waiting bytes is asked for.
            let ok = unsafe {
                PeekNamedPipe(h, std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut avail, std::ptr::null_mut())
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            if avail == 0 {
                if Instant::now() >= deadline {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            let want = (buf.len() - done).min(avail as usize);
            let n = self.0.read(&mut buf[done..done + want])?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            done += n;
        }
        Ok(())
    }
}

#[cfg(unix)]
struct Pipe(std::os::unix::net::UnixStream);

#[cfg(unix)]
impl Pipe {
    /// Discord's socket sits in the runtime folder, or inside a sandbox's
    /// part of it for the Flatpak and Snap packages and for Vesktop.
    fn candidates() -> impl Iterator<Item = io::Result<Pipe>> {
        let bases: Vec<std::path::PathBuf> = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"]
            .iter()
            .filter_map(std::env::var_os)
            .map(Into::into)
            .chain(Some("/tmp".into()))
            .collect();
        let subs = [
            "",
            "app/com.discordapp.Discord",
            "app/com.discordapp.DiscordCanary",
            "snap.discord",
            ".flatpak/dev.vencord.Vesktop/xdg-run",
        ];
        bases.into_iter().flat_map(move |b| subs.map(|s| b.join(s))).flat_map(|dir| {
            (0..10)
                .map(move |i| std::os::unix::net::UnixStream::connect(dir.join(format!("discord-ipc-{i}"))).map(Pipe))
        })
    }

    fn write_all(&mut self, b: &[u8]) -> io::Result<()> {
        self.0.write_all(b)
    }

    fn read_until(&mut self, buf: &mut [u8], deadline: Instant) -> io::Result<()> {
        let left = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
        self.0.set_read_timeout(Some(left))?;
        self.0.read_exact(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_payload_is_valid_json() {
        let c = Card {
            details: Some("Großdeutsches \"Reich\"".into()),
            state: Some("x".repeat(300)),
            image: Some("https://example.org/a.png".into()),
            image_text: Some("Reich".into()),
            badge: Some("https://example.org/ironman.png".into()),
            badge_text: Some("Ironman".into()),
            since_ms: 1_700_000_000_000,
        };
        let v = Json::parse(&activity_json(&c)).expect("valid JSON");
        assert_eq!(v.get("details").and_then(Json::as_str), Some("Großdeutsches \"Reich\""));
        assert_eq!(v.get("state").and_then(Json::as_str).map(str::len), Some(128));
        let assets = v.get("assets").unwrap();
        assert_eq!(assets.get("large_text").and_then(Json::as_str), Some("Reich"));
        assert_eq!(assets.get("small_text").and_then(Json::as_str), Some("Ironman"));
        assert!(assets.get("small_image").is_some());
        let bare = Card { since_ms: 5, ..Card::default() };
        assert_eq!(activity_json(&bare), r#"{"timestamps":{"start":5}}"#);
    }
}
