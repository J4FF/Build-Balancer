// live -- the live view of this machine's screen for the main machine, and its mouse and
// keyboard in it (proto::ORDER_LIVE)
//
// One view at a time: an order of another session takes over from the one before.  Its
// thread takes a picture of the screen every PACE_BUSY ms while something happens (every
// PACE_IDLE ms when nothing has for a while), compares it tile by tile with the last one it
// sent, and sends a LiveFrame to the main machine's live channel when something changed --
// LIVE_AHEAD frames at most beyond the last one the main machine said it has, and for
// LIVE_SECS after its last order.  The tiles that changed go to the relay as blobs of the
// fleet's data key, sealed as a job's files are: the relay sees neither the screen nor what
// is typed.  An order's mouse and keyboard come first (where the owner lets the main machine:
// Config::no_control), and a frame after them comes at once.  Pictures of the screen switched
// off here end the view.  Every view is noted in the worker's log: when it starts and ends,
// and whether the mouse and keyboard were refused.

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use bb_core::client::pack_add;
use bb_core::crypt;
use bb_core::j::{self, Json, Value};
use bb_core::proto::{self, Input, LiveFrame, LIVE_AHEAD, LIVE_SECS};
use bb_core::util::{now, tick_ms};
use bb_exec::screen::{self, Grab};

use crate::engine::Worker;

/// how often the screen is looked at while something happens on it, and when nothing has
/// for IDLE_AFTER ms (a system tool takes the picture on macOS and Linux: slower there)
#[cfg(windows)]
const PACE_BUSY: u64 = 100;
#[cfg(windows)]
const PACE_IDLE: u64 = 400;
#[cfg(not(windows))]
const PACE_BUSY: u64 = 300;
#[cfg(not(windows))]
const PACE_IDLE: u64 = 1000;
const IDLE_AFTER: u64 = 3000;
/// how long the screen gets to show what the mouse and keyboard did before its picture
const SETTLE_MS: u32 = 120;
/// blobs sent to the relay in one request at most (bytes)
const PACK_MAX: usize = 16 << 20;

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
        *view = View { session: String::from(session), running: view.running, ended, ..View::default() };
    }
    view.seen = view.seen.max(j::u64_of(v, "seen"));
    view.until = tick_ms() + LIVE_SECS * 1000;
    view.events.extend(events);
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
}

fn run(w: &Arc<Worker>) {
    let relay = w.relay.fork();
    let (me, main) = {
        let c = w.cfg.lock();
        (c.id.clone(), c.main_id.clone())
    };
    let channel = proto::live_channel(&main, &me);
    let aad = crypt::aad(&me, &channel);
    let scratch = plat::fs::join(&plat::fs::join(&w.dir, "shots"), "live.png");
    let mut s = Sent::default();
    loop {
        // what the view asks for now
        let (session, events, seen) = {
            let mut v = w.live.lock();
            if v.stop || tick_ms() > v.until || w.stopping() || v.session.is_empty() {
                v.running = false;
                if !v.session.is_empty() {
                    v.ended = core::mem::take(&mut v.session);
                }
                v.events.clear();
                v.stop = false;
                break;
            }
            (v.session.clone(), core::mem::take(&mut v.events), v.seen)
        };
        if session != s.session {
            if !s.session.is_empty() {
                ended(&s);
            }
            s = Sent { session: session.clone(), owed: true, busy_at: tick_ms(), ..Sent::default() };
            let control = !w.cfg.lock().no_control;
            plat::log_info("worker", if control { "the main machine watches this screen live, and may use its mouse and keyboard (bb-worker config --control no stops that)" } else { "the main machine watches this screen live" });
        }
        let (no_shots, no_control) = {
            let c = w.cfg.lock();
            (c.no_screenshots, c.no_control)
        };
        if no_shots {
            let error = "pictures of the screen are switched off on this machine (there: bb-worker config --screenshots yes, or the switch in the app)";
            plat::log_info("worker", "the main machine asked for the live view of this screen, and got none: pictures of the screen are switched off here");
            let f = LiveFrame { session: session.clone(), n: s.n + 1, time: now(), error: String::from(error), ..LiveFrame::default() };
            let _ = relay.ch_append(&channel, &crypt::seal(&w.pair, &aad, j::text(&f.to_json()).as_bytes()));
            w.live.lock().stop = true;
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
            } else {
                let pic = s.last.as_ref().map(|g| (g.width, g.height));
                let pic = match pic {
                    Some(p) => Ok(p),
                    None => screen::grab(&scratch).map(|g| (g.width, g.height)),
                };
                match pic.and_then(|p| bb_exec::input::send(&events, p)) {
                    Ok(()) => s.input_error.clear(),
                    Err(e) => {
                        if !s.said_failed {
                            s.said_failed = true;
                            plat::log_warn("worker", &format!("the main machine's mouse and keyboard did nothing here: {}", e));
                        }
                        s.input_error = e;
                    }
                }
                plat::sleep_ms(SETTLE_MS);
            }
        }
        // a frame, if the main machine keeps up and something is to be seen
        let pace = if tick_ms() - s.busy_at < IDLE_AFTER { PACE_BUSY } else { PACE_IDLE };
        if s.n < seen + LIVE_AHEAD {
            match frame(w, &relay, &scratch, &mut s, &session) {
                Ok(Some(f)) => match relay.ch_append(&channel, &crypt::seal(&w.pair, &aad, j::text(&f.to_json()).as_bytes())) {
                    Ok(_) => {
                        s.n = f.n;
                        s.owed = false;
                        s.input_error.clear();
                    }
                    Err(e) => {
                        plat::log_warn("worker", &format!("the live view of the screen did not reach the relay: {}", e));
                        wait(w, 1000);
                        continue;
                    }
                },
                Ok(None) => {}
                Err(e) => {
                    // no picture (the machine is locked, the tool failed): said once, and
                    // looked at again a little later
                    let f = LiveFrame { session: session.clone(), n: s.n + 1, time: now(), inputs: s.inputs, input_error: s.input_error.clone(), error: e, ..LiveFrame::default() };
                    if relay.ch_append(&channel, &crypt::seal(&w.pair, &aad, j::text(&f.to_json()).as_bytes())).is_ok() {
                        s.n = f.n;
                        s.owed = false;
                        s.last = None;
                    }
                    wait(w, 2000);
                    continue;
                }
            }
        }
        wait(w, pace);
    }
    if !s.session.is_empty() {
        ended(&s);
    }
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

/// Look at the screen -> the frame to send when it changed (or one is owed), None when it did
/// not; the tiles that changed are at the relay then.
fn frame(w: &Worker, relay: &bb_core::client::Relay, scratch: &str, s: &mut Sent, session: &str) -> Result<Option<LiveFrame>, String> {
    let g = screen::grab(scratch)?;
    let (gx, gy) = (g.width.div_ceil(proto::LIVE_TILE), g.height.div_ceil(proto::LIVE_TILE));
    let same_size = s.last.as_ref().is_some_and(|l| l.width == g.width && l.height == g.height);
    if !same_size {
        s.tiles = alloc::vec![[0u8; 32]; (gx * gy) as usize];
    }
    let mut changed = false;
    let mut pack: Vec<u8> = Vec::new();
    // (taken as the relay's only once it has them)
    let mut packed: Vec<[u8; 32]> = Vec::new();
    for ty in 0..gy {
        for tx in 0..gx {
            if same_size && s.last.as_ref().is_some_and(|l| screen::tile_same(l, &g, tx, ty)) {
                continue;
            }
            changed = true;
            let plain = screen::tile_encode(&g, tx, ty);
            let id = w.data.id(&plain);
            s.tiles[(ty * gx + tx) as usize] = id;
            if !s.uploaded.contains(&id) && !packed.contains(&id) {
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
    if !pack.is_empty() {
        relay.blobs_put(&pack).map_err(|e| format!("{}", e))?;
        s.uploaded.extend(packed.drain(..));
    }
    if changed {
        s.busy_at = tick_ms();
    }
    let due = changed || s.owed;
    s.last = Some(g);
    if !due {
        return Ok(None);
    }
    let last = s.last.as_ref().map_or((0, 0), |g| (g.width, g.height));
    let tiles: String = s.tiles.iter().map(|id| crypto::hex(id)).collect();
    Ok(Some(LiveFrame { session: String::from(session), n: s.n + 1, time: now(), width: last.0, height: last.1, tiles, inputs: s.inputs, input_error: s.input_error.clone(), error: String::new() }))
}
