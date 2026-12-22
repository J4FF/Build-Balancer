// desk -- the screen and its mouse and keyboard on Linux, through what the desktop itself has:
// no program needs to be installed for it
//
//   grab() -> Option<Grab>        a picture of the screen (None: no way of its own here, or
//                                 one that gave no session just now -- the tools of screen.rs
//                                 are tried then, and why_not() says why beside what they say)
//   input(acts) -> Option<()>     the mouse and keyboard (None: as grab)
//   release()                     the desktop's session ends (the live view is over)
//   close()                       the session of a single picture ends
//   desktop_files()               what this leaves on the machine (cleanup.rs)
//   clip::                        the desktop's clipboard (clip.rs), on a connection of its own
//
//   GNOME on Wayland   Mutter's remote desktop and screen cast (gnome.rs; the pictures by
//                      PipeWire's own protocol, pw.rs)
//   KDE on Wayland     KWin's ScreenShot2 and fake input (kde.rs, wl.rs)
//   X11 desktops       the X protocol: GetImage, XTEST (x11.rs)
//   other Wayland compositors (sway, Hyprland ...): none of these -- grim / ydotool then
//
// One session at a time, kept between the calls of a live view (making one takes a moment and
// shows GNOME's sharing sign anew).  A picture that fails drops it (the buttons it pressed let
// go; those whose release is not confirmed the next session takes over and lets go of), and
// the next call makes a new one -- unless whoever sits at the machine ended it
// (GNOME's "Stop", also while it starts): then none until release(), the end of the view, and
// no tool either.  A failed step of the mouse and keyboard keeps it, unless the desktop's
// session is gone with it.  A desktop that gave no session, or whose session failed, is asked
// again after RETRY_MS (on GNOME every try shows the sharing sign for a moment); the system's
// tools are tried meanwhile.
// unix.rs holds the system calls, dbus.rs the session bus, keys.rs the names of keys, xkb.rs
// the keyboard layout a Wayland desktop gives its programs.

pub mod clip;
pub mod dbus;
pub mod gnome;
pub mod keys;
pub mod kde;
pub mod pw;
pub mod unix;
pub mod wl;
pub mod x11;
pub mod xkb;

use alloc::string::String;
use alloc::vec::Vec;

use plat::sync::Mutex;

use crate::screen::Grab;
use crate::sys::Act;

enum Desk {
    Gnome(gnome::Gnome),
    Kde(kde::Kde),
    X11(x11::X11),
}

impl Desk {
    /// Let go of the buttons the session holds -> those whose release was not confirmed
    fn let_go(&mut self) -> u8 {
        match self {
            // (Mutter lets go of what a session held when it ends)
            Desk::Gnome(_) => 0,
            Desk::Kde(k) => k.let_go(),
            Desk::X11(x) => x.let_go(),
        }
    }

    /// take over buttons a session before could not let go of (their release goes out then)
    fn adopt(&mut self, held: u8) {
        match self {
            Desk::Gnome(_) => {}
            Desk::Kde(k) => k.adopt(held),
            Desk::X11(x) => x.adopt(held),
        }
    }

    /// whether someone at the machine ended the session
    fn stopped(&self) -> bool {
        matches!(self, Desk::Gnome(g) if g.stopped())
    }
}

struct State {
    /// None: none made yet; Some(None): this desktop has no way of its own
    desk: Option<Option<Desk>>,
    /// why there is none until release(): someone at the machine ended it
    stopped: Option<String>,
    /// when the last one failed, and why (it is said again until RETRY_MS later)
    failed: Option<(u64, String)>,
    /// buttons a session that ended could not let go of: the next one takes them over
    pending: u8,
}

static DESK: Mutex<State> = Mutex::new(State { desk: None, stopped: None, failed: None, pending: 0 });

/// how long a desktop whose session failed is left alone
const RETRY_MS: u64 = 5_000;

fn wayland() -> bool {
    plat::env("WAYLAND_DISPLAY").is_some_and(|d| !d.is_empty()) || plat::env("XDG_SESSION_TYPE").as_deref() == Some("wayland")
}

/// the way this desktop offers (None: none of its own; Err: one that gave no session, or a
/// session bus that is not there -- which desktop it is cannot be told then)
fn open() -> Result<Option<Desk>, String> {
    if wayland() {
        let mut bus = dbus::Bus::session()?;
        if gnome::here(&mut bus)? {
            return gnome::Gnome::open(bus).map(|g| Some(Desk::Gnome(g)));
        }
        if kde::here(&mut bus)? {
            return kde::Kde::open(bus).map(|k| Some(Desk::Kde(k)));
        }
        return Ok(None);
    }
    if x11::here() {
        return x11::X11::open().map(|x| Some(Desk::X11(x)));
    }
    Ok(None)
}

/// Do `f` with the session (made first if there is none) -> None when this desktop has no way
/// of its own, or gave no session (why_not() says why), or `f` says it is not its to do (the
/// session stays then).  An error drops the session with `drop_on_error` (or when it was ended
/// at the machine).
fn with<T>(f: impl FnOnce(&mut Desk) -> Option<Result<T, String>>, drop_on_error: bool) -> Option<Result<T, String>> {
    let mut s = DESK.lock();
    if let Some(why) = &s.stopped {
        return Some(Err(why.clone()));
    }
    if s.desk.is_none() {
        if let Some((at, _)) = &s.failed {
            if bb_core::util::tick_ms() < at + RETRY_MS {
                return None;
            }
        }
        match open() {
            Ok(mut desk) => {
                if let Some(d) = desk.as_mut() {
                    d.adopt(core::mem::take(&mut s.pending));
                }
                s.desk = Some(desk);
                s.failed = None;
            }
            // (ended at the machine while it started: as later)
            Err(e) if e == gnome::STOPPED => {
                s.stopped = Some(e.clone());
                return Some(Err(e));
            }
            Err(e) => {
                s.failed = Some((bb_core::util::tick_ms(), e));
                return None;
            }
        }
    }
    let desk = s.desk.as_mut()?.as_mut()?;
    let r = f(desk)?;
    if let Err(e) = &r {
        let stopped = desk.stopped();
        if drop_on_error || stopped {
            let left = desk.let_go();
            s.desk = None;
            s.pending |= left;
            s.failed = Some((bb_core::util::tick_ms(), e.clone()));
        }
        if stopped {
            s.stopped = Some(e.clone());
        }
    }
    Some(r)
}

/// A picture of the screen (None: this desktop has no way of its own).
pub fn grab() -> Option<Result<Grab, String>> {
    with(
        |d| match d {
            Desk::Gnome(g) => Some(g.grab()),
            Desk::Kde(k) => Some(k.grab()),
            // (pixels of a kind this does not read: the tools take the pictures, and the
            // session stays for the mouse and keyboard)
            Desk::X11(x) if !x.can_grab() => None,
            Desk::X11(x) => Some(x.grab()),
        },
        true,
    )
}

/// The mouse and keyboard (None: as grab); places are pixels of grab's picture.  (A step the
/// desktop cannot take keeps the session; a gone one shows at the next picture.)
pub fn input(acts: &[Act]) -> Option<Result<(), String>> {
    with(
        |d| {
            Some(match d {
                Desk::Gnome(g) => g.input(acts),
                Desk::Kde(k) => k.input(acts),
                Desk::X11(x) => x.input(acts),
            })
        },
        false,
    )
}

/// End the session (the live view is over): the buttons it pressed let go, and a new one may
/// be made again at once.
pub fn release() {
    let mut s = DESK.lock();
    let left = match s.desk.as_mut() {
        Some(Some(desk)) => desk.let_go(),
        _ => 0,
    };
    s.pending |= left;
    s.desk = None;
    s.stopped = None;
    s.failed = None;
}

/// End the session made for a single picture: as release(), but a desktop whose session
/// failed is still left alone until RETRY_MS are over.
pub fn close() {
    let mut s = DESK.lock();
    let left = match s.desk.as_mut() {
        Some(Some(desk)) => desk.let_go(),
        _ => 0,
    };
    s.pending |= left;
    s.desk = None;
    s.stopped = None;
}

/// Why the desktop's own way is not used just now: it gave no session (the system's tools are
/// tried meanwhile, and this is said beside what they said).  None: it is used, or there is
/// none.
pub fn why_not() -> Option<String> {
    let s = DESK.lock();
    if s.desk.is_some() {
        return None;
    }
    s.failed.as_ref().map(|f| f.1.clone())
}

/// whether whoever sits at the machine ended the session (GNOME's "Stop": it let go of what
/// the session held, too)
pub fn stopped() -> bool {
    DESK.lock().stopped.is_some()
}

/// whether a session is held right now (or one ended at the machine stays ended: a live view
/// holds it)
pub fn held() -> bool {
    let s = DESK.lock();
    matches!(s.desk, Some(Some(_))) || s.stopped.is_some()
}

/// the files this left on the machine: the desktop files KWin reads (kde.rs), one for each
/// program that used it (the worker, the app)
pub fn desktop_files() -> Vec<String> {
    kde::desktop_files()
}
