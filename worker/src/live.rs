// live -- the live view of this machine's screen for the main machine, and its mouse and
// keyboard in it (proto::ORDER_LIVE)
//
// One view at a time: an order of another session takes over from the one before.  Its
// thread takes a picture of the screen every 100 ms while something happens (pace(), from one
// look to the next: every 400 ms when nothing has for a while; slower where a system program
// takes each picture) -- of all screens, or the one the order names -- compares it tile by
// tile with the last one it sent, and sends a LiveFrame to the main machine's live channel
// when something changed: LIVE_AHEAD frames at most beyond the last one the main machine said
// it has, and for LIVE_SECS after its last order.  The tiles the last frame did not have
// travel in the frame's message, sealed with it (the order says "inline"; a main machine
// before 0.1.13 does not, and gets them at the relay as blobs of the fleet's data key, sealed
// as a job's files are): the relay sees neither the screen nor what is typed, and keeps no
// file of each tile -- which made a frame wait for the relay's disk.  An order's mouse and
// keyboard come first (where the owner lets the main machine: Config::no_control), and a frame
// after them comes at once.  They are used once: only by the run of the view the order names
// (an order read again after a restart names one that is gone), each step while the view is
// held (none after its stop), and a button the view holds down is let go at its end.
// Text to be pasted and copied comes among them (clip.rs).
// A fluid view (the order says "fluid": someone watches) goes another way: paint.rs makes of
// each picture the pieces that changed, as good as the line carries them, and outbox.rs sends
// them on a thread of its own while the next picture is taken (fluid_step).
// Pictures of the screen switched off here end the view.  Every view is noted in the worker's
// log: when it starts and ends, and whether the mouse and keyboard were refused.

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use bb_core::client::pack_add;
use bb_core::crypt;
use bb_core::j::{self, Json, Value};
use bb_core::proto::{self, Input, LiveFrame, LiveScreen, LIVE_AHEAD, LIVE_AHEAD_FLUID, LIVE_MSG_MAX, LIVE_SECS};
use bb_core::util::{now, tick_ms};
use bb_exec::input::Act;
use bb_exec::paint::{self, Painter};
use bb_exec::screen::{self, Grab, Place, Shown};

use crate::clip::{self, Clip};
use crate::engine::Worker;
use crate::outbox::Outbox;

/// how often the screen is looked at (ms) while something happens on it, or when nothing has
/// for IDLE_AFTER ms -- less often where a system program takes each picture (macOS, Linux
/// without a way of the desktop's own: screen::quick)
fn pace(busy: bool) -> u64 {
    match (screen::quick(), busy) {
        (true, true) => 100,
        (true, false) => 400,
        (false, true) => 300,
        (false, false) => 1000,
    }
}
const IDLE_AFTER: u64 = 3000;
/// the same for a fluid view: what a picture takes to be taken, packed and sent is part of it
/// where that is longer
fn pace_fluid(busy: bool) -> u64 {
    match (screen::quick(), busy) {
        (true, true) => 60,
        (true, false) => 200,
        (false, true) => 100,
        (false, false) => 600,
    }
}
/// how long the screen gets to show what the mouse and keyboard did before its picture
const SETTLE_MS: u32 = 120;
/// the same in a fluid view, where the next picture shows what this one missed
const SETTLE_FLUID_MS: u64 = 25;
/// blobs sent to the relay in one request at most (bytes)
const PACK_MAX: usize = 16 << 20;
/// how long the thread stays after its view to let go of a button whose release did not go out
const STUCK_MS: u64 = 60_000;

/// the live view the main machine has open: what its orders said
#[derive(Default)]
pub struct View {
    pub session: String,
    /// the last frame the main machine has
    pub seen: u64,
    /// it ends then without another order (tick_ms)
    pub until: u64,
    /// the mouse and keyboard still to use
    pub events: Vec<Input>,
    pub stop: bool,
    /// its thread runs
    pub running: bool,
    /// the view that ended last: an order of it that comes late (the answer to its last
    /// frame) does not open it again
    pub ended: String,
    /// this run of the view (LiveFrame::run): new when the worker starts it, so an order
    /// read again after a restart names another and uses no mouse and keyboard
    pub run: u64,
    /// buttons an earlier view left held whose release did not go out: tried again before
    /// anything else (kept from view to view and thread to thread)
    pub stuck: Stuck,
    /// the main machine takes the tiles in the messages (proto::live_message), not at the relay
    pub inline: bool,
    /// the screen it wants to see: 0 all, n the n-th of LiveFrame::screens
    pub screen: u32,
    /// it wants a fluid view (LiveFrame::fluid), and how often it asked for all of the picture
    /// anew
    pub fluid: bool,
    pub again: u64,
}

/// mouse buttons (bit 0 left, 1 right, 2 middle) at a place, in pixels of a picture of `pic`
/// that lies at `place`
#[derive(Clone, Copy, Default)]
pub struct Stuck {
    pub mask: u8,
    pub at: (f64, f64),
    pub pic: (u32, u32),
    pub place: Place,
    /// not tried again before then (tick_ms): a tool that fails is not started ten times a second
    pub next: u64,
}

/// a new LiveFrame::run: random, not 0 (none), and exact in any JSON reader
pub fn new_run() -> u64 {
    let mut b = [0u8; 8];
    plat::fill_random(&mut b);
    (u64::from_le_bytes(b) & ((1 << 53) - 1)).max(1)
}

/// An order of the main machine's live view: start it, go on with it, use the mouse and
/// keyboard in it, or end it.
pub fn order(w: &Arc<Worker>, v: &Value) {
    let session = j::str_of(v, "session");
    if session.is_empty() || session.len() > 64 {
        return;
    }
    let events: Vec<Input> = v.get("events").and_then(Value::as_array).map(|a| a.iter().filter_map(Input::from_json).collect()).unwrap_or_default();
    let mut view = w.live.lock();
    if view.ended == session {
        return;
    }
    if v.get("stop").and_then(Value::as_bool) == Some(true) {
        if view.session == session {
            view.stop = true;
            view.ended = String::from(session);
            w.live_wake.notify_all();
        }
        return;
    }
    if view.session != session {
        let ended = core::mem::take(&mut view.ended);
        *view = View { session: String::from(session), running: view.running, ended, run: new_run(), stuck: view.stuck, ..View::default() };
    }
    view.seen = view.seen.max(j::u64_of(v, "seen"));
    view.until = tick_ms() + LIVE_SECS * 1000;
    view.inline = v.get("inline").and_then(Value::as_bool) == Some(true);
    view.screen = j::u64_of(v, "screen").min(64) as u32;
    view.fluid = v.get("fluid").and_then(Value::as_bool) == Some(true);
    view.again = j::u64_of(v, "again");
    // (the mouse and keyboard of an order are used once: by the run of the view whose frame
    // the main machine answered -- not by a new one that reads the order again)
    if j::u64_of(v, "run") == view.run {
        view.events.extend(events);
    }
    if !view.running {
        let w2 = w.clone();
        if plat::thread_spawn(0, alloc::boxed::Box::new(move || run(&w2))).is_some() {
            view.running = true;
        } else {
            plat::log_warn("worker", "no live view of the screen: no thread for it");
        }
    }
    w.live_wake.notify_all();
}

/// what the thread knows of the view it serves
#[derive(Default)]
struct Sent {
    session: String,
    /// frames sent
    n: u64,
    /// the picture of the last one, and its tiles' blob ids
    last: Option<Grab>,
    tiles: Vec<[u8; 32]>,
    /// blobs the relay got in this view
    uploaded: BTreeSet<[u8; 32]>,
    /// a frame is due whether the screen changed or not: the first one, one after the mouse
    /// and keyboard
    owed: bool,
    input_error: String,
    /// when the screen changed or the mouse and keyboard were used last (tick_ms)
    busy_at: u64,
    /// counted for the log
    inputs: u64,
    said_refused: bool,
    said_failed: bool,
    /// the mouse buttons this view holds down (bit 0 left, 1 right, 2 middle), where the
    /// pointer went last, the size of the picture that place is in and where that lies: let go
    /// of at its end, there
    held: u8,
    at: (f64, f64),
    pic: (u32, u32),
    place: Place,
    /// the screens of the last picture, the one it showed, and their layout (LiveFrame::layout:
    /// it counts up whenever they change) -- that of the last frame, too
    screens: Vec<LiveScreen>,
    shown: u32,
    layout: u32,
    sent_layout: u32,
    /// the last picture of each screen this view showed in this layout: its size and where it
    /// lies -- a place of the mouse is mapped with the picture it was made on, also while
    /// another one comes
    pictures: Vec<(u32, (u32, u32), Place)>,
    /// the screen is not looked at again before then (tick_ms), unless the mouse and keyboard
    /// were used
    next_at: u64,
    /// a fluid view: what the main machine has of the screen, the way there, and the last
    /// View::again
    painter: Painter,
    outbox: Option<Outbox>,
    again: u64,
}

fn run(w: &Arc<Worker>) {
    // (a picture now and then has to be ready in time also while jobs use every processor)
    bb_exec::sys::urgent();
    let relay = w.relay.fork();
    let (me, main) = {
        let c = w.cfg.lock();
        (c.id.clone(), c.main_id.clone())
    };
    let channel = proto::live_channel(&main, &me);
    let aad = crypt::aad(&me, &channel);
    // (the system's tool writes the picture there first, on macOS and Linux)
    let shots = plat::fs::join(&w.dir, "shots");
    plat::mkdir(&shots);
    let scratch = plat::fs::join(&shots, "live.png");
    let mut s = Sent::default();
    let mut clip = Clip::default();
    // a button whose release did not go out keeps this thread until then (tick_ms; 0: none)
    let mut retry_until = 0u64;
    // whether this thread served a view before the one it serves now
    let mut served = false;
    loop {
        // what the view asks for now
        let (session, events, seen, run, inline, screen, fluid, again) = {
            let mut v = w.live.lock();
            // (releases that did not go out before: tried again first)
            retry_stuck(&mut v);
            if v.stop || tick_ms() > v.until || w.stopping() || v.session.is_empty() {
                // (let go while the view is held: a thread for the next view starts only
                // after it, so this release never meets that view's own buttons)
                release(&mut s, &mut v);
                if !v.session.is_empty() {
                    v.ended = core::mem::take(&mut v.session);
                }
                v.events.clear();
                v.stop = false;
                if !s.session.is_empty() {
                    ended(&s);
                    s = Sent::default();
                }
                // (a button still held down: this thread stays and tries again, STUCK_MS at
                // most -- and serves a view that starts meanwhile)
                if v.stuck.mask != 0 && !w.stopping() {
                    if retry_until == 0 {
                        retry_until = tick_ms() + STUCK_MS;
                    }
                    if tick_ms() < retry_until {
                        drop(v);
                        wait(w, 1000);
                        continue;
                    }
                    plat::log_warn("worker", "a mouse button the main machine pressed here is still held down: it is let go when the next live view starts");
                }
                // (a text pasted just now stays until the program has read it)
                if clip.stays() && !w.stopping() {
                    drop(v);
                    wait(w, 200);
                    continue;
                }
                clip.end();
                // (the desktop's session for the view ends: GNOME's sharing sign goes, and
                // GNOME and KDE let go of what it still held)
                screen::release();
                v.running = false;
                break;
            }
            retry_until = 0;
            (v.session.clone(), core::mem::take(&mut v.events), v.seen, v.run, v.inline, v.screen, v.fluid, v.again)
        };
        if session != s.session {
            if !s.session.is_empty() {
                release(&mut s, &mut w.live.lock());
                ended(&s);
            }
            // (the desktop's session of a view before ends, after its buttons were let go --
            // also of one this thread stayed after for a button: a "Stop" at the machine held
            // for that view only)
            if served {
                screen::release();
            }
            served = true;
            s = Sent { session: session.clone(), owed: true, busy_at: tick_ms(), ..Sent::default() };
            clip.begin();
            let control = !w.cfg.lock().no_control;
            plat::log_info("worker", if control { "the main machine watches this screen live, and may use its mouse and keyboard (bb-worker config --control no stops that)" } else { "the main machine watches this screen live" });
        }
        let (no_shots, no_control) = {
            let c = w.cfg.lock();
            (c.no_screenshots, c.no_control)
        };
        if no_control && s.held != 0 {
            // (switched off while a button was held: it is let go)
            release(&mut s, &mut w.live.lock());
        }
        if no_shots {
            let error = "pictures of the screen are switched off on this machine (there: bb-worker config --screenshots yes, or the switch in the app)";
            plat::log_info("worker", "the main machine asked for the live view of this screen, and got none: pictures of the screen are switched off here");
            let f = LiveFrame { session: session.clone(), n: s.n + 1, time: now(), error: String::from(error), run, ..LiveFrame::default() };
            let _ = relay.ch_append(&channel, &crypt::seal(&w.pair, &aad, j::text(&f.to_json()).as_bytes()));
            // (this view's end: one that took its place meanwhile goes on)
            let mut v = w.live.lock();
            if v.session == session {
                v.stop = true;
            }
            continue;
        }
        // the mouse and keyboard first
        if !events.is_empty() {
            s.owed = true;
            s.busy_at = tick_ms();
            s.inputs += events.len() as u64;
            if no_control {
                s.input_error = String::from("the mouse and keyboard are switched off on this machine (there: bb-worker config --control yes, or the switch in the app)");
                if !s.said_refused {
                    s.said_refused = true;
                    plat::log_info("worker", "the main machine wanted to use the mouse and keyboard here, and was refused: that is switched off here");
                }
                clip.refuse(w, &session, &events, &s.input_error);
            } else {
                clip.steps(&events);
                // (no picture yet: one, for the places to be mapped onto)
                let pictured = match s.pictures.is_empty() {
                    false => Ok(()),
                    true => screen::grab_screen(&scratch, screen).map(|shown| noted(&mut s, &shown)),
                };
                match pictured.and_then(|()| take_steps(w, &session, &mut s, &mut clip, &events, inline)) {
                    Ok(()) => s.input_error.clear(),
                    Err(e) => {
                        if !s.said_failed {
                            s.said_failed = true;
                            plat::log_warn("worker", &format!("the main machine's mouse and keyboard did nothing here: {}", e));
                        }
                        clip.refuse(w, &session, &events, &e);
                        s.input_error = e;
                    }
                }
                if fluid {
                    s.next_at = tick_ms() + SETTLE_FLUID_MS;
                } else {
                    plat::sleep_ms(SETTLE_MS);
                }
            }
        }
        if fluid {
            if !no_control {
                clip.tick();
            }
            if s.again != again {
                s.again = again;
                s.painter.again();
            }
            fluid_step(w, &mut s, &Ask { session: &session, seen, run, screen, channel: &channel, aad: &aad, scratch: &scratch });
            continue;
        }
        // a frame, if the main machine keeps up and something is to be seen -- the screen is
        // looked at every `pace` ms from one look to the next (what a look takes is part of it),
        // at once after the mouse and keyboard
        let pace = pace(tick_ms() - s.busy_at < IDLE_AFTER);
        if s.n < seen + LIVE_AHEAD && !s.owed && tick_ms() < s.next_at {
            wait(w, s.next_at.saturating_sub(tick_ms()));
            continue;
        }
        if s.n < seen + LIVE_AHEAD {
            s.next_at = tick_ms() + pace;
            match frame(w, &relay, &scratch, &mut s, &session, run, inline, screen) {
                Ok(Some((f, packs))) => match send(w, &relay, &channel, &aad, &f, &packs) {
                    Ok(()) => {
                        s.n = f.n;
                        s.owed = false;
                        s.input_error.clear();
                    }
                    Err(e) => {
                        plat::log_warn("worker", &format!("the live view of the screen did not reach the relay: {}", e));
                        // (the picture is the last one now, but the main machine has not got
                        // it: a frame is still due when the screen stays as it is -- with every
                        // tile anew where they travel in the messages, which did not arrive)
                        s.owed = true;
                        if inline {
                            s.last = None;
                        }
                        wait(w, 1000);
                        continue;
                    }
                },
                Ok(None) => {}
                Err(e) => {
                    // no picture (the machine is locked, the tool failed, a tile did not reach
                    // the relay): said once, and looked at again a little later -- every tile
                    // anew then, so none keeps an id the relay may not have
                    s.last = None;
                    let f = LiveFrame { session: session.clone(), n: s.n + 1, time: now(), inputs: s.inputs, input_error: s.input_error.clone(), error: e, run, ..LiveFrame::default() };
                    if relay.ch_append(&channel, &crypt::seal(&w.pair, &aad, j::text(&f.to_json()).as_bytes())).is_ok() {
                        s.n = f.n;
                        s.owed = false;
                    }
                    wait(w, 2000);
                    continue;
                }
            }
        }
        // until the next look -- or the main machine's answer, when the frames wait for one (it
        // wakes this)
        wait(w, if s.n < seen + LIVE_AHEAD { s.next_at.saturating_sub(tick_ms()).clamp(10, pace) } else { pace });
    }
}

/// what a fluid view asks for, and where it goes
struct Ask<'a> {
    session: &'a str,
    seen: u64,
    run: u64,
    screen: u32,
    channel: &'a str,
    aad: &'a [u8],
    scratch: &'a str,
}

/// One look at the screen in a fluid view, when it is time for one: the pieces that changed
/// (paint.rs) go to the outbox as a frame, as good as the line carries them.  It waits for
/// what comes first -- the next look, the way out being free, an order -- and returns.
fn fluid_step(w: &Arc<Worker>, s: &mut Sent, a: &Ask) {
    if s.outbox.is_none() {
        s.outbox = Outbox::open(w, a.channel, a.aad);
    }
    let Some(out) = &s.outbox else {
        plat::log_warn("worker", "no live view of the screen: no thread for it");
        return wait(w, 2000);
    };
    if let Some(e) = out.failed() {
        plat::log_warn("worker", &format!("the live view of the screen did not reach the relay: {}", e));
        // (the main machine may have nothing of it: all anew)
        s.painter.again();
        s.owed = true;
        return wait(w, 1000);
    }
    let ahead = out.ahead(a.seen);
    if out.lost() {
        s.painter.again();
        s.owed = true;
    }
    if !out.ready() || ahead >= LIVE_AHEAD_FLUID {
        // (woken by the outbox, and by the main machine's answer; not for long, as the word of
        // it may have come just before this waits)
        return wait(w, 10);
    }
    let now_ms = tick_ms();
    if now_ms < s.next_at {
        return wait(w, s.next_at - now_ms);
    }
    let head = LiveFrame { session: String::from(a.session), n: s.n + 1, time: now(), inputs: s.inputs, input_error: s.input_error.clone(), run: a.run, fluid: true, ..LiveFrame::default() };
    let shown = match screen::grab_screen(a.scratch, a.screen) {
        Ok(shown) => shown,
        Err(e) => {
            // (the machine is locked, the tool failed: said, and looked at again a little later)
            s.painter.again();
            if out.put(head.n, alloc::vec![proto::live_message(&LiveFrame { error: e, ..head }, &[])]) {
                s.n += 1;
            }
            s.owed = true;
            s.next_at = tick_ms() + 2000;
            return;
        }
    };
    noted(s, &shown);
    let moved = shown.screen != s.shown || s.layout != s.sent_layout;
    let (width, height) = (shown.grab.width, shown.grab.height);
    // (the main machine falls behind: its own line carries less than this one)
    let budget = s.outbox.as_ref().map_or(0, Outbox::budget) / if ahead > LIVE_AHEAD_FLUID / 2 { 2 } else { 1 };
    let painted = s.painter.paint(shown.grab, budget, now_ms.max(1));
    if painted.changed {
        s.busy_at = now_ms;
    }
    s.next_at = now_ms + pace_fluid(now_ms - s.busy_at < IDLE_AFTER || s.painter.rough());
    if painted.patches.is_empty() && !s.owed && !moved {
        return;
    }
    (s.shown, s.sent_layout) = (shown.screen, s.layout);
    let mut frame = LiveFrame { width, height, screens: s.screens.clone(), screen: s.shown, layout: s.layout, whole: painted.whole, ..head };
    // (what does not fit into one message goes before it, in parts)
    let mut messages = Vec::new();
    let mut pack = Vec::new();
    for p in &painted.patches {
        if !pack.is_empty() && pack.len() + paint::size(p) > LIVE_MSG_MAX - 8192 {
            messages.push(proto::live_message(&LiveFrame { part: true, screens: Vec::new(), ..frame.clone() }, &pack));
            pack.clear();
        }
        paint::write(core::slice::from_ref(p), &mut pack);
    }
    frame.parts = messages.len() as u32;
    messages.push(proto::live_message(&frame, &pack));
    if !s.outbox.as_ref().is_some_and(|out| out.put(frame.n, messages)) {
        // (the frame before did not arrive, and this one builds on it: the next step hears
        // that and begins anew, with this number)
        s.owed = true;
        return;
    }
    s.n += 1;
    // (an input_error stays in the frames until a step works again: the next frame is there
    // too soon for anyone to read it in this one)
    s.owed = false;
}

/// Send a frame: the tiles that travel in the messages and do not fit into the frame's go
/// before it, in parts (LiveFrame::part).
fn send(w: &Worker, relay: &bb_core::client::Relay, channel: &str, aad: &[u8], f: &LiveFrame, packs: &[Vec<u8>]) -> Result<(), String> {
    let seal = |m: &[u8]| crypt::seal(&w.pair, aad, m);
    if let Some((last, before)) = packs.split_last() {
        for p in before {
            let part = LiveFrame { session: f.session.clone(), n: f.n, time: f.time, run: f.run, part: true, ..LiveFrame::default() };
            relay.ch_append(channel, &seal(&proto::live_message(&part, p))).map_err(|e| format!("{}", e))?;
        }
        relay.ch_append(channel, &seal(&proto::live_message(f, last))).map_err(|e| format!("{}", e))?;
    } else {
        relay.ch_append(channel, &seal(&proto::live_message(f, &[]))).map_err(|e| format!("{}", e))?;
    }
    Ok(())
}

/// The mouse and keyboard of an order, each mapped with the picture it was made on (the last
/// one of its screen this view showed): a click on the picture of one screen lands there, also
/// when the picture of another one came meanwhile.  A place on a picture this view did not
/// show (of a screen that is gone, or before the screens changed) is passed over -- a release
/// there lets go of a button this view holds where the pointer is, not at that place (a drag
/// ends where it went, not on another screen).  `told`: the main machine names the screen of
/// each step (it asked for the tiles inline, from 0.1.13 on) -- one before names none, and its
/// steps are mapped with the picture shown last.
fn take_steps(w: &Arc<Worker>, session: &str, s: &mut Sent, clip: &mut Clip, events: &[Input], told: bool) -> Result<(), String> {
    for e in events {
        if clip::is(e) {
            let (pic, place) = (s.pic, s.place);
            if !clip.step(w, session, e, |k| deliver(w, session, s, &bb_exec::input::acts(core::slice::from_ref(k), pic)?, pic, place)) {
                return Ok(());
            }
            continue;
        }
        let pointer = !matches!(e.kind.as_str(), "key" | "text");
        let made_on = if !pointer {
            None
        } else if told {
            s.pictures.iter().find(|p| p.0 == e.screen).filter(|_| e.layout == s.layout)
        } else {
            s.pictures.last()
        };
        let (pic, place) = match made_on {
            Some(p) => (p.1, p.2),
            None if pointer && e.kind != "up" => continue,
            None => (s.pic, s.place),
        };
        let mut acts = bb_exec::input::acts(core::slice::from_ref(e), pic)?;
        if pointer && made_on.is_none() {
            let held = s.held;
            acts.retain(|a| matches!(a, Act::Button { button, down: false, .. } if held & (1u8 << (*button).min(2)) != 0));
            for a in &mut acts {
                if let Act::Button { x, y, .. } = a {
                    (*x, *y) = s.at;
                }
            }
        }
        deliver(w, session, s, &acts, pic, place)?;
    }
    Ok(())
}

/// a picture of the live view taken: what it shows, for the places made on it -- where the
/// screens changed, in a layout of its own, and those of the one before are gone
fn noted(s: &mut Sent, shown: &Shown) {
    if shown.screens != s.screens {
        s.pictures.clear();
        s.screens = shown.screens.clone();
        s.layout = s.layout.wrapping_add(1);
    }
    s.pictures.retain(|p| p.0 != shown.screen);
    s.pictures.push((shown.screen, (shown.grab.width, shown.grab.height), shown.place));
}

/// Do the steps of the mouse and keyboard one by one, each while the view is held: once the
/// worker took the view's stop (order), not one more of its steps reaches the screen.  The
/// buttons pressed are noted, so that they are let go at its end.  While a button an earlier
/// view held is not let go (View::stuck), no step goes: a move would be a drag of it, and its
/// release, tried again, would take the pointer away from what this view does.
fn deliver(w: &Worker, session: &str, s: &mut Sent, acts: &[Act], pic: (u32, u32), place: Place) -> Result<(), String> {
    for a in acts {
        let mut v = w.live.lock();
        if v.stop || v.session != session {
            break;
        }
        if v.stuck.mask != 0 {
            v.stuck.next = 0;
            retry_stuck(&mut v);
            if v.stuck.mask != 0 {
                return Err(String::from("a mouse button an earlier view held down could not be let go yet: the mouse and keyboard wait until it is"));
            }
        }
        bb_exec::input::deliver(core::slice::from_ref(a), pic, place)?;
        drop(v);
        // (where the pointer is: a key or text leaves it, and the picture its place is in)
        match a {
            Act::Button { x, y, button, down, .. } => {
                let bit = 1u8 << (*button).min(2);
                if *down {
                    s.held |= bit;
                } else {
                    s.held &= !bit;
                }
                (s.at, s.pic, s.place) = ((*x, *y), pic, place);
            }
            Act::Move { x, y } | Act::Wheel { x, y, .. } => (s.at, s.pic, s.place) = ((*x, *y), pic, place),
            Act::Key { .. } | Act::Text(_) => {}
        }
    }
    Ok(())
}

/// Let go of the mouse buttons the view holds down: at its end (also when the main machine
/// went quiet in the middle of a drag), or when its owner switched the mouse and keyboard off.
/// A release that does not go out goes to View::stuck and is tried again (a button left down
/// would make the next view's first move a drag).  Called with the view held.
fn release(s: &mut Sent, v: &mut View) {
    if s.held != 0 {
        let left = let_go(Stuck { mask: s.held, at: s.at, pic: s.pic, place: s.place, next: 0 });
        s.held = 0;
        if left != 0 {
            plat::log_warn("worker", "a mouse button the main machine pressed here could not be let go yet: it is tried again");
            v.stuck = Stuck { mask: v.stuck.mask | left, at: s.at, pic: s.pic, place: s.place, next: tick_ms() + 1000 };
        }
    }
}

/// Try again to let go of the buttons whose release did not go out (View::stuck), once a
/// second at most.  The view that runs meanwhile holds none (deliver takes no step of it
/// before).  Called with the view held.
fn retry_stuck(v: &mut View) {
    if v.stuck.mask != 0 && tick_ms() >= v.stuck.next {
        v.stuck.mask = let_go(v.stuck);
        v.stuck.next = tick_ms() + 1000;
    }
}

/// let go of the buttons `b.mask` -> those whose release did not go out (none when whoever sits
/// at the machine ended the desktop's session: it let go of them itself)
fn let_go(b: Stuck) -> u8 {
    let mut left = 0;
    for n in 0..3u8 {
        if b.mask & (1 << n) != 0 && bb_exec::input::deliver(&[Act::Button { x: b.at.0, y: b.at.1, button: n, down: false, count: 1 }], b.pic, b.place).is_err() && !screen::stopped_here() {
            left |= 1 << n;
        }
    }
    left
}

/// wait up to `ms` for an order of the view
fn wait(w: &Worker, ms: u64) {
    let v = w.live.lock();
    if v.events.is_empty() && !v.stop {
        let _ = w.live_wake.wait_timeout(v, Some(ms as u32));
    }
}

fn ended(s: &Sent) {
    plat::log_info("worker", &format!("the live view of this screen ended ({} pictures, {} uses of the mouse and keyboard)", s.n, s.inputs));
}

/// a frame and the packs of tiles that go with it
type Framed = (LiveFrame, Vec<Vec<u8>>);

/// Look at the screen (`screen`: all of them, or the n-th) -> the frame to send when it changed
/// (or one is owed), None when it did not.  The tiles that changed are at the relay then -- or,
/// `inline`, in the packs that go with the frame (proto::live_message; the last one in the
/// frame's message, the others in parts before it): each tile the last frame did not have.
#[allow(clippy::too_many_arguments)]
fn frame(w: &Worker, relay: &bb_core::client::Relay, scratch: &str, s: &mut Sent, session: &str, run: u64, inline: bool, screen: u32) -> Result<Option<Framed>, String> {
    let shown = screen::grab_screen(scratch, screen)?;
    noted(s, &shown);
    let Shown { grab: g, screen: shown, .. } = shown;
    let (gx, gy) = (g.width.div_ceil(proto::LIVE_TILE), g.height.div_ceil(proto::LIVE_TILE));
    let same_size = s.last.as_ref().is_some_and(|l| l.width == g.width && l.height == g.height);
    // (what the main machine has: the tiles of the last frame)
    let had: BTreeSet<[u8; 32]> = if same_size { s.tiles.iter().copied().collect() } else { BTreeSet::new() };
    if !same_size {
        s.tiles = alloc::vec![[0u8; 32]; (gx * gy) as usize];
    }
    let mut changed = false;
    let mut pack: Vec<u8> = Vec::new();
    // (taken as the relay's only once it has them)
    let mut packed: Vec<[u8; 32]> = Vec::new();
    let mut packs: Vec<Vec<u8>> = Vec::new();
    // (what a message holds of tiles: the rest of it is the frame's own text, 64 hex digits a
    // tile and a little more -- a screen of many tiles leaves less room)
    let room = LIVE_MSG_MAX.saturating_sub((gx * gy) as usize * 64 + 8192).max(256 << 10);
    for ty in 0..gy {
        for tx in 0..gx {
            if same_size && s.last.as_ref().is_some_and(|l| screen::tile_same(l, &g, tx, ty)) {
                continue;
            }
            changed = true;
            let plain = screen::tile_encode(&g, tx, ty);
            let id = w.data.id(&plain);
            s.tiles[(ty * gx + tx) as usize] = id;
            if inline {
                if !had.contains(&id) && !packed.contains(&id) {
                    if !pack.is_empty() && pack.len() + 36 + plain.len() > room {
                        packs.push(core::mem::take(&mut pack));
                    }
                    pack_add(&mut pack, &id, &plain);
                    packed.push(id);
                }
            } else if !s.uploaded.contains(&id) && !packed.contains(&id) {
                pack_add(&mut pack, &id, &w.data.seal(&id, &plain));
                packed.push(id);
                if pack.len() >= PACK_MAX {
                    relay.blobs_put(&pack).map_err(|e| format!("{}", e))?;
                    pack.clear();
                    s.uploaded.extend(packed.drain(..));
                }
            }
        }
    }
    if inline {
        if !pack.is_empty() {
            packs.push(pack);
        }
    } else if !pack.is_empty() {
        relay.blobs_put(&pack).map_err(|e| format!("{}", e))?;
        s.uploaded.extend(packed.drain(..));
    }
    if changed {
        s.busy_at = tick_ms();
    }
    // (another screen shown, or the screens changed: a frame says so, whatever the pixels)
    let moved = shown != s.shown || s.layout != s.sent_layout;
    let due = changed || s.owed || moved;
    s.last = Some(g);
    (s.shown, s.sent_layout) = (shown, s.layout);
    if !due {
        return Ok(None);
    }
    let last = s.last.as_ref().map_or((0, 0), |g| (g.width, g.height));
    let tiles: String = s.tiles.iter().map(|id| crypto::hex(id)).collect();
    let f = LiveFrame {
        session: String::from(session),
        n: s.n + 1,
        time: now(),
        width: last.0,
        height: last.1,
        tiles,
        inputs: s.inputs,
        input_error: s.input_error.clone(),
        run,
        screens: s.screens.clone(),
        screen: s.shown,
        layout: s.layout,
        ..LiveFrame::default()
    };
    Ok(Some((f, packs)))
}
