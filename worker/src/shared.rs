// shared -- jobs the main machine offered to several workers: the first that has room for one
// takes it, and nobody else runs it
//
// A copy of the job waits in the queue of each of them (offer.json in its folder; a job that is
// this worker's own has a spec.json).  When its turn comes and there is room, its thread asks
// the relay who has it (bb_core::taken) before anything is started:
//
//   this worker           it runs like any other job, and the other workers are told
//   another one           the copy goes, quietly: no event, no error
//   no answer             it waits on and asks again.  Whether the note was written does not
//                         matter: asked again, the relay says whose it is
//
// So a worker that is ended at any moment -- before it asked, between the answer and the start --
// finds the copy on its disk, asks, and either runs the job or drops it.  A job that had
// started is not a copy any more: what becomes of it is job::recover's to say.
//
// The main machine takes a job in the same way when it cancels it (cli/src/shared.rs), and so
// does a worker for a job that is to end without running: only one of them tells the end.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::Ordering::Relaxed;

use bb_core::proto::{self, JobSpec};
use bb_core::util::{now, tick_ms};
use bb_core::{j, taken};

use crate::engine::{Running, Sched, Worker};
use crate::{config, job, turns};

/// the file of a copy that is nobody's yet
pub const OFFER: &str = "offer.json";
/// how often the relay is asked who has the jobs that wait here (ms): the other workers tell it
/// themselves, this is for one that could not
const LOOK_MS: u64 = 30_000;
/// how long a job is left alone when the relay did not answer (ms)
const AGAIN_MS: u64 = 3000;

/// a word for the other workers: a job this one has
pub struct Word {
    job: String,
    to: Vec<String>,
    tries: u32,
    at: u64,
}

/// how a job ends that nobody had room for in all that time (None: it may wait on)
fn too_old(spec: &JobSpec) -> Option<(String, String)> {
    (now() - spec.created > proto::SHARED_DAYS * 86_400).then(|| (String::from(proto::ST_ERROR), format!("no worker had room for it within {} days; run it again", proto::SHARED_DAYS)))
}

/// copies that wait for too long do not start any more (at a start, and now and then)
pub fn expire(queue: &VecDeque<JobSpec>, turns: &mut turns::Turns) {
    for q in queue.iter().filter(|q| !q.shared.is_empty()) {
        if let Some(end) = too_old(q) {
            turns.waits.entry(q.id.clone()).or_default().end.get_or_insert(end);
        }
    }
}

/// put a job into the queue at the place it came at
fn enqueue(s: &mut Sched, spec: JobSpec) {
    let at = s.queue.iter().rposition(|q| turns::arrived(q) <= turns::arrived(&spec)).map_or(0, |i| i + 1);
    s.queue.insert(at, spec);
    s.dirty = true;
}

/// A copy arrived: keep it, and let it wait.  `bad`: why it can run nowhere -- one worker has
/// to say so, not each of them.
pub fn offered(w: &Worker, mut spec: JobSpec, bad: Option<String>) {
    // (such a one is not written down: an engine that finds it there would take it for a good one)
    let keep = bad.is_none();
    let end = bad.map(|why| (String::from(proto::ST_ERROR), why)).or_else(|| too_old(&spec));
    let path = plat::fs::join(&config::job_dir(&w.dir, &spec.id), OFFER);
    // (written under the scheduler's lock, as take_job does and says why)
    let mut s = w.sched.lock();
    if w.stop.load(Relaxed) {
        drop(s);
        w.state.lock().seen.retain(|id| *id != spec.id);
        return;
    }
    if s.has(&spec.id) {
        return;
    }
    spec.arrived = s.turns.arrive();
    if keep && !bb_core::util::put_file(&path, j::pretty(&bb_core::Json::to_json(&spec)).as_bytes()) {
        plat::log_warn("job", &format!("{} is left to the other workers: it could not be written to the disk", spec.id));
        return;
    }
    plat::log_info("job", &format!("{} waits here and at {} other worker(s): {}", spec.id, spec.shared.len().saturating_sub(1), spec.command_text()));
    s.turns.waits.insert(spec.id.clone(), turns::Wait { end, ..turns::Wait::default() });
    enqueue(&mut s, spec);
    drop(s);
    w.wake.notify_all();
}

/// the copy goes -> whether there was one
fn drop_copy(w: &Worker, id: &str) -> bool {
    let mut s = w.sched.lock();
    let Some(i) = s.queue.iter().position(|q| q.id == id && !q.shared.is_empty()) else { return false };
    s.queue.remove(i);
    s.turns.waits.remove(id);
    s.dirty = true;
    drop(s);
    bb_core::util::remove_tree(&config::job_dir(&w.dir, id));
    true
}

/// another worker says that it has a job
pub fn told(w: &Worker, id: &str, by: &str) {
    if by == w.cfg.lock().id || !bb_core::util::id_ok(id) {
        return;
    }
    // (while this worker is asking for it right now, the relay's answer says the same)
    if !drop_copy(w, id) && !w.sched.lock().has(id) {
        // it was quicker than the job itself: that one is not taken when it comes
        let mut st = w.state.lock();
        if !st.seen.iter().any(|x| x == id) {
            st.seen.push(String::from(id));
        }
    }
}

/// a job that was about to start gives back what it held
fn let_go(r: &Running, s: &mut Sched) {
    s.running.retain(|x| x.spec.id != r.spec.id);
    s.cores.give_back(r.mask);
    s.turns.settled(&r.spec, false);
    s.dirty = true;
}

/// a shared job that could not be asked for goes back to where it waited, and waits a little
pub fn not_now(s: &mut Sched, r: &Running) {
    let_go(r, s);
    let end = r.cancel.load(Relaxed).then(cancelled_end);
    s.turns.waits.insert(r.spec.id.clone(), turns::Wait { again: tick_ms() + AGAIN_MS, end, ..turns::Wait::default() });
    enqueue(s, r.spec.clone());
}

fn cancelled_end() -> (String, String) {
    (String::from(proto::ST_CANCELLED), String::from("cancelled before it started"))
}

/// Whether a job whose turn it is runs here: at once for this worker's own; a shared one is
/// asked for first.  When it does not, it has given back what it held and is where it belongs.
pub fn mine(w: &Arc<Worker>, r: &Arc<Running>) -> bool {
    let spec = &r.spec;
    if spec.shared.is_empty() {
        return true;
    }
    let me = w.cfg.lock().id.clone();
    let answer = taken::take(&w.relay.fork(), &w.data, &spec.id, &me);
    let mut s = w.sched.lock();
    let runs = match &answer {
        // (an engine that stops meanwhile starts nothing: the next one asks again)
        Ok(by) if *by == me && !w.stopping() => {
            s.turns.settled(spec, true);
            tell(&mut s, spec, &me);
            if r.cancel.load(Relaxed) {
                let_go(r, &mut s);
                drop(s);
                job::refuse(w, spec, proto::ST_CANCELLED, "cancelled before it started");
                false
            } else {
                *r.state.lock() = String::from(proto::ST_SYNCING);
                s.dirty = true;
                true
            }
        }
        Ok(by) if *by != me => {
            let_go(r, &mut s);
            drop(s);
            bb_core::util::remove_tree(&config::job_dir(&w.dir, &spec.id));
            plat::log_info("job", &format!("{} runs on another worker", spec.id));
            false
        }
        _ => {
            not_now(&mut s, r);
            false
        }
    };
    w.wake.notify_all();
    runs
}

fn tell(s: &mut Sched, spec: &JobSpec, me: &str) {
    let to: Vec<String> = spec.shared.iter().filter(|x| *x != me).cloned().collect();
    s.words.push(Word { job: spec.id.clone(), to, tries: 0, at: 0 });
}

/// What goes on beside the scheduler, which must not wait for the relay: the other workers are
/// told what this one took, copies that ended elsewhere go, and jobs that are to end without
/// running are ended -- by the one worker that has them.
pub fn keeper(w: &Worker) {
    let relay = w.relay.fork();
    let me = w.cfg.lock().id.clone();
    let mut next_look = tick_ms() + 2000;
    while !w.stopping() {
        plat::sleep_ms(200);
        let t = tick_ms();
        let (words, ends) = {
            let mut s = w.sched.lock();
            let (go, stay): (Vec<Word>, Vec<Word>) = core::mem::take(&mut s.words).into_iter().partition(|x| x.at <= t);
            s.words = stay;
            let ends: Vec<(JobSpec, (String, String))> = s.queue.iter().filter_map(|q| s.turns.waits.get(&q.id).filter(|x| x.again <= t).and_then(|x| x.end.clone()).map(|e| (q.clone(), e))).collect();
            (go, ends)
        };
        for mut word in words {
            let plain = j::text(&proto::order(proto::ORDER_TAKEN, j::obj([("id", j::s(&word.job)), ("by", j::s(&me))])));
            word.to.retain(|id| {
                let inbox = proto::inbox(id);
                // (404: that worker is unpaired by now)
                relay.ch_append(&inbox, &taken::seal(&w.data, &inbox, plain.as_bytes())).is_err_and(|e| e.status == 0 || e.status >= 500)
            });
            word.tries += 1;
            if !word.to.is_empty() && word.tries < 20 {
                word.at = tick_ms() + AGAIN_MS * word.tries as u64;
                w.sched.lock().words.push(word);
            }
        }
        for (spec, (state, why)) in ends {
            match taken::take(&relay, &w.data, &spec.id, &me) {
                Ok(by) if by == me => {
                    let mut s = w.sched.lock();
                    s.queue.retain(|q| q.id != spec.id);
                    s.turns.waits.remove(&spec.id);
                    tell(&mut s, &spec, &me);
                    drop(s);
                    job::refuse(w, &spec, &state, &why);
                    w.touch();
                }
                Ok(_) => {
                    drop_copy(w, &spec.id);
                }
                Err(_) => {
                    if let Some(x) = w.sched.lock().turns.waits.get_mut(&spec.id) {
                        x.again = tick_ms() + AGAIN_MS;
                    }
                }
            }
        }
        if t >= next_look {
            next_look = t + LOOK_MS;
            look(w, &relay, &me);
        }
    }
}

/// ask the relay about every copy that waits here
fn look(w: &Worker, relay: &bb_core::client::Relay, me: &str) {
    let ids: Vec<String> = {
        let mut s = w.sched.lock();
        let s = &mut *s;
        expire(&s.queue, &mut s.turns);
        s.queue.iter().filter(|q| !q.shared.is_empty()).map(|q| q.id.clone()).collect()
    };
    if ids.is_empty() {
        return;
    }
    let names: Vec<&str> = ids.iter().map(String::as_str).collect();
    let Ok(who) = taken::holders(relay, &w.data, &names) else { return };
    for (id, by) in ids.iter().zip(who) {
        match by {
            Some(by) if by == me => {
                // (the main machine gave it to this one, or the answer to its question was lost)
                let mut s = w.sched.lock();
                if s.queue.iter().any(|q| q.id == *id) {
                    s.turns.waits.entry(id.clone()).or_default().mine = true;
                }
            }
            Some(_) => {
                drop_copy(w, id);
            }
            None => {}
        }
    }
}

/// a job that waits is to go before the ones that do not hurry
pub fn hurry(w: &Worker, id: &str) {
    let mut s = w.sched.lock();
    let Some(q) = s.queue.iter_mut().find(|q| q.id == id && !q.urgent) else { return };
    q.urgent = true;
    let file = if q.shared.is_empty() { "spec.json" } else { OFFER };
    bb_core::util::put_file(&plat::fs::join(&config::job_dir(&w.dir, id), file), j::pretty(&bb_core::Json::to_json(q)).as_bytes());
    s.dirty = true;
    drop(s);
    plat::log_info("job", &format!("{} goes before the jobs that are not urgent", id));
    w.wake.notify_all();
}

/// a job that waits here is cancelled: a shared one ends where it belongs (keeper) -> whether
/// it is one
pub fn cancelled(s: &mut Sched, id: &str) -> bool {
    let shared = s.queue.iter().any(|q| q.id == id && !q.shared.is_empty());
    if shared {
        s.turns.waits.entry(String::from(id)).or_default().end = Some(cancelled_end());
    }
    shared
}
