// clip -- the clipboard of a Linux desktop, for text pasted and copied in the live view
//
// The clipboard here belongs to a program: whoever copied has to hand the text over each time
// someone pastes.  So a thread of its own holds what set() put there and answers for it while
// the live view lasts, on a connection of its own to the desktop -- made at the first use, gone
// with release(), and the text with it:
//
//   GNOME on Wayland   a session of Mutter's remote desktop without a picture (EnableClipboard,
//                      SetSelection, SelectionTransfer / SelectionWrite, SelectionRead).  The
//                      sharing sign stands for it as for the picture's; the sign's "Stop" ends
//                      both, and no new one is made then until the view is over
//   other Wayland      the protocol for clipboard managers, ext_data_control_v1 or the older
//                      zwlr_data_control_v1: KWin, sway, Hyprland ...
//   X11 desktops       the selection CLIPBOARD, owned by a window that is never shown; large
//                      texts in parts (INCR), both ways
//
// count() tells whether another program copied something: it counts up then, not with set().
// What set() puts there is marked as a secret for Klipper (x-kde-passwordManagerHint), so
// that KDE's list of what was copied leaves it out.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use bb_core::proto::CLIP_MAX;
use bb_core::util::tick_ms;
use plat::sync::{Condvar, Mutex};

use super::dbus::{dict, Bus, Msg, V};
use super::unix::{self, Fd};
use super::wl::{Arg, Wl};
use super::x11::X11;
use super::gnome;
use crate::clip::too_large;

/// how long the program at the other end of a paste or a copy has for all of it
const TRANSFER_MS: u64 = 3_000;
/// how long a call waits for the thread
const CALL_MS: u64 = 12_000;
/// what the desktop gets to tell its programs of a new text before the key that pastes it
const SETTLE_MS: u32 = 60;

/// the names a text goes by, the best one first (the last three are X11's)
static TEXTS: [&str; 5] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "TEXT", "STRING"];
/// KDE's mark of a secret: what its data is, too
const HINT: (&str, &str) = ("x-kde-passwordManagerHint", "secret");
/// the mark of a text of this program's
const OURS: &str = "application/x-buildbalancer-text";

enum Ask {
    Count,
    Get,
    Set(String),
    End,
}

enum Answer {
    Count(u64),
    Text(Option<String>),
    Done,
}

/// what the thread and its callers hand each other
struct Line {
    ask: Option<Ask>,
    answer: Option<Result<Answer, String>>,
    /// signalled when there is something in `ask` (None: no thread runs)
    wake: Option<Arc<Fd>>,
}

static LINE: Mutex<Line> = Mutex::new(Line { ask: None, answer: None, wake: None });
static CAME: Condvar = Condvar::new();
/// one caller at a time
static TURN: Mutex<()> = Mutex::new(());

fn call(ask: Ask) -> Result<Answer, String> {
    let _turn = TURN.lock();
    let mut l = LINE.lock();
    if l.wake.is_none() {
        if matches!(ask, Ask::End) {
            return Ok(Answer::Done);
        }
        let wake = Arc::new(unix::eventfd()?);
        let its = wake.clone();
        plat::thread_spawn(0, Box::new(move || serve(&its))).ok_or("the system gives no thread for the clipboard")?;
        l.wake = Some(wake);
    }
    l.answer = None;
    l.ask = Some(ask);
    if let Some(w) = &l.wake {
        unix::eventfd_signal(w.raw());
    }
    let end = tick_ms() + CALL_MS;
    loop {
        if let Some(r) = l.answer.take() {
            return r;
        }
        let left = end.saturating_sub(tick_ms());
        if left == 0 {
            // (not to be done later, when nobody waits for it any more)
            l.ask = None;
            return Err(String::from("the desktop's clipboard did not answer in time"));
        }
        l = CAME.wait_timeout(l, Some(left as u32)).0;
    }
}

pub fn count() -> Result<u64, String> {
    call(Ask::Count).map(|a| if let Answer::Count(n) = a { n } else { 0 })
}

pub fn get() -> Result<Option<String>, String> {
    call(Ask::Get).map(|a| if let Answer::Text(t) = a { t } else { None })
}

pub fn set(text: &str) -> Result<(), String> {
    call(Ask::Set(String::from(text)))?;
    // (programs hear of it from the desktop, and ask for the text when they paste)
    plat::sleep_ms(SETTLE_MS);
    Ok(())
}

/// The text set() put there goes, and the connection with it.
pub fn release() {
    let _ = call(Ask::End);
}

/// the desktop's way to its clipboard
enum Side {
    Gnome(Gnome),
    Data(Data),
    X11(XClip),
}

impl Side {
    fn open() -> Result<Side, String> {
        if super::wayland() {
            // (a bus that is not there is no GNOME: Mutter has its clipboard on it)
            if let Ok(mut bus) = Bus::session()
                && gnome::here(&mut bus)?
            {
                return Gnome::open(bus).map(Side::Gnome);
            }
            return Data::open().map(Side::Data);
        }
        if super::x11::here() {
            return XClip::open().map(Side::X11);
        }
        Err(String::from("this worker has no display (DISPLAY, WAYLAND_DISPLAY), and so no clipboard"))
    }

    fn fd(&self) -> i32 {
        match self {
            Side::Gnome(g) => g.bus.fd(),
            Side::Data(d) => d.wl.fd(),
            Side::X11(x) => x.x.fd(),
        }
    }

    /// what the desktop said meanwhile: another program copied, one pastes our text
    fn pump(&mut self) -> Result<(), String> {
        match self {
            Side::Gnome(g) => g.pump(),
            Side::Data(d) => d.pump(),
            Side::X11(x) => x.pump(),
        }
    }

    fn answer(&mut self, ask: Ask) -> Result<Answer, String> {
        // (what came before the question counts for it)
        match self {
            Side::Gnome(g) => g.call_through()?,
            Side::Data(d) => d.wl.roundtrip()?,
            Side::X11(x) => x.x.sync()?,
        }
        self.pump()?;
        Ok(match (ask, self) {
            (Ask::Count, Side::Gnome(g)) => Answer::Count(g.count),
            (Ask::Count, Side::Data(d)) => Answer::Count(d.count),
            (Ask::Count, Side::X11(x)) => Answer::Count(x.count),
            (Ask::Get, Side::Gnome(g)) => Answer::Text(g.get()?),
            (Ask::Get, Side::Data(d)) => Answer::Text(d.get()?),
            (Ask::Get, Side::X11(x)) => Answer::Text(x.get()?),
            (Ask::Set(t), Side::Gnome(g)) => {
                g.set(t)?;
                Answer::Done
            }
            (Ask::Set(t), Side::Data(d)) => {
                d.set(t)?;
                Answer::Done
            }
            (Ask::Set(t), Side::X11(x)) => {
                x.set(t)?;
                Answer::Done
            }
            (Ask::End, _) => Answer::Done,
        })
    }
}

/// The thread: answers the desktop's programs and count(), get(), set() until release().
fn serve(wake: &Fd) {
    let mut side: Option<Side> = None;
    // whoever sits at the machine ended the sharing: no new session until release()
    let mut stopped = false;
    // a connection that broke: the next count() says so, as what it counted is gone
    let mut broke: Option<String> = None;
    loop {
        // (looked at again now and then: an answer may have brought events with it that no
        // longer wait at the socket)
        if unix::ready(&[wake.raw(), side.as_ref().map_or(-1, Side::fd)], if side.is_some() { 250 } else { -1 }).is_err() {
            plat::sleep_ms(100);
        }
        unix::eventfd_take(wake.raw());
        if let Some(Err(e)) = side.as_mut().map(Side::pump) {
            stopped |= matches!(&side, Some(Side::Gnome(g)) if g.closed);
            side = None;
            broke = Some(e);
        }
        let Some(ask) = LINE.lock().ask.take() else { continue };
        if matches!(ask, Ask::End) {
            // (the text is gone before release() returns)
            drop(side);
            let mut l = LINE.lock();
            l.wake = None;
            l.answer = Some(Ok(Answer::Done));
            CAME.notify_all();
            return;
        }
        let r = if stopped {
            Err(String::from(gnome::STOPPED))
        } else if let (Ask::Count, Some(e)) = (&ask, broke.take()) {
            Err(e)
        } else if let Some(s) = side.as_mut() {
            s.answer(ask)
        } else {
            Side::open().and_then(|s| side.insert(s).answer(ask))
        };
        LINE.lock().answer = Some(r);
        CAME.notify_all();
    }
}

/// a text as it came: UTF-8, or Latin-1 as X11's STRING is
fn text_of(bytes: Option<Vec<u8>>, latin: bool) -> Result<Option<String>, String> {
    let b = bytes.ok_or_else(too_large)?;
    Ok(Some(if latin { b.iter().map(|&c| c as char).collect() } else { String::from_utf8_lossy(&b).into_owned() }))
}

/// what goes to a program that asks for `kind` (a name offer_of() offered)
fn data_of(text: &str, kind: &str) -> Vec<u8> {
    match kind {
        "STRING" => text.chars().map(|c| u8::try_from(c as u32).unwrap_or(b'?')).collect(),
        k if k == HINT.0 => Vec::from(HINT.1.as_bytes()),
        OURS => Vec::new(),
        _ => Vec::from(text.as_bytes()),
    }
}

/// every name a text of ours is offered by
fn offered() -> impl Iterator<Item = &'static str> {
    TEXTS.iter().copied().chain([HINT.0, OURS])
}

// ------------------------------------------------------------------------------- GNOME ---

const RD: &str = "org.gnome.Mutter.RemoteDesktop";
const RD_SESSION: &str = "org.gnome.Mutter.RemoteDesktop.Session";

struct Gnome {
    bus: Bus,
    mutter: String,
    session: String,
    /// what the clipboard has, by the names Mutter told (None: it told nothing yet)
    kinds: Option<Vec<String>>,
    own: Option<String>,
    count: u64,
    closed: bool,
}

/// the strings of an "as", also in the "(as)" Mutter wraps it into
fn strings(v: &V) -> Vec<String> {
    match v {
        V::A(_, items) => items.iter().filter_map(|i| i.str().map(String::from)).collect(),
        V::R(items) => items.iter().flat_map(strings).collect(),
        V::Var(v) => strings(v),
        _ => Vec::new(),
    }
}

impl Gnome {
    fn open(mut bus: Bus) -> Result<Gnome, String> {
        if super::stopped() {
            return Err(String::from(gnome::STOPPED));
        }
        let mutter = bus.owner(RD)?;
        let made = bus.call(RD, "/org/gnome/Mutter/RemoteDesktop", RD, "CreateSession", &[], &[]).map_err(|e| format!("GNOME refused a session for its clipboard: {}", e))?;
        let session = made.body.first().and_then(|v| v.str()).map(String::from).ok_or("GNOME answered without a session")?;
        bus.add_match(&format!("type='signal',sender='{}',interface='{}',path='{}'", mutter, RD_SESSION, session))?;
        bus.call(RD, &session, RD_SESSION, "Start", &[], &[]).map_err(|e| format!("GNOME did not start a session for its clipboard: {}", e))?;
        bus.call(RD, &session, RD_SESSION, "EnableClipboard", &[dict(&[])], &[]).map_err(|e| format!("this GNOME gives programs no access to its clipboard: {}", e))?;
        Ok(Gnome { bus, mutter, session, kinds: None, own: None, count: 0, closed: false })
    }

    fn call(&mut self, member: &str, args: &[V]) -> Result<Msg, String> {
        self.bus.call(RD, &self.session, RD_SESSION, member, args, &[])
    }

    /// a call that does nothing: every signal before its answer is there then
    fn call_through(&mut self) -> Result<(), String> {
        self.bus.prop(RD, &self.session, RD_SESSION, "SessionId").map(|_| ())
    }

    fn pump(&mut self) -> Result<(), String> {
        for m in self.bus.drain()? {
            // (only Mutter's own word counts)
            if m.path != self.session || m.sender != self.mutter {
                continue;
            }
            match m.member.as_str() {
                "Closed" => self.closed = true,
                "SelectionOwnerChanged" => {
                    let Some(options) = m.body.first() else { continue };
                    if matches!(options.get("session-is-owner"), Some(V::B(true))) {
                        continue;
                    }
                    self.own = None;
                    self.kinds = Some(options.get("mime-types").map(strings).unwrap_or_default());
                    self.count += 1;
                }
                "SelectionTransfer" => {
                    let (Some(kind), Some(serial)) = (m.body.first().and_then(|v| v.str()), m.body.get(1).and_then(|v| v.u32())) else { continue };
                    let data = self.own.as_deref().map(|t| data_of(t, kind));
                    // (every transfer is answered, or the program that pastes waits for it)
                    let sent = data.is_some_and(|d| self.call("SelectionWrite", &[V::U(serial)]).is_ok_and(|m| m.fds.first().is_some_and(|fd| unix::put(fd, &d, TRANSFER_MS).is_ok())));
                    let _ = self.call("SelectionWriteDone", &[V::U(serial), V::B(sent)]);
                }
                _ => {}
            }
        }
        if self.closed { Err(String::from(gnome::STOPPED)) } else { Ok(()) }
    }

    fn get(&mut self) -> Result<Option<String>, String> {
        if self.own.is_some() {
            return Ok(self.own.clone());
        }
        // (nothing was copied since the session began: Mutter told no names, and is asked)
        let kinds = self.kinds.clone();
        for kind in TEXTS.iter().filter(|t| kinds.as_ref().is_none_or(|k| k.iter().any(|k| k == *t))) {
            match self.call("SelectionRead", &[V::S(String::from(*kind))]) {
                Ok(m) => {
                    let fd = m.fds.first().ok_or("GNOME gave no way to read its clipboard")?;
                    return text_of(unix::take(fd, CLIP_MAX, TRANSFER_MS)?, *kind == "STRING");
                }
                Err(e) if kinds.is_some() => return Err(format!("GNOME did not give the clipboard's text: {}", e)),
                Err(_) => {}
            }
        }
        Ok(None)
    }

    fn set(&mut self, text: String) -> Result<(), String> {
        let kinds = V::A(String::from("s"), offered().map(|t| V::S(String::from(t))).collect());
        // (its own before Mutter has it: a program may ask at once)
        self.own = Some(text);
        let r = self.call("SetSelection", &[dict(&[("mime-types", kinds)])]);
        if let Err(e) = r {
            self.own = None;
            return Err(format!("GNOME did not take the text into its clipboard: {}", e));
        }
        Ok(())
    }
}

impl Drop for Gnome {
    fn drop(&mut self) {
        // GNOME keeps the text of a program that lets go of the clipboard, and offers it itself
        // from then on (Mutter's clipboard manager).  So ours is replaced first, by something
        // that manager has no use for -- unless another program copied meanwhile.
        if self.call_through().is_ok() && self.pump().is_ok() && self.own.take().is_some() {
            let kinds = V::A(String::from("s"), alloc::vec![V::S(String::from(OURS))]);
            let _ = self.call("SetSelection", &[dict(&[("mime-types", kinds)])]);
        }
        // (the sign in the top bar goes with it)
        if !self.closed {
            let _ = self.call("Stop", &[]);
        }
    }
}

// ----------------------------------------------------------------- the data-control way ---

struct Data {
    wl: Wl,
    manager: u32,
    device: u32,
    /// what other programs offer: the object, its kinds
    offers: Vec<(u32, Vec<String>)>,
    /// of these the clipboard's and the one of the middle mouse button (0: empty)
    now: u32,
    primary: u32,
    /// the sources of ours the compositor did not cancel yet, and their texts
    sources: Vec<(u32, String)>,
    count: u64,
}

impl Data {
    fn open() -> Result<Data, String> {
        let mut wl = Wl::connect()?;
        let manager = ["ext_data_control_manager_v1", "zwlr_data_control_manager_v1"].iter().find_map(|m| wl.bind(m, 1));
        let Some((manager, _)) = manager else {
            return Err(String::from("this desktop gives programs no access to its clipboard (it has neither ext_data_control_v1 nor zwlr_data_control_v1)"));
        };
        let (seat, _) = wl.bind("wl_seat", 1).ok_or("this desktop has no seat, and so no clipboard")?;
        let device = wl.new_id();
        wl.request(manager, 1, &[Arg::U(device), Arg::U(seat)])?;
        let mut d = Data { wl, manager, device, offers: Vec::new(), now: 0, primary: 0, sources: Vec::new(), count: 0 };
        // (it tells what is in the clipboard now)
        d.wl.roundtrip()?;
        d.pump()?;
        Ok(d)
    }

    fn pump(&mut self) -> Result<(), String> {
        self.wl.pump()?;
        let word = |a: &[u8]| a.get(..4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        // a string argument, the only one of its event
        let text = |a: &[u8]| -> String { a.get(4..(4 + word(a) as usize).saturating_sub(1)).map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default() };
        for (op, args) in self.wl.events(self.device) {
            let id = word(&args);
            match op {
                // data_offer: a new one, its kinds follow
                0 => self.offers.push((id, Vec::new())),
                // selection, primary_selection: it is the one now, the one before goes
                1 | 3 => {
                    let slot = if op == 1 { &mut self.now } else { &mut self.primary };
                    let before = core::mem::replace(slot, id);
                    if before != 0 {
                        self.offers.retain(|o| o.0 != before);
                        let _ = self.wl.events(before);
                        self.wl.request(before, 1, &[])?;
                    }
                    if op == 1 {
                        for (op, a) in self.wl.events(id) {
                            if let (0, Some(o)) = (op, self.offers.iter_mut().find(|o| o.0 == id)) {
                                o.1.push(text(&a));
                            }
                        }
                        if !self.kinds().iter().any(|k| k == OURS) {
                            self.count += 1;
                        }
                    }
                }
                // finished: the seat is gone
                2 => return Err(String::from("the desktop closed its clipboard")),
                _ => {}
            }
        }
        for (id, own) in core::mem::take(&mut self.sources) {
            let mut cancelled = false;
            for (op, a) in self.wl.events(id) {
                match op {
                    // send: a program pastes (one that does not read gets nothing more)
                    0 => {
                        if let Some(fd) = self.wl.take_fd() {
                            let _ = unix::put(&fd, &data_of(&own, &text(&a)), TRANSFER_MS);
                        }
                    }
                    _ => cancelled = true,
                }
            }
            if cancelled {
                self.wl.request(id, 1, &[])?;
            } else {
                self.sources.push((id, own));
            }
        }
        Ok(())
    }

    /// the names the clipboard's content goes by
    fn kinds(&self) -> &[String] {
        self.offers.iter().find(|o| o.0 == self.now && self.now != 0).map_or(&[], |o| &o.1)
    }

    fn get(&mut self) -> Result<Option<String>, String> {
        if self.kinds().iter().any(|k| k == OURS) {
            return Ok(self.sources.last().map(|s| s.1.clone()));
        }
        let Some(kind) = TEXTS.iter().find(|t| self.kinds().iter().any(|k| k == *t)) else { return Ok(None) };
        let (from, to) = unix::pipe()?;
        self.wl.request_fd(self.now, 0, &[Arg::S(kind)], &to)?;
        // (the last end to write to is the other program's, or the end of the text never comes)
        drop(to);
        text_of(unix::take(&from, CLIP_MAX, TRANSFER_MS)?, *kind == "STRING")
    }

    fn set(&mut self, text: String) -> Result<(), String> {
        let source = self.wl.new_id();
        self.wl.request(self.manager, 0, &[Arg::U(source)])?;
        for kind in offered() {
            self.wl.request(source, 0, &[Arg::S(kind)])?;
        }
        self.wl.request(self.device, 0, &[Arg::U(source)])?;
        self.sources.push((source, text));
        self.wl.roundtrip()?;
        self.pump()
    }
}

// --------------------------------------------------------------------------------- X11 ---

/// a text on its way to another program in parts
struct Sending {
    window: u32,
    property: u32,
    kind: u32,
    data: Vec<u8>,
    at: usize,
    until: u64,
}

struct XClip {
    x: X11,
    window: u32,
    /// the numbers of the names (InternAtom): the clipboard, the property texts come in, ...
    clipboard: u32,
    property: u32,
    targets: u32,
    timestamp: u32,
    incr: u32,
    /// ... and offered()'s
    kinds: Vec<(u32, &'static str)>,
    /// the number of XFIXES' event (0: the server has it not)
    xfixes: u8,
    own: Option<String>,
    /// the server's time when the text became ours
    since: u32,
    sending: Vec<Sending>,
    /// events that came while something else was waited for
    later: Vec<[u8; 32]>,
    count: u64,
}

/// the types the protocol numbers itself
const ATOM: u32 = 4;
const INTEGER: u32 = 19;
const STRING: u32 = 31;
/// the most bytes one property is set to at once: more goes in parts
const PART: usize = 64 << 10;

/// a request of 32-bit words after its head
fn words(op: u8, data: u8, w: &[u32]) -> Vec<u8> {
    let mut q = alloc::vec![op, data];
    q.extend_from_slice(&(1 + w.len() as u16).to_le_bytes());
    for v in w {
        q.extend_from_slice(&v.to_le_bytes());
    }
    q
}

fn word(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

impl XClip {
    fn open() -> Result<XClip, String> {
        let (mut x, root, window) = X11::open_for_events()?;
        // CreateWindow: one by one pixel, for input only, never shown; it is told of its
        // properties (PropertyChangeMask)
        x.request(&words(1, 0, &[window, root, 0, 0x0001_0001, 0x0002_0000, 0, 0x800, PROPERTY_CHANGE]), false)?;
        let mut atom = |name: &str| -> Result<u32, String> {
            let mut q = alloc::vec![16, 0];
            q.extend_from_slice(&(2 + (name.len() as u16).div_ceil(4)).to_le_bytes());
            q.extend_from_slice(&(name.len() as u16).to_le_bytes());
            q.extend_from_slice(&[0, 0]);
            q.extend_from_slice(name.as_bytes());
            q.resize(q.len().next_multiple_of(4), 0);
            Ok(word(&x.request(&q, true)?.unwrap_or_default(), 8))
        };
        let (clipboard, property) = (atom("CLIPBOARD")?, atom("BUILDBALANCER_CLIP")?);
        let (targets, timestamp, incr) = (atom("TARGETS")?, atom("TIMESTAMP")?, atom("INCR")?);
        let kinds = offered().map(|k| atom(k).map(|a| (a, k))).collect::<Result<Vec<_>, _>>()?;
        let (major, first) = x.extension_events("XFIXES")?;
        if major != 0 {
            // QueryVersion, then SelectSelectionInput: another owner, or none any more
            x.request(&words(major, 0, &[5, 0]), true)?;
            x.request(&words(major, 2, &[window, clipboard, 7]), false)?;
        }
        x.sync()?;
        let xfixes = if major != 0 { first } else { 0 };
        Ok(XClip { x, window, clipboard, property, targets, timestamp, incr, kinds, xfixes, own: None, since: 0, sending: Vec::new(), later: Vec::new(), count: 0 })
    }

    /// ChangeProperty: `data` in units of `format` bits, in place of what is there
    fn put(&mut self, window: u32, property: u32, kind: u32, format: u8, data: &[u8]) -> Result<(), String> {
        let units = data.len() as u32 / (format as u32 / 8);
        let mut q = alloc::vec![18, 0];
        q.extend_from_slice(&(6 + data.len().div_ceil(4) as u16).to_le_bytes());
        for v in [window, property, kind, format as u32, units] {
            q.extend_from_slice(&v.to_le_bytes());
        }
        q.extend_from_slice(data);
        q.resize(q.len().next_multiple_of(4), 0);
        self.x.request(&q, false).map(|_| ())
    }

    /// The property a text comes in, emptied by reading it -> its type (0: it is not there),
    /// its bytes (None: more than CLIP_MAX).
    fn read(&mut self) -> Result<(u32, Option<Vec<u8>>), String> {
        let r = self.x.request(&words(20, 1, &[self.window, self.property, 0, 0, (CLIP_MAX / 4 + 1) as u32]), true)?.unwrap_or_default();
        let (kind, after) = (word(&r, 8), word(&r, 12));
        let n = word(&r, 16) as usize * (r.get(1).copied().unwrap_or(8) as usize / 8);
        let data = r.get(32..32 + n).map(|d| d.to_vec()).unwrap_or_default();
        if after != 0 || data.len() > CLIP_MAX {
            self.x.request(&words(19, 0, &[self.window, self.property]), false)?;
            return Ok((kind, None));
        }
        Ok((kind, Some(data)))
    }

    /// Wait for an event `want` says yes to, `end` (tick_ms) at the latest; the others are done
    /// as they come.
    fn wait(&mut self, end: u64, want: impl Fn(&[u8; 32]) -> bool) -> Result<[u8; 32], String> {
        loop {
            let mut came = core::mem::take(&mut self.later);
            came.extend(self.x.events()?);
            if let Some(i) = came.iter().position(&want) {
                let e = came.remove(i);
                self.later = came;
                return Ok(e);
            }
            for e in came {
                self.event(&e)?;
            }
            let left = end.saturating_sub(tick_ms());
            if left == 0 {
                return Err(String::from("the program that copied it did not hand the text over"));
            }
            unix::ready(&[self.x.fd()], left as i32)?;
        }
    }

    fn pump(&mut self) -> Result<(), String> {
        let mut came = core::mem::take(&mut self.later);
        came.extend(self.x.events()?);
        for e in came {
            self.event(&e)?;
        }
        let now = tick_ms();
        self.sending.retain(|s| s.until > now);
        Ok(())
    }

    fn event(&mut self, e: &[u8; 32]) -> Result<(), String> {
        let code = e[0] & 0x7f;
        match code {
            // SelectionClear: another program copied
            29 if word(e, 12) == self.clipboard => self.own = None,
            // SelectionRequest: another program pastes
            30 => return self.hand_over(e),
            // PropertyNotify, Deleted: it took the last part
            28 if e[16] == 1 => {
                let Some(i) = self.sending.iter().position(|s| s.window == word(e, 4) && s.property == word(e, 8)) else { return Ok(()) };
                let mut s = self.sending.remove(i);
                let part = s.data[s.at..s.data.len().min(s.at + PART)].to_vec();
                s.at += part.len();
                self.put(s.window, s.property, s.kind, 8, &part)?;
                if part.is_empty() {
                    // (the empty one was the end: no more is heard of its properties)
                    return self.x.request(&words(2, 0, &[s.window, 0x800, 0]), false).map(|_| ());
                }
                s.until = tick_ms() + TRANSFER_MS;
                self.sending.push(s);
            }
            // XFIXES SelectionNotify: the clipboard has another owner
            c if self.xfixes != 0 && c == self.xfixes && word(e, 12) == self.clipboard && word(e, 8) != self.window => self.count += 1,
            _ => {}
        }
        Ok(())
    }

    /// answer a program that pastes: put what it asked for on its window, and tell it so
    fn hand_over(&mut self, e: &[u8; 32]) -> Result<(), String> {
        let (time, window, selection, target) = (word(e, 4), word(e, 12), word(e, 16), word(e, 20));
        // (programs of old name no property)
        let property = if word(e, 24) == 0 { target } else { word(e, 24) };
        let mut done = property;
        match self.own.clone().filter(|_| selection == self.clipboard) {
            None => done = 0,
            Some(_) if target == self.targets => {
                let list: Vec<u8> = [self.targets, self.timestamp].into_iter().chain(self.kinds.iter().map(|k| k.0)).flat_map(u32::to_le_bytes).collect();
                self.put(window, property, ATOM, 32, &list)?;
            }
            Some(_) if target == self.timestamp => self.put(window, property, INTEGER, 32, &self.since.to_le_bytes())?,
            Some(text) => match self.kinds.iter().find(|k| k.0 == target).copied() {
                None => done = 0,
                Some((atom, name)) => {
                    let data = data_of(&text, name);
                    // (TEXT leaves the encoding to us: UTF-8, and says so)
                    let kind = if name == "TEXT" { self.kinds.iter().find(|k| k.1 == "UTF8_STRING").map_or(STRING, |k| k.0) } else { atom };
                    if data.len() <= PART {
                        self.put(window, property, kind, 8, &data)?;
                    } else {
                        // (told of the property's end each time the program took a part)
                        self.x.request(&words(2, 0, &[window, 0x800, PROPERTY_CHANGE]), false)?;
                        self.put(window, property, self.incr, 32, &(data.len() as u32).to_le_bytes())?;
                        self.sending.push(Sending { window, property, kind, data, at: 0, until: tick_ms() + TRANSFER_MS });
                    }
                }
            },
        }
        // SendEvent: SelectionNotify
        self.x.request(&words(25, 0, &[window, 0, 31, time, window, selection, target, done, 0, 0]), false).map(|_| ())
    }

    fn get(&mut self) -> Result<Option<String>, String> {
        if self.own.is_some() {
            return Ok(self.own.clone());
        }
        // (nobody owns it: it is empty)
        if word(&self.x.request(&words(23, 0, &[self.clipboard]), true)?.unwrap_or_default(), 8) == 0 {
            return Ok(None);
        }
        for name in ["UTF8_STRING", "STRING"] {
            let Some(target) = self.kinds.iter().find(|k| k.1 == name).map(|k| k.0) else { continue };
            // (what an attempt before may have left there is not this one's)
            self.x.request(&words(19, 0, &[self.window, self.property]), false)?;
            self.x.request(&words(24, 0, &[self.window, self.clipboard, target, self.property, 0]), false)?;
            let (window, property) = (self.window, self.property);
            let e = self.wait(tick_ms() + TRANSFER_MS, |e| e[0] & 0x7f == 31 && word(e, 8) == window && word(e, 16) == target)?;
            if word(&e, 20) == 0 {
                continue;
            }
            let (kind, data) = self.read()?;
            if kind != self.incr {
                return text_of(data, name == "STRING");
            }
            // in parts, each when the one before was taken; an empty one is the end
            let mut all = Vec::new();
            loop {
                self.wait(tick_ms() + TRANSFER_MS, |e| e[0] & 0x7f == 28 && e[16] == 0 && word(e, 4) == window && word(e, 8) == property)?;
                match self.read()? {
                    // (told of the one before: it is taken already)
                    (0, _) => {}
                    (_, Some(part)) if part.is_empty() => return text_of(Some(all), name == "STRING"),
                    (_, Some(part)) if all.len() + part.len() <= CLIP_MAX => all.extend_from_slice(&part),
                    _ => return Err(too_large()),
                }
            }
        }
        Ok(None)
    }

    fn set(&mut self, text: String) -> Result<(), String> {
        // (the server's time, which the change of a property tells: a selection is taken as of
        // a moment, not "now")
        let (window, property) = (self.window, self.property);
        self.put(window, property, STRING, 8, b"t")?;
        let e = self.wait(tick_ms() + TRANSFER_MS, |e| e[0] & 0x7f == 28 && word(e, 4) == window && word(e, 8) == property)?;
        self.since = word(&e, 12);
        self.x.request(&words(22, 0, &[window, self.clipboard, self.since]), false)?;
        if word(&self.x.request(&words(23, 0, &[self.clipboard]), true)?.unwrap_or_default(), 8) != window {
            return Err(String::from("the X display did not take the text into its clipboard"));
        }
        self.own = Some(text);
        Ok(())
    }
}

/// PropertyChangeMask
const PROPERTY_CHANGE: u32 = 0x0040_0000;
