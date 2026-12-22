// clip -- text between the clipboard here and the main machine's, in the live view
// (proto::Input "paste" and "copy", answered with a proto::ClipReply)
//
// A clipboard often holds passwords, and this machine may be someone else's.  So nothing goes
// from one to the other by itself:
//   paste   the text comes with the keys the person at the main machine pressed.  It goes into
//           the clipboard here first, then the keys are pressed: a program never pastes what
//           was in there before instead.  Where the text cannot go in, they are not pressed.
//   copy    the keys are pressed, and the text goes back only when they changed the clipboard
//           here, within COPY_MS (a program takes a moment).  Without keys ("Text holen",
//           `bb input W copy`) what is in it now was asked for.
// Both are remote control: where the owner switched that off (Config::no_control) neither is
// done.  The log says that text went over and how much, never the text.
//
// What was copied on this screen itself since the main machine's text can have been copied
// (Input::age) is newer: that is pasted then, as it is -- a picture, a file, text with its
// looks.  For this the clipboard's number is looked at while someone uses the view, not what
// is in it.  When the views end, a text pasted into the clipboard goes out of it again, once
// the program that pastes it had time to read it (STAYS_MS).

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use core::sync::atomic::AtomicU64;
use core::sync::atomic::Ordering::SeqCst;

use bb_core::crypt;
use bb_core::proto::{self, ClipReply, Input};
use bb_core::util::tick_ms;
use bb_exec::clip;

use crate::engine::Worker;

/// how long a program gets to put into the clipboard what is copied
const COPY_MS: u64 = 2_000;
/// how long a paste waits for a copy pressed just before it
const COPY_FIRST_MS: u64 = 700;
/// how long a pasted text stays in the clipboard at least
const STAYS_MS: u64 = 2_500;
/// how often the clipboard's number is looked at, and when again after it could not be
const LOOK_MS: u64 = 400;
const AGAIN_MS: u64 = 10_000;

/// the clipboard in the live views one thread of live.rs serves
#[derive(Default)]
pub struct Clip {
    /// the clipboard's number when it was looked at last (None: not in this view), and when it
    /// is looked at next (tick_ms); when another one was found (0: never in this view)
    known: Option<u64>,
    next: u64,
    changed: u64,
    /// the view was used, not only watched
    used: bool,
    /// the last paste or copy taken up (Input::id)
    taken: u64,
    /// counts up with every copy and what makes one before it obsolete, and how many are still
    /// waited for (Copier)
    turn: Arc<AtomicU64>,
    waiting: Arc<AtomicU64>,
    /// a text of the main machine's is in the clipboard, until then at least (tick_ms; 0: none)
    stays: u64,
}

/// whether `e` is one of the clipboard's
pub fn is(e: &Input) -> bool {
    matches!(e.kind.as_str(), "paste" | "copy")
}

/// The keys of a paste or a copy as this system has them: on a Mac Command with V, C or X,
/// whatever was pressed at the main machine.  None: no keys to press.
fn keys(e: &Input) -> Option<Input> {
    let mac = cfg!(target_os = "macos");
    let paste = e.kind == "paste";
    if e.key.is_empty() && !paste {
        return None;
    }
    let mut k = Input { kind: String::from("key"), key: e.key.clone(), mods: e.mods.clone(), ..Input::default() };
    if mac || e.key.is_empty() {
        k.key = String::from(if paste { "v" } else if e.key == "x" { "x" } else { "c" });
        k.mods = alloc::vec![String::from(if mac { "super" } else { "ctrl" })];
    }
    Some(k)
}

impl Clip {
    /// another view begins (a text pasted in the one before just now stays for a moment, and
    /// goes with this one)
    pub fn begin(&mut self) {
        // (a copy of the view before is none of this one's)
        self.turn.fetch_add(1, SeqCst);
        if !self.stays() {
            clip::release();
        }
        (self.known, self.next, self.changed, self.used, self.taken) = (None, 0, 0, false, 0);
    }

    /// The view's steps, before they are done: from the first that is more than a move of the
    /// pointer on, the clipboard's number is looked at (tick()).
    pub fn steps(&mut self, events: &[Input]) {
        self.used |= events.iter().any(|e| e.kind != "move");
    }

    /// Now and then, while someone watches the view and uses it: whether something was copied
    /// here.
    pub fn tick(&mut self) {
        if self.used && tick_ms() >= self.next && self.look().is_err() {
            self.next = tick_ms() + AGAIN_MS;
        }
    }

    fn look(&mut self) -> Result<(), String> {
        let n = clip::count();
        self.next = tick_ms() + LOOK_MS;
        if let (Some(k), Ok(n)) = (self.known, &n)
            && k != *n
        {
            self.changed = tick_ms();
        }
        self.known = n.as_ref().ok().copied();
        n.map(|_| ())
    }

    /// Do the paste or the copy `e`; `press` presses keys in the view -> whether the steps after
    /// it go on (not when a paste did not happen: they were meant for what it would have
    /// pasted).
    pub fn step(&mut self, w: &Arc<Worker>, session: &str, e: &Input, press: impl FnOnce(&Input) -> Result<(), String>) -> bool {
        self.taken = self.taken.max(e.id);
        let mut r = ClipReply { session: String::from(session), id: e.id, kind: e.kind.clone(), ..ClipReply::default() };
        if e.kind == "copy" {
            if let Err(why) = self.copy(w, e, r.clone(), press) {
                r.error = why;
                send(w, &r);
            }
            return true;
        }
        if let Err(why) = self.paste(e, &mut r, press) {
            r.error = why;
        }
        if r.chars > 0 && r.error.is_empty() {
            plat::log_info("worker", &format!("the main machine pasted a text of {} characters here", r.chars));
        }
        send(w, &r);
        r.error.is_empty() && !r.nothing
    }

    fn paste(&mut self, e: &Input, r: &mut ClipReply, press: impl FnOnce(&Input) -> Result<(), String>) -> Result<(), String> {
        let Some(k) = keys(e) else { return Ok(()) };
        // (copied and pasted again at once: the program has to have copied it)
        let end = tick_ms() + COPY_FIRST_MS;
        while self.waiting.load(SeqCst) > 0 && tick_ms() < end {
            plat::sleep_ms(10);
        }
        self.look()?;
        if e.age > 0 && self.changed != 0 && tick_ms() - self.changed < e.age {
            r.kept = true;
            return press(&k);
        }
        if e.text.is_empty() {
            r.nothing = true;
            return Ok(());
        }
        // (a copy that is still waited for is not to take this text for its own)
        self.turn.fetch_add(1, SeqCst);
        clip::set(&e.text)?;
        self.stays = tick_ms() + STAYS_MS;
        self.known = clip::count().ok();
        press(&k)?;
        self.stays = tick_ms() + STAYS_MS;
        r.chars = e.text.chars().count() as u64;
        Ok(())
    }

    fn copy(&mut self, w: &Arc<Worker>, e: &Input, r: ClipReply, press: impl FnOnce(&Input) -> Result<(), String>) -> Result<(), String> {
        let k = keys(e);
        let before = if k.is_some() { Some(clip::count()?) } else { None };
        let c = Copier { w: w.clone(), r, before, mine: self.turn.fetch_add(1, SeqCst) + 1, turn: self.turn.clone(), waiting: self.waiting.clone() };
        if let Some(k) = k {
            press(&k)?;
        }
        // (on a thread of its own: the view goes on meanwhile)
        self.waiting.fetch_add(1, SeqCst);
        if plat::thread_spawn(0, alloc::boxed::Box::new(move || c.run())).is_none() {
            self.waiting.fetch_sub(1, SeqCst);
            return Err(String::from("the system gives no thread for the clipboard"));
        }
        Ok(())
    }

    /// None of the pastes and copies among `events` that were not taken up is done: `why`.
    pub fn refuse(&mut self, w: &Worker, session: &str, events: &[Input], why: &str) {
        for e in events.iter().filter(|e| is(e)) {
            if e.id > self.taken {
                self.taken = e.id;
                send(w, &ClipReply { session: String::from(session), id: e.id, kind: e.kind.clone(), error: String::from(why), ..ClipReply::default() });
            }
        }
    }

    /// Whether the clipboard is still needed though the view ended: a pasted text stays a
    /// little longer, a copy that is waited for gives up (live.rs' thread waits for both).
    pub fn stays(&self) -> bool {
        tick_ms() < self.stays || self.waiting.load(SeqCst) > 0
    }

    /// The views are over: what was pasted here goes out of the clipboard.
    pub fn end(&mut self) {
        self.stays = 0;
        clip::release();
    }
}

/// waits for the text of one copy and sends it to the main machine
struct Copier {
    w: Arc<Worker>,
    r: ClipReply,
    /// the clipboard's number before the keys (None: what is in it now was asked for)
    before: Option<u64>,
    /// Clip::turn when it was pressed, that turn now, Clip::waiting
    mine: u64,
    turn: Arc<AtomicU64>,
    waiting: Arc<AtomicU64>,
}

impl Copier {
    fn run(mut self) {
        let text = self.wait();
        self.waiting.fetch_sub(1, SeqCst);
        // (the view ended or the owner switched remote control off meanwhile: nothing goes)
        if !allowed(&self.w, &self.r.session) {
            return;
        }
        match text {
            Ok(Some(t)) => {
                self.r.chars = t.chars().count() as u64;
                self.r.text = t;
                plat::log_info("worker", &format!("the main machine took a text of {} characters from the clipboard here{}", self.r.chars, if self.before.is_some() { ", which it copied on this screen" } else { "" }));
            }
            Ok(None) => self.r.nothing = true,
            Err(e) => self.r.error = e,
        }
        send(&self.w, &self.r);
    }

    /// the text copied (None: nothing was, or no text)
    fn wait(&self) -> Result<Option<String>, String> {
        let Some(before) = self.before else { return clip::get() };
        let mut end = tick_ms() + COPY_MS;
        let mut changed = false;
        loop {
            // (another copy, or a paste, came after this one)
            if self.turn.load(SeqCst) != self.mine || !allowed(&self.w, &self.r.session) {
                return Ok(None);
            }
            let n = clip::count()?;
            if n != before {
                if !changed {
                    changed = true;
                    // (some programs empty it first, and put one kind after the other there)
                    end = tick_ms() + 400;
                }
                plat::sleep_ms(40);
                if clip::count()? == n
                    && let Some(t) = clip::get()?
                {
                    return Ok(Some(t));
                }
            }
            if tick_ms() >= end {
                return Ok(None);
            }
            plat::sleep_ms(25);
        }
    }
}

/// whether the view goes on and may use this machine's clipboard
fn allowed(w: &Worker, session: &str) -> bool {
    let off = {
        let c = w.cfg.lock();
        c.no_control || c.no_screenshots
    };
    let v = w.live.lock();
    !off && v.session == session && !v.stop
}

/// the answer, on the view's channel (the relay may be away for a moment)
fn send(w: &Worker, r: &ClipReply) {
    let (me, main) = {
        let c = w.cfg.lock();
        (c.id.clone(), c.main_id.clone())
    };
    let channel = proto::live_channel(&main, &me);
    let sealed = crypt::seal(&w.pair, &crypt::aad(&me, &channel), &proto::clip_message(r));
    let relay = w.relay.fork();
    for _ in 0..3 {
        match relay.ch_append(&channel, &sealed) {
            Ok(_) => return,
            Err(e) => plat::log_warn("worker", &format!("what became of a paste or a copy here did not reach the relay: {}", e)),
        }
        plat::sleep_ms(500);
    }
}
