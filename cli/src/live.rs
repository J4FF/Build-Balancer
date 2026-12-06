// live -- the live view of a worker's screen on the main machine, with its mouse and keyboard
//
//   Live::open(ctx, worker)   check the worker can, empty its live channel, ask for the view
//   live.orders()             a LiveOrders, which sends the mouse and keyboard (it may go to
//                             another thread: live.next waits)
//   live.next(wait)           the next frame: its new tiles fetched and put in place
//   live.picture()            the screen as it is now: width, height, B, G, R, 255 pixels
//   live.stop()               end the view at the worker, remove its channel
//
// The worker sends a frame whenever its screen changed (proto::ORDER_LIVE, LiveFrame): a list
// of tiles.  The tiles that are new travel in its messages (asked for with "inline"; a worker
// before 0.1.13 puts each at the relay as a blob of the data key, fetched from there).  Each
// message of a batch is read, the newest frame shown: a tile the frames in between brought is
// one it may name.  Each frame is answered with the number of it ("seen"), which lets the
// worker send the next ones; an order every KEEP_MS keeps the view open while nothing changes.
//   live.orders().set_screen(n)   show all screens (0) or the n-th of LiveFrame::screens

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::Ordering::Relaxed;
use core::sync::atomic::{AtomicU32, AtomicU64};

use bb_core::client::Relay;
use bb_core::crypt::{self, DataKey};
use bb_core::j::{self, Json, Value};
use bb_core::proto::{self, Input, LiveFrame, LIVE_TILE};
use bb_core::util::tick_ms;
use bb_exec::screen;

use crate::conf::{Ctx, PairedWorker};

/// an order this often keeps the view open while nothing changes on the screen
const KEEP_MS: u64 = 8000;
/// the most one tile's blob may hold
const TILE_MAX: usize = 1 << 20;

/// What goes to the worker in a live view: the mouse and keyboard, that a frame came, its
/// end.  A clone sends on the same view (with a connection of its own).
pub struct LiveOrders {
    relay: Relay,
    key: [u8; 32],
    inbox: String,
    aad: Vec<u8>,
    session: String,
    /// the last frame here, its run of the view at the worker (LiveFrame::run), and when the
    /// last order went (tick_ms)
    seen: Arc<AtomicU64>,
    run: Arc<AtomicU64>,
    sent_at: Arc<AtomicU64>,
    /// the screen asked for: 0 all, n the n-th of LiveFrame::screens
    screen: Arc<AtomicU32>,
}

impl Clone for LiveOrders {
    fn clone(&self) -> LiveOrders {
        LiveOrders {
            relay: self.relay.fork(),
            key: self.key,
            inbox: self.inbox.clone(),
            aad: self.aad.clone(),
            session: self.session.clone(),
            seen: self.seen.clone(),
            run: self.run.clone(),
            sent_at: self.sent_at.clone(),
            screen: self.screen.clone(),
        }
    }
}

impl LiveOrders {
    /// show all screens (0) or the n-th of LiveFrame::screens from the next order on
    pub fn set_screen(&self, n: u32) {
        self.screen.store(n, Relaxed);
    }

    /// use the worker's mouse and keyboard (none: only say which frame is here); before the
    /// first frame came they are used by no one
    pub fn send(&self, events: &[Input]) -> Result<(), String> {
        let mut fields = j::obj([
            ("session", j::s(&self.session)),
            ("seen", j::n(self.seen.load(Relaxed))),
            ("run", j::n(self.run.load(Relaxed))),
            ("inline", Value::Bool(true)),
            ("screen", j::n(self.screen.load(Relaxed) as u64)),
        ]);
        if !events.is_empty() {
            fields.insert("events", Value::Array(events.iter().map(|e| e.to_json()).collect()));
        }
        self.order(fields)
    }

    /// end the view at the worker
    pub fn stop(&self) -> Result<(), String> {
        self.order(j::obj([("session", j::s(&self.session)), ("stop", Value::Bool(true))]))
    }

    fn order(&self, fields: Value) -> Result<(), String> {
        let order = proto::order(proto::ORDER_LIVE, fields);
        self.relay.ch_append(&self.inbox, &crypt::seal(&self.key, &self.aad, j::text(&order).as_bytes()))?;
        self.sent_at.store(tick_ms(), Relaxed);
        Ok(())
    }
}

/// a live view of a worker's screen, as far as it came
pub struct Live {
    pub worker: PairedWorker,
    relay: Relay,
    data: DataKey,
    key: [u8; 32],
    channel: String,
    after: u64,
    orders: LiveOrders,
    /// whether the worker lets the mouse and keyboard be used (its status when the view opened)
    pub control: bool,
    width: u32,
    height: u32,
    /// B, G, R, 255 for each pixel, the top row first
    px: Vec<u8>,
    tiles: Vec<[u8; 32]>,
    /// the tiles in place, as they travel (a frame may name one again at another place)
    have: BTreeMap<[u8; 32], Vec<u8>>,
    /// tiles that came in parts before their frame, which has not come yet
    pending: BTreeMap<[u8; 32], Vec<u8>>,
    /// the last frame that came
    pub frame: LiveFrame,
}

impl Live {
    /// Ask a worker for the live view of its screen (it sends its first frame at once).
    /// `control`: the mouse and keyboard are wanted -- refused before the view opens where
    /// the worker's owner switched them off.
    pub fn open(ctx: &Ctx, worker: &PairedWorker, control: bool) -> Result<Live, String> {
        let v = crate::fleet::fleet(ctx)?.into_iter().find(|v| v.paired.id == worker.id).ok_or_else(|| format!("\"{}\" is no longer paired", worker.name))?;
        let Some(s) = v.status.as_ref().filter(|_| v.online) else {
            return Err(match crate::fleet::hint(&v) {
                Some(h) => format!("\"{}\" is not there: {}", worker.name, h),
                None => format!("\"{}\" is offline", worker.name),
            });
        };
        if !s.knows_live() {
            return Err(format!("\"{}\" runs version {}, which shows no live view of its screen yet: `bb update -w {}` first", worker.name, s.version, worker.name));
        }
        if !s.shots {
            return Err(format!("the owner of \"{}\" switched pictures of its screen off (there: bb-worker config --screenshots yes)", worker.name));
        }
        if control && !s.control {
            return Err(format!("the owner of \"{}\" switched its mouse and keyboard off (there: bb-worker config --control yes)", worker.name));
        }
        let key = ctx.pair_key(worker).ok_or("the worker's key is damaged")?;
        let inbox = proto::inbox(&worker.id);
        let channel = proto::live_channel(&ctx.main.id, &worker.id);
        // (what an earlier view left there is not this one's)
        let _ = ctx.relay.ch_delete(&channel);
        let orders = LiveOrders {
            relay: ctx.relay.fork(),
            key,
            aad: crypt::aad(&ctx.main.id, &inbox),
            inbox,
            session: bb_core::util::new_id("l"),
            seen: Arc::new(AtomicU64::new(0)),
            run: Arc::new(AtomicU64::new(0)),
            sent_at: Arc::new(AtomicU64::new(0)),
            screen: Arc::new(AtomicU32::new(0)),
        };
        orders.send(&[])?;
        Ok(Live {
            worker: worker.clone(),
            relay: ctx.relay.fork(),
            data: ctx.data.clone(),
            key,
            channel,
            after: 0,
            orders,
            control: s.control,
            width: 0,
            height: 0,
            px: Vec::new(),
            tiles: Vec::new(),
            have: BTreeMap::new(),
            pending: BTreeMap::new(),
            frame: LiveFrame::default(),
        })
    }

    /// what sends the mouse and keyboard to this view
    pub fn orders(&self) -> LiveOrders {
        self.orders.clone()
    }

    /// Wait up to `wait` seconds for the next frame -> it, once its picture is in place here
    /// (a frame with an error has none); None when none came.
    pub fn next(&mut self, wait: u32) -> Result<Option<LiveFrame>, String> {
        if tick_ms().saturating_sub(self.orders.sent_at.load(Relaxed)) >= KEEP_MS {
            self.orders.send(&[])?;
        }
        let wait = wait.min((KEEP_MS / 1000) as u32);
        let msgs = self.relay.ch_read(&self.channel, self.after, wait)?;
        let aad = crypt::aad(&self.worker.id, &self.channel);
        // the newest frame; the tiles of the messages up to it, and of parts after it (of a
        // frame still to come)
        let mut newest: Option<LiveFrame> = None;
        let mut upto: BTreeMap<[u8; 32], Vec<u8>> = BTreeMap::new();
        let mut later: BTreeMap<[u8; 32], Vec<u8>> = BTreeMap::new();
        let mut read = self.after;
        for (seq, sealed) in msgs {
            read = seq;
            let Some((f, tiles)) = crypt::open(&self.key, &aad, &sealed).and_then(|p| proto::live_message_read(&p).map(|(f, t)| (f, t.into_iter().map(|(id, b)| (id, b.to_vec())).collect::<Vec<_>>()))) else { continue };
            if f.session != self.orders.session {
                continue;
            }
            later.extend(tiles);
            if !f.part {
                upto.append(&mut later);
                newest = Some(f);
            }
        }
        let Some(f) = newest else {
            self.pending.append(&mut later);
            self.after = read;
            return Ok(None);
        };
        // (said at once: the worker looks at its screen again while this one is put in place)
        self.orders.seen.store(f.n, Relaxed);
        self.orders.run.store(f.run, Relaxed);
        self.orders.send(&[])?;
        let earlier = core::mem::take(&mut self.pending);
        if f.error.is_empty() {
            let mut known = earlier.clone();
            known.append(&mut upto);
            // (a frame whose tiles did not all come is read again next time, with the messages
            // before it in the batch)
            if let Err(e) = self.apply(&f, known) {
                self.pending = earlier;
                return Err(e);
            }
        }
        self.pending = later;
        self.after = read;
        self.frame = f.clone();
        Ok(Some(f))
    }

    /// Put a frame's new tiles in place: from `known` (what the messages brought), from those
    /// in place already, or from the relay.
    fn apply(&mut self, f: &LiveFrame, mut known: BTreeMap<[u8; 32], Vec<u8>>) -> Result<(), String> {
        let ids = f.tile_ids().ok_or("a picture of the live view is damaged")?;
        let resized = f.width != self.width || f.height != self.height;
        let new: Vec<usize> = (0..ids.len()).filter(|&i| resized || ids[i] != self.tiles[i]).collect();
        if new.is_empty() {
            return Ok(());
        }
        let mut want: Vec<[u8; 32]> = new.iter().map(|&i| ids[i]).filter(|id| !known.contains_key(id) && !self.have.contains_key(id)).collect();
        want.sort();
        want.dedup();
        let mut missing = 0;
        // (a request of a few MB at most: a tile is a fraction of one)
        for part in want.chunks(64) {
            self.relay.blobs_get(part, &mut |id, blob| match blob.and_then(|b| self.data.open(id, b, TILE_MAX)) {
                Some(plain) => {
                    known.insert(*id, plain);
                }
                None => missing += 1,
            })?;
        }
        if missing > 0 {
            return Err(format!("{} pieces of the picture are missing at the relay", missing));
        }
        // (each decoded before any is put in place: a damaged one leaves the picture as it was)
        let gx = f.width.div_ceil(LIVE_TILE);
        let mut decoded = Vec::with_capacity(new.len());
        for &i in &new {
            let (tx, ty) = (i as u32 % gx, i as u32 / gx);
            let (x, y, w, h) = screen::tile_rect(f.width, f.height, tx, ty);
            let plain = known.get(&ids[i]).or_else(|| self.have.get(&ids[i]));
            let px = plain.and_then(|p| screen::tile_decode(p, w, h)).ok_or("a piece of the picture is damaged")?;
            decoded.push((i, x, y, w, h, px));
        }
        if resized {
            (self.width, self.height) = (f.width, f.height);
            self.px = alloc::vec![0u8; (f.width * f.height * 4) as usize];
            self.tiles = alloc::vec![[0u8; 32]; ids.len()];
        }
        for (i, x, y, w, h, px) in decoded {
            for r in 0..h {
                let to = (((y + r) * f.width + x) * 4) as usize;
                let from = (r * w * 4) as usize;
                self.px[to..to + (w * 4) as usize].copy_from_slice(&px[from..from + (w * 4) as usize]);
            }
            self.tiles[i] = ids[i];
        }
        // the tiles in place now, kept as they travel
        let mut old = core::mem::take(&mut self.have);
        for id in &ids {
            if !self.have.contains_key(id)
                && let Some(t) = known.remove(id).or_else(|| old.remove(id))
            {
                self.have.insert(*id, t);
            }
        }
        Ok(())
    }

    /// the screen as the last frame showed it: width, height, B, G, R, 255 for each pixel
    pub fn picture(&self) -> (u32, u32, &[u8]) {
        (self.width, self.height, &self.px)
    }

    /// the screen as the last frame showed it, as a PNG file
    pub fn png(&self) -> Vec<u8> {
        screen::png(self.width, self.height, &self.px)
    }

    /// End the view: the worker stops looking at its screen, the channel goes.
    pub fn stop(self) {
        let _ = self.orders.stop();
        let _ = self.relay.ch_delete(&self.channel);
    }
}

/// One step on the command line -> the Input it is: "click X Y [right|middle] [double]",
/// "down X Y", "up X Y", "move X Y", "scroll X Y [NOTCHES]" (positive up), "key CTRL+S",
/// "type TEXT".
pub fn parse_input(words: &[String]) -> Result<Input, String> {
    let usage = "click X Y [right|middle] [double], down|up|move X Y, scroll X Y [NOTCHES], key KEY (ctrl+s, enter, alt+f4), type TEXT";
    let kind = words.first().map(|w| w.to_ascii_lowercase()).ok_or(usage)?;
    let num = |i: usize, what: &str| -> Result<i32, String> { words.get(i).and_then(|w| w.parse::<i32>().ok()).ok_or_else(|| format!("{} needs {} (a whole number): {}", kind, what, usage)) };
    let mut e = Input { kind: kind.clone(), ..Input::default() };
    match kind.as_str() {
        "click" | "down" | "up" | "move" => {
            (e.x, e.y) = (num(1, "X")?, num(2, "Y")?);
            for w in &words[3..] {
                match w.to_ascii_lowercase().as_str() {
                    "right" | "middle" | "left" if kind != "move" => e.button = w.to_ascii_lowercase(),
                    "double" if kind == "click" => e.count = 2,
                    other => return Err(format!("{} does not take \"{}\": {}", kind, other, usage)),
                }
            }
        }
        "scroll" | "wheel" => {
            e.kind = String::from("wheel");
            (e.x, e.y) = (num(1, "X")?, num(2, "Y")?);
            e.dy = if words.len() > 3 { num(3, "NOTCHES")? } else { -3 } * 120;
        }
        "key" => {
            let combo = words.get(1).ok_or_else(|| format!("key needs a key: {}", usage))?.to_ascii_lowercase();
            let mut parts: Vec<String> = combo.split('+').map(String::from).collect();
            e.key = parts.pop().unwrap_or_default();
            if e.key == "return" {
                e.key = String::from("enter");
            }
            if e.key == "esc" {
                e.key = String::from("escape");
            }
            if !proto::key_known(&e.key) {
                return Err(format!("no such key: {} (one of {}, a letter or a digit)", e.key, proto::KEYS.join(", ")));
            }
            e.mods = parts;
        }
        "type" | "text" => {
            e.kind = String::from("text");
            e.text = words[1..].join(" ");
            if e.text.is_empty() {
                return Err(format!("type needs the text: {}", usage));
            }
        }
        _ => return Err(String::from(usage)),
    }
    Ok(e)
}
