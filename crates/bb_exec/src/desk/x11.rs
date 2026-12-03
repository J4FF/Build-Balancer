// x11 -- an X11 desktop (Cinnamon, MATE, Xfce, GNOME or KDE on Xorg ...): the screen and its
// mouse and keyboard over the X protocol itself, as any X program speaks it
//
//   X11::open()        $DISPLAY (":0", "unix:0" -- the local socket, abstract name first),
//                      the MIT-MAGIC-COOKIE-1 of $XAUTHORITY or ~/.Xauthority for it, the
//                      setup (root window, its size, the pixel format, the keycodes), XTEST
//   X11::grab()        GetImage of the root window (ZPixmap): every screen together
//   X11::input(acts)   XTestFakeInput: motion to a place of the root window, buttons 1-3, the
//                      wheel as buttons 4-7, keys by the keycode the keyboard map gives the
//                      keysym (Shift or AltGr held for its level); a character the layout has
//                      not is put on a spare keycode for a moment, as xdotool does it

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::keys;
use super::unix::{self, Fd};
use crate::screen::Grab;
use crate::sys::{Act, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER};

pub struct X11 {
    sock: Fd,
    seq: u16,
    inbuf: Vec<u8>,
    root: u32,
    width: u16,
    height: u16,
    /// bits per pixel of the root's depth, and whether pixels are written high byte first
    bpp: u8,
    msb: bool,
    min_kc: u8,
    max_kc: u8,
    xtest: u8,
    /// the keyboard map: keysyms per keycode, then the keysyms from min_kc on
    kpk: usize,
    map: Vec<u32>,
    held: u8,
}

/// the display number and screen of $DISPLAY (":0.0", "unix:1"); None for one over the network
fn display() -> Option<(u32, u32)> {
    let d = plat::env("DISPLAY").filter(|d| !d.is_empty())?;
    let (host, rest) = d.rsplit_once(':')?;
    if !(host.is_empty() || host == "unix" || host.starts_with('/')) {
        return None;
    }
    let (num, screen) = rest.split_once('.').unwrap_or((rest, "0"));
    Some((num.parse().ok()?, screen.parse().unwrap_or(0)))
}

/// the cookie for display `num` in the X authority file
fn cookie(num: u32) -> Option<Vec<u8>> {
    let path = plat::env("XAUTHORITY").filter(|p| !p.is_empty()).or_else(|| plat::home().map(|h| format!("{}/.Xauthority", h)))?;
    let bytes = plat::read_file(&path)?;
    let host = plat::net::hostname();
    let want = format!("{}", num);
    let mut at = 0usize;
    let mut fallback = None;
    let field = |at: &mut usize| -> Option<Vec<u8>> {
        let n = u16::from_be_bytes(bytes.get(*at..*at + 2)?.try_into().ok()?) as usize;
        let v = bytes.get(*at + 2..*at + 2 + n)?.to_vec();
        *at += 2 + n;
        Some(v)
    };
    while at + 2 <= bytes.len() {
        let family = u16::from_be_bytes(bytes[at..at + 2].try_into().ok()?);
        at += 2;
        let (addr, number, name, data) = (field(&mut at)?, field(&mut at)?, field(&mut at)?, field(&mut at)?);
        if name != b"MIT-MAGIC-COOKIE-1" || !(number.is_empty() || number == want.as_bytes()) {
            continue;
        }
        // FamilyLocal with this host's name, or FamilyWild
        if (family == 256 && addr == host.as_bytes()) || family == 65535 {
            return Some(data);
        }
        fallback.get_or_insert(data);
    }
    fallback
}

fn pad4(v: &mut Vec<u8>) {
    while v.len() % 4 != 0 {
        v.push(0);
    }
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2).map_or(0, |s| u16::from_le_bytes([s[0], s[1]]))
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// whether this is an X11 desktop this program can reach
pub fn here() -> bool {
    display().is_some()
}

impl X11 {
    pub fn open() -> Result<X11, String> {
        let (num, screen) = display().ok_or("DISPLAY names no display of this machine")?;
        let sock = unix::connect(&format!("@/tmp/.X11-unix/X{}", num)).or_else(|_| unix::connect(&format!("/tmp/.X11-unix/X{}", num))).map_err(|e| format!("the X display :{} is not there: {}", num, e))?;
        let auth = cookie(num);
        let (name, data): (&[u8], Vec<u8>) = match &auth {
            Some(c) => (b"MIT-MAGIC-COOKIE-1", c.clone()),
            None => (b"", Vec::new()),
        };
        let mut setup = alloc::vec![b'l', 0];
        setup.extend_from_slice(&11u16.to_le_bytes());
        setup.extend_from_slice(&0u16.to_le_bytes());
        setup.extend_from_slice(&(name.len() as u16).to_le_bytes());
        setup.extend_from_slice(&(data.len() as u16).to_le_bytes());
        setup.extend_from_slice(&[0, 0]);
        setup.extend_from_slice(name);
        pad4(&mut setup);
        setup.extend_from_slice(&data);
        pad4(&mut setup);
        unix::send(&sock, &setup, &[])?;
        let mut x = X11 { sock, seq: 0, inbuf: Vec::new(), root: 0, width: 0, height: 0, bpp: 32, msb: false, min_kc: 8, max_kc: 255, xtest: 0, kpk: 0, map: Vec::new(), held: 0 };
        let end = bb_core::util::tick_ms() + 5_000;
        x.fill_to(8, end)?;
        let extra = u16_at(&x.inbuf, 6) as usize * 4;
        x.fill_to(8 + extra, end)?;
        let r: Vec<u8> = x.inbuf.drain(..8 + extra).collect();
        if r[0] != 1 {
            let n = r[1] as usize;
            let why = String::from_utf8_lossy(r.get(8..8 + n).unwrap_or(&[])).into_owned();
            return Err(format!("the X display :{} refused this program{}{}", num, if why.is_empty() { "" } else { ": " }, why.trim()));
        }
        if r.len() < 40 {
            return Err(format!("the X display :{} answered in a way this program does not read", num));
        }
        let (vendor, screens, formats) = (u16_at(&r, 24) as usize, r[28] as usize, r[29] as usize);
        x.msb = r[30] == 1;
        (x.min_kc, x.max_kc) = (r[34], r[35]);
        let fmts = 40 + ((vendor + 3) & !3);
        let mut at = fmts + formats * 8;
        let mut depth = 24u8;
        for s in 0..screens {
            if s as u32 == screen {
                x.root = u32_at(&r, at);
                (x.width, x.height) = (u16_at(&r, at + 20), u16_at(&r, at + 22));
                depth = r.get(at + 38).copied().unwrap_or(24);
                break;
            }
            // (the depths of the screens before: each with its visuals)
            let n_depths = r.get(at + 39).copied().unwrap_or(0) as usize;
            at += 40;
            for _ in 0..n_depths {
                let visuals = u16_at(&r, at + 2) as usize;
                at += 8 + visuals * 24;
            }
        }
        if x.root == 0 || x.width == 0 {
            return Err(format!("the X display :{} has no screen {}", num, screen));
        }
        x.bpp = (0..formats).map(|i| fmts + i * 8).find(|&f| r.get(f) == Some(&depth)).and_then(|f| r.get(f + 1).copied()).unwrap_or(32);
        if x.bpp != 32 {
            return Err(format!("the X display :{} has {} bits a pixel, which this program does not read", num, x.bpp));
        }
        // XTEST
        let mut q = alloc::vec![98, 0];
        q.extend_from_slice(&((2 + 5u16.div_ceil(4)) as u16).to_le_bytes());
        q.extend_from_slice(&5u16.to_le_bytes());
        q.extend_from_slice(&[0, 0]);
        q.extend_from_slice(b"XTEST");
        pad4(&mut q);
        let rep = x.request(&q, true)?.unwrap_or_default();
        if rep.get(8) == Some(&1) {
            x.xtest = rep[9];
        }
        Ok(x)
    }

    /// more of what the server sends, until `n` bytes are there
    fn fill_to(&mut self, n: usize, end: u64) -> Result<(), String> {
        while self.inbuf.len() < n {
            let left = end.saturating_sub(bb_core::util::tick_ms());
            if left == 0 || unix::ready(&[self.sock.raw()], left as i32)? == 0 {
                return Err(String::from("the X display did not answer in time"));
            }
            let mut buf = alloc::vec![0u8; (n - self.inbuf.len()).clamp(4096, 1 << 22)];
            let mut fds = Vec::new();
            match unix::recv(&self.sock, &mut buf, &mut fds, false)? {
                Some(0) => return Err(String::from("the X display closed the connection")),
                Some(k) => self.inbuf.extend_from_slice(&buf[..k]),
                None => {}
            }
        }
        Ok(())
    }

    /// Send a request; with `reply`, wait for its answer (an error the server sent for it, or
    /// for one before it, is Err).
    fn request(&mut self, req: &[u8], reply: bool) -> Result<Option<Vec<u8>>, String> {
        unix::send(&self.sock, req, &[])?;
        self.seq = self.seq.wrapping_add(1);
        if !reply {
            return Ok(None);
        }
        let want = self.seq;
        let end = bb_core::util::tick_ms() + 10_000;
        loop {
            self.fill_to(32, end)?;
            match self.inbuf[0] {
                0 => {
                    let (code, seq) = (self.inbuf[1], u16_at(&self.inbuf, 2));
                    self.inbuf.drain(..32);
                    return Err(format!("the X display refused a request (error {}, request {} of {})", code, seq, want));
                }
                1 => {
                    let len = 32 + u32_at(&self.inbuf, 4) as usize * 4;
                    self.fill_to(len, end)?;
                    let r: Vec<u8> = self.inbuf.drain(..len).collect();
                    if u16_at(&r, 2) == want {
                        return Ok(Some(r));
                    }
                }
                // an event (MappingNotify after a change of the keyboard map): not ours
                _ => {
                    self.inbuf.drain(..32);
                }
            }
        }
    }

    /// GetInputFocus as a roundtrip: everything before it is done (or refused)
    fn sync(&mut self) -> Result<(), String> {
        self.request(&[43, 0, 1, 0], true).map(|_| ())
    }

    pub fn grab(&mut self) -> Result<Grab, String> {
        let (w, h) = (self.width, self.height);
        let mut q = alloc::vec![73, 2];
        q.extend_from_slice(&5u16.to_le_bytes());
        q.extend_from_slice(&self.root.to_le_bytes());
        q.extend_from_slice(&[0, 0, 0, 0]);
        q.extend_from_slice(&w.to_le_bytes());
        q.extend_from_slice(&h.to_le_bytes());
        q.extend_from_slice(&u32::MAX.to_le_bytes());
        let r = self.request(&q, true)?.ok_or("the X display sent no picture")?;
        let (w, h) = (w as usize, h as usize);
        let data = r.get(32..32 + w * h * 4).ok_or("the X display sent less of the picture than asked for")?;
        let px = if self.msb { data.chunks_exact(4).flat_map(|p| [p[3], p[2], p[1], 255]).collect() } else { data.to_vec() };
        Ok(Grab { width: w as u32, height: h as u32, px })
    }

    fn fake(&mut self, kind: u8, detail: u8, x: i16, y: i16) -> Result<(), String> {
        if self.xtest == 0 {
            return Err(String::from("the X display has no XTEST, which the mouse and keyboard from elsewhere need"));
        }
        let mut q = alloc::vec![0u8; 36];
        q[0] = self.xtest;
        q[1] = 2;
        q[2..4].copy_from_slice(&9u16.to_le_bytes());
        q[4] = kind;
        q[5] = detail;
        if kind == 6 {
            q[12..16].copy_from_slice(&self.root.to_le_bytes());
            q[24..26].copy_from_slice(&x.to_le_bytes());
            q[26..28].copy_from_slice(&y.to_le_bytes());
        }
        self.request(&q, false).map(|_| ())
    }

    fn to(&mut self, x: f64, y: f64) -> Result<(), String> {
        let (x, y) = ((x as i32).clamp(0, self.width as i32 - 1) as i16, (y as i32).clamp(0, self.height as i32 - 1) as i16);
        self.fake(6, 0, x, y)
    }

    fn load_map(&mut self) -> Result<(), String> {
        let count = (self.max_kc as usize + 1).saturating_sub(self.min_kc as usize).min(255) as u8;
        let mut q = alloc::vec![101, 0];
        q.extend_from_slice(&2u16.to_le_bytes());
        q.extend_from_slice(&[self.min_kc, count, 0, 0]);
        let r = self.request(&q, true)?.ok_or("the X display sent no keyboard map")?;
        self.kpk = r.get(1).copied().unwrap_or(0) as usize;
        self.map = r.get(32..).unwrap_or(&[]).chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        Ok(())
    }

    /// the keycode and the level (0, 1 Shift, 4 AltGr, 5 AltGr and Shift) that give `sym`
    fn find(&mut self, sym: u32) -> Result<Option<(u8, usize)>, String> {
        if self.map.is_empty() {
            self.load_map()?;
        }
        let kpk = self.kpk.max(1);
        let mut best: Option<(u8, usize)> = None;
        for (i, syms) in self.map.chunks(kpk).enumerate() {
            for (col, &s) in syms.iter().enumerate() {
                if s == sym && [0, 1, 4, 5].contains(&col) && best.is_none_or(|b| col < b.1) {
                    best = Some((self.min_kc + i as u8, col));
                }
            }
        }
        // a capital letter where the map lists only the small one (the core rule)
        if best.is_none() && (0x41..=0x5a).contains(&sym) {
            if let Some((kc, 0)) = self.find(sym + 0x20)? {
                return Ok(Some((kc, 1)));
            }
        }
        Ok(best)
    }

    fn keycode(&mut self, sym: u32) -> Result<u8, String> {
        self.find(sym)?.map(|k| k.0).ok_or_else(|| format!("the keyboard map of the X display has no key {:#x}", sym))
    }

    /// Press and let go of the key that types `sym`, with Shift / AltGr for its level; one the
    /// map has not goes on a spare keycode for that moment.
    fn tap(&mut self, sym: u32) -> Result<(), String> {
        if let Some((kc, level)) = self.find(sym)? {
            let mut mods = Vec::new();
            if level & 1 != 0 {
                mods.push(self.keycode(keys::SHIFT_L)?);
            }
            if level >= 4 {
                mods.push(self.keycode(keys::LEVEL3)?);
            }
            for &m in &mods {
                self.fake(2, m, 0, 0)?;
            }
            self.fake(2, kc, 0, 0)?;
            self.fake(3, kc, 0, 0)?;
            for &m in mods.iter().rev() {
                self.fake(3, m, 0, 0)?;
            }
            return Ok(());
        }
        let kpk = self.kpk.max(1);
        let spare = self.map.chunks(kpk).position(|s| s.iter().all(|&k| k == 0)).map(|i| self.min_kc + i as u8).ok_or("the keyboard map of the X display has no spare key for a character it lacks")?;
        let change = |x: &mut X11, s: u32| -> Result<(), String> {
            let mut q = alloc::vec![100, 1];
            q.extend_from_slice(&((2 + kpk) as u16).to_le_bytes());
            q.extend_from_slice(&[spare, kpk as u8, 0, 0]);
            for col in 0..kpk {
                q.extend_from_slice(&(if col < 2 { s } else { 0 }).to_le_bytes());
            }
            x.request(&q, false)?;
            x.sync()?;
            // (the programs read the new map first)
            plat::sleep_ms(30);
            Ok(())
        };
        change(self, sym)?;
        let r = self.fake(2, spare, 0, 0).and_then(|_| self.fake(3, spare, 0, 0)).and_then(|_| self.sync());
        plat::sleep_ms(30);
        change(self, 0)?;
        r
    }

    /// Let go of the buttons this pressed and did not let go of (the session ends).
    pub fn let_go(&mut self) {
        for n in 0..3usize {
            if self.held & (1 << n) != 0 {
                let _ = self.fake(5, [1, 3, 2][n], 0, 0);
            }
        }
        if self.held != 0 {
            let _ = self.sync();
        }
        self.held = 0;
    }

    pub fn input(&mut self, acts: &[Act]) -> Result<(), String> {
        for a in acts {
            match a {
                Act::Move { x, y } => self.to(*x, *y)?,
                Act::Button { x, y, button, down, .. } => {
                    self.to(*x, *y)?;
                    let bit = 1u8 << (*button).min(2);
                    if !*down && self.held & bit == 0 {
                        continue;
                    }
                    // X's buttons: 1 left, 2 middle, 3 right
                    let b = [1, 3, 2][(*button).min(2) as usize];
                    self.fake(if *down { 4 } else { 5 }, b, 0, 0)?;
                    if *down {
                        self.held |= bit;
                    } else {
                        self.held &= !bit;
                    }
                }
                Act::Wheel { x, y, dx, dy } => {
                    self.to(*x, *y)?;
                    // buttons 4 / 5: up / down, 6 / 7: left / right
                    for (n, pos, neg) in [(keys::notches(*dy), 4u8, 5u8), (keys::notches(*dx), 7, 6)] {
                        for _ in 0..n.unsigned_abs() {
                            let b = if n > 0 { pos } else { neg };
                            self.fake(4, b, 0, 0)?;
                            self.fake(5, b, 0, 0)?;
                        }
                    }
                }
                Act::Key { key, mods } => {
                    let sym = keys::keysym(key).ok_or_else(|| format!("no such key: {}", key))?;
                    let mut held = Vec::new();
                    for (m, s) in [(MOD_CTRL, keys::CONTROL_L), (MOD_SHIFT, keys::SHIFT_L), (MOD_ALT, keys::ALT_L), (MOD_SUPER, keys::SUPER_L)] {
                        if mods & m != 0 {
                            held.push(self.keycode(s)?);
                        }
                    }
                    let kc = self.keycode(sym)?;
                    for &m in &held {
                        self.fake(2, m, 0, 0)?;
                    }
                    self.fake(2, kc, 0, 0)?;
                    self.fake(3, kc, 0, 0)?;
                    for &m in held.iter().rev() {
                        self.fake(3, m, 0, 0)?;
                    }
                }
                Act::Text(t) => {
                    for c in t.chars().filter(|&c| c != '\r') {
                        self.tap(keys::char_keysym(c))?;
                    }
                }
            }
        }
        self.sync()
    }
}
