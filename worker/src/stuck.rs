// stuck -- a worker whose main loop (engine::scheduler) does not get on says so, and where it is
//
//   At::step(what)       the scheduler says what it does next, before everything that can hang: a
//                        drive that does not answer, a question of the system's to its user
//   At::removing(what)   ... before it removes files, which may take long and still get on
//   At::rest()           it waits for something to do
//   At::stuck()          what it has been at for too long
//   watch(w)             the thread that looks: it says so in the log, and tells the main machine
//                        in the scheduler's place (WorkerStatus::stuck)
//
// The inbox answers the relay on a thread of its own.  To the main machine such a worker would
// look like one that is there, while no job starts on it and nothing new is heard of it.
//
// It is not started again by itself: what holds it up may hold up the next one as well.  The
// main machine's word to update does that (engine::run), also where there is nothing newer.

use alloc::format;
use alloc::string::String;
use core::sync::atomic::Ordering::Relaxed;

use bb_core::client::Relay;
use bb_core::proto::WorkerStatus;
use bb_core::util::{dur_text, tick_ms};
use plat::sync::Mutex;

use crate::engine::{self, Worker};

/// a step that takes longer than this does not get on (a request to the relay gives up earlier)
const LIMIT_MS: u64 = 120_000;
/// ... and one that removes files: a large project on a slow drive takes its time
const REMOVAL_MS: u64 = 900_000;
/// how often the main machine is told in the scheduler's place, and the app on this machine: to
/// its window a status is too old after 30 seconds
const TELL_MS: u64 = 15_000;

struct Step {
    what: String,
    since: u64,
    limit: u64,
}

/// what has not got on
pub struct Stuck {
    pub what: String,
    pub ms: u64,
}

/// what the scheduler is at
pub struct At {
    step: Mutex<Option<Step>>,
    limit: u64,
    /// for tests (BB_FAKE_HANG): as long as this file is there, a step whose name holds one of
    /// the file's lines does not get on
    hang: Option<String>,
}

impl Default for At {
    fn default() -> At {
        let secs = plat::env("BB_STUCK_SECS").and_then(|v| v.parse::<u64>().ok()).filter(|n| *n > 0);
        At { step: Mutex::new(None), limit: secs.map_or(LIMIT_MS, |s| s * 1000), hang: plat::env("BB_FAKE_HANG").filter(|f| !f.is_empty()) }
    }
}

impl At {
    pub fn step(&self, what: impl Into<String>) {
        self.set(what.into(), self.limit);
    }

    pub fn removing(&self, what: impl Into<String>) {
        self.set(what.into(), REMOVAL_MS);
    }

    pub fn rest(&self) {
        *self.step.lock() = None;
    }

    fn set(&self, what: String, limit: u64) {
        *self.step.lock() = Some(Step { what: what.clone(), since: tick_ms(), limit });
        self.hold(&what);
    }

    /// for tests: wait here as long as BB_FAKE_HANG says so
    fn hold(&self, what: &str) {
        // (a file without text is one that is being written: every step waits for that)
        let hangs = |f: &String| {
            plat::read_file(f).is_some_and(|t| {
                let t = String::from_utf8_lossy(&t);
                t.trim().is_empty() || t.lines().map(str::trim).any(|l| !l.is_empty() && what.contains(l))
            })
        };
        while self.hang.as_ref().is_some_and(hangs) {
            plat::sleep_ms(100);
        }
    }

    pub fn stuck(&self) -> Option<Stuck> {
        let s = self.step.lock();
        let s = s.as_ref()?;
        let ms = tick_ms().saturating_sub(s.since);
        (ms >= s.limit).then(|| Stuck { what: s.what.clone(), ms })
    }

    /// whether the scheduler is at something that keeps it from reporting for now, whatever it is
    fn silent(&self) -> bool {
        self.step.lock().as_ref().is_some_and(|s| tick_ms().saturating_sub(s.since) >= self.limit)
    }
}

/// look at the scheduler until the engine stops
pub fn watch(w: &Worker) {
    // (the scheduler may hold the worker's own connection right now)
    let relay = w.relay.fork();
    let (mut said, mut next) = (false, 0u64);
    while !w.stopping() {
        plat::sleep_ms(1000);
        let stuck = w.at.stuck();
        match &stuck {
            Some(s) if !said => {
                said = true;
                plat::log_error("worker", &format!("this worker does not get on, and starts no job: for {} it has been {}", dur_text(s.ms), s.what));
            }
            None if said => {
                said = false;
                plat::log_info("worker", "this worker gets on again");
            }
            _ => {}
        }
        if stuck.is_none() && !w.at.silent() {
            next = 0;
            continue;
        }
        if tick_ms() < next {
            continue;
        }
        next = tick_ms() + TELL_MS;
        let said_stuck = stuck.is_some();
        let st = last(w, stuck);
        w.at.hold("telling the main machine in its place");
        tell(w, &relay, st);
        // It got on while that was sent, which may have overwritten what it said of itself
        // meanwhile: that once more.  (Not left to the scheduler, which may be at a long
        // removal by now, and silent again.)
        if w.at.stuck().is_none() && (said_stuck || !w.at.silent()) {
            tell(w, &relay, last(w, None));
        }
    }
}

fn tell(w: &Worker, relay: &Relay, st: WorkerStatus) {
    let ok = engine::put_status(w, relay, &st);
    engine::put_local(w, ok, st);
}

/// The last status, as old as it is: what the machine does right now is asked where the
/// scheduler hangs.  (None yet: it hung before the first.)
fn last(w: &Worker, stuck: Option<Stuck>) -> WorkerStatus {
    let mut st = w.last.lock().clone().unwrap_or_else(|| first(w));
    if let Some(s) = stuck {
        (st.stuck, st.stuck_secs) = (s.what, s.ms / 1000);
    }
    st
}

/// what the worker last said of itself, and whether it gets on since (None: nothing yet).
/// Asks no drive and not the system: the app's window calls it.
pub fn status(w: &Worker) -> Option<WorkerStatus> {
    match w.at.stuck() {
        Some(s) => Some(last(w, Some(s))),
        None => w.last.lock().clone(),
    }
}

/// who this is, for a worker that has not looked at anything yet
fn first(w: &Worker) -> WorkerStatus {
    let c = w.cfg.lock();
    WorkerStatus {
        time: bb_core::util::now(),
        id: c.id.clone(),
        name: c.name.clone(),
        version: String::from(bb_core::VERSION),
        protocol: bb_core::PROTOCOL,
        os: String::from(bb_core::os_name()),
        arch: String::from(bb_core::arch_name()),
        started: w.started,
        ..WorkerStatus::default()
    }
}

/// The engine was told to stop: whether its scheduler is not waited for any longer.
pub fn given_up(w: &Worker) -> bool {
    let Some(s) = w.at.stuck() else { return false };
    plat::log_warn("worker", &format!("not waited for: for {} this worker has been {}", dur_text(s.ms), s.what));
    w.cut.store(true, Relaxed);
    true
}

/// A worker that does not get on starts again when it is asked to update, also where nothing
/// newer is to be had or the programs cannot be replaced -> whether it does
pub fn start_again(w: &Worker) -> bool {
    let Some(s) = w.at.stuck() else { return false };
    plat::log_info("worker", &format!("starting again: for {} this worker has been {}", dur_text(s.ms), s.what));
    w.restart.fetch_max(engine::RESTART_ONLY, Relaxed);
    true
}
