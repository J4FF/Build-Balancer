// kde -- KDE Plasma on Wayland: the screen through KWin's org.kde.KWin.ScreenShot2, the mouse
// and keyboard through KWin's Wayland protocol org_kde_kwin_fake_input (what KDE Connect uses)
//
//   Kde::open()          writes the program's desktop file first (allow()): KWin lets a program
//                        use both only when a .desktop file whose Exec is that program lists
//                        them (X-KDE-DBUS-Restricted-Interfaces, X-KDE-Wayland-Interfaces;
//                        Plasma 5.27 to 6.x -- later ones ask nothing of programs that are not
//                        sandboxed)
//   Kde::grab()          CaptureWorkspace({include-cursor, native-resolution: false,
//                        hide-caller-windows: false}, pipe) -> {width, height, stride, format};
//                        the pixels come through the pipe after the answer.  Plasma 5.27 has
//                        no CaptureWorkspace: CaptureArea of all screens together then, as
//                        xdg-output places them (screens())
//   Kde::input(acts)     authenticate once, then pointer_motion_absolute (the workspace's
//                        logical pixels: the picture's, as it is not taken at native
//                        resolution), button (evdev codes), axis (15 a notch), keyboard_key
//                        (version 4, Plasma 5.27 on): keys and text by the key the layout in
//                        use has for them and the modifiers its type wants (xkb.rs; the
//                        layout's number from org.kde.keyboard), Shift and AltGr pressed for
//                        them.  Text also by Caps Lock and Num Lock as they are
//                        (org_kde_kwin_keystate); keys go as a key pressed there would, the
//                        locks as they are.  A layout that cannot be read: keys by
//                        keyboard_keysym (version 6, Plasma 6.5) or as on a US layout, and no
//                        text (KWin would leave out what it lacks without a word)
//
// What cannot be done (a key or character the layout has not, a layout of several whose
// one in use KWin does not say, a character the locks decide when KWin does not say how they
// are) is said before any step goes, and the connection stays.  One that breaks is made anew
// -- the buttons it held stay noted, and let_go() lets go of them through the new one (KWin
// 5.27 keeps what a gone device pressed).  A button counts as let go once a roundtrip after
// its release came back; one that is not when the session ends, the next session takes over
// (adopt()), and lets go of it before it does anything else.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use bb_core::proto::LiveScreen;

use super::dbus::{dict, Bus, V};
use super::unix;
use super::wl::{Arg, Wl};
use super::{keys, xkb};
use crate::screen::Grab;
use crate::sys::{Act, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER};

const KWIN: &str = "org.kde.KWin";
const SHOT: &str = "org.kde.KWin.ScreenShot2";
const FAKE: &str = "org_kde_kwin_fake_input";
const KEYSTATE: &str = "org_kde_kwin_keystate";

pub struct Kde {
    bus: Bus,
    /// the fake input device: its connection, object and version
    input: Option<(Wl, u32, u32)>,
    /// the buttons pressed and not let go of (bit n: button n), whichever connection sent them
    held: u8,
    /// buttons a session before could not let go of: let go of before anything else is sent
    adopted: u8,
    /// whether KWin has CaptureWorkspace (Plasma 6), and where the picture's top left corner
    /// lies on the workspace
    workspace: bool,
    origin: (i32, i32),
}

/// one request of the fake input device
#[derive(Clone, Copy)]
enum Op {
    To(f64, f64),
    Button(u8, bool),
    Axis(u32, f64),
    /// keyboard_key (an evdev code)
    Key(u32, bool),
    /// keyboard_keysym
    Sym(u32, bool),
}

/// how long KDE takes to read a new desktop file (ksycoca looks again after 1.5 seconds)
const READ_MS: u32 = 2_000;

/// whether this is KWin
pub fn here(bus: &mut Bus) -> Result<bool, String> {
    bus.has_owner(KWIN)
}

/// where desktop files of the user's own go
fn applications() -> Option<String> {
    let data = plat::env("XDG_DATA_HOME").filter(|d| d.starts_with('/')).or_else(|| plat::home().map(|h| format!("{}/.local/share", h)))?;
    Some(format!("{}/applications", data))
}

/// the start of the names of the desktop files this writes
const PREFIX: &str = "buildbalancer-remote-";

/// the desktop file that lets this program use KWin's screen and input (its name has the
/// program's own, as the worker and the app each need one)
pub fn desktop_file() -> Option<String> {
    let exe = exe()?;
    let name = exe.rsplit('/').next().unwrap_or("worker").to_ascii_lowercase();
    Some(format!("{}/{}{}.desktop", applications()?, PREFIX, name))
}

/// every desktop file this wrote (for any of the programs)
pub fn desktop_files() -> Vec<String> {
    let Some(dir) = applications() else { return Vec::new() };
    plat::fs::read_dir(&dir).unwrap_or_default().into_iter().filter(|e| e.name.starts_with(PREFIX) && e.name.ends_with(".desktop")).map(|e| format!("{}/{}", dir, e.name)).collect()
}

fn exe() -> Option<String> {
    let e = unix::readlink("/proc/self/exe")?;
    Some(String::from(e.strip_suffix(" (deleted)").unwrap_or(&e)))
}

/// Write the desktop file (when it is not there as it should be).
fn allow() -> Result<(), String> {
    let (Some(path), Some(exe)) = (desktop_file(), exe()) else { return Err(String::from("this program's own path is not known")) };
    let exec = if exe.contains(|c: char| c.is_whitespace() || "\"'\\$`".contains(c)) {
        format!("\"{}\"", exe.replace('\\', "\\\\\\\\").replace('"', "\\\"").replace('$', "\\$").replace('`', "\\`"))
    } else {
        exe.clone()
    };
    let text = format!(
        "[Desktop Entry]\nType=Application\nName=Build Balancer remote control\nComment=Lets the main machine of Build Balancer see this screen and use its mouse and keyboard\nExec={}\nNoDisplay=true\nX-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2\nX-KDE-Wayland-Interfaces=org_kde_kwin_fake_input,org_kde_kwin_keystate\n",
        exec
    );
    if plat::read_file(&path).is_some_and(|b| b == text.as_bytes()) {
        return Ok(());
    }
    if let Some(dir) = path.rsplit_once('/').map(|(d, _)| d) {
        plat::mkdir(dir);
    }
    if bb_core::util::put_file(&path, text.as_bytes()) { Ok(()) } else { Err(format!("{} cannot be written", path)) }
}

impl Kde {
    pub fn open(bus: Bus) -> Result<Kde, String> {
        allow()?;
        Ok(Kde { bus, input: None, held: 0, adopted: 0, workspace: true, origin: (0, 0) })
    }

    pub fn grab(&mut self) -> Result<Grab, String> {
        match self.shot() {
            // (KDE reads new desktop files a moment after they appear: once more after one)
            Err(e) if e.contains("NoAuthorized") || e.contains("not authorized") => {
                plat::sleep_ms(READ_MS);
                self.shot().map_err(|e| format!("KWin lets this program take no picture of the screen ({}): {} should allow it", e, desktop_file().unwrap_or_default()))
            }
            r => r,
        }
    }

    fn shot(&mut self) -> Result<Grab, String> {
        // (the screens, and the workspace's top left corner, where the pointer's places start:
        // (0, 0) unless a screen lies left of or above the others -- looked at for every
        // picture, as screens come and go; one not found keeps the last)
        let each = outputs().unwrap_or_default();
        if self.workspace && !each.is_empty() {
            self.origin = (each.iter().map(|s| s.x).min().unwrap_or(0), each.iter().map(|s| s.y).min().unwrap_or(0));
        }
        let (r, w) = unix::pipe()?;
        let opts = dict(&[("include-cursor", V::B(true)), ("native-resolution", V::B(false)), ("hide-caller-windows", V::B(false))]);
        let reply = if self.workspace {
            self.bus.call(KWIN, "/org/kde/KWin/ScreenShot2", SHOT, "CaptureWorkspace", &[opts, V::H(0)], &[w.raw()])
        } else {
            let (x, y, width, height) = screens()?;
            self.origin = (x, y);
            self.bus.call(KWIN, "/org/kde/KWin/ScreenShot2", SHOT, "CaptureArea", &[V::I(x), V::I(y), V::U(width), V::U(height), opts, V::H(0)], &[w.raw()])
        };
        drop(w);
        let reply = match reply {
            Err(e) if self.workspace && e.contains("UnknownMethod") => {
                self.workspace = false;
                return self.shot();
            }
            r => r?,
        };
        let res = reply.body.first().ok_or("KWin answered without the picture's size")?;
        let get = |k: &str| res.get(k).and_then(|v| v.u32()).unwrap_or(0) as usize;
        let (width, height, stride, format) = (get("width"), get("height"), get("stride"), get("format"));
        if width == 0 || height == 0 || stride < width * 4 || stride > width * 8 || width > 16384 || height > 16384 {
            return Err(format!("KWin sent a picture of {}x{} this program does not read", width, height));
        }
        let need = stride * height;
        let mut bytes = alloc::vec![0u8; need];
        let mut have = 0;
        let end = bb_core::util::tick_ms() + 10_000;
        while have < need {
            let left = end.saturating_sub(bb_core::util::tick_ms());
            if left == 0 || unix::ready(&[r.raw()], left as i32)? == 0 {
                return Err(String::from("KWin did not send the whole picture in time"));
            }
            match unix::read(&r, &mut bytes[have..])? {
                0 => return Err(String::from("KWin sent less of the picture than it said")),
                n => have += n,
            }
        }
        // QImage formats: 4 RGB32, 5 ARGB32, 6 ARGB32 premultiplied (B, G, R, A in memory);
        // 16 RGBX8888, 17 RGBA8888, 18 RGBA8888 premultiplied (R, G, B, A)
        let swap = match format {
            4..=6 => false,
            16..=18 => true,
            f => return Err(format!("KWin sent the picture in a format this program does not read ({})", f)),
        };
        let mut px = Vec::with_capacity(width * height * 4);
        for y in 0..height {
            let row = &bytes[y * stride..y * stride + width * 4];
            if swap {
                row.chunks_exact(4).for_each(|p| px.extend_from_slice(&[p[2], p[1], p[0], 255]));
            } else {
                px.extend_from_slice(row);
            }
        }
        // (a picture of another size than the screens together -- one in the screens' own
        // pixels -- tells none of them: they could not be found in it)
        let screens = in_picture(each, self.origin);
        let fits = screens.iter().all(|s| s.x >= 0 && s.y >= 0 && s.x as i64 + s.width as i64 <= width as i64 && s.y as i64 + s.height as i64 <= height as i64);
        Ok(Grab { width: width as u32, height: height as u32, px, screens: if fits { screens } else { Vec::new() } })
    }

    /// the fake input device (made the first time)
    fn device(&mut self) -> Result<(&mut Wl, u32, u32), String> {
        if self.input.is_none() {
            let mut wl = Wl::connect()?;
            let mut found = wl.bind(FAKE, 6);
            if found.is_none() {
                // (KDE reads a new desktop file a moment after it appeared: once more after it)
                plat::sleep_ms(READ_MS);
                wl = Wl::connect()?;
                found = wl.bind(FAKE, 6);
            }
            let Some((obj, v)) = found else {
                return Err(format!("KWin lets this program not use the mouse and keyboard: {} should allow it (KWin reads it when the program connects anew)", desktop_file().unwrap_or_default()));
            };
            if v < 3 {
                return Err(String::from("this KWin moves no pointer to a place (Plasma 5.10 or later does)"));
            }
            wl.request(obj, 0, &[Arg::S("Build Balancer"), Arg::S("the main machine uses this machine's mouse and keyboard")])?;
            wl.roundtrip()?;
            self.input = Some((wl, obj, v));
        }
        let (wl, obj, v) = self.input.as_mut().ok_or("no input device")?;
        Ok((wl, *obj, *v))
    }

    pub fn input(&mut self, acts: &[Act]) -> Result<(), String> {
        self.device()?;
        // (buttons a session before left down go up first: what follows is not to drag them)
        if self.adopted != 0 {
            let ops: Vec<Op> = (0..3u8).filter(|n| self.adopted & (1 << n) != 0).map(|n| Op::Button(n, false)).collect();
            let mut released = 0u8;
            let r = self.send(&ops, &mut released);
            let done = match self.input.as_mut() {
                Some((wl, _, _)) => wl.roundtrip(),
                None => Ok(()),
            };
            if let Err(e) = r.and(done) {
                self.input = None;
                return Err(format!("a button a session before left down could not be let go of: {}", e));
            }
            self.held &= !released;
            self.adopted = 0;
        }
        // (what cannot be done is said before any step goes: the device stays -- unless its
        // connection broke meanwhile, which is said then, and it is made anew next time)
        let ops = match self.plan(acts) {
            Ok(ops) => ops,
            Err(e) => {
                if let Some((wl, _, _)) = self.input.as_mut() {
                    if let Err(broken) = wl.roundtrip() {
                        self.input = None;
                        return Err(broken);
                    }
                }
                return Err(e);
            }
        };
        let mut released = 0u8;
        let r = self.send(&ops, &mut released);
        // (an error the compositor sent comes with the next roundtrip; the device is made anew
        // then -- and the buttons let go of count as such only when it came back)
        let done = match self.input.as_mut() {
            Some((wl, _, _)) => wl.roundtrip(),
            None => Ok(()),
        };
        if r.is_err() || done.is_err() {
            self.input = None;
        } else {
            self.held &= !released;
        }
        r.and(done)
    }

    /// Take over buttons a session before could not let go of: they are let go of before the
    /// first step of this one.
    pub fn adopt(&mut self, held: u8) {
        self.held |= held;
        self.adopted |= held;
    }

    /// Let go of the buttons this pressed and did not let go of (the session ends) -- through a
    /// new connection when the one that pressed them broke -> those whose release was not
    /// confirmed (the next session takes them over).
    pub fn let_go(&mut self) -> u8 {
        if self.held != 0 && self.device().is_ok() {
            if let Some((wl, obj, _)) = self.input.as_mut() {
                let mut sent = true;
                for n in 0..3u32 {
                    if self.held & (1 << n) != 0 {
                        sent &= wl.request(*obj, 2, &[Arg::U(0x110 + n), Arg::U(0)]).is_ok();
                    }
                }
                if sent && wl.roundtrip().is_ok() {
                    self.held = 0;
                }
            }
        }
        self.adopted = 0;
        core::mem::take(&mut self.held)
    }

    /// the layout KWin types with now (read anew for each batch of keys: it may have changed),
    /// and which of its layouts is in use (org.kde.keyboard; the only one of a layout that has
    /// one; None when KWin does not say which of several)
    fn layout(&mut self) -> Option<(xkb::Keymap, Option<usize>)> {
        let (wl, _, _) = self.input.as_mut()?;
        let keymap = xkb::Keymap::read(wl).ok()?;
        let said = self.bus.call("org.kde.keyboard", "/Layouts", "org.kde.KeyboardLayouts", "getLayout", &[], &[]).ok().and_then(|m| m.body.first().and_then(|v| v.u32()));
        let group = said.map(|g| g as usize).or((keymap.groups() <= 1).then_some(0));
        Some((keymap, group))
    }

    /// The requests `acts` are -> Err for what this KWin cannot do (nothing is sent then).
    fn plan(&mut self, acts: &[Act]) -> Result<Vec<Op>, String> {
        let v = self.input.as_ref().map_or(0, |d| d.2);
        let keyboard = acts.iter().any(|a| matches!(a, Act::Key { .. } | Act::Text(_)));
        let layout = if keyboard { self.layout() } else { None };
        let locks = if acts.iter().any(|a| matches!(a, Act::Text(_))) { locks() } else { None };
        let (ox, oy) = (self.origin.0 as f64, self.origin.1 as f64);
        let mut ops = Vec::new();
        for a in acts {
            match a {
                Act::Move { x, y } => ops.push(Op::To(x + ox, y + oy)),
                Act::Button { x, y, button, down, .. } => {
                    ops.push(Op::To(x + ox, y + oy));
                    ops.push(Op::Button((*button).min(2), *down));
                }
                Act::Wheel { x, y, dx, dy } => {
                    ops.push(Op::To(x + ox, y + oy));
                    // (axis 0 vertical, downwards positive; 1 horizontal, to the right)
                    for (axis, n) in [(0u32, -keys::notches(*dy)), (1, keys::notches(*dx))] {
                        if n != 0 {
                            ops.push(Op::Axis(axis, n as f64 * 15.0));
                        }
                    }
                }
                Act::Key { key: name, mods } => {
                    let sym = keys::keysym(name).ok_or_else(|| format!("no such key: {}", name))?;
                    let wanted: Vec<(u32, u32)> = [(MOD_CTRL, keys::CONTROL_L, keys::EVDEV_CTRL), (MOD_SHIFT, keys::SHIFT_L, keys::EVDEV_SHIFT), (MOD_ALT, keys::ALT_L, keys::EVDEV_ALT), (MOD_SUPER, keys::SUPER_L, keys::EVDEV_SUPER)]
                        .iter()
                        .filter(|t| mods & t.0 != 0)
                        .map(|t| (t.1, t.2))
                        .collect();
                    match &layout {
                        Some((k, g)) => {
                            // (as a key pressed there: the locks as they are)
                            let (code, level, g) = typing(k, *g, sym, Some(0)).map_err(|e| format!("{} (for the key {})", e, name))?.ok_or_else(|| format!("the keyboard layout in use here has no key {}", name))?;
                            let mut held: Vec<u32> = wanted.iter().map(|&(s, c)| k.find(s, g).map_or(c, |f| f.0)).collect();
                            level_keys(k, g, level, &mut held).map_err(|e| format!("{} (for the key {})", e, name))?;
                            tap(&mut ops, code, &held);
                        }
                        None if v >= 6 => {
                            ops.extend(wanted.iter().map(|m| Op::Sym(m.0, true)));
                            ops.extend([Op::Sym(sym, true), Op::Sym(sym, false)]);
                            ops.extend(wanted.iter().rev().map(|m| Op::Sym(m.0, false)));
                        }
                        None => {
                            let code = keys::evdev(name).ok_or("this KWin types no such key (Plasma 6.5 or later types every one)")?;
                            let held: Vec<u32> = wanted.iter().map(|m| m.1).collect();
                            tap(&mut ops, code, &held);
                        }
                    }
                }
                Act::Text(t) => {
                    for c in t.chars().filter(|&c| c != '\r') {
                        let syms = keys::char_keysyms(c);
                        match &layout {
                            Some((k, g)) => {
                                let mut found = None;
                                for s in syms.into_iter().filter(|&s| s != 0) {
                                    found = typing(k, *g, s, locks).map_err(|e| format!("{} (for {:?})", e, c))?;
                                    if found.is_some() {
                                        break;
                                    }
                                }
                                let Some((code, level, g)) = found else {
                                    // (one the layout has, at a level the locks decide)
                                    if locks.is_none() && syms.iter().any(|&s| s != 0 && k.find(s, g.unwrap_or(0)).is_some()) {
                                        return Err(format!("KWin did not say whether Caps Lock and Num Lock are on, which decide how {:?} is typed with this layout", c));
                                    }
                                    return Err(format!("the keyboard layout in use here has no {:?} (at a level Shift and AltGr reach)", c));
                                };
                                let mut held = Vec::new();
                                level_keys(k, g, level, &mut held).map_err(|e| format!("{} (for {:?})", e, c))?;
                                tap(&mut ops, code, &held);
                            }
                            // (keyboard_keysym would leave out a character KWin's layout has not,
                            // and say nothing of it)
                            None => return Err(String::from("this KWin types text only by its keyboard layout, which it did not give (keys one by one work)")),
                        }
                    }
                }
            }
        }
        Ok(ops)
    }

    /// Send `ops` (an error is the connection's).  A button is noted as held before its press
    /// goes out; one whose release went out is added to `released` (let go of once confirmed).
    fn send(&mut self, ops: &[Op], released: &mut u8) -> Result<(), String> {
        let (input, held) = (&mut self.input, &mut self.held);
        let Some((wl, obj, _)) = input.as_mut() else { return Err(String::from("no input device")) };
        let obj = *obj;
        for op in ops {
            match *op {
                Op::To(x, y) => wl.request(obj, 9, &[Arg::F(x), Arg::F(y)])?,
                Op::Button(n, down) => {
                    let bit = 1u8 << n;
                    if !down && *held & bit == 0 {
                        continue;
                    }
                    if down {
                        *held |= bit;
                        *released &= !bit;
                    }
                    wl.request(obj, 2, &[Arg::U(0x110 + n as u32), Arg::U(down as u32)])?;
                    if !down {
                        *released |= bit;
                    }
                }
                Op::Axis(axis, value) => wl.request(obj, 3, &[Arg::U(axis), Arg::F(value)])?,
                Op::Key(code, down) => wl.request(obj, 10, &[Arg::U(code), Arg::U(down as u32)])?,
                Op::Sym(sym, down) => wl.request(obj, 12, &[Arg::U(sym), Arg::U(down as u32)])?,
            }
        }
        Ok(())
    }
}

/// The key and modifiers (xkb::SHIFT, xkb::LEVEL3) that type `sym` in the layout `group` while
/// the locks `locks` are on, and the layout -> None when it has none; Err when the layout in use
/// is not known (None) and its layouts type `sym` in different ways.
fn typing(k: &xkb::Keymap, group: Option<usize>, sym: u32, locks: Option<u8>) -> Result<Option<(u32, u8, usize)>, String> {
    if let Some(g) = group {
        return Ok(k.typing(sym, g, locks).map(|(code, mods)| (code, mods, g)));
    }
    let first = k.typing(sym, 0, locks);
    // (the same key and modifiers in each: whichever is in use, it types `sym`)
    if (1..k.groups()).all(|g| k.typing(sym, g, locks) == first) {
        return Ok(first.map(|(code, mods)| (code, mods, 0)));
    }
    Err(String::from("KWin did not say which of its keyboard layouts is in use"))
}

/// Caps Lock and Num Lock as they are now (org_kde_kwin_keystate, on a connection of its own:
/// KWin may have read the desktop file that allows it only after the device's was made) ->
/// xkb::LOCK, xkb::NUM; None when KWin does not say, or one of them is latched.
fn locks() -> Option<u8> {
    let mut wl = Wl::connect().ok()?;
    let (ks, _) = wl.bind(KEYSTATE, 1)?;
    wl.request(ks, 0, &[]).ok()?;
    wl.roundtrip().ok()?;
    let (mut caps, mut num) = (None, None);
    // stateChanged(key: 0 Caps Lock, 1 Num Lock, 2 Scroll Lock; state: 0 unlocked, 1 latched,
    // 2 locked)
    for (op, args) in wl.events(ks) {
        let word = |i: usize| args.get(i * 4..i * 4 + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        if let (0, Some(key), Some(state)) = (op, word(0), word(1)) {
            match key {
                0 => caps = Some(state),
                1 => num = Some(state),
                _ => {}
            }
        }
    }
    let on = |s: Option<u32>, bit: u8| match s? {
        0 => Some(0),
        2 => Some(bit),
        _ => None,
    };
    Some(on(caps, xkb::LOCK)? | on(num, xkb::NUM)?)
}

/// Add the keys the modifiers `mods` (xkb::SHIFT, xkb::LEVEL3) need to `held`, each once.
fn level_keys(k: &xkb::Keymap, group: usize, mods: u8, held: &mut Vec<u32>) -> Result<(), String> {
    let level = (mods & xkb::SHIFT != 0) as usize | if mods & xkb::LEVEL3 != 0 { 2 } else { 0 };
    if level & 1 != 0 {
        let shift = k.find(keys::SHIFT_L, group).map_or(keys::EVDEV_SHIFT, |f| f.0);
        if !held.contains(&shift) {
            held.push(shift);
        }
    }
    if level & 2 != 0 {
        let altgr = k.find(keys::LEVEL3, group).map(|f| f.0).ok_or("the keyboard layout in use here has no AltGr")?;
        if !held.contains(&altgr) {
            held.push(altgr);
        }
    }
    Ok(())
}

/// the key `code` pressed and let go of while `held` are down (pressed in order, let go of the
/// last first)
fn tap(ops: &mut Vec<Op>, code: u32, held: &[u32]) {
    ops.extend(held.iter().map(|&m| Op::Key(m, true)));
    ops.extend([Op::Key(code, true), Op::Key(code, false)]);
    ops.extend(held.iter().rev().map(|&m| Op::Key(m, false)));
}

/// where the screens are, all together: x, y, width, height in the workspace's logical pixels
/// (what xdg-output says of each wl_output) -- for a KWin without CaptureWorkspace
fn screens() -> Result<(i32, i32, u32, u32), String> {
    let each = outputs()?;
    let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    for s in &each {
        (x0, y0, x1, y1) = (x0.min(s.x), y0.min(s.y), x1.max(s.x.saturating_add(s.width as i32)), y1.max(s.y.saturating_add(s.height as i32)));
    }
    if x0 >= x1 || y0 >= y1 {
        return Err(String::from("KWin names no screen"));
    }
    Ok((x0, y0, (x1 - x0) as u32, (y1 - y0) as u32))
}

/// each screen in the workspace's logical pixels, with its name (xdg-output)
fn outputs() -> Result<Vec<LiveScreen>, String> {
    let mut wl = Wl::connect()?;
    let (manager, _) = wl.bind("zxdg_output_manager_v1", 3).ok_or("this KWin tells no program where its screens are (xdg-output)")?;
    let mut xdg = Vec::new();
    for (output, _) in wl.bind_all("wl_output", 2)? {
        let id = wl.new_id();
        wl.request(manager, 1, &[Arg::U(id), Arg::U(output)])?;
        xdg.push(id);
    }
    wl.roundtrip()?;
    let mut out = Vec::new();
    for id in xdg {
        let (mut at, mut size, mut name) = (None, None, String::new());
        for (op, args) in wl.events(id) {
            let word = |i: usize| args.get(i * 4..i * 4 + 4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]));
            // logical_position (0), logical_size (1), name (3: a string -- its length with the
            // closing NUL, then the bytes)
            match op {
                0 => at = word(0).zip(word(1)),
                1 => size = word(0).zip(word(1)),
                3 => {
                    let len = word(0).unwrap_or(0).max(0) as usize;
                    if let Some(b) = args.get(4..4 + len.saturating_sub(1)) {
                        name = String::from_utf8_lossy(b).into_owned();
                    }
                }
                _ => {}
            }
        }
        if let (Some((x, y)), Some((w, h))) = (at, size)
            && w > 0
            && h > 0
        {
            out.push(LiveScreen { x, y, width: w as u32, height: h as u32, name, primary: false });
        }
    }
    Ok(out)
}

/// the screens in a picture of the workspace whose top left corner is `origin`: in its pixels
/// (none where there is one)
fn in_picture(each: Vec<LiveScreen>, origin: (i32, i32)) -> Vec<LiveScreen> {
    if each.len() < 2 {
        return Vec::new();
    }
    each.into_iter().map(|s| LiveScreen { x: s.x - origin.0, y: s.y - origin.1, ..s }).collect()
}
