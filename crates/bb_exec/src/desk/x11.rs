// x11 -- an X11 desktop (Cinnamon, MATE, Xfce, GNOME or KDE on Xorg ...): the screen and its
// mouse and keyboard over the X protocol itself, as any X program speaks it
//
//   X11::open()        $DISPLAY (":0", "unix:0" -- the local socket, abstract name first; one
//                      held by a program of another user than this one, root or -- for a
//                      program run as root -- the one the cookie's file belongs to is passed
//                      over before the cookie goes), the MIT-MAGIC-COOKIE-1 of $XAUTHORITY or
//                      ~/.Xauthority for it, the setup (root window, its size, the pixel format
//                      and the root visual's colour masks, the keycodes), XTEST, XINERAMA
//   X11::grab()        GetGeometry of the root window (the screen may have grown), GetImage of
//                      it (ZPixmap): every screen together, XINERAMA saying where each lies.
//                      32 bits a pixel of a TrueColor visual only (can_grab(); the tools take
//                      the pictures of others)
//   X11::input(acts)   XTestFakeInput: motion to a place of the root window, buttons 1-3, the
//                      wheel as buttons 4-7, keys by the keycode the keyboard map gives the
//                      keysym in the layout in use (XKB's group in QueryPointer's mask; the
//                      map has the first two: a third or fourth is refused), Shift or AltGr
//                      held for its level, Shift undone for a letter while Caps Lock is on; a
//                      character the layout has not is put on a spare keycode, as xdotool does
//                      it -- under a grab of the server, so that no other program's change of
//                      the map comes between, and kept there until the session ends or SPARES
//                      other characters came after it (a program reads the new map when it
//                      gets to the key: it still finds the character then)
//
// Requests that want no answer (the fake input) are checked at the next one that does: an
// error of any of them is that one's.  A button counts as let go once that check came back
// after its release; one that is not when the session ends, the next one takes over and lets
// go of before anything else.  The keyboard map is read again after the server said it
// changed (MappingNotify).  Modifiers pressed are let go of whatever fails after them.  A
// spare keycode is emptied again only while it still has what this put there.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use bb_core::proto::LiveScreen;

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
    /// bits per pixel of the root's depth, whether pixels are written high byte first, and the
    /// root visual's red, green and blue masks
    bpp: u8,
    msb: bool,
    masks: (u32, u32, u32),
    /// the root visual's class (4 TrueColor; 5 DirectColor, whose pixels are places in a
    /// colour map, grab() does not read)
    class: u8,
    min_kc: u8,
    max_kc: u8,
    xtest: u8,
    /// the major opcode of XINERAMA (0: none), which tells where the screens lie
    xinerama: u8,
    /// the keyboard map: keysyms per keycode, then the keysyms from min_kc on (empty: to be
    /// read)
    kpk: usize,
    map: Vec<u32>,
    held: u8,
    /// buttons a session before could not let go of: let go of before anything else is sent
    adopted: u8,
    /// the spare keycodes this put a character on, and the keysym (the last used last)
    spares: Vec<(u8, u32)>,
    /// the first of the ids the server gives this connection for what it makes
    ids: u32,
    /// the clipboard's connection (clip.rs): the events the server sent, kept for events(); an
    /// error of a request that wanted no answer is none then (it is about a window of another
    /// program, which may be gone)
    kept: Option<Vec<[u8; 32]>>,
}

/// how many spare keycodes hold characters at most
const SPARES: usize = 4;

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

/// the X authority file
fn authority() -> Option<String> {
    plat::env("XAUTHORITY").filter(|p| !p.is_empty()).or_else(|| plat::home().map(|h| format!("{}/.Xauthority", h)))
}

/// the cookie for display `num` in the X authority file
fn cookie(num: u32) -> Option<Vec<u8>> {
    let bytes = plat::read_file(&authority()?)?;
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

/// the keyboard map's columns of the layouts 1 and 2: their levels 1, 2 (Shift), 3 (AltGr), 4
const COLUMNS: [[usize; 4]; 2] = [[0, 1, 4, 5], [2, 3, 6, 7]];

/// whether `small` and `capital` are a letter's two cases (Latin-1)
fn cases(small: u32, capital: u32) -> bool {
    ((0x61..=0x7a).contains(&small) || ((0xe0..=0xfe).contains(&small) && small != 0xf7)) && (capital == small - 0x20 || capital == 0)
}

impl X11 {
    pub fn open() -> Result<X11, String> {
        let (num, screen) = display().ok_or("DISPLAY names no display of this machine")?;
        // (the cookie goes only to an X server of this user's, or root's: a name in the abstract
        // space anyone may take -- run as root, to one of the user whose cookie it is, too)
        let me = unix::uid();
        let theirs = if me == 0 { authority().and_then(|a| unix::owner(&a)) } else { None };
        let mut sock = None;
        let mut why = String::new();
        for path in [format!("@/tmp/.X11-unix/X{}", num), format!("/tmp/.X11-unix/X{}", num)] {
            match unix::connect(&path) {
                Ok(s) if unix::peer_uid(&s).is_some_and(|u| u == 0 || u == me || Some(u) == theirs) => {
                    sock = Some(s);
                    break;
                }
                Ok(_) => why = format!("{} belongs to another user's program", path),
                Err(e) => why = e,
            }
        }
        let sock = sock.ok_or_else(|| format!("the X display :{} is not there: {}", num, why))?;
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
        let mut x = X11 { sock, seq: 0, inbuf: Vec::new(), root: 0, width: 0, height: 0, bpp: 32, msb: false, masks: (0, 0, 0), class: 4, min_kc: 8, max_kc: 255, xtest: 0, xinerama: 0, kpk: 0, map: Vec::new(), held: 0, adopted: 0, spares: Vec::new(), ids: 0, kept: None };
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
        x.ids = u32_at(&r, 12);
        (x.min_kc, x.max_kc) = (r[34], r[35]);
        let fmts = 40 + ((vendor + 3) & !3);
        let mut at = fmts + formats * 8;
        let mut depth = 24u8;
        for s in 0..screens {
            // (a screen: root, its size at 20, root visual at 32, depth at 38, its depths' count
            // at 39; then each depth with its visuals)
            let n_depths = r.get(at + 39).copied().unwrap_or(0) as usize;
            if s as u32 == screen {
                x.root = u32_at(&r, at);
                (x.width, x.height) = (u16_at(&r, at + 20), u16_at(&r, at + 22));
                depth = r.get(at + 38).copied().unwrap_or(24);
                let visual = u32_at(&r, at + 32);
                let mut d = at + 40;
                for _ in 0..n_depths {
                    let visuals = u16_at(&r, d + 2) as usize;
                    for v in 0..visuals {
                        let t = d + 8 + v * 24;
                        if u32_at(&r, t) == visual {
                            x.class = r.get(t + 4).copied().unwrap_or(4);
                            x.masks = (u32_at(&r, t + 8), u32_at(&r, t + 12), u32_at(&r, t + 16));
                        }
                    }
                    d += 8 + visuals * 24;
                }
                break;
            }
            at += 40;
            for _ in 0..n_depths {
                let visuals = u16_at(&r, at + 2) as usize;
                at += 8 + visuals * 24;
            }
        }
        if x.root == 0 || x.width == 0 {
            return Err(format!("the X display :{} has no screen {}", num, screen));
        }
        // (a pixel format grab() does not read leaves the mouse and keyboard to work: can_grab)
        x.bpp = (0..formats).map(|i| fmts + i * 8).find(|&f| r.get(f) == Some(&depth)).and_then(|f| r.get(f + 1).copied()).unwrap_or(32);
        x.xtest = x.extension("XTEST")?;
        // (where the screens lie: a display without it is one screen as far as this knows)
        x.xinerama = x.extension("XINERAMA").unwrap_or(0);
        Ok(x)
    }

    /// QueryExtension -> its major opcode (0: the display has it not)
    fn extension(&mut self, name: &str) -> Result<u8, String> {
        self.extension_events(name).map(|e| e.0)
    }

    /// as extension(), with the number of its first event
    pub(super) fn extension_events(&mut self, name: &str) -> Result<(u8, u8), String> {
        let mut q = alloc::vec![98, 0];
        q.extend_from_slice(&(2 + (name.len() as u16).div_ceil(4)).to_le_bytes());
        q.extend_from_slice(&(name.len() as u16).to_le_bytes());
        q.extend_from_slice(&[0, 0]);
        q.extend_from_slice(name.as_bytes());
        pad4(&mut q);
        let rep = self.request(&q, true)?.unwrap_or_default();
        Ok(if rep.get(8) == Some(&1) { (rep.get(9).copied().unwrap_or(0), rep.get(10).copied().unwrap_or(0)) } else { (0, 0) })
    }

    /// a connection for the clipboard: the events that come are kept for events() -> it, the
    /// root window, and the first id for what it makes
    pub(super) fn open_for_events() -> Result<(X11, u32, u32), String> {
        let mut x = X11::open()?;
        x.kept = Some(Vec::new());
        let (root, ids) = (x.root, x.ids);
        Ok((x, root, ids))
    }

    /// its socket, to wait on beside others (events() reads what came)
    pub(super) fn fd(&self) -> i32 {
        self.sock.raw()
    }

    /// the events that came by now, without waiting
    pub(super) fn events(&mut self) -> Result<Vec<[u8; 32]>, String> {
        let end = bb_core::util::tick_ms() + 5_000;
        while !self.inbuf.is_empty() || unix::ready(&[self.sock.raw()], 0)? != 0 {
            self.fill_to(32, end)?;
            // (an answer nobody waits for any more, a GenericEvent: read past)
            let len = 32 + if matches!(self.inbuf[0] & 0x7f, 1 | 35) { u32_at(&self.inbuf, 4) as usize * 4 } else { 0 };
            self.fill_to(len, end)?;
            self.event();
            self.inbuf.drain(..len);
        }
        Ok(self.kept.as_mut().map(core::mem::take).unwrap_or_default())
    }

    /// keep the event at the start of inbuf, if events are kept
    fn event(&mut self) {
        if let Some(k) = self.kept.as_mut()
            && !matches!(self.inbuf[0] & 0x7f, 0 | 1 | 35)
            && let Ok(e) = self.inbuf[..32].try_into()
        {
            k.push(e);
        }
    }

    /// XineramaQueryScreens: where each screen lies in the root window (none where there is one,
    /// or the display does not tell)
    fn screens(&mut self) -> Vec<LiveScreen> {
        if self.xinerama == 0 {
            return Vec::new();
        }
        let Ok(Some(r)) = self.request(&[self.xinerama, 5, 1, 0], true) else { return Vec::new() };
        let n = u32_at(&r, 8) as usize;
        let mut out = Vec::new();
        for i in 0..n.min(64) {
            let at = 32 + i * 8;
            if r.len() < at + 8 {
                break;
            }
            let (x, y, w, h) = (u16_at(&r, at) as i16 as i32, u16_at(&r, at + 2) as i16 as i32, u16_at(&r, at + 4) as u32, u16_at(&r, at + 6) as u32);
            if w > 0 && h > 0 {
                out.push(LiveScreen { x, y, width: w, height: h, name: String::new(), primary: i == 0 });
            }
        }
        if out.len() < 2 {
            out.clear();
        }
        out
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

    /// Send a request; with `reply`, wait for its answer -- an error the server sent for it, or
    /// for one before it that wanted none, is Err (the first of them; all are read).
    pub(super) fn request(&mut self, req: &[u8], reply: bool) -> Result<Option<Vec<u8>>, String> {
        unix::send(&self.sock, req, &[])?;
        self.seq = self.seq.wrapping_add(1);
        if !reply {
            return Ok(None);
        }
        let want = self.seq;
        let end = bb_core::util::tick_ms() + 10_000;
        let mut earlier: Option<String> = None;
        loop {
            self.fill_to(32, end)?;
            match self.inbuf[0] & 0x7f {
                0 => {
                    let (code, seq) = (self.inbuf[1], u16_at(&self.inbuf, 2));
                    self.inbuf.drain(..32);
                    let e = format!("the X display refused a request (error {}, request {} of {})", code, seq, want);
                    if seq == want {
                        return Err(earlier.unwrap_or(e));
                    }
                    if self.kept.is_none() {
                        earlier.get_or_insert(e);
                    }
                }
                1 => {
                    let len = 32 + u32_at(&self.inbuf, 4) as usize * 4;
                    self.fill_to(len, end)?;
                    let r: Vec<u8> = self.inbuf.drain(..len).collect();
                    if u16_at(&r, 2) == want {
                        return match earlier {
                            Some(e) => Err(e),
                            None => Ok(Some(r)),
                        };
                    }
                }
                // a GenericEvent: longer than 32 bytes (none is asked for; read past it)
                35 => {
                    let len = 32 + u32_at(&self.inbuf, 4) as usize * 4;
                    self.fill_to(len, end)?;
                    self.inbuf.drain(..len);
                }
                code => {
                    // (MappingNotify of the keyboard: the map read before is no more)
                    if code == 34 && self.inbuf[4] == 1 {
                        self.map.clear();
                    }
                    self.event();
                    self.inbuf.drain(..32);
                }
            }
        }
    }

    /// GetInputFocus as a roundtrip: everything before it is done (or refused)
    pub(super) fn sync(&mut self) -> Result<(), String> {
        self.request(&[43, 0, 1, 0], true).map(|_| ())
    }

    /// the root window's size now (GetGeometry): a screen added or changed makes it another
    fn size(&mut self) -> Result<(), String> {
        let mut q = alloc::vec![14, 0, 2, 0];
        q.extend_from_slice(&self.root.to_le_bytes());
        let r = self.request(&q, true)?.ok_or("the X display did not say the size of its screen")?;
        let (w, h) = (u16_at(&r, 16), u16_at(&r, 18));
        if w > 0 && h > 0 {
            (self.width, self.height) = (w, h);
        }
        Ok(())
    }

    /// GetImage of the whole root window -> its pixels (as the server writes them)
    fn image(&mut self) -> Result<Vec<u8>, String> {
        let (w, h) = (self.width, self.height);
        let mut q = alloc::vec![73, 2];
        q.extend_from_slice(&5u16.to_le_bytes());
        q.extend_from_slice(&self.root.to_le_bytes());
        q.extend_from_slice(&[0, 0, 0, 0]);
        q.extend_from_slice(&w.to_le_bytes());
        q.extend_from_slice(&h.to_le_bytes());
        q.extend_from_slice(&u32::MAX.to_le_bytes());
        let r = self.request(&q, true)?.ok_or("the X display sent no picture")?;
        let n = w as usize * h as usize * 4;
        r.get(32..32 + n).map(|d| d.to_vec()).ok_or_else(|| String::from("the X display sent less of the picture than asked for"))
    }

    /// whether grab() reads this display's pixels (32 bits each, their colours in them: a
    /// TrueColor visual)
    pub fn can_grab(&self) -> bool {
        self.bpp == 32 && self.class == 4
    }

    pub fn grab(&mut self) -> Result<Grab, String> {
        if !self.can_grab() {
            return Err(format!("the X display has {} bits a pixel of a visual of class {}, which this program does not read", self.bpp, self.class));
        }
        self.size()?;
        let data = match self.image() {
            Ok(d) => d,
            Err(e) => {
                // (the screen may have changed its size meanwhile: once more with the new one)
                let before = (self.width, self.height);
                self.size()?;
                if (self.width, self.height) == before {
                    return Err(e);
                }
                self.image()?
            }
        };
        let (w, h) = (self.width as u32, self.height as u32);
        let word = |p: &[u8]| if self.msb { u32::from_be_bytes([p[0], p[1], p[2], p[3]]) } else { u32::from_le_bytes([p[0], p[1], p[2], p[3]]) };
        let px = match self.masks {
            // (eight bits a colour, as nearly every X server has it: B, G, R, x in memory)
            (0xff0000, 0xff00, 0xff) | (0, 0, 0) => {
                if self.msb {
                    data.chunks_exact(4).flat_map(|p| [p[3], p[2], p[1], 255]).collect()
                } else {
                    data
                }
            }
            // (others, ten bits a colour of a depth of 30: each colour by its mask)
            (rm, gm, bm) => {
                let ch = |p: u32, m: u32| -> u8 {
                    if m == 0 {
                        return 0;
                    }
                    let shift = m.trailing_zeros();
                    let max = (m >> shift) as u64;
                    (((p & m) >> shift) as u64 * 255 / max) as u8
                };
                data.chunks_exact(4).flat_map(|p| {
                    let v = word(p);
                    [ch(v, bm), ch(v, gm), ch(v, rm), 255]
                }).collect()
            }
        };
        Ok(Grab { width: w, height: h, px, screens: self.screens() })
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
        let count = (self.max_kc as usize + 1).saturating_sub(self.min_kc as usize).min(255);
        let mut q = alloc::vec![101, 0];
        q.extend_from_slice(&2u16.to_le_bytes());
        q.extend_from_slice(&[self.min_kc, count as u8, 0, 0]);
        let r = self.request(&q, true)?.ok_or("the X display sent no keyboard map")?;
        let kpk = r.get(1).copied().unwrap_or(0) as usize;
        let words: Vec<u32> = r.get(32..).unwrap_or(&[]).chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        // (exactly the keycodes asked for: one more would be a keycode past max_kc)
        if kpk == 0 || words.len() < count * kpk {
            return Err(String::from("the X display sent a keyboard map this program does not read"));
        }
        self.kpk = kpk;
        self.map = words[..count * kpk].to_vec();
        Ok(())
    }

    /// the columns of the layout `group` in the keyboard map (a map of two columns has one)
    fn columns(&self, group: usize) -> Result<[usize; 4], String> {
        match group {
            0 => Ok(COLUMNS[0]),
            1 if self.kpk <= 2 => Ok(COLUMNS[0]),
            1 => Ok(COLUMNS[1]),
            _ => Err(String::from("the X display types with its third or fourth keyboard layout, whose keys its keyboard map does not tell (the first two work)")),
        }
    }

    /// the keycode and the level (0, 1 Shift, 4 AltGr, 5 AltGr and Shift) that give `sym` in
    /// the layout `group`
    fn find(&mut self, sym: u32, group: usize) -> Result<Option<(u8, usize)>, String> {
        if self.map.is_empty() {
            self.load_map()?;
        }
        let cols = self.columns(group)?;
        let kpk = self.kpk.max(1);
        let mut best: Option<(u8, usize)> = None;
        for (i, syms) in self.map.chunks(kpk).enumerate() {
            let Ok(kc) = u8::try_from(self.min_kc as usize + i) else { break };
            for (level, col) in [0, 1, 4, 5].into_iter().zip(cols) {
                if syms.get(col) == Some(&sym) && best.is_none_or(|b| level < b.1) {
                    best = Some((kc, level));
                }
            }
        }
        // a capital letter where the map lists only the small one (the core rule)
        if best.is_none() && (0x41..=0x5a).contains(&sym) {
            if let Some((kc, 0)) = self.find(sym + 0x20, group)? {
                return Ok(Some((kc, 1)));
            }
        }
        Ok(best)
    }

    /// the keycode of a modifier (Shift, Control, AltGr ...: the same key in every layout)
    fn keycode(&mut self, sym: u32) -> Result<u8, String> {
        self.find(sym, 0)?.map(|k| k.0).ok_or_else(|| format!("the keyboard map of the X display has no key {:#x}", sym))
    }

    /// the keysyms of keycode `kc`'s first two levels in the layout `group` (a letter's small
    /// and capital one)
    fn pair(&self, kc: u8, group: usize) -> (u32, u32) {
        let at = (kc as usize).saturating_sub(self.min_kc as usize) * self.kpk;
        let cols = self.columns(group).unwrap_or(COLUMNS[0]);
        let get = |col: usize| if col < self.kpk { self.map.get(at + col).copied().unwrap_or(0) } else { 0 };
        (get(cols[0]), get(cols[1]))
    }

    /// whether Caps Lock is on, and the layout in use (QueryPointer's mask: Lock, and XKB's
    /// group in its bits 13 and 14)
    fn state(&mut self) -> Result<(bool, usize), String> {
        let mut q = alloc::vec![38, 0, 2, 0];
        q.extend_from_slice(&self.root.to_le_bytes());
        let mask = self.request(&q, true)?.map_or(0, |r| u16_at(&r, 24));
        Ok((mask & 2 != 0, (mask >> 13 & 3) as usize))
    }

    /// the keycodes the level of a key needs held (Shift, AltGr), besides `mods`
    fn level_keys(&mut self, level: usize, mods: &mut Vec<u8>) -> Result<(), String> {
        if level & 1 != 0 {
            let shift = self.keycode(keys::SHIFT_L)?;
            if !mods.contains(&shift) {
                mods.push(shift);
            }
        }
        if level >= 4 {
            let altgr = self.keycode(keys::LEVEL3)?;
            if !mods.contains(&altgr) {
                mods.push(altgr);
            }
        }
        Ok(())
    }

    /// Press `mods`, press and let go of `kc`, let go of `mods` (the last first) -- every
    /// modifier pressed is let go of whatever fails; the first error is said.
    fn chord(&mut self, mods: &[u8], kc: u8) -> Result<(), String> {
        let mut pressed = 0;
        let mut r = Ok(());
        for &m in mods {
            r = self.fake(2, m, 0, 0);
            if r.is_err() {
                break;
            }
            pressed += 1;
        }
        if r.is_ok() {
            r = self.fake(2, kc, 0, 0).and_then(|_| self.fake(3, kc, 0, 0));
        }
        for &m in mods[..pressed].iter().rev() {
            let up = self.fake(3, m, 0, 0);
            if r.is_ok() {
                r = up;
            }
        }
        r
    }

    /// Type the character of the keysyms `syms` (the first one the layout `group` has), with
    /// Shift / AltGr for its level -- Shift undone for a letter while Caps Lock (`lock`) is on;
    /// one the layout has not goes on a spare keycode.
    fn tap(&mut self, syms: [u32; 2], lock: bool, group: usize) -> Result<(), String> {
        let mut found = None;
        for s in syms.into_iter().filter(|&s| s != 0) {
            if let Some(f) = self.find(s, group)? {
                found = Some(f);
                break;
            }
        }
        if let Some((kc, mut level)) = found {
            if lock && level <= 1 {
                let (small, capital) = self.pair(kc, group);
                if cases(small, capital) {
                    level ^= 1;
                }
            }
            let mut mods = Vec::new();
            self.level_keys(level, &mut mods)?;
            return self.chord(&mods, kc);
        }
        let spare = self.spare(syms[0])?;
        // (a key of a single layout: whichever is in use, it types its one)
        self.chord(&[], spare)
    }

    /// Do `f` while the server serves this program only (GrabServer ... UngrabServer: no other
    /// program's request comes between; a connection that breaks ends the grab, too).
    fn grabbed<T>(&mut self, f: impl FnOnce(&mut X11) -> Result<T, String>) -> Result<T, String> {
        self.request(&[36, 0, 1, 0], false)?;
        let r = f(self);
        let ungrab = self.request(&[37, 0, 1, 0], false).and_then(|_| self.sync());
        r.and_then(|v| ungrab.map(|_| v))
    }

    /// the keysyms of keycode `kc` in the map read last
    fn row(&self, kc: u8) -> &[u32] {
        let at = (kc as usize).saturating_sub(self.min_kc as usize) * self.kpk;
        self.map.get(at..at + self.kpk).unwrap_or(&[])
    }

    /// whether keycode `kc` still gives only `sym` (what this put there), as the map read last
    /// says
    fn holds(&self, kc: u8, sym: u32) -> bool {
        let row = self.row(kc);
        row.first() == Some(&sym) && row.iter().all(|&k| k == 0 || k == sym)
    }

    /// keycode `kc` to give `sym` (0: nothing) in the first two levels of its one layout
    fn change(&mut self, kc: u8, sym: u32) -> Result<(), String> {
        let kpk = self.kpk.max(1);
        let mut q = alloc::vec![100, 1];
        q.extend_from_slice(&((2 + kpk) as u16).to_le_bytes());
        q.extend_from_slice(&[kc, kpk as u8, 0, 0]);
        for col in 0..kpk {
            q.extend_from_slice(&(if col < 2 { sym } else { 0 }).to_le_bytes());
        }
        self.request(&q, false).map(|_| ())
    }

    /// A keycode that gives `sym` -> one of the spare ones (empty in the map), changed to it
    /// while the server serves only this (a spare another program took meanwhile is not
    /// taken).  It keeps `sym` until the session ends or SPARES other characters came after
    /// it: a program that reads the map only when it gets to the key still finds it.
    fn spare(&mut self, sym: u32) -> Result<u8, String> {
        let kc = self.grabbed(|x| {
            x.load_map()?;
            // (this one's that another program changed are no longer this one's)
            let spares = core::mem::take(&mut x.spares);
            x.spares = spares.into_iter().filter(|&(kc, s)| x.holds(kc, s)).collect();
            let free = (0..x.map.len() / x.kpk.max(1)).filter_map(|i| u8::try_from(x.min_kc as usize + i).ok()).find(|&kc| x.row(kc).iter().all(|&k| k == 0));
            let kc = match free {
                Some(kc) if x.spares.len() < SPARES => kc,
                // (the one used longest ago)
                _ if !x.spares.is_empty() => x.spares.remove(0).0,
                Some(kc) => kc,
                None => return Err(String::from("the keyboard map of the X display has no spare key for a character it lacks")),
            };
            x.change(kc, sym)?;
            x.spares.push((kc, sym));
            Ok(kc)
        })?;
        // (the map read is old now; the programs read the new one before the key, as the
        // server tells them of it first -- a moment for them all the same)
        self.map.clear();
        plat::sleep_ms(30);
        Ok(kc)
    }

    /// Empty the spare keycodes this put characters on -- those that still have what this put
    /// there (another program's change of one stays).
    fn restore(&mut self) -> Result<(), String> {
        if self.spares.is_empty() {
            return Ok(());
        }
        let r = self.grabbed(|x| {
            x.load_map()?;
            let mine: Vec<u8> = x.spares.iter().filter(|&&(kc, s)| x.holds(kc, s)).map(|s| s.0).collect();
            for kc in mine {
                x.change(kc, 0)?;
            }
            Ok(())
        });
        self.spares.clear();
        self.map.clear();
        r
    }

    /// Let go of the buttons this pressed and did not let go of, and empty the spare keycodes
    /// (the session ends) -> the buttons whose release was not confirmed (the next session
    /// takes them over).
    pub fn let_go(&mut self) -> u8 {
        let _ = self.restore();
        let mut sent = true;
        for n in 0..3usize {
            if self.held & (1 << n) != 0 {
                sent &= self.fake(5, [1, 3, 2][n], 0, 0).is_ok();
            }
        }
        if self.held != 0 && sent && self.sync().is_ok() {
            self.held = 0;
        }
        self.adopted = 0;
        core::mem::take(&mut self.held)
    }

    /// Take over buttons a session before could not let go of: they are let go of before the
    /// first step of this one.
    pub fn adopt(&mut self, held: u8) {
        self.held |= held;
        self.adopted |= held;
    }

    pub fn input(&mut self, acts: &[Act]) -> Result<(), String> {
        self.size()?;
        // (buttons a session before left down go up first: what follows is not to drag them)
        if self.adopted != 0 {
            let mut sent = Ok(());
            for n in 0..3usize {
                if self.adopted & (1 << n) != 0 && sent.is_ok() {
                    sent = self.fake(5, [1, 3, 2][n], 0, 0);
                }
            }
            sent.and_then(|_| self.sync()).map_err(|e| format!("a button a session before left down could not be let go of: {}", e))?;
            self.held &= !self.adopted;
            self.adopted = 0;
        }
        let mut released = 0u8;
        let r = self.steps(acts, &mut released).and_then(|_| self.sync());
        // (the releases count once the server read them)
        if r.is_ok() {
            self.held &= !released;
        }
        r
    }

    fn steps(&mut self, acts: &[Act], released: &mut u8) -> Result<(), String> {
        // (Caps Lock and the layout in use, read once for the keys of these steps)
        let mut state = None;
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
                    if *down {
                        // (held before it goes out: a press that went is let go of)
                        self.held |= bit;
                        *released &= !bit;
                    }
                    self.fake(if *down { 4 } else { 5 }, b, 0, 0)?;
                    if !*down {
                        *released |= bit;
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
                    // (with the level the key has in the layout in use: "1" on a French layout
                    // is Shift and the & key)
                    let (_, group) = match state {
                        Some(s) => s,
                        None => *state.insert(self.state()?),
                    };
                    let (kc, level) = self.find(sym, group)?.ok_or_else(|| format!("the keyboard layout in use on the X display has no key {}", key))?;
                    self.level_keys(level, &mut held)?;
                    self.chord(&held, kc)?;
                }
                Act::Text(t) => {
                    let (lock, group) = match state {
                        Some(s) => s,
                        None => *state.insert(self.state()?),
                    };
                    for c in t.chars().filter(|&c| c != '\r') {
                        self.tap(keys::char_keysyms(c), lock, group)?;
                    }
                }
            }
        }
        Ok(())
    }
}

impl Drop for X11 {
    fn drop(&mut self) {
        // (spare keycodes a session that ended without let_go() left)
        let _ = self.restore();
    }
}
