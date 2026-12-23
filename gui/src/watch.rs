// watch -- what the person at the main machine is told while nobody looks: a job that ended, a
// machine that went away or came back, room that runs out
//
//   start(dir) -> Arc<Out>     a thread that watches, until out.stop()
//   out.take()                 the messages to show on the screen; each wakes plat::wait
//   out.fleet()                what the main machine's jobs do, for the symbol's menu
//
// It has to leave `bb` alone.  A job's events are read by whoever holds the job's lock; a `bb`
// that follows a job does that itself, and its record says how it ended.  So this looks at the
// records first -- only at those that are new or have not ended, never at all of them: there
// may be thousands -- and asks the relay for a job's events only when its worker no longer
// lists it and its record still says nothing.  The relay is asked for the fleet every STEP
// seconds while a job is on its way that someone wants to hear of, and once a minute else.
//
// What was told is kept (bb_main::notify::Memory): nothing is told twice, also not after this
// program started again.  What happened longer than SINCE before the start is not told.
//
// The message to the phone goes out from a thread of its own, some tries and then no more: a
// service that is slow or gone holds up nothing here.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::Ordering::Relaxed;
use core::sync::atomic::{AtomicBool, AtomicU32};

use bb_core::proto;
use bb_core::util::{dur_text, now, size_text, tick_ms};
use bb_main::conf::{Ctx, JobRec};
use bb_main::fleet::{self, WorkerView};
use bb_main::notify::{self, Memory, Settings};
use plat::sync::{Condvar, Mutex};

use crate::tr::{t, tf};

/// seconds between two looks, and between two at the fleet while nothing is on its way
const STEP: u64 = 10;
const IDLE: u64 = 60;
/// a machine is gone after so many seconds without a word
const GONE: u64 = 600;
/// what ended up to so many seconds before the start is still told
const SINCE: i64 = 600;
/// messages about jobs keep this distance (seconds): what ends meanwhile becomes one
const APART: u64 = 30;
/// how many ended jobs are remembered as told
const TOLD: usize = 400;
/// tries for a message to the phone, and the seconds before each
const TRIES: [u64; 3] = [0, 3, 15];

pub struct Message {
    pub title: String,
    pub text: String,
    /// what a click opens: "jobs", "jobs:<id>", "fleet" (state::Gui::open)
    pub open: String,
}

/// what the watching thread says, and the word to it that it may end
pub struct Out {
    dir: String,
    messages: Mutex<Vec<Message>>,
    phone: Mutex<Vec<(String, String)>>,
    phone_error: Mutex<String>,
    bell: Condvar,
    stop: AtomicBool,
    /// the watching thread ended (what it knows is on disk)
    over: AtomicBool,
    known: AtomicBool,
    running: AtomicU32,
    waiting: AtomicU32,
}

impl Out {
    pub fn take(&self) -> Vec<Message> {
        core::mem::take(&mut *self.messages.lock())
    }

    /// the main machine's jobs: (running, waiting); None while the relay does not say
    pub fn fleet(&self) -> Option<(u32, u32)> {
        self.known.load(Relaxed).then(|| (self.running.load(Relaxed), self.waiting.load(Relaxed)))
    }

    /// have the threads end, and wait up to `ms` for what they know to be written
    pub fn stop(&self, ms: u64) {
        self.stop.store(true, Relaxed);
        // (under the lock: a thread between its look at `stop` and its wait would sleep on)
        drop(self.phone.lock());
        self.bell.notify_all();
        let end = tick_ms() + ms;
        while !self.over.load(Relaxed) && tick_ms() < end {
            plat::sleep_ms(20);
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Relaxed)
    }

    fn nap(&self, ms: u64) {
        let end = tick_ms() + ms;
        while !self.stopped() && tick_ms() < end {
            let g = self.phone.lock();
            let _ = self.bell.wait_timeout(g, Some((end - tick_ms().min(end)).min(60_000) as u32));
        }
    }

    fn tell(&self, set: &Settings, m: Message) {
        if !set.url.is_empty() {
            let mut q = self.phone.lock();
            // (a service that is away for long: the newest are worth more)
            if q.len() >= 20 {
                q.remove(0);
            }
            q.push((m.title.clone(), m.text.clone()));
            drop(q);
            self.bell.notify_all();
        }
        self.messages.lock().push(m);
        plat::wake();
    }
}

/// a number out of the environment, for tests: what takes minutes takes seconds there
fn or_env(name: &str, def: u64) -> u64 {
    plat::env(name).and_then(|v| v.parse().ok()).filter(|n| *n > 0).unwrap_or(def)
}

pub fn start(dir: &str) -> Arc<Out> {
    let out = Arc::new(Out {
        dir: String::from(dir),
        messages: Mutex::new(Vec::new()),
        phone: Mutex::new(Vec::new()),
        phone_error: Mutex::new(String::new()),
        bell: Condvar::new(),
        stop: AtomicBool::new(false),
        over: AtomicBool::new(false),
        known: AtomicBool::new(false),
        running: AtomicU32::new(0),
        waiting: AtomicU32::new(0),
    });
    let (a, b) = (out.clone(), out.clone());
    if plat::thread_spawn(0, Box::new(move || watch(a))).is_none() {
        plat::log_error("notify", "nothing can be told: the system gives no thread");
        out.over.store(true, Relaxed);
    }
    let _ = plat::thread_spawn(0, Box::new(move || phone(b)));
    out
}

/// the messages to the phone, one after the other
fn phone(out: Arc<Out>) {
    loop {
        let next = {
            let mut q = out.phone.lock();
            while q.is_empty() && !out.stopped() {
                q = out.bell.wait(q);
            }
            if out.stopped() {
                return;
            }
            q.remove(0)
        };
        let mut error = String::new();
        for wait in TRIES {
            out.nap(wait * 1000);
            // (looked up anew: the address may have been changed or forgotten meanwhile)
            let set = notify::load(&out.dir);
            if out.stopped() || set.url.is_empty() {
                break;
            }
            match notify::target(&set.url, &set.kind).map_err(|why| notify::Unsent { why, again: false }).and_then(|t| notify::send(&t, &next.0, &next.1)) {
                Ok(()) => {
                    error.clear();
                    break;
                }
                Err(e) => {
                    error = e.why;
                    if !e.again {
                        break;
                    }
                }
            }
        }
        if !error.is_empty() {
            plat::log_warn("notify", &format!("a message did not reach the phone: {}", error));
        }
        *out.phone_error.lock() = error;
    }
}

/// a job that has not ended, as far as is known here
struct Open {
    worker: String,
    notify: bool,
    created: i64,
    /// its record as it was last read
    written: i64,
    /// it was at work since this program runs: its end is news whatever its worker's clock says
    alive: bool,
    /// since when its worker does not list it any more (tick_ms; 0: it does)
    missing: u64,
    /// when its events were last asked for
    asked: u64,
    /// nothing will be heard of it: its worker is no longer paired
    lost: bool,
}

/// a machine as it was seen since this program runs
#[derive(Default)]
struct Seen {
    online: bool,
    /// since when it is away (tick_ms; 0: it is there)
    away: u64,
    /// since when it is there and does not get on (tick_ms; 0: it does)
    stuck: u64,
}

struct Watch {
    out: Arc<Out>,
    dir: String,
    started: i64,
    step: u64,
    idle: u64,
    gone: u64,
    apart: u64,
    set: Settings,
    memory: Memory,
    /// ... which the file does not say yet
    changed: bool,
    saved: u64,
    /// every record's id there is
    known: BTreeSet<String>,
    dir_written: i64,
    open: BTreeMap<String, Open>,
    /// jobs that ended and are to be told of
    ended: Vec<JobRec>,
    told_at: Option<u64>,
    machines: BTreeMap<String, Seen>,
    fleet_at: Option<u64>,
    fleet_good: u64,
}

fn watch(out: Arc<Out>) {
    let dir = out.dir.clone();
    let step = or_env("BB_NOTIFY_STEP_SECS", STEP) * 1000;
    let mut w = Watch {
        started: now(),
        step,
        idle: (IDLE * 1000).min(step * (IDLE / STEP)),
        gone: or_env("BB_NOTIFY_GONE_SECS", GONE) * 1000,
        apart: (APART * 1000).min(step * (APART / STEP)),
        set: notify::load(&dir),
        memory: bb_core::j::load(&notify::memory_file(&dir)).unwrap_or_default(),
        changed: false,
        saved: 0,
        known: BTreeSet::new(),
        dir_written: 0,
        open: BTreeMap::new(),
        ended: Vec::new(),
        told_at: None,
        machines: BTreeMap::new(),
        fleet_at: None,
        fleet_good: 0,
        dir,
        out: out.clone(),
    };
    // (a machine told of as gone long ago may be back since then: no news either)
    if w.memory.time < w.started - SINCE {
        w.memory.gone.clear();
    }
    w.first_look();
    while !out.stopped() {
        let set = notify::load(&w.dir);
        if set.url != w.set.url {
            // what went wrong at another address says nothing about this one
            out.phone_error.lock().clear();
        }
        w.set = set;
        w.new_jobs();
        w.look_at_open();
        w.look_at_fleet();
        w.tell_ended();
        w.save(false);
        out.nap(step);
    }
    w.save(true);
    out.over.store(true, Relaxed);
}

/// a record's time of writing (nanoseconds; None: it is gone)
fn written(path: &str) -> Option<i64> {
    plat::fs::stat(path).map(|m| m.mtime_ns)
}

/// how a job is called in a message: its project, and its task or else its number -- never the
/// command, which may hold anything
fn job_name(r: &JobRec) -> String {
    let what = if r.label.is_empty() { &r.id } else { &r.label };
    if r.project.is_empty() || r.project.starts_with('(') { what.clone() } else { format!("{} · {}", r.project, what) }
}

/// it did not do what it was sent for
fn went_wrong(state: &str) -> bool {
    matches!(state, proto::ST_FAILED | proto::ST_ERROR | proto::ST_KILLED)
}

impl Watch {
    fn job_file(&self, id: &str) -> String {
        plat::fs::join(&plat::fs::join(&self.dir, "jobs"), &format!("{}.json", id))
    }

    fn ids(&self) -> Vec<String> {
        plat::fs::read_dir(&plat::fs::join(&self.dir, "jobs")).unwrap_or_default().iter().filter_map(|e| e.name.strip_suffix(".json")).map(String::from).collect()
    }

    /// The records at the start: which there are, and of those written since this last ran (a
    /// day back at most) and those that were open then, how they stand.
    fn first_look(&mut self) {
        self.dir_written = written(&plat::fs::join(&self.dir, "jobs")).unwrap_or(0);
        let since = (self.memory.time.max(self.started - 86_400) - 60) * 1_000_000_000;
        for id in core::mem::take(&mut self.memory.open) {
            self.look_at(&id);
        }
        for id in self.ids() {
            if !self.open.contains_key(&id) && written(&self.job_file(&id)).is_some_and(|m| m >= since) {
                self.look_at(&id);
            }
            self.known.insert(id);
        }
    }

    /// records that came since the last look: the folder tells by its time that one did
    fn new_jobs(&mut self) {
        let Some(m) = written(&plat::fs::join(&self.dir, "jobs")) else { return };
        if m == self.dir_written {
            return;
        }
        self.dir_written = m;
        for id in self.ids() {
            if self.known.contains(&id) {
                continue;
            }
            if self.look_at(&id) || written(&self.job_file(&id)).is_none_or(|t| t < (now() - 60) * 1_000_000_000) {
                self.known.insert(id);
            } else {
                // (it is being written right now: the next look begins with it again)
                self.dir_written = 0;
            }
        }
    }

    /// Read a job's record: it is open, or it ended.  -> whether it could be read
    fn look_at(&mut self, id: &str) -> bool {
        let path = self.job_file(id);
        let Some(m) = written(&path) else {
            self.changed |= self.open.remove(id).is_some();
            return false;
        };
        if self.open.get(id).is_some_and(|o| o.written == m) {
            return true;
        }
        let Some(rec) = bb_core::j::load::<JobRec>(&path).filter(|r| r.id == id) else { return false };
        if !proto::is_final(&rec.state) {
            let was = self.open.remove(id);
            self.changed |= was.is_none();
            let was = was.unwrap_or(Open { worker: String::new(), notify: false, created: 0, written: 0, alive: false, missing: 0, asked: 0, lost: false });
            // (one that waits in the shared queue gets its worker later)
            let lost = was.lost && was.worker == rec.worker_id;
            self.open.insert(String::from(id), Open { worker: rec.worker_id, notify: rec.notify, created: rec.created, written: m, lost, ..was });
            return true;
        }
        let alive = self.open.remove(id).is_some_and(|o| o.alive);
        if self.memory.told.iter().any(|x| x == id) {
            return true;
        }
        // told or passed over: done with either way
        self.changed = true;
        self.memory.told.push(String::from(id));
        let over = self.memory.told.len().saturating_sub(TOLD);
        self.memory.told.drain(..over);
        // (when it ended is its worker's word, when it was sent this machine's)
        let news = alive || rec.ended.max(rec.created) >= self.started - SINCE;
        if news && self.wanted(&rec) && !self.looked_at(id) {
            self.ended.push(rec);
        }
        true
    }

    fn wanted(&self, r: &JobRec) -> bool {
        if self.set.no_jobs || self.set.muted {
            return false;
        }
        // (who cancels a job knows; one that ended because its worker was stopped is news)
        if r.state == proto::ST_CANCELLED && r.error.starts_with("cancelled") {
            return false;
        }
        match self.set.which.as_str() {
            "all" => true,
            "failed" => r.notify || went_wrong(&r.state),
            _ => r.notify,
        }
    }

    /// whether the person looks at this job in the window right now
    fn looked_at(&self, id: &str) -> bool {
        bb_core::j::load::<notify::Window>(&notify::window_file(&self.dir)).is_some_and(|w| w.job == id && (now() - w.time).abs() < 30)
    }

    /// whether an open job's end would be told
    fn waited_for(&self, o: &Open) -> bool {
        !o.lost && !self.set.no_jobs && !self.set.muted && (o.notify || !self.set.which.is_empty())
    }

    fn look_at_open(&mut self) {
        let ids: Vec<String> = self.open.keys().cloned().collect();
        for id in ids {
            self.look_at(&id);
        }
        // (one that nobody heard of for two weeks)
        let old = now() - 14 * 86_400;
        let n = self.open.len();
        self.open.retain(|_, o| o.created >= old);
        self.changed |= self.open.len() != n;
    }

    fn look_at_fleet(&mut self) {
        let waited = self.open.values().any(|o| self.waited_for(o));
        let every = if waited { self.step } else { self.idle };
        let t = tick_ms();
        if self.fleet_at.is_some_and(|at| t < at + every - every / 4) {
            return;
        }
        self.fleet_at = Some(t);
        // (loaded each time: another machine may be paired since, another relay set)
        let views = Ctx::load(&self.dir).and_then(|ctx| fleet::fleet(&ctx).map(|v| (ctx, v)));
        let Ok((ctx, views)) = views else {
            self.out.known.store(false, Relaxed);
            return;
        };
        if self.out.stopped() {
            return;
        }
        let at_work = |v: &&WorkerView| v.online;
        self.out.running.store(views.iter().filter(at_work).filter_map(|v| v.status.as_ref()).map(|s| s.running.len() as u32).sum(), Relaxed);
        // (one that several machines may take waits at each of them; a status names the first only)
        let queued: BTreeSet<&str> = views.iter().filter(at_work).filter_map(|v| v.status.as_ref()).flat_map(|s| s.queued.iter().map(|q| q.id.as_str())).collect();
        let more = views.iter().filter(at_work).filter_map(|v| v.status.as_ref()).map(|s| s.queued_more).max().unwrap_or(0);
        self.out.waiting.store(queued.len() as u32 + more, Relaxed);
        self.out.known.store(true, Relaxed);
        self.ask_for_ends(&ctx, &views);
        self.machines(&views, tick_ms());
        self.room(&views);
    }

    /// The jobs someone waits for that their workers no longer list: how they ended is at the
    /// relay, and nobody may be there to read it (bb run -d, the app closed).
    fn ask_for_ends(&mut self, ctx: &Ctx, views: &[WorkerView]) {
        let t = tick_ms();
        let mut ask = Vec::new();
        let waited: Vec<String> = self.open.iter().filter(|(_, o)| self.waited_for(o)).map(|(id, _)| id.clone()).collect();
        for id in waited {
            let Some(o) = self.open.get_mut(&id) else { continue };
            if o.worker.is_empty() {
                // Nobody had it when its record was written.  Once it waits nowhere any more,
                // somebody took it: the relay says who, and maybe how it ended.
                let waits = views.iter().filter(|v| v.online).filter_map(|v| v.status.as_ref()).any(|s| s.queued.iter().any(|b| b.id == id));
                if !waits && (o.asked == 0 || t >= o.asked + self.step - self.step / 4) {
                    o.asked = t;
                    ask.push(id);
                }
                continue;
            }
            let Some(v) = views.iter().find(|v| v.paired.id == o.worker) else {
                o.lost = true;
                continue;
            };
            if v.status.as_ref().is_some_and(|s| s.running.iter().chain(&s.queued).any(|b| b.id == id)) {
                (o.alive, o.missing) = (true, 0);
                continue;
            }
            if o.missing == 0 {
                // a `bb` that follows it reads its end right now, and its record says it at the next look
                o.missing = t;
                continue;
            }
            // (nothing new comes from a machine that is away)
            let every = if v.online { self.step } else { self.idle };
            if o.asked == 0 || t >= o.asked + every - every / 4 {
                o.asked = t;
                ask.push(id);
            }
        }
        for id in ask {
            if self.out.stopped() {
                return;
            }
            if let Some(mut rec) = ctx.load_job(&id) {
                let _ = bb_main::jobs::pump(ctx, &mut rec, 0);
            }
            self.look_at(&id);
        }
    }

    /// machines that went away, or came back
    fn machines(&mut self, views: &[WorkerView], at: u64) {
        // This machine slept, or the relay was away: how long the others were is not known.
        let gap = self.fleet_good > 0 && at > self.fleet_good + (self.idle * 3).max(self.gone / 2);
        self.fleet_good = at;
        let (mut gone, mut back) = (Vec::new(), Vec::new());
        for v in views.iter().filter(|v| v.admitted) {
            let s = self.machines.entry(v.paired.id.clone()).or_default();
            let told = self.memory.gone.iter().position(|x| *x == v.paired.id);
            if v.online {
                (s.online, s.away) = (true, 0);
                if let Some(i) = told {
                    self.memory.gone.remove(i);
                    self.changed = true;
                    back.push(v.paired.name.clone());
                }
            } else if s.online && (s.away == 0 || gap) {
                s.away = at;
            } else if s.online && told.is_none() && at >= s.away + self.gone {
                self.memory.gone.push(v.paired.id.clone());
                self.changed = true;
                gone.push(v.paired.name.clone());
            }
        }
        // There, but no job starts on it.  (Not at the first look: one that was away shows the
        // status of before until it sent a new one.)
        let (mut stuck, mut works) = (Vec::new(), Vec::new());
        for v in views.iter().filter(|v| v.admitted) {
            let s = self.machines.entry(v.paired.id.clone()).or_default();
            if !v.online {
                s.stuck = 0;
                continue;
            }
            let told = self.memory.stuck.iter().position(|x| *x == v.paired.id);
            match v.stuck() {
                Some(_) if s.stuck == 0 || gap => s.stuck = at.max(1),
                Some(x) if told.is_none() && at >= s.stuck + self.gone.min(60_000) => {
                    self.memory.stuck.push(v.paired.id.clone());
                    self.changed = true;
                    stuck.push((v.paired.name.clone(), x.secs));
                }
                Some(_) => {}
                None => {
                    s.stuck = 0;
                    if let Some(i) = told {
                        self.memory.stuck.remove(i);
                        self.changed = true;
                        works.push(v.paired.name.clone());
                    }
                }
            }
        }
        self.memory.gone.retain(|id| views.iter().any(|v| v.paired.id == *id));
        self.memory.stuck.retain(|id| views.iter().any(|v| v.paired.id == *id));
        if self.set.no_machines || self.set.muted {
            return;
        }
        let fleet = || String::from("fleet");
        for (name, secs) in &stuck {
            self.out.tell(&self.set, Message { title: tf("{} kommt nicht weiter", &[name]), text: tf("Das Gerät antwortet, startet aber seit {} keinen Auftrag.", &[&dur_text(*secs as u64 * 1000)]), open: fleet() });
        }
        for name in &works {
            self.out.tell(&self.set, Message { title: tf("{} arbeitet wieder", &[name]), text: String::from(t("Das Gerät startet wieder Aufträge.")), open: fleet() });
        }
        match gone.as_slice() {
            [] => {}
            [one] => self.out.tell(&self.set, Message { title: tf("{} ist nicht mehr da", &[one]), text: tf("Seit {} Minuten hat das Relay nichts mehr von dem Gerät gehört.", &[&format!("{}", (self.gone / 60_000).max(1))]), open: fleet() }),
            many => self.out.tell(&self.set, Message { title: tf("{} Geräte sind nicht mehr da", &[&format!("{}", many.len())]), text: many.join(", "), open: fleet() }),
        }
        match back.as_slice() {
            [] => {}
            [one] => self.out.tell(&self.set, Message { title: tf("{} ist wieder da", &[one]), text: String::from(t("Das Gerät ist wieder verbunden.")), open: fleet() }),
            many => self.out.tell(&self.set, Message { title: tf("{} Geräte sind wieder da", &[&format!("{}", many.len())]), text: many.join(", "), open: fleet() }),
        }
    }

    /// The room for projects a machine lends, and its drives.  Told once, and again only after
    /// there was clearly more room meanwhile.
    fn room(&mut self, views: &[WorkerView]) {
        for v in views.iter().filter(|v| v.online) {
            let Some(s) = &v.status else { continue };
            // (a worker before 0.1.7 tells of all its places together)
            let all = [proto::DriveOffer { lent: s.offer.disk, used: s.disk_used, free: s.disk_free, total: s.disk_total, there: true, ..Default::default() }];
            let places = if s.drives.is_empty() { &all[..] } else { &s.drives[..] };
            for d in places.iter().filter(|d| d.there && d.lent > 0) {
                let low = (10u64 << 30).min(d.total / 10);
                let part = |of: u64| (d.used as u128 * 100 / d.lent.max(1) as u128) as u64 >= of;
                let looks = [
                    ("room", part(95), !part(75), tf("{}: Platz für Projekte fast voll", &[&v.paired.name]), tf("{} von {} sind belegt. Reicht der Rest nicht, entfernt das Gerät, was am längsten ungenutzt ist.", &[&size_text(d.used), &size_text(d.lent)])),
                    ("drive", d.total > 0 && d.free < low, d.free >= low + low / 2, tf("{}: Laufwerk fast voll", &[&v.paired.name]), tf("Nur noch {} von {} sind frei.", &[&size_text(d.free), &size_text(d.total)])),
                ];
                for (what, full, enough, title, text) in looks {
                    let key = format!("{}|{}|{}", v.paired.id, what, d.path);
                    match self.memory.full.iter().position(|k| *k == key) {
                        None if full => {
                            self.memory.full.push(key);
                            self.changed = true;
                            if !self.set.no_space && !self.set.muted {
                                self.out.tell(&self.set, Message { title, text, open: String::from("fleet") });
                            }
                        }
                        Some(i) if enough => {
                            self.memory.full.remove(i);
                            self.changed = true;
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    /// the jobs that ended: one by itself, or all of the last half minute together
    fn tell_ended(&mut self) {
        let at = tick_ms();
        if self.ended.is_empty() || self.told_at.is_some_and(|last| at < last + self.apart) {
            return;
        }
        self.told_at = Some(at);
        let all = core::mem::take(&mut self.ended);
        if let [rec] = all.as_slice() {
            let title = match rec.state.as_str() {
                proto::ST_DONE => tf("Fertig: {}", &[&job_name(rec)]),
                proto::ST_KILLED => tf("Am Limit beendet: {}", &[&job_name(rec)]),
                proto::ST_CANCELLED => tf("Abgebrochen: {}", &[&job_name(rec)]),
                _ => tf("Fehlgeschlagen: {}", &[&job_name(rec)]),
            };
            // (a job of the shared queue may end before any machine took it)
            let mut text = if rec.worker.is_empty() { String::from(t("bevor ein Gerät ihn nahm")) } else { tf("auf {}, nach {}", &[&rec.worker, &dur_text(rec.duration_ms)]) };
            if rec.state == proto::ST_FAILED {
                text += &tf(", Exit-Code {}", &[&format!("{}", rec.exit)]);
            }
            self.out.tell(&self.set, Message { title, text, open: format!("jobs:{}", rec.id) });
            return;
        }
        let bad: Vec<&JobRec> = all.iter().filter(|r| r.state != proto::ST_DONE).collect();
        let good = all.len() - bad.len();
        let n = |k: usize| format!("{}", k);
        let title = match (good, bad.len()) {
            (g, 0) => tf("{} Aufträge fertig", &[&n(g)]),
            (0, b) => tf("{} Aufträge fehlgeschlagen", &[&n(b)]),
            (1, b) => tf("1 Auftrag fertig, {} fehlgeschlagen", &[&n(b)]),
            (g, b) => tf("{} Aufträge fertig, {} fehlgeschlagen", &[&n(g), &n(b)]),
        };
        // (which ones: the failed first, they are what someone wants to look at)
        let names: Vec<String> = bad.iter().copied().chain(all.iter().filter(|r| r.state == proto::ST_DONE)).take(3).map(job_name).collect();
        let more = if all.len() > names.len() { " …" } else { "" };
        self.out.tell(&self.set, Message { title, text: format!("{}{}", names.join(", "), more), open: String::from("jobs") });
    }

    /// What was told to disk: when it changed -- and now and then while a machine is gone, so
    /// that the time in it says how long this program was not there.
    fn save(&mut self, end: bool) {
        let error = self.out.phone_error.lock().clone();
        let aged = !self.memory.gone.is_empty() && tick_ms() >= self.saved + 300_000;
        if !end && !self.changed && !aged && error == self.memory.phone_error {
            return;
        }
        (self.changed, self.saved) = (false, tick_ms());
        self.memory.time = now();
        self.memory.phone_error = error;
        // (an end that waits for its message is not told yet: the next start looks at it again)
        let held: Vec<String> = self.ended.iter().map(|r| r.id.clone()).collect();
        self.memory.open = self.open.keys().chain(&held).cloned().collect();
        if end {
            self.memory.told.retain(|id| !held.contains(id));
        }
        bb_core::j::save(&notify::memory_file(&self.dir), &self.memory);
    }
}
