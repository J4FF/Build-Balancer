// update -- how a worker comes to the newest release when somebody asks it to
//
//   programs(say)      put the newest release in the place of this program and its neighbours
//   way(dir)           who replaces them here: this program, the system (root's programs under a
//                      service, bb_exec::updater), or somebody at the machine
//   Update             one worker's wish to be updated: tried a few times, and why it does not
//                      work goes to the main machine (WorkerStatus::update_error)
//
// While this program fetches a release itself, no job starts (Engine::hold): it goes on with the
// restart at once.  Where the system does it, the worker works on until it sees that its program
// was replaced -- the scheduler looks for that anyway (bb_update::replaced).

use alloc::format;
use alloc::string::String;
use core::sync::atomic::Ordering::Relaxed;

use bb_core::util::tick_ms;
use bb_exec::{svc, updater};

use crate::engine::{Worker, RESTART_ONLY, RESTART_UPDATE};
use crate::stuck;

/// Bring the programs in this program's folder up to the newest release -> the version that
/// was installed, or None when they are the newest already.
pub fn programs(say: &mut dyn FnMut(&str)) -> Result<Option<String>, String> {
    let c = bb_update::check()?;
    if !c.newer {
        return Ok(None);
    }
    let dir = bb_update::own_dir().ok_or("the program's own folder is unknown")?;
    bb_update::install(&c.latest, &dir, say)?;
    Ok(Some(c.latest))
}

/// who puts a new release in this program's place
pub enum Way {
    /// this program does
    Own,
    /// the system does when it is asked
    System,
    /// nobody but a person at this machine: what that person has to do
    Person(String),
}

pub fn way(dir: &str) -> Way {
    // (a folder that is unknown: programs() says so)
    let Some(own) = bb_update::own_dir() else { return Way::Own };
    if let Some(why) = bb_update::package_managed(&own) {
        return Way::Person(why);
    }
    if bb_update::writable(&own) {
        return Way::Own;
    }
    // (the system watches the folder of the service's worker, not that of any other)
    if svc::unit(svc::WORKER_SERVICE).is_some_and(|u| u.data == dir) && updater::active() {
        return Way::System;
    }
    Way::Person(format!("the programs in {} are not this worker's to replace.  Once, on that machine{}", own, by_hand(&own)))
}

/// the command that updates the programs in a folder that is not the worker's, for the end of
/// "Once, on that machine"
fn by_hand(own: &str) -> String {
    let exe = plat::fs::join(own, &bb_update::file_name("bb-worker"));
    if cfg!(windows) { format!(", in a terminal started with \"Run as administrator\":  \"{}\" update", exe) } else { format!(":  sudo {} update", exe) }
}

/// how often an update is tried
const TRIES: u32 = 4;

/// the wish to be updated, in the hands of whoever runs the engine
#[derive(Default)]
pub struct Update {
    tries: u32,
    not_before: u64,
    /// the system was asked, and has not answered yet
    asked: Option<updater::Asked>,
    /// this program can replace itself: looked at again only then (tick_ms), as a wish may wait
    /// long for a job that a restart would cut off
    own_until: u64,
}

/// What the main machine hears of an update: why it did not work ("": it did, or there is none
/// newer)
pub fn tell(w: &Worker, why: &str) {
    *w.update_error.lock() = String::from(why);
    w.touch();
}

impl Update {
    /// `not_before`: a restart that did not work leaves the next one until then (tick_ms)
    pub fn new(not_before: u64) -> Update {
        Update { not_before, ..Update::default() }
    }

    /// whether it is time to act on Worker::restart
    pub fn due(&self) -> bool {
        tick_ms() >= self.not_before
    }

    /// What needs no job to wait: the system's answer, and a wish that this program cannot
    /// fulfil itself -> whether such a wish was dealt with (Worker::restart holds none now)
    pub fn without_a_break(&mut self, w: &Worker) -> bool {
        if let Some(answer) = self.asked.as_ref().and_then(updater::Asked::answer) {
            self.asked = None;
            match answer {
                // (the scheduler sees it, too -- unless it does not get on)
                Ok(()) if bb_update::replaced() => {
                    plat::log_info("update", "the system installed the new version");
                    self.done(w);
                    w.restart.fetch_max(RESTART_ONLY, Relaxed);
                }
                Ok(()) => {
                    self.failed(w, "the system found no newer version to install", true);
                }
                Err(m) => {
                    self.failed(w, &m, true);
                }
            }
        }
        if w.restart.load(Relaxed) != RESTART_UPDATE || !self.due() || tick_ms() < self.own_until {
            return false;
        }
        // (asked once more while the system is at it: that is the same wish)
        let way = if self.asked.is_some() { Way::System } else { way(&w.dir) };
        if matches!(way, Way::Own) {
            self.own_until = tick_ms() + 30_000;
            return false;
        }
        // (only the wish that was looked at: one to start again with programs that are there
        // already stays)
        if w.restart.compare_exchange(RESTART_UPDATE, 0, Relaxed, Relaxed).is_err() {
            return false;
        }
        if self.asked.is_some() {
            return true;
        }
        let newer = match bb_update::check() {
            Ok(c) => c.newer,
            Err(m) => {
                self.failed(w, &m, true);
                return true;
            }
        };
        match way {
            _ if !newer => {
                plat::log_info("update", "asked to update: this is the newest version already");
                self.done(w);
            }
            Way::Person(what) => {
                self.failed(w, &what, false);
            }
            _ => match updater::ask(&w.dir) {
                Ok(a) => {
                    plat::log_info("update", &format!("the programs are root's: the system is asked to replace them ({}.service)", updater::NAME));
                    self.asked = Some(a);
                }
                Err(m) => {
                    self.failed(w, &m, true);
                }
            },
        }
        true
    }

    /// this is the newest version, or the newest is in place -> whether the worker starts again
    /// all the same, because it does not get on (stuck.rs)
    pub fn done(&mut self, w: &Worker) -> bool {
        self.tries = 0;
        tell(w, "");
        stuck::start_again(w)
    }

    /// It did not work: said on the main machine -- and tried again in a minute, a few times,
    /// where that may help (a download can fail).  A worker that does not get on starts again
    /// instead, whatever its version -> whether it does.
    pub fn failed(&mut self, w: &Worker, why: &str, again: bool) -> bool {
        tell(w, why);
        if stuck::start_again(w) {
            plat::log_warn("update", &format!("the update did not work: {}", why));
            self.tries = 0;
            return true;
        }
        self.tries += 1;
        if again && self.tries < TRIES {
            plat::log_warn("update", &format!("the update did not work, trying again in a minute: {}", why));
            self.not_before = tick_ms() + 60_000;
            w.restart.fetch_max(RESTART_UPDATE, Relaxed);
        } else {
            plat::log_warn("update", &format!("the update did not work, this version keeps running: {}", why));
            self.tries = 0;
        }
        false
    }
}
