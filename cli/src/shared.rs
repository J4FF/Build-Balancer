// shared -- a job that goes to the first worker with room for it, from the main machine's side
//
//   choose    which workers a job is offered to -- or the one it is bound to: a named one, the
//             one that holds the workspace a job without files needs, one that is too old to
//             share
//   send      the job into the inbox of each of them, with how long each leaves it to the others
//   look      who has it, where no worker said so yet
//   cancel    the main machine takes a job nobody has itself: then no worker can
//   hurry     a job that waits goes before the ones that are not urgent
//
// Who has a job is written down once, at the relay (bb_core::taken); the workers' half is
// worker/src/shared.rs.  Until one has it, the job's record names the workers it was offered to
// (JobRec::offered) and no worker.  What this machine has to say about a job goes into the
// job's channel like a worker's events, under a key only this machine has: whoever follows the
// job here -- another terminal, the app -- reads it at once.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use bb_core::crypt;
use bb_core::j::{self, Json, Value};
use bb_core::proto::{self, Done, Event, JobBrief, JobSpec, WorkerStatus};
use bb_core::taken;
use bb_core::util::now;

use crate::conf::{Ctx, JobRec, PairedWorker, Project};
use crate::fleet::{self, Needs, WorkerView};
use crate::jobs::{self, Request};

/// How long a worker that does not hold the project's files leaves a job to one that does (ms):
/// long enough for that one to ask for it, too short to matter when it is busy.
const COLD_MS: u64 = 4000;
/// ... one that lends nearly nothing to one that lends much more of what the job asks for
const WEAK_MS: u64 = 3000;
/// ... and each to the next better one: the orders arrive one after the other
const STEP_MS: u64 = 200;
/// how often a job no worker speaks of is asked about (seconds)
const LOOK_SECS: i64 = 30;

/// a worker a job is offered to
#[derive(Clone, Debug)]
pub struct Offer {
    pub worker: PairedWorker,
    head: u64,
    head_cold: u64,
}

/// where a job goes
pub enum Choice {
    /// to this worker (a name or an id; "": the one fleet::pick finds)
    One(String),
    /// to the first of these with room for it
    First(Vec<Offer>),
}

impl JobRec {
    /// whether it still waits for one of several workers to take it
    pub fn open(&self) -> bool {
        self.worker_id.is_empty() && !self.offered.is_empty() && !proto::is_final(&self.state)
    }

    /// " on NAME" for a sentence about it ("" while nobody has it, or nobody ever had)
    pub fn on(&self) -> String {
        if self.worker.is_empty() { String::new() } else { format!(" on {}", self.worker) }
    }

    /// whether it waits for its turn: then it can still be made urgent
    pub fn waits(&self) -> bool {
        matches!(self.state.as_str(), proto::ST_SUBMITTED | proto::ST_QUEUED)
    }
}

/// what an open job waits for
pub fn waits_text(names: &[String]) -> String {
    format!("waits for the first free of: {}", names.join(", "))
}

/// the processors a job would get on a worker
fn cpus(s: &WorkerStatus, cpu: u32) -> u32 {
    if cpu == 0 { s.offer.cpu } else { cpu.min(s.offer.cpu) }
}

/// whether a worker could start a job at once, as far as its last status tells
fn room_now(s: &WorkerStatus, cpu: u32, ram: u64) -> bool {
    s.waiting() == 0 && (s.running.iter().filter(|r| r.cpu > 0).count() as u32) < s.offer.jobs.max(1) && s.cpu_idle() >= cpus(s, cpu) && s.ram_idle() >= ram
}

fn holds(v: &WorkerView, project: &str, slot: &str) -> Option<i64> {
    v.status.as_ref()?.workspaces.iter().find(|w| w.project_id == project && w.slot == slot).map(|w| w.used)
}

/// Which worker a job goes to, or which ones.  `light`: it starts at once beside the others
/// wherever it is sent, so there is nothing to share.
#[allow(clippy::too_many_arguments)]
pub fn choose(ctx: &Ctx, project: Option<&Project>, req: &Request, light: bool, slot: &str, needs: &Needs, views: &[WorkerView], say: &mut dyn FnMut(&str)) -> Result<Choice, String> {
    let named = !req.worker.is_empty() && req.worker != "auto";
    if named {
        return Ok(Choice::One(req.worker.clone()));
    }
    if let Some(p) = project.filter(|_| !req.sync) {
        return holder(ctx, p, req, slot, needs, views, say).map(Choice::One);
    }
    // (without a command: `bb sync`)
    if light || req.argv.is_empty() && req.script.is_empty() && req.systems.is_empty() {
        return Ok(Choice::One(String::new()));
    }
    let fit: Vec<(&WorkerView, &WorkerStatus)> = views.iter().filter(|v| fleet::why_not(v, needs, req.cpu, req.ram).is_none()).filter_map(|v| Some((v, v.status.as_ref()?))).collect();
    let (mut new, old): (Vec<_>, Vec<_>) = fit.into_iter().partition(|x| x.1.knows_shared());
    if new.len() < 2 {
        return Ok(Choice::One(String::new()));
    }
    // A worker that is too old to share gets the job as before, for itself -- where it has room
    // and none of the others does, or has less to do than each of them.
    if !new.iter().any(|x| room_now(x.1, req.cpu, req.ram))
        && let Some(o) = old.iter().min_by_key(|x| (!room_now(x.1, req.cpu, req.ram), x.1.work(), core::cmp::Reverse(x.1.cpu_idle())))
        && (room_now(o.1, req.cpu, req.ram) || new.iter().all(|x| o.1.work() < x.1.work()))
    {
        return Ok(Choice::One(o.0.paired.id.clone()));
    }
    // the better one first: who holds the project's files, who gives the job more processors,
    // who has more of them idle
    let id = project.map_or("", |p| p.id.as_str());
    new.sort_by_key(|x| (holds(x.0, id, slot).is_none(), core::cmp::Reverse((cpus(x.1, req.cpu), x.1.cpu_idle()))));
    let most = new.iter().map(|x| cpus(x.1, req.cpu)).max().unwrap_or(1).max(1) as u64;
    let warm = new.iter().any(|x| holds(x.0, id, slot).is_some());
    let offers = new.iter().enumerate().map(|(i, x)| Offer { worker: x.0.paired.clone(), head: WEAK_MS * (most - cpus(x.1, req.cpu) as u64) / most + STEP_MS * i.min(10) as u64, head_cold: if warm { COLD_MS } else { 0 } });
    Ok(Choice::First(offers.collect()))
}

/// the file that names the last job sent to a slot of a project
fn slot_note(ctx: &Ctx, project: &str, slot: &str) -> String {
    bb_core::util::below(&ctx.dir, &format!("projects/{}/last-{}", project, slot))
}

/// a job was sent to a project's slot: one without files that comes next has to follow it
pub fn sent_to_slot(ctx: &Ctx, spec: &JobSpec) {
    if spec.project_id != proto::ADHOC && !(spec.light && spec.tree.is_empty()) {
        bb_core::util::put_file(&slot_note(ctx, &spec.project_id, &spec.slot), spec.id.as_bytes());
    }
}

/// The worker for a job that brings no files: the one that has them -- or will have, once the
/// job sent before it has run there.  "": nobody has them.
fn holder(ctx: &Ctx, p: &Project, req: &Request, slot: &str, needs: &Needs, views: &[WorkerView], say: &mut dyn FnMut(&str)) -> Result<String, String> {
    let can: Vec<&WorkerView> = views.iter().filter(|v| v.admitted && fleet::unmet(v, needs, req.cpu, req.ram).is_none()).collect();
    // (one that does not get on is as good as away: a job only waits there for who names it)
    let works = |v: &WorkerView| v.online && v.stuck().is_none();
    let last = plat::read_file(&slot_note(ctx, &p.id, slot)).and_then(|b| String::from_utf8(b).ok()).and_then(|id| ctx.load_job(id.trim()));
    if let Some(mut rec) = last {
        let _ = jobs::pump(ctx, &mut rec, 0);
        if rec.open() {
            bind(ctx, &mut rec, &can)?;
        }
        if let Some(v) = can.iter().find(|v| v.paired.id == rec.worker_id) {
            // (the files are there after a job that ran -- unless they were removed since, which
            // a status that is newer than its end tells)
            let ran = matches!(rec.state.as_str(), proto::ST_DONE | proto::ST_FAILED | proto::ST_KILLED);
            let gone = v.status.as_ref().is_some_and(|s| s.time > rec.ended + 5) && holds(v, &p.id, slot).is_none();
            if !proto::is_final(&rec.state) || ran && !gone && works(v) {
                return Ok(v.paired.id.clone());
            }
            // (another worker may hold an older copy: not what this job is about)
            if ran && !gone {
                return Err(offline(p, slot, v));
            }
        }
    }
    let have = |there: bool| can.iter().filter(|v| works(v) == there).filter_map(|v| Some((holds(v, &p.id, slot)?, *v))).max_by_key(|x| x.0).map(|x| x.1);
    if let Some(v) = have(true) {
        return Ok(v.paired.id.clone());
    }
    if let Some(v) = have(false) {
        return Err(offline(p, slot, v));
    }
    say(&format!("note: no worker holds the files of {} (slot {}) yet: without them (--no-sync) the command starts in an empty folder", p.name, slot));
    Ok(String::new())
}

fn offline(p: &Project, slot: &str, v: &WorkerView) -> String {
    let (is, until) = if v.online { ("does not get on", "it does") } else { ("is offline", "it is back") };
    format!("the files of {} (slot {}) are on {}, which {}: send them along (without --no-sync), or name a worker (-w {} waits until {})", p.name, slot, v.paired.name, is, v.paired.name, until)
}

/// Give a job nobody has yet to one worker: a job that follows it in its workspace is about to
/// be sent there.  It may be another one that was quicker; then that one has it.
fn bind(ctx: &Ctx, rec: &mut JobRec, can: &[&WorkerView]) -> Result<(), String> {
    let work = |v: &&&WorkerView| v.status.as_ref().map_or(u64::MAX, WorkerStatus::work);
    let Some(v) = can.iter().filter(|v| v.online && v.stuck().is_none() && rec.offered.contains(&v.paired.id) && !rec.unsure.contains(&v.paired.id)).min_by_key(work) else { return Ok(()) };
    let by = taken::take(&ctx.relay, &ctx.data, &rec.id, &v.paired.id)?;
    has(ctx, rec, &by);
    Ok(())
}

/// a job's record: this worker has it
pub fn has(ctx: &Ctx, rec: &mut JobRec, by: &str) {
    rec.worker_id = String::from(by);
    let w = ctx.workers.iter().find(|w| w.id == by);
    rec.worker = w.map_or_else(|| String::from("a worker that is no longer paired"), |w| w.name.clone());
    rec.system = w.map(|w| w.os.clone()).unwrap_or_default();
    rec.detail = String::new();
}

/// The job into the inbox of each worker, the best one first.  It counts as sent when one of
/// them got it: that one can run it -> the workers it may not have reached.  `suit` makes a
/// copy the one for a worker: what runs may depend on its system (each::suit).
pub fn send(ctx: &Ctx, spec: &JobSpec, offers: &[Offer], suit: &dyn Fn(&mut JobSpec, &WorkerView) -> Result<(), String>, views: &mut [WorkerView]) -> Result<Vec<String>, String> {
    let mut error = String::from("no worker's key can be read; pair them again");
    let mut unsure = Vec::new();
    for o in offers {
        let Some(key) = ctx.pair_key(&o.worker) else {
            unsure.push(o.worker.id.clone());
            continue;
        };
        let mut copy = JobSpec { head: o.head, head_cold: o.head_cold, ..spec.clone() };
        if let Some(Err(e)) = views.iter().find(|v| v.paired.id == o.worker.id).map(|v| suit(&mut copy, v)) {
            error = e;
            unsure.push(o.worker.id.clone());
            continue;
        }
        let inbox = proto::inbox(&o.worker.id);
        let sealed = crypt::seal(&key, &crypt::aad(&ctx.main.id, &inbox), j::text(&proto::order(proto::ORDER_SHARED, j::obj([("job", copy.to_json())]))).as_bytes());
        // (twice: the relay may have closed the kept connection, and a copy that arrives
        // twice is one copy)
        match ctx.relay.ch_append(&inbox, &sealed).or_else(|e| if e.status == 0 { ctx.relay.ch_append(&inbox, &sealed) } else { Err(e) }) {
            Ok(_) => {}
            Err(e) => {
                error = format!("{}", e);
                unsure.push(o.worker.id.clone());
            }
        }
        // the next job of this batch sees them as busier
        if let Some(s) = views.iter_mut().find(|v| v.paired.id == o.worker.id).and_then(|v| v.status.as_mut()) {
            s.queued.push(JobBrief { id: spec.id.clone(), shared: offers.len() as u32, ..JobBrief::default() });
        }
    }
    if unsure.len() < offers.len() { Ok(unsure) } else { Err(error) }
}

/// the key of what this machine says about its own jobs: no other one can make it
fn own_key(ctx: &Ctx) -> Option<[u8; 32]> {
    crypt::pair_key(&ctx.keys, &ctx.keys.public)
}

/// who may speak about a job, with the key and the associated data of each: the workers that
/// have it or may get it, and this machine
pub struct Voice {
    pub id: String,
    key: [u8; 32],
    aad: Vec<u8>,
}

impl Voice {
    pub fn open(&self, sealed: &[u8]) -> Option<Value> {
        crypt::open(&self.key, &self.aad, sealed).and_then(|p| j::parse(&p))
    }
}

pub fn voices(ctx: &Ctx, rec: &JobRec) -> Result<Vec<Voice>, String> {
    let channel = proto::job_channel(&ctx.main.id, &rec.id);
    let voice = |id: &str, key: [u8; 32]| Voice { id: String::from(id), key, aad: crypt::aad(id, &channel) };
    let mut out: Vec<Voice> = Vec::new();
    for w in ctx.workers.iter().filter(|w| if rec.open() { rec.offered.contains(&w.id) } else { w.id == rec.worker_id }) {
        out.push(voice(&w.id, ctx.pair_key(w).ok_or("the worker's key is damaged")?));
    }
    // (one nobody has can still be cancelled, or run out of time, when all of them are gone)
    if out.is_empty() && !rec.open() {
        return Err(format!("the job's worker {} is no longer paired", rec.worker));
    }
    if let Some(key) = own_key(ctx) {
        out.push(voice(&ctx.main.id, key));
    }
    Ok(out)
}

/// say something about a job in its channel
fn speak(ctx: &Ctx, id: &str, what: &Value) -> Result<(), String> {
    let channel = proto::job_channel(&ctx.main.id, id);
    let key = own_key(ctx).ok_or("this machine's key is damaged")?;
    ctx.relay.ch_append(&channel, &crypt::seal(&key, &crypt::aad(&ctx.main.id, &channel), j::text(what).as_bytes()))?;
    Ok(())
}

/// No worker has said anything about an open job: ask now and then who has it -- one that ended
/// right after it took the job says nothing until it is back -> whether the record changed.
/// (Its reader holds the job's lock: jobs::pump.)
pub fn look(ctx: &Ctx, rec: &mut JobRec) -> Result<bool, String> {
    if !rec.open() || now() - rec.looked < LOOK_SECS {
        return Ok(false);
    }
    rec.looked = now();
    let by = match taken::holders(&ctx.relay, &ctx.data, &[&rec.id])?.pop().flatten() {
        Some(by) => by,
        // nobody took it in all that time, and no worker will any more: it does not wait for ever
        None if now() - rec.created > proto::SHARED_DAYS * 86_400 + 3600 => taken::take(&ctx.relay, &ctx.data, &rec.id, &ctx.main.id)?,
        None => return Ok(true),
    };
    if by == ctx.main.id {
        let old = now() - rec.created > proto::SHARED_DAYS * 86_400;
        rec.state = String::from(if old { proto::ST_ERROR } else { proto::ST_CANCELLED });
        rec.error = if old { format!("no worker had room for it within {} days; run it again", proto::SHARED_DAYS) } else { String::from("cancelled before it started") };
        rec.detail = String::new();
        rec.ended = now();
    } else {
        has(ctx, rec, &by);
    }
    Ok(true)
}

fn order_to(ctx: &Ctx, worker: &PairedWorker, kind: &str, job: &str) -> Result<(), String> {
    let key = ctx.pair_key(worker).ok_or("the worker's key is damaged")?;
    let inbox = proto::inbox(&worker.id);
    let order = proto::order(kind, j::obj([("id", j::s(job))]));
    ctx.relay.ch_append(&inbox, &crypt::seal(&key, &crypt::aad(&ctx.main.id, &inbox), j::text(&order).as_bytes()))?;
    Ok(())
}

/// Cancel a job nobody has yet -> the worker that has it after all (its id: that one is to stop
/// it), or None: it is cancelled.
pub fn cancel(ctx: &Ctx, rec: &JobRec) -> Result<Option<String>, String> {
    let by = taken::take(&ctx.relay, &ctx.data, &rec.id, &ctx.main.id)?;
    if by != ctx.main.id {
        return Ok(Some(by));
    }
    let end = Event::Done(Done { state: String::from(proto::ST_CANCELLED), exit: -1, error: String::from("cancelled before it started"), time: now(), ..Done::default() });
    speak(ctx, &rec.id, &end.to_json())?;
    // no worker can take it any more; told, they drop their copies at once
    for w in ctx.workers.iter().filter(|w| rec.offered.contains(&w.id)) {
        let _ = order_to(ctx, w, proto::ORDER_CANCEL, &rec.id);
    }
    Ok(None)
}

/// this machine's word in a job's channel that it is urgent now
pub const SAID_URGENT: &str = "urgent";

/// Have a job that waits go before the ones that are not urgent.
pub fn hurry(ctx: &Ctx, rec: &JobRec) -> Result<(), String> {
    if !rec.waits() {
        return Err(format!("job {} does not wait any more: it is {}", rec.id, rec.state));
    }
    let to: Vec<&PairedWorker> = ctx.workers.iter().filter(|w| if rec.open() { rec.offered.contains(&w.id) } else { w.id == rec.worker_id }).collect();
    if to.is_empty() {
        return Err(format!("the job's worker {} is no longer paired", rec.worker));
    }
    // (an open job is only ever offered to workers that know the order)
    if !rec.open()
        && let Some(s) = fleet::fleet(ctx)?.iter().find(|v| v.paired.id == rec.worker_id).and_then(|v| v.status.clone()).filter(|s| !s.knows_shared())
    {
        return Err(format!("{} runs version {}, which knows no urgent jobs: bring it up to date first (bb update -w {})", s.name, s.version, s.name));
    }
    for w in to {
        order_to(ctx, w, proto::ORDER_URGENT, &rec.id)?;
    }
    speak(ctx, &rec.id, &j::obj([("t", j::s(SAID_URGENT))]))
}
