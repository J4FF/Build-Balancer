// load -- the machine as a task manager shows it, and what it can lend by itself
//
//   Owned                          which processes are this worker's jobs': the ids the job
//                                  threads found, each held to the process it was first seen as
//   Snapshot::of(load, gpus, ..)   a look at the machine (bb_exec::LoadMeter, sys::GpuMeter):
//                                  the programs that take the most, every process of one name
//                                  together, with those of the jobs told apart; what the jobs
//                                  and what everything else take
//   Auto                           the last looks' peaks of what everything else took
//   auto.offer(snapshot, ..)       what the machine can lend by itself right now
//   may_start(..)                  whether a job may start on a machine that lends by itself
//
// Lending by itself (Config::auto) means: take what other programs leave, and give it back
// before they miss it.  What the others take is measured every two seconds.  A rise counts
// at once, a fall only when it lasted (the peak of the last half minute), and a margin stays
// free on top -- so whoever sits at the machine starts a program into room that is there.
// Jobs run at low priority, so the system serves that program first on the processors the
// jobs hold already.  A job starts only into memory that is free at that moment, and one that
// runs is ended only when the machine itself runs out of memory.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;

use bb_core::proto::{GpuLoad, TaskBrief};
use bb_exec::sys::Gpu;
use bb_exec::Load;

/// how many programs a status names
const TOP: usize = 14;
/// how many looks a peak is taken over (two seconds apart: half a minute)
const LOOKS: usize = 15;
/// what a job that asks for no memory is taken to need at least, to start
const LEAST: u64 = 256 << 20;

/// The processes of this worker's jobs.  The job threads tell their ids about every two
/// seconds; an id that the system gave to another process in between must not make that
/// process a job's -- it would be taken out of what "everything else" needs.  So an id counts
/// only as the process it was first seen as here (its start time).
#[derive(Default)]
pub struct Owned {
    /// a job's process id -> when that process started
    known: BTreeMap<u32, u64>,
}

impl Owned {
    /// the ids of `jobs` that are still the processes they were
    pub fn of(&mut self, jobs: &[u32], load: &Load) -> Vec<u32> {
        self.known.retain(|pid, _| jobs.contains(pid));
        let mut own = Vec::new();
        for t in load.tasks.iter().filter(|t| jobs.contains(&t.pid)) {
            if *self.known.entry(t.pid).or_insert(t.start) == t.start {
                own.push(t.pid);
            }
        }
        own
    }
}

/// a look at the machine, as the status tells it
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// when (0: not looked yet)
    pub time: i64,
    /// how busy all processors together were, and what the jobs here took of them (tenths of a percent)
    pub busy: u32,
    pub jobs_cpu: u32,
    /// the memory of the jobs' processes: resident, as a task manager shows it for each ...
    pub jobs_ram: u64,
    /// ... and what of it is theirs alone.  Processes of a job share pages (eight compilers
    /// load one library): the resident sizes added up count those eight times, and taken off
    /// what is used they would leave too little for everything else.
    pub jobs_private: u64,
    pub tasks: Vec<TaskBrief>,
    pub procs: u32,
    pub gpus: Vec<GpuLoad>,
}

impl Snapshot {
    /// `jobs`: the processes of this worker's jobs (Owned::of).  `worker`: the worker's own
    /// process (0: none) -- what it takes of the processors, it takes for its jobs (their
    /// files, their output), so that counts as theirs, though it is listed as itself.
    /// `gpus`, `gpu_of`: the graphics processors, and what each process takes of them
    /// (process id, percent), as last read.
    pub fn of(load: &Load, gpus: &[Gpu], gpu_of: &[(u32, u32)], jobs: &[u32], worker: u32, time: i64) -> Snapshot {
        // what a job started since then belongs to it as well
        let mut own: Vec<u32> = jobs.to_vec();
        loop {
            let before = own.len();
            for t in &load.tasks {
                if own.contains(&t.parent) && !own.contains(&t.pid) {
                    own.push(t.pid);
                }
            }
            if own.len() == before {
                break;
            }
        }
        // every process of one name together; a job's apart from other programs of that name
        let mut tasks: Vec<TaskBrief> = Vec::new();
        let (mut jobs_cpu, mut jobs_ram, mut jobs_private) = (0u32, 0u64, 0u64);
        for t in &load.tasks {
            let job = own.contains(&t.pid);
            if job || (worker != 0 && t.pid == worker) {
                jobs_cpu += t.cpu;
            }
            if job {
                jobs_ram += t.rss;
                jobs_private += t.private;
            }
            let gpu = gpu_of.iter().find(|g| g.0 == t.pid).map_or(0, |g| g.1);
            let name = if t.name.is_empty() { "?" } else { t.name.as_str() };
            match tasks.iter_mut().find(|b| b.job == job && b.name == name) {
                Some(b) => {
                    b.count += 1;
                    b.cpu += t.cpu;
                    b.ram += t.rss;
                    b.gpu = (b.gpu + gpu).min(100);
                }
                None => tasks.push(TaskBrief { name: String::from(name), count: 1, cpu: t.cpu, ram: t.rss, gpu, job }),
            }
        }
        // The ones that take the most: of the processors, of the memory, of a graphics
        // processor.  A job's programs come first -- one that only waits is still what
        // whoever looks is looking for --, the busiest of them when they alone are too many;
        // the rest of the list is the others'.
        let most = |a: &TaskBrief, b: &TaskBrief| (b.cpu, b.ram).cmp(&(a.cpu, a.ram));
        let (mut ours, others): (Vec<TaskBrief>, Vec<TaskBrief>) = tasks.into_iter().partition(|b| b.job);
        ours.sort_by(most);
        ours.truncate(TOP);
        let rank = |key: &dyn Fn(&TaskBrief) -> u64, n: usize| -> Vec<String> {
            let mut by: Vec<&TaskBrief> = others.iter().filter(|b| key(b) > 0).collect();
            by.sort_by_key(|b| core::cmp::Reverse(key(b)));
            by.iter().take(n).map(|b| b.name.clone()).collect()
        };
        let mut keep = rank(&|b| b.cpu as u64, 8);
        keep.extend(rank(&|b| b.ram, 6));
        keep.extend(rank(&|b| b.gpu as u64, 3));
        let mut rest: Vec<TaskBrief> = others.iter().filter(|b| keep.contains(&b.name)).cloned().collect();
        rest.sort_by(most);
        rest.truncate(TOP - ours.len());
        let mut tasks = ours;
        tasks.extend(rest);
        tasks.sort_by(most);
        Snapshot {
            time,
            busy: load.busy,
            jobs_cpu: jobs_cpu.min(1000),
            jobs_ram,
            jobs_private,
            tasks,
            procs: load.tasks.len() as u32,
            gpus: gpus.iter().map(|g| GpuLoad { name: g.name.clone(), busy: g.busy, mem_used: g.mem_used, mem_total: g.mem_total }).collect(),
        }
    }
}

/// what everything but this worker's jobs took at the last looks
#[derive(Default)]
pub struct Auto {
    /// of the processors, in thousandths of one
    cpu: VecDeque<u32>,
    /// of the memory, in bytes
    ram: VecDeque<u64>,
}

impl Auto {
    /// forget the looks (lending by itself was switched off)
    pub fn clear(&mut self) {
        self.cpu.clear();
        self.ram.clear();
    }

    /// Take a look in and say what the machine can lend by itself now: (processors, memory).
    /// `ram_free`: what programs can still get (bb_exec::sys::mem_available).
    pub fn offer(&mut self, s: &Snapshot, cpus: u32, ram_total: u64, ram_free: u64) -> (u32, u64) {
        let others_cpu = s.busy.saturating_sub(s.jobs_cpu) * cpus;
        // (what is the jobs' alone: pages they share are in "used" once, not once per process)
        let others_ram = ram_total.saturating_sub(ram_free).saturating_sub(s.jobs_private);
        self.cpu.push_back(others_cpu);
        self.ram.push_back(others_ram);
        while self.cpu.len() > LOOKS {
            self.cpu.pop_front();
            self.ram.pop_front();
        }
        offer(self.cpu.iter().copied().max().unwrap_or(0), self.ram.iter().copied().max().unwrap_or(0), cpus, ram_total)
    }
}

/// What a machine can lend when everything else on it takes `others_cpu` (thousandths of a
/// processor) and `others_ram` at its peak: the rest, less a margin that stays free for
/// whoever sits at it -- the better part of a processor, and an eighth of the memory (1 GiB
/// at least, 4 GiB at most).  Never less than one processor and 256 MiB: a job that waits
/// forever helps nobody, and at low priority one processor is not missed.
pub fn offer(others_cpu: u32, others_ram: u64, cpus: u32, ram_total: u64) -> (u32, u64) {
    let margin_cpu = if cpus >= 4 { 750 } else { 250 };
    let taken = (others_cpu + margin_cpu).div_ceil(1000);
    let cpu = cpus.saturating_sub(taken).max(1);
    let margin_ram = (ram_total / 8).clamp(1 << 30, 4 << 30);
    let step = 256u64 << 20;
    let ram = (ram_total.saturating_sub(others_ram).saturating_sub(margin_ram) / step * step).max(step);
    (cpu, ram.min(ram_total.max(step)))
}

/// The memory the machine must keep free while it lends by itself: below it a job has to go
/// (a twentieth, 512 MiB at least).
pub fn floor(ram_total: u64) -> u64 {
    (ram_total / 20).max(512 << 20)
}

/// Whether a job that asks for `ask` of memory may start on a machine that lends by itself:
/// only into memory that is free right now, above the floor -- what is lent says what the
/// jobs may hold together, not that it is there at this moment (a job that holds more than
/// it asked for has taken it already).  `free`: what programs can still get, None when the
/// system does not say (then what is lent has to do).
pub fn may_start(ask: u64, free: Option<u64>, ram_total: u64) -> bool {
    match free {
        Some(free) => free >= floor(ram_total) + ask.max(LEAST),
        None => true,
    }
}
