// host -- a job's own process: it starts the job's command, holds it to its folders, and
// outlives the worker that asked for it
//
//   bb-worker --job-host DIR          (the app: BuildBalancer --job-host DIR)
//
// The worker writes DIR/host.json and starts this program on its own (bb_exec::launch):
// outside the worker's process tree, so the job does not end when the worker does.  A new
// version of the worker takes the job over (job.rs, adopt) instead of waiting for it before
// it updates -- and so does a worker that was started again after a crash.  Here, in a
// process that starts nothing else, the folders the job may write to are made the only ones
// (confine.rs), and then the command is started.  Files in DIR:
//
//   host.json   from the worker: HostSpec
//   host.pid    "PID START" of this process, at once
//   child.pid   "PID START" of the job's process, once it started
//   start.err   why it could not be started (and this process ends)
//   stream.bin  the job's output as records: the stream (0 out, 1 err), the length (u32,
//               little endian), the bytes -- the worker reads it as it grows
//   stop        from the worker: end the job, with everything it started
//   exit        the exit code, once the job ended and all its output is in stream.bin

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use agent_core::record;
use bb_core::proto::EnvVar;
use bb_core::util::tick_ms;

record! {
    /// what a job's host is to start
    pub struct HostSpec {
        pub program: String,
        pub args: Vec<String>,
        pub cwd: String,
        /// variables set on top of the host's environment (which is the worker's)
        pub env: Vec<EnvVar>,
        /// the processors (bit n = processor n; 0: all)
        pub affinity: u64,
        pub low_priority: bool,
        /// the only folders the job may write to (confine.rs); none: anywhere
        pub writable: Vec<String>,
    }
}

/// the output kept in stream.bin at most; beyond it the job's output is read and dropped
pub const STREAM_MAX: u64 = 1 << 30;

/// the file `name` of a job's folder
pub fn path(dir: &str, name: &str) -> String {
    plat::fs::join(dir, name)
}

/// "PID START" of a file a host writes -> (pid, start)
pub fn read_id(dir: &str, name: &str) -> Option<(u32, u64)> {
    let text = plat::read_file(&path(dir, name))?;
    let text = String::from_utf8_lossy(&text);
    let mut it = text.split_whitespace();
    Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
}

/// the exit code a host wrote, once the job ended
pub fn read_exit(dir: &str) -> Option<i32> {
    String::from_utf8_lossy(&plat::read_file(&path(dir, "exit"))?).trim().parse().ok()
}

/// the job's output, appended to stream.bin as records
struct Stream {
    file: Option<plat::File>,
    len: u64,
}

impl Stream {
    fn push(&mut self, err: bool, data: &[u8]) {
        let Some(f) = &self.file else { return };
        if self.len >= STREAM_MAX {
            return;
        }
        // one write for the record: a reader never sees a length without what it counts
        let mut rec = Vec::with_capacity(data.len() + 5);
        rec.push(err as u8);
        rec.extend_from_slice(&(data.len() as u32).to_le_bytes());
        rec.extend_from_slice(data);
        if f.write_at(self.len, &rec).is_some() {
            self.len += rec.len() as u64;
        }
    }
}

/// `bb-worker --job-host DIR` -> the exit code of this process (0: the job ran, whatever its
/// own exit code -- that is in DIR/exit)
pub fn run(dir: &str) -> i32 {
    let put = |name: &str, text: &str| bb_core::util::put_file(&path(dir, name), text.as_bytes());
    let me = bb_exec::sys::own_pid();
    put("host.pid", &format!("{} {}", me, bb_exec::sys::started(me).map_or(0, |s| s.0)));
    let fail = |why: &str| {
        put("start.err", why);
        1
    };
    let Some(spec) = bb_core::j::load::<HostSpec>(&path(dir, "host.json")) else {
        return fail("the job's description (host.json) cannot be read");
    };
    let mut run = bb_exec::Spec {
        program: spec.program,
        args: spec.args,
        cwd: spec.cwd,
        env: spec.env.into_iter().map(|e| (e.name, Some(e.value))).collect(),
        affinity: spec.affinity,
        low_priority: spec.low_priority,
    };
    // from here on this process -- and what it starts -- may write only where the job may
    if !spec.writable.is_empty()
        && let Err(e) = bb_exec::confine::apply(&spec.writable, &mut run)
    {
        return fail(&format!("the job could not be held to its folders: {}", e));
    }
    let mut out = Stream { file: plat::File::open(&path(dir, "stream.bin"), plat::FO_WRITE), len: 0 };
    if out.file.is_none() {
        return fail("the job's output file (stream.bin) cannot be written");
    }
    // (the worker gave up on this host before it came up -- it waited too long, or it was
    // started again and declared the job ended: the command does not start any more)
    if plat::file_exists(&path(dir, "stop")) == 1 {
        return fail("the job was stopped before its command started");
    }
    let mut p = match bb_exec::spawn(&run) {
        Ok(p) => p,
        Err(e) => return fail(&e),
    };
    put("child.pid", &format!("{} {}", p.pid, bb_exec::sys::started(p.pid).map_or(0, |s| s.0)));
    let (mut next_look, mut stopped) = (0u64, false);
    let code = loop {
        let any = p.pump(&mut |err, b| out.push(err, b));
        if let Some(code) = p.exited() {
            break code;
        }
        if !stopped && tick_ms() >= next_look {
            next_look = tick_ms() + 100;
            if plat::file_exists(&path(dir, "stop")) == 1 {
                p.kill();
                stopped = true;
            }
        }
        if !any {
            plat::sleep_ms(20);
        }
    };
    // what it wrote just before the end; a child it left behind may hold the pipes open, so not forever
    let end = tick_ms() + 1500;
    while !p.drained() && tick_ms() < end {
        if !p.pump(&mut |err, b| out.push(err, b)) {
            plat::sleep_ms(10);
        }
    }
    drop(out);
    put("exit", &format!("{}", code));
    // (what the job started and left behind ends with this process: its job object, its group)
    drop(p);
    0
}

/// The hosts of the jobs that run on a worker's data folder right now: their process ids
/// (`bb-worker top` marks what they started as the jobs').
pub fn running(data_dir: &str) -> Vec<u32> {
    let root = plat::fs::join(data_dir, "jobs");
    let mut hosts = Vec::new();
    for e in plat::fs::read_dir(&root).unwrap_or_default() {
        let jd = plat::fs::join(&root, &e.name);
        // (its command's, or its project's setup before that)
        for dir in crate::setup::steps(&jd).into_iter().chain([jd]) {
            if plat::file_exists(&path(&dir, "exit")) != 1
                && let Some((pid, start)) = read_id(&dir, "host.pid")
                && bb_exec::sys::alive(pid, start)
            {
                hosts.push(pid);
            }
        }
    }
    hosts
}
