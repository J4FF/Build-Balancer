// turns -- which of the waiting jobs starts next
//
//   Turns::next    the job of the queue that starts now, or none
//
// The order: urgent jobs first; then the projects take turns -- the one whose last job started
// the longest ago comes next, so a project with one job does not wait behind another one's
// hundred --; within a project, the job that came first.  The jobs of one slot never pass each
// other (only an urgent one that brings its own files goes before the ones that do not hurry).
//
// A job that does not fit right now is passed by jobs that do, but not for ever: once others
// have gone past it for PASS_MS, room is kept free for it -- nothing behind it starts until it
// has started.  For an urgent job that is so from the beginning.  What it waits for has to be
// room, though: a job whose workspace is in use keeps nothing free, and neither does one that
// would not fit into this worker at all.
//
// A shared job waits at several workers.  Each leaves it to the others for a moment after it
// has room for it (JobSpec::head): the stronger one, and above all the one that holds the
// project's files already, get it if they have room, too.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;

use bb_core::proto::{self, JobSpec};
use bb_core::util::now;

/// how long jobs may start past one that waits for room
pub const PASS_MS: u64 = 120_000;
/// the longest a shared job is left to the other workers, whatever the order says
const HEAD_MAX: u64 = 10_000;

/// whether a job could start now
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fit {
    Now,
    /// it lacks processors, memory, or its turn among the jobs at once: running jobs have it
    Room,
    /// its workspace is in use
    Busy,
    /// not with all this worker lends right now
    Never,
}

/// what is known of a job that waits
#[derive(Default)]
pub struct Wait {
    /// since when there is room for it (tick_ms; 0: there is none), and when there was for the
    /// first time
    pub since: u64,
    pub first: u64,
    /// when a job first started past it because it lacked room (0: none did)
    pub passed: u64,
    /// it is left alone until then (the relay did not say who has it)
    pub again: u64,
    /// a shared job that is this worker's: it was taken already
    pub mine: bool,
    /// It is not to run: the state and the error it ends with -- if it is this worker's
    /// (shared.rs asks).
    pub end: Option<(String, String)>,
}

#[derive(Default)]
pub struct Turns {
    pub waits: BTreeMap<String, Wait>,
    /// the number of each project's last start; a start that did not happen gets the old one back
    last: BTreeMap<String, u64>,
    undo: BTreeMap<String, (u64, u64)>,
    count: u64,
    arrived: u64,
    /// when a job may be ready that is not now (tick_ms)
    due: u64,
    /// The inbox was read to its end: whatever the main machine said about a shared job -- that
    /// it is cancelled, say -- has been heard.  Before, none is started.
    pub caught_up: bool,
}

impl Turns {
    /// the number of a job that arrives now (jobs of the same second keep their order, also
    /// over a restart: it is written down with the job)
    pub fn arrive(&mut self) -> u64 {
        self.arrived = (now().max(0) as u64 * 1000).max(self.arrived + 1);
        self.arrived
    }

    /// jobs that were here before this engine started count as arrived
    pub fn recovered(&mut self, queue: &VecDeque<JobSpec>) {
        self.arrived = queue.iter().map(arrived).max().unwrap_or(0);
    }

    /// how long the scheduler may sleep (ms)
    pub fn sleep_ms(&self, now: u64) -> u32 {
        self.due.saturating_sub(now).clamp(20, 500) as u32
    }

    /// The job that starts now -> its place in the queue.  `fit` says whether there is room,
    /// `here` whether this worker holds the job's workspace.
    pub fn next(&mut self, queue: &VecDeque<JobSpec>, now: u64, fit: &dyn Fn(&JobSpec) -> Fit, here: &mut dyn FnMut(&JobSpec) -> bool) -> Option<usize> {
        self.due = u64::MAX;
        // (one that was cancelled while it waited left its entry behind)
        if self.waits.len() > queue.len() {
            self.waits.retain(|id, _| queue.iter().any(|q| q.id == *id));
        }
        // a slot whose jobs stay behind one that waits, the jobs that lack room, and whether
        // room is being kept for one of them
        let mut held: Vec<(&str, &str)> = Vec::new();
        let mut short: Vec<usize> = Vec::new();
        let mut kept = false;
        for i in self.order(queue) {
            let q = &queue[i];
            // (one that brings no files and holds no processors runs beside the slot's others)
            let beside = q.light && q.tree.is_empty();
            let slot = (q.project_id.as_str(), q.slot.as_str());
            if !self.waits.contains_key(&q.id) {
                self.waits.insert(q.id.clone(), Wait::default());
            }
            let Some(w) = self.waits.get_mut(&q.id) else { continue };
            if w.end.is_some() {
                continue;
            }
            if !beside && held.contains(&slot) {
                w.since = 0;
                continue;
            }
            let open = !q.shared.is_empty() && !w.mine;
            if now < w.again || open && !self.caught_up {
                self.due = self.due.min(w.again.max(now + 500));
                w.since = 0;
                held.push(slot);
                continue;
            }
            let ready = match fit(q) {
                Fit::Now => {
                    let left = if open { head_left(q, w, now, here) } else { 0 };
                    if left > 0 {
                        self.due = self.due.min(now + left);
                    }
                    left == 0
                }
                Fit::Room => {
                    w.since = 0;
                    false
                }
                f => {
                    w.since = 0;
                    if f == Fit::Busy && !beside {
                        held.push(slot);
                    }
                    continue;
                }
            };
            if ready && (!kept || q.light) {
                for k in short {
                    if let Some(w) = self.waits.get_mut(&queue[k].id)
                        && w.passed == 0
                    {
                        w.passed = now;
                    }
                }
                return Some(i);
            }
            if !beside {
                held.push(slot);
            }
            if !q.light {
                kept |= q.urgent || w.passed > 0 && now - w.passed >= PASS_MS;
                short.push(i);
            }
        }
        None
    }

    /// the queue's places in the order the jobs are looked at
    fn order(&self, queue: &VecDeque<JobSpec>) -> Vec<usize> {
        // An urgent job that runs in the workspace as the ones before it leave it needs them
        // first: they hurry with it.
        let lifts: Vec<usize> = queue.iter().enumerate().filter(|(_, q)| q.urgent && !q.light && q.tree.is_empty() && q.project_id != proto::ADHOC).map(|(i, _)| i).collect();
        let urgent = |i: usize| queue[i].urgent || lifts.iter().any(|&l| l > i && queue[l].project_id == queue[i].project_id && queue[l].slot == queue[i].slot);
        let mut order: Vec<(bool, u64, usize)> = (0..queue.len()).map(|i| (!urgent(i), self.last.get(&queue[i].project_id).copied().unwrap_or(0), i)).collect();
        order.sort_unstable();
        order.into_iter().map(|o| o.2).collect()
    }

    /// a job leaves the queue to start: it was its project's turn
    pub fn start(&mut self, q: &JobSpec) {
        self.waits.remove(&q.id);
        // (a light one runs beside the others: nobody waited for it)
        if q.light {
            return;
        }
        self.count += 1;
        let old = self.last.insert(q.project_id.clone(), self.count).unwrap_or(0);
        if !q.shared.is_empty() {
            self.undo.insert(q.id.clone(), (old, self.count));
        }
    }

    /// a shared job that was about to start: it runs here (`runs`), or it did not start after all
    pub fn settled(&mut self, q: &JobSpec, runs: bool) {
        if let Some((old, set)) = self.undo.remove(&q.id)
            && !runs
            && self.last.get(&q.project_id) == Some(&set)
        {
            self.last.insert(q.project_id.clone(), old);
        }
    }
}

/// how long a shared job is still left to the other workers (ms)
fn head_left(q: &JobSpec, w: &mut Wait, now: u64, here: &mut dyn FnMut(&JobSpec) -> bool) -> u64 {
    if w.first == 0 {
        w.first = now;
    }
    if w.since == 0 {
        w.since = now;
    }
    // Being the weaker one is counted from the first time there was room: with many short jobs
    // it would otherwise stand still before each of them.  Not holding the files is counted
    // every time: after one job it holds them.
    let weak = (w.first + q.head.min(HEAD_MAX)).saturating_sub(now);
    let cold = (w.since + q.head_cold.min(HEAD_MAX)).saturating_sub(now);
    if cold > weak && !here(q) { cold } else { weak }
}

/// when a job came, for its place in the queue (one an older version wrote down: its second)
pub fn arrived(q: &JobSpec) -> u64 {
    if q.arrived > 0 { q.arrived } else { q.created.max(0) as u64 * 1000 }
}
