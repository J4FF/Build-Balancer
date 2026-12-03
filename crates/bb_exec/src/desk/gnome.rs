// gnome -- GNOME on Wayland: the screen and its mouse and keyboard through Mutter's own remote
// desktop (org.gnome.Mutter.RemoteDesktop with a ScreenCast of the primary monitor, the way
// GNOME's own remote desktop does it): nothing to install, nothing for anyone to confirm, the
// screen-sharing sign shows in the top bar while it lasts
//
//   Gnome::open() -> Gnome      RemoteDesktop.CreateSession; ScreenCast.CreateSession tied to
//                               it (remote-desktop-session-id), RecordMonitor("" = the primary
//                               one, cursor-mode 1: the pointer in the picture); Start; the
//                               stream's PipeWireStreamAdded names the node pw.rs takes
//   Gnome::grab()               the newest picture of that stream
//   Gnome::input(acts)          NotifyPointerMotionAbsolute (the stream's pixels),
//                               NotifyPointerButton (evdev codes), NotifyPointerAxisDiscrete
//                               (notches), NotifyKeyboardKeysym (Mutter finds the key and its
//                               shift level in the layout in use; a character the layout has
//                               not it leaves out, and says nothing of it)
//
// The session lives as long as this program's connection to the bus: dropped, Mutter ends it
// and lets go of whatever it held down.  Whoever sits at the machine can end it, too (the
// sign's "Stop"): stopped() is true then, and desk/ makes no new one until the view is over.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::dbus::{dict, Bus, V};
use super::{keys, pw};
use crate::screen::Grab;
use crate::sys::{Act, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER};

const RD: &str = "org.gnome.Mutter.RemoteDesktop";
const RD_SESSION: &str = "org.gnome.Mutter.RemoteDesktop.Session";
const SC: &str = "org.gnome.Mutter.ScreenCast";

pub struct Gnome {
    bus: Bus,
    session: String,
    stream: String,
    capture: pw::Capture,
    /// the buttons this session pressed (bit n: button n), so that a release of one it did not
    /// press -- Mutter answers that with an error -- is no error
    held: u8,
    /// whether GNOME ended the session (its Closed signal: someone at the machine stopped it)
    closed: bool,
}

/// what grab and input say once whoever sits at the machine ended the sharing
const STOPPED: &str = "whoever sits at this machine stopped the sharing of its screen (GNOME's sign in the top bar): the live view shares it again when it is opened anew";

/// whether this is GNOME on Wayland (Mutter's remote desktop is on the bus)
pub fn here(bus: &mut Bus) -> bool {
    bus.has_owner(RD) && bus.has_owner(SC)
}

impl Gnome {
    pub fn open(mut bus: Bus) -> Result<Gnome, String> {
        let first = |m: super::dbus::Msg| m.body.into_iter().next().and_then(|v| v.str().map(String::from)).ok_or_else(|| String::from("GNOME answered without a session"));
        let session = first(bus.call(RD, "/org/gnome/Mutter/RemoteDesktop", RD, "CreateSession", &[], &[]).map_err(|e| format!("GNOME's remote desktop refused a session: {}", e))?)?;
        let id = bus.prop(RD, &session, RD_SESSION, "SessionId")?.str().map(String::from).ok_or("GNOME's session has no id")?;
        let cast = first(bus.call(SC, "/org/gnome/Mutter/ScreenCast", SC, "CreateSession", &[dict(&[("remote-desktop-session-id", V::S(id))])], &[])?)?;
        let stream = first(bus.call(SC, &cast, "org.gnome.Mutter.ScreenCast.Session", "RecordMonitor", &[V::S(String::new()), dict(&[("cursor-mode", V::U(1))])], &[])?)?;
        bus.add_match(&format!("type='signal',interface='org.gnome.Mutter.ScreenCast.Stream',member='PipeWireStreamAdded',path='{}'", stream))?;
        bus.add_match(&format!("type='signal',interface='{}',member='Closed',path='{}'", RD_SESSION, session))?;
        bus.call(RD, &session, RD_SESSION, "Start", &[], &[]).map_err(|e| format!("GNOME's remote desktop did not start: {}", e))?;
        let end = bb_core::util::tick_ms() + 5_000;
        let node = loop {
            let left = end.saturating_sub(bb_core::util::tick_ms());
            let Some(m) = bus.signal(left)? else { return Err(String::from("GNOME started no picture of the screen")) };
            if m.member == "PipeWireStreamAdded" && m.path == stream {
                break m.body.first().and_then(|v| v.u32()).ok_or("GNOME named no stream of the screen")?;
            }
        };
        let capture = pw::start(node)?;
        Ok(Gnome { bus, session, stream, capture, held: 0, closed: false })
    }

    /// Read what GNOME said meanwhile -> Err once it ended the session.
    fn check(&mut self) -> Result<(), String> {
        let signals = self.bus.drain()?;
        if signals.iter().any(|m| m.member == "Closed" && m.path == self.session) {
            self.closed = true;
        }
        if self.closed { Err(String::from(STOPPED)) } else { Ok(()) }
    }

    pub fn grab(&mut self) -> Result<Grab, String> {
        self.check()?;
        self.capture.latest(5_000).map_err(|e| {
            // (the stream ends with the session: the Closed signal may come just after)
            if self.check().is_err() { String::from(STOPPED) } else { e }
        })
    }

    /// whether GNOME ended the session (not this program)
    pub fn stopped(&self) -> bool {
        self.closed
    }

    fn notify(&mut self, member: &str, args: &[V]) -> Result<(), String> {
        let (session, bus) = (self.session.clone(), &mut self.bus);
        bus.call(RD, &session, RD_SESSION, member, args, &[]).map(|_| ())
    }

    fn key(&mut self, sym: u32, down: bool) -> Result<(), String> {
        self.notify("NotifyKeyboardKeysym", &[V::U(sym), V::B(down)])
    }

    pub fn input(&mut self, acts: &[Act]) -> Result<(), String> {
        self.check()?;
        for a in acts {
            match a {
                Act::Move { x, y } => self.to(*x, *y)?,
                Act::Button { x, y, button, down, .. } => {
                    self.to(*x, *y)?;
                    let bit = 1u8 << (*button).min(2);
                    if !*down && self.held & bit == 0 {
                        continue;
                    }
                    // evdev: BTN_LEFT, BTN_RIGHT, BTN_MIDDLE
                    let code = 0x110 + [0, 1, 2][(*button).min(2) as usize];
                    self.notify("NotifyPointerButton", &[V::I(code), V::B(*down)])?;
                    if *down {
                        self.held |= bit;
                    } else {
                        self.held &= !bit;
                    }
                }
                Act::Wheel { x, y, dx, dy } => {
                    self.to(*x, *y)?;
                    // (axis 0 vertical, steps downwards positive; 1 horizontal, to the right)
                    for (axis, steps) in [(0u32, -keys::notches(*dy)), (1, keys::notches(*dx))] {
                        if steps != 0 {
                            self.notify("NotifyPointerAxisDiscrete", &[V::U(axis), V::I(steps)])?;
                        }
                    }
                }
                Act::Key { key, mods } => {
                    let sym = keys::keysym(key).ok_or_else(|| format!("no such key: {}", key))?;
                    let held: Vec<u32> = [(MOD_CTRL, keys::CONTROL_L), (MOD_SHIFT, keys::SHIFT_L), (MOD_ALT, keys::ALT_L), (MOD_SUPER, keys::SUPER_L)].iter().filter(|m| mods & m.0 != 0).map(|m| m.1).collect();
                    for &m in &held {
                        self.key(m, true)?;
                    }
                    let r = self.key(sym, true).and_then(|_| self.key(sym, false));
                    for &m in held.iter().rev() {
                        self.key(m, false)?;
                    }
                    r?;
                }
                Act::Text(t) => {
                    for c in t.chars().filter(|&c| c != '\r') {
                        let sym = keys::char_keysym(c);
                        self.key(sym, true)?;
                        self.key(sym, false)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn to(&mut self, x: f64, y: f64) -> Result<(), String> {
        let stream = self.stream.clone();
        self.notify("NotifyPointerMotionAbsolute", &[V::S(stream), V::D(x), V::D(y)])
    }
}

impl Drop for Gnome {
    fn drop(&mut self) {
        if !self.closed {
            let session = self.session.clone();
            let _ = self.bus.call(RD, &session, RD_SESSION, "Stop", &[], &[]);
        }
    }
}
