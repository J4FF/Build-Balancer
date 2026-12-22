// dbus -- a connection to the session bus, enough to talk with the desktop (Mutter, KWin)
//
//   Bus::session() -> Bus           $DBUS_SESSION_BUS_ADDRESS (the first of its unix:path= /
//                                   unix:abstract= sockets that answers; else
//                                   /run/user/<uid>/bus), SASL EXTERNAL, descriptor passing
//                                   asked for, Hello
//   Bus::call(dest, path, iface, member, args, fds) -> Msg   a method call and its answer (an
//                                   error answer is Err "name: text"); signals that come
//                                   meanwhile are kept for signal()
//   Bus::signal(ms) -> Option<Msg>  the next signal (after add_match)
//   Bus::prop(dest, path, iface, name), has_owner(name), owner(name), add_match(rule)
//   V                               a value: y b i u x t d s o g h, arrays, structs, dict entries,
//                                   variants; dict(&[(key, V)]) builds an a{sv}, V::get reads one
//
// Messages are little-endian (as the bus sends them on every machine this runs on); an answer
// in the other order is refused.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::unix::{self, Fd};

/// a D-Bus value
#[derive(Clone, Debug, PartialEq)]
pub enum V {
    Y(u8),
    B(bool),
    I(i32),
    U(u32),
    X(i64),
    T(u64),
    D(f64),
    S(String),
    O(String),
    G(String),
    /// a descriptor: its index among the message's descriptors
    H(u32),
    /// the elements' signature, the elements
    A(String, Vec<V>),
    R(Vec<V>),
    E(Box<V>, Box<V>),
    Var(Box<V>),
}

impl V {
    pub fn sig(&self) -> String {
        match self {
            V::Y(_) => "y".into(),
            V::B(_) => "b".into(),
            V::I(_) => "i".into(),
            V::U(_) => "u".into(),
            V::X(_) => "x".into(),
            V::T(_) => "t".into(),
            V::D(_) => "d".into(),
            V::S(_) => "s".into(),
            V::O(_) => "o".into(),
            V::G(_) => "g".into(),
            V::H(_) => "h".into(),
            V::A(e, _) => format!("a{}", e),
            V::R(items) => format!("({})", items.iter().map(|i| i.sig()).collect::<String>()),
            V::E(k, v) => format!("{{{}{}}}", k.sig(), v.sig()),
            V::Var(_) => "v".into(),
        }
    }

    fn inner(&self) -> &V {
        match self {
            V::Var(v) => v.inner(),
            v => v,
        }
    }

    pub fn str(&self) -> Option<&str> {
        match self.inner() {
            V::S(s) | V::O(s) | V::G(s) => Some(s),
            _ => None,
        }
    }

    pub fn u32(&self) -> Option<u32> {
        match *self.inner() {
            V::Y(v) => Some(v as u32),
            V::U(v) | V::H(v) => Some(v),
            V::I(v) => u32::try_from(v).ok(),
            V::T(v) => u32::try_from(v).ok(),
            V::X(v) => u32::try_from(v).ok(),
            _ => None,
        }
    }

    pub fn f64(&self) -> Option<f64> {
        match *self.inner() {
            V::D(v) => Some(v),
            _ => self.u32().map(|v| v as f64),
        }
    }

    /// what the key `key` names in an a{sv} (the variant unwrapped)
    pub fn get(&self, key: &str) -> Option<&V> {
        let V::A(_, items) = self.inner() else { return None };
        items.iter().find_map(|e| match e {
            V::E(k, v) if k.str() == Some(key) => Some(v.inner()),
            _ => None,
        })
    }
}

/// an a{sv} of these entries
pub fn dict(entries: &[(&str, V)]) -> V {
    V::A(String::from("{sv}"), entries.iter().map(|(k, v)| V::E(Box::new(V::S(String::from(*k))), Box::new(V::Var(Box::new(v.clone()))))).collect())
}

fn align_of(c: u8) -> usize {
    match c {
        b'n' | b'q' => 2,
        b'b' | b'i' | b'u' | b'h' | b's' | b'o' | b'a' => 4,
        b'x' | b't' | b'd' | b'(' | b'{' => 8,
        _ => 1,
    }
}

struct W(Vec<u8>);

impl W {
    fn pad(&mut self, n: usize) {
        while self.0.len() % n != 0 {
            self.0.push(0);
        }
    }

    fn u32(&mut self, v: u32) {
        self.pad(4);
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn put(&mut self, v: &V) {
        match v {
            V::Y(x) => self.0.push(*x),
            V::B(x) => self.u32(*x as u32),
            V::I(x) => self.u32(*x as u32),
            V::U(x) | V::H(x) => self.u32(*x),
            V::X(x) => {
                self.pad(8);
                self.0.extend_from_slice(&x.to_le_bytes());
            }
            V::T(x) => {
                self.pad(8);
                self.0.extend_from_slice(&x.to_le_bytes());
            }
            V::D(x) => {
                self.pad(8);
                self.0.extend_from_slice(&x.to_bits().to_le_bytes());
            }
            V::S(s) | V::O(s) => {
                self.u32(s.len() as u32);
                self.0.extend_from_slice(s.as_bytes());
                self.0.push(0);
            }
            V::G(s) => {
                self.0.push(s.len() as u8);
                self.0.extend_from_slice(s.as_bytes());
                self.0.push(0);
            }
            V::A(e, items) => {
                self.u32(0);
                let at = self.0.len() - 4;
                self.pad(align_of(e.as_bytes().first().copied().unwrap_or(b'y')));
                let start = self.0.len();
                for i in items {
                    self.put(i);
                }
                let len = (self.0.len() - start) as u32;
                self.0[at..at + 4].copy_from_slice(&len.to_le_bytes());
            }
            V::R(items) => {
                self.pad(8);
                for i in items {
                    self.put(i);
                }
            }
            V::E(k, v) => {
                self.pad(8);
                self.put(k);
                self.put(v);
            }
            V::Var(inner) => {
                self.put(&V::G(inner.sig()));
                self.put(inner);
            }
        }
    }
}

/// the end of the one complete type that starts at sig[i]
fn type_end(sig: &[u8], i: usize) -> Result<usize, String> {
    let bad = || String::from("a damaged signature");
    match sig.get(i).copied().ok_or_else(bad)? {
        b'a' => type_end(sig, i + 1),
        open @ (b'(' | b'{') => {
            let close = if open == b'(' { b')' } else { b'}' };
            let mut j = i + 1;
            while *sig.get(j).ok_or_else(bad)? != close {
                j = type_end(sig, j)?;
            }
            Ok(j + 1)
        }
        _ => Ok(i + 1),
    }
}

struct R<'a> {
    b: &'a [u8],
    at: usize,
    depth: u32,
}

impl R<'_> {
    fn align(&mut self, n: usize) -> Result<(), String> {
        self.at = (self.at + n - 1) & !(n - 1);
        if self.at > self.b.len() { Err(String::from("a message too short")) } else { Ok(()) }
    }

    fn take(&mut self, n: usize) -> Result<&[u8], String> {
        let s = self.b.get(self.at..self.at + n).ok_or("a message too short")?;
        self.at += n;
        Ok(s)
    }

    fn u32(&mut self) -> Result<u32, String> {
        self.align(4)?;
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap_or([0; 4])))
    }

    fn u64(&mut self) -> Result<u64, String> {
        self.align(8)?;
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap_or([0; 8])))
    }

    fn text(&mut self, n: usize) -> Result<String, String> {
        let s = String::from_utf8(self.take(n)?.to_vec()).map_err(|_| "a string that is no UTF-8")?;
        self.take(1)?;
        Ok(s)
    }

    /// the value of the complete type at sig[i..]
    fn get(&mut self, sig: &[u8], i: usize) -> Result<V, String> {
        self.depth += 1;
        if self.depth > 64 {
            return Err(String::from("a message nested too deep"));
        }
        let c = *sig.get(i).ok_or("a damaged signature")?;
        let v = match c {
            b'y' => V::Y(self.take(1)?[0]),
            b'b' => V::B(self.u32()? != 0),
            b'n' => {
                self.align(2)?;
                V::I(i16::from_le_bytes(self.take(2)?.try_into().unwrap_or([0; 2])) as i32)
            }
            b'q' => {
                self.align(2)?;
                V::U(u16::from_le_bytes(self.take(2)?.try_into().unwrap_or([0; 2])) as u32)
            }
            b'i' => V::I(self.u32()? as i32),
            b'u' => V::U(self.u32()?),
            b'h' => V::H(self.u32()?),
            b'x' => V::X(self.u64()? as i64),
            b't' => V::T(self.u64()?),
            b'd' => V::D(f64::from_bits(self.u64()?)),
            b's' | b'o' => {
                let n = self.u32()? as usize;
                let s = self.text(n)?;
                if c == b's' { V::S(s) } else { V::O(s) }
            }
            b'g' => {
                let n = self.take(1)?[0] as usize;
                V::G(self.text(n)?)
            }
            b'v' => {
                let n = self.take(1)?[0] as usize;
                let s = self.text(n)?;
                let inner = s.as_bytes();
                if type_end(inner, 0)? != inner.len() {
                    return Err(String::from("a variant of more than one type"));
                }
                V::Var(Box::new(self.get(inner, 0)?))
            }
            b'a' => {
                let n = self.u32()? as usize;
                let elem = &sig[i + 1..type_end(sig, i + 1)?];
                self.align(align_of(elem[0]))?;
                let end = self.at.checked_add(n).filter(|&e| e <= self.b.len()).ok_or("an array longer than its message")?;
                let mut items = Vec::new();
                while self.at < end {
                    items.push(self.get(elem, 0)?);
                }
                V::A(String::from_utf8_lossy(elem).into_owned(), items)
            }
            b'(' => {
                self.align(8)?;
                let mut items = Vec::new();
                let mut j = i + 1;
                while sig.get(j) != Some(&b')') {
                    items.push(self.get(sig, j)?);
                    j = type_end(sig, j)?;
                }
                V::R(items)
            }
            b'{' => {
                self.align(8)?;
                let k = self.get(sig, i + 1)?;
                let v = self.get(sig, type_end(sig, i + 1)?)?;
                V::E(Box::new(k), Box::new(v))
            }
            _ => return Err(format!("an unknown type in a message: {}", c as char)),
        };
        self.depth -= 1;
        Ok(v)
    }

    /// every complete type of `sig`, one after the other
    fn all(&mut self, sig: &[u8]) -> Result<Vec<V>, String> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < sig.len() {
            out.push(self.get(sig, i)?);
            i = type_end(sig, i)?;
        }
        Ok(out)
    }
}

pub const CALL: u8 = 1;
pub const RETURN: u8 = 2;
pub const ERROR: u8 = 3;
pub const SIGNAL: u8 = 4;

/// a message that came
#[derive(Debug, Default)]
pub struct Msg {
    pub kind: u8,
    pub serial: u32,
    pub reply_to: u32,
    pub path: String,
    pub iface: String,
    pub member: String,
    pub error: String,
    pub sender: String,
    pub body: Vec<V>,
    pub fds: Vec<Fd>,
}

/// how long a call may take
const CALL_MS: u64 = 10_000;
/// the most a message may be
const MSG_MAX: usize = 64 << 20;

/// a connection to the session bus
pub struct Bus {
    fd: Fd,
    serial: u32,
    inbuf: Vec<u8>,
    infds: Vec<Fd>,
    signals: Vec<Msg>,
    fds_ok: bool,
    pub unique: String,
    /// who sent the error the last call() got (its unique name; the bus itself for one of the
    /// way there, such as NoReply)
    error_from: String,
}

/// the bus's sockets an address names, in its order ("unix:path=/run/user/1000/bus,guid=..;...")
fn sockets_of(address: &str) -> Vec<String> {
    let mut out = Vec::new();
    for entry in address.split(';') {
        let Some(rest) = entry.strip_prefix("unix:") else { continue };
        for kv in rest.split(',') {
            let unescape = |v: &str| -> String {
                let b = v.as_bytes();
                let mut out = Vec::new();
                let mut i = 0;
                while i < b.len() {
                    if b[i] == b'%' && i + 2 < b.len() {
                        if let Ok(x) = u8::from_str_radix(core::str::from_utf8(&b[i + 1..i + 3]).unwrap_or(""), 16) {
                            out.push(x);
                            i += 3;
                            continue;
                        }
                    }
                    out.push(b[i]);
                    i += 1;
                }
                String::from_utf8_lossy(&out).into_owned()
            };
            if let Some(p) = kv.strip_prefix("path=") {
                out.push(unescape(p));
                break;
            }
            if let Some(p) = kv.strip_prefix("abstract=") {
                out.push(format!("@{}", unescape(p)));
                break;
            }
        }
    }
    out
}

impl Bus {
    /// its socket, to wait on beside others (drain() reads what came)
    pub fn fd(&self) -> i32 {
        self.fd.raw()
    }

    /// the session bus of whoever is logged in on this display: the first of the sockets its
    /// address names that answers (none named: the one in the runtime folder)
    pub fn session() -> Result<Bus, String> {
        let mut paths = plat::env("DBUS_SESSION_BUS_ADDRESS").map(|a| sockets_of(&a)).unwrap_or_default();
        if paths.is_empty() {
            paths.push(plat::env("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map(|d| format!("{}/bus", d)).unwrap_or_else(|| format!("/run/user/{}/bus", unix::uid())));
        }
        let mut last = String::new();
        let mut fd = None;
        for p in &paths {
            match unix::connect(p) {
                Ok(f) => {
                    fd = Some(f);
                    break;
                }
                Err(e) => last = e,
            }
        }
        let fd = fd.ok_or_else(|| format!("the session bus is not there: {}", last))?;
        let mut bus = Bus { fd, serial: 0, inbuf: Vec::new(), infds: Vec::new(), signals: Vec::new(), fds_ok: false, unique: String::new(), error_from: String::new() };
        bus.auth()?;
        let hello = bus.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "Hello", &[], &[])?;
        bus.unique = hello.body.first().and_then(|v| v.str()).unwrap_or("").into();
        Ok(bus)
    }

    fn line(&mut self) -> Result<String, String> {
        let end = bb_core::util::tick_ms() + CALL_MS;
        loop {
            if let Some(n) = self.inbuf.windows(2).position(|w| w == b"\r\n") {
                let l = String::from_utf8_lossy(&self.inbuf[..n]).into_owned();
                self.inbuf.drain(..n + 2);
                return Ok(l);
            }
            self.fill(end)?;
        }
    }

    fn auth(&mut self) -> Result<(), String> {
        let uid: String = format!("{}", unix::uid()).bytes().map(|b| format!("{:02x}", b)).collect();
        unix::send(&self.fd, format!("\0AUTH EXTERNAL {}\r\n", uid).as_bytes(), &[])?;
        let ok = self.line()?;
        if !ok.starts_with("OK ") {
            return Err(format!("the session bus refused this program: {}", ok));
        }
        unix::send(&self.fd, b"NEGOTIATE_UNIX_FD\r\n", &[])?;
        self.fds_ok = self.line()?.starts_with("AGREE_UNIX_FD");
        unix::send(&self.fd, b"BEGIN\r\n", &[])
    }

    /// more of what the bus sends, waiting until `end` (tick_ms) at most
    fn fill(&mut self, end: u64) -> Result<(), String> {
        let left = end.saturating_sub(bb_core::util::tick_ms());
        if left == 0 || unix::ready(&[self.fd.raw()], left.min(i32::MAX as u64) as i32)? == 0 {
            return Err(String::from("the session bus did not answer in time"));
        }
        let mut buf = alloc::vec![0u8; 64 << 10];
        match unix::recv(&self.fd, &mut buf, &mut self.infds, false)? {
            Some(0) => Err(String::from("the session bus closed the connection")),
            Some(n) => {
                self.inbuf.extend_from_slice(&buf[..n]);
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// a whole message from what came, if there is one
    fn parse(&mut self) -> Result<Option<Msg>, String> {
        if self.inbuf.len() < 16 {
            return Ok(None);
        }
        if self.inbuf[0] != b'l' {
            return Err(String::from("the session bus answers in big-endian order, which this program does not read"));
        }
        let le = |at: usize| u32::from_le_bytes(self.inbuf[at..at + 4].try_into().unwrap_or([0; 4])) as usize;
        let (body_len, fields_len) = (le(4), le(12));
        let head = (16 + fields_len + 7) & !7;
        let total = head.checked_add(body_len).filter(|&t| t <= MSG_MAX).ok_or("a message too large")?;
        if self.inbuf.len() < total {
            return Ok(None);
        }
        let bytes: Vec<u8> = self.inbuf.drain(..total).collect();
        let mut m = Msg { kind: bytes[1], serial: u32::from_le_bytes(bytes[8..12].try_into().unwrap_or([0; 4])), ..Msg::default() };
        let mut r = R { b: &bytes[..head], at: 12, depth: 0 };
        let fields = r.get(b"a(yv)", 0)?;
        let (mut sig, mut nfds) = (String::new(), 0usize);
        if let V::A(_, items) = fields {
            for f in items {
                let V::R(kv) = f else { continue };
                let (Some(code), Some(v)) = (kv.first().and_then(|c| c.u32()), kv.get(1)) else { continue };
                let s = v.str().unwrap_or("").into();
                match code {
                    1 => m.path = s,
                    2 => m.iface = s,
                    3 => m.member = s,
                    4 => m.error = s,
                    5 => m.reply_to = v.u32().unwrap_or(0),
                    7 => m.sender = s,
                    8 => sig = s,
                    9 => nfds = v.u32().unwrap_or(0) as usize,
                    _ => {}
                }
            }
        }
        let mut r = R { b: &bytes, at: head, depth: 0 };
        m.body = r.all(sig.as_bytes())?;
        let n = nfds.min(self.infds.len());
        m.fds = self.infds.drain(..n).collect();
        Ok(Some(m))
    }

    fn next(&mut self, end: u64) -> Result<Msg, String> {
        loop {
            if let Some(m) = self.parse()? {
                return Ok(m);
            }
            self.fill(end)?;
        }
    }

    fn send(&mut self, kind: u8, fields: Vec<(u8, V)>, args: &[V], fds: &[i32]) -> Result<u32, String> {
        if !fds.is_empty() && !self.fds_ok {
            return Err(String::from("the session bus passes no descriptors"));
        }
        self.serial = self.serial.wrapping_add(1).max(1);
        let mut body = W(Vec::new());
        for a in args {
            body.put(a);
        }
        let mut fields = fields;
        let sig: String = args.iter().map(|a| a.sig()).collect();
        if !sig.is_empty() {
            fields.push((8, V::G(sig)));
        }
        if !fds.is_empty() {
            fields.push((9, V::U(fds.len() as u32)));
        }
        let mut w = W(alloc::vec![b'l', kind, 0, 1]);
        w.u32(body.0.len() as u32);
        w.u32(self.serial);
        w.put(&V::A(String::from("(yv)"), fields.into_iter().map(|(c, v)| V::R(alloc::vec![V::Y(c), V::Var(Box::new(v))])).collect()));
        w.pad(8);
        w.0.extend_from_slice(&body.0);
        unix::send(&self.fd, &w.0, fds)?;
        Ok(self.serial)
    }

    /// Call `member` of `iface` at `path` of `dest` -> the answer (an error answer is Err).
    pub fn call(&mut self, dest: &str, path: &str, iface: &str, member: &str, args: &[V], fds: &[i32]) -> Result<Msg, String> {
        let fields = alloc::vec![(1, V::O(path.into())), (2, V::S(iface.into())), (3, V::S(member.into())), (6, V::S(dest.into()))];
        self.error_from.clear();
        let serial = self.send(CALL, fields, args, fds)?;
        let end = bb_core::util::tick_ms() + CALL_MS;
        loop {
            let m = self.next(end)?;
            match m.kind {
                RETURN if m.reply_to == serial => return Ok(m),
                ERROR if m.reply_to == serial => {
                    self.error_from = m.sender.clone();
                    let text = m.body.first().and_then(|v| v.str()).unwrap_or("");
                    return Err(format!("{}{}{}", m.error, if text.is_empty() { "" } else { ": " }, text));
                }
                SIGNAL => {
                    // (kept for signal(); a few hundred at most)
                    if self.signals.len() < 256 {
                        self.signals.push(m);
                    }
                }
                _ => {}
            }
        }
    }

    /// the next signal that matched an add_match, waiting `ms` at most
    pub fn signal(&mut self, ms: u64) -> Result<Option<Msg>, String> {
        if !self.signals.is_empty() {
            return Ok(Some(self.signals.remove(0)));
        }
        let end = bb_core::util::tick_ms() + ms;
        loop {
            let m = match self.parse()? {
                Some(m) => m,
                None => {
                    if bb_core::util::tick_ms() >= end {
                        return Ok(None);
                    }
                    match self.fill(end) {
                        Ok(()) => continue,
                        Err(e) if e.contains("in time") => return Ok(None),
                        Err(e) => return Err(e),
                    }
                }
            };
            if m.kind == SIGNAL {
                return Ok(Some(m));
            }
        }
    }

    /// The signals that came meanwhile (a few hundred at most), read without waiting.
    pub fn drain(&mut self) -> Result<Vec<Msg>, String> {
        let mut out = core::mem::take(&mut self.signals);
        // (signals read before the connection failed are said first: the failure again at the
        // next read)
        let r = self.drain_into(&mut out);
        if out.is_empty() { r.map(|_| out) } else { Ok(out) }
    }

    fn drain_into(&mut self, out: &mut Vec<Msg>) -> Result<(), String> {
        loop {
            // (what was read already first: a signal may have come with the last answer)
            while let Some(m) = self.parse()? {
                if m.kind == SIGNAL && out.len() < 256 {
                    out.push(m);
                }
            }
            if unix::ready(&[self.fd.raw()], 0)? == 0 {
                break;
            }
            let mut buf = alloc::vec![0u8; 64 << 10];
            match unix::recv(&self.fd, &mut buf, &mut self.infds, false)? {
                Some(0) => return Err(String::from("the session bus closed the connection")),
                Some(n) => self.inbuf.extend_from_slice(&buf[..n]),
                None => break,
            }
        }
        Ok(())
    }

    pub fn add_match(&mut self, rule: &str) -> Result<(), String> {
        self.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "AddMatch", &[V::S(rule.into())], &[]).map(|_| ())
    }

    /// Whether an error of call() is the other end's answer -- an error name such as
    /// "org.freedesktop.DBus.Error.Failed" -- and not one of the way there (no answer in time, a
    /// connection that closed).
    pub fn answered(e: &str) -> bool {
        let name = e.split(": ").next().unwrap_or("");
        name.contains('.') && !name.contains(' ')
    }

    /// Whether the error `e` of the last call() is the answer of the program `sender` (its
    /// unique name) itself -- not one the bus sent for it (NoReply, ServiceUnknown ...).
    pub fn answered_by(&self, e: &str, sender: &str) -> bool {
        Self::answered(e) && !sender.is_empty() && self.error_from == sender
    }

    /// whether a program owns the bus name `name` (a question the bus did not answer: Err)
    pub fn has_owner(&mut self, name: &str) -> Result<bool, String> {
        let m = self.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner", &[V::S(name.into())], &[])?;
        Ok(m.body.first() == Some(&V::B(true)))
    }

    /// the connection that owns the bus name `name` (its unique name, ":1.42"): what its
    /// signals come from
    pub fn owner(&mut self, name: &str) -> Result<String, String> {
        let m = self.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "GetNameOwner", &[V::S(name.into())], &[])?;
        m.body.first().and_then(|v| v.str()).map(String::from).ok_or_else(|| format!("the session bus names no owner of {}", name))
    }

    /// the property `name` of `iface` at `path` of `dest`
    pub fn prop(&mut self, dest: &str, path: &str, iface: &str, name: &str) -> Result<V, String> {
        let m = self.call(dest, path, "org.freedesktop.DBus.Properties", "Get", &[V::S(iface.into()), V::S(name.into())], &[])?;
        m.body.into_iter().next().ok_or_else(|| format!("{} has no {}", iface, name))
    }
}
