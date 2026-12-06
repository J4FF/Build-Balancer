// gnome -- GNOME on Wayland: the screen and its mouse and keyboard through Mutter's own remote
// desktop (org.gnome.Mutter.RemoteDesktop with a ScreenCast of the primary monitor, the way
// GNOME's own remote desktop does it): nothing to install, nothing for anyone to confirm, the
// screen-sharing sign shows in the top bar while it lasts
//
//   Gnome::open() -> Gnome      RemoteDesktop.CreateSession; ScreenCast.CreateSession tied to
//                               it (remote-desktop-session-id), RecordMonitor("" = the primary
//                               one, cursor-mode 1: the pointer in the picture); Start; the
//                               session's keyboard and pointer made at once (VoidSymbol, which
//                               types nothing, and a move by nothing: on a machine without its
//                               own the programs get them only then, and bind them a moment
//                               later -- a key or a click that came before would be lost, as
//                               the CI's window saw); the stream's PipeWireStreamAdded names
//                               the node pw.rs takes
//   Gnome::grab()               the newest picture of that stream
//   Gnome::input(acts)          NotifyPointerMotionAbsolute (the stream's pixels),
//                               NotifyPointerButton (evdev codes), NotifyPointerAxisDiscrete
//                               (notches), NotifyKeyboardKeysym (Mutter finds the key and its
//                               shift level in the layout in use).  Text: the keysym the
//                               layouts GNOME gives its programs have for each character
//                               (xkb.rs) -- one none of them has is an error before a key goes;
//                               one only another layout than the one in use has, Mutter leaves
//                               out and says nothing of it
//
// The session lives as long as this program's connection to the bus: dropped, Mutter ends it
// and lets go of whatever it held down.  Whoever sits at the machine can end it, too (the
// sign's "Stop"), also while it starts: stopped() is true then (open() says STOPPED), and
// desk/ makes no new one until the view is over.  Only Mutter's own signals count (their
// sender is checked).  Mutter ends the stream before it says Closed: a picture or a start
// that failed waits CLOSED_MS for it, and one that comes is the Stop, not the error.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::dbus::{dict, Bus, Msg, V};
use super::wl::Wl;
use super::{keys, pw, xkb};
use crate::screen::Grab;
use crate::sys::{Act, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER};

const RD: &str = "org.gnome.Mutter.RemoteDesktop";
const RD_SESSION: &str = "org.gnome.Mutter.RemoteDesktop.Session";
const SC: &str = "org.gnome.Mutter.ScreenCast";

pub struct Gnome {
    bus: Bus,
    /// the connection Mutter's signals come from
    mutter: String,
    session: String,
    stream: String,
    capture: pw::Capture,
    /// the buttons this session pressed (bit n: button n), so that a release of one it did not
    /// press -- Mutter answers that with an error -- is not sent
    held: u8,
    /// of those, the ones whose press Mutter did not confirm (it may have pressed them or not:
    /// their release is sent, and an error of it is no error)
    unsure: u8,
    /// whether GNOME ended the session (its Closed signal: someone at the machine stopped it)
    closed: bool,
}

/// what grab and input say once whoever sits at the machine ended the sharing
pub const STOPPED: &str = "whoever sits at this machine stopped the sharing of its screen (GNOME's sign in the top bar): the live view shares it again when it is opened anew";

/// how long a picture or a start that failed waits for GNOME's Closed
const CLOSED_MS: u64 = 1_000;

/// the keysym that types nothing (X11's VoidSymbol)
const VOID_SYMBOL: u32 = 0x00ff_ffff;

/// Whether Mutter (`mutter`) said Closed of `session`, or says it within `ms` (the signals
/// before it are read, too).
fn closed_within(bus: &mut Bus, mutter: &str, session: &str, ms: u64) -> bool {
    let end = bb_core::util::tick_ms() + ms;
    loop {
        let left = end.saturating_sub(bb_core::util::tick_ms());
        match bus.signal(left) {
            Ok(Some(m)) if m.member == "Closed" && m.path == session && m.sender == mutter => return true,
            Ok(Some(_)) => {}
            _ => return false,
        }
    }
}

/// whether this is GNOME on Wayland (Mutter's remote desktop is on the bus)
pub fn here(bus: &mut Bus) -> Result<bool, String> {
    Ok(bus.has_owner(RD)? && bus.has_owner(SC)?)
}

impl Gnome {
    pub fn open(mut bus: Bus) -> Result<Gnome, String> {
        let (mutter, caster) = (bus.owner(RD)?, bus.owner(SC)?);
        let first = |m: Msg| m.body.into_iter().next().and_then(|v| v.str().map(String::from)).ok_or_else(|| String::from("GNOME answered without a session"));
        let session = first(bus.call(RD, "/org/gnome/Mutter/RemoteDesktop", RD, "CreateSession", &[], &[]).map_err(|e| format!("GNOME's remote desktop refused a session: {}", e))?)?;
        let id = bus.prop(RD, &session, RD_SESSION, "SessionId")?.str().map(String::from).ok_or("GNOME's session has no id")?;
        let cast = first(bus.call(SC, "/org/gnome/Mutter/ScreenCast", SC, "CreateSession", &[dict(&[("remote-desktop-session-id", V::S(id))])], &[])?)?;
        let stream = first(bus.call(SC, &cast, "org.gnome.Mutter.ScreenCast.Session", "RecordMonitor", &[V::S(String::new()), dict(&[("cursor-mode", V::U(1))])], &[])?)?;
        bus.add_match(&format!("type='signal',sender='{}',interface='org.gnome.Mutter.ScreenCast.Stream',member='PipeWireStreamAdded',path='{}'", caster, stream))?;
        bus.add_match(&format!("type='signal',sender='{}',interface='{}',member='Closed',path='{}'", mutter, RD_SESSION, session))?;
        // (a Stop at the machine that came with an error of the start is the stop, not the
        // error: no new session until the view is over)
        if let Err(e) = bus.call(RD, &session, RD_SESSION, "Start", &[], &[]) {
            return Err(if closed_within(&mut bus, &mutter, &session, CLOSED_MS) { String::from(STOPPED) } else { format!("GNOME's remote desktop did not start: {}", e) });
        }
        // (the keyboard and the pointer now, while the picture's stream comes: no layout has
        // VoidSymbol, so Mutter types nothing for it -- it notes that it found no key -- and a
        // key mapped to it is let go of again; a move by nothing moves nothing)
        for down in [true, false] {
            let _ = bus.call(RD, &session, RD_SESSION, "NotifyKeyboardKeysym", &[V::U(VOID_SYMBOL), V::B(down)], &[]);
        }
        let _ = bus.call(RD, &session, RD_SESSION, "NotifyPointerMotionRelative", &[V::D(0.0), V::D(0.0)], &[]);
        let end = bb_core::util::tick_ms() + 5_000;
        let node = loop {
            let left = end.saturating_sub(bb_core::util::tick_ms());
            let Some(m) = bus.signal(left)? else { return Err(String::from("GNOME started no picture of the screen")) };
            // (stopped while it starts: as later, no new one until the view is over)
            if m.member == "Closed" && m.path == session && m.sender == mutter {
                return Err(String::from(STOPPED));
            }
            if m.member == "PipeWireStreamAdded" && m.path == stream && m.sender == caster {
                break m.body.first().and_then(|v| v.u32()).ok_or("GNOME named no stream of the screen")?;
            }
        };
        let capture = match pw::start(node) {
            Ok(c) => c,
            Err(e) => return Err(if closed_within(&mut bus, &mutter, &session, CLOSED_MS) { String::from(STOPPED) } else { e }),
        };
        Ok(Gnome { bus, mutter, session, stream, capture, held: 0, unsure: 0, closed: false })
    }

    /// Read what GNOME said meanwhile -> Err once it ended the session.
    fn check(&mut self) -> Result<(), String> {
        let signals = self.bus.drain()?;
        if signals.iter().any(|m| m.member == "Closed" && m.path == self.session && m.sender == self.mutter) {
            self.closed = true;
        }
        if self.closed { Err(String::from(STOPPED)) } else { Ok(()) }
    }

    pub fn grab(&mut self) -> Result<Grab, String> {
        self.check()?;
        self.capture.latest(5_000).map_err(|e| {
            // (the stream ends with the session, and the Closed signal comes after it: waited
            // for a moment)
            if !self.closed && closed_within(&mut self.bus, &self.mutter, &self.session, CLOSED_MS) {
                self.closed = true;
            }
            if self.closed { String::from(STOPPED) } else { e }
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

    /// The keysyms that type `t`, each as the layouts GNOME gives its programs have it -> Err
    /// for a character none of them has (nothing is typed then).  Layouts that cannot be read:
    /// the keysyms as they are.
    fn text_keysyms(t: &str) -> Result<Vec<u32>, String> {
        let keymap = Wl::connect().and_then(|mut wl| xkb::Keymap::read(&mut wl)).ok();
        t.chars()
            .filter(|&c| c != '\r')
            .map(|c| {
                let syms = keys::char_keysyms(c);
                match &keymap {
                    None => Ok(syms[0]),
                    Some(k) => syms.into_iter().filter(|&s| s != 0).find(|&s| k.has(s)).ok_or_else(|| format!("the keyboard layouts of this desktop have no {:?}, and GNOME types only what they have", c)),
                }
            })
            .collect()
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
                    if *down {
                        // (held before it is sent: a press whose answer is lost is let go of)
                        self.held |= bit;
                        let r = self.notify("NotifyPointerButton", &[V::I(code), V::B(true)]);
                        if r.is_err() {
                            self.unsure |= bit;
                        } else {
                            self.unsure &= !bit;
                        }
                        r?;
                    } else {
                        let r = self.notify("NotifyPointerButton", &[V::I(code), V::B(false)]);
                        // (a press Mutter may not have taken: an error Mutter itself sent is its
                        // answer that the button is not pressed -- it refuses a release only of
                        // a session that pressed nothing, or that is not started or not this
                        // program's; one that did not come, came from the bus, or never went,
                        // is an error)
                        let refused = self.unsure & bit != 0 && r.as_ref().is_err_and(|e| self.bus.answered_by(e, &self.mutter));
                        if r.is_ok() || refused {
                            self.held &= !bit;
                            self.unsure &= !bit;
                        }
                        if !refused {
                            r?;
                        }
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
                    let wanted: Vec<u32> = [(MOD_CTRL, keys::CONTROL_L), (MOD_SHIFT, keys::SHIFT_L), (MOD_ALT, keys::ALT_L), (MOD_SUPER, keys::SUPER_L)].iter().filter(|m| mods & m.0 != 0).map(|m| m.1).collect();
                    // (the modifiers pressed are let go of whatever fails, the last first)
                    let mut pressed = Vec::new();
                    let mut r = Ok(());
                    for &m in &wanted {
                        r = self.key(m, true);
                        if r.is_err() {
                            break;
                        }
                        pressed.push(m);
                    }
                    if r.is_ok() {
                        r = self.key(sym, true).and_then(|_| self.key(sym, false));
                    }
                    for &m in pressed.iter().rev() {
                        let up = self.key(m, false);
                        if r.is_ok() {
                            r = up;
                        }
                    }
                    r?;
                }
                Act::Text(t) => {
                    for sym in Self::text_keysyms(t)? {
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
