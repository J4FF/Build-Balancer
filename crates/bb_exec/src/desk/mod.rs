// desk -- the screen and its mouse and keyboard on Linux, through what the desktop itself has:
// no program needs to be installed for it
//
//   grab() -> Option<Grab>        a picture of the screen (None: no way of its own here, the
//                                 tools of screen.rs are tried then)
//   input(acts) -> Option<()>     the mouse and keyboard (None: as grab)
//   release()                     the desktop's session ends (the live view is over)
//   desktop_files()               what this leaves on the machine (cleanup.rs)
//
//   GNOME on Wayland   Mutter's remote desktop and screen cast (gnome.rs; the pictures by
//                      PipeWire's own protocol, pw.rs)
//   KDE on Wayland     KWin's ScreenShot2 and fake input (kde.rs, wl.rs)
//   X11 desktops       the X protocol: GetImage, XTEST (x11.rs)
//   other Wayland compositors (sway, Hyprland ...): none of these -- grim / ydotool then
//
// One session at a time, kept between the calls of a live view (making one takes a moment and
// shows GNOME's sharing sign anew).  A picture that fails drops it (the buttons it pressed let
// go), and the next call makes a new one -- unless whoever sits at the machine ended it
// (GNOME's "Stop"): then none until release(), the end of the view.  A failed step of the
// mouse and keyboard keeps it, unless the desktop's session is gone with it.  A desktop that
// refused a session, or whose session failed, is asked again after RETRY_MS (on GNOME every
// try shows the sharing sign for a moment).
// unix.rs holds the system calls, dbus.rs the session bus, keys.rs the names of keys.

pub mod dbus;
pub mod gnome;
pub mod keys;
pub mod kde;
pub mod pw;
pub mod unix;
pub mod wl;
pub mod x11;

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
    fn let_go(&mut self) {
        match self {
            // (Mutter lets go of what a session held when it ends)
            Desk::Gnome(_) => {}
            Desk::Kde(k) => k.let_go(),
            Desk::X11(x) => x.let_go(),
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
}

static DESK: Mutex<State> = Mutex::new(State { desk: None, stopped: None, failed: None });

/// how long a desktop whose session failed is left alone
const RETRY_MS: u64 = 5_000;

fn wayland() -> bool {
    plat::env("WAYLAND_DISPLAY").is_some_and(|d| !d.is_empty()) || plat::env("XDG_SESSION_TYPE").as_deref() == Some("wayland")
}

/// the way this desktop offers (None: none of its own)
fn open() -> Result<Option<Desk>, String> {
    if wayland() {
        let mut bus = dbus::Bus::session()?;
        if gnome::here(&mut bus) {
            return gnome::Gnome::open(bus).map(|g| Some(Desk::Gnome(g)));
        }
        if kde::here(&mut bus) {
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
/// of its own.  An error drops the session with `drop_on_error` (or when it was ended at the
/// machine).
fn with<T>(f: impl FnOnce(&mut Desk) -> Result<T, String>, drop_on_error: bool) -> Option<Result<T, String>> {
    let mut s = DESK.lock();
    if let Some(why) = &s.stopped {
        return Some(Err(why.clone()));
    }
    if s.desk.is_none() {
        if let Some((at, why)) = &s.failed {
            if bb_core::util::tick_ms() < at + RETRY_MS {
                return Some(Err(why.clone()));
            }
        }
        match open() {
            Ok(desk) => {
                s.desk = Some(desk);
                s.failed = None;
            }
            Err(e) => {
                s.failed = Some((bb_core::util::tick_ms(), e.clone()));
                return Some(Err(e));
            }
        }
    }
    let desk = s.desk.as_mut()?.as_mut()?;
    let r = f(desk);
    if let Err(e) = &r {
        let stopped = desk.stopped();
        if drop_on_error || stopped {
            desk.let_go();
            s.desk = None;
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
            Desk::Gnome(g) => g.grab(),
            Desk::Kde(k) => k.grab(),
            Desk::X11(x) => x.grab(),
        },
        true,
    )
}

/// The mouse and keyboard (None: as grab); places are pixels of grab's picture.  (A step the
/// desktop cannot take keeps the session; a gone one shows at the next picture.)
pub fn input(acts: &[Act]) -> Option<Result<(), String>> {
    with(
        |d| match d {
            Desk::Gnome(g) => g.input(acts),
            Desk::Kde(k) => k.input(acts),
            Desk::X11(x) => x.input(acts),
        },
        false,
    )
}

/// End the session (the live view is over; a single picture is taken): the buttons it pressed
/// let go, and a new one may be made again.
pub fn release() {
    let mut s = DESK.lock();
    if let Some(Some(desk)) = s.desk.as_mut() {
        desk.let_go();
    }
    s.desk = None;
    s.stopped = None;
    s.failed = None;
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
