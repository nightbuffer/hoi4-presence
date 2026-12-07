//! A small D-Bus client: enough to sit on the session bus, serve two objects
//! and call a few methods. The wire format is specified at
//! <https://dbus.freedesktop.org/doc/dbus-specification.html>; this covers
//! the parts the notification area protocols use. Little-endian only, which
//! is what every x86 and ARM desktop sends.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Byte(u8),
    Bool(bool),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    F64(f64),
    Str(String),
    Path(String),
    Sig(String),
    /// Element signature, then the elements; the signature is needed for empty arrays.
    Array(String, Vec<Value>),
    /// `ay`, kept as plain bytes: one `Value` per byte would take 32 times the memory.
    Bytes(Vec<u8>),
    Struct(Vec<Value>),
    DictEntry(Box<Value>, Box<Value>),
    Variant(Box<Value>),
}

impl Value {
    pub fn signature(&self) -> String {
        match self {
            Value::Byte(_) => "y".into(),
            Value::Bool(_) => "b".into(),
            Value::I32(_) => "i".into(),
            Value::U32(_) => "u".into(),
            Value::I64(_) => "x".into(),
            Value::U64(_) => "t".into(),
            Value::F64(_) => "d".into(),
            Value::Str(_) => "s".into(),
            Value::Path(_) => "o".into(),
            Value::Sig(_) => "g".into(),
            Value::Array(elem, _) => format!("a{elem}"),
            Value::Bytes(_) => "ay".into(),
            Value::Struct(v) => format!("({})", v.iter().map(Value::signature).collect::<String>()),
            Value::DictEntry(k, v) => format!("{{{}{}}}", k.signature(), v.signature()),
            Value::Variant(_) => "v".into(),
        }
    }

    pub fn str(s: impl Into<String>) -> Value {
        Value::Str(s.into())
    }

    pub fn variant(v: Value) -> Value {
        Value::Variant(Box::new(v))
    }

    /// `a{sv}` from name and value pairs.
    pub fn dict(entries: Vec<(&str, Value)>) -> Value {
        let e = entries
            .into_iter()
            .map(|(k, v)| Value::DictEntry(Box::new(Value::str(k)), Box::new(Value::variant(v))))
            .collect();
        Value::Array("{sv}".into(), e)
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) | Value::Path(s) | Value::Sig(s) => Some(s),
            Value::Variant(v) => v.as_str(),
            _ => None,
        }
    }

    pub fn as_i32(&self) -> Option<i32> {
        match self {
            Value::I32(i) => Some(*i),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(_, v) => Some(v),
            _ => None,
        }
    }
}

fn alignment(sig: u8) -> usize {
    match sig {
        b'y' | b'g' | b'v' => 1,
        b'n' | b'q' => 2,
        b'b' | b'i' | b'u' | b's' | b'o' | b'a' | b'h' => 4,
        _ => 8, // x t d ( {
    }
}

/// Splits the first complete type off a signature: `"a{sv}i"` -> `("a{sv}", "i")`.
fn first_type(sig: &str) -> Option<(&str, &str)> {
    let b = sig.as_bytes();
    let mut i = 0;
    while *b.get(i)? == b'a' {
        i += 1;
    }
    let open = b[i];
    if open == b'(' || open == b'{' {
        let close = if open == b'(' { b')' } else { b'}' };
        let mut depth = 0;
        loop {
            match *b.get(i)? {
                c if c == open => depth += 1,
                c if c == close => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }
    sig.split_at_checked(i + 1)
}

struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    fn pad(&mut self, n: usize) {
        while !self.buf.len().is_multiple_of(n) {
            self.buf.push(0);
        }
    }

    fn u32(&mut self, v: u32) {
        self.pad(4);
        self.buf.extend(v.to_le_bytes());
    }

    fn string(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.buf.extend(s.as_bytes());
        self.buf.push(0);
    }

    fn put(&mut self, v: &Value) {
        match v {
            Value::Byte(b) => self.buf.push(*b),
            Value::Bool(b) => self.u32(*b as u32),
            Value::I32(i) => self.u32(*i as u32),
            Value::U32(u) => self.u32(*u),
            Value::I64(i) => {
                self.pad(8);
                self.buf.extend(i.to_le_bytes());
            }
            Value::U64(u) => {
                self.pad(8);
                self.buf.extend(u.to_le_bytes());
            }
            Value::F64(f) => {
                self.pad(8);
                self.buf.extend(f.to_le_bytes());
            }
            Value::Str(s) | Value::Path(s) => self.string(s),
            Value::Sig(s) => {
                self.buf.push(s.len() as u8);
                self.buf.extend(s.as_bytes());
                self.buf.push(0);
            }
            Value::Array(elem, items) => {
                self.u32(0);
                let len_at = self.buf.len() - 4;
                // Padding to the element's alignment comes before the data and
                // isn't counted in the length, even for an empty array.
                self.pad(alignment(elem.as_bytes()[0]));
                let start = self.buf.len();
                for it in items {
                    self.put(it);
                }
                let len = (self.buf.len() - start) as u32;
                self.buf[len_at..len_at + 4].copy_from_slice(&len.to_le_bytes());
            }
            Value::Bytes(b) => {
                self.u32(b.len() as u32);
                self.buf.extend(b);
            }
            Value::Struct(fields) => {
                self.pad(8);
                for f in fields {
                    self.put(f);
                }
            }
            Value::DictEntry(k, v) => {
                self.pad(8);
                self.put(k);
                self.put(v);
            }
            Value::Variant(inner) => {
                self.put(&Value::Sig(inner.signature()));
                self.put(inner);
            }
        }
    }
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
    depth: usize,
}

impl Reader<'_> {
    fn align(&mut self, n: usize) -> Option<()> {
        self.pos = self.pos.next_multiple_of(n);
        (self.pos <= self.buf.len()).then_some(())
    }

    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let b = self.buf.get(self.pos..self.pos.checked_add(n)?)?;
        self.pos += n;
        Some(b)
    }

    fn u32(&mut self) -> Option<u32> {
        self.align(4)?;
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        self.align(8)?;
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn string(&mut self) -> Option<String> {
        let len = self.u32()? as usize;
        let s = String::from_utf8(self.take(len)?.to_vec()).ok()?;
        self.take(1)?;
        Some(s)
    }

    fn sig(&mut self) -> Option<String> {
        let len = *self.take(1)?.first()? as usize;
        let s = String::from_utf8(self.take(len)?.to_vec()).ok()?;
        self.take(1)?;
        Some(s)
    }

    /// Reads one value of the complete type `sig`.
    fn read(&mut self, sig: &str) -> Option<Value> {
        self.depth += 1;
        // The spec allows 64 levels; refuse anything deeper than that.
        if self.depth > 64 {
            return None;
        }
        let b = sig.as_bytes();
        let v = match b[0] {
            b'y' => Value::Byte(*self.take(1)?.first()?),
            b'b' => Value::Bool(self.u32()? != 0),
            b'n' | b'q' => {
                self.align(2)?;
                let raw = u16::from_le_bytes(self.take(2)?.try_into().ok()?);
                Value::U32(raw as u32)
            }
            b'i' => Value::I32(self.u32()? as i32),
            b'u' | b'h' => Value::U32(self.u32()?),
            b'x' => Value::I64(self.u64()? as i64),
            b't' => Value::U64(self.u64()?),
            b'd' => Value::F64(f64::from_bits(self.u64()?)),
            b's' => Value::Str(self.string()?),
            b'o' => Value::Path(self.string()?),
            b'g' => Value::Sig(self.sig()?),
            b'v' => {
                let inner = self.sig()?;
                let (t, rest) = first_type(&inner)?;
                if !rest.is_empty() {
                    return None;
                }
                Value::variant(self.read(t)?)
            }
            b'a' => {
                let elem = &sig[1..];
                let len = self.u32()? as usize;
                self.align(alignment(elem.as_bytes()[0]))?;
                let end = self.pos.checked_add(len).filter(|&e| e <= self.buf.len())?;
                if elem == "y" {
                    self.depth -= 1;
                    return Some(Value::Bytes(self.take(len)?.to_vec()));
                }
                let mut items = Vec::new();
                while self.pos < end {
                    let at = self.pos;
                    items.push(self.read(elem)?);
                    // An element that takes no bytes (`a()`) would loop forever.
                    if self.pos == at {
                        return None;
                    }
                }
                Value::Array(elem.to_string(), items)
            }
            b'(' | b'{' => {
                self.align(8)?;
                let mut inner = &sig[1..sig.len() - 1];
                let mut fields = Vec::new();
                while !inner.is_empty() {
                    let (t, rest) = first_type(inner)?;
                    fields.push(self.read(t)?);
                    inner = rest;
                }
                if b[0] == b'{' {
                    let mut f = fields.into_iter();
                    let (k, v) = (f.next()?, f.next()?);
                    Value::DictEntry(Box::new(k), Box::new(v))
                } else {
                    Value::Struct(fields)
                }
            }
            _ => return None,
        };
        self.depth -= 1;
        Some(v)
    }
}

pub const METHOD_CALL: u8 = 1;
pub const METHOD_RETURN: u8 = 2;
pub const ERROR: u8 = 3;
pub const SIGNAL: u8 = 4;

#[derive(Debug, Default, Clone)]
pub struct Message {
    pub kind: u8,
    pub serial: u32,
    pub reply_serial: Option<u32>,
    pub path: Option<String>,
    pub interface: Option<String>,
    pub member: Option<String>,
    pub error_name: Option<String>,
    pub destination: Option<String>,
    pub sender: Option<String>,
    pub body: Vec<Value>,
}

impl Message {
    pub fn call(dest: &str, path: &str, iface: &str, member: &str, body: Vec<Value>) -> Message {
        Message {
            kind: METHOD_CALL,
            destination: Some(dest.into()),
            path: Some(path.into()),
            interface: Some(iface.into()),
            member: Some(member.into()),
            body,
            ..Message::default()
        }
    }

    pub fn signal(path: &str, iface: &str, member: &str, body: Vec<Value>) -> Message {
        Message {
            kind: SIGNAL,
            path: Some(path.into()),
            interface: Some(iface.into()),
            member: Some(member.into()),
            body,
            ..Message::default()
        }
    }

    pub fn reply_to(call: &Message, body: Vec<Value>) -> Message {
        Message {
            kind: METHOD_RETURN,
            reply_serial: Some(call.serial),
            destination: call.sender.clone(),
            body,
            ..Message::default()
        }
    }

    pub fn error_for(call: &Message, name: &str, text: &str) -> Message {
        Message {
            kind: ERROR,
            reply_serial: Some(call.serial),
            destination: call.sender.clone(),
            error_name: Some(name.into()),
            body: vec![Value::str(text)],
            ..Message::default()
        }
    }

    /// `true` for a call to `iface.member`.
    pub fn is(&self, iface: &str, member: &str) -> bool {
        self.interface.as_deref() == Some(iface) && self.member.as_deref() == Some(member)
    }

    fn encode(&self, serial: u32) -> Vec<u8> {
        let mut body = Writer { buf: Vec::new() };
        for v in &self.body {
            body.put(v);
        }
        let sig: String = self.body.iter().map(Value::signature).collect();

        let mut fields = Vec::new();
        let mut field = |code: u8, v: Value| fields.push(Value::Struct(vec![Value::Byte(code), Value::variant(v)]));
        if let Some(p) = &self.path {
            field(1, Value::Path(p.clone()));
        }
        if let Some(i) = &self.interface {
            field(2, Value::str(i.clone()));
        }
        if let Some(m) = &self.member {
            field(3, Value::str(m.clone()));
        }
        if let Some(e) = &self.error_name {
            field(4, Value::str(e.clone()));
        }
        if let Some(r) = self.reply_serial {
            field(5, Value::U32(r));
        }
        if let Some(d) = &self.destination {
            field(6, Value::str(d.clone()));
        }
        if !sig.is_empty() {
            field(8, Value::Sig(sig));
        }

        let mut w = Writer { buf: vec![b'l', self.kind, 0, 1] };
        w.u32(body.buf.len() as u32);
        w.u32(serial);
        w.put(&Value::Array("(yv)".into(), fields));
        w.pad(8);
        w.buf.extend(body.buf);
        w.buf
    }

    /// Parses one message from the start of `buf`. `Ok(None)` if more bytes
    /// are needed; otherwise the message (if it could be read) and its length.
    fn decode(buf: &[u8]) -> io::Result<Option<(Option<Message>, usize)>> {
        if buf.len() < 16 {
            return Ok(None);
        }
        let word = |i: usize| u32::from_le_bytes(buf[i..i + 4].try_into().unwrap()) as usize;
        let (body_len, fields_len) = (word(4), word(12));
        let total = (16 + fields_len).next_multiple_of(8) + body_len;
        if total > 128 * 1024 * 1024 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "message too long"));
        }
        if buf.len() < total {
            return Ok(None);
        }
        if buf[0] != b'l' {
            // Big-endian sender: skip it rather than misread it.
            return Ok(Some((None, total)));
        }
        let msg = (|| {
            let mut r = Reader { buf: &buf[..total], pos: 12, depth: 0 };
            let Value::Array(_, fields) = r.read("a(yv)")? else { return None };
            let mut m = Message { kind: buf[1], serial: word(8) as u32, ..Message::default() };
            let mut sig = String::new();
            for f in fields {
                let Value::Struct(f) = f else { continue };
                let (Some(Value::Byte(code)), Some(Value::Variant(v))) = (f.first(), f.get(1)) else { continue };
                let s = v.as_str().map(String::from);
                match code {
                    1 => m.path = s,
                    2 => m.interface = s,
                    3 => m.member = s,
                    4 => m.error_name = s,
                    5 => m.reply_serial = if let Value::U32(u) = **v { Some(u) } else { None },
                    6 => m.destination = s,
                    7 => m.sender = s,
                    8 => sig = s.unwrap_or_default(),
                    _ => {}
                }
            }
            r.align(8)?;
            let mut rest = sig.as_str();
            while !rest.is_empty() {
                let (t, more) = first_type(rest)?;
                m.body.push(r.read(t)?);
                rest = more;
            }
            Some(m)
        })();
        Ok(Some((msg, total)))
    }
}

pub struct Bus {
    sock: UnixStream,
    serial: u32,
    inbox: Vec<u8>,
    pub unique_name: String,
}

impl Bus {
    /// Connects to the session bus, signs in and says hello.
    pub fn session() -> io::Result<Bus> {
        let sock = connect()?;
        sock.set_read_timeout(Some(Duration::from_secs(5)))?;
        // Sign in with the user id the kernel already vouches for.
        // SAFETY: getuid has no preconditions.
        let uid = unsafe { libc::getuid() }.to_string();
        let hex: String = uid.bytes().map(|b| format!("{b:02x}")).collect();
        (&sock).write_all(format!("\0AUTH EXTERNAL {hex}\r\n").as_bytes())?;
        let mut line = String::new();
        BufReader::new(&sock).take(512).read_line(&mut line)?;
        if !line.starts_with("OK ") {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("bus said {}", line.trim())));
        }
        (&sock).write_all(b"BEGIN\r\n")?;
        let mut bus = Bus { sock, serial: 0, inbox: Vec::new(), unique_name: String::new() };
        let hello =
            Message::call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "Hello", vec![]);
        let reply = bus.call(hello)?;
        bus.unique_name = reply.body.first().and_then(Value::as_str).unwrap_or_default().to_string();
        bus.sock.set_read_timeout(None)?;
        Ok(bus)
    }

    pub fn fd(&self) -> RawFd {
        self.sock.as_raw_fd()
    }

    pub fn send(&mut self, m: &Message) -> io::Result<u32> {
        self.serial = self.serial.wrapping_add(1).max(1);
        self.sock.write_all(&m.encode(self.serial))?;
        Ok(self.serial)
    }

    /// Sends a call and waits (up to 5 s) for its answer. Other messages that
    /// arrive meanwhile stay queued for `receive`.
    pub fn call(&mut self, m: Message) -> io::Result<Message> {
        let serial = self.send(&m)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let old = self.sock.read_timeout()?;
        let result = (|| loop {
            if let Some(i) = self.find_reply(serial)? {
                let r = self.take_at(i)?;
                return match r.kind {
                    ERROR => Err(io::Error::other(format!(
                        "{}: {}",
                        r.error_name.unwrap_or_default(),
                        r.body.first().and_then(Value::as_str).unwrap_or_default()
                    ))),
                    _ => Ok(r),
                };
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "no answer within 5 seconds"));
            }
            self.sock.set_read_timeout(Some(left))?;
            match self.fill() {
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
                other => other?,
            }
        })();
        self.sock.set_read_timeout(old)?;
        result
    }

    /// Offset of a queued reply to `serial`, if one has arrived.
    fn find_reply(&self, serial: u32) -> io::Result<Option<usize>> {
        let mut at = 0;
        while let Some((m, len)) = Message::decode(&self.inbox[at..])? {
            if let Some(m) = m
                && m.reply_serial == Some(serial)
                && (m.kind == METHOD_RETURN || m.kind == ERROR)
            {
                return Ok(Some(at));
            }
            at += len;
        }
        Ok(None)
    }

    fn take_at(&mut self, at: usize) -> io::Result<Message> {
        let (m, len) = Message::decode(&self.inbox[at..])?.ok_or(io::ErrorKind::InvalidData)?;
        self.inbox.drain(at..at + len);
        m.ok_or_else(|| io::ErrorKind::InvalidData.into())
    }

    /// Reads whatever has arrived (call when the socket is readable) and
    /// returns every complete message.
    /// True if whole messages are already queued, read while waiting for a
    /// reply. `poll` can't see those, so the caller handles them first.
    pub fn pending(&self) -> bool {
        matches!(Message::decode(&self.inbox), Ok(Some(_)))
    }

    /// The messages queued, or else the ones the socket has ready.
    pub fn receive(&mut self) -> io::Result<Vec<Message>> {
        if !self.pending() {
            self.fill()?;
        }
        let mut out = Vec::new();
        while let Some((m, len)) = Message::decode(&self.inbox)? {
            self.inbox.drain(..len);
            out.extend(m);
        }
        Ok(out)
    }

    fn fill(&mut self) -> io::Result<()> {
        let mut chunk = [0u8; 8192];
        let n = self.sock.read(&mut chunk)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.inbox.extend_from_slice(&chunk[..n]);
        Ok(())
    }
}

/// The session bus address: `DBUS_SESSION_BUS_ADDRESS`, else the usual
/// socket in the runtime folder.
fn connect() -> io::Result<UnixStream> {
    let addr = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok().unwrap_or_else(|| {
        let run = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
        format!("unix:path={run}/bus")
    });
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    for a in addr.split(';') {
        let Some(params) = a.strip_prefix("unix:") else { continue };
        for p in params.split(',') {
            let r = if let Some(path) = p.strip_prefix("path=") {
                UnixStream::connect(unescape(path))
            } else if let Some(name) = p.strip_prefix("abstract=") {
                use std::os::linux::net::SocketAddrExt;
                std::os::unix::net::SocketAddr::from_abstract_name(unescape(name).as_bytes())
                    .and_then(|s| UnixStream::connect_addr(&s))
            } else {
                continue;
            };
            match r {
                Ok(s) => return Ok(s),
                Err(e) => last = e,
            }
        }
    }
    Err(last)
}

/// Address values escape bytes as `%xx`.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Message {
        let pixmap = Value::Struct(vec![Value::I32(2), Value::I32(1), Value::Bytes(vec![9; 8])]);
        Message {
            kind: METHOD_RETURN,
            serial: 0,
            reply_serial: Some(7),
            destination: Some(":1.42".into()),
            body: vec![
                Value::U32(3),
                Value::Struct(vec![
                    Value::I32(0),
                    Value::dict(vec![("label", Value::str("Ünïcode")), ("enabled", Value::Bool(false))]),
                    Value::Array("v".into(), vec![Value::variant(Value::Struct(vec![Value::I32(1)]))]),
                ]),
                Value::Array("(iiay)".into(), vec![pixmap]),
                Value::Array("s".into(), vec![]),
                Value::Array("x".into(), vec![]),
                Value::I64(-5),
            ],
            ..Message::default()
        }
    }

    #[test]
    fn messages_round_trip() {
        let m = sample();
        let bytes = m.encode(99);
        let (back, len) = Message::decode(&bytes).unwrap().unwrap();
        let back = back.unwrap();
        assert_eq!(len, bytes.len());
        assert_eq!(back.serial, 99);
        assert_eq!(back.reply_serial, Some(7));
        assert_eq!(back.destination.as_deref(), Some(":1.42"));
        assert_eq!(back.body, m.body);
        // Partial input asks for more instead of failing.
        assert!(Message::decode(&bytes[..bytes.len() - 1]).unwrap().is_none());
    }

    /// Hello worked out by hand from the spec: four header fields padded to
    /// 8 bytes each except the last (32 + 32 + 16 + 29), no body.
    #[test]
    fn hello_layout_follows_the_spec() {
        let m = Message::call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "Hello", vec![]);
        let b = m.encode(1);
        assert_eq!(&b[..16], &[b'l', 1, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 109, 0, 0, 0]);
        assert_eq!(b.len(), 128);
    }

    #[test]
    fn signatures_split() {
        assert_eq!(first_type("a{sv}i"), Some(("a{sv}", "i")));
        assert_eq!(first_type("(ia{sv}av)"), Some(("(ia{sv}av)", "")));
        assert_eq!(first_type("aai"), Some(("aai", "")));
        assert_eq!(first_type("(i"), None);
    }

    #[test]
    fn garbage_is_refused_not_panicked_on() {
        let good = sample().encode(1);
        let mut seed = 0x2545_f491_u32;
        for _ in 0..20_000 {
            let mut b = good.clone();
            for _ in 0..4 {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let i = seed as usize % b.len();
                b[i] = (seed >> 8) as u8;
            }
            let _ = Message::decode(&b);
        }
        // An array of empty structs claiming 8 bytes must not loop forever.
        let buf = [8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(Reader { buf: &buf, pos: 0, depth: 0 }.read("a()"), None);
    }

    #[test]
    fn addresses_unescape() {
        assert_eq!(unescape("/run/user/1000/bus"), "/run/user/1000/bus");
        assert_eq!(unescape("/tmp/a%2cb"), "/tmp/a,b");
    }
}
