// load -- what the programs of a machine take right now, as a task manager shows it
//
//   LoadMeter::new()    once
//   meter.look()        every process with the share of the processors it took since the last
//                       look and its memory; how busy the whole machine was
//
// A share of the processors is a rate: it takes two looks, and the first one tells none.  The
// graphics processors are read apart (sys::GpuMeter): asking them can take seconds (nvidia-smi
// is a program to run), and nothing here waits for that.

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
    /// when it started (sys::Task::start): with `pid`, this process and no other
    pub start: u64,
    /// resident memory in bytes, and what of it is the process's alone (sys::Task::private)
    pub rss: u64,
    pub private: u64,
    /// what it took of all processors together, in tenths of a percent
    pub cpu: u32,
}

/// a machine between two looks
#[derive(Clone, Debug, Default)]
pub struct Load {
    /// how busy all processors together were, in tenths of a percent
    pub busy: u32,
    pub tasks: Vec<TaskLoad>,
}

#[derive(Default)]
pub struct LoadMeter {
    /// each process at the last look: when it started, and its processor time then
    last: BTreeMap<u32, (u64, u64)>,
    /// the machine's (busy, total) processor time then
    times: (u64, u64),
    /// the latest start of any process seen then: what started later is new since
    newest: u64,
}

impl LoadMeter {
    pub fn new() -> LoadMeter {
        LoadMeter::default()
    }

    pub fn look(&mut self) -> Load {
        let now = sys::cpu_times();
        let list = sys::tasks();
        let span = now.1.saturating_sub(self.times.1);
        let first = self.times.1 == 0 || span == 0;
        // a share of the time all processors had together since the last look
        let share = |time: u64| if first { 0 } else { (time.min(span) as u128 * 1000 / span as u128) as u32 };
        let mut seen = BTreeMap::new();
        let mut newest = self.newest;
        let mut tasks = Vec::with_capacity(list.len());
        for t in list {
            let took = match self.last.get(&t.pid) {
                // the same process as at the last look: what it took since
                Some((start, before)) if *start == t.start && t.cpu >= *before => t.cpu - before,
                // Not seen at the last look, or another process under an id that is used
                // again.  One that started after everything known then is new, and took all
                // its time since ...
                _ if t.start > self.newest => t.cpu,
                // ... one that is older was there and not listed (the system's list is no
                // snapshot): its time so far says nothing about the last seconds.  Told from
                // the next look on.
                _ => 0,
            };
            seen.insert(t.pid, (t.start, t.cpu));
            newest = newest.max(t.start);
            tasks.push(TaskLoad { pid: t.pid, parent: t.parent, name: t.name, start: t.start, rss: t.rss, private: t.private, cpu: share(took) });
        }
        let busy = share(now.0.saturating_sub(self.times.0));
        self.last = seen;
        self.times = now;
        self.newest = newest;
        Load { busy, tasks }
    }
}
