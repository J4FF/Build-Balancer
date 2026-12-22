// live -- the live view of a worker's screen on the main machine, with its mouse and keyboard
//
//   Live::open(ctx, worker, control, fluid)   check the worker can, empty its live channel, ask
//                             for the view
//   live.orders()             a LiveOrders, which sends the mouse and keyboard (it may go to
//                             another thread: live.next waits)
//   live.next(wait, look)     the newest frame that came since, and what look(frame, width,
//                             height, B, G, R, 255 pixels) makes of its picture
//   live.clips()              what became of the texts pasted and copied (ClipReply), which
//                             next() does not wait beyond
//   live.stop()               end the view at the worker, remove its channel
//
// The worker sends a frame whenever its screen changed (proto::ORDER_LIVE, LiveFrame).  In a
// fluid view (a worker from 0.1.14 on) its message holds the pieces that changed, rough while
// something moves and sharp once it rests (bb_exec::paint): they are put in place together
// when all of the frame is there, and a frame that misses something is made up for by a whole
// one the worker is asked for.  Otherwise a frame is a list of tiles; those that are new travel in its messages
// ("inline"; a worker before 0.1.13 puts each at the relay as a blob of the data key, fetched
// from there).  Two threads serve the view, so that nothing waits for anything else: one reads
// the channel and puts the pictures in place, one answers the newest frame with its number
// ("seen"), which lets the worker send the next ones -- and keeps the view open with an order
// every KEEP_MS while nothing changes.  next() only waits for what they bring.
//   live.orders().set_screen(n)   show all screens (0) or the n-th of LiveFrame::screens

use alloc::boxed::Box;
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
use bb_core::proto::{self, ClipReply, Input, LiveFrame, LIVE_TILE};
use bb_core::util::tick_ms;
use bb_exec::{paint, screen};
use plat::sync::{Condvar, Mutex, MutexGuard};

use crate::conf::{Ctx, PairedWorker};

/// an order this often keeps the view open while nothing changes on the screen
const KEEP_MS: u64 = 8000;
/// the most one tile's blob may hold
const TILE_MAX: usize = 1 << 20;
/// the relay may be away for so many tries, RETRY_MS apart, before the view is given up
const TRIES: u32 = 4;
const RETRY_MS: u32 = 1000;
/// how long one request waits for the next message (seconds)
const READ_SECS: u32 = 8;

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
    /// a fluid view, and how often all of the picture was asked for anew
    fluid: bool,
    again: Arc<AtomicU64>,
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
            fluid: self.fluid,
            again: self.again.clone(),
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
        // (a text to be pasted may fill most of a message: each ends its order)
        let mut parts = events.split_inclusive(|e| e.kind == "paste").peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                return self.send_part(part);
            }
            self.send_part(part)?;
        }
        self.send_part(&[])
    }

    fn send_part(&self, events: &[Input]) -> Result<(), String> {
        let mut fields = j::obj([
            ("session", j::s(&self.session)),
            ("seen", j::n(self.seen.load(Relaxed))),
            ("run", j::n(self.run.load(Relaxed))),
            ("inline", Value::Bool(true)),
            ("screen", j::n(self.screen.load(Relaxed) as u64)),
        ]);
        if self.fluid {
            fields.insert("fluid", Value::Bool(true));
            fields.insert("again", j::n(self.again.load(Relaxed)));
        }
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

/// what the threads of a view and its Live share
#[derive(Default)]
struct Shared {
    st: Mutex<State>,
    wake: Condvar,
    /// The picture in place.  It changes together with State::frame, under this lock: the
    /// frame that waits there is always the one the picture shows.  (Taken before `st`'s lock
    /// or alone, never after it.)
    picture: Mutex<paint::Canvas>,
}

/// `f` and the picture just put in place are there for next()
fn show(shared: &Shared, f: LiveFrame, picture: MutexGuard<paint::Canvas>) {
    shared.st.lock().frame = Some(f);
    drop(picture);
    shared.wake.notify_all();
}

#[derive(Default)]
struct State {
    /// the newest frame, until next() takes it
    frame: Option<LiveFrame>,
    /// what became of texts pasted and copied, until clips() takes them
    clips: Vec<ClipReply>,
    /// why the view cannot go on
    error: Option<String>,
    /// a frame came that was not answered yet
    answer: bool,
    stop: bool,
}

/// a live view of a worker's screen, as far as it came
pub struct Live {
    pub worker: PairedWorker,
    relay: Relay,
    channel: String,
    orders: LiveOrders,
    /// whether the worker lets the mouse and keyboard be used (its status when the view opened)
    pub control: bool,
    /// whether it knows how to paste and copy text (Input "paste", "copy")
    pub clip: bool,
    shared: Arc<Shared>,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.shared.st.lock().stop = true;
        self.shared.wake.notify_all();
    }
}

impl Live {
    /// Ask a worker for the live view of its screen (it sends its first frame at once).
    /// `control`: the mouse and keyboard are wanted -- refused before the view opens where
    /// the worker's owner switched them off.  `fluid`: for someone who watches; else every
    /// frame is the screen as it is, to the pixel.
    pub fn open(ctx: &Ctx, worker: &PairedWorker, control: bool, fluid: bool) -> Result<Live, String> {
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
        // (straight to the worker and back where it can be reached so)
        let relay = crate::direct::Soon::ask(ctx, &v).end().unwrap_or_else(|| ctx.relay.fork());
        // (what an earlier view left there is not this one's)
        let _ = relay.ch_open(&channel);
        let orders = LiveOrders {
            relay: relay.fork(),
            key,
            aad: crypt::aad(&ctx.main.id, &inbox),
            inbox,
            session: bb_core::util::new_id("l"),
            seen: Arc::new(AtomicU64::new(0)),
            run: Arc::new(AtomicU64::new(0)),
            sent_at: Arc::new(AtomicU64::new(0)),
            screen: Arc::new(AtomicU32::new(0)),
            fluid,
            again: Arc::new(AtomicU64::new(0)),
        };
        orders.send(&[])?;
        let shared = Arc::new(Shared::default());
        let reader = Reader {
            relay: relay.fork(),
            data: ctx.data.clone(),
            key,
            aad: crypt::aad(&worker.id, &channel),
            channel: channel.clone(),
            after: 0,
            clips_upto: 0,
            orders: orders.clone(),
            shared: shared.clone(),
            tiles: Vec::new(),
            have: BTreeMap::new(),
            pending: BTreeMap::new(),
            coming: Coming::default(),
            placed: None,
            asked: false,
        };
        // (made before its threads: dropped, it ends them)
        let live = Live { worker: worker.clone(), relay, channel, orders: orders.clone(), control: s.control, clip: s.knows_clip(), shared: shared.clone() };
        let no_thread = || String::from("the system gives no thread for the live view");
        plat::thread_spawn(0, Box::new(move || reader.run())).ok_or_else(no_thread)?;
        plat::thread_spawn(0, Box::new(move || answer(&orders, &shared))).ok_or_else(no_thread)?;
        Ok(live)
    }

    /// what sends the mouse and keyboard to this view
    pub fn orders(&self) -> LiveOrders {
        self.orders.clone()
    }

    /// Wait up to `wait` seconds for a frame that came since the last one was taken -> the
    /// newest, and what `look` makes of it and its picture: width, height, B, G, R, 255 for each
    /// pixel (of a frame with an error: the picture before).  None when none came, or when
    /// clips() has something first.
    pub fn next<T>(&mut self, wait: u32, look: impl FnOnce(&LiveFrame, u32, u32, &[u8]) -> T) -> Result<Option<(LiveFrame, T)>, String> {
        let end = tick_ms() + wait as u64 * 1000;
        let mut st = self.shared.st.lock();
        while st.frame.is_none() {
            if let Some(e) = &st.error {
                return Err(e.clone());
            }
            let left = end.saturating_sub(tick_ms());
            if left == 0 || !st.clips.is_empty() {
                return Ok(None);
            }
            st = self.shared.wake.wait_timeout(st, Some(left as u32)).0;
        }
        drop(st);
        // (it may be a newer one by now; none is taken but here)
        let p = self.shared.picture.lock();
        let Some(f) = self.shared.st.lock().frame.take() else { return Ok(None) };
        let made = look(&f, p.width, p.height, &p.px);
        Ok(Some((f, made)))
    }

    /// What became of the texts pasted and copied since this was asked last.
    pub fn clips(&self) -> Vec<ClipReply> {
        core::mem::take(&mut self.shared.st.lock().clips)
    }

    /// End the view: the worker stops looking at its screen, the channel goes.
    pub fn stop(self) {
        let _ = self.orders.stop();
        let _ = self.relay.ch_delete(&self.channel);
    }
}

/// The thread that answers: the newest frame with its number, and every KEEP_MS at least.
fn answer(orders: &LiveOrders, shared: &Shared) {
    bb_exec::sys::urgent();
    loop {
        let mut st = shared.st.lock();
        loop {
            if st.stop {
                return;
            }
            let idle = tick_ms().saturating_sub(orders.sent_at.load(Relaxed));
            if st.answer || idle >= KEEP_MS {
                st.answer = false;
                break;
            }
            st = shared.wake.wait_timeout(st, Some((KEEP_MS - idle) as u32)).0;
        }
        drop(st);
        // (one that does not go out is followed by the next: the reader tells when the relay
        // stays away)
        if orders.send(&[]).is_err() {
            plat::sleep_ms(RETRY_MS);
            shared.st.lock().answer = true;
        }
    }
}

/// the thread that reads the view's channel and puts the pictures in place
struct Reader {
    relay: Relay,
    data: DataKey,
    key: [u8; 32],
    aad: Vec<u8>,
    channel: String,
    after: u64,
    /// the last ClipReply taken (messages may be read again: read())
    clips_upto: u64,
    orders: LiveOrders,
    shared: Arc<Shared>,
    tiles: Vec<[u8; 32]>,
    /// the tiles in place, as they travel (a frame may name one again at another place)
    have: BTreeMap<[u8; 32], Vec<u8>>,
    /// tiles that came in parts before their frame, which has not come yet
    pending: BTreeMap<[u8; 32], Vec<u8>>,
    /// a fluid view: what came of the next frame, the frame in place (run, n), and whether all
    /// of the picture was asked for as none is
    coming: Coming,
    placed: Option<(u64, u64)>,
    asked: bool,
}

/// the parts of a frame that came before it, unpacked
#[derive(Default)]
struct Coming {
    /// the run and number of that frame
    of: (u64, u64),
    parts: u32,
    pieces: Vec<(paint::Rect, paint::Piece)>,
    /// the pixels of the pieces: no more than twice what the picture has (what was copied may
    /// follow sharp in the same frame)
    pixels: u64,
    damaged: bool,
}

impl Reader {
    fn run(mut self) {
        bb_exec::sys::urgent();
        let mut tries = 0;
        while !self.shared.st.lock().stop {
            match self.read() {
                Ok(()) => tries = 0,
                Err(e) => {
                    tries += 1;
                    if tries >= TRIES {
                        self.shared.st.lock().error = Some(e);
                        self.shared.wake.notify_all();
                        return;
                    }
                    plat::sleep_ms(RETRY_MS);
                }
            }
        }
    }

    /// a frame is there: its number goes back (said before its picture is put in place, so
    /// the worker takes the next one meanwhile)
    fn seen(&self, f: &LiveFrame) {
        self.orders.seen.store(f.n, Relaxed);
        self.orders.run.store(f.run, Relaxed);
        self.shared.st.lock().answer = true;
        self.shared.wake.notify_all();
    }

    /// the messages that came since the last ones
    fn read(&mut self) -> Result<(), String> {
        let msgs = self.relay.ch_read(&self.channel, self.after, READ_SECS)?;
        // the newest frame of tiles; the tiles of the messages up to it, and of parts after it
        // (of a frame still to come)
        let mut newest: Option<LiveFrame> = None;
        let mut upto: BTreeMap<[u8; 32], Vec<u8>> = BTreeMap::new();
        let mut later: BTreeMap<[u8; 32], Vec<u8>> = BTreeMap::new();
        let mut read = self.after;
        for (seq, sealed) in msgs {
            read = seq;
            let Some(plain) = crypt::open(&self.key, &self.aad, &sealed) else { continue };
            if let Some(c) = proto::clip_message_read(&plain) {
                if c.session == self.orders.session && seq > self.clips_upto {
                    self.clips_upto = seq;
                    self.shared.st.lock().clips.push(c);
                    self.shared.wake.notify_all();
                }
                continue;
            }
            let Some((f, pack)) = proto::live_message_read(&plain) else { continue };
            if f.session != self.orders.session {
                continue;
            }
            if f.fluid {
                self.after = read;
                self.fluid(f, pack);
                continue;
            }
            let Some(tiles) = proto::live_tiles(pack) else { continue };
            later.extend(tiles.into_iter().map(|(id, b)| (id, b.to_vec())));
            if !f.part {
                upto.append(&mut later);
                newest = Some(f);
            }
        }
        let Some(f) = newest else {
            self.pending.append(&mut later);
            self.after = read;
            return Ok(());
        };
        self.seen(&f);
        let earlier = core::mem::take(&mut self.pending);
        if f.error.is_empty() {
            let mut known = earlier.clone();
            known.append(&mut upto);
            // (a frame whose tiles did not all come is read again next time, with the messages
            // before it in the batch)
            if let Err(e) = self.apply(f, known) {
                self.pending = earlier;
                return Err(e);
            }
        } else {
            show(&self.shared, f, self.shared.picture.lock());
        }
        self.pending = later;
        self.after = read;
        Ok(())
    }

    /// A frame of a fluid view, or a part before it.  They are unpacked as they come and put in
    /// place when all of them are there, at once; a frame that is not complete, or builds on
    /// one that is not in place, is not shown: all of the picture is asked for then.
    fn fluid(&mut self, f: LiveFrame, pack: &[u8]) {
        if !f.part {
            self.seen(&f);
        }
        let of = (f.run, f.n);
        if self.coming.of != of {
            self.coming = Coming { of, ..Coming::default() };
        }
        let c = &mut self.coming;
        if f.error.is_empty() && !c.damaged {
            let pieces = paint::read(pack).and_then(|patches| {
                c.pixels += patches.iter().map(|p| p.at.w as u64 * p.at.h as u64).sum::<u64>();
                (c.pixels <= 2 * f.width as u64 * f.height as u64).then_some(patches)?.iter().map(|p| paint::open(p).map(|piece| (p.at, piece))).collect::<Option<Vec<_>>>()
            });
            match pieces {
                Some(p) => c.pieces.extend(p),
                None => (c.damaged, c.pieces) = (true, Vec::new()),
            }
        }
        if f.part {
            c.parts += 1;
            return;
        }
        let c = core::mem::take(&mut self.coming);
        if !f.error.is_empty() {
            // (no picture: the next one is a whole one)
            return show(&self.shared, f, self.shared.picture.lock());
        }
        let follows = f.whole || self.placed.is_some_and(|(run, n)| (run, n + 1) == of);
        if follows && !c.damaged && c.parts == f.parts {
            let mut p = self.shared.picture.lock();
            if f.whole && p.sized(f.width, f.height).is_none() {
                drop(p);
                self.shared.st.lock().error = Some(format!("the picture of the screen is too large to be shown here ({} x {})", f.width, f.height));
                self.shared.wake.notify_all();
                return;
            }
            if (p.width, p.height) == (f.width, f.height) && p.put(c.pieces).is_some() {
                (self.placed, self.asked) = (Some(of), false);
                return show(&self.shared, f, p);
            }
        }
        // (asked for once, until a whole one comes -- and again when that one is of no use)
        self.placed = None;
        if !self.asked || f.whole {
            self.asked = true;
            self.orders.again.fetch_add(1, Relaxed);
            self.shared.st.lock().answer = true;
            self.shared.wake.notify_all();
        }
    }

    /// Put a frame's new tiles in place and show it: from `known` (what the messages brought),
    /// from those in place already, or from the relay.
    fn apply(&mut self, f: LiveFrame, mut known: BTreeMap<[u8; 32], Vec<u8>>) -> Result<(), String> {
        let ids = f.tile_ids().ok_or("a picture of the live view is damaged")?;
        let (width, height) = {
            let c = self.shared.picture.lock();
            (c.width, c.height)
        };
        let resized = f.width != width || f.height != height || self.tiles.len() != ids.len();
        let new: Vec<usize> = (0..ids.len()).filter(|&i| resized || ids[i] != self.tiles[i]).collect();
        if new.is_empty() {
            show(&self.shared, f, self.shared.picture.lock());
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
            self.tiles = alloc::vec![[0u8; 32]; ids.len()];
        }
        {
            let mut c = self.shared.picture.lock();
            c.sized(f.width, f.height).ok_or("a picture of the live view is damaged")?;
            for (i, x, y, w, h, px) in decoded {
                c.put(alloc::vec![(paint::Rect { x, y, w, h }, paint::Piece::Pixels(px))]).ok_or("a piece of the picture is damaged")?;
                self.tiles[i] = ids[i];
            }
            show(&self.shared, f, c);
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
