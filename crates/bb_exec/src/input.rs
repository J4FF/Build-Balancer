// input -- this machine's mouse and keyboard, used from the main machine (the live view)
//
//   acts(&[Input], picture) -> the steps they are, checked (sys::Act); text in parts of
//                            TEXT_PART characters, so that no one step takes long
//   deliver(&[Act], picture) do them: places are pixels of `picture` (width, height), the
//                            size of the screen's picture as screen.rs takes it
//   send(&[Input], picture)  both
//
//   Windows  SendInput (sys.rs), in the screen's own pixels.  The lock screen, the prompt of
//            the user account control and the windows of programs run as administrator take
//            nothing from a program that is not; a system service has no screen.
//   macOS    Quartz events (sys.rs).  The program needs the right "Accessibility" (System
//            Settings, Privacy & Security), which the system asks whoever sits there for once.
//   Linux    what the desktop has itself (desk/): GNOME's remote desktop on Wayland, KWin's
//            fake input on KDE, XTEST on X11 desktops -- on the display this program was
//            started in, as screen.rs.  Other Wayland compositors, and those of them that gave
//            no session just now (not after GNOME's "Stop"): ydotool (its service ydotoold has
//            to run, and the pointer lands where it should only with the display at 100 % and
//            no pointer acceleration: ydotool moves it by relative steps) or xdotool on X11.
//            A button one of them pressed is let go of through it, too: a session of the
//            desktop's own made meanwhile did not press it, and would pass its release over.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use bb_core::proto::{self, Input};

pub use crate::screen::Place;
pub use crate::sys::Act;
use crate::sys::{MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER};

/// the most text one Input may type
const TEXT_MAX: usize = proto::INPUT_TEXT_MAX;
/// text is typed in steps of this many characters at most (a tool on Linux types one in a
/// second or two)
const TEXT_PART: usize = 64;
/// the most clicks in a row one Input may make
const CLICKS_MAX: u32 = 3;

/// The steps `events` are, places mapped from each one's picture size onto `pic` -> why not
/// when one of them is not understood.
pub fn acts(events: &[Input], pic: (u32, u32)) -> Result<Vec<Act>, String> {
    let mut out = Vec::new();
    for e in events {
        // (w, h 0: the screen's own pixels, as in a full picture; reckoned in i64, which holds
        // every u32)
        let (sw, sh) = (if e.w == 0 { pic.0 } else { e.w }.max(1) as i64, if e.h == 0 { pic.1 } else { e.h }.max(1) as i64);
        let x = (e.x as i64).clamp(0, sw - 1) as f64 * pic.0 as f64 / sw as f64;
        let y = (e.y as i64).clamp(0, sh - 1) as f64 * pic.1 as f64 / sh as f64;
        let button = match e.button.as_str() {
            "" | "left" => 0,
            "right" => 1,
            "middle" => 2,
            other => return Err(format!("no such mouse button: {}", other)),
        };
        let count = e.count.clamp(1, CLICKS_MAX);
        match e.kind.as_str() {
            "move" => out.push(Act::Move { x, y }),
            "down" | "up" => out.push(Act::Button { x, y, button, down: e.kind == "down", count }),
            "click" => {
                for n in 1..=count {
                    out.push(Act::Button { x, y, button, down: true, count: n });
                    out.push(Act::Button { x, y, button, down: false, count: n });
                }
            }
            "wheel" => out.push(Act::Wheel { x, y, dx: e.dx.clamp(-12_000, 12_000), dy: e.dy.clamp(-12_000, 12_000) }),
            "key" => {
                let key = e.key.to_ascii_lowercase();
                if !proto::key_known(&key) {
                    return Err(format!("no such key: {} (one of {}, a letter or a digit)", e.key, proto::KEYS.join(", ")));
                }
                let mut mods = 0u8;
                for m in &e.mods {
                    mods |= match m.to_ascii_lowercase().as_str() {
                        "ctrl" | "control" => MOD_CTRL,
                        "shift" => MOD_SHIFT,
                        "alt" | "option" => MOD_ALT,
                        "super" | "win" | "cmd" | "command" | "meta" => MOD_SUPER,
                        other => return Err(format!("no such modifier: {} (ctrl, shift, alt, super)", other)),
                    };
                }
                out.push(Act::Key { key, mods });
            }
            "text" => {
                if e.text.chars().count() > TEXT_MAX {
                    return Err(format!("at most {} characters are typed at once", TEXT_MAX));
                }
                let chars: Vec<char> = e.text.chars().collect();
                out.extend(chars.chunks(TEXT_PART).map(|part| Act::Text(part.iter().collect())));
            }
            other => return Err(format!("no such input: {} (move, down, up, click, wheel, key, text)", other)),
        }
    }
    Ok(out)
}

/// Do what `events` say with this machine's mouse and keyboard; places are pixels of a
/// picture of `pic` (width, height) as screen.rs takes it.
pub fn send(events: &[Input], pic: (u32, u32)) -> Result<(), String> {
    deliver(&acts(events, pic)?, pic, Place::default())
}

/// Do the steps `acts` with this machine's mouse and keyboard; places are pixels of a
/// picture of `pic` (width, height) as screen.rs takes it, which lies at `place` (that of the
/// live view's picture they were made on: screen::grab_screen; a full picture: the default).
pub fn deliver(acts: &[Act], pic: (u32, u32), place: Place) -> Result<(), String> {
    if acts.is_empty() {
        return Ok(());
    }
    #[cfg(bb_fake_desk)]
    if let Some(d) = crate::fake::dir() {
        return crate::fake::input(&d, acts);
    }
    // (a picture of one screen of several: its places lie in the picture of all of them)
    let shifted: Vec<Act>;
    let (acts, pic) = match place.full {
        (w, h) if w > 0 && h > 0 => {
            let (dx, dy) = (place.x as f64, place.y as f64);
            shifted = acts
                .iter()
                .map(|a| match a.clone() {
                    Act::Move { x, y } => Act::Move { x: x + dx, y: y + dy },
                    Act::Button { x, y, button, down, count } => Act::Button { x: x + dx, y: y + dy, button, down, count },
                    Act::Wheel { x, y, dx: wx, dy: wy } => Act::Wheel { x: x + dx, y: y + dy, dx: wx, dy: wy },
                    other => other,
                })
                .collect();
            (&shifted[..], (w, h))
        }
        _ => (acts, pic),
    };
    #[cfg(target_os = "linux")]
    {
        let _ = pic;
        // (a release of a button the tools pressed goes through them: step by step then, each
        // through the way that pressed what it lets go of)
        if acts.iter().any(linux::tools_pressed) {
            for a in acts {
                let one = core::slice::from_ref(a);
                if linux::tools_pressed(a) {
                    linux::send(one)?;
                } else {
                    match crate::desk::input(one) {
                        Some(r) => r?,
                        None => linux::send(one)?,
                    }
                }
            }
            return Ok(());
        }
        match crate::desk::input(acts) {
            Some(r) => r,
            None => linux::send(acts),
        }
    }
    #[cfg(not(target_os = "linux"))]
    crate::sys::input(acts, pic, place.display)
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::tools::run_brief;

    /// how long one call of a tool may take
    const TOOL_MS: u64 = 10_000;

    /// the buttons a tool pressed and did not let go of (bit n: button n)
    static TOOL_HELD: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

    /// whether `a` lets go of a button a tool pressed
    pub fn tools_pressed(a: &Act) -> bool {
        matches!(a, Act::Button { down: false, button, .. } if TOOL_HELD.load(core::sync::atomic::Ordering::Relaxed) & (1 << (*button).min(2)) != 0)
    }

    pub fn send(acts: &[Act]) -> Result<(), String> {
        // (a desktop with a way of its own that gave no session just now: said, too)
        let why = crate::desk::why_not();
        tools(acts, why.is_some()).map_err(|e| match why {
            Some(w) => format!("{} -- and {}", w, e),
            None => e,
        })
    }

    /// the steps through ydotool or xdotool (`own`: the desktop has a way of its own, which
    /// failed)
    fn tools(acts: &[Act], own: bool) -> Result<(), String> {
        let wayland = plat::env("WAYLAND_DISPLAY").is_some_and(|d| !d.is_empty());
        let x11 = plat::env("DISPLAY").is_some_and(|d| !d.is_empty());
        if !wayland && !x11 {
            return Err(String::from("this worker has no display (DISPLAY, WAYLAND_DISPLAY): it runs as a service or was started over ssh -- the app in the background has the screen of whoever is logged in"));
        }
        let has = |tool: &str| plat::process::find(tool).is_some();
        // (on Wayland xdotool only reaches the windows of X11 programs: ydotool first; X11
        // desktops have their way of their own, desk/x11.rs, before)
        let tool = if wayland && has("ydotool") {
            "ydotool"
        } else if x11 && has("xdotool") {
            "xdotool"
        } else {
            return Err(String::from(if own {
                "no program for the mouse and keyboard is installed"
            } else if wayland {
                "this desktop has no way of its own for the mouse and keyboard from elsewhere, and no program for them is installed: ydotool (its service ydotoold has to run)"
            } else {
                "no program for the mouse and keyboard is installed: xdotool"
            }));
        };
        use core::sync::atomic::Ordering::Relaxed;
        for a in acts {
            // (a button counts as the tool's before its press goes, and until its release went)
            let button = match a {
                Act::Button { button, down, .. } => Some((1u8 << (*button).min(2), *down)),
                _ => None,
            };
            if let Some((bit, true)) = button {
                TOOL_HELD.fetch_or(bit, Relaxed);
            }
            for args in if tool == "xdotool" { xdotool(a) } else { ydotool(a)? } {
                let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
                match run_brief(tool, &refs, TOOL_MS) {
                    Some((0, _)) => {}
                    Some((code, out)) => return Err(format!("{} failed ({}{}{})", tool, code, if out.trim().is_empty() { "" } else { ": " }, out.trim().lines().next().unwrap_or(""))),
                    None => return Err(format!("{} did not answer", tool)),
                }
            }
            if let Some((bit, false)) = button {
                TOOL_HELD.fetch_and(!bit, Relaxed);
            }
        }
        Ok(())
    }

    fn s(v: impl core::fmt::Display) -> String {
        format!("{}", v)
    }

    /// the calls of xdotool a step is
    fn xdotool(a: &Act) -> Vec<Vec<String>> {
        let to = |x: f64, y: f64| alloc::vec![s("mousemove"), s(x as i32), s(y as i32)];
        // xdotool's buttons: 1 left, 2 middle, 3 right; 4 / 5 the wheel up / down, 6 / 7 left / right
        let button = |b: u8| s(match b {
            1 => 3,
            2 => 2,
            _ => 1,
        });
        match a {
            Act::Move { x, y } => alloc::vec![to(*x, *y)],
            Act::Button { x, y, button: b, down, .. } => {
                let mut v = to(*x, *y);
                v.extend([s(if *down { "mousedown" } else { "mouseup" }), button(*b)]);
                alloc::vec![v]
            }
            Act::Wheel { x, y, dx, dy } => {
                let mut v = to(*x, *y);
                for (d, pos, neg) in [(*dy, 4, 5), (*dx, 7, 6)] {
                    if d != 0 {
                        v.extend([s("click"), s("--repeat"), s(notches(d)), s(if d > 0 { pos } else { neg })]);
                    }
                }
                alloc::vec![v]
            }
            Act::Key { key, mods } => {
                let mut combo: Vec<&str> = [(MOD_CTRL, "ctrl"), (MOD_SHIFT, "shift"), (MOD_ALT, "alt"), (MOD_SUPER, "super")].iter().filter(|m| mods & m.0 != 0).map(|m| m.1).collect();
                let sym = keysym(key);
                combo.push(&sym);
                alloc::vec![alloc::vec![s("key"), combo.join("+")]]
            }
            Act::Text(t) => alloc::vec![alloc::vec![s("type"), s("--delay"), s(12), s("--"), t.clone()]],
        }
    }

    /// X11's name of a key
    fn keysym(key: &str) -> String {
        if let Some(n) = key.strip_prefix('f').filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
            return format!("F{}", n);
        }
        s(match key {
            "enter" => "Return",
            "tab" => "Tab",
            "escape" => "Escape",
            "backspace" => "BackSpace",
            "delete" => "Delete",
            "insert" => "Insert",
            "space" => "space",
            "up" => "Up",
            "down" => "Down",
            "left" => "Left",
            "right" => "Right",
            "home" => "Home",
            "end" => "End",
            "pageup" => "Prior",
            "pagedown" => "Next",
            "menu" => "Menu",
            other => other,
        })
    }

    /// Whether ydotool's command `cmd` knows `option` (its help lists it) -- asked once.
    /// ydotool 1.0.0 and 1.0.1 turn no wheel and read every backslash in text as it is; 1.0.4
    /// has `mousemove --wheel` and `type --escape`, which is on unless switched off.
    /// A help that did not come is no answer: the step is not taken then (text without
    /// `--escape=0` would turn a backslash and an n in it into Enter on 1.0.4), and it is
    /// asked again next time.
    fn ydotool_has(known: &core::sync::atomic::AtomicU8, cmd: &str, option: &str) -> Result<bool, String> {
        use core::sync::atomic::Ordering::Relaxed;
        match known.load(Relaxed) {
            1 => Ok(true),
            2 => Ok(false),
            _ => match run_brief("ydotool", &[cmd, "--help"], TOOL_MS) {
                Some((0, out)) => {
                    let has = out.contains(option);
                    known.store(if has { 1 } else { 2 }, Relaxed);
                    Ok(has)
                }
                Some((code, out)) => Err(format!("ydotool did not say what it can ({}{}{}): is its service ydotoold running?", code, if out.trim().is_empty() { "" } else { ": " }, out.trim().lines().next().unwrap_or(""))),
                None => Err(String::from("ydotool did not answer: is its service ydotoold running?")),
            },
        }
    }
    static WHEEL: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
    static ESCAPE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

    /// the calls of ydotool (1.0 on) a step is
    fn ydotool(a: &Act) -> Result<Vec<Vec<String>>, String> {
        // (X and Y after "--": the form every 1.0 takes)
        let to = |x: f64, y: f64| alloc::vec![s("mousemove"), s("--absolute"), s("--"), s(x as i32), s(y as i32)];
        // ydotool's buttons: 0 left, 1 right, 2 middle; 0x40 down, 0x80 up
        Ok(match a {
            Act::Move { x, y } => alloc::vec![to(*x, *y)],
            Act::Button { x, y, button, down, .. } => {
                let code = (*button).min(2) as u32 | if *down { 0x40 } else { 0x80 };
                alloc::vec![to(*x, *y), alloc::vec![s("click"), format!("0x{:02X}", code)]]
            }
            Act::Wheel { x, y, dx, dy } => {
                if !ydotool_has(&WHEEL, "mousemove", "--wheel")? {
                    return Err(String::from("this ydotool turns no wheel: version 1.0.4 or later can (and its service ydotoold has to run)"));
                }
                let step = |d: i32| if d == 0 { 0 } else { d.signum() * notches(d) as i32 };
                alloc::vec![to(*x, *y), alloc::vec![s("mousemove"), s("--wheel"), s("--"), s(step(*dx)), s(step(*dy))]]
            }
            Act::Key { key, mods } => {
                let held: Vec<u32> = [(MOD_CTRL, 29), (MOD_SHIFT, 42), (MOD_ALT, 56), (MOD_SUPER, 125)].iter().filter(|m| mods & m.0 != 0).map(|m| m.1).collect();
                let Some(code) = evdev(key) else { return Ok(Vec::new()) };
                let mut v = alloc::vec![s("key")];
                v.extend(held.iter().map(|c| format!("{}:1", c)));
                v.extend([format!("{}:1", code), format!("{}:0", code)]);
                v.extend(held.iter().rev().map(|c| format!("{}:0", c)));
                alloc::vec![v]
            }
            Act::Text(t) => {
                // (1.0.4: 12 ms a key instead of 40, and "C:\new" typed as it is, not with a
                // new line; before: 24 ms a key, and no escapes)
                let mut v = alloc::vec![s("type")];
                if ydotool_has(&ESCAPE, "type", "--escape")? {
                    v.extend([s("--key-delay=6"), s("--key-hold=6"), s("--escape=0")]);
                }
                v.extend([s("--"), t.clone()]);
                alloc::vec![v]
            }
        })
    }

    /// a key's code in Linux's input layer (linux/input-event-codes.h)
    fn evdev(key: &str) -> Option<u32> {
        const LETTERS: [u32; 26] = [30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44];
        let b = key.as_bytes();
        if b.len() == 1 && b[0].is_ascii_lowercase() {
            return Some(LETTERS[(b[0] - b'a') as usize]);
        }
        if b.len() == 1 && b[0].is_ascii_digit() {
            return Some(if b[0] == b'0' { 11 } else { (b[0] - b'0') as u32 + 1 });
        }
        if let Some(n) = key.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()).filter(|n| (1..=12).contains(n)) {
            return Some(match n {
                11 => 87,
                12 => 88,
                n => 58 + n,
            });
        }
        Some(match key {
            "enter" => 28,
            "tab" => 15,
            "escape" => 1,
            "backspace" => 14,
            "delete" => 111,
            "insert" => 110,
            "space" => 57,
            "up" => 103,
            "down" => 108,
            "left" => 105,
            "right" => 106,
            "home" => 102,
            "end" => 107,
            "pageup" => 104,
            "pagedown" => 109,
            "menu" => 127,
            _ => return None,
        })
    }

    /// whole notches of the wheel, one at least
    fn notches(d: i32) -> u32 {
        (d.unsigned_abs() / 120).max(1)
    }
}
