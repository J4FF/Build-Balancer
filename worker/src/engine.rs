// engine -- the worker itself: what `bb-worker run` and the desktop app both start
//
//   Engine::start(dir)     take the data folder, connect, and work on threads of its own:
//                          the inbox (orders from the relay), the scheduler (start jobs that
//                          fit, watch memory, report the status, follow worker.json, tidy up),
//                          the tool detection, the look at the machine's load (load.rs), and
//                          one thread per running job
//   engine.status()        what this machine offers and does, as it last told the main machine
//   engine.online()        whether the relay took the last status
//   engine.remove_project  remove a project's files here (cleanup.rs)
//   engine.stop()          end the jobs, let the threads go
//
// A worker opens no port (but where its owner lets the main machine connect to it in the same
// network: direct.rs).  It asks the relay for orders (a long poll), runs jobs of the one main
// machine it paired with, and reports what it offers and does.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::Ordering::Relaxed;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8};

use bb_core::client::Relay;
use bb_core::crypt::{self, DataKey};
use bb_core::j::{self, Json, Value};
use agent_core::record;
use bb_core::proto::{self, DriveOffer, Event, JobBrief, JobSpec, Offer, OfferChange, Shot, Tool, WorkerStatus};
use bb_core::taken;
use bb_core::util::{now, size_text, tick_ms};
use bb_exec::sys::Gpu;
use bb_exec::{Cores, CpuMeter};
use plat::sync::{Condvar, Mutex};

use crate::config::{self, Config, State};
use crate::load::{self, Snapshot};
use crate::turns::{Fit, Turns};
use crate::update::Update;
use crate::{cleanup, direct, job, shared, stuck};

/// a job that holds processors right now
pub struct Running {
    pub spec: JobSpec,
    pub state: Mutex<String>,
    /// the processors it holds: their number and which ones (0: not pinned)
    pub cpu: u32,
    pub mask: u64,
    pub ram: u64,
    pub started: i64,
    pub cancel: AtomicBool,
    /// memory of its processes, as its thread last measured it
    pub rss: AtomicU64,
    /// ... and which processes those were
    pub pids: Mutex<Vec<u32>>,
    /// set by the watchdog: why it has to end
    pub kill: Mutex<Option<String>>,
    /// its command runs in its host and is only watched from here: the worker may start
    /// again without waiting for it (Engine::hold)
    pub hosted: AtomicBool,
    /// its end is on its way to the main machine: it only tidies up in its workspace now
    pub ended: AtomicBool,
}

pub struct Sched {
    pub queue: VecDeque<JobSpec>,
    pub running: Vec<Arc<Running>>,
    pub cores: Cores,
    /// workspaces being removed right now (project id, slot; "": all its slots): no job starts in them
    pub removing: Vec<(String, String)>,
    /// the status changed: tell the main machine soon
    pub dirty: bool,
    /// whose turn it is among the jobs that wait
    pub turns: Turns,
    /// what the other workers are still to hear: the shared jobs this one took (shared.rs)
    pub words: Vec<shared::Word>,
}

impl Sched {
    /// whether a job with this id waits or runs here
    pub fn has(&self, id: &str) -> bool {
        self.queue.iter().any(|q| q.id == id) || self.running.iter().any(|r| r.spec.id == id)
    }

    /// the jobs that hold a project's workspace (`slot` "": any of its slots)
    fn jobs_in(&self, project_id: &str, slot: &str) -> impl Iterator<Item = &Arc<Running>> {
        // (the tool cache is every job's)
        let cache = project_id == config::TOOL_CACHE;
        self.running.iter().filter(move |r| cache || r.spec.project_id == project_id && (slot.is_empty() || r.spec.slot == slot))
    }

    /// whether a workspace is being removed right now
    fn going(&self, project_id: &str, slot: &str) -> bool {
        self.removing.iter().any(|x| x.0 == project_id && (x.1.is_empty() || slot.is_empty() || x.1 == slot))
    }
}

/// what a worker lends right now (Worker::lent)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lent {
    pub cpu: u32,
    pub ram: u64,
    /// the processors jobs are dealt from
    pub pool: u32,
    /// by itself: it follows what other programs take
    pub auto: bool,
}

pub struct Worker {
    pub dir: String,
    pub cfg: Mutex<Config>,
    /// the key shared with the main machine
    pub pair: [u8; 32],
    pub data: DataKey,
    pub relay: Relay,
    /// what goes between the main machine and this one without the relay (`relay` looks there
    /// first for everything it fetches)
    pub direct: Arc<direct::Direct>,
    pub sched: Mutex<Sched>,
    pub wake: Condvar,
    pub tools: Mutex<Vec<Tool>>,
    pub state: Mutex<State>,
    pub started: i64,
    /// set once: every thread of this engine ends
    pub stop: Arc<AtomicBool>,
    /// Someone wants this worker to start again with newer programs (RESTART_*; 0: nobody).
    /// Whoever runs the engine -- `bb-worker run`, the app -- acts on it as soon as hold() allows.
    pub restart: AtomicU8,
    /// The programs are being replaced: no job starts.  Jobs that arrive are taken and wait
    /// (on disk, too), so they run after the restart instead of being cut off by it.
    pub hold: AtomicBool,
    pub online: AtomicBool,
    /// the relay no longer admits this worker (401): unpaired, or paired anew elsewhere
    pub unpaired: AtomicBool,
    /// why the last talk with the relay failed ("" while it works)
    pub relay_error: Mutex<String>,
    /// what the scheduler is at, the last status it made, and whether it has ended (stuck.rs)
    pub at: stuck::At,
    pub last: Mutex<Option<WorkerStatus>>,
    over: AtomicBool,
    /// Nobody waits for the scheduler any more, and the data folder may be another engine's:
    /// what it is removing it leaves at the next file, and it begins no other removal.
    pub(crate) cut: AtomicBool,
    /// why the update it was asked for did not work ("": it did, or none was asked for) --
    /// told in the status (update.rs)
    pub update_error: Mutex<String>,
    /// worker.json's time when its settings were taken over last (reload_config)
    settings_time: Mutex<i64>,
    /// the last change of the main machine's to what is lent: its id, and why it was not
    /// taken ("": it was) -- told back in the status
    pub offer_reply: Mutex<(String, String)>,
    /// the last picture of the screen the main machine asked for (shot.rs)
    pub shot: Mutex<Shot>,
    /// the live view of the screen the main machine has open (live.rs), and what wakes its
    /// thread
    pub live: Mutex<crate::live::View>,
    pub live_wake: Condvar,
    /// the terminals the main machine has open here (shell.rs)
    pub shells: crate::shell::Shells,
    /// the machine as a task manager shows it, as the load thread last saw it
    pub load: Mutex<Snapshot>,
    /// the graphics processors, and what each process takes of them (process id, percent),
    /// as their own thread last read them
    pub gpu: Mutex<(Vec<Gpu>, Vec<(u32, u32)>)>,
    /// what the machine lends by itself right now: processors and memory ((0, 0): not
    /// lending by itself, or not measured yet)
    pub auto: Mutex<(u32, u64)>,
    /// someone looks at the load until then (tick_ms): measured and told every two seconds
    pub watch_until: AtomicU64,
    /// the engine stops to start again with newer programs: running jobs are handed over
    /// (they run on in their hosts), not ended
    pub handover: AtomicBool,
    meter: Mutex<CpuMeter>,
}

impl Worker {
    /// What is lent right now: processors, memory, and the processors jobs are dealt from.
    /// As set -- or, lending by itself (Config::auto), what the load thread found free; jobs
    /// are then dealt from all processors, because how many are lent changes while they run.
    pub fn lent(&self) -> Lent {
        let c = self.cfg.lock();
        if c.auto {
            let (cpu, ram) = *self.auto.lock();
            // (not measured yet: what is set, for the first seconds)
            let (cpu, ram) = if cpu == 0 { (c.cpu, c.ram) } else { (cpu, ram) };
            return Lent { cpu, ram, pool: plat::cpu_count().max(1), auto: true };
        }
        Lent { cpu: c.cpu, ram: c.ram, pool: c.cpu, auto: false }
    }

    /// this engine was told to stop, or the system asks the whole program to
    pub fn stopping(&self) -> bool {
        self.stop.load(Relaxed) || plat::service::stop_requested()
    }

    /// Tell this engine to stop.  Under the scheduler's lock, which a job is taken under as
    /// well (take_job): once this returns, the engine writes no job to the disk any more, so
    /// the next engine on this data folder finds there all that was ever taken.
    fn end(&self) {
        let s = self.sched.lock();
        self.stop.store(true, Relaxed);
        drop(s);
        self.wake.notify_all();
    }

    /// whether a job runs in a project's workspace right now (`slot` "": in any of its slots)
    pub fn busy(&self, project_id: &str, slot: &str) -> bool {
        self.sched.lock().jobs_in(project_id, slot).next().is_some()
    }

    /// whether it can be removed in a moment: it is going already, or only jobs hold it that
    /// have ended and tidy up there
    fn soon(&self, project_id: &str, slot: &str) -> bool {
        let s = self.sched.lock();
        let mut jobs = s.jobs_in(project_id, slot).peekable();
        s.going(project_id, slot) || jobs.peek().is_none() || jobs.all(|r| r.ended.load(Relaxed))
    }

    /// tell the main machine soon that something changed
    pub fn touch(&self) {
        self.sched.lock().dirty = true;
        self.wake.notify_all();
    }

    /// Hold a workspace free of jobs so it can be removed (`slot` "": all slots of the project)
    /// -> false while a job runs in it, or while it is being removed already.  No job starts
    /// in it until release_removal.
    pub fn reserve_removal(&self, project_id: &str, slot: &str) -> bool {
        self.reserve(project_id, slot, false)
    }

    /// `ended`: also where a job that has ended still tidies up (remove_reserved waits for it)
    fn reserve(&self, project_id: &str, slot: &str, ended: bool) -> bool {
        let mut s = self.sched.lock();
        if s.jobs_in(project_id, slot).any(|r| !(ended && r.ended.load(Relaxed))) || s.going(project_id, slot) {
            return false;
        }
        s.removing.push((String::from(project_id), String::from(slot)));
        true
    }

    pub fn release_removal(&self, project_id: &str, slot: &str) {
        let mut s = self.sched.lock();
        if let Some(i) = s.removing.iter().position(|x| x.0 == project_id && x.1 == slot) {
            s.removing.swap_remove(i);
        }
        s.dirty = true;
        drop(s);
        self.wake.notify_all();
    }

    /// Remove a project's files here (`slot` "": every slot) -> the bytes freed.  Err while a
    /// job runs in it; jobs that arrive meanwhile wait until it is gone.  One that has ended
    /// is waited for: not for the scheduler's own thread.
    pub fn remove_project(&self, project_id: &str, slot: &str) -> Result<u64, String> {
        if !self.reserve(project_id, slot, true) {
            return Err(String::from(cleanup::BUSY));
        }
        self.remove_reserved(project_id, slot)
    }

    /// The main machine hears of a job's end before the job has let go of its workspace: who
    /// removes the project right then does not mean a job that runs.
    fn remove_reserved(&self, project_id: &str, slot: &str) -> Result<u64, String> {
        let end = tick_ms() + ENDED_MS;
        let mut s = self.sched.lock();
        while s.jobs_in(project_id, slot).next().is_some() && !self.stopping() && tick_ms() < end {
            s = self.wake.wait_timeout(s, Some(500)).0;
        }
        let free = s.jobs_in(project_id, slot).next().is_none();
        drop(s);
        let r = if free { cleanup::remove_project(&self.dir, project_id, slot) } else { Err(String::from(cleanup::BUSY)) };
        self.release_removal(project_id, slot);
        r
    }

    /// Remove the copy of a project's slot in one place (cleanup::remove_in), held free of
    /// jobs meanwhile.
    pub fn remove_in(&self, root: &str, project_id: &str, slot: &str) -> Result<u64, String> {
        self.remove_in_while(root, project_id, slot, &|| true)
    }

    fn remove_in_while(&self, root: &str, project_id: &str, slot: &str, go: &dyn Fn() -> bool) -> Result<u64, String> {
        if !self.reserve_removal(project_id, slot) {
            return Err(String::from(cleanup::BUSY));
        }
        let r = cleanup::remove_in_while(root, project_id, slot, go);
        self.release_removal(project_id, slot);
        r
    }
}

/// Worker::restart: fetch the newest release first, then start again (the main machine asked)
pub const RESTART_UPDATE: u8 = 1;
/// Worker::restart: the programs were replaced already, only start again (`bb-worker update`)
pub const RESTART_ONLY: u8 = 2;
/// what `run` returns when the program is to be started again: as a service the service
/// manager does that for a program that ended with an error
pub const EXIT_RESTART: i32 = 75;

/// what Engine::start says while another engine holds the data folder
pub const BUSY: &str = "a worker already runs on this data folder (bb-worker, its service, or the Build Balancer app)";

/// as long as a removal waits for a job that has ended: a large workspace takes its time to
/// measure (and the end itself, where the relay is away)
const ENDED_MS: u64 = 120_000;

/// run() acts on no wish to start again before this time (tick_ms)
static RESTARTS_NOT_BEFORE: AtomicU64 = AtomicU64::new(0);

/// A restart did not work (main: the new program did not come up): this one works on, and
/// leaves it be for a while -- the programs that are there are seen again and again.
pub fn defer_restarts(ms: u64) {
    RESTARTS_NOT_BEFORE.store(tick_ms() + ms, Relaxed);
}

/// The file that asks the worker running on a data folder to start again.  `bb-worker update`
/// writes it: "now" after it replaced the programs, else the version the programs have -- a
/// worker that runs an older one (its file was replaced by someone else) starts again, too.
pub fn restart_request(dir: &str) -> String {
    plat::fs::join(dir, "restart.request")
}

/// whether a restart request (its text) is one for this program
fn restart_asked(text: &str) -> bool {
    let text = text.trim();
    text == "now" || bb_update::newer(text, bb_core::VERSION)
}

pub fn not_paired(dir: &str) -> String {
    if let Some(why) = bb_core::util::unreadable(&plat::fs::join(dir, "worker.json")) {
        return why;
    }
    // the worker is a service of another user's (one made for its jobs, say)
    if !plat::process::elevated()
        && let Some(u) = bb_exec::svc::unit(bb_exec::svc::WORKER_SERVICE)
        && u.data != dir
    {
        return format!("the worker of this machine is the service {}, and it runs as {}: ask about it with sudo, or as root (sudo bb-worker status)", bb_exec::svc::WORKER_SERVICE, if u.user.is_empty() { "root" } else { &u.user });
    }
    // a pairing made as root and looked for as the person behind sudo, or the other way round,
    // must not look like no pairing at all
    if let Some(other) = config::other_place(dir) {
        let whose = if plat::process::elevated() { "made without sudo: run this command without sudo, too" } else { "made as root: run this command with sudo, too" };
        return format!("{} holds no pairing, but {} does (it was {}; or name the folder with --data)", dir, other, whose);
    }
    // root's folder cannot be looked into from outside; that it is there is enough for a hint
    let system = plat::fs::parent(config::system_dir());
    if !cfg!(windows) && !plat::process::elevated() && dir != config::system_dir() && plat::fs::stat(config::system_dir()).or_else(|| plat::fs::stat(system)).is_some() {
        return format!("{} holds no pairing.  If this machine was paired with sudo, the pairing lies in {}: run this command with sudo, too", dir, config::system_dir());
    }
    format!("this machine is not paired yet ({} has no worker.json): run `bb pair` on the main machine, then `bb-worker join RELAY CODE` here", dir)
}

/// the processors a job holds: all that are lent when it names none, never more than are lent
fn job_cpus(spec: &JobSpec, lent: u32) -> u32 {
    if spec.cpu == 0 { lent } else { spec.cpu.min(lent) }.max(1)
}

fn brief(spec: &JobSpec, state: &str, cpu: u32, ram: u64, started: i64) -> JobBrief {
    JobBrief { id: spec.id.clone(), project: spec.project.clone(), slot: spec.slot.clone(), state: String::from(state), cpu, ram, started, command: spec.command_text().chars().take(200).collect(), shared: spec.shared.len() as u32, urgent: spec.urgent }
}

/// a worker at work
pub struct Engine {
    pub w: Arc<Worker>,
    /// one engine per data folder: held as long as it lives
    _lock: plat::FileLock,
    thread: Option<plat::Thread>,
}

impl Engine {
    pub fn start(dir: &str) -> Result<Engine, String> {
        config::load(dir).ok_or_else(|| not_paired(dir))?;
        let lock = plat::FileLock::acquire(&plat::fs::join(dir, "worker.lock")).ok_or(BUSY)?;
        // (read under the lock: who held it until now may have given the pairing away)
        let cfg = config::load(dir).ok_or_else(|| not_paired(dir))?;
        let p = config::paired(&cfg)?;
        let relay = Relay::open(&cfg.relay, &cfg.relay_fp, &cfg.id, &cfg.token)?;
        let direct = direct::Direct::new(dir, &relay);
        let relay = relay.with_near(direct::Direct::near(&direct, false));
        let cores = Cores::new(cfg.cpu);
        let mut state = j::load::<State>(&plat::fs::join(dir, "state.json")).filter(|s| s.worker.is_empty() || s.worker == cfg.id).unwrap_or_default();
        state.worker = cfg.id.clone();
        // jobs that waited when the worker last stopped wait again
        let (queue, adopt) = job::recover(dir, &cfg.main_id);
        let queue: VecDeque<JobSpec> = queue.into();
        if !queue.is_empty() {
            plat::log_info("worker", &format!("{} job(s) that waited before the restart are queued again", queue.len()));
        }
        let mut turns = Turns::default();
        turns.recovered(&queue);
        shared::expire(&queue, &mut turns);
        let w = Arc::new(Worker {
            dir: String::from(dir),
            cfg: Mutex::new(cfg),
            pair: p.pair,
            data: p.data,
            relay,
            direct,
            sched: Mutex::new(Sched { queue, running: Vec::new(), cores, removing: Vec::new(), dirty: true, turns, words: Vec::new() }),
            wake: Condvar::new(),
            tools: Mutex::new(Vec::new()),
            state: Mutex::new(state),
            started: now(),
            stop: Arc::new(AtomicBool::new(false)),
            restart: AtomicU8::new(0),
            hold: AtomicBool::new(false),
            online: AtomicBool::new(false),
            unpaired: AtomicBool::new(false),
            relay_error: Mutex::new(String::new()),
            at: stuck::At::default(),
            last: Mutex::new(None),
            over: AtomicBool::new(false),
            cut: AtomicBool::new(false),
            // (the first look reads the file in any case: it may have changed since this worker
            // read it, a moment ago when it started)
            settings_time: Mutex::new(0),
            offer_reply: Mutex::new((String::new(), String::new())),
            update_error: Mutex::new(String::new()),
            shot: Mutex::new(Shot::default()),
            live: Mutex::new(crate::live::View::default()),
            live_wake: Condvar::new(),
            shells: crate::shell::Shells::default(),
            load: Mutex::new(Snapshot::default()),
            gpu: Mutex::new((Vec::new(), Vec::new())),
            auto: Mutex::new((0, 0)),
            watch_until: AtomicU64::new(0),
            handover: AtomicBool::new(false),
            meter: Mutex::new(CpuMeter::default()),
        });
        if !w.sched.lock().cores.pinning() {
            plat::log_warn("worker", "jobs cannot be pinned to processors on this machine; they get the lent number as a hint only");
        }
        // The jobs that ran on in their hosts while no worker was here hold their processors
        // and their workspaces before the scheduler first looks: a job that waited would
        // otherwise start beside them.
        let adopted: Vec<(Arc<Running>, job::RunInfo)> = adopt
            .into_iter()
            .map(|(spec, info)| {
                let mut s = w.sched.lock();
                if !info.light {
                    s.cores.claim(info.mask);
                }
                let r = Arc::new(Running { ram: info.ram, spec, state: Mutex::new(String::from(proto::ST_RUNNING)), cpu: info.cpu, mask: info.mask, started: info.started, cancel: AtomicBool::new(false), rss: AtomicU64::new(0), pids: Mutex::new(Vec::new()), kill: Mutex::new(None), hosted: AtomicBool::new(true), ended: AtomicBool::new(false) });
                s.running.push(r.clone());
                s.dirty = true;
                (r, info)
            })
            .collect();
        let (w1, w2, w3) = (w.clone(), w.clone(), w.clone());
        // without the inbox no order would ever arrive, without the scheduler none would start:
        // a worker that looks alive and does nothing is worse than one that does not start
        let threads = plat::thread_spawn(0, Box::new(move || inbox(&w1))).and_then(|_| plat::thread_spawn(0, Box::new(move || scheduler(&w3))));
        let Some(thread) = threads else {
            w.stop.store(true, Relaxed);
            return Err(String::from("the worker's threads could not be started (the system is out of threads or memory)"));
        };
        // the look at the machine: without it the status tells no programs, and a worker that
        // lends by itself lends what is set
        let (w4, w5) = (w.clone(), w.clone());
        if plat::thread_spawn(0, Box::new(move || load_loop(&w4))).is_none() {
            plat::log_warn("worker", "the load of this machine could not be measured (no thread)");
        }
        // (without it the load is told without the graphics processors)
        let _ = plat::thread_spawn(0, Box::new(move || gpu_loop(&w5)));
        // (without it everything goes through the relay)
        let w6 = w.clone();
        if plat::thread_spawn(0, Box::new(move || direct::run(&w6))).is_none() {
            plat::log_warn("worker", "the main machine cannot connect to this worker directly (no thread)");
        }
        // (without it only the main machine sees that a worker does not get on, and not why)
        let w6 = w.clone();
        if plat::thread_spawn(0, Box::new(move || stuck::watch(&w6))).is_none() {
            plat::log_warn("worker", "nobody looks whether this worker gets on (no thread)");
        }
        // which process lends on this data folder: `bb-worker top` tells its jobs by it
        bb_core::util::put_file(&pid_file(dir), format!("{}", bb_exec::sys::own_pid()).as_bytes());
        // (without it a shared job another worker took is found out about when its turn comes)
        let w6 = w.clone();
        if plat::thread_spawn(0, Box::new(move || shared::keeper(&w6))).is_none() {
            plat::log_warn("worker", "nobody looks after the jobs shared with other workers (no thread)");
        }
        // the tools are a help for choosing a worker; jobs run without the list too
        if plat::thread_spawn(0, Box::new(move || tools_loop(&w2))).is_none() {
            plat::log_warn("worker", "the build tools of this machine could not be looked for (no thread)");
        }
        // ... and are followed from here on
        for (r, info) in adopted {
            let w5 = w.clone();
            if plat::thread_spawn(0, Box::new(move || job::adopt(w5, r, info))).is_none() {
                plat::log_error("worker", "a job that ran on could not be taken over (no thread)");
            }
        }
        Ok(Engine { w, _lock: lock, thread: Some(thread) })
    }

    /// what this machine offers and does, as it last told the main machine: every ten seconds,
    /// and when a job starts or ends (None: it has not yet)
    pub fn status(&self) -> Option<WorkerStatus> {
        stuck::status(&self.w)
    }

    pub fn online(&self) -> bool {
        self.w.online.load(Relaxed)
    }

    /// the relay no longer admits this worker: it has to be paired anew
    pub fn unpaired(&self) -> bool {
        self.w.unpaired.load(Relaxed)
    }

    /// why the relay could not be talked to the last time ("" while it can)
    pub fn relay_error(&self) -> String {
        self.w.relay_error.lock().clone()
    }

    /// whether no job runs or waits here
    pub fn idle(&self) -> bool {
        let s = self.w.sched.lock();
        s.running.is_empty() && s.queue.is_empty()
    }

    /// Keep jobs from starting, for replacing the programs -> false (and nothing is held)
    /// while a job is at a point a restart would cut off: fetching its files, sending its
    /// outputs back, or running where its host would not outlive this worker -- or while
    /// somebody works in a terminal here.  A job whose
    /// command runs in its host is no reason to wait: the engine hands it over (hand_over),
    /// and the next one takes it over.  Jobs that arrive meanwhile wait; release() lets
    /// them go, a restart takes them along (they are on disk).
    /// A worker that does not get on waits for no job that has ended and only tidies up: what
    /// holds up the one may hold up the other.
    pub fn hold(&self) -> bool {
        let stuck = self.w.at.stuck().is_some();
        // under the scheduler's lock: it starts jobs under it, so none slips in between
        let s = self.w.sched.lock();
        // (somebody works in a terminal here: that ends with this program)
        if self.w.shells.in_use() {
            return false;
        }
        if !s.running.iter().all(|r| stuck && r.ended.load(Relaxed) || r.hosted.load(Relaxed) && bb_exec::svc::jobs_outlive_worker()) {
            return false;
        }
        self.w.hold.store(true, Relaxed);
        true
    }

    /// let jobs start again (the update did not happen)
    pub fn release(&self) {
        self.w.hold.store(false, Relaxed);
        self.w.touch();
    }

    /// remove a project's files here (Worker::remove_project)
    pub fn remove_project(&self, project_id: &str, slot: &str) -> Result<u64, String> {
        self.w.remove_project(project_id, slot)
    }

    /// End the engine to start again with newer programs: the jobs that run in their hosts
    /// run on, and the next engine on this data folder takes them over; a job that fetches
    /// its files or sends its outputs is waited for.
    pub fn hand_over(self) {
        self.w.handover.store(true, Relaxed);
        self.stop();
    }

    /// End the engine: running jobs are stopped and reported as cancelled, the scheduler is
    /// waited for -- unless it does not get on (stuck.rs): then only the jobs are, for a moment.
    /// (The inbox thread may still wait at the relay for some seconds.  It is not waited for:
    /// from here on it takes no job and leaves the orders it reads to the next engine -- see
    /// Worker::end and take_job.)
    pub fn stop(mut self) {
        self.w.end();
        plat::delete(&pid_file(&self.w.dir));
        plat::delete(&status_file(&self.w.dir));
        if let Some(t) = self.thread.take() {
            while !self.w.over.load(Relaxed) && !stuck::given_up(&self.w) {
                plat::sleep_ms(50);
            }
            if self.w.over.load(Relaxed) {
                t.join();
            } else {
                // (the scheduler would wait for the jobs' threads: they let go of the jobs that
                // run on, or end them)
                let end = tick_ms() + 15_000;
                while tick_ms() < end && self.w.sched.lock().running.iter().any(|r| !r.ended.load(Relaxed)) {
                    plat::sleep_ms(100);
                }
            }
        }
        // (what was started in a terminal ends with it, and the main machine is told)
        self.w.shells.wait_closed();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.w.end();
        // (the data folder's lock goes with this, whatever the scheduler is still at)
        self.w.cut.store(true, Relaxed);
        plat::delete(&pid_file(&self.w.dir));
    }
}

record! {
    /// What the worker that lends on a data folder does, for the app on the same machine
    /// (status.json there): the app shows a worker that lends in the background as if it
    /// lent itself.  Written with every status the worker sends, gone when it stops.
    pub struct LocalStatus {
        pub pid: u32,
        pub time: i64,
        pub online: bool,
        pub unpaired: bool,
        pub relay_error: String,
        /// the last change of the main machine's to what is lent: (id, why not taken)
        pub offer_change: String,
        pub offer_error: String,
        pub status: WorkerStatus,
    }
}

pub fn status_file(dir: &str) -> String {
    plat::fs::join(dir, "status.json")
}

/// The file whose coming ends the worker that lends on a data folder, as stopping it in a
/// terminal would: the app's switch, for a worker that lends in the background.
pub fn stop_request(dir: &str) -> String {
    plat::fs::join(dir, "stop.request")
}

/// the app's settings file whose switch "lend power" this worker follows ("": none)
static SWITCH: Mutex<String> = Mutex::new(String::new());

/// The app without a window (--background): follow the switch in the app's settings, too.
/// A window that switched lending off while this worker was starting found no worker to
/// tell (stop.request) -- the setting says it all the same.
pub fn follow_switch(app_ini: &str) {
    *SWITCH.lock() = String::from(app_ini);
}

/// set by drain()
static DRAIN: AtomicBool = AtomicBool::new(false);

/// Lend no more once the jobs that run now are through: from here on none starts (one that
/// arrives waits, and runs when lending goes on), and run() ends with the last one -- or, with
/// `false`, all of that is taken back.  The menu of the app's symbol, which should not cost
/// the main machine a build.
pub fn drain(on: bool) {
    DRAIN.store(on, Relaxed);
}

/// whether the app's switch says to lend no more (lend=0)
fn switched_off() -> bool {
    let path = SWITCH.lock().clone();
    !path.is_empty() && base::Ini::load(&path).get("worker", "lend") == Some("0")
}

/// The file that names the process that lends on a data folder (while worker.lock is held:
/// one left behind by a worker that was ended hard names nobody).
pub fn pid_file(dir: &str) -> String {
    plat::fs::join(dir, "engine.pid")
}

/// `bb-worker run`, and the app without a window (--background): run(), and after an update
/// the new version in this one's place -- `args` are this program's arguments for that.
pub fn run_again(dir: &str, args: &[String]) -> i32 {
    loop {
        let code = run(dir);
        if code != EXIT_RESTART {
            return code;
        }
        if start_again(dir, args) {
            return 0;
        }
    }
}

/// After run() said EXIT_RESTART: start the program that is there now in this one's place ->
/// whether it took over (false: run() again, it leaves restarts be for a while)
pub fn start_again(dir: &str, args: &[String]) -> bool {
    if bb_update::restart(args) && taken_over(dir) {
        return true;
    }
    // (said where it is seen: the log file is closed between two runs)
    bb_core::util::err("bb-worker: the new version did not start (or ended at once): this one works on and tries again in ten minutes\n");
    defer_restarts(600_000);
    false
}

/// whether another program took the data folder over within a while
fn taken_over(dir: &str) -> bool {
    let lock = plat::fs::join(dir, "worker.lock");
    let end = tick_ms() + 15_000;
    while tick_ms() < end {
        plat::sleep_ms(250);
        // (a look takes the lock for an instant; the new worker tries more than once -- run)
        if plat::FileLock::acquire(&lock).is_none() {
            return true;
        }
    }
    false
}

/// whether a worker lends on this data folder right now (bb-worker run, the service, the
/// app in the background or in its window)
pub fn lends(dir: &str) -> bool {
    config::load(dir).is_some() && plat::FileLock::acquire(&plat::fs::join(dir, "worker.lock")).is_none()
}

/// `bb-worker run`: work until the system asks the program to stop -> the exit code
pub fn run(dir: &str) -> i32 {
    // (a worker that was started again after an update: the one before it may hold the log
    // file for a moment longer)
    let log = plat::fs::join(&plat::fs::join(dir, "logs"), "worker.log");
    for _ in 0..30 {
        if plat::log_file(Some(&log), 10 << 20, 3) {
            break;
        }
        plat::sleep_ms(100);
    }
    // The data folder's lock can be taken for a moment by someone who is no worker: the
    // worker this one follows (it started this one and is on its way out), or a command that
    // asks whether a worker runs here.  A worker that was started again has nobody to start
    // it a second time, so it does not give up at the first look.
    let mut waited = 0;
    let e = loop {
        match Engine::start(dir) {
            Ok(e) => break e,
            Err(m) if m == BUSY && waited < 3000 => {
                // (not the rhythm in which the worker before this one looks: main's taken_over)
                plat::sleep_ms(200);
                waited += 200;
            }
            Err(m) => {
                plat::log_error("worker", &m);
                return 1;
            }
        }
    };
    {
        let c = e.w.cfg.lock();
        bb_core::util::out(&format!("{} worker \"{}\" ({}) for main machine \"{}\" through {}\n{}", bb_core::PRODUCT, c.name, c.id, c.main_name, c.relay, config::offer_text(&c)));
    }
    plat::log_info("worker", &format!("version {} started", bb_core::VERSION));
    let mut update = Update::new(RESTARTS_NOT_BEFORE.load(Relaxed));
    // (one left from a stop that came while no worker ran is no word to this one)
    plat::delete(&stop_request(dir));
    let (mut next_switch, mut draining) = (0u64, false);
    while !plat::service::stop_requested() {
        plat::sleep_ms(300);
        // the app's switch: lend no more (a file from the window, or the app's setting --
        // looked at every two seconds, the first time right after the data folder was taken)
        let off = tick_ms() >= next_switch && {
            next_switch = tick_ms() + 2000;
            switched_off()
        };
        if off || plat::file_exists(&stop_request(dir)) == 1 {
            plat::delete(&stop_request(dir));
            plat::log_info("worker", "asked to stop (the app's switch)");
            break;
        }
        // no more jobs, and the end with the last one that runs (drain) -- or on after all
        if DRAIN.load(Relaxed) != draining {
            draining = !draining;
            if draining { e.w.hold.store(true, Relaxed) } else { e.release() }
        }
        if draining {
            if e.w.sched.lock().running.is_empty() {
                plat::log_info("worker", "asked to stop once the running jobs are through");
                break;
            }
            continue;
        }
        // A newer version that this program cannot put in its place itself: no job waits for
        // what comes of that.
        if update.without_a_break(&e.w) {
            continue;
        }
        // ... and one that it can: as soon as hold() allows, fetch it (if that is still to do)
        // and start again.  From the moment that is decided no job starts any more: one that
        // arrives waits, and runs after the restart.
        if e.w.restart.load(Relaxed) == 0 || !update.due() || !e.hold() {
            continue;
        }
        let ready = match e.w.restart.swap(0, Relaxed) {
            0 => false,
            RESTART_ONLY => true,
            _ => match crate::update::programs(&mut |m| plat::log_info("update", m)) {
                Ok(Some(v)) => {
                    plat::log_info("update", &format!("version {} is installed", v));
                    true
                }
                Ok(None) => {
                    plat::log_info("update", "asked to update: this is the newest version already");
                    update.done(&e.w)
                }
                Err(m) => update.failed(&e.w, &m, true),
            },
        };
        if !ready {
            e.release();
            continue;
        }
        plat::log_info("worker", "starting again with the new programs");
        e.hand_over();
        // The log file goes to whoever runs next.  While this program still holds it, the
        // new one cannot open it and would run without a log for as long as it lives.
        plat::log_file(None, 0, 0);
        return EXIT_RESTART;
    }
    plat::log_info("worker", "stopping");
    e.stop();
    0
}

/// remove the projects somebody on this machine asked to have removed (bb-worker clean), and
/// those a worker before this one had begun to
fn remove_asked(w: &Worker) {
    w.at.removing("removing projects it was asked to remove");
    let go = || !w.cut.load(Relaxed);
    cleanup::take_requests(&w.dir, &mut |project, slot| {
        // (the wish stays for the engine that has the data folder now)
        if !go() {
            return false;
        }
        // (nothing waits on this thread: what cannot go right now goes at the next look)
        if !w.reserve_removal(project, slot) {
            let soon = w.soon(project, slot);
            if !soon {
                plat::log_warn("worker", cleanup::BUSY);
            }
            return !soon;
        }
        let r = cleanup::remove_project_while(&w.dir, project, slot, &go);
        w.release_removal(project, slot);
        if let Err(e) = r {
            plat::log_warn("worker", &e);
        }
        go()
    });
}

/// start jobs, hold the limits, report, follow the settings, tidy up -- until the engine stops
fn scheduler(w: &Arc<Worker>) {
    w.meter.lock().percent();
    let (mut next_status, mut next_cfg, mut next_tidy, mut next_resend) = (0u64, tick_ms() + 3000, tick_ms() + 5000, 0u64);
    // an end is told again once the job's own attempt (five minutes at most) is surely over
    let mut resend_age = 0i64;
    let mut online: Option<bool> = None;
    let remove = |what: &str, r: &str, p: &str, s: &str| {
        w.at.removing(what);
        w.remove_in_while(r, p, s, &|| !w.cut.load(Relaxed))
    };
    // (before a job starts in what was to go)
    remove_asked(w);
    // this program's file was seen to be replaced (said and acted on once)
    let mut replaced = false;
    while !w.stopping() {
        let t = tick_ms();
        if t >= next_cfg {
            next_cfg = t + 3000;
            w.at.step("reading its settings");
            reload_config(w);
            remove_asked(w);
            w.at.step("looking for drives it is to use no more");
            // a drive that was given up: what lies there goes as soon as no job runs in it
            let c = w.cfg.lock().clone();
            if c.disk == 0 || c.stores.iter().any(|s| s.disk == 0) {
                cleanup::give_up(&w.dir, &c, &|r, p, s| remove("removing a project from a drive that was given up", r, p, s));
            }
            w.at.step("looking whether its programs were replaced");
            // `bb-worker update` asks whoever runs here to start again with the programs that
            // are there now
            if let Some(text) = plat::read_file(&restart_request(&w.dir)) {
                plat::delete(&restart_request(&w.dir));
                if restart_asked(&String::from_utf8_lossy(&text)) {
                    w.restart.fetch_max(RESTART_ONLY, Relaxed);
                }
            }
            // ... and nobody needs to ask: an update made from anywhere else -- `bb update`,
            // the app, an installer, another user who cannot write to this data folder -- put
            // another file in this program's place, and that is seen here
            if !replaced && bb_update::replaced() {
                replaced = true;
                plat::log_info("update", "the programs were replaced by a newer version");
                w.restart.fetch_max(RESTART_ONLY, Relaxed);
            }
        }
        if t >= next_tidy {
            next_tidy = t + 3_600_000;
            let days = w.cfg.lock().keep_days;
            w.at.step("looking for projects that were not used for long");
            cleanup::expire(&w.dir, days, &|r, p, s| remove("removing a project that was not used for long", r, p, s));
            w.at.removing("removing the records of old jobs");
            job::prune(&w.dir);
        }
        if t >= next_resend {
            next_resend = t + 30_000;
            w.at.step("telling the main machine how earlier jobs ended");
            job::resend_pending(w, resend_age);
            resend_age = 360;
        }
        w.at.step("choosing the next job");
        start_jobs(w);
        watch_memory(w);
        let dirty = core::mem::take(&mut w.sched.lock().dirty);
        if dirty || t >= next_status {
            next_status = t + 10_000;
            let st = status(w);
            *w.last.lock() = Some(st.clone());
            w.at.step("sending its status to the relay");
            let ok = put_status(w, &w.relay, &st);
            put_local(w, ok, st);
            w.online.store(ok, Relaxed);
            if online != Some(ok) {
                // (one that no longer admits this worker said so in put_status)
                if ok {
                    plat::log_info("worker", "connected to the relay");
                } else if !w.unpaired.load(Relaxed) {
                    plat::log_info("worker", &format!("the relay is not reachable ({}); trying again", w.relay_error.lock().as_str()));
                }
                online = Some(ok);
            }
        }
        w.at.rest();
        let g = w.sched.lock();
        if !g.dirty && !w.stopping() {
            let ms = g.turns.sleep_ms(tick_ms());
            let _ = w.wake.wait_timeout(g, Some(ms));
        }
    }
    w.at.rest();
    // the job threads see the stop, end their processes and report -- or, handing over, let
    // go of them (what still fetches its files or sends its outputs is waited for)
    let rounds = if w.handover.load(Relaxed) { 6000 } else { 150 };
    for _ in 0..rounds {
        if w.sched.lock().running.is_empty() {
            break;
        }
        plat::sleep_ms(100);
    }
    w.online.store(false, Relaxed);
    w.over.store(true, Relaxed);
}

/// Take over a changed worker.json (bb-worker config, the app's sliders).  The scheduler does
/// every few seconds, and an open terminal by itself (shell.rs): the scheduler may wait for the
/// relay just then.
pub fn reload_config(w: &Worker) {
    // (held to the end: of two that look at once none takes over what is older)
    let mut seen = w.settings_time.lock();
    let path = plat::fs::join(&w.dir, "worker.json");
    let t = plat::fs::stat(&path).map_or(0, |m| m.mtime_ns);
    if t == *seen {
        // processors that could not be re-dealt while jobs ran
        let pool = w.lent().pool;
        let mut s = w.sched.lock();
        if s.running.is_empty() && s.cores.lent_count() != pool && s.cores.pinning() {
            s.cores = Cores::new(pool);
        }
        return;
    }
    // (one that cannot be read right now is looked at again)
    let Some(new) = config::load(&w.dir) else { return };
    *seen = t;
    let mut cur = w.cfg.lock();
    if new.id != cur.id || new.secret != cur.secret {
        plat::log_warn("worker", "worker.json now holds another pairing: restart the worker to use it");
        return;
    }
    if *cur != new {
        plat::log_info("worker", &format!("settings taken over: {}", config::offer_line(&new)));
        *cur = new;
        drop(cur);
        w.sched.lock().dirty = true;
    }
}

/// start every queued job that fits into what is lent and free, in the order of turns.rs
fn start_jobs(w: &Arc<Worker>) {
    // where this worker keeps projects, for the shared jobs that look for one that holds theirs
    let roots: Vec<String> = if w.sched.lock().queue.iter().any(|q| q.head_cold > 0) {
        let c = w.cfg.lock().clone();
        config::places(&w.dir, &c).into_iter().filter(|p| p.limit > 0).map(|p| p.root).collect()
    } else {
        Vec::new()
    };
    let mut kept: Vec<(String, String, bool)> = Vec::new();
    let mut here = |q: &JobSpec| {
        if let Some(k) = kept.iter().find(|k| k.0 == q.project_id && k.1 == q.slot) {
            return k.2;
        }
        let there = roots.iter().any(|r| plat::file_exists(&config::ws_dir(r, &q.project_id, &q.slot)) == 2);
        kept.push((q.project_id.clone(), q.slot.clone(), there));
        there
    };
    let lent = w.lent();
    let (lent_cpu, lent_ram, lent_jobs) = (lent.cpu, lent.ram, w.cfg.lock().jobs.max(1));
    // by itself: what is free right now, which a job has to fit into (load::may_start)
    let (free, ram_total) = (if lent.auto { bb_exec::sys::mem_free() } else { None }, plat::mem_total());
    loop {
        let mut s = w.sched.lock();
        // the programs are being replaced: what waits keeps waiting (Engine::hold) -- and what an
        // engine that was stopped still has is the next one's
        if w.hold.load(Relaxed) || w.stopping() {
            return;
        }
        // (light jobs hold nothing and are not among the jobs at once)
        let held_cpu: u32 = s.running.iter().map(|r| r.cpu).sum();
        // What the running jobs hold of the lent memory: what they asked for.  By itself,
        // nothing ends a job that takes more than that, so there it is what they take --
        // and what they asked for and have not taken yet is spoken for in what is free.
        let held_ram: u64 = s.running.iter().map(|r| if lent.auto { r.ram.max(r.rss.load(Relaxed)) } else { r.ram }).sum();
        let promised: u64 = s.running.iter().map(|r| r.ram.saturating_sub(r.rss.load(Relaxed))).sum();
        let room = |ask: u64| !lent.auto || load::may_start(ask + promised, free, ram_total);
        let light = s.running.iter().filter(|r| r.spec.light).count();
        let heavy = s.running.len() - light;
        // the lent number changed: deal the processors anew as soon as no job holds any
        if s.running.is_empty() && s.cores.pinning() && s.cores.lent_count() != lent.pool {
            s.cores = Cores::new(lent.pool);
        }
        // what the allocator can really pin a job to (fewer than lent when this process itself
        // may only run on some processors)
        let pin_max = s.cores.lent_count();
        let pinned = |cpu: u32| cpu.min(pin_max);
        // (taken out for the look: `fit` reads the rest of the scheduler)
        let mut turns = core::mem::take(&mut s.turns);
        let fit = |q: &JobSpec| {
            let in_ws = s.running.iter().any(|r| r.spec.project_id == q.project_id && r.spec.slot == q.slot);
            // none in a workspace that is being removed
            // (nor while the tool cache goes: every job uses it)
            if s.going(&q.project_id, &q.slot) || s.going(config::TOOL_CACHE, "") {
                return Fit::Busy;
            }
            if q.light {
                // Beside the others, holding nothing: only a few at a time.  One that brings
                // files waits for the workspace like any job; one that does not shares it.
                return if light < proto::LIGHT_AT_ONCE && (q.tree.is_empty() || !in_ws) && room(q.ram) { Fit::Now } else { Fit::Busy };
            }
            // one job per workspace
            if in_ws {
                return Fit::Busy;
            }
            // (by itself: what other programs hold is not coming back when the jobs here end)
            let ours: u64 = s.running.iter().map(|r| r.rss.load(Relaxed)).sum();
            if q.ram > lent_ram || lent.auto && !load::may_start(q.ram, free.map(|f| f + ours), ram_total) {
                return Fit::Never;
            }
            let cpu = job_cpus(q, lent_cpu);
            // a job that is to be pinned waits for processors of its own rather than run on all
            let cores_free = !s.cores.pinning() || s.cores.free_count() >= pinned(cpu);
            if (heavy as u32) < lent_jobs && cores_free && held_cpu + cpu <= lent_cpu && held_ram + q.ram <= lent_ram && room(q.ram) { Fit::Now } else { Fit::Room }
        };
        let next = turns.next(&s.queue, tick_ms(), &fit, &mut here);
        s.turns = turns;
        let Some(i) = next else { return };
        let Some(spec) = s.queue.remove(i) else { return };
        s.turns.start(&spec);
        // a light job runs on all the lent processors, holding none of them
        let (cpu, mask, ram) = if spec.light {
            (0, s.cores.lent_mask(), 0)
        } else {
            let cpu = job_cpus(&spec, lent_cpu);
            (cpu, s.cores.take(pinned(cpu)), spec.ram)
        };
        // (a shared job waits on until the relay said that it is this worker's: shared::mine)
        let state = if spec.shared.is_empty() { proto::ST_SYNCING } else { proto::ST_QUEUED };
        let r = Arc::new(Running { ram, spec, state: Mutex::new(String::from(state)), cpu, mask, started: now(), cancel: AtomicBool::new(false), rss: AtomicU64::new(0), pids: Mutex::new(Vec::new()), kill: Mutex::new(None), hosted: AtomicBool::new(false), ended: AtomicBool::new(false) });
        s.running.push(r.clone());
        s.dirty = true;
        drop(s);
        let (w2, r2) = (w.clone(), r.clone());
        let run = move || {
            if shared::mine(&w2, &r2) {
                job::run(w2, r2)
            }
        };
        if plat::thread_spawn(0, Box::new(run)).is_none() {
            // give back what the job held and tell its main machine: nothing may wait for a job that never ran
            plat::log_error("worker", "no thread for a job could be started");
            if !r.spec.shared.is_empty() {
                // (nobody's yet: it waits on, here and at the other workers)
                shared::not_now(&mut w.sched.lock(), &r);
                return;
            }
            {
                let mut s = w.sched.lock();
                s.running.retain(|x| !Arc::ptr_eq(x, &r));
                if !r.spec.light {
                    s.cores.give_back(r.mask);
                }
                s.dirty = true;
            }
            job::refuse(w, &r.spec, proto::ST_ERROR, "the worker could not start a thread for the job (out of threads or memory); run it again");
            return;
        }
    }
}

/// The memory limit: when the jobs together hold more than is lent, the one furthest above
/// what it asked for has to end.
fn watch_memory(w: &Worker) {
    let lent = w.lent();
    let s = w.sched.lock();
    let total: u64 = s.running.iter().map(|r| r.rss.load(Relaxed)).sum();
    if lent.auto {
        // Lending by itself: what is lent shrinks when other programs take more, and a job
        // that runs is not ended for that -- only when the machine itself runs short.
        // (a system that does not say what is free gives nothing to go by; one that says
        // "none" is the case this is for)
        let Some(free) = bb_exec::sys::mem_free() else { return };
        if total == 0 || free >= load::floor(plat::mem_total()) {
            return;
        }
        if let Some(v) = s.running.iter().max_by_key(|r| r.rss.load(Relaxed).saturating_sub(r.ram)) {
            let mut k = v.kill.lock();
            if k.is_none() {
                let why = format!("memory: the machine had only {} left for its own programs, and this job held {} (the worker lends by itself what is free: bb-worker config --auto)", size_text(free), size_text(v.rss.load(Relaxed)));
                plat::log_warn("worker", &format!("{}: {}", v.spec.id, why));
                *k = Some(why);
            }
        }
        return;
    }
    let lent = lent.ram;
    if lent == 0 || total <= lent {
        return;
    }
    if let Some(v) = s.running.iter().max_by_key(|r| r.rss.load(Relaxed).saturating_sub(r.ram)) {
        let mut k = v.kill.lock();
        if k.is_none() {
            let why = format!("memory limit: the jobs held {} of the {} this worker lends (this one {}; bb-worker config --ram)", size_text(total), size_text(lent), size_text(v.rss.load(Relaxed)));
            plat::log_warn("worker", &format!("{}: {}", v.spec.id, why));
            *k = Some(why);
        }
    }
}

/// (the scheduler's: it says what is asked next, before everything that can hang -- stuck.rs)
fn status(w: &Worker) -> WorkerStatus {
    let c = w.cfg.lock().clone();
    w.at.step("looking for the drives it keeps projects on");
    // Every place that is there, with what it lends and what the projects in it take -- and
    // the drives named that are not there right now.  The disk in all: every place that lends
    // something, each volume counted once.
    let (mut free, mut total, mut volumes) = (0u64, 0u64, Vec::new());
    let (mut drives, mut workspaces) = (Vec::new(), Vec::new());
    for p in config::places(&w.dir, &c) {
        let place = if p.path.is_empty() { w.dir.as_str() } else { p.path.as_str() };
        w.at.step(format!("looking at the projects in {}", place));
        let (f, t) = plat::fs::free_space(place).unwrap_or((0, 0));
        let dev = plat::fs::stat(place).map_or(0, |m| m.dev);
        if p.limit > 0 && !volumes.contains(&dev) {
            volumes.push(dev);
            free += f;
            total += t;
        }
        let here = config::workspaces_in(&p.root);
        drives.push(DriveOffer { path: p.path.clone(), lent: p.limit, used: here.iter().map(|x| x.bytes).sum(), free: f, total: t, there: true });
        workspaces.extend(here);
    }
    drives.extend(c.stores.iter().filter(|s| s.disk > 0 && !config::store_there(s)).map(|s| DriveOffer { path: s.path.clone(), lent: s.disk, ..DriveOffer::default() }));
    let lent_disk: u64 = drives.iter().filter(|d| d.there).map(|d| d.lent).sum();
    let ((offer_change, offer_error), update_error) = (w.offer_reply.lock().clone(), w.update_error.lock().clone());
    let (lent, load) = (w.lent(), w.load.lock().clone());
    w.at.step("asking the system how the machine is");
    // everything that asks the system or takes another lock comes before the scheduler's lock
    let (host, cpu_model, ram_free, cpu_busy) = (plat::net::hostname(), plat::cpu_brand(), bb_exec::sys::mem_available(), w.meter.lock().percent());
    let (tools, near) = (w.tools.lock().clone(), w.direct.told());
    let s = w.sched.lock();
    // (a shared job whose turn it is waits on until the relay said whose it is)
    let asking = s.running.iter().filter(|r| *r.state.lock() == proto::ST_QUEUED).map(|r| &r.spec);
    let mut queued: Vec<&JobSpec> = asking.chain(s.queue.iter()).collect();
    // (the urgent ones first: they are next, and the list may be cut)
    queued.sort_by_key(|q| !q.urgent);
    let more = queued.len().saturating_sub(proto::STATUS_QUEUED);
    let queued = queued.into_iter().take(proto::STATUS_QUEUED).map(|q| brief(q, proto::ST_QUEUED, job_cpus(q, lent.cpu), q.ram, 0)).collect();
    WorkerStatus {
        time: now(),
        id: c.id.clone(),
        name: c.name.clone(),
        version: String::from(bb_core::VERSION),
        protocol: bb_core::PROTOCOL,
        os: String::from(bb_core::os_name()),
        arch: String::from(bb_core::arch_name()),
        host,
        cpu_model,
        cpu_total: plat::cpu_count(),
        ram_total: plat::mem_total(),
        ram_free,
        cpu_busy,
        disk_total: total,
        disk_free: free,
        offer: Offer { cpu: lent.cpu, ram: lent.ram, disk: lent_disk, jobs: c.jobs },
        cpu_reserved: s.running.iter().map(|r| r.cpu).sum(),
        ram_reserved: s.running.iter().map(|r| r.ram).sum(),
        // (a light job reserves nothing at admission, but what it asked for still counts as held)
        ram_used: s.running.iter().map(|r| r.spec.ram.max(r.rss.load(Relaxed))).sum(),
        leave_running: c.leave_running,
        // (anything but "normal" runs jobs low, and so does lending by itself)
        priority: String::from(if c.priority == "normal" && !lent.auto { "normal" } else { "low" }),
        auto: lent.auto,
        set_cpu: c.cpu,
        set_ram: c.ram,
        load_time: load.time,
        load_cpu: load.busy,
        jobs_cpu: load.jobs_cpu,
        jobs_ram: load.jobs_ram,
        tasks: load.tasks,
        procs: load.procs,
        gpus: load.gpus,
        drives,
        offer_locked: c.offer_locked,
        offer_change,
        offer_error,
        update_error,
        shots: !c.no_screenshots,
        shot: w.shot.lock().clone(),
        control: !c.no_screenshots && !c.no_control,
        terminal: c.terminal,
        files: crate::files::told(&crate::files::shared(&c, &w.dir)),
        lan: near.lan.iter().map(|a| format!("{}", a)).collect(),
        direct_port: near.port as u32,
        direct_fp: near.fp,
        disk_used: workspaces.iter().map(|x| x.bytes).sum(),
        enforce_cpu: String::from(if s.cores.pinning() { "affinity" } else { "hint" }),
        enforce_ram: String::from("watchdog"),
        // (how a job is held to its folders, where it is: the quota then covers all it writes)
        enforce_disk: String::from(match bb_exec::confine::kind() {
            how if !how.is_empty() && !c.write_anywhere => how,
            _ => "quota",
        }),
        running: s.running.iter().filter(|r| *r.state.lock() != proto::ST_QUEUED).map(|r| brief(&r.spec, &r.state.lock(), r.cpu, r.ram, r.started)).collect(),
        queued,
        queued_more: more as u32,
        workspaces,
        tools,
        tags: c.tags.clone(),
        started: w.started,
        // (whoever says that of it: stuck::watch)
        stuck: String::new(),
        stuck_secs: 0,
    }
}

/// for the app on this machine: a worker in the background shows there
pub(crate) fn put_local(w: &Worker, online: bool, status: WorkerStatus) {
    let (offer_change, offer_error) = w.offer_reply.lock().clone();
    let local = LocalStatus { pid: bb_exec::sys::own_pid(), time: now(), online, unpaired: w.unpaired.load(Relaxed), relay_error: w.relay_error.lock().clone(), offer_change, offer_error, status };
    bb_core::util::put_file(&status_file(&w.dir), j::text(&local.to_json()).as_bytes());
}

/// tell the main machine, over `relay` -> whether the relay took it
pub(crate) fn put_status(w: &Worker, relay: &Relay, st: &WorkerStatus) -> bool {
    let sealed = crypt::seal(&w.pair, &crypt::aad(&st.id, "status"), j::text(&st.to_json()).as_bytes());
    match relay.status_put(&sealed) {
        Ok(()) => {
            w.unpaired.store(false, Relaxed);
            w.relay_error.lock().clear();
            true
        }
        Err(e) => {
            *w.relay_error.lock() = format!("{}", e);
            // said once, not every ten seconds
            if e.status == 401 && !w.unpaired.swap(true, Relaxed) {
                plat::log_error("worker", "the relay no longer admits this worker: it was removed on the main machine, or this machine was paired anew elsewhere.  Pair it again (bb-worker join RELAY CODE, or the app)");
            }
            false
        }
    }
}

/// Read the graphics processors, at the pace of the looks at the machine but on a thread of
/// its own: asking them can take seconds (nvidia-smi is a program to run), and neither
/// what is lent nor the status waits for that -- they take the last reading.
fn gpu_loop(w: &Worker) {
    let mut meter = bb_exec::sys::GpuMeter::new();
    // (how busy is a rate: the first reading tells none)
    meter.read();
    let mut last = tick_ms().saturating_sub(8500);
    while !w.stopping() {
        let watched = tick_ms() < w.watch_until.load(Relaxed);
        if tick_ms() < last + if watched { 2000 } else { 10_000 } {
            plat::sleep_ms(200);
            continue;
        }
        last = tick_ms();
        let read = meter.read();
        *w.gpu.lock() = read;
    }
}

/// Look at the machine as a task manager does: every ten seconds, and every two while
/// someone watches (ORDER_WATCH) or the machine lends by itself -- which is decided here,
/// from what everything but the jobs takes (load.rs).
fn load_loop(w: &Worker) {
    let mut meter = bb_exec::LoadMeter::new();
    let (mut auto, mut owned) = (load::Auto::default(), load::Owned::default());
    // (a share of the processors takes two looks)
    meter.look();
    // (the first look that tells comes two seconds after the start, not ten)
    let mut last = tick_ms().saturating_sub(8000);
    while !w.stopping() {
        let (watched, by_itself) = (tick_ms() < w.watch_until.load(Relaxed), w.cfg.lock().auto);
        if tick_ms() < last + if watched || by_itself { 2000 } else { 10_000 } {
            plat::sleep_ms(200);
            continue;
        }
        last = tick_ms();
        let look = meter.look();
        let pids: Vec<u32> = w.sched.lock().running.iter().flat_map(|r| r.pids.lock().clone()).collect();
        let (gpus, gpu_of) = w.gpu.lock().clone();
        let snap = Snapshot::of(&look, &gpus, &gpu_of, &owned.of(&pids, &look), bb_exec::sys::own_pid(), now());
        let offer = if by_itself { auto.offer(&snap, plat::cpu_count().max(1), plat::mem_total(), bb_exec::sys::mem_available()) } else { (0, 0) };
        if !by_itself {
            auto.clear();
        }
        let before = core::mem::replace(&mut *w.auto.lock(), offer);
        let changed = before != offer;
        // (said when it begins, not with every change: that is what the status is for)
        if by_itself && before == (0, 0) {
            plat::log_info("worker", &format!("lending by itself what the machine has free: {} processors and {} of memory right now", offer.0, size_text(offer.1)));
        }
        *w.load.lock() = snap;
        // told at once: what is lent changed (jobs may fit now), or someone is looking
        if changed || watched {
            w.sched.lock().dirty = true;
            w.wake.notify_all();
        }
    }
}

/// look for the build tools now and every half hour (a new compiler shows up without a restart)
fn tools_loop(w: &Worker) {
    let mut first = true;
    loop {
        let extra = w.cfg.lock().tools.clone();
        // the first time each tool is told as it is found: jobs may be waiting for it
        let found = bb_exec::tools::detect_with(&extra, &mut |t| {
            if first {
                w.tools.lock().push(t.clone());
                w.touch();
            }
        });
        first = false;
        let changed = {
            let mut t = w.tools.lock();
            let changed = *t != found;
            *t = found;
            changed
        };
        if changed {
            w.touch();
        }
        for _ in 0..1800 {
            if w.stopping() {
                return;
            }
            plat::sleep_ms(1000);
        }
    }
}

fn save_state(w: &Worker) {
    let s = w.state.lock().clone();
    bb_core::util::put_file(&plat::fs::join(&w.dir, "state.json"), j::pretty(&s.to_json()).as_bytes());
}

/// how often where the inbox was read is written down while only a live view's orders come (ms)
const LIVE_SAVE_MS: u64 = 3000;

/// read orders from the relay until the engine stops
fn inbox(w: &Arc<Worker>) {
    let relay = w.relay.fork();
    let (id, main) = {
        let c = w.cfg.lock();
        (c.id.clone(), c.main_id.clone())
    };
    let channel = proto::inbox(&id);
    let aad = crypt::aad(&main, &channel);
    // (the orders of a live view come ten times a second: where they were read is written down
    // once in LIVE_SAVE_MS for them -- one read again after a restart opens nothing that its
    // own stop, read again with it, does not end)
    let (mut saved_at, mut unsaved) = (0u64, false);
    // There may be more orders than one answer brings: after a start, after the relay was away
    // and after the machine slept.  Until all of them are read, no shared job starts -- the
    // word that it is cancelled or runs elsewhere may be among them (Turns::caught_up).
    let mut behind = true;
    while !w.stopping() {
        let after = w.state.lock().inbox_after;
        let asked = now();
        let read = relay.ch_read(&channel, after, if behind { 0 } else { bb_core::POLL_WAIT });
        let was = behind;
        behind = match &read {
            Ok(msgs) => !msgs.is_empty() && (behind || now() - asked > 2 * bb_core::POLL_WAIT as i64),
            Err(_) => true,
        };
        if behind != was {
            w.sched.lock().turns.caught_up = !behind;
            w.wake.notify_all();
        }
        match read {
            Ok(msgs) => {
                if msgs.is_empty() && unsaved && !w.stopping() {
                    save_state(w);
                    (saved_at, unsaved) = (tick_ms(), false);
                }
                // an engine that stopped meanwhile leaves the orders to the next one
                if msgs.is_empty() || w.stopping() {
                    continue;
                }
                let mut live_only = true;
                for (seq, sealed) in msgs {
                    if w.stopping() {
                        break;
                    }
                    // (one that came directly as well was done then)
                    if w.direct.ordered(&sealed) {
                        w.state.lock().inbox_after = seq;
                        continue;
                    }
                    match crypt::open(&w.pair, &aad, &sealed).and_then(|p| j::parse(&p)) {
                        Some(v) => {
                            // (nor is every key of a terminal: an order read again names the
                            // run of a shell that is gone -- but one that starts a shell is)
                            let t = j::str_of(&v, "t");
                            live_only &= t == proto::ORDER_LIVE || t == proto::ORDER_SHELL && v.get("open").and_then(Value::as_bool) != Some(true);
                            order(w, &v)
                        }
                        // (from another worker of the fleet: only that it has a job)
                        None => match taken::open(&w.data, &channel, &sealed).and_then(|p| j::parse(&p)).filter(|v| j::str_of(v, "t") == proto::ORDER_TAKEN) {
                            Some(v) => shared::told(w, j::str_of(&v, "id"), j::str_of(&v, "by")),
                            None => plat::log_warn("worker", "an order that does not open was dropped (not from the paired main machine)"),
                        },
                    }
                    // Stopped while the order was looked at: a job in it may not have been
                    // taken (take_job).  The order is not counted as read, and the next
                    // engine reads it again -- one that was taken is known by its folder.
                    if w.stopping() {
                        break;
                    }
                    w.state.lock().inbox_after = seq;
                }
                if live_only && tick_ms().saturating_sub(saved_at) < LIVE_SAVE_MS {
                    unsaved = true;
                } else {
                    save_state(w);
                    (saved_at, unsaved) = (tick_ms(), false);
                }
            }
            Err(e) => {
                // unpaired (401) or the relay is away: ask again later
                for _ in 0..(if e.status == 401 { 100 } else { 10 }) {
                    if w.stopping() {
                        return;
                    }
                    plat::sleep_ms(300);
                }
            }
        }
    }
}

pub(crate) fn order(w: &Arc<Worker>, v: &Value) {
    match j::str_of(v, "t") {
        proto::ORDER_START => {
            let Some(spec) = v.get("job").and_then(JobSpec::from_json) else { return };
            take_job(w, spec);
        }
        proto::ORDER_SHARED => {
            // (without the names it was offered to it would be taken for this worker's alone)
            let Some(spec) = v.get("job").and_then(JobSpec::from_json).filter(|x| !x.shared.is_empty()) else { return };
            take_job(w, spec);
        }
        proto::ORDER_TAKEN => shared::told(w, j::str_of(v, "id"), j::str_of(v, "by")),
        proto::ORDER_URGENT => shared::hurry(w, j::str_of(v, "id")),
        proto::ORDER_CANCEL => {
            let id = j::str_of(v, "id");
            let mut s = w.sched.lock();
            if shared::cancelled(&mut s, id) {
                return;
            }
            if let Some(i) = s.queue.iter().position(|q| q.id == id) {
                let spec = s.queue.remove(i);
                s.dirty = true;
                drop(s);
                if let Some(spec) = spec {
                    job::refuse(w, &spec, proto::ST_CANCELLED, "cancelled before it started");
                }
            } else if let Some(r) = s.running.iter().find(|r| r.spec.id == id) {
                r.cancel.store(true, Relaxed);
                drop(s);
                // (for the next worker, should this one be ended before the job is: job::recover)
                bb_core::util::put_file(&plat::fs::join(&config::job_dir(&w.dir, id), "cancel"), b"1");
            }
            w.wake.notify_all();
        }
        proto::ORDER_WS_REMOVE => {
            let (w2, project, slot) = (w.clone(), String::from(j::str_of(v, "project_id")), String::from(j::str_of(v, "slot")));
            // (held from here on: a job that comes next starts from a fresh copy)
            if !w.reserve(&project, &slot, true) {
                plat::log_warn("worker", cleanup::BUSY);
                return;
            }
            // (written down until it is done: a worker that starts again in the middle of it
            // goes on there -- see take_requests, which leaves it alone as long as this one is
            // at it)
            let asked = cleanup::request(&w.dir, &project, &slot);
            let remove = move || {
                let r = w2.remove_reserved(&project, &slot);
                if let Some(f) = asked.filter(|_| r.is_ok() || !w2.stopping()) {
                    plat::delete(&f);
                }
                match r {
                    Ok(bytes) => plat::log_info("worker", &format!("project {} removed on the main machine's request ({} freed)", project, size_text(bytes))),
                    Err(e) => plat::log_warn("worker", &e),
                }
            };
            let (project, slot) = (j::str_of(v, "project_id"), j::str_of(v, "slot"));
            if plat::thread_spawn(0, Box::new(remove)).is_none() {
                // (it is written down: the scheduler does it)
                w.release_removal(project, slot);
            }
        }
        proto::ORDER_UPDATE => {
            plat::log_info("worker", "the main machine asks for the newest version: it is fetched as soon as that cuts no job off");
            // (what went wrong the last time is no answer to this)
            w.update_error.lock().clear();
            // (never less than what is asked already: programs that were replaced stay replaced)
            w.restart.fetch_max(RESTART_UPDATE, Relaxed);
            w.wake.notify_all();
        }
        proto::ORDER_WATCH => {
            // (as long as the main machine asks, and no longer: nobody looks after that)
            let secs = j::u64_of(v, "secs").clamp(1, 120);
            w.watch_until.store(tick_ms() + secs * 1000, Relaxed);
        }
        proto::ORDER_OFFER => {
            let Some(change) = v.get("change").and_then(OfferChange::from_json) else { return };
            set_offer(w, &change);
        }
        proto::ORDER_NAME => crate::rename::order(w, v),
        proto::ORDER_SHOT => {
            let (w2, id) = (w.clone(), String::from(j::str_of(v, "id")));
            if plat::thread_spawn(0, Box::new(move || crate::shot::take(&w2, &id))).is_none() {
                plat::log_warn("worker", "no picture of the screen: no thread for it");
            }
        }
        proto::ORDER_LIVE => crate::live::order(w, v),
        proto::ORDER_SHELL => crate::shell::order(w, v),
        proto::ORDER_FILES => crate::files::order(w, v),
        proto::ORDER_BLOBS => direct::order(w, v),
        other => plat::log_warn("worker", &format!("an order of unknown kind \"{}\" was dropped (a newer main machine?)", other)),
    }
}

/// The main machine's change to what this machine lends: checked as `bb-worker config` checks
/// its options, written to worker.json, taken over at once, and told back in the status.
fn set_offer(w: &Worker, change: &OfferChange) {
    // (an order read again after a restart must not undo what was set here since)
    if !change.id.is_empty() && !w.state.lock().first_time(&change.id) {
        return;
    }
    let result = (|| -> Result<Config, String> {
        // the settings as they are on disk: changed here a moment ago (the app, bb-worker
        // config), they are what the change goes onto -- and none of those writes it until
        // this one is written (config::lock)
        let _lock = config::lock(&w.dir)?;
        let mut c = config::load(&w.dir).ok_or("worker.json cannot be read")?;
        if c.offer_locked {
            return Err(String::from("only this machine sets what it lends (its owner can allow it: in the app, or bb-worker config --main-may-set yes)"));
        }
        if config::apply_options(&mut c, &config::change_options(change), &w.dir)? {
            cleanup::forget_given_up(&mut c);
            config::save(&w.dir, &c)?;
        }
        Ok(c)
    })();
    let error = match result {
        Ok(c) => {
            plat::log_info("worker", &format!("the main machine set what is lent: {}", config::offer_line(&c)));
            // (reload_config finds the file as it is here, and has nothing to take over)
            let mut cur = w.cfg.lock();
            if cur.id == c.id && *cur != c {
                *cur = c;
            }
            String::new()
        }
        Err(e) => {
            plat::log_warn("worker", &format!("a change of the main machine's to what is lent was not taken: {}", e));
            e
        }
    };
    *w.offer_reply.lock() = (change.id.clone(), error);
    w.sched.lock().dirty = true;
    w.wake.notify_all();
}

/// check a job and queue it
fn take_job(w: &Arc<Worker>, mut spec: JobSpec) {
    let c = w.cfg.lock().clone();
    if !bb_core::util::id_ok(&spec.id) || spec.main != c.main_id {
        return; // not a job of this pairing: there is nobody to tell
    }
    {
        let mut st = w.state.lock();
        // delivered twice, or a shared one that runs elsewhere already
        if !st.first_time(&spec.id) || !spec.shared.is_empty() && st.taken.contains(&spec.id) {
            return;
        }
    }
    // a job whose folder exists was taken before (the worker stopped before it could note the
    // inbox position): it waits, runs or ended already
    let spec_path = plat::fs::join(&config::job_dir(&w.dir, &spec.id), "spec.json");
    if plat::file_exists(&spec_path) == 1 || plat::file_exists(&plat::fs::join(&config::job_dir(&w.dir, &spec.id), shared::OFFER)) == 1 {
        return;
    }
    let offered = !spec.shared.is_empty();
    // (lending by itself: as much as the machine could ever have free -- the job waits for it)
    let ram_most = if c.auto { load::offer(0, 0, plat::cpu_count(), plat::mem_total()).1 } else { c.ram };
    let bad = if spec.protocol != bb_core::PROTOCOL {
        Some(format!("the job speaks protocol {}, this worker {}: update the older program", spec.protocol, bb_core::PROTOCOL))
    } else if !bb_core::util::id_ok(&spec.project_id) || spec.slot.is_empty() || bb_core::util::slug(&spec.slot) != spec.slot {
        Some(String::from("the job names no valid project or slot"))
    } else if !spec.cwd.is_empty() && !bb_core::util::rel_ok(&spec.cwd) {
        Some(format!("\"{}\" is not a folder inside the project", spec.cwd))
    } else if spec.env.iter().any(|e| e.name.is_empty() || e.name.contains(['=', '\0']) || e.value.contains('\0')) {
        Some(String::from("an environment variable has a name or value that cannot be set"))
    } else if spec.ram > ram_most && !offered {
        Some(format!("the job asks for {} of memory, this worker lends {}", size_text(spec.ram), size_text(ram_most)))
    } else {
        None
    };
    if offered {
        shared::offered(w, spec, bad);
        return;
    }
    if let Some(why) = bad {
        job::refuse(w, &spec, proto::ST_ERROR, &why);
        return;
    }
    // On disk before it is queued: a job that waits survives a restart of the worker.  Both
    // under the scheduler's lock, which an engine is stopped under (Worker::end): the next
    // engine on this data folder looks at the disk once, when it starts, and a job written
    // after that would wait there until the worker starts yet again.
    let mut s = w.sched.lock();
    if w.stop.load(Relaxed) {
        drop(s);
        // not taken: the order stays unread (inbox), and whoever reads it next takes the job
        w.state.lock().seen.retain(|id| *id != spec.id);
        return;
    }
    spec.arrived = s.turns.arrive();
    if !bb_core::util::put_file(&spec_path, j::pretty(&spec.to_json()).as_bytes()) {
        drop(s);
        job::refuse(w, &spec, proto::ST_ERROR, "the worker could not write the job to its disk");
        return;
    }
    if s.has(&spec.id) {
        return;
    }
    let ahead = s.queue.len() + s.running.len();
    s.queue.push_back(spec.clone());
    s.dirty = true;
    drop(s);
    let detail = if ahead == 0 { String::new() } else { format!("{} other job(s) on this worker", ahead) };
    plat::log_info("job", &format!("{} queued: {}", spec.id, spec.command_text()));
    job::Emitter::new(w, &spec.main, &spec.id).send(&Event::State { state: String::from(proto::ST_QUEUED), detail, time: now() }, 20);
    w.wake.notify_all();
}
