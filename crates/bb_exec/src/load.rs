// load -- what the programs of a machine take right now, as a task manager shows it
//
//   LoadMeter::new()    once
//   meter.look()        every process with the share of the processors it took since the last
//                       look, its memory, and (Windows) its share of a graphics processor; how
//                       busy the whole machine was; the graphics processors
//
// A share of the processors is a rate: it takes two looks, and the first one tells none.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use crate::sys;

/// a process between two looks
#[derive(Clone, Debug, Default)]
pub struct TaskLoad {
    pub pid: u32,
    pub parent: u32,
    pub name: String,
    /// resident memory in bytes
    pub rss: u64,
    /// what it took of all processors together, in tenths of a percent
    pub cpu: u32,
    /// what it took of a graphics processor, in percent (Windows; elsewhere 0)
    pub gpu: u32,
}

/// a machine between two looks
#[derive(Clone, Debug, Default)]
pub struct Load {
    /// how busy all processors together were, in tenths of a percent
    pub busy: u32,
    pub tasks: Vec<TaskLoad>,
    pub gpus: Vec<sys::Gpu>,
}

#[derive(Default)]
pub struct LoadMeter {
    /// each process's processor time at the last look
    last: BTreeMap<u32, u64>,
    /// the machine's (busy, total) processor time then
    times: (u64, u64),
    gpu: sys::GpuMeter,
}

impl LoadMeter {
    pub fn new() -> LoadMeter {
        LoadMeter::default()
    }

    pub fn look(&mut self) -> Load {
        let now = sys::cpu_times();
        let list = sys::tasks();
        let (gpus, gpu_of) = self.gpu.read();
        let span = now.1.saturating_sub(self.times.1);
        let first = self.times.1 == 0 || span == 0;
        // a share of the time all processors had together since the last look
        let share = |time: u64| if first { 0 } else { (time.min(span) as u128 * 1000 / span as u128) as u32 };
        let mut seen = BTreeMap::new();
        let mut tasks = Vec::with_capacity(list.len());
        for t in list {
            // (one that is new, or whose id another process had before, took all its time since)
            let took = match self.last.get(&t.pid) {
                Some(before) if t.cpu >= *before => t.cpu - before,
                _ => t.cpu,
            };
            seen.insert(t.pid, t.cpu);
            let gpu = gpu_of.iter().find(|g| g.0 == t.pid).map_or(0, |g| g.1);
            tasks.push(TaskLoad { pid: t.pid, parent: t.parent, name: t.name, rss: t.rss, cpu: share(took), gpu });
        }
        let busy = share(now.0.saturating_sub(self.times.0));
        self.last = seen;
        self.times = now;
        Load { busy, tasks, gpus }
    }
}
