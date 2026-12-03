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
//                        resolution), button (evdev codes), axis (15 a notch), keyboard_keysym
//                        (version 6) or keyboard_key (evdev codes: letters as on a US layout)

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::dbus::{dict, Bus, V};
use super::unix;
use super::wl::{Arg, Wl};
use super::keys;
use crate::screen::Grab;
use crate::sys::{Act, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER};

const KWIN: &str = "org.kde.KWin";
const SHOT: &str = "org.kde.KWin.ScreenShot2";
const FAKE: &str = "org_kde_kwin_fake_input";

pub struct Kde {
    bus: Bus,
    input: Option<(Wl, u32, u32)>,
    held: u8,
    /// whether KWin has CaptureWorkspace (Plasma 6), and where the picture's top left corner
    /// lies on the workspace (CaptureArea's)
    workspace: bool,
    origin: (i32, i32),
    origin_known: bool,
}

/// how long KDE takes to read a new desktop file (ksycoca looks again after 1.5 seconds)
const READ_MS: u32 = 2_000;

/// whether this is KWin
pub fn here(bus: &mut Bus) -> bool {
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
        "[Desktop Entry]\nType=Application\nName=Build Balancer remote control\nComment=Lets the main machine of Build Balancer see this screen and use its mouse and keyboard\nExec={}\nNoDisplay=true\nX-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2\nX-KDE-Wayland-Interfaces=org_kde_kwin_fake_input\n",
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
        Ok(Kde { bus, input: None, held: 0, workspace: true, origin: (0, 0), origin_known: false })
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
        if self.workspace && !self.origin_known {
            // (the workspace's top left corner, where the pointer's places start: (0, 0) unless
            // a screen lies left of or above the others)
            self.origin = screens().map(|s| (s.0, s.1)).unwrap_or((0, 0));
            self.origin_known = true;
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
        Ok(Grab { width: width as u32, height: height as u32, px })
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
        let r = self.steps(acts);
        // (an error the compositor sent comes with the next roundtrip; the device is made anew
        // then)
        let done = match self.input.as_mut() {
            Some((wl, _, _)) => wl.roundtrip(),
            None => Ok(()),
        };
        if r.is_err() || done.is_err() {
            self.input = None;
        }
        r.and(done)
    }

    /// Let go of the buttons this pressed and did not let go of (the session ends).
    pub fn let_go(&mut self) {
        if let (Some((wl, obj, _)), true) = (self.input.as_mut(), self.held != 0) {
            for n in 0..3u32 {
                if self.held & (1 << n) != 0 {
                    let _ = wl.request(*obj, 2, &[Arg::U(0x110 + n), Arg::U(0)]);
                }
            }
            let _ = wl.roundtrip();
        }
        self.held = 0;
    }

    fn steps(&mut self, acts: &[Act]) -> Result<(), String> {
        // (what was pressed stays known when a later step fails: let_go lets go of it)
        let mut held = self.held;
        let r = self.steps_with(acts, &mut held);
        self.held = held;
        r
    }

    fn steps_with(&mut self, acts: &[Act], held: &mut u8) -> Result<(), String> {
        let (ox, oy) = (self.origin.0 as f64, self.origin.1 as f64);
        let (wl, obj, v) = self.device()?;
        let to = |wl: &mut Wl, x: f64, y: f64| wl.request(obj, 9, &[Arg::F(x + ox), Arg::F(y + oy)]);
        // keyboard_keysym (version 6) or keyboard_key (version 4)
        let key = |wl: &mut Wl, sym: u32, code: Option<u32>, down: bool| -> Result<(), String> {
            if v >= 6 {
                wl.request(obj, 12, &[Arg::U(sym), Arg::U(down as u32)])
            } else if let (Some(c), true) = (code, v >= 4) {
                wl.request(obj, 10, &[Arg::U(c), Arg::U(down as u32)])
            } else {
                Err(String::from("this KWin types no such key (Plasma 6 or later types every one)"))
            }
        };
        for a in acts {
            match a {
                Act::Move { x, y } => to(wl, *x, *y)?,
                Act::Button { x, y, button, down, .. } => {
                    to(wl, *x, *y)?;
                    let bit = 1u8 << (*button).min(2);
                    if !*down && *held & bit == 0 {
                        continue;
                    }
                    wl.request(obj, 2, &[Arg::U(0x110 + (*button).min(2) as u32), Arg::U(*down as u32)])?;
                    if *down {
                        *held |= bit;
                    } else {
                        *held &= !bit;
                    }
                }
                Act::Wheel { x, y, dx, dy } => {
                    to(wl, *x, *y)?;
                    // (axis 0 vertical, downwards positive; 1 horizontal, to the right)
                    for (axis, n) in [(0u32, -keys::notches(*dy)), (1, keys::notches(*dx))] {
                        if n != 0 {
                            wl.request(obj, 3, &[Arg::U(axis), Arg::F(n as f64 * 15.0)])?;
                        }
                    }
                }
                Act::Key { key: name, mods } => {
                    let sym = keys::keysym(name).ok_or_else(|| format!("no such key: {}", name))?;
                    let m: Vec<(u32, u32)> = [(MOD_CTRL, keys::CONTROL_L, keys::EVDEV_CTRL), (MOD_SHIFT, keys::SHIFT_L, keys::EVDEV_SHIFT), (MOD_ALT, keys::ALT_L, keys::EVDEV_ALT), (MOD_SUPER, keys::SUPER_L, keys::EVDEV_SUPER)]
                        .iter()
                        .filter(|t| mods & t.0 != 0)
                        .map(|t| (t.1, t.2))
                        .collect();
                    for &(s, c) in &m {
                        key(wl, s, Some(c), true)?;
                    }
                    let code = keys::evdev(name);
                    let r = key(wl, sym, code, true).and_then(|_| key(wl, sym, code, false));
                    for &(s, c) in m.iter().rev() {
                        key(wl, s, Some(c), false)?;
                    }
                    r?;
                }
                Act::Text(t) => {
                    if v < 6 {
                        return Err(String::from("this KWin types no text (Plasma 6 with version 6 of fake input does): keys one by one work"));
                    }
                    for c in t.chars().filter(|&c| c != '\r') {
                        let sym = keys::char_keysym(c);
                        key(wl, sym, None, true)?;
                        key(wl, sym, None, false)?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// where the screens are, all together: x, y, width, height in the workspace's logical pixels
/// (what xdg-output says of each wl_output) -- for a KWin without CaptureWorkspace
fn screens() -> Result<(i32, i32, u32, u32), String> {
    let mut wl = Wl::connect()?;
    let (manager, _) = wl.bind("zxdg_output_manager_v1", 3).ok_or("this KWin tells no program where its screens are (xdg-output)")?;
    let mut xdg = Vec::new();
    for (output, _) in wl.bind_all("wl_output", 2)? {
        let id = wl.new_id();
        wl.request(manager, 1, &[Arg::U(id), Arg::U(output)])?;
        xdg.push(id);
    }
    wl.roundtrip()?;
    let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    for id in xdg {
        let (mut at, mut size) = (None, None);
        for (op, args) in wl.events(id) {
            let word = |i: usize| args.get(i * 4..i * 4 + 4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]));
            // logical_position (0), logical_size (1)
            match op {
                0 => at = word(0).zip(word(1)),
                1 => size = word(0).zip(word(1)),
                _ => {}
            }
        }
        if let (Some((x, y)), Some((w, h))) = (at, size) {
            if w > 0 && h > 0 {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x.saturating_add(w)), y1.max(y.saturating_add(h)));
            }
        }
    }
    if x0 >= x1 || y0 >= y1 {
        return Err(String::from("KWin names no screen"));
    }
    Ok((x0, y0, (x1 - x0) as u32, (y1 - y0) as u32))
}
