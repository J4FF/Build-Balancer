// load -- the machine as a task manager shows it, and what it can lend by itself
//
//   Snapshot::of(load, job pids)   a look at the machine (bb_exec::LoadMeter): the programs
//                                  that take the most, every process of one name together,
//                                  with those of this worker's jobs told apart; what the
//                                  jobs and what everything else take
//   Auto                           the last looks' peaks of what everything else took
//   auto.offer(snapshot, ..)       what the machine can lend by itself right now
//
// Lending by itself (Config::auto) means: take what other programs leave, and give it back
// before they miss it.  What the others take is measured every two seconds.  A rise counts
// at once, a fall only when it lasted (the peak of the last half minute), and a margin stays
// free on top -- so whoever sits at the machine starts a program into room that is there.
// Jobs run at low priority, so the system serves that program first on the processors the
// jobs hold already; and a job is ended only when the machine itself runs out of memory.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;

use bb_core::proto::{GpuLoad, TaskBrief};
use bb_exec::Load;

/// how many programs a status names
const TOP: usize = 14;
/// how many looks a peak is taken over (two seconds apart: half a minute)
const LOOKS: usize = 15;

/// a look at the machine, as the status tells it
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// when (0: not looked yet)
    pub time: i64,
    /// how busy all processors together were, and what the jobs here took of them (tenths of a percent)
    pub busy: u32,
    pub jobs_cpu: u32,
    /// the memory of the jobs' processes
    pub jobs_ram: u64,
    pub tasks: Vec<TaskBrief>,
    pub procs: u32,
    pub gpus: Vec<GpuLoad>,
}

impl Snapshot {
    /// `jobs`: the processes of this worker's jobs, as their threads last found them.
    /// `worker`: the worker's own process (0: none) -- what it takes, it takes for its jobs
    /// (their files, their output), so it counts as theirs, though it is listed as itself.
    pub fn of(load: &Load, jobs: &[u32], worker: u32, time: i64) -> Snapshot {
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
        let (mut jobs_cpu, mut jobs_ram) = (0u32, 0u64);
        for t in &load.tasks {
            let job = own.contains(&t.pid);
            if job || (worker != 0 && t.pid == worker) {
                jobs_cpu += t.cpu;
            }
            if job {
                jobs_ram += t.rss;
            }
            let name = if t.name.is_empty() { "?" } else { t.name.as_str() };
            match tasks.iter_mut().find(|b| b.job == job && b.name == name) {
                Some(b) => {
                    b.count += 1;
                    b.cpu += t.cpu;
                    b.ram += t.rss;
                    b.gpu = (b.gpu + t.gpu).min(100);
                }
                None => tasks.push(TaskBrief { name: String::from(name), count: 1, cpu: t.cpu, ram: t.rss, gpu: t.gpu, job }),
            }
        }
        // the ones that take the most: of the processors, of the memory, of a graphics
        // processor -- and a job's always
        let rank = |key: &dyn Fn(&TaskBrief) -> u64, n: usize| -> Vec<String> {
            let mut by: Vec<&TaskBrief> = tasks.iter().filter(|b| key(b) > 0).collect();
            by.sort_by_key(|b| core::cmp::Reverse(key(b)));
            by.iter().take(n).map(|b| alloc::format!("{}\0{}", b.job, b.name)).collect()
        };
        let mut keep = rank(&|b| b.cpu as u64, 8);
        keep.extend(rank(&|b| b.ram, 6));
        keep.extend(rank(&|b| b.gpu as u64, 3));
        tasks.retain(|b| b.job || keep.contains(&alloc::format!("{}\0{}", b.job, b.name)));
        tasks.sort_by_key(|b| core::cmp::Reverse((b.cpu, b.ram)));
        tasks.truncate(TOP);
        Snapshot {
            time,
            busy: load.busy,
            jobs_cpu: jobs_cpu.min(1000),
            jobs_ram,
            tasks,
            procs: load.tasks.len() as u32,
            gpus: load.gpus.iter().map(|g| GpuLoad { name: g.name.clone(), busy: g.busy, mem_used: g.mem_used, mem_total: g.mem_total }).collect(),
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
        let others_ram = ram_total.saturating_sub(ram_free).saturating_sub(s.jobs_ram);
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
