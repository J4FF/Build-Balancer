// job -- one job from start to end, on its own thread
//
//   syncing      fetch the project's tree and make the workspace hold it (only what changed)
//   setup        the project's [setup], once before its first job here (setup.rs)
//   running      start the command in a host process of its own (host.rs), on the job's
//                processors and held to its folders; its output goes to the main machine as it
//                comes and into jobs/<id>/out.log; cancel, time limit, memory and disk limits
//                end it with everything it started
//   collecting   upload the files the output patterns name
//   done         one last event with the exit code, the time, the peak memory, the outputs
//
// The host outlives the worker.  A worker that starts again for an update hands its running
// jobs over (Flow::HandedOver) instead of waiting for them; the next one takes them over
// (adopt) and goes on where the other left off -- the output, the limits, the end.  So does
// a worker that was started again after a crash.
//
// Events are sealed for the main machine and appended to the job's channel at the relay.
// The main machine need not be there: it reads them whenever it asks.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::Ordering::Relaxed;
use core::sync::atomic::{AtomicBool, AtomicU64};

use agent_core::record;
use bb_core::client::Relay;
use bb_core::crypt;
use bb_core::j::{self, Json};
use bb_core::proto::{self, Done, EnvVar, Event, JobSpec, TreeRef, Workspace};
use bb_core::util::{below, now, size_text, tick_ms};
use bb_sync::{Apply, Known};

use crate::config::{self, Place};
use crate::engine::{Running, Worker};
use crate::host::{self, HostSpec};
use crate::setup;

/// output relayed per job; beyond it only the file on the worker grows
const LOG_RELAY_MAX: u64 = 32 << 20;
/// output kept per job in out.log
const LOG_FILE_MAX: u64 = 512 << 20;
/// the most files a job sends back
const OUTPUT_FILES_MAX: usize = 20_000;

/// sends a job's events
pub struct Emitter {
    relay: Relay,
    key: [u8; 32],
    aad: Vec<u8>,
    channel: String,
    stop: Arc<core::sync::atomic::AtomicBool>,
}

impl Emitter {
    pub fn new(w: &Worker, main: &str, job: &str) -> Emitter {
        let channel = proto::job_channel(main, job);
        let id = w.cfg.lock().id.clone();
        Emitter { relay: w.relay.fork(), key: w.pair, aad: crypt::aad(&id, &channel), channel, stop: w.stop.clone() }
    }

    /// Send an event, trying again for up to `patience` seconds while the relay cannot be
    /// reached -> whether it arrived.
    pub fn send(&self, e: &Event, patience: u64) -> bool {
        let sealed = crypt::seal(&self.key, &self.aad, j::text(&e.to_json()).as_bytes());
        let start = tick_ms();
        let end = start + patience * 1000;
        loop {
            match self.relay.ch_append(&self.channel, &sealed) {
                Ok(_) => return true,
                // not reachable right now: wait; anything else (removed from the relay, channel full) will not get better
                Err(e) if e.status == 0 || e.status >= 500 && e.status != 507 => {
                    // a worker that is stopping tries a little longer for what must arrive, then lets go
                    let stopping = self.stop.load(Relaxed) || plat::service::stop_requested();
                    if tick_ms() >= end.min(if stopping { start + 5000 } else { u64::MAX }) {
                        return false;
                    }
                    plat::sleep_ms(1500);
                }
                Err(_) => return false,
            }
        }
    }
}

/// the end of a byte string that is the start of a UTF-8 character still to be completed
fn incomplete_tail(b: &[u8]) -> usize {
    for back in 1..=b.len().min(3) {
        let c = b[b.len() - back];
        if c & 0xC0 == 0x80 {
            continue; // a continuation byte: look further back for its lead
        }
        let want = if c >= 0xF0 { 4 } else if c >= 0xE0 { 3 } else if c >= 0xC0 { 2 } else { 1 };
        return if want > back { back } else { 0 };
    }
    0
}

/// A job's output on its way: to the file at once, to the main machine through a thread of
/// its own -- a relay that is slow or away must never hold the loop that watches the job (its
/// pipes would fill, its limits would go unchecked).
pub struct LogBuf {
    file: Option<plat::File>,
    file_len: u64,
    /// (is stderr, bytes) in the order they came
    segs: Vec<(bool, Vec<u8>)>,
    pending: usize,
    /// the unfinished character at the end of each stream
    carry: [Vec<u8>; 2],
    relayed: u64,
    cut: bool,
    last: u64,
    tx: Option<plat::sync::Sender<(bool, String)>>,
    sender: Option<plat::Thread>,
    /// bytes that could not be sent (the queue was full, or the relay away for too long)
    lost: Arc<AtomicU64>,
    /// the job is over: nothing waits long for the relay any more
    closing: Arc<AtomicBool>,
}

/// the pieces of output that wait for the relay; beyond them output is only in the file
const LOG_QUEUE: usize = 256;

/// the thread that sends a job's output, piece by piece in the order it came
fn log_sender(em: Emitter, rx: plat::sync::Receiver<(bool, String)>, lost: Arc<AtomicU64>, closing: Arc<AtomicBool>) {
    let mut told = 0u64;
    let mut gave_up = false;
    while let Some((err, data)) = rx.recv() {
        let ending = closing.load(Relaxed);
        // at the end of a job one failure is enough: the rest stays in the file
        if gave_up || !em.send(&Event::Log { err, data: data.clone() }, if ending { 3 } else { 20 }) {
            lost.fetch_add(data.len() as u64, Relaxed);
            gave_up = ending;
            continue;
        }
        let l = lost.load(Relaxed);
        if l > told {
            let note = format!("[build balancer] {} of output could not be sent while the relay was unreachable; all of it is in the worker's job folder\n", size_text(l - told));
            told = l;
            em.send(&Event::Log { err: true, data: note }, 3);
        }
    }
    let l = lost.load(Relaxed);
    if l > told {
        em.send(&Event::Log { err: true, data: format!("[build balancer] {} of output could not be sent; all of it is in the worker's job folder\n", size_text(l - told)) }, 3);
    }
}

impl LogBuf {
    pub fn new(job_dir: &str, em: Emitter) -> LogBuf {
        LogBuf::resume(job_dir, em, 0, 0)
    }

    /// for a process whose output nobody is to see
    pub fn mute() -> LogBuf {
        LogBuf { file: None, file_len: 0, segs: Vec::new(), pending: 0, carry: [Vec::new(), Vec::new()], relayed: 0, cut: true, last: 0, tx: None, sender: None, lost: Arc::new(AtomicU64::new(0)), closing: Arc::new(AtomicBool::new(false)) }
    }

    /// what out.log holds by now, and how much of it was sent (what `resume` takes)
    pub fn lens(&self) -> (u64, u64) {
        (self.file_len, self.relayed)
    }

    /// Go on with a job's output where another worker left it: out.log holds `file_len` bytes
    /// of it, `relayed` of it were sent.
    pub fn resume(job_dir: &str, em: Emitter, file_len: u64, relayed: u64) -> LogBuf {
        let (tx, rx) = plat::sync::channel::<(bool, String)>(LOG_QUEUE);
        let (lost, closing) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
        let (l2, c2) = (lost.clone(), closing.clone());
        let sender = plat::thread_spawn(0, alloc::boxed::Box::new(move || log_sender(em, rx, l2, c2)));
        LogBuf {
            file: plat::File::open(&plat::fs::join(job_dir, "out.log"), if file_len == 0 { plat::FO_WRITE } else { plat::FO_RW }),
            file_len,
            segs: Vec::new(),
            pending: 0,
            carry: [Vec::new(), Vec::new()],
            relayed,
            cut: relayed > LOG_RELAY_MAX,
            last: tick_ms(),
            // without the thread the output still reaches the file
            tx: sender.is_some().then_some(tx),
            sender,
            lost,
            closing,
        }
    }

    /// hand a piece to the sending thread without ever waiting (a full queue counts as lost)
    fn queue(&self, err: bool, text: String) {
        let len = text.len() as u64;
        if self.tx.as_ref().is_none_or(|tx| tx.try_send((err, text)).is_err()) {
            self.lost.fetch_add(len, Relaxed);
        }
    }

    /// the job is over: hand over the rest and wait for the sending thread (the result follows the output)
    pub fn finish(&mut self) {
        self.flush(true);
        self.closing.store(true, Relaxed);
        self.tx = None;
        if let Some(t) = self.sender.take() {
            t.join();
        }
    }

    pub fn push(&mut self, err: bool, data: &[u8]) {
        if let Some(f) = &self.file
            && self.file_len < LOG_FILE_MAX && f.write_at(self.file_len, data).is_some() {
                self.file_len += data.len() as u64;
            }
        if self.cut {
            return;
        }
        match self.segs.last_mut() {
            Some((e, b)) if *e == err && b.len() < 48 << 10 => b.extend_from_slice(data),
            _ => self.segs.push((err, data.to_vec())),
        }
        self.pending += data.len();
    }

    /// queue what has gathered when it is enough, old enough, or `force`
    fn flush(&mut self, force: bool) {
        if self.pending == 0 || !(force || self.pending >= 32 << 10 || tick_ms() - self.last >= 300) {
            return;
        }
        self.last = tick_ms();
        self.pending = 0;
        for (err, bytes) in core::mem::take(&mut self.segs) {
            let carry = &mut self.carry[err as usize];
            carry.extend_from_slice(&bytes);
            let keep = if force { 0 } else { incomplete_tail(carry) };
            let whole = carry.len() - keep;
            let text = String::from_utf8_lossy(&carry[..whole]).into_owned();
            carry.drain(..whole);
            if text.is_empty() {
                continue;
            }
            self.relayed += text.len() as u64;
            self.queue(err, text);
            if self.relayed > LOG_RELAY_MAX {
                self.cut = true;
                self.queue(true, format!("[build balancer] output cut here after {}; the rest is in the worker's job folder\n", size_text(LOG_RELAY_MAX)));
                self.segs.clear();
                break;
            }
        }
    }
}

record! {
    /// A job whose command runs in its host: what the worker needs to go on with it -- also
    /// another worker, after a restart.  jobs/<id>/running.json, written as it goes.
    pub struct RunInfo {
        /// the processors it holds (their number and which), the memory it asked for
        pub cpu: u32,
        pub mask: u64,
        pub ram: u64,
        /// when it started (seconds), and when it has to end at the latest (0: never)
        pub started: i64,
        pub deadline: i64,
        /// the time limit (seconds; for the words when it is reached)
        pub limit: u64,
        pub light: bool,
        pub sync_files: u64,
        pub sync_bytes: u64,
        pub peak: u64,
        /// how far stream.bin was read, out.log written, the output relayed
        pub offset: u64,
        pub out_len: u64,
        pub relayed: u64,
        /// it was told to end: the state and the reason it ends with ("": not)
        pub stop_state: String,
        pub stop_why: String,
        /// it is held to its folders (confine.rs)
        pub held: bool,
    }
}

/// What a job that was held to its folders and failed with a refused write is told at the end
/// of its output: where it may write.  (A build folder in the home folder, a fixed path in /tmp
/// are the usual ones -- the worker cannot know, so it says it when the output sounds like it.)
const HELD_NOTE: &str = "\nbb-worker: this job may write only into its own folders: the workspace ($BB_WORKSPACE), \
its temporary folder ($TMPDIR) and the tools' cache ($CARGO_HOME and the like).  A write anywhere else \
is refused -- a CARGO_TARGET_DIR in the home folder, a fixed path in /tmp: keep such folders inside the \
workspace.  (The worker's owner can allow it: bb-worker config --write-anywhere yes.)\n";

/// whether a piece of a job's output sounds like a write the system refused
fn sounds_refused(data: &[u8]) -> bool {
    let text = String::from_utf8_lossy(data);
    ["Permission denied", "Operation not permitted", "Read-only file system", "EACCES", "EPERM"].iter().any(|p| text.contains(p))
}

fn save_info(jd: &str, info: &RunInfo) {
    bb_core::util::put_file(&plat::fs::join(jd, "running.json"), j::pretty(&info.to_json()).as_bytes());
}

/// how a job's thread let go of it
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Flow {
    /// it ended (or never ran): its result is to be told
    Ended,
    /// the worker starts again for an update: the job runs on in its host, and the next
    /// worker takes it over
    HandedOver,
}

/// a job's host and the job's process, each as (pid, start)
#[derive(Clone, Copy, Debug, Default)]
pub struct Hosted {
    host: (u32, u64),
    child: (u32, u64),
}

/// a job's output as its host writes it into stream.bin, read as it grows
struct Reader {
    path: String,
    file: Option<plat::File>,
    offset: u64,
}

impl Reader {
    fn new(jd: &str, offset: u64) -> Reader {
        Reader { path: host::path(jd, "stream.bin"), file: None, offset }
    }

    /// hand the records written since the last call to `on(is_stderr, bytes)` -> whether there were any
    fn pump(&mut self, on: &mut dyn FnMut(bool, &[u8])) -> bool {
        if self.file.is_none() {
            self.file = plat::File::open(&self.path, plat::FO_READ);
        }
        let Some(f) = &self.file else { return false };
        let mut buf = alloc::vec![0u8; 256 << 10];
        let n = f.read_at(self.offset, &mut buf).unwrap_or(0);
        let mut at = 0usize;
        // (a record whose bytes are not all there yet is read again next time)
        while at + 5 <= n {
            let len = u32::from_le_bytes([buf[at + 1], buf[at + 2], buf[at + 3], buf[at + 4]]) as usize;
            if at + 5 + len > n {
                if len > buf.len() - 5 {
                    // (never written: the host's records are small -- the file is damaged)
                    at = n;
                }
                break;
            }
            on(buf[at] != 0, &buf[at + 5..at + 5 + len]);
            at += 5 + len;
        }
        self.offset += at as u64;
        at > 0
    }
}

/// the tool caches of a place: shared by its jobs, counted like a project (it is one, to the
/// worker's lists: one click removes it, and it goes when nobody used it for a while)
pub fn tool_cache(root: &str) -> String {
    let dir = config::ws_dir(root, config::TOOL_CACHE, config::TOOL_CACHE_SLOT);
    if plat::file_exists(&plat::fs::join(&dir, "meta.json")) != 1 {
        plat::mkdir(&dir);
        config::save_workspace(root, &Workspace { project_id: String::from(config::TOOL_CACHE), project: String::from(config::TOOL_CACHE_NAME), slot: String::from(config::TOOL_CACHE_SLOT), bytes: 0, used: now() });
    }
    dir
}

/// Where a job's tools put their temporary files and their caches: into the job's workspace
/// and the place's tool cache, which count against what is lent -- not into the home folder
/// or the system's temporary folder, which nothing counts (and which a job held to its
/// folders could not write to).  A job's own variables (JobSpec::env) still win.
fn tool_env(cache: &str, tmp: &str) -> Vec<(String, String)> {
    let c = |sub: &str| plat::fs::join(cache, sub);
    let mut v: Vec<(&str, String)> = alloc::vec![
        ("TMPDIR", String::from(tmp)),
        ("TMP", String::from(tmp)),
        ("TEMP", String::from(tmp)),
        ("CARGO_HOME", c("cargo")),
        ("npm_config_cache", c("npm")),
        ("npm_config_store_dir", c("pnpm")),
        ("YARN_CACHE_FOLDER", c("yarn")),
        ("PIP_CACHE_DIR", c("pip")),
        ("GOCACHE", c("go-build")),
        ("GOPATH", c("go")),
        ("GRADLE_USER_HOME", c("gradle")),
        ("NUGET_PACKAGES", c("nuget")),
        ("DOTNET_CLI_HOME", c("dotnet")),
        ("CCACHE_DIR", c("ccache")),
        ("SCCACHE_DIR", c("sccache")),
        ("DENO_DIR", c("deno")),
        ("XDG_CACHE_HOME", c("xdg")),
        ("BB_CACHE", String::from(cache)),
        ("BB_TMP", String::from(tmp)),
    ];
    // rustup's toolchains stay where they are -- a job runs them, it installs none; on a
    // machine without any they lie in the cache, where a project's setup can bring them
    if plat::env("RUSTUP_HOME").is_none() {
        let own = home_dir().map(|home| plat::fs::join(&home, ".rustup")).filter(|d| plat::file_exists(d) == 2);
        v.push(("RUSTUP_HOME", own.unwrap_or_else(|| c("rustup"))));
    }
    v.into_iter().map(|(k, v)| (String::from(k), v)).collect()
}

fn home_dir() -> Option<String> {
    plat::env(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).filter(|h| !h.is_empty())
}

/// Cargo's settings and registry tokens of the user, into the tool cache's CARGO_HOME: a job
/// builds with the same settings as a build in a terminal there.  (Copied when they are newer:
/// what the user changes reaches the next job.)
fn cargo_settings(cache: &str) {
    let from = plat::env("CARGO_HOME").filter(|h| !h.is_empty()).or_else(|| home_dir().map(|h| plat::fs::join(&h, ".cargo")));
    let Some(from) = from else { return };
    let to = plat::fs::join(cache, "cargo");
    for name in ["config.toml", "config", "credentials.toml", "credentials"] {
        let (src, dst) = (plat::fs::join(&from, name), plat::fs::join(&to, name));
        let Some(s) = plat::fs::stat(&src) else {
            // (a setting or a registry token its owner removed is no longer the jobs')
            plat::delete(&dst);
            continue;
        };
        if plat::fs::stat(&dst).is_some_and(|d| d.mtime_ns >= s.mtime_ns) {
            continue;
        }
        if let Some(data) = plat::read_file(&src) {
            plat::mkdir(&to);
            bb_core::util::put_file(&dst, &data);
        }
    }
}

/// The free space a volume keeps while jobs run, whatever is lent: a fiftieth of it, 1 GiB at
/// least and 20 GiB at most.  A job that would take it ends; none starts below it.
pub fn reserve(total: u64) -> u64 {
    (total / 50).clamp(1 << 30, 20 << 30)
}

pub fn set_state(w: &Worker, r: &Running, em: &Emitter, state: &str, detail: String) {
    *r.state.lock() = String::from(state);
    w.sched.lock().dirty = true;
    w.wake.notify_all();
    em.send(&Event::State { state: String::from(state), detail, time: now() }, 20);
}

/// Record a job's end in its folder and tell the main machine.  An end the relay did not take
/// is sent again later (resend_pending): the main machine must never wait forever.
pub fn finish(w: &Worker, spec: &JobSpec, done: &Done, patience: u64) {
    let jd = config::job_dir(&w.dir, &spec.id);
    if plat::file_exists(&plat::fs::join(&jd, "spec.json")) != 1 {
        bb_core::util::put_file(&plat::fs::join(&jd, "spec.json"), j::pretty(&spec.to_json()).as_bytes());
    }
    bb_core::util::put_file(&plat::fs::join(&jd, "done.json"), j::pretty(&done.to_json()).as_bytes());
    if Emitter::new(w, &spec.main, &spec.id).send(&Event::Done(done.clone()), patience) {
        bb_core::util::put_file(&plat::fs::join(&jd, "sent"), b"1");
    }
}

/// tell the main machine that a job will not run
pub fn refuse(w: &Worker, spec: &JobSpec, state: &str, why: &str) {
    plat::log_info("job", &format!("{} refused: {}", spec.id, why));
    finish(w, spec, &Done { state: String::from(state), exit: -1, error: String::from(why), time: now(), ..Done::default() }, 20);
}

/// the whole job; ends by giving its processors back and waking the scheduler
pub fn run(w: Arc<Worker>, r: Arc<Running>) {
    let spec = &r.spec;
    let em = Emitter::new(&w, &spec.main, &spec.id);
    let jd = config::job_dir(&w.dir, &spec.id);
    plat::mkdir(&jd);
    bb_core::util::put_file(&plat::fs::join(&jd, "spec.json"), j::pretty(&spec.to_json()).as_bytes());
    // from here on a restart finds a job that ran, not one that still waits its turn
    bb_core::util::put_file(&plat::fs::join(&jd, "started"), b"1");
    plat::log_info("job", &format!("{} starts: {} ({} processors)", spec.id, spec.command_text(), r.cpu));
    let t0 = tick_ms();
    let mut done = Done { state: String::from(proto::ST_ERROR), exit: -1, ..Done::default() };
    let place = place_of(&w, spec);
    let flow = execute(&w, &r, &em, &jd, &place, &mut done);
    conclude(&w, &r, &em, &jd, &place, done, flow, t0);
}

/// Take over a job that ran on in its host while the worker started again (recover): its
/// output from where the other worker left it, its limits, its end.
pub fn adopt(w: Arc<Worker>, r: Arc<Running>, mut info: RunInfo) {
    let spec = &r.spec;
    let em = Emitter::new(&w, &spec.main, &spec.id);
    let jd = config::job_dir(&w.dir, &spec.id);
    plat::log_info("job", &format!("{} taken over: it ran on while the worker started again", spec.id));
    let t0 = tick_ms().saturating_sub(((now() - info.started).max(0) as u64).saturating_mul(1000));
    let mut done = Done { state: String::from(proto::ST_ERROR), exit: -1, sync_files: info.sync_files, sync_bytes: info.sync_bytes, ..Done::default() };
    let place = place_of(&w, spec);
    let flow = (|| -> Result<Flow, String> {
        let h = Hosted { host: host::read_id(&jd, "host.pid").unwrap_or_default(), child: host::read_id(&jd, "child.pid").unwrap_or_default() };
        let log = LogBuf::resume(&jd, Emitter::new(&w, &spec.main, &spec.id), info.out_len, info.relayed);
        let wsd = config::ws_dir(&place.root, &spec.project_id, &spec.slot);
        r.hosted.store(true, Relaxed);
        if watch(&w, &r, &jd, &place, &wsd, &mut done, &mut info, &h, log) == Flow::HandedOver {
            return Ok(Flow::HandedOver);
        }
        outputs(&w, &r, &em, &plat::fs::join(&wsd, "tree"), &mut done);
        Ok(Flow::Ended)
    })();
    conclude(&w, &r, &em, &jd, &place, done, flow, t0);
}

/// The end of a job's thread: its result recorded and told -- unless it was handed over to
/// the next worker, which tells it --, its temporary files gone, its processors given back.
#[allow(clippy::too_many_arguments)]
fn conclude(w: &Worker, r: &Running, em: &Emitter, jd: &str, place: &Place, mut done: Done, flow: Result<Flow, String>, t0: u64) {
    let spec = &r.spec;
    let handed_over = matches!(flow, Ok(Flow::HandedOver));
    if let Err(e) = flow {
        done.state = String::from(proto::ST_ERROR);
        done.error = e;
    }
    let wsd = config::ws_dir(&place.root, &spec.project_id, &spec.slot);
    if handed_over {
        plat::log_info("job", &format!("{} handed over: it runs on, the next worker takes it over", spec.id));
    } else {
        done.duration_ms = tick_ms().saturating_sub(t0);
        done.time = now();
        plat::log_info("job", &format!("{} ends: {} (exit {}){}", spec.id, done.state, done.exit, if done.error.is_empty() { String::new() } else { format!(" -- {}", done.error) }));
        bb_core::util::put_file(&plat::fs::join(jd, "done.json"), j::pretty(&done.to_json()).as_bytes());
        r.ended.store(true, Relaxed);
        if em.send(&Event::Done(done), 300) {
            bb_core::util::put_file(&plat::fs::join(jd, "sent"), b"1");
        }
        // what is left of the run: its temporary files (in the workspace, where they counted),
        // the raw output (out.log has it)
        bb_core::util::remove_tree(&plat::fs::join(&wsd, &format!("tmp/{}", spec.id)));
        plat::delete(&plat::fs::join(&wsd, "tmp"));
        plat::delete(&host::path(jd, "stream.bin"));
        // the sizes of the workspace and the tool cache, for the quota and the status (the
        // workspace stays held meanwhile)
        if plat::file_exists(&wsd) == 2 {
            config::save_workspace(&place.root, &Workspace { project_id: spec.project_id.clone(), project: spec.project.clone(), slot: spec.slot.clone(), bytes: bb_core::util::tree_size(&wsd, u64::MAX), used: now() });
        }
        let cache = config::ws_dir(&place.root, config::TOOL_CACHE, config::TOOL_CACHE_SLOT);
        if plat::file_exists(&cache) == 2 {
            config::save_workspace(&place.root, &Workspace { project_id: String::from(config::TOOL_CACHE), project: String::from(config::TOOL_CACHE_NAME), slot: String::from(config::TOOL_CACHE_SLOT), bytes: bb_core::util::tree_size(&cache, u64::MAX), used: now() });
        }
    }
    {
        let mut s = w.sched.lock();
        s.running.retain(|x| x.spec.id != spec.id);
        // (a light job held none: its mask is all of them)
        if !spec.light {
            s.cores.give_back(r.mask);
        }
        s.dirty = true;
    }
    w.wake.notify_all();
}

/// free bytes of the volume a folder lies on -- or will lie on: asked at the nearest folder
/// above it that is there
fn volume_free(path: &str) -> u64 {
    let mut p = path;
    loop {
        if let Some(f) = plat::fs::free_space(p) {
            return f.0;
        }
        let up = plat::fs::parent(p);
        if up.is_empty() || up == p {
            return 0;
        }
        p = up;
    }
}

/// what may still be written in a place: what is left of its limit, and never its volume to the brim
fn room(place: &Place) -> u64 {
    let used: u64 = config::workspaces_in(&place.root).iter().map(|x| x.bytes).sum();
    place.limit.saturating_sub(used).min(volume_free(&place.root).saturating_sub(256 << 20))
}

/// The place a job's project is kept in: the one that holds its copy -- unless that one was
/// given up --, else the one with the most room.  A copy on a drive that is not there right
/// now is not waited for: the project is fetched again, to a place that is.
fn place_of(w: &Worker, spec: &JobSpec) -> Place {
    let c = w.cfg.lock().clone();
    let mut places = config::places(&w.dir, &c);
    let lent: Vec<Place> = places.iter().filter(|p| p.limit > 0).cloned().collect();
    if let Some(p) = lent.iter().find(|p| plat::file_exists(&config::ws_dir(&p.root, &spec.project_id, &spec.slot)) == 2) {
        return p.clone();
    }
    // (nothing lent that is there: the data folder, whose limit then says why nothing fits)
    lent.into_iter().max_by_key(room).unwrap_or_else(|| places.swap_remove(0))
}

/// what the workspaces of a place hold together, and the one of this job alone
fn disk_used(place: &Place, spec: &JobSpec) -> (u64, u64) {
    let all = config::workspaces_in(&place.root);
    let own = all.iter().find(|x| x.project_id == spec.project_id && x.slot == spec.slot).map_or(0, |x| x.bytes);
    (all.iter().map(|x| x.bytes).sum(), own)
}

/// Make room for `need` more bytes inside what a place lends: workspaces nobody uses right
/// now go, the one unused the longest first -> the bytes that may be written.
fn make_room(w: &Worker, spec: &JobSpec, place: &Place, need: u64) -> u64 {
    loop {
        let all = config::workspaces_in(&place.root);
        let used: u64 = all.iter().map(|x| x.bytes).sum();
        let left = place.limit.saturating_sub(used);
        if need <= left {
            return left;
        }
        // the one unused the longest that can be held free of jobs while it goes
        let mut rest: Vec<&Workspace> = all.iter().filter(|x| !(x.project_id == spec.project_id && x.slot == spec.slot)).collect();
        rest.sort_by_key(|x| x.used);
        let Some(v) = rest.into_iter().find(|x| w.reserve_removal(&x.project_id, &x.slot)) else { return left };
        plat::log_info("disk", &format!("workspace {} / {} ({}) removed to make room", v.project, v.slot, size_text(v.bytes)));
        let gone = bb_core::util::remove_tree(&config::ws_dir(&place.root, &v.project_id, &v.slot));
        w.release_removal(&v.project_id, &v.slot);
        if !gone {
            return left;
        }
    }
}

/// a place in words, for a message: "this worker's disk", or the drive
fn place_name(place: &Place) -> String {
    if place.path.is_empty() { String::from("this worker's disk") } else { format!("this worker's drive {}", place.path) }
}

/// why nothing starts on the volume of a place right now: it is full but for what stays free
/// (reserve).  Watched while a job runs; a short one would end before the first look.
pub fn nearly_full(place: &Place, wsd: &str) -> Option<String> {
    let (free, total) = plat::fs::free_space(wsd)?;
    (free < reserve(total)).then(|| format!("the disk of {} is nearly full: {} are left, {} stay free whatever a job does", place_name(place), size_text(free), size_text(reserve(total))))
}

fn execute(w: &Worker, r: &Running, em: &Emitter, jd: &str, place: &Place, done: &mut Done) -> Result<Flow, String> {
    let spec = &r.spec;
    let wsd = config::ws_dir(&place.root, &spec.project_id, &spec.slot);
    let tree_dir = plat::fs::join(&wsd, "tree");
    let known_path = plat::fs::join(&wsd, "known");
    let relay = w.relay.fork();

    // the project's files
    if !spec.tree.is_empty() {
        set_state(w, r, em, proto::ST_SYNCING, format!("{} files, {}", spec.tree.files, size_text(spec.tree.bytes)));
        let tree = bb_sync::fetch_tree(&relay, &w.data, &spec.tree)?;
        let mut known = Known::load(&known_path);
        let need = bb_sync::need_bytes(&tree_dir, &tree, &known);
        let mut budget = make_room(w, spec, place, need);
        // never fill the volume to the brim, whatever is lent
        budget = budget.min(volume_free(&place.root).saturating_sub(256 << 20));
        if need > budget {
            return Err(format!(
                "the project needs {} more on {}, but only {} are free of the {} it lends there (bb-worker config {})",
                size_text(need),
                place_name(place),
                size_text(budget),
                size_text(place.limit),
                if place.path.is_empty() { "--disk" } else { "--store" }
            ));
        }
        let st = bb_sync::apply(&relay, &w.data, &tree_dir, &tree, &mut known, &Apply { delete: true, compare: false, budget }, &mut |_, _| true);
        // also after a failure: what arrived is not fetched again
        known.save(&known_path);
        let st = st?;
        done.sync_files = st.written;
        done.sync_bytes = st.bytes;
        config::save_workspace(&place.root, &Workspace { project_id: spec.project_id.clone(), project: spec.project.clone(), slot: spec.slot.clone(), bytes: disk_used(place, spec).1.max(tree.bytes()), used: now() });
    } else if !plat::mkdir(&tree_dir) {
        return Err(format!("{} cannot be created", tree_dir));
    }
    if spec.argv.is_empty() && spec.script.is_empty() {
        // a sync without a command
        done.state = String::from(proto::ST_DONE);
        done.exit = 0;
        return Ok(Flow::Ended);
    }
    if r.cancel.load(Relaxed) {
        done.state = String::from(proto::ST_CANCELLED);
        return Ok(Flow::Ended);
    }

    // the command
    let cwd = if spec.cwd.is_empty() { tree_dir.clone() } else { below(&tree_dir, &spec.cwd) };
    if plat::file_exists(&cwd) != 2 {
        return Err(format!("the project has no folder \"{}\" to run in", spec.cwd));
    }
    let (worker_name, low_priority, may_leave, anywhere) = {
        let c = w.cfg.lock();
        // (a light job at the priority the jobs have: below them it would wait behind every
        // build on a busy machine, and it is the one that should be answered now)
        // (lending by itself is always at low priority: whoever sits at the machine comes first)
        (c.name.clone(), c.auto || c.priority != "normal", c.leave_running, c.write_anywhere)
    };
    let mut env: Vec<(String, Option<String>)> = Vec::new();
    // (a light job holds no processor, but the build tools are told one: 0 is no number of jobs to them)
    let cpus = format!("{}", r.cpu.max(1));
    for (k, v) in [
        ("BB_JOB_ID", spec.id.as_str()),
        ("BB_PROJECT", spec.project.as_str()),
        ("BB_WORKSPACE", tree_dir.as_str()),
        ("BB_WORKER", worker_name.as_str()),
        ("BB_CPUS", cpus.as_str()),
        // tools that would otherwise start one process per processor of the whole machine
        ("CARGO_BUILD_JOBS", cpus.as_str()),
        ("CMAKE_BUILD_PARALLEL_LEVEL", cpus.as_str()),
        ("GOMAXPROCS", cpus.as_str()),
    ] {
        env.push((String::from(k), Some(String::from(v))));
    }
    if cfg!(windows) {
        env.push((String::from("NUMBER_OF_PROCESSORS"), Some(cpus.clone())));
    }
    if r.ram > 0 {
        env.push((String::from("BB_RAM_MB"), Some(format!("{}", r.ram >> 20))));
    }
    // temporary files and the tools' caches into folders that count (tool_env)
    let job_tmp = plat::fs::join(&wsd, &format!("tmp/{}", spec.id));
    let cache = tool_cache(&place.root);
    if !plat::mkdir(&job_tmp) && plat::file_exists(&job_tmp) != 2 {
        return Err(format!("{} cannot be created", job_tmp));
    }
    cargo_settings(&cache);
    for (k, v) in tool_env(&cache, &job_tmp) {
        env.push((k, Some(v)));
    }
    // held to the job's folders where this machine can do that and its owner did not let jobs
    // write anywhere: the workspace (its temporary files in it), the tool cache -- and the job's
    // folder, once the project's setup is through (setup.rs, step)
    let mut writable = if anywhere || bb_exec::confine::kind().is_empty() { Vec::new() } else { alloc::vec![wsd.clone(), cache.clone()] };
    // what the project needs here, before its first job
    let at = setup::At { w, r, em, jd, place, wsd: &wsd, tree: &tree_dir, cache: &cache, env: &env, low_priority, writable: &writable };
    let (tools, (out_len, relayed)) = match setup::ensure(&at, done)? {
        setup::Ready::Yes(tools, said) => (tools, said),
        setup::Ready::Over => return Ok(Flow::Ended),
        setup::Ready::HandedOver => return Ok(Flow::HandedOver),
    };
    if !writable.is_empty() {
        writable.push(String::from(jd));
    }
    for (k, v) in setup::variables(&cache, tools) {
        env.retain(|(x, _)| *x != k);
        env.push((k, Some(v)));
    }
    for e in &spec.env {
        env.retain(|(k, _)| !k.eq_ignore_ascii_case(&e.name));
        env.push((e.name.clone(), Some(e.value.clone())));
    }
    let (word, args) = if spec.script.is_empty() { (spec.argv[0].clone(), spec.argv[1..].to_vec()) } else { bb_exec::script(jd, &spec.shell, &spec.script)? };
    let program = setup::resolve(&word, &cwd, &cache, tools).ok_or_else(|| format!("{}: this worker has no such program (see its tools: bb workers){}", word, setup::not_yet(spec, tools)))?;
    if !cfg!(windows) && program.starts_with(&tree_dir) {
        // a script of the project that came from Windows has no executable bit
        if let Some(m) = plat::fs::stat(&program)
            && m.mode & 0o100 == 0 {
                plat::fs::set_mode(&program, 0o755);
            }
    }
    set_state(w, r, em, proto::ST_RUNNING, spec.command_text());
    if spec.leave_running {
        return leave_running(w, spec, jd, may_leave, &worker_name, &program, &args, &cwd, &env, done).map(|_| Flow::Ended);
    }

    // the command, in a host process of its own that outlives this worker (host.rs)
    // a light job runs LIGHT_SECS at most, whatever it asked for
    let limit = if spec.light { if spec.timeout == 0 { proto::LIGHT_SECS } else { spec.timeout.min(proto::LIGHT_SECS) } } else { spec.timeout };
    let mut info = RunInfo { cpu: r.cpu, mask: r.mask, ram: r.ram, started: now(), deadline: if limit > 0 { now() + limit as i64 } else { 0 }, limit, light: spec.light, sync_files: done.sync_files, sync_bytes: done.sync_bytes, out_len, relayed, held: !writable.is_empty(), ..RunInfo::default() };
    save_info(jd, &info);
    let host_spec = HostSpec {
        program,
        args,
        cwd,
        env: env.into_iter().filter_map(|(name, value)| value.map(|value| EnvVar { name, value })).collect(),
        affinity: r.mask,
        low_priority,
        writable,
    };
    if let Some(why) = nearly_full(place, &wsd) {
        return Err(why);
    }
    let h = start_host(w, r, jd, &host_spec)?;
    let log = LogBuf::resume(jd, Emitter::new(w, &spec.main, &spec.id), out_len, relayed);
    r.hosted.store(true, Relaxed);
    if watch(w, r, jd, place, &wsd, done, &mut info, &h, log) == Flow::HandedOver {
        return Ok(Flow::HandedOver);
    }
    outputs(w, r, em, &tree_dir, done);
    Ok(Flow::Ended)
}

/// Start a job's host (host.rs) and wait for its word: the job runs, or why it does not --
/// for as long as the host lives (holding a job to its folders can take a while the first
/// time on Windows, where its folders get their label).
pub fn start_host(w: &Worker, r: &Running, jd: &str, spec: &HostSpec) -> Result<Hosted, String> {
    for name in ["host.pid", "child.pid", "start.err", "stop", "exit", "stream.bin"] {
        plat::delete(&host::path(jd, name));
    }
    if !bb_core::util::put_file(&host::path(jd, "host.json"), j::pretty(&spec.to_json()).as_bytes()) {
        return Err(format!("{} cannot be written", host::path(jd, "host.json")));
    }
    // (Linux names a program that was replaced while it runs "PATH (deleted)": the file at
    // its path now is the newer one, which hosts as well)
    let exe = plat::current_exe().map(|e| String::from(e.strip_suffix(" (deleted)").unwrap_or(&e))).ok_or("this program's own file is unknown, so the job's host cannot be started")?;
    bb_exec::launch(&exe, &["--job-host", jd]).map_err(|e| format!("the job's host process could not be started (system error {})", e))?;
    let since = tick_ms();
    let mut host_id: Option<(u32, u64)> = None;
    loop {
        if let Some(child) = host::read_id(jd, "child.pid") {
            return Ok(Hosted { host: host_id.or_else(|| host::read_id(jd, "host.pid")).unwrap_or_default(), child });
        }
        if let Some(why) = plat::read_file(&host::path(jd, "start.err")) {
            return Err(String::from_utf8_lossy(&why).trim().into());
        }
        if host_id.is_none() {
            host_id = host::read_id(jd, "host.pid");
        }
        match host_id {
            None if tick_ms() > since + 30_000 => {
                // (one that comes up after all starts nothing)
                bb_core::util::put_file(&host::path(jd, "stop"), b"1");
                return Err(String::from("the job's host process did not start"));
            }
            Some(_) if tick_ms() > since + 120_000 => {
                bb_core::util::put_file(&host::path(jd, "stop"), b"1");
                return Err(String::from("the job's host process started, but did not start the command within two minutes"));
            }
            Some((pid, start)) if !bb_exec::sys::alive(pid, start) => {
                // (its last word may have come just before its end)
                plat::sleep_ms(200);
                if host::read_id(jd, "child.pid").is_none() && plat::file_exists(&host::path(jd, "start.err")) != 1 {
                    return Err(String::from("the job's host process ended before the job started"));
                }
            }
            _ => {}
        }
        if w.stopping() && !w.handover.load(Relaxed) && r.cancel.load(Relaxed) {
            bb_core::util::put_file(&host::path(jd, "stop"), b"1");
        }
        plat::sleep_ms(50);
    }
}

/// Follow a job that runs in its host until it ends -- or until the worker starts again for
/// an update and hands it over.  Its output goes to the main machine and out.log; cancel, the
/// time limit, memory (the watchdog's word) and disk end it.  (Running::hosted is the caller's
/// to set: it says that the job may be handed over, and one that is still being set up may not.)
#[allow(clippy::too_many_arguments)]
pub fn watch(w: &Worker, r: &Running, jd: &str, place: &Place, wsd: &str, done: &mut Done, info: &mut RunInfo, h: &Hosted, mut log: LogBuf) -> Flow {
    let spec = &r.spec;
    let mut stream = Reader::new(jd, info.offset);
    let mut tree = bb_exec::ProcTree::new(if bb_exec::sys::alive(h.child.0, h.child.1) { h.child.0 } else { 0 });
    // the disk: what the place holds besides this job's workspace and the tool cache, and what
    // the volume had free (the limit of the place as it was when the job started)
    let lent_disk = place.limit;
    let cache = config::ws_dir(&place.root, config::TOOL_CACHE, config::TOOL_CACHE_SLOT);
    let all = config::workspaces_in(&place.root);
    let bytes_of = |id: &str, slot: &str| all.iter().find(|x| x.project_id == id && x.slot == slot).map_or(0, |x| x.bytes);
    let used0: u64 = all.iter().map(|x| x.bytes).sum();
    let others = used0.saturating_sub(bytes_of(&spec.project_id, &spec.slot)).saturating_sub(bytes_of(config::TOOL_CACHE, config::TOOL_CACHE_SLOT));
    let (free0, total) = plat::fs::free_space(wsd).unwrap_or((0, 0));
    let keep = reserve(total);
    let t = tick_ms();
    let (mut next_mem, mut next_disk, mut next_exact, mut next_save) = (t + 500, t + 5000, 0u64, t + 5000);
    // a stop that was asked for (also by the worker before a restart): when, and whether its
    // word reached the host
    let mut stop_at: Option<u64> = None;
    let mut lost_host = false;
    // (a held job whose output tells of a refused write: HELD_NOTE at its end)
    let held = info.held;
    let mut refused = false;
    let save = |info: &mut RunInfo, stream: &Reader, log: &LogBuf| {
        info.offset = stream.offset;
        info.out_len = log.file_len;
        info.relayed = log.relayed;
        save_info(jd, info);
    };
    let exit = loop {
        let any = stream.pump(&mut |err, b| {
            refused |= held && sounds_refused(b);
            log.push(err, b)
        });
        log.flush(false);
        if let Some(code) = host::read_exit(jd) {
            // (the host wrote all of it before its word)
            while stream.pump(&mut |err, b| {
                refused |= held && sounds_refused(b);
                log.push(err, b)
            }) {}
            break code;
        }
        let t = tick_ms();
        let handing_over = w.stopping() && w.handover.load(Relaxed);
        if info.stop_state.is_empty() {
            let stop: Option<(&str, String)> = if r.cancel.load(Relaxed) {
                Some((proto::ST_CANCELLED, String::from("cancelled")))
            } else if let Some(why) = r.kill.lock().take() {
                Some((proto::ST_KILLED, why))
            } else if info.deadline > 0 && now() > info.deadline {
                Some((proto::ST_KILLED, if spec.light && info.limit != spec.timeout {
                    format!("a light job runs {} at most (bb run --light): this one needs a job of its own", bb_core::util::dur_text(info.limit * 1000))
                } else {
                    format!("time limit of {} reached", bb_core::util::dur_text(info.limit * 1000))
                }))
            } else if w.stopping() && !handing_over {
                Some((proto::ST_CANCELLED, String::from("the worker was stopped")))
            } else if t >= next_disk {
                next_disk = t + 5000;
                let free = plat::fs::free_space(wsd).map_or(u64::MAX, |f| f.0);
                if free < keep {
                    Some((proto::ST_KILLED, format!("the disk of {} is nearly full: {} are left, {} stay free whatever a job does", place_name(place), size_text(free), size_text(keep))))
                } else if used0 + free0.saturating_sub(free) > lent_disk && t >= next_exact {
                    // the volume shrank by that much; whether it was this job says only a look at
                    // its folder and the tool cache
                    next_exact = t + 30_000;
                    let budget = lent_disk.saturating_sub(others);
                    let own = bb_core::util::tree_size(wsd, budget) + bb_core::util::tree_size(&cache, budget);
                    (others + own > lent_disk).then(|| (proto::ST_KILLED, format!("disk limit: the workspaces grew beyond the {} lent on {} (bb-worker config {})", size_text(lent_disk), place_name(place), if place.path.is_empty() { "--disk" } else { "--store" })))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some((state, why)) = stop {
                info.stop_state = String::from(state);
                info.stop_why = why;
                save(info, &stream, &log);
            }
        }
        if !info.stop_state.is_empty() && stop_at.is_none() {
            bb_core::util::put_file(&host::path(jd, "stop"), b"1");
            stop_at = Some(t);
        }
        // The worker starts again with newer programs: the job runs on, the next one takes it
        // over -- with a stop that was asked for before (a cancel that came just then is not
        // lost: the order is read once).
        if handing_over {
            log.finish();
            save(info, &stream, &log);
            r.rss.store(0, Relaxed);
            return Flow::HandedOver;
        }
        // a host that does not end its job (it hangs): the job's processes go from here
        if let Some(at) = stop_at
            && t > at + 15_000
        {
            bb_exec::sys::kill_group(h.child.0);
            if t > at + 20_000 {
                break -1;
            }
        }
        if t >= next_mem {
            next_mem = t + 2000;
            let m = tree.memory();
            r.rss.store(m, Relaxed);
            *r.pids.lock() = tree.pids();
            info.peak = info.peak.max(m);
            // a host that is gone without its word: so is the job (its job object, its group)
            if !bb_exec::sys::alive(h.host.0, h.host.1) {
                plat::sleep_ms(300);
                if host::read_exit(jd).is_none() {
                    bb_exec::sys::kill_group(h.child.0);
                    while stream.pump(&mut |err, b| log.push(err, b)) {}
                    lost_host = true;
                    break -1;
                }
            }
        }
        if t >= next_save {
            next_save = t + 5000;
            save(info, &stream, &log);
        }
        if !any {
            plat::sleep_ms(20);
        }
    };
    if refused && exit != 0 && !lost_host && info.stop_state.is_empty() {
        log.push(true, HELD_NOTE.as_bytes());
    }
    log.finish();
    save(info, &stream, &log);
    r.hosted.store(false, Relaxed);
    r.rss.store(0, Relaxed);
    r.pids.lock().clear();
    done.exit = exit as i64;
    done.peak_ram = info.peak;
    if lost_host {
        done.state = String::from(proto::ST_ERROR);
        done.error = String::from("the job's host process ended without its result (it was ended from outside, or the machine ran out of memory)");
    } else if !info.stop_state.is_empty() {
        done.state = info.stop_state.clone();
        done.error = info.stop_why.clone();
    } else {
        done.state = String::from(if exit == 0 { proto::ST_DONE } else { proto::ST_FAILED });
    }
    Flow::Ended
}

/// the outputs: also of a failed command (a test report is worth most then), not of a cancelled one
fn outputs(w: &Worker, r: &Running, em: &Emitter, tree_dir: &str, done: &mut Done) {
    let spec = &r.spec;
    if spec.outputs.is_empty() || done.state == proto::ST_CANCELLED {
        return;
    }
    set_state(w, r, em, proto::ST_COLLECTING, String::new());
    // (the main machine can fetch them here: they need not go out to the relay and back.  If it
    // does not, they go there a little later -- direct.rs)
    let (relay, near) = crate::direct::way_back(w, spec.near);
    match collect(w, &relay, tree_dir, &spec.outputs) {
        Ok(t) => {
            done.near = near && !t.is_empty();
            if done.near {
                w.direct.leave(&w.dir, &spec.id, &t);
            }
            done.artifacts = t;
        }
        Err(e) => {
            if done.state == proto::ST_DONE {
                done.state = String::from(proto::ST_ERROR);
            }
            done.error = if done.error.is_empty() { format!("the outputs could not be sent: {}", e) } else { format!("{}; the outputs could not be sent: {}", done.error, e) };
        }
    }
}

/// what a worker says to a job that is to leave a program running where its owner does not allow it
pub const LEAVE_REFUSED: &str = "this worker lets no program outlive its job: on it, `bb-worker config --leave-running yes` (or the switch in the app) allows that";

/// `bb run --leave-running`: hand the program to the system to start on its own -- outside
/// the worker's process tree, so the end of the job is not its end -- and end the job.  Its
/// output goes to a file in the job's folder; on Linux and macOS its process id is told.  The
/// job's result says that the start was handed over, not that the program runs: nothing
/// tells the worker that.  What the log holds after a moment -- a program that could not
/// start says so there -- goes into the job's output.
#[allow(clippy::too_many_arguments)]
fn leave_running(w: &Worker, spec: &JobSpec, jd: &str, allowed: bool, worker: &str, program: &str, args: &[String], cwd: &str, env: &[(String, Option<String>)], done: &mut Done) -> Result<(), String> {
    if !allowed {
        return Err(String::from(LEAVE_REFUSED));
    }
    let (log_path, pid_path) = (plat::fs::join(jd, "left-running.log"), plat::fs::join(jd, "left-running.pid"));
    let (shell, mut shell_args, text, ext) = bb_exec::launcher(program, args, cwd, env, &log_path, &pid_path)?;
    let script = plat::fs::join(jd, &format!("left-running.{}", ext));
    if !plat::write_file(&script, text.as_bytes()) {
        return Err(format!("{} cannot be written", script));
    }
    shell_args.push(script);
    let refs: Vec<&str> = shell_args.iter().map(String::as_str).collect();
    bb_exec::launch(&shell, &refs).map_err(|code| format!("{}: could not be started (system error {})", program, code))?;
    // its process id, as the script notes it before it becomes the program
    let mut pid = String::new();
    if !cfg!(windows) {
        let end = tick_ms() + 3000;
        while pid.is_empty() && tick_ms() < end {
            plat::sleep_ms(50);
            pid = plat::read_file(&pid_path).map(|b| String::from(String::from_utf8_lossy(&b).trim())).unwrap_or_default();
        }
    }
    // what it says at first: a program that could not start says it there
    plat::sleep_ms(1500);
    let mut head = [0u8; 2048];
    let first = plat::File::open(&log_path, plat::FO_READ).and_then(|f| f.read_at(0, &mut head)).map(|n| String::from_utf8_lossy(&head[..n]).into_owned()).unwrap_or_default();
    let mut log = LogBuf::new(jd, Emitter::new(w, &spec.main, &spec.id));
    let line = format!(
        "handed to the system to start and left running on {}{}: {}\nthe worker does not hold, watch or end it; whether it runs, and what it says, is in {} there{}\n",
        worker,
        if pid.is_empty() { String::new() } else { format!(" (process {})", pid) },
        spec.command_text(),
        log_path,
        if first.trim().is_empty() { String::new() } else { format!(" -- its first words:\n{}", first.trim_end()) }
    );
    log.push(false, line.as_bytes());
    log.finish();
    plat::log_info("job", &format!("{} handed over to run on its own{}: {}", spec.id, if pid.is_empty() { String::new() } else { format!(" (process {})", pid) }, spec.command_text()));
    done.exit = 0;
    done.state = String::from(proto::ST_DONE);
    Ok(())
}

fn collect(w: &Worker, relay: &Relay, tree_dir: &str, patterns: &[String]) -> Result<TreeRef, String> {
    let files = bb_sync::expand(tree_dir, patterns, OUTPUT_FILES_MAX)?;
    if files.is_empty() {
        return Ok(TreeRef::default());
    }
    let tree = bb_sync::scan_files(tree_dir, &files, &w.data)?;
    Ok(bb_sync::upload(relay, &w.data, tree_dir, &tree, &mut |_, _| true)?.0)
}

/// What the job folders say when a worker starts (the disk only, nothing is sent):
///   a job that waited its turn waits again -> the jobs to queue, the oldest first;
///   a job whose command runs on in its host (the worker before this one handed it over, or
///     ended without it) -- or ended there meanwhile -> the jobs to take over (adopt);
///   a job whose project was being set up waits again, and that starts over (setup.rs);
///   a job that ran when the worker stopped and has no host any more (power cut) ends as an
///     error, which resend_pending tells its main machine;
///   folders of another pairing go.
pub fn recover(dir: &str, main_id: &str) -> (Vec<JobSpec>, Vec<(JobSpec, RunInfo)>) {
    let mut queue: Vec<JobSpec> = Vec::new();
    let mut adopt: Vec<(JobSpec, RunInfo)> = Vec::new();
    let root = plat::fs::join(dir, "jobs");
    for e in plat::fs::read_dir(&root).unwrap_or_default() {
        let jd = plat::fs::join(&root, &e.name);
        let has = |name: &str| plat::file_exists(&plat::fs::join(&jd, name)) == 1;
        // (a shared job that is nobody's yet: a copy, shared.rs)
        let copy = !has("spec.json");
        let spec = match j::load::<JobSpec>(&plat::fs::join(&jd, if copy { crate::shared::OFFER } else { "spec.json" })) {
            // (one that this worker had taken is its own now)
            Some(s) if s.main == main_id && s.id == e.name => JobSpec { shared: if copy { s.shared.clone() } else { Vec::new() }, ..s },
            _ => {
                bb_core::util::remove_tree(&jd);
                continue;
            }
        };
        if has("done.json") {
            // ended: prune() takes it away when its week is over
        } else if has("started") && setup::cut_off(&jd) {
            if has("cancel") {
                let d = Done { state: String::from(proto::ST_CANCELLED), exit: -1, error: String::from("cancelled"), time: now(), ..Done::default() };
                bb_core::util::put_file(&plat::fs::join(&jd, "done.json"), j::pretty(&d.to_json()).as_bytes());
            } else {
                plat::delete(&plat::fs::join(&jd, "started"));
                queue.push(spec);
            }
        } else if has("started") {
            let host = host::read_id(&jd, "host.pid");
            let running = j::load::<RunInfo>(&plat::fs::join(&jd, "running.json"));
            let on = host::read_exit(&jd).is_some() || host.is_some_and(|(pid, start)| bb_exec::sys::alive(pid, start));
            match running {
                Some(info) if on => adopt.push((spec, info)),
                _ => {
                    // (a host that is gone may have left the job's processes behind: Linux, macOS)
                    if let Some((pid, start)) = host::read_id(&jd, "child.pid")
                        && bb_exec::sys::alive(pid, start)
                    {
                        bb_exec::sys::kill_group(pid);
                    }
                    // (and a host that was started but has not come up yet does not start it now)
                    bb_core::util::put_file(&host::path(&jd, "stop"), b"1");
                    let d = Done { state: String::from(proto::ST_ERROR), exit: -1, error: String::from("the worker stopped while the job ran, and its process did not run on (power cut, the machine started again); run it again"), time: now(), ..Done::default() };
                    bb_core::util::put_file(&plat::fs::join(&jd, "done.json"), j::pretty(&d.to_json()).as_bytes());
                }
            }
        } else {
            queue.push(spec);
        }
    }
    queue.sort_by_key(crate::turns::arrived);
    (queue, adopt)
}

/// The folders of jobs that ended more than a week ago go, their logs with them (now and then
/// while the worker runs: one that runs for months must not gather them for months).
pub fn prune(dir: &str) {
    let root = plat::fs::join(dir, "jobs");
    for e in plat::fs::read_dir(&root).unwrap_or_default() {
        let jd = plat::fs::join(&root, &e.name);
        if let Some(m) = plat::fs::stat(&plat::fs::join(&jd, "done.json"))
            && now() - m.mtime_ns.div_euclid(1_000_000_000) > 7 * 86_400
        {
            bb_core::util::remove_tree(&jd);
        }
    }
}

/// Send the ends of jobs their main machine has not heard of: `min_age` seconds after they
/// were recorded (0 at a start; later long enough that the job's own attempt is over).
pub fn resend_pending(w: &Worker, min_age: i64) {
    let root = plat::fs::join(&w.dir, "jobs");
    for e in plat::fs::read_dir(&root).unwrap_or_default() {
        let jd = plat::fs::join(&root, &e.name);
        let done_path = plat::fs::join(&jd, "done.json");
        if plat::file_exists(&plat::fs::join(&jd, "sent")) == 1 || plat::file_exists(&done_path) != 1 {
            continue;
        }
        let age = plat::fs::stat(&done_path).map_or(0, |m| now() - m.mtime_ns.div_euclid(1_000_000_000));
        if age < min_age || w.sched.lock().running.iter().any(|r| r.spec.id == e.name) {
            continue;
        }
        let (Some(spec), Some(done)) = (j::load::<JobSpec>(&plat::fs::join(&jd, "spec.json")), j::load::<Done>(&done_path)) else { continue };
        if w.stopping() || !Emitter::new(w, &spec.main, &spec.id).send(&Event::Done(done), 3) {
            // the relay is away: the next round tries again
            return;
        }
        bb_core::util::put_file(&plat::fs::join(&jd, "sent"), b"1");
        plat::log_info("job", &format!("{}: its end reached the main machine now", spec.id));
    }
}
